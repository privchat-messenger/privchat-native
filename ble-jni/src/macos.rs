//! Bluetooth LE en macOS con CoreBluetooth, para «En persona» del escritorio
//! (docs/diseno-bluetooth-pc.md, opción A). Es la misma frontera JNI que la de
//! Linux (`BleNative`, `MedioBleLinux` en `nucleo/src/jvmMain/.../transport/`)
//! y hace lo mismo que el iPhone (`nucleo/src/iosMain/.../MedioBleIos.kt`):
//!
//! - **Anuncio**: macOS, como iOS, no deja poner datos de fabricante. Kotlin
//!   pasa a [nativeAnunciar] los mismos `psm(2) ‖ sello(16)` que en Linux y
//!   aquí se anuncian como los anuncia el iPhone: el sello como UUID de servicio
//!   de 128 bits y el `psm` como uno de 16 ([uuids_del_anuncio]). Sin nombre.
//! - **Escaneo** sin filtro y con duplicados: cada aparato visto sube a Kotlin
//!   con su identificador de CoreBluetooth (macOS no da la dirección), sus
//!   datos de fabricante 0xFFFF (un Android) y sus UUID de servicio (un iPhone
//!   u otro Mac).
//! - **Canal** L2CAP sin cifrado de enlace (`publishL2CAPChannelWithEncryption:
//!   NO` / `openL2CAPChannel:`); el apretón de `EnlaceCerca` autentica y cifra.
//!
//! **El adaptador** es el del sistema: CoreBluetooth no deja elegir
//! (docs/diseno-bluetooth-pc.md §5), así que [nativeAdaptadores] devuelve uno
//! solo, o ninguno si no hay radio o el Bluetooth no está permitido.
//!
//! **Permiso**: el primer uso de CoreBluetooth pregunta al usuario, y si al
//! paquete le falta `NSBluetoothAlwaysUsageDescription` en su Info.plist,
//! macOS **mata el proceso** en vez de preguntar. Por eso nada de aquí toca
//! CoreBluetooth sin esa clave (la JVM suelta, sin `.app`, se queda sin
//! Bluetooth), y la lista de adaptadores no pregunta nunca: solo mira lo ya
//! decidido. Pregunta [nativeAbrir], que es cuando la persona enciende «En
//! persona».
//!
//! Los delegados viven en una cola de despacho propia; las llamadas de Kotlin
//! llegan por hilos de la JVM y se hacen en esa cola. Lo visto en el escaneo
//! sube a Kotlin desde un hilo aparte, nunca desde la cola de CoreBluetooth.
//! Los flujos del canal se leen y escriben sin run loop, mirando si hay bytes
//! o sitio, como `CanalL2capIos`.

// Los métodos de los delegados llevan el nombre del selector de Objective-C.
#![allow(non_snake_case)]

use std::collections::{HashMap, VecDeque};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchRetained};
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jobjectArray, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, Message};
use objc2_core_bluetooth::{
    CBAdvertisementDataManufacturerDataKey, CBAdvertisementDataServiceUUIDsKey, CBCentralManager,
    CBCentralManagerDelegate, CBCentralManagerOptionShowPowerAlertKey, CBCentralManagerScanOptionAllowDuplicatesKey,
    CBL2CAPChannel, CBManager, CBManagerAuthorization, CBManagerState, CBPeripheral, CBPeripheralDelegate,
    CBPeripheralManager, CBPeripheralManagerDelegate, CBPeripheralManagerOptionShowPowerAlertKey, CBUUID,
};
use objc2_foundation::{
    NSArray, NSBundle, NSData, NSDictionary, NSError, NSInputStream, NSNumber, NSOutputStream, NSStreamStatus, NSString,
};

/// Los dos primeros bytes de los datos de fabricante que da CoreBluetooth: el
/// identificador de empresa 0xFFFF, en little-endian.
const EMPRESA_LE: [u8; 2] = [0xFF, 0xFF];
/// Lo que se espera a CoreBluetooth para saber si hay Bluetooth encendido.
const PLAZO_ESTADO: Duration = Duration::from_secs(3);
/// Lo mismo la primera vez, cuando macOS está preguntando a la persona: un
/// poco más, pero sin dejar «En persona» colgado si nadie contesta.
const PLAZO_PERMISO: Duration = Duration::from_secs(12);
/// Lo que se espera a conectar con un aparato y a abrir el canal (como Linux).
const PLAZO_CONEXION: Duration = Duration::from_secs(10);
/// Sin un byte ni sitio en este tiempo, el canal está muerto: más que el
/// latido (30 s), menos que el silencio muerto (120 s), como `CanalL2capIos`.
const PLAZO_SILENCIO: Duration = Duration::from_secs(90);
/// Cada cuánto se mira si hay bytes o sitio en un flujo.
const PASO: Duration = Duration::from_millis(5);
/// Tope de una lectura: las tramas del enlace son de hasta 2 MB, pero se leen por trozos.
const MAX_LECTURA: usize = 64 * 1024;
/// Aparatos vistos que se guardan para poder abrirles un canal (CoreBluetooth
/// suelta el periférico que nadie sujeta). Al llegar al tope se empieza de cero.
const MAX_VISTOS: usize = 512;
/// Avisos de escaneo pendientes de subir a Kotlin; si Kotlin va lento, se
/// pierden los nuevos (con duplicados, el mismo aparato vuelve en décimas).
const MAX_AVISOS: usize = 256;
/// La clave del Info.plist sin la que macOS mata el proceso al usar Bluetooth.
const CLAVE_PERMISO: &str = "NSBluetoothAlwaysUsageDescription";

// ------------------------------------------------------------------ piezas puras

/// Los dos UUID de servicio que anuncia el iPhone para [datos] = `psm(2) ‖
/// sello(16)` (lo que arma `AnuncioBle.datosFabricante` en Kotlin): el sello
/// como UUID de 128 bits en su forma canónica y el `psm` como uno de 16, en
/// hexadecimal en mayúsculas, igual que `AnuncioBle.uuidDelSello` y
/// `AnuncioBle.uuid16DelPsm`. None si no tiene esa forma.
fn uuids_del_anuncio(datos: &[u8]) -> Option<(String, String)> {
    if datos.len() != 18 {
        return None;
    }
    let psm = hex(&datos[..2]);
    let h = hex(&datos[2..]);
    let sello = format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]);
    Some((sello, psm))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// Los datos de fabricante 0xFFFF sin el identificador de empresa, que
/// CoreBluetooth deja delante (en Linux, BlueZ ya los da separados). None si
/// son de otra empresa.
fn datos_de_fabricante(crudos: &[u8]) -> Option<Vec<u8>> {
    if crudos.len() >= 2 && crudos[..2] == EMPRESA_LE {
        Some(crudos[2..].to_vec())
    } else {
        None
    }
}

/// Lo mismo que filtra Linux: sin datos 0xFFFF y sin la pareja de UUID de un
/// iPhone no puede ser «En persona».
fn interesa(datos: &Option<Vec<u8>>, uuids: &[String]) -> bool {
    datos.is_some() || uuids.len() >= 2
}

/// `5c-1b-f4-91-65-58` (como lo da IOBluetooth) → `5C:1B:F4:91:65:58` (como
/// lo enseña Linux).
fn direccion_legible(t: &str) -> String {
    t.trim().replace('-', ":").to_uppercase()
}

/// Lo que ya decidió la persona sobre el Bluetooth de PrivChat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Permiso {
    /// Al paquete le falta [CLAVE_PERMISO]: tocar CoreBluetooth mataría el proceso.
    SinDescripcion,
    /// Denegado o restringido (Ajustes del Sistema → Privacidad → Bluetooth).
    Denegado,
    /// Nunca se ha preguntado: se preguntará al encender «En persona».
    SinDecidir,
    Permitido,
}

/// Un adaptador tal como cruza a Kotlin (el mismo formato que Linux).
#[derive(Clone, Debug, PartialEq, Eq)]
struct InfoAdaptador {
    nombre: String,
    direccion: String,
    alias: String,
    encendido: bool,
}

/// El único adaptador de macOS, o ninguno. [estado] es el de un
/// `CBCentralManager` (solo se pregunta con permiso: sin él preguntaría a la
/// persona); [nombre] y [direccion], los del controlador si se pudieron leer.
/// Sin decidir, se enseña (se preguntará al encender «En persona») y no se dice
/// «apagado», porque no se sabe.
fn adaptador_mac(permiso: Permiso, estado: Option<CBManagerState>, nombre: &str, direccion: &str) -> Option<InfoAdaptador> {
    let encendido = match permiso {
        Permiso::SinDescripcion | Permiso::Denegado => return None,
        Permiso::SinDecidir => true,
        Permiso::Permitido => match estado {
            Some(CBManagerState::PoweredOn) => true,
            Some(CBManagerState::PoweredOff) | Some(CBManagerState::Resetting) => false,
            // Sin radio, sin permiso o sin respuesta: no hay Bluetooth que enseñar.
            _ => return None,
        },
    };
    Some(InfoAdaptador {
        // CoreBluetooth no tiene nombres de adaptador como `hci0`.
        nombre: String::new(),
        direccion: direccion_legible(direccion),
        alias: nombre.trim().to_string(),
        encendido,
    })
}

/// Lo que cruza a Kotlin: cuatro textos por adaptador (como Linux).
fn aplanar(lista: &[InfoAdaptador]) -> Vec<String> {
    lista
        .iter()
        .flat_map(|a| {
            [a.nombre.clone(), a.direccion.clone(), a.alias.clone(), if a.encendido { "1" } else { "0" }.to_string()]
        })
        .collect()
}

fn conocido(e: Option<CBManagerState>) -> bool {
    matches!(e, Some(s) if s != CBManagerState::Unknown && s != CBManagerState::Resetting)
}

// ------------------------------------------------------------------ registro

/// Un objeto de Objective-C que cruza hilos. CoreBluetooth y los flujos de
/// Foundation se pueden usar desde cualquier hilo; aquí, además, todo lo de
/// los gestores se hace en su cola.
struct Obj<T: ?Sized>(Retained<T>);
unsafe impl<T: ?Sized> Send for Obj<T> {}
unsafe impl<T: ?Sized> Sync for Obj<T> {}

impl<T: ?Sized> Obj<T> {
    /// Por método y no por campo: así un cierre se lleva el Obj entero (Send).
    fn r(&self) -> &T {
        &self.0
    }
}

struct Visto {
    id: String,
    datos: Option<Vec<u8>>,
    uuids: Vec<String>,
}

#[derive(Default)]
struct Espera {
    /// Some(true) al conectar, Some(false) si falló.
    conectado: Option<bool>,
    /// Some(Some) con canal, Some(None) si no se pudo abrir.
    canal: Option<Option<Obj<CBL2CAPChannel>>>,
}

#[derive(Default)]
struct Interno {
    central: Option<CBManagerState>,
    periferico: Option<CBManagerState>,
    psm: Option<Result<u16, String>>,
    entrantes: VecDeque<Obj<CBL2CAPChannel>>,
    esperas: HashMap<String, Espera>,
    vistos: HashMap<String, Obj<CBPeripheral>>,
    avisos: Option<SyncSender<Visto>>,
    cerrado: bool,
}

/// Lo que comparten los delegados (en la cola de CoreBluetooth) y las
/// llamadas de Kotlin (en hilos de la JVM).
#[derive(Default)]
struct Estado {
    interno: Mutex<Interno>,
    cambio: Condvar,
}

impl Estado {
    fn lock(&self) -> MutexGuard<'_, Interno> {
        self.interno.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Espera hasta [plazo] a que [mira] devuelva algo.
    fn esperar<R>(&self, plazo: Duration, mut mira: impl FnMut(&mut Interno) -> Option<R>) -> Option<R> {
        let fin = Instant::now() + plazo;
        let mut g = self.lock();
        loop {
            if let Some(r) = mira(&mut g) {
                return Some(r);
            }
            let ahora = Instant::now();
            if ahora >= fin {
                return None;
            }
            g = match self.cambio.wait_timeout(g, fin - ahora) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        }
    }

    fn cambiar(&self, f: impl FnOnce(&mut Interno)) {
        f(&mut self.lock());
        self.cambio.notify_all();
    }
}

struct Nodo {
    cola: DispatchRetained<DispatchQueue>,
    central: Obj<CBCentralManager>,
    periferico: Obj<CBPeripheralManager>,
    delegado: Obj<Delegado>,
    estado: Arc<Estado>,
    psm: Mutex<u16>,
}

impl Nodo {
    /// Hace [f] en la cola de CoreBluetooth y espera a que termine. Nunca se
    /// llama desde esa cola (los delegados no llaman a nada de esto).
    fn en_cola(&self, f: impl FnOnce() + Send) {
        self.cola.exec_sync(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        });
    }
}

struct Flujo {
    /// Sujeta el canal mientras se usan sus flujos.
    _canal: Obj<CBL2CAPChannel>,
    entrada: Obj<NSInputStream>,
    salida: Obj<NSOutputStream>,
    lectura: Mutex<()>,
    escritura: Mutex<()>,
    cerrado: AtomicBool,
    /// Lo que hay que hacer al cerrar: soltar la conexión si la abrimos nosotros.
    al_cerrar: Mutex<Option<Box<dyn FnOnce() + Send>>>,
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
fn texto_error(e: Option<&NSError>) -> String {
    e.map(|e| e.localizedDescription().to_string()).unwrap_or_else(|| "sin detalle".into())
}

/// Un pánico no cruza nunca la frontera JNI ni la de Objective-C.
fn seguro<T>(fallo: T, cuerpo: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(cuerpo)) {
        Ok(v) => v,
        Err(_) => {
            apuntar_error("pánico en la parte nativa");
            fallo
        }
    }
}

fn id_de(p: &CBPeripheral) -> String {
    unsafe { p.identifier() }.UUIDString().to_string()
}

// ------------------------------------------------------------------ delegado

define_class!(
    // SAFETY: NSObject no pide nada a sus subclases y Delegado no implementa Drop.
    #[unsafe(super(NSObject))]
    #[name = "PrivChatBleDelegado"]
    #[ivars = Arc<Estado>]
    struct Delegado;

    unsafe impl NSObjectProtocol for Delegado {}

    unsafe impl CBCentralManagerDelegate for Delegado {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn centralManagerDidUpdateState(&self, central: &CBCentralManager) {
            seguro((), || {
                let e = unsafe { central.state() };
                self.ivars().cambiar(|i| i.central = Some(e));
            })
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn centralManager_didDiscoverPeripheral_advertisementData_RSSI(
            &self,
            _central: &CBCentralManager,
            aparato: &CBPeripheral,
            anuncio: &NSDictionary<NSString, AnyObject>,
            _rssi: &NSNumber,
        ) {
            seguro((), || visto(self.ivars(), aparato, anuncio))
        }

        #[unsafe(method(centralManager:didConnectPeripheral:))]
        fn centralManager_didConnectPeripheral(&self, _central: &CBCentralManager, aparato: &CBPeripheral) {
            seguro((), || conexion(self.ivars(), aparato, true))
        }

        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        fn centralManager_didFailToConnectPeripheral_error(
            &self,
            _central: &CBCentralManager,
            aparato: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            seguro((), || {
                apuntar_error(format!("no se pudo conectar: {}", texto_error(error)));
                conexion(self.ivars(), aparato, false)
            })
        }

        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        fn centralManager_didDisconnectPeripheral_error(
            &self,
            _central: &CBCentralManager,
            aparato: &CBPeripheral,
            _error: Option<&NSError>,
        ) {
            seguro((), || conexion(self.ivars(), aparato, false))
        }
    }

    unsafe impl CBPeripheralManagerDelegate for Delegado {
        #[unsafe(method(peripheralManagerDidUpdateState:))]
        fn peripheralManagerDidUpdateState(&self, periferico: &CBPeripheralManager) {
            seguro((), || {
                let e = unsafe { periferico.state() };
                self.ivars().cambiar(|i| i.periferico = Some(e));
            })
        }

        #[unsafe(method(peripheralManager:didPublishL2CAPChannel:error:))]
        fn peripheralManager_didPublishL2CAPChannel_error(
            &self,
            _periferico: &CBPeripheralManager,
            psm: u16,
            error: Option<&NSError>,
        ) {
            seguro((), || {
                let r = if error.is_none() && psm != 0 { Ok(psm) } else { Err(texto_error(error)) };
                self.ivars().cambiar(|i| i.psm = Some(r));
            })
        }

        #[unsafe(method(peripheralManager:didOpenL2CAPChannel:error:))]
        fn peripheralManager_didOpenL2CAPChannel_error(
            &self,
            _periferico: &CBPeripheralManager,
            canal: Option<&CBL2CAPChannel>,
            error: Option<&NSError>,
        ) {
            seguro((), || {
                let Some(canal) = canal.filter(|_| error.is_none()) else {
                    apuntar_error(format!("canal entrante fallido: {}", texto_error(error)));
                    return;
                };
                let canal = Obj(canal.retain());
                self.ivars().cambiar(|i| {
                    if !i.cerrado {
                        i.entrantes.push_back(canal);
                    }
                });
            })
        }

        #[unsafe(method(peripheralManagerDidStartAdvertising:error:))]
        fn peripheralManagerDidStartAdvertising_error(&self, _periferico: &CBPeripheralManager, error: Option<&NSError>) {
            if error.is_some() {
                apuntar_error(format!("macOS no aceptó el anuncio: {}", texto_error(error)));
            }
        }
    }

    unsafe impl CBPeripheralDelegate for Delegado {
        #[unsafe(method(peripheral:didOpenL2CAPChannel:error:))]
        fn peripheral_didOpenL2CAPChannel_error(
            &self,
            aparato: &CBPeripheral,
            canal: Option<&CBL2CAPChannel>,
            error: Option<&NSError>,
        ) {
            seguro((), || {
                if error.is_some() {
                    apuntar_error(format!("no se pudo abrir L2CAP: {}", texto_error(error)));
                }
                let canal = canal.filter(|_| error.is_none()).map(|c| Obj(c.retain()));
                let id = id_de(aparato);
                self.ivars().cambiar(|i| {
                    if let Some(e) = i.esperas.get_mut(&id) {
                        e.canal = Some(canal);
                    }
                });
            })
        }
    }
);

impl Delegado {
    fn nuevo(estado: Arc<Estado>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(estado);
        unsafe { msg_send![super(this), init] }
    }
}

/// Un aparato visto: se guarda (para poder abrirle un canal) y sube a Kotlin.
fn visto(estado: &Estado, aparato: &CBPeripheral, anuncio: &NSDictionary<NSString, AnyObject>) {
    let datos = anuncio
        .objectForKey(unsafe { CBAdvertisementDataManufacturerDataKey })
        .and_then(|o| o.downcast::<NSData>().ok())
        .and_then(|d| datos_de_fabricante(&d.to_vec()));
    let uuids: Vec<String> = anuncio
        .objectForKey(unsafe { CBAdvertisementDataServiceUUIDsKey })
        .and_then(|o| o.downcast::<NSArray>().ok())
        .map(|a| {
            a.to_vec()
                .into_iter()
                .filter_map(|u| u.downcast::<CBUUID>().ok())
                .map(|u| unsafe { u.UUIDString() }.to_string())
                .collect()
        })
        .unwrap_or_default();
    if !interesa(&datos, &uuids) {
        return;
    }
    let id = id_de(aparato);
    let mut i = estado.lock();
    if i.cerrado {
        return;
    }
    if i.vistos.len() >= MAX_VISTOS && !i.vistos.contains_key(&id) {
        i.vistos.clear();
    }
    i.vistos.insert(id.clone(), Obj(aparato.retain()));
    if let Some(tx) = &i.avisos {
        // Lleno = Kotlin va atrasado: este aviso se pierde y el siguiente llega.
        let _ = tx.try_send(Visto { id, datos, uuids });
    }
}

/// Conectó o falló (o se cayó) la conexión con un aparato al que se está abriendo un canal.
fn conexion(estado: &Estado, aparato: &CBPeripheral, bien: bool) {
    let id = id_de(aparato);
    estado.cambiar(|i| {
        if let Some(e) = i.esperas.get_mut(&id) {
            if e.conectado.is_none() {
                e.conectado = Some(bien);
            } else if !bien && e.canal.is_none() {
                e.canal = Some(None);
            }
        }
    });
}

// ------------------------------------------------------------------ permiso y adaptador

fn hay_descripcion() -> bool {
    NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str(CLAVE_PERMISO)).is_some()
}

fn permiso() -> Permiso {
    if !hay_descripcion() {
        return Permiso::SinDescripcion;
    }
    match unsafe { CBManager::authorization_class() } {
        CBManagerAuthorization::AllowedAlways => Permiso::Permitido,
        CBManagerAuthorization::NotDetermined => Permiso::SinDecidir,
        _ => Permiso::Denegado,
    }
}

fn opciones_sin_aviso(clave: &NSString) -> Retained<NSDictionary<NSString, AnyObject>> {
    // Sin el aviso del sistema «Enciende el Bluetooth»: lo dice la tarjeta.
    let no = NSNumber::new_bool(false);
    let valor: &AnyObject = &no;
    NSDictionary::from_slices(&[clave], &[valor])
}

#[link(name = "IOBluetooth", kind = "framework")]
extern "C" {}

/// Nombre y dirección del controlador, por IOBluetooth. Solo con permiso: sin
/// él, también preguntaría.
fn controlador() -> (String, String) {
    let Some(clase) = AnyClass::get(c"IOBluetoothHostController") else { return Default::default() };
    let c: Option<Retained<AnyObject>> = unsafe { msg_send![clase, defaultController] };
    let Some(c) = c else { return Default::default() };
    let nombre: Option<Retained<NSString>> = unsafe { msg_send![&*c, nameAsString] };
    let direccion: Option<Retained<NSString>> = unsafe { msg_send![&*c, addressAsString] };
    (nombre.map(|s| s.to_string()).unwrap_or_default(), direccion.map(|s| s.to_string()).unwrap_or_default())
}

fn adaptadores() -> Vec<InfoAdaptador> {
    let p = permiso();
    let (estado, (nombre, direccion)) = if p == Permiso::Permitido {
        // Con permiso, un gestor de un momento dice si hay radio y si está encendida.
        let estado = Arc::new(Estado::default());
        let delegado = Delegado::nuevo(estado.clone());
        let cola = DispatchQueue::new("es.secureaudit.privchat.ble.lista", None);
        let opciones = opciones_sin_aviso(unsafe { CBCentralManagerOptionShowPowerAlertKey });
        let central = unsafe {
            CBCentralManager::initWithDelegate_queue_options(
                CBCentralManager::alloc(),
                Some(ProtocolObject::from_ref(&*delegado)),
                Some(&cola),
                Some(&opciones),
            )
        };
        let e = estado.esperar(PLAZO_ESTADO, |i| conocido(i.central).then_some(i.central)).flatten();
        let c = Obj(central);
        // `let c = c`: que el cierre se lleve el Obj entero (Send), no solo su campo.
        cola.exec_sync(move || {
            let c = c;
            unsafe { c.0.setDelegate(None) }
        });
        let datos = if e.is_some() && e != Some(CBManagerState::Unsupported) { controlador() } else { Default::default() };
        (e, datos)
    } else {
        (None, Default::default())
    };
    adaptador_mac(p, estado, &nombre, &direccion).into_iter().collect()
}

// ------------------------------------------------------------------ vida

/// El Bluetooth del sistema (uno o ninguno), de cuatro en cuatro como Linux.
/// No pregunta nunca a la persona. Vacía si no hay; nunca null.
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

fn abrir() -> Result<Nodo, String> {
    let p = permiso();
    match p {
        Permiso::SinDescripcion => {
            return Err(format!("falta {CLAVE_PERMISO} en el Info.plist: sin ella macOS cierra la app"))
        }
        Permiso::Denegado => return Err("Bluetooth no permitido a PrivChat en Ajustes del Sistema".into()),
        _ => {}
    }
    let estado = Arc::new(Estado::default());
    let delegado = Delegado::nuevo(estado.clone());
    let cola = DispatchQueue::new("es.secureaudit.privchat.ble", None);
    let (central, periferico) = unsafe {
        let central = CBCentralManager::initWithDelegate_queue_options(
            CBCentralManager::alloc(),
            Some(ProtocolObject::from_ref(&*delegado)),
            Some(&cola),
            Some(&opciones_sin_aviso(CBCentralManagerOptionShowPowerAlertKey)),
        );
        let periferico = CBPeripheralManager::initWithDelegate_queue_options(
            CBPeripheralManager::alloc(),
            Some(ProtocolObject::from_ref(&*delegado)),
            Some(&cola),
            Some(&opciones_sin_aviso(CBPeripheralManagerOptionShowPowerAlertKey)),
        );
        (central, periferico)
    };
    let n = Nodo {
        cola,
        central: Obj(central),
        periferico: Obj(periferico),
        delegado: Obj(delegado),
        estado,
        psm: Mutex::new(0),
    };
    // La primera vez macOS está preguntando: se le da algo más de tiempo.
    let plazo = if p == Permiso::SinDecidir { PLAZO_PERMISO } else { PLAZO_ESTADO };
    let estados = n.estado.esperar(plazo, |i| (conocido(i.central) && conocido(i.periferico)).then_some((i.central, i.periferico)));
    match estados {
        Some((Some(CBManagerState::PoweredOn), Some(CBManagerState::PoweredOn))) => Ok(n),
        otro => {
            soltar(&n);
            Err(match otro {
                None => "Bluetooth: macOS no contesta".to_string(),
                Some((c, _)) if c == Some(CBManagerState::Unauthorized) => "Bluetooth no permitido a PrivChat".to_string(),
                Some((c, _)) if c == Some(CBManagerState::Unsupported) => "este Mac no tiene Bluetooth LE".to_string(),
                Some((c, _)) if c == Some(CBManagerState::PoweredOff) => "el Bluetooth está apagado".to_string(),
                Some((c, p)) => format!("Bluetooth no disponible ({c:?}, {p:?})"),
            })
        }
    }
}

/// Deja a los gestores sin delegado, parados y sin canal publicado.
fn soltar(n: &Nodo) {
    let psm = *n.psm.lock().unwrap_or_else(|e| e.into_inner());
    n.en_cola(|| unsafe {
        let p = &n.periferico.0;
        p.stopAdvertising();
        if psm != 0 {
            p.unpublishL2CAPChannel(psm);
        }
        p.setDelegate(None);
        let c = &n.central.0;
        c.stopScan();
        c.setDelegate(None);
    });
}

/// Abre CoreBluetooth (el [pedido] no cuenta: macOS no deja elegir adaptador)
/// y devuelve un identificador; 0 si no hay Bluetooth encendido y permitido.
/// La primera vez es lo que hace que macOS pregunte a la persona.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAbrir(
    _env: JNIEnv,
    _c: JClass,
    _pedido: JString,
) -> jlong {
    seguro(0, || match abrir() {
        Ok(n) => {
            let id = SIGUIENTE.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut m) = nodos().lock() {
                m.insert(id, Arc::new(n));
            }
            id
        }
        Err(e) => {
            apuntar_error(e);
            0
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

/// Suelta todo: anuncio, escaneo y canal publicado. Los flujos abiertos se cierran aparte.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeCerrar(_env: JNIEnv, _c: JClass, h: jlong) {
    seguro((), || {
        let Some(n) = nodos().lock().ok().and_then(|mut m| m.remove(&h)) else { return };
        n.estado.cambiar(|i| {
            i.cerrado = true;
            // Sin emisor, el hilo de los avisos termina.
            i.avisos = None;
            i.entrantes.clear();
            i.vistos.clear();
        });
        soltar(&n);
    })
}

// ------------------------------------------------------------------ escucha

/// Publica el canal L2CAP (sin cifrado de enlace) y devuelve su psm (0 si falla).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEscuchar(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        n.estado.cambiar(|i| i.psm = None);
        n.en_cola(|| unsafe { n.periferico.0.publishL2CAPChannelWithEncryption(false) });
        match n.estado.esperar(PLAZO_ESTADO, |i| i.psm.clone()) {
            Some(Ok(psm)) => {
                *n.psm.lock().unwrap_or_else(|e| e.into_inner()) = psm;
                psm as jint
            }
            Some(Err(e)) => {
                apuntar_error(format!("no se pudo publicar el canal L2CAP: {e}"));
                0
            }
            None => {
                apuntar_error("no se pudo publicar el canal L2CAP: macOS no contesta");
                0
            }
        }
    })
}

/// Espera un canal entrante y devuelve su identificador (0 si se cerró).
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeAceptar(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jlong {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        loop {
            // Con plazo, para ver de vez en cuando si se cerró.
            let r = n.estado.esperar(Duration::from_secs(1), |i| {
                if i.cerrado {
                    Some(None)
                } else {
                    i.entrantes.pop_front().map(Some)
                }
            });
            match r {
                Some(Some(canal)) => {
                    if let Some(f) = registrar_flujo(canal, None) {
                        return f;
                    }
                }
                Some(None) => return 0,
                None => {}
            }
        }
    })
}

// ------------------------------------------------------------------ anuncio

/// Sustituye el anuncio. [datos] llega como en Linux (`psm ‖ sello`) y sale al
/// aire como lo anuncia el iPhone; vacío = no anunciar.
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
        if datos.is_empty() {
            n.en_cola(|| unsafe { n.periferico.0.stopAdvertising() });
            return JNI_TRUE;
        }
        let Some((sello, psm)) = uuids_del_anuncio(&datos) else {
            apuntar_error(format!("anuncio de {} bytes, se esperaban 18", datos.len()));
            return JNI_FALSE;
        };
        n.en_cola(|| unsafe {
            let uuids = NSArray::from_retained_slice(&[
                CBUUID::UUIDWithString(&NSString::from_str(&sello)),
                CBUUID::UUIDWithString(&NSString::from_str(&psm)),
            ]);
            let valor: &AnyObject = &uuids;
            let anuncio = NSDictionary::from_slices(&[CBAdvertisementDataServiceUUIDsKey], &[valor]);
            let p = &n.periferico.0;
            p.stopAdvertising();
            p.startAdvertising(Some(&anuncio));
        });
        JNI_TRUE
    })
}

// ------------------------------------------------------------------ estado

/// Cómo está el Bluetooth, para la vigilancia de `MedioBleLinux` (ver
/// [crate::estado_bits]). Listo = los dos gestores en `PoweredOn`: si la
/// persona apaga y enciende el Bluetooth, CoreBluetooth deja de escanear, de
/// anunciar y retira el canal publicado, y Kotlin lo reabre al volver.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeEstado(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let listo = {
            let i = n.estado.lock();
            i.central == Some(CBManagerState::PoweredOn) && i.periferico == Some(CBManagerState::PoweredOn)
        };
        let mut escaneando = false;
        let mut anunciando = false;
        if listo {
            n.en_cola(|| unsafe {
                escaneando = n.central.0.isScanning();
                anunciando = n.periferico.0.isAdvertising();
            });
        }
        crate::estado_bits(listo, escaneando, anunciando)
    })
}

// ------------------------------------------------------------------ escaneo

/// Empieza a escanear. Cada aparato visto llama a `visto(String, boolean, byte[], String[])`
/// de [receptor] desde un hilo propio: identificador, false (macOS no enseña
/// direcciones), datos 0xFFFF (o null) y UUID de servicio.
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
        let (tx, rx) = sync_channel::<Visto>(MAX_AVISOS);
        let hilo = std::thread::Builder::new().name("privchat-ble-vistos".into()).spawn(move || {
            let Ok(mut env) = vm.attach_current_thread_as_daemon() else { return };
            for v in rx {
                avisar(&mut env, &global, v);
            }
        });
        if let Err(e) = hilo {
            apuntar_error(e);
            return JNI_FALSE;
        }
        // Si ya escaneaba, el emisor viejo se suelta y su hilo termina.
        n.estado.cambiar(|i| i.avisos = Some(tx));
        n.en_cola(|| unsafe {
            let si = NSNumber::new_bool(true);
            let valor: &AnyObject = &si;
            let opciones = NSDictionary::from_slices(&[CBCentralManagerScanOptionAllowDuplicatesKey], &[valor]);
            n.central.0.scanForPeripheralsWithServices_options(None, Some(&opciones));
        });
        JNI_TRUE
    })
}

fn avisar(env: &mut JNIEnv, receptor: &GlobalRef, v: Visto) {
    let r = (|| -> jni::errors::Result<()> {
        env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let dir = env.new_string(&v.id)?;
            let datos_j: JObject = match &v.datos {
                Some(d) => env.byte_array_from_slice(d)?.into(),
                None => JObject::null(),
            };
            let lista = env.new_object_array(v.uuids.len() as i32, "java/lang/String", JObject::null())?;
            for (i, u) in v.uuids.iter().enumerate() {
                let s = env.new_string(u)?;
                env.set_object_array_element(&lista, i as i32, s)?;
            }
            env.call_method(
                receptor.as_obj(),
                "visto",
                "(Ljava/lang/String;Z[B[Ljava/lang/String;)V",
                &[JValue::Object(&dir), JValue::Bool(0), JValue::Object(&datos_j), JValue::Object(&lista)],
            )?;
            Ok(())
        })
    })();
    if r.is_err() {
        let _ = env.exception_clear();
    }
}

// ------------------------------------------------------------------ canales

fn registrar_flujo(canal: Obj<CBL2CAPChannel>, al_cerrar: Option<Box<dyn FnOnce() + Send>>) -> Option<jlong> {
    let (entrada, salida) = unsafe { (canal.0.inputStream(), canal.0.outputStream()) };
    let (Some(entrada), Some(salida)) = (entrada, salida) else {
        apuntar_error("canal L2CAP sin flujos");
        if let Some(f) = al_cerrar {
            f();
        }
        return None;
    };
    entrada.open();
    salida.open();
    let id = SIGUIENTE.fetch_add(1, Ordering::SeqCst);
    let f = Flujo {
        _canal: canal,
        entrada: Obj(entrada),
        salida: Obj(salida),
        lectura: Mutex::new(()),
        escritura: Mutex::new(()),
        cerrado: AtomicBool::new(false),
        al_cerrar: Mutex::new(al_cerrar),
    };
    if let Ok(mut m) = flujos().lock() {
        m.insert(id, Arc::new(f));
    }
    Some(id)
}

fn roto(s: NSStreamStatus) -> bool {
    s == NSStreamStatus::Error || s == NSStreamStatus::AtEnd || s == NSStreamStatus::Closed
}

/// Abre un canal L2CAP hacia el aparato [direccion] (su identificador, tal
/// como subió en `visto`) en [psm]; 0 si no contesta.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeConectar(
    mut env: JNIEnv,
    _c: JClass,
    h: jlong,
    direccion: JString,
    _aleatoria: jboolean,
    psm: jint,
) -> jlong {
    seguro(0, || {
        let Some(n) = nodo(h) else { return 0 };
        let Ok(id) = env.get_string(&direccion).map(String::from) else { return 0 };
        let Ok(psm) = u16::try_from(psm) else { return 0 };
        let aparato = {
            let mut i = n.estado.lock();
            let Some(a) = i.vistos.get(&id).map(|o| o.0.clone()) else {
                drop(i);
                apuntar_error("aparato no visto (o ya olvidado)");
                return 0;
            };
            i.esperas.insert(id.clone(), Espera::default());
            Obj(a)
        };
        let central = Obj(n.central.0.clone());
        let cancelar = |n: &Nodo, a: &Obj<CBPeripheral>| n.en_cola(|| unsafe { n.central.r().cancelPeripheralConnection(a.r()) });
        n.en_cola(|| unsafe {
            aparato.r().setDelegate(Some(ProtocolObject::from_ref(n.delegado.r())));
            n.central.r().connectPeripheral_options(aparato.r(), None);
        });
        let conectado = n.estado.esperar(PLAZO_CONEXION, |i| i.esperas.get(&id).and_then(|e| e.conectado));
        if conectado != Some(true) {
            n.estado.cambiar(|i| {
                i.esperas.remove(&id);
            });
            cancelar(&n, &aparato);
            apuntar_error(format!("no se pudo conectar con {id}"));
            return 0;
        }
        n.en_cola(|| unsafe { aparato.r().openL2CAPChannel(psm) });
        let canal = n.estado.esperar(PLAZO_CONEXION, |i| i.esperas.get_mut(&id).and_then(|e| e.canal.take()));
        n.estado.cambiar(|i| {
            i.esperas.remove(&id);
        });
        match canal {
            Some(Some(c)) => {
                let cola = n.cola.clone();
                let soltar: Box<dyn FnOnce() + Send> = Box::new(move || {
                    cola.exec_async(move || {
                        let (central, aparato) = (central, aparato);
                        unsafe { central.0.cancelPeripheralConnection(&aparato.0) }
                    });
                });
                registrar_flujo(c, Some(soltar)).unwrap_or(0)
            }
            _ => {
                cancelar(&n, &aparato);
                apuntar_error(format!("no se pudo abrir L2CAP hacia {id} (psm {psm})"));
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
        let leido = leer(&f, tope);
        match leido {
            Ok(b) if !b.is_empty() => env.byte_array_from_slice(&b).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut()),
            Ok(_) => std::ptr::null_mut(),
            Err(e) => {
                apuntar_error(e);
                std::ptr::null_mut()
            }
        }
    })
}

fn leer(f: &Flujo, tope: usize) -> Result<Vec<u8>, String> {
    let _g = f.lectura.lock().unwrap_or_else(|e| e.into_inner());
    let entrada = &f.entrada.0;
    let mut b = vec![0u8; tope];
    let mut desde = Instant::now();
    loop {
        if f.cerrado.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        if roto(entrada.streamStatus()) {
            return Err(format!("el otro extremo cerró: {}", texto_error(entrada.streamError().as_deref())));
        }
        if entrada.hasBytesAvailable() {
            let ptr = NonNull::new(b.as_mut_ptr()).ok_or("búfer nulo")?;
            let r = unsafe { entrada.read_maxLength(ptr, tope) };
            if r <= 0 {
                if r < 0 {
                    return Err(format!("lectura fallida: {}", texto_error(entrada.streamError().as_deref())));
                }
                return Err("el otro extremo cerró".into());
            }
            b.truncate(r as usize);
            return Ok(b);
        }
        if desde.elapsed() > PLAZO_SILENCIO {
            return Err(format!("sin datos en {} s", PLAZO_SILENCIO.as_secs()));
        }
        // Un estado aún «abriéndose» no cuenta como silencio.
        if entrada.streamStatus() == NSStreamStatus::Opening {
            desde = Instant::now();
        }
        std::thread::sleep(PASO);
    }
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
        match escribir(&f, &datos) {
            Ok(()) => JNI_TRUE,
            Err(e) => {
                apuntar_error(e);
                JNI_FALSE
            }
        }
    })
}

fn escribir(f: &Flujo, datos: &[u8]) -> Result<(), String> {
    let _g = f.escritura.lock().unwrap_or_else(|e| e.into_inner());
    let salida = &f.salida.0;
    let mut escritos = 0usize;
    let mut desde = Instant::now();
    while escritos < datos.len() {
        if f.cerrado.load(Ordering::SeqCst) {
            return Err("canal cerrado".into());
        }
        if roto(salida.streamStatus()) {
            return Err(format!("no se pudo escribir: {}", texto_error(salida.streamError().as_deref())));
        }
        if salida.hasSpaceAvailable() {
            let resto = &datos[escritos..];
            let ptr = NonNull::new(resto.as_ptr() as *mut u8).ok_or("búfer nulo")?;
            let r = unsafe { salida.write_maxLength(ptr, resto.len()) };
            if r <= 0 {
                return Err(format!("no se pudo escribir: {}", texto_error(salida.streamError().as_deref())));
            }
            escritos += r as usize;
            desde = Instant::now();
            continue;
        }
        if desde.elapsed() > PLAZO_SILENCIO {
            return Err(format!("sin sitio en {} s", PLAZO_SILENCIO.as_secs()));
        }
        std::thread::sleep(PASO);
    }
    Ok(())
}

/// Cierra un canal: la lectura o escritura en curso lo ve en unos milisegundos
/// y devuelve; después se cierran los flujos y se suelta la conexión.
#[no_mangle]
pub extern "system" fn Java_es_secureaudit_p2pmsg_transport_BleNative_nativeCerrarFlujo(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) {
    seguro((), || {
        let Some(f) = flujos().lock().ok().and_then(|mut m| m.remove(&h)) else { return };
        f.cerrado.store(true, Ordering::SeqCst);
        let _ = std::thread::Builder::new().name("privchat-ble-cierre".into()).spawn(move || {
            seguro((), || {
                // Con los dos cerrojos: nadie está dentro de read/write al cerrar.
                let _l = f.lectura.lock().unwrap_or_else(|e| e.into_inner());
                let _e = f.escritura.lock().unwrap_or_else(|e| e.into_inner());
                f.entrada.0.close();
                f.salida.0.close();
                if let Some(soltar) = f.al_cerrar.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    soltar();
                }
            })
        });
    })
}

// ------------------------------------------------------------------ pruebas

#[cfg(test)]
mod pruebas {
    use super::*;

    fn anuncio_de_prueba(psm: u16) -> Vec<u8> {
        let mut d = psm.to_be_bytes().to_vec(); // big-endian, como AnuncioBle.datosFabricante
        d.extend((0u8..16).map(|i| i.wrapping_mul(17)));
        d
    }

    /// El anuncio sale como el del iPhone: el sello como UUID de 128 bits y el
    /// psm como uno de 16, en la forma de `AnuncioBle.uuidDelSello` /
    /// `uuid16DelPsm` (hexadecimal en mayúsculas), que es la que lee `deUuids`.
    #[test]
    fn el_anuncio_es_el_del_iphone() {
        let (sello, psm) = uuids_del_anuncio(&anuncio_de_prueba(0x0081)).unwrap();
        assert_eq!(sello, "00112233-4455-6677-8899-AABBCCDDEEFF");
        assert_eq!(psm, "0081");
        let (sello, psm) = uuids_del_anuncio(&anuncio_de_prueba(0x10F5)).unwrap();
        assert_eq!(sello.len(), 36);
        assert_eq!(psm, "10F5");
    }

    /// El sello se lee de vuelta tal cual (lo que hace `AnuncioBle.deUuids`
    /// quitando los guiones), y nunca se confunde con la base de Bluetooth que
    /// `deUuids` toma por un UUID de 16 bits.
    #[test]
    fn el_sello_del_uuid_vuelve_entero() {
        let d = anuncio_de_prueba(0x0081);
        let (sello, _) = uuids_del_anuncio(&d).unwrap();
        let de_vuelta: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&sello.replace('-', "")[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert_eq!(de_vuelta, d[2..]);
    }

    #[test]
    fn un_anuncio_de_otra_forma_no_sale() {
        assert_eq!(uuids_del_anuncio(&[]), None);
        assert_eq!(uuids_del_anuncio(&[0u8; 17]), None);
        assert_eq!(uuids_del_anuncio(&[0u8; 19]), None);
    }

    /// Los dos UUID caben en los 31 bytes de un anuncio LE: banderas (3) +
    /// lista de 128 bits (2 + 16) + lista de 16 bits (2 + 2) = 25.
    #[test]
    fn el_anuncio_cabe_en_31_bytes() {
        let (sello, psm) = uuids_del_anuncio(&anuncio_de_prueba(0x0081)).unwrap();
        let bytes = 3 + (2 + sello.replace('-', "").len() / 2) + (2 + psm.len() / 2);
        assert_eq!(bytes, 25);
        assert!(bytes <= 31);
    }

    /// CoreBluetooth deja el identificador de empresa (0xFFFF, little-endian)
    /// delante; a Kotlin sube solo `psm ‖ sello`, como en Linux.
    #[test]
    fn los_datos_de_fabricante_llegan_sin_la_empresa() {
        let d = anuncio_de_prueba(0x0081);
        let mut crudos = vec![0xFF, 0xFF];
        crudos.extend(&d);
        assert_eq!(datos_de_fabricante(&crudos), Some(d));
        // Otra empresa (Apple, 0x004C) no es «En persona».
        assert_eq!(datos_de_fabricante(&[0x4C, 0x00, 1, 2, 3]), None);
        assert_eq!(datos_de_fabricante(&[0xFF]), None);
    }

    #[test]
    fn solo_suben_los_que_pueden_ser_en_persona() {
        assert!(interesa(&Some(vec![1]), &[]));
        assert!(interesa(&None, &["0081".into(), "00112233-4455-6677-8899-AABBCCDDEEFF".into()]));
        assert!(!interesa(&None, &["180F".into()]));
        assert!(!interesa(&None, &[]));
    }

    #[test]
    fn el_adaptador_de_macos_es_uno_o_ninguno() {
        // Sin la clave del Info.plist o sin permiso: ninguno, y sin preguntar.
        assert_eq!(adaptador_mac(Permiso::SinDescripcion, Some(CBManagerState::PoweredOn), "", ""), None);
        assert_eq!(adaptador_mac(Permiso::Denegado, None, "", ""), None);
        // Sin decidir: se enseña y no se dice «apagado» (no se sabe hasta preguntar).
        let a = adaptador_mac(Permiso::SinDecidir, None, "", "").unwrap();
        assert!(a.encendido);
        assert_eq!((a.nombre.as_str(), a.direccion.as_str(), a.alias.as_str()), ("", "", ""));
        // Con permiso: según la radio.
        let a = adaptador_mac(Permiso::Permitido, Some(CBManagerState::PoweredOn), "Mac de Ana", "5c-1b-f4-91-65-58").unwrap();
        assert_eq!(a, InfoAdaptador { nombre: "".into(), direccion: "5C:1B:F4:91:65:58".into(), alias: "Mac de Ana".into(), encendido: true });
        assert!(!adaptador_mac(Permiso::Permitido, Some(CBManagerState::PoweredOff), "", "").unwrap().encendido);
        assert_eq!(adaptador_mac(Permiso::Permitido, Some(CBManagerState::Unsupported), "", ""), None);
        assert_eq!(adaptador_mac(Permiso::Permitido, Some(CBManagerState::Unauthorized), "", ""), None);
        assert_eq!(adaptador_mac(Permiso::Permitido, None, "", ""), None);
        assert_eq!(aplanar(&[a_de_prueba()]), vec!["", "5C:1B:F4:91:65:58", "Mac", "1"]);
    }

    fn a_de_prueba() -> InfoAdaptador {
        InfoAdaptador { nombre: "".into(), direccion: "5C:1B:F4:91:65:58".into(), alias: "Mac".into(), encendido: true }
    }

    /// El binario de pruebas no es un `.app` y no tiene Info.plist: la lista
    /// sale vacía y abrir falla con su motivo, **sin tocar CoreBluetooth** (que
    /// mataría el proceso por falta de `NSBluetoothAlwaysUsageDescription`).
    #[test]
    fn sin_info_plist_no_se_toca_corebluetooth() {
        assert!(!hay_descripcion());
        assert_eq!(permiso(), Permiso::SinDescripcion);
        assert!(adaptadores().is_empty());
        let e = abrir().err().unwrap();
        assert!(e.contains(CLAVE_PERMISO), "{e}");
    }

    /// Lo que ya decidió este Mac, sin preguntar (solo informa).
    #[test]
    fn la_autorizacion_se_lee_sin_preguntar() {
        let a = unsafe { CBManager::authorization_class() };
        println!("autorización de Bluetooth de este proceso: {a:?}");
    }
}
