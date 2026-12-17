#!/usr/bin/env bash
set -euo pipefail
EXPECTED=${EXPECTED_SHA256:-f1d09414809b909b00503e64ebc5546a4ed6217fef1fba156118b185fa32bdd2}
FILE=${1:-}
if [ -n "${2:-}" ]; then
  EXPECTED=$2
fi
if [ -z "$FILE" ] || [ ! -f "$FILE" ]; then
  echo "MISSING ${FILE:-<none>}" >&2
  exit 2
fi
ACTUAL=$(sha256sum "$FILE" | awk '{print $1}')
if [ "$ACTUAL" = "$EXPECTED" ]; then
  echo OK
  exit 0
fi
echo "MISMATCH $ACTUAL"
exit 1
