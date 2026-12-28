#!/usr/bin/env bash
# Cleans build artifacts.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo clean

echo "All build artifacts cleaned."
