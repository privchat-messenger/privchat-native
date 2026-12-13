/* La frontera C de privchat-cripto (cripto/src/ffi.rs), para el cinterop de
 * Kotlin/Native en iOS. Solo bytes y longitudes: cada funcion escribe en el
 * buffer de salida que aporta quien llama y devuelve los bytes escritos, o
 * un negativo: -1 argumento invalido, -2 buffer pequeno, -3 fallo interno
 * (una etiqueta AEAD que no cuadra, por ejemplo). Las de verificar devuelven
 * 1 (verifica) o 0. */
#ifndef PRIVCHAT_CRIPTO_H
#define PRIVCHAT_CRIPTO_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int32_t pc_sha256(const uint8_t *datos, size_t n, uint8_t *salida, size_t cap);
int32_t pc_hmac_sha256(const uint8_t *clave, size_t nc, const uint8_t *datos, size_t nd, uint8_t *salida, size_t cap);
int32_t pc_hkdf(const uint8_t *ikm, size_t ni, const uint8_t *salt, size_t ns, const uint8_t *info, size_t nf, size_t longitud, uint8_t *salida, size_t cap);
int32_t pc_azar(uint8_t *salida, size_t n);

int32_t pc_x25519_publica(const uint8_t *privada32, uint8_t *salida, size_t cap);
int32_t pc_x25519_acordar(const uint8_t *privada32, const uint8_t *publica_ajena32, uint8_t *salida, size_t cap);
int32_t pc_ed25519_publica(const uint8_t *semilla32, uint8_t *salida, size_t cap);
int32_t pc_ed25519_firmar(const uint8_t *semilla32, const uint8_t *mensaje, size_t n, uint8_t *salida, size_t cap);
int32_t pc_ed25519_verificar(const uint8_t *publica32, const uint8_t *mensaje, size_t n, const uint8_t *firma64);

int32_t pc_aead_cifrar(const uint8_t *clave32, const uint8_t *nonce12, const uint8_t *aad, size_t na, const uint8_t *claro, size_t nc, uint8_t *salida, size_t cap);
int32_t pc_aead_descifrar(const uint8_t *clave32, const uint8_t *nonce12, const uint8_t *aad, size_t na, const uint8_t *cifrado, size_t nc, uint8_t *salida, size_t cap);

int32_t pc_argon2id(const uint8_t *frase, size_t nf, const uint8_t *salt, size_t ns, uint32_t memoria_kib, uint32_t iteraciones, uint32_t paralelismo, size_t longitud, uint8_t *salida, size_t cap);

int32_t pc_mlkem_publica_de_semilla(const uint8_t *semilla64, uint8_t *salida, size_t cap);
int32_t pc_mlkem_encapsular(const uint8_t *publica, size_t np, uint8_t *ct, size_t cap_ct, uint8_t *ss, size_t cap_ss);
int32_t pc_mlkem_decapsular(const uint8_t *semilla64, const uint8_t *ct, size_t nct, uint8_t *salida, size_t cap);
int32_t pc_mlkem_expandida_de_semilla(const uint8_t *semilla64, uint8_t *salida, size_t cap);
int32_t pc_mlkem_decapsular_expandida(const uint8_t *dk, size_t ndk, const uint8_t *ct, size_t nct, uint8_t *salida, size_t cap);

int32_t pc_mldsa_publica_de_semilla(const uint8_t *semilla32, uint8_t *salida, size_t cap);
int32_t pc_mldsa_firmar(const uint8_t *semilla32, const uint8_t *mensaje, size_t n, uint8_t *salida, size_t cap);
int32_t pc_mldsa_verificar(const uint8_t *publica, size_t np, const uint8_t *mensaje, size_t n, const uint8_t *firma, size_t nf);

/* El Almacen (SQLCipher 4): identificadores, nunca punteros. Argumentos y filas en el formato de db.rs. */
int32_t pc_db_abrir(const uint8_t *ruta, size_t nruta, const uint8_t *clave, size_t nclave, uint64_t *salida_handle); /* 0 ok, -4 clave mala */
int32_t pc_db_abrir_plano(const uint8_t *ruta, size_t nruta, uint64_t *salida_handle); /* SQLite en claro, solo lectura (MBTiles) */
int32_t pc_db_cerrar(uint64_t h);
int32_t pc_db_ejecutar(uint64_t h, const uint8_t *sql, size_t nsql, const uint8_t *args, size_t nargs);
int32_t pc_db_consultar(uint64_t h, const uint8_t *sql, size_t nsql, const uint8_t *args, size_t nargs); /* longitud del resultado */
int32_t pc_db_resultado(uint64_t h, uint8_t *salida, size_t cap);
int32_t pc_db_recifrar(uint64_t h, const uint8_t *clave, size_t nclave);
int32_t pc_db_error(uint64_t h, uint8_t *salida, size_t cap);

#ifdef __cplusplus
}
#endif
#endif
