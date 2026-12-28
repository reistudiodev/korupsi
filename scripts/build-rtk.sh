#!/usr/bin/env bash
# Builds RTK's Apache-2.0 edition (`--no-default-features`: no BUSL engine in
# the binary) at a pinned release into ai-agent/bin/rtk. The source is kept
# in a git-ignored cache, not in this repo: RTK's repo also holds BUSL code.
# Usage: scripts/build-rtk.sh [tag]    (default: the pinned tag below)
set -euo pipefail

cd "$(dirname "$0")/.."
TAG="${1:-v0.49.0}"
SRC=".cache/rtk-src/$TAG"

if [ ! -d "$SRC/.git" ]; then
    mkdir -p "$(dirname "$SRC")"
    git clone -q --depth 1 --branch "$TAG" https://github.com/rtk-ai/rtk.git "$SRC"
fi
cargo build --release --locked --no-default-features --manifest-path "$SRC/Cargo.toml"

mkdir -p ai-agent/bin THIRD_PARTY_LICENSES
cp "$SRC/target/release/rtk" ai-agent/bin/rtk
cp "$SRC/LICENSE" THIRD_PARTY_LICENSES/rtk.LICENSE
echo "ai-agent/bin/rtk: $(ai-agent/bin/rtk --version) (Apache-2.0 edition, $TAG)"
