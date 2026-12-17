#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo_root"

say() { printf 'e2e-gui-pickup: %s\n' "$*" >&2; }

broadway_pid=''
browser_pid=''
broadway_log=''

cleanup() {
    local pid
    for pid in "$browser_pid" "$broadway_pid"; do
        if [[ -n $pid ]]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    [[ -z $broadway_log ]] || rm -f "$broadway_log" "$broadway_log.browser"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

prepare_display() {
    if [[ -n ${DISPLAY:-}${WAYLAND_DISPLAY:-}${BROADWAY_DISPLAY:-} ]]; then
        return 0
    fi
    command -v gtk4-broadwayd >/dev/null 2>&1 || {
        say "headless GTK needs gtk4-broadwayd (libgtk-4-bin)"
        exit 2
    }
    broadway_log=$(mktemp)
    export GDK_BACKEND=broadway BROADWAY_DISPLAY=":$$"
    local port
    port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    gtk4-broadwayd --address=127.0.0.1 --port="$port" "$BROADWAY_DISPLAY" >"$broadway_log" 2>&1 &
    broadway_pid=$!
    local attempt
    for ((attempt = 0; attempt < 100; attempt++)); do
        kill -0 "$broadway_pid" 2>/dev/null || {
            say "private Broadway backend failed to start"
            exit 2
        }
        grep -q '^Listening on ' "$broadway_log" && break
        sleep 0.05
    done
    python3 -I scripts/broadway-browser.py "$port" 1920 1080 >"$broadway_log.browser" 2>&1 &
    browser_pid=$!
    for ((attempt = 0; attempt < 100; attempt++)); do
        grep -q '^ready' "$broadway_log.browser" && return 0
        kill -0 "$browser_pid" 2>/dev/null || break
        sleep 0.05
    done
    say "Broadway stand-in browser did not start"
    cat "$broadway_log.browser" >&2
    exit 2
}

prepare_display

say "GUI adapters: production pickup port for Claude Code and for Pi"
CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2} cargo test -p agentcenter -- --test-threads=1 actions_ui

herdr_bin=$(command -v herdr || true)
claude_bin=$(command -v claude || true)
node_bin=$(command -v node || true)
jq_bin=$(command -v jq || true)

skill=''
for name in clear-pickup handoff; do
    if [[ -f ${HOME:?}/.claude/skills/$name/SKILL.md ]]; then
        skill=$name
        break
    fi
done

pi_runtime=${AGENTCENTER_GUARDED_PI_SDK:-$repo_root/target/pi-guarded-runtime}
[[ -f $pi_runtime/run.mjs ]] || pi_runtime=''

real_claude=0
if [[ -n $herdr_bin && -n $claude_bin && -n $jq_bin && -n $skill ]]; then
    real_claude=1
fi

real_pi=0
if [[ -n $herdr_bin && -n $node_bin && -n $jq_bin && -n $pi_runtime ]]; then
    real_pi=1
fi

if ((real_claude)); then
    say "real Claude Code in isolated Herdr: pickup_loaded"
    E2E_TEST=control_claude_pickup_e2e \
        E2E_FILTER=real_claude_in_isolated_herdr_reaches_pickup_loaded \
        bash scripts/e2e-claude-herdr.sh
else
    say "claude, herdr or a handoff skill missing: Claude ran in the isolated stub harness"
fi

if ((real_pi)); then
    say "real Pi in isolated Herdr: pickup_loaded"
    E2E_FILTER=real_pi_in_isolated_herdr_reaches_pickup_loaded bash scripts/e2e-pi-herdr.sh
else
    say "herdr, node or the private Pi runtime missing: Pi ran in the isolated stub harness"
fi

say "ok"
