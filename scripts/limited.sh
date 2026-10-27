#!/usr/bin/env bash
# Run a command in a resource-capped systemd user scope so a runaway test
# (thread leak, memory blow-up) cannot exhaust the user's process table or RAM
# and take the desktop / OpenCode down with it.
#   scripts/limited.sh cargo test -p autosched-app --features test-support
# Override caps with TASKS_MAX / MEMORY_MAX.
exec systemd-run --user --scope --quiet --collect \
  -p TasksMax="${TASKS_MAX:-4096}" -p MemoryMax="${MEMORY_MAX:-12G}" -- "$@"
