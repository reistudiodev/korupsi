#!/usr/bin/env bash
# Fetches Pi (MIT) at a pinned release into .cache/pi and applies the patches
# in ai-agent/patches/pi (see PATCHES.md there). The source is kept in a
# git-ignored cache, not in this repo. Safe to re-run: it re-clones only when
# the tag changes, and applies each patch only once.
# Usage: scripts/fetch-pi.sh [tag]    (default: the pinned tag below)
set -euo pipefail

cd "$(dirname "$0")/.."
TAG="${1:-v1.4.0}"
SRC=.cache/pi

if [ "$(cat "$SRC/.korupsi-tag" 2>/dev/null)" != "$TAG" ]; then
    rm -rf "$SRC"
    mkdir -p "$(dirname "$SRC")"
    git -c advice.detachedHead=false clone -q --depth 1 --branch "$TAG" https://github.com/earendil-works/pi.git "$SRC"
    echo "$TAG" > "$SRC/.korupsi-tag"
fi

for patch in ai-agent/patches/pi/*.patch; do
    if git -C "$SRC" apply --reverse --check "$PWD/$patch" 2>/dev/null; then
        continue
    fi
    git -C "$SRC" apply "$PWD/$patch"
done

echo "$SRC: Pi $TAG, patched"
