# Code Signing Guide

Unsigned installers trigger Windows SmartScreen ("Windows protected your PC") and macOS Gatekeeper ("unidentified developer" / "damaged") warnings, and many users correctly treat them as suspicious. This document covers how to sign releases of Google Photos Desktop Client on each platform, and what was found by checking `gotohp` and current signing options.

> Prices and program rules below were checked in December 2026 and can change. This is not legal advice.

## What `gotohp` does

[xob0t/gotohp](https://github.com/xob0t/gotohp) is a great reference for the Google Photos mobile API, auth flow and video streaming pieces — **but its public release workflow builds Windows/macOS/Linux artifacts without an Authenticode/notarization step**. So copying `gotohp`'s packaging alone will produce unsigned binaries and the same SmartScreen/Gatekeeper warnings. Signing has to be added on top.

## Windows (Authenticode)

There is no way to avoid Windows warnings with a self-signed certificate for public users. Self-signed is only usable in controlled enterprise environments or local development. Options, roughly cheapest to most involved:

| Option | Cost | Notes |
|---|---|---|
| **Microsoft Store (MSIX)** | Free (Microsoft re-signs) | No SmartScreen warning for Store installs; needs an MSIX package and Store submission. |
| **Azure Artifact Signing** (formerly Trusted Signing) | ~$9.99/month (Basic, 5,000 signatures) | Microsoft's recommended non-Store route. Cloud HSM, no USB token. Organizations in US/CA/EU/UK (+ more in latest docs); individual developers currently US/Canada. Identity validation takes days–weeks; initial SmartScreen warnings may still appear while reputation builds. |
| **SignPath Foundation** | Free for qualifying OSS | Free OV-level signing for open-source projects with an OSI-approved license and public trust. **MITNC-1.0 is not OSI-approved**, so eligibility is uncertain — check before applying. |
| **OV certificate** (DigiCert, Sectigo, SSL.com, Certum, …) | ~$130–300/year | Traditional route; private key must be on a hardware token or cloud HSM, so CI signing needs the CA's cloud/HSM tooling. Reputation still builds over time. |
| **EV certificate** | ~$350–900/year | Since 2024 EV no longer skips SmartScreen reputation, so it buys little over OV for this use case. |
| **Self-signed** | Free | Only for dev/internal testing — public users still get blocked. |

### This repository's Windows signing hook

`scripts/package-windows.ps1` signs `GooglePhotosDesktopClient.exe`, `lv-video.exe` and the setup executable when a PFX is supplied (using `signtool` with SHA-256 and a DigiCert RFC 3161 timestamp):

```powershell
$env:GPDC_SIGN_PFX_BASE64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes("path\to\cert.pfx"))
$env:GPDC_SIGN_PFX_PASSWORD = "pfx-password"
./scripts/package-windows.ps1 -Arch x64 -Installer
```

Or set `GPDC_SIGN_PFX_PATH` to a `.pfx` file. Without these variables the script warns and produces unsigned artifacts. In CI these map to repository secrets `WINDOWS_CERT_PFX_BASE64` and `WINDOWS_CERT_PFX_PASSWORD` (already wired in `.github/workflows/release.yml`).

**Azure Artifact Signing alternative:** create an Artifact Signing account + certificate profile in Azure, then add an Azure CLI/Trusted Signing signing step in the workflow and call `signtool sign /dlib ... /dmdf metadata.json` on the same three files before packaging. The workflow currently has the PFX path implemented; Azure customers can replace/augment the signing step.

## macOS (Gatekeeper + notarization)

macOS is stricter than Windows:

1. Join the Apple Developer Program (~$99/year) to get a **Developer ID Application** certificate.
2. Sign the app and helper with hardened runtime:
   ```bash
   codesign --force --options runtime --timestamp --sign "Developer ID Application: …" \
     "Google Photos Desktop Client.app/Contents/MacOS/lv-video" 2>/dev/null || true
   codesign --force --options runtime --timestamp --sign "Developer ID Application: …" \
     "Google Photos Desktop Client.app/Contents/MacOS/GooglePhotosDesktopClient"
   codesign --force --options runtime --timestamp --sign "Developer ID Application: …" \
     "Google Photos Desktop Client.app"
   ```
3. Notarize with `xcrun notarytool submit … --wait`, then `xcrun stapler staple` the app/dmg.
4. Without signing + notarization, macOS shows warnings or refuses to launch the app. Ad-hoc signing is not enough for public distribution.

`scripts/import-macos-cert.sh` imports a base64 `.p12` Developer ID certificate into a temporary keychain in CI; `scripts/package-macos.sh` automatically signs, hardcodes hardened runtime, creates the zip/dmg, and notarizes/staples when credentials are present. Secrets used by the workflow:

- `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`
- `MACOS_SIGN_IDENTITY` (e.g. `Developer ID Application: Your Name (TEAMID)`)
- `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD`

Without them the scripts build unsigned artifacts and print a clear warning.

## Linux

Linux desktops generally do not show "unsigned app" malware warnings like Windows/macOS, but package trust matters:

- Distributing `.deb`/`.rpm` through a signed repository (APT/YUM/DNF with GPG keys) gives automatic verification.
- For standalone packages, sign with `debsigs`/`rpmsign` and publish `SHA256SUMS` plus a detached GPG signature (`gpg --detach-sign`). `package-linux.sh` writes `SHA256SUMS-linux-<arch>.txt`; signing is currently a manual step (there is no GPG/debsigs/rpmsign hook in CI).
- Flatpak/Snap/AppImage are optional additional channels with their own signing (e.g. AppImage GPG signature).

## Credentials hygiene

Never commit certificates, private keys, or passwords. `.gitignore` ignores `*.pfx`, `*.p12`, `*.pem`, `*.key`, `*.cer`, `*.crt`, `*.gpg`, `*.asc`, `/secrets/`, `/certs/`. Store signing material only in GitHub Actions secrets or an HSM.

## References

- Microsoft Learn — [Code signing options for Windows app developers](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options)
- Microsoft — [Azure Artifact Signing](https://azure.microsoft.com/en-us/products/artifact-signing)
- SignPath Foundation — [Free Code Signing for Open Source software](https://signpath.org/)
- Apple — Notarizing macOS software before distribution (`xcrun notarytool`)
- [xob0t/gotohp](https://github.com/xob0t/gotohp) — reference implementation for Google Photos auth/streaming
