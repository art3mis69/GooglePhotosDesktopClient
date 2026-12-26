//! ICC color profile extraction and sRGB conversion for decoded photos.
//!
//! GPUI renders into an sRGB surface, so embedded wide-gamut profiles
//! (Display P3, Adobe RGB, etc.) need to be converted with color management
//! instead of being interpreted as sRGB. Profiles are read directly from the
//! compressed container before the image crate discards metadata.

use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

const MAX_ICC_BYTES: usize = 4 * 1024 * 1024;

/// Extract an embedded ICC profile from JPEG, PNG, or WebP bytes.
pub fn extract_icc_profile(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 12 {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        extract_icc_from_jpeg(bytes)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        extract_icc_from_png(bytes)
    } else if &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        extract_icc_from_webp(bytes)
    } else {
        None
    }
}

fn extract_icc_from_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 2usize;
    let mut chunks: Vec<(u8, u8, Vec<u8>)> = Vec::new();
    let mut expected_total: Option<u8> = None;
    while pos + 3 <= bytes.len() {
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        // Standalone markers without a length field.
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos.checked_add(seg_len).is_none_or(|end| end > bytes.len()) {
            break;
        }
        let payload = &bytes[pos + 2..pos + seg_len];
        if marker == 0xE2 && payload.len() > 14 && payload.starts_with(b"ICC_PROFILE\0") {
            let seq = payload[12];
            let total = payload[13];
            if total > 0 && seq > 0 && seq <= total {
                if let Some(prev) = expected_total {
                    if prev != total {
                        return None;
                    }
                } else {
                    expected_total = Some(total);
                }
                chunks.push((seq, total, payload[14..].to_vec()));
            }
        }
        pos += seg_len;
    }
    let total = expected_total?;
    if total == 0 || chunks.len() != total as usize {
        return None;
    }
    chunks.sort_by_key(|(seq, _, _)| *seq);
    let mut out = Vec::new();
    for (i, (seq, chunk_total, data)) in chunks.into_iter().enumerate() {
        if seq as usize != i + 1 || chunk_total != total {
            return None;
        }
        if out.len().saturating_add(data.len()) > MAX_ICC_BYTES {
            return None;
        }
        out.extend_from_slice(&data);
    }
    Some(out)
}

fn extract_icc_from_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 8usize;
    while pos.checked_add(12)? <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end.checked_add(4)? > bytes.len() {
            return None;
        }
        if chunk_type == b"iCCP" {
            let data = &bytes[data_start..data_end];
            let nul = data.iter().position(|&b| b == 0)?;
            if nul + 2 > data.len() || data[nul + 1] != 0 {
                return None;
            }
            use flate2::read::ZlibDecoder;
            use std::io::Read;
            let compressed = &data[nul + 2..];
            let mut decoder = ZlibDecoder::new(compressed).take((MAX_ICC_BYTES + 1) as u64);
            let mut profile = Vec::new();
            if decoder.read_to_end(&mut profile).is_err() || profile.len() > MAX_ICC_BYTES {
                return None;
            }
            return Some(profile);
        }
        if chunk_type == b"IEND" {
            break;
        }
        pos = data_end + 4;
    }
    None
}

fn extract_icc_from_webp(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 12usize;
    while pos.checked_add(8)? <= bytes.len() {
        let chunk_type = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end > bytes.len() {
            return None;
        }
        if chunk_type == b"ICCP" {
            if len == 0 || len > MAX_ICC_BYTES {
                return None;
            }
            return Some(bytes[data_start..data_end].to_vec());
        }
        pos = data_end.checked_add(len & 1)?;
    }
    None
}

/// Convert RGBA8 pixels from `profile` to sRGB in place. Returns false when
/// the profile is not an RGB profile, the transform cannot be created, or the
/// buffer does not match the dimensions.
pub fn transform_profile_to_srgb(
    profile: &ColorProfile,
    width: u32,
    height: u32,
    rgba: &mut [u8],
) -> bool {
    if profile.color_space != DataColorSpace::Rgb {
        return false;
    }
    let row_len = match (width as usize).checked_mul(4) {
        Some(n) if n > 0 => n,
        _ => return false,
    };
    let expected = row_len.checked_mul(height as usize);
    if expected != Some(rgba.len()) {
        return false;
    }
    let srgb = ColorProfile::new_srgb();
    let Ok(transform) = profile.create_transform_8bit(
        Layout::Rgba,
        &srgb,
        Layout::Rgba,
        TransformOptions::default(),
    ) else {
        return false;
    };
    let mut out = vec![0u8; rgba.len()];
    for row in 0..height as usize {
        let start = row * row_len;
        let end = start + row_len;
        if transform
            .transform(&rgba[start..end], &mut out[start..end])
            .is_err()
        {
            return false;
        }
    }
    rgba.copy_from_slice(&out);
    true
}

/// Apply an embedded ICC profile (if present) to RGBA8 pixels, converting them
/// to sRGB. Invalid or unsupported profiles leave the pixels untouched.
pub fn color_manage_rgba(source_bytes: &[u8], width: u32, height: u32, rgba: &mut [u8]) {
    let Some(icc) = extract_icc_profile(source_bytes) else {
        return;
    };
    let Ok(profile) = ColorProfile::new_from_slice(&icc) else {
        return;
    };
    let _ = transform_profile_to_srgb(&profile, width, height, rgba);
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    #[test]
    fn extracts_jpeg_icc_chunks_in_order() {
        let mut jpeg = vec![0xFF, 0xD8];
        // APP2 segment: two panes written out of order.
        for (seq, total, data) in [(2u8, 2u8, b"second".as_slice()), (1, 2, b"first")] {
            let mut payload = b"ICC_PROFILE\0".to_vec();
            payload.push(seq);
            payload.push(total);
            payload.extend_from_slice(data);
            let len = (payload.len() + 2) as u16;
            jpeg.extend_from_slice(&[0xFF, 0xE2]);
            jpeg.extend_from_slice(&len.to_be_bytes());
            jpeg.extend_from_slice(&payload);
        }
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(extract_icc_profile(&jpeg).unwrap(), b"firstsecond");
        // Missing chunk must fail safely.
        let truncated = &jpeg[..jpeg.len() - 2 - (b"ICC_PROFILE\0".len() + 2 + 6 + 2) - 2];
        assert!(extract_icc_profile(truncated).is_none());
    }

    #[test]
    fn extracts_png_iccp_profile() {
        let profile = b"fake-icc-profile-data";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(profile).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut data = b"test\0".to_vec();
        data.push(0);
        data.extend_from_slice(&compressed);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(b"iCCP");
        png.extend_from_slice(&data);
        png.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(extract_icc_profile(&png).unwrap(), profile);
    }

    #[test]
    fn extracts_webp_iccp_profile() {
        let profile = b"webp-icc";
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&0u32.to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"ICCP");
        webp.extend_from_slice(&(profile.len() as u32).to_le_bytes());
        webp.extend_from_slice(profile);
        assert_eq!(extract_icc_profile(&webp).unwrap(), profile);
    }

    #[test]
    fn converts_display_p3_to_srgb_and_preserves_alpha() {
        let profile = ColorProfile::new_display_p3();
        let mut rgba = vec![200, 100, 50, 255, 50, 150, 200, 128];
        let original = rgba.clone();
        assert!(transform_profile_to_srgb(&profile, 2, 1, &mut rgba));
        assert_ne!(&rgba[..3], &original[..3]);
        assert_eq!(rgba[3], 255);
        assert_eq!(rgba[7], 128);
    }

    #[test]
    fn invalid_profile_data_is_ignored() {
        let mut rgba = vec![10, 20, 30, 255];
        let before = rgba.clone();
        color_manage_rgba(&[0xFF, 0xD8, 0xFF, 0xD9], 1, 1, &mut rgba);
        assert_eq!(rgba, before);
    }
}
