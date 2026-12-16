#!/usr/bin/env bash
# libprivchat_habla.so para Linux x86_64 (escritorio y pruebas JVM): sherpa-onnx
# 2.0.3 (Apache-2.0, commit 38016c6e) con Supertonic-3, en $RAIZ/sherpa-onnx,
# parcheado con parchear.py. Deja la biblioteca en nativo/linux-x86_64/ y el
# programa de prueba en $RAIZ/build-habla-linux/probar_habla.
#
# onnxruntime: la estática 1.28.2 que baja el propio CMake de sherpa-onnx
# (csukuangfj/onnxruntime-libs, compilada para glibc 2.17). Esa biblioteca usa
# la ABI ANTIGUA de std::string, así que todo se compila con
# -D_GLIBCXX_USE_CXX11_ABI=0: mezclarlas revienta al arrancar
# («munmap_chunk(): invalid pointer», visto el 06-12-2026).
#
# En WSL: JAVA_HOME con los jni.h (por defecto ~/jdk21).
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/f3-habla}
JAVA_HOME=${JAVA_HOME:-$HOME/jdk21}
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
S="$RAIZ/sherpa-onnx"; B="$RAIZ/build-habla-linux"
python3 "$AQUI/parchear.py" "$S"
t0=$(date +%s)
cmake -S "$AQUI" -B "$B" -DSHERPA_DIR="$S" -DPRIVCHAT_JAVA_HOME="$JAVA_HOME" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_CXX_FLAGS="-D_GLIBCXX_USE_CXX11_ABI=0" -DCMAKE_EXPORT_COMPILE_COMMANDS=ON > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
cmake --build "$B" --target privchat_habla probar_habla -j"${J:-8}" >> "$B.log" 2>&1 || { grep -E "error|undefined" "$B.log" | head -30; tail -15 "$B.log"; exit 1; }
grep -q -- '-march=native' "$B/compile_commands.json" && { echo "compilado para ESTA máquina"; exit 1; }
echo "compilar_s=$(( $(date +%s) - t0 ))"
SO=$(find "$B" -maxdepth 1 -name libprivchat_habla.so | head -1)
SAL="$AQUI/../nativo/linux-x86_64"; mkdir -p "$SAL"
cp "$SO" "$SAL/libprivchat_habla.so"
strip --strip-unneeded "$SAL/libprivchat_habla.so"
S2="$SAL/libprivchat_habla.so"
ls -l "$S2"
readelf -lW "$S2" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
echo "exportados: $(nm -D --defined-only "$S2" | grep -c ' T ')"
nm -D --defined-only "$S2" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_HablaNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
nm -D --undefined-only "$S2" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
ldd "$S2"
