//! The encrypted vault file.
//!
//! Layout (JSON): `{ format, version, kdf, wrappedKey, payload }`.
//! The master password derives a key-encryption key (Argon2id). It unwraps a random
//! data key, which encrypts the whole `VaultData` with XChaCha20-Poly1305. Changing the
//! password only rewraps the data key.

use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{self, KdfParams, Key};
use crate::error::{Error, Result};
use crate::model::VaultData;
use crate::paths::write_private;

const FORMAT: &str = "watermelon-vault";
const VERSION: u32 = 1;
const AAD_KEY: &[u8] = b"watermelon-vault/v1/key";
const AAD_DATA: &[u8] = b"watermelon-vault/v1/data";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub format: String,
    pub version: u32,
    pub kdf: KdfParams,
    pub wrapped_key: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    #[serde(flatten)]
    header: Header,
    payload: String,
}

/// An unlocked vault: the header (to rewrite the file) and the data key.
pub struct Unlocked {
    pub header: Header,
    pub data_key: Key,
}

pub fn exists(path: &Path) -> bool {
    path.is_file()
}

pub fn validate_password(password: &str) -> Result<()> {
    if password.chars().count() < 8 {
        return Err(Error::Invalid("The master password needs at least 8 characters".into()));
    }
    Ok(())
}

fn new_header(password: &str, data_key: &Key, kdf: KdfParams) -> Result<Header> {
    let kek = crypto::derive_key(password, &kdf)?;
    let wrapped = crypto::seal(&kek, data_key.as_ref(), AAD_KEY)?;
    Ok(Header { format: FORMAT.into(), version: VERSION, kdf, wrapped_key: crypto::b64(&wrapped) })
}

pub fn create(path: &Path, password: &str, data: &VaultData) -> Result<Unlocked> {
    create_with(path, password, data, KdfParams::recommended())
}

pub fn create_with(path: &Path, password: &str, data: &VaultData, kdf: KdfParams) -> Result<Unlocked> {
    if exists(path) {
        return Err(Error::VaultExists);
    }
    validate_password(password)?;
    let data_key = crypto::random_key();
    let header = new_header(password, &data_key, kdf)?;
    let unlocked = Unlocked { header, data_key };
    save(path, &unlocked, data)?;
    Ok(unlocked)
}

pub fn unlock(path: &Path, password: &str) -> Result<(VaultData, Unlocked)> {
    let raw = std::fs::read(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Error::NoVault } else { e.into() })?;
    let file: File = serde_json::from_slice(&raw).map_err(|_| Error::Invalid("The vault file is damaged".into()))?;
    if file.header.format != FORMAT || file.header.version != VERSION {
        return Err(Error::Invalid("Unsupported vault format".into()));
    }
    let kek = crypto::derive_key(password, &file.header.kdf)?;
    let wrapped = crypto::unb64(&file.header.wrapped_key)?;
    let key_bytes = crypto::open(&kek, &wrapped, AAD_KEY).map_err(|_| Error::WrongPassword)?;
    if key_bytes.len() != crypto::KEY_LEN {
        return Err(Error::Crypto);
    }
    let mut data_key = Zeroizing::new([0u8; crypto::KEY_LEN]);
    data_key.copy_from_slice(&key_bytes);
    let payload = crypto::unb64(&file.payload)?;
    let plain = crypto::open(&data_key, &payload, AAD_DATA)?;
    let data: VaultData = serde_json::from_slice(&plain)?;
    Ok((data, Unlocked { header: file.header, data_key }))
}

pub fn save(path: &Path, unlocked: &Unlocked, data: &VaultData) -> Result<()> {
    let plain = Zeroizing::new(serde_json::to_vec(data)?);
    let sealed = crypto::seal(&unlocked.data_key, &plain, AAD_DATA)?;
    let file = File { header: unlocked.header.clone(), payload: crypto::b64(&sealed) };
    write_private(path, &serde_json::to_vec(&file)?)?;
    Ok(())
}

/// Checks `old`, then rewraps the data key under `new`.
pub fn change_password(path: &Path, unlocked: &mut Unlocked, data: &VaultData, old: &str, new: &str) -> Result<()> {
    validate_password(new)?;
    let kek = crypto::derive_key(old, &unlocked.header.kdf)?;
    let wrapped = crypto::unb64(&unlocked.header.wrapped_key)?;
    crypto::open(&kek, &wrapped, AAD_KEY).map_err(|_| Error::WrongPassword)?;
    unlocked.header = new_header(new, &unlocked.data_key, KdfParams::recommended())?;
    save(path, unlocked, data)
}

/// Verifies the master password without changing anything.
pub fn check_password(unlocked: &Unlocked, password: &str) -> Result<()> {
    let kek = crypto::derive_key(password, &unlocked.header.kdf)?;
    let wrapped = crypto::unb64(&unlocked.header.wrapped_key)?;
    crypto::open(&kek, &wrapped, AAD_KEY).map(|_| ()).map_err(|_| Error::WrongPassword)
}

/// A self-contained encrypted backup protected by its own password.
pub fn export_backup(data: &VaultData, password: &str) -> Result<Vec<u8>> {
    validate_password(password)?;
    let data_key = crypto::random_key();
    let header = new_header(password, &data_key, KdfParams::recommended())?;
    let plain = Zeroizing::new(serde_json::to_vec(data)?);
    let sealed = crypto::seal(&data_key, &plain, AAD_DATA)?;
    Ok(serde_json::to_vec(&File { header, payload: crypto::b64(&sealed) })?)
}

pub fn import_backup(bytes: &[u8], password: &str) -> Result<VaultData> {
    let dir = tempfile_dir()?;
    let path = dir.join("backup.wmv");
    write_private(&path, bytes)?;
    let res = unlock(&path, password).map(|(d, _)| d);
    let _ = std::fs::remove_dir_all(&dir);
    res
}

fn tempfile_dir() -> Result<std::path::PathBuf> {
    let d = std::env::temp_dir().join(format!("wm-backup-{}", crypto::b64(&crypto::random_bytes::<6>()).replace(['/', '+', '='], "_")));
    std::fs::create_dir_all(&d)?;
    crate::paths::restrict_dir(&d)?;
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Host;

    #[test]
    fn create_unlock_change_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let mut data = VaultData::default();
        data.hosts.push(Host { id: "h1".into(), label: "prod".into(), ..Default::default() });
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        assert!(matches!(create_with(&path, "correct horse", &data, KdfParams::fast()), Err(Error::VaultExists)));
        assert!(matches!(unlock(&path, "wrong password"), Err(Error::WrongPassword)));
        let (d2, _) = unlock(&path, "correct horse").unwrap();
        assert_eq!(d2.hosts[0].label, "prod");
        change_password(&path, &mut u, &d2, "correct horse", "battery staple").unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        assert_eq!(unlock(&path, "battery staple").unwrap().0.hosts.len(), 1);
        // the file never contains the plaintext
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("prod"));
    }

    #[test]
    fn short_password_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_with(&dir.path().join("v"), "short", &VaultData::default(), KdfParams::fast()).is_err());
    }
}
