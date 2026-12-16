#!/bin/bash
# La traducción para Apple, en el Mac (docs/diseno-traduccion-chats.md §4.5),
# sobre bergamot-translator (MPL-2.0, commit 9271618e) con parchear.sh:
#
#   macos    -> nativo/macos-aarch64/libprivchat_traductor.dylib (JNI, como en el PC)
#   ios      -> nativo/ios-arm64/libprivchat_traductor.a         (API C, cinterop)
#   ios-sim  -> nativo/ios-sim-arm64/libprivchat_traductor.a
#
# Uso (en el Mac): construir-apple.sh macos|ios|ios-sim
#
# La .a de iOS es UN solo objeto (ld -r) en el que solo quedan a la vista las
# pc_trad_*: Marian trae su zlib, su protobuf y su sentencepiece, y sueltos en
# el enlace de la app chocarían con los de las otras bibliotecas.
set -euo pipefail
export PATH="$(dirname "$(find ~/herramientas-cmake -name cmake -type f | head -1)"):$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
QUE=${1:-macos}
RAIZ=${RAIZ:-$HOME/f0-traduccion}
F="$RAIZ/bergamot-translator"; B="$F/build-privchat-$QUE"
J=${J:-8}
bash "$AQUI/parchear.sh" "$F"
COMUN="-DCMAKE_BUILD_TYPE=Release -DSSPLIT_USE_INTERNAL_PCRE2=ON -DCOMPILE_TESTS=OFF -DUSE_MKL=OFF -DBUILD_ARCH=armv8-a -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DPRIVCHAT_TRADUCTOR_DIR=$AQUI"
t0=$(date +%s)
case "$QUE" in
  macos)
    JAVA_HOME=${JAVA_HOME:-$(/usr/libexec/java_home -v 21 2>/dev/null || ls -d ~/jdk*/Contents/Home | head -1)}
    # shellcheck disable=SC2086
    cmake -S "$F" -B "$B" $COMUN -DCMAKE_OSX_DEPLOYMENT_TARGET=12.0 -DPRIVCHAT_JAVA_HOME="$JAVA_HOME" > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
    cmake --build "$B" --target privchat_traductor -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Undefined|ld: " "$B.log" | head -30; exit 1; }
    D=$(find "$B" -name libprivchat_traductor.dylib | head -1)
    SAL="$AQUI/../nativo/macos-aarch64"; mkdir -p "$SAL"
    cp "$D" "$SAL/libprivchat_traductor.dylib"; strip -x "$SAL/libprivchat_traductor.dylib"
    S="$SAL/libprivchat_traductor.dylib"
    ls -l "$S"; file "$S"; otool -L "$S"
    echo "exportados: $(nm -gU "$S" | grep -c ' T ')"
    nm -gU "$S" | grep ' T ' | grep -v '_Java_es_secureaudit_p2pmsg_traduccion_TraductorNativo_' && { echo "sale algo más que la JNI"; exit 1; } || true
    nm -u "$S" | grep -wE '_socket|_connect|_getaddrinfo|_gethostbyname|_sendto|_recvfrom' && { echo "importa funciones de red"; exit 1; } || true
    ;;
  ios|ios-sim)
    if [ "$QUE" = ios ]; then SDK=iphoneos; CARPETA=ios-arm64; else SDK=iphonesimulator; CARPETA=ios-sim-arm64; fi
    # shellcheck disable=SC2086
    cmake -S "$F" -B "$B" $COMUN -DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT=$SDK -DCMAKE_OSX_DEPLOYMENT_TARGET=15.0 \
      -DCMAKE_SYSTEM_PROCESSOR=arm64 -DIOS_ARCH=arm64 \
      -DCOMPILE_LIBRARY_ONLY=ON -DCMAKE_MACOSX_BUNDLE=OFF -DPRIVCHAT_ESTATICA=ON > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
    cmake --build "$B" --target privchat_traductor -j"$J" >> "$B.log" 2>&1 || { grep -E "error|Undefined|ld: " "$B.log" | head -30; exit 1; }
    # Todas las .a de las que depende, en un solo objeto con solo pc_trad_* a la vista.
    # También libsentencepiece_train: Marian la nombra (SentencePieceVocab::create) aunque aquí nunca
    # se entrena, y sin ella la app no enlaza (el enlace del framework no la echa en falta; el de la app sí).
    LIBS=$(find "$B" -name '*.a' ! -name 'libprivchat_traductor_unida.a' | grep -v -E '/libspm_|gtest|gmock' | sort)
    printf '_pc_trad_cargar\n_pc_trad_traducir\n_pc_trad_liberar\n_pc_trad_soltar\n_pc_trad_cargados\n' > "$B/exportados.txt"
    P=$(find "$B" -name libprivchat_traductor.a | head -1)
    # shellcheck disable=SC2086
    if [ "$QUE" = ios ]; then TRIPLE=arm64-apple-ios15.0; else TRIPLE=arm64-apple-ios15.0-simulator; fi
    xcrun --sdk $SDK clang -r -nostdlib -target $TRIPLE -o "$B/privchat_traductor.o" -Wl,-exported_symbols_list,"$B/exportados.txt" \
      -Wl,-force_load,"$P" $(echo "$LIBS" | grep -v "$P") 2> "$B/ld.log" || { head -30 "$B/ld.log"; exit 1; }
    SAL="$AQUI/../nativo/$CARPETA"; mkdir -p "$SAL"
    rm -f "$SAL/libprivchat_traductor.a"
    xcrun --sdk $SDK libtool -static -o "$SAL/libprivchat_traductor.a" "$B/privchat_traductor.o" 2>/dev/null
    S="$SAL/libprivchat_traductor.a"
    ls -l "$S"; lipo -info "$S"; otool -l "$S" | grep -m1 -A4 LC_BUILD_VERSION | tr '\n' ' '; echo
    echo "a la vista: $(nm -gU "$S" 2>/dev/null | grep -c ' T ')"; nm -gU "$S" 2>/dev/null | grep ' T '
    echo "sin resolver que no son del sistema:"; nm -u "$S" 2>/dev/null | grep -v -E '^_(_|mem|str|pthread|malloc|free|calloc|realloc|f|std|dispatch|os_|v?s?n?printf|abort|exit|getenv|time|clock|local|gm|mk|q|bsearch|sys|read|write|open|close|stat|lseek|ato|to|is|pow|exp|log|sqrt|sin|cos|tan|ceil|floor|round|trunc|l?l?abs|rand|sra|sig|nan|ld|mm|mun|un|rename|remove|get|set|dl|va|wc|mb|bz|bcopy|access|chdir|mkdir|rmdir|opendir|readdir|closedir|puts|putc|perror|raise|div|at|sleep|usleep|nl_|new|del|Z|objc|NS|CF|kCF|backtrace|vm_|mach|host_|task_|Unwind|cbl|vDSP|accelerate|lround|lrint|rint|hypot|cb|erf|lgamma|tgamma|scal|modf|frexp|nearby|remaind|copysign|fma|fmi|fmo|fde|cos|acos|asin|atan)' | head -20 || true
    ;;
  *) echo "uso: construir-apple.sh macos|ios|ios-sim"; exit 2 ;;
esac
echo "compilar_s=$(( $(date +%s) - t0 ))"
