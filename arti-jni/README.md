# privchat-arti

Envoltorio JNI sobre [arti](https://arti.torproject.org/) (la implementación de
Tor en Rust). Produce `libprivchat_arti.so`, que la app carga para publicar un
servicio onion v3 y hablar con otros peers **sin Orbot ni ningún demonio
externo**, que es lo que pide el §4.2 del documento de diseño.

## Por qué se compila a mano

arti no publica artefactos para Android: la vía oficial es compilar el crate
desde fuente con `cargo-ndk`. Por eso el `.so` se genera aparte y se deja en
`app/src/main/jniLibs/<abi>/`, donde AGP lo empaqueta sin necesitar el NDK para
construir la app. Quien no toque el transporte no necesita Rust instalado.

## Requisitos

```
rustup target add x86_64-linux-android aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk
```

Más el NDK de Android (probado con r27c, `27.2.12479018`).

## Construir

Desde este directorio, con `ANDROID_NDK_HOME` apuntando al NDK:

```bash
cargo ndk -t x86_64 -t arm64-v8a -P 33 -o ../app/src/main/jniLibs build --release
```

`-t x86_64` es lo que necesita el emulador; `arm64-v8a`, un móvil real. Si falta
la `.so` de la arquitectura del dispositivo, la app arranca igual y el estado de
Tor queda en `Unavailable`: se puede seguir usando el peer de prueba local.

## Notas de compilación

- **SQLite**: arti guarda el directorio de repetidores en SQLite y el NDK no
  trae `libsqlite3` para enlazar. Por eso se declara `rusqlite` con la feature
  `bundled`, que lo compila desde fuente.
- **`experimental-api`**: la API de servicios onion de arti todavía no está
  cubierta por las garantías de semver, así que hay que pedirla explícitamente.
- El estado de Tor (incluida la clave del servicio onion) vive en
  `filesDir/tor_state`. Esa clave es la que fija la dirección `.onion`: si se
  borra, la dirección cambia y los contactos dejan de encontrarte, igual que
  pasa con la identidad.

## Fuera de Android: el demonio de bots (2026-09-04)

La misma crate produce la biblioteca del demonio de bots
(`docs/diseno-bots.md` §6): mismos simbolos JNI, mismo keystore efimero,
mismo `serve_stream`/`serve_canal_stream`/`nativeChannelFetch`. Solo cambia
a donde va `log` (stderr en vez de logcat, tras `cfg(not(target_os =
"android"))`) y que `vanguards` esta activada para todos —tambien para la
app: faltaba desde el principio y un servicio onion 24/7 la necesita mas.

- **Linux** (x86_64 o aarch64), desde WSL2 o desde la propia Raspberry:
  `bash build-linux.sh` deja la `.so` en `../nativo/linux-<arch>/`. Se
  compila en Linux y no cruzando desde Windows: `rusqlite bundled` quiere
  un `cc` del destino y `linux-gnu` una glibc de verdad.
- **Windows** (desarrollo): `cargo build --release` produce
  `target/release/privchat_arti.dll`; copiarla a `../nativo/windows-x86_64/`.
- Ninguna de las dos va al repositorio (10 MB por plataforma); las de
  Android siguen versionadas en `app/src/main/jniLibs`.
- `cargo test` corre en cualquier anfitrion, como antes.
