//! Live check of Google Photos album listing: prints the albums returned by
//! `GphotosClient::list_albums` and how many library items map to each album
//! through `GpItem::collection_key`.
//!
//! Usage: cargo run -p lv-google --release --example probe_albums -- <auth-file>

use anyhow::Result;
use lv_google::GphotosClient;
use std::collections::HashMap;

fn main() -> Result<()> {
    let arg = std::env::args()
        .nth(1)
        .expect("usage: probe_albums <auth-file>");
    let raw = std::fs::read_to_string(&arg)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&raw)?;
    let albums = client.list_albums()?;
    println!("albums: {}", albums.len());
    let (items, _) = client.list_page(None)?;
    let mut by_collection: HashMap<&str, usize> = HashMap::new();
    let mut with_collection = 0usize;
    for it in &items {
        if !it.collection_key.is_empty() {
            with_collection += 1;
            *by_collection.entry(it.collection_key.as_str()).or_default() += 1;
        }
    }
    println!(
        "page items: {} (with collection_key: {}, distinct collections: {})",
        items.len(),
        with_collection,
        by_collection.len()
    );
    let mut matched_items = 0usize;
    let mut matched_albums = 0usize;
    for a in albums.iter().take(12) {
        let n = by_collection
            .get(a.media_key.as_str())
            .copied()
            .unwrap_or(0);
        println!(
            "  - {:?} count={} mapped={} cover={} ts={}",
            a.title,
            a.item_count,
            n,
            a.cover_media_key.is_some(),
            a.timestamp
        );
    }
    for a in &albums {
        if let Some(n) = by_collection.get(a.media_key.as_str()) {
            matched_albums += 1;
            matched_items += *n;
        }
    }
    println!(
        "matched albums: {matched_albums}/{} items={matched_items}",
        albums.len()
    );
    Ok(())
}
