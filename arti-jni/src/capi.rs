//! La hermana `extern "C"` de la frontera JNI (docs/diseno-multiplataforma.md
//! §4.3; docs/diseno-apple.md B1): las mismas nueve operaciones y los mismos
//! cuatro avisos hacia arriba (mas el GET por Tor de las teselas), pero con punteros y longitudes en vez de
//! `JNIEnv`, y punteros a funcion en vez de `ArtiCallback`. La consume
//! Kotlin/Native (iOS) por cinterop con `privchat_arti.h`.
//!
//! Reglas, las de siempre: solo cruzan bytes; el buffer de salida lo pone
//! quien llama y se devuelve lo escrito o un negativo; un identificador y
//! nunca un puntero; y `catch_jni` alrededor de todo, porque un panico no
//! puede cruzar a C. Lo que devuelve tamano variable (sondeo de canal, POST
//! por Tor) se deja en un **resultado numerado** que quien llama recoge con
//! `pa_resultado`, para no imponerle un tamano de antemano ni obligarle a
//! pasar otra funcion.

// Las pc_* de la caja cripto/ salen por ESTA biblioteca estatica: rustc solo
// exporta los `#[no_mangle]` de una dependencia si son alcanzables desde la
// raiz publica de la caja final, y esta reexportacion los hace alcanzables
// (sin ella, `nm` daba 0 simbolos pc_* y el enlace del framework fallaba).
pub use privchat_cripto::ffi::*;

// Lo mismo para Codec2 (docs/diseno-codec2-voip.md §2, §7): las
// `privchat_codec2_*` de la caja codec2-jni salen por ESTA biblioteca estática
// de iOS. Sin esta reexportación, `nm` no las vería y el cinterop fallaría.
pub use privchat_codec2::{
    privchat_codec2_codificar, privchat_codec2_descodificar, privchat_codec2_duracion_ms,
    privchat_codec2_free,
};

use std::collections::HashMap;
use std::ffi::c_void;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::{
    add_channel_service, catch_jni, channel_fetch, channel_renew, init_crypto_provider, init_logging, init_tracing,
    mata_transportes_huerfanos, node_ref, olvidar_nodo, registrar_nodo, send, start, tor_http_get, tor_http_post, Arranque,
    Callback, OpcionesGet, Retrollamada,
};

const ERR_ARGUMENTO: i32 = -1;
const ERR_CAPACIDAD: i32 = -2;
const ERR_FALLO: i32 = -3;

/// Los cuatro avisos hacia arriba, como punteros a funcion de C. `ctx` es lo
/// que Kotlin/Native quiera (un `StableRef` a su `ArtiCallback`) y se le
/// devuelve tal cual en cada llamada. Las dos peticiones escriben su respuesta
/// en `salida` (capacidad `cap`) y devuelven lo escrito, o un negativo para
/// «no contestes» (que cierra el flujo en silencio, como en JNI).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PaCallbacks {
    pub ctx: *mut c_void,
    pub on_status: Option<unsafe extern "C" fn(ctx: *mut c_void, texto: *const u8, n: usize)>,
    pub on_message: Option<unsafe extern "C" fn(ctx: *mut c_void, datos: *const u8, n: usize)>,
    pub on_channel_request: Option<
        unsafe extern "C" fn(ctx: *mut c_void, onion: *const u8, nonion: usize, peticion: *const u8, n: usize, salida: *mut u8, cap: usize) -> i32,
    >,
    pub on_invitation_request:
        Option<unsafe extern "C" fn(ctx: *mut c_void, peticion: *const u8, n: usize, salida: *mut u8, cap: usize) -> i32>,
}

/// Tope de una respuesta de Kotlin a una peticion de canal o de invitacion:
/// el mismo que el del cable (`MAX_MESSAGE_BYTES`).
const CAP_RESPUESTA: usize = crate::MAX_MESSAGE_BYTES as usize;

struct CallbackC(PaCallbacks);

// Los punteros a funcion de C no llevan estado y `ctx` lo maneja Kotlin desde
// cualquier hilo (un StableRef es valido en todos), asi que cruzar hilos es
// seguro; la struct solo es !Send por contener punteros crudos.
unsafe impl Send for CallbackC {}
unsafe impl Sync for CallbackC {}

impl CallbackC {
    fn responder(&self, f: impl FnOnce(*mut u8, usize) -> i32) -> Option<Vec<u8>> {
        let mut salida = vec![0u8; CAP_RESPUESTA];
        let n = f(salida.as_mut_ptr(), salida.len());
        if n < 0 || n as usize > salida.len() {
            return None;
        }
        salida.truncate(n as usize);
        Some(salida)
    }
}

impl Retrollamada for CallbackC {
    fn status(&self, text: &str) {
        if let Some(f) = self.0.on_status {
            unsafe { f(self.0.ctx, text.as_ptr(), text.len()) };
        }
    }

    fn message(&self, data: &[u8]) {
        if let Some(f) = self.0.on_message {
            unsafe { f(self.0.ctx, data.as_ptr(), data.len()) };
        }
    }

    fn channel_request(&self, onion: &str, data: &[u8]) -> Option<Vec<u8>> {
        let f = self.0.on_channel_request?;
        self.responder(|salida, cap| unsafe { f(self.0.ctx, onion.as_ptr(), onion.len(), data.as_ptr(), data.len(), salida, cap) })
    }

    fn invitation_request(&self, data: &[u8]) -> Option<Vec<u8>> {
        let f = self.0.on_invitation_request?;
        self.responder(|salida, cap| unsafe { f(self.0.ctx, data.as_ptr(), data.len(), salida, cap) })
    }
}

unsafe fn tramo<'a>(p: *const u8, n: usize) -> Option<&'a [u8]> {
    if p.is_null() && n > 0 {
        None
    } else if n == 0 {
        Some(&[])
    } else {
        Some(slice::from_raw_parts(p, n))
    }
}

unsafe fn texto<'a>(p: *const u8, n: usize) -> Option<&'a str> {
    std::str::from_utf8(tramo(p, n)?).ok()
}

unsafe fn volcar(datos: &[u8], salida: *mut u8, cap: usize) -> i32 {
    if salida.is_null() {
        return ERR_ARGUMENTO;
    }
    if datos.len() > cap {
        return ERR_CAPACIDAD;
    }
    std::ptr::copy_nonoverlapping(datos.as_ptr(), salida, datos.len());
    datos.len() as i32
}

// ---------------- Resultados de tamano variable ----------------

static SIGUIENTE_RESULTADO: AtomicU64 = AtomicU64::new(1);

fn resultados() -> &'static Mutex<HashMap<u64, Vec<u8>>> {
    static R: OnceLock<Mutex<HashMap<u64, Vec<u8>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn guardar_resultado(datos: Vec<u8>) -> u64 {
    let id = SIGUIENTE_RESULTADO.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut r) = resultados().lock() {
        r.insert(id, datos);
    }
    id
}

/// Cuanto mide el resultado `id` (negativo si no existe).
#[no_mangle]
pub extern "C" fn pa_resultado_tamano(id: u64) -> i32 {
    catch_jni(ERR_FALLO, || match resultados().lock() {
        Ok(r) => r.get(&id).map(|v| v.len() as i32).unwrap_or(ERR_ARGUMENTO),
        Err(_) => ERR_FALLO,
    })
}

/// Copia el resultado `id` en `salida` y lo olvida (tambien si no cabe: quien
/// llama ya sabia el tamano por `pa_resultado_tamano`).
#[no_mangle]
pub unsafe extern "C" fn pa_resultado(id: u64, salida: *mut u8, cap: usize) -> i32 {
    catch_jni(ERR_FALLO, || {
        let Ok(mut r) = resultados().lock() else { return ERR_FALLO };
        let Some(datos) = r.remove(&id) else { return ERR_ARGUMENTO };
        volcar(&datos, salida, cap)
    })
}

// ---------------- Las nueve operaciones ----------------

/// Arranca arti y publica el servicio onion de mensajeria. Devuelve el
/// identificador del nodo, o 0 si no pudo. Bloquea hasta el bootstrap, como
/// `nativeStart`. `pt_binary` existe por simetria con JNI; en iOS va vacio
/// (no se puede lanzar un proceso) y los transportes conectables no se declaran.
#[no_mangle]
pub unsafe extern "C" fn pa_start(
    state_dir: *const u8,
    nstate: usize,
    cache_dir: *const u8,
    ncache: usize,
    hs_seed: *const u8,
    log_filter: *const u8,
    nlog: usize,
    bridges: *const u8,
    nbridges: usize,
    pt_binary: *const u8,
    npt: usize,
    callbacks: PaCallbacks,
) -> u64 {
    let filtro = texto(log_filter, nlog).unwrap_or_default().to_string();
    init_logging(!filtro.is_empty());
    init_tracing(&filtro);
    init_crypto_provider();
    catch_jni(0, || {
        let (Some(sd), Some(cd), Some(seed), Some(br), Some(pt)) = (
            texto(state_dir, nstate),
            texto(cache_dir, ncache),
            tramo(hs_seed, 32),
            texto(bridges, nbridges),
            texto(pt_binary, npt),
        ) else {
            log::error!("pa_start: argumentos invalidos");
            return 0;
        };
        let Ok(seed) = <[u8; 32]>::try_from(seed) else { return 0 };
        // En `Zeroizing`: se borra al soltarse (lote de endurecimiento, punto 5).
        let seed = zeroize::Zeroizing::new(seed);
        let callback: Callback = std::sync::Arc::new(CallbackC(callbacks));
        match start(Arranque {
            state_dir: sd.to_string(),
            cache_dir: cd.to_string(),
            seed,
            bridges: br.to_string(),
            pt_binary: pt.to_string(),
            callback,
        }) {
            Ok(node) => registrar_nodo(node) as u64,
            Err(e) => {
                log::error!("No se pudo arrancar arti: {e:#}");
                0
            }
        }
    })
}

#[no_mangle]
pub extern "C" fn pa_bridges_in_use(h: u64) -> i32 {
    match node_ref(h as i64) {
        Some(node) => node.bridges_in_use as i32,
        None => 0,
    }
}

/// La direccion .onion de mensajeria, en `salida`.
#[no_mangle]
pub unsafe extern "C" fn pa_onion_address(h: u64, salida: *mut u8, cap: usize) -> i32 {
    catch_jni(ERR_FALLO, || match node_ref(h as i64) {
        Some(node) => volcar(node.onion_address.as_bytes(), salida, cap),
        None => ERR_ARGUMENTO,
    })
}

/// POST HTTP por Tor (moat). Devuelve el identificador del resultado (el
/// cuerpo, UTF-8) o un negativo.
#[no_mangle]
pub unsafe extern "C" fn pa_tor_http_post(
    h: u64,
    host: *const u8,
    nhost: usize,
    port: u16,
    use_tls: i32,
    path: *const u8,
    npath: usize,
    content_type: *const u8,
    nct: usize,
    body: *const u8,
    nbody: usize,
) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let (Some(host), Some(path), Some(ct), Some(body)) =
            (texto(host, nhost), texto(path, npath), texto(content_type, nct), texto(body, nbody))
        else {
            return ERR_ARGUMENTO as i64;
        };
        match tor_http_post(&node, host.to_string(), port, use_tls != 0, path.to_string(), ct.to_string(), body.to_string()) {
            Ok(cuerpo) => guardar_resultado(cuerpo.into_bytes()) as i64,
            Err(e) => {
                log::warn!("Fetch de puentes por Tor fallido: {e:#}");
                ERR_FALLO as i64
            }
        }
    })
}

/// GET HTTP por Tor (las teselas del mapa en linea, docs/diseno-lugar-en-mapa.md
/// §7.2). Devuelve el identificador del resultado (`[codigo u16 BE] ++ cuerpo`)
/// o un negativo. `tope` y `plazo_ms` se recortan a 1 MiB y 60 s (0 = el maximo).
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn pa_tor_http_get(
    h: u64,
    host: *const u8,
    nhost: usize,
    port: u16,
    use_tls: i32,
    path: *const u8,
    npath: usize,
    accept: *const u8,
    naccept: usize,
    user_agent: *const u8,
    nua: usize,
    tope: u32,
    plazo_ms: u32,
) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let (Some(host), Some(path), Some(accept), Some(ua)) =
            (texto(host, nhost), texto(path, npath), texto(accept, naccept), texto(user_agent, nua))
        else {
            return ERR_ARGUMENTO as i64;
        };
        let Ok(op) = OpcionesGet::nuevas(accept.to_string(), ua.to_string(), tope as u64, plazo_ms as u64) else {
            return ERR_ARGUMENTO as i64;
        };
        match tor_http_get(&node, host.to_string(), port, use_tls != 0, path.to_string(), &op) {
            Ok(bytes) => guardar_resultado(bytes) as i64,
            Err(e) => {
                log::warn!("GET por Tor fallido: {}", e.root_cause());
                ERR_FALLO as i64
            }
        }
    })
}

/// Envia un mensaje a un .onion. 1 enviado, 0 no.
#[no_mangle]
pub unsafe extern "C" fn pa_send(h: u64, address: *const u8, naddr: usize, data: *const u8, ndata: usize) -> i32 {
    let Some(node) = node_ref(h as i64) else { return 0 };
    catch_jni(0, || {
        let (Some(addr), Some(datos)) = (texto(address, naddr), tramo(data, ndata)) else { return 0 };
        match send(&node, addr.to_string(), datos.to_vec()) {
            Ok(()) => 1,
            Err(e) => {
                log::warn!("Envio fallido: {e:#}");
                0
            }
        }
    })
}

/// Publica un servicio onion de canal con su semilla (32 B); la direccion en `salida`.
#[no_mangle]
pub unsafe extern "C" fn pa_add_channel_service(h: u64, seed: *const u8, nseed: usize, salida: *mut u8, cap: usize) -> i32 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO };
    catch_jni(ERR_FALLO, || {
        let Some(s) = tramo(seed, nseed) else { return ERR_ARGUMENTO };
        match add_channel_service(&node, s) {
            Ok(direccion) => volcar(direccion.as_bytes(), salida, cap),
            Err(e) => {
                log::warn!("No se pudo publicar el servicio de canal: {e:#}");
                ERR_FALLO
            }
        }
    })
}

/// Despublica un servicio de canal. 1 si estaba.
#[no_mangle]
pub unsafe extern "C" fn pa_remove_channel_service(h: u64, onion: *const u8, nonion: usize) -> i32 {
    let Some(node) = node_ref(h as i64) else { return 0 };
    catch_jni(0, || {
        let Some(direccion) = texto(onion, nonion) else { return 0 };
        let quitado = node.canales.lock().unwrap_or_else(|e| e.into_inner()).remove(direccion).is_some();
        if quitado { 1 } else { 0 }
    })
}

/// Sondea un canal. Devuelve el identificador del resultado (la respuesta) o un negativo.
#[no_mangle]
pub unsafe extern "C" fn pa_channel_fetch(h: u64, onion: *const u8, nonion: usize, request: *const u8, nreq: usize) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let (Some(direccion), Some(peticion)) = (texto(onion, nonion), tramo(request, nreq)) else {
            return ERR_ARGUMENTO as i64;
        };
        match channel_fetch(&node, direccion, peticion) {
            Ok(respuesta) => guardar_resultado(respuesta) as i64,
            Err(e) => {
                log::info!("Sondeo de canal fallido: {e:#}");
                ERR_FALLO as i64
            }
        }
    })
}

/// Pide otro circuito con un canal o un directo (O286; ver `channel_renew`). 1 si entro y es ya el del destino.
/// Bloquea lo que tarde el encuentro.
#[no_mangle]
pub unsafe extern "C" fn pa_channel_renew(h: u64, onion: *const u8, nonion: usize) -> i32 {
    let Some(node) = node_ref(h as i64) else { return 0 };
    catch_jni(0, || {
        let Some(direccion) = texto(onion, nonion) else { return 0 };
        if channel_renew(&node, direccion) { 1 } else { 0 }
    })
}

/// Para el nodo. Como en JNI: lo saca del registro y suelta el Arc fuera del
/// cerrojo; si hay una llamada dentro, el nodo vive hasta que termine.
#[no_mangle]
pub extern "C" fn pa_stop(h: u64) {
    if h == 0 {
        return;
    }
    catch_jni((), || {
        // Ninguna llamada sobrevive a su Tor (docs/diseno-videollamadas.md §15.4).
        crate::llamada::cerrar_todas();
        drop(olvidar_nodo(h as i64));
        mata_transportes_huerfanos();
    });
}

// ---------------- Llamadas (docs/diseno-videollamadas.md §15.4) ----------------
//
// Las mismas siete operaciones que la frontera JNI, con el patrón de esta
// frontera: identificadores enteros, punteros con longitud, negativos de error.

/// Quien llama: publica el onion de la llamada con `semilla` (32 B). Devuelve el identificador o un negativo.
#[no_mangle]
pub unsafe extern "C" fn pa_llamada_publicar(h: u64, semilla: *const u8, nsemilla: usize) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let Some(s) = tramo(semilla, nsemilla) else { return ERR_ARGUMENTO as i64 };
        match crate::llamada::publicar(&node, s) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo publicar el onion de la llamada: {e:#}");
                ERR_FALLO as i64
            }
        }
    })
}

/// El onion de sala de un participante: como `pa_llamada_publicar`, pero atiende hasta `max_caminos` caminos.
#[no_mangle]
pub unsafe extern "C" fn pa_llamada_publicar_sala(h: u64, semilla: *const u8, nsemilla: usize, max_caminos: i32) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let Some(s) = tramo(semilla, nsemilla) else { return ERR_ARGUMENTO as i64 };
        match crate::llamada::publicar_sala(&node, s, max_caminos.max(0) as usize) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo publicar el onion de la sala: {e:#}");
                ERR_FALLO as i64
            }
        }
    })
}

/// La dirección del onion de una llamada publicada (sin «.onion»), volcada en `salida`.
#[no_mangle]
pub unsafe extern "C" fn pa_llamada_onion(llamada: i64, salida: *mut u8, cap: usize) -> i32 {
    catch_jni(ERR_FALLO, || {
        let Some(ll) = crate::llamada::llamada_ref(llamada) else { return ERR_ARGUMENTO };
        let Some(o) = ll.onion() else { return ERR_FALLO };
        volcar(o.trim_end_matches(".onion").as_bytes(), salida, cap)
    })
}

/// Quien contesta: abre `caminos` (1 o 2) caminos aislados. Devuelve el identificador o un negativo.
#[no_mangle]
pub unsafe extern "C" fn pa_llamada_conectar(h: u64, onion: *const u8, nonion: usize, caminos: i32) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let Some(o) = texto(onion, nonion) else { return ERR_ARGUMENTO as i64 };
        match crate::llamada::conectar(&node, o, caminos.clamp(1, 2) as u8) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("No se pudo conectar la llamada: {e:#}");
                ERR_FALLO as i64
            }
        }
    })
}

/// Manda por el camino `camino`, o por todos los confirmados si es negativo. 1 si salió por alguno.
#[no_mangle]
pub unsafe extern "C" fn pa_llamada_enviar(llamada: i64, camino: i32, datos: *const u8, ndatos: usize) -> i32 {
    catch_jni(0, || {
        let Some(ll) = crate::llamada::llamada_ref(llamada) else { return 0 };
        let Some(d) = tramo(datos, ndatos) else { return 0 };
        if ll.enviar(camino, d) { 1 } else { 0 }
    })
}

/// Desde ahora `camino` recibe todo lo que se difunde.
#[no_mangle]
pub extern "C" fn pa_llamada_confirmar(llamada: i64, camino: i32) {
    catch_jni((), || {
        if let Some(ll) = crate::llamada::llamada_ref(llamada) {
            ll.confirmar(camino);
        }
    })
}

/// El siguiente evento (`tipo | camino | datos`) como resultado guardado (se
/// recoge con `pa_resultado`); 0 si no hubo en `plazo_ms`; negativo si error.
#[no_mangle]
pub extern "C" fn pa_llamada_recibir(h: u64, llamada: i64, plazo_ms: i32) -> i64 {
    let Some(node) = node_ref(h as i64) else { return ERR_ARGUMENTO as i64 };
    catch_jni(ERR_FALLO as i64, || {
        let Some(ll) = crate::llamada::llamada_ref(llamada) else { return ERR_ARGUMENTO as i64 };
        let plazo = std::time::Duration::from_millis(plazo_ms.clamp(0, 5_000) as u64);
        match ll.recibir(&node, plazo) {
            Some(ev) => guardar_resultado(ev) as i64,
            None => 0,
        }
    })
}

/// Cuelga: retira el onion, corta los caminos y olvida la llamada.
#[no_mangle]
pub extern "C" fn pa_llamada_cerrar(llamada: i64) {
    catch_jni((), || crate::llamada::cerrar(llamada))
}

// ---------------- H.264 del sistema para el iPhone (docs/diseno-videollamadas.md §15.7) ----------------
//
// VideoToolbox, el mismo código que la cámara del escritorio de macOS
// (camara-jni/src/h264_vt.rs, incluido tal cual: así el SPS reescrito y la
// traducción AVCC↔Annex-B son los ya probados en el cruce con Windows y Linux).
// Va aquí porque en iOS se enlaza UNA sola biblioteca de Rust. Las salidas,
// como las del escritorio: `clave(1) | Annex-B` y `ancho(4) | alto(4) | RGBA`,
// recogidas con `pa_resultado`.

#[cfg(target_os = "ios")]
#[path = "../../camara-jni/src/h264_vt.rs"]
mod h264_vt;

#[cfg(target_os = "ios")]
enum CodecH264 {
    Cod(h264_vt::Codificador),
    Dec(h264_vt::Decodificador),
}

#[cfg(target_os = "ios")]
fn codecs_h264() -> &'static Mutex<HashMap<i64, std::sync::Arc<Mutex<CodecH264>>>> {
    static C: OnceLock<Mutex<HashMap<i64, std::sync::Arc<Mutex<CodecH264>>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "ios")]
fn guardar_codec_h264(c: CodecH264) -> i64 {
    static SIGUIENTE: AtomicU64 = AtomicU64::new(1);
    let id = SIGUIENTE.fetch_add(1, Ordering::Relaxed) as i64;
    if let Ok(mut m) = codecs_h264().lock() {
        m.insert(id, std::sync::Arc::new(Mutex::new(c)));
    }
    id
}

#[cfg(target_os = "ios")]
fn codec_h264(h: i64) -> Option<std::sync::Arc<Mutex<CodecH264>>> {
    codecs_h264().lock().ok()?.get(&h).cloned()
}

/// Codificador H.264 (NV12 de ancho×alto a fps y tasa bit/s). 0 si no hay.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn pa_h264_codificador(ancho: i32, alto: i32, fps: i32, tasa: i32) -> i64 {
    catch_jni(0, || match h264_vt::Codificador::nuevo(ancho.max(16) as u32, alto.max(16) as u32, fps.max(1) as u32, tasa.max(10_000) as u32) {
        Ok(c) => guardar_codec_h264(CodecH264::Cod(c)),
        Err(e) => {
            log::warn!("Sin codificador H.264: {e}");
            0
        }
    })
}

/// Un fotograma NV12 → resultado `clave(1) | Annex-B`; 0 si aún no sale nada; negativo si error.
#[cfg(target_os = "ios")]
#[no_mangle]
pub unsafe extern "C" fn pa_h264_codificar(h: i64, nv12: *const u8, n: usize, forzar_clave: i32) -> i64 {
    catch_jni(ERR_FALLO as i64, || {
        let (Some(c), Some(d)) = (codec_h264(h), tramo(nv12, n)) else { return ERR_ARGUMENTO as i64 };
        let Ok(mut c) = c.lock() else { return ERR_FALLO as i64 };
        let CodecH264::Cod(cod) = &mut *c else { return ERR_ARGUMENTO as i64 };
        match cod.codificar(d, forzar_clave != 0) {
            Ok(salida) if !salida.is_empty() => {
                let mut v = vec![0u8];
                for (datos, clave) in salida {
                    v[0] |= clave as u8;
                    v.extend_from_slice(&datos);
                }
                guardar_resultado(v) as i64
            }
            Ok(_) => 0,
            Err(_) => ERR_FALLO as i64,
        }
    })
}

/// Decodificador H.264. 0 si no hay.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn pa_h264_decodificador() -> i64 {
    catch_jni(0, || match h264_vt::Decodificador::nuevo() {
        Ok(d) => guardar_codec_h264(CodecH264::Dec(d)),
        Err(_) => 0,
    })
}

/// Un fotograma H.264 → resultado `ancho(4) | alto(4) | RGBA`; 0 si no sale imagen; negativo si error.
#[cfg(target_os = "ios")]
#[no_mangle]
pub unsafe extern "C" fn pa_h264_decodificar(h: i64, datos: *const u8, n: usize) -> i64 {
    catch_jni(ERR_FALLO as i64, || {
        let (Some(c), Some(d)) = (codec_h264(h), tramo(datos, n)) else { return ERR_ARGUMENTO as i64 };
        let Ok(mut c) = c.lock() else { return ERR_FALLO as i64 };
        let CodecH264::Dec(dec) = &mut *c else { return ERR_ARGUMENTO as i64 };
        match dec.decodificar(d) {
            Ok(Some((w, alto, rgba))) => {
                let mut v = Vec::with_capacity(8 + rgba.len());
                v.extend_from_slice(&w.to_be_bytes());
                v.extend_from_slice(&alto.to_be_bytes());
                v.extend_from_slice(&rgba);
                guardar_resultado(v) as i64
            }
            Ok(None) => 0,
            Err(_) => ERR_FALLO as i64,
        }
    })
}

/// Suelta un codificador o decodificador.
#[cfg(target_os = "ios")]
#[no_mangle]
pub extern "C" fn pa_h264_cerrar(h: i64) {
    catch_jni((), || {
        if let Ok(mut m) = codecs_h264().lock() {
            m.remove(&h);
        }
    })
}
