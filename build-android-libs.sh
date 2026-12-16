#!/usr/bin/env bash
# Builds every native library of PrivChat Messenger for Android, from source,
# into app/src/main/jniLibs/. Run it from the root of the complete source tree,
# after get-third-party.sh.
#
# The result does not depend on the folder: the paths of this machine are
# replaced, so two builds with the same tools give the same files.
#
#   NDK          Android NDK 27.2.12479018 (r27c), for Linux
#   Rust 1.96.0  with the three Android targets, and cargo-ndk 4.1.2
#   Go 1.27.0
#   CMake, Python 3, autoconf, automake, libtool, bison, gperf
set -euo pipefail
cd "$(dirname "$0")"
ROOT="$PWD"
: "${NDK:?Set NDK to the folder of the NDK 27.2.12479018}"
export NDK ANDROID_NDK_HOME="$NDK" RAIZ="$ROOT/third-party"
export J="${J:-$(nproc)}" JW="${JW:-$(nproc)}"
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
JNI="$ROOT/app/src/main/jniLibs"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
[ "$(go env GOVERSION)" = go1.27.0 ] || { echo "Go 1.27.0 is needed"; exit 1; }
case "$(rustc --version)" in "rustc 1.96.0 "*) ;; *) echo "Rust 1.96.0 is needed"; exit 1 ;; esac

# Rust: Tor (arti) and Codec2
for LIB in codec2 arti; do
  ( cd "$ROOT/$LIB-jni"
    export RUSTFLAGS="--remap-path-prefix=$CARGO_HOME=/cargo --remap-path-prefix=$ROOT=/privchat"
    export CFLAGS="-ffile-prefix-map=$CARGO_HOME=/cargo"
    cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -P 33 -o "$JNI" build --release --locked )
done

# Go: lyrebird, the pluggable transports of the Tor Project
LYREBIRD="$RAIZ/lyrebird"
if [ ! -d "$LYREBIRD/.git" ]; then
  git clone -q https://gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird.git "$LYREBIRD"
fi
git -C "$LYREBIRD" checkout -q fc105a0
while read -r ARCH ABI CLANG; do
  ( cd "$LYREBIRD"
    CGO_ENABLED=1 GOOS=android GOARCH=$ARCH CC="$TC/$CLANG" go build -trimpath -buildvcs=false \
      -ldflags="-s -w -checklinkname=0 -extldflags=-Wl,-z,max-page-size=16384" \
      -o "$JNI/$ABI/liblyrebird.so" ./cmd/lyrebird )
done <<'ABIS'
arm64 arm64-v8a aarch64-linux-android33-clang
arm armeabi-v7a armv7a-linux-androideabi33-clang
amd64 x86_64 x86_64-linux-android33-clang
ABIS

# C++: whisper.cpp, sherpa-onnx and bergamot-translator (64 bits only)
LAUNCHER="$RAIZ/without-paths.sh"
printf '#!/bin/sh\nexec "$@" -ffile-prefix-map=%s=/privchat\n' "$ROOT" > "$LAUNCHER"
LINKER="$RAIZ/without-build-id.sh"
printf '#!/bin/sh\nexec "$@" -Wl,--build-id=none\n' > "$LINKER"
chmod +x "$LAUNCHER" "$LINKER"
# marian writes its whole CMake cache, paths included, into the library.
sed -i -E '/^@PROJECT_CMAKE_CACHE(_ADVANCED)?@$/d' \
  "$RAIZ/bergamot-translator/3rd_party/marian-dev/src/common/build_info.cpp.in"
for ABI in arm64-v8a x86_64; do
  for LIB in voz habla traductor; do
    CMAKE_C_COMPILER_LAUNCHER="$LAUNCHER" CMAKE_CXX_COMPILER_LAUNCHER="$LAUNCHER" \
    CMAKE_C_LINKER_LAUNCHER="$LINKER" CMAKE_CXX_LINKER_LAUNCHER="$LINKER" \
      bash "$LIB-jni/construir-android.sh" "$ABI"
  done
done

# C++: the Monero wallet library and what it needs. OpenSSL and unbound write
# their install folder into the library, so this one is always built in the
# same place.
FIXED=/tmp/privchat-monero
rm -rf "$FIXED"; mkdir -p "$FIXED"
cp -a "$RAIZ/monero" "$FIXED/monero"
for ABI in arm64-v8a armeabi-v7a x86_64; do
  RAIZ="$FIXED" bash monero-jni/construir-android.sh "$ABI"
done
rm -rf "$FIXED"
