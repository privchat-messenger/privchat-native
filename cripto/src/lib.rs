//! Primitivas de PrivChat en Rust puro, para iOS (B1). La API de Rust es esta;
//! la frontera `extern "C"` para Kotlin/Native se anade encima cuando los
//! vectores (`src/bin/kat.rs`) coincidan con los de la JVM.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::ChaCha20Poly1305;
use ed25519_dalek::{Signer as EdSigner, Verifier as EdVerifier};
use hmac::{Hmac, Mac};
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, ExpandedSigningKey, MlDsa65, Signature, VerifyingKey};
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
#[allow(deprecated)]
use ml_kem::ExpandedKeyEncoding;
use ml_kem::{Decapsulate, KeyExport, Seed, TryKeyInit, B32};
use sha2::{Digest, Sha256};

pub mod db;
pub mod ffi;

pub type HmacSha256 = Hmac<Sha256>;

// ---------------- Hash y HMAC ----------------

pub fn sha256(datos: &[u8]) -> [u8; 32] {
    Sha256::digest(datos).into()
}

pub fn hmac_sha256(clave: &[u8], datos: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(clave).expect("HMAC admite cualquier clave");
    mac.update(datos);
    mac.finalize().into_bytes().into()
}

/// HKDF-SHA256 (RFC 5869), extract+expand, como `CryptoPrimitives.hkdf`.
pub fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8], longitud: usize) -> Vec<u8> {
    let h = hkdf::Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = vec![0u8; longitud];
    h.expand(info, &mut out).expect("longitud de HKDF valida");
    out
}

// ---------------- X25519 y Ed25519 ----------------

pub fn x25519_acordar(privada: &[u8; 32], publica_ajena: &[u8; 32]) -> [u8; 32] {
    let s = x25519_dalek::StaticSecret::from(*privada);
    s.diffie_hellman(&x25519_dalek::PublicKey::from(*publica_ajena)).to_bytes()
}

pub fn x25519_publica(privada: &[u8; 32]) -> [u8; 32] {
    x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*privada)).to_bytes()
}

pub fn ed25519_firmar(semilla: &[u8; 32], mensaje: &[u8]) -> [u8; 64] {
    let sk = ed25519_dalek::SigningKey::from_bytes(semilla);
    sk.sign(mensaje).to_bytes()
}

pub fn ed25519_verificar(publica: &[u8; 32], mensaje: &[u8], firma: &[u8; 64]) -> bool {
    match ed25519_dalek::VerifyingKey::from_bytes(publica) {
        Ok(vk) => vk.verify(mensaje, &ed25519_dalek::Signature::from_bytes(firma)).is_ok(),
        Err(_) => false,
    }
}

// ---------------- ChaCha20-Poly1305 ----------------

pub fn aead_cifrar(clave: &[u8; 32], nonce: &[u8; 12], aad: &[u8], claro: &[u8]) -> Vec<u8> {
    let c = ChaCha20Poly1305::new(clave.into());
    c.encrypt(nonce.into(), Payload { msg: claro, aad }).expect("cifrar no falla")
}

pub fn aead_descifrar(clave: &[u8; 32], nonce: &[u8; 12], aad: &[u8], cifrado: &[u8]) -> Option<Vec<u8>> {
    let c = ChaCha20Poly1305::new(clave.into());
    c.decrypt(nonce.into(), Payload { msg: cifrado, aad }).ok()
}

// ---------------- Argon2id ----------------

pub fn argon2id(frase: &[u8], salt: &[u8], memoria_kib: u32, iteraciones: u32, paralelismo: u32, longitud: usize) -> Vec<u8> {
    let params = argon2::Params::new(memoria_kib, iteraciones, paralelismo, Some(longitud)).expect("parametros");
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = vec![0u8; longitud];
    a.hash_password_into(frase, salt, &mut out).expect("argon2");
    out
}

// ---------------- ML-KEM-768 ----------------

pub const MLKEM_PK: usize = 1184;
pub const MLKEM_CT: usize = 1088;

fn dk_de_semilla(semilla: &[u8; 64]) -> DecapsulationKey {
    DecapsulationKey::from_seed(Seed::from(*semilla))
}

/// Reexpande la semilla `d‖z` (64 B) y devuelve la clave publica codificada (1184 B).
pub fn mlkem_publica_de_semilla(semilla: &[u8; 64]) -> Vec<u8> {
    dk_de_semilla(semilla).encapsulation_key().to_bytes().to_vec()
}

/// Encapsulado determinista (solo para vectores): `m` fijo en vez de aleatorio.
pub fn mlkem_encapsular_con_m(publica: &[u8], m: &[u8; 32]) -> (Vec<u8>, [u8; 32]) {
    let ek = EncapsulationKey::new_from_slice(publica).expect("clave publica ML-KEM");
    let (ct, ss) = ek.encapsulate_deterministic(&B32::from(*m));
    (ct.to_vec(), ss.0)
}

pub fn mlkem_decapsular_con_semilla(semilla: &[u8; 64], ct: &[u8]) -> [u8; 32] {
    let dk = dk_de_semilla(semilla);
    let c = Ciphertext::try_from(ct).expect("encapsulado de 1088 B");
    dk.decapsulate(&c).0
}

pub const MLKEM_DK_EXPANDIDA: usize = 2400;

/// La privada en la forma EXPANDIDA (2400 B): es como la guarda Bouncy Castle en
/// Android (`MlKem.generateKeyPair().privateKey`, la privada de las prekeys) y como
/// llega en una mudanza. iOS tiene que poder producirla y consumirla igual.
#[allow(deprecated)]
pub fn mlkem_expandida_de_semilla(semilla: &[u8; 64]) -> Vec<u8> {
    dk_de_semilla(semilla).to_expanded_bytes().to_vec()
}

#[allow(deprecated)]
pub fn mlkem_decapsular_expandida(dk: &[u8], ct: &[u8]) -> Option<[u8; 32]> {
    let enc = ml_kem::ExpandedDecapsulationKey::<ml_kem::MlKem768>::try_from(dk).ok()?;
    let dk = DecapsulationKey::from_expanded_bytes(&enc).ok()?;
    let c = Ciphertext::try_from(ct).ok()?;
    Some(dk.decapsulate(&c).0)
}

// ---------------- ML-DSA-65 ----------------

pub const MLDSA_PK: usize = 1952;
pub const MLDSA_FIRMA: usize = 3309;

fn sk_de_semilla(semilla: &[u8; 32]) -> ExpandedSigningKey<MlDsa65> {
    ExpandedSigningKey::<MlDsa65>::from_seed(&ml_dsa::B32::from(*semilla))
}

pub fn mldsa_publica_de_semilla(semilla: &[u8; 32]) -> Vec<u8> {
    sk_de_semilla(semilla).verifying_key().encode().to_vec()
}

/// Firma determinista (FIPS 204, variante sin aleatoriedad): la de los vectores.
pub fn mldsa_firmar_determinista(semilla: &[u8; 32], mensaje: &[u8]) -> Vec<u8> {
    let firma: Signature<MlDsa65> = sk_de_semilla(semilla).sign_deterministic(mensaje, b"").expect("firmar");
    firma.encode().to_vec()
}

/// Firma «hedged» (FIPS 204 por defecto): 32 bytes frescos del sistema en cada firma, como en la app.
pub fn mldsa_firmar(semilla: &[u8; 32], mensaje: &[u8]) -> Option<Vec<u8>> {
    let mut rnd = [0u8; 32];
    getrandom::fill(&mut rnd).ok()?;
    let sk = sk_de_semilla(semilla);
    let firma: Signature<MlDsa65> = sk.sign_internal(&[&[0u8, 0u8], mensaje], &ml_dsa::B32::from(rnd));
    Some(firma.encode().to_vec())
}

pub fn mldsa_verificar(publica: &[u8], mensaje: &[u8], firma: &[u8]) -> bool {
    let Ok(pk) = EncodedVerifyingKey::<MlDsa65>::try_from(publica) else { return false };
    let vk = VerifyingKey::<MlDsa65>::decode(&pk);
    let Ok(f) = EncodedSignature::<MlDsa65>::try_from(firma) else { return false };
    let Some(sig) = Signature::<MlDsa65>::decode(&f) else { return false };
    vk.verify_with_context(mensaje, b"", &sig)
}

pub fn hex(b: &[u8]) -> String {
    hex::encode(b)
}
