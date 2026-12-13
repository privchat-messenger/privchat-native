/* PrivChat — envoltura C mínima de bergamot-translator (MPL-2.0).
 *
 * Todo entra y sale por memoria: el modelo, la lista corta y los vocabularios
 * llegan ya descifrados desde el ContentVault y NUNCA se escriben en disco.
 * Esta biblioteca no abre ficheros ni sockets.
 *
 * Frontera nativa (misma regla que arti-jni): lo que se devuelve no es un
 * puntero sino un identificador; el dueño del modelo es esta biblioteca. Un
 * identificador viejo o inventado da error, no memoria ajena.
 */
#ifndef PRIVCHAT_TRADUCTOR_H_
#define PRIVCHAT_TRADUCTOR_H_

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Carga un sentido (p. ej. ru→en). Copia los bytes: el llamante puede soltar
 * (y borrar) los suyos al volver. Devuelve un identificador > 0, o 0 si falla
 * (y escribe el motivo en err, terminado en 0). */
int64_t pc_trad_cargar(const uint8_t *modelo, size_t n_modelo,
                       const uint8_t *lista, size_t n_lista,
                       const uint8_t *vocab_origen, size_t n_vocab_origen,
                       const uint8_t *vocab_destino, size_t n_vocab_destino,
                       char *err, size_t n_err);

/* Traduce un texto UTF-8 terminado en 0. Devuelve una cadena nueva (liberar
 * con pc_trad_liberar) o NULL si falla. Bloquea; una sola traducción a la vez
 * en todo el proceso (cerrojo interno). */
char *pc_trad_traducir(int64_t id, const char *texto, char *err, size_t n_err);

void pc_trad_liberar(char *texto);

/* Suelta el modelo. Devuelve 1 si existía. */
int pc_trad_soltar(int64_t id);

/* Cuántos modelos hay cargados (para pruebas y para el presupuesto). */
int pc_trad_cargados(void);

#ifdef __cplusplus
}
#endif
#endif
