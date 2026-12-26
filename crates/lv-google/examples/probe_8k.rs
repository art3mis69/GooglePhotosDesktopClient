//! Inspect a specific (e.g. 8K) video upload: metadata, DASH manifest
//! availability and original download headers / magic bytes.
//!
//! Usage: cargo run -p lv-google --release --example probe_8k -- <auth-file> [needle]

use anyhow::Result;
use lv_google::GphotosClient;
use std::io::Read;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args.next().expect("usage: probe_8k <auth-file> [needle]");
    let needle = args
        .next()
        .unwrap_or_else(|| "WjoplqS1u18".to_string())
        .to_lowercase();
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    println!("library items: {}", items.len());
    let matches: Vec<_> = items
        .iter()
        .filter(|i| i.display_name().to_lowercase().contains(&needle))
        .cloned()
        .collect();
    println!("matches for {needle:?}: {}", matches.len());
    for it in &matches {
        println!(
            "  key={} name={:?} {}x{} video={} dur={:?} size={}MB ts={} fav={} locked={} origin={} ext={:?}",
            &it.media_key[..it.media_key.len().min(12)],
            it.display_name(),
            it.width,
            it.height,
            it.is_video,
            it.video_duration_ms,
            it.size_bytes / 1_000_000,
            it.timestamp,
            it.is_favorite,
            it.is_locked,
            it.origin,
            it.extension()
        );
    }
    let Some(item) = matches.first() else {
        return Ok(());
    };

    match client.get_dash_manifest(&item.media_key) {
        Ok(m) => {
            println!("DASH manifest: OK {} bytes", m.len());
            let v = lv_google::stream_proxy::dash_video_variants(&m).unwrap_or_default();
            for q in &v {
                println!(
                    "  variant {}x{} {}kbps",
                    q.width,
                    q.height,
                    q.bandwidth / 1000
                );
            }
            // Audio tracks / presentation duration.
            println!("  has mimeType video/webm: {}", m.contains("webm"));
            println!("  mpd len trimmed: {}", m.lines().count());
        }
        Err(e) => println!("DASH manifest: ERROR {e:#}"),
    }

    match client.get_thumbnail(&item.media_key, 384, 384) {
        Ok(b) => println!(
            "thumbnail: OK {} bytes magic={:02x?}",
            b.len(),
            &b[..b.len().min(8)]
        ),
        Err(e) => println!("thumbnail: ERROR {e:#}"),
    }

    match client.get_stream_source(item) {
        Ok(src) => {
            println!(
                "stream source host={}",
                src.url.split('/').nth(2).unwrap_or("?")
            );
            let http = reqwest::blocking::Client::builder().gzip(false).build()?;
            let mut req = http.get(&src.url).header("Accept-Encoding", "identity");
            for (k, v) in &src.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            match req.send() {
                Ok(resp) => {
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    println!(
                        "original GET: status={status} content-type={:?} content-length={:?} content-range={:?} accept-ranges={:?}",
                        headers.get("content-type").and_then(|v| v.to_str().ok()),
                        headers.get("content-length").and_then(|v| v.to_str().ok()),
                        headers.get("content-range").and_then(|v| v.to_str().ok()),
                        headers.get("accept-ranges").and_then(|v| v.to_str().ok()),
                    );
                    let mut buf = [0u8; 64];
                    let mut r = resp.take(64);
                    let n = r.read(&mut buf).unwrap_or(0);
                    println!("  first {n} bytes: {:02x?}", &buf[..n]);
                }
                Err(e) => println!("original GET failed: {e}"),
            }
        }
        Err(e) => println!("stream source ERROR {e:#}"),
    }
    Ok(())
}
