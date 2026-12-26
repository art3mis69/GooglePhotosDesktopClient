//! End-to-end check of progressive original playback: download a >1080p
//! original into a GrowingFileServer, start `lv-video` on the localhost URL
//! while the download is paused partway, verify frames arrive and a seek
//! inside the buffered range works.
//!
//! Usage: cargo run -p lv-google --release --example progressive_test -- <auth-file>

use anyhow::Result;
use lv_google::growing_file::DownloadHandle;
use lv_google::{GphotosClient, GrowingFileServer};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let arg = args
        .next()
        .expect("usage: progressive_test <auth-file> [start_ms] [needle]");
    let start_ms: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let needle = args.next().unwrap_or_default().to_lowercase();
    let auth = std::fs::read_to_string(&arg)?.trim().to_string();
    let mut client = lv_google::mobile_client::MobileClient::new(&auth)?;
    let items = client.list_all()?;
    let mut candidates: Vec<_> = items
        .iter()
        .filter(|i| {
            i.is_video
                && i.width.max(i.height) >= 3000
                && i.size_bytes > 20_000_000
                && (needle.is_empty() || i.display_name().to_lowercase().contains(&needle))
        })
        .cloned()
        .collect();
    candidates.sort_by_key(|i| i.size_bytes);
    let item = candidates
        .first()
        .cloned()
        .expect("no matching video found");
    println!(
        "picked: {} {}x{} size={}MB dur={:?}ms",
        item.display_name(),
        item.width,
        item.height,
        item.size_bytes / 1_000_000,
        item.video_duration_ms
    );
    let src = client.get_stream_source(&item)?;

    let path = std::env::temp_dir().join(format!("lv_prog_test_{}.mp4", std::process::id()));
    let server = GrowingFileServer::new(path.clone(), item.size_bytes)?;
    let url = server.url();
    let handle: DownloadHandle = server.handle();
    println!("server: {url} path={}", path.display());

    // Writer thread: pauses after PAUSE_AT bytes to prove progressive playback.
    let handle_w = handle.clone();
    let pause_at = 48_000_000u64.min(item.size_bytes / 2);
    let writer = std::thread::spawn(move || -> Result<()> {
        let http = reqwest::blocking::Client::builder().gzip(false).build()?;
        let mut req = http.get(&src.url).header("Accept-Encoding", "identity");
        for (k, v) in &src.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send()?;
        let total = resp.content_length().unwrap_or(item.size_bytes);
        handle_w.set_total(total);
        let mut resp = resp;
        let mut file = std::fs::File::create(&path)?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut downloaded = 0u64;
        let mut paused = false;
        loop {
            if handle_w.is_cancelled() {
                break;
            }
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            downloaded += n as u64;
            handle_w.set_downloaded(downloaded);
            if !paused && downloaded >= pause_at {
                paused = true;
                println!("[writer] paused at {}MB", downloaded / 1_000_000);
                std::thread::sleep(Duration::from_millis(6000));
                println!("[writer] resumed at {}MB", downloaded / 1_000_000);
            }
            if downloaded >= 220_000_000 {
                println!(
                    "[writer] stopping early at {}MB (test cap)",
                    downloaded / 1_000_000
                );
                break;
            }
        }
        file.flush()?;
        if downloaded >= total {
            handle_w.finish();
            println!("[writer] finished {}MB", downloaded / 1_000_000);
        }
        Ok(())
    });

    let exe = std::path::Path::new("target/release/lv-video.exe");
    let mut cmd = Command::new(exe);
    cmd.arg(&url)
        .arg("--max-w")
        .arg("1280")
        .arg("--max-h")
        .arg("720");
    if start_ms > 0 {
        cmd.arg("--start-ms").arg(start_ms.to_string());
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let started = Instant::now();
    let mut frames = 0usize;
    let mut last_pos = 0u64;
    let mut seek_sent = false;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            println!("[player] exited");
            break;
        }
        let elapsed = started.elapsed().as_secs_f32();
        if line.contains("\"frame\"") {
            frames += 1;
            if let Some(pos) = line.split("\"position_ms\":").nth(1)
                && let Ok(p) = pos
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap_or("")
                    .parse::<u64>()
            {
                last_pos = p;
            }
            if frames <= 3 || frames.is_multiple_of(25) {
                println!("[player {elapsed:.1}s] frame #{frames} pos={last_pos}ms");
            }
        } else {
            println!("[player {elapsed:.1}s] {line}", line = line.trim());
        }
        if !seek_sent && frames >= 40 && elapsed > 1.5 {
            // Seek to a time inside the currently buffered range.
            let snap = handle.snapshot();
            let dur = item.video_duration_ms.unwrap_or(0);
            let buffered_frac = if item.size_bytes > 0 {
                snap.downloaded as f64 / item.size_bytes as f64
            } else {
                0.0
            };
            let target = ((dur as f64) * buffered_frac * 0.4) as u64;
            let target = target.max(2_000).min(dur.saturating_sub(2_000));
            println!(
                "[test {elapsed:.1}s] seeking to {target}ms (buffered {}MB / {}MB, ~{:.1}% of timeline)",
                snap.downloaded / 1_000_000,
                snap.total / 1_000_000,
                buffered_frac * 100.0
            );
            let cmd = format!("{{\"cmd\":\"seek\",\"position_ms\":{target}}}\n");
            stdin.write_all(cmd.as_bytes())?;
            stdin.flush()?;
            seek_sent = true;
        }
        if elapsed > 14.0 {
            println!("[test] time limit reached");
            break;
        }
    }
    let _ = stdin.write_all(b"{\"cmd\":\"quit\"}\n");
    let _ = child.kill();
    let _ = child.wait();
    handle.fail("test done");
    let _ = writer.join();
    drop(server);
    println!("done: frames={frames} last_pos={last_pos}ms");
    Ok(())
}
