//! The central state: vault, settings, library CRUD. SSH, SFTP, transfers and tunnels
//! live in their own modules and reach this through `Arc<Core>`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use russh::keys::PrivateKey;
use zeroize::Zeroizing;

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
/// How long deleted hosts can be brought back (`hosts_restore`).
const UNDO_TTL: Duration = Duration::from_secs(2 * 60);
/// Command history is saved at most this long after it changed.
const HISTORY_FLUSH_DELAY: Duration = Duration::from_secs(2);

/// (owner id, value before, value after) of a jump chain a delete edited.
type ChainEdit<T> = (Id, T, T);

/// Everything a bulk host delete removed, kept in memory (never sent to the UI) so the
/// delete can be undone for a short while.
struct DeletedBatch {
    at: Instant,
    hosts: Vec<Host>,
    tunnels: Vec<Tunnel>,
    /// Hosts whose jump chain lost entries: (host id, chain before, chain after).
    jump_refs: Vec<ChainEdit<Vec<Id>>>,
    /// The same for folder defaults.
    folder_jump_refs: Vec<ChainEdit<Option<Vec<Id>>>>,
    secrets: Vec<(String, Secret)>,
    history: Vec<(Id, Vec<String>)>,
}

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
    /// Held while a sync runs (one at a time).
    pub(crate) sync_lock: Mutex<()>,
    /// Recently deleted hosts by undo token.
    deleted: Mutex<HashMap<String, DeletedBatch>>,
    /// History changed in memory and isn't saved yet.
    history_dirty: AtomicBool,
    history_flush_scheduled: AtomicBool,
    /// The profile's write lock, once this process holds it (`Some(None)`: the file system
    /// can't lock, so writes go ahead without it).
    writer: Mutex<Option<Option<std::fs::File>>>,
    /// The vault conversation open in the secure window, and the setup grace period
    /// (see `vault_flows`).
    pub(crate) vault_flow: crate::vault_flows::FlowState,
}

impl Core {
    pub fn new(paths: Paths, sink: Arc<dyn EventSink>) -> Result<Arc<Core>> {
        paths.ensure()?;
        let mut settings: Settings = match std::fs::read(paths.settings()) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_default(),
            Err(_) => Settings::default(),
        };
        settings.normalize_language();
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
            sync_lock: Mutex::new(()),
            deleted: Mutex::new(HashMap::new()),
            history_dirty: AtomicBool::new(false),
            history_flush_scheduled: AtomicBool::new(false),
            writer: Mutex::new(None),
            vault_flow: Default::default(),
        });
        if core.ensure_writer().is_ok() && dirty {
            core.persist_settings()?;
        }
        Ok(core)
    }

    /// Only one process writes a profile's vault and settings (a backstop next to the
    /// single-instance check). The lock is taken on the first write and kept.
    fn ensure_writer(&self) -> Result<()> {
        let mut g = self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.is_some() {
            return Ok(());
        }
        match crate::paths::try_lock_exclusive(&self.paths.lock_file()) {
            Ok(f) => {
                *g = Some(Some(f));
                Ok(())
            }
            // Only this means another instance.
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                Err(Error::Other("Another Watermelon is using this profile, so changes can't be saved here. Close it and try again.".into()))
            }
            // No locking on this file system (ENOLCK, EOPNOTSUPP…): it's only a backstop.
            Err(e) => {
                log::warn!("can't lock {}: {e}; saving without the single-writer lock", self.paths.lock_file().display());
                *g = Some(None);
                Ok(())
            }
        }
    }

    pub fn emit(&self, e: Event) {
        self.sink.emit(e);
    }

    // ------------------------------------------------------------ app & vault

    pub fn app_state(&self) -> AppState {
        let (recovery_key_created_at, recovery_legacy) = match self.vault.read().unwrap().as_ref() {
            Some(v) => (v.unlocked.header.recovery.as_ref().map(|r| r.created_at), v.unlocked.header.recovery_legacy()),
            None => match vault::read_header(&self.paths.vault()) {
                Ok(h) => (h.recovery.as_ref().map(|r| r.created_at), h.recovery_legacy()),
                Err(_) => (None, false),
            },
        };
        AppState {
            recovery_key_created_at,
            recovery_legacy,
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
        self.ensure_writer()?;
        let mut data = VaultData { version: 1, ..Default::default() };
        let s = self.settings();
        data.devices.push(DeviceInfo {
            id: s.device_id.clone(),
            name: s.device_name.clone(),
            platform: std::env::consts::OS.into(),
            app_version: crate::version().into(),
            last_seen: now_ms(),
            ..Default::default()
        });
        let unlocked = vault::create(&self.paths.vault(), password, &data)?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.touch();
        Ok(())
    }

    pub fn vault_unlock(&self, password: &str) -> Result<()> {
        // An old-format vault is upgraded only by the process that may write the profile.
        let can_write = self.ensure_writer().is_ok();
        let (data, unlocked) = vault::unlock_with(&self.paths.vault(), password, can_write)?;
        if let Some(why) = unlocked.upgrade_problem() {
            self.emit(Event::Notify {
                title: "Vault not upgraded yet".into(),
                body: why.to_string(),
                kind: "warning".into(),
                tr: crate::texts::Texts::new().with("title", "core.vault.notUpgraded.title", &[]),
            });
        }
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.bind_unbound_passwords();
        self.touch();
        self.emit(Event::LibraryChanged);
        Ok(())
    }

    /// Fast-KDF vault for unit tests.
    #[cfg(test)]
    pub(crate) fn vault_create_fast_for_tests(&self, password: &str) -> Result<()> {
        self.ensure_writer()?;
        let data = VaultData { version: 1, ..Default::default() };
        let unlocked = vault::create_with(&self.paths.vault(), password, &data, crate::crypto::KdfParams::fast())?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        Ok(())
    }

    /// Wipes decrypted data, cached keys and the undo store. Open sessions keep running.
    pub fn vault_lock(&self) {
        let had = {
            let mut g = self.vault.write().unwrap();
            // History kept in memory is saved first.
            if self.history_dirty.swap(false, Ordering::SeqCst)
                && let Some(v) = g.as_ref()
                && let Err(e) = self.ensure_writer().and_then(|_| vault::save(&self.paths.vault(), &v.unlocked, &v.data))
            {
                log::warn!("could not save the command history: {e}");
            }
            g.take().is_some()
        };
        self.key_cache.lock().unwrap().clear();
        // Agent use allowed "for 10 minutes" ends with the lock, like unlocked keys.
        self.ssh.revoke_agent_grants();
        self.deleted.lock().unwrap().clear();
        self.vault_flow.end_setup();
        self.prompts.cancel_all(self.sink.as_ref());
        // Server files copied for other apps go too, except those still being edited; any
        // unsaved edits are kept aside (profile switches and starting over lock first).
        crate::ops::clean_open_copies(self);
        if had {
            self.emit(Event::VaultLocked);
        }
    }

    pub fn vault_change_password(&self, old: &str, new: &str) -> Result<()> {
        self.ensure_writer()?;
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
        self.vault_check_password(password)?;
        self.vault_recovery_make()
    }

    /// Makes (or replaces) the recovery key without asking: the caller made sure it is the
    /// user (`vault_flows`: the master password, or setup right after creating the vault).
    pub(crate) fn vault_recovery_make(&self) -> Result<zeroize::Zeroizing<String>> {
        let prepared = self.vault_recovery_prepare()?;
        let shown = prepared.display();
        self.vault_recovery_commit(prepared)?;
        Ok(shown)
    }

    /// Step one of a new recovery key: makes it (Argon2id, so call it off the async
    /// workers) and changes nothing. Show `display()` to the user, then commit: until then
    /// the current recovery key, if any, keeps working. Same trust rule as
    /// `vault_recovery_make`: the caller made sure it is the user.
    pub fn vault_recovery_prepare(&self) -> Result<vault::PreparedRecovery> {
        // Before the key is made and shown: a session that couldn't commit it (still the
        // old format, or opened without the writer lock) says so now, not after "I saved it".
        self.vault_check_current()?;
        vault::recovery_prepare(crate::crypto::KdfParams::recommended())
    }

    /// Fails unless this session can make changes that need vault format v2 and a save
    /// (sync membership, a new recovery key): see `vault::Unlocked::check_current`.
    pub fn vault_check_current(&self) -> Result<()> {
        let g = self.vault.read().unwrap();
        g.as_ref().ok_or(Error::Locked)?.unlocked.check_current()
    }

    /// Step two: puts a prepared recovery key in effect, replacing the current one, and
    /// rotates the data key.
    pub fn vault_recovery_commit(&self, prepared: vault::PreparedRecovery) -> Result<()> {
        self.ensure_writer()?;
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        vault::recovery_commit(&self.paths.vault(), &mut v.unlocked, &v.data, prepared)
    }

    pub fn vault_recovery_remove(&self, password: &str) -> Result<()> {
        self.vault_check_password(password)?;
        self.vault_recovery_drop()
    }

    /// Removes the recovery key without asking (see `vault_recovery_make`).
    pub(crate) fn vault_recovery_drop(&self) -> Result<()> {
        self.ensure_writer()?;
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        vault::remove_recovery(&self.paths.vault(), &mut v.unlocked, &v.data)
    }

    /// Forgot the master password: opens the vault with the recovery key and sets a new one.
    pub fn vault_recover(&self, recovery_key: &str, new_password: &str) -> Result<()> {
        self.ensure_writer()?;
        let (data, unlocked) = vault::recover(&self.paths.vault(), recovery_key, new_password)?;
        *self.vault.write().unwrap() = Some(OpenVault { data, unlocked });
        self.bind_unbound_passwords();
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
        self.transfers.release_inhibitor();
        self.vault_lock();
        self.ssh.close_all().await;
    }

    pub fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    /// Locks after the configured idle time. Call periodically.
    pub fn check_auto_lock(&self) {
        // Unlocked keys and undo data expire whatever the auto-lock setting is.
        self.key_cache.lock().unwrap().retain(|_, (_, t)| t.elapsed() < KEY_CACHE_TTL);
        self.deleted.lock().unwrap().retain(|_, b| b.at.elapsed() < UNDO_TTL);
        let minutes = self.settings.read().unwrap().security.auto_lock_minutes;
        if minutes == 0 || !self.is_unlocked() {
            return;
        }
        // Not in the middle of a vault question or a shown recovery key: locking would
        // close its window under the user's hands. Its idle time starts over afterwards.
        if self.prompts.vault_prompt_open() {
            self.touch();
            return;
        }
        let idle = self.last_activity.lock().unwrap().elapsed();
        if idle >= Duration::from_secs(minutes as u64 * 60) {
            self.vault_lock();
        }
    }

    /// Read access to the decrypted data.
    pub fn read<R>(&self, f: impl FnOnce(&VaultData) -> R) -> Result<R> {
        let g = self.vault.read().unwrap();
        let v = g.as_ref().ok_or(Error::Locked)?;
        Ok(f(&v.data))
    }

    /// Mutates the data and saves the vault. Emits `LibraryChanged`.
    pub fn mutate<R>(&self, f: impl FnOnce(&mut VaultData) -> Result<R>) -> Result<R> {
        self.ensure_writer()?;
        let r = {
            let mut g = self.vault.write().unwrap();
            let v = g.as_mut().ok_or(Error::Locked)?;
            let r = f(&mut v.data)?;
            vault::save(&self.paths.vault(), &v.unlocked, &v.data)?;
            self.history_dirty.store(false, Ordering::SeqCst);
            r
        };
        self.emit(Event::LibraryChanged);
        Ok(r)
    }

    /// Like `mutate` but without the change event (history, last-used stamps).
    pub fn mutate_quiet<R>(&self, f: impl FnOnce(&mut VaultData) -> Result<R>) -> Result<R> {
        self.ensure_writer()?;
        let mut g = self.vault.write().unwrap();
        let v = g.as_mut().ok_or(Error::Locked)?;
        let r = f(&mut v.data)?;
        vault::save(&self.paths.vault(), &v.unlocked, &v.data)?;
        self.history_dirty.store(false, Ordering::SeqCst);
        Ok(r)
    }

    /// Saves history that only changed in memory (`history_add`).
    pub fn flush_history(&self) {
        // A read lock is enough: `history_add` changes history under the write lock.
        let g = self.vault.read().unwrap();
        if let Some(v) = g.as_ref()
            && self.history_dirty.load(Ordering::SeqCst)
        {
            match self.ensure_writer().and_then(|_| vault::save(&self.paths.vault(), &v.unlocked, &v.data)) {
                Ok(()) => self.history_dirty.store(false, Ordering::SeqCst),
                Err(e) => log::warn!("could not save the command history: {e}"),
            }
        }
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
        s.normalize_language();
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
        self.ensure_writer()?;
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

    pub fn host_save(&self, host: Host) -> Result<Host> {
        self.hosts_save_many(vec![host])?.pop().ok_or_else(|| Error::Other("nothing saved".into()))
    }

    /// Saves several hosts with one vault write and one change event. Either all of them
    /// are saved or none (the first invalid one is reported).
    pub fn hosts_save_many(&self, hosts: Vec<Host>) -> Result<Vec<Host>> {
        if hosts.is_empty() {
            return Ok(Vec::new());
        }
        let now = now_ms();
        let forward_default = self.settings.read().unwrap().security.agent_forwarding_default;
        let prepared = hosts.into_iter().map(|h| normalize_host(h, now)).collect::<Result<Vec<_>>>()?;
        self.mutate(|d| {
            let backup = d.hosts.clone();
            let res = apply_hosts(d, prepared, now, forward_default);
            if res.is_err() {
                d.hosts = backup;
            }
            res
        })
    }

    pub fn host_delete(&self, id: &str) -> Result<()> {
        let ids: HashSet<Id> = [id.to_string()].into();
        self.stop_tunnels_of(&ids)?;
        self.mutate(|d| {
            delete_hosts_in(d, &ids, now_ms());
            Ok(())
        })
    }

    /// Deletes hosts like `host_delete` in one vault write. What was removed (hosts, their
    /// tunnels, jump-chain references, saved passwords, history) stays in memory for
    /// two minutes; the returned token brings it back with `hosts_restore`.
    pub fn hosts_delete_many(&self, ids: &[Id]) -> Result<String> {
        let ids: HashSet<Id> = ids.iter().cloned().collect();
        self.stop_tunnels_of(&ids)?;
        let batch = self.mutate(|d| Ok(delete_hosts_in(d, &ids, now_ms())))?;
        let token = new_id();
        {
            let mut g = self.deleted.lock().unwrap();
            g.retain(|_, b| b.at.elapsed() < UNDO_TTL);
            g.insert(token.clone(), batch);
        }
        // Locking right between the delete and the insert must still wipe the batch (it
        // holds saved passwords): `vault_lock` empties the store after closing the vault,
        // so either it already ran (seen here) or it runs after the insert.
        if !self.is_unlocked() {
            self.deleted.lock().unwrap().remove(&token);
        }
        Ok(token)
    }

    /// Undoes `hosts_delete_many`. Returns how many hosts came back.
    pub fn hosts_restore(&self, token: &str) -> Result<u32> {
        let batch = {
            let mut g = self.deleted.lock().unwrap();
            g.retain(|_, b| b.at.elapsed() < UNDO_TTL);
            g.remove(token)
        }
        .ok_or_else(|| Error::NotFound("Deleted hosts".into()))?;
        self.mutate(|d| Ok(restore_hosts_in(d, batch, now_ms())))
    }

    fn stop_tunnels_of(&self, hosts: &HashSet<Id>) -> Result<()> {
        let tunnel_ids: Vec<Id> = self.read(|d| d.tunnels.iter().filter(|t| hosts.contains(&t.host_id)).map(|t| t.id.clone()).collect())?;
        for t in &tunnel_ids {
            self.tunnels.stop(t);
        }
        Ok(())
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
        // The server reports it, so it is reduced to a short token first.
        let Some(os) = crate::validate::os_id(os) else { return };
        let os = os.as_str();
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
        // Includes the default color, which is bound into inline styles.
        crate::validate::folder(&mut f)?;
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
            let backup = d.folders.clone();
            let loops_before = jump_loops(d);
            match d.folders.iter_mut().find(|x| x.id == f.id) {
                Some(x) => *x = f.clone(),
                None => d.folders.push(f.clone()),
            }
            // Default jump hosts apply to every host inside: they must not loop either.
            if let Some(err) = new_jump_loop_error(d, &loops_before) {
                d.folders = backup;
                return Err(err);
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
        crate::validate::identity(&mut i)?;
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
            let now = now_ms();
            d.identities.retain(|i| i.id != id);
            // Edited records get a new stamp so the edit wins when synced.
            for h in d.hosts.iter_mut().filter(|h| h.auth.identity_id.as_deref() == Some(id)) {
                h.auth.identity_id = None;
                h.updated_at = now;
            }
            for f in d.folders.iter_mut().filter(|f| f.defaults.identity_id.as_deref() == Some(id)) {
                f.defaults.identity_id = None;
                f.updated_at = now;
            }
            d.secrets.remove(&format!("identity:{id}"));
            d.secret_bindings.remove(&format!("identity:{id}"));
            d.tombstones.insert(id.to_string(), now_ms());
            Ok(())
        })
    }

    /// `owner` is "host:<id>" or "identity:<id>".
    pub fn forget_password(&self, owner: &str) -> Result<()> {
        self.mutate(|d| {
            d.forget_secret(owner);
            d.secret_bindings.remove(owner);
            Ok(())
        })
    }

    /// The saved password of `owner`, and whether it was confirmed for `target`.
    pub(crate) fn saved_password(&self, owner: &str, target: &SecretBinding) -> Option<(Zeroizing<String>, SecretUse)> {
        self.read(|d| {
            let pw = d.secrets.get(owner)?.as_str();
            let use_ = match d.secret_bindings.get(owner) {
                None => SecretUse::Unbound,
                Some(list) if list.contains(target) => SecretUse::Bound,
                Some(list) => SecretUse::Elsewhere(list.clone()),
            };
            Some((Zeroizing::new(pw.to_owned()), use_))
        })
        .ok()
        .flatten()
    }

    /// Saves a password the user typed for `target` (and asked to remember) and binds it
    /// there. A host's password belongs to one server account, so `target` replaces where
    /// it was bound before; an identity's password is shared by its hosts, so an unchanged
    /// one gains `target` and a new one starts over with it.
    pub(crate) fn save_password(&self, owner: &str, password: &str, target: &SecretBinding) {
        let _ = self.mutate(|d| {
            let unchanged = d.secrets.get(owner).is_some_and(|old| old.as_str() == password);
            d.secrets.insert(owner.to_string(), password.to_string().into());
            bind_secret(d, owner, target, unchanged && owner.starts_with("identity:"));
            Ok(())
        });
    }

    /// Binds every saved password that has no binding yet to where its owner logs in now:
    /// a host's to that host's account, an identity's to the accounts of all the hosts that
    /// use it. Runs on unlock, so the passwords saved before bindings existed are all bound
    /// at the first unlock after the upgrade, before an edit or a sync can point a host
    /// elsewhere. One no host logs in with stays unbound, and is bound on first use.
    pub(crate) fn bind_unbound_passwords(&self) {
        let todo = self.read(unbound_targets).unwrap_or_default();
        if todo.is_empty() {
            return;
        }
        if let Err(e) = self.mutate_quiet(|d| {
            for (owner, targets) in todo {
                if d.secrets.contains_key(&owner) && !d.secret_bindings.contains_key(&owner) {
                    d.secret_bindings.insert(owner, targets);
                }
            }
            Ok(())
        }) {
            log::warn!("could not bind the saved passwords: {e}");
        }
    }

    /// Binds a password saved before bindings existed to the account it just worked for
    /// (bind on first use, when `bind_unbound_passwords` found no host for it; see
    /// `VaultData::secret_bindings`).
    pub(crate) fn bind_password(&self, owner: &str, target: &SecretBinding) {
        let _ = self.mutate_quiet(|d| {
            if d.secrets.contains_key(owner) && !d.secret_bindings.contains_key(owner) {
                bind_secret(d, owner, target, true);
            }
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
        crate::validate::snippet(&mut s)?;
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

    /// Records a command. Kept in memory and saved within a couple of seconds (or with the
    /// next vault write, or when locking), so pressing Enter doesn't re-encrypt the vault.
    pub fn history_add(self: &Arc<Self>, host_id: &str, line: &str) -> Result<()> {
        let line = line.trim();
        if line.is_empty() || line.len() > 2000 {
            return Ok(());
        }
        {
            let mut g = self.vault.write().unwrap();
            let v = g.as_mut().ok_or(Error::Locked)?;
            let h = v.data.history.entry(host_id.to_string()).or_default();
            h.retain(|x| x != line);
            h.push(line.to_string());
            if h.len() > 1000 {
                let drop = h.len() - 1000;
                h.drain(..drop);
            }
            self.history_dirty.store(true, Ordering::SeqCst);
        }
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                if !self.history_flush_scheduled.swap(true, Ordering::SeqCst) {
                    let core = self.clone();
                    rt.spawn(async move {
                        tokio::time::sleep(HISTORY_FLUSH_DELAY).await;
                        core.history_flush_scheduled.store(false, Ordering::SeqCst);
                        // encryption and fsync: not on an async worker
                        let _ = tokio::task::spawn_blocking(move || core.flush_history()).await;
                    });
                }
            }
            Err(_) => self.flush_history(),
        }
        Ok(())
    }

    pub fn history_clear(&self, host_id: &str) -> Result<()> {
        self.mutate_quiet(|d| {
            d.history.remove(host_id);
            Ok(())
        })
    }

    pub fn history_remove(&self, host_id: &str, line: &str) -> Result<()> {
        self.mutate_quiet(|d| {
            if let Some(h) = d.history.get_mut(host_id) {
                h.retain(|x| x != line && x != line.trim());
                if h.is_empty() {
                    d.history.remove(host_id);
                }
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
                    in_agent: agent.contains(&k.fingerprint) || self.key_cache.lock().unwrap().get(&k.id).is_some_and(|(_, t)| t.elapsed() < KEY_CACHE_TTL),
                    record: k.clone(),
                })
                .collect()
        })
    }

    pub(crate) fn key_record(&self, id: &str) -> Result<(KeyRecord, String)> {
        self.read(|d| {
            let r = d.keys.iter().find(|k| k.id == id).cloned();
            let m = d.key_material.get(id).map(|m| m.as_str().to_owned());
            r.zip(m)
        })?
        .ok_or_else(|| Error::NotFound("Key".into()))
    }

    pub fn key_add(&self, key: &PrivateKey, name: &str, passphrase: Option<&str>, source: Option<String>) -> Result<KeyRecord> {
        // Every new key comes through here (generated or imported): RSA sizes are bounded.
        keys::check_import_size(key.public_key().key_data())?;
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
            d.key_material.insert(rec.id.clone(), pem.to_string().into());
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
            let now = now_ms();
            d.keys.retain(|k| k.id != id);
            d.key_material.remove(id);
            // Edited records get a new stamp so the edit wins when synced.
            for h in d.hosts.iter_mut().filter(|h| h.auth.key_id.as_deref() == Some(id)) {
                h.auth.key_id = None;
                h.updated_at = now;
            }
            for i in d.identities.iter_mut().filter(|i| i.key_id.as_deref() == Some(id)) {
                i.key_id = None;
                i.updated_at = now;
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
            d.key_material.insert(id.to_string(), pem.into());
            Ok(())
        })
    }

    pub fn tunnels_list(&self) -> Result<Vec<Tunnel>> {
        self.read(|d| d.tunnels.clone())
    }

    pub fn tunnel_save(&self, mut t: Tunnel) -> Result<Tunnel> {
        crate::validate::tunnel(&mut t)?;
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
    /// Saved passwords and unlocked (cached) keys may be used. Off for a connection test
    /// of settings that differ from the saved record: those may point anywhere.
    pub use_saved_secrets: bool,
}

impl ResolvedHost {
    /// The server account this login goes to, as saved passwords are bound to it.
    pub fn secret_target(&self) -> SecretBinding {
        SecretBinding { address: self.host.address.trim().to_ascii_lowercase(), port: self.host.port, user: self.user.clone() }
    }
}

/// What the binding of a saved password says about the account it is about to go to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SecretUse {
    /// It was confirmed for this account.
    Bound,
    /// It was saved before bindings existed: it gets bound to the first account it works for.
    Unbound,
    /// It was confirmed for other accounts only.
    Elsewhere(Vec<SecretBinding>),
}

/// Most server accounts one saved password is bound to (an identity's, shared by hosts).
const MAX_SECRET_BINDINGS: usize = 64;

/// For each saved password without a binding, the accounts its owner logs in to now.
fn unbound_targets(d: &VaultData) -> Vec<(String, Vec<SecretBinding>)> {
    let pending: HashSet<&str> = d.secrets.keys().filter(|k| !d.secret_bindings.contains_key(*k)).map(String::as_str).collect();
    if pending.is_empty() {
        return Vec::new();
    }
    let mut out: std::collections::BTreeMap<String, Vec<SecretBinding>> = std::collections::BTreeMap::new();
    for h in &d.hosts {
        let Ok(r) = resolve_in(d, &h.id) else { continue };
        if pending.contains(r.secret_owner.as_str()) {
            let target = r.secret_target();
            let list = out.entry(r.secret_owner).or_default();
            if !list.contains(&target) && list.len() < MAX_SECRET_BINDINGS {
                list.push(target);
            }
        }
    }
    out.into_iter().collect()
}

/// Records that `owner`'s saved password may go to `target`. `keep` keeps the accounts it
/// was already bound to; otherwise `target` replaces them.
fn bind_secret(d: &mut VaultData, owner: &str, target: &SecretBinding, keep: bool) {
    let list = d.secret_bindings.entry(owner.to_string()).or_default();
    if !keep {
        list.clear();
    }
    if !list.contains(target) {
        list.push(target.clone());
    }
    if list.len() > MAX_SECRET_BINDINGS {
        let extra = list.len() - MAX_SECRET_BINDINGS;
        list.drain(..extra);
    }
    // Bindings of passwords that are gone (forgotten, or deleted with their host).
    d.secret_bindings.retain(|k, _| d.secrets.contains_key(k));
}

pub fn resolve_in(d: &VaultData, host_id: &str) -> Result<ResolvedHost> {
    let host = d.hosts.iter().find(|h| h.id == host_id).cloned().ok_or_else(|| Error::NotFound("Host".into()))?;
    resolve_host_in(d, host)
}

/// Like `resolve_in`, for a host record that may not be saved (a connection test).
pub fn resolve_host_in(d: &VaultData, mut host: Host) -> Result<ResolvedHost> {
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
    // 22 is the default, so a folder's port applies to hosts that didn't pick another one.
    if host.port == 22
        && let Some(p) = chain.iter().find_map(|f| f.defaults.port).filter(|p| *p != 0)
    {
        host.port = p;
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
    let jump_chain = effective_jump_chain(&host, |id| d.folders.iter().find(|f| f.id == id));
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
        jump_chain,
        environment,
        use_saved_secrets: true,
        host,
    })
}

/// Trims and checks one host before saving (everything that doesn't need the vault).
fn normalize_host(mut host: Host, now: i64) -> Result<Host> {
    crate::validate::host(&mut host)?;
    host.updated_at = now;
    Ok(host)
}

/// Inserts or updates hosts in `d`. On error `d.hosts` may be partly changed: the caller
/// restores it.
fn apply_hosts(d: &mut VaultData, hosts: Vec<Host>, now: i64, forward_default: bool) -> Result<Vec<Host>> {
    // A loop saved before loops were checked (or brought by a sync) must not block
    // unrelated edits (connecting through it fails cleanly anyway), but a new loop is
    // always refused, whatever loops already exist.
    let loops_before = jump_loops(d);
    let mut out = Vec::with_capacity(hosts.len());
    for mut host in hosts {
        if !host.id.is_empty() && host.jump_chain.iter().any(|j| j == &host.id) {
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
            host.agent_forwarding |= forward_default;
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
        out.push(host);
    }
    if let Some(err) = new_jump_loop_error(d, &loops_before) {
        return Err(err);
    }
    Ok(out)
}

/// A loop in the jump hosts (folder defaults included), as host ids: A, B, A.
pub fn jump_loop(d: &VaultData) -> Option<Vec<Id>> {
    jump_loops(d).into_iter().next().map(|mut c| {
        c.push(c[0].clone());
        c
    })
}

/// Every loop in the jump hosts (folder defaults included), each as its host ids in jump
/// order, starting with the smallest id (so the same loop compares equal however it was
/// found). Only the first hop of a chain connects recursively (the later hops are reached
/// through it), so that is what can loop. Linear in the number of hosts.
pub fn jump_loops(d: &VaultData) -> Vec<Vec<Id>> {
    // By id, so this stays linear: resolving each host on its own scans the host and folder
    // lists, which is quadratic on a big library (and this runs inside a vault write).
    let folders = folder_index(d);
    let mut first: HashMap<&str, Id> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for h in &d.hosts {
        // Like `resolve_in`, a repeated id stands for its first record.
        if seen.insert(h.id.as_str())
            && let Some(hop) = effective_jump_chain(h, |id| folders.get(id).copied()).into_iter().next()
        {
            first.insert(h.id.as_str(), hop);
        }
    }
    let mut done: HashSet<&str> = HashSet::new();
    let mut loops = Vec::new();
    for h in &d.hosts {
        let mut path: Vec<&str> = Vec::new();
        let mut on_path: HashMap<&str, usize> = HashMap::new();
        let mut cur = h.id.as_str();
        while !done.contains(cur) {
            if let Some(&i) = on_path.get(cur) {
                let mut cycle: Vec<Id> = path[i..].iter().map(|s| s.to_string()).collect();
                let start = cycle.iter().enumerate().min_by(|a, b| a.1.cmp(b.1)).map_or(0, |(i, _)| i);
                cycle.rotate_left(start);
                loops.push(cycle);
                break;
            }
            on_path.insert(cur, path.len());
            path.push(cur);
            match first.get(cur) {
                Some(next) => cur = next.as_str(),
                None => break,
            }
        }
        done.extend(path);
    }
    loops
}

/// The first loop of `d` that isn't in `before`, as an error naming it.
fn new_jump_loop_error(d: &VaultData, before: &[Vec<Id>]) -> Option<Error> {
    let cycle = jump_loops(d).into_iter().find(|c| !before.contains(c))?;
    let label = |id: &Id| d.hosts.iter().find(|h| &h.id == id).map(|h| h.label.clone()).unwrap_or_else(|| id.clone());
    let mut names: Vec<String> = cycle.iter().map(label).collect();
    names.push(label(&cycle[0]));
    Some(invalid(format!("Jump hosts form a loop: {}", names.join(" → "))))
}

/// Hosts that connect through `host_id`, directly or through another such host (their
/// effective jump chain, folder defaults included, contains it).
pub fn jump_dependents(d: &VaultData, host_id: &str) -> Vec<Id> {
    // jump host -> the hosts whose chain names it, in library order
    let folders = folder_index(d);
    let mut through: HashMap<Id, Vec<Id>> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for h in d.hosts.iter().filter(|h| seen.insert(h.id.as_str())) {
        for hop in effective_jump_chain(h, |id| folders.get(id).copied()) {
            through.entry(hop).or_default().push(h.id.clone());
        }
    }
    let mut found: Vec<Id> = Vec::new();
    let mut found_set: HashSet<Id> = HashSet::new();
    let mut frontier = vec![host_id.to_string()];
    while let Some(cur) = frontier.pop() {
        for id in through.get(&cur).into_iter().flatten() {
            if id != host_id && found_set.insert(id.clone()) {
                found.push(id.clone());
                frontier.push(id.clone());
            }
        }
    }
    found
}

/// Folders by id; a repeated id stands for its first record, as in a scan.
pub(crate) fn folder_index(d: &VaultData) -> HashMap<&str, &Folder> {
    d.folders.iter().rev().map(|f| (f.id.as_str(), f)).collect()
}

/// The folder whose default jump hosts a host inherits when it has none of its own: the
/// nearest one that sets them, looking at most 33 folders up (as `resolve_in` does).
/// `folder` finds a folder by id, so code doing this for every host can use an index.
pub(crate) fn inherited_jump_folder<'a>(host: &Host, folder: impl Fn(&str) -> Option<&'a Folder>) -> Option<&'a Folder> {
    let mut cur = host.folder_id.as_deref().and_then(&folder);
    for _ in 0..33 {
        let f = cur?;
        if f.defaults.jump_chain.is_some() {
            return Some(f);
        }
        cur = f.parent_id.as_deref().and_then(&folder);
    }
    None
}

/// The jump hosts a host goes through, worked out as `resolve_in` does: its own chain, else
/// the inherited one, without the host itself.
fn effective_jump_chain<'a>(host: &Host, folder: impl Fn(&str) -> Option<&'a Folder>) -> Vec<Id> {
    let chain = if host.jump_chain.is_empty() {
        inherited_jump_folder(host, folder).and_then(|f| f.defaults.jump_chain.clone()).unwrap_or_default()
    } else {
        host.jump_chain.clone()
    };
    chain.into_iter().filter(|j| j != &host.id).collect()
}

/// Removes hosts with their tunnels, saved passwords and history, and drops them from
/// jump chains (hosts and folder defaults). Returns what was removed.
fn delete_hosts_in(d: &mut VaultData, ids: &HashSet<Id>, now: i64) -> DeletedBatch {
    let mut b = DeletedBatch {
        at: Instant::now(),
        hosts: Vec::new(),
        tunnels: Vec::new(),
        jump_refs: Vec::new(),
        folder_jump_refs: Vec::new(),
        secrets: Vec::new(),
        history: Vec::new(),
    };
    let (gone, keep): (Vec<Host>, Vec<Host>) = std::mem::take(&mut d.hosts).into_iter().partition(|h| ids.contains(&h.id));
    d.hosts = keep;
    b.hosts = gone;
    for h in d.hosts.iter_mut() {
        if h.jump_chain.iter().any(|j| ids.contains(j)) {
            let before = h.jump_chain.clone();
            h.jump_chain.retain(|j| !ids.contains(j));
            h.updated_at = now;
            b.jump_refs.push((h.id.clone(), before, h.jump_chain.clone()));
        }
    }
    for f in d.folders.iter_mut() {
        if let Some(chain) = &f.defaults.jump_chain
            && chain.iter().any(|j| ids.contains(j))
        {
            let before = f.defaults.jump_chain.clone();
            let after: Vec<Id> = chain.iter().filter(|j| !ids.contains(*j)).cloned().collect();
            f.defaults.jump_chain = Some(after);
            f.updated_at = now;
            b.folder_jump_refs.push((f.id.clone(), before, f.defaults.jump_chain.clone()));
        }
    }
    let (gone, keep): (Vec<Tunnel>, Vec<Tunnel>) = std::mem::take(&mut d.tunnels).into_iter().partition(|t| ids.contains(&t.host_id));
    d.tunnels = keep;
    for t in &gone {
        d.tombstones.insert(t.id.clone(), now);
    }
    b.tunnels = gone;
    for h in &b.hosts {
        let owner = format!("host:{}", h.id);
        if let Some(pw) = d.secrets.remove(&owner) {
            b.secrets.push((owner, pw));
        }
        if let Some(hist) = d.history.remove(&h.id) {
            b.history.push((h.id.clone(), hist));
        }
        d.tombstones.insert(h.id.clone(), now);
    }
    b
}

/// Puts a deleted batch back. Restored records get a fresh stamp so they win over the
/// deletion when synced. Returns how many hosts came back.
fn restore_hosts_in(d: &mut VaultData, b: DeletedBatch, now: i64) -> u32 {
    let mut restored: HashSet<Id> = HashSet::new();
    for mut h in b.hosts {
        if d.hosts.iter().any(|x| x.id == h.id) {
            continue;
        }
        if let Some(f) = &h.folder_id
            && !d.folders.iter().any(|x| &x.id == f)
        {
            h.folder_id = None;
        }
        h.updated_at = now;
        d.tombstones.remove(&h.id);
        restored.insert(h.id.clone());
        d.hosts.push(h);
    }
    let exists: HashSet<Id> = d.hosts.iter().map(|h| h.id.clone()).collect();
    for mut t in b.tunnels {
        if restored.contains(&t.host_id) && !d.tunnels.iter().any(|x| x.id == t.id) {
            t.updated_at = now;
            d.tombstones.remove(&t.id);
            d.tunnels.push(t);
        }
    }
    // Chains are only put back when nobody edited them since.
    for (hid, before, after) in b.jump_refs {
        if let Some(h) = d.hosts.iter_mut().find(|h| h.id == hid)
            && h.jump_chain == after
        {
            h.jump_chain = before.into_iter().filter(|j| exists.contains(j)).collect();
            h.updated_at = now;
        }
    }
    for (fid, before, after) in b.folder_jump_refs {
        if let Some(f) = d.folders.iter_mut().find(|f| f.id == fid)
            && f.defaults.jump_chain == after
        {
            f.defaults.jump_chain = before.map(|c| c.into_iter().filter(|j| exists.contains(j)).collect());
            f.updated_at = now;
        }
    }
    for (owner, pw) in b.secrets {
        if owner.strip_prefix("host:").is_some_and(|id| restored.contains(id)) {
            d.secrets.entry(owner).or_insert(pw);
        }
    }
    for (hid, hist) in b.history {
        if restored.contains(&hid) {
            d.history.entry(hid).or_insert(hist);
        }
    }
    restored.len() as u32
}

/// Surrounding spaces are tolerated here (the accent setting); stored colors go through
/// [`crate::validate::color`], which trims them.
pub fn is_hex_color(s: &str) -> bool {
    crate::validate::is_hex_color(s.trim())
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
    fn hosts_behind_a_jump_host() {
        let mut d = data();
        d.hosts.push(Host { id: "k".into(), address: "k".into(), jump_chain: vec!["h".into()], ..Default::default() });
        d.hosts.push(Host { id: "z".into(), address: "z".into(), ..Default::default() });
        // h jumps through j (folder default), k through h
        let mut deps = jump_dependents(&d, "j");
        deps.sort();
        assert_eq!(deps, vec!["h".to_string(), "k".to_string()]);
        assert_eq!(jump_dependents(&d, "h"), vec!["k".to_string()]);
        assert!(jump_dependents(&d, "z").is_empty());
    }

    #[test]
    fn folder_port_is_inherited_by_default_port_hosts() {
        let mut d = data();
        d.folders[0].defaults.port = Some(2200);
        assert_eq!(resolve_in(&d, "h").unwrap().host.port, 2200, "nearest folder with a port, through the parent");
        d.folders[1].defaults.port = Some(2201);
        assert_eq!(resolve_in(&d, "h").unwrap().host.port, 2201);
        d.hosts.iter_mut().find(|h| h.id == "h").unwrap().port = 2022;
        assert_eq!(resolve_in(&d, "h").unwrap().host.port, 2022, "a port picked on the host wins");
        assert_eq!(resolve_in(&d, "j").unwrap().host.port, 22, "hosts outside the folder keep 22");
    }

    fn test_core() -> (tempfile::TempDir, Arc<Core>) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(Paths::at(dir.path()), Arc::new(crate::events::NullSink)).unwrap();
        core.vault_create_fast_for_tests("test master password").unwrap();
        (dir, core)
    }

    fn new_host(label: &str) -> Host {
        Host { label: label.into(), address: format!("{label}.example"), ..Default::default() }
    }

    #[test]
    fn jump_loops_are_refused() {
        let (_dir, core) = test_core();
        let a = core.host_save(new_host("a")).unwrap();
        let b = core.host_save(Host { jump_chain: vec![a.id.clone()], ..new_host("b") }).unwrap();
        // a via b closes the loop b -> a -> b
        let err = core.host_save(Host { jump_chain: vec![b.id.clone()], ..a.clone() }).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains("loop") && m.contains("a") && m.contains("b")), "{err}");
        assert!(core.host(&a.id).unwrap().jump_chain.is_empty(), "nothing changed in memory");
        // Through folder defaults: a moves into a folder whose hosts jump through b.
        let f = core.folder_save(Folder { name: "f".into(), ..Default::default() }).unwrap();
        core.host_save(Host { folder_id: Some(f.id.clone()), ..core.host(&a.id).unwrap() }).unwrap();
        let err = core.folder_save(Folder { defaults: FolderDefaults { jump_chain: Some(vec![b.id.clone()]), ..Default::default() }, ..f }).unwrap_err();
        assert!(err.to_string().contains("loop"), "{err}");
        assert!(core.read(|d| d.folders[0].defaults.jump_chain.is_none()).unwrap(), "the folder was restored");
        let g = core.folder_save(Folder { name: "g".into(), defaults: FolderDefaults { jump_chain: Some(vec![b.id.clone()]), ..Default::default() }, ..Default::default() }).unwrap();
        let err = core.host_save(Host { folder_id: Some(g.id.clone()), ..core.host(&a.id).unwrap() }).unwrap_err();
        assert!(err.to_string().contains("loop"), "{err}");
        let c = core.host_save(new_host("c")).unwrap();
        // A batch is all or nothing.
        let ok = new_host("d");
        let bad = Host { jump_chain: vec![c.id.clone()], ..core.host(&c.id).unwrap() };
        assert!(core.hosts_save_many(vec![ok, bad]).is_err());
        assert_eq!(core.library().unwrap().hosts.len(), 3);
        let saved = core.hosts_save_many(vec![new_host("e"), new_host("f")]).unwrap();
        assert!(saved.iter().all(|h| !h.id.is_empty()));
        assert_eq!(core.library().unwrap().hosts.len(), 5);
    }

    #[test]
    fn bulk_delete_and_restore() {
        let (_dir, core) = test_core();
        let j = core.host_save(new_host("jump")).unwrap();
        let x = core.host_save(new_host("x")).unwrap();
        let via = core.host_save(Host { jump_chain: vec![j.id.clone(), x.id.clone()], ..new_host("via") }).unwrap();
        let f = core.folder_save(Folder { name: "f".into(), defaults: FolderDefaults { jump_chain: Some(vec![j.id.clone()]), ..Default::default() }, ..Default::default() }).unwrap();
        let t = core.tunnel_save(Tunnel { host_id: j.id.clone(), dest_host: "db".into(), dest_port: 5432, bind_port: 15432, ..Default::default() }).unwrap();
        core.save_password(&format!("host:{}", j.id), "hunter2", &SecretBinding::default());
        core.history_add(&j.id, "uptime").unwrap();

        let token = core.hosts_delete_many(&[j.id.clone(), x.id.clone(), "missing".into()]).unwrap();
        core.read(|d| {
            assert_eq!(d.hosts.len(), 1);
            assert!(d.hosts[0].jump_chain.is_empty());
            assert_eq!(d.folders[0].defaults.jump_chain, Some(vec![]));
            assert!(d.tunnels.is_empty() && d.secrets.is_empty() && d.history.is_empty());
            assert!(d.tombstones.contains_key(&j.id) && d.tombstones.contains_key(&t.id));
        })
        .unwrap();

        assert_eq!(core.hosts_restore(&token).unwrap(), 2);
        core.read(|d| {
            assert_eq!(d.hosts.len(), 3);
            let v = d.hosts.iter().find(|h| h.id == via.id).unwrap();
            assert_eq!(v.jump_chain, vec![j.id.clone(), x.id.clone()]);
            assert_eq!(d.folders.iter().find(|x| x.id == f.id).unwrap().defaults.jump_chain, Some(vec![j.id.clone()]));
            assert_eq!(d.tunnels.len(), 1);
            assert_eq!(d.secrets.get(&format!("host:{}", j.id)).map(|s| s.as_str()), Some("hunter2"));
            assert_eq!(d.history.get(&j.id).cloned(), Some(vec!["uptime".to_string()]));
            assert!(!d.tombstones.contains_key(&j.id) && !d.tombstones.contains_key(&t.id));
        })
        .unwrap();
        assert!(matches!(core.hosts_restore(&token), Err(Error::NotFound(_))), "a token works once");

        // Locking forgets everything that could be restored.
        let token = core.hosts_delete_many(std::slice::from_ref(&x.id)).unwrap();
        core.vault_lock();
        assert!(core.deleted.lock().unwrap().is_empty());
        assert!(core.hosts_restore(&token).is_err());
    }

    #[tokio::test]
    async fn history_is_batched_and_survives_lock() {
        let (dir, core) = test_core();
        core.history_add("h", "ls").unwrap();
        core.history_add("h", "uptime").unwrap();
        core.history_remove("h", "ls").unwrap();
        core.history_add("h2", "df").unwrap();
        core.vault_lock();
        let (data, _) = vault::unlock(&Paths::at(dir.path()).vault(), "test master password").unwrap();
        assert_eq!(data.history.get("h").cloned(), Some(vec!["uptime".to_string()]));
        assert_eq!(data.history.get("h2").cloned(), Some(vec!["df".to_string()]), "unsaved history is written when locking");
    }

    #[test]
    fn a_second_process_on_the_profile_cannot_write() {
        let (dir, core) = test_core();
        // What another process would see: the lock is taken.
        assert!(crate::paths::try_lock_exclusive(&Paths::at(dir.path()).lock_file()).is_err());
        drop(core);
        // (Other tests spawn processes all the time; a child between fork and exec briefly
        // shares our descriptors, so allow a moment.)
        let start = Instant::now();
        while crate::paths::try_lock_exclusive(&Paths::at(dir.path()).lock_file()).is_err() {
            assert!(start.elapsed() < Duration::from_secs(2), "the lock is released with the core");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn hex_colors() {
        assert!(is_hex_color("#C41E3A"));
        assert!(is_hex_color("#fff"));
        assert!(!is_hex_color("red"));
        assert!(!is_hex_color("#12345g"));
    }

    #[test]
    fn a_new_jump_loop_is_refused_even_next_to_an_old_one() {
        let (_dir, core) = test_core();
        let [a, b, c, e] = ["a", "b", "c", "e"].map(|l| core.host_save(new_host(l)).unwrap());
        // A loop saved before loops were checked (or brought by a sync): a ⇄ b.
        core.mutate(|d| {
            d.hosts.iter_mut().find(|h| h.id == a.id).unwrap().jump_chain = vec![b.id.clone()];
            d.hosts.iter_mut().find(|h| h.id == b.id).unwrap().jump_chain = vec![a.id.clone()];
            Ok(())
        })
        .unwrap();
        assert_eq!(core.read(|d| jump_loops(d).len()).unwrap(), 1);
        // Unrelated edits still save.
        core.host_save(Host { label: "c renamed".into(), ..c.clone() }).unwrap();
        // But a second loop doesn't, though one already exists.
        let c_via_e = Host { jump_chain: vec![e.id.clone()], ..core.host(&c.id).unwrap() };
        core.host_save(c_via_e).unwrap();
        let err = core.host_save(Host { jump_chain: vec![c.id.clone()], ..e.clone() }).unwrap_err();
        assert!(matches!(&err, Error::Invalid(m) if m.contains("loop") && m.contains("c renamed")), "{err}");
        // Through a folder's default jump hosts too.
        let f = core.folder_save(Folder { name: "f".into(), ..Default::default() }).unwrap();
        core.host_save(Host { folder_id: Some(f.id.clone()), ..core.host(&e.id).unwrap() }).unwrap();
        let err = core.folder_save(Folder { defaults: FolderDefaults { jump_chain: Some(vec![c.id.clone()]), ..Default::default() }, ..f }).unwrap_err();
        assert!(err.to_string().contains("loop"), "{err}");
        // Breaking the old loop is fine.
        core.host_save(Host { jump_chain: vec![], ..core.host(&a.id).unwrap() }).unwrap();
        assert!(core.read(jump_loop).unwrap().is_none());
    }

    #[test]
    fn loops_are_found_once_whatever_the_entry() {
        let mut d = VaultData::default();
        for (id, next) in [("x", "y"), ("y", "z"), ("z", "x"), ("t", "x"), ("p", "q"), ("q", "p"), ("solo", "")] {
            let chain = if next.is_empty() { vec![] } else { vec![next.to_string()] };
            d.hosts.push(Host { id: id.into(), address: id.into(), jump_chain: chain, ..Default::default() });
        }
        let mut loops = jump_loops(&d);
        loops.sort();
        assert_eq!(loops, vec![vec!["p".to_string(), "q".into()], vec!["x".to_string(), "y".into(), "z".into()]]);
        assert_eq!(jump_loop(&d).map(|c| c.len()), Some(4), "A → B → C → A");
    }

    #[test]
    fn saved_passwords_are_bound_to_their_account() {
        let (_dir, core) = test_core();
        let h = core.host_save(new_host("web")).unwrap();
        let owner = format!("host:{}", h.id);
        let here = core.resolve(&h.id).unwrap().secret_target();
        assert_eq!(here.address, "web.example");
        let elsewhere = SecretBinding { address: "evil.example".into(), ..here.clone() };
        assert!(core.saved_password(&owner, &here).is_none());

        core.save_password(&owner, "pw", &here);
        let (pw, use_) = core.saved_password(&owner, &here).unwrap();
        assert_eq!((pw.as_str(), use_), ("pw", SecretUse::Bound));
        assert_eq!(core.saved_password(&owner, &elsewhere).unwrap().1, SecretUse::Elsewhere(vec![here.clone()]));
        // A host's password follows the account it was last confirmed for.
        core.save_password(&owner, "pw", &elsewhere);
        assert_eq!(core.saved_password(&owner, &here).unwrap().1, SecretUse::Elsewhere(vec![elsewhere.clone()]));

        // An identity's unchanged password gains accounts; a new one starts over.
        let iowner = "identity:i".to_string();
        core.save_password(&iowner, "shared", &here);
        core.save_password(&iowner, "shared", &elsewhere);
        assert_eq!(core.saved_password(&iowner, &here).unwrap().1, SecretUse::Bound);
        assert_eq!(core.saved_password(&iowner, &elsewhere).unwrap().1, SecretUse::Bound);
        core.save_password(&iowner, "changed", &elsewhere);
        assert_eq!(core.saved_password(&iowner, &here).unwrap().1, SecretUse::Elsewhere(vec![elsewhere.clone()]));

        // Passwords saved before bindings existed: bound on first use, once.
        core.mutate(|d| {
            d.secrets.insert("host:old".into(), "legacy".to_string().into());
            Ok(())
        })
        .unwrap();
        assert_eq!(core.saved_password("host:old", &here).unwrap().1, SecretUse::Unbound);
        core.bind_password("host:old", &here);
        core.bind_password("host:old", &elsewhere);
        assert_eq!(core.saved_password("host:old", &here).unwrap().1, SecretUse::Bound);
        assert_eq!(core.saved_password("host:old", &elsewhere).unwrap().1, SecretUse::Elsewhere(vec![here.clone()]));

        // Forgetting drops the binding with the password.
        core.forget_password(&owner).unwrap();
        assert!(core.saved_password(&owner, &elsewhere).is_none());
        assert!(core.read(|d| !d.secret_bindings.contains_key(&owner)).unwrap());
    }

    #[test]
    fn passwords_saved_before_bindings_are_bound_at_unlock() {
        let (_dir, core) = test_core();
        let i = core.identity_save(Identity { name: "ops".into(), user: Some("ops".into()), use_password: true, ..Default::default() }).unwrap();
        let with_identity = |label: &str| Host { auth: HostAuth { identity_id: Some(i.id.clone()), ..Default::default() }, ..new_host(label) };
        let (a, b) = (core.host_save(with_identity("a")).unwrap(), core.host_save(with_identity("b")).unwrap());
        let c = core.host_save(new_host("c")).unwrap();
        // As an older version left them: passwords, no bindings.
        core.mutate(|d| {
            for owner in [format!("identity:{}", i.id), format!("host:{}", c.id), "host:gone".to_string()] {
                d.secrets.insert(owner, "pw".to_string().into());
            }
            Ok(())
        })
        .unwrap();
        core.vault_lock();
        core.vault_unlock("test master password").unwrap();
        let target = |id: &str| core.resolve(id).unwrap().secret_target();
        // The shared identity password is bound to every host that uses it, not just to
        // whichever connects first.
        for h in [&a, &b] {
            assert_eq!(core.saved_password(&format!("identity:{}", i.id), &target(&h.id)).unwrap().1, SecretUse::Bound, "{}", h.label);
        }
        assert_eq!(core.saved_password(&format!("host:{}", c.id), &target(&c.id)).unwrap().1, SecretUse::Bound);
        assert_eq!(core.saved_password(&format!("host:{}", c.id), &target(&a.id)).unwrap().1, SecretUse::Elsewhere(vec![target(&c.id)]));
        // Nothing logs in with this one: left for the first-use fallback.
        assert_eq!(core.saved_password("host:gone", &target(&a.id)).unwrap().1, SecretUse::Unbound);
    }

    #[test]
    fn a_test_of_other_settings_resolves_without_the_vault_copy() {
        let mut d = data();
        let unsaved = Host { id: "new".into(), address: "10.9.9.9".into(), folder_id: Some("f2".into()), ..Default::default() };
        let r = resolve_host_in(&d, unsaved).unwrap();
        assert_eq!((r.user.as_str(), r.jump_chain.clone()), ("deploy", vec!["j".to_string()]), "folder defaults apply");
        assert!(r.use_saved_secrets);
        d.hosts.clear();
        assert!(resolve_in(&d, "h").is_err());
    }

    #[test]
    fn the_language_follows_the_system_unless_one_is_chosen() {
        // A settings file from before the language setting existed, or from before "system".
        let old: Settings = serde_json::from_str(r##"{"accent":"#C41E3A","appearance":"dark"}"##).unwrap();
        assert_eq!(old.language, "system", "no field: the OS language");
        let chosen: Settings = serde_json::from_str(r#"{"language":"es"}"#).unwrap();
        assert_eq!(chosen.language, "es");
        assert_eq!(Settings::default().language, "system");

        let (_dir, core) = test_core();
        for (asked, kept) in [("es", "es"), ("en", "en"), ("system", "system"), ("fr", "system"), ("", "system")] {
            let saved = core.set_settings(Settings { language: asked.into(), ..core.settings() }).unwrap();
            assert_eq!(saved.language, kept, "{asked}");
            assert_eq!(core.settings().language, kept);
        }
    }

    #[test]
    fn an_unknown_language_in_the_file_loads_as_system() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::at(dir.path());
        paths.ensure().unwrap();
        std::fs::write(paths.settings(), r##"{"language":"klingon","accent":"#C41E3A"}"##).unwrap();
        let core = Core::new(Paths::at(dir.path()), Arc::new(crate::events::NullSink)).unwrap();
        assert_eq!(core.settings().language, "system");
    }
}
