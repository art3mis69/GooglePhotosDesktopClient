pub mod ipc;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{
    ShmFrameReader, ShmFrameWriter, WasapiOutput, extract_thumbnail, open_in_default_app,
    pick_executable, pick_folder, pick_subtitle_file, process_alive, reveal_in_explorer,
};

#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::{
    ShmFrameReader, ShmFrameWriter, WasapiOutput, extract_thumbnail, open_in_default_app,
    pick_executable, pick_folder, pick_subtitle_file, process_alive, reveal_in_explorer,
};

/// Raw BGRA or RGBA bitmap buffer returned from shell thumbnail extraction or image decoding.
#[derive(Debug, Clone)]
pub struct BitmapFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA8 pixels (`width * height * 4` bytes).
    pub bgra: Vec<u8>,
}

/// Downscale a BGRA frame to fit within `max_dim` (preserving aspect ratio)
/// using SIMD-accelerated Lanczos3 resampling. Frames already within the limit
/// are returned unchanged.
pub fn resize_bitmap_frame(frame: BitmapFrame, max_dim: u32) -> anyhow::Result<BitmapFrame> {
    use anyhow::bail;
    use fast_image_resize::{PixelType, Resizer, images::Image};

    let max_dim = max_dim.max(1);
    let w = frame.width;
    let h = frame.height;
    if w == 0 || h == 0 {
        bail!("invalid bitmap dimensions");
    }
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("bitmap dimensions overflow"))?;
    if frame.bgra.len() < expected {
        bail!("bitmap buffer is smaller than its dimensions");
    }
    if w <= max_dim && h <= max_dim {
        return Ok(frame);
    }
    let scale = max_dim as f64 / w.max(h) as f64;
    let dst_w = ((w as f64 * scale).round() as u32).max(1);
    let dst_h = ((h as f64 * scale).round() as u32).max(1);
    let mut src_bgra = frame.bgra;
    src_bgra.truncate(expected);
    let src = Image::from_vec_u8(w, h, src_bgra, PixelType::U8x4)
        .map_err(|e| anyhow::anyhow!("could not prepare image for resizing: {e}"))?;
    let mut dst = Image::new(dst_w, dst_h, PixelType::U8x4);
    let mut resizer = Resizer::new();
    resizer
        .resize(&src, &mut dst, None)
        .map_err(|e| anyhow::anyhow!("could not resize bitmap frame: {e}"))?;
    Ok(BitmapFrame {
        width: dst_w,
        height: dst_h,
        bgra: dst.into_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_bitmap_frame_preserves_aspect_ratio() {
        let w = 8u32;
        let h = 4u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let out = resize_bitmap_frame(
            BitmapFrame {
                width: w,
                height: h,
                bgra,
            },
            4,
        )
        .unwrap();
        assert_eq!((out.width, out.height), (4, 2));
        assert_eq!(out.bgra.len(), (4 * 2 * 4) as usize);
        assert_eq!(&out.bgra[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn resize_bitmap_frame_keeps_small_frames() {
        let frame = BitmapFrame {
            width: 4,
            height: 2,
            bgra: vec![1; 4 * 2 * 4],
        };
        let out = resize_bitmap_frame(frame, 16).unwrap();
        assert_eq!((out.width, out.height), (4, 2));
        assert_eq!(out.bgra.len(), 32);
    }
}
