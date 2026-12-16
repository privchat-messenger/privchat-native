#!/usr/bin/env bash
# libprivchat_habla.so para Android: sherpa-onnx 2.0.3 (Apache-2.0, commit
# 38016c6e) con Supertonic-3, parcheado con parchear.py. La onnxruntime es la
# oficial de Maven Central, la misma que declara app/build.gradle.kts: aquí solo
# se enlaza contra ella; libonnxruntime.so la mete Gradle en el APK.
# Deja la biblioteca en app/src/main/jniLibs/<ABI>/.
#
# Uso (en WSL): construir-android.sh [arm64-v8a|x86_64]
#
# No hay armeabi-v7a: en 32 bits la app dice «No disponible», como con la
# traducción.
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
AQUI=$(cd "$(dirname "$0")" && pwd)
ABI=${1:-arm64-v8a}
case "$ABI" in arm64-v8a|x86_64) ;; *) echo "ABI no soportada: $ABI"; exit 2 ;; esac
API=${API:-30}; J=${J:-8}
RAIZ=${RAIZ:-$HOME/f3-habla}
NDK=${NDK:-$HOME/android-ndk-r27c}
grep -q "27.2.12479018" "$NDK/source.properties" || { echo "NDK no es el 27.2.12479018"; exit 1; }
S="$RAIZ/sherpa-onnx"; B="$RAIZ/build-habla-android-$ABI"
python3 "$AQUI/parchear.py" "$S"
# Las dos versiones tienen que ser la misma: el símbolo va con su número.
ORT=1.28.0; ORT_SUMA=f351a0638696f54b35184290dbc001d66daae17281ad0b548d2c70347d53b8a9
grep -qx "onnxruntime = \"$ORT\"" <(tr -d '\r' < "$AQUI/../gradle/libs.versions.toml") || { echo "la onnxruntime de gradle/libs.versions.toml no es la $ORT"; exit 1; }
O="$RAIZ/onnxruntime-android-$ORT"
if [ ! -f "$O.aar" ]; then
  curl -fsSL -o "$O.parte" "https://repo1.maven.org/maven2/com/microsoft/onnxruntime/onnxruntime-android/$ORT/onnxruntime-android-$ORT.aar"
  mv "$O.parte" "$O.aar"
fi
echo "$ORT_SUMA  $O.aar" | sha256sum -c --quiet
rm -rf "$O"; mkdir -p "$O"
python3 -m zipfile -e "$O.aar" "$O"
export SHERPA_ONNXRUNTIME_LIB_DIR="$O/jni/$ABI" SHERPA_ONNXRUNTIME_INCLUDE_DIR="$O/headers"
t0=$(date +%s)
cmake -S "$AQUI" -B "$B" -DSHERPA_DIR="$S" -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$ABI" -DANDROID_PLATFORM="android-$API" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_EXPORT_COMPILE_COMMANDS=ON > "$B.log" 2>&1 || { tail -30 "$B.log"; exit 1; }
cmake --build "$B" --target privchat_habla -j"$J" >> "$B.log" 2>&1 || { grep -E "error|undefined" "$B.log" | head -30; tail -15 "$B.log"; exit 1; }
grep -q -- '-march=native\|-mcpu=native' "$B/compile_commands.json" && { echo "compilado para ESTA máquina"; exit 1; }
SO=$(find "$B" -maxdepth 1 -name libprivchat_habla.so | head -1)
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
SAL="$AQUI/target/android-$ABI"; mkdir -p "$SAL"
cp "$SO" "$SAL/libprivchat_habla.so"
"$TC/llvm-strip" --strip-unneeded "$SAL/libprivchat_habla.so"
echo "compilar_s=$(( $(date +%s) - t0 ))"
L="$SAL/libprivchat_habla.so"
ls -l "$L"
"$TC/llvm-readelf" -lW "$L" | grep -q "GNU_STACK.*RWE" && { echo "pila ejecutable"; exit 1; } || true
# Páginas de 16 KiB (Android 15+).
"$TC/llvm-readelf" -lW "$L" | awk '$1=="LOAD"{print $NF}' | sort -u | tr '\n' ' '; echo "<- alineación de LOAD"
"$TC/llvm-readelf" -lW "$L" | awk '$1=="LOAD" && $NF!="0x4000"{mal=1} END{exit mal}' || { echo "LOAD sin alinear a 16 KiB"; exit 1; }
echo "exportados: $("$TC/llvm-nm" -D --defined-only "$L" | grep -c ' T ')"
"$TC/llvm-nm" -D --defined-only "$L" | grep ' T ' | grep -v 'Java_es_secureaudit_p2pmsg_traduccion_HablaNativa_' && { echo "sale algo más que la JNI"; exit 1; } || true
# Ni sockets ni resolución de nombres: la biblioteca no habla con nadie.
"$TC/llvm-nm" -D --undefined-only "$L" | grep -wE 'socket|connect|getaddrinfo|gethostbyname|sendto|recvfrom' && { echo "importa funciones de red"; exit 1; } || true
"$TC/llvm-readelf" -dW "$L" | grep NEEDED
"$TC/llvm-readelf" -dW "$L" | grep -q 'NEEDED.*\[libonnxruntime.so\]' || { echo "no enlaza con la onnxruntime de Maven"; exit 1; }
"$TC/llvm-readelf" -dW "$L" | grep -E 'RUNPATH|RPATH' && { echo "lleva una ruta de búsqueda dentro"; exit 1; } || true
mkdir -p "$AQUI/../app/src/main/jniLibs/$ABI"
cp "$L" "$AQUI/../app/src/main/jniLibs/$ABI/"
