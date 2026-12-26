use lv_platform::ipc::VideoEvent;
use std::io::{self, Write};

fn emit(event: &VideoEvent) {
    if let Ok(line) = serde_json::to_string(event) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

#[cfg(windows)]
mod win_mf;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut path: Option<String> = None;
    let mut max_w: u32 = 1600;
    let mut max_h: u32 = 900;
    let mut start_ms: u64 = 0;
    let mut gpu = true;
    let mut ffmpeg: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--max-w" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    max_w = v.clamp(160, 3840);
                }
            }
            "--max-h" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    max_h = v.clamp(120, 2160);
                }
            }
            "--start-ms" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u64>().ok()) {
                    start_ms = v;
                }
            }
            "--gpu" => {
                gpu = args
                    .next()
                    .map(|s| !s.eq_ignore_ascii_case("off") && s != "0")
                    .unwrap_or(true);
            }
            "--ffmpeg" => {
                ffmpeg = args.next();
            }
            _ if path.is_none() => {
                path = Some(arg);
            }
            _ => {}
        }
    }

    let Some(path) = path else {
        emit(&VideoEvent::Error {
            message: "usage: lv-video <media-path> [--max-w N] [--max-h N]".to_string(),
        });
        std::process::exit(1);
    };

    #[cfg(windows)]
    {
        if let Err(err) = win_mf::run_player(&path, max_w, max_h, start_ms, gpu, ffmpeg, emit) {
            emit(&VideoEvent::Error {
                message: format!("{err:#}"),
            });
            std::process::exit(2);
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (path, max_w, max_h, start_ms, gpu, ffmpeg);
        emit(&VideoEvent::Error {
            message: "lv-video Media Foundation backend is only supported on Windows".to_string(),
        });
        std::process::exit(2);
    }
}
