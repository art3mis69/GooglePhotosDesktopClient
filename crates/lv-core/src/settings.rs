use crate::credentials;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// One connected Google account.
///
/// `auth_data` is the full credential string expected by the mobile client
/// (`Email=...\nandroidId=...\nToken=...`) or the marker `cookies:<path>` for
/// the legacy browser-cookie client. It is a secret: never display or log it.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct GoogleAccount {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub auth_data: String,
}

impl GoogleAccount {
    pub fn new(email: impl Into<String>, auth_data: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            auth_data: auth_data.into(),
        }
    }
}

impl std::fmt::Debug for GoogleAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAccount")
            .field("email", &"<redacted>")
            .field("auth_data", &"<redacted>")
            .finish()
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Extract the account email from a mobile credential / auth response blob.
/// Looks for `Email=...` / `email=...` lines (also `&`-separated).
pub fn email_from_auth_data(auth_data: &str) -> Option<String> {
    for part in auth_data.split(['\n', '\r', '&']) {
        let trimmed = part.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("email") {
            let value = percent_decode(value.trim());
            if value.contains('@')
                && value.len() <= 254
                && !value.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Some(value);
            }
        }
    }
    None
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub folders: Vec<PathBuf>,

    // Google Photos — web API (cookie-based), legacy single-account fields.
    // Migrated into `google_accounts` on load and then cleared.
    #[serde(default)]
    pub google_cookies_path: String,

    // Google Photos — mobile API credential, legacy single-account field.
    // Migrated into `google_accounts` on load and then cleared.
    #[serde(default)]
    pub google_auth_data: String,

    /// Connected Google accounts (multi-account).
    #[serde(default)]
    pub google_accounts: Vec<GoogleAccount>,

    /// Email of the currently active Google account (empty if none).
    #[serde(default)]
    pub active_google_account: String,

    /// Library view mode key (xl / large / medium / small / list / details /
    /// tiles / content). Empty defaults to "medium".
    #[serde(default)]
    pub view_mode: String,

    /// Appearance mode: "system" (follow OS, default), "light" or "dark".
    #[serde(default)]
    pub theme_mode: String,

    /// Colour theme family: "midnight" (default), "liquid_glass", "macos", "nord".
    #[serde(default)]
    pub theme_name: String,

    /// Preferred video quality: "auto" (default), "original" (full-resolution
    /// download) or a streaming height such as "1080", "720", "480", "360",
    /// "240".
    #[serde(default)]
    pub video_quality: String,

    /// Use GPU hardware video decoding/scaling when available. Uses FFmpeg's
    /// hardware decoder when installed, otherwise Media Foundation's GPU video
    /// processor. Disable to force the software Media Foundation path.
    #[serde(default = "default_true")]
    pub video_gpu_acceleration: bool,

    /// Recent search queries, newest first (shown when the search box is
    /// focused). Cleared from Settings -> Library.
    #[serde(default)]
    pub search_history: Vec<String>,

    /// Optional custom folder for temporary files (streaming buffers and
    /// original downloads). Empty = the system temp directory.
    #[serde(default)]
    pub temp_dir: String,

    /// Optional custom folder for "Save to Downloads". Empty = the OS
    /// Downloads folder.
    #[serde(default)]
    pub downloads_dir: String,

    /// Wall background image source: empty = solid theme background,
    /// "bing-daily" = Bing's daily photo, or an http(s) image URL. The
    /// downloaded image is cached in the app data folder.
    #[serde(default = "default_background_source")]
    pub background_url: String,

    /// True when one or more stored credentials could not be decrypted on load.
    /// Not persisted; the ciphertext is kept intact so a later save preserves it.
    #[serde(skip)]
    pub credential_decrypt_failed: bool,

    /// Preserve unknown settings written by other versions/tools
    /// (e.g. `gotohp_path`, `delete_after_upload`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl std::fmt::Debug for AppSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path_state = |value: &str| {
            if value.trim().is_empty() {
                "<default>"
            } else {
                "<redacted>"
            }
        };
        let background_state = if self.background_url.trim().is_empty() {
            "<none>"
        } else if self.background_url.eq_ignore_ascii_case("bing-daily") {
            "bing-daily"
        } else {
            "<redacted>"
        };
        f.debug_struct("AppSettings")
            .field("folder_count", &self.folders.len())
            .field("google_accounts", &self.google_accounts)
            .field("active_google_account", &"<redacted>")
            .field("google_auth_data", &"<redacted>")
            .field("view_mode", &self.view_mode)
            .field("theme_mode", &self.theme_mode)
            .field("theme_name", &self.theme_name)
            .field("video_quality", &self.video_quality)
            .field("video_gpu_acceleration", &self.video_gpu_acceleration)
            .field("search_history_count", &self.search_history.len())
            .field("temp_dir", &path_state(&self.temp_dir))
            .field("downloads_dir", &path_state(&self.downloads_dir))
            .field("background_url", &background_state)
            .field("credential_decrypt_failed", &self.credential_decrypt_failed)
            .finish()
    }
}

fn default_background_source() -> String {
    "bing-daily".to_string()
}

fn default_true() -> bool {
    true
}

/// Comparison key for folder-root overlap checks. Canonicalizing resolves
/// symlinks/case when the path exists; otherwise fall back to the raw path.
fn folder_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            google_cookies_path: String::new(),
            google_auth_data: String::new(),
            google_accounts: Vec::new(),
            active_google_account: String::new(),
            view_mode: String::new(),
            theme_mode: String::new(),
            theme_name: String::new(),
            video_quality: String::new(),
            video_gpu_acceleration: true,
            search_history: Vec::new(),
            temp_dir: String::new(),
            downloads_dir: String::new(),
            background_url: default_background_source(),
            credential_decrypt_failed: false,
            extra: Map::new(),
        }
    }
}

impl AppSettings {
    /// Force the app data folder for this process (used by `--data-dir` and
    /// `--portable`). Can only be set once, before any settings are loaded.
    pub fn set_data_dir_override(dir: PathBuf) {
        let _ = DATA_DIR_OVERRIDE.set(dir);
    }

    /// Resolve the folder that stores settings, the library database, tags,
    /// and caches.
    ///
    /// Priority:
    /// 1. `--data-dir` / `--portable` override set by the binary
    /// 2. `LV_DATA_DIR` environment variable
    /// 3. Portable mode: `<exe folder>/portable.txt` (or `portable`) exists →
    ///    `<exe folder>/data`
    /// 4. OS default app-data folder
    pub fn default_data_dir() -> PathBuf {
        if let Some(dir) = DATA_DIR_OVERRIDE.get() {
            return dir.clone();
        }
        if let Some(dir) = std::env::var_os("LV_DATA_DIR") {
            let path = PathBuf::from(dir);
            if !path.as_os_str().is_empty() {
                return path;
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
            && (dir.join("portable.txt").is_file() || dir.join("portable").is_file())
        {
            return dir.join("data");
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(app_data) = std::env::var_os("LOCALAPPDATA") {
                // Kept as "localview" for backwards compatibility with
                // existing installations.
                return PathBuf::from(app_data).join("localview");
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(home) = std::env::var_os("HOME") {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("GooglePhotosDesktopClient");
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
                let xdg = PathBuf::from(xdg);
                if !xdg.as_os_str().is_empty() {
                    return xdg.join("google-photos-desktop-client");
                }
            }
            if let Some(home) = std::env::var_os("HOME") {
                return PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("google-photos-desktop-client");
            }
        }
        if let Some(app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(app_data).join("localview");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("localview");
        }
        PathBuf::from(".localview")
    }

    pub fn settings_path(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    pub fn db_path(data_dir: &Path) -> PathBuf {
        data_dir.join("library.sqlite")
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = Self::settings_path(data_dir);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                lv_log::error("settings", &format!("failed to read settings file: {e}"));
                return Self::default();
            }
        };
        let mut settings: Self = match serde_json::from_slice(&bytes) {
            Ok(s) => s,
            Err(e) => {
                lv_log::error(
                    "settings",
                    &format!("settings file is corrupt; preserving it and using defaults: {e}"),
                );
                let backup = data_dir.join("settings.json.corrupt");
                let _ = write_atomic(&backup, &bytes);
                return Self::default();
            }
        };
        let mut needs_migration = settings.has_plaintext_credentials()
            || !settings.google_auth_data.trim().is_empty()
            || !settings.google_cookies_path.trim().is_empty();
        settings.decrypt_credentials(data_dir);
        settings.migrate();
        if settings.normalize_folders() {
            needs_migration = true;
        }
        if needs_migration {
            // Persist the encrypted/migrated form immediately so legacy
            // plaintext credentials do not remain on disk.
            if let Err(e) = settings.save(data_dir) {
                lv_log::error(
                    "settings",
                    &format!("failed to persist migrated settings: {e}"),
                );
            }
        }
        settings
    }

    fn has_plaintext_credentials(&self) -> bool {
        self.google_accounts.iter().any(|a| {
            (!a.email.is_empty() && !credentials::is_encrypted(&a.email))
                || (!a.auth_data.is_empty() && !credentials::is_encrypted(&a.auth_data))
        }) || (!self.active_google_account.is_empty()
            && !credentials::is_encrypted(&self.active_google_account))
            || (!self.google_auth_data.trim().is_empty()
                && !credentials::is_encrypted(&self.google_auth_data))
    }

    fn decrypt_field(data_dir: &Path, value: &mut String) -> bool {
        if value.is_empty() || !credentials::is_encrypted(value) {
            return false;
        }
        // On failure keep the encrypted value intact: a later save must not
        // overwrite it with an empty string or double-encrypt it.
        match credentials::decrypt(data_dir, value) {
            Ok(plain) => {
                *value = plain;
                false
            }
            Err(e) => {
                lv_log::warn(
                    "settings",
                    &format!("could not decrypt stored account credential: {e}"),
                );
                true
            }
        }
    }

    fn decrypt_credentials(&mut self, data_dir: &Path) {
        let mut failed = false;
        for account in &mut self.google_accounts {
            failed |= Self::decrypt_field(data_dir, &mut account.email);
            failed |= Self::decrypt_field(data_dir, &mut account.auth_data);
        }
        failed |= Self::decrypt_field(data_dir, &mut self.active_google_account);
        failed |= Self::decrypt_field(data_dir, &mut self.google_auth_data);
        self.credential_decrypt_failed = failed;
    }

    fn encrypt_field(data_dir: &Path, value: &mut String) -> Result<()> {
        if value.is_empty() || credentials::is_encrypted(value) {
            return Ok(());
        }
        *value = credentials::encrypt(data_dir, value)?;
        Ok(())
    }

    fn encrypted_copy(&self, data_dir: &Path) -> Result<Self> {
        let mut copy = self.clone();
        for account in &mut copy.google_accounts {
            Self::encrypt_field(data_dir, &mut account.email)?;
            Self::encrypt_field(data_dir, &mut account.auth_data)?;
        }
        Self::encrypt_field(data_dir, &mut copy.active_google_account)?;
        Self::encrypt_field(data_dir, &mut copy.google_auth_data)?;
        Ok(copy)
    }

    /// Migrate legacy single-account fields into `google_accounts`.
    pub fn migrate(&mut self) {
        let legacy_auth = self.google_auth_data.trim().to_string();
        if !legacy_auth.is_empty() {
            if !self
                .google_accounts
                .iter()
                .any(|a| a.auth_data == legacy_auth)
            {
                let email = email_from_auth_data(&legacy_auth)
                    .unwrap_or_else(|| "Google Photos".to_string());
                if !self
                    .google_accounts
                    .iter()
                    .any(|a| a.email.eq_ignore_ascii_case(&email))
                {
                    self.google_accounts
                        .push(GoogleAccount::new(email, legacy_auth));
                }
            }
            self.google_auth_data.clear();
        }

        let cookies = self.google_cookies_path.trim().to_string();
        if !cookies.is_empty() {
            let marker = format!("cookies:{cookies}");
            if !self.google_accounts.iter().any(|a| a.auth_data == marker) {
                let email = "Browser cookies".to_string();
                if let Some(existing) = self
                    .google_accounts
                    .iter_mut()
                    .find(|a| a.email.eq_ignore_ascii_case(&email))
                {
                    existing.auth_data = marker;
                } else {
                    self.google_accounts.push(GoogleAccount::new(email, marker));
                }
            }
            self.google_cookies_path.clear();
        }

        if self.google_accounts.is_empty() {
            self.active_google_account.clear();
        } else if !self
            .google_accounts
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(&self.active_google_account))
        {
            self.active_google_account = self.google_accounts[0].email.clone();
        }
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("failed to create {}", data_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = Self::settings_path(data_dir);
        let encrypted = self.encrypted_copy(data_dir)?;
        let json = serde_json::to_string_pretty(&encrypted)?;
        write_atomic(&path, json.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    pub fn add_folder(&mut self, folder: PathBuf) -> bool {
        let new_key = folder_key(&folder);
        // Reject folders already covered by an existing root (including
        // nested duplicates) so scans never overlap and fight over ownership.
        if self
            .folders
            .iter()
            .any(|f| new_key.starts_with(folder_key(f)))
        {
            return false;
        }
        // If the new root contains existing child roots, the parent covers
        // them; drop the nested entries to keep folder roots disjoint.
        self.folders
            .retain(|f| !folder_key(f).starts_with(&new_key));
        self.folders.push(folder);
        true
    }

    /// Collapse overlapping folder roots, keeping the broadest root. Returns
    /// true when the list changed.
    fn normalize_folders(&mut self) -> bool {
        let original = self.folders.clone();
        let mut normalized: Vec<PathBuf> = Vec::new();
        for folder in original.iter().cloned() {
            let key = folder_key(&folder);
            if normalized.iter().any(|f| key.starts_with(folder_key(f))) {
                continue;
            }
            normalized.retain(|f| !folder_key(f).starts_with(&key));
            normalized.push(folder);
        }
        let changed = normalized != self.folders;
        self.folders = normalized;
        changed
    }

    /// Add a Google account or update the credential of an existing one
    /// (matched case-insensitively by email).
    pub fn add_google_account(&mut self, email: &str, auth_data: &str) {
        let email = email.trim();
        let auth_data = auth_data.trim();
        if let Some(existing) = self
            .google_accounts
            .iter_mut()
            .find(|a| a.email.eq_ignore_ascii_case(email))
        {
            existing.auth_data = auth_data.to_string();
        } else {
            self.google_accounts
                .push(GoogleAccount::new(email, auth_data));
        }
    }

    /// Remove the account with the given email, returning true if it existed.
    pub fn remove_google_account(&mut self, email: &str) -> bool {
        let before = self.google_accounts.len();
        self.google_accounts
            .retain(|a| !a.email.eq_ignore_ascii_case(email));
        let removed = self.google_accounts.len() != before;
        if removed {
            if let Some(first) = self.google_accounts.first() {
                if self.active_google_account.eq_ignore_ascii_case(email) {
                    self.active_google_account = first.email.clone();
                }
            } else {
                self.active_google_account.clear();
            }
        }
        removed
    }

    /// Mark an account as active. Returns false if no such account exists.
    pub fn set_active_google_account(&mut self, email: &str) -> bool {
        if let Some(acc) = self
            .google_accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(email))
        {
            self.active_google_account = acc.email.clone();
            true
        } else {
            false
        }
    }

    pub fn active_account(&self) -> Option<&GoogleAccount> {
        self.google_accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(&self.active_google_account))
            .or_else(|| self.google_accounts.first())
    }

    pub fn account(&self, email: &str) -> Option<&GoogleAccount> {
        self.google_accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(email))
    }

    pub fn has_google_cookies(&self) -> bool {
        !self.google_cookies_path.trim().is_empty()
            || self
                .google_accounts
                .iter()
                .any(|a| a.auth_data.starts_with("cookies:"))
    }

    pub fn has_google_auth_data(&self) -> bool {
        !self.google_auth_data.trim().is_empty() || !self.google_accounts.is_empty()
    }

    pub fn has_any_google_source(&self) -> bool {
        self.has_google_cookies() || self.has_google_auth_data()
    }

    /// Effective temporary-files folder: the configured custom folder, or the
    /// system temp directory when unset.
    pub fn resolved_temp_dir(&self) -> PathBuf {
        let configured = self.temp_dir.trim();
        if configured.is_empty() {
            std::env::temp_dir()
        } else {
            PathBuf::from(configured)
        }
    }

    /// Default OS Downloads folder (fallback: temp directory).
    pub fn default_downloads_dir() -> PathBuf {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let dir = PathBuf::from(profile).join("Downloads");
            if dir.is_dir() {
                return dir;
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("Downloads");
            if dir.is_dir() {
                return dir;
            }
        }
        std::env::temp_dir()
    }

    /// Effective downloads folder: the configured custom folder, or the OS
    /// Downloads folder when unset.
    pub fn resolved_downloads_dir(&self) -> PathBuf {
        let configured = self.downloads_dir.trim();
        if configured.is_empty() {
            Self::default_downloads_dir()
        } else {
            PathBuf::from(configured)
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(".{file_name}.{}.{}.tmp", std::process::id(), nonce));
    let result = (|| -> Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.flush()
            .with_context(|| format!("failed to flush {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", tmp.display()))?;
        drop(file);

        #[cfg(unix)]
        {
            std::fs::rename(&tmp, path)
                .with_context(|| format!("failed to replace {}", path.display()))?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };
            use windows::core::PCWSTR;
            let from: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe {
                MoveFileExW(
                    PCWSTR(from.as_ptr()),
                    PCWSTR(to.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
                .map_err(|e| anyhow::anyhow!("failed to replace settings file: {e}"))?;
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_parsed_from_credential() {
        let cred = "Email=alice@example.com\nandroidId=abc\nToken=aas_et/xyz";
        assert_eq!(
            email_from_auth_data(cred).as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(
            email_from_auth_data("androidId=abc&token=x&email=bob@example.org").as_deref(),
            Some("bob@example.org")
        );
        assert_eq!(email_from_auth_data("Token=aas_et/xyz"), None);
        assert_eq!(email_from_auth_data(""), None);
    }

    #[test]
    fn legacy_fields_migrate_into_accounts() {
        let mut s = AppSettings {
            google_auth_data: "Email=alice@example.com\nToken=aas_et/abc".into(),
            google_cookies_path: r"C:\tmp\cookies.txt".into(),
            ..Default::default()
        };
        s.migrate();
        assert_eq!(s.google_accounts.len(), 2);
        assert_eq!(s.google_accounts[0].email, "alice@example.com");
        assert_eq!(s.google_accounts[1].email, "Browser cookies");
        assert!(s.google_accounts[1].auth_data.starts_with("cookies:"));
        assert!(s.google_auth_data.is_empty());
        assert!(s.google_cookies_path.is_empty());
        assert_eq!(s.active_google_account, "alice@example.com");
        // A second migration is a no-op.
        s.migrate();
        assert_eq!(s.google_accounts.len(), 2);
    }

    #[test]
    fn add_switch_and_remove_accounts() {
        let mut s = AppSettings::default();
        s.add_google_account("alice@example.com", "cred-a");
        s.add_google_account("bob@example.com", "cred-b");
        assert_eq!(s.google_accounts.len(), 2);
        assert!(s.set_active_google_account("BOB@example.com"));
        assert_eq!(s.active_google_account, "bob@example.com");
        assert_eq!(s.active_account().unwrap().email, "bob@example.com");
        // Updating an existing account keeps one entry.
        s.add_google_account("alice@example.com", "cred-a2");
        assert_eq!(s.google_accounts.len(), 2);
        assert_eq!(s.google_accounts[0].auth_data, "cred-a2");
        assert!(s.remove_google_account("bob@example.com"));
        assert_eq!(s.active_google_account, "alice@example.com");
        assert!(!s.remove_google_account("nobody@example.com"));
        assert!(s.remove_google_account("alice@example.com"));
        assert!(s.active_google_account.is_empty());
        assert!(s.active_account().is_none());
    }

    #[test]
    fn credentials_are_encrypted_at_rest_and_decrypted_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AppSettings::default();
        s.add_google_account(
            "alice@example.com",
            "Email=alice@example.com\nandroidId=abc\nToken=SUPERSECRET-TOKEN",
        );
        s.active_google_account = "alice@example.com".into();
        s.save(dir.path()).unwrap();

        let on_disk = std::fs::read_to_string(AppSettings::settings_path(dir.path())).unwrap();
        assert!(
            !on_disk.contains("SUPERSECRET-TOKEN"),
            "token leaked: {on_disk}"
        );
        assert!(
            !on_disk.contains("alice@example.com"),
            "email leaked: {on_disk}"
        );
        assert!(on_disk.contains("enc:v1:"));
        assert!(dir.path().join("credentials.key").exists());

        let loaded = AppSettings::load(dir.path());
        assert_eq!(loaded.google_accounts.len(), 1);
        assert_eq!(loaded.google_accounts[0].email, "alice@example.com");
        assert!(
            loaded.google_accounts[0]
                .auth_data
                .contains("SUPERSECRET-TOKEN")
        );
        assert_eq!(loaded.active_google_account, "alice@example.com");
    }

    #[test]
    fn legacy_plaintext_settings_are_migrated_and_encrypted_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let plaintext = serde_json::json!({
            "google_accounts": [{
                "email": "alice@example.com",
                "auth_data": "Email=alice@example.com\nToken=OLD-PLAINTEXT-SECRET"
            }],
            "active_google_account": "alice@example.com"
        });
        std::fs::write(
            AppSettings::settings_path(dir.path()),
            serde_json::to_string_pretty(&plaintext).unwrap(),
        )
        .unwrap();

        let loaded = AppSettings::load(dir.path());
        assert!(
            loaded.google_accounts[0]
                .auth_data
                .contains("OLD-PLAINTEXT-SECRET")
        );
        let on_disk = std::fs::read_to_string(AppSettings::settings_path(dir.path())).unwrap();
        assert!(!on_disk.contains("OLD-PLAINTEXT-SECRET"));
        assert!(!on_disk.contains("alice@example.com"));
        // Loading the migrated file again still yields usable plaintext in memory.
        let reloaded = AppSettings::load(dir.path());
        assert!(
            reloaded.google_accounts[0]
                .auth_data
                .contains("OLD-PLAINTEXT-SECRET")
        );
        assert_eq!(reloaded.google_accounts[0].email, "alice@example.com");
    }

    #[test]
    fn unknown_keys_survive_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{
            "folders": [],
            "gotohp_path": "C:\\gotohp.exe",
            "delete_after_upload": true
        }"#;
        std::fs::write(AppSettings::settings_path(dir.path()), json).unwrap();
        let mut s = AppSettings::load(dir.path());
        assert_eq!(
            s.extra.get("gotohp_path").and_then(|v| v.as_str()),
            Some(r"C:\gotohp.exe")
        );
        s.add_google_account("alice@example.com", "cred");
        s.save(dir.path()).unwrap();
        let saved = std::fs::read_to_string(AppSettings::settings_path(dir.path())).unwrap();
        let value: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(value["gotohp_path"], r"C:\gotohp.exe");
        assert_eq!(value["delete_after_upload"], true);
        // Account identifiers and credentials are encrypted in the file.
        assert!(!saved.contains("alice@example.com"));
        assert!(
            value["google_accounts"][0]["email"]
                .as_str()
                .unwrap()
                .starts_with("enc:v1:")
        );
        let reloaded = AppSettings::load(dir.path());
        assert_eq!(reloaded.google_accounts.len(), 1);
        assert_eq!(reloaded.active_google_account, "alice@example.com");
        assert_eq!(reloaded.google_accounts[0].email, "alice@example.com");
    }

    #[test]
    fn background_source_defaults_to_bing_and_clear_persists() {
        let dir = tempfile::tempdir().unwrap();
        // Older settings files have no background_url field.
        std::fs::write(AppSettings::settings_path(dir.path()), r#"{"folders":[]}"#).unwrap();
        let mut s = AppSettings::load(dir.path());
        assert_eq!(s.background_url, "bing-daily");
        // Explicitly clearing it (string background) must survive reload.
        s.background_url.clear();
        s.save(dir.path()).unwrap();
        let reloaded = AppSettings::load(dir.path());
        assert_eq!(reloaded.background_url, "");
        // A custom URL round-trips too.
        let mut custom = reloaded;
        custom.background_url = "https://example.com/wall.jpg".into();
        custom.save(dir.path()).unwrap();
        assert_eq!(
            AppSettings::load(dir.path()).background_url,
            "https://example.com/wall.jpg"
        );
    }

    #[test]
    fn decrypt_failure_is_reported_and_ciphertext_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AppSettings::default();
        s.add_google_account("alice@example.com", "secret-token");
        s.save(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("credentials.key")).unwrap();
        let loaded = AppSettings::load(dir.path());
        assert!(loaded.credential_decrypt_failed);
        assert!(loaded.google_accounts[0].email.starts_with("enc:v1:"));
        assert!(loaded.google_accounts[0].auth_data.starts_with("enc:v1:"));
    }

    #[test]
    fn folder_roots_stay_disjoint() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("pics");
        let child = parent.join("sub");
        std::fs::create_dir_all(&child).unwrap();

        let mut s = AppSettings::default();
        assert!(s.add_folder(parent.clone()));
        assert!(!s.add_folder(parent.clone()));
        assert!(
            !s.add_folder(child.clone()),
            "nested child must be rejected"
        );

        let mut s2 = AppSettings::default();
        assert!(s2.add_folder(child.clone()));
        assert!(s2.add_folder(parent.clone()));
        assert_eq!(s2.folders, vec![parent]);
    }

    #[test]
    fn custom_storage_paths_and_quality_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AppSettings::default();
        assert_eq!(s.background_url, "bing-daily");
        assert!(s.temp_dir.is_empty());
        assert!(s.downloads_dir.is_empty());
        assert_eq!(s.resolved_temp_dir(), std::env::temp_dir());
        assert_eq!(
            s.resolved_downloads_dir(),
            AppSettings::default_downloads_dir()
        );

        s.video_quality = "original".into();
        assert!(s.video_gpu_acceleration);
        s.video_gpu_acceleration = false;
        s.search_history = vec!["beach".into(), "2024".into()];
        s.temp_dir = r"D:\LocalView\Temp".into();
        s.downloads_dir = r"D:\LocalView\Downloads".into();
        s.save(dir.path()).unwrap();
        let reloaded = AppSettings::load(dir.path());
        assert_eq!(reloaded.video_quality, "original");
        assert!(!reloaded.video_gpu_acceleration);
        assert_eq!(reloaded.search_history, vec!["beach", "2024"]);
        assert_eq!(reloaded.temp_dir, r"D:\LocalView\Temp");
        assert_eq!(reloaded.downloads_dir, r"D:\LocalView\Downloads");
        assert_eq!(
            reloaded.resolved_temp_dir(),
            PathBuf::from(r"D:\LocalView\Temp")
        );
        assert_eq!(
            reloaded.resolved_downloads_dir(),
            PathBuf::from(r"D:\LocalView\Downloads")
        );
    }
}
