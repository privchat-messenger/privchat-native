//! Los seis vectores de docs/diseno-multiplataforma.md §3.5, producidos con
//! BouncyCastle en la JVM: aqui tienen que salir los MISMOS bytes. Sale con 1
//! si alguno no cuadra. Es la compuerta de B1 (docs/diseno-apple.md §6.2).

use privchat_cripto::*;

fn h(b: &[u8]) -> String {
    hex(&sha256(b))
}

fn comprobar(nombre: &str, obtenido: &str, esperado: &str) -> bool {
    let ok = obtenido == esperado;
    println!("{} {}: {}", if ok { "OK  " } else { "MAL " }, nombre, obtenido);
    if !ok {
        println!("     esperado: {}", esperado);
    }
    ok
}

fn main() {
    let mut todo = true;

    // ML-KEM-768: semilla d‖z = 00 01 02 … 3f; m = 00 01 … 1f.
    let mut semilla = [0u8; 64];
    for (i, b) in semilla.iter_mut().enumerate() {
        *b = i as u8;
    }
    let pk = mlkem_publica_de_semilla(&semilla);
    todo &= comprobar("ML-KEM pk (1184 B) sha256", &h(&pk), "0b7934c83125c788995e2ba6bd761e33046b3e40571be53e023309a29f398cc9");
    let mut m = [0u8; 32];
    for (i, b) in m.iter_mut().enumerate() {
        *b = i as u8;
    }
    let (ct, ss) = mlkem_encapsular_con_m(&pk, &m);
    todo &= comprobar("ML-KEM ct (1088 B) sha256", &h(&ct), "39826fe40dc54a3fef68b7c228ed8fb22931012b6fa3bd3e7f204d54db0ac1e1");
    todo &= comprobar("ML-KEM ss", &hex(&ss), "42f558b0bc5d700a911b0fc67f62376f7aee4667f1969e03f18bdfdf3c59fbdc");
    let expandida = mlkem_expandida_de_semilla(&semilla);
    todo &= comprobar("ML-KEM expandida (2400 B) decapsula igual", &hex(&mlkem_decapsular_expandida(&expandida, &ct).unwrap_or([0; 32])), &hex(&ss));
    let ss2 = mlkem_decapsular_con_semilla(&semilla, &ct);
    todo &= comprobar("ML-KEM decapsular = ss", &hex(&ss2), &hex(&ss));

    // ML-DSA-65: semilla 2a×32, firma determinista de "PrivChat vector 1".
    let semilla_dsa = [0x2au8; 32];
    let pk_dsa = mldsa_publica_de_semilla(&semilla_dsa);
    todo &= comprobar("ML-DSA pk (1952 B) sha256", &h(&pk_dsa), "b7acce2ddb11f8cc1aa46e2bafac6eacfa2b732ef192bd636ad8d3a56d649c66");
    let firma = mldsa_firmar_determinista(&semilla_dsa, b"PrivChat vector 1");
    todo &= comprobar(&format!("ML-DSA firma ({} B) sha256", firma.len()), &h(&firma), "caff16155d7b766b6e60a76555d9d128f1ee1332399f663ff54390ee90876705");
    todo &= comprobar("ML-DSA verifica la determinista", &mldsa_verificar(&pk_dsa, b"PrivChat vector 1", &firma).to_string(), "true");
    // La hedged (la que usa la app) no es un vector, pero tiene que verificar con la misma publica.
    let hedged = mldsa_firmar(&semilla_dsa, b"PrivChat vector 1").expect("azar");
    todo &= comprobar("ML-DSA verifica la hedged", &mldsa_verificar(&pk_dsa, b"PrivChat vector 1", &hedged).to_string(), "true");
    todo &= comprobar("ML-DSA hedged distinta de la determinista", &(hedged != firma).to_string(), "true");

    // X25519, RFC 7748 §6.1.
    let a: [u8; 32] = hex::decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap().try_into().unwrap();
    let b_pub: [u8; 32] = hex::decode("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f").unwrap().try_into().unwrap();
    todo &= comprobar("X25519 compartido", &hex(&x25519_acordar(&a, &b_pub)), "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");

    // HKDF-SHA256, RFC 5869 caso 1.
    let ikm = [0x0bu8; 22];
    let salt: Vec<u8> = (0u8..=0x0c).collect();
    let info: Vec<u8> = (0xf0u8..=0xf9).collect();
    todo &= comprobar("HKDF okm", &hex(&hkdf(&ikm, &salt, &info, 42)), "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");

    // ChaCha20-Poly1305, RFC 8439 §2.8.2.
    let clave: [u8; 32] = (0x80u8..=0x9f).collect::<Vec<u8>>().try_into().unwrap();
    let nonce: [u8; 12] = [7, 0, 0, 0, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47];
    let aad = [0x50u8, 0x51, 0x52, 0x53, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7];
    let claro = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let cifrado = aead_cifrar(&clave, &nonce, &aad, claro);
    todo &= comprobar("ChaCha20-Poly1305 tag", &hex(&cifrado[cifrado.len() - 16..]), "1ae10b594f09e26a7e902ecbd0600691");
    todo &= comprobar("ChaCha20-Poly1305 descifra", &aead_descifrar(&clave, &nonce, &aad, &cifrado).map(|v| v == claro).unwrap_or(false).to_string(), "true");

    // Argon2id, los dos juegos de parametros de la casa.
    let salt_a = [0x11u8; 16];
    todo &= comprobar("Argon2id 64 MiB t=3 p=2", &hex(&argon2id(b"1234", &salt_a, 64 * 1024, 3, 2, 32)), "9c6c9eb6d1294f789b96642f690088e381ad31ece7511f4fb98a9ee93ded2939");
    todo &= comprobar("Argon2id 128 MiB t=4 p=2", &hex(&argon2id(b"1234", &salt_a, 128 * 1024, 4, 2, 32)), "f02247a1f5ac6edce4354d5fa6fb7e28484a82c95a87818993cc24fba0781cbd");

    println!("{}", if todo { "TODOS LOS VECTORES COINCIDEN" } else { "HAY VECTORES QUE NO COINCIDEN" });
    std::process::exit(if todo { 0 } else { 1 });
}
