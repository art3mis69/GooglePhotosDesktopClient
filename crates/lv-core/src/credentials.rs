//! At-rest encryption for stored Google account credentials.
//!
//! Credential values are encrypted with ChaCha20-Poly1305 and stored with an
//! `enc:v1:` prefix in `settings.json`. A random 256-bit key is stored in
//! `<data dir>/credentials.key`:
//!
//! - **Windows:** the key file is protected with per-user DPAPI, so copying
//!   `settings.json` and `credentials.key` to another user/machine cannot
//!   decrypt the credentials.
//! - **Unix (experimental builds):** the key file is owner-only (`0600`) and
//!   protects against casual exposure of `settings.json` / backups; anyone
//!   with full access to the same OS user account and both files can decrypt.
//!
//! Legacy plaintext settings are transparently migrated on load; failed
//! decryption leaves the stored ciphertext untouched instead of destroying it.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub(crate) const ENC_PREFIX: &str = "enc:v1:";
const KEY_FILE: &str = "credentials.key";
const KEY_LEN: usize = 32;
const AAD: &[u8] = b"GooglePhotosDesktopClient.credentials.v1";
const ENTROPY: &[u8] = b"GooglePhotosDesktopClient.credentials.key.v1";

pub(crate) fn is_encrypted(value: &str) -> bool {
    value.starts_with(ENC_PREFIX)
}

pub(crate) fn encrypt(data_dir: &Path, plaintext: &str) -> Result<String> {
    let key = Zeroizing::new(load_key(data_dir, true)?);
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*key)
        .map_err(|_| anyhow!("invalid credential encryption key"))?;
    let sealing = LessSafeKey::new(unbound);

    let mut nonce_bytes = [0u8; ring::aead::NONCE_LEN];
    getrandom::fill(&mut nonce_bytes)
        .map_err(|e| anyhow!("failed to generate credential nonce: {e:?}"))?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut in_out = Zeroizing::new(plaintext.as_bytes().to_vec());
    sealing
        .seal_in_place_append_tag(nonce, Aad::from(AAD), &mut *in_out)
        .map_err(|_| anyhow!("failed to encrypt credential"))?;

    let mut payload = Vec::with_capacity(nonce_bytes.len() + in_out.len());
    payload.extend_from_slice(&nonce_bytes);
    payload.extend_from_slice(&in_out);
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    Ok(format!("{ENC_PREFIX}{encoded}"))
}

pub(crate) fn decrypt(data_dir: &Path, stored: &str) -> Result<String> {
    let encoded = stored
        .strip_prefix(ENC_PREFIX)
        .ok_or_else(|| anyhow!("credential is not encrypted"))?;
    let payload = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| anyhow!("invalid encrypted credential encoding"))?;
    if payload.len() <= ring::aead::NONCE_LEN {
        bail!("encrypted credential is truncated");
    }
    let key = Zeroizing::new(load_key(data_dir, false)?);
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*key)
        .map_err(|_| anyhow!("invalid credential encryption key"))?;
    let opening = LessSafeKey::new(unbound);

    let (nonce_bytes, ciphertext) = payload.split_at(ring::aead::NONCE_LEN);
    let mut nonce_arr = [0u8; ring::aead::NONCE_LEN];
    nonce_arr.copy_from_slice(nonce_bytes);
    let nonce = Nonce::assume_unique_for_key(nonce_arr);

    let mut in_out = Zeroizing::new(ciphertext.to_vec());
    let plaintext = opening
        .open_in_place(nonce, Aad::from(AAD), &mut in_out)
        .map_err(|_| anyhow!("could not decrypt credential"))?;
    std::str::from_utf8(plaintext)
        .map(str::to_owned)
        .map_err(|_| anyhow!("decrypted credential is not valid UTF-8"))
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(KEY_FILE)
}

fn read_key(data_dir: &Path) -> Result<Option<[u8; KEY_LEN]>> {
    let path = key_path(data_dir);
    let stored = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to read credential key {}", path.display()));
        }
    };
    let raw =
        Zeroizing::new(platform_unprotect(&stored).context("failed to unprotect credential key")?);
    if raw.len() != KEY_LEN {
        bail!("credential key has an unexpected length");
    }
    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(&raw);
    Ok(Some(key))
}

/// Remove abandoned key temp files older than an hour. Fresh temp files may
/// belong to another process currently creating the key, so leave those alone.
/// Publish a prepared temp file without clobbering an existing key. Returns
/// false when another process won the creation race.
#[cfg(windows)]
fn publish_key_temp(tmp: &Path, path: &Path) -> Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    use windows::core::PCWSTR;
    if path.exists() {
        return Ok(false);
    }
    let from: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    match unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    } {
        Ok(()) => Ok(true),
        Err(e) if matches!(e.code().0 as u32, 5 | 80 | 183) && path.exists() => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to publish {}", path.display())),
    }
}

#[cfg(not(windows))]
fn publish_key_temp(tmp: &Path, path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    match std::fs::rename(tmp, path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to publish {}", path.display())),
    }
}

fn cleanup_stale_key_temps(data_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    let prefix = format!(".{KEY_FILE}.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with(".tmp") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(3600));
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn load_key(data_dir: &Path, create: bool) -> Result<[u8; KEY_LEN]> {
    cleanup_stale_key_temps(data_dir);
    if let Some(key) = read_key(data_dir)? {
        return Ok(key);
    }
    if !create {
        bail!("credential encryption key is missing");
    }

    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("failed to create {}", data_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
    }

    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(&mut *key).map_err(|e| anyhow!("failed to generate credential key: {e:?}"))?;
    let stored = platform_protect(&*key).context("failed to protect credential key")?;

    let path = key_path(data_dir);
    // Write the protected key to a private temp file, then atomically publish
    // it with a non-overwriting hard link so concurrent readers never see a
    // partially written key file.
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = data_dir.join(format!(
        ".{}.{}.{}.{}.tmp",
        KEY_FILE,
        std::process::id(),
        nanos,
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_result = (|| -> Result<()> {
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        file.write_all(&stored)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.flush()
            .with_context(|| format!("failed to flush {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", tmp.display()))?;
        drop(file);
        match std::fs::hard_link(&tmp, &path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Another process created the key concurrently; use that one.
                read_key(data_dir)?
                    .ok_or_else(|| anyhow!("credential encryption key is missing"))?;
                Ok(())
            }
            Err(_) => {
                // Filesystems such as FAT/exFAT/network shares may not support
                // hard links. Atomically publish the already-synced temp file
                // without clobbering a key another process may have created.
                if publish_key_temp(&tmp, &path)? {
                    Ok(())
                } else {
                    read_key(data_dir)?
                        .ok_or_else(|| anyhow!("credential encryption key is missing"))?;
                    Ok(())
                }
            }
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    write_result?;
    if path.exists() && read_key(data_dir)?.is_some() {
        // If our hard link won, return our generated key; if another process
        // won the race, read_key currently holds the other key, so verify:
        // our key is only correct when the published file decrypts to it.
        let published =
            read_key(data_dir)?.ok_or_else(|| anyhow!("credential encryption key is missing"))?;
        if published == *key {
            return Ok(*key);
        }
        return Ok(published);
    }
    Err(anyhow!("credential encryption key is missing"))
}

#[cfg(windows)]
fn platform_protect(secret: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    use windows::core::PCWSTR;

    let input = CRYPT_INTEGER_BLOB {
        cbData: secret.len() as u32,
        pbData: secret.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy as *const _),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| anyhow!("Windows DPAPI protect failed: {e}"))?;
        let result = if output.pbData.is_null() {
            Err(anyhow!("Windows DPAPI returned empty data"))
        } else {
            Ok(std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec())
        };
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        result
    }
}

#[cfg(windows)]
fn platform_unprotect(stored: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: stored.len() as u32,
        pbData: stored.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy as *const _),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| anyhow!("Windows DPAPI unprotect failed: {e}"))?;
        let result = if output.pbData.is_null() {
            Err(anyhow!("Windows DPAPI returned empty data"))
        } else {
            Ok(std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec())
        };
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        result
    }
}

#[cfg(not(windows))]
fn platform_protect(secret: &[u8]) -> Result<Vec<u8>> {
    Ok(secret.to_vec())
}

#[cfg(not(windows))]
fn platform_unprotect(stored: &[u8]) -> Result<Vec<u8>> {
    Ok(stored.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_roundtrip_and_tamper_detection() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted = encrypt(dir.path(), "Token=supersecret-value").unwrap();
        assert!(encrypted.starts_with(ENC_PREFIX));
        assert!(!encrypted.contains("supersecret"));
        assert_eq!(
            decrypt(dir.path(), &encrypted).unwrap(),
            "Token=supersecret-value"
        );
        assert!(dir.path().join(KEY_FILE).exists());

        let mut payload = base64::engine::general_purpose::STANDARD
            .decode(encrypted.strip_prefix(ENC_PREFIX).unwrap())
            .unwrap();
        *payload.last_mut().unwrap() ^= 0x01;
        let tampered = format!(
            "{ENC_PREFIX}{}",
            base64::engine::general_purpose::STANDARD.encode(payload)
        );
        assert!(decrypt(dir.path(), &tampered).is_err());
    }

    #[test]
    fn decryption_fails_without_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted = encrypt(dir.path(), "secret").unwrap();
        std::fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        assert!(decrypt(dir.path(), &encrypted).is_err());
        // Decryption must not silently create a new key.
        assert!(!dir.path().join(KEY_FILE).exists());
    }

    #[test]
    fn publish_key_temp_does_not_clobber_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.key");
        let published = dir.path().join("published.key");
        let tmp_existing = dir.path().join("one.tmp");
        let tmp_new = dir.path().join("two.tmp");
        std::fs::write(&existing, b"existing").unwrap();
        std::fs::write(&tmp_existing, b"new").unwrap();
        std::fs::write(&tmp_new, b"new").unwrap();
        assert!(!publish_key_temp(&tmp_existing, &existing).unwrap());
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing");
        assert!(tmp_existing.exists());
        assert!(publish_key_temp(&tmp_new, &published).unwrap());
        assert_eq!(std::fs::read(&published).unwrap(), b"new");
        assert!(!tmp_new.exists());
    }

    #[test]
    fn stale_key_temp_files_are_cleaned_but_fresh_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(".credentials.key.1.2.3.tmp");
        let fresh = dir.path().join(".credentials.key.1.2.4.tmp");
        std::fs::write(&stale, b"old").unwrap();
        std::fs::write(&fresh, b"new").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(2 * 3600);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&stale)
            .unwrap();
        f.set_modified(old_time).unwrap();
        drop(f);
        cleanup_stale_key_temps(dir.path());
        assert!(!stale.exists());
        assert!(fresh.exists());
    }
}
