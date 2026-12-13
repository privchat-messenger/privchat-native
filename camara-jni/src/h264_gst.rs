//! H.264 del sistema para las videollamadas del escritorio en Linux
//! (docs/diseno-videollamadas.md §15.7): el GStreamer de la distribución,
//! **cargado al vuelo** (`dlopen`) y no enlazado. Así:
//!
//! - quien no tiene GStreamer, o lo tiene sin H.264, sigue abriendo la cámara
//!   (esta misma biblioteca) y llama solo con voz, como hasta ahora;
//! - no se lleva un códec propio: el H.264 es el que el usuario ya tiene en su
//!   sistema (x264, OpenH264, libav o el de la tarjeta por VA-API), igual que
//!   en Windows se usa el de Media Foundation. La licencia es la suya.
//!
//! La API de GStreamer 1.x es estable (ABI congelada desde 2012), por eso se
//! puede llamar por punteros sin cabeceras. Se usan solo funciones del núcleo
//! (`libgstreamer-1.0`) y de `appsrc`/`appsink` (`libgstapp-1.0`).
//!
//! Lo que entra y sale es lo mismo que en Windows (`h264.rs`): NV12 a 320×240
//! hacia H.264 Baseline en Annex-B con el SPS/PPS delante de cada fotograma
//! clave, y H.264 hacia RGBA para pintarlo.

#![cfg(target_os = "linux")]

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::sync::OnceLock;

use libloading::Library;

type P = *mut c_void;
pub type Result<T> = std::result::Result<T, String>;

/// `GstMapInfo` (gst/gstmemory.h), tal cual.
#[repr(C)]
struct MapInfo {
    memory: P,
    flags: c_int,
    data: *mut u8,
    size: usize,
    maxsize: usize,
    user_data: [P; 4],
    reservado: [P; 4],
}

const ESTADO_NULL: c_int = 1;
const ESTADO_PLAYING: c_int = 4;
const CAMBIO_FALLIDO: c_int = 0;
const MAPA_LECTURA: c_int = 1;
const MENSAJE_ERROR: c_int = 1 << 1;
const SIN_TIEMPO: u64 = u64::MAX;
const MS: u64 = 1_000_000;

struct Gst {
    _nucleo: Library,
    _app: Library,
    _video: Library,
    parse_launch: unsafe extern "C" fn(*const c_char, *mut P) -> P,
    error_free: unsafe extern "C" fn(P),
    object_ref_sink: unsafe extern "C" fn(P) -> P,
    object_unref: unsafe extern "C" fn(P),
    mini_object_unref: unsafe extern "C" fn(P),
    bin_get_by_name: unsafe extern "C" fn(P, *const c_char) -> P,
    element_set_state: unsafe extern "C" fn(P, c_int) -> c_int,
    element_get_bus: unsafe extern "C" fn(P) -> P,
    element_send_event: unsafe extern "C" fn(P, P) -> c_int,
    element_factory_find: unsafe extern "C" fn(*const c_char) -> P,
    bus_pop_filtered: unsafe extern "C" fn(P, c_int) -> P,
    buffer_new_allocate: unsafe extern "C" fn(P, usize, P) -> P,
    buffer_fill: unsafe extern "C" fn(P, usize, *const c_void, usize) -> usize,
    buffer_map: unsafe extern "C" fn(P, *mut MapInfo, c_int) -> c_int,
    buffer_unmap: unsafe extern "C" fn(P, *mut MapInfo),
    sample_get_buffer: unsafe extern "C" fn(P) -> P,
    sample_get_caps: unsafe extern "C" fn(P) -> P,
    caps_get_structure: unsafe extern "C" fn(P, c_uint) -> P,
    structure_get_int: unsafe extern "C" fn(P, *const c_char, *mut c_int) -> c_int,
    /// El evento «quiero un clave» lo fabrica libgstvideo (el número de tipo
    /// de un evento propio no se adivina: con uno equivocado el codificador lo
    /// ve como «unknown event» y no hace nada; comprobado el 08-11).
    video_event_new_upstream_force_key_unit: unsafe extern "C" fn(u64, c_int, c_uint) -> P,
    app_src_push_buffer: unsafe extern "C" fn(P, P) -> c_int,
    app_sink_try_pull_sample: unsafe extern "C" fn(P, u64) -> P,
    // El reproductor de vídeos (L46 del Live, más abajo).
    app_sink_try_pull_preroll: unsafe extern "C" fn(P, u64) -> P,
    object_get: unsafe extern "C" fn(P, *const c_char, ...),
    element_query_position: unsafe extern "C" fn(P, c_int, *mut i64) -> c_int,
    element_query_duration: unsafe extern "C" fn(P, c_int, *mut i64) -> c_int,
    element_seek_simple: unsafe extern "C" fn(P, c_int, c_int, i64) -> c_int,
    message_parse_error: unsafe extern "C" fn(P, *mut P, *mut *mut c_char),
    g_free: unsafe extern "C" fn(P),
}

// Los punteros a funciones de una biblioteca que no se descarga nunca.
unsafe impl Send for Gst {}
unsafe impl Sync for Gst {}

static GST: OnceLock<std::result::Result<Gst, String>> = OnceLock::new();

fn gst() -> Result<&'static Gst> {
    GST.get_or_init(|| unsafe { cargar() }).as_ref().map_err(|e| e.clone())
}

unsafe fn cargar() -> Result<Gst> {
    let nucleo = Library::new("libgstreamer-1.0.so.0").map_err(|e| format!("sin GStreamer: {e}"))?;
    let app = Library::new("libgstapp-1.0.so.0").map_err(|e| format!("sin appsrc/appsink de GStreamer: {e}"))?;
    let video = Library::new("libgstvideo-1.0.so.0").map_err(|e| format!("sin libgstvideo: {e}"))?;
    macro_rules! f {
        ($lib:expr, $nombre:literal) => {
            *$lib
                .get(concat!($nombre, "\0").as_bytes())
                .map_err(|e| format!("GStreamer sin {}: {e}", $nombre))?
        };
    }
    let init_check: unsafe extern "C" fn(*mut c_int, *mut c_void, *mut P) -> c_int = f!(nucleo, "gst_init_check");
    let g = Gst {
        parse_launch: f!(nucleo, "gst_parse_launch"),
        // De GLib, que GStreamer ya trae cargada: dlsym busca también en sus dependencias.
        error_free: f!(nucleo, "g_error_free"),
        object_ref_sink: f!(nucleo, "gst_object_ref_sink"),
        object_unref: f!(nucleo, "gst_object_unref"),
        mini_object_unref: f!(nucleo, "gst_mini_object_unref"),
        bin_get_by_name: f!(nucleo, "gst_bin_get_by_name"),
        element_set_state: f!(nucleo, "gst_element_set_state"),
        element_get_bus: f!(nucleo, "gst_element_get_bus"),
        element_send_event: f!(nucleo, "gst_element_send_event"),
        element_factory_find: f!(nucleo, "gst_element_factory_find"),
        bus_pop_filtered: f!(nucleo, "gst_bus_pop_filtered"),
        buffer_new_allocate: f!(nucleo, "gst_buffer_new_allocate"),
        buffer_fill: f!(nucleo, "gst_buffer_fill"),
        buffer_map: f!(nucleo, "gst_buffer_map"),
        buffer_unmap: f!(nucleo, "gst_buffer_unmap"),
        sample_get_buffer: f!(nucleo, "gst_sample_get_buffer"),
        sample_get_caps: f!(nucleo, "gst_sample_get_caps"),
        caps_get_structure: f!(nucleo, "gst_caps_get_structure"),
        structure_get_int: f!(nucleo, "gst_structure_get_int"),
        video_event_new_upstream_force_key_unit: f!(video, "gst_video_event_new_upstream_force_key_unit"),
        app_src_push_buffer: f!(app, "gst_app_src_push_buffer"),
        app_sink_try_pull_sample: f!(app, "gst_app_sink_try_pull_sample"),
        app_sink_try_pull_preroll: f!(app, "gst_app_sink_try_pull_preroll"),
        // De GObject y GLib, como g_error_free.
        object_get: f!(nucleo, "g_object_get"),
        element_query_position: f!(nucleo, "gst_element_query_position"),
        element_query_duration: f!(nucleo, "gst_element_query_duration"),
        element_seek_simple: f!(nucleo, "gst_element_seek_simple"),
        message_parse_error: f!(nucleo, "gst_message_parse_error"),
        g_free: f!(nucleo, "g_free"),
        _nucleo: nucleo,
        _app: app,
        _video: video,
    };
    let mut err: P = std::ptr::null_mut();
    if init_check(std::ptr::null_mut(), std::ptr::null_mut(), &mut err) == 0 {
        let m = mensaje_error(err);
        if !err.is_null() {
            (g.error_free)(err);
        }
        return Err(format!("GStreamer no arranca: {m}"));
    }
    Ok(g)
}

/// El texto de un `GError` (`{ dominio u32, código i32, mensaje char* }`).
unsafe fn mensaje_error(err: P) -> String {
    if err.is_null() {
        return "?".into();
    }
    #[repr(C)]
    struct GError {
        dominio: u32,
        codigo: c_int,
        mensaje: *const c_char,
    }
    let e = &*(err as *const GError);
    if e.mensaje.is_null() {
        "?".into()
    } else {
        CStr::from_ptr(e.mensaje).to_string_lossy().into_owned()
    }
}

/// Si el sistema tiene el elemento (sin crearlo).
fn hay(g: &Gst, elemento: &str) -> bool {
    let Ok(n) = CString::new(elemento) else { return false };
    unsafe {
        let f = (g.element_factory_find)(n.as_ptr());
        if f.is_null() {
            false
        } else {
            (g.object_unref)(f);
            true
        }
    }
}

/// Una tubería `appsrc name=s ! … ! appsink name=k`, con su elemento `e` (el códec).
struct Tuberia {
    g: &'static Gst,
    tuberia: P,
    fuente: P,
    sumidero: P,
    codec: P,
    bus: P,
}

unsafe impl Send for Tuberia {}

impl Tuberia {
    fn nueva(g: &'static Gst, descripcion: &str) -> Result<Tuberia> {
        let d = CString::new(descripcion).map_err(|e| e.to_string())?;
        unsafe {
            let mut err: P = std::ptr::null_mut();
            let t = (g.parse_launch)(d.as_ptr(), &mut err);
            if !err.is_null() {
                // Con un error recuperable (una propiedad que esta versión no
                // tiene) GStreamer devuelve igualmente la tubería: no se usa.
                let m = mensaje_error(err);
                (g.error_free)(err);
                if !t.is_null() {
                    (g.object_ref_sink)(t);
                    (g.object_unref)(t);
                }
                return Err(m);
            }
            if t.is_null() {
                return Err("tubería vacía".into());
            }
            (g.object_ref_sink)(t);
            let por_nombre = |n: &CStr| (g.bin_get_by_name)(t, n.as_ptr());
            let mut tub = Tuberia {
                g,
                tuberia: t,
                fuente: por_nombre(c"s"),
                sumidero: por_nombre(c"k"),
                codec: por_nombre(c"e"),
                bus: (g.element_get_bus)(t),
            };
            if tub.fuente.is_null() || tub.sumidero.is_null() || tub.bus.is_null() {
                return Err("tubería sin appsrc/appsink".into());
            }
            if (g.element_set_state)(t, ESTADO_PLAYING) == CAMBIO_FALLIDO {
                tub.error()?;
                return Err("la tubería no arranca".into());
            }
            tub.error()?;
            Ok(tub)
        }
    }

    /// El primer error que haya dejado la tubería en su bus, si lo hay.
    fn error(&mut self) -> Result<()> {
        unsafe {
            let m = (self.g.bus_pop_filtered)(self.bus, MENSAJE_ERROR);
            if m.is_null() {
                Ok(())
            } else {
                (self.g.mini_object_unref)(m);
                Err("error en la tubería de GStreamer".into())
            }
        }
    }

    fn empujar(&mut self, datos: &[u8]) -> Result<()> {
        unsafe {
            let b = (self.g.buffer_new_allocate)(std::ptr::null_mut(), datos.len(), std::ptr::null_mut());
            if b.is_null() {
                return Err("sin memoria para el búfer".into());
            }
            (self.g.buffer_fill)(b, 0, datos.as_ptr() as *const c_void, datos.len());
            // push_buffer se queda con el búfer, salga bien o mal.
            let r = (self.g.app_src_push_buffer)(self.fuente, b);
            if r < 0 {
                return Err(format!("appsrc rechaza el búfer ({r})"));
            }
        }
        self.error()
    }

    /// Una muestra del appsink: (bytes, ancho, alto). `None` si no hay en [espera_ms].
    fn sacar(&mut self, espera_ms: u64, con_tamano: bool) -> Option<(Vec<u8>, i32, i32)> {
        unsafe {
            let s = (self.g.app_sink_try_pull_sample)(self.sumidero, espera_ms * MS);
            if s.is_null() {
                return None;
            }
            let mut ancho = 0;
            let mut alto = 0;
            if con_tamano {
                let caps = (self.g.sample_get_caps)(s);
                if !caps.is_null() {
                    let st = (self.g.caps_get_structure)(caps, 0);
                    if !st.is_null() {
                        (self.g.structure_get_int)(st, c"width".as_ptr(), &mut ancho);
                        (self.g.structure_get_int)(st, c"height".as_ptr(), &mut alto);
                    }
                }
            }
            let b = (self.g.sample_get_buffer)(s);
            let mut datos = Vec::new();
            if !b.is_null() {
                let mut m: MapInfo = std::mem::zeroed();
                if (self.g.buffer_map)(b, &mut m, MAPA_LECTURA) != 0 {
                    if !m.data.is_null() {
                        datos.extend_from_slice(std::slice::from_raw_parts(m.data, m.size));
                    }
                    (self.g.buffer_unmap)(b, &mut m);
                }
            }
            (self.g.mini_object_unref)(s);
            Some((datos, ancho, alto))
        }
    }

    /// Pide al codificador un fotograma clave con SPS/PPS (`GstForceKeyUnit`).
    fn pedir_clave(&mut self) {
        if self.codec.is_null() {
            return;
        }
        unsafe {
            let ev = (self.g.video_event_new_upstream_force_key_unit)(SIN_TIEMPO, 1, 0);
            if !ev.is_null() {
                // send_event se queda con el evento.
                (self.g.element_send_event)(self.codec, ev);
            }
        }
    }
}

impl Drop for Tuberia {
    fn drop(&mut self) {
        unsafe {
            (self.g.element_set_state)(self.tuberia, ESTADO_NULL);
            for p in [self.fuente, self.sumidero, self.codec, self.bus, self.tuberia] {
                if !p.is_null() {
                    (self.g.object_unref)(p);
                }
            }
        }
    }
}

// ---------------- Unidades NAL ----------------

/// (inicio del prefijo, inicio de la carga) de cada NAL de un Annex-B.
fn nals(d: &[u8]) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            let ini = if i > 0 && d[i - 1] == 0 { i - 1 } else { i };
            v.push((ini, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    v
}

/// Lo que sale del codificador, listo para el otro: sin delimitadores (9) ni
/// SEI (6) —el de x264 lleva su versión y opciones, cientos de bytes que no
/// hacen falta—, y con el SPS/PPS delante de cada clave aunque el codificador
/// no lo repita. Devuelve (datos, es_clave).
fn preparar_salida(d: &[u8], sps_pps: &mut Vec<u8>) -> (Vec<u8>, bool) {
    let pos = nals(d);
    let mut cuerpo = Vec::with_capacity(d.len());
    let mut cabecera = Vec::new();
    let mut clave = false;
    for (k, &(ini, carga)) in pos.iter().enumerate() {
        let fin = pos.get(k + 1).map(|p| p.0).unwrap_or(d.len());
        if carga >= fin {
            continue;
        }
        let tipo = d[carga] & 0x1f;
        let nal = &d[ini..fin];
        match tipo {
            6 | 9 => {}
            7 | 8 => cabecera.extend_from_slice(nal),
            5 => {
                clave = true;
                cuerpo.extend_from_slice(nal);
            }
            _ => cuerpo.extend_from_slice(nal),
        }
    }
    if !cabecera.is_empty() {
        *sps_pps = cabecera.clone();
    }
    let mut salida = Vec::with_capacity(sps_pps.len() + cuerpo.len());
    if clave {
        salida.extend_from_slice(if cabecera.is_empty() { sps_pps } else { &cabecera });
    }
    salida.extend_from_slice(&cuerpo);
    (salida, clave)
}

// ---------------- Codificador ----------------

/// Los codificadores que se prueban, por orden. Todos salen en Annex-B, un
/// fotograma por búfer, sin fotogramas B y con un clave cada dos segundos.
fn candidatos_codificador(fps: u32, tasa: u32) -> Vec<(&'static str, String)> {
    let kbps = (tasa / 1000).max(10);
    let gop = fps * 2;
    let caps = "video/x-h264,stream-format=byte-stream,alignment=au";
    vec![
        (
            "x264enc",
            format!(
                "x264enc name=e tune=zerolatency speed-preset=ultrafast bitrate={kbps} vbv-buf-capacity=500 \
                 key-int-max={gop} bframes=0 byte-stream=true ! {caps},profile=constrained-baseline"
            ),
        ),
        (
            "openh264enc",
            format!(
                "openh264enc name=e bitrate={tasa} gop-size={gop} rate-control=bitrate complexity=low \
                 usage-type=camera ! {caps}"
            ),
        ),
        ("vah264enc", format!("vah264enc name=e bitrate={kbps} key-int-max={gop} b-frames=0 rate-control=cbr ! {caps}")),
        (
            "vaapih264enc",
            format!("vaapih264enc name=e bitrate={kbps} keyframe-period={gop} max-bframes=0 rate-control=cbr ! {caps}"),
        ),
    ]
}

pub struct Codificador {
    t: Tuberia,
    ancho: u32,
    alto: u32,
    sps_pps: Vec<u8>,
    primero: bool,
}

impl Codificador {
    pub fn nuevo(ancho: u32, alto: u32, fps: u32, tasa: u32) -> Result<Codificador> {
        let g = gst()?;
        let mut motivos = Vec::new();
        for (nombre, enc) in candidatos_codificador(fps, tasa) {
            if !hay(g, nombre) {
                continue;
            }
            let d = format!(
                "appsrc name=s is-live=true do-timestamp=true format=time block=false \
                 caps=video/x-raw,format=NV12,width={ancho},height={alto},framerate={fps}/1 \
                 ! videoconvert ! {enc} ! appsink name=k sync=false max-buffers=8 drop=false"
            );
            match Tuberia::nueva(g, &d) {
                Ok(t) => {
                    let mut c = Codificador { t, ancho, alto, sps_pps: Vec::new(), primero: true };
                    // Un codificador de tarjeta puede estar registrado y no
                    // funcionar (sin controlador, en una máquina virtual): se
                    // prueba con unos fotogramas grises antes de darlo por bueno.
                    match c.probar() {
                        Ok(()) => return Ok(c),
                        Err(e) => motivos.push(format!("{nombre}: {e}")),
                    }
                }
                Err(e) => motivos.push(format!("{nombre}: {e}")),
            }
        }
        if motivos.is_empty() {
            Err("el GStreamer del sistema no tiene codificador H.264".into())
        } else {
            Err(motivos.join("; "))
        }
    }

    fn probar(&mut self) -> Result<()> {
        let gris = vec![128u8; (self.ancho * self.alto * 3 / 2) as usize];
        for _ in 0..10 {
            self.t.empujar(&gris)?;
            if self.t.sacar(150, false).is_some() {
                // Lo que quede de la prueba se tira; el primer fotograma de
                // verdad saldrá clave.
                while self.t.sacar(60, false).is_some() {}
                return Ok(());
            }
        }
        Err("no saca fotogramas".into())
    }

    pub fn codificar(&mut self, nv12: &[u8], forzar_clave: bool) -> Result<Vec<(Vec<u8>, bool)>> {
        if nv12.len() != (self.ancho * self.alto * 3 / 2) as usize {
            return Err("NV12 de tamaño equivocado".into());
        }
        if forzar_clave || self.primero {
            self.t.pedir_clave();
            self.primero = false;
        }
        self.t.empujar(nv12)?;
        // Un fotograma por llamada: si el codificador va uno por detrás, el
        // que sale es el anterior, y el siguiente queda para la próxima.
        match self.t.sacar(40, false) {
            Some((d, _, _)) if !d.is_empty() => {
                let (salida, clave) = preparar_salida(&d, &mut self.sps_pps);
                Ok(if salida.is_empty() { Vec::new() } else { vec![(salida, clave)] })
            }
            _ => Ok(Vec::new()),
        }
    }
}

// ---------------- Decodificador ----------------

/// Primero los de programa (a 320×240 sobran y no dependen del controlador de
/// la tarjeta); luego los de tarjeta, y `decodebin` como último recurso.
const DECODIFICADORES: [(&str, &str); 5] = [
    ("avdec_h264", "avdec_h264 name=e max-threads=1"),
    ("openh264dec", "openh264dec name=e"),
    ("vah264dec", "vah264dec name=e"),
    ("vaapih264dec", "vaapih264dec name=e"),
    ("decodebin", "decodebin name=e"),
];

pub struct Decodificador {
    t: Tuberia,
}

impl Decodificador {
    pub fn nuevo() -> Result<Decodificador> {
        let g = gst()?;
        let mut motivos = Vec::new();
        for (nombre, dec) in DECODIFICADORES {
            if !hay(g, nombre) {
                continue;
            }
            // decodebin solo sirve si hay algún decodificador de H.264 detrás.
            if nombre == "decodebin" && !["avdec_h264", "openh264dec", "vah264dec", "vaapih264dec", "v4l2h264dec"].iter().any(|n| hay(g, n)) {
                continue;
            }
            let d = format!(
                "appsrc name=s is-live=true do-timestamp=true format=time block=false \
                 caps=video/x-h264,stream-format=byte-stream,alignment=au \
                 ! {dec} ! videoconvert ! video/x-raw,format=RGBA ! appsink name=k sync=false max-buffers=4 drop=true"
            );
            match Tuberia::nueva(g, &d) {
                Ok(t) => return Ok(Decodificador { t }),
                Err(e) => motivos.push(format!("{nombre}: {e}")),
            }
        }
        if motivos.is_empty() {
            Err("el GStreamer del sistema no tiene decodificador H.264".into())
        } else {
            Err(motivos.join("; "))
        }
    }

    pub fn decodificar(&mut self, datos: &[u8]) -> Result<Option<(u32, u32, Vec<u8>)>> {
        self.t.empujar(datos)?;
        let mut ultimo = None;
        let mut espera = 30;
        while let Some((rgba, w, h)) = self.t.sacar(espera, true) {
            espera = 0;
            if w > 0 && h > 0 && rgba.len() >= (w as usize) * (h as usize) * 4 {
                ultimo = Some((w as u32, h as u32, rgba));
            }
        }
        Ok(ultimo)
    }
}

// ---------------- Reproductor de vídeos (L46 del Live) ----------------
//
// En un proceso no caben dos GStreamer: el de JavaFX Media (`gstreamer-lite`)
// y este registran los mismos tipos en la GLib del sistema y el segundo se
// rompe (JavaFX no reproduce, o este se cuelga al arrancar; medido el 11-12,
// docs/diseno-privchat-live.md L46). Así que en Linux, si hay GStreamer del
// sistema, los vídeos de los chats y las historias también van por él: un
// `playbin` que suena por el altavoz del sistema y deja los fotogramas en
// RGBA en un appsink, para pintarlos en Compose como el vídeo de las llamadas.
// JavaFX Media no se carga.
//
// El vídeo descifrado no toca el disco ni la red: va en un `memfd` (un fichero
// anónimo en memoria) que `filesrc` abre por /proc/self/fd. Los fotogramas
// salen reducidos a 960 de lado como mucho.

const ESTADO_PAUSED: c_int = 3;
const MENSAJE_EOS: c_int = 1;
const FORMATO_TIEMPO: c_int = 3;
const BUSCAR_VACIANDO_CLAVE: c_int = 1 | 4; // GST_SEEK_FLAG_FLUSH | GST_SEEK_FLAG_KEY_UNIT

/// Un fichero anónimo en memoria con [datos] (`memfd_create`, glibc 2.27).
fn fichero_en_memoria(datos: &[u8]) -> Result<std::fs::File> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    type MemfdCreate = unsafe extern "C" fn(*const c_char, c_uint) -> c_int;
    const MFD_CLOEXEC: c_uint = 1;
    static MEMFD: OnceLock<Option<MemfdCreate>> = OnceLock::new();
    let crear = MEMFD
        .get_or_init(|| unsafe {
            let lib = Library::new("libc.so.6").ok()?;
            let f = lib.get::<MemfdCreate>(b"memfd_create\0").ok().map(|s| *s);
            std::mem::forget(lib); // la libc no se descarga nunca
            f
        })
        .ok_or_else(|| "la libc no tiene memfd_create".to_string())?;
    let fd = unsafe { crear(c"privchat-video".as_ptr(), MFD_CLOEXEC) };
    if fd < 0 {
        return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(datos).map_err(|e| format!("memfd: {e}"))?;
    Ok(f)
}

/// Si este GStreamer puede reproducir vídeos aquí (sin abrir ninguno).
pub fn reproductor_disponible() -> bool {
    match gst() {
        Ok(g) => ["playbin", "appsink", "videoconvert", "videoscale", "filesrc"].iter().all(|e| hay(g, e)),
        Err(_) => false,
    }
}

pub struct Reproductor {
    g: &'static Gst,
    tuberia: P,
    sumidero: P,
    bus: P,
    _fichero: std::fs::File,
    acabado: bool,
    fallo: bool,
    visto: bool,
}

unsafe impl Send for Reproductor {}

impl Reproductor {
    pub fn nuevo(datos: &[u8]) -> Result<Reproductor> {
        use std::os::fd::AsRawFd;
        let g = gst()?;
        let fichero = fichero_en_memoria(datos)?;
        let d = format!(
            "playbin uri=file:///proc/self/fd/{} video-sink=\"videoconvert ! videoscale ! \
             video/x-raw,format=RGBA,pixel-aspect-ratio=1/1,width=[2,960],height=[2,960] \
             ! appsink name=k sync=true max-buffers=2 drop=true\"",
            fichero.as_raw_fd()
        );
        let d = CString::new(d).map_err(|e| e.to_string())?;
        unsafe {
            let mut err: P = std::ptr::null_mut();
            let t = (g.parse_launch)(d.as_ptr(), &mut err);
            if !err.is_null() {
                let m = mensaje_error(err);
                (g.error_free)(err);
                if !t.is_null() {
                    (g.object_ref_sink)(t);
                    (g.object_unref)(t);
                }
                return Err(m);
            }
            if t.is_null() {
                return Err("playbin vacío".into());
            }
            (g.object_ref_sink)(t);
            // El appsink está dentro del bin que se dio como video-sink.
            let mut bin: P = std::ptr::null_mut();
            (g.object_get)(t, c"video-sink".as_ptr(), &mut bin as *mut P, std::ptr::null::<c_char>());
            let sumidero = if bin.is_null() {
                std::ptr::null_mut()
            } else {
                let s = (g.bin_get_by_name)(bin, c"k".as_ptr());
                (g.object_unref)(bin);
                s
            };
            let r = Reproductor {
                g,
                tuberia: t,
                sumidero,
                bus: (g.element_get_bus)(t),
                _fichero: fichero,
                acabado: false,
                fallo: false,
                visto: false,
            };
            if r.sumidero.is_null() || r.bus.is_null() {
                return Err("playbin sin appsink".into());
            }
            // En pausa: prepara el primer fotograma sin sonar.
            if (g.element_set_state)(t, ESTADO_PAUSED) == CAMBIO_FALLIDO {
                return Err("playbin no arranca".into());
            }
            Ok(r)
        }
    }

    /// Sonar o callar. Si había acabado, vuelve al principio.
    pub fn sonar(&mut self, si: bool) {
        unsafe {
            if si && self.acabado {
                (self.g.element_seek_simple)(self.tuberia, FORMATO_TIEMPO, BUSCAR_VACIANDO_CLAVE, 0);
                self.acabado = false;
            }
            (self.g.element_set_state)(self.tuberia, if si { ESTADO_PLAYING } else { ESTADO_PAUSED });
        }
    }

    /// (posición ms, duración ms, acabado, fallo). La duración es 0 mientras no se sabe.
    pub fn estado(&mut self) -> (i64, i64, bool, bool) {
        unsafe {
            // Una pasada por tipo: así no hay que leer el tipo dentro del mensaje.
            loop {
                let m = (self.g.bus_pop_filtered)(self.bus, MENSAJE_EOS);
                if m.is_null() {
                    break;
                }
                self.acabado = true;
                (self.g.mini_object_unref)(m);
            }
            loop {
                let m = (self.g.bus_pop_filtered)(self.bus, MENSAJE_ERROR);
                if m.is_null() {
                    break;
                }
                let mut e: P = std::ptr::null_mut();
                let mut dep: *mut c_char = std::ptr::null_mut();
                (self.g.message_parse_error)(m, &mut e, &mut dep);
                eprintln!("[privchat-camara] el vídeo no se puede reproducir: {}", mensaje_error(e));
                if !e.is_null() {
                    (self.g.error_free)(e);
                }
                if !dep.is_null() {
                    (self.g.g_free)(dep as P);
                }
                self.fallo = true;
                (self.g.mini_object_unref)(m);
            }
            let mut pos: i64 = -1;
            let mut dur: i64 = -1;
            (self.g.element_query_position)(self.tuberia, FORMATO_TIEMPO, &mut pos);
            (self.g.element_query_duration)(self.tuberia, FORMATO_TIEMPO, &mut dur);
            let ms = |ns: i64| if ns > 0 { ns / MS as i64 } else { 0 };
            (ms(pos), ms(dur), self.acabado, self.fallo)
        }
    }

    /// El fotograma más reciente que haya salido (ancho, alto, RGBA), o None.
    pub fn fotograma(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut ultimo = None;
            if !self.visto {
                // En pausa antes de sonar: el fotograma preparado. Antes que las
                // muestras: pedir muestra en pausa lo deja fuera (medido el 11-12).
                let s = (self.g.app_sink_try_pull_preroll)(self.sumidero, 0);
                if !s.is_null() {
                    ultimo = self.leer(s);
                }
            }
            loop {
                let s = (self.g.app_sink_try_pull_sample)(self.sumidero, 0);
                if s.is_null() {
                    break;
                }
                ultimo = self.leer(s);
            }
            if ultimo.is_some() {
                self.visto = true;
            }
            ultimo
        }
    }

    /// Copia una muestra RGBA y la suelta.
    unsafe fn leer(&self, s: P) -> Option<(u32, u32, Vec<u8>)> {
        let g = self.g;
        let mut ancho = 0;
        let mut alto = 0;
        let caps = (g.sample_get_caps)(s);
        if !caps.is_null() {
            let st = (g.caps_get_structure)(caps, 0);
            if !st.is_null() {
                (g.structure_get_int)(st, c"width".as_ptr(), &mut ancho);
                (g.structure_get_int)(st, c"height".as_ptr(), &mut alto);
            }
        }
        let mut r = None;
        let b = (g.sample_get_buffer)(s);
        if !b.is_null() && ancho > 0 && alto > 0 {
            let mut m: MapInfo = std::mem::zeroed();
            if (g.buffer_map)(b, &mut m, MAPA_LECTURA) != 0 {
                let n = (ancho as usize) * (alto as usize) * 4;
                if !m.data.is_null() && m.size >= n {
                    r = Some((ancho as u32, alto as u32, std::slice::from_raw_parts(m.data, n).to_vec()));
                }
                (g.buffer_unmap)(b, &mut m);
            }
        }
        (g.mini_object_unref)(s);
        r
    }
}

impl Drop for Reproductor {
    fn drop(&mut self) {
        unsafe {
            (self.g.element_set_state)(self.tuberia, ESTADO_NULL);
            for p in [self.sumidero, self.bus, self.tuberia] {
                if !p.is_null() {
                    (self.g.object_unref)(p);
                }
            }
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn nals_y_salida() {
        let sps = [0, 0, 0, 1, 0x67, 1, 2];
        let pps = [0, 0, 1, 0x68, 3];
        let sei = [0, 0, 1, 0x06, 9, 9, 9];
        let idr = [0, 0, 1, 0x65, 7, 7];
        let p = [0, 0, 1, 0x41, 5];
        let mut cache = Vec::new();
        let primero: Vec<u8> = [&[0, 0, 0, 1, 9, 0xf0][..], &sps, &pps, &sei, &idr].concat();
        let (s, k) = preparar_salida(&primero, &mut cache);
        assert!(k);
        assert_eq!(s, [&sps[..], &pps, &idr].concat());
        let (s, k) = preparar_salida(&p, &mut cache);
        assert!(!k);
        assert_eq!(s, p);
        // Un clave sin SPS/PPS los recibe de la caché.
        let (s, k) = preparar_salida(&idr, &mut cache);
        assert!(k);
        assert_eq!(s, [&sps[..], &pps, &idr].concat());
    }

    /// Solo donde el sistema tenga GStreamer con H.264 (en otro caso se salta).
    #[test]
    fn codifica_y_descodifica() {
        let mut c = match Codificador::nuevo(320, 240, 15, 140_000) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[h264-gst] se salta: {e}");
                return;
            }
        };
        let mut d = Decodificador::nuevo().expect("decodificador");
        let mut claves = 0;
        let mut pintados = 0;
        let mut bytes = 0;
        let mut salidos = 0;
        for k in 0..45u32 {
            let mut nv12 = vec![128u8; 320 * 240 * 3 / 2];
            for (i, b) in nv12[..320 * 240].iter_mut().enumerate() {
                *b = ((i as u32 % 320 + k * 5) % 256) as u8;
            }
            let t0 = std::time::Instant::now();
            let sal = c.codificar(&nv12, k == 20).unwrap();
            if std::env::var("H264_TRAZA").is_ok() { eprintln!("k={k} sal={} clave={:?} {:?}", sal.len(), sal.iter().map(|s| s.1).collect::<Vec<_>>(), t0.elapsed()); }
            for (datos, clave) in sal {
                salidos += 1;
                if clave {
                    claves += 1;
                    let tipos: Vec<u8> = nals(&datos).iter().map(|&(_, c)| datos[c] & 0x1f).collect();
                    assert!(tipos.starts_with(&[7, 8]), "clave sin SPS/PPS delante: {tipos:?}");
                }
                bytes += datos.len();
                if let Some((w, h, rgba)) = d.decodificar(&datos).unwrap() {
                    assert_eq!((w, h), (320, 240));
                    assert_eq!(rgba.len(), 320 * 240 * 4);
                    pintados += 1;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(66));
        }
        eprintln!("[h264-gst] salidos={salidos} claves={claves} pintados={pintados} bytes={bytes}");
        assert!(claves >= 2, "el primero y el pedido salen clave");
        assert!(pintados >= 35, "pintados={pintados}");
    }

    /// Parte un flujo Annex-B en fotogramas: uno nuevo en cada delimitador (9) o SPS (7) que llegue cuando el actual ya
    /// tiene imagen (1 o 5). Un fotograma puede llevar varios trozos de imagen.
    fn fotogramas(flujo: &[u8]) -> Vec<Vec<u8>> {
        let pos = nals(flujo);
        let mut salida: Vec<Vec<u8>> = Vec::new();
        let mut actual: Vec<u8> = Vec::new();
        let mut con_imagen = false;
        for (n, &(ini, cont)) in pos.iter().enumerate() {
            let fin = pos.get(n + 1).map(|p| p.0).unwrap_or(flujo.len());
            let tipo = flujo[cont] & 0x1f;
            if (tipo == 9 || tipo == 7) && con_imagen {
                salida.push(std::mem::take(&mut actual));
                con_imagen = false;
            }
            con_imagen |= tipo == 1 || tipo == 5;
            actual.extend_from_slice(&flujo[ini..fin]);
        }
        if !actual.is_empty() {
            salida.push(actual);
        }
        salida
    }

    /// O334: un flujo cuyo ancho no es múltiplo de 16 (la pantalla del iPhone de pie, 590; el SPS lleva el recorte) se
    /// pinta a su tamaño de verdad, sin las columnas de relleno de los macrobloques. Los mismos bytes en las tres
    /// plataformas: `pruebas/gris-*.h264`, del codificador de Windows (`h264.rs`, `genera_muestras_de_recorte`).
    #[test]
    fn pinta_el_recorte_y_no_el_relleno() {
        let muestras: [(u32, u32, &[u8]); 2] = [
            (590, 1280, include_bytes!("../pruebas/gris-590x1280.h264")),
            (1280, 590, include_bytes!("../pruebas/gris-1280x590.h264")),
        ];
        for (w, h, flujo) in muestras {
            let mut d = Decodificador::nuevo().expect("decodificador");
            let fotos = fotogramas(flujo);
            assert_eq!(fotos.len(), 10, "diez fotogramas en la muestra");
            let mut pintados = 0;
            for datos in &fotos {
                if let Some((dw, dh, rgba)) = d.decodificar(datos).unwrap() {
                    assert_eq!((dw, dh), (w, h), "el tamaño de verdad, no el alineado");
                    assert_eq!(rgba.len(), (w * h * 4) as usize);
                    for y in (0..h as usize).step_by(37) {
                        let borde = &rgba[(y * w as usize + w as usize - 1) * 4..][..3];
                        let medio = &rgba[(y * w as usize + w as usize / 2) * 4..][..3];
                        for i in 0..3 {
                            assert!((borde[i] as i32 - medio[i] as i32).abs() <= 24, "borde {borde:?} medio {medio:?} en {w}×{h}");
                        }
                    }
                    pintados += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(66));
            }
            eprintln!("[h264-gst] {w}×{h}: pintados={pintados}");
            assert!(pintados >= 5, "pintados {pintados} en {w}×{h}");
        }
    }
}
