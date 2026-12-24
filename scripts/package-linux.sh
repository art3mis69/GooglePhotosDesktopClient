#!/usr/bin/env bash
# Build Linux packages for Google Photos Desktop Client.
# Usage: scripts/package-linux.sh [x64|arm64] [version]
# Requires: Rust toolchain, nfpm (for .deb/.rpm), standard build tools.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

RAW_ARCH="${1:-$(uname -m)}"
case "$RAW_ARCH" in
  x64|x86_64|amd64) ARCH="x64"; TARGET="x86_64-unknown-linux-gnu"; NFPM_ARCH="amd64"; RPM_ARCH="x86_64" ;;
  arm64|aarch64)    ARCH="arm64"; TARGET="aarch64-unknown-linux-gnu"; NFPM_ARCH="arm64"; RPM_ARCH="aarch64" ;;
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
STAGE="$DIST/linux-$ARCH/stage"
rm -rf "$STAGE"
mkdir -p "$STAGE/usr/lib/google-photos-desktop-client" \
         "$STAGE/usr/bin" \
         "$STAGE/usr/share/applications" \
         "$STAGE/usr/share/icons/hicolor/scalable/apps" \
         "$STAGE/usr/share/doc/google-photos-desktop-client"

cp "$BIN/GooglePhotosDesktopClient" "$STAGE/usr/lib/google-photos-desktop-client/"
[ -f "$BIN/lv-video" ] && cp "$BIN/lv-video" "$STAGE/usr/lib/google-photos-desktop-client/"
cp packaging/linux/google-photos-desktop-client.desktop "$STAGE/usr/share/applications/"
cp packaging/icon.svg "$STAGE/usr/share/icons/hicolor/scalable/apps/google-photos-desktop-client.svg"
cp LICENSE THIRD_PARTY_NOTICES.md THIRD_PARTY_LICENSES.txt "$STAGE/usr/share/doc/google-photos-desktop-client/"
ln -sf /usr/lib/google-photos-desktop-client/GooglePhotosDesktopClient "$STAGE/usr/bin/gphotos-desktop"
ln -sf /usr/lib/google-photos-desktop-client/GooglePhotosDesktopClient "$STAGE/usr/bin/google-photos-desktop-client"

# Portable tarball
PORT="$DIST/linux-$ARCH/portable"
rm -rf "$PORT"
mkdir -p "$PORT"
cp "$BIN/GooglePhotosDesktopClient" "$PORT/"
[ -f "$BIN/lv-video" ] && cp "$BIN/lv-video" "$PORT/"
cp LICENSE README.md THIRD_PARTY_NOTICES.md THIRD_PARTY_LICENSES.txt "$PORT/"
printf '%s\n' "Portable mode: settings, library index and caches are stored in the data folder next to this executable." > "$PORT/portable.txt"
tar -C "$DIST/linux-$ARCH" -czf "$DIST/google-photos-desktop-client-$VERSION-linux-$ARCH-portable.tar.gz" portable
echo "Portable archive: $DIST/google-photos-desktop-client-$VERSION-linux-$ARCH-portable.tar.gz"

if command -v nfpm >/dev/null 2>&1; then
  CFG="$DIST/nfpm-linux-$ARCH.yaml"
  sed -e "s|@ARCH@|$NFPM_ARCH|g" \
      -e "s|@VERSION@|$VERSION|g" \
      -e "s|@STAGE@|$STAGE|g" \
      packaging/linux/nfpm.yaml.in > "$CFG"
  nfpm package -f "$CFG" -p deb -t "$DIST/google-photos-desktop-client_${VERSION}_${NFPM_ARCH}.deb"
  nfpm package -f "$CFG" -p rpm -t "$DIST/google-photos-desktop-client-${VERSION}-1.${RPM_ARCH}.rpm"
  echo "Packages: $DIST/google-photos-desktop-client_${VERSION}_${NFPM_ARCH}.deb and .rpm"
else
  echo "nfpm not found; skipped .deb and .rpm. Install nfpm to build Linux packages." >&2
fi

# Checksums for release verification.
(
  cd "$DIST"
  find . -maxdepth 1 -type f \( -name "google-photos-desktop-client*" \) -print0 \
    | sort -z | xargs -0 sha256sum > "SHA256SUMS-linux-$ARCH.txt"
)
echo "Checksums: $DIST/SHA256SUMS-linux-$ARCH.txt"
