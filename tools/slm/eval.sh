#!/usr/bin/env bash
set -uo pipefail
cd "$(dirname "$0")"
FT=${1:-out/qwen3-0.6b-slm-Q4_K_M.gguf}
BASE=${BASE_GGUF:-}
S=${LLAMA_SERVER:-llama-server}
E=${GOLDEN_EVAL:-eval/golden_eval.py}
PORT=${PORT:-18095}
THREADS=${THREADS:-4}
mkdir -p results
OUT=results/summary.md
RAW=results/eval_raw
mkdir -p "$RAW"
: > "$RAW/lines.txt"
for t in state router; do
  python3 -c "
import json
rows=[json.loads(l) for l in open('data/heldout_$t.jsonl')]
open('data/.heldout_${t}_real.jsonl','w').write(''.join(json.dumps(r)+'\n' for r in rows if r.get('origin')=='real'))
open('data/.heldout_${t}_nongolden.jsonl','w').write(''.join(json.dumps(r)+'\n' for r in rows if r.get('origin')!='golden'))
"
done
run() {
  local label=$1 gguf=$2 fn=$3 set=$4
  [ -s "$set" ] || return
  "$S" -m "$gguf" -t "$THREADS" -c 4096 --port "$PORT" --host 127.0.0.1 --temp 0 --reasoning-budget 0 --grammar-file "eval/$fn.gbnf" > "$RAW/$label.$fn.server.log" 2>&1 &
  local pid=$!
  for _ in $(seq 90); do curl -sf "http://127.0.0.1:$PORT/health" >/dev/null && break; sleep 1; done
  echo 0 > "$RAW/.hwm"
  ( while kill -0 "$pid" 2>/dev/null; do r=$(awk '/VmHWM/{print $2}' "/proc/$pid/status" 2>/dev/null); echo "${r:-0}" > "$RAW/.hwm"; sleep 1; done ) &
  local wpid=$!
  local f="$RAW/$label.$fn.$(basename "$set" .jsonl).txt"
  python3 -I "$E" "$set" --endpoint "http://127.0.0.1:$PORT/v1" --model local --metric json --system "@eval/$fn.system.txt" --max-tokens 40 --timeout 60 > "$f" 2>&1
  kill "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  kill "$wpid" 2>/dev/null
  local pass lat
  pass=$(grep -m1 '^passed' "$f" | sed 's/passed *//')
  lat=$(grep -m1 '^latency' "$f" | sed 's/latency *//')
  echo "| $label | $fn | $(basename "$set" .jsonl | sed 's/^\.//') | $pass | $lat | $(( $(cat "$RAW/.hwm") / 1024 )) MB |" | tee -a "$RAW/lines.txt"
}
for fn in state router; do
  for set in "data/heldout_$fn.jsonl" "data/.heldout_${fn}_real.jsonl" "data/.heldout_${fn}_nongolden.jsonl"; do
    [ -n "$BASE" ] && run base-0.6B-Q4_K_M "$BASE" "$fn" "$set"
    [ -f "$FT" ] && run finetuned-0.6B-Q4_K_M "$FT" "$fn" "$set"
  done
done
{
  echo "# Held-out results ($(date -Iseconds))"
  echo
  echo "Target to beat (Qwen3-1.7B prompt-only, bake-off 2026-11-16): 75% pane state, 80% router, at about 1.2 GB RSS."
  echo
  echo "GBNF-constrained decoding, temperature 0, $THREADS threads. Peak RSS is the llama-server VmHWM."
  echo
  echo "| model | job | set | passed | latency | peak RSS |"
  echo "|---|---|---|---|---|---|"
  cat "$RAW/lines.txt"
  if [ -f out/qwen3-0.6b-slm-Q4_K_M.gguf.sha256 ]; then
    echo
    echo "Fine-tuned GGUF sha256: $(cut -d' ' -f1 out/qwen3-0.6b-slm-Q4_K_M.gguf.sha256)"
  fi
} > "$OUT"
cat "$OUT"
