#!/usr/bin/env bash
# privchat_habla.dll para Windows x86_64: las voces del sistema (SAPI 5 y
# OneCore), sin dependencias de fuera. Se ejecuta en Git Bash, con Visual
# Studio 2022 (MSVC) y CMake instalados. Deja la biblioteca en
# nativo/windows-x86_64/ y el programa de prueba en <salida>/Release/.
#
# Uso: B=<carpeta de salida> construir-windows.sh
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
B=${B:-$HOME/f3-habla/build-habla-win}
CMAKE=${CMAKE:-/c/Program Files/CMake/bin/cmake.exe}
JAVA=${PRIVCHAT_JAVA_HOME:-C:/Program Files/Java/jdk-21}
mkdir -p "$B"
if [ ! -f "$B/CMakeCache.txt" ]; then
  "$CMAKE" -S "$(cygpath -m "$AQUI")" -B "$(cygpath -m "$B")" -G "Visual Studio 17 2022" -A x64 -DPRIVCHAT_JAVA_HOME="$JAVA"
fi
"$CMAKE" --build "$(cygpath -m "$B")" --config Release --target privchat_habla probar_habla
mkdir -p "$AQUI/../nativo/windows-x86_64"
cp "$B/Release/privchat_habla.dll" "$AQUI/../nativo/windows-x86_64/"
ls -l "$AQUI/../nativo/windows-x86_64/privchat_habla.dll"
