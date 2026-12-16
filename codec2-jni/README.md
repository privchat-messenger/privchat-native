# codec2-jni — Codec2 para la nota de voz por la malla

Biblioteca nativa que codifica y descodifica voz **Codec2** (modos 1300 y
1200) para la nota de voz por la malla LoRa (`docs/diseno-codec2-voip.md` §2).
Aparte de `privchat_arti`, como `privchat_camara`: quien no manda voz por radio
no mete este código en su proceso. A diferencia de la cámara, **sí** se compila
para Android (allí no hay códec del sistema para Codec2).

Entra y sale **PCM de 16 kHz mono little-endian** (como las notas Opus); el
remuestreo a los 8 kHz de Codec2 se hace dentro.

## Licencia

Puerto Rust `codec2` 0.3.1 bajo su opción **MIT** (es doble, «LGPL-2.1 AND
MIT»). Con MIT **no hay obligación de reenlazado**, así que iPhone no tiene el
problema de la LGPL (§7 del diseño). El puerto no trae 700C: por eso 1300 es el
modo por defecto.

## Fronteras

- **JNI** (`feature = "jni"`, por defecto): Android y la JVM (escritorio, bot).
  Clase Kotlin `es.secureaudit.p2pmsg.audio.Codec2Nativo`.
- **C** (`feature = "capi"`): iPhone por cinterop (`privchat_codec2_*`).

## Compilar

Android (las tres ABI → `app/src/main/jniLibs/`), con `ANDROID_NDK_HOME` y
`cargo-ndk` (como `arti-jni`):

```
./gradlew :app:buildCodec2
```

Escritorio (la del sistema donde se compila → `nativo/<plataforma>/`):

```
cargo build --release                 # en codec2-jni/; deja target/release/
# y se copia a nativo/windows-x86_64 | linux-x86_64 | macos-aarch64
```

iPhone (en un Mac, como el resto de iOS):

```
cargo build --release --no-default-features --features capi --target aarch64-apple-ios
```

## Probar

`:nucleo:jvmTest` incluye `Codec2NativoJvmTest` (ida y vuelta por la frontera
JNI). Se omite solo si la biblioteca no está compilada en la máquina.
