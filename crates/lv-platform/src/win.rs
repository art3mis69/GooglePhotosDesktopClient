use crate::BitmapFrame;
use crate::ipc::{SHM_HEADER_SIZE, SHM_TOTAL_BYTES};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::ptr;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    IShellItemImageFactory, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR};

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn init() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Extracts a thumbnail from the Windows Shell thumbnail cache using `IShellItemImageFactory`.
/// Returns BGRA pixels suitable for GPUI `RenderImage`.
pub fn extract_thumbnail(path: &Path, max_dim: u32) -> Result<BitmapFrame> {
    let _com = ComGuard::init();
    let hpath = HSTRING::from(path.as_os_str());
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&hpath, None) }
        .with_context(|| format!("SHCreateItemFromParsingName failed for {}", path.display()))?;

    let req_size = SIZE {
        cx: max_dim as i32,
        cy: max_dim as i32,
    };

    // Try thumbnail-only first; fall back to bigger-size-ok if no cached thumb exists yet.
    let hbitmap = unsafe {
        factory
            .GetImage(req_size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .or_else(|_| factory.GetImage(req_size, SIIGBF_BIGGERSIZEOK))
    }
    .with_context(|| {
        format!(
            "IShellItemImageFactory::GetImage failed for {}",
            path.display()
        )
    })?;

    let result = hbitmap_to_bgra(hbitmap.0);
    unsafe {
        let _ = DeleteObject(hbitmap.into());
    }
    crate::resize_bitmap_frame(result?, max_dim)
}

fn hbitmap_to_bgra(hbitmap_raw: *mut core::ffi::c_void) -> Result<BitmapFrame> {
    use windows::Win32::Graphics::Gdi::HBITMAP;
    let hbitmap = HBITMAP(hbitmap_raw);
    let mut bmp = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbitmap.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut _ as *mut core::ffi::c_void),
        )
    };
    if got == 0
        || bmp.bmWidth <= 0
        || bmp.bmHeight <= 0
        || bmp.bmWidth > 16384
        || bmp.bmHeight > 16384
    {
        bail!("invalid thumbnail HBITMAP dimensions");
    }

    let w = bmp.bmWidth as u32;
    let h = bmp.bmHeight as u32;
    let needed = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("thumbnail dimensions overflow"))?;
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Negative height requests top-down DIB rows.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; needed];
    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        bail!("CreateCompatibleDC failed");
    }

    let lines = unsafe {
        GetDIBits(
            hdc,
            hbitmap,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut core::ffi::c_void),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteDC(hdc);
    }

    if lines == 0 {
        bail!("GetDIBits returned 0 scanlines");
    }

    // Ensure opaque alpha if shell returned 0-alpha RGB bytes.
    if bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    Ok(BitmapFrame {
        width: w,
        height: h,
        bgra,
    })
}

pub fn pick_folder() -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog
            .SetTitle(&HSTRING::from("Select media folder"))
            .ok()?;
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let path_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = path_pwstr.to_string().ok();
        CoTaskMemFree(Some(path_pwstr.0 as *const core::ffi::c_void));
        path.map(PathBuf::from)
    }
}

pub fn pick_executable() -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog.SetTitle(&HSTRING::from("Select executable")).ok()?;
        let exe_name = HSTRING::from("Executables");
        let exe_spec = HSTRING::from("*.exe");
        let all_name = HSTRING::from("All files");
        let all_spec = HSTRING::from("*.*");
        let specs = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(exe_name.as_ptr()),
                pszSpec: PCWSTR(exe_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&specs);
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let path_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = path_pwstr.to_string().ok();
        CoTaskMemFree(Some(path_pwstr.0 as *const core::ffi::c_void));
        path.map(PathBuf::from)
    }
}

/// Pick an external subtitle file (.srt / .vtt).
pub fn pick_subtitle_file() -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog
            .SetTitle(&HSTRING::from("Select subtitle file"))
            .ok()?;
        let sub_name = HSTRING::from("Subtitles (*.srt;*.vtt)");
        let sub_spec = HSTRING::from("*.srt;*.vtt");
        let all_name = HSTRING::from("All files");
        let all_spec = HSTRING::from("*.*");
        let specs = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(sub_name.as_ptr()),
                pszSpec: PCWSTR(sub_spec.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&specs);
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let path_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = path_pwstr.to_string().ok();
        CoTaskMemFree(Some(path_pwstr.0 as *const core::ffi::c_void));
        path.map(PathBuf::from)
    }
}

pub fn open_in_default_app(path: &Path) -> Result<()> {
    let op = HSTRING::from("open");
    let target = HSTRING::from(path.as_os_str());
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        bail!(
            "ShellExecuteW failed for {} (code {})",
            path.display(),
            ret.0 as isize
        );
    }
    Ok(())
}

/// Open Windows Explorer with the given file selected (or the folder itself
/// when the path is a directory).
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let raw = path.as_os_str().to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut cmd = std::process::Command::new("explorer.exe");
    if path.is_dir() {
        cmd.raw_arg(format!("\"{clean}\""));
    } else {
        cmd.raw_arg(format!("/select,\"{clean}\""));
    }
    cmd.spawn()
        .with_context(|| format!("failed to launch Explorer for {}", path.display()))?;
    Ok(())
}

/// True when a process with `pid` is currently running (used to decide whether
/// temp files named after a PID are stale leftovers from a crashed instance).
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid == 0 {
        return false;
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let _ = CloseHandle(handle);
                true
            }
            // ERROR_ACCESS_DENIED: the process exists but belongs to someone else.
            Err(e) => e.code().0 as u32 == 5,
        }
    }
}

/// Shared-memory writer owned by `lv-video`.
pub struct ShmFrameWriter {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    name: String,
}

unsafe impl Send for ShmFrameWriter {}

impl ShmFrameWriter {
    pub fn create(name: &str) -> Result<Self> {
        let hname = HSTRING::from(name);
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                (SHM_TOTAL_BYTES >> 32) as u32,
                SHM_TOTAL_BYTES as u32,
                PCWSTR(hname.as_ptr()),
            )
        }
        .with_context(|| format!("CreateFileMappingW failed for {name}"))?;

        let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SHM_TOTAL_BYTES) };
        if view.Value.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            bail!("MapViewOfFile failed for {name}");
        }

        Ok(Self {
            handle,
            view,
            name: name.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Writes a BGRA frame into shared memory and records `(width, height, seq)` in the header.
    ///
    /// Cross-process synchronization uses a seqlock: the header sequence is
    /// made odd before copying pixels and even afterwards. The pixel copy is
    /// intentionally non-atomic; the version check in `read_frame` rejects a
    /// frame if the sequence changed during the copy. Callers must provide a
    /// new `seq` for every write.
    pub fn write_frame(&mut self, width: u32, height: u32, seq: u64, bgra: &[u8]) -> Result<()> {
        if width == 0 || height == 0 {
            bail!("invalid frame dimensions: {width}x{height}");
        }
        let needed = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| anyhow::anyhow!("frame dimensions overflow: {width}x{height}"))?;
        let total = SHM_HEADER_SIZE
            .checked_add(needed)
            .ok_or_else(|| anyhow::anyhow!("frame buffer size overflow"))?;
        if needed > bgra.len() || total > SHM_TOTAL_BYTES {
            bail!("frame buffer out of bounds: {width}x{height} ({needed} bytes)");
        }
        let final_seq = seq.wrapping_mul(2);
        let locked_seq = final_seq.wrapping_sub(1);
        unsafe {
            let base = self.view.Value as *mut u8;
            ptr::write_volatile(base as *mut u32, width);
            ptr::write_volatile(base.add(4) as *mut u32, height);
            ptr::write_volatile(base.add(8) as *mut u64, locked_seq);
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            ptr::copy_nonoverlapping(bgra.as_ptr(), base.add(SHM_HEADER_SIZE), needed);
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            ptr::write_volatile(base.add(8) as *mut u64, final_seq);
        }
        Ok(())
    }
}

impl Drop for ShmFrameWriter {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Shared-memory reader owned by `lv-app`.
pub struct ShmFrameReader {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for ShmFrameReader {}

impl ShmFrameReader {
    pub fn open(name: &str) -> Result<Self> {
        let hname = HSTRING::from(name);
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(hname.as_ptr())) }
            .with_context(|| format!("OpenFileMappingW failed for {name}"))?;

        let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, SHM_TOTAL_BYTES) };
        if view.Value.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            bail!("MapViewOfFile (read) failed for {name}");
        }

        Ok(Self { handle, view })
    }

    pub fn read_frame(
        &self,
        expected_width: u32,
        expected_height: u32,
        expected_seq: u64,
    ) -> Result<BitmapFrame> {
        if expected_width == 0 || expected_height == 0 {
            bail!("invalid requested frame dimensions: {expected_width}x{expected_height}");
        }
        let needed = (expected_width as usize)
            .checked_mul(expected_height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "requested frame dimensions overflow: {expected_width}x{expected_height}"
                )
            })?;
        let total = SHM_HEADER_SIZE
            .checked_add(needed)
            .ok_or_else(|| anyhow::anyhow!("requested frame size overflow"))?;
        if total > SHM_TOTAL_BYTES {
            bail!("requested frame too large: {expected_width}x{expected_height}");
        }
        let final_seq = expected_seq.wrapping_mul(2);
        let mut bgra = vec![0u8; needed];
        unsafe {
            let base = self.view.Value as *const u8;
            for _ in 0..4 {
                let s1 = ptr::read_volatile(base.add(8) as *const u64);
                let w = ptr::read_volatile(base as *const u32);
                let h = ptr::read_volatile(base.add(4) as *const u32);
                if s1 != final_seq || w != expected_width || h != expected_height {
                    std::thread::yield_now();
                    continue;
                }
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                ptr::copy_nonoverlapping(base.add(SHM_HEADER_SIZE), bgra.as_mut_ptr(), needed);
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                let s2 = ptr::read_volatile(base.add(8) as *const u64);
                if s1 == s2 {
                    return Ok(BitmapFrame {
                        width: expected_width,
                        height: expected_height,
                        bgra,
                    });
                }
            }
        }
        bail!("shared frame changed while reading")
    }
}

impl Drop for ShmFrameReader {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

// ---------------------------------------------------------------------------
// WASAPI audio output
// ---------------------------------------------------------------------------

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::CLSCTX_ALL;

const REFTIMES_PER_SEC: i64 = 10_000_000; // 100-ns units per second

/// WASAPI audio output — writes PCM float32 interleaved samples to the default render device.
pub struct WasapiOutput {
    client: IAudioClient,
    render_client: IAudioRenderClient,
    buffer_frames: u32,
    channels: u16,
    sample_rate: u32,
}

unsafe impl Send for WasapiOutput {}

fn validate_audio_format(sample_rate: u32, channels: u16) -> Result<(u32, u32)> {
    if sample_rate == 0 || sample_rate > 384_000 || channels == 0 || channels > 32 {
        bail!("invalid audio format: {sample_rate} Hz, {channels} channels");
    }
    let block_align = (channels as u32)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("audio block alignment overflow"))?;
    let avg_bytes = sample_rate
        .checked_mul(block_align)
        .ok_or_else(|| anyhow::anyhow!("audio byte rate overflow"))?;
    Ok((block_align, avg_bytes))
}

impl WasapiOutput {
    /// Open the default audio render device at the requested sample rate and channel count.
    pub fn open(sample_rate: u32, channels: u16) -> Result<Self> {
        let (block_align, avg_bytes) = validate_audio_format(sample_rate, channels)?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("CoCreateInstance IMMDeviceEnumerator failed")?;

            let device: IMMDevice = enumerator
                .GetDefaultAudioEndpoint(
                    windows::Win32::Media::Audio::eRender,
                    windows::Win32::Media::Audio::eConsole,
                )
                .context("GetDefaultAudioEndpoint failed")?;

            // In windows 0.61, IMMDevice::Activate is generic: Activate::<T>(clsctx, params)
            let client: IAudioClient = device
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .context("IMMDevice::Activate IAudioClient failed")?;

            // Build a WAVEFORMATEX for float32 PCM.
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: avg_bytes,
                nBlockAlign: block_align as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };

            let buffer_duration = REFTIMES_PER_SEC; // 1 second buffer
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    buffer_duration,
                    0,
                    &fmt as *const _,
                    None,
                )
                .context("IAudioClient::Initialize failed")?;

            let buffer_frames = client
                .GetBufferSize()
                .context("IAudioClient::GetBufferSize failed")?;

            let render_client: IAudioRenderClient = client
                .GetService()
                .context("IAudioClient::GetService IAudioRenderClient failed")?;

            // Started lazily with `start()` once the caller has prefilled the
            // buffer, so playback never begins with an underrun.
            Ok(Self {
                client,
                render_client,
                buffer_frames,
                channels,
                sample_rate,
            })
        }
    }

    /// Begin playback (idempotent).
    pub fn start(&self) {
        unsafe {
            let _ = self.client.Start();
        }
    }

    /// Frames currently queued in the endpoint buffer.
    pub fn buffered_frames(&self) -> u32 {
        unsafe { self.client.GetCurrentPadding().unwrap_or(0) }
    }

    /// Total buffer capacity in frames.
    pub fn buffer_frames(&self) -> u32 {
        self.buffer_frames
    }

    /// Write interleaved float32 PCM samples. Writes the complete slice,
    /// waiting briefly when the endpoint buffer is full instead of dropping
    /// samples (dropped samples cause garbled audio). Returns `false` if the
    /// wait timed out (e.g. output was stopped).
    pub fn write(&mut self, samples: &[f32]) -> Result<bool> {
        let channels = self.channels as usize;
        if channels == 0 {
            bail!("invalid audio channel count");
        }
        let total_frames = samples.len() / channels;
        if total_frames == 0 {
            return Ok(true);
        }
        let started = std::time::Instant::now();
        let mut written = 0usize;
        while written < total_frames {
            unsafe {
                let padding = self.client.GetCurrentPadding().unwrap_or(0);
                let available = self.buffer_frames.saturating_sub(padding) as usize;
                if available == 0 {
                    if started.elapsed() > std::time::Duration::from_secs(2) {
                        return Ok(false);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
                let frames = (total_frames - written).min(available);
                let buf_ptr = self
                    .render_client
                    .GetBuffer(frames as u32)
                    .context("IAudioRenderClient::GetBuffer failed")?;
                if buf_ptr.is_null() {
                    bail!("IAudioRenderClient::GetBuffer returned a null pointer");
                }
                let src = &samples[written * channels..(written + frames) * channels];
                std::ptr::copy_nonoverlapping(
                    src.as_ptr() as *const u8,
                    buf_ptr,
                    frames * channels * 4,
                );
                self.render_client
                    .ReleaseBuffer(frames as u32, 0)
                    .context("IAudioRenderClient::ReleaseBuffer failed")?;
                written += frames;
            }
        }
        Ok(true)
    }

    pub fn pause(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }

    pub fn resume(&mut self) {
        unsafe {
            let _ = self.client.Start();
        }
    }

    /// Stop and flush the queued audio (used on seek before restarting).
    pub fn reset(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
    }

    /// Set master volume via ISimpleAudioVolume (0.0 = silent, 1.0 = full).
    pub fn set_volume(&self, level: f32) {
        unsafe {
            use windows::Win32::Media::Audio::ISimpleAudioVolume;
            if let Ok(vol) = self.client.GetService::<ISimpleAudioVolume>() {
                let _ = vol.SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null());
            }
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_shm_name(tag: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!(
            "Local\\lv_shm_test_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        )
    }

    #[test]
    fn audio_format_validation_rejects_invalid_values() {
        assert!(validate_audio_format(0, 2).is_err());
        assert!(validate_audio_format(48_000, 0).is_err());
        assert!(validate_audio_format(48_000, 33).is_err());
        assert!(validate_audio_format(400_000, 2).is_err());
        assert_eq!(validate_audio_format(48_000, 2).unwrap(), (8, 384_000));
    }

    #[test]
    fn shm_frame_rejects_invalid_buffers() {
        let name = unique_shm_name("invalid");
        let mut writer = ShmFrameWriter::create(&name).unwrap();
        assert!(writer.write_frame(0, 2, 1, &[]).is_err());
        assert!(writer.write_frame(2, 0, 1, &[]).is_err());
        assert!(writer.write_frame(2, 2, 1, &[0u8; 3]).is_err());
        let reader = ShmFrameReader::open(&name).unwrap();
        assert!(reader.read_frame(0, 2, 1).is_err());
        assert!(reader.read_frame(2, 2, 1).is_err());
    }

    #[test]
    fn shm_seqlock_never_returns_a_torn_frame_under_concurrent_writes() {
        let name = unique_shm_name("stress");
        let mut writer = ShmFrameWriter::create(&name).unwrap();
        let frame_a: Vec<u8> = (0..64)
            .map(|i| (i as u8).wrapping_mul(3).wrapping_add(1))
            .collect();
        writer.write_frame(4, 4, 1, &frame_a).unwrap();
        let reader = ShmFrameReader::open(&name).unwrap();
        assert_eq!(reader.read_frame(4, 4, 1).unwrap().bgra, frame_a);

        let handle = std::thread::spawn(move || {
            for seq in 2..=500u64 {
                let frame = vec![seq as u8; 64];
                writer.write_frame(4, 4, seq, &frame).unwrap();
            }
        });

        let mut accepted = 0;
        for _ in 0..2_000 {
            if let Ok(frame) = reader.read_frame(4, 4, 1) {
                assert_eq!(frame.bgra, frame_a, "reader observed a torn frame");
                accepted += 1;
            }
        }
        handle.join().unwrap();
        let final_frame = reader.read_frame(4, 4, 500).unwrap();
        assert_eq!(final_frame.bgra, vec![500u64 as u8; 64]);
        assert!(accepted <= 2_000);
    }
}
