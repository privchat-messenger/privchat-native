#!/usr/bin/env bash
# libprivchat_voz.so para Linux x86_64 (escritorio y pruebas JVM), sobre
# whisper.cpp (MIT, commit 19788774) en $RAIZ/whisper.cpp. Deja la biblioteca
# en nativo/linux-x86_64/ y en voz-jni/target/linux-x86_64/, y el programa de
# prueba en voz-jni/target/linux-x86_64/probar.
#
# Solo CPU, sin OpenMP (hilos propios de ggml) y sin -march=native: lo que se
# reparte tiene que arrancar en cualquier x86-64 con AVX2 (VARIANTE=avx2, por
# defecto) o con solo SSE4.2 (VARIANTE=base).
#
# En WSL: JAVA_HOME con los jni.h (por defecto ~/jdk21).
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/f0-traduccion}
JAVA_HOME=${JAVA_HOME:-$HOME/jdk21}
VARIANTE=${VARIANTE:-avx2}
W="$RAIZ/whisper.cpp"; B="$W/build-privchat-$VARIANTE"
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
[ "$(git -C "$W" rev-parse HEAD)" = 197887742188b0ca0368e350b6815e57a80e1375 ] || { echo "whisper.cpp no está en el commit fijado"; exit 1; }
case "$VARIANTE" in
  avx2) SIMD="-DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON" ;;
  base) SIMD="-DGGML_SSE42=ON -DGGML_AVX=OFF -DGGML_AVX2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF -DGGML_BMI2=OFF" ;;
  *) echo "VARIANTE=avx2|base"; exit 1 ;;
esac
if [ ! -f "$B/src/libwhisper.a" ]; then
  cmake -S "$W" -B "$B" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF $SIMD \
    -DGGML_OPENMP=OFF -DGGML_CCACHE=OFF -DGGML_LLAMAFILE=ON -DWHISPER_BUILD_EXAMPLES=OFF -DWHISPER_BUILD_TESTS=OFF \
    -DWHISPER_BUILD_SERVER=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DCMAKE_EXPORT_COMPILE_COMMANDS=ON \
    -DCMAKE_C_FLAGS="-ffunction-sections -fdata-sections" -DCMAKE_CXX_FLAGS="-ffunction-sections -fdata-sections" > "$B.log" 2>&1
  cmake --build "$B" -j"${J:-8}" >> "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
fi
grep -q -- '-march=native' "$B/compile_commands.json" && { echo "whisper.cpp está compilado para ESTA máquina"; exit 1; }
SAL="$AQUI/target/linux-x86_64"; [ "$VARIANTE" = avx2 ] || SAL="$SAL-$VARIANTE"; mkdir -p "$SAL"
LIBS=$(find "$B" -name '*.a' | sort | tr '\n' ' ')
t0=$(date +%s)
g++ -std=c++17 -O2 -fPIC -shared -fvisibility=hidden -o "$SAL/libprivchat_voz.so" \
  "$AQUI/src/voz.cpp" "$AQUI/src/jni.cpp" -I"$AQUI" -I"$W/include" -I"$W/ggml/include" \
  -I"$JAVA_HOME/include" -I"$JAVA_HOME/include/linux" \
  -Wl,--exclude-libs,ALL -Wl,--no-undefined -Wl,-z,noexecstack -Wl,-z,relro,-z,now -Wl,--gc-sections \
  -Wl,--start-group $LIBS -Wl,--end-group -static-libstdc++ -static-libgcc -lpthread -ldl -lm
strip --strip-unneeded "$SAL/libprivchat_voz.so"
g++ -std=c++17 -O2 -o "$SAL/probar" "$AQUI/pruebas/probar.cpp" "$AQUI/src/voz.cpp" -I"$AQUI" -I"$W/include" -I"$W/ggml/include" \
  -Wl,--start-group $LIBS -Wl,--end-group -lpthread -ldl -lm
echo "compilar_s=$(( $(date +%s) - t0 ))"
ls -l "$SAL/libprivchat_voz.so"
readelf -lW "$SAL/libprivchat_voz.so" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
echo "exportados: $(nm -D --defined-only "$SAL/libprivchat_voz.so" | grep -c ' T ')"
nm -D --defined-only "$SAL/libprivchat_voz.so" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_VozNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
nm -D --undefined-only "$SAL/libprivchat_voz.so" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
ldd "$SAL/libprivchat_voz.so"
if [ "$VARIANTE" = avx2 ]; then
  mkdir -p "$AQUI/../nativo/linux-x86_64"
  cp "$SAL/libprivchat_voz.so" "$AQUI/../nativo/linux-x86_64/"
fi
