#!/usr/bin/env bash
# libprivchat_ble.so for Linux: Bluetooth LE (BlueZ over D-Bus).
# Leaves it in nativo/linux-<arch>/, where the desktop app and the bot pick it up.
#   bash ble-jni/build-linux.sh [x86_64|aarch64]
set -euo pipefail
cd "$(dirname "$0")"
ARCH="${1:-$(uname -m)}"
case "$ARCH" in x86_64|aarch64) ;; *) echo "unsupported architecture: $ARCH"; exit 1 ;; esac
TARGET="$ARCH-unknown-linux-gnu"
cargo build --release --locked --target "$TARGET"
mkdir -p "../nativo/linux-$ARCH"
cp "target/$TARGET/release/libprivchat_ble.so" "../nativo/linux-$ARCH/"
ls -l "../nativo/linux-$ARCH/libprivchat_ble.so"
