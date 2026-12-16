#!/usr/bin/env bash
# privchat_voz.dll para Windows x86_64, sobre whisper.cpp (MIT, commit
# 19788774). Se ejecuta en Git Bash, con Visual Studio 2022 (MSVC) y CMake
# instalados. Deja la biblioteca en nativo/windows-x86_64/.
#
# Uso: RAIZ=<carpeta con whisper.cpp/> construir-windows.sh
#
# whisper.cpp se trae con `git archive` del commit fijado (sin .git): el
# guion comprueba el fichero COMMIT que se deja al lado.
# AVX2 + FMA + F16C (/arch:AVX2), que voz.cpp comprueba antes de cargar.
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:?falta RAIZ (la carpeta que contiene whisper.cpp)}
CMAKE=${CMAKE:-/c/Program Files/CMake/bin/cmake.exe}
JAVA=${PRIVCHAT_JAVA_HOME:-C:/Program Files/Java/jdk-21}
W="$RAIZ/whisper.cpp"; B="$RAIZ/build-voz-win"
grep -q 197887742188b0ca0368e350b6815e57a80e1375 "$RAIZ/COMMIT" || { echo "whisper.cpp no es el commit fijado"; exit 1; }
if [ ! -f "$B/CMakeCache.txt" ]; then
  "$CMAKE" -S "$(cygpath -m "$AQUI")" -B "$(cygpath -m "$B")" -G "Visual Studio 17 2022" -A x64 \
    -DWHISPER_DIR="$(cygpath -m "$W")" -DPRIVCHAT_JAVA_HOME="$JAVA"
fi
"$CMAKE" --build "$(cygpath -m "$B")" --config Release --target privchat_voz
DLL="$B/Release/privchat_voz.dll"
mkdir -p "$AQUI/../nativo/windows-x86_64"
cp "$DLL" "$AQUI/../nativo/windows-x86_64/"
ls -l "$AQUI/../nativo/windows-x86_64/privchat_voz.dll"
