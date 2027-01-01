# Google Photos Desktop Client

A lightweight, Windows-first desktop client for browsing local media folders and a Google Photos library in one place. Built in Rust with a native GPU-accelerated UI ([GPUI](https://gpui.rs)), a local SQLite index, and native media playback.

> Google Photos Desktop Client is an independent project and is not affiliated with or endorsed by Google. Google Photos is a trademark of Google LLC.

## Platform status

| Platform | Status | What to expect |
|---|---|---|
| **Windows (x64)** | **Working / supported** | Primary platform. Portable ZIP, Inno Setup installer, built-in Media Foundation video playback, Google Photos streaming, and CLI are working. |
| **Windows (ARM64)** | Experimental | Portable ZIP is built by CI, but it has not been tested on ARM64 hardware yet. |
| **Linux (x64, arm64)** | Experimental | `.tar.gz`, `.deb`, and `.rpm` builds are provided by CI, but the platform is not yet fully tested. Built-in video playback is not available; the app uses VLC / the system default player where available. |
| **macOS (Intel, Apple Silicon)** | Experimental | `.app` ZIP and `.dmg` builds are provided by CI, but the platform is not yet fully tested. Built-in video playback is not available; the app uses VLC / the system default player where available. |

**Windows is the only fully supported platform right now. Linux and macOS builds are experimental and provided for testing.** If you want the stable experience, use the Windows x64 build.

## Features

### Library
- Index and browse local folders of photos and videos (`.jpg`, `.png`, `.webp`, `.gif`, `.heic`, `.mp4`, `.mkv`, `.ts`, `.webm`, `.mov`, and more).
- Connect one or more Google Photos accounts and browse the full library with pagination.
- Browse Google Photos albums, including a collapsible, scrollable album list.
- View modes: Justified grid (Extra Large / Large / Medium / Small), Tiles, List, Details (sortable columns), and Content view.
- Search across filenames, captions, place names, tags, and categories.
- Sort by date, name, size, duration, or resolution.
- Filter by media kind, favorites, archived, shared items, place, caption, tags, and categories.

### Media actions
- Favorite, archive, edit caption, move to trash / restore, and permanently delete Google Photos items.
- Save a single item or multiple selected items into a configurable downloads folder.
- Local folders are watched automatically with native filesystem notifications; changes trigger a debounced rescan. Manual rescans are still available in Settings.
- Local folders are reconciled on rescan; unavailable folders (for example a disconnected drive) are skipped instead of being removed from the index. File scanning runs in parallel for large libraries.

### Viewer
- Native image viewer with zoom and pan, with ICC color management (embedded Display P3 / wide-gamut profiles are converted to sRGB) and SIMD-accelerated high-quality thumbnails.
- MPC-HC-style persistent desktop video player layout: a black video stage, a full-width dark seek strip with tick marks, position marker and hover/drag time preview, a compact icon transport row (Play/Pause, Stop, Previous, Rewind, Fast-forward, Next, quality, subtitles, mute + volume slider + percent, fullscreen, explicit VLC button), and a bottom status bar showing playback state, container, resolution, quality and `position / duration`.
- Video playback:
  - Windows built-in Media Foundation backend with GPU video processing, hardware decoding when available, correct colour conversion (BT.601 / BT.709 / BT.2020, limited and full range), and HDR tone mapping.
  - Optional FFmpeg backend (CUDA/NVDEC decode + Lanczos GPU scaling when available, with an automatic software FFmpeg fallback for machines without CUDA/NVDEC) when FFmpeg is installed or downloaded from Settings; never bundled.
  - WASAPI audio output with audio-clock-driven A/V sync.
  - Full-width seek strip with a draggable position marker, buffered-range indicator, hover/drag time bubble, click and drag seeking (also while paused), and keyboard shortcuts: `Space` play/pause, `S` stop, `Left`/`Right` ±10s (`Shift` ±3s, `Ctrl` ±60s), `Home`/`End`, `Up`/`Down` volume, `M` mute, `F` fullscreen, `I` info, `C`/`B` subtitles, `Esc` back. Playback controls stay visible while loading or buffering, and the last video frame stays on screen when switching quality.
  - MPC-HC-style Stop pauses and returns to the first frame; playback pauses on the final frame at end of playback with no automatic looping, and Play (or clicking the stage) replays from the beginning on the same session.
  - External subtitles (SRT / VTT) and sidecar subtitle auto-loading.
- Google Photos video streaming:
  - On-demand DASH streaming through a local loopback proxy, with deterministic automatic or manual resolution selection.
  - **Original** quality option: streams the full-resolution original progressively from the growing download (including WebM/MKV originals via FFmpeg), instead of waiting for the whole file to download or showing a 1080p preview.
  - Seamless quality switching without losing playback position.
- VLC is only opened from the explicit VLC control/last-resort action, never automatically.

### Tags, categories, and automatic metadata
- Custom tags (multi-tag) and categories (presets or custom text) for local and Google Photos items, stored in the local SQLite database.
- Automatic tags:
  - Resolution bucket (`8K`, `4K`, `1440p`, `1080p`, `720p`, `480p`, `360p`, `240p`, `SD`).
  - Repeating filename words shared across enough library items (generic words and file noise are ignored).
- Quick tag editing from the viewer top bar (`✎ Tags`) or the `T` shortcut.

### Interface and personalisation
- Minimal default theme (flat opaque surfaces, single accent, no background effects).
- Additional themes: Midnight, macOS/iOS, Nord, with light and dark modes.
- Optional library wall background image: Bing Daily Photo (cached locally) or any custom image URL (max 16 MB, fetched on demand).
- Collapsible and scrollable sidebar sections for categories, tags, and albums.

## Credits and acknowledgements
- **[gotohp](https://github.com/xob0t/gotohp)** by xob0t — thank you! gotohp's Google Photos API, authentication, and video streaming references helped make reliable Google Photos video rendering and streaming possible in this project.
- **[FFmpeg](https://ffmpeg.org/)** — optional external GPU video backend (not affiliated with this project and not bundled with the app). See [FFmpeg dependency](#ffmpeg-dependency) below for detection/download and licensing details.
- Also thanks to the open-source libraries that power this client: Rust, GPUI, rusqlite, image, reqwest, ureq, chrono, the Windows crate, fast_image_resize, moxcms, notify, rayon, and zeroize.

## Ways to run

Windows x64 is recommended. Builds for Windows ARM64, Linux, and macOS are experimental — see [Platform status](#platform-status).

### 1. Portable
- Download the portable archive for your OS/architecture and extract it anywhere.
- Include a `portable.txt` file next to the executable (Windows and Linux release archives already include one; the macOS `.app` does not include a portable marker). The app stores its data in `<exe folder>/data` instead of the system app-data folder.
- `--portable` forces the same behaviour from the command line or a shortcut.
- No installer, registry entries, or system-wide files are required.

### 2. Setup / installer
- **Windows**: the Inno Setup installer (`google-photos-desktop-client-<version>-windows-<arch>-setup.exe`) installs to `Program Files\Google Photos Desktop Client`, adds Start Menu / optional desktop shortcuts, and offers an option to add the install folder to `PATH`.
- **Linux**: `.deb` and `.rpm` packages install the app to `/usr/lib/google-photos-desktop-client/` with launcher links in `/usr/bin/` (`gphotos-desktop`, `google-photos-desktop-client`) and a desktop entry.
- **macOS**: the `.dmg` contains `Google Photos Desktop Client.app`; drag it into `Applications`.

### 3. Command line
The same executable provides a CLI when a command is supplied (no window opens):

```text
gphotos-desktop [GLOBAL OPTIONS] [COMMAND] [OPTIONS]

Global options:
  --data-dir <PATH>   Use a custom data folder
  --portable          Store data in <exe folder>/data
  -h, --help          Show help
  -V, --version       Show version

Commands:
  gui                                   Open the graphical app (default)
  list [--local|--cloud|--all] [--videos|--photos] [--limit N] [--json]
  search <QUERY> [--local|--cloud|--all] [--limit N] [--json]
  albums [--json]
  download <MEDIA_KEY> [DEST_DIR] [--json]
  version | help
```

On Windows the executable is `GooglePhotosDesktopClient.exe`; on Linux packages `gphotos-desktop` and `google-photos-desktop-client` are launcher links to the same binary.

Examples:
```bash
gphotos-desktop list --local --limit 20
gphotos-desktop list --cloud --videos --json > videos.json
gphotos-desktop search "vacation" --all
gphotos-desktop albums --json
gphotos-desktop download <MEDIA_KEY> "D:\Backups"
gphotos-desktop --portable
```

### 4. Architectures and operating systems
| OS | Architectures | Status | Packages |
|---|---|---|---|
| Windows | x64, ARM64 | x64 working; ARM64 experimental | portable ZIP, Inno Setup installer (x64) |
| macOS | Intel (x64), Apple Silicon (arm64) | Experimental | `.app` ZIP, `.dmg` |
| Linux | x64, arm64 | Experimental | portable `.tar.gz`, `.deb`, `.rpm` |

**Platform notes**
- The built-in Media Foundation video helper (`lv-video`) is Windows-only.
- **Linux and macOS are experimental.** Builds are provided for testing, but they have not been fully verified. The library, image viewer, tags, categories, CLI, and Google Photos integration are available there in experimental form; built-in video playback is not available, so video handling relies on VLC / the system default app where available.
- Linux builds require the X11 development libraries installed in the release workflow (or the equivalent packages for your distribution).

## CI and GitHub releases
- **`.github/workflows/build.yml` — Build Windows executable:** runs the workspace tests and builds the Windows x64 portable ZIP + Inno Setup installer on pushes to `main`, pull requests, and manual dispatch. The executable, helper, ZIP, and installer are uploaded as workflow artifacts. To attach the Windows ZIP and installer to a GitHub Release, run this workflow manually with `publish_tag` set to the release tag (for example `v0.1.0`) — useful when only the Windows build is wanted.
- **`.github/workflows/release.yml` — Release builds:** builds Windows (x64/ARM64), macOS (Intel/Apple Silicon), and Linux (x64/arm64) packages. A GitHub Release is created/updated automatically when a tag starting with `v` is pushed (for example `v0.1.0`), or manually via **Actions → Release builds → Run workflow** with `publish_tag` set to the release tag. Artifacts are attached to the release; without `publish_tag` a manual run only builds downloadable workflow artifacts.
- **Dependabot** checks Cargo dependencies and GitHub Actions daily at 00:00 GMT with a 7-day cooldown for new releases; security updates are not delayed. Head branches are deleted automatically after PR merge.
- Optional signing secrets (`WINDOWS_CERT_PFX_*`, `MACOS_*`, `APPLE_*`) are passed to the packaging scripts when configured; otherwise builds are unsigned. See [SIGNING.md](SIGNING.md).
- Binaries are never committed to the repository; `/target`, `/dist`, executables, installers, archives, logs, and databases are ignored.

## Build from source
Requirements: stable Rust toolchain (edition 2024). On Windows, MSVC build tools are required.

```bash
# Windows
cargo build --release -p lv-app -p lv-video

# Tests
cargo test --workspace --release
```

Outputs:
- `GooglePhotosDesktopClient` (`GooglePhotosDesktopClient.exe` on Windows) — main application with GUI and CLI.
- `lv-video` (`lv-video.exe` on Windows) — Media Foundation playback helper; keep it in the same folder as the main executable.

### Packaging locally
```powershell
# Windows portable ZIP (+ installer when Inno Setup 6.3+ is installed)
./scripts/package-windows.ps1 -Arch x64 -Installer
./scripts/package-windows.ps1 -Arch arm64
```
```bash
# Linux (tar.gz always; .deb/.rpm when nfpm is installed)
bash scripts/package-linux.sh x64
bash scripts/package-linux.sh arm64

# macOS (.app zip and .dmg)
bash scripts/package-macos.sh x64
bash scripts/package-macos.sh arm64
```
Packaging outputs go to `dist/`.

## Project layout
| Crate | Purpose |
|---|---|
| `crates/lv-app` | GPUI desktop application, CLI, viewer, themes, settings UI |
| `crates/lv-core` | Settings, SQLite library index, media scanning, layout engine |
| `crates/lv-google` | Google Photos API clients, DASH manifest parsing, stream proxy, growing-file server |
| `crates/lv-platform` | Platform integration: Windows WASAPI/shared memory/shell helpers and macOS/Linux fallbacks |
| `crates/lv-video` | Media Foundation video decoder and frame converter (Windows) |

## Code signing (release builds)
Unsigned Windows installers trigger SmartScreen warnings, and macOS requires Developer ID signing + notarization. See [SIGNING.md](SIGNING.md) for the full guide and current options (Microsoft Store MSIX, Azure Artifact Signing, SignPath Foundation, OV/EV certificates, Apple Developer ID + notarytool, Linux package signing). The build scripts already support optional signing via CI secrets; without them artifacts are unsigned and clearly reported as such. Note: gotohp's public build workflow also produces unsigned binaries, so `gotohp` does not remove the need for signing.

## Logging and privacy
- Application and API errors are written to `<data dir>/logs/app.log` with size-based rotation (2 MB, one backup `app.log.1`). Set `LV_LOG=debug|info|warn|error` to change verbosity.
- Log messages are sanitized before being written.
- Log files are covered by `.gitignore` (`*.log`) and are never committed.

## Data and privacy
- Settings, the library index, tags/categories, background image cache, and credentials are stored only in the local app data folder:
  - Windows: `%LOCALAPPDATA%\localview`
  - macOS: `~/Library/Application Support/GooglePhotosDesktopClient`
  - Linux: `$XDG_DATA_HOME/google-photos-desktop-client` (or `~/.local/share/google-photos-desktop-client`)
  - Portable: `<exe folder>/data`
- Credential fields are encrypted at rest in `settings.json` (see [SECURITY.md](SECURITY.md)).
- No credentials, cookies, personal paths, or account data are bundled with the source code.
- Temporary streaming and original-download files are deleted when playback ends or the app closes; stale files from crashed instances are removed on next startup.
- Temporary files and downloads folders can be changed in **Settings → Storage**.

## Using Google Photos
1. Open **Settings → Accounts** and add an account.
2. Complete the embedded Google sign-in flow and paste the `oauth_token` value when prompted.
3. Credentials are stored encrypted in the local settings file.

## Contributing and security
- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening an issue or pull request. Bug report/feature request forms and a pull request template are included under `.github/`.
- Only the repository owner (configured in `.github/CODEOWNERS`) merges or closes pull requests; branch protection setup is documented in `CONTRIBUTING.md` and automated by `scripts/setup-github-protection.ps1`.
- Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## FFmpeg dependency
FFmpeg is an **optional runtime dependency** for GPU-accelerated decoding and scaling on Windows, and as an automatic software fallback for formats such as Matroska/WebM that Media Foundation cannot open. It is **not bundled** with Google Photos Desktop Client or its release packages.

- **Existing installation:** if FFmpeg is already available (`FFMPEG_PATH`, a standard install location, or `PATH`), the app uses it automatically.
- **Download from Settings:** if no FFmpeg is found, open **Settings → Playback → FFmpeg GPU backend** and click **Download FFmpeg**. The app downloads the LGPL Windows build from [FFmpeg-Builds/FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds), verifies the SHA-256 digest published by GitHub, extracts only `ffmpeg.exe` into the app data folder, and verifies that it starts. A downloaded copy can be removed from the same panel.
- **Without FFmpeg:** the Windows built-in Media Foundation GPU path remains available as the default/fallback.

FFmpeg is a separate open-source project by the FFmpeg project ([ffmpeg.org](https://ffmpeg.org/), source at [github.com/FFmpeg/FFmpeg](https://github.com/FFmpeg/FFmpeg)). The downloaded FFmpeg-Builds LGPL build is distributed under the LGPL/GPL terms of its upstream components; see the FFmpeg project and the downloaded build's license documentation. This project is not affiliated with or endorsed by the FFmpeg project.

## License
Google Photos Desktop Client is released under the **MIT + NO CLAUDE License (MITNC-1.0)** — MIT-style permissive terms for everyone except Anthropic, PBC, its affiliates, and Claude-related crawlers/training/evaluation pipelines. See [LICENSE](LICENSE) for the full text (license text from [the-shop/mitnc](https://github.com/the-shop/mitnc)).

This is a source-available license derived from MIT; it is not OSI-approved open source because it excludes a specific party.

Third-party Rust dependency licenses and notices are bundled with release packages as `THIRD_PARTY_NOTICES.md` and `THIRD_PARTY_LICENSES.txt`.
