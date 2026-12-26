#!/usr/bin/env bash
# Build macOS app bundle and archive for Google Photos Desktop Client.
# Usage: scripts/package-macos.sh [x64|arm64] [version]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

RAW_ARCH="${1:-$(uname -m)}"
case "$RAW_ARCH" in
  x64|x86_64)       ARCH="x64";   TARGET="x86_64-apple-darwin" ;;
  arm64|aarch64)    ARCH="arm64"; TARGET="aarch64-apple-darwin" ;;
  *) echo "Unsupported architecture: $RAW_ARCH (use x64 or arm64)" >&2; exit 2 ;;
esac

VERSION="${2:-$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION:-0.1.0}"

rustup target add "$TARGET" >/dev/null 2>&1 || true
cargo build --release --locked --target "$TARGET" -p lv-app -p lv-video

BIN="target/$TARGET/release"
if [ ! -f "$BIN/GooglePhotosDesktopClient" ]; then
  echo "Missing build output: $BIN/GooglePhotosDesktopClient" >&2; exit 1
fi

DIST="$ROOT/dist"
APP="$DIST/macos-$ARCH/Google Photos Desktop Client.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/GooglePhotosDesktopClient" "$APP/Contents/MacOS/"
[ -f "$BIN/lv-video" ] && cp "$BIN/lv-video" "$APP/Contents/MacOS/"
cp LICENSE "$APP/Contents/Resources/LICENSE"
cp THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"
cp THIRD_PARTY_LICENSES.txt "$APP/Contents/Resources/THIRD_PARTY_LICENSES.txt"

sed -e "s|@VERSION@|$VERSION|g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"

# Build AppIcon.icns from packaging/icon.png when the macOS icon tools exist.
if [ -f packaging/icon.png ] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET="$DIST/macos-$ARCH/AppIcon.iconset"
  rm -rf "$ICONSET"; mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" packaging/icon.png --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    dbl=$((sz * 2))
    sips -z "$dbl" "$dbl" packaging/icon.png --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  if ! iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"; then
    rm -rf "$ICONSET"
    echo "Failed to build AppIcon.icns" >&2
    exit 1
  fi
  rm -rf "$ICONSET"
fi

# Optional Developer ID signing (required for Gatekeeper / notarization).
SIGN_IDENTITY="${MACOS_SIGN_IDENTITY:-}"
if [ -z "$SIGN_IDENTITY" ] && command -v security >/dev/null 2>&1; then
  SIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1 || true)"
fi

NOTARY_PROFILE="${MACOS_NOTARY_PROFILE:-gphotos-notary}"
if [ -n "$SIGN_IDENTITY" ]; then
  echo "Signing app with identity: $SIGN_IDENTITY"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP/Contents/MacOS/lv-video" 2>/dev/null || true
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP/Contents/MacOS/GooglePhotosDesktopClient"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP"
  codesign --verify --deep --strict --verbose=2 "$APP"
else
  echo "macOS code signing is not configured; the app will be unsigned and Gatekeeper will warn users." >&2
fi

ZIP_INITIAL="$DIST/macos-$ARCH/notarize.zip"
rm -f "$ZIP_INITIAL"
(cd "$DIST/macos-$ARCH" && zip -qry "$ZIP_INITIAL" "Google Photos Desktop Client.app")

if [ -n "$SIGN_IDENTITY" ] && [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] && [ -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]; then
  echo "Submitting app for Apple notarization…"
  xcrun notarytool store-credentials "$NOTARY_PROFILE" \
    --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD"
  NOTARY_JSON="$(xcrun notarytool submit "$ZIP_INITIAL" --keychain-profile "$NOTARY_PROFILE" --wait --output-format json)"
  if ! printf '%s' "$NOTARY_JSON" | grep -Eq '"status"[[:space:]]*:[[:space:]]*"Accepted"'; then
    echo "macOS app notarization was not accepted:" >&2
    printf '%s\n' "$NOTARY_JSON" >&2
    exit 1
  fi
  xcrun stapler staple "$APP"
  xcrun stapler validate "$APP"
elif [ -n "$SIGN_IDENTITY" ]; then
  echo "Apple ID notarization credentials not set; skipping notarization." >&2
fi

ZIP="$DIST/google-photos-desktop-client-$VERSION-macos-$ARCH-portable.zip"
rm -f "$ZIP"
(cd "$DIST/macos-$ARCH" && zip -qry "$ZIP" "Google Photos Desktop Client.app")
rm -f "$ZIP_INITIAL"
echo "App archive: $ZIP"

if command -v hdiutil >/dev/null 2>&1; then
  DMG="$DIST/google-photos-desktop-client-$VERSION-macos-$ARCH.dmg"
  rm -f "$DMG"
  STAGE="$DIST/macos-$ARCH/dmg-stage"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  if command -v ditto >/dev/null 2>&1; then
    ditto "$APP" "$STAGE/Google Photos Desktop Client.app"
  else
    cp -R "$APP" "$STAGE/Google Photos Desktop Client.app"
  fi
  ln -s /Applications "$STAGE/Applications"
  hdiutil create -volname "Google Photos Desktop Client" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
  rm -rf "$STAGE"
  if [ -n "$SIGN_IDENTITY" ] && [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] && [ -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]; then
    DMG_JSON="$(xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait --output-format json)"
    if ! printf '%s' "$DMG_JSON" | grep -Eq '"status"[[:space:]]*:[[:space:]]*"Accepted"'; then
      echo "macOS DMG notarization was not accepted:" >&2
      printf '%s\n' "$DMG_JSON" >&2
      exit 1
    fi
    xcrun stapler staple "$DMG"
    xcrun stapler validate "$DMG"
  fi
  echo "Disk image: $DMG"
fi
