#!/bin/sh
# Compila EL MISMO lyrebird del Tor Project (commit fijado, el de Android) como
# BIBLIOTECA para iPhone y para el simulador: `-buildmode=c-archive`.
# iOS no deja lanzar procesos hijos, asi que el binario suelto no sirve; el
# codigo de obfs4 es identico (docs/diseno-puentes-apple.md §4.bis).
#
#   sh construir-lyrebird-ios.sh            # simulador y aparato
#   SOLO=sim sh construir-lyrebird-ios.sh
set -e
cd "$(dirname "$0")"
COMMIT=${LYREBIRD_COMMIT:-fc105a0}          # el mismo que app/build.gradle.kts
GO=${GO:-$HOME/go/bin/go}
SRC=${SRC:-$HOME/lyrebird-src}
RAIZ=$PWD/..
mkdir -p "$RAIZ/nativo/ios-arm64" "$RAIZ/nativo/ios-sim-arm64"

if [ ! -d "$SRC/.git" ]; then
  mkdir -p "$SRC"
  git clone https://gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird.git "$SRC"
fi
cd "$SRC"
git fetch --depth 50 origin
git checkout "$COMMIT"
# La envoltura vive en nuestro arbol y se copia AL LADO del main de lyrebird:
# asi `main()` es el suyo, sin tocar una linea de su codigo.
cp "$OLDPWD/lyrebird-ios/privchat.go" ./cmd/lyrebird/privchat.go
trap 'rm -f "$SRC/cmd/lyrebird/privchat.go"' EXIT

compilar() {
  PLATAFORMA=$1; ARCO=$2; MIN=$3; CARPETA=$4
  SALIDA=$RAIZ/nativo/$CARPETA
  SDK=$(xcrun --sdk "$PLATAFORMA" --show-sdk-path)
  CLANG=$(xcrun --sdk "$PLATAFORMA" --find clang)
  echo "== $CARPETA ($PLATAFORMA)"
  CGO_ENABLED=1 GOOS=ios GOARCH=$ARCO \
    CC="$CLANG" \
    CGO_CFLAGS="-isysroot $SDK -target $ARCO-apple-$MIN" \
    CGO_LDFLAGS="-isysroot $SDK -target $ARCO-apple-$MIN" \
    "$GO" build -buildmode=c-archive -trimpath \
      -o "$SALIDA/liblyrebird.a" ./cmd/lyrebird
  # La cabecera que genera Go es la misma para los dos; el cinterop la lee de
  # arti-jni/lyrebird-ios/ (ver nucleo/build.gradle.kts).
  cp "$SALIDA/liblyrebird.h" "$RAIZ/arti-jni/lyrebird-ios/lyrebird.h"
  ls -la "$SALIDA/liblyrebird.a"
}

[ "$SOLO" = "dispositivo" ] || compilar iphonesimulator arm64 ios15.0-simulator ios-sim-arm64
[ "$SOLO" = "sim" ] || compilar iphoneos arm64 ios15.0 ios-arm64
echo "listo"
