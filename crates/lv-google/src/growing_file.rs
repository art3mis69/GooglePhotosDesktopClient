//! Progressive (growing-file) HTTP server.
//!
//! Google Photos serves originals from `video-downloads.googleusercontent.com`
//! with a plain `200 OK` full-body response that ignores HTTP `Range` headers.
//! Those original files are faststart MP4s (`ftyp` + `moov` at the front), so
//! they can be played while they download: the bytes are appended to a temp
//! file and this tiny localhost server exposes that file with real `Range`
//! support, blocking reads past the currently downloaded offset until more
//! bytes arrive. The player (Media Foundation) can therefore start right after
//! the `moov` header has arrived, seek anywhere inside the buffered region, and
//! keep playing while the rest of the file downloads in the background.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

/// Snapshot of a growing download's progress.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
    pub done: bool,
    pub error: Option<String>,
}

impl DownloadProgress {
    /// Fraction (0..=1) of the file that is available locally.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.downloaded as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

struct State {
    downloaded: u64,
    total: u64,
    done: bool,
    error: Option<String>,
}

struct Inner {
    state: Mutex<State>,
    cv: Condvar,
    stop: AtomicBool,
    connections: AtomicUsize,
}

/// Cheap cloneable writer-side handle used by the download loop.
#[derive(Clone)]
pub struct DownloadHandle {
    inner: Arc<Inner>,
}

impl DownloadHandle {
    pub fn set_total(&self, total: u64) {
        if total == 0 {
            return;
        }
        if let Ok(mut st) = self.inner.state.lock() {
            st.total = total;
        }
        self.inner.cv.notify_all();
    }

    pub fn set_downloaded(&self, downloaded: u64) {
        if let Ok(mut st) = self.inner.state.lock()
            && downloaded > st.downloaded
        {
            st.downloaded = downloaded;
        }
        self.inner.cv.notify_all();
    }

    pub fn finish(&self) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.done = true;
            if st.total == 0 {
                st.total = st.downloaded;
            }
        }
        self.inner.cv.notify_all();
    }

    pub fn fail(&self, message: impl Into<String>) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.error = Some(message.into());
            st.done = true;
        }
        self.inner.cv.notify_all();
    }

    /// True once the owning server was dropped / cancelled. Download loops
    /// should stop writing and delete the temp file when this is set.
    pub fn is_cancelled(&self) -> bool {
        self.inner.stop.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> DownloadProgress {
        match self.inner.state.lock() {
            Ok(st) => DownloadProgress {
                downloaded: st.downloaded,
                total: st.total,
                done: st.done,
                error: st.error.clone(),
            },
            Err(_) => DownloadProgress {
                done: true,
                error: Some("progress lock poisoned".into()),
                ..Default::default()
            },
        }
    }
}

/// Local HTTP server serving a file that is still being downloaded.
pub struct GrowingFileServer {
    inner: Arc<Inner>,
    path: PathBuf,
    url: String,
    accept: Option<JoinHandle<()>>,
}

impl GrowingFileServer {
    /// Create (or truncate) `path`, bind a localhost listener and start the
    /// server. `total_hint` is the upstream content length (0 if unknown); the
    /// download loop can refine it with [`DownloadHandle::set_total`].
    pub fn new(path: PathBuf, total_hint: u64) -> Result<Self> {
        // Bind first so a bind failure never leaves an orphan temp file behind.
        let listener = TcpListener::bind("127.0.0.1:0").context("growing-file bind failed")?;
        let port = listener.local_addr()?.port();
        listener
            .set_nonblocking(true)
            .context("growing-file set_nonblocking failed")?;
        let token = crate::random_token(16)?;
        // O_EXCL + owner-only permissions (Unix) prevents symlink/pre-creation
        // attacks and other local users reading the private temp file.
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        drop(
            opts.open(&path)
                .with_context(|| format!("failed to create growing file {}", path.display()))?,
        );

        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                downloaded: 0,
                total: total_hint,
                done: false,
                error: None,
            }),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
        });

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "mp4".to_string());
        let url_path = format!("/s/{token}.{ext}");
        let expected_path: Arc<str> = Arc::from(url_path.as_str());
        let accept_inner = inner.clone();
        let accept_path = path.clone();
        let accept = thread::spawn(move || {
            const MAX_CONNECTIONS: usize = 64;
            while !accept_inner.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if accept_inner.connections.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                            drop(stream);
                            continue;
                        }
                        accept_inner.connections.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let inner = accept_inner.clone();
                        let guard_inner = accept_inner.clone();
                        let file_path = accept_path.clone();
                        let ep = Arc::clone(&expected_path);
                        let spawned = thread::Builder::new().name("lv-growing-conn".into()).spawn(
                            move || {
                                struct Guard(Arc<Inner>);
                                impl Drop for Guard {
                                    fn drop(&mut self) {
                                        self.0.connections.fetch_sub(1, Ordering::SeqCst);
                                    }
                                }
                                let _guard = Guard(guard_inner);
                                let _ = serve_connection(stream, &file_path, &inner, &ep, port);
                            },
                        );
                        if spawned.is_err() {
                            accept_inner.connections.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            inner,
            path,
            url: format!("http://127.0.0.1:{port}{url_path}"),
            accept: Some(accept),
        })
    }

    pub fn url(&self) -> String {
        self.url.clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn handle(&self) -> DownloadHandle {
        DownloadHandle {
            inner: self.inner.clone(),
        }
    }

    pub fn snapshot(&self) -> DownloadProgress {
        self.handle().snapshot()
    }
}

fn remove_file_with_retry(path: &Path) {
    for attempt in 0..5 {
        match std::fs::remove_file(path) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) if attempt < 4 => thread::sleep(Duration::from_millis(40)),
            Err(_) => break,
        }
    }
}

impl Drop for GrowingFileServer {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.cv.notify_all();
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        if self.inner.connections.load(Ordering::SeqCst) == 0 {
            remove_file_with_retry(&self.path);
            return;
        }
        // A player connection may still be draining a socket write (up to the
        // 30s write timeout). Delete the private temp file after it exits; the
        // startup cleanup remains a fallback if the process ends first.
        let inner = Arc::clone(&self.inner);
        let path = self.path.clone();
        let spawned = thread::Builder::new()
            .name("lv-growing-cleanup".into())
            .spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(35);
                while inner.connections.load(Ordering::SeqCst) != 0
                    && std::time::Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(25));
                }
                remove_file_with_retry(&path);
            });
        if spawned.is_err() {
            remove_file_with_retry(&self.path);
        }
    }
}

fn wait_for_total(inner: &Inner) -> u64 {
    let Ok(mut st) = inner.state.lock() else {
        return 0;
    };
    loop {
        if st.total > 0 || st.done || inner.stop.load(Ordering::SeqCst) {
            return st.total;
        }
        let (guard, _) = match inner.cv.wait_timeout(st, Duration::from_millis(100)) {
            Ok(v) => v,
            Err(_) => return 0,
        };
        st = guard;
    }
}

fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (a, b) = first.split_once('-')?;
    if a.is_empty() {
        // Suffix range: last N bytes.
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 || total == 0 {
            return None;
        }
        let start = total.saturating_sub(n);
        Some((start, total.saturating_sub(1)))
    } else {
        let start: u64 = a.trim().parse().ok()?;
        let end = if b.trim().is_empty() {
            total.saturating_sub(1)
        } else {
            b.trim().parse::<u64>().ok()?.min(total.saturating_sub(1))
        };
        Some((start, end))
    }
}

fn serve_connection(
    mut stream: TcpStream,
    path: &Path,
    inner: &Arc<Inner>,
    expected_path: &str,
    port: u16,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut req = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while req.len() < 16 * 1024 {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            break;
        }
        req.push(byte[0]);
        if req.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&req);
    let mut lines = text.split("\r\n");
    let Some(first) = lines.next() else {
        return Ok(());
    };
    let mut first_parts = first.split_whitespace();
    let method = first_parts.next().unwrap_or("");
    let target = first_parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    }
    if target != expected_path {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    }
    let mut range_header: Option<String> = None;
    let mut host_ok = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("range") {
                range_header = Some(v.trim().to_string());
            } else if key.eq_ignore_ascii_case("host") {
                host_ok = crate::is_loopback_host(v, port);
            }
        }
    }
    if !host_ok {
        stream.write_all(
            b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    }

    let mut total = wait_for_total(inner);
    if total == 0 {
        // Unknown total: use the current file length once the download is done.
        total = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    if inner.stop.load(Ordering::SeqCst) {
        return Ok(());
    }

    let (start, end, partial) = match range_header.as_deref() {
        Some(h) => match parse_range(h, total) {
            Some((s, e)) if s <= e && s < total.max(1) => (s, e, true),
            _ => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(resp.as_bytes())?;
                return Ok(());
            }
        },
        None => (0, total.saturating_sub(1), false),
    };

    let content_len = if total == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    let content_type = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ts") => "video/mp2t",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("avi") => "video/x-msvideo",
        _ => "video/mp4",
    };
    let header = if partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {content_len}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Length: {content_len}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
        )
    };
    stream.write_all(header.as_bytes())?;
    if method == "HEAD" || total == 0 {
        return Ok(());
    }

    let file = File::open(path)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut pos = start;
    while pos <= end && pos < total {
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        let downloaded = {
            let Ok(mut st) = inner.state.lock() else {
                break;
            };
            loop {
                if st.downloaded > pos
                    || st.done
                    || st.error.is_some()
                    || inner.stop.load(Ordering::SeqCst)
                {
                    break st.downloaded;
                }
                st = match inner.cv.wait_timeout(st, Duration::from_millis(100)) {
                    Ok((guard, _)) => guard,
                    Err(_) => return Ok(()),
                };
            }
        };
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        if downloaded <= pos {
            // Download finished (or failed) before reaching this range.
            break;
        }
        let want = ((end - pos + 1) as usize)
            .min((downloaded - pos) as usize)
            .min(buf.len());
        let n = read_at(&file, &mut buf[..want], pos)?;
        if n == 0 {
            let done = inner
                .state
                .lock()
                .map(|st| st.done || st.error.is_some())
                .unwrap_or(true);
            if done {
                break;
            }
            // The writer has updated the shared counter but not flushed the
            // file length yet; wait briefly and retry.
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if stream.write_all(&buf[..n]).is_err() {
            break;
        }
        pos += n as u64;
    }
    Ok(())
}

fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(windows)]
    {
        file.seek_read(buf, offset)
    }
    #[cfg(unix)]
    {
        file.read_at(buf, offset)
    }
    #[cfg(not(any(windows, unix)))]
    {
        use std::io::{Seek, SeekFrom};
        let mut f = file.try_clone()?;
        f.seek(SeekFrom::Start(offset))?;
        f.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lv_growing_{}_{}_{}.mp4",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn parse_range_handles_open_and_suffix_forms() {
        assert_eq!(parse_range("bytes=0-4", 11), Some((0, 4)));
        assert_eq!(parse_range("bytes=6-", 11), Some((6, 10)));
        assert_eq!(parse_range("bytes=-3", 11), Some((8, 10)));
        assert_eq!(parse_range("bytes=5-999", 11), Some((5, 10)));
        assert_eq!(parse_range("items=0-1", 11), None);
    }

    #[test]
    fn serves_ranges_and_blocks_until_bytes_arrive() {
        let path = temp_file("serve");
        let server = GrowingFileServer::new(path.clone(), 11).unwrap();
        let handle = server.handle();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .write_all(b"hello")
            .unwrap();
        handle.set_downloaded(5);

        let url = server.url();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(
            url.contains("/s/"),
            "stream URL should contain a random token path: {url}"
        );
        let client = reqwest::blocking::Client::builder().build().unwrap();

        // Suffix/partial range inside the downloaded prefix.
        let resp = client
            .get(&url)
            .header("Range", "bytes=1-3")
            .send()
            .unwrap();
        assert_eq!(resp.status().as_u16(), 206);
        assert_eq!(
            resp.headers()
                .get("content-range")
                .unwrap()
                .to_str()
                .unwrap(),
            "bytes 1-3/11"
        );
        assert_eq!(resp.bytes().unwrap().as_ref(), b"ell");

        // A range past the currently available bytes blocks until the writer
        // appends the rest.
        let url2 = url.clone();
        let client2 = client.clone();
        let t = thread::spawn(move || {
            let resp = client2
                .get(&url2)
                .header("Range", "bytes=6-10")
                .send()
                .unwrap();
            assert_eq!(resp.status().as_u16(), 206);
            resp.bytes().unwrap().to_vec()
        });
        thread::sleep(Duration::from_millis(80));
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b" world").unwrap();
        handle.set_downloaded(11);
        handle.finish();
        assert_eq!(t.join().unwrap(), b"world");

        // Full request gets the whole file after completion.
        let resp = client.get(&url).send().unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.bytes().unwrap().as_ref(), b"hello world");
        assert!(server.snapshot().done);

        drop(server);
        assert!(!path.exists());
    }
}
