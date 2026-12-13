//! H.264 del sistema para las videollamadas en Apple (docs/diseno-videollamadas.md
//! §15.7): **VideoToolbox**, el codificador y el decodificador que trae macOS
//! (y iOS), el mismo con el que el iPhone graba sus vídeos. Sin códec propio:
//! la licencia es la de Apple.
//!
//! La misma API que `h264.rs` (Windows) y `h264_gst.rs` (Linux): NV12 a
//! 320×240 hacia H.264 Baseline en Annex-B con el SPS/PPS delante de cada
//! clave, y H.264 hacia RGBA. VideoToolbox habla AVCC (cada NAL con su
//! longitud delante) y guarda el SPS/PPS aparte, en la descripción del
//! formato: aquí se traduce en los dos sentidos.
//!
//! Llamadas por FFI a mano a CoreFoundation, CoreMedia, CoreVideo y
//! VideoToolbox (todas C y estables), sin cajas de terceros.

#![cfg(target_vendor = "apple")]
#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::sync::Mutex;

pub type Result<T> = std::result::Result<T, String>;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFAllocatorRef = *const c_void;
type CFArrayRef = *const c_void;
type OSStatus = i32;
type CMSampleBufferRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMFormatDescriptionRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type VTSessionRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const CMTIME_VALIDA: u32 = 1;

const kCFNumberSInt32Type: i32 = 3;
const kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange: u32 = 0x3432_3076; // '420v'
const kCVPixelFormatType_32BGRA: u32 = 0x4247_5241; // 'BGRA'
const kCMVideoCodecType_H264: u32 = 0x6176_6331; // 'avc1'
const BLOQUEO_SOLO_LECTURA: u64 = 1;

#[repr(C)]
struct CFDictionaryKeyCallBacks {
    _p: [usize; 6],
}
#[repr(C)]
struct CFDictionaryValueCallBacks {
    _p: [usize; 5],
}

type SalidaCodificador = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef);
type SalidaDecodificador = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CVPixelBufferRef, CMTime, CMTime);

#[repr(C)]
struct VTDecompressionOutputCallbackRecord {
    callback: SalidaDecodificador,
    refcon: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(alloc: CFAllocatorRef, tipo: i32, valor: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreateMutable(
        alloc: CFAllocatorRef,
        capacidad: isize,
        claves: *const CFDictionaryKeyCallBacks,
        valores: *const CFDictionaryValueCallBacks,
    ) -> CFMutableDictionaryRef;
    fn CFDictionarySetValue(d: CFMutableDictionaryRef, clave: CFTypeRef, valor: CFTypeRef);
    fn CFDictionaryGetValue(d: CFDictionaryRef, clave: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(a: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFArrayRef, i: isize) -> CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;
    fn CMSampleBufferGetDataBuffer(s: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetFormatDescription(s: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetSampleAttachmentsArray(s: CMSampleBufferRef, crear: u8) -> CFArrayRef;
    fn CMBlockBufferGetDataLength(b: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(b: CMBlockBufferRef, desde: usize, largo: usize, destino: *mut c_void) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFAllocatorRef,
        memoria: *mut c_void,
        largo: usize,
        alloc_bloque: CFAllocatorRef,
        origen: *const c_void,
        desplazamiento: usize,
        largo_datos: usize,
        flags: u32,
        salida: *mut CMBlockBufferRef,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(origen: *const c_void, destino: CMBlockBufferRef, desplazamiento: usize, largo: usize) -> OSStatus;
    fn CMSampleBufferCreateReady(
        alloc: CFAllocatorRef,
        datos: CMBlockBufferRef,
        formato: CMFormatDescriptionRef,
        num_muestras: isize,
        num_tiempos: isize,
        tiempos: *const c_void,
        num_tamanos: isize,
        tamanos: *const usize,
        salida: *mut CMSampleBufferRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        f: CMFormatDescriptionRef,
        indice: usize,
        puntero: *mut *const u8,
        largo: *mut usize,
        cuantos: *mut usize,
        largo_cabecera: *mut i32,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: CFAllocatorRef,
        cuantos: usize,
        punteros: *const *const u8,
        largos: *const usize,
        largo_cabecera: i32,
        salida: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    fn CVPixelBufferCreate(alloc: CFAllocatorRef, w: usize, h: usize, formato: u32, attrs: CFDictionaryRef, salida: *mut CVPixelBufferRef) -> i32;
    fn CVPixelBufferLockBaseAddress(p: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(p: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(p: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBaseAddressOfPlane(p: CVPixelBufferRef, plano: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(p: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBytesPerRowOfPlane(p: CVPixelBufferRef, plano: usize) -> usize;
    fn CVPixelBufferGetWidth(p: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(p: CVPixelBufferRef) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTProfileLevel_H264_Baseline_AutoLevel: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    fn VTCompressionSessionCreate(
        alloc: CFAllocatorRef,
        ancho: i32,
        alto: i32,
        codec: u32,
        especificacion: CFDictionaryRef,
        attrs_fuente: CFDictionaryRef,
        alloc_comprimido: CFAllocatorRef,
        salida: SalidaCodificador,
        refcon: *mut c_void,
        sesion: *mut VTSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(s: VTSessionRef, clave: CFStringRef, valor: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(s: VTSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        s: VTSessionRef,
        imagen: CVPixelBufferRef,
        pts: CMTime,
        duracion: CMTime,
        props: CFDictionaryRef,
        refcon: *mut c_void,
        flags_salida: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(s: VTSessionRef, hasta: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(s: VTSessionRef);
    fn VTDecompressionSessionCreate(
        alloc: CFAllocatorRef,
        formato: CMFormatDescriptionRef,
        especificacion: CFDictionaryRef,
        attrs_destino: CFDictionaryRef,
        salida: *const VTDecompressionOutputCallbackRecord,
        sesion: *mut VTSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(s: VTSessionRef, muestra: CMSampleBufferRef, flags: u32, refcon: *mut c_void, flags_salida: *mut u32) -> OSStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(s: VTSessionRef) -> OSStatus;
    fn VTDecompressionSessionInvalidate(s: VTSessionRef);
}

fn numero(v: i32) -> CFTypeRef {
    unsafe { CFNumberCreate(std::ptr::null(), kCFNumberSInt32Type, &v as *const i32 as *const c_void) }
}

fn diccionario() -> CFMutableDictionaryRef {
    unsafe { CFDictionaryCreateMutable(std::ptr::null(), 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) }
}

fn comprobar(r: OSStatus, que: &str) -> Result<()> {
    if r == 0 {
        Ok(())
    } else {
        Err(format!("{que}: OSStatus {r}"))
    }
}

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

// ---------------- El SPS de VideoToolbox ----------------
//
// VideoToolbox saca un SPS Baseline con `pic_order_cnt_type 0` y **sin VUI**:
// no dice que no reordena. Un decodificador prudente (el de Windows, comprobado
// el 08-11) entonces retiene fotogramas por si acaso: tras cada clave se calla
// 6-7 y luego va ~470 ms por detrás. Los de Windows y x264 declaran en la VUI
// `max_num_reorder_frames = 0` y `max_dec_frame_buffering = 1`. Aquí se le
// añade al SPS de Apple esa misma VUI mínima, que es verdad (Baseline, sin
// fotogramas B, una sola referencia).

struct Lector<'a> {
    b: &'a [u8],
    p: usize,
}

impl Lector<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.b.get(self.p >> 3)?;
        let v = (byte >> (7 - (self.p & 7))) & 1;
        self.p += 1;
        Some(v as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut ceros = 0;
        while self.bit()? == 0 {
            ceros += 1;
            if ceros > 31 {
                return None;
            }
        }
        Some((1u32 << ceros) - 1 + self.bits(ceros)?)
    }
}

#[derive(Default)]
struct Escritor {
    b: Vec<u8>,
    n: usize,
}

impl Escritor {
    fn bit(&mut self, v: u32) {
        if self.n % 8 == 0 {
            self.b.push(0);
        }
        if v & 1 == 1 {
            let i = self.b.len() - 1;
            self.b[i] |= 1 << (7 - (self.n % 8));
        }
        self.n += 1;
    }
    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1);
        }
    }
    fn ue(&mut self, v: u32) {
        let x = v + 1;
        let largo = 32 - x.leading_zeros();
        self.bits(0, largo - 1);
        self.bits(x, largo);
    }
}

fn sin_prevencion(b: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(b.len());
    let mut ceros = 0;
    for &x in b {
        if ceros >= 2 && x == 3 {
            ceros = 0;
            continue;
        }
        o.push(x);
        ceros = if x == 0 { ceros + 1 } else { 0 };
    }
    o
}

fn con_prevencion(b: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(b.len() + 4);
    let mut ceros = 0;
    for &x in b {
        if ceros >= 2 && x <= 3 {
            o.push(3);
            ceros = 0;
        }
        o.push(x);
        ceros = if x == 0 { ceros + 1 } else { 0 };
    }
    o
}

/// El SPS (con su byte de cabecera) con la VUI de «no reordeno» añadida; o
/// `None` si no es un Baseline/Main sin VUI (entonces se deja como está).
fn sps_sin_reordenar(sps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 || sps[0] & 0x1f != 7 {
        return None;
    }
    let crudo = sin_prevencion(&sps[1..]);
    let mut r = Lector { b: &crudo, p: 0 };
    let mut w = Escritor::default();
    let perfil = r.bits(8)?;
    // Los perfiles altos llevan croma y matrices de escala: no hacen falta aquí.
    if ![66, 77, 88].contains(&perfil) {
        return None;
    }
    w.bits(perfil, 8);
    w.bits(r.bits(8)?, 8); // restricciones
    w.bits(r.bits(8)?, 8); // nivel
    w.ue(r.ue()?); // seq_parameter_set_id
    w.ue(r.ue()?); // log2_max_frame_num_minus4
    let poc = r.ue()?;
    w.ue(poc);
    match poc {
        0 => w.ue(r.ue()?),
        1 => return None,
        _ => {}
    }
    let refs = r.ue()?;
    w.ue(refs);
    w.bit(r.bit()?); // gaps_in_frame_num_value_allowed_flag
    w.ue(r.ue()?); // pic_width_in_mbs_minus1
    w.ue(r.ue()?); // pic_height_in_map_units_minus1
    let solo_cuadros = r.bit()?;
    w.bit(solo_cuadros);
    if solo_cuadros == 0 {
        w.bit(r.bit()?);
    }
    w.bit(r.bit()?); // direct_8x8_inference_flag
    let recorte = r.bit()?;
    w.bit(recorte);
    if recorte == 1 {
        for _ in 0..4 {
            w.ue(r.ue()?);
        }
    }
    if r.bit()? != 0 {
        return None; // ya trae VUI
    }
    w.bit(1); // vui_parameters_present_flag
    for _ in 0..4 {
        w.bit(0); // aspect_ratio, overscan, video_signal_type, chroma_loc
    }
    w.bit(0); // timing_info_present_flag
    w.bit(0); // nal_hrd
    w.bit(0); // vcl_hrd
    w.bit(0); // pic_struct_present_flag
    w.bit(1); // bitstream_restriction_flag
    w.bit(1); // motion_vectors_over_pic_boundaries_flag
    w.ue(2); // max_bytes_per_pic_denom (el valor por defecto)
    w.ue(1); // max_bits_per_mb_denom (el valor por defecto)
    w.ue(16); // log2_max_mv_length_horizontal
    w.ue(16); // log2_max_mv_length_vertical
    w.ue(0); // max_num_reorder_frames
    w.ue(refs.max(1)); // max_dec_frame_buffering
    w.bit(1); // rbsp_stop_one_bit
    while w.n % 8 != 0 {
        w.bit(0);
    }
    let mut salida = vec![sps[0]];
    salida.extend_from_slice(&con_prevencion(&w.b));
    Some(salida)
}

// ---------------- Codificador ----------------

struct Salidas {
    lista: Mutex<Vec<(Vec<u8>, bool)>>,
}

extern "C" fn al_codificar(refcon: *mut c_void, _f: *mut c_void, estado: OSStatus, _flags: u32, muestra: CMSampleBufferRef) {
    if estado != 0 || muestra.is_null() || refcon.is_null() {
        return;
    }
    let salidas = unsafe { &*(refcon as *const Salidas) };
    let r = std::panic::catch_unwind(|| unsafe { annexb_de_muestra(muestra) });
    if let Ok(Some(x)) = r {
        if let Ok(mut l) = salidas.lista.lock() {
            l.push(x);
        }
    }
}

/// AVCC de VideoToolbox → Annex-B, con el SPS/PPS de la descripción delante del clave.
unsafe fn annexb_de_muestra(muestra: CMSampleBufferRef) -> Option<(Vec<u8>, bool)> {
    let mut clave = true;
    let adjuntos = CMSampleBufferGetSampleAttachmentsArray(muestra, 0);
    if !adjuntos.is_null() && CFArrayGetCount(adjuntos) > 0 {
        let d = CFArrayGetValueAtIndex(adjuntos, 0);
        let no_sync = CFDictionaryGetValue(d, kCMSampleAttachmentKey_NotSync);
        clave = no_sync.is_null() || no_sync == kCFBooleanFalse;
    }
    let bloque = CMSampleBufferGetDataBuffer(muestra);
    if bloque.is_null() {
        return None;
    }
    let largo = CMBlockBufferGetDataLength(bloque);
    let mut avcc = vec![0u8; largo];
    if CMBlockBufferCopyDataBytes(bloque, 0, largo, avcc.as_mut_ptr() as *mut c_void) != 0 {
        return None;
    }
    let mut salida = Vec::with_capacity(largo + 64);
    if clave {
        let f = CMSampleBufferGetFormatDescription(muestra);
        let mut cuantos = 0usize;
        let mut cab = 0i32;
        let mut p: *const u8 = std::ptr::null();
        let mut l = 0usize;
        if !f.is_null() && CMVideoFormatDescriptionGetH264ParameterSetAtIndex(f, 0, &mut p, &mut l, &mut cuantos, &mut cab) == 0 {
            for i in 0..cuantos {
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(f, i, &mut p, &mut l, std::ptr::null_mut(), std::ptr::null_mut()) == 0 && !p.is_null() {
                    let ps = std::slice::from_raw_parts(p, l);
                    salida.extend_from_slice(&[0, 0, 0, 1]);
                    match sps_sin_reordenar(ps) {
                        Some(sps) => salida.extend_from_slice(&sps),
                        None => salida.extend_from_slice(ps),
                    }
                }
            }
        }
    }
    let mut i = 0;
    while i + 4 <= avcc.len() {
        let n = u32::from_be_bytes([avcc[i], avcc[i + 1], avcc[i + 2], avcc[i + 3]]) as usize;
        i += 4;
        if n == 0 || i + n > avcc.len() {
            break;
        }
        let tipo = avcc[i] & 0x1f;
        // Fuera delimitadores y SEI, como en Linux.
        if tipo != 6 && tipo != 9 {
            salida.extend_from_slice(&[0, 0, 0, 1]);
            salida.extend_from_slice(&avcc[i..i + n]);
        }
        i += n;
    }
    Some((salida, clave))
}

pub struct Codificador {
    sesion: VTSessionRef,
    salidas: Box<Salidas>,
    ancho: u32,
    alto: u32,
    fps: u32,
    n: i64,
    primero: bool,
}

unsafe impl Send for Codificador {}

impl Codificador {
    pub fn nuevo(ancho: u32, alto: u32, fps: u32, tasa: u32) -> Result<Codificador> {
        let salidas = Box::new(Salidas { lista: Mutex::new(Vec::new()) });
        let mut sesion: VTSessionRef = std::ptr::null_mut();
        unsafe {
            comprobar(
                VTCompressionSessionCreate(
                    std::ptr::null(),
                    ancho as i32,
                    alto as i32,
                    kCMVideoCodecType_H264,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    al_codificar,
                    &*salidas as *const Salidas as *mut c_void,
                    &mut sesion,
                ),
                "VTCompressionSessionCreate",
            )?;
            let c = Codificador { sesion, salidas, ancho, alto, fps, n: 0, primero: true };
            let ajustes: [(CFStringRef, CFTypeRef, bool); 6] = [
                (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue, false),
                (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel, false),
                (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse, false),
                (kVTCompressionPropertyKey_AverageBitRate, numero(tasa as i32), true),
                (kVTCompressionPropertyKey_MaxKeyFrameInterval, numero((fps * 2) as i32), true),
                (kVTCompressionPropertyKey_ExpectedFrameRate, numero(fps as i32), true),
            ];
            for (k, v, propio) in ajustes {
                let r = VTSessionSetProperty(c.sesion, k, v);
                if propio {
                    CFRelease(v);
                }
                if r != 0 {
                    eprintln!("[h264-vt] ajuste rechazado: {r}");
                }
            }
            comprobar(VTCompressionSessionPrepareToEncodeFrames(c.sesion), "PrepareToEncodeFrames")?;
            Ok(c)
        }
    }

    pub fn codificar(&mut self, nv12: &[u8], forzar_clave: bool) -> Result<Vec<(Vec<u8>, bool)>> {
        let (w, h) = (self.ancho as usize, self.alto as usize);
        if nv12.len() != w * h * 3 / 2 {
            return Err("NV12 de tamaño equivocado".into());
        }
        unsafe {
            let mut img: CVPixelBufferRef = std::ptr::null_mut();
            if CVPixelBufferCreate(std::ptr::null(), w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, std::ptr::null(), &mut img) != 0 || img.is_null() {
                return Err("CVPixelBufferCreate".into());
            }
            CVPixelBufferLockBaseAddress(img, 0);
            for (plano, filas, desde) in [(0usize, h, 0usize), (1, h / 2, w * h)] {
                let base = CVPixelBufferGetBaseAddressOfPlane(img, plano);
                let paso = CVPixelBufferGetBytesPerRowOfPlane(img, plano);
                for y in 0..filas {
                    std::ptr::copy_nonoverlapping(nv12.as_ptr().add(desde + y * w), base.add(y * paso), w);
                }
            }
            CVPixelBufferUnlockBaseAddress(img, 0);
            let pts = CMTime { value: self.n, timescale: self.fps as i32, flags: CMTIME_VALIDA, epoch: 0 };
            let dur = CMTime { value: 1, timescale: self.fps as i32, flags: CMTIME_VALIDA, epoch: 0 };
            self.n += 1;
            let props = if forzar_clave || self.primero {
                let d = diccionario();
                CFDictionarySetValue(d, kVTEncodeFrameOptionKey_ForceKeyFrame, kCFBooleanTrue);
                d as CFDictionaryRef
            } else {
                std::ptr::null()
            };
            self.primero = false;
            let r = VTCompressionSessionEncodeFrame(self.sesion, img, pts, dur, props, std::ptr::null_mut(), std::ptr::null_mut());
            if !props.is_null() {
                CFRelease(props);
            }
            CFRelease(img);
            comprobar(r, "EncodeFrame")?;
            // Síncrono como en las otras plataformas: lo pendiente, ya.
            VTCompressionSessionCompleteFrames(self.sesion, pts);
        }
        Ok(std::mem::take(&mut *self.salidas.lista.lock().map_err(|_| "cerrojo")?))
    }
}

impl Drop for Codificador {
    fn drop(&mut self) {
        unsafe {
            VTCompressionSessionInvalidate(self.sesion);
            CFRelease(self.sesion);
        }
    }
}

// ---------------- Decodificador ----------------

struct Imagen {
    ultima: Mutex<Option<(u32, u32, Vec<u8>)>>,
}

extern "C" fn al_descodificar(refcon: *mut c_void, _f: *mut c_void, estado: OSStatus, _flags: u32, img: CVPixelBufferRef, _p: CMTime, _d: CMTime) {
    if estado != 0 || img.is_null() || refcon.is_null() {
        return;
    }
    let destino = unsafe { &*(refcon as *const Imagen) };
    let r = std::panic::catch_unwind(|| unsafe {
        CVPixelBufferLockBaseAddress(img, BLOQUEO_SOLO_LECTURA);
        let w = CVPixelBufferGetWidth(img);
        let h = CVPixelBufferGetHeight(img);
        let paso = CVPixelBufferGetBytesPerRow(img);
        let base = CVPixelBufferGetBaseAddress(img);
        let mut rgba = vec![0u8; w * h * 4];
        if !base.is_null() {
            for y in 0..h {
                let fila = std::slice::from_raw_parts(base.add(y * paso), w * 4);
                for x in 0..w {
                    // BGRA → RGBA
                    rgba[(y * w + x) * 4] = fila[x * 4 + 2];
                    rgba[(y * w + x) * 4 + 1] = fila[x * 4 + 1];
                    rgba[(y * w + x) * 4 + 2] = fila[x * 4];
                    rgba[(y * w + x) * 4 + 3] = 255;
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(img, BLOQUEO_SOLO_LECTURA);
        (w as u32, h as u32, rgba)
    });
    if let Ok(x) = r {
        if let Ok(mut u) = destino.ultima.lock() {
            *u = Some(x);
        }
    }
}

pub struct Decodificador {
    sesion: VTSessionRef,
    formato: CMFormatDescriptionRef,
    sps: Vec<u8>,
    pps: Vec<u8>,
    imagen: Box<Imagen>,
}

unsafe impl Send for Decodificador {}

impl Decodificador {
    pub fn nuevo() -> Result<Decodificador> {
        // La sesión se crea con el primer SPS/PPS, que es cuando se sabe el formato.
        Ok(Decodificador {
            sesion: std::ptr::null_mut(),
            formato: std::ptr::null_mut(),
            sps: Vec::new(),
            pps: Vec::new(),
            imagen: Box::new(Imagen { ultima: Mutex::new(None) }),
        })
    }

    fn soltar_sesion(&mut self) {
        unsafe {
            if !self.sesion.is_null() {
                VTDecompressionSessionInvalidate(self.sesion);
                CFRelease(self.sesion);
                self.sesion = std::ptr::null_mut();
            }
            if !self.formato.is_null() {
                CFRelease(self.formato);
                self.formato = std::ptr::null_mut();
            }
        }
    }

    fn rehacer_sesion(&mut self) -> Result<()> {
        self.soltar_sesion();
        unsafe {
            let punteros = [self.sps.as_ptr(), self.pps.as_ptr()];
            let largos = [self.sps.len(), self.pps.len()];
            comprobar(
                CMVideoFormatDescriptionCreateFromH264ParameterSets(std::ptr::null(), 2, punteros.as_ptr(), largos.as_ptr(), 4, &mut self.formato),
                "FormatDescription",
            )?;
            let attrs = diccionario();
            let f = numero(kCVPixelFormatType_32BGRA as i32);
            CFDictionarySetValue(attrs, kCVPixelBufferPixelFormatTypeKey, f);
            CFRelease(f);
            let rec = VTDecompressionOutputCallbackRecord { callback: al_descodificar, refcon: &*self.imagen as *const Imagen as *mut c_void };
            let r = VTDecompressionSessionCreate(std::ptr::null(), self.formato, std::ptr::null(), attrs as CFDictionaryRef, &rec, &mut self.sesion);
            CFRelease(attrs as CFTypeRef);
            comprobar(r, "VTDecompressionSessionCreate")
        }
    }

    pub fn decodificar(&mut self, datos: &[u8]) -> Result<Option<(u32, u32, Vec<u8>)>> {
        let pos = nals(datos);
        let mut avcc = Vec::with_capacity(datos.len() + 16);
        let mut cambio = false;
        for (k, &(_, carga)) in pos.iter().enumerate() {
            let fin = pos.get(k + 1).map(|p| p.0).unwrap_or(datos.len());
            if carga >= fin {
                continue;
            }
            let nal = &datos[carga..fin];
            match nal[0] & 0x1f {
                7 => {
                    if self.sps != nal {
                        self.sps = nal.to_vec();
                        cambio = true;
                    }
                }
                8 => {
                    if self.pps != nal {
                        self.pps = nal.to_vec();
                        cambio = true;
                    }
                }
                6 | 9 => {}
                _ => {
                    avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    avcc.extend_from_slice(nal);
                }
            }
        }
        if (cambio || self.sesion.is_null()) && !self.sps.is_empty() && !self.pps.is_empty() {
            self.rehacer_sesion()?;
        }
        if self.sesion.is_null() || avcc.is_empty() {
            return Ok(None);
        }
        unsafe {
            let mut bloque: CMBlockBufferRef = std::ptr::null_mut();
            comprobar(
                CMBlockBufferCreateWithMemoryBlock(std::ptr::null(), std::ptr::null_mut(), avcc.len(), std::ptr::null(), std::ptr::null(), 0, avcc.len(), 0, &mut bloque),
                "CMBlockBufferCreate",
            )?;
            CMBlockBufferReplaceDataBytes(avcc.as_ptr() as *const c_void, bloque, 0, avcc.len());
            let mut muestra: CMSampleBufferRef = std::ptr::null_mut();
            let tam = avcc.len();
            let r = CMSampleBufferCreateReady(std::ptr::null(), bloque, self.formato, 1, 0, std::ptr::null(), 1, &tam, &mut muestra);
            CFRelease(bloque);
            comprobar(r, "CMSampleBufferCreateReady")?;
            let r = VTDecompressionSessionDecodeFrame(self.sesion, muestra, 0, std::ptr::null_mut(), std::ptr::null_mut());
            VTDecompressionSessionWaitForAsynchronousFrames(self.sesion);
            CFRelease(muestra);
            comprobar(r, "DecodeFrame")?;
        }
        Ok(self.imagen.ultima.lock().map_err(|_| "cerrojo")?.take())
    }
}

impl Drop for Decodificador {
    fn drop(&mut self) {
        self.soltar_sesion();
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// El SPS que sacó VideoToolbox el 08-11 (Baseline, POC 0, sin VUI).
    #[test]
    fn el_sps_de_apple_gana_la_vui() {
        let sps = [0x27, 0x42, 0x00, 0x0c, 0xab, 0x40, 0xa0, 0xfc, 0x80, 0x00];
        let nuevo = sps_sin_reordenar(&sps).expect("se reescribe");
        assert_eq!(nuevo[..4], sps[..4], "perfil y nivel intactos");
        assert!(nuevo.len() > sps.len());
        // Con VUI ya puesta, no se toca más.
        assert!(sps_sin_reordenar(&nuevo).is_none());
    }

    #[test]
    fn codifica_y_descodifica() {
        let mut c = Codificador::nuevo(320, 240, 15, 140_000).expect("codificador");
        let mut d = Decodificador::nuevo().expect("decodificador");
        let (mut claves, mut pintados, mut salidos, mut bytes) = (0, 0, 0, 0);
        for k in 0..45u32 {
            let mut nv12 = vec![128u8; 320 * 240 * 3 / 2];
            for (i, b) in nv12[..320 * 240].iter_mut().enumerate() {
                *b = ((i as u32 % 320 + k * 5) % 256) as u8;
            }
            for (datos, clave) in c.codificar(&nv12, k == 20).unwrap() {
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
        eprintln!("[h264-vt] salidos={salidos} claves={claves} pintados={pintados} bytes={bytes}");
        assert!(claves >= 2, "el primero y el pedido salen clave");
        assert!(pintados >= 40, "pintados={pintados}");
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
            eprintln!("[h264-vt] {w}×{h}: pintados={pintados}");
            assert!(pintados >= 5, "pintados {pintados} en {w}×{h}");
        }
    }
}
