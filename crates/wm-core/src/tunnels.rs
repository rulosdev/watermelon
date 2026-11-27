//! Port forwarding: local (-L), remote (-R) and dynamic SOCKS5 (-D).

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::ChannelStream;
use russh::client::Msg;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::core::Core;
use crate::error::{Error, Result, invalid};
use crate::events::{Event, TunnelStatus};
use crate::model::{Id, Tunnel, TunnelKind};
use crate::ssh::{CHANNEL_OPEN_TIMEOUT, Connection, RemoteTarget};

#[derive(Default)]
pub struct Counters {
    pub connections: AtomicU32,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    /// Connections being set up or forwarded right now (`ConnectionSlot`).
    pub active: AtomicU32,
}

/// Most connections one tunnel carries at once: local clients of a -L/-D listener, or
/// channels the server opens for a -R forward (it decides how many).
pub(crate) const MAX_TUNNEL_CONNECTIONS: u32 = 256;

/// One of a tunnel's connection slots, given back when dropped.
pub(crate) struct ConnectionSlot(Arc<Counters>);

impl ConnectionSlot {
    /// None when the tunnel already carries `MAX_TUNNEL_CONNECTIONS`.
    pub(crate) fn take(counters: &Arc<Counters>) -> Option<ConnectionSlot> {
        if counters.active.fetch_add(1, Ordering::SeqCst) >= MAX_TUNNEL_CONNECTIONS {
            counters.active.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(ConnectionSlot(counters.clone()))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Running {
    host_id: Id,
    stop: watch::Sender<bool>,
    counters: Arc<Counters>,
    status: Arc<Mutex<TunnelStatus>>,
}

#[derive(Default)]
pub struct Tunnels {
    running: Mutex<HashMap<Id, Running>>,
    /// Remote (-R) tunnels that stopped because their connection dropped: they start again
    /// with the host's next connection.
    resume: Mutex<HashMap<Id, Resume>>,
}

struct Resume {
    host_id: Id,
    /// The address it listened on when it was started (and confirmed, if public).
    bind_address: String,
}

/// How often a remote forward checks that its connection is still there.
const REMOTE_CHECK: Duration = Duration::from_secs(2);
/// A SOCKS client gets this long to say where it wants to go.
const SOCKS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Waits between failed accepts (out of file descriptors, say): they fail again at once.
const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);
/// Server data waiting for local clients, all tunnel connections together: past this, the
/// client that adds more is cut off (see `drain_to_client`).
const MAX_QUEUED_TOTAL: usize = 512 * 1024 * 1024;
static QUEUED_TOTAL: AtomicUsize = AtomicUsize::new(0);

/// When a local client that isn't keeping up is cut off (see `drain_to_client`).
#[derive(Clone, Copy, Debug)]
struct DrainLimits {
    /// Most server data waiting for this one client.
    max_queued: usize,
    /// With more than this waiting, the client must take something at least every
    /// `stall`; below it, a client may sit idle as long as it likes.
    high_water: usize,
    stall: Duration,
}

impl DrainLimits {
    /// Generous on purpose: a browser pausing a video or psql importing a dump slower than
    /// the link is a normal client, and only one that sits on a big backlog for minutes
    /// is cut off.
    const DEFAULT: DrainLimits = DrainLimits { max_queued: 64 * 1024 * 1024, high_water: 8 * 1024 * 1024, stall: Duration::from_secs(5 * 60) };
}

pub fn is_loopback(addr: &str) -> bool {
    let a = addr.trim().trim_start_matches('[').trim_end_matches(']');
    a == "localhost" || a.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

impl Tunnels {
    pub fn statuses(&self) -> Vec<TunnelStatus> {
        self.running
            .lock()
            .unwrap()
            .values()
            .map(|r| {
                let mut s = r.status.lock().unwrap().clone();
                s.connections = r.counters.connections.load(Ordering::Relaxed);
                s.bytes_in = r.counters.bytes_in.load(Ordering::Relaxed);
                s.bytes_out = r.counters.bytes_out.load(Ordering::Relaxed);
                s
            })
            .collect()
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    pub fn stop(&self, id: &str) {
        self.resume.lock().unwrap().remove(id);
        if let Some(r) = self.running.lock().unwrap().remove(id) {
            let _ = r.stop.send(true);
        }
    }

    pub fn stop_all(&self) {
        self.resume.lock().unwrap().clear();
        for (_, r) in self.running.lock().unwrap().drain() {
            let _ = r.stop.send(true);
        }
    }

    /// Dropped remote tunnels of the host don't come back.
    pub fn forget_host(&self, host_id: &str) {
        self.resume.lock().unwrap().retain(|_, r| r.host_id != host_id);
    }

    /// The user disconnected the host: every tunnel of it stops (a local listener would
    /// otherwise reconnect the host for its next client), and its dropped remote tunnels
    /// don't come back.
    pub fn stop_host(&self, host_id: &str) {
        self.forget_host(host_id);
        let mut running = self.running.lock().unwrap();
        let ids: Vec<Id> = running.iter().filter(|(_, r)| r.host_id == host_id).map(|(id, _)| id.clone()).collect();
        for id in ids {
            if let Some(r) = running.remove(&id) {
                let _ = r.stop.send(true);
            }
        }
    }

    /// A listener's connection is gone and can't come back without the user (it needs a
    /// password, a passphrase or a host key decision, the login failed, or the vault is
    /// locked): the tunnel stops with an error instead of trying again, and maybe failing
    /// a login again, for every new client.
    fn needs_reconnect(&self, id: &str, status: &Arc<Mutex<TunnelStatus>>, why: &Error) {
        let mut running = self.running.lock().unwrap();
        // Only if this run is still the current one (not stopped or restarted meanwhile).
        if !running.get(id).is_some_and(|r| Arc::ptr_eq(&r.status, status)) {
            return;
        }
        {
            let mut s = status.lock().unwrap();
            s.status = "error".into();
            s.bound_port = None;
            s.error = Some(format!("The connection to the server needs you to reconnect ({why}). Start the tunnel again to reconnect."));
        }
        // Dropping the stop sender ends the listener and the reporter, which announces it.
        running.remove(id);
    }

    /// Starts every auto-start tunnel of a host that isn't running yet, and the remote
    /// forwards that were running when the host's previous connection dropped.
    pub async fn autostart(&self, core: &Arc<Core>, host_id: &str) {
        let Ok(list) = core.read(|d| d.tunnels.iter().filter(|t| t.host_id == host_id).cloned().collect::<Vec<_>>()) else {
            return;
        };
        for t in list {
            let resumed = self.resume.lock().unwrap().remove(&t.id);
            if self.is_running(&t.id) {
                continue;
            }
            if let Some(r) = resumed {
                // It was running before the drop: a public address it was confirmed for
                // still counts as confirmed, one edited in since then doesn't.
                let _ = self.start(core, &t.id, r.bind_address == t.bind_address).await;
            } else if t.auto_start && is_loopback(&t.bind_address) {
                let _ = self.start(core, &t.id, false).await;
            }
        }
    }

    /// A remote forward's connection closed: the forward is gone on the server too. When
    /// it dropped (`resume` set), the tunnel is reported as stopped with an error and comes
    /// back with the next connection; when the user disconnected, it just stops.
    fn connection_lost(&self, id: &str, status: &Arc<Mutex<TunnelStatus>>, resume: Option<Resume>) {
        let mut running = self.running.lock().unwrap();
        // Only if this run is still the current one (not stopped or restarted meanwhile).
        if !running.get(id).is_some_and(|r| Arc::ptr_eq(&r.status, status)) {
            return;
        }
        if resume.is_some() {
            let mut s = status.lock().unwrap();
            s.status = "error".into();
            s.bound_port = None;
            s.error = Some("The connection to the server closed. The tunnel starts again when the host reconnects.".into());
        }
        // Dropping the stop sender ends the reporter, which announces it.
        running.remove(id);
        if let Some(r) = resume {
            self.resume.lock().unwrap().insert(id.to_string(), r);
        }
    }

    /// Starts a tunnel. Listening anywhere but loopback needs `allow_public`.
    pub async fn start(&self, core: &Arc<Core>, id: &str, allow_public: bool) -> Result<TunnelStatus> {
        let t = core.read(|d| d.tunnels.iter().find(|t| t.id == id).cloned())?.ok_or_else(|| Error::NotFound("Tunnel".into()))?;
        if self.is_running(id) {
            return Ok(self.statuses().into_iter().find(|s| s.id == id).unwrap_or_default());
        }
        if !is_loopback(&t.bind_address) && !allow_public {
            return Err(invalid(format!("Listening on {} makes the tunnel reachable from other machines. Confirm to continue.", t.bind_address)));
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let counters = Arc::new(Counters::default());
        let status = Arc::new(Mutex::new(TunnelStatus { id: id.into(), status: "starting".into(), ..Default::default() }));
        self.running.lock().unwrap().insert(id.into(), Running { host_id: t.host_id.clone(), stop: stop_tx, counters: counters.clone(), status: status.clone() });
        let result = match t.kind {
            TunnelKind::Local | TunnelKind::Dynamic => start_listener(core, &t, stop_rx.clone(), counters.clone(), status.clone()).await,
            TunnelKind::Remote => start_remote(core, &t, stop_rx.clone(), counters.clone(), status.clone()).await,
        };
        match result {
            Ok(port) => {
                {
                    let mut s = status.lock().unwrap();
                    s.status = "running".into();
                    s.bound_port = Some(port);
                    s.error = None;
                }
                spawn_reporter(core.clone(), id.to_string(), stop_rx, counters, status.clone());
                core.emit(Event::Tunnel(status.lock().unwrap().clone()));
                Ok(status.lock().unwrap().clone())
            }
            Err(e) => {
                self.running.lock().unwrap().remove(id);
                let s = TunnelStatus { id: id.into(), status: "error".into(), error: Some(e.to_string()), ..Default::default() };
                core.emit(Event::Tunnel(s));
                Err(e)
            }
        }
    }
}

fn spawn_reporter(core: Arc<Core>, id: String, mut stop: watch::Receiver<bool>, counters: Arc<Counters>, status: Arc<Mutex<TunnelStatus>>) {
    tokio::spawn(async move {
        let mut last = (u32::MAX, u64::MAX, u64::MAX);
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    let cur = status.lock().unwrap().clone();
                    let s = if cur.status == "error" {
                        TunnelStatus { id: id.clone(), status: "error".into(), error: cur.error, ..Default::default() }
                    } else {
                        TunnelStatus { id: id.clone(), status: "stopped".into(), ..Default::default() }
                    };
                    core.emit(Event::Tunnel(s));
                    return;
                }
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    let now = (counters.connections.load(Ordering::Relaxed), counters.bytes_in.load(Ordering::Relaxed), counters.bytes_out.load(Ordering::Relaxed));
                    if now != last {
                        last = now;
                        let mut s = status.lock().unwrap().clone();
                        (s.connections, s.bytes_in, s.bytes_out) = now;
                        core.emit(Event::Tunnel(s));
                    }
                }
            }
        }
    });
}

async fn start_listener(core: &Arc<Core>, t: &Tunnel, stop: watch::Receiver<bool>, counters: Arc<Counters>, status: Arc<Mutex<TunnelStatus>>) -> Result<u16> {
    // Make sure we can reach the host before claiming the port (the user started the
    // tunnel: this may ask for credentials).
    core.ssh.get(core, &t.host_id).await?;
    let addr = format!("{}:{}", t.bind_address.trim_start_matches('[').trim_end_matches(']'), t.bind_port);
    let addr = if t.bind_address.contains(':') && !t.bind_address.starts_with('[') { format!("[{}]:{}", t.bind_address, t.bind_port) } else { addr };
    let listener = TcpListener::bind(&addr).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse { invalid(format!("Port {} is already in use on this computer", t.bind_port)) } else { Error::Io(e) }
    })?;
    let port = listener.local_addr()?.port();
    // A "Disconnect" from here on is the user's: clients must not bring the host back.
    let generation = core.ssh.close_generation(&t.host_id);
    let (core, t) = (core.clone(), t.clone());
    tokio::spawn(async move {
        let mut stop = stop;
        let mut backoff = ACCEPT_BACKOFF_MIN;
        loop {
            let accepted = tokio::select! {
                _ = stop.changed() => return,
                acc = listener.accept() => acc,
            };
            let (sock, peer) = match accepted {
                Ok(x) => {
                    backoff = ACCEPT_BACKOFF_MIN;
                    x
                }
                Err(e) => {
                    // Out of file descriptors and the like: the next accept would fail at
                    // once again, so wait instead of spinning.
                    log::debug!("tunnel {}: accept failed: {e}", t.name);
                    tokio::select! {
                        _ = stop.changed() => return,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
                    continue;
                }
            };
            let Some(slot) = ConnectionSlot::take(&counters) else {
                log::debug!("tunnel {}: too many connections, {peer} refused", t.name);
                continue;
            };
            let (core, t, counters, status) = (core.clone(), t.clone(), counters.clone(), status.clone());
            tokio::spawn(async move {
                let _slot = slot;
                let r = if t.kind == TunnelKind::Dynamic {
                    socks5(&core, &t, sock, peer, counters, generation).await
                } else {
                    forward_local(&core, &t, sock, peer, counters, generation).await
                };
                if let Err(e) = r {
                    if needs_the_user(&e) {
                        core.tunnels.needs_reconnect(&t.id, &status, &e);
                    }
                    log::debug!("tunnel {}: {e}", t.name);
                }
            });
        }
    });
    Ok(port)
}

/// The connection can't come back by itself: only the user can bring it back.
fn needs_the_user(e: &Error) -> bool {
    matches!(e, Error::Auth(_) | Error::HostKey(_) | Error::Cancelled | Error::Locked | Error::NotFound(_))
}

/// The connection for a new tunnel client: the open one, or a reconnect that never asks
/// anything (nobody is watching a tunnel take a client, and a reconnect after a lost
/// connection must not pop up password prompts). After the user's "Disconnect" the host
/// stays disconnected.
async fn tunnel_connection(core: &Arc<Core>, t: &Tunnel, generation: u64) -> Result<Arc<Connection>> {
    if let Some(c) = core.ssh.existing(&t.host_id).await {
        return Ok(c);
    }
    if core.ssh.close_generation(&t.host_id) != generation {
        return Err(Error::Cancelled);
    }
    crate::ssh::unattended(core.ssh.get(core, &t.host_id)).await
}

/// A direct-tcpip channel to host:port, opened on behalf of `peer`.
async fn open_direct(conn: &Connection, host: String, port: u16, peer: SocketAddr) -> Result<ChannelStream<Msg>> {
    let open = conn.handle.channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32);
    let ch = tokio::time::timeout(CHANNEL_OPEN_TIMEOUT, open).await.map_err(|_| Error::Timeout("the server didn't open the forwarded connection".into()))??;
    Ok(ch.into_stream())
}

async fn forward_local(core: &Arc<Core>, t: &Tunnel, sock: TcpStream, peer: SocketAddr, counters: Arc<Counters>, generation: u64) -> Result<()> {
    let conn = tunnel_connection(core, t, generation).await?;
    let ch = open_direct(&conn, t.dest_host.clone(), t.dest_port, peer).await?;
    pipe(sock, ch, counters).await;
    Ok(())
}

/// Minimal SOCKS5 (RFC 1928): no auth, CONNECT only, IPv4/IPv6/domain.
async fn socks5(core: &Arc<Core>, t: &Tunnel, mut sock: TcpStream, peer: SocketAddr, counters: Arc<Counters>, generation: u64) -> Result<()> {
    // A client that connects and says nothing must not hold a slot for long.
    let (host, port) = tokio::time::timeout(SOCKS_HANDSHAKE_TIMEOUT, socks5_request(&mut sock)).await.map_err(|_| invalid("the SOCKS client took too long"))??;
    let conn = match tunnel_connection(core, t, generation).await {
        Ok(c) => c,
        Err(e) => {
            let _ = sock.write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return Err(e);
        }
    };
    match open_direct(&conn, host, port, peer).await {
        Ok(ch) => {
            sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            pipe(sock, ch, counters).await;
            Ok(())
        }
        Err(e) => {
            let _ = sock.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            Err(e)
        }
    }
}

/// The SOCKS5 greeting and CONNECT request: where the client wants to go.
async fn socks5_request<S: AsyncRead + AsyncWrite + Unpin>(sock: &mut S) -> Result<(String, u16)> {
    let mut hdr = [0u8; 2];
    sock.read_exact(&mut hdr).await?;
    if hdr[0] != 5 {
        return Err(invalid("not a SOCKS5 client"));
    }
    let mut methods = vec![0u8; hdr[1] as usize];
    sock.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        sock.write_all(&[5, 0xff]).await?;
        return Err(invalid("SOCKS client wants authentication"));
    }
    sock.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    sock.read_exact(&mut req).await?;
    if req[1] != 1 {
        sock.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(invalid("only CONNECT is supported"));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            sock.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        4 => {
            let mut a = [0u8; 16];
            sock.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        3 => {
            let mut l = [0u8; 1];
            sock.read_exact(&mut l).await?;
            let mut name = vec![0u8; l[0] as usize];
            sock.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        _ => return Err(invalid("bad SOCKS address type")),
    };
    let mut p = [0u8; 2];
    sock.read_exact(&mut p).await?;
    Ok((host, u16::from_be_bytes(p)))
}

async fn start_remote(core: &Arc<Core>, t: &Tunnel, stop: watch::Receiver<bool>, counters: Arc<Counters>, status: Arc<Mutex<TunnelStatus>>) -> Result<u16> {
    let conn = core.ssh.get(core, &t.host_id).await?;
    let bind = if t.bind_address.trim().is_empty() { "127.0.0.1".to_string() } else { t.bind_address.clone() };
    let request = conn.handle.tcpip_forward(bind.clone(), t.bind_port as u32);
    let port = match tokio::time::timeout(CHANNEL_OPEN_TIMEOUT, request).await {
        Err(_) => return Err(Error::Timeout("the server didn't answer the remote forward request".into())),
        Ok(Err(_)) => return Err(invalid("The server refused the remote forward (is AllowTcpForwarding off, or the port taken?)")),
        Ok(Ok(p)) => p,
    };
    let port = if port == 0 { t.bind_port as u32 } else { port };
    conn.remote_forwards
        .lock()
        .unwrap()
        .insert(port, RemoteTarget { tunnel_id: t.id.clone(), host: t.dest_host.clone(), port: t.dest_port, counters });
    let mut stop = stop;
    let (core, id, host_id, bind_address) = (core.clone(), t.id.clone(), t.host_id.clone(), t.bind_address.clone());
    // A "Disconnect" from here on is the user's, not a drop.
    let generation = core.ssh.close_generation(&host_id);
    tokio::spawn(async move {
        // The forward lives on this connection only: when it closes (dropped, replaced
        // by a reconnect, disconnected), the tunnel must not keep claiming to run.
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    conn.remote_forwards.lock().unwrap().remove(&port);
                    let _ = tokio::time::timeout(CHANNEL_OPEN_TIMEOUT, conn.handle.cancel_tcpip_forward(bind, port)).await;
                    return;
                }
                _ = tokio::time::sleep(REMOTE_CHECK) => {
                    if conn.is_closed() {
                        conn.remote_forwards.lock().unwrap().remove(&port);
                        let dropped = core.ssh.close_generation(&host_id) == generation;
                        let resume = dropped.then(|| Resume { host_id: host_id.clone(), bind_address: bind_address.clone() });
                        core.tunnels.connection_lost(&id, &status, resume);
                        return;
                    }
                }
            }
        }
    });
    Ok(port as u16)
}

/// Copies both ways, counting bytes as they flow.
pub async fn pipe<A>(sock: A, ch: ChannelStream<Msg>, counters: Arc<Counters>)
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    counters.connections.fetch_add(1, Ordering::Relaxed);
    let (mut sr, mut sw) = tokio::io::split(sock);
    let (mut cr, mut cw) = tokio::io::split(ch);
    // Set when the server-to-client side gives up on the client: the other side stops
    // too, so the channel is closed (dropped) instead of left open with nobody reading it.
    let cut = tokio::sync::Notify::new();
    let up = async {
        // The server's window paces this side: a write waits for it, which only holds up
        // this one connection.
        let copy = async {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match sr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        counters.bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                    }
                }
            }
        };
        tokio::select! {
            _ = copy => {}
            _ = cut.notified() => {}
        }
        let _ = cw.shutdown().await;
    };
    let down = async {
        if !drain_to_client(&mut cr, &mut sw, &counters, DrainLimits::DEFAULT).await {
            cut.notify_one();
        }
        let _ = sw.shutdown().await;
    };
    tokio::join!(up, down);
    counters.connections.fetch_sub(1, Ordering::Relaxed);
}

/// One step of `drain_to_client`.
enum Drain {
    Read(std::io::Result<usize>),
    Wrote(std::io::Result<usize>),
    Stalled,
}

/// Copies the server's data to the local client, reading the channel promptly whatever
/// the client does.
///
/// russh grants the server more window as soon as data arrives, not when it is read (and
/// 0.65 has no way to tie it to consumption: `Handler::adjust_window` is only told after
/// the credit is sent), so the server always sends at link speed. The data reaches us
/// through a bounded queue that the connection's own task fills: if this side stopped
/// reading because the client stopped reading, that task would block, and every channel
/// of the connection (terminals, SFTP, other tunnels) would freeze. So the data waits
/// here instead, bounded, and a client is cut off only when more than `max_queued` waits
/// for it (or `MAX_QUEUED_TOTAL` for all clients), or when it takes nothing for `stall`
/// while more than `high_water` waits.
///
/// Returns true when the server ended the stream and everything was delivered, false
/// when the client was cut off or went away.
async fn drain_to_client<R, W>(cr: &mut R, sw: &mut W, counters: &Counters, limits: DrainLimits) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut queue: VecDeque<Vec<u8>> = VecDeque::new();
    // Bytes waiting, and how much of the front chunk is already written.
    let (mut queued, mut offset) = (0usize, 0usize);
    let mut buf = vec![0u8; 64 * 1024];
    let mut eof = false;
    // Last time the client took data, or the backlog went over the high-water mark.
    let mut progress = tokio::time::Instant::now();
    let delivered = loop {
        if eof && queue.is_empty() {
            break true;
        }
        let step = {
            let front = queue.front().map(|c| &c[offset..]);
            let stall_armed = queued > limits.high_water;
            tokio::select! {
                r = cr.read(&mut buf), if !eof => Drain::Read(r),
                w = sw.write(front.unwrap_or(&[])), if front.is_some() => Drain::Wrote(w),
                _ = tokio::time::sleep_until(progress + limits.stall), if stall_armed => Drain::Stalled,
            }
        };
        match step {
            // The server is done (or the channel broke): deliver what is left.
            Drain::Read(Ok(0)) | Drain::Read(Err(_)) => eof = true,
            Drain::Read(Ok(n)) => {
                if queued <= limits.high_water && queued + n > limits.high_water {
                    progress = tokio::time::Instant::now();
                }
                queue.push_back(buf[..n].to_vec());
                queued += n;
                let total = QUEUED_TOTAL.fetch_add(n, Ordering::Relaxed) + n;
                if queued > limits.max_queued || total > MAX_QUEUED_TOTAL {
                    break false;
                }
            }
            Drain::Wrote(Ok(0)) | Drain::Wrote(Err(_)) | Drain::Stalled => break false,
            Drain::Wrote(Ok(n)) => {
                progress = tokio::time::Instant::now();
                offset += n;
                queued -= n;
                QUEUED_TOTAL.fetch_sub(n, Ordering::Relaxed);
                counters.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                if queue.front().is_some_and(|c| offset == c.len()) {
                    queue.pop_front();
                    offset = 0;
                }
            }
        }
    };
    QUEUED_TOTAL.fetch_sub(queued, Ordering::Relaxed);
    delivered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_client_that_reads_gets_everything() {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| i as u8).collect();
        let (mut client, mut ours) = tokio::io::duplex(64 * 1024);
        let reader = tokio::spawn(async move {
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            got
        });
        let counters = Counters::default();
        let mut src = &data[..];
        assert!(drain_to_client(&mut src, &mut ours, &counters, DrainLimits::DEFAULT).await);
        drop(ours);
        assert_eq!(reader.await.unwrap(), data);
        assert_eq!(counters.bytes_in.load(Ordering::Relaxed), data.len() as u64);
    }

    #[tokio::test]
    async fn a_client_that_stops_reading_is_cut_off_not_waited_for() {
        let small = |stall: Duration| DrainLimits { max_queued: 1024 * 1024, high_water: 1024, stall };
        // The server keeps sending (an endless stream) and the client reads nothing: the
        // channel is still drained, until the queue limit cuts the client off.
        let (_client, mut ours) = tokio::io::duplex(1024);
        let mut endless = tokio::io::repeat(7);
        let cut = tokio::time::timeout(Duration::from_secs(10), drain_to_client(&mut endless, &mut ours, &Counters::default(), small(Duration::from_secs(60)))).await;
        assert!(!cut.expect("never blocks on the client"));

        // A backlog over the high-water mark that the client never takes: cut off after
        // the stall time.
        let (_client, mut ours) = tokio::io::duplex(4);
        let (mut server, mut channel) = tokio::io::duplex(64 * 1024);
        server.write_all(&[1u8; 4000]).await.unwrap();
        let cut = tokio::time::timeout(Duration::from_secs(10), drain_to_client(&mut channel, &mut ours, &Counters::default(), small(Duration::from_millis(100)))).await;
        assert!(!cut.expect("the stall timer fires"));
    }

    #[tokio::test]
    async fn an_idle_client_with_a_small_backlog_is_left_alone() {
        // A paused client (a video on hold) with less than the high-water mark waiting:
        // never cut off, however long it waits.
        let (mut client, mut ours) = tokio::io::duplex(4);
        let (mut server, mut channel) = tokio::io::duplex(64 * 1024);
        server.write_all(b"twenty bytes waiting").await.unwrap();
        let limits = DrainLimits { max_queued: 1024 * 1024, high_water: 1024, stall: Duration::from_millis(20) };
        let drain = tokio::spawn(async move { drain_to_client(&mut channel, &mut ours, &Counters::default(), limits).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!drain.is_finished(), "an idle client below the high-water mark stays connected");
        // It resumes reading and gets everything once the server ends the stream.
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"twenty bytes waiting");
        assert!(drain.await.unwrap());
    }

    #[test]
    fn connections_per_tunnel_are_capped() {
        let counters = Arc::new(Counters::default());
        let slots: Vec<ConnectionSlot> = (0..MAX_TUNNEL_CONNECTIONS).map(|_| ConnectionSlot::take(&counters).unwrap()).collect();
        assert!(ConnectionSlot::take(&counters).is_none());
        drop(slots);
        assert_eq!(counters.active.load(Ordering::SeqCst), 0);
        assert!(ConnectionSlot::take(&counters).is_some());
    }

    #[tokio::test]
    async fn socks_requests_are_parsed() {
        let (mut client, mut ours) = tokio::io::duplex(1024);
        client.write_all(&[5, 1, 0, 5, 1, 0, 3, 7]).await.unwrap();
        client.write_all(b"db.lan\0").await.unwrap();
        client.write_all(&5432u16.to_be_bytes()).await.unwrap();
        // "db.lan\0" is 7 bytes, as announced.
        let (host, port) = socks5_request(&mut ours).await.unwrap();
        assert_eq!((host.as_str(), port), ("db.lan\0", 5432));
        let mut reply = [0u8; 2];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [5, 0]);
        // A client that says nothing is given up on by the caller's timeout.
        let (_quiet, mut ours) = tokio::io::duplex(1024);
        assert!(tokio::time::timeout(Duration::from_millis(50), socks5_request(&mut ours)).await.is_err());
    }

    #[test]
    fn loopback_detection() {
        for ok in ["127.0.0.1", "localhost", "::1", "[::1]", "127.0.0.2"] {
            assert!(is_loopback(ok), "{ok}");
        }
        for bad in ["0.0.0.0", "192.168.1.5", "", "::", "example.com"] {
            assert!(!is_loopback(bad), "{bad}");
        }
    }
}
