//! Data model shared with the UI. Everything here serializes as camelCase JSON.
//! Secrets (passwords, private keys) never live in these types: they are kept in
//! `VaultData::secrets` / `VaultData::key_material` and never sent to the UI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub type Id = String;

pub fn new_id() -> Id {
    uuid::Uuid::new_v4().to_string()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Production,
    Staging,
    Dev,
    #[default]
    None,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct HostAuth {
    /// A shared identity (user + key/password). Overrides the fields below when set.
    pub identity_id: Option<Id>,
    /// A key from the vault's key manager.
    pub key_id: Option<Id>,
    /// Offer the keys held by the system ssh-agent.
    pub use_agent: bool,
    /// Try password authentication (saved password, or ask).
    pub use_password: bool,
    /// Allow keyboard-interactive prompts (passwords, one-time codes).
    pub use_keyboard_interactive: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Host {
    pub id: Id,
    pub label: String,
    pub address: String,
    pub port: u16,
    pub user: String,
    pub folder_id: Option<Id>,
    pub environment: Environment,
    pub color: Option<String>,
    pub tags: Vec<String>,
    pub notes: String,
    pub auth: HostAuth,
    /// Jump hosts, first hop first (ids of other hosts).
    pub jump_chain: Vec<Id>,
    pub agent_forwarding: bool,
    pub auto_reconnect: bool,
    /// Attach (or create) this tmux session after login.
    pub tmux_session: Option<String>,
    pub shell_integration: bool,
    pub startup_command: Option<String>,
    pub env_vars: Vec<EnvVar>,
    pub keepalive_secs: u32,
    pub compression: bool,
    pub legacy_algorithms: bool,
    pub encoding: String,
    pub sftp_start_dir: Option<String>,
    /// Remote paths saved for quick access in the file browser.
    pub bookmarks: Vec<String>,
    pub term_theme: Option<String>,
    pub favorite: bool,
    pub archived: bool,
    /// Detected on first connect, e.g. "ubuntu", "debian", "alpine".
    pub os: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used: Option<i64>,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            id: String::new(),
            label: String::new(),
            address: String::new(),
            port: 22,
            user: String::new(),
            folder_id: None,
            environment: Environment::None,
            color: None,
            tags: Vec::new(),
            notes: String::new(),
            auth: HostAuth { use_agent: true, use_password: true, use_keyboard_interactive: true, ..Default::default() },
            jump_chain: Vec::new(),
            agent_forwarding: false,
            auto_reconnect: true,
            tmux_session: None,
            shell_integration: false,
            startup_command: None,
            env_vars: Vec::new(),
            keepalive_secs: 30,
            compression: false,
            legacy_algorithms: false,
            encoding: "utf-8".into(),
            sftp_start_dir: None,
            bookmarks: Vec::new(),
            term_theme: None,
            favorite: false,
            archived: false,
            os: None,
            created_at: 0,
            updated_at: 0,
            last_used: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderDefaults {
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_id: Option<Id>,
    pub jump_chain: Option<Vec<Id>>,
    pub environment: Option<Environment>,
    pub color: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Folder {
    pub id: Id,
    pub name: String,
    pub parent_id: Option<Id>,
    pub defaults: FolderDefaults,
    pub collapsed: bool,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Identity {
    pub id: Id,
    pub name: String,
    pub user: Option<String>,
    pub key_id: Option<Id>,
    pub use_agent: bool,
    pub use_password: bool,
    pub updated_at: i64,
}

/// A private key stored in the vault (the material itself is in `VaultData::key_material`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRecord {
    pub id: Id,
    pub name: String,
    /// OpenSSH algorithm name, e.g. "ssh-ed25519".
    pub algorithm: String,
    pub bits: Option<u32>,
    pub comment: String,
    /// OpenSSH public key line.
    pub public_key: String,
    pub fingerprint: String,
    pub has_passphrase: bool,
    /// The file it was imported from, if any.
    pub source_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// What the UI sees for a key.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    #[serde(flatten)]
    pub record: KeyRecord,
    /// "Ed25519", "ECDSA P-256", "RSA 4096", "Ed25519 · FIDO2"...
    pub label: String,
    pub randomart: String,
    /// Host ids and identity ids that use this key.
    pub used_by_hosts: Vec<Id>,
    pub used_by_identities: Vec<Id>,
    /// "weak", "noPassphrase", "sha1Only"...
    pub warnings: Vec<String>,
    pub in_agent: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct KnownHost {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    /// Base64 key blob as in known_hosts.
    pub public_key: String,
    pub added_at: i64,
    /// "watermelon" (trusted here) or "known_hosts" (read from ~/.ssh/known_hosts).
    pub source: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Snippet {
    pub id: Id,
    pub name: String,
    pub command: String,
    pub description: String,
    pub tags: Vec<String>,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunnelKind {
    #[default]
    Local,
    Remote,
    Dynamic,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Tunnel {
    pub id: Id,
    pub name: String,
    pub host_id: Id,
    pub kind: TunnelKind,
    /// Where we listen: locally for Local/Dynamic, on the server for Remote.
    pub bind_address: String,
    pub bind_port: u16,
    /// Destination host/port as seen from the server (Local) or from here (Remote).
    pub dest_host: String,
    pub dest_port: u16,
    pub auto_start: bool,
    pub updated_at: i64,
}

impl Default for Tunnel {
    fn default() -> Self {
        Tunnel {
            id: String::new(),
            name: String::new(),
            host_id: String::new(),
            kind: TunnelKind::Local,
            bind_address: "127.0.0.1".into(),
            bind_port: 0,
            dest_host: "localhost".into(),
            dest_port: 0,
            auto_start: false,
            updated_at: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Workspace {
    pub id: Id,
    pub name: String,
    /// Opaque layout description owned by the UI.
    pub layout: serde_json::Value,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceInfo {
    pub id: Id,
    pub name: String,
    pub platform: String,
    pub app_version: String,
    pub last_seen: i64,
    pub revoked: bool,
    /// Short fingerprint of its sync keys, from the roster ("ABCD-EFGH-JKMN").
    pub fingerprint: String,
    /// The device that added it to the sync, if known.
    pub added_by: Option<Id>,
    /// The sync key generation its latest file was written with (0: not seen yet).
    pub epoch: u64,
}

/// A server account a saved password belongs to: where it may be sent without asking.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SecretBinding {
    /// Lowercased, as the host record has it (a name or an IP).
    pub address: String,
    pub port: u16,
    pub user: String,
}

impl SecretBinding {
    /// "user@address:port", with brackets around IPv6 addresses.
    pub fn describe(&self) -> String {
        if self.address.contains(':') {
            format!("{}@[{}]:{}", self.user, self.address, self.port)
        } else {
            format!("{}@{}:{}", self.user, self.address, self.port)
        }
    }
}

/// Everything inside the encrypted vault.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultData {
    pub version: u32,
    pub hosts: Vec<Host>,
    pub folders: Vec<Folder>,
    pub identities: Vec<Identity>,
    pub keys: Vec<KeyRecord>,
    /// key id -> OpenSSH private key PEM (encrypted with its passphrase when it has one).
    pub key_material: BTreeMap<Id, Secret>,
    pub known_hosts: Vec<KnownHost>,
    pub snippets: Vec<Snippet>,
    pub tunnels: Vec<Tunnel>,
    pub workspaces: Vec<Workspace>,
    /// "host:<id>" / "identity:<id>" -> saved password. Forgetting one leaves a tombstone
    /// (`forget_secret`) so sync doesn't bring it back.
    pub secrets: BTreeMap<String, Secret>,
    /// Owner (as in `secrets`) -> the server accounts its saved password was confirmed
    /// for. A saved password is only sent by itself to one of these, so editing a host's
    /// address (or a sync that does) can't make it go somewhere else. Passwords saved
    /// before this existed have no entry and are bound on their next use.
    #[serde(default)]
    pub secret_bindings: BTreeMap<String, Vec<SecretBinding>>,
    /// Per-host command history (most recent last), used for suggestions.
    pub history: BTreeMap<Id, Vec<String>>,
    /// Deleted item ids -> deletion time, so sync can propagate deletions.
    pub tombstones: BTreeMap<Id, i64>,
    pub devices: Vec<DeviceInfo>,
    /// This device's sync membership (its keys, the group key, the roster). Never
    /// serialized with the rest: the vault seals it on its own, so a backup or a sync
    /// snapshot of `VaultData` can't carry it. (v1 vaults had a `syncKey` here; it is
    /// ignored.)
    #[serde(skip)]
    pub sync: Option<crate::sync::SyncState>,
}

impl VaultData {
    /// Forgets the saved secret of `owner` ("host:<id>", "identity:<id>") and records when,
    /// so a sync doesn't bring it back from another device.
    pub fn forget_secret(&mut self, owner: &str) -> Option<Secret> {
        self.tombstones.insert(secret_tombstone_id(owner), now_ms());
        self.secrets.remove(owner)
    }
}

/// Tombstone id of a forgotten secret.
pub fn secret_tombstone_id(owner: &str) -> String {
    format!("secret:{owner}")
}

/// A saved password or private key: wiped from memory when dropped, never printed by
/// `Debug`, and stamped with the time it was set, so sync can tell a newer one from an
/// older one and from a later "forget".
///
/// JSON: `{ "b64": <base64 of the value>, "at": <ms> }`. Base64 has nothing to escape, so
/// the JSON parser hands the value over without copying it through its own scratch buffer
/// (which is never wiped). A plain string, as vaults and backups held before, reads as a
/// secret set at time 0.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secret {
    value: String,
    updated_at: i64,
}

impl Secret {
    /// A secret set now.
    pub fn new(value: impl Into<String>) -> Self {
        Secret { value: value.into(), updated_at: now_ms() }
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }

    pub fn updated_at(&self) -> i64 {
        self.updated_at
    }

    #[cfg(test)]
    pub fn at(value: &str, updated_at: i64) -> Self {
        Secret { value: value.into(), updated_at }
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.value);
    }
}

impl std::ops::Deref for Secret {
    type Target = str;
    fn deref(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Secret::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Secret::new(value)
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let enc = zeroize::Zeroizing::new(crate::crypto::b64(self.value.as_bytes()));
        let mut st = s.serialize_struct("Secret", 2)?;
        st.serialize_field("b64", enc.as_str())?;
        st.serialize_field("at", &self.updated_at)?;
        st.end()
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error, IgnoredAny, MapAccess, Visitor};

        /// The base64 field, decoded straight into the secret's own buffer.
        struct B64Value(Secret);
        impl<'de> Deserialize<'de> for B64Value {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl Visitor<'_> for V {
                    type Value = B64Value;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("base64")
                    }
                    fn visit_str<E: Error>(self, v: &str) -> Result<B64Value, E> {
                        let bytes = crate::crypto::unb64(v).map_err(|_| E::custom("invalid base64 in a secret"))?;
                        let value = String::from_utf8(bytes).map_err(|e| {
                            zeroize::Zeroize::zeroize(&mut e.into_bytes());
                            E::custom("a secret must be UTF-8")
                        })?;
                        Ok(B64Value(Secret { value, updated_at: 0 }))
                    }
                }
                d.deserialize_str(V)
            }
        }

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Secret;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a secret")
            }
            fn visit_str<E: Error>(self, v: &str) -> Result<Secret, E> {
                Ok(Secret { value: v.to_owned(), updated_at: 0 })
            }
            fn visit_string<E: Error>(self, v: String) -> Result<Secret, E> {
                Ok(Secret { value: v, updated_at: 0 })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Secret, A::Error> {
                let (mut value, mut at) = (None, 0i64);
                while let Some(k) = m.next_key::<String>()? {
                    match k.as_str() {
                        "b64" => value = Some(m.next_value::<B64Value>()?.0),
                        "at" => at = m.next_value()?,
                        _ => {
                            m.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let mut s = value.ok_or_else(|| A::Error::missing_field("b64"))?;
                s.updated_at = at;
                Ok(s)
            }
        }
        d.deserialize_any(V)
    }
}

// ----------------------------------------------------------------- settings

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalSettings {
    pub font_family: String,
    pub font_size: u32,
    pub line_height: f32,
    pub cursor_style: String,
    pub cursor_blink: bool,
    pub scrollback: u32,
    pub copy_on_select: bool,
    pub theme: String,
    pub bell: String,
    pub ligatures: bool,
    pub renderer: String,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        TerminalSettings {
            font_family: "JetBrains Mono, Cascadia Code, Fira Code, DejaVu Sans Mono, monospace".into(),
            font_size: 13,
            line_height: 1.25,
            cursor_style: "block".into(),
            cursor_blink: true,
            scrollback: 10_000,
            copy_on_select: false,
            theme: "watermelon".into(),
            bell: "visual".into(),
            ligatures: false,
            renderer: "auto".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SecuritySettings {
    /// 0 = never.
    pub auto_lock_minutes: u32,
    pub lock_on_sleep: bool,
    /// Lock when the desktop's screen locks (logind Lock, the screen saver turning on).
    pub lock_on_screen_lock: bool,
    /// "always" | "production" | "never"
    pub paste_warning: String,
    /// "ask" | "allow" | "deny"
    pub osc52_write: String,
    /// "ask" | "allow"
    pub link_open: String,
    pub pq_kex_first: bool,
    pub legacy_algorithms: bool,
    pub agent_forwarding_default: bool,
    /// Ask GitHub for a newer version every few hours and download it (src-tauri's
    /// updates.rs). The only request the app makes by itself.
    pub check_updates: bool,
    /// "ask" | "never"
    pub crash_reports: String,
    pub clear_clipboard_seconds: u32,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        SecuritySettings {
            auto_lock_minutes: 15,
            lock_on_sleep: true,
            lock_on_screen_lock: true,
            paste_warning: "always".into(),
            osc52_write: "ask".into(),
            link_open: "ask".into(),
            pq_kex_first: true,
            legacy_algorithms: false,
            agent_forwarding_default: false,
            check_updates: true,
            crash_reports: "ask".into(),
            clear_clipboard_seconds: 30,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TransferSettings {
    pub parallel_files: u32,
    pub verify_checksum: bool,
    /// "ask" | "overwrite" | "skip" | "rename" | "newer"
    pub conflict_default: String,
    /// 0 = unlimited.
    pub bandwidth_limit_kbps: u32,
    pub keep_awake: bool,
    pub exclude: Vec<String>,
    /// Downloads keep the server's execute bits. Off by default: a server must not be
    /// able to make a file on this computer run on a double-click.
    pub keep_exec: bool,
}

impl Default for TransferSettings {
    fn default() -> Self {
        TransferSettings {
            parallel_files: 4,
            verify_checksum: false,
            conflict_default: "ask".into(),
            bandwidth_limit_kbps: 0,
            keep_awake: true,
            exclude: vec![".git".into(), "node_modules".into()],
            keep_exec: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationSettings {
    pub transfer_done: bool,
    pub disconnect: bool,
    pub agent_input: bool,
    pub agent_done: bool,
    pub command_done: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        NotificationSettings { transfer_done: true, disconnect: true, agent_input: true, agent_done: true, command_done: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncWhat {
    pub hosts: bool,
    pub identities: bool,
    /// Key ids whose private material may sync.
    pub keys: Vec<Id>,
    pub snippets: bool,
    pub settings: bool,
    pub history: bool,
}

impl Default for SyncWhat {
    fn default() -> Self {
        SyncWhat { hosts: true, identities: true, keys: Vec::new(), snippets: true, settings: true, history: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncSettings {
    pub enabled: bool,
    /// "folder" for now.
    pub backend: String,
    pub folder_path: Option<String>,
    pub what: SyncWhat,
    pub last_sync: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProject {
    pub path: String,
    pub name: String,
    pub pinned: bool,
    pub last_used: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct HighlightRule {
    pub pattern: String,
    pub color: String,
    pub enabled: bool,
}

impl Default for HighlightRule {
    fn default() -> Self {
        HighlightRule { pattern: String::new(), color: "#e3b341".into(), enabled: true }
    }
}

/// Non-secret preferences, stored as plain JSON next to the vault.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Brand accent, a CSS hex color. Cardinal by default.
    pub accent: String,
    /// "dark" | "light" | "system"
    pub appearance: String,
    /// "system" (follow the OS reduce-motion setting) | "full" | "reduced"
    pub motion: String,
    /// "system" (follow the OS language) | "en" | "es". Settings files from before
    /// "system" existed say "en" and keep it.
    pub language: String,
    pub terminal: TerminalSettings,
    pub security: SecuritySettings,
    pub transfers: TransferSettings,
    pub notifications: NotificationSettings,
    pub sync: SyncSettings,
    /// action id -> accelerator, e.g. "palette" -> "Ctrl+K".
    pub keybindings: BTreeMap<String, String>,
    pub agent_projects: Vec<AgentProject>,
    pub highlight_rules: Vec<HighlightRule>,
    pub sidebar_collapsed: bool,
    pub device_id: Id,
    pub device_name: String,
    pub onboarded: bool,
}

/// The UI languages, besides "system".
pub const LANGUAGES: [&str; 2] = ["en", "es"];

impl Settings {
    /// An unknown language (a newer version's, a hand-edited file) means "system".
    pub fn normalize_language(&mut self) {
        if self.language != "system" && !LANGUAGES.contains(&self.language.as_str()) {
            self.language = "system".into();
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            accent: "#C41E3A".into(),
            appearance: "dark".into(),
            motion: "system".into(),
            language: "system".into(),
            terminal: TerminalSettings::default(),
            security: SecuritySettings::default(),
            transfers: TransferSettings::default(),
            notifications: NotificationSettings::default(),
            sync: SyncSettings { backend: "folder".into(), ..Default::default() },
            keybindings: BTreeMap::new(),
            agent_projects: Vec::new(),
            highlight_rules: vec![
                HighlightRule { pattern: r"\b(ERROR|FATAL|CRITICAL|FAIL(ED)?)\b".into(), color: "#ff7b72".into(), enabled: true },
                HighlightRule { pattern: r"\b(WARN(ING)?)\b".into(), color: "#e3b341".into(), enabled: true },
            ],
            sidebar_collapsed: false,
            device_id: String::new(),
            device_name: String::new(),
            onboarded: false,
        }
    }
}

// ----------------------------------------------------------------- runtime views

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    pub hosts: Vec<Host>,
    pub folders: Vec<Folder>,
    pub identities: Vec<Identity>,
    /// Host ids / identity ids that have a saved password.
    pub saved_passwords: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub version: String,
    pub platform: String,
    pub vault_exists: bool,
    pub unlocked: bool,
    pub device_name: String,
    pub data_dir: String,
    /// The vault has a recovery key (when it was made, ms).
    pub recovery_key_created_at: Option<i64>,
    /// That recovery key was made before vault format v2. It still works, but until it is
    /// replaced (or used), an old copy of the vault file together with the master password
    /// of that time also opens today's data: the UI suggests making a new one.
    pub recovery_legacy: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    /// The real name, exactly as the server (or the local disk) reports it. Operations use this.
    pub name: String,
    /// The escaped form to show, set only when escaping changed the name.
    pub display_name: Option<String>,
    /// "file" | "dir" | "symlink" | "other"
    pub kind: String,
    pub size: u64,
    /// Seconds since the epoch.
    pub mtime: u64,
    pub permissions: u32,
    pub perm_string: String,
    pub owner: String,
    pub group: String,
    pub link_target: Option<String>,
    /// True when the name had bidi / control characters (shown escaped).
    pub suspicious_name: bool,
    /// For symlinks: the target is a folder (so the UI can open it).
    pub target_is_dir: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DirListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionDetails {
    pub host_id: Id,
    pub server_version: String,
    pub kex: String,
    pub cipher: String,
    pub mac: String,
    pub host_key_algorithm: String,
    pub host_key_fingerprint: String,
    pub user: String,
    pub latency_ms: Option<u32>,
    pub connected_at: i64,
    pub via: Vec<String>,
}
