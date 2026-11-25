//! Terminal sessions: remote PTYs over SSH (with auto-reconnect) and local shells.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use russh::ChannelMsg;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::events::{ConnState, Event};
use crate::model::{Host, Id, new_id, now_ms};
use crate::sanitize::shell_quote;
use crate::ssh::Connection;

/// Receives raw terminal output for one session.
pub type Output = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

enum Input {
    Data(Vec<u8>),
    Resize(u32, u32),
    Close,
}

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

// ------------------------------------------------------------------ remote

pub async fn open_remote(core: &Arc<Core>, host_id: &str, cols: u32, rows: u32, output: Output) -> Result<String> {
    let host = core.host(host_id)?;
    // Connect first so errors (auth, host key) surface to the caller.
    let conn = core.ssh.get(core, host_id).await?;
    let ch = open_shell(&conn, &host, cols, rows).await?;
    let id = new_id();
    let (tx, rx) = mpsc::unbounded_channel();
    let last_output = Arc::new(Mutex::new(Instant::now()));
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
    });
    tokio::spawn(run_remote(core.clone(), id.clone(), host, ch, cols, rows, output, rx, last_output));
    Ok(id)
}

async fn open_shell(conn: &Connection, host: &Host, cols: u32, rows: u32) -> Result<russh::Channel<russh::client::Msg>> {
    let ch = conn.handle.channel_open_session().await?;
    if host.agent_forwarding {
        let _ = ch.agent_forward(false).await;
    }
    for v in &host.env_vars {
        let _ = ch.set_env(false, v.name.clone(), v.value.clone()).await;
    }
    let _ = ch.set_env(false, "COLORTERM", "truecolor").await;
    ch.request_pty(false, "xterm-256color", cols.max(2), rows.max(1), 0, 0, &[]).await?;
    match host.tmux_session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            let q = shell_quote(name);
            // Fall back to a normal shell when tmux isn't installed.
            let cmd = format!("command -v tmux >/dev/null 2>&1 && exec tmux new-session -A -s {q} || exec \"${{SHELL:-/bin/sh}}\" -l");
            ch.exec(false, cmd.into_bytes()).await?;
        }
        None => ch.request_shell(false).await?,
    }
    if host.shell_integration {
        // Reports the working directory (OSC 7) before every prompt, for this session only.
        // One line that parses the same in sh, bash, zsh and fish: each shell only runs its own
        // part, inside `eval "…"`, so the others never see syntax they would reject.
        let snippet = SHELL_INTEGRATION;
        ch.data_bytes(snippet.as_bytes().to_vec()).await?;
    }
    if let Some(cmd) = host.startup_command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        ch.data_bytes(format!("{cmd}\n").into_bytes()).await?;
    }
    Ok(ch)
}

/// Typed into the remote shell when shell integration is on (leading space: kept out of history).
const SHELL_INTEGRATION: &str = r#" test -n "$BASH_VERSION" && eval "PROMPT_COMMAND='printf \"\033]7;file://%s%s\a\" \"\$HOSTNAME\" \"\$PWD\"'\"\${PROMPT_COMMAND:+;\$PROMPT_COMMAND}\""; test -n "$ZSH_VERSION" && eval "__wm_osc7() { printf '\033]7;file://%s%s\a' \"\$HOST\" \"\$PWD\"; }; precmd_functions+=(__wm_osc7)"; test -n "$FISH_VERSION" && eval "function __wm_osc7 --on-event fish_prompt; printf '\e]7;file://%s%s\a' (prompt_hostname) \$PWD; end"; true
"#;

#[allow(clippy::too_many_arguments)]
async fn run_remote(
    core: Arc<Core>,
    id: String,
    host: Host,
    first: russh::Channel<russh::client::Msg>,
    mut cols: u32,
    mut rows: u32,
    output: Output,
    mut rx: mpsc::UnboundedReceiver<Input>,
    last_output: Arc<Mutex<Instant>>,
) {
    let mut channel = Some(first);
    let mut backoff = 1u64;
    loop {
        let ch = match channel.take() {
            Some(c) => c,
            None => {
                // reconnect
                core.emit(Event::TerminalState { session_id: id.clone(), state: ConnState::Reconnecting });
                let attempt = async {
                    let conn = core.ssh.get(&core, &host.id).await?;
                    open_shell(&conn, &host, cols, rows).await
                };
                match attempt.await {
                    Ok(c) => {
                        backoff = 1;
                        output(b"\r\n\x1b[2m[watermelon] reconnected\x1b[0m\r\n".to_vec());
                        core.emit(Event::TerminalState { session_id: id.clone(), state: ConnState::Connected });
                        c
                    }
                    Err(Error::Cancelled) | Err(Error::HostKey(_)) | Err(Error::Auth(_)) => {
                        finish(&core, &id, None, "could not reconnect");
                        return;
                    }
                    Err(e) => {
                        output(format!("\r\n\x1b[2m[watermelon] {e}; retrying in {backoff}s…\x1b[0m\r\n").into_bytes());
                        let wait = tokio::time::sleep(Duration::from_secs(backoff));
                        tokio::pin!(wait);
                        loop {
                            tokio::select! {
                                _ = &mut wait => break,
                                inp = rx.recv() => match inp {
                                    Some(Input::Resize(c, r)) => { cols = c; rows = r; }
                                    Some(Input::Data(_)) => {}
                                    Some(Input::Close) | None => { finish(&core, &id, None, "closed"); return; }
                                }
                            }
                        }
                        backoff = (backoff * 2).min(30);
                        if backoff >= 30 && !host.auto_reconnect {
                            finish(&core, &id, None, "connection lost");
                            return;
                        }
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
                        output(data.to_vec());
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                    Some(ChannelMsg::ExitSignal { .. }) => exit = Some(exit.unwrap_or(255)),
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => break false,
                    _ => {}
                },
                inp = rx.recv() => match inp {
                    Some(Input::Data(d)) => { let _ = write.data_bytes(d).await; }
                    Some(Input::Resize(c, r)) => {
                        cols = c; rows = r;
                        let _ = write.window_change(c, r, 0, 0).await;
                    }
                    Some(Input::Close) | None => { let _ = write.close().await; break true; }
                }
            }
        };
        if closed_by_user {
            finish(&core, &id, exit, "closed");
            return;
        }
        if exit.is_some() {
            finish(&core, &id, exit, "exited");
            return;
        }
        // The channel died without an exit status: the connection dropped.
        if !host.auto_reconnect {
            output(b"\r\n\x1b[2m[watermelon] connection lost\x1b[0m\r\n".to_vec());
            finish(&core, &id, None, "connection lost");
            return;
        }
        output(b"\r\n\x1b[2m[watermelon] connection lost, reconnecting\xe2\x80\xa6\x1b[0m\r\n".to_vec());
        core.emit(Event::ConnectionState { host_id: host.id.clone(), state: ConnState::Reconnecting, message: None });
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn finish(core: &Core, id: &str, code: Option<u32>, reason: &str) {
    core.terminals.remove(id);
    core.emit(Event::TerminalExit { session_id: id.to_string(), code, reason: reason.into() });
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

pub fn open_local(
    core: &Arc<Core>,
    cols: u32,
    rows: u32,
    shell: Option<String>,
    cwd: Option<String>,
    command: Option<String>,
    output: Output,
) -> Result<String> {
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
    let mut child = pty.slave.spawn_command(cmd).map_err(|e| Error::Other(format!("could not start {shell}: {e}")))?;
    drop(pty.slave);
    let pid = child.process_id();
    let mut reader = pty.master.try_clone_reader().map_err(|e| Error::Other(e.to_string()))?;
    let mut writer = pty.master.take_writer().map_err(|e| Error::Other(e.to_string()))?;
    let master = pty.master;

    let id = new_id();
    let (tx, mut rx) = mpsc::unbounded_channel::<Input>();
    let last_output = Arc::new(Mutex::new(Instant::now()));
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
    });

    if let Some(c) = command.filter(|c| !c.trim().is_empty()) {
        // Typed into the shell so the user's aliases and functions apply, and the shell
        // stays open after the command ends.
        let _ = writer.write_all(format!("{c}\n").as_bytes());
    }

    // reader thread
    {
        let core = core.clone();
        let id = id.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        *last_output.lock().unwrap() = Instant::now();
                        output(buf[..n].to_vec());
                    }
                }
            }
            let code = child.wait().ok().map(|s| s.exit_code());
            finish(&core, &id, code, "exited");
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
                Input::Close => break,
            }
        }
        // Dropping the master hangs up the shell (SIGHUP).
        drop(writer);
        drop(master);
    });
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::SHELL_INTEGRATION;
    use std::process::Command;

    /// Runs the hook in each shell found on this machine, then fires that shell's prompt hook,
    /// and expects an OSC 7 report of the folder with no error output.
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
                assert!(stdout.contains("\x1b]7;file://"), "{shell} did not report its folder: {stdout:?}");
            }
        }
        assert!(ran > 0, "no shell to test with");
    }
}
