//! SSH connections: one authenticated transport per host, shared by every terminal,
//! SFTP pane, tunnel and probe (each gets its own channel).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use crate::prompts::{AuthAnswer, AuthPrompt, HostKeyDecision, HostKeyPrompt, KnownKey, PromptField};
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
    /// Set when the key exchange reached the host key check (the user may be prompted).
    reached_host_key: Arc<AtomicBool>,
    /// An agent-use question is on screen for this connection.
    agent_prompt_open: Arc<AtomicBool>,
}

/// Clears a flag when dropped (the agent prompt is answered, or its task ends otherwise).
struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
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
        // One question at a time: a server must not be able to stack prompts. Requests
        // while one is open are refused (dropping the handle rejects the channel).
        if self.agent_prompt_open.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let open = ClearOnDrop(self.agent_prompt_open.clone());
        let label = self.label.clone();
        // Every use is confirmed: a forwarded agent lets the server sign with your keys.
        // The question is asked from a task of its own: this handler must return at once,
        // or the whole connection (terminals, transfers) freezes until the user answers.
        tokio::spawn(async move {
            let allowed = crate::prompts::confirm(
                &core,
                "Allow agent use?",
                &format!("{label} wants to use your SSH agent to log in somewhere else. Only allow this if you started that login."),
                "Allow once",
            )
            .await;
            drop(open);
            drop(core);
            if !allowed {
                // dropping the handle rejects the channel
                drop(reply);
                return;
            }
            reply.accept().await;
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

/// What the saved keys say about the key a server just presented.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum KeyCheck {
    /// This exact key is trusted.
    Trusted,
    /// Nothing is known about this host.
    New,
    /// The host is known, but only with other key types (servers have one key per
    /// algorithm, and which one is used depends on negotiation): treated like a first
    /// connection, not like a changed key.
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

/// Strict trust-on-first-use. A changed key never connects silently.
pub(crate) async fn verify_host_key(core: &Arc<Core>, host_id: Option<&str>, host: &str, port: u16, pk: &PublicKey) -> Result<bool> {
    let fp = pk.fingerprint(HashAlg::Sha256).to_string();
    let (alg, b64) = split_openssh(pk);
    let saved: Vec<KnownHost> = core.read(|d| d.known_hosts.iter().filter(|k| k.host == host && k.port == port).cloned().collect())?;
    let mut check = check_saved_keys(&saved, &alg, &fp);
    if check == KeyCheck::Trusted {
        return Ok(true);
    }

    // ~/.ssh/known_hosts (read only)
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
        if matches!(check, KeyCheck::New | KeyCheck::NewKeyType) {
            if let Some(e) = plain.iter().find(|e| e.algorithm == alg)
                && let Ok(old) = russh::keys::parse_public_key_base64(&e.key_b64)
            {
                check = KeyCheck::Changed { algorithm: e.algorithm.clone(), fingerprint: old.fingerprint(HashAlg::Sha256).to_string(), added_at: None };
            } else if !plain.is_empty() {
                check = KeyCheck::NewKeyType;
            }
        }
    }

    let changed = match &check {
        KeyCheck::Changed { algorithm, fingerprint, added_at } => Some((algorithm.clone(), fingerprint.clone(), *added_at)),
        _ => None,
    };
    // The server didn't offer any key type we trust (they are preferred in the key
    // exchange): show what is trusted, since this can also be an attacker avoiding them.
    let known: Vec<KnownKey> = if check == KeyCheck::NewKeyType {
        trusted_keys(core, host, port).into_iter().map(|(algorithm, fingerprint)| KnownKey { algorithm, fingerprint }).collect()
    } else {
        Vec::new()
    };
    let prompt = HostKeyPrompt {
        prompt_id: String::new(),
        host_id: host_id.map(String::from),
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
            Ok(true)
        }
        (HostKeyDecision::Replace, _) => {
            core.mutate(|d| {
                d.known_hosts.retain(|k| !(k.host == host && k.port == port && (k.algorithm == alg || k.algorithm.is_empty())));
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

/// The keys trusted for host:port, as (algorithm, fingerprint): the vault's, then plain
/// entries of ~/.ssh/known_hosts.
pub(crate) fn trusted_keys(core: &Core, host: &str, port: u16) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = core
        .read(|d| d.known_hosts.iter().filter(|k| k.host == host && k.port == port).map(|k| (k.algorithm.clone(), k.fingerprint.clone())).collect())
        .unwrap_or_default();
    if let Ok(text) = std::fs::read_to_string(crate::paths::home_dir().join(".ssh/known_hosts")) {
        let entries = sshconfig::parse_known_hosts(&text);
        for e in sshconfig::known_hosts_lookup(&entries, host, port).iter().filter(|e| e.marker.is_none()) {
            if let Ok(pk) = russh::keys::parse_public_key_base64(&e.key_b64) {
                let fp = pk.fingerprint(HashAlg::Sha256).to_string();
                if !out.iter().any(|(_, f)| *f == fp) {
                    out.push((e.algorithm.clone(), fp));
                }
            }
        }
    }
    out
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
    /// Bumped when the user disconnects a host (`close`), so terminals don't reconnect it.
    closed: Mutex<HashMap<Id, u64>>,
    closed_all: AtomicU64,
}

impl Manager {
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
    /// already in it means the jump hosts loop, which would otherwise deadlock on the
    /// per-host lock.
    fn get_via<'a>(&'a self, core: &'a Arc<Core>, host_id: &'a str, visiting: Vec<Id>) -> futures::future::BoxFuture<'a, Result<Arc<Connection>>> {
        Box::pin(async move {
            if visiting.iter().any(|v| v == host_id) {
                return Err(jump_loop_error(core, &visiting, host_id));
            }
            let lock = self.lock_for(host_id);
            let _g = lock.lock().await;
            if let Some(c) = self.conns.lock().await.get(host_id).cloned()
                && !c.is_closed()
            {
                return Ok(c);
            }
            let mut visiting = visiting;
            visiting.push(host_id.to_string());
            let conn = connect(core, host_id, true, visiting).await;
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
        for h in &hosts {
            core.tunnels.forget_host(h);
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

/// Connects to a host, through its jump chain when it has one.
pub(crate) async fn connect(core: &Arc<Core>, host_id: &str, announce: bool, visiting: Vec<Id>) -> Result<Arc<Connection>> {
    let r = core.resolve(host_id)?;
    if announce {
        core.emit(Event::ConnectionState { host_id: host_id.to_string(), state: ConnState::Connecting, message: None });
    }
    let conn = connect_chain(core, &r, announce, visiting).await?;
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
    connect_chain(core, r, false, vec![r.host.id.clone()]).await
}

/// `visiting` holds this host and the ones waiting for it.
async fn connect_chain(core: &Arc<Core>, r: &ResolvedHost, announce: bool, visiting: Vec<Id>) -> Result<Arc<Connection>> {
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
        let mut cur = get_boxed(core.clone(), first.clone(), seen.clone()).await?;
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
        remote_forwards: remote_forwards.clone(),
        agent_forwarding: host.agent_forwarding,
        label: host.label.clone(),
        reached_host_key: reached_host_key.clone(),
        agent_prompt_open: Arc::new(AtomicBool::new(false)),
    };
    let started = Instant::now();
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
    let latency = started.elapsed();
    if announce {
        core.emit(Event::ConnectionState { host_id: host.id.clone(), state: ConnState::Authenticating, message: None });
    }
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
    // Methods that couldn't even be tried, for the final error.
    let mut skipped: Vec<String> = Vec::new();

    // 1. A key from the vault. A key that is gone (deleted, not synced to this device) or
    // can't be unlocked doesn't end the login: the other methods still get their turn.
    if let Some(kid) = &r.key_id
        && allows(&methods, MethodKind::PublicKey)
    {
        match load_key(core, kid).await {
            Ok(key) => {
                tried.push("key");
                let hash = handle.best_supported_rsa_hash().await?.flatten();
                let res = handle.authenticate_publickey(user.clone(), PrivateKeyWithHashAlg::new(key, hash)).await?;
                if res.success() {
                    return Ok(());
                }
                methods = remaining(&res);
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => skipped.push(format!("the vault key was skipped: {e}")),
        }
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
    let notes = if skipped.is_empty() { String::new() } else { format!("; {}", skipped.join("; ")) };
    Err(Error::Auth(if tried.is_empty() {
        format!("no usable method (the server offers: {offered}){notes}")
    } else {
        format!("the server rejected {} (it offers: {offered}){notes}", tried.join(", "))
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
        // The passphrase KDF is deliberately slow: keep it off the async workers.
        let pem2 = pem.clone();
        let decoded = tokio::task::spawn_blocking(move || keys::decode(&pem2, Some(&pass))).await.map_err(|e| Error::Other(e.to_string()))?;
        match decoded {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn known(alg: &str, fp: &str) -> KnownHost {
        KnownHost { host: "web".into(), port: 22, algorithm: alg.into(), fingerprint: fp.into(), added_at: 7, ..Default::default() }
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
}
