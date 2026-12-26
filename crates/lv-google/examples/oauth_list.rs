//! Example: list Google Photos items using the gotohp `oauth_token` (master token) API.
//!
//! Usage:
//!   cargo run -p lv-google --release --example oauth_list -- <token-file-or-token> [--pages N] [--dump FILE] [--thumb]
//!
//! - `token-file-or-token`: a path to a file containing the token (recommended), or the raw token itself.
//! - `--pages N`: how many pages to list (default 1, max 10).
//! - `--dump FILE`: write the raw protobuf response of the first page to FILE for debugging.
//! - `--thumb`: download the first item's thumbnail to `%TEMP%\oauth_list_thumb.jpg` to verify CDN URLs.

use lv_google::{GphotosClient, OauthTokenClient};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let mut token_arg: Option<String> = None;
    let mut pages: usize = 1;
    let mut dump: Option<String> = None;
    let mut thumb = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pages" => {
                pages = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1)
                    .clamp(1, 10);
            }
            "--dump" => dump = args.next(),
            "--thumb" => thumb = true,
            _ if token_arg.is_none() => token_arg = Some(arg),
            _ => {}
        }
    }

    let token = match token_arg {
        Some(a) => {
            let trimmed = a.trim();
            // If it looks like an existing path, read the token from the file.
            if !trimmed.starts_with("oauth2_") && std::path::Path::new(trimmed).exists() {
                std::fs::read_to_string(trimmed)?.trim().to_string()
            } else {
                trimmed.to_string()
            }
        }
        None => {
            eprintln!(
                "Usage: oauth_list <token-file-or-token> [--pages N] [--dump FILE] [--thumb]"
            );
            std::process::exit(1);
        }
    };

    println!(
        "Token loaded: {} chars, prefix {}***",
        token.len(),
        &token[..8.min(token.len())]
    );

    let started = Instant::now();
    let mut client = OauthTokenClient::new(&token)?;
    println!("Client built. Exchanging master token for bearer token...");

    // First page (this triggers the auth exchange).
    let (items, next) = client.list_page(None)?;
    println!(
        "Page 1: {} items in {:.1}s (bearer exchange + list)",
        items.len(),
        started.elapsed().as_secs_f32()
    );
    println!("Next page token present: {}", next.is_some());

    if let Some(path) = &dump {
        std::fs::write(path, format!("(items: {})\n", items.len()))?;
        println!("Wrote page-1 summary to {path}");
    }

    print_items(&items, 5);

    // Follow-up pages: verify the continuation token works.
    let mut next_tok = next;
    for page in 2..=pages {
        let Some(tok) = next_tok.clone() else {
            println!("No more pages after page {}.", page - 1);
            break;
        };
        let t0 = Instant::now();
        let (page_items, page_next) = client.list_page(Some(&tok))?;
        println!(
            "Page {page}: {} items in {:.1}s (token: {}...)",
            page_items.len(),
            t0.elapsed().as_secs_f32(),
            &tok[..tok.len().min(12)]
        );
        print_items(&page_items, 3);
        next_tok = page_next;
    }

    if thumb {
        if let Some(item) = items.first() {
            let url = item.thumbnail_url();
            println!("\nDownloading thumbnail: {url}");
            let resp = reqwest::blocking::Client::new()
                .get(&url)
                .header("User-Agent", "Mozilla/5.0")
                .send()?;
            let status = resp.status();
            let bytes = resp.bytes()?;
            println!("Thumbnail HTTP {status}, {} bytes", bytes.len());
            if status.is_success() && bytes.len() > 100 {
                let out = std::env::temp_dir().join("oauth_list_thumb.jpg");
                std::fs::write(&out, &bytes)?;
                println!("Saved to {}", out.display());
            } else {
                println!("Thumbnail fetch failed — CDN URL may need auth or is stale.");
            }
        } else {
            println!("\nNo items returned; skipping thumbnail test.");
        }
    }

    Ok(())
}

fn print_items(items: &[lv_google::GpItem], n: usize) {
    let videos = items.iter().filter(|i| i.is_video).count();
    println!("  ({videos} videos on this page)");
    for item in items.iter().take(n) {
        let key = if item.media_key.len() > 16 {
            format!("{}…", &item.media_key[..16])
        } else {
            item.media_key.clone()
        };
        println!(
            "  [{key}] {}x{} ts={} video={} dur={:?} file={:?}",
            item.width,
            item.height,
            item.timestamp,
            item.is_video,
            item.video_duration_ms,
            item.filename.as_deref().unwrap_or("?")
        );
        println!("    url={}", item.thumbnail_url());
    }
}
