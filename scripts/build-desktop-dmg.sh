#!/usr/bin/env bash
# ==============================================================================
# The Slint desktop app (apps/desktop) as a macOS app and DMG:
#   dist/Korupsi Editor.app  and  dist/Korupsi-Editor-<version>.dmg
# The DMG opens on assets/dmg/background (the app, an arrow, Applications).
#
# Usage:
#   ./scripts/build-desktop-dmg.sh
#   SIGN_IDENTITY="Developer ID Application: …" ./scripts/build-desktop-dmg.sh
#
# Without SIGN_IDENTITY the app is signed ad hoc: it runs on this Mac; on
# another one, open it with right-click ▸ Open the first time (Gatekeeper).
# ==============================================================================
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

APP_NAME="Korupsi Editor"
BUNDLE_ID="dev.reistudio.korupsi.editor"
VERSION=$(tr -d '\r' < Cargo.toml | sed -n 's/^version *= *"\(.*\)"/\1/p' | head -1)
BUILD_NUMBER=$(git rev-list --count HEAD 2>/dev/null || echo 1)
DIST_DIR="$ROOT_DIR/dist"
APP="$DIST_DIR/$APP_NAME.app"
UNIVERSAL="${UNIVERSAL:-0}"
if [ "$UNIVERSAL" = "1" ]; then
    DMG="$DIST_DIR/Korupsi-Editor-$VERSION-macos-universal.dmg"
else
    DMG="$DIST_DIR/Korupsi-Editor-$VERSION.dmg"
fi
SIGN_IDENTITY="${SIGN_IDENTITY:--}"

if [ "$UNIVERSAL" = "1" ]; then
    echo "==> Building korupsi-desktop and plugin-host (release, universal arm64 + x86_64)"
    cargo build --release --target aarch64-apple-darwin -p korupsi-desktop -p plugin-host
    cargo build --release --target x86_64-apple-darwin -p korupsi-desktop -p plugin-host
else
    echo "==> Building korupsi-desktop and plugin-host (release)"
    cargo build --release -p korupsi-desktop -p plugin-host
fi

echo "==> Assembling $APP_NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# plugin-host beside the app's binary (plugin-client::locate_host); the
# language grammars in Resources (sidebar::bundled_plugins_dir).
if [ "$UNIVERSAL" = "1" ]; then
    lipo -create target/aarch64-apple-darwin/release/korupsi-desktop target/x86_64-apple-darwin/release/korupsi-desktop -output "$APP/Contents/MacOS/korupsi-desktop"
    lipo -create target/aarch64-apple-darwin/release/plugin-host target/x86_64-apple-darwin/release/plugin-host -output "$APP/Contents/MacOS/plugin-host"
else
    cp target/release/korupsi-desktop "$APP/Contents/MacOS/"
    cp target/release/plugin-host "$APP/Contents/MacOS/"
fi
cp -R plugins/languages "$APP/Contents/Resources/languages"
cp LICENSE NOTICE "$APP/Contents/Resources/"
./scripts/gen-licenses.sh
cp -R THIRD_PARTY_LICENSES "$APP/Contents/Resources/"
cp assets/brand/Korupsi.icns "$APP/Contents/Resources/AppIcon.icns"
# Isolation Mode's network bridge: static Linux binaries copied into each
# container (isolation/src/net_gate.rs `find_bridge_binary`).
"$ROOT_DIR/scripts/build-net-bridge.sh" "$APP/Contents/Resources/net-bridge"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$APP_NAME</string>
    <key>CFBundleDisplayName</key><string>$APP_NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key><string>korupsi-desktop</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD_NUMBER</string>
    <key>LSMinimumSystemVersion</key><string>12.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHumanReadableCopyright</key><string>Copyright 2026 PT Cipta Inovasi Teknologi Solusi</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>Korupsi Chat Link</string>
            <key>CFBundleURLSchemes</key><array><string>korupsi</string></array>
        </dict>
        <dict>
            <!-- So it can be the default browser (apps/desktop/src/default_browser.rs). -->
            <key>CFBundleURLName</key><string>Web Page</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>CFBundleURLSchemes</key><array><string>http</string><string>https</string></array>
        </dict>
    </array>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <!-- Browsers declare HTML; rank None keeps Finder from opening .html files here. -->
            <key>CFBundleTypeName</key><string>HTML Document</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>None</string>
            <key>LSItemContentTypes</key><array><string>public.html</string><string>public.xhtml</string></array>
        </dict>
    </array>
    <key>NSLocalNetworkUsageDescription</key><string>Korupsi Editor listens on your local network so your phone can connect (Connect Phone).</string>
    <key>NSMicrophoneUsageDescription</key><string>Korupsi Editor records your voice when you dictate a message with the microphone in Vibe.</string>
    <key>NSAppleEventsUsageDescription</key><string>Korupsi Editor reads the text of another app's window when you attach a SnapShot of it.</string>
    <key>NSDocumentsFolderUsageDescription</key><string>Korupsi Editor opens projects and files you keep in Documents.</string>
    <key>NSDesktopFolderUsageDescription</key><string>Korupsi Editor opens projects and files you keep on the Desktop, and saves chat handoffs there.</string>
    <key>NSDownloadsFolderUsageDescription</key><string>Korupsi Editor opens files you keep in Downloads, and saves exported chats there.</string>
    <key>NSNetworkVolumesUsageDescription</key><string>Korupsi Editor opens projects and files you keep on a network drive.</string>
    <key>NSRemovableVolumesUsageDescription</key><string>Korupsi Editor opens projects and files you keep on an external drive.</string>
</dict>
</plist>
PLIST

echo "==> Signing ($([ "$SIGN_IDENTITY" = "-" ] && echo "ad hoc" || echo "$SIGN_IDENTITY"))"
codesign --force --sign "$SIGN_IDENTITY" --options runtime --timestamp=none "$APP/Contents/MacOS/plugin-host"
codesign --force --sign "$SIGN_IDENTITY" --options runtime --timestamp=none "$APP"
codesign --verify --deep --strict "$APP"

echo "==> Making the DMG"
rm -f "$DMG"
if [ -z "${CI:-}" ] && command -v create-dmg >/dev/null; then
    # The window matches the background (660×400, a Retina TIFF); the icons
    # sit in its two glows, the arrow between them.
    create-dmg \
        --volname "$APP_NAME" \
        --volicon "$APP/Contents/Resources/AppIcon.icns" \
        --background "$ROOT_DIR/assets/dmg/background.tiff" \
        --window-pos 200 160 \
        --window-size 660 400 \
        --icon-size 112 \
        --text-size 13 \
        --icon "$APP_NAME.app" 180 220 \
        --app-drop-link 480 220 \
        --hide-extension "$APP_NAME.app" \
        --no-internet-enable \
        "$DMG" "$APP" >/dev/null
else
    STAGE="$(mktemp -d)"
    cp -R "$APP" "$STAGE/"
    ln -s /Applications "$STAGE/Applications"
    hdiutil create -volname "$APP_NAME" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
    rm -rf "$STAGE"
fi

echo "==> Done"
echo "    App: $APP"
echo "    DMG: $DMG ($(du -h "$DMG" | cut -f1))"
