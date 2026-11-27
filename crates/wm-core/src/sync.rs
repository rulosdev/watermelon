//! Optional end-to-end encrypted sync through a folder the user already syncs (format v2).
//!
//! In `<folder>/watermelon-sync/`, where nothing reads without a member's keys:
//! - `roster.<device>.wmr`: the sync group as that device knows it. Its members' Ed25519
//!   (signing) and X25519 public keys and who added each, the revoked device ids, the
//!   current epoch, and a key box: the epoch's group key sealed to each member. Signed by
//!   that device. One file per device, so no device ever writes over another's roster (a
//!   new device always finds the one its inviter wrote). Only the exact names of current
//!   members are read, and a file must be signed by the device it is named after.
//! - `<device>.wms`: each device's filtered vault (`snapshot`), sealed with the group key
//!   (additional data: format, group, device, epoch, counter) and signed by the device.
//! - `join-<random>.wmj`: a new device asking to join, sealed under a key derived from the
//!   pairing code. Short-lived.
//!
//! What a device accepts (see `reconcile` for the order it decides in):
//! - A roster only if a current, non-revoked member signed it, with the key this device
//!   already holds for that member, for the same group, not too far ahead. Revocations
//!   are settled first; a roster whose signer ends up revoked counts for nothing. Members
//!   only get added (and each new one is announced). A group key is adopted, from this
//!   device's own key box entry, only from a roster that knows every revocation this
//!   device knows, with a higher epoch (between two keys of one epoch the smaller key id
//!   wins). Learning of a revocation always starts a new epoch.
//! - A snapshot only if a current, non-revoked member signed it, at the current epoch, with
//!   a counter higher than the last one merged from that device (no replays).
//!
//! Revoking a device (and, by default, the devices it added) starts a new epoch whose key
//! is boxed for the others only. They pick it up on their next sync and start one of their
//! own; the revoked device can't read anything written from then on, and nothing it writes
//! is merged anywhere. A device that knows a newer key exists but doesn't have it yet
//! publishes nothing until it does.
//!
//! Pairing: the inviting device shows a code holding a pairing secret and a hash of its
//! signing key. The new device seals a join request (its id, name and public keys) under a
//! key derived from the secret and shows its fingerprint; the inviter shows the same
//! fingerprint and asks before adding it, then writes a roster with its key box entry.
//! The new device accepts only a roster signed by the key whose hash the code holds.
//!
//! Merging is last-writer-wins per record (`updated_at`), with tombstones for deleted
//! records and for forgotten secrets, and time stamps on secrets. Records from other
//! devices go through `validate` like local edits, and a merge that would make jump hosts
//! loop is undone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{self, SecretKey, Transcript};
use crate::error::{Error, Result, invalid};
use crate::model::{
    DeviceInfo, Folder, Host, Id, Identity, KeyRecord, KnownHost, Snippet, SyncWhat, Tunnel, VaultData, Workspace, now_ms, secret_tombstone_id,
};
use crate::paths::write_private;

/// Folder created inside the user's sync folder.
pub const SYNC_DIR: &str = "watermelon-sync";
const SNAPSHOT_EXT: &str = "wms";
const ROSTER_EXT: &str = "wmr";
const JOIN_EXT: &str = "wmj";

const SNAPSHOT_FORMAT: &str = "watermelon-sync";
const ROSTER_FORMAT: &str = "watermelon-roster";
const JOIN_FORMAT: &str = "watermelon-join";
const VERSION: u32 = 2;

const D_SNAPSHOT: &[u8] = b"watermelon-sync/v2/snapshot";
const D_SNAPSHOT_SIG: &[u8] = b"watermelon-sync/v2/snapshot-signature";
const D_ROSTER_SIG: &[u8] = b"watermelon-sync/v2/roster-signature";
const D_KEYBOX: &[u8] = b"watermelon-sync/v2/keybox";
const D_KEY_ID: &[u8] = b"watermelon-sync/v2/key-id";
const D_DIGEST: &[u8] = b"watermelon-sync/v2/digest";
const D_JOIN: &[u8] = b"watermelon-sync/v2/join";
const D_INVITER: &[u8] = b"watermelon-sync/v2/inviter";
const D_PAIR_CHECK: &[u8] = b"watermelon-sync/v2/pairing-check";
const D_FINGERPRINT: &[u8] = b"watermelon-sync/v2/fingerprint";
const D_COMPARE: &[u8] = b"watermelon-sync/v2/pairing-compare";

/// Larger files are not read.
const MAX_SNAPSHOT: u64 = 64 * 1024 * 1024;
const MAX_ROSTER: u64 = 1024 * 1024;
const MAX_JOIN: u64 = 64 * 1024;
/// Matching directory entries kept, and files of each kind read, per sync.
const MAX_DIR_MATCHES: usize = 10_000;
const MAX_SNAPSHOT_FILES: usize = 256;
const MAX_ROSTER_FILES: usize = 96;
const MAX_JOIN_FILES: usize = 32;
const MAX_MEMBERS: usize = 64;
/// Ids ever seen as members; revocations are kept for these only, never dropped.
const MAX_KNOWN: usize = 1024;
const MAX_REVOKED: usize = MAX_KNOWN;
/// How far ahead of ours a roster's epoch may be. Rotations add one; a roster far ahead
/// would only serve to run the epoch out.
const MAX_EPOCH_STEP: u64 = 1024;
const MAX_EPOCH: u64 = 1 << 48;
/// Rosters of another group older than this don't keep a new group out of the folder.
const FOREIGN_ROSTER_AGE: std::time::Duration = std::time::Duration::from_secs(180 * 24 * 60 * 60);
/// Commands kept per host after merging histories.
const MAX_HISTORY: usize = 1000;
/// An unchanged snapshot is still rewritten this often, so "last seen" means something.
const REFRESH_MS: i64 = 24 * 60 * 60 * 1000;
/// Join requests older than this are deleted by whichever device sees them.
const JOIN_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

// ------------------------------------------------------------------ membership

/// A member as rosters list it: public data only.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: Id,
    pub name: String,
    /// Ed25519, base64.
    pub sign_pk: String,
    /// X25519, base64.
    pub dh_pk: String,
    pub added_at: i64,
    /// The member that admitted it (its own id for the device that started the group).
    /// Part of the signed roster, so revoking a device can take the ones it added along.
    #[serde(default)]
    pub added_by: Id,
}

impl Member {
    fn keys(&self) -> Option<([u8; 32], [u8; 32])> {
        Some((crypto::unb64_32(&self.sign_pk).ok()?, crypto::unb64_32(&self.dh_pk).ok()?))
    }

    /// Checked and cleaned, as read from a file.
    fn sanitized(&self) -> Option<Member> {
        self.keys()?;
        let ok = crate::validate::is_id(&self.id) && (self.added_by.is_empty() || crate::validate::is_id(&self.added_by));
        ok.then(|| Member { name: crate::validate::line(&self.name, 64), ..self.clone() })
    }

    fn fingerprint(&self) -> String {
        self.keys().map(|(s, d)| fingerprint(&s, &d)).unwrap_or_default()
    }
}

/// A member this device learned about from another device's roster (not one it admitted).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NewDevice {
    pub id: Id,
    pub name: String,
    pub fingerprint: String,
    /// The name of the device that added it (whose own roster vouches for it).
    pub added_by: Option<String>,
    /// The name of the device whose roster this one learned it from, when that isn't the
    /// device that added it.
    pub via: Option<String>,
}

/// This device's membership in a sync group. Lives in the vault, sealed apart from the
/// rest of `VaultData` (see `vault.rs`), so it never reaches a backup or a snapshot.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    group: String,
    device_id: Id,
    /// Ed25519 seed.
    sign_sk: SecretKey,
    /// X25519 secret.
    dh_sk: SecretKey,
    epoch: u64,
    /// The group key of `epoch`.
    key: SecretKey,
    /// The group key sealed to each member that has been given it (base64).
    keybox: BTreeMap<Id, String>,
    /// Current members, this device included. Revoked ones are only in `revoked`.
    members: Vec<Member>,
    /// Revoked device id -> when. Only ids in `known`, so it stays bounded and no
    /// revocation ever has to be dropped.
    revoked: BTreeMap<Id, i64>,
    /// Every id that has been a member, revoked ones included.
    #[serde(default)]
    known: BTreeSet<Id>,
    /// The highest snapshot counter merged per device.
    seen: BTreeMap<Id, u64>,
    /// The counter of this device's last snapshot.
    counter: u64,
    /// What this device last wrote (content and key) and when, to skip identical rewrites.
    last_digest: String,
    last_write: i64,
    /// Another device revoked this one: it no longer syncs.
    removed: bool,
    /// Which device did, by name.
    #[serde(default)]
    removed_by: Option<String>,
    /// A newer epoch exists whose key nobody has boxed for this device yet.
    waiting_for_key: bool,
    /// This device doesn't publish until it has the newest key (`waiting_for_key`, or
    /// another member already writes with a newer one).
    #[serde(default)]
    holding: bool,
}

/// A device's own keys, before it belongs to a group (while joining).
struct DeviceKeys {
    id: Id,
    sign_sk: SecretKey,
    dh_sk: SecretKey,
}

impl DeviceKeys {
    fn new() -> Self {
        DeviceKeys { id: crate::model::new_id(), sign_sk: SecretKey::random(), dh_sk: SecretKey::random() }
    }

    fn sign_pk(&self) -> [u8; 32] {
        crypto::ed25519_public(self.sign_sk.bytes())
    }

    fn dh_pk(&self) -> [u8; 32] {
        crypto::x25519_public(self.dh_sk.bytes())
    }

    fn member(&self, name: &str, added_by: &str) -> Member {
        Member {
            id: self.id.clone(),
            name: name.into(),
            sign_pk: crypto::b64(&self.sign_pk()),
            dh_pk: crypto::b64(&self.dh_pk()),
            added_at: now_ms(),
            added_by: added_by.into(),
        }
    }
}

/// The group key's public name. A hash of the key, so it goes straight to SHA-256.
fn key_id(group: &str, epoch: u64, key: &[u8; 32]) -> String {
    crypto::b64(&crypto::sha256_parts(D_KEY_ID, &[group.as_bytes(), &epoch.to_be_bytes(), key])[..16])
}

fn keybox_aad(group: &str, epoch: u64, key_id: &str, member: &str) -> Vec<u8> {
    Transcript::new(D_KEYBOX).str(group).u64(epoch).str(key_id).str(member).finish()
}

/// 60 bits as "ABCD-EFGH-JKMN".
fn short_code(digest: &[u8; 32]) -> String {
    let s = base32_encode(&digest[..8]);
    format!("{}-{}-{}", &s[0..4], &s[4..8], &s[8..12])
}

/// A device's fingerprint: its sync keys, shown in the device list.
pub fn fingerprint(sign_pk: &[u8; 32], dh_pk: &[u8; 32]) -> String {
    short_code(&crypto::sha256_parts(D_FINGERPRINT, &[sign_pk, dh_pk]))
}

/// The code both sides of a pairing show: the pairing secret, the inviter's key (as the
/// code names it) and the new device's keys. Someone who saw the pairing code and sends a
/// request of their own gets a different one.
fn compare_code(secret: &[u8; PAIR_SECRET], inviter: &[u8; PAIR_INVITER], sign_pk: &[u8; 32], dh_pk: &[u8; 32]) -> String {
    short_code(&crypto::sha256_parts(D_COMPARE, &[secret, inviter, sign_pk, dh_pk]))
}

impl SyncState {
    /// A new group with this device as its only member.
    pub fn create(device_name: &str) -> SyncState {
        let keys = DeviceKeys::new();
        let mut st = SyncState::with_keys(keys, crypto::b64(&crypto::random_bytes::<16>()));
        let me = st.own_member(device_name, &st.device_id.clone());
        st.known.insert(me.id.clone());
        st.members.push(me);
        st.epoch = 1;
        st.fill_keybox();
        st
    }

    fn with_keys(keys: DeviceKeys, group: String) -> SyncState {
        SyncState {
            group,
            device_id: keys.id,
            sign_sk: keys.sign_sk,
            dh_sk: keys.dh_sk,
            epoch: 0,
            key: SecretKey::random(),
            keybox: BTreeMap::new(),
            members: Vec::new(),
            revoked: BTreeMap::new(),
            known: BTreeSet::new(),
            seen: BTreeMap::new(),
            counter: 0,
            last_digest: String::new(),
            last_write: 0,
            removed: false,
            removed_by: None,
            waiting_for_key: false,
            holding: false,
        }
    }

    #[cfg(test)]
    pub fn new_for_tests(device_id: &str) -> SyncState {
        let mut st = SyncState::create("test device");
        st.known.clear();
        st.known.insert(device_id.into());
        st.members[0].id = device_id.into();
        st.members[0].added_by = device_id.into();
        st.device_id = device_id.into();
        st.keybox.clear();
        st.fill_keybox();
        st
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn group_id(&self) -> &str {
        &self.group
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn removed(&self) -> bool {
        self.removed
    }

    pub fn removed_by(&self) -> Option<&str> {
        self.removed_by.as_deref()
    }

    pub fn waiting_for_key(&self) -> bool {
        self.waiting_for_key
    }

    /// Not publishing for now (see `holding`).
    pub fn holding(&self) -> bool {
        self.holding
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn revoked(&self) -> &BTreeMap<Id, i64> {
        &self.revoked
    }

    fn sign_pk(&self) -> [u8; 32] {
        crypto::ed25519_public(self.sign_sk.bytes())
    }

    fn dh_pk(&self) -> [u8; 32] {
        crypto::x25519_public(self.dh_sk.bytes())
    }

    /// This device's fingerprint (see [`fingerprint`]).
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.sign_pk(), &self.dh_pk())
    }

    fn own_member(&self, name: &str, added_by: &str) -> Member {
        Member {
            id: self.device_id.clone(),
            name: name.into(),
            sign_pk: crypto::b64(&self.sign_pk()),
            dh_pk: crypto::b64(&self.dh_pk()),
            added_at: now_ms(),
            added_by: added_by.into(),
        }
    }

    fn key_id(&self) -> String {
        key_id(&self.group, self.epoch, self.key.bytes())
    }

    fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }

    /// Boxes the group key for every current member that hasn't been given it. Returns how
    /// many couldn't be (a bad public key).
    fn fill_keybox(&mut self) -> usize {
        let kid = self.key_id();
        let mut failed = 0;
        for m in &self.members {
            if self.keybox.contains_key(&m.id) || self.revoked.contains_key(&m.id) {
                continue;
            }
            let sealed = m.keys().ok_or(Error::Crypto).and_then(|(_, dh)| {
                crypto::seal_to(&dh, self.key.bytes(), D_KEYBOX, &keybox_aad(&self.group, self.epoch, &kid, &m.id))
            });
            match sealed {
                Ok(s) => {
                    self.keybox.insert(m.id.clone(), crypto::b64(&s));
                }
                Err(_) => failed += 1,
            }
        }
        failed
    }

    /// A new epoch above `floor` (and ours): a new group key, boxed for the current members
    /// only.
    fn rotate_past(&mut self, floor: u64) -> Result<()> {
        let epoch = self.epoch.max(floor).checked_add(1).filter(|e| *e <= MAX_EPOCH).ok_or_else(|| invalid("the sync epoch is out of range"))?;
        self.epoch = epoch;
        self.key = SecretKey::random();
        self.keybox.clear();
        self.fill_keybox();
        Ok(())
    }

    /// The devices `id` added, and the ones those added, and so on (this device excepted).
    pub fn added_by_closure(&self, id: &str) -> Vec<Id> {
        let mut out: Vec<Id> = Vec::new();
        let mut frontier = vec![id.to_string()];
        while let Some(cur) = frontier.pop() {
            for m in &self.members {
                if m.added_by == cur && m.id != cur && m.id != self.device_id && m.id != id && !out.contains(&m.id) {
                    out.push(m.id.clone());
                    frontier.push(m.id.clone());
                }
            }
        }
        out
    }

    /// Revokes a device (and, with `with_added`, the devices it added): they leave the
    /// roster, and a new epoch starts without them. All or nothing. Returns every id
    /// revoked.
    pub fn revoke(&mut self, id: &str, with_added: bool) -> Result<Vec<Id>> {
        if id == self.device_id {
            return Err(invalid("You can't revoke this device"));
        }
        if self.member(id).is_none() && !self.revoked.contains_key(id) {
            return Err(Error::NotFound("Device".into()));
        }
        let mut gone = vec![id.to_string()];
        if with_added {
            gone.extend(self.added_by_closure(id));
        }
        let mut next = self.clone();
        let now = now_ms();
        for g in &gone {
            next.known.insert(g.clone());
            next.revoked.entry(g.clone()).or_insert(now);
        }
        next.members.retain(|m| !gone.contains(&m.id));
        next.rotate_past(0)?;
        next.check_limits()?;
        *self = next;
        Ok(gone)
    }

    /// The group key from this device's entry in a roster's key box, if it has one.
    fn open_keybox(&self, b: &RosterBody) -> Option<SecretKey> {
        let sealed = crypto::unb64(b.keybox.get(&self.device_id)?).ok()?;
        let aad = keybox_aad(&self.group, b.epoch, &b.key_id, &self.device_id);
        let key = crypto::key_from_slice(&crypto::open_from(self.dh_sk.bytes(), &sealed, D_KEYBOX, &aad).ok()?).ok()?;
        (key_id(&self.group, b.epoch, &key) == b.key_id).then(|| SecretKey::from_key(key))
    }

    /// Takes the key of a roster, with its key box as is: `reconcile` then checks it for
    /// revoked devices before dropping their entries.
    fn adopt(&mut self, b: &RosterBody, key: SecretKey) {
        self.epoch = b.epoch;
        self.key = key;
        self.keybox = b.keybox.clone();
    }

    fn view(&self) -> RosterView {
        RosterView::of(self.epoch, &self.key_id(), &self.members, &self.revoked, &self.keybox)
    }

    /// The same bounds `RosterFile::verify` applies, so a roster we write always verifies.
    fn check_limits(&self) -> Result<()> {
        if self.members.len() > MAX_MEMBERS || self.keybox.len() > MAX_MEMBERS || self.revoked.len() > MAX_REVOKED || self.known.len() > MAX_KNOWN {
            return Err(invalid("This sync has reached the number of devices it can keep track of"));
        }
        Ok(())
    }

    fn signed_roster(&self) -> Result<Vec<u8>> {
        self.check_limits()?;
        let body = RosterBody {
            group: self.group.clone(),
            epoch: self.epoch,
            key_id: self.key_id(),
            members: self.members.clone(),
            revoked: self.revoked.clone(),
            keybox: self.keybox.clone(),
            written_at: now_ms(),
        };
        let body = serde_json::to_vec(&body)?;
        let sig = crypto::ed25519_sign(self.sign_sk.bytes(), &roster_sig_msg(&self.device_id, &body));
        let file = RosterFile { format: ROSTER_FORMAT.into(), version: VERSION, signer: self.device_id.clone(), body: crypto::b64(&body), sig: crypto::b64(&sig) };
        Ok(serde_json::to_vec(&file)?)
    }

    /// Starts inviting a device: a fresh pairing secret and the code that carries it.
    pub fn invite(&self) -> Invite {
        let secret = Zeroizing::new(crypto::random_bytes::<PAIR_SECRET>());
        let inviter = inviter_hash(&self.sign_pk());
        let code = pairing_code(&secret, &inviter);
        Invite { secret, inviter, code }
    }

    /// Adds a device that asked to join with the current pairing code, and boxes the group
    /// key for it. All or nothing; the roster is written on the next sync.
    pub fn admit(&mut self, c: &JoinCandidate) -> Result<()> {
        if self.known.contains(&c.member.id) || self.member(&c.member.id).is_some() {
            return Err(invalid("That device is already known to this sync. Show a new code and join again."));
        }
        if self.members.len() >= MAX_MEMBERS || self.known.len() >= MAX_KNOWN {
            return Err(invalid("This sync has as many devices as it can hold. Revoke one first."));
        }
        let mut next = self.clone();
        next.members.push(Member { added_at: now_ms(), added_by: self.device_id.clone(), ..c.member.clone() });
        next.known.insert(c.member.id.clone());
        next.fill_keybox();
        if !next.keybox.contains_key(&c.member.id) {
            return Err(invalid("The new device sent an unusable key"));
        }
        next.check_limits()?;
        *self = next;
        Ok(())
    }
}

// ------------------------------------------------------------------ rosters

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RosterFile {
    format: String,
    version: u32,
    signer: Id,
    /// The signed bytes (JSON of `RosterBody`), base64.
    body: String,
    sig: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct RosterBody {
    group: String,
    epoch: u64,
    key_id: String,
    members: Vec<Member>,
    revoked: BTreeMap<Id, i64>,
    keybox: BTreeMap<Id, String>,
    written_at: i64,
}

fn roster_sig_msg(signer: &str, body: &[u8]) -> Vec<u8> {
    Transcript::new(D_ROSTER_SIG).str(signer).bytes(body).finish()
}

impl RosterFile {
    /// The body, if `sign_pk` signed it.
    fn verify(&self, sign_pk: &[u8; 32]) -> Option<RosterBody> {
        if self.format != ROSTER_FORMAT || self.version != VERSION {
            return None;
        }
        let body = crypto::unb64(&self.body).ok()?;
        let sig = crypto::unb64(&self.sig).ok()?;
        crypto::ed25519_verify(sign_pk, &roster_sig_msg(&self.signer, &body), &sig).ok()?;
        let b: RosterBody = serde_json::from_slice(&body).ok()?;
        (b.members.len() <= MAX_MEMBERS && b.revoked.len() <= MAX_REVOKED && b.keybox.len() <= MAX_MEMBERS).then_some(b)
    }

    /// The body as signed by the key it lists for its own signer: proves nothing about
    /// membership, only that the file is whole (for a new device, and for telling another
    /// group's folder apart).
    fn self_signed(&self) -> Option<RosterBody> {
        let claimed: RosterBody = serde_json::from_slice(&crypto::unb64(&self.body).ok()?).ok()?;
        let (sign_pk, _) = claimed.members.iter().find(|m| m.id == self.signer).and_then(Member::keys)?;
        self.verify(&sign_pk)
    }
}

/// What makes two rosters the same, whoever signed them (key box entries are compared by
/// member, since every sealing differs).
#[derive(PartialEq, Debug)]
struct RosterView {
    epoch: u64,
    key_id: String,
    members: BTreeMap<Id, (String, String, Id)>,
    revoked: BTreeSet<Id>,
    keybox: BTreeSet<Id>,
}

impl RosterView {
    fn of(epoch: u64, key_id: &str, members: &[Member], revoked: &BTreeMap<Id, i64>, keybox: &BTreeMap<Id, String>) -> Self {
        RosterView {
            epoch,
            key_id: key_id.into(),
            members: members.iter().map(|m| (m.id.clone(), (m.sign_pk.clone(), m.dh_pk.clone(), m.added_by.clone()))).collect(),
            revoked: revoked.keys().cloned().collect(),
            keybox: keybox.keys().cloned().collect(),
        }
    }

    fn of_body(b: &RosterBody) -> Self {
        RosterView::of(b.epoch, &b.key_id, &b.members, &b.revoked, &b.keybox)
    }
}

/// Folds the members' rosters into this device's state. Returns whether this device should
/// write its roster (the folder doesn't say what it knows).
///
/// 1. A roster counts only if a current, non-revoked member signed it (with the key this
///    device holds for it), for this group, at most `MAX_EPOCH_STEP` epochs ahead.
/// 2. The revoked set comes first, to a fixpoint: each round adds what the rosters of the
///    signers still trusted at its start revoke, for ids that are or were members. Then
///    every roster whose signer ended up revoked is dropped: it adds no member and no key.
///    (Two devices revoking each other in one round are both revoked: it fails safe.)
/// 3. Members only get added, from trusted rosters.
/// 4. A key is adopted only from a trusted roster that revokes everything we revoke. A
///    newer roster that doesn't, a lost tie, a key boxed for a revoked device, and any
///    revocation learned in this pass start a new epoch above every trusted one instead:
///    the device a revocation is about may know the current key, whoever made it.
fn reconcile(st: &mut SyncState, rosters: Vec<RosterFile>, notes: &mut Notes) -> Result<Reconciled> {
    let mut valid: Vec<(Id, RosterBody)> = Vec::new();
    for f in rosters {
        if st.revoked.contains_key(&f.signer) {
            notes.revoked_files += 1;
            continue;
        }
        let Some((sign_pk, _)) = st.member(&f.signer).and_then(Member::keys) else {
            notes.unknown += 1;
            continue;
        };
        let Some(b) = f.verify(&sign_pk) else {
            notes.damaged += 1;
            continue;
        };
        if b.group != st.group {
            notes.other_group += 1;
            continue;
        }
        if b.epoch > st.epoch.saturating_add(MAX_EPOCH_STEP) || b.epoch > MAX_EPOCH {
            notes.damaged += 1;
            continue;
        }
        valid.push((f.signer, b));
    }

    // Ids that may be revoked: members past and present, here or in these rosters.
    let mut known = st.known.clone();
    for (_, b) in &valid {
        for m in &b.members {
            if known.len() < MAX_KNOWN && m.sanitized().is_some() {
                known.insert(m.id.clone());
            }
        }
    }
    let before: BTreeSet<Id> = st.revoked.keys().cloned().collect();
    let mut revoked = st.revoked.clone();
    loop {
        let mut add: BTreeMap<Id, i64> = BTreeMap::new();
        for (signer, b) in &valid {
            if revoked.contains_key(signer) {
                continue;
            }
            for (id, at) in &b.revoked {
                if !revoked.contains_key(id) && known.contains(id) {
                    let t = add.entry(id.clone()).or_insert(*at);
                    *t = (*t).min(*at);
                }
            }
        }
        if add.is_empty() {
            break;
        }
        revoked.extend(add);
    }
    let mut learned = revoked.keys().any(|id| !before.contains(id));
    st.revoked = revoked;
    st.known = known;
    let trusted: Vec<&(Id, RosterBody)> = valid.iter().filter(|(signer, _)| !st.revoked.contains_key(signer)).collect();

    if st.revoked.contains_key(&st.device_id) {
        let by = valid.iter().find(|(s, b)| b.revoked.contains_key(&st.device_id) && !st.revoked.contains_key(s)).or_else(|| valid.iter().find(|(_, b)| b.revoked.contains_key(&st.device_id)));
        st.removed_by = by.and_then(|(s, _)| st.member(s)).map(|m| m.name.clone());
        st.removed = true;
        return Ok(Reconciled::default());
    }

    // Members only get added, and only on their admitter's own word: a new member counts
    // when the roster of the device that added it (a trusted member, read under its own
    // name) lists it with the same keys. Another member relaying it isn't enough, so a
    // device can't slip members in through the others, nor claim someone else added
    // them. A new member whose admitter is revoked is revoked as well: it may have been
    // planted just before the revocation, by a device this one never heard it from.
    let vouchers: HashMap<&str, &RosterBody> = trusted.iter().map(|(s, b)| (s.as_str(), b)).collect();
    let mut planted: Vec<Id> = Vec::new();
    for (signer, b) in &trusted {
        for m in &b.members {
            if st.revoked.contains_key(&m.id) || !st.known.contains(&m.id) || planted.contains(&m.id) {
                continue;
            }
            if let Some(x) = st.member(&m.id) {
                if x.sign_pk != m.sign_pk || x.dh_pk != m.dh_pk {
                    // A member keeps the keys it was added with.
                    notes.damaged += 1;
                }
                continue;
            }
            let Some(m) = m.sanitized() else { continue };
            if m.added_by.is_empty() || m.added_by == m.id {
                continue;
            }
            if st.revoked.contains_key(&m.added_by) {
                planted.push(m.id.clone());
                continue;
            }
            let vouched = vouchers.get(m.added_by.as_str()).is_some_and(|a| {
                a.members.iter().any(|x| x.id == m.id && x.sign_pk == m.sign_pk && x.dh_pk == m.dh_pk && x.added_by == m.added_by)
            });
            if !vouched || st.members.len() >= MAX_MEMBERS {
                continue;
            }
            let added_by = st.member(&m.added_by).map(|x| x.name.clone());
            let via = (*signer != m.added_by).then(|| st.member(signer).map(|x| x.name.clone())).flatten();
            notes.new_members.push(NewDevice { id: m.id.clone(), name: m.name.clone(), fingerprint: m.fingerprint(), added_by, via });
            st.members.push(m);
        }
    }
    if !planted.is_empty() {
        let now = now_ms();
        for id in planted {
            st.revoked.entry(id.clone()).or_insert(now);
            notes.newly_revoked.push(id);
        }
        learned = true;
    }
    for id in st.revoked.keys() {
        if !before.contains(id) && !notes.newly_revoked.contains(id) {
            notes.newly_revoked.push(id.clone());
        }
    }
    let revoked = st.revoked.clone();
    st.members.retain(|m| !revoked.contains_key(&m.id));

    // The group key.
    let ours = st.key_id();
    let floor = trusted.iter().map(|(_, b)| b.epoch).max().unwrap_or(0).max(st.epoch);
    let complete = |b: &RosterBody| revoked.keys().all(|id| b.revoked.contains_key(id));
    let mut candidates: Vec<&RosterBody> =
        trusted.iter().map(|(_, b)| b).filter(|b| b.epoch > st.epoch || (b.epoch == st.epoch && b.key_id < ours)).collect();
    candidates.sort_by(|a, b| b.epoch.cmp(&a.epoch).then_with(|| a.key_id.cmp(&b.key_id)));
    let mut rotate = learned;
    let mut waiting = false;
    for b in candidates {
        if !complete(b) {
            // Made by a device that doesn't know every revocation yet.
            rotate = true;
            continue;
        }
        match st.open_keybox(b) {
            Some(key) => {
                st.adopt(b, key);
                break;
            }
            None if b.epoch > st.epoch => waiting = true,
            None => rotate = true,
        }
    }
    if st.keybox.keys().any(|id| revoked.contains_key(id)) {
        rotate = true;
    }
    let mut superseded = None;
    if rotate {
        superseded = Some((st.epoch, st.key.clone()));
        st.rotate_past(floor)?;
        waiting = false;
    }
    st.waiting_for_key = waiting;
    // Revocations this device knows that its roster in the folder doesn't say yet (one
    // made here, say): they go out even while this device holds back everything else. A
    // roster reveals nothing, and the others need it to cut the revoked device off.
    let own = valid.iter().find(|(signer, _)| *signer == st.device_id).map(|(_, b)| b);
    let urgent = !st.revoked.is_empty() && own.is_none_or(|b| st.revoked.keys().any(|id| !b.revoked.contains_key(id)));
    if waiting {
        // Nothing else to publish until a member that has the new key boxes it for this
        // device (it knows this device from the rosters).
        return Ok(Reconciled { write_roster: urgent, urgent, superseded });
    }
    let members: HashSet<Id> = st.members.iter().map(|m| m.id.clone()).collect();
    st.keybox.retain(|id, _| members.contains(id));
    notes.damaged += st.fill_keybox();
    // Our own roster file goes out again when it doesn't say what we know (or is gone).
    let mine = st.view();
    let write_roster = !own.is_some_and(|b| RosterView::of_body(b) == mine);
    Ok(Reconciled { write_roster, urgent, superseded })
}

/// What `reconcile` decided.
#[derive(Default)]
struct Reconciled {
    /// The folder doesn't hold this device's roster as it now is.
    write_roster: bool,
    /// That roster carries revocations the folder doesn't have yet: it goes out even
    /// while this device holds back its snapshot.
    urgent: bool,
    /// The key this device just moved off (epoch, key). Nothing is written with it again,
    /// but members' snapshots already written with it are still read: they are signed,
    /// so a revoked device that may know the key can't have made them.
    superseded: Option<(u64, SecretKey)>,
}

/// Whether the folder holds a sync group other than `ours`: a whole, self-signed roster of
/// another group, written in the last `FOREIGN_ROSTER_AGE`.
pub fn folder_has_other_group(folder: &Path, ours: Option<&str>) -> Result<bool> {
    let dir = sync_dir(folder, false)?;
    Ok(list(&dir, MAX_ROSTER_FILES, roster_name).iter().any(|(_, p)| {
        let recent = std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < FOREIGN_ROSTER_AGE);
        // A farewell roster (its signer revoked itself) is a device that left, not a group.
        recent
            && read_roster(p)
                .and_then(|f| f.self_signed().filter(|b| !b.revoked.contains_key(&f.signer)))
                .is_some_and(|b| Some(b.group.as_str()) != ours)
    }))
}

fn read_roster(p: &Path) -> Option<RosterFile> {
    serde_json::from_slice(&read_bounded(p, MAX_ROSTER)?).ok()
}

/// The roster of each current member, under its exact name (a file named after one device
/// but signed by another is refused).
fn read_rosters(folder: &Path, st: &SyncState) -> Vec<RosterFile> {
    st.members
        .iter()
        .filter_map(|m| roster_path(folder, &m.id).ok().map(|p| (m.id.clone(), p)))
        .filter_map(|(id, p)| read_roster(&p).filter(|f| f.signer == id))
        .collect()
}

// ------------------------------------------------------------------ the folder

/// `<folder>/watermelon-sync`, which must be a real directory (not a link). Created when
/// `create` and missing; a missing one reads as empty otherwise.
fn sync_dir(folder: &Path, create: bool) -> Result<PathBuf> {
    if !folder.is_dir() {
        return Err(invalid("The sync folder isn't there. Is its drive mounted?"));
    }
    let dir = folder.join(SYNC_DIR);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => Ok(dir),
        Ok(_) => Err(invalid(format!("“{SYNC_DIR}” in the sync folder is a link or a file, not a folder, so sync won't use it."))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if create {
                std::fs::create_dir(&dir)?;
                crate::paths::restrict_dir(&dir)?;
            }
            Ok(dir)
        }
        Err(e) => Err(e.into()),
    }
}

/// `<id>.wms` for a valid device id.
fn snapshot_name(name: &str) -> Option<Id> {
    let id = name.strip_suffix(".wms")?;
    check_device_id(id).ok().map(|_| id.to_string())
}

/// `roster.<id>.wmr` for a valid device id.
fn roster_name(name: &str) -> Option<Id> {
    let id = name.strip_prefix("roster.")?.strip_suffix(".wmr")?;
    check_device_id(id).ok().map(|_| id.to_string())
}

/// `join-<16 hex>.wmj`
fn join_name(name: &str) -> Option<Id> {
    let id = name.strip_prefix("join-")?.strip_suffix(".wmj")?;
    (id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_string())
}

/// Regular files whose names `pattern` accepts, sorted, at most `max`. Every entry is
/// matched first and only matches count (junk can't push real files out), up to
/// `MAX_DIR_MATCHES`. Links are skipped here and refused again when opened.
fn list(dir: &Path, max: usize, pattern: fn(&str) -> Option<Id>) -> Vec<(Id, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(Id, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((pattern(e.file_name().to_str()?)?, e)))
        .filter(|(_, e)| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|(id, e)| (id, e.path()))
        .take(MAX_DIR_MATCHES)
        .collect();
    out.sort();
    out.truncate(max);
    out
}

/// Reads at most `max` bytes of a regular file, without following a link (a file swapped
/// for a link, a FIFO or a device after listing is refused, and never blocks).
fn read_bounded(path: &Path, max: u64) -> Option<Vec<u8>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let f = opts.open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(max + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= max).then_some(buf)
}

fn check_device_id(device_id: &str) -> Result<()> {
    let ok = !device_id.is_empty()
        && device_id.len() <= 128
        && device_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && crate::sanitize::is_safe_component(device_id);
    if ok { Ok(()) } else { Err(invalid("invalid device id")) }
}

/// `<folder>/watermelon-sync/<device-id>.wms`
pub fn snapshot_path(folder: &Path, device_id: &str) -> Result<PathBuf> {
    check_device_id(device_id)?;
    Ok(folder.join(SYNC_DIR).join(format!("{device_id}.{SNAPSHOT_EXT}")))
}

/// `<folder>/watermelon-sync/roster.<device-id>.wmr`
fn roster_path(folder: &Path, device_id: &str) -> Result<PathBuf> {
    check_device_id(device_id)?;
    Ok(folder.join(SYNC_DIR).join(format!("roster.{device_id}.{ROSTER_EXT}")))
}

/// Deletes a device's snapshot and roster from the folder (after revoking it, or when
/// this device leaves).
pub fn remove_device_files(folder: &Path, device_id: &str) {
    for p in [snapshot_path(folder, device_id), roster_path(folder, device_id)].into_iter().flatten() {
        let _ = std::fs::remove_file(p);
    }
}

/// Deletes a v1 snapshot this device wrote under its old id (v2 files are left alone).
pub fn remove_legacy_snapshot(folder: &Path, old_device_id: &str) {
    if let Ok(p) = snapshot_path(folder, old_device_id)
        && read_bounded(&p, MAX_SNAPSHOT).is_some_and(|raw| serde_json::from_slice::<SnapshotFile>(&raw).is_err())
    {
        let _ = std::fs::remove_file(p);
    }
}

fn remove_stale_join_requests(dir: &Path) {
    for (_, p) in list(dir, MAX_JOIN_FILES, join_name) {
        let old = std::fs::symlink_metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > JOIN_TTL);
        if old {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ------------------------------------------------------------------ snapshots

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncSnapshot {
    pub device: DeviceInfo,
    pub created_at: i64,
    pub data: VaultData,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotFile {
    format: String,
    version: u32,
    group: String,
    device: Id,
    epoch: u64,
    /// Which key of the epoch (two devices rotating at once pick different ones until the
    /// tie settles): a file under the other one is pending, not damaged.
    key_id: String,
    counter: u64,
    /// `nonce || ciphertext` of the snapshot JSON, base64.
    body: String,
    sig: String,
}

fn snapshot_aad(group: &str, device: &str, epoch: u64, key_id: &str, counter: u64) -> Vec<u8> {
    Transcript::new(D_SNAPSHOT).str(SNAPSHOT_FORMAT).u64(VERSION.into()).str(group).str(device).u64(epoch).str(key_id).u64(counter).finish()
}

fn snapshot_sig_msg(aad: &[u8], body: &[u8]) -> Vec<u8> {
    Transcript::new(D_SNAPSHOT_SIG).bytes(aad).bytes(body).finish()
}

/// Why a snapshot file wasn't merged.
#[derive(Debug, PartialEq)]
enum Skip {
    /// This device's own file, with its counter.
    Own(u64),
    /// Not a v2 file: a device still on the old sync.
    Legacy,
    Unknown,
    /// From a revoked device (which may write again after the revocation): deleted.
    Revoked(Id),
    Damaged,
    OtherGroup,
    /// Written with an older group key (that epoch): that device hasn't synced since.
    Behind(Id, u64),
    /// Written with a newer key than this device has.
    Ahead(Id, u64),
    /// Already merged.
    Unchanged(Id),
    /// An older file than one already merged: a replay, or a rolled-back copy.
    Replayed,
}

impl SyncState {
    /// Seals and signs a snapshot under the current group key, with the next counter.
    fn seal_snapshot(&mut self, snap: &SyncSnapshot) -> Result<Vec<u8>> {
        let plain = crypto::to_json_zeroizing(snap)?;
        // Time-based, so a vault restored from an older copy still writes counters the
        // other devices accept.
        let counter = (self.counter + 1).max(now_ms().max(0) as u64);
        let kid = self.key_id();
        let aad = snapshot_aad(&self.group, &self.device_id, self.epoch, &kid, counter);
        let body = crypto::seal(self.key.bytes(), &plain, &aad)?;
        let sig = crypto::ed25519_sign(self.sign_sk.bytes(), &snapshot_sig_msg(&aad, &body));
        self.counter = counter;
        let file = SnapshotFile {
            format: SNAPSHOT_FORMAT.into(),
            version: VERSION,
            group: self.group.clone(),
            device: self.device_id.clone(),
            epoch: self.epoch,
            key_id: kid,
            counter,
            body: crypto::b64(&body),
            sig: crypto::b64(&sig),
        };
        Ok(serde_json::to_vec(&file)?)
    }

    /// Checks and opens a snapshot file (see the module docs for what is accepted). Besides
    /// the current key, `also` (a key this sync just moved off) opens files of its epoch.
    /// Returns the snapshot, its counter and its epoch.
    fn open_snapshot(&self, raw: &[u8], also: Option<&(u64, SecretKey)>) -> std::result::Result<(SyncSnapshot, u64, u64), Skip> {
        let f: SnapshotFile = serde_json::from_slice(raw).map_err(|_| if raw.first() == Some(&b'{') { Skip::Damaged } else { Skip::Legacy })?;
        if f.format != SNAPSHOT_FORMAT || f.version != VERSION {
            return Err(Skip::Legacy);
        }
        if f.device == self.device_id {
            return Err(Skip::Own(f.counter));
        }
        if self.revoked.contains_key(&f.device) {
            return Err(Skip::Revoked(f.device));
        }
        let (sign_pk, _) = self.member(&f.device).and_then(Member::keys).ok_or(Skip::Unknown)?;
        let body = crypto::unb64(&f.body).map_err(|_| Skip::Damaged)?;
        let sig = crypto::unb64(&f.sig).map_err(|_| Skip::Damaged)?;
        let aad = snapshot_aad(&f.group, &f.device, f.epoch, &f.key_id, f.counter);
        crypto::ed25519_verify(&sign_pk, &snapshot_sig_msg(&aad, &body), &sig).map_err(|_| Skip::Damaged)?;
        if f.group != self.group {
            return Err(Skip::OtherGroup);
        }
        let key = match also {
            _ if f.epoch == self.epoch && f.key_id == self.key_id() => &self.key,
            Some((e, k)) if *e == f.epoch && f.key_id == key_id(&self.group, *e, k.bytes()) => k,
            // The same epoch under the other key of a tie, or an older one: that device
            // hasn't caught up yet.
            _ if f.epoch <= self.epoch => return Err(Skip::Behind(f.device, f.epoch)),
            _ => return Err(Skip::Ahead(f.device, f.epoch)),
        };
        match self.seen.get(&f.device) {
            Some(&n) if f.counter == n => return Err(Skip::Unchanged(f.device)),
            Some(&n) if f.counter < n => return Err(Skip::Replayed),
            _ => {}
        }
        let plain = crypto::open(key.bytes(), &body, &aad).map_err(|_| Skip::Damaged)?;
        let mut snap: SyncSnapshot = serde_json::from_slice(&plain).map_err(|_| Skip::Damaged)?;
        // The signed envelope says who wrote it; whatever the payload claims doesn't count.
        snap.device.id = f.device;
        snap.device.revoked = false;
        snap.data.sync = None;
        Ok((snap, f.counter, f.epoch))
    }

    /// A digest of what a snapshot would hold (times left out) under the current key.
    fn content_digest(&self, snap: &SyncSnapshot) -> Result<String> {
        let plain = crypto::to_json_zeroizing(snap)?;
        let d = crypto::sha256_parts(D_DIGEST, &[self.key_id().as_bytes(), &plain]);
        Ok(d.iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// A filtered copy of `data` honoring `what` (secrets only for allowed keys/hosts).
///
/// `hosts` covers hosts, folders, tunnels, workspaces and trusted host keys; key records
/// always travel (they hold no secret), their private material only for the ids in
/// `what.keys`. Saved passwords go with their host or identity, with the accounts they
/// were confirmed for. Tombstones always travel. Sync membership never does.
pub fn snapshot(data: &VaultData, what: &SyncWhat, device: &DeviceInfo) -> SyncSnapshot {
    let mut out = VaultData { version: data.version, ..Default::default() };
    let take_secret = |out: &mut VaultData, owner: String| {
        if let Some(v) = data.secrets.get(&owner) {
            if let Some(b) = data.secret_bindings.get(&owner) {
                out.secret_bindings.insert(owner.clone(), b.clone());
            }
            out.secrets.insert(owner, v.clone());
        }
    };
    if what.hosts {
        out.hosts = data.hosts.clone();
        out.folders = data.folders.clone();
        out.tunnels = data.tunnels.clone();
        out.workspaces = data.workspaces.clone();
        out.known_hosts = data.known_hosts.clone();
        for h in &data.hosts {
            take_secret(&mut out, format!("host:{}", h.id));
        }
    }
    if what.identities {
        out.identities = data.identities.clone();
        for i in &data.identities {
            take_secret(&mut out, format!("identity:{}", i.id));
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
    SyncSnapshot { device: device.clone(), created_at: now_ms(), data: out }
}

// ------------------------------------------------------------------ one sync

/// What reading the folder found: the snapshots to merge (with their counters), whether
/// this device should write its roster, and why files were skipped.
pub struct Fetched {
    snaps: Vec<(SyncSnapshot, u64)>,
    write_roster: bool,
    /// The roster carries revocations the folder doesn't have yet (see `Reconciled`).
    urgent: bool,
    /// This device's file in the folder isn't the one it last wrote (deleted, or an older
    /// copy put back): write it again even if nothing changed.
    rewrite_own: bool,
    /// The key generation each member's file was last written with.
    epochs: BTreeMap<Id, u64>,
    notes: Notes,
}

/// What to write back to the folder, and what to delete from it.
pub struct Outgoing {
    device_id: Id,
    roster: Option<Vec<u8>>,
    snapshot: Option<Vec<u8>>,
    /// Snapshots of revoked devices: the revocation is what allows deleting them.
    remove_snapshots: Vec<Id>,
    /// Rosters of devices revoked in this pass (a leaving device's farewell, say): only
    /// once this device's roster, which carries the revocation, is in the folder.
    remove_rosters: Vec<Id>,
}

/// Why files were skipped, and what else this sync learned, for the report.
#[derive(Default, Debug)]
struct Notes {
    legacy: usize,
    unknown: usize,
    revoked_files: usize,
    damaged: usize,
    other_group: usize,
    replayed: usize,
    behind: BTreeSet<Id>,
    /// Members already writing with a newer key than this device has.
    ahead: BTreeSet<Id>,
    new_members: Vec<NewDevice>,
    /// Revoked devices whose snapshot is still in the folder.
    revoked_writers: BTreeSet<Id>,
    /// Revoked in this pass (their roster, a farewell one say, may go once ours is out).
    newly_revoked: Vec<Id>,
}

impl Notes {
    fn skip(&mut self, s: Skip) {
        match s {
            Skip::Own(_) | Skip::Unchanged(_) => {}
            Skip::Legacy => self.legacy += 1,
            Skip::Unknown => self.unknown += 1,
            Skip::Revoked(id) => {
                self.revoked_files += 1;
                self.revoked_writers.insert(id);
            }
            Skip::Damaged => self.damaged += 1,
            Skip::OtherGroup => self.other_group += 1,
            Skip::Replayed => self.replayed += 1,
            Skip::Behind(id, _) => {
                self.behind.insert(id);
            }
            Skip::Ahead(id, _) => {
                self.ahead.insert(id);
            }
        }
    }

    fn skipped(&self) -> usize {
        self.legacy + self.unknown + self.revoked_files + self.damaged + self.other_group + self.replayed + self.behind.len() + self.ahead.len()
    }

    fn message(&self, devices: &[DeviceInfo], holding: bool, tally: &Tally) -> Option<String> {
        let n = |k: usize, one: &str, many: &str| if k == 1 { one.to_string() } else { format!("{k} {many}") };
        let mut out: Vec<String> = Vec::new();
        if holding {
            out.push("This device doesn't have the newest sync key yet, so it keeps its changes to itself until one of your other devices gives it the key (on their next sync).".into());
        }
        if !self.behind.is_empty() {
            let names: Vec<String> = self.behind.iter().map(|id| devices.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or_else(|| "a device".into())).collect();
            out.push(format!("{} not on the current sync key yet; their changes arrive after their next sync.", names.join(", ") + if names.len() == 1 { " is" } else { " are" }));
        }
        if self.legacy > 0 {
            out.push(format!("{} from an older Watermelon {} ignored. Pair those devices again (Add a device).", n(self.legacy, "One sync file", "sync files"), if self.legacy == 1 { "was" } else { "were" }));
        }
        if self.revoked_files > 0 {
            out.push("A revoked device wrote to the sync folder again; its file was ignored and deleted. Stop sharing the folder with it too.".into());
        }
        if self.unknown > 0 || self.other_group > 0 {
            out.push("The folder holds files from devices that aren't paired with this one; they were ignored.".into());
        }
        if self.damaged > 0 {
            out.push(format!("{} failed {} integrity check and {} skipped.", n(self.damaged, "One sync file", "sync files"), if self.damaged == 1 { "its" } else { "their" }, if self.damaged == 1 { "was" } else { "were" }));
        }
        if self.replayed > 0 {
            out.push("A sync file was replaced by an older copy of itself; the older copy was ignored.".into());
        }
        if tally.rejected > 0 {
            out.push(format!("{} from other devices {} invalid and skipped.", n(tally.rejected, "One synced item", "synced items"), if tally.rejected == 1 { "was" } else { "were" }));
        }
        if tally.loops > 0 {
            out.push("Hosts from another device weren't merged: their jump hosts would form a loop here. Fix the jump hosts on that device.".into());
        }
        (!out.is_empty()).then(|| out.join(" "))
    }
}

/// Reads the folder: rosters first (so a new key or a revocation applies to this very
/// sync), then the snapshots. Changes only `st`, never the folder, except for deleting
/// stale join requests.
pub fn fetch(folder: &Path, st: &mut SyncState) -> Result<Fetched> {
    let dir = sync_dir(folder, true)?;
    let mut notes = Notes::default();
    let Reconciled { write_roster, urgent, superseded } = reconcile(st, read_rosters(folder, st), &mut notes)?;
    let mut best: HashMap<Id, (SyncSnapshot, u64)> = HashMap::new();
    let mut own: Option<u64> = None;
    let mut epochs: BTreeMap<Id, u64> = BTreeMap::new();
    if !st.removed {
        for (_, p) in list(&dir, MAX_SNAPSHOT_FILES, snapshot_name) {
            let Some(raw) = read_bounded(&p, MAX_SNAPSHOT) else {
                notes.damaged += 1;
                log::warn!("skipping unreadable sync file {}", p.display());
                continue;
            };
            match st.open_snapshot(&raw, superseded.as_ref()) {
                Ok((snap, counter, epoch)) => {
                    epochs.insert(snap.device.id.clone(), epoch);
                    match best.get(&snap.device.id) {
                        Some((_, c)) if *c >= counter => {}
                        _ => {
                            best.insert(snap.device.id.clone(), (snap, counter));
                        }
                    }
                }
                Err(Skip::Own(counter)) => own = own.max(Some(counter)),
                Err(skip) => {
                    match &skip {
                        Skip::Behind(id, e) | Skip::Ahead(id, e) => {
                            epochs.insert(id.clone(), *e);
                        }
                        Skip::Unchanged(id) => {
                            epochs.insert(id.clone(), st.epoch);
                        }
                        _ => {}
                    }
                    notes.skip(skip);
                }
            }
        }
        remove_stale_join_requests(&dir);
    }
    // Someone already writes with a newer key than ours: whatever we would write under
    // this one, a device revoked since may read. Hold until we have the new key.
    st.holding = st.waiting_for_key || !notes.ahead.is_empty();
    let mut snaps: Vec<(SyncSnapshot, u64)> = best.into_values().collect();
    snaps.sort_by(|a, b| a.0.device.id.cmp(&b.0.device.id));
    Ok(Fetched { snaps, write_roster, urgent, rewrite_own: own != Some(st.counter), epochs, notes })
}

/// Merges what `fetch` found into `data` (whose `sync` holds the state `fetch` updated)
/// and prepares what to write back.
pub fn apply(data: &mut VaultData, fetched: Fetched, what: &SyncWhat, me: &DeviceInfo) -> Result<(MergeReport, Outgoing)> {
    let mut st = data.sync.take().ok_or_else(|| invalid("Sync isn't set up on this device"))?;
    let res = apply_with(data, &mut st, fetched, what, me);
    // Back in place whatever happened: the vault must never lose its membership.
    data.sync = Some(st);
    res
}

fn apply_with(data: &mut VaultData, st: &mut SyncState, fetched: Fetched, what: &SyncWhat, me: &DeviceInfo) -> Result<(MergeReport, Outgoing)> {
    let (snaps, counters): (Vec<SyncSnapshot>, Vec<u64>) = fetched.snaps.into_iter().unzip();
    let (mut report, tally) = merge_counted(data, &snaps, what);
    for (s, c) in snaps.iter().zip(counters) {
        st.seen.insert(s.device.id.clone(), c);
    }
    let members: HashSet<Id> = st.members.iter().map(|m| m.id.clone()).collect();
    st.seen.retain(|id, _| members.contains(id));
    refresh_devices(data, st, &snaps, &fetched.epochs, me);

    // Nothing goes out while holding (see `fetch`), except a roster that carries
    // revocations the folder doesn't have yet: it reveals nothing.
    let (roster, snapshot) = if st.holding {
        let roster = if fetched.write_roster && fetched.urgent { Some(st.signed_roster()?) } else { None };
        (roster, None)
    } else {
        let roster = if fetched.write_roster { Some(st.signed_roster()?) } else { None };
        let mut snap = snapshot(data, what, me);
        let (created, seen) = (snap.created_at, snap.device.last_seen);
        snap.created_at = 0;
        snap.device.last_seen = 0;
        let digest = st.content_digest(&snap)?;
        snap.created_at = created;
        snap.device.last_seen = seen;
        let now = now_ms();
        let snapshot = if fetched.rewrite_own || digest != st.last_digest || now - st.last_write > REFRESH_MS {
            let sealed = st.seal_snapshot(&snap)?;
            st.last_digest = digest;
            st.last_write = now;
            Some(sealed)
        } else {
            None
        };
        (roster, snapshot)
    };

    report.devices = data.devices.clone();
    report.unreadable = fetched.notes.skipped();
    report.warning = fetched.notes.message(&data.devices, st.holding, &tally);
    report.new_devices = fetched.notes.new_members;
    let roster_current = roster.is_some() || !fetched.write_roster;
    let remove_rosters = if roster_current { fetched.notes.newly_revoked } else { Vec::new() };
    let remove_snapshots = fetched.notes.revoked_writers.into_iter().chain(remove_rosters.iter().cloned()).collect();
    Ok((report, Outgoing { device_id: st.device_id.clone(), roster, snapshot, remove_snapshots, remove_rosters }))
}

/// Writes the roster and the snapshot `apply` prepared.
pub fn publish(folder: &Path, out: &Outgoing) -> Result<()> {
    sync_dir(folder, true)?;
    if let Some(r) = &out.roster {
        write_private(&roster_path(folder, &out.device_id)?, r)?;
    }
    if let Some(s) = &out.snapshot {
        write_private(&snapshot_path(folder, &out.device_id)?, s)?;
    }
    for (ids, path) in [(&out.remove_snapshots, snapshot_path as fn(&Path, &str) -> Result<PathBuf>), (&out.remove_rosters, roster_path)] {
        for id in ids.iter().filter(|id| **id != out.device_id) {
            if let Ok(p) = path(folder, id) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(())
}

impl SyncState {
    /// The roster a device publishes as it leaves: itself revoked, so the others start a
    /// new epoch without it (an old copy of this vault then opens no future key box).
    pub fn farewell_roster(&self) -> Result<Vec<u8>> {
        let mut last = self.clone();
        last.revoked.insert(self.device_id.clone(), now_ms());
        last.members.retain(|m| m.id != self.device_id);
        last.keybox.remove(&self.device_id);
        last.signed_roster()
    }
}

/// Leaves the group: the farewell roster goes out under this device's name (the others
/// read it, revoke this device and rotate; any of them deletes it afterwards) and this
/// device's snapshot is deleted.
pub fn leave(folder: &Path, st: &SyncState) -> Result<()> {
    sync_dir(folder, true)?;
    write_private(&roster_path(folder, &st.device_id)?, &st.farewell_roster()?)?;
    let _ = std::fs::remove_file(snapshot_path(folder, &st.device_id)?);
    Ok(())
}

/// The device list the UI shows: the roster's members (with their fingerprints and who
/// added them) and revoked devices, described by their own latest snapshots.
fn refresh_devices(data: &mut VaultData, st: &SyncState, snaps: &[SyncSnapshot], epochs: &BTreeMap<Id, u64>, me: &DeviceInfo) {
    let mut known: BTreeMap<Id, DeviceInfo> = data.devices.drain(..).map(|d| (d.id.clone(), d)).collect();
    let mut out = Vec::new();
    for m in &st.members {
        let mut d = known.remove(&m.id).unwrap_or_else(|| DeviceInfo { id: m.id.clone(), name: m.name.clone(), last_seen: m.added_at, ..Default::default() });
        if let Some(s) = snaps.iter().find(|s| s.device.id == m.id) {
            d.name = crate::validate::line(&s.device.name, 64);
            d.platform = crate::validate::line(&s.device.platform, 32);
            d.app_version = crate::validate::line(&s.device.app_version, 32);
            d.last_seen = d.last_seen.max(s.created_at);
        }
        if let Some(e) = epochs.get(&m.id) {
            d.epoch = *e;
        }
        if m.id == st.device_id {
            d = DeviceInfo { epoch: st.epoch, ..me.clone() };
        }
        d.revoked = false;
        d.fingerprint = m.fingerprint();
        d.added_by = (!m.added_by.is_empty() && m.added_by != m.id).then(|| m.added_by.clone());
        out.push(d);
    }
    for id in st.revoked.keys() {
        let mut d = known.remove(id).unwrap_or_else(|| DeviceInfo { id: id.clone(), name: "Revoked device".into(), ..Default::default() });
        d.revoked = true;
        out.push(d);
    }
    data.devices = out;
}

// ------------------------------------------------------------------ merging

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    /// Anything at all changed here (secrets and history included), so the UI reloads.
    pub changed: bool,
    pub devices: Vec<DeviceInfo>,
    /// Sync files that were skipped (see `warning`).
    pub unreadable: usize,
    /// Something the user should know about this sync (why files were skipped, …).
    pub warning: Option<String>,
    /// Devices this sync learned about from another device (announced to the user).
    pub new_devices: Vec<NewDevice>,
}

/// Tombstone id for a trusted host key, so removing one propagates like other deletions.
pub fn known_host_tombstone_id(host: &str, port: u16) -> String {
    format!("knownHost:{}:{port}", host.to_lowercase())
}

/// Collections merged by id and `updated_at`.
trait Synced: Clone {
    fn sync_id(&self) -> &str;
    fn stamp(&self) -> i64;
    /// Normalizes a record from another device like a local save would; Err drops it.
    fn check(&mut self) -> Result<()>;
}

macro_rules! synced {
    ($($t:ty => $check:expr),* $(,)?) => {$(
        impl Synced for $t {
            fn sync_id(&self) -> &str {
                &self.id
            }
            fn stamp(&self) -> i64 {
                self.updated_at
            }
            fn check(&mut self) -> Result<()> {
                ($check)(self)
            }
        }
    )*};
}
synced!(
    Host => crate::validate::host,
    Folder => crate::validate::folder,
    Identity => crate::validate::identity,
    Tunnel => crate::validate::tunnel,
    Snippet => crate::validate::snippet,
    KeyRecord => |k: &mut KeyRecord| -> Result<()> {
        k.name = crate::validate::line(&k.name, 128);
        k.comment = crate::validate::line(&k.comment, 256);
        Ok(())
    },
    Workspace => |w: &mut Workspace| -> Result<()> {
        w.name = crate::validate::line(&w.name, 128);
        Ok(())
    },
);

#[derive(Default, Clone, Debug)]
struct Tally {
    added: usize,
    updated: usize,
    deleted: usize,
    /// Secrets, key material, trusted keys and history.
    other: usize,
    /// Records from other devices that failed validation.
    rejected: usize,
    /// Snapshots whose hosts were not merged because of a jump loop.
    loops: usize,
}

impl Tally {
    fn changed(&self) -> bool {
        self.added + self.updated + self.deleted + self.other > 0
    }
}

/// Every host that is part of a jump loop (folder defaults included). Only the first hop of
/// a chain connects recursively, so that is what can loop.
fn looping_hosts(d: &VaultData) -> BTreeSet<Id> {
    let first: HashMap<&str, Id> = d
        .hosts
        .iter()
        .filter_map(|h| crate::core::resolve_in(d, &h.id).ok().and_then(|r| r.jump_chain.first().cloned()).map(|f| (h.id.as_str(), f)))
        .collect();
    let mut out = BTreeSet::new();
    for h in &d.hosts {
        let mut path: Vec<&str> = vec![h.id.as_str()];
        let mut cur = h.id.as_str();
        while let Some(next) = first.get(cur) {
            if let Some(i) = path.iter().position(|p| *p == next.as_str()) {
                out.extend(path[i..].iter().map(|p| p.to_string()));
                break;
            }
            path.push(next.as_str());
            cur = next.as_str();
        }
    }
    out
}

fn tombstoned(tombstones: &BTreeMap<Id, i64>, id: &str, stamp: i64) -> bool {
    tombstones.get(id).is_some_and(|t| *t >= stamp)
}

/// Last-writer-wins for one collection. Returns the ids taken from `remote`.
fn merge_list<T: Synced>(local: &mut Vec<T>, remote: &[T], tombstones: &BTreeMap<Id, i64>, tally: &mut Tally) -> HashSet<String> {
    let mut changed = HashSet::new();
    for r in remote {
        let id = r.sync_id();
        if !crate::validate::is_id(id) || tombstoned(tombstones, id, r.stamp()) {
            continue;
        }
        let slot = match local.iter().position(|l| l.sync_id() == id) {
            Some(i) if r.stamp() > local[i].stamp() => Some(i),
            Some(_) => continue,
            None => None,
        };
        let mut r = r.clone();
        if r.check().is_err() || r.sync_id() != id {
            tally.rejected += 1;
            continue;
        }
        match slot {
            Some(i) => {
                local[i] = r;
                tally.updated += 1;
            }
            None => {
                local.push(r);
                tally.added += 1;
            }
        }
        changed.insert(id.to_string());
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
                    tally.other += 1;
                }
            }
            None => {
                local.push(r.clone());
                tally.other += 1;
            }
        }
    }
}

/// Last-writer-wins merge by `updated_at`, honoring tombstones.
///
/// Only the collections enabled in `what` are touched (key records always). A tombstone
/// at least as new as an item deletes it; an item newer than a tombstone survives. Trusted
/// host keys merge by host, port and key type. A saved secret is taken when it is newer
/// than ours (or ours is missing) and no "forget" is newer than it; a newer "forget"
/// removes ours. The snapshots come from current members only (see `fetch`).
pub fn merge(data: &mut VaultData, snaps: &[SyncSnapshot], what: &SyncWhat) -> MergeReport {
    merge_counted(data, snaps, what).0
}

fn merge_counted(data: &mut VaultData, snaps: &[SyncSnapshot], what: &SyncWhat) -> (MergeReport, Tally) {
    for s in snaps {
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

    for s in snaps {
        let r = &s.data;
        if what.hosts {
            // A device's hosts and folders merge as a whole or not at all: they must not
            // make jump hosts loop here (beyond loops that were already there).
            let looping = looping_hosts(data);
            let (hosts, folders, before) = (data.hosts.clone(), data.folders.clone(), tally.clone());
            let hs = merge_list(&mut data.hosts, &r.hosts, &tombs, &mut tally);
            merge_list(&mut data.folders, &r.folders, &tombs, &mut tally);
            if !looping_hosts(data).is_subset(&looping) {
                data.hosts = hosts;
                data.folders = folders;
                tally = Tally { loops: before.loops + 1, rejected: tally.rejected, ..before };
            } else {
                changed_hosts.extend(hs);
            }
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
        let owner = format!("host:{id}");
        data.secrets.remove(&owner);
        data.secret_bindings.remove(&owner);
        data.history.remove(id);
    }
    for id in &dead_identities {
        let owner = format!("identity:{id}");
        data.secrets.remove(&owner);
        data.secret_bindings.remove(&owner);
    }
    for id in &dead_keys {
        data.key_material.remove(id);
    }

    // Secrets and key material that travel with their records.
    let forgotten = |owner: &str, stamp: i64| tombstoned(&tombs, &secret_tombstone_id(owner), stamp);
    for s in snaps {
        let r = &s.data;
        for (owner, v) in &r.secrets {
            let (exists, record_changed) = if let Some(id) = owner.strip_prefix("host:") {
                (what.hosts && data.hosts.iter().any(|h| h.id == id), changed_hosts.contains(id))
            } else if let Some(id) = owner.strip_prefix("identity:") {
                (what.identities && data.identities.iter().any(|i| i.id == id), changed_identities.contains(id))
            } else {
                (false, false)
            };
            if !exists || forgotten(owner, v.updated_at()) {
                continue;
            }
            let take = match data.secrets.get(owner) {
                None => true,
                // Secrets saved before they had stamps (0) follow their record.
                Some(l) => v.updated_at() > l.updated_at() || (v.updated_at() == l.updated_at() && record_changed && l != v),
            };
            if take {
                data.secrets.insert(owner.clone(), v.clone());
                // The accounts it was confirmed for go with it.
                match r.secret_bindings.get(owner) {
                    Some(b) => data.secret_bindings.insert(owner.clone(), b.clone()),
                    None => data.secret_bindings.remove(owner),
                };
                tally.other += 1;
            }
        }
        for (id, m) in &r.key_material {
            let known = data.keys.iter().any(|k| k.id == *id);
            if known && (changed_keys.contains(id) || !data.key_material.contains_key(id)) && data.key_material.get(id) != Some(m) {
                data.key_material.insert(id.clone(), m.clone());
                tally.other += 1;
            }
        }
        if what.history {
            for (host_id, cmds) in &r.history {
                if !data.hosts.iter().any(|h| h.id == *host_id) {
                    continue;
                }
                let local = data.history.entry(host_id.clone()).or_default();
                let have: HashSet<String> = local.iter().cloned().collect();
                let before = local.len();
                local.extend(cmds.iter().filter(|c| !have.contains(*c)).take(MAX_HISTORY).cloned());
                if local.len() != before {
                    tally.other += 1;
                }
                if local.len() > MAX_HISTORY {
                    let extra = local.len() - MAX_HISTORY;
                    local.drain(..extra);
                }
            }
        }
    }
    // A "forget" newer than the secret, from any device, removes it here.
    let dead: Vec<String> = data.secrets.iter().filter(|(o, v)| forgotten(o, v.updated_at())).map(|(o, _)| o.clone()).collect();
    for owner in dead {
        data.secrets.remove(&owner);
        data.secret_bindings.remove(&owner);
        tally.other += 1;
    }

    let report = MergeReport { added: tally.added, updated: tally.updated, deleted: tally.deleted, changed: tally.changed(), ..Default::default() };
    (report, tally)
}

// ----------------------------------------------------------------- pairing

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAIR_SECRET: usize = 16;
const PAIR_INVITER: usize = 8;
const PAIR_CHECK: usize = 2;
const PAIR_BYTES: usize = PAIR_SECRET + PAIR_INVITER + PAIR_CHECK;
const PAIR_GROUP: usize = 6;
/// Length of a v1 pairing code (55 characters), to say why one is refused.
const V1_CODE_CHARS: usize = 55;

fn inviter_hash(sign_pk: &[u8; 32]) -> [u8; PAIR_INVITER] {
    let d = crypto::sha256(Transcript::new(D_INVITER).bytes(sign_pk).as_bytes());
    d[..PAIR_INVITER].try_into().expect("8 bytes")
}

/// Over the pairing secret: straight into the hash, no buffer.
fn pairing_check(payload: &[u8]) -> [u8; PAIR_CHECK] {
    let d = crypto::sha256_parts(D_PAIR_CHECK, &[payload]);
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
fn base32_decode(s: &str, len: usize) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(len));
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

/// The pairing code: Crockford base32 of the pairing secret, the inviter's key hash and a
/// checksum, in groups of six (7 groups).
fn pairing_code(secret: &[u8; PAIR_SECRET], inviter: &[u8; PAIR_INVITER]) -> Zeroizing<String> {
    let mut payload = Zeroizing::new(Vec::with_capacity(PAIR_BYTES));
    payload.extend_from_slice(secret);
    payload.extend_from_slice(inviter);
    let check = pairing_check(&payload);
    payload.extend_from_slice(&check);
    let text = Zeroizing::new(base32_encode(&payload));
    // Slices of `text`, which is wiped.
    let groups: Vec<&str> = text.as_bytes().chunks(PAIR_GROUP).map(|c| std::str::from_utf8(c).expect("ASCII")).collect();
    Zeroizing::new(groups.join("-"))
}

/// Accepts the code in any case, with or without dashes and spaces, and with the usual
/// Crockford look-alikes (O for 0, I and L for 1).
fn parse_pairing_code(code: &str) -> Result<(Zeroizing<[u8; PAIR_SECRET]>, [u8; PAIR_INVITER])> {
    // Sized up front: a growing String would leave copies of the code behind.
    let mut cleaned = Zeroizing::new(String::with_capacity(code.len()));
    for c in code.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        cleaned.push(c);
    }
    let expected = (PAIR_BYTES * 8).div_ceil(5);
    match cleaned.chars().count() {
        n if n == expected => {}
        V1_CODE_CHARS => return Err(invalid("That code is from an older Watermelon. Update the other device, then show a new code there.")),
        _ => return Err(invalid("The pairing code has the wrong length")),
    }
    let payload = base32_decode(&cleaned, PAIR_BYTES).ok_or_else(|| invalid("The pairing code has invalid characters"))?;
    let (body, check) = payload.split_at(PAIR_SECRET + PAIR_INVITER);
    if pairing_check(body) != check {
        return Err(invalid("The pairing code is mistyped (checksum mismatch)"));
    }
    let mut secret = Zeroizing::new([0u8; PAIR_SECRET]);
    secret.copy_from_slice(&body[..PAIR_SECRET]);
    Ok((secret, body[PAIR_SECRET..].try_into().expect("8 bytes")))
}

fn join_key(secret: &[u8; PAIR_SECRET]) -> crypto::Key {
    crypto::hkdf(secret, b"", D_JOIN)
}

fn join_aad() -> Vec<u8> {
    Transcript::new(D_JOIN).str(JOIN_FORMAT).u64(VERSION.into()).finish()
}

#[derive(Serialize, Deserialize)]
struct JoinFile {
    format: String,
    version: u32,
    body: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinRequest {
    member: Member,
    platform: String,
    app_version: String,
}

/// The inviting side of a pairing: the secret and the code to show.
pub struct Invite {
    secret: Zeroizing<[u8; PAIR_SECRET]>,
    inviter: [u8; PAIR_INVITER],
    pub code: Zeroizing<String>,
}

/// A device that asked to join with the current code.
pub struct JoinCandidate {
    member: Member,
    pub platform: String,
    /// What the new device shows too (see [`compare_code`]).
    pub compare_code: String,
    path: PathBuf,
}

impl JoinCandidate {
    pub fn name(&self) -> &str {
        &self.member.name
    }

    /// Deletes the request file (done, refused or abandoned).
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Invite {
    /// Join requests in the folder sealed with this code.
    pub fn requests(&self, folder: &Path) -> Result<Vec<JoinCandidate>> {
        let dir = sync_dir(folder, false)?;
        let key = join_key(&self.secret);
        let mut out = Vec::new();
        for (_, p) in list(&dir, MAX_JOIN_FILES, join_name) {
            let Some(raw) = read_bounded(&p, MAX_JOIN) else { continue };
            let Ok(f) = serde_json::from_slice::<JoinFile>(&raw) else { continue };
            if f.format != JOIN_FORMAT || f.version != VERSION {
                continue;
            }
            let Ok(sealed) = crypto::unb64(&f.body) else { continue };
            // Other codes' requests (and junk) don't open.
            let Ok(plain) = crypto::open(&key, &sealed, &join_aad()) else { continue };
            let Ok(req) = serde_json::from_slice::<JoinRequest>(&plain) else { continue };
            let Some(member) = req.member.sanitized() else { continue };
            let Some((sign_pk, dh_pk)) = member.keys() else { continue };
            let compare_code = compare_code(&self.secret, &self.inviter, &sign_pk, &dh_pk);
            out.push(JoinCandidate { compare_code, platform: crate::validate::line(&req.platform, 32), member, path: p });
        }
        Ok(out)
    }
}

/// The new device's side of a pairing. Dropping it deletes the request file.
pub struct Joining {
    inviter: [u8; PAIR_INVITER],
    keys: DeviceKeys,
    folder: PathBuf,
    path: PathBuf,
    /// The code to compare: the inviter shows the same one for this request.
    pub compare_code: String,
}

/// Starts joining: checks the code, makes this device's keys (and a new device id) and
/// writes a join request the inviter can open.
pub fn start_join(folder: &Path, code: &str, me: &DeviceInfo) -> Result<Joining> {
    let (secret, inviter) = parse_pairing_code(code)?;
    let dir = sync_dir(folder, true)?;
    let keys = DeviceKeys::new();
    let req = JoinRequest { member: keys.member(&me.name, ""), platform: me.platform.clone(), app_version: me.app_version.clone() };
    let sealed = crypto::seal(&join_key(&secret), &serde_json::to_vec(&req)?, &join_aad())?;
    let file = JoinFile { format: JOIN_FORMAT.into(), version: VERSION, body: crypto::b64(&sealed) };
    let path = dir.join(format!("join-{}.{JOIN_EXT}", &crypto::sha256_hex(&crypto::random_bytes::<16>())[..16]));
    write_private(&path, &serde_json::to_vec(&file)?)?;
    let compare_code = compare_code(&secret, &inviter, &keys.sign_pk(), &keys.dh_pk());
    Ok(Joining { inviter, keys, folder: folder.to_path_buf(), path, compare_code })
}

impl Joining {
    /// The roster that admits this device, once the inviter wrote it: signed by the key
    /// the code names, listing this device with its keys, with a key box entry for it.
    pub fn poll(&self) -> Result<Option<SyncState>> {
        let dir = sync_dir(&self.folder, false)?;
        for (id, p) in list(&dir, MAX_ROSTER_FILES, roster_name) {
            let Some(f) = read_roster(&p).filter(|f| f.signer == id) else { continue };
            let Some(b) = f.self_signed() else { continue };
            let Some((sign_pk, _)) = b.members.iter().find(|m| m.id == f.signer).and_then(Member::keys) else { continue };
            if inviter_hash(&sign_pk) != self.inviter {
                continue;
            }
            let me = self.keys.member("", "");
            if !b.members.iter().any(|m| m.id == me.id && m.sign_pk == me.sign_pk && m.dh_pk == me.dh_pk) {
                continue;
            }
            let keys = DeviceKeys { id: self.keys.id.clone(), sign_sk: self.keys.sign_sk.clone(), dh_sk: self.keys.dh_sk.clone() };
            let mut st = SyncState::with_keys(keys, b.group.clone());
            st.members = b.members.iter().filter_map(Member::sanitized).filter(|m| !b.revoked.contains_key(&m.id)).take(MAX_MEMBERS).collect();
            st.revoked = b.revoked.clone();
            st.known = st.members.iter().map(|m| m.id.clone()).chain(b.revoked.keys().cloned()).take(MAX_KNOWN).collect();
            let Some(key) = st.open_keybox(&b) else { continue };
            st.adopt(&b, key);
            return Ok(Some(st));
        }
        Ok(None)
    }
}

impl Drop for Joining {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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
    use crate::model::{Secret, SecretBinding};

    fn info(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo { id: id.into(), name: name.into(), platform: "linux".into(), app_version: "0.1.0".into(), last_seen: now_ms(), ..Default::default() }
    }

    /// One simulated device: its vault data, sync state included.
    struct Device {
        name: String,
        data: VaultData,
    }

    impl Device {
        fn founder(name: &str) -> Device {
            let data = VaultData { sync: Some(SyncState::create(name)), ..Default::default() };
            Device { name: name.into(), data }
        }

        fn st(&self) -> &SyncState {
            self.data.sync.as_ref().unwrap()
        }

        fn st_mut(&mut self) -> &mut SyncState {
            self.data.sync.as_mut().unwrap()
        }

        fn id(&self) -> String {
            self.st().device_id.clone()
        }

        fn me(&self) -> DeviceInfo {
            info(&self.id(), &self.name)
        }

        /// One sync, the way `ops::sync_round` does it.
        fn sync(&mut self, folder: &Path) -> Result<MergeReport> {
            self.sync_what(folder, &SyncWhat::default())
        }

        fn sync_what(&mut self, folder: &Path, what: &SyncWhat) -> Result<MergeReport> {
            let mut st = self.data.sync.clone().unwrap();
            let fetched = fetch(folder, &mut st)?;
            let removed = st.removed;
            self.data.sync = Some(st);
            if removed {
                // As `ops::sync_round` does: its files are of no use to anyone now.
                remove_device_files(folder, &self.id());
                return Err(invalid("removed from sync"));
            }
            let me = self.me();
            let (report, out) = apply(&mut self.data, fetched, what, &me)?;
            publish(folder, &out)?;
            Ok(report)
        }

        fn has_host(&self, label: &str) -> bool {
            self.data.hosts.iter().any(|h| h.label == label)
        }
    }

    /// Pairs a new device through the folder, as the two sides of the UI do.
    fn pair(inviter: &mut Device, name: &str, folder: &Path) -> Device {
        inviter.sync(folder).unwrap();
        let invite = inviter.st().invite();
        let joining = start_join(folder, &invite.code, &info("ignored", name)).unwrap();
        let mut found = invite.requests(folder).unwrap();
        assert_eq!(found.len(), 1);
        let c = found.remove(0);
        assert_eq!(c.compare_code, joining.compare_code, "both sides show the same code");
        assert_eq!(c.name(), name);
        assert!(joining.poll().unwrap().is_none(), "nothing to accept before the inviter admits it");
        inviter.st_mut().admit(&c).unwrap();
        c.remove();
        inviter.sync(folder).unwrap();
        let st = joining.poll().unwrap().expect("the roster admits the new device");
        Device { name: name.into(), data: VaultData { sync: Some(st), ..Default::default() } }
    }

    fn host(id: &str, label: &str, at: i64) -> Host {
        Host { id: id.into(), label: label.into(), address: format!("{label}.example"), updated_at: at, ..Default::default() }
    }

    fn sync_files(folder: &Path, ext: &str) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(folder.join(SYNC_DIR))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(&format!(".{ext}")))
            .collect();
        out.sort();
        out
    }

    fn own_file(folder: &Path, d: &Device) -> PathBuf {
        snapshot_path(folder, &d.id()).unwrap()
    }

    // ------------------------------------------------------------ pairing

    #[test]
    fn pairing_codes() {
        let st = SyncState::create("A");
        for _ in 0..20 {
            let inv = st.invite();
            assert_eq!(inv.code.len(), 42 + 6);
            assert_eq!(inv.code.split('-').count(), 7);
            assert!(inv.code.chars().all(|c| c == '-' || CROCKFORD.contains(&(c as u8))));
            let (secret, inviter) = parse_pairing_code(&inv.code).unwrap();
            assert_eq!(*secret, *inv.secret);
            assert_eq!(inviter, inviter_hash(&st.sign_pk()));
            let sloppy = inv.code.to_lowercase().replace('-', " ").replace('0', "o");
            assert_eq!(*parse_pairing_code(&sloppy).unwrap().0, *inv.secret);
        }
        let code = st.invite().code;
        // One mistyped character is caught.
        let mut chars: Vec<char> = code.chars().collect();
        chars[3] = if chars[3] == 'A' { 'B' } else { 'A' };
        let typo: String = chars.into_iter().collect();
        let err = parse_pairing_code(&typo).unwrap_err().to_string();
        assert!(err.contains("checksum") || err.contains("invalid"), "{err}");
        assert!(parse_pairing_code(&code[..code.len() - 1]).is_err());
        assert!(parse_pairing_code(&code.replacen(|c: char| c != '-', "U", 1)).is_err());
        // A code from the old sync (55 characters) says why it is refused.
        let err = parse_pairing_code(&"0".repeat(V1_CODE_CHARS)).unwrap_err().to_string();
        assert!(err.contains("older Watermelon"), "{err}");
        // Fingerprints: three groups of four (60 bits).
        assert_eq!(st.fingerprint().len(), 14);
        assert_ne!(st.fingerprint(), SyncState::create("B").fingerprint());
    }

    #[test]
    fn pairing_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("laptop");
        a.data.hosts.push(host("h1", "web", 10));
        a.data.secrets.insert("host:h1".into(), Secret::at("hunter2", 5));
        let mut b = pair(&mut a, "desktop", folder);
        assert_eq!(b.st().group, a.st().group);
        assert_eq!(b.st().epoch, a.st().epoch);
        assert_eq!(b.st().members.len(), 2);
        assert!(sync_files(folder, JOIN_EXT).is_empty(), "join requests are deleted");

        let r = b.sync(folder).unwrap();
        assert!(r.changed && r.added >= 1, "{r:?}");
        assert!(b.has_host("web"));
        assert_eq!(b.data.secrets.get("host:h1").map(|s| s.as_str()), Some("hunter2"));
        b.data.hosts.push(host("h2", "db", 20));
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        assert!(a.has_host("db"));
        let names: Vec<&str> = a.data.devices.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"desktop") && names.contains(&"laptop"), "{names:?}");
        // The folder only ever holds ciphertext.
        for f in sync_files(folder, SNAPSHOT_EXT).iter().chain(&sync_files(folder, ROSTER_EXT)) {
            let raw = std::fs::read_to_string(folder.join(SYNC_DIR).join(f)).unwrap();
            assert!(!raw.contains("hunter2") && !raw.contains("web.example"), "{f}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(own_file(folder, &a)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn joining_trusts_only_the_inviter() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("laptop");
        a.sync(folder).unwrap();
        let invite = a.st().invite();
        let joining = start_join(folder, &invite.code, &info("x", "new")).unwrap();

        // Someone who can write the folder, and saw the new device's public keys, writes
        // a roster of their own that admits it: it isn't signed by the key in the code.
        let mut evil = SyncState::create("evil");
        evil.members.push(joining.keys.member("new", ""));
        evil.fill_keybox();
        write_private(&folder.join(SYNC_DIR).join("roster.evil.wmr"), &evil.signed_roster().unwrap()).unwrap();
        assert!(joining.poll().unwrap().is_none());
        // Nor does claiming to be the inviter help: the signature doesn't verify.
        let mut forged: RosterFile = serde_json::from_slice(&evil.signed_roster().unwrap()).unwrap();
        let mut body: RosterBody = serde_json::from_slice(&crypto::unb64(&forged.body).unwrap()).unwrap();
        body.members.push(Member { id: a.id(), ..a.st().own_member("laptop", "") });
        forged.signer = a.id();
        forged.body = crypto::b64(&serde_json::to_vec(&body).unwrap());
        write_private(&folder.join(SYNC_DIR).join("roster.forged.wmr"), &serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(joining.poll().unwrap().is_none());
        // The inviter doesn't even read them (only its members' rosters), and keeps its own.
        a.sync(folder).unwrap();
        assert_eq!(a.st().members.len(), 1);

        // Requests sealed under another code are invisible; junk is skipped.
        assert!(a.st().invite().requests(folder).unwrap().is_empty());
        std::fs::write(folder.join(SYNC_DIR).join("join-junk.wmj"), b"{\"format\":\"watermelon-join\",\"version\":2,\"body\":\"AAAA\"}").unwrap();
        assert_eq!(invite.requests(folder).unwrap().len(), 1);
        drop(joining);
        assert!(invite.requests(folder).unwrap().is_empty(), "dropping the join deletes its request");
    }

    #[test]
    fn a_new_device_finds_its_inviters_roster_after_others_sync() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut z = pair(&mut a, "z", folder);
        let invite = a.st().invite();
        let joining = start_join(folder, &invite.code, &info("x", "new")).unwrap();
        let c = invite.requests(folder).unwrap().remove(0);
        a.st_mut().admit(&c).unwrap();
        a.sync(folder).unwrap();
        // Another member syncs (and writes its roster) before the new device looks.
        z.sync(folder).unwrap();
        assert!(z.st().members.iter().any(|m| m.id == c.member.id));
        let st = joining.poll().unwrap().expect("the inviter's roster is still there");
        let mut n = Device { name: "new".into(), data: VaultData { sync: Some(st), ..Default::default() } };
        n.sync(folder).unwrap();
        assert_eq!(n.st().members.len(), 3);
    }

    #[test]
    fn a_device_cannot_be_admitted_twice_or_after_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("laptop");
        let b = pair(&mut a, "phone", folder);
        let invite = a.st().invite();
        let joining = start_join(folder, &invite.code, &info("x", "again")).unwrap();
        let mut c = invite.requests(folder).unwrap().remove(0);
        c.member.id = b.id();
        assert!(a.st_mut().admit(&c).is_err());
        a.st_mut().revoke(&b.id(), true).unwrap();
        assert!(a.st_mut().admit(&c).is_err());
        drop(joining);
    }

    // ------------------------------------------------------------ revocation

    #[test]
    fn revocation_rotates_the_key_for_everyone_else() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        let mut c = pair(&mut a, "c", folder);
        for d in [&mut a, &mut b, &mut c] {
            d.sync(folder).unwrap();
        }
        b.sync(folder).unwrap();
        assert_eq!(b.st().members.len(), 3, "b learned about c from the roster");
        let epoch = a.st().epoch;
        let c_keys = c.data.sync.clone().unwrap();

        let a_id = a.id();
        assert!(a.st_mut().revoke(&a_id, true).is_err(), "not this device");
        a.st_mut().revoke(&c.id(), true).unwrap();
        a.data.hosts.push(host("h9", "after", 100));
        a.sync(folder).unwrap();
        assert_eq!(a.st().epoch, epoch + 1);

        // b switches by itself: learning of the revocation, it starts an epoch of its own
        // (c might know whatever key b had), and a takes that one.
        b.sync(folder).unwrap();
        assert_eq!(b.st().epoch, epoch + 2);
        assert!(b.st().revoked.contains_key(&c.id()));
        a.sync(folder).unwrap();
        assert_eq!(a.st().key_id(), b.st().key_id());
        assert!(b.has_host("after"));
        assert!(b.data.devices.iter().any(|d| d.id == c.id() && d.revoked));

        // c finds out it was removed, and with the keys it had reads nothing written since.
        assert!(c.sync(folder).is_err());
        assert!(c.st().removed);
        assert!(!c.has_host("after"));
        assert!(!own_file(folder, &c).exists(), "a removed device deletes its own file");
        let raw = std::fs::read(own_file(folder, &a)).unwrap();
        let f: SnapshotFile = serde_json::from_slice(&raw).unwrap();
        let aad = snapshot_aad(&f.group, &f.device, f.epoch, &f.key_id, f.counter);
        assert!(crypto::open(c_keys.key.bytes(), &crypto::unb64(&f.body).unwrap(), &aad).is_err());

        // What c writes with its old keys is merged nowhere: a snapshot, and a roster that
        // revokes a and lets c back in.
        let mut evil = c_keys.clone();
        let mut evil_data = VaultData::default();
        evil_data.hosts.push(host("evil", "from-c", 999));
        let snap = snapshot(&evil_data, &SyncWhat::default(), &info(&c.id(), "c"));
        write_private(&own_file(folder, &c), &evil.seal_snapshot(&snap).unwrap()).unwrap();
        evil.revoke(&a_id, false).unwrap();
        write_private(&roster_path(folder, &c.id()).unwrap(), &evil.signed_roster().unwrap()).unwrap();
        write_private(&folder.join(SYNC_DIR).join("x.wmr"), &evil.signed_roster().unwrap()).unwrap();
        for d in [&mut a, &mut b] {
            let r = d.sync(folder).unwrap();
            assert!(!d.has_host("from-c"));
            assert!(d.st().revoked.contains_key(&c.id()));
            assert!(!d.st().revoked.contains_key(&a_id));
            // The first to see c's new file says so and deletes it (the revocation allows
            // that); the next one finds nothing left.
            assert_eq!(r.warning.unwrap_or_default().contains("revoked device"), d.name == "a", "{}", d.name);
            assert!(!own_file(folder, &c).exists());
        }
        assert_eq!(a.st().key_id(), b.st().key_id());
    }

    #[test]
    fn concurrent_revocations_settle_on_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        let c = pair(&mut a, "c", folder);
        let d = pair(&mut a, "d", folder);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        // Without syncing in between, a revokes c and b revokes d. The folder keeps both
        // rosters, the way a sync tool keeps a conflict copy.
        a.st_mut().revoke(&c.id(), true).unwrap();
        b.st_mut().revoke(&d.id(), true).unwrap();
        a.sync(folder).unwrap();
        b.sync(folder).unwrap();
        for _ in 0..3 {
            a.sync(folder).unwrap();
            b.sync(folder).unwrap();
        }
        assert_eq!(a.st().key_id(), b.st().key_id());
        assert_eq!(a.st().epoch, b.st().epoch);
        for st in [a.st(), b.st()] {
            assert!(st.revoked.contains_key(&c.id()) && st.revoked.contains_key(&d.id()));
            assert_eq!(st.keybox.keys().cloned().collect::<BTreeSet<_>>(), [a.id(), b.id()].into_iter().collect());
        }
        // Stable: another round changes nothing.
        let k = a.st().key_id();
        a.sync(folder).unwrap();
        b.sync(folder).unwrap();
        assert_eq!(a.st().key_id(), k);
    }

    // ------------------------------------------------------------ snapshots

    #[test]
    fn replayed_and_rolled_back_snapshots_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        b.data.hosts.push(host("h1", "first", 10));
        b.sync(folder).unwrap();
        let old = std::fs::read(own_file(folder, &b)).unwrap();
        a.sync(folder).unwrap();
        assert!(a.has_host("first"));
        b.data.hosts[0] = host("h1", "second", 20);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        assert!(a.has_host("second"));

        // The folder's owner puts the older file back.
        std::fs::write(own_file(folder, &b), &old).unwrap();
        let r = a.sync(folder).unwrap();
        assert!(a.has_host("second") && !a.has_host("first"));
        assert!(!r.changed);
        assert!(r.warning.unwrap_or_default().contains("older copy"));
        // Its owner puts its own file back on its next sync, even with nothing new.
        b.sync(folder).unwrap();
        assert_ne!(std::fs::read(own_file(folder, &b)).unwrap(), old);
        a.sync(folder).unwrap();
        // The same file twice is just nothing new.
        let r = a.sync(folder).unwrap();
        assert!(!r.changed && r.warning.is_none(), "{r:?}");
    }

    #[test]
    fn an_unchanged_device_does_not_rewrite_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        let before = std::fs::read(own_file(folder, &a)).unwrap();
        let roster_file = roster_path(folder, &a.id()).unwrap();
        let roster = std::fs::read(&roster_file).unwrap();
        let r = a.sync(folder).unwrap();
        assert!(!r.changed);
        assert_eq!(std::fs::read(own_file(folder, &a)).unwrap(), before);
        assert_eq!(std::fs::read(&roster_file).unwrap(), roster, "the roster isn't rewritten either");
        a.data.snippets.push(Snippet { id: "s1".into(), name: "n".into(), command: "uptime".into(), updated_at: 5, ..Default::default() });
        a.sync(folder).unwrap();
        assert_ne!(std::fs::read(own_file(folder, &a)).unwrap(), before);
    }

    #[test]
    fn forgotten_passwords_stay_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        a.data.hosts.push(host("h1", "web", 10));
        a.data.secrets.insert("host:h1".into(), Secret::new("hunter2"));
        a.data.secret_bindings.insert("host:h1".into(), vec![SecretBinding { address: "web.example".into(), port: 22, user: "root".into() }]);
        let mut b = pair(&mut a, "b", folder);
        b.sync(folder).unwrap();
        assert!(b.data.secrets.contains_key("host:h1"));
        assert_eq!(b.data.secret_bindings.get("host:h1").map(Vec::len), Some(1), "the binding travels with the password");

        std::thread::sleep(std::time::Duration::from_millis(5));
        a.data.forget_secret("host:h1");
        a.sync(folder).unwrap();
        // b's file in the folder still has it; a doesn't take it back.
        a.sync(folder).unwrap();
        assert!(!a.data.secrets.contains_key("host:h1"));
        b.sync(folder).unwrap();
        assert!(!b.data.secrets.contains_key("host:h1"), "b forgets it too");
        assert!(!b.data.secret_bindings.contains_key("host:h1"));
        a.sync(folder).unwrap();
        assert!(!a.data.secrets.contains_key("host:h1"));

        // Saved again later, it wins over the old "forget".
        std::thread::sleep(std::time::Duration::from_millis(5));
        a.data.secrets.insert("host:h1".into(), Secret::new("new-pass"));
        a.sync(folder).unwrap();
        b.sync(folder).unwrap();
        assert_eq!(b.data.secrets.get("host:h1").map(|s| s.as_str()), Some("new-pass"));
    }

    #[test]
    fn the_folder_is_read_carefully() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        a.sync(folder).unwrap();
        let sd = folder.join(SYNC_DIR);

        // Links, FIFOs and oversized files are refused without blocking.
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere.wms");
            std::fs::write(&target, b"x").unwrap();
            std::os::unix::fs::symlink(&target, sd.join("link.wms")).unwrap();
            assert!(read_bounded(&sd.join("link.wms"), MAX_SNAPSHOT).is_none());
            let fifo = std::ffi::CString::new(sd.join("pipe.wms").to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            assert!(read_bounded(&sd.join("pipe.wms"), MAX_SNAPSHOT).is_none());
            assert!(!list(&sd, usize::MAX, snapshot_name).iter().any(|(_, p)| p.ends_with("link.wms") || p.ends_with("pipe.wms")));
        }
        std::fs::write(sd.join("big.wms"), vec![b'{'; 11]).unwrap();
        assert!(read_bounded(&sd.join("big.wms"), 10).is_none());
        assert!(read_bounded(&sd.join("big.wms"), 11).is_some());
        // The number of files read is capped.
        for i in 0..MAX_SNAPSHOT_FILES + 20 {
            std::fs::write(sd.join(format!("junk{i:04}.wms")), b"\x01\x02old format").unwrap();
        }
        assert_eq!(list(&sd, MAX_SNAPSHOT_FILES, snapshot_name).len(), MAX_SNAPSHOT_FILES);
        let r = a.sync(folder).unwrap();
        assert!(r.unreadable <= MAX_SNAPSHOT_FILES);
        assert!(r.warning.unwrap_or_default().contains("older Watermelon"), "v1 files ask for pairing again");

        // A watermelon-sync that is a link is refused outright.
        #[cfg(unix)]
        {
            let other = tempfile::tempdir().unwrap();
            std::fs::create_dir(other.path().join("real")).unwrap();
            std::os::unix::fs::symlink(other.path().join("real"), other.path().join(SYNC_DIR)).unwrap();
            let err = fetch(other.path(), a.st_mut()).map(|_| ()).unwrap_err().to_string();
            assert!(err.contains("link"), "{err}");
        }
        assert!(fetch(&folder.join("missing"), a.st_mut()).is_err());
        // Device ids cannot escape the folder.
        assert!(snapshot_path(folder, "../../etc/x").is_err());
    }

    #[test]
    fn folder_with_another_group_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        assert!(!folder_has_other_group(folder, None).unwrap());
        let mut a = Device::founder("a");
        a.sync(folder).unwrap();
        assert!(folder_has_other_group(folder, None).unwrap());
        assert!(!folder_has_other_group(folder, Some(a.st().group_id())).unwrap());
        assert!(folder_has_other_group(folder, Some("another")).unwrap());
    }

    #[test]
    fn legacy_snapshots_of_this_device_are_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        std::fs::create_dir(folder.join(SYNC_DIR)).unwrap();
        std::fs::write(folder.join(SYNC_DIR).join("old-id.wms"), b"\x00binary v1 data").unwrap();
        remove_legacy_snapshot(folder, "old-id");
        assert!(!folder.join(SYNC_DIR).join("old-id.wms").exists());
        // A v2 file under that name stays.
        let mut a = Device::founder("a");
        a.sync(folder).unwrap();
        remove_legacy_snapshot(folder, &a.id());
        assert!(own_file(folder, &a).exists());
    }

    // ------------------------------------------------------------ merging

    fn sample() -> VaultData {
        let mut d = VaultData { version: 1, ..Default::default() };
        d.hosts = vec![host("h1", "web", 10), host("h2", "db", 10)];
        d.folders = vec![Folder { id: "f1".into(), name: "Prod".into(), updated_at: 10, ..Default::default() }];
        d.identities = vec![Identity { id: "i1".into(), name: "deploy".into(), updated_at: 10, ..Default::default() }];
        d.keys = vec![
            KeyRecord { id: "k1".into(), name: "synced".into(), updated_at: 10, ..Default::default() },
            KeyRecord { id: "k2".into(), name: "local only".into(), updated_at: 10, ..Default::default() },
        ];
        d.key_material.insert("k1".into(), Secret::at("PEM-K1", 10));
        d.key_material.insert("k2".into(), Secret::at("PEM-K2", 10));
        d.secrets.insert("host:h1".into(), Secret::at("host-pass", 10));
        d.secrets.insert("identity:i1".into(), Secret::at("identity-pass", 10));
        d.history.insert("h1".into(), vec!["ls".into(), "uptime".into()]);
        d.snippets = vec![Snippet { id: "s1".into(), name: "disk".into(), command: "df -h".into(), updated_at: 10, ..Default::default() }];
        d.known_hosts = vec![KnownHost { host: "web.example".into(), port: 22, algorithm: "ssh-ed25519".into(), added_at: 10, ..Default::default() }];
        d.tombstones.insert("old".into(), 5);
        d
    }

    fn remote(device: &str, data: VaultData) -> SyncSnapshot {
        SyncSnapshot { device: info(device, device), created_at: 100, data }
    }

    #[test]
    fn snapshot_filters_by_what() {
        let mut data = sample();
        data.sync = Some(SyncState::create("x"));
        data.secret_bindings.insert("host:h1".into(), vec![SecretBinding::default()]);
        data.secret_bindings.insert("identity:i1".into(), vec![SecretBinding::default()]);
        let what = SyncWhat { hosts: true, identities: false, keys: vec!["k1".into(), "missing".into()], snippets: false, settings: true, history: false };
        let s = snapshot(&data, &what, &info("A", "A"));
        assert_eq!(s.device.id, "A");
        assert_eq!(s.data.hosts.len(), 2);
        assert_eq!(s.data.folders.len(), 1);
        assert_eq!(s.data.known_hosts.len(), 1);
        assert!(s.data.identities.is_empty());
        assert!(s.data.snippets.is_empty());
        assert_eq!(s.data.keys.len(), 2, "key records always travel");
        assert_eq!(s.data.key_material.keys().collect::<Vec<_>>(), vec!["k1"]);
        assert_eq!(s.data.secrets.keys().collect::<Vec<_>>(), vec!["host:h1"]);
        assert_eq!(s.data.secret_bindings.keys().collect::<Vec<_>>(), vec!["host:h1"]);
        assert!(s.data.history.is_empty());
        assert!(s.data.sync.is_none(), "membership never travels");
        assert!(s.data.devices.is_empty());
        assert_eq!(s.data.tombstones.len(), 1);
        let json = String::from_utf8(crypto::to_json_zeroizing(&s).unwrap().to_vec()).unwrap();
        assert!(!json.contains("signSk") && !json.contains("\"sync\""));

        let all = SyncWhat { hosts: true, identities: true, keys: vec![], snippets: true, settings: true, history: true };
        let s = snapshot(&data, &all, &info("A", "A"));
        assert_eq!(s.data.secrets.len(), 2);
        assert_eq!(s.data.history.len(), 1);
        assert_eq!(s.data.snippets.len(), 1);
        assert!(s.data.key_material.is_empty());

        let nothing = SyncWhat { hosts: false, identities: false, keys: vec![], snippets: false, settings: false, history: false };
        let s = snapshot(&data, &nothing, &info("A", "A"));
        assert!(s.data.hosts.is_empty() && s.data.secrets.is_empty() && s.data.known_hosts.is_empty());
    }

    #[test]
    fn merge_last_writer_wins() {
        let mut local = sample();
        local.hosts.push(host("h3", "local-newer", 50));
        let mut r = VaultData {
            hosts: vec![host("h1", "web-renamed", 20), host("h3", "remote-older", 40), host("h4", "brand-new", 30)],
            ..Default::default()
        };
        r.secrets.insert("host:h1".into(), Secret::at("new-pass", 20));
        r.secrets.insert("host:h4".into(), Secret::at("h4-pass", 30));
        r.secrets.insert("host:h3".into(), Secret::at("stale-pass", 40));
        r.secrets.insert("host:h2".into(), Secret::at("filled-in", 1));
        local.secrets.insert("host:h3".into(), Secret::at("local-pass", 50));
        r.snippets = vec![Snippet { id: "s2".into(), name: "x".into(), command: "x".into(), updated_at: 5, ..Default::default() }];
        let what = SyncWhat { snippets: false, ..Default::default() };
        let rep = merge(&mut local, &[remote("B", r)], &what);
        let label = |id: &str| local.hosts.iter().find(|h| h.id == id).map(|h| h.label.clone());
        assert_eq!(label("h1").as_deref(), Some("web-renamed"));
        assert_eq!(label("h3").as_deref(), Some("local-newer"));
        assert_eq!(label("h4").as_deref(), Some("brand-new"));
        assert_eq!((rep.added, rep.updated, rep.deleted), (1, 1, 0));
        assert!(rep.changed);
        let secret = |o: &str| local.secrets.get(o).map(|s| s.as_str().to_string());
        assert_eq!(secret("host:h1").as_deref(), Some("new-pass"));
        assert_eq!(secret("host:h4").as_deref(), Some("h4-pass"));
        assert_eq!(secret("host:h3").as_deref(), Some("local-pass"), "an older secret doesn't replace a newer one");
        assert_eq!(secret("host:h2").as_deref(), Some("filled-in"), "a missing secret is filled in");
        assert_eq!(local.snippets.len(), 1, "snippet sync is off");

        // Merging the same snapshot again changes nothing.
        let r2 = VaultData { hosts: vec![host("h1", "web-renamed", 20)], ..Default::default() };
        let rep = merge(&mut local, &[remote("B", r2)], &what);
        assert_eq!((rep.added, rep.updated, rep.deleted), (0, 0, 0));
        assert!(!rep.changed);

        // Secrets saved before stamps existed (0 on both sides) follow their record.
        local.secrets.insert("host:h1".into(), Secret::at("legacy-local", 0));
        let mut r3 = VaultData { hosts: vec![host("h1", "renamed-again", 30)], ..Default::default() };
        r3.secrets.insert("host:h1".into(), Secret::at("legacy-remote", 0));
        merge(&mut local, &[remote("B", r3)], &what);
        assert_eq!(local.secrets.get("host:h1").map(|s| s.as_str()), Some("legacy-remote"));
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
    fn merge_known_hosts_keys_history() {
        let mut local = sample();
        let mut r = VaultData {
            known_hosts: vec![
                KnownHost { host: "WEB.example".into(), port: 22, algorithm: "ssh-ed25519".into(), fingerprint: "SHA256:new".into(), added_at: 20, ..Default::default() },
                KnownHost { host: "db.example".into(), port: 2222, added_at: 5, ..Default::default() },
                KnownHost { host: "gone.example".into(), port: 22, added_at: 5, ..Default::default() },
                // another key type for a host this device already trusts: added next to it
                KnownHost { host: "web.example".into(), port: 22, algorithm: "ecdsa-sha2-nistp256".into(), fingerprint: "SHA256:ec".into(), added_at: 3, ..Default::default() },
            ],
            ..Default::default()
        };
        r.tombstones.insert(known_host_tombstone_id("gone.example", 22), 6);
        r.keys = vec![KeyRecord { id: "k3".into(), name: "from B".into(), updated_at: 30, ..Default::default() }];
        r.key_material.insert("k3".into(), Secret::at("PEM-K3", 30));
        r.key_material.insert("k2".into(), Secret::at("PEM-K2-REMOTE", 30));
        r.key_material.insert("unknown".into(), Secret::at("PEM-X", 30));
        r.history.insert("h1".into(), vec!["uptime".into(), "htop".into()]);
        r.history.insert("nohost".into(), vec!["x".into()]);
        let what = SyncWhat { history: true, ..Default::default() };
        merge(&mut local, &[remote("B", r)], &what);

        assert_eq!(local.known_hosts.len(), 3);
        assert_eq!(local.known_hosts[0].fingerprint, "SHA256:new", "newer key of the same type for the same host:port wins");
        assert!(local.known_hosts.iter().any(|k| k.algorithm == "ecdsa-sha2-nistp256" && k.fingerprint == "SHA256:ec"), "other key types merge separately");
        assert!(local.known_hosts.iter().any(|k| k.host == "db.example" && k.port == 2222));
        assert!(!local.known_hosts.iter().any(|k| k.host == "gone.example"));
        assert_eq!(local.key_material.get("k3").map(|s| s.as_str()), Some("PEM-K3"));
        assert_eq!(local.key_material.get("k2").map(|s| s.as_str()), Some("PEM-K2"), "local material is kept when the record did not change");
        assert!(!local.key_material.contains_key("unknown"));
        assert_eq!(local.history["h1"], vec!["ls", "uptime", "htop"]);
        assert!(!local.history.contains_key("nohost"));
    }

    #[test]
    fn merged_records_are_validated() {
        let mut local = sample();
        let mut evil_host = host("h7", "x", 50);
        evil_host.address = "-oProxyCommand=touch /tmp/pwned".into();
        let mut ctl = host("h8", "ok", 50);
        ctl.label = "Prod\u{202E}gnp.exe".into();
        let r = VaultData {
            hosts: vec![evil_host, ctl, host("bad id/../", "x", 50)],
            folders: vec![Folder { id: "f9".into(), name: String::new(), updated_at: 50, ..Default::default() }],
            snippets: vec![Snippet { id: "s9".into(), name: "x".into(), command: "rm -rf /\u{1b}[2K".into(), updated_at: 50, ..Default::default() }],
            ..Default::default()
        };
        let (rep, tally) = merge_counted(&mut local, &[remote("B", r)], &SyncWhat::default());
        assert!(!local.hosts.iter().any(|h| h.id == "h7"), "an address that is an ssh option is refused");
        let h8 = local.hosts.iter().find(|h| h.id == "h8").unwrap();
        assert!(!h8.label.contains('\u{202E}'), "labels are cleaned like a local save");
        assert!(!local.hosts.iter().any(|h| h.id.contains('/')));
        assert!(!local.folders.iter().any(|f| f.id == "f9"));
        assert!(local.snippets.iter().find(|s| s.id == "s9").is_none_or(|s| !s.command.contains('\u{1b}')));
        assert!(tally.rejected >= 2, "{tally:?}");
        assert_eq!(rep.added, 2);
    }

    #[test]
    fn a_merge_that_would_loop_jump_hosts_is_undone() {
        let mut local = VaultData { hosts: vec![Host { jump_chain: vec!["b".into()], ..host("a", "a", 10) }, host("b", "b", 10)], ..Default::default() };
        // The other device made b jump through a: together, a loop.
        let r = VaultData { hosts: vec![Host { jump_chain: vec!["a".into()], ..host("b", "b-remote", 20) }, host("c", "c", 20)], ..Default::default() };
        let (rep, tally) = merge_counted(&mut local, &[remote("B", r)], &SyncWhat::default());
        assert_eq!(tally.loops, 1);
        assert!(crate::core::jump_loop(&local).is_none());
        assert_eq!(local.hosts.iter().find(|h| h.id == "b").unwrap().label, "b");
        assert!(!local.hosts.iter().any(|h| h.id == "c"), "that device's hosts merge as a whole or not at all");
        assert!(!rep.changed);
        let notes = Notes::default();
        assert!(notes.message(&[], false, &tally).unwrap().contains("loop"));
    }

    #[test]
    fn secrets_serialize_with_stamps_and_read_old_plain_strings() {
        let s = Secret::at("p\"w\nd", 42);
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("p\\\"w"), "the value is base64: {json}");
        assert_eq!(serde_json::from_str::<Secret>(&json).unwrap(), s);
        let old: Secret = serde_json::from_str("\"hunter2\"").unwrap();
        assert_eq!((old.as_str(), old.updated_at()), ("hunter2", 0));
        assert_eq!(format!("{s:?}"), "Secret(..)");
        assert!(serde_json::from_str::<Secret>("{\"at\":1}").is_err());
        assert!(serde_json::from_str::<Secret>("{\"b64\":\"!!\",\"at\":1}").is_err());
    }

    #[test]
    fn qr_codes() {
        let svg = qr_svg(&SyncState::create("x").invite().code);
        assert!(svg.starts_with("<svg"), "{svg}");
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("<path"));
        assert_eq!(qr_svg(&"x".repeat(5000)), "");
    }

    // ------------------------------------------------------------ round 2: hostile rosters

    /// A roster from `st` as it would be after `edit`, signed by `st`, written under `name`.
    fn write_roster_as(folder: &Path, st: &SyncState, name: &str, edit: impl FnOnce(&mut SyncState)) -> SyncState {
        let mut forged = st.clone();
        edit(&mut forged);
        write_private(&folder.join(SYNC_DIR).join(name), &forged.signed_roster().unwrap()).unwrap();
        forged
    }

    /// A revoked device writes a far-ahead roster with a key of its own, boxed for the
    /// others (not for itself), before a device that hasn't heard of the revocation syncs.
    #[test]
    fn a_revoked_device_cannot_hand_the_group_a_key() {
        for also_revokes_the_revoker in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path();
            let mut a = Device::founder("a");
            let mut b = pair(&mut a, "b", folder);
            let r = pair(&mut a, "r", folder);
            b.sync(folder).unwrap();
            a.sync(folder).unwrap();
            let r_state = r.data.sync.clone().unwrap();
            let (a_id, b_id, r_id) = (a.id(), b.id(), r.id());

            a.st_mut().revoke(&r_id, true).unwrap();
            a.sync(folder).unwrap();
            let evil = write_roster_as(folder, &r_state, &format!("roster.{r_id}.wmr"), |s| {
                s.epoch += 1000;
                s.key = SecretKey::random();
                s.keybox.clear();
                s.fill_keybox();
                s.keybox.remove(&r_id);
                if also_revokes_the_revoker {
                    s.revoked.insert(a_id.clone(), 1);
                    s.members.retain(|m| m.id != a_id);
                    s.keybox.remove(&a_id);
                }
            });
            // Any other name is never read.
            write_private(&folder.join(SYNC_DIR).join("x.wmr"), &evil.signed_roster().unwrap()).unwrap();
            let evil_key = evil.key_id();

            for _ in 0..3 {
                let _ = b.sync(folder);
                let _ = a.sync(folder);
            }
            for d in [&a, &b] {
                let st = d.st();
                if st.removed {
                    // Fails safe: when the revoked device revoked the revoker as well, the
                    // device that saw both revokes both, and the revoker is out.
                    assert!(also_revokes_the_revoker && d.id() == a_id, "{}", d.name);
                    continue;
                }
                assert_ne!(st.key_id(), evil_key, "{} is on a key r made", d.name);
                assert!(st.revoked.contains_key(&r_id));
                assert!(!st.keybox.contains_key(&r_id));
                // r, with every key it ever had, opens nothing of the current key box.
                assert!(r_state.open_keybox(&RosterBody {
                    group: st.group.clone(),
                    epoch: st.epoch,
                    key_id: st.key_id(),
                    members: vec![],
                    revoked: BTreeMap::new(),
                    keybox: st.keybox.clone(),
                    written_at: 0,
                })
                .is_none());
            }
            assert!(!b.st().removed, "b never loses its membership to r");
            assert!(b.st().members.iter().any(|m| m.id == b_id));
        }
    }

    /// A device that took a (then still trusted) member's key moves off it as soon as it
    /// learns that member was revoked: whoever made a key may know it.
    #[test]
    fn a_key_made_by_a_device_revoked_later_is_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut d = pair(&mut a, "d", folder);
        let mut r = pair(&mut a, "r", folder);
        d.sync(folder).unwrap();
        r.sync(folder).unwrap();
        // r, still a member, rotates far ahead: d adopts its key.
        let r_id = r.id();
        let far = r.st().epoch + 500;
        r.st_mut().rotate_past(far).unwrap();
        let r_key = r.st().key_id();
        r.sync(folder).unwrap();
        d.sync(folder).unwrap();
        assert_eq!(d.st().key_id(), r_key);
        // a revokes r (a never saw r's key); d learns it and leaves r's key behind.
        a.st_mut().revoke(&r_id, true).unwrap();
        a.sync(folder).unwrap();
        d.sync(folder).unwrap();
        assert_ne!(d.st().key_id(), r_key);
        assert!(d.st().epoch > r.st().epoch);
        a.sync(folder).unwrap();
        assert_eq!(a.st().key_id(), d.st().key_id());
    }

    #[test]
    fn far_ahead_epochs_are_refused_and_revoking_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let m = pair(&mut a, "m", folder);
        let x = pair(&mut a, "x", folder);
        a.sync(folder).unwrap();
        let m_state = m.data.sync.clone().unwrap();
        let epoch = a.st().epoch;
        for far in [epoch + MAX_EPOCH_STEP + 1, u64::MAX] {
            write_roster_as(folder, &m_state, &format!("roster.{}.wmr", m.id()), |s| {
                s.epoch = far;
                s.keybox.clear();
                s.fill_keybox();
            });
            a.sync(folder).unwrap();
            assert!(a.st().epoch < far);
        }
        // The state is whole, and revoking (which rotates) works.
        a.st_mut().revoke(&x.id(), true).unwrap();
        assert!(a.st().epoch > epoch);
        a.sync(folder).unwrap();
    }

    #[test]
    fn revocations_count_only_for_devices_that_were_members() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let m = pair(&mut a, "m", folder);
        let x = pair(&mut a, "x", folder);
        a.sync(folder).unwrap();
        let m_state = m.data.sync.clone().unwrap();
        // A member fills its roster's revoked list with ids nobody has seen.
        write_roster_as(folder, &m_state, &format!("roster.{}.wmr", m.id()), |s| {
            for i in 0..MAX_REVOKED - 10 {
                s.revoked.insert(format!("junk-{i}"), 1);
            }
            s.known.extend(s.revoked.keys().cloned());
        });
        a.sync(folder).unwrap();
        assert!(!a.st().revoked.keys().any(|id| id.starts_with("junk-")));
        // Real revocations are still kept and still go out.
        a.st_mut().revoke(&x.id(), true).unwrap();
        a.sync(folder).unwrap();
        assert!(a.st().revoked.contains_key(&x.id()));
        assert!(a.st().signed_roster().is_ok());
    }

    #[test]
    fn revoking_takes_along_the_devices_it_added_and_new_devices_are_announced() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        b.sync(folder).unwrap();
        // b adds c; a hears of it from b's roster and says so.
        let c = pair(&mut b, "c", folder);
        let r = a.sync(folder).unwrap();
        assert_eq!(r.new_devices.len(), 1, "{:?}", r.new_devices);
        assert_eq!(r.new_devices[0].name, "c");
        assert_eq!(r.new_devices[0].added_by.as_deref(), Some("b"));
        assert_eq!(r.new_devices[0].fingerprint, c.st().fingerprint());
        assert!(a.sync(folder).unwrap().new_devices.is_empty(), "announced once");
        let dc = a.data.devices.iter().find(|d| d.id == c.id()).unwrap();
        assert_eq!(dc.added_by.as_deref(), Some(b.id().as_str()));
        assert_eq!(dc.fingerprint, c.st().fingerprint());
        assert_eq!(a.st().added_by_closure(&b.id()), vec![c.id()]);

        let mut keep = a.data.sync.clone().unwrap();
        assert_eq!(keep.revoke(&b.id(), false).unwrap(), vec![b.id()]);
        assert!(keep.members.iter().any(|m| m.id == c.id()));
        let gone = a.st_mut().revoke(&b.id(), true).unwrap();
        assert_eq!(gone, vec![b.id(), c.id()]);
        assert!(a.st().revoked.contains_key(&c.id()));
    }

    #[test]
    fn nothing_goes_out_while_a_newer_key_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        // a moves to a newer key without boxing it for b (as a device that didn't know b
        // yet would), and writes with it.
        a.st_mut().rotate_past(0).unwrap();
        let b_id = b.id();
        a.st_mut().keybox.remove(&b_id);
        a.data.hosts.push(host("h1", "new", 10));
        let me = a.me();
        let a_id = a.id();
        let mut st = a.data.sync.take().unwrap();
        let snap = snapshot(&a.data, &SyncWhat::default(), &me);
        write_private(&roster_path(folder, &a_id).unwrap(), &st.signed_roster().unwrap()).unwrap();
        write_private(&snapshot_path(folder, &a_id).unwrap(), &st.seal_snapshot(&snap).unwrap()).unwrap();
        a.data.sync = Some(st);

        let before = std::fs::read(own_file(folder, &b)).unwrap();
        let roster_before = std::fs::read(roster_path(folder, &b_id).unwrap()).unwrap();
        b.data.hosts.push(host("h2", "b-secret-host", 10));
        let r = b.sync(folder).unwrap();
        assert!(b.st().waiting_for_key() && b.st().holding());
        assert!(r.warning.unwrap_or_default().contains("newest sync key"));
        assert_eq!(std::fs::read(own_file(folder, &b)).unwrap(), before, "b's new host isn't published under the old key");
        assert_eq!(std::fs::read(roster_path(folder, &b_id).unwrap()).unwrap(), roster_before);
        // a boxes the key for b (fill_keybox on its next sync): b catches up and publishes.
        a.sync(folder).unwrap();
        b.sync(folder).unwrap();
        assert!(!b.st().holding());
        assert_eq!(b.st().key_id(), a.st().key_id());
        assert_ne!(std::fs::read(own_file(folder, &b)).unwrap(), before);
    }

    #[test]
    fn rosters_are_read_only_under_their_signers_names() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let m = pair(&mut a, "m", folder);
        let n = pair(&mut a, "n", folder);
        a.sync(folder).unwrap();
        // m's roster with an extra member, filed under n's name and under a free name.
        let extra = DeviceKeys::new().member("sleeper", &m.id());
        let m_state = m.data.sync.clone().unwrap();
        for name in [format!("roster.{}.wmr", n.id()), "roster.wmr".to_string(), "m.wmr".to_string()] {
            write_roster_as(folder, &m_state, &name, |s| s.members.push(extra.clone()));
        }
        a.sync(folder).unwrap();
        assert!(!a.st().members.iter().any(|x| x.id == extra.id));
        // Under its own name it counts (and is announced).
        write_roster_as(folder, &m_state, &format!("roster.{}.wmr", m.id()), |s| {
            s.members.push(extra.clone());
            s.known.insert(extra.id.clone());
        });
        let r = a.sync(folder).unwrap();
        assert!(a.st().members.iter().any(|x| x.id == extra.id));
        assert_eq!(r.new_devices.len(), 1);
    }

    #[test]
    fn junk_names_do_not_push_real_files_out() {
        let dir = tempfile::tempdir().unwrap();
        let sd = dir.path().join(SYNC_DIR);
        std::fs::create_dir(&sd).unwrap();
        for i in 0..300 {
            std::fs::write(sd.join(format!("aaa-junk-{i}.txt")), b"x").unwrap();
            std::fs::write(sd.join(format!("roster.not valid {i}.wmr")), b"x").unwrap();
        }
        std::fs::write(sd.join("zzz-real.wms"), b"x").unwrap();
        let found = list(&sd, 5, snapshot_name);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "zzz-real");
        assert!(list(&sd, 5, roster_name).is_empty());
    }

    #[test]
    fn another_group_counts_only_if_it_is_whole_and_recent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut other = Device::founder("other");
        other.sync(folder).unwrap();
        assert!(folder_has_other_group(folder, None).unwrap());
        let p = roster_path(folder, &other.id()).unwrap();
        // Old: an abandoned group doesn't keep a new one out.
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() - FOREIGN_ROSTER_AGE - std::time::Duration::from_secs(60)).unwrap();
        drop(f);
        assert!(!folder_has_other_group(folder, None).unwrap());
        // Not whole (a broken signature): doesn't count either.
        let mut raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        raw["sig"] = serde_json::json!(crypto::b64(&[0u8; 64]));
        std::fs::write(&p, serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(!folder_has_other_group(folder, None).unwrap());
    }

    #[test]
    fn the_pairing_comparison_tells_a_second_requester_apart() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        a.sync(folder).unwrap();
        let invite = a.st().invite();
        let real = start_join(folder, &invite.code, &info("x", "phone")).unwrap();
        // Someone who saw the same code asks too.
        let other = start_join(folder, &invite.code, &info("y", "phone")).unwrap();
        let found = invite.requests(folder).unwrap();
        assert_eq!(found.len(), 2);
        assert_ne!(real.compare_code, other.compare_code);
        let codes: BTreeSet<&str> = found.iter().map(|c| c.compare_code.as_str()).collect();
        assert!(codes.contains(real.compare_code.as_str()) && codes.contains(other.compare_code.as_str()));
        // Another code for the same device keys gives another comparison code.
        let again = a.st().invite();
        let reqs = again.requests(folder).unwrap();
        assert!(reqs.is_empty());
        assert_eq!(real.compare_code.len(), 14);
    }


    // ------------------------------------------------------------ round 3

    /// Writes a device's roster and snapshot as they are, without reading the folder first
    /// (two devices acting at the same moment).
    fn publish_now(d: &mut Device, folder: &Path) {
        let me = d.me();
        let mut st = d.data.sync.take().unwrap();
        let snap = snapshot(&d.data, &SyncWhat::default(), &me);
        let out = Outgoing {
            device_id: st.device_id.clone(),
            roster: Some(st.signed_roster().unwrap()),
            snapshot: Some(st.seal_snapshot(&snap).unwrap()),
            remove_snapshots: vec![],
            remove_rosters: vec![],
        };
        d.data.sync = Some(st);
        publish(folder, &out).unwrap();
    }

    /// A member that is later revoked plants a device through another member: once the
    /// revocation is known it is revoked too, wherever it was picked up, and no new key is
    /// boxed for it. A member can't claim someone else added its plant either.
    #[test]
    fn devices_planted_by_a_revoked_member_are_revoked_too() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut c = pair(&mut a, "c", folder);
        let mut r = pair(&mut a, "r", folder);
        c.sync(folder).unwrap();
        r.sync(folder).unwrap();
        let (r_id, c_id) = (r.id(), c.id());
        // r lists a sybil it "added", and one it says c added.
        let sybil = DeviceKeys::new().member("sybil", &r_id);
        let forged = DeviceKeys::new().member("forged", &c_id);
        r.st_mut().members.push(sybil.clone());
        r.st_mut().members.push(forged.clone());
        r.st_mut().known.insert(sybil.id.clone());
        r.st_mut().known.insert(forged.id.clone());
        r.st_mut().fill_keybox();
        publish_now(&mut r, folder);
        // c picks up the sybil (r vouches for it), not the forged one (c's own roster doesn't list it).
        let rep = c.sync(folder).unwrap();
        assert!(c.st().members.iter().any(|m| m.id == sybil.id));
        assert!(!c.st().members.iter().any(|m| m.id == forged.id));
        assert_eq!(rep.new_devices.len(), 1);
        assert_eq!(rep.new_devices[0].added_by.as_deref(), Some("r"));

        // a revokes r (and what it added, as far as a knows: nothing), without having
        // synced since: then reads c's roster, which still lists the sybil.
        a.st_mut().revoke(&r_id, true).unwrap();
        for _ in 0..3 {
            a.sync(folder).unwrap();
            c.sync(folder).unwrap();
        }
        for d in [&a, &c] {
            let st = d.st();
            assert!(st.revoked.contains_key(&sybil.id), "{}", d.name);
            assert!(!st.members.iter().any(|m| m.id == sybil.id || m.id == forged.id), "{}", d.name);
            assert!(!st.keybox.contains_key(&sybil.id), "{}: no key box for the sybil", d.name);
        }
        assert_eq!(a.st().key_id(), c.st().key_id());
    }

    #[test]
    fn leaving_revokes_this_device_for_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        let (epoch, b_id) = (a.st().epoch, b.id());
        leave(folder, b.st()).unwrap();
        assert!(!own_file(folder, &b).exists());
        a.sync(folder).unwrap();
        assert!(a.st().revoked.contains_key(&b_id), "a counts b out");
        assert!(a.st().epoch > epoch, "and starts a key b never had");
        assert!(!a.st().keybox.contains_key(&b_id));
        assert!(!roster_path(folder, &b_id).unwrap().exists(), "the farewell is deleted once a's roster carries it");
        assert!(a.data.devices.iter().any(|d| d.id == b_id && d.revoked));

        // A device alone in its group leaves no group behind: the folder is free again.
        let dir = tempfile::tempdir().unwrap();
        let mut solo = Device::founder("solo");
        solo.sync(dir.path()).unwrap();
        assert!(folder_has_other_group(dir.path(), None).unwrap());
        leave(dir.path(), solo.st()).unwrap();
        assert!(!folder_has_other_group(dir.path(), None).unwrap());
    }

    /// Two devices rotating at the same moment pick one epoch with two keys. Until the tie
    /// settles, the other key's files are pending, not damaged.
    #[test]
    fn a_rotation_tie_is_pending_not_damage() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        let mut c = pair(&mut a, "c", folder);
        for d in [&mut b, &mut c, &mut a] {
            d.sync(folder).unwrap();
        }
        a.st_mut().rotate_past(0).unwrap();
        b.st_mut().rotate_past(0).unwrap();
        assert_eq!(a.st().epoch, b.st().epoch);
        assert_ne!(a.st().key_id(), b.st().key_id());
        publish_now(&mut a, folder);
        publish_now(&mut b, folder);
        let r = c.sync(folder).unwrap();
        let w = r.warning.unwrap_or_default();
        assert!(!w.contains("integrity"), "{w}");
        assert!(w.contains("not on the current sync key"), "{w}");
        // It settles: everyone on the smaller key id.
        for _ in 0..2 {
            for d in [&mut a, &mut b, &mut c] {
                d.sync(folder).unwrap();
            }
        }
        assert!(a.st().key_id() == b.st().key_id() && b.st().key_id() == c.st().key_id());
        let r = c.sync(folder).unwrap();
        assert!(r.warning.is_none(), "{r:?}");
    }

    /// A device that holds back (a member already writes with a newer key, whose roster it
    /// can't read) still publishes a revocation made on it: the roster goes out, the
    /// snapshot doesn't.
    #[test]
    fn a_holding_device_still_publishes_its_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let mut a = Device::founder("a");
        let mut b = pair(&mut a, "b", folder);
        let x = pair(&mut a, "x", folder);
        b.sync(folder).unwrap();
        a.sync(folder).unwrap();
        // a writes two epochs ahead, and its roster doesn't reach b.
        a.st_mut().rotate_past(0).unwrap();
        a.st_mut().rotate_past(0).unwrap();
        publish_now(&mut a, folder);
        std::fs::remove_file(roster_path(folder, &a.id()).unwrap()).unwrap();
        let b_id = b.id();
        b.sync(folder).unwrap();
        assert!(b.st().holding() && !b.st().waiting_for_key());
        let before = std::fs::read(own_file(folder, &b)).unwrap();
        // The user revokes x on b.
        b.st_mut().revoke(&x.id(), true).unwrap();
        b.sync(folder).unwrap();
        assert!(b.st().holding());
        let roster: RosterFile = serde_json::from_slice(&std::fs::read(roster_path(folder, &b_id).unwrap()).unwrap()).unwrap();
        assert!(roster.self_signed().unwrap().revoked.contains_key(&x.id()), "the revocation is out");
        assert_eq!(std::fs::read(own_file(folder, &b)).unwrap(), before, "the snapshot isn't");
        // a learns it from b's roster and leaves its key, which x had, behind.
        let old = a.st().key_id();
        a.sync(folder).unwrap();
        assert!(a.st().revoked.contains_key(&x.id()));
        assert!(!a.st().keybox.contains_key(&x.id()));
        assert_ne!(a.st().key_id(), old);
    }
}
