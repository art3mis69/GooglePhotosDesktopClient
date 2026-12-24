#!/usr/bin/env bash
# Import a base64-encoded Developer ID Application certificate (.p12) into a
# temporary macOS keychain for CI signing.
# Requires: MACOS_CERT_P12_BASE64, MACOS_CERT_PASSWORD
set -euo pipefail

if [ -z "${MACOS_CERT_P12_BASE64:-}" ]; then
  echo "MACOS_CERT_P12_BASE64 not set; skipping macOS certificate import."
  exit 0
fi

KEYCHAIN="$RUNNER_TEMP/gphotos-signing.keychain-db"
KEYCHAIN_PASSWORD="$(openssl rand -hex 24)"
CERT_P12="$RUNNER_TEMP/gphotos-cert.p12"
# Always remove the decoded certificate, even if keychain import fails.
trap 'rm -f "$CERT_P12"' EXIT

echo -n "$MACOS_CERT_P12_BASE64" | base64 --decode > "$CERT_P12"

security create-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security set-keychain-settings -lut 21600 "$KEYCHAIN"
security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security import "$CERT_P12" -P "${MACOS_CERT_PASSWORD:-}" -A -t cert -f pkcs12 -k "$KEYCHAIN"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PASSWORD" "$KEYCHAIN" >/dev/null
security list-keychain -d user -s "$KEYCHAIN" $(security list-keychains -d user | tr -d '"')
rm -f "$CERT_P12"
echo "Imported macOS signing certificate."
