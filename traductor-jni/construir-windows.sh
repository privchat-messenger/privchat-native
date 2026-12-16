#!/usr/bin/env bash
# privchat_traductor.dll para Windows x86_64, sobre bergamot-translator (MPL-2.0,
# commit 9271618e) con los parches de parchear.sh. Se ejecuta en Git Bash, con
# Visual Studio 2022 (MSVC) y CMake instalados. Deja la biblioteca en
# nativo/windows-x86_64/.
#
# Uso: RAIZ=<carpeta con bergamot-translator/> construir-windows.sh
#
# El camino «compatible con WASM» (sin BLAS ni hilos de Marian), como el
# emulador de Android: x86-64 de base, sin -march=native.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:?falta RAIZ (la carpeta que contiene bergamot-translator)}
CMAKE=${CMAKE:-/c/Program Files/CMake/bin/cmake.exe}
JAVA=${PRIVCHAT_JAVA_HOME:-C:/Program Files/Java/jdk-21}
F="$RAIZ/bergamot-translator"; B="$F/build-win"
bash "$AQUI/parchear.sh" "$F"
if [ ! -f "$B/CMakeCache.txt" ]; then
  "$CMAKE" -S "$F" -B "$B" -G "Visual Studio 17 2022" -A x64 \
    -DBUILD_ARCH=x86-64 -DUSE_WASM_COMPATIBLE_SOURCE=ON -DUSE_MKL=OFF -DUSE_STATIC_LIBS=ON \
    -DSSPLIT_USE_INTERNAL_PCRE2=ON -DCOMPILE_TESTS=OFF \
    -DPRIVCHAT_TRADUCTOR_DIR="$(cygpath -m "$AQUI")" -DPRIVCHAT_JAVA_HOME="$JAVA"
fi
"$CMAKE" --build "$B" --config Release --target privchat_traductor
DLL="$B/privchat_traductor/Release/privchat_traductor.dll"
mkdir -p "$AQUI/../nativo/windows-x86_64"
cp "$DLL" "$AQUI/../nativo/windows-x86_64/"
ls -l "$AQUI/../nativo/windows-x86_64/privchat_traductor.dll"
