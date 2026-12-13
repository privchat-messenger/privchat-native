/* PrivChat — texto a voz en el aparato para «Escuchar la traducción»
 * (docs/diseno-traduccion-chats.md §4.3, F3). Una sola API con tres motores
 * detrás, según la plataforma:
 *
 *   - sherpa.cpp (Linux, Android): sherpa-onnx (Apache-2.0) con Supertonic-3
 *     (pesos OpenRAIL-M). CON paquete: los ficheros del modelo llegan ya
 *     descifrados, por memoria (pc_habla_poner), y NUNCA se escriben en disco.
 *   - sapi.cpp (Windows): las voces instaladas del sistema (SAPI 5 y OneCore).
 *   - apple.mm (macOS): AVSpeechSynthesizer, las voces del sistema.
 *
 * En los tres, el audio sale como PCM en memoria: esta biblioteca no escribe
 * ficheros, no abre sockets y no hace sonar nada.
 *
 * Frontera nativa (misma regla que arti-jni, traductor-jni y voz-jni): lo que
 * se devuelve no es un puntero sino un identificador.
 */
#ifndef PRIVCHAT_HABLA_H_
#define PRIVCHAT_HABLA_H_

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 1 si este motor necesita el paquete descargado (sherpa); 0 si usa las voces
 * del sistema. */
int pc_habla_con_paquete(void);

/* 1 si hay voz para este idioma (dos letras, «es»). Con paquete: los idiomas
 * del modelo. Del sistema: si hay una voz instalada AHORA. */
int pc_habla_admite(const char *idioma);

/* Solo con paquete: deja un fichero del modelo para la carga siguiente. Copia
 * los bytes. nombre: los de ModelosConocidos («habla.json», «habla.vector»…).
 * Devuelve 1, o 0 si no cabe o el nombre no es de los conocidos. */
int pc_habla_poner(const char *nombre, const uint8_t *datos, size_t n);

/* Monta el motor con lo puesto y olvida los ficheros. Identificador > 0, o 0
 * si falla (motivo en err). Solo cabe UNO cargado. Los del sistema no cargan
 * nada y devuelven siempre 1. */
int64_t pc_habla_cargar(int hilos, char *err, size_t n_err);

/* Sintetiza texto (UTF-8) en el idioma dado. Devuelve PCM mono en [-1, 1]
 * (liberar con pc_habla_liberar), con el número de muestras y la frecuencia.
 * NULL si falla o si se canceló (err = "cancelado"). Bloquea; una síntesis a
 * la vez en todo el proceso. */
float *pc_habla_sintetizar(int64_t id, const char *texto, const char *idioma,
                           int32_t *n_muestras, int32_t *frecuencia,
                           char *err, size_t n_err);

void pc_habla_liberar(float *pcm);

/* Pide abandonar la síntesis en curso (desde cualquier hilo). */
void pc_habla_cancelar(void);

/* Suelta el motor. Devuelve 1 si existía. */
int pc_habla_soltar(int64_t id);

#ifdef __cplusplus
}
#endif
#endif
