#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT_DIR=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
BIN_PATH="${1:-$ROOT_DIR/target/debug/kiro-account-lite}"
OUT_DIR="${2:-/Users/a0000/.gemini/antigravity/brain/abd804f8-891a-4798-b56b-f07bd0ad51be/scratch/snap}"
ROUTES="${3:-}"
THEME="${4:-}"

if [ ! -x "$BIN_PATH" ]; then
  echo "Snapshot binary not found or not executable: $BIN_PATH" >&2
  exit 1
fi

TMP_DATA=$(mktemp -d /tmp/kl-snap-data.XXXXXX)
cleanup() {
  rm -rf "$TMP_DATA"
}
trap cleanup EXIT

cp -R "/Users/a0000/Library/Application Support/kiro-account-lite/." "$TMP_DATA/"
mkdir -p "$OUT_DIR"

export KIRO_LITE_DATA_DIR="$TMP_DATA"
export KIRO_LITE_SKIP_SINGLE_INSTANCE=1
export KIRO_LITE_SNAPSHOT_DIR="$OUT_DIR"
if [ -n "$ROUTES" ]; then
  export KIRO_LITE_SNAPSHOT_ROUTES="$ROUTES"
else
  unset KIRO_LITE_SNAPSHOT_ROUTES || true
fi
if [ -n "$THEME" ]; then
  export KIRO_LITE_SNAPSHOT_THEME="$THEME"
else
  unset KIRO_LITE_SNAPSHOT_THEME || true
fi

"$BIN_PATH" >"$TMP_DATA/snapshot.log" 2>&1 &
PID=$!

ELAPSED=0
while kill -0 "$PID" 2>/dev/null; do
  if [ "$ELAPSED" -ge 60 ]; then
    echo "Snapshot timed out after 60s; killing pid $PID" >&2
    kill -TERM "$PID" 2>/dev/null || true
    sleep 1
    kill -9 "$PID" 2>/dev/null || true
    cat "$TMP_DATA/snapshot.log" >&2 || true
    exit 1
  fi
  sleep 1
  ELAPSED=$((ELAPSED + 1))
done

wait "$PID" || true
ls -lh "$OUT_DIR"
