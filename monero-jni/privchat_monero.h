/* La frontera C de privchat-monero (monero-jni/src/monedero.cpp), el monedero
 * de Monero sobre wallet2 oficial (docs/diseno-monedero-monero.md §2.1).
 * Encima van la JNI (src/jni.cpp: Android y la JVM del escritorio) y, en el
 * iPhone, el cinterop de Kotlin/Native.
 *
 * Reglas de la frontera:
 *  - Un monedero es un `pm_monedero *` opaco. TODAS las llamadas sobre él se
 *    hacen en su hilo dueño, dentro de la biblioteca: se pueden llamar desde
 *    cualquier hilo y se ponen en fila. La única que no espera la fila es
 *    `pm_parar`, que corta un refresco en vuelo (riesgo 5 del §10).
 *  - La red no sale de aquí: cada petición HTTP al nodo se da entera a la
 *    función de transporte del llamador (en la app, un flujo de arti), que
 *    devuelve la respuesta HTTP entera. La biblioteca no abre sockets ni hace
 *    DNS.
 *  - Las cadenas que devuelve la biblioteca se liberan con `pm_liberar`, que
 *    las pone a ceros antes (la semilla va por ahí).
 *  - Los secretos que entran (contraseña del fichero, semilla) se copian y se
 *    ponen a ceros dentro; el llamador pone a ceros los suyos.
 *  - Errores: las funciones devuelven PM_OK (0) o un código negativo; el texto
 *    del último error de un monedero, con `pm_error`. Las que crean un
 *    monedero devuelven NULL y dejan el código en `codigo` y el texto en
 *    `error`, que se libera con `pm_liberar`. */
#ifndef PRIVCHAT_MONERO_H
#define PRIVCHAT_MONERO_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define PM_OK 0
#define PM_ERROR (-1)            /* error con texto en pm_error */
#define PM_PARADO (-2)           /* se llamó a pm_parar */
#define PM_SIN_RED (-3)          /* el transporte no pudo hablar con el nodo */
#define PM_FONDOS (-4)           /* no hay saldo desbloqueado bastante */
#define PM_NO_PREPARADO (-5)     /* confirmar sin preparar, o preparado de otro destino */
#define PM_DIRECCION (-6)        /* dirección no válida para esta red */
#define PM_CONTRASENA (-7)       /* el fichero no abre con esa contraseña */
#define PM_COMISION (-8)         /* el nodo pide una comisión por encima del tope (§19) */

/* Redes. PM_RED_REGTEST es el formato de la principal contra un monerod
 * --regtest LOCAL: solo deja hablar con 127.0.0.1/localhost, como las pruebas
 * funcionales de Monero. La principal no se puede abrir en esta versión
 * (§11: nunca antes de la fase 4). */
#define PM_RED_PRINCIPAL 0
#define PM_RED_STAGENET 2
#define PM_RED_REGTEST 100

/* Para qué es una petición: el transporte usa circuitos distintos para
 * sincronizar y para emitir una transacción (§4.3). */
#define PM_PARA_SINCRONIZAR 0
#define PM_PARA_EMITIR 1

typedef struct pm_monedero pm_monedero;

/* El transporte. `peticion` es la petición HTTP/1.1 entera (con
 * `Connection: close`). Devuelve 0 y la respuesta HTTP entera (cabeceras y
 * cuerpo) llamando a `poner(destino, datos, largo)` una o más veces, o un valor
 * distinto de 0 si no pudo. Se llama desde el hilo dueño del monedero. */
typedef void (*pm_poner_fn)(void *destino, const uint8_t *datos, size_t largo);
typedef int32_t (*pm_transporte_fn)(void *ctx, const char *host, const char *puerto,
                                    const uint8_t *peticion, size_t largo, uint32_t plazo_ms,
                                    int32_t para, pm_poner_fn poner, void *destino);

/* Crear uno nuevo. `altura_inicio` = la del nodo (§13.5: la estimada por la
 * fecha falla); 0 = que la estime wallet2. Idioma de la semilla: "English",
 * "Español"... (los nombres de wallet2). */
pm_monedero *pm_crear(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo,
                      int32_t red, uint64_t altura_inicio, const char *idioma,
                      pm_transporte_fn transporte, void *ctx, int32_t *codigo, char **error);
/* Restaurar desde las 25 palabras. */
pm_monedero *pm_restaurar(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo,
                          int32_t red, const char *semilla, size_t semilla_largo,
                          uint64_t altura_inicio, pm_transporte_fn transporte, void *ctx,
                          int32_t *codigo, char **error);
/* Abrir el que hay en `ruta`. Sin red hasta pm_conectar. */
pm_monedero *pm_abrir(const char *ruta, const uint8_t *contrasena, size_t contrasena_largo,
                      int32_t red, pm_transporte_fn transporte, void *ctx, int32_t *codigo, char **error);

/* Fijar el nodo ("host:puerto"). En regtest solo 127.0.0.1/localhost. */
int32_t pm_conectar(pm_monedero *m, const char *nodo);
/* Altura del nodo (0 si no contesta). */
uint64_t pm_altura_nodo(pm_monedero *m);
/* Sincronizar hasta la punta. `bloques` = los traídos. */
int32_t pm_sincronizar(pm_monedero *m, uint64_t *bloques);
/* Progreso, sin esperar la fila (se puede leer durante pm_sincronizar). */
uint64_t pm_altura_sincronizada(pm_monedero *m);

int32_t pm_saldo(pm_monedero *m, uint64_t *total, uint64_t *desbloqueado);
/* Dirección principal (para mostrar en la ficha; recibir usa subdirecciones). */
char *pm_direccion(pm_monedero *m);
/* Subdirección nueva de la cuenta 0, con etiqueta (puede ser ""). */
char *pm_subdireccion_nueva(pm_monedero *m, const char *etiqueta, uint32_t *indice);
/* Las subdirecciones de la cuenta 0, una por línea: índice TAB dirección TAB
 * etiqueta en hexadecimal (la etiqueta puede llevar cualquier cosa). */
char *pm_subdirecciones(pm_monedero *m);
/* La semilla de 25 palabras. Liberar con pm_liberar. */
char *pm_semilla(pm_monedero *m);
/* Altura desde la que se sincroniza (la de creación o restauración). */
uint64_t pm_altura_inicio(pm_monedero *m);
/* Historial en JSON: [{"txid","sentido":"entra"|"sale","importe","comision",
 * "altura","fecha","pendiente","fallida","subdireccion","confirmaciones",
 * "destino","nota"}]. `destino`: la dirección a la que se pagó ("" si entra o
 * si wallet2 no la sabe, como tras restaurar de la semilla); `nota`: la nota
 * en hexadecimal (puede llevar cualquier cosa). */
char *pm_historial(pm_monedero *m);
/* La clave de una transacción enviada desde este monedero, en hex (con las
 * adicionales detrás, como pm_confirmar_envio); NULL si wallet2 no la tiene. */
char *pm_clave_tx(pm_monedero *m, const char *txid);
/* Pone (o borra, con "") la nota de una transacción. Va en el fichero del
 * monedero: viaja con la copia y la mudanza. */
int32_t pm_poner_nota(pm_monedero *m, const char *txid, const char *nota);

/* Enviar, en dos pasos. Preparar construye y guarda la transacción (no la
 * emite) y da la comisión; confirmar la emite. Un solo envío preparado a la
 * vez: preparar otro descarta el anterior. `prioridad` 0..4 como wallet2.
 * PM_COMISION si la tarifa por byte que dio el nodo pasa del tope (§19). */
int32_t pm_preparar_envio(pm_monedero *m, const char *direccion, uint64_t importe, uint32_t prioridad,
                          uint64_t *comision);
/* Emite lo preparado (comprueba que es el mismo destino e importe). Devuelve
 * el txid y la clave de la transacción en hex. */
int32_t pm_confirmar_envio(pm_monedero *m, const char *direccion, uint64_t importe, char **txid,
                           char **clave_tx);
/* Comprobar un pago recibido con su clave (§6.1, paso 4). */
int32_t pm_comprobar_pago(pm_monedero *m, const char *txid, const char *clave_tx, const char *direccion,
                          uint64_t *recibido, int32_t *en_pool, uint64_t *confirmaciones);

/* Validar una dirección sin monedero: 0 no válida, 1 principal, 2 subdirección,
 * 3 integrada. */
int32_t pm_validar_direccion(int32_t red, const char *direccion);

/* Volcar a disco. */
int32_t pm_guardar(pm_monedero *m);
/* Cortar lo que esté en vuelo. Desde cualquier hilo. */
void pm_parar(pm_monedero *m);
/* Guardar, parar el hilo dueño y liberar. `m` deja de valer. */
void pm_cerrar(pm_monedero *m);

const char *pm_error(pm_monedero *m);  /* válido hasta la próxima llamada */
void pm_liberar(char *cadena);
const char *pm_version(void);           /* "v0.18.5.4 85f036ba / privchat 1" */

#ifdef __cplusplus
}
#endif
#endif
