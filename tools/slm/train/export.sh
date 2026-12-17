#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
ADAPTER=${1:-out/lora/final}
NAME=${2:-qwen3-0.6b-slm}
TAG=b12400
SRC=llama.cpp-src
TAR="$SRC/$TAG.tar.gz"
LLAMA_CPP_TAR_SHA256=b980871f203e1901805a34966987af8d3167decb3c08fef6c0b2fa7f79632059
PY=${PY:-.venv/bin/python}
[ -x "$PY" ] || PY=python3
export SSL_CERT_FILE=${SSL_CERT_FILE:-/etc/ssl/certs/ca-certificates.crt}
export REQUESTS_CA_BUNDLE=${REQUESTS_CA_BUNDLE:-/etc/ssl/certs/ca-certificates.crt}

BASE=$("$PY" - <<'PY'
import json
try:
    with open("train_config.json", encoding="utf-8") as f:
        print(json.load(f).get("base_model") or "base/Qwen3-0.6B")
except (OSError, ValueError):
    print("base/Qwen3-0.6B")
PY
)

NEED_TAR=0
[ -f "$SRC/convert_hf_to_gguf.py" ] || NEED_TAR=1
[ -d "$SRC/conversion" ] || NEED_TAR=1
if [ "$NEED_TAR" = 1 ]; then
  if [ ! -f "$TAR" ]; then
    mkdir -p "$SRC"
    curl -fL --retry 3 -o "$TAR" "https://github.com/ggml-org/llama.cpp/archive/refs/tags/$TAG.tar.gz"
  fi
  if ! echo "$LLAMA_CPP_TAR_SHA256  $TAR" | sha256sum -c -; then
    rm -f "$TAR"
    echo "export: $TAR failed its SHA-256 check and was removed; rerun to download it again" >&2
    exit 2
  fi
fi
if [ ! -f "$SRC/convert_hf_to_gguf.py" ]; then
  tar xzf "$TAR" -C "$SRC" --strip-components=1 "llama.cpp-$TAG/convert_hf_to_gguf.py" "llama.cpp-$TAG/gguf-py" "llama.cpp-$TAG/LICENSE"
fi
[ -d "$SRC/conversion" ] || tar xzf "$TAR" -C "$SRC" --strip-components=1 "llama.cpp-$TAG/conversion"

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
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64|Linux-amd64) ASSET=llama-$TAG-bin-ubuntu-x64.tar.gz ;;
    *)
      echo "export: no preinstalled llama-quantize and no pinned download for $(uname -s) $(uname -m); set LLAMA_QUANTIZE to a trusted binary" >&2
      exit 2
      ;;
  esac
  if [ -z "${LLAMA_QUANTIZE_SHA256:-}" ]; then
    echo "export: set LLAMA_QUANTIZE_SHA256 to verify $ASSET, or set LLAMA_QUANTIZE to a preinstalled binary" >&2
    exit 2
  fi
  mkdir -p bin
  curl -fL --retry 3 -o "bin/$ASSET" "https://github.com/ggml-org/llama.cpp/releases/download/$TAG/$ASSET"
  if ! echo "$LLAMA_QUANTIZE_SHA256  bin/$ASSET" | sha256sum -c -; then
    rm -f "bin/$ASSET"
    echo "export: bin/$ASSET failed its SHA-256 check and was removed; rerun to download it again" >&2
    exit 2
  fi
  mkdir -p "bin/llama-$TAG"
  tar xzf "bin/$ASSET" -C "bin/llama-$TAG" --strip-components=1
  Q=$(find "bin/llama-$TAG" -name 'llama-quantize*' -type f | head -1)
  if [ -z "$Q" ]; then
    echo "export: llama-quantize was not found in bin/$ASSET" >&2
    exit 2
  fi
fi
export LD_LIBRARY_PATH="$(dirname "$Q"):${LD_LIBRARY_PATH:-}"

mkdir -p out
"$PY" merge.py "$BASE" "$ADAPTER" out/merged
PYTHONPATH="$SRC/gguf-py" "$PY" "$SRC/convert_hf_to_gguf.py" out/merged --outtype f16 --outfile "out/$NAME-f16.gguf"
"$Q" "out/$NAME-f16.gguf" "out/$NAME-Q4_K_M.gguf" Q4_K_M
(cd out && sha256sum "$NAME-Q4_K_M.gguf" | tee "$NAME-Q4_K_M.gguf.sha256")
ls -la "out/$NAME-Q4_K_M.gguf"
