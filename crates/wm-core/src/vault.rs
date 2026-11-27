//! The encrypted vault file.
//!
//! Format v2 (JSON): `{ format, version: 2, kdf, wrappedKey, recovery?, saveId, payload, sync? }`.
//! - The master password derives a key-encryption key (Argon2id). It wraps a random data
//!   key, which encrypts `VaultData` (`payload`) and, apart from it, this device's sync
//!   membership (`sync`) with XChaCha20-Poly1305.
//! - Both bind the header as additional data: the format, the KDF parameters and salts,
//!   and the recovery public key. A header edited, or swapped in from another file, makes
//!   the vault refuse to open instead of, say, sealing future data keys to someone else's
//!   recovery key.
//! - Both also bind `saveId`, random for every save, and the payload binds whether a `sync`
//!   blob is there: an older sync blob can't be put next to today's payload, and removing
//!   it reads as damage.
//! - Changing the password, recovering, and replacing or removing the recovery key all
//!   rotate the data key. An old copy of the file (a snapshot, a backup) together with an
//!   old password or a removed recovery key opens that old copy only, never today's data.
//!   (Exception, see below: a recovery key carried over from v1.)
//!
//! The optional recovery key is 160 random bits plus a checksum, shown once to the user
//! (Crockford base32, 9 groups of 4). It derives an X25519 key pair (Argon2id → clamped
//! scalar); only the public key is stored. Every new data key is sealed to it (ephemeral
//! X25519 → HKDF-SHA256 → XChaCha20-Poly1305), so rotations don't need the recovery key.
//! Making a key is two steps (`recovery_prepare`, `recovery_commit`): the old key stays
//! valid until the user has seen the new one.
//!
//! Format v1 (read only) wrapped one long-lived data key under the password and under the
//! recovery key, and bound nothing. It is rewritten as v2 on the first unlock that may
//! write; if that can't be done (or the new file doesn't check out), the session goes on
//! from the v1 file, untouched. A v1 recovery key can't become a key pair until it is
//! typed, so it is carried over as a *legacy* recovery: its v1 wrap of the old v1 data key
//! stays in the header, and the key pair is derived from that old data key. Caveat: an old
//! v1 copy of the file and the password of that time also reach the old data key, and so
//! today's data, until the recovery key is replaced or used (`recovery_legacy`). Recovering
//! with it upgrades it to the plain v2 form; the key the user wrote down doesn't change.
//!
//! Backups have their own format (`watermelon-backup`) and additional data, so a backup
//! can't pass for a vault or the other way round. Older backups (v1 vault files) still
//! import.

use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{self, KdfParams, Key, LockedKey, Transcript};
use crate::error::{Error, Result};
use crate::model::VaultData;
use crate::paths::write_private;

const FORMAT: &str = "watermelon-vault";
const VERSION: u32 = 2;

// v1, read only.
const V1: u32 = 1;
const V1_AAD_KEY: &[u8] = b"watermelon-vault/v1/key";
const V1_AAD_DATA: &[u8] = b"watermelon-vault/v1/data";
const V1_AAD_RECOVERY: &[u8] = b"watermelon-vault/v1/recovery";

// v2: each use of a key gets its own domain.
const D_KEY: &[u8] = b"watermelon-vault/v2/key";
const D_HEADER: &[u8] = b"watermelon-vault/v2.1/header";
const D_DATA: &[u8] = b"watermelon-vault/v2.1/data";
const D_SYNC: &[u8] = b"watermelon-vault/v2.1/sync";
const D_RECOVERY: &[u8] = b"watermelon-vault/v2/recovery";
const D_LEGACY_SEED: &[u8] = b"watermelon-vault/v2/legacy-recovery-seed";
// The first v2 layout (no `save_id`), read only.
const D_HEADER_R0: &[u8] = b"watermelon-vault/v2/header";
const D_DATA_R0: &[u8] = b"watermelon-vault/v2/data";
const D_SYNC_R0: &[u8] = b"watermelon-vault/v2/sync";

const BACKUP_FORMAT: &str = "watermelon-backup";
const BACKUP_VERSION: u32 = 2;
const D_BACKUP_HEADER: &[u8] = b"watermelon-backup/v2/header";
const D_BACKUP_KEY: &[u8] = b"watermelon-backup/v2/key";
const D_BACKUP_DATA: &[u8] = b"watermelon-backup/v2/data";

/// Crockford base32: no I, L, O or U, so a written-down key reads back unambiguously.
const RK_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RK_BYTES: usize = 20;
const RK_CHARS: usize = RK_BYTES * 8 / 5;
/// Keys made since v2 end in 4 check characters (20 bits of SHA-256), so a typo is caught
/// before Argon2id runs. Keys without them (made earlier) are still accepted.
const RK_CHECK_CHARS: usize = 4;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub format: String,
    pub version: u32,
    pub kdf: KdfParams,
    pub wrapped_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Recovery>,
}

/// How the recovery key opens the vault.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    /// Argon2id parameters for the recovery key.
    pub kdf: KdfParams,
    /// v2: the data key sealed to `public_key`. v1: the data key wrapped under a key the
    /// recovery key derives.
    pub wrapped_key: String,
    pub created_at: i64,
    /// v2: the recovery key's X25519 public key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// v2 with a recovery key made by v1: its v1 wrap of the v1 data key. The key pair is
    /// derived from that old data key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_wrap: Option<String>,
}

impl Header {
    /// A recovery key made before format v2 (see the module docs for what that means).
    pub fn recovery_legacy(&self) -> bool {
        self.recovery.as_ref().is_some_and(|r| self.version == V1 || r.legacy_wrap.is_some())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    #[serde(flatten)]
    header: Header,
    /// Random for every save, bound into `payload` and `sync`. Absent in v1 and in the
    /// first v2 layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    save_id: Option<String>,
    payload: String,
    /// This device's sync membership (keys included), sealed apart from `payload`, so no
    /// export of `VaultData` (backups, sync snapshots) can ever carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync: Option<String>,
}

/// An unlocked vault: the header (to rewrite the file) and the data key. Both keys live
/// on locked pages (no swap, no core dumps) and are wiped on drop.
#[derive(Clone)]
pub struct Unlocked {
    pub header: Header,
    data_key: LockedKey,
    /// The key the master password derives. Kept so the recovery key can be replaced or
    /// removed (which rotates the data key) without asking for the password again.
    kek: Option<LockedKey>,
    /// The file on disk is still v1 (the upgrade couldn't be written or didn't check out):
    /// saves keep writing v1 and nothing rotates, until an unlock upgrades it.
    v1: bool,
    /// Why the upgrade to v2 didn't happen, for a notice.
    problem: Option<String>,
    /// Opened by the process that may write the profile. A session opened while another
    /// Watermelon held it never saves: by the time the lock is free, the file may have a
    /// newer header or data key than this session has.
    writable: bool,
}

impl Unlocked {
    /// Set when this unlock couldn't upgrade a v1 vault (it opened from v1 instead).
    pub fn upgrade_problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// The file is still v1 (see `v1`).
    pub fn is_v1(&self) -> bool {
        self.v1
    }

    /// Fails unless this session can make changes that need format v2 and a save: new
    /// keys (recovery, sync membership) and anything that rotates. Check it before showing
    /// the user something that only takes effect when saved.
    pub fn check_current(&self) -> Result<()> {
        if self.v1 {
            return Err(still_v1());
        }
        if !self.writable {
            return Err(read_only());
        }
        Ok(())
    }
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

fn damaged() -> Error {
    Error::Invalid("The vault file is damaged, or was changed outside Watermelon".into())
}

fn read_only() -> Error {
    Error::Invalid("Another Watermelon had this profile open when this one was unlocked, so changes can't be saved here. Lock and unlock again, then try again.".into())
}

fn still_v1() -> Error {
    Error::Invalid("The vault is still in the old format, so this can't be changed yet. Lock and unlock Watermelon to upgrade it, then try again.".into())
}

// ------------------------------------------------------------------ additional data

fn put_kdf(t: &mut Transcript, k: &KdfParams) {
    t.str(&k.alg).u64(k.m.into()).u64(k.t.into()).u64(k.p.into()).str(&k.salt);
}

fn put_opt(t: &mut Transcript, v: Option<&str>) {
    match v {
        None => t.u64(0),
        Some(s) => t.u64(1).str(s),
    };
}

/// What the password wrap binds: the format and the password's KDF. (The rest of the
/// header is checked by the payload, so a tampered header reads as damaged, not as a
/// wrong password.)
fn key_aad(h: &Header) -> Vec<u8> {
    if h.version == V1 {
        return V1_AAD_KEY.to_vec();
    }
    let mut t = Transcript::new(D_KEY);
    t.str(&h.format).u64(h.version.into());
    put_kdf(&mut t, &h.kdf);
    t.finish()
}

/// Every header field the app relies on later. The wrapped keys themselves are outputs.
/// `r0`: the first v2 layout, which didn't tell a missing field from an empty one.
fn header_aad(h: &Header, r0: bool) -> Vec<u8> {
    let mut t = Transcript::new(if r0 { D_HEADER_R0 } else { D_HEADER });
    t.str(&h.format).u64(h.version.into());
    put_kdf(&mut t, &h.kdf);
    match &h.recovery {
        None => {
            t.u64(0);
        }
        Some(r) => {
            t.u64(1);
            put_kdf(&mut t, &r.kdf);
            t.i64(r.created_at);
            if r0 {
                t.str(r.public_key.as_deref().unwrap_or("")).str(r.legacy_wrap.as_deref().unwrap_or(""));
            } else {
                put_opt(&mut t, r.public_key.as_deref());
                put_opt(&mut t, r.legacy_wrap.as_deref());
            }
        }
    }
    t.finish()
}

fn aad(domain: &[u8], header: &[u8]) -> Vec<u8> {
    Transcript::new(domain).bytes(header).finish()
}

/// The payload's additional data: the header, this save's `save_id`, and whether a sync blob
/// goes with it.
fn payload_aad(h: &Header, save_id: Option<&str>, has_sync: bool) -> Vec<u8> {
    match save_id {
        None => aad(D_DATA_R0, &header_aad(h, true)),
        Some(g) => Transcript::new(D_DATA).bytes(&header_aad(h, false)).str(g).u64(has_sync.into()).finish(),
    }
}

fn sync_aad(h: &Header, save_id: Option<&str>) -> Vec<u8> {
    match save_id {
        None => aad(D_SYNC_R0, &header_aad(h, true)),
        Some(g) => Transcript::new(D_SYNC).bytes(&header_aad(h, false)).str(g).finish(),
    }
}

fn recovery_aad(h: &Header, r0: bool) -> Vec<u8> {
    aad(D_RECOVERY, &header_aad(h, r0))
}

// ------------------------------------------------------------------ sealing

/// Wraps the data key under the password and seals it to the recovery key, for the header
/// as it is now (always the current layout).
fn seal_header(u: &mut Unlocked) -> Result<()> {
    let kek = u.kek.as_ref().ok_or_else(|| Error::Invalid("Unlock with the master password first".into()))?;
    u.header.format = FORMAT.into();
    u.header.version = VERSION;
    u.header.wrapped_key = crypto::b64(&crypto::seal(kek, u.data_key.as_ref(), &key_aad(&u.header))?);
    let aad_r = recovery_aad(&u.header, false);
    if let Some(r) = u.header.recovery.as_mut() {
        let public = crypto::unb64_32(r.public_key.as_deref().ok_or(Error::Crypto)?)?;
        r.wrapped_key = crypto::b64(&crypto::seal_to(&public, u.data_key.as_ref(), D_RECOVERY, &aad_r)?);
    }
    u.v1 = false;
    Ok(())
}

/// A new data key: copies of the file made before this point no longer open what is
/// written after it.
fn rotate(u: &mut Unlocked) -> Result<()> {
    u.check_current()?;
    u.data_key = LockedKey::random();
    seal_header(u)
}

/// The whole file. `VaultData` skips its sync state when it serializes, so that is sealed
/// on its own here.
fn seal_file(u: &Unlocked, data: &VaultData) -> Result<Vec<u8>> {
    let plain = crypto::to_json_zeroizing(data)?;
    if u.v1 {
        // The old format has no room for sync membership (and binds nothing): refuse
        // rather than drop it. (Sync refuses to start in such a session anyway.)
        if data.sync.is_some() {
            return Err(still_v1());
        }
        let payload = crypto::seal(&u.data_key, &plain, V1_AAD_DATA)?;
        return Ok(serde_json::to_vec(&File { header: u.header.clone(), save_id: None, payload: crypto::b64(&payload), sync: None })?);
    }
    let save_id = crypto::b64(&crypto::random_bytes::<16>());
    let payload = crypto::seal(&u.data_key, &plain, &payload_aad(&u.header, Some(&save_id), data.sync.is_some()))?;
    let sync = match &data.sync {
        Some(s) => Some(crypto::b64(&crypto::seal(&u.data_key, &crypto::to_json_zeroizing(s)?, &sync_aad(&u.header, Some(&save_id)))?)),
        None => None,
    };
    Ok(serde_json::to_vec(&File { header: u.header.clone(), save_id: Some(save_id), payload: crypto::b64(&payload), sync })?)
}

pub fn save(path: &Path, unlocked: &Unlocked, data: &VaultData) -> Result<()> {
    if !unlocked.writable {
        return Err(read_only());
    }
    write_private(path, &seal_file(unlocked, data)?)?;
    Ok(())
}

/// `save` for a new header (migration, rotations, a new recovery key): the bytes are
/// opened again in memory before they replace the file, so a bug can't leave a vault that
/// no longer opens. `recovery_secret`, when known, checks the recovery wrap too.
fn save_verified(path: &Path, u: &Unlocked, data: &VaultData, recovery_secret: Option<&[u8; crypto::KEY_LEN]>) -> Result<()> {
    if !u.writable {
        return Err(read_only());
    }
    let bytes = seal_file(u, data)?;
    let file = parse_file(&bytes)?;
    let kek = u.kek.as_ref().ok_or(Error::Crypto)?;
    let key = crypto::open_key(kek, &crypto::unb64(&file.header.wrapped_key)?, &key_aad(&file.header))?;
    if *key != *u.data_key {
        return Err(Error::Crypto);
    }
    open_payload(&file, &key)?;
    if let (Some(secret), Some(r)) = (recovery_secret, &file.header.recovery) {
        let opened = crypto::open_from(secret, &crypto::unb64(&r.wrapped_key)?, D_RECOVERY, &recovery_aad(&file.header, false))?;
        if *crypto::key_from_slice(&opened)? != *u.data_key {
            return Err(Error::Crypto);
        }
    }
    write_private(path, &bytes)?;
    Ok(())
}

/// Rotates and saves; on any failure the in-memory state goes back to what it was, which
/// still matches the file on disk.
fn rotate_and_save(path: &Path, u: &mut Unlocked, data: &VaultData, before: Unlocked, recovery_secret: Option<&[u8; crypto::KEY_LEN]>) -> Result<()> {
    let res = rotate(u).and_then(|_| save_verified(path, u, data, recovery_secret));
    if res.is_err() {
        *u = before;
    }
    res
}

// ------------------------------------------------------------------ reading

fn parse_file(raw: &[u8]) -> Result<File> {
    let file: File = serde_json::from_slice(raw).map_err(|_| Error::Invalid("The vault file is damaged".into()))?;
    if file.header.format != FORMAT || !(file.header.version == V1 || file.header.version == VERSION) {
        return Err(Error::Invalid("Unsupported vault format".into()));
    }
    // A v2 file whose version was edited to 1 must not read as a wrong password.
    let v2_only = file.save_id.is_some() || file.sync.is_some() || file.header.recovery.as_ref().is_some_and(|r| r.public_key.is_some() || r.legacy_wrap.is_some());
    if file.header.version == V1 && v2_only {
        return Err(damaged());
    }
    Ok(file)
}

fn read_file(path: &Path) -> Result<File> {
    let raw = std::fs::read(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Error::NoVault } else { e.into() })?;
    parse_file(&raw)
}

/// The header alone, readable while locked (it holds no secrets in the clear).
pub fn read_header(path: &Path) -> Result<Header> {
    read_file(path).map(|f| f.header)
}

fn open_payload(file: &File, data_key: &[u8; crypto::KEY_LEN]) -> Result<VaultData> {
    let save_id = file.save_id.as_deref();
    let sealed = crypto::unb64(&file.payload)?;
    let plain = crypto::open(data_key, &sealed, &payload_aad(&file.header, save_id, file.sync.is_some())).map_err(|_| damaged())?;
    let mut data: VaultData = serde_json::from_slice(&plain)?;
    if let Some(s) = &file.sync {
        let sealed = crypto::unb64(s)?;
        let plain = crypto::open(data_key, &sealed, &sync_aad(&file.header, save_id)).map_err(|_| damaged())?;
        data.sync = Some(serde_json::from_slice(&plain)?);
    }
    Ok(data)
}

fn open_payload_v1(file: &File, data_key: &[u8; crypto::KEY_LEN]) -> Result<VaultData> {
    let sealed = crypto::unb64(&file.payload)?;
    let plain = crypto::open(data_key, &sealed, V1_AAD_DATA).map_err(|_| damaged())?;
    Ok(serde_json::from_slice(&plain)?)
}

fn legacy_seed(v1_data_key: &[u8; crypto::KEY_LEN]) -> Key {
    crypto::hkdf(v1_data_key, b"", D_LEGACY_SEED)
}

/// Opens a v1 file with its password. When it may write, the vault is upgraded: a new data
/// key, the same password salt (so the key-encryption key carries over), and a v1 recovery
/// key as a legacy one, all checked before the file is replaced. Otherwise, or when that
/// fails, the session goes on from the v1 file as it is.
fn open_v1(path: &Path, file: File, kek: LockedKey, can_write: bool) -> Result<(VaultData, Unlocked)> {
    let old_key = crypto::open_key(&kek, &crypto::unb64(&file.header.wrapped_key)?, V1_AAD_KEY).map_err(|_| Error::WrongPassword)?;
    let data = open_payload_v1(&file, &old_key)?;
    let v1_session = |problem: Option<String>| Unlocked {
        header: file.header.clone(),
        data_key: LockedKey::new(&old_key),
        kek: Some(kek.clone()),
        v1: true,
        problem,
        writable: can_write,
    };
    if !can_write {
        return Ok((data, v1_session(None)));
    }
    let seed = legacy_seed(&old_key);
    let recovery = file.header.recovery.as_ref().map(|r| Recovery {
        public_key: Some(crypto::b64(&crypto::x25519_public(&seed))),
        legacy_wrap: Some(r.wrapped_key.clone()),
        wrapped_key: String::new(),
        kdf: r.kdf.clone(),
        created_at: r.created_at,
    });
    let header = Header { format: FORMAT.into(), version: VERSION, kdf: file.header.kdf.clone(), wrapped_key: String::new(), recovery };
    let mut u = Unlocked { header, data_key: LockedKey::random(), kek: Some(kek.clone()), v1: false, problem: None, writable: true };
    match seal_header(&mut u).and_then(|_| save_verified(path, &u, &data, Some(&seed))) {
        Ok(()) => {
            log::info!("vault upgraded to format v2");
            Ok((data, u))
        }
        Err(e) => {
            log::warn!("the vault stays in the old format for now: {e}");
            let why = format!("The vault couldn't be upgraded to the new format ({e}). It opened as before; Watermelon tries again at the next unlock.");
            Ok((data, v1_session(Some(why))))
        }
    }
}

pub fn unlock(path: &Path, password: &str) -> Result<(VaultData, Unlocked)> {
    unlock_with(path, password, true)
}

/// `can_write`: this process may write the vault (it holds the profile's writer lock). A
/// v1 vault opens either way, but is upgraded only when it may be written.
pub fn unlock_with(path: &Path, password: &str, can_write: bool) -> Result<(VaultData, Unlocked)> {
    let file = read_file(path)?;
    let kek = LockedKey::new(&*crypto::derive_key(password, &file.header.kdf)?);
    if file.header.version == V1 {
        return open_v1(path, file, kek, can_write);
    }
    let data_key = crypto::open_key(&kek, &crypto::unb64(&file.header.wrapped_key)?, &key_aad(&file.header)).map_err(|_| Error::WrongPassword)?;
    let data = open_payload(&file, &data_key)?;
    let first_layout = file.save_id.is_none();
    let mut u = Unlocked { header: file.header, data_key: LockedKey::new(&data_key), kek: Some(kek), v1: false, problem: None, writable: can_write };
    if first_layout {
        // Written by an earlier v2 build: the same keys, sealed again in today's layout.
        seal_header(&mut u)?;
        if can_write && let Err(e) = save_verified(path, &u, &data, None) {
            log::warn!("could not rewrite the vault in the current layout yet: {e}");
        }
    }
    Ok((data, u))
}

/// Verifies the master password without changing anything.
pub fn check_password(unlocked: &Unlocked, password: &str) -> Result<()> {
    let kek = crypto::derive_key(password, &unlocked.header.kdf)?;
    let wrapped = crypto::unb64(&unlocked.header.wrapped_key)?;
    crypto::open(&kek, &wrapped, &key_aad(&unlocked.header)).map(|_| ()).map_err(|_| Error::WrongPassword)
}

pub fn create(path: &Path, password: &str, data: &VaultData) -> Result<Unlocked> {
    create_with(path, password, data, KdfParams::recommended())
}

pub fn create_with(path: &Path, password: &str, data: &VaultData, kdf: KdfParams) -> Result<Unlocked> {
    if exists(path) {
        return Err(Error::VaultExists);
    }
    validate_password(password)?;
    let kek = LockedKey::new(&*crypto::derive_key(password, &kdf)?);
    let header = Header { format: FORMAT.into(), version: VERSION, kdf, wrapped_key: String::new(), recovery: None };
    let mut u = Unlocked { header, data_key: LockedKey::random(), kek: Some(kek), v1: false, problem: None, writable: true };
    seal_header(&mut u)?;
    save_verified(path, &u, data, None)?;
    Ok(u)
}

/// Checks `old`, then sets `new` and rotates the data key.
pub fn change_password(path: &Path, unlocked: &mut Unlocked, data: &VaultData, old: &str, new: &str) -> Result<()> {
    validate_password(new)?;
    if unlocked.v1 {
        return Err(still_v1());
    }
    check_password(unlocked, old)?;
    let before = unlocked.clone();
    let kdf = KdfParams::recommended();
    unlocked.kek = Some(LockedKey::new(&*crypto::derive_key(new, &kdf)?));
    unlocked.header.kdf = kdf;
    // The recovery key stays valid: the new data key is sealed to its public key.
    rotate_and_save(path, unlocked, data, before, None)
}

// ------------------------------------------------------------------ recovery key

fn recovery_error() -> Error {
    Error::Invalid("That recovery key doesn't open this vault".into())
}

fn rk_check(key: &str) -> String {
    let d = crypto::sha256_parts(b"watermelon-recovery/v2/check", &[key.as_bytes()]);
    let bits = u32::from_be_bytes([d[0], d[1], d[2], 0]) >> 12;
    (0..RK_CHECK_CHARS).rev().map(|i| RK_ALPHABET[((bits >> (5 * i)) & 31) as usize] as char).collect()
}

/// The key part (32 characters) of a recovery key as typed: case, spaces and dashes don't
/// matter, the letters people confuse with digits (O, I, L) read as 0 and 1, and the check
/// characters of a v2 key must match.
fn parse_recovery_key(input: &str) -> Result<Zeroizing<String>> {
    let mut out = Zeroizing::new(String::with_capacity(RK_CHARS + RK_CHECK_CHARS));
    for c in input.chars() {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c if c.is_ascii_alphanumeric() => c,
            ' ' | '-' | '_' | '\t' | '\n' | '\r' => continue,
            _ => return Err(recovery_error()),
        };
        if !RK_ALPHABET.contains(&(c as u8)) || out.len() == RK_CHARS + RK_CHECK_CHARS {
            return Err(recovery_error());
        }
        out.push(c);
    }
    match out.len() {
        RK_CHARS => Ok(out),
        n if n == RK_CHARS + RK_CHECK_CHARS => {
            if out[RK_CHARS..] != rk_check(&out[..RK_CHARS]) {
                return Err(Error::Invalid("That recovery key has a typo (its last group doesn't match). Check it against the one you wrote down.".into()));
            }
            out.truncate(RK_CHARS);
            Ok(out)
        }
        _ => Err(recovery_error()),
    }
}

/// Canonical key part of a recovery key as typed, or `None` if it isn't one.
pub fn normalize_recovery_key(input: &str) -> Option<Zeroizing<String>> {
    parse_recovery_key(input).ok()
}

/// A new key with its check characters (36 characters).
fn new_recovery_key() -> Zeroizing<String> {
    let bytes = Zeroizing::new(crypto::random_bytes::<RK_BYTES>());
    let mut out = Zeroizing::new(String::with_capacity(RK_CHARS + RK_CHECK_CHARS));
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
    let check = rk_check(&out);
    out.push_str(&check);
    out
}

/// "ABCD-EFGH-…" for display.
fn group_key(canonical: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(canonical.len() + canonical.len() / 4));
    for (i, c) in canonical.chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push('-');
        }
        out.push(c);
    }
    out
}

/// A recovery key made but not in effect yet (`recovery_prepare`): the vault still opens
/// with the old one, if any, until `recovery_commit`.
pub struct PreparedRecovery {
    key: Zeroizing<String>,
    kdf: KdfParams,
    public: [u8; 32],
    secret: Key,
}

impl PreparedRecovery {
    /// The key grouped for display ("ABCD-EFGH-…", 9 groups).
    pub fn display(&self) -> Zeroizing<String> {
        group_key(&self.key)
    }
}

impl std::fmt::Debug for PreparedRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreparedRecovery(..)")
    }
}

/// Step one of a new recovery key: makes the key and its key pair (Argon2id runs here).
/// Touches nothing, so the vault and its current recovery key are as they were.
pub fn recovery_prepare(kdf: KdfParams) -> Result<PreparedRecovery> {
    let key = new_recovery_key();
    let secret = crypto::derive_key(&key[..RK_CHARS], &kdf)?;
    let public = crypto::x25519_public(&secret);
    Ok(PreparedRecovery { key, kdf, public, secret })
}

/// Step two: puts the prepared key in effect (replacing any other) and rotates the data
/// key, so a replaced key opens old copies of the file only. Checked before it is written.
pub fn recovery_commit(path: &Path, unlocked: &mut Unlocked, data: &VaultData, prepared: PreparedRecovery) -> Result<()> {
    if unlocked.v1 {
        return Err(still_v1());
    }
    let before = unlocked.clone();
    unlocked.header.recovery = Some(Recovery {
        kdf: prepared.kdf.clone(),
        wrapped_key: String::new(),
        created_at: crate::model::now_ms(),
        public_key: Some(crypto::b64(&prepared.public)),
        legacy_wrap: None,
    });
    rotate_and_save(path, unlocked, data, before, Some(&prepared.secret))
}

/// Both steps at once. Returns the key, grouped for display; it is not stored anywhere in
/// the clear and can't be shown again.
pub fn set_recovery(path: &Path, unlocked: &mut Unlocked, data: &VaultData, kdf: KdfParams) -> Result<Zeroizing<String>> {
    let prepared = recovery_prepare(kdf)?;
    let shown = prepared.display();
    recovery_commit(path, unlocked, data, prepared)?;
    Ok(shown)
}

/// Removes the recovery key and rotates the data key.
pub fn remove_recovery(path: &Path, unlocked: &mut Unlocked, data: &VaultData) -> Result<()> {
    if unlocked.v1 {
        return Err(still_v1());
    }
    let before = unlocked.clone();
    unlocked.header.recovery = None;
    rotate_and_save(path, unlocked, data, before, None)
}

/// Opens the vault with the key part of a recovery key. Returns the data, the recovery
/// block, and the recovery key pair's secret when it can stay as is (None: it was made by
/// v1 and gets a key pair of its own now).
fn open_with_recovery(file: &File, key: &str) -> Result<(VaultData, Recovery, Option<Key>)> {
    let rec = file.header.recovery.clone().ok_or_else(|| Error::Invalid("This vault has no recovery key".into()))?;
    if file.header.version == V1 {
        let kek = crypto::derive_key(key, &rec.kdf)?;
        let data_key = crypto::open_key(&kek, &crypto::unb64(&rec.wrapped_key)?, V1_AAD_RECOVERY).map_err(|_| recovery_error())?;
        return Ok((open_payload_v1(file, &data_key)?, rec, None));
    }
    let (secret, legacy) = match &rec.legacy_wrap {
        None => (crypto::derive_key(key, &rec.kdf)?, false),
        Some(w) => {
            let kek = crypto::derive_key(key, &rec.kdf)?;
            let old_key = crypto::open_key(&kek, &crypto::unb64(w)?, V1_AAD_RECOVERY).map_err(|_| recovery_error())?;
            (legacy_seed(&old_key), true)
        }
    };
    let public = crypto::unb64_32(rec.public_key.as_deref().ok_or_else(damaged)?)?;
    if crypto::x25519_public(&secret) != public {
        return Err(recovery_error());
    }
    let aad_r = recovery_aad(&file.header, file.save_id.is_none());
    let data_key = crypto::open_from(&secret, &crypto::unb64(&rec.wrapped_key)?, D_RECOVERY, &aad_r).map_err(|_| damaged())?;
    let data_key = crypto::key_from_slice(&data_key)?;
    Ok((open_payload(file, &data_key)?, rec, (!legacy).then_some(secret)))
}

/// Checks a recovery key against the vault and returns what it opens. Changes nothing.
pub fn unlock_with_recovery(path: &Path, recovery_key: &str) -> Result<VaultData> {
    let key = parse_recovery_key(recovery_key)?;
    let file = read_file(path)?;
    open_with_recovery(&file, &key).map(|(d, _, _)| d)
}

/// Opens the vault with the recovery key and sets a new master password (with a new data
/// key). The recovery key keeps working; the user can replace it from Settings.
pub fn recover(path: &Path, recovery_key: &str, new_password: &str) -> Result<(VaultData, Unlocked)> {
    recover_with(path, recovery_key, new_password, KdfParams::recommended())
}

pub fn recover_with(path: &Path, recovery_key: &str, new_password: &str, kdf: KdfParams) -> Result<(VaultData, Unlocked)> {
    validate_password(new_password)?;
    let key = parse_recovery_key(recovery_key)?;
    let file = read_file(path)?;
    let (data, mut rec, secret) = open_with_recovery(&file, &key)?;
    let secret = match secret {
        Some(s) => s,
        None => {
            // Now that the key was typed, it gets its own key pair (and salt): the legacy
            // wrap, and the v1 data key it opens, are no longer needed.
            rec.kdf = rec.kdf.resalted();
            let s = crypto::derive_key(&key, &rec.kdf)?;
            rec.public_key = Some(crypto::b64(&crypto::x25519_public(&s)));
            rec.legacy_wrap = None;
            s
        }
    };
    let kek = LockedKey::new(&*crypto::derive_key(new_password, &kdf)?);
    let header = Header { format: FORMAT.into(), version: VERSION, kdf, wrapped_key: String::new(), recovery: Some(rec) };
    let mut u = Unlocked { header, data_key: LockedKey::random(), kek: Some(kek), v1: false, problem: None, writable: true };
    seal_header(&mut u)?;
    save_verified(path, &u, &data, Some(&secret))?;
    Ok((data, u))
}

// ------------------------------------------------------------------ backups

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupFile {
    format: String,
    version: u32,
    kdf: KdfParams,
    wrapped_key: String,
    payload: String,
}

fn backup_aad(domain: &[u8], format: &str, version: u32, kdf: &KdfParams) -> Vec<u8> {
    let mut t = Transcript::new(D_BACKUP_HEADER);
    t.str(format).u64(version.into());
    put_kdf(&mut t, kdf);
    aad(domain, t.as_bytes())
}

/// What a backup holds, serialized while the vault's read lock is held: one buffer that is
/// wiped on drop instead of a clone of the whole vault. `VaultData` never serializes its
/// sync state, so device keys never reach a backup.
pub fn backup_plaintext(data: &VaultData) -> Result<Zeroizing<Vec<u8>>> {
    crypto::to_json_zeroizing(data)
}

/// A self-contained encrypted backup of `backup_plaintext` under its own password.
pub fn seal_backup(plain: &[u8], password: &str) -> Result<Vec<u8>> {
    seal_backup_with(plain, password, KdfParams::recommended())
}

fn seal_backup_with(plain: &[u8], password: &str, kdf: KdfParams) -> Result<Vec<u8>> {
    validate_password(password)?;
    let kek = crypto::derive_key(password, &kdf)?;
    let data_key = crypto::random_key();
    let wrapped = crypto::seal(&kek, data_key.as_ref(), &backup_aad(D_BACKUP_KEY, BACKUP_FORMAT, BACKUP_VERSION, &kdf))?;
    let payload = crypto::seal(&data_key, plain, &backup_aad(D_BACKUP_DATA, BACKUP_FORMAT, BACKUP_VERSION, &kdf))?;
    let file = BackupFile { format: BACKUP_FORMAT.into(), version: BACKUP_VERSION, kdf, wrapped_key: crypto::b64(&wrapped), payload: crypto::b64(&payload) };
    Ok(serde_json::to_vec(&file)?)
}

pub fn export_backup(data: &VaultData, password: &str) -> Result<Vec<u8>> {
    seal_backup(&backup_plaintext(data)?, password)
}

/// Decrypts a backup in memory. Reads v2 backups, and older ones (a v1 vault file, which is
/// what backups used to be). A v2 vault file opens too, without its sync membership.
pub fn import_backup(bytes: &[u8], password: &str) -> Result<VaultData> {
    #[derive(Deserialize)]
    struct Probe {
        format: String,
        version: u32,
    }
    let not_a_backup = || Error::Invalid("This file isn't a Watermelon backup".into());
    let probe: Probe = serde_json::from_slice(bytes).map_err(|_| not_a_backup())?;
    match (probe.format.as_str(), probe.version) {
        (BACKUP_FORMAT, BACKUP_VERSION) => {
            let b: BackupFile = serde_json::from_slice(bytes).map_err(|_| not_a_backup())?;
            let kek = crypto::derive_key(password, &b.kdf)?;
            let aad_key = backup_aad(D_BACKUP_KEY, &b.format, b.version, &b.kdf);
            let data_key = crypto::open_key(&kek, &crypto::unb64(&b.wrapped_key)?, &aad_key).map_err(|_| Error::WrongPassword)?;
            let aad_data = backup_aad(D_BACKUP_DATA, &b.format, b.version, &b.kdf);
            let plain = crypto::open(&data_key, &crypto::unb64(&b.payload)?, &aad_data).map_err(|_| Error::Invalid("The backup is damaged".into()))?;
            Ok(serde_json::from_slice(&plain)?)
        }
        (FORMAT, V1) => {
            let file = parse_file(bytes)?;
            let kek = crypto::derive_key(password, &file.header.kdf)?;
            let data_key = crypto::open_key(&kek, &crypto::unb64(&file.header.wrapped_key)?, V1_AAD_KEY).map_err(|_| Error::WrongPassword)?;
            open_payload_v1(&file, &data_key)
        }
        (FORMAT, VERSION) => {
            let file = parse_file(bytes)?;
            let kek = crypto::derive_key(password, &file.header.kdf)?;
            let data_key =
                crypto::open_key(&kek, &crypto::unb64(&file.header.wrapped_key)?, &key_aad(&file.header)).map_err(|_| Error::WrongPassword)?;
            let mut data = open_payload(&file, &data_key)?;
            data.sync = None;
            Ok(data)
        }
        _ => Err(not_a_backup()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Host;

    fn sample() -> VaultData {
        let mut data = VaultData::default();
        data.hosts.push(Host { id: "h1".into(), label: "prod".into(), ..Default::default() });
        data
    }

    /// Writes a v1 file exactly as the v1 code did (same AADs, no checksum on the recovery
    /// key), so the migration is tested against real v1 bytes.
    fn write_v1(path: &Path, password: &str, data: &VaultData, with_recovery: bool) -> Option<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct V1Recovery {
            kdf: KdfParams,
            wrapped_key: String,
            created_at: i64,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct V1File {
            format: String,
            version: u32,
            kdf: KdfParams,
            wrapped_key: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            recovery: Option<V1Recovery>,
            payload: String,
        }
        let kdf = KdfParams::fast();
        let data_key = crypto::random_key();
        let kek = crypto::derive_key(password, &kdf).unwrap();
        let wrapped = crypto::b64(&crypto::seal(&kek, data_key.as_ref(), V1_AAD_KEY).unwrap());
        let (recovery, shown) = if with_recovery {
            let key = new_recovery_key();
            let old_form = key[..RK_CHARS].to_string(); // v1 keys had no check characters
            let rkdf = KdfParams::fast();
            let rkek = crypto::derive_key(&old_form, &rkdf).unwrap();
            let w = crypto::b64(&crypto::seal(&rkek, data_key.as_ref(), V1_AAD_RECOVERY).unwrap());
            (Some(V1Recovery { kdf: rkdf, wrapped_key: w, created_at: 42 }), Some(group_key(&old_form).to_string()))
        } else {
            (None, None)
        };
        let mut json = serde_json::to_value(data).unwrap();
        // v1 vaults could carry the old sync key; it must be ignored.
        json["syncKey"] = serde_json::Value::String(crypto::b64(&[7u8; 32]));
        // v1 kept saved passwords and keys as plain strings.
        json["secrets"] = serde_json::json!({ "host:h1": "hunter2" });
        json["keyMaterial"] = serde_json::json!({ "k1": "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n" });
        let plain = serde_json::to_vec(&json).unwrap();
        let payload = crypto::b64(&crypto::seal(&data_key, &plain, V1_AAD_DATA).unwrap());
        let file = V1File { format: FORMAT.into(), version: 1, kdf, wrapped_key: wrapped, recovery, payload };
        std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
        shown
    }

    fn version_of(path: &Path) -> u32 {
        read_header(path).unwrap().version
    }

    /// A file with the header of `old` and everything else from `new`.
    fn splice_header(old: &[u8], new: &[u8]) -> Vec<u8> {
        let old: serde_json::Value = serde_json::from_slice(old).unwrap();
        let mut new: serde_json::Value = serde_json::from_slice(new).unwrap();
        for k in ["kdf", "wrappedKey", "recovery"] {
            match old.get(k) {
                Some(v) => new[k] = v.clone(),
                None => {
                    new.as_object_mut().unwrap().remove(k);
                }
            }
        }
        serde_json::to_vec(&new).unwrap()
    }

    #[test]
    fn create_unlock_change_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        assert_eq!(version_of(&path), VERSION);
        assert!(matches!(create_with(&path, "correct horse", &data, KdfParams::fast()), Err(Error::VaultExists)));
        assert!(matches!(unlock(&path, "wrong password"), Err(Error::WrongPassword)));
        let (d2, _) = unlock(&path, "correct horse").unwrap();
        assert_eq!(d2.hosts[0].label, "prod");
        assert!(check_password(&u, "correct horse").is_ok());
        assert!(matches!(check_password(&u, "nope nope"), Err(Error::WrongPassword)));
        assert!(matches!(change_password(&path, &mut u, &d2, "wrong one", "battery staple"), Err(Error::WrongPassword)));
        change_password(&path, &mut u, &d2, "correct horse", "battery staple").unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        assert_eq!(unlock(&path, "battery staple").unwrap().0.hosts.len(), 1);
        assert!(check_password(&u, "battery staple").is_ok());
        // Saving after a rotation keeps working with the in-memory state.
        save(&path, &u, &d2).unwrap();
        assert!(unlock(&path, "battery staple").is_ok());
        // the file never contains the plaintext
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("prod"));
    }

    #[test]
    fn old_header_and_old_password_cannot_open_newer_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let mut data = sample();
        let mut u = create_with(&path, "old password", &data, KdfParams::fast()).unwrap();
        let old_copy = std::fs::read(&path).unwrap();
        change_password(&path, &mut u, &data, "old password", "new password").unwrap();
        data.hosts[0].label = "written after the change".into();
        save(&path, &u, &data).unwrap();
        let now = std::fs::read(&path).unwrap();

        // The old header unwraps the old data key with the old password...
        let old: File = parse_file(&old_copy).unwrap();
        let old_key = crypto::open_key(
            &crypto::derive_key("old password", &old.header.kdf).unwrap(),
            &crypto::unb64(&old.header.wrapped_key).unwrap(),
            &key_aad(&old.header),
        )
        .unwrap();
        // ...which opens nothing written since, whatever header goes with it.
        let new: File = parse_file(&now).unwrap();
        let sealed = crypto::unb64(&new.payload).unwrap();
        for h in [&old.header, &new.header] {
            assert!(crypto::open(&old_key, &sealed, &payload_aad(h, new.save_id.as_deref(), new.sync.is_some())).is_err());
        }
        let franken = dir.path().join("franken.wmv");
        std::fs::write(&franken, splice_header(&old_copy, &now)).unwrap();
        assert!(unlock(&franken, "old password").is_err());
        assert!(unlock(&franken, "new password").is_err());
        assert_eq!(unlock(&path, "new password").unwrap().0.hosts[0].label, "written after the change");
    }

    #[test]
    fn recovery_key_opens_and_resets_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        assert!(read_header(&path).unwrap().recovery.is_none());
        assert!(unlock_with_recovery(&path, "0000-0000-0000-0000-0000-0000-0000-0000").is_err());

        let shown = set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        assert_eq!(shown.len(), RK_CHARS + RK_CHECK_CHARS + 8, "9 groups of 4: {}", *shown);
        let header = read_header(&path).unwrap();
        let rec = header.recovery.as_ref().unwrap();
        assert!(rec.public_key.is_some() && rec.legacy_wrap.is_none());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&shown.replace('-', "")[..RK_CHARS]), "the key itself is never stored");
        // Setting the recovery key rotated the data key, and the password still opens it.
        assert_eq!(unlock(&path, "correct horse").unwrap().0.hosts[0].label, "prod");

        // typed sloppily: lower case, spaces instead of dashes, O for 0
        let sloppy = shown.to_lowercase().replace('-', " ").replace('0', "o");
        assert_eq!(unlock_with_recovery(&path, &sloppy).unwrap().hosts[0].label, "prod");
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
        assert_eq!(read_header(&path).unwrap().recovery.unwrap().created_at, rec.created_at, "it is the same recovery key");

        // replacing it retires the old one; removing it leaves only the password
        let replaced = set_recovery(&path, &mut u2, &d, KdfParams::fast()).unwrap();
        assert_ne!(*replaced, *shown);
        assert!(unlock_with_recovery(&path, &shown).is_err());
        assert!(unlock_with_recovery(&path, &replaced).is_ok());
        let with_recovery = std::fs::read(&path).unwrap();
        remove_recovery(&path, &mut u2, &d).unwrap();
        assert!(unlock_with_recovery(&path, &replaced).is_err());
        assert!(read_header(&path).unwrap().recovery.is_none());
        assert!(unlock(&path, "new master pw").is_ok());

        // An old copy of the header and the removed key open nothing written since.
        let franken = dir.path().join("franken.wmv");
        std::fs::write(&franken, splice_header(&with_recovery, &std::fs::read(&path).unwrap())).unwrap();
        assert!(unlock_with_recovery(&franken, &replaced).is_err());
        std::fs::write(&franken, &with_recovery).unwrap();
        assert!(unlock_with_recovery(&franken, &replaced).is_ok(), "the old copy itself still opens");
    }

    #[test]
    fn rotations_need_the_password_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let mut no_kek = u.clone();
        no_kek.kek = None;
        let before = std::fs::read(&path).unwrap();
        assert!(set_recovery(&path, &mut no_kek, &data, KdfParams::fast()).is_err());
        assert!(no_kek.header.recovery.is_none(), "a failed rotation leaves the state as it was");
        assert_eq!(std::fs::read(&path).unwrap(), before, "and the file untouched");
        // A failed write keeps memory and disk in step too.
        set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        std::fs::write(dir.path().join("not-a-dir"), b"a file").unwrap();
        assert!(remove_recovery(&dir.path().join("not-a-dir/v.wmv"), &mut u, &data).is_err());
        assert!(u.header.recovery.is_some(), "the removal was rolled back");
        save(&path, &u, &data).unwrap();
        assert!(unlock(&path, "correct horse").is_ok());
    }

    #[test]
    fn tampered_header_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        let raw = std::fs::read(&path).unwrap();
        // Someone with write access swaps in their own recovery public key, hoping the next
        // rotation seals the data key to it: the vault no longer opens at all.
        let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v["recovery"]["publicKey"] = serde_json::Value::String(crypto::b64(&crypto::x25519_public(&crypto::random_key())));
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        let err = unlock(&path, "correct horse").map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("damaged"), "{err}");
        // Dropping the recovery block is caught the same way.
        let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v.as_object_mut().unwrap().remove("recovery");
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        // Weaker KDF parameters change the key-encryption key: refused as well.
        let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v["kdf"]["t"] = serde_json::json!(2);
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        std::fs::write(&path, &raw).unwrap();
        assert!(unlock(&path, "correct horse").is_ok());
    }

    #[test]
    fn v1_vault_migrates_and_its_recovery_key_keeps_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let shown = write_v1(&path, "v1 password", &sample(), true).unwrap();
        assert_eq!(shown.len(), RK_CHARS + 7, "the v1 form: 8 groups of 4");
        assert!(normalize_recovery_key(&shown).is_some(), "the old 32-character form is accepted");
        let v1_copy = std::fs::read(&path).unwrap();

        // Before the migration: the v1 recovery key opens the v1 file (read only).
        assert_eq!(unlock_with_recovery(&path, &shown).unwrap().hosts[0].label, "prod");
        assert_eq!(version_of(&path), 1);
        assert!(matches!(unlock(&path, "wrong password"), Err(Error::WrongPassword)));
        assert_eq!(version_of(&path), 1, "a failed unlock doesn't touch the file");

        // The first unlock rewrites it as v2.
        let (data, mut u) = unlock(&path, "v1 password").unwrap();
        assert_eq!(data.hosts[0].label, "prod");
        assert_eq!(version_of(&path), VERSION);
        let pw = &data.secrets["host:h1"];
        assert_eq!((pw.as_str(), pw.updated_at()), ("hunter2", 0), "plain v1 secrets read as set at time 0");
        assert!(data.key_material["k1"].ends_with("PRIVATE KEY-----\n"));
        let rec = read_header(&path).unwrap().recovery.unwrap();
        assert!(rec.legacy_wrap.is_some() && rec.public_key.is_some());
        assert_eq!(rec.created_at, 42);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("syncKey"));
        let (again, _) = unlock(&path, "v1 password").unwrap();
        assert_eq!(again.hosts[0].label, "prod");
        assert_eq!(again.secrets["host:h1"].as_str(), "hunter2");
        assert_eq!(again.key_material["k1"].as_str(), data.key_material["k1"].as_str());

        // After it: the same recovery key, through a password change too.
        assert!(unlock_with_recovery(&path, &shown).is_ok());
        change_password(&path, &mut u, &data, "v1 password", "changed password").unwrap();
        assert!(unlock_with_recovery(&path, &shown).is_ok());
        let (d, _) = recover_with(&path, &shown, "recovered password", KdfParams::fast()).unwrap();
        assert_eq!(d.hosts[0].label, "prod");
        let rec = read_header(&path).unwrap().recovery.unwrap();
        assert!(rec.legacy_wrap.is_none(), "recovering upgrades the legacy recovery");
        assert!(unlock_with_recovery(&path, &shown).is_ok(), "the key the user wrote down still works");
        assert!(unlock(&path, "recovered password").is_ok());

        // The untouched v1 copy migrates through the recovery path as well.
        let other = dir.path().join("other.wmv");
        std::fs::write(&other, &v1_copy).unwrap();
        let (d, _) = recover_with(&other, &shown, "another password", KdfParams::fast()).unwrap();
        assert_eq!(d.hosts[0].label, "prod");
        assert_eq!(version_of(&other), VERSION);
        assert!(unlock_with_recovery(&other, &shown).is_ok());
        assert!(unlock(&other, "another password").is_ok());
    }

    #[test]
    fn v1_vault_without_recovery_and_removing_a_legacy_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        write_v1(&path, "v1 password", &sample(), false).unwrap_or_default();
        let (d, _) = unlock(&path, "v1 password").unwrap();
        assert_eq!(d.hosts.len(), 1);
        assert!(read_header(&path).unwrap().recovery.is_none());

        let path = dir.path().join("w.wmv");
        let shown = write_v1(&path, "v1 password", &sample(), true).unwrap();
        let (d, mut u) = unlock(&path, "v1 password").unwrap();
        let migrated = std::fs::read(&path).unwrap();
        remove_recovery(&path, &mut u, &d).unwrap();
        assert!(unlock_with_recovery(&path, &shown).is_err());
        let franken = dir.path().join("franken.wmv");
        std::fs::write(&franken, splice_header(&migrated, &std::fs::read(&path).unwrap())).unwrap();
        assert!(unlock_with_recovery(&franken, &shown).is_err(), "a removed legacy key opens nothing new");
    }

    #[test]
    fn sync_state_is_sealed_apart_and_never_exported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let mut data = sample();
        data.sync = Some(crate::sync::SyncState::new_for_tests("device-1"));
        let u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"sync\":"));
        let (back, _) = unlock(&path, "correct horse").unwrap();
        assert_eq!(back.sync.as_ref().map(|s| s.device_id().to_string()).as_deref(), Some("device-1"));
        // The sync state can't be moved onto the payload of another file.
        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let p = v["payload"].clone();
        v["payload"] = v["sync"].clone();
        v["sync"] = p;
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        save(&path, &u, &data).unwrap();

        let plain = backup_plaintext(&data).unwrap();
        assert!(!String::from_utf8_lossy(&plain).contains("device-1"), "backups never hold sync keys");
        let backup = seal_backup_with(&plain, "backup password", KdfParams::fast()).unwrap();
        assert!(import_backup(&backup, "backup password").unwrap().sync.is_none());
        // A vault file restored as a backup leaves its membership behind as well.
        let as_backup = std::fs::read(&path).unwrap();
        let restored = import_backup(&as_backup, "correct horse").unwrap();
        assert_eq!(restored.hosts.len(), 1);
        assert!(restored.sync.is_none());
    }

    #[test]
    fn backups_roundtrip_and_old_backups_still_import() {
        let data = sample();
        let plain = backup_plaintext(&data).unwrap();
        let b = seal_backup_with(&plain, "backup password", KdfParams::fast()).unwrap();
        assert!(String::from_utf8_lossy(&b).contains(BACKUP_FORMAT));
        assert_eq!(import_backup(&b, "backup password").unwrap().hosts[0].label, "prod");
        assert!(matches!(import_backup(&b, "wrong password"), Err(Error::WrongPassword)));
        assert!(seal_backup_with(&plain, "short", KdfParams::fast()).is_err());

        // A backup made before v2 was a v1 vault file.
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.wmv");
        write_v1(&old, "backup password", &data, false);
        let bytes = std::fs::read(&old).unwrap();
        assert_eq!(import_backup(&bytes, "backup password").unwrap().hosts[0].label, "prod");
        assert!(matches!(import_backup(&bytes, "wrong password"), Err(Error::WrongPassword)));
        assert!(!dir.path().join("backup.wmv").exists());

        // A backup can't pass for a vault: the domains differ.
        let as_vault = dir.path().join("as-vault.wmv");
        std::fs::write(&as_vault, &b).unwrap();
        assert!(unlock(&as_vault, "backup password").is_err());
        // Nor can its payload be moved under another header.
        let mut v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        v["format"] = serde_json::json!(FORMAT);
        assert!(import_backup(&serde_json::to_vec(&v).unwrap(), "backup password").is_err());

        assert!(import_backup(b"not json", "backup password").is_err());
        assert!(import_backup(b"{\"format\":\"something\",\"version\":1}", "backup password").is_err());
    }

    #[test]
    fn crafted_kdf_parameters_are_refused_quickly() {
        let mut v: serde_json::Value =
            serde_json::from_slice(&seal_backup_with(&backup_plaintext(&sample()).unwrap(), "backup password", KdfParams::fast()).unwrap()).unwrap();
        let start = std::time::Instant::now();
        for (k, n) in [("m", u32::MAX as u64), ("m", 4 * 1024 * 1024), ("t", 1_000_000), ("p", 255)] {
            let mut c = v.clone();
            c["kdf"][k] = serde_json::json!(n);
            let err = import_backup(&serde_json::to_vec(&c).unwrap(), "backup password").unwrap_err();
            assert!(err.to_string().contains("KDF"), "{k}={n}: {err}");
        }
        v["kdf"]["salt"] = serde_json::json!(crypto::b64(&[0u8; 4096]));
        assert!(import_backup(&serde_json::to_vec(&v).unwrap(), "backup password").is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "nothing ran Argon2 with them");
    }

    #[test]
    fn recovery_key_normalization() {
        let k = new_recovery_key();
        assert_eq!(k.len(), RK_CHARS + RK_CHECK_CHARS);
        assert!(k.bytes().all(|b| RK_ALPHABET.contains(&b)));
        assert_eq!(*normalize_recovery_key(&group_key(&k)).unwrap(), k[..RK_CHARS]);
        assert_eq!(*normalize_recovery_key(&k[..RK_CHARS]).unwrap(), k[..RK_CHARS], "the v1 form, without check characters");
        assert!(normalize_recovery_key("ABCD").is_none());
        assert!(normalize_recovery_key(&format!("{}U", &k[..RK_CHARS - 1])).is_none(), "U isn't in the alphabet");
        assert!(normalize_recovery_key(&format!("{}!", *k)).is_none());
        assert!(normalize_recovery_key(&format!("{}0", *k)).is_none(), "too long");
        // Any single changed character is caught by the check characters.
        for pos in [0, 7, RK_CHARS - 1, RK_CHARS, RK_CHARS + 3] {
            let mut chars: Vec<char> = k.chars().collect();
            chars[pos] = if chars[pos] == 'A' { 'B' } else { 'A' };
            let typo: String = chars.into_iter().collect();
            let err = parse_recovery_key(&typo).unwrap_err();
            assert!(err.to_string().contains("typo"), "{pos}: {err}");
        }
    }

    #[test]
    fn short_password_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_with(&dir.path().join("v"), "short", &VaultData::default(), KdfParams::fast()).is_err());
    }

    #[test]
    fn payload_and_sync_blob_belong_to_one_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let mut data = sample();
        data.sync = Some(crate::sync::SyncState::new_for_tests("old-membership"));
        let u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let first = std::fs::read(&path).unwrap();
        data.sync = Some(crate::sync::SyncState::new_for_tests("new-membership"));
        save(&path, &u, &data).unwrap();
        let second = std::fs::read(&path).unwrap();
        let v1: serde_json::Value = serde_json::from_slice(&first).unwrap();
        let v2: serde_json::Value = serde_json::from_slice(&second).unwrap();
        assert_ne!(v1["saveId"], v2["saveId"], "every save has its own id");

        // An older sync blob next to today's payload (same keys, same header): refused.
        let mut spliced = v2.clone();
        spliced["sync"] = v1["sync"].clone();
        std::fs::write(&path, serde_json::to_vec(&spliced).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").map(|_| ()).unwrap_err().to_string().contains("damaged"));
        // Nor can the save id be swapped to match.
        spliced["saveId"] = v1["saveId"].clone();
        std::fs::write(&path, serde_json::to_vec(&spliced).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").is_err());
        // A device in a sync group without its sync blob: damage, not a device that left.
        let mut dropped = v2.clone();
        dropped.as_object_mut().unwrap().remove("sync");
        std::fs::write(&path, serde_json::to_vec(&dropped).unwrap()).unwrap();
        assert!(unlock(&path, "correct horse").map(|_| ()).unwrap_err().to_string().contains("damaged"));
        std::fs::write(&path, &second).unwrap();
        assert_eq!(unlock(&path, "correct horse").unwrap().0.sync.unwrap().device_id(), "new-membership");
    }

    #[test]
    fn a_new_recovery_key_takes_effect_only_when_committed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let old = set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        let before = std::fs::read(&path).unwrap();

        // Made and shown, but the window closed: nothing changed.
        let abandoned = recovery_prepare(KdfParams::fast()).unwrap();
        assert_eq!(abandoned.display().len(), RK_CHARS + RK_CHECK_CHARS + 8);
        drop(abandoned);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(unlock_with_recovery(&path, &old).is_ok());

        // Made, shown, then acknowledged: the new one works and the old one is retired.
        let prepared = recovery_prepare(KdfParams::fast()).unwrap();
        let shown = prepared.display();
        assert!(unlock_with_recovery(&path, &old).is_ok(), "still the old key until commit");
        assert!(unlock_with_recovery(&path, &shown).is_err());
        assert_eq!(format!("{prepared:?}"), "PreparedRecovery(..)");
        recovery_commit(&path, &mut u, &data, prepared).unwrap();
        assert!(unlock_with_recovery(&path, &shown).is_ok());
        assert!(unlock_with_recovery(&path, &old).is_err());
        assert!(!read_header(&path).unwrap().recovery_legacy());
    }

    #[test]
    fn legacy_recovery_is_flagged_until_replaced_or_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let shown = write_v1(&path, "v1 password", &sample(), true).unwrap();
        assert!(read_header(&path).unwrap().recovery_legacy(), "a v1 file with a recovery key");
        let (d, mut u) = unlock(&path, "v1 password").unwrap();
        assert!(read_header(&path).unwrap().recovery_legacy() && u.header.recovery_legacy());
        // The caveat itself: the v1 copy and the password of that time reach today's data
        // through the legacy wrap. (This is why the UI suggests a new key.)
        set_recovery(&path, &mut u, &d, KdfParams::fast()).unwrap();
        assert!(!u.header.recovery_legacy());
        assert!(unlock_with_recovery(&path, &shown).is_err());

        let path = dir.path().join("w.wmv");
        let shown = write_v1(&path, "v1 password", &sample(), true).unwrap();
        unlock(&path, "v1 password").unwrap();
        recover_with(&path, &shown, "a new password", KdfParams::fast()).unwrap();
        assert!(!read_header(&path).unwrap().recovery_legacy());
        let path = dir.path().join("x.wmv");
        write_v1(&path, "v1 password", &sample(), false);
        assert!(!read_header(&path).unwrap().recovery_legacy(), "no recovery key, nothing to flag");
    }

    #[test]
    fn a_v1_vault_opens_from_v1_when_it_cannot_be_upgraded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let shown = write_v1(&path, "v1 password", &sample(), true).unwrap();
        let original = std::fs::read(&path).unwrap();

        // Another process holds the profile: opens, doesn't upgrade, and never saves.
        let (d, mut u) = unlock_with(&path, "v1 password", false).unwrap();
        assert_eq!(version_of(&path), 1);
        assert!(u.upgrade_problem().is_none() && u.is_v1());
        assert!(check_password(&u, "v1 password").is_ok());
        assert!(save(&path, &u, &d).is_err());
        assert!(matches!(change_password(&path, &mut u, &d, "v1 password", "something new"), Err(Error::Invalid(_))));
        assert!(set_recovery(&path, &mut u, &d, KdfParams::fast()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(unlock_with_recovery(&path, &shown).is_ok(), "the v1 recovery key is untouched");

        // The upgrade can't be written (a read-only folder): the session goes on from v1,
        // the file is untouched, and the user is told.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro = dir.path().join("ro");
            std::fs::create_dir(&ro).unwrap();
            let p = ro.join("v.wmv");
            std::fs::write(&p, &original).unwrap();
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
            let (mut d, mut u) = unlock(&p, "v1 password").unwrap();
            assert_eq!(d.hosts[0].label, "prod");
            assert!(u.upgrade_problem().is_some() && u.is_v1());
            assert_eq!(std::fs::read(&p).unwrap(), original);
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
            // The disk has room again, but the session stays v1: it saves v1, and refuses
            // what needs v2 before anything is shown to the user.
            assert!(u.check_current().is_err());
            d.hosts[0].label = "edited while v1".into();
            save(&p, &u, &d).unwrap();
            assert_eq!(version_of(&p), 1);
            assert!(set_recovery(&p, &mut u, &d, KdfParams::fast()).is_err());
            d.sync = Some(crate::sync::SyncState::new_for_tests("dev"));
            assert!(save(&p, &u, &d).is_err(), "sync membership is refused, not dropped");
            // The next unlock that can write upgrades it.
            let (d, u) = unlock(&p, "v1 password").unwrap();
            assert_eq!(d.hosts[0].label, "edited while v1");
            assert_eq!(version_of(&p), VERSION);
            assert!(u.check_current().is_ok());
        }
    }

    /// A session opened while another process held the profile never saves, even once the
    /// lock is free: its header and data key may be out of date by then.
    #[test]
    fn a_session_opened_without_the_writer_lock_never_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let (d, mut stale) = unlock_with(&path, "correct horse", false).unwrap();
        // Meanwhile the other process changes the password (a new data key).
        change_password(&path, &mut u, &data, "correct horse", "battery staple").unwrap();
        let now = std::fs::read(&path).unwrap();
        assert!(save(&path, &stale, &d).map(|_| ()).unwrap_err().to_string().contains("Lock and unlock"));
        assert!(stale.check_current().is_err());
        assert!(remove_recovery(&path, &mut stale, &d).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), now, "the newer vault is untouched");
        assert!(unlock(&path, "battery staple").is_ok());
    }

    #[test]
    fn a_v2_file_edited_to_say_v1_reads_as_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        set_recovery(&path, &mut u, &data, KdfParams::fast()).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v["version"] = serde_json::json!(1);
        std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        let err = unlock(&path, "correct horse").map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("damaged"), "{err}");
    }

    /// The first v2 layout (no save id, no presence tags) still opens, and is rewritten in
    /// today's layout with its recovery key still working.
    #[test]
    fn the_first_v2_layout_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.wmv");
        let data = sample();
        let mut u = create_with(&path, "correct horse", &data, KdfParams::fast()).unwrap();
        let prepared = recovery_prepare(KdfParams::fast()).unwrap();
        let shown = prepared.display();
        let secret = prepared.secret.clone();
        recovery_commit(&path, &mut u, &data, prepared).unwrap();
        // Rewrite it the way the first v2 build did.
        let mut f = parse_file(&std::fs::read(&path).unwrap()).unwrap();
        let plain = crypto::to_json_zeroizing(&data).unwrap();
        f.save_id = None;
        f.payload = crypto::b64(&crypto::seal(&u.data_key, &plain, &payload_aad(&f.header, None, false)).unwrap());
        let public = crypto::x25519_public(&secret);
        let r0_aad = recovery_aad(&f.header, true);
        f.header.recovery.as_mut().unwrap().wrapped_key = crypto::b64(&crypto::seal_to(&public, u.data_key.as_ref(), D_RECOVERY, &r0_aad).unwrap());
        std::fs::write(&path, serde_json::to_vec(&f).unwrap()).unwrap();
        assert!(unlock_with_recovery(&path, &shown).is_ok());

        let (d, _) = unlock(&path, "correct horse").unwrap();
        assert_eq!(d.hosts[0].label, "prod");
        assert!(parse_file(&std::fs::read(&path).unwrap()).unwrap().save_id.is_some(), "rewritten in today's layout");
        assert!(unlock_with_recovery(&path, &shown).is_ok());
        assert!(unlock(&path, "correct horse").is_ok());
    }

    #[test]
    fn header_fields_are_told_apart_when_missing_or_empty() {
        let mut h = Header { format: FORMAT.into(), version: VERSION, kdf: KdfParams::fast(), wrapped_key: String::new(), recovery: None };
        let r = |public_key: Option<&str>, legacy_wrap: Option<&str>| Recovery {
            kdf: KdfParams { salt: "c2FsdHNhbHRzYWx0".into(), ..KdfParams::fast() },
            wrapped_key: String::new(),
            created_at: 1,
            public_key: public_key.map(Into::into),
            legacy_wrap: legacy_wrap.map(Into::into),
        };
        h.recovery = Some(r(None, None));
        let none = header_aad(&h, false);
        h.recovery = Some(r(Some(""), None));
        assert_ne!(header_aad(&h, false), none);
        h.recovery = Some(r(None, Some("")));
        assert_ne!(header_aad(&h, false), none);
    }
}
