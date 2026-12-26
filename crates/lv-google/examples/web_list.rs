//! Example: list the first 10 Google Photos items using the web (cookie) API.
//!
//! Usage: cargo run -p lv-google --example web_list -- C:\path\to\cookies.txt

use lv_google::{GphotosClient, web_client::WebClient};
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let cookies_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            eprintln!("Usage: web_list <cookies.txt>");
            std::process::exit(1);
        });

    println!("Loading cookies from {}", cookies_path.display());
    let mut client = WebClient::new(&cookies_path)?;
    println!("Session initialised. Fetching first page...");

    let (items, next) = client.list_page(None)?;
    println!(
        "Got {} items on first page. Next page token: {:?}",
        items.len(),
        next
    );
    println!();
    for item in items.iter().take(10) {
        println!(
            "  [{}] {}x{} ts={} video={} url={}",
            item.media_key,
            item.width,
            item.height,
            item.timestamp,
            item.is_video,
            item.thumbnail_url(),
        );
    }
    Ok(())
}
