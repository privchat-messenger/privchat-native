/* La frontera C de privchat-codec2 (codec2-jni/src/lib.rs), para el cinterop de
 * Kotlin/Native en iOS (docs/diseno-codec2-voip.md §2, §7). Codifica y
 * descodifica voz Codec2 (modo 0 = 1300, 1 = 1200). Entra y sale PCM de 16 kHz
 * mono little-endian; el remuestreo a los 8 kHz de Codec2 se hace dentro.
 *
 * Las dos funciones que devuelven datos reservan memoria y la devuelven por
 * `out_len`; hay que liberarla con `privchat_codec2_free`. En iOS estos
 * simbolos viven dentro de libprivchat_arti.a (arti-jni los reexporta), la
 * unica biblioteca de Rust que se enlaza. */
#ifndef PRIVCHAT_CODEC2_H
#define PRIVCHAT_CODEC2_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

uint8_t *privchat_codec2_codificar(const uint8_t *pcm, size_t pcm_len, int32_t modo, size_t *out_len);
uint8_t *privchat_codec2_descodificar(const uint8_t *frames, size_t frames_len, int32_t modo, size_t *out_len);
int32_t privchat_codec2_duracion_ms(size_t frames_len, int32_t modo);
void privchat_codec2_free(uint8_t *ptr, size_t len);

#ifdef __cplusplus
}
#endif
#endif
