#!/usr/bin/env bash
# Unified QA gate for Quack: clippy (-D warnings), workspace tests, and feature-matrix checks.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

# quiet-run (optional) prints only what failed.
run=(nice -n 15)
command -v quiet-run >/dev/null && run+=(quiet-run)

"${run[@]}" cargo clippy --workspace --all-targets -j 4 -- -D warnings
"${run[@]}" cargo test --workspace -j 4
"${run[@]}" cargo check -p qk-app --no-default-features -j 4
"${run[@]}" cargo check -p qk-app --all-features -j 4
