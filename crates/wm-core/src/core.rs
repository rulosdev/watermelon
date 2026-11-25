//! The central state: vault, settings, library CRUD. SSH, SFTP, transfers and tunnels
//! live in their own modules and reach this through `Arc<Core>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use russh::keys::PrivateKey;

use crate::error::{Error, Result, invalid};
use crate::events::{Event, EventSink};
use crate::model::*;
use crate::paths::{Paths, write_private};
use crate::prompts::Prompts;
use crate::{agents, keys, ssh, stats, terminal, transfers, tunnels, vault};

struct OpenVault {
    data: VaultData,
    unlocked: vault::Unlocked,
}

/// How long an unlocked key stays in memory (built-in agent behaviour).
const KEY_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

pub struct Core {
    pub paths: Paths,
    pub sink: Arc<dyn EventSink>,
    pub prompts: Prompts,
    settings: RwLock<Settings>,
    vault: RwLock<Option<OpenVault>>,
    pub ssh: ssh::Manager,
    pub terminals: terminal::Terminals,
    pub transfers: transfers::Engine,
    pub tunnels: tunnels::Tunnels,
    key_cache: Mutex<HashMap<Id, (Arc<PrivateKey>, Instant)>>,
    last_activity: Mutex<Instant>,
    pub(crate) stats_prev: tokio::sync::Mutex<HashMap<Id, stats::RawSample>>,
    pub(crate) agent_detector: Mutex<Option<agents::AgentDetector>>,
}

impl Core {
    pub fn new(paths: Paths, sink: Arc<dyn EventSink>) -> Result<Arc<Core>> {
        paths.ensure()?;
        let mut settings: Settings = match std::fs::read(paths.settings()) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_default(),
            Err(_) => Settings::default(),
        };
        let mut dirty = false;
        if settings.device_id.is_empty() {
            settings.device_id = new_id();
            dirty = true;
        }
        if settings.device_name.is_empty() {
            settings.device_name = default_device_name();
            dirty = true;
        }
        let core = Arc::new(Core {
            paths,
            sink,
            prompts: Prompts::default(),
            settings: RwLock::new(settings),
            vault: RwLock::new(None),
            ssh: ssh::Manager::default(),
            terminals: terminal::Terminals::default(),
            transfers: transfers::Engine::default(),
            tunnels: tunnels::Tunnels::default(),
            key_cache: Mutex::new(HashMap::new()),
            last_activity: Mutex::new(Instant::now()),
            stats_prev: tokio::sync::Mutex::new(HashMap::new()),
            agent_detector: Mutex::new(None),
        });
        if dirty {
            core.persist_settings()?;
        }
        Ok(core)
    }

    pub fn emit(&self, e: Event) {
        self.sink.emit(e);
    }

    // ------------------------------------------------------------ app & vault

    pub fn app_state(&self) -> AppState {
        let recovery_key_created_at = match self.vault.read().unwrap().as_ref() {
            Some(v) => v.unlocked.header.recovery.as_ref().map(|r| r.created_at),
            None => vault::read_header(&self.paths.vault()).ok().and_then(|h| h.recovery).map(|r| r.created_at),
        };
        AppState {
            recovery_key_created_at,
            version: crate::version().into(),
            platform: std::env::consts::OS.into(),
            vault_exists: vault::exists(&self.paths.vault()),
            unlocked: self.vault.read().unwrap().is_some(),
            device_name: self.settings.read().unwrap().device_name.clone(),
            data_dir: self.paths.data_dir.display().to_string(),
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.vault.read().unwrap().is_some()
    }

    pub fn vault_create(&self, password: &str) -> Result<()> {
        let mut data = VaultData { version: 1, ..Default::default() };
        let s = self.settings();
        data.devices.push(DeviceInfo {
            id: s.device_id.clone(),
            name: s.device_name.clone(),
            platform: std::env::consts::OS.into(),
            app_version: crate::version().into(),
            last_seen: now_ms(),
            revoked: false,
        });
        let unlocked = vault::create(&self.paths.vault(), password, &data)?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.touch();
        Ok(())
    }

    pub fn vault_unlock(&self, password: &str) -> Result<()> {
        let (data, unlocked) = vault::unlock(&self.paths.vault(), password)?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.touch();
        self.emit(Event::LibraryChanged);
        Ok(())
    }

    /// Wipes decrypted data and cached keys. Open sessions keep running.
    pub fn vault_lock(&self) {
        let had = self.vault.write().unwrap().take().is_some();
        self.key_cache.lock().unwrap().clear();
        self.prompts.cancel_all();
        if had {
            self.emit(Event::VaultLocked);
        }
    }

    pub fn vault_change_password(&self, old: &str, new: &str) -> Result<()> {
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        vault::change_password(&self.paths.vault(), &mut v.unlocked, &v.data, old, new)
    }

    pub fn vault_check_password(&self, password: &str) -> Result<()> {
        let g = self.vault.read().unwrap();
        let v = g.as_ref().ok_or(Error::Locked)?;
        vault::check_password(&v.unlocked, password)
    }

    /// Makes (or replaces) the recovery key after checking the master password. The key
    /// is returned once, for the user to write down.
    pub fn vault_recovery_create(&self, password: &str) -> Result<zeroize::Zeroizing<String>> {
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        vault::check_password(&v.unlocked, password)?;
        vault::set_recovery(&self.paths.vault(), &mut v.unlocked, &v.data, crate::crypto::KdfParams::recommended())
    }

    pub fn vault_recovery_remove(&self, password: &str) -> Result<()> {
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        vault::check_password(&v.unlocked, password)?;
        vault::remove_recovery(&self.paths.vault(), &mut v.unlocked, &v.data)
    }

    /// Forgot the master password: opens the vault with the recovery key and sets a new one.
    pub fn vault_recover(&self, recovery_key: &str, new_password: &str) -> Result<()> {
        let (data, unlocked) = vault::recover(&self.paths.vault(), recovery_key, new_password)?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.touch();
        self.emit(Event::LibraryChanged);
        Ok(())
    }

    /// Ends every session (terminals, tunnels, transfers, connections) and locks. Used when
    /// the window closes, before switching profiles and before starting over.
    pub async fn close_everything(&self) {
        self.terminals.close_all();
        self.tunnels.stop_all();
        self.transfers.cancel_all();
        self.vault_lock();
        self.ssh.close_all().await;
    }

    pub fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    /// Locks after the configured idle time. Call periodically.
    pub fn check_auto_lock(&self) {
        let minutes = self.settings.read().unwrap().security.auto_lock_minutes;
        if minutes == 0 || !self.is_unlocked() {
            return;
        }
        let idle = self.last_activity.lock().unwrap().elapsed();
        if idle >= Duration::from_secs(minutes as u64 * 60) {
            self.vault_lock();
        }
        self.key_cache.lock().unwrap().retain(|_, (_, t)| t.elapsed() < KEY_CACHE_TTL);
    }

    /// Read access to the decrypted data.
    pub fn read<R>(&self, f: impl FnOnce(&VaultData) -> R) -> Result<R> {
        let g = self.vault.read().unwrap();
        let v = g.as_ref().ok_or(Error::Locked)?;
        Ok(f(&v.data))
    }

    /// Mutates the data and saves the vault. Emits `LibraryChanged`.
    pub fn mutate<R>(&self, f: impl FnOnce(&mut VaultData) -> Result<R>) -> Result<R> {
        let r = {
            let mut g = self.vault.write().unwrap();
            let v = g.as_mut().ok_or(Error::Locked)?;
            let r = f(&mut v.data)?;
            vault::save(&self.paths.vault(), &v.unlocked, &v.data)?;
            r
        };
        self.emit(Event::LibraryChanged);
        Ok(r)
    }

    /// Like `mutate` but without the change event (history, last-used stamps).
    pub fn mutate_quiet<R>(&self, f: impl FnOnce(&mut VaultData) -> Result<R>) -> Result<R> {
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        let r = f(&mut v.data)?;
        vault::save(&self.paths.vault(), &v.unlocked, &v.data)?;
        Ok(r)
    }

    // ------------------------------------------------------------ settings

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    pub fn set_settings(&self, mut s: Settings) -> Result<Settings> {
        if !is_hex_color(&s.accent) {
            return Err(invalid("The accent must be a hex color like #C41E3A"));
        }
        {
            let cur = self.settings.read().unwrap();
            // identity of this device is not editable from the UI
            s.device_id = cur.device_id.clone();
            if s.device_name.trim().is_empty() {
                s.device_name = cur.device_name.clone();
            }
        }
        s.terminal.font_size = s.terminal.font_size.clamp(8, 32);
        s.terminal.scrollback = s.terminal.scrollback.clamp(500, 200_000);
        s.transfers.parallel_files = s.transfers.parallel_files.clamp(1, 16);
        *self.settings.write().unwrap() = s.clone();
        self.persist_settings()?;
        Ok(s)
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Result<()> {
        f(&mut self.settings.write().unwrap());
        self.persist_settings()
    }

    fn persist_settings(&self) -> Result<()> {
        let s = self.settings.read().unwrap().clone();
        write_private(&self.paths.settings(), &serde_json::to_vec_pretty(&s)?)?;
        Ok(())
    }

    // ------------------------------------------------------------ library

    pub fn library(&self) -> Result<Library> {
        self.read(|d| Library {
            hosts: d.hosts.clone(),
            folders: d.folders.clone(),
            identities: d.identities.clone(),
            saved_passwords: d.secrets.keys().cloned().collect(),
        })
    }

    pub fn host(&self, id: &str) -> Result<Host> {
        self.read(|d| d.hosts.iter().find(|h| h.id == id).cloned())?.ok_or_else(|| Error::NotFound("Host".into()))
    }

    pub fn host_save(&self, mut host: Host) -> Result<Host> {
        host.address = host.address.trim().to_string();
        host.user = host.user.trim().to_string();
        host.label = host.label.trim().to_string();
        if host.address.is_empty() {
            return Err(invalid("The address is required"));
        }
        if host.address.contains(char::is_whitespace) {
            return Err(invalid("The address can't contain spaces"));
        }
        if host.port == 0 {
            host.port = 22;
        }
        if host.label.is_empty() {
            host.label = host.address.clone();
        }
        if let Some(c) = &host.color
            && !is_hex_color(c)
        {
            host.color = None;
        }
        host.tags = host.tags.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        let now = now_ms();
        host.updated_at = now;
        self.mutate(|d| {
            if host.jump_chain.iter().any(|j| j == &host.id) {
                return Err(invalid("A host can't jump through itself"));
            }
            for j in &host.jump_chain {
                if !d.hosts.iter().any(|h| &h.id == j) {
                    return Err(invalid("A jump host no longer exists"));
                }
            }
            if let Some(f) = &host.folder_id
                && !d.folders.iter().any(|x| &x.id == f)
            {
                host.folder_id = None;
            }
            if host.id.is_empty() {
                host.id = new_id();
                host.created_at = now;
                d.hosts.push(host.clone());
            } else if let Some(h) = d.hosts.iter_mut().find(|h| h.id == host.id) {
                host.created_at = h.created_at;
                host.last_used = h.last_used;
                host.os = host.os.clone().or(h.os.clone());
                *h = host.clone();
            } else {
                host.created_at = now;
                d.hosts.push(host.clone());
            }
            Ok(host.clone())
        })
    }

    pub fn host_delete(&self, id: &str) -> Result<()> {
        let tunnel_ids: Vec<Id> = self.read(|d| d.tunnels.iter().filter(|t| t.host_id == id).map(|t| t.id.clone()).collect())?;
        for t in &tunnel_ids {
            self.tunnels.stop(t);
        }
        self.mutate(|d| {
            let now = now_ms();
            d.hosts.retain(|h| h.id != id);
            for h in d.hosts.iter_mut() {
                h.jump_chain.retain(|j| j != id);
            }
            d.tunnels.retain(|t| t.host_id != id);
            for t in tunnel_ids {
                d.tombstones.insert(t, now);
            }
            d.secrets.remove(&format!("host:{id}"));
            d.history.remove(id);
            d.tombstones.insert(id.to_string(), now);
            Ok(())
        })
    }

    pub fn host_duplicate(&self, id: &str) -> Result<Host> {
        let mut h = self.host(id)?;
        h.id = String::new();
        h.label = format!("{} copy", h.label);
        h.favorite = false;
        h.last_used = None;
        self.host_save(h)
    }

    pub fn host_touch(&self, id: &str) {
        let _ = self.mutate_quiet(|d| {
            if let Some(h) = d.hosts.iter_mut().find(|h| h.id == id) {
                h.last_used = Some(now_ms());
            }
            Ok(())
        });
    }

    pub fn host_set_os(&self, id: &str, os: &str) {
        let _ = self.mutate(|d| {
            if let Some(h) = d.hosts.iter_mut().find(|h| h.id == id)
                && h.os.as_deref() != Some(os)
            {
                h.os = Some(os.to_string());
            }
            Ok(())
        });
    }

    pub fn folder_save(&self, mut f: Folder) -> Result<Folder> {
        f.name = f.name.trim().to_string();
        if f.name.is_empty() {
            return Err(invalid("The folder needs a name"));
        }
        f.updated_at = now_ms();
        self.mutate(|d| {
            if f.id.is_empty() {
                f.id = new_id();
            }
            // refuse cycles
            let mut p = f.parent_id.clone();
            let mut guard = 0;
            while let Some(pid) = p {
                if pid == f.id || guard > 64 {
                    return Err(invalid("A folder can't be inside itself"));
                }
                p = d.folders.iter().find(|x| x.id == pid).and_then(|x| x.parent_id.clone());
                guard += 1;
            }
            match d.folders.iter_mut().find(|x| x.id == f.id) {
                Some(x) => *x = f.clone(),
                None => d.folders.push(f.clone()),
            }
            Ok(f.clone())
        })
    }

    /// Deletes a folder; its hosts and subfolders move to its parent.
    pub fn folder_delete(&self, id: &str) -> Result<()> {
        self.mutate(|d| {
            let parent = d.folders.iter().find(|f| f.id == id).and_then(|f| f.parent_id.clone());
            for h in d.hosts.iter_mut().filter(|h| h.folder_id.as_deref() == Some(id)) {
                h.folder_id = parent.clone();
                h.updated_at = now_ms();
            }
            for f in d.folders.iter_mut().filter(|f| f.parent_id.as_deref() == Some(id)) {
                f.parent_id = parent.clone();
                f.updated_at = now_ms();
            }
            d.folders.retain(|f| f.id != id);
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    pub fn identity_save(&self, mut i: Identity) -> Result<Identity> {
        i.name = i.name.trim().to_string();
        if i.name.is_empty() {
            return Err(invalid("The identity needs a name"));
        }
        i.updated_at = now_ms();
        self.mutate(|d| {
            if let Some(k) = &i.key_id
                && !d.keys.iter().any(|x| &x.id == k)
            {
                return Err(invalid("That key no longer exists"));
            }
            if i.id.is_empty() {
                i.id = new_id();
            }
            match d.identities.iter_mut().find(|x| x.id == i.id) {
                Some(x) => *x = i.clone(),
                None => d.identities.push(i.clone()),
            }
            Ok(i.clone())
        })
    }

    pub fn identity_delete(&self, id: &str) -> Result<()> {
        self.mutate(|d| {
            d.identities.retain(|i| i.id != id);
            for h in d.hosts.iter_mut().filter(|h| h.auth.identity_id.as_deref() == Some(id)) {
                h.auth.identity_id = None;
            }
            for f in d.folders.iter_mut().filter(|f| f.defaults.identity_id.as_deref() == Some(id)) {
                f.defaults.identity_id = None;
            }
            d.secrets.remove(&format!("identity:{id}"));
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    /// `owner` is "host:<id>" or "identity:<id>".
    pub fn forget_password(&self, owner: &str) -> Result<()> {
        self.mutate(|d| {
            d.secrets.remove(owner);
            Ok(())
        })
    }

    pub(crate) fn saved_password(&self, owner: &str) -> Option<String> {
        self.read(|d| d.secrets.get(owner).cloned()).ok().flatten()
    }

    pub(crate) fn save_password(&self, owner: &str, password: &str) {
        let _ = self.mutate(|d| {
            d.secrets.insert(owner.to_string(), password.to_string());
            Ok(())
        });
    }

    /// Applies folder defaults and the identity to a host.
    pub fn resolve(&self, host_id: &str) -> Result<ResolvedHost> {
        self.read(|d| resolve_in(d, host_id))?
    }

    pub fn snippets(&self) -> Result<Vec<Snippet>> {
        self.read(|d| d.snippets.clone())
    }

    pub fn snippet_save(&self, mut s: Snippet) -> Result<Snippet> {
        s.name = s.name.trim().to_string();
        if s.name.is_empty() || s.command.trim().is_empty() {
            return Err(invalid("A snippet needs a name and a command"));
        }
        s.updated_at = now_ms();
        self.mutate(|d| {
            if s.id.is_empty() {
                s.id = new_id();
            }
            match d.snippets.iter_mut().find(|x| x.id == s.id) {
                Some(x) => *x = s.clone(),
                None => d.snippets.push(s.clone()),
            }
            Ok(s.clone())
        })
    }

    pub fn snippet_delete(&self, id: &str) -> Result<()> {
        self.mutate(|d| {
            d.snippets.retain(|s| s.id != id);
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        self.read(|d| d.workspaces.clone())
    }

    pub fn workspace_save(&self, mut w: Workspace) -> Result<Workspace> {
        if w.name.trim().is_empty() {
            return Err(invalid("The workspace needs a name"));
        }
        w.updated_at = now_ms();
        self.mutate(|d| {
            if w.id.is_empty() {
                w.id = new_id();
            }
            match d.workspaces.iter_mut().find(|x| x.id == w.id) {
                Some(x) => *x = w.clone(),
                None => d.workspaces.push(w.clone()),
            }
            Ok(w.clone())
        })
    }

    pub fn workspace_delete(&self, id: &str) -> Result<()> {
        self.mutate(|d| {
            d.workspaces.retain(|w| w.id != id);
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    pub fn known_hosts(&self) -> Result<Vec<KnownHost>> {
        self.read(|d| d.known_hosts.clone())
    }

    pub fn known_host_delete(&self, host: &str, port: u16) -> Result<()> {
        self.mutate(|d| {
            d.known_hosts.retain(|k| !(k.host == host && k.port == port));
            d.tombstones.insert(crate::sync::known_host_tombstone_id(host, port), now_ms());
            Ok(())
        })
    }

    pub fn history(&self, host_id: &str) -> Result<Vec<String>> {
        self.read(|d| d.history.get(host_id).cloned().unwrap_or_default())
    }

    pub fn history_add(&self, host_id: &str, line: &str) -> Result<()> {
        let line = line.trim();
        if line.is_empty() || line.len() > 2000 {
            return Ok(());
        }
        self.mutate_quiet(|d| {
            let h = d.history.entry(host_id.to_string()).or_default();
            h.retain(|x| x != line);
            h.push(line.to_string());
            if h.len() > 1000 {
                let drop = h.len() - 1000;
                h.drain(..drop);
            }
            Ok(())
        })
    }

    // ------------------------------------------------------------ keys

    pub fn keys(&self) -> Result<Vec<KeyInfo>> {
        let agent: Vec<String> = Vec::new();
        self.read(|d| {
            d.keys
                .iter()
                .map(|k| KeyInfo {
                    label: keys::label(k),
                    randomart: keys::randomart(&k.public_key),
                    used_by_hosts: d.hosts.iter().filter(|h| h.auth.key_id.as_deref() == Some(&k.id)).map(|h| h.id.clone()).collect(),
                    used_by_identities: d.identities.iter().filter(|i| i.key_id.as_deref() == Some(&k.id)).map(|i| i.id.clone()).collect(),
                    warnings: keys::warnings(k),
                    in_agent: agent.contains(&k.fingerprint) || self.key_cache.lock().unwrap().contains_key(&k.id),
                    record: k.clone(),
                })
                .collect()
        })
    }

    pub(crate) fn key_record(&self, id: &str) -> Result<(KeyRecord, String)> {
        self.read(|d| {
            let r = d.keys.iter().find(|k| k.id == id).cloned();
            let m = d.key_material.get(id).cloned();
            r.zip(m)
        })?
        .ok_or_else(|| Error::NotFound("Key".into()))
    }

    pub fn key_add(&self, key: &PrivateKey, name: &str, passphrase: Option<&str>, source: Option<String>) -> Result<KeyRecord> {
        let pass = passphrase.filter(|p| !p.is_empty());
        let pem = keys::encode_openssh(key, pass)?;
        let mut rec = keys::record_for(key, name, pass.is_some(), source);
        if rec.name.trim().is_empty() {
            rec.name = if rec.comment.is_empty() { "key".into() } else { rec.comment.clone() };
        }
        self.mutate(|d| {
            if let Some(existing) = d.keys.iter().find(|k| k.fingerprint == rec.fingerprint) {
                return Err(invalid(format!("This key is already in the vault as “{}”", existing.name)));
            }
            d.key_material.insert(rec.id.clone(), pem.to_string());
            d.keys.push(rec.clone());
            Ok(rec.clone())
        })
    }

    pub fn key_rename(&self, id: &str, name: &str) -> Result<()> {
        self.mutate(|d| {
            let k = d.keys.iter_mut().find(|k| k.id == id).ok_or_else(|| Error::NotFound("Key".into()))?;
            k.name = name.trim().to_string();
            k.updated_at = now_ms();
            Ok(())
        })
    }

    pub fn key_delete(&self, id: &str) -> Result<()> {
        self.key_cache.lock().unwrap().remove(id);
        self.mutate(|d| {
            d.keys.retain(|k| k.id != id);
            d.key_material.remove(id);
            for h in d.hosts.iter_mut().filter(|h| h.auth.key_id.as_deref() == Some(id)) {
                h.auth.key_id = None;
            }
            for i in d.identities.iter_mut().filter(|i| i.key_id.as_deref() == Some(id)) {
                i.key_id = None;
            }
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    pub(crate) fn cached_key(&self, id: &str) -> Option<Arc<PrivateKey>> {
        let mut c = self.key_cache.lock().unwrap();
        match c.get(id) {
            Some((k, t)) if t.elapsed() < KEY_CACHE_TTL => Some(k.clone()),
            Some(_) => {
                c.remove(id);
                None
            }
            None => None,
        }
    }

    pub(crate) fn cache_key(&self, id: &str, key: Arc<PrivateKey>) {
        self.key_cache.lock().unwrap().insert(id.to_string(), (key, Instant::now()));
    }

    /// Replaces the stored material (after a passphrase change).
    pub(crate) fn key_set_material(&self, id: &str, pem: &str, has_passphrase: bool) -> Result<()> {
        self.mutate(|d| {
            let k = d.keys.iter_mut().find(|k| k.id == id).ok_or_else(|| Error::NotFound("Key".into()))?;
            k.has_passphrase = has_passphrase;
            k.updated_at = now_ms();
            d.key_material.insert(id.to_string(), pem.to_string());
            Ok(())
        })
    }

    pub fn tunnels_list(&self) -> Result<Vec<Tunnel>> {
        self.read(|d| d.tunnels.clone())
    }

    pub fn tunnel_save(&self, mut t: Tunnel) -> Result<Tunnel> {
        t.name = t.name.trim().to_string();
        if t.host_id.is_empty() {
            return Err(invalid("Pick the host the tunnel goes through"));
        }
        if t.kind != TunnelKind::Dynamic && (t.dest_host.trim().is_empty() || t.dest_port == 0) {
            return Err(invalid("The destination host and port are required"));
        }
        if t.bind_address.trim().is_empty() {
            t.bind_address = "127.0.0.1".into();
        }
        if t.name.is_empty() {
            t.name = format!("{} → {}:{}", t.bind_port, t.dest_host, t.dest_port);
        }
        t.updated_at = now_ms();
        self.mutate(|d| {
            if !d.hosts.iter().any(|h| h.id == t.host_id) {
                return Err(invalid("That host no longer exists"));
            }
            if t.id.is_empty() {
                t.id = new_id();
            }
            match d.tunnels.iter_mut().find(|x| x.id == t.id) {
                Some(x) => *x = t.clone(),
                None => d.tunnels.push(t.clone()),
            }
            Ok(t.clone())
        })
    }

    pub fn tunnel_delete(&self, id: &str) -> Result<()> {
        self.tunnels.stop(id);
        self.mutate(|d| {
            d.tunnels.retain(|t| t.id != id);
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedHost {
    pub host: Host,
    pub user: String,
    pub key_id: Option<Id>,
    pub use_agent: bool,
    pub use_password: bool,
    pub use_keyboard_interactive: bool,
    /// Where a saved password lives: "host:<id>" or "identity:<id>".
    pub secret_owner: String,
    pub jump_chain: Vec<Id>,
    pub environment: Environment,
}

pub fn resolve_in(d: &VaultData, host_id: &str) -> Result<ResolvedHost> {
    let host = d.hosts.iter().find(|h| h.id == host_id).cloned().ok_or_else(|| Error::NotFound("Host".into()))?;
    // folder chain, nearest first
    let mut chain = Vec::new();
    let mut cur = host.folder_id.clone();
    while let Some(fid) = cur {
        if chain.len() > 32 {
            break;
        }
        match d.folders.iter().find(|f| f.id == fid) {
            Some(f) => {
                chain.push(f.clone());
                cur = f.parent_id.clone();
            }
            None => break,
        }
    }
    let inherit = |pick: &dyn Fn(&Folder) -> Option<String>| chain.iter().find_map(pick);
    let identity_id = host.auth.identity_id.clone().or_else(|| chain.iter().find_map(|f| f.defaults.identity_id.clone()));
    let identity = identity_id.as_ref().and_then(|i| d.identities.iter().find(|x| &x.id == i)).cloned();
    let mut user = host.user.clone();
    if user.is_empty() {
        user = identity.as_ref().and_then(|i| i.user.clone()).unwrap_or_default();
    }
    if user.is_empty() {
        user = inherit(&|f| f.defaults.user.clone()).unwrap_or_default();
    }
    if user.is_empty() {
        user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "root".into());
    }
    let jump_chain = if host.jump_chain.is_empty() { chain.iter().find_map(|f| f.defaults.jump_chain.clone()).unwrap_or_default() } else { host.jump_chain.clone() };
    let environment =
        if host.environment == Environment::None { chain.iter().find_map(|f| f.defaults.environment).unwrap_or(Environment::None) } else { host.environment };
    let (key_id, use_agent, use_password, secret_owner) = match &identity {
        Some(i) => (i.key_id.clone(), i.use_agent, i.use_password, format!("identity:{}", i.id)),
        None => (host.auth.key_id.clone(), host.auth.use_agent, host.auth.use_password, format!("host:{}", host.id)),
    };
    Ok(ResolvedHost {
        user,
        key_id,
        use_agent,
        use_password,
        use_keyboard_interactive: host.auth.use_keyboard_interactive,
        secret_owner,
        jump_chain: jump_chain.into_iter().filter(|j| j != &host.id).collect(),
        environment,
        host,
    })
}

pub fn is_hex_color(s: &str) -> bool {
    let s = s.trim();
    (s.len() == 7 || s.len() == 4) && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn default_device_name() -> String {
    let host = std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    host.or_else(|| std::env::var("HOSTNAME").ok()).unwrap_or_else(|| "This computer".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> VaultData {
        let mut d = VaultData::default();
        d.folders.push(Folder {
            id: "f1".into(),
            name: "Prod".into(),
            defaults: FolderDefaults { user: Some("deploy".into()), environment: Some(Environment::Production), jump_chain: Some(vec!["j".into()]), ..Default::default() },
            ..Default::default()
        });
        d.folders.push(Folder { id: "f2".into(), name: "API".into(), parent_id: Some("f1".into()), ..Default::default() });
        d.hosts.push(Host { id: "j".into(), address: "bastion".into(), ..Default::default() });
        d.hosts.push(Host { id: "h".into(), address: "10.0.0.1".into(), folder_id: Some("f2".into()), ..Default::default() });
        d
    }

    #[test]
    fn folder_defaults_are_inherited() {
        let r = resolve_in(&data(), "h").unwrap();
        assert_eq!(r.user, "deploy");
        assert_eq!(r.environment, Environment::Production);
        assert_eq!(r.jump_chain, vec!["j".to_string()]);
        assert_eq!(r.secret_owner, "host:h");
    }

    #[test]
    fn host_values_win_and_identity_applies() {
        let mut d = data();
        d.identities.push(Identity { id: "i".into(), name: "ops".into(), user: Some("ops".into()), key_id: Some("k".into()), ..Default::default() });
        let h = d.hosts.iter_mut().find(|h| h.id == "h").unwrap();
        h.auth.identity_id = Some("i".into());
        h.environment = Environment::Staging;
        let r = resolve_in(&d, "h").unwrap();
        assert_eq!(r.user, "ops");
        assert_eq!(r.key_id.as_deref(), Some("k"));
        assert_eq!(r.environment, Environment::Staging);
        assert_eq!(r.secret_owner, "identity:i");
    }

    #[test]
    fn hex_colors() {
        assert!(is_hex_color("#C41E3A"));
        assert!(is_hex_color("#fff"));
        assert!(!is_hex_color("red"));
        assert!(!is_hex_color("#12345g"));
    }
}
