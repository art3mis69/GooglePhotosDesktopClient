use crate::BitmapFrame;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run_output(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

pub fn extract_thumbnail(path: &Path, max_dim: u32) -> Result<BitmapFrame> {
    let img = image::open(path)
        .with_context(|| format!("failed to decode thumbnail source {}", path.display()))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    crate::resize_bitmap_frame(
        BitmapFrame {
            width: w,
            height: h,
            bgra,
        },
        max_dim,
    )
}

fn has_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Open the native folder picker: AppleScript on macOS, Zenity or KDialog on
/// Linux/BSD. Returns `None` when no picker tool is available or cancelled.
pub fn pick_folder() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return run_output(
            Command::new("osascript")
                .arg("-e")
                .arg("POSIX path of (choose folder)"),
        )
        .map(PathBuf::from);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if has_tool("zenity") {
            return run_output(Command::new("zenity").args([
                "--file-selection",
                "--directory",
                "--title=Choose folder",
            ]))
            .map(PathBuf::from);
        }
        return run_output(Command::new("kdialog").args(["--getexistingdirectory", "."]))
            .map(PathBuf::from);
    }
}

pub fn pick_executable() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return run_output(
            Command::new("osascript")
                .arg("-e")
                .arg("POSIX path of (choose file)"),
        )
        .map(PathBuf::from);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if has_tool("zenity") {
            return run_output(
                Command::new("zenity").args(["--file-selection", "--title=Choose executable"]),
            )
            .map(PathBuf::from);
        }
        return run_output(Command::new("kdialog").args(["--getopenfilename", "."]))
            .map(PathBuf::from);
    }
}

pub fn pick_subtitle_file() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return run_output(
            Command::new("osascript")
                .arg("-e")
                .arg("POSIX path of (choose file with prompt \"Choose subtitle\")"),
        )
        .map(PathBuf::from);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if has_tool("zenity") {
            return run_output(Command::new("zenity").args([
                "--file-selection",
                "--title=Choose subtitle",
                "--file-filter=Subtitles | *.srt *.vtt",
            ]))
            .map(PathBuf::from);
        }
        return run_output(Command::new("kdialog").args(["--getopenfilename", ".", "*.srt *.vtt"]))
            .map(PathBuf::from);
    }
}

pub fn open_in_default_app(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        bail!("opening files is not supported on this platform");
    }
    #[cfg(unix)]
    {
        let status = cmd.status()?;
        if !status.success() {
            bail!("system opener failed");
        }
        Ok(())
    }
}

pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("open").arg("-R").arg(path).status()?;
        if !status.success() {
            bail!("Finder failed to reveal the file");
        }
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent().map(Path::to_path_buf).unwrap_or_default()
        };
        let status = Command::new("xdg-open").arg(&target).status()?;
        if !status.success() {
            bail!("file manager failed to open the folder");
        }
        return Ok(());
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        bail!("revealing files is not supported on this platform");
    }
}

/// Check whether a process with `pid` exists. Uses `kill(pid, 0)` on Unix.
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            true
        } else {
            // EPERM means the process exists but belongs to another user.
            std::io::Error::last_os_error().raw_os_error() == Some(1)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

pub struct ShmFrameWriter;

impl ShmFrameWriter {
    pub fn create(_name: &str) -> Result<Self> {
        bail!("built-in video playback is currently implemented on Windows only")
    }
    pub fn name(&self) -> &str {
        ""
    }
    pub fn write_frame(
        &mut self,
        _width: u32,
        _height: u32,
        _seq: u64,
        _bgra: &[u8],
    ) -> Result<()> {
        bail!("unsupported platform")
    }
}

pub struct ShmFrameReader;

impl ShmFrameReader {
    pub fn open(_name: &str) -> Result<Self> {
        bail!("built-in video playback is currently implemented on Windows only")
    }
    pub fn read_frame(
        &self,
        _expected_width: u32,
        _expected_height: u32,
        _expected_seq: u64,
    ) -> Result<BitmapFrame> {
        bail!("unsupported platform")
    }
}

pub struct WasapiOutput;

impl WasapiOutput {
    pub fn open(_sample_rate: u32, _channels: u16) -> anyhow::Result<Self> {
        anyhow::bail!("built-in audio output is currently implemented on Windows only")
    }
    pub fn start(&self) {}
    pub fn buffered_frames(&self) -> u32 {
        0
    }
    pub fn buffer_frames(&self) -> u32 {
        0
    }
    pub fn write(&mut self, _samples: &[f32]) -> anyhow::Result<bool> {
        anyhow::bail!("unsupported platform")
    }
    pub fn pause(&mut self) {}
    pub fn resume(&mut self) {}
    pub fn reset(&mut self) {}
    pub fn set_volume(&self, _level: f32) {}
    pub fn sample_rate(&self) -> u32 {
        44100
    }
    pub fn channels(&self) -> u16 {
        2
    }
}
