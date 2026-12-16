#!/usr/bin/env bash
# libprivchat_monero.dylib para macOS arm64 (escritorio, descarga directa), en
# el Mac. La Mac App Store y el iPhone no la llevan: allí
# el monedero está oculto (docs/diseno-monedero-monero.md D9).
#
# Mismo wallet2 que Linux, Windows y Android (v0.18.5.4), con su
# contrib/depends para aarch64-apple-darwin compilado en el propio Mac (depends
# sabe hacerlo: «darwin host on darwin builder»). Las fuentes se copian del
# ~/monero-fase0 de WSL, con sus paquetes ya verificados: aquí no se descarga
# nada (build_darwin_DOWNLOAD=false).
#
# Uso, en el Mac: RAIZ=~/monero-mac CMAKE=<cmake> monero-jni/construir-macos.sh
# Deja la biblioteca en nativo/macos-aarch64/ y en monero-jni/target/macos-aarch64/.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/monero-mac}
JAVA_HOME=${JAVA_HOME:-$HOME/jdk/jdk-21.0.12.1+1/Contents/Home}
CMAKE=${CMAKE:-cmake}
HOST=aarch64-apple-darwin
MIN=11.0   # lo mismo que pide arti (LC_BUILD_VERSION minos 11.0)
M="$RAIZ/monero"; B="$M/build-$HOST"; DEP="$M/contrib/depends/$HOST"
J=${J:-8}; JW=${JW:-6}
[ -f "$JAVA_HOME/include/jni.h" ] || { echo "falta jni.h en $JAVA_HOME"; exit 1; }
# El clang de dentro de la cadena de Xcode (el que usa depends) no sabe dónde
# está el SDK si no se le dice.
export SDKROOT=$(xcrun --sdk macosx --show-sdk-path)

# Boost 1.69 con el clang de Xcode 26 (Apple clang 17), dos arreglos. Idempotente.
# - Pasa -fcoalesce-templates a los clang de Darwin «antiguos», y este ya no lo
#   conoce (no hace nada desde hace años).
# - Boost.MPL da un enum fuera de rango en una constexpr; clang 16+ lo convierte
#   en error. Boost lo arregló después; aquí basta con el aviso de antes, y
#   también en todo lo que incluye sus cabeceras (wallet2 y el envoltorio).
# ZeroMQ (que no entra en la biblioteca, pero el cmake de Monero lo exige)
# compila con -Werror, y el SDK de macOS marca sprintf como obsoleto.
# unbound y sodium regeneran su configure con autoconf tras parchear
# configure.ac, y en el Mac no hay autoconf (ni sudo): esos dos configure se
# generan en WSL con los mismos parches (autoconf 2.72, el que usaron Linux,
# Windows y Android) y aquí solo se copian:
#   unbound: los dos parches de depends, autoconf.
#   sodium: disable-glibc-getrandom-getentropy.patch, autoconf (fix-whitespace
#           se aplica aquí después, como en la receta).
CONF=${CONF:-$RAIZ/configures}
for f in unbound-1.26.1 sodium-1.0.18; do
  [ -f "$CONF/$f" ] || { echo "falta $CONF/$f (se genera en WSL con autoconf)"; exit 1; }
done
SIN_ENUM=-Wno-enum-constexpr-conversion
# Y lo que incluye sus cabeceras en C++17 (wallet2 y el envoltorio): el libc++ de
# Xcode 26 ya no trae std::unary_function, que Boost 1.69 usa; libc++ deja
# recuperarlo con esta macro.
COMPAT="$SIN_ENUM -D_LIBCPP_ENABLE_CXX17_REMOVED_UNARY_BINARY_FUNCTION"
python3 - "$M/contrib/depends/packages" "$SIN_ENUM" "$CONF" <<'PY'
import os, sys
d, sin_enum, conf = sys.argv[1], sys.argv[2], sys.argv[3]
# (ancla, nueva, reemplaza): sin reemplazar, la nueva va detrás del ancla.
cambios = {
    "boost.mk": [
        ("  patch -p1 < $($(package)_patch_dir)/fix_arm_arch.patch &&\\\n",
         '  sed -i.orig "/-fcoalesce-templates ;/d" tools/build/src/tools/darwin.jam &&\\\n', False),
        ("$(package)_cxxflags_freebsd=-fPIC\n",
         "$(package)_cxxflags_darwin=" + sin_enum + "\n", False),
    ],
    "zeromq.mk": [
        ("  $(package)_config_opts_freebsd=--with-pic\n",
         "  $(package)_config_opts_darwin=--disable-Werror\n", False),
    ],
    "unbound.mk": [
        ("  autoconf && \\\n",
         "  cp " + conf + "/unbound-1.26.1 configure && chmod +x configure && \\\n", True),
    ],
    "sodium.mk": [
        ("  autoconf &&\\\n",
         "  cp " + conf + "/sodium-1.0.18 configure && chmod +x configure &&\\\n", True),
    ],
}
for nombre, lista in cambios.items():
    p = os.path.join(d, nombre); s = open(p).read()
    for ancla, nueva, reemplaza in lista:
        if nueva not in s:
            assert s.count(ancla) == 1, nombre + ": no encontrado: " + ancla
            s = s.replace(ancla, nueva if reemplaza else ancla + nueva)
            print(nombre + ": " + nueva.strip())
    open(p, "w").write(s)
PY

# 1) dependencias. Sin monederos físicos, sin consola, sin ccache.
t0=$(date +%s)
make -C "$M/contrib/depends" HOST="$HOST" -j"$J" darwin_packages="sodium" darwin_native_packages="" \
  native_packages="" OSX_MIN_VERSION="$MIN" build_darwin_DOWNLOAD=false
echo "depends_s=$(( $(date +%s) - t0 ))"
[ "${SOLO_DEPENDS:-0}" = 1 ] && exit 0

# 2) wallet2. El toolchain.cmake de depends da por hecho que se compila *hacia*
#    macOS desde Linux (native/bin/clang, -B con el ld64 cruzado); en el propio
#    Mac se cambian por el clang de Xcode, que ya trae su ar, ranlib y ld.
python3 - "$DEP/share/toolchain.cmake" "$DEP/share/toolchain-mac-nativo.cmake" "$(xcrun -f clang)" "$(xcrun -f clang++)" "$MIN" <<'PY'
import re, sys
ent, sal, cc, cxx, minimo = sys.argv[1:]
s = open(ent).read()
# depends escribe la ruta real (/Volumes/Macintosh_HD/Users/...) y CMake busca por
# /Users/...: con dos nombres para la misma carpeta, la raíz de búsqueda no
# casa y no encuentra OpenSSL. Un solo nombre, el de $HOME.
import os
dep = os.path.dirname(os.path.dirname(ent))
s = s.replace(os.path.realpath(dep), dep)
# La carpeta tal como la escribió depends (en el Mac, con /Volumes/... delante).
nativo = re.search(r"SET\(CMAKE_C_COMPILER (\S*/native/bin/)clang\)", s).group(1)
cambios = [
    ('SET(CMAKE_C_COMPILER ' + nativo + 'clang)', 'SET(CMAKE_C_COMPILER ' + cc + ')'),
    ('SET(CMAKE_CXX_COMPILER ' + nativo + 'clang++ -stdlib=libc++)', 'SET(CMAKE_CXX_COMPILER ' + cxx + ' -stdlib=libc++)'),
    ('  SET(CMAKE_C_FLAGS_INIT -B${_CMAKE_TOOLCHAIN_PREFIX})\n', ''),
    ('  SET(CMAKE_CXX_FLAGS_INIT -B${_CMAKE_TOOLCHAIN_PREFIX})\n', ''),
    ('SET(CLANG_TARGET "arm64-apple-darwin11")', 'SET(CLANG_TARGET "arm64-apple-macos' + minimo + '")'),
]
for viejo, nuevo in cambios:
    assert s.count(viejo) == 1, "toolchain.cmake: no encontrado: " + viejo
    s = s.replace(viejo, nuevo)
# El SDK del cruce (native/SDK, que aquí no existe) por el de Xcode, y el mínimo 10.8 por el nuestro.
for patron, nuevo in [(r'SET\(CMAKE_OSX_SYSROOT "[^"]*"\)', 'SET(CMAKE_OSX_SYSROOT "' + __import__("os").environ["SDKROOT"] + '")'),
                      (r'SET\(CMAKE_OSX_DEPLOYMENT_TARGET "[^"]*"\)', 'SET(CMAKE_OSX_DEPLOYMENT_TARGET "' + minimo + '")')]:
    s, n = re.subn(patron, lambda m: nuevo, s)
    assert n == 1, "toolchain.cmake: no encontrado: " + patron
open(sal, "w").write(s)
print("toolchain-mac-nativo.cmake")
PY
mkdir -p "$B"; cd "$B"
t0=$(date +%s)
"$CMAKE" -DCMAKE_TOOLCHAIN_FILE="$DEP/share/toolchain-mac-nativo.cmake" \
      -DCMAKE_BUILD_TYPE=Release -DSTATIC=ON -DBUILD_GUI_DEPS=ON -DBUILD_TESTS=OFF \
      -DUSE_DEVICE_TREZOR=OFF -DUSE_READLINE=OFF -DSTACK_TRACE=OFF -DMANUAL_SUBMODULES=1 \
      -DCMAKE_OSX_DEPLOYMENT_TARGET="$MIN" -DCMAKE_CXX_FLAGS="$COMPAT" .. > /dev/null
make -j"$JW" wallet_api
echo "wallet2_s=$(( $(date +%s) - t0 ))"

# 3) la biblioteca. ld64 no necesita --start-group: vuelve sobre los archivos
#    hasta que no queda nada por resolver. Solo salen los Java_* y JNI_OnLoad.
SAL="$AQUI/target/macos-aarch64"; mkdir -p "$SAL"
t0=$(date +%s)
xcrun clang++ -std=c++17 -O2 -fPIC -dynamiclib -fvisibility=hidden -mmacosx-version-min="$MIN" $COMPAT \
  -o "$SAL/libprivchat_monero.dylib" -install_name @rpath/libprivchat_monero.dylib \
  "$AQUI/src/monedero.cpp" "$AQUI/src/jni.cpp" \
  -I"$M/src" -I"$M/contrib/epee/include" -I"$M/external" -I"$M/external/easylogging++" \
  -I"$M/external/rapidjson/include" -I"$B/generated_include" -I"$B" -I"$DEP/include" \
  -I"$JAVA_HOME/include" -I"$JAVA_HOME/include/darwin" -DBOOST_ALL_NO_LIB=1 \
  -Wl,-exported_symbol,'_Java_es_secureaudit_p2pmsg_monero_MoneroNativo_*' -Wl,-exported_symbol,_JNI_OnLoad \
  -Wl,-dead_strip \
  $(find "$B" -name "*.a" | sort) "$DEP"/lib/libboost_*.a "$DEP"/lib/libssl.a \
  "$DEP"/lib/libcrypto.a "$DEP"/lib/libsodium.a "$DEP"/lib/libunbound.a "$DEP"/lib/libexpat.a \
  ${EXTRA_LD:-}
echo "envoltorio_s=$(( $(date +%s) - t0 ))"
# libiconv (LGPL) y ZeroMQ (MPL): fuera (definidos dentro; los de macOS, del sistema, valen).
N=$(nm -U "$SAL/libprivchat_monero.dylib" | grep -ci "libiconv\|zmq_" || true)
echo "simbolos libiconv/zmq definidos dentro: $N"
[ "$N" = "0" ] || { echo "libiconv o zmq dentro de la biblioteca"; exit 1; }
strip -x "$SAL/libprivchat_monero.dylib"
ls -l "$SAL/libprivchat_monero.dylib"
echo "pide: $(otool -L "$SAL/libprivchat_monero.dylib" | tail -n +2 | awk '{print $1}' | tr '\n' ' ')"
otool -L "$SAL/libprivchat_monero.dylib" | tail -n +2 | awk '{print $1}' | grep -v '^/usr/lib/\|^/System/Library/\|^@rpath/libprivchat_monero.dylib$' \
  && { echo "pide algo que macOS no trae"; exit 1; } || true
echo "exportados: $(nm -gU "$SAL/libprivchat_monero.dylib" | grep -c ' T ')"
nm -gU "$SAL/libprivchat_monero.dylib" | grep -v 'Java_es_secureaudit_p2pmsg_monero_MoneroNativo_\|JNI_OnLoad' \
  && { echo "sale algo más que la JNI"; exit 1; } || true
echo "minos: $(otool -l "$SAL/libprivchat_monero.dylib" | awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}')"
mkdir -p "$AQUI/../nativo/macos-aarch64"
cp "$SAL/libprivchat_monero.dylib" "$AQUI/../nativo/macos-aarch64/"
echo "LISTO: nativo/macos-aarch64/libprivchat_monero.dylib"
