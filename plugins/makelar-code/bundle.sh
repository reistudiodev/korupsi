#!/usr/bin/env bash
# Called by scripts/package-plugin.sh with the package folder: puts the claude CLI
# in it, so the plugin is self-contained. The CLI is the one for this
# computer's system (claude.exe on Windows), found where it already is.
set -euo pipefail
OUT="${1:?usage: bundle.sh <package-dir>}"

# package-plugin.sh says which system and plugins folder; run on its own,
# the macOS ones.
OS="${KORUPSI_PACKAGE_OS:-macos}"
EXE="${KORUPSI_PACKAGE_EXE:-}"
PLUGINS="${KORUPSI_PLUGINS_ROOT:-$HOME/Library/Application Support/Korupsi/plugins}"
case "$OS-$(uname -m)" in
    macos-arm64) PLATFORM=darwin-arm64 ;;
    macos-*) PLATFORM=darwin-x64 ;;
    linux-aarch64 | linux-arm64) PLATFORM=linux-arm64 ;;
    linux-*) PLATFORM=linux-x64 ;;
    *) PLATFORM=win32-x64 ;;
esac

HOME_PLUGIN="$PLUGINS/makelar-code"

mkdir -p "$OUT/bin"
if [ -x "$HOME_PLUGIN/bin/claude$EXE" ]; then
    cp "$HOME_PLUGIN/bin/claude$EXE" "$OUT/bin/claude$EXE"
    chmod +x "$OUT/bin/claude$EXE"
elif [ -x "$HOME_PLUGIN/vendor/node_modules/@anthropic-ai/claude-code-$PLATFORM/claude$EXE" ]; then
    cp "$HOME_PLUGIN/vendor/node_modules/@anthropic-ai/claude-code-$PLATFORM/claude$EXE" "$OUT/bin/claude$EXE"
    chmod +x "$OUT/bin/claude$EXE"
else
    NATIVE_BIN=$(find "$HOME/.antigravity-ide/extensions" "$HOME/.vscode/extensions" "$HOME/.cursor/extensions" -name "claude$EXE" -type f 2>/dev/null | head -1 || true)
    GLOBAL_BIN=$(command -v "claude$EXE" 2>/dev/null || true)
    if [ -n "$NATIVE_BIN" ] && [ -x "$NATIVE_BIN" ]; then
        cp "$NATIVE_BIN" "$OUT/bin/claude$EXE"
        chmod +x "$OUT/bin/claude$EXE"
    # On Windows only a real claude.exe, not npm's claude.cmd shim.
    elif [ -n "$GLOBAL_BIN" ] && { [ "$OS" != windows ] || [ "${GLOBAL_BIN##*.}" = exe ]; }; then
        cp "$GLOBAL_BIN" "$OUT/bin/claude$EXE"
        chmod +x "$OUT/bin/claude$EXE"
    fi
fi

# Makelar (Grok Build): the pinned release, when it's in ai-agent/bin, as the
# Makelar Code plugin ships it. 179 MB; -p keeps it exactly as signed. It's
# a macOS build: other systems get none here.
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
if [ "$OS" = macos ] && [ -x "$ROOT/ai-agent/bin/grok" ]; then
    cp -p "$ROOT/ai-agent/bin/grok" "$OUT/bin/grok"
    mkdir -p "$OUT/licenses"
    cp "$ROOT/ai-agent/licenses/grok/LICENSE" "$OUT/licenses/grok.LICENSE"
    cp "$ROOT/ai-agent/licenses/grok/THIRD-PARTY-NOTICES" "$OUT/licenses/grok.THIRD-PARTY-NOTICES"
fi
