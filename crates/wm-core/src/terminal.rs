//! Terminal sessions: remote PTYs over SSH (with auto-reconnect) and local shells.
//!
//! Output of every session goes through one small task (`pump`) that coalesces bursts
//! into fewer, larger messages for the UI, copies the bytes to the session log when one
//! is running, and reports the end of the session after the last byte was delivered.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use russh::ChannelMsg;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::events::{ConnState, Event};
use crate::model::{Host, Id, new_id, now_ms};
use crate::sanitize::shell_quote;
use crate::ssh::Connection;
use crate::termlog::LogTap;

/// Receives raw terminal output for one session.
pub type Output = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// Output is held back at most this long to batch bursts…
const BATCH_DELAY: Duration = Duration::from_millis(8);
/// …or until this much is waiting.
const BATCH_MAX: usize = 64 * 1024;

enum Input {
    Data(Vec<u8>),
    Resize(u32, u32),
    Close,
}

type LogSlot = Arc<Mutex<Option<LogTap>>>;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    /// "remote" | "local"
    pub kind: String,
    pub host_id: Option<Id>,
    pub title: String,
    pub cwd: Option<String>,
    pub pid: Option<u32>,
    pub shell: Option<String>,
    pub started_at: i64,
}

struct Session {
    info: SessionInfo,
    tx: mpsc::UnboundedSender<Input>,
    last_output: Arc<Mutex<Instant>>,
    log: LogSlot,
}

#[derive(Default)]
pub struct Terminals {
    sessions: Mutex<HashMap<String, Session>>,
}

impl Terminals {
    pub fn write(&self, id: &str, data: Vec<u8>) -> Result<()> {
        let g = self.sessions.lock().unwrap();
        let s = g.get(id).ok_or_else(|| Error::NotFound("Terminal".into()))?;
        s.tx.send(Input::Data(data)).map_err(|_| Error::Other("the terminal has closed".into()))
    }

    pub fn resize(&self, id: &str, cols: u32, rows: u32) -> Result<()> {
        let g = self.sessions.lock().unwrap();
        let s = g.get(id).ok_or_else(|| Error::NotFound("Terminal".into()))?;
        let _ = s.tx.send(Input::Resize(cols.clamp(2, 1000), rows.clamp(1, 500)));
        Ok(())
    }

    pub fn close(&self, id: &str) {
        if let Some(s) = self.sessions.lock().unwrap().remove(id) {
            let _ = s.tx.send(Input::Close);
        }
    }

    pub fn close_all(&self) {
        let all: Vec<_> = self.sessions.lock().unwrap().drain().map(|(_, s)| s).collect();
        for s in all {
            let _ = s.tx.send(Input::Close);
        }
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        self.sessions.lock().unwrap().values().map(|s| s.info.clone()).collect()
    }

    /// Starts copying the terminal's output to `path` (created or truncated, owner-only).
    /// It keeps going across reconnects and stops when the terminal closes. Starting
    /// again replaces the previous log.
    pub fn log_start(&self, core: &Core, id: &str, path: &str, plain: bool) -> Result<()> {
        let slot = self.sessions.lock().unwrap().get(id).map(|s| s.log.clone()).ok_or_else(|| Error::NotFound("Terminal".into()))?;
        // A write error ends this log (not a newer one) and says so.
        let (failed_slot, sink, session) = (slot.clone(), core.sink.clone(), id.to_string());
        let tap = LogTap::start(path, plain, move |tap_id, err| {
            let ended = {
                let mut g = failed_slot.lock().unwrap();
                let current = g.as_ref().is_some_and(|t| t.id == tap_id);
                if current {
                    *g = None;
                }
                current
            };
            if ended {
                sink.emit(Event::TerminalLog { session_id: session, path: None });
                sink.emit(Event::Notify { title: "Terminal log stopped".into(), body: format!("Writing the log failed: {err}"), kind: "error".into() });
            }
        })?;
        let path = tap.path.clone();
        *slot.lock().unwrap() = Some(tap);
        core.emit(Event::TerminalLog { session_id: id.to_string(), path: Some(path) });
        Ok(())
    }

    /// Stops the session log (nothing to do when there is none).
    pub fn log_stop(&self, core: &Core, id: &str) -> Result<()> {
        let slot = self.sessions.lock().unwrap().get(id).map(|s| s.log.clone());
        if let Some(slot) = slot
            && slot.lock().unwrap().take().is_some()
        {
            core.emit(Event::TerminalLog { session_id: id.to_string(), path: None });
        }
        Ok(())
    }

    /// (session id, shell pid, last output) for local sessions — used by agent detection.
    pub(crate) fn local_roots(&self) -> Vec<(String, u32, Instant, Option<String>)> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| s.info.pid.map(|p| (s.info.id.clone(), p, *s.last_output.lock().unwrap(), s.info.cwd.clone())))
            .collect()
    }

    fn insert(&self, s: Session) {
        self.sessions.lock().unwrap().insert(s.info.id.clone(), s);
    }

    fn remove(&self, id: &str) {
        self.sessions.lock().unwrap().remove(id);
    }
}

// ------------------------------------------------------------------ output

enum Out {
    Data(Vec<u8>),
    /// The session is over: deliver what's left, then report it.
    End(Option<u32>, String),
}

/// The producer side of a session's output.
#[derive(Clone)]
struct Sink(mpsc::UnboundedSender<Out>);

impl Sink {
    fn data(&self, d: Vec<u8>) {
        let _ = self.0.send(Out::Data(d));
    }

    fn note(&self, text: &str) {
        self.data(format!("\r\n\x1b[2m[watermelon] {text}\x1b[0m\r\n").into_bytes());
    }

    fn end(&self, code: Option<u32>, reason: &str) {
        let _ = self.0.send(Out::End(code, reason.to_string()));
    }
}

fn spawn_pump(rt: &tokio::runtime::Handle, core: Arc<Core>, id: String, output: Output, log: LogSlot) -> Sink {
    let (tx, rx) = mpsc::unbounded_channel();
    rt.spawn(pump(core, id, output, log, rx));
    Sink(tx)
}

/// Small interactive echoes go out at once; bursts are batched (at most `BATCH_DELAY`
/// late, at most `BATCH_MAX` per message) so a flood of output doesn't become a flood of
/// IPC messages.
async fn pump(core: Arc<Core>, id: String, output: Output, log: LogSlot, mut rx: mpsc::UnboundedReceiver<Out>) {
    let mut pending: Vec<u8> = Vec::new();
    let mut last_send: Option<Instant> = None;
    let end = loop {
        let msg = if pending.is_empty() {
            rx.recv().await
        } else {
            let due = last_send.map(|t| t + BATCH_DELAY).unwrap_or_else(Instant::now);
            tokio::select! {
                m = rx.recv() => m,
                _ = tokio::time::sleep_until(due.into()) => {
                    output(std::mem::take(&mut pending));
                    last_send = Some(Instant::now());
                    continue;
                }
            }
        };
        match msg {
            Some(Out::Data(d)) => {
                if let Some(t) = log.lock().unwrap().as_ref() {
                    t.write(&d);
                }
                let idle = last_send.is_none_or(|t| t.elapsed() >= BATCH_DELAY);
                if pending.is_empty() && idle {
                    output(d);
                    last_send = Some(Instant::now());
                } else {
                    pending.extend_from_slice(&d);
                    if pending.len() >= BATCH_MAX {
                        output(std::mem::take(&mut pending));
                        last_send = Some(Instant::now());
                    }
                }
            }
            Some(Out::End(code, reason)) => break (code, reason),
            None => break (None, "closed".to_string()),
        }
    };
    if !pending.is_empty() {
        output(pending);
    }
    if log.lock().unwrap().take().is_some() {
        core.emit(Event::TerminalLog { session_id: id.clone(), path: None });
    }
    core.terminals.remove(&id);
    core.emit(Event::TerminalExit { session_id: id, code: end.0, reason: end.1 });
}

// ------------------------------------------------------------------ remote

pub async fn open_remote(core: &Arc<Core>, host_id: &str, cols: u32, rows: u32, output: Output) -> Result<String> {
    let host = core.host(host_id)?;
    // Connect first so errors (auth, host key) surface to the caller.
    let conn = core.ssh.get(core, host_id).await?;
    // A "Disconnect" from here on ends this terminal instead of reconnecting it.
    let generation = core.ssh.close_generation(host_id);
    let ch = open_shell(&conn, &host, cols, rows).await?;
    let id = new_id();
    let (tx, rx) = mpsc::unbounded_channel();
    let last_output = Arc::new(Mutex::new(Instant::now()));
    let log = LogSlot::default();
    let sink = spawn_pump(&tokio::runtime::Handle::current(), core.clone(), id.clone(), output, log.clone());
    core.terminals.insert(Session {
        info: SessionInfo {
            id: id.clone(),
            kind: "remote".into(),
            host_id: Some(host_id.to_string()),
            title: host.label.clone(),
            cwd: None,
            pid: None,
            shell: None,
            started_at: now_ms(),
        },
        tx,
        last_output: last_output.clone(),
        log,
    });
    tokio::spawn(run_remote(core.clone(), id.clone(), host.id.clone(), ch, Size { cols, rows }, sink, rx, last_output, generation));
    Ok(id)
}

async fn open_shell(conn: &Connection, host: &Host, cols: u32, rows: u32) -> Result<russh::Channel<russh::client::Msg>> {
    let tmux = host.tmux_session.as_deref().map(str::trim).filter(|s| !s.is_empty());
    // With tmux, anything typed after login would land in whatever runs in the attached
    // session (on every reconnect), so the setup below is only typed into a plain shell.
    let use_tmux = match tmux {
        Some(_) => conn.exec_sh("command -v tmux >/dev/null 2>&1", None, Duration::from_secs(15), 256).await.map(|o| o.ok()).unwrap_or(true),
        None => false,
    };
    let ch = conn.handle.channel_open_session().await?;
    if host.agent_forwarding {
        let _ = ch.agent_forward(false).await;
    }
    for v in &host.env_vars {
        let _ = ch.set_env(false, v.name.clone(), v.value.clone()).await;
    }
    let _ = ch.set_env(false, "COLORTERM", "truecolor").await;
    ch.request_pty(false, "xterm-256color", cols.max(2), rows.max(1), 0, 0, &[]).await?;
    match tmux.filter(|_| use_tmux) {
        Some(name) => {
            // Through sh so it works whatever the login shell is (fish, tcsh…), and with a
            // fallback to a normal shell in case tmux disappeared.
            let script = format!("command -v tmux >/dev/null 2>&1 && exec tmux new-session -A -s {} || exec \"${{SHELL:-/bin/sh}}\" -l", shell_quote(name));
            ch.exec(false, format!("sh -c {}", shell_quote(&script)).into_bytes()).await?;
        }
        None => {
            ch.request_shell(false).await?;
            if host.shell_integration {
                // Reports each command's exit status (OSC 133;D) and the working directory
                // (OSC 7) before every prompt, for this session only.
                ch.data_bytes(SHELL_INTEGRATION.as_bytes().to_vec()).await?;
            }
            if let Some(cmd) = host.startup_command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                ch.data_bytes(format!("{cmd}\n").into_bytes()).await?;
            }
        }
    }
    Ok(ch)
}

/// Typed into the remote shell when shell integration is on (leading space: kept out of
/// history). One line that parses the same in sh, bash, zsh and fish: each shell only runs
/// its own part, inside `eval "…"`, so the others never see syntax they would reject.
/// Every part saves the last exit status first and leaves it as it was for the user's
/// own prompt hooks.
const SHELL_INTEGRATION: &str = r#" test -n "$BASH_VERSION" && eval "PROMPT_COMMAND='__wm_s=\$?; printf \"\033]133;D;%s\a\033]7;file://%s%s\a\" \"\$__wm_s\" \"\$HOSTNAME\" \"\$PWD\"; (exit \$__wm_s)'\"\${PROMPT_COMMAND:+;\$PROMPT_COMMAND}\""; test -n "$ZSH_VERSION" && eval "__wm_osc7() { local s=\$?; printf '\033]133;D;%s\a\033]7;file://%s%s\a' \"\$s\" \"\$HOST\" \"\$PWD\"; return \$s; }; precmd_functions=(__wm_osc7 \$precmd_functions)"; test -n "$FISH_VERSION" && eval "function __wm_osc7 --on-event fish_prompt; printf '\e]133;D;%s\a\e]7;file://%s%s\a' \$status (prompt_hostname) \$PWD; end"; true
"#;

#[derive(Clone, Copy)]
struct Size {
    cols: u32,
    rows: u32,
}

/// Reconnecting can't help: the user said no, the host is gone or the vault is locked.
fn fatal_for_reconnect(e: &Error) -> bool {
    matches!(e, Error::Cancelled | Error::HostKey(_) | Error::Auth(_) | Error::NotFound(_) | Error::Locked | Error::Invalid(_))
}

#[allow(clippy::too_many_arguments)]
async fn run_remote(
    core: Arc<Core>,
    id: String,
    host_id: Id,
    first: russh::Channel<russh::client::Msg>,
    mut size: Size,
    out: Sink,
    mut rx: mpsc::UnboundedReceiver<Input>,
    last_output: Arc<Mutex<Instant>>,
    generation: u64,
) {
    let mut channel = Some(first);
    let mut backoff = 1u64;
    loop {
        let ch = match channel.take() {
            Some(c) => c,
            None => {
                if core.ssh.close_generation(&host_id) != generation {
                    out.note("disconnected");
                    out.end(None, "disconnected");
                    return;
                }
                core.emit(Event::TerminalState { session_id: id.clone(), state: ConnState::Reconnecting });
                let attempt = async {
                    // Re-read the host: it may have been edited (or deleted) meanwhile.
                    let host = core.host(&host_id)?;
                    let conn = core.ssh.get(&core, &host_id).await?;
                    open_shell(&conn, &host, size.cols, size.rows).await
                };
                match attempt.await {
                    Ok(c) => {
                        if core.ssh.close_generation(&host_id) != generation {
                            let _ = c.close().await;
                            out.note("disconnected");
                            out.end(None, "disconnected");
                            return;
                        }
                        backoff = 1;
                        // Keys typed while the connection was down must not reach the new
                        // shell (they were meant for whatever ran before).
                        loop {
                            match rx.try_recv() {
                                Ok(Input::Data(_)) => {}
                                Ok(Input::Resize(cols, rows)) => {
                                    size = Size { cols, rows };
                                    let _ = c.window_change(cols, rows, 0, 0).await;
                                }
                                Ok(Input::Close) | Err(TryRecvError::Disconnected) => {
                                    let _ = c.close().await;
                                    out.end(None, "closed");
                                    return;
                                }
                                Err(TryRecvError::Empty) => break,
                            }
                        }
                        out.note("reconnected");
                        core.emit(Event::TerminalState { session_id: id.clone(), state: ConnState::Connected });
                        c
                    }
                    Err(e) if fatal_for_reconnect(&e) => {
                        out.note(&format!("could not reconnect: {e}"));
                        out.end(None, "could not reconnect");
                        return;
                    }
                    Err(e) => {
                        out.note(&format!("{e}; retrying in {backoff}s…"));
                        let wait = tokio::time::sleep(Duration::from_secs(backoff));
                        tokio::pin!(wait);
                        loop {
                            tokio::select! {
                                _ = &mut wait => break,
                                inp = rx.recv() => match inp {
                                    Some(Input::Resize(cols, rows)) => size = Size { cols, rows },
                                    Some(Input::Data(_)) => {}
                                    Some(Input::Close) | None => { out.end(None, "closed"); return; }
                                }
                            }
                        }
                        backoff = (backoff * 2).min(30);
                        continue;
                    }
                }
            }
        };

        let (mut read, write) = ch.split();
        let mut exit: Option<u32> = None;
        let closed_by_user = loop {
            tokio::select! {
                msg = read.wait() => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        *last_output.lock().unwrap() = Instant::now();
                        out.data(data.to_vec());
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                    Some(ChannelMsg::ExitSignal { .. }) => exit = Some(exit.unwrap_or(255)),
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => break false,
                    _ => {}
                },
                inp = rx.recv() => match inp {
                    Some(Input::Data(d)) => { let _ = write.data_bytes(d).await; }
                    Some(Input::Resize(cols, rows)) => {
                        size = Size { cols, rows };
                        let _ = write.window_change(cols, rows, 0, 0).await;
                    }
                    Some(Input::Close) | None => { let _ = write.close().await; break true; }
                }
            }
        };
        if closed_by_user {
            out.end(exit, "closed");
            return;
        }
        if exit.is_some() {
            out.end(exit, "exited");
            return;
        }
        // The channel died without an exit status: the connection dropped, or the user
        // disconnected it.
        if core.ssh.close_generation(&host_id) != generation {
            out.note("disconnected");
            out.end(None, "disconnected");
            return;
        }
        let auto = core.host(&host_id).map(|h| h.auto_reconnect).unwrap_or(false);
        if !auto {
            out.note("connection lost");
            out.end(None, "connection lost");
            return;
        }
        out.note("connection lost, reconnecting…");
        core.emit(Event::ConnectionState { host_id: host_id.clone(), state: ConnState::Reconnecting, message: None });
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
// ------------------------------------------------------------------ local

pub fn available_shells() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(s) = std::env::var("SHELL") {
        out.push(s);
    }
    if let Ok(text) = std::fs::read_to_string("/etc/shells") {
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            if std::path::Path::new(l).exists() && !l.ends_with("nologin") && !out.iter().any(|x| x == l) {
                out.push(l.to_string());
            }
        }
    }
    if out.is_empty() {
        out.push("/bin/sh".into());
    }
    // one entry per shell name, keeping the first path
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.rsplit('/').next().unwrap_or(p).to_string()));
    out
}

type SharedChild = Arc<Mutex<Box<dyn Child + Send + Sync>>>;

/// Must be called inside the Tokio runtime (the output task runs there).
pub fn open_local(
    core: &Arc<Core>,
    cols: u32,
    rows: u32,
    shell: Option<String>,
    cwd: Option<String>,
    command: Option<String>,
    output: Output,
) -> Result<String> {
    let rt = tokio::runtime::Handle::try_current().map_err(|_| Error::Other("local terminals need the async runtime".into()))?;
    let pty = native_pty_system()
        .openpty(PtySize { rows: rows.max(1) as u16, cols: cols.max(2) as u16, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| Error::Other(format!("could not open a terminal: {e}")))?;
    let shell = shell.filter(|s| !s.trim().is_empty()).or_else(|| std::env::var("SHELL").ok()).unwrap_or_else(|| "/bin/sh".into());
    let home = crate::paths::home_dir();
    let dir = cwd
        .map(|c| if let Some(rest) = c.strip_prefix("~") { home.join(rest.trim_start_matches('/')) } else { std::path::PathBuf::from(c) })
        .filter(|p| p.is_dir())
        .unwrap_or(home);
    let mut cmd = CommandBuilder::new(&shell);
    cmd.cwd(&dir);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env_remove("NO_COLOR");
    let child = pty.slave.spawn_command(cmd).map_err(|e| Error::Other(format!("could not start {shell}: {e}")))?;
    drop(pty.slave);
    let pid = child.process_id();
    let child: SharedChild = Arc::new(Mutex::new(child));
    let mut reader = pty.master.try_clone_reader().map_err(|e| Error::Other(e.to_string()))?;
    let mut writer = pty.master.take_writer().map_err(|e| Error::Other(e.to_string()))?;
    let master = pty.master;

    let id = new_id();
    let (tx, mut rx) = mpsc::unbounded_channel::<Input>();
    let last_output = Arc::new(Mutex::new(Instant::now()));
    let log = LogSlot::default();
    let out = spawn_pump(&rt, core.clone(), id.clone(), output, log.clone());
    core.terminals.insert(Session {
        info: SessionInfo {
            id: id.clone(),
            kind: "local".into(),
            host_id: None,
            title: shell.rsplit('/').next().unwrap_or(&shell).to_string(),
            cwd: Some(dir.display().to_string()),
            pid,
            shell: Some(shell.clone()),
            started_at: now_ms(),
        },
        tx,
        last_output: last_output.clone(),
        log,
    });

    if let Some(c) = command.filter(|c| !c.trim().is_empty()) {
        // Typed into the shell so the user's aliases and functions apply, and the shell
        // stays open after the command ends.
        let _ = writer.write_all(format!("{c}\n").as_bytes());
    }

    // reader thread
    {
        let child = child.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        *last_output.lock().unwrap() = Instant::now();
                        out.data(buf[..n].to_vec());
                    }
                }
            }
            out.end(wait_exit(&child), "exited");
        });
    }
    // input thread
    std::thread::spawn(move || {
        while let Some(inp) = rx.blocking_recv() {
            match inp {
                Input::Data(d) => {
                    if writer.write_all(&d).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
                Input::Resize(c, r) => {
                    let _ = master.resize(PtySize { rows: r as u16, cols: c as u16, pixel_width: 0, pixel_height: 0 });
                }
                Input::Close => {
                    // The reader thread holds its own copy of the pty, so closing ours
                    // would not hang the shell up: end its processes explicitly.
                    hang_up(&child, pid, foreground_group(&*master));
                    break;
                }
            }
        }
        // Dropping the writer types "\n" + VEOF into the terminal; never let that reach a
        // process that is still around.
        silence_eof(&*master);
        drop(writer);
        drop(master);
    });
    Ok(id)
}

/// The exit code once the shell is gone (the output already ended, so that is imminent).
fn wait_exit(child: &SharedChild) -> Option<u32> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match child.lock().unwrap().try_wait() {
            Ok(Some(status)) => return Some(status.exit_code()),
            Ok(None) if Instant::now() < until => {}
            _ => return None,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn foreground_group(master: &dyn MasterPty) -> Option<i32> {
    master.process_group_leader()
}

#[cfg(not(unix))]
fn foreground_group(_master: &dyn MasterPty) -> Option<i32> {
    None
}

/// SIGHUP to the shell's process group and the terminal's foreground job, then SIGKILL
/// after a short grace period. The child is checked (not reaped behind our back) under
/// its lock before each signal, so a recycled pid is never signalled.
#[cfg(unix)]
fn hang_up(child: &SharedChild, pid: Option<u32>, foreground: Option<i32>) {
    let Some(pid) = pid.map(|p| p as i32).filter(|p| *p > 1) else {
        let _ = child.lock().unwrap().kill();
        return;
    };
    let gone = |c: &mut Box<dyn Child + Send + Sync>| !matches!(c.try_wait(), Ok(None));
    for (signal, grace) in [(libc::SIGHUP, Duration::from_millis(1500)), (libc::SIGKILL, Duration::from_millis(1000))] {
        {
            let mut c = child.lock().unwrap();
            if gone(&mut c) {
                return;
            }
            // SAFETY: plain kill(2) calls on process groups of our own, still unreaped child.
            unsafe {
                libc::kill(-pid, signal);
                if let Some(g) = foreground.filter(|g| *g > 1 && *g != pid) {
                    libc::kill(-g, signal);
                }
            }
        }
        let until = Instant::now() + grace;
        while Instant::now() < until {
            if gone(&mut child.lock().unwrap()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(not(unix))]
fn hang_up(child: &SharedChild, _pid: Option<u32>, _foreground: Option<i32>) {
    let _ = child.lock().unwrap().kill();
}

/// Clears VEOF so dropping portable-pty's writer sends nothing.
#[cfg(unix)]
fn silence_eof(master: &dyn MasterPty) {
    if let Some(fd) = master.as_raw_fd() {
        // SAFETY: termios is plain data; tcgetattr/tcsetattr only read/write it and the fd
        // is owned by `master`, alive for this call.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) == 0 {
                t.c_cc[libc::VEOF] = 0;
                libc::tcsetattr(fd, libc::TCSANOW, &t);
            }
        }
    }
}

#[cfg(not(unix))]
fn silence_eof(_master: &dyn MasterPty) {}


#[cfg(test)]
mod tests {
    use super::SHELL_INTEGRATION;
    use std::process::Command;

    /// Runs the hook in each shell found on this machine, then fires that shell's prompt hook,
    /// and expects an OSC 133;D exit status and an OSC 7 report of the folder, with no error
    /// output.
    #[test]
    fn shell_integration_parses_and_reports_the_folder() {
        let cases = [
            ("sh", "-c", "\n:"),
            ("bash", "-c", "\neval \"$PROMPT_COMMAND\""),
            ("zsh", "-c", "\nfor f in $precmd_functions; do $f; done"),
            ("fish", "-c", "\nemit fish_prompt"),
        ];
        let dir = std::env::temp_dir();
        let mut ran = 0;
        for (shell, flag, fire) in cases {
            let Ok(out) = Command::new(shell).arg(flag).arg(format!("{SHELL_INTEGRATION}{fire}")).current_dir(&dir).output() else {
                continue; // not installed here
            };
            ran += 1;
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && stderr.is_empty(), "{shell}: {stderr}");
            if shell != "sh" {
                let stdout = String::from_utf8_lossy(&out.stdout);
                // (fish 4 sends an OSC 7 of its own, so look for ours right after the status)
                let Some(status) = stdout.find("\x1b]133;D;") else {
                    panic!("{shell} did not report the exit status: {stdout:?}");
                };
                assert!(stdout[status..].starts_with("\x1b]133;D;0\x07\x1b]7;file://"), "{shell}: the last status, then the folder: {stdout:?}");
            }
        }
        assert!(ran > 0, "no shell to test with");
    }
}
