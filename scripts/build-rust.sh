#!/usr/bin/env bash
# Builds every Rust crate (editor core, plugin-host, plugin SDK, example
# plugins) into the workspace target/ directory. Run from anywhere.
set -euo pipefail

cd "$(dirname "$0")/.."
# Only what the app ships; plugins build separately (make plugin NAME=…).
cargo build --release -p editor_core -p plugin-host

echo "Rust core:   target/release/libeditor_core.a"
echo "plugin-host: target/release/plugin-host"
