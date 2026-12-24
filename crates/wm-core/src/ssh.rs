//! SSH connections: one authenticated transport per host, shared by every terminal,
//! SFTP pane, tunnel and probe (each gets its own channel).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind, MethodSet, Preferred, cipher, compression, kex};
use russh_sftp::client::SftpSession;
use zeroize::Zeroizing;

use crate::core::{Core, ResolvedHost, SecretUse};
use crate::error::{Error, Result};
use crate::events::{ConnState, Event};
use crate::model::{ConnectionDetails, Host, Id, KnownHost, SecretBinding, now_ms};
use crate::prompts::{AuthAnswer, AuthPrompt, Choice, ChoicePrompt, HostKeyDecision, HostKeyPrompt, KnownKey, PromptField};
use crate::sshconfig::KnownHostsEntry;
use crate::texts::{Said, Texts};
use crate::{agentfwd, keys, sshconfig};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Includes time spent waiting for the user in prompts.
const AUTH_TIMEOUT: Duration = Duration::from_secs(6 * 60);
/// Opening a channel (a shell, SFTP, a forward) on a live connection: a server that never
/// answers must not hang the caller (or a lock it holds) forever.
pub(crate) const CHANNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const WINDOW_SIZE: u32 = 16 * 1024 * 1024;
const MAX_PACKET: u32 = 65535;
/// Public keys offered in one login (each RSA signature hash counting once): every one is
/// a failure in the server's log, and OpenSSH's MaxAuthTries (6) counts all methods. With
/// a vault key set only it (and its agent copy) goes out; without one, the agent's keys
/// do, the one that last worked for the host first.
const MAX_PUBLICKEY_TRIES: usize = 3;
const MAX_AGENT_ONLY_TRIES: usize = 5;
/// Keyboard-interactive limits: server text is cut to these before it is shown.
const MAX_KI_FIELDS: usize = 10;
const MAX_KI_LABEL_CHARS: usize = 128;
const MAX_KI_INSTRUCTIONS_BYTES: usize = 1024;
/// Forwarded-agent channels open at once on one connection.
const MAX_AGENT_CHANNELS: usize = 4;
/// "Allow for 10 minutes on this connection".
const AGENT_ALLOW_WINDOW: Duration = Duration::from_secs(10 * 60);
/// How often a live connection's latency is measured again.
const LATENCY_INTERVAL: Duration = Duration::from_secs(30);
/// A server that takes longer than this to answer a ping has no latency worth showing.
const PING_TIMEOUT: Duration = Duration::from_secs(10);
/// known_hosts files bigger than this are not read (a few hundred thousand entries).
const MAX_KNOWN_HOSTS_FILE: u64 = 16 * 1024 * 1024;
/// The system-wide known_hosts, read only for revocations.
const GLOBAL_KNOWN_HOSTS: &str = "/etc/ssh/ssh_known_hosts";

/// A remote (-R) forward registered on a connection: bound port -> local target.
#[derive(Clone)]
pub(crate) struct RemoteTarget {
    pub tunnel_id: Id,
    pub host: String,
    pub port: u16,
    pub counters: Arc<crate::tunnels::Counters>,
}

pub struct Connection {
    pub host_id: Id,
    pub label: String,
    pub handle: client::Handle<Client>,
    pub details: Mutex<ConnectionDetails>,
    /// Keeps jump connections alive for as long as this one lives.
    _via: Vec<Arc<Connection>>,
    pub(crate) remote_forwards: Arc<Mutex<HashMap<u32, RemoteTarget>>>,
    sftp: tokio::sync::Mutex<Option<Arc<SftpSession>>>,
    /// Held while an SFTP session is being opened (one at a time), apart from `sftp` so
    /// that a slow open never blocks `reset_sftp` or callers that already have a session.
    sftp_opening: tokio::sync::Mutex<()>,
}

#[derive(Debug, Default)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: Option<u32>,
}

impl ExecOutput {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

impl Connection {
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// The time a message takes to the server and back, in milliseconds (at least 1), or
    /// None when it doesn't answer. The better of two tries: right after a login the server
    /// is still starting the session and answers the first one late.
    pub async fn latency(&self) -> Option<u32> {
        let mut best: Option<Duration> = None;
        for _ in 0..2 {
            let sent = Instant::now();
            tokio::time::timeout(PING_TIMEOUT, self.handle.send_ping()).await.ok()?.ok()?;
            // A connection that closes meanwhile ends the wait without an answer.
            if self.is_closed() {
                return None;
            }
            let took = sent.elapsed();
            best = Some(best.map_or(took, |b| b.min(took)));
        }
        best.map(|d| (d.as_millis() as u32).max(1))
    }

    pub async fn disconnect(&self) {
        let _ = self.handle.disconnect(Disconnect::ByApplication, "bye", "en").await;
    }

    /// Runs a command on its own channel. Output is capped at `max_output` bytes per stream.
    /// Without `stdin` the command sees end-of-file at once. On timeout the channel is closed.
    pub async fn exec(&self, command: &str, stdin: Option<&[u8]>, timeout: Duration, max_output: usize) -> Result<ExecOutput> {
        let deadline = tokio::time::Instant::now() + timeout;
        let timed_out = || Error::Timeout(format!("“{}”", short(command)));
        let mut ch = tokio::time::timeout_at(deadline, self.handle.channel_open_session()).await.map_err(|_| timed_out())??;
        let run = async {
            ch.exec(true, command.as_bytes().to_vec()).await?;
            if let Some(input) = stdin {
                ch.data_bytes(input.to_vec()).await?;
            }
            ch.eof().await?;
            let mut out = ExecOutput::default();
            while let Some(msg) = ch.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        if out.stdout.len() < max_output {
                            out.stdout.extend_from_slice(&data);
                        }
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        if out.stderr.len() < max_output {
                            out.stderr.extend_from_slice(&data);
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status } => out.code = Some(exit_status),
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            out.stdout.truncate(max_output);
            out.stderr.truncate(max_output);
            Ok::<_, Error>(out)
        };
        let res = tokio::time::timeout_at(deadline, run).await;
        match res {
            Ok(r) => r,
            Err(_) => {
                // A plain russh channel stays open when dropped: close it on the server.
                let _ = tokio::time::timeout(Duration::from_secs(2), ch.close()).await;
                Err(timed_out())
            }
        }
    }

    /// Runs a POSIX sh command whatever the user's login shell is (fish, tcsh…).
    pub async fn exec_sh(&self, script: &str, stdin: Option<&[u8]>, timeout: Duration, max_output: usize) -> Result<ExecOutput> {
        self.exec(&format!("sh -c {}", crate::sanitize::shell_quote(script)), stdin, timeout, max_output).await
    }

    /// The shared SFTP session for this connection (opened on first use).
    pub async fn sftp(&self) -> Result<Arc<SftpSession>> {
        if let Some(s) = self.sftp.lock().await.as_ref() {
            return Ok(s.clone());
        }
        // One open at a time, and the session slot isn't held across it.
        let _opening = self.sftp_opening.lock().await;
        if let Some(s) = self.sftp.lock().await.as_ref() {
            return Ok(s.clone());
        }
        let deadline = tokio::time::Instant::now() + CHANNEL_OPEN_TIMEOUT;
        let timed_out = || Error::Timeout("opening SFTP".into());
        let ch = tokio::time::timeout_at(deadline, self.handle.channel_open_session()).await.map_err(|_| timed_out())??;
        match tokio::time::timeout_at(deadline, ch.request_subsystem(true, "sftp")).await {
            Ok(r) => r?,
            Err(_) => {
                // A plain russh channel stays open when dropped: close it on the server.
                let _ = tokio::time::timeout(Duration::from_secs(2), ch.close()).await;
                return Err(timed_out());
            }
        }
        let cfg = russh_sftp::client::Config {
            max_concurrent_reads: 64,
            max_concurrent_writes: 64,
            request_timeout_secs: 60,
            ..Default::default()
        };
        // From here the channel is a stream, which closes itself when dropped.
        let open = SftpSession::new_with_config(ch.into_stream(), cfg);
        let s = tokio::time::timeout_at(deadline, open).await.map_err(|_| timed_out())?.map_err(|e| Error::Sftp(format!("the server refused SFTP ({e})")))?;
        let s = Arc::new(s);
        *self.sftp.lock().await = Some(s.clone());
        Ok(s)
    }

    /// Drops a broken SFTP session so the next call opens a fresh one.
    pub async fn reset_sftp(&self) {
        *self.sftp.lock().await = None;
    }
}

fn short(s: &str) -> String {
    let s = s.lines().next().unwrap_or("");
    if s.chars().count() > 60 { format!("{}…", s.chars().take(60).collect::<String>()) } else { s.to_string() }
}

// ------------------------------------------------------------------ handler

pub struct Client {
    core: Weak<Core>,
    host_id: Option<Id>,
    host: String,
    port: u16,
    names: Arc<Mutex<Option<[String; 4]>>>,
    fingerprint: Arc<Mutex<Option<(String, String)>>>,
    hostkey_error: Arc<Mutex<Option<String>>>,
    /// How the host key was accepted, once it was.
    key_trust: Arc<Mutex<Option<KeyTrust>>>,
    /// The host key types this client offers (as key type names): a trusted type among
    /// them that the server didn't use means the server lacks the trusted key.
    key_types: Vec<String>,
    /// False when nobody is there to answer a host key prompt (see `unattended`).
    interactive: bool,
    remote_forwards: Arc<Mutex<HashMap<u32, RemoteTarget>>>,
    agent_forwarding: bool,
    agent: Arc<AgentState>,
    /// Set when the key exchange reached the host key check (the user may be prompted).
    reached_host_key: Arc<AtomicBool>,
}

/// Agent forwarding on one connection.
struct AgentState {
    label: String,
    /// "user@address:port" of this connection, for the prompt.
    target: String,
    /// A signature question is on screen for this connection.
    prompt_open: AtomicBool,
    /// "Allow for 10 minutes": signatures until then are not asked about, as long as the
    /// vault doesn't lock in between (the `Manager::agent_grants` it was given under).
    allowed_until: Mutex<Option<(Instant, u64)>>,
    channels: std::sync::atomic::AtomicUsize,
}

/// Clears a flag when dropped (the agent prompt is answered, or its task ends otherwise).
struct ClearOnDrop<'a>(&'a AtomicBool);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Counts an open agent channel for as long as it lives.
struct ChannelSlot(Arc<AgentState>);

impl Drop for ChannelSlot {
    fn drop(&mut self) {
        self.0.channels.fetch_sub(1, Ordering::SeqCst);
    }
}

impl AgentState {
    /// An "allow for 10 minutes" that still runs, given under the current `grants` epoch
    /// (the vault hasn't locked since).
    fn granted(&self, grants: u64) -> bool {
        self.allowed_until.lock().unwrap().is_some_and(|(until, given)| given == grants && Instant::now() < until)
    }

    /// Asks the user about one signature, unless this connection was allowed for a while.
    /// One question at a time: a server must not be able to stack prompts, so a request
    /// while one is open is refused.
    async fn approve(&self, core: &Weak<Core>, req: agentfwd::SignRequest) -> bool {
        let Some(core) = core.upgrade() else { return false };
        // A locked vault means the user stepped away: no agent use, and no question over
        // the lock screen.
        if !core.is_unlocked() {
            return false;
        }
        let grants = core.ssh.agent_grants.load(Ordering::SeqCst);
        if self.granted(grants) {
            return true;
        }
        if self.prompt_open.swap(true, Ordering::SeqCst) {
            return false;
        }
        let _open = ClearOnDrop(&self.prompt_open);
        let fp = req.fingerprint();
        let comment = agent_key_comment(&req.key_blob).await.map(|c| clean_server_text(&c, false)).filter(|c| !c.is_empty());
        let key = match &comment {
            Some(comment) => format!("the key “{comment}” ({fp})"),
            None => format!("the key {fp}"),
        };
        let (purpose_kind, word, purpose) = req.purpose_kind();
        // One message per purpose and per named or unnamed key: word order differs.
        let named = comment.as_deref().unwrap_or_default();
        let args = [("host", self.label.as_str()), ("target", self.target.as_str()), ("word", &word), ("name", named), ("fingerprint", &fp)];
        let variant = format!("core.agentUse.message.{purpose_kind}{}", if comment.is_some() { "Named" } else { "" });
        let tr = Texts::new()
            .with("title", "core.agentUse.title", &[])
            .with("message", &variant, &args)
            .with("choice.deny", "core.agentUse.deny", &[])
            .with("choice.window", "core.agentUse.window", &[])
            .with("choice.once", "core.agentUse.once", &[]);
        let prompt = ChoicePrompt {
            prompt_id: String::new(),
            title: "Allow agent use?".into(),
            message: format!(
                "{} ({}) asks your SSH agent to sign {} with {key}.\n\nOnly allow this if you just started that on the server: while it can use your agent, the server can log in elsewhere as you.",
                self.label,
                self.target,
                purpose
            ),
            choices: vec![
                Choice { id: "deny".into(), label: "Deny".into(), primary: false, danger: false },
                Choice { id: "window".into(), label: "Allow for 10 minutes on this connection".into(), primary: false, danger: true },
                Choice { id: "once".into(), label: "Allow once".into(), primary: true, danger: false },
            ],
            default_choice: "deny".into(),
            // A trust decision: only the isolated prompt window may answer it.
            secure: true,
            tr,
        };
        match core.prompts.ask_choice(core.sink.as_ref(), prompt).await.as_str() {
            "once" => true,
            "window" => {
                *self.allowed_until.lock().unwrap() = Some((Instant::now() + AGENT_ALLOW_WINDOW, grants));
                true
            }
            _ => false,
        }
    }
}

/// The comment the local agent has for a key, to name it in the prompt.
async fn agent_key_comment(blob: &[u8]) -> Option<String> {
    let mut agent = crate::sysagent::client().await.ok()?;
    let ids = tokio::time::timeout(Duration::from_secs(5), agent.request_identities()).await.ok()?.ok()?;
    ids.into_iter().find_map(|id| match id {
        AgentIdentity::PublicKey { key, comment } if key.to_bytes().ok().as_deref() == Some(blob) => Some(comment),
        _ => None,
    })
}

impl client::Handler for Client {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        self.reached_host_key.store(true, Ordering::Relaxed);
        let Some(core) = self.core.upgrade() else { return Ok(false) };
        let pk = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().clone().into(),
        };
        let fp = pk.fingerprint(HashAlg::Sha256).to_string();
        *self.fingerprint.lock().unwrap() = Some((pk.algorithm().to_string(), fp));
        let check = HostKeyCheck { host_id: self.host_id.as_deref(), host: &self.host, port: self.port, key_types: &self.key_types, interactive: self.interactive };
        match verify_host_key(&core, &check, &pk).await {
            Ok(Some(trust)) => {
                // A re-key presents the same key: keep the first answer.
                self.key_trust.lock().unwrap().get_or_insert(trust);
                Ok(true)
            }
            Ok(None) => {
                if self.hostkey_error.lock().unwrap().is_none() {
                    *self.hostkey_error.lock().unwrap() = Some("You did not trust the server's key".into());
                }
                Ok(false)
            }
            Err(e) => {
                *self.hostkey_error.lock().unwrap() = Some(e.to_string());
                Ok(false)
            }
        }
    }

    async fn kex_done(&mut self, _secret: Option<&[u8]>, names: &russh::Names, _s: &mut client::Session) -> std::result::Result<(), Self::Error> {
        *self.names.lock().unwrap() =
            Some([names.kex.as_ref().to_string(), names.cipher.as_ref().to_string(), names.client_mac.as_ref().to_string(), names.key.to_string()]);
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let target = self.remote_forwards.lock().unwrap().get(&connected_port).cloned();
        let Some(t) = target else {
            // dropping the handle rejects the channel
            return Ok(());
        };
        // The server decides how many of these it opens: cap them per tunnel.
        let Some(slot) = crate::tunnels::ConnectionSlot::take(&t.counters) else {
            log::debug!("remote forward {connected_port}: too many connections, refused");
            return Ok(());
        };
        reply.accept().await;
        log::debug!("remote forward {connected_port} for tunnel {}", t.tunnel_id);
        tokio::spawn(async move {
            let _slot = slot;
            let connect = tokio::net::TcpStream::connect((t.host.as_str(), t.port));
            let Ok(Ok(sock)) = tokio::time::timeout(CONNECT_TIMEOUT, connect).await else {
                let _ = channel.close().await;
                return;
            };
            crate::tunnels::pipe(sock, channel.into_stream(), t.counters).await;
        });
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        if !self.agent_forwarding {
            return Ok(());
        }
        if self.agent.channels.fetch_add(1, Ordering::SeqCst) >= MAX_AGENT_CHANNELS {
            self.agent.channels.fetch_sub(1, Ordering::SeqCst);
            return Ok(());
        }
        let slot = ChannelSlot(self.agent.clone());
        let (core, agent) = (self.core.clone(), self.agent.clone());
        // The channel goes through the filtering proxy, never straight to the agent: the
        // server may list keys, and each signature is confirmed (see `agentfwd`). This
        // handler returns at once; questions are asked from the proxy's own task, so the
        // connection (terminals, transfers) never waits for the user.
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(local) = crate::sysagent::connect().await else {
                drop(reply);
                return;
            };
            reply.accept().await;
            agentfwd::serve(channel.into_stream(), local, agentfwd::Timeouts::DEFAULT, |req| {
                let (core, agent) = (core.clone(), agent.clone());
                async move { agent.approve(&core, req).await }
            })
            .await;
        });
        Ok(())
    }

    // Channels a server has no business opening to a client: refused (dropping the handle
    // rejects them). Accepted and never read, each would also stall the connection.

    async fn server_channel_open_session(
        &mut self,
        _channel: russh::Channel<client::Msg>,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        Ok(())
    }

    async fn server_channel_open_direct_tcpip(
        &mut self,
        _channel: russh::Channel<client::Msg>,
        _host_to_connect: &str,
        _port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        Ok(())
    }

    async fn server_channel_open_x11(
        &mut self,
        _channel: russh::Channel<client::Msg>,
        _originator_address: &str,
        _originator_port: u32,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        Ok(())
    }

    async fn server_channel_open_direct_streamlocal(
        &mut self,
        _channel: russh::Channel<client::Msg>,
        _socket_path: &str,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        Ok(())
    }

    async fn server_channel_open_forwarded_streamlocal(
        &mut self,
        _channel: russh::Channel<client::Msg>,
        _socket_path: &str,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        Ok(())
    }
}

// ------------------------------------------------------------------ host keys

fn split_openssh(pk: &PublicKey) -> (String, String) {
    let line = pk.to_openssh().unwrap_or_default();
    let mut it = line.split_whitespace();
    (it.next().unwrap_or_default().to_string(), it.next().unwrap_or_default().to_string())
}

/// How a server's host key came to be accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyTrust {
    /// It was trusted before this connection (in the vault or ~/.ssh/known_hosts).
    Known,
    /// The user accepted it just now: a new host, a new key type or a replaced key. The
    /// server may not be the one the saved password belongs to, so saved passwords are
    /// not sent by themselves on this connection.
    JustAccepted,
}

/// What the saved keys say about the key a server just presented.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum KeyCheck {
    /// This exact key is trusted.
    Trusted,
    /// Nothing is known about this host.
    New,
    /// The host is known, but only with other key types (servers have one key per
    /// algorithm, and which one is used depends on negotiation). Treated like a first
    /// connection only when this client can't use any of the trusted types; otherwise it
    /// becomes a change (see `trusted_type_not_used`).
    NewKeyType,
    /// A different key of the same type was trusted before.
    Changed { algorithm: String, fingerprint: String, added_at: Option<i64> },
}

/// Compares per key type: only a different key of the *same* algorithm is a change.
/// Entries without an algorithm (older data) count as the same type, to stay strict.
pub(crate) fn check_saved_keys(saved: &[KnownHost], algorithm: &str, fingerprint: &str) -> KeyCheck {
    if saved.iter().any(|k| k.fingerprint == fingerprint) {
        return KeyCheck::Trusted;
    }
    if let Some(k) = saved.iter().find(|k| k.algorithm == algorithm || k.algorithm.is_empty()) {
        return KeyCheck::Changed { algorithm: k.algorithm.clone(), fingerprint: k.fingerprint.clone(), added_at: Some(k.added_at) };
    }
    if saved.is_empty() { KeyCheck::New } else { KeyCheck::NewKeyType }
}

/// The connection a host key is checked for.
pub(crate) struct HostKeyCheck<'a> {
    pub host_id: Option<&'a str>,
    pub host: &'a str,
    pub port: u16,
    /// Host key types a server holding them must use with this client (`offered_key_types`).
    pub key_types: &'a [String],
    /// False when nobody can be asked: a key that needs a decision fails the connection.
    pub interactive: bool,
}

/// The key type known_hosts stores for an algorithm ("ssh-rsa" for every RSA hash).
fn key_type_name(a: &Algorithm) -> String {
    match a {
        Algorithm::Rsa { .. } => "ssh-rsa".into(),
        other => other.as_str().to_string(),
    }
}

/// A known_hosts file, read only and bounded. Missing or unreadable: no entries.
fn read_known_hosts(path: &std::path::Path) -> Vec<KnownHostsEntry> {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else { return Vec::new() };
    let mut buf = Vec::new();
    if file.take(MAX_KNOWN_HOSTS_FILE + 1).read_to_end(&mut buf).is_err() || buf.len() as u64 > MAX_KNOWN_HOSTS_FILE {
        log::warn!("{} is unreadable or too large; it is ignored", path.display());
        return Vec::new();
    }
    sshconfig::parse_known_hosts(&String::from_utf8_lossy(&buf))
}

/// ~/.ssh/known_hosts: trusted keys and revocations.
fn user_known_hosts() -> Vec<KnownHostsEntry> {
    read_known_hosts(&crate::paths::home_dir().join(".ssh/known_hosts"))
}

/// /etc/ssh/ssh_known_hosts: read for revocations only.
fn global_known_hosts() -> Vec<KnownHostsEntry> {
    read_known_hosts(std::path::Path::new(GLOBAL_KNOWN_HOSTS))
}

/// Fingerprints of the keys marked @revoked for host:port.
pub(crate) fn revoked_fingerprints(entries: &[KnownHostsEntry], host: &str, port: u16) -> Vec<String> {
    sshconfig::known_hosts_lookup(entries, host, port)
        .into_iter()
        .filter(|e| e.marker.as_deref() == Some("@revoked"))
        .filter_map(|e| russh::keys::parse_public_key_base64(&e.key_b64).ok())
        .map(|k| k.fingerprint(HashAlg::Sha256).to_string())
        .collect()
}

/// A plain (trusting) known_hosts entry for a host: (key type, base64 blob, fingerprint).
type PlainEntry = (String, String, String);

/// The plain entries for host:port, without revoked keys.
fn plain_entries(entries: &[KnownHostsEntry], host: &str, port: u16, revoked: &[String]) -> Vec<PlainEntry> {
    sshconfig::known_hosts_lookup(entries, host, port)
        .into_iter()
        .filter(|e| e.marker.is_none())
        .filter_map(|e| {
            let fp = russh::keys::parse_public_key_base64(&e.key_b64).ok()?.fingerprint(HashAlg::Sha256).to_string();
            (!revoked.contains(&fp)).then(|| (e.algorithm.clone(), e.key_b64.clone(), fp))
        })
        .collect()
}

/// The keys trusted for a host, as (key type, fingerprint): the vault's, then plain
/// ~/.ssh/known_hosts entries; never a revoked one.
fn trusted_keys_from(vault: &[KnownHost], plain: &[PlainEntry], revoked: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        vault.iter().filter(|k| !revoked.contains(&k.fingerprint)).map(|k| (k.algorithm.clone(), k.fingerprint.clone())).collect();
    for (alg, _, fp) in plain {
        if !out.iter().any(|(_, f)| f == fp) {
            out.push((alg.clone(), fp.clone()));
        }
    }
    out
}

/// The host key types (as known_hosts names) a server can always use with this client
/// when it holds such a key. RSA counts only when SHA-1 ("ssh-rsa") signatures are
/// offered (legacy algorithms on): an older server whose RSA key can only sign with SHA-1
/// has to fall back to another type, and that is no sign of a changed key.
fn offered_key_types(preferred: &[Algorithm]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in preferred {
        let name = match a {
            Algorithm::Rsa { hash: None } => "ssh-rsa".to_string(),
            Algorithm::Rsa { .. } => continue,
            other => key_type_name(other),
        };
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// A trusted key whose type this client offers, if any. The trusted types come first in
/// the key exchange (`prefer_trusted`), so a server that still has such a key would have
/// used it: presenting another type means the trusted key is gone, or that someone who
/// doesn't hold it is answering. That is a change, not a first connection.
fn trusted_type_not_used<'a>(trusted: &'a [(String, String)], key_types: &[String]) -> Option<&'a (String, String)> {
    trusted.iter().find(|(alg, _)| key_types.contains(alg))
}

/// Strict trust-on-first-use. A changed key never connects silently, and a revoked one
/// never connects. Returns how the key was trusted, or None when the user rejected a new
/// key.
pub(crate) async fn verify_host_key(core: &Arc<Core>, c: &HostKeyCheck<'_>, pk: &PublicKey) -> Result<Option<KeyTrust>> {
    let (host, port) = (c.host, c.port);
    let fp = pk.fingerprint(HashAlg::Sha256).to_string();
    let (alg, b64) = split_openssh(pk);
    let user_entries = user_known_hosts();

    // Revocations first: whatever trusts the key, a revocation wins, and the vault stops
    // trusting it too.
    let mut revoked = revoked_fingerprints(&user_entries, host, port);
    revoked.extend(revoked_fingerprints(&global_known_hosts(), host, port));
    if revoked.contains(&fp) {
        let in_vault = core.read(|d| d.known_hosts.iter().any(|k| k.host == host && k.port == port && k.fingerprint == fp))?;
        if in_vault {
            core.mutate(|d| {
                d.known_hosts.retain(|k| !(k.host == host && k.port == port && k.fingerprint == fp));
                Ok(())
            })?;
        }
        return Err(Error::HostKey(format!(
            "the server's key ({fp}) is marked as revoked in known_hosts, so the connection was blocked and Watermelon no longer trusts it"
        )));
    }

    let saved: Vec<KnownHost> = core.read(|d| d.known_hosts.iter().filter(|k| k.host == host && k.port == port).cloned().collect())?;
    let mut check = check_saved_keys(&saved, &alg, &fp);
    if check == KeyCheck::Trusted {
        return Ok(Some(KeyTrust::Known));
    }

    // ~/.ssh/known_hosts (read only)
    let plain = plain_entries(&user_entries, host, port, &revoked);
    if plain.iter().any(|(_, b, _)| *b == b64) {
        learn(core, host, port, &alg, &fp, &b64, "known_hosts")?;
        return Ok(Some(KeyTrust::Known));
    }
    if matches!(check, KeyCheck::New | KeyCheck::NewKeyType) {
        if let Some((a, _, old_fp)) = plain.iter().find(|(a, _, _)| *a == alg) {
            check = KeyCheck::Changed { algorithm: a.clone(), fingerprint: old_fp.clone(), added_at: None };
        } else if !plain.is_empty() {
            check = KeyCheck::NewKeyType;
        }
    }

    let trusted = trusted_keys_from(&saved, &plain, &revoked);
    // A trusted type the server didn't use: a change, replacing every key of the host.
    let mut replaces_all = false;
    if check == KeyCheck::NewKeyType
        && let Some((a, f)) = trusted_type_not_used(&trusted, c.key_types)
    {
        let added_at = saved.iter().find(|k| k.fingerprint == *f).map(|k| k.added_at);
        check = KeyCheck::Changed { algorithm: a.clone(), fingerprint: f.clone(), added_at };
        replaces_all = true;
    }
    if !c.interactive {
        return Err(Error::HostKey(format!("the key of {host} needs your confirmation; connect to the host to review it")));
    }

    let changed = match &check {
        KeyCheck::Changed { algorithm, fingerprint, added_at } => Some((algorithm.clone(), fingerprint.clone(), *added_at)),
        _ => None,
    };
    // Show what is trusted when the server didn't offer it: this can also be an attacker
    // avoiding the trusted key.
    let known: Vec<KnownKey> = if check == KeyCheck::NewKeyType || replaces_all {
        trusted.into_iter().map(|(algorithm, fingerprint)| KnownKey { algorithm, fingerprint }).collect()
    } else {
        Vec::new()
    };
    let prompt = HostKeyPrompt {
        prompt_id: String::new(),
        host_id: c.host_id.map(String::from),
        host: host.to_string(),
        port,
        algorithm: alg.clone(),
        fingerprint: fp.clone(),
        randomart: keys::randomart(&format!("{alg} {b64}")),
        kind: match check {
            KeyCheck::Changed { .. } => "changed".into(),
            KeyCheck::NewKeyType => "newType".into(),
            _ => "new".into(),
        },
        saved_algorithm: changed.as_ref().map(|c| c.0.clone()),
        saved_fingerprint: changed.as_ref().map(|c| c.1.clone()),
        saved_at: changed.as_ref().and_then(|c| c.2),
        known,
    };
    let is_changed = changed.is_some();
    let decision = core.prompts.ask_host_key(core.sink.as_ref(), prompt).await;
    match (decision, is_changed) {
        (HostKeyDecision::Trust, false) => {
            // Keys of other types stay trusted next to the new one.
            learn(core, host, port, &alg, &fp, &b64, "watermelon")?;
            Ok(Some(KeyTrust::JustAccepted))
        }
        (HostKeyDecision::Replace, _) => {
            core.mutate(|d| {
                d.known_hosts.retain(|k| !(k.host == host && k.port == port && (replaces_all || k.algorithm == alg || k.algorithm.is_empty())));
                Ok(())
            })?;
            learn(core, host, port, &alg, &fp, &b64, "watermelon")?;
            Ok(Some(KeyTrust::JustAccepted))
        }
        (HostKeyDecision::Trust, true) => Err(Error::HostKey("a changed key can only be replaced deliberately".into())),
        (HostKeyDecision::Reject, true) => Err(Error::HostKey(format!("the host key of {host} changed; the connection was blocked"))),
        (HostKeyDecision::Reject, false) => Ok(None),
    }
}

fn learn(core: &Arc<Core>, host: &str, port: u16, alg: &str, fp: &str, b64: &str, source: &str) -> Result<()> {
    core.mutate(|d| {
        d.known_hosts.retain(|k| !(k.host == host && k.port == port && k.fingerprint == fp));
        d.known_hosts.push(KnownHost {
            host: host.into(),
            port,
            algorithm: alg.into(),
            fingerprint: fp.into(),
            public_key: b64.into(),
            added_at: now_ms(),
            source: source.into(),
        });
        Ok(())
    })
}

/// The keys trusted for host:port, as (key type, fingerprint): the vault's, then plain
/// entries of ~/.ssh/known_hosts. Revoked keys (in ~/.ssh/known_hosts or
/// /etc/ssh/ssh_known_hosts) are left out.
pub(crate) fn trusted_keys(core: &Core, host: &str, port: u16) -> Vec<(String, String)> {
    let vault: Vec<KnownHost> = core.read(|d| d.known_hosts.iter().filter(|k| k.host == host && k.port == port).cloned().collect()).unwrap_or_default();
    let user_entries = user_known_hosts();
    let mut revoked = revoked_fingerprints(&user_entries, host, port);
    revoked.extend(revoked_fingerprints(&global_known_hosts(), host, port));
    trusted_keys_from(&vault, &plain_entries(&user_entries, host, port, &revoked), &revoked)
}

/// Puts the host key types already trusted for the host first (as OpenSSH does): a
/// server that also has a key of a preferred type then keeps using the trusted one, and
/// a man in the middle can't dodge the "changed key" check by offering a type we've
/// never seen for that host. The rest keep their default order.
fn prefer_trusted(keys: &mut [Algorithm], trusted: &[String]) {
    let is_trusted = |a: &Algorithm| trusted.iter().any(|t| t == a.as_str() || (t == "ssh-rsa" && matches!(a, Algorithm::Rsa { .. })));
    keys.sort_by_key(|a| !is_trusted(a));
}

// ------------------------------------------------------------------ config

pub(crate) fn client_config(core: &Core, host: &Host) -> client::Config {
    let sec = core.settings().security;
    let legacy = host.legacy_algorithms || sec.legacy_algorithms;
    let mut kexes = if sec.pq_kex_first {
        vec![kex::MLKEM768X25519_SHA256, kex::CURVE25519, kex::CURVE25519_PRE_RFC_8731]
    } else {
        vec![kex::CURVE25519, kex::CURVE25519_PRE_RFC_8731, kex::MLKEM768X25519_SHA256]
    };
    kexes.extend([kex::DH_GEX_SHA256, kex::DH_G16_SHA512, kex::DH_G14_SHA256]);
    if legacy {
        kexes.push(kex::DH_G14_SHA1);
    }
    kexes.extend([kex::EXTENSION_SUPPORT_AS_CLIENT, kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT]);

    let mut keys = vec![
        Algorithm::Ed25519,
        Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 },
        Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP384 },
        Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP521 },
        Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
        Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
    ];
    if legacy {
        keys.push(Algorithm::Rsa { hash: None });
    }
    let trusted: Vec<String> = trusted_keys(core, &host.address, host.port).into_iter().map(|(a, _)| a).collect();
    prefer_trusted(&mut keys, &trusted);
    let compression = if host.compression { vec![compression::ZLIB, compression::ZLIB_LEGACY, compression::NONE] } else { vec![compression::NONE] };
    let ciphers = vec![cipher::CHACHA20_POLY1305, cipher::AES_256_GCM, cipher::AES_256_CTR, cipher::AES_192_CTR, cipher::AES_128_CTR];
    client::Config {
        window_size: WINDOW_SIZE,
        maximum_packet_size: MAX_PACKET,
        keepalive_interval: Some(keepalive_interval(host.keepalive_secs)),
        keepalive_max: 3,
        nodelay: true,
        inactivity_timeout: None,
        preferred: Preferred {
            kex: Cow::Owned(kexes),
            key: Cow::Owned(keys),
            cipher: Cow::Owned(ciphers),
            compression: Cow::Owned(compression),
            ..Preferred::default()
        },
        ..Default::default()
    }
}

/// Keepalives are never fully off: a connection that died without a word (a laptop
/// that moved networks, a dropped NAT entry) would otherwise look open forever, and every
/// terminal, transfer and tunnel on it would hang instead of reconnecting. "0" (off in
/// the host editor) keeps a slow one; very short intervals are raised so they don't flood.
fn keepalive_interval(secs: u32) -> Duration {
    Duration::from_secs(if secs == 0 { 120 } else { secs.clamp(10, 3600) as u64 })
}

// ------------------------------------------------------------------ manager

#[derive(Default)]
pub struct Manager {
    conns: tokio::sync::Mutex<HashMap<Id, Arc<Connection>>>,
    locks: Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>,
    /// Bumped when the user disconnects a host (`close`), so terminals don't reconnect it.
    closed: Mutex<HashMap<Id, u64>>,
    closed_all: AtomicU64,
    /// Bumped when the vault locks: "allow agent use for 10 minutes" grants made before
    /// no longer count.
    agent_grants: AtomicU64,
    /// The agent key (fingerprint) that last logged in to each host: tried first, so a
    /// working key isn't kept behind others the server rejects.
    agent_key_hint: Mutex<HashMap<Id, String>>,
}

impl Manager {
    /// The vault locked: ends every "allow for 10 minutes" agent grant.
    pub fn revoke_agent_grants(&self) {
        self.agent_grants.fetch_add(1, Ordering::SeqCst);
    }

    fn lock_for(&self, host_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(host_id.to_string()).or_default().clone()
    }

    /// Changes whenever the user closes this host's connection (or all connections).
    /// Terminals remember it when they open and stop reconnecting once it changed.
    pub fn close_generation(&self, host_id: &str) -> u64 {
        self.closed_all.load(Ordering::Relaxed) + self.closed.lock().unwrap().get(host_id).copied().unwrap_or(0)
    }

    /// The live connection to a host, connecting (and authenticating) if needed.
    /// Boxed so the jump-host and tunnel paths (which call back into `get`) type-check.
    pub fn get<'a>(&'a self, core: &'a Arc<Core>, host_id: &'a str) -> futures::future::BoxFuture<'a, Result<Arc<Connection>>> {
        self.get_via(core, host_id, Vec::new())
    }

    /// `visiting`: the hosts whose connection is waiting for this one (jump chains). A host
    /// already in it means the jump hosts loop.
    fn get_via<'a>(&'a self, core: &'a Arc<Core>, host_id: &'a str, visiting: Vec<Id>) -> futures::future::BoxFuture<'a, Result<Arc<Connection>>> {
        Box::pin(async move {
            if visiting.iter().any(|v| v == host_id) {
                return Err(jump_loop_error(core, &visiting, host_id));
            }
            if let Some(c) = self.existing(host_id).await {
                return Ok(c);
            }
            let mut visiting = visiting;
            visiting.push(host_id.to_string());
            let attempt = async {
                // The first jump host is connected before this host's lock is taken: waiting
                // for it while holding the lock could deadlock against a connection that
                // holds the jump host's lock and waits for this one (a loop that came in
                // with a sync, say).
                let first = core.resolve(host_id)?.jump_chain.first().cloned();
                let first_hop = match first {
                    Some(f) => {
                        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connecting, message: None });
                        Some(get_boxed(core.clone(), f, visiting.clone()).await?)
                    }
                    None => None,
                };
                let lock = self.lock_for(host_id);
                let _g = lock.lock().await;
                if let Some(c) = self.existing(host_id).await {
                    return Ok((c, false));
                }
                let c = connect(core, host_id, true, visiting, first_hop).await?;
                // Pooled before the lock is released: a caller waiting on it must find this
                // connection, not log in a second time.
                self.conns.lock().await.insert(host_id.to_string(), c.clone());
                Ok::<_, Error>((c, true))
            };
            match attempt.await {
                Ok((c, false)) => Ok(c),
                Ok((c, true)) => {
                    let (core2, id2) = (core.clone(), host_id.to_string());
                    tokio::spawn(async move { after_connect(core2, id2).await });
                    tokio::spawn(watch_latency(Arc::downgrade(core), Arc::downgrade(&c)));
                    Ok(c)
                }
                Err(e) => {
                    core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Failed, message: Some(e.to_string()) });
                    Err(e)
                }
            }
        })
    }

    pub async fn existing(&self, host_id: &str) -> Option<Arc<Connection>> {
        self.conns.lock().await.get(host_id).filter(|c| !c.is_closed()).cloned()
    }

    /// Closes the connection because the user asked: terminals on it end instead of
    /// reconnecting, dropped remote tunnels don't come back, and the same goes for hosts
    /// reached through it (otherwise their reconnects would bring this one back).
    pub async fn close(&self, core: &Core, host_id: &str) {
        let mut hosts = vec![host_id.to_string()];
        hosts.extend(core.read(|d| crate::core::jump_dependents(d, host_id)).unwrap_or_default());
        {
            let mut g = self.closed.lock().unwrap();
            for h in &hosts {
                *g.entry(h.clone()).or_default() += 1;
            }
        }
        // Its tunnels stop too: a local listener would otherwise reconnect the host on
        // the next client, and a dropped remote one would come back.
        for h in &hosts {
            core.tunnels.stop_host(h);
        }
        if let Some(c) = self.conns.lock().await.remove(host_id) {
            c.disconnect().await;
        }
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Disconnected, message: None });
    }

    pub async fn close_all(&self) {
        self.closed_all.fetch_add(1, Ordering::Relaxed);
        let all: Vec<_> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in all {
            c.disconnect().await;
        }
    }

    pub async fn connected(&self) -> Vec<ConnectionDetails> {
        self.conns.lock().await.values().filter(|c| !c.is_closed()).map(|c| c.details.lock().unwrap().clone()).collect()
    }
}

/// Reports a connection's latency now and every `LATENCY_INTERVAL`, until it closes. It
/// holds the connection only while a ping is on its way, so it never keeps one open.
async fn watch_latency(core: Weak<Core>, conn: Weak<Connection>) {
    loop {
        {
            let Some(c) = conn.upgrade().filter(|c| !c.is_closed()) else { return };
            let latency_ms = c.latency().await;
            let Some(core) = core.upgrade().filter(|_| !c.is_closed()) else { return };
            c.details.lock().unwrap().latency_ms = latency_ms;
            core.emit(Event::Latency { host_id: c.host_id.clone(), latency_ms });
        }
        tokio::time::sleep(LATENCY_INTERVAL).await;
    }
}

async fn after_connect(core: Arc<Core>, host_id: Id) {
    core.host_touch(&host_id);
    // detect the OS once for the host icon
    if let Ok(h) = core.host(&host_id)
        && h.os.is_none()
        && let Some(c) = core.ssh.existing(&host_id).await
        && let Ok(out) = c.exec_sh("cat /etc/os-release 2>/dev/null || uname -s", None, Duration::from_secs(10), 16 * 1024).await
    {
        let text = out.stdout_str();
        let id = text
            .lines()
            .find_map(|l| l.strip_prefix("ID="))
            .map(|v| v.trim_matches('"').to_lowercase())
            .or_else(|| text.lines().next().map(|l| l.trim().to_lowercase()))
            .unwrap_or_default();
        if !id.is_empty() {
            core.host_set_os(&host_id, &id);
        }
    }
    core.tunnels.autostart(&core, &host_id).await;
}

/// "Jump hosts form a loop: A → B → A"
fn jump_loop_error(core: &Core, visiting: &[Id], again: &str) -> Error {
    let label = |id: &str| core.host(id).map(|h| h.label).unwrap_or_else(|_| id.to_string());
    let start = visiting.iter().position(|v| v == again).unwrap_or(0);
    let mut names: Vec<String> = visiting[start..].iter().map(|id| label(id)).collect();
    names.push(label(again));
    Error::Invalid(format!("Jump hosts form a loop: {}", names.join(" → ")))
}

tokio::task_local! {
    /// Set while connecting for something the user isn't watching (a tunnel taking a new
    /// client): no prompt is shown, and a connection that needs one fails instead.
    static UNATTENDED: ();
}

/// Runs `f` without prompts: a host key that needs a decision, a password, a passphrase or
/// keyboard-interactive questions fail the connection instead of asking.
pub(crate) async fn unattended<F: std::future::Future>(f: F) -> F::Output {
    UNATTENDED.scope((), f).await
}

/// False inside `unattended`.
fn interactive() -> bool {
    UNATTENDED.try_with(|_| ()).is_err()
}

/// The error for a step that would have to ask the user while nobody is there.
fn needs_user(what: &str) -> Error {
    Error::Auth(format!("{what} is needed; connect to the host to enter it"))
}

/// Connects to a host, through its jump chain when it has one. `first_hop`: the first
/// jump host's connection, when the caller already has it.
pub(crate) async fn connect(core: &Arc<Core>, host_id: &str, announce: bool, visiting: Vec<Id>, first_hop: Option<Arc<Connection>>) -> Result<Arc<Connection>> {
    let r = core.resolve(host_id)?;
    if announce {
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connecting, message: None });
    }
    let conn = connect_chain(core, &r, announce, visiting, first_hop).await?;
    if announce {
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connected, message: None });
    }
    Ok(conn)
}

/// Breaks the async recursion get -> connect -> get (jump hosts) with a boxed future.
fn get_boxed(core: Arc<Core>, id: Id, visiting: Vec<Id>) -> futures::future::BoxFuture<'static, Result<Arc<Connection>>> {
    Box::pin(async move { core.ssh.get_via(&core, &id, visiting).await })
}

/// An unpooled connection for already-resolved settings (tests, key rotation checks).
pub(crate) async fn connect_resolved(core: &Arc<Core>, r: &ResolvedHost) -> Result<Arc<Connection>> {
    connect_chain(core, r, false, vec![r.host.id.clone()], None).await
}

/// `visiting` holds this host and the ones waiting for it. Every hop of the resolved
/// chain is checked against it, so a loop anywhere in the chain fails cleanly.
async fn connect_chain(core: &Arc<Core>, r: &ResolvedHost, announce: bool, visiting: Vec<Id>, first_hop: Option<Arc<Connection>>) -> Result<Arc<Connection>> {
    // The first hop is a normal (pooled) connection; the rest are tunneled through it.
    let mut via: Vec<Arc<Connection>> = Vec::new();
    if let Some((first, rest)) = r.jump_chain.split_first() {
        let mut seen = visiting;
        if !seen.iter().any(|v| v == &r.host.id) {
            seen.push(r.host.id.clone());
        }
        if seen.iter().any(|v| v == first) {
            return Err(jump_loop_error(core, &seen, first));
        }
        let mut cur = match first_hop.filter(|c| c.host_id == *first && !c.is_closed()) {
            Some(c) => c,
            None => get_boxed(core.clone(), first.clone(), seen.clone()).await?,
        };
        seen.push(first.clone());
        via.push(cur.clone());
        for hop in rest {
            if seen.iter().any(|v| v == hop) {
                return Err(jump_loop_error(core, &seen, hop));
            }
            seen.push(hop.clone());
            let hr = core.resolve(hop)?;
            cur = Box::pin(connect_over(core, Some(cur.clone()), &hr, via.clone(), false)).await?;
            via.push(cur.clone());
        }
    }
    let last = via.last().cloned();
    connect_over(core, last, r, via, announce).await
}

async fn connect_over(core: &Arc<Core>, through: Option<Arc<Connection>>, r: &ResolvedHost, via: Vec<Arc<Connection>>, announce: bool) -> Result<Arc<Connection>> {
    let host = &r.host;
    let config = Arc::new(client_config(core, host));
    let names = Arc::new(Mutex::new(None));
    let fingerprint = Arc::new(Mutex::new(None));
    let hostkey_error = Arc::new(Mutex::new(None));
    let key_trust = Arc::new(Mutex::new(None));
    let remote_forwards = Arc::new(Mutex::new(HashMap::new()));
    let reached_host_key = Arc::new(AtomicBool::new(false));
    let handler = Client {
        core: Arc::downgrade(core),
        host_id: Some(host.id.clone()),
        host: host.address.clone(),
        port: host.port,
        names: names.clone(),
        fingerprint: fingerprint.clone(),
        hostkey_error: hostkey_error.clone(),
        key_trust: key_trust.clone(),
        key_types: offered_key_types(&config.preferred.key),
        // The host key is checked from the SSH session's own task: the flag is read here.
        interactive: interactive(),
        remote_forwards: remote_forwards.clone(),
        agent_forwarding: host.agent_forwarding,
        agent: Arc::new(AgentState {
            label: host.label.clone(),
            target: r.secret_target().describe(),
            prompt_open: AtomicBool::new(false),
            allowed_until: Mutex::new(None),
            channels: std::sync::atomic::AtomicUsize::new(0),
        }),
        reached_host_key: reached_host_key.clone(),
    };
    let attempt = async {
        match &through {
            None => {
                let sock = match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect((host.address.as_str(), host.port))).await {
                    Err(_) => return Err(Error::Timeout(format!("connecting to {}:{}", host.address, host.port))),
                    Ok(Err(io)) => return Err(Error::Connection(format!("{}:{} — {io}", host.address, host.port))),
                    Ok(Ok(s)) => s,
                };
                let _ = sock.set_nodelay(true);
                client::connect_stream(config.clone(), sock, handler).await
            }
            Some(jump) => {
                let open = jump.handle.channel_open_direct_tcpip(host.address.clone(), host.port as u32, "127.0.0.1", 0);
                let ch = match tokio::time::timeout(CONNECT_TIMEOUT, open).await {
                    Err(_) => return Err(Error::Timeout(format!("reaching {}:{} through {}", host.address, host.port, jump.label))),
                    Ok(Err(e)) => return Err(Error::Connection(format!("{} could not reach {}:{} ({e})", jump.label, host.address, host.port))),
                    Ok(Ok(ch)) => ch,
                };
                client::connect_stream(config.clone(), ch.into_stream(), handler).await
            }
        }
    };
    // TCP (or the tunnel) and the key exchange are bounded tightly; once the host key is
    // being checked the user may be reading a prompt, so that part gets much longer.
    let watchdog = async {
        tokio::time::sleep(CONNECT_TIMEOUT * 2).await;
        if reached_host_key.load(Ordering::Relaxed) {
            tokio::time::sleep(AUTH_TIMEOUT).await;
        }
    };
    let attempt = tokio::select! {
        r = attempt => Some(r),
        _ = watchdog => None,
    };
    let handle = match attempt {
        None => return Err(Error::Timeout(format!("connecting to {}:{}", host.address, host.port))),
        Some(Err(e)) => {
            if let Some(msg) = hostkey_error.lock().unwrap().clone() {
                return Err(Error::HostKey(msg));
            }
            return Err(match e {
                Error::Io(io) => Error::Connection(format!("{}:{} — {io}", host.address, host.port)),
                Error::Ssh(russh::Error::Disconnect) => Error::Connection(format!("{} closed the connection", host.address)),
                other => other,
            });
        }
        Some(Ok(h)) => h,
    };
    if announce {
        core.emit(Event::ConnectionState { host_id: host.id.clone(), state: ConnState::Authenticating, message: None });
    }
    let mut handle = handle;
    let key_known = *key_trust.lock().unwrap() == Some(KeyTrust::Known);
    tokio::time::timeout(AUTH_TIMEOUT, authenticate(core, &mut handle, r, key_known))
        .await
        .map_err(|_| Error::Timeout(format!("authenticating with {}", host.address)))??;

    let n = names.lock().unwrap().clone().unwrap_or_default();
    let fp = fingerprint.lock().unwrap().clone().unwrap_or_default();
    let details = ConnectionDetails {
        host_id: host.id.clone(),
        server_version: String::new(),
        kex: n[0].clone(),
        cipher: n[1].clone(),
        mac: n[2].clone(),
        host_key_algorithm: if n[3].is_empty() { fp.0 } else { n[3].clone() },
        host_key_fingerprint: fp.1,
        user: r.user.clone(),
        latency_ms: None,
        connected_at: now_ms(),
        via: via.iter().map(|c| c.label.clone()).collect(),
    };
    Ok(Arc::new(Connection {
        host_id: host.id.clone(),
        label: host.label.clone(),
        handle,
        details: Mutex::new(details),
        _via: via,
        remote_forwards,
        sftp: tokio::sync::Mutex::new(None),
        sftp_opening: tokio::sync::Mutex::new(()),
    }))
}

// ------------------------------------------------------------------ authentication

fn allows(m: &Option<MethodSet>, k: MethodKind) -> bool {
    m.as_ref().map(|s| s.contains(&k)).unwrap_or(true)
}

fn remaining(res: &AuthResult) -> Option<MethodSet> {
    match res {
        AuthResult::Failure { remaining_methods, .. } => Some(remaining_methods.clone()),
        AuthResult::Success => None,
    }
}

/// Text a server chose, made safe to show next to the app's own: none of the characters
/// on the shared unsafe list (controls, bidi overrides and isolates, zero-width and other
/// invisible characters: `sanitize::is_unsafe_char`, the list the file names use too), so
/// it can't hide or reorder parts of what is shown. Line breaks become `\n`, or spaces
/// when `multiline` is false; tabs become spaces.
pub(crate) fn clean_server_text(s: &str, multiline: bool) -> String {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    s.chars()
        .filter_map(|c| match c {
            '\n' => Some(if multiline { '\n' } else { ' ' }),
            '\t' => Some(' '),
            c if crate::sanitize::is_unsafe_char(c) => None,
            c => Some(c),
        })
        .collect()
}

/// At most `max` characters, with "…" when cut.
fn cut_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// At most `max` bytes (on a character boundary), with "…" when cut.
fn cut_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// One keyboard-interactive round as a prompt. The title is the app's own; what the server
/// wrote (its name for the round, instructions and field labels) is cleaned and cut short,
/// and the name and instructions are shown apart, as the server's message. `note` is the
/// app's (why a saved password wasn't sent).
fn ki_prompt(label: &str, target: &SecretBinding, name: &str, instructions: &str, fields: &[(String, bool)], note: Option<Said>, can_remember: bool) -> Result<AuthPrompt> {
    if fields.len() > MAX_KI_FIELDS {
        return Err(Error::Auth(format!("the server asked {} questions at once (at most {MAX_KI_FIELDS} are answered)", fields.len())));
    }
    let name = cut_chars(clean_server_text(name, false).trim(), MAX_KI_LABEL_CHARS);
    let instructions = cut_bytes(clean_server_text(instructions, true).trim(), MAX_KI_INSTRUCTIONS_BYTES);
    let message = [name, instructions].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    let described = target.describe();
    let tr = Texts::new().with("title", "core.ki.title", &[("host", label), ("target", &described)]).said("instructions", note.as_ref());
    Ok(AuthPrompt {
        prompt_id: String::new(),
        kind: "keyboardInteractive".into(),
        title: format!("{label} ({described}) asks"),
        host: Some(format!("{}:{}", target.address, target.port)),
        user: Some(target.user.clone()),
        key_name: None,
        instructions: note.map(|n| n.text).unwrap_or_default(),
        fields: fields
            .iter()
            .map(|(l, echo)| PromptField { label: cut_chars(clean_server_text(l, false).trim(), MAX_KI_LABEL_CHARS), echo: *echo })
            .collect(),
        can_remember,
        error: None,
        server_message: (!message.is_empty()).then_some(message),
        tr,
    })
}

/// Whether a saved password may go out by itself. When not, the reason is shown to the
/// user, who types the password instead (and remembering it binds it to this account).
fn saved_password_use(binding: &SecretUse, key_known: bool, target: &SecretBinding) -> std::result::Result<(), Said> {
    // A key accepted just now (a new host, a new key type, a replaced key) may belong to
    // someone else: they would get the password.
    if !key_known {
        return Err(Said::new(
            "core.password.newKeyNote",
            &[],
            "A password is saved for this host, but this server's key was only just accepted, so it isn't sent by itself. Enter it to continue.",
        ));
    }
    match binding {
        SecretUse::Bound | SecretUse::Unbound => Ok(()),
        SecretUse::Elsewhere(list) => {
            let was: Vec<String> = list.iter().take(3).map(SecretBinding::describe).collect();
            let more = if list.len() > 3 { " and others" } else { "" };
            let (was, here) = (was.join(", "), target.describe());
            let key = if list.len() > 3 { "core.password.elsewhereMoreNote" } else { "core.password.elsewhereNote" };
            Err(Said::new(key, &[("was", &was), ("here", &here)], format!("The saved password was for {was}{more}, not {here}. Enter it again to use it here.")))
        }
    }
}

/// The RSA signature hashes to try, best first. SHA-1 ("ssh-rsa") only with legacy
/// algorithms on; a server that doesn't list its signature algorithms (no server-sig-algs)
/// gets SHA-512, then SHA-256. `best`: what the server listed (`best_supported_rsa_hash`).
fn rsa_hash_order(best: Option<Option<HashAlg>>, legacy: bool) -> Vec<Option<HashAlg>> {
    match best {
        Some(Some(h)) => vec![Some(h)],
        // It lists ssh-rsa (SHA-1) only.
        Some(None) => {
            if legacy {
                vec![None]
            } else {
                Vec::new()
            }
        }
        None => {
            let mut v = vec![Some(HashAlg::Sha512), Some(HashAlg::Sha256)];
            if legacy {
                v.push(None);
            }
            v
        }
    }
}

/// The hashes to sign with for a key: its own (`None`) unless it is RSA.
async fn signature_hashes(handle: &client::Handle<Client>, alg: &Algorithm, legacy: bool) -> std::result::Result<Vec<Option<HashAlg>>, russh::Error> {
    if !matches!(alg, Algorithm::Rsa { .. }) {
        return Ok(vec![None]);
    }
    Ok(rsa_hash_order(handle.best_supported_rsa_hash().await?, legacy))
}

/// Puts the agent key that last worked for the host first; the rest keep the agent's order.
fn order_agent_keys(ids: &mut [(PublicKey, String)], hint: Option<&str>) {
    if let Some(hint) = hint {
        ids.sort_by_key(|(_, fp)| fp != hint);
    }
}

/// A test of settings that aren't saved may point anywhere, and a vault key offered there
/// tells that server which key the user holds: an unencrypted one is offered only once the
/// user agrees (a passphrase-protected one asks for its passphrase anyway).
async fn may_offer_vault_key(core: &Arc<Core>, r: &ResolvedHost, key_id: &str) -> bool {
    if r.use_saved_secrets {
        return true;
    }
    // A key that is gone is reported by `load_key`.
    let Ok((rec, pem)) = core.key_record(key_id) else { return true };
    if keys::needs_passphrase(&Zeroizing::new(pem)) {
        return true;
    }
    if !interactive() {
        return false;
    }
    let message = format!(
        "These settings aren't saved yet, so Watermelon asks first: sign in to {} with the key “{}”? The server learns that you hold this key.",
        r.secret_target().describe(),
        rec.name
    );
    let (target, name) = (r.secret_target().describe(), rec.name.clone());
    crate::prompts::confirm(
        core,
        Said::new("core.offerKey.title", &[], "Offer this key?"),
        Said::new("core.offerKey.message", &[("target", &target), ("name", &name)], message),
        Said::new("core.offerKey.action", &[], "Use the key"),
    )
    .await
}

/// `key_known`: the host key was trusted before this connection (see `KeyTrust`).
async fn authenticate(core: &Arc<Core>, handle: &mut client::Handle<Client>, r: &ResolvedHost, key_known: bool) -> Result<()> {
    let user = r.user.clone();
    let host = &r.host;
    let legacy = host.legacy_algorithms || core.settings().security.legacy_algorithms;
    let target = r.secret_target();
    // Once the login is under way, a dropped connection is most likely the server ending
    // it after too many attempts: an authentication failure, so auto-reconnect doesn't
    // keep trying (and feeding fail2ban).
    let lost = |e: russh::Error| Error::Auth(format!("the server closed the connection during login ({e})"));
    let mut methods: Option<MethodSet> = match handle.authenticate_none(user.clone()).await? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure { remaining_methods, .. } => Some(remaining_methods),
    };
    let mut tried = Vec::new();
    // Methods that couldn't even be tried, for the final error.
    let mut skipped: Vec<String> = Vec::new();
    let mut publickey_tries = 0usize;

    // 1. A key from the vault. A key that is gone (deleted, not synced to this device) or
    // can't be unlocked doesn't end the login: the other methods still get their turn.
    let vault_fp: Option<String> = match &r.key_id {
        Some(kid) => core.read(|d| d.keys.iter().find(|k| k.id == *kid).map(|k| k.fingerprint.clone())).ok().flatten(),
        None => None,
    };
    let max_tries = if r.key_id.is_some() { MAX_PUBLICKEY_TRIES } else { MAX_AGENT_ONLY_TRIES };
    let mut vault_tried = false;
    if let Some(kid) = &r.key_id
        && allows(&methods, MethodKind::PublicKey)
        && !may_offer_vault_key(core, r, kid).await
    {
        // Declined: neither the key nor its agent copy goes to this server.
        vault_tried = true;
        skipped.push("the vault key wasn't offered to these unsaved settings".into());
    } else if let Some(kid) = &r.key_id
        && allows(&methods, MethodKind::PublicKey)
    {
        match load_key(core, kid, r.use_saved_secrets).await {
            Ok(key) => {
                tried.push("key");
                vault_tried = true;
                let hashes = signature_hashes(handle, &key.algorithm(), legacy).await.map_err(lost)?;
                if hashes.is_empty() {
                    skipped.push("the vault key is RSA and the server only takes SHA-1 RSA signatures (allow legacy algorithms to use it)".into());
                }
                for hash in hashes {
                    if publickey_tries >= max_tries || !allows(&methods, MethodKind::PublicKey) {
                        break;
                    }
                    publickey_tries += 1;
                    let res = handle.authenticate_publickey(user.clone(), PrivateKeyWithHashAlg::new(key.clone(), hash)).await.map_err(lost)?;
                    if res.success() {
                        return Ok(());
                    }
                    methods = remaining(&res);
                }
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => skipped.push(format!("the vault key was skipped: {e}")),
        }
    }

    // 2. The system agent. With a vault key set, only that same key (the agent may hold
    // it unlocked), like IdentitiesOnly: other keys would only identify the user to the
    // server and use up attempts.
    if r.use_agent
        && allows(&methods, MethodKind::PublicKey)
        && publickey_tries < max_tries
        && let Ok(mut agent) = crate::sysagent::client().await
    {
        let mut ids: Vec<(PublicKey, String)> = agent
            .request_identities()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| match id {
                AgentIdentity::PublicKey { key, .. } => {
                    let fp = key.fingerprint(HashAlg::Sha256).to_string();
                    Some((key, fp))
                }
                _ => None,
            })
            .collect();
        let hint = core.ssh.agent_key_hint.lock().unwrap().get(&host.id).cloned();
        order_agent_keys(&mut ids, hint.as_deref());
        'keys: for (key, fp) in ids {
            if let Some(want) = &vault_fp
                && (vault_tried || *want != fp)
            {
                continue;
            }
            for hash in signature_hashes(handle, &key.algorithm(), legacy).await.map_err(lost)? {
                if publickey_tries >= max_tries || !allows(&methods, MethodKind::PublicKey) {
                    break 'keys;
                }
                if !tried.contains(&"agent") {
                    tried.push("agent");
                }
                publickey_tries += 1;
                match handle.authenticate_publickey_with(user.clone(), key.clone(), hash, &mut agent).await {
                    Ok(AuthResult::Success) => {
                        if r.use_saved_secrets {
                            core.ssh.agent_key_hint.lock().unwrap().insert(host.id.clone(), fp);
                        }
                        return Ok(());
                    }
                    Ok(res) => methods = remaining(&res),
                    // The agent didn't sign (a key that needs confirmation, refused).
                    Err(_) => continue 'keys,
                }
            }
        }
    }

    // A saved password goes out by itself only to the account it was confirmed for, and
    // only if this server's key was trusted before this connection.
    let saved = if r.use_saved_secrets { core.saved_password(&r.secret_owner, &target) } else { None };
    let (auto, note) = match &saved {
        None => (None, None),
        Some((pw, binding)) => match saved_password_use(binding, key_known, &target) {
            Ok(()) => (Some(pw), None),
            Err(why) => (None, Some(why)),
        },
    };
    // Saved before bindings existed: it is bound to this account once it works here.
    let bind_on_success = matches!(&saved, Some((_, SecretUse::Unbound)));
    // A test of unsaved settings can't remember a password: the record isn't saved.
    let can_remember = r.use_saved_secrets;

    // 3. Password (saved, or asked for).
    if r.use_password && allows(&methods, MethodKind::Password) {
        tried.push("password");
        let mut error = None;
        if let Some(pw) = auto {
            let res = handle.authenticate_password(user.clone(), pw.as_str()).await.map_err(lost)?;
            if res.success() {
                if bind_on_success {
                    core.bind_password(&r.secret_owner, &target);
                }
                return Ok(());
            }
            methods = remaining(&res);
            error = Some(Said::new("core.password.savedRejected", &[], "The saved password was rejected"));
        }
        for _ in 0..3 {
            if !allows(&methods, MethodKind::Password) {
                break;
            }
            if !interactive() {
                return Err(needs_user("A password"));
            }
            let Some(ans) = ask_password(core, host, &user, error.clone(), note.clone(), can_remember).await else {
                return Err(Error::Cancelled);
            };
            let pw = ans.answers.first().cloned().unwrap_or_default();
            let res = handle.authenticate_password(user.clone(), pw.as_str()).await.map_err(lost)?;
            if res.success() {
                if ans.remember && can_remember {
                    core.save_password(&r.secret_owner, &pw, &target);
                }
                return Ok(());
            }
            methods = remaining(&res);
            error = Some(Said::new("core.password.wrong", &[], "Wrong password, try again"));
        }
    }

    // 4. Keyboard-interactive (passwords, one-time codes).
    if r.use_keyboard_interactive && allows(&methods, MethodKind::KeyboardInteractive) {
        tried.push("keyboard-interactive");
        let mut reply = handle.authenticate_keyboard_interactive_start(user.clone(), None::<String>).await.map_err(lost)?;
        let mut used_saved = false;
        // A typed password the user asked to remember: saved once the login succeeds.
        let mut remember: Option<Zeroizing<String>> = None;
        for _ in 0..8 {
            match reply {
                KeyboardInteractiveAuthResponse::Success => {
                    if let Some(pw) = remember {
                        core.save_password(&r.secret_owner, &pw, &target);
                    } else if used_saved && bind_on_success {
                        core.bind_password(&r.secret_owner, &target);
                    }
                    return Ok(());
                }
                KeyboardInteractiveAuthResponse::Failure { .. } => break,
                KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                    if prompts.is_empty() {
                        reply = handle.authenticate_keyboard_interactive_respond(vec![]).await.map_err(lost)?;
                        continue;
                    }
                    let single_password = prompts.len() == 1 && !prompts[0].echo && prompts[0].prompt.to_lowercase().contains("password");
                    if single_password
                        && !used_saved
                        && let Some(pw) = auto
                    {
                        used_saved = true;
                        reply = handle.authenticate_keyboard_interactive_respond(vec![pw.to_string()]).await.map_err(lost)?;
                        continue;
                    }
                    if !interactive() {
                        return Err(needs_user("An answer to the server's login questions"));
                    }
                    let fields: Vec<(String, bool)> = prompts.iter().map(|p| (p.prompt.clone(), p.echo)).collect();
                    let prompt = ki_prompt(&host.label, &target, &name, &instructions, &fields, note.clone().filter(|_| single_password), single_password && can_remember)?;
                    let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
                    if single_password && ans.remember && can_remember {
                        remember = ans.answers.first().cloned();
                    }
                    let answers: Vec<String> = ans.answers.iter().map(|s| s.to_string()).collect();
                    reply = handle.authenticate_keyboard_interactive_respond(answers).await.map_err(lost)?;
                }
            }
        }
    }

    let offered = methods.map(|m| m.iter().map(|k| format!("{k:?}").to_lowercase()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let notes = if skipped.is_empty() { String::new() } else { format!("; {}", skipped.join("; ")) };
    Err(Error::Auth(if tried.is_empty() {
        format!("no usable method (the server offers: {offered}){notes}")
    } else {
        format!("the server rejected {} (it offers: {offered}){notes}", tried.join(", "))
    }))
}

async fn ask_password(core: &Arc<Core>, host: &Host, user: &str, error: Option<Said>, note: Option<Said>, can_remember: bool) -> Option<AuthAnswer> {
    let tr = Texts::new()
        .with("title", "core.password.title", &[("user", user), ("host", &host.label)])
        .with("field.0", "core.field.password", &[])
        .said("instructions", note.as_ref())
        .said("error", error.as_ref());
    let prompt = AuthPrompt {
        prompt_id: String::new(),
        kind: "password".into(),
        title: format!("Password for {user}@{}", host.label),
        host: Some(format!("{}:{}", host.address, host.port)),
        user: Some(user.to_string()),
        key_name: None,
        instructions: note.map(|n| n.text).unwrap_or_default(),
        fields: vec![PromptField { label: "Password".into(), echo: false }],
        can_remember,
        error: error.map(|e| e.text),
        server_message: None,
        tr,
    };
    core.prompts.ask_auth(core.sink.as_ref(), prompt).await
}

/// Refuses key material that isn't the key its record describes (a crafted backup or
/// sync could pair a record with someone else's key).
fn check_key_matches(rec: &crate::model::KeyRecord, key: &PrivateKey) -> Result<()> {
    if key.public_key().fingerprint(HashAlg::Sha256).to_string() == rec.fingerprint {
        Ok(())
    } else {
        Err(Error::Key(format!("the stored key “{}” doesn't match its fingerprint, so it wasn't used", rec.name)))
    }
}

/// Decrypts a vault key, asking for its passphrase when needed. Unlocked keys are cached;
/// `use_cache` false skips the cache (a test of unsaved settings).
pub(crate) async fn load_key(core: &Arc<Core>, key_id: &str, use_cache: bool) -> Result<Arc<PrivateKey>> {
    if use_cache && let Some(k) = core.cached_key(key_id) {
        return Ok(k);
    }
    let (rec, pem) = core.key_record(key_id)?;
    let pem = Zeroizing::new(pem);
    // Refuse unreasonable KDF settings before asking for anything.
    keys::check_import_kdf(&pem)?;
    if !keys::needs_passphrase(&pem) {
        // Decoding can be slow (RSA): keep it off the async workers.
        let p = pem.clone();
        let k = tokio::task::spawn_blocking(move || keys::decode(&p, None)).await.map_err(|e| Error::Other(e.to_string()))??;
        check_key_matches(&rec, &k)?;
        return Ok(Arc::new(k));
    }
    let mut error = None;
    for _ in 0..3 {
        if !interactive() {
            return Err(needs_user(&format!("The passphrase of the key “{}”", rec.name)));
        }
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "passphrase".into(),
            title: format!("Unlock key “{}”", rec.name),
            host: None,
            user: None,
            key_name: Some(rec.name.clone()),
            instructions: "The key stays unlocked in memory for an hour, or until Watermelon locks.".into(),
            fields: vec![PromptField { label: "Passphrase".into(), echo: false }],
            can_remember: false,
            error: error.clone(),
            server_message: None,
            tr: Texts::new()
                .with("title", "core.keyPassphrase.title", &[("name", &rec.name)])
                .with("instructions", "core.keyPassphrase.instructions", &[])
                .with("field.0", "core.field.passphrase", &[])
                .with("error", "core.key.error.wrongPassphrase", &[]),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let pass = ans.answers.first().cloned().unwrap_or_default();
        // The passphrase KDF is deliberately slow: keep it off the async workers.
        let pem2 = pem.clone();
        let decoded = tokio::task::spawn_blocking(move || keys::decode(&pem2, Some(&pass))).await.map_err(|e| Error::Other(e.to_string()))?;
        match decoded {
            Ok(k) => {
                check_key_matches(&rec, &k)?;
                let k = Arc::new(k);
                core.cache_key(key_id, k.clone());
                return Ok(k);
            }
            Err(_) => error = Some("Wrong passphrase".into()),
        }
    }
    Err(Error::Auth(format!("could not unlock key “{}”", rec.name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(alg: &str, fp: &str) -> KnownHost {
        KnownHost { host: "web".into(), port: 22, algorithm: alg.into(), fingerprint: fp.into(), added_at: 7, ..Default::default() }
    }

    /// A fresh public key as (key type, base64 blob, fingerprint).
    fn public(alg: &str) -> (String, String, String) {
        let key = keys::generate(alg, "").unwrap();
        let (t, b64) = split_openssh(key.public_key());
        (t, b64, key.fingerprint(HashAlg::Sha256).to_string())
    }

    #[test]
    fn revoked_keys_are_found_and_never_trusted() {
        let (t1, k1, f1) = public("ed25519");
        let (t2, k2, f2) = public("ed25519");
        let (t3, k3, f3) = public("ecdsa-p256");
        let text = format!(
            "web {t1} {k1}\n@revoked web {t2} {k2}\nweb {t2} {k2}\n@revoked * {t3} {k3}\nother {t3} {k3}\n@revoked [web]:2222 {t1} {k1}\n"
        );
        let entries = sshconfig::parse_known_hosts(&text);
        let revoked = revoked_fingerprints(&entries, "web", 22);
        assert!(revoked.contains(&f2) && revoked.contains(&f3), "{revoked:?}");
        assert!(!revoked.contains(&f1), "revocations are per host pattern");
        let mut on_2222 = revoked_fingerprints(&entries, "web", 2222);
        on_2222.sort();
        let mut want = vec![f1.clone(), f3.clone()];
        want.sort();
        assert_eq!(on_2222, want);
        // A key listed both plain and revoked is not trusted.
        let plain = plain_entries(&entries, "web", 22, &revoked);
        assert_eq!(plain.iter().map(|(_, _, f)| f.clone()).collect::<Vec<_>>(), vec![f1.clone()]);
        // Nor when the vault trusts it.
        let vault = vec![known(&t2, &f2), known(&t3, "SHA256:other")];
        let trusted = trusted_keys_from(&vault, &plain, &revoked);
        assert_eq!(trusted, vec![(t3.clone(), "SHA256:other".to_string()), (t1, f1)]);
    }

    #[test]
    fn a_trusted_type_the_server_skipped_is_a_change() {
        let offered: Vec<String> = ["ssh-ed25519", "ecdsa-sha2-nistp256", "ssh-rsa"].map(String::from).to_vec();
        let trusted = vec![("ssh-dss".to_string(), "SHA256:dsa".to_string()), ("ecdsa-sha2-nistp256".to_string(), "SHA256:ec".to_string())];
        assert_eq!(trusted_type_not_used(&trusted, &offered), Some(&trusted[1]));
        // Only types this client can't use at all leave it a plain new key type.
        assert_eq!(trusted_type_not_used(&trusted[..1], &offered), None);
        assert_eq!(key_type_name(&Algorithm::Rsa { hash: Some(HashAlg::Sha512) }), "ssh-rsa");
        assert_eq!(key_type_name(&Algorithm::Ed25519), "ssh-ed25519");
    }

    #[test]
    fn rsa_never_falls_back_to_sha1_by_itself() {
        let (s512, s256) = (Some(HashAlg::Sha512), Some(HashAlg::Sha256));
        assert_eq!(rsa_hash_order(Some(s256), false), vec![s256]);
        assert_eq!(rsa_hash_order(None, false), vec![s512, s256], "no server-sig-algs: SHA-2 only");
        assert_eq!(rsa_hash_order(None, true), vec![s512, s256, None]);
        assert!(rsa_hash_order(Some(None), false).is_empty(), "a SHA-1-only server needs legacy algorithms");
        assert_eq!(rsa_hash_order(Some(None), true), vec![None]);
    }

    #[test]
    fn saved_passwords_go_out_only_to_their_account_over_a_known_key() {
        let here = SecretBinding { address: "web".into(), port: 22, user: "deploy".into() };
        let there = SecretBinding { address: "10.0.0.9".into(), ..here.clone() };
        assert!(saved_password_use(&SecretUse::Bound, true, &here).is_ok());
        assert!(saved_password_use(&SecretUse::Unbound, true, &here).is_ok(), "bound on first use");
        let why = saved_password_use(&SecretUse::Elsewhere(vec![there.clone()]), true, &here).unwrap_err();
        assert!(why.text.contains("deploy@10.0.0.9:22") && why.text.contains("deploy@web:22"), "{}", why.text);
        assert_eq!(why.tr.unwrap().args["here"], "deploy@web:22", "the UI's text gets the same accounts");
        // A key accepted on this very connection (new host, new type, replaced key) never.
        for b in [SecretUse::Bound, SecretUse::Unbound] {
            assert!(saved_password_use(&b, false, &here).is_err());
        }
        assert_eq!(SecretBinding { address: "::1".into(), ..here }.describe(), "deploy@[::1]:22");
    }

    #[test]
    fn server_text_is_cleaned_and_capped() {
        assert_eq!(clean_server_text("a\u{1b}[31mb\u{202e}c\u{200b}d\u{2066}e\u{9b}f\u{7f}g", false), "a[31mbcdefg");
        assert_eq!(clean_server_text("one\r\ntwo\rthree\tfour", true), "one\ntwo\nthree four");
        assert_eq!(clean_server_text("one\ntwo", false), "one two");

        let target = SecretBinding { address: "web".into(), port: 2222, user: "me".into() };
        let fields = vec![("Password:\u{202e}".to_string(), false), ("x".repeat(500), true)];
        let p = ki_prompt("Web", &target, "Pretend\u{1b}]0;title", &"i".repeat(5000), &fields, Some(Said::plain("note")), true).unwrap();
        assert_eq!(p.title, "Web (me@web:2222) asks", "the title is the app's");
        assert_eq!(p.instructions, "note");
        let msg = p.server_message.unwrap();
        assert!(msg.starts_with("Pretend]0;title\n") && msg.len() <= MAX_KI_LABEL_CHARS + MAX_KI_INSTRUCTIONS_BYTES + 8, "{}", msg.len());
        assert_eq!(p.fields[0].label, "Password:");
        assert_eq!(p.fields[1].label.chars().count(), MAX_KI_LABEL_CHARS + 1);
        let empty = ki_prompt("Web", &target, "  ", "", &fields, None, false).unwrap();
        assert!(empty.server_message.is_none());
        let many = vec![("q".to_string(), true); MAX_KI_FIELDS + 1];
        assert!(ki_prompt("Web", &target, "", "", &many, None, false).is_err());
    }

    #[test]
    fn keepalives_are_never_off() {
        assert_eq!(keepalive_interval(0), Duration::from_secs(120));
        assert_eq!(keepalive_interval(1), Duration::from_secs(10));
        assert_eq!(keepalive_interval(30), Duration::from_secs(30));
    }

    #[test]
    fn rsa_counts_as_offered_only_with_sha1() {
        let modern = vec![Algorithm::Ed25519, Algorithm::Rsa { hash: Some(HashAlg::Sha512) }, Algorithm::Rsa { hash: Some(HashAlg::Sha256) }];
        assert_eq!(offered_key_types(&modern), vec!["ssh-ed25519".to_string()]);
        // A trusted RSA key skipped by a server that can't sign SHA-2 with it is a new key
        // type (asked with the fingerprint check), not a change.
        let trusted = vec![("ssh-rsa".to_string(), "SHA256:rsa".to_string())];
        assert_eq!(trusted_type_not_used(&trusted, &offered_key_types(&modern)), None);
        let mut legacy = modern.clone();
        legacy.push(Algorithm::Rsa { hash: None });
        assert_eq!(offered_key_types(&legacy), vec!["ssh-ed25519".to_string(), "ssh-rsa".to_string()]);
        assert_eq!(trusted_type_not_used(&trusted, &offered_key_types(&legacy)), Some(&trusted[0]));
    }

    #[test]
    fn the_agent_key_that_worked_goes_first() {
        let keys: Vec<(PublicKey, String)> = (0..4)
            .map(|i| {
                let k = keys::generate("ed25519", "").unwrap();
                (k.public_key().clone(), format!("fp{i}"))
            })
            .collect();
        let mut ids = keys.clone();
        order_agent_keys(&mut ids, Some("fp3"));
        assert_eq!(ids.iter().map(|(_, f)| f.as_str()).collect::<Vec<_>>(), ["fp3", "fp0", "fp1", "fp2"]);
        let mut ids = keys.clone();
        order_agent_keys(&mut ids, None);
        assert_eq!(ids.iter().map(|(_, f)| f.as_str()).collect::<Vec<_>>(), ["fp0", "fp1", "fp2", "fp3"]);
    }

    fn test_core() -> (tempfile::TempDir, Arc<Core>) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(crate::paths::Paths::at(dir.path()), Arc::new(crate::events::NullSink)).unwrap();
        core.vault_create_fast_for_tests("test master password").unwrap();
        (dir, core)
    }

    #[tokio::test]
    async fn agent_use_ends_with_the_lock() {
        let (_dir, core) = test_core();
        let agent = AgentState {
            label: "web".into(),
            target: "me@web:22".into(),
            prompt_open: AtomicBool::new(false),
            allowed_until: Mutex::new(None),
            channels: std::sync::atomic::AtomicUsize::new(0),
        };
        let req = agentfwd::SignRequest { key_blob: b"k".to_vec(), data: b"d".to_vec() };
        // "Allow for 10 minutes" holds while the vault stays unlocked…
        let grants = core.ssh.agent_grants.load(Ordering::SeqCst);
        *agent.allowed_until.lock().unwrap() = Some((Instant::now() + AGENT_ALLOW_WINDOW, grants));
        assert!(agent.approve(&Arc::downgrade(&core), req.clone()).await);
        // …and a lock ends it, and refuses everything while locked (no prompt either).
        core.vault_lock();
        assert!(!agent.granted(core.ssh.agent_grants.load(Ordering::SeqCst)));
        assert!(!agent.approve(&Arc::downgrade(&core), req).await);
        assert!(!agent.prompt_open.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_unsaved_test_asks_before_offering_a_vault_key() {
        let (_dir, core) = test_core();
        let plain = core.key_add(&keys::generate("ed25519", "").unwrap(), "plain", None, None).unwrap();
        let locked = core.key_add(&keys::generate("ed25519", "").unwrap(), "locked", Some("pw"), None).unwrap();
        let h = core.host_save(Host { label: "web".into(), address: "web.example".into(), ..Default::default() }).unwrap();
        let mut r = core.resolve(&h.id).unwrap();
        assert!(may_offer_vault_key(&core, &r, &plain.id).await, "saved settings: no question");
        r.use_saved_secrets = false;
        // Nobody to ask: not offered.
        assert!(!unattended(may_offer_vault_key(&core, &r, &plain.id)).await);
        // A passphrase-protected key asks for its passphrase anyway.
        assert!(unattended(may_offer_vault_key(&core, &r, &locked.id)).await);
    }

    #[tokio::test]
    async fn unattended_connections_never_prompt() {
        assert!(interactive());
        assert!(!unattended(async { interactive() }).await);
        assert!(interactive());
    }

    #[test]
    fn trusted_key_types_come_first() {
        let default = || {
            vec![
                Algorithm::Ed25519,
                Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 },
                Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
                Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
            ]
        };
        let mut keys = default();
        prefer_trusted(&mut keys, &["ecdsa-sha2-nistp256".into()]);
        assert_eq!(keys[0], Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 });
        assert_eq!(keys[1], Algorithm::Ed25519, "the rest keep their order");
        let mut keys = default();
        prefer_trusted(&mut keys, &["ssh-rsa".into()]);
        assert!(matches!(keys[0], Algorithm::Rsa { hash: Some(HashAlg::Sha512) }) && matches!(keys[1], Algorithm::Rsa { .. }));
        let mut keys = default();
        prefer_trusted(&mut keys, &[]);
        assert_eq!(keys, default());
    }

    #[test]
    fn host_keys_are_compared_per_algorithm() {
        let saved = vec![known("ecdsa-sha2-nistp256", "SHA256:ec")];
        assert_eq!(check_saved_keys(&saved, "ecdsa-sha2-nistp256", "SHA256:ec"), KeyCheck::Trusted);
        // Another key type for a known host is not a change: it's like a first connection.
        assert_eq!(check_saved_keys(&saved, "ssh-ed25519", "SHA256:ed"), KeyCheck::NewKeyType);
        // A different key of the same type is.
        assert_eq!(
            check_saved_keys(&saved, "ecdsa-sha2-nistp256", "SHA256:other"),
            KeyCheck::Changed { algorithm: "ecdsa-sha2-nistp256".into(), fingerprint: "SHA256:ec".into(), added_at: Some(7) }
        );
        assert_eq!(check_saved_keys(&[], "ssh-ed25519", "SHA256:ed"), KeyCheck::New);

        // With both types saved, each one is trusted on its own.
        let both = vec![known("ecdsa-sha2-nistp256", "SHA256:ec"), known("ssh-ed25519", "SHA256:ed")];
        assert_eq!(check_saved_keys(&both, "ssh-ed25519", "SHA256:ed"), KeyCheck::Trusted);
        assert!(matches!(check_saved_keys(&both, "ssh-ed25519", "SHA256:new"), KeyCheck::Changed { algorithm, .. } if algorithm == "ssh-ed25519"));

        // Entries without an algorithm stay strict.
        let legacy = vec![known("", "SHA256:old")];
        assert!(matches!(check_saved_keys(&legacy, "ssh-ed25519", "SHA256:ed"), KeyCheck::Changed { .. }));
    }

    /// Takes its time to trust a host key, like someone reading the prompt.
    #[derive(Default)]
    struct SlowReader {
        core: std::sync::OnceLock<Weak<Core>>,
        events: Mutex<Vec<Event>>,
    }

    const READING: Duration = Duration::from_millis(1500);

    impl crate::events::EventSink for SlowReader {
        fn emit(&self, e: Event) {
            if let Event::HostKeyPrompt(p) = &e {
                let (core, id) = (self.core.get().unwrap().clone(), p.prompt_id.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(READING);
                    core.upgrade().unwrap().prompts.respond_host_key(&id, HostKeyDecision::Trust, None, true).unwrap();
                });
            }
            self.events.lock().unwrap().push(e);
        }
    }

    /// An SSH server that lets anyone in.
    struct OpenDoor;

    impl russh::server::Handler for OpenDoor {
        type Error = russh::Error;
        async fn auth_none(&mut self, _user: &str) -> std::result::Result<russh::server::Auth, Self::Error> {
            Ok(russh::server::Auth::Accept)
        }
    }

    async fn open_door_server() -> u16 {
        let config = Arc::new(russh::server::Config { keys: vec![keys::generate("ed25519", "").unwrap()], ..Default::default() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, sock, OpenDoor).await {
                        let _ = session.await;
                    }
                });
            }
        });
        port
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn latency_leaves_out_the_time_spent_on_a_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(SlowReader::default());
        let core = Core::new(crate::paths::Paths::at(dir.path()), sink.clone()).unwrap();
        sink.core.set(Arc::downgrade(&core)).unwrap();
        core.vault_create_fast_for_tests("a long password").unwrap();
        let host = Host { label: "near".into(), address: "127.0.0.1".into(), port: open_door_server().await, user: "me".into(), ..Default::default() };
        let host = core.host_save(host).unwrap();

        let started = Instant::now();
        let conn = core.ssh.get(&core, &host.id).await.unwrap();
        assert!(started.elapsed() >= READING, "the prompt was waited on");

        let reported = || {
            sink.events.lock().unwrap().iter().find_map(|e| match e {
                Event::Latency { host_id, latency_ms } if *host_id == host.id => Some(*latency_ms),
                _ => None,
            })
        };
        while reported().is_none() {
            assert!(started.elapsed() < Duration::from_secs(20), "no latency was reported");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let ms = reported().unwrap().expect("the server answers pings");
        // A third of the wait is what used to be shown.
        assert!((1..READING.as_millis() as u32 / 3).contains(&ms), "{ms} ms to this same computer");
        assert_eq!(conn.details.lock().unwrap().latency_ms, Some(ms));

        // A closed connection has none.
        core.ssh.close(&core, &host.id).await;
        while !conn.is_closed() {
            assert!(started.elapsed() < Duration::from_secs(20), "the connection didn't close");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(conn.latency().await, None);
    }
}
