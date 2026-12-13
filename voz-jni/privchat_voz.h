/* PrivChat — envoltura C mínima de whisper.cpp (MIT) para transcribir notas
 * de voz en el aparato (docs/diseno-traduccion-chats.md §9).
 *
 * Todo entra y sale por memoria: el modelo de Whisper y el detector de voz
 * (Silero VAD, MIT) llegan ya descifrados desde el ContentVault y NUNCA se
 * escriben en disco; el audio llega como PCM. Esta biblioteca no abre
 * ficheros ni sockets, y solo usa la CPU.
 *
 * Frontera nativa (misma regla que arti-jni y traductor-jni): lo que se
 * devuelve no es un puntero sino un identificador; el dueño del modelo es
 * esta biblioteca. Un identificador viejo o inventado da error.
 */
#ifndef PRIVCHAT_VOZ_H_
#define PRIVCHAT_VOZ_H_

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Carga el modelo (ggml) y el detector de voz (ggml de Silero). Los dos son
 * obligatorios: sin detector, Whisper inventa texto con silencio o ruido
 * (§9.4). Copia lo que necesita: el llamante puede soltar (y borrar) sus
 * bytes al volver. Devuelve un identificador > 0, o 0 si falla (y escribe el
 * motivo en err, terminado en 0). Solo cabe UNO cargado. */
int64_t pc_voz_cargar(const uint8_t *modelo, size_t n_modelo,
                      const uint8_t *detector, size_t n_detector,
                      char *err, size_t n_err);

/* Transcribe PCM mono a 16 kHz en coma flotante [-1, 1].
 *
 * - idioma: código de dos letras («ru») o NULL para que lo detecte Whisper.
 * - hilos: 1–8.
 * - idioma_sal (al menos 8 bytes): el idioma detectado o el pedido.
 *
 * Devuelve el texto en UTF-8 (liberar con pc_voz_liberar). Una cadena VACÍA
 * significa «aquí no hay voz» (lo dice el detector, o Whisper no sacó nada).
 * NULL si falla o si se canceló (err = "cancelado"). Bloquea; una sola
 * transcripción a la vez en todo el proceso. */
char *pc_voz_transcribir(int64_t id, const float *pcm, size_t n_muestras,
                         const char *idioma, int hilos,
                         char *idioma_sal, size_t n_idioma_sal,
                         char *err, size_t n_err);

/* Lo mismo para un trozo corto que corre prisa (los subtítulos de una
 * llamada): con 15 s de audio o menos usa la mitad del contexto de Whisper,
 * que cuesta la mitad de tiempo y 1–2 puntos más de error. Más largo que eso,
 * es exactamente pc_voz_transcribir. */
char *pc_voz_transcribir_rapido(int64_t id, const float *pcm, size_t n_muestras,
                                const char *idioma, int hilos,
                                char *idioma_sal, size_t n_idioma_sal,
                                char *err, size_t n_err);

void pc_voz_liberar(char *texto);

/* Avance (0–100) de la transcripción en curso; 0 si no hay ninguna. Se puede
 * llamar desde cualquier hilo mientras pc_voz_transcribir bloquea: así no
 * hace falta que el nativo llame de vuelta a la JVM ni a Kotlin/Native. */
int pc_voz_avance(void);

/* Pide abandonar la transcripción en curso (desde cualquier hilo). No hace
 * nada si no hay ninguna: la petición no se guarda para la siguiente. */
void pc_voz_cancelar(void);

/* Suelta el modelo. Devuelve 1 si existía. */
int pc_voz_soltar(int64_t id);

/* Cuántos modelos hay cargados (para pruebas y para el presupuesto). */
int pc_voz_cargados(void);

#ifdef __cplusplus
}
#endif
#endif
