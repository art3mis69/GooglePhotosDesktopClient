//! Live verification: pagination, authenticated video thumbnails, photo CDN
//! URLs, and direct video download URLs.
//!
//! Usage:
//!   cargo run -p lv-google --release --example verify_live -- <auth-data-file-or-string>

use lv_google::{GphotosClient, mobile_client::MobileClient};
use std::time::Instant;

fn mask_url(u: &str) -> String {
    // Never print signed query strings or full CDN paths; keep scheme+host and
    // only a short prefix of the first path segment.
    match u.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let first = path.split('/').next().unwrap_or("");
            let short: String = first.chars().take(8).collect();
            format!("{scheme}://{host}/{short}…")
        }
        None => "…".to_string(),
    }
}

fn main() -> anyhow::Result<()> {
    let arg = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("Usage: verify_live <auth-data-file-or-string>");
        std::process::exit(1);
    });
    let auth_data = if !arg.starts_with("androidId=") && std::path::Path::new(&arg).exists() {
        std::fs::read_to_string(&arg)?.trim().to_string()
    } else {
        arg.trim().to_string()
    };

    let mut client = MobileClient::new(&auth_data)?;
    let t0 = Instant::now();
    let (items, next) = client.list_page(None)?;
    println!(
        "page1: {} items ({} videos, {} photos) in {:.1}s, next={}",
        items.len(),
        items.iter().filter(|i| i.is_video).count(),
        items.iter().filter(|i| !i.is_video).count(),
        t0.elapsed().as_secs_f32(),
        next.is_some()
    );

    // Show the newest item's human-readable timestamp and filename.
    if let Some(first) = items.first() {
        println!(
            "newest: video={} ts={} filename={:?}",
            first.is_video,
            first.timestamp,
            first.filename.as_deref()
        );
    }
    {
        use std::collections::HashSet;
        let uniq: HashSet<&str> = items.iter().map(|i| i.media_key.as_str()).collect();
        println!("page1 unique keys: {}/{}", uniq.len(), items.len());
        if let Some(tok) = &next {
            println!(
                "next token: len={} ascii={} prefix={}…",
                tok.len(),
                tok.is_ascii(),
                &tok[..tok.len().min(12)]
            );
        }
        if let Some(last) = items.last() {
            println!(
                "page1 last: key={}… ts={}",
                &last.media_key[..16],
                last.timestamp
            );
        }
    }

    // --- Follow a few continuation pages ---
    {
        use std::collections::HashSet;
        let mut seen: HashSet<String> = items.iter().map(|i| i.media_key.clone()).collect();
        let mut tok = next.clone();
        let mut total_raw = items.len();
        let mut page_no = 1;
        while let Some(t) = tok.clone() {
            if page_no >= 5 {
                println!("stopping after 5 pages (more pages remain)");
                break;
            }
            page_no += 1;
            let t1 = Instant::now();
            match client.list_page(Some(&t)) {
                Ok((items2, next2)) => {
                    let raw = items2.len();
                    let before = seen.len();
                    for it in &items2 {
                        seen.insert(it.media_key.clone());
                    }
                    total_raw += raw;
                    println!(
                        "page{page_no}: {raw} items in {:.1}s, new unique={}, cumulative unique={}, next={}",
                        t1.elapsed().as_secs_f32(),
                        seen.len() - before,
                        seen.len(),
                        next2.is_some()
                    );
                    if let Some(first) = items2.first() {
                        println!(
                            "  first: key={}… ts={}",
                            &first.media_key[..16],
                            first.timestamp
                        );
                    }
                    if let Some(last) = items2.last() {
                        println!(
                            "  last:  key={}… ts={}",
                            &last.media_key[..16],
                            last.timestamp
                        );
                    }
                    tok = next2;
                }
                Err(e) => {
                    println!("page{page_no} FAILED: {e:#}");
                    break;
                }
            }
        }
        println!("totals: raw={total_raw}, unique={}", seen.len());
    }

    let raw_http = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0")
        .build()?;

    // --- Video thumbnail via authenticated ap2 endpoint ---
    if let Some(v) = items.iter().find(|i| i.is_video && i.thumb_needs_auth()) {
        let url = v.thumbnail_url();
        println!(
            "\nvideo thumb url: {} (needs_auth={})",
            mask_url(&url),
            v.thumb_needs_auth()
        );

        let t2 = Instant::now();
        match client.get_thumbnail(&v.media_key, 384, 384) {
            Ok(bytes) => {
                let jpeg = bytes.starts_with(&[0xFF, 0xD8]);
                println!(
                    "  get_thumbnail (with bearer): {} bytes in {:.2}s, JPEG={}",
                    bytes.len(),
                    t2.elapsed().as_secs_f32(),
                    jpeg
                );
                if jpeg {
                    let out = std::env::temp_dir().join("lv_verify_video_thumb.jpg");
                    std::fs::write(&out, &bytes)?;
                    println!("  saved {}", out.display());
                }
            }
            Err(e) => println!("  get_thumbnail FAILED: {e:#}"),
        }

        // Same URL without any Authorization header.
        match raw_http.get(&url).send() {
            Ok(r) => {
                let status = r.status();
                let ct = r
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("?")
                    .to_string();
                let n = r.bytes().map(|b| b.len()).unwrap_or(0);
                println!(
                    "  same URL WITHOUT bearer: HTTP {status}, content-type={ct}, {} bytes",
                    n
                );
            }
            Err(e) => println!("  no-bearer request error: {e}"),
        }
    }

    // --- Photo CDN URLs (no auth) and authenticated endpoints ---
    if let Some(p) = items.iter().find(|i| !i.is_video && !i.base_url.is_empty()) {
        println!(
            "\nphoto: base={} file={:?}",
            mask_url(&p.base_url),
            p.filename.as_deref()
        );
        let thumb = p.thumbnail_url();
        match raw_http.get(&thumb).send() {
            Ok(r) => {
                let status = r.status();
                let ct = r
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("?")
                    .to_string();
                let bytes = r.bytes().map(|b| b.to_vec()).unwrap_or_default();
                println!(
                    "  thumb (no auth): HTTP {status}, ct={ct}, {} bytes, JPEG={}",
                    bytes.len(),
                    bytes.starts_with(&[0xFF, 0xD8])
                );
            }
            Err(e) => println!("  thumb error: {e}"),
        }
        let dl = p.download_image_url();
        match raw_http.get(&dl).header("Range", "bytes=0-2047").send() {
            Ok(r) => {
                let status = r.status();
                let ct = r
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("?")
                    .to_string();
                let cr = r
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_string();
                let n = r.bytes().map(|b| b.len()).unwrap_or(0);
                println!(
                    "  original (=d, Range 0-2047): HTTP {status}, ct={ct}, content-range={cr}, {} bytes",
                    n
                );
            }
            Err(e) => println!("  original error: {e}"),
        }

        // Authenticated ap2 thumbnail (does the same endpoint work for photos?)
        let t = Instant::now();
        match client.get_thumbnail(&p.media_key, 384, 384) {
            Ok(bytes) => println!(
                "  photo get_thumbnail (bearer/ap2): {} bytes in {:.2}s, JPEG={}",
                bytes.len(),
                t.elapsed().as_secs_f32(),
                bytes.starts_with(&[0xFF, 0xD8])
            ),
            Err(e) => println!("  photo get_thumbnail FAILED: {e:#}"),
        }

        // Full original bytes through the client (prepared URL + bearer).
        let t = Instant::now();
        match client.download_item(&p) {
            Ok(bytes) => println!(
                "  download_item: {} bytes in {:.2}s, JPEG={}, PNG={}",
                bytes.len(),
                t.elapsed().as_secs_f32(),
                bytes.starts_with(&[0xFF, 0xD8]),
                bytes.starts_with(&[0x89, b'P', b'N', b'G'])
            ),
            Err(e) => println!("  download_item FAILED: {e:#}"),
        }

        // Fresh download URL via PhotosPrepareDownload RPC.
        match client.get_item_download_url(&p.media_key) {
            Ok(fresh) => {
                println!("  prepared download URL: {}", mask_url(&fresh));
                match client.debug_probe_url(&fresh, Some("bytes=0-2047")) {
                    Ok((status, ct, cr, cl)) => {
                        println!(
                            "    bearer GET Range 0-2047: HTTP {status}, ct={ct}, content-range={cr}, content-length={cl}"
                        );
                    }
                    Err(e) => println!("    bearer GET failed: {e:#}"),
                }
                match client.debug_probe_url(&fresh, None) {
                    Ok((status, ct, cr, cl)) => {
                        println!(
                            "    bearer GET no Range: HTTP {status}, ct={ct}, content-range={cr}, content-length={cl}"
                        );
                    }
                    Err(e) => println!("    bearer GET failed: {e:#}"),
                }
            }
            Err(e) => println!("  get_item_download_url FAILED: {e:#}"),
        }
    }

    // --- Video direct signed URL (no auth) and authenticated download ---
    if let Some(v) = items
        .iter()
        .find(|i| i.is_video && i.direct_video_url.is_some())
    {
        let dl = v.download_video_url();
        println!("\nvideo direct: {}", mask_url(&dl));
        match raw_http.get(&dl).header("Range", "bytes=0-2047").send() {
            Ok(r) => {
                let status = r.status();
                let ct = r
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("?")
                    .to_string();
                let cr = r
                    .headers()
                    .get("content-range")
                    .and_then(|x| x.to_str().ok())
                    .unwrap_or("-")
                    .to_string();
                let n = r.bytes().map(|b| b.len()).unwrap_or(0);
                println!(
                    "  Range 0-2047 (no auth): HTTP {status}, ct={ct}, content-range={cr}, {} bytes",
                    n
                );
            }
            Err(e) => println!("  direct video error: {e}"),
        }
        match client.debug_probe_url(&dl, Some("bytes=0-2047")) {
            Ok((status, ct, cr, cl)) => {
                println!(
                    "  Range 0-2047 (bearer): HTTP {status}, ct={ct}, content-range={cr}, content-length={cl}"
                );
            }
            Err(e) => println!("  bearer probe failed: {e:#}"),
        }
        match client.get_item_download_url(&v.media_key) {
            Ok(fresh) => {
                println!("  prepared download URL: {}", mask_url(&fresh));
                match client.debug_probe_url(&fresh, Some("bytes=0-2047")) {
                    Ok((status, ct, cr, cl)) => {
                        println!(
                            "    bearer GET Range 0-2047: HTTP {status}, ct={ct}, content-range={cr}, content-length={cl}"
                        );
                    }
                    Err(e) => println!("    bearer GET failed: {e:#}"),
                }
            }
            Err(e) => println!("  get_item_download_url FAILED: {e:#}"),
        }
    }

    Ok(())
}
