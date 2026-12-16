#!/usr/bin/env bash
# libprivchat_voz.so para Android, sobre whisper.cpp (MIT, commit 19788774).
# Deja la biblioteca en app/src/main/jniLibs/<ABI>/.
#
# Uso (en WSL): construir-android.sh [arm64-v8a|x86_64]
#
# - arm64-v8a: NEON de base (armv8-a), para que arranque en cualquier teléfono
#   de 64 bits. No hay armeabi-v7a: en 32 bits la app dice «No disponible»,
#   como con la traducción.
# - x86_64 (emulador): AVX2, que voz.cpp comprueba antes de cargar.
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
ABI=${1:-arm64-v8a}
case "$ABI" in arm64-v8a|x86_64) ;; *) echo "ABI no soportada: $ABI"; exit 2 ;; esac
API=${API:-30}; J=${J:-8}
RAIZ=${RAIZ:-$HOME/f0-traduccion}
NDK=${NDK:-$HOME/android-ndk-r27c}
grep -q "27.2.12479018" "$NDK/source.properties" || { echo "NDK no es el 27.2.12479018"; exit 1; }
W="$RAIZ/whisper.cpp"; B="$W/build-privchat-android-$ABI"
[ "$(git -C "$W" rev-parse HEAD)" = 197887742188b0ca0368e350b6815e57a80e1375 ] || { echo "whisper.cpp no está en el commit fijado"; exit 1; }
t0=$(date +%s)
# Al compilar para otra máquina ggml no enciende nada por su cuenta: en x86-64
# hay que pedirlo (sin esto la biblioteca sale con SSE2 pelado y va 5 veces
# más lenta: medido en el emulador el 06-12-2026, implementacion.md §4.181).
SIMD=""
[ "$ABI" = x86_64 ] && SIMD="-DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON"
cmake -S "$AQUI" -B "$B" -DWHISPER_DIR="$W" -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$ABI" -DANDROID_PLATFORM="android-$API" -DCMAKE_BUILD_TYPE=Release $SIMD \
  -DCMAKE_EXPORT_COMPILE_COMMANDS=ON > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
cmake --build "$B" --target privchat_voz -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Error" "$B.log" | head -30; tail -15 "$B.log"; exit 1; }
grep -q -- '-march=native\|-mcpu=native' "$B/compile_commands.json" && { echo "compilado para ESTA máquina"; exit 1; }
if [ "$ABI" = x86_64 ]; then grep -q -- '-mavx2' "$B/compile_commands.json" || { echo "x86_64 sin AVX2"; exit 1; }; fi
SO=$(find "$B" -name libprivchat_voz.so | head -1)
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
SAL="$AQUI/target/android-$ABI"; mkdir -p "$SAL"
cp "$SO" "$SAL/libprivchat_voz.so"
"$TC/llvm-strip" --strip-unneeded "$SAL/libprivchat_voz.so"
echo "compilar_s=$(( $(date +%s) - t0 ))"
S="$SAL/libprivchat_voz.so"
ls -l "$S"
"$TC/llvm-readelf" -lW "$S" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
# Páginas de 16 KiB (Android 15+).
"$TC/llvm-readelf" -lW "$S" | awk '$1=="LOAD"{print $NF}' | sort -u | tr '\n' ' '; echo "<- alineación de LOAD"
"$TC/llvm-readelf" -lW "$S" | awk '$1=="LOAD" && $NF!="0x4000"{mal=1} END{exit mal}' || { echo "LOAD sin alinear a 16 KiB"; exit 1; }
echo "exportados: $("$TC/llvm-nm" -D --defined-only "$S" | grep -c ' T ')"
"$TC/llvm-nm" -D --defined-only "$S" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_VozNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
"$TC/llvm-nm" -D --undefined-only "$S" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
"$TC/llvm-readelf" -dW "$S" | grep NEEDED
mkdir -p "$AQUI/../app/src/main/jniLibs/$ABI"
cp "$S" "$AQUI/../app/src/main/jniLibs/$ABI/"
