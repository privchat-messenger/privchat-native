#!/usr/bin/env bash
# Los parches de PrivChat sobre bergamot-translator (commit 9271618e). Idempotente.
# Con perl y no con sed: el mismo guion corre en Linux (GNU) y en el Mac (BSD).
# uso: parchear.sh <árbol de bergamot-translator>
set -euo pipefail
B=$1
L="$B/3rd_party/marian-dev/src/common/logging.cpp"
# 1. Marian no instala manejadores de SIGSEGV/SIGFPE: dentro de la JVM y de ART
#    esas señales son del entorno (comprobaciones de null, puntos seguros), y
#    un manejador ajeno convierte un NullPointerException en un aborto.
#    (Las tres primeras sustituciones deshacen formas viejas de este parche.)
perl -pi -e 's|^  // PrivChat: sin manejadores.*\n||; s|^  \(void\)setErrorHandlers;$|  setErrorHandlers();|; s|^  // setErrorHandlers\(\);$|  setErrorHandlers();|' "$L"
grep -q 'PRIVCHAT_CON_SENALES' "$L" || perl -0pi -e 's|(static void setErrorHandlers\(\) \{.*?)#ifdef __unix__|$1#ifdef PRIVCHAT_CON_SENALES  // PrivChat: las señales son de la JVM|s' "$L"
grep -q 'PRIVCHAT_CON_SENALES' "$L" || { echo "no se pudo parchear logging.cpp"; exit 1; }
# 2. La envoltura se compila desde dentro (traductor-jni/CMakeLists.txt).
grep -q PRIVCHAT_TRADUCTOR_DIR "$B/CMakeLists.txt" || printf '\n# PrivChat: la envoltura se compila desde dentro, con las mismas opciones.\nif(PRIVCHAT_TRADUCTOR_DIR)\n  add_subdirectory(${PRIVCHAT_TRADUCTOR_DIR} privchat_traductor)\nendif()\n' >> "$B/CMakeLists.txt"
# 3. Windows (MSVC): el pcre2 interno de ssplit es estático.
S="$B/3rd_party/ssplit-cpp/CMakeLists.txt"
grep -q 'add_compile_definitions(PCRE2_STATIC)' "$S" || perl -0pi -e 's|^(project\()|add_compile_definitions(PCRE2_STATIC)\n$1|m' "$S"
# 4. macOS/iOS: zlib redefine fdopen con el SDK nuevo; y sin -Werror en Marian.
Z=$(find "$B/3rd_party" -name zutil.h | head -1)
[ -n "$Z" ] && perl -pi -e 's/#if defined\(MACOS\) \|\| defined\(TARGET_OS_MAC\)/#if defined(MACOS)/' "$Z"
perl -pi -e 's/ -Werror\b//g' "$B/3rd_party/marian-dev/CMakeLists.txt"
# 5. Apple: el pcre2 interno es un proyecto externo y no hereda el destino: sin
#    esto sale para el macOS de la máquina aunque se compile para iOS (y con el
#    mínimo de la máquina en macOS). En iOS, además, sin JIT (no hay páginas
#    ejecutables) y sin sus ejecutables de prueba.
P="$B/3rd_party/ssplit-cpp/cmake/FindPCRE2.cmake"
grep -q 'PrivChat: Apple' "$P" || perl -0pi -e 's|(  endif\(ANDROID\)\n)|$1\n  # PrivChat: Apple. El proyecto externo no hereda el destino.\n  if(APPLE)\n    LIST(APPEND PCRE2_CONFIGURE_OPTIONS -DCMAKE_OSX_DEPLOYMENT_TARGET=\${CMAKE_OSX_DEPLOYMENT_TARGET} -DCMAKE_POLICY_VERSION_MINIMUM=3.5)\n    if(CMAKE_SYSTEM_NAME STREQUAL "iOS")\n      LIST(APPEND PCRE2_CONFIGURE_OPTIONS -DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_SYSROOT=\${CMAKE_OSX_SYSROOT} -DPCRE2_SUPPORT_JIT=OFF -DPCRE2_BUILD_PCRE2GREP=OFF -DPCRE2_BUILD_TESTS=OFF -DCMAKE_MACOSX_BUNDLE=OFF)\n    endif()\n  endif()\n|' "$P"
grep -q 'PrivChat: Apple' "$P" || { echo "no se pudo parchear FindPCRE2.cmake"; exit 1; }
echo "parches aplicados en $B"
