#!/bin/sh
# Las bibliotecas estaticas de arti para iOS (se corre en el Mac): la frontera
# extern "C" (feature capi), sin JNI y sin transportes conectables (pt), que en
# iOS no pueden existir. Solo staticlib, como en cripto/construir-ios.sh.
set -e
cd "$(dirname "$0")"
export IPHONEOS_DEPLOYMENT_TARGET=15.0
for par in "aarch64-apple-ios ios-arm64" "aarch64-apple-ios-sim ios-sim-arm64"; do
  set -- $par
  cargo rustc --release --lib --target "$1" --no-default-features --features capi,pt --crate-type staticlib
  mkdir -p "../nativo/$2"
  cp "target/$1/release/libprivchat_arti.a" "../nativo/$2/"
  echo "$2: $(nm -g ../nativo/$2/libprivchat_arti.a | grep -c ' T _pa_') simbolos pa_*"
done
