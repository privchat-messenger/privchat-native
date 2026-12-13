//! La frontera `extern "C"` para Kotlin/Native (cinterop con `privchat_cripto.h`).
//!
//! Misma regla que la frontera JNI de arti (docs/diseno-multiplataforma.md
//! §3.7): solo cruzan bytes y longitudes. Cada funcion escribe en un buffer
//! que aporta quien llama, con su capacidad, y devuelve cuantos bytes ha
//! escrito o un negativo si algo no cuadra. Nunca reserva memoria que el otro
//! lado tenga que liberar, y nunca lanza: un panico de Rust no puede cruzar
//! a C, asi que todo va dentro de `catch_unwind`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;
use zeroize::Zeroizing;

// Lote de endurecimiento, punto 5: lo que sale de HKDF, Argon2id, un acuerdo
// X25519 o un desencapsulado ML-KEM es material de clave. Se copia al buffer
// de quien llama (Kotlin/Native, que lo borra por su lado) y el `Vec` o el
// array de Rust se pone a ceros al caer, en vez de quedarse en el monton
// hasta que alguien lo pise.

const ERR_ARGUMENTO: i32 = -1;
const ERR_CAPACIDAD: i32 = -2;
const ERR_FALLO: i32 = -3;

/// Copia `datos` en `salida` si cabe; devuelve la longitud o ERR_CAPACIDAD.
unsafe fn volcar(datos: &[u8], salida: *mut u8, capacidad: usize) -> i32 {
    if salida.is_null() {
        return ERR_ARGUMENTO;
    }
    if datos.len() > capacidad {
        return ERR_CAPACIDAD;
    }
    std::ptr::copy_nonoverlapping(datos.as_ptr(), salida, datos.len());
    datos.len() as i32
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

fn fijo<const N: usize>(b: &[u8]) -> Option<&[u8; N]> {
    b.try_into().ok()
}

macro_rules! seguro {
    ($cuerpo:expr) => {
        match catch_unwind(AssertUnwindSafe(|| $cuerpo)) {
            Ok(v) => v,
            Err(_) => ERR_FALLO,
        }
    };
}

// ---------------- Hash, HMAC, HKDF, azar ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_sha256(datos: *const u8, n: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(d) = tramo(datos, n) else { return ERR_ARGUMENTO };
        volcar(&crate::sha256(d), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_hmac_sha256(clave: *const u8, nc: usize, datos: *const u8, nd: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(k), Some(d)) = (tramo(clave, nc), tramo(datos, nd)) else { return ERR_ARGUMENTO };
        volcar(&crate::hmac_sha256(k, d), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_hkdf(ikm: *const u8, ni: usize, salt: *const u8, ns: usize, info: *const u8, nf: usize, longitud: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(i), Some(s), Some(f)) = (tramo(ikm, ni), tramo(salt, ns), tramo(info, nf)) else { return ERR_ARGUMENTO };
        if longitud > 255 * 32 {
            return ERR_ARGUMENTO;
        }
        volcar(&Zeroizing::new(crate::hkdf(i, s, f, longitud)), salida, cap)
    })
}

/// Bytes aleatorios del generador del sistema (en iOS, `SecRandomCopyBytes` por `getrandom`).
#[no_mangle]
pub unsafe extern "C" fn pc_azar(salida: *mut u8, n: usize) -> i32 {
    seguro!({
        if salida.is_null() {
            return ERR_ARGUMENTO;
        }
        let buf = slice::from_raw_parts_mut(salida, n);
        match getrandom::fill(buf) {
            Ok(()) => n as i32,
            Err(_) => ERR_FALLO,
        }
    })
}

// ---------------- X25519 / Ed25519 ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_x25519_publica(privada: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(p) = tramo(privada, 32).and_then(fijo::<32>) else { return ERR_ARGUMENTO };
        volcar(&crate::x25519_publica(p), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_x25519_acordar(privada: *const u8, publica_ajena: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(p), Some(q)) = (tramo(privada, 32).and_then(fijo::<32>), tramo(publica_ajena, 32).and_then(fijo::<32>)) else { return ERR_ARGUMENTO };
        volcar(&*Zeroizing::new(crate::x25519_acordar(p, q)), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_ed25519_publica(semilla: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(s) = tramo(semilla, 32).and_then(fijo::<32>) else { return ERR_ARGUMENTO };
        let pk = ed25519_dalek::SigningKey::from_bytes(s).verifying_key().to_bytes();
        volcar(&pk, salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_ed25519_firmar(semilla: *const u8, mensaje: *const u8, n: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(s), Some(m)) = (tramo(semilla, 32).and_then(fijo::<32>), tramo(mensaje, n)) else { return ERR_ARGUMENTO };
        volcar(&crate::ed25519_firmar(s, m), salida, cap)
    })
}

/// 1 verifica, 0 no verifica, negativo argumento invalido.
#[no_mangle]
pub unsafe extern "C" fn pc_ed25519_verificar(publica: *const u8, mensaje: *const u8, n: usize, firma: *const u8) -> i32 {
    seguro!({
        let (Some(p), Some(m), Some(f)) = (tramo(publica, 32).and_then(fijo::<32>), tramo(mensaje, n), tramo(firma, 64).and_then(fijo::<64>)) else { return ERR_ARGUMENTO };
        crate::ed25519_verificar(p, m, f) as i32
    })
}

// ---------------- ChaCha20-Poly1305 ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_aead_cifrar(clave: *const u8, nonce: *const u8, aad: *const u8, na: usize, claro: *const u8, nc: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(k), Some(nn), Some(a), Some(c)) = (tramo(clave, 32).and_then(fijo::<32>), tramo(nonce, 12).and_then(fijo::<12>), tramo(aad, na), tramo(claro, nc)) else { return ERR_ARGUMENTO };
        volcar(&crate::aead_cifrar(k, nn, a, c), salida, cap)
    })
}

/// Negativo si la etiqueta no cuadra (ERR_FALLO) o los argumentos no valen.
#[no_mangle]
pub unsafe extern "C" fn pc_aead_descifrar(clave: *const u8, nonce: *const u8, aad: *const u8, na: usize, cifrado: *const u8, nc: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(k), Some(nn), Some(a), Some(c)) = (tramo(clave, 32).and_then(fijo::<32>), tramo(nonce, 12).and_then(fijo::<12>), tramo(aad, na), tramo(cifrado, nc)) else { return ERR_ARGUMENTO };
        match crate::aead_descifrar(k, nn, a, c) {
            Some(claro) => volcar(&claro, salida, cap),
            None => ERR_FALLO,
        }
    })
}

// ---------------- Argon2id ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_argon2id(frase: *const u8, nf: usize, salt: *const u8, ns: usize, memoria_kib: u32, iteraciones: u32, paralelismo: u32, longitud: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(f), Some(s)) = (tramo(frase, nf), tramo(salt, ns)) else { return ERR_ARGUMENTO };
        if longitud == 0 || longitud > 1024 || memoria_kib < 8 || iteraciones == 0 || paralelismo == 0 {
            return ERR_ARGUMENTO;
        }
        volcar(&Zeroizing::new(crate::argon2id(f, s, memoria_kib, iteraciones, paralelismo, longitud)), salida, cap)
    })
}

// ---------------- ML-KEM-768 ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_mlkem_publica_de_semilla(semilla: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(s) = tramo(semilla, 64).and_then(fijo::<64>) else { return ERR_ARGUMENTO };
        volcar(&crate::mlkem_publica_de_semilla(s), salida, cap)
    })
}

/// Encapsula con `m` aleatorio del sistema. Escribe ct (1088) en `ct` y el secreto (32) en `ss`.
#[no_mangle]
pub unsafe extern "C" fn pc_mlkem_encapsular(publica: *const u8, np: usize, ct: *mut u8, cap_ct: usize, ss: *mut u8, cap_ss: usize) -> i32 {
    seguro!({
        let Some(p) = tramo(publica, np) else { return ERR_ARGUMENTO };
        if p.len() != crate::MLKEM_PK {
            return ERR_ARGUMENTO;
        }
        let mut m = [0u8; 32];
        if getrandom::fill(&mut m).is_err() {
            return ERR_FALLO;
        }
        let (c, s) = crate::mlkem_encapsular_con_m(p, &m);
        let s = Zeroizing::new(s);
        let r = volcar(&c, ct, cap_ct);
        if r < 0 {
            return r;
        }
        volcar(&*s, ss, cap_ss)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_mlkem_decapsular(semilla: *const u8, ct: *const u8, nct: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(s), Some(c)) = (tramo(semilla, 64).and_then(fijo::<64>), tramo(ct, nct)) else { return ERR_ARGUMENTO };
        if c.len() != crate::MLKEM_CT {
            return ERR_ARGUMENTO;
        }
        volcar(&*Zeroizing::new(crate::mlkem_decapsular_con_semilla(s, c)), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_mlkem_expandida_de_semilla(semilla: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(s) = tramo(semilla, 64).and_then(fijo::<64>) else { return ERR_ARGUMENTO };
        volcar(&crate::mlkem_expandida_de_semilla(s), salida, cap)
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_mlkem_decapsular_expandida(dk: *const u8, ndk: usize, ct: *const u8, nct: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(d), Some(c)) = (tramo(dk, ndk), tramo(ct, nct)) else { return ERR_ARGUMENTO };
        match crate::mlkem_decapsular_expandida(d, c) {
            Some(ss) => volcar(&*Zeroizing::new(ss), salida, cap),
            None => ERR_ARGUMENTO,
        }
    })
}

// ---------------- ML-DSA-65 ----------------

#[no_mangle]
pub unsafe extern "C" fn pc_mldsa_publica_de_semilla(semilla: *const u8, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let Some(s) = tramo(semilla, 32).and_then(fijo::<32>) else { return ERR_ARGUMENTO };
        volcar(&crate::mldsa_publica_de_semilla(s), salida, cap)
    })
}

/// Firma «hedged» (FIPS 204 por defecto): aleatoriedad fresca del sistema en cada firma.
#[no_mangle]
pub unsafe extern "C" fn pc_mldsa_firmar(semilla: *const u8, mensaje: *const u8, n: usize, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        let (Some(s), Some(m)) = (tramo(semilla, 32).and_then(fijo::<32>), tramo(mensaje, n)) else { return ERR_ARGUMENTO };
        match crate::mldsa_firmar(s, m) {
            Some(f) => volcar(&f, salida, cap),
            None => ERR_FALLO,
        }
    })
}

/// 1 verifica, 0 no verifica.
#[no_mangle]
pub unsafe extern "C" fn pc_mldsa_verificar(publica: *const u8, np: usize, mensaje: *const u8, n: usize, firma: *const u8, nf: usize) -> i32 {
    seguro!({
        let (Some(p), Some(m), Some(f)) = (tramo(publica, np), tramo(mensaje, n), tramo(firma, nf)) else { return ERR_ARGUMENTO };
        crate::mldsa_verificar(p, m, f) as i32
    })
}

// ---------------- El Almacen (SQLCipher por rusqlite, db.rs) ----------------

use std::sync::Mutex as MutexStd;

/// El ultimo error de una apertura fallida (no hay identificador al que colgarlo).
fn error_de_apertura() -> &'static MutexStd<String> {
    static E: std::sync::OnceLock<MutexStd<String>> = std::sync::OnceLock::new();
    E.get_or_init(|| MutexStd::new(String::new()))
}

unsafe fn texto<'a>(p: *const u8, n: usize) -> Option<&'a str> {
    std::str::from_utf8(tramo(p, n)?).ok()
}

/// 0 si abre; ERR_CLAVE (-4) si la passphrase no es la que cifro la base; ERR_FALLO otro fallo.
#[no_mangle]
pub unsafe extern "C" fn pc_db_abrir(ruta: *const u8, nruta: usize, clave: *const u8, nclave: usize, salida: *mut u64) -> i32 {
    seguro!({
        let (Some(r), Some(c)) = (texto(ruta, nruta), texto(clave, nclave)) else { return ERR_ARGUMENTO };
        if salida.is_null() {
            return ERR_ARGUMENTO;
        }
        match crate::db::abrir(r, c) {
            Ok(h) => {
                *salida = h;
                0
            }
            Err((clave_mala, mensaje)) => {
                if let Ok(mut e) = error_de_apertura().lock() {
                    *e = mensaje;
                }
                if clave_mala { crate::db::ERR_CLAVE } else { ERR_FALLO }
            }
        }
    })
}

/// Abre un SQLite en claro y de solo lectura (un MBTiles importado,
/// docs/diseno-lugar-en-mapa.md §7.1). 0 si abre; ERR_FALLO si no es una base
/// legible (el motivo, con `pc_db_error(0)` como en `pc_db_abrir`).
#[no_mangle]
pub unsafe extern "C" fn pc_db_abrir_plano(ruta: *const u8, nruta: usize, salida: *mut u64) -> i32 {
    seguro!({
        let Some(r) = texto(ruta, nruta) else { return ERR_ARGUMENTO };
        if salida.is_null() {
            return ERR_ARGUMENTO;
        }
        match crate::db::abrir_solo_lectura(r) {
            Ok(h) => {
                *salida = h;
                0
            }
            Err(mensaje) => {
                if let Ok(mut e) = error_de_apertura().lock() {
                    *e = mensaje;
                }
                ERR_FALLO
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn pc_db_cerrar(h: u64) -> i32 {
    seguro!(if crate::db::cerrar(h) { 0 } else { ERR_ARGUMENTO })
}

unsafe fn con_base(h: u64, f: impl FnOnce(&mut crate::db::Base) -> i32) -> i32 {
    let Some(b) = crate::db::base(h) else { return ERR_ARGUMENTO };
    let Ok(mut b) = b.lock() else { return ERR_FALLO };
    f(&mut b)
}

#[no_mangle]
pub unsafe extern "C" fn pc_db_ejecutar(h: u64, sql: *const u8, nsql: usize, args: *const u8, nargs: usize) -> i32 {
    seguro!({
        let (Some(s), Some(a)) = (texto(sql, nsql), tramo(args, nargs)) else { return ERR_ARGUMENTO };
        let Some(valores) = crate::db::argumentos(a) else { return ERR_ARGUMENTO };
        con_base(h, |b| match crate::db::ejecutar(b, s, valores) {
            Ok(()) => 0,
            Err(e) => {
                b.error = e.to_string();
                ERR_FALLO
            }
        })
    })
}

/// Ejecuta la consulta y devuelve la longitud del resultado, que se recoge con `pc_db_resultado`.
#[no_mangle]
pub unsafe extern "C" fn pc_db_consultar(h: u64, sql: *const u8, nsql: usize, args: *const u8, nargs: usize) -> i32 {
    seguro!({
        let (Some(s), Some(a)) = (texto(sql, nsql), tramo(args, nargs)) else { return ERR_ARGUMENTO };
        let Some(valores) = crate::db::argumentos(a) else { return ERR_ARGUMENTO };
        con_base(h, |b| match crate::db::consultar(b, s, valores) {
            Ok(n) if n <= i32::MAX as usize => n as i32,
            Ok(_) => ERR_CAPACIDAD,
            Err(e) => {
                b.error = e.to_string();
                ERR_FALLO
            }
        })
    })
}

/// Copia el ultimo resultado y lo suelta.
#[no_mangle]
pub unsafe extern "C" fn pc_db_resultado(h: u64, salida: *mut u8, cap: usize) -> i32 {
    seguro!(con_base(h, |b| {
        let r = volcar(&b.resultado, salida, cap);
        if r >= 0 {
            b.resultado = Vec::new();
        }
        r
    }))
}

#[no_mangle]
pub unsafe extern "C" fn pc_db_recifrar(h: u64, clave: *const u8, nclave: usize) -> i32 {
    seguro!({
        let Some(c) = texto(clave, nclave) else { return ERR_ARGUMENTO };
        con_base(h, |b| match crate::db::recifrar(b, c) {
            Ok(()) => 0,
            Err(e) => {
                b.error = e.to_string();
                ERR_FALLO
            }
        })
    })
}

/// El ultimo mensaje de error de esa base (o de la ultima apertura fallida si h = 0).
#[no_mangle]
pub unsafe extern "C" fn pc_db_error(h: u64, salida: *mut u8, cap: usize) -> i32 {
    seguro!({
        if h == 0 {
            let Ok(e) = error_de_apertura().lock() else { return ERR_FALLO };
            return volcar(e.as_bytes(), salida, cap);
        }
        con_base(h, |b| volcar(b.error.as_bytes(), salida, cap))
    })
}
