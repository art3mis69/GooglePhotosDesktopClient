# Security Policy

Google Photos Desktop Client is an independent, unofficial project and is not
affiliated with or endorsed by Google. Security issues in Google's own services
should be reported to Google through its vulnerability disclosure channels.

## Supported versions

Security fixes are made on the latest release and the `main` branch.

## Reporting a vulnerability

Please do **not** open a public issue for security vulnerabilities.

1. Use GitHub's private vulnerability reporting on the repository's
   **Security** tab (**Report a vulnerability**). The repository owner must
   enable private vulnerability reporting in **Settings → Code security** once.
2. If private reporting is unavailable, contact the repository owner privately
   through their GitHub profile.

Please include:

- a short description of the issue and its impact,
- affected version, operating system, and architecture,
- minimal reproduction steps or a proof of concept.

## Sensitive data

Do not include any of the following in a report, issue, PR, or screenshot:

- `settings.json` or `gp_auth_data.txt` contents,
- OAuth/access/refresh tokens, cookies, `Authorization` headers, or signed URLs,
- e-mail addresses, Google account IDs, device IDs, or media keys,
- personal file paths or private library details.

Logs written by the app (`<data dir>/logs/app.log`) are sanitized before they
are written, but review any excerpt before sharing it.

## Credential storage

Account identifiers and credentials (including Google Photos auth tokens) are
encrypted at rest in `settings.json` using ChaCha20-Poly1305. The encryption
key is kept in `<data dir>/credentials.key`:

- **Windows:** the key file is protected with per-user Windows DPAPI, so copying
  the app data folder to another user or machine does not reveal credentials.
- **Linux/macOS (experimental builds):** the key file is owner-only (`0600`).
  This protects settings files and backups from casual exposure, but anyone
  with full access to the same OS user account and both files can decrypt them.

The app data directory is restricted to the owner (`0700`) and settings,
database, log, and temporary files to owner-only permissions (`0600`) on Unix.
On Windows these files rely on the user-profile ACL. Legacy plaintext settings
are migrated to encrypted storage automatically on load.

Use a protected OS account, and do not share, sync, or upload the app data
folder or a portable-mode `data` folder to untrusted storage or shared
computers.

## Scope

In scope: the application code, CLI, local streaming proxy, packaging scripts,
and release workflows in this repository. Out of scope: vulnerabilities in
Google Photos or other third-party services, and issues requiring a compromised
local machine or stolen credentials that are not caused by this app.
