//! Google Photos mobile API client using the protobuf endpoint.
//!
//! Two credential formats are supported:
//!
//! 1. **`oauth2_4/0A...` master token** (`OauthTokenClient`) â€” the `oauth_token` cookie value
//!    from `accounts.google.com`, obtained via gotohp's Embedded Setup flow.
//!    This is what you get when you do "Add Google account" â†’ "Open Google sign-in" in gotohp,
//!    then copy the `oauth_token` cookie value from browser DevTools.
//!
//! 2. **`androidId=...` string** (`MobileClient`) â€” full credential from ADB/ReVanced,
//!    same as `gotohp`/`gpmc`. Requires all fields: `androidId`, `Token`, `Email`, etc.
//!
//! Both clients implement [`GphotosClient`] so the app can use either transparently.
//!
//! Protocol references: <https://github.com/xob0t/gphotos_mobile_client>
//! and <https://github.com/xob0t/gotohp>.

use crate::{GpAlbum, GpItem, GphotosClient};
use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, ClientBuilder};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PHOTOS_USER_AGENT: &str = "com.google.android.apps.photos/49029607 (Linux; U; Android 9; en_US; Pixel XL; Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)";
const AUTH_USER_AGENT: &str = "GoogleAuth/1.4 (Pixel XL PQ2A.190205.001); gzip";
// Shared app signatures used in auth requests (same values as gpmc/gotohp)
const APP_PKG: &str = "com.google.android.apps.photos";
const APP_SIG: &str = "38918a453d07199354f8b19af05ec6562ced5788";
const PHOTOS_SIG: &str = "24bb24c05e47e0aefa68a58a766179d9b613a600";
const PHOTOS_SERVICE: &str = "oauth2:openid https://www.googleapis.com/auth/mobileapps.native https://www.googleapis.com/auth/photos.native";
const PHOTOS_SCOPE: &str = PHOTOS_SERVICE;
const CLIENT_VERSION_CODE: u64 = 49029607;
const ANDROID_API_VERSION: u64 = 28;

// Mobile API RPC endpoints (same IDs as gpmc).
const SET_FAVORITE_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5144645502632292153";
const SET_ARCHIVED_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/6715446385130606868";
const TRASH_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/17490284929287180316";
const SET_CAPTION_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/1552790390512470739";
const DASH_MANIFEST_URL_PREFIX: &str = "https://lh3.googleusercontent.com/p/";

// ---------------------------------------------------------------------------
// Shared token cache
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TokenCache {
    token: String,
    expiry: u64,
}

impl TokenCache {
    fn is_valid(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        !self.token.is_empty() && now + 60 < self.expiry
    }
}

// ---------------------------------------------------------------------------
// Shared HTTP POST helper
// ---------------------------------------------------------------------------

fn post_library_page_request(client: &Client, bearer: &str, body: Vec<u8>) -> Result<Vec<u8>> {
    let resp = client
        .post("https://photosdata-pa.googleapis.com/6439526531001121323/18047484249733410717")
        .header("Content-Type", "application/x-protobuf")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("x-goog-ext-173412678-bin", "CgcIAhClARgC")
        .header("x-goog-ext-174067345-bin", "CgIIAg==")
        .body(body)
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("library page POST failed: {e}"));
            e
        })
        .context("library page POST failed")?;

    if !resp.status().is_success() {
        let msg = format!("library page endpoint returned HTTP {}", resp.status());
        lv_log::warn("api", &msg);
        bail!("{msg}");
    }
    read_response_limited(resp, 64 * 1024 * 1024)
        .map_err(|e| {
            lv_log::error("api", &format!("reading library page response failed: {e}"));
            e
        })
        .context("reading library page response bytes")
}

fn read_response_limited(resp: reqwest::blocking::Response, max_bytes: u64) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        bail!("response is too large ({len} bytes)");
    }
    let mut bytes = Vec::new();
    resp.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .context("reading response body")?;
    if bytes.len() as u64 > max_bytes {
        bail!("response is too large");
    }
    Ok(bytes)
}

fn read_text_response_limited(resp: reqwest::blocking::Response, max_bytes: u64) -> Result<String> {
    let bytes = read_response_limited(resp, max_bytes)?;
    String::from_utf8(bytes).context("response body was not valid UTF-8")
}

/// Parse `key=value\n...` response from Google auth endpoint.
fn parse_auth_response_body(body: &str) -> HashMap<String, String> {
    body.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// Build a safe diagnostic summary of a Google auth error response without
/// echoing raw tokens, identifiers, e-mails or arbitrary response bodies.
fn safe_auth_error_summary(fields: &HashMap<String, String>, body_len: usize) -> String {
    if fields.is_empty() {
        return format!("Response: {body_len} bytes (not a key=value response; body hidden)");
    }
    let details: Vec<String> = ["Error", "ErrorSub", "Info", "Status"]
        .iter()
        .filter_map(|k| {
            fields.get(*k).map(|v| {
                let value: String = v.chars().take(80).collect();
                format!("{k}={}", lv_log::sanitize(&value))
            })
        })
        .collect();
    if details.is_empty() {
        let keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        format!(
            "Response fields: {} (values hidden)",
            if keys.is_empty() {
                "none".to_string()
            } else {
                keys.join(", ")
            }
        )
    } else {
        format!("Response: {}", details.join(", "))
    }
}

/// Exchange any credential with the Android Google auth endpoint.
/// Returns `(bearer_token, expiry_unix_secs)`.
fn exchange_for_bearer(client: &Client, form: &[(&str, &str)]) -> Result<(String, u64)> {
    let android_id = form
        .iter()
        .find(|(k, _)| *k == "androidId")
        .map(|(_, v)| *v)
        .unwrap_or("");
    let resp = client
        .post("https://android.googleapis.com/auth")
        .header("User-Agent", AUTH_USER_AGENT)
        .header("app", APP_PKG)
        .header("device", android_id)
        .header("Connection", "Keep-Alive")
        .form(form)
        .send()
        .map_err(|e| {
            lv_log::error(
                "api",
                &format!("auth POST to android.googleapis.com failed: {e}"),
            );
            e
        })
        .context("auth POST to android.googleapis.com failed")?;

    let status = resp.status();
    let body =
        read_text_response_limited(resp, 1024 * 1024).context("reading auth response body")?;

    if !status.is_success() {
        lv_log::warn("api", &format!("auth endpoint returned HTTP {status}"));
        let fields = parse_auth_response_body(&body);
        let summary = safe_auth_error_summary(&fields, body.len());
        bail!(
            "auth endpoint returned HTTP {status}.\n\
             {summary}\n\n\
             If the token is expired, re-export it from gotohp."
        );
    }

    let fields = parse_auth_response_body(&body);
    let token = fields
        .get("Auth")
        .filter(|s| !s.is_empty())
        .cloned()
        .with_context(|| {
            // Surface Google's actual error (e.g. Error=BadAuthentication) instead of a generic message.
            // Never echo token-like values (SID/LSID/Auth/Token) into logs.
            let summary = safe_auth_error_summary(&fields, body.len());
            format!(
                "auth response missing 'Auth' field.\n\
                 {summary}\n\n\
                 If the token is expired, re-export it from gotohp."
            )
        })?;

    let expiry: u64 = fields
        .get("Expiry")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok((token, expiry))
}

/// Download a JPEG thumbnail for `media_key` from the authenticated ap2 endpoint
/// (`https://ap2.googleusercontent.com/gpa/{key}=k-sg-w{w}-h{h}-rj-no`).
///
/// The caller passes the current bearer token; the `reqwest` client must be
/// built with `.gzip(true)` so compressed responses are transparently decoded.
fn fetch_mobile_thumbnail(
    client: &Client,
    bearer: &str,
    media_key: &str,
    max_w: u32,
    max_h: u32,
) -> Result<Vec<u8>> {
    let url = mobile_thumb_url(media_key, max_w, max_h);
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Accept-Encoding", "gzip")
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("thumbnail GET failed: {e}"));
            e
        })
        .context("thumbnail GET to ap2.googleusercontent.com failed")?;

    let status = resp.status();
    if !status.is_success() {
        lv_log::warn("api", &format!("thumbnail endpoint returned HTTP {status}"));
        bail!(
            "thumbnail endpoint returned HTTP {status} for media key {}â€¦",
            crate::short_key_prefix(media_key, 16)
        );
    }
    let bytes = read_response_limited(resp, 32 * 1024 * 1024)
        .context("reading thumbnail response bytes")?;
    if bytes.is_empty() {
        bail!(
            "thumbnail endpoint returned an empty body for media key {}â€¦",
            crate::short_key_prefix(media_key, 16)
        );
    }
    Ok(bytes)
}

const PREPARE_DOWNLOAD_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.preparedownloaddata.v1.PhotosPrepareDownloadDataService/PhotosPrepareDownload";

/// Build the `PhotosPrepareDownload` request body:
/// ```text
/// 1: { 1: { 1: media_key } }
/// 2: { 1: { 7: { 2: {} }, 5: { 2: {}, 3: {}, 5: { 1: {}, 3: 0 } } } }
/// ```
fn build_prepare_download_proto(media_key: &str) -> Vec<u8> {
    fn varint_field(fno: u32, v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint((fno as u64) << 3, &mut out);
        encode_varint(v, &mut out);
        out
    }
    fn bytes_field(fno: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint(((fno as u64) << 3) | 2, &mut out);
        encode_varint(data.len() as u64, &mut out);
        out.extend_from_slice(data);
        out
    }
    fn msg_field(fno: u32, fields: &[Vec<u8>]) -> Vec<u8> {
        bytes_field(fno, &fields.concat())
    }

    let key_msg = msg_field(1, &[bytes_field(1, media_key.as_bytes())]); // 1.1.1 = media key
    let top1 = msg_field(1, &[key_msg]);

    let f7 = msg_field(7, &[msg_field(2, &[])]);
    let f5_5 = msg_field(5, &[msg_field(1, &[]), varint_field(3, 0)]);
    let top2 = msg_field(
        2,
        &[
            msg_field(1, &[f7]),
            msg_field(5, &[msg_field(2, &[]), msg_field(3, &[]), f5_5]),
        ],
    );

    [top1, top2].concat()
}

/// Extract the fresh download URL from a `PhotosPrepareDownload` response:
/// ```text
/// 1: { 5: { 1: kind, 2: photo { 5: edited, 6: original }, 3: video { 5: url } } }
/// ```
fn parse_prepare_download_response(data: &[u8]) -> Result<String> {
    let top = pb_parse(data).context("prepare-download response is not valid protobuf")?;
    let f1 = top
        .iter()
        .find_map(|(f, n)| if *f == 1 { pb_msg(n) } else { None })
        .context("prepare-download response missing field 1")?;
    let f5 = pb_get(&f1, 5)
        .and_then(pb_msg)
        .context("prepare-download response missing download info (1.5)")?;
    let container = pb_get(&f5, 2)
        .and_then(pb_msg)
        .or_else(|| pb_get(&f5, 3).and_then(pb_msg))
        .context("prepare-download response has no URL container (1.5.2 / 1.5.3)")?;
    let raw = pb_get(&container, 6)
        .and_then(pb_str)
        .or_else(|| pb_get(&container, 5).and_then(pb_str))
        .context("prepare-download response has no download URL (field 5/6)")?;
    Ok(crate::validate_google_url(raw)
        .context("prepare-download response returned an untrusted URL")?
        .to_string())
}

/// Ask the mobile API for a fresh, short-lived download URL for `media_key`.
fn fetch_prepared_download_url(client: &Client, bearer: &str, media_key: &str) -> Result<String> {
    let body = build_prepare_download_proto(media_key);
    let resp = client
        .post(PREPARE_DOWNLOAD_URL)
        .header("Content-Type", "application/x-protobuf")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("x-goog-ext-173412678-bin", "CgcIAhClARgC")
        .header("x-goog-ext-174067345-bin", "CgIIAg==")
        .body(body)
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("prepare-download POST failed: {e}"));
            e
        })
        .context("prepare-download POST failed")?;
    let status = resp.status();
    if !status.is_success() {
        lv_log::warn(
            "api",
            &format!("prepare-download endpoint returned HTTP {status}"),
        );
        bail!("prepare-download endpoint returned HTTP {status}");
    }
    let bytes =
        read_response_limited(resp, 1024 * 1024).context("reading prepare-download response")?;
    parse_prepare_download_response(&bytes).map_err(|e| {
        lv_log::error("api", &format!("prepare-download response invalid: {e}"));
        e
    })
}

fn resolve_mobile_download_url(
    prepare_client: &Client,
    bearer: &str,
    media_key: &str,
    fallback_url: &str,
) -> Result<String> {
    match fetch_prepared_download_url(prepare_client, bearer, media_key) {
        Ok(u) => Ok(u),
        Err(e) if !fallback_url.is_empty() => {
            lv_log::warn(
                "api",
                &format!("prepare-download failed; using fallback URL: {e}"),
            );
            Ok(crate::validate_google_url(fallback_url)
                .context("fallback download URL is not a trusted Google HTTPS URL")?
                .to_string())
        }
        Err(e) => Err(e),
    }
}

/// Authenticated GET (bearer + photos UA). Prefers a fresh URL from
/// `PhotosPrepareDownload`; falls back to `fallback_url` from the listing if
/// the RPC fails.
fn download_mobile_item(
    prepare_client: &Client,
    client: &Client,
    bearer: &str,
    media_key: &str,
    fallback_url: &str,
) -> Result<reqwest::blocking::Response> {
    let url = resolve_mobile_download_url(prepare_client, bearer, media_key, fallback_url)?;
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {bearer}"))
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("download GET failed: {e}"));
            e
        })
        .context("authenticated download GET failed")?;
    let status = resp.status();
    if !status.is_success() {
        lv_log::warn("api", &format!("download endpoint returned HTTP {status}"));
        bail!(
            "download endpoint returned HTTP {status} for media key {}â€¦",
            crate::short_key_prefix(media_key, 16)
        );
    }
    Ok(resp)
}

fn mobile_download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(PHOTOS_USER_AGENT)
        .http_status_as_error(false)
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_per_write(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Download the full original bytes of a mobile item into memory.
fn fetch_mobile_item_bytes(client: &Client, bearer: &str, item: &GpItem) -> Result<Vec<u8>> {
    let fallback = if item.is_video {
        item.download_video_url()
    } else {
        item.download_image_url()
    };
    let resp = download_mobile_item(client, client, bearer, &item.media_key, &fallback)?;
    read_response_limited(resp, 512 * 1024 * 1024).context("reading downloaded item bytes")
}

/// Stream the full original bytes of a mobile item to `dest`.
fn stream_mobile_item_to_file(
    prepare_client: &Client,
    bearer: &str,
    item: &GpItem,
    dest: &std::path::Path,
) -> Result<()> {
    stream_mobile_item_to_file_progress(prepare_client, bearer, item, dest, &|_, _| {})
}

/// Stream the full original bytes of a mobile item to `dest`, reporting
/// `(downloaded_bytes, total_bytes)` as chunks arrive. Used to feed the
/// progressive [`crate::GrowingFileServer`] while the original downloads.
fn stream_mobile_item_to_file_progress(
    prepare_client: &Client,
    bearer: &str,
    item: &GpItem,
    dest: &std::path::Path,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> Result<()> {
    let fallback = if item.is_video {
        item.download_video_url()
    } else {
        item.download_image_url()
    };
    let url = resolve_mobile_download_url(prepare_client, bearer, &item.media_key, &fallback)?;
    let agent = mobile_download_agent();
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {bearer}")),
        ("Accept-Encoding".to_string(), "identity".to_string()),
    ];
    let resp = crate::get_url_with_redirects(&agent, &url, &headers, true)
        .context("authenticated download GET failed")?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        lv_log::warn("api", &format!("download endpoint returned HTTP {status}"));
        bail!(
            "download endpoint returned HTTP {status} for media key {}…",
            crate::short_key_prefix(&item.media_key, 16)
        );
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    progress(0, total);
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::File::create(dest)
        .with_context(|| format!("failed to create {}", dest.display()))?;
    let mut buf = vec![0u8; 128 * 1024];
    let mut downloaded = 0u64;
    let result = (|| -> Result<()> {
        loop {
            let n = reader
                .read(&mut buf)
                .with_context(|| format!("failed to read download for {}", dest.display()))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .with_context(|| format!("failed to write {}", dest.display()))?;
            downloaded += n as u64;
            progress(downloaded, total);
        }
        if total > 0 && downloaded != total {
            bail!("download ended early ({downloaded} of {total} bytes)");
        }
        file.flush()
            .with_context(|| format!("failed to flush {}", dest.display()))?;
        Ok(())
    })();
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(dest);
    } else {
        progress(downloaded, total.max(downloaded));
    }
    result
}

// ---------------------------------------------------------------------------
// Library actions (favorite / archive / trash / caption) â€” mobile API
// ---------------------------------------------------------------------------

fn pb_varint_field(fno: u32, v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    encode_varint((fno as u64) << 3, &mut out);
    encode_varint(v, &mut out);
    out
}

fn pb_bytes_field(fno: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_varint(((fno as u64) << 3) | 2, &mut out);
    encode_varint(data.len() as u64, &mut out);
    out.extend_from_slice(data);
    out
}

fn pb_msg_field(fno: u32, fields: &[Vec<u8>]) -> Vec<u8> {
    pb_bytes_field(fno, &fields.concat())
}

/// `set_favorite`: `1: {2: dedup_key}`, `2: {1: action}` (1 = favorite,
/// 2 = unfavorite), `3: {1: {19: {}}}`.
fn build_set_favorite_proto(dedup_key: &str, is_favorite: bool) -> Vec<u8> {
    let action = if is_favorite { 1 } else { 2 };
    [
        pb_msg_field(1, &[pb_bytes_field(2, dedup_key.as_bytes())]),
        pb_msg_field(2, &[pb_varint_field(1, action)]),
        pb_msg_field(3, &[pb_msg_field(1, &[pb_msg_field(19, &[])])]),
    ]
    .concat()
}

/// `set_archived`: repeated `1: {1: key, 2: {1: action}}`, `3: 1`.
fn build_set_archived_proto(dedup_keys: &[String], is_archived: bool) -> Vec<u8> {
    let action = if is_archived { 1 } else { 2 };
    let mut fields = Vec::new();
    for key in dedup_keys {
        fields.push(pb_msg_field(
            1,
            &[
                pb_bytes_field(1, key.as_bytes()),
                pb_msg_field(2, &[pb_varint_field(1, action)]),
            ],
        ));
    }
    fields.push(pb_varint_field(3, 1));
    fields.concat()
}

#[derive(Clone, Copy)]
enum TrashOp {
    Trash,
    Restore,
    DeletePermanently,
}

/// Trash / restore / permanently-delete request bodies (gpmc `MOVE_TO_TRASH`,
/// `RESTORE_FROM_TRASH`, `DELETE_PERMANENTLY`).
fn build_trash_proto(dedup_keys: &[String], op: TrashOp) -> Vec<u8> {
    fn client_info() -> Vec<u8> {
        pb_msg_field(
            9,
            &[
                pb_varint_field(1, 5),
                pb_msg_field(
                    2,
                    &[
                        pb_varint_field(1, CLIENT_VERSION_CODE),
                        pb_bytes_field(2, ANDROID_API_VERSION.to_string().as_bytes()),
                    ],
                ),
            ],
        )
    }
    fn media_info() -> Vec<u8> {
        pb_msg_field(
            8,
            &[pb_msg_field(
                4,
                &[
                    pb_msg_field(2, &[]),
                    pb_msg_field(3, &[pb_msg_field(1, &[])]),
                    pb_msg_field(4, &[]),
                    pb_msg_field(5, &[pb_msg_field(1, &[])]),
                ],
            )],
        )
    }

    let mut fields = Vec::new();
    match op {
        TrashOp::Trash => {
            fields.push(pb_varint_field(2, 1));
            for key in dedup_keys {
                fields.push(pb_bytes_field(3, key.as_bytes()));
            }
            fields.push(pb_varint_field(4, 1));
            fields.push(media_info());
            fields.push(client_info());
        }
        TrashOp::Restore => {
            fields.push(pb_varint_field(2, 3));
            for key in dedup_keys {
                fields.push(pb_bytes_field(3, key.as_bytes()));
            }
            fields.push(pb_varint_field(4, 2));
            fields.push(pb_msg_field(
                8,
                &[pb_msg_field(
                    4,
                    &[
                        pb_msg_field(2, &[]),
                        pb_msg_field(3, &[pb_msg_field(1, &[])]),
                    ],
                )],
            ));
            fields.push(client_info());
        }
        TrashOp::DeletePermanently => {
            fields.push(pb_varint_field(2, 2));
            for key in dedup_keys {
                fields.push(pb_bytes_field(3, key.as_bytes()));
            }
            fields.push(pb_varint_field(4, 2));
            fields.push(media_info());
            fields.push(pb_bytes_field(9, b""));
        }
    }
    fields.concat()
}

/// `set_caption`: `2: caption`, `3: dedup_key`.
fn build_set_caption_proto(dedup_key: &str, caption: &str) -> Vec<u8> {
    [
        pb_bytes_field(2, caption.as_bytes()),
        pb_bytes_field(3, dedup_key.as_bytes()),
    ]
    .concat()
}

fn post_action(client: &Client, bearer: &str, url: &str, body: Vec<u8>, what: &str) -> Result<()> {
    let resp = client
        .post(url)
        .header("Content-Type", "application/x-protobuf")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("x-goog-ext-173412678-bin", "CgcIAhClARgC")
        .header("x-goog-ext-174067345-bin", "CgIIAg==")
        .body(body)
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("{what} request failed: {e}"));
            e
        })
        .with_context(|| format!("{what} request failed"))?;
    let status = resp.status();
    if !status.is_success() {
        lv_log::warn("api", &format!("{what} failed: HTTP {status}"));
        bail!("{what} failed: HTTP {status}");
    }
    Ok(())
}

fn mobile_set_favorite(
    client: &Client,
    bearer: &str,
    dedup_key: &str,
    is_favorite: bool,
) -> Result<()> {
    post_action(
        client,
        bearer,
        SET_FAVORITE_URL,
        build_set_favorite_proto(dedup_key, is_favorite),
        "set favorite",
    )
}

fn mobile_set_archived(
    client: &Client,
    bearer: &str,
    dedup_keys: &[String],
    is_archived: bool,
) -> Result<()> {
    post_action(
        client,
        bearer,
        SET_ARCHIVED_URL,
        build_set_archived_proto(dedup_keys, is_archived),
        if is_archived { "archive" } else { "unarchive" },
    )
}

fn mobile_trash_op(
    client: &Client,
    bearer: &str,
    dedup_keys: &[String],
    op: TrashOp,
) -> Result<()> {
    let what = match op {
        TrashOp::Trash => "move to trash",
        TrashOp::Restore => "restore from trash",
        TrashOp::DeletePermanently => "delete permanently",
    };
    post_action(
        client,
        bearer,
        TRASH_URL,
        build_trash_proto(dedup_keys, op),
        what,
    )
}

fn mobile_set_caption(client: &Client, bearer: &str, dedup_key: &str, caption: &str) -> Result<()> {
    post_action(
        client,
        bearer,
        SET_CAPTION_URL,
        build_set_caption_proto(dedup_key, caption),
        "set caption",
    )
}

/// Fetch the DASH manifest (`=mm,dash-vm`) for a video media key. The
/// manifest is an MPD document with separate audio and video representations
/// whose segments are byte ranges on public `googlevideo.com` URLs.
fn mobile_dash_manifest(client: &Client, bearer: &str, media_key: &str) -> Result<String> {
    let url = format!("{DASH_MANIFEST_URL_PREFIX}{media_key}%3Dmm%2Cdash-vm");
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {bearer}"))
        .body("")
        .send()
        .map_err(|e| {
            lv_log::error("api", &format!("DASH manifest request failed: {e}"));
            e
        })
        .context("DASH manifest request failed")?;
    let status = resp.status();
    if !status.is_success() {
        lv_log::warn(
            "api",
            &format!("DASH manifest request returned HTTP {status}"),
        );
        bail!("DASH manifest request failed: HTTP {status}");
    }
    let text = read_text_response_limited(resp, 16 * 1024 * 1024)
        .context("failed to read DASH manifest body")?;
    if !text.contains("<MPD") {
        lv_log::error("api", "DASH manifest response was not an MPD document");
        bail!("DASH manifest response was not an MPD document");
    }
    Ok(text)
}

/// Build an authenticated streaming source for `item`: a freshly prepared
/// download URL plus the bearer header.
fn mobile_stream_source(client: &Client, bearer: &str, item: &GpItem) -> Result<crate::HttpSource> {
    let fallback = if item.is_video {
        item.download_video_url()
    } else {
        item.download_image_url()
    };
    let url = match fetch_prepared_download_url(client, bearer, &item.media_key) {
        Ok(u) => u,
        Err(e) if !fallback.is_empty() => {
            lv_log::warn(
                "api",
                &format!("prepare-download failed; using fallback URL: {e}"),
            );
            crate::validate_google_url(&fallback)
                .context("fallback download URL is not a trusted Google HTTPS URL")?
                .to_string()
        }
        Err(e) => return Err(e),
    };
    Ok(crate::HttpSource {
        url,
        headers: vec![("Authorization".to_string(), format!("Bearer {bearer}"))],
    })
}

// ---------------------------------------------------------------------------
// Embedded Setup account flow (same as gotohp)
// ---------------------------------------------------------------------------

/// Percent-encode a credential value (unreserved chars kept, everything else
/// `%XX`; space becomes `%20`, not `+`, so `parse_auth_data` round-trips it).
fn encode_credential_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_google_photos_credential(email: &str, master_token: &str, android_id: &str) -> String {
    let fields = [
        ("androidId", android_id),
        ("app", APP_PKG),
        ("callerPkg", APP_PKG),
        ("callerSig", PHOTOS_SIG),
        ("client_sig", PHOTOS_SIG),
        ("device_country", "us"),
        ("Email", email),
        ("google_play_services_version", "240913000"),
        ("lang", "en_US"),
        ("oauth2_foreground", "1"),
        ("operatorCountry", "us"),
        ("sdk_version", "33"),
        ("service", PHOTOS_SERVICE),
        ("source", "android"),
        ("Token", master_token),
    ];
    fields
        .iter()
        .map(|(k, v)| format!("{k}={}", encode_credential_value(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn random_android_id() -> Result<String> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf)
        .map_err(|e| anyhow::anyhow!("failed to generate random Android ID: {e:?}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Add a Google account using gotohp's Embedded Setup login flow.
///
/// 1. The user opens `https://accounts.google.com/EmbeddedSetup`, signs in,
///    and copies the `oauth_token` cookie value for `accounts.google.com`.
/// 2. This exchanges that one-time token at `android.clients.google.com/auth`
///    (`service=ac2dm`) for a durable master token and the account email.
/// 3. It builds a full `androidId=...&Token=...` Photos credential (same
///    fields as gotohp) and validates it by fetching a bearer token.
///
/// Returns `(email, credential_string)`.  The oauth token itself is single-use
/// and is never stored.
pub fn add_google_account_from_oauth_token(oauth_token: &str) -> Result<(String, String)> {
    let mut token = oauth_token.trim().to_string();
    if let Some(rest) = token.strip_prefix("oauth_token=") {
        token = rest.trim().to_string();
    }
    if token.len() < 16 || token.len() > 8192 || token.contains(['\r', '\n']) {
        bail!("Enter the oauth_token cookie value from Google Embedded Setup");
    }
    let android_id = random_android_id()?;
    let client = ClientBuilder::new()
        .gzip(true)
        .user_agent("GoogleAuth/1.4")
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(45))
        .build()
        .context("failed to build auth HTTP client")?;
    let form = [
        ("accountType", "HOSTED_OR_GOOGLE"),
        ("Email", "oauth-token@example.com"),
        ("has_permission", "1"),
        ("add_account", "1"),
        ("ACCESS_TOKEN", "1"),
        ("Token", token.as_str()),
        ("service", "ac2dm"),
        ("source", "android"),
        ("androidId", android_id.as_str()),
        ("device_country", "us"),
        ("operatorCountry", "us"),
        ("lang", "en"),
        ("sdk_version", "17"),
        ("google_play_services_version", "240913000"),
        ("client_sig", APP_SIG),
        ("callerSig", APP_SIG),
        ("droidguard_results", "dummy123"),
    ];
    let resp = client
        .post("https://android.clients.google.com/auth")
        .header("Accept-Encoding", "identity")
        .header("User-Agent", "GoogleAuth/1.4")
        .form(&form)
        .send()
        .map_err(|e| {
            lv_log::error(
                "api",
                &format!("contacting Google authentication failed: {e}"),
            );
            e
        })
        .context("contacting Google authentication failed")?;
    let status = resp.status();
    let body = read_text_response_limited(resp, 1024 * 1024).unwrap_or_default();
    if !status.is_success() {
        lv_log::warn(
            "api",
            &format!("Google authentication returned HTTP {status}"),
        );
        bail!("Google authentication returned HTTP {status}");
    }
    let fields = parse_auth_response_body(&body);
    if let Some(code) = fields.get("Error").filter(|s| !s.is_empty()) {
        let msg = match code.as_str() {
            "BadAuthentication" => {
                "Google rejected the oauth_token; obtain a fresh cookie and try again"
            }
            "NeedsBrowser" => "Google requires a fresh Embedded Setup sign-in",
            "MissingDroidguard" => "Google rejected the device verification data",
            other => {
                // Never echo anything beyond a short, sanitized error code.
                let safe: String = other
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(40)
                    .collect();
                if safe.is_empty() {
                    return Err(anyhow::anyhow!("Google authentication failed"));
                }
                return Err(anyhow::anyhow!("Google authentication failed with {safe}"));
            }
        };
        bail!("{msg}");
    }
    let master_token = fields
        .get("Token")
        .filter(|s| !s.is_empty())
        .context("Google authentication response did not contain a master token")?;
    let email = fields
        .get("Email")
        .map(|s| s.trim().to_string())
        .filter(|e| e.contains('@') && !e.chars().any(|c| c.is_whitespace() || c.is_control()))
        .context("Google authentication response did not contain a valid account email")?;
    let credential = build_google_photos_credential(&email, master_token, &android_id);
    // Validate by exchanging for a bearer token (same check gotohp performs).
    let mut check = MobileClient::new(&credential)
        .context("Google Photos rejected the new credential (invalid credential format)")?;
    check
        .bearer_token()
        .context("Google Photos rejected the new credential")?;
    Ok((email, credential))
}

// ---------------------------------------------------------------------------
// OauthTokenClient â€” master tokens (`aas_et/...`, `oauth2rt_...`) and fresh
// one-time web tokens (`oauth2_4/...`) exchanged via the gpsoauth flow
// ---------------------------------------------------------------------------

/// Step 1 of the gpsoauth web-token flow (`perform_oauth`): exchange a
/// one-time `oauth2_4/...` web token for a durable master token
/// (`oauth2rt_...`). Tries `android.clients.google.com` first, then
/// `android.googleapis.com` as a fallback.
fn exchange_web_token_for_master(
    client: &Client,
    web_token: &str,
    email: &str,
    android_id: &str,
) -> Result<String> {
    let form = [
        ("accountType", "HOSTED_OR_GOOGLE"),
        ("Email", email),
        ("has_permission", "1"),
        ("add_account", "1"),
        ("ACCESS_TOKEN", "1"),
        ("Token", web_token),
        ("service", "ac2dm"),
        ("source", "android"),
        ("androidId", android_id),
        ("device_country", "us"),
        ("operatorCountry", "us"),
        ("lang", "en"),
        ("sdk_version", "17"),
        ("google_play_services_version", "240913000"),
        ("client_sig", APP_SIG),
        ("callerSig", APP_SIG),
        ("droidguard_results", "dummy123"),
    ];

    let mut last_err: Option<anyhow::Error> = None;
    for url in [
        "https://android.clients.google.com/auth",
        "https://android.googleapis.com/auth",
    ] {
        let resp = match client
            .post(url)
            .header("User-Agent", AUTH_USER_AGENT)
            .header("app", APP_PKG)
            .header("device", android_id)
            .header("Connection", "Keep-Alive")
            .form(&form)
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow::anyhow!("POST {url} failed: {e}"));
                continue;
            }
        };
        let status = resp.status();
        let body = read_text_response_limited(resp, 1024 * 1024).unwrap_or_default();
        if !status.is_success() {
            last_err = Some(anyhow::anyhow!(
                "{url} returned HTTP {status} ({} bytes)",
                body.len()
            ));
            continue;
        }
        let fields = parse_auth_response_body(&body);
        if let Some(tok) = fields.get("Token").filter(|s| !s.is_empty()) {
            return Ok(tok.clone());
        }
        let keys: Vec<&str> = fields
            .iter()
            .filter(|(k, _)| k.as_str() != "Token")
            .map(|(k, _)| k.as_str())
            .collect();
        let safe_errors: Vec<String> = ["Error", "ErrorSub", "Info", "Status"]
            .iter()
            .filter_map(|k| {
                fields
                    .get(*k)
                    .map(|v| format!("{k}={}", v.chars().take(80).collect::<String>()))
            })
            .collect();
        last_err = Some(anyhow::anyhow!(
            "{url} response missing 'Token' field (fields: {}; {}). \
             The web token may be expired or already used.",
            if keys.is_empty() {
                "none".to_string()
            } else {
                keys.join(", ")
            },
            if safe_errors.is_empty() {
                "no error detail".to_string()
            } else {
                safe_errors.join(", ")
            }
        ));
    }
    let err = last_err.unwrap_or_else(|| anyhow::anyhow!("web token exchange failed"));
    lv_log::error("api", &format!("web token exchange failed: {err}"));
    Err(err)
}

/// Client that authenticates with an Android master token.
///
/// Two ways to construct it:
///
/// * [`OauthTokenClient::new`] â€” pass a durable master token (`aas_et/...` or
///   `oauth2rt_...`). No network call is made until the first API request.
/// * [`OauthTokenClient::from_web_token`] â€” pass a fresh, unused
///   `oauth2_4/...` `oauth_token` cookie value plus the account email. The
///   one-time web token is exchanged for a master token immediately (the web
///   token is single-use; store/reuse the resulting master token instead).
pub struct OauthTokenClient {
    master_token: String,
    email: Option<String>,
    android_id: String,
    token_cache: TokenCache,
    client: Client,
}

impl OauthTokenClient {
    /// Build a client from a durable master token (`aas_et/...` or `oauth2rt_...`).
    pub fn new(master_token: &str) -> Result<Self> {
        let token = master_token.trim().to_string();
        if token.is_empty() {
            bail!("master token is empty");
        }
        if token.starts_with("oauth2_") {
            bail!(
                "this looks like a single-use web oauth_token (oauth2_...); \
                 exchange it once with OauthTokenClient::from_web_token(token, email) \
                 and store the resulting oauth2rt_... master token"
            );
        }
        if !token.starts_with("aas_et/") && !token.starts_with("oauth2rt_") {
            bail!(
                "unrecognised token format: expected a master token starting with \
                 'aas_et/' or 'oauth2rt_', or use from_web_token() for an oauth2_... web token"
            );
        }
        let client = ClientBuilder::new()
            .gzip(true)
            .user_agent(PHOTOS_USER_AGENT)
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(45))
            .redirect(crate::google_https_redirect_policy())
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            master_token: token,
            email: None,
            android_id: random_android_id()?,
            token_cache: TokenCache::default(),
            client,
        })
    }

    /// Build a client from a fresh, unused web `oauth_token` (`oauth2_4/...`)
    /// and the Google account email. Performs the gpsoauth `perform_oauth`
    /// exchange (POST to the Android auth endpoint with `service=ac2dm`) and
    /// stores the returned master token.
    pub fn from_web_token(web_token: &str, email: &str) -> Result<Self> {
        let web_token = web_token.trim();
        let email = email.trim();
        if web_token.is_empty() {
            bail!("web oauth token is empty");
        }
        if email.is_empty() {
            bail!("email is required to exchange a web oauth token");
        }
        if !web_token.starts_with("oauth2_") {
            bail!("expected a web oauth token starting with 'oauth2_'");
        }
        let client = ClientBuilder::new()
            .gzip(true)
            .user_agent(PHOTOS_USER_AGENT)
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(45))
            .redirect(crate::google_https_redirect_policy())
            .build()
            .context("failed to build reqwest client")?;
        let android_id = random_android_id()?;
        let master_token = exchange_web_token_for_master(&client, web_token, email, &android_id)?;
        Ok(Self {
            master_token,
            email: Some(email.to_string()),
            android_id,
            token_cache: TokenCache::default(),
            client,
        })
    }

    fn bearer_token(&mut self) -> Result<&str> {
        if !self.token_cache.is_valid() {
            let mut form: Vec<(&str, &str)> = vec![
                ("Token", self.master_token.as_str()),
                ("app", APP_PKG),
                ("client_sig", APP_SIG),
                ("callerPkg", APP_PKG),
                ("callerSig", APP_SIG),
                ("service", PHOTOS_SCOPE),
                ("androidId", self.android_id.as_str()),
                ("sdk_version", "28"),
                ("device_country", "us"),
                ("lang", "en_US"),
                ("oauth2_foreground", "1"),
                ("google_play_services_version", "214815022"),
                ("droidguard_results", "dummy123"),
            ];
            if let Some(email) = &self.email {
                form.push(("Email", email.as_str()));
                form.push(("accountType", "HOSTED_OR_GOOGLE"));
            }
            let (tok, exp) = exchange_for_bearer(&self.client, &form)?;
            self.token_cache.token = tok;
            self.token_cache.expiry = exp;
        }
        Ok(&self.token_cache.token)
    }

    fn post_library_page_inner(&mut self, resume_token: &str) -> Result<Vec<u8>> {
        let proto_body = build_library_page_proto(resume_token);
        let bearer = self.bearer_token()?.to_string();
        post_library_page_request(&self.client, &bearer, proto_body)
    }
}

impl GphotosClient for OauthTokenClient {
    fn list_page(&mut self, page_id: Option<&str>) -> Result<(Vec<GpItem>, Option<String>)> {
        let raw = self.post_library_page_inner(page_id.unwrap_or(""))?;
        parse_library_page_response(&raw)
    }

    fn get_item_download_url(&mut self, media_key: &str) -> Result<String> {
        let bearer = self.bearer_token()?.to_string();
        fetch_prepared_download_url(&self.client, &bearer, media_key)
    }

    fn get_thumbnail(&mut self, media_key: &str, max_w: u32, max_h: u32) -> Result<Vec<u8>> {
        let bearer = self.bearer_token()?.to_string();
        fetch_mobile_thumbnail(&self.client, &bearer, media_key, max_w, max_h)
    }

    fn download_item(&mut self, item: &GpItem) -> Result<Vec<u8>> {
        let bearer = self.bearer_token()?.to_string();
        fetch_mobile_item_bytes(&self.client, &bearer, item)
    }

    fn download_item_to_file(&mut self, item: &GpItem, dest: &std::path::Path) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        stream_mobile_item_to_file(&self.client, &bearer, item, dest)
    }

    fn download_item_to_file_progress(
        &mut self,
        item: &GpItem,
        dest: &std::path::Path,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        stream_mobile_item_to_file_progress(&self.client, &bearer, item, dest, progress)
    }

    fn list_albums(&mut self) -> Result<Vec<GpAlbum>> {
        let raw = self.post_library_page_inner("")?;
        Ok(parse_library_albums(&raw))
    }

    fn get_stream_source(&mut self, item: &GpItem) -> Result<crate::HttpSource> {
        let bearer = self.bearer_token()?.to_string();
        mobile_stream_source(&self.client, &bearer, item)
    }

    fn get_dash_manifest(&mut self, media_key: &str) -> Result<String> {
        let bearer = self.bearer_token()?.to_string();
        mobile_dash_manifest(&self.client, &bearer, media_key)
    }

    fn set_favorite(&mut self, dedup_key: &str, is_favorite: bool) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_favorite(&self.client, &bearer, dedup_key, is_favorite)
    }

    fn set_archived(&mut self, dedup_keys: &[String], is_archived: bool) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_archived(&self.client, &bearer, dedup_keys, is_archived)
    }

    fn move_to_trash(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(&self.client, &bearer, dedup_keys, TrashOp::Trash)
    }

    fn restore_from_trash(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(&self.client, &bearer, dedup_keys, TrashOp::Restore)
    }

    fn delete_permanently(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(
            &self.client,
            &bearer,
            dedup_keys,
            TrashOp::DeletePermanently,
        )
    }

    fn set_caption(&mut self, dedup_key: &str, caption: &str) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_caption(&self.client, &bearer, dedup_key, caption)
    }
}

// ---------------------------------------------------------------------------
// MobileClient â€” for the full `androidId=...` credential string
// ---------------------------------------------------------------------------

pub struct MobileClient {
    auth_data: HashMap<String, String>,
    token_cache: TokenCache,
    client: Client,
}

impl MobileClient {
    /// Create a new MobileClient from the `androidId=...&Token=...` credential string.
    pub fn new(auth_data: &str) -> Result<Self> {
        let parsed = parse_auth_data(auth_data)
            .context("failed to parse auth_data â€” expected key=value pairs separated by '&'")?;

        let required = [
            "androidId",
            "Token",
            "Email",
            "app",
            "client_sig",
            "callerPkg",
            "callerSig",
            "device_country",
            "lang",
            "oauth2_foreground",
            "sdk_version",
            "service",
            "google_play_services_version",
        ];
        for key in required {
            if !parsed.contains_key(key) {
                bail!("auth_data is missing required field '{key}'");
            }
        }

        let client = ClientBuilder::new()
            .gzip(true)
            .user_agent(PHOTOS_USER_AGENT)
            // Never let a stalled API connection hang the caller forever
            // (this used to leave the viewer stuck on "Preparing stream...").
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(45))
            .redirect(crate::google_https_redirect_policy())
            .build()
            .context("failed to build reqwest client")?;
        Ok(Self {
            auth_data: parsed,
            token_cache: TokenCache::default(),
            client,
        })
    }

    fn bearer_token(&mut self) -> Result<&str> {
        if !self.token_cache.is_valid() {
            let ad = &self.auth_data;
            let form = [
                ("androidId", ad["androidId"].as_str()),
                ("app", APP_PKG),
                ("client_sig", ad["client_sig"].as_str()),
                ("callerPkg", APP_PKG),
                ("callerSig", ad["callerSig"].as_str()),
                ("device_country", ad["device_country"].as_str()),
                ("Email", ad["Email"].as_str()),
                (
                    "google_play_services_version",
                    ad["google_play_services_version"].as_str(),
                ),
                ("lang", ad["lang"].as_str()),
                ("oauth2_foreground", ad["oauth2_foreground"].as_str()),
                ("sdk_version", ad["sdk_version"].as_str()),
                ("service", ad["service"].as_str()),
                ("Token", ad["Token"].as_str()),
            ];
            let (tok, exp) = exchange_for_bearer(&self.client, &form)?;
            self.token_cache.token = tok;
            self.token_cache.expiry = exp;
        }
        Ok(&self.token_cache.token)
    }

    fn post_library_page_inner(&mut self, resume_token: &str) -> Result<Vec<u8>> {
        let proto_body = build_library_page_proto(resume_token);
        let bearer = self.bearer_token()?.to_string();
        post_library_page_request(&self.client, &bearer, proto_body)
    }

    /// Debug helper: returns the raw library-page response bytes for the first page.
    #[cfg(any(test, feature = "debug-api"))]
    pub fn debug_raw_library_page(&mut self) -> Result<Vec<u8>> {
        self.post_library_page_inner("")
    }

    /// Debug helper: current bearer token (for live-verification examples only).
    #[cfg(any(test, feature = "debug-api"))]
    #[doc(hidden)]
    pub fn debug_bearer(&mut self) -> Result<String> {
        self.bearer_token().map(str::to_string)
    }

    /// Debug helper: send an authenticated GET (bearer + photos UA) and report
    /// `(status, content_type, content_range, content_length)` without reading
    /// the body. Used by live-verification examples.
    #[cfg(any(test, feature = "debug-api"))]
    #[doc(hidden)]
    pub fn debug_probe_url(
        &mut self,
        url: &str,
        range: Option<&str>,
    ) -> Result<(u16, String, String, String)> {
        let url = crate::validate_google_url(url).context("refusing untrusted debug probe URL")?;
        let bearer = self.bearer_token()?.to_string();
        let mut req = self
            .client
            .get(url.as_str())
            .header("Authorization", format!("Bearer {bearer}"));
        if let Some(r) = range {
            req = req.header("Range", r);
        }
        let resp = req.send().context("probe GET failed")?;
        let status = resp.status().as_u16();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_string()
        };
        Ok((
            status,
            header("content-type"),
            header("content-range"),
            header("content-length"),
        ))
    }
}

impl GphotosClient for MobileClient {
    fn list_page(&mut self, page_id: Option<&str>) -> Result<(Vec<GpItem>, Option<String>)> {
        let raw = self.post_library_page_inner(page_id.unwrap_or(""))?;
        parse_library_page_response(&raw)
    }

    fn get_item_download_url(&mut self, media_key: &str) -> Result<String> {
        let bearer = self.bearer_token()?.to_string();
        fetch_prepared_download_url(&self.client, &bearer, media_key)
    }

    fn get_thumbnail(&mut self, media_key: &str, max_w: u32, max_h: u32) -> Result<Vec<u8>> {
        let bearer = self.bearer_token()?.to_string();
        fetch_mobile_thumbnail(&self.client, &bearer, media_key, max_w, max_h)
    }

    fn download_item(&mut self, item: &GpItem) -> Result<Vec<u8>> {
        let bearer = self.bearer_token()?.to_string();
        fetch_mobile_item_bytes(&self.client, &bearer, item)
    }

    fn download_item_to_file(&mut self, item: &GpItem, dest: &std::path::Path) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        stream_mobile_item_to_file(&self.client, &bearer, item, dest)
    }

    fn download_item_to_file_progress(
        &mut self,
        item: &GpItem,
        dest: &std::path::Path,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        stream_mobile_item_to_file_progress(&self.client, &bearer, item, dest, progress)
    }

    fn list_albums(&mut self) -> Result<Vec<GpAlbum>> {
        let raw = self.post_library_page_inner("")?;
        Ok(parse_library_albums(&raw))
    }

    fn get_stream_source(&mut self, item: &GpItem) -> Result<crate::HttpSource> {
        let bearer = self.bearer_token()?.to_string();
        mobile_stream_source(&self.client, &bearer, item)
    }

    fn get_dash_manifest(&mut self, media_key: &str) -> Result<String> {
        let bearer = self.bearer_token()?.to_string();
        mobile_dash_manifest(&self.client, &bearer, media_key)
    }

    fn set_favorite(&mut self, dedup_key: &str, is_favorite: bool) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_favorite(&self.client, &bearer, dedup_key, is_favorite)
    }

    fn set_archived(&mut self, dedup_keys: &[String], is_archived: bool) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_archived(&self.client, &bearer, dedup_keys, is_archived)
    }

    fn move_to_trash(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(&self.client, &bearer, dedup_keys, TrashOp::Trash)
    }

    fn restore_from_trash(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(&self.client, &bearer, dedup_keys, TrashOp::Restore)
    }

    fn delete_permanently(&mut self, dedup_keys: &[String]) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_trash_op(
            &self.client,
            &bearer,
            dedup_keys,
            TrashOp::DeletePermanently,
        )
    }

    fn set_caption(&mut self, dedup_key: &str, caption: &str) -> Result<()> {
        let bearer = self.bearer_token()?.to_string();
        mobile_set_caption(&self.client, &bearer, dedup_key, caption)
    }
}

// ---------------------------------------------------------------------------
// Protobuf body construction
// ---------------------------------------------------------------------------

// Request body generated from gpmc's `get_library_page_init` proto_body
// (api.py, GET_LIB_PAGE_INIT typedef):
//
//   top-level field 1 {
//     1, 2, 3: sync config      // LIB_PAGE_INIT_BEFORE_TOKEN
//     4: resume_token           // inserted at runtime (omitted when empty)
//     7, 9, 11..25: config      // LIB_PAGE_INIT_AFTER_TOKEN
//   }
//   top-level field 2 { ... }   // LIB_PAGE_INIT_TOP_FIELD2
//
// The resume token MUST be nested at path 1.4. Appending it at the top level
// (as the earlier truncated blob did) makes the server reject page 2+ with
// HTTP 400.
const LIB_PAGE_INIT_BEFORE_TOKEN: &[u8] = &[
    0x0a, 0x99, 0x02, 0x0a, 0x59, 0x0a, 0x00, 0x1a, 0x00, 0x22, 0x00, 0x2a, 0x0c, 0x0a, 0x00, 0x12,
    0x00, 0x1a, 0x00, 0x22, 0x00, 0x2a, 0x00, 0x3a, 0x00, 0x32, 0x00, 0x3a, 0x02, 0x12, 0x00, 0x7a,
    0x00, 0x82, 0x01, 0x00, 0x8a, 0x01, 0x00, 0x9a, 0x01, 0x00, 0xa2, 0x01, 0x00, 0xaa, 0x01, 0x06,
    0x2a, 0x02, 0x1a, 0x00, 0x32, 0x00, 0xca, 0x01, 0x00, 0xf2, 0x01, 0x02, 0x12, 0x00, 0xfa, 0x01,
    0x00, 0x82, 0x02, 0x00, 0x8a, 0x02, 0x02, 0x0a, 0x00, 0x92, 0x02, 0x00, 0xa2, 0x02, 0x00, 0xaa,
    0x02, 0x00, 0xb2, 0x02, 0x00, 0xba, 0x02, 0x00, 0xc2, 0x02, 0x00, 0xca, 0x02, 0x00, 0x2a, 0x4c,
    0x12, 0x16, 0x12, 0x08, 0x1a, 0x02, 0x12, 0x00, 0x22, 0x02, 0x12, 0x00, 0x22, 0x04, 0x12, 0x02,
    0x10, 0x01, 0x2a, 0x02, 0x12, 0x00, 0x30, 0x01, 0x1a, 0x18, 0x12, 0x04, 0x1a, 0x00, 0x22, 0x00,
    0x1a, 0x06, 0x12, 0x00, 0x1a, 0x02, 0x10, 0x01, 0x22, 0x00, 0x2a, 0x04, 0x12, 0x02, 0x10, 0x01,
    0x3a, 0x00, 0x22, 0x04, 0x12, 0x02, 0x12, 0x00, 0x2a, 0x12, 0x0a, 0x0e, 0x12, 0x04, 0x1a, 0x00,
    0x22, 0x00, 0x1a, 0x06, 0x12, 0x00, 0x1a, 0x02, 0x10, 0x01, 0x18, 0x01, 0x42, 0x00, 0x4a, 0x2c,
    0x12, 0x00, 0x1a, 0x04, 0x0a, 0x00, 0x12, 0x00, 0x22, 0x22, 0x0a, 0x20, 0x1a, 0x18, 0x0a, 0x16,
    0x0a, 0x06, 0x2a, 0x02, 0x0a, 0x00, 0x32, 0x00, 0x12, 0x00, 0x1a, 0x0a, 0x0a, 0x06, 0x2a, 0x02,
    0x0a, 0x00, 0x32, 0x00, 0x12, 0x00, 0x22, 0x04, 0x0a, 0x02, 0x12, 0x00, 0x5a, 0x0c, 0x12, 0x00,
    0x1a, 0x00, 0x22, 0x06, 0x12, 0x04, 0x08, 0x01, 0x10, 0x02, 0x62, 0x00, 0x72, 0x0c, 0x12, 0x00,
    0x1a, 0x00, 0x22, 0x06, 0x12, 0x04, 0x08, 0x01, 0x10, 0x02, 0x7a, 0x04, 0x0a, 0x00, 0x22, 0x00,
    0x8a, 0x01, 0x04, 0x0a, 0x00, 0x22, 0x00, 0x9a, 0x01, 0x0c, 0x12, 0x00, 0x1a, 0x00, 0x22, 0x06,
    0x12, 0x04, 0x08, 0x01, 0x10, 0x02, 0xb2, 0x01, 0x00, 0xba, 0x01, 0x00, 0x12, 0x7f, 0x0a, 0x2b,
    0x12, 0x00, 0x1a, 0x00, 0x22, 0x00, 0x2a, 0x00, 0x32, 0x0c, 0x0a, 0x00, 0x12, 0x00, 0x1a, 0x00,
    0x22, 0x00, 0x2a, 0x00, 0x3a, 0x00, 0x3a, 0x00, 0x42, 0x00, 0x52, 0x00, 0x62, 0x00, 0x6a, 0x04,
    0x12, 0x00, 0x1a, 0x00, 0x7a, 0x02, 0x0a, 0x00, 0x92, 0x01, 0x00, 0x22, 0x02, 0x0a, 0x00, 0x4a,
    0x00, 0x5a, 0x0c, 0x0a, 0x0a, 0x0a, 0x00, 0x22, 0x00, 0x2a, 0x00, 0x32, 0x00, 0x4a, 0x00, 0x72,
    0x24, 0x0a, 0x22, 0x0a, 0x1e, 0x0a, 0x00, 0x12, 0x08, 0x12, 0x06, 0x0a, 0x02, 0x0a, 0x00, 0x1a,
    0x00, 0x1a, 0x10, 0x22, 0x06, 0x0a, 0x02, 0x0a, 0x00, 0x1a, 0x00, 0x2a, 0x06, 0x0a, 0x02, 0x0a,
    0x00, 0x1a, 0x00, 0x12, 0x00, 0x8a, 0x01, 0x00, 0x92, 0x01, 0x06, 0x0a, 0x00, 0x12, 0x02, 0x0a,
    0x00, 0xa2, 0x01, 0x06, 0x12, 0x04, 0x0a, 0x00, 0x12, 0x00, 0xba, 0x01, 0x00, 0x1a, 0xa2, 0x01,
    0x12, 0x00, 0x1a, 0x4a, 0x12, 0x00, 0x1a, 0x00, 0x3a, 0x00, 0x42, 0x00, 0x72, 0x02, 0x0a, 0x00,
    0x82, 0x01, 0x00, 0x8a, 0x01, 0x02, 0x12, 0x00, 0x92, 0x01, 0x00, 0x9a, 0x01, 0x00, 0xa2, 0x01,
    0x00, 0xaa, 0x01, 0x00, 0xb2, 0x01, 0x00, 0xba, 0x01, 0x00, 0xda, 0x01, 0x06, 0x0a, 0x00, 0x12,
    0x02, 0x0a, 0x00, 0xea, 0x01, 0x00, 0xf2, 0x01, 0x00, 0xfa, 0x01, 0x00, 0x82, 0x02, 0x00, 0x92,
    0x02, 0x00, 0xaa, 0x02, 0x00, 0xb2, 0x02, 0x00, 0xba, 0x02, 0x00, 0xca, 0x02, 0x00, 0x22, 0x06,
    0x12, 0x00, 0x1a, 0x00, 0x22, 0x00, 0x3a, 0x00, 0x62, 0x00, 0x6a, 0x00, 0x72, 0x1c, 0x0a, 0x00,
    0x12, 0x0c, 0x0a, 0x00, 0x12, 0x02, 0x0a, 0x00, 0x1a, 0x00, 0x22, 0x02, 0x0a, 0x00, 0x1a, 0x0a,
    0x0a, 0x00, 0x12, 0x02, 0x0a, 0x00, 0x1a, 0x00, 0x22, 0x00, 0x7a, 0x00, 0x82, 0x01, 0x02, 0x0a,
    0x00, 0x92, 0x01, 0x00, 0x9a, 0x01, 0x12, 0x22, 0x02, 0x12, 0x00, 0x32, 0x04, 0x12, 0x00, 0x1a,
    0x00, 0x3a, 0x04, 0x12, 0x00, 0x1a, 0x00, 0x42, 0x00, 0xa2, 0x01, 0x00, 0xc2, 0x01, 0x00, 0xca,
    0x01, 0x00,
];
const LIB_PAGE_INIT_AFTER_TOKEN: &[u8] = &[
    0x38, 0x02, 0x4a, 0x25, 0x0a, 0x06, 0x12, 0x04, 0x0a, 0x00, 0x12, 0x00, 0x12, 0x04, 0x1a, 0x02,
    0x10, 0x01, 0x1a, 0x02, 0x12, 0x00, 0x22, 0x00, 0x3a, 0x02, 0x0a, 0x00, 0x42, 0x09, 0x08, 0x02,
    0x12, 0x05, 0x01, 0x02, 0x03, 0x05, 0x06, 0x4a, 0x00, 0x58, 0x01, 0x58, 0x02, 0x62, 0x0c, 0x12,
    0x04, 0x0a, 0x00, 0x12, 0x00, 0x1a, 0x02, 0x0a, 0x00, 0x22, 0x00, 0x6a, 0x00, 0x7a, 0x04, 0x1a,
    0x02, 0x08, 0x01, 0x92, 0x01, 0x3b, 0xea, 0xa8, 0xa5, 0x88, 0x05, 0x35, 0x0a, 0x33, 0x0a, 0x31,
    0x20, 0x02, 0x20, 0x01, 0x20, 0x06, 0x20, 0x08, 0x20, 0x0a, 0x20, 0x0f, 0x20, 0x12, 0x20, 0x0d,
    0x20, 0x11, 0x20, 0x13, 0x20, 0x0e, 0x20, 0x14, 0x28, 0x06, 0x30, 0x02, 0x38, 0x01, 0x40, 0x02,
    0x58, 0x03, 0x60, 0x01, 0x68, 0x03, 0x78, 0x01, 0x80, 0x01, 0x01, 0x88, 0x01, 0x01, 0x90, 0x01,
    0x02, 0x9a, 0x01, 0x2e, 0x0a, 0x04, 0x0a, 0x00, 0x12, 0x00, 0x12, 0x0c, 0x08, 0x01, 0x08, 0x02,
    0x08, 0x04, 0x08, 0x06, 0x08, 0x05, 0x08, 0x07, 0x1a, 0x04, 0x0a, 0x00, 0x12, 0x00, 0x2a, 0x04,
    0x0a, 0x00, 0x12, 0x00, 0x32, 0x02, 0x0a, 0x00, 0x3a, 0x04, 0x0a, 0x00, 0x12, 0x00, 0x42, 0x02,
    0x0a, 0x00, 0xa2, 0x01, 0x82, 0x01, 0x08, 0x01, 0x1a, 0x7e, 0x0a, 0x47, 0x74, 0x79, 0x70, 0x65,
    0x2e, 0x67, 0x6f, 0x6f, 0x67, 0x6c, 0x65, 0x61, 0x70, 0x69, 0x73, 0x2e, 0x63, 0x6f, 0x6d, 0x2f,
    0x70, 0x68, 0x6f, 0x74, 0x6f, 0x73, 0x2e, 0x70, 0x72, 0x69, 0x6e, 0x74, 0x69, 0x6e, 0x67, 0x2e,
    0x63, 0x6c, 0x69, 0x65, 0x6e, 0x74, 0x2e, 0x50, 0x72, 0x69, 0x6e, 0x74, 0x69, 0x6e, 0x67, 0x50,
    0x72, 0x6f, 0x6d, 0x6f, 0x74, 0x69, 0x6f, 0x6e, 0x53, 0x79, 0x6e, 0x63, 0x4f, 0x70, 0x74, 0x69,
    0x6f, 0x6e, 0x73, 0x12, 0x33, 0x0a, 0x31, 0x20, 0x02, 0x20, 0x01, 0x20, 0x06, 0x20, 0x08, 0x20,
    0x0a, 0x20, 0x0f, 0x20, 0x12, 0x20, 0x0d, 0x20, 0x11, 0x20, 0x13, 0x20, 0x0e, 0x20, 0x14, 0x28,
    0x06, 0x30, 0x02, 0x38, 0x01, 0x40, 0x02, 0x58, 0x03, 0x60, 0x01, 0x68, 0x03, 0x78, 0x01, 0x80,
    0x01, 0x01, 0x88, 0x01, 0x01, 0x90, 0x01, 0x02, 0xaa, 0x01, 0x71, 0x12, 0x06, 0x12, 0x00, 0x22,
    0x00, 0x2a, 0x00, 0x1a, 0x04, 0x12, 0x02, 0x08, 0x01, 0x2a, 0x02, 0x0a, 0x00, 0x32, 0x06, 0x0a,
    0x00, 0x12, 0x02, 0x0a, 0x00, 0x3a, 0x27, 0x08, 0x02, 0x12, 0x20, 0x01, 0x07, 0x08, 0x09, 0x0a,
    0x0d, 0x0e, 0x0f, 0x11, 0x13, 0x14, 0x16, 0x17, 0x2d, 0x2e, 0x2f, 0x30, 0x31, 0x3a, 0x06, 0x18,
    0x32, 0x36, 0x37, 0x3b, 0x3e, 0x3f, 0x40, 0x41, 0x38, 0x39, 0x3c, 0x1a, 0x01, 0x01, 0x42, 0x0e,
    0x1a, 0x08, 0x0a, 0x06, 0x0a, 0x04, 0x12, 0x02, 0x08, 0x01, 0x22, 0x02, 0x0a, 0x00, 0x4a, 0x02,
    0x0a, 0x00, 0x52, 0x12, 0x0a, 0x02, 0x0a, 0x00, 0x1a, 0x00, 0x2a, 0x00, 0x32, 0x02, 0x0a, 0x00,
    0x3a, 0x00, 0x4a, 0x00, 0x52, 0x00, 0x5a, 0x00, 0x62, 0x00, 0x6a, 0x00, 0xb2, 0x01, 0x02, 0x08,
    0x02, 0xca, 0x01, 0x0a, 0x0a, 0x06, 0x0a, 0x04, 0x0a, 0x02, 0x0a, 0x00, 0x12, 0x00,
];
const LIB_PAGE_INIT_TOP_FIELD2: &[u8] = &[
    0x12, 0x0c, 0x0a, 0x08, 0x0a, 0x06, 0x0a, 0x02, 0x0a, 0x00, 0x12, 0x00, 0x12, 0x00,
];

fn build_library_page_proto(resume_token: &str) -> Vec<u8> {
    let mut inner = Vec::with_capacity(
        LIB_PAGE_INIT_BEFORE_TOKEN.len() + resume_token.len() + LIB_PAGE_INIT_AFTER_TOKEN.len() + 8,
    );
    inner.extend_from_slice(LIB_PAGE_INIT_BEFORE_TOKEN);
    if !resume_token.is_empty() {
        inner.push(0x22); // field 4, wire type 2
        encode_varint(resume_token.len() as u64, &mut inner);
        inner.extend_from_slice(resume_token.as_bytes());
    }
    inner.extend_from_slice(LIB_PAGE_INIT_AFTER_TOKEN);

    let mut body = Vec::with_capacity(inner.len() + LIB_PAGE_INIT_TOP_FIELD2.len() + 6);
    body.push(0x0a); // top-level field 1, wire type 2
    encode_varint(inner.len() as u64, &mut body);
    body.extend_from_slice(&inner);
    body.extend_from_slice(LIB_PAGE_INIT_TOP_FIELD2);
    body
}

fn encode_varint(mut value: u64, buf: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            buf.push(byte | 0x80);
        } else {
            buf.push(byte);
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Response parsing (schema verified against xob0t's rclone gphotos_mobile
// parser.go / gpmc db_update_parser.py and live responses)
// ---------------------------------------------------------------------------

/// A parsed protobuf field tree node (only the kinds the library page uses).
///
/// Length-delimited fields (wire type 2) are kept as raw bytes and only
/// interpreted as a string or a nested message on demand. This avoids the
/// classic ambiguity where a long base64 token could accidentally parse as a
/// valid nested message.
#[derive(Debug, Clone)]
enum PbNode {
    Varint(u64),
    Fixed32(u32),
    Fixed64,
    Len(Vec<u8>),
}

/// Parse a protobuf message into a field tree. Returns None when the data is
/// not a well-formed message.
fn pb_parse(data: &[u8]) -> Option<Vec<(u32, PbNode)>> {
    let mut fields = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let (key, kl) = read_varint(data, pos)?;
        pos += kl;
        let fno = (key >> 3) as u32;
        let wt = (key & 7) as u8;
        if fno == 0 {
            return None;
        }
        match wt {
            0 => {
                let (v, l) = read_varint(data, pos)?;
                pos += l;
                fields.push((fno, PbNode::Varint(v)));
            }
            2 => {
                let (l, ll) = read_varint(data, pos)?;
                pos += ll;
                let end = pos.checked_add(l as usize)?;
                if end > data.len() {
                    return None;
                }
                fields.push((fno, PbNode::Len(data[pos..end].to_vec())));
                pos = end;
            }
            1 => {
                if pos + 8 > data.len() {
                    return None;
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&data[pos..pos + 8]);
                let _ = arr;
                fields.push((fno, PbNode::Fixed64));
                pos += 8;
            }
            5 => {
                if pos + 4 > data.len() {
                    return None;
                }
                let mut arr = [0u8; 4];
                arr.copy_from_slice(&data[pos..pos + 4]);
                fields.push((fno, PbNode::Fixed32(u32::from_le_bytes(arr))));
                pos += 4;
            }
            _ => return None,
        }
    }
    Some(fields)
}

fn pb_get(fields: &[(u32, PbNode)], fno: u32) -> Option<&PbNode> {
    fields.iter().find(|(f, _)| *f == fno).map(|(_, n)| n)
}

fn pb_str(node: &PbNode) -> Option<&str> {
    match node {
        PbNode::Len(b) => std::str::from_utf8(b)
            .ok()
            .filter(|s| !s.chars().any(|c| c.is_control())),
        _ => None,
    }
}

fn pb_msg(node: &PbNode) -> Option<Vec<(u32, PbNode)>> {
    match node {
        PbNode::Len(b) => pb_parse(b),
        _ => None,
    }
}

fn pb_varint(node: &PbNode) -> Option<u64> {
    match node {
        PbNode::Varint(v) => Some(*v),
        _ => None,
    }
}

/// Authenticated thumbnail URL for a media key on the mobile API
/// (same endpoint gpmc uses; `-rj` forces JPEG, `-no` removes the video
/// play overlay). Requires an `Authorization: Bearer` header to download.
pub fn mobile_thumb_url(media_key: &str, max_w: u32, max_h: u32) -> String {
    format!("https://ap2.googleusercontent.com/gpa/{media_key}=k-sg-w{max_w}-h{max_h}-rj-no")
}

/// Parse a library page response:
/// ```text
/// 1: page { 1: next_page_token, 2: item (repeated), 6: state_token, 9: deletion (repeated) }
/// ```
fn parse_library_page_response(data: &[u8]) -> Result<(Vec<GpItem>, Option<String>)> {
    let mut items = Vec::new();
    let mut next_page_token: Option<String> = None;

    let top = pb_parse(data).context("library page response is not valid protobuf")?;
    let page = top
        .iter()
        .find_map(|(f, n)| if *f == 1 { pb_msg(n) } else { None })
        .context("library page response missing page message (field 1)")?;

    for (fno, node) in &page {
        match fno {
            1 => {
                if let Some(s) = pb_str(node)
                    && !s.is_empty()
                {
                    next_page_token = Some(s.to_string());
                }
            }
            2 => {
                if let Some(item) = pb_msg(node).and_then(|m| parse_item(&m)) {
                    items.push(item);
                }
            }
            _ => {}
        }
    }

    Ok((items, next_page_token))
}

/// Owned nested-field lookup: follow `path` through nested messages and return
/// a clone of the node at the end.
fn pb_at(fields: &[(u32, PbNode)], path: &[u32]) -> Option<PbNode> {
    let (first, rest) = path.split_first()?;
    let node = pb_get(fields, *first)?.clone();
    if rest.is_empty() {
        Some(node)
    } else {
        pb_msg(&node).and_then(|m| pb_at(&m, rest))
    }
}

fn pb_u64_at(fields: &[(u32, PbNode)], path: &[u32]) -> Option<u64> {
    pb_at(fields, path).as_ref().and_then(pb_varint)
}

fn pb_f32_at(fields: &[(u32, PbNode)], path: &[u32]) -> Option<f32> {
    match pb_at(fields, path)? {
        PbNode::Fixed32(bits) => Some(f32::from_bits(bits)),
        _ => None,
    }
}

fn base64_urlsafe_nopad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = *bytes.get(i + 1).unwrap_or(&0) as u32;
        let b2 = *bytes.get(i + 2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

/// Parse one media item message (schema from gpmc `db_update_parser.py`):
/// ```text
/// 1: media key ("AF1Qip...")
/// 2: metadata {
///      3: caption, 4: filename, 7: utc-timestamp (ms), 9: server timestamp,
///      10: size bytes, 13.1: sha1 hash (dedup fallback), 21: dedup key,
///      29.1: archived, 30.1: origin, 31.1: favorite, 35.3: original quality,
///      39.1: locked
///    }
/// 5: type info {
///      1: kind (1 = photo, 2 = video),
///      2: photo { 1.1: remote url, 1.9.{1,2}: width/height, 5/6: lh3 base urls },
///      3: video { 2.1: remote url, 4.{1,4,5}: duration/width/height, 5: direct url },
///    }
/// 17: location { 1.{1,2}: lat/lng (float), 5.2.1: place name }
/// ```
fn parse_item(item: &[(u32, PbNode)]) -> Option<GpItem> {
    let media_key = pb_get(item, 1).and_then(pb_str)?.to_string();

    let meta = pb_get(item, 2).and_then(pb_msg)?;
    let filename = pb_get(&meta, 4).and_then(pb_str).map(str::to_string);
    let timestamp_ms = pb_get(&meta, 7).and_then(pb_varint).unwrap_or(0);
    let size_bytes = pb_get(&meta, 10).and_then(pb_varint).unwrap_or(0);
    let caption = pb_get(&meta, 3)
        .and_then(pb_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // Dedup key: meta.21.{field starting with 1}, else base64url(meta.13.1),
    // else the media key itself.
    let mut dedup_key = String::new();
    if let Some(container) = pb_get(&meta, 21).and_then(pb_msg) {
        for (fno, node) in &container {
            if (*fno == 1 || (10..=19).contains(fno))
                && let Some(s) = pb_str(node)
                && !s.is_empty()
            {
                dedup_key = s.to_string();
                break;
            }
        }
    }
    if dedup_key.is_empty()
        && let Some(PbNode::Len(hash)) = pb_at(&meta, &[13, 1])
        && !hash.is_empty()
    {
        dedup_key = base64_urlsafe_nopad(&hash);
    }
    if dedup_key.is_empty() {
        dedup_key = media_key.clone();
    }

    // Metadata properties (field 5) flag non-canonical copies: property id 27
    // means this is not the canonical library item (e.g. a duplicate returned
    // for an album/collection association of the same file).
    let mut is_canonical = true;
    for (fno, node) in &meta {
        if *fno == 5
            && let Some(prop) = pb_msg(node)
            && pb_get(&prop, 1).and_then(pb_varint) == Some(27)
        {
            is_canonical = false;
            break;
        }
    }

    let is_archived = pb_u64_at(&meta, &[29, 1]) == Some(1);
    let is_favorite = pb_u64_at(&meta, &[31, 1]) == Some(1);
    let is_locked = pb_u64_at(&meta, &[39, 1]) == Some(1);
    let is_original_quality = pb_u64_at(&meta, &[35, 3]) == Some(2);
    let origin = match pb_u64_at(&meta, &[30, 1]) {
        Some(3) => "partner",
        Some(4) => "shared",
        _ => "self",
    }
    .to_string();

    let media = pb_get(item, 5).and_then(pb_msg)?;
    let is_video = pb_get(&media, 1).and_then(pb_varint) == Some(2);

    let mut width = 0u32;
    let mut height = 0u32;
    let mut video_duration_ms = None;
    let (base_url, direct_video_url, auth_thumb_url) = if is_video {
        // Videos carry a direct signed download URL (field 5.3.5) but no public
        // lh3 base; thumbnails must go through the authenticated ap2 endpoint.
        let video = pb_get(&media, 3).and_then(pb_msg);
        let direct = video
            .as_ref()
            .and_then(|m| pb_get(m, 5).and_then(pb_str).map(str::to_string));
        if let Some(v) = &video {
            width = pb_u64_at(v, &[4, 4]).unwrap_or(0) as u32;
            height = pb_u64_at(v, &[4, 5]).unwrap_or(0) as u32;
            video_duration_ms = pb_u64_at(v, &[4, 1]).filter(|d| *d > 0);
        }
        (
            String::new(),
            direct,
            Some(mobile_thumb_url(&media_key, 384, 384)),
        )
    } else {
        // Photos: 5.2.6 (original) or 5.2.5 (edited) holds the lh3 base URL;
        // the lh3 CDN rejects unauthenticated requests for mobile items, so
        // thumbnails also go through the authenticated ap2 endpoint and
        // downloads go through PhotosPrepareDownload.
        let photo = pb_get(&media, 2).and_then(pb_msg);
        if let Some(p) = &photo {
            width = pb_u64_at(p, &[1, 9, 1]).unwrap_or(0) as u32;
            height = pb_u64_at(p, &[1, 9, 2]).unwrap_or(0) as u32;
        }
        let base = photo.as_ref().and_then(|m| {
            pb_get(m, 6)
                .or_else(|| pb_get(m, 5))
                .and_then(pb_str)
                .map(|s| strip_size_suffix(s).to_string())
        });
        (
            base.unwrap_or_default(),
            None,
            Some(mobile_thumb_url(&media_key, 384, 384)),
        )
    };

    let location_name = pb_get(item, 17)
        .and_then(pb_msg)
        .and_then(|loc| pb_at(&loc, &[5, 2, 1]))
        .as_ref()
        .and_then(pb_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // Album membership: metadata field 1.1 holds the collection media key for
    // items that live in a Google Photos album (empty for library-only items).
    let collection_key = pb_at(&meta, &[1, 1])
        .as_ref()
        .and_then(pb_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();

    // Coordinates are optional fixed32 floats (unused by the UI today but
    // kept available for future map/place search).
    let _coords = pb_get(item, 17)
        .and_then(pb_msg)
        .and_then(|loc| Some((pb_f32_at(&loc, &[1, 1])?, pb_f32_at(&loc, &[1, 2])?)));

    Some(GpItem {
        media_key,
        base_url,
        width,
        height,
        timestamp: (timestamp_ms / 1000) as i64,
        is_video,
        video_duration_ms,
        filename,
        direct_video_url,
        auth_thumb_url,
        dedup_key,
        caption,
        size_bytes,
        is_favorite,
        is_archived,
        is_locked,
        is_original_quality,
        location_name,
        origin,
        collection_key,
        is_canonical,
    })
}

/// Parse the album (collection) records carried by the first library page.
///
/// Layout (verified against live responses and gpmc's commented-out
/// `_parse_collection_item`):
/// ```text
/// page.3: collection {
///   1: collection media key ("AF1Qip...")
///   2: info {
///        5: title, 7: item count, 8: type,
///        10.1: creation timestamp (ms),
///        17.1: cover media key
///      }
/// }
/// ```
fn parse_library_albums(data: &[u8]) -> Vec<GpAlbum> {
    let Some(top) = pb_parse(data) else {
        return Vec::new();
    };
    let Some(page) = top
        .iter()
        .find_map(|(f, n)| if *f == 1 { pb_msg(n) } else { None })
    else {
        return Vec::new();
    };
    let mut albums = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (fno, node) in &page {
        if *fno != 3 {
            continue;
        }
        let Some(coll) = pb_msg(node) else { continue };
        let Some(key) = pb_get(&coll, 1).and_then(pb_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !seen.insert(key.to_string()) {
            continue;
        }
        let Some(info) = pb_get(&coll, 2).and_then(pb_msg) else {
            continue;
        };
        let title = pb_get(&info, 5)
            .and_then(pb_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        let item_count = pb_get(&info, 7).and_then(pb_varint).unwrap_or(0) as u32;
        let cover_media_key = pb_at(&info, &[17, 1])
            .as_ref()
            .and_then(pb_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let timestamp_ms = pb_u64_at(&info, &[10, 1]).unwrap_or(0);
        albums.push(GpAlbum {
            media_key: key.to_string(),
            title,
            item_count,
            cover_media_key,
            timestamp: (timestamp_ms / 1000) as i64,
            is_shared: false,
        });
    }
    albums
}

/// Strip a trailing `=w..-h..` / `=s..` size suffix from an lh3 base URL.
fn strip_size_suffix(url: &str) -> &str {
    match url.rfind('=') {
        Some(pos)
            if pos + 1 < url.len()
                && url[pos + 1..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit() || c == 's' || c == 'w') =>
        {
            &url[..pos]
        }
        _ => url,
    }
}

fn read_varint(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    let mut i = pos;
    loop {
        if i >= data.len() {
            return None;
        }
        let b = data[i] as u64;
        value |= (b & 0x7F) << shift;
        i += 1;
        if b & 0x80 == 0 {
            return Some((value, i - pos));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// Decode `%XX` sequences (used by gotohp's URL-encoded config values).
/// A literal `+` is left untouched so base64 tokens are not corrupted.
fn percent_decode(s: &str) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_auth_data(s: &str) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for pair in s.trim().split('&') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(k.to_string(), percent_decode(v));
        } else {
            map.insert(pair.to_string(), String::new());
        }
    }
    if map.is_empty() {
        bail!("auth_data string contains no key=value pairs");
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_auth_data_valid() {
        let s = "androidId=abc123&Token=tok456&Email=user@example.com";
        let map = parse_auth_data(s).unwrap();
        assert_eq!(map["androidId"], "abc123");
        assert_eq!(map["Token"], "tok456");
        assert_eq!(map["Email"], "user@example.com");
    }

    #[test]
    fn parse_auth_data_percent_decodes_values() {
        let s = "androidId=abc123&Token=aas_et%2FAKpp%2Bx%3D&Email=user%40example.com";
        let map = parse_auth_data(s).unwrap();
        assert_eq!(map["Token"], "aas_et/AKpp+x=");
        assert_eq!(map["Email"], "user@example.com");
    }

    #[test]
    fn parse_auth_data_empty_fails() {
        assert!(parse_auth_data("").is_err());
    }

    #[test]
    fn encode_varint_small() {
        let mut buf = Vec::new();
        encode_varint(1, &mut buf);
        assert_eq!(buf, &[0x01]);
    }

    #[test]
    fn encode_varint_multibyte() {
        let mut buf = Vec::new();
        encode_varint(300, &mut buf);
        assert_eq!(buf, &[0xAC, 0x02]);
    }

    #[test]
    fn read_varint_single_byte() {
        assert_eq!(read_varint(&[0x05], 0), Some((5, 1)));
    }

    #[test]
    fn read_varint_multibyte() {
        assert_eq!(read_varint(&[0xAC, 0x02], 0), Some((300, 2)));
    }

    // --- protobuf test encoding helpers ---

    fn pb_varint_field(fno: u32, v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint((fno as u64) << 3, &mut out);
        encode_varint(v, &mut out);
        out
    }

    fn pb_bytes_field(fno: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint(((fno as u64) << 3) | 2, &mut out);
        encode_varint(data.len() as u64, &mut out);
        out.extend_from_slice(data);
        out
    }

    fn pb_msg_field(fno: u32, fields: &[Vec<u8>]) -> Vec<u8> {
        let inner: Vec<u8> = fields.concat();
        pb_bytes_field(fno, &inner)
    }

    fn photo_item(key: &str, filename: &str, ts_ms: u64, url: &str) -> Vec<u8> {
        let meta = [
            pb_bytes_field(4, filename.as_bytes()),
            pb_varint_field(7, ts_ms),
        ];
        let urls = [pb_bytes_field(5, url.as_bytes())];
        let media = [pb_varint_field(1, 1), pb_msg_field(2, &urls)];
        [
            pb_bytes_field(1, key.as_bytes()),
            pb_msg_field(2, &meta),
            pb_msg_field(5, &media),
        ]
        .concat()
    }

    fn video_item(key: &str, filename: &str, ts_ms: u64, direct_url: &str) -> Vec<u8> {
        let meta = [
            pb_bytes_field(4, filename.as_bytes()),
            pb_varint_field(7, ts_ms),
        ];
        let urls = [pb_bytes_field(5, direct_url.as_bytes())];
        let media = [pb_varint_field(1, 2), pb_msg_field(3, &urls)];
        [
            pb_bytes_field(1, key.as_bytes()),
            pb_msg_field(2, &meta),
            pb_msg_field(5, &media),
        ]
        .concat()
    }

    #[test]
    fn parse_library_page_response_extracts_photo_and_video() {
        let photo = photo_item(
            "AF1QipPhotoKey0001",
            "IMG_0001.jpg",
            1_714_521_600_250,
            "https://lh3.googleusercontent.com/p/ABC=w256-h256",
        );
        let video = video_item(
            "AF1QipVideoKey0002",
            "VID_0002.mp4",
            1_714_521_601_500,
            "https://video-downloads.googleusercontent.com/abc?authuser=0",
        );
        let next_token = "AMf3v-Ku3uiSyUheRsZ1jR0eMZ821TQCcl-p7X0mYe2d8pUSy_M6dKFct-8UtaLu7BlP4medeiiwrt7WPigtf-TeYyRVyYDBuzmRXthV4Mxq6qlGFBJG57_WlXCuNpKMFR05D5yslYhto0YHV8YqHd7u-0i3Z-4glZgVUuy0j8O5icKXeBKVL5F_3-sCgtPk7-3djYjaLmo7YF0p_MijuXQnxQUj9iWYcN546OPXVuySC0D6v1Ct-CYLGS5c0s3veQPMpB7OhlMysYdRoEzXbfy2LaN3Vl4esno4Ss0Rthc2kxc82__MTZ2v7c74BUTZSq8vaKgSkkEzs2Px1oztQF6rQZGmdU1NwBnwvc24ywxklM2Ws2bW03HjW-fzhz48QEQp50ipW9auGIfNZhfu9GNb3epBb8R13t90LZbarseZfa8pGINvrPiZKnwue_EScJhURnKkfTJXTVe3xpndAh9YUG9k4e";
        let page = [
            pb_bytes_field(1, next_token.as_bytes()),
            pb_bytes_field(2, &photo),
            pb_bytes_field(2, &video),
            pb_bytes_field(6, b"state-token-ignored"),
        ];
        let response = pb_msg_field(1, &page);

        let (items, next) = parse_library_page_response(&response).unwrap();
        assert_eq!(next.as_deref(), Some(next_token));
        assert_eq!(items.len(), 2);

        let p = &items[0];
        assert_eq!(p.media_key, "AF1QipPhotoKey0001");
        assert!(!p.is_video);
        assert_eq!(p.filename.as_deref(), Some("IMG_0001.jpg"));
        assert_eq!(p.timestamp, 1_714_521_600);
        assert_eq!(p.base_url, "https://lh3.googleusercontent.com/p/ABC");
        assert_eq!(p.direct_video_url, None);
        assert!(p.thumb_needs_auth());
        assert_eq!(
            p.thumbnail_url(),
            "https://ap2.googleusercontent.com/gpa/AF1QipPhotoKey0001=k-sg-w384-h384-rj-no"
        );
        assert_eq!(
            p.download_image_url(),
            "https://lh3.googleusercontent.com/p/ABC=d"
        );

        let v = &items[1];
        assert_eq!(v.media_key, "AF1QipVideoKey0002");
        assert!(v.is_video);
        assert_eq!(v.filename.as_deref(), Some("VID_0002.mp4"));
        assert_eq!(v.timestamp, 1_714_521_601);
        assert_eq!(v.base_url, "");
        assert_eq!(
            v.direct_video_url.as_deref(),
            Some("https://video-downloads.googleusercontent.com/abc?authuser=0")
        );
        assert_eq!(
            v.download_video_url(),
            "https://video-downloads.googleusercontent.com/abc?authuser=0"
        );
        assert!(v.thumb_needs_auth());
        assert_eq!(
            v.thumbnail_url(),
            "https://ap2.googleusercontent.com/gpa/AF1QipVideoKey0002=k-sg-w384-h384-rj-no"
        );
    }

    #[test]
    fn parse_library_page_response_without_next_token() {
        let photo = photo_item(
            "AF1QipOnly",
            "a.jpg",
            1_000_000,
            "https://lh3.googleusercontent.com/p/X",
        );
        let page = [pb_bytes_field(2, &photo)];
        let response = pb_msg_field(1, &page);
        let (items, next) = parse_library_page_response(&response).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(next, None);
    }

    #[test]
    fn parse_library_page_response_rejects_garbage() {
        assert!(parse_library_page_response(&[0xFF, 0xFF, 0xFF]).is_err());
        // Valid protobuf but no field-1 page message.
        assert!(parse_library_page_response(&pb_varint_field(2, 7)).is_err());
    }

    #[test]
    fn parse_library_albums_and_item_collection_key() {
        let info = [
            pb_bytes_field(5, b"Trip"),
            pb_varint_field(7, 2),
            pb_msg_field(10, &[pb_varint_field(1, 1_700_000_000_000)]),
            pb_msg_field(17, &[pb_bytes_field(1, b"AF1QipCover")]),
        ];
        let coll: Vec<u8> = [pb_bytes_field(1, b"AF1QipAlbum"), pb_msg_field(2, &info)].concat();
        let meta = [
            pb_bytes_field(4, b"a.jpg"),
            pb_varint_field(7, 1_000_000),
            pb_msg_field(1, &[pb_bytes_field(1, b"AF1QipAlbum")]),
        ];
        let media = [
            pb_varint_field(1, 1),
            pb_msg_field(2, &[pb_msg_field(6, &[pb_bytes_field(5, b"https://x/y")])]),
        ];
        let item: Vec<u8> = [
            pb_bytes_field(1, b"AF1QipItem"),
            pb_msg_field(2, &meta),
            pb_msg_field(5, &media),
        ]
        .concat();
        let page = [pb_bytes_field(2, &item), pb_bytes_field(3, &coll)];
        let response = pb_msg_field(1, &page);

        let albums = parse_library_albums(&response);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].media_key, "AF1QipAlbum");
        assert_eq!(albums[0].title, "Trip");
        assert_eq!(albums[0].item_count, 2);
        assert_eq!(albums[0].cover_media_key.as_deref(), Some("AF1QipCover"));
        assert_eq!(albums[0].timestamp, 1_700_000_000);

        let (items, _) = parse_library_page_response(&response).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].collection_key, "AF1QipAlbum");
    }

    #[test]
    fn strip_size_suffix_cases() {
        assert_eq!(
            strip_size_suffix("https://lh3.googleusercontent.com/p/ABC=w256-h256"),
            "https://lh3.googleusercontent.com/p/ABC"
        );
        assert_eq!(
            strip_size_suffix("https://lh3.googleusercontent.com/p/ABC=s0"),
            "https://lh3.googleusercontent.com/p/ABC"
        );
        assert_eq!(
            strip_size_suffix("https://lh3.googleusercontent.com/p/ABC"),
            "https://lh3.googleusercontent.com/p/ABC"
        );
    }

    #[test]
    fn mobile_thumb_url_format() {
        assert_eq!(
            mobile_thumb_url("AF1QipKey", 512, 256),
            "https://ap2.googleusercontent.com/gpa/AF1QipKey=k-sg-w512-h256-rj-no"
        );
    }

    #[test]
    fn mobile_client_requires_all_fields() {
        let result = MobileClient::new("androidId=x&Token=y");
        assert!(result.is_err());
    }

    #[test]
    fn oauth_token_client_rejects_empty() {
        assert!(OauthTokenClient::new("").is_err());
        assert!(OauthTokenClient::new("   ").is_err());
    }

    #[test]
    fn oauth_token_client_rejects_single_use_web_token() {
        // A web oauth_token is single-use and must be exchanged via from_web_token().
        assert!(OauthTokenClient::new("oauth2_4/0Abco6fakefakefake").is_err());
    }

    #[test]
    fn oauth_token_client_accepts_master_tokens() {
        // Does not make network calls â€” just validates construction.
        assert!(OauthTokenClient::new("oauth2rt_1/fakeMasterToken").is_ok());
        assert!(OauthTokenClient::new("aas_et/AKppINaFakeMasterToken").is_ok());
        assert!(OauthTokenClient::new("garbage-token").is_err());
    }

    #[test]
    fn from_web_token_validates_inputs() {
        assert!(OauthTokenClient::from_web_token("", "a@b.c").is_err());
        assert!(OauthTokenClient::from_web_token("oauth2_4/x", "").is_err());
        // Not a web token -> rejected before any network call.
        assert!(OauthTokenClient::from_web_token("aas_et/x", "a@b.c").is_err());
    }

    #[test]
    fn prepare_download_request_has_expected_shape() {
        let body = build_prepare_download_proto("AF1QipKey");
        let top = pb_parse(&body).unwrap();

        // 1.1.1 = media key
        let f1 = pb_msg(pb_get(&top, 1).unwrap()).unwrap();
        let f1_1 = pb_msg(pb_get(&f1, 1).unwrap()).unwrap();
        assert_eq!(pb_str(pb_get(&f1_1, 1).unwrap()), Some("AF1QipKey"));

        // 2 = { 1 { 7 { 2: {} } }, 5 { 2: {}, 3: {}, 5 { 1: {}, 3: 0 } } }
        let f2 = pb_msg(pb_get(&top, 2).unwrap()).unwrap();
        assert_eq!(f2.len(), 2);
        let f2_1 = pb_msg(pb_get(&f2, 1).unwrap()).unwrap();
        let f2_1_7 = pb_msg(pb_get(&f2_1, 7).unwrap()).unwrap();
        assert!(pb_msg(pb_get(&f2_1_7, 2).unwrap()).is_some());
        let f2_5 = pb_msg(pb_get(&f2, 5).unwrap()).unwrap();
        assert!(pb_msg(pb_get(&f2_5, 2).unwrap()).is_some());
        assert!(pb_msg(pb_get(&f2_5, 3).unwrap()).is_some());
        let f2_5_5 = pb_msg(pb_get(&f2_5, 5).unwrap()).unwrap();
        assert!(pb_msg(pb_get(&f2_5_5, 1).unwrap()).is_some());
        assert_eq!(pb_varint(pb_get(&f2_5_5, 3).unwrap()), Some(0));
    }

    #[test]
    fn prepare_download_response_prefers_original_then_edited_and_video() {
        // Photo: 1.5.2 { 5: edited, 6: original } -> original preferred.
        let photo = pb_msg_field(
            1,
            &[pb_msg_field(
                5,
                &[
                    pb_varint_field(1, 1),
                    pb_msg_field(
                        2,
                        &[
                            pb_bytes_field(5, b"https://lh3.googleusercontent.com/edited"),
                            pb_bytes_field(6, b"https://lh3.googleusercontent.com/original"),
                        ],
                    ),
                ],
            )],
        );
        assert_eq!(
            parse_prepare_download_response(&photo).unwrap(),
            "https://lh3.googleusercontent.com/original"
        );

        // Photo with only the edited URL.
        let edited_only = pb_msg_field(
            1,
            &[pb_msg_field(
                5,
                &[
                    pb_varint_field(1, 1),
                    pb_msg_field(
                        2,
                        &[pb_bytes_field(
                            5,
                            b"https://lh3.googleusercontent.com/edited",
                        )],
                    ),
                ],
            )],
        );
        assert_eq!(
            parse_prepare_download_response(&edited_only).unwrap(),
            "https://lh3.googleusercontent.com/edited"
        );

        // Video: 1.5.3.5 = download URL.
        let video = pb_msg_field(
            1,
            &[pb_msg_field(
                5,
                &[
                    pb_varint_field(1, 2),
                    pb_msg_field(
                        3,
                        &[pb_bytes_field(
                            5,
                            b"https://video-downloads.googleusercontent.com/v.mp4",
                        )],
                    ),
                ],
            )],
        );
        assert_eq!(
            parse_prepare_download_response(&video).unwrap(),
            "https://video-downloads.googleusercontent.com/v.mp4"
        );

        // Missing 1.5 -> error.
        let empty = pb_msg_field(1, &[]);
        assert!(parse_prepare_download_response(&empty).is_err());
    }

    #[test]
    fn embedded_setup_token_validation_rejects_bad_input_without_echoing_it() {
        // Too short -> rejected locally before any network call.
        let err = add_google_account_from_oauth_token("too-short")
            .unwrap_err()
            .to_string();
        assert!(err.contains("oauth_token"));

        // Embedded newlines / whitespace are rejected and never echoed back.
        let secret = format!("oauth2_4/{}", "A".repeat(48));
        let err = add_google_account_from_oauth_token(&format!("{secret}\nmore"))
            .unwrap_err()
            .to_string();
        assert!(!err.contains("AAAA"));
        assert!(err.contains("oauth_token"));
    }

    #[test]
    fn set_favorite_and_archive_proto_layout() {
        // Favorite -> action 1, unfavorite -> action 2.
        for (flag, action) in [(true, 1u64), (false, 2u64)] {
            let body = build_set_favorite_proto("dedup-key", flag);
            let fields = pb_parse(&body).unwrap();
            let key = pb_at(&fields, &[1, 2]).and_then(|n| pb_str(&n).map(str::to_string));
            assert_eq!(key.as_deref(), Some("dedup-key"));
            assert_eq!(pb_u64_at(&fields, &[2, 1]), Some(action));
            assert!(pb_at(&fields, &[3, 1, 19]).is_some());
        }

        let keys = vec!["key-a".to_string(), "key-b".to_string()];
        let body = build_set_archived_proto(&keys, true);
        let fields = pb_parse(&body).unwrap();
        let entries: Vec<_> = fields
            .iter()
            .filter(|(fno, _)| *fno == 1)
            .map(|(_, node)| pb_msg(node).unwrap())
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(pb_str(pb_get(&entries[0], 1).unwrap()), Some("key-a"));
        assert_eq!(pb_u64_at(&entries[0], &[2, 1]), Some(1));
        assert_eq!(pb_str(pb_get(&entries[1], 1).unwrap()), Some("key-b"));
        assert_eq!(pb_u64_at(&entries[1], &[2, 1]), Some(1));
        assert_eq!(pb_u64_at(&fields, &[3]), Some(1));

        let body = build_set_archived_proto(&keys[..1], false);
        let fields = pb_parse(&body).unwrap();
        assert_eq!(pb_u64_at(&fields, &[1, 2, 1]), Some(2));
    }

    #[test]
    fn trash_restore_delete_proto_layout() {
        let keys = vec!["dedup-x".to_string()];

        let body = build_trash_proto(&keys, TrashOp::Trash);
        let fields = pb_parse(&body).unwrap();
        assert_eq!(pb_u64_at(&fields, &[2]), Some(1));
        assert_eq!(pb_u64_at(&fields, &[4]), Some(1));
        assert_eq!(pb_str(pb_get(&fields, 3).unwrap()), Some("dedup-x"));
        assert!(pb_at(&fields, &[8, 4, 2]).is_some());
        assert!(pb_at(&fields, &[8, 4, 3, 1]).is_some());
        assert!(pb_at(&fields, &[8, 4, 5, 1]).is_some());
        assert_eq!(pb_u64_at(&fields, &[9, 1]), Some(5));
        assert_eq!(pb_u64_at(&fields, &[9, 2, 1]), Some(CLIENT_VERSION_CODE));
        let api_ver = pb_at(&fields, &[9, 2, 2]).and_then(|n| pb_str(&n).map(str::to_string));
        assert_eq!(api_ver.as_deref(), Some("28"));

        let body = build_trash_proto(&keys, TrashOp::Restore);
        let fields = pb_parse(&body).unwrap();
        assert_eq!(pb_u64_at(&fields, &[2]), Some(3));
        assert_eq!(pb_u64_at(&fields, &[4]), Some(2));
        assert!(pb_at(&fields, &[8, 4, 3, 1]).is_some());
        assert!(pb_at(&fields, &[8, 4, 5]).is_none());
        assert_eq!(pb_u64_at(&fields, &[9, 1]), Some(5));

        let body = build_trash_proto(&keys, TrashOp::DeletePermanently);
        let fields = pb_parse(&body).unwrap();
        assert_eq!(pb_u64_at(&fields, &[2]), Some(2));
        assert_eq!(pb_u64_at(&fields, &[4]), Some(2));
        let delete_marker = pb_at(&fields, &[9]).and_then(|n| pb_str(&n).map(str::to_string));
        assert_eq!(delete_marker.as_deref(), Some(""));
    }

    #[test]
    fn set_caption_proto_layout() {
        let body = build_set_caption_proto("dedup-c", "Hello world");
        let fields = pb_parse(&body).unwrap();
        assert_eq!(
            pb_at(&fields, &[2])
                .and_then(|n| pb_str(&n).map(str::to_string))
                .as_deref(),
            Some("Hello world")
        );
        assert_eq!(
            pb_at(&fields, &[3])
                .and_then(|n| pb_str(&n).map(str::to_string))
                .as_deref(),
            Some("dedup-c")
        );
    }

    #[test]
    fn parse_item_extracts_extended_metadata() {
        let meta = [
            pb_bytes_field(3, b"My caption"),
            pb_bytes_field(4, b"IMG_1234.jpg"),
            pb_varint_field(7, 1_700_000_000_000),
            pb_varint_field(10, 4_194_304),
            pb_msg_field(21, &[pb_bytes_field(1, b"dedup-meta")]),
            pb_msg_field(29, &[pb_varint_field(1, 1)]),
            pb_msg_field(30, &[pb_varint_field(1, 4)]),
            pb_msg_field(31, &[pb_varint_field(1, 1)]),
            pb_msg_field(35, &[pb_varint_field(3, 2)]),
            pb_msg_field(39, &[pb_varint_field(1, 1)]),
        ]
        .concat();
        let photo = [
            pb_varint_field(1, 1),
            pb_msg_field(
                2,
                &[
                    pb_msg_field(
                        1,
                        &[pb_msg_field(
                            9,
                            &[pb_varint_field(1, 4032), pb_varint_field(2, 3024)],
                        )],
                    ),
                    pb_bytes_field(6, b"https://lh3.googleusercontent.com/abc=w4032-h3024"),
                ],
            ),
        ]
        .concat();
        let location = pb_msg_field(
            5,
            &[pb_msg_field(2, &[pb_bytes_field(1, b"Paris, France")])],
        );
        let item = [
            pb_bytes_field(1, b"AF1QipTestKey"),
            pb_bytes_field(2, &meta),
            pb_bytes_field(5, &photo),
            pb_bytes_field(17, &location),
            pb_bytes_field(2, &[pb_bytes_field(4, b"second meta is ignored")].concat()),
        ]
        .concat();
        let fields = pb_parse(&item).unwrap();
        let parsed = parse_item(&fields).expect("item should parse");
        assert_eq!(parsed.media_key, "AF1QipTestKey");
        assert!(!parsed.is_video);
        assert_eq!(parsed.width, 4032);
        assert_eq!(parsed.height, 3024);
        assert_eq!(parsed.timestamp, 1_700_000_000);
        assert_eq!(parsed.size_bytes, 4_194_304);
        assert_eq!(parsed.caption.as_deref(), Some("My caption"));
        assert_eq!(parsed.filename.as_deref(), Some("IMG_1234.jpg"));
        assert_eq!(parsed.dedup_key, "dedup-meta");
        assert!(parsed.is_archived);
        assert!(parsed.is_favorite);
        assert!(parsed.is_locked);
        assert!(parsed.is_original_quality);
        assert_eq!(parsed.origin, "shared");
        assert_eq!(parsed.location_name.as_deref(), Some("Paris, France"));
        assert_eq!(parsed.base_url, "https://lh3.googleusercontent.com/abc");
        assert!(parsed.auth_thumb_url.is_some());
        assert!(parsed.thumb_needs_auth());
    }
}
