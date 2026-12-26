//! Inspect a >1080p original video download: MP4 atom layout (is `moov` at the
//! front?) and whether the signed URL honours HTTP Range requests.
//!
//! Usage: cargo run -p lv-google --release --example probe_original -- <auth-file>

use anyhow::Result;
use lv_google::GphotosClient;
use lv_google::mobile_client::MobileClient;
use std::io::Read;

fn main() -> Result<()> {
    let arg = std::env::args()
        .nth(1)
        .expect("usage: probe_original <auth-file>");
    let auth = std::fs::read_to_string(&arg)?.trim().to_string();
    let mut client = MobileClient::new(&auth)?;
    let (items, _) = client.list_page(None)?;
    println!("page items: {}", items.len());
    let mut picked = None;
    for it in &items {
        if it.is_video && it.width.max(it.height) >= 3000 && it.size_bytes > 5_000_000 {
            picked = Some(it.clone());
            break;
        }
    }
    let Some(item) = picked else {
        println!("no 4K video found");
        return Ok(());
    };
    println!(
        "picked: {} {}x{} size={} dur={:?} key={}…",
        item.display_name(),
        item.width,
        item.height,
        item.size_bytes,
        item.video_duration_ms,
        &item.media_key[..item.media_key.len().min(12)]
    );
    let src = client.get_stream_source(&item)?;
    println!(
        "host={} headers={}",
        src.url.split('/').nth(2).unwrap_or("?"),
        src.headers.len()
    );

    let http = reqwest::blocking::Client::builder().gzip(false).build()?;

    // 1) Range request check.
    {
        let mut req = http.get(&src.url).header("Range", "bytes=0-65535");
        for (k, v) in &src.headers {
            if k.eq_ignore_ascii_case("authorization") {
                req = req.header(k, v);
            }
        }
        let resp = req.send()?;
        let status = resp.status();
        let hdrs = resp.headers().clone();
        println!(
            "range GET -> status={status} content-length={:?} content-range={:?} accept-ranges={:?}",
            hdrs.get("content-length").and_then(|v| v.to_str().ok()),
            hdrs.get("content-range").and_then(|v| v.to_str().ok()),
            hdrs.get("accept-ranges").and_then(|v| v.to_str().ok()),
        );
        let mut body = resp.take(65536);
        let mut v = Vec::new();
        let _ = body.read_to_end(&mut v);
        println!(
            "  read {} bytes (first 16: {:02x?})",
            v.len(),
            &v[..v.len().min(16)]
        );
    }

    // 2) Sequential GET, read first 6 MB and inspect top-level MP4 boxes.
    {
        let mut req = http.get(&src.url);
        for (k, v) in &src.headers {
            if k.eq_ignore_ascii_case("authorization") {
                req = req.header(k, v);
            }
        }
        let resp = req.send()?;
        println!("full GET -> status={}", resp.status());
        let mut resp = resp;
        let mut buf: Vec<u8> = Vec::with_capacity(6 * 1024 * 1024);
        let mut chunk = [0u8; 65536];
        while buf.len() < 6 * 1024 * 1024 {
            let n = resp.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        println!("read {} bytes; scanning top-level boxes:", buf.len());
        let mut pos = 0usize;
        let mut boxes = 0;
        while pos + 8 <= buf.len() && boxes < 12 {
            let size =
                u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
            let typ = String::from_utf8_lossy(&buf[pos + 4..pos + 8]).to_string();
            let (hdr, size) = if size == 1 && pos + 16 <= buf.len() {
                let big = u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().unwrap());
                (16u64, big)
            } else if size == 0 {
                (8u64, buf.len() as u64 - pos as u64)
            } else {
                (8u64, size)
            };
            println!("  @{pos} '{typ}' size={size}");
            if size < hdr {
                break;
            }
            pos = pos.saturating_add(size as usize);
            boxes += 1;
        }
    }
    Ok(())
}
