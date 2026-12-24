use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff",
];

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "webm", "mkv", "avi", "m4v", "3gp", "3g2", "ts", "mts", "m2ts", "mpg",
    "mpeg", "wmv", "flv",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Image,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
        }
    }

    pub fn from_db(s: &str) -> Self {
        if s == "video" {
            MediaKind::Video
        } else {
            MediaKind::Image
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MonthKey {
    pub year: i32,
    pub month: u32,
}

impl MonthKey {
    pub fn from_timestamp(ts: i64) -> Self {
        let dt = Utc
            .timestamp_opt(ts, 0)
            .single()
            .unwrap_or_else(Utc::now);
        Self {
            year: dt.year(),
            month: dt.month(),
        }
    }

    pub fn label(self) -> String {
        let name = match self.month {
            1 => "Jan",
            2 => "Feb",
            3 => "Mar",
            4 => "Apr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Aug",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            12 => "Dec",
            _ => "???",
        };
        format!("{name} {}", self.year)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: i64,
    pub path: PathBuf,
    pub folder_root: PathBuf,
    pub kind: MediaKind,
    pub size: u64,
    /// File modification timestamp in Unix seconds.
    pub mtime: i64,
    /// Best display timestamp (EXIF date if available, otherwise mtime).
    pub display_date: i64,
    /// Optional EXIF capture timestamp in Unix seconds.
    pub exif_date: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Whether background EXIF/dimension inspection has been attempted.
    pub metadata_checked: bool,
}

impl MediaItem {
    pub fn month_key(&self) -> MonthKey {
        MonthKey::from_timestamp(self.display_date)
    }

    pub fn aspect_ratio(&self) -> f32 {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => w as f32 / h as f32,
            _ => match self.kind {
                MediaKind::Video => 16.0 / 9.0,
                MediaKind::Image => 4.0 / 3.0,
            },
        }
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string()
    }
}

pub fn media_kind_for_path(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        Some(MediaKind::Image)
    } else if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

pub fn is_supported_media(path: &Path) -> bool {
    media_kind_for_path(path).is_some()
}

pub fn is_heic_like(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "heic" | "heif"))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub path: PathBuf,
    pub folder_root: PathBuf,
    pub kind: MediaKind,
    pub size: u64,
    pub mtime: i64,
}

pub fn scan_folder(root: &Path) -> Vec<ScannedFile> {
    let mut results = Vec::new();
    if !root.exists() {
        return results;
    }

    for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(kind) = media_kind_for_path(path) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        results.push(ScannedFile {
            path: path.to_path_buf(),
            folder_root: root.to_path_buf(),
            kind,
            size: meta.len(),
            mtime,
        });
    }

    results
}

pub fn parse_exif_datetime(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_matches('"');
    // Standard EXIF format: "YYYY:MM:DD HH:MM:SS"
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y:%m:%d %H:%M:%S") {
        let dt: DateTime<Utc> = Utc.from_utc_datetime(&naive);
        return Some(dt.timestamp());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        let dt: DateTime<Utc> = Utc.from_utc_datetime(&naive);
        return Some(dt.timestamp());
    }
    None
}

