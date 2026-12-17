#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${AGENTCENTER_CLI:-agentcenter-cli}"

exec "$BIN" slm eval --data-dir "$ROOT" "$@"
