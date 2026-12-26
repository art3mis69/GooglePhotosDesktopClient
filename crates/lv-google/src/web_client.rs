//! Google Photos web API client using the `batchexecute` endpoint.
//!
//! Auth: Netscape cookies.txt exported from a browser while logged into photos.google.com.
//! The cookies are loaded once and used for all requests. They typically stay valid for weeks.
//!
//! Protocol: POST to `https://photos.google.com{base_path}/data/batchexecute`.
//! The request carries several session tokens scraped from the main page HTML.
//!
//! Protocol reference: <https://github.com/xob0t/google_photos_web_client>.

use crate::{GpItem, GphotosClient};
use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, ClientBuilder};
use reqwest::cookie::Jar;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Session tokens extracted from the photos.google.com main page.
#[derive(Debug, Clone)]
struct WizGlobalData {
    /// f.sid query parameter
    f_sid: String,
    /// bl query parameter
    bl: String,
    /// anti-XSRF token (at) form field
    at: String,
    /// URL path prefix for the batchexecute endpoint (e.g. "/" or "/u/1/")
    base_path: String,
    /// The `Im6cmf` path component, usually "/_/PhotosUi"
    rpc_path: String,
}

pub struct WebClient {
    client: Client,
    wiz: WizGlobalData,
}

impl WebClient {
    /// Create a new WebClient from a Netscape cookies.txt file.
    ///
    /// This GETs photos.google.com to scrape the session tokens, so it makes
    /// a network request on construction.
    pub fn new(cookies_txt_path: &Path) -> Result<Self> {
        let jar = Arc::new(Jar::default());
        load_cookies_into_jar(cookies_txt_path, &jar)?;

        let client = ClientBuilder::new()
            .cookie_provider(jar)
            .gzip(true)
            .connect_timeout(std::time::Duration::from_secs(12))
            .timeout(std::time::Duration::from_secs(45))
            .redirect(crate::google_https_redirect_policy())
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
            .build()
            .context("failed to build reqwest client")?;

        let wiz = Self::fetch_wiz_global_data(&client)
            .context("failed to load photos.google.com session data — are your cookies valid?")?;

        Ok(Self { client, wiz })
    }

    fn fetch_wiz_global_data(client: &Client) -> Result<WizGlobalData> {
        let resp = client
            .get("https://photos.google.com/")
            .send()
            .map_err(|e| {
                lv_log::error("api", &format!("GET photos.google.com failed: {e}"));
                e
            })
            .context("GET photos.google.com failed")?;
        if !resp.status().is_success() {
            lv_log::warn(
                "api",
                &format!("photos.google.com returned HTTP {}", resp.status()),
            );
            anyhow::bail!("photos.google.com returned HTTP {}", resp.status());
        }
        let final_url = resp.url().clone();
        let body =
            read_text_limited(resp, 8 * 1024 * 1024).context("reading photos.google.com body")?;

        let doc = Html::parse_document(&body);
        let sel = Selector::parse(r#"script[data-id="_gd"]"#).expect("static selector is valid");
        let script = doc
            .select(&sel)
            .next()
            .context("could not find WIZ_global_data script tag — cookies may be expired")?
            .text()
            .collect::<String>();

        // Strip "window.WIZ_global_data = " prefix and trailing ";"
        let json_start = script
            .find('{')
            .context("WIZ_global_data has no JSON object")?;
        let json_str = script[json_start..].trim().trim_end_matches(';').trim();
        let map: HashMap<String, Value> =
            serde_json::from_str(json_str).context("failed to parse WIZ_global_data JSON")?;

        let get_str = |key: &str| -> Result<String> {
            map.get(key)
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .with_context(|| format!("WIZ_global_data missing key '{key}'"))
        };

        // Derive base_path from the redirect URL (e.g. /u/1/ for multi-account sessions).
        let base_path = final_url.path().to_string();
        let base_path = if base_path.is_empty() {
            "/".to_string()
        } else {
            base_path
        };

        Ok(WizGlobalData {
            f_sid: get_str("FdrFJe")?,
            bl: get_str("cfb2h")?,
            at: get_str("SNlM0e")?,
            rpc_path: get_str("Im6cmf")?,
            base_path,
        })
    }

    fn send_rpc(&self, payloads: &[(&str, &str)]) -> Result<String> {
        // Build f.req: [[[rpcid, data, null, payload_id], ...]]
        // We use the rpcid as the payload_id for simplicity.
        let inner: Vec<Value> = payloads
            .iter()
            .map(|(rpcid, data)| serde_json::json!([rpcid, data, null, rpcid]))
            .collect();
        let f_req = serde_json::to_string(&[inner]).expect("serialization never fails");

        let url = format!(
            "https://photos.google.com{}/data/batchexecute",
            self.wiz.rpc_path
        );

        let rpcids: Vec<&str> = payloads.iter().map(|(id, _)| *id).collect();

        let resp = self
            .client
            .post(&url)
            .query(&[
                ("rpcids", rpcids.join(",")),
                ("source-path", self.wiz.base_path.clone()),
                ("f.sid", self.wiz.f_sid.clone()),
                ("bl", self.wiz.bl.clone()),
                ("rt", "c".to_string()),
            ])
            .form(&[("f.req", f_req.as_str()), ("at", self.wiz.at.as_str())])
            .send()
            .map_err(|e| {
                lv_log::error("api", &format!("batchexecute POST failed: {e}"));
                e
            })
            .context("batchexecute POST failed")?;

        if !resp.status().is_success() {
            lv_log::warn(
                "api",
                &format!("batchexecute returned HTTP {}", resp.status()),
            );
            bail!("batchexecute returned HTTP {}", resp.status());
        }
        read_text_limited(resp, 64 * 1024 * 1024)
            .map_err(|e| {
                lv_log::error("api", &format!("reading batchexecute response failed: {e}"));
                e
            })
            .context("reading batchexecute response")
    }

    /// Parse a batchexecute response body. Returns a map from rpcid -> parsed inner JSON.
    fn parse_rpc_response(body: &str) -> HashMap<String, Value> {
        let mut results = HashMap::new();
        for line in body.lines() {
            if !line.contains("wrb.fr") {
                continue;
            }
            // Each relevant line is a JSON array; parse it.
            let Ok(outer): Result<Value, _> = serde_json::from_str(line) else {
                continue;
            };
            // Structure: [[rpcid, response_data_json_str, null, null, ...], status, payload_id, ...]
            let Some(inner_arr) = outer
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_array())
            else {
                continue;
            };
            let Some(rpcid) = inner_arr.get(1).and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(data_str) = inner_arr.get(2).and_then(|v| v.as_str()) else {
                continue;
            };
            if let Ok(data) = serde_json::from_str::<Value>(data_str) {
                results.insert(rpcid.to_string(), data);
            }
        }
        results
    }

    /// Parse a library page from the `lcxiM` rpcid response.
    /// Returns (items, next_page_id).
    fn parse_library_page(data: &Value) -> (Vec<GpItem>, Option<String>) {
        // data[0] = array of items
        // data[1] = next_page_id string (or null)
        let items_arr = match data.get(0).and_then(|v| v.as_array()) {
            Some(a) => a,
            None => return (Vec::new(), None),
        };

        let mut items = Vec::with_capacity(items_arr.len());
        for item_data in items_arr {
            if let Some(item) = parse_library_item(item_data) {
                items.push(item);
            }
        }

        let next_page_id = data
            .get(1)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        (items, next_page_id)
    }

    /// Fetch a fresh base_url for a single item using rpcid `VrseUb`.
    fn fetch_item_info(&self, media_key: &str) -> Result<Value> {
        let payload_data =
            serde_json::to_string(&serde_json::json!([media_key, null, null, null, null]))
                .expect("serialization never fails");
        let body = self.send_rpc(&[("VrseUb", &payload_data)])?;
        let mut responses = Self::parse_rpc_response(&body);
        responses
            .remove("VrseUb")
            .context("VrseUb response missing from batchexecute reply")
    }
}

impl GphotosClient for WebClient {
    fn list_page(&mut self, page_id: Option<&str>) -> Result<(Vec<GpItem>, Option<String>)> {
        // Payload: [page_id, null, 500, null, 1, 3]
        // source 3 = "both library and archive"
        let payload =
            serde_json::to_string(&serde_json::json!([page_id, null, 500i64, null, 1, 3]))
                .expect("serialization never fails");

        let body = self.send_rpc(&[("lcxiM", &payload)])?;
        let mut responses = Self::parse_rpc_response(&body);
        let data = responses
            .remove("lcxiM")
            .context("lcxiM response missing from batchexecute reply")?;

        Ok(Self::parse_library_page(&data))
    }

    fn get_item_download_url(&mut self, media_key: &str) -> Result<String> {
        let data = self.fetch_item_info(media_key)?;
        // VrseUb response layout (from gpwc parser.py):
        // data[1] = download_url (image)
        // data[0][1][0] = base_url (thumbnail prefix)
        // data[0][15]["76647426"][0] = video_duration (non-null for videos)
        let is_video = data.pointer("/0/15/76647426/0").is_some();

        let base_url = data
            .pointer("/0/1/0")
            .and_then(|v| v.as_str())
            .context("could not extract base_url from VrseUb response")?;

        // Strip any existing suffix parameters
        let base = strip_url_params(base_url);
        let url = if is_video {
            format!("{base}=dv")
        } else {
            // Prefer the direct download_url at [1] if present, otherwise derive from base_url.
            let dl_url = data.get(1).and_then(|v| v.as_str());
            match dl_url {
                Some(u) if !u.is_empty() => u.to_string(),
                _ => format!("{base}=d"),
            }
        };
        crate::validate_google_url(&url)
            .context("untrusted download URL in Google Photos response")?;
        Ok(url)
    }
}

// ---------------------------------------------------------------------------
// Cookie loading (Netscape cookies.txt format)
// ---------------------------------------------------------------------------

fn read_text_limited(resp: reqwest::blocking::Response, max_bytes: u64) -> Result<String> {
    use std::io::Read as _;
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        bail!("response is too large ({len} bytes)");
    }
    let mut text = String::new();
    resp.take(max_bytes.saturating_add(1))
        .read_to_string(&mut text)
        .context("reading response body")?;
    if text.len() as u64 > max_bytes {
        bail!("response is too large");
    }
    Ok(text)
}

fn load_cookies_into_jar(path: &Path, jar: &Jar) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read cookies file {}", path.display()))?;

    let mut loaded = 0usize;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    for raw_line in content.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // Netscape exports mark HttpOnly cookies with "#HttpOnly_".
        if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            line = rest;
        } else if line.starts_with('#') {
            continue;
        }
        // Netscape format: domain\tflag\tpath\tsecure\texpiry\tname\tvalue
        let parts: Vec<&str> = line.splitn(7, '\t').collect();
        if parts.len() < 7 {
            continue;
        }
        let domain = parts[0].trim_start_matches('.');
        let domain_lower = domain.to_ascii_lowercase();
        if !(domain_lower == "google.com"
            || domain_lower.ends_with(".google.com")
            || domain_lower == "googleusercontent.com"
            || domain_lower.ends_with(".googleusercontent.com"))
        {
            continue;
        }
        let path = if parts[2].trim().is_empty() {
            "/"
        } else {
            parts[2].trim()
        };
        let secure = parts[3].trim().eq_ignore_ascii_case("true");
        let expiry: i64 = parts[4].trim().parse().unwrap_or(0);
        if expiry > 0 && expiry < now {
            continue;
        }
        let name = parts[5].trim();
        let value = parts[6];
        if name.is_empty() {
            continue;
        }

        let mut cookie_str = format!("{name}={value}; Domain={domain}; Path={path}");
        if secure {
            cookie_str.push_str("; Secure");
        }
        if expiry > 0 {
            cookie_str.push_str(&format!("; Max-Age={}", expiry - now));
        }
        let url_str = format!("https://{domain}{path}");
        if let Ok(url) = url_str.parse::<reqwest::Url>() {
            jar.add_cookie_str(&cookie_str, &url);
            loaded += 1;
        }
    }

    if loaded == 0 {
        bail!(
            "no cookies loaded from {} — check that it is a valid Netscape cookies.txt file",
            path.display()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Item parsing helpers
// ---------------------------------------------------------------------------

/// Parse a single item entry from the `lcxiM` response array.
///
/// Field layout (from gpwc/parser.py `LibraryItem.from_data`):
/// - `[0]` = media_key
/// - `[1][0]` = thumbnail_url (base_url)
/// - `[1][1]` = res_width
/// - `[1][2]` = res_height
/// - `[2]` = timestamp (unix seconds, possibly milliseconds — see note below)
/// - `[-1]["76647426"][0]` = video_duration (ms), present only for videos
///
/// The timestamp from the web API is in **microseconds** when the value is very large,
/// otherwise seconds. We normalise to seconds here.
fn parse_library_item(d: &Value) -> Option<GpItem> {
    let media_key = d.get(0)?.as_str()?.to_string();
    if media_key.is_empty() {
        return None;
    }

    let thumb_url_raw = d.pointer("/1/0")?.as_str()?;
    let base_url = crate::validate_google_url(strip_url_params(thumb_url_raw))
        .ok()?
        .to_string();

    let width = d
        .pointer("/1/1")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;
    let height = d
        .pointer("/1/2")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;

    // Timestamp: handle microseconds, milliseconds, and seconds.
    let raw_ts = d.get(2).and_then(|v| v.as_i64()).unwrap_or(0);
    let timestamp = if raw_ts >= 1_000_000_000_000_000 {
        raw_ts / 1_000_000
    } else if raw_ts >= 100_000_000_000 {
        raw_ts / 1_000
    } else {
        raw_ts
    };

    // Video duration lives in a numeric-keyed extension object at the last array index.
    // The last element of the item array is an object with numeric string keys.
    let video_duration_ms = d
        .as_array()
        .and_then(|a| a.last())
        .and_then(|last| last.get("76647426"))
        .and_then(|v| v.get(0))
        .and_then(|v| v.as_u64());

    let is_video = video_duration_ms.is_some();

    Some(GpItem {
        media_key,
        base_url,
        width,
        height,
        timestamp,
        is_video,
        video_duration_ms,
        filename: None,
        direct_video_url: None,
        auth_thumb_url: None,
        dedup_key: String::new(),
        caption: None,
        size_bytes: 0,
        is_favorite: false,
        is_archived: false,
        is_locked: false,
        is_original_quality: false,
        location_name: None,
        origin: String::new(),
        collection_key: String::new(),
        is_canonical: true,
    })
}

/// Strip the `=...` parameter suffix from a Google CDN URL.
/// E.g. `https://lh3.googleusercontent.com/p/ABC=w256-h256` → `https://lh3.googleusercontent.com/p/ABC`
pub fn strip_url_params(url: &str) -> &str {
    let boundary = url.find(['?', '#']);
    let base = match boundary {
        Some(i) => &url[..i],
        None => url,
    };
    if let Some(pos) = base.rfind('=') {
        // Only strip a path suffix like "=w256-h256", never query parameters.
        let suffix = &base[pos + 1..];
        if !suffix.is_empty()
            && suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return &url[..pos];
        }
    }
    url
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(
        media_key: &str,
        base_url: &str,
        w: u64,
        h: u64,
        ts: i64,
        dur: Option<u64>,
    ) -> Value {
        let mut last: serde_json::Map<String, Value> = serde_json::Map::new();
        if let Some(d) = dur {
            last.insert("76647426".to_string(), serde_json::json!([d]));
        }
        serde_json::json!([
            media_key,
            [base_url, w, h],
            ts,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            Value::Object(last)
        ])
    }

    #[test]
    fn strip_url_params_removes_suffix() {
        assert_eq!(
            strip_url_params("https://lh3.googleusercontent.com/p/ABC=w256-h256"),
            "https://lh3.googleusercontent.com/p/ABC"
        );
        assert_eq!(
            strip_url_params("https://lh3.googleusercontent.com/p/ABC"),
            "https://lh3.googleusercontent.com/p/ABC"
        );
    }

    #[test]
    fn parse_photo_item() {
        let d = make_item(
            "key123",
            "https://lh3.googleusercontent.com/p/ABC",
            4000,
            3000,
            1_714_521_600,
            None,
        );
        let item = parse_library_item(&d).unwrap();
        assert_eq!(item.media_key, "key123");
        assert_eq!(item.base_url, "https://lh3.googleusercontent.com/p/ABC");
        assert_eq!(item.width, 4000);
        assert_eq!(item.height, 3000);
        assert_eq!(item.timestamp, 1_714_521_600);
        assert!(!item.is_video);
        assert_eq!(item.video_duration_ms, None);
    }

    #[test]
    fn parse_video_item() {
        let d = make_item(
            "vid456",
            "https://lh3.googleusercontent.com/p/VID",
            1920,
            1080,
            1_714_521_600,
            Some(123_456),
        );
        let item = parse_library_item(&d).unwrap();
        assert!(item.is_video);
        assert_eq!(item.video_duration_ms, Some(123_456));
    }

    #[test]
    fn parse_microsecond_timestamp() {
        // Web API sometimes returns microseconds
        let d = make_item(
            "k",
            "https://lh3.googleusercontent.com/p/X",
            100,
            100,
            1_714_521_600_000_000,
            None,
        );
        let item = parse_library_item(&d).unwrap();
        assert_eq!(item.timestamp, 1_714_521_600);
    }

    #[test]
    fn gp_item_urls() {
        let item = GpItem {
            media_key: "k".into(),
            base_url: "https://lh3.googleusercontent.com/p/ABC".into(),
            width: 100,
            height: 100,
            timestamp: 0,
            is_video: false,
            video_duration_ms: None,
            filename: None,
            direct_video_url: None,
            auth_thumb_url: None,
            dedup_key: String::new(),
            caption: None,
            size_bytes: 0,
            is_favorite: false,
            is_archived: false,
            is_locked: false,
            is_original_quality: false,
            location_name: None,
            origin: String::new(),
            collection_key: String::new(),
            is_canonical: true,
        };
        assert_eq!(
            item.thumbnail_url(),
            "https://lh3.googleusercontent.com/p/ABC=w384-h384"
        );
        assert_eq!(
            item.download_image_url(),
            "https://lh3.googleusercontent.com/p/ABC=d"
        );
        assert_eq!(
            item.download_video_url(),
            "https://lh3.googleusercontent.com/p/ABC=dv"
        );
    }

    #[test]
    fn parse_library_page_extracts_items_and_next_page() {
        let item1 = make_item(
            "k1",
            "https://lh3.googleusercontent.com/p/A",
            100,
            100,
            1_000_000,
            None,
        );
        let item2 = make_item(
            "k2",
            "https://lh3.googleusercontent.com/p/B",
            200,
            200,
            2_000_000,
            Some(5000),
        );
        let data = serde_json::json!([[item1, item2], "next_token_xyz"]);
        let (items, next) = WebClient::parse_library_page(&data);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_key, "k1");
        assert_eq!(items[1].media_key, "k2");
        assert!(items[1].is_video);
        assert_eq!(next, Some("next_token_xyz".to_string()));
    }

    #[test]
    fn parse_library_page_no_next_page() {
        let item1 = make_item(
            "k1",
            "https://lh3.googleusercontent.com/p/A",
            100,
            100,
            1_000_000,
            None,
        );
        let data = serde_json::json!([[item1], null]);
        let (items, next) = WebClient::parse_library_page(&data);
        assert_eq!(items.len(), 1);
        assert_eq!(next, None);
    }
}
