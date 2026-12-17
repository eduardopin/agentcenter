#!/usr/bin/env bash
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OUT=${1:-$ROOT/pack-retrain.zip}
case "$OUT" in
  /*) ;;
  *) OUT="$PWD/$OUT" ;;
esac
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
P="$WORK/pack-retrain"
mkdir -p "$P/tools/slm/train" "$P/tools/slm/eval"

copy() {
  if [ ! -f "$ROOT/$1" ]; then
    echo "make_zip: missing $1" >&2
    rm -f "$OUT"
    exit 1
  fi
  cp "$ROOT/$1" "$P/$2"
}

copy tools/slm/train/train.py tools/slm/train/train.py
copy tools/slm/train/merge.py tools/slm/train/merge.py
copy tools/slm/train/label.py tools/slm/train/label.py
copy tools/slm/train/build_dataset.py tools/slm/train/build_dataset.py
copy tools/slm/train/train_config.json tools/slm/train/train_config.json
copy tools/slm/train/verify_model.sh tools/slm/train/verify_model.sh
copy tools/slm/train/export.sh tools/slm/train/export.sh
copy tools/slm/common.py tools/slm/common.py
copy tools/slm/scrub.py tools/slm/scrub.py
copy tools/slm/build_dataset.py tools/slm/build_dataset.py
copy tools/slm/eval/golden_eval.py tools/slm/eval/golden_eval.py
copy tools/slm/train/pyproject.toml pyproject.toml

for f in "$ROOT"/tools/slm/eval/*.gbnf "$ROOT"/tools/slm/eval/*.system.txt; do
  [ -f "$f" ] || continue
  cp "$f" "$P/tools/slm/eval/"
done

if [ -z "$(find "$P/tools/slm/eval" -name '*.gbnf' -print -quit)" ]; then
  echo "make_zip: no grammar files in tools/slm/eval" >&2
  rm -f "$OUT"
  exit 1
fi
if [ -z "$(find "$P/tools/slm/eval" -name '*.system.txt' -print -quit)" ]; then
  echo "make_zip: no system prompts in tools/slm/eval" >&2
  rm -f "$OUT"
  exit 1
fi

cat > "$P/README.md" <<'MD'
SLM retraining pack

Scripts and eval assets needed to retrain the pane state and command router
classifiers and to verify the delivered model. No model weights, no raw panes
and no dataset archives are inside this archive.

Layout

    tools/slm/train/     build, label, train, merge, export and verify scripts
    tools/slm/           shared paths, label enums, teacher call and scrubbing
    tools/slm/eval/      golden evaluation, GBNF grammars and system prompts
    pyproject.toml       training dependencies

Retrain

The archive carries no data. Copy `golden_state.jsonl` and `golden_router.jsonl`
from the repository into `tools/slm/data/`, and add any local captures there,
before the first build step.

Run `uv sync` in the directory that holds `pyproject.toml`: the pack root in an
unpacked archive, or `tools/slm/train` in the repository.

1. Put the base model in `tools/slm/train/base/Qwen3-0.6B` or set
   `base_model` in `train_config.json` to a Hugging Face repository id.
2. Build the raw sets with `python3 tools/slm/train/build_dataset.py
   --allow-teacher` for synthetic rows, or `--real-only` to build from local
   data only. Without one of the two flags the script exits 2 before the
   builder runs.
3. Label them with `python3 tools/slm/train/label.py --allow-teacher`. The
   flag is required; without it the script exits 2. Every row is scrubbed
   before it can reach the teacher, and a row that carries a secret is
   dropped and counted on stderr.
4. Train with `python3 tools/slm/train/train.py`, then merge and quantize with
   `tools/slm/train/export.sh`.
5. Check the delivered file against the pinned hash with
   `tools/slm/train/verify_model.sh <file.gguf>`.

Held-out rows never enter training. `tools/slm/eval/golden_eval.py` scores a
running OpenAI-compatible endpoint on a golden file.
MD

rm -f "$OUT"
(cd "$WORK" && zip -qr "$OUT" pack-retrain)
SIZE=$(wc -c < "$OUT")
if [ "$SIZE" -ge 1048576 ]; then
  echo "make_zip: archive is $SIZE bytes, over the 1 MB limit" >&2
  rm -f "$OUT"
  exit 1
fi
BAD=$(unzip -Z1 "$OUT" | grep -E '(\.gguf|\.safetensors|\.pt)$|raw_panes|\.tar\.gz$' || true)
if [ -n "$BAD" ]; then
  echo "make_zip: forbidden entries in the archive:" >&2
  echo "$BAD" >&2
  rm -f "$OUT"
  exit 1
fi
echo "wrote $OUT ($SIZE bytes)"
