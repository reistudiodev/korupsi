#!/usr/bin/env bash
# Compiles Makelar (Pi, rebranded; see ai-agent/patches/pi/PATCHES.md) into one
# executable with Bun, for this Mac, at ai-agent/bin/makelar/makelar.
# A Bun binary reads package.json (its name, "makelar") and its assets from
# the folder it sits in, so the folder ships as a whole. Pi's docs and
# examples are left out: they name Pi and the prompt no longer points at them.
# Usage: scripts/build-makelar.sh [--skip-build]
set -euo pipefail

cd "$(dirname "$0")/.."
PI=.cache/pi
OUT=ai-agent/bin/makelar

if [ "${1:-}" != "--skip-build" ]; then
    scripts/fetch-pi.sh
    (cd "$PI" && npm ci --ignore-scripts && npm run build)
fi

case "$(uname -m)" in
    arm64) platform=darwin-arm64; target=bun-darwin-arm64 ;;
    x86_64) platform=darwin-x64; target=bun-darwin-x64-baseline ;;
    *) echo "unsupported machine: $(uname -m)" >&2; exit 1 ;;
esac

rm -rf "$OUT"
mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"

cd "$PI/packages/coding-agent"
# Same flags as Pi's scripts/build-binaries.sh: workers must be entrypoints to
# be embedded, and a project's bunfig.toml or .env must not leak in.
bun build --compile --no-compile-autoload-bunfig --no-compile-autoload-dotenv --target="$target" \
    ./dist/bun/cli.js ./src/utils/image-resize-worker.ts ./src/extensions/codemode/worker.ts \
    --outfile "$OUT_ABS/makelar"

cp package.json "$OUT_ABS/"
cp ../../node_modules/@silvia-odwyer/photon-node/photon_rs_bg.wasm "$OUT_ABS/"
mkdir -p "$OUT_ABS/theme" "$OUT_ABS/assets"
cp dist/modes/interactive/theme/*.json "$OUT_ABS/theme/"
cp dist/modes/interactive/assets/* "$OUT_ABS/assets/"
cp -r dist/core/export-html "$OUT_ABS/"
native="native/darwin/prebuilds"
mkdir -p "$OUT_ABS/$native"
cp -R "../tui/$native/$platform" "$OUT_ABS/$native/"

echo "$OUT/makelar: $("$OUT_ABS/makelar" --version) ($(du -sh "$OUT_ABS" | cut -f1))"
