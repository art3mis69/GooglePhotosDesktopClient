# Contributing to Google Photos Desktop Client

Thanks for your interest in improving Google Photos Desktop Client!

## Issues and pull requests

- Use the issue templates for **Bug report** and **Feature request**.
- Use the pull request template and fill in the testing and checklist sections.
- Keep changes focused and explain the motivation and user-visible behavior.
- Never post or commit secrets or private data: `settings.json`, `gp_auth_data.txt`, OAuth tokens, cookies, e-mails, signed URLs, personal file paths, or private library contents. Review logs/screenshots before attaching them.
- Do not commit build artifacts or binaries (`target/`, `dist/`, `*.exe`, installers, archives, logs, databases).

## Maintainer policy: only the owner merges or closes pull requests

This repository uses a single-maintainer model. The repository owner listed in
`.github/CODEOWNERS` is the only person who should be able to merge or close
pull requests from others.

What is configured in the repository:

- **`.github/CODEOWNERS`** assigns every file to the owner (`@art3mis69`).
- **Ruleset on `main`** (`.github/rulesets/protect-main.json`): direct pushes
  to `main` are blocked for everyone (empty bypass list), changes must go
  through a pull request, the `Test workspace` and
  `Build Windows x64 portable + installer` checks must pass, review
  conversations must be resolved, and force pushes/deletions are blocked.
  Requested approvals are `0` because this is a solo-maintainer repository —
  unlike classic branch protection, GitHub does not let the owner approve their
  own PRs, so requiring approvals would deadlock merges. The owner still cannot
  bypass checks or push directly.
- **Auto-delete head branches**: enabled, so Dependabot and contributor
  branches are deleted automatically after pull request merge.

Apply/update the ruleset and repository settings once from the owner's machine
(requires the [GitHub CLI](https://cli.github.com/) and admin access):

```powershell
./scripts/setup-github-protection.ps1 -Owner art3mis69
```

The same ruleset can be imported manually from
`.github/rulesets/protect-main.json` under **Settings → Rules → New ruleset →
Import a ruleset**, and auto-delete can be enabled under
**Settings → General → Pull Requests → Automatically delete head branches**.

Important GitHub permission notes:

- Only give other people **read** access. Anyone with **write** access can
  merge or close other people's pull requests (triage can manage/close
  issues/PRs but cannot merge); no repository file or workflow can prevent
  that. The setup script warns if it finds collaborators with write access.
- PR authors can close their own PRs, and GitHub does not allow disabling
  that. External contributors are not given write access, so they cannot close
  anyone else's PR.
- When a PR is opened by a non-owner, CODEOWNERS automatically requests the
  owner's review; the owner can then merge or close it.

## Development

Requirements: stable Rust (edition 2024). On Windows, MSVC build tools are required.

```bash
# Build
cargo build --release -p lv-app -p lv-video

# Tests
cargo test --workspace --release
```

Platform notes:

- `lv-video` uses Windows Media Foundation and is Windows-only; macOS/Linux
  builds still compile it as a stub for build compatibility.
- Linux builds need the X11/Wayland/fontconfig/OpenSSL development libraries
  installed in `.github/workflows/release.yml`.
- See [SIGNING.md](SIGNING.md) for release/signing details.

## Privacy and logging

- All application/API logging goes through `lv-log`, which sanitizes messages
  before writing. Do not add raw request/response bodies, headers, URLs,
  tokens, e-mails, or absolute paths to logs.
- Log files live in `<data dir>/logs/` and are ignored by Git.
- Changes to `lv-log` redaction rules must include unit tests with fake data.

## Security

Please report security issues privately as described in [SECURITY.md](SECURITY.md)
— do not open a public issue with sensitive details.
