#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT_DIR=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
cd "$ROOT_DIR"

TARGET=""
while [ $# -gt 0 ]; do
  case "$1" in
    --target)
      TARGET="${2:-}"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION=$(awk -F'"' '/^version =/{print $2; exit}' "$ROOT_DIR/Cargo.toml")

if [ -n "$TARGET" ]; then
  cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" --target "$TARGET"
  RELEASE_DIR="$ROOT_DIR/target/$TARGET/release"
  case "$TARGET" in
    aarch64-apple-darwin) ARCH="arm64" ;;
    x86_64-apple-darwin) ARCH="x64" ;;
    *) ARCH="$TARGET" ;;
  esac
else
  cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"
  RELEASE_DIR="$ROOT_DIR/target/release"
  case "$(uname -m)" in
    arm64) ARCH="arm64" ;;
    x86_64) ARCH="x64" ;;
    *) ARCH="$(uname -m)" ;;
  esac
fi

BIN_PATH="$RELEASE_DIR/kiro-account-lite"
if [ ! -f "$BIN_PATH" ]; then
  echo "Missing release binary at $BIN_PATH" >&2
  exit 1
fi

BUNDLE_DIR="$RELEASE_DIR/bundle/macos"
APP_NAME="Kiro Manager Lite.app"
APP_PATH="$BUNDLE_DIR/$APP_NAME"
rm -rf "$APP_PATH"
mkdir -p "$APP_PATH/Contents/MacOS" "$APP_PATH/Contents/Resources"

cp -f "$BIN_PATH" "$APP_PATH/Contents/MacOS/kiro-account-lite"
chmod +x "$APP_PATH/Contents/MacOS/kiro-account-lite"
if [ -f "$ROOT_DIR/icons/icon.icns" ]; then
  cp -f "$ROOT_DIR/icons/icon.icns" "$APP_PATH/Contents/Resources/AppIcon.icns"
fi
if [ -d "$ROOT_DIR/resources/ccursor" ]; then
  rm -rf "$APP_PATH/Contents/Resources/ccursor"
  cp -R "$ROOT_DIR/resources/ccursor" "$APP_PATH/Contents/Resources/ccursor"
fi

cat > "$APP_PATH/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>Kiro Manager Lite</string>
  <key>CFBundleExecutable</key>
  <string>kiro-account-lite</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>dev.kiro.account.lite</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Kiro Manager Lite</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleURLName</key>
      <string>dev.kiro.account.lite.deeplink</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>kiro-manager-lite</string>
        <string>kiro-account-lite</string>
        <string>kml</string>
        <string>kiro</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
EOF

# Ad-hoc sign bundle cleanly for local execution & Gatekeeper assessment
codesign --force --deep --sign - "$APP_PATH"

mkdir -p "$ROOT_DIR/dist"

# Build DMG
DMG_STAGING=$(mktemp -d /tmp/kiro-dmg.XXXXXX)
PLIST_TMP=$(mktemp /tmp/kiro-pkg-plist.XXXXXX.plist)
trap 'rm -rf "$DMG_STAGING" "$PLIST_TMP"' EXIT

cp -R "$APP_PATH" "$DMG_STAGING/"
ln -s /Applications "$DMG_STAGING/Applications"
DMG_OUT="$ROOT_DIR/dist/kiro-account-lite-${VERSION}-mac-${ARCH}.dmg"
rm -f "$DMG_OUT"
hdiutil create \
  -volname "Kiro Manager Lite" \
  -srcfolder "$DMG_STAGING" \
  -ov \
  -format UDZO \
  "$DMG_OUT" >/dev/null
echo "Built DMG: $DMG_OUT ($(du -h "$DMG_OUT" | awk '{print $1}'))"

# Build PKG with BundleIsRelocatable=false so Installer always installs cleanly to /Applications
pkgbuild --analyze --root "$BUNDLE_DIR" "$PLIST_TMP" >/dev/null
/usr/libexec/PlistBuddy -c "Set :0:BundleIsRelocatable false" "$PLIST_TMP" >/dev/null 2>&1 || true

PKG_OUT="$ROOT_DIR/dist/kiro-account-lite-${VERSION}-mac-${ARCH}.pkg"
rm -f "$PKG_OUT"
pkgbuild \
  --root "$BUNDLE_DIR" \
  --component-plist "$PLIST_TMP" \
  --scripts "$ROOT_DIR/build/pkg-scripts" \
  --install-location /Applications \
  --identifier dev.kiro.account.lite \
  --version "$VERSION" \
  "$PKG_OUT" >/dev/null
echo "Built PKG: $PKG_OUT ($(du -h "$PKG_OUT" | awk '{print $1}'))"
echo "Built APP: $APP_PATH ($(du -sh "$APP_PATH" | awk '{print $1}'))"
