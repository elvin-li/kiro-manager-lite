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

VERSION=$(node -p "JSON.parse(require('fs').readFileSync('package.json','utf8')).version")

if [ -n "$TARGET" ]; then
  BUNDLE_DIR="$ROOT_DIR/src-tauri/target/$TARGET/release/bundle"
  case "$TARGET" in
    aarch64-apple-darwin) ARCH="arm64" ;;
    x86_64-apple-darwin) ARCH="x64" ;;
    *) ARCH="$TARGET" ;;
  esac
else
  BUNDLE_DIR="$ROOT_DIR/src-tauri/target/release/bundle"
  case "$(uname -m)" in
    arm64) ARCH="arm64" ;;
    x86_64) ARCH="x64" ;;
    *) ARCH="$(uname -m)" ;;
  esac
fi

APP_PATH="$BUNDLE_DIR/macos/Kiro Manager Lite.app"
if [ ! -d "$APP_PATH" ]; then
  echo "Missing .app bundle at $APP_PATH" >&2
  exit 1
fi

mkdir -p "$ROOT_DIR/dist"

# Copy DMG into dist/ with canonical release filename
DMG_SRC=$(ls "$BUNDLE_DIR"/dmg/*.dmg 2>/dev/null | head -n 1 || true)
if [ -n "$DMG_SRC" ] && [ -f "$DMG_SRC" ]; then
  DMG_OUT="$ROOT_DIR/dist/kiro-account-lite-${VERSION}-mac-${ARCH}.dmg"
  cp -f "$DMG_SRC" "$DMG_OUT"
  echo "Copied DMG: $DMG_OUT"
fi

# Build .pkg with BundleIsRelocatable=false so Installer always installs cleanly to /Applications
PLIST_TMP=$(mktemp /tmp/kiro-pkg-plist.XXXXXX.plist)
trap 'rm -f "$PLIST_TMP"' EXIT
pkgbuild --analyze --root "$BUNDLE_DIR/macos" "$PLIST_TMP" >/dev/null
/usr/libexec/PlistBuddy -c "Set :0:BundleIsRelocatable false" "$PLIST_TMP" >/dev/null 2>&1 || true

PKG_OUT="$ROOT_DIR/dist/kiro-account-lite-${VERSION}-mac-${ARCH}.pkg"
rm -f "$PKG_OUT"
pkgbuild \
  --root "$BUNDLE_DIR/macos" \
  --component-plist "$PLIST_TMP" \
  --scripts "$ROOT_DIR/build/pkg-scripts" \
  --install-location /Applications \
  --identifier dev.kiro.account.lite \
  --version "$VERSION" \
  "$PKG_OUT"

echo "Built PKG: $PKG_OUT"
