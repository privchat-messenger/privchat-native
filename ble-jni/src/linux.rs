//! Bluetooth LE en Linux, sobre BlueZ: el Buzón del bot (docs/diseno-buzon.md
//! §8, fase 3c) y «En persona» del escritorio (docs/diseno-bluetooth-pc.md,
//! opción A). Los dos usan la misma frontera, `BleNative` y `MedioBleLinux`
//! en `nucleo/src/jvmMain/.../transport/`.
//!
//! Lo mismo que hace `app/.../cerca/MedioBle.kt` en Android, sobre BlueZ:
//!
//! - **Anuncio** conectable con datos de fabricante 0xFFFF = `psm(2) ‖
//!   sello(16)`, sin nombre. Kotlin decide qué sello va en cada momento y lo
//!   cambia con [nativeAnunciar]; aquí se sustituye el anuncio entero.
//! - **Escaneo** LE con datos duplicados (el sello de un Android rota cada
//!   medio segundo): cada aparato visto sube a Kotlin con su dirección, si es
//!   aleatoria, sus datos 0xFFFF y sus UUID de servicio (los iPhone).
//! - **Canal** L2CAP orientado a conexión, sin cifrado de enlace, como el
//!   `listenUsingInsecureL2capChannel` de Android: el apretón de `EnlaceCerca`
//!   es el que autentica y cifra.
//!
//! **Elegir el adaptador** (decisión del usuario del 13-11-2026: «puede que
//! tengamos un Bluetooth en el PC y conectemos otro por USB que queramos
//! usar»): [nativeAdaptadores] enseña los que ve BlueZ y [nativeAbrir] arranca
//! con el pedido, por nombre (`hci1`) o por dirección. Con más de uno, los
//! canales L2CAP se atan a la dirección del elegido; con uno solo se sigue
//! atando a «cualquiera», exactamente como antes.
//!
//! Los manejadores que ve Kotlin son **identificadores**, no punteros (la
//! misma regla que `arti-jni` desde la 2.5.0): un identificador viejo o
//! inventado no encuentra nada y no puede leer memoria liberada.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bluer::adv::{Advertisement, AdvertisementHandle, Type as TipoAnuncio};
use bluer::l2cap::{Security, SecurityLevel, Socket, SocketAddr, Stream, StreamListener};
use bluer::{Adapter, AdapterEvent, Address, AddressType, DiscoveryFilter, DiscoveryTransport, Session};
use futures::StreamExt;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jobjectArray, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Runtime;
use tokio::sync::Mutex as AsyncMutex;

/// La empresa de los datos de fabricante (la que el SIG deja para pruebas).
const EMPRESA: u16 = 0xFFFF;
/// Lo que se espera a un `connect` L2CAP: un aparato que se fue no contesta nunca.
const PLAZO_CONEXION: Duration = Duration::from_secs(10);
/// Lo que se espera a BlueZ para listar los adaptadores: sin `bluetoothd`, la
/// pregunta por D-Bus puede quedarse colgada y quien la hace es la interfaz.
const PLAZO_LISTA: Duration = Duration::from_secs(3);
/// Tope de una lectura: las tramas del enlace son de hasta 2 MB, pero se leen por trozos.
const MAX_LECTURA: usize = 64 * 1024;
/// El adaptador que BlueZ toma por defecto si existe (`bluer::Session::default_adapter`).
const POR_DEFECTO: &str = "hci0";

struct Nodo {
    runtime: Runtime,
    adaptador: Adapter,
    /// La dirección local a la que se atan los canales L2CAP (ver [origen_l2cap]).
    origen: (Address, AddressType),
    escucha: AsyncMutex<Option<StreamListener>>,
    anuncio: Mutex<Option<AdvertisementHandle>>,
    escaneo: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct Flujo {
    runtime: tokio::runtime::Handle,
    lectura: AsyncMutex<bluer::l2cap::stream::OwnedReadHalf>,
    escritura: AsyncMutex<bluer::l2cap::stream::OwnedWriteHalf>,
    /// Cerrar no puede esperar a una lectura bloqueada: la lectura mira esto cada segundo.
    cerrado: std::sync::atomic::AtomicBool,
}

/// Un adaptador tal como lo enseña BlueZ.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InfoAdaptador {
    /// `hci0`, `hci1`…: cambia al enchufar y desenchufar.
    nombre: String,
    /// La dirección (`AA:BB:CC:DD:EE:FF`): la que no cambia.
    direccion: String,
    /// El nombre que le ha puesto el sistema o el usuario.
    alias: String,
    encendido: bool,
}

static SIGUIENTE: AtomicI64 = AtomicI64::new(1);
static NODOS: OnceLock<Mutex<HashMap<i64, Arc<Nodo>>>> = OnceLock::new();
static FLUJOS: OnceLock<Mutex<HashMap<i64, Arc<Flujo>>>> = OnceLock::new();
static ULTIMO_ERROR: OnceLock<Mutex<String>> = OnceLock::new();

fn nodos() -> &'static Mutex<HashMap<i64, Arc<Nodo>>> {
    NODOS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn flujos() -> &'static Mutex<HashMap<i64, Arc<Flujo>>> {
    FLUJOS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn nodo(h: jlong) -> Option<Arc<Nodo>> {
    nodos().lock().ok()?.get(&h).cloned()
}
fn flujo(h: jlong) -> Option<Arc<Flujo>> {
    flujos().lock().ok()?.get(&h).cloned()
}
fn apuntar_error(e: impl std::fmt::Display) {
    let texto = e.to_string();
    if let Ok(mut u) = ULTIMO_ERROR.get_or_init(|| Mutex::new(String::new())).lock() {
        *u = texto;
    }
}
fn registrar_flujo(s: Stream, runtime: tokio::runtime::Handle) -> jlong {
    let (r, w) = s.into_split();
    let id = SIGUIENTE.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut m) = flujos().lock() {
        m.insert(
            id,
            Arc::new(Flujo {
                runtime,
                lectura: AsyncMutex::new(r),
                escritura: AsyncMutex::new(w),
                cerrado: std::sync::atomic::AtomicBool::new(false),
            }),
        );
    }
    id
}

/// Un pánico no cruza nunca la frontera JNI: se convierte en el valor de fallo.
fn seguro<T>(fallo: T, cuerpo: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(cuerpo)) {
        Ok(v) => v,
        Err(_) => {
            apuntar_error("pánico en la parte nativa");
            fallo
        }
    }
}

fn socket_inseguro() -> std::io::Result<Socket<Stream>> {
    let s = Socket::<Stream>::new_stream()?;
    // Sin cifrado ni emparejamiento de Bluetooth, como el canal «inseguro» de Android.
    s.set_security(Security { level: SecurityLevel::Low, key_size: 0 })?;
    Ok(s)
}

// ------------------------------------------------------------------ piezas puras

/// El anuncio que sale al aire: conectable, sin nombre, no «descubrible» y con
/// [datos] (`psm ‖ sello`, ya armados por `AnuncioBle` en Kotlin) como datos de
/// fabricante 0xFFFF. Es lo que lee `MedioBle.kt` de Android; no se toca.
fn anuncio(datos: Vec<u8>) -> Advertisement {
    Advertisement {
        advertisement_type: TipoAnuncio::Peripheral,
        manufacturer_data: BTreeMap::from([(EMPRESA, datos)]),
        discoverable: Some(false),
        local_name: None,
        min_interval: Some(Duration::from_millis(100)),
        max_interval: Some(Duration::from_millis(150)),
        ..Default::default()
    }
}

/// Qué adaptador usar de [lista] (nombre, dirección): el [pedido] si está, por
/// su nombre o por su dirección (sin mirar mayúsculas); si no se pidió nada o
/// el pedido no está enchufado, el que BlueZ toma por defecto (`hci0` si
/// existe; si no, el primero por nombre). None si no hay ninguno.
fn elegir_adaptador(lista: &[(String, String)], pedido: &str) -> Option<String> {
    let pedido = pedido.trim();
    if !pedido.is_empty() {
        if let Some((n, _)) =
            lista.iter().find(|(n, d)| n.eq_ignore_ascii_case(pedido) || d.eq_ignore_ascii_case(pedido))
        {
            return Some(n.clone());
        }
    }
    if lista.iter().any(|(n, _)| n == POR_DEFECTO) {
        return Some(POR_DEFECTO.to_string());
    }
    lista.iter().map(|(n, _)| n.clone()).min()
}

/// Lo que cruza a Kotlin: cuatro textos por adaptador, en orden (nombre,
/// dirección, alias, «1» encendido / «0» apagado).
fn aplanar(lista: &[InfoAdaptador]) -> Vec<String> {
    lista
        .iter()
        .flat_map(|a| {
            [a.nombre.clone(), a.direccion.clone(), a.alias.clone(), if a.encendido { "1" } else { "0" }.to_string()]
        })
        .collect()
}

/// A qué dirección local se atan los canales L2CAP. Con un solo adaptador, a
/// «cualquiera» (lo de siempre: el núcleo elige el único que hay). Con varios,
/// a la del elegido, o el núcleo podría sacar el canal por otro.
fn origen_l2cap(total: usize, direccion: Address, tipo: AddressType) -> (Address, AddressType) {
    if total > 1 {
        (direccion, tipo)
    } else {
        (Address::any(), AddressType::LePublic)
    }
}

async fn listar(sesion: &Session) -> bluer::Result<Vec<InfoAdaptador>> {
    let mut nombres = sesion.adapter_names().await?;
    nombres.sort();
    let mut lista = Vec::with_capacity(nombres.len());
    for nombre in nombres {
        let a = sesion.adapter(&nombre)?;
        // Un adaptador que se desenchufa a mitad de la lista se salta, no tumba la lista.
        let Ok(direccion) = a.address().await else { continue };
        let alias = a.alias().await.unwrap_or_default();
        let encendido = a.is_powered().await.unwrap_or(false);
        lista.push(InfoAdaptador { nombre, direccion: direccion.to_string(), alias, encendido });
    }
    Ok(lista)
}

/// Los adaptadores de este equipo; vacía si no hay BlueZ, ni D-Bus, ni
/// adaptador, o si BlueZ no contesta en [PLAZO_LISTA]. Nunca se queda colgada.
fn adaptadores() -> Vec<InfoAdaptador> {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            apuntar_error(e);
            return Vec::new();
        }
    };
    let r = runtime.block_on(async {
        match tokio::time::timeout(PLAZO_LISTA, async {
            let sesion = Session::new().await?;
            listar(&sesion).await
        })
        .await
        {
            Ok(r) => r,
            Err(_) => Err(bluer::Error { kind: bluer::ErrorKind::Failed, message: "BlueZ no contesta".into() }),
        }
    });
    match r {
        Ok(l) => l,
        Err(e) => {
            apuntar_error(e);
            Vec::new()
        }
    }
}

// ------------------------------------------------------------------ vida

/// Los adaptadores que ve BlueZ, aplanados de cuatro en cuatro (ver [aplanar]).
/// Vacía si no hay Bluetooth; nunca null.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAdaptadores(
    mut env: JNIEnv,
    _c: JClass,
) -> jobjectArray {
    let textos = seguro(Vec::new(), || aplanar(&adaptadores()));
    let r = (|| -> jni::errors::Result<jobjectArray> {
        let lista = env.new_object_array(textos.len() as i32, "java/lang/String", JObject::null())?;
        for (i, t) in textos.iter().enumerate() {
            let s = env.new_string(t)?;
            env.set_object_array_element(&lista, i as i32, s)?;
        }
        Ok(lista.into_raw())
    })();
    match r {
        Ok(a) => a,
        Err(e) => {
            apuntar_error(e);
            let _ = env.exception_clear();
            std::ptr::null_mut()
        }
    }
}

/// Abre BlueZ con el adaptador [pedido] (nombre o dirección; vacío = el de por
/// defecto, y si el pedido no está, también), lo enciende y devuelve un
/// identificador (0 si no hay Bluetooth).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAbrir(
    mut env: JNIEnv,
    _c: JClass,
    pedido: JString,
) -> jlong {
    seguro(0, || {
        let pedido: String =
            if pedido.is_null() { String::new() } else { env.get_string(&pedido).map(String::from).unwrap_or_default() };
        let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
            Ok(r) => r,
            Err(e) => {
                apuntar_error(e);
                return 0;
            }
        };
        let abierto = runtime.block_on(async {
            let sesion = Session::new().await?;
            let mut pares = Vec::new();
            for n in sesion.adapter_names().await? {
                if let Ok(d) = sesion.adapter(&n)?.address().await {
                    pares.push((n, d.to_string()));
                }
            }
            let Some(nombre) = elegir_adaptador(&pares, &pedido) else {
                return Err(bluer::Error { kind: bluer::ErrorKind::NotFound, message: "ningún adaptador".into() });
            };
            // La sesión sigue viva mientras viva el adaptador (lleva su conexión).
            let a = sesion.adapter(&nombre)?;
            a.set_powered(true).await?;
            let origen = origen_l2cap(pares.len(), a.address().await?, a.address_type().await?);
            Ok::<_, bluer::Error>((a, origen))
        });
        match abierto {
            Ok((adaptador, origen)) => {
                let id = SIGUIENTE.fetch_add(1, Ordering::SeqCst);
                let n = Nodo {
                    runtime,
                    adaptador,
                    origen,
                    escucha: AsyncMutex::new(None),
                    anuncio: Mutex::new(None),
                    escaneo: Mutex::new(None),
                };
                if let Ok(mut m) = nodos().lock() {
                    m.insert(id, Arc::new(n));
                }
                id
            }
            Err(e) => {
                apuntar_error(e);
                0
            }
        }
    })
}

/// Lo último que falló, para el registro.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeUltimoError<'a>(
    env: JNIEnv<'a>,
    _c: JClass,
) -> JString<'a> {
    let texto = ULTIMO_ERROR.get_or_init(|| Mutex::new(String::new())).lock().map(|t| t.clone()).unwrap_or_default();
    env.new_string(texto).unwrap_or_default()
}

/// Suelta todo: anuncio, escaneo y escucha. Los flujos abiertos se cierran aparte.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeCerrar(_env: JNIEnv, _c: JClass, h: jlong) {
    seguro((), || {
        let Some(n) = nodos().lock().ok().and_then(|mut m| m.remove(&h)) else { return };
        if let Ok(mut a) = n.anuncio.lock() {
            a.take();
        }
        if let Ok(mut e) = n.escaneo.lock() {
            if let Some(t) = e.take() {
                t.abort();
            }
        }
        n.runtime.block_on(async {
            n.escucha.lock().await.take();
        });
    })
}

// ------------------------------------------------------------------ escucha

/// Abre la escucha L2CAP en un psm dinámico y lo devuelve (0 si falla).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEscuchar(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let r = n.runtime.block_on(async {
            let s = socket_inseguro()?;
            s.bind(SocketAddr::new(n.origen.0, n.origen.1, 0))?;
            let l = s.listen(8)?;
            let psm = l.as_ref().local_addr()?.psm;
            *n.escucha.lock().await = Some(l);
            Ok::<_, std::io::Error>(psm)
        });
        match r {
            Ok(psm) => psm as jint,
            Err(e) => {
                apuntar_error(e);
                0
            }
        }
    })
}

/// Espera un canal entrante y devuelve su identificador (0 si la escucha se cerró).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAceptar(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jlong {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let r = n.runtime.block_on(async {
            loop {
                {
                    let guarda = n.escucha.lock().await;
                    let Some(l) = guarda.as_ref() else { return Ok(None) };
                    // Con plazo, para soltar el cerrojo de vez en cuando y que cerrar no espere.
                    match tokio::time::timeout(Duration::from_secs(1), l.accept()).await {
                        Ok(Ok((s, _))) => return Ok(Some(s)),
                        Ok(Err(e)) => return Err(e),
                        Err(_) => {}
                    }
                }
                tokio::task::yield_now().await;
            }
        });
        match r {
            Ok(Some(s)) => registrar_flujo(s, n.runtime.handle().clone()),
            Ok(None) => 0,
            Err(e) => {
                apuntar_error(e);
                0
            }
        }
    })
}

// ------------------------------------------------------------------ anuncio

/// Sustituye el anuncio por uno con estos datos de fabricante 0xFFFF; vacío = no anunciar.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAnunciar(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
    datos: JByteArray,
) -> jboolean {
    seguro(JNI_FALSE, || {
        let Some(n) = nodo(h) else { return JNI_FALSE };
        let Ok(datos) = env.convert_byte_array(&datos) else { return JNI_FALSE };
        // El viejo se retira antes: BlueZ tiene pocas ranuras de anuncio.
        if let Ok(mut a) = n.anuncio.lock() {
            a.take();
        }
        if datos.is_empty() {
            return JNI_TRUE;
        }
        match n.runtime.block_on(n.adaptador.advertise(anuncio(datos))) {
            Ok(handle) => {
                if let Ok(mut a) = n.anuncio.lock() {
                    *a = Some(handle);
                }
                JNI_TRUE
            }
            Err(e) => {
                apuntar_error(e);
                JNI_FALSE
            }
        }
    })
}

// ------------------------------------------------------------------ escaneo

/// Arranca un escaneo LE con datos duplicados. Si BlueZ dice que aún hay uno
/// en marcha (el anterior se está soltando), lo vuelve a intentar un momento.
async fn empezar_escaneo(adaptador: &Adapter) -> bluer::Result<impl futures::Stream<Item = AdapterEvent>> {
    let mut intentos = 0;
    loop {
        let filtro = adaptador
            .set_discovery_filter(DiscoveryFilter {
                transport: DiscoveryTransport::Le,
                duplicate_data: true,
                ..Default::default()
            })
            .await;
        match filtro {
            Err(e) if matches!(e.kind, bluer::ErrorKind::DiscoveryActive) && intentos < 10 => {
                intentos += 1;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => return Err(e),
            Ok(()) => return adaptador.discover_devices_with_changes().await,
        }
    }
}

/// Lo que se espera tras un escaneo que se cae antes de volver a empezar: crece
/// al doble mientras falle, hasta [REESCANEO_MAX].
const REESCANEO_MIN: Duration = Duration::from_secs(1);
const REESCANEO_MAX: Duration = Duration::from_secs(10);
/// Lo que espera `nativeEscanear` a saber si el primer arranque fue bien.
const PLAZO_ARRANQUE: Duration = Duration::from_secs(8);

/// Empieza a escanear. Cada aparato visto llama a `visto(String, boolean, byte[], String[])`
/// de [receptor]: dirección, si es aleatoria, datos 0xFFFF (o null) y UUID de servicio.
///
/// **El escaneo no se rinde** (prueba con un teléfono en la Kali, 14-11-2026):
/// `bluer` termina el flujo en cuanto BlueZ dice `Discovering = false`, y eso
/// pasa si el chip se reinicia solo, si se apaga y enciende, o si BlueZ no pudo
/// empezar (`InProgress`). Antes la tarea acababa ahí sin avisar y «En persona»
/// se quedaba sordo; ahora vuelve a empezar hasta que Kotlin cierre. Devuelve
/// si el primer arranque fue bien, pero aunque no, se sigue intentando.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEscanear(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
    receptor: JObject,
) -> jboolean {
    seguro(JNI_FALSE, || {
        let Some(n) = nodo(h) else { return JNI_FALSE };
        let (Ok(vm), Ok(global)) = (env.get_java_vm(), env.new_global_ref(receptor)) else { return JNI_FALSE };
        // El viejo se suelta antes: si no, el nuevo se colgaría de su sesión de BlueZ.
        if let Ok(mut e) = n.escaneo.lock() {
            if let Some(vieja) = e.take() {
                vieja.abort();
            }
        }
        let adaptador = n.adaptador.clone();
        let (listo, primero) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let tarea = n.runtime.spawn(async move {
            let mut listo = Some(listo);
            let mut espera = REESCANEO_MIN;
            loop {
                match empezar_escaneo(&adaptador).await {
                    Ok(mut eventos) => {
                        if let Some(l) = listo.take() {
                            let _ = l.send(Ok(()));
                        } else {
                            eprintln!("I ble-jni: el escaneo vuelve a estar en marcha");
                        }
                        espera = REESCANEO_MIN;
                        while let Some(ev) = eventos.next().await {
                            if let AdapterEvent::DeviceAdded(direccion) = ev {
                                visto(&adaptador, &vm, &global, direccion).await;
                            }
                        }
                        eprintln!("W ble-jni: BlueZ paró el escaneo; se vuelve a empezar");
                    }
                    Err(e) => {
                        if let Some(l) = listo.take() {
                            let _ = l.send(Err(e.to_string()));
                        }
                    }
                }
                tokio::time::sleep(espera).await;
                espera = (espera * 2).min(REESCANEO_MAX);
            }
        });
        if let Ok(mut e) = n.escaneo.lock() {
            if let Some(otra) = e.replace(tarea) {
                otra.abort();
            }
        }
        match primero.recv_timeout(PLAZO_ARRANQUE) {
            Ok(Ok(())) => JNI_TRUE,
            Ok(Err(e)) => {
                apuntar_error(e);
                JNI_FALSE
            }
            Err(_) => {
                apuntar_error("BlueZ no contesta al empezar a escanear");
                JNI_FALSE
            }
        }
    })
}

/// Un aparato visto: sube a Kotlin si anuncia como PrivChat (datos 0xFFFF, o
/// los dos UUID de servicio de un iPhone).
async fn visto(adaptador: &Adapter, vm: &JavaVM, global: &GlobalRef, direccion: Address) {
    let Ok(aparato) = adaptador.device(direccion) else { return };
    let datos = aparato.manufacturer_data().await.ok().flatten().and_then(|m| m.get(&EMPRESA).cloned());
    let uuids: Vec<String> = aparato
        .uuids()
        .await
        .ok()
        .flatten()
        .map(|s| s.iter().map(|u| u.to_string()).collect())
        .unwrap_or_default();
    if datos.is_none() && uuids.len() < 2 {
        return;
    }
    let aleatoria = matches!(aparato.address_type().await, Ok(AddressType::LeRandom));
    avisar(vm, global, direccion.to_string(), aleatoria, datos, uuids);
}

/// Cómo está el Bluetooth, para la vigilancia de `MedioBleLinux` (ver
/// [crate::estado_bits]): 0 si el adaptador no contesta o ya no está.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEstado(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let a = n.adaptador.clone();
        let r = n.runtime.block_on(async {
            tokio::time::timeout(PLAZO_LISTA, async {
                let encendido = a.is_powered().await?;
                let escaneando = a.is_discovering().await.unwrap_or(false);
                let anunciando = a.active_advertising_instances().await.map(|x| x > 0).unwrap_or(false);
                Ok::<_, bluer::Error>(crate::estado_bits(encendido, escaneando, anunciando))
            })
            .await
        });
        match r {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                apuntar_error(e);
                0
            }
            Err(_) => {
                apuntar_error("BlueZ no contesta");
                0
            }
        }
    })
}

fn avisar(vm: &JavaVM, receptor: &GlobalRef, direccion: String, aleatoria: bool, datos: Option<Vec<u8>>, uuids: Vec<String>) {
    let Ok(mut env) = vm.attach_current_thread() else { return };
    let r = (|| -> jni::errors::Result<()> {
        let dir = env.new_string(direccion)?;
        let datos_j: JObject = match datos {
            Some(d) => env.byte_array_from_slice(&d)?.into(),
            None => JObject::null(),
        };
        let lista = env.new_object_array(uuids.len() as i32, "java/lang/String", JObject::null())?;
        for (i, u) in uuids.iter().enumerate() {
            let s = env.new_string(u)?;
            env.set_object_array_element(&lista, i as i32, s)?;
        }
        env.call_method(
            receptor.as_obj(),
            "visto",
            "(Ljava/lang/String;Z[B[Ljava/lang/String;)V",
            &[JValue::Object(&dir), JValue::Bool(aleatoria as u8), JValue::Object(&datos_j), JValue::Object(&lista)],
        )?;
        Ok(())
    })();
    if r.is_err() {
        let _ = env.exception_clear();
    }
}

// ------------------------------------------------------------------ canales

/// Veces que se intenta un canal que el núcleo da por abierto y ya está cerrado.
const INTENTOS_CONEXION: u32 = 4;
/// Lo que se espera entre uno de esos intentos y el siguiente.
const PAUSA_REINTENTO: Duration = Duration::from_millis(250);

/// Abre un canal L2CAP hacia [destino] y **comprueba que está abierto**.
///
/// Prueba con un teléfono en la Kali, 14-11-2026 (grabado con `btmon`): a
/// veces el núcleo cancela la conexión LE antes de pedirla por radio (MGMT
/// «Connect Failed: Disconnected», sin ningún `LE Create Connection`), y aun
/// así `connect` vuelve sin error; el fallo salía al escribir el primer byte
/// del apretón (os error 107) y el intento se perdía entero. Ahora se pregunta
/// al socket por su conexión (`L2CAP_CONNINFO`, que el núcleo solo contesta con
/// el canal en `BT_CONNECTED`; `getpeername` no sirve: en la Kali contestó con
/// el canal ya cerrado) y, si no lo está, se vuelve a intentar al momento.
/// Pasa al empezar a escanear (abrir «En persona», volver el Bluetooth): el
/// núcleo cancela las conexiones que pide en ese momento. Un fallo de
/// verdad (`connect` con error, o sin respuesta en [PLAZO_CONEXION]) no se
/// reintenta: lo decide el transporte, como siempre.
async fn conectar_l2cap(origen: (Address, AddressType), destino: SocketAddr) -> std::io::Result<Stream> {
    let mut ultimo = None;
    for intento in 0..INTENTOS_CONEXION {
        if intento > 0 {
            tokio::time::sleep(PAUSA_REINTENTO).await;
        }
        let s = socket_inseguro()?;
        s.bind(SocketAddr::new(origen.0, origen.1, 0))?;
        let flujo = match tokio::time::timeout(PLAZO_CONEXION, s.connect(destino)).await {
            Ok(r) => r?,
            Err(_) => return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "L2CAP: sin respuesta")),
        };
        match flujo.as_ref().conn_info() {
            Ok(_) => {
                if intento > 0 {
                    eprintln!("I ble-jni: canal L2CAP abierto al intento {}", intento + 1);
                }
                return Ok(flujo);
            }
            Err(e) => {
                eprintln!("W ble-jni: el núcleo dio el canal L2CAP por abierto y estaba cerrado ({e}); se reintenta");
                ultimo = Some(e);
            }
        }
    }
    Err(ultimo.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::NotConnected, "L2CAP: canal cerrado")))
}

/// Abre un canal L2CAP hacia [direccion]:[psm]; 0 si no contesta.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeConectar(
    mut env: JNIEnv,
    _c: JClass,
    h: jlong,
    direccion: JString,
    aleatoria: jboolean,
    psm: jint,
) -> jlong {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let Ok(texto) = env.get_string(&direccion).map(String::from) else { return 0 };
        let Ok(dir) = texto.parse::<Address>() else { return 0 };
        let tipo = if aleatoria == JNI_TRUE { AddressType::LeRandom } else { AddressType::LePublic };
        let r = n.runtime.block_on(conectar_l2cap(n.origen, SocketAddr::new(dir, tipo, psm as u16)));
        match r {
            Ok(s) => registrar_flujo(s, n.runtime.handle().clone()),
            Err(e) => {
                apuntar_error(e);
                0
            }
        }
    })
}

/// Lee lo que haya, hasta [maximo] bytes; null si el otro cerró o el canal falló.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeLeer(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
    maximo: jint,
) -> jbyteArray {
    seguro(std::ptr::null_mut(), || {
        let Some(f) = flujo(h) else { return std::ptr::null_mut() };
        let tope = (maximo.max(1) as usize).min(MAX_LECTURA);
        let r = f.runtime.block_on(async {
            let mut b = vec![0u8; tope];
            let mut lectura = f.lectura.lock().await;
            loop {
                if f.cerrado.load(Ordering::SeqCst) {
                    return Ok(Vec::new());
                }
                match tokio::time::timeout(Duration::from_secs(1), lectura.read(&mut b)).await {
                    Ok(r) => {
                        let leidos = r?;
                        b.truncate(leidos);
                        return Ok::<_, std::io::Error>(b);
                    }
                    Err(_) => continue,
                }
            }
        });
        match r {
            Ok(b) if !b.is_empty() => env.byte_array_from_slice(&b).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut()),
            Ok(_) => std::ptr::null_mut(),
            Err(e) => {
                apuntar_error(e);
                std::ptr::null_mut()
            }
        }
    })
}

/// Escribe todo; false si el canal falló.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEscribir(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
    datos: JByteArray,
) -> jboolean {
    seguro(JNI_FALSE, || {
        let Some(f) = flujo(h) else { return JNI_FALSE };
        let Ok(datos) = env.convert_byte_array(&datos) else { return JNI_FALSE };
        let r = f.runtime.block_on(async {
            let mut w = f.escritura.lock().await;
            w.write_all(&datos).await?;
            w.flush().await
        });
        match r {
            Ok(()) => JNI_TRUE,
            Err(e) => {
                apuntar_error(e);
                JNI_FALSE
            }
        }
    })
}

/// Cierra un canal (las dos mitades se sueltan al salir del registro).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeCerrarFlujo(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) {
    seguro((), || {
        let Some(f) = flujos().lock().ok().and_then(|mut m| m.remove(&h)) else { return };
        f.cerrado.store(true, Ordering::SeqCst);
        // Cierra el sentido de escritura si nadie está escribiendo; el resto
        // se suelta cuando la lectura en curso vea `cerrado` y devuelva.
        let rt = f.runtime.clone();
        rt.spawn(async move {
            let _ = f.escritura.lock().await.shutdown().await;
        });
    })
}

// ------------------------------------------------------------------ pruebas

#[cfg(test)]
mod pruebas {
    use super::*;

    fn par(n: &str, d: &str) -> (String, String) {
        (n.to_string(), d.to_string())
    }

    /// El anuncio es el de Android: solo datos 0xFFFF con `psm ‖ sello` tal cual, sin nombre ni UUID.
    #[test]
    fn el_anuncio_lleva_psm_y_sello_en_datos_0xffff() {
        let mut datos = vec![0x00, 0x81]; // psm 0x0081, big-endian como AnuncioBle
        datos.extend((0u8..16).map(|i| i.wrapping_mul(17)));
        let a = anuncio(datos.clone());
        assert_eq!(a.manufacturer_data.len(), 1);
        assert_eq!(a.manufacturer_data.get(&0xFFFF), Some(&datos));
        assert_eq!(a.manufacturer_data.get(&0xFFFF).map(|d| d.len()), Some(18));
        assert!(a.local_name.is_none());
        assert_eq!(a.discoverable, Some(false));
        assert!(matches!(a.advertisement_type, TipoAnuncio::Peripheral));
        assert!(a.service_uuids.is_empty());
        assert!(a.service_data.is_empty());
    }

    #[test]
    fn sin_pedir_nada_va_el_de_bluez_por_defecto() {
        let l = [par("hci1", "00:11:22:33:44:55"), par("hci0", "AA:BB:CC:DD:EE:FF")];
        assert_eq!(elegir_adaptador(&l, "").as_deref(), Some("hci0"));
        // Sin hci0 (desenchufado), el primero por nombre, como bluer::Session::default_adapter.
        let l = [par("hci3", "00:00:00:00:00:03"), par("hci2", "00:00:00:00:00:02")];
        assert_eq!(elegir_adaptador(&l, "  ").as_deref(), Some("hci2"));
    }

    #[test]
    fn el_pedido_se_encuentra_por_nombre_o_por_direccion() {
        let l = [par("hci0", "AA:BB:CC:DD:EE:FF"), par("hci1", "00:11:22:33:44:55")];
        assert_eq!(elegir_adaptador(&l, "hci1").as_deref(), Some("hci1"));
        assert_eq!(elegir_adaptador(&l, "HCI1").as_deref(), Some("hci1"));
        // La dirección es lo que se guarda: sobrevive a que el USB pase de hci1 a hci2.
        assert_eq!(elegir_adaptador(&l, "00:11:22:33:44:55").as_deref(), Some("hci1"));
        assert_eq!(elegir_adaptador(&l, "aa:bb:cc:dd:ee:ff").as_deref(), Some("hci0"));
    }

    #[test]
    fn un_pedido_que_no_esta_cae_en_el_de_por_defecto() {
        let l = [par("hci0", "AA:BB:CC:DD:EE:FF")];
        assert_eq!(elegir_adaptador(&l, "00:11:22:33:44:55").as_deref(), Some("hci0"));
        assert_eq!(elegir_adaptador(&[], "hci0"), None);
        assert_eq!(elegir_adaptador(&[], ""), None);
    }

    #[test]
    fn la_lista_cruza_de_cuatro_en_cuatro() {
        let l = vec![
            InfoAdaptador { nombre: "hci0".into(), direccion: "AA:BB:CC:DD:EE:FF".into(), alias: "portátil".into(), encendido: true },
            InfoAdaptador { nombre: "hci1".into(), direccion: "00:11:22:33:44:55".into(), alias: "".into(), encendido: false },
        ];
        assert_eq!(
            aplanar(&l),
            vec!["hci0", "AA:BB:CC:DD:EE:FF", "portátil", "1", "hci1", "00:11:22:33:44:55", "", "0"]
        );
        assert!(aplanar(&[]).is_empty());
    }

    #[test]
    fn con_un_solo_adaptador_el_canal_se_ata_a_cualquiera_como_antes() {
        let d: Address = "00:11:22:33:44:55".parse().unwrap();
        assert_eq!(origen_l2cap(1, d, AddressType::LePublic), (Address::any(), AddressType::LePublic));
        assert_eq!(origen_l2cap(0, d, AddressType::LeRandom), (Address::any(), AddressType::LePublic));
        assert_eq!(origen_l2cap(2, d, AddressType::LePublic), (d, AddressType::LePublic));
        assert_eq!(origen_l2cap(3, d, AddressType::LeRandom), (d, AddressType::LeRandom));
    }

    /// Sin Bluetooth en el equipo (el WSL, un servidor) la lista sale vacía, sin
    /// colgarse ni romper, haya o no D-Bus y `bluetoothd`.
    #[test]
    fn sin_bluez_la_lista_de_adaptadores_esta_vacia() {
        let hay_radio = std::fs::read_dir("/sys/class/bluetooth").map(|mut d| d.next().is_some()).unwrap_or(false);
        let antes = std::time::Instant::now();
        let lista = adaptadores();
        assert!(antes.elapsed() < PLAZO_LISTA + Duration::from_secs(2), "la lista no respeta su plazo");
        if !hay_radio {
            assert!(lista.is_empty(), "sin radio no puede haber adaptadores: {lista:?}");
        }
    }
}
