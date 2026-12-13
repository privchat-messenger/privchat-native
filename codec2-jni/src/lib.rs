//! Codec2 para la nota de voz por la malla (docs/diseno-codec2-voip.md §2).
//!
//! La capa de arriba (`:nucleo`) graba PCM de 16 kHz mono (la misma tasa que
//! las notas Opus) y aquí se **remuestrea a los 8 kHz de Codec2**, se codifica,
//! y al revés al descodificar. Así el resto de la app no sabe que Codec2 vive
//! en 8 kHz: le entra y le sale PCM de 16 kHz, como a Opus.
//!
//! Dos modos, los que trae el puerto Rust `codec2` bajo MIT: **1300** (por
//! defecto) y **1200**. No hay 700C en el puerto; usarlo exigiría `libcodec2`
//! en C bajo LGPL, que reabre el problema de licencia en iPhone (§7 del
//! diseño). Aquí no se usa.
//!
//! La frontera es deliberadamente mínima: bytes entran, bytes salen, sin
//! handles ni estado global. Cada llamada crea su propio `Codec2` y lo suelta;
//! una nota de ≤ 30 s se codifica en pocos milisegundos, así que no compensa
//! cachear nada ni arriesgar estado compartido entre hilos.

use codec2::{Codec2, Codec2Mode};

const MODO_1300: i32 = 0;
const MODO_1200: i32 = 1;

fn modo_de(m: i32) -> Codec2Mode {
    match m {
        MODO_1200 => Codec2Mode::MODE_1200,
        _ => Codec2Mode::MODE_1300,
    }
}

/// Remuestreo 16 kHz → 8 kHz: filtro de media móvil de 2 (antialias pobre pero
/// suficiente para voz de Codec2, que ya recorta por encima de 3,4 kHz) y toma
/// una de cada dos muestras. Devuelve la mitad de muestras.
fn bajar_16_a_8(pcm16: &[i16]) -> Vec<i16> {
    let n = pcm16.len() / 2;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = pcm16[2 * i] as i32;
        let b = pcm16[2 * i + 1] as i32;
        out.push(((a + b) / 2) as i16);
    }
    out
}

/// Remuestreo 8 kHz → 16 kHz: interpolación lineal (duplica y promedia). Mete
/// dos muestras por cada una: la original y la media con la siguiente.
fn subir_8_a_16(pcm8: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(pcm8.len() * 2);
    for i in 0..pcm8.len() {
        let a = pcm8[i] as i32;
        let b = if i + 1 < pcm8.len() { pcm8[i + 1] as i32 } else { a };
        out.push(a as i16);
        out.push(((a + b) / 2) as i16);
    }
    out
}

/// Codifica PCM de 16 kHz mono (little-endian en `pcm16_bytes`) a tramas Codec2.
/// La última trama parcial se rellena con ceros. Devuelve los bytes de las
/// tramas concatenadas (cada trama son `bits_per_frame` redondeado a bytes).
fn codificar(pcm16_bytes: &[u8], modo: i32) -> Vec<u8> {
    let pcm16: Vec<i16> = pcm16_bytes
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let pcm8 = bajar_16_a_8(&pcm16);
    let mut c2 = Codec2::new(modo_de(modo));
    let spf = c2.samples_per_frame();
    let bpf = (c2.bits_per_frame() + 7) / 8;
    let mut salida = Vec::with_capacity((pcm8.len() / spf + 1) * bpf);
    let mut packed = vec![0u8; bpf];
    let mut trama = vec![0i16; spf];
    let mut i = 0;
    while i < pcm8.len() {
        let fin = (i + spf).min(pcm8.len());
        for s in trama.iter_mut() {
            *s = 0;
        }
        trama[..(fin - i)].copy_from_slice(&pcm8[i..fin]);
        c2.encode(&mut packed, &trama);
        salida.extend_from_slice(&packed);
        i += spf;
    }
    salida
}

/// Descodifica tramas Codec2 a PCM de 16 kHz mono (little-endian). Las tramas
/// incompletas al final se ignoran.
fn descodificar(frames: &[u8], modo: i32) -> Vec<u8> {
    let mut c2 = Codec2::new(modo_de(modo));
    let spf = c2.samples_per_frame();
    let bpf = (c2.bits_per_frame() + 7) / 8;
    let mut pcm8 = Vec::with_capacity((frames.len() / bpf) * spf);
    let mut samps = vec![0i16; spf];
    for packed in frames.chunks_exact(bpf) {
        c2.decode(&mut samps, packed);
        pcm8.extend_from_slice(&samps);
    }
    let pcm16 = subir_8_a_16(&pcm8);
    let mut out = Vec::with_capacity(pcm16.len() * 2);
    for s in pcm16 {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Cuántos milisegundos de voz representan estos bytes de tramas, para pintar
/// la burbuja sin descodificar. 40 ms por trama en 1300/1200 (320 muestras a
/// 8 kHz).
fn duracion_ms(frames_len: usize, modo: i32) -> i32 {
    let c2 = Codec2::new(modo_de(modo));
    let bpf = (c2.bits_per_frame() + 7) / 8;
    let ms_trama = c2.samples_per_frame() as f64 / 8.0; // muestras / 8 kHz * 1000
    ((frames_len / bpf) as f64 * ms_trama) as i32
}

// ---------------------------------------------------------------- JNI (Android, JVM)

#[cfg(feature = "jni")]
mod jni_frontera {
    use super::*;
    use jni::objects::{JByteArray, JClass};
    use jni::sys::{jbyteArray, jint};
    use jni::JNIEnv;

    #[no_mangle]
    pub extern "system" fn Java_es_secureaudit_p2pmsg_audio_Codec2Nativo_nativeCodificar<'a>(
        mut env: JNIEnv<'a>,
        _class: JClass<'a>,
        pcm16: JByteArray<'a>,
        modo: jint,
    ) -> jbyteArray {
        let entrada = match env.convert_byte_array(&pcm16) {
            Ok(v) => v,
            Err(_) => return std::ptr::null_mut(),
        };
        let salida = codificar(&entrada, modo);
        match env.byte_array_from_slice(&salida) {
            Ok(a) => a.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_es_secureaudit_p2pmsg_audio_Codec2Nativo_nativeDescodificar<'a>(
        mut env: JNIEnv<'a>,
        _class: JClass<'a>,
        frames: JByteArray<'a>,
        modo: jint,
    ) -> jbyteArray {
        let entrada = match env.convert_byte_array(&frames) {
            Ok(v) => v,
            Err(_) => return std::ptr::null_mut(),
        };
        let salida = descodificar(&entrada, modo);
        match env.byte_array_from_slice(&salida) {
            Ok(a) => a.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_es_secureaudit_p2pmsg_audio_Codec2Nativo_nativeDuracionMs(
        _env: JNIEnv,
        _class: JClass,
        frames_len: jint,
        modo: jint,
    ) -> jint {
        duracion_ms(frames_len.max(0) as usize, modo)
    }
}

// ---------------------------------------------------------------- C (iOS, Kotlin/Native)
//
// Interfaz extern "C" minimalista: el llamante pasa un puntero y un largo, y
// recibe un puntero recién reservado más su largo por un out-param. Debe
// devolver la memoria con `privchat_codec2_free`. Igual contrato que usaría
// `capi.rs` de arti para iOS.

/// Codifica PCM 16 kHz LE. Devuelve puntero a los bytes de tramas (o null) y
/// pone su largo en `*out_len`. Liberar con [privchat_codec2_free].
#[no_mangle]
pub extern "C" fn privchat_codec2_codificar(
    pcm: *const u8,
    pcm_len: usize,
    modo: i32,
    out_len: *mut usize,
) -> *mut u8 {
    if pcm.is_null() || out_len.is_null() {
        return std::ptr::null_mut();
    }
    let entrada = unsafe { std::slice::from_raw_parts(pcm, pcm_len) };
    let mut salida = codificar(entrada, modo).into_boxed_slice();
    let ptr = salida.as_mut_ptr();
    unsafe {
        *out_len = salida.len();
    }
    std::mem::forget(salida);
    ptr
}

/// Descodifica tramas a PCM 16 kHz LE. Mismo contrato que arriba.
#[no_mangle]
pub extern "C" fn privchat_codec2_descodificar(
    frames: *const u8,
    frames_len: usize,
    modo: i32,
    out_len: *mut usize,
) -> *mut u8 {
    if frames.is_null() || out_len.is_null() {
        return std::ptr::null_mut();
    }
    let entrada = unsafe { std::slice::from_raw_parts(frames, frames_len) };
    let mut salida = descodificar(entrada, modo).into_boxed_slice();
    let ptr = salida.as_mut_ptr();
    unsafe {
        *out_len = salida.len();
    }
    std::mem::forget(salida);
    ptr
}

#[no_mangle]
pub extern "C" fn privchat_codec2_duracion_ms(frames_len: usize, modo: i32) -> i32 {
    duracion_ms(frames_len, modo)
}

/// Libera lo que devolvieron las dos funciones de arriba.
#[no_mangle]
pub extern "C" fn privchat_codec2_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        unsafe {
            drop(Vec::from_raw_parts(ptr, len, len));
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ida_y_vuelta_conserva_la_duracion() {
        // 1 s de 16 kHz = 16000 muestras = 32000 bytes. Una onda senoidal.
        let mut pcm = Vec::new();
        for i in 0..16000 {
            let v = ((i as f64 * 0.1).sin() * 8000.0) as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        let frames = codificar(&pcm, MODO_1300);
        // 1 s a 8 kHz = 8000 muestras / 320 por trama (40 ms) = 25 tramas * 7 B.
        assert_eq!(frames.len(), 25 * 7, "1 s @ 1300 son 25 tramas de 7 B");
        assert!((duracion_ms(frames.len(), MODO_1300) - 1000).abs() <= 20);
        let pcm2 = descodificar(&frames, MODO_1300);
        // Vuelve a 16 kHz: mismo número de muestras (± una trama).
        assert!((pcm2.len() as i64 - pcm.len() as i64).abs() <= 320 * 2 * 2);
    }

    #[test]
    fn modo_1200_tiene_tramas_de_6_bytes() {
        let pcm = vec![0u8; 32000];
        let frames = codificar(&pcm, MODO_1200);
        assert_eq!(frames.len() % 6, 0, "1200 son 6 B por trama");
    }
}
