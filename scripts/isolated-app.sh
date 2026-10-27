#!/usr/bin/env bash
# Run and drive the real Autosched window on a private, invisible X display
# (Xvfb), so automated checks never touch the user's desktop, pointer or
# keyboard. GPUI renders through Vulkan (llvmpipe) on X11. The display, the
# D-Bus session and the AT-SPI bus are private to `$STATE_DIR` (see
# `scripts/lib/private-session.sh`), so the user's session, its accessibility
# bus and its runtime directory are never contacted.
#
#   scripts/isolated-app.sh start [-- <autosched args>]   # default args: --demo
#   scripts/isolated-app.sh shot <file.png>                # screenshot of the window
#   scripts/isolated-app.sh click <x> <y> [button]         # window-relative coordinates
#   scripts/isolated-app.sh drag <x1> <y1> <x2> <y2>
#   scripts/isolated-app.sh type <text>
#   scripts/isolated-app.sh key <keysym...>                # e.g. key ctrl+1  Return  Down
#   scripts/isolated-app.sh env                            # prints DISPLAY/DBUS/AT-SPI for pyatspi etc.
#   scripts/isolated-app.sh stop
#
# State lives in $STATE_DIR (default /tmp/opencode/isolated-app). One instance
# per STATE_DIR; set STATE_DIR to run several in parallel.
set -euo pipefail
STATE_DIR="${STATE_DIR:-/tmp/opencode/isolated-app}"
BIN="${AUTOSCHED_BIN:-target/debug/autosched}"
HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/private-session.sh
source "$HERE/lib/private-session.sh"
mkdir -p "$STATE_DIR"

load() {
  session_load "$STATE_DIR"
}

window_id() {
  for _ in $(seq 1 100); do
    id="$(xdotool search --name '^Autosched$' 2>/dev/null | head -1 || true)"
    [[ -n "$id" ]] && { echo "$id"; return; }
    sleep 0.2
  done
  echo "Autosched window not found on $DISPLAY (see $STATE_DIR/app.log)" >&2; exit 1
}

case "${1:-}" in
  start)
    shift; [[ "${1:-}" == "--" ]] && shift
    args=("$@"); [[ ${#args[@]} -eq 0 ]] && args=(--demo)
    [[ -x "$BIN" ]] || { echo "binary $BIN not built (cargo build -p autosched-app)" >&2; exit 1; }
    session_start "$STATE_DIR" >/dev/null
    # The session's values are read here, not sourced into this shell:
    # `limited.sh` reaches the *user's* systemd manager through its own session
    # bus and runtime directory, so exporting the private ones first would make
    # it fail to create the scope. The app itself gets the private environment
    # as arguments, inside the scope.
    disp=""; bus=""; runtime=""; a11y=""
    while IFS='=' read -r key value; do
      case "$key" in
        DISPLAY) disp="$value" ;;
        DBUS_SESSION_BUS_ADDRESS) bus="$value" ;;
        XDG_RUNTIME_DIR) runtime="$value" ;;
        AT_SPI_BUS_ADDRESS) a11y="$value" ;;
      esac
    done < <("$HERE/lib/private-session.sh" values "$STATE_DIR")
    export DISPLAY="$disp"
    "$HERE/limited.sh" env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET -u SESSION_MANAGER \
      XDG_SESSION_TYPE=x11 DISPLAY="$disp" XDG_RUNTIME_DIR="$runtime" \
      DBUS_SESSION_BUS_ADDRESS="$bus" AT_SPI_BUS_ADDRESS="$a11y" \
      "$BIN" "${args[@]}" >"$STATE_DIR/app.log" 2>&1 &
    echo $! > "$STATE_DIR/app.pid"
    wid="$(window_id)"
    xdotool windowmove "$wid" 0 0 windowsize "$wid" 1280 800 >/dev/null 2>&1 || true
    sleep 1
    echo "started on $DISPLAY (window $wid, log $STATE_DIR/app.log)"
    ;;
  shot)
    load; wid="$(window_id)"; import -window "$wid" "${2:?file.png}"; echo "${2}"
    ;;
  click)
    load; wid="$(window_id)"
    xdotool mousemove --window "$wid" "${2:?x}" "${3:?y}" click "${4:-1}"
    ;;
  drag)
    load; wid="$(window_id)"
    xdotool mousemove --window "$wid" "$2" "$3" mousedown 1
    for i in 1 2 3 4 5 6 7 8; do
      xdotool mousemove --window "$wid" $(( $2 + ($4 - $2) * i / 8 )) $(( $3 + ($5 - $3) * i / 8 )); sleep 0.05
    done
    xdotool mouseup 1
    ;;
  type)
    load; wid="$(window_id)"; xdotool windowfocus --sync "$wid" type --delay 30 "${2:?text}"
    ;;
  key)
    load; wid="$(window_id)"; shift; xdotool windowfocus --sync "$wid" key --delay 50 "$@"
    ;;
  env)
    load; session_export
    ;;
  stop)
    session_stop "$STATE_DIR"
    ;;
  *) sed -n '2,21p' "$0"; exit 2 ;;
esac
