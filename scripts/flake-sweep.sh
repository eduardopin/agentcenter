#!/usr/bin/env bash
# Flake sweep: run the Rust workspace tests and the offline Node suites RUNS
# times while busy loops keep the pinned CPUs saturated. A test that only fails
# when the scheduler is starved shows up here, not in the quiet CI run.
#
# Usage: bash scripts/flake-sweep.sh [--runs N] [--help]
# Environment: RUNS (default 25), CPUS (default "0,1"), LOAD_WORKERS (default 6).
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: bash scripts/flake-sweep.sh [--runs N]

Builds the test binaries once, then runs `cargo test --workspace` and the
offline Node suites RUNS times under `taskset -c $CPUS`, while LOAD_WORKERS busy
loops are pinned to the same CPUs. Exits 0 only if every run of every suite
passed.

Environment:
  RUNS=25          iterations (also --runs N)
  CPUS=0,1         CPU list for the tests and the busy loops (taskset -c syntax)
  LOAD_WORKERS=6   number of busy loops

Node suites: pi-control transport, security and shutdown-race, plus
crates/agentcenter/tests/pi-controls-negatives.test.mjs. The pi-guarded-compaction
suites need typescript and a prepared runtime, so CI does not run them either.

A private Broadway display is started so no window reaches your desktop.
USAGE
}

RUNS="${RUNS:-25}"
CPUS="${CPUS:-0,1}"
LOAD_WORKERS="${LOAD_WORKERS:-6}"

while [ $# -gt 0 ]; do
    case "$1" in
        --runs)
            [ $# -ge 2 ] || { echo "flake-sweep: --runs needs a value" >&2; exit 2; }
            RUNS="$2"
            shift 2
            ;;
        --runs=*)
            RUNS="${1#--runs=}"
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "flake-sweep: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$RUNS" in '' | *[!0-9]* | 0) echo "flake-sweep: RUNS must be a positive integer, got '$RUNS'" >&2; exit 2 ;; esac
case "$LOAD_WORKERS" in '' | *[!0-9]*) echo "flake-sweep: LOAD_WORKERS must be a non-negative integer" >&2; exit 2 ;; esac
# Force base 10 so RUNS=08 is not an octal error and RUNS=00 is caught as zero.
RUNS=$((10#$RUNS))
LOAD_WORKERS=$((10#$LOAD_WORKERS))
[ "$RUNS" -gt 0 ] || { echo "flake-sweep: RUNS must be a positive integer, got '$RUNS'" >&2; exit 2; }

cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
fi
for tool in cargo node taskset gtk4-broadwayd python3; do
    command -v "$tool" >/dev/null 2>&1 || { echo "flake-sweep: $tool not found" >&2; exit 2; }
done
taskset -c "$CPUS" true 2>/dev/null || { echo "flake-sweep: cannot pin to CPUS=$CPUS" >&2; exit 2; }

NODE_SUITES=(
    extensions/pi-control/transport.test.mjs
    extensions/pi-control/security.test.mjs
    extensions/pi-control/shutdown-race.test.mjs
    crates/agentcenter/tests/pi-controls-negatives.test.mjs
)

# One EXIT handler owns the busy loops, Broadway, the stand-in browser and the
# log directory, so nothing survives a failure, INT or TERM.
load_pids=() broadway_pid="" browser_pid="" workdir="" keep_logs=0
# shellcheck disable=SC2329 # invoked through the EXIT trap
cleanup() {
    local pid
    for pid in ${load_pids[@]+"${load_pids[@]}"}; do
        kill "$pid" 2>/dev/null || true
    done
    for pid in ${load_pids[@]+"${load_pids[@]}"}; do
        wait "$pid" 2>/dev/null || true
    done
    for pid in "$browser_pid" "$broadway_pid"; do
        [ -z "$pid" ] && continue
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    # Failure logs are the evidence of a flake: keep them when a run failed.
    if [ -n "$workdir" ] && [ "$keep_logs" -eq 0 ]; then
        rm -rf "$workdir"
    fi
    return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

workdir="$(mktemp -d)"

start_display() {
    # Never reach the desktop: drop any inherited display, use a private Broadway.
    unset DISPLAY WAYLAND_DISPLAY
    export GDK_BACKEND=broadway BROADWAY_DISPLAY=":$$"
    local port log="$workdir/broadway.log"
    port="$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
    gtk4-broadwayd --address=127.0.0.1 --port="$port" "$BROADWAY_DISPLAY" >"$log" 2>&1 &
    broadway_pid=$!
    local attempt tries
    for ((attempt = 0; attempt < 100; attempt++)); do
        if ! kill -0 "$broadway_pid" 2>/dev/null; then
            echo "flake-sweep: private Broadway backend failed to start" >&2
            return 2
        fi
        if grep -q '^Listening on ' "$log"; then
            python3 -I scripts/broadway-browser.py "$port" 1920 1080 >"$workdir/browser.log" 2>&1 &
            browser_pid=$!
            for ((tries = 0; tries < 100; tries++)); do
                grep -q '^ready' "$workdir/browser.log" && return 0
                kill -0 "$browser_pid" 2>/dev/null || break
                sleep 0.05
            done
            echo "flake-sweep: Broadway stand-in browser did not start" >&2
            cat "$workdir/browser.log" >&2
            return 2
        fi
        sleep 0.05
    done
    echo "flake-sweep: Broadway did not become ready within 5s" >&2
    return 2
}

printf '==> display: private Broadway\n'
start_display

# Tests spawn cargo and the pi_control_step example themselves; hand them the
# real binary and build the example now so no compile runs under the busy loops.
CARGO="$(command -v cargo)"
export CARGO
printf '==> build: cargo test --workspace --no-run and pi_control_step example (once)\n'
cargo test --workspace --no-run
cargo build -p agentcenter-core --example pi_control_step

printf '==> load: %s busy loops on CPUs %s\n' "$LOAD_WORKERS" "$CPUS"
for ((i = 0; i < LOAD_WORKERS; i++)); do
    # taskset execs bash, so $! is the busy loop itself and kill reaches it.
    # Every 4096 iterations the loop checks its parent, so a SIGKILL on this
    # script (no EXIT trap) cannot leave a 100% CPU orphan behind.
    # shellcheck disable=SC2016 # $1 and $parent expand in the child shell
    taskset -c "$CPUS" bash -c 'parent=$1; i=0
        while :; do
            (( (i += 1) & 4095 )) || kill -0 "$parent" 2>/dev/null || exit 0
        done' _ "$$" &
    load_pids+=("$!")
done

rust_fail=0 node_fail=0
sweep_start=$SECONDS
for ((run = 1; run <= RUNS; run++)); do
    run_start=$SECONDS
    rust_status=PASS node_status=PASS
    rust_log="$workdir/rust-$run.log" node_log="$workdir/node-$run.log"

    taskset -c "$CPUS" cargo test --workspace --no-fail-fast >"$rust_log" 2>&1 || rust_status=FAIL
    PI_OFFLINE=1 taskset -c "$CPUS" node --test "${NODE_SUITES[@]}" >"$node_log" 2>&1 || node_status=FAIL

    [ "$rust_status" = PASS ] || rust_fail=$((rust_fail + 1))
    [ "$node_status" = PASS ] || node_fail=$((node_fail + 1))
    printf 'run %s/%s: rust=%s node=%s (%ss)\n' "$run" "$RUNS" "$rust_status" "$node_status" "$((SECONDS - run_start))"

    if [ "$rust_status" = FAIL ]; then
        echo "--- rust failure, run $run (last 40 lines)" >&2
        tail -n 40 "$rust_log" >&2
    fi
    if [ "$node_status" = FAIL ]; then
        echo "--- node failure, run $run (last 40 lines)" >&2
        tail -n 40 "$node_log" >&2
    fi
done

total=$((SECONDS - sweep_start))
printf '==> summary: %s runs in %ss; rust failures %s, node failures %s\n' "$RUNS" "$total" "$rust_fail" "$node_fail"
if [ "$rust_fail" -eq 0 ] && [ "$node_fail" -eq 0 ]; then
    echo "flake-sweep: ok, 0 failures"
    exit 0
fi
keep_logs=1
echo "flake-sweep: FAILED; logs kept in $workdir" >&2
exit 1
