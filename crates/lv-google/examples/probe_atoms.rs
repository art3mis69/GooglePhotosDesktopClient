//! Scan >1080p original video headers: list sizes and inspect MP4 box layout
//! (is `moov` at the front = faststart, or after `mdat` = not streamable?).
//!
//! Usage: cargo run -p lv-google --release --example probe_atoms -- <auth-file> [min_mb] [max_count]

use anyhow::Result;
use lv_google::GphotosClient;
use lv_google::mobile_client::MobileClient;
use std::io::Read;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: probe_atoms <auth-file> [min_mb] [max_count]");
    let min_mb: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let max_count: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(12);
    let needle = args.next().unwrap_or_default().to_lowercase();
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = MobileClient::new(&auth)?;
    let (items, _) = client.list_page(None)?;
    let mut seen = std::collections::HashSet::new();
    let mut cands: Vec<_> = items
        .iter()
        .filter(|i| {
            i.is_video
                && i.width.max(i.height) > 1920
                && i.size_bytes >= min_mb * 1_000_000
                && i.size_bytes <= 5000 * 1_000_000
                && (needle.is_empty() || i.display_name().to_lowercase().contains(&needle))
                && seen.insert(i.media_key.clone())
        })
        .cloned()
        .collect();
    cands.sort_by_key(|i| i.size_bytes);
    println!("candidates: {}", cands.len());
    for c in cands.iter().take(30) {
        println!(
            "  {}MB {}x{} dur={}s {:?}",
            c.size_bytes / 1_000_000,
            c.width,
            c.height,
            c.video_duration_ms.unwrap_or(0) / 1000,
            c.display_name()
        );
    }
    let http = reqwest::blocking::Client::builder().gzip(false).build()?;
    // Inspect the largest candidates (where moov-at-end hurts most).
    let picks: Vec<_> = cands.iter().rev().take(max_count).cloned().collect();
    for c in picks {
        let Ok(src) = client.get_stream_source(&c) else {
            println!("[skip] no source for {}", c.display_name());
            continue;
        };
        let mut req = http.get(&src.url).header("Accept-Encoding", "identity");
        for (k, v) in &src.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let Ok(resp) = req.send() else {
            println!("[skip] GET failed for {}", c.display_name());
            continue;
        };
        let mut resp = resp;
        let limit = 24 * 1024 * 1024usize;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 65536];
        while buf.len() < limit {
            let n = match resp.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
        }
        let magic = format!("{:02x?}", &buf[..buf.len().min(8)]);
        let mut pos = 0usize;
        let mut layout = Vec::new();
        while pos + 8 <= buf.len() && layout.len() < 8 {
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
            layout.push(format!("{typ}@{pos}({size})"));
            if typ == "moov" || typ == "mdat" {
                // For mdat, skip past it without reading (we only have header).
                if typ == "mdat" && pos + size as usize > buf.len() {
                    layout.push(format!("<mdat extends beyond {limit} bytes>"));
                    break;
                }
            }
            if size < hdr {
                break;
            }
            pos = pos.saturating_add(size as usize);
            if layout.iter().any(|s| s.starts_with("moov@")) {
                break;
            }
        }
        println!(
            "[atoms] {}MB magic={} {} -> {}",
            c.size_bytes / 1_000_000,
            magic,
            c.display_name(),
            layout.join(" ")
        );
    }
    Ok(())
}
