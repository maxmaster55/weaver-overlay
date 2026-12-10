#!/usr/bin/env bash
# Live X11 test: run the daemon detached on the desktop with a canned reply,
# ask, snapshot each stage, dismiss, and always kill the daemon at the end.
set -euo pipefail
cd "$(dirname "$0")/../../.."
BIN=$PWD/target/release/weaver-overlay
REPLY=$PWD/crates/weaver-overlay/examples/wifi-mint.json
OUT=${OUT:-$PWD/shots}
SOCK=$PWD/ov.sock
LOG=$PWD/overlay.log
export DISPLAY=${DISPLAY:-:0} XAUTHORITY=${XAUTHORITY:-$HOME/.Xauthority}
unset WAYLAND_DISPLAY
mkdir -p "$OUT"

nohup "$BIN" daemon --backend x11 --socket "$SOCK" --canned-reply "$REPLY" >"$LOG" 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null || true; wait $PID 2>/dev/null || true; rm -f "$SOCK"' EXIT
for _ in $(seq 50); do [ -S "$SOCK" ] && break; sleep 0.1; done
[ -S "$SOCK" ] || { echo "daemon did not start:"; cat "$LOG"; exit 1; }

"$BIN" ask --socket "$SOCK" "How do I connect to Wi-Fi?"
sleep 0.4;  "$BIN" snap --backend x11 "$OUT/x11-1-thinking.png"
sleep 1.2;  "$BIN" snap --backend x11 "$OUT/x11-2-streaming.png"
sleep 3.0;  "$BIN" snap --backend x11 "$OUT/x11-3-shown.png"
"$BIN" dismiss --socket "$SOCK"
sleep 1.0;  "$BIN" snap --backend x11 "$OUT/x11-4-dismissed.png"
kill -0 $PID || { echo "daemon died:"; cat "$LOG"; exit 1; }
"$BIN" quit --socket "$SOCK"
for _ in $(seq 30); do kill -0 $PID 2>/dev/null || break; sleep 0.1; done
kill -0 $PID 2>/dev/null && { echo "daemon ignored quit"; exit 1; }
echo "--- overlay.log"; cat "$LOG"
echo "x11 live test OK"
