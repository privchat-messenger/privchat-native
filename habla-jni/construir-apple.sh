#!/bin/bash
# «Escuchar la traducción» para macOS, en el Mac (docs/diseno-traduccion-chats.md
# §4.3): nativo/macos-aarch64/libprivchat_habla.dylib (JNI, como en el PC),
# sobre AVSpeechSynthesizer. No enlaza nada de fuera: solo marcos del sistema.
#
# En iPhone no hay biblioteca: el mismo sintetizador se llama desde Kotlin
# (nucleo/src/iosMain/.../HablaIos.kt).
#
# Uso (en el Mac): construir-apple.sh
set -euo pipefail
export PATH="$(dirname "$(find ~/herramientas-cmake -name cmake -type f | head -1)"):$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/f3-habla}; mkdir -p "$RAIZ"
B="$RAIZ/habla-build-macos"
JAVA_HOME=${JAVA_HOME:-$(/usr/libexec/java_home -v 21 2>/dev/null || (ls -d ~/jdk*/Contents/Home ~/jdk/*/Contents/Home 2>/dev/null || true) | head -1)}
t0=$(date +%s)
cmake -S "$AQUI" -B "$B" -DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=12.0 \
  -DPRIVCHAT_JAVA_HOME="$JAVA_HOME" > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
cmake --build "$B" --target privchat_habla probar_habla -j4 >> "$B.log" 2>&1 || { grep -E "error|Undefined|ld: " "$B.log" | head -30; exit 1; }
D=$(find "$B" -name libprivchat_habla.dylib | head -1)
SAL="$AQUI/../nativo/macos-aarch64"; mkdir -p "$SAL"
cp "$D" "$SAL/libprivchat_habla.dylib"; strip -x "$SAL/libprivchat_habla.dylib"
S="$SAL/libprivchat_habla.dylib"
ls -l "$S"; file "$S"; otool -L "$S"
echo "exportados: $(nm -gU "$S" | grep -c ' T ')"
nm -gU "$S" | grep ' T ' | grep -v '_Java_es_secureaudit_p2pmsg_traduccion_HablaNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
nm -u "$S" | grep -wE '_socket|_connect|_getaddrinfo|_gethostbyname|_sendto|_recvfrom' && { echo "importa funciones de red"; exit 1; } || true
echo "probar: $B/probar_habla"
echo "compilar_s=$(( $(date +%s) - t0 ))"
