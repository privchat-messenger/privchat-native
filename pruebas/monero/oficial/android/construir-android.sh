#!/usr/bin/env bash
# Fase 0 del monedero (docs/diseno-monedero-monero.md §7 y §11): wallet2 para
# Android con una receta PROPIA (sin contrib/depends, que bajaría su NDK r17b)
# y el NDK 27.2.12479018 de la casa (r27c), API 30 (la minSdk de la app).
#
# Fuentes y sumas: las que fija contrib/depends de Monero v0.18.5.4 para
# OpenSSL, libsodium, unbound, expat y ZeroMQ; Boost 1.84.0 (la 1.69 de depends
# no compila con las cadenas actuales) con la suma de archives.boost.io.
# Con API >= 28 la libc de Android trae iconv: Boost.Locale usa ese y NO hace
# falta libiconv (LGPL).
#
# Uso (en WSL): construir-android.sh [ABI]   ABI = arm64-v8a (por defecto)
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
ABI=${1:-arm64-v8a}
case "$ABI" in
  arm64-v8a)   TRIPLE=aarch64-linux-android; OSSL=android-arm64; B2ARCH="architecture=arm address-model=64"; ARCH=armv8-a ;;
  armeabi-v7a) TRIPLE=armv7a-linux-androideabi; OSSL=android-arm; B2ARCH="architecture=arm address-model=32"; ARCH=armv7-a ;;
  x86_64)      TRIPLE=x86_64-linux-android; OSSL=android-x86_64; B2ARCH="architecture=x86 address-model=64"; ARCH=x86-64 ;;
  *) echo "ABI no soportada: $ABI"; exit 2 ;;
esac
API=${API:-30}
J=${J:-8}; JW=${JW:-4}
RAIZ=${RAIZ:-$HOME/monero-fase0}
NDK=${NDK:-$HOME/android-ndk-r27c}
grep -q "27.2.12479018" "$NDK/source.properties" || { echo "NDK no es el 27.2.12479018"; exit 1; }
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64
export PATH="$TC/bin:$PATH" ANDROID_NDK_ROOT="$NDK"
export CC="$TC/bin/$TRIPLE$API-clang" CXX="$TC/bin/$TRIPLE$API-clang++"
export AR=llvm-ar RANLIB=llvm-ranlib STRIP=llvm-strip NM=llvm-nm
export CFLAGS="-fPIC -O2" CXXFLAGS="-fPIC -O2"
A="$RAIZ/android-$ABI"; PREFIX="$A/prefix"; OBRA="$A/obra"; FUENTES="$RAIZ/fuentes"
mkdir -p "$PREFIX" "$OBRA" "$FUENTES"
reg="$A/tiempos.txt"; : > "$reg"
M="$RAIZ/monero"

bajar() { # url fichero sha256
  # Primero la copia que ya bajó y comprobó contrib/depends; luego la URL
  # original; luego el respaldo oficial de Monero (libsodium 1.0.18 ya no está
  # en su URL original). La suma se comprueba siempre.
  local dep="$M/contrib/depends/sources/$2"
  [ -f "$FUENTES/$2" ] || { [ -f "$dep" ] && cp "$dep" "$FUENTES/$2"; } || true
  [ -f "$FUENTES/$2" ] || curl -sSfL -o "$FUENTES/$2" "$1" \
    || curl -sSfL -o "$FUENTES/$2" "https://downloads.getmonero.org/depends-sources/$2"
  echo "$3  $FUENTES/$2" | sha256sum -c - >/dev/null || { echo "SUMA MALA: $2"; exit 1; }
}
desempaquetar() { # fichero -> directorio en $OBRA
  rm -rf "$OBRA/$2"; mkdir -p "$OBRA/$2"; tar xf "$FUENTES/$1" -C "$OBRA/$2" --strip-components=1
}
paso() { echo "== $1 ($(date +%H:%M))"; T0=$(date +%s); }
fin() { echo "$1_s=$(( $(date +%s) - T0 ))" | tee -a "$reg"; }

bajar https://github.com/openssl/openssl/releases/download/openssl-3.0.22/openssl-3.0.22.tar.gz openssl-3.0.22.tar.gz 67ebca7e50d17383028045486653492195b83db95f8558709701bb47b5c1ef81
bajar https://download.libsodium.org/libsodium/releases/libsodium-1.0.18.tar.gz libsodium-1.0.18.tar.gz 6f504490b342a4f8a4c4a02fc9b866cbef8622d5df4e5452b46be121e46636c1
bajar https://github.com/libexpat/libexpat/releases/download/R_2_6_0/expat-2.6.0.tar.bz2 expat-2.6.0.tar.bz2 ff60e6a6b6ce570ae012dc7b73169c7fdf4b6bf08c12ed0ec6f55736b78d85ba
bajar https://www.nlnetlabs.nl/downloads/unbound/unbound-1.26.1.tar.gz unbound-1.26.1.tar.gz 35a6dc0e425a9282c3426d9a3043144011bf0534aed4b73ab62c52aee0af1503
bajar https://github.com/zeromq/libzmq/releases/download/v4.3.4/zeromq-4.3.4.tar.gz zeromq-4.3.4.tar.gz c593001a89f5a85dd2ddf564805deb860e02471171b3f204944857336295c3e5
bajar https://archives.boost.io/release/1.84.0/source/boost_1_84_0.tar.bz2 boost_1_84_0.tar.bz2 cc4b893acf645c9d4b698e9a0f08ca8846aa5d6c68275c14c3e7949c24109454

if [ ! -f "$PREFIX/lib/libssl.a" ]; then
  paso openssl; desempaquetar openssl-3.0.22.tar.gz openssl
  (cd "$OBRA/openssl" && ./Configure "$OSSL" -D__ANDROID_API__=$API --prefix="$PREFIX" --libdir=lib \
     no-capieng no-dso no-dtls1 no-gost no-md2 no-rc5 no-rfc3779 no-sctp no-shared no-ssl-trace no-ssl3 \
     no-tests no-unit-test no-weak-ssl-ciphers no-zlib no-zlib-dynamic -fPIC >/dev/null \
   && make -j"$J" build_libs >/dev/null && make install_dev >/dev/null)
  fin openssl
fi
if [ ! -f "$PREFIX/lib/libsodium.a" ]; then
  paso libsodium; desempaquetar libsodium-1.0.18.tar.gz sodium
  (cd "$OBRA/sodium" && ./configure --host=$TRIPLE --prefix="$PREFIX" --enable-static --disable-shared >/dev/null \
   && make -j"$J" >/dev/null && make install >/dev/null)
  fin libsodium
fi
if [ ! -f "$PREFIX/lib/libexpat.a" ]; then
  paso expat; desempaquetar expat-2.6.0.tar.bz2 expat
  (cd "$OBRA/expat" && ./configure --host=$TRIPLE --prefix="$PREFIX" --disable-shared --without-docbook \
     --without-tests --without-examples --without-xmlwf --with-pic >/dev/null && make -j"$J" >/dev/null && make install >/dev/null)
  fin expat
fi
if [ ! -f "$PREFIX/lib/libunbound.a" ]; then
  paso unbound; desempaquetar unbound-1.26.1.tar.gz unbound
  (cd "$OBRA/unbound" && ./configure --host=$TRIPLE --prefix="$PREFIX" --disable-shared --enable-static \
     --without-pyunbound --with-libexpat="$PREFIX" --with-ssl="$PREFIX" --with-libevent=no --without-pythonmodule \
     --disable-flto --with-pthreads --with-libunbound-only --with-pic >/dev/null && make -j"$J" >/dev/null && make install >/dev/null)
  fin unbound
fi
if [ ! -f "$PREFIX/lib/libzmq.a" ]; then
  paso zeromq; desempaquetar zeromq-4.3.4.tar.gz zeromq
  (cd "$OBRA/zeromq" && ./configure --host=$TRIPLE --prefix="$PREFIX" --without-documentation --disable-shared \
     --without-libsodium --disable-curve --with-pic --disable-Werror >/dev/null && make -j"$J" >/dev/null && make install >/dev/null)
  fin zeromq
fi
if [ ! -f "$PREFIX/lib/libboost_thread.a" ]; then
  paso boost; desempaquetar boost_1_84_0.tar.bz2 boost
  (cd "$OBRA/boost" && ./bootstrap.sh --with-libraries=chrono,date_time,filesystem,locale,program_options,regex,serialization,system,thread >/dev/null \
   && echo "using clang : android : $CXX : <archiver>$TC/bin/llvm-ar <ranlib>$TC/bin/llvm-ranlib ;" > user-config.jam \
   && ./b2 -j"$J" --user-config=user-config.jam toolset=clang-android target-os=android $B2ARCH \
        link=static runtime-link=static threading=multi variant=release cxxflags=-fPIC \
        boost.locale.icu=off boost.locale.iconv=on boost.locale.posix=off \
        --prefix="$PREFIX" install >/dev/null)
  fin boost
fi

paso wallet2
B="$A/monero-build"; mkdir -p "$B"; rm -rf "$B/translations"
# Sin CC/CXX del NDK en el entorno: el NDK entra por el toolchain de CMake, y la
# herramienta generate_translations_header (un ExternalProject que se ejecuta
# durante la compilación) tiene que salir para el PC, no para Android.
SINNDK="env -u CC -u CXX -u AR -u RANLIB -u STRIP -u NM -u CFLAGS -u CXXFLAGS"
python3 "$AQUI/parchear-randomx.py" "$M"
$SINNDK cmake -S "$M" -B "$B" -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=$ABI -DANDROID_PLATFORM=android-$API -DANDROID=ON -DCMAKE_BUILD_TYPE=Release \
  -DARCH=$ARCH -DSTATIC=ON -DBUILD_GUI_DEPS=ON -DBUILD_TESTS=OFF -DUSE_DEVICE_TREZOR=OFF -DUSE_READLINE=OFF \
  -DMANUAL_SUBMODULES=1 -DCMAKE_FIND_ROOT_PATH="$PREFIX" -DCMAKE_PREFIX_PATH="$PREFIX" \
  -DBOOST_ROOT="$PREFIX" -DBoost_USE_STATIC_LIBS=ON -DBoost_NO_SYSTEM_PATHS=ON \
  -DOPENSSL_ROOT_DIR="$PREFIX" -DOPENSSL_USE_STATIC_LIBS=ON > "$A/cmake.log" 2>&1 || { tail -30 "$A/cmake.log"; exit 1; }
$SINNDK make -C "$B" -j"$JW" wallet_api > "$A/make.log" 2>&1 || { grep -E "error|Error" "$A/make.log" | head -20; exit 1; }
fin wallet2

paso envoltorio
SAL="$A/libmonedero_c.so"
"$CXX" -std=c++17 -O2 -fPIC -shared -o "$SAL" -I"$M/src" -I"$M/contrib/epee/include" \
  "$AQUI/../envoltorio/monedero_c.cpp" \
  -Wl,--start-group $(find "$B" -name "*.a" | sort) "$PREFIX"/lib/libboost_*.a "$PREFIX"/lib/libssl.a "$PREFIX"/lib/libcrypto.a \
  "$PREFIX"/lib/libsodium.a "$PREFIX"/lib/libunbound.a "$PREFIX"/lib/libexpat.a -Wl,--end-group \
  -llog -static-libstdc++ -Wl,--no-undefined -Wl,-z,max-page-size=16384
cp "$SAL" "$SAL.sin-simbolos"; llvm-strip --strip-unneeded "$SAL.sin-simbolos"
fin envoltorio

echo "== tamaños y dependencias"
ls -l "$SAL" "$SAL.sin-simbolos" | tee -a "$reg"
llvm-readelf -d "$SAL.sin-simbolos" | grep NEEDED | tee -a "$reg"
echo "== licencias: ¿entra ZeroMQ o libiconv?" | tee -a "$reg"
echo "simbolos_zmq=$(llvm-nm "$SAL" | grep -c ' zmq_' || true)" | tee -a "$reg"
echo "simbolos_libiconv=$(llvm-nm "$SAL" | grep -ci 'libiconv' || true)" | tee -a "$reg"
du -sh "$A" | tee -a "$reg"
