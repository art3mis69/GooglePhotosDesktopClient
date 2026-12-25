//! lv-google — Google Photos API clients (web cookie-based and mobile protobuf-based).
//!
//! Both clients implement the [`GphotosClient`] trait so the app can swap them transparently.

pub mod growing_file;
pub mod mobile_client;
pub mod stream_proxy;
pub mod web_client;

pub use growing_file::{DownloadProgress, GrowingFileServer};

pub use mobile_client::{OauthTokenClient, add_google_account_from_oauth_token};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Generate a random hex token for authenticating localhost-only helper URLs
/// (the stream proxy and growing-file server). 16 bytes = 32 hex chars.
pub(crate) fn random_token(bytes: usize) -> Result<String> {
    let len = bytes.clamp(8, 64);
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf)
        .map_err(|e| anyhow::anyhow!("failed to generate local random token: {e:?}"))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(len * 2);
    for b in buf {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Validate a Google service URL before sending credentials or making a local
/// proxy request. Requires HTTPS, no embedded credentials/ports, and a trusted
/// Google host suffix.
pub fn validate_google_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim()).context("invalid URL")?;
    if parsed.scheme() != "https" {
        bail!("refusing non-HTTPS URL");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some() {
        bail!("refusing URL with unexpected authority");
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let allowed = [
        "google.com",
        "googleusercontent.com",
        "googlevideo.com",
        "gstatic.com",
    ]
    .iter()
    .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")));
    if !allowed {
        bail!("refusing untrusted URL host");
    }
    Ok(parsed)
}

pub(crate) fn google_https_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if validate_google_url(attempt.url().as_str()).is_ok() {
            attempt.follow()
        } else {
            attempt.error("refusing redirect to untrusted host")
        }
    })
}

/// Validate a URL for the generic HTTP fetcher (background images): only
/// HTTP(S), no embedded credentials, and no obvious loopback/private targets.
fn validate_http_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim()).context("invalid URL")?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        bail!("refusing unsupported URL scheme");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("refusing URL with embedded credentials");
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        bail!("refusing loopback URL host");
    }
    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => {
            if v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
            {
                bail!("refusing private or link-local URL host");
            }
        }
        Some(url::Host::Ipv6(v6)) => {
            let first = v6.segments()[0];
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
            {
                bail!("refusing private or link-local URL host");
            }
        }
        Some(url::Host::Domain(_)) => {}
        None => bail!("refusing URL with missing host"),
    }
    Ok(parsed)
}

fn validate_fetch_url(url: &url::Url, google_only: bool) -> Result<url::Url> {
    if google_only {
        validate_google_url(url.as_str())
    } else {
        validate_http_url(url.as_str())
    }
}

/// Perform a GET with explicit, bounded redirect handling.
///
/// Callers must build the `ureq::Agent` with `max_redirects(0)` so this helper
/// is the only code following redirects. With `google_only`, every hop must be
/// an HTTPS Google host; otherwise HTTP(S) is allowed but loopback/private
/// hosts are rejected. Sensitive headers are sent only to the original origin
/// and same-origin HTTPS redirects.
pub fn get_url_with_redirects(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    google_only: bool,
) -> Result<ureq::http::Response<ureq::Body>> {
    let mut current = validate_fetch_url(
        &url::Url::parse(url.trim()).context("invalid URL")?,
        google_only,
    )?;
    let initial_host = current.host_str().unwrap_or("").to_ascii_lowercase();
    let initial_port = current.port_or_known_default();
    let mut send_headers = true;
    for attempt in 0..=5 {
        let mut req = agent.get(current.as_str());
        if send_headers {
            for (name, value) in headers {
                req = req.header(name.as_str(), value.as_str());
            }
        }
        let resp = req.call().context("HTTP request failed")?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if attempt == 5 {
                bail!("too many redirects");
            }
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .context("redirect response missing Location header")?;
            let next = current
                .join(location)
                .context("redirect response has an invalid Location")?;
            current = validate_fetch_url(&next, google_only)?;
            let next_host = current.host_str().unwrap_or("").to_ascii_lowercase();
            let next_port = current.port_or_known_default();
            send_headers = current.scheme() == "https"
                && next_host == initial_host
                && next_port == initial_port;
            continue;
        }
        return Ok(resp);
    }
    bail!("too many redirects")
}

pub(crate) fn short_key_prefix(key: &str, max_chars: usize) -> String {
    key.chars().take(max_chars).collect()
}

/// Accept only loopback Host headers for the local helper servers. This blocks
/// DNS-rebinding attacks where a web page resolves its own hostname to
/// 127.0.0.1 and tries to read a local stream with the attacker's Host header.
pub(crate) fn is_loopback_host(value: &str, port: u16) -> bool {
    let value = value.trim();
    if value.is_empty() || value.contains('/') || value.contains('@') {
        return false;
    }
    let (host, host_port) = match value.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (value, None),
    };
    if let Some(p) = host_port
        && p != port.to_string()
    {
        return false;
    }
    host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")
}

/// A single media item returned by either the web or mobile Google Photos client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpItem {
    /// Stable identifier used by the Google Photos API (e.g. "AF1Qi...").
    pub media_key: String,
    /// Base CDN URL from the API.  For web-API items this is a public URL:
    /// append `=w384-h384` for a thumbnail, `=d` for the full image, `=dv`
    /// for the video bytes, with no auth header required.  Mobile-API items
    /// use [`GpItem::thumbnail_url`] / [`GpItem::download_video_url`] and the
    /// client's authenticated methods instead.
    pub base_url: String,
    /// Original pixel width (0 if unknown).
    pub width: u32,
    /// Original pixel height (0 if unknown).
    pub height: u32,
    /// Unix seconds of the capture / upload timestamp.
    pub timestamp: i64,
    /// True when this item is a video.
    pub is_video: bool,
    /// Video duration in milliseconds (None for photos or unknown).
    pub video_duration_ms: Option<u64>,
    /// Original filename if available.
    pub filename: Option<String>,
    /// Direct, time-limited video download URL (mobile API). When present,
    /// [`GpItem::download_video_url`] returns it instead of `base_url=dv`.
    #[serde(default)]
    pub direct_video_url: Option<String>,
    /// Authenticated thumbnail URL (mobile API `ap2.googleusercontent.com`
    /// endpoint, requires a `Authorization: Bearer` header obtained from the
    /// client). When present, [`GpItem::thumbnail_url`] returns it and
    /// [`GpItem::thumb_needs_auth`] is true.
    #[serde(default)]
    pub auth_thumb_url: Option<String>,

    // ---- Metadata used for search, filter, sort and Google Photos actions ----
    /// Deduplication key used by the mobile API for mutating actions
    /// (favorite / archive / trash / caption). Falls back to `media_key`.
    #[serde(default)]
    pub dedup_key: String,
    /// User caption / description.
    #[serde(default)]
    pub caption: Option<String>,
    /// File size in bytes (0 if unknown).
    #[serde(default)]
    pub size_bytes: u64,
    /// Whether the user marked this item as a favorite.
    #[serde(default)]
    pub is_favorite: bool,
    /// Whether the item is archived (hidden from the main timeline).
    #[serde(default)]
    pub is_archived: bool,
    /// Whether the item is locked (Google Photos locked folder).
    #[serde(default)]
    pub is_locked: bool,
    /// Whether the item is stored in original quality.
    #[serde(default)]
    pub is_original_quality: bool,
    /// Human-readable place name, when present.
    #[serde(default)]
    pub location_name: Option<String>,
    /// Origin: "self", "partner" or "shared".
    #[serde(default)]
    pub origin: String,
    /// Album (collection) media key this item belongs to, when any. Mobile API
    /// items carry this at metadata field 1.1; empty for library-only items.
    #[serde(default)]
    pub collection_key: String,
    /// Whether this is the canonical library entry for its content. The mobile
    /// library page can return a non-canonical copy (metadata property 27, e.g.
    /// a collection/album association of the same file) alongside the
    /// canonical item, with the same dedup key.
    #[serde(default = "default_true")]
    pub is_canonical: bool,
}

fn default_true() -> bool {
    true
}

/// A Google Photos album (collection) as returned by the mobile library API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpAlbum {
    /// Collection media key (`AF1Qip...`); matches [`GpItem::collection_key`].
    pub media_key: String,
    /// Album title.
    pub title: String,
    /// Number of items reported by Google Photos.
    pub item_count: u32,
    /// Media key of the album cover item, when present.
    pub cover_media_key: Option<String>,
    /// Creation timestamp (unix seconds).
    pub timestamp: i64,
    /// True when the album is shared with other people.
    #[serde(default)]
    pub is_shared: bool,
}

impl GpItem {
    /// Thumbnail URL suitable for 384-pixel thumbnails in the wall grid.
    pub fn thumbnail_url(&self) -> String {
        if let Some(u) = &self.auth_thumb_url {
            return u.clone();
        }
        format!("{}=w384-h384", self.base_url)
    }

    /// URL to download the full original image bytes.  Only valid for
    /// web-API items (public CDN); mobile-API items must be downloaded via
    /// [`GphotosClient::download_item`] / [`GphotosClient::download_item_to_file`].
    pub fn download_image_url(&self) -> String {
        format!("{}=d", self.base_url)
    }

    /// URL to stream/download the full video bytes.
    /// Mobile API items carry a direct signed URL (fallback only — the
    /// prepared-download RPC is the working path); web items use `base_url=dv`.
    pub fn download_video_url(&self) -> String {
        if let Some(u) = &self.direct_video_url {
            return u.clone();
        }
        format!("{}=dv", self.base_url)
    }

    /// True when this item came from the mobile API and therefore needs
    /// authenticated access: thumbnails via [`GphotosClient::get_thumbnail`],
    /// downloads via [`GphotosClient::download_item`] /
    /// [`GphotosClient::download_item_to_file`].
    pub fn thumb_needs_auth(&self) -> bool {
        self.auth_thumb_url.is_some()
    }

    /// Dedup key used for mutating RPCs (falls back to `media_key`).
    pub fn effective_dedup_key(&self) -> &str {
        if self.dedup_key.is_empty() {
            &self.media_key
        } else {
            &self.dedup_key
        }
    }

    /// Display filename, falling back to a short form of the media key.
    pub fn display_name(&self) -> String {
        self.filename
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("cloud_{}", short_key_prefix(&self.media_key, 8)))
    }

    /// File extension (lower-case, without the dot) inferred from the filename.
    pub fn extension(&self) -> Option<String> {
        let name = self.filename.as_deref()?;
        let (_, ext) = name.rsplit_once('.')?;
        if ext.is_empty() || ext.len() > 8 {
            None
        } else {
            Some(ext.to_ascii_lowercase())
        }
    }

    /// Stable i64 ID derived from `media_key`, used as a wall tile key.
    pub fn stable_id(&self) -> i64 {
        let mut h = DefaultHasher::new();
        self.media_key.hash(&mut h);
        h.finish() as i64
    }

    /// Aspect ratio, falling back to 16:9 for video and 4:3 for images when dimensions unknown.
    pub fn aspect_ratio(&self) -> f32 {
        if self.width > 0 && self.height > 0 {
            self.width as f32 / self.height as f32
        } else if self.is_video {
            16.0 / 9.0
        } else {
            4.0 / 3.0
        }
    }
}

/// Where a streaming/download request should go: the URL plus any headers
/// (e.g. `Authorization: Bearer ...`) that must be attached.
#[derive(Debug, Clone)]
pub struct HttpSource {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Common interface implemented by both [`web_client::WebClient`] and
/// [`mobile_client::MobileClient`].
pub trait GphotosClient: Send {
    /// Returns up to 500 items for the given page and the token for the next page (if any).
    /// Pass `None` as `page_id` to start from the beginning.
    fn list_page(&mut self, page_id: Option<&str>) -> Result<(Vec<GpItem>, Option<String>)>;

    /// Returns the full-resolution download URL for a single item.
    /// For images this constructs `base_url=d`; for videos `base_url=dv`.
    /// Some implementations may need a network call to get a fresh base_url.
    fn get_item_download_url(&mut self, media_key: &str) -> Result<String>;

    /// Fetch an authenticated thumbnail for a media key (JPEG bytes).
    ///
    /// Items whose [`GpItem::thumb_needs_auth`] is true (all mobile API items)
    /// must be thumbnailed through this method; the returned bytes are a JPEG
    /// image that the caller decodes with an image library.
    ///
    /// The default implementation rejects the call; clients backed by public
    /// CDN URLs never need it.
    fn get_thumbnail(&mut self, _media_key: &str, _max_w: u32, _max_h: u32) -> Result<Vec<u8>> {
        bail!("this client does not support authenticated thumbnails")
    }

    /// Download the full original bytes of `item` (image or video).
    ///
    /// Mobile API clients use this to fetch a fresh download URL, attach the
    /// bearer token, and return the bytes. The default implementation rejects
    /// the call; callers should fall back to fetching `download_image_url()` /
    /// `download_video_url()` directly for clients that serve public URLs.
    fn download_item(&mut self, _item: &GpItem) -> Result<Vec<u8>> {
        bail!("this client does not support authenticated downloads")
    }

    /// Stream the full original bytes of `item` to `dest` without buffering
    /// the whole file in memory. Used for cloud video playback.
    fn download_item_to_file(&mut self, _item: &GpItem, _dest: &std::path::Path) -> Result<()> {
        bail!("this client does not support authenticated downloads")
    }

    /// Like [`GphotosClient::download_item_to_file`], invoking `progress`
    /// (`downloaded_bytes`, `total_bytes` or 0 when unknown) as data arrives.
    /// Used for progressive playback of original files while they download.
    fn download_item_to_file_progress(
        &mut self,
        item: &GpItem,
        dest: &std::path::Path,
        _progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<()> {
        self.download_item_to_file(item, dest)
    }

    /// List the account's Google Photos albums. Default: unsupported.
    fn list_albums(&mut self) -> Result<Vec<GpAlbum>> {
        bail!("this client does not support listing albums")
    }

    /// Build an [`HttpSource`] that can be fetched/streamed without further
    /// client calls.  Mobile clients return a freshly prepared signed URL plus
    /// the bearer header; public-CDN clients return their download URL.
    fn get_stream_source(&mut self, item: &GpItem) -> Result<HttpSource> {
        let url = if item.is_video {
            item.download_video_url()
        } else {
            item.download_image_url()
        };
        Ok(HttpSource {
            url,
            headers: Vec::new(),
        })
    }

    /// Fetch the DASH streaming manifest for a video (`=mm,dash-vm`).
    /// Mobile clients return an MPD document whose representations can be fed
    /// to [`stream_proxy::StreamProxy::start_dash`] for true streaming with
    /// audio.  The default implementation rejects the call.
    fn get_dash_manifest(&mut self, _media_key: &str) -> Result<String> {
        bail!("this client does not support DASH streaming manifests")
    }

    // ---- Google Photos library actions (mobile API; default = unsupported) ----

    /// Mark or unmark a single item as favorite.
    fn set_favorite(&mut self, _dedup_key: &str, _is_favorite: bool) -> Result<()> {
        bail!("this client does not support favorites")
    }

    /// Archive or unarchive items.
    fn set_archived(&mut self, _dedup_keys: &[String], _is_archived: bool) -> Result<()> {
        bail!("this client does not support archiving")
    }

    /// Move items to the Google Photos trash (restorable for 30 days).
    fn move_to_trash(&mut self, _dedup_keys: &[String]) -> Result<()> {
        bail!("this client does not support trashing items")
    }

    /// Restore items from the Google Photos trash.
    fn restore_from_trash(&mut self, _dedup_keys: &[String]) -> Result<()> {
        bail!("this client does not support restoring items from trash")
    }

    /// Permanently delete items that are already in the trash.
    fn delete_permanently(&mut self, _dedup_keys: &[String]) -> Result<()> {
        bail!("this client does not support permanent deletion")
    }

    /// Set or clear the caption / description of a single item.
    fn set_caption(&mut self, _dedup_key: &str, _caption: &str) -> Result<()> {
        bail!("this client does not support captions")
    }

    /// Convenience: iterate all pages and collect every item. Can return thousands of items.
    ///
    /// Duplicate media keys (which can appear across page boundaries while the
    /// library changes) are dropped, keeping the first occurrence.
    fn list_all(&mut self) -> Result<Vec<GpItem>> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_tokens = std::collections::HashSet::new();
        let mut page_id: Option<String> = None;
        let mut pages = 0usize;
        loop {
            let (items, next) = self.list_page(page_id.as_deref())?;
            pages += 1;
            for item in items {
                if seen.insert(item.media_key.clone()) {
                    all.push(item);
                }
            }
            match next {
                Some(tok) if !tok.is_empty() && Some(&tok) != page_id.as_ref() => {
                    if !seen_tokens.insert(tok.clone()) || pages >= 10_000 {
                        bail!("library pagination loop detected");
                    }
                    if all.len() > 1_000_000 {
                        bail!("library pagination exceeded safety limit");
                    }
                    page_id = Some(tok);
                }
                _ => break,
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod url_security_tests {
    use super::*;

    #[test]
    fn google_url_validation_requires_https_and_google_hosts() {
        assert!(validate_google_url("https://lh3.googleusercontent.com/p/ABC").is_ok());
        assert!(validate_google_url("http://lh3.googleusercontent.com/p/ABC").is_err());
        assert!(validate_google_url("https://evilgoogle.com/p/ABC").is_err());
        assert!(validate_google_url("https://google.com.evil.test/p").is_err());
        assert!(validate_google_url("https://user@google.com/p").is_err());
        assert!(validate_google_url("https://google.com:8443/p").is_err());
    }

    #[test]
    fn generic_url_validation_rejects_local_and_private_targets() {
        assert!(validate_http_url("https://example.com/image.jpg").is_ok());
        assert!(validate_http_url("http://example.com/image.jpg").is_ok());
        assert!(validate_http_url("http://127.0.0.1/image.jpg").is_err());
        assert!(validate_http_url("http://localhost/image.jpg").is_err());
        assert!(validate_http_url("http://10.0.0.5/image.jpg").is_err());
        assert!(validate_http_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_http_url("http://[::1]/image.jpg").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("https://user:pass@example.com/image.jpg").is_err());
    }
}
