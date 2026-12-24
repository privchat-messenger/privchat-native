# monero-jni — el monedero de Monero sobre wallet2 oficial

Biblioteca nativa `privchat_monero` con el monedero de Monero de PrivChat
(`docs/diseno-monedero-monero.md`): **ver, recibir y enviar**, sobre **wallet2
oficial** (v0.18.5.4, commit `85f036ba`), sin `wallet2_api` ni `monero_c`
(LGPL-3) ni nada de Zerion (GPL-3). Aparte de `privchat_arti`, como
`privchat_codec2`: se carga **al encender el monedero**, no al arrancar la app.

## Lo que hay

| fichero | qué es |
|---|---|
| `privchat_monero.h` | la frontera C (`pm_*`): la del iPhone por cinterop y la que usa la JNI |
| `src/monedero.cpp` | el envoltorio sobre wallet2: el **cliente HTTP delegado** (toda la red por la función de transporte del llamador) y el **hilo dueño** por monedero |
| `src/sin_minero.cpp` y `parchear-genesis.py` | lo que deja fuera de la biblioteca el minero de Monero, RandomX y el resto del nodo que wallet2 arrastraba sin usar (`docs/implementacion.md` §4.196); los guiones lo comprueban en el mapa del enlace |
| `src/jni.cpp` | la JNI, para `es.secureaudit.p2pmsg.monero.MoneroNativo` (`nucleo/jvmMain`) |
| `construir-linux.sh` | `.so` de Linux x86_64 → `nativo/linux-x86_64/` |
| `construir-windows.sh` | `.dll` de Windows x86_64 con MinGW desde WSL → `nativo/windows-x86_64/` |
| `construir-macos.sh` | `.dylib` de macOS arm64, **en el Mac** (depends compilado allí, sin descargar nada: las fuentes vienen de WSL) → `nativo/macos-aarch64/`. Solo la descarga directa; la Mac App Store y el iPhone no la llevan (D9) |
| `generar-configures-macos.sh` | en WSL: los `configure` de unbound y sodium que la receta de macOS copia (en el Mac no hay autoconf) |
| `pruebas/prueba_frontera.cpp` | la frontera C sin JVM, contra regtest |

Android (arm64-v8a) se compila con `pruebas/monero/oficial/android/construir-android.sh`
de la fase 0; la tarea de Gradle `:app:buildMonero` llega en la fase 2.

## Reglas que no se pueden romper

- **La red no sale de aquí**: wallet2 recibe una fábrica de clientes HTTP
  propia; cada petición entera va a la función de transporte (en la app, arti
  dentro del proceso: `nativeTorPeticionCruda`, solo `.onion`). La biblioteca
  no abre sockets ni hace DNS.
- **Un hilo dueño por monedero**: todo `pm_*` va en su fila; solo entran sin ella
  `pm_parar` (corta un refresco en vuelo) y `pm_semilla` (solo lee, y no puede
  esperar a un refresco; el porqué, en el propio código).
- **La JNI engancha cada hilo a la JVM solo durante la llamada.** wallet2 pide
  los bloques desde su grupo de hilos de E/S; si se quedaran enganchados para
  soltarse al morir, al cerrar la JVM sus destructores estáticos esperan a esos
  hilos y cada uno intenta soltarse de una JVM que ya se cierra: la salida se
  bloquea para siempre (visto en la fase 1).
- **Pila no ejecutable** (`-z noexecstack`): con un objeto de ensamblador sin la
  marca, glibc cambia los permisos de la pila de todos los hilos de la JVM al
  cargar la biblioteca, y la JVM se quedó bloqueada (fase 1). El guion de Linux
  lo comprueba.
- Solo salen los símbolos `Java_*` y `JNI_OnLoad` (`-fvisibility=hidden`,
  `--exclude-libs,ALL`): nada de Boost ni OpenSSL a la vista de arti.
- **La red principal no se abre** en esta versión (§11: nunca antes de la
  fase 4). Regtest solo habla con `127.0.0.1`.

## Licencias

wallet2 (BSD-3), Boost (BSL), OpenSSL 3 (Apache-2.0), libsodium (ISC),
unbound (BSD), expat (MIT). **Sin ZeroMQ (MPL) ni libiconv (LGPL)**: los
guiones lo comprueban con `nm`. En Windows, Boost.Locale va con su motor
`winapi` y sin iconv.

## Probar

`:nucleo:jvmTest` (en WSL, con `nativo/linux-x86_64/libprivchat_monero.so` y
`~/monero-fase0/bin/monerod`; si no están, las pruebas se omiten):

- `MonederoRegtestTest`: crear, minar, enviar, comprobar con la clave,
  recibir, restaurar, contraseña mala, cerrar en mitad de un refresco, freno.
- `MonederoAlmacenJvmTest`: cambio de PIN real, copia y restauración sin notar
  nada, borrado.
- `PagosMoneroRegtestTest`: pagar a un contacto desde el chat, de punta a punta.
- `MonederoStagenetTorTest` (con `MONERO_STAGENET_TOR=1`): por Tor real dentro
  del proceso contra un nodo `.onion` de stagenet.

Desde Windows, con un `monerod --regtest` corriendo en WSL:
`MONERO_REGTEST_PUERTO=<puerto>`.
