//! Live test of DASH streaming: list a library page, pick a video, start the
//! DASH proxy, and drive `lv-video.exe` against the localhost URL.
//!
//! Usage:
//!   cargo run -p lv-google --release --example stream_test -- <auth-data-file> [index] [height]

use lv_google::stream_proxy::StreamProxy;
use lv_google::{GphotosClient, mobile_client::MobileClient};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let arg = std::env::args()
        .nth(1)
        .expect("usage: stream_test <auth-file> [index] [height]");
    let pick = std::env::args()
        .nth(2)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let height = std::env::args()
        .nth(3)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(720);
    let auth_data = std::fs::read_to_string(&arg)?.trim().to_string();
    let mut client = MobileClient::new(&auth_data)?;
    let t0 = Instant::now();
    let (items, _) = client.list_page(None)?;
    println!(
        "listed {} items in {:.1}s",
        items.len(),
        t0.elapsed().as_secs_f32()
    );

    let mut videos: Vec<_> = items
        .iter()
        .filter(|i| i.is_video && i.video_duration_ms.unwrap_or(0) >= 5_000)
        .collect();
    videos.sort_by_key(|v| v.video_duration_ms.unwrap_or(0));
    let video = videos
        .get(pick)
        .or_else(|| videos.first())
        .expect("no video in page");
    println!(
        "picked video: key={}… dur={:.1}s size={} bytes {}x{} fav={} archived={} origin={} loc={:?}",
        &video.media_key[..video.media_key.len().min(10)],
        video.video_duration_ms.unwrap_or(0) as f64 / 1000.0,
        video.size_bytes,
        video.width,
        video.height,
        video.is_favorite,
        video.is_archived,
        video.origin,
        video.location_name,
    );

    let t1 = Instant::now();
    let manifest = client.get_dash_manifest(&video.media_key)?;
    println!(
        "dash manifest: {} bytes in {:.2}s",
        manifest.len(),
        t1.elapsed().as_secs_f32()
    );
    let t2 = Instant::now();
    let proxy = StreamProxy::start_dash(&manifest, height)?;
    println!(
        "proxy ready in {:.2}s url={} preloaded={} / {:?}",
        t2.elapsed().as_secs_f32(),
        proxy.url(),
        proxy.downloaded_bytes(),
        proxy.total_bytes()
    );

    let exe = std::path::Path::new("target/release/lv-video.exe");
    let mut child = Command::new(exe)
        .arg(proxy.url())
        .arg("--max-w")
        .arg("960")
        .arg("--max-h")
        .arg("540")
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
    let mut first_frame: Option<Duration> = None;
    let mut frames = 0usize;
    let mut last_pos = 0u64;
    let mut sent_seek = false;
    let mut sent_seek2 = false;
    let mut sent_pause = false;
    while start.elapsed() < Duration::from_secs(16) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    match v["event"].as_str() {
                        Some("ready") => println!(
                            "[{:5.2}s] ready {}x{} duration={}ms (buffered {} / {:?})",
                            start.elapsed().as_secs_f32(),
                            v["width"],
                            v["height"],
                            v["duration_ms"],
                            proxy.downloaded_bytes(),
                            proxy.total_bytes()
                        ),
                        Some("frame") => {
                            frames += 1;
                            last_pos = v["position_ms"].as_u64().unwrap_or(0);
                            if first_frame.is_none() {
                                first_frame = Some(start.elapsed());
                                println!(
                                    "[{:5.2}s] FIRST FRAME pos={}ms (buffered {} / {:?})",
                                    start.elapsed().as_secs_f32(),
                                    last_pos,
                                    proxy.downloaded_bytes(),
                                    proxy.total_bytes()
                                );
                            }
                        }
                        Some("state") => {
                            println!("[{:5.2}s] state {}", start.elapsed().as_secs_f32(), line)
                        }
                        Some("ended") => {
                            println!("[{:5.2}s] ENDED", start.elapsed().as_secs_f32());
                            break;
                        }
                        Some("error") => {
                            println!("[{:5.2}s] ERROR {}", start.elapsed().as_secs_f32(), line);
                            break;
                        }
                        _ => {}
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        if !sent_seek && start.elapsed() > Duration::from_secs(4) {
            sent_seek = true;
            let dur = video.video_duration_ms.unwrap_or(60_000);
            let target = dur * 3 / 5;
            println!(
                "[{:5.2}s] SEEK -> {}ms (buffered {} / {:?})",
                start.elapsed().as_secs_f32(),
                target,
                proxy.downloaded_bytes(),
                proxy.total_bytes()
            );
            let _ = writeln!(stdin, "{{\"cmd\":\"seek\",\"position_ms\":{target}}}");
            let _ = stdin.flush();
        }
        if !sent_seek2 && start.elapsed() > Duration::from_secs(8) {
            sent_seek2 = true;
            println!("[{:5.2}s] SEEK -> 0ms", start.elapsed().as_secs_f32());
            let _ = writeln!(stdin, "{{\"cmd\":\"seek\",\"position_ms\":0}}");
            let _ = stdin.flush();
        }
        if !sent_pause && start.elapsed() > Duration::from_secs(12) {
            sent_pause = true;
            println!("[{:5.2}s] PAUSE", start.elapsed().as_secs_f32());
            let _ = writeln!(stdin, "{{\"cmd\":\"pause\"}}");
            let _ = stdin.flush();
        }
    }
    println!(
        "summary: frames={} first_frame={:?} last_pos={}ms buffered={} / {:?} complete={}",
        frames,
        first_frame.map(|d| d.as_secs_f32()),
        last_pos,
        proxy.downloaded_bytes(),
        proxy.total_bytes(),
        proxy.is_complete()
    );
    if let Ok(dump) = std::env::var("LV_STREAM_DUMP") {
        let _ = std::fs::copy(proxy.temp_path(), &dump);
        println!("dumped assembled stream to {dump}");
    }
    let _ = writeln!(stdin, "{{\"cmd\":\"quit\"}}");
    let _ = stdin.flush();
    std::thread::sleep(Duration::from_millis(300));
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}
