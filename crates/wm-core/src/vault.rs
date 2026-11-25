//! The encrypted vault file.
//!
//! Layout (JSON): `{ format, version, kdf, wrappedKey, recovery?, payload }`.
//! The master password derives a key-encryption key (Argon2id). It unwraps a random
//! data key, which encrypts the whole `VaultData` with XChaCha20-Poly1305. Changing the
//! password only rewraps the data key.
//!
//! An optional recovery key wraps the same data key a second time. It is 160 random bits
//! shown once to the user (Crockford base32, 8 groups of 4), so the vault can still be
//! opened, and given a new master password, if the password is forgotten.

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
const AAD_RECOVERY: &[u8] = b"watermelon-vault/v1/recovery";
/// Crockford base32: no I, L, O or U, so a written-down key reads back unambiguously.
const RK_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RK_BYTES: usize = 20;
const RK_CHARS: usize = RK_BYTES * 8 / 5;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub format: String,
    pub version: u32,
    pub kdf: KdfParams,
    pub wrapped_key: String,
    /// Older files have none; files without one stay readable by older builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
}

/// The data key wrapped under the recovery key.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    pub kdf: KdfParams,
    pub wrapped_key: String,
    pub created_at: i64,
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
    Ok(Header { format: FORMAT.into(), version: VERSION, kdf, wrapped_key: crypto::b64(&wrapped), recovery: None })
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

fn read_file(path: &Path) -> Result<File> {
    let raw = std::fs::read(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Error::NoVault } else { e.into() })?;
    let file: File = serde_json::from_slice(&raw).map_err(|_| Error::Invalid("The vault file is damaged".into()))?;
    if file.header.format != FORMAT || file.header.version != VERSION {
        return Err(Error::Invalid("Unsupported vault format".into()));
    }
    Ok(file)
}

/// The header alone, readable while locked (it holds no secrets in the clear).
pub fn read_header(path: &Path) -> Result<Header> {
    read_file(path).map(|f| f.header)
}

/// Unwraps a data key; `wrong` is the error a failed unwrap turns into.
fn unwrap_key(secret: &str, kdf: &KdfParams, wrapped_b64: &str, aad: &[u8], wrong: Error) -> Result<Key> {
    let kek = crypto::derive_key(secret, kdf)?;
    let wrapped = crypto::unb64(wrapped_b64)?;
    let key_bytes = crypto::open(&kek, &wrapped, aad).map_err(|_| wrong)?;
    if key_bytes.len() != crypto::KEY_LEN {
        return Err(Error::Crypto);
    }
    let mut data_key = Zeroizing::new([0u8; crypto::KEY_LEN]);
    data_key.copy_from_slice(&key_bytes);
    Ok(data_key)
}

fn open_payload(file: File, data_key: Key) -> Result<(VaultData, Unlocked)> {
    let payload = crypto::unb64(&file.payload)?;
    let plain = Zeroizing::new(crypto::open(&data_key, &payload, AAD_DATA)?);
    let data: VaultData = serde_json::from_slice(&plain)?;
    Ok((data, Unlocked { header: file.header, data_key }))
}

pub fn unlock(path: &Path, password: &str) -> Result<(VaultData, Unlocked)> {
    let file = read_file(path)?;
    let data_key = unwrap_key(password, &file.header.kdf, &file.header.wrapped_key, AAD_KEY, Error::WrongPassword)?;
    open_payload(file, data_key)
}

// ------------------------------------------------------------------ recovery key

/// Canonical form of a recovery key as typed: case, spaces and dashes don't matter, and
/// the letters people confuse with digits (O, I, L) read as 0 and 1.
pub fn normalize_recovery_key(input: &str) -> Option<Zeroizing<String>> {
    let mut out = Zeroizing::new(String::with_capacity(RK_CHARS));
    for c in input.chars() {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c if c.is_ascii_alphanumeric() => c,
            ' ' | '-' | '_' | '\t' | '\n' | '\r' => continue,
            _ => return None,
        };
        if !RK_ALPHABET.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    (out.len() == RK_CHARS).then_some(out)
}

fn new_recovery_key() -> Zeroizing<String> {
    let bytes = Zeroizing::new(crypto::random_bytes::<RK_BYTES>());
    let mut out = Zeroizing::new(String::with_capacity(RK_CHARS));
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in bytes.iter() {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(RK_ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    out
}

/// "ABCD-EFGH-…" for display.
fn group_key(canonical: &str) -> Zeroizing<String> {
    let chars: Vec<char> = canonical.chars().collect();
    Zeroizing::new(chars.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-"))
}

/// Creates (or replaces) the recovery key. Returns it, grouped for display; it is not
/// stored anywhere in the clear and can't be shown again.
pub fn set_recovery(path: &Path, unlocked: &mut Unlocked, data: &VaultData, kdf: KdfParams) -> Result<Zeroizing<String>> {
    let key = new_recovery_key();
    let kek = crypto::derive_key(&key, &kdf)?;
    let wrapped = crypto::seal(&kek, unlocked.data_key.as_ref(), AAD_RECOVERY)?;
    let previous = unlocked.header.recovery.replace(Recovery { kdf, wrapped_key: crypto::b64(&wrapped), created_at: crate::model::now_ms() });
    if let Err(e) = save(path, unlocked, data) {
        unlocked.header.recovery = previous;
        return Err(e);
    }
    Ok(group_key(&key))
}

pub fn remove_recovery(path: &Path, unlocked: &mut Unlocked, data: &VaultData) -> Result<()> {
    let previous = unlocked.header.recovery.take();
    if let Err(e) = save(path, unlocked, data) {
        unlocked.header.recovery = previous;
        return Err(e);
    }
    Ok(())
}

fn recovery_error() -> Error {
    Error::Invalid("That recovery key doesn't open this vault".into())
}

pub fn unlock_with_recovery(path: &Path, recovery_key: &str) -> Result<(VaultData, Unlocked)> {
    let key = normalize_recovery_key(recovery_key).ok_or_else(recovery_error)?;
    let file = read_file(path)?;
    let rec = file.header.recovery.clone().ok_or_else(|| Error::Invalid("This vault has no recovery key".into()))?;
    let data_key = unwrap_key(&key, &rec.kdf, &rec.wrapped_key, AAD_RECOVERY, recovery_error())?;
    open_payload(file, data_key)
}

/// Opens the vault with the recovery key and sets a new master password. The recovery
/// key keeps working; the user can replace it from Settings.
pub fn recover(path: &Path, recovery_key: &str, new_password: &str) -> Result<(VaultData, Unlocked)> {
    recover_with(path, recovery_key, new_password, KdfParams::recommended())
}

pub fn recover_with(path: &Path, recovery_key: &str, new_password: &str, kdf: KdfParams) -> Result<(VaultData, Unlocked)> {
    validate_password(new_password)?;
    let (data, mut unlocked) = unlock_with_recovery(path, recovery_key)?;
    let recovery = unlocked.header.recovery.take();
    unlocked.header = new_header(new_password, &unlocked.data_key, kdf)?;
    unlocked.header.recovery = recovery;
    save(path, &unlocked, &data)?;
    Ok((data, unlocked))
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
    // the recovery key wraps the same data key, so it stays valid
    let recovery = unlocked.header.recovery.take();
    unlocked.header = new_header(new, &unlocked.data_key, KdfParams::recommended())?;
    unlocked.header.recovery = recovery;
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
    fn recovery_key_opens_and_resets_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let mut data = VaultData::default();
        data.hosts.push(Host { id: "h1".into(), label: "prod".into(), ..Default::default() });
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        assert!(read_header(&path).unwrap().recovery.is_none());
        assert!(unlock_with_recovery(&path, "0000-0000-0000-0000-0000-0000-0000-0000").is_err());

        let shown = set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        assert_eq!(shown.len(), RK_CHARS + RK_CHARS / 4 - 1, "8 groups of 4: {}", *shown);
        assert!(read_header(&path).unwrap().recovery.is_some());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&shown.replace('-', "")), "the key itself is never stored");

        // typed sloppily: lower case, spaces instead of dashes, O for 0
        let sloppy = shown.to_lowercase().replace('-', " ").replace('0', "o");
        assert_eq!(unlock_with_recovery(&path, &sloppy).unwrap().0.hosts[0].label, "prod");
        assert!(unlock_with_recovery(&path, "0000-0000-0000-0000-0000-0000-0000-0000").is_err());
        assert!(unlock_with_recovery(&path, "not a key").is_err());

        // changing the master password keeps the recovery key working
        change_password(&path, &mut u, &data, "correct horse", "battery staple").unwrap();
        assert!(unlock_with_recovery(&path, &shown).is_ok());

        // forgot the password: the recovery key sets a new one
        assert!(recover_with(&path, &shown, "short", KdfParams::fast()).is_err());
        let (d, mut u2) = recover_with(&path, &shown, "new master pw", KdfParams::fast()).unwrap();
        assert_eq!(d.hosts.len(), 1);
        assert!(matches!(unlock(&path, "battery staple"), Err(Error::WrongPassword)));
        assert!(unlock(&path, "new master pw").is_ok());
        assert!(unlock_with_recovery(&path, &shown).is_ok());

        // replacing it retires the old one; removing it leaves only the password
        let replaced = set_recovery(&path, &mut u2, &d, KdfParams::fast()).unwrap();
        assert_ne!(*replaced, *shown);
        assert!(unlock_with_recovery(&path, &shown).is_err());
        assert!(unlock_with_recovery(&path, &replaced).is_ok());
        remove_recovery(&path, &mut u2, &d).unwrap();
        assert!(unlock_with_recovery(&path, &replaced).is_err());
        assert!(unlock(&path, "new master pw").is_ok());
    }

    #[test]
    fn recovery_key_normalization() {
        let k = new_recovery_key();
        assert_eq!(k.len(), RK_CHARS);
        assert!(k.bytes().all(|b| RK_ALPHABET.contains(&b)));
        assert_eq!(*normalize_recovery_key(&group_key(&k)).unwrap(), *k);
        assert!(normalize_recovery_key("ABCD").is_none());
        assert!(normalize_recovery_key(&format!("{}U", &k[..RK_CHARS - 1])).is_none(), "U isn't in the alphabet");
        assert!(normalize_recovery_key(&format!("{}!", *k)).is_none());
    }

    #[test]
    fn short_password_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_with(&dir.path().join("v"), "short", &VaultData::default(), KdfParams::fast()).is_err());
    }
}
