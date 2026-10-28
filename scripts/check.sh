#!/usr/bin/env bash
# Full quality gate. Usage: scripts/check.sh [--no-app]   (--no-app skips the GPUI crate for speed)
#
# The end-to-end package (`crates/e2e`, `docs/spec/10-e2e.md`) is linted here
# but not *run*: it needs a private display session and Docker, and it is the
# gate of `scripts/e2e.sh`. Everything else stays a single fast command.
set -euo pipefail
cd "$(dirname "$0")/.."
pkgs=(--workspace)
if [[ "${1:-}" == "--no-app" ]]; then pkgs=(--workspace --exclude autosched-app); fi
cargo fmt --all --check
cargo clippy "${pkgs[@]}" --all-targets -- -D warnings
cargo test "${pkgs[@]}" --exclude autosched-e2e
if [[ "${1:-}" != "--no-app" ]]; then
  # The UI suites (`crates/app/tests/ui_*.rs`) are `#![cfg(feature = "test-support")]`:
  # without the feature they compile to *zero* tests, so the run above silently
  # skips them (a broken Settings window went unnoticed that way once).
  cargo test -p autosched-app --features test-support
fi
if [[ -d plugins/work-report && -f plugins/work-report/package.json ]]; then
  (cd plugins/work-report && bun install --frozen-lockfile >/dev/null 2>&1 || bun install >/dev/null; bun run typecheck && bun test)
fi
echo "check.sh: all gates passed"
