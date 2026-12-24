use crate::media::{MediaKind, media_kind_for_path, parse_exif_datetime};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(Debug, Default, Clone, Copy)]
pub struct MediaMetadata {
    pub exif_date: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Reads EXIF capture date and image dimensions without decoding full pixel buffers.
pub fn read_exif_date_and_dims(path: &Path) -> MediaMetadata {
    let mut meta = MediaMetadata::default();
    let kind = media_kind_for_path(path);
    if kind != Some(MediaKind::Image) {
        return meta;
    }

    if let Ok(size) = imagesize::size(path) {
        if size.width > 0 && size.height > 0 {
            meta.width = Some(size.width as u32);
            meta.height = Some(size.height as u32);
        }
    }

    if let Ok(file) = File::open(path) {
        let mut reader = BufReader::new(file);
        if let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) {
            for tag in [
                exif::Tag::DateTimeOriginal,
                exif::Tag::DateTimeDigitized,
                exif::Tag::DateTime,
            ] {
                if let Some(field) = exif.get_field(tag, exif::In::PRIMARY) {
                    if let Some(ts) = parse_exif_datetime(&field.display_value().to_string()) {
                        meta.exif_date = Some(ts);
                        break;
                    }
                }
            }

            if meta.width.is_none() || meta.height.is_none() {
                if let (Some(w), Some(h)) = (
                    exif.get_field(exif::Tag::PixelXDimension, exif::In::PRIMARY)
                        .and_then(|f| f.value.get_uint(0)),
                    exif.get_field(exif::Tag::PixelYDimension, exif::In::PRIMARY)
                        .and_then(|f| f.value.get_uint(0)),
                ) {
                    if w > 0 && h > 0 {
                        meta.width = Some(w);
                        meta.height = Some(h);
                    }
                }
            }

            // Swap dimensions for EXIF orientations 5..=8 (90/270 deg rotations).
            if let Some(orient) = exif
                .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|f| f.value.get_uint(0))
            {
                if matches!(orient, 5..=8)
                    && let (Some(w), Some(h)) = (meta.width, meta.height)
                {
                    meta.width = Some(h);
                    meta.height = Some(w);
                }
            }
        }
    }

    meta
}

