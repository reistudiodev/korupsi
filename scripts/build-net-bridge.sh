#!/usr/bin/env bash
# Builds korupsi-net-bridge (isolation/net-bridge) as static Linux binaries,
# the network bridge Isolation Mode copies into its containers. Rust's own
# linker (rust-lld) links musl statically, so no cross toolchain is needed.
#   scripts/build-net-bridge.sh            → target/<arch>-unknown-linux-musl/release/
#   scripts/build-net-bridge.sh <out-dir>  → also <out-dir>/korupsi-net-bridge-<arch>
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
for arch in aarch64 x86_64; do
  target="$arch-unknown-linux-musl"
  rustup target add "$target" >/dev/null
  upper="$(echo "$target" | tr 'a-z-' 'A-Z_')"
  env "CARGO_TARGET_${upper}_LINKER=rust-lld" \
    cargo build --release -p korupsi-net-bridge --bin korupsi-net-bridge --target "$target"
  if [[ $# -ge 1 ]]; then
    mkdir -p "$1"
    cp "target/$target/release/korupsi-net-bridge" "$1/korupsi-net-bridge-$arch"
  fi
done
