//! Time the app's DASH open path for a specific video (by filename needle):
//! manifest fetch, network measurement, auto height pick, start_dash(1080).
//!
//! Usage: cargo run -p lv-google --release --example probe_stream -- <auth-file> <needle> [height]

use lv_google::GphotosClient;
use lv_google::stream_proxy::{StreamProxy, dash_video_variants};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: probe_stream <auth> <needle> [height]");
    let needle = args.next().unwrap_or_default().to_lowercase();
    let height: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1080);
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let item = items
        .into_iter()
        .find(|i| i.is_video && i.display_name().to_lowercase().contains(&needle))
        .ok_or_else(|| anyhow::anyhow!("no item matching {needle:?}"))?;
    println!(
        "item: {} {}x{} {}MB",
        item.display_name(),
        item.width,
        item.height,
        item.size_bytes / 1_000_000
    );
    let t0 = Instant::now();
    let manifest = client.get_dash_manifest(&item.media_key)?;
    println!(
        "manifest: {} bytes in {:.2}s",
        manifest.len(),
        t0.elapsed().as_secs_f32()
    );
    let variants = dash_video_variants(&manifest).unwrap_or_default();
    for v in &variants {
        println!(
            "  variant {}x{} {}kbps",
            v.width,
            v.height,
            v.bandwidth / 1000
        );
    }
    let picked = variants
        .iter()
        .filter(|v| v.height > 0 && v.height <= height)
        .max_by_key(|v| (v.height, v.bandwidth))
        .map(|v| v.height)
        .unwrap_or(height);
    println!("deterministic pick -> {picked}");
    let t2 = Instant::now();
    println!("starting StreamProxy::start_dash({picked}) ...");
    let proxy = StreamProxy::start_dash(&manifest, picked)?;
    println!(
        "proxy ready in {:.2}s quality={:?} url={}",
        t2.elapsed().as_secs_f32(),
        proxy.video_quality(),
        proxy.url()
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    println!(
        "after 2s downloaded={} total={:?}",
        proxy.downloaded_bytes(),
        proxy.total_bytes()
    );
    Ok(())
}
