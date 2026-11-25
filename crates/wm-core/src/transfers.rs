//! The transfer queue: downloads, uploads and server-to-server copies.
//!
//! Each queued item (a file or a folder) is a job. Jobs run side by side (bounded),
//! and inside a job several files stream at once. Every file goes through a `.wm-part`
//! temp name and is renamed into place at the end, so an interrupted transfer never
//! leaves a half-written file and can resume from the bytes already there.

use std::collections::VecDeque;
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

struct Job {
    id: String,
    req: TransferRequest,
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

    /// Respects the global bandwidth limit (KiB/s, 0 = unlimited).
    async fn throttle(&self, limit_kbps: u32, bytes: usize) {
        if limit_kbps == 0 {
            return;
        }
        let rate = limit_kbps as f64 * 1024.0;
        let wait = {
            let mut l = self.limiter.lock().unwrap();
            let now = Instant::now();
            let elapsed = now.duration_since(l.0).as_secs_f64();
            l.0 = now;
            // debt in seconds
            l.1 = (l.1 - elapsed).max(0.0) + bytes as f64 / rate;
            l.1
        };
        if wait > 0.05 {
            tokio::time::sleep(Duration::from_secs_f64(wait.min(5.0))).await;
        }
    }

    fn update_inhibitor(&self, keep_awake: bool) {
        let mut g = self.inhibitor.lock().unwrap();
        let want = keep_awake && self.active_count() > 0;
        match (want, g.is_some()) {
            (true, false) => {
                *g = std::process::Command::new("systemd-inhibit")
                    .args(["--what=sleep:idle", "--who=Watermelon", "--why=File transfers in progress", "--mode=block", "sleep", "infinity"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok();
            }
            (false, true) => {
                if let Some(mut c) = g.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
            _ => {}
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
            let name = if req.direction == "upload" {
                Path::new(src).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| src.clone())
            } else {
                file_name_remote(src).to_string()
            };
            let job = Arc::new(Job {
                id: new_id(),
                req: TransferRequest { sources: vec![src.clone()], ..req.clone() },
                dest_label: dest_label.clone(),
                source: src.clone(),
                name,
                host_label: label.clone(),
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
            ids.push(job.id.clone());
            self.jobs.lock().unwrap().push(job.clone());
            core.emit(Event::Transfer(job.info()));
            let core2 = core.clone();
            tokio::spawn(async move { run_job(core2, job).await });
        }
        Ok(ids)
    }

    /// Re-queues a failed or cancelled job from where it stopped.
    pub fn retry(&self, core: &Arc<Core>, id: &str) -> Result<String> {
        let j = self.find(id)?;
        if !matches!(j.state.lock().unwrap().as_str(), "failed" | "cancelled") {
            return Err(invalid("Only failed or cancelled transfers can be retried"));
        }
        self.jobs.lock().unwrap().retain(|x| x.id != id);
        Ok(self.start(core, j.req.clone())?.remove(0))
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
    let policy = job.req.conflict.clone().unwrap_or(settings.conflict_default.clone());
    let src = job.source.clone();
    let dir = job.req.dest_dir.clone();
    match job.req.direction.as_str() {
        "download" => {
            let (_, s) = crate::sftp::session(core, &job.req.host_id).await?;
            let tasks = plan_download(&s, &src, Path::new(&dir), &settings.exclude, job).await?;
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Local, None).await?;
            run_tasks(core, job, tasks, settings.parallel_files as usize, |t| {
                let s = s.clone();
                async move { download_one(core, job, &s, t).await }
            })
            .await
        }
        "upload" => {
            let (_, s) = crate::sftp::session(core, &job.req.host_id).await?;
            let tasks = plan_upload(&s, Path::new(&src), &dir, &settings.exclude, job).await?;
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Remote, Some(&s)).await?;
            run_tasks(core, job, tasks, settings.parallel_files as usize, |t| {
                let s = s.clone();
                async move { upload_one(core, job, &s, t).await }
            })
            .await
        }
        _ => {
            let dest_id = job.req.dest_host_id.clone().unwrap_or_default();
            let (_, a) = crate::sftp::session(core, &job.req.host_id).await?;
            let (_, b) = crate::sftp::session(core, &dest_id).await?;
            let tasks = plan_remote(&a, &b, &src, &dir, &settings.exclude, job).await?;
            let tasks = resolve_conflicts(core, job, tasks, &policy, Side::Remote, Some(&b)).await?;
            run_tasks(core, job, tasks, settings.parallel_files as usize, |t| {
                let (a, b) = (a.clone(), b.clone());
                async move { remote_one(core, job, &a, &b, t).await }
            })
            .await
        }
    }
}

async fn run_tasks<'a, F, Fut>(core: &'a Arc<Core>, job: &'a Arc<Job>, tasks: Vec<FileTask>, parallel: usize, f: F) -> Result<()>
where
    F: Fn(FileTask) -> Fut,
    Fut: std::future::Future<Output = Result<()>> + 'a,
{
    let _ = core;
    job.total.store(tasks.iter().map(|t| t.size).sum(), Ordering::Relaxed);
    job.files_total.store(tasks.len() as u64, Ordering::Relaxed);
    job.done.store(0, Ordering::Relaxed);
    job.files_done.store(0, Ordering::Relaxed);
    let results: Vec<Result<()>> = futures::stream::iter(tasks.into_iter().map(|t| {
        let fut = f(t);
        async move {
            let r = fut.await;
            if r.is_ok() {
                job.files_done.fetch_add(1, Ordering::Relaxed);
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
        return Ok(vec![FileTask { src: src.into(), dst: root.display().to_string(), size: meta.size.unwrap_or(0), mtime: meta.mtime, mode: None }]);
    }
    let mut out = Vec::new();
    let mut stack = vec![(src.to_string(), root)];
    while let Some((rdir, ldir)) = stack.pop() {
        job.checkpoint().await?;
        tokio::fs::create_dir_all(&ldir).await?;
        for e in s.read_dir(rdir.clone()).await.map_err(|e| Error::Sftp(format!("{rdir}: {e}")))? {
            let n = e.file_name().to_string();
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
                    out.push(FileTask { src: r, dst: l.display().to_string(), size: t.size.unwrap_or(0), mtime: t.mtime, mode: None });
                }
            } else if m.file_type().is_dir() {
                stack.push((r, l));
            } else if m.file_type().is_file() {
                out.push(FileTask { src: r, dst: l.display().to_string(), size: m.size.unwrap_or(0), mtime: m.mtime, mode: None });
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
            let n = e.file_name().to_string_lossy().into_owned();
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
            let n = e.file_name().to_string();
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

fn part_name(p: &str) -> String {
    format!("{p}.wm-part")
}

async fn download_one(core: &Arc<Core>, job: &Arc<Job>, s: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst);
    if let Some(parent) = Path::new(&t.dst).parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut offset = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    if offset > t.size {
        offset = 0;
    }
    let mut remote = s.open(t.src.clone()).await.map_err(|e| Error::Sftp(format!("{}: {e}", t.src)))?;
    let mut local = tokio::fs::OpenOptions::new().create(true).write(true).truncate(offset == 0).open(&part).await?;
    if offset > 0 {
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        local.seek(std::io::SeekFrom::Start(offset)).await?;
        job.done.fetch_add(offset, Ordering::Relaxed);
    }
    let limit = core.settings().transfers.bandwidth_limit_kbps;
    let mut buf = vec![0u8; CHUNK];
    loop {
        job.checkpoint().await?;
        let n = remote.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        core.transfers.throttle(limit, n).await;
        local.write_all(&buf[..n]).await?;
        job.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    local.flush().await?;
    local.sync_all().await?;
    drop(local);
    tokio::fs::rename(&part, &t.dst).await?;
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
    let mut offset = s.metadata(part.clone()).await.ok().and_then(|m| m.size).unwrap_or(0);
    if offset > t.size {
        offset = 0;
    }
    let mut local = tokio::fs::File::open(&t.src).await?;
    let flags = if offset > 0 { OpenFlags::WRITE } else { OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE };
    let mut remote = s.open_with_flags(part.clone(), flags).await.map_err(|e| Error::Sftp(format!("{}: {e}", t.dst)))?;
    if offset > 0 {
        local.seek(std::io::SeekFrom::Start(offset)).await?;
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        job.done.fetch_add(offset, Ordering::Relaxed);
    }
    let limit = core.settings().transfers.bandwidth_limit_kbps;
    let mut buf = vec![0u8; CHUNK];
    loop {
        job.checkpoint().await?;
        let n = local.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        core.transfers.throttle(limit, n).await;
        remote.write_all(&buf[..n]).await?;
        job.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    remote.shutdown().await?;
    finish_remote(s, &part, &t).await?;
    if core.settings().transfers.verify_checksum {
        verify(core, job, &job.req.host_id.clone(), &t.dst, Local(PathBuf::from(&t.src))).await?;
    }
    Ok(())
}

async fn remote_one(core: &Arc<Core>, job: &Arc<Job>, a: &SftpSession, b: &SftpSession, t: FileTask) -> Result<()> {
    job.checkpoint().await?;
    let part = part_name(&t.dst);
    let mut src = a.open(t.src.clone()).await?;
    let mut dst = b.open_with_flags(part.clone(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE).await?;
    let limit = core.settings().transfers.bandwidth_limit_kbps;
    let mut buf = vec![0u8; CHUNK];
    loop {
        job.checkpoint().await?;
        let n = src.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        core.transfers.throttle(limit, n).await;
        dst.write_all(&buf[..n]).await?;
        job.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    dst.shutdown().await?;
    finish_remote(b, &part, &t).await
}

async fn finish_remote(s: &SftpSession, part: &str, t: &FileTask) -> Result<()> {
    let attrs = FileAttributes { mtime: t.mtime, atime: t.mtime, permissions: t.mode, ..FileAttributes::empty() };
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
    fn numbered_names() {
        assert_eq!(numbered("/tmp/a.tar.gz", 1), "/tmp/a (2).tar.gz");
        assert_eq!(numbered("/tmp/README", 2), "/tmp/README (3)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (2)");
        assert_eq!(numbered("dir\\x.txt", 1), "dir\\x (2).txt");
    }
}
