//! Envoltorio JNI sobre arti: cliente Tor y servicio onion v3 dentro del
//! propio proceso de la app.
//!
//! Lo que expone a Kotlin es deliberadamente pequeño — arrancar, publicar el
//! servicio, enviar bytes a una dirección `.onion`, parar — porque toda la
//! criptografía de mensajería (X3DH, Double Ratchet, framing) ya vive en la
//! capa de arriba. Aquí solo se transporta el sobre ya cifrado, igual que
//! hacía el transporte loopback.
//!
//! Encuadre en el hilo: los mensajes viajan por un flujo onion con un prefijo
//! de longitud de 4 bytes por mensaje, y el flujo se reutiliza mientras el peer
//! siga hablando (ver `PeerLink`). El receptor lee en bucle, asi que un emisor
//! que cierre despues de un solo mensaje sigue siendo valido.
//!
//! La semantica de `Transport.send` no cambia — "intenta entregar esto; si
//! falla, la cola de reintentos se ocupa" — y de ella depende la reutilizacion:
//! un flujo cacheado puede haber muerto sin que nos hayamos enterado, asi que
//! un envio puede perderse. Se reintenta una vez con un flujo nuevo, y lo que
//! aun asi se pierda lo recupera la cola de arriba.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
#[cfg(feature = "pt")]
use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{BoolOrAuto, BridgeConfigBuilder, CfgPath};
use arti_client::config::TorClientConfigBuilder;
#[cfg(feature = "pt")]
use tor_linkspec::PtTransportName;
use arti_client::{DataStream, IsolationToken, StreamPrefs, TorClient, TorClientConfig};
use arti_client::{ErrorKind, HasKind};
use futures::stream::{FuturesUnordered, StreamExt};
use futures::{AsyncReadExt, AsyncWriteExt};
#[cfg(feature = "jni")]
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString};
#[cfg(feature = "jni")]
use jni::sys::{jboolean, JNI_FALSE, JNI_TRUE};
#[cfg(feature = "jni")]
use jni::{JNIEnv, JavaVM};

/// El identificador que ve Kotlin: el `jlong` de JNI es exactamente `i64`, y
/// asi el registro compila igual sin la feature `jni` (la frontera C).
#[allow(non_camel_case_types)]
type jlong = i64;
use safelog::DisplayRedacted;
use zeroize::{Zeroize, Zeroizing};
use tokio::runtime::Runtime;
use tokio::sync::Mutex as AsyncMutex;
use tor_cell::relaycell::msg::Connected;
use tor_hscrypto::pk::HsIdKeypair;
use tor_hsservice::config::OnionServiceConfigBuilder;
use tor_keymgr::config::ArtiKeystoreKind;
use tor_config::ExplicitOrAuto;
use tor_guardmgr::VanguardMode;
use tor_llcrypto::pk::ed25519::{ExpandedKeypair, Keypair};
use tor_hsservice::{handle_rend_requests, RunningOnionService};
use tor_rtcompat::PreferredRuntime;

/// La hermana `extern "C"` de esta frontera, para Kotlin/Native (iOS).
#[cfg(feature = "capi")]
pub mod capi;

/// El transporte de las llamadas: onion por llamada y caminos aislados
/// (docs/diseno-videollamadas.md §15.4).
mod llamada;

/// Nodos vivos, por identificador.
///
/// ## Por que un identificador y no un puntero
///
/// Hasta la 2.4 el `handle` que Kotlin guardaba **era** un puntero crudo
/// (`Box::into_raw`), y `nativeStop` lo liberaba (`Box::from_raw`). Kotlin
/// copia ese numero a una variable local antes de cada llamada, asi que si
/// entre la copia y la llamada otro hilo paraba Tor, se seguia un puntero ya
/// liberado: `node_ref` no podia distinguirlo de uno vivo porque lo unico que
/// comprobaba era que no fuese cero. Y `catch_jni` no ayuda: eso captura
/// panicos de Rust, no fallos de segmentacion. Las dos mitades de la carrera
/// pasan en funcionamiento normal —el servicio en primer plano muere y llama a
/// `stopTor()`, y el relleno envia cada 20-90 segundos siempre—, asi que la
/// ventana se pisaba en cada muerte del servicio. Es el hallazgo A-1 de
/// `docs/auditoria-dependencias-jni-2026-09.md`.
///
/// Con un mapa, el numero deja de ser una direccion de memoria: uno viejo
/// simplemente no esta, y [node_ref] devuelve `None`. Y como lo que se
/// devuelve es un `Arc` **clonado bajo el cerrojo**, el `Node` no puede morir
/// mientras alguien lo tenga en la mano. El fallo deja de ser improbable y
/// pasa a ser imposible.
static NODOS: OnceLock<Registro<Node>> = OnceLock::new();

/// El registro, generico **para poder probarlo**: su contrato es lo que
/// arregla A-1, y con `Node` dentro no hay forma de escribir una prueba porque
/// construir uno exige arrancar Tor. Con esto, `registro_test` puede
/// comprobar con un tipo de mentira que un identificador no se recicla, que
/// uno olvidado no resuelve, y —lo que de verdad importa— que lo guardado
/// **no se destruye mientras alguien tenga su `Arc`**.
struct Registro<T> {
    mapa: Mutex<HashMap<u64, Arc<T>>>,
    /// Solo sube: reciclar un identificador convertiria "llamada con un handle
    /// viejo" en "llamada contra el nodo de otro", que es peor que el fallo
    /// que esto arregla.
    siguiente: AtomicU64,
}

impl<T> Registro<T> {
    fn nuevo() -> Self {
        Registro { mapa: Mutex::new(HashMap::new()), siguiente: AtomicU64::new(1) }
    }

    /// Guarda y devuelve el identificador, que es lo que ve Kotlin.
    fn registrar(&self, valor: T) -> jlong {
        let id = self.siguiente.fetch_add(1, Ordering::Relaxed);
        sin_envenenar(&self.mapa).insert(id, Arc::new(valor));
        id as jlong
    }

    /// Un `Arc` **clonado bajo el cerrojo**: mientras quien llama lo tenga, lo
    /// guardado no puede destruirse. Ahi esta todo el arreglo de A-1.
    fn obtener(&self, handle: jlong) -> Option<Arc<T>> {
        if handle <= 0 {
            return None;
        }
        sin_envenenar(&self.mapa).get(&(handle as u64)).map(Arc::clone)
    }

    /// Lo saca del registro y devuelve el `Arc` para que quien llama lo suelte
    /// **fuera** del cerrojo: el `Drop` de un `Node` para el runtime de tokio,
    /// y hacerlo con el cerrojo tomado seria pedir un abrazo mortal.
    fn olvidar(&self, handle: jlong) -> Option<Arc<T>> {
        if handle <= 0 {
            return None;
        }
        sin_envenenar(&self.mapa).remove(&(handle as u64))
    }
}

fn nodos() -> &'static Registro<Node> {
    NODOS.get_or_init(Registro::nuevo)
}

fn registrar_nodo(node: Node) -> jlong {
    nodos().registrar(node)
}

fn olvidar_nodo(handle: jlong) -> Option<Arc<Node>> {
    nodos().olvidar(handle)
}

/// Un cerrojo envenenado no invalida lo que protege.
///
/// Todos estos mapas son `HashMap` de `Arc`: si un hilo entra en panico
/// teniendolo tomado, el contenido sigue siendo perfectamente valido. Con
/// `.expect(...)` un panico convertia "no se pudo enviar una vez" en "no se
/// envia nunca mas", en silencio y hasta reiniciar el proceso (auditoria
/// 2026-09, B-1).
fn sin_envenenar<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Puerto virtual dentro del servicio onion. No sale a ninguna red: solo
/// distingue "esto es tráfico de PrivChat" dentro del propio servicio.
const VIRTUAL_PORT: u16 = 9040;

/// Tope de tamaño por mensaje. El bucket más grande del framing es de 1 MB;
/// se deja margen para el sobre y se rechaza cualquier cosa mayor, para que
/// un peer hostil no pueda hacer que reservemos memoria arbitraria.
const MAX_MESSAGE_BYTES: u32 = 2 * 1024 * 1024;

/// La talla fija de una peticion de invitacion (`Invitation.PETICION_BYTES`).
const INVITATION_REQUEST_BYTES: usize = 64;

/// Tope de una peticion de canal. Una peticion legitima son unas decenas de
/// bytes (magia, version, epoca); todo lo demas es alguien probando suerte
/// contra el servicio, y no se le reserva memoria.
const MAX_CHANNEL_REQUEST_BYTES: u32 = 4 * 1024;

/// Cuanto se espera una respuesta de canal antes de rendirse. Un sondeo es
/// interactivo —el usuario esta mirando o es un tick de fondo—, asi que
/// colgarse minutos en un onion caido seria peor que fallar y reintentar en
/// el siguiente ciclo.
const CHANNEL_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Cuanto aguanta un flujo sin usarse antes de cerrarlo.
///
/// No es solo higiene de recursos. Un flujo abierto es una senal de "sigo
/// conectado" para el servicio del otro lado, que puede leerla sin que le
/// enviemos nada. Mantenerlo abierto indefinidamente convertiria el transporte
/// en un indicador de presencia; 120 s cubre el ida y vuelta de una
/// conversacion viva y no mucho mas.
const PEER_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Cada cuanto se pasa el segador cerrando flujos ociosos.
const REAPER_PERIOD: Duration = Duration::from_secs(30);

/// Cuantos flujos entrantes de mensajes se atienden a la vez.
///
/// Un servicio onion **no sabe quien llama** —esa es justamente la propiedad
/// que se quiere—, asi que no se puede limitar por origen: solo en total. Un
/// grupo de 12 en abanico eran 12 flujos y con 64 sobraba; desde los grupos
/// de 200 (docs/diseno-grupos-200.md §4) un miembro activo puede tener a casi
/// doscientos companeros con el flujo abierto a la vez —cada uno se cierra a
/// los 120 s de silencio, pero en un grupo vivo se solapan—, asi que el techo
/// sube a 256: cabe un grupo entero y sigue cortando lo absurdo. Sin permiso
/// el flujo se cierra sin ceremonia, que desde fuera es indistinguible de un
/// servicio ocupado (auditoria 2026-09, M-1).
const MAX_FLUJOS_ENTRANTES: usize = 256;

/// Cuanto se espera a que un `connect` hacia un peer termine (construir el
/// circuito rendezvous, con descriptor incluido) antes de darlo por fallido.
///
/// Es el §8.38 de implementacion.md, que dejo de ser opcional con los grupos
/// de 200 (docs/diseno-grupos-200.md §4): sin plazo, un miembro apagado
/// retenia el hilo de la cola el tiempo que arti tardase en rendirse —minutos
/// en los casos vistos— y detras de el esperaban las demas copias y el 1:1.
/// 45 s cubre un rendezvous lento de verdad; lo que no llega en 45 s no va a
/// llegar ahora, y la cola lo reintenta con su backoff.
const PLAZO_CONEXION: Duration = Duration::from_secs(45);

/// Cuanto se espera a que un sobre entre en un flujo ya abierto. Mas corto que
/// el de conexion: el circuito existe, y si no traga 1 MB en 20 s esta muerto.
const PLAZO_ESCRITURA: Duration = Duration::from_secs(20);

/// Lo mismo para las peticiones de canal, **por servicio** (cada canal y cada
/// directo tiene el suyo).
///
/// Eran 32, de cuando un canal solo se sondeaba de tarde en tarde. En un
/// directo, los que miran piden casi a la vez cada segmento: con el aforo de
/// 64 lleno, 32 rechazaba una peticion de cada cuatro (478 de 1 900 medidas el
/// 28-11-2026; con 48 lectores, 14; hasta 32, ninguna) y el reintento costaba
/// 1,8 s de mediana por segmento (O278). 128 es el doble del aforo: caben a la
/// vez todos los que estan dentro y otros tantos llamando a la puerta, a los
/// que hay que poder decirles «lleno» en vez de cerrarles el flujo. Lo que
/// protege a quien emite de subir de mas no es este numero —limita flujos, no
/// bytes— sino el tope de lo servido de Kotlin (`DirectosCanal.pagar`,
/// `TopeSondeos`).
const MAX_FLUJOS_CANAL: usize = 128;

/// Cuanto se espera la SIGUIENTE cabecera en un flujo ya abierto.
///
/// Generoso a proposito: el emisor reutiliza el flujo entre mensajes, asi que
/// esperar es lo normal. Lo que no es normal es esperar para siempre.
const ESPERA_CABECERA: Duration = Duration::from_secs(600);

/// Cuanto se espera el CUERPO de un mensaje que ya se anuncio.
///
/// Aqui el plazo es corto porque el otro extremo ya dijo cuanto iba a mandar:
/// si no llega en dos minutos, esta anunciando y no enviando.
const ESPERA_CUERPO: Duration = Duration::from_secs(120);

/// De cuanto en cuanto se lee el cuerpo, en vez de reservar el anuncio entero.
///
/// Con `vec![0; anunciado]` cuatro bytes de cabecera compraban 2 MiB de
/// memoria nuestra sin enviar nada: medio millon a uno. Leyendo por trozos, la
/// memoria crece con lo que de verdad llega.
const TROZO_LECTURA: usize = 64 * 1024;

/// Tope de la respuesta de moat, que son unos pocos KB de puentes.
const MAX_RESPUESTA_MOAT: u64 = 1024 * 1024;

/// Cuanto se espera a moat antes de rendirse (auditoria 2026-09, M-2).
const ESPERA_MOAT: Duration = Duration::from_secs(60);

/// Tope del cuerpo de un GET por Tor (teselas del mapa, version nueva):
/// lo que pida Kotlin se recorta a esto (docs/diseno-lugar-en-mapa.md §7.2).
const MAX_CUERPO_GET: u64 = 1024 * 1024;

/// Margen para las cabeceras por encima del cuerpo: 16 KiB.
const MAX_CABECERAS_HTTP: u64 = 16 * 1024;

/// Plazo maximo de un GET por Tor, aunque Kotlin pida mas.
const ESPERA_GET_MAX: Duration = Duration::from_secs(60);

/// Tope de conectar por Tor en el HTTP (moat, version, teselas): el mismo que
/// el sondeo de un canal, que tambien es un flujo nuevo a un .onion.
const ESPERA_CONEXION_HTTP: Duration = Duration::from_secs(60);

/// Conexiones de un GET que se guardan abiertas para la siguiente peticion al
/// mismo destino (keep-alive, decision del 25-10-2026): como mucho las
/// mismas que peticiones a la vez deja el mapa (cuatro), y ninguna mas de
/// [`ESPERA_LIBRE_HTTP`] sin usarse.
const MAX_LIBRES_HTTP: usize = 4;

/// Lo que una conexion de GET puede quedarse abierta sin que nadie la use.
const ESPERA_LIBRE_HTTP: Duration = Duration::from_secs(30);

/// Flujo reutilizable hacia un peer.
///
// ---------------------------------------------------------------------------
// O224 / O232 (docs/diseno-llamadas-grupo-y-directos.md §6.8 y §9.7): no
// colgarse de un intento que arti sigue esperando.
//
// Cuando el encuentro con un servicio onion no se completa, el cliente de
// arti espera el RENDEZVOUS2 lo que diga su estimador de plazos: en un cliente
// recien instalado, 490 s (medido, exactos, una y otra vez). Nuestro plazo
// (PLAZO_CONEXION, CHANNEL_FETCH_TIMEOUT) suelta la llamada mucho antes, pero
// el intento sigue vivo dentro de arti, y la siguiente `connect` al mismo
// onion NO empieza otro: se suma al que ya hay y espera con el. Cada reintento
// nuestro era volver a ponerse en la misma cola, ocho minutos.
//
// arti guarda sus conexiones a un onion por (servicio, aislamiento). Con un
// aislamiento distinto la conexion es otra: descriptor, punto de introduccion
// y encuentro nuevos, sin esperar al intento viejo, que se acaba solo. Eso es
// todo lo que se hace aqui: si NUESTRO plazo vencio con arti aun conectando,
// en el siguiente intento a ese destino sale, ademas, uno con una ficha de
// aislamiento nueva. No se reinicia nada y no se toca arti.
//
// El intento de la ficha nueva NO sustituye al que ya hay: corre a su lado y
// gana el primero que entre. Una conexion puede ser lenta sin estar colgada
// (un servicio que tarda, una red movil mala, puentes), y dejarla para empezar
// otra de cero era perder lo andado. Probado, en el sondeo y en el envio:
//   - sondeo, servicio que tarda 28 s por encuentro: abandonando a los 20 s no
//     contestaba hasta gastar las fichas de la hora (148 s; con el codigo de
//     antes de O224, 29 s);
//   - envio, servicio que tarda 55 s por encuentro (mas que los 45 s de su
//     plazo): saliendo el reintento solo con ficha nueva, ninguno de 31 envios
//     entro en 600 s; con el codigo de antes de O224, el segundo, a los 55 s
//     (O256).
// En el envio (`send`) los dos intentos salen juntos en el reintento que sigue
// a un plazo vencido. En el sondeo (`channel_fetch`), ademas, a los 20 s y a
// los 40 s dentro del propio sondeo.
// ---------------------------------------------------------------------------

/// Cuanto puede seguir vivo dentro de arti un intento que nosotros ya dimos
/// por perdido. Medido 490 s; pasado este margen el intento viejo ha acabado
/// por su cuenta y no hace falta ficha nueva: se conecta como siempre.
const VIDA_INTENTO_COLGADO: Duration = Duration::from_secs(600);

/// Fichas nuevas por destino y hora, como mucho. Un contacto apagado agota el
/// plazo en cada reintento de la cola; sin tope, cada uno abriria su propia
/// conexion dentro de arti (y arti recuerda cada una 48 h). Pasado el tope se
/// vuelve a lo de antes: sumarse al intento que haya.
const MAX_FICHAS_POR_HORA: usize = 6;

/// Cuanto se espera la CONEXION de un sondeo antes de lanzar OTRO intento, con
/// ficha nueva, **al lado del que ya hay** (no en su lugar), dentro del plazo
/// del sondeo (CHANNEL_FETCH_TIMEOUT). Medido por Tor directo: un encuentro
/// que se completa espera 0,5-1,5 s de mediana y 13 s el peor de 250, y el que
/// no se ha completado a los 20 s casi nunca lo hace (490 s). Con 60 s por
/// vuelta, a quien le fallaban dos seguidos tardaba tres minutos en entrar en
/// un directo. Pero «casi nunca» no es «nunca»: por puentes hay conexiones que
/// entran pasados los 20 s, y por eso el intento viejo sigue en la carrera.
/// Solo en el sondeo: en el envio de mensajes lo normal de una conexion lenta
/// es un contacto apagado, y ahi se espera el plazo entero.
const PLAZO_CONEXION_SONDEO: Duration = Duration::from_secs(20);

/// Destinos de los que se guarda ficha, como mucho. Al llegar, se olvidan los
/// que llevan mas de dos horas sin tocarse.
const MAX_DESTINOS_SOLTADOS: usize = 2048;

/// Lo que se sabe de un destino cuyo intento se quedo a medias alguna vez.
struct Soltado {
    /// Con que aislamiento se conecta a este destino. `None`: con el de siempre.
    ficha: Option<IsolationToken>,
    /// Cuando vencio nuestro plazo con arti todavia conectando, si el
    /// siguiente intento aun no ha salido.
    colgado: Option<Instant>,
    /// Cuando se dio cada ficha nueva (para el tope por hora).
    fichas: Vec<Instant>,
    tocado: Instant,
}

/// Los destinos onion cuyo ultimo intento de conexion se dejo a medias.
struct Soltados(Mutex<HashMap<String, Soltado>>);

#[cfg(test)]
static SIN_O224: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Soltados {
    fn nuevo() -> Self {
        Soltados(Mutex::new(HashMap::new()))
    }

    /// Nuestro plazo vencio y arti seguia conectando con `destino`.
    fn colgado(&self, destino: &str) {
        #[cfg(test)]
        if SIN_O224.load(Ordering::SeqCst) {
            return;
        }
        let ahora = Instant::now();
        let mut tabla = sin_envenenar(&self.0);
        if tabla.len() >= MAX_DESTINOS_SOLTADOS && !tabla.contains_key(destino) {
            tabla.retain(|_, s| s.tocado.elapsed() < Duration::from_secs(2 * 3600));
            if tabla.len() >= MAX_DESTINOS_SOLTADOS {
                return;
            }
        }
        let s = tabla.entry(destino.to_string()).or_insert_with(|| Soltado {
            ficha: None,
            colgado: None,
            fichas: Vec::new(),
            tocado: ahora,
        });
        s.colgado = Some(ahora);
        s.tocado = ahora;
    }

    /// Con que ficha sale el primer intento de un envio o de un sondeo a
    /// `destino` (la del circuito que ya haya, o la del intento que arti tenga
    /// a medias) y si el anterior agoto su plazo conectando. Esto ultimo se
    /// dice una vez. Un destino que nunca se colgo: sin ficha y sin apuntar
    /// nada, la `connect` de siempre.
    fn al_empezar(&self, destino: &str) -> (Option<IsolationToken>, bool) {
        let mut tabla = sin_envenenar(&self.0);
        match tabla.get_mut(destino) {
            Some(s) => {
                let colgado = s.colgado.take().is_some_and(|desde| desde.elapsed() < VIDA_INTENTO_COLGADO);
                (s.ficha, colgado)
            }
            None => (None, false),
        }
    }

    /// Una ficha para un intento MAS a `destino`, que corre al lado de los
    /// que ya hay. No cambia con cual se conecta a ese destino: eso lo decide
    /// el intento que gane ([`Soltados::fijar`]). `None` si se llego al tope
    /// de la hora: entonces se espera a los intentos que haya, como antes.
    fn ficha_candidata(&self, destino: &str) -> Option<IsolationToken> {
        #[cfg(test)]
        if SIN_O224.load(Ordering::SeqCst) {
            return None;
        }
        let ficha = self.ficha_nueva(destino);
        if ficha.is_some() {
            log::info!("Conexion a un onion lenta o colgada: otro intento a su lado, con aislamiento nuevo");
        }
        ficha
    }

    /// Una ficha nueva para `destino`, contando para el tope de la hora, sin
    /// decir nada en el registro. La usan [`Soltados::ficha_candidata`] y el
    /// circuito que se pide desde fuera ([`channel_renew`]).
    fn ficha_nueva(&self, destino: &str) -> Option<IsolationToken> {
        let ahora = Instant::now();
        let mut tabla = sin_envenenar(&self.0);
        if tabla.len() >= MAX_DESTINOS_SOLTADOS && !tabla.contains_key(destino) {
            tabla.retain(|_, s| s.tocado.elapsed() < Duration::from_secs(2 * 3600));
            if tabla.len() >= MAX_DESTINOS_SOLTADOS {
                return None;
            }
        }
        let s = tabla.entry(destino.to_string()).or_insert_with(|| Soltado {
            ficha: None,
            colgado: None,
            fichas: Vec::new(),
            tocado: ahora,
        });
        s.candidata()
    }

    /// El intento que entro iba con `ficha`: los siguientes a `destino` van
    /// con ella, por el circuito que ya esta abierto.
    fn fijar(&self, destino: &str, ficha: IsolationToken) {
        if let Some(s) = sin_envenenar(&self.0).get_mut(destino) {
            s.ficha = Some(ficha);
            s.tocado = Instant::now();
        }
    }
}

// ---------------------------------------------------------------------------
// O233 (docs/diseno-llamadas-grupo-y-directos.md §9.7): el circuito que ya no
// contesta.
//
// Un circuito a un onion puede dejar de contestar sin que al cliente le llegue
// nada que lo diga. arti lo sigue teniendo por abierto mientras se use (y diez
// minutos mas), asi que cada sondeo nuevo intenta abrir su flujo por ahi y
// caduca a los 10 s («Timed out while waiting for answer from exit»), una vez
// y otra, sin que arti llegue a pedir un encuentro nuevo. Visto por Tor: a un
// lector se le corta el directo y ya no vuelve.
//
// POR QUE se muere el circuito no esta demostrado, y esto no lo evita. Lo que
// hace es lo que arti no hace: cuando abrir el flujo caduca asi, se da a ese
// destino una ficha de aislamiento nueva (la misma tabla de O224, y esta vez
// fijada en el acto: el circuito mudo no se vuelve a usar) y se repite la
// conexion una vez, dentro del mismo plazo del sondeo. Con otra ficha arti
// no puede reutilizar el circuito muerto: hace un encuentro nuevo. Solo en el
// sondeo de canales (`channel_fetch`); el envio de mensajes no se toca.
// ---------------------------------------------------------------------------

#[cfg(test)]
static SIN_O233: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// arti abrio (o tenia) el circuito y el servicio no contesto al abrir el flujo.
fn circuito_que_no_contesta(e: &arti_client::Error) -> bool {
    #[cfg(test)]
    if SIN_O233.load(Ordering::SeqCst) {
        return false;
    }
    e.kind() == ErrorKind::RemoteNetworkTimeout
}

impl Soltado {
    /// Una ficha nueva, si no se ha llegado al tope de la hora. Todas las que
    /// se dan a un destino cuentan para ese tope, gane o no su intento.
    fn candidata(&mut self) -> Option<IsolationToken> {
        self.fichas.retain(|t| t.elapsed() < Duration::from_secs(3600));
        if self.fichas.len() >= MAX_FICHAS_POR_HORA {
            return None;
        }
        self.fichas.push(Instant::now());
        self.tocado = Instant::now();
        Some(IsolationToken::new())
    }
}

// ---------------------------------------------------------------------------
// O286 / O266 (docs/diseno-llamadas-grupo-y-directos.md §9.12 y §9.17): el
// circuito que iba bien y deja de ir.
//
// Mirando un directo, cada segmento es un sondeo por el circuito que ya hay.
// Medido el 28-11-2026 con 104 lectores: abrir el flujo por un circuito que
// funciona cuesta 0,8 s de mediana, 1,4 s el p90 y 4-5 s el p99; pasa de 5 s
// una vez de cada cien. Cuando el circuito ha dejado de contestar, arti no lo
// nota hasta los 10 s (su plazo para abrir un flujo), y solo entonces sale el
// intento de O233, que es un encuentro nuevo: 8-12 s mas de mediana. Eran
// silencios de 3 a 26 s.
//
// Dos cosas, las dos con las fichas de [`Soltados`] y su tope por hora:
//
//  - **No esperar los 10 s**: si el destino contesto hace poco (su circuito
//    iba) y abrir el flujo no ha entrado a los PLAZO_FLUJO_VIVO, sale ya otro
//    intento con ficha nueva A SU LADO, como en O224: si el circuito solo iba
//    lento, entra el y no se cambia nada; si estaba muerto, el nuevo le lleva
//    cinco segundos de ventaja.
//  - **Otro circuito a peticion** ([`channel_renew`]): quien mira sabe lo que
//    arti no puede saber —que este circuito baja por debajo de lo que el
//    directo necesita— y pide otro. Se abre **al lado**, sin dejar de usar el
//    que hay, y solo cuando ha entrado pasa a ser el del destino: no hay hueco
//    sin bajar nada mientras se hace el encuentro. Puede salir igual de lento.
// ---------------------------------------------------------------------------

/// Cuanto se espera a abrir el flujo de un sondeo por un circuito que acaba de
/// funcionar antes de lanzar otro intento a su lado. 5 s: por encima del p99
/// medido (4-5 s) y la mitad de lo que tarda arti en rendirse.
const PLAZO_FLUJO_VIVO: Duration = Duration::from_secs(5);

/// Cuanto dura «acaba de funcionar»: lo que arti conserva un circuito desde
/// su ultimo uso.
const VIDA_CIRCUITO_VIVO: Duration = Duration::from_secs(600);

#[cfg(test)]
static SIN_O286: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Cuando contesto por ultima vez cada destino de sondeo. En memoria, y nada
/// mas que eso: un instante por destino.
struct Recientes(Mutex<HashMap<String, Instant>>);

impl Recientes {
    fn nuevo() -> Self {
        Recientes(Mutex::new(HashMap::new()))
    }

    fn contesto(&self, destino: &str) {
        let mut tabla = sin_envenenar(&self.0);
        if tabla.len() >= MAX_DESTINOS_SOLTADOS && !tabla.contains_key(destino) {
            tabla.retain(|_, t| t.elapsed() < VIDA_CIRCUITO_VIVO);
            if tabla.len() >= MAX_DESTINOS_SOLTADOS {
                return;
            }
        }
        tabla.insert(destino.to_string(), Instant::now());
    }

    fn iba_bien(&self, destino: &str) -> bool {
        #[cfg(test)]
        if SIN_O286.load(Ordering::SeqCst) {
            return false;
        }
        sin_envenenar(&self.0).get(destino).is_some_and(|t| t.elapsed() < VIDA_CIRCUITO_VIVO)
    }
}

// O249: lo de O233, en el envio de mensajes. Si el circuito con un contacto se
// queda mudo, abrir el flujo caduca a los 10 s una vez y otra y arti no pide
// otro mientras se siga intentando. Con una ficha nueva (una vez por envio, y
// dentro del mismo plazo) el envio hace un encuentro nuevo.
#[cfg(test)]
static SIN_O249: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn circuito_del_peer_que_no_contesta(e: &arti_client::Error) -> bool {
    #[cfg(test)]
    if SIN_O249.load(Ordering::SeqCst) {
        return false;
    }
    e.kind() == ErrorKind::RemoteNetworkTimeout
}

/// El mutex es asincrono y no solo protege el `Option`: serializa los envios a
/// un mismo peer, que es obligatorio en cuanto varios mensajes comparten flujo.
/// Dos escrituras concurrentes intercalarian sus prefijos de longitud con el
/// cuerpo de la otra y el receptor leeria basura.
struct PeerLink {
    stream: Option<DataStream>,
    last_used: Instant,
}

type PeerMap = Arc<Mutex<HashMap<String, Arc<AsyncMutex<PeerLink>>>>>;

struct Node {
    runtime: Runtime,
    client: Arc<TorClient<PreferredRuntime>>,
    _service: Arc<RunningOnionService>,
    onion_address: String,
    peers: PeerMap,
    /// Para poder atender peticiones de canal desde los servicios que se
    /// levanten despues del arranque (ver `nativeAddChannelService`).
    callback: Callback,
    /// Servicios onion de canal, por su direccion publicada. Guardar el
    /// `RunningOnionService` es lo que lo mantiene vivo: quitarlo del mapa lo
    /// despublica.
    canales: Mutex<HashMap<String, Arc<RunningOnionService>>>,
    /// Puentes que arti **acepto de verdad**, no los que se le pasaron.
    ///
    /// La comprobacion de Kotlin solo mira la forma de la linea; arti valida la
    /// huella entera. Comprobado en el emulador: una huella de 50 caracteres
    /// hexadecimales paso el filtro de Kotlin, arti la rechazo, y la pantalla
    /// habria dicho "1 puente utilizable" mientras se salia por Tor directo.
    /// Para alguien que configura un puente para esquivar censura, esa
    /// diferencia es justo lo que no puede equivocarse.
    bridges_in_use: usize,
    /// Conexiones de GET abiertas para la siguiente tesela (ver [`tor_http`]).
    reserva_http: ReservaHttp,
    /// Los circuitos del monedero para sincronizar, apartados de los de la
    /// mensajeria (docs/diseno-monedero-monero.md §4.3). Emitir lleva uno
    /// nuevo cada vez ([`tor_peticion_cruda`]).
    aislamiento_monedero: IsolationToken,
    /// Destinos cuyo intento de conexion se quedo a medias (O224): ver [`Soltados`].
    soltados: Soltados,
    /// Destinos de sondeo que acaban de contestar (O286): ver [`Recientes`].
    recientes: Recientes,
}

/// Los cuatro avisos hacia la capa de arriba, desde los hilos de tokio. La
/// frontera JNI los lleva a `ArtiCallback` por la JavaVM ([CallbackJni]); la
/// frontera C (`capi.rs`) por punteros a funcion. El resto del fichero no
/// sabe cual de las dos tiene delante.
trait Retrollamada: Send + Sync {
    fn status(&self, text: &str);
    fn message(&self, data: &[u8]);
    /// Pide a Kotlin la respuesta para una peticion de canal. La respuesta la
    /// construye la capa de arriba (lee la base cifrada, que aqui no existe);
    /// None significa "no contestes nada": el flujo se cierra en silencio, que
    /// es indistinguible de un servicio que ignora ruido.
    fn channel_request(&self, onion: &str, data: &[u8]) -> Option<Vec<u8>>;
    /// Pide a Kotlin la respuesta a una peticion de invitacion (`PCIF`) que
    /// entro por el onion de MENSAJERIA (PrivChat 2.0, el QR compacto). None
    /// no deberia pasar —Kotlin contesta siempre con el mismo tamano, exista
    /// la invitacion o no— pero si pasa, se cierra en silencio como un canal.
    fn invitation_request(&self, data: &[u8]) -> Option<Vec<u8>>;
}

type Callback = Arc<dyn Retrollamada>;

/// Puente para devolver eventos a Kotlin desde los hilos de tokio (JNI).
#[cfg(feature = "jni")]
struct CallbackJni {
    vm: Arc<JavaVM>,
    target: Arc<GlobalRef>,
}

#[cfg(feature = "jni")]
impl Retrollamada for CallbackJni {
    fn status(&self, text: &str) {
        let _ = self.call_status(text);
    }

    fn message(&self, data: &[u8]) {
        let _ = self.call_message(data);
    }

    fn channel_request(&self, onion: &str, data: &[u8]) -> Option<Vec<u8>> {
        match self.call_channel_request(onion, data) {
            Ok(respuesta) => respuesta,
            Err(e) => {
                log::warn!("Callback de canal fallido: {e:#}");
                None
            }
        }
    }

    fn invitation_request(&self, data: &[u8]) -> Option<Vec<u8>> {
        match self.call_invitation_request(data) {
            Ok(respuesta) => respuesta,
            Err(e) => {
                log::warn!("Callback de invitacion fallido: {e:#}");
                None
            }
        }
    }
}

#[cfg(feature = "jni")]
impl CallbackJni {
    fn call_status(&self, text: &str) -> Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        let arg = env.new_string(text)?;
        env.call_method(
            self.target.as_obj(),
            "onStatus",
            "(Ljava/lang/String;)V",
            &[(&arg).into()],
        )?;
        Ok(())
    }

    fn call_message(&self, data: &[u8]) -> Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        let arg = env.byte_array_from_slice(data)?;
        env.call_method(self.target.as_obj(), "onMessage", "([B)V", &[(&arg).into()])?;
        Ok(())
    }

    fn call_invitation_request(&self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut env = self.vm.attach_current_thread()?;
        let arg = env.byte_array_from_slice(data)?;
        let out = env.call_method(
            self.target.as_obj(),
            "onInvitationRequest",
            "([B)[B",
            &[(&arg).into()],
        )?;
        let obj = out.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let arr = JByteArray::from(obj);
        Ok(Some(env.convert_byte_array(&arr)?))
    }

    fn call_channel_request(&self, onion: &str, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut env = self.vm.attach_current_thread()?;
        let onion_j = env.new_string(onion)?;
        let arg = env.byte_array_from_slice(data)?;
        let out = env.call_method(
            self.target.as_obj(),
            "onChannelRequest",
            "(Ljava/lang/String;[B)[B",
            &[(&onion_j).into(), (&arg).into()],
        )?;
        let obj = out.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let arr = JByteArray::from(obj);
        Ok(Some(env.convert_byte_array(&arr)?))
    }
}

/// Instala el proveedor criptografico de rustls para todo el proceso. Hay que
/// hacerlo antes de cualquier TLS o rustls aborta el proceso entero.
fn init_crypto_provider() {
    // Falla si ya habia uno instalado, que es exactamente lo que queremos
    // ignorar: nativeStart puede llamarse mas de una vez.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Atrapa cualquier panic antes de que cruce la frontera FFI.
///
/// Un panic que atraviesa un limite `extern "system"` es comportamiento
/// indefinido; y con `panic = "abort"` seria peor todavia: la app entera se
/// cierra sin explicacion. Se prefiere devolver el valor de fallo y dejar
/// rastro en logcat.
fn catch_jni<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            // Con el motivo, no solo "hubo un panic". Un panic aqui se
            // convierte en "no enviado" para quien llama, asi que si no dice
            // por que, el fallo es mudo: paso justo eso con los ACK, que
            // llamaban a block_on desde dentro del propio runtime y fallaban
            // en silencio mientras todo lo demas parecia funcionar.
            let motivo = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "sin mensaje".to_string());
            log::error!("panic en la frontera JNI de arti: {motivo}");
            fallback
        }
    }
}

/// @param depurable lo mismo que decide si se puentean los logs de arti.
///
/// En release el nivel baja a `warn`, y con el se va el mensaje que anuncia la
/// direccion `.onion` publicada. La direccion no es un secreto —es lo que le
/// das a tus contactos— pero dejarla en el log del sistema deja constancia de
/// que *este* dispositivo levanta *ese* servicio, que es justo el vinculo que
/// un servicio onion existe para no tener. Los avisos y errores siguen: sin
/// ellos, un fallo de arranque seria mudo.
fn init_logging(depurable: bool) {
    let nivel = if depurable { log::LevelFilter::Info } else { log::LevelFilter::Warn };
    #[cfg(target_os = "android")]
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(nivel)
            .with_tag("ArtiNative"),
    );
    // Fuera de Android (el demonio de bots en Linux, o esta maquina al
    // desarrollar) no hay logcat: a stderr, que bajo systemd es journald.
    // Mismo nivel, misma regla sobre que se escribe, y `try_init` porque
    // nativeStart puede llamarse mas de una vez.
    #[cfg(not(target_os = "android"))]
    {
        let _ = env_logger::Builder::new()
            .filter_level(nivel)
            .format_timestamp(None)
            .try_init();
    }
}

/// Recoge una linea formateada por `tracing` y la suelta en logcat al final.
///
/// La capa `fmt` escribe cada evento en varios `write`, asi que se acumula y
/// se emite entera al soltar el escritor: si no, un solo evento de arti
/// saldria partido en cinco lineas de logcat.
struct LogcatWriter(Vec<u8>);

impl std::io::Write for LogcatWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LogcatWriter {
    fn drop(&mut self) {
        let linea = String::from_utf8_lossy(&self.0);
        let linea = linea.trim_end();
        if !linea.is_empty() {
            log::info!("{linea}");
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogcatWriter {
    type Writer = LogcatWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogcatWriter(Vec::new())
    }
}

/// Puentea los logs internos de arti (que usa `tracing`) hacia logcat.
///
/// Solo se activa cuando Kotlin pasa un filtro no vacio, y Kotlin solo lo hace
/// en una build depurable: en release estos mensajes cuentan con que repetidores
/// se habla y a que servicios onion se conecta, que es justo lo que no debe
/// quedar en un log del sistema.
///
/// `filter` va en formato de `tracing_subscriber::filter::Targets`, p. ej.
/// "info" o "warn,tor_dirmgr=info". Si no se puede leer, se cae a "warn" en vez
/// de quedarse sin logs y sin explicacion.
fn init_tracing(filter: &str) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::Layer;

    if filter.is_empty() {
        return;
    }

    let targets: tracing_subscriber::filter::Targets = filter.parse().unwrap_or_else(|e| {
        log::warn!("Filtro de logs de arti invalido ({filter:?}): {e}");
        tracing_subscriber::filter::Targets::new()
            .with_default(tracing_subscriber::filter::LevelFilter::WARN)
    });

    let capa = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        // logcat ya pone su propia marca de tiempo y el hilo.
        .without_time()
        .with_thread_ids(false)
        .with_writer(LogcatWriter(Vec::new()));

    // try_init y no init: nativeStart puede llamarse mas de una vez y el
    // subscriptor global solo se instala el primero.
    let _ = tracing_subscriber::registry()
        .with(capa.with_filter(targets))
        .try_init();
}

#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeStart(
    mut env: JNIEnv,
    _class: JClass,
    state_dir: JString,
    cache_dir: JString,
    hs_seed: JByteArray,
    log_filter: JString,
    bridges: JString,
    pt_binary: JString,
    callback: JObject,
) -> jlong {
    // Antes que nada: los mensajes de arti empiezan a salir en el bootstrap.
    let filtro: String = env
        .get_string(&log_filter)
        .map(Into::into)
        .unwrap_or_default();
    // Kotlin solo manda filtro en una build depurable, asi que sirve de senal
    // para las dos cosas: cuanto cuenta arti y cuanto contamos nosotros.
    init_logging(!filtro.is_empty());
    init_tracing(&filtro);
    init_crypto_provider();
    catch_jni(0, || match start_jni(&mut env, state_dir, cache_dir, hs_seed, bridges, pt_binary, callback) {
        Ok(node) => registrar_nodo(node),
        Err(e) => {
            log::error!("No se pudo arrancar arti: {e:#}");
            0
        }
    })
}

/// Lo que hace falta para arrancar, ya en tipos de Rust: lo rellena la
/// frontera JNI ([start_jni]) o la C (`capi.rs`) y lo consume [start].
struct Arranque {
    state_dir: String,
    cache_dir: String,
    /// La semilla de 32 bytes de la que sale la identidad del servicio onion.
    /// La genera y la guarda Kotlin (cifrada con la clave del PIN); aqui solo se
    /// usa en memoria, y en `Zeroizing`: al soltarla se pone a ceros (lote de
    /// endurecimiento, punto 5). La `Keypair` que arti deriva de ella ya se
    /// borra sola al caer (ed25519-dalek con `zeroize`). Ver el comentario de
    /// la configuracion del keystore.
    seed: Zeroizing<[u8; 32]>,
    /// Lineas de puente separadas por salto de linea, vacio para no usar.
    bridges: String,
    /// Ruta absoluta a liblyrebird.so, el binario de transportes conectables
    /// (vacio en iOS, donde no se puede lanzar un proceso).
    pt_binary: String,
    callback: Callback,
}

#[cfg(feature = "jni")]
fn start_jni(
    env: &mut JNIEnv,
    state_dir: JString,
    cache_dir: JString,
    hs_seed: JByteArray,
    bridges: JString,
    pt_binary: JString,
    callback: JObject,
) -> Result<Node> {
    // La copia que hace JNI del array de Kotlin se borra en cuanto esta en el
    // `Zeroizing` (punto 5); la de Kotlin la borra Kotlin.
    let mut copia = env.convert_byte_array(&hs_seed)?;
    let seed: [u8; 32] = copia
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("la semilla del servicio onion debe ser de 32 bytes"))?;
    let seed = Zeroizing::new(seed);
    copia.zeroize();
    let callback: Callback = Arc::new(CallbackJni {
        vm: Arc::new(env.get_java_vm()?),
        target: Arc::new(env.new_global_ref(callback)?),
    });
    start(Arranque {
        state_dir: env.get_string(&state_dir)?.into(),
        cache_dir: env.get_string(&cache_dir)?.into(),
        seed,
        bridges: env.get_string(&bridges)?.into(),
        pt_binary: env.get_string(&pt_binary).map(Into::into).unwrap_or_default(),
        callback,
    })
}

fn start(arranque: Arranque) -> Result<Node> {
    let Arranque { state_dir, cache_dir, seed, bridges, pt_binary, callback } = arranque;
    clear_onion_service_state(Path::new(&state_dir));
    let hs_keypair = HsIdKeypair::from(ExpandedKeypair::from(&Keypair::from_bytes(&seed)));
    // La semilla ya hizo su trabajo: a ceros antes de seguir (punto 5).
    drop(seed);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        // Los hilos de Tor ceden ante la interfaz.
        //
        // arti vive en el mismo proceso que la app, asi que su trabajo
        // —bootstrap, construir circuitos, criptografia— compite por CPU con el
        // hilo que dibuja. En un movil holgado no se nota; en uno justo, o con
        // el sistema paginando, el resultado es una pantalla que no responde a
        // un toque y Android matando la app por ANR. Nada de lo que hace Tor
        // aqui es mas urgente que atender al usuario: un mensaje que sale medio
        // segundo mas tarde no lo nota nadie, una pulsacion perdida si.
        //
        // 10 es THREAD_PRIORITY_BACKGROUND de Android; el hilo de UI va en -10.
        //
        // El cfg no es adorno: sin el, la caja no compila para el anfitrion y
        // no se pueden pasar los tests de `cargo test`.
        .on_thread_start(|| {
            #[cfg(target_os = "android")]
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
        })
        .build()
        .context("creando el runtime de tokio")?;

    let mut config = TorClientConfig::builder();
    // new_literal y no new: las rutas de Android son absolutas y no deben
    // pasar por la expansion de variables de tor-config.
    config.storage().state_dir(CfgPath::new_literal(PathBuf::from(state_dir)));
    config.storage().cache_dir(CfgPath::new_literal(PathBuf::from(cache_dir)));
    // En Android los directorios de la app ya son privados; la comprobacion
    // de permisos de fs-mistrust no aplica y ademas falla sobre este layout.
    config.storage().permissions().dangerously_trust_everyone();
    // Explicito: toda la mensajeria va a direcciones .onion, asi que el filtro
    // de direcciones tiene que dejarlas pasar.
    config.address_filter().allow_onion_addrs(true);
    // Vanguards en modo Full, que es lo que la documentacion describe desde
    // la 1.x: capa 2 pequena y de larga vida, capa 3 mayor y rotatoria, y el
    // conjunto guardado en `state/vanguards.json`. Con la feature activada
    // pero sin pedirlo, arti 0.45 corre en Lite: sin capa 3 y sin persistir
    // la capa 2, que se muestreaba de nuevo en cada arranque del proceso
    // (auditoria 2026-09, A-2).
    config.vanguards().mode(ExplicitOrAuto::Explicit(VanguardMode::Full));

    // Puentes, si el usuario ha configurado alguno.
    //
    // Un puente **directo** sirve donde esta bloqueada la lista publica de
    // repetidores: no sale en ella, asi que no se puede filtrar por direccion.
    // Lo que no hace es disimular el protocolo. Para eso esta el transporte
    // conectable, que ademas disfraza el trafico, y que aqui se resuelve
    // lanzando `liblyrebird.so` — ver [`declara_transportes`].
    //
    // Una linea mal escrita no debe impedir arrancar: se ignora, se anota y se
    // sigue con las demas. Quedarse sin Tor porque sobra un espacio en un
    // puente seria peor que el problema que el puente resuelve.
    let mut bridges_in_use = 0usize;
    let lineas: Vec<&str> = bridges
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if !lineas.is_empty() {
        let mut validos = 0usize;
        for (n, linea) in lineas.iter().enumerate() {
            // Se admite tanto "Bridge 1.2.3.4:443 HUELLA" como la linea sin el
            // prefijo: es lo que la gente copia de bridges.torproject.org.
            let limpia = linea
                .strip_prefix("Bridge ")
                .or_else(|| linea.strip_prefix("bridge "))
                .unwrap_or(linea);
            match limpia.parse::<BridgeConfigBuilder>() {
                Ok(puente) => {
                    config.bridges().bridges().push(puente);
                    validos += 1;
                }
                Err(e) => {
                    // Solo el numero de linea. El texto del error de arti
                    // **repite la direccion del puente** —comprobado en
                    // `puentes_test::el_error_de_puente_no_repite_la_linea`— y
                    // en release el nivel de log es `warn`, asi que esa
                    // direccion acabaria escrita en logcat. Es justo el rastro
                    // que un puente existe para no dejar: prueba de que este
                    // telefono esquiva censura, y por donde.
                    log::warn!("Linea de puente {} ignorada por invalida", n + 1);
                    // El detalle solo donde ya se esta contando todo.
                    log::info!("Motivo en la linea {}: {e}", n + 1);
                }
            }
        }
        if validos > 0 {
            config.bridges().enabled(BoolOrAuto::Explicit(true));
            bridges_in_use = validos;
            declara_transportes(&mut config, &lineas, &pt_binary);
            log::info!("Usando {validos} puente(s)");
        } else {
            log::warn!("Ninguna linea de puente era valida: se sale por Tor directo");
            config.bridges().enabled(BoolOrAuto::Explicit(false));
        }
    } else {
        // Explicito y no `Auto`. Con la feature `pt-client` compilada, dejarlo
        // en automatico rompe la conexion normal: medido en dispositivo, la
        // autoprueba del circuito onion fallo 4 de 4 con pt-client y paso 3 de 3
        // sin ella, con todo lo demas igual. Ver el fallo 50.
        config.bridges().enabled(BoolOrAuto::Explicit(false));
    }
    // Keystore en memoria, no en disco.
    //
    // Por defecto arti guarda la clave de identidad del servicio onion en
    // `state_dir/keystore`, un fichero que no pasa por nuestra capa de cifrado:
    // quien tuviese el dispositivo podria levantar el mismo .onion aunque no
    // pudiera leer ninguna conversacion. Con el keystore efimero, esa clave
    // solo vive en memoria mientras el proceso corre, y la copia persistente es
    // la semilla que guarda Kotlin bajo el PIN.
    config
        .storage()
        .keystore()
        .enabled(BoolOrAuto::Explicit(true))
        .primary()
        .kind(ExplicitOrAuto::Explicit(ArtiKeystoreKind::Ephemeral));

    let config = config.build().context("construyendo la configuracion")?;

    let peers: PeerMap = Arc::new(Mutex::new(HashMap::new()));

    let (client, service, onion_address) = runtime.block_on(async {
        callback.status("bootstrapping");
        let client = TorClient::create_bootstrapped(config)
            .await
            .context("bootstrap de la red Tor")?;
        callback.status("bootstrapped");

        let svc_config = OnionServiceConfigBuilder::default()
            .nickname("privchat".parse()?)
            .build()
            .context("configuracion del servicio onion")?;

        // Con clave explicita: la identidad del servicio la decide la semilla
        // que nos ha pasado Kotlin, no un fichero de arti.
        let Some((service, rend_requests)) = client
            .launch_onion_service_with_hsid(svc_config, hs_keypair)
            .context("publicando el servicio onion")?
        else {
            return Err(anyhow!("ya hay un servicio onion con ese nickname"));
        };

        let address = service
            .onion_address()
            .ok_or_else(|| anyhow!("el servicio onion no tiene direccion todavia"))?
            // Sin redactar a proposito: esta direccion es justo lo que hay que
            // ensenar al usuario para que la comparta.
            .display_unredacted()
            .to_string();

        // Acepta conexiones entrantes mientras viva el nodo.
        let incoming = callback.clone();
        tokio::spawn(async move {
            let mut streams = Box::pin(handle_rend_requests(rend_requests));
            // Tope de flujos a la vez (M-1). Un servicio onion no sabe quien
            // llama, asi que el limite solo puede ser total; sin permiso el
            // flujo se cierra sin decir nada, que desde fuera es lo mismo que
            // un servicio ocupado.
            let aforo = Arc::new(tokio::sync::Semaphore::new(MAX_FLUJOS_ENTRANTES));
            while let Some(request) = streams.next().await {
                let Ok(permiso) = Arc::clone(&aforo).try_acquire_owned() else {
                    log::warn!("Flujo entrante rechazado: {MAX_FLUJOS_ENTRANTES} ya en curso");
                    continue;
                };
                let incoming = incoming.clone();
                tokio::spawn(async move {
                    let _permiso = permiso;
                    if let Err(e) = serve_stream(request, incoming).await {
                        log::warn!("Flujo entrante descartado: {e:#}");
                    }
                });
            }
        });

        // Cierra los flujos que llevan demasiado tiempo sin usarse. Muere
        // solo, al pararse el runtime cuando se suelta el Node.
        let reaper = Arc::clone(&peers);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REAPER_PERIOD).await;
                reap_idle_peers(&reaper);
            }
        });

        Ok::<_, anyhow::Error>((client, service, address))
    })?;

    callback.status(&format!("online {onion_address}"));
    log::info!("Servicio onion publicado en {onion_address}");

    Ok(Node {
        runtime,
        client,
        _service: service,
        onion_address,
        peers,
        callback,
        canales: Mutex::new(HashMap::new()),
        bridges_in_use,
        reserva_http: Arc::new(Mutex::new(HashMap::new())),
        aislamiento_monedero: IsolationToken::new(),
        soltados: Soltados::nuevo(),
        recientes: Recientes::nuevo(),
    })
}

/// Levanta un servicio onion **de canal** ademas del de mensajeria, con su
/// propia semilla (diseno-canales §3: publicar un canal no puede regalar la
/// direccion de mensajeria ni vincular el canal a la persona).
///
/// El servicio de canal habla SOLO el protocolo de canal: peticion con
/// prefijo de longitud, respuesta que construye Kotlin, por el mismo flujo.
/// Nada de lo que entre por aqui puede llegar a la capa de mensajeria — al
/// ser un servicio separado, la separacion no es un `if`, es estructural.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeAddChannelService<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    seed: JByteArray<'a>,
) -> jni::sys::jstring {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    catch_jni(JObject::null().into_raw(), || {
        let semilla = env.convert_byte_array(&seed).map_err(anyhow::Error::from);
        match semilla.and_then(|s| add_channel_service(&node, &s)) {
            Ok(direccion) => match env.new_string(&direccion) {
                Ok(s) => s.into_raw(),
                Err(_) => JObject::null().into_raw(),
            },
            Err(e) => {
                log::warn!("No se pudo publicar el servicio de canal: {e:#}");
                JObject::null().into_raw()
            }
        }
    })
}

fn add_channel_service(node: &Node, seed: &[u8]) -> Result<String> {
    let seed: Zeroizing<[u8; 32]> = Zeroizing::new(
        seed.try_into()
            .map_err(|_| anyhow!("la semilla del canal debe ser de 32 bytes"))?,
    );
    let keypair = HsIdKeypair::from(ExpandedKeypair::from(&Keypair::from_bytes(&seed)));

    // Apodo determinista por semilla: relanzar el mismo canal reutiliza el
    // mismo, y dos canales distintos no chocan (64 bits de la propia semilla,
    // que ya es aleatoria). Solo se usa dentro de arti; no viaja.
    let hex: String = seed[..8].iter().map(|b| format!("{b:02x}")).collect();
    // Con el apodo y el par ya hechos, la semilla se borra (punto 5).
    drop(seed);
    let apodo = format!("canal{hex}");

    let svc_config = OnionServiceConfigBuilder::default()
        .nickname(apodo.parse()?)
        .build()
        .context("configuracion del servicio de canal")?;

    let callback = node.callback.clone();
    let direccion = node.runtime.block_on(async {
        let Some((service, rend_requests)) = node
            .client
            .launch_onion_service_with_hsid(svc_config, keypair)
            .context("publicando el servicio de canal")?
        else {
            return Err(anyhow!("ya hay un servicio de canal con ese apodo"));
        };

        let direccion = service
            .onion_address()
            .ok_or_else(|| anyhow!("el servicio de canal no tiene direccion todavia"))?
            .display_unredacted()
            .to_string();

        let onion = direccion.clone();
        tokio::spawn(async move {
            let mut streams = Box::pin(handle_rend_requests(rend_requests));
            // Mismo tope que en los mensajes, mas bajo porque una peticion de
            // canal es pequena y espaciada (M-1).
            let aforo = Arc::new(tokio::sync::Semaphore::new(MAX_FLUJOS_CANAL));
            while let Some(request) = streams.next().await {
                let Ok(permiso) = Arc::clone(&aforo).try_acquire_owned() else {
                    log::warn!("Peticion de canal rechazada: {MAX_FLUJOS_CANAL} ya en curso");
                    continue;
                };
                let callback = callback.clone();
                let onion = onion.clone();
                tokio::spawn(async move {
                    let _permiso = permiso;
                    if let Err(e) = serve_canal_stream(request, onion, callback).await {
                        log::warn!("Flujo de canal descartado: {e:#}");
                    }
                });
            }
        });

        node.canales
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(direccion.clone(), service);
        Ok::<_, anyhow::Error>(direccion)
    })?;

    Ok(direccion)
}

/// Despublica un servicio de canal: soltar el `RunningOnionService` retira el
/// descriptor y el acceptor muere al agotarse su cola de rendezvous.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeRemoveChannelService(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    onion: JString,
) -> jboolean {
    let Some(node) = node_ref(handle) else {
        return JNI_FALSE;
    };
    catch_jni(JNI_FALSE, || {
        let Ok(direccion) = env.get_string(&onion) else {
            return JNI_FALSE;
        };
        let direccion: String = direccion.into();
        let quitado = node
            .canales
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&direccion)
            .is_some();
        if quitado { JNI_TRUE } else { JNI_FALSE }
    })
}

/// El flujo entrante de un servicio de canal: peticiones con prefijo de
/// longitud, cada una contestada por Kotlin (que es quien tiene la base) y
/// escrita de vuelta **por el mismo flujo**. El lector queda anonimo: esto es
/// un circuito rendezvous sin identidad, y aqui no se registra nada de el.
async fn serve_canal_stream(
    request: tor_hsservice::StreamRequest,
    onion: String,
    callback: Callback,
) -> Result<()> {
    let mut stream = request.accept(Connected::new_empty()).await?;

    loop {
        let length = match leer_cabecera(&mut stream).await {
            Ok(Some(length)) => length,
            Ok(None) => return Ok(()),
            // El lector ha cerrado su flujo. Un sondeo es de un solo uso, y
            // arti cierra el flujo que se suelta con un END (MISC), que aqui
            // llega como error de lectura: es el final normal, no un fallo, y
            // no se registra (antes era una linea de aviso por cada segmento
            // servido). El flujo que se queda callado si es un error.
            Err(e) if e.downcast_ref::<std::io::Error>().is_some() => return Ok(()),
            Err(e) => return Err(e),
        };
        if length == 0 || length > MAX_CHANNEL_REQUEST_BYTES {
            return Err(anyhow!("peticion de canal fuera de rango: {length}"));
        }

        let body = leer_cuerpo(&mut stream, length as usize).await?;

        // La respuesta la construye Kotlin leyendo la base cifrada; eso es
        // E/S y JNI, asi que fuera de los hilos del reactor.
        let cb = callback.clone();
        let on = onion.clone();
        let respuesta =
            tokio::task::spawn_blocking(move || cb.channel_request(&on, &body)).await?;

        // Sin respuesta (peticion invalida, canal desconocido): cerrar sin
        // decir nada, indistinguible de un servicio que ignora ruido.
        let Some(respuesta) = respuesta else { return Ok(()) };
        if respuesta.is_empty() || respuesta.len() as u32 > MAX_MESSAGE_BYTES {
            return Ok(());
        }
        stream
            .write_all(&(respuesta.len() as u32).to_be_bytes())
            .await?;
        stream.write_all(&respuesta).await?;
        stream.flush().await?;
    }
}

/// Sondea un canal: conecta a su onion, envia la peticion y lee la respuesta
/// por el mismo flujo. Un solo uso — los sondeos son espaciados y cachear el
/// flujo seria mantener una senal de presencia hacia el publicador.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeChannelFetch<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    onion: JString<'a>,
    request: JByteArray<'a>,
) -> jni::sys::jbyteArray {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    catch_jni(JObject::null().into_raw(), || {
        let args = (|| -> Result<(String, Vec<u8>)> {
            Ok((env.get_string(&onion)?.into(), env.convert_byte_array(&request)?))
        })();
        match args.and_then(|(direccion, peticion)| channel_fetch(&node, &direccion, &peticion)) {
            Ok(respuesta) => match env.byte_array_from_slice(&respuesta) {
                Ok(arr) => arr.into_raw(),
                Err(_) => JObject::null().into_raw(),
            },
            Err(e) => {
                // Sin la direccion: a que canal esta suscrito el usuario no
                // tiene por que quedar en logcat.
                log::info!("Sondeo de canal fallido: {e:#}");
                JObject::null().into_raw()
            }
        }
    })
}

/// Pide **otro circuito** con un canal o un directo (O286): lo llama quien
/// mira cuando el que tiene baja por debajo de lo que el directo necesita.
///
/// Abre una conexion con ficha de aislamiento nueva —otro descriptor, otra
/// introduccion, otro encuentro— **sin dejar de usar la que hay**, y solo si
/// entra la deja como la del destino: los sondeos siguientes van por ella. El
/// flujo abierto no se usa; lo que queda es el circuito. Bloquea lo que tarde
/// el encuentro (como mucho PLAZO_CONEXION). `false`: tope de fichas de la
/// hora agotado, o el encuentro no entro; se sigue con el circuito de antes.
fn channel_renew(node: &Node, direccion: &str) -> bool {
    let Some(ficha) = node.soltados.ficha_nueva(direccion) else {
        log::info!("Otro circuito con el canal: tope de la hora agotado; se sigue con el que hay");
        return false;
    };
    node.runtime.block_on(async {
        let intento = move |ficha: IsolationToken| async move {
            let mut prefs = StreamPrefs::new();
            prefs.set_isolation(ficha);
            (ficha, node.client.connect_with_prefs((direccion, VIRTUAL_PORT), &prefs).await)
        };
        // Un encuentro nuevo no siempre se completa (O224: el que no lo ha hecho a los 20 s casi nunca lo hace). Como
        // en el sondeo, a los PLAZO_CONEXION_SONDEO sale otro intento a su lado, con otra ficha, y gana el que entre.
        let resultado = tokio::time::timeout(PLAZO_CONEXION, async {
            let mut intentos = FuturesUnordered::new();
            intentos.push(intento(ficha));
            let mut queda_otro = true;
            let plazo = tokio::time::sleep(PLAZO_CONEXION_SONDEO);
            tokio::pin!(plazo);
            loop {
                tokio::select! {
                    acabado = intentos.next() => match acabado {
                        Some((ganadora, Ok(flujo))) => {
                            // El flujo no se usa: lo que queda es el circuito.
                            drop(flujo);
                            return Some(ganadora);
                        }
                        Some((_, Err(e))) => {
                            log::info!("El otro circuito con el canal no entro: {e:#}");
                            if intentos.is_empty() {
                                return None;
                            }
                        }
                        None => return None,
                    },
                    () = &mut plazo, if queda_otro => {
                        queda_otro = false;
                        if let Some(f) = node.soltados.ficha_nueva(direccion) {
                            log::info!("El otro circuito con el canal tarda: un segundo intento a su lado");
                            intentos.push(intento(f));
                        }
                    }
                }
            }
        })
        .await;
        match resultado {
            Ok(Some(ganadora)) => {
                node.soltados.fijar(direccion, ganadora);
                log::info!("Otro circuito con el canal, listo: los sondeos siguientes van por el");
                true
            }
            Ok(None) => false,
            Err(_) => {
                log::info!("El otro circuito con el canal no entro a tiempo");
                false
            }
        }
    })
}

/// Ver [`channel_renew`]. Bloquea: desde un hilo que pueda esperar.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeChannelRenew(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    onion: JString,
) -> jboolean {
    let Some(node) = node_ref(handle) else {
        return JNI_FALSE;
    };
    catch_jni(JNI_FALSE, || {
        let Ok(direccion) = env.get_string(&onion) else {
            return JNI_FALSE;
        };
        let direccion: String = direccion.into();
        if channel_renew(&node, &direccion) { JNI_TRUE } else { JNI_FALSE }
    })
}

fn channel_fetch(node: &Node, direccion: &str, peticion: &[u8]) -> Result<Vec<u8>> {
    if peticion.is_empty() || peticion.len() as u32 > MAX_CHANNEL_REQUEST_BYTES {
        return Err(anyhow!("peticion de canal fuera de rango"));
    }

    node.runtime.block_on(async {
        // O224/O232: si el plazo vence con arti todavia conectando, el proximo
        // sondeo a este onion no espera solo a ese intento (ver [`Soltados`]).
        let conectando = std::sync::atomic::AtomicBool::new(true);
        let resultado = tokio::time::timeout(CHANNEL_FETCH_TIMEOUT, async {
            // La conexion es una carrera. Sale un intento con la ficha del
            // destino: el circuito que ya haya o, si el sondeo anterior se
            // quedo a medias, el intento que arti sigue teniendo en marcha. Si
            // a los PLAZO_CONEXION_SONDEO no ha entrado NO se abandona: se
            // lanza otro a su lado con ficha nueva (otro descriptor, otra
            // introduccion, otro encuentro) y gana el primero que entre. La
            // conexion lenta acaba entrando, como antes de O224; la colgada ya
            // no retiene a nadie. El plazo del sondeo lo corta todo.
            let intento = move |ficha: Option<IsolationToken>| async move {
                let mut prefs = StreamPrefs::new();
                if let Some(f) = ficha {
                    prefs.set_isolation(f);
                }
                (ficha, node.client.connect_with_prefs((direccion, VIRTUAL_PORT), &prefs).await)
            };
            let (ficha_del_destino, venia_colgado) = node.soltados.al_empezar(direccion);
            // O288: los instantes de este sondeo, para el registro de una build depurable (sin el destino).
            let t0 = Instant::now();
            let mut lanzados = 1usize;
            let mut intentos = FuturesUnordered::new();
            intentos.push(intento(ficha_del_destino));
            // Con el tope de fichas de la hora agotado no salen mas intentos:
            // se espera a los que hay.
            let mut quedan_fichas = true;
            // El sondeo anterior agoto su plazo conectando. El intento de
            // arriba se suma al suyo (si solo era lento, entra); el de ficha
            // nueva sale ya, sin esperar otros 20 s (por si estaba colgado).
            if venia_colgado {
                match node.soltados.ficha_candidata(direccion) {
                    Some(f) => {
                        lanzados += 1;
                        intentos.push(intento(Some(f)))
                    }
                    None => quedan_fichas = false,
                }
            }
            let mut repetido_por_mudo = false;
            // O286: por un circuito que acaba de funcionar, abrir el flujo es cosa de un segundo. Si no ha entrado a
            // los PLAZO_FLUJO_VIVO, el intento de al lado sale ya, sin esperar a que arti lo de por muerto a los 10 s.
            let plazo = tokio::time::sleep(if node.recientes.iba_bien(direccion) { PLAZO_FLUJO_VIVO } else { PLAZO_CONEXION_SONDEO });
            tokio::pin!(plazo);
            let (ganadora, mut stream) = loop {
                tokio::select! {
                    acabado = intentos.next() => match acabado {
                        Some((ficha, Ok(stream))) => break (ficha, stream),
                        Some((_, Err(e))) => {
                            // O233: el circuito que arti tiene por bueno no contesta. Con
                            // una ficha nueva no puede reutilizarlo: encuentro nuevo, una vez.
                            if !repetido_por_mudo && circuito_que_no_contesta(&e) {
                                if let Some(f) = node.soltados.ficha_candidata(direccion) {
                                    log::info!("El circuito con el canal no contesta: se pide otro");
                                    repetido_por_mudo = true;
                                    // Fijada ya: aunque este sondeo no llegue a entrar, el siguiente no vuelve al circuito mudo.
                                    node.soltados.fijar(direccion, f);
                                    lanzados += 1;
                                    intentos.push(intento(Some(f)));
                                    plazo.as_mut().reset(tokio::time::Instant::now() + PLAZO_CONEXION_SONDEO);
                                    continue;
                                }
                            }
                            // Si queda otro intento en marcha, puede entrar el: se le espera.
                            if intentos.is_empty() {
                                return Err(anyhow::Error::from(e).context("conectando con el canal"));
                            }
                        }
                        None => return Err(anyhow!("conectando con el canal: no queda ningun intento")),
                    },
                    () = &mut plazo, if quedan_fichas => match node.soltados.ficha_candidata(direccion) {
                        Some(f) => {
                            lanzados += 1;
                            intentos.push(intento(Some(f)));
                            plazo.as_mut().reset(tokio::time::Instant::now() + PLAZO_CONEXION_SONDEO);
                        }
                        None => quedan_fichas = false,
                    },
                }
            };
            // La ficha que queda es la del intento que entro: el sondeo
            // siguiente va por ese circuito y no abre otro.
            if let Some(f) = ganadora {
                if ganadora != ficha_del_destino {
                    node.soltados.fijar(direccion, f);
                }
            }
            drop(intentos);
            conectando.store(false, Ordering::SeqCst);
            let t_flujo = t0.elapsed();
            write_message(&mut stream, peticion).await?;

            let mut header = [0u8; 4];
            stream
                .read_exact(&mut header)
                .await
                .context("leyendo la cabecera de la respuesta")?;
            let t_cabecera = t0.elapsed();
            let length = u32::from_be_bytes(header);
            if length == 0 || length > MAX_MESSAGE_BYTES {
                return Err(anyhow!("respuesta de canal fuera de rango: {length}"));
            }
            let mut body = vec![0u8; length as usize];
            stream
                .read_exact(&mut body)
                .await
                .context("leyendo la respuesta del canal")?;
            // Este destino acaba de contestar: su circuito va (O286, ver [`Recientes`]).
            node.recientes.contesto(direccion);
            // A nivel informativo: solo se escribe en una build depurable (en release el registro empieza en aviso).
            log::info!(
                "Sondeo de canal: flujo abierto a los {} ms, cabecera a los {} ms, {} B a los {} ms, {} intento(s)",
                t_flujo.as_millis(),
                t_cabecera.as_millis(),
                body.len(),
                t0.elapsed().as_millis(),
                lanzados
            );
            Ok::<_, anyhow::Error>(body)
        })
        .await;
        if resultado.is_err() && conectando.load(Ordering::SeqCst) {
            node.soltados.colgado(direccion);
        }
        resultado.context("el sondeo del canal agoto su tiempo")?
    })
}

/// Cierra los flujos ociosos y olvida los peers que ya no tienen ninguno.
///
/// Usa `try_lock` a proposito: si un envio esta usando ese enlace justo ahora,
/// no esta ocioso y no hay nada que segar. Bloquear aqui solo serviria para
/// que el segador compitiese con los envios.
fn reap_idle_peers(peers: &PeerMap) {
    let links: Vec<(String, Arc<AsyncMutex<PeerLink>>)> = {
        let map = sin_envenenar(peers);
        map.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect()
    };

    let mut vacios = Vec::new();
    for (address, link) in links {
        let Ok(mut link) = link.try_lock() else { continue };
        if link.last_used.elapsed() > PEER_IDLE_TIMEOUT {
            link.stream = None;
            vacios.push(address);
        }
    }

    if vacios.is_empty() {
        return;
    }
    let mut map = sin_envenenar(peers);
    for address in vacios {
        // Solo se quita si nadie mas lo tiene cogido: entre el try_lock de
        // arriba y este punto puede haber entrado un envio nuevo, y quitarlo
        // dejaria dos enlaces vivos para el mismo peer, que es justo lo que el
        // mutex por peer evita.
        if map.get(&address).is_some_and(|l| Arc::strong_count(l) == 1) {
            map.remove(&address);
        }
    }
}

/// Borra el estado persistido del servicio onion antes de arrancarlo.
///
/// Con el keystore efimero las claves de los puntos de introduccion mueren con
/// el proceso, pero arti sigue guardando en `hss/` las referencias a esas
/// claves y el descriptor publicado. Al arrancar otra vez se encuentra ese
/// estado sin sus claves, lo registra como bug propio ("missing previous key")
/// y regenera los puntos de introduccion de todas formas. Dejandole el
/// directorio limpio, estado y keystore dicen lo mismo.
///
/// No se pierde nada aprovechable: los puntos de introduccion son efimeros por
/// diseno, y los registros de replay que se van son los de unas claves que ya
/// no existen, asi que no protegian de nada. **No** se toca `state/`, donde
/// viven los guards: esos si deben persistir, porque rotarlos a cada arranque
/// multiplicaria las oportunidades de acabar tras un guard hostil.
fn clear_onion_service_state(state_dir: &Path) {
    let hss = state_dir.join("hss");
    if !hss.exists() {
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(&hss) {
        log::warn!("No se pudo limpiar el estado del servicio onion: {e}");
    }
}

/// Se aceptan todos los flujos del servicio sin mirar el puerto virtual: el
/// tipo que haria falta para inspeccionarlo vive en un crate interno de arti,
/// y no hace falta para ser correcto. Cualquier cosa que no sea un mensaje de
/// PrivChat no pasa el prefijo de longitud y se descarta unas lineas mas
/// abajo, sin llegar a la capa de mensajeria.
async fn serve_stream(request: tor_hsservice::StreamRequest, callback: Callback) -> Result<()> {
    let mut stream = request.accept(Connected::new_empty()).await?;

    // En bucle porque el emisor reutiliza el flujo. Un emisor que envie un
    // solo mensaje y cierre tambien vale: el cierre llega como EOF limpio en
    // la cabecera del siguiente y se sale sin error.
    loop {
        let Some(length) = leer_cabecera(&mut stream).await? else {
            return Ok(());
        };
        if length == 0 || length > MAX_MESSAGE_BYTES {
            return Err(anyhow!("longitud de mensaje fuera de rango: {length}"));
        }

        let body = leer_cuerpo(&mut stream, length as usize).await?;

        // PrivChat 2.0: una peticion de invitacion (el resto de un QR
        // compacto). Se distingue de un sobre por sus cuatro primeros bytes
        // —un sobre empieza por su version, y «P» es 0x50— y por su talla
        // fija de 64. Se contesta POR EL MISMO FLUJO, como una peticion de
        // canal; lo demas sigue el camino de siempre hacia la mensajeria.
        // Quien pregunta es un circuito rendezvous anonimo: aqui no se
        // registra nada de el.
        if body.len() == INVITATION_REQUEST_BYTES && body.starts_with(b"PCIF") {
            let cb = callback.clone();
            let respuesta = tokio::task::spawn_blocking(move || cb.invitation_request(&body)).await?;
            let Some(respuesta) = respuesta else { return Ok(()) };
            if respuesta.is_empty() || respuesta.len() as u32 > MAX_MESSAGE_BYTES {
                return Ok(());
            }
            stream
                .write_all(&(respuesta.len() as u32).to_be_bytes())
                .await?;
            stream.write_all(&respuesta).await?;
            stream.flush().await?;
            continue;
        }
        callback.message(&body);
    }
}

/// Declara los transportes conectables que piden las lineas de puente.
///
/// Un puente con transporte lleva su nombre delante:
///
/// ```text
/// obfs4 198.51.100.2:443 HUELLA cert=... iat-mode=0
/// ```
///
/// arti no adivina de donde sacar ese transporte: hay que decirle **que binario
/// lo implementa**. Aqui se declara uno solo, `liblyrebird.so`, para todos los
/// que aparezcan, porque lyrebird los trae todos dentro (obfs4, snowflake,
/// meek_lite, webtunnel).
///
/// ## Por que un ejecutable y no una libreria
///
/// No hay implementacion de estos transportes en Rust puro. `tor-ptmgr` —la
/// crate oficial del Tor Project— lanza un proceso externo y habla con el el
/// protocolo PT por su entrada y salida estandar; el binario abre un SOCKS5 en
/// localhost y arti sale por ahi. Es el mecanismo **previsto**, no un apaño, y
/// es el mismo que usa Orbot.
///
/// El binario se llama `liblyrebird.so` y viaja en `jniLibs` por una razon
/// tecnica: desde Android 10 una aplicacion no puede ejecutar nada de su
/// directorio de datos, y el unico sitio del que si puede es
/// `nativeLibraryDir`, que solo recibe ficheros con esa forma de nombre.
///
/// `run_on_startup(false)`: se lanza solo cuando hace falta. Si nadie configura
/// un puente con transporte, el proceso de Go **no llega a existir**.
/// Sin la feature `pt` (iOS: no se puede lanzar un proceso, asi que lyrebird
/// no existe) los puentes son solo directos y esto no declara nada.
#[cfg(not(feature = "pt"))]
fn declara_transportes(_config: &mut TorClientConfigBuilder, _lineas: &[&str], _pt_binary: &str) {
    log::info!("Transportes conectables no compilados: solo puentes directos");
}

#[cfg(feature = "pt")]
fn declara_transportes(
    config: &mut TorClientConfigBuilder,
    lineas: &[&str],
    pt_binary: &str,
) {
    // Que transportes pide el usuario, sin repetir. El primer campo de la linea
    // es un nombre de transporte cuando **no** tiene la forma direccion:puerto.
    let mut nombres: Vec<PtTransportName> = Vec::new();
    for linea in lineas {
        let limpia = linea
            .strip_prefix("Bridge ")
            .or_else(|| linea.strip_prefix("bridge "))
            .unwrap_or(linea);
        let Some(primero) = limpia.split_whitespace().next() else {
            continue;
        };
        // "1.2.3.4:443" y "[::1]:443" acaban en :puerto; un transporte no.
        if primero.rsplit(':').next().is_some_and(|p| p.parse::<u16>().is_ok()) {
            continue;
        }
        if let Ok(nombre) = primero.parse::<PtTransportName>() {
            if !nombres.contains(&nombre) {
                nombres.push(nombre);
            }
        }
    }
    if nombres.is_empty() {
        return;
    }

    if pt_binary.is_empty() {
        // No deberia pasar: Kotlin siempre manda la ruta. Si pasa, mas vale
        // quedarse sin esos puentes que arrancar fingiendo que hay transporte.
        log::warn!("Se piden transportes conectables pero no hay binario");
        return;
    }

    let mut transporte = TransportConfigBuilder::default();
    transporte.protocols(nombres.clone());
    // Dos formas de tener transporte, y la diferencia es de sistema operativo:
    //
    // - **Gestionado** (Android, Windows, Linux, macOS): se le da la RUTA del
    //   binario y arti lo lanza como proceso hijo cuando hace falta.
    // - **No gestionado** (iPhone): iOS no deja lanzar procesos, asi que el
    //   MISMO lyrebird corre dentro de la app como biblioteca y aqui solo se
    //   dice donde esta escuchando ya. Kotlin lo manda como
    //   `socks:127.0.0.1:<puerto>` (docs/diseno-puentes-apple.md).
    match pt_binary.strip_prefix("socks:") {
        Some(direccion) => match direccion.parse::<std::net::SocketAddr>() {
            Ok(addr) => {
                transporte.proxy_addr(addr);
            }
            Err(e) => {
                log::warn!("Direccion de transporte no gestionado invalida: {e}");
                return;
            }
        },
        None => {
            transporte
                .path(CfgPath::new_literal(pt_binary))
                .run_on_startup(false);
        }
    }
    config.bridges().transports().push(transporte);
    // Los nombres no son secretos —son publicos y los hay contados— pero la
    // cuenta y el orden si dirian algo del usuario, asi que solo el numero.
    log::info!("{} transporte(s) conectable(s) declarado(s)", nombres.len());
}

/// Cuantos puentes acepto arti, no cuantos se le pidieron.
///
/// Devuelve 0 tanto si no se configuro ninguno como si se configuraron y todos
/// resultaron invalidos. Los dos casos significan lo mismo para quien pregunta:
/// **este cliente esta saliendo por Tor directo**. Ver [`Node::bridges_in_use`].
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeBridgesInUse(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jni::sys::jint {
    match node_ref(handle) {
        Some(node) => node.bridges_in_use as jni::sys::jint,
        None => 0,
    }
}

/// Hace un POST HTTP **a traves de Tor**, para refrescar los puentes desde moat
/// sin que el observador local vea una conexion a bridges.torproject.org.
///
/// Con `use_tls = true` conecta al host clearnet por el circuito (necesita un
/// nodo de salida) y valida el certificado. Con `use_tls = false` conecta a un
/// servicio `.onion` y habla HTTP en claro: el propio Tor ya cifra y autentica
/// el destino por su clave onion, y ademas no hace falta salida —lo que evita el
/// `RESOLVEFAILED` de un exit con DNS roto, y encaja con nuestra config, que es
/// onion-only—.
///
/// Devuelve el cuerpo de la respuesta como cadena, o null si no hay circuito o
/// algo falla. El parseo del JSON se deja a Kotlin.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeTorHttpPost<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    host: JString<'a>,
    port: jni::sys::jint,
    use_tls: jboolean,
    path: JString<'a>,
    content_type: JString<'a>,
    body: JString<'a>,
) -> jni::sys::jstring {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    catch_jni(JObject::null().into_raw(), || {
        let args = (|| -> Result<(String, String, String, String, u16)> {
            Ok((
                env.get_string(&host)?.into(),
                env.get_string(&path)?.into(),
                env.get_string(&content_type)?.into(),
                env.get_string(&body)?.into(),
                u16::try_from(port).context("puerto fuera de rango")?,
            ))
        })();
        match args.and_then(|(h, p, ct, b, puerto)| tor_http_post(&node, h, puerto, use_tls != JNI_FALSE, p, ct, b)) {
            Ok(cuerpo) => match env.new_string(&cuerpo) {
                Ok(s) => s.into_raw(),
                Err(_) => JObject::null().into_raw(),
            },
            Err(e) => {
                // Sin la URL ni el cuerpo: el detalle de una peticion a moat no
                // tiene por que quedar en logcat.
                log::warn!("Fetch de puentes por Tor fallido: {e:#}");
                JObject::null().into_raw()
            }
        }
    })
}

/// GET HTTP **a traves de Tor**: la comprobacion de version nueva del APK
/// directo (lote de endurecimiento, punto 4) y las teselas del mapa en linea
/// (docs/diseno-lugar-en-mapa.md §7.2). Mismo camino que el POST de moat, sin
/// cuerpo, pero con **bytes** de vuelta: `[codigo u16 big-endian] ++ cuerpo`.
/// Un 404 es una respuesta (las teselas lo recuerdan un dia); null es «no hubo
/// respuesta entera». Sin cookies; `User-Agent` solo si Kotlin lo pasa.
#[cfg(feature = "jni")]
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeTorHttpGet<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    host: JString<'a>,
    port: jni::sys::jint,
    use_tls: jboolean,
    path: JString<'a>,
    accept: JString<'a>,
    user_agent: JString<'a>,
    tope: jni::sys::jint,
    plazo_ms: jni::sys::jint,
) -> jni::sys::jbyteArray {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    catch_jni(JObject::null().into_raw(), || {
        let args = (|| -> Result<(String, String, String, String, u16)> {
            Ok((
                env.get_string(&host)?.into(),
                env.get_string(&path)?.into(),
                env.get_string(&accept)?.into(),
                env.get_string(&user_agent)?.into(),
                u16::try_from(port).context("puerto fuera de rango")?,
            ))
        })();
        let resultado = args.and_then(|(h, p, a, ua, puerto)| {
            let op = OpcionesGet::nuevas(a, ua, tope.max(0) as u64, plazo_ms.max(0) as u64)?;
            tor_http_get(&node, h, puerto, use_tls != JNI_FALSE, p, &op)
        });
        match resultado {
            Ok(bytes) => match env.byte_array_from_slice(&bytes) {
                Ok(a) => a.into_raw(),
                Err(_) => JObject::null().into_raw(),
            },
            Err(e) => {
                // Sin la URL: que zona del mapa se miraba no tiene por que
                // quedar en logcat.
                log::warn!("GET por Tor fallido: {}", e.root_cause());
                JObject::null().into_raw()
            }
        }
    })
}

/// Tope de la respuesta de un nodo de Monero: `getblocks.bin` trae varios MB
/// por peticion (docs/diseno-monedero-monero.md §4.1); lo mismo que la pieza
/// nativa del monedero.
const MAX_RESPUESTA_MONEDERO: u64 = 64 * 1024 * 1024;

/// Plazo maximo de una peticion del monedero, aunque wallet2 pida mas.
const ESPERA_MONEDERO_MAX: Duration = Duration::from_secs(300);

/// Para que es una peticion cruda del monedero (`MoneroNativo.PARA_*`).
const PARA_EMITIR: i32 = 1;

/// Peticion **cruda** por Tor para el monedero de Monero
/// (docs/diseno-monedero-monero.md §4.1): wallet2 arma la peticion HTTP entera
/// y aqui solo se lleva y se trae. Solo a direcciones `.onion` (D5: nunca
/// clearnet), en circuitos apartados de la mensajeria: los de sincronizar
/// comparten un aislamiento propio y cada emision lleva uno nuevo (§4.3), asi
/// que el nodo que recibe la transaccion no tiene por que ser el circuito que
/// sabe que bloques se pidieron. Devuelve la respuesta entera (cabeceras y
/// cuerpo) o null.
#[cfg(feature = "jni")]
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeTorPeticionCruda<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    host: JString<'a>,
    port: jni::sys::jint,
    peticion: JByteArray<'a>,
    tope: jni::sys::jint,
    plazo_ms: jni::sys::jint,
    para: jni::sys::jint,
) -> jni::sys::jbyteArray {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    catch_jni(JObject::null().into_raw(), || {
        let args = (|| -> Result<(String, u16, Vec<u8>)> {
            Ok((
                env.get_string(&host)?.into(),
                u16::try_from(port).context("puerto fuera de rango")?,
                env.convert_byte_array(&peticion)?,
            ))
        })();
        let resultado = args.and_then(|(h, puerto, p)| {
            tor_peticion_cruda(&node, &h, puerto, &p, tope.max(0) as u64, plazo_ms.max(0) as u64, para)
        });
        match resultado {
            Ok(bytes) => match env.byte_array_from_slice(&bytes) {
                Ok(a) => a.into_raw(),
                Err(_) => JObject::null().into_raw(),
            },
            Err(e) => {
                // Sin el nodo ni la peticion: que se pidio no va a logcat.
                log::warn!("Peticion del monedero por Tor fallida: {}", e.root_cause());
                JObject::null().into_raw()
            }
        }
    })
}

/// Veces que se intenta conectar con el nodo en una peticion del monedero, y
/// pausa entre una y otra (docs/diseno-monedero-monero.md §17.2). Medido por Tor
/// real: con un token de aislamiento nuevo, la conexion falla la mitad de las
/// veces en pocos segundos («Unable to download hidden service descriptor»).
const INTENTOS_CONEXION_MONEDERO: u32 = 6;
const PAUSA_CONEXION_MONEDERO: Duration = Duration::from_secs(2);

/// Conecta reintentando dentro de `plazo`, en total. **Solo la conexion**: hasta
/// que hay flujo no se ha escrito nada, asi que repetirla no puede mandar dos
/// veces una transaccion. Se rinde con el ultimo error.
async fn conectar_con_reintentos<T, E, F, Fut>(plazo: Duration, intentos: u32, pausa: Duration, mut conectar: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    let hasta = tokio::time::Instant::now() + plazo;
    let mut ultimo = anyhow!("conectar por Tor no termino a tiempo");
    for intento in 0..intentos {
        if intento > 0 {
            tokio::time::sleep_until(hasta.min(tokio::time::Instant::now() + pausa)).await;
        }
        let queda = hasta.saturating_duration_since(tokio::time::Instant::now());
        if queda.is_zero() {
            break;
        }
        match tokio::time::timeout(queda, conectar()).await {
            Ok(Ok(flujo)) => return Ok(flujo),
            Ok(Err(e)) => ultimo = anyhow::Error::new(e).context("conectando por Tor"),
            Err(_) => ultimo = anyhow!("conectar por Tor no termino a tiempo"),
        }
    }
    Err(ultimo)
}

/// El camino de [`nativeTorPeticionCruda`].
pub(crate) fn tor_peticion_cruda(
    node: &Node,
    host: &str,
    port: u16,
    peticion: &[u8],
    tope: u64,
    plazo_ms: u64,
    para: i32,
) -> Result<Vec<u8>> {
    if !host.ends_with(".onion") {
        return Err(anyhow!("el monedero solo habla con .onion"));
    }
    validar_peticion(host, "/")?;
    if peticion.len() > MAX_RESPUESTA_MONEDERO as usize {
        return Err(anyhow!("peticion demasiado grande"));
    }
    let tope = if tope == 0 { MAX_RESPUESTA_MONEDERO } else { tope.min(MAX_RESPUESTA_MONEDERO) };
    let plazo = if plazo_ms == 0 {
        ESPERA_MONEDERO_MAX
    } else {
        Duration::from_millis(plazo_ms).min(ESPERA_MONEDERO_MAX)
    };
    let mut prefs = StreamPrefs::new();
    if para == PARA_EMITIR {
        prefs.set_isolation(IsolationToken::new());
    } else {
        prefs.set_isolation(node.aislamiento_monedero);
    }
    node.runtime.block_on(async {
        // El mismo token en todos los intentos: arti guarda por token lo que ya
        // sabe del servicio onion, y cada intento aprovecha lo del anterior.
        let mut stream = conectar_con_reintentos(ESPERA_CONEXION_HTTP, INTENTOS_CONEXION_MONEDERO, PAUSA_CONEXION_MONEDERO, || {
            node.client.connect_with_prefs((host, port), &prefs)
        })
        .await?;
        tokio::time::timeout(plazo, async {
            stream.write_all(peticion).await.context("escribiendo la peticion")?;
            stream.flush().await.context("enviando la peticion")?;
            let mut salida = Vec::new();
            let mut trozo = vec![0u8; TROZO_LECTURA];
            loop {
                let n = stream.read(&mut trozo).await.context("leyendo la respuesta")?;
                if n == 0 {
                    break;
                }
                if salida.len() as u64 + n as u64 > tope + MAX_CABECERAS_HTTP {
                    return Err(anyhow!("respuesta del nodo demasiado grande"));
                }
                salida.extend_from_slice(&trozo[..n]);
            }
            Ok(salida)
        })
        .await
        .context("el nodo no contesto a tiempo")?
    })
}

/// El HTTP(S)-sobre-Tor de [`nativeTorHttpPost`]: un POST con cuerpo.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tor_http_post(
    node: &Node,
    host: String,
    port: u16,
    use_tls: bool,
    path: String,
    content_type: String,
    body: String,
) -> Result<String> {
    let op = OpcionesHttp {
        accept: "*/*".into(),
        user_agent: String::new(),
        tope_cuerpo: MAX_RESPUESTA_MOAT,
        plazo: ESPERA_MOAT,
        estricto: false,
    };
    let (codigo, cuerpo) = tor_http(node, "POST", host, port, use_tls, path, Some((content_type, body)), &op)?;
    if codigo != 200 {
        return Err(anyhow!("moat respondio {codigo}"));
    }
    Ok(String::from_utf8_lossy(&cuerpo).into_owned())
}

/// Como se pide y que se acepta de vuelta.
pub(crate) struct OpcionesHttp {
    accept: String,
    /// Vacio = sin cabecera `User-Agent`.
    user_agent: String,
    tope_cuerpo: u64,
    plazo: Duration,
    /// Con `Content-Length`, el cuerpo tiene que medir eso exactamente, y un
    /// cuerpo de mas del tope es un error, no un recorte. Lo usa el GET: una
    /// tesela a medias no puede pasar por buena (§12, «tesela hostil»). El
    /// POST de moat se queda como estaba.
    estricto: bool,
}

/// Las opciones del GET, ya recortadas a los topes de la frontera y sin nada
/// que permita colar cabeceras (un CR o LF en `Accept` o `User-Agent`).
pub(crate) struct OpcionesGet(OpcionesHttp);

impl OpcionesGet {
    pub(crate) fn nuevas(accept: String, user_agent: String, tope: u64, plazo_ms: u64) -> Result<Self> {
        for v in [&accept, &user_agent] {
            if v.len() > 256 || v.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(anyhow!("cabecera invalida"));
            }
        }
        let tope = if tope == 0 { MAX_CUERPO_GET } else { tope.min(MAX_CUERPO_GET) };
        let plazo = if plazo_ms == 0 { ESPERA_GET_MAX } else { Duration::from_millis(plazo_ms).min(ESPERA_GET_MAX) };
        let accept = if accept.is_empty() { "*/*".to_string() } else { accept };
        Ok(OpcionesGet(OpcionesHttp { accept, user_agent, tope_cuerpo: tope, plazo, estricto: true }))
    }
}

/// El GET por Tor: `[codigo u16 BE] ++ cuerpo`.
pub(crate) fn tor_http_get(node: &Node, host: String, port: u16, use_tls: bool, path: String, op: &OpcionesGet) -> Result<Vec<u8>> {
    let (codigo, cuerpo) = tor_http(node, "GET", host, port, use_tls, path, None, &op.0)?;
    Ok(con_codigo(codigo, cuerpo))
}

fn con_codigo(codigo: u16, cuerpo: Vec<u8>) -> Vec<u8> {
    let mut salida = Vec::with_capacity(cuerpo.len() + 2);
    salida.extend_from_slice(&codigo.to_be_bytes());
    salida.extend_from_slice(&cuerpo);
    salida
}

/// Lo que no puede ir en la linea de peticion ni en `Host`: un salto de linea
/// colaria cabeceras; un espacio partiria la linea.
fn validar_peticion(host: &str, path: &str) -> Result<()> {
    if host.is_empty() || host.len() > 255 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return Err(anyhow!("host invalido"));
    }
    if !path.starts_with('/') || path.len() > 2048 || path.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(anyhow!("ruta invalida"));
    }
    Ok(())
}

/// HTTP(S)-sobre-Tor, comun al POST de moat y al GET (version nueva, teselas).
/// Conecta por el circuito de arti, opcionalmente hace TLS con las CA
/// publicas, y habla HTTP/1.1. Sin cuerpo no manda `Content-Type` ni
/// `Content-Length`. Conectar (o el rendezvous del .onion) tiene su tope; el
/// plazo de [`OpcionesHttp`] cubre el TLS y la respuesta.
///
/// **El GET mantiene la conexion abierta** (decision del 25-10-2026): en vez
/// de un flujo nuevo por tesela —con su BEGIN/CONNECTED por el circuito y,
/// en https, su TLS— la respuesta se lee hasta su `Content-Length` y el
/// flujo vuelve a [`ReservaHttp`] para la siguiente peticion al mismo
/// destino, por el mismo circuito. Nada mas cambia: los mismos topes de
/// bytes, los mismos plazos y como mucho cuatro a la vez (las mismas que
/// deja el mapa). Si el servidor dice `Connection: close`, contesta sin
/// longitud o troceado, o sobra algo, el flujo se cierra como antes. Una
/// conexion guardada que el servidor ya cerro se detecta porque no contesta
/// nada, y entonces la peticion (un GET, idempotente) sale por una nueva. El
/// POST de moat sigue con `Connection: close`.
#[allow(clippy::too_many_arguments)]
fn tor_http(
    node: &Node,
    metodo: &str,
    host: String,
    port: u16,
    use_tls: bool,
    path: String,
    cuerpo: Option<(String, String)>,
    op: &OpcionesHttp,
) -> Result<(u16, Vec<u8>)> {
    validar_peticion(&host, &path)?;
    let reutilizar = cuerpo.is_none() && op.estricto;
    let peticion = peticion_http(metodo, &host, &path, cuerpo.as_ref(), op, !reutilizar);
    let clave: ClaveHttp = (host.clone(), port, use_tls);

    node.runtime.block_on(async {
        if reutilizar {
            if let Some(flujo) = tomar_libre(&node.reserva_http, &clave) {
                match tokio::time::timeout(op.plazo, intercambio_reutilizable(flujo, peticion.as_bytes(), op)).await {
                    Ok(Ok((crudo, libre))) => {
                        let r = respuesta_http(&crudo, op.tope_cuerpo, op.estricto).context("respuesta HTTP ilegible");
                        if let (Ok(_), Some(f)) = (&r, libre) {
                            devolver_libre(&node.reserva_http, clave.clone(), f);
                        }
                        return r;
                    }
                    // El servidor la cerro mientras esperaba: por una nueva.
                    Ok(Err(e)) if e.downcast_ref::<CerradaSinRespuesta>().is_some() => {}
                    Ok(Err(e)) => return Err(e),
                    Err(_) => return Err(anyhow!("no contesto a tiempo")),
                }
            }
        }
        // Conectar tiene su propio tope: el primer flujo a un .onion lleva el
        // descriptor, la introduccion y el rendezvous (15,6 s medidos en frio
        // desde Windows en la fase 0 de docs/diseno-lugar-en-mapa.md). Con un
        // plazo de 20 s para todo, cada intento se cancelaba a medias y el
        // siguiente volvia a empezar: ninguna tesela llegaba nunca. El plazo de
        // quien llama cubre lo que va despues: el TLS y la respuesta.
        let stream = tokio::time::timeout(ESPERA_CONEXION_HTTP, node.client.connect((host.as_str(), port)))
            .await
            .context("conectar por Tor no termino a tiempo")?
            .context("conectando por Tor")?;
        tokio::time::timeout(op.plazo, async {
            let crudo: Box<dyn FlujoHttp> = if use_tls {
                // Validar el certificado con las CA raiz de webpki: sin ello un MitM
                // podria entregar los puentes que quisiera, justo lo que no se puede
                // permitir en el fetch de puentes (ni una tesela falsa en el mapa).
                let roots = rustls::RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                };
                let tls_config = Arc::new(
                    rustls::ClientConfig::builder()
                        .with_root_certificates(roots)
                        .with_no_client_auth(),
                );
                let server_name = rustls::pki_types::ServerName::try_from(host.clone())
                    .context("nombre de host invalido para TLS")?;
                let conector = futures_rustls::TlsConnector::from(tls_config);
                let tls = conector
                    .connect(server_name, stream)
                    .await
                    .context("handshake TLS")?;
                Box::new(tls) as Box<dyn FlujoHttp>
            } else {
                // Sin TLS: destino .onion, ya cifrado y autenticado por Tor.
                Box::new(stream) as Box<dyn FlujoHttp>
            };

            if reutilizar {
                let (crudo, libre) = intercambio_reutilizable(crudo, peticion.as_bytes(), op).await?;
                let r = respuesta_http(&crudo, op.tope_cuerpo, op.estricto).context("respuesta HTTP ilegible");
                if let (Ok(_), Some(f)) = (&r, libre) {
                    devolver_libre(&node.reserva_http, clave.clone(), f);
                }
                r
            } else {
                let crudo = intercambio_http(crudo, peticion.as_bytes(), op.tope_cuerpo + MAX_CABECERAS_HTTP, op.estricto).await?;
                respuesta_http(&crudo, op.tope_cuerpo, op.estricto).context("respuesta HTTP ilegible")
            }
        })
        .await
        .context("no contesto a tiempo")?
    })
}

/// Un flujo HTTP que se puede guardar: el TLS del clearnet o el flujo en claro
/// de un `.onion`, los dos detras de la misma caja.
trait FlujoHttp: futures::AsyncRead + futures::AsyncWrite + Unpin + Send {}
impl<T: futures::AsyncRead + futures::AsyncWrite + Unpin + Send> FlujoHttp for T {}

/// Destino de una conexion guardada: host, puerto y si es TLS.
type ClaveHttp = (String, u16, bool);

struct FlujoLibre {
    desde: Instant,
    flujo: Box<dyn FlujoHttp>,
}

/// Las conexiones de GET abiertas, por destino. Viven en el [`Node`]: al parar
/// o rehacer Tor se cierran todas con el.
type ReservaHttp = Arc<Mutex<HashMap<ClaveHttp, Vec<FlujoLibre>>>>;

/// Una conexion guardada contesto con nada: el servidor la habia cerrado.
#[derive(Debug)]
struct CerradaSinRespuesta;

impl std::fmt::Display for CerradaSinRespuesta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("la conexion se cerro sin contestar")
    }
}

impl std::error::Error for CerradaSinRespuesta {}

fn tomar_libre(reserva: &ReservaHttp, clave: &ClaveHttp) -> Option<Box<dyn FlujoHttp>> {
    let mut m = sin_envenenar(reserva);
    let v = m.get_mut(clave)?;
    v.retain(|f| f.desde.elapsed() < ESPERA_LIBRE_HTTP);
    let flujo = v.pop().map(|f| f.flujo);
    if v.is_empty() {
        m.remove(clave);
    }
    flujo
}

/// Guarda [flujo] para la siguiente peticion. Hay que llamarla dentro del
/// runtime: si nadie la vuelve a pedir en [`ESPERA_LIBRE_HTTP`], una tarea la
/// cierra, para que no quede un flujo abierto con el servidor sin motivo.
fn devolver_libre(reserva: &ReservaHttp, clave: ClaveHttp, flujo: Box<dyn FlujoHttp>) {
    {
        let mut m = sin_envenenar(reserva);
        let v = m.entry(clave.clone()).or_default();
        v.retain(|f| f.desde.elapsed() < ESPERA_LIBRE_HTTP);
        if v.len() >= MAX_LIBRES_HTTP {
            return;
        }
        v.push(FlujoLibre { desde: Instant::now(), flujo });
    }
    let reserva = Arc::clone(reserva);
    tokio::spawn(async move {
        tokio::time::sleep(ESPERA_LIBRE_HTTP + Duration::from_secs(1)).await;
        let mut m = sin_envenenar(&reserva);
        if let Some(v) = m.get_mut(&clave) {
            v.retain(|f| f.desde.elapsed() < ESPERA_LIBRE_HTTP);
            if v.is_empty() {
                m.remove(&clave);
            }
        }
    });
}

/// Lo que dicen las cabeceras para saber si la respuesta acaba antes del EOF.
struct Delimitacion {
    codigo: u16,
    largo: Option<u64>,
    troceado: bool,
    cerrar: bool,
}

fn delimitacion(cabeceras: &[u8]) -> Delimitacion {
    let texto = String::from_utf8_lossy(cabeceras);
    let mut lineas = texto.lines();
    let primera = lineas.next().unwrap_or("");
    let codigo = primera.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    // HTTP/1.0 cierra salvo que diga lo contrario: no se reutiliza nunca.
    let mut cerrar = !primera.starts_with("HTTP/1.1");
    let mut largo = None;
    let mut troceado = false;
    for l in lineas {
        let l = l.to_ascii_lowercase();
        if let Some(v) = l.strip_prefix("content-length:") {
            largo = v.trim().parse().ok();
        } else if l.starts_with("transfer-encoding:") {
            troceado = true;
        } else if l.starts_with("connection:") && l.contains("close") {
            cerrar = true;
        }
    }
    Delimitacion { codigo, largo, troceado, cerrar }
}

/// Como [`intercambio_http`], pero sin esperar al EOF cuando la respuesta dice
/// cuanto mide: lee las cabeceras y exactamente `Content-Length` bytes, y
/// devuelve el flujo si se puede volver a usar. Con una respuesta que no se
/// puede delimitar (troceada, sin longitud), lee hasta el EOF como siempre y
/// el flujo no se guarda. Mismos topes: cabeceras y cuerpo.
async fn intercambio_reutilizable(
    mut flujo: Box<dyn FlujoHttp>,
    peticion: &[u8],
    op: &OpcionesHttp,
) -> Result<(Vec<u8>, Option<Box<dyn FlujoHttp>>)> {
    if flujo.write_all(peticion).await.is_err() {
        return Err(anyhow!(CerradaSinRespuesta));
    }
    flujo.flush().await.ok();
    let tope = op.tope_cuerpo + MAX_CABECERAS_HTTP;
    let mut crudo = Vec::new();
    let mut trozo = vec![0u8; 16 * 1024];
    let sep = loop {
        if let Some(p) = crudo.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if crudo.len() as u64 > MAX_CABECERAS_HTTP {
            return Err(anyhow!("cabeceras demasiado largas"));
        }
        match flujo.read(&mut trozo).await {
            Ok(0) | Err(_) if crudo.is_empty() => return Err(anyhow!(CerradaSinRespuesta)),
            // A medias: que respuesta_http diga por que no vale.
            Ok(0) | Err(_) => return Ok((crudo, None)),
            Ok(n) => crudo.extend_from_slice(&trozo[..n]),
        }
    };
    let d = delimitacion(&crudo[..sep]);
    let sin_cuerpo = d.codigo == 204 || d.codigo == 304;
    match d.largo {
        Some(n) if !d.troceado => {
            if n > op.tope_cuerpo {
                return Err(anyhow!("content-length por encima del tope"));
            }
            let total = sep + 4 + n as usize;
            while crudo.len() < total {
                match flujo.read(&mut trozo).await {
                    Ok(0) | Err(_) => return Ok((crudo, None)),
                    Ok(k) => crudo.extend_from_slice(&trozo[..k]),
                }
            }
            // Si sobra algo, el servidor mando de mas: esa conexion no se fia.
            let limpia = crudo.len() == total && !d.cerrar;
            Ok((crudo, if limpia { Some(flujo) } else { None }))
        }
        None if sin_cuerpo && !d.troceado => {
            let limpia = crudo.len() == sep + 4 && !d.cerrar;
            Ok((crudo, if limpia { Some(flujo) } else { None }))
        }
        _ => {
            // Delimitada por el cierre: hasta el EOF, como antes.
            let falta = (tope + 1).saturating_sub(crudo.len() as u64);
            let mut resto = Vec::new();
            let lectura = futures::AsyncReadExt::take(&mut flujo, falta).read_to_end(&mut resto).await;
            crudo.extend_from_slice(&resto);
            if crudo.len() as u64 > tope {
                return Err(anyhow!("respuesta de mas de {tope} bytes"));
            }
            match lectura {
                Ok(_) => Ok((crudo, None)),
                Err(_) if !crudo.is_empty() => Ok((crudo, None)),
                Err(e) => Err(anyhow!(e).context("leyendo la respuesta")),
            }
        }
    }
}

/// La peticion en texto. Aparte para poder probarla.
/// Con [cerrar], `Connection: close`; sin el, nada: en HTTP/1.1 la conexion
/// sigue abierta por defecto y no hace falta anunciarlo.
fn peticion_http(metodo: &str, host: &str, path: &str, cuerpo: Option<&(String, String)>, op: &OpcionesHttp, cerrar: bool) -> String {
    let ua = if op.user_agent.is_empty() { String::new() } else { format!("User-Agent: {}\r\n", op.user_agent) };
    let conexion = if cerrar { "Connection: close\r\n" } else { "" };
    match cuerpo {
        Some((content_type, body)) => format!(
            "{metodo} {path} HTTP/1.1\r\nHost: {host}\r\n{ua}Content-Type: {content_type}\r\nContent-Length: {}\r\nAccept: {}\r\n{conexion}\r\n{body}",
            body.len(),
            op.accept,
        ),
        None => format!(
            "{metodo} {path} HTTP/1.1\r\nHost: {host}\r\n{ua}Accept: {}\r\n{conexion}\r\n",
            op.accept,
        ),
    }
}

/// Envia la peticion y lee la respuesta entera (hasta EOF, por `Connection:
/// close`) sobre cualquier flujo asincrono: sirve igual para el TLS del clearnet
/// y para el flujo en claro de un `.onion`. Con tope (auditoria 2026-09, M-2):
/// antes era un `read_to_end` a secas y una respuesta sin fin crecia sin techo;
/// el plazo lo pone quien llama, alrededor de todo.
///
/// Un error de lectura **despues** de haber leido algo no es por fuerza un
/// fallo: arti cierra un flujo que suelta su `DataStream` con END MISC y no
/// DONE (visto en la fase 0 de docs/diseno-lugar-en-mapa.md contra un .onion
/// servido por arti). Se devuelve lo leido y [`respuesta_http`] decide, con
/// `Content-Length` o los trozos, si esta entero.
async fn intercambio_http<S>(mut stream: S, peticion: &[u8], tope: u64, estricto: bool) -> Result<Vec<u8>>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    stream.write_all(peticion).await.context("enviando la peticion")?;
    stream.flush().await.ok();
    let mut crudo = Vec::new();
    // Uno mas que el tope: si llega, la respuesta es demasiado grande.
    let lectura = futures::AsyncReadExt::take(&mut stream, tope + 1)
        .read_to_end(&mut crudo)
        .await;
    if crudo.len() as u64 > tope {
        if estricto {
            return Err(anyhow!("respuesta de mas de {tope} bytes"));
        }
        crudo.truncate(tope as usize);
    }
    match lectura {
        Ok(_) => Ok(crudo),
        Err(_) if !crudo.is_empty() => Ok(crudo),
        Err(e) => Err(anyhow!(e).context("leyendo la respuesta")),
    }
}

/// El codigo y el cuerpo de una respuesta HTTP/1.1 cruda: separa por la linea
/// en blanco y, si venia troceada, deshace el `chunked`. En modo estricto el
/// cuerpo tiene que estar **entero**: con `Content-Length`, exactamente esos
/// bytes; troceado, hasta el trozo de tamano 0; sin ninguno de los dos, un 200
/// con cuerpo no se puede dar por entero y es un error.
fn respuesta_http(crudo: &[u8], tope_cuerpo: u64, estricto: bool) -> Result<(u16, Vec<u8>)> {
    // Fin de cabeceras: primer CRLF CRLF.
    let sep = crudo
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("sin separador de cabeceras"))?;
    let cabeceras = String::from_utf8_lossy(&crudo[..sep]);
    let cuerpo = &crudo[sep + 4..];

    let primera = cabeceras.lines().next().unwrap_or("");
    // "HTTP/1.1 200 OK" -> el codigo es el segundo campo.
    if !primera.starts_with("HTTP/1.") {
        return Err(anyhow!("no es HTTP/1.x"));
    }
    let codigo: u16 = primera
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .filter(|c| (100..600).contains(c))
        .ok_or_else(|| anyhow!("codigo invalido"))?;

    let mut troceado = false;
    let mut largo: Option<u64> = None;
    for l in cabeceras.lines().skip(1) {
        let l = l.to_ascii_lowercase();
        if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            troceado = true;
        } else if let Some(v) = l.strip_prefix("content-length:") {
            let v: u64 = v.trim().parse().map_err(|_| anyhow!("content-length invalido"))?;
            if largo.is_some_and(|antes| antes != v) {
                return Err(anyhow!("dos content-length distintos"));
            }
            largo = Some(v);
        }
    }

    let bytes = if troceado {
        deshacer_chunked(cuerpo)?
    } else if let Some(n) = largo {
        if estricto && n > tope_cuerpo {
            return Err(anyhow!("content-length por encima del tope"));
        }
        if (cuerpo.len() as u64) < n {
            return Err(anyhow!("cuerpo cortado: {} de {n}", cuerpo.len()));
        }
        if estricto && cuerpo.len() as u64 != n {
            return Err(anyhow!("content-length mentiroso"));
        }
        cuerpo[..n as usize].to_vec()
    } else {
        if estricto && codigo == 200 && !cuerpo.is_empty() {
            // Sin longitud ni trozos no hay forma de saber si llego entero
            // (el flujo puede haberse cortado). Las teselas no se adivinan.
            return Err(anyhow!("respuesta sin content-length"));
        }
        cuerpo.to_vec()
    };
    if estricto && bytes.len() as u64 > tope_cuerpo {
        return Err(anyhow!("cuerpo por encima del tope"));
    }
    Ok((codigo, bytes))
}

/// Deshace un cuerpo `Transfer-Encoding: chunked`: pares de (tamano en hex CRLF)
/// y (datos CRLF), hasta un trozo de tamano 0.
fn deshacer_chunked(mut datos: &[u8]) -> Result<Vec<u8>> {
    let mut salida = Vec::new();
    loop {
        let fin_linea = datos
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("trozo sin fin de linea"))?;
        // El tamano puede llevar extensiones tras un ';': se ignora lo de detras.
        let cabecera = std::str::from_utf8(&datos[..fin_linea])?;
        let hex = cabecera.split(';').next().unwrap_or("").trim();
        let tamano = usize::from_str_radix(hex, 16).context("tamano de trozo invalido")?;
        datos = &datos[fin_linea + 2..];
        if tamano == 0 {
            break;
        }
        if datos.len() < tamano {
            return Err(anyhow!("trozo mas corto que su tamano anunciado"));
        }
        salida.extend_from_slice(&datos[..tamano]);
        // Saltar los datos y su CRLF de cierre.
        datos = &datos[tamano..];
        if datos.starts_with(b"\r\n") {
            datos = &datos[2..];
        }
    }
    Ok(salida)
}

#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeOnionAddress<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
) -> jni::sys::jstring {
    let Some(node) = node_ref(handle) else {
        return JObject::null().into_raw();
    };
    match env.new_string(&node.onion_address) {
        Ok(s) => s.into_raw(),
        Err(_) => JObject::null().into_raw(),
    }
}

#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeSend(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    address: JString,
    data: JByteArray,
) -> jboolean {
    let Some(node) = node_ref(handle) else {
        return JNI_FALSE;
    };
    catch_jni(JNI_FALSE, || {
        let args = (|| -> Result<(String, Vec<u8>)> {
            Ok((env.get_string(&address)?.into(), env.convert_byte_array(&data)?))
        })();
        match args.and_then(|(direccion, carga)| send(&node, direccion, carga)) {
        Ok(()) => JNI_TRUE,
        Err(e) => {
            log::warn!("Envio fallido: {e:#} · detalle: {}", detalle_del_error(&e));
            JNI_FALSE
        }
    }})
}

/// La causa de verdad de un envio fallido, para el registro (fallo 80).
///
/// La cadena de `{e:#}` se corta en «Unable to download hidden service
/// descriptor»: el `RetryError` que lleva dentro los intentos contra cada HSDir
/// no es `source()` de ese error, asi que anyhow no llega a el. Y ahi estaba lo
/// que importaba: `Guard(AllGuardsDown { .. })`, o sea «no tengo ningun
/// guardian usable», que es otra enfermedad que «el descriptor no esta». Con
/// el `Debug` recortado se ve; arti redacta en `Debug` lo que identifica a un
/// repetidor (`[scrubbed]`), asi que no dice mas de lo que ya decia el aviso.
fn detalle_del_error(e: &anyhow::Error) -> String {
    const MAXIMO: usize = 480;
    let texto = format!("{e:?}");
    let texto = texto.replace(['\n', '\r'], " ");
    if texto.chars().count() <= MAXIMO {
        return texto;
    }
    let recorte: String = texto.chars().take(MAXIMO).collect();
    format!("{recorte}...")
}

fn send(node: &Node, address: String, payload: Vec<u8>) -> Result<()> {
    if payload.len() as u32 > MAX_MESSAGE_BYTES {
        return Err(anyhow!("mensaje demasiado grande: {} bytes", payload.len()));
    }

    let link = {
        let mut peers = sin_envenenar(&node.peers);
        Arc::clone(peers.entry(address.clone()).or_insert_with(|| {
            Arc::new(AsyncMutex::new(PeerLink {
                stream: None,
                last_used: Instant::now(),
            }))
        }))
    };

    node.runtime.block_on(async {
        let mut link = link.lock().await;

        // Un flujo lleva ocioso mas de la cuenta: se descarta sin intentar
        // escribir. Escribir en un circuito muerto puede "tener exito" contra
        // un buffer local y perder el mensaje en silencio.
        if link.last_used.elapsed() > PEER_IDLE_TIMEOUT {
            link.stream = None;
        }

        if let Some(stream) = link.stream.as_mut() {
            match escribir_con_plazo(stream, &payload).await {
                Ok(()) => {
                    link.last_used = Instant::now();
                    return Ok(());
                }
                Err(e) => {
                    // El circuito se cayo entre dos mensajes. Se reintenta una
                    // vez con uno nuevo; si la primera escritura habia entrado
                    // a medias, el peer recibira un duplicado, y el ratchet lo
                    // descarta al no poder derivar dos veces la misma clave.
                    log::info!("Flujo con el peer caido, reabriendo: {e:#}");
                    link.stream = None;
                }
            }
        }

        // Con plazo (§8.38): un peer apagado no retiene la cola mas de
        // PLAZO_CONEXION. El error de plazo se registra distinto del de
        // arti para que el logcat diga cual de los dos fue.
        // O224/O256 (ver [`Soltados`]). Un peer que nunca agoto el plazo: una
        // `connect`, la de siempre. Si el envio anterior a este peer lo agoto
        // con arti todavia conectando, salen DOS intentos a la vez y gana el
        // primero que entre: el de la ficha del destino, que se suma al
        // intento que arti sigue teniendo vivo (si solo era lento, entra), y
        // uno con ficha nueva (si estaba colgado, entra este). El plazo es el
        // mismo para los dos. Con el tope de fichas de la hora agotado sale
        // solo el primero, como antes de O224.
        let destino = address.as_str();
        let intento = move |ficha: Option<IsolationToken>| async move {
            let mut prefs = StreamPrefs::new();
            if let Some(f) = ficha {
                prefs.set_isolation(f);
            }
            (ficha, node.client.connect_with_prefs((destino, VIRTUAL_PORT), &prefs).await)
        };
        let (ficha_del_destino, venia_colgado) = node.soltados.al_empezar(destino);
        let conexion = tokio::time::timeout(PLAZO_CONEXION, async {
            let mut intentos = FuturesUnordered::new();
            intentos.push(intento(ficha_del_destino));
            if venia_colgado {
                if let Some(f) = node.soltados.ficha_candidata(destino) {
                    intentos.push(intento(Some(f)));
                }
            }
            // Si uno acaba en error y queda el otro en marcha, se le espera.
            let mut ultimo = None;
            let mut repetido_por_mudo = false;
            while let Some((ficha, resultado)) = intentos.next().await {
                match resultado {
                    Ok(stream) => return Ok((ficha, stream)),
                    Err(e) => {
                        // O249: el circuito que arti tiene por bueno con este peer no contesta. Con una
                        // ficha nueva no puede reutilizarlo: encuentro nuevo, una vez, dentro del mismo plazo.
                        if !repetido_por_mudo && circuito_del_peer_que_no_contesta(&e) {
                            if let Some(f) = node.soltados.ficha_candidata(destino) {
                                log::info!("El circuito con el peer no contesta: se pide otro");
                                repetido_por_mudo = true;
                                // Fijada ya: aunque este envio no llegue a entrar, el siguiente no vuelve al circuito mudo.
                                node.soltados.fijar(destino, f);
                                intentos.push(intento(Some(f)));
                                continue;
                            }
                        }
                        ultimo = Some(anyhow::Error::from(e).context("conectando con el peer"));
                    }
                }
            }
            Err(ultimo.unwrap_or_else(|| anyhow!("conectando con el peer: no queda ningun intento")))
        })
        .await;
        let mut stream = match conexion {
            Ok(Ok((ganadora, stream))) => {
                // La ficha que queda es la del intento que entro.
                if let Some(f) = ganadora {
                    if ganadora != ficha_del_destino {
                        node.soltados.fijar(destino, f);
                    }
                }
                stream
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                // arti sigue con ese intento por su cuenta: que el proximo no espere solo con el.
                node.soltados.colgado(destino);
                return Err(anyhow!("el peer no respondio en {} s", PLAZO_CONEXION.as_secs()));
            }
        };
        escribir_con_plazo(&mut stream, &payload).await?;
        link.stream = Some(stream);
        link.last_used = Instant::now();
        Ok::<_, anyhow::Error>(())
    })
}

/// Lee un cuerpo de [largo] bytes **por trozos**, sin reservar el anuncio.
///
/// Antes esto era `vec![0u8; largo]` seguido de un `read_exact`, y ahi estaba
/// M-1: cuatro bytes de cabecera compraban hasta 2 MiB de memoria nuestra sin
/// que el otro extremo enviase nada, y sin plazo para dejar de esperarlos. Con
/// trozos de 64 KiB la memoria crece con lo que de verdad llega, y el plazo
/// corta al que anuncia y no envia.
async fn leer_cuerpo<S>(stream: &mut S, largo: usize) -> Result<Vec<u8>>
where
    S: futures::AsyncRead + Unpin,
{
    let mut cuerpo = Vec::with_capacity(largo.min(TROZO_LECTURA));
    let mut trozo = vec![0u8; TROZO_LECTURA.min(largo)];
    while cuerpo.len() < largo {
        let quedan = largo - cuerpo.len();
        let pedir = quedan.min(TROZO_LECTURA);
        tokio::time::timeout(ESPERA_CUERPO, stream.read_exact(&mut trozo[..pedir]))
            .await
            .map_err(|_| anyhow!("el cuerpo del mensaje no llego a tiempo"))??;
        cuerpo.extend_from_slice(&trozo[..pedir]);
    }
    Ok(cuerpo)
}

/// Espera la SIGUIENTE cabecera de 4 bytes. `Ok(None)` = el otro cerro bien.
///
/// El plazo es largo a proposito (ver [ESPERA_CABECERA]): el emisor reutiliza
/// el flujo entre mensajes, asi que esperar es normal — esperar para siempre,
/// no.
async fn leer_cabecera<S>(stream: &mut S) -> Result<Option<u32>>
where
    S: futures::AsyncRead + Unpin,
{
    let mut header = [0u8; 4];
    match tokio::time::timeout(ESPERA_CABECERA, stream.read_exact(&mut header)).await {
        Err(_) => Err(anyhow!("flujo entrante sin actividad")),
        Ok(Ok(())) => Ok(Some(u32::from_be_bytes(header))),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Ok(Err(e)) => Err(e.into()),
    }
}

/// [write_message] con [PLAZO_ESCRITURA]: un flujo que no traga el sobre en
/// ese tiempo se da por muerto y quien llama lo reabre o lo reintenta.
async fn escribir_con_plazo(stream: &mut DataStream, payload: &[u8]) -> Result<()> {
    tokio::time::timeout(PLAZO_ESCRITURA, write_message(stream, payload))
        .await
        .map_err(|_| anyhow!("el sobre no entro en el flujo en {} s", PLAZO_ESCRITURA.as_secs()))?
}

/// Escribe un mensaje con su prefijo de longitud. No cierra el flujo: el
/// receptor lee en bucle y el siguiente mensaje va detras de este.
async fn write_message(stream: &mut DataStream, payload: &[u8]) -> Result<()> {
    stream
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await?;
    stream.write_all(payload).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeStop(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    // Lo saca del registro y suelta el Arc AQUI, fuera del cerrojo del
    // registro: el Drop del Node para el runtime de tokio, y hacerlo con ese
    // cerrojo tomado seria pedir un abrazo mortal.
    //
    // Si en este instante hay una llamada dentro (un sondeo de canal puede
    // tardar hasta un minuto), esa llamada tiene su propio Arc y el Node vive
    // hasta que termine: parar devuelve enseguida y el apagado real ocurre un
    // poco despues. Antes, eso mismo era un uso de memoria liberada
    // (docs/diseno-frontera-nativa.md, decision 2).
    catch_jni((), || {
        // Ninguna llamada sobrevive a su Tor (§15.4).
        llamada::cerrar_todas();
        drop(olvidar_nodo(handle));
        mata_transportes_huerfanos();
    });
}

// ---------------- Llamadas (docs/diseno-videollamadas.md §15.4) ----------------

/// Quien llama: publica el onion de la llamada con [semilla] (32 bytes al azar
/// de Kotlin). Devuelve el identificador de la llamada, o 0 si no se pudo.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaPublicar<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    semilla: JByteArray<'a>,
) -> jlong {
    let Some(node) = node_ref(handle) else { return 0 };
    catch_jni(0, || {
        let s = match env.convert_byte_array(&semilla) {
            Ok(s) => Zeroizing::new(s),
            Err(_) => return 0,
        };
        match llamada::publicar(&node, &s) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo publicar el onion de la llamada: {e:#}");
                0
            }
        }
    })
}

/// El onion de sala de un participante (docs/diseno-llamadas-grupo-y-directos.md
/// §5.4): como el de una llamada, pero atiende hasta [max_caminos] caminos.
/// Devuelve el identificador, o 0 si no se pudo.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaPublicarSala<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    semilla: JByteArray<'a>,
    max_caminos: jni::sys::jint,
) -> jlong {
    let Some(node) = node_ref(handle) else { return 0 };
    catch_jni(0, || {
        let s = match env.convert_byte_array(&semilla) {
            Ok(s) => Zeroizing::new(s),
            Err(_) => return 0,
        };
        match llamada::publicar_sala(&node, &s, max_caminos.max(0) as usize) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo publicar el onion de la sala: {e:#}");
                0
            }
        }
    })
}

/// La dirección del onion de una llamada publicada (sin «.onion»), o null.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaOnion<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    llamada_id: jlong,
) -> jni::sys::jstring {
    catch_jni(JObject::null().into_raw(), || {
        let Some(ll) = llamada::llamada_ref(llamada_id) else { return JObject::null().into_raw() };
        let Some(o) = ll.onion() else { return JObject::null().into_raw() };
        let o = o.trim_end_matches(".onion");
        env.new_string(o).map(|s| s.into_raw()).unwrap_or(JObject::null().into_raw())
    })
}

/// Quien contesta: abre [caminos] (1 o 2) caminos aislados al onion de la
/// llamada. Devuelve el identificador, o 0.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaConectar<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    onion: JString<'a>,
    caminos: jni::sys::jint,
) -> jlong {
    let Some(node) = node_ref(handle) else { return 0 };
    catch_jni(0, || {
        let Ok(o) = env.get_string(&onion) else { return 0 };
        let o: String = o.into();
        match llamada::conectar(&node, &o, caminos.clamp(1, 2) as u8) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo conectar la llamada: {e:#}");
                0
            }
        }
    })
}

/// Manda [datos] por el camino [camino], o por todos los confirmados si es
/// negativo. Nunca bloquea.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaEnviar<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    llamada_id: jlong,
    camino: jni::sys::jint,
    datos: JByteArray<'a>,
) -> jboolean {
    catch_jni(JNI_FALSE, || {
        let Some(ll) = llamada::llamada_ref(llamada_id) else { return JNI_FALSE };
        let Ok(d) = env.convert_byte_array(&datos) else { return JNI_FALSE };
        if ll.enviar(camino, &d) { JNI_TRUE } else { JNI_FALSE }
    })
}

/// Desde ahora [camino] recibe todo lo que se difunde (autenticó con la clave).
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaConfirmar(
    _env: JNIEnv,
    _class: JClass,
    llamada_id: jlong,
    camino: jni::sys::jint,
) {
    catch_jni((), || {
        if let Some(ll) = llamada::llamada_ref(llamada_id) {
            ll.confirmar(camino);
        }
    })
}

/// El siguiente evento de la llamada (`tipo | camino | datos`), esperando
/// como mucho [plazoMs] (recortado a 5 s); null si no hubo.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaRecibir<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    handle: jlong,
    llamada_id: jlong,
    plazo_ms: jni::sys::jint,
) -> jni::sys::jbyteArray {
    let Some(node) = node_ref(handle) else { return JObject::null().into_raw() };
    catch_jni(JObject::null().into_raw(), || {
        let Some(ll) = llamada::llamada_ref(llamada_id) else { return JObject::null().into_raw() };
        let plazo = Duration::from_millis(plazo_ms.clamp(0, 5_000) as u64);
        match ll.recibir(&node, plazo) {
            Some(ev) => env.byte_array_from_slice(&ev).map(|a| a.into_raw()).unwrap_or(JObject::null().into_raw()),
            None => JObject::null().into_raw(),
        }
    })
}

/// Cuelga: retira el onion, corta los caminos y olvida la llamada.
#[cfg(feature = "jni")]
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_ArtiNative_nativeLlamadaCerrar(
    _env: JNIEnv,
    _class: JClass,
    llamada_id: jlong,
) {
    catch_jni((), || llamada::cerrar(llamada_id))
}

/// Nombre del binario de transportes conectables, tal y como sale en `comm`.
///
/// `/proc/<pid>/stat` trunca el nombre a 15 caracteres; este mide 14, asi que
/// entra entero. Si algun dia se renombra, hay que tocarlo aqui **y** en
/// `Puentes.binarioTransportes`.
#[cfg(target_os = "android")]
const PT_COMM: &str = "liblyrebird.so";

/// Remata el proceso del transporte conectable si ha sobrevivido a arti.
///
/// ## Por que hace falta
///
/// `tor-ptmgr` si tiene apagado ordenado —cierra la entrada estandar del hijo,
/// espera cinco segundos y lo mata—, pero **vive en el hilo que lee la salida
/// del transporte**, y ese hilo solo reacciona cuando el transporte escribe una
/// linea. lyrebird no escribe nada despues de `CMETHODS DONE`, asi que el hilo
/// se queda bloqueado leyendo y nunca llega a enterarse de que ya no hay nadie
/// al otro lado.
///
/// Comprobado en un dispositivo: tras quitar el puente y reiniciar Tor, el
/// proceso seguia vivo con nuestro PID de padre. Es la misma clase de problema
/// que el rastro en `guards.json`: el usuario retira el puente y algo se queda.
/// Aqui ademas es un proceso con red propia.
///
/// ## Como
///
/// Se buscan **hijos directos nuestros** con ese nombre, se les pide salir con
/// SIGTERM, y lo que siga en pie tras un momento se mata. Luego se recogen, para
/// no dejar zombis colgando del proceso de la app.
///
/// Solo mira hijos propios: nunca puede tocar un proceso de otra aplicacion.
#[cfg(target_os = "android")]
fn mata_transportes_huerfanos() {
    let propio = unsafe { libc::getpid() };
    let mut victimas = Vec::new();

    let Ok(entradas) = std::fs::read_dir("/proc") else {
        return;
    };
    for entrada in entradas.flatten() {
        let Ok(pid) = entrada.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entrada.path().join("stat")) else {
            continue;
        };
        // "PID (comm) estado PPID ...". El nombre puede llevar espacios y
        // parentesis, asi que se corta por el ultimo ')' y no por el primero.
        let Some(abre) = stat.find('(') else { continue };
        let Some(cierra) = stat.rfind(')') else { continue };
        if &stat[abre + 1..cierra] != PT_COMM {
            continue;
        }
        let ppid: i32 = match stat[cierra + 1..].split_whitespace().nth(1).map(str::parse) {
            Some(Ok(v)) => v,
            _ => continue,
        };
        if ppid == propio {
            victimas.push(pid);
        }
    }

    if victimas.is_empty() {
        return;
    }
    log::info!("Cerrando {} proceso(s) de transporte que sobrevivieron", victimas.len());
    for pid in &victimas {
        unsafe { libc::kill(*pid, libc::SIGTERM) };
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    for pid in &victimas {
        // Si ya murio, el kill falla sin consecuencias; el waitpid lo recoge.
        unsafe {
            libc::kill(*pid, libc::SIGKILL);
            let mut estado = 0;
            libc::waitpid(*pid, &mut estado, 0);
        }
    }
}

/// En el anfitrion no hay transportes que rematar; existe para poder compilar
/// y pasar los tests fuera de Android.
#[cfg(not(target_os = "android"))]
fn mata_transportes_huerfanos() {}

/// # Safety
/// `handle` debe venir de `nativeStart` y no haberse pasado ya a `nativeStop`.
/// El nodo de ese identificador, o `None` si ya no esta.
///
/// Devuelve un `Arc` **clonado**, no una referencia prestada: mientras quien
/// llama lo tenga, el `Node` no puede destruirse, y da igual lo que haga
/// `nativeStop` en paralelo. Ya no hace falta `unsafe`.
fn node_ref(handle: jlong) -> Option<Arc<Node>> {
    nodos().obtener(handle)
}

#[cfg(test)]
mod puentes_test {
    use arti_client::config::BridgeConfigBuilder;

    /// Deja constancia de **por que** el error no se registra en release.
    ///
    /// arti repite la direccion dentro del mensaje de error. En release el
    /// nivel de log es `warn`, asi que registrar ese texto dejaria la direccion
    /// del puente en logcat: la prueba de que este telefono esquiva censura, y
    /// por donde. Por eso el codigo solo anota el numero de linea.
    ///
    /// Si algun dia arti dejara de filtrar la direccion, este test falla y
    /// alguien tendra que venir aqui a decidir; no se queda como una precaucion
    /// heredada que nadie sabe si sigue haciendo falta.
    #[test]
    fn el_error_de_puente_repite_la_linea() {
        let mut filtra = false;
        let malas = [
            "203.0.113.7:9001 estoNoEsUnaHuella",
            "no-es-un-puente",
            "203.0.113.7 0123456789ABCDEF0123456789ABCDEF01234567 sobra",
        ];
        for linea in malas {
            let e = linea.parse::<BridgeConfigBuilder>().unwrap_err();
            let texto = e.to_string();
            println!("[{linea}] -> {texto}");
            filtra |= texto.contains("203.0.113.7");
        }
        assert!(
            filtra,
            "arti ya no repite la direccion en el error: se puede volver a registrar el motivo"
        );
    }

    /// Una linea buena tiene que entrar, con y sin el prefijo que copia la gente.
    #[test]
    fn las_lineas_buenas_entran() {
        let huella = "0123456789ABCDEF0123456789ABCDEF01234567";
        for linea in [
            format!("203.0.113.7:9001 {huella}"),
            format!("Bridge 203.0.113.7:9001 {huella}"),
        ] {
            let limpia = linea.strip_prefix("Bridge ").unwrap_or(&linea);
            assert!(limpia.parse::<BridgeConfigBuilder>().is_ok(), "fallo: {linea}");
        }
    }
}

#[cfg(test)]
mod registro_test {
    use super::Registro;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Cuenta cuantas veces se ha destruido: es lo que se quiere observar.
    struct Testigo(Arc<AtomicUsize>);

    impl Drop for Testigo {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// **La prueba de A-1**: olvidar mientras alguien lo esta usando NO lo
    /// destruye. Con el puntero crudo de la 2.4 esto era justo lo contrario:
    /// `Box::from_raw` liberaba, y quien estuviera dentro seguia leyendo.
    #[test]
    fn olvidar_no_destruye_lo_que_alguien_esta_usando() {
        let destruido = Arc::new(AtomicUsize::new(0));
        let r: Registro<Testigo> = Registro::nuevo();
        let id = r.registrar(Testigo(Arc::clone(&destruido)));

        // Alguien esta dentro de una llamada: tiene su Arc.
        let en_uso = r.obtener(id).expect("recien registrado");

        // Y mientras tanto, otro hilo para Tor.
        drop(r.olvidar(id));
        assert_eq!(
            0,
            destruido.load(Ordering::SeqCst),
            "se destruyo con una llamada dentro: eso es A-1"
        );

        // Al soltar el ultimo Arc, y solo entonces, se destruye.
        drop(en_uso);
        assert_eq!(1, destruido.load(Ordering::SeqCst));
    }

    /// Un identificador olvidado no resuelve nunca mas.
    #[test]
    fn un_handle_viejo_no_resuelve() {
        let destruido = Arc::new(AtomicUsize::new(0));
        let r: Registro<Testigo> = Registro::nuevo();
        let id = r.registrar(Testigo(Arc::clone(&destruido)));
        drop(r.olvidar(id));

        assert!(r.obtener(id).is_none(), "un handle olvidado no puede resolver");
        assert!(r.olvidar(id).is_none(), "olvidar dos veces no puede dar nada");
        assert_eq!(1, destruido.load(Ordering::SeqCst));
    }

    /// Los identificadores no se reciclan: uno viejo jamas cae sobre uno nuevo.
    #[test]
    fn los_identificadores_no_se_reciclan() {
        let destruido = Arc::new(AtomicUsize::new(0));
        let r: Registro<Testigo> = Registro::nuevo();
        let primero = r.registrar(Testigo(Arc::clone(&destruido)));
        drop(r.olvidar(primero));
        let segundo = r.registrar(Testigo(Arc::clone(&destruido)));

        assert_ne!(primero, segundo, "reciclar un id seria peor que el fallo original");
        assert!(r.obtener(primero).is_none());
        assert!(r.obtener(segundo).is_some());
    }

    /// Cero y los negativos no son identificadores: son "no hay nodo".
    #[test]
    fn cero_y_negativos_no_resuelven() {
        let r: Registro<Testigo> = Registro::nuevo();
        assert!(r.obtener(0).is_none());
        assert!(r.obtener(-1).is_none());
        assert!(r.olvidar(0).is_none());
    }

    /// **La carrera, a martillazos**: un hilo olvida mientras otros usan, en
    /// bucle. Lo que se afirma es lo unico que puede afirmarse de una carrera:
    /// que nadie revienta, que nadie ve un valor a medias, y que la cuenta de
    /// destrucciones cuadra exactamente con lo registrado.
    #[test]
    fn usar_y_olvidar_a_la_vez_no_rompe_nada() {
        let destruido = Arc::new(AtomicUsize::new(0));
        let r: Arc<Registro<Testigo>> = Arc::new(Registro::nuevo());
        const VUELTAS: usize = 300;

        let mut ids = Vec::new();
        for _ in 0..VUELTAS {
            ids.push(r.registrar(Testigo(Arc::clone(&destruido))));
        }

        let lectores: Vec<_> = (0..4)
            .map(|_| {
                let r = Arc::clone(&r);
                let ids = ids.clone();
                std::thread::spawn(move || {
                    for id in &ids {
                        if let Some(v) = r.obtener(*id) {
                            // Tenerlo en la mano un momento es justo la ventana
                            // en la que antes se liberaba por debajo.
                            std::thread::yield_now();
                            drop(v);
                        }
                    }
                })
            })
            .collect();

        let olvidador = {
            let r = Arc::clone(&r);
            let ids = ids.clone();
            std::thread::spawn(move || {
                for id in &ids {
                    drop(r.olvidar(*id));
                }
            })
        };

        for h in lectores {
            h.join().expect("un lector entro en panico");
        }
        olvidador.join().expect("el que olvida entro en panico");

        assert_eq!(
            VUELTAS,
            destruido.load(Ordering::SeqCst),
            "cada uno se destruye exactamente una vez, ni antes ni dos veces"
        );
        for id in ids {
            assert!(r.obtener(id).is_none());
        }
    }
}

#[cfg(test)]
mod http_test {
    //! La respuesta HTTP del GET por Tor, sin Tor: lo que [`intercambio_http`]
    //! y [`respuesta_http`] hacen con lo que mande un servidor de teselas
    //! cualquiera, bueno o malo (docs/diseno-lugar-en-mapa.md §12, «tesela
    //! hostil»). El camino por el circuito es el del POST de moat, probado por
    //! Tor real; aqui se prueba lo que es nuevo.
    use super::*;
    use std::pin::Pin;
    use std::task::{Context as Ctx, Poll};

    /// Un flujo que devuelve [respuesta] (a trozos de [trozo]) y luego EOF o
    /// un error (como el END MISC de arti), o se queda colgado para siempre.
    struct Falso {
        respuesta: Vec<u8>,
        pos: usize,
        trozo: usize,
        fin: Fin,
        escrito: Vec<u8>,
    }
    #[derive(Clone, Copy)]
    enum Fin {
        Eof,
        Error,
        Colgado,
    }
    impl futures::AsyncRead for Falso {
        fn poll_read(mut self: Pin<&mut Self>, _cx: &mut Ctx<'_>, buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
            if self.pos < self.respuesta.len() {
                let n = buf.len().min(self.trozo).min(self.respuesta.len() - self.pos);
                let p = self.pos;
                buf[..n].copy_from_slice(&self.respuesta[p..p + n]);
                self.pos += n;
                return Poll::Ready(Ok(n));
            }
            match self.fin {
                Fin::Eof => Poll::Ready(Ok(0)),
                Fin::Error => Poll::Ready(Err(std::io::Error::other("END MISC"))),
                Fin::Colgado => Poll::Pending,
            }
        }
    }
    impl futures::AsyncWrite for Falso {
        fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Ctx<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            self.escrito.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Ctx<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Ctx<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn get(respuesta: Vec<u8>, fin: Fin) -> Result<(u16, Vec<u8>)> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let f = Falso { respuesta, pos: 0, trozo: 1500, fin, escrito: Vec::new() };
            let crudo = tokio::time::timeout(Duration::from_millis(300), intercambio_http(f, b"GET / HTTP/1.1\r\n\r\n", MAX_CUERPO_GET + MAX_CABECERAS_HTTP, true))
                .await
                .context("no contesto a tiempo")??;
            respuesta_http(&crudo, MAX_CUERPO_GET, true)
        })
    }

    fn con_cl(codigo: &str, cuerpo: &[u8], cl: usize) -> Vec<u8> {
        let mut r = format!("HTTP/1.1 {codigo}\r\nContent-Type: image/png\r\nContent-Length: {cl}\r\n\r\n").into_bytes();
        r.extend_from_slice(cuerpo);
        r
    }

    #[test]
    fn un_200_entero_vale() {
        let cuerpo = vec![7u8; 20_000];
        let (c, b) = get(con_cl("200 OK", &cuerpo, cuerpo.len()), Fin::Eof).unwrap();
        assert_eq!(200, c);
        assert_eq!(cuerpo, b);
    }

    #[test]
    fn el_end_misc_de_arti_tras_un_cuerpo_entero_vale() {
        let cuerpo = vec![1u8; 39_000];
        let (c, b) = get(con_cl("200 OK", &cuerpo, cuerpo.len()), Fin::Error).unwrap();
        assert_eq!(200, c);
        assert_eq!(cuerpo.len(), b.len());
    }

    #[test]
    fn un_404_es_respuesta_y_no_fallo() {
        let (c, b) = get(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(), Fin::Eof).unwrap();
        assert_eq!(404, c);
        assert!(b.is_empty());
    }

    #[test]
    fn content_length_mentiroso_o_cuerpo_cortado_no_valen() {
        assert!(get(con_cl("200 OK", &[1u8; 100], 50), Fin::Eof).is_err(), "sobra cuerpo");
        assert!(get(con_cl("200 OK", &[1u8; 100], 500), Fin::Eof).is_err(), "falta cuerpo");
        assert!(get(con_cl("200 OK", &[1u8; 100], 500), Fin::Error).is_err(), "cortado por END");
    }

    #[test]
    fn sin_content_length_un_200_no_se_adivina() {
        let mut r = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n".to_vec();
        r.extend_from_slice(&[9u8; 300]);
        assert!(get(r, Fin::Eof).is_err());
    }

    #[test]
    fn mas_de_un_mib_se_rechaza_entero() {
        let grande = vec![0u8; 5 * 1024 * 1024];
        assert!(get(con_cl("200 OK", &grande, grande.len()), Fin::Eof).is_err());
        // Y un Content-Length enorme aunque el cuerpo no llegue.
        assert!(get(con_cl("200 OK", &[0u8; 10], 2_000_000_000), Fin::Eof).is_err());
    }

    #[test]
    fn sin_cuerpo_sin_cabeceras_o_basura_no_valen() {
        assert!(get(Vec::new(), Fin::Eof).is_err(), "vacio");
        assert!(get(b"HTTP/1.1 200 OK\r\n".to_vec(), Fin::Eof).is_err(), "sin fin de cabeceras");
        assert!(get((0..4000u32).map(|i| (i * 7919 % 251) as u8).collect(), Fin::Eof).is_err(), "bytes al azar");
        assert!(get(b"SSH-2.0-x\r\n\r\n".to_vec(), Fin::Eof).is_err(), "no es HTTP");
    }

    #[test]
    fn una_respuesta_que_no_acaba_vence_el_plazo() {
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc".to_vec();
        let e = get(r, Fin::Colgado).unwrap_err();
        assert!(format!("{e:#}").contains("tiempo"), "{e:#}");
    }

    #[test]
    fn troceado_entero_vale_y_a_medias_no() {
        let r = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhola \r\n5\r\nmundo\r\n0\r\n\r\n".to_vec();
        assert_eq!(b"hola mundo".to_vec(), get(r, Fin::Eof).unwrap().1);
        let medias = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhola \r\n50\r\nmun".to_vec();
        assert!(get(medias, Fin::Error).is_err());
    }

    #[test]
    fn la_peticion_lleva_el_user_agent_y_nada_mas() {
        let op = OpcionesGet::nuevas("image/png, image/jpeg".into(), "PrivChat/2.21.1 (https://privchat.wiki)".into(), 0, 0).unwrap();
        let p = peticion_http("GET", "teselas.ejemplo.org", "/16/1/2.png", None, &op.0, false);
        assert_eq!(
            "GET /16/1/2.png HTTP/1.1\r\nHost: teselas.ejemplo.org\r\nUser-Agent: PrivChat/2.21.1 (https://privchat.wiki)\r\nAccept: image/png, image/jpeg\r\n\r\n",
            p
        );
        let p = peticion_http("GET", "teselas.ejemplo.org", "/16/1/2.png", None, &op.0, true);
        assert!(p.ends_with("Accept: image/png, image/jpeg\r\nConnection: close\r\n\r\n"), "{p}");
        let sin = OpcionesGet::nuevas(String::new(), String::new(), 0, 0).unwrap();
        assert!(!peticion_http("GET", "h", "/v.json", None, &sin.0, false).contains("User-Agent"), "sin UA no hay cabecera");
    }

    #[test]
    fn no_se_pueden_colar_cabeceras_ni_pasar_los_topes() {
        assert!(OpcionesGet::nuevas("*/*".into(), "x\r\nCookie: a".into(), 0, 0).is_err());
        assert!(OpcionesGet::nuevas("a\nb".into(), String::new(), 0, 0).is_err());
        assert!(validar_peticion("h", "/a\r\nX: y").is_err());
        assert!(validar_peticion("h", "sin-barra").is_err());
        assert!(validar_peticion("h.onion\r\n", "/").is_err());
        assert!(validar_peticion("a b", "/").is_err());
        let op = OpcionesGet::nuevas(String::new(), String::new(), 50 * 1024 * 1024, 10 * 60 * 1000).unwrap();
        assert_eq!(MAX_CUERPO_GET, op.0.tope_cuerpo);
        assert_eq!(ESPERA_GET_MAX, op.0.plazo);
    }

    #[test]
    fn el_codigo_va_delante_en_dos_bytes() {
        assert_eq!(vec![0x01, 0x94, 9, 9], con_codigo(404, vec![9, 9]));
    }

    /// keep-alive (25-10-2026): lo que lee [`intercambio_reutilizable`] de un
    /// servidor que deja la conexion abierta (el flujo se queda colgado tras
    /// la respuesta, como uno de verdad), y cuando devuelve el flujo.
    fn reutilizable(respuesta: Vec<u8>, fin: Fin) -> Result<(u16, Vec<u8>, bool)> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let f = Falso { respuesta, pos: 0, trozo: 1500, fin, escrito: Vec::new() };
            let op = OpcionesGet::nuevas(String::new(), String::new(), 0, 0).unwrap();
            let (crudo, libre) = tokio::time::timeout(Duration::from_millis(300), intercambio_reutilizable(Box::new(f), b"GET / HTTP/1.1\r\n\r\n", &op.0))
                .await
                .context("no contesto a tiempo")??;
            let (c, b) = respuesta_http(&crudo, MAX_CUERPO_GET, true)?;
            Ok((c, b, libre.is_some()))
        })
    }

    #[test]
    fn con_content_length_no_espera_al_cierre_y_guarda_la_conexion() {
        let cuerpo = vec![5u8; 30_000];
        // Colgado tras la respuesta: con la lectura de antes, hasta EOF, esto
        // venceria el plazo; ahora acaba al llegar el ultimo byte.
        let (c, b, libre) = reutilizable(con_cl("200 OK", &cuerpo, cuerpo.len()), Fin::Colgado).unwrap();
        assert_eq!(200, c);
        assert_eq!(cuerpo, b);
        assert!(libre, "la conexion vuelve a la reserva");
        let (c, _, libre) = reutilizable(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(), Fin::Colgado).unwrap();
        assert_eq!(404, c);
        assert!(libre, "un 404 con longitud tambien deja la conexion");
    }

    #[test]
    fn connection_close_http10_o_sobrante_no_se_guardan() {
        let mut r = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".to_vec();
        assert!(!reutilizable(r.clone(), Fin::Eof).unwrap().2, "Connection: close");
        r = b"HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec();
        assert!(!reutilizable(r, Fin::Eof).unwrap().2, "HTTP/1.0");
        // Bytes de mas detras del cuerpo: ni se da por buena ni se guarda.
        let mut sobra = con_cl("200 OK", b"abc", 3);
        sobra.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (crudo, libre) = rt
            .block_on(async {
                let f = Falso { respuesta: sobra, pos: 0, trozo: 4096, fin: Fin::Colgado, escrito: Vec::new() };
                let op = OpcionesGet::nuevas(String::new(), String::new(), 0, 0).unwrap();
                intercambio_reutilizable(Box::new(f), b"GET / HTTP/1.1\r\n\r\n", &op.0).await
            })
            .unwrap();
        assert!(libre.is_none());
        assert!(respuesta_http(&crudo, MAX_CUERPO_GET, true).is_err());
    }

    #[test]
    fn sin_longitud_lee_hasta_el_cierre_y_no_guarda() {
        let r = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhola \r\n0\r\n\r\n".to_vec();
        let (c, b, libre) = reutilizable(r, Fin::Eof).unwrap();
        assert_eq!((200, b"hola ".to_vec(), false), (c, b, libre));
        let mut sin = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        sin.extend_from_slice(&[1u8; 10]);
        assert!(reutilizable(sin, Fin::Eof).is_err(), "un 200 sin longitud sigue sin valer");
    }

    #[test]
    fn una_conexion_guardada_que_el_servidor_cerro_se_distingue() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        for fin in [Fin::Eof, Fin::Error] {
            let e = rt
                .block_on(async {
                    let f = Falso { respuesta: Vec::new(), pos: 0, trozo: 10, fin, escrito: Vec::new() };
                    let op = OpcionesGet::nuevas(String::new(), String::new(), 0, 0).unwrap();
                    intercambio_reutilizable(Box::new(f), b"GET / HTTP/1.1\r\n\r\n", &op.0).await
                })
                .err()
                .expect("sin respuesta es error");
            assert!(e.downcast_ref::<CerradaSinRespuesta>().is_some(), "{e:#}");
        }
    }

    /// `conectar_con_reintentos` con una conexion que falla las primeras `fallos`
    /// veces y luego da flujo: (resultado, intentos hechos).
    fn reintentos(fallos: u32, plazo: Duration, intentos: u32, cada_uno: Duration) -> (Result<&'static str>, u32) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let hechos = std::cell::Cell::new(0u32);
        let r = rt.block_on(conectar_con_reintentos(plazo, intentos, Duration::from_millis(5), || {
            hechos.set(hechos.get() + 1);
            let n = hechos.get();
            async move {
                tokio::time::sleep(cada_uno).await;
                if n <= fallos { Err(std::io::Error::other(format!("fallo {n}"))) } else { Ok("flujo") }
            }
        }));
        (r, hechos.get())
    }

    #[test]
    fn a_la_primera_no_se_repite() {
        let (r, hechos) = reintentos(0, Duration::from_secs(5), 6, Duration::ZERO);
        assert_eq!("flujo", r.unwrap());
        assert_eq!(1, hechos);
    }

    #[test]
    fn la_conexion_que_falla_se_reintenta() {
        let (r, hechos) = reintentos(3, Duration::from_secs(5), 6, Duration::ZERO);
        assert_eq!("flujo", r.unwrap());
        assert_eq!(4, hechos);
    }

    #[test]
    fn se_rinde_a_los_intentos_con_el_ultimo_error() {
        let (r, hechos) = reintentos(99, Duration::from_secs(5), 3, Duration::ZERO);
        assert_eq!(3, hechos);
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("fallo 3"), "{e}");
    }

    #[test]
    fn el_plazo_es_de_todos_los_intentos_juntos() {
        // Cada intento tardaria 40 ms; en 100 ms no caben los seis.
        let t = Instant::now();
        let (r, hechos) = reintentos(99, Duration::from_millis(100), 6, Duration::from_millis(40));
        assert!(r.is_err());
        assert!(hechos < 6, "{hechos} intentos");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn la_reserva_guarda_cuatro_y_caduca() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let reserva: ReservaHttp = Arc::new(Mutex::new(HashMap::new()));
            let clave: ClaveHttp = ("a.onion".into(), 80, false);
            for _ in 0..6 {
                let f = Falso { respuesta: Vec::new(), pos: 0, trozo: 1, fin: Fin::Colgado, escrito: Vec::new() };
                devolver_libre(&reserva, clave.clone(), Box::new(f));
            }
            assert_eq!(MAX_LIBRES_HTTP, sin_envenenar(&reserva)[&clave].len());
            assert!(tomar_libre(&reserva, &("b.onion".into(), 80, false)).is_none(), "otro destino no comparte");
            assert!(tomar_libre(&reserva, &clave).is_some());
            // Una guardada hace mas del plazo no se entrega.
            sin_envenenar(&reserva).get_mut(&clave).unwrap().iter_mut().for_each(|f| f.desde = Instant::now() - ESPERA_LIBRE_HTTP - Duration::from_secs(1));
            assert!(tomar_libre(&reserva, &clave).is_none());
            assert!(sin_envenenar(&reserva).get(&clave).is_none());
        });
    }
}

/// O224 / O232 (y O233): un onion que no acaba de contestar.
///
/// Las de la tabla corren siempre. Las otras van **por Tor de verdad** y
/// tardan minutos: llevan `#[ignore]` y se lanzan a mano, de una en una
/// (comparten un interruptor global para el control):
///
/// ```text
/// cargo test --release o224_ -- --ignored --nocapture --test-threads=1
/// ```
///
/// El servicio de prueba es un servicio onion de arti, sin nada nuestro
/// dentro, al que se le pone una averia: **retiene** (ni acepta ni rechaza)
/// la primera peticion de encuentro que le llega. Quien la mando se queda
/// esperando el RENDEZVOUS2, que es lo que se vio en las rondas por Tor. El
/// cliente es un nodo de verdad (`start`) y sondea con `channel_fetch`, el
/// codigo de produccion.
#[cfg(test)]
mod onion_colgado_test {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn un_destino_que_nunca_se_colgo_conecta_como_siempre() {
        let s = Soltados::nuevo();
        assert_eq!((None, false), s.al_empezar("a.onion"), "sin ficha y sin intento de mas");
        assert!(sin_envenenar(&s.0).is_empty(), "preguntar no apunta nada");
    }

    #[test]
    fn tras_agotar_el_plazo_la_ficha_del_destino_no_cambia_hasta_que_otro_intento_entra() {
        SIN_O224.store(false, Ordering::SeqCst);
        let s = Soltados::nuevo();
        s.colgado("a.onion");
        // O256: el intento siguiente NO sale solo con ficha nueva; sale con la de siempre (se suma al intento vivo)...
        assert_eq!((None, true), s.al_empezar("a.onion"));
        // ...y a su lado otro con una candidata, que solo pasa a ser la del destino si es el que entra.
        let otra = s.ficha_candidata("a.onion").expect("hay ficha");
        assert!(sin_envenenar(&s.0)["a.onion"].ficha.is_none(), "todavia no ha ganado nadie");
        s.fijar("a.onion", otra);
        assert_eq!((Some(otra), false), s.al_empezar("a.onion"), "sin otro plazo vencido, ni intento de mas ni ficha nueva");
        // Otro destino no se entera.
        assert_eq!((None, false), s.al_empezar("b.onion"));
        assert!(!sin_envenenar(&s.0).contains_key("b.onion"));
    }

    #[test]
    fn hay_un_tope_de_fichas_por_destino_y_hora() {
        SIN_O224.store(false, Ordering::SeqCst);
        let s = Soltados::nuevo();
        let mut dadas = 0;
        for _ in 0..(MAX_FICHAS_POR_HORA + 4) {
            s.colgado("a.onion");
            assert_eq!((None, true), s.al_empezar("a.onion"));
            if s.ficha_candidata("a.onion").is_some() {
                dadas += 1;
            }
        }
        assert_eq!(MAX_FICHAS_POR_HORA, dadas, "pasado el tope sale solo el intento de siempre");
    }

    #[test]
    fn la_ficha_de_un_intento_mas_no_es_la_del_destino_hasta_que_ese_intento_gana() {
        SIN_O224.store(false, Ordering::SeqCst);
        let s = Soltados::nuevo();
        assert_eq!((None, false), s.al_empezar("a.onion"));
        let otra = s.ficha_candidata("a.onion").expect("hay ficha");
        // El intento viejo sigue siendo el del destino: quien llegue ahora se suma a el.
        assert_eq!((None, false), s.al_empezar("a.onion"));
        // Gana el de la ficha nueva: desde ahora se va por su circuito.
        s.fijar("a.onion", otra);
        assert_eq!((Some(otra), false), s.al_empezar("a.onion"));
        // Las candidatas cuentan para el tope de la hora, ganen o no; pasado el tope no hay mas.
        let mut dadas = 1;
        while s.ficha_candidata("a.onion").is_some() {
            dadas += 1;
            assert!(dadas <= MAX_FICHAS_POR_HORA, "sin tope");
        }
        assert_eq!(MAX_FICHAS_POR_HORA, dadas);
        assert_eq!((Some(otra), false), s.al_empezar("a.onion"), "y la del destino no se ha movido");
    }

    #[test]
    fn el_intento_siguiente_a_uno_que_agoto_su_plazo_conectando_lo_sabe_una_vez() {
        SIN_O224.store(false, Ordering::SeqCst);
        let s = Soltados::nuevo();
        s.colgado("a.onion");
        assert_eq!((None, true), s.al_empezar("a.onion"), "sale con la ficha de siempre (se suma al intento vivo) y sabe que venia colgado");
        assert_eq!((None, false), s.al_empezar("a.onion"));
        assert_eq!((None, false), s.al_empezar("b.onion"));
    }

    // ---------------- Por Tor de verdad ----------------

    struct Mudo;
    impl Retrollamada for Mudo {
        fn status(&self, _: &str) {}
        fn message(&self, _: &[u8]) {}
        fn channel_request(&self, _: &str, _: &[u8]) -> Option<Vec<u8>> {
            None
        }
        fn invitation_request(&self, _: &[u8]) -> Option<Vec<u8>> {
            None
        }
    }

    fn semilla(etiqueta: &str) -> [u8; 32] {
        use std::hash::{Hash, Hasher};
        let ahora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let mut s = [0u8; 32];
        for (i, trozo) in s.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (etiqueta, i, std::process::id(), ahora).hash(&mut h);
            trozo.copy_from_slice(&h.finish().to_le_bytes());
        }
        s
    }

    fn nodo(nombre: &str) -> (Node, PathBuf) {
        nodo_con(nombre, String::new(), String::new()).expect("Tor arranca")
    }

    /// Como [nodo], saliendo por los puentes `bridges` con el binario de transportes `pt_binary` (vacios: directo).
    fn nodo_con(nombre: &str, bridges: String, pt_binary: String) -> Result<(Node, PathBuf)> {
        let dir = std::env::temp_dir().join(format!("privchat-o224-{nombre}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("estado")).unwrap();
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        init_crypto_provider();
        init_logging(true);
        if let Ok(filtro) = std::env::var("PRIVCHAT_O224_LOG_ARTI") {
            init_tracing(&filtro);
        }
        let node = start(Arranque {
            state_dir: dir.join("estado").to_string_lossy().into_owned(),
            cache_dir: dir.join("cache").to_string_lossy().into_owned(),
            seed: Zeroizing::new(semilla(nombre)),
            bridges,
            pt_binary,
            callback: Arc::new(Mudo),
        })?;
        Ok((node, dir))
    }

    /// Lo que el servicio de prueba hace mal.
    #[derive(Clone, Copy)]
    pub(super) enum Averia {
        /// Retiene las primeras `n` peticiones de encuentro.
        RetenerEncuentros(usize),
        /// Acepta CADA peticion de encuentro, pero tarda estos segundos en
        /// hacerlo: un servicio (o un camino) lento, no roto.
        EncuentroLento(u64),
        /// En cada circuito atiende el primer flujo y retiene los demas: el
        /// circuito sigue abierto para el cliente y ya no le contesta nadie.
        UnFlujoPorCircuito,
    }

    pub(super) struct Servicio {
        pub(super) onion: String,
        pub(super) encuentros: Arc<AtomicUsize>,
        pub(super) atendidos: Arc<AtomicUsize>,
        pub(super) primer_retenido: Arc<Mutex<Option<Instant>>>,
        _vivo: Arc<RunningOnionService>,
    }

    /// Un servicio onion de arti, levantado en el cliente Tor de `node`, que contesta a un sondeo con lo mismo que le llega.
    pub(super) fn servicio(node: &Node, averia: Averia) -> Servicio {
        servicio_con_apodo(node, averia, "prueba")
    }

    /// Varios en el mismo nodo: cada uno con su apodo y su direccion.
    pub(super) fn servicio_con_apodo(node: &Node, averia: Averia, apodo: &str) -> Servicio {
        let keypair = HsIdKeypair::from(ExpandedKeypair::from(&Keypair::from_bytes(&semilla(apodo))));
        let cfg = OnionServiceConfigBuilder::default().nickname(apodo.parse().unwrap()).build().unwrap();
        let encuentros = Arc::new(AtomicUsize::new(0));
        let atendidos = Arc::new(AtomicUsize::new(0));
        let primer_retenido = Arc::new(Mutex::new(None));
        let (enc, ate, pri) = (Arc::clone(&encuentros), Arc::clone(&atendidos), Arc::clone(&primer_retenido));
        let (vivo, onion) = node.runtime.block_on(async {
            let (service, peticiones) = node
                .client
                .launch_onion_service_with_hsid(cfg, keypair)
                .expect("se publica")
                .expect("no habia otro");
            let onion = service.onion_address().expect("direccion").display_unredacted().to_string();
            tokio::spawn(async move {
                let mut peticiones = Box::pin(peticiones);
                let mut retenidas = Vec::new();
                while let Some(peticion) = peticiones.next().await {
                    let n = enc.fetch_add(1, Ordering::SeqCst) + 1;
                    if let Averia::RetenerEncuentros(k) = averia {
                        if n <= k {
                            eprintln!("  [servicio] peticion de encuentro n.o {n}: RETENIDA");
                            sin_envenenar(&pri).get_or_insert_with(Instant::now);
                            retenidas.push(peticion);
                            continue;
                        }
                    }
                    let tarda = match averia {
                        Averia::EncuentroLento(s) => {
                            sin_envenenar(&pri).get_or_insert_with(Instant::now);
                            Duration::from_secs(s)
                        }
                        _ => Duration::ZERO,
                    };
                    eprintln!("  [servicio] peticion de encuentro n.o {n}: aceptada{}", if tarda.is_zero() { String::new() } else { format!(" dentro de {} s", tarda.as_secs()) });
                    let ate = Arc::clone(&ate);
                    tokio::spawn(async move {
                        if !tarda.is_zero() {
                            tokio::time::sleep(tarda).await;
                        }
                        let Ok(flujos) = peticion.accept().await else { return };
                        let mut flujos = Box::pin(flujos);
                        let mut vistos = 0usize;
                        let mut retenidos = Vec::new();
                        while let Some(flujo) = flujos.next().await {
                            vistos += 1;
                            if matches!(averia, Averia::UnFlujoPorCircuito) && vistos > 1 {
                                eprintln!("  [servicio] flujo n.o {vistos} de ese circuito: RETENIDO");
                                retenidos.push(flujo);
                                continue;
                            }
                            let ate = Arc::clone(&ate);
                            tokio::spawn(async move {
                                let Ok(mut s) = flujo.accept(Connected::new_empty()).await else { return };
                                let Ok(Some(largo)) = leer_cabecera(&mut s).await else { return };
                                let Ok(cuerpo) = leer_cuerpo(&mut s, largo as usize).await else { return };
                                let _ = s.write_all(&(cuerpo.len() as u32).to_be_bytes()).await;
                                let _ = s.write_all(&cuerpo).await;
                                let _ = s.flush().await;
                                ate.fetch_add(1, Ordering::SeqCst);
                                // Hasta que el cliente cierre.
                                let _ = leer_cabecera(&mut s).await;
                            });
                        }
                    });
                }
            });
            (service, onion)
        });
        Servicio { onion, encuentros, atendidos, primer_retenido, _vivo: vivo }
    }

    struct Ronda {
        /// Desde que el servicio retuvo el primer encuentro hasta que el cliente tuvo respuesta.
        contesta: Option<Duration>,
        encuentros: usize,
    }

    fn ronda_o224(sin_arreglo: bool, tope: Duration) -> Ronda {
        SIN_O224.store(sin_arreglo, Ordering::SeqCst);
        eprintln!("== O224, {}", if sin_arreglo { "CONTROL: con el codigo de antes" } else { "con el arreglo" });
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, Averia::RetenerEncuentros(1));
        eprintln!("  servicio de prueba publicado; se le sondea hasta que conteste (tope {} s)", tope.as_secs());
        let t0 = Instant::now();
        let mut contesta = None;
        let mut n = 0;
        while t0.elapsed() < tope {
            n += 1;
            let antes = Instant::now();
            let r = channel_fetch(&cliente, &s.onion, b"hola");
            let desde_retenido = (*sin_envenenar(&s.primer_retenido)).map(|t| t.elapsed().as_secs());
            match r {
                Ok(cuerpo) => {
                    assert_eq!(b"hola".to_vec(), cuerpo);
                    let cuando = (*sin_envenenar(&s.primer_retenido)).map(|t| t.elapsed());
                    eprintln!("  sondeo {n}: CONTESTA en {} s (a los {:?} s de retenerse el primer encuentro)", antes.elapsed().as_secs(), desde_retenido);
                    contesta = cuando;
                    break;
                }
                Err(e) => {
                    let texto = format!("{e:#}");
                    eprintln!("  sondeo {n}: falla a los {} s (retenido hace {:?} s): {}", antes.elapsed().as_secs(), desde_retenido, &texto[..texto.len().min(110)]);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let encuentros = s.encuentros.load(Ordering::SeqCst);
        eprintln!("  encuentros que le llegaron al servicio: {encuentros}; sondeos atendidos: {}", s.atendidos.load(Ordering::SeqCst));
        SIN_O224.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        Ronda { contesta, encuentros }
    }

    struct RondaO233 {
        /// Como acabo cada sondeo tras el primero que contesto: (segundos, contesto).
        siguientes: Vec<(u64, bool)>,
        /// Los encuentros que el servicio habia visto cuando contesto el primer sondeo, y al final.
        encuentros_al_contestar: usize,
        encuentros: usize,
    }

    fn ronda_o233(sin_arreglo: bool, cuantos: usize) -> RondaO233 {
        SIN_O233.store(sin_arreglo, Ordering::SeqCst);
        eprintln!("== O233, {}", if sin_arreglo { "CONTROL: con el codigo de antes" } else { "con el arreglo" });
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, Averia::UnFlujoPorCircuito);
        // El primero, hasta que conteste (el descriptor tarda un poco en estar). Este va SIN la carrera de O224: si
        // tarda mas de 20 s saldria otro intento a su lado, y su encuentro, al completarse despues, se contaria abajo
        // como un encuentro «nuevo» que nadie pidio por el circuito mudo (paso una vez, con el control en rojo).
        SIN_O224.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        loop {
            match channel_fetch(&cliente, &s.onion, b"uno") {
                Ok(c) => {
                    assert_eq!(b"uno".to_vec(), c);
                    eprintln!("  primer sondeo: contesta a los {} s; encuentros {}", t0.elapsed().as_secs(), s.encuentros.load(Ordering::SeqCst));
                    break;
                }
                Err(e) => {
                    assert!(t0.elapsed() < Duration::from_secs(300), "el servicio de prueba no llega a contestar: {e:#}");
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
        }
        SIN_O224.store(false, Ordering::SeqCst);
        // A partir de aqui ese circuito ya no contesta a nadie: el servicio retiene sus flujos.
        let encuentros_al_contestar = s.encuentros.load(Ordering::SeqCst);
        let mut siguientes = Vec::new();
        for n in 0..cuantos {
            std::thread::sleep(Duration::from_secs(2));
            let antes = Instant::now();
            let r = channel_fetch(&cliente, &s.onion, b"dos");
            let ok = matches!(&r, Ok(c) if c == b"dos");
            let detalle = r.err().map(|e| format!("{e:#}")).unwrap_or_default();
            eprintln!(
                "  sondeo {} por el circuito que ya no contesta: {} a los {} s; encuentros {} {}",
                n + 2,
                if ok { "CONTESTA" } else { "falla" },
                antes.elapsed().as_secs(),
                s.encuentros.load(Ordering::SeqCst),
                &detalle[..detalle.len().min(120)]
            );
            siguientes.push((antes.elapsed().as_secs(), ok));
        }
        let encuentros = s.encuentros.load(Ordering::SeqCst);
        SIN_O233.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        RondaO233 { siguientes, encuentros_al_contestar, encuentros }
    }

    /// **O233, con el arreglo**: el sondeo que encuentra el circuito mudo pide
    /// otro en la misma llamada y tiene respuesta.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o233_el_sondeo_pide_otro_circuito_cuando_el_que_hay_no_contesta() {
        let r = ronda_o233(false, 3);
        assert!(r.siguientes.iter().all(|(_, ok)| *ok), "los tres contestan: {:?}", r.siguientes);
        assert!(r.siguientes.iter().all(|(s, _)| *s < 45), "y dentro del plazo de un sondeo: {:?}", r.siguientes);
        assert!(r.encuentros >= r.encuentros_al_contestar + 3, "cada uno necesito su encuentro nuevo: {} -> {}", r.encuentros_al_contestar, r.encuentros);
    }

    /// **O233, el control**: con el codigo de antes, los sondeos siguientes
    /// caducan uno tras otro por el mismo circuito y arti no pide otro.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o233_control_con_el_codigo_de_antes_los_sondeos_caducan_por_el_mismo_circuito() {
        let r = ronda_o233(true, 3);
        assert!(r.siguientes.iter().all(|(_, ok)| !*ok), "ninguno contesta: {:?}", r.siguientes);
        assert_eq!(r.encuentros_al_contestar, r.encuentros, "y arti no ha pedido ningun encuentro nuevo");
    }

    struct RondaLenta {
        /// Desde que al servicio le llego el primer encuentro hasta que el cliente tuvo respuesta.
        contesta: Option<Duration>,
        /// Lo que tardo el sondeo siguiente al primero que contesto (tiene que ir por el circuito que ya hay).
        siguiente: Option<u64>,
        encuentros: usize,
    }

    /// Un servicio que tarda 28 s en completar cada encuentro: mas que el plazo
    /// de conexion del sondeo (20 s), menos que el del sondeo entero (60 s).
    /// Con la primera forma de O224 (a los 20 s se dejaba el intento y se
    /// empezaba otro de cero) no contestaba hasta gastar las fichas de la hora:
    /// 148 s, contra 29 s con el codigo de antes de O224.
    fn ronda_lenta(sin_arreglo: bool, tope: Duration) -> RondaLenta {
        SIN_O224.store(sin_arreglo, Ordering::SeqCst);
        eprintln!("== servicio LENTO (28 s por encuentro), {}", if sin_arreglo { "CONTROL: con el codigo de antes" } else { "con el arreglo" });
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, Averia::EncuentroLento(28));
        let t0 = Instant::now();
        let mut contesta = None;
        let mut n = 0;
        while t0.elapsed() < tope {
            n += 1;
            let antes = Instant::now();
            let r = channel_fetch(&cliente, &s.onion, b"hola");
            let desde = (*sin_envenenar(&s.primer_retenido)).map(|t| t.elapsed());
            match r {
                Ok(cuerpo) => {
                    assert_eq!(b"hola".to_vec(), cuerpo);
                    eprintln!("  sondeo {n}: CONTESTA en {} s (a los {:?} s del primer encuentro); encuentros {}", antes.elapsed().as_secs(), desde.map(|d| d.as_secs()), s.encuentros.load(Ordering::SeqCst));
                    contesta = desde;
                    break;
                }
                Err(e) => {
                    let texto = format!("{e:#}");
                    eprintln!("  sondeo {n}: falla a los {} s (primer encuentro hace {:?} s); encuentros {}: {}", antes.elapsed().as_secs(), desde.map(|d| d.as_secs()), s.encuentros.load(Ordering::SeqCst), &texto[..texto.len().min(90)]);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        // El sondeo siguiente: por el circuito que ya entro, sin esperar otros 28 s.
        let mut siguiente = None;
        if contesta.is_some() {
            std::thread::sleep(Duration::from_secs(2));
            let antes = Instant::now();
            let ok = channel_fetch(&cliente, &s.onion, b"hola").is_ok();
            eprintln!("  el sondeo siguiente: {} a los {} s; encuentros {}", if ok { "CONTESTA" } else { "falla" }, antes.elapsed().as_secs(), s.encuentros.load(Ordering::SeqCst));
            if ok {
                siguiente = Some(antes.elapsed().as_secs());
            }
        }
        let encuentros = s.encuentros.load(Ordering::SeqCst);
        SIN_O224.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        RondaLenta { contesta, siguiente, encuentros }
    }

    /// **Un servicio lento, con el arreglo**: una conexion que tarda mas que el
    /// plazo de conexion del sondeo pero va a entrar no se abandona; contesta
    /// cuando entra, como antes de O224, y el sondeo siguiente va por ella.
    #[test]
    #[ignore = "por Tor de verdad: unos dos minutos"]
    fn o224_un_servicio_lento_contesta_igual_que_antes() {
        let r = ronda_lenta(false, Duration::from_secs(300));
        let d = r.contesta.expect("el servicio lento contesta");
        assert!(d < Duration::from_secs(45), "contesto a los {} s del primer encuentro; con el codigo de antes, a los ~30 s", d.as_secs());
        let s = r.siguiente.expect("y el sondeo siguiente tambien");
        assert!(s < 15, "el sondeo siguiente tardo {s} s: no fue por el circuito que ya habia (encuentros: {})", r.encuentros);
    }

    /// **Un servicio lento, el control**: con el codigo de antes contesta en
    /// cuanto el encuentro se completa.
    #[test]
    #[ignore = "por Tor de verdad: unos dos minutos"]
    fn o224_control_un_servicio_lento_con_el_codigo_de_antes() {
        let r = ronda_lenta(true, Duration::from_secs(300));
        let d = r.contesta.expect("el servicio lento contesta");
        assert!(d < Duration::from_secs(45), "contesto a los {} s", d.as_secs());
    }

    struct RondaEnvio {
        /// Desde que al servicio le llego (o retuvo) el primer encuentro hasta que un envio entro.
        entra: Option<Duration>,
        /// Envios que fallaron habiendo empezado cuando el primer encuentro ya llevaba `listo_a_los` segundos.
        fallos_tardios: usize,
        encuentros: usize,
    }

    /// `send` contra el servicio de prueba, hasta que un envio entre. Entre un
    /// envio fallido y el siguiente se espera lo que diga `esperas` (el ultimo
    /// valor se repite): `[2]` es insistir; `[30, 60, 300]`, el calendario de
    /// la cola de mensajes (RetryPolicy).
    fn ronda_envio(averia: Averia, sin_arreglo: bool, esperas: &[u64], tope: Duration, listo_a_los: u64) -> RondaEnvio {
        SIN_O224.store(sin_arreglo, Ordering::SeqCst);
        eprintln!(
            "== ENVIO, {}, reintentos a los {esperas:?} s, {}",
            match averia {
                Averia::EncuentroLento(s) => format!("servicio LENTO ({s} s por encuentro)"),
                Averia::RetenerEncuentros(n) => format!("servicio que RETIENE {n} encuentro(s)"),
                Averia::UnFlujoPorCircuito => "un flujo por circuito".to_string(),
            },
            if sin_arreglo { "CONTROL: con el codigo de antes de O224" } else { "con el arreglo" }
        );
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, averia);
        // Que el descriptor este subido antes del primer envio: si no, los primeros plazos vencen sin que al servicio le llegue nada.
        std::thread::sleep(Duration::from_secs(60));
        let t0 = Instant::now();
        let mut entra = None;
        let mut fallos_tardios = 0;
        let mut n = 0;
        while t0.elapsed() < tope {
            let desde_al_empezar = (*sin_envenenar(&s.primer_retenido)).map(|t| t.elapsed().as_secs());
            let antes = Instant::now();
            let r = send(&cliente, s.onion.clone(), b"hola".to_vec());
            let desde = (*sin_envenenar(&s.primer_retenido)).map(|t| t.elapsed());
            match r {
                Ok(()) => {
                    eprintln!("  envio {}: ENTRA en {} s (a los {:?} s del primer encuentro); encuentros {}", n + 1, antes.elapsed().as_secs(), desde.map(|d| d.as_secs()), s.encuentros.load(Ordering::SeqCst));
                    entra = desde;
                    break;
                }
                Err(e) => {
                    let texto = format!("{e:#}");
                    eprintln!("  envio {}: falla a los {} s (empezo con el primer encuentro hace {desde_al_empezar:?} s); encuentros {}: {}", n + 1, antes.elapsed().as_secs(), s.encuentros.load(Ordering::SeqCst), &texto[..texto.len().min(90)]);
                    if desde_al_empezar.is_some_and(|d| d >= listo_a_los) {
                        fallos_tardios += 1;
                    }
                }
            }
            let espera = esperas[n.min(esperas.len() - 1)];
            n += 1;
            std::thread::sleep(Duration::from_secs(espera));
        }
        let encuentros = s.encuentros.load(Ordering::SeqCst);
        eprintln!("  encuentros que le llegaron al servicio: {encuentros}; envios: {}", n + 1);
        SIN_O224.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        RondaEnvio { entra, fallos_tardios, encuentros }
    }

    /// Lo que se afirma del envio a un servicio que tarda 55 s por encuentro,
    /// mas que el plazo de conexion de `send` (45 s): entra en cuanto esa
    /// conexion lenta esta hecha, es decir, ningun envio que EMPIECE pasados
    /// 62 s del primer encuentro falla. Con la forma de O224 de antes de O256
    /// (el reintento salia solo con ficha nueva, de cero) ninguno de 31 envios
    /// entro en 600 s.
    fn afirma_envio_lento(r: &RondaEnvio, tope_s: u64) {
        let d = r.entra.expect("el envio a un servicio lento acaba entrando");
        assert_eq!(0, r.fallos_tardios, "fallo algun envio que empezo con la conexion lenta ya hecha (encuentros: {})", r.encuentros);
        assert!(d < Duration::from_secs(tope_s), "entro a los {} s del primer encuentro", d.as_secs());
    }

    /// **O256, con el arreglo**: insistiendo cada 2 s, el envio entra como
    /// con el codigo de antes de O224, a los ~55 s del primer encuentro.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o256_el_envio_a_un_servicio_lento_entra_como_antes() {
        afirma_envio_lento(&ronda_envio(Averia::EncuentroLento(55), false, &[2], Duration::from_secs(420), 62), 80);
    }

    /// **O256, el control**: lo mismo con el codigo de antes de O224.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o256_control_el_envio_a_un_servicio_lento_con_el_codigo_de_antes() {
        afirma_envio_lento(&ronda_envio(Averia::EncuentroLento(55), true, &[2], Duration::from_secs(420), 62), 80);
    }

    /// **O256, con el calendario de la cola de mensajes** (30 s, 1 min,
    /// 5 min): el primer reintento empieza con la conexion lenta ya hecha, y entra.
    #[test]
    #[ignore = "por Tor de verdad: unos cuatro minutos"]
    fn o256_el_envio_a_un_servicio_lento_con_el_calendario_de_la_cola() {
        afirma_envio_lento(&ronda_envio(Averia::EncuentroLento(55), false, &[30, 60, 300], Duration::from_secs(600), 62), 150);
    }

    /// **O256, el control del calendario**: con el codigo de antes de O224.
    #[test]
    #[ignore = "por Tor de verdad: unos cuatro minutos"]
    fn o256_control_el_calendario_de_la_cola_con_el_codigo_de_antes() {
        afirma_envio_lento(&ronda_envio(Averia::EncuentroLento(55), true, &[30, 60, 300], Duration::from_secs(600), 62), 150);
    }

    /// **O224 por `send`, con el arreglo**: el reintento que sigue al envio
    /// que agoto su plazo no espera al encuentro retenido (490 s); el intento
    /// de la ficha nueva abre otro y entra.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o256_el_reenvio_no_se_cuelga_del_encuentro_que_no_llega() {
        let r = ronda_envio(Averia::RetenerEncuentros(1), false, &[2], Duration::from_secs(300), u64::MAX);
        let d = r.entra.expect("con el arreglo el envio entra");
        assert!(d < Duration::from_secs(150), "entro a los {} s de retenerse el primer encuentro", d.as_secs());
        assert!(r.encuentros >= 2, "el reintento abrio su propio encuentro");
    }

    /// **O224 por `send`, el control**: con el codigo de antes el reenvio se
    /// suma al intento que arti sigue esperando.
    #[test]
    #[ignore = "por Tor de verdad: unos diez minutos"]
    fn o256_control_el_reenvio_con_el_codigo_de_antes_espera_al_intento_colgado() {
        let r = ronda_envio(Averia::RetenerEncuentros(1), true, &[2], Duration::from_secs(780), u64::MAX);
        match r.entra {
            Some(d) => assert!(d > Duration::from_secs(150), "con el codigo de antes entro a los {} s: no reproduce", d.as_secs()),
            None => eprintln!("  (no entro en todo el tope)"),
        }
    }

    /// **Una medida, no una prueba** (no afirma nada del codigo): cuanto tarda
    /// la `connect` de arti a un onion nuestro desde clientes **recien
    /// creados**, por puentes obfs4 o directo. Cada cliente conecta una vez con
    /// cada uno de los servicios de un nodo servidor (que sale directo), asi
    /// que cada conexion es una entera: descriptor, introduccion y encuentro.
    ///
    /// ```text
    /// PRIVCHAT_O224_PUENTES=obfs4|directo PRIVCHAT_O224_CLIENTES=6 PRIVCHAT_O224_SERVICIOS=5 \
    ///   cargo test --release medida_de_conexion -- --ignored --nocapture --test-threads=1
    /// ```
    ///
    /// Los puentes son los obfs4 de `escritorio/src/jvmMain/resources/puentes_incorporados.txt`
    /// y el binario, `nativo/windows-x86_64/lyrebird.exe` (o el de la plataforma).
    #[test]
    #[ignore = "por Tor de verdad y por puentes: decenas de minutos"]
    fn medida_de_conexion_a_un_onion_desde_clientes_recien_creados() {
        let modo = std::env::var("PRIVCHAT_O224_PUENTES").unwrap_or_else(|_| "obfs4".into());
        let cuantos: usize = std::env::var("PRIVCHAT_O224_CLIENTES").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
        let n_servicios: usize = std::env::var("PRIVCHAT_O224_SERVICIOS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
        let raiz = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let (bridges, pt) = if modo == "obfs4" {
            let texto = std::fs::read_to_string(raiz.join("escritorio/src/jvmMain/resources/puentes_incorporados.txt")).expect("la lista de puentes");
            let lineas: Vec<&str> = texto.lines().map(str::trim).filter(|l| l.starts_with("obfs4 ")).collect();
            let binario = if cfg!(windows) { "nativo/windows-x86_64/lyrebird.exe" } else { "nativo/linux-x86_64/lyrebird" };
            eprintln!("== medida por puentes: {} lineas obfs4 de la aplicacion, {}", lineas.len(), binario);
            (lineas.join("\n"), raiz.join(binario).to_string_lossy().into_owned())
        } else {
            eprintln!("== medida DIRECTA (sin puentes)");
            (String::new(), String::new())
        };
        let (servidor, dir_s) = nodo("servidor");
        let servicios: Vec<Servicio> = (0..n_servicios).map(|i| servicio_con_apodo(&servidor, Averia::RetenerEncuentros(0), &format!("medida{i}"))).collect();
        // Uno aparte, para saber cuando el cliente ya puede hacer circuitos (con puentes, `start` vuelve antes).
        let calentamiento = servicio_con_apodo(&servidor, Averia::RetenerEncuentros(0), "calentamiento");
        eprintln!("  {} servicios publicados en el servidor (directo); se les da un minuto para que suban sus descriptores", servicios.len());
        std::thread::sleep(Duration::from_secs(60));

        // (cliente, servicio, segundos de connect, como acabo)
        let mut medidas: Vec<(usize, usize, f64, bool)> = Vec::new();
        let mut arranques = Vec::new();
        let plazo_arranque: u64 = std::env::var("PRIVCHAT_O224_PLAZO_ARRANQUE").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
        let mut sin_arrancar = 0;
        let mut primeras_de_todas: Vec<f64> = Vec::new();
        for c in 0..cuantos {
            let antes = Instant::now();
            // Con plazo: si los puentes no conectan, `create_bootstrapped` no vuelve nunca.
            let (tx, rx) = std::sync::mpsc::channel();
            let (nombre, b, p) = (format!("cliente{c}"), bridges.clone(), pt.clone());
            std::thread::spawn(move || {
                let _ = tx.send(nodo_con(&nombre, b, p));
            });
            let (cliente, dir_c) = match rx.recv_timeout(Duration::from_secs(plazo_arranque)) {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => {
                    eprintln!("  cliente {c}: Tor NO arranca por {modo} a los {} s: {e:#}", antes.elapsed().as_secs());
                    continue;
                }
                Err(_) => {
                    eprintln!("  cliente {c}: Tor SIN arrancar por {modo} a los {plazo_arranque} s: se deja");
                    sin_arrancar += 1;
                    if sin_arrancar >= 2 && arranques.is_empty() {
                        eprintln!("  dos clientes seguidos sin arrancar y ninguno arrancado: no se insiste");
                        break;
                    }
                    continue;
                }
            };
            let arranque = antes.elapsed().as_secs_f64();
            arranques.push(arranque);
            eprintln!("  cliente {c}: `start` vuelve a los {arranque:.0} s (puentes aceptados: {})", cliente.bridges_in_use);
            // Hasta que entra la primera conexion a un onion (el de calentamiento): lo que ve quien acaba de abrir la app.
            let mut primera = None;
            let mut errores = 0;
            while antes.elapsed() < Duration::from_secs(plazo_arranque) {
                let r = cliente.runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(120), cliente.client.connect((calentamiento.onion.as_str(), VIRTUAL_PORT))).await
                });
                match r {
                    Ok(Ok(_)) => {
                        primera = Some(antes.elapsed().as_secs_f64());
                        break;
                    }
                    Ok(Err(e)) => {
                        errores += 1;
                        if errores <= 3 {
                            let texto = format!("{e}");
                            eprintln!("    aun no ({:.0} s): {}", antes.elapsed().as_secs_f64(), &texto[..texto.len().min(110)]);
                        }
                        std::thread::sleep(Duration::from_secs(3));
                    }
                    Err(_) => eprintln!("    aun no ({:.0} s): 120 s sin acabar", antes.elapsed().as_secs_f64()),
                }
            }
            let Some(primera) = primera else {
                eprintln!("  cliente {c}: NINGUNA conexion a un onion por {modo} en {plazo_arranque} s ({errores} errores): se deja");
                sin_arrancar += 1;
                drop(cliente);
                let _ = std::fs::remove_dir_all(dir_c);
                if sin_arrancar >= 2 && primeras_de_todas.is_empty() {
                    eprintln!("  dos clientes seguidos sin conectar y ninguno conectado: no se insiste");
                    break;
                }
                continue;
            };
            eprintln!("  cliente {c}: primera conexion a un onion a los {primera:.0} s de crearlo ({errores} errores antes)");
            primeras_de_todas.push(primera);
            for (i, s) in servicios.iter().enumerate() {
                let antes = Instant::now();
                // La `connect` de arti, tal cual, con un plazo largo: lo que se mide es lo que tarda, no nuestro plazo.
                let r = cliente.runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(240), cliente.client.connect((s.onion.as_str(), VIRTUAL_PORT))).await
                });
                let seg = antes.elapsed().as_secs_f64();
                let ok = matches!(&r, Ok(Ok(_)));
                let como = match &r {
                    Ok(Ok(_)) => "conecta".to_string(),
                    Ok(Err(e)) => format!("ERROR {e}"),
                    Err(_) => "sin acabar a los 240 s".to_string(),
                };
                eprintln!("  MEDIDA cliente {c} servicio {i}: {seg:.1} s  {}", &como[..como.len().min(100)]);
                medidas.push((c, i, seg, ok));
            }
            drop(cliente);
            let _ = std::fs::remove_dir_all(dir_c);
        }
        let mut buenas: Vec<f64> = medidas.iter().filter(|m| m.3).map(|m| m.2).collect();
        buenas.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f64| if buenas.is_empty() { f64::NAN } else { buenas[((buenas.len() as f64 * p) as usize).min(buenas.len() - 1)] };
        eprintln!("== RESUMEN ({modo}): {} clientes conectan de {cuantos}; desde que se crea el cliente hasta su primera conexion a un onion (s): {:?}", primeras_de_todas.len(), primeras_de_todas.iter().map(|a| a.round() as u64).collect::<Vec<_>>());
        eprintln!("  conexiones: {} de {} conectan; mediana {:.1} s, p90 {:.1} s, maxima {:.1} s", buenas.len(), medidas.len(), pct(0.5), pct(0.9), buenas.last().copied().unwrap_or(f64::NAN));
        eprintln!("  pasan de 20 s: {} · pasan de 45 s: {} · pasan de 60 s: {}", buenas.iter().filter(|s| **s > 20.0).count(), buenas.iter().filter(|s| **s > 45.0).count(), buenas.iter().filter(|s| **s > 60.0).count());
        let primeras: Vec<String> = medidas.iter().filter(|m| m.1 == 0).map(|m| format!("{:.1}{}", m.2, if m.3 { "" } else { "!" })).collect();
        eprintln!("  la primera medida de cada cliente (s): {}", primeras.join(" "));
        eprintln!("  todas, ordenadas (s): {}", buenas.iter().map(|s| format!("{s:.1}")).collect::<Vec<_>>().join(" "));
        drop(servicios);
        drop(calentamiento);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
    }

    // ---------------- Bloque 4 (29-11-2026): O286, O249 y el circuito a peticion ----------------

    #[test]
    fn un_destino_que_acaba_de_contestar_iba_bien_y_los_demas_no() {
        let r = Recientes::nuevo();
        assert!(!r.iba_bien("a.onion"), "de un destino del que no se sabe nada no se adelanta ningun intento");
        r.contesto("a.onion");
        assert!(r.iba_bien("a.onion"));
        assert!(!r.iba_bien("b.onion"));
    }

    #[test]
    fn el_circuito_a_peticion_gasta_del_mismo_tope_de_fichas_por_hora() {
        let s = Soltados::nuevo();
        for n in 0..MAX_FICHAS_POR_HORA {
            assert!(s.ficha_nueva("a.onion").is_some(), "ficha {n}");
        }
        assert!(s.ficha_nueva("a.onion").is_none(), "pasado el tope no hay mas, se pida como se pida");
        assert!(s.ficha_candidata("a.onion").is_none());
        assert!(s.ficha_nueva("b.onion").is_some(), "otro destino lleva su cuenta");
    }

    /// El primer sondeo, hasta que el servicio de prueba conteste (el
    /// descriptor tarda en estar). Sin la carrera de O224, como en `ronda_o233`.
    fn primer_sondeo(cliente: &Node, s: &Servicio) {
        SIN_O224.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        loop {
            match channel_fetch(cliente, &s.onion, b"uno") {
                Ok(c) => {
                    assert_eq!(b"uno".to_vec(), c);
                    eprintln!("  primer sondeo: contesta a los {} s; encuentros {}", t0.elapsed().as_secs(), s.encuentros.load(Ordering::SeqCst));
                    break;
                }
                Err(e) => {
                    assert!(t0.elapsed() < Duration::from_secs(300), "el servicio de prueba no llega a contestar: {e:#}");
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
        }
        SIN_O224.store(false, Ordering::SeqCst);
    }

    /// Sondeos por un circuito que acaba de funcionar y ya no contesta: (milisegundos, contesto) de cada uno.
    fn ronda_o286(sin_arreglo: bool, cuantos: usize) -> Vec<(u128, bool)> {
        SIN_O286.store(sin_arreglo, Ordering::SeqCst);
        eprintln!("== O286, {}", if sin_arreglo { "CONTROL: esperando los 10 s de arti" } else { "con el intento a los 5 s" });
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, Averia::UnFlujoPorCircuito);
        primer_sondeo(&cliente, &s);
        let mut siguientes = Vec::new();
        for n in 0..cuantos {
            std::thread::sleep(Duration::from_secs(2));
            let antes = Instant::now();
            let r = channel_fetch(&cliente, &s.onion, b"dos");
            let ok = matches!(&r, Ok(c) if c == b"dos");
            eprintln!(
                "  sondeo {} por el circuito que ya no contesta: {} a los {} ms; encuentros {}",
                n + 2,
                if ok { "CONTESTA" } else { "falla" },
                antes.elapsed().as_millis(),
                s.encuentros.load(Ordering::SeqCst)
            );
            siguientes.push((antes.elapsed().as_millis(), ok));
        }
        SIN_O286.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        siguientes
    }

    /// **O286, con el arreglo**: por un circuito que acaba de funcionar, el
    /// intento de al lado sale a los 5 s y no a los 10 de arti.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o286_con_un_circuito_que_iba_bien_no_se_esperan_los_diez_segundos_de_arti() {
        let r = ronda_o286(false, 4);
        assert!(r.iter().all(|(_, ok)| *ok), "los cuatro contestan: {r:?}");
        let antes_de_diez = r.iter().filter(|(ms, _)| *ms < 10_000).count();
        assert!(antes_de_diez >= 2, "al menos dos contestan antes de lo que arti tarda en notar el circuito mudo: {r:?}");
    }

    /// **O286, el control**: sin el, cada sondeo espera los 10 s de arti y
    /// despues hace su encuentro (O233 sigue ahi): ninguno baja de 10 s.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o286_control_sin_el_arreglo_cada_sondeo_espera_los_diez_segundos() {
        let r = ronda_o286(true, 4);
        assert!(r.iter().all(|(_, ok)| *ok), "contestan (por O233): {r:?}");
        assert!(r.iter().all(|(ms, _)| *ms >= 10_000), "y ninguno antes de los 10 s: {r:?}");
    }

    /// **El circuito a peticion**: se abre al lado, sin dejar de usar el que
    /// hay, y los sondeos siguientes van por el.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn el_circuito_a_peticion_se_abre_al_lado_y_los_sondeos_siguientes_van_por_el() {
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        // Un servicio sano: cada encuentro se acepta en el acto.
        let s = servicio(&servidor, Averia::EncuentroLento(0));
        primer_sondeo(&cliente, &s);
        let e1 = s.encuentros.load(Ordering::SeqCst);
        assert_eq!((None, false), cliente.soltados.al_empezar(&s.onion), "antes de pedirlo, el destino va con la ficha de siempre");
        // Un encuentro nuevo puede no completarse (por Tor, uno de cada seis en estas pruebas). Si el circuito no
        // entra no pasa nada: el destino sigue con el que tenia y los sondeos siguen contestando. Hasta tres veces.
        let mut entro = false;
        for vez in 1..=3 {
            let t = Instant::now();
            entro = channel_renew(&cliente, &s.onion);
            eprintln!(
                "  otro circuito, peticion {vez}: {} a los {} ms; encuentros {} -> {}",
                if entro { "LISTO" } else { "no entro" },
                t.elapsed().as_millis(),
                e1,
                s.encuentros.load(Ordering::SeqCst)
            );
            if entro {
                break;
            }
            assert_eq!((None, false), cliente.soltados.al_empezar(&s.onion), "sin circuito nuevo, el destino sigue con el de antes");
            assert_eq!(b"dos".to_vec(), channel_fetch(&cliente, &s.onion, b"dos").expect("y por el de antes sigue contestando"));
        }
        assert!(entro, "en tres peticiones, algun circuito nuevo entra");
        let e2 = s.encuentros.load(Ordering::SeqCst);
        assert!(e2 > e1, "fue un encuentro nuevo: {e1} -> {e2}");
        assert!(cliente.soltados.al_empezar(&s.onion).0.is_some(), "y su ficha es ahora la del destino");
        for _ in 0..3 {
            let antes = Instant::now();
            assert_eq!(b"tres".to_vec(), channel_fetch(&cliente, &s.onion, b"tres").expect("contesta"));
            eprintln!("  sondeo por el circuito nuevo: {} ms", antes.elapsed().as_millis());
        }
        // (Un segundo intento que entrara tarde puede sumar un encuentro; lo que no hay es uno por sondeo.)
        assert!(s.encuentros.load(Ordering::SeqCst) <= e2 + 1, "los sondeos siguientes no han pedido encuentros: van por el circuito nuevo");
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
    }

    /// Envios por un circuito que ya no contesta: (segundos, entro) de cada uno, y los encuentros antes y despues.
    fn ronda_o249(sin_arreglo: bool, cuantos: usize) -> (Vec<(u64, bool)>, usize, usize) {
        SIN_O249.store(sin_arreglo, Ordering::SeqCst);
        eprintln!("== O249, {}", if sin_arreglo { "CONTROL: con el codigo de antes" } else { "con el arreglo" });
        let (servidor, dir_s) = nodo("servidor");
        let (cliente, dir_c) = nodo("cliente");
        let s = servicio(&servidor, Averia::UnFlujoPorCircuito);
        // El primero, hasta que entre (sin la carrera de O224, como en los sondeos).
        SIN_O224.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        loop {
            match send(&cliente, s.onion.clone(), b"uno".to_vec()) {
                Ok(()) => break,
                Err(e) => {
                    assert!(t0.elapsed() < Duration::from_secs(300), "el servicio de prueba no llega a aceptar un envio: {e:#}");
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
        }
        SIN_O224.store(false, Ordering::SeqCst);
        let al_entrar = s.encuentros.load(Ordering::SeqCst);
        eprintln!("  primer envio: entra a los {} s; encuentros {al_entrar}", t0.elapsed().as_secs());
        let mut siguientes = Vec::new();
        for n in 0..cuantos {
            // El flujo abierto con el peer se suelta (como hace el segador a los dos minutos de silencio): el envio
            // siguiente abre otro flujo por el mismo circuito, que el servicio de prueba ya no atiende.
            sin_envenenar(&cliente.peers).clear();
            std::thread::sleep(Duration::from_secs(2));
            let antes = Instant::now();
            let r = send(&cliente, s.onion.clone(), b"dos".to_vec());
            let ok = r.is_ok();
            let detalle = r.err().map(|e| format!("{e:#}")).unwrap_or_default();
            eprintln!(
                "  envio {} por el circuito que ya no contesta: {} a los {} s; encuentros {} {}",
                n + 2,
                if ok { "ENTRA" } else { "falla" },
                antes.elapsed().as_secs(),
                s.encuentros.load(Ordering::SeqCst),
                &detalle[..detalle.len().min(120)]
            );
            siguientes.push((antes.elapsed().as_secs(), ok));
        }
        let al_final = s.encuentros.load(Ordering::SeqCst);
        SIN_O249.store(false, Ordering::SeqCst);
        drop(s);
        drop(cliente);
        drop(servidor);
        let _ = std::fs::remove_dir_all(dir_s);
        let _ = std::fs::remove_dir_all(dir_c);
        (siguientes, al_entrar, al_final)
    }

    /// **O249, con el arreglo**: el envio que encuentra el circuito mudo pide
    /// otro dentro del mismo envio y entra.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o249_el_envio_pide_otro_circuito_cuando_el_que_hay_no_contesta() {
        let (r, al_entrar, al_final) = ronda_o249(false, 3);
        // Un encuentro nuevo puede no completarse (por Tor; el plazo del envio lo corta a los 45 s y el siguiente sale
        // con dos intentos, O256). Lo que el control no hace nunca: que alguno entre, y que haya encuentros nuevos.
        assert!(r.iter().any(|(_, ok)| *ok), "alguno entra por un encuentro nuevo: {r:?}");
        assert!(al_final >= al_entrar + 3, "cada envio pidio su encuentro nuevo: {al_entrar} -> {al_final}");
    }

    /// **O249, el control**: con el codigo de antes, los envios caducan uno
    /// tras otro por el mismo circuito y arti no pide otro.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o249_control_con_el_codigo_de_antes_los_envios_caducan_por_el_mismo_circuito() {
        let (r, al_entrar, al_final) = ronda_o249(true, 3);
        assert!(r.iter().all(|(_, ok)| !*ok), "ninguno entra: {r:?}");
        assert_eq!(al_entrar, al_final, "y arti no ha pedido ningun encuentro nuevo");
    }

    /// **O224, con el arreglo**: el sondeo siguiente al que agoto su plazo no
    /// espera al encuentro retenido; abre otro y tiene respuesta.
    #[test]
    #[ignore = "por Tor de verdad: unos tres minutos"]
    fn o224_el_reintento_no_se_cuelga_del_encuentro_que_no_llega() {
        let r = ronda_o224(false, Duration::from_secs(300));
        let d = r.contesta.expect("con el arreglo el servicio contesta");
        assert!(d < Duration::from_secs(150), "contesto a los {} s de retenerse el primer encuentro", d.as_secs());
        assert!(r.encuentros >= 2, "el reintento abrio su propio encuentro");
    }

    /// **O224, el control**: lo mismo con el codigo de antes. El reintento se
    /// suma al intento que arti sigue esperando y no hay respuesta hasta que
    /// arti se rinde con el.
    #[test]
    #[ignore = "por Tor de verdad: unos diez minutos"]
    fn o224_control_con_el_codigo_de_antes_el_reintento_espera_al_intento_colgado() {
        let r = ronda_o224(true, Duration::from_secs(780));
        match r.contesta {
            Some(d) => assert!(d > Duration::from_secs(150), "con el codigo de antes contesto a los {} s: no reproduce", d.as_secs()),
            None => eprintln!("  (no contesto en todo el tope)"),
        }
    }
}
