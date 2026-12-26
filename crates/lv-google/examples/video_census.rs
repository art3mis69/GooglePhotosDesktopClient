//! Count videos by filename extension and print samples.
//! Usage: video_census <auth-file> [needle]

use lv_google::GphotosClient;
use std::collections::BTreeMap;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args.next().expect("usage: video_census <auth> [needle]");
    let needle = args.next().unwrap_or_default().to_lowercase();
    let needle = if needle == "-" { String::new() } else { needle };
    let ext_filter = args.next().unwrap_or_default().to_lowercase();
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let videos: Vec<_> = items
        .into_iter()
        .filter(|i| {
            i.is_video && (needle.is_empty() || i.display_name().to_lowercase().contains(&needle))
        })
        .collect();
    println!("videos: {}", videos.len());
    let mut heights: BTreeMap<u32, usize> = BTreeMap::new();
    for v in &videos {
        *heights.entry(v.height.max(v.width)).or_default() += 1;
    }
    println!("by max dimension: {:?}", heights);
    println!("-- small videos --");
    for v in &videos {
        if v.width.min(v.height) < 700 || v.width.max(v.height) < 1500 {
            println!(
                "  {}x{} {}MB dur={:?}ms  {}",
                v.width,
                v.height,
                v.size_bytes / 1_000_000,
                v.video_duration_ms,
                v.display_name()
            );
        }
    }
    let mut by_ext: BTreeMap<String, Vec<&lv_google::GpItem>> = BTreeMap::new();
    for v in &videos {
        let name = v.display_name();
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_lowercase())
            .unwrap_or_else(|| "(none)".into());
        if !ext_filter.is_empty() && ext != ext_filter {
            continue;
        }
        by_ext.entry(ext).or_default().push(v);
    }
    for (ext, list) in &by_ext {
        println!("== .{ext}: {} ==", list.len());
        for v in list.iter().take(15) {
            println!(
                "  {}x{} {}MB dur={:?}ms  {}",
                v.width,
                v.height,
                v.size_bytes / 1_000_000,
                v.video_duration_ms,
                v.display_name()
            );
        }
    }
    Ok(())
}
