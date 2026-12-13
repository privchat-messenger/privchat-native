//! H.264 del sistema para las videollamadas del escritorio en Windows
//! (docs/diseno-videollamadas.md §15.7): el codificador y el decodificador
//! H.264 de Microsoft que trae Windows (Media Foundation), el mismo códec que
//! los videomensajes de Android y del iPhone. No se lleva un códec propio: la
//! licencia de H.264 de estos componentes es la de Windows.
//!
//! Entra NV12 a 320×240 y sale H.264 Baseline en Annex-B (el fotograma clave
//! con el SPS/PPS delante); y al revés, entra H.264 y sale RGBA para pintarlo.
//! Todo síncrono y sin hilos propios: Kotlin llama desde su hilo de vídeo.

#![cfg(windows)]

use std::mem::ManuallyDrop;

use windows::core::{Interface, Result, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

/// COM y Media Foundation para el hilo que llama (repetirlo no hace daño).
fn preparar() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    }
}

fn par(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

fn tipo_video(subtipo: &GUID, ancho: u32, alto: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtipo)?;
        if ancho > 0 {
            t.SetUINT64(&MF_MT_FRAME_SIZE, par(ancho, alto))?;
        }
        if fps > 0 {
            t.SetUINT64(&MF_MT_FRAME_RATE, par(fps, 1))?;
        }
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

fn muestra(datos: &[u8], tiempo: i64, duracion: i64) -> Result<IMFSample> {
    unsafe {
        let b = MFCreateMemoryBuffer(datos.len() as u32)?;
        let mut p: *mut u8 = std::ptr::null_mut();
        b.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(datos.as_ptr(), p, datos.len());
        b.Unlock()?;
        b.SetCurrentLength(datos.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        s.SetSampleTime(tiempo)?;
        s.SetSampleDuration(duracion)?;
        Ok(s)
    }
}

fn bytes_de(s: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let b = s.ConvertToContiguousBuffer()?;
        let mut p: *mut u8 = std::ptr::null_mut();
        let mut n = 0u32;
        b.Lock(&mut p, None, Some(&mut n))?;
        let v = std::slice::from_raw_parts(p, n as usize).to_vec();
        b.Unlock()?;
        Ok(v)
    }
}

/// Saca todo lo que la transformada tenga listo. `cambio` se llama si el
/// formato de salida cambia (el decodificador, al ver el primer SPS).
fn vaciar(t: &IMFTransform, mut cambio: impl FnMut(&IMFTransform) -> Result<()>) -> Result<Vec<(Vec<u8>, bool)>> {
    let mut salida = Vec::new();
    unsafe {
        loop {
            let info = t.GetOutputStreamInfo(0)?;
            let propia = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            let mut odb = MFT_OUTPUT_DATA_BUFFER::default();
            if !propia {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 16))?)?;
                odb.pSample = ManuallyDrop::new(Some(s));
            }
            let mut estado = 0u32;
            let r = t.ProcessOutput(0, std::slice::from_mut(&mut odb), &mut estado);
            let s = ManuallyDrop::take(&mut odb.pSample);
            let _ = ManuallyDrop::take(&mut odb.pEvents);
            match r {
                Ok(()) => {
                    if let Some(s) = s {
                        let clave = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                        salida.push((bytes_de(&s)?, clave));
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => cambio(t)?,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(salida)
}

/// El codificador: NV12 → H.264 Baseline, tasa constante, poca latencia.
pub struct Codificador {
    t: IMFTransform,
    api: Option<ICodecAPI>,
    ancho: u32,
    alto: u32,
    fps: u32,
    n: i64,
    cabecera: Vec<u8>,
}

unsafe impl Send for Codificador {}

impl Codificador {
    pub fn nuevo(ancho: u32, alto: u32, fps: u32, tasa: u32) -> Result<Codificador> {
        Self::nuevo_con(ancho, alto, fps, tasa, None)
    }

    /// El de la pantalla compartida (docs/diseno-vista-llamada.md §3.2): además, el QP acotado entre [qp_min] y
    /// [qp_max]. Con el mínimo, el clave no se dispara (Media Foundation lo hacía de 147 KB en una hoja de cálculo, más de
    /// lo que cabe en el cable; acotar el búfer no lo frena, medido); con el máximo, no sale en bloques.
    pub fn nuevo_pantalla(ancho: u32, alto: u32, fps: u32, tasa: u32, qp_min: u32, qp_max: u32) -> Result<Codificador> {
        Self::nuevo_con(ancho, alto, fps, tasa, Some((qp_min, qp_max)))
    }

    fn nuevo_con(ancho: u32, alto: u32, fps: u32, tasa: u32, qp: Option<(u32, u32)>) -> Result<Codificador> {
        preparar();
        unsafe {
            let t: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)?;
            // Los ajustes del códec, ANTES de los formatos: el codificador de
            // Microsoft no aplica la baja latencia si se le da después.
            let api = t.cast::<ICodecAPI>().ok();
            if let Some(a) = &api {
                let r1 = a.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let r2 = a.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
                let r3 = a.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 2));
                let r4 = qp.map(|(min, max)| {
                    (a.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(min)), a.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(max)))
                });
                if std::env::var("PRIVCHAT_H264_DEPURAR").is_ok() {
                    eprintln!("[h264] latencia {r1:?} cbr {r2:?} gop {r3:?} qp {r4:?}");
                }
            }
            let salida = tipo_video(&MFVideoFormat_H264, ancho, alto, fps)?;
            salida.SetUINT32(&MF_MT_AVG_BITRATE, tasa)?;
            salida.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            t.SetOutputType(0, &salida, 0)?;
            t.SetInputType(0, &tipo_video(&MFVideoFormat_NV12, ancho, alto, fps)?, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let cabecera = t
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|ty| {
                    let mut n = 0u32;
                    let mut p: *mut u8 = std::ptr::null_mut();
                    ty.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut p, &mut n).ok()?;
                    let v = std::slice::from_raw_parts(p, n as usize).to_vec();
                    windows::Win32::System::Com::CoTaskMemFree(Some(p as _));
                    Some(v)
                })
                .unwrap_or_default();
            Ok(Codificador { t, api, ancho, alto, fps, n: 0, cabecera })
        }
    }

    /// Cambia la tasa media en marcha, sin volver a crear el codificador (y sin el clave desbocado de uno nuevo).
    pub fn tasa(&mut self, tasa: u32) -> bool {
        unsafe {
            match &self.api {
                Some(a) => a.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(tasa)).is_ok(),
                None => false,
            }
        }
    }

    /// Un fotograma NV12; devuelve los fotogramas H.264 que salgan (normalmente uno).
    pub fn codificar(&mut self, nv12: &[u8], forzar_clave: bool) -> Result<Vec<(Vec<u8>, bool)>> {
        preparar();
        let necesario = (self.ancho * self.alto * 3 / 2) as usize;
        if nv12.len() < necesario {
            return Ok(Vec::new());
        }
        let dur = 10_000_000i64 / self.fps as i64;
        let s = muestra(&nv12[..necesario], self.n * dur, dur)?;
        self.n += 1;
        unsafe {
            if forzar_clave {
                if let Some(a) = &self.api {
                    let _ = a.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            self.t.ProcessInput(0, &s, 0)?;
        }
        let mut salida = vaciar(&self.t, |_| Ok(()))?;
        // El clave tiene que llevar el SPS/PPS delante, para que el otro pueda
        // empezar por él (si el codificador no lo pone en línea, se añade).
        for (datos, clave) in salida.iter_mut() {
            if *clave && !empieza_por_sps(datos) && !self.cabecera.is_empty() {
                let mut v = self.cabecera.clone();
                v.extend_from_slice(datos);
                *datos = v;
            }
        }
        Ok(salida)
    }
}

/// Si el primer NAL del flujo Annex-B es un SPS (tipo 7).
fn empieza_por_sps(d: &[u8]) -> bool {
    let i = if d.starts_with(&[0, 0, 0, 1]) { 4 } else if d.starts_with(&[0, 0, 1]) { 3 } else { return false };
    d.get(i).map(|b| b & 0x1f == 7).unwrap_or(false)
}

/// El decodificador: H.264 → RGBA.
pub struct Decodificador {
    t: IMFTransform,
    /// El tamaño del fotograma que saca Media Foundation: alineado a los macrobloques (16), con relleno.
    ancho: u32,
    alto: u32,
    paso: u32,
    /// Lo que se ve de verdad dentro de ese fotograma: el recorte del SPS.
    vista: Vista,
    n: i64,
}

/// La parte del fotograma que se ve: (x, y, ancho, alto).
type Vista = (u32, u32, u32, u32);

/// El recorte del SPS, que Media Foundation da como apertura (`MF_MT_MINIMUM_DISPLAY_APERTURE`, y si no
/// `MF_MT_GEOMETRIC_APERTURE`). Sin ella, o si no cabe, el fotograma entero. Antes se pintaba siempre el fotograma
/// entero: un ancho que no es múltiplo de 16 (la pantalla del iPhone de pie, 590) salía a 592 con dos columnas de
/// relleno a la derecha, verdes con algunos codificadores (O334, 04-12).
fn vista_de(ty: &IMFMediaType, w: u32, h: u32) -> Vista {
    for clave in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        let mut a = MFVideoArea::default();
        let mut n = 0u32;
        let tam = std::mem::size_of::<MFVideoArea>();
        let leido = unsafe {
            let buf = std::slice::from_raw_parts_mut(&mut a as *mut MFVideoArea as *mut u8, tam);
            ty.GetBlob(clave, buf, Some(&mut n))
        };
        if leido.is_err() || n as usize != tam {
            continue;
        }
        if let Some(v) = vista_valida(a.OffsetX.value as i32, a.OffsetY.value as i32, a.Area.cx, a.Area.cy, w, h) {
            return v;
        }
    }
    (0, 0, w, h)
}

/// La apertura, si cabe en el fotograma de [w]×[h] y no está vacía.
fn vista_valida(x: i32, y: i32, cw: i32, ch: i32, w: u32, h: u32) -> Option<Vista> {
    if x < 0 || y < 0 || cw <= 0 || ch <= 0 {
        return None;
    }
    let (x, y, cw, ch) = (x as u32, y as u32, cw as u32, ch as u32);
    (x.checked_add(cw)? <= w && y.checked_add(ch)? <= h).then_some((x, y, cw, ch))
}

unsafe impl Send for Decodificador {}

fn elegir_nv12(t: &IMFTransform) -> Result<(u32, u32, u32, Vista)> {
    unsafe {
        let mut i = 0;
        loop {
            let ty = t.GetOutputAvailableType(0, i)?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                t.SetOutputType(0, &ty, 0)?;
                let tam = ty.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (w, h) = ((tam >> 32) as u32, tam as u32);
                let paso = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(w as i32).unsigned_abs();
                return Ok((w, h, paso.max(w), vista_de(&ty, w, h)));
            }
            i += 1;
        }
    }
}

impl Decodificador {
    pub fn nuevo() -> Result<Decodificador> {
        preparar();
        unsafe {
            let t: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(a) = t.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            t.SetInputType(0, &tipo_video(&MFVideoFormat_H264, 0, 0, 0)?, 0)?;
            let (ancho, alto, paso, vista) = elegir_nv12(&t).unwrap_or((0, 0, 0, (0, 0, 0, 0)));
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Decodificador { t, ancho, alto, paso, vista, n: 0 })
        }
    }

    /// Un fotograma H.264; devuelve el último fotograma completo en RGBA, si salió alguno.
    pub fn decodificar(&mut self, datos: &[u8]) -> Result<Option<(u32, u32, Vec<u8>)>> {
        preparar();
        let s = muestra(datos, self.n * 666_666, 666_666)?;
        self.n += 1;
        unsafe {
            self.t.ProcessInput(0, &s, 0)?;
        }
        let mut dims = (self.ancho, self.alto, self.paso, self.vista);
        let salida = vaciar(&self.t, |t| {
            dims = elegir_nv12(t)?;
            Ok(())
        })?;
        (self.ancho, self.alto, self.paso, self.vista) = dims;
        let Some((nv12, _)) = salida.into_iter().last() else { return Ok(None) };
        let paso = self.paso as usize;
        let (x0, y0, w, h) = (self.vista.0 as usize, self.vista.1 as usize, self.vista.2 as usize, self.vista.3 as usize);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        // Las filas pueden venir rellenas (paso ≥ ancho) y la altura alineada. Solo se pinta la vista (el recorte).
        let alto_alineado = (nv12.len() * 2 / 3) / paso.max(1);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x0 + x, y0 + y);
                let yy = nv12.get(fy * paso + fx).copied().unwrap_or(0) as f32;
                let uv = alto_alineado * paso + (fy / 2) * paso + (fx & !1);
                let u = nv12.get(uv).copied().unwrap_or(128) as f32 - 128.0;
                let v = nv12.get(uv + 1).copied().unwrap_or(128) as f32 - 128.0;
                let c = 1.164 * (yy - 16.0);
                let o = (y * w + x) * 4;
                rgba[o] = (c + 1.596 * v).clamp(0.0, 255.0) as u8;
                rgba[o + 1] = (c - 0.392 * u - 0.813 * v).clamp(0.0, 255.0) as u8;
                rgba[o + 2] = (c + 2.017 * u).clamp(0.0, 255.0) as u8;
                rgba[o + 3] = 255;
            }
        }
        Ok(Some((w as u32, h as u32, rgba)))
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Ida y vuelta por el H.264 de Windows: un degradado que se mueve.
    #[test]
    fn codifica_y_descodifica() {
        let (w, h) = (320u32, 240u32);
        let mut c = Codificador::nuevo(w, h, 15, 140_000).expect("codificador H.264 de Windows");
        let mut d = Decodificador::nuevo().expect("decodificador H.264 de Windows");
        let mut salidas = 0;
        let mut claves = 0;
        let mut pintados = 0;
        for k in 0..45u32 {
            let mut nv12 = vec![128u8; (w * h * 3 / 2) as usize];
            for y in 0..h {
                for x in 0..w {
                    nv12[(y * w + x) as usize] = ((x + y + k * 4) % 256) as u8;
                }
            }
            for (datos, clave) in c.codificar(&nv12, k == 20).expect("codificar") {
                salidas += 1;
                if clave {
                    claves += 1;
                    assert!(empieza_por_sps(&datos), "el clave lleva el SPS delante");
                }
                if let Some((dw, dh, rgba)) = d.decodificar(&datos).expect("decodificar") {
                    assert_eq!((dw, dh), (w, h));
                    assert_eq!(rgba.len(), (w * h * 4) as usize);
                    pintados += 1;
                }
            }
        }
        assert!(salidas >= 40, "salieron {salidas}");
        assert!(claves >= 2, "claves {claves} (el primero y el forzado)");
        assert!(pintados >= 30, "pintados {pintados}");
    }

    /// O334: un ancho que no es múltiplo de 16 (la pantalla del iPhone de pie) sale a su tamaño de verdad, sin las
    /// columnas de relleno de los macrobloques, y la columna del borde se parece a la de al lado (sin raya).
    #[test]
    fn pinta_el_recorte_y_no_el_relleno() {
        for (w, h) in [(590u32, 1280u32), (1280, 590)] {
            let mut c = Codificador::nuevo(w, h, 15, 800_000).expect("codificador H.264 de Windows");
            let mut d = Decodificador::nuevo().expect("decodificador H.264 de Windows");
            let mut pintados = 0;
            for k in 0..20u32 {
                // Gris medio liso: lo que no sea eso en el borde es relleno pintado.
                let nv12 = vec![128u8; (w * h * 3 / 2) as usize];
                for (datos, _) in c.codificar(&nv12, k == 0).expect("codificar") {
                    if let Some((dw, dh, rgba)) = d.decodificar(&datos).expect("decodificar") {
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
                }
            }
            assert!(pintados >= 10, "pintados {pintados} en {w}×{h}");
        }
    }

    /// Genera `pruebas/gris-590x1280.h264` y `pruebas/gris-1280x590.h264` (diez fotogramas de gris liso, el primero
    /// clave) con el codificador de Windows: los descodificadores de Linux y macOS se prueban con esos mismos bytes
    /// (O334). `cargo test --lib genera_muestras_de_recorte -- --ignored`.
    #[test]
    #[ignore]
    fn genera_muestras_de_recorte() {
        for (w, h) in [(590u32, 1280u32), (1280, 590)] {
            let mut c = Codificador::nuevo(w, h, 15, 200_000).expect("codificador H.264 de Windows");
            let mut flujo = Vec::new();
            for k in 0..10u32 {
                let nv12 = vec![128u8; (w * h * 3 / 2) as usize];
                for (datos, _) in c.codificar(&nv12, k == 0).expect("codificar") {
                    flujo.extend_from_slice(&datos);
                }
            }
            std::fs::create_dir_all("pruebas").unwrap();
            std::fs::write(format!("pruebas/gris-{w}x{h}.h264"), &flujo).unwrap();
        }
    }

    #[test]
    fn vista_valida_solo_si_cabe() {
        assert_eq!(vista_valida(0, 0, 590, 1280, 592, 1280), Some((0, 0, 590, 1280)));
        assert_eq!(vista_valida(0, 0, 593, 1280, 592, 1280), None);
        assert_eq!(vista_valida(-1, 0, 590, 1280, 592, 1280), None);
        assert_eq!(vista_valida(0, 0, 0, 1280, 592, 1280), None);
        assert_eq!(vista_valida(2, 4, 590, 1276, 592, 1280), Some((2, 4, 590, 1276)));
    }
}
