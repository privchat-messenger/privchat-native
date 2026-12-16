#!/usr/bin/env bash
# Compila libwallet (wallet_merged) de Monero con contrib/depends y el envoltorio C.
# En WSL. Uso: oficial/construir.sh <HOST>
#   HOST = x86_64-linux-gnu | x86_64-w64-mingw32 | aarch64-linux-android
# Necesita (apt, con sudo: lo instala el usuario): cmake autoconf automake libtool
#   pkg-config bison gperf unzip g++-mingw-w64-x86-64-posix (solo Windows)
# Probado el 31-10-2026 en WSL para x86_64-linux-gnu (fase 0 del monedero).
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
source "$AQUI/../comun/espacio.sh"; comprobar_espacio
HOST=${1:?HOST}
RAIZ=${RAIZ:-$HOME/monero-fase0}
VER=${VER:-v0.18.5.4}            # última estable a 26-10-2026 (publicada el 17-10-2026)
J=${J:-8}
JW=${JW:-4}   # wallet2 en C++: 7 GB de memoria no dan para más
mkdir -p "$RAIZ"; cd "$RAIZ"
[ -d monero ] || git clone --depth 1 --branch "$VER" --recurse-submodules --shallow-submodules \
    https://github.com/monero-project/monero.git monero
cd monero
reg="$RAIZ/tiempos-$HOST.txt"; : > "$reg"

# 1) dependencias: Boost, OpenSSL, libsodium, unbound, ZeroMQ, protobuf...
#    En Android, depends baja SU NDK (r17b en la rama 0.18; r30 en master), no el 27.2 de la casa.
t0=$(date +%s)
# Sin monederos físicos (eudev, hidapi, libusb, protobuf), sin consola (readline, ncurses)
# y sin trazas de pila (unwind): el diseño los deja fuera (§1 y §7).
# Boost 1.69 (la de depends en la 0.18) no compila con glibc >= 2.34: la
# misma corrección de una línea que Boost hizo después (PTHREAD_STACK_MIN).
python3 "$AQUI/parchear-boost.py"
make -C contrib/depends HOST="$HOST" -j"$J" linux_packages="sodium" linux_native_packages=""
echo "depends_s=$(( $(date +%s) - t0 ))" | tee -a "$reg"; comprobar_espacio

# 2) libwallet: solo lo que necesita un monedero (sin Trezor, sin readline, estático)
B="build-$HOST"; mkdir -p "$B"; cd "$B"
t0=$(date +%s)
cmake -DCMAKE_TOOLCHAIN_FILE="$PWD/../contrib/depends/$HOST/share/toolchain.cmake" \
      -DCMAKE_BUILD_TYPE=Release -DSTATIC=ON -DBUILD_GUI_DEPS=ON -DBUILD_TESTS=OFF \
      -DUSE_DEVICE_TREZOR=OFF -DUSE_READLINE=OFF -DSTACK_TRACE=OFF -DMANUAL_SUBMODULES=1 ..
make -j"$JW" wallet_api
echo "libwallet_s=$(( $(date +%s) - t0 ))" | tee -a "$reg"
touch ../src/wallet/api/wallet.cpp; t0=$(date +%s); make -j"$JW" wallet_api
echo "recompilar_s=$(( $(date +%s) - t0 ))" | tee -a "$reg"

# 3) envoltorio C -> una sola biblioteca compartida (lo que cargaría la app por JNI)
DEP="$PWD/../contrib/depends/$HOST"
case "$HOST" in x86_64-linux-gnu) CXX=g++ ;; *) CXX=$(grep -iE '^ *set\(CMAKE_CXX_COMPILER ' "$DEP/share/toolchain.cmake" | tail -1 | sed -E 's/.*COMPILER ([^ )]*).*/\1/') ;; esac
case "$HOST" in
  *mingw32) SAL=monedero_c.dll;   EXTRA="-lws2_32 -lwsock32 -liphlpapi -lcrypt32 -lbcrypt -static" ;;
  *android) SAL=libmonedero_c.so; EXTRA="-llog -static-libstdc++" ;;
  *)        SAL=libmonedero_c.so; EXTRA="-lpthread -ldl" ;;
esac
t0=$(date +%s)
"$CXX" -std=c++17 -O2 -fPIC -shared -o "$SAL" -I../src -I../contrib/epee/include \
   "$AQUI/envoltorio/monedero_c.cpp" \
   -Wl,--start-group $(find . -name "*.a" | sort) "$DEP"/lib/libboost_*.a "$DEP"/lib/libssl.a "$DEP"/lib/libcrypto.a \
   "$DEP"/lib/libsodium.a "$DEP"/lib/libunbound.a "$DEP"/lib/libexpat.a -Wl,--end-group $EXTRA
echo "envoltorio_s=$(( $(date +%s) - t0 ))" | tee -a "$reg"
cp "$SAL" "$SAL.sin-simbolos"; strip "$SAL.sin-simbolos" || true
ls -l "$SAL" "$SAL.sin-simbolos" | tee -a "$reg"
du -sh "$RAIZ/monero/contrib/depends" "$RAIZ/monero/$B" | tee -a "$reg"
