#!/usr/bin/env bash
# The end-to-end gate (`docs/spec/10-e2e.md`): build the real binary, then run
# the scenarios of `crates/e2e` against it.
#
# The whole run goes through `scripts/limited.sh`, so every process it starts —
# Xvfb, the private D-Bus daemon, the private AT-SPI bus, the app, and the
# in-process fixtures — stays inside the resource-capped systemd scope. Each
# scenario brings up its own private display session through
# `scripts/lib/private-session.sh`; the user's display, session bus,
# accessibility bus, runtime directory and keyring are never touched.
#
#   scripts/e2e.sh                    # every scenario
#   scripts/e2e.sh the_window_shows   # one test (a cargo test *name* filter)
set -euo pipefail
cd "$(dirname "$0")/.."
E2E_TIMEOUT="${E2E_TIMEOUT:-900}"

# A filter that matches no test runs nothing and still exits 0: the gate would
# report a green run for a scenario that does not exist (a renamed test, a
# typo). Ask the binary what it holds first — before the build, so a typo costs
# a second instead of a Docker session.
if [[ "$#" -gt 0 ]]; then
  # The `--list` of a test binary reads `name: test`; a doctest reads
  # `path - name (line n): test` and is not a scenario, so it is not counted.
  selected="$(timeout "$E2E_TIMEOUT" scripts/limited.sh cargo test -p autosched-e2e -- \
    --list "$@" | grep ': test$' | grep -vc ' - ' || true)"
  if [[ "$selected" -eq 0 ]]; then
    echo "e2e.sh: no test matches $*" >&2
    exit 1
  fi
fi

timeout "$E2E_TIMEOUT" scripts/limited.sh cargo build -p autosched-app
# Prerequisites first: a machine that cannot run the suite fails in seconds
# with a message naming what is missing, instead of inside a scenario.
timeout "$E2E_TIMEOUT" scripts/limited.sh cargo test -p autosched-e2e --test prerequisites

timeout "$E2E_TIMEOUT" scripts/limited.sh cargo test -p autosched-e2e -- --test-threads=1 "$@"
