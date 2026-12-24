#!/usr/bin/env bash
# privchat_monero.dll para Windows x86_64 (escritorio), con MinGW desde WSL
# (docs/diseno-monedero-monero.md §7: Monero no compila con MSVC). Mismo árbol
# de wallet2 que Linux (~/monero-fase0/monero), con su depends para
# x86_64-w64-mingw32. Deja la DLL en nativo/windows-x86_64/.
#
# Sin sudo: depends exige la variante *posix* de MinGW (hilos de C++11); en vez
# de `update-alternatives`, unos enlaces en ~/herramientas/mingw-posix/bin la
# ponen delante en el PATH.
#
# Licencias (§7): Boost.Locale va con el motor de Windows (winapi) y **sin
# iconv**, así que libiconv (LGPL) no entra en la DLL; ICU tampoco se compila.
# Se comprueba al final con nm.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/monero-fase0}
HOST=x86_64-w64-mingw32
# Carpeta "-gc": wallet2 compilado con cada función en su sección (§4.196).
M="$RAIZ/monero"; B="$M/build-$HOST-gc"; DEP="$M/contrib/depends/$HOST"
J=${J:-8}; JW=${JW:-4}
JNI_WIN=${JNI_WIN:-/mnt/c/Program Files/Java/jdk-21/include}
[ -f "$JNI_WIN/jni.h" ] && [ -f "$JNI_WIN/win32/jni_md.h" ] || { echo "faltan jni.h y win32/jni_md.h en $JNI_WIN"; exit 1; }

POSIX="$HOME/herramientas/mingw-posix/bin"; mkdir -p "$POSIX"
for h in gcc g++ gcc-ar gcc-nm gcc-ranlib; do ln -sf "/usr/bin/$HOST-$h-posix" "$POSIX/$HOST-$h"; done
export PATH="$POSIX:$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
$HOST-g++ --version | head -1 | grep -q posix || { echo "no es la variante posix"; exit 1; }

# Boost.Locale sin iconv en Windows (idempotente).
python3 - "$M/contrib/depends/packages/boost.mk" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
linea = "$(package)_config_opts_mingw32=binary-format=pe target-os=windows threadapi=win32 runtime-link=static"
nueva = linea + " boost.locale.iconv=off boost.locale.winapi=on"
if nueva not in s:
    assert s.count(linea + "\n") == 1, "boost.mk: no encontrado"
    open(p, "w").write(s.replace(linea + "\n", nueva + "\n"))
    print("boost.mk: Boost.Locale sin iconv en MinGW")
PY

t0=$(date +%s)
make -C "$M/contrib/depends" HOST="$HOST" -j"$J" mingw32_packages="sodium" mingw32_native_packages=""
echo "depends_s=$(( $(date +%s) - t0 ))"

mkdir -p "$B"; cd "$B"
t0=$(date +%s)
cmake -DCMAKE_TOOLCHAIN_FILE="$DEP/share/toolchain.cmake" \
      -DCMAKE_BUILD_TYPE=Release -DSTATIC=ON -DBUILD_GUI_DEPS=ON -DBUILD_TESTS=OFF \
      -DUSE_DEVICE_TREZOR=OFF -DUSE_READLINE=OFF -DSTACK_TRACE=OFF -DMANUAL_SUBMODULES=1 \
      -DCMAKE_C_FLAGS="-ffunction-sections -fdata-sections" -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections" .. > /dev/null
python3 "$AQUI/parchear-genesis.py" "$M"   # el génesis sin el minero (§4.196)
make -j"$JW" wallet_api
echo "wallet2_s=$(( $(date +%s) - t0 ))"

SAL="$AQUI/target/windows-x86_64"; mkdir -p "$SAL"
t0=$(date +%s)
# Todo estático (libstdc++, libgcc, winpthreads y libssp, la protección de pila
# con la que se compila Monero, dentro): la DLL no pide nada
# que no traiga Windows.
$HOST-g++ -std=c++17 -O2 -ffunction-sections -fdata-sections -shared -o "$SAL/privchat_monero.dll" \
  "$AQUI/src/monedero.cpp" "$AQUI/src/jni.cpp" "$AQUI/src/sin_minero.cpp" \
  -I"$M/src" -I"$M/contrib/epee/include" -I"$M/external" -I"$M/external/easylogging++" \
  -I"$M/external/rapidjson/include" -I"$B/generated_include" -I"$B" -I"$DEP/include" \
  -I"$JNI_WIN" -I"$JNI_WIN/win32" -DBOOST_ALL_NO_LIB=1 -DWIN32_LEAN_AND_MEAN -w \
  -Wl,--gc-sections -Wl,-Map="$SAL/enlace.map" -Wl,--exclude-all-symbols -Wl,--dynamicbase -Wl,--nxcompat -Wl,--high-entropy-va \
  -Wl,--start-group $(find "$B" -name "*.a" | sort) "$DEP"/lib/libboost_*.a "$DEP"/lib/libssl.a \
  "$DEP"/lib/libcrypto.a "$DEP"/lib/libsodium.a "$DEP"/lib/libunbound.a "$DEP"/lib/libexpat.a -Wl,--end-group \
  -static -static-libgcc -static-libstdc++ -lws2_32 -lwsock32 -lmswsock -liphlpapi -lcrypt32 -lbcrypt -luserenv \
  -l:libssp.a
echo "envoltorio_s=$(( $(date +%s) - t0 ))"
# libiconv (LGPL) y ZeroMQ (MPL): fuera. Antes de quitar los símbolos.
N=$($HOST-nm "$SAL/privchat_monero.dll" 2>/dev/null | grep -ci "libiconv\|zmq_" || true)
echo "simbolos libiconv/zmq: $N"
[ "$N" = "0" ] || { echo "libiconv o zmq dentro de la DLL"; exit 1; }
# Sin el minero (2026-12-21, implementacion.md §4.196): src/sin_minero.cpp,
# delante de las bibliotecas, evita que el enlazador saque miner.cpp.o,
# rx-slow-hash.c.o y RandomX; --gc-sections tira además lo que el monedero no
# alcanza (el resto del nodo). El mapa del enlace lo comprueba.
grep -q "miner\.cpp\.o\|librandomx\.a(\|rx-slow-hash\|blockchain\.cpp\.o\|cryptonote_core\.cpp\.o\|db_lmdb" "$SAL/enlace.map" && { echo "el minero o RandomX han entrado en el enlace"; exit 1; } || true
$HOST-strip --strip-unneeded "$SAL/privchat_monero.dll"
grep -qai "randomx\|start-mining\|background mining" "$SAL/privchat_monero.dll" && { echo "queda texto del minero"; exit 1; } || true
ls -l "$SAL/privchat_monero.dll"

# Lo que pide y lo que da.
echo "importa: $($HOST-objdump -p "$SAL/privchat_monero.dll" | sed -n 's/^\s*DLL Name: //p' | sort | tr '\n' ' ')"
EXP=$($HOST-objdump -p "$SAL/privchat_monero.dll" | sed -n '/\[Ordinal\/Name Pointer\] Table/,/^$/p' | grep -c "Java_\|JNI_OnLoad" || true)
echo "exportados JNI: $EXP"
# Las cabeceras de Boost.Serialization y Boost.Archive marcan lo suyo como exportable
# (BOOST_SYMBOL_EXPORT) y salen aunque se pida --exclude-all-symbols. En
# Windows no pisan a nadie: no hay espacio de símbolos global y cada DLL
# resuelve sus importaciones por el nombre de la DLL. Se cuentan, nada más.
OTROS=$($HOST-objdump -p "$SAL/privchat_monero.dll" | sed -n '/\[Ordinal\/Name Pointer\] Table/,/^$/p' | grep -E '^\s*\[ *[0-9]+\] ' | grep -vc "Java_es_secureaudit_p2pmsg_monero_MoneroNativo_\|JNI_OnLoad\|5boost13serialization\|5boost7archive" || true)
echo "exportados que no son JNI ni Boost.Serialization/Archive: $OTROS"
[ "$OTROS" = "0" ] || { echo "sale algo más que la JNI"; exit 1; }
mkdir -p "$AQUI/../nativo/windows-x86_64"
cp "$SAL/privchat_monero.dll" "$AQUI/../nativo/windows-x86_64/"
echo "LISTO: nativo/windows-x86_64/privchat_monero.dll"
