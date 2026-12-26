//! Save the first few MB of a video's DASH stream (init + first fragments)
//! to a local file so external tools (ffprobe) can inspect the actual stream
//! metadata. Usage: dash_dump_probe <auth> <needle> <height> <out-file> [mb]

use lv_google::GphotosClient;
use lv_google::stream_proxy::StreamProxy;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: dash_dump_probe <auth> <needle> <height> <out> [mb]");
    let needle = args.next().unwrap_or_default().to_lowercase();
    let height: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1080);
    let out = args.next().expect("output file");
    let mb: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let item = items
        .into_iter()
        .find(|i| i.is_video && i.display_name().to_lowercase().contains(&needle))
        .ok_or_else(|| anyhow::anyhow!("no item matching {needle:?}"))?;
    println!(
        "item: {} {}x{}",
        item.display_name(),
        item.width,
        item.height
    );
    let manifest = client.get_dash_manifest(&item.media_key)?;
    let proxy = StreamProxy::start_dash(&manifest, height)?;
    println!(
        "quality={:?} temp={}",
        proxy.video_quality(),
        proxy.temp_path().display()
    );
    let target = mb * 1_000_000;
    let deadline = Instant::now() + Duration::from_secs(40);
    while proxy.downloaded_bytes() < target && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    println!(
        "downloaded={} total={:?}",
        proxy.downloaded_bytes(),
        proxy.total_bytes()
    );
    let path = proxy.temp_path();
    let data = std::fs::read(path)?;
    let n = data.len().min(target as usize).max(1);
    // Only the init + first fragments are needed for metadata inspection.
    std::fs::write(&out, &data[..n])?;
    println!("wrote {} bytes to {out}", n);
    Ok(())
}
