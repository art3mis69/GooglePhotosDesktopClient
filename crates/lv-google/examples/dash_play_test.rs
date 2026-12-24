//! Open one video's DASH stream through `lv-video.exe` (like the app does) and
//! report how long "Preparing stream" takes plus playback progress.
//!
//! Usage: cargo run -p lv-google --release --example dash_play_test -- <auth-file> <needle> [height] [seconds]

use lv_google::GphotosClient;
use lv_google::stream_proxy::{
    StreamProxy, auto_pick_height, dash_video_variants, measure_network_mbps,
};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let cred = args
        .next()
        .expect("usage: dash_play_test <auth> <needle> [height] [seconds]");
    let needle = args.next().unwrap_or_default().to_lowercase();
    let height: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    let start_ms: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(4000);
    let seek_ms: Option<u64> = args.next().and_then(|s| s.parse().ok());
    let seek_after: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    // Optional list of timed seeks: LV_TEST_SEEKS="5:120000;8:30000".
    let mut seeks: Vec<(u64, u64)> = std::env::var("LV_TEST_SEEKS")
        .ok()
        .map(|s| {
            s.split(';')
                .filter_map(|p| {
                    let (a, b) = p.split_once(':')?;
                    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(ms) = seek_ms {
        seeks.push((seek_after, ms));
    }
    seeks.sort_by_key(|s| s.0);
    let auth = std::fs::read_to_string(&cred)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let item = items
        .into_iter()
        .find(|i| i.is_video && i.display_name().to_lowercase().contains(&needle))
        .ok_or_else(|| anyhow::anyhow!("no item matching {needle:?}"))?;
    println!(
        "item: {} {}x{} {}MB dur={}ms",
        item.display_name(),
        item.width,
        item.height,
        item.size_bytes / 1_000_000,
        item.video_duration_ms.unwrap_or(0)
    );
    let t0 = Instant::now();
    let manifest = client.get_dash_manifest(&item.media_key)?;
    println!(
        "manifest {} bytes in {:.2}s",
        manifest.len(),
        t0.elapsed().as_secs_f32()
    );
    if let Some(p) = std::env::var_os("LV_DASH_SAVE_MANIFEST") {
        let _ = std::fs::write(p, &manifest);
    }
    let variants = dash_video_variants(&manifest)?;
    let picked = if height == 0 {
        let t = Instant::now();
        let speed = measure_network_mbps(&manifest);
        let h = auto_pick_height(&variants, speed, 1080);
        println!(
            "measure {:?} in {:.2}s -> pick {}",
            speed,
            t.elapsed().as_secs_f32(),
            h
        );
        h
    } else {
        height
    };
    let t1 = Instant::now();
    let proxy = StreamProxy::start_dash(&manifest, picked)?;
    println!(
        "proxy ready in {:.2}s quality={:?} url={}",
        t1.elapsed().as_secs_f32(),
        proxy.video_quality(),
        proxy.url()
    );

    let exe = std::path::Path::new("target/release/lv-video.exe");
    let mut child = Command::new(exe)
        .arg(proxy.url())
        .arg("--max-w")
        .arg("1280")
        .arg("--max-h")
        .arg("720")
        .arg("--start-ms")
        .arg(start_ms.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let start = Instant::now();
    let mut frames = 0usize;
    let mut last_pos = 0u64;
    let mut last_frame_t = Instant::now();
    let mut first_frame: Option<Duration> = None;
    let mut next_seek = 0usize;
    while start.elapsed() < Duration::from_secs(secs) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    match v["event"].as_str() {
                        Some("ready") => println!(
                            "[{:5.2}s] ready {}x{} duration={}ms",
                            start.elapsed().as_secs_f32(),
                            v["width"],
                            v["height"],
                            v["duration_ms"]
                        ),
                        Some("frame") => {
                            frames += 1;
                            last_pos = v["position_ms"].as_u64().unwrap_or(0);
                            last_frame_t = Instant::now();
                            if first_frame.is_none() {
                                first_frame = Some(start.elapsed());
                                println!(
                                    "[{:5.2}s] FIRST FRAME pos={}ms (downloaded {})",
                                    start.elapsed().as_secs_f32(),
                                    last_pos,
                                    proxy.downloaded_bytes()
                                );
                            }
                        }
                        Some("error") => {
                            println!("[{:5.2}s] ERROR {}", start.elapsed().as_secs_f32(), line);
                            break;
                        }
                        Some("ended") => {
                            println!("[{:5.2}s] ENDED", start.elapsed().as_secs_f32());
                            break;
                        }
                        _ => {}
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // request the current position every ~3s so progress is visible
            }
            Err(_) => break,
        }
        while next_seek < seeks.len() && start.elapsed() > Duration::from_secs(seeks[next_seek].0) {
            let (_, pos_ms) = seeks[next_seek];
            next_seek += 1;
            let _ = writeln!(stdin, "{{\"cmd\":\"seek\",\"position_ms\":{pos_ms}}}");
            let _ = stdin.flush();
            println!(
                "[{:5.2}s] seek -> {pos_ms}ms",
                start.elapsed().as_secs_f32()
            );
        }
        static LAST_TICK: std::sync::OnceLock<std::sync::Mutex<Instant>> =
            std::sync::OnceLock::new();
        let m = LAST_TICK.get_or_init(|| std::sync::Mutex::new(Instant::now()));
        let mut last = m.lock().unwrap();
        if last.elapsed() >= Duration::from_secs(3) {
            *last = Instant::now();
            println!(
                "[{:5.2}s] status: frames={} last_pos={}ms (last frame {:.2}s ago) downloaded={}",
                start.elapsed().as_secs_f32(),
                frames,
                last_pos,
                last_frame_t.elapsed().as_secs_f32(),
                proxy.downloaded_bytes()
            );
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    println!(
        "done: frames={} first_frame={:?} last_pos={}ms",
        frames, first_frame, last_pos
    );
    Ok(())
}
