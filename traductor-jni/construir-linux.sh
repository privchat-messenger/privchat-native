#!/usr/bin/env bash
# libprivchat_traductor.so para Linux x86_64 (escritorio y pruebas JVM), sobre
# bergamot-translator (MPL-2.0, commit 9271618e) ya compilado en
# $RAIZ/bergamot-translator/build-linux. Deja la biblioteca en
# nativo/linux-x86_64/ y en traductor-jni/target/linux-x86_64/.
#
# Bergamot se compila antes así (receta de la F0, docs/mediciones/traduccion-2026-12-05):
#   cmake -S . -B build-linux -DCMAKE_BUILD_TYPE=Release -DUSE_WASM_COMPATIBLE_SOURCE=ON \
#         -DSSPLIT_USE_INTERNAL_PCRE2=ON -DCOMPILE_TESTS=OFF -DUSE_MKL=OFF
# con el parche de parches/sin-senales.sh aplicado (Marian no puede instalar
# manejadores de SIGSEGV dentro de la JVM).
#
# En WSL: JAVA_HOME con los jni.h (por defecto ~/jdk21).
set -euo pipefail
AQUI=$(cd "$(dirname "$0")" && pwd)
RAIZ=${RAIZ:-$HOME/f0-traduccion}
JAVA_HOME=${JAVA_HOME:-$HOME/jdk21}
F="$RAIZ/bergamot-translator"; B="${B:-$F/build-portable}"; T="$B/3rd_party/marian-dev/src/3rd_party"
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
bash "$AQUI/parchear.sh" "$F"
if [ ! -f "$B/libmarian.a" ]; then
  cmake -S "$F" -B "$B" -DCMAKE_BUILD_TYPE=Release -DUSE_WASM_COMPATIBLE_SOURCE=ON -DSSPLIT_USE_INTERNAL_PCRE2=ON     -DCOMPILE_TESTS=OFF -DUSE_MKL=OFF -DBUILD_ARCH=x86-64-v2 -DCMAKE_EXPORT_COMPILE_COMMANDS=ON > "$B.log" 2>&1
  cmake --build "$B" -j"${J:-8}" >> "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
fi
grep -q 'PRIVCHAT_CON_SENALES' "$F/3rd_party/marian-dev/src/common/logging.cpp" || { echo "falta parchear.sh"; exit 1; }
# Para repartir: nada de -march=native (un Celeron sin AVX2 moriría con SIGILL).
grep -q -- '-march=native' "$B/compile_commands.json" && { echo "bergamot está compilado para ESTA máquina; hace falta -DBUILD_ARCH=x86-64-v2"; exit 1; }
SAL="$AQUI/target/linux-x86_64"; mkdir -p "$SAL"
# Las mismas opciones con las que se compiló bergamot (definiciones e inclusiones).
OPC=$(python3 - "$B" <<'PY'
import json, shlex, sys
for e in json.load(open(sys.argv[1] + "/compile_commands.json")):
    if e["file"].endswith("src/translator/service.cpp"):
        a = shlex.split(e["command"]); f = [x for x in a if x.startswith(("-I", "-D", "-std", "-m"))]
        for i, x in enumerate(a):
            if x == "-isystem": f += ["-isystem", a[i + 1]]
        print(" ".join(shlex.quote(x) for x in f)); break
PY
)
t0=$(date +%s)
# -fvisibility=hidden y --exclude-libs: solo salen los Java_*. Nada de Marian,
# sentencepiece ni pcre2 queda a la vista de las otras bibliotecas del proceso.
eval g++ $OPC -O2 -fPIC -shared -fvisibility=hidden -o "$SAL/libprivchat_traductor.so" \
  "$AQUI/src/traductor.cpp" "$AQUI/src/jni.cpp" -I"$AQUI" -I"$JAVA_HOME/include" -I"$JAVA_HOME/include/linux" \
  -Wl,--exclude-libs,ALL -Wl,--no-undefined -Wl,-z,noexecstack -Wl,-z,relro,-z,now \
  -Wl,--start-group "$B/src/translator/libbergamot-translator.a" "$B/libmarian.a" "$B/libssplit.a" \
  "$B/lib/libpcre2-8.a" "$T/sentencepiece/src/libsentencepiece_train.a" "$T/sentencepiece/src/libsentencepiece.a" \
  "$T/intgemm/libintgemm.a" "$T/onnxjs/src/wasm-ops/libonnx-sgemm.a" -Wl,--end-group \
  -static-libstdc++ -static-libgcc -lpthread -ldl
strip --strip-unneeded "$SAL/libprivchat_traductor.so"
echo "compilar_s=$(( $(date +%s) - t0 ))"
ls -l "$SAL/libprivchat_traductor.so"
readelf -lW "$SAL/libprivchat_traductor.so" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
echo "exportados: $(nm -D --defined-only "$SAL/libprivchat_traductor.so" | grep -c ' T ')"
nm -D --defined-only "$SAL/libprivchat_traductor.so" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_TraductorNativo_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
nm -D --undefined-only "$SAL/libprivchat_traductor.so" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
ldd "$SAL/libprivchat_traductor.so"
mkdir -p "$AQUI/../nativo/linux-x86_64"
cp "$SAL/libprivchat_traductor.so" "$AQUI/../nativo/linux-x86_64/"
