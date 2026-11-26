//! Port forwarding: local (-L), remote (-R) and dynamic SOCKS5 (-D).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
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
use crate::ssh::RemoteTarget;

#[derive(Default)]
pub struct Counters {
    pub connections: AtomicU32,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
}

struct Running {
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

    /// The user disconnected the host: its dropped remote tunnels don't come back.
    pub fn forget_host(&self, host_id: &str) {
        self.resume.lock().unwrap().retain(|_, r| r.host_id != host_id);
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
        self.running.lock().unwrap().insert(id.into(), Running { stop: stop_tx, counters: counters.clone(), status: status.clone() });
        let result = match t.kind {
            TunnelKind::Local | TunnelKind::Dynamic => start_listener(core, &t, stop_rx.clone(), counters.clone()).await,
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

async fn start_listener(core: &Arc<Core>, t: &Tunnel, stop: watch::Receiver<bool>, counters: Arc<Counters>) -> Result<u16> {
    // Make sure we can reach the host before claiming the port.
    core.ssh.get(core, &t.host_id).await?;
    let addr = format!("{}:{}", t.bind_address.trim_start_matches('[').trim_end_matches(']'), t.bind_port);
    let addr = if t.bind_address.contains(':') && !t.bind_address.starts_with('[') { format!("[{}]:{}", t.bind_address, t.bind_port) } else { addr };
    let listener = TcpListener::bind(&addr).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse { invalid(format!("Port {} is already in use on this computer", t.bind_port)) } else { Error::Io(e) }
    })?;
    let port = listener.local_addr()?.port();
    let (core, t) = (core.clone(), t.clone());
    tokio::spawn(async move {
        let mut stop = stop;
        loop {
            tokio::select! {
                _ = stop.changed() => return,
                acc = listener.accept() => {
                    let Ok((sock, peer)) = acc else { continue };
                    let (core, t, counters) = (core.clone(), t.clone(), counters.clone());
                    tokio::spawn(async move {
                        let r = if t.kind == TunnelKind::Dynamic {
                            socks5(&core, &t, sock, peer, counters).await
                        } else {
                            forward_local(&core, &t, sock, peer, &t.dest_host, t.dest_port, counters).await
                        };
                        if let Err(e) = r {
                            log::debug!("tunnel {}: {e}", t.name);
                        }
                    });
                }
            }
        }
    });
    Ok(port)
}

async fn forward_local(core: &Arc<Core>, t: &Tunnel, sock: TcpStream, peer: SocketAddr, host: &str, port: u16, counters: Arc<Counters>) -> Result<()> {
    let conn = core.ssh.get(core, &t.host_id).await?;
    let ch = conn.handle.channel_open_direct_tcpip(host.to_string(), port as u32, peer.ip().to_string(), peer.port() as u32).await?;
    pipe(sock, ch.into_stream(), counters).await;
    Ok(())
}

/// Minimal SOCKS5 (RFC 1928): no auth, CONNECT only, IPv4/IPv6/domain.
async fn socks5(core: &Arc<Core>, t: &Tunnel, mut sock: TcpStream, peer: SocketAddr, counters: Arc<Counters>) -> Result<()> {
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
    let port = u16::from_be_bytes(p);
    let conn = match core.ssh.get(core, &t.host_id).await {
        Ok(c) => c,
        Err(e) => {
            let _ = sock.write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return Err(e);
        }
    };
    match conn.handle.channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32).await {
        Ok(ch) => {
            sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            pipe(sock, ch.into_stream(), counters).await;
            Ok(())
        }
        Err(e) => {
            let _ = sock.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            Err(e.into())
        }
    }
}

async fn start_remote(core: &Arc<Core>, t: &Tunnel, stop: watch::Receiver<bool>, counters: Arc<Counters>, status: Arc<Mutex<TunnelStatus>>) -> Result<u16> {
    let conn = core.ssh.get(core, &t.host_id).await?;
    let bind = if t.bind_address.trim().is_empty() { "127.0.0.1".to_string() } else { t.bind_address.clone() };
    let port = conn.handle.tcpip_forward(bind.clone(), t.bind_port as u32).await.map_err(|_| invalid("The server refused the remote forward (is AllowTcpForwarding off, or the port taken?)"))?;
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
                    let _ = conn.handle.cancel_tcpip_forward(bind, port).await;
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
    let c1 = counters.clone();
    let up = async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match sr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if cw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    c1.bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
        }
        let _ = cw.shutdown().await;
    };
    let c2 = counters.clone();
    let down = async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match cr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if sw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    c2.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
        }
        let _ = sw.shutdown().await;
    };
    tokio::join!(up, down);
    counters.connections.fetch_sub(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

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
