#!/usr/bin/env bash
# libprivchat_traductor.so para Android, sobre bergamot-translator (MPL-2.0,
# commit 9271618e) con los parches de parchear.sh. La envoltura se compila
# desde dentro del CMake de bergamot (CMakeLists.txt de esta carpeta).
# Deja la biblioteca en app/src/main/jniLibs/<ABI>/.
#
# Uso (en WSL): construir-android.sh [arm64-v8a|armeabi-v7a|x86_64]
#
# - arm64-v8a: ruy (NEON). armeabi-v7a NO compila (Marian usa NEON de AArch64:
#   vfmaq_f32, float64x2_t): en 32 bits la app dice «No disponible». Sin -DBUILD_ARCH la configuración
#   falla con un error engañoso («Could NOT find Threads»): Marian mete
#   -march=native, que el clang del NDK no admite para ARM (F0, §6).
# - x86_64 (emulador): el camino «compatible con WASM», sin BLAS, x86-64-v2.
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
ABI=${1:-arm64-v8a}
case "$ABI" in
  arm64-v8a)   OPC="-DBUILD_ARCH=armv8-a" ;;
  armeabi-v7a) OPC="-DBUILD_ARCH=armv7-a -DANDROID_ARM_NEON=ON" ;;
  x86_64)      OPC="-DBUILD_ARCH=x86-64-v2 -DUSE_WASM_COMPATIBLE_SOURCE=ON" ;;
  *) echo "ABI no soportada: $ABI"; exit 2 ;;
esac
API=${API:-30}; J=${J:-8}
RAIZ=${RAIZ:-$HOME/f0-traduccion}
NDK=${NDK:-$HOME/android-ndk-r27c}
grep -q "27.2.12479018" "$NDK/source.properties" || { echo "NDK no es el 27.2.12479018"; exit 1; }
F="$RAIZ/bergamot-translator"; B="$F/build-privchat-android-$ABI"
bash "$AQUI/parchear.sh" "$F"
t0=$(date +%s)
# shellcheck disable=SC2086
cmake -S "$F" -B "$B" -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$ABI" -DANDROID_PLATFORM="android-$API" -DCMAKE_BUILD_TYPE=Release \
  -DSSPLIT_USE_INTERNAL_PCRE2=ON -DCOMPILE_TESTS=OFF -DUSE_MKL=OFF $OPC \
  -DPRIVCHAT_TRADUCTOR_DIR="$AQUI" > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
cmake --build "$B" --target privchat_traductor -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Error" "$B.log" | head -30; tail -15 "$B.log"; exit 1; }
SO=$(find "$B" -name libprivchat_traductor.so | head -1)
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
SAL="$AQUI/target/android-$ABI"; mkdir -p "$SAL"
cp "$SO" "$SAL/libprivchat_traductor.so"
"$TC/llvm-strip" --strip-unneeded "$SAL/libprivchat_traductor.so"
echo "compilar_s=$(( $(date +%s) - t0 ))"
ls -l "$SAL/libprivchat_traductor.so"
S="$SAL/libprivchat_traductor.so"
"$TC/llvm-readelf" -lW "$S" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
# Páginas de 16 KiB (Android 15+).
"$TC/llvm-readelf" -lW "$S" | awk '$1=="LOAD"{print $NF}' | sort -u | tr '\n' ' '; echo "<- alineación de LOAD"
"$TC/llvm-readelf" -lW "$S" | awk '$1=="LOAD" && $NF!="0x4000"{mal=1} END{exit mal}' || { echo "LOAD sin alinear a 16 KiB"; exit 1; }
echo "exportados: $("$TC/llvm-nm" -D --defined-only "$S" | grep -c ' T ')"
"$TC/llvm-nm" -D --defined-only "$S" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_TraductorNativo_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
"$TC/llvm-nm" -D --undefined-only "$S" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
"$TC/llvm-readelf" -dW "$S" | grep NEEDED
mkdir -p "$AQUI/../app/src/main/jniLibs/$ABI"
cp "$S" "$AQUI/../app/src/main/jniLibs/$ABI/"
