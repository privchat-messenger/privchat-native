#!/usr/bin/env bash
# Fetches the third-party sources of the C++ libraries, at the pinned commits,
# into third-party/. The build scripts look for them in $RAIZ:
#
#   bash get-third-party.sh [whisper] [bergamot] [sherpa] [monero]     (all by default)
#   export RAIZ="$PWD/third-party"
#   bash voz-jni/construir-linux.sh
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p third-party; cd third-party
WHAT="${*:-whisper bergamot sherpa monero}"
fetch() { # directory url commit
  if [ ! -d "$1/.git" ]; then
    git init -q "$1"
    git -C "$1" remote add origin "$2"
  fi
  git -C "$1" fetch -q --depth 1 origin "$3"
  git -C "$1" checkout -q FETCH_HEAD
  git -C "$1" submodule update -q --init --recursive --depth 1
  echo "$1 $(git -C "$1" rev-parse HEAD)"
}
for W in $WHAT; do
  case "$W" in
    whisper)  fetch whisper.cpp https://github.com/ggml-org/whisper.cpp.git 197887742188b0ca0368e350b6815e57a80e1375
              git -C whisper.cpp rev-parse HEAD > COMMIT ;;
    bergamot) fetch bergamot-translator https://github.com/browsermt/bergamot-translator.git 9271618ebbdc5d21ac4dc4df9e72beb7ce644774 ;;
    sherpa)   fetch sherpa-onnx https://github.com/k2-fsa/sherpa-onnx.git 38016c6e0622e90bf417c35e8b47e0eb805af417 ;;
    monero)   fetch monero https://github.com/monero-project/monero.git refs/tags/v0.18.5.4
              case "$(git -C monero rev-parse HEAD)" in 85f036ba*) ;; *) echo "monero is not at the pinned commit"; exit 1 ;; esac ;;
    *) echo "unknown: $W"; exit 2 ;;
  esac
done
