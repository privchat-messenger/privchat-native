#!/usr/bin/env bash
# libprivchat_monero.so para Linux x86_64 (escritorio y pruebas JVM), sobre el
# wallet2 ya compilado por pruebas/monero/oficial/construir.sh x86_64-linux-gnu
# (contrib/depends + wallet_api, en ~/monero-fase0). Deja la biblioteca en
# nativo/linux-x86_64/ y en monero-jni/target/linux-x86_64/.
#
# En WSL: JAVA_HOME con los jni.h (por defecto ~/jdk21).
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/monero-fase0}
JAVA_HOME=${JAVA_HOME:-$HOME/jdk21}
HOST=x86_64-linux-gnu
M="$RAIZ/monero"; B="$M/build-$HOST-gc"; DEP="$M/contrib/depends/$HOST"
[ -d "$DEP/lib" ] || { echo "faltan las dependencias en $DEP (pruebas/monero/oficial/construir.sh $HOST)"; exit 1; }
SAL="$AQUI/target/linux-x86_64"; mkdir -p "$SAL"
# Sin el minero (2026-12-21, implementacion.md §4.196): el génesis deja de pasar
# por el minero (parchear-genesis.py) y src/sin_minero.cpp, delante de las
# bibliotecas, evita que el enlazador saque miner.cpp.o, rx-slow-hash.c.o y
# RandomX. Además wallet2 se compila con cada función en su sección, en carpeta
# propia ("-gc"), para que el enlace tire lo que el monedero no alcanza
# (--gc-sections): el resto del nodo que arrastraba. El mapa lo comprueba.
python3 "$AQUI/parchear-genesis.py" "$M"
mkdir -p "$B"
(cd "$B" && cmake -DCMAKE_TOOLCHAIN_FILE="$DEP/share/toolchain.cmake" \
      -DCMAKE_BUILD_TYPE=Release -DSTATIC=ON -DBUILD_GUI_DEPS=ON -DBUILD_TESTS=OFF \
      -DUSE_DEVICE_TREZOR=OFF -DUSE_READLINE=OFF -DSTACK_TRACE=OFF -DMANUAL_SUBMODULES=1 \
      -DCMAKE_C_FLAGS="-ffunction-sections -fdata-sections" -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections" .. > /dev/null)
make -C "$B" -j"${JW:-4}" wallet_api > /dev/null
t0=$(date +%s)
# -fvisibility=hidden y --exclude-libs: solo salen los Java_* y JNI_OnLoad. Nada
# de wallet2, Boost u OpenSSL queda a la vista de las otras bibliotecas del
# proceso (arti lleva su propia criptografía).
# -static-libstdc++ (L20 del Live, 11-12): libskiko de Compose lleva su propia
# libstdc++ y exporta sus símbolos std::. Si el monedero usaba la del sistema,
# se mezclaban las dos: en Debian 13 la app moría al conectar (SIGSEGV en
# codecvt::do_unshift) y en Ubuntu 22.04 conectar daba -1. Con la suya propia,
# escondida por --exclude-libs, nada de fuera la pisa.
g++ -std=c++17 -O2 -fPIC -ffunction-sections -fdata-sections -shared -fvisibility=hidden -o "$SAL/libprivchat_monero.so" \
  "$AQUI/src/monedero.cpp" "$AQUI/src/jni.cpp" "$AQUI/src/sin_minero.cpp" \
  -I"$M/src" -I"$M/contrib/epee/include" -I"$M/external" -I"$M/external/easylogging++" \
  -I"$M/external/rapidjson/include" -I"$B/generated_include" -I"$B" -I"$DEP/include" \
  -I"$JAVA_HOME/include" -I"$JAVA_HOME/include/linux" -DBOOST_ALL_NO_LIB=1 \
  -Wl,--gc-sections -Wl,-Map="$SAL/enlace.map" -Wl,--exclude-libs,ALL -Wl,--no-undefined -Wl,-z,noexecstack -Wl,-z,relro,-z,now \
  -Wl,--start-group $(find "$B" -name "*.a" | sort) "$DEP"/lib/libboost_*.a "$DEP"/lib/libssl.a \
  "$DEP"/lib/libcrypto.a "$DEP"/lib/libsodium.a "$DEP"/lib/libunbound.a "$DEP"/lib/libexpat.a -Wl,--end-group \
  -static-libstdc++ -static-libgcc -lpthread -ldl
grep -q "miner\.cpp\.o\|librandomx\.a(\|rx-slow-hash\|blockchain\.cpp\.o\|cryptonote_core\.cpp\.o\|db_lmdb" "$SAL/enlace.map" && { echo "el minero o RandomX han entrado en el enlace"; exit 1; } || true
strip --strip-unneeded "$SAL/libprivchat_monero.so"
grep -qai "randomx\|start-mining\|background mining" "$SAL/libprivchat_monero.so" && { echo "queda texto del minero"; exit 1; } || true
echo "compilar_s=$(( $(date +%s) - t0 ))"
ls -l "$SAL/libprivchat_monero.so"
readelf -lW "$SAL/libprivchat_monero.so" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
echo "exportados: $(nm -D --defined-only "$SAL/libprivchat_monero.so" | grep -c ' T ')"
nm -D --defined-only "$SAL/libprivchat_monero.so" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_monero_MoneroNativo_\|JNI_OnLoad' && { echo "sale algo más que la JNI"; exit 1; } || true
mkdir -p "$AQUI/../nativo/linux-x86_64"
cp "$SAL/libprivchat_monero.so" "$AQUI/../nativo/linux-x86_64/"
