//! Example: list the first 10 Google Photos items using the mobile (androidId) API.
//!
//! Usage:
//!   cargo run -p lv-google --release --example mobile_list -- <auth-data-file-or-string>
//!
//! The argument can be a path to a file containing the `androidId=...&Token=...`
//! credential string (recommended — keeps the secret out of shell history),
//! or the raw credential string itself.

use lv_google::{GphotosClient, mobile_client::MobileClient};

fn main() -> anyhow::Result<()> {
    let arg = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("Usage: mobile_list <auth-data-file-or-string>");
        std::process::exit(1);
    });

    // If the argument is an existing file, read the credential from it.
    let auth_data = if !arg.starts_with("androidId=") && std::path::Path::new(&arg).exists() {
        std::fs::read_to_string(&arg)?.trim().to_string()
    } else {
        arg.trim().to_string()
    };

    println!(
        "Initialising mobile client (credential: {} chars)...",
        auth_data.len()
    );
    let mut client = MobileClient::new(&auth_data)?;
    println!("Fetching first page...");

    let (items, next) = client.list_page(None)?;
    println!(
        "Got {} items on first page. Next page token: {:?}",
        items.len(),
        next.as_deref().map(|s| &s[..s.len().min(20)])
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
