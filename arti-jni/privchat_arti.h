/* La frontera extern "C" de privchat_arti (src/capi.rs), para Kotlin/Native.
 * Solo bytes y longitudes; identificadores, nunca punteros; negativo = fallo
 * (-1 argumento, -2 capacidad, -3 fallo). Resultados de tamano variable:
 * pa_resultado_tamano + pa_resultado. */
#ifndef PRIVCHAT_ARTI_H
#define PRIVCHAT_ARTI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef void (*pa_on_status_t)(void *ctx, const uint8_t *texto, size_t n);
typedef void (*pa_on_message_t)(void *ctx, const uint8_t *datos, size_t n);
typedef int32_t (*pa_on_channel_request_t)(void *ctx, const uint8_t *onion, size_t nonion, const uint8_t *peticion, size_t n, uint8_t *salida, size_t cap);
typedef int32_t (*pa_on_invitation_request_t)(void *ctx, const uint8_t *peticion, size_t n, uint8_t *salida, size_t cap);

typedef struct PaCallbacks {
    void *ctx;
    pa_on_status_t on_status;
    pa_on_message_t on_message;
    pa_on_channel_request_t on_channel_request;
    pa_on_invitation_request_t on_invitation_request;
} PaCallbacks;

uint64_t pa_start(const uint8_t *state_dir, size_t nstate, const uint8_t *cache_dir, size_t ncache,
                  const uint8_t *hs_seed32, const uint8_t *log_filter, size_t nlog,
                  const uint8_t *bridges, size_t nbridges, const uint8_t *pt_binary, size_t npt,
                  PaCallbacks callbacks);
int32_t pa_bridges_in_use(uint64_t h);
int32_t pa_onion_address(uint64_t h, uint8_t *salida, size_t cap);
int64_t pa_tor_http_post(uint64_t h, const uint8_t *host, size_t nhost, uint16_t port, int32_t use_tls,
                         const uint8_t *path, size_t npath, const uint8_t *content_type, size_t nct,
                         const uint8_t *body, size_t nbody);
/* GET por Tor (teselas del mapa): resultado numerado con [codigo u16 BE] ++ cuerpo. */
int64_t pa_tor_http_get(uint64_t h, const uint8_t *host, size_t nhost, uint16_t port, int32_t use_tls,
                        const uint8_t *path, size_t npath, const uint8_t *accept, size_t naccept,
                        const uint8_t *user_agent, size_t nua, uint32_t tope, uint32_t plazo_ms);
int32_t pa_send(uint64_t h, const uint8_t *address, size_t naddr, const uint8_t *data, size_t ndata);
int32_t pa_add_channel_service(uint64_t h, const uint8_t *seed, size_t nseed, uint8_t *salida, size_t cap);
int32_t pa_remove_channel_service(uint64_t h, const uint8_t *onion, size_t nonion);
int64_t pa_channel_fetch(uint64_t h, const uint8_t *onion, size_t nonion, const uint8_t *request, size_t nreq);
/* Otro circuito con un canal o un directo (O286): 1 si entro y es ya el del destino. Bloquea. */
int32_t pa_channel_renew(uint64_t h, const uint8_t *onion, size_t nonion);
void pa_stop(uint64_t h);

/* Llamadas (docs/diseno-videollamadas.md §15.4). */
int64_t pa_llamada_publicar(uint64_t h, const uint8_t *semilla, size_t nsemilla);
/* El onion de sala (docs/diseno-llamadas-grupo-y-directos.md §5.4): varios pares, hasta max_caminos caminos. */
int64_t pa_llamada_publicar_sala(uint64_t h, const uint8_t *semilla, size_t nsemilla, int32_t max_caminos);
int32_t pa_llamada_onion(int64_t llamada, uint8_t *salida, size_t cap);
int64_t pa_llamada_conectar(uint64_t h, const uint8_t *onion, size_t nonion, int32_t caminos);
int32_t pa_llamada_enviar(int64_t llamada, int32_t camino, const uint8_t *datos, size_t ndatos);
void pa_llamada_confirmar(int64_t llamada, int32_t camino);
int64_t pa_llamada_recibir(uint64_t h, int64_t llamada, int32_t plazo_ms);
void pa_llamada_cerrar(int64_t llamada);

/* H.264 del sistema (VideoToolbox) para el vídeo de las llamadas (§15.7). Solo iOS.
 * Codificar devuelve un resultado `clave(1) | Annex-B`; decodificar,
 * `ancho(4 BE) | alto(4 BE) | RGBA`; los dos se recogen con pa_resultado.
 * 0 = aún no sale nada; negativo = error. */
int64_t pa_h264_codificador(int32_t ancho, int32_t alto, int32_t fps, int32_t tasa);
int64_t pa_h264_codificar(int64_t h, const uint8_t *nv12, size_t n, int32_t forzar_clave);
int64_t pa_h264_decodificador(void);
int64_t pa_h264_decodificar(int64_t h, const uint8_t *datos, size_t n);
void pa_h264_cerrar(int64_t h);

int32_t pa_resultado_tamano(uint64_t id);
int32_t pa_resultado(uint64_t id, uint8_t *salida, size_t cap);

#ifdef __cplusplus
}
#endif
#endif
