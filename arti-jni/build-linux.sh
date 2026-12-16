#!/usr/bin/env bash
# libprivchat_arti.so for Linux: Tor (arti) for the desktop app and the bot.
# Leaves it in nativo/linux-<arch>/, where the desktop app and the bot pick it up.
#   bash arti-jni/build-linux.sh [x86_64|aarch64]
set -euo pipefail
cd "$(dirname "$0")"
ARCH="${1:-$(uname -m)}"
case "$ARCH" in x86_64|aarch64) ;; *) echo "unsupported architecture: $ARCH"; exit 1 ;; esac
TARGET="$ARCH-unknown-linux-gnu"
cargo build --release --locked --target "$TARGET"
mkdir -p "../nativo/linux-$ARCH"
cp "target/$TARGET/release/libprivchat_arti.so" "../nativo/linux-$ARCH/"
ls -l "../nativo/linux-$ARCH/libprivchat_arti.so"
