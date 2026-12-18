#!/usr/bin/env bash
# Soak harness (V1.2.b): runs the GUI on a fixture replay feed for a long time and
# checks that memory, file descriptors and tick time stay flat.
#
# Budgets (never relaxed; the env knobs below exist for experiments only):
#   - tick at 500 processes   < 5 ms   (max over every bench taken during the run)
#   - PSS growth              < 5 %    (baseline sample vs final sample)
#   - fd count growth         0        (baseline sample vs final sample)
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

usage() {
    cat <<'EOF'
Usage: scripts/soak.sh [duration]

duration   24h (default), 30m, 60s, 2d or a raw number of seconds.

Environment:
  OUT_CSV                target/soak-<UTC timestamp>.csv
  SAMPLE_INTERVAL_S      60; runs of 120 s or less default to 5 so a smoke run
                         still collects at least 4 samples
  FIXTURE                crates/agentcenter/tests/fixtures/snapshots/tipico-40.json
  BIN                    target/release/agentcenter
  TICK_BENCH_INTERVAL_S  3600 for runs of 2 h or more; 0 (start and end only) for
                         shorter runs. The 500-process tick comes from the
                         Criterion bench tick_fixture_500_d_state, run in its own
                         process so it never touches the GUI's PSS or fd count.
  WARMUP_S               10 seconds between launch and the first sample
  CARGO_LOCK             optional lock file; when set, cargo runs under flock on it
                         with CARGO_BUILD_JOBS=2
  PSS_GROWTH_MAX_PCT     5.0 (the gate is strict: growth must stay below it)
  FD_GROWTH_MAX          0
  TICK_MAX_MS            5.0

CSV columns: timestamp_utc,elapsed_s,pss_kb,swap_pss_kb,fd_count,rss_kb,tick_500_ms
App stdout and stderr go to the CSV path with .csv replaced by .log (or .log
appended when OUT_CSV does not end in .csv), kept after the run for diagnosis.
Baseline sample: first sample at or after 3600 s for runs of 2 h or more, the
second sample for shorter runs. Exit 0 only when all three gates pass. A run whose baseline
sample is also its final sample fails: it measured nothing.
EOF
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
esac

die() {
    echo "soak: $*" >&2
    exit 2
}

# ---- configuration ----------------------------------------------------------
raw_duration="${1:-24h}"
[[ $# -le 1 ]] || die "too many arguments (see --help)"
if [[ "$raw_duration" =~ ^([0-9]+)([smhd]?)$ ]]; then
    # 10# forces base 10 so 08m and 09h are not read as bad octal.
    duration_s=$((10#${BASH_REMATCH[1]}))
    case "${BASH_REMATCH[2]}" in
        m) duration_s=$((duration_s * 60)) ;;
        h) duration_s=$((duration_s * 3600)) ;;
        d) duration_s=$((duration_s * 86400)) ;;
        *) ;;
    esac
else
    die "bad duration '$raw_duration' (use 24h, 30m, 60s or seconds)"
fi
[ "$duration_s" -gt 0 ] || die "duration must be > 0"

OUT_CSV="${OUT_CSV:-target/soak-$(date -u +%Y%m%dT%H%M%SZ).csv}"
FIXTURE="${FIXTURE:-crates/agentcenter/tests/fixtures/snapshots/tipico-40.json}"
BIN="${BIN:-target/release/agentcenter}"
PSS_GROWTH_MAX_PCT="${PSS_GROWTH_MAX_PCT:-5.0}"
FD_GROWTH_MAX="${FD_GROWTH_MAX:-0}"
TICK_MAX_MS="${TICK_MAX_MS:-5.0}"
CARGO_LOCK="${CARGO_LOCK:-}"

if [ -n "${SAMPLE_INTERVAL_S:-}" ]; then
    interval_s="$SAMPLE_INTERVAL_S"
elif [ "$duration_s" -le 120 ]; then
    interval_s=5
else
    interval_s=60
fi
[[ "$interval_s" =~ ^[0-9]+$ ]] || die "SAMPLE_INTERVAL_S must be an integer > 0"
interval_s=$((10#$interval_s))
[ "$interval_s" -gt 0 ] || die "SAMPLE_INTERVAL_S must be an integer > 0"

if [ -n "${TICK_BENCH_INTERVAL_S:-}" ]; then
    tick_interval_s="$TICK_BENCH_INTERVAL_S"
elif [ "$duration_s" -ge 7200 ]; then
    tick_interval_s=3600
else
    tick_interval_s=0
fi
[[ "$tick_interval_s" =~ ^[0-9]+$ ]] || die "TICK_BENCH_INTERVAL_S must be an integer >= 0"
tick_interval_s=$((10#$tick_interval_s))
warmup_s="${WARMUP_S:-10}"
[[ "$warmup_s" =~ ^[0-9]+$ ]] || die "WARMUP_S must be an integer >= 0"
warmup_s=$((10#$warmup_s))

[ -x "$BIN" ] || die "$BIN not found; build it first: cargo build --release -p agentcenter"
[ -f "$FIXTURE" ] || die "fixture $FIXTURE not found"
for tool in python3 awk; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool not found"
done
if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
fi
command -v cargo >/dev/null 2>&1 || die "cargo not found (needed for the 500-process tick bench)"

# ---- lifecycle: one trap owns the app, Broadway and temp files ---------------
app_pid="" broadway_pid="" browser_pid="" broadway_log="" marker="" bench_log="" child_pid=""
cleanup() {
    # A foreground child (sleep, cargo, flock) is tracked so a signal ends it at once.
    if [ -n "$child_pid" ]; then
        kill "$child_pid" 2>/dev/null || true
        wait "$child_pid" 2>/dev/null || true
    fi
    if [ -n "$app_pid" ]; then
        kill "$app_pid" 2>/dev/null || true
        wait "$app_pid" 2>/dev/null || true
    fi
    if [ -n "$browser_pid" ]; then
        kill "$browser_pid" 2>/dev/null || true
        wait "$browser_pid" 2>/dev/null || true
    fi
    if [ -n "$broadway_pid" ]; then
        kill "$broadway_pid" 2>/dev/null || true
        wait "$broadway_pid" 2>/dev/null || true
    fi
    [ -z "$broadway_log" ] || rm -f "$broadway_log" "$broadway_log.browser"
    [ -z "$marker" ] || rm -f "$marker"
    [ -z "$bench_log" ] || rm -f "$bench_log"
    return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# sleep in the background and wait on it: bash runs a trap only after a foreground
# command returns, but wait is interrupted by the signal at once.
interruptible_sleep() {
    sleep "$1" &
    child_pid=$!
    wait "$child_pid" || true
    child_pid=""
}

# Same pattern as scripts/ci.sh: respect an existing display, else a private
# Broadway backend plus the stand-in browser that acks frames.
prepare_display() {
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}${BROADWAY_DISPLAY:-}" ]; then
        return 0
    fi
    command -v gtk4-broadwayd >/dev/null 2>&1 || die "no display and gtk4-broadwayd missing (libgtk-4-bin)"
    broadway_log="$(mktemp)"
    export GDK_BACKEND=broadway BROADWAY_DISPLAY=":$$"
    local port attempt tries
    port="$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
    gtk4-broadwayd --address=127.0.0.1 --port="$port" "$BROADWAY_DISPLAY" >"$broadway_log" 2>&1 &
    broadway_pid=$!
    for ((attempt = 0; attempt < 100; attempt++)); do
        kill -0 "$broadway_pid" 2>/dev/null || die "private Broadway backend failed to start"
        if grep -q '^Listening on ' "$broadway_log"; then
            python3 -I scripts/broadway-browser.py "$port" 1920 1080 >"$broadway_log.browser" 2>&1 &
            browser_pid=$!
            for ((tries = 0; tries < 100; tries++)); do
                grep -q '^ready' "$broadway_log.browser" && return 0
                kill -0 "$browser_pid" 2>/dev/null || break
                sleep 0.05
            done
            cat "$broadway_log.browser" >&2
            die "Broadway stand-in browser did not start"
        fi
        sleep 0.05
    done
    die "private Broadway backend not ready within 5 s"
}

# ---- 500-process tick (Criterion median, same JSON as scripts/bench-gate.sh) --
bench_id="tick_fixture_500_d_state"
criterion_dir="${CRITERION_DIR:-${CARGO_TARGET_DIR:-target}/criterion}"
marker="$(mktemp)"
last_tick=""

measure_tick() {
    touch "$marker"
    interruptible_sleep 0.05
    local -a cmd=(cargo bench -p agentcenter-core --bench tick -- "$bench_id" --warm-up-time 1 --measurement-time 3)
    if [ -n "$CARGO_LOCK" ]; then
        cmd=(env CARGO_BUILD_JOBS=2 flock "$CARGO_LOCK" "${cmd[@]}")
    fi
    bench_log="$(mktemp)"
    "${cmd[@]}" >"$bench_log" 2>&1 &
    child_pid=$!
    local rc=0
    wait "$child_pid" || rc=$?
    child_pid=""
    if [ "$rc" -ne 0 ]; then
        tail -n 20 "$bench_log" >&2
        die "cargo bench failed (exit $rc)"
    fi
    rm -f "$bench_log"
    bench_log=""
    local estimates="$criterion_dir/$bench_id/new/estimates.json"
    [ -f "$estimates" ] || die "cargo bench left no $estimates"
    last_tick="$(python3 -I - "$estimates" "$marker" <<'PY'
import json, math, os, sys
path, marker = sys.argv[1:3]
if os.stat(path).st_mtime_ns <= os.stat(marker).st_mtime_ns:
    sys.exit("stale estimates.json")
ns = float(json.load(open(path))["median"]["point_estimate"])
if not math.isfinite(ns) or ns <= 0:
    sys.exit("bad median")
print(f"{ns / 1e6:.3f}")
PY
)" || die "cannot read $bench_id median"
    echo "soak: tick_500 median ${last_tick} ms" >&2
}

# ---- telemetry --------------------------------------------------------------
app_log="${OUT_CSV%.csv}.log"
[ "$app_log" != "$OUT_CSV" ] || app_log="$OUT_CSV.log"
mkdir -p "$(dirname "$OUT_CSV")"
echo "timestamp_utc,elapsed_s,pss_kb,swap_pss_kb,fd_count,rss_kb,tick_500_ms" >"$OUT_CSV"

samples=0
base_elapsed="" base_pss="" base_fd="" base_idx=0 final_idx=0
final_pss="" final_fd=""
max_tick=""

sample() {
    local elapsed="$1" tick="$2" pss swap rss fd ts
    kill -0 "$app_pid" 2>/dev/null || {
        echo "soak: FAIL: app (pid $app_pid) exited before the run ended; CSV: $OUT_CSV" >&2
        exit 1
    }
    pss="$(awk '/^Pss:/ {print $2}' "/proc/$app_pid/smaps_rollup" 2>/dev/null || true)"
    swap="$(awk '/^SwapPss:/ {print $2}' "/proc/$app_pid/smaps_rollup" 2>/dev/null || true)"
    rss="$(awk '/^VmRSS:/ {print $2}' "/proc/$app_pid/status" 2>/dev/null || true)"
    # shellcheck disable=SC2012 # fd names are numeric; ls lists the target's fds, not its own
    fd="$(ls -1U "/proc/$app_pid/fd" 2>/dev/null | wc -l || true)"
    if ! [[ "$pss" =~ ^[0-9]+$ && "$swap" =~ ^[0-9]+$ && "$rss" =~ ^[0-9]+$ ]] || [ "${fd:-0}" -le 0 ]; then
        echo "soak: FAIL: could not read /proc telemetry for pid $app_pid (app gone?)" >&2
        exit 1
    fi
    ts="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf '%s,%s,%s,%s,%s,%s,%s\n' "$ts" "$elapsed" "$pss" "$swap" "$fd" "$rss" "$tick" >>"$OUT_CSV"
    samples=$((samples + 1))
    if [ -z "$base_pss" ]; then
        if [ "$duration_s" -ge 7200 ]; then
            [ "$elapsed" -ge 3600 ] && { base_elapsed="$elapsed"; base_pss="$pss"; base_fd="$fd"; base_idx="$samples"; }
        elif [ "$samples" -eq 2 ]; then
            base_elapsed="$elapsed"; base_pss="$pss"; base_fd="$fd"; base_idx="$samples"
        fi
    fi
    final_pss="$pss"
    final_fd="$fd"
    final_idx="$samples"
    if [ -n "$tick" ]; then
        if [ -z "$max_tick" ] || awk -v a="$tick" -v b="$max_tick" 'BEGIN { exit !(a > b) }'; then
            max_tick="$tick"
        fi
    fi
    printf 'soak: t=%ss pss=%s kB fd=%s rss=%s kB\n' "$elapsed" "$pss" "$fd" "$rss" >&2
}

# ---- run --------------------------------------------------------------------
measure_tick # baseline tick before the app exists: no contention at all
pending_tick="$last_tick"

prepare_display
AGENTCENTER_SNAPSHOT_JSON="$FIXTURE" AGENTCENTER_SNAPSHOT_INTERVAL_MS=1000 AGENTCENTER_NON_UNIQUE=1 \
    "$BIN" >"$app_log" 2>&1 &
app_pid=$!
# Warmup: the first ~10 s grow PSS while the GUI builds its widgets and caches;
# the baseline must not include that one-off ramp.
interruptible_sleep "$warmup_s"
kill -0 "$app_pid" 2>/dev/null || die "app exited during startup"

start_s="$(date +%s)"
last_bench_s="$start_s"
n=0
while true; do
    now_s="$(date +%s)"
    elapsed=$((now_s - start_s))
    tick="$pending_tick"
    pending_tick=""
    if [ "$n" -gt 0 ]; then
        if [ "$elapsed" -ge "$duration_s" ]; then
            measure_tick
            tick="$last_tick"
        elif [ "$tick_interval_s" -gt 0 ] && [ $((now_s - last_bench_s)) -ge "$tick_interval_s" ]; then
            measure_tick
            tick="$last_tick"
            last_bench_s="$(date +%s)"
        fi
    fi
    elapsed=$(($(date +%s) - start_s))
    sample "$elapsed" "$tick"
    [ "$elapsed" -lt "$duration_s" ] || break
    n=$((n + 1))
    next_s=$((n * interval_s))
    [ "$next_s" -le "$duration_s" ] || next_s="$duration_s"
    wait_s=$((start_s + next_s - $(date +%s)))
    [ "$wait_s" -le 0 ] || interruptible_sleep "$wait_s"
done

# ---- verdict ----------------------------------------------------------------
sha="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
verdict=PASS
notes=""
fail() {
    verdict=FAIL
    notes="$notes
  FAIL: $*"
}

if [ -z "$base_pss" ] || [ "$samples" -lt 2 ]; then
    fail "no baseline sample (need >= 2 samples; got $samples)"
    pss_growth="n/a" fd_growth="n/a" base_pss="n/a" base_fd="n/a"
elif [ "$final_idx" -le "$base_idx" ]; then
    fail "baseline sample #$base_idx is the final sample #$final_idx: no sample after the baseline, growth not measured"
    pss_growth="n/a" fd_growth="n/a"
else
    pss_growth="$(awk -v f="$final_pss" -v b="$base_pss" 'BEGIN { printf "%.3f", (f - b) * 100.0 / b }')"
    fd_growth=$((final_fd - base_fd))
    awk -v g="$pss_growth" -v m="$PSS_GROWTH_MAX_PCT" 'BEGIN { exit !(g >= m) }' &&
        fail "PSS growth ${pss_growth}% >= ${PSS_GROWTH_MAX_PCT}%"
    [ "$fd_growth" -le "$FD_GROWTH_MAX" ] ||
        fail "fd growth ${fd_growth} > ${FD_GROWTH_MAX}"
fi
if [ -z "$max_tick" ]; then
    fail "no tick_500 measurement"
    max_tick="n/a"
elif awk -v t="$max_tick" -v m="$TICK_MAX_MS" 'BEGIN { exit !(t >= m) }'; then
    fail "max tick_500 ${max_tick} ms >= ${TICK_MAX_MS} ms"
fi

cat <<EOF

==== soak summary ====
commit:          $sha
duration:        ${duration_s}s (interval ${interval_s}s, baseline at ${base_elapsed:-n/a}s)
samples:         $samples
PSS baseline:    ${base_pss} kB
PSS final:       ${final_pss} kB
PSS growth:      ${pss_growth}% (limit ${PSS_GROWTH_MAX_PCT}%)
fd baseline:     ${base_fd}
fd final:        ${final_fd}
fd growth:       ${fd_growth:-n/a} (limit ${FD_GROWTH_MAX})
max tick_500:    ${max_tick} ms (limit ${TICK_MAX_MS} ms)
csv:             $OUT_CSV
result:          $verdict${notes}
EOF
[ "$verdict" = PASS ]
