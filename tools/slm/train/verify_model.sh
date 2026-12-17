#!/usr/bin/env bash
set -euo pipefail
PIN=f1d09414809b909b00503e64ebc5546a4ed6217fef1fba156118b185fa32bdd2
EXPECTED=${EXPECTED_SHA256:-$PIN}
FILE=${1:-}
if [ -n "${2:-}" ]; then
  EXPECTED=$2
fi
if ! printf '%s' "$EXPECTED" | grep -Eq '^[0-9a-f]{64}$'; then
  echo "EXPECTED_SHA256 must be 64 lowercase hex characters: $EXPECTED" >&2
  exit 2
fi
if [ "$EXPECTED" != "$PIN" ]; then
  echo "notice: EXPECTED_SHA256 differs from the default pin" >&2
fi
if [ -z "$FILE" ] || [ ! -f "$FILE" ]; then
  echo "MISSING ${FILE:-<none>}" >&2
  exit 2
fi
if [ ! -r "$FILE" ]; then
  echo "UNREADABLE $FILE" >&2
  exit 2
fi
RAW=$(sha256sum < "$FILE") || { echo "UNREADABLE $FILE" >&2; exit 2; }
ACTUAL=${RAW%% *}
if [ "$ACTUAL" = "$EXPECTED" ]; then
  echo OK
  exit 0
fi
echo "MISMATCH $ACTUAL"
exit 1
