#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
ADAPTER=${1:-out/lora/final}
NAME=${2:-qwen3-0.6b-slm}
TAG=b12400
SRC=llama.cpp-src
PY=${PY:-.venv/bin/python}
[ -x "$PY" ] || PY=python3
export SSL_CERT_FILE=${SSL_CERT_FILE:-/etc/ssl/certs/ca-certificates.crt}
export REQUESTS_CA_BUNDLE=${REQUESTS_CA_BUNDLE:-/etc/ssl/certs/ca-certificates.crt}

if [ ! -f "$SRC/convert_hf_to_gguf.py" ]; then
  mkdir -p "$SRC"
  [ -f "$SRC/$TAG.tar.gz" ] || curl -fL -C - --retry 3 -o "$SRC/$TAG.tar.gz" "https://github.com/ggml-org/llama.cpp/archive/refs/tags/$TAG.tar.gz"
  tar xzf "$SRC/$TAG.tar.gz" -C "$SRC" --strip-components=1 "llama.cpp-$TAG/convert_hf_to_gguf.py" "llama.cpp-$TAG/gguf-py" "llama.cpp-$TAG/LICENSE"
fi
[ -d "$SRC/conversion" ] || tar xzf "$SRC/$TAG.tar.gz" -C "$SRC" --strip-components=1 "llama.cpp-$TAG/conversion"

Q=${LLAMA_QUANTIZE:-}
if [ -z "$Q" ]; then
  for candidate in "bin/llama-$TAG/llama-quantize" bin/llama-quantize; do
    if [ -x "$candidate" ]; then
      Q=$candidate
      break
    fi
  done
fi
if [ -z "$Q" ]; then
  case "$(uname -s)" in
    Linux) ASSET=llama-$TAG-bin-ubuntu-x64.tar.gz ;;
    *) ASSET=llama-$TAG-bin-win-cuda-12.4-x64.zip ;;
  esac
  mkdir -p bin
  curl -fL -C - --retry 3 -o "bin/$ASSET" "https://github.com/ggml-org/llama.cpp/releases/download/$TAG/$ASSET"
  case $ASSET in
    *.zip) unzip -oq "bin/$ASSET" -d "bin/llama-$TAG" ;;
    *) mkdir -p "bin/llama-$TAG" && tar xzf "bin/$ASSET" -C "bin/llama-$TAG" --strip-components=1 ;;
  esac
  Q=$(find "bin/llama-$TAG" -name 'llama-quantize*' -type f | head -1)
fi
export LD_LIBRARY_PATH="$(dirname "$Q"):${LD_LIBRARY_PATH:-}"

mkdir -p out
"$PY" merge.py base/Qwen3-0.6B "$ADAPTER" out/merged
PYTHONPATH="$SRC/gguf-py" "$PY" "$SRC/convert_hf_to_gguf.py" out/merged --outtype f16 --outfile "out/$NAME-f16.gguf"
"$Q" "out/$NAME-f16.gguf" "out/$NAME-Q4_K_M.gguf" Q4_K_M
(cd out && sha256sum "$NAME-Q4_K_M.gguf" | tee "$NAME-Q4_K_M.gguf.sha256")
ls -la "out/$NAME-Q4_K_M.gguf"
