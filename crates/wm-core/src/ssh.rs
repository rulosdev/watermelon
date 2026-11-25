//! SSH connections: one authenticated transport per host, shared by every terminal,
//! SFTP pane, tunnel and probe (each gets its own channel).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind, MethodSet, Preferred, cipher, compression, kex};
use russh_sftp::client::SftpSession;
use tokio::io::AsyncWriteExt;
use zeroize::Zeroizing;

use crate::core::{Core, ResolvedHost};
use crate::error::{Error, Result};
use crate::events::{ConnState, Event};
use crate::model::{ConnectionDetails, Host, Id, KnownHost, now_ms};
use crate::prompts::{AuthAnswer, AuthPrompt, HostKeyDecision, HostKeyPrompt, PromptField};
use crate::{keys, sshconfig};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Includes time spent waiting for the user in prompts.
const AUTH_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const WINDOW_SIZE: u32 = 16 * 1024 * 1024;
const MAX_PACKET: u32 = 65535;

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

    pub async fn disconnect(&self) {
        let _ = self.handle.disconnect(Disconnect::ByApplication, "bye", "en").await;
    }

    /// Runs a command on its own channel. Output is capped at `max_output` bytes per stream.
    pub async fn exec(&self, command: &str, stdin: Option<&[u8]>, timeout: Duration, max_output: usize) -> Result<ExecOutput> {
        let fut = async {
            let mut ch = self.handle.channel_open_session().await?;
            ch.exec(true, command.as_bytes().to_vec()).await?;
            if let Some(input) = stdin {
                ch.data_bytes(input.to_vec()).await?;
                ch.eof().await?;
            }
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
        tokio::time::timeout(timeout, fut).await.map_err(|_| Error::Timeout(format!("“{}”", short(command))))?
    }

    /// Runs a POSIX sh command whatever the user's login shell is (fish, tcsh…).
    pub async fn exec_sh(&self, script: &str, stdin: Option<&[u8]>, timeout: Duration, max_output: usize) -> Result<ExecOutput> {
        self.exec(&format!("sh -c {}", crate::sanitize::shell_quote(script)), stdin, timeout, max_output).await
    }

    /// The shared SFTP session for this connection (opened on first use).
    pub async fn sftp(&self) -> Result<Arc<SftpSession>> {
        let mut g = self.sftp.lock().await;
        if let Some(s) = g.as_ref() {
            return Ok(s.clone());
        }
        let ch = self.handle.channel_open_session().await?;
        ch.request_subsystem(true, "sftp").await?;
        let cfg = russh_sftp::client::Config {
            max_concurrent_reads: 64,
            max_concurrent_writes: 64,
            request_timeout_secs: 60,
            ..Default::default()
        };
        let s = Arc::new(SftpSession::new_with_config(ch.into_stream(), cfg).await.map_err(|e| Error::Sftp(format!("the server refused SFTP ({e})")))?);
        *g = Some(s.clone());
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
    remote_forwards: Arc<Mutex<HashMap<u32, RemoteTarget>>>,
    agent_forwarding: bool,
    label: String,
}

impl client::Handler for Client {
    type Error = Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let Some(core) = self.core.upgrade() else { return Ok(false) };
        let pk = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().clone().into(),
        };
        let fp = pk.fingerprint(HashAlg::Sha256).to_string();
        *self.fingerprint.lock().unwrap() = Some((pk.algorithm().to_string(), fp));
        match verify_host_key(&core, self.host_id.as_deref(), &self.host, self.port, &pk).await {
            Ok(true) => Ok(true),
            Ok(false) => {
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
        reply.accept().await;
        log::debug!("remote forward {connected_port} for tunnel {}", t.tunnel_id);
        tokio::spawn(async move {
            let Ok(sock) = tokio::net::TcpStream::connect((t.host.as_str(), t.port)).await else {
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
        let Some(core) = self.core.upgrade() else { return Ok(()) };
        let Ok(sock) = std::env::var("SSH_AUTH_SOCK") else { return Ok(()) };
        // Every use is confirmed: a forwarded agent lets the server sign with your keys.
        let label = self.label.clone();
        let allowed = crate::prompts::confirm(
            &core,
            "Allow agent use?",
            &format!("{label} wants to use your SSH agent to log in somewhere else. Only allow this if you started that login."),
            "Allow once",
        )
        .await;
        if !allowed {
            return Ok(());
        }
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(agent) = tokio::net::UnixStream::connect(sock).await {
                let mut a = agent;
                let mut c = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut a, &mut c).await;
                let _ = c.shutdown().await;
            }
        });
        Ok(())
    }
}

// ------------------------------------------------------------------ host keys

fn split_openssh(pk: &PublicKey) -> (String, String) {
    let line = pk.to_openssh().unwrap_or_default();
    let mut it = line.split_whitespace();
    (it.next().unwrap_or_default().to_string(), it.next().unwrap_or_default().to_string())
}

/// Strict trust-on-first-use. A changed key never connects silently.
pub(crate) async fn verify_host_key(core: &Arc<Core>, host_id: Option<&str>, host: &str, port: u16, pk: &PublicKey) -> Result<bool> {
    let fp = pk.fingerprint(HashAlg::Sha256).to_string();
    let (alg, b64) = split_openssh(pk);
    let saved: Vec<KnownHost> = core.read(|d| d.known_hosts.iter().filter(|k| k.host == host && k.port == port).cloned().collect())?;
    if saved.iter().any(|k| k.fingerprint == fp) {
        return Ok(true);
    }

    // ~/.ssh/known_hosts (read only)
    let mut file_mismatch: Option<(String, String)> = None;
    let path = crate::paths::home_dir().join(".ssh/known_hosts");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let entries = sshconfig::parse_known_hosts(&text);
        let found = sshconfig::known_hosts_lookup(&entries, host, port);
        if found.iter().any(|e| e.marker.as_deref() == Some("@revoked") && e.key_b64 == b64) {
            return Err(Error::HostKey("this key is marked as revoked in known_hosts".into()));
        }
        let plain: Vec<_> = found.iter().filter(|e| e.marker.is_none()).collect();
        if plain.iter().any(|e| e.key_b64 == b64) {
            learn(core, host, port, &alg, &fp, &b64, "known_hosts")?;
            return Ok(true);
        }
        if let Some(e) = plain.first()
            && let Ok(old) = russh::keys::parse_public_key_base64(&e.key_b64)
        {
            file_mismatch = Some((e.algorithm.clone(), old.fingerprint(HashAlg::Sha256).to_string()));
        }
    }

    let changed = saved.first().map(|k| (k.algorithm.clone(), k.fingerprint.clone(), Some(k.added_at))).or(file_mismatch.map(|(a, f)| (a, f, None)));
    let prompt = HostKeyPrompt {
        prompt_id: String::new(),
        host_id: host_id.map(String::from),
        host: host.to_string(),
        port,
        algorithm: alg.clone(),
        fingerprint: fp.clone(),
        randomart: keys::randomart(&format!("{alg} {b64}")),
        kind: if changed.is_some() { "changed".into() } else { "new".into() },
        saved_algorithm: changed.as_ref().map(|c| c.0.clone()),
        saved_fingerprint: changed.as_ref().map(|c| c.1.clone()),
        saved_at: changed.as_ref().and_then(|c| c.2),
    };
    let is_changed = changed.is_some();
    let decision = core.prompts.ask_host_key(core.sink.as_ref(), prompt).await;
    match (decision, is_changed) {
        (HostKeyDecision::Trust, false) | (HostKeyDecision::Replace, _) => {
            core.mutate(|d| {
                d.known_hosts.retain(|k| !(k.host == host && k.port == port));
                Ok(())
            })?;
            learn(core, host, port, &alg, &fp, &b64, "watermelon")?;
            Ok(true)
        }
        (HostKeyDecision::Trust, true) => Err(Error::HostKey("a changed key can only be replaced deliberately".into())),
        (HostKeyDecision::Reject, true) => Err(Error::HostKey(format!("the host key of {host} changed; the connection was blocked"))),
        (HostKeyDecision::Reject, false) => Ok(false),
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
    let compression = if host.compression { vec![compression::ZLIB, compression::ZLIB_LEGACY, compression::NONE] } else { vec![compression::NONE] };
    let ciphers = vec![cipher::CHACHA20_POLY1305, cipher::AES_256_GCM, cipher::AES_256_CTR, cipher::AES_192_CTR, cipher::AES_128_CTR];
    client::Config {
        window_size: WINDOW_SIZE,
        maximum_packet_size: MAX_PACKET,
        keepalive_interval: if host.keepalive_secs > 0 { Some(Duration::from_secs(host.keepalive_secs as u64)) } else { None },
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

// ------------------------------------------------------------------ manager

#[derive(Default)]
pub struct Manager {
    conns: tokio::sync::Mutex<HashMap<Id, Arc<Connection>>>,
    locks: Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>,
}

impl Manager {
    fn lock_for(&self, host_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(host_id.to_string()).or_default().clone()
    }

    /// The live connection to a host, connecting (and authenticating) if needed.
    /// Boxed so the jump-host and tunnel paths (which call back into `get`) type-check.
    pub fn get<'a>(&'a self, core: &'a Arc<Core>, host_id: &'a str) -> futures::future::BoxFuture<'a, Result<Arc<Connection>>> {
        Box::pin(async move {
        let lock = self.lock_for(host_id);
        let _g = lock.lock().await;
        if let Some(c) = self.conns.lock().await.get(host_id).cloned()
            && !c.is_closed()
        {
            return Ok(c);
        }
        let conn = connect(core, host_id, true).await;
        match conn {
            Ok(c) => {
                self.conns.lock().await.insert(host_id.to_string(), c.clone());
                let (core2, id2) = (core.clone(), host_id.to_string());
                tokio::spawn(async move { after_connect(core2, id2).await });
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

    pub async fn close(&self, core: &Core, host_id: &str) {
        if let Some(c) = self.conns.lock().await.remove(host_id) {
            c.disconnect().await;
        }
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Disconnected, message: None });
    }

    pub async fn close_all(&self) {
        let all: Vec<_> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in all {
            c.disconnect().await;
        }
    }

    pub async fn connected(&self) -> Vec<ConnectionDetails> {
        self.conns.lock().await.values().filter(|c| !c.is_closed()).map(|c| c.details.lock().unwrap().clone()).collect()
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

/// Connects to a host, through its jump chain when it has one.
pub(crate) async fn connect(core: &Arc<Core>, host_id: &str, announce: bool) -> Result<Arc<Connection>> {
    let r = core.resolve(host_id)?;
    if announce {
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connecting, message: None });
    }
    let conn = connect_resolved(core, &r).await?;
    if announce {
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connected, message: None });
    }
    Ok(conn)
}

/// Breaks the async recursion get -> connect -> get (jump hosts) with a boxed future.
fn get_boxed(core: Arc<Core>, id: Id) -> futures::future::BoxFuture<'static, Result<Arc<Connection>>> {
    Box::pin(async move { core.ssh.get(&core, &id).await })
}

/// An unpooled connection for already-resolved settings (tests, key rotation checks).
pub(crate) async fn connect_resolved(core: &Arc<Core>, r: &ResolvedHost) -> Result<Arc<Connection>> {
    // The first hop is a normal (pooled) connection; the rest are tunneled through it.
    let mut via: Vec<Arc<Connection>> = Vec::new();
    if let Some((first, rest)) = r.jump_chain.split_first() {
        if first == &r.host.id {
            return Err(Error::Invalid("a host can't jump through itself".into()));
        }
        let mut cur = get_boxed(core.clone(), first.clone()).await?;
        via.push(cur.clone());
        for hop in rest {
            let hr = core.resolve(hop)?;
            cur = Box::pin(connect_over(core, Some(cur.clone()), &hr, via.clone())).await?;
            via.push(cur.clone());
        }
    }
    let last = via.last().cloned();
    connect_over(core, last, r, via).await
}

async fn connect_over(core: &Arc<Core>, through: Option<Arc<Connection>>, r: &ResolvedHost, via: Vec<Arc<Connection>>) -> Result<Arc<Connection>> {
    let host = &r.host;
    let config = Arc::new(client_config(core, host));
    let names = Arc::new(Mutex::new(None));
    let fingerprint = Arc::new(Mutex::new(None));
    let hostkey_error = Arc::new(Mutex::new(None));
    let remote_forwards = Arc::new(Mutex::new(HashMap::new()));
    let handler = Client {
        core: Arc::downgrade(core),
        host_id: Some(host.id.clone()),
        host: host.address.clone(),
        port: host.port,
        names: names.clone(),
        fingerprint: fingerprint.clone(),
        hostkey_error: hostkey_error.clone(),
        remote_forwards: remote_forwards.clone(),
        agent_forwarding: host.agent_forwarding,
        label: host.label.clone(),
    };
    let started = Instant::now();
    let attempt = async {
        match &through {
            None => client::connect(config.clone(), (host.address.as_str(), host.port), handler).await,
            Some(jump) => {
                let ch = jump.handle.channel_open_direct_tcpip(host.address.clone(), host.port as u32, "127.0.0.1", 0).await.map_err(Error::from)?;
                client::connect_stream(config.clone(), ch.into_stream(), handler).await
            }
        }
    };
    // The host-key prompt can take a while, so only the TCP/KEX part is bounded tightly.
    let handle = match tokio::time::timeout(CONNECT_TIMEOUT + AUTH_TIMEOUT, attempt).await {
        Err(_) => return Err(Error::Timeout(format!("connecting to {}:{}", host.address, host.port))),
        Ok(Err(e)) => {
            if let Some(msg) = hostkey_error.lock().unwrap().clone() {
                return Err(Error::HostKey(msg));
            }
            return Err(match e {
                Error::Io(io) => Error::Connection(format!("{}:{} — {io}", host.address, host.port)),
                Error::Ssh(russh::Error::Disconnect) => Error::Connection(format!("{} closed the connection", host.address)),
                other => other,
            });
        }
        Ok(Ok(h)) => h,
    };
    let latency = started.elapsed();
    core.emit(Event::ConnectionState { host_id: host.id.clone(), state: ConnState::Authenticating, message: None });
    let mut handle = handle;
    tokio::time::timeout(AUTH_TIMEOUT, authenticate(core, &mut handle, r))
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
        latency_ms: Some((latency.as_millis() as u32 / 3).max(1)),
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

async fn authenticate(core: &Arc<Core>, handle: &mut client::Handle<Client>, r: &ResolvedHost) -> Result<()> {
    let user = r.user.clone();
    let host = &r.host;
    let mut methods: Option<MethodSet> = match handle.authenticate_none(user.clone()).await? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure { remaining_methods, .. } => Some(remaining_methods),
    };
    let mut tried = Vec::new();

    // 1. A key from the vault.
    if let Some(kid) = &r.key_id
        && allows(&methods, MethodKind::PublicKey)
    {
        tried.push("key");
        let key = load_key(core, kid).await?;
        let hash = handle.best_supported_rsa_hash().await?.flatten();
        let res = handle.authenticate_publickey(user.clone(), PrivateKeyWithHashAlg::new(key, hash)).await?;
        if res.success() {
            return Ok(());
        }
        methods = remaining(&res);
    }

    // 2. The system agent.
    if r.use_agent
        && allows(&methods, MethodKind::PublicKey)
        && let Ok(mut agent) = AgentClient::connect_env().await
    {
        let ids = agent.request_identities().await.unwrap_or_default();
        for id in ids.into_iter().take(6) {
            let AgentIdentity::PublicKey { key, .. } = id else { continue };
            tried.push("agent");
            let hash = if matches!(key.algorithm(), Algorithm::Rsa { .. }) { handle.best_supported_rsa_hash().await?.flatten() } else { None };
            match handle.authenticate_publickey_with(user.clone(), key, hash, &mut agent).await {
                Ok(AuthResult::Success) => return Ok(()),
                Ok(res) => {
                    methods = remaining(&res);
                    if !allows(&methods, MethodKind::PublicKey) {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
    }

    // 3. Password (saved, or asked for).
    let saved = core.saved_password(&r.secret_owner);
    if r.use_password && allows(&methods, MethodKind::Password) {
        tried.push("password");
        if let Some(pw) = &saved {
            let res = handle.authenticate_password(user.clone(), pw.clone()).await?;
            if res.success() {
                return Ok(());
            }
            methods = remaining(&res);
        }
        let mut error = saved.as_ref().map(|_| "The saved password was rejected".to_string());
        for _ in 0..3 {
            if !allows(&methods, MethodKind::Password) {
                break;
            }
            let Some(ans) = ask_password(core, host, &user, error.clone(), "password").await else {
                return Err(Error::Cancelled);
            };
            let pw = ans.answers.first().map(|s| s.to_string()).unwrap_or_default();
            let res = handle.authenticate_password(user.clone(), pw.clone()).await?;
            if res.success() {
                if ans.remember {
                    core.save_password(&r.secret_owner, &pw);
                }
                return Ok(());
            }
            methods = remaining(&res);
            error = Some("Wrong password, try again".into());
        }
    }

    // 4. Keyboard-interactive (passwords, one-time codes).
    if r.use_keyboard_interactive && allows(&methods, MethodKind::KeyboardInteractive) {
        tried.push("keyboard-interactive");
        let mut reply = handle.authenticate_keyboard_interactive_start(user.clone(), None::<String>).await?;
        let mut used_saved = false;
        for _ in 0..8 {
            match reply {
                KeyboardInteractiveAuthResponse::Success => return Ok(()),
                KeyboardInteractiveAuthResponse::Failure { .. } => break,
                KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                    if prompts.is_empty() {
                        reply = handle.authenticate_keyboard_interactive_respond(vec![]).await?;
                        continue;
                    }
                    let single_password = prompts.len() == 1 && !prompts[0].echo && prompts[0].prompt.to_lowercase().contains("password");
                    if single_password && !used_saved && let Some(pw) = &saved {
                        used_saved = true;
                        reply = handle.authenticate_keyboard_interactive_respond(vec![pw.clone()]).await?;
                        continue;
                    }
                    let prompt = AuthPrompt {
                        prompt_id: String::new(),
                        kind: "keyboardInteractive".into(),
                        title: if name.trim().is_empty() { format!("{} asks", host.label) } else { name.clone() },
                        host: Some(format!("{}:{}", host.address, host.port)),
                        user: Some(user.clone()),
                        key_name: None,
                        instructions: instructions.clone(),
                        fields: prompts.iter().map(|p| PromptField { label: p.prompt.trim().to_string(), echo: p.echo }).collect(),
                        can_remember: single_password,
                        error: None,
                    };
                    let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
                    if single_password
                        && ans.remember
                        && let Some(a) = ans.answers.first()
                    {
                        core.save_password(&r.secret_owner, a);
                    }
                    let answers: Vec<String> = ans.answers.iter().map(|s| s.to_string()).collect();
                    reply = handle.authenticate_keyboard_interactive_respond(answers).await?;
                }
            }
        }
    }

    let offered = methods.map(|m| m.iter().map(|k| format!("{k:?}").to_lowercase()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    Err(Error::Auth(if tried.is_empty() {
        format!("no usable method (the server offers: {offered})")
    } else {
        format!("the server rejected {} (it offers: {offered})", tried.join(", "))
    }))
}

async fn ask_password(core: &Arc<Core>, host: &Host, user: &str, error: Option<String>, kind: &str) -> Option<AuthAnswer> {
    let prompt = AuthPrompt {
        prompt_id: String::new(),
        kind: kind.into(),
        title: format!("Password for {user}@{}", host.label),
        host: Some(format!("{}:{}", host.address, host.port)),
        user: Some(user.to_string()),
        key_name: None,
        instructions: String::new(),
        fields: vec![PromptField { label: "Password".into(), echo: false }],
        can_remember: true,
        error,
    };
    core.prompts.ask_auth(core.sink.as_ref(), prompt).await
}

/// Decrypts a vault key, asking for its passphrase when needed. Unlocked keys are cached.
pub(crate) async fn load_key(core: &Arc<Core>, key_id: &str) -> Result<Arc<PrivateKey>> {
    if let Some(k) = core.cached_key(key_id) {
        return Ok(k);
    }
    let (rec, pem) = core.key_record(key_id)?;
    let pem = Zeroizing::new(pem);
    if !keys::needs_passphrase(&pem) {
        let k = Arc::new(keys::decode(&pem, None)?);
        return Ok(k);
    }
    let mut error = None;
    for _ in 0..3 {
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
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let pass = ans.answers.first().cloned().unwrap_or_default();
        match keys::decode(&pem, Some(&pass)) {
            Ok(k) => {
                let k = Arc::new(k);
                core.cache_key(key_id, k.clone());
                return Ok(k);
            }
            Err(_) => error = Some("Wrong passphrase".into()),
        }
    }
    Err(Error::Auth(format!("could not unlock key “{}”", rec.name)))
}
