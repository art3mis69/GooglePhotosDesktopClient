mod credentials;
pub mod db;
pub mod exif;
pub mod layout;
pub mod media;
pub mod settings;

pub use db::{LibraryDb, ScanStats};
pub use exif::read_exif_date_and_dims;
pub use layout::{
    BAND_HEIGHT, MAX_ASPECT, MIN_ASPECT, MonthAnchor, PlacedTile, WallLayout, compute_wall_layout,
    visible_band_range,
};
pub use media::{
    MediaItem, MediaKind, MonthKey, is_supported_media, media_kind_for_path, scan_folder,
    scan_folder_checked,
};
pub use settings::{AppSettings, GoogleAccount};
