//! El transporte de una llamada (docs/diseno-videollamadas.md §15.4).
//!
//! Una llamada **no** usa el onion de la identidad ni los flujos de los
//! sobres. Quien llama publica un servicio onion **nuevo**, con una semilla al
//! azar que pone Kotlin y que se borra en cuanto hay par de claves, en el
//! almacén efímero de arti (nunca en disco); quien contesta abre uno o varios
//! flujos a ese onion, **cada uno en su propio grupo de aislamiento** (un
//! circuito de rendezvous distinto: el doble camino de §15.4). Por cada
//! camino van mensajes con el mismo prefijo de longitud de 4 bytes que los
//! sobres.
//!
//! Aquí no se descifra nada: los mensajes ya vienen cifrados por Kotlin
//! (`CifradoLlamada`, §15.3) y se entregan tal cual, **con el número de
//! camino**, a una cola que Kotlin vacía con [Llamada::recibir]. Lo que sí se
//! decide aquí es por dónde sale cada mensaje:
//!
//! - un camino **sin confirmar** solo recibe lo que se le mande a él
//!   expresamente (el `HOLA` cifrado de Kotlin);
//! - Kotlin confirma un camino cuando de él llega algo que autentica con la
//!   clave de la llamada ([Llamada::confirmar]); desde entonces le llega todo
//!   lo que se difunde. Así un tercero que diera con la dirección (no puede:
//!   solo viaja dentro del ratchet) no recibiría ni el cifrado.
//!
//! Cada camino tiene una cola de salida corta: un circuito atascado no
//! acumula voz vieja, la pierde (en una llamada, la voz de hace diez segundos
//! ya no sirve) y el otro camino sigue llevando la de ahora.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use arti_client::{DataStream, StreamPrefs, TorClient};
use futures::stream::StreamExt;
use futures::{AsyncReadExt, AsyncWriteExt};
use safelog::DisplayRedacted;
use tokio::sync::mpsc;
use tor_cell::relaycell::msg::Connected;
use tor_hscrypto::pk::HsIdKeypair;
use tor_hsservice::config::OnionServiceConfigBuilder;
use tor_hsservice::{handle_rend_requests, RunningOnionService};
use tor_llcrypto::pk::ed25519::{ExpandedKeypair, Keypair};
use tor_rtcompat::PreferredRuntime;
use zeroize::Zeroizing;

use super::{jlong, sin_envenenar, Node, Registro, VIRTUAL_PORT};

/// Un mensaje de llamada: la voz son 430 B (12 tramas de Opus por mensaje,
/// cada 240 ms); un fotograma de vídeo con su relleno, unos KB. Más que esto
/// es basura o un ataque.
const MAX_MENSAJE_LLAMADA: u32 = 64 * 1024;

/// Caminos vivos a la vez por llamada (dos, más margen para las reconexiones
/// que se solapan con el camino que muere).
const MAX_CAMINOS: usize = 4;

/// Lo más que atiende a la vez un onion **de sala**
/// (docs/diseno-llamadas-grupo-y-directos.md §5.4): 31 pares con dos caminos
/// cada uno y margen para las reconexiones. Kotlin pide lo que necesita su
/// sala y aquí se acota: quien diera con la dirección no puede abrir más.
const MAX_CAMINOS_SALA: usize = 80;

/// Mensajes en la cola de salida de un camino: ~4 s de voz. Si se llena, el
/// camino está atascado y lo nuevo se tira (§15.4).
const COLA_CAMINO: usize = 16;

/// La cola del vídeo, aparte y más corta (~0,8 s): el vídeo nunca puede dejar
/// la voz esperando detrás (visto en el emulador el 08-11: con una sola cola,
/// el 40-60 % de la voz llegaba tarde), y un fotograma viejo no sirve.
const COLA_VIDEO: usize = 8;

/// `enviar(VIDEO_POR_CAMINO - c, …)`: por la cola de vídeo del camino `c`.
/// Lo mismo que `TransporteLlamadas.videoPor(c)` en Kotlin.
const VIDEO_POR_CAMINO: i32 = -100;

/// Eventos sin recoger por Kotlin antes de empezar a tirar.
const COLA_EVENTOS: usize = 4096;

/// Lo que tarda como mucho en abrirse un camino.
const PLAZO_CONEXION_LLAMADA: Duration = Duration::from_secs(45);

/// Un mensaje que no termina de escribirse en este tiempo mata el camino.
const PLAZO_ESCRITURA_LLAMADA: Duration = Duration::from_secs(10);

/// Lo que se le entrega a Kotlin, codificado como `tipo(1) | camino(1) | datos`.
pub(crate) enum Evento {
    Mensaje(u8, Vec<u8>),
    CaminoNuevo(u8),
    CaminoCaido(u8),
}

impl Evento {
    pub(crate) fn codificar(self) -> Vec<u8> {
        match self {
            Evento::Mensaje(c, mut d) => {
                let mut v = Vec::with_capacity(2 + d.len());
                v.push(0);
                v.push(c);
                v.append(&mut d);
                v
            }
            Evento::CaminoNuevo(c) => vec![1, c],
            Evento::CaminoCaido(c) => vec![2, c],
        }
    }
}

struct Camino {
    /** Voz y control: sale siempre antes que el vídeo. */
    salida: mpsc::Sender<Vec<u8>>,
    /** Vídeo: solo cuando no hay voz esperando. */
    video: mpsc::Sender<Vec<u8>>,
    confirmado: AtomicBool,
}

pub(crate) struct Llamada {
    eventos_tx: mpsc::Sender<Evento>,
    eventos_rx: Mutex<mpsc::Receiver<Evento>>,
    caminos: Mutex<HashMap<u8, Arc<Camino>>>,
    siguiente_camino: AtomicU8,
    servicio: Mutex<Option<Arc<RunningOnionService>>>,
    onion: Option<String>,
    /// Caminos vivos que admite: [MAX_CAMINOS] en una llamada; en un onion de
    /// sala, lo que pidió Kotlin (varios pares en el mismo onion).
    max_caminos: usize,
    cerrada: AtomicBool,
    tareas: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

static LLAMADAS: OnceLock<Registro<Llamada>> = OnceLock::new();

fn llamadas() -> &'static Registro<Llamada> {
    LLAMADAS.get_or_init(Registro::nuevo)
}

pub(crate) fn llamada_ref(id: jlong) -> Option<Arc<Llamada>> {
    llamadas().obtener(id)
}

impl Llamada {
    fn nueva(onion: Option<String>, max_caminos: usize) -> Llamada {
        let (tx, rx) = mpsc::channel(COLA_EVENTOS);
        Llamada {
            eventos_tx: tx,
            eventos_rx: Mutex::new(rx),
            caminos: Mutex::new(HashMap::new()),
            siguiente_camino: AtomicU8::new(0),
            servicio: Mutex::new(None),
            onion,
            max_caminos,
            cerrada: AtomicBool::new(false),
            tareas: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn onion(&self) -> Option<&str> {
        self.onion.as_deref()
    }

    /// Manda [datos] por el camino [camino]; con -1, por **todos los
    /// confirmados** (voz y control, por la cola con prioridad); con -2, por
    /// **un solo** camino confirmado, el que tenga más sitio en su cola de
    /// vídeo (el vídeo no se duplica: cuesta cinco veces la voz). Con
    /// [VIDEO_POR_CAMINO] − c (−100, −101, …), por la cola de vídeo **del
    /// camino c**: es lo que usa una sala, donde un mismo onion atiende a
    /// varios pares y «el menos atascado de todos» podría ser el de otra
    /// persona (docs/diseno-llamadas-grupo-y-directos.md §7; las llamadas
    /// 1:1 no lo usan). Nunca bloquea: un camino con la cola llena pierde
    /// este mensaje. Devuelve si salió por alguno.
    pub(crate) fn enviar(&self, camino: i32, datos: &[u8]) -> bool {
        if self.cerrada.load(Ordering::SeqCst) || datos.is_empty() || datos.len() > MAX_MENSAJE_LLAMADA as usize {
            return false;
        }
        let caminos = sin_envenenar(&self.caminos);
        let mut alguno = false;
        if camino == -2 {
            let mejor = caminos
                .values()
                .filter(|c| c.confirmado.load(Ordering::SeqCst))
                .max_by_key(|c| c.video.capacity());
            if let Some(c) = mejor {
                alguno = c.video.try_send(datos.to_vec()).is_ok();
            }
        } else if camino <= VIDEO_POR_CAMINO {
            // El vídeo de una sala: a ese camino y solo por su cola de vídeo.
            let c = (VIDEO_POR_CAMINO as i64) - (camino as i64);
            if c <= u8::MAX as i64 {
                if let Some(c) = caminos.get(&(c as u8)) {
                    alguno = c.video.try_send(datos.to_vec()).is_ok();
                }
            }
        } else if camino < 0 {
            for c in caminos.values() {
                if c.confirmado.load(Ordering::SeqCst) && c.salida.try_send(datos.to_vec()).is_ok() {
                    alguno = true;
                }
            }
        } else if let Some(c) = caminos.get(&(camino as u8)) {
            alguno = c.salida.try_send(datos.to_vec()).is_ok();
        }
        alguno
    }

    /// Desde ahora [camino] recibe todo lo que se difunde.
    pub(crate) fn confirmar(&self, camino: i32) {
        if let Some(c) = sin_envenenar(&self.caminos).get(&(camino as u8)) {
            c.confirmado.store(true, Ordering::SeqCst);
        }
    }

    /// El siguiente evento, esperando como mucho [plazo]. Se llama desde un
    /// hilo de Kotlin, nunca desde el runtime.
    pub(crate) fn recibir(&self, node: &Node, plazo: Duration) -> Option<Vec<u8>> {
        let mut rx = sin_envenenar(&self.eventos_rx);
        node.runtime
            .block_on(async { tokio::time::timeout(plazo, rx.recv()).await.ok().flatten() })
            .map(Evento::codificar)
    }

    /// Cuelga: retira el onion (si lo había), corta los caminos y para las
    /// tareas. Lo que quede en las colas se pierde.
    pub(crate) fn cerrar(&self) {
        self.cerrada.store(true, Ordering::SeqCst);
        sin_envenenar(&self.servicio).take();
        sin_envenenar(&self.caminos).clear();
        for t in sin_envenenar(&self.tareas).drain(..) {
            t.abort();
        }
    }

    fn apuntar_tarea(&self, t: tokio::task::JoinHandle<()>) {
        let mut v = sin_envenenar(&self.tareas);
        v.retain(|t| !t.is_finished());
        v.push(t);
    }
}

/// Lleva un camino ya abierto hasta que muera: lo que llega va a la cola de
/// eventos con su número; lo que se le encola, sale.
async fn correr_camino(llamada: Arc<Llamada>, stream: DataStream) {
    let id = {
        let mut caminos = sin_envenenar(&llamada.caminos);
        if caminos.len() >= llamada.max_caminos || llamada.cerrada.load(Ordering::SeqCst) {
            return;
        }
        // Números de 0 a 255 que no se reutilizan mientras el camino vive.
        let mut id = llamada.siguiente_camino.fetch_add(1, Ordering::SeqCst);
        while caminos.contains_key(&id) {
            id = llamada.siguiente_camino.fetch_add(1, Ordering::SeqCst);
        }
        let (tx, rx) = mpsc::channel(COLA_CAMINO);
        let (vtx, vrx) = mpsc::channel(COLA_VIDEO);
        caminos.insert(id, Arc::new(Camino { salida: tx, video: vtx, confirmado: AtomicBool::new(false) }));
        drop(caminos);
        let _ = llamada.eventos_tx.try_send(Evento::CaminoNuevo(id));
        (id, rx, vrx)
    };
    let (id, mut rx, mut vrx) = id;
    let (mut lector, mut escritor) = stream.split();

    let escribir = async {
        loop {
            // La voz primero: el vídeo solo sale si no hay voz esperando.
            let m = tokio::select! {
                biased;
                m = rx.recv() => match m { Some(m) => m, None => return },
                m = vrx.recv() => match m { Some(m) => m, None => return },
            };
            let r = tokio::time::timeout(PLAZO_ESCRITURA_LLAMADA, async {
                escritor.write_all(&(m.len() as u32).to_be_bytes()).await?;
                escritor.write_all(&m).await?;
                escritor.flush().await
            })
            .await;
            match r {
                Ok(Ok(())) => {}
                _ => return,
            }
        }
    };
    let leer = async {
        loop {
            let mut cab = [0u8; 4];
            if lector.read_exact(&mut cab).await.is_err() {
                return;
            }
            let n = u32::from_be_bytes(cab);
            if n == 0 || n > MAX_MENSAJE_LLAMADA {
                return;
            }
            let mut cuerpo = vec![0u8; n as usize];
            if lector.read_exact(&mut cuerpo).await.is_err() {
                return;
            }
            // Si Kotlin no da abasto, se tira: mejor que crecer sin tope.
            let _ = llamada.eventos_tx.try_send(Evento::Mensaje(id, cuerpo));
        }
    };
    tokio::select! {
        _ = escribir => {}
        _ = leer => {}
    }
    sin_envenenar(&llamada.caminos).remove(&id);
    if !llamada.cerrada.load(Ordering::SeqCst) {
        let _ = llamada.eventos_tx.try_send(Evento::CaminoCaido(id));
    }
}

/// Quien llama: publica el onion de esta llamada con [semilla] (32 bytes al
/// azar puestos por Kotlin) y acepta los caminos que abra quien contesta.
/// Devuelve el identificador de la llamada; la dirección, con [Llamada::onion].
pub(crate) fn publicar(node: &Node, semilla: &[u8]) -> Result<jlong> {
    publicar_con_tope(node, semilla, MAX_CAMINOS)
}

/// El onion **de sala** de un participante: lo mismo que [publicar], pero
/// atiende a varios pares, hasta [max_caminos] caminos vivos (acotado a
/// [MAX_CAMINOS_SALA]). A qué par pertenece cada camino lo decide Kotlin con
/// la etiqueta del enlace, que va delante del primer mensaje; aquí cada
/// camino sigue siendo un número, y se le manda expresamente a él.
pub(crate) fn publicar_sala(node: &Node, semilla: &[u8], max_caminos: usize) -> Result<jlong> {
    publicar_con_tope(node, semilla, max_caminos.clamp(MAX_CAMINOS, MAX_CAMINOS_SALA))
}

fn publicar_con_tope(node: &Node, semilla: &[u8], max_caminos: usize) -> Result<jlong> {
    let semilla: Zeroizing<[u8; 32]> =
        Zeroizing::new(semilla.try_into().map_err(|_| anyhow!("la semilla de la llamada debe ser de 32 bytes"))?);
    let keypair = HsIdKeypair::from(ExpandedKeypair::from(&Keypair::from_bytes(&semilla)));
    let hex: String = semilla[..8].iter().map(|b| format!("{b:02x}")).collect();
    drop(semilla);
    let svc_config = OnionServiceConfigBuilder::default()
        .nickname(format!("llamada{hex}").parse()?)
        .build()
        .context("configuración del servicio de llamada")?;

    node.runtime.block_on(async {
        let Some((service, rend_requests)) = node
            .client
            .launch_onion_service_with_hsid(svc_config, keypair)
            .context("publicando el servicio de llamada")?
        else {
            return Err(anyhow!("ya hay un servicio de llamada con ese apodo"));
        };
        let onion = service
            .onion_address()
            .ok_or_else(|| anyhow!("el servicio de llamada no tiene dirección"))?
            .display_unredacted()
            .to_string();
        let llamada = Llamada::nueva(Some(onion), max_caminos);
        *sin_envenenar(&llamada.servicio) = Some(service);
        let id = llamadas().registrar(llamada);
        let llamada = llamadas().obtener(id).ok_or_else(|| anyhow!("llamada perdida"))?;
        let ll = Arc::clone(&llamada);
        let t = tokio::spawn(async move {
            let mut flujos = Box::pin(handle_rend_requests(rend_requests));
            while let Some(peticion) = flujos.next().await {
                if ll.cerrada.load(Ordering::SeqCst) {
                    break;
                }
                if sin_envenenar(&ll.caminos).len() >= ll.max_caminos {
                    log::warn!("Camino de llamada rechazado: ya hay {}", ll.max_caminos);
                    continue;
                }
                match peticion.accept(Connected::new_empty()).await {
                    Ok(stream) => {
                        let ll2 = Arc::clone(&ll);
                        let t = tokio::spawn(correr_camino(ll2, stream));
                        ll.apuntar_tarea(t);
                    }
                    Err(e) => log::warn!("Camino de llamada no aceptado: {e:#}"),
                }
            }
        });
        llamada.apuntar_tarea(t);
        Ok(id)
    })
}

/// Quien contesta: abre [caminos] flujos al onion de la llamada, cada uno con
/// su propio aislamiento, y los rehace (con otro circuito) cuando mueren,
/// hasta que se cuelgue.
pub(crate) fn conectar(node: &Node, onion: &str, caminos: u8) -> Result<jlong> {
    let onion = onion.trim().trim_end_matches(".onion").to_string();
    if onion.len() != 56 || !onion.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)) {
        return Err(anyhow!("dirección de llamada inválida"));
    }
    let destino = format!("{onion}.onion");
    let id = llamadas().registrar(Llamada::nueva(None, MAX_CAMINOS));
    let llamada = llamadas().obtener(id).ok_or_else(|| anyhow!("llamada perdida"))?;
    let client: Arc<TorClient<PreferredRuntime>> = Arc::clone(&node.client);
    let _guard = node.runtime.enter();
    for _ in 0..caminos.clamp(1, 2) {
        let (ll, client, destino) = (Arc::clone(&llamada), Arc::clone(&client), destino.clone());
        let t = tokio::spawn(async move {
            while !ll.cerrada.load(Ordering::SeqCst) {
                let mut prefs = StreamPrefs::new();
                prefs.new_isolation_group();
                match tokio::time::timeout(
                    PLAZO_CONEXION_LLAMADA,
                    client.connect_with_prefs((destino.as_str(), VIRTUAL_PORT), &prefs),
                )
                .await
                {
                    Ok(Ok(stream)) => correr_camino(Arc::clone(&ll), stream).await,
                    Ok(Err(e)) => {
                        log::warn!("Camino de llamada fallido: {e:#}");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    Err(_) => log::warn!("Camino de llamada: plazo vencido"),
                }
                if !ll.cerrada.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        });
        llamada.apuntar_tarea(t);
    }
    Ok(id)
}

/// Cuelga y la olvida. El `Arc` se suelta fuera del cerrojo del registro.
pub(crate) fn cerrar(id: jlong) {
    if let Some(ll) = llamadas().olvidar(id) {
        ll.cerrar();
    }
}

/// Lo mismo para todas: al parar Tor no puede quedar ninguna colgada.
#[allow(dead_code)]
pub(crate) fn cerrar_todas() {
    let ids: Vec<u64> = sin_envenenar(&llamadas().mapa).keys().copied().collect();
    for id in ids {
        cerrar(id as jlong);
    }
}
