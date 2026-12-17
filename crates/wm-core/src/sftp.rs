//! File operations on a host over the shared SFTP session.

use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine;
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::core::Core;
use crate::error::{Error, Result, invalid};
use crate::model::{DirListing, FileEntry};
use crate::prompts::{AuthPrompt, PromptField};
use crate::sanitize::{display_name, display_raw_name, join_remote, parent_remote, perm_string, shell_quote};
use crate::ssh::{Connection, ExecOutput};

pub async fn session(core: &Arc<Core>, host_id: &str) -> Result<(Arc<Connection>, Arc<SftpSession>)> {
    let conn = core.ssh.get(core, host_id).await?;
    match conn.sftp().await {
        Ok(s) => Ok((conn, s)),
        Err(_) => {
            conn.reset_sftp().await;
            let s = conn.sftp().await?;
            Ok((conn, s))
        }
    }
}

/// Runs an SFTP operation, reopening the session once if it broke.
async fn with_sftp<T, F, Fut>(core: &Arc<Core>, host_id: &str, f: F) -> Result<T>
where
    F: Fn(Arc<SftpSession>) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, russh_sftp::client::error::Error>>,
{
    let (conn, s) = session(core, host_id).await?;
    match f(s).await {
        Ok(v) => Ok(v),
        Err(russh_sftp::client::error::Error::Status(st)) => Err(Error::Sftp(status_text(&st))),
        Err(_) => {
            conn.reset_sftp().await;
            let s = conn.sftp().await?;
            f(s).await.map_err(|e| match e {
                russh_sftp::client::error::Error::Status(st) => Error::Sftp(status_text(&st)),
                other => Error::Sftp(other.to_string()),
            })
        }
    }
}

/// An SFTP error as the UI shows it.
fn sftp_err(e: russh_sftp::client::error::Error) -> Error {
    match e {
        russh_sftp::client::error::Error::Status(st) => Error::Sftp(status_text(&st)),
        other => Error::Sftp(other.to_string()),
    }
}

fn status_text(st: &russh_sftp::protocol::Status) -> String {
    use russh_sftp::protocol::StatusCode as C;
    match st.status_code {
        C::NoSuchFile => "No such file or folder".into(),
        C::PermissionDenied => "Permission denied".into(),
        C::Failure => if st.error_message.is_empty() { "The server reported a failure".into() } else { st.error_message.clone() },
        _ => if st.error_message.is_empty() { format!("{:?}", st.status_code) } else { st.error_message.clone() },
    }
}

pub fn entry_from(name: &str, a: &FileAttributes) -> FileEntry {
    let ft = a.file_type();
    let kind = if ft.is_dir() {
        "dir"
    } else if ft.is_symlink() {
        "symlink"
    } else if ft.is_file() {
        "file"
    } else {
        "other"
    };
    let mode = a.permissions.unwrap_or(0) & 0o7777;
    let (shown, suspicious) = display_name(name);
    FileEntry {
        name: name.to_string(),
        display_name: suspicious.then_some(shown),
        kind: kind.into(),
        size: a.size.unwrap_or(0),
        mtime: a.mtime.unwrap_or(0) as u64,
        permissions: mode,
        perm_string: perm_string(mode, kind),
        owner: a.user.clone().unwrap_or_else(|| a.uid.map(|u| u.to_string()).unwrap_or_default()),
        group: a.group.clone().unwrap_or_else(|| a.gid.map(|g| g.to_string()).unwrap_or_default()),
        link_target: None,
        suspicious_name: suspicious,
        target_is_dir: false,
    }
}

pub async fn home(core: &Arc<Core>, host_id: &str) -> Result<String> {
    with_sftp(core, host_id, |s| async move { s.canonicalize(".").await.map(|p| p.to_string()) }).await
}

/// Expands a leading `~` or `~/` against the remote home folder. Other paths are returned
/// unchanged (and `~user` is left alone).
pub async fn expand(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    match tilde_rest(path) {
        Some(rest) => Ok(join_tilde(&home(core, host_id).await?, rest)),
        None => Ok(path.to_string()),
    }
}

/// Same as [`expand`] with an open session.
pub async fn expand_with(s: &SftpSession, path: &str) -> Result<String> {
    match tilde_rest(path) {
        Some(rest) => Ok(join_tilde(&s.canonicalize(".").await?.to_string(), rest)),
        None => Ok(path.to_string()),
    }
}

async fn expand_all(core: &Arc<Core>, host_id: &str, paths: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        out.push(expand(core, host_id, p).await?);
    }
    Ok(out)
}

/// `~` -> Some(""), `~/a/b` -> Some("a/b"), anything else -> None.
fn tilde_rest(path: &str) -> Option<&str> {
    let p = path.trim_start();
    if p == "~" {
        Some("")
    } else {
        p.strip_prefix("~/")
    }
}

fn join_tilde(home: &str, rest: &str) -> String {
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() { home.to_string() } else { join_remote(home, rest) }
}

pub async fn canonicalize(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    let p = expand(core, host_id, path).await?;
    with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.canonicalize(p).await.map(|p| p.to_string()) }
    })
    .await
}

/// Most entries one folder may list: a hostile server can stream entries without end.
pub const MAX_DIR_ENTRIES: usize = 100_000;
/// Most bytes of names one folder listing may hold.
const MAX_DIR_BYTES: usize = 32 << 20;
/// How long reading one folder may take.
const READ_DIR_DEADLINE: Duration = Duration::from_secs(60);
/// Most links a listing looks up, and for how long. Links not reached in time are shown
/// without their target rather than failing the listing.
const MAX_LINK_LOOKUPS: usize = 5000;
const LINK_BUDGET: Duration = Duration::from_secs(10);
/// Most entries, and longest time, one recursive delete or chmod may walk over SFTP.
const MAX_WALK_ENTRIES: usize = 1_000_000;
const WALK_DEADLINE: Duration = Duration::from_secs(3600);

type SftpError = russh_sftp::client::error::Error;

/// One entry from [`read_dir_capped`].
pub struct DirItem {
    name: SftpString,
    attrs: FileAttributes,
}

impl DirItem {
    pub fn file_name(&self) -> &SftpString {
        &self.name
    }

    pub fn metadata(&self) -> &FileAttributes {
        &self.attrs
    }
}

/// The session folders are listed on, per connection: a second SFTP channel driven
/// request by request, so a listing stops at the caps instead of collecting whatever the
/// server sends (russh-sftp's `read_dir` reads to the end first).
///
/// The channel takes one of the server's session slots (MaxSessions, often 10 and
/// sometimes 3), which a terminal or a command may need, so it is opened for a burst of
/// listings and closed after [`LISTER_IDLE`] unused.
struct ListerSlot {
    conn: Weak<Connection>,
    /// None: the server refused or stalled a second channel. Remembered while the
    /// connection lives, so later listings don't wait on it again (they fall back to the
    /// shared session, bounded in time).
    raw: Option<Arc<RawSftpSession>>,
    /// Listings using it right now: it isn't closed under them.
    busy: usize,
    last_used: std::time::Instant,
}

static LISTERS: std::sync::Mutex<Vec<ListerSlot>> = std::sync::Mutex::new(Vec::new());
/// Whether the task closing idle listing channels runs.
static REAPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const LISTER_IDLE: Duration = Duration::from_secs(30);

fn listers() -> std::sync::MutexGuard<'static, Vec<ListerSlot>> {
    LISTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The connection's slot, if any. A live connection's address can't be reused while a
/// slot points at it (the weak reference keeps the allocation).
fn slot_of<'a>(g: &'a mut [ListerSlot], conn: &Arc<Connection>) -> Option<&'a mut ListerSlot> {
    g.iter_mut().find(|s| std::ptr::eq(s.conn.as_ptr(), Arc::as_ptr(conn)))
}

/// A listing channel in use (see [`ListerSlot::busy`]).
struct ListerUse {
    raw: Arc<RawSftpSession>,
}

impl ListerUse {
    fn take(slot: &mut ListerSlot) -> Option<ListerUse> {
        let raw = slot.raw.clone()?;
        slot.busy += 1;
        slot.last_used = std::time::Instant::now();
        Some(ListerUse { raw })
    }
}

impl Drop for ListerUse {
    fn drop(&mut self) {
        if let Some(slot) = listers().iter_mut().find(|s| s.raw.as_ref().is_some_and(|r| Arc::ptr_eq(r, &self.raw))) {
            slot.busy = slot.busy.saturating_sub(1);
            slot.last_used = std::time::Instant::now();
        }
    }
}

async fn lister(conn: &Arc<Connection>) -> Option<ListerUse> {
    {
        let mut g = listers();
        g.retain(|s| s.conn.strong_count() > 0);
        if let Some(slot) = slot_of(&mut g, conn) {
            return ListerUse::take(slot);
        }
    }
    let opened = open_lister(conn).await;
    let mut g = listers();
    // another listing may have opened one meanwhile: keep a single one
    if let Some(slot) = slot_of(&mut g, conn) {
        if let Some(raw) = opened {
            let _ = raw.close_session();
        }
        return ListerUse::take(slot);
    }
    g.push(ListerSlot { conn: Arc::downgrade(conn), raw: opened, busy: 0, last_used: std::time::Instant::now() });
    let slot = g.last_mut().expect("just pushed");
    let used = ListerUse::take(slot);
    if used.is_some() && !REAPER.swap(true, std::sync::atomic::Ordering::SeqCst) {
        spawn_reaper();
    }
    used
}

/// Opens the listing channel. Every step has a deadline, and a channel that got this far
/// is closed on failure: a dropped russh channel stays open on the server, holding a slot.
async fn open_lister(conn: &Connection) -> Option<Arc<RawSftpSession>> {
    const STEP: Duration = Duration::from_secs(20);
    let ch = match tokio::time::timeout(STEP, conn.handle.channel_open_session()).await {
        Ok(Ok(ch)) => ch,
        res => {
            log::warn!("no separate SFTP channel for listings ({}); listings are only bounded in time", if res.is_err() { "timed out".to_string() } else { "refused".to_string() });
            return None;
        }
    };
    if !matches!(tokio::time::timeout(STEP, ch.request_subsystem(true, "sftp")).await, Ok(Ok(()))) {
        let _ = tokio::time::timeout(Duration::from_secs(2), ch.close()).await;
        return None;
    }
    // A request times out before the listing deadline, so a hung channel shows as an
    // error and is replaced while there is still time.
    let cfg = russh_sftp::client::Config { request_timeout_secs: 30, ..Default::default() };
    let raw = RawSftpSession::new_with_config(ch.into_stream(), cfg);
    match tokio::time::timeout(STEP, raw.init()).await {
        Ok(Ok(_)) => Some(Arc::new(raw)),
        _ => {
            let _ = raw.close_session();
            None
        }
    }
}

/// Closes the connection's listing channel and forgets it (a new one opens next time).
fn forget_lister(conn: &Arc<Connection>) {
    let mut g = listers();
    g.retain(|s| {
        let this = std::ptr::eq(s.conn.as_ptr(), Arc::as_ptr(conn));
        if this && let Some(raw) = &s.raw {
            let _ = raw.close_session();
        }
        !this
    });
}

fn spawn_reaper() {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        REAPER.store(false, std::sync::atomic::Ordering::SeqCst);
        return;
    };
    rt.spawn(async {
        loop {
            tokio::time::sleep(LISTER_IDLE / 3).await;
            if reap_listers(LISTER_IDLE) {
                break;
            }
        }
    });
}

/// Closes listing channels nobody used for `idle`, and drops slots of gone connections.
/// True when no channel is left open (the reaper then stops; the next one restarts it).
fn reap_listers(idle: Duration) -> bool {
    let mut g = listers();
    g.retain(|s| {
        let reap = reapable(s.conn.strong_count() == 0, s.raw.is_some(), s.busy, s.last_used.elapsed(), idle);
        if reap && let Some(raw) = &s.raw {
            let _ = raw.close_session();
        }
        !reap
    });
    let none_open = !g.iter().any(|s| s.raw.is_some());
    if none_open {
        REAPER.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    none_open
}

/// Whether a slot goes: its connection is gone, or its channel is open, unused and idle.
/// A refused second channel stays remembered while its connection lives.
fn reapable(gone: bool, open: bool, busy: usize, unused_for: Duration, idle: Duration) -> bool {
    gone || (open && busy == 0 && unused_for >= idle)
}

/// Forgets the listing channel unless the read finished: a deadline, or a caller dropping
/// the read, can leave it hung mid-request with an OPENDIR handle open.
struct ForgetUnlessDone<'a> {
    conn: &'a Arc<Connection>,
    done: bool,
}

impl Drop for ForgetUnlessDone<'_> {
    fn drop(&mut self) {
        if !self.done {
            forget_lister(self.conn);
        }
    }
}

/// OPENDIR, READDIR until the end or the caps, CLOSEDIR. `Ok(None)`: past the caps.
async fn read_dir_raw(raw: &RawSftpSession, path: &SftpString) -> std::result::Result<Option<Vec<DirItem>>, SftpError> {
    let handle = raw.opendir(path.clone()).await?.handle;
    let mut out = Vec::new();
    let mut bytes = 0usize;
    let res = loop {
        match raw.readdir(handle.clone()).await {
            Ok(batch) => {
                for f in batch.files {
                    bytes = bytes.saturating_add(f.filename.len() + f.longname.len());
                    if f.filename != "." && f.filename != ".." {
                        out.push(DirItem { name: f.filename, attrs: f.attrs });
                    }
                }
                if out.len() > MAX_DIR_ENTRIES || bytes > MAX_DIR_BYTES {
                    break Ok(None);
                }
            }
            Err(SftpError::Status(st)) if st.status_code == russh_sftp::protocol::StatusCode::Eof => break Ok(Some(std::mem::take(&mut out))),
            Err(e) => break Err(e),
        }
    };
    let _ = raw.close(handle).await;
    res
}

/// Reads a folder, refusing one with more than [`MAX_DIR_ENTRIES`] entries or
/// [`MAX_DIR_BYTES`] of names, and one that takes longer than a minute.
pub async fn read_dir_capped(conn: &Arc<Connection>, path: impl Into<SftpString>) -> Result<Vec<DirItem>> {
    let path: SftpString = path.into();
    let shown = || display_raw_name(path.as_bytes()).0;
    let mut guard = ForgetUnlessDone { conn, done: false };
    let work = async {
        for retry in [false, true] {
            let Some(used) = lister(conn).await else {
                // Only one channel allowed: read the usual way. The deadline still bounds
                // how long (and so how much) a server can stream.
                let s = conn.sftp().await?;
                let items: Vec<DirItem> = s.read_dir(path.clone()).await.map_err(sftp_err)?.take(MAX_DIR_ENTRIES + 1).map(|e| DirItem { name: e.file_name(), attrs: e.metadata() }).collect();
                return if items.len() > MAX_DIR_ENTRIES { Err(invalid(format!("{} has more than {MAX_DIR_ENTRIES} entries", shown()))) } else { Ok(items) };
            };
            let res = read_dir_raw(&used.raw, &path).await;
            drop(used);
            match res {
                Ok(Some(items)) => return Ok(items),
                Ok(None) => return Err(invalid(format!("{} has more than {MAX_DIR_ENTRIES} entries", shown()))),
                Err(SftpError::Status(st)) => return Err(Error::Sftp(status_text(&st))),
                // the channel broke or a request timed out: open a new one, once
                Err(e) => {
                    forget_lister(conn);
                    if retry {
                        return Err(Error::Sftp(e.to_string()));
                    }
                }
            }
        }
        unreachable!("the loop returns on its second pass")
    };
    let res = tokio::time::timeout(READ_DIR_DEADLINE, work).await;
    // past the deadline the guard closes the channel the read hung on
    guard.done = res.is_ok();
    res.unwrap_or_else(|_| Err(Error::Timeout(format!("listing {}", shown()))))
}

pub async fn list(core: &Arc<Core>, host_id: &str, path: &str) -> Result<DirListing> {
    let path = if path.trim().is_empty() {
        home(core, host_id).await?
    } else {
        let p = expand(core, host_id, path).await?;
        canonicalize(core, host_id, &p).await.unwrap_or(p)
    };
    let p = SftpString::from(path.as_str());
    let (conn, s) = session(core, host_id).await?;
    let dir = read_dir_capped(&conn, p.clone()).await?;
    let mut entries = Vec::with_capacity(dir.len());
    let mut links = Vec::new();
    for e in &dir {
        let raw = e.file_name();
        let name = raw.to_string();
        let mut fe = entry_from(&name, e.metadata());
        // A name that isn't UTF-8 reaches the UI with U+FFFD in it: flag it and show
        // its real bytes, or two different files could look the same.
        if raw.to_str().is_err() {
            fe.display_name = Some(display_raw_name(raw.as_bytes()).0);
            fe.suspicious_name = true;
        }
        if fe.kind == "symlink" && links.len() < MAX_LINK_LOOKUPS {
            links.push((entries.len(), p.join(raw.as_bytes())));
        }
        entries.push(fe);
    }
    resolve_links(&s, &mut entries, links, LINK_BUDGET).await;
    entries.sort_by(|a, b| {
        let ad = a.kind == "dir" || a.target_is_dir;
        let bd = b.kind == "dir" || b.target_is_dir;
        bd.cmp(&ad).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(DirListing { path, entries })
}

/// Fills in where links point and whether that is a folder: 32 lookups in flight, for
/// at most `budget`. Links not reached by then are listed without a target (a folder of
/// library links over a slow connection must still open).
async fn resolve_links(s: &SftpSession, entries: &mut [FileEntry], links: Vec<(usize, SftpString)>, budget: Duration) {
    use futures::StreamExt;
    let mut found = Vec::with_capacity(links.len());
    let lookups = futures::stream::iter(links)
        .map(|(i, full)| async move {
            // both requests at once: one round trip per link, not two
            let (target, meta) = tokio::join!(s.read_link(full.clone()), s.metadata(full.clone()));
            (i, target.ok().map(|t| t.to_string()), meta.is_ok_and(|m| m.file_type().is_dir()))
        })
        .buffer_unordered(32);
    let _ = tokio::time::timeout(
        budget,
        lookups.for_each(|r| {
            found.push(r);
            async {}
        }),
    )
    .await;
    for (i, target, is_dir) in found {
        entries[i].link_target = target;
        entries[i].target_is_dir = is_dir;
    }
}

pub async fn stat(core: &Arc<Core>, host_id: &str, path: &str) -> Result<FileEntry> {
    let p = expand(core, host_id, path).await?;
    let a = with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.symlink_metadata(p).await }
    })
    .await?;
    Ok(entry_from(crate::sanitize::file_name_remote(&p), &a))
}

pub async fn mkdir(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let p = expand(core, host_id, path).await?;
    with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.create_dir(p).await }
    })
    .await
}

pub async fn create_file(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let path = &expand(core, host_id, path).await?;
    let (_, s) = session(core, host_id).await?;
    if s.try_exists(path.to_string()).await.unwrap_or(false) {
        return Err(invalid("A file with that name already exists"));
    }
    let f = s.open_with_flags(path.to_string(), OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::EXCLUDE).await?;
    f.close().await.map_err(Error::from)?;
    Ok(())
}

pub async fn rename(core: &Arc<Core>, host_id: &str, from: &str, to: &str) -> Result<()> {
    let (from, to) = (&expand(core, host_id, from).await?, &expand(core, host_id, to).await?);
    let (_, s) = session(core, host_id).await?;
    if s.try_exists(to.to_string()).await.unwrap_or(false) {
        return Err(invalid("Something with that name already exists"));
    }
    s.rename(from.to_string(), to.to_string()).await.map_err(|e| Error::Sftp(e.to_string()))
}

/// Deletes files and folders recursively. Symlinks are removed, never followed. The root
/// and the home folder (also as `~`, `/home/me/` or through `..`) are refused, and so is
/// a path that isn't there (a name that isn't UTF-8 reaches the UI changed), all before
/// anything is deleted.
///
/// A walk by path races with anyone who can write inside the tree: swap a folder for a
/// link to somewhere else between listing it and deleting its entries, and the deletes
/// land there. GNU `rm` walks with file descriptors (openat/unlinkat), so it is used
/// when the server has it; the SFTP walk is the fallback and re-checks before each step.
pub async fn delete(core: &Arc<Core>, host_id: &str, paths: &[String]) -> Result<()> {
    let paths = expand_all(core, host_id, paths).await?;
    let (conn, s) = session(core, host_id).await?;
    let home = normalize_dir(&s.canonicalize(".").await.map(|p| p.to_string()).unwrap_or_default());
    for p in &paths {
        let mut targets = vec![normalize_dir(p)];
        if targets.iter().any(|t| t.is_empty()) {
            return Err(invalid("Refusing to delete the root folder"));
        }
        let m = s.symlink_metadata(p.clone()).await.map_err(|e| Error::Sftp(format!("{}: {}", display_name(p).0, sftp_err(e))))?;
        // `..`, `.` and doubled slashes: compare where it really is (a link itself is fine
        // to delete, it is never followed)
        if !m.file_type().is_symlink()
            && let Ok(c) = s.canonicalize(p.clone()).await
        {
            targets.push(normalize_dir(&c.to_string()));
        }
        if targets.iter().any(|t| t.is_empty()) {
            return Err(invalid("Refusing to delete the root folder"));
        }
        if !home.is_empty() && targets.contains(&home) {
            return Err(invalid("Refusing to delete the home folder"));
        }
    }
    // without a trailing slash, which would make both rm and lstat follow a link
    let paths: Vec<String> = paths.iter().map(|p| normalize_dir(p)).collect();
    // no -f: a path that vanished in between is an error, not a silent success
    let done = match shell_paths(&s, &paths).await {
        Some(quoted) => with_gnu(&conn, "rm", |args| format!("rm -r --one-file-system -- {args}"), &quoted).await?,
        None => 0,
    };
    let mut walk = Walk::default();
    for p in &paths[done..] {
        delete_tree(&conn, &s, p, &mut walk).await?;
    }
    Ok(())
}

/// A path that no command reads as an option: relative ones get `./`.
pub fn dash_safe(p: &str) -> String {
    if p.starts_with('/') || p.starts_with("./") { p.to_string() } else { format!("./{p}") }
}

/// The paths, absolute and quoted, for a shell command. SFTP and the shell may start in
/// different folders (`internal-sftp -d`), so a relative path would name another file
/// there. Each parent is resolved over SFTP and the name kept as given (a link itself
/// is never resolved). None when one can't be resolved: the SFTP walk then does it all.
async fn shell_paths(s: &SftpSession, paths: &[String]) -> Option<Vec<String>> {
    let mut parents: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let name = crate::sanitize::file_name_remote(p);
        let abs = if name.is_empty() || name == "." || name == ".." {
            s.canonicalize(p.clone()).await.ok()?.to_string()
        } else {
            let parent = if p.contains('/') { parent_remote(p) } else { ".".to_string() };
            let dir = match parents.get(&parent) {
                Some(d) => d.clone(),
                None => {
                    let d = s.canonicalize(parent.clone()).await.ok()?.to_string();
                    parents.insert(parent, d.clone());
                    d
                }
            };
            join_remote(&dir, name)
        };
        if !abs.starts_with('/') {
            return None;
        }
        out.push(shell_quote(&abs));
    }
    Some(out)
}

/// Bytes of arguments per server command: one argument string may not pass 128 KiB on
/// Linux, and the whole command line has limits too.
const ARGS_CHUNK: usize = 32 * 1024;

/// Groups shell words into runs of about `max` bytes (at least one word each).
fn chunk_args(args: &[String], max: usize) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut len) = (0, 0);
    for (i, a) in args.iter().enumerate() {
        if i > start && len + a.len() + 1 > max {
            out.push(&args[start..i]);
            (start, len) = (i, 0);
        }
        len += a.len() + 1;
    }
    if start < args.len() {
        out.push(&args[start..]);
    }
    out
}

/// A random marker: the shell code that prints it, and the line to look for. The line
/// never appears in the code, so a server that only echoes the command it got (a
/// `command=` in authorized_keys) can't fake it. No backslash or newline in the code:
/// it must survive the login shell's quoting, csh included.
fn sentinel() -> (String, String) {
    let hex: String = crate::crypto::random_bytes::<8>().iter().map(|b| format!("{b:02x}")).collect();
    let (a, b) = hex.split_at(8);
    (format!("w=wm{a}; echo \"$w\"{b}ok"), format!("wm{a}{b}ok"))
}

fn printed(out: &ExecOutput, whole: &str) -> bool {
    out.stdout_str().lines().any(|l| l.trim_end() == whole)
}

/// Runs `make(args)` on the server, in chunks of [`ARGS_CHUNK`], if `tool` there is the
/// GNU one. Returns how many of `args` it handled: all, or none when the server has no
/// shell or another `tool` (the caller does the rest over SFTP).
///
/// The exit code alone proves nothing: under `ForceCommand internal-sftp` the "command"
/// is sftp-server, which exits 0 at end of input having done nothing, and a Windows
/// server or a nologin shell exits 1. So a probe and every command print a random
/// marker first, and only commands that printed it count.
async fn with_gnu(conn: &Connection, tool: &str, make: impl Fn(&str) -> String, args: &[String]) -> Result<usize> {
    let (print, whole) = sentinel();
    let probe = format!("if {tool} --version 2>/dev/null | head -n 1 | grep -q GNU; then {print}; fi");
    // short: a forced command that ignores its input must not stall the fallback for long
    match conn.exec_sh(&probe, None, Duration::from_secs(20), 4096).await {
        Ok(out) if printed(&out, &whole) => {}
        _ => return Ok(0),
    }
    let mut done = 0;
    for chunk in chunk_args(args, ARGS_CHUNK) {
        let (print, whole) = sentinel();
        // `&&`: nothing runs unless the marker could be printed
        let script = format!("{print} && {}", make(&chunk.join(" ")));
        let out = conn.exec_sh(&script, None, Duration::from_secs(3600), 16 * 1024).await?;
        if !printed(&out, &whole) {
            // it didn't run in a shell after all: nothing was done by this one
            break;
        }
        if !out.ok() {
            let msg: Vec<String> = out.stderr_str().lines().filter(|l| !l.trim().is_empty()).take(4).map(|l| display_name(l.trim()).0).collect();
            return Err(Error::Sftp(if msg.is_empty() { format!("{tool} failed on the server") } else { msg.join("; ") }));
        }
        done += chunk.len();
    }
    Ok(done)
}

/// Without trailing `/` and `/.`: "/" and "" become "".
fn normalize_dir(p: &str) -> String {
    let mut t = p.trim();
    loop {
        if let Some(x) = t.strip_suffix('/') {
            t = x;
        } else if let Some(x) = t.strip_suffix("/.") {
            t = x;
        } else if t == "." {
            t = "";
        } else {
            break;
        }
    }
    t.to_string()
}

/// What one recursive SFTP walk has used up, against [`MAX_WALK_ENTRIES`] and
/// [`WALK_DEADLINE`] (a server can present a tree without end).
struct Walk {
    started: std::time::Instant,
    seen: usize,
}

impl Default for Walk {
    fn default() -> Self {
        Walk { started: std::time::Instant::now(), seen: 0 }
    }
}

impl Walk {
    fn step(&mut self, n: usize) -> Result<()> {
        self.seen = self.seen.saturating_add(n);
        if self.seen > MAX_WALK_ENTRIES {
            return Err(invalid(format!("More than {MAX_WALK_ENTRIES} entries: do this in a terminal on the server")));
        }
        if self.started.elapsed() > WALK_DEADLINE {
            return Err(Error::Timeout("walking the folder took more than an hour".into()));
        }
        Ok(())
    }
}

/// Works on raw byte paths, so entries whose names aren't valid UTF-8 are deleted too
/// (a lossy name would point at a file that doesn't exist and abort the whole delete).
/// Each folder is checked to still be a folder right before it is listed: SFTP has no
/// "don't follow" for listing, so this narrows the race but can't close it (see [`delete`]).
async fn delete_tree(conn: &Arc<Connection>, s: &SftpSession, path: &str, walk: &mut Walk) -> Result<()> {
    let meta = s.symlink_metadata(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    if !meta.file_type().is_dir() {
        return s.remove_file(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")));
    }
    // iterative post-order walk
    let mut stack: Vec<(SftpString, bool)> = vec![(SftpString::from(path), false)];
    while let Some((dir, visited)) = stack.pop() {
        if visited {
            // rmdir never follows a link (it fails on one)
            s.remove_dir(dir.clone()).await.map_err(|e| Error::Sftp(format!("{dir}: {e}")))?;
            continue;
        }
        if !s.symlink_metadata(dir.clone()).await.map_err(|e| Error::Sftp(format!("{dir}: {e}")))?.file_type().is_dir() {
            return Err(Error::Sftp(format!("{dir} changed while it was being deleted")));
        }
        stack.push((dir.clone(), true));
        let items = read_dir_capped(conn, dir.clone()).await.map_err(|e| Error::Sftp(format!("{dir}: {e}")))?;
        walk.step(items.len() + 1)?;
        for e in items {
            let full = dir.join(e.file_name());
            if e.metadata().file_type().is_dir() {
                stack.push((full, false));
            } else {
                // removing a link removes the link itself
                s.remove_file(full.clone()).await.map_err(|e| Error::Sftp(format!("{full}: {e}")))?;
            }
        }
    }
    Ok(())
}

/// Sets permission bits. Links are never changed or followed. Recursive changes use GNU
/// `chmod -R` when the server has it (it walks with file descriptors and skips the links
/// it meets), else an SFTP walk on raw byte paths that re-checks each entry with lstat
/// right before changing or listing it.
pub async fn chmod(core: &Arc<Core>, host_id: &str, paths: &[String], mode: u32, recursive: bool) -> Result<()> {
    if mode > 0o7777 {
        return Err(invalid("Invalid permission bits"));
    }
    let paths = expand_all(core, host_id, paths).await?;
    let (conn, s) = session(core, host_id).await?;
    let mut targets = Vec::new();
    let mut has_dir = false;
    for p in &paths {
        let m = s.symlink_metadata(p.clone()).await.map_err(|e| Error::Sftp(format!("{p}: {e}")))?;
        if !m.file_type().is_symlink() {
            has_dir |= m.file_type().is_dir();
            targets.push(p.clone());
        }
    }
    let mut done = 0;
    if recursive
        && has_dir
        && let Some(quoted) = shell_paths(&s, &targets).await
    {
        done = with_gnu(
            &conn,
            "chmod",
            |args| {
                // `0` + four digits: GNU chmod then sets set-group-ID on folders exactly as
                // asked (with three or four digits it keeps the folder's current one), like
                // SETSTAT. Newer chmod follows linked folders named on the command line
                // unless told -P.
                let args = format!("-- 0{mode:04o} {args}");
                format!("if chmod --help 2>/dev/null | grep -q -- '^ *-P'; then chmod -R -P {args}; else chmod -R {args}; fi")
            },
            &quoted,
        )
        .await?;
    }
    let mut walk = Walk::default();
    for p in &targets[done..] {
        let mut stack = vec![SftpString::from(p.as_str())];
        while let Some(cur) = stack.pop() {
            let meta = s.symlink_metadata(cur.clone()).await.map_err(|e| Error::Sftp(format!("{cur}: {e}")))?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let attrs = FileAttributes { permissions: Some(mode), ..FileAttributes::empty() };
            s.set_metadata(cur.clone(), attrs).await.map_err(|e| Error::Sftp(format!("{cur}: {e}")))?;
            if recursive && meta.file_type().is_dir() {
                if !s.symlink_metadata(cur.clone()).await.is_ok_and(|m| m.file_type().is_dir()) {
                    return Err(Error::Sftp(format!("{cur} changed while its permissions were being set")));
                }
                let items = read_dir_capped(&conn, cur.clone()).await.map_err(|e| Error::Sftp(format!("{cur}: {e}")))?;
                walk.step(items.len() + 1)?;
                for e in items {
                    stack.push(cur.join(e.file_name()));
                }
            }
        }
    }
    Ok(())
}

/// Creates `link` pointing at `target`. OpenSSH's sftp-server (nearly every server out
/// there) reads SSH_FXP_SYMLINK's two paths in the opposite order to the draft spec, so
/// the arguments are sent in OpenSSH order.
pub async fn symlink(core: &Arc<Core>, host_id: &str, target: &str, link: &str) -> Result<()> {
    // The target is stored as typed (a relative or `~` target means something on the server).
    let link = &expand(core, host_id, link).await?;
    let (_, s) = session(core, host_id).await?;
    if s.symlink_metadata(link.to_string()).await.is_ok() {
        return Err(invalid("Something with that name already exists"));
    }
    s.symlink(target.to_string(), link.to_string()).await.map_err(|e| Error::Sftp(e.to_string()))
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextFile {
    pub path: String,
    pub content: String,
    pub size: u64,
    pub mtime: u64,
    pub binary: bool,
    pub truncated: bool,
    pub permissions: u32,
    /// The bytes weren't valid UTF-8: `content` has replacement characters, and saving it
    /// back would change the file (see `write_text_with`'s `force`).
    pub lossy: bool,
}

/// The UTF-8 check for saving reads the current file; bigger files skip it.
const UTF8_CHECK_MAX: u64 = 64 * 1024 * 1024;

pub async fn read_text(core: &Arc<Core>, host_id: &str, path: &str, max_bytes: u64) -> Result<TextFile> {
    let path = &expand(core, host_id, path).await?;
    let (_, s) = session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    if meta.file_type().is_dir() {
        return Err(invalid("That is a folder"));
    }
    let size = meta.size.unwrap_or(0);
    let mut f = s.open(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    let want = size.min(max_bytes) as usize;
    let mut buf = Vec::with_capacity(want);
    let mut chunk = vec![0u8; 256 * 1024];
    while buf.len() < want {
        let n = f.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let take = n.min(want - buf.len());
        buf.extend_from_slice(&chunk[..take]);
    }
    let binary = buf.iter().take(8192).any(|&b| b == 0);
    let truncated = size > max_bytes;
    Ok(TextFile {
        path: path.into(),
        content: if binary { String::new() } else { String::from_utf8_lossy(&buf).into_owned() },
        size,
        mtime: meta.mtime.unwrap_or(0) as u64,
        binary,
        truncated,
        permissions: meta.permissions.unwrap_or(0) & 0o7777,
        lossy: !binary && is_lossy(&buf, truncated),
    })
}

/// True when the bytes aren't valid UTF-8. A multi-byte character cut off by truncation
/// at the very end doesn't count.
fn is_lossy(buf: &[u8], truncated: bool) -> bool {
    match std::str::from_utf8(buf) {
        Ok(_) => false,
        Err(e) => !(truncated && e.error_len().is_none()),
    }
}

/// Reads up to `max_bytes` as base64 (image previews).
pub async fn read_base64(core: &Arc<Core>, host_id: &str, path: &str, max_bytes: u64) -> Result<String> {
    let path = &expand(core, host_id, path).await?;
    let (_, s) = session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await?;
    if meta.size.unwrap_or(0) > max_bytes {
        return Err(invalid("The file is too large to preview"));
    }
    // the size above is the server's word: read no more than the limit anyway
    let buf = read_prefix(&s, path, max_bytes + 1).await?;
    if buf.len() as u64 > max_bytes {
        return Err(invalid("The file is too large to preview"));
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(buf))
}

/// Reads at most `max` bytes from the start of a remote file.
pub async fn read_prefix(s: &SftpSession, path: &str, max: u64) -> Result<Vec<u8>> {
    let f = s.open(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).await?;
    Ok(buf)
}

/// Writes a text file. `expected_mtime` guards against overwriting someone else's
/// change. Without sudo the write is atomic (temp file + rename, permissions kept).
/// Refuses to overwrite a file that isn't valid UTF-8 (see `write_text_with`).
pub async fn write_text(core: &Arc<Core>, host_id: &str, path: &str, content: &str, expected_mtime: Option<u64>, sudo: bool) -> Result<u64> {
    write_text_with(core, host_id, path, content, expected_mtime, sudo, false).await
}

/// Like [`write_text`]. `force` allows replacing a file whose current bytes aren't valid
/// UTF-8 (the editor showed it with replacement characters, so saving changes it).
///
/// Saving through a symlink writes the file it points at; the link stays a link.
pub async fn write_text_with(
    core: &Arc<Core>,
    host_id: &str,
    path: &str,
    content: &str,
    expected_mtime: Option<u64>,
    sudo: bool,
    force: bool,
) -> Result<u64> {
    let path = &expand(core, host_id, path).await?;
    let (conn, s) = session(core, host_id).await?;
    let existing = s.metadata(path.to_string()).await.ok();
    if let (Some(exp), Some(m)) = (expected_mtime, existing.as_ref())
        && m.mtime.unwrap_or(0) as u64 != exp
    {
        return Err(Error::Conflict);
    }
    if !force
        && let Some(m) = existing.as_ref()
        && m.file_type().is_file()
        && m.size.unwrap_or(0) <= UTF8_CHECK_MAX
        && let Ok(bytes) = read_prefix(&s, path, UTF8_CHECK_MAX + 1).await
        && bytes.len() as u64 <= UTF8_CHECK_MAX
        && std::str::from_utf8(&bytes).is_err()
    {
        return Err(invalid("This file isn't UTF-8; saving would change it"));
    }
    if sudo {
        let target = sudo_target(&conn, &s, path).await?;
        // mktemp makes a private (0600) file with an unpredictable name.
        let mk = conn.exec_sh("mktemp \"${TMPDIR:-/tmp}/.wm-edit.XXXXXXXXXX\"", None, Duration::from_secs(20), 4096).await?;
        let tmp = mk.stdout_str().trim().to_string();
        if !mk.ok() || !tmp.starts_with('/') {
            return Err(Error::Other(format!("could not create a temporary file: {}", mk.stderr_str().trim())));
        }
        let written = async {
            let mut f = s.open_with_flags(tmp.clone(), OpenFlags::WRITE | OpenFlags::TRUNCATE).await?;
            f.write_all(content.as_bytes()).await?;
            f.shutdown().await?;
            Ok::<(), Error>(())
        }
        .await;
        if let Err(e) = written {
            let _ = s.remove_file(tmp).await;
            return Err(e);
        }
        let cmd = sudo_write_script(&tmp, &target);
        let out = sudo_exec(core, &conn, &cmd).await;
        let _ = s.remove_file(tmp).await;
        let out = out?;
        if !out.ok() {
            return Err(Error::Other(format!("sudo failed: {}", out.stderr_str().trim())));
        }
    } else {
        let target = real_target(&s, path).await;
        let dir = parent_remote(&target);
        let name = crate::sanitize::file_name_remote(&target);
        let tmp = join_remote(&dir, &format!(".{name}.wm-{}", &crate::model::new_id()[..8]));
        let mode = s.metadata(target.clone()).await.ok().and_then(|m| m.permissions).map(|p| p & 0o7777);
        match write_file(&s, &tmp, content.as_bytes(), mode).await {
            Ok(()) => {
                if !replace(&s, &tmp, &target).await? {
                    let _ = s.remove_file(tmp).await;
                    return Err(Error::Sftp("could not replace the file".into()));
                }
            }
            // The folder may be read-only while the file itself is writable.
            Err(_) => {
                let mut f = s.open_with_flags(target.clone(), OpenFlags::WRITE | OpenFlags::TRUNCATE | OpenFlags::CREATE).await?;
                f.write_all(content.as_bytes()).await?;
                f.shutdown().await?;
            }
        }
    }
    let m = s.metadata(path.to_string()).await?;
    Ok(m.mtime.unwrap_or(0) as u64)
}

/// The root half of a sudo save: copies `tmp` into `target`, then removes `tmp`.
/// Writing into the existing file keeps its owner and mode. Never through a link:
/// [`sudo_target`] checked the folders above, GNU dd refuses a link when it opens the
/// file (`oflag=nofollow`), and elsewhere `[ -L ]` checks right before `cat`.
///
/// One line, no backslashes: it is quoted for the login shell twice (sudo's `sh -c`
/// inside exec's), and csh refuses a newline inside quotes.
fn sudo_write_script(tmp: &str, target: &str) -> String {
    format!(
        "p={p}; t={t}; \
         if [ -L \"$p\" ]; then echo \"$p became a link, so it was not written\" >&2; r=3; \
         elif dd if=/dev/null of=/dev/null oflag=nofollow status=none 2>/dev/null; then dd if=\"$t\" of=\"$p\" oflag=nofollow conv=fsync status=none; r=$?; \
         else cat -- \"$t\" > \"$p\"; r=$?; fi; \
         rm -f -- \"$t\"; exit $r",
        t = shell_quote(tmp),
        p = shell_quote(target)
    )
}

/// Where a sudo save may write as root, after checking that nobody else can redirect it.
///
/// Root writing to a path another user can change is the sudoedit hole (CVE-2015-5602):
/// they swap the file, or a folder above it, for a link to /etc/shadow at the right
/// moment. So the file must not be a link, the folders above it are resolved, and each
/// must belong to root or to us and be writable by nobody else (a sticky folder like
/// /tmp is fine when what's inside it belongs to root or us).
async fn sudo_target(conn: &Connection, s: &SftpSession, path: &str) -> Result<String> {
    if crate::sanitize::is_traversal(crate::sanitize::file_name_remote(path)) || !path.starts_with('/') {
        return Err(invalid("Open the file by its full path to save it with sudo"));
    }
    // A link (sites-enabled/*, /etc/resolv.conf, alternatives) is resolved here, once, as
    // the user who opened it. The checks below are about the file it points at, and that
    // file is written with nofollow, so changing the link later can't redirect the write.
    let path = match s.symlink_metadata(path.to_string()).await {
        Ok(m) if m.file_type().is_symlink() => s.canonicalize(path.to_string()).await.map_err(|e| Error::Sftp(format!("{}: {}", display_name(path).0, sftp_err(e))))?.to_string(),
        _ => path.to_string(),
    };
    let path = path.as_str();
    let name = crate::sanitize::file_name_remote(path);
    let current = s.symlink_metadata(path.to_string()).await.ok();
    if let Some(m) = &current {
        if m.file_type().is_symlink() {
            return Err(Error::Other(format!("{} changed while saving", display_name(path).0)));
        }
        if !m.file_type().is_file() {
            return Err(invalid(format!("{} isn't a regular file", display_name(path).0)));
        }
    }
    let id = conn.exec_sh("id -u", None, Duration::from_secs(20), 256).await?;
    // the last line: a chatty shell startup file may print before it
    let me: u32 = id.stdout_str().lines().last().unwrap_or("").trim().parse().map_err(|_| Error::Other("could not tell which user you are on the server (id -u failed)".into()))?;
    let dir = s.canonicalize(parent_remote(path)).await.map_err(sftp_err)?.to_string();
    let target = join_remote(&dir, name);
    let trusted = |uid: Option<u32>| uid.is_some_and(|u| u == 0 || u == me);
    // the owner of what is inside the folder being checked
    let mut below = current.as_ref().and_then(|m| m.uid);
    let mut d = dir;
    for _ in 0..256 {
        let m = s.symlink_metadata(d.clone()).await.map_err(|e| Error::Sftp(format!("{d}: {e}")))?;
        let shown = display_name(&d).0;
        if !m.file_type().is_dir() {
            return Err(Error::Other(format!("{shown} changed while saving")));
        }
        if !trusted(m.uid) {
            return Err(invalid(format!("Not saved: {shown} belongs to another user, who could redirect a write as root. Save it from a terminal if you're sure.")));
        }
        let perm = m.permissions.unwrap_or(0o777);
        if perm & 0o022 != 0 && !(perm & 0o1000 != 0 && trusted(below)) {
            return Err(invalid(format!("Not saved: other users can change {shown}, so writing there as root isn't safe. Save it from a terminal if you're sure.")));
        }
        if d == "/" {
            return Ok(target);
        }
        below = m.uid;
        d = parent_remote(&d);
    }
    Err(Error::Other("the folder is nested too deep".into()))
}

/// The file a save should replace: the path itself, or for a symlink the file it points
/// at (so the link survives). A dangling link resolves to itself: writing in place
/// then creates its target.
pub async fn real_target(s: &SftpSession, path: &str) -> String {
    match s.symlink_metadata(path.to_string()).await {
        Ok(m) if m.file_type().is_symlink() => s.canonicalize(path.to_string()).await.map(|p| p.to_string()).unwrap_or_else(|_| path.to_string()),
        _ => path.to_string(),
    }
}

/// Creates a new file (it must not exist yet) and writes `data`. It is created owner-only
/// (0600) so the content is never readable by others, then given `mode` when set: on the
/// open handle (FSETSTAT), since by path a link swapped in could aim the chmod elsewhere.
pub async fn write_file(s: &SftpSession, path: &str, data: &[u8], mode: Option<u32>) -> Result<()> {
    let attrs = FileAttributes { permissions: Some(0o600), ..FileAttributes::empty() };
    let mut f = s.open_with_flags_and_attributes(path.to_string(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE, attrs).await?;
    let res = async {
        f.write_all(data).await?;
        f.flush().await?;
        if let Some(m) = mode {
            let _ = f.set_metadata(FileAttributes { permissions: Some(m), ..FileAttributes::empty() }).await;
        }
        f.shutdown().await?;
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = res {
        let _ = s.remove_file(path.to_string()).await;
        return Err(e);
    }
    Ok(())
}

/// Replaces `dst` with `src`: posix-rename when the server has it, else a plain rename,
/// else `dst` is moved aside first and put back if the move fails.
///
/// `Ok(true)`: replaced. `Ok(false)`: nothing changed (`dst` intact, `src` still there,
/// so the caller may remove `src`). `Err`: `dst` could not be restored; the message says
/// where both copies are, and `src` must be kept.
pub async fn replace(s: &SftpSession, src: &str, dst: &str) -> Result<bool> {
    if let Ok(true) = s.posix_rename(src.to_string(), dst.to_string()).await {
        return Ok(true);
    }
    if s.rename(src.to_string(), dst.to_string()).await.is_ok() {
        return Ok(true);
    }
    let backup = join_remote(&parent_remote(dst), &format!(".{}.wm-bak-{}", crate::sanitize::file_name_remote(dst), &crate::model::new_id()[..8]));
    if s.rename(dst.to_string(), backup.clone()).await.is_err() {
        return Ok(false);
    }
    if s.rename(src.to_string(), dst.to_string()).await.is_ok() {
        let _ = s.remove_file(backup).await;
        return Ok(true);
    }
    if s.rename(backup.clone(), dst.to_string()).await.is_ok() {
        return Ok(false);
    }
    // Not an SFTP error on purpose: transfers retry those, and a retry would leave the
    // backup behind. This needs a person to look.
    Err(Error::Other(format!("could not move the new copy into place: the original is now {backup} and the new copy {src}")))
}

/// Runs a command with sudo: passwordless first, otherwise asks for the password in the
/// secure prompt and feeds it on stdin (`sudo -S`). The password is never stored.
pub async fn sudo_exec(core: &Arc<Core>, conn: &Connection, cmd: &str) -> Result<ExecOutput> {
    let inner = format!("sh -c {}", shell_quote(cmd));
    let out = conn.exec_sh(&format!("sudo -n {inner}"), None, Duration::from_secs(120), 1 << 20).await?;
    if out.ok() {
        return Ok(out);
    }
    if !sudo_wants_password(&out.stderr_str()) {
        return Ok(out);
    }
    let mut error = None;
    for _ in 0..3 {
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "sudo".into(),
            title: format!("sudo on {}", conn.label),
            host: None,
            user: Some(conn.details.lock().unwrap().user.clone()),
            key_name: None,
            instructions: "Your sudo password is sent to the server once and never saved.".into(),
            fields: vec![PromptField { label: "Password".into(), echo: false }],
            can_remember: false,
            error: error.clone(),
            server_message: None,
            tr: crate::texts::Texts::new()
                .with("title", "core.sudo.title", &[("host", &conn.label)])
                .with("instructions", "core.sudo.instructions", &[])
                .with("field.0", "core.field.password", &[])
                .with("error", "core.sudo.wrong", &[]),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let mut input = ans.answers.first().map(|s| s.as_bytes().to_vec()).unwrap_or_default();
        input.push(b'\n');
        let out = conn.exec_sh(&format!("sudo -S -p '' {inner}"), Some(&input), Duration::from_secs(120), 1 << 20).await?;
        zeroize::Zeroize::zeroize(&mut input);
        if out.ok() || !sudo_rejected_password(&out.stderr_str()) {
            return Ok(out);
        }
        error = Some("Wrong password".into());
    }
    Err(Error::Auth("sudo password rejected".into()))
}

/// sudo's own "I need a password" (with -n), told apart from anything the command printed
/// (our messages name the file, and a path can contain "password").
fn sudo_wants_password(stderr: &str) -> bool {
    stderr.lines().map(str::trim).any(|l| l.starts_with("sudo:") && ["a password is required", "a terminal is required", "no tty present"].iter().any(|m| l.contains(m)))
}

/// sudo's own "wrong password" after `-S`.
fn sudo_rejected_password(stderr: &str) -> bool {
    stderr.lines().map(str::trim).any(|l| l == "Sorry, try again." || (l.starts_with("sudo:") && l.contains("incorrect password")))
}

/// SHA-256 of a remote file, computed on the server.
pub async fn checksum(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    let path = &expand(core, host_id, path).await?;
    let conn = core.ssh.get(core, host_id).await?;
    // `./` and `--`: a name starting with '-' is never an option, whichever tool runs
    let q = shell_quote(&dash_safe(path));
    let out = conn.exec_sh(&format!("sha256sum -- {q} 2>/dev/null || shasum -a 256 -- {q} 2>/dev/null || openssl dgst -sha256 -r -- {q}"), None, Duration::from_secs(600), 4096).await?;
    let text = out.stdout_str();
    let hex = text.split_whitespace().next().unwrap_or("").trim_start_matches('\\').to_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err(Error::Other("the server can't compute SHA-256 (no sha256sum, shasum or openssl)".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_forms_compare_equal() {
        for (a, b) in [("/home/me/", "/home/me"), ("/home/me/.", "/home/me"), ("/home/me//", "/home/me"), ("/", ""), ("//", ""), ("/.", ""), ("", "")] {
            assert_eq!(normalize_dir(a), b, "{a:?}");
        }
        assert_eq!(tilde_rest("~"), Some(""));
        assert_eq!(tilde_rest("~/a/b"), Some("a/b"));
        assert_eq!(tilde_rest("~user/x"), None);
        assert_eq!(join_tilde("/home/me", ""), "/home/me");
        assert_eq!(join_tilde("/home/me", "/x"), "/home/me/x");
    }

    /// An in-process SFTP server: `total` entries in batches of 1000, then end of folder
    /// (None: a hostile server that never ends).
    struct Lister {
        total: Option<usize>,
        sent: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl russh_sftp::server::Handler for Lister {
        type Error = russh_sftp::protocol::StatusCode;

        fn unimplemented(&self) -> Self::Error {
            russh_sftp::protocol::StatusCode::OpUnsupported
        }

        async fn init(&mut self, _: u32, _: std::collections::HashMap<String, String>) -> std::result::Result<russh_sftp::protocol::Version, Self::Error> {
            Ok(russh_sftp::protocol::Version::new())
        }

        async fn opendir(&mut self, id: u32, _: SftpString) -> std::result::Result<russh_sftp::protocol::Handle, Self::Error> {
            Ok(russh_sftp::protocol::Handle { id, handle: "h".into() })
        }

        async fn readdir(&mut self, id: u32, _: russh_sftp::protocol::SftpHandle) -> std::result::Result<russh_sftp::protocol::Name, Self::Error> {
            use std::sync::atomic::Ordering;
            let from = self.sent.load(Ordering::SeqCst);
            let to = self.total.map_or(from + 1000, |t| t.min(from + 1000));
            if from >= to {
                return Err(russh_sftp::protocol::StatusCode::Eof);
            }
            self.sent.store(to, Ordering::SeqCst);
            let files = (from..to).map(|i| russh_sftp::protocol::File::new(format!("file-{i}"), FileAttributes::empty())).collect();
            Ok(russh_sftp::protocol::Name { id, files })
        }

        async fn close(&mut self, id: u32, _: russh_sftp::protocol::SftpHandle) -> std::result::Result<russh_sftp::protocol::Status, Self::Error> {
            Ok(russh_sftp::protocol::Status { id, status_code: russh_sftp::protocol::StatusCode::Ok, error_message: String::new(), language_tag: String::new() })
        }
    }

    async fn list_from(total: Option<usize>) -> (std::result::Result<Option<Vec<DirItem>>, SftpError>, usize) {
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        russh_sftp::server::run(theirs, Lister { total, sent: sent.clone() }).await;
        let raw = RawSftpSession::new(ours);
        raw.init().await.unwrap();
        let r = read_dir_raw(&raw, &SftpString::from("/srv")).await;
        (r, sent.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Idle listing channels are closed (they hold a server session slot); busy ones and
    /// remembered refusals stay.
    #[tokio::test]
    async fn idle_listing_channels_are_closed() {
        let idle = LISTER_IDLE;
        assert!(reapable(true, false, 0, Duration::ZERO, idle), "connection gone");
        assert!(reapable(false, true, 0, idle, idle), "open and idle");
        assert!(!reapable(false, true, 1, idle * 2, idle), "in use");
        assert!(!reapable(false, true, 0, idle / 2, idle), "used recently");
        assert!(!reapable(false, false, 0, idle * 10, idle), "a refusal is remembered");
        // a slot whose connection is gone: reaped, and its channel really closed
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        russh_sftp::server::run(theirs, Lister { total: Some(3), sent: Arc::default() }).await;
        let raw = Arc::new(RawSftpSession::new(ours));
        raw.init().await.unwrap();
        listers().push(ListerSlot { conn: Weak::new(), raw: Some(raw.clone()), busy: 0, last_used: std::time::Instant::now() });
        reap_listers(idle);
        assert!(!listers().iter().any(|s| s.raw.as_ref().is_some_and(|r| Arc::ptr_eq(r, &raw))));
        assert!(raw.opendir("/srv").await.is_err(), "closed");
    }

    /// A server that answers READDIR forever: the listing stops just past the cap
    /// instead of growing without end; an honest one is read to its end.
    #[tokio::test]
    async fn an_endless_listing_stops_at_the_cap() {
        let (r, sent) = list_from(None).await;
        assert!(r.unwrap().is_none(), "past the cap");
        assert!(sent <= MAX_DIR_ENTRIES + 1000, "read {sent} entries");
        let (r, _) = list_from(Some(2500)).await;
        let items = r.unwrap().expect("within the cap");
        assert_eq!(items.len(), 2500);
        assert_eq!(items[2499].file_name(), "file-2499");
    }

    /// A server whose every readlink is slow.
    struct SlowLinks;

    impl russh_sftp::server::Handler for SlowLinks {
        type Error = russh_sftp::protocol::StatusCode;

        fn unimplemented(&self) -> Self::Error {
            russh_sftp::protocol::StatusCode::OpUnsupported
        }

        async fn init(&mut self, _: u32, _: std::collections::HashMap<String, String>) -> std::result::Result<russh_sftp::protocol::Version, Self::Error> {
            Ok(russh_sftp::protocol::Version::new())
        }

        async fn readlink(&mut self, id: u32, path: SftpString) -> std::result::Result<russh_sftp::protocol::Name, Self::Error> {
            tokio::time::sleep(Duration::from_millis(40)).await;
            Ok(russh_sftp::protocol::Name { id, files: vec![russh_sftp::protocol::File::dummy(format!("{path}-target"))] })
        }

        async fn stat(&mut self, id: u32, _: SftpString) -> std::result::Result<russh_sftp::protocol::Attrs, Self::Error> {
            Ok(russh_sftp::protocol::Attrs { id, attrs: FileAttributes::empty() })
        }
    }

    /// Link lookups that run out of time leave the rest without a target; the listing
    /// itself still comes back, on time.
    #[tokio::test]
    async fn slow_link_lookups_dont_fail_the_listing() {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        russh_sftp::server::run(theirs, SlowLinks).await;
        let s = SftpSession::new(ours).await.unwrap();
        let mut entries: Vec<FileEntry> = (0..100).map(|i| entry_from(&format!("l{i}"), &FileAttributes::empty())).collect();
        let links = (0..100).map(|i| (i, SftpString::from(format!("/d/l{i}")))).collect();
        let t0 = std::time::Instant::now();
        resolve_links(&s, &mut entries, links, Duration::from_millis(400)).await;
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        let resolved = entries.iter().filter(|e| e.link_target.is_some()).count();
        assert!(resolved > 0 && resolved < 100, "{resolved} resolved");
        assert!(entries.iter().flat_map(|e| &e.link_target).all(|t| t.ends_with("-target")));
    }

    #[test]
    fn long_selections_are_split_into_short_commands() {
        let args: Vec<String> = (0..3000).map(|i| shell_quote(&format!("/srv/data/some-long-file-name-{i:05}.log"))).collect();
        let chunks = chunk_args(&args, ARGS_CHUNK);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), args.len(), "every path once, in order");
        assert!(chunks.iter().all(|c| c.join(" ").len() <= ARGS_CHUNK));
        assert_eq!(chunks.concat(), args);
        // one huge word still goes, alone
        let big = vec!["x".repeat(ARGS_CHUNK * 2), "y".into()];
        assert_eq!(chunk_args(&big, ARGS_CHUNK).len(), 2);
        assert!(chunk_args(&[], ARGS_CHUNK).is_empty());
    }

    /// Only a real shell prints the marker; a server that echoes the command it got
    /// (`command="echo $SSH_ORIGINAL_COMMAND"`) or runs sftp-server prints nothing like it.
    #[cfg(unix)]
    #[test]
    fn the_marker_proves_a_shell_ran_the_command() {
        let (print, whole) = sentinel();
        let script = format!("{print} && true");
        assert!(!script.contains(&whole), "the command never holds the marker itself");
        let out = |stdout: &[u8]| ExecOutput { stdout: stdout.to_vec(), stderr: vec![], code: Some(0) };
        let ran = std::process::Command::new("sh").arg("-c").arg(&script).output().unwrap();
        assert!(printed(&out(&ran.stdout), &whole));
        // chatty startup files may print first
        assert!(printed(&out(format!("Welcome!\n{whole}\n").as_bytes()), &whole));
        assert!(!printed(&out(b""), &whole), "sftp-server: exit 0, no output");
        assert!(!printed(&out(format!("sh -c {}\n", shell_quote(&script)).as_bytes()), &whole), "an echoed command");
        assert_ne!(sentinel().1, whole, "random per call");
    }

    #[test]
    fn relative_paths_never_look_like_options() {
        assert_eq!(dash_safe("-rf"), "./-rf");
        assert_eq!(dash_safe("a b"), "./a b");
        assert_eq!(dash_safe("/srv/-x"), "/srv/-x");
        assert_eq!(dash_safe("./x"), "./x");
    }

    /// The script sudo runs, run here as ourselves: it writes in place (mode kept),
    /// never through a link, and always removes the temporary file.
    #[cfg(unix)]
    #[test]
    fn sudo_write_keeps_the_file_and_never_follows_links() {
        use std::os::unix::fs::PermissionsExt;
        // one line without backslashes: csh refuses newlines in quotes
        let sample = sudo_write_script("/tmp/.wm-edit.x", "/etc/it's");
        assert!(!sample.contains('\n') && !sample.contains('\\'), "{sample}");
        // run it as sudo_exec does, under each login shell there is (without sudo)
        for outer in ["sh", "fish", "tcsh", "csh"] {
            if std::process::Command::new(outer).arg("-c").arg("true").output().is_err() {
                continue;
            }
            let d = tempfile::tempdir().unwrap();
            let run = |tmp: &std::path::Path, target: &std::path::Path| {
                let cmd = sudo_write_script(&tmp.display().to_string(), &target.display().to_string());
                let inner = format!("env sh -c {}", shell_quote(&cmd));
                std::process::Command::new(outer).arg("-c").arg(format!("sh -c {}", shell_quote(&inner))).output().unwrap()
            };
            let target = d.path().join("it's a \"file\"");
            std::fs::write(&target, "old content, longer than the new one\n").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
            let tmp = d.path().join("tmp1");
            std::fs::write(&tmp, "new\n").unwrap();
            let out = run(&tmp, &target);
            assert!(out.status.success(), "{outer}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n", "{outer}");
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o640);
            assert!(!tmp.exists());
            // a link in place of the file: refused, and what it points at is untouched
            let victim = d.path().join("victim");
            std::fs::write(&victim, "precious\n").unwrap();
            let link = d.path().join("link");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            let tmp = d.path().join("tmp2");
            std::fs::write(&tmp, "evil\n").unwrap();
            let out = run(&tmp, &link);
            assert!(!out.status.success(), "{outer}");
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious\n");
            assert!(!tmp.exists());
        }
    }

    #[test]
    fn only_sudo_itself_asks_for_a_password() {
        assert!(sudo_wants_password("sudo: a password is required\n"));
        assert!(sudo_wants_password("sudo: a terminal is required to read the password; either use the -S option\n"));
        assert!(sudo_wants_password("sudo: no tty present and no askpass program specified\n"));
        // the command's own output, or our message naming a file, isn't sudo asking
        assert!(!sudo_wants_password("/etc/password-policy.conf became a link, so it was not written\n"));
        assert!(!sudo_wants_password("cat: /srv/password: Permission denied\n"));
        assert!(sudo_rejected_password("Sorry, try again.\nsudo: 3 incorrect password attempts\n"));
        assert!(!sudo_rejected_password("dd: /srv/incorrect password.txt: No space left on device\n"));
    }
}
