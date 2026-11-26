//! Optional end-to-end encrypted sync through a folder the user already syncs.
//!
//! Every device writes one file, `<folder>/watermelon-sync/<device-id>.wms`: its
//! filtered vault as JSON, sealed with XChaCha20-Poly1305 under the shared sync key.
//! Devices read the others' files and merge them last-writer-wins. The folder only
//! ever holds ciphertext.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;
use zeroize::Zeroizing;

use crate::crypto::{self, KEY_LEN};
use crate::error::{Result, invalid};
use crate::model::{DeviceInfo, Folder, Host, Id, Identity, KeyRecord, KnownHost, Snippet, SyncWhat, Tunnel, VaultData, Workspace};

/// Additional data bound to every snapshot.
pub const SYNC_AAD: &[u8] = b"watermelon-sync/v1";
/// Folder created inside the user's sync folder.
pub const SYNC_DIR: &str = "watermelon-sync";
const SNAPSHOT_EXT: &str = "wms";
/// Larger files are not read.
const MAX_SNAPSHOT: u64 = 64 * 1024 * 1024;
/// Commands kept per host after merging histories.
const MAX_HISTORY: usize = 1000;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncSnapshot {
    pub device: DeviceInfo,
    pub created_at: i64,
    pub data: VaultData,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    pub devices: Vec<DeviceInfo>,
    /// Device files that couldn't be decrypted with this device's sync key (skipped).
    pub unreadable: usize,
    /// Something the user should know about this sync (why files were skipped, …).
    pub warning: Option<String>,
}

/// The snapshots that could be read, and how many files couldn't.
#[derive(Debug, Default)]
pub struct ReadResult {
    pub snapshots: Vec<SyncSnapshot>,
    pub unreadable: usize,
}

pub fn new_sync_key() -> String {
    let key = crypto::random_key();
    crypto::b64(key.as_ref())
}

fn decode_key(sync_key_b64: &str) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let raw = Zeroizing::new(crypto::unb64(sync_key_b64)?);
    if raw.len() != KEY_LEN {
        return Err(invalid("the sync key must be 32 bytes"));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&raw);
    Ok(key)
}

/// Tombstone id for a trusted host key, so removing one propagates like other deletions.
pub fn known_host_tombstone_id(host: &str, port: u16) -> String {
    format!("knownHost:{}:{port}", host.to_lowercase())
}

/// A filtered copy of `data` honoring `what` (secrets only for allowed keys/hosts).
///
/// `hosts` covers hosts, folders, tunnels, workspaces and trusted host keys; key
/// records always travel (they hold no secret), their private material only for the
/// ids in `what.keys`. Saved passwords go with their host or identity. Tombstones and
/// the device list always travel. The sync key itself never does.
pub fn snapshot(data: &VaultData, what: &SyncWhat, device: &DeviceInfo) -> SyncSnapshot {
    let mut out = VaultData { version: data.version, ..Default::default() };
    if what.hosts {
        out.hosts = data.hosts.clone();
        out.folders = data.folders.clone();
        out.tunnels = data.tunnels.clone();
        out.workspaces = data.workspaces.clone();
        out.known_hosts = data.known_hosts.clone();
        for h in &data.hosts {
            let k = format!("host:{}", h.id);
            if let Some(v) = data.secrets.get(&k) {
                out.secrets.insert(k, v.clone());
            }
        }
    }
    if what.identities {
        out.identities = data.identities.clone();
        for i in &data.identities {
            let k = format!("identity:{}", i.id);
            if let Some(v) = data.secrets.get(&k) {
                out.secrets.insert(k, v.clone());
            }
        }
    }
    if what.snippets {
        out.snippets = data.snippets.clone();
    }
    out.keys = data.keys.clone();
    for id in &what.keys {
        if data.keys.iter().any(|k| k.id == *id)
            && let Some(m) = data.key_material.get(id)
        {
            out.key_material.insert(id.clone(), m.clone());
        }
    }
    if what.history {
        out.history = data.history.clone();
    }
    out.tombstones = data.tombstones.clone();
    out.devices = data.devices.clone();
    out.sync_key = None;
    SyncSnapshot { device: device.clone(), created_at: crate::model::now_ms(), data: out }
}

/// `<folder>/watermelon-sync/<device-id>.wms`
pub fn snapshot_path(folder: &Path, device_id: &str) -> Result<PathBuf> {
    let ok = !device_id.is_empty()
        && device_id.len() <= 128
        && device_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && crate::sanitize::is_safe_component(device_id);
    if !ok {
        return Err(invalid("invalid device id"));
    }
    Ok(folder.join(SYNC_DIR).join(format!("{device_id}.{SNAPSHOT_EXT}")))
}

/// Writes `<folder>/watermelon-sync/<device-id>.wms`, encrypted with the sync key.
pub fn write_snapshot(folder: &Path, sync_key_b64: &str, snap: &SyncSnapshot) -> crate::Result<()> {
    let key = decode_key(sync_key_b64)?;
    let path = snapshot_path(folder, &snap.device.id)?;
    let mut plain = snap.clone();
    plain.data.sync_key = None;
    let json = Zeroizing::new(serde_json::to_vec(&plain)?);
    let sealed = crypto::seal(&key, &json, SYNC_AAD)?;
    crate::paths::write_private(&path, &sealed)?;
    Ok(())
}

/// Reads and decrypts every device snapshot in the folder (skips our own device id).
///
/// Files that fail to decrypt (half-synced, from another sync group, or still sealed with
/// an older key after a device was revoked) are skipped and counted: sync goes on with
/// the rest instead of failing until every device is paired again. Copies of one
/// device's file (sync conflicts) collapse to the newest.
pub fn read_snapshots(folder: &Path, sync_key_b64: &str, own_device_id: &str) -> crate::Result<ReadResult> {
    let key = decode_key(sync_key_b64)?;
    let dir = folder.join(SYNC_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadResult::default()),
        Err(e) => return Err(e.into()),
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            !name.starts_with('.') && p.extension().is_some_and(|x| x == SNAPSHOT_EXT) && p.file_stem().is_some_and(|s| s != own_device_id)
        })
        .collect();
    paths.sort();

    let mut by_device: HashMap<String, SyncSnapshot> = HashMap::new();
    let mut failed = 0usize;
    for path in paths {
        match read_one(&path, &key) {
            Some(snap) => {
                if snap.device.id.is_empty() || snap.device.id == own_device_id {
                    continue;
                }
                match by_device.get(&snap.device.id) {
                    Some(prev) if prev.created_at >= snap.created_at => {}
                    _ => {
                        by_device.insert(snap.device.id.clone(), snap);
                    }
                }
            }
            None => {
                failed += 1;
                log::warn!("skipping unreadable sync file {}", path.display());
            }
        }
    }
    let mut out: Vec<SyncSnapshot> = by_device.into_values().collect();
    out.sort_by(|a, b| a.device.id.cmp(&b.device.id));
    Ok(ReadResult { snapshots: out, unreadable: failed })
}

fn read_one(path: &Path, key: &[u8; KEY_LEN]) -> Option<SyncSnapshot> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_SNAPSHOT {
        return None;
    }
    let sealed = std::fs::read(path).ok()?;
    let plain = crypto::open(key, &sealed, SYNC_AAD).ok()?;
    let mut snap: SyncSnapshot = serde_json::from_slice(&plain).ok()?;
    snap.data.sync_key = None;
    Some(snap)
}

/// Collections merged by id and `updated_at`.
trait Synced: Clone {
    fn sync_id(&self) -> &str;
    fn stamp(&self) -> i64;
}

macro_rules! synced {
    ($($t:ty),*) => {$(
        impl Synced for $t {
            fn sync_id(&self) -> &str {
                &self.id
            }
            fn stamp(&self) -> i64 {
                self.updated_at
            }
        }
    )*};
}
synced!(Host, Folder, Identity, KeyRecord, Snippet, Tunnel, Workspace);

#[derive(Default)]
struct Tally {
    added: usize,
    updated: usize,
    deleted: usize,
}

fn tombstoned(tombstones: &BTreeMap<Id, i64>, id: &str, stamp: i64) -> bool {
    tombstones.get(id).is_some_and(|t| *t >= stamp)
}

/// Last-writer-wins for one collection. Returns the ids taken from `remote`.
fn merge_list<T: Synced>(local: &mut Vec<T>, remote: &[T], tombstones: &BTreeMap<Id, i64>, tally: &mut Tally) -> HashSet<String> {
    let mut changed = HashSet::new();
    for r in remote {
        let id = r.sync_id();
        if id.is_empty() || tombstoned(tombstones, id, r.stamp()) {
            continue;
        }
        match local.iter_mut().find(|l| l.sync_id() == id) {
            Some(l) => {
                if r.stamp() > l.stamp() {
                    *l = r.clone();
                    tally.updated += 1;
                    changed.insert(id.to_string());
                }
            }
            None => {
                local.push(r.clone());
                tally.added += 1;
                changed.insert(id.to_string());
            }
        }
    }
    changed
}

/// Drops items covered by a tombstone at least as new as they are. Returns their ids.
fn purge<T: Synced>(local: &mut Vec<T>, tombstones: &BTreeMap<Id, i64>, tally: &mut Tally) -> Vec<String> {
    let mut removed = Vec::new();
    local.retain(|l| {
        let dead = tombstoned(tombstones, l.sync_id(), l.stamp());
        if dead {
            removed.push(l.sync_id().to_string());
        }
        !dead
    });
    tally.deleted += removed.len();
    removed
}

/// Trusted keys merge per host, port *and* key type: a server has one key per algorithm,
/// and two devices may each have trusted a different one.
fn known_host_key(k: &KnownHost) -> String {
    format!("{}:{}", known_host_tombstone_id(&k.host, k.port), k.algorithm)
}

fn merge_known_hosts(local: &mut Vec<KnownHost>, remote: &[KnownHost], tombstones: &BTreeMap<Id, i64>, tally: &mut Tally) {
    for r in remote {
        let key = known_host_key(r);
        // Deleting trusted keys removes the host:port as a whole.
        if r.host.is_empty() || tombstoned(tombstones, &known_host_tombstone_id(&r.host, r.port), r.added_at) {
            continue;
        }
        match local.iter_mut().find(|l| known_host_key(l) == key) {
            Some(l) => {
                if r.added_at > l.added_at {
                    *l = r.clone();
                    tally.updated += 1;
                }
            }
            None => {
                local.push(r.clone());
                tally.added += 1;
            }
        }
    }
}

fn merge_device(devices: &mut Vec<DeviceInfo>, d: &DeviceInfo) {
    if d.id.is_empty() {
        return;
    }
    match devices.iter_mut().find(|x| x.id == d.id) {
        Some(x) => {
            let revoked = x.revoked || d.revoked;
            if d.last_seen > x.last_seen {
                *x = d.clone();
            }
            x.revoked = revoked;
        }
        None => devices.push(d.clone()),
    }
}

/// Last-writer-wins merge by `updated_at`, honoring tombstones.
///
/// Only the collections enabled in `what` are touched (key records always). A
/// tombstone at least as new as an item deletes it; an item newer than a tombstone
/// survives. Trusted host keys merge by host and port. Snapshots from revoked devices
/// are ignored, and revocation is sticky.
pub fn merge(data: &mut VaultData, snaps: &[SyncSnapshot], what: &SyncWhat) -> MergeReport {
    // Devices first, so a revocation announced by any device applies to this merge.
    for s in snaps {
        for d in &s.data.devices {
            merge_device(&mut data.devices, d);
        }
        let mut me = s.device.clone();
        me.last_seen = me.last_seen.max(s.created_at);
        merge_device(&mut data.devices, &me);
    }
    let revoked: HashSet<&str> = data.devices.iter().filter(|d| d.revoked).map(|d| d.id.as_str()).collect();
    let live: Vec<&SyncSnapshot> = snaps.iter().filter(|s| !revoked.contains(s.device.id.as_str())).collect();

    for s in &live {
        for (id, t) in &s.data.tombstones {
            let e = data.tombstones.entry(id.clone()).or_insert(*t);
            *e = (*e).max(*t);
        }
    }
    let tombs = data.tombstones.clone();
    let mut tally = Tally::default();
    let mut changed_hosts = HashSet::new();
    let mut changed_identities = HashSet::new();
    let mut changed_keys = HashSet::new();

    for s in &live {
        let r = &s.data;
        if what.hosts {
            changed_hosts.extend(merge_list(&mut data.hosts, &r.hosts, &tombs, &mut tally));
            merge_list(&mut data.folders, &r.folders, &tombs, &mut tally);
            merge_list(&mut data.tunnels, &r.tunnels, &tombs, &mut tally);
            merge_list(&mut data.workspaces, &r.workspaces, &tombs, &mut tally);
            merge_known_hosts(&mut data.known_hosts, &r.known_hosts, &tombs, &mut tally);
        }
        if what.identities {
            changed_identities.extend(merge_list(&mut data.identities, &r.identities, &tombs, &mut tally));
        }
        if what.snippets {
            merge_list(&mut data.snippets, &r.snippets, &tombs, &mut tally);
        }
        changed_keys.extend(merge_list(&mut data.keys, &r.keys, &tombs, &mut tally));
    }

    // Deletions.
    let mut dead_hosts = Vec::new();
    let mut dead_identities = Vec::new();
    if what.hosts {
        dead_hosts = purge(&mut data.hosts, &tombs, &mut tally);
        purge(&mut data.folders, &tombs, &mut tally);
        purge(&mut data.tunnels, &tombs, &mut tally);
        purge(&mut data.workspaces, &tombs, &mut tally);
        let before = data.known_hosts.len();
        data.known_hosts.retain(|k| !tombstoned(&tombs, &known_host_tombstone_id(&k.host, k.port), k.added_at));
        tally.deleted += before - data.known_hosts.len();
    }
    if what.identities {
        dead_identities = purge(&mut data.identities, &tombs, &mut tally);
    }
    if what.snippets {
        purge(&mut data.snippets, &tombs, &mut tally);
    }
    let dead_keys = purge(&mut data.keys, &tombs, &mut tally);
    for id in &dead_hosts {
        data.secrets.remove(&format!("host:{id}"));
        data.history.remove(id);
    }
    for id in &dead_identities {
        data.secrets.remove(&format!("identity:{id}"));
    }
    for id in &dead_keys {
        data.key_material.remove(id);
    }

    // Secrets and key material that travel with their records.
    for s in &live {
        let r = &s.data;
        for (k, v) in &r.secrets {
            let take = if let Some(id) = k.strip_prefix("host:") {
                what.hosts && data.hosts.iter().any(|h| h.id == id) && (changed_hosts.contains(id) || !data.secrets.contains_key(k))
            } else if let Some(id) = k.strip_prefix("identity:") {
                what.identities
                    && data.identities.iter().any(|i| i.id == id)
                    && (changed_identities.contains(id) || !data.secrets.contains_key(k))
            } else {
                false
            };
            if take {
                data.secrets.insert(k.clone(), v.clone());
            }
        }
        for (id, m) in &r.key_material {
            let known = data.keys.iter().any(|k| k.id == *id);
            if known && (changed_keys.contains(id) || !data.key_material.contains_key(id)) {
                data.key_material.insert(id.clone(), m.clone());
            }
        }
        if what.history {
            for (host_id, cmds) in &r.history {
                if !data.hosts.iter().any(|h| h.id == *host_id) {
                    continue;
                }
                let local = data.history.entry(host_id.clone()).or_default();
                let have: HashSet<String> = local.iter().cloned().collect();
                local.extend(cmds.iter().filter(|c| !have.contains(*c)).cloned());
                if local.len() > MAX_HISTORY {
                    let extra = local.len() - MAX_HISTORY;
                    local.drain(..extra);
                }
            }
        }
    }

    MergeReport { added: tally.added, updated: tally.updated, deleted: tally.deleted, devices: data.devices.clone(), ..Default::default() }
}

// ----------------------------------------------------------------- pairing

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAIR_GROUP: usize = 5;

fn pairing_checksum(key: &[u8]) -> [u8; 2] {
    let mut h = sha2::Sha256::new();
    h.update(b"watermelon-pair/v1");
    h.update(key);
    let d = h.finalize();
    [d[0], d[1]]
}

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 8 / 5 + 1);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in data {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(CROCKFORD[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(CROCKFORD[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_value(c: char) -> Option<u32> {
    let c = match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    };
    CROCKFORD.iter().position(|&x| x as char == c).map(|p| p as u32)
}

/// Decodes exactly `len` bytes; padding bits must be zero.
fn base32_decode(s: &str, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.chars() {
        acc = (acc << 5) | base32_value(c)?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    (out.len() == len && acc == 0 && bits < 5).then_some(out)
}

/// Human-friendly pairing code that carries the sync key (with a checksum).
/// Crockford base32 of key + 2 checksum bytes, in groups of five: 11 groups.
/// Returns an empty string when the key is not a valid sync key.
pub fn pairing_code(sync_key_b64: &str) -> String {
    let Ok(key) = decode_key(sync_key_b64) else { return String::new() };
    let mut payload = Zeroizing::new(Vec::with_capacity(KEY_LEN + 2));
    payload.extend_from_slice(key.as_ref());
    payload.extend_from_slice(&pairing_checksum(key.as_ref()));
    let text = Zeroizing::new(base32_encode(&payload));
    let groups: Vec<&str> = text.as_bytes().chunks(PAIR_GROUP).map(|c| std::str::from_utf8(c).expect("ASCII")).collect();
    groups.join("-")
}

/// Accepts the code in any case, with or without dashes and spaces, and with the usual
/// Crockford look-alikes (O for 0, I and L for 1).
pub fn parse_pairing_code(code: &str) -> crate::Result<String> {
    let cleaned: Zeroizing<String> = Zeroizing::new(code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect());
    let expected = ((KEY_LEN + 2) * 8).div_ceil(5);
    if cleaned.chars().count() != expected {
        return Err(invalid("the pairing code has the wrong length"));
    }
    let payload = Zeroizing::new(base32_decode(&cleaned, KEY_LEN + 2).ok_or_else(|| invalid("the pairing code has invalid characters"))?);
    let (key, sum) = payload.split_at(KEY_LEN);
    if pairing_checksum(key) != sum {
        return Err(invalid("the pairing code is mistyped (checksum mismatch)"));
    }
    Ok(crypto::b64(key))
}

/// Short confirmation code both devices show, e.g. "482 · 913".
pub fn confirmation_code(sync_key_b64: &str) -> String {
    let mut h = sha2::Sha256::new();
    h.update(b"watermelon-confirm/v1");
    match decode_key(sync_key_b64) {
        Ok(key) => h.update(key.as_ref()),
        Err(_) => h.update(sync_key_b64.as_bytes()),
    }
    let d = h.finalize();
    let n = u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]) % 1_000_000;
    format!("{:03} · {:03}", n / 1000, n % 1000)
}

/// QR code as an SVG string (no XML declaration, so it can be inlined in HTML).
/// Empty when the text is too long for a QR code.
pub fn qr_svg(text: &str) -> String {
    use qrcode::render::svg;
    use qrcode::{EcLevel, QrCode};
    let Ok(code) = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M) else { return String::new() };
    let image = code.render::<svg::Color>().min_dimensions(240, 240).quiet_zone(true).build();
    match image.find("<svg") {
        Some(i) => image[i..].to_string(),
        None => image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeviceInfo, Folder, Host, Identity, KeyRecord, KnownHost, Snippet};

    fn dev(id: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: format!("{id} laptop"),
            platform: "linux".into(),
            app_version: "0.1.0".into(),
            last_seen: 1,
            revoked: false,
        }
    }

    fn host(id: &str, label: &str, at: i64) -> Host {
        Host { id: id.into(), label: label.into(), address: format!("{label}.example"), updated_at: at, ..Default::default() }
    }

    fn sample() -> VaultData {
        let mut d = VaultData { version: 1, ..Default::default() };
        d.hosts = vec![host("h1", "web", 10), host("h2", "db", 10)];
        d.folders = vec![Folder { id: "f1".into(), name: "Prod".into(), updated_at: 10, ..Default::default() }];
        d.identities = vec![Identity { id: "i1".into(), name: "deploy".into(), updated_at: 10, ..Default::default() }];
        d.keys = vec![
            KeyRecord { id: "k1".into(), name: "synced".into(), updated_at: 10, ..Default::default() },
            KeyRecord { id: "k2".into(), name: "local only".into(), updated_at: 10, ..Default::default() },
        ];
        d.key_material.insert("k1".into(), "PEM-K1".into());
        d.key_material.insert("k2".into(), "PEM-K2".into());
        d.secrets.insert("host:h1".into(), "host-pass".into());
        d.secrets.insert("identity:i1".into(), "identity-pass".into());
        d.history.insert("h1".into(), vec!["ls".into(), "uptime".into()]);
        d.snippets = vec![Snippet { id: "s1".into(), name: "disk".into(), command: "df -h".into(), updated_at: 10, ..Default::default() }];
        d.known_hosts =
            vec![KnownHost { host: "web.example".into(), port: 22, algorithm: "ssh-ed25519".into(), added_at: 10, ..Default::default() }];
        d.tombstones.insert("old".into(), 5);
        d.devices = vec![dev("A")];
        d.sync_key = Some(new_sync_key());
        d
    }

    #[test]
    fn sync_keys() {
        let a = new_sync_key();
        assert_eq!(crypto::unb64(&a).unwrap().len(), 32);
        assert_ne!(a, new_sync_key());
        assert!(decode_key("c2hvcnQ=").is_err());
    }

    #[test]
    fn snapshot_filters_by_what() {
        let data = sample();
        let what = SyncWhat {
            hosts: true,
            identities: false,
            keys: vec!["k1".into(), "missing".into()],
            snippets: false,
            settings: true,
            history: false,
        };
        let s = snapshot(&data, &what, &dev("A"));
        assert_eq!(s.device.id, "A");
        assert_eq!(s.data.hosts.len(), 2);
        assert_eq!(s.data.folders.len(), 1);
        assert_eq!(s.data.known_hosts.len(), 1);
        assert!(s.data.identities.is_empty());
        assert!(s.data.snippets.is_empty());
        assert_eq!(s.data.keys.len(), 2, "key records always travel");
        assert_eq!(s.data.key_material.keys().collect::<Vec<_>>(), vec!["k1"]);
        assert_eq!(s.data.secrets.keys().collect::<Vec<_>>(), vec!["host:h1"]);
        assert!(s.data.history.is_empty());
        assert!(s.data.sync_key.is_none());
        assert_eq!(s.data.tombstones.len(), 1);

        let all = SyncWhat { hosts: true, identities: true, keys: vec![], snippets: true, settings: true, history: true };
        let s = snapshot(&data, &all, &dev("A"));
        assert_eq!(s.data.secrets.len(), 2);
        assert_eq!(s.data.history.len(), 1);
        assert_eq!(s.data.snippets.len(), 1);
        assert!(s.data.key_material.is_empty());

        let nothing = SyncWhat { hosts: false, identities: false, keys: vec![], snippets: false, settings: false, history: false };
        let s = snapshot(&data, &nothing, &dev("A"));
        assert!(s.data.hosts.is_empty() && s.data.secrets.is_empty() && s.data.known_hosts.is_empty());
    }

    #[test]
    fn write_read_roundtrip_and_wrong_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = new_sync_key();
        let what = SyncWhat::default();
        let data = sample();
        write_snapshot(dir.path(), &key, &snapshot(&data, &what, &dev("A"))).unwrap();
        write_snapshot(dir.path(), &key, &snapshot(&data, &what, &dev("B"))).unwrap();
        let file = dir.path().join("watermelon-sync/A.wms");
        let raw = std::fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("host-pass"), "the file is ciphertext");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let snaps = read_snapshots(dir.path(), &key, "A").unwrap().snapshots;
        assert_eq!(snaps.len(), 1, "our own file is skipped");
        assert_eq!(snaps[0].device.id, "B");
        assert_eq!(snaps[0].data.hosts.len(), 2);
        assert_eq!(snaps[0].data.secrets.get("host:h1").map(String::as_str), Some("host-pass"));
        assert!(snaps[0].data.sync_key.is_none());
        assert_eq!(read_snapshots(dir.path(), &key, "C").unwrap().snapshots.len(), 2);

        // A wrong (or rotated) key reads nothing, and says how many files it skipped
        // instead of failing the whole sync.
        let other = read_snapshots(dir.path(), &new_sync_key(), "C").unwrap();
        assert!(other.snapshots.is_empty());
        assert_eq!(other.unreadable, 2);
        // One damaged file is skipped, the rest still sync.
        let mut bad = raw.clone();
        bad[40] ^= 1;
        std::fs::write(&file, bad).unwrap();
        let read = read_snapshots(dir.path(), &key, "C").unwrap();
        assert_eq!(read.snapshots.len(), 1);
        assert_eq!(read.unreadable, 1);
        assert_eq!(read.snapshots[0].device.id, "B");
        // No folder yet: nothing to read.
        assert!(read_snapshots(&dir.path().join("nope"), &key, "A").unwrap().snapshots.is_empty());
        // Device ids cannot escape the folder.
        let mut evil = snapshot(&data, &what, &dev("A"));
        evil.device.id = "../../etc/x".into();
        assert!(write_snapshot(dir.path(), &key, &evil).is_err());
        assert!(write_snapshot(dir.path(), "not base64!", &snapshot(&data, &what, &dev("A"))).is_err());
    }

    #[test]
    fn conflict_copies_collapse_to_newest() {
        let dir = tempfile::tempdir().unwrap();
        let key = new_sync_key();
        let mut old = snapshot(&sample(), &SyncWhat::default(), &dev("B"));
        old.created_at = 1;
        old.data.hosts[0].label = "old".into();
        let mut new = old.clone();
        new.created_at = 2;
        new.data.hosts[0].label = "new".into();
        write_snapshot(dir.path(), &key, &old).unwrap();
        std::fs::rename(dir.path().join("watermelon-sync/B.wms"), dir.path().join("watermelon-sync/B.sync-conflict-1.wms")).unwrap();
        write_snapshot(dir.path(), &key, &new).unwrap();
        let snaps = read_snapshots(dir.path(), &key, "A").unwrap().snapshots;
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].data.hosts[0].label, "new");
    }

    fn remote(device: &str, data: VaultData) -> SyncSnapshot {
        SyncSnapshot { device: dev(device), created_at: 100, data }
    }

    #[test]
    fn merge_last_writer_wins() {
        let mut local = sample();
        local.hosts.push(host("h3", "local-newer", 50));
        let mut r = VaultData {
            hosts: vec![host("h1", "web-renamed", 20), host("h3", "remote-older", 40), host("h4", "brand-new", 30)],
            ..Default::default()
        };
        r.secrets.insert("host:h1".into(), "new-pass".into());
        r.secrets.insert("host:h4".into(), "h4-pass".into());
        r.secrets.insert("host:h3".into(), "stale-pass".into());
        r.secrets.insert("host:h2".into(), "filled-in".into());
        local.secrets.insert("host:h3".into(), "local-pass".into());
        r.snippets = vec![Snippet { id: "s2".into(), updated_at: 5, ..Default::default() }];
        let what = SyncWhat { snippets: false, ..Default::default() };
        let rep = merge(&mut local, &[remote("B", r)], &what);
        let label = |id: &str| local.hosts.iter().find(|h| h.id == id).map(|h| h.label.clone());
        assert_eq!(label("h1").as_deref(), Some("web-renamed"));
        assert_eq!(label("h3").as_deref(), Some("local-newer"));
        assert_eq!(label("h4").as_deref(), Some("brand-new"));
        assert_eq!((rep.added, rep.updated, rep.deleted), (1, 1, 0));
        assert_eq!(local.secrets.get("host:h1").map(String::as_str), Some("new-pass"));
        assert_eq!(local.secrets.get("host:h4").map(String::as_str), Some("h4-pass"));
        assert_eq!(local.secrets.get("host:h3").map(String::as_str), Some("local-pass"), "an older record does not bring its secret");
        assert_eq!(local.secrets.get("host:h2").map(String::as_str), Some("filled-in"), "a missing secret is filled in");
        assert_eq!(local.snippets.len(), 1, "snippet sync is off");
        assert!(rep.devices.iter().any(|d| d.id == "B" && d.last_seen == 100));

        // Merging the same snapshot again changes nothing.
        let r2 = VaultData { hosts: vec![host("h1", "web-renamed", 20)], ..Default::default() };
        let rep = merge(&mut local, &[remote("B", r2)], &what);
        assert_eq!((rep.added, rep.updated, rep.deleted), (0, 0, 0));
    }

    #[test]
    fn merge_tombstones() {
        let mut local = sample();
        local.hosts.push(host("h5", "edited-after-delete", 200));
        local.tombstones.insert("h9".into(), 150);
        let mut r = VaultData::default();
        // h2 was deleted remotely after its last local edit; h5 was deleted before it was
        // edited here; h9 was deleted here and the remote still has an old copy; h10 is
        // newer than our tombstone for it and comes back.
        r.tombstones.insert("h2".into(), 50);
        r.tombstones.insert("h5".into(), 100);
        r.tombstones.insert("k1".into(), 60);
        r.hosts = vec![host("h9", "deleted-here", 120), host("h10", "revived", 300)];
        local.tombstones.insert("h10".into(), 250);
        let rep = merge(&mut local, &[remote("B", r)], &SyncWhat::default());
        let ids: Vec<&str> = local.hosts.iter().map(|h| h.id.as_str()).collect();
        assert!(!ids.contains(&"h2"));
        assert!(ids.contains(&"h5"), "newer than the tombstone");
        assert!(!ids.contains(&"h9"));
        assert!(ids.contains(&"h10"));
        assert!(!local.keys.iter().any(|k| k.id == "k1"));
        assert!(!local.key_material.contains_key("k1"), "material goes with its record");
        assert_eq!(local.tombstones.get("h2"), Some(&50));
        assert_eq!(rep.deleted, 2);
        assert_eq!(rep.added, 1);
    }

    #[test]
    fn merge_known_hosts_keys_devices_history() {
        let mut local = sample();
        let mut r = VaultData {
            known_hosts: vec![
                KnownHost {
                    host: "WEB.example".into(),
                    port: 22,
                    algorithm: "ssh-ed25519".into(),
                    fingerprint: "SHA256:new".into(),
                    added_at: 20,
                    ..Default::default()
                },
                KnownHost { host: "db.example".into(), port: 2222, added_at: 5, ..Default::default() },
                KnownHost { host: "gone.example".into(), port: 22, added_at: 5, ..Default::default() },
                // another key type for a host this device already trusts: added next to it
                KnownHost {
                    host: "web.example".into(),
                    port: 22,
                    algorithm: "ecdsa-sha2-nistp256".into(),
                    fingerprint: "SHA256:ec".into(),
                    added_at: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        r.tombstones.insert(known_host_tombstone_id("gone.example", 22), 6);
        r.keys = vec![KeyRecord { id: "k3".into(), name: "from B".into(), updated_at: 30, ..Default::default() }];
        r.key_material.insert("k3".into(), "PEM-K3".into());
        r.key_material.insert("k2".into(), "PEM-K2-REMOTE".into());
        r.key_material.insert("unknown".into(), "PEM-X".into());
        r.history.insert("h1".into(), vec!["uptime".into(), "htop".into()]);
        r.history.insert("nohost".into(), vec!["x".into()]);
        let mut revoked_c = dev("C");
        revoked_c.revoked = true;
        r.devices = vec![revoked_c, dev("A")];
        let c_data = VaultData { hosts: vec![host("evil", "from-revoked", 999)], ..Default::default() };
        let what = SyncWhat { history: true, ..Default::default() };
        merge(&mut local, &[remote("B", r), remote("C", c_data)], &what);

        assert_eq!(local.known_hosts.len(), 3);
        assert_eq!(local.known_hosts[0].fingerprint, "SHA256:new", "newer key of the same type for the same host:port wins");
        assert!(local.known_hosts.iter().any(|k| k.algorithm == "ecdsa-sha2-nistp256" && k.fingerprint == "SHA256:ec"), "other key types merge separately");
        assert!(local.known_hosts.iter().any(|k| k.host == "db.example" && k.port == 2222));
        assert!(!local.known_hosts.iter().any(|k| k.host == "gone.example"));
        assert_eq!(local.key_material.get("k3").map(String::as_str), Some("PEM-K3"));
        assert_eq!(local.key_material.get("k2").map(String::as_str), Some("PEM-K2"), "local material is kept when the record did not change");
        assert!(!local.key_material.contains_key("unknown"));
        assert_eq!(local.history["h1"], vec!["ls", "uptime", "htop"]);
        assert!(!local.history.contains_key("nohost"));
        assert!(!local.hosts.iter().any(|h| h.id == "evil"), "revoked devices are ignored");
        let c = local.devices.iter().find(|d| d.id == "C").unwrap();
        assert!(c.revoked);
        // Revocation is sticky even when the device itself reports later.
        let mut c_again = dev("C");
        c_again.last_seen = 10_000;
        let rep = merge(&mut local, &[SyncSnapshot { device: c_again, created_at: 10_000, data: VaultData::default() }], &what);
        assert!(rep.devices.iter().find(|d| d.id == "C").unwrap().revoked);
    }

    #[test]
    fn end_to_end_between_two_devices() {
        let dir = tempfile::tempdir().unwrap();
        let key = new_sync_key();
        let what = SyncWhat::default();
        let mut a = sample();
        let mut b = VaultData::default();
        write_snapshot(dir.path(), &key, &snapshot(&a, &what, &dev("A"))).unwrap();
        let rep = merge(&mut b, &read_snapshots(dir.path(), &key, "B").unwrap().snapshots, &what);
        assert_eq!(b.hosts.len(), 2);
        assert_eq!(b.identities.len(), 1);
        assert!(rep.added >= 5);
        // B deletes h2 and renames h1; A picks both up.
        b.hosts.retain(|h| h.id != "h2");
        b.tombstones.insert("h2".into(), 500);
        b.hosts[0].label = "renamed on B".into();
        b.hosts[0].updated_at = 500;
        write_snapshot(dir.path(), &key, &snapshot(&b, &what, &dev("B"))).unwrap();
        merge(&mut a, &read_snapshots(dir.path(), &key, "A").unwrap().snapshots, &what);
        assert_eq!(a.hosts.len(), 1);
        assert_eq!(a.hosts[0].label, "renamed on B");
        assert!(!a.secrets.contains_key("host:h2"));
    }

    #[test]
    fn pairing_code_roundtrip_and_checksum() {
        for _ in 0..20 {
            let key = new_sync_key();
            let code = pairing_code(&key);
            assert_eq!(code.len(), 55 + 10);
            assert_eq!(code.split('-').count(), 11);
            assert!(code.chars().all(|c| c == '-' || CROCKFORD.contains(&(c as u8))));
            assert_eq!(parse_pairing_code(&code).unwrap(), key);
            assert_eq!(parse_pairing_code(&code.to_lowercase().replace('-', " ")).unwrap(), key);
        }
        let key = crypto::b64(&[0u8; 32]);
        let code = pairing_code(&key);
        assert!(code.starts_with("00000-"));
        // Look-alikes are accepted.
        assert_eq!(parse_pairing_code(&code.replace('0', "O")).unwrap(), key);

        let key = crypto::b64(&std::array::from_fn::<u8, 32, _>(|i| i as u8 * 7 + 1));
        let code = pairing_code(&key);
        // One mistyped character is caught.
        let pos = code.find(|c: char| c != '-').unwrap() + 3;
        let mut chars: Vec<char> = code.chars().collect();
        chars[pos] = if chars[pos] == 'A' { 'B' } else { 'A' };
        let typo: String = chars.into_iter().collect();
        let err = parse_pairing_code(&typo).unwrap_err();
        assert!(err.to_string().contains("checksum") || err.to_string().contains("invalid"), "{err}");
        assert!(parse_pairing_code(&code[..code.len() - 1]).is_err());
        assert!(parse_pairing_code(&code.replacen(|c: char| c != '-', "U", 1)).is_err());
        assert_eq!(pairing_code("bad"), "");
    }

    #[test]
    fn confirmation_codes() {
        let key = new_sync_key();
        let code = confirmation_code(&key);
        assert_eq!(code, confirmation_code(&key));
        let digits: String = code.chars().filter(char::is_ascii_digit).collect();
        assert_eq!(digits.len(), 6);
        assert_eq!(code.chars().nth(3), Some(' '));
        assert_eq!(&code[4..6], "·");
        assert_ne!(code, confirmation_code(&new_sync_key()));
    }

    #[test]
    fn qr_codes() {
        let svg = qr_svg(&pairing_code(&new_sync_key()));
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("<path"));
        assert_eq!(qr_svg(&"x".repeat(5000)), "");
    }
}
