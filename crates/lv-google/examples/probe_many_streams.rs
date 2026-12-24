//! Time the app's DASH open path across several 4K videos to spot slow or
//! hanging streams.
//!
//! Usage: cargo run -p lv-google --release --example probe_many_streams -- <auth-file> [limit] [needle]

use lv_google::GphotosClient;
use lv_google::stream_proxy::{
    StreamProxy, auto_pick_height, dash_video_variants, measure_network_mbps,
};
use std::io::Write;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: probe_many_streams <auth> [limit] [needle]");
    let limit: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(8);
    let needle = args.next().unwrap_or_default().to_lowercase();
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let t0 = Instant::now();
    let items = client.list_all()?;
    println!(
        "listed {} items in {:.1}s",
        items.len(),
        t0.elapsed().as_secs_f32()
    );
    let mut vids: Vec<_> = items
        .into_iter()
        .filter(|i| i.is_video && (i.height >= 2000 || i.width >= 3500))
        .filter(|i| needle.is_empty() || i.display_name().to_lowercase().contains(&needle))
        .collect();
    vids.sort_by_key(|i| std::cmp::Reverse(i.size_bytes));
    println!(
        "{} 4K+ videos; probing first {}",
        vids.len(),
        limit.min(vids.len())
    );
    for (idx, item) in vids.iter().take(limit).enumerate() {
        println!(
            "\n[{}] {} {}x{} {}MB ext={:?}",
            idx + 1,
            item.display_name(),
            item.width,
            item.height,
            item.size_bytes / 1_000_000,
            item.extension()
        );
        let _ = std::io::stdout().flush();
        let t = Instant::now();
        let manifest = match client.get_dash_manifest(&item.media_key) {
            Ok(m) => m,
            Err(e) => {
                println!(
                    "  manifest FAILED in {:.2}s: {e}",
                    t.elapsed().as_secs_f32()
                );
                let _ = std::io::stdout().flush();
                continue;
            }
        };
        println!(
            "  manifest {} bytes in {:.2}s",
            manifest.len(),
            t.elapsed().as_secs_f32()
        );
        let variants = dash_video_variants(&manifest).unwrap_or_default();
        println!(
            "  variants: {}",
            variants
                .iter()
                .map(|v| format!("{}x{}@{:.1}M", v.width, v.height, v.bandwidth as f64 / 1e6))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let _ = std::io::stdout().flush();
        let t = Instant::now();
        let speed = measure_network_mbps(&manifest);
        println!(
            "  measure_network_mbps: {:?} in {:.2}s",
            speed,
            t.elapsed().as_secs_f32()
        );
        let picked = auto_pick_height(&variants, speed, 1080);
        println!("  auto_pick_height -> {picked}");
        let _ = std::io::stdout().flush();
        let t = Instant::now();
        match StreamProxy::start_dash(&manifest, picked) {
            Ok(proxy) => {
                println!(
                    "  start_dash ok in {:.2}s quality={:?} total={:?}",
                    t.elapsed().as_secs_f32(),
                    proxy.video_quality(),
                    proxy.total_bytes()
                );
                for sec in 1..=20 {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    println!("  after {sec}s downloaded={}", proxy.downloaded_bytes());
                    let _ = std::io::stdout().flush();
                }
            }
            Err(e) => println!(
                "  start_dash FAILED in {:.2}s: {e}",
                t.elapsed().as_secs_f32()
            ),
        }
        let _ = std::io::stdout().flush();
    }
    Ok(())
}
