#!/usr/bin/env bash
# Live Wayland test: run sway nested as an X11 window, run the overlay inside it
# on its WAYLAND_DISPLAY, prove each stage with grim (inside) and an X11 snap
# (outside), and always kill both at the end.
#   stage=baseline only starts sway + takes a baseline (to pick anchor coordinates).
set -euo pipefail
cd "$(dirname "$0")/../../.."
BIN=$PWD/target/release/weaver-overlay
REPLY=${REPLY:-$PWD/crates/weaver-overlay/examples/sway-terminal.json}
OUT=${OUT:-$PWD/shots}
SOCK=$PWD/ov-wl.sock
LOG=$PWD/overlay.log
SWAYLOG=$PWD/sway.log
CFG=$PWD/sway-test.conf
STAGE=${1:-full}
export DISPLAY=${DISPLAY:-:0} XAUTHORITY=${XAUTHORITY:-$HOME/.Xauthority}
: "${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR must be set for sway}"
mkdir -p "$OUT"

WALL=$(ls /usr/share/backgrounds/linuxmint/*.{jpg,png} 2>/dev/null | head -1)
cat >"$CFG" <<EOF
output X11-1 resolution 1280x720 bg ${WALL:-#203040} ${WALL:+fill}
default_border pixel 2
for_window [title="demo"] floating enable, resize set 720 240, move position 80 140
bar {
    position top
    status_command while date +'%a %H:%M'; do sleep 20; done
}
exec foot --title demo sh -c 'echo "weaver-overlay nested-sway test"; uname -a; exec sleep infinity'
EOF

before=$(ls "$XDG_RUNTIME_DIR" | grep -E '^wayland-[0-9]+$' || true)
# Own process group, so cleanup also takes swaybar/foot down with sway.
WLR_BACKENDS=x11 WLR_X11_OUTPUTS=1 setsid nohup sway -c "$CFG" >"$SWAYLOG" 2>&1 &
SWAY=$!
PID=
cleanup() {
    [ -n "$PID" ] && { kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; }
    kill -- -"$SWAY" 2>/dev/null || true
    wait "$SWAY" 2>/dev/null || true
    rm -f "$SOCK"
}
trap cleanup EXIT
WL=
for _ in $(seq 100); do
    WL=$(comm -13 <(echo "$before" | sort) <(ls "$XDG_RUNTIME_DIR" | grep -E '^wayland-[0-9]+$' | sort) | head -1)
    [ -n "$WL" ] && break
    sleep 0.1
done
[ -n "$WL" ] || { echo "sway did not create a Wayland socket:"; tail -20 "$SWAYLOG"; exit 1; }
export WAYLAND_DISPLAY=$WL
echo "nested sway on WAYLAND_DISPLAY=$WL"
sleep 4 # let the bar, wallpaper and terminal map

# Outside view: the nested sway window as an X11 screenshot of the desktop.
xsnap() { env -u WAYLAND_DISPLAY "$BIN" snap --backend x11 "$OUT/$1"; }
"$BIN" check --backend wayland
grim "$OUT/wl-0-baseline.png"
[ "$STAGE" = baseline ] && { xsnap wl-0-baseline-x11.png; echo "baseline done"; exit 0; }

nohup "$BIN" daemon --backend wayland --socket "$SOCK" --canned-reply "$REPLY" >"$LOG" 2>&1 &
PID=$!
for _ in $(seq 50); do [ -S "$SOCK" ] && break; sleep 0.1; done
[ -S "$SOCK" ] || { echo "daemon did not start:"; cat "$LOG"; exit 1; }

"$BIN" ask --socket "$SOCK" "Where is the terminal and how do I switch workspace?"
sleep 0.4;  grim "$OUT/wl-1-thinking.png"
sleep 1.2;  grim "$OUT/wl-2-streaming.png"
sleep 3.0;  grim "$OUT/wl-3-shown.png"; "$BIN" snap --backend wayland "$OUT/wl-3-shown-screencopy.png"; xsnap wl-3-shown-x11.png
"$BIN" dismiss --socket "$SOCK"
sleep 1.0;  grim "$OUT/wl-4-dismissed.png"
kill -0 "$PID" || { echo "daemon died:"; cat "$LOG"; exit 1; }
"$BIN" quit --socket "$SOCK"
for _ in $(seq 30); do kill -0 "$PID" 2>/dev/null || break; sleep 0.1; done
kill -0 "$PID" 2>/dev/null && { echo "daemon ignored quit"; exit 1; }
PID=
echo "--- overlay.log"; cat "$LOG"
echo "wayland live test OK"
