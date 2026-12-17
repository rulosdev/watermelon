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
    /// What the user typed or pasted.
    Data(Vec<u8>),
    /// The terminal's own answers to the program's queries (device attributes, cursor
    /// position, colors…). Never held back: a shell may wait for them before its prompt.
    Reply(Vec<u8>),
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

    /// Sends the terminal emulator's reply to a query from the program (see `Input::Reply`).
    pub fn reply(&self, id: &str, data: Vec<u8>) -> Result<()> {
        let g = self.sessions.lock().unwrap();
        let s = g.get(id).ok_or_else(|| Error::NotFound("Terminal".into()))?;
        s.tx.send(Input::Reply(data)).map_err(|_| Error::Other("the terminal has closed".into()))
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

    /// Starts copying the terminal's output to `path` (created or truncated, owner-only;
    /// only a regular file of the user's, never through a symlink).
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
                sink.emit(Event::Notify {
                    title: "Terminal log stopped".into(),
                    body: format!("Writing the log failed: {err}"),
                    kind: "error".into(),
                    tr: crate::texts::Texts::new().with("title", "core.termLog.stopped.title", &[]).with("body", "core.termLog.stopped.body", &[("error", &err.to_string())]),
                });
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
    let first = open_shell(&conn, &host, cols, rows).await?;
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
    tokio::spawn(run_remote(core.clone(), id.clone(), host.id.clone(), first, Size { cols, rows }, sink, rx, last_output, generation));
    Ok(id)
}

/// Lines to type into a fresh shell once it's ready (see `Setup`).
type Shell = (russh::Channel<russh::client::Msg>, Option<Setup>);

async fn open_shell(conn: &Connection, host: &Host, cols: u32, rows: u32) -> Result<Shell> {
    let tmux = host.tmux_session.as_deref().map(str::trim).filter(|s| !s.is_empty());
    // With tmux, anything typed after login would land in whatever runs in the attached
    // session (on every reconnect), so the setup below is only typed into a plain shell.
    let use_tmux = match tmux {
        Some(_) => conn.exec_sh("command -v tmux >/dev/null 2>&1", None, Duration::from_secs(15), 256).await.map(|o| o.ok()).unwrap_or(true),
        None => false,
    };
    // A server that never answers must not leave the terminal (and its reconnect) hanging.
    let ch = tokio::time::timeout(crate::ssh::CHANNEL_OPEN_TIMEOUT, conn.handle.channel_open_session())
        .await
        .map_err(|_| Error::Timeout("opening a shell".into()))??;
    if host.agent_forwarding {
        let _ = ch.agent_forward(false).await;
    }
    for v in &host.env_vars {
        let _ = ch.set_env(false, v.name.clone(), v.value.clone()).await;
    }
    let _ = ch.set_env(false, "COLORTERM", "truecolor").await;
    ch.request_pty(false, "xterm-256color", cols.max(2), rows.max(1), 0, 0, &[]).await?;
    let mut lines = Vec::new();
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
                // Marks prompts and commands (OSC 133) and reports the working directory
                // (OSC 7), for this session only.
                lines.push(SHELL_INTEGRATION.trim_end_matches('\n').to_string());
            }
            if let Some(cmd) = host.startup_command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                lines.push(cmd.to_string());
            }
        }
    }
    Ok((ch, (!lines.is_empty()).then(|| Setup::new(lines))))
}

/// Commands the app types into a new shell (the integration snippet, the startup command).
///
/// Typed key by key, they go through the shell's line editor, where the user's bindings and
/// plugins run on every character (auto-closing quotes, abbreviations…) and can garble a
/// long line. So once the shell's line editor turns on bracketed paste (ESC[?2004h: fish,
/// zsh, bash 5.1+ at their first prompt), each line is sent as a paste, which every one of
/// them inserts as is. A shell that never turns it on (sh, dash, older bash) gets them typed,
/// as before.
///
/// Either way they're sent only once the shell has settled: no new output for a moment, and
/// no question to the terminal left unanswered. fish asks the terminal about itself around
/// its first prompt and treats input that arrives before the answers differently (it came
/// out reordered), and the answers come from the emulator in the UI, after a round trip.
/// Until the lines are in, what the user types is held back so it can't mix with them.
struct Setup {
    lines: Vec<String>,
    started: tokio::time::Instant,
    /// When the shell last printed something, or the terminal last answered it.
    last_activity: tokio::time::Instant,
    saw_output: bool,
    bracketed: bool,
    /// The shell asked the terminal something and no answer has gone back yet.
    pending_query: bool,
    /// The end of the output so far, so a sequence split across two reads is still seen.
    tail: Vec<u8>,
    held: Vec<Vec<u8>>,
}

impl Setup {
    /// The longest wait for the shell to settle. Longer than fish's own wait for an
    /// unanswered device-attributes query (10 s), so even a terminal that never answers
    /// still gets the lines pasted.
    const MAX_WAIT: Duration = Duration::from_secs(12);
    /// Quiet this long after turning bracketed paste on: the prompt is drawn.
    const SETTLE: Duration = Duration::from_millis(150);
    /// Quiet this long without bracketed paste: a plain shell waiting at its prompt. Also
    /// how long to wait for the terminal to answer a query.
    const QUIET: Duration = Duration::from_millis(1000);
    const BRACKETED_ON: &'static [u8] = b"\x1b[?2004h";
    /// Device attributes, XTVERSION, XTGETTCAP, kitty keyboard, colors, cursor position.
    const QUERIES: [&'static [u8]; 8] = [b"\x1b[c", b"\x1b[0c", b"\x1b[>c", b"\x1b[>0q", b"\x1bP+q", b"\x1b[?u", b"\x1b]11;?", b"\x1b[6n"];

    fn new(lines: Vec<String>) -> Self {
        let now = tokio::time::Instant::now();
        Setup { lines, started: now, last_activity: now, saw_output: false, bracketed: false, pending_query: false, tail: Vec::new(), held: Vec::new() }
    }

    /// When to send the lines.
    fn deadline(&self) -> tokio::time::Instant {
        let latest = self.started + Self::MAX_WAIT;
        let wait = if self.pending_query {
            Some(Self::QUIET)
        } else if self.bracketed {
            Some(Self::SETTLE)
        } else if self.saw_output {
            Some(Self::QUIET)
        } else {
            None
        };
        wait.map_or(latest, |w| (self.last_activity + w).min(latest))
    }

    /// Notes new output from the shell.
    fn output(&mut self, data: &[u8]) {
        // Only matches that end in the new data count: the tail is just for split sequences.
        let fresh = self.tail.len();
        self.tail.extend_from_slice(data);
        let tail = &self.tail;
        let has = |needle: &[u8]| tail.windows(needle.len()).enumerate().any(|(i, w)| w == needle && i + needle.len() > fresh);
        self.bracketed |= has(Self::BRACKETED_ON);
        self.pending_query |= Self::QUERIES.iter().any(|q| has(q));
        self.saw_output = true;
        self.last_activity = tokio::time::Instant::now();
        let keep = 15; // longer than any sequence looked for
        if self.tail.len() > keep {
            self.tail.drain(..self.tail.len() - keep);
        }
    }

    /// Notes that the terminal answered the shell.
    fn replied(&mut self) {
        self.pending_query = false;
        self.last_activity = tokio::time::Instant::now();
    }

    /// The bytes to send: each line as a bracketed paste plus Enter, or typed.
    fn bytes(&self, bracketed: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for line in &self.lines {
            if bracketed {
                out.extend_from_slice(b"\x1b[200~");
                out.extend_from_slice(line.as_bytes());
                out.extend_from_slice(b"\x1b[201~\r");
            } else {
                out.extend_from_slice(line.as_bytes());
                out.push(b'\n');
            }
        }
        out
    }
}

/// Typed into the remote shell when shell integration is on (leading space: kept out of
/// history). One line that every shell parses, each running only its own part:
/// - fish first, gated on its own `fish_prompt` function (`type` finds it nowhere else);
///   its code is in `eval "…"` with every `$` escaped, so no other shell expands anything.
/// - then, only where fish didn't run, bash and zsh inside `eval '…'`: fish never parses
///   that code, so it may use `${VAR-}` (fish rejects `${`), which keeps it working under
///   `set -u`. It contains no `'`, `!` or backtick (shells differ on those in quotes).
///
/// Before each prompt: OSC 133;D with the last command's exit status, 133;A (a prompt
/// starts) and OSC 7 with the folder, percent-encoded byte by byte so a folder name with
/// BEL or ESC in it can't end the report and inject sequences of its own, and a literal
/// "%2F" in a name stays itself. When a command starts: 133;C (bash: PS0, zsh: preexec,
/// fish: fish_preexec), so what is typed into the running program isn't taken for a
/// command. Every part leaves the exit status as it was for the user's own prompt hooks.
/// zsh needs nothing newer than anonymous functions (4.3); bash's PS0 needs 4.4.
const SHELL_INTEGRATION: &str = r#" type fish_prompt >/dev/null 2>&1 && eval "function __wm_prompt --on-event fish_prompt; printf '\e]133;D;%s\a\e]133;A\a\e]7;file://%s%s\a' \$status (prompt_hostname) (string escape --style=url -- \$PWD); end; function __wm_pre --on-event fish_preexec; printf '\e]133;C\a'; end" || eval 'test -n "${BASH_VERSION-}" && eval "__wm_url() { local LC_ALL=C s=\$1 o= c i; for ((i=0; i<\${#s}; i++)); do c=\${s:i:1}; case \$c in [a-zA-Z0-9/._~-]) o+=\$c;; *) printf -v c %%%02X \"\\\"\$c\"; o+=\$c;; esac; done; __wm_u=\$o; }; __wm_prompt() { local s=\$?; __wm_url \"\$PWD\"; printf \"\033]133;D;%s\a\033]133;A\a\033]7;file://%s%s\a\" \"\$s\" \"\$HOSTNAME\" \"\$__wm_u\"; return \$s; }; PROMPT_COMMAND=\"__wm_prompt\${PROMPT_COMMAND:+;\$PROMPT_COMMAND}\"; PS0=\"\${PS0-}\e]133;C\a\""; test -n "${ZSH_VERSION-}" && eval "__wm_url() { emulate -L zsh; local LC_ALL=C s=\$1 o= c i; for (( i = 1; i <= \${#s}; i++ )); do c=\${s[i]}; case \$c in ([a-zA-Z0-9/._~-]) o+=\$c;; (*) o+=\$(printf %%%02X \"\\\"\$c\");; esac; done; __wm_u=\$o; }; __wm_prompt() { local s=\$?; emulate -L zsh; __wm_url \"\$PWD\"; printf \"\033]133;D;%s\a\033]133;A\a\033]7;file://%s%s\a\" \"\$s\" \"\$HOST\" \"\$__wm_u\"; return \$s; }; __wm_pre() { printf \"\033]133;C\a\"; }; () { emulate -L zsh; precmd_functions=(__wm_prompt \$precmd_functions); preexec_functions=(__wm_pre \$preexec_functions); }"; true'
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
    first: Shell,
    mut size: Size,
    out: Sink,
    mut rx: mpsc::UnboundedReceiver<Input>,
    last_output: Arc<Mutex<Instant>>,
    generation: u64,
) {
    let mut channel = Some(first);
    let mut backoff = 1u64;
    loop {
        let (ch, mut setup) = match channel.take() {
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
                    Ok((c, setup)) => {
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
                                Ok(Input::Data(_) | Input::Reply(_)) => {}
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
                        (c, setup)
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
                                    Some(Input::Data(_) | Input::Reply(_)) => {}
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
            let deadline = setup.as_ref().map(Setup::deadline);
            tokio::select! {
                // The shell has settled: send the setup lines, then what the user typed.
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    if let Some(s) = setup.take() {
                        let _ = write.data_bytes(s.bytes(s.bracketed)).await;
                        for d in s.held { let _ = write.data_bytes(d).await; }
                    }
                }
                msg = read.wait() => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        *last_output.lock().unwrap() = Instant::now();
                        if let Some(s) = setup.as_mut() {
                            s.output(&data);
                        }
                        out.data(data.to_vec());
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                    Some(ChannelMsg::ExitSignal { .. }) => exit = Some(exit.unwrap_or(255)),
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => break false,
                    _ => {}
                },
                inp = rx.recv() => match inp {
                    // Held until the setup lines are in, so they can't interleave.
                    Some(Input::Data(d)) => match setup.as_mut() {
                        Some(s) => s.held.push(d),
                        None => { let _ = write.data_bytes(d).await; }
                    },
                    Some(Input::Reply(d)) => {
                        let _ = write.data_bytes(d).await;
                        if let Some(s) = setup.as_mut() {
                            s.replied();
                        }
                    }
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

/// The login shell ($SHELL) and the shells of /etc/shells that exist (what chsh
/// accepts), every path once.
#[cfg(unix)]
fn listed_shells() -> Vec<String> {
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
    out
}

/// The shells Windows has, each only if it is there: PowerShell 7, Windows PowerShell,
/// the Command Prompt, Git Bash, and WSL when it has a distribution. Looked for where
/// they install, never through PATH or the current folder, so a program that is merely
/// named like a shell is never one of them. The first is the default.
#[cfg(windows)]
fn listed_shells() -> Vec<String> {
    use std::path::PathBuf;
    let dir = |var: &str| std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from);
    let system = dir("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("System32");
    let mut programs: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles"].iter().filter_map(|v| dir(v)).collect();
    programs.dedup();
    let mut found: Vec<PathBuf> = programs.iter().map(|p| p.join(r"PowerShell\7\pwsh.exe")).collect();
    found.push(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    found.push(system.join("cmd.exe"));
    found.extend(programs.iter().map(|p| p.join(r"Git\bin\bash.exe")));
    if crate::win::wsl_installed() {
        found.push(system.join("wsl.exe"));
    }
    let mut out: Vec<String> = Vec::new();
    for p in found.into_iter().filter(|p| p.is_file()) {
        let s = p.display().to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    if out.is_empty() {
        out.push(system.join("cmd.exe").display().to_string());
    }
    out
}

/// The shell a local terminal starts when none is chosen.
#[cfg(unix)]
fn default_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
}

#[cfg(windows)]
fn default_shell() -> String {
    listed_shells().into_iter().next().unwrap_or_else(|| "cmd.exe".into())
}

/// Arguments for an interactive shell: Git Bash reads its login files, as its own
/// shortcut does.
fn shell_args(shell: &str) -> &'static [&'static str] {
    if cfg!(windows) && shell_name(shell).eq_ignore_ascii_case("bash") { &["-i", "-l"] } else { &[] }
}

/// A shell's name from its path: `zsh`, `pwsh` (Windows' `.exe` left out).
pub fn shell_name(path: &str) -> &str {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match file.len().checked_sub(4) {
        Some(i) if file.get(i..).is_some_and(|ext| ext.eq_ignore_ascii_case(".exe")) => &file[..i],
        _ => file,
    }
}

/// Whether a local terminal may start `shell`.
fn is_listed_shell(shell: &str) -> bool {
    listed_shells().iter().any(|s| s == shell)
}

/// The shells to offer for local terminals: one entry per shell name.
pub fn available_shells() -> Vec<String> {
    let mut out = listed_shells();
    // one entry per shell name, keeping the first path
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(shell_name(p).to_string()));
    out
}

/// This computer's host name: local shells put it in their folder reports (OSC 7).
#[cfg(unix)]
pub fn local_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes into `buf`, which we own.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::new();
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

#[cfg(not(unix))]
pub fn local_hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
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
    // The path comes from the UI: only a real shell of this computer is started, never
    // just any program.
    let shell = match shell.filter(|s| !s.trim().is_empty()) {
        Some(s) if is_listed_shell(&s) => s,
        Some(s) => return Err(Error::Invalid(format!("{s} is not one of this computer's shells{}", if cfg!(unix) { " (see /etc/shells)" } else { "" }))),
        None => default_shell(),
    };
    let pty = native_pty_system()
        .openpty(PtySize { rows: rows.max(1) as u16, cols: cols.max(2) as u16, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| Error::Other(format!("could not open a terminal: {e}")))?;
    let home = crate::paths::home_dir();
    let dir = cwd
        .map(|c| if let Some(rest) = c.strip_prefix("~") { home.join(rest.trim_start_matches(['/', '\\'])) } else { std::path::PathBuf::from(c) })
        .filter(|p| p.is_dir())
        .unwrap_or(home);
    let mut cmd = CommandBuilder::new(&shell);
    cmd.args(shell_args(&shell));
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
    // ConPTY keeps the output open after the shell exits, until the pseudo console is
    // closed: on Windows the shell itself is watched, and its exit closes the terminal.
    #[cfg(windows)]
    {
        let (child, tx) = (child.clone(), tx.clone());
        std::thread::spawn(move || {
            while matches!(child.lock().unwrap().try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(250));
            }
            let _ = tx.send(Input::Close);
        });
    }
    core.terminals.insert(Session {
        info: SessionInfo {
            id: id.clone(),
            kind: "local".into(),
            host_id: None,
            title: shell_name(&shell).to_string(),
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
        // stays open after the command ends. Enter is a carriage return in a Windows
        // console.
        let enter = if cfg!(windows) { "\r" } else { "\n" };
        let _ = writer.write_all(format!("{c}{enter}").as_bytes());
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
                Input::Data(d) | Input::Reply(d) => {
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


#[cfg(all(test, unix))]
mod tests {
    use super::{SHELL_INTEGRATION, available_shells, is_listed_shell};

    /// The setup waits for the line editor's bracketed-paste switch, even when it arrives
    /// split across two reads, and then pastes each line as is, followed by Enter.
    #[test]
    fn setup_lines_are_pasted_once_the_shell_is_ready() {
        use super::Setup;
        let mut s = Setup::new(vec!["echo 'a\"b' }".into(), "ls".into()]);
        assert_eq!(s.deadline(), s.started + Setup::MAX_WAIT, "nothing seen yet: wait up to the limit");
        s.output(b"Welcome!\r\n$ \x1b[?20");
        assert!(!s.bracketed && s.deadline() == s.last_activity + Setup::QUIET);
        s.output(b"04h\x1b[0c");
        assert!(s.bracketed && s.pending_query, "seen even when split across two reads");
        assert_eq!(s.deadline(), s.last_activity + Setup::QUIET, "waiting for the terminal's answer");
        s.replied();
        assert_eq!(s.deadline(), s.last_activity + Setup::SETTLE);
        let mut off = Setup::new(vec![]);
        off.output(b"\x1b[?2004l");
        assert!(!off.bracketed);
        assert_eq!(s.bytes(true), b"\x1b[200~echo 'a\"b' }\x1b[201~\r\x1b[200~ls\x1b[201~\r".to_vec());
        assert_eq!(s.bytes(false), b"echo 'a\"b' }\nls\n".to_vec());
    }
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn only_listed_shells_start() {
        for s in available_shells() {
            assert!(is_listed_shell(&s), "{s} is offered, so it must start");
        }
        for s in ["/usr/bin/env", "/bin/rm", "/tmp/sh", "sh", "", "/bin/sh -c id"] {
            assert!(!is_listed_shell(s), "{s} must not start as a shell");
        }
    }
    use std::process::Command;

    /// What the hook must send for `path`: every byte outside [A-Za-z0-9/._~-] as %XX.
    fn url_encoded(path: &std::path::Path) -> String {
        path.as_os_str()
            .as_bytes()
            .iter()
            .map(|&b| if b.is_ascii_alphanumeric() || b"/._~-".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect()
    }

    /// Runs the hook in each shell found on this machine (no user config, a scratch HOME),
    /// in a folder whose name tries to break out of OSC 7, after a failing command. Then
    /// fires the prompt hook and the "command starts" hook, and expects, with no error
    /// output: 133;D with the status, 133;A, the folder percent-encoded, then 133;C.
    #[test]
    fn shell_integration_marks_prompts_and_reports_the_folder() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("a b%2F\u{20ac}'\"\x07\x1b]52;c;aGk=\x07");
        std::fs::create_dir(&dir).unwrap();
        // bash and zsh run twice: also with `set -u` (unset variables are errors there)
        let bash = "\nfalse; eval \"$PROMPT_COMMAND\"; printf %s \"${PS0@P}\"";
        let zsh = "\nfalse; for f in $precmd_functions; do $f; done; for f in $preexec_functions; do $f; done";
        let cases: [(&str, &[&str], &str); 6] = [
            ("sh", &["-c"], "\n:"),
            ("bash", &["--norc", "--noprofile", "-c"], bash),
            ("bash", &["--norc", "--noprofile", "-u", "-c"], bash),
            ("zsh", &["-f", "-c"], zsh),
            ("zsh", &["-f", "-u", "-c"], zsh),
            ("fish", &["--no-config", "-c"], "\nfalse; emit fish_prompt; emit fish_preexec"),
        ];
        let mut ran = 0;
        for (shell, flags, fire) in cases {
            let run = Command::new(shell)
                .args(flags)
                .arg(format!("{SHELL_INTEGRATION}{fire}"))
                .current_dir(&dir)
                .env("HOME", home.path())
                .env("XDG_CONFIG_HOME", home.path().join(".config"))
                .env("XDG_DATA_HOME", home.path().join(".local/share"))
                .env_remove("BASH_ENV")
                .env_remove("ENV")
                .env_remove("ZDOTDIR")
                .output();
            let Ok(out) = run else {
                continue; // not installed here
            };
            ran += 1;
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && stderr.is_empty(), "{shell}: {stderr}");
            if shell == "sh" {
                continue; // only parsed: a plain sh has no prompt hooks
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let Some(at) = stdout.find("\x1b]133;D;") else {
                panic!("{shell} did not report the exit status: {stdout:?}");
            };
            let ours = &stdout[at..];
            let head = "\x1b]133;D;1\x07\x1b]133;A\x07\x1b]7;file://";
            assert!(ours.starts_with(head), "{shell}: the last status, a prompt mark, then the folder: {ours:?}");
            let report = &ours[head.len()..ours[head.len()..].find('\x07').map(|i| i + head.len()).unwrap()];
            let path = &report[report.find('/').unwrap_or(0)..];
            assert_eq!(path, url_encoded(&dir), "{shell}: the folder is percent-encoded");
            assert!(ours.ends_with("\x1b]133;C\x07"), "{shell}: a command start mark: {ours:?}");
        }
        assert!(ran > 0, "no shell to test with");
    }
}

#[cfg(test)]
mod shell_tests {
    use super::shell_name;

    #[test]
    fn shell_names() {
        assert_eq!(shell_name("/usr/bin/zsh"), "zsh");
        assert_eq!(shell_name(r"C:\Program Files\PowerShell\7\pwsh.exe"), "pwsh");
        assert_eq!(shell_name(r"C:\Windows\System32\CMD.EXE"), "CMD");
        assert_eq!(shell_name("fish"), "fish");
        assert_eq!(shell_name(".exe"), "");
    }

    /// The shells Windows offers are files at their install places, and only those start.
    #[cfg(windows)]
    #[test]
    fn windows_shells() {
        use super::{available_shells, is_listed_shell};
        let shells = available_shells();
        assert!(shells.iter().all(|s| std::path::Path::new(s).is_file() && is_listed_shell(s)), "{shells:?}");
        assert!(shells.iter().any(|s| shell_name(s).eq_ignore_ascii_case("cmd")), "{shells:?}");
        for s in ["cmd.exe", "pwsh", r"C:\Windows\System32\notepad.exe", ""] {
            assert!(!is_listed_shell(s), "{s}");
        }
    }

    /// Windows: a local shell runs in a pseudo console and shows what it prints, and its
    /// exit ends the session by itself, with its exit code.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn windows_local_shell_runs_and_ends() {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use crate::events::{Event, EventSink};

        struct Exits(Mutex<Vec<(Option<u32>, String)>>);
        impl EventSink for Exits {
            fn emit(&self, e: Event) {
                if let Event::TerminalExit { code, reason, .. } = e {
                    self.0.lock().unwrap().push((code, reason));
                }
            }
        }
        let d = tempfile::tempdir().unwrap();
        let exits = Arc::new(Exits(Mutex::new(Vec::new())));
        let core = crate::Core::new(crate::paths::Paths::at(d.path()), exits.clone()).unwrap();
        let cmd = super::listed_shells().into_iter().find(|s| shell_name(s).eq_ignore_ascii_case("cmd")).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        // The empty substring makes the printed line differ from the typed one.
        let typed = "echo wm-%COMSPEC:~0,0%ok & exit 7";
        let id = super::open_local(&core, 80, 24, Some(cmd), None, Some(typed.into()), Arc::new(move |b| into.lock().unwrap().extend(b))).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        let mut answered = false;
        while exits.0.lock().unwrap().is_empty() && Instant::now() < until {
            // The console asks where the cursor is and waits for the answer, which xterm.js
            // gives in the app.
            if !answered && seen.lock().unwrap().windows(4).any(|w| w == b"\x1b[6n") {
                core.terminals.write(&id, b"\x1b[1;1R".to_vec()).unwrap();
                answered = true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let shown = String::from_utf8_lossy(&seen.lock().unwrap()).into_owned();
        assert!(shown.contains("wm-ok"), "{shown:?}");
        assert_eq!(*exits.0.lock().unwrap(), [(Some(7), "exited".to_string())]);
    }
}
