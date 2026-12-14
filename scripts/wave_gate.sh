#!/bin/zsh
# wave_gate.sh — Fast isolated check/test/clippy gate for parallel crate agents & full workspace.
#
# Usage:
#   scripts/wave_gate.sh agent <crate-name>   # isolated CARGO_TARGET_DIR for parallel agents
#   scripts/wave_gate.sh workspace            # check all 64 workspace crates
set -euo pipefail

cd "$(dirname "$0")/.."
MODE=${1:-workspace}

case "$MODE" in
  agent)
    CRATE=${2:?usage: scripts/wave_gate.sh agent <crate-name>}
    export CARGO_TARGET_DIR="target/agents/${CRATE}"
    echo "[wave_gate] checking ${CRATE} in ${CARGO_TARGET_DIR}..."
    cargo check -p "${CRATE}" --tests
    cargo test -p "${CRATE}" --lib
    cargo clippy -p "${CRATE}" --tests -- -D warnings
    echo "[wave_gate] ${CRATE}: PASS"
    ;;
  workspace)
    echo "[wave_gate] checking entire 64-crate workspace..."
    cargo check --workspace
    echo "[wave_gate] workspace check: PASS"
    ;;
  *)
    echo "unknown mode: $MODE (expected 'agent <crate>' or 'workspace')" >&2
    exit 2
    ;;
esac
