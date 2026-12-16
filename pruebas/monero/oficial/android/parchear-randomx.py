"""RandomX sin JIT en Android (fase 0 del monedero, docs/diseno-monedero-monero.md §7).

El JIT de arm64 de RandomX (ensamblador, jit_compiler_a64_static.S) no enlaza en
una biblioteca compartida tan grande como libwallet («relocation
R_AARCH64_CONDBR19 out of range»). Un monedero no mina ni valida la prueba de
trabajo, así que en Android RandomX va por su camino sin JIT
(JitCompilerFallback), que ya existe para otras arquitecturas.

Solo cambia Android (__ANDROID__ en C++, ANDROID en CMake); x86_64 queda igual.
Idempotente. Uso: python3 parchear-randomx.py <raíz de monero>
"""
import os
import sys

raiz = sys.argv[1]
hpp = os.path.join(raiz, "external", "randomx", "src", "common.hpp")
cml = os.path.join(raiz, "external", "randomx", "CMakeLists.txt")

s = open(hpp).read()
viejo = "#elif defined(__aarch64__)\n\t#define RANDOMX_HAVE_COMPILER 1"
nuevo = "#elif defined(__aarch64__) && !defined(__ANDROID__)\n\t#define RANDOMX_HAVE_COMPILER 1"
if nuevo not in s:
    assert s.count(viejo) == 1, "common.hpp: no encontrado"
    open(hpp, "w").write(s.replace(viejo, nuevo))
    print("common.hpp parcheado")

c = open(cml).read()
viejo = 'if(ARM_ID STREQUAL "aarch64" OR ARM_ID STREQUAL "arm64" OR ARM_ID STREQUAL "armv8-a")'
nuevo = 'if((ARM_ID STREQUAL "aarch64" OR ARM_ID STREQUAL "arm64" OR ARM_ID STREQUAL "armv8-a") AND NOT ANDROID)'
if nuevo not in c:
    assert c.count(viejo) == 1, "CMakeLists.txt: no encontrado"
    open(cml, "w").write(c.replace(viejo, nuevo))
    print("CMakeLists.txt parcheado")
print("randomx sin JIT en Android")
