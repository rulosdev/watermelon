//! Agent forwarding through a filter: the server never talks to the local ssh-agent
//! directly.
//!
//! A forwarded agent lets the server sign with the user's keys, so only the two requests a
//! remote login needs reach the local agent: listing the keys and signing. Everything else
//! (adding or removing keys, locking the agent, extensions) is answered with a failure
//! here. Every signature is confirmed by the user, unless they allowed this connection
//! for a while.

use std::future::Future;
use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The agent protocol's own limit on a message (OpenSSH's AGENT_MAX_LEN).
pub(crate) const MAX_MESSAGE: usize = 256 * 1024;
/// How long a forwarded-agent channel waits, before it is closed (freeing its slot).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeouts {
    /// For the server's next request. A remote login opens a new channel for each use, so
    /// this only ends channels that were left open.
    pub idle: Duration,
    /// For the local agent's answer. It may ask its own question before signing (a key
    /// added with `ssh-add -c`), so it gets time.
    pub agent_reply: Duration,
    /// For the server to take our answer (it grants the window).
    pub channel_write: Duration,
}

impl Timeouts {
    pub(crate) const DEFAULT: Timeouts =
        Timeouts { idle: Duration::from_secs(120), agent_reply: Duration::from_secs(120), channel_write: Duration::from_secs(30) };
}

const FAILURE: u8 = 5;
const SUCCESS: u8 = 6;
const REQUEST_IDENTITIES: u8 = 11;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_REQUEST: u8 = 13;
const SIGN_RESPONSE: u8 = 14;
const EXTENSION: u8 = 27;
const EXTENSION_FAILURE: u8 = 28;
/// The one extension passed through: the remote ssh client telling the agent which host
/// and session this connection serves. It only narrows what the connection may do
/// (destination-constrained keys, `ssh-add -h`, depend on it) and signs nothing.
const SESSION_BIND: &[u8] = b"session-bind@openssh.com";
/// SSH_MSG_USERAUTH_REQUEST, the first byte after the session id in a login signature.
const USERAUTH_REQUEST: u8 = 50;

/// A signature the server asks for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SignRequest {
    /// The public key blob it wants to sign with.
    pub key_blob: Vec<u8>,
    /// What would be signed.
    pub data: Vec<u8>,
}

impl SignRequest {
    fn parse(body: &[u8]) -> Option<SignRequest> {
        let mut r = body;
        let key_blob = read_string(&mut r)?.to_vec();
        let data = read_string(&mut r)?.to_vec();
        // flags (u32) follow; nothing else may.
        (r.len() == 4).then_some(SignRequest { key_blob, data })
    }

    /// "SHA256:…" of the key.
    pub fn fingerprint(&self) -> String {
        crate::keys::fingerprint_of_blob(&self.key_blob)
    }

    /// What the signature is for, in words, from the signed data. The user name and the
    /// namespace come from the server: they are cleaned and cut short.
    #[cfg(test)]
    pub fn purpose(&self) -> String {
        self.purpose_kind().2
    }

    /// The purpose as a kind ("login", "fileSignature", "signature"), the server's word in
    /// it (the user name or the namespace, cleaned), and the English text.
    pub fn purpose_kind(&self) -> (&'static str, String, String) {
        let mut r = &self.data[..];
        // A login: string session id, byte 50, string user, string service, string "publickey"…
        if let Some(_session) = read_string(&mut r)
            && r.first() == Some(&USERAUTH_REQUEST)
        {
            let mut rest = &r[1..];
            if let Some(user) = read_string(&mut rest) {
                let user = clean_label(&String::from_utf8_lossy(user));
                let text = format!("a login as “{user}”");
                return ("login", user, text);
            }
        }
        // An SSH signature (ssh-keygen -Y sign, git commit signing): "SSHSIG", string namespace…
        if let Some(mut rest) = self.data.strip_prefix(b"SSHSIG")
            && let Some(ns) = read_string(&mut rest)
        {
            let ns = clean_label(&String::from_utf8_lossy(ns));
            let text = format!("a file signature (namespace “{ns}”)");
            return ("fileSignature", ns, text);
        }
        ("signature", String::new(), "a signature".to_string())
    }
}

/// Server text shown in a prompt: no control or invisible characters, at most 64.
fn clean_label(s: &str) -> String {
    let cleaned = crate::ssh::clean_server_text(s, false);
    let mut out: String = cleaned.chars().take(64).collect();
    if cleaned.chars().count() > 64 {
        out.push('…');
    }
    out
}

fn read_string<'a>(r: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = u32::from_be_bytes(r.get(..4)?.try_into().ok()?) as usize;
    let s = r.get(4..4 + len)?;
    *r = &r[4 + len..];
    Some(s)
}

/// One length-prefixed message, or None at a clean end of stream. A message over the
/// protocol's limit is an error: the peer is not speaking the agent protocol.
pub(crate) async fn read_message<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "agent message too large"));
    }
    let mut msg = vec![0u8; len];
    r.read_exact(&mut msg).await?;
    Ok(Some(msg))
}

pub(crate) async fn write_message<W: AsyncWrite + Unpin>(w: &mut W, msg: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(4 + msg.len());
    out.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    out.extend_from_slice(msg);
    w.write_all(&out).await?;
    w.flush().await
}

/// Sends one request to the local agent and returns its reply, if it is of an expected
/// type (or a failure). Anything else from the agent becomes a failure.
async fn ask_agent<A: AsyncRead + AsyncWrite + Unpin>(agent: &mut A, request: &[u8], expect: &[u8], wait: Duration) -> io::Result<Vec<u8>> {
    let exchange = async {
        write_message(agent, request).await?;
        read_message(agent).await
    };
    match tokio::time::timeout(wait, exchange).await {
        Ok(Ok(Some(reply))) if reply[0] == FAILURE || expect.contains(&reply[0]) => Ok(reply),
        Ok(Ok(Some(_))) => Ok(vec![FAILURE]),
        Ok(Ok(None)) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(io::ErrorKind::TimedOut.into()),
    }
}

/// The name of an extension request (`msg` starts with its type byte).
fn extension_name(msg: &[u8]) -> Option<&[u8]> {
    let mut r = &msg[1..];
    read_string(&mut r)
}

/// Serves one forwarded-agent channel until the server closes it, waits past one of the
/// `timeouts`, or breaks the protocol. `agent` is the local agent's socket. `approve` decides
/// each signature (it may ask the user); a refused one is answered with a failure and
/// never reaches the agent.
pub(crate) async fn serve<C, A, P, F>(mut channel: C, mut agent: A, timeouts: Timeouts, mut approve: P)
where
    C: AsyncRead + AsyncWrite + Unpin,
    A: AsyncRead + AsyncWrite + Unpin,
    P: FnMut(SignRequest) -> F,
    F: Future<Output = bool>,
{
    loop {
        let msg = match tokio::time::timeout(timeouts.idle, read_message(&mut channel)).await {
            Ok(Ok(Some(m))) => m,
            // Idle, closed, or not the agent protocol.
            _ => break,
        };
        let reply = match msg[0] {
            REQUEST_IDENTITIES => ask_agent(&mut agent, &msg, &[IDENTITIES_ANSWER], timeouts.agent_reply).await,
            SIGN_REQUEST => match SignRequest::parse(&msg[1..]) {
                Some(req) => {
                    if approve(req).await {
                        ask_agent(&mut agent, &msg, &[SIGN_RESPONSE], timeouts.agent_reply).await
                    } else {
                        Ok(vec![FAILURE])
                    }
                }
                None => Ok(vec![FAILURE]),
            },
            EXTENSION if extension_name(&msg) == Some(SESSION_BIND) => ask_agent(&mut agent, &msg, &[SUCCESS, EXTENSION_FAILURE], timeouts.agent_reply).await,
            // Adding or removing keys, locking, other extensions, anything else: never.
            _ => Ok(vec![FAILURE]),
        };
        // An agent that went away (or broke the protocol) fails this request and ends the
        // channel: its stream can't be trusted to line up with the next request.
        let (reply, agent_ok) = match reply {
            Ok(r) => (r, true),
            Err(_) => (vec![FAILURE], false),
        };
        let written = tokio::time::timeout(timeouts.channel_write, write_message(&mut channel, &reply)).await;
        if !matches!(written, Ok(Ok(()))) || !agent_ok {
            break;
        }
    }
    let _ = tokio::time::timeout(timeouts.channel_write, channel.shutdown()).await;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn string(b: &[u8]) -> Vec<u8> {
        let mut out = (b.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(b);
        out
    }

    fn sign_request(key: &[u8], data: &[u8]) -> Vec<u8> {
        let mut m = vec![SIGN_REQUEST];
        m.extend(string(key));
        m.extend(string(data));
        m.extend(0u32.to_be_bytes());
        m
    }

    async fn roundtrip(s: &mut tokio::io::DuplexStream, msg: &[u8]) -> Vec<u8> {
        write_message(s, msg).await.unwrap();
        read_message(s).await.unwrap().unwrap()
    }

    /// A fake local agent: records what reaches it and answers every request.
    async fn fake_agent<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, seen: Arc<Mutex<Vec<u8>>>) {
        while let Ok(Some(m)) = read_message(&mut s).await {
            seen.lock().unwrap().push(m[0]);
            let reply = match m[0] {
                REQUEST_IDENTITIES => vec![IDENTITIES_ANSWER, 0, 0, 0, 0],
                SIGN_REQUEST => vec![SIGN_RESPONSE, 0, 0, 0, 1, 7],
                // A real agent would happily add or remove keys.
                _ => vec![6],
            };
            if write_message(&mut s, &reply).await.is_err() {
                return;
            }
        }
    }

    #[tokio::test]
    async fn only_listing_and_approved_signing_reach_the_agent() {
        let (mut server, chan) = tokio::io::duplex(1 << 20);
        let (agent, agent_side) = tokio::io::duplex(1 << 20);
        let seen = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(fake_agent(agent_side, seen.clone()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asked2 = asked.clone();
        let task = tokio::spawn(serve(chan, agent, Timeouts::DEFAULT, move |req: SignRequest| {
            let allow = req.data == b"allowed";
            asked2.lock().unwrap().push(req);
            async move { allow }
        }));

        let s = &mut server;
        assert_eq!(roundtrip(s, &[REQUEST_IDENTITIES]).await[0], IDENTITIES_ANSWER);
        // add identity, remove identity, remove all, add smartcard, lock, unlock, extension
        for t in [17u8, 18, 19, 20, 22, 23, 25, 27] {
            assert_eq!(roundtrip(s, &[t, 0, 0, 0, 0]).await, vec![FAILURE], "type {t}");
        }
        assert_eq!(roundtrip(s, &sign_request(b"key", b"refused")).await, vec![FAILURE]);
        assert_eq!(roundtrip(s, &sign_request(b"key", b"allowed")).await[0], SIGN_RESPONSE);
        // A malformed sign request is refused without asking.
        assert_eq!(roundtrip(s, &[SIGN_REQUEST, 0, 0, 0, 9]).await, vec![FAILURE]);
        assert_eq!(seen.lock().unwrap().as_slice(), &[REQUEST_IDENTITIES, SIGN_REQUEST], "nothing else reached the agent");
        assert_eq!(asked.lock().unwrap().len(), 2);
        // session-bind passes (it narrows what the connection may do); other extensions don't.
        let mut bind = vec![EXTENSION];
        bind.extend(string(SESSION_BIND));
        bind.extend(string(b"host key"));
        assert_eq!(roundtrip(s, &bind).await, vec![SUCCESS]);
        let mut query = vec![EXTENSION];
        query.extend(string(b"query"));
        assert_eq!(roundtrip(s, &query).await, vec![FAILURE]);
        assert_eq!(seen.lock().unwrap().as_slice(), &[REQUEST_IDENTITIES, SIGN_REQUEST, EXTENSION]);

        // A message over the protocol limit ends the channel.
        server.write_all(&((MAX_MESSAGE as u32) + 1).to_be_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the proxy stops").unwrap();
    }

    #[tokio::test]
    async fn idle_channels_are_closed() {
        let (_server, chan) = tokio::io::duplex(1024);
        let (agent, _agent_side) = tokio::io::duplex(1024);
        let quick = Timeouts { idle: Duration::from_millis(50), ..Timeouts::DEFAULT };
        let task = tokio::spawn(serve(chan, agent, quick, |_req: SignRequest| async { true }));
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("an idle channel is closed").unwrap();
    }

    #[tokio::test]
    async fn an_agent_that_never_answers_frees_the_channel() {
        let (mut server, chan) = tokio::io::duplex(1024);
        // The agent side reads nothing and never answers.
        let (agent, _silent) = tokio::io::duplex(1024);
        let quick = Timeouts { agent_reply: Duration::from_millis(50), ..Timeouts::DEFAULT };
        let task = tokio::spawn(serve(chan, agent, quick, |_req: SignRequest| async { true }));
        write_message(&mut server, &[REQUEST_IDENTITIES]).await.unwrap();
        assert_eq!(read_message(&mut server).await.unwrap().unwrap(), vec![FAILURE]);
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the channel ends").unwrap();
    }

    #[tokio::test]
    async fn a_server_that_takes_no_answer_frees_the_channel() {
        // A pipe too small for the answer, which the server never reads.
        let (mut server, chan) = tokio::io::duplex(4);
        let (agent, agent_side) = tokio::io::duplex(1 << 20);
        tokio::spawn(fake_agent(agent_side, Arc::new(Mutex::new(Vec::new()))));
        let quick = Timeouts { channel_write: Duration::from_millis(50), ..Timeouts::DEFAULT };
        let task = tokio::spawn(serve(chan, agent, quick, |_req: SignRequest| async { true }));
        write_message(&mut server, &[REQUEST_IDENTITIES]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the channel ends").unwrap();
    }

    #[test]
    fn purpose_of_a_signature() {
        let mut login = string(b"session-id");
        login.push(USERAUTH_REQUEST);
        login.extend(string(b"root\x1b[2J"));
        login.extend(string(b"ssh-connection"));
        let req = SignRequest { key_blob: b"k".to_vec(), data: login };
        assert_eq!(req.purpose(), "a login as “root[2J”");
        let mut sig = b"SSHSIG".to_vec();
        sig.extend(string(b"git"));
        assert_eq!(SignRequest { data: sig, ..req.clone() }.purpose(), "a file signature (namespace “git”)");
        assert_eq!(SignRequest { data: b"whatever".to_vec(), ..req.clone() }.purpose(), "a signature");
        let long = format!("{}\u{202e}", "u".repeat(100));
        let mut login = string(b"s");
        login.push(USERAUTH_REQUEST);
        login.extend(string(long.as_bytes()));
        let p = SignRequest { data: login, ..req }.purpose();
        assert!(p.chars().count() < 100 && !p.contains('\u{202e}'), "{p}");
    }
}
