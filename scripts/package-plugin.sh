#!/usr/bin/env bash
# Builds one plugin and packages it as dist/plugins/<name>-<version>.korupsiplugin
# (a zip of its folder: executable + plugin.json + ui/ + themes/ + assets/, plus what
# the plugin's bundle.sh adds). Users
# install that file in Korupsi (Settings ▸ Plugins ▸ +, Install Plugin…, or
# a double-click in Finder). With --install it is also copied straight into
# the plugins folder, for development.
#
#   scripts/package-plugin.sh plugins/makelar-code   [--install]  # Rust (workspace crate)
#   scripts/package-plugin.sh examples/swift-chat   [--install]   # Swift package (macOS)
#   scripts/package-plugin.sh examples/dracula-theme [--install]  # themes only, no code
#
# Runs on macOS, Linux and Windows (Git Bash): a plugin's executable is
# built for the computer it's packaged on. The plugin's name and executable
# come from its plugin.json ("name", "entry"). The plugins folder is the one
# Korupsi reads (korupsi_plugin_sdk::dirs::plugins_dir) unless
# KORUPSI_PLUGINS_DIR is set:
#   macOS    ~/Library/Application Support/Korupsi/plugins
#   Linux    ${XDG_DATA_HOME:-~/.local/share}/korupsi/plugins
#   Windows  %APPDATA%\Korupsi\plugins
set -euo pipefail

cd "$(dirname "$0")/.."
SRC="${1:?usage: package-plugin.sh <plugin-dir> [--install]}"
SRC="${SRC%/}"
INSTALL="${2:-}"

case "$(uname -s)" in
    Darwin) OS=macos; EXE=""; PLUGINS_DEFAULT="$HOME/Library/Application Support/Korupsi/plugins" ;;
    MINGW* | MSYS* | CYGWIN*) OS=windows; EXE=".exe"; PLUGINS_DEFAULT="$(cygpath -u "${APPDATA:?APPDATA is not set}")/Korupsi/plugins" ;;
    *) OS=linux; EXE=""; PLUGINS_DEFAULT="${XDG_DATA_HOME:-$HOME/.local/share}/korupsi/plugins" ;;
esac
# For the plugin's bundle.sh too.
export KORUPSI_PACKAGE_OS="$OS" KORUPSI_PACKAGE_EXE="$EXE"
export KORUPSI_PLUGINS_ROOT="${KORUPSI_PLUGINS_DIR:-$PLUGINS_DEFAULT}"

# A top-level string of a JSON file ("" when it has none): plutil on macOS
# (as always), else Python, else a plain match of `"key": "value"`.
json_field() {
    if command -v plutil >/dev/null 2>&1; then
        plutil -extract "$2" raw -o - "$1" 2>/dev/null || true
        return
    fi
    local py
    for py in python3 python; do
        if command -v "$py" >/dev/null 2>&1 && "$py" -c 'import json' >/dev/null 2>&1; then
            "$py" -c 'import json, sys; v = json.load(open(sys.argv[1], encoding="utf-8")).get(sys.argv[2]); print(v if isinstance(v, str) else "", end="")' "$1" "$2"
            return
        fi
    done
    sed -n "s/^[[:space:]]*\"$2\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$1" | head -1
}

# Zips folder $1 as $2, the folder itself at the top (as ditto --keepParent).
make_zip() {
    local dir="$1" zip parent name
    zip="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
    parent=$(dirname "$dir")
    name=$(basename "$dir")
    if command -v ditto >/dev/null 2>&1; then
        ditto -c -k --norsrc --keepParent "$dir" "$zip"
    elif command -v zip >/dev/null 2>&1; then
        (cd "$parent" && zip -qr -X "$zip" "$name")
    elif command -v python3 >/dev/null 2>&1 && python3 -c 'import zipfile' >/dev/null 2>&1; then
        python3 -m zipfile -c "$zip" "$dir"
    elif command -v python >/dev/null 2>&1 && python -c 'import zipfile' >/dev/null 2>&1; then
        python -m zipfile -c "$zip" "$dir"
    elif [ "$OS" = windows ]; then
        # Windows 10+ has bsdtar (it writes zips) and PowerShell.
        local tar_exe
        tar_exe="$(cygpath -u "${SYSTEMROOT:-C:\\Windows}")/System32/tar.exe"
        if [ -x "$tar_exe" ]; then
            (cd "$parent" && "$tar_exe" -a -c -f "$(cygpath -w "$zip")" "$name")
        else
            powershell.exe -NoProfile -Command "Compress-Archive -Force -Path '$(cygpath -w "$dir")' -DestinationPath '$(cygpath -w "$zip")'"
        fi
    else
        echo "No zip tool found: install zip (or Python 3)." >&2
        exit 1
    fi
}

NAME=$(json_field "$SRC/plugin.json" name)
[ -n "$NAME" ] || { echo "$SRC/plugin.json has no \"name\"" >&2; exit 1; }
# No "entry": a data-only plugin (themes) — nothing to build.
ENTRY=$(json_field "$SRC/plugin.json" entry)
OUT="$SRC/dist"

if [ -z "$ENTRY" ]; then
    BIN=""
elif [ -f "$SRC/Cargo.toml" ]; then
    CRATE=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$SRC/Cargo.toml" | head -1)
    cargo build --release -p "$CRATE"
    # Workspace members build into the root target/, not $SRC/target.
    BIN="target/release/$ENTRY$EXE"
elif [ -f "$SRC/Package.swift" ]; then
    [ "$OS" = macos ] || { echo "$SRC is a Swift plugin: it builds on macOS only." >&2; exit 1; }
    swift build --package-path "$SRC" -c release
    BIN="$(swift build --package-path "$SRC" -c release --show-bin-path)/$ENTRY"
else
    echo "$SRC has neither Cargo.toml nor Package.swift" >&2
    exit 1
fi

rm -rf "$OUT"
mkdir -p "$OUT"
# On Windows the program keeps its .exe (the host adds it to "entry").
[ -n "$BIN" ] && cp "$BIN" "$OUT/$ENTRY$EXE"
cp "$SRC/plugin.json" "$OUT/"
for dir in ui themes grammars bin assets licenses; do
    [ -d "$SRC/$dir" ] && cp -R "$SRC/$dir" "$OUT/"
done
# A plugin that ships more than its executable (helper programs, licenses)
# has a bundle.sh that fills the package folder.
if [ -x "$SRC/bundle.sh" ]; then
    "$SRC/bundle.sh" "$OUT"
fi

VERSION=$(json_field "$SRC/plugin.json" version)
mkdir -p dist/plugins
PACKAGE="dist/plugins/$NAME-$VERSION.korupsiplugin"
STAGE=$(mktemp -d)
cp -R "$OUT" "$STAGE/$NAME"
rm -f "$PACKAGE"
make_zip "$STAGE/$NAME" "$PACKAGE"
rm -rf "$STAGE"
echo "Plugin packaged: $PACKAGE"

if [ "$INSTALL" = "--install" ]; then
    DEST_ROOT="$KORUPSI_PLUGINS_ROOT"
    DEST="$DEST_ROOT/$NAME"
    mkdir -p "$DEST_ROOT"
    rm -rf "$DEST"
    cp -R "$OUT" "$DEST"
    echo "Installed: $DEST"
fi
