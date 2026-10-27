#!/usr/bin/env bash
# A private X display with its own D-Bus session, AT-SPI bus and runtime
# directory, for automated UI work (`docs/spec/10-e2e.md`).
#
#   private-session.sh start <dir>   # start the session, print its display
#   private-session.sh env <dir>     # print `export VAR=value` lines
#   private-session.sh values <dir>  # print plain `KEY=value` lines
#   private-session.sh stop <dir>    # kill what this session started
#
# It is both an executable (the e2e harness calls `start`/`stop`) and a library
# (`scripts/isolated-app.sh` sources it and calls the functions).
#
# What "private" means, and why it matters (the user works on this machine):
# * the display is a fresh `Xvfb`, never `$DISPLAY` of the user's session;
# * `XDG_RUNTIME_DIR` is a directory inside `<dir>`, so the D-Bus sockets, the
#   AT-SPI socket and any portal socket of this session land there and nothing
#   is written under `/run/user/<uid>`;
# * `HOME` of the daemons is a directory inside `<dir>` too: `dbus-launch`
#   keeps a per-display file under `$HOME/.dbus/session-bus`, which must not
#   appear in the user's home;
# * the session bus is a new `dbus-daemon`, so the private AT-SPI bus is a new
#   `at-spi-bus-launcher` on that bus: the user's own accessibility bus is
#   never contacted, activated or killed;
# * `stop` kills only the PIDs this session started (recorded PID files, plus
#   the processes still attached to `<dir>/runtime`), never by name, and never
#   removes the runtime directory while anything may still hold a socket.
set -euo pipefail

# Source-time safety: only run the command dispatch when executed directly.
private_session_main() {
  case "${1:-}" in
    start) session_start "${2:?usage: private-session.sh start <dir>}" ;;
    env) session_load "${2:?usage: private-session.sh env <dir>}"; session_export ;;
    values) session_values "${2:?usage: private-session.sh values <dir>}" ;;
    stop) session_stop "${2:?usage: private-session.sh stop <dir>}" ;;
    *) sed -n '2,10p' "$0" >&2; exit 2 ;;
  esac
}

# First free display number, from a range no other tool on this machine uses.
session_free_display() {
  local n
  for n in $(seq 90 140); do
    [[ -e /tmp/.X11-unix/X$n ]] || { echo ":$n"; return 0; }
  done
  echo "no free X display between :90 and :140" >&2
  return 1
}

# The PIDs whose environment names this session's runtime directory.
session_runtime_pids() {
  local dir="$1"
  # Other users' `/proc/<pid>/environ` are unreadable, which is not an error
  # here: they cannot belong to this session.
  grep -l "XDG_RUNTIME_DIR=$dir\$" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3 || true
}

# Turn accessibility on for the session's own home.
#
# An AccessKit client only registers its windows when
# `org.a11y.Status.IsEnabled` is true on the accessibility bus, and
# `at-spi-bus-launcher` reports that from `org.gnome.desktop.interface
# toolkit-accessibility`, whose schema default is false. The setting therefore
# has to be made in the home of this session: what the user chose for his own
# desktop is none of our business, and depending on it would silently give a
# scenario no accessibility tree at all.
session_enable_accessibility() {
  local home="$1" runtime="$2" bus="$3"
  if ! command -v dconf >/dev/null; then
    echo "dconf is missing (at-spi2-core needs it): the private session cannot enable accessibility" >&2
    return 1
  fi
  env -i PATH="$PATH" HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_RUNTIME_DIR="$runtime" DBUS_SESSION_BUS_ADDRESS="$bus" \
    dconf write /org/gnome/desktop/interface/toolkit-accessibility true
}

# Start the private session in `dir` and write `<dir>/env` plus one PID file
# per process. Idempotent: an existing session is stopped first.
session_start() {
  local dir="$1"
  mkdir -p "$dir"
  session_stop "$dir" >/dev/null 2>&1 || true

  local disp
  disp="$(session_free_display)"
  Xvfb "$disp" -screen 0 1440x900x24 -nolisten tcp >"$dir/xvfb.log" 2>&1 &
  echo $! >"$dir/xvfb.pid"
  for _ in $(seq 1 50); do [[ -e "/tmp/.X11-unix/X${disp#:}" ]] && break; sleep 0.1; done

  local runtime="$dir/runtime"
  mkdir -p "$runtime"
  chmod 700 "$runtime"
  # The home of the daemons of this session: `dbus-launch` writes
  # `$HOME/.dbus/session-bus/<machine id>-<display>` for the clients that look
  # a session bus up by display, and that file has no business in the user's
  # home (its display is ours and its bus dies with the session).
  local home="$dir/home"
  mkdir -p "$home"
  local priv bus_addr bus_pid
  priv="$(env -i PATH="$PATH" HOME="$home" XDG_RUNTIME_DIR="$runtime" DISPLAY="$disp" \
    dbus-launch --sh-syntax)"
  bus_addr="$(sed -n "s/^DBUS_SESSION_BUS_ADDRESS='\(.*\)';\$/\1/p" <<<"$priv")"
  bus_pid="$(sed -n "s/^DBUS_SESSION_BUS_PID=\([0-9]*\);\$/\1/p" <<<"$priv")"
  [[ -n "$bus_addr" && -n "$bus_pid" ]] || {
    echo "dbus-launch did not describe the private session bus" >&2
    return 1
  }
  echo "$bus_pid" >"$dir/dbus.pid"

  # Before anything asks for the accessibility bus: the bus launcher reads the
  # setting once, at startup.
  session_enable_accessibility "$home" "$runtime" "$bus_addr"

  # The accessibility bus: GPUI exposes its widgets through AccessKit, which
  # registers the windows on the AT-SPI bus. Asking `org.a11y.Bus` for its
  # address activates `at-spi-bus-launcher` on *our* session bus, so the bus
  # and its registry daemon live in our runtime directory only. A missing
  # launcher is a failure here, never a silent no-accessibility run.
  local a11y_addr a11y_reply
  a11y_reply="$(env -i PATH="$PATH" HOME="$home" XDG_RUNTIME_DIR="$runtime" DISPLAY="$disp" \
    DBUS_SESSION_BUS_ADDRESS="$bus_addr" \
    dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus \
    org.a11y.Bus.GetAddress 2>&1)"
  a11y_addr="$(sed -n 's/^ *string "\([^"]*\)".*$/\1/p' <<<"$a11y_reply" | head -1)"
  [[ -n "$a11y_addr" ]] || {
    echo "no AT-SPI bus: is at-spi2-core installed (/usr/libexec/at-spi-bus-launcher)?" >&2
    echo "org.a11y.Bus.GetAddress answered: $a11y_reply" >&2
    return 1
  }

  printf 'DISPLAY=%q\nDBUS_SESSION_BUS_ADDRESS=%q\nXDG_RUNTIME_DIR=%q\nAT_SPI_BUS_ADDRESS=%q\n' \
    "$disp" "$bus_addr" "$runtime" "$a11y_addr" >"$dir/env"
  # The bus launcher double-forks, so its PID is looked up by the runtime
  # directory it inherited from us (that is also how `stop` finds it).
  session_runtime_pids "$runtime" >"$dir/a11y.pid"
  echo "$disp"
}

# Source `<dir>/env` into this shell.
session_load() {
  local dir="$1"
  [[ -f "$dir/env" ]] || {
    echo "no private session in $dir (run: $0 start $dir)" >&2
    return 1
  }
  # shellcheck disable=SC1091
  source "$dir/env"
  export DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR AT_SPI_BUS_ADDRESS
}

# The `export` lines of a loaded session.
session_export() {
  printf 'export DISPLAY=%q DBUS_SESSION_BUS_ADDRESS=%q XDG_RUNTIME_DIR=%q AT_SPI_BUS_ADDRESS=%q\n' \
    "$DISPLAY" "$DBUS_SESSION_BUS_ADDRESS" "$XDG_RUNTIME_DIR" "$AT_SPI_BUS_ADDRESS"
}

# The same values as plain `KEY=value` lines, for callers that parse them
# (the e2e harness in Rust rather than in a shell).
session_values() {
  session_load "$1"
  printf 'DISPLAY=%s\nDBUS_SESSION_BUS_ADDRESS=%s\nXDG_RUNTIME_DIR=%s\nAT_SPI_BUS_ADDRESS=%s\n' \
    "$DISPLAY" "$DBUS_SESSION_BUS_ADDRESS" "$XDG_RUNTIME_DIR" "$AT_SPI_BUS_ADDRESS"
}

# Stop the session in `dir`: only the processes it started.
session_stop() {
  local dir="$1"
  local file pid
  for file in app xvfb dbus; do
    if [[ -f "$dir/$file.pid" ]]; then
      pid="$(cat "$dir/$file.pid")"
      kill "$pid" 2>/dev/null || true
    fi
    rm -f "$dir/$file.pid"
  done
  if [[ -f "$dir/a11y.pid" ]]; then
    while read -r pid; do kill "$pid" 2>/dev/null || true; done <"$dir/a11y.pid"
    rm -f "$dir/a11y.pid"
  fi
  # Anything still attached to the runtime directory: the private bus, the
  # AT-SPI launcher and its registry daemon, the app. The directory itself is
  # left in place — its sockets are gone once their daemons are.
  if [[ -d "$dir/runtime" ]]; then
    for pid in $(session_runtime_pids "$dir/runtime"); do
      kill "$pid" 2>/dev/null || true
    done
  fi
  rm -f "$dir/env"
  echo "stopped $dir"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  private_session_main "$@"
fi
