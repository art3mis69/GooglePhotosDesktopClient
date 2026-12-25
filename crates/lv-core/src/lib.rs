mod credentials;
pub mod db;
pub mod exif;
pub mod layout;
pub mod media;
pub mod path_codec;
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
pub use path_codec::{db_to_path, path_to_db};
pub use settings::{AppSettings, GoogleAccount};

/// True when a stored credential value is still encrypted because it could not
/// be decrypted (for example after the key file was lost).
pub fn is_encrypted_credential(value: &str) -> bool {
    credentials::is_encrypted(value)
}
