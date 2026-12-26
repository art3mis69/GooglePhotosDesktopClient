use chrono::{Datelike, Local, NaiveDateTime, TimeZone};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff",
];

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "webm", "mkv", "avi", "m4v", "3gp", "3g2", "ts", "mts", "m2ts", "mpg", "mpeg",
    "wmv", "flv",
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
        match Local.timestamp_opt(ts, 0).single() {
            Some(dt) => Self {
                year: dt.year(),
                month: dt.month(),
            },
            None => Self {
                year: 1970,
                month: 1,
            },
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
    /// Modification time in nanoseconds since the Unix epoch, used for change
    /// detection so same-second replacements are not missed.
    pub mtime_ns: i64,
}

pub fn scan_folder(root: &Path) -> Vec<ScannedFile> {
    scan_folder_checked(root).0
}

/// Scan a folder and report whether traversal was complete. If any directory
/// or metadata entry could not be read, callers must not delete unseen rows
/// because the scan is partial.
pub fn scan_folder_checked(root: &Path) -> (Vec<ScannedFile>, bool) {
    if !root.exists() {
        return (Vec::new(), false);
    }
    let mut complete = true;
    let mut candidates: Vec<PathBuf> = Vec::new();

    for entry in WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                complete = false;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if media_kind_for_path(path).is_some() {
            candidates.push(path.to_path_buf());
        }
    }

    // Stat files in parallel: on large libraries metadata syscalls dominate
    // the scan and this keeps the UI responsive.
    let complete_flag = AtomicBool::new(complete);
    let results: Vec<ScannedFile> = candidates
        .into_par_iter()
        .filter_map(|path| {
            let kind = media_kind_for_path(&path)?;
            let meta = match std::fs::metadata(&path) {
                Ok(meta) => meta,
                Err(_) => {
                    complete_flag.store(false, Ordering::Relaxed);
                    return None;
                }
            };
            let (mtime, mtime_ns) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| {
                    (
                        d.as_secs().min(i64::MAX as u64) as i64,
                        d.as_nanos().min(i64::MAX as u128) as i64,
                    )
                })
                .unwrap_or((0, 0));
            Some(ScannedFile {
                path,
                folder_root: root.to_path_buf(),
                kind,
                size: meta.len(),
                mtime,
                mtime_ns,
            })
        })
        .collect();

    (results, complete_flag.load(Ordering::Relaxed))
}

pub fn parse_exif_datetime(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\0').trim();
    // EXIF local date/time has no timezone; interpret it in the local timezone
    // so it matches how the UI displays and groups dates.
    for fmt in ["%Y:%m:%d %H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt)
            && let Some(dt) = Local.from_local_datetime(&naive).earliest()
        {
            return Some(dt.timestamp());
        }
    }
    None
}
