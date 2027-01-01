use lv_platform::ShmFrameReader;
use lv_platform::ipc::{MAX_FRAME_HEIGHT, MAX_FRAME_WIDTH, VideoCommand, VideoEvent};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug)]
pub enum VideoMessage {
    Ready {
        width: u32,
        height: u32,
        duration_ms: u64,
    },
    Frame {
        width: u32,
        height: u32,
        position_ms: u64,
        bgra: Vec<u8>,
    },
    State {
        playing: bool,
        position_ms: u64,
    },
    Seeked {
        position_ms: u64,
    },
    Ended,
    Error(String),
}

pub struct VideoSession {
    child: Arc<Mutex<Option<Child>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pub rx: async_channel::Receiver<VideoMessage>,
}

/// Locate the helper only next to the main executable. Never fall back to
/// PATH/cwd lookup, which could launch an attacker-controlled `lv-video`.
fn find_lv_video_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let sibling = if cfg!(windows) {
        dir.join("lv-video.exe")
    } else {
        dir.join("lv-video")
    };
    sibling.is_file().then_some(sibling)
}

impl VideoSession {
    pub fn spawn(
        media_path: &Path,
        max_w: u32,
        max_h: u32,
        gpu: bool,
        ffmpeg: Option<&Path>,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(
            media_path.to_string_lossy().as_ref(),
            max_w,
            max_h,
            0,
            gpu,
            ffmpeg,
        )
    }

    /// Like [`VideoSession::spawn`], starting playback at `start_ms`.
    #[allow(dead_code)]
    pub fn spawn_path_at(
        media_path: &Path,
        max_w: u32,
        max_h: u32,
        start_ms: u64,
        gpu: bool,
        ffmpeg: Option<&Path>,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(
            media_path.to_string_lossy().as_ref(),
            max_w,
            max_h,
            start_ms,
            gpu,
            ffmpeg,
        )
    }

    /// Spawn lv-video with a URL (e.g. the localhost stream proxy) as the media source.
    pub fn spawn_url(
        url: &str,
        max_w: u32,
        max_h: u32,
        gpu: bool,
        ffmpeg: Option<&Path>,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(url, max_w, max_h, 0, gpu, ffmpeg)
    }

    /// Like [`VideoSession::spawn_url`], starting playback at `start_ms`.
    /// Used when switching video quality mid-playback.
    pub fn spawn_url_at(
        url: &str,
        max_w: u32,
        max_h: u32,
        start_ms: u64,
        gpu: bool,
        ffmpeg: Option<&Path>,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(url, max_w, max_h, start_ms, gpu, ffmpeg)
    }

    fn spawn_inner(
        media_arg: &str,
        max_w: u32,
        max_h: u32,
        start_ms: u64,
        gpu: bool,
        ffmpeg: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let exe_name = if cfg!(windows) {
            "lv-video.exe"
        } else {
            "lv-video"
        };
        let exe = find_lv_video_exe().ok_or_else(|| {
            anyhow::anyhow!(
                "missing helper {exe_name} next to the application executable (build with `cargo build -p lv-video`)"
            )
        })?;
        let mut cmd = Command::new(&exe);
        cmd.arg(media_arg)
            .arg("--max-w")
            .arg(max_w.clamp(320, MAX_FRAME_WIDTH).to_string())
            .arg("--max-h")
            .arg(max_h.clamp(240, MAX_FRAME_HEIGHT).to_string());
        if start_ms > 0 {
            cmd.arg("--start-ms").arg(start_ms.to_string());
        }
        cmd.arg("--gpu").arg(if gpu { "on" } else { "off" });
        if let Some(ffmpeg) = ffmpeg {
            cmd.arg("--ffmpeg").arg(ffmpeg);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to launch {} (build with `cargo build -p lv-video`): {e}",
                    exe.display()
                )
            })?;

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("lv-video stdout pipe unavailable"))?;

        let (tx, rx) = async_channel::bounded::<VideoMessage>(4);
        let rx_drain = rx.clone();

        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            let mut shm: Option<ShmFrameReader> = None;
            let mut terminal_error = false;

            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                let Ok(event) = serde_json::from_str::<VideoEvent>(&line) else {
                    continue;
                };
                match event {
                    VideoEvent::Ready {
                        width,
                        height,
                        duration_ms,
                        shm_name,
                    } => {
                        match ShmFrameReader::open(&shm_name) {
                            Ok(r) => shm = Some(r),
                            Err(err) => {
                                let _ = tx.send_blocking(VideoMessage::Error(format!(
                                    "failed to open video frame buffer: {err}"
                                )));
                                terminal_error = true;
                                break;
                            }
                        }
                        let _ = tx.send_blocking(VideoMessage::Ready {
                            width,
                            height,
                            duration_ms,
                        });
                    }
                    VideoEvent::Frame {
                        width,
                        height,
                        position_ms,
                        seq,
                    } => {
                        if let Some(ref r) = shm
                            && let Ok(frame) = r.read_frame(width, height, seq)
                        {
                            // Keep the latest frame when the UI falls behind:
                            // drop the oldest queued frame instead of the newest.
                            // Control events are never dropped.
                            let mut msg = VideoMessage::Frame {
                                width: frame.width,
                                height: frame.height,
                                position_ms,
                                bgra: frame.bgra,
                            };
                            let mut held = Vec::new();
                            loop {
                                match tx.try_send(msg) {
                                    Ok(()) => break,
                                    Err(async_channel::TrySendError::Full(returned)) => {
                                        msg = returned;
                                        match rx_drain.try_recv() {
                                            Ok(VideoMessage::Frame { .. }) => {}
                                            Ok(other) => held.push(other),
                                            Err(_) => {}
                                        }
                                    }
                                    Err(_) => {
                                        held.clear();
                                        break;
                                    }
                                }
                            }
                            for m in held {
                                let _ = tx.send_blocking(m);
                            }
                        }
                    }
                    VideoEvent::State {
                        playing,
                        position_ms,
                    } => {
                        // Playback-state updates must never be dropped when
                        // frames are queued; the UI relies on them for the
                        // pause/play indicator and status bar.
                        let _ = tx.send_blocking(VideoMessage::State {
                            playing,
                            position_ms,
                        });
                    }
                    VideoEvent::Seeked { position_ms } => {
                        let _ = tx.send_blocking(VideoMessage::Seeked { position_ms });
                    }
                    VideoEvent::Ended => {
                        // The player stays alive at the end so Replay/Stop can
                        // reuse the same session; keep reading its events.
                        let _ = tx.send_blocking(VideoMessage::Ended);
                    }
                    VideoEvent::Error { message } => {
                        let _ = tx.send_blocking(VideoMessage::Error(message));
                        terminal_error = true;
                        break;
                    }
                }
            }
            if !terminal_error {
                // The helper exited without reporting an error (crash / killed
                // process). Tell the UI so it does not stay in "Playing".
                let _ = tx.send_blocking(VideoMessage::Error(
                    "video player stopped unexpectedly".to_string(),
                ));
            }
        });

        Ok(Self {
            child: Arc::new(Mutex::new(Some(child))),
            stdin: Arc::new(Mutex::new(stdin)),
            rx,
        })
    }

    pub fn send(&self, cmd: VideoCommand) {
        if let Ok(mut guard) = self.stdin.lock()
            && let Some(stdin) = guard.as_mut()
            && let Ok(line) = serde_json::to_string(&cmd)
        {
            let _ = writeln!(stdin, "{line}");
            let _ = stdin.flush();
        }
    }

    pub fn stop(&self) {
        self.send(VideoCommand::Quit);
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        self.stop();
    }
}
