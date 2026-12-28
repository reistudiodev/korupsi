#!/usr/bin/env bash
# ==============================================================================
# The Slint desktop app (apps/desktop) for Linux and Windows, as
# build-desktop-dmg.sh makes it for macOS: the app with plugin-host beside
# it (plugin-client's locate_host) and the language grammars in languages/
# (sidebar::bundled_plugins_dir).
#
#   Linux:   dist/Korupsi-Editor-<version>-linux-<arch>.tar.gz
#            (install.sh inside puts it in ~/.local/share, the app menu and
#            ~/.local/bin, as dragging the app to Applications does)
#   Windows: dist/Korupsi-Editor-<version>-windows-<arch>.zip  (Git Bash)
#
# Plugins (the Makelar Code chat panel…) are built and installed on their
# own, as on macOS: scripts/package-plugin.sh plugins/makelar-code --install
# ==============================================================================
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

case "$(uname -s)" in
    Darwin)
        echo "On macOS use scripts/build-desktop-dmg.sh (an app bundle and a DMG)." >&2
        exit 1
        ;;
    MINGW* | MSYS* | CYGWIN*) OS=windows; EXE=".exe" ;;
    *) OS=linux; EXE="" ;;
esac
# On Windows ARM64, Git Bash runs under x64 emulation so `uname -m` reports
# x86_64; prefer rustc's host triple (what cargo actually builds).
HOST_ARCH=$(rustc -vV 2>/dev/null | tr -d '\r' | sed -n 's/^host: \([^-]*\)-.*/\1/p')
ARCH="${HOST_ARCH:-${PROCESSOR_ARCHITEW6432:-${PROCESSOR_ARCHITECTURE:-$(uname -m)}}}"
case "$ARCH" in
    x86_64 | amd64 | AMD64) ARCH=x64 ;;
    aarch64 | arm64 | ARM64) ARCH=arm64 ;;
esac
VERSION=$(tr -d '\r' < Cargo.toml | sed -n 's/^version *= *"\(.*\)"/\1/p' | head -1)
NAME="Korupsi-Editor-$VERSION-$OS-$ARCH"
DIST_DIR="$ROOT_DIR/dist"
STAGE="$DIST_DIR/$NAME"

echo "==> Building korupsi-desktop and plugin-host (release)"
cargo build --release -p korupsi-desktop -p plugin-host

echo "==> Assembling $NAME"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp "target/release/korupsi-desktop$EXE" "$STAGE/"
cp "target/release/plugin-host$EXE" "$STAGE/"
cp -R plugins/languages "$STAGE/languages"
cp LICENSE NOTICE "$STAGE/"
./scripts/gen-licenses.sh
cp -R THIRD_PARTY_LICENSES "$STAGE/"

if [ "$OS" = linux ]; then
    cp assets/brand/app-icon-1024.png "$STAGE/korupsi-editor.png"
    cat > "$STAGE/install.sh" <<'INSTALL'
#!/usr/bin/env sh
# Installs Korupsi Editor for this user: the app in ~/.local/share,
# `korupsi-editor` in ~/.local/bin, and an entry in the app menu.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
APP="$DATA/korupsi-editor"
rm -rf "$APP"
mkdir -p "$APP" "$HOME/.local/bin" "$DATA/applications" "$DATA/icons/hicolor/1024x1024/apps"
cp -R "$HERE/." "$APP/"
rm -f "$APP/install.sh"
ln -sf "$APP/korupsi-desktop" "$HOME/.local/bin/korupsi-editor"
cp "$HERE/korupsi-editor.png" "$DATA/icons/hicolor/1024x1024/apps/korupsi-editor.png"
cat > "$DATA/applications/korupsi-editor.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Korupsi Editor
Comment=Code editor with AI agents
Exec="$APP/korupsi-desktop" %u
Icon=korupsi-editor
Terminal=false
Categories=Development;IDE;TextEditor;
StartupWMClass=korupsi-desktop
MimeType=x-scheme-handler/korupsi;
DESKTOP
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$DATA/applications" || true
# korupsi:// chat links (Copy Chat Link in Korupsi Bot) open here.
command -v xdg-mime >/dev/null 2>&1 && xdg-mime default korupsi-editor.desktop x-scheme-handler/korupsi || true
echo "Installed in $APP (run korupsi-editor, or find Korupsi Editor in the app menu)."
INSTALL
    chmod +x "$STAGE/install.sh"
    echo "==> Packing $NAME.tar.gz"
    rm -f "$DIST_DIR/$NAME.tar.gz"
    tar -C "$DIST_DIR" -czf "$DIST_DIR/$NAME.tar.gz" "$NAME"
    echo "Done: $DIST_DIR/$NAME.tar.gz (unpack it, then run install.sh)"
else
    echo "==> Packing $NAME.zip"
    rm -f "$DIST_DIR/$NAME.zip"
    TAR_EXE="$(cygpath -u "${SYSTEMROOT:-C:\\Windows}")/System32/tar.exe"
    if [ -x "$TAR_EXE" ]; then
        (cd "$DIST_DIR" && "$TAR_EXE" -a -c -f "$NAME.zip" "$NAME")
    else
        powershell.exe -NoProfile -Command "Compress-Archive -Force -Path '$(cygpath -w "$STAGE")' -DestinationPath '$(cygpath -w "$DIST_DIR/$NAME.zip")'"
    fi
    echo "Done: $DIST_DIR/$NAME.zip (unzip it anywhere and run korupsi-desktop.exe)"
fi
