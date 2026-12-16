#!/usr/bin/env bash
# En WSL: los dos configure que construir-macos.sh copia en el Mac (allí no hay
# autoconf ni sudo). Los mismos parches de contrib/depends y el mismo autoconf
# (2.72, en ~/herramientas/bin) que usaron Linux, Windows y Android.
# Uso: monero-jni/generar-configures-macos.sh <carpeta de salida>
# y luego: scp <carpeta>/* <Mac>:monero-mac/configures/
set -euo pipefail
export PATH="$HOME/herramientas/bin:$HOME/.local/bin:$PATH"
SAL=$(mkdir -p "${1:?carpeta de salida}" && cd "$1" && pwd)
D=${RAIZ:-$HOME/monero-fase0}/monero/contrib/depends
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
cd "$T"
tar xzf "$D/sources/unbound-1.26.1.tar.gz"
( cd unbound-1.26.1
  patch -p1 -s < "$D/patches/unbound/disable-glibc-reallocarray.patch"
  patch -p1 -s < "$D/patches/unbound/hardcode_config_date.patch"
  autoconf 2>/dev/null
  cp configure "$SAL/unbound-1.26.1" )
tar xzf "$D/sources/libsodium-1.0.18.tar.gz"
( cd libsodium-1.0.18
  patch -p1 -s < "$D/patches/sodium/disable-glibc-getrandom-getentropy.patch"
  autoconf 2>/dev/null
  cp configure "$SAL/sodium-1.0.18"
  patch -p1 -s --dry-run < "$D/patches/sodium/fix-whitespace.patch" )   # el que va después, en el Mac
sha256sum "$SAL/unbound-1.26.1" "$SAL/sodium-1.0.18"
