#!/usr/bin/env bash
# Run and drive the real Autosched window on a private, invisible X display
# (Xvfb), so automated checks never touch the user's desktop, pointer or
# keyboard. GPUI renders through Vulkan (llvmpipe) on X11.
#
#   scripts/isolated-app.sh start [-- <autosched args>]   # default args: --demo
#   scripts/isolated-app.sh shot <file.png>                # screenshot of the window
#   scripts/isolated-app.sh click <x> <y> [button]         # window-relative coordinates
#   scripts/isolated-app.sh drag <x1> <y1> <x2> <y2>
#   scripts/isolated-app.sh type <text>
#   scripts/isolated-app.sh key <keysym...>                # e.g. key ctrl+1  Return  Down
#   scripts/isolated-app.sh env                            # prints DISPLAY/DBUS for pyatspi etc.
#   scripts/isolated-app.sh stop
#
# State lives in $STATE_DIR (default /tmp/opencode/isolated-app). One instance
# per STATE_DIR; set STATE_DIR to run several in parallel.
set -euo pipefail
STATE_DIR="${STATE_DIR:-/tmp/opencode/isolated-app}"
BIN="${AUTOSCHED_BIN:-target/debug/autosched}"
mkdir -p "$STATE_DIR"

load() {
  [[ -f "$STATE_DIR/env" ]] || { echo "not started (run: $0 start)" >&2; exit 1; }
  # shellcheck disable=SC1091
  source "$STATE_DIR/env"
  export DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR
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
    "$0" stop >/dev/null 2>&1 || true
    for n in $(seq 90 140); do [[ -e /tmp/.X11-unix/X$n ]] || { disp=":$n"; break; }; done
    Xvfb "$disp" -screen 0 1440x900x24 -nolisten tcp >"$STATE_DIR/xvfb.log" 2>&1 &
    echo $! > "$STATE_DIR/xvfb.pid"
    for _ in $(seq 1 50); do [[ -e "/tmp/.X11-unix/X${disp#:}" ]] && break; sleep 0.1; done
    # Private runtime dir + private session bus: nothing (AT-SPI sockets,
    # portals, keyring, Wayland) of the user's session is shared or touched.
    runtime="$STATE_DIR/runtime"; mkdir -p "$runtime"; chmod 700 "$runtime"
    priv="$(env -i PATH="$PATH" HOME="$HOME" XDG_RUNTIME_DIR="$runtime" DISPLAY="$disp" dbus-launch --sh-syntax)"
    bus_addr="$(sed -n "s/^DBUS_SESSION_BUS_ADDRESS='\(.*\)';$/\1/p" <<<"$priv")"
    bus_pid="$(sed -n "s/^DBUS_SESSION_BUS_PID=\([0-9]*\);$/\1/p" <<<"$priv")"
    echo "$bus_pid" > "$STATE_DIR/dbus.pid"
    printf 'DISPLAY=%q\nDBUS_SESSION_BUS_ADDRESS=%q\nXDG_RUNTIME_DIR=%q\n' "$disp" "$bus_addr" "$runtime" > "$STATE_DIR/env"
    # limited.sh needs the user's own systemd bus to create the capped scope;
    # the private environment is applied to the app only, inside the scope.
    "$(dirname "$0")/limited.sh" env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET -u SESSION_MANAGER \
      XDG_SESSION_TYPE=x11 DISPLAY="$disp" XDG_RUNTIME_DIR="$runtime" DBUS_SESSION_BUS_ADDRESS="$bus_addr" \
      "$BIN" "${args[@]}" >"$STATE_DIR/app.log" 2>&1 &
    echo $! > "$STATE_DIR/app.pid"
    load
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
    load; echo "export DISPLAY=$DISPLAY DBUS_SESSION_BUS_ADDRESS='$DBUS_SESSION_BUS_ADDRESS'"
    ;;
  stop)
    # Kill only the processes this script started (recorded PIDs), plus anything
    # still attached to our private bus/runtime dir — never by name.
    for f in app xvfb dbus; do
      [[ -f "$STATE_DIR/$f.pid" ]] && kill "$(cat "$STATE_DIR/$f.pid")" 2>/dev/null || true
      rm -f "$STATE_DIR/$f.pid"
    done
    if [[ -d "$STATE_DIR/runtime" ]]; then
      for pid in $(grep -l "XDG_RUNTIME_DIR=$STATE_DIR/runtime" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3); do
        kill "$pid" 2>/dev/null || true
      done
    fi
    rm -f "$STATE_DIR/env"; echo stopped
    ;;
  *) sed -n '2,16p' "$0"; exit 2 ;;
esac
