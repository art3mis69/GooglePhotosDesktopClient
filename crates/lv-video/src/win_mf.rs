use anyhow::{Context, Result, bail};
use lv_platform::ShmFrameWriter;
use lv_platform::WasapiOutput;
use lv_platform::ipc::{MAX_FRAME_HEIGHT, MAX_FRAME_WIDTH, VideoCommand, VideoEvent};
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::MFAudioFormat_Float;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMF2DBuffer2, IMFMediaType, IMFSourceReader, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_PD_DURATION,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MF2DBuffer_LockFlags_Read, MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Audio, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup,
    MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_RGB32, MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, HSTRING, Interface};

struct MfGuard {
    com_initialized: bool,
}

impl MfGuard {
    fn init() -> Result<Self> {
        let com_initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            if com_initialized {
                unsafe { CoUninitialize() };
            }
            return Err(e).context("MFStartup failed");
        }
        Ok(Self { com_initialized })
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

fn unpack_u64_pair(val: u64) -> (u32, u32) {
    ((val >> 32) as u32, (val & 0xFFFF_FFFF) as u32)
}

fn get_duration_ms(reader: &IMFSourceReader) -> u64 {
    unsafe {
        match reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        {
            Ok(prop) => {
                // Convert PROPVARIANT VT_UI8/VT_I8 (100-ns units) to ms via i64/u64 extraction.
                if let Ok(hns) = u64::try_from(&prop) {
                    return hns / 10_000;
                }
                if let Ok(hns) = i64::try_from(&prop) {
                    return (hns.max(0) as u64) / 10_000;
                }
                0
            }
            Err(_) => 0,
        }
    }
}

fn seek_reader(reader: &IMFSourceReader, position_ms: u64) {
    let hns = (position_ms as i64) * 10_000;
    let var = PROPVARIANT::from(hns);
    unsafe {
        let res = reader.SetCurrentPosition(&GUID::zeroed(), &var);
        if std::env::var_os("LV_MF_DEBUG").is_some() {
            eprintln!("[mf] SetCurrentPosition({position_ms}ms) -> {res:?}");
        }
    }
}

fn fit_within(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let scale = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64);
    let out_w = ((src_w as f64 * scale).round() as u32).max(1);
    let out_h = ((src_h as f64 * scale).round() as u32).max(1);
    (out_w, out_h)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BitstreamColor {
    matrix: Option<u8>,
    full_range: Option<bool>,
    primaries: Option<u8>,
    transfer: Option<u8>,
}

/// Minimal MSB-first bit reader used to pull the VUI colour description out of
/// H.264/HEVC SPS NAL units.
struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn u(&mut self, n: u32) -> Option<u32> {
        if n == 0 || n > 32 {
            return (n == 0).then_some(0);
        }
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.bit / 8)?;
            let b = (byte >> (7 - (self.bit % 8))) & 1;
            v = (v << 1) | b as u32;
            self.bit += 1;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.u(1)? != 0)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = if zeros == 0 { 0 } else { self.u(zeros)? };
        Some(((1u32 << zeros) - 1) + rest)
    }

    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        let mag = k.div_ceil(2) as i32;
        Some(if k % 2 == 1 { mag } else { -mag })
    }
}

/// Strip emulation-prevention bytes (00 00 03 -> 00 00) from a NAL payload.
fn rbsp_from_nal(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0usize;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// Split an Annex B byte stream into NAL units (start-code delimited).
fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let n = data.len();
    let mut i = 0usize;
    let mut start: Option<usize> = None;
    while i + 2 < n {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start.take()
                && s < i
            {
                out.push(&data[s..i]);
            }
            i += 3;
            start = Some(i);
        } else if i + 3 < n
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            if let Some(s) = start.take()
                && s < i
            {
                out.push(&data[s..i]);
            }
            i += 4;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start
        && s < n
    {
        out.push(&data[s..]);
    }
    out
}

fn skip_h264_scaling_list(r: &mut BitReader, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            next = (last + r.se()? + 256) % 256;
        }
        last = if next == 0 { last } else { next };
    }
    Some(())
}

/// Parse the VUI colour description from an H.264 sequence parameter set.
fn parse_h264_sps_color(seq: &[u8]) -> Option<BitstreamColor> {
    let nals = annex_b_nals(seq);
    let mut sps: Option<&[u8]> = None;
    if nals.is_empty() {
        // Possibly AVCC length-prefixed (4-byte length before the NAL).
        if seq.len() > 5 {
            let len = u32::from_be_bytes([seq[0], seq[1], seq[2], seq[3]]) as usize;
            if len > 0 && 4 + len <= seq.len() && seq[4] & 0x1f == 7 {
                sps = Some(&seq[4..4 + len]);
            }
        }
        if sps.is_none() && !seq.is_empty() && seq[0] & 0x1f == 7 {
            sps = Some(seq);
        }
    } else {
        sps = nals
            .iter()
            .find(|nal| !nal.is_empty() && nal[0] & 0x1f == 7)
            .copied();
    }
    let sps = sps?;
    if sps.len() < 2 {
        return None;
    }
    let rbsp = rbsp_from_nal(&sps[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.u(8)? as u8;
    r.u(8)?; // constraint flags + reserved
    r.u(8)?; // level_idc
    r.ue()?; // seq_parameter_set_id
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format_idc = r.ue()?;
        if chroma_format_idc == 3 {
            r.u(1)?; // separate_colour_plane_flag
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.u(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.flag()? {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.flag()? {
                    skip_h264_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    let poc_type = r.ue()?;
    if poc_type == 0 {
        r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
    } else if poc_type == 1 {
        r.u(1)?; // delta_pic_order_always_zero_flag
        r.se()?; // offset_for_non_ref_pic
        r.se()?; // offset_for_top_to_bottom_field
        let n = r.ue()?;
        for _ in 0..n.min(256) {
            r.se()?;
        }
    }
    r.ue()?; // max_num_ref_frames
    r.u(1)?; // gaps_in_frame_num_value_allowed_flag
    r.ue()?; // pic_width_in_mbs_minus1
    r.ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only = r.flag()?;
    if !frame_mbs_only {
        r.u(1)?; // mb_adaptive_frame_field_flag
    }
    r.u(1)?; // direct_8x8_inference_flag
    if r.flag()? {
        // frame_cropping_flag
        r.ue()?;
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    if !r.flag()? {
        return Some(BitstreamColor::default());
    }
    parse_vui_color(&mut r)
}

fn parse_vui_color(r: &mut BitReader) -> Option<BitstreamColor> {
    let mut color = BitstreamColor::default();
    if r.flag()? {
        // aspect_ratio_info_present_flag
        let idc = r.u(8)?;
        if idc == 255 {
            r.u(16)?; // sar_width
            r.u(16)?; // sar_height
        }
    }
    if r.flag()? {
        r.u(1)?; // overscan_appropriate_flag
    }
    if r.flag()? {
        // video_signal_type_present_flag
        r.u(3)?; // video_format
        color.full_range = Some(r.flag()?);
        if r.flag()? {
            // colour_description_present_flag
            color.primaries = Some(r.u(8)? as u8);
            color.transfer = Some(r.u(8)? as u8);
            color.matrix = Some(r.u(8)? as u8);
        }
    }
    Some(color)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YuvMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug)]
struct YuvColor {
    matrix: YuvMatrix,
    full_range: bool,
}

impl Default for YuvColor {
    fn default() -> Self {
        Self {
            matrix: YuvMatrix::Bt709,
            full_range: false,
        }
    }
}

impl YuvColor {
    /// Resolve the YUV matrix and range. Media Foundation's reported attributes
    /// win; when it has none (common for fragmented MP4 DASH streams), fall
    /// back to the H.264 SPS VUI colour description, then to the standard
    /// HD/SD defaults.
    fn from_attrs(
        matrix: Option<u32>,
        range: Option<u32>,
        primaries: Option<u32>,
        height: u32,
        bitstream: Option<BitstreamColor>,
    ) -> Self {
        let bs = bitstream.unwrap_or_default();
        // MF_MT_YUV_MATRIX: 1 = BT.709, 2 = BT.601, 3 = SMPTE 240M,
        // 4/5 = BT.2020 (10/12 bit).
        let matrix = match matrix {
            Some(2) => YuvMatrix::Bt601,
            Some(1) | Some(3) => YuvMatrix::Bt709,
            Some(4) | Some(5) => YuvMatrix::Bt2020,
            _ => match bs.matrix {
                // ITU-T H.264 Table E-4 matrix_coefficients.
                Some(4) | Some(5) | Some(6) => YuvMatrix::Bt601,
                Some(1) | Some(7) => YuvMatrix::Bt709,
                Some(9) | Some(10) => YuvMatrix::Bt2020,
                _ if primaries == Some(9) || bs.primaries == Some(9) => YuvMatrix::Bt2020,
                _ if height >= 720 => YuvMatrix::Bt709,
                _ if bs.primaries.is_some() || bs.transfer.is_some() => {
                    // Signalled as SD but no matrix: SD legacy defaults to 601.
                    YuvMatrix::Bt601
                }
                _ => YuvMatrix::Bt601,
            },
        };
        // MF_MT_VIDEO_NOMINAL_RANGE: 1 = full 0-255; 2/3 = limited (16-235).
        // Unknown defaults to limited, which is what almost all video uses.
        let full_range = match range {
            Some(1) => true,
            Some(2) | Some(3) => false,
            _ => bs.full_range.unwrap_or(false),
        };
        Self { matrix, full_range }
    }
}

/// Convert a decoded frame directly into viewer-sized BGRA. Supports both
/// decoder-native NV12 (YUV 4:2:0) and packed RGB32/BGRA sources, doing
/// nearest-neighbor downscaling in the same pass. Only the pixels actually
/// displayed are converted, which keeps 4K/8K playback well ahead of real time.
#[allow(clippy::too_many_arguments)]
fn convert_frame_to_bgra(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    src_stride: usize,
    nv12: bool,
    chroma_base: usize,
    color: YuvColor,
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
) -> Result<()> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        bail!("invalid frame conversion dimensions");
    }
    let dst_need = dst_w
        .checked_mul(dst_h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("destination frame size overflow"))?;
    if dst.len() < dst_need {
        bail!(
            "destination buffer too small ({}, need {dst_need})",
            dst.len()
        );
    }
    if nv12 {
        if src_stride < src_w {
            bail!("NV12 stride {src_stride} smaller than width {src_w}");
        }
        let y_need = src_stride
            .checked_mul(src_h - 1)
            .and_then(|n| n.checked_add(src_w))
            .ok_or_else(|| anyhow::anyhow!("NV12 luma size overflow"))?;
        let chroma_rows = src_h.div_ceil(2);
        let uv_need = src_stride
            .checked_mul(chroma_rows)
            .ok_or_else(|| anyhow::anyhow!("NV12 chroma size overflow"))?;
        let total_need = chroma_base
            .checked_add(uv_need)
            .ok_or_else(|| anyhow::anyhow!("NV12 buffer size overflow"))?;
        if chroma_base < y_need || total_need > src.len() {
            bail!(
                "NV12 buffer too small: len {}, chroma_base {chroma_base}, need {total_need}",
                src.len()
            );
        }
    } else {
        let row_bytes = src_w
            .checked_mul(4)
            .ok_or_else(|| anyhow::anyhow!("frame row size overflow"))?;
        if src_stride < row_bytes {
            bail!("frame stride {src_stride} smaller than row size {row_bytes}");
        }
        let need = src_stride
            .checked_mul(src_h - 1)
            .and_then(|n| n.checked_add(row_bytes))
            .ok_or_else(|| anyhow::anyhow!("frame source size overflow"))?;
        if need > src.len() {
            bail!("source buffer too small ({}, need {need})", src.len());
        }
    }
    let x_step = (src_w << 16) / dst_w.max(1);
    let y_step = (src_h << 16) / dst_h.max(1);
    if nv12 {
        let uv_base = chroma_base.min(src.len());
        let (y_plane, uv_plane) = src.split_at(uv_base);
        // 16.16 fixed-point YUV -> RGB tables. Coefficients depend on both the
        // colour matrix and the nominal range: treating full-range footage as
        // limited (or BT.601 as BT.709) shifts colours noticeably, especially
        // reds and skin tones.
        let (y_off, y_gain, rv, gu, gv, bu): (i32, i32, i32, i32, i32, i32) =
            match (color.matrix, color.full_range) {
                (YuvMatrix::Bt709, false) => (16, 76309, 117489, -13975, -34925, 138438),
                (YuvMatrix::Bt709, true) => (0, 65536, 103206, -12276, -30679, 121609),
                (YuvMatrix::Bt601, false) => (16, 76309, 104597, -25675, -53279, 132201),
                (YuvMatrix::Bt601, true) => (0, 65536, 91881, -22553, -46802, 116130),
                (YuvMatrix::Bt2020, false) => (16, 76309, 110014, -12277, -42626, 140363),
                (YuvMatrix::Bt2020, true) => (0, 65536, 96639, -10784, -37444, 123299),
            };
        let mut y_tab = [0i32; 256];
        let mut rv_tab = [0i32; 256];
        let mut gu_tab = [0i32; 256];
        let mut gv_tab = [0i32; 256];
        let mut bu_tab = [0i32; 256];
        for i in 0..256 {
            let y = i as i32;
            y_tab[i] = (y - y_off) * y_gain;
            let c = y - 128;
            rv_tab[i] = rv * c;
            gu_tab[i] = gu * c;
            gv_tab[i] = gv * c;
            bu_tab[i] = bu * c;
        }
        let max_x = src_w.saturating_sub(1);
        for dy in 0..dst_h {
            let sy = ((dy * y_step) >> 16).min(src_h.saturating_sub(1));
            let y_row = &y_plane[sy * src_stride..sy * src_stride + src_w];
            let c_row = (sy >> 1) * src_stride;
            let uv_row = &uv_plane[c_row..c_row + src_stride];
            let dst_row = &mut dst[dy * dst_w * 4..(dy + 1) * dst_w * 4];
            let mut sx_fp = 0usize;
            for dx in 0..dst_w {
                let sx = (sx_fp >> 16).min(max_x);
                sx_fp += x_step;
                let yv = y_tab[y_row[sx] as usize];
                let cx = sx & !1;
                let u = uv_row.get(cx).copied().unwrap_or(128) as usize;
                let v = uv_row
                    .get(cx + 1)
                    .or_else(|| uv_row.get(cx))
                    .copied()
                    .unwrap_or(128) as usize;
                let r = ((yv + rv_tab[v] + 32768) >> 16).clamp(0, 255) as u8;
                let g = ((yv + gu_tab[u] + gv_tab[v] + 32768) >> 16).clamp(0, 255) as u8;
                let b = ((yv + bu_tab[u] + 32768) >> 16).clamp(0, 255) as u8;
                let d = dx * 4;
                dst_row[d] = b;
                dst_row[d + 1] = g;
                dst_row[d + 2] = r;
                dst_row[d + 3] = 255;
            }
        }
    } else if src_w == dst_w && src_h == dst_h {
        // Fast 1:1 path for RGB32 already scaled by Media Foundation's video
        // processor. Media Foundation leaves the alpha byte zero, so force it
        // opaque for the UI compositor.
        for dy in 0..dst_h {
            let src_row = &src[dy * src_stride..dy * src_stride + src_w * 4];
            let dst_row = &mut dst[dy * dst_w * 4..(dy + 1) * dst_w * 4];
            for (s, d) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
        }
    } else {
        let max_x = src_w.saturating_sub(1);
        for dy in 0..dst_h {
            let sy = ((dy * y_step) >> 16).min(src_h.saturating_sub(1));
            let src_row = &src[sy * src_stride..sy * src_stride + src_w * 4];
            let dst_row = &mut dst[dy * dst_w * 4..(dy + 1) * dst_w * 4];
            let mut sx_fp = 0usize;
            for dx in 0..dst_w {
                let sx = (sx_fp >> 16).min(max_x);
                sx_fp += x_step;
                let s = sx * 4;
                let d = dx * 4;
                dst_row[d] = src_row[s];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s + 2];
                dst_row[d + 3] = 255;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Optional FFmpeg GPU backend (CUDA/NVDEC decode + GPU scaling + NV12 download)
// ---------------------------------------------------------------------------

struct YuvTables {
    y: [i32; 256],
    rv: [i32; 256],
    gu: [i32; 256],
    gv: [i32; 256],
    bu: [i32; 256],
}

impl YuvTables {
    fn new(color: YuvColor) -> Self {
        let (y_off, y_gain, rv, gu, gv, bu): (i32, i32, i32, i32, i32, i32) =
            match (color.matrix, color.full_range) {
                (YuvMatrix::Bt709, false) => (16, 76309, 117489, -13975, -34925, 138438),
                (YuvMatrix::Bt709, true) => (0, 65536, 103206, -12276, -30679, 121609),
                (YuvMatrix::Bt601, false) => (16, 76309, 104597, -25675, -53279, 132201),
                (YuvMatrix::Bt601, true) => (0, 65536, 91881, -22553, -46802, 116130),
                (YuvMatrix::Bt2020, false) => (16, 76309, 110014, -12277, -42626, 140363),
                (YuvMatrix::Bt2020, true) => (0, 65536, 96639, -10784, -37444, 123299),
            };
        let mut t = Self {
            y: [0; 256],
            rv: [0; 256],
            gu: [0; 256],
            gv: [0; 256],
            bu: [0; 256],
        };
        for i in 0..256 {
            let y = i as i32;
            t.y[i] = (y - y_off) * y_gain;
            let c = y - 128;
            t.rv[i] = rv * c;
            t.gu[i] = gu * c;
            t.gv[i] = gv * c;
            t.bu[i] = bu * c;
        }
        t
    }
}

/// Convert a tightly packed, already-scaled NV12 frame (width/height even) to
/// opaque BGRA, splitting rows across CPU threads.
fn convert_nv12_flat_to_bgra(
    data: &[u8],
    w: u32,
    h: u32,
    color: YuvColor,
    dst: &mut [u8],
) -> Result<()> {
    let w = w as usize;
    let h = h as usize;
    if w < 2 || h < 2 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        bail!("invalid NV12 frame dimensions");
    }
    let y_len = w
        .checked_mul(h)
        .ok_or_else(|| anyhow::anyhow!("NV12 size overflow"))?;
    let need = y_len
        .checked_add(w * (h / 2))
        .ok_or_else(|| anyhow::anyhow!("NV12 size overflow"))?;
    if data.len() < need {
        bail!("NV12 frame too small: got {}, need {need}", data.len());
    }
    let dst_need = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("BGRA size overflow"))?;
    if dst.len() < dst_need {
        bail!(
            "destination buffer too small ({}, need {dst_need})",
            dst.len()
        );
    }
    let y_plane = &data[..y_len];
    let uv_plane = &data[y_len..need];
    let threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
        .min((h / 64).max(1));
    let rows_per = h.div_ceil(threads);
    let dst_row_bytes = w * 4;
    thread::scope(|scope| {
        for (chunk_idx, dst_chunk) in dst.chunks_mut(rows_per * dst_row_bytes).enumerate() {
            let y_start = chunk_idx * rows_per;
            let rows = dst_chunk.len() / dst_row_bytes;
            if rows == 0 {
                continue;
            }
            scope.spawn(move || {
                let t = YuvTables::new(color);
                for r in 0..rows {
                    let sy = y_start + r;
                    let y_row = &y_plane[sy * w..(sy + 1) * w];
                    let c_off = (sy >> 1) * w;
                    let uv_row = &uv_plane[c_off..c_off + w];
                    let d_row = &mut dst_chunk[r * w * 4..(r + 1) * w * 4];
                    for dx in 0..w {
                        let yv = t.y[y_row[dx] as usize];
                        let cx = dx & !1;
                        let u = uv_row[cx] as usize;
                        let v = uv_row[cx + 1] as usize;
                        let r = ((yv + t.rv[v] + 32768) >> 16).clamp(0, 255) as u8;
                        let g = ((yv + t.gu[u] + t.gv[v] + 32768) >> 16).clamp(0, 255) as u8;
                        let b = ((yv + t.bu[u] + 32768) >> 16).clamp(0, 255) as u8;
                        let d = dx * 4;
                        d_row[d] = b;
                        d_row[d + 1] = g;
                        d_row[d + 2] = r;
                        d_row[d + 3] = 255;
                    }
                }
            });
        }
    });
    Ok(())
}

struct NativeProbe {
    duration_ms: u64,
    yuv_color: YuvColor,
    wide_or_hdr: bool,
}

/// Lightweight Media Foundation metadata probe used to route HDR/wide-gamut
/// media to the tone-mapped Media Foundation path and to get duration/colour
/// defaults. Failure is non-fatal for the FFmpeg backend (e.g. a growing HTTP
/// stream that Media Foundation cannot open until complete).
fn probe_native_info(path: &str) -> Result<NativeProbe> {
    let attrs = unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 1).context("MFCreateAttributes failed")?;
        a.context("MFCreateAttributes returned None")?
    };
    let reader: IMFSourceReader =
        unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path), &attrs) }
            .context("Media Foundation could not open media for metadata")?;
    let native_type = unsafe {
        reader
            .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
            .ok()
    };
    let (_, native_h) = native_type
        .as_ref()
        .and_then(|t| unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE).ok() })
        .map(unpack_u64_pair)
        .unwrap_or((0, 0));
    let attr = |guid: &GUID| -> Option<u32> {
        native_type
            .as_ref()
            .and_then(|t| unsafe { t.GetUINT32(guid).ok() })
    };
    let matrix_attr = attr(&MF_MT_YUV_MATRIX);
    let range_attr = attr(&MF_MT_VIDEO_NOMINAL_RANGE);
    let primaries_attr = attr(&MF_MT_VIDEO_PRIMARIES);
    let transfer_attr = attr(&MF_MT_TRANSFER_FUNCTION);
    let mut seq_header: Option<Vec<u8>> = None;
    if let Some(t) = native_type.as_ref() {
        unsafe {
            if let Ok(sz) =
                t.GetBlobSize(&windows::Win32::Media::MediaFoundation::MF_MT_MPEG_SEQUENCE_HEADER)
            {
                let mut buf = vec![0u8; sz as usize];
                if t.GetBlob(
                    &windows::Win32::Media::MediaFoundation::MF_MT_MPEG_SEQUENCE_HEADER,
                    &mut buf,
                    None,
                )
                .is_ok()
                {
                    seq_header = Some(buf);
                }
            }
        }
    }
    let bitstream_color = seq_header.as_deref().and_then(parse_h264_sps_color);
    let yuv_color = YuvColor::from_attrs(
        matrix_attr,
        range_attr,
        primaries_attr,
        native_h,
        bitstream_color,
    );
    let bs = bitstream_color.unwrap_or_default();
    let wide_or_hdr = primaries_attr == Some(9)
        || matches!(transfer_attr, Some(15) | Some(16) | Some(18))
        || matches!(matrix_attr, Some(4) | Some(5))
        || bs.primaries == Some(9)
        || matches!(bs.transfer, Some(16) | Some(18))
        || matches!(bs.matrix, Some(9) | Some(10))
        || matches!(yuv_color.matrix, YuvMatrix::Bt2020);
    let duration_ms = get_duration_ms(&reader);
    Ok(NativeProbe {
        duration_ms,
        yuv_color,
        wide_or_hdr,
    })
}

fn parse_duration_ms(line: &str) -> Option<u64> {
    if !line.contains("Duration:") {
        return None;
    }
    let idx = line.find("Duration:")?;
    let rest = line[idx + "Duration:".len()..].trim_start();
    let token = rest.split(|c: char| c == ',' || c.is_whitespace()).next()?;
    let mut parts = token.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let total = (h * 3600.0 + m * 60.0 + s).max(0.0);
    Some((total * 1000.0).round() as u64)
}

fn parse_stream_color(line: &str, base: YuvColor) -> Option<YuvColor> {
    if !line.contains("Video:") {
        return None;
    }
    let mut c = base;
    if line.contains("(pc") || line.contains(", pc") {
        c.full_range = true;
    } else if line.contains("(tv") || line.contains(", tv") {
        c.full_range = false;
    }
    if line.contains("bt2020") {
        c.matrix = YuvMatrix::Bt2020;
    } else if line.contains("bt601") || line.contains("bt470bg") || line.contains("smpte170m") {
        c.matrix = YuvMatrix::Bt601;
    } else if line.contains("bt709") {
        c.matrix = YuvMatrix::Bt709;
    }
    Some(c)
}

fn parse_showinfo_line(line: &str) -> Option<(u64, u32, u32)> {
    if !line.contains("Parsed_showinfo") {
        return None;
    }
    let pidx = line.find("pts_time:")?;
    let rest = &line[pidx + "pts_time:".len()..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let secs: f64 = rest[..end].parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let sidx = line.find(" s:")? + 3;
    let srest = &line[sidx..];
    let send = srest
        .find(|c: char| c.is_whitespace())
        .unwrap_or(srest.len());
    let (w, h) = srest[..send].split_once('x')?;
    let width: u32 = w.parse().ok()?;
    let height: u32 = h.parse().ok()?;
    if width < 2 || height < 2 {
        return None;
    }
    Some(((secs * 1000.0).round() as u64, width, height))
}

#[derive(Clone, Copy)]
struct FrameInfo {
    pts_ms: u64,
    width: u32,
    height: u32,
    color: YuvColor,
    duration_ms: u64,
}

enum FfmpegMsg {
    Frame { info: FrameInfo, data: Vec<u8> },
    Eof,
}

enum FfmpegPoll {
    Frame { info: FrameInfo, data: Vec<u8> },
    Eof,
    Empty,
}

struct FfmpegVideo {
    ffmpeg_path: PathBuf,
    input: String,
    max_w: u32,
    max_h: u32,
    fallback_color: YuvColor,
    /// Use CUDA/NVDEC decode + `scale_cuda`. When false the same FFmpeg
    /// pipeline runs on the CPU, so MKV/WebM originals still play on machines
    /// without an NVIDIA GPU (or when CUDA is unavailable).
    use_cuda: bool,
    child: Option<Child>,
    rx: Option<mpsc::Receiver<FfmpegMsg>>,
}

impl FfmpegVideo {
    fn new(
        ffmpeg_path: &Path,
        input: &str,
        max_w: u32,
        max_h: u32,
        fallback_color: YuvColor,
        use_cuda: bool,
    ) -> Self {
        Self {
            ffmpeg_path: ffmpeg_path.to_path_buf(),
            input: input.to_string(),
            max_w,
            max_h,
            fallback_color,
            use_cuda,
            child: None,
            rx: None,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.rx = None;
    }

    fn start(&mut self, start_ms: u64) -> Result<()> {
        self.stop();
        let mut cmd = Command::new(&self.ffmpeg_path);
        cmd.arg("-hide_banner")
            .arg("-nostats")
            .arg("-loglevel")
            .arg("info")
            .arg("-nostdin")
            .arg("-copyts");
        if self.use_cuda {
            cmd.arg("-hwaccel")
                .arg("cuda")
                .arg("-hwaccel_output_format")
                .arg("cuda");
        }
        if start_ms > 0 {
            cmd.arg("-ss")
                .arg(format!("{:.3}", start_ms as f64 / 1000.0));
        }
        let vf = if self.use_cuda {
            format!(
                "scale_cuda=w=min(iw\\,{}):h=min(ih\\,{}):force_original_aspect_ratio=decrease:force_divisible_by=2:interp_algo=lanczos:format=nv12,hwdownload,format=nv12,showinfo",
                self.max_w, self.max_h
            )
        } else {
            format!(
                "scale=w=min(iw\\,{}):h=min(ih\\,{}):force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos,format=nv12,showinfo",
                self.max_w, self.max_h
            )
        };
        cmd.arg("-i")
            .arg(&self.input)
            .arg("-map")
            .arg("0:v:0")
            .arg("-an")
            .arg("-sn")
            .arg("-dn")
            .arg("-fps_mode")
            .arg("passthrough")
            .arg("-vf")
            .arg(vf)
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("nv12")
            .arg("pipe:1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().context("failed to launch ffmpeg")?;
        let stdout = child.stdout.take().context("ffmpeg stdout unavailable")?;
        let stderr = child.stderr.take().context("ffmpeg stderr unavailable")?;
        let (info_tx, info_rx) = mpsc::channel::<FrameInfo>();
        let fallback_color = self.fallback_color;
        thread::spawn(move || {
            let reader = io::BufReader::new(stderr);
            let mut color = fallback_color;
            let mut duration_ms = 0u64;
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.contains("Duration:")
                    && let Some(d) = parse_duration_ms(&line)
                {
                    duration_ms = d;
                }
                if let Some(c) = parse_stream_color(&line, color) {
                    color = c;
                }
                if let Some((pts_ms, width, height)) = parse_showinfo_line(&line) {
                    let info = FrameInfo {
                        pts_ms,
                        width,
                        height,
                        color,
                        duration_ms,
                    };
                    if info_tx.send(info).is_err() {
                        break;
                    }
                }
            }
        });
        let (frame_tx, frame_rx) = mpsc::sync_channel::<FfmpegMsg>(3);
        thread::spawn(move || {
            let mut out = io::BufReader::new(stdout);
            while let Ok(info) = info_rx.recv() {
                let fb = info.width as usize * info.height as usize * 3 / 2;
                let mut data = vec![0u8; fb];
                if out.read_exact(&mut data).is_err() {
                    break;
                }
                if frame_tx.send(FfmpegMsg::Frame { info, data }).is_err() {
                    break;
                }
            }
            let _ = frame_tx.send(FfmpegMsg::Eof);
        });
        self.child = Some(child);
        self.rx = Some(frame_rx);
        Ok(())
    }

    fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<Option<(FrameInfo, Vec<u8>)>, mpsc::RecvTimeoutError> {
        let Some(rx) = self.rx.as_ref() else {
            return Ok(None);
        };
        match rx.recv_timeout(timeout) {
            Ok(FfmpegMsg::Frame { info, data }) => Ok(Some((info, data))),
            Ok(FfmpegMsg::Eof) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn try_recv(&self) -> FfmpegPoll {
        let Some(rx) = self.rx.as_ref() else {
            return FfmpegPoll::Eof;
        };
        match rx.try_recv() {
            Ok(FfmpegMsg::Frame { info, data }) => FfmpegPoll::Frame { info, data },
            Ok(FfmpegMsg::Eof) => FfmpegPoll::Eof,
            Err(mpsc::TryRecvError::Empty) => FfmpegPoll::Empty,
            Err(mpsc::TryRecvError::Disconnected) => FfmpegPoll::Eof,
        }
    }
}

impl Drop for FfmpegVideo {
    fn drop(&mut self) {
        self.stop();
    }
}

enum AudioPoll {
    Samples(Vec<f32>),
    Eof,
    Empty,
}

struct FfmpegAudio {
    ffmpeg_path: PathBuf,
    input: String,
    child: Option<Child>,
    rx: Option<mpsc::Receiver<Vec<f32>>>,
}

impl FfmpegAudio {
    fn new(ffmpeg_path: &Path, input: &str) -> Self {
        Self {
            ffmpeg_path: ffmpeg_path.to_path_buf(),
            input: input.to_string(),
            child: None,
            rx: None,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.rx = None;
    }

    fn start(&mut self, start_ms: u64) -> Result<()> {
        self.stop();
        let mut cmd = Command::new(&self.ffmpeg_path);
        cmd.arg("-hide_banner")
            .arg("-nostats")
            .arg("-loglevel")
            .arg("error")
            .arg("-nostdin");
        if start_ms > 0 {
            cmd.arg("-ss")
                .arg(format!("{:.3}", start_ms as f64 / 1000.0));
        }
        cmd.arg("-i")
            .arg(&self.input)
            .arg("-vn")
            .arg("-sn")
            .arg("-dn")
            .arg("-f")
            .arg("f32le")
            .arg("-ac")
            .arg("2")
            .arg("-ar")
            .arg("48000")
            .arg("pipe:1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().context("failed to launch ffmpeg audio")?;
        let mut stdout = child
            .stdout
            .take()
            .context("ffmpeg audio stdout unavailable")?;
        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(4);
        thread::spawn(move || {
            let mut buf = [0u8; 32768];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let usable = n - (n % 4);
                let samples: Vec<f32> = buf[..usable]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect();
                if !samples.is_empty() && tx.send(samples).is_err() {
                    break;
                }
            }
        });
        self.child = Some(child);
        self.rx = Some(rx);
        Ok(())
    }

    fn try_recv(&self) -> AudioPoll {
        let Some(rx) = self.rx.as_ref() else {
            return AudioPoll::Eof;
        };
        match rx.try_recv() {
            Ok(samples) => AudioPoll::Samples(samples),
            Err(mpsc::TryRecvError::Empty) => AudioPoll::Empty,
            Err(mpsc::TryRecvError::Disconnected) => AudioPoll::Eof,
        }
    }
}

impl Drop for FfmpegAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

fn pump_ffmpeg_audio(
    audio: &FfmpegAudio,
    wasapi: &mut WasapiOutput,
    lead_ms: u64,
    written_frames: &mut u64,
    eof: &mut bool,
) -> Result<()> {
    let rate = wasapi.sample_rate().max(1) as u64;
    let channels = wasapi.channels().max(1) as usize;
    let lead_frames = (rate * lead_ms / 1000) as u32;
    for _ in 0..32 {
        if *eof || wasapi.buffered_frames() >= lead_frames {
            break;
        }
        match audio.try_recv() {
            AudioPoll::Samples(samples) => {
                let frames = samples.len() / channels;
                if frames > 0 {
                    let _ = wasapi.write(&samples)?;
                    *written_frames += frames as u64;
                }
            }
            AudioPoll::Eof => {
                *eof = true;
                break;
            }
            AudioPoll::Empty => break,
        }
    }
    Ok(())
}

/// Convert, publish and announce one decoded NV12 frame. Returns `Ok(false)`
/// when the frame dimensions no longer match the output surface (so the
/// caller can drop it). Used for paused-seek / seek-then-pause previews.
#[allow(clippy::too_many_arguments)]
fn ffmpeg_present_frame(
    info: &FrameInfo,
    data: &[u8],
    out_w: u32,
    out_h: u32,
    frame_buf: &mut [u8],
    seq: &mut u64,
    last_pos_ms: &mut u64,
    play_clock: &mut Instant,
    shm: &mut ShmFrameWriter,
    emit: &dyn Fn(&VideoEvent),
) -> Result<bool> {
    if info.width != out_w || info.height != out_h {
        return Ok(false);
    }
    convert_nv12_flat_to_bgra(data, out_w, out_h, info.color, frame_buf)?;
    *seq += 1;
    let pos = info.pts_ms;
    *last_pos_ms = pos;
    *play_clock = Instant::now() - Duration::from_millis(pos);
    shm.write_frame(out_w, out_h, *seq, frame_buf)?;
    emit(&VideoEvent::Frame {
        width: out_w,
        height: out_h,
        position_ms: pos,
        seq: *seq,
    });
    Ok(true)
}

/// Try to play the media through FFmpeg's CUDA/NVDEC decoder (or software
/// decode when `use_cuda` is false), GPU scaler and FFmpeg audio pipeline.
/// Returns `Ok(false)` when the media should use the built-in Media
/// Foundation path instead (wide-gamut/HDR content). Errors before the first
/// frame also signal fallback to the caller.
fn run_ffmpeg_player(
    path: &str,
    ffmpeg_path: &str,
    max_w: u32,
    max_h: u32,
    start_ms: u64,
    emit: &dyn Fn(&VideoEvent),
    use_cuda: bool,
) -> Result<bool> {
    let probe = if path.starts_with("http://") || path.starts_with("https://") {
        // HTTP streams (stream proxy / growing-file server) may be incomplete
        // while downloading; Media Foundation's metadata open can block on
        // them, and local files already cover the HDR tone-mapping path.
        None
    } else {
        probe_native_info(path).ok()
    };
    if probe.as_ref().is_some_and(|p| p.wide_or_hdr) {
        return Ok(false);
    }
    let fallback_color = probe.as_ref().map(|p| p.yuv_color).unwrap_or_default();
    let probe_duration = probe.as_ref().map(|p| p.duration_ms).unwrap_or(0);
    let mut video = FfmpegVideo::new(
        Path::new(ffmpeg_path),
        path,
        max_w,
        max_h,
        fallback_color,
        use_cuda,
    );
    let mut audio = FfmpegAudio::new(Path::new(ffmpeg_path), path);
    video.start(start_ms)?;
    let _ = audio.start(start_ms);
    let (first_info, first_data) = match video.recv_timeout(Duration::from_secs(10)) {
        Ok(Some(frame)) => frame,
        Ok(None) => return Err(anyhow::anyhow!("ffmpeg produced no video frames")),
        Err(_) => return Err(anyhow::anyhow!("ffmpeg startup timed out")),
    };
    let out_w = first_info.width;
    let out_h = first_info.height;
    if out_w < 2
        || out_h < 2
        || !out_w.is_multiple_of(2)
        || !out_h.is_multiple_of(2)
        || out_w > MAX_FRAME_WIDTH
        || out_h > MAX_FRAME_HEIGHT
    {
        return Err(anyhow::anyhow!(
            "unsupported ffmpeg output dimensions: {out_w}x{out_h}"
        ));
    }
    let frame_bytes = out_w as usize * out_h as usize * 3 / 2;
    if first_data.len() < frame_bytes {
        return Err(anyhow::anyhow!("short first ffmpeg frame"));
    }
    let duration_ms = if first_info.duration_ms > 0 {
        first_info.duration_ms
    } else {
        probe_duration
    };
    let mf_debug = std::env::var_os("LV_MF_DEBUG").is_some();
    if mf_debug {
        eprintln!(
            "[ffmpeg] output {}x{} duration={}ms color={:?}",
            out_w, out_h, duration_ms, first_info.color
        );
    }
    let mut wasapi: Option<WasapiOutput> = match WasapiOutput::open(48000, 2) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("WASAPI init failed (continuing without audio): {e}");
            None
        }
    };
    let pid = std::process::id();
    let shm_name = format!("Local\\lv_video_shm_{pid}");
    let mut shm = ShmFrameWriter::create(&shm_name)?;
    emit(&VideoEvent::Ready {
        width: out_w,
        height: out_h,
        duration_ms,
        shm_name,
    });

    let (cmd_tx, cmd_rx) = mpsc::channel::<VideoCommand>();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(cmd) = serde_json::from_str::<VideoCommand>(&line)
                && cmd_tx.send(cmd).is_err()
            {
                break;
            }
        }
        let _ = cmd_tx.send(VideoCommand::Quit);
    });

    let mut playing = true;
    let mut seq = 0u64;
    let mut last_pos_ms = start_ms;
    let mut play_clock = Instant::now() - Duration::from_millis(start_ms);
    let mut audio_started = false;
    let mut audio_eof = false;
    let mut audio_written_frames = 0u64;
    let mut audio_base_ms = start_ms;
    let mut clock_anchored = false;
    let mut frame_buf = vec![0u8; out_w as usize * out_h as usize * 4];
    let dump_path = std::env::var_os("LV_MF_DUMP_FRAME").map(std::path::PathBuf::from);
    let mut dumped_frame = false;
    let mut pending: Option<(FrameInfo, Vec<u8>)> = Some((first_info, first_data));
    // Set whenever a seek restarted the decoder. While paused, the main loop
    // pulls one preview frame (non-blocking, with a deadline) so the picture
    // updates right away; a Pause right after Seek still shows the new frame.
    let mut paused_preview_deadline: Option<Instant> = None;
    // True after the decoder reached EOF. The process stays alive so Play
    // restarts from the beginning and Seek can show a frame again (Replay /
    // Stop), matching a desktop player instead of exiting at the end.
    let mut at_end = false;

    loop {
        let mut quit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                VideoCommand::Play => {
                    if at_end {
                        if let Err(e) = video.start(0) {
                            emit(&VideoEvent::Error {
                                message: format!("could not restart video: {e}"),
                            });
                            return Ok(true);
                        }
                        let _ = audio.start(0);
                        pending = None;
                        paused_preview_deadline = None;
                        last_pos_ms = 0;
                        audio_written_frames = 0;
                        audio_base_ms = 0;
                        audio_eof = false;
                        clock_anchored = false;
                        if let Some(ref mut w) = wasapi {
                            w.reset();
                            audio_started = false;
                        }
                        play_clock = Instant::now();
                        playing = true;
                        at_end = false;
                        emit(&VideoEvent::State {
                            playing: true,
                            position_ms: 0,
                        });
                    } else if !playing {
                        playing = true;
                        let now = Instant::now();
                        play_clock = now - Duration::from_millis(last_pos_ms);
                        if let Some(ref mut w) = wasapi
                            && audio_started
                        {
                            w.resume();
                        }
                        emit(&VideoEvent::State {
                            playing: true,
                            position_ms: last_pos_ms,
                        });
                    }
                }
                VideoCommand::Pause => {
                    if playing {
                        playing = false;
                        if let Some(ref mut w) = wasapi {
                            w.pause();
                        }
                        emit(&VideoEvent::State {
                            playing: false,
                            position_ms: last_pos_ms,
                        });
                    }
                }
                VideoCommand::Seek { position_ms } => {
                    if let Err(e) = video.start(position_ms) {
                        emit(&VideoEvent::Error {
                            message: format!("could not seek video: {e}"),
                        });
                        return Ok(true);
                    }
                    let _ = audio.start(position_ms);
                    pending = None;
                    at_end = false;
                    // Generous deadline: a 4K network stream or a cold CUDA
                    // context can take a moment to produce the preview frame.
                    paused_preview_deadline = Some(Instant::now() + Duration::from_secs(15));
                    last_pos_ms = position_ms;
                    audio_written_frames = 0;
                    audio_base_ms = position_ms;
                    audio_eof = false;
                    clock_anchored = false;
                    if let Some(ref mut w) = wasapi {
                        w.reset();
                        audio_started = false;
                    }
                    let now = Instant::now();
                    play_clock = now - Duration::from_millis(position_ms);
                    emit(&VideoEvent::Seeked { position_ms });
                }
                VideoCommand::Volume { level } => {
                    if let Some(ref w) = wasapi {
                        w.set_volume(level);
                    }
                }
                VideoCommand::Quit => {
                    quit = true;
                }
            }
        }
        if quit {
            break;
        }
        if !playing {
            if let Some(deadline) = paused_preview_deadline {
                // Pull one preview frame without blocking the command loop so
                // rapid seeks / pause / play / quit stay responsive.
                let mut reached_end = false;
                let frame = if let Some(f) = pending.take() {
                    Some(f)
                } else {
                    match video.try_recv() {
                        FfmpegPoll::Frame { info, data } => Some((info, data)),
                        FfmpegPoll::Eof => {
                            reached_end = true;
                            None
                        }
                        FfmpegPoll::Empty => None,
                    }
                };
                if let Some((info, data)) = frame {
                    match ffmpeg_present_frame(
                        &info,
                        &data,
                        out_w,
                        out_h,
                        &mut frame_buf,
                        &mut seq,
                        &mut last_pos_ms,
                        &mut play_clock,
                        &mut shm,
                        emit,
                    ) {
                        Ok(true) => paused_preview_deadline = None,
                        Ok(false) => {}
                        Err(e) => {
                            emit(&VideoEvent::Error {
                                message: format!("frame conversion failed: {e}"),
                            });
                            return Ok(true);
                        }
                    }
                } else if reached_end {
                    emit(&VideoEvent::Ended);
                    playing = false;
                    at_end = true;
                    paused_preview_deadline = None;
                } else if Instant::now() >= deadline {
                    emit(&VideoEvent::Error {
                        message: "seeking video timed out".into(),
                    });
                    return Ok(true);
                }
            }
            thread::sleep(Duration::from_millis(15));
            continue;
        }

        if audio_started && let Some(ref mut w) = wasapi {
            if !audio_eof {
                pump_ffmpeg_audio(
                    &audio,
                    w,
                    AUDIO_LEAD_MS,
                    &mut audio_written_frames,
                    &mut audio_eof,
                )?;
            }
            let buffered = w.buffered_frames();
            if !audio_eof || buffered > 0 {
                let rate = w.sample_rate().max(1) as u64;
                let played_frames = audio_written_frames.saturating_sub(buffered as u64);
                let played_ms = audio_base_ms + played_frames * 1000 / rate;
                play_clock = Instant::now() - Duration::from_millis(played_ms);
            }
        }

        if pending.is_none() {
            match video.try_recv() {
                FfmpegPoll::Frame { info, data } => pending = Some((info, data)),
                FfmpegPoll::Eof => {
                    if let Some(ref w) = wasapi {
                        let deadline = Instant::now() + Duration::from_millis(400);
                        while w.buffered_frames() > 0 && Instant::now() < deadline {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                    emit(&VideoEvent::Ended);
                    playing = false;
                    at_end = true;
                    paused_preview_deadline = None;
                    continue;
                }
                FfmpegPoll::Empty => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
            }
        }

        let (info, _) = pending.as_ref().unwrap();
        let due = play_clock + Duration::from_millis(info.pts_ms);
        let now = Instant::now();
        if now < due {
            thread::sleep((due - now).min(Duration::from_millis(5)));
            continue;
        }
        if audio_started && now.saturating_duration_since(due) > Duration::from_millis(150) {
            last_pos_ms = info.pts_ms;
            pending = None;
            continue;
        }
        let (info, data) = pending.take().unwrap();
        let pos = info.pts_ms;
        if info.width != out_w || info.height != out_h {
            continue;
        }
        if let Err(e) = convert_nv12_flat_to_bgra(&data, out_w, out_h, info.color, &mut frame_buf) {
            emit(&VideoEvent::Error {
                message: format!("frame conversion failed: {e}"),
            });
            return Ok(true);
        }
        seq += 1;
        last_pos_ms = pos;
        shm.write_frame(out_w, out_h, seq, &frame_buf)?;
        if !dumped_frame
            && pos >= 1000
            && let Some(ref p) = dump_path
        {
            dump_frame_bmp(p, &frame_buf, out_w, out_h);
            dumped_frame = true;
        }
        emit(&VideoEvent::Frame {
            width: out_w,
            height: out_h,
            position_ms: pos,
            seq,
        });
        paused_preview_deadline = None;

        if !audio_started && !clock_anchored {
            if let Some(ref mut w) = wasapi {
                pump_ffmpeg_audio(&audio, w, 120, &mut audio_written_frames, &mut audio_eof)?;
                let deadline = Instant::now() + Duration::from_millis(600);
                while audio_written_frames == 0 && !audio_eof && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                    pump_ffmpeg_audio(&audio, w, 120, &mut audio_written_frames, &mut audio_eof)?;
                }
                if audio_written_frames > 0 {
                    w.start();
                    audio_started = true;
                    if mf_debug {
                        eprintln!("[ffmpeg] audio started (written={audio_written_frames} frames)");
                    }
                    let now = Instant::now();
                    play_clock = now - Duration::from_millis(audio_base_ms);
                } else if audio_eof {
                    wasapi = None;
                }
            }
            if !audio_started {
                play_clock = Instant::now() - Duration::from_millis(pos);
            }
            clock_anchored = true;
        } else if audio_started
            && !audio_eof
            && let Some(ref mut w) = wasapi
        {
            pump_ffmpeg_audio(
                &audio,
                w,
                AUDIO_LEAD_MS,
                &mut audio_written_frames,
                &mut audio_eof,
            )?;
        }
    }
    video.stop();
    audio.stop();
    Ok(true)
}
pub fn run_player(
    path: &str,
    max_w: u32,
    max_h: u32,
    start_ms: u64,
    gpu: bool,
    ffmpeg: Option<String>,
    emit: fn(&VideoEvent),
) -> Result<()> {
    let _mf = MfGuard::init()?;
    let debug = std::env::var_os("LV_MF_DEBUG").is_some();
    // Track whether anything was already sent to the UI. Fallback is only
    // safe before the first event; afterwards a second backend would emit a
    // duplicate Ready or hide a real playback error.
    let emitted = std::cell::Cell::new(false);
    let tracked = |event: &VideoEvent| {
        emitted.set(true);
        emit(event);
    };
    let ffmpeg_path = ffmpeg.as_deref();

    if gpu && let Some(ffmpeg_path) = ffmpeg_path {
        match run_ffmpeg_player(path, ffmpeg_path, max_w, max_h, start_ms, &tracked, true) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(cuda_err) => {
                if emitted.get() {
                    return Err(cuda_err);
                }
                if debug {
                    eprintln!("[ffmpeg] CUDA path failed: {cuda_err:#}");
                }
            }
        }
    }

    match run_media_foundation(path, max_w, max_h, start_ms, gpu, &tracked) {
        Ok(()) => Ok(()),
        Err(mf_err) => {
            if emitted.get() {
                return Err(mf_err);
            }
            if let Some(ffmpeg_path) = ffmpeg_path {
                if debug {
                    eprintln!("[mf] failed before playback, trying software FFmpeg: {mf_err:#}");
                }
                match run_ffmpeg_player(path, ffmpeg_path, max_w, max_h, start_ms, &tracked, false)
                {
                    Ok(true) => return Ok(()),
                    Ok(false) => {}
                    Err(sw_err) => {
                        if emitted.get() {
                            return Err(sw_err);
                        }
                        if debug {
                            eprintln!("[ffmpeg] software path failed: {sw_err:#}");
                        }
                    }
                }
            }
            Err(mf_err)
        }
    }
}

fn run_media_foundation(
    path: &str,
    max_w: u32,
    max_h: u32,
    start_ms: u64,
    gpu: bool,
    emit: &dyn Fn(&VideoEvent),
) -> Result<()> {
    let attrs = unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 3).context("MFCreateAttributes failed")?;
        let attrs = a.context("MFCreateAttributes returned None")?;
        if gpu {
            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            // Advanced video processing inserts the GPU video processor MFT,
            // which performs high-quality scaling (including 4K/8K -> viewer
            // resolution) and HDR/wide-gamut colour conversion to RGB32. Legacy
            // video processing does not scale YUV output reliably and skips HDR
            // tone mapping, so prefer the advanced path.
            let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
        }
        attrs
    };

    let hpath = HSTRING::from(path);
    let reader: IMFSourceReader = unsafe { MFCreateSourceReaderFromURL(&hpath, &attrs) }
        .with_context(|| format!("Media Foundation could not open {path}"))?;

    // Inspect the native video type first so the RGB32 request can carry the
    // target (viewer-sized) frame dimensions for hardware/GPU scaling.
    let native_type = unsafe {
        reader
            .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
            .ok()
    };
    let (native_w, native_h) = native_type
        .as_ref()
        .and_then(|t| unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE).ok() })
        .map(unpack_u64_pair)
        .unwrap_or((0, 0));
    let (fps_num, fps_den) = native_type
        .as_ref()
        .and_then(|t| unsafe { t.GetUINT64(&MF_MT_FRAME_RATE).ok() })
        .map(unpack_u64_pair)
        .unwrap_or((30, 1));
    let frame_interval = if fps_num > 0 && fps_den > 0 {
        Duration::from_secs_f64((fps_den as f64 / fps_num as f64).clamp(1.0 / 120.0, 1.0))
    } else {
        Duration::from_millis(33)
    };
    let planned_size =
        (native_w > 0 && native_h > 0).then(|| fit_within(native_w, native_h, max_w, max_h));

    // Preferred path: let Media Foundation's video processor output RGB32 at
    // the exact viewer resolution. That uses GPU scaling (bicubic-quality)
    // instead of nearest-neighbour sampling, and performs colour management
    // (BT.601/709/2020 matrices, full/limited range and HDR -> SDR tone
    // mapping) on hardware. It is also much faster for 8K sources because
    // only the displayed pixels are transferred back to the CPU.
    let mut nv12 = false;
    let mut configured = false;
    if gpu {
        let rgb_type: IMFMediaType =
            unsafe { MFCreateMediaType().context("MFCreateMediaType failed")? };
        let ok = unsafe {
            rgb_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .is_ok()
                && rgb_type
                    .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                    .is_ok()
                && planned_size.is_none_or(|(pw, ph)| {
                    rgb_type
                        .SetUINT64(&MF_MT_FRAME_SIZE, ((pw as u64) << 32) | ph as u64)
                        .is_ok()
                })
                && reader
                    .SetCurrentMediaType(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        None,
                        &rgb_type,
                    )
                    .is_ok()
        };
        if ok {
            configured = true;
        }
    }
    if !configured {
        // Fallback for decoders/video processors that reject RGB32: request
        // NV12 and convert/scale on the CPU.
        let nv12_type: IMFMediaType =
            unsafe { MFCreateMediaType().context("MFCreateMediaType failed")? };
        let ok = unsafe {
            nv12_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .is_ok()
                && nv12_type
                    .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                    .is_ok()
                && reader
                    .SetCurrentMediaType(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        None,
                        &nv12_type,
                    )
                    .is_ok()
        };
        if ok {
            nv12 = true;
            configured = true;
        }
    }
    if !configured {
        let target_type: IMFMediaType =
            unsafe { MFCreateMediaType().context("MFCreateMediaType failed")? };
        unsafe {
            target_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            target_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader
                .SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    None,
                    &target_type,
                )
                .context("failed to configure RGB32 output on video stream")?;
        }
    }

    let current_type = unsafe {
        reader
            .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
            .context("GetCurrentMediaType failed")?
    };

    let (width, height) = unsafe {
        let packed = current_type
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .context("missing MF_MT_FRAME_SIZE")?;
        unpack_u64_pair(packed)
    };

    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        bail!("unsupported video dimensions: {width}x{height}");
    }

    // Row stride for NV12 output (usually == width; may be padded).
    let mut src_stride = width as usize;
    if nv12 && let Ok(v) = unsafe { current_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) } {
        let signed = v as i32;
        if signed != 0 {
            src_stride = signed.unsigned_abs() as usize;
        }
    }

    let (out_w, out_h) = fit_within(width, height, max_w, max_h);
    if out_w == 0 || out_h == 0 || out_w > MAX_FRAME_WIDTH || out_h > MAX_FRAME_HEIGHT {
        bail!("unsupported output dimensions: {out_w}x{out_h}");
    }
    // Media Foundation may report colour metadata on the native (decoder)
    // type and/or on the NV12 type we negotiated; check both.
    let type_attr = |guid: &GUID| -> Option<u32> {
        unsafe { current_type.GetUINT32(guid).ok() }.or_else(|| {
            native_type
                .as_ref()
                .and_then(|t| unsafe { t.GetUINT32(guid).ok() })
        })
    };
    let matrix_attr = type_attr(&MF_MT_YUV_MATRIX);
    let range_attr = type_attr(&MF_MT_VIDEO_NOMINAL_RANGE);
    let primaries_attr = type_attr(&MF_MT_VIDEO_PRIMARIES);
    let transfer_attr = type_attr(&MF_MT_TRANSFER_FUNCTION);
    let mut seq_header: Option<Vec<u8>> = None;
    if let Some(t) = native_type.as_ref() {
        unsafe {
            if let Ok(sz) =
                t.GetBlobSize(&windows::Win32::Media::MediaFoundation::MF_MT_MPEG_SEQUENCE_HEADER)
            {
                let mut buf = vec![0u8; sz as usize];
                if t.GetBlob(
                    &windows::Win32::Media::MediaFoundation::MF_MT_MPEG_SEQUENCE_HEADER,
                    &mut buf,
                    None,
                )
                .is_ok()
                {
                    seq_header = Some(buf);
                }
            }
        }
    }
    let bitstream_color = seq_header.as_deref().and_then(parse_h264_sps_color);
    let yuv_color = YuvColor::from_attrs(
        matrix_attr,
        range_attr,
        primaries_attr,
        height,
        bitstream_color,
    );
    if std::env::var_os("LV_MF_DEBUG").is_some() {
        eprintln!(
            "[mf] bitstream_color={:?} seq_header_len={:?}",
            bitstream_color,
            seq_header.as_ref().map(|h| h.len())
        );
        let subtype = unsafe { current_type.GetGUID(&MF_MT_SUBTYPE).ok() };
        let native_subtype = native_type
            .as_ref()
            .and_then(|t| unsafe { t.GetGUID(&MF_MT_SUBTYPE).ok() });
        eprintln!(
            "[mf] subtype={} native_subtype={} matrix={:?}->{:?} range={:?}->full={} primaries={:?} transfer={:?}",
            if subtype == Some(MFVideoFormat_NV12) {
                "NV12".to_string()
            } else {
                format!("{subtype:?}")
            },
            if native_subtype == Some(MFVideoFormat_P010) {
                "P010".to_string()
            } else if native_subtype == Some(MFVideoFormat_NV12) {
                "NV12".to_string()
            } else if native_subtype == Some(MFVideoFormat_YUY2) {
                "YUY2".to_string()
            } else if native_subtype == Some(MFVideoFormat_RGB32) {
                "RGB32".to_string()
            } else {
                format!("{native_subtype:?}")
            },
            matrix_attr,
            yuv_color.matrix,
            range_attr,
            yuv_color.full_range,
            primaries_attr,
            transfer_attr,
        );
        eprintln!(
            "[mf] video {}x{} (stride {}) -> output {}x{} ({})",
            width,
            height,
            src_stride,
            out_w,
            out_h,
            if nv12 { "NV12" } else { "RGB32" }
        );
        if let Some((nw, nh)) = (native_w > 0 && native_h > 0).then_some((native_w, native_h)) {
            eprintln!(
                "[mf] native {}x{} -> processor output {}x{}",
                nw, nh, width, height
            );
        }
    }

    let duration_ms = get_duration_ms(&reader);
    let pid = std::process::id();
    let shm_name = format!("Local\\lv_video_shm_{pid}");
    let mut shm = ShmFrameWriter::create(&shm_name)?;

    // ---- Audio setup ----
    // Try to configure the first audio stream for float32 PCM output.
    // If the file has no audio track this is not fatal.
    let mut wasapi: Option<WasapiOutput> = None;
    let mut audio_channels = 2u16;
    {
        // Missing audio track (or an unsupported one) is not fatal: play the
        // video without sound. Keep the `?` inside a closure so failures stay
        // local to this block instead of aborting the whole player.
        let configure_audio = || -> Result<IMFMediaType> {
            unsafe {
                let at = MFCreateMediaType().context("MFCreateMediaType (audio) failed")?;
                at.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                at.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
                reader
                    .SetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, None, &at)
                    .context("SetCurrentMediaType audio failed")?;
                reader
                    .GetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32)
                    .context("GetCurrentMediaType audio failed")
            }
        };
        if let Ok(at) = configure_audio() {
            let sample_rate = unsafe {
                at.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                    .unwrap_or(44100)
            };
            let channels = unsafe { at.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2) as u16 };
            audio_channels = channels;
            // Open WASAPI output (starts paused; playback starts once the
            // endpoint buffer has been prefilled). If it fails (e.g. no audio
            // device), continue without audio.
            match WasapiOutput::open(sample_rate, channels) {
                Ok(w) => wasapi = Some(w),
                Err(e) => {
                    // Non-fatal: video plays without audio.
                    eprintln!("WASAPI init failed (continuing without audio): {e}");
                }
            }
        }
    }

    emit(&VideoEvent::Ready {
        width: out_w,
        height: out_h,
        duration_ms,
        shm_name: shm.name().to_string(),
    });

    // Spawn stdin command reader thread so playback never blocks waiting for commands.
    let (cmd_tx, cmd_rx) = mpsc::channel::<VideoCommand>();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if let Ok(cmd) = serde_json::from_str::<VideoCommand>(&line)
                && cmd_tx.send(cmd).is_err()
            {
                break;
            }
        }
        let _ = cmd_tx.send(VideoCommand::Quit);
    });

    let mut playing = true;
    // True after the last frame was reached. The process stays alive so Play
    // restarts from the beginning and Seek/Stop can display a frame again.
    let mut at_end = false;
    let mut seq = 0u64;
    let mut last_pos_ms = 0u64;
    let mut next_tick = Instant::now();
    // Wall-clock anchor: `play_clock + media_time == when that media time is
    // due`. Video frames are scheduled against it and audio is fed to WASAPI
    // in real time, keeping both in sync.
    let mut play_clock = Instant::now();
    let mut audio_started = false;
    // Media timestamp (ms) of the next audio frame to write to WASAPI. Used to
    // align audio PTS with the video timeline (offset/delayed audio tracks) and
    // to drive the video clock from the audio device's playback position.
    let mut audio_write_pos_ms: Option<u64> = None;
    let mut audio_eof = false;
    let mf_debug = std::env::var_os("LV_MF_DEBUG").is_some();
    let mut frame_buf = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let dump_path = std::env::var_os("LV_MF_DUMP_FRAME").map(std::path::PathBuf::from);
    let mut dumped_frame = false;
    // Discard decoded frames before this PTS (seek/start target accuracy).
    let mut min_pos_ms = 0u64;
    // Used when the viewer restarts a stream at a different quality and wants
    // playback to resume where the previous rendition left off.
    if start_ms > 0 {
        seek_reader(&reader, start_ms);
        last_pos_ms = start_ms;
        min_pos_ms = start_ms;
        play_clock = Instant::now() - Duration::from_millis(start_ms);
    }

    loop {
        // Drain pending commands.
        let mut quit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                VideoCommand::Play => {
                    if at_end {
                        // Replay after the end: seek back to the start and
                        // resume with a fresh clock/audio pipeline.
                        seek_reader(&reader, 0);
                        at_end = false;
                        playing = true;
                        last_pos_ms = 0;
                        min_pos_ms = 0;
                        audio_write_pos_ms = None;
                        audio_eof = false;
                        if let Some(ref mut w) = wasapi {
                            w.reset();
                            audio_started = false;
                        }
                        let now = Instant::now();
                        play_clock = now;
                        next_tick = now;
                        emit(&VideoEvent::State {
                            playing: true,
                            position_ms: 0,
                        });
                    } else if !playing {
                        playing = true;
                        let now = Instant::now();
                        play_clock = now - Duration::from_millis(last_pos_ms);
                        next_tick = now;
                        if let Some(ref mut w) = wasapi
                            && audio_started
                        {
                            w.resume();
                        }
                        emit(&VideoEvent::State {
                            playing: true,
                            position_ms: last_pos_ms,
                        });
                    }
                }
                VideoCommand::Pause => {
                    if playing {
                        playing = false;
                        if let Some(ref mut w) = wasapi {
                            w.pause();
                        }
                        emit(&VideoEvent::State {
                            playing: false,
                            position_ms: last_pos_ms,
                        });
                    }
                }
                VideoCommand::Seek { position_ms } => {
                    seek_reader(&reader, position_ms);
                    at_end = false;
                    last_pos_ms = position_ms;
                    audio_write_pos_ms = None;
                    audio_eof = false;
                    if let Some(ref mut w) = wasapi {
                        w.reset();
                        audio_started = false;
                    }
                    let now = Instant::now();
                    play_clock = now - Duration::from_millis(last_pos_ms);
                    next_tick = now;
                    emit(&VideoEvent::Seeked { position_ms });
                    // Decode one preview frame immediately after seek.
                    if let Some((pos, eof)) = decode_next_frame(
                        &reader,
                        width,
                        height,
                        src_stride,
                        nv12,
                        yuv_color,
                        &mut frame_buf,
                        out_w,
                        out_h,
                        position_ms,
                    )? {
                        if eof {
                            playing = false;
                            at_end = true;
                            emit(&VideoEvent::Ended);
                            continue;
                        }
                        seq += 1;
                        last_pos_ms = pos;
                        play_clock = Instant::now() - Duration::from_millis(pos);
                        shm.write_frame(out_w, out_h, seq, &frame_buf)?;
                        emit(&VideoEvent::Frame {
                            width: out_w,
                            height: out_h,
                            position_ms: pos,
                            seq,
                        });
                    }
                }
                VideoCommand::Volume { level } => {
                    if let Some(ref w) = wasapi {
                        w.set_volume(level);
                    }
                }
                VideoCommand::Quit => {
                    quit = true;
                }
            }
        }
        if quit {
            break;
        }

        if !playing {
            // Poll for Play/Seek/Quit without busy-waiting.
            thread::sleep(Duration::from_millis(15));
            continue;
        }

        // Audio is produced only as fast as WASAPI drains it: top the endpoint
        // buffer up to a small lead and otherwise leave it alone. This replaces
        // the old per-video-frame draining that overproduced and dropped samples.
        if audio_started && let Some(ref mut w) = wasapi {
            if !audio_eof {
                let more = pump_audio(
                    &reader,
                    w,
                    audio_channels,
                    AUDIO_LEAD_MS,
                    &mut audio_write_pos_ms,
                )?;
                if !more {
                    audio_eof = true;
                }
            }
            // Lock the video clock to the audio device's actual playback
            // position (written media time minus frames still queued in
            // WASAPI). This removes long-term drift between the system
            // clock and the audio endpoint clock and keeps lip-sync tight.
            let buffered = w.buffered_frames();
            if (!audio_eof || buffered > 0)
                && let Some(write_pos) = audio_write_pos_ms
            {
                let buffered_ms = buffered as u64 * 1000 / (w.sample_rate().max(1) as u64);
                let played_ms = write_pos.saturating_sub(buffered_ms);
                play_clock = Instant::now() - Duration::from_millis(played_ms);
            }
        }

        let now = Instant::now();
        if now < next_tick {
            thread::sleep((next_tick - now).min(Duration::from_millis(5)));
            continue;
        }

        let decode_min_pos = min_pos_ms;
        min_pos_ms = 0;
        match decode_next_frame(
            &reader,
            width,
            height,
            src_stride,
            nv12,
            yuv_color,
            &mut frame_buf,
            out_w,
            out_h,
            decode_min_pos,
        )? {
            Some((_pos, true)) => {
                // Let the queued audio tail finish before reporting the end.
                if let Some(ref w) = wasapi {
                    let deadline = Instant::now() + Duration::from_millis(400);
                    while w.buffered_frames() > 0 && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                playing = false;
                at_end = true;
                emit(&VideoEvent::Ended);
            }
            Some((pos, false)) => {
                if audio_started {
                    // Frames whose presentation time is already well in the
                    // past relative to the audio clock (slow 4K/60 decode,
                    // long stalls) are skipped instead of shown late, so video
                    // never drifts behind the audio.
                    let due = play_clock + Duration::from_millis(pos);
                    let now = Instant::now();
                    if now.saturating_duration_since(due) > Duration::from_millis(150) {
                        last_pos_ms = pos;
                        next_tick = now;
                        if mf_debug {
                            eprintln!(
                                "[mf {:.2}] drop late frame pos={}ms (late {}ms)",
                                mf_ts(),
                                pos,
                                now.saturating_duration_since(due).as_millis()
                            );
                        }
                        continue;
                    }
                }
                seq += 1;
                last_pos_ms = pos;
                shm.write_frame(out_w, out_h, seq, &frame_buf)?;
                if !dumped_frame
                    && pos >= 1000
                    && let Some(ref p) = dump_path
                {
                    dump_frame_bmp(p, &frame_buf, out_w, out_h);
                    dumped_frame = true;
                }

                emit(&VideoEvent::Frame {
                    width: out_w,
                    height: out_h,
                    position_ms: pos,
                    seq,
                });

                if let Some(ref mut w) = wasapi {
                    if !audio_started {
                        // Prefill the endpoint buffer (aligned to this frame's
                        // presentation time), start audio and anchor the video
                        // clock to the frame PTS.
                        audio_write_pos_ms = Some(pos);
                        let more =
                            pump_audio(&reader, w, audio_channels, 120, &mut audio_write_pos_ms)?;
                        audio_eof = !more;
                        w.start();
                        audio_started = true;
                        let now = Instant::now();
                        play_clock = now - Duration::from_millis(pos);
                        next_tick = now + frame_interval;
                    } else {
                        // Schedule the next frame against the (audio-locked)
                        // wall clock using the frame PTS.
                        next_tick = play_clock + Duration::from_millis(pos) + frame_interval;
                        let now2 = Instant::now();
                        if next_tick + Duration::from_millis(500) < now2 {
                            // Fell far behind (long stall): resync the clock.
                            play_clock = now2 - Duration::from_millis(pos) - frame_interval;
                            next_tick = now2;
                        }
                        if mf_debug {
                            eprintln!(
                                "[mf {:.2}] frame pos={}ms buffered_audio={}ms",
                                mf_ts(),
                                pos,
                                w.buffered_frames() as u64 * 1000 / (w.sample_rate().max(1) as u64)
                            );
                        }
                    }
                } else {
                    next_tick += frame_interval;
                    if next_tick < Instant::now() {
                        next_tick = Instant::now();
                    }
                }
            }
            None => {
                // Transient empty sample; keep polling.
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    Ok(())
}

/// How much decoded audio to keep queued in the WASAPI endpoint buffer.
/// Large enough to ride out scheduling/network jitter, small enough that
/// pause/seek feel immediate.
const AUDIO_LEAD_MS: u64 = 300;

/// Top up the audio endpoint buffer to `AUDIO_LEAD_MS` of queued sound by
/// reading decoded float32 samples from the source reader. Returns immediately
/// when enough audio is already buffered, so WASAPI's real-time drain paces
/// audio production (and with it, the video clock in the main loop).
fn pump_audio(
    reader: &IMFSourceReader,
    wasapi: &mut WasapiOutput,
    channels: u16,
    lead_ms: u64,
    write_pos_ms: &mut Option<u64>,
) -> Result<bool> {
    let channels = channels.max(1) as usize;
    let sample_rate = wasapi.sample_rate().max(1) as u64;
    let lead_frames = (sample_rate * lead_ms / 1000) as u32;
    let mut more = true;
    // Allow a few extra iterations for stale/leading samples dropped during
    // PTS alignment.
    for _ in 0..160 {
        if wasapi.buffered_frames() >= lead_frames {
            break;
        }
        let mut flags = 0u32;
        let mut ts_hns = 0i64;
        let mut sample_opt = None;
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts_hns),
                Some(&mut sample_opt),
            )?;
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            more = false;
            break;
        }
        let Some(sample) = sample_opt else { break };
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        if unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_err() {
            break;
        }
        let total_frames = cur_len as usize / (channels * 4);
        let dur_ms = total_frames as u64 * 1000 / sample_rate;
        let sample_ts = (ts_hns.max(0) as u64) / 10_000;
        let sample_end = sample_ts.saturating_add(dur_ms);
        let target = match *write_pos_ms {
            Some(t) => t,
            None => {
                *write_pos_ms = Some(sample_ts);
                sample_ts
            }
        };
        // 25 ms tolerance: ordinary contiguous samples line up exactly, this
        // only absorbs rounding / AAC priming.
        const TOL_MS: u64 = 25;
        let mut drop_sample = false;
        let mut silence_frames: u64 = 0;
        let mut trim_frames: usize = 0;
        if total_frames == 0 {
            drop_sample = true;
        } else if sample_end + TOL_MS < target {
            // Entirely before the current video timeline position: drop it.
            drop_sample = true;
        } else if sample_ts > target + TOL_MS {
            // Audio starts later than the video timeline: pad with silence so
            // delayed audio tracks stay in sync. Never try to write more than
            // fits in the endpoint buffer right now (the write must not block
            // before playback has started).
            let gap_frames = ((sample_ts - target) * sample_rate / 1000).min(sample_rate * 5);
            let free = wasapi
                .buffer_frames()
                .saturating_sub(wasapi.buffered_frames()) as u64;
            let room = free.saturating_sub(total_frames as u64);
            silence_frames = gap_frames.min(room);
        } else if sample_ts + TOL_MS < target {
            // Sample overlaps the timeline position: skip its stale head.
            let skip_ms = target - sample_ts;
            let f = (skip_ms * sample_rate / 1000) as usize;
            trim_frames = f.min(total_frames.saturating_sub(1));
        }

        let mut wrote_all = true;
        let mut write_err: Option<anyhow::Error> = None;
        if !drop_sample {
            if silence_frames > 0 {
                let zeros = vec![0f32; 4096 * channels];
                let mut remaining = silence_frames;
                while remaining > 0 && wrote_all {
                    let n = remaining.min(4096) as usize;
                    match wasapi.write(&zeros[..n * channels]) {
                        Ok(v) => wrote_all = v,
                        Err(e) => {
                            write_err = Some(e);
                            wrote_all = false;
                        }
                    }
                    remaining -= n as u64;
                }
            }
            if wrote_all {
                let frames_left = total_frames.saturating_sub(trim_frames);
                if frames_left > 0 && !ptr.is_null() {
                    let samples = unsafe {
                        std::slice::from_raw_parts(ptr as *const f32, total_frames * channels)
                    };
                    let slice = &samples[trim_frames * channels..];
                    match wasapi.write(slice) {
                        Ok(v) => wrote_all = v,
                        Err(e) => {
                            write_err = Some(e);
                            wrote_all = false;
                        }
                    }
                    // The sample's PTS defines its end on the media timeline.
                    *write_pos_ms = Some(sample_end.max(target));
                }
            }
        }
        unsafe {
            let _ = buffer.Unlock();
        }
        if let Some(e) = write_err {
            return Err(e);
        }
        if drop_sample {
            continue;
        }
        if !wrote_all {
            break;
        }
    }
    Ok(more)
}

fn mf_ts() -> f64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Debug helper: write a BGRA frame as a 24-bit BMP (`LV_MF_DUMP_FRAME=<path>`).
fn dump_frame_bmp(path: &std::path::Path, bgra: &[u8], w: u32, h: u32) {
    let w = w as usize;
    let h = h as usize;
    let row = w * 4;
    let src_row_bytes = w * 3;
    let dst_row_bytes = (src_row_bytes + 3) & !3;
    let pad = dst_row_bytes - src_row_bytes;
    let img_size = dst_row_bytes * h;
    let mut out = Vec::with_capacity(54 + img_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + img_size) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(img_size as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..h).rev() {
        let src_row = &bgra[y * row..y * row + row];
        for x in 0..w {
            let p = &src_row[x * 4..x * 4 + 4];
            out.push(p[0]);
            out.push(p[1]);
            out.push(p[2]);
        }
        out.resize(out.len() + pad, 0);
    }
    let _ = std::fs::write(path, &out);
}

/// Work out the real row stride and NV12 chroma-plane offset from the decoded
/// buffer size and (when available) the decoder's 2D-buffer pitch.
///
/// Media Foundation decoders pad rows/planes to macroblock alignment: a
/// 1920x1080 frame is stored as 1920x1088 and an 854x480 frame uses an
/// 864-byte row stride, with the chroma plane after the *padded* luma plane.
fn nv12_layout(
    avail: usize,
    w: usize,
    h: usize,
    src_stride: usize,
    pitch_hint: Option<usize>,
) -> Option<(usize, usize)> {
    if w == 0 || h == 0 {
        return None;
    }
    let min_bytes = w.checked_mul(h)?.checked_mul(3)? / 2;
    if avail < min_bytes {
        return None;
    }
    let chroma_rows = h.div_ceil(2);
    let chroma_fits = |stride: usize, rows: usize| -> Option<usize> {
        if stride < w || rows < h {
            return None;
        }
        let base = stride.checked_mul(rows)?;
        let end = base.checked_add(stride.checked_mul(chroma_rows)?)?;
        (end <= avail).then_some(base)
    };
    let align16 = (w + 15) & !15;
    let mut chosen: Option<(usize, usize)> = None;
    // The decoder's 2D buffer pitch is authoritative when it fits.
    if let Some(p) = pitch_hint
        && p >= w
        && p.checked_mul(h)?.checked_mul(3)? / 2 <= avail
    {
        let rows = (avail * 2 / 3) / p;
        if rows >= h && rows <= h + 128 && p.checked_mul(rows)?.checked_mul(3)? / 2 <= avail {
            chosen = Some((p, rows));
        } else {
            chosen = Some((p, h));
        }
    }
    if chosen.is_none() {
        // Prefer a stride that exactly accounts for the buffer as a padded
        // 4:2:0 frame (e.g. 854 -> 864, 1080 -> 1088 rows).
        if avail.is_multiple_of(3) {
            let yuv = avail / 3 * 2;
            for cand in [align16, src_stride.max(w), w] {
                if cand < w || !yuv.is_multiple_of(cand) {
                    continue;
                }
                let rows = yuv / cand;
                if rows >= h && rows <= h + 128 {
                    chosen = Some((cand, rows));
                    break;
                }
            }
        }
    }
    let (stride, rows) = chosen.unwrap_or_else(|| {
        let stride = if src_stride >= w
            && src_stride
                .checked_mul(h)
                .and_then(|v| v.checked_mul(3))
                .is_some_and(|v| v / 2 <= avail)
        {
            src_stride
        } else if align16
            .checked_mul(h)
            .and_then(|v| v.checked_mul(3))
            .is_some_and(|v| v / 2 <= avail)
        {
            align16
        } else {
            w
        };
        let rows = ((avail * 2 / 3) / stride).clamp(h, h + 128);
        (stride, rows)
    });
    if let Some(base) = chroma_fits(stride, rows) {
        return Some((stride, base));
    }
    // Last resort: tightly packed layout with the visible height, only if the
    // full chroma plane actually fits.
    let base = stride.checked_mul(h)?;
    chroma_fits(stride, h).map(|_| (stride, base))
}

#[allow(clippy::too_many_arguments)]
fn decode_next_frame(
    reader: &IMFSourceReader,
    width: u32,
    height: u32,
    src_stride: usize,
    nv12: bool,
    color: YuvColor,
    dst_bgra: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    min_pos_ms: u64,
) -> Result<Option<(u64, bool)>> {
    let mf_debug = std::env::var_os("LV_MF_DEBUG").is_some();
    let mut skipped = 0u32;
    let (sample, timestamp_hns) = loop {
        let mut flags = 0u32;
        let mut timestamp_hns = 0i64;
        let mut sample = None;
        if mf_debug {
            eprintln!("[mf {:.2}] video ReadSample begin", mf_ts());
        }
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp_hns),
                Some(&mut sample),
            )?;
        }
        if mf_debug {
            eprintln!(
                "[mf {:.2}] video ReadSample end flags={flags:#x} ts={}ms sample={}",
                mf_ts(),
                timestamp_hns / 10_000,
                sample.is_some()
            );
        }

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            return Ok(Some((0, true)));
        }

        let Some(sample) = sample else {
            return Ok(None);
        };

        // Media Foundation's fragmented-MP4 seek (and HTTP start position)
        // lands on the fragment/keyframe boundary at or before the requested
        // time, which can be several seconds early (audio fragments are ~10 s,
        // video ~5 s). Discard the frames before the requested position here,
        // without colour-converting them, so playback resumes at the target
        // and doesn't stall later dropping "late" frames.
        let pos_ms = (timestamp_hns.max(0) as u64) / 10_000;
        if pos_ms.saturating_add(50) < min_pos_ms && skipped < 6000 {
            skipped += 1;
            if mf_debug && skipped <= 3 {
                eprintln!(
                    "[mf {:.2}] seek skip pos={pos_ms}ms (target {min_pos_ms}ms)",
                    mf_ts()
                );
            }
            continue;
        }
        if skipped > 0 && mf_debug {
            eprintln!(
                "[mf {:.2}] seek landed pos={pos_ms}ms after skipping {skipped} frames",
                mf_ts()
            );
        }
        break (sample, timestamp_hns);
    };

    // Ask the decoder's original 2D buffer for its real row pitch: MF's
    // MF_MT_DEFAULT_STRIDE can be missing or just the visible width even when
    // the decoder pads rows to a macroblock boundary (854 -> 864), and the
    // copied contiguous NV12 buffer keeps that padded pitch.
    let mut pitch_hint: Option<usize> = None;
    if nv12 && let Ok(mbuf) = unsafe { sample.GetBufferByIndex(0) } {
        if let Ok(b2) = mbuf.cast::<IMF2DBuffer2>() {
            let mut scan = std::ptr::null_mut();
            let mut pitch = 0i32;
            let mut start = std::ptr::null_mut();
            let mut len = 0u32;
            if unsafe {
                b2.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut scan,
                    &mut pitch,
                    &mut start,
                    &mut len,
                )
            }
            .is_ok()
            {
                if mf_debug {
                    eprintln!(
                        "[mf] 2dBuf2 pitch={} len={} scan_start_off={}",
                        pitch,
                        len,
                        scan as isize - start as isize
                    );
                }
                if pitch != 0 {
                    pitch_hint = Some(pitch.unsigned_abs() as usize);
                }
                if let Ok(b1) = mbuf.cast::<IMF2DBuffer>() {
                    let _ = unsafe { b1.Unlock2D() };
                }
            }
        } else if let Ok(b1) = mbuf.cast::<IMF2DBuffer>() {
            let mut scan = std::ptr::null_mut();
            let mut pitch = 0i32;
            if unsafe { b1.Lock2D(&mut scan, &mut pitch) }.is_ok() {
                let len = unsafe { b1.GetContiguousLength().unwrap_or(0) };
                if mf_debug {
                    eprintln!("[mf] 2dBuf pitch={} contig_len={}", pitch, len);
                }
                if pitch != 0 {
                    pitch_hint = Some(pitch.unsigned_abs() as usize);
                }
                let _ = unsafe { b1.Unlock2D() };
            }
        }
    }

    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let mut ptr = std::ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe {
        buffer.Lock(&mut ptr, None, Some(&mut cur_len))?;
    }

    let copy_result = (|| -> Result<()> {
        let w = width as usize;
        let h = (height as usize).max(1);
        let avail = cur_len as usize;
        let (stride, chroma_base) = if nv12 {
            let Some(layout) = nv12_layout(avail, w, h, src_stride, pitch_hint) else {
                bail!(
                    "unexpected NV12 video buffer size: got {avail}, expected >= {}",
                    w * h * 3 / 2
                );
            };
            layout
        } else {
            let row = w * 4;
            if avail < row * h {
                bail!(
                    "unexpected video buffer size: got {avail}, expected >= {}",
                    row * h
                );
            }
            let stride = if src_stride >= row && avail >= src_stride * h {
                src_stride
            } else if avail.is_multiple_of(h) && avail / h >= row {
                avail / h
            } else {
                row
            };
            (stride, 0)
        };
        let slice = unsafe { std::slice::from_raw_parts(ptr, avail) };
        if mf_debug {
            eprintln!(
                "[mf] buffer avail={} w={} h={} stride={} chroma_base={} (packed {}x{h}x1.5={})",
                avail,
                w,
                h,
                stride,
                chroma_base,
                w,
                w * h * 3 / 2
            );
        }
        convert_frame_to_bgra(
            slice,
            w,
            h,
            stride,
            nv12,
            chroma_base,
            color,
            dst_bgra,
            dst_w as usize,
            dst_h as usize,
        )?;
        Ok(())
    })();

    unsafe {
        let _ = buffer.Unlock();
    }
    copy_result?;

    let pos_ms = (timestamp_hns.max(0) as u64) / 10_000;
    Ok(Some((pos_ms, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_h264_sps_vui_colour() {
        // High profile SPS with VUI colour description (BT.709 limited).
        let seq = [
            0x00u8, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28, 0xac, 0xd3, 0x01, 0xe0, 0x08, 0x9f,
            0x97, 0x01, 0x6a, 0x02, 0x02, 0x02, 0x80, 0x00, 0x01, 0xf4, 0x80, 0x00, 0x75, 0x30,
            0x07, 0x8c, 0x18, 0x9c, 0x00, 0x00, 0x01, 0x68, 0xee, 0xbc, 0xb0,
        ];
        let c = parse_h264_sps_color(&seq).expect("sps color");
        assert_eq!(c.matrix, Some(1));
        assert_eq!(c.full_range, Some(false));
    }

    #[test]
    fn color_from_attrs_prefers_mf_then_bitstream() {
        let bs = BitstreamColor {
            matrix: Some(4),
            full_range: Some(true),
            primaries: Some(1),
            transfer: Some(1),
        };
        let c = YuvColor::from_attrs(None, None, None, 1080, Some(bs));
        assert_eq!(c.matrix, YuvMatrix::Bt601);
        assert!(c.full_range);

        let c = YuvColor::from_attrs(Some(1), Some(2), Some(2), 1080, Some(bs));
        assert_eq!(c.matrix, YuvMatrix::Bt709);
        assert!(!c.full_range);

        let c = YuvColor::from_attrs(None, None, None, 1080, None);
        assert_eq!(c.matrix, YuvMatrix::Bt709);
        assert!(!c.full_range);
    }

    #[test]
    fn ffmpeg_helpers_convert_nv12_and_parse_showinfo_pts() {
        let mut src = vec![128u8; 4 * 4 * 3 / 2];
        src[..16].fill(235);
        let mut dst = vec![0u8; 4 * 4 * 4];
        convert_nv12_flat_to_bgra(&src, 4, 4, YuvColor::default(), &mut dst).unwrap();
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            assert!(px[0] >= 250 && px[1] >= 250 && px[2] >= 250, "pixel={px:?}");
        }
        assert!(convert_nv12_flat_to_bgra(&src, 3, 4, YuvColor::default(), &mut dst).is_err());
        assert_eq!(
            parse_showinfo_line(
                "[Parsed_showinfo_3 @ 0x1] n: 1 pts: 17 pts_time:0.017 duration: 16 fmt:nv12 sar:1/1 s:640x360 i:P"
            ),
            Some((17, 640, 360))
        );
        assert_eq!(parse_showinfo_line("no info here"), None);
    }

    #[test]
    fn nv12_layout_handles_odd_and_padded_dimensions() {
        assert!(nv12_layout(0, 0, 0, 0, None).is_none());
        assert!(nv12_layout(10, 4, 4, 4, None).is_none());
        // 3x3 with a padded luma plane (4 rows) and 3-byte stride.
        assert_eq!(nv12_layout(21, 3, 3, 3, None), Some((3, 12)));
        // 5x3 tightly packed has 3 luma + 2 chroma rows.
        assert_eq!(nv12_layout(25, 5, 3, 5, None), Some((5, 15)));
        // Decoder pitch hint wins when it fits (854x480 padded to 864).
        let padded = 864usize * 480 * 3 / 2;
        assert_eq!(
            nv12_layout(padded, 854, 480, 854, Some(864)),
            Some((864, 864 * 480))
        );
        assert!(nv12_layout(usize::MAX, usize::MAX, usize::MAX, 1, None).is_none());
    }

    #[test]
    fn convert_nv12_odd_dimensions_and_rejects_short_buffers() {
        // 3x3 NV12, stride 3, chroma base 12 (padded luma area), Y=235, UV=128.
        let mut src = vec![0u8; 18];
        src[..9].fill(235);
        src[12..18].fill(128);
        let mut dst = vec![0u8; 2 * 2 * 4];
        convert_frame_to_bgra(
            &src,
            3,
            3,
            3,
            true,
            12,
            YuvColor {
                matrix: YuvMatrix::Bt709,
                full_range: false,
            },
            &mut dst,
            2,
            2,
        )
        .unwrap();
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            assert!(px[0] >= 250 && px[1] >= 250 && px[2] >= 250, "pixel={px:?}");
        }

        // Short NV12 / BGRA source and short destination must error, not panic.
        let mut tiny_dst = vec![0u8; 15];
        assert!(
            convert_frame_to_bgra(
                &src,
                3,
                3,
                3,
                true,
                12,
                YuvColor::default(),
                &mut tiny_dst,
                2,
                2
            )
            .is_err()
        );
        let short = vec![0u8; 11];
        assert!(
            convert_frame_to_bgra(
                &short,
                3,
                3,
                3,
                true,
                12,
                YuvColor::default(),
                &mut dst,
                2,
                2
            )
            .is_err()
        );
        let bgra = vec![0u8; 8];
        assert!(
            convert_frame_to_bgra(
                &bgra,
                2,
                2,
                8,
                false,
                0,
                YuvColor::default(),
                &mut dst,
                2,
                2
            )
            .is_err()
        );
        let good = vec![0u8; 16];
        assert!(
            convert_frame_to_bgra(
                &good,
                2,
                2,
                8,
                false,
                0,
                YuvColor::default(),
                &mut dst,
                2,
                2
            )
            .is_ok()
        );
        assert!(
            convert_frame_to_bgra(
                &good,
                0,
                2,
                8,
                false,
                0,
                YuvColor::default(),
                &mut dst,
                2,
                2
            )
            .is_err()
        );
    }
}
