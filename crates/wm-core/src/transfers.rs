//! The transfer queue: downloads, uploads and server-to-server copies.
//!
//! Each queued item (a file or a folder) is a job. Jobs run side by side (bounded),
//! and inside a job several files stream at once. Every file goes through a `.wm-part`
//! temp name and is renamed into place at the end, so an interrupted transfer never
//! leaves a half-written file. Large files can resume from the bytes already there: a
//! small marker next to the part records which source (size and modification time) it
//! came from, and a part from anything else starts over.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Notify, Semaphore};

use crate::core::Core;
use crate::error::{Error, Result, invalid};
use crate::events::{Event, TransferInfo};
use crate::model::{Id, new_id, now_ms};
use crate::prompts::{Choice, ChoicePrompt};
use crate::sanitize::{file_name_remote, is_safe_component, join_remote};

const CHUNK: usize = 1024 * 1024;
const MAX_ATTEMPTS: u32 = 5;
const MAX_RUNNING_JOBS: usize = 3;
/// Smaller files always copy from the start (no resume marker to write and clean up).
const RESUME_MIN: u64 = 8 * 1024 * 1024;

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
}

struct Job {
    id: String,
    req: TransferRequest,
    memo: Arc<Mutex<Memo>>,
    /// Entries left out because their names aren't valid UTF-8.
    skipped_names: Mutex<Vec<String>>,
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

    fn skip_name(&self, path: String) {
        log::warn!("skipping {path}: the name isn't valid UTF-8");
        self.skipped_names.lock().unwrap().push(path);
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
    inhibitor: Mutex<Option<std::process::Child>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.release_inhibitor();
    }
}

/// `systemd-inhibit … sleep infinity`, which holds a sleep/idle inhibitor lock while it
/// lives. On Linux it also gets SIGTERM if Watermelon dies without cleaning up.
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
        if let Some(c) = g.as_mut()
            && !matches!(c.try_wait(), Ok(None))
        {
            *g = None;
        }
        let want = keep_awake && self.active_count() > 0;
        match (want, g.is_some()) {
            (true, false) => *g = spawn_inhibitor(),
            (false, true) => {
                if let Some(mut c) = g.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
            _ => {}
        }
    }

    /// Ends the keep-awake helper (closing the app, switching profiles).
    pub fn release_inhibitor(&self) {
        if let Some(mut c) = self.inhibitor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            let _ = c.kill();
            let _ = c.wait();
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
                skipped_names: Mutex::new(Vec::new()),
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
    let skipped = std::mem::take(&mut *job.skipped_names.lock().unwrap());
    if !skipped.is_empty() {
        let shown: Vec<&str> = skipped.iter().take(5).map(String::as_str).collect();
        core.emit(Event::Notify {
            title: format!("{} item{} skipped in “{}”", skipped.len(), if skipped.len() == 1 { "" } else { "s" }, job.name),
            body: format!("Names that aren't valid UTF-8 can't be copied: {}{}", shown.join(", "), if skipped.len() > shown.len() { ", …" } else { "" }),
            kind: "warning".into(),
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
            let (_, s) = crate::sftp::session(core, &job.req.host_id).await?;
            let src = crate::sftp::expand_with(&s, &job.source).await?;
            let dir = expand_local(&job.req.dest_dir);
            let tasks = plan_download(&s, &src, Path::new(&dir), &settings.exclude, job).await?;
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
            let (_, a) = crate::sftp::session(core, &job.req.host_id).await?;
            let (_, b) = crate::sftp::session(core, &dest_id).await?;
            let src = crate::sftp::expand_with(&a, &job.source).await?;
            let dir = crate::sftp::expand_with(&b, &job.req.dest_dir).await?;
            let tasks = plan_remote(&a, &b, &src, &dir, &settings.exclude, job).await?;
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
        Some(rest) if rest.starts_with('/') => crate::paths::home_dir().join(rest.trim_start_matches('/')).display().to_string(),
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
    (todo, (done.iter().map(|t| t.size).sum(), done.len() as u64))
}

async fn run_tasks<'a, F, Fut>(core: &'a Arc<Core>, job: &'a Arc<Job>, tasks: Vec<FileTask>, done: (u64, u64), parallel: usize, f: F) -> Result<()>
where
    F: Fn(FileTask) -> Fut,
    Fut: std::future::Future<Output = Result<()>> + 'a,
{
    let _ = core;
    job.total.store(tasks.iter().map(|t| t.size).sum::<u64>() + done.0, Ordering::Relaxed);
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

async fn plan_download(s: &SftpSession, src: &str, dest_dir: &Path, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let name = file_name_remote(src).to_string();
    if !is_safe_component(&name) {
        return Err(Error::UnsafePath(name));
    }
    let meta = s.metadata(src.to_string()).await.map_err(|e| Error::Sftp(format!("{src}: {e}")))?;
    let root = dest_dir.join(&name);
    if !meta.file_type().is_dir() {
        return Ok(vec![FileTask { src: src.into(), dst: root.display().to_string(), size: meta.size.unwrap_or(0), mtime: meta.mtime, mode: meta.permissions.map(|p| p & 0o777) }]);
    }
    let mut out = Vec::new();
    let mut stack = vec![(src.to_string(), root)];
    while let Some((rdir, ldir)) = stack.pop() {
        job.checkpoint().await?;
        tokio::fs::create_dir_all(&ldir).await?;
        for e in s.read_dir(rdir.clone()).await.map_err(|e| Error::Sftp(format!("{rdir}: {e}")))? {
            let raw = e.file_name();
            let Ok(n) = raw.to_str().map(str::to_string) else {
                job.skip_name(join_remote(&rdir, &raw.to_string_lossy()));
                continue;
            };
            if n == "." || n == ".." || excluded(&n, exclude) {
                continue;
            }
            // A hostile server must not be able to write outside the destination.
            if !is_safe_component(&n) {
                return Err(Error::UnsafePath(n));
            }
            let (r, l) = (join_remote(&rdir, &n), ldir.join(&n));
            let m = e.metadata();
            if m.file_type().is_symlink() {
                // never follow linked folders (cycles, escapes); copy linked files
                if let Ok(t) = s.metadata(r.clone()).await
                    && t.file_type().is_file()
                {
                    out.push(FileTask { src: r, dst: l.display().to_string(), size: t.size.unwrap_or(0), mtime: t.mtime, mode: t.permissions.map(|p| p & 0o777) });
                }
            } else if m.file_type().is_dir() {
                stack.push((r, l));
            } else if m.file_type().is_file() {
                out.push(FileTask { src: r, dst: l.display().to_string(), size: m.size.unwrap_or(0), mtime: m.mtime, mode: m.permissions.map(|p| p & 0o777) });
            }
        }
    }
    Ok(out)
}

async fn plan_upload(s: &SftpSession, src: &Path, dest_dir: &str, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let meta = tokio::fs::symlink_metadata(src).await?;
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| invalid("bad source path"))?;
    let root = join_remote(dest_dir, &name);
    if !meta.is_dir() {
        let meta = tokio::fs::metadata(src).await?;
        return Ok(vec![FileTask { src: src.display().to_string(), dst: root, size: meta.len(), mtime: mtime_of(&meta), mode: mode_of(&meta) }]);
    }
    let mut out = Vec::new();
    let mut stack = vec![(src.to_path_buf(), root)];
    while let Some((ldir, rdir)) = stack.pop() {
        job.checkpoint().await?;
        ensure_remote_dir(s, &rdir).await?;
        let mut rd = tokio::fs::read_dir(&ldir).await?;
        while let Some(e) = rd.next_entry().await? {
            let Some(n) = e.file_name().to_str().map(str::to_string) else {
                job.skip_name(e.path().display().to_string());
                continue;
            };
            if excluded(&n, exclude) {
                continue;
            }
            let ft = e.file_type().await?;
            let (l, r) = (e.path(), join_remote(&rdir, &n));
            if ft.is_dir() {
                stack.push((l, r));
            } else if ft.is_file() || (ft.is_symlink() && tokio::fs::metadata(&l).await.map(|m| m.is_file()).unwrap_or(false)) {
                let m = tokio::fs::metadata(&l).await?;
                out.push(FileTask { src: l.display().to_string(), dst: r, size: m.len(), mtime: mtime_of(&m), mode: mode_of(&m) });
            }
        }
    }
    Ok(out)
}

async fn plan_remote(a: &SftpSession, b: &SftpSession, src: &str, dest_dir: &str, exclude: &[String], job: &Job) -> Result<Vec<FileTask>> {
    let name = file_name_remote(src).to_string();
    let root = join_remote(dest_dir, &name);
    let meta = a.metadata(src.to_string()).await?;
    if !meta.file_type().is_dir() {
        return Ok(vec![FileTask { src: src.into(), dst: root, size: meta.size.unwrap_or(0), mtime: meta.mtime, mode: meta.permissions.map(|p| p & 0o777) }]);
    }
    let mut out = Vec::new();
    let mut stack = vec![(src.to_string(), root)];
    while let Some((sdir, ddir)) = stack.pop() {
        job.checkpoint().await?;
        ensure_remote_dir(b, &ddir).await?;
        for e in a.read_dir(sdir.clone()).await? {
            let raw = e.file_name();
            let Ok(n) = raw.to_str().map(str::to_string) else {
                job.skip_name(join_remote(&sdir, &raw.to_string_lossy()));
                continue;
            };
            if n == "." || n == ".." || excluded(&n, exclude) {
                continue;
            }
            let m = e.metadata();
            let (s2, d2) = (join_remote(&sdir, &n), join_remote(&ddir, &n));
            if m.file_type().is_dir() {
                stack.push((s2, d2));
            } else if m.file_type().is_file() {
                out.push(FileTask { src: s2, dst: d2, size: m.size.unwrap_or(0), mtime: m.mtime, mode: m.permissions.map(|p| p & 0o777) });
            }
        }
    }
    Ok(out)
}

async fn ensure_remote_dir(s: &SftpSession, path: &str) -> Result<()> {
    match s.metadata(path.to_string()).await {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(invalid(format!("{path} exists and is not a folder"))),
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
/// new file) without the bits our umask removes.
#[cfg(unix)]
fn local_mode(remote: Option<u32>) -> u32 {
    remote.unwrap_or(0o666) & 0o777 & !umask()
}

/// The temporary name a file is copied to before it is renamed into place.
pub fn part_name(p: &str) -> String {
    format!("{p}.wm-part")
}

/// The marker next to a part file, recording which source it was copied from.
pub fn part_marker_name(p: &str) -> String {
    format!("{p}.wm-part.src")
}

/// What the marker holds for a source of this size and modification time. None when the
/// time is unknown: then a part could belong to any version, so it never resumes.
pub fn resume_marker(size: u64, mtime: Option<u32>) -> Option<String> {
    mtime.map(|m| format!("watermelon-part v1 size={size} mtime={m}\n"))
}

/// Where to continue copying: the length of the part file when its marker says it came
/// from this very source, otherwise 0 (start over, truncating the part).
pub fn resume_offset(part_len: Option<u64>, recorded: Option<&str>, expected: Option<&str>, size: u64) -> u64 {
    match (part_len, recorded, expected) {
        (Some(len), Some(r), Some(e)) if r == e && len <= size => len,
        _ => 0,
    }
}

async fn download_one(core: &Arc<Core>, job: &Arc<Job>, s: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst);
    let marker = part_marker_name(&t.dst);
    if let Some(parent) = Path::new(&t.dst).parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let expected = if t.size >= RESUME_MIN { resume_marker(t.size, t.mtime) } else { None };
    let mut offset = 0;
    match &expected {
        Some(exp) => {
            let part_len = tokio::fs::metadata(&part).await.ok().map(|m| m.len());
            let recorded = tokio::fs::read_to_string(&marker).await.ok();
            offset = resume_offset(part_len, recorded.as_deref(), Some(exp), t.size);
            if offset == 0 {
                tokio::fs::write(&marker, exp).await?;
            }
        }
        None => {
            let _ = tokio::fs::remove_file(&marker).await;
        }
    }
    let mut remote = s.open(t.src.clone()).await.map_err(|e| Error::Sftp(format!("{}: {e}", t.src)))?;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(offset == 0);
    // Owner-only until it is complete; the source's mode is applied at the end.
    #[cfg(unix)]
    opts.mode(0o600);
    let mut local = opts.open(&part).await?;
    if offset > 0 {
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        local.seek(std::io::SeekFrom::Start(offset)).await?;
        job.done.fetch_add(offset, Ordering::Relaxed);
    }
    let limit = core.settings().transfers.bandwidth_limit_kbps;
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
    drop(local);
    tokio::fs::rename(&part, &t.dst).await?;
    if expected.is_some() {
        let _ = tokio::fs::remove_file(&marker).await;
    }
    // The part was private while incomplete. Now the file gets the server's mode, filtered
    // by our umask like any file we create (a 0777 file doesn't become world-writable),
    // or the plain default when the server sent none.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&t.dst, std::fs::Permissions::from_mode(local_mode(t.mode)));
    }
    if let Some(m) = t.mtime
        && let Ok(f) = std::fs::File::options().write(true).open(&t.dst)
    {
        let _ = f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(m as u64));
    }
    if core.settings().transfers.verify_checksum {
        verify(core, job, &job.req.host_id.clone(), &t.src, Local(PathBuf::from(&t.dst))).await?;
    }
    Ok(())
}

async fn upload_one(core: &Arc<Core>, job: &Arc<Job>, s: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst);
    let marker = part_marker_name(&t.dst);
    let expected = if t.size >= RESUME_MIN { resume_marker(t.size, t.mtime) } else { None };
    let mut offset = 0;
    if let Some(exp) = &expected {
        let part_len = s.metadata(part.clone()).await.ok().and_then(|m| m.size);
        let recorded = match part_len {
            Some(_) => s.read(marker.clone()).await.ok().map(|b| String::from_utf8_lossy(&b).into_owned()),
            None => None,
        };
        offset = resume_offset(part_len, recorded.as_deref(), Some(exp), t.size);
        if offset == 0 {
            let mut f = s.open_with_flags(marker.clone(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE).await.map_err(|e| Error::Sftp(format!("{marker}: {e}")))?;
            f.write_all(exp.as_bytes()).await?;
            f.shutdown().await?;
        }
    }
    let mut local = tokio::fs::File::open(&t.src).await?;
    let flags = if offset > 0 { OpenFlags::WRITE } else { OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE };
    // Owner-only until it is complete; the source's mode is applied when it is moved into place.
    let attrs = FileAttributes { permissions: Some(0o600), ..FileAttributes::empty() };
    let mut remote = s.open_with_flags_and_attributes(part.clone(), flags, attrs).await.map_err(|e| Error::Sftp(format!("{}: {e}", t.dst)))?;
    if offset > 0 {
        local.seek(std::io::SeekFrom::Start(offset)).await?;
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        job.done.fetch_add(offset, Ordering::Relaxed);
    }
    let limit = core.settings().transfers.bandwidth_limit_kbps;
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
    remote.shutdown().await?;
    finish_remote(s, &part, &t).await?;
    if expected.is_some() {
        let _ = s.remove_file(marker).await;
    }
    if core.settings().transfers.verify_checksum {
        verify(core, job, &job.req.host_id.clone(), &t.dst, Local(PathBuf::from(&t.src))).await?;
    }
    Ok(())
}

async fn remote_one(core: &Arc<Core>, job: &Arc<Job>, a: &SftpSession, b: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst);
    let mut src = a.open(t.src.clone()).await?;
    let attrs = FileAttributes { permissions: Some(0o600), ..FileAttributes::empty() };
    let mut dst = b.open_with_flags_and_attributes(part.clone(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE, attrs).await?;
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
    dst.shutdown().await?;
    finish_remote(b, &part, &t).await
}

async fn finish_remote(s: &SftpSession, part: &str, t: &FileTask) -> Result<()> {
    let attrs = FileAttributes { mtime: t.mtime, atime: t.mtime, permissions: Some(t.mode.unwrap_or(0o644)), ..FileAttributes::empty() };
    let _ = s.set_metadata(part.to_string(), attrs).await;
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
        assert_eq!(local_mode(Some(0o777)), 0o777 & !m);
        assert_eq!(local_mode(Some(0o4755)), 0o755 & !m, "no setuid from a server");
        assert_eq!(local_mode(Some(0o600)), 0o600 & !m);
        assert_eq!(local_mode(None), 0o666 & !m);
    }

    #[test]
    fn numbered_names() {
        assert_eq!(numbered("/tmp/a.tar.gz", 1), "/tmp/a (2).tar.gz");
        assert_eq!(numbered("/tmp/README", 2), "/tmp/README (3)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (2)");
        assert_eq!(numbered("dir\\x.txt", 1), "dir\\x (2).txt");
    }
}
