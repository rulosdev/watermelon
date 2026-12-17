//! The transfer queue: downloads, uploads and server-to-server copies.
//!
//! Each queued item (a file or a folder) is a job. Jobs run side by side (bounded),
//! and inside a job several files stream at once. Every file goes through a temporary
//! `name.<tag>.wm-part` (created exclusively, owner-only, never through a link) and is
//! renamed into place at the end, so an interrupted transfer never leaves a half-written
//! file and nobody can plant a file or link where the part goes. Large files can resume
//! from the bytes already there: a small marker next to the part records which source
//! (size and modification time) it came from and which part is ours; a part from
//! anything else, or one that isn't a private regular file, starts over.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use russh_sftp::client::SftpSession;
use russh_sftp::client::fs::File as SftpFile;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Notify, Semaphore};

use crate::core::Core;
use crate::error::{Error, Result, invalid};
use crate::events::{Event, TransferInfo};
use crate::model::{Id, new_id, now_ms};
use crate::prompts::{Choice, ChoicePrompt};
use crate::sanitize::{display_name, display_raw_name, file_name_remote, is_safe_component, is_traversal, is_unsafe_char, join_remote, parent_remote};

const CHUNK: usize = 1024 * 1024;
const MAX_ATTEMPTS: u32 = 5;
const MAX_RUNNING_JOBS: usize = 3;
/// Smaller files always copy from the start (no resume marker to write and clean up).
const RESUME_MIN: u64 = 8 * 1024 * 1024;
/// Most entries (files, folders and skipped ones) one job may plan, and the most time
/// its listings may take: a hostile server can present folders without end.
const MAX_JOB_ENTRIES: usize = 500_000;
const PLAN_DEADLINE: Duration = Duration::from_secs(3600);
/// Resume markers are one short line.
const MARKER_MAX: u64 = 1024;

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferRequest {
    /// Source host for downloads and server-to-server; destination host for uploads.
    pub host_id: Id,
    /// "upload" | "download" | "remote"
    pub direction: String,
    pub sources: Vec<String>,
    pub dest_dir: String,
    /// Destination host for "remote".
    pub dest_host_id: Option<Id>,
    /// Overrides the default conflict policy: "ask" | "overwrite" | "skip" | "rename" | "newer"
    pub conflict: Option<String>,
}

/// What a job remembers across its retries (automatic, and "Retry" in the UI).
#[derive(Default)]
struct Memo {
    /// The conflict policy in effect, once the user picked it: retries don't ask again.
    policy: Option<String>,
    /// Sources already copied completely: retries skip them (instead of finding them at
    /// the destination and treating them as conflicts).
    completed: HashSet<String>,
    /// Secret that names this job's part files, so a retry finds (and replaces) its own
    /// leftovers while nobody else can guess the names.
    part_key: Option<[u8; 16]>,
}

struct Job {
    id: String,
    req: TransferRequest,
    memo: Arc<Mutex<Memo>>,
    /// Entries left out (shown name and why), reported when the job ends.
    skipped: Mutex<Vec<String>>,
    dest_label: Option<String>,
    source: String,
    name: String,
    host_label: String,
    state: Mutex<String>,
    done: AtomicU64,
    total: AtomicU64,
    files_done: AtomicU64,
    files_total: AtomicU64,
    paused: AtomicBool,
    cancel: AtomicBool,
    wake: Notify,
    attempts: AtomicU32,
    error: Mutex<Option<String>>,
    checksum_ok: Mutex<Option<bool>>,
    started_at: Mutex<Option<i64>>,
    finished_at: Mutex<Option<i64>>,
    /// (time, bytes) samples for the speed estimate.
    samples: Mutex<VecDeque<(Instant, u64)>>,
    /// Our user id on the upload server, found once per job (see [`remote_uid`]).
    remote_uid: tokio::sync::OnceCell<Option<u32>>,
}

impl Job {
    fn info(&self) -> TransferInfo {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let speed = self.speed();
        let state = self.state.lock().unwrap().clone();
        TransferInfo {
            id: self.id.clone(),
            host_id: self.req.host_id.clone(),
            host_label: self.host_label.clone(),
            direction: self.req.direction.clone(),
            name: self.name.clone(),
            source: self.source.clone(),
            dest: self.req.dest_dir.clone(),
            dest_host_id: self.req.dest_host_id.clone().filter(|_| self.req.direction == "remote"),
            dest_host_label: self.dest_label.clone(),
            state: state.clone(),
            bytes_done: done,
            bytes_total: total,
            files_done: self.files_done.load(Ordering::Relaxed),
            files_total: self.files_total.load(Ordering::Relaxed),
            speed_bps: if state == "running" { speed } else { 0.0 },
            eta_secs: if speed > 1.0 && total > done && state == "running" { Some((total - done) as f64 / speed) } else { None },
            error: self.error.lock().unwrap().clone(),
            started_at: *self.started_at.lock().unwrap(),
            finished_at: *self.finished_at.lock().unwrap(),
            checksum_ok: *self.checksum_ok.lock().unwrap(),
            attempts: self.attempts.load(Ordering::Relaxed),
        }
    }

    fn speed(&self) -> f64 {
        let mut s = self.samples.lock().unwrap();
        let now = Instant::now();
        s.push_back((now, self.done.load(Ordering::Relaxed)));
        while s.len() > 2 && now.duration_since(s.front().unwrap().0) > Duration::from_secs(3) {
            s.pop_front();
        }
        let (t0, b0) = *s.front().unwrap();
        let dt = now.duration_since(t0).as_secs_f64();
        if dt < 0.2 { 0.0 } else { (s.back().unwrap().1.saturating_sub(b0)) as f64 / dt }
    }

    fn set_state(&self, s: &str) {
        *self.state.lock().unwrap() = s.to_string();
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Leaves an entry out and reports it at the end. `shown` is already escaped.
    fn skip(&self, shown: String, why: &str) {
        log::warn!("skipping {shown}: {why}");
        self.skipped.lock().unwrap().push(format!("{shown} ({why})"));
    }

    /// The tag in this job's part file names for `dst`: secret, and the same on retries.
    fn part_tag(&self, dst: &str) -> String {
        use sha2::Digest;
        let key = *self.memo.lock().unwrap().part_key.get_or_insert_with(crate::crypto::random_bytes::<16>);
        let mut h = sha2::Sha256::new();
        h.update(key);
        h.update(dst.as_bytes());
        h.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect()
    }

    /// Blocks while paused. Errors when cancelled.
    async fn checkpoint(&self) -> Result<()> {
        loop {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            if !self.paused.load(Ordering::Relaxed) {
                return Ok(());
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), self.wake.notified()).await;
        }
    }
}

pub struct Engine {
    jobs: Mutex<Vec<Arc<Job>>>,
    slots: Arc<Semaphore>,
    limiter: Mutex<(Instant, f64)>,
    inhibitor: Mutex<Option<Inhibitor>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.release_inhibitor();
    }
}

/// What keeps the machine awake while transfers run.
enum Inhibitor {
    /// A helper process (see [`spawn_inhibitor`]).
    #[cfg(not(windows))]
    Process(std::process::Child),
    /// Windows: a thread holding the system awake.
    #[cfg(windows)]
    Thread(crate::win::KeepAwake),
}

impl Inhibitor {
    fn start() -> Option<Inhibitor> {
        #[cfg(not(windows))]
        return spawn_inhibitor().map(Inhibitor::Process);
        #[cfg(windows)]
        return crate::win::KeepAwake::start().map(Inhibitor::Thread);
    }

    /// Still holding: a helper process killed from outside isn't.
    fn alive(&mut self) -> bool {
        match self {
            #[cfg(not(windows))]
            Inhibitor::Process(c) => matches!(c.try_wait(), Ok(None)),
            #[cfg(windows)]
            Inhibitor::Thread(_) => true,
        }
    }

    fn release(self) {
        match self {
            #[cfg(not(windows))]
            Inhibitor::Process(mut c) => {
                let _ = c.kill();
                let _ = c.wait();
            }
            #[cfg(windows)]
            Inhibitor::Thread(t) => drop(t),
        }
    }
}

/// `systemd-inhibit … sleep infinity`, which holds a sleep/idle inhibitor lock while it
/// lives. On Linux it also gets SIGTERM if Watermelon dies without cleaning up.
#[cfg(not(windows))]
fn spawn_inhibitor() -> Option<std::process::Child> {
    let mut cmd = std::process::Command::new("systemd-inhibit");
    cmd.args(["--what=sleep:idle", "--who=Watermelon", "--why=File transfers in progress", "--mode=block", "sleep", "infinity"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl is async-signal-safe and touches nothing but the new process.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    cmd.spawn().ok()
}

/// How long to wait before sending `bytes` so the long-run rate stays at `rate_bps`.
/// `state` is (last call, seconds of transfer still owed). Owed time includes this chunk,
/// so a caller that waits the returned time and comes back is exactly on budget; idle
/// time pays the debt off but never builds up credit for a burst.
fn throttle_wait(state: &mut (Instant, f64), now: Instant, rate_bps: f64, bytes: usize) -> Duration {
    let elapsed = now.saturating_duration_since(state.0).as_secs_f64();
    state.0 = state.0.max(now);
    state.1 = (state.1 - elapsed).max(0.0) + bytes as f64 / rate_bps;
    Duration::from_secs_f64(state.1)
}

/// Read size per step: about a quarter second of data under a bandwidth limit, so
/// progress and pausing stay smooth even at very low limits.
fn chunk_for(limit_kbps: u32) -> usize {
    if limit_kbps == 0 { CHUNK } else { (limit_kbps as usize * 1024 / 4).clamp(4 * 1024, CHUNK) }
}

impl Default for Engine {
    fn default() -> Self {
        Engine { jobs: Mutex::new(Vec::new()), slots: Arc::new(Semaphore::new(MAX_RUNNING_JOBS)), limiter: Mutex::new((Instant::now(), 0.0)), inhibitor: Mutex::new(None) }
    }
}

#[derive(Clone, Debug)]
struct FileTask {
    src: String,
    dst: String,
    size: u64,
    mtime: Option<u32>,
    mode: Option<u32>,
    /// The item the user picked itself (not something found inside a folder): an upload
    /// may follow it if it is a link.
    top: bool,
    /// Uploads: the local file's device and inode when it was planned. The opened file
    /// must be that one, so a folder above it swapped for a link in between (to ~/.ssh,
    /// say) is caught, which O_NOFOLLOW on the last component alone can't do.
    ident: Option<(u64, u64)>,
}

impl Engine {
    pub fn list(&self) -> Vec<TransferInfo> {
        self.jobs.lock().unwrap().iter().map(|j| j.info()).collect()
    }

    fn find(&self, id: &str) -> Result<Arc<Job>> {
        self.jobs.lock().unwrap().iter().find(|j| j.id == id).cloned().ok_or_else(|| Error::NotFound("Transfer".into()))
    }

    pub fn pause(&self, core: &Core, id: &str) -> Result<()> {
        let j = self.find(id)?;
        if matches!(j.state.lock().unwrap().as_str(), "running" | "queued") {
            j.paused.store(true, Ordering::Relaxed);
            j.set_state("paused");
            core.emit(Event::Transfer(j.info()));
        }
        Ok(())
    }

    pub fn resume(&self, core: &Core, id: &str) -> Result<()> {
        let j = self.find(id)?;
        if j.paused.swap(false, Ordering::Relaxed) {
            j.set_state("running");
            j.wake.notify_waiters();
            core.emit(Event::Transfer(j.info()));
        }
        Ok(())
    }

    pub fn pause_all(&self, core: &Core) {
        let ids: Vec<String> = self.jobs.lock().unwrap().iter().map(|j| j.id.clone()).collect();
        for id in ids {
            let _ = self.pause(core, &id);
        }
    }

    pub fn cancel(&self, core: &Core, id: &str) -> Result<()> {
        let j = self.find(id)?;
        j.cancel.store(true, Ordering::Relaxed);
        j.paused.store(false, Ordering::Relaxed);
        j.wake.notify_waiters();
        if matches!(j.state.lock().unwrap().as_str(), "queued" | "paused") {
            j.set_state("cancelled");
            core.emit(Event::Transfer(j.info()));
        }
        Ok(())
    }

    pub fn clear_finished(&self) {
        self.jobs.lock().unwrap().retain(|j| matches!(j.state.lock().unwrap().as_str(), "queued" | "running" | "paused"));
    }

    pub fn cancel_all(&self) {
        for j in self.jobs.lock().unwrap().iter() {
            j.cancel.store(true, Ordering::Relaxed);
            j.wake.notify_waiters();
        }
    }

    pub fn active_count(&self) -> usize {
        self.jobs.lock().unwrap().iter().filter(|j| matches!(j.state.lock().unwrap().as_str(), "queued" | "running")).count()
    }

    /// Respects the global bandwidth limit (KiB/s, 0 = unlimited), shared by all streams.
    /// Waits in short slices so cancelling stays responsive.
    async fn throttle(&self, job: &Job, limit_kbps: u32, bytes: usize) {
        if limit_kbps == 0 {
            return;
        }
        let wait = {
            let mut l = self.limiter.lock().unwrap();
            throttle_wait(&mut l, Instant::now(), limit_kbps as f64 * 1024.0, bytes)
        };
        let until = Instant::now() + wait;
        while !job.cancelled() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            tokio::time::sleep(left.min(Duration::from_millis(250))).await;
        }
    }

    fn update_inhibitor(&self, keep_awake: bool) {
        let mut g = self.inhibitor.lock().unwrap();
        // One that died (killed from outside) is started again while still needed.
        if g.as_mut().is_some_and(|i| !i.alive()) {
            *g = None;
        }
        let want = keep_awake && self.active_count() > 0;
        match (want, g.is_some()) {
            (true, false) => *g = Inhibitor::start(),
            (false, true) => {
                if let Some(i) = g.take() {
                    i.release();
                }
            }
            _ => {}
        }
    }

    /// Ends the keep-awake helper (closing the app, switching profiles).
    pub fn release_inhibitor(&self) {
        if let Some(i) = self.inhibitor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            i.release();
        }
    }

    /// Queues one job per source. Returns the job ids.
    pub fn start(&self, core: &Arc<Core>, req: TransferRequest) -> Result<Vec<String>> {
        if !matches!(req.direction.as_str(), "upload" | "download" | "remote") {
            return Err(invalid("Unknown transfer direction"));
        }
        if req.sources.is_empty() {
            return Err(invalid("Nothing to transfer"));
        }
        if req.direction == "remote" && req.dest_host_id.is_none() {
            return Err(invalid("Pick the destination server"));
        }
        let host = core.host(&req.host_id)?;
        let dest_label = match &req.dest_host_id {
            Some(d) if req.direction == "remote" => Some(core.host(d).map(|h| h.label).unwrap_or_default()),
            _ => None,
        };
        let label = host.label.clone();
        let mut ids = Vec::new();
        for src in &req.sources {
            let job = self.spawn_job(core, TransferRequest { sources: vec![src.clone()], ..req.clone() }, dest_label.clone(), label.clone(), Default::default());
            ids.push(job);
        }
        Ok(ids)
    }

    fn spawn_job(&self, core: &Arc<Core>, req: TransferRequest, dest_label: Option<String>, label: String, memo: Arc<Mutex<Memo>>) -> String {
        let src = req.sources.first().cloned().unwrap_or_default();
        let name = if req.direction == "upload" {
            Path::new(&src).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| src.clone())
        } else {
            file_name_remote(&src).to_string()
        };
        {
            let src = &src;
            let job = Arc::new(Job {
                id: new_id(),
                req,
                memo,
                skipped: Mutex::new(Vec::new()),
                dest_label,
                source: src.clone(),
                name,
                host_label: label,
                state: Mutex::new("queued".into()),
                done: AtomicU64::new(0),
                total: AtomicU64::new(0),
                files_done: AtomicU64::new(0),
                files_total: AtomicU64::new(0),
                paused: AtomicBool::new(false),
                cancel: AtomicBool::new(false),
                wake: Notify::new(),
                attempts: AtomicU32::new(0),
                error: Mutex::new(None),
                checksum_ok: Mutex::new(None),
                started_at: Mutex::new(None),
                finished_at: Mutex::new(None),
                samples: Mutex::new(VecDeque::new()),
                remote_uid: tokio::sync::OnceCell::new(),
            });
            let _ = src;
            let id = job.id.clone();
            self.jobs.lock().unwrap().push(job.clone());
            core.emit(Event::Transfer(job.info()));
            let core2 = core.clone();
            tokio::spawn(async move { run_job(core2, job).await });
            id
        }
    }

    /// Re-queues a failed or cancelled job from where it stopped: files already copied are
    /// skipped and the conflict choice made earlier still applies.
    pub fn retry(&self, core: &Arc<Core>, id: &str) -> Result<String> {
        let j = self.find(id)?;
        if !matches!(j.state.lock().unwrap().as_str(), "failed" | "cancelled") {
            return Err(invalid("Only failed or cancelled transfers can be retried"));
        }
        // the hosts must still exist
        core.host(&j.req.host_id)?;
        self.jobs.lock().unwrap().retain(|x| x.id != id);
        Ok(self.spawn_job(core, j.req.clone(), j.dest_label.clone(), j.host_label.clone(), j.memo.clone()))
    }
}

async fn run_job(core: Arc<Core>, job: Arc<Job>) {
    let permit = core.transfers.slots.clone().acquire_owned().await;
    if job.cancelled() {
        job.set_state("cancelled");
        core.emit(Event::Transfer(job.info()));
        return;
    }
    if !job.paused.load(Ordering::Relaxed) {
        job.set_state("running");
    }
    *job.started_at.lock().unwrap() = Some(now_ms());
    let keep_awake = core.settings().transfers.keep_awake;
    core.transfers.update_inhibitor(keep_awake);

    // progress reporter
    let reporter = {
        let (core, job) = (core.clone(), job.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                core.emit(Event::Transfer(job.info()));
            }
        })
    };

    let result = loop {
        job.attempts.fetch_add(1, Ordering::Relaxed);
        match execute(&core, &job).await {
            Ok(()) => break Ok(()),
            Err(Error::Cancelled) => break Err(Error::Cancelled),
            Err(e) if retryable(&e) && job.attempts.load(Ordering::Relaxed) < MAX_ATTEMPTS => {
                let n = job.attempts.load(Ordering::Relaxed);
                *job.error.lock().unwrap() = Some(format!("{e} — retry {n}/{}", MAX_ATTEMPTS - 1));
                if let Some(c) = core.ssh.existing(&job.req.host_id).await {
                    c.reset_sftp().await;
                }
                tokio::time::sleep(Duration::from_secs(2u64.pow(n.min(4)))).await;
                if job.cancelled() {
                    break Err(Error::Cancelled);
                }
            }
            Err(e) => break Err(e),
        }
    };
    reporter.abort();
    drop(permit);
    *job.finished_at.lock().unwrap() = Some(now_ms());
    let skipped = std::mem::take(&mut *job.skipped.lock().unwrap());
    if !skipped.is_empty() {
        let shown: Vec<&str> = skipped.iter().take(5).map(String::as_str).collect();
        let (name, list) = (display_name(&job.name).0, format!("{}{}", shown.join(", "), if skipped.len() > shown.len() { ", …" } else { "" }));
        core.emit(Event::Notify {
            title: format!("{} item{} skipped in “{name}”", skipped.len(), if skipped.len() == 1 { "" } else { "s" }),
            body: format!("Not copied: {list}"),
            kind: "warning".into(),
            tr: crate::texts::Texts::new()
                .with("title", "core.transfer.skipped.title", &[("count", &skipped.len().to_string()), ("name", &name)])
                .with("body", "core.transfer.skipped.body", &[("list", &list)]),
        });
    }
    match result {
        Ok(()) => {
            *job.error.lock().unwrap() = None;
            job.set_state("done");
        }
        Err(Error::Cancelled) => job.set_state("cancelled"),
        Err(e) => {
            *job.error.lock().unwrap() = Some(e.to_string());
            job.set_state("failed");
        }
    }
    core.emit(Event::Transfer(job.info()));
    core.transfers.update_inhibitor(keep_awake);
}

fn retryable(e: &Error) -> bool {
    matches!(e, Error::Ssh(_) | Error::Connection(_) | Error::Timeout(_) | Error::Io(_)) || matches!(e, Error::Sftp(m) if !m.contains("denied") && !m.contains("No such"))
}

async fn execute(core: &Arc<Core>, job: &Arc<Job>) -> Result<()> {
    let settings = core.settings().transfers;
    let remembered = job.memo.lock().unwrap().policy.clone();
    let policy = remembered.or(job.req.conflict.clone()).unwrap_or(settings.conflict_default.clone());
    let parallel = settings.parallel_files as usize;
    match job.req.direction.as_str() {
        "download" => {
            let (conn, s) = crate::sftp::session(core, &job.req.host_id).await?;
            let src = crate::sftp::expand_with(&s, &job.source).await?;
            let dir = expand_local(&job.req.dest_dir);
            let tasks = plan_download(&conn, &s, &src, Path::new(&dir), &settings.exclude, job).await?;
            let (tasks, done) = skip_completed(job, tasks);
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Local, None).await?;
            run_tasks(core, job, tasks, done, parallel, |t| {
                let s = s.clone();
                async move { download_one(core, job, &s, t).await }
            })
            .await
        }
        "upload" => {
            let (_, s) = crate::sftp::session(core, &job.req.host_id).await?;
            let src = expand_local(&job.source);
            let dir = crate::sftp::expand_with(&s, &job.req.dest_dir).await?;
            let tasks = plan_upload(&s, Path::new(&src), &dir, &settings.exclude, job).await?;
            let (tasks, done) = skip_completed(job, tasks);
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Remote, Some(&s)).await?;
            run_tasks(core, job, tasks, done, parallel, |t| {
                let s = s.clone();
                async move { upload_one(core, job, &s, t).await }
            })
            .await
        }
        _ => {
            let dest_id = job.req.dest_host_id.clone().unwrap_or_default();
            let (conn_a, a) = crate::sftp::session(core, &job.req.host_id).await?;
            let (_, b) = crate::sftp::session(core, &dest_id).await?;
            let src = crate::sftp::expand_with(&a, &job.source).await?;
            let dir = crate::sftp::expand_with(&b, &job.req.dest_dir).await?;
            let tasks = plan_remote(&conn_a, &a, &b, &src, &dir, &settings.exclude, job).await?;
            let (tasks, done) = skip_completed(job, tasks);
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Remote, Some(&b)).await?;
            run_tasks(core, job, tasks, done, parallel, |t| {
                let (a, b) = (a.clone(), b.clone());
                async move { remote_one(core, job, &a, &b, t).await }
            })
            .await
        }
    }
}

/// `~` and `~/…` in local paths.
fn expand_local(path: &str) -> String {
    match path.strip_prefix('~') {
        Some("") => crate::paths::home_dir().display().to_string(),
        Some(rest) if rest.starts_with(['/', '\\']) => crate::paths::home_dir().join(rest.trim_start_matches(['/', '\\'])).display().to_string(),
        _ => path.to_string(),
    }
}

/// Leaves out files an earlier attempt already copied. Returns the rest and the (bytes,
/// files) already done, for the progress numbers.
fn skip_completed(job: &Job, tasks: Vec<FileTask>) -> (Vec<FileTask>, (u64, u64)) {
    let memo = job.memo.lock().unwrap();
    if memo.completed.is_empty() {
        return (tasks, (0, 0));
    }
    let (done, todo): (Vec<FileTask>, Vec<FileTask>) = tasks.into_iter().partition(|t| memo.completed.contains(&t.src));
    (todo, (total_size(&done), done.len() as u64))
}

/// Sizes come from the server: add them without overflowing.
fn total_size(tasks: &[FileTask]) -> u64 {
    tasks.iter().fold(0u64, |a, t| a.saturating_add(t.size))
}

async fn run_tasks<'a, F, Fut>(core: &'a Arc<Core>, job: &'a Arc<Job>, tasks: Vec<FileTask>, done: (u64, u64), parallel: usize, f: F) -> Result<()>
where
    F: Fn(FileTask) -> Fut,
    Fut: std::future::Future<Output = Result<()>> + 'a,
{
    let _ = core;
    job.total.store(total_size(&tasks).saturating_add(done.0), Ordering::Relaxed);
    job.files_total.store(tasks.len() as u64 + done.1, Ordering::Relaxed);
    job.done.store(done.0, Ordering::Relaxed);
    job.files_done.store(done.1, Ordering::Relaxed);
    let results: Vec<Result<()>> = futures::stream::iter(tasks.into_iter().map(|t| {
        let src = t.src.clone();
        let fut = f(t);
        async move {
            let r = fut.await;
            if r.is_ok() {
                job.files_done.fetch_add(1, Ordering::Relaxed);
                job.memo.lock().unwrap().completed.insert(src);
            }
            r
        }
    }))
    .buffer_unordered(parallel.max(1))
    .collect()
    .await;
    // Report the first real failure, not the cancellations it caused.
    let mut errs: Vec<Error> = results.into_iter().filter_map(|r| r.err()).collect();
    if let Some(i) = errs.iter().position(|e| !matches!(e, Error::Cancelled)) {
        return Err(errs.swap_remove(i));
    }
    errs.into_iter().next().map_or(Ok(()), Err)
}

// ------------------------------------------------------------------ planning

fn excluded(name: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_match(p, name))
}

/// `*` and `?` wildcards on one path component.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    fn rec(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => rec(&p[1..], n) || (!n.is_empty() && rec(p, &n[1..])),
            (Some('?'), Some(_)) => rec(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => rec(&p[1..], &n[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    rec(&p, &n)
}

/// What to do with a name from a server listing that becomes part of a destination path.
#[derive(Debug, PartialEq, Eq)]
enum NameCheck {
    Ok,
    /// Copying it would be unsafe or misleading: leave it out and report it.
    Skip(&'static str),
    /// It would escape the destination (`..`, a slash). Only a hostile server sends
    /// that, so the whole job stops.
    Hostile,
}

/// `local`: the name is created on this computer, where Windows-style names (`:`, `\`,
/// device names) are refused too; otherwise on another server, where only controls and
/// invisible characters are (a `:` in a log file name is fine there).
fn check_name(name: &str, local: bool) -> NameCheck {
    if is_traversal(name) {
        NameCheck::Hostile
    } else if (local && !is_safe_component(name)) || name.chars().any(is_unsafe_char) {
        NameCheck::Skip("unsafe name")
    } else {
        NameCheck::Ok
    }
}

/// `dir/name` on a server, and proof that it stays under `root`.
fn remote_child(root: &str, dir: &str, name: &str) -> Result<String> {
    let p = join_remote(dir, name);
    let root = root.trim_end_matches('/');
    let inside = p.strip_prefix(root).is_some_and(|rest| rest.starts_with('/') && rest.split('/').skip(1).all(|c| !c.is_empty() && c != "." && c != ".."));
    if inside { Ok(p) } else { Err(Error::UnsafePath(display_name(&p).0)) }
}

/// `dir/name` on this computer, and proof that it stays under `root`.
fn local_child(root: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    let p = dir.join(name);
    let inside = p.strip_prefix(root).is_ok_and(|rest| rest.components().all(|c| matches!(c, std::path::Component::Normal(_))));
    if inside { Ok(p) } else { Err(Error::UnsafePath(display_name(&p.display().to_string()).0)) }
}

/// What planning one job has used up, against [`MAX_JOB_ENTRIES`] and [`PLAN_DEADLINE`].
/// Only time spent listing counts (not a pause, not creating local folders).
#[derive(Default)]
struct Plan {
    entries: usize,
    listing: Duration,
}

impl Plan {
    /// Lists one remote folder, counting its entries and the time it took.
    async fn list(&mut self, conn: &Arc<crate::ssh::Connection>, dir: &str) -> Result<Vec<crate::sftp::DirItem>> {
        let t0 = Instant::now();
        let items = crate::sftp::read_dir_capped(conn, dir.to_string()).await.map_err(|e| Error::Sftp(format!("{}: {e}", display_name(dir).0)));
        self.listing += t0.elapsed();
        let items = items?;
        self.count(items.len() + 1)?;
        if self.listing > PLAN_DEADLINE {
            return Err(Error::Timeout("listing the folders took more than an hour".into()));
        }
        Ok(items)
    }

    fn count(&mut self, n: usize) -> Result<()> {
        self.entries = self.entries.saturating_add(n);
        if self.entries > MAX_JOB_ENTRIES { Err(invalid(format!("More than {MAX_JOB_ENTRIES} entries: compress the folder and copy the archive instead"))) } else { Ok(()) }
    }
}

async fn plan_download(conn: &Arc<crate::ssh::Connection>, s: &SftpSession, src: &str, dest_dir: &Path, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let name = file_name_remote(src).to_string();
    if !is_safe_component(&name) {
        return Err(Error::UnsafePath(display_name(&name).0));
    }
    let meta = s.metadata(src.to_string()).await.map_err(|e| Error::Sftp(format!("{src}: {e}")))?;
    let root = dest_dir.join(&name);
    if !meta.file_type().is_dir() {
        return Ok(vec![FileTask { src: src.into(), dst: root.display().to_string(), size: meta.size.unwrap_or(0), mtime: meta.mtime, mode: meta.permissions.map(|p| p & 0o777), top: true, ident: None }]);
    }
    let mut out = Vec::new();
    let mut plan = Plan::default();
    let mut stack = vec![(src.to_string(), root.clone())];
    while let Some((rdir, ldir)) = stack.pop() {
        job.checkpoint().await?;
        tokio::fs::create_dir_all(&ldir).await?;
        for e in plan.list(conn, &rdir).await? {
            let raw = e.file_name();
            let Ok(n) = raw.to_str().map(str::to_string) else {
                job.skip(join_remote(&display_name(&rdir).0, &display_raw_name(raw.as_bytes()).0), "name isn't UTF-8");
                continue;
            };
            if n == "." || n == ".." || excluded(&n, exclude) {
                continue;
            }
            // A hostile server must not be able to write outside the destination.
            match check_name(&n, true) {
                NameCheck::Hostile => return Err(Error::UnsafePath(display_name(&n).0)),
                NameCheck::Skip(why) => {
                    job.skip(display_name(&join_remote(&rdir, &n)).0, why);
                    continue;
                }
                NameCheck::Ok => {}
            }
            let (r, l) = (join_remote(&rdir, &n), local_child(&root, &ldir, &n)?);
            let m = e.metadata();
            if m.file_type().is_symlink() {
                // never follow linked folders (cycles, escapes); copy linked files
                if let Ok(t) = s.metadata(r.clone()).await
                    && t.file_type().is_file()
                {
                    out.push(FileTask { src: r, dst: l.display().to_string(), size: t.size.unwrap_or(0), mtime: t.mtime, mode: t.permissions.map(|p| p & 0o777), top: false, ident: None });
                }
            } else if m.file_type().is_dir() {
                stack.push((r, l));
            } else if m.file_type().is_file() {
                out.push(FileTask { src: r, dst: l.display().to_string(), size: m.size.unwrap_or(0), mtime: m.mtime, mode: m.permissions.map(|p| p & 0o777), top: false, ident: None });
            }
        }
    }
    Ok(out)
}

async fn plan_upload(s: &SftpSession, src: &Path, dest_dir: &str, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| invalid("bad source path"))?;
    let root = join_remote(dest_dir, &name);
    // The item the user picked is followed if it is a link (they chose it); what is
    // inside a folder never is.
    let meta = tokio::fs::metadata(src).await?;
    if !meta.is_dir() {
        if !meta.is_file() {
            return Err(invalid(format!("{} isn't a regular file", display_name(&src.display().to_string()).0)));
        }
        return Ok(vec![FileTask { src: src.display().to_string(), dst: root, size: meta.len(), mtime: mtime_of(&meta), mode: mode_of(&meta), top: true, ident: ident_of(&meta) }]);
    }
    let mut out = Vec::new();
    let mut plan = Plan::default();
    let mut stack = vec![(src.to_path_buf(), root)];
    while let Some((ldir, rdir)) = stack.pop() {
        job.checkpoint().await?;
        ensure_remote_dir(s, &rdir).await?;
        let mut rd = tokio::fs::read_dir(&ldir).await?;
        while let Some(e) = rd.next_entry().await? {
            plan.count(1)?;
            let shown = || display_name(&e.path().to_string_lossy()).0;
            let Some(n) = e.file_name().to_str().map(str::to_string) else {
                job.skip(display_raw_name(e.path().as_os_str().as_encoded_bytes()).0, "name isn't UTF-8");
                continue;
            };
            if excluded(&n, exclude) {
                continue;
            }
            // file_type() doesn't follow links
            let ft = e.file_type().await?;
            let (l, r) = (e.path(), join_remote(&rdir, &n));
            if ft.is_dir() {
                stack.push((l, r));
            } else if ft.is_file() {
                let m = tokio::fs::symlink_metadata(&l).await?;
                out.push(FileTask { src: l.display().to_string(), dst: r, size: m.len(), mtime: mtime_of(&m), mode: mode_of(&m), top: false, ident: ident_of(&m) });
            } else if ft.is_symlink() {
                // A link in a project to ~/.ssh/id_ed25519 must not upload the key.
                job.skip(shown(), "link inside a folder, not followed");
            } else {
                job.skip(shown(), "not a regular file");
            }
        }
    }
    Ok(out)
}

async fn plan_remote(conn_a: &Arc<crate::ssh::Connection>, a: &SftpSession, b: &SftpSession, src: &str, dest_dir: &str, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let name = file_name_remote(src).to_string();
    // The source server names what is created on the destination: never `..` (that
    // would reach ~/.ssh/authorized_keys2 there) or a disguised name.
    if check_name(&name, false) != NameCheck::Ok {
        return Err(Error::UnsafePath(display_name(&name).0));
    }
    let root = join_remote(dest_dir, &name);
    let meta = a.metadata(src.to_string()).await?;
    if !meta.file_type().is_dir() {
        return Ok(vec![FileTask { src: src.into(), dst: root, size: meta.size.unwrap_or(0), mtime: meta.mtime, mode: meta.permissions.map(|p| p & 0o777), top: true, ident: None }]);
    }
    let mut out = Vec::new();
    let mut plan = Plan::default();
    let mut stack = vec![(src.to_string(), root.clone())];
    while let Some((sdir, ddir)) = stack.pop() {
        job.checkpoint().await?;
        ensure_remote_dir(b, &ddir).await?;
        for e in plan.list(conn_a, &sdir).await? {
            let raw = e.file_name();
            let Ok(n) = raw.to_str().map(str::to_string) else {
                job.skip(join_remote(&display_name(&sdir).0, &display_raw_name(raw.as_bytes()).0), "name isn't UTF-8");
                continue;
            };
            if n == "." || n == ".." || excluded(&n, exclude) {
                continue;
            }
            match check_name(&n, false) {
                NameCheck::Hostile => return Err(Error::UnsafePath(display_name(&n).0)),
                NameCheck::Skip(why) => {
                    job.skip(display_name(&join_remote(&sdir, &n)).0, why);
                    continue;
                }
                NameCheck::Ok => {}
            }
            let m = e.metadata();
            let (s2, d2) = (join_remote(&sdir, &n), remote_child(&root, &ddir, &n)?);
            if m.file_type().is_dir() {
                stack.push((s2, d2));
            } else if m.file_type().is_file() {
                out.push(FileTask { src: s2, dst: d2, size: m.size.unwrap_or(0), mtime: m.mtime, mode: m.permissions.map(|p| p & 0o777), top: false, ident: None });
            }
        }
    }
    Ok(out)
}

/// Makes sure `path` is a folder on the server, creating it if needed. A link there is
/// refused, not followed: in a shared folder (/tmp) someone else could have put it there
/// to aim the copy somewhere else.
async fn ensure_remote_dir(s: &SftpSession, path: &str) -> Result<()> {
    match s.symlink_metadata(path.to_string()).await {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(m) if m.file_type().is_symlink() => Err(invalid(format!("{} is a link, not a folder; it isn't followed", display_name(path).0))),
        Ok(_) => Err(invalid(format!("{} exists and is not a folder", display_name(path).0))),
        Err(_) => s.create_dir(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}"))),
    }
}

fn mtime_of(m: &std::fs::Metadata) -> Option<u32> {
    m.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as u32)
}

#[cfg(unix)]
fn mode_of(m: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn mode_of(_m: &std::fs::Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn ident_of(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn ident_of(_m: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

// ------------------------------------------------------------------ conflicts

#[derive(Clone, Copy)]
enum Side {
    Local,
    Remote,
}

async fn dest_mtime(side: Side, s: Option<&SftpSession>, path: &str) -> Option<u32> {
    match side {
        Side::Local => tokio::fs::metadata(path).await.ok().and_then(|m| mtime_of(&m)),
        Side::Remote => s?.metadata(path.to_string()).await.ok().map(|m| m.mtime.unwrap_or(0)),
    }
}

async fn resolve_conflicts(core: &Arc<Core>, job: &Job, tasks: Vec<FileTask>, policy: &str, side: Side, s: Option<&SftpSession>) -> Result<Vec<FileTask>> {
    let mut existing = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        if let Some(m) = dest_mtime(side, s, &t.dst).await {
            existing.push((i, m));
        }
    }
    if existing.is_empty() {
        return Ok(tasks);
    }
    let mut policy = policy.to_string();
    if policy == "ask" {
        let n = existing.len();
        let first = tasks[existing[0].0].dst.clone();
        let prompt = ChoicePrompt {
            prompt_id: String::new(),
            title: if n == 1 { "This item already exists".into() } else { format!("{n} items already exist") },
            message: if n == 1 { format!("{first} is already there. What should happen to it?") } else { format!("Including {first}. Choose what happens to all of them.") },
            choices: vec![
                Choice { id: "cancel".into(), label: "Cancel transfer".into(), primary: false, danger: false },
                Choice { id: "skip".into(), label: "Skip existing".into(), primary: false, danger: false },
                Choice { id: "rename".into(), label: "Keep both".into(), primary: false, danger: false },
                Choice { id: "newer".into(), label: "Replace if newer".into(), primary: false, danger: false },
                Choice { id: "overwrite".into(), label: "Replace all".into(), primary: true, danger: true },
            ],
            default_choice: "cancel".into(),
            secure: false,
            tr: crate::texts::Texts::new()
                .with("title", "core.conflict.title", &[("count", &n.to_string())])
                .with("message", if n == 1 { "core.conflict.messageOne" } else { "core.conflict.messageMany" }, &[("name", &first)])
                .with("choice.cancel", "core.conflict.cancel", &[])
                .with("choice.skip", "core.conflict.skip", &[])
                .with("choice.rename", "core.conflict.rename", &[])
                .with("choice.newer", "core.conflict.newer", &[])
                .with("choice.overwrite", "core.conflict.overwrite", &[]),
        };
        job.set_state("paused");
        core.emit(Event::Transfer(job.info()));
        policy = core.prompts.ask_choice(core.sink.as_ref(), prompt).await;
        job.set_state("running");
        if matches!(policy.as_str(), "skip" | "rename" | "newer" | "overwrite") {
            job.memo.lock().unwrap().policy = Some(policy.clone());
        }
    }
    let mut out = Vec::new();
    for (i, mut t) in tasks.into_iter().enumerate() {
        let Some((_, dm)) = existing.iter().find(|(j, _)| *j == i) else {
            out.push(t);
            continue;
        };
        match policy.as_str() {
            "overwrite" => out.push(t),
            "skip" => {}
            "newer" => {
                if t.mtime.unwrap_or(0) > *dm {
                    out.push(t)
                }
            }
            "rename" => {
                let mut k = 1;
                loop {
                    let cand = numbered(&t.dst, k);
                    if dest_mtime(side, s, &cand).await.is_none() {
                        t.dst = cand;
                        break;
                    }
                    k += 1;
                    if k > 999 {
                        return Err(invalid("too many copies with the same name"));
                    }
                }
                out.push(t);
            }
            _ => return Err(Error::Cancelled),
        }
    }
    Ok(out)
}

/// "dir/name.tar.gz" -> "dir/name (2).tar.gz"
pub fn numbered(path: &str, k: u32) -> String {
    let (dir, file) = match path.rfind(['/', '\\']) {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    let (stem, ext) = match file.find('.').filter(|&i| i > 0) {
        Some(i) => (&file[..i], &file[i..]),
        None => (file, ""),
    };
    format!("{dir}{stem} ({}){ext}", k + 1)
}

// ------------------------------------------------------------------ copying

/// This process' umask, read once (from /proc: changing it to read it would race with
/// other threads creating files).
#[cfg(unix)]
fn umask() -> u32 {
    static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UMASK.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.strip_prefix("Umask:")).and_then(|v| u32::from_str_radix(v.trim(), 8).ok()))
            .unwrap_or(0o022)
    })
}

/// The mode a downloaded file gets: the server's permission bits (or the default for a
/// new file) without the bits our umask removes. Execute bits only with "Keep executable
/// permission" on: otherwise a server could hand us something that runs on a click.
#[cfg(unix)]
fn local_mode(remote: Option<u32>, keep_exec: bool) -> u32 {
    let allowed = if keep_exec { 0o777 } else { 0o666 };
    remote.unwrap_or(0o666) & allowed & !umask()
}

/// The temporary name a file is copied to before it is renamed into place. `tag` is
/// secret ([`Job::part_tag`]), so nobody can prepare a file or link under that name.
pub fn part_name(p: &str, tag: &str) -> String {
    format!("{p}.{tag}.wm-part")
}

/// True for a part file name [`part_name`] makes for the file named `file`.
fn is_part_of(file: &str, part: &str) -> bool {
    part.strip_prefix(file)
        .and_then(|r| r.strip_prefix('.'))
        .and_then(|r| r.strip_suffix(".wm-part"))
        .is_some_and(|tag| tag.len() == 12 && tag.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The marker next to a resumable part, recording which source it came from and which
/// part file is ours.
pub fn part_marker_name(p: &str) -> String {
    format!("{p}.wm-part.src")
}

/// What the marker says about a source of this size and modification time. None when
/// the time is unknown: then a part could belong to any version, so it never resumes.
pub fn resume_marker(size: u64, mtime: Option<u32>) -> Option<String> {
    mtime.map(|m| format!("watermelon-part v2 size={size} mtime={m}"))
}

/// The marker's text: the source line, then the part file's name.
pub fn marker_text(source: &str, part_file: &str) -> String {
    format!("{source} part={part_file}\n")
}

/// The source line and part file name in a marker. None for anything else, markers of
/// older versions included (those parts start over).
fn parse_marker(text: &str) -> Option<(&str, &str)> {
    let (source, part) = text.strip_suffix('\n').unwrap_or(text).rsplit_once(" part=")?;
    source.starts_with("watermelon-part v2 ").then_some((source, part))
}

/// Where to continue copying: the length of the part file when its marker says it came
/// from this very source, otherwise 0 (start over, truncating the part).
pub fn resume_offset(part_len: Option<u64>, recorded: Option<&str>, expected: Option<&str>, size: u64) -> u64 {
    match (part_len, recorded, expected) {
        (Some(len), Some(r), Some(e)) if r == e && len <= size => len,
        _ => 0,
    }
}

fn local_file_name(p: &str) -> &str {
    Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p)
}

// ------------------------------------------------------------------ local part files

/// Creates a part file: exclusively (a file or link planted there makes it fail), never
/// through a link, owner-only. A leftover of this job under the same name goes first.
async fn create_local_part(part: &str) -> Result<tokio::fs::File> {
    // removing a link removes the link, never what it points at
    let _ = tokio::fs::remove_file(part).await;
    let mut o = tokio::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    Ok(o.open(part).await?)
}

/// Opens a file of ours without following a link: only a regular file we own that
/// nobody else can read or write. None otherwise, or when it isn't there.
async fn open_own_local(p: &str, write: bool) -> Option<(tokio::fs::File, u64)> {
    let mut o = tokio::fs::OpenOptions::new();
    if write {
        o.write(true);
    } else {
        o.read(true);
    }
    // O_NONBLOCK: a FIFO put there can't block the open
    #[cfg(unix)]
    o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let f = o.open(p).await.ok()?;
    let m = f.metadata().await.ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return None;
        }
    }
    m.is_file().then_some((f, m.len()))
}

async fn read_local_marker(marker: &str) -> Option<String> {
    let (f, _) = open_own_local(marker, false).await?;
    let mut text = String::new();
    f.take(MARKER_MAX).read_to_string(&mut text).await.ok()?;
    Some(text)
}

/// The part to continue for `dst`: its marker must name it and this very source, and it
/// must still be a private regular file of ours, no longer than the source.
async fn resume_local(dst: &str, marker: &str, source: &str, size: u64) -> Option<(tokio::fs::File, String, u64)> {
    let text = read_local_marker(marker).await?;
    let (recorded, part_file) = parse_marker(&text)?;
    if !is_part_of(local_file_name(dst), part_file) {
        return None;
    }
    let part = Path::new(dst).parent()?.join(part_file).display().to_string();
    let (f, len) = open_own_local(&part, true).await?;
    let offset = resume_offset(Some(len), Some(recorded), Some(source), size);
    (offset > 0).then_some((f, part, offset))
}

/// Removes what earlier attempts left for `dst`: the part its marker names, the part of
/// older versions (`dst.wm-part`) and the marker. Only files of ours.
async fn discard_local(dst: &str, marker: &str) {
    if let Some(text) = read_local_marker(marker).await
        && let Some((_, part_file)) = parse_marker(&text)
        && is_part_of(local_file_name(dst), part_file)
        && let Some(dir) = Path::new(dst).parent()
    {
        let _ = tokio::fs::remove_file(dir.join(part_file)).await;
    }
    for p in [format!("{dst}.wm-part"), marker.to_string()] {
        if open_own_local(&p, false).await.is_some() {
            let _ = tokio::fs::remove_file(&p).await;
        }
    }
}

/// Opens an upload source: only the very file that was planned (same device and inode,
/// so neither the file nor a folder above it was swapped for a link since), inside
/// folders never through a link in the last component either (O_NOFOLLOW, on Windows
/// FILE_FLAG_OPEN_REPARSE_POINT), and only
/// regular files: a FIFO would hang the transfer and a device would stream forever.
async fn open_source(t: &FileTask) -> Result<tokio::fs::File> {
    let mut o = tokio::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    o.custom_flags(if t.top { libc::O_NONBLOCK } else { libc::O_NOFOLLOW | libc::O_NONBLOCK });
    // FILE_FLAG_OPEN_REPARSE_POINT: a link (or junction) opens as itself, which is no
    // regular file and so is refused below.
    #[cfg(windows)]
    if !t.top {
        o.custom_flags(0x0020_0000);
    }
    let shown = || display_name(&t.src).0;
    let f = match o.open(&t.src).await {
        Ok(f) => f,
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(invalid(format!("{} became a link, so it wasn't uploaded", shown()))),
        Err(e) => return Err(e.into()),
    };
    // Other reparse points (cloud and deduplicated files) are files: those open again,
    // normally, so their content is read rather than the reparse point.
    #[cfg(windows)]
    let f = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let m = f.metadata().await?;
        if !t.top && !m.file_type().is_symlink() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { tokio::fs::File::open(&t.src).await? } else { f }
    };
    let m = f.metadata().await?;
    if !m.is_file() {
        return Err(invalid(format!("{} isn't a regular file", shown())));
    }
    if t.ident.is_some() && ident_of(&m) != t.ident {
        return Err(invalid(format!("{} changed after it was listed, so it wasn't uploaded", shown())));
    }
    Ok(f)
}

// ------------------------------------------------------------------ remote part files

/// A regular file of ours that nobody else can read or write (how part files are made).
fn private_file(m: &FileAttributes, me: u32) -> bool {
    m.file_type().is_file() && m.uid == Some(me) && m.permissions.is_some_and(|p| p & 0o077 == 0)
}

/// True when `dir` is ours and not world-writable, so only we (and our group, which with
/// a umask of 002 is usually just us) can add or swap entries in it.
async fn remote_dir_private(s: &SftpSession, dir: &str, me: u32) -> bool {
    s.metadata(dir.to_string()).await.is_ok_and(|m| m.file_type().is_dir() && m.uid == Some(me) && m.permissions.is_some_and(|p| p & 0o002 == 0))
}

/// Our user id on the server: SFTP has no "who am I", so a file is created in `dir`
/// and asked who owns it (once per job, and only for files big enough to resume).
async fn remote_uid(job: &Job, s: &SftpSession, dir: &str) -> Option<u32> {
    *job.remote_uid
        .get_or_init(|| async {
            let probe = join_remote(dir, &format!(".wm-probe.{}", job.part_tag(dir)));
            let f = create_remote_part(s, &probe).await.ok()?;
            let uid = f.metadata().await.ok().and_then(|m| m.uid);
            drop(f);
            let _ = s.remove_file(probe).await;
            uid
        })
        .await
}

/// Creates a part file on the server: exclusively (EXCLUDE: a file or link planted there
/// makes it fail) and owner-only. A leftover of this job under the same name goes first.
async fn create_remote_part(s: &SftpSession, part: &str) -> Result<SftpFile> {
    // removing a link removes the link, never what it points at
    let _ = s.remove_file(part.to_string()).await;
    let attrs = FileAttributes { permissions: Some(0o600), ..FileAttributes::empty() };
    s.open_with_flags_and_attributes(part.to_string(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE, attrs)
        .await
        .map_err(|e| Error::Sftp(format!("{part}: {e}")))
}

async fn read_remote_marker(s: &SftpSession, marker: &str, me: u32) -> Option<String> {
    if !s.symlink_metadata(marker.to_string()).await.is_ok_and(|m| private_file(&m, me)) {
        return None;
    }
    String::from_utf8(crate::sftp::read_prefix(s, marker, MARKER_MAX).await.ok()?).ok()
}

/// The part to continue on the server, with the same rules as [`resume_local`]. The
/// opened handle is checked again (owner, mode, and the same size and time the lstat
/// saw), in case the path was swapped in between: SFTP can't open without following.
async fn resume_remote(s: &SftpSession, dst: &str, marker: &str, source: &str, size: u64, me: u32) -> Option<(SftpFile, String, u64)> {
    let text = read_remote_marker(s, marker, me).await?;
    let (recorded, part_file) = parse_marker(&text)?;
    if !is_part_of(file_name_remote(dst), part_file) {
        return None;
    }
    let part = join_remote(&parent_remote(dst), part_file);
    let seen = s.symlink_metadata(part.clone()).await.ok().filter(|m| private_file(m, me))?;
    let f = s.open_with_flags(part.clone(), OpenFlags::WRITE).await.ok()?;
    let m = f.metadata().await.ok()?;
    if !private_file(&m, me) || m.size != seen.size || m.mtime != seen.mtime {
        return None;
    }
    let offset = resume_offset(m.size, Some(recorded), Some(source), size);
    (offset > 0).then_some((f, part, offset))
}

/// Removes what earlier attempts left for `dst` on the server (see [`discard_local`]).
/// Only called for folders nobody else can write.
async fn discard_remote(s: &SftpSession, dst: &str, marker: &str, me: u32) {
    if let Some(text) = read_remote_marker(s, marker, me).await
        && let Some((_, part_file)) = parse_marker(&text)
        && is_part_of(file_name_remote(dst), part_file)
    {
        let _ = s.remove_file(join_remote(&parent_remote(dst), part_file)).await;
    }
    let legacy = format!("{dst}.wm-part");
    if s.symlink_metadata(legacy.clone()).await.is_ok_and(|m| private_file(&m, me)) {
        let _ = s.remove_file(legacy).await;
    }
    let _ = s.remove_file(marker.to_string()).await;
}

/// Writes the marker to a temporary file and renames it into place, so it is never
/// written through a link. Best effort: without one the file just can't resume.
async fn write_remote_marker(s: &SftpSession, marker: &str, text: &str, tag: &str) {
    let tmp = format!("{marker}.{tag}");
    let res = async {
        let mut f = create_remote_part(s, &tmp).await?;
        f.write_all(text.as_bytes()).await?;
        f.shutdown().await?;
        if crate::sftp::replace(s, &tmp, marker).await? { Ok(()) } else { Err(Error::Sftp("rename failed".into())) }
    }
    .await;
    if let Err(e) = res {
        log::warn!("no resume marker for {marker}: {e}");
        let _ = s.remove_file(tmp).await;
    }
}

// ------------------------------------------------------------------ one file

async fn download_one(core: &Arc<Core>, job: &Arc<Job>, s: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let settings = core.settings().transfers;
    let marker = part_marker_name(&t.dst);
    if let Some(parent) = Path::new(&t.dst).parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let source = if t.size >= RESUME_MIN { resume_marker(t.size, t.mtime) } else { None };
    let resumed = match &source {
        Some(src) => resume_local(&t.dst, &marker, src, t.size).await,
        None => None,
    };
    let (mut local, part, offset) = match resumed {
        Some(r) => r,
        None => {
            discard_local(&t.dst, &marker).await;
            let part = part_name(&t.dst, &job.part_tag(&t.dst));
            let f = create_local_part(&part).await?;
            if let Some(src) = &source {
                // temp file + rename: never written through a link
                let (m, text) = (PathBuf::from(&marker), marker_text(src, local_file_name(&part)));
                if let Ok(Err(e)) = tokio::task::spawn_blocking(move || crate::paths::write_private(&m, text.as_bytes())).await {
                    log::warn!("no resume marker for {}: {e}", t.dst);
                }
            }
            (f, part, 0)
        }
    };
    let copied = async {
        let mut remote = s.open(t.src.clone()).await.map_err(|e| Error::Sftp(format!("{}: {e}", t.src)))?;
        if offset > 0 {
            remote.seek(std::io::SeekFrom::Start(offset)).await?;
            local.seek(std::io::SeekFrom::Start(offset)).await?;
            job.done.fetch_add(offset, Ordering::Relaxed);
        }
        let limit = settings.bandwidth_limit_kbps;
        let mut buf = vec![0u8; chunk_for(limit)];
        loop {
            job.checkpoint().await?;
            let n = remote.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            core.transfers.throttle(job, limit, n).await;
            local.write_all(&buf[..n]).await?;
            job.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        local.flush().await?;
        local.sync_all().await?;
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = copied {
        // a resumable part waits for the next attempt; any other is of no use
        if source.is_none() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        return Err(e);
    }
    // Mode and time go on the open file before it gets its real name (by path, a link
    // swapped in could aim them elsewhere). The part was private while incomplete; now
    // it gets the server's mode, filtered by our umask like any file we create (and
    // without execute bits unless the user opted in), or the default when none came.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        local.set_permissions(std::fs::Permissions::from_mode(local_mode(t.mode, settings.keep_exec))).await?;
    }
    let local = local.into_std().await;
    if let Some(m) = t.mtime {
        let _ = local.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(m as u64));
    }
    drop(local);
    tokio::fs::rename(&part, &t.dst).await?;
    if source.is_some() {
        let _ = tokio::fs::remove_file(&marker).await;
    }
    if settings.verify_checksum {
        verify(core, job, &job.req.host_id.clone(), &t.src, Local(PathBuf::from(&t.dst))).await?;
    }
    Ok(())
}

async fn upload_one(core: &Arc<Core>, job: &Arc<Job>, s: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let settings = core.settings().transfers;
    let mut local = open_source(&t).await?;
    let marker = part_marker_name(&t.dst);
    // Resuming reopens the part by its path, which anyone who can write the folder could
    // swap in between: resume only in a folder of ours that isn't world-writable.
    let dir = parent_remote(&t.dst);
    let me = if t.size >= RESUME_MIN { remote_uid(job, s, &dir).await } else { None };
    let me = match me {
        Some(me) if remote_dir_private(s, &dir, me).await => Some(me),
        _ => None,
    };
    let source = me.and_then(|_| resume_marker(t.size, t.mtime));
    let resumed = match (&source, me) {
        (Some(src), Some(me)) => resume_remote(s, &t.dst, &marker, src, t.size, me).await,
        _ => None,
    };
    let (mut remote, part, offset) = match resumed {
        Some(r) => r,
        None => {
            if let Some(me) = me {
                discard_remote(s, &t.dst, &marker, me).await;
            }
            let part = part_name(&t.dst, &job.part_tag(&t.dst));
            let f = create_remote_part(s, &part).await?;
            if let Some(src) = &source {
                write_remote_marker(s, &marker, &marker_text(src, file_name_remote(&part)), &job.part_tag(&marker)).await;
            }
            (f, part, 0)
        }
    };
    let copied = async {
        if offset > 0 {
            local.seek(std::io::SeekFrom::Start(offset)).await?;
            remote.seek(std::io::SeekFrom::Start(offset)).await?;
            job.done.fetch_add(offset, Ordering::Relaxed);
        }
        let limit = settings.bandwidth_limit_kbps;
        let mut buf = vec![0u8; chunk_for(limit)];
        loop {
            job.checkpoint().await?;
            let n = local.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            core.transfers.throttle(job, limit, n).await;
            remote.write_all(&buf[..n]).await?;
            job.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = copied {
        if source.is_none() {
            drop(remote);
            let _ = s.remove_file(part).await;
        }
        return Err(e);
    }
    finish_remote(s, remote, &part, &t).await?;
    if source.is_some() {
        let _ = s.remove_file(marker).await;
    }
    if settings.verify_checksum {
        verify(core, job, &job.req.host_id.clone(), &t.dst, Local(PathBuf::from(&t.src))).await?;
    }
    Ok(())
}

async fn remote_one(core: &Arc<Core>, job: &Arc<Job>, a: &SftpSession, b: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst, &job.part_tag(&t.dst));
    let mut src = a.open(t.src.clone()).await?;
    let mut dst = create_remote_part(b, &part).await?;
    let copied = async {
        let limit = core.settings().transfers.bandwidth_limit_kbps;
        let mut buf = vec![0u8; chunk_for(limit)];
        loop {
            job.checkpoint().await?;
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            core.transfers.throttle(job, limit, n).await;
            dst.write_all(&buf[..n]).await?;
            job.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = copied {
        drop(dst);
        let _ = b.remove_file(part).await;
        return Err(e);
    }
    finish_remote(b, dst, &part, &t).await
}

/// Gives a finished part its final mode and times, then moves it into place.
async fn finish_remote(s: &SftpSession, mut f: SftpFile, part: &str, t: &FileTask) -> Result<()> {
    // FSETSTAT on the handle: by path, a link swapped in could aim the chmod elsewhere.
    // Requests on one handle are handled in order, so the writes before it are done and
    // the times stick (and no extra fsync round trip per file).
    let attrs = FileAttributes { mtime: t.mtime, atime: t.mtime, permissions: Some(t.mode.unwrap_or(0o644)), ..FileAttributes::empty() };
    let _ = f.set_metadata(attrs).await;
    f.shutdown().await?;
    if !crate::sftp::replace(s, part, &t.dst).await? {
        return Err(Error::Sftp(format!("could not move the finished file into place: {}", t.dst)));
    }
    Ok(())
}

struct Local(PathBuf);

async fn verify(core: &Arc<Core>, job: &Job, host_id: &str, remote: &str, local: Local) -> Result<()> {
    let remote_sum = crate::sftp::checksum(core, host_id, remote).await;
    let path = local.0.clone();
    let local_sum = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        use sha2::Digest;
        use std::io::Read;
        let mut f = std::fs::File::open(path)?;
        let mut h = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))??;
    match remote_sum {
        Ok(r) if r == local_sum => {
            *job.checksum_ok.lock().unwrap() = Some(true);
            Ok(())
        }
        Ok(_) => {
            *job.checksum_ok.lock().unwrap() = Some(false);
            Err(Error::Other(format!("checksum mismatch for {}", file_name_remote(remote))))
        }
        // The server can't hash: don't fail the transfer for that.
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob_match("*.log", "app.log"));
        assert!(glob_match("node_modules", "node_modules"));
        assert!(glob_match("?.txt", "a.txt"));
        assert!(!glob_match("*.log", "app.log.1"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn resume_only_from_the_same_source() {
        let m = resume_marker(100 << 20, Some(1_700_000_000));
        let exp = m.as_deref();
        assert_eq!(resume_offset(Some(5 << 20), exp, exp, 100 << 20), 5 << 20);
        // The source changed (other mtime or size): start from zero.
        let other = resume_marker(100 << 20, Some(1_700_000_001));
        assert_eq!(resume_offset(Some(5 << 20), other.as_deref(), exp, 100 << 20), 0);
        let resized = resume_marker(90 << 20, Some(1_700_000_000));
        assert_eq!(resume_offset(Some(5 << 20), resized.as_deref(), exp, 100 << 20), 0);
        // No marker (a part from an older version of Watermelon), no part, a part longer
        // than the source, or an unknown mtime: from zero.
        assert_eq!(resume_offset(Some(5 << 20), None, exp, 100 << 20), 0);
        assert_eq!(resume_offset(None, exp, exp, 100 << 20), 0);
        assert_eq!(resume_offset(Some(101 << 20), exp, exp, 100 << 20), 0);
        assert_eq!(resume_marker(1, None), None);
        assert_eq!(resume_offset(Some(5), None, None, 10), 0);
    }

    #[test]
    fn throttle_holds_low_limits() {
        // Below ~205 KiB/s the old cap on single waits let transfers run too fast.
        for kbps in [10u32, 50, 100, 200, 1000, 50_000] {
            let rate = kbps as f64 * 1024.0;
            let start = Instant::now();
            let mut state = (start, 0.0);
            let mut now = start;
            let chunk = chunk_for(kbps);
            let total = 40 * chunk;
            for _ in 0..40 {
                now += throttle_wait(&mut state, now, rate, chunk);
            }
            let secs = now.duration_since(start).as_secs_f64();
            let achieved = total as f64 / secs;
            assert!((achieved - rate).abs() / rate < 0.001, "{kbps} KiB/s: got {:.1} KiB/s", achieved / 1024.0);
        }
        // Two streams share the budget.
        let rate = 64.0 * 1024.0;
        let start = Instant::now();
        let mut state = (start, 0.0);
        let mut clocks = [start, start];
        for _ in 0..40 {
            let k = if clocks[0] <= clocks[1] { 0 } else { 1 };
            let now = clocks[k];
            clocks[k] = now + throttle_wait(&mut state, now, rate, 16 * 1024);
        }
        let secs = clocks[0].max(clocks[1]).duration_since(start).as_secs_f64();
        assert!(secs >= 40.0 * 16.0 / 64.0 * 0.99, "{secs}");
        // Idle time doesn't turn into a burst allowance.
        let mut state = (start, 0.0);
        let later = start + Duration::from_secs(60);
        assert_eq!(throttle_wait(&mut state, later, rate, 64 * 1024), Duration::from_secs(1));
        assert!(chunk_for(10) <= 4 * 1024 && chunk_for(0) == CHUNK && chunk_for(100_000) == CHUNK);
    }

    #[cfg(unix)]
    #[test]
    fn downloaded_modes_respect_the_umask() {
        let m = umask();
        // by default nothing a server sends becomes executable here
        assert_eq!(local_mode(Some(0o777), false), 0o666 & !m);
        assert_eq!(local_mode(Some(0o755), false), 0o644 & !m);
        assert_eq!(local_mode(Some(0o4755), false), 0o644 & !m, "no setuid from a server");
        assert_eq!(local_mode(Some(0o600), false), 0o600 & !m);
        assert_eq!(local_mode(None, false), 0o666 & !m);
        // "Keep executable permission"
        assert_eq!(local_mode(Some(0o777), true), 0o777 & !m);
        assert_eq!(local_mode(Some(0o4755), true), 0o755 & !m, "no setuid from a server");
        assert_eq!(local_mode(None, true), 0o666 & !m);
    }

    #[test]
    fn names_from_a_server_stay_inside_the_destination() {
        // `..` or a slash: the server is hostile, the job stops
        for n in ["..", ".", "", "../../.ssh/authorized_keys2", "a/b", "x\0y"] {
            assert_eq!(check_name(n, false), NameCheck::Hostile, "{n:?}");
            assert_eq!(check_name(n, true), NameCheck::Hostile, "{n:?}");
        }
        // disguised names are skipped and reported
        for n in ["invoice\u{202e}fdp.exe", "a\u{200b}b", "bell\u{7}", "nl\nname"] {
            assert_eq!(check_name(n, false), NameCheck::Skip("unsafe name"), "{n:?}");
            assert_eq!(check_name(n, true), NameCheck::Skip("unsafe name"), "{n:?}");
        }
        // Windows-only rules apply only to local copies
        for n in ["2024-01-01T10:00.log", "a\\b", "CON"] {
            assert_eq!(check_name(n, false), NameCheck::Ok, "{n:?}");
            assert_eq!(check_name(n, true), NameCheck::Skip("unsafe name"), "{n:?}");
        }
        assert_eq!(check_name("report.pdf", true), NameCheck::Ok);

        assert_eq!(remote_child("/srv/dst/app", "/srv/dst/app/sub", "x").unwrap(), "/srv/dst/app/sub/x");
        assert_eq!(remote_child("/", "/", "x").unwrap(), "/x");
        assert!(remote_child("/srv/dst/app", "/srv/dst/app", "../../.ssh").is_err());
        assert!(remote_child("/srv/dst/app", "/srv/dst/app", "..").is_err());
        assert!(remote_child("/srv/dst/app", "/srv/dst/other", "x").is_err());
        assert!(remote_child("/srv/dst/app", "/srv/dst/appx", "y").is_err());
        let root = Path::new("/home/me/Downloads/app");
        assert!(local_child(root, &root.join("sub"), "x").is_ok());
        assert!(local_child(root, root, "../x").is_err());
        assert!(local_child(root, root, "/etc/passwd").is_err());
    }

    #[test]
    fn part_names_and_markers() {
        let p = part_name("/d/file.bin", "0123456789ab");
        assert_eq!(p, "/d/file.bin.0123456789ab.wm-part");
        assert!(is_part_of("file.bin", "file.bin.0123456789ab.wm-part"));
        for bad in ["file.bin.wm-part", "file.bin.0123456789a.wm-part", "file.bin.0123456789abz.wm-part", "other.0123456789ab.wm-part", "../file.bin.0123456789ab.wm-part"] {
            assert!(!is_part_of("file.bin", bad), "{bad}");
        }
        let src = resume_marker(100 << 20, Some(1_700_000_000)).unwrap();
        let text = marker_text(&src, "file.bin.0123456789ab.wm-part");
        assert_eq!(parse_marker(&text), Some((src.as_str(), "file.bin.0123456789ab.wm-part")));
        // markers of older versions don't name a part: those start over
        assert_eq!(parse_marker("watermelon-part v1 size=1 mtime=2\n"), None);
        assert_eq!(parse_marker(""), None);
        let tasks = vec![FileTask { src: "a".into(), dst: "b".into(), size: u64::MAX, mtime: None, mode: None, top: false, ident: None }; 3];
        assert_eq!(total_size(&tasks), u64::MAX, "sizes from a server can't overflow");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_parts_are_private_and_never_followed() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = |n: &str| d.path().join(n).display().to_string();
        // created exclusively and owner-only; a leftover of ours is replaced
        let part = path("f.bin.0123456789ab.wm-part");
        std::fs::write(&part, "old").unwrap();
        let mut f = create_local_part(&part).await.unwrap();
        f.write_all(b"new").await.unwrap();
        f.flush().await.unwrap();
        drop(f);
        assert_eq!(std::fs::read_to_string(&part).unwrap(), "new");
        assert_eq!(std::fs::metadata(&part).unwrap().permissions().mode() & 0o777, 0o600);
        // a link where the part goes is removed, and what it points at is untouched
        let victim = path("victim");
        std::fs::write(&victim, "precious").unwrap();
        let planted = path("g.bin.0123456789ab.wm-part");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        let mut f = create_local_part(&planted).await.unwrap();
        f.write_all(b"data").await.unwrap();
        f.flush().await.unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(!std::fs::symlink_metadata(&planted).unwrap().file_type().is_symlink());

        // resuming: only a private regular file of ours, named by a matching marker
        let dst = path("big.bin");
        let src = resume_marker(10, Some(1)).unwrap();
        let part = path("big.bin.0123456789ab.wm-part");
        let marker = part_marker_name(&dst);
        std::fs::write(&part, "12345").unwrap();
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600)).unwrap();
        crate::paths::write_private(Path::new(&marker), marker_text(&src, "big.bin.0123456789ab.wm-part").as_bytes()).unwrap();
        let (_, at, offset) = resume_local(&dst, &marker, &src, 10).await.expect("resumes");
        assert_eq!((at.as_str(), offset), (part.as_str(), 5));
        assert!(resume_local(&dst, &marker, &resume_marker(10, Some(2)).unwrap(), 10).await.is_none(), "another source");
        // readable by others: not ours to trust
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(resume_local(&dst, &marker, &src, 10).await.is_none());
        // a link in place of the part
        std::fs::remove_file(&part).unwrap();
        std::os::unix::fs::symlink(&victim, &part).unwrap();
        assert!(resume_local(&dst, &marker, &src, 10).await.is_none());
        // a marker naming someone else's file
        crate::paths::write_private(Path::new(&marker), marker_text(&src, "victim").as_bytes()).unwrap();
        assert!(resume_local(&dst, &marker, &src, 10).await.is_none());
        // cleaning up removes our marker, never the victim
        discard_local(&dst, &marker).await;
        assert!(!Path::new(&marker).exists());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_sources_inside_folders_are_never_links_or_fifos() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("id_ed25519");
        std::fs::write(&secret, "PRIVATE KEY").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let task = |p: &Path, top: bool| FileTask { src: p.display().to_string(), dst: "/x".into(), size: 0, mtime: None, mode: None, top, ident: None };
        assert!(open_source(&task(&link, false)).await.is_err(), "a link inside a folder is never read");
        assert!(open_source(&task(&link, true)).await.is_ok(), "the item the user picked may be a link");
        let fifo = d.path().join("fifo");
        let c = std::ffi::CString::new(fifo.display().to_string()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(open_source(&task(&fifo, true)).await.is_err(), "a FIFO neither blocks nor uploads");
        assert!(open_source(&task(&secret, false)).await.is_ok());
        // a folder above the planned file swapped for a link to where the key is: the
        // last component is no link, but it is another file, so it is refused
        let tree = d.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        let planned_path = tree.join("sub/id_ed25519");
        std::fs::write(&planned_path, "a public file").unwrap();
        let planned = FileTask { ident: ident_of(&std::fs::symlink_metadata(&planned_path).unwrap()), ..task(&planned_path, false) };
        assert!(open_source(&planned).await.is_ok());
        std::fs::rename(tree.join("sub"), tree.join("sub-old")).unwrap();
        std::os::unix::fs::symlink(d.path(), tree.join("sub")).unwrap();
        let err = open_source(&planned).await.unwrap_err();
        assert!(err.to_string().contains("changed after it was listed"), "{err}");
    }

    /// Windows: files inside folders open, links inside folders don't. Making a link needs
    /// Developer Mode or an administrator, so without it only the first half runs.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_upload_sources_inside_folders_are_never_links() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("id_ed25519");
        std::fs::write(&secret, "PRIVATE KEY").unwrap();
        let task = |p: &Path, top: bool| FileTask { src: p.display().to_string(), dst: "/x".into(), size: 0, mtime: None, mode: None, top, ident: None };
        let mut f = open_source(&task(&secret, false)).await.unwrap();
        let mut text = String::new();
        f.read_to_string(&mut text).await.unwrap();
        assert_eq!(text, "PRIVATE KEY");
        let link = d.path().join("link");
        if std::os::windows::fs::symlink_file(&secret, &link).is_ok() {
            assert!(open_source(&task(&link, false)).await.is_err(), "a link inside a folder is never read");
            assert!(open_source(&task(&link, true)).await.is_ok(), "the item the user picked may be a link");
        }
    }

    #[test]
    fn planning_counts_every_entry() {
        let mut plan = Plan::default();
        assert!(plan.count(MAX_JOB_ENTRIES).is_ok());
        assert!(plan.count(1).is_err(), "folders and skipped entries count too");
    }

    #[test]
    fn numbered_names() {
        assert_eq!(numbered("/tmp/a.tar.gz", 1), "/tmp/a (2).tar.gz");
        assert_eq!(numbered("/tmp/README", 2), "/tmp/README (3)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (2)");
        assert_eq!(numbered("dir\\x.txt", 1), "dir\\x (2).txt");
    }
}
