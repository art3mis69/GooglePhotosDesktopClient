//! Local HTTP proxy that makes Google Photos mobile videos streamable.
//!
//! Two modes are supported, both exposing a seekable
//! `http://127.0.0.1:PORT/v/{random-token}.mp4` URL served from a growing
//! temporary file. The random path token and loopback Host-header check keep
//! other local processes and web pages from reading the stream:
//!
//! 1. [`StreamProxy::start`] — one sequential authenticated GET of a prepared
//!    download URL. The prepared URL ignores `Range`, so playback can only
//!    begin once the tail of the file (the MP4 `moov` atom) has been fetched.
//!
//! 2. [`StreamProxy::start_dash`] — true streaming. The DASH manifest
//!    (`=mm,dash-vm`) lists separate audio and video representations, each a
//!    sequence of byte ranges on a public `googlevideo.com` URL. We fetch the
//!    init segments, merge them into one fragmented-MP4 header (track 1 =
//!    video, track 2 = audio) and then download the media fragments in order
//!    with a small prefetch window, appending each fragment to the temp file
//!    as it arrives. Because `moov` is at the very front, the player opens
//!    immediately and starts decoding while the rest is still downloading;
//!    seeks inside the downloaded window are instant and forward seeks simply
//!    wait for the download to reach that offset.

use crate::HttpSource;
use anyhow::{Context, Result, bail};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const PROXY_USER_AGENT: &str = "com.google.android.apps.photos/49029607 (Linux; U; Android 9; en_US; Pixel XL; Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)";
const SEGMENT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
const CHUNK_SIZE: usize = 64 * 1024;
/// Number of DASH fragments fetched concurrently ahead of the writer.
const DASH_PREFETCH: usize = 4;
/// Parallel requests used to discover segment sizes of non-range renditions.
const SQ_PROBE_WORKERS: usize = 6;
/// Maximum size of one single-file segment that a probe may buffer in memory.
const SQ_PROBE_MAX_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum total size of probe bodies cached for one DASH playback session.
const SQ_CACHE_MAX_BYTES: usize = 192 * 1024 * 1024;

type SqBodyCache = Mutex<(std::collections::HashMap<String, bytes::Bytes>, usize)>;

#[derive(Default)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
    finished: bool,
    error: Option<String>,
    // DASH mode: byte range of each planned chunk in the assembled file and
    // whether that chunk has been written. Empty for single-URL downloads,
    // which are tracked by the contiguous `downloaded` counter instead.
    bounds: Vec<(u64, u64)>,
    ready: Vec<bool>,
    init_len: u64,
}

impl Progress {
    /// True when every byte in `[start, end)` is present in the temp file.
    fn window_ready(&self, start: u64, end: u64) -> bool {
        if self.bounds.is_empty() {
            return self.downloaded >= end;
        }
        let total = self.total.unwrap_or(u64::MAX);
        if start >= total {
            return true;
        }
        let end = end.min(total);
        let s = start.max(self.init_len);
        if s >= end {
            return true;
        }
        let mut i = self.bounds.partition_point(|&(_, e)| e <= s);
        while i < self.bounds.len() && self.bounds[i].0 < end {
            if !self.ready[i] {
                return false;
            }
            i += 1;
        }
        true
    }
}

struct Shared {
    progress: Mutex<Progress>,
    cond: Condvar,
    stop: AtomicBool,
    connections: AtomicUsize,
}

/// A running local streaming proxy. Drop it to stop the download and remove the
/// temporary file.
pub struct StreamProxy {
    shared: Arc<Shared>,
    port: u16,
    url_path: String,
    temp_path: PathBuf,
    listener_thread: Option<JoinHandle<()>>,
    download_thread: Option<JoinHandle<()>>,
    /// Resolution of the video rendition being served (DASH mode only).
    video_width: u32,
    video_height: u32,
}

/// One selectable video rendition in a Google Photos DASH manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashVideoVariant {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub bandwidth: u64,
}

/// List the selectable video renditions of a DASH manifest, highest
/// resolution first. Duplicate resolutions (same height + bitrate) are removed.
pub fn dash_video_variants(manifest: &str) -> Result<Vec<DashVideoVariant>> {
    let mpd = DashManifest::parse(manifest)?;
    let mut out: Vec<DashVideoVariant> = mpd
        .usable_video_reps()
        .map(|r| DashVideoVariant {
            id: r.id.clone(),
            width: r.width,
            height: r.height,
            bandwidth: r.bandwidth,
        })
        .collect();
    out.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.bandwidth.cmp(&a.bandwidth))
    });
    out.dedup_by(|a, b| a.height == b.height && a.bandwidth == b.bandwidth);
    Ok(out)
}

/// Height that [`StreamProxy::start_dash`] would pick for `target_height`
/// (pass 0 for "auto"). Returns `None` if the manifest has no video rendition.
pub fn pick_video_height(manifest: &str, target_height: u32) -> Option<u32> {
    let mpd = DashManifest::parse(manifest).ok()?;
    mpd.pick_video(target_height).map(|r| r.height)
}

/// Safety multiplier applied to measured download speed when translating it
/// into a rendition choice. Google's declared DASH `bandwidth` is roughly a
/// peak figure (~3-4× the average bitrate actually served), so a rendition
/// fits when its declared bandwidth is within `measured * headroom`.
pub const AUTO_SPEED_HEADROOM: f64 = 2.5;

/// Pick the video height for Auto quality from a measured download speed
/// (`None` falls back to `fallback_target`).
pub fn auto_pick_height(
    variants: &[DashVideoVariant],
    measured_mbps: Option<f64>,
    fallback_target: u32,
) -> u32 {
    if variants.is_empty() {
        return fallback_target;
    }
    if let Some(mbps) = measured_mbps.filter(|m| m.is_finite() && *m > 0.0) {
        let budget = mbps * AUTO_SPEED_HEADROOM;
        if let Some(best) = variants
            .iter()
            .filter(|v| (v.bandwidth as f64 / 1_000_000.0) <= budget)
            .max_by_key(|v| (v.height, v.bandwidth))
        {
            return best.height;
        }
        // Even the lightest rendition exceeds the budget: use the lowest.
        return variants
            .iter()
            .map(|v| v.height)
            .min()
            .unwrap_or(fallback_target);
    }
    fallback_target
}

/// Estimate download throughput (megabits/sec) by reading up to 512 KB from
/// the first segment of the manifest's preferred video rendition.
pub fn measure_network_mbps(manifest: &str) -> Option<f64> {
    let mpd = DashManifest::parse(manifest).ok()?;
    let rep = mpd.pick_video(0)?;
    let client = reqwest::blocking::Client::builder()
        .user_agent(SEGMENT_USER_AGENT)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .redirect(crate::google_https_redirect_policy())
        .build()
        .ok()?;
    // Read across several segments: a single segment can be as small as a few
    // dozen KB (e.g. the first segment of a long video), which used to make
    // the estimate wildly low and pick a slow low-resolution rendition.
    const SPEED_TEST_BYTES: usize = 768 * 1024;
    let t0 = std::time::Instant::now();
    let mut read_total = 0usize;
    // Prefer the largest of the first few segments so one transfer dominates
    // instead of paying per-request latency across many tiny ones.
    let mut order: Vec<usize> = (0..rep.seg_urls.len().min(24)).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(rep.seg_lens.get(i).copied().unwrap_or(0)));
    for i in order {
        let url = &rep.seg_urls[i];
        if crate::validate_google_url(url).is_err() {
            break;
        }
        let Ok(resp) = client.get(url).send() else {
            break;
        };
        if !resp.status().is_success() {
            break;
        }
        let remaining = SPEED_TEST_BYTES.saturating_sub(read_total);
        if remaining == 0 {
            break;
        }
        let mut body = Vec::with_capacity(remaining.min(256 * 1024));
        if resp.take(remaining as u64).read_to_end(&mut body).is_err() {
            break;
        }
        read_total += body.len();
        if read_total >= SPEED_TEST_BYTES || t0.elapsed() > Duration::from_secs(8) {
            break;
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    if read_total < 32 * 1024 || elapsed <= 0.0 {
        return None;
    }
    // Discount a small constant for TLS/request setup so fast connections are
    // not underestimated too badly.
    let transfer_time = (elapsed - 0.05).max(0.02);
    let mbps = (read_total as f64 * 8.0 / transfer_time) / 1_000_000.0;
    if mbps.is_finite() && mbps > 0.0 {
        Some(mbps)
    } else {
        None
    }
}

impl StreamProxy {
    /// Start downloading `source` sequentially in the background and serve it
    /// on a random localhost port.
    pub fn start(source: HttpSource) -> Result<Self> {
        Self::start_in(source, None)
    }

    /// Like [`StreamProxy::start`], but creates the temp file in `temp_dir`
    /// (defaults to the system temp directory when `None`).
    pub fn start_in(source: HttpSource, temp_dir: Option<&Path>) -> Result<Self> {
        crate::validate_google_url(&source.url).context("refusing untrusted stream source URL")?;
        let (shared, temp_path) = setup_shared(temp_dir)?;
        let mut guard = StartupTempGuard::new(temp_path.clone());
        let dl_shared = Arc::clone(&shared);
        let dl_path = temp_path.clone();
        let download_thread = thread::Builder::new()
            .name("lv-stream-dl".into())
            .spawn(move || {
                let result = download_impl(&dl_shared, &dl_path, &source);
                finish_download(&dl_shared, result);
            })
            .context("failed to spawn stream downloader")?;
        let proxy = Self::finish_setup(shared, temp_path, download_thread, 0, 0)?;
        guard.disarm();
        Ok(proxy)
    }

    /// Start a DASH streaming session from a manifest returned by
    /// `get_dash_manifest`. `target_height` selects the video quality
    /// (e.g. 720 or 1080; 0 picks the auto default). Both byte-range
    /// (`range/A-B`) and single-file (`sq/N/dur/X`) renditions are supported.
    pub fn start_dash(manifest: &str, target_height: u32) -> Result<Self> {
        Self::start_dash_in(manifest, target_height, None)
    }

    /// Like [`StreamProxy::start_dash`], but creates the temp file in
    /// `temp_dir` (defaults to the system temp directory when `None`).
    pub fn start_dash_in(
        manifest: &str,
        target_height: u32,
        temp_dir: Option<&Path>,
    ) -> Result<Self> {
        let debug = std::env::var_os("LV_STREAM_DEBUG").is_some();
        let mpd = DashManifest::parse(manifest)?;
        let video = mpd
            .pick_video(target_height)
            .context("DASH manifest has no streamable video representation")?;
        let audio = mpd.pick_audio();

        if debug {
            eprintln!(
                "[dash] video rep {} ({}x{}, {} bps, {}), audio rep {:?}",
                video.id,
                video.width,
                video.height,
                video.bandwidth,
                if video.range_addressed { "range" } else { "sq" },
                audio.as_ref().map(|a| a.id.as_str())
            );
        }

        let client = segment_client()?;
        // Probe bodies are owned by this playback session, so a failed start
        // or closed proxy releases them immediately instead of retaining a
        // process-wide cache.
        let sq_cache: Arc<SqBodyCache> =
            Arc::new(Mutex::new((std::collections::HashMap::new(), 0)));
        // Resolve segment sizes first (non-range "sq" renditions need a probe).
        let video_lens = resolve_seg_lens(&client, video, &sq_cache)?;
        let audio_lens = match audio {
            Some(a) => Some(resolve_seg_lens(&client, a, &sq_cache)?),
            None => None,
        };

        let video_init = fetch_bytes(&client, &video.init_url, 3)
            .with_context(|| "failed to fetch video init segment")?;
        let audio_init = match &audio {
            Some(a) => Some(
                fetch_bytes(&client, &a.init_url, 3)
                    .with_context(|| "failed to fetch audio init segment")?,
            ),
            None => None,
        };
        let init = combine_init(&video_init, audio_init.as_deref(), mpd.duration_ms)?;

        let chunks = build_chunk_plan(video, &video_lens, audio, audio_lens.as_deref())?;
        if chunks.is_empty() {
            bail!("DASH manifest contains no segments");
        }
        let total = chunks
            .iter()
            .try_fold(init.len() as u64, |acc, c| acc.checked_add(c.expected_len))
            .ok_or_else(|| anyhow::anyhow!("DASH stream size overflow"))?;
        if total > 100 * 1024 * 1024 * 1024 {
            bail!("DASH stream is unreasonably large");
        }

        // Byte range of every chunk in the assembled file.
        let mut bounds = Vec::with_capacity(chunks.len());
        let mut off = init.len() as u64;
        for c in &chunks {
            let end = off
                .checked_add(c.expected_len)
                .ok_or_else(|| anyhow::anyhow!("DASH chunk offset overflow"))?;
            bounds.push((off, end));
            off = end;
        }

        let (shared, temp_path) = setup_shared(temp_dir)?;
        let mut guard = StartupTempGuard::new(temp_path.clone());
        {
            let mut f = OpenOptions::new().write(true).open(&temp_path)?;
            // Mark the preallocated file sparse before writing. Without this,
            // writing the prefetched tail chunk at the end of the file makes
            // NTFS zero-fill every byte in between (several seconds on
            // multi-GB DASH streams, stalling startup).
            let _ = mark_file_sparse(&f);
            f.set_len(total)?;
            f.write_all(&init)?;
            let mut p = shared.progress.lock().unwrap();
            p.downloaded = init.len() as u64;
            p.total = Some(total);
            p.init_len = init.len() as u64;
            p.ready = vec![false; chunks.len()];
            p.bounds = bounds.clone();
        }
        let dl_shared = Arc::clone(&shared);
        let dl_path = temp_path.clone();
        let dl_cache = Arc::clone(&sq_cache);
        let download_thread = thread::Builder::new()
            .name("lv-dash-dl".into())
            .spawn(move || {
                let result = dash_download_loop(&dl_shared, &dl_path, &chunks, &bounds, dl_cache);
                finish_download(&dl_shared, result);
            })
            .context("failed to spawn DASH downloader")?;
        let proxy = Self::finish_setup(
            shared,
            temp_path,
            download_thread,
            video.width,
            video.height,
        )?;
        guard.disarm();
        Ok(proxy)
    }

    fn finish_setup(
        shared: Arc<Shared>,
        temp_path: PathBuf,
        download_thread: JoinHandle<()>,
        video_width: u32,
        video_height: u32,
    ) -> Result<Self> {
        let prepared = (|| -> Result<(TcpListener, u16, String)> {
            let listener =
                TcpListener::bind(("127.0.0.1", 0)).context("failed to bind stream proxy")?;
            let port = listener.local_addr()?.port();
            listener
                .set_nonblocking(true)
                .context("failed to configure stream proxy listener")?;
            let url_path = format!("/v/{}.mp4", crate::random_token(16)?);
            Ok((listener, port, url_path))
        })();
        let (listener, port, url_path) = match prepared {
            Ok(v) => v,
            Err(e) => {
                shared.stop.store(true, Ordering::SeqCst);
                shared.cond.notify_all();
                let _ = download_thread.join();
                return Err(e);
            }
        };
        let acc_shared = Arc::clone(&shared);
        let acc_path = temp_path.clone();
        let expected_path: Arc<str> = Arc::from(url_path.as_str());
        let spawned = thread::Builder::new()
            .name("lv-stream-http".into())
            .spawn(move || accept_loop(listener, acc_shared, acc_path, expected_path, port));
        let listener_thread = match spawned {
            Ok(t) => t,
            Err(e) => {
                shared.stop.store(true, Ordering::SeqCst);
                shared.cond.notify_all();
                let _ = download_thread.join();
                return Err(e).context("failed to spawn stream proxy listener");
            }
        };
        Ok(Self {
            shared,
            port,
            url_path,
            temp_path,
            listener_thread: Some(listener_thread),
            download_thread: Some(download_thread),
            video_width,
            video_height,
        })
    }

    /// Local URL to hand to the video player.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}{}", self.port, self.url_path)
    }

    /// Resolution of the video rendition being served (DASH mode only; 0x0
    /// for plain sequential proxies).
    pub fn video_quality(&self) -> (u32, u32) {
        (self.video_width, self.video_height)
    }

    /// Bytes written to the temp file so far.
    pub fn downloaded_bytes(&self) -> u64 {
        self.shared.progress.lock().unwrap().downloaded
    }

    /// Total size of the assembled stream, if known.
    pub fn total_bytes(&self) -> Option<u64> {
        self.shared.progress.lock().unwrap().total
    }

    /// Path of the temporary file backing the stream.
    pub fn temp_path(&self) -> &std::path::Path {
        &self.temp_path
    }

    /// True once the download completed.
    pub fn is_complete(&self) -> bool {
        self.shared.progress.lock().unwrap().finished
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        {
            let mut p = self.shared.progress.lock().unwrap();
            p.finished = true;
            p.error.get_or_insert_with(|| "stream stopped".into());
        }
        self.shared.cond.notify_all();
        // Never block the UI thread joining network workers; clean up in the
        // background. Startup stale-temp cleanup is a fallback if the process
        // exits before the cleanup thread finishes.
        let listener = self.listener_thread.take();
        let downloader = self.download_thread.take();
        let path = self.temp_path.clone();
        let fallback_path = self.temp_path.clone();
        let cleanup_shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("lv-stream-cleanup".into())
            .spawn(move || {
                if let Some(t) = listener {
                    let _ = t.join();
                }
                if let Some(t) = downloader {
                    let _ = t.join();
                }
                // Socket writes can block for up to 30s; wait long enough for
                // handlers to observe `stop` and release the temp file handle.
                wait_for_connections(&cleanup_shared, Duration::from_secs(35));
                remove_temp_with_retry(&path);
            });
        if spawned.is_err() {
            remove_temp_with_retry(&fallback_path);
        }
    }
}

/// Wait briefly for in-flight local HTTP handlers to release the temp file
/// before trying to delete it. Handlers observe `stop` and exit promptly.
fn wait_for_connections(shared: &Shared, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while shared.connections.load(Ordering::SeqCst) != 0 {
        if std::time::Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Delete a temp file, retrying briefly if another handle is still closing.
fn remove_temp_with_retry(path: &Path) {
    for attempt in 0..5 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 4 => thread::sleep(Duration::from_millis(40)),
            Err(_) => return,
        }
    }
}

impl Drop for StreamProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct StartupTempGuard {
    path: PathBuf,
    armed: bool,
}

impl StartupTempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartupTempGuard {
    fn drop(&mut self) {
        if self.armed {
            remove_temp_with_retry(&self.path);
        }
    }
}

fn setup_shared(temp_dir: Option<&Path>) -> Result<(Arc<Shared>, PathBuf)> {
    let id = std::process::id();
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = match temp_dir {
        Some(dir) => {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create temp directory {}", dir.display()))?;
            dir.to_path_buf()
        }
        None => std::env::temp_dir(),
    };
    // Create the temp file with O_EXCL and owner-only permissions on Unix so a
    // local attacker cannot pre-create a symlink or read the private stream.
    let (temp_path, _file) = (0..16)
        .find_map(|_| {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let token = crate::random_token(8).ok()?;
            let path = dir.join(format!("lv_stream_{id}_{n}_{token}.mp4"));
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(f) => Some(Ok((path, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => {
                    Some(Err(e).with_context(|| format!("failed to create {}", path.display())))
                }
            }
        })
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("failed to create unique temp stream file"))?;
    let shared = Arc::new(Shared {
        progress: Mutex::new(Progress::default()),
        cond: Condvar::new(),
        stop: AtomicBool::new(false),
        connections: AtomicUsize::new(0),
    });
    Ok((shared, temp_path))
}

fn finish_download(shared: &Shared, result: Result<()>) {
    let mut p = shared.progress.lock().unwrap();
    match result {
        Ok(()) => {
            p.finished = true;
        }
        Err(e) => {
            if !shared.stop.load(Ordering::SeqCst) {
                lv_log::error("stream", &format!("download error: {e:#}"));
                if std::env::var_os("LV_STREAM_DEBUG").is_some() {
                    eprintln!("[stream] download error: {e:#}");
                }
                p.error = Some(format!("{e:#}"));
            }
            p.finished = true;
        }
    }
    drop(p);
    shared.cond.notify_all();
}

// ---------------------------------------------------------------------------
// Sequential single-URL downloader
// ---------------------------------------------------------------------------

fn download_impl(shared: &Shared, path: &std::path::Path, source: &HttpSource) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(PROXY_USER_AGENT)
        .http_status_as_error(false)
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_per_write(Some(Duration::from_secs(30)))
        .build()
        .into();
    let resp = crate::get_url_with_redirects(&agent, &source.url, &source.headers, true)
        .context("stream download request failed")?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("stream download failed: HTTP {status}");
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    {
        let mut p = shared.progress.lock().unwrap();
        p.total = total;
    }
    shared.cond.notify_all();

    let mut reader = resp.into_body().into_reader();
    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let n = reader.read(&mut buf).context("stream read failed")?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .context("stream temp write failed")?;
        {
            let mut p = shared.progress.lock().unwrap();
            p.downloaded += n as u64;
        }
        shared.cond.notify_all();
    }
    let _ = file.flush();
    if let Some(expected) = total {
        let actual = shared.progress.lock().unwrap().downloaded;
        if actual != expected {
            bail!("stream download ended early ({actual} of {expected} bytes)");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DASH manifest parsing + fragment planning
// ---------------------------------------------------------------------------

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimelineEntry {
    start: u64,
    dur: u64,
}

#[derive(Debug, Clone)]
struct DashRep {
    id: String,
    mime: String,
    width: u32,
    height: u32,
    bandwidth: u64,
    init_url: String,
    /// Segment URLs (absolute), in order. Either byte-range URLs
    /// (`base + range/A-B`) or single-file segment URLs
    /// (`base + sq/N/dur/D`).
    seg_urls: Vec<String>,
    /// Known byte length of each segment for range-addressed renditions;
    /// zero for non-range renditions (resolved via probing at start).
    seg_lens: Vec<u64>,
    /// True when every segment is a `range/A-B` byte range.
    range_addressed: bool,
    timeline: Vec<TimelineEntry>,
}

impl DashRep {
    fn is_video(&self) -> bool {
        self.mime.starts_with("video/")
    }

    fn is_audio(&self) -> bool {
        self.mime.starts_with("audio/")
    }

    fn is_streamable(&self) -> bool {
        !self.seg_urls.is_empty() && !self.init_url.is_empty()
    }
}

#[derive(Debug, Clone)]
struct DashManifest {
    reps: Vec<DashRep>,
    /// `MPD@mediaPresentationDuration` in milliseconds (used to fill in
    /// `mvhd.duration` when a rendition's init segment carries zero).
    duration_ms: Option<u64>,
}

/// Parse an ISO-8601 media duration like `PT619.910S` or `PT1H2M3.5S` into ms.
fn parse_iso8601_duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let rest = s.strip_prefix("PT").or_else(|| s.strip_prefix("pt"))?;
    let mut total_ms = 0f64;
    let mut num = String::new();
    let mut any = false;
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else {
            if num.is_empty() {
                continue;
            }
            let value: f64 = num.parse().ok()?;
            num.clear();
            any = true;
            match ch {
                'H' | 'h' => total_ms += value * 3_600_000.0,
                'M' | 'm' => total_ms += value * 60_000.0,
                'S' | 's' => total_ms += value * 1_000.0,
                _ => return None,
            }
        }
    }
    if !any || !total_ms.is_finite() || total_ms <= 0.0 {
        return None;
    }
    Some(total_ms.round() as u64)
}

/// Parse the `dur` (in seconds, e.g. `5.005`) embedded in a single-file
/// segment path like `sq/1/dur/5.005` and return it in milliseconds.
fn sq_segment_dur_ms(media: &str) -> Option<u64> {
    // Only `.../sq/<n>/dur/<seconds>` URLs carry a segment duration. The
    // BaseURL query string itself contains `/dur/<total>` (the whole video's
    // duration), so search for the `sq/` segment path first — otherwise every
    // range-addressed segment looked like a ~312 s segment.
    let rest = if let Some(r) = media.strip_prefix("sq/") {
        r
    } else {
        let idx = media.rfind("/sq/")?;
        &media[idx + 4..]
    };
    let (seq, after_seq) = rest.split_once('/')?;
    if seq.is_empty() || !seq.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let rest = after_seq.strip_prefix("dur/")?;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let secs: f64 = rest[..end].parse().ok()?;
    if secs.is_finite() && secs > 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
}

/// Build a timeline for single-file ("sq") renditions: their SegmentList has
/// no SegmentTimeline, but each segment URL carries its own duration.
fn synth_timeline(seg_urls: &[String]) -> Vec<TimelineEntry> {
    let build = || -> Option<Vec<TimelineEntry>> {
        let mut out = Vec::with_capacity(seg_urls.len());
        let mut start = 0u64;
        for url in seg_urls {
            let dur = sq_segment_dur_ms(url)?;
            out.push(TimelineEntry { start, dur });
            start = start.saturating_add(dur);
        }
        Some(out)
    };
    build().unwrap_or_default()
}

/// Parse a `<SegmentTimeline>` into millisecond start/duration entries
/// (normalised from the timeline's timescale so video and audio timelines can
/// be compared directly).
fn parse_timeline(block: &str, timescale: u64, max_entries: usize) -> Vec<TimelineEntry> {
    let ts = timescale.max(1);
    let mut out = Vec::new();
    let mut prev_end = 0u64;
    let mut rest = block;
    while let Some(pos) = rest.find("<S ") {
        rest = &rest[pos + 3..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        let d: u64 = attr(tag, "d").and_then(|v| v.parse().ok()).unwrap_or(0);
        let r: u64 = attr(tag, "r").and_then(|v| v.parse().ok()).unwrap_or(0);
        let t: Option<u64> = attr(tag, "t").and_then(|v| v.parse().ok());
        let start = t.unwrap_or(prev_end);
        if d == 0 {
            continue;
        }
        let repeat = r
            .min(max_entries.saturating_sub(1) as u64)
            .saturating_add(1);
        let dur = d.saturating_mul(1000) / ts;
        for k in 0..repeat {
            let off = k.saturating_mul(d);
            out.push(TimelineEntry {
                start: start.saturating_add(off).saturating_mul(1000) / ts,
                dur,
            });
            if out.len() >= max_entries {
                break;
            }
        }
        prev_end = start.saturating_add(repeat.saturating_mul(d));
    }
    out
}

fn range_len(rel: &str) -> Option<u64> {
    let spec = rel.strip_prefix("range/")?;
    let (a, b) = spec.split_once('-')?;
    let start: u64 = a.parse().ok()?;
    let end: u64 = b.parse().ok()?;
    if end < start {
        return None;
    }
    end.checked_sub(start)?.checked_add(1)
}

impl DashManifest {
    fn parse(xml: &str) -> Result<Self> {
        let mut reps = Vec::new();
        let duration_ms = xml
            .find("<MPD")
            .and_then(|p| {
                let tag = &xml[p..];
                let end = tag.find('>').unwrap_or(tag.len());
                attr(&tag[..end], "mediaPresentationDuration").map(str::to_string)
            })
            .and_then(|d| parse_iso8601_duration_ms(&d));
        let mut rest = xml;
        while let Some(pos) = rest.find("<AdaptationSet") {
            let after = &rest[pos + "<AdaptationSet".len()..];
            let tag_end = after.find('>').unwrap_or(after.len());
            let aset_tag = &after[..tag_end];
            let mime = attr(aset_tag, "mimeType").unwrap_or("").to_string();
            // The adaptation-set body ends at </AdaptationSet>.
            let after_tag = &after[tag_end..];
            let body = after_tag
                .split("</AdaptationSet>")
                .next()
                .unwrap_or(after_tag);
            // Google's DASH manifests put a shared <SegmentList> (with the
            // <SegmentTimeline>) on the <AdaptationSet>, before the
            // <Representation> elements; representations only carry their
            // BaseURL, Initialization and SegmentURLs.
            let aset_header = body.split("<Representation").next().unwrap_or("");
            let shared_timeline: Option<(String, u64)> =
                aset_header.split("<SegmentList").nth(1).and_then(|s| {
                    let tag_end = s.find('>')?;
                    let timescale: u64 = attr(&s[..tag_end], "timescale")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1000);
                    let list_body = &s[tag_end + 1..];
                    let list_body = list_body
                        .split("</SegmentList>")
                        .next()
                        .unwrap_or(list_body);
                    let tl = list_body.split("<SegmentTimeline>").nth(1)?;
                    let tl = tl.split("</SegmentTimeline>").next().unwrap_or(tl);
                    Some((tl.to_string(), timescale))
                });
            let mut rep_rest = body;
            while let Some(rp) = rep_rest.find("<Representation") {
                let r_after = &rep_rest[rp + "<Representation".len()..];
                let r_tag_end = r_after.find('>').unwrap_or(r_after.len());
                let rep_tag = &r_after[..r_tag_end];
                let r_body_full = &r_after[r_tag_end..];
                // A representation block runs until the next <Representation or end.
                let r_body = r_body_full
                    .split("<Representation")
                    .next()
                    .unwrap_or(r_body_full);
                let id = attr(rep_tag, "id").unwrap_or("").to_string();
                let width: u32 = attr(rep_tag, "width")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let height: u32 = attr(rep_tag, "height")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let bandwidth: u64 = attr(rep_tag, "bandwidth")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let base_url = r_body
                    .split("<BaseURL>")
                    .nth(1)
                    .and_then(|s| s.split("</BaseURL>").next())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let init_rel = r_body
                    .split("<Initialization")
                    .nth(1)
                    .and_then(|s| s.split('>').next())
                    .and_then(|tag| attr(tag, "sourceURL").or_else(|| attr(tag, "initialization")))
                    .unwrap_or("")
                    .to_string();
                let timescale: u64 = r_body
                    .split("<SegmentList")
                    .nth(1)
                    .and_then(|s| s.split('>').next())
                    .and_then(|tag| attr(tag, "timescale"))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1000);
                let mut seg_urls = Vec::new();
                let mut seg_lens = Vec::new();
                let mut non_range = false;
                let mut srest = r_body;
                while let Some(sp) = srest.find("<SegmentURL") {
                    srest = &srest[sp + "<SegmentURL".len()..];
                    let send = srest.find('>').unwrap_or(srest.len());
                    let stag = &srest[..send];
                    srest = &srest[send..];
                    let media = attr(stag, "media").unwrap_or("");
                    if media.is_empty() {
                        continue;
                    }
                    seg_urls.push(format!("{base_url}{media}"));
                    match range_len(media) {
                        Some(len) => seg_lens.push(len),
                        None => {
                            non_range = true;
                            seg_lens.push(0);
                        }
                    }
                }
                let has_urls = !base_url.is_empty() && !init_rel.is_empty();
                if !has_urls {
                    seg_urls.clear();
                    seg_lens.clear();
                }
                let range_addressed = has_urls && !non_range && !seg_urls.is_empty();
                let mut timeline = if let Some(tl) = r_body.split("<SegmentTimeline>").nth(1) {
                    let tl = tl.split("</SegmentTimeline>").next().unwrap_or(tl);
                    let n = seg_urls.len().max(1);
                    parse_timeline(tl, timescale, n)
                } else {
                    Vec::new()
                };
                if timeline.is_empty()
                    && let Some((ref tl, ts)) = shared_timeline
                {
                    let n = seg_urls.len().max(1);
                    timeline = parse_timeline(tl, ts, n);
                }
                // Only single-file ("sq") renditions carry durations in their
                // segment URLs; range-addressed segments get their timing from
                // the timeline above.
                if timeline.is_empty() && !seg_urls.is_empty() && !range_addressed {
                    timeline = synth_timeline(&seg_urls);
                }
                reps.push(DashRep {
                    id,
                    mime: mime.clone(),
                    width,
                    height,
                    bandwidth,
                    init_url: if has_urls {
                        format!("{base_url}{init_rel}")
                    } else {
                        String::new()
                    },
                    seg_urls,
                    seg_lens,
                    range_addressed,
                    timeline,
                });
                rep_rest = r_body_full;
            }
            rest = after_tag;
        }
        if reps.is_empty() {
            bail!("no representations found in DASH manifest");
        }
        Ok(Self { reps, duration_ms })
    }

    fn pick_video(&self, target_height: u32) -> Option<&DashRep> {
        let target = if target_height == 0 {
            720
        } else {
            target_height
        };
        self.usable_video_reps().min_by_key(|r| {
            let h = if r.height == 0 { 1080 } else { r.height };
            let diff = (h as i64 - target as i64).unsigned_abs();
            // Prefer not exceeding the target when equally close.
            (diff, h > target)
        })
    }

    /// Video renditions that can start playing immediately: byte-range
    /// addressed ones when the manifest has any. Non-range ("sq") renditions
    /// must have every segment downloaded up front to learn the byte layout,
    /// which for a long video means downloading the whole thing before the
    /// first frame — so they are only used if nothing else exists.
    fn usable_video_reps(&self) -> impl Iterator<Item = &DashRep> {
        let any_range = self
            .reps
            .iter()
            .any(|r| r.is_video() && r.is_streamable() && r.range_addressed);
        self.reps
            .iter()
            .filter(move |r| r.is_video() && r.is_streamable() && (!any_range || r.range_addressed))
    }

    fn pick_audio(&self) -> Option<&DashRep> {
        self.reps
            .iter()
            .filter(|r| r.is_audio() && r.is_streamable())
            .min_by_key(|r| r.bandwidth)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone)]
struct Chunk {
    url: String,
    expected_len: u64,
    track: TrackKind,
    seq: u32,
}

fn build_chunk_plan(
    video: &DashRep,
    video_lens: &[u64],
    audio: Option<&DashRep>,
    audio_lens: Option<&[u64]>,
) -> Result<Vec<Chunk>> {
    let nv = video.seg_urls.len();
    if video_lens.len() != nv {
        bail!("video segment length table mismatch");
    }
    let mut chunks = Vec::new();
    let mut vseq = 0u32;
    let mut aseq = 0u32;
    let Some(audio) = audio else {
        for i in 0..nv {
            vseq += 1;
            chunks.push(Chunk {
                url: video.seg_urls[i].clone(),
                expected_len: video_lens[i],
                track: TrackKind::Video,
                seq: vseq,
            });
        }
        return Ok(chunks);
    };
    let na = audio.seg_urls.len();
    let a_lens = audio_lens.unwrap_or(&audio.seg_lens);
    if a_lens.len() != na {
        bail!("audio segment length table mismatch");
    }
    let mut next_audio = 0usize;
    for i in 0..nv {
        vseq += 1;
        chunks.push(Chunk {
            url: video.seg_urls[i].clone(),
            expected_len: video_lens[i],
            track: TrackKind::Video,
            seq: vseq,
        });
        // Append the audio fragments covering the same time span as video
        // fragment i (so audio stays only a few seconds behind video).
        let audio_until =
            if !video.timeline.is_empty() && !audio.timeline.is_empty() && i < video.timeline.len()
            {
                let v = &video.timeline[i];
                let vend = v.start + v.dur;
                // Find the first audio segment whose start >= vend.
                let mut j = next_audio;
                while j < na
                    && audio
                        .timeline
                        .get(j)
                        .map(|a| a.start < vend)
                        .unwrap_or(false)
                {
                    j += 1;
                }
                j
            } else {
                ((i + 1) * na) / nv.max(1)
            };
        while next_audio < audio_until && next_audio < na {
            aseq += 1;
            chunks.push(Chunk {
                url: audio.seg_urls[next_audio].clone(),
                expected_len: a_lens[next_audio],
                track: TrackKind::Audio,
                seq: aseq,
            });
            next_audio += 1;
        }
    }
    while next_audio < na {
        aseq += 1;
        chunks.push(Chunk {
            url: audio.seg_urls[next_audio].clone(),
            expected_len: a_lens[next_audio],
            track: TrackKind::Audio,
            seq: aseq,
        });
        next_audio += 1;
    }
    Ok(chunks)
}

/// Resolve the byte length of every segment of a rendition.
///
/// Range-addressed renditions already know their sizes from the manifest.
/// Single-file (`sq/...`) renditions don't: each segment must be fetched to
/// learn its exact length. Segments are downloaded in full here and kept in a
/// process-wide cache so the streaming downloader serves them from memory
/// instead of fetching them a second time. A handful of keep-alive workers are
/// used (more parallel connections make Googlevideo answer 401).
fn resolve_seg_lens(
    client: &reqwest::blocking::Client,
    rep: &DashRep,
    cache: &SqBodyCache,
) -> Result<Vec<u64>> {
    if rep.range_addressed {
        return Ok(rep.seg_lens.clone());
    }
    let n = rep.seg_urls.len();
    let out: Vec<AtomicU64> = (0..n).map(|_| AtomicU64::new(0)).collect();
    for (i, url) in rep.seg_urls.iter().enumerate() {
        if let Some(body) = sq_cache_get(cache, url) {
            out[i].store(body.len() as u64, Ordering::Relaxed);
        }
    }
    let pending = out
        .iter()
        .filter(|a| a.load(Ordering::Relaxed) == 0)
        .count();
    if pending > 0 {
        let debug = std::env::var_os("LV_STREAM_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        let next = AtomicUsize::new(0);
        let workers = pending.clamp(1, SQ_PROBE_WORKERS);
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= n {
                            break;
                        }
                        if out[idx].load(Ordering::Relaxed) != 0 {
                            continue;
                        }
                        if let Ok(body) = fetch_segment_body_limited(
                            client,
                            &rep.seg_urls[idx],
                            3,
                            SQ_PROBE_MAX_SEGMENT_BYTES,
                        ) {
                            out[idx].store(body.len() as u64, Ordering::Relaxed);
                            sq_cache_put(cache, &rep.seg_urls[idx], body);
                        }
                    }
                });
            }
        });
        // Second pass: retry any missing segment sequentially (gentler on rate limits).
        for i in 0..n {
            if out[i].load(Ordering::Relaxed) == 0
                && let Ok(body) = fetch_segment_body_limited(
                    client,
                    &rep.seg_urls[i],
                    4,
                    SQ_PROBE_MAX_SEGMENT_BYTES,
                )
            {
                out[i].store(body.len() as u64, Ordering::Relaxed);
                sq_cache_put(cache, &rep.seg_urls[i], body);
            }
        }
        if debug {
            eprintln!(
                "[dash] preloaded {pending} segments (rep {}) in {:.2}s",
                rep.id,
                t0.elapsed().as_secs_f64()
            );
        }
    }
    let lens: Vec<u64> = out.iter().map(|a| a.load(Ordering::Relaxed)).collect();
    if lens.contains(&0) {
        let missing: Vec<usize> = lens
            .iter()
            .enumerate()
            .filter(|(_, l)| **l == 0)
            .map(|(i, _)| i + 1)
            .collect();
        bail!(
            "failed to fetch {} segment(s) of rep {} (e.g. #{:?})",
            missing.len(),
            rep.id,
            missing.first()
        );
    }
    Ok(lens)
}

/// Download one single-file segment completely, with a hard memory limit.
fn fetch_segment_body_limited(
    client: &reqwest::blocking::Client,
    url: &str,
    attempts: usize,
    max_bytes: u64,
) -> Result<bytes::Bytes> {
    crate::validate_google_url(url).context("refusing untrusted segment URL")?;
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 0..attempts.max(1) {
        match client.get(url).send() {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    if let Some(len) = resp.content_length()
                        && len > max_bytes
                    {
                        last_err = Some(anyhow::anyhow!(
                            "segment is too large to probe ({len} bytes, limit {max_bytes})"
                        ));
                        if attempt + 1 < attempts.max(1) {
                            thread::sleep(Duration::from_millis(150 * (attempt as u64 + 1)));
                        }
                        continue;
                    }
                    let mut body = Vec::new();
                    match resp
                        .take(max_bytes.saturating_add(1))
                        .read_to_end(&mut body)
                    {
                        Ok(_) if body.len() as u64 > max_bytes => {
                            last_err = Some(anyhow::anyhow!(
                                "segment exceeds probe limit of {max_bytes} bytes"
                            ));
                        }
                        Ok(_) if body.is_empty() => {
                            last_err = Some(anyhow::anyhow!("empty segment body"));
                        }
                        Ok(_) => return Ok(bytes::Bytes::from(body)),
                        Err(e) => last_err = Some(anyhow::anyhow!("body read failed: {e}")),
                    }
                } else {
                    last_err = Some(anyhow::anyhow!("HTTP {status}"));
                }
            }
            Err(e) => last_err = Some(anyhow::anyhow!("request failed: {e}")),
        }
        if attempt + 1 < attempts.max(1) {
            thread::sleep(Duration::from_millis(150 * (attempt as u64 + 1)));
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("segment fetch failed")))
}

/// Cache of already-downloaded single-file segments (URL -> bytes), scoped to
/// a single DASH playback session.
fn sq_cache_get(cache: &SqBodyCache, url: &str) -> Option<bytes::Bytes> {
    cache
        .lock()
        .ok()
        .and_then(|guard| guard.0.get(url).cloned())
}

fn sq_cache_put(cache: &SqBodyCache, url: &str, body: bytes::Bytes) {
    if let Ok(mut guard) = cache.lock() {
        if body.len() > SQ_CACHE_MAX_BYTES {
            return;
        }
        if guard.1 + body.len() > SQ_CACHE_MAX_BYTES {
            guard.0.clear();
            guard.1 = 0;
        }
        if guard.0.insert(url.to_string(), body.clone()).is_none() {
            guard.1 += body.len();
        }
    }
}
// ---------------------------------------------------------------------------
// Fragmented MP4 (fMP4) muxing helpers
// ---------------------------------------------------------------------------

/// Top-level boxes as `(fourcc, start, end)` ranges.
fn top_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos.checked_add(8).is_some_and(|p| p <= data.len()) {
        let size32 =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let mut typ = [0u8; 4];
        typ.copy_from_slice(&data[pos + 4..pos + 8]);
        let (size, header) = if size32 == 1 {
            let Some(hdr_end) = pos.checked_add(16) else {
                break;
            };
            if hdr_end > data.len() {
                break;
            }
            let mut s = [0u8; 8];
            s.copy_from_slice(&data[pos + 8..pos + 16]);
            let size64 = u64::from_be_bytes(s);
            if size64 > usize::MAX as u64 {
                break;
            }
            (size64 as usize, 16usize)
        } else if size32 == 0 {
            (data.len() - pos, 8)
        } else {
            (size32, 8)
        };
        if size < header {
            break;
        }
        let Some(end) = pos.checked_add(size) else {
            break;
        };
        if end > data.len() {
            break;
        }
        out.push((typ, pos, end));
        pos = end;
    }
    out
}

fn box_bytes(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
    out
}

fn find_box<'a>(data: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    if let Some((_, s, e)) = top_boxes(data).into_iter().find(|(t, _, _)| t == typ) {
        return Some(&data[s..e]);
    }
    // Also look one level inside a container box (e.g. trex inside mvex).
    child_boxes(data)
        .into_iter()
        .find(|(t, _, _)| t == typ)
        .map(|(_, s, e)| &data[s..e])
}

/// Children of a complete box (`data` includes the parent box header).
/// Returned offsets are relative to the start of `data`.
fn child_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    if data.len() < 8 {
        return Vec::new();
    }
    let size32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let header = if size32 == 1 { 16 } else { 8 };
    if data.len() < header {
        return Vec::new();
    }
    top_boxes(&data[header..])
        .into_iter()
        .filter_map(|(t, s, e)| Some((t, s.checked_add(header)?, e.checked_add(header)?)))
        .filter(|(_, s, e)| *s <= data.len() && *e <= data.len())
        .collect()
}

fn write_be32(data: &mut [u8], pos: usize, value: u32) {
    if pos + 4 <= data.len() {
        data[pos..pos + 4].copy_from_slice(&value.to_be_bytes());
    }
}

/// Rebuild a complete box with the given child box types removed.
fn strip_child_boxes(data: &[u8], remove: &[&[u8; 4]]) -> Vec<u8> {
    if data.len() < 8 {
        return data.to_vec();
    }
    let mut typ = [0u8; 4];
    typ.copy_from_slice(&data[4..8]);
    let mut payload = Vec::new();
    for (t, s, e) in child_boxes(data) {
        if remove.iter().any(|r| **r == t) {
            continue;
        }
        payload.extend_from_slice(&data[s..e]);
    }
    box_bytes(&typ, &payload)
}

/// Patch the `track_ID` inside a `tkhd` box (full box, in place).
fn patch_tkhd_track_id(trak: &mut [u8], track_id: u32) {
    for (t, s, _e) in child_boxes(trak) {
        if &t == b"tkhd" && s + 8 + 4 + 4 <= trak.len() {
            let version = trak[s + 8];
            let off = if version == 1 {
                s + 8 + 4 + 16
            } else {
                s + 8 + 4 + 8
            };
            write_be32(trak, off, track_id);
        }
    }
}

/// Rewrite `tkhd.duration` (already expressed in the movie timescale).
fn patch_tkhd_duration(trak: &mut [u8], duration: u64) {
    for (t, s, _e) in child_boxes(trak) {
        if &t != b"tkhd" || s + 8 + 4 > trak.len() {
            continue;
        }
        let version = trak[s + 8];
        if version == 1 {
            let off = s + 8 + 28;
            if off + 8 <= trak.len() {
                trak[off..off + 8].copy_from_slice(&duration.to_be_bytes());
            }
        } else {
            let off = s + 8 + 20;
            if off + 4 <= trak.len() {
                write_be32(trak, off, duration.min(u32::MAX as u64) as u32);
            }
        }
    }
}

/// Timescale from an `mvhd` box (in place, including its header).
fn mvhd_timescale(mvhd: &[u8]) -> Option<u64> {
    if mvhd.len() < 32 || &mvhd[4..8] != b"mvhd" {
        return None;
    }
    let version = mvhd[8];
    let off = if version == 1 { 28 } else { 20 };
    if off + 4 > mvhd.len() {
        return None;
    }
    let ts = u32::from_be_bytes([mvhd[off], mvhd[off + 1], mvhd[off + 2], mvhd[off + 3]]);
    (ts > 0).then_some(ts as u64)
}

/// Convert an audio `trak` (taken from the separate audio init segment, whose
/// movie timescale usually differs from the video's) into the combined movie's
/// timescale. A `tkhd.duration` left in the audio init's 44.1 kHz movie
/// timescale inside a 15.36 kHz movie makes Media Foundation seek to the wrong
/// fragments (seeking was landing at ~half the requested time or freezing).
fn patch_audio_trak_duration(
    trak: &mut [u8],
    duration_ms: Option<u64>,
    movie_timescale: u64,
    audio_movie_timescale: Option<u64>,
) {
    if movie_timescale == 0 {
        return;
    }
    if let Some(ms) = duration_ms {
        let ticks = (ms as u128 * movie_timescale as u128 / 1000) as u64;
        patch_tkhd_duration(trak, ticks);
        return;
    }
    // No duration from the MPD: scale the audio init's own tkhd.duration from
    // its movie timescale into the combined movie timescale.
    let Some(audio_ts) = audio_movie_timescale.filter(|&t| t > 0) else {
        return;
    };
    let Some((t, s, _e)) = child_boxes(trak).into_iter().find(|(t, _, _)| t == b"tkhd") else {
        return;
    };
    let _ = t;
    if s + 8 + 4 > trak.len() {
        return;
    }
    let version = trak[s + 8];
    let (off, old) = if version == 1 {
        let off = s + 8 + 28;
        if off + 8 > trak.len() {
            return;
        }
        let mut b = [0u8; 8];
        b.copy_from_slice(&trak[off..off + 8]);
        (off, u64::from_be_bytes(b))
    } else {
        let off = s + 8 + 20;
        if off + 4 > trak.len() {
            return;
        }
        let b = [trak[off], trak[off + 1], trak[off + 2], trak[off + 3]];
        (off, u32::from_be_bytes(b) as u64)
    };
    if old == 0 {
        return;
    }
    let ticks = (old as u128 * movie_timescale as u128 / audio_ts as u128) as u64;
    if version == 1 {
        trak[off..off + 8].copy_from_slice(&ticks.to_be_bytes());
    } else {
        write_be32(trak, off, ticks.min(u32::MAX as u64) as u32);
    }
}

/// Zero the `duration` field of the `mdhd` box inside a `trak`.
///
/// Google's DASH init segments carry full durations in both `mvhd` and
/// `mdhd`. Media Foundation's fragmented-MP4 source plays the file as
/// immediately ended when both are set (with the edit list removed), but
/// works fine with `mdhd` duration 0 and the real duration kept in `mvhd`
/// (which also lets the player report the correct duration).
fn zero_mdhd_duration(trak: &mut [u8]) {
    let Some((ms, me)) = child_boxes(trak)
        .into_iter()
        .find(|(t, _, _)| t == b"mdia")
        .map(|(_, s, e)| (s, e))
    else {
        return;
    };
    let mdhd = child_boxes(&trak[ms..me])
        .into_iter()
        .find(|(t, _, _)| t == b"mdhd")
        .map(|(_, s, e)| (ms + s, ms + e));
    let Some((s, e)) = mdhd else {
        return;
    };
    if e - s < 12 {
        return;
    }
    let version = trak[s + 8];
    let off = if version == 1 { s + 32 } else { s + 24 };
    let len = if version == 1 { 8 } else { 4 };
    if off + len <= e {
        for b in &mut trak[off..off + len] {
            *b = 0;
        }
    }
}

/// Patch `next_track_ID` inside an `mvhd` box.
fn patch_mvhd_next_track_id(mvhd: &mut [u8], next_id: u32) {
    if mvhd.len() < 16 {
        return;
    }
    let version = mvhd[8];
    let off = if version == 1 { 8 + 108 } else { 8 + 96 };
    write_be32(mvhd, off, next_id);
}

/// Set `mvhd.duration` from a duration in milliseconds, converting through
/// the movie timescale. Needed for single-file ("sq") renditions, whose init
/// segment has `mvhd.duration == 0`.
fn patch_mvhd_duration(mvhd: &mut [u8], duration_ms: u64) {
    if mvhd.len() < 32 {
        return;
    }
    let version = mvhd[8];
    if version == 1 {
        if mvhd.len() < 40 {
            return;
        }
        let timescale = u32::from_be_bytes([mvhd[28], mvhd[29], mvhd[30], mvhd[31]]) as u64;
        if timescale == 0 {
            return;
        }
        let dur = (duration_ms as u128 * timescale as u128 / 1000) as u64;
        mvhd[32..40].copy_from_slice(&dur.to_be_bytes());
    } else {
        let timescale = u32::from_be_bytes([mvhd[20], mvhd[21], mvhd[22], mvhd[23]]) as u64;
        if timescale == 0 {
            return;
        }
        let dur = (duration_ms as u128 * timescale as u128 / 1000).min(u32::MAX as u128) as u32;
        mvhd[24..28].copy_from_slice(&dur.to_be_bytes());
    }
}

/// Patch the `track_ID` inside a `trex` box (full box, in place).
fn patch_trex_track_id(trex: &mut [u8], track_id: u32) {
    if trex.len() >= 16 {
        write_be32(trex, 12, track_id);
    }
}

/// Build a combined init segment from the video init (track 1) and optional
/// audio init (track 2). `duration_ms` (from the MPD) fills in
/// `mvhd.duration` when the init segment has none.
fn combine_init(
    video_init: &[u8],
    audio_init: Option<&[u8]>,
    duration_ms: Option<u64>,
) -> Result<Vec<u8>> {
    let v_moov = find_box(video_init, b"moov").context("video init has no moov box")?;
    let ftyp = find_box(video_init, b"ftyp")
        .map(|b| b.to_vec())
        .unwrap_or_else(|| {
            let mut payload = Vec::new();
            payload.extend_from_slice(b"iso5");
            payload.extend_from_slice(&[0, 0, 0, 0]);
            for brand in [b"iso5", b"iso6", b"dash", b"msdh", b"msix"] {
                payload.extend_from_slice(brand);
            }
            box_bytes(b"ftyp", &payload)
        });

    // Split the video moov into children (each as raw bytes).
    let mut video_children: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    for (t, s, e) in child_boxes(v_moov) {
        video_children.push((t, v_moov[s..e].to_vec()));
    }
    let movie_timescale = video_children
        .iter()
        .find(|(t, _)| t == b"mvhd")
        .and_then(|(_, raw)| mvhd_timescale(raw))
        .unwrap_or(0);

    // Audio trak + trex (track id 2).
    let mut audio_trak: Option<Vec<u8>> = None;
    let mut audio_trex: Option<Vec<u8>> = None;
    if let Some(ai) = audio_init
        && let Some(a_moov) = find_box(ai, b"moov")
    {
        let audio_movie_timescale = child_boxes(a_moov)
            .into_iter()
            .find(|(t, _, _)| t == b"mvhd")
            .and_then(|(_, s, e)| mvhd_timescale(&a_moov[s..e]));
        for (t, s, e) in child_boxes(a_moov) {
            let raw = &a_moov[s..e];
            if &t == b"trak" && audio_trak.is_none() {
                let mut trak = strip_child_boxes(raw, &[b"edts"]);
                patch_tkhd_track_id(&mut trak, 2);
                zero_mdhd_duration(&mut trak);
                patch_audio_trak_duration(
                    &mut trak,
                    duration_ms,
                    movie_timescale,
                    audio_movie_timescale,
                );
                audio_trak = Some(trak);
            } else if &t == b"mvex"
                && audio_trex.is_none()
                && let Some(trex) = find_box(raw, b"trex")
            {
                let mut trex = trex.to_vec();
                patch_trex_track_id(&mut trex, 2);
                audio_trex = Some(trex);
            }
        }
    }

    // Rebuild video moov in canonical order: mvhd, trak(s), mvex, then the
    // remaining boxes (udta, meta, ...). Google's DASH init puts mvex before
    // trak, which Media Foundation's MP4 parser does not accept for playback.
    let mut mvhd: Option<Vec<u8>> = None;
    let mut video_trak: Option<Vec<u8>> = None;
    let mut mvex_out: Option<Vec<u8>> = None;
    let mut extras: Vec<u8> = Vec::new();
    for (t, mut raw) in video_children {
        if &t == b"mvhd" {
            patch_mvhd_next_track_id(&mut raw, 3);
            if let Some(ms) = duration_ms {
                patch_mvhd_duration(&mut raw, ms);
            }
            mvhd = Some(raw);
        } else if &t == b"trak" {
            if video_trak.is_none() {
                // Drop the edit list: its media_time offset makes Media
                // Foundation's fragmented-MP4 source report end-of-stream
                // immediately. The first fragment starts at decode time 0.
                let mut trak = strip_child_boxes(&raw, &[b"edts"]);
                patch_tkhd_track_id(&mut trak, 1);
                zero_mdhd_duration(&mut trak);
                if let (Some(ms), true) = (duration_ms, movie_timescale > 0) {
                    let ticks = (ms as u128 * movie_timescale as u128 / 1000) as u64;
                    patch_tkhd_duration(&mut trak, ticks);
                }
                video_trak = Some(trak);
            } else {
                extras.extend_from_slice(&raw);
            }
        } else if &t == b"mvex" {
            let mut mvex_children: Vec<u8> = Vec::new();
            for (mt, ms, me) in child_boxes(&raw) {
                let mraw = &raw[ms..me];
                if &mt == b"trex" {
                    let mut trex = mraw.to_vec();
                    patch_trex_track_id(&mut trex, 1);
                    mvex_children.extend_from_slice(&trex);
                } else {
                    // mehd and anything else.
                    mvex_children.extend_from_slice(mraw);
                }
            }
            if let Some(at) = audio_trex.take() {
                mvex_children.extend_from_slice(&at);
            }
            mvex_out = Some(box_bytes(b"mvex", &mvex_children));
        } else {
            extras.extend_from_slice(&raw);
        }
    }
    let mut moov_payload: Vec<u8> = Vec::new();
    if let Some(m) = mvhd {
        moov_payload.extend_from_slice(&m);
    }
    if let Some(t) = video_trak {
        moov_payload.extend_from_slice(&t);
    }
    if let Some(at) = audio_trak.take() {
        moov_payload.extend_from_slice(&at);
    }
    if let Some(mx) = mvex_out {
        moov_payload.extend_from_slice(&mx);
    }
    moov_payload.extend_from_slice(&extras);

    let mut out = ftyp;
    out.extend_from_slice(&box_bytes(b"moov", &moov_payload));
    Ok(out)
}

/// Patch a media fragment in place: rewrite `mfhd.sequence_number` and the
/// `tfhd.track_ID` of every `traf` to `track_id`.
fn patch_fragment(data: &mut [u8], track_id: u32, seq: u32) {
    for (t, s, e) in top_boxes(data) {
        if &t != b"moof" {
            continue;
        }
        let moof = &mut data[s..e];
        for (ct, cs, ce) in child_boxes(moof) {
            if &ct == b"mfhd" && ce - cs >= 16 {
                write_be32(moof, cs + 12, seq);
            } else if &ct == b"traf" {
                let traf_kids = child_boxes(&moof[cs..ce]);
                for (tt, ts, _te) in traf_kids {
                    if &tt == b"tfhd" {
                        write_be32(moof, cs + ts + 12, track_id);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// DASH downloader
// ---------------------------------------------------------------------------

/// Mark an open file sparse (Windows `FSCTL_SET_SPARSE`) so that writing at
/// far offsets doesn't force the filesystem to zero-fill the whole gap.
#[cfg(windows)]
fn mark_file_sparse(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            handle: *mut core::ffi::c_void,
            code: u32,
            in_buf: *mut core::ffi::c_void,
            in_size: u32,
            out_buf: *mut core::ffi::c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn mark_file_sparse(_file: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

fn segment_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(SEGMENT_USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .redirect(crate::google_https_redirect_policy())
        .build()
        .context("failed to build segment HTTP client")
}

fn fetch_bytes(client: &reqwest::blocking::Client, url: &str, attempts: usize) -> Result<Vec<u8>> {
    crate::validate_google_url(url).context("refusing untrusted stream URL")?;
    const MAX_FETCH_BYTES: u64 = 256 * 1024 * 1024;
    let mut last_err = None;
    for attempt in 0..attempts.max(1) {
        match client.get(url).send() {
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    last_err = Some(anyhow::anyhow!("HTTP {status}"));
                } else {
                    let mut body = Vec::new();
                    match resp.take(MAX_FETCH_BYTES + 1).read_to_end(&mut body) {
                        Ok(_) if body.len() as u64 > MAX_FETCH_BYTES => {
                            last_err = Some(anyhow::anyhow!("response is too large"));
                        }
                        Ok(_) => return Ok(body),
                        Err(e) => last_err = Some(anyhow::anyhow!("body read failed: {e}")),
                    }
                }
            }
            Err(e) => last_err = Some(anyhow::anyhow!("request failed: {e}")),
        }
        if attempt + 1 < attempts {
            thread::sleep(Duration::from_millis(200));
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("fetch failed")))
}

/// Number of trailing chunks fetched up-front. Media Foundation's HTTP
/// source always probes the end of the file (to look for a trailing `moov`
/// or `mfra`) before it reports the media as ready, so the tail must be
/// readable right away or opening would block until the whole download
/// finished.
const DASH_TAIL_PREFETCH: usize = 2;

fn dash_download_loop(
    shared: &Shared,
    path: &std::path::Path,
    chunks: &[Chunk],
    bounds: &[(u64, u64)],
    sq_cache: Arc<SqBodyCache>,
) -> Result<()> {
    let debug = std::env::var_os("LV_STREAM_DEBUG").is_some();
    let client = segment_client()?;
    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;

    let (tx, rx) = mpsc::channel::<(usize, Result<Vec<u8>>)>();
    let mut scheduled = vec![false; chunks.len()];
    let mut next_fetch = 0usize;
    let mut written = 0usize;
    let mut in_flight = 0usize;

    let spawn_fetch = |idx: usize, in_flight: &mut usize| {
        let url = chunks[idx].url.clone();
        let c = client.clone();
        let t = tx.clone();
        let cache = Arc::clone(&sq_cache);
        *in_flight += 1;
        let spawned = thread::Builder::new()
            .name("lv-dash-fetch".into())
            .spawn(move || {
                let t0 = std::time::Instant::now();
                // Single-file segments were already downloaded while resolving
                // their sizes; serve them from the cache instead of re-fetching.
                let res = match sq_cache_get(&cache, &url) {
                    Some(body) => Ok(body.to_vec()),
                    None => fetch_bytes(&c, &url, 4),
                };
                if debug {
                    match &res {
                        Ok(b) => eprintln!(
                            "[dash] fetched chunk {idx} ({} bytes) in {:.2}s",
                            b.len(),
                            t0.elapsed().as_secs_f32()
                        ),
                        Err(e) => eprintln!(
                            "[dash] fetch chunk {idx} FAILED in {:.2}s: {e}",
                            t0.elapsed().as_secs_f32()
                        ),
                    }
                }
                let _ = t.send((idx, res));
            });
        if spawned.is_err() {
            *in_flight = in_flight.saturating_sub(1);
            let _ = tx.send((
                idx,
                Err(anyhow::anyhow!("failed to spawn fragment fetch worker")),
            ));
        }
    };

    // Fetch the last chunks first so the player's tail probe succeeds
    // immediately.
    let tail_start = chunks.len().saturating_sub(DASH_TAIL_PREFETCH);
    scheduled[tail_start..].fill(true);
    for idx in tail_start..chunks.len() {
        spawn_fetch(idx, &mut in_flight);
    }

    while written < chunks.len() {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        // Bound how far ahead of completed chunks we schedule: the file is
        // preallocated and every chunk has a fixed offset, so fragments are
        // written in arrival order (the tail arrives first) and readiness is
        // tracked per chunk.
        let window_end = (written + DASH_PREFETCH + DASH_TAIL_PREFETCH).min(chunks.len());
        while in_flight < DASH_PREFETCH + DASH_TAIL_PREFETCH && next_fetch < window_end {
            if scheduled[next_fetch] {
                next_fetch += 1;
                continue;
            }
            let idx = next_fetch;
            scheduled[idx] = true;
            next_fetch += 1;
            spawn_fetch(idx, &mut in_flight);
        }
        // Wait for at least one in-flight fetch to complete.
        let (idx, res) = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if debug {
            eprintln!(
                "[dash] dl recv idx={idx} in_flight={in_flight} ok={}",
                res.is_ok()
            );
        }
        in_flight = in_flight.saturating_sub(1);
        let chunk = &chunks[idx];
        let mut bytes = res.with_context(|| {
            format!(
                "failed to fetch {} fragment {}",
                match chunk.track {
                    TrackKind::Video => "video",
                    TrackKind::Audio => "audio",
                },
                chunk.seq
            )
        })?;
        const MAX_DASH_CHUNK_BYTES: u64 = 256 * 1024 * 1024;
        if chunk.expected_len > MAX_DASH_CHUNK_BYTES {
            bail!(
                "DASH fragment is unreasonably large ({} bytes)",
                chunk.expected_len
            );
        }
        let expected = chunk.expected_len as usize;
        if bytes.len() != expected {
            if debug {
                eprintln!(
                    "[dash] chunk {idx} ({:?} #{}) length {} != expected {}; normalizing",
                    chunk.track,
                    chunk.seq,
                    bytes.len(),
                    expected
                );
            }
            bytes.resize(expected, 0);
        }
        let track_id = match chunk.track {
            TrackKind::Video => 1,
            TrackKind::Audio => 2,
        };
        // Fragment sequence numbers must increase monotonically across the
        // whole movie (video and audio fragments are interleaved in file
        // order); reusing each track's own segment number makes them go
        // 0,0,1,1,... which breaks Media Foundation's fragmented-MP4 seeking.
        patch_fragment(&mut bytes, track_id, idx as u32 + 1);
        file.seek(SeekFrom::Start(bounds[idx].0))
            .context("failed to seek in temp file")?;
        file.write_all(&bytes)
            .context("failed to write fragment to temp file")?;
        {
            let mut p = shared.progress.lock().unwrap();
            p.ready[idx] = true;
            p.downloaded += bytes.len() as u64;
            if debug {
                eprintln!(
                    "[dash] dl wrote idx={idx} off={} len={} downloaded={}",
                    bounds[idx].0,
                    bytes.len(),
                    p.downloaded
                );
            }
        }
        shared.cond.notify_all();
        written += 1;
    }
    let _ = file.flush();
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP range server
// ---------------------------------------------------------------------------

struct ActiveConnectionGuard(Arc<Shared>);

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn simple_response(stream: &mut TcpStream, status: &str) {
    let _ = stream.write_all(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n")
            .as_bytes(),
    );
}

fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    path: PathBuf,
    expected_path: Arc<str>,
    port: u16,
) {
    const MAX_CONNECTIONS: usize = 64;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        match listener.accept() {
            Ok((stream, _addr)) => {
                if shared.connections.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                shared.connections.fetch_add(1, Ordering::SeqCst);
                let sh = Arc::clone(&shared);
                let guard_shared = Arc::clone(&shared);
                let p = path.clone();
                let ep = Arc::clone(&expected_path);
                let spawned =
                    thread::Builder::new()
                        .name("lv-stream-conn".into())
                        .spawn(move || {
                            let _guard = ActiveConnectionGuard(guard_shared);
                            let _ = handle_connection(stream, &sh, &p, &ep, port);
                        });
                if spawned.is_err() {
                    shared.connections.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Media Foundation opens a fresh loopback connection for each
                // range it reads (e.g. when scanning fragments on seek); keep
                // the accept latency low so those scans stay fast.
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// Wait until every byte in `[start, end)` is present in the temp file.
/// Returns false if the download stopped or finished without producing them.
fn wait_range(shared: &Shared, start: u64, end: u64) -> bool {
    let mut p = shared.progress.lock().unwrap();
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return false;
        }
        if p.window_ready(start, end) {
            return true;
        }
        if p.finished {
            return false;
        }
        let (guard, _) = shared
            .cond
            .wait_timeout(p, Duration::from_millis(500))
            .unwrap();
        p = guard;
    }
}

/// Wait until the total size is known (or the download has finished/failed).
fn wait_for_total(shared: &Shared) -> Option<u64> {
    let mut p = shared.progress.lock().unwrap();
    loop {
        if let Some(t) = p.total {
            return Some(t);
        }
        if shared.stop.load(Ordering::SeqCst) || p.error.is_some() {
            return None;
        }
        if p.finished {
            return Some(p.downloaded);
        }
        let (guard, _) = shared
            .cond
            .wait_timeout(p, Duration::from_millis(500))
            .unwrap();
        p = guard;
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, Vec<(String, String)>)> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut data = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") || data.len() > 16 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&data);
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?.to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Some((request_line, headers))
}

fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let spec = spec.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    let (start, end) = if start_s.is_empty() {
        let n: u64 = end_s.trim().parse().ok()?;
        if n == 0 {
            return None;
        }
        (total.saturating_sub(n), total - 1)
    } else {
        let start: u64 = start_s.trim().parse().ok()?;
        let end = if end_s.trim().is_empty() {
            total - 1
        } else {
            end_s.trim().parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

fn handle_connection(
    mut stream: TcpStream,
    shared: &Shared,
    path: &std::path::Path,
    expected_path: &str,
    port: u16,
) -> Result<()> {
    // On Windows, sockets accepted from a non-blocking listener inherit the
    // non-blocking flag; writes would fail with `WouldBlock` instead of
    // waiting for the client to drain the buffer.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Some((request_line, headers)) = read_request(&mut stream) else {
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let is_head = method.eq_ignore_ascii_case("HEAD");
    let is_get = method.eq_ignore_ascii_case("GET");
    if !(is_get || is_head) {
        simple_response(&mut stream, "405 Method Not Allowed");
        return Ok(());
    }
    if target != expected_path {
        simple_response(&mut stream, "404 Not Found");
        return Ok(());
    }
    let host_ok = headers
        .iter()
        .any(|(k, v)| k == "host" && crate::is_loopback_host(v, port));
    if !host_ok {
        simple_response(&mut stream, "403 Forbidden");
        return Ok(());
    }
    let debug = std::env::var_os("LV_STREAM_DEBUG").is_some();
    let started = std::time::Instant::now();
    if debug {
        eprintln!(
            "[proxy {:.2}] {request_line} | range={:?}",
            ts(),
            headers
                .iter()
                .find(|(k, _)| k == "range")
                .map(|(_, v)| v.as_str())
        );
    }

    let range_header = headers
        .iter()
        .find(|(k, _)| k == "range")
        .map(|(_, v)| v.clone());

    let Some(total) = wait_for_total(shared) else {
        let _ = stream.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return Ok(());
    };

    if total == 0 {
        let _ = stream.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return Ok(());
    }

    let (start, end, status) = match range_header.as_deref().and_then(|r| parse_range(r, total)) {
        Some((s, e)) => (s, e, "206 Partial Content"),
        None if range_header.is_some() => {
            let resp = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            return Ok(());
        }
        None => (0, total - 1, "200 OK"),
    };

    let len = end - start + 1;
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(header.as_bytes())
        .context("failed to write proxy response headers")?;
    if is_head {
        if debug {
            eprintln!("[proxy] served HEAD {start}-{end}/{total}");
        }
        return Ok(());
    }

    let mut file =
        File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = len;
    let mut offset = start;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let want = remaining.min(CHUNK_SIZE as u64);
        // Wait until this chunk's bytes have been written to disk. The
        // download may still be in progress; for DASH mode it is written out
        // of order (tail first), so readiness is tracked per chunk.
        if !wait_range(shared, offset, offset + want) {
            // Stopped or the download failed: end the response early.
            if debug {
                eprintln!(
                    "[proxy {:.2}] stream ended early at offset {offset} (remaining {remaining})",
                    ts()
                );
            }
            break;
        }
        let n = file.read(&mut buf[..want as usize]).unwrap_or(0);
        if n == 0 {
            break;
        }
        if stream.write_all(&buf[..n]).is_err() {
            // Player closed the connection (seek/abort); the download keeps
            // running for the next request.
            if debug {
                eprintln!("[proxy {:.2}] client closed at offset {offset}", ts());
            }
            break;
        }
        offset += n as u64;
        remaining -= n as u64;
    }
    if debug {
        eprintln!(
            "[proxy {:.2}] done {start}-{end}: sent {} of {len} in {:.2}s",
            ts(),
            len - remaining,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

fn ts() -> f64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// Helper used by tests/examples: build a proxy for a prepared URL + bearer.
pub fn start_proxy_for(url: impl Into<String>, bearer: Option<&str>) -> Result<StreamProxy> {
    let headers = bearer
        .map(|b| vec![("Authorization".to_string(), format!("Bearer {b}"))])
        .unwrap_or_default();
    StreamProxy::start(HttpSource {
        url: url.into(),
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_range_variants() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=5-2", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn parse_dash_manifest_representations() {
        let xml = r#"<?xml version="1.0"?>
<MPD><Period>
<AdaptationSet id="0" mimeType="audio/mp4">
<Representation id="140" codecs="mp4a.40.2" bandwidth="128000">
<BaseURL>https://example.test/audio/</BaseURL>
<SegmentList startNumber="0" timescale="1000">
<SegmentTimeline><S d="9985"/><S d="9984"/></SegmentTimeline>
<Initialization sourceURL="range/0-631"/>
<SegmentURL media="range/3484-165474"/>
<SegmentURL media="range/165475-327043"/>
</SegmentList>
</Representation>
</AdaptationSet>
<AdaptationSet id="1" mimeType="video/mp4">
<Representation id="134" codecs="avc1.4d4014" width="640" height="360" bandwidth="1119999">
<BaseURL>https://example.test/v360/</BaseURL>
<SegmentList startNumber="0" timescale="1000">
<Initialization sourceURL="sq/0"/>
<SegmentURL media="sq/1/dur/5.005"/>
</SegmentList>
</Representation>
<Representation id="136" codecs="avc1.4d401f" width="1280" height="720" bandwidth="4106666">
<BaseURL>https://example.test/v720/</BaseURL>
<SegmentList startNumber="0" timescale="1000">
<SegmentTimeline><S d="5005"/><S d="5005"/></SegmentTimeline>
<Initialization sourceURL="range/0-738"/>
<SegmentURL media="range/6387-323381"/>
<SegmentURL media="range/323382-775878"/>
</SegmentList>
</Representation>
</AdaptationSet>
</Period></MPD>"#;
        let mpd = DashManifest::parse(xml).unwrap();
        assert_eq!(mpd.reps.len(), 3);
        let v = mpd.pick_video(720).unwrap();
        assert_eq!(v.id, "136");
        assert_eq!(v.seg_urls.len(), 2);
        assert_eq!(v.seg_lens, vec![323381 - 6387 + 1, 775878 - 323382 + 1]);
        assert_eq!(v.init_url, "https://example.test/v720/range/0-738");
        assert_eq!(v.timeline.len(), 2);
        assert!(v.range_addressed);
        assert_eq!(v.width, 1280);
        // 360p rep is a single-file ("sq") style rendition: it has no byte
        // ranges and no SegmentTimeline, so sizes stay 0 until probed and the
        // timeline is synthesized from the `/dur/` URL parts.
        // pick_video prefers byte-range renditions when the manifest has any,
        // so look the sq rendition up directly.
        let v360 = mpd.reps.iter().find(|r| r.id == "134").unwrap();
        assert_eq!(mpd.pick_video(360).map(|r| r.id.as_str()), Some("136"));
        assert_eq!(v360.id, "134");
        assert!(!v360.range_addressed);
        assert_eq!(
            v360.seg_urls,
            vec!["https://example.test/v360/sq/1/dur/5.005"]
        );
        assert_eq!(v360.seg_lens, vec![0]);
        assert_eq!(v360.timeline.len(), 1);
        assert_eq!(v360.timeline[0].dur, 5005);
        assert_eq!(v360.init_url, "https://example.test/v360/sq/0");

        let a = mpd.pick_audio().unwrap();
        assert_eq!(a.id, "140");
        assert!(a.range_addressed);
        assert_eq!(a.seg_lens, vec![165474 - 3484 + 1, 327043 - 165475 + 1]);
        let video_lens = v.seg_lens.clone();
        let audio_lens = a.seg_lens.clone();
        let chunks = build_chunk_plan(v, &video_lens, Some(a), Some(&audio_lens)).unwrap();
        // video0, audio0, video1, audio1
        assert_eq!(
            chunks.iter().map(|c| (c.track, c.seq)).collect::<Vec<_>>(),
            vec![
                (TrackKind::Video, 1),
                (TrackKind::Audio, 1),
                (TrackKind::Video, 2),
                (TrackKind::Audio, 2)
            ]
        );
        // Plan for the sq rendition: its probed lengths are used as-is.
        let sq_lens = vec![1234u64];
        let chunks = build_chunk_plan(v360, &sq_lens, Some(a), Some(&audio_lens)).unwrap();
        // One video chunk + the audio segments covering its span, then any
        // trailing audio segments.
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].expected_len, 1234);
        assert_eq!(chunks[0].url, "https://example.test/v360/sq/1/dur/5.005");
        assert_eq!(chunks[1].track, TrackKind::Audio);
        assert_eq!(chunks[1].expected_len, audio_lens[0]);
        assert_eq!(chunks[2].track, TrackKind::Audio);
        assert_eq!(chunks[2].expected_len, audio_lens[1]);
    }

    #[test]
    fn dash_video_variants_list_streamable_renditions() {
        let xml = r#"<MPD><Period>
<AdaptationSet mimeType="audio/mp4">
<Representation id="140" bandwidth="128000"><BaseURL>https://e.test/a/</BaseURL>
<SegmentList timescale="1000"><Initialization sourceURL="range/0-631"/>
<SegmentURL media="range/1420-163142"/></SegmentList></Representation>
</AdaptationSet>
<AdaptationSet mimeType="video/mp4">
<Representation id="133" codecs="avc1.4d400d" width="426" height="240" bandwidth="429550">
<BaseURL>https://e.test/v240/</BaseURL>
<SegmentList><Initialization sourceURL="sq/0"/>
<SegmentURL media="sq/1/dur/5.005"/><SegmentURL media="sq/2/dur/5.005"/></SegmentList>
</Representation>
<Representation id="136" codecs="avc1.4d401f" width="1280" height="720" bandwidth="4106666">
<BaseURL>https://e.test/v720/</BaseURL>
<SegmentList><Initialization sourceURL="sq/0"/>
<SegmentURL media="sq/1/dur/5.005"/><SegmentURL media="sq/2/dur/5.005"/></SegmentList>
</Representation>
<Representation id="137" codecs="avc1.640028" width="1920" height="1080" bandwidth="7699999">
<BaseURL>https://e.test/v1080/</BaseURL>
<SegmentList timescale="1000"><Initialization sourceURL="range/0-739"/>
<SegmentURL media="range/2260-375048"/><SegmentURL media="range/375049-700000"/></SegmentList>
</Representation>
</AdaptationSet></Period></MPD>"#;
        let variants = dash_video_variants(xml).unwrap();
        let heights: Vec<u32> = variants.iter().map(|v| v.height).collect();
        // 720p and 240p are non-range ("sq") renditions that would need every
        // segment downloaded before playback; only the range-addressed 1080p
        // rendition is offered while it exists.
        assert_eq!(heights, vec![1080]);
        assert_eq!(variants[0].id, "137");
        assert_eq!(variants[0].width, 1920);
        assert_eq!(pick_video_height(xml, 0), Some(1080));
        assert_eq!(pick_video_height(xml, 1080), Some(1080));
        assert_eq!(pick_video_height(xml, 720), Some(1080));
        assert_eq!(pick_video_height(xml, 480), Some(1080));
        assert_eq!(pick_video_height(xml, 240), Some(1080));
        assert_eq!(pick_video_height("<MPD></MPD>", 720), None);

        // The 240p sq rep gets a synthesized 2-entry timeline (5.005 s each).
        let mpd = DashManifest::parse(xml).unwrap();
        let rep = mpd.reps.iter().find(|r| r.id == "133").unwrap();
        assert_eq!(rep.id, "133");
        assert_eq!(rep.timeline.len(), 2);
        assert_eq!(rep.timeline[1].start, 5005);
        assert_eq!(rep.timeline[1].dur, 5005);

        // A manifest with only sq video renditions still exposes them.
        let sq_only = xml.replace(
            r#"<Representation id="137" codecs="avc1.640028" width="1920" height="1080" bandwidth="7699999">
<BaseURL>https://e.test/v1080/</BaseURL>
<SegmentList timescale="1000"><Initialization sourceURL="range/0-739"/>
<SegmentURL media="range/2260-375048"/><SegmentURL media="range/375049-700000"/></SegmentList>
</Representation>"#,
            "",
        );
        assert!(!sq_only.contains("v1080"));
        let sq_variants = dash_video_variants(&sq_only).unwrap();
        let sq_heights: Vec<u32> = sq_variants.iter().map(|v| v.height).collect();
        assert_eq!(sq_heights, vec![720, 240]);
        assert_eq!(pick_video_height(&sq_only, 240), Some(240));
    }

    #[test]
    fn auto_quality_picks_rendition_for_measured_speed() {
        let variants = vec![
            DashVideoVariant {
                id: "137".into(),
                width: 1920,
                height: 1080,
                bandwidth: 7_699_999,
            },
            DashVideoVariant {
                id: "136".into(),
                width: 1280,
                height: 720,
                bandwidth: 4_106_666,
            },
            DashVideoVariant {
                id: "135".into(),
                width: 854,
                height: 480,
                bandwidth: 2_054_936,
            },
            DashVideoVariant {
                id: "134".into(),
                width: 640,
                height: 360,
                bandwidth: 1_119_999,
            },
            DashVideoVariant {
                id: "133".into(),
                width: 426,
                height: 240,
                bandwidth: 429_550,
            },
        ];
        // No measurement -> fallback target.
        assert_eq!(auto_pick_height(&variants, None, 720), 720);
        assert_eq!(auto_pick_height(&[], Some(50.0), 480), 480);
        // Fast connection: highest rendition.
        assert_eq!(auto_pick_height(&variants, Some(40.0), 720), 1080);
        assert_eq!(auto_pick_height(&variants, Some(3.5), 720), 1080);
        // 2.0 Mbps * 2.5 = 5 Mbps budget -> 720p fits (4.1), 1080p does not.
        assert_eq!(auto_pick_height(&variants, Some(2.0), 1080), 720);
        // 1.0 Mbps -> budget 2.5 -> 480p.
        assert_eq!(auto_pick_height(&variants, Some(1.0), 1080), 480);
        // 0.5 Mbps -> budget 1.25 -> 360p.
        assert_eq!(auto_pick_height(&variants, Some(0.5), 1080), 360);
        // Very slow connection: still returns the lowest rendition.
        assert_eq!(auto_pick_height(&variants, Some(0.05), 1080), 240);
        // Non-finite measurements are ignored.
        assert_eq!(auto_pick_height(&variants, Some(f64::NAN), 720), 720);
    }

    #[test]
    fn sq_segment_duration_parsing() {
        assert_eq!(sq_segment_dur_ms("sq/1/dur/5.005"), Some(5005));
        assert_eq!(
            sq_segment_dur_ms("https://e.test/x/sq/12/dur/9.985"),
            Some(9985)
        );
        assert_eq!(sq_segment_dur_ms("sq/1/dur/5.005/extra"), Some(5005));
        assert_eq!(sq_segment_dur_ms("range/0-100"), None);
        assert_eq!(sq_segment_dur_ms("sq/1/dur/"), None);
        // The BaseURL query string carries `/dur/<total>`; only the segment's
        // own `sq/<n>/dur/<seconds>` suffix may be parsed.
        assert_eq!(
            sq_segment_dur_ms("https://rr1.test/videoplayback/dur/312.133/sq/12/dur/9.985"),
            Some(9985)
        );
        assert_eq!(
            sq_segment_dur_ms("https://rr1.test/videoplayback/dur/312.133/range/0-100"),
            None
        );

        assert_eq!(parse_iso8601_duration_ms("PT619.910S"), Some(619_910));
        assert_eq!(parse_iso8601_duration_ms("PT1H2M3.5S"), Some(3_723_500));
        assert_eq!(parse_iso8601_duration_ms("PT10M"), Some(600_000));
        assert_eq!(parse_iso8601_duration_ms(""), None);
        assert_eq!(parse_iso8601_duration_ms("P1D"), None);
    }

    #[test]
    fn combine_init_rewrites_track_ids() {
        // Minimal ftyp + moov{mvhd, trak{tkhd}, mvex{trex}} for video and audio.
        fn full_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            box_bytes(typ, payload)
        }
        let mvhd_payload = {
            let mut v = vec![0u8; 100];
            v[0] = 0; // version 0
            v[12..16].copy_from_slice(&24000u32.to_be_bytes()); // timescale
            v[16..20].copy_from_slice(&1000u32.to_be_bytes()); // duration (patched)
            v[96..100].copy_from_slice(&1u32.to_be_bytes()); // next_track_ID = 1
            v
        };
        let tkhd_payload = {
            let mut v = vec![0u8; 84];
            v[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_ID = 1
            v
        };
        let trex_payload = {
            let mut v = vec![0u8; 24];
            v[4..8].copy_from_slice(&1u32.to_be_bytes()); // track_ID = 1
            v
        };
        let trak = box_bytes(b"trak", &full_box(b"tkhd", &tkhd_payload));
        let trex = full_box(b"trex", &trex_payload);
        let mehd = full_box(b"mehd", &{
            let mut v = vec![0u8; 8];
            v[4..8].copy_from_slice(&1000u32.to_be_bytes());
            v
        });
        let mvex = box_bytes(b"mvex", &[mehd.clone(), trex.clone()].concat());
        let moov = box_bytes(
            b"moov",
            &[full_box(b"mvhd", &mvhd_payload), trak.clone(), mvex].concat(),
        );
        let ftyp = box_bytes(b"ftyp", b"iso5\0\0\0\0iso5");
        let init = [ftyp.clone(), moov].concat();

        let combined = combine_init(&init, Some(&init), Some(60_000)).unwrap();
        let boxes = top_boxes(&combined);
        let types: Vec<&[u8; 4]> = boxes.iter().map(|(t, _, _)| t).collect();
        assert_eq!(types, vec![b"ftyp", b"moov"]);
        let moov = find_box(&combined, b"moov").unwrap();
        let kids = child_boxes(moov);
        let kid_types: Vec<&[u8; 4]> = kids.iter().map(|(t, _, _)| t).collect();
        assert_eq!(kid_types, vec![b"mvhd", b"trak", b"trak", b"mvex"]);
        // mvhd.next_track_ID == 3
        let (_, ms, _) = kids[0];
        assert_eq!(
            u32::from_be_bytes(moov[ms + 8 + 96..ms + 8 + 100].try_into().unwrap()),
            3
        );
        // mvhd.duration == 60000ms in the movie timescale (24000 -> 1_440_000)
        assert_eq!(
            u32::from_be_bytes(moov[ms + 8 + 16..ms + 8 + 20].try_into().unwrap()),
            1_440_000
        );
        // trak 1 tkhd track_ID == 1, trak 2 tkhd track_ID == 2
        let (_, t1s, t1e) = kids[1];
        let t1 = child_boxes(&moov[t1s..t1e]);
        let (_, ks, _) = t1[0];
        assert_eq!(
            u32::from_be_bytes(
                moov[t1s + ks + 8 + 12..t1s + ks + 8 + 16]
                    .try_into()
                    .unwrap()
            ),
            1
        );
        let (_, t2s, t2e) = kids[2];
        let t2 = child_boxes(&moov[t2s..t2e]);
        let (_, ks, _) = t2[0];
        assert_eq!(
            u32::from_be_bytes(
                moov[t2s + ks + 8 + 12..t2s + ks + 8 + 16]
                    .try_into()
                    .unwrap()
            ),
            2
        );
        // mvex: mehd, trex(1), trex(2)
        let (_, xs, xe) = kids[3];
        let mx = child_boxes(&moov[xs..xe]);
        let mx_types: Vec<&[u8; 4]> = mx.iter().map(|(t, _, _)| t).collect();
        assert_eq!(mx_types, vec![b"mehd", b"trex", b"trex"]);
        let (_, r1s, _) = mx[1];
        let (_, r2s, _) = mx[2];
        assert_eq!(
            u32::from_be_bytes(moov[xs + r1s + 12..xs + r1s + 16].try_into().unwrap()),
            1
        );
        assert_eq!(
            u32::from_be_bytes(moov[xs + r2s + 12..xs + r2s + 16].try_into().unwrap()),
            2
        );
    }

    #[test]
    fn patch_fragment_rewrites_seq_and_track() {
        let tfhd = box_bytes(b"tfhd", &{
            let mut v = vec![0u8; 8];
            v[4..8].copy_from_slice(&1u32.to_be_bytes()); // track_ID
            v
        });
        let traf = box_bytes(b"traf", &tfhd);
        let mfhd = box_bytes(b"mfhd", &{
            let mut v = vec![0u8; 8];
            v[4..8].copy_from_slice(&1u32.to_be_bytes()); // sequence_number
            v
        });
        let moof = box_bytes(b"moof", &[mfhd, traf].concat());
        let mdat = box_bytes(b"mdat", &[0u8; 16]);
        let mut seg = [moof, mdat].concat();
        patch_fragment(&mut seg, 2, 7);
        let moof = find_box(&seg, b"moof").unwrap();
        let kids = child_boxes(moof);
        let (_, fs, _) = kids[0];
        assert_eq!(
            u32::from_be_bytes(moof[fs + 12..fs + 16].try_into().unwrap()),
            7
        );
        let (_, ts, te) = kids[1];
        let traf = &moof[ts..te];
        let tk = child_boxes(traf);
        let (_, hs, _) = tk[0];
        assert_eq!(
            u32::from_be_bytes(traf[hs + 12..hs + 16].try_into().unwrap()),
            2
        );
    }

    #[test]
    fn zero_mdhd_duration_clears_only_duration() {
        let mdhd_payload = {
            let mut v = vec![0u8; 24];
            v[0] = 0; // version 0
            v[12..16].copy_from_slice(&24000u32.to_be_bytes()); // timescale
            v[16..20].copy_from_slice(&123456u32.to_be_bytes()); // duration
            v
        };
        let mdia = box_bytes(b"mdia", &box_bytes(b"mdhd", &mdhd_payload));
        let trak = box_bytes(b"trak", &mdia);
        let mut trak = trak;
        zero_mdhd_duration(&mut trak);
        let mdia = find_box(&trak, b"mdia").unwrap();
        let mdhd = find_box(mdia, b"mdhd").unwrap();
        // timescale preserved, duration zeroed
        assert_eq!(u32::from_be_bytes(mdhd[20..24].try_into().unwrap()), 24000);
        assert_eq!(u32::from_be_bytes(mdhd[24..28].try_into().unwrap()), 0);
    }

    #[test]
    fn local_helper_host_check_rejects_dns_rebinding_headers() {
        assert!(crate::is_loopback_host("127.0.0.1:1234", 1234));
        assert!(crate::is_loopback_host("localhost:1234", 1234));
        assert!(crate::is_loopback_host("127.0.0.1", 1234));
        assert!(!crate::is_loopback_host("127.0.0.1:9999", 1234));
        assert!(!crate::is_loopback_host("evil.example:1234", 1234));
        assert!(!crate::is_loopback_host(
            "127.0.0.1.evil.example:1234",
            1234
        ));
        assert!(!crate::is_loopback_host("user@127.0.0.1:1234", 1234));
        assert!(!crate::is_loopback_host("", 1234));
    }

    #[test]
    fn window_ready_tracks_chunks_out_of_order() {
        // init 100 bytes, chunks [100,200), [200,300), [300,400)
        let mut p = Progress {
            downloaded: 100,
            total: Some(400),
            init_len: 100,
            bounds: vec![(100, 200), (200, 300), (300, 400)],
            ready: vec![true, false, false],
            ..Default::default()
        };
        assert!(p.window_ready(0, 100));
        assert!(p.window_ready(150, 200));
        assert!(!p.window_ready(150, 250));
        assert!(!p.window_ready(0, 250));
        // Tail chunk arriving before the middle one.
        p.ready[2] = true;
        assert!(p.window_ready(300, 400));
        assert!(!p.window_ready(250, 350));
        // Byte range past EOF is considered ready.
        assert!(p.window_ready(400, 500));
        p.ready[1] = true;
        assert!(p.window_ready(0, 400));
    }

    #[test]
    fn adaptation_level_timeline_aligns_audio_and_video_fragments() {
        // Google puts the SegmentTimeline on the AdaptationSet's shared
        // SegmentList, not on each Representation; the duration lives in the
        // timeline's timescale (here milliseconds).
        let xml = r#"<MPD mediaPresentationDuration="PT10S">
<AdaptationSet mimeType="audio/mp4"><SegmentList timescale="1000"><SegmentTimeline><S d="9985"/></SegmentTimeline></SegmentList>
<Representation id="140" bandwidth="128000"><BaseURL>https://e.test/a/</BaseURL><SegmentList><Initialization sourceURL="range/0-631"/><SegmentURL media="range/100-200"/></SegmentList></Representation></AdaptationSet>
<AdaptationSet mimeType="video/mp4"><SegmentList timescale="1000"><SegmentTimeline><S d="5067"/><S d="5066"/></SegmentTimeline></SegmentList>
<Representation id="137" width="1920" height="1080" bandwidth="7699999"><BaseURL>https://e.test/v/</BaseURL><SegmentList><Initialization sourceURL="range/0-739"/><SegmentURL media="range/100-200"/><SegmentURL media="range/300-400"/></SegmentList></Representation></AdaptationSet></MPD>"#;
        let mpd = DashManifest::parse(xml).unwrap();
        let v = mpd.reps.iter().find(|r| r.id == "137").unwrap();
        assert_eq!(
            v.timeline,
            vec![
                TimelineEntry {
                    start: 0,
                    dur: 5067
                },
                TimelineEntry {
                    start: 5067,
                    dur: 5066
                },
            ]
        );
        let a = mpd.reps.iter().find(|r| r.id == "140").unwrap();
        assert_eq!(
            a.timeline,
            vec![TimelineEntry {
                start: 0,
                dur: 9985
            }]
        );
        // Audio fragment 0 (0..9.985 s) is placed right after the first video
        // fragment (0..5.067 s) instead of piling up by segment index, so
        // fragments at any byte offset in the assembled file are at roughly
        // the same media time (which keeps Media Foundation seeking accurate).
        let plan = build_chunk_plan(v, &[100, 100], Some(a), Some(&[100])).unwrap();
        let order: Vec<&str> = plan
            .iter()
            .map(|c| match c.track {
                TrackKind::Video => "v",
                TrackKind::Audio => "a",
            })
            .collect();
        assert_eq!(order, vec!["v", "a", "v"]);
    }

    #[test]
    fn parse_timeline_normalises_to_milliseconds() {
        let tl = r#"<S t="0" d="90000" r="1"/><S d="45000"/>"#;
        let out = parse_timeline(tl, 90_000, 10);
        assert_eq!(
            out,
            vec![
                TimelineEntry {
                    start: 0,
                    dur: 1000
                },
                TimelineEntry {
                    start: 1000,
                    dur: 1000
                },
                TimelineEntry {
                    start: 2000,
                    dur: 500
                },
            ]
        );
        let tl = r#"<S d="5067"/><S d="5066"/>"#;
        let out = parse_timeline(tl, 1000, 10);
        assert_eq!(
            out[1],
            TimelineEntry {
                start: 5067,
                dur: 5066
            }
        );
    }

    #[test]
    fn setup_shared_honours_custom_temp_directory() {
        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join("nested").join("tmp");
        let (_shared, path) = setup_shared(Some(&custom)).unwrap();
        assert_eq!(path.parent(), Some(custom.as_path()));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lv_stream_")
        );
        assert!(path.exists());
        remove_temp_with_retry(&path);
        assert!(!path.exists());
        // Missing file removal is a no-op.
        remove_temp_with_retry(&path);
        // No custom directory falls back to the system temp directory.
        let (_shared, default_path) = setup_shared(None).unwrap();
        assert_eq!(default_path.parent(), Some(std::env::temp_dir().as_path()));
        remove_temp_with_retry(&default_path);
    }
}
