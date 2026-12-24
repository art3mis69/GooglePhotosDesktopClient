//! Lightweight, privacy-safe logger for Google Photos Desktop Client.
//!
//! Logs are written to `<data dir>/logs/app.log` with simple size rotation
//! (2 MB × 2 files). Every message is passed through [`sanitize`] before it
//! reaches the file so tokens, cookies, credentials, account identifiers,
//! personal paths, signed URLs, media keys and similar private data are
//! masked.
//!
//! Level is controlled by `LV_LOG` (`debug`, `info`, `warn`, `error`, `off`);
//! default is `info`. Only notable lifecycle/API/app errors are logged — there
//! is no per-frame or per-request noise.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MESSAGE_CHARS: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
    Off = 4,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
            Level::Off => "OFF",
        }
    }
}

struct Logger {
    file: Option<File>,
    path: PathBuf,
    size: u64,
    level: Level,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

fn parse_level() -> Level {
    match std::env::var("LV_LOG")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "debug" => Level::Debug,
        "warn" | "warning" => Level::Warn,
        "error" => Level::Error,
        "off" | "none" => Level::Off,
        _ => Level::Info,
    }
}

fn open_log_file(path: &Path) -> Option<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .ok()?;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        Some(file)
    }
    #[cfg(not(unix))]
    {
        OpenOptions::new().create(true).append(true).open(path).ok()
    }
}

/// Initialise the logger in `log_dir` (usually `<data dir>/logs`). Safe to call
/// more than once; later calls are ignored.
pub fn init(log_dir: &Path) {
    let log_dir = log_dir.to_path_buf();
    let level = parse_level();
    let path = log_dir.join("app.log");
    let _ = std::fs::create_dir_all(&log_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&log_dir, std::fs::Permissions::from_mode(0o700));
    }
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let file = open_log_file(&path);
    let _ = LOGGER.set(Mutex::new(Logger {
        file,
        path,
        size,
        level,
    }));
}

pub fn log_path() -> Option<PathBuf> {
    LOGGER
        .get()
        .and_then(|m| m.lock().ok().map(|l| l.path.clone()))
}

fn timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub fn log(level: Level, component: &str, message: &str) {
    let Some(lock) = LOGGER.get() else {
        return;
    };
    let Ok(mut logger) = lock.lock() else {
        return;
    };
    if level < logger.level {
        return;
    }
    let component = sanitize(component);
    let mut clean = sanitize(message);
    if clean.chars().count() > MAX_MESSAGE_CHARS {
        clean = clean.chars().take(MAX_MESSAGE_CHARS).collect::<String>() + "…";
    }
    let line = format!(
        "{} [{}] [{}] {}\n",
        timestamp_ms(),
        level.label(),
        component,
        clean
    );
    if logger.size >= MAX_LOG_BYTES {
        rotate(&mut logger);
    }
    if let Some(file) = logger.file.as_mut()
        && file.write_all(line.as_bytes()).is_ok()
    {
        logger.size = logger.size.saturating_add(line.len() as u64);
    }
}

fn rotate(logger: &mut Logger) {
    let backup = logger.path.with_extension("log.1");
    let _ = std::fs::remove_file(&backup);
    // Windows cannot rename a file while a handle is open: close it first.
    let _ = logger.file.take();
    if std::fs::rename(&logger.path, &backup).is_ok() {
        logger.file = open_log_file(&logger.path);
        logger.size = 0;
    } else {
        logger.file = open_log_file(&logger.path);
        logger.size = std::fs::metadata(&logger.path)
            .map(|m| m.len())
            .unwrap_or(logger.size);
    }
}

pub fn debug(component: &str, message: &str) {
    log(Level::Debug, component, message);
}

pub fn info(component: &str, message: &str) {
    log(Level::Info, component, message);
}

pub fn warn(component: &str, message: &str) {
    log(Level::Warn, component, message);
}

pub fn error(component: &str, message: &str) {
    log(Level::Error, component, message);
}

// ---------------------------------------------------------------------------
// Redaction
// ---------------------------------------------------------------------------

const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "oauth_token",
    "oauth2_token",
    "id_token",
    "auth",
    "authorization",
    "proxy-authorization",
    "auth_data",
    "password",
    "passwd",
    "pwd",
    "secret",
    "client_secret",
    "cookie",
    "cookies",
    "set-cookie",
    "androidid",
    "android_id",
    "deviceid",
    "device_id",
    "device",
    "email",
    "account",
    "sid",
    "lsid",
    "hsid",
    "ssid",
    "osid",
    "sapisid",
    "apisid",
    "sidcc",
    "nid",
    "__secure-1psid",
    "__secure-3psid",
    "__secure-1pasid",
    "__secure-3pasid",
    "__secure-1psidts",
    "__secure-3psidts",
    "captcha",
    "captcha_token",
    "droidguard",
    "droidguard_results",
    "sig",
    "lsig",
    "signature",
    "key",
    "api_key",
    "apikey",
    "session",
    "sessionid",
    "bearer",
    "credential",
    "credentials",
];

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.contains(&lower.as_str()) || lower.ends_with("_token") || lower.ends_with("_key")
}

fn is_url_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}' | ',')
}

fn host_of(url: &str) -> String {
    let after_scheme = url.find("://").map(|i| &url[i + 3..]).unwrap_or(url);
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    host.to_string()
}

/// Mask every online URL to `scheme://host/<redacted>` so signed query
/// parameters, file paths, tokens, IPs, media IDs and expiry values are never
/// written to logs.
fn mask_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let mut pos = 0usize;
    loop {
        let next = ["https://", "http://"]
            .iter()
            .filter_map(|s| lower[pos..].find(s).map(|i| (pos + i, s.len())))
            .min_by_key(|(i, _)| *i);
        let Some((start, scheme_len)) = next else {
            out.push_str(&input[pos..]);
            break;
        };
        out.push_str(&input[pos..start]);
        let after = &input[start..];
        let end = after
            .char_indices()
            .find(|(i, c)| *i >= scheme_len - 3 && !is_url_char(*c))
            .map(|(i, _)| i)
            .unwrap_or(after.len());
        let mut end = end;
        while end > scheme_len && matches!(after.as_bytes()[end - 1], b'.' | b';' | b':') {
            end -= 1;
        }
        let url = &after[..end];
        let scheme = if lower[start..].starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let host = host_of(url);
        if host.is_empty() {
            out.push_str(&format!("{scheme}://<redacted-url>"));
        } else {
            out.push_str(&format!("{scheme}://{host}/<redacted>"));
        }
        pos = start + end;
        if input[pos..].starts_with("<redacted>") {
            pos += "<redacted>".len();
        }
    }
    out
}

/// Mask `Bearer <token>` values (including inside Authorization headers).
fn mask_bearer_tokens(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if word.eq_ignore_ascii_case("bearer") {
                out.push_str(&word);
                let ws_start = i;
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                out.push_str(&chars[ws_start..i].iter().collect::<String>());
                let val_start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(chars[i], '"' | '\'' | ',' | ';' | ')' | ']' | '}')
                {
                    i += 1;
                }
                if i > val_start {
                    out.push_str("***");
                }
                continue;
            }
            out.push_str(&word);
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Mask `key=value` / `key: value` pairs for sensitive keys (including
/// JSON-style quoted keys), plus Bearer tokens and `oauth2_…` values.
fn mask_key_values(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        // Word characters forming a potential key.
        let start = i;
        while i < chars.len()
            && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '-' | '.'))
        {
            i += 1;
        }
        if i > start {
            let key: String = chars[start..i].iter().collect();
            let lower = key.to_ascii_lowercase();
            // Support JSON-style quoted keys: "email": "x" and 'email': 'x'.
            let mut after_key = i;
            let mut key_quote = None;
            if after_key < chars.len() && matches!(chars[after_key], '"' | '\'') {
                let q = chars[after_key];
                if start > 0 && chars[start - 1] == q {
                    key_quote = Some(q);
                    after_key += 1;
                }
            }
            if lower == "bearer" && key_quote.is_none() {
                out.push_str(&key);
                let mut j = i;
                while j < chars.len()
                    && chars[j].is_whitespace()
                    && !matches!(chars[j], '\n' | '\r')
                {
                    j += 1;
                }
                out.push_str(&chars[i..j].iter().collect::<String>());
                let quote = if j < chars.len() && matches!(chars[j], '"' | '\'') {
                    let q = chars[j];
                    out.push(q);
                    j += 1;
                    Some(q)
                } else {
                    None
                };
                let val_start = j;
                while j < chars.len() {
                    let c = chars[j];
                    if let Some(q) = quote {
                        if c == q || matches!(c, '\n' | '\r') {
                            break;
                        }
                    } else if c.is_whitespace()
                        || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
                    {
                        break;
                    }
                    j += 1;
                }
                if j > val_start {
                    out.push_str("***");
                }
                if let Some(q) = quote
                    && j < chars.len()
                    && chars[j] == q
                {
                    out.push(q);
                    j += 1;
                }
                i = j;
                continue;
            }
            // Look ahead for '=' or ':' with optional whitespace.
            let mut j = after_key;
            while j < chars.len() && chars[j].is_whitespace() && !matches!(chars[j], '\n' | '\r') {
                j += 1;
            }
            let sep = if j < chars.len() && (chars[j] == '=' || chars[j] == ':') {
                Some(chars[j])
            } else {
                None
            };
            if sep.is_some() && is_sensitive_key(&key) {
                out.push_str(&key);
                if let Some(q) = key_quote {
                    out.push(q);
                }
                // Preserve whitespace before separator, then separator.
                out.push_str(&chars[after_key..=j].iter().collect::<String>());
                let mut k = j + 1;
                while k < chars.len()
                    && chars[k].is_whitespace()
                    && !matches!(chars[k], '\n' | '\r')
                {
                    out.push(chars[k]);
                    k += 1;
                }
                let quote = if k < chars.len() && matches!(chars[k], '"' | '\'') {
                    let q = chars[k];
                    out.push(q);
                    k += 1;
                    Some(q)
                } else {
                    None
                };
                // Header-style values: Cookie headers may contain many values,
                // so mask to end of line. Authorization headers usually have a
                // space between the scheme and credential ("Bearer ...",
                // "Basic ..."), so mask up to two tokens.
                let consume_line = quote.is_none()
                    && sep == Some(':')
                    && matches!(lower.as_str(), "cookie" | "set-cookie");
                let consume_two = quote.is_none()
                    && sep == Some(':')
                    && matches!(lower.as_str(), "authorization" | "proxy-authorization");
                let val_start = k;
                while k < chars.len() {
                    let c = chars[k];
                    if let Some(q) = quote {
                        if c == q || matches!(c, '\n' | '\r') {
                            break;
                        }
                    } else if consume_line {
                        if matches!(c, '\n' | '\r') {
                            break;
                        }
                    } else if c.is_whitespace()
                        || matches!(c, ',' | ';' | ')' | ']' | '}' | '&' | '"' | '\'')
                    {
                        break;
                    }
                    k += 1;
                }
                let first_token: String = chars[val_start..k].iter().collect();
                if consume_two && k > val_start && first_token != "***" {
                    let mut t = k;
                    while t < chars.len()
                        && chars[t].is_whitespace()
                        && !matches!(chars[t], '\n' | '\r')
                    {
                        t += 1;
                    }
                    if t < chars.len() && !matches!(chars[t], '\n' | '\r') {
                        let mut u = t;
                        while u < chars.len()
                            && !chars[u].is_whitespace()
                            && !matches!(chars[u], ',' | ';' | ')' | ']' | '}' | '&' | '"' | '\'')
                        {
                            u += 1;
                        }
                        if u > t {
                            k = u;
                        }
                    }
                }
                if k > val_start {
                    out.push_str("***");
                }
                if let Some(q) = quote
                    && k < chars.len()
                    && chars[k] == q
                {
                    out.push(q);
                    k += 1;
                }
                i = k;
                continue;
            }
            out.push_str(&key);
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Mask e-mail addresses (`local@domain.tld`).
fn mask_emails(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '_' | '%' | '+' | '-') {
            let start = i;
            let mut at = None;
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric()
                    || matches!(chars[j], '.' | '_' | '%' | '+' | '-' | '@'))
            {
                if chars[j] == '@' {
                    if at.is_some() {
                        break;
                    }
                    at = Some(j);
                }
                j += 1;
            }
            if let Some(at_pos) = at {
                let domain = &chars[at_pos + 1..j];
                if !domain.is_empty()
                    && domain.contains(&'.')
                    && domain
                        .iter()
                        .all(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
                {
                    out.push_str("<redacted-email>");
                    i = j;
                    continue;
                }
            }
            out.push_str(&chars[start..j].iter().collect::<String>());
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Mask absolute filesystem paths (which often contain the user's name) and
/// replace them with a short placeholder. Only the path token is replaced;
/// surrounding error text stays readable.
fn mask_paths(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        let is_drive_path = (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
            && i + 2 < chars.len()
            && chars[i].is_ascii_alphabetic()
            && chars[i + 1] == ':'
            && (chars[i + 2] == '\\' || chars[i + 2] == '/');
        let is_unc = i + 1 < chars.len() && chars[i] == '\\' && chars[i + 1] == '\\';
        let is_file_url = chars[i] == '/'
            && i >= 5
            && chars[i - 5].eq_ignore_ascii_case(&'f')
            && chars[i - 4].eq_ignore_ascii_case(&'i')
            && chars[i - 3].eq_ignore_ascii_case(&'l')
            && chars[i - 2].eq_ignore_ascii_case(&'e')
            && chars[i - 1] == ':';
        let is_unix_path = chars[i] == '/'
            && i + 1 < chars.len()
            && !chars[i + 1].is_whitespace()
            && !matches!(chars[i + 1], '>' | ')')
            && !(i + 1 < chars.len() && chars[i + 1] == '/') // not "//" or "scheme://"
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric());
        if is_drive_path || is_unc || is_unix_path || is_file_url {
            // Do not treat URL slashes (already masked) or ratios like 1/2 as paths.
            let prev = if i == 0 { None } else { Some(chars[i - 1]) };
            if matches!(prev, Some('/')) {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            let start = i;
            let mut j = i;
            // Paths can contain spaces (common for Windows user profile folders
            // and macOS/Linux photo folders). Keep consuming until a clear
            // delimiter rather than stopping at the first space.
            while j < chars.len() {
                let c = chars[j];
                if matches!(c, '\n' | '\r' | '"' | '\'' | '<' | '>' | '|' | '`') {
                    break;
                }
                // A colon after the drive prefix usually ends the path in messages
                // like "failed to open C:\...\file: access denied".
                if c == ':' && j > start + 1 {
                    break;
                }
                if c.is_whitespace() {
                    // Stop before a following key=value field (e.g. "unix=...",
                    // "media_key=...") so unrelated fields stay readable/masked
                    // by their own rules.
                    let mut k = j;
                    while k < chars.len()
                        && chars[k].is_whitespace()
                        && !matches!(chars[k], '\n' | '\r')
                    {
                        k += 1;
                    }
                    let mut t = k;
                    let mut has_eq = false;
                    while t < chars.len()
                        && !chars[t].is_whitespace()
                        && !matches!(chars[t], '"' | '\'' | ',' | ';' | ')' | ']' | '}')
                    {
                        if chars[t] == '=' {
                            has_eq = true;
                            break;
                        }
                        t += 1;
                    }
                    if has_eq {
                        break;
                    }
                }
                j += 1;
            }
            // Trim trailing punctuation/whitespace that belongs to the sentence.
            while j > start && chars[j - 1].is_whitespace() {
                j -= 1;
            }
            let token: String = chars[start..j].iter().collect();
            let looks_like_path =
                is_file_url || is_drive_path || is_unc || token.matches('/').count() >= 2;
            if looks_like_path && token.len() > 3 {
                out.push_str("<redacted-path>");
            } else {
                out.push_str(&token);
            }
            // Preserve a delimiter that ended the path (e.g. ':' or ')') for
            // readability; the loop resumes right after the path.
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Mask opaque token-like words: long random strings (media keys, bearer
/// tokens, base64/hex outputs) and explicit `oauth2_...` values.
fn mask_long_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for part in input.split_inclusive(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | ',' | ';' | '[' | ']' | '{' | '}' | '"' | '\''
            )
    }) {
        let trimmed = part.trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '(' | ')' | ',' | ';' | '[' | ']' | '{' | '}' | '"' | '\''
                )
        });
        let suffix = &part[trimmed.len()..];
        let token = trimmed;
        let looks_oauth = token.starts_with("oauth2_")
            || token.starts_with("oauth2/")
            || token.starts_with("aas_et/");
        let core_len = token.len();
        let token_chars_ok = token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'));
        let has_digit = token.chars().any(|c| c.is_ascii_digit());
        let has_alpha = token.chars().any(|c| c.is_ascii_alphabetic());
        let has_mixed_case = token.chars().any(|c| c.is_ascii_lowercase())
            && token.chars().any(|c| c.is_ascii_uppercase());
        let opaque = looks_oauth
            || (token_chars_ok
                && core_len >= 20
                && has_digit
                && (has_alpha && (has_mixed_case || core_len >= 32)));
        if opaque {
            out.push_str("<redacted-token>");
        } else {
            out.push_str(token);
        }
        out.push_str(suffix);
    }
    out
}

/// Sanitize free-form text for logging: mask URLs, credentials/key-value
/// secrets, Bearer tokens, e-mail addresses, absolute paths, and long opaque
/// tokens. Idempotent.
pub fn sanitize(input: &str) -> String {
    let s = mask_urls(input);
    let s = mask_bearer_tokens(&s);
    let s = mask_key_values(&s);
    let s = mask_emails(&s);
    let s = mask_paths(&s);
    mask_long_tokens(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_credentials_tokens_urls_emails_and_paths() {
        let raw = "POST failed for Email=alice@example.com&Token=aas_et/SUPERSECRET123 \
                   Authorization: Bearer ya29.a0AfH6SMBsecretvalue123 \
                   url=https://rr2---sn.googlevideo.com/videoplayback?sig=ABCDEF123456&expire=1999999999&id=abc \
                   oauth2_4/0AeanS-secret-token-value \
                   file=C:\\Users\\alice\\Videos\\private.mp4 \
                   unix=/home/alice/Pictures/holiday.jpg \
                   media_key=AF1QipPAXhS8iAB_pSAxKsTQNWG4DbKzH-QUEkC-4DmB";
        let clean = sanitize(raw);
        for secret in [
            "alice@example.com",
            "SUPERSECRET123",
            "ya29.a0AfH6SMBsecretvalue123",
            "ABCDEF123456",
            "1999999999",
            "oauth2_4/0AeanS-secret-token-value",
            "C:\\Users\\alice\\Videos\\private.mp4",
            "/home/alice/Pictures/holiday.jpg",
            "AF1QipPAXhS8iAB_pSAxKsTQNWG4DbKzH-QUEkC-4DmB",
            "googlevideo.com/videoplayback",
        ] {
            assert!(!clean.contains(secret), "secret leaked: {secret}\n{clean}");
        }
        assert!(clean.contains("<redacted-token>"));
        assert!(clean.contains("<redacted-path>"));
        assert!(clean.contains("https://rr2---sn.googlevideo.com/<redacted>"));
        assert!(clean.contains("Authorization: ***"));
        assert!(clean.contains("media_key=***"));
        // Standalone email outside key=value form is masked too.
        assert_eq!(
            sanitize("contact bob@example.org"),
            "contact <redacted-email>"
        );
        // Idempotent and safe for plain text.
        assert_eq!(sanitize(&clean), clean);
        assert_eq!(
            sanitize("playback failed: decoder error"),
            "playback failed: decoder error"
        );
        assert_eq!(
            sanitize("version 0.1.0 (build 12)"),
            "version 0.1.0 (build 12)"
        );
    }

    #[test]
    fn masks_json_quoted_keys_and_header_values() {
        let raw = r#"{"access_token":"jsonSecret123","Email":"carol@example.com","SESSION":"sess-value","x":"aas_et/SHORT123"}"#;
        let clean = sanitize(raw);
        for secret in [
            "jsonSecret123",
            "carol@example.com",
            "sess-value",
            "aas_et/SHORT123",
        ] {
            assert!(!clean.contains(secret), "secret leaked: {secret}\n{clean}");
        }
        assert!(clean.contains(r#""access_token":"***""#));
        assert_eq!(sanitize(&clean), clean);

        let header = "Authorization: Basic dXNlcjpwYXNz\ngood line";
        let clean_header = sanitize(header);
        assert!(!clean_header.contains("dXNlcjpwYXNz"), "{clean_header}");
        assert!(clean_header.contains("Authorization: ***"));
        assert!(clean_header.contains("good line"));
        assert_eq!(sanitize(&clean_header), clean_header);

        let quoted = "'refresh_token': 'abc def', ok";
        let clean_quoted = sanitize(quoted);
        assert!(!clean_quoted.contains("abc def"), "{clean_quoted}");
        assert!(clean_quoted.contains("'refresh_token': '***'"));
        assert_eq!(sanitize(&clean_quoted), clean_quoted);
    }

    #[test]
    fn non_ascii_text_and_uppercase_file_urls_are_safe() {
        let clean = sanitize("éé /home/x/private");
        assert!(!clean.contains("/home/x/private"), "{clean}");
        assert!(clean.contains("<redacted-path>"));
        let upper = "fetch HTTPS://example.com/private?sig=SECRET123";
        let clean_upper = sanitize(upper);
        assert!(!clean_upper.contains("SECRET123"), "{clean_upper}");
        assert!(clean_upper.contains("https://example.com/<redacted>"));
        let file = "open file:///home/alice/secret.jpg and file:C:\\Users\\alice\\a.txt";
        let clean_file = sanitize(file);
        assert!(!clean_file.contains("alice"), "{clean_file}");
        assert!(!clean_file.contains("secret.jpg"), "{clean_file}");
        let cookie = "Cookie: SID=abc123; __Secure-3PSID=xyz; APISID=short";
        let clean_cookie = sanitize(cookie);
        assert!(!clean_cookie.contains("abc123"), "{clean_cookie}");
        assert!(!clean_cookie.contains("xyz"), "{clean_cookie}");
        assert!(!clean_cookie.contains("short"), "{clean_cookie}");
    }

    #[test]
    fn masks_paths_containing_spaces() {
        let raw = r"failed to open C:\Users\Alice Smith\Private Videos\clip.mp4: access denied; also /home/bob/My Photos/pic.jpg: denied";
        let clean = sanitize(raw);
        for secret in [
            "Alice",
            "Smith",
            "Private Videos",
            "clip.mp4",
            "bob",
            "My Photos",
            "pic.jpg",
        ] {
            assert!(!clean.contains(secret), "path leaked: {secret}\n{clean}");
        }
        assert!(clean.contains("<redacted-path>: access denied"));
        assert!(clean.contains("<redacted-path>: denied"));
        assert_eq!(sanitize(&clean), clean);
    }
}
