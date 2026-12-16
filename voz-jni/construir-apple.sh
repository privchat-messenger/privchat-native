#!/bin/bash
# La transcripción para Apple, en el Mac (docs/diseno-traduccion-chats.md §9),
# sobre whisper.cpp (MIT, commit 19788774) en $RAIZ/whisper.cpp:
#
#   macos    -> nativo/macos-aarch64/libprivchat_voz.dylib (JNI, como en el PC)
#   ios      -> nativo/ios-arm64/libprivchat_voz.a         (API C, cinterop)
#   ios-sim  -> nativo/ios-sim-arm64/libprivchat_voz.a
#
# Uso (en el Mac): construir-apple.sh macos|ios|ios-sim
#
# Solo CPU: ni Metal ni CoreML. Sí Accelerate (del sistema), que es lo que
# whisper.cpp usa en ARM de Apple para el álgebra.
#
# La .a de iOS es UN solo objeto (ld -r) en el que solo quedan a la vista las
# pc_voz_*: ggml suelto en el enlace de la app podría chocar con otra copia.
set -euo pipefail
export PATH="$(dirname "$(find ~/herramientas-cmake -name cmake -type f | head -1)"):$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
QUE=${1:-macos}
RAIZ=${RAIZ:-$HOME/f0-traduccion}
W="$RAIZ/whisper.cpp"; B="$RAIZ/voz-build-$QUE"
J=${J:-8}
[ "$(cat "$W/COMMIT" 2>/dev/null || git -C "$W" rev-parse HEAD)" = 197887742188b0ca0368e350b6815e57a80e1375 ] || { echo "whisper.cpp no está en el commit fijado"; exit 1; }
COMUN="-DCMAKE_BUILD_TYPE=Release -DWHISPER_DIR=$W"
t0=$(date +%s)
case "$QUE" in
  macos)
    JAVA_HOME=${JAVA_HOME:-$(/usr/libexec/java_home -v 21 2>/dev/null || (ls -d ~/jdk*/Contents/Home ~/jdk/*/Contents/Home 2>/dev/null || true) | head -1)}
    # shellcheck disable=SC2086
    cmake -S "$AQUI" -B "$B" $COMUN -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=12.0 -DPRIVCHAT_JAVA_HOME="$JAVA_HOME" > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
    cmake --build "$B" --target privchat_voz -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Undefined|ld: " "$B.log" | head -30; exit 1; }
    D=$(find "$B" -name libprivchat_voz.dylib | head -1)
    SAL="$AQUI/../nativo/macos-aarch64"; mkdir -p "$SAL"
    cp "$D" "$SAL/libprivchat_voz.dylib"; strip -x "$SAL/libprivchat_voz.dylib"
    S="$SAL/libprivchat_voz.dylib"
    ls -l "$S"; file "$S"; otool -L "$S"
    echo "exportados: $(nm -gU "$S" | grep -c ' T ')"
    nm -gU "$S" | grep ' T ' | grep -v '_Java_es_secureaudit_p2pmsg_traduccion_VozNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
    nm -u "$S" | grep -wE '_socket|_connect|_getaddrinfo|_gethostbyname|_sendto|_recvfrom' && { echo "importa funciones de red"; exit 1; } || true
    # El programa de prueba, con las mismas bibliotecas.
    LIBS=$(find "$B" -name '*.a' | sort | tr '\n' ' ')
    # shellcheck disable=SC2086
    clang++ -std=c++17 -O2 -mmacosx-version-min=12.0 -o "$B/probar" "$AQUI/pruebas/probar.cpp" "$AQUI/src/voz.cpp" \
      -I"$AQUI" -I"$W/include" -I"$W/ggml/include" $LIBS -framework Accelerate -framework Foundation
    echo "probar: $B/probar"
    ;;
  ios|ios-sim)
    if [ "$QUE" = ios ]; then SDK=iphoneos; CARPETA=ios-arm64; TRIPLE=arm64-apple-ios15.0; else SDK=iphonesimulator; CARPETA=ios-sim-arm64; TRIPLE=arm64-apple-ios15.0-simulator; fi
    # shellcheck disable=SC2086
    cmake -S "$AQUI" -B "$B" $COMUN -DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT=$SDK -DCMAKE_OSX_DEPLOYMENT_TARGET=15.0 \
      -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_SYSTEM_PROCESSOR=arm64 -DCMAKE_MACOSX_BUNDLE=OFF -DPRIVCHAT_ESTATICA=ON > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
    cmake --build "$B" --target privchat_voz -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Undefined|ld: " "$B.log" | head -30; exit 1; }
    P=$(find "$B" -name libprivchat_voz.a | head -1)
    LIBS=$(find "$B" -name '*.a' ! -path "$P" | sort)
    printf '_pc_voz_cargar\n_pc_voz_transcribir\n_pc_voz_transcribir_rapido\n_pc_voz_liberar\n_pc_voz_avance\n_pc_voz_cancelar\n_pc_voz_soltar\n_pc_voz_cargados\n' > "$B/exportados.txt"
    # shellcheck disable=SC2086
    xcrun --sdk $SDK clang -r -nostdlib -target $TRIPLE -o "$B/privchat_voz.o" -Wl,-exported_symbols_list,"$B/exportados.txt" \
      -Wl,-force_load,"$P" $LIBS 2> "$B/ld.log" || { head -30 "$B/ld.log"; exit 1; }
    SAL="$AQUI/../nativo/$CARPETA"; mkdir -p "$SAL"
    rm -f "$SAL/libprivchat_voz.a"
    xcrun --sdk $SDK libtool -static -o "$SAL/libprivchat_voz.a" "$B/privchat_voz.o" 2>/dev/null
    S="$SAL/libprivchat_voz.a"
    ls -l "$S"; lipo -info "$S"; otool -l "$S" | grep -m1 -A4 LC_BUILD_VERSION | tr '\n' ' '; echo
    echo "a la vista: $(nm -gU "$S" 2>/dev/null | grep -c ' T ')"; nm -gU "$S" 2>/dev/null | grep ' T '
    echo "de red:"; nm -u "$S" 2>/dev/null | grep -wE '_socket|_connect|_getaddrinfo|_gethostbyname|_sendto|_recvfrom' || echo "  nada"
    ;;
  *) echo "uso: construir-apple.sh macos|ios|ios-sim"; exit 2 ;;
esac
echo "compilar_s=$(( $(date +%s) - t0 ))"
