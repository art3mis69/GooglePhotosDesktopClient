//! Lossless string encoding for filesystem paths stored in SQLite and item keys.
//!
//! Valid UTF-8 paths remain unchanged so existing databases and tag keys stay
//! compatible. Paths containing non-UTF-8 data are prefixed and hex-encoded so
//! distinct OS paths never collapse to the same lossy string.

use std::path::{Path, PathBuf};

const ESCAPED_PREFIX: &str = "gpdc-b64:";

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(unix)]
fn os_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(windows)]
fn os_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let mut out = Vec::new();
    for unit in path.as_os_str().encode_wide() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[cfg(windows)]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(PathBuf::from(OsString::from_wide(&units)))
}

#[cfg(not(any(unix, windows)))]
fn os_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(not(any(unix, windows)))]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// Encode a path for storage in a SQLite TEXT column or item key.
pub fn path_to_db(path: &Path) -> String {
    if let Some(text) = path.to_str()
        && !text.starts_with(ESCAPED_PREFIX)
    {
        return text.to_string();
    }
    format!("{ESCAPED_PREFIX}{}", hex_encode(&os_bytes(path)))
}

/// Decode a path previously encoded with [`path_to_db`].
pub fn db_to_path(value: &str) -> PathBuf {
    if let Some(hex) = value.strip_prefix(ESCAPED_PREFIX)
        && let Some(bytes) = hex_decode(hex)
        && let Some(path) = bytes_to_path(bytes)
    {
        return path;
    }
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_utf8_and_prefix_like_paths() {
        for raw in [
            "C:\\photos\\a.jpg",
            "/home/user/photo.jpg",
            "gpdc-b64:literal",
        ] {
            let path = PathBuf::from(raw);
            assert_eq!(db_to_path(&path_to_db(&path)), path);
        }
    }

    #[cfg(unix)]
    #[test]
    fn round_trips_non_utf8_unix_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(OsString::from_vec(vec![
            b'/', b'b', b'a', b'd', 0xff, b'.', b'j', b'p', b'g',
        ]));
        assert!(path.to_str().is_none());
        let encoded = path_to_db(&path);
        assert!(encoded.starts_with(ESCAPED_PREFIX));
        assert_eq!(db_to_path(&encoded), path);
    }

    #[cfg(windows)]
    #[test]
    fn round_trips_unpaired_surrogate_windows_path() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let path = PathBuf::from(OsString::from_wide(&[b'C' as u16, b':' as u16, 0xD800]));
        assert!(path.to_str().is_none());
        let encoded = path_to_db(&path);
        assert!(encoded.starts_with(ESCAPED_PREFIX));
        assert_eq!(db_to_path(&encoded), path);
    }
}
