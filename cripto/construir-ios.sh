#!/bin/sh
# Las bibliotecas estaticas de iOS de la caja cripto/ (se corre en el Mac).
# Solo staticlib: el cdylib no enlaza para el iPhone real y no hace falta.
set -e
cd "$(dirname "$0")"
export IPHONEOS_DEPLOYMENT_TARGET=15.0
cargo rustc --release --lib --target aarch64-apple-ios --crate-type staticlib
cargo rustc --release --lib --target aarch64-apple-ios-sim --crate-type staticlib
mkdir -p ../nativo/ios-arm64 ../nativo/ios-sim-arm64
cp target/aarch64-apple-ios/release/libprivchat_cripto.a ../nativo/ios-arm64/
cp target/aarch64-apple-ios-sim/release/libprivchat_cripto.a ../nativo/ios-sim-arm64/
for a in ../nativo/ios-arm64 ../nativo/ios-sim-arm64; do
  echo "$a: $(nm -g $a/libprivchat_cripto.a | grep -c ' T _pc_') simbolos pc_*"
done
