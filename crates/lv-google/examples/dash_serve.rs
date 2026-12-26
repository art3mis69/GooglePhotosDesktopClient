//! Start the DASH streaming proxy for the first long video in library page 1
//! and keep it alive for a while so an external player/HTTP client can be
//! pointed at it.
//!
//! Usage:
//!   cargo run -p lv-google --release --example dash_serve -- <auth-file> [height] [seconds]

use lv_google::stream_proxy::StreamProxy;
use lv_google::{GphotosClient, mobile_client::MobileClient};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let arg = std::env::args()
        .nth(1)
        .expect("usage: dash_serve <auth-file> [height] [seconds]");
    let height = std::env::args()
        .nth(2)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(720);
    let secs = std::env::args()
        .nth(3)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(20);
    let auth_data = std::fs::read_to_string(&arg)?.trim().to_string();
    let mut client = MobileClient::new(&auth_data)?;
    let (items, _) = client.list_page(None)?;
    let video = items
        .iter()
        .filter(|i| i.is_video && i.video_duration_ms.unwrap_or(0) >= 5_000)
        .min_by_key(|v| v.video_duration_ms.unwrap_or(0))
        .expect("no video in page");
    let manifest = client.get_dash_manifest(&video.media_key)?;
    let proxy = StreamProxy::start_dash(&manifest, height)?;
    println!("URL={}", proxy.url());
    println!("TEMP={}", proxy.temp_path().display());
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(500));
        println!(
            "PROGRESS {:.2}s {}/{:?} complete={}",
            t0.elapsed().as_secs_f32(),
            proxy.downloaded_bytes(),
            proxy.total_bytes(),
            proxy.is_complete()
        );
    }
    Ok(())
}
