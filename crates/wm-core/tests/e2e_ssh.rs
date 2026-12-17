//! End-to-end tests against a real OpenSSH server.
//!
//! Start the throwaway server first: `scripts/e2e-sshd.sh` (127.0.0.1:2222, its own keys
//! under target/e2e-sshd/), then run `WM_E2E=1 cargo test -p wm-core --test e2e_ssh`.
//! Without WM_E2E=1 the test is skipped. Unix only, like the script, the local shell and
//! the permission checks.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wm_core::events::{Event, EventSink};
use wm_core::model::{Host, HostAuth, Tunnel, TunnelKind};
use wm_core::paths::Paths;
use wm_core::prompts::{AuthAnswer, HostKeyDecision};
use wm_core::transfers::TransferRequest;
use wm_core::{Core, Error, keys, ops, sftp, terminal, transfers};
use zeroize::Zeroizing;

struct AutoSink {
    core: OnceLock<Weak<Core>>,
    decision: Mutex<HostKeyDecision>,
    passphrase: Mutex<Option<String>>,
    choice: Mutex<String>,
    host_key_prompts: Mutex<Vec<String>>,
    /// How many trusted keys each host-key prompt listed.
    host_key_known: Mutex<Vec<usize>>,
    /// Answers the core refused (Trust on a changed key…).
    host_key_refused: std::sync::atomic::AtomicUsize,
}

impl EventSink for AutoSink {
    fn emit(&self, e: Event) {
        let Some(core) = self.core.get().and_then(|w| w.upgrade()) else { return };
        match e {
            Event::HostKeyPrompt(p) => {
                self.host_key_prompts.lock().unwrap().push(p.kind.clone());
                self.host_key_known.lock().unwrap().push(p.known.len());
                // Answers like a user who typed the host name and compared the fingerprint. An
                // answer the core refuses leaves the prompt open; the user then keeps it blocked.
                if core.prompts.respond_host_key(&p.prompt_id, *self.decision.lock().unwrap(), Some(p.host.as_str()), true).is_err() {
                    self.host_key_refused.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = core.prompts.respond_host_key(&p.prompt_id, HostKeyDecision::Reject, None, false);
                }
            }
            Event::AuthPrompt(p) => {
                let pass = self.passphrase.lock().unwrap().clone();
                let ans = pass.map(|s| AuthAnswer { answers: p.fields.iter().map(|_| Zeroizing::new(s.clone())).collect(), remember: false });
                let _ = core.prompts.respond_auth(&p.prompt_id, ans);
            }
            Event::ChoicePrompt(p) => {
                let _ = core.prompts.respond_choice(&p.prompt_id, &self.choice.lock().unwrap());
            }
            _ => {}
        }
    }
}

fn e2e_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e-sshd")
}

fn sha256_file(p: &Path) -> String {
    wm_core::crypto::sha256_hex(&std::fs::read(p).unwrap())
}

fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "root".into())
}

fn host(label: &str, key: &str) -> Host {
    Host {
        label: label.into(),
        address: "127.0.0.1".into(),
        port: std::env::var("WM_E2E_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(2222),
        user: user(),
        auth: HostAuth { key_id: Some(key.into()), ..Default::default() },
        keepalive_secs: 10,
        ..Default::default()
    }
}

async fn wait_transfer(core: &Arc<Core>, id: &str) -> wm_core::events::TransferInfo {
    let start = Instant::now();
    loop {
        let t = core.transfers.list().into_iter().find(|t| t.id == id).expect("transfer exists");
        if matches!(t.state.as_str(), "done" | "failed" | "cancelled") {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(120), "transfer took too long: {t:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Opens a remote terminal whose output is collected in a buffer, and answers the
/// device-attributes query (ESC[c) the way a terminal emulator would. Without an answer,
/// fish waits 10 s and then runs with its terminal features turned off, which isn't how
/// it runs in the app (xterm.js answers at once).
async fn open_term(core: &Arc<Core>, host_id: &str, cols: u32, rows: u32) -> (String, Arc<Mutex<Vec<u8>>>) {
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let b2 = buf.clone();
    let sid = terminal::open_remote(core, host_id, cols, rows, Arc::new(move |d| b2.lock().unwrap().extend(d))).await.unwrap();
    let (core2, sid2, b3) = (core.clone(), sid.clone(), buf.clone());
    tokio::spawn(async move {
        let mut answered = 0;
        loop {
            let asked = {
                let b = b3.lock().unwrap();
                let count = |q: &[u8]| b.windows(q.len()).filter(|w| *w == q).count();
                count(b"\x1b[c") + count(b"\x1b[0c")
            };
            while answered < asked {
                if core2.terminals.reply(&sid2, b"\x1b[?62;22c".to_vec()).is_err() {
                    return;
                }
                answered += 1;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    (sid, buf)
}

fn text_of(buf: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&buf.lock().unwrap()).to_string()
}

async fn wait_text(buf: &Arc<Mutex<Vec<u8>>>, needle: &str, secs: u64) {
    let start = Instant::now();
    while !text_of(buf).contains(needle) {
        assert!(start.elapsed() < Duration::from_secs(secs), "no {needle:?} in the terminal output: {:?}", text_of(buf));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

async fn roundtrip(port: u16, msg: &[u8]) -> Vec<u8> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(msg).await.unwrap();
    let mut out = vec![0u8; msg.len()];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut out)).await.expect("echo timed out").unwrap();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end() {
    let e2e_t0 = Instant::now();
    if std::env::var("WM_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set WM_E2E=1 and run scripts/e2e-sshd.sh");
        return;
    }
    let dir = e2e_dir();
    assert!(dir.join("client_ed25519").exists(), "run scripts/e2e-sshd.sh first");
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(AutoSink {
        core: OnceLock::new(),
        decision: Mutex::new(HostKeyDecision::Trust),
        passphrase: Mutex::new(Some("test-passphrase".into())),
        choice: Mutex::new("overwrite".into()),
        host_key_prompts: Mutex::new(vec![]),
        host_key_known: Mutex::new(vec![]),
        host_key_refused: Default::default(),
    });
    let core = Core::new(Paths::at(tmp.path()), sink.clone()).unwrap();
    sink.core.set(Arc::downgrade(&core)).ok();
    core.vault_create("e2e master password").unwrap();

    // keys: a plain one and a passphrase-protected one
    let plain = keys::decode(&std::fs::read_to_string(dir.join("client_ed25519")).unwrap(), None).unwrap();
    let plain = core.key_add(&plain, "e2e plain", None, None).unwrap();
    let enc_text = std::fs::read_to_string(dir.join("client_enc")).unwrap();
    assert!(keys::needs_passphrase(&enc_text));
    let enc = keys::decode(&enc_text, Some("test-passphrase")).unwrap();
    let enc = core.key_add(&enc, "e2e encrypted", Some("test-passphrase"), None).unwrap();

    let h = core.host_save(host("e2e", &plain.id)).unwrap();

    println!("e2e {:>6.1}s  connect", e2e_t0.elapsed().as_secs_f32());
    // ---- connect: strict TOFU prompt, post-quantum kex, modern cipher
    let conn = core.ssh.get(&core, &h.id).await.expect("connect");
    let d = conn.details.lock().unwrap().clone();
    println!("negotiated: {} / {} / {}", d.kex, d.cipher, d.host_key_algorithm);
    assert_eq!(d.kex, "mlkem768x25519-sha256");
    assert_eq!(d.cipher, "chacha20-poly1305@openssh.com");
    assert_eq!(sink.host_key_prompts.lock().unwrap().as_slice(), ["new"]);
    assert_eq!(core.known_hosts().unwrap().len(), 1);

    println!("e2e {:>6.1}s  exec through POSIX sh even with a fish l", e2e_t0.elapsed().as_secs_f32());
    // ---- exec through POSIX sh even with a fish login shell
    let out = conn.exec_sh("x=40; echo \"hello-$((x+2))\"", None, Duration::from_secs(10), 1024).await.unwrap();
    assert_eq!(out.stdout_str().trim(), "hello-42");

    println!("e2e {:>6.1}s  interactive terminal", e2e_t0.elapsed().as_secs_f32());
    // ---- interactive terminal
    let (sid, buf) = open_term(&core, &h.id, 100, 30).await;
    core.terminals.resize(&sid, 120, 40).unwrap();
    core.terminals.write(&sid, b"echo wm-e2e-term-ok\r".to_vec()).unwrap();
    let start = Instant::now();
    loop {
        let text = String::from_utf8_lossy(&buf.lock().unwrap()).to_string();
        if text.matches("wm-e2e-term-ok").count() >= 2 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "terminal output: {text}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    core.terminals.close(&sid);

    println!("e2e {:>6.1}s  logging a remote terminal to a file (pla", e2e_t0.elapsed().as_secs_f32());
    // ---- logging a remote terminal to a file (plain text)
    let log_path = tmp.path().join("session.log");
    let (sid, buf) = open_term(&core, &h.id, 100, 30).await;
    core.terminals.log_start(&core, &sid, &log_path.display().to_string(), true).unwrap();
    // The output differs from the echoed input. (No quotes or brackets: an interactive
    // fish 4 auto-closes them while "typing".) The first prompt may take a while: fish
    // waits up to 10 s for terminal query answers nobody sends here.
    core.terminals.write(&sid, b"echo wm-log-ok | tr a-z A-Z\r".to_vec()).unwrap();
    wait_text(&buf, "WM-LOG-OK", 30).await;
    core.terminals.log_stop(&core, &sid).unwrap();
    wait_for("the log file", 5, || std::fs::read_to_string(&log_path).is_ok_and(|t| t.contains("WM-LOG-OK"))).await;
    let log = std::fs::read(&log_path).unwrap();
    assert!(!log.contains(&0x1b), "plain logs have no escape sequences: {:?}", String::from_utf8_lossy(&log));
    assert!(!log.windows(2).any(|w| w == b"\r\n"), "CRLF became LF");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    core.terminals.close(&sid);

    println!("e2e {:>6.1}s  tmux configured", e2e_t0.elapsed().as_secs_f32());
    // ---- tmux configured: without tmux on the server it falls back to the login shell, and
    // only then are shell integration and the startup command typed
    let has_tmux = conn.exec_sh("command -v tmux", None, Duration::from_secs(10), 256).await.unwrap().ok();
    let th = core
        .host_save(Host {
            tmux_session: Some("wm-e2e".into()),
            shell_integration: true,
            startup_command: Some("echo wm-startup-ok | tr a-z A-Z".into()),
            ..host("e2e-tmux", &plain.id)
        })
        .unwrap();
    let (tsid, buf) = open_term(&core, &th.id, 100, 30).await;
    if has_tmux {
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!text_of(&buf).contains("WM-STARTUP-OK"), "nothing is typed into tmux");
        core.terminals.close(&tsid);
        let _ = conn.exec_sh("tmux kill-session -t wm-e2e", None, Duration::from_secs(10), 256).await;
    } else {
        wait_text(&buf, "WM-STARTUP-OK", 30).await;
        core.terminals.write(&tsid, b"true\r".to_vec()).unwrap();
        // ours: the status, a prompt mark, then the folder (fish 4 also sends 133 marks of
        // its own, with ESC \ as terminator, so these BEL-terminated ones are the snippet's)
        wait_text(&buf, "\x1b]133;D;0\x07\x1b]133;A\x07\x1b]7;file://", 30).await;
        core.terminals.close(&tsid);
    }

    println!("e2e {:>6.1}s  local terminal", e2e_t0.elapsed().as_secs_f32());
    // ---- local terminal
    let lbuf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let l2 = lbuf.clone();
    let lsid = terminal::open_local(&core, 80, 24, Some("/bin/sh".into()), None, Some("echo local-$((1+1))-ok".into()), Arc::new(move |d| l2.lock().unwrap().extend(d))).unwrap();
    let start = Instant::now();
    while !String::from_utf8_lossy(&lbuf.lock().unwrap()).contains("local-2-ok") {
        assert!(start.elapsed() < Duration::from_secs(10), "local terminal output: {}", String::from_utf8_lossy(&lbuf.lock().unwrap()));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = core.terminals.list().into_iter().find(|s| s.id == lsid).and_then(|s| s.pid).expect("local pid");
    core.terminals.close(&lsid);
    // Closing hangs the shell up (and types nothing into it): the process goes away.
    wait_for("the local shell to exit", 10, || !std::path::Path::new(&format!("/proc/{pid}")).exists()).await;

    println!("e2e {:>6.1}s  SFTP operations", e2e_t0.elapsed().as_secs_f32());
    // ---- SFTP operations
    let rdir = format!("/tmp/wm-e2e-{}", &wm_core::model::new_id()[..8]);
    sftp::mkdir(&core, &h.id, &rdir).await.unwrap();
    let f = format!("{rdir}/a.txt");
    let m1 = sftp::write_text(&core, &h.id, &f, "first\n", None, false).await.unwrap();
    let t = sftp::read_text(&core, &h.id, &f, 1 << 20).await.unwrap();
    assert_eq!(t.content, "first\n");
    assert!(matches!(sftp::write_text(&core, &h.id, &f, "x", Some(m1 + 1000), false).await, Err(Error::Conflict)));
    sftp::chmod(&core, &h.id, std::slice::from_ref(&f), 0o640, false).await.unwrap();
    sftp::write_text(&core, &h.id, &f, "second\n", Some(m1), false).await.unwrap();
    let st = sftp::stat(&core, &h.id, &f).await.unwrap();
    assert_eq!(st.permissions, 0o640, "atomic save keeps permissions");
    assert_eq!(sftp::checksum(&core, &h.id, &f).await.unwrap(), wm_core::crypto::sha256_hex(b"second\n"));
    sftp::rename(&core, &h.id, &f, &format!("{rdir}/b.txt")).await.unwrap();
    sftp::symlink(&core, &h.id, "b.txt", &format!("{rdir}/link")).await.unwrap();
    let listing = sftp::list(&core, &h.id, &rdir).await.unwrap();
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"b.txt") && names.contains(&"link"), "{names:?}");
    assert!(listing.entries.iter().any(|e| e.kind == "symlink" && e.link_target.as_deref() == Some("b.txt")));

    // saving through a symlink writes its target and keeps the link
    sftp::write_text(&core, &h.id, &format!("{rdir}/link"), "through the link\n", None, false).await.unwrap();
    assert_eq!(sftp::stat(&core, &h.id, &format!("{rdir}/link")).await.unwrap().kind, "symlink");
    assert_eq!(sftp::read_text(&core, &h.id, &format!("{rdir}/b.txt"), 1 << 20).await.unwrap().content, "through the link\n");
    assert_eq!(sftp::stat(&core, &h.id, &format!("{rdir}/b.txt")).await.unwrap().permissions, 0o640, "the target keeps its mode");

    // `~` paths
    assert_eq!(sftp::canonicalize(&core, &h.id, "~").await.unwrap(), sftp::home(&core, &h.id).await.unwrap());

    // a file that isn't UTF-8 is not silently rewritten; names that aren't UTF-8 don't
    // break deleting or folder transfers
    let setup = format!(
        "cd {d} && printf 'caf\\351\\n' > latin1.txt && mkdir mixed && echo ok > mixed/ok.txt && touch \"mixed/$(printf 'bad\\377name')\"",
        d = wm_core::sanitize::shell_quote(&rdir)
    );
    assert!(conn.exec_sh(&setup, None, Duration::from_secs(10), 1024).await.unwrap().ok());
    let latin1 = format!("{rdir}/latin1.txt");
    let t = sftp::read_text(&core, &h.id, &latin1, 1 << 20).await.unwrap();
    assert!(t.lossy, "{t:?}");
    assert!(matches!(sftp::write_text(&core, &h.id, &latin1, "café\n", None, false).await, Err(Error::Invalid(_))));
    sftp::write_text_with(&core, &h.id, &latin1, "café\n", None, false, true).await.unwrap();
    let t = sftp::read_text(&core, &h.id, &latin1, 1 << 20).await.unwrap();
    assert!(!t.lossy && t.content == "café\n");
    let mixed_dir = tmp.path().join("mixed-down");
    std::fs::create_dir_all(&mixed_dir).unwrap();
    let md = core
        .transfers
        .start(&core, TransferRequest { host_id: h.id.clone(), direction: "download".into(), sources: vec![format!("{rdir}/mixed")], dest_dir: mixed_dir.display().to_string(), dest_host_id: None, conflict: None })
        .unwrap();
    let info = wait_transfer(&core, &md[0]).await;
    assert_eq!(info.state, "done", "{info:?}");
    assert_eq!(info.files_total, 1, "the badly named file is skipped");
    assert_eq!(std::fs::read_to_string(mixed_dir.join("mixed/ok.txt")).unwrap(), "ok\n");
    sftp::delete(&core, &h.id, &[format!("{rdir}/mixed")]).await.expect("deleting a folder with a non-UTF-8 name");
    let home = sftp::home(&core, &h.id).await.unwrap();
    for bad in ["~", "~/", "/", &format!("{home}/"), &format!("{rdir}/../..")] {
        assert!(matches!(sftp::delete(&core, &h.id, &[bad.to_string()]).await, Err(Error::Invalid(_))), "{bad} must be refused");
    }

    println!("e2e {:>6.1}s  transfers", e2e_t0.elapsed().as_secs_f32());
    // ---- transfers: upload, download, server-to-server, conflicts, resume
    let local = tmp.path().join("payload.bin");
    let data: Vec<u8> = (0..24 * 1024 * 1024u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(&local, &data).unwrap();
    let want = sha256_file(&local);
    {
        let mut s = core.settings();
        s.transfers.verify_checksum = true;
        core.set_settings(s).unwrap();
    }
    let t0 = Instant::now();
    let up = core
        .transfers
        .start(&core, TransferRequest { host_id: h.id.clone(), direction: "upload".into(), sources: vec![local.display().to_string()], dest_dir: rdir.clone(), dest_host_id: None, conflict: None })
        .unwrap();
    let info = wait_transfer(&core, &up[0]).await;
    assert_eq!(info.state, "done", "{info:?}");
    assert_eq!(info.checksum_ok, Some(true));
    println!("upload 24 MiB: {:?}", t0.elapsed());
    let down_dir = tmp.path().join("down");
    std::fs::create_dir_all(&down_dir).unwrap();
    let remote_file = format!("{rdir}/payload.bin");
    let dn = core
        .transfers
        .start(&core, TransferRequest { host_id: h.id.clone(), direction: "download".into(), sources: vec![remote_file.clone()], dest_dir: down_dir.display().to_string(), dest_host_id: None, conflict: None })
        .unwrap();
    let info = wait_transfer(&core, &dn[0]).await;
    assert_eq!(info.state, "done", "{info:?}");
    assert_eq!(sha256_file(&down_dir.join("payload.bin")), want);

    // keep both on conflict
    let again = core
        .transfers
        .start(&core, TransferRequest { host_id: h.id.clone(), direction: "upload".into(), sources: vec![local.display().to_string()], dest_dir: rdir.clone(), dest_host_id: None, conflict: Some("rename".into()) })
        .unwrap();
    assert_eq!(wait_transfer(&core, &again[0]).await.state, "done");
    assert!(sftp::list(&core, &h.id, &rdir).await.unwrap().entries.iter().any(|e| e.name == "payload (2).bin"));

    // resume a download from a partial file: only when its marker matches the source
    let remote_mtime = sftp::stat(&core, &h.id, &remote_file).await.unwrap().mtime as u32;
    let marker = transfers::resume_marker(data.len() as u64, Some(remote_mtime)).unwrap();
    let stale = transfers::resume_marker(data.len() as u64, Some(remote_mtime - 60)).unwrap();
    let garbage = vec![0x5au8; 5 * 1024 * 1024];
    let download_into = |name: &str, part: &[u8], mark: Option<&str>| {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("payload.bin").display().to_string();
        // a part as an earlier attempt leaves it: private, and named by its marker
        let part_path = transfers::part_name(&dst, "0123456789ab");
        std::fs::write(&part_path, part).unwrap();
        std::fs::set_permissions(&part_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        if let Some(m) = mark {
            let text = transfers::marker_text(m, "payload.bin.0123456789ab.wm-part");
            wm_core::paths::write_private(Path::new(&transfers::part_marker_name(&dst)), text.as_bytes()).unwrap();
        }
        let id = core
            .transfers
            .start(&core, TransferRequest { host_id: h.id.clone(), direction: "download".into(), sources: vec![remote_file.clone()], dest_dir: dir.display().to_string(), dest_host_id: None, conflict: None })
            .unwrap()
            .remove(0);
        (dir, id)
    };
    // the right bytes and a matching marker: resumed
    let (dir, id) = download_into("resume", &data[..5 * 1024 * 1024], Some(&marker));
    assert_eq!(wait_transfer(&core, &id).await.state, "done");
    assert_eq!(sha256_file(&dir.join("payload.bin")), want);
    assert!(!std::path::Path::new(&transfers::part_marker_name(&dir.join("payload.bin").display().to_string())).exists());
    // a part from another version of the file (or without a marker): starts over
    for (name, mark) in [("stale", Some(stale.as_str())), ("unmarked", None)] {
        let (dir, id) = download_into(name, &garbage, mark);
        let info = wait_transfer(&core, &id).await;
        assert_eq!(info.state, "done", "{name}: {info:?}");
        assert_eq!(sha256_file(&dir.join("payload.bin")), want, "{name}: restarted from zero");
    }
    // proof that a matching marker really resumes: garbage kept as the prefix fails the checksum
    let (_, id) = download_into("resumed-garbage", &garbage, Some(&marker));
    let info = wait_transfer(&core, &id).await;
    assert_eq!(info.state, "failed", "{info:?}");
    assert_eq!(info.checksum_ok, Some(false));

    // server to server (a second host entry for the same server)
    let h2 = core.host_save(Host { label: "e2e-b".into(), ..host("e2e-b", &plain.id) }).unwrap();
    let rdir2 = format!("{rdir}-b");
    sftp::mkdir(&core, &h2.id, &rdir2).await.unwrap();
    let rr = core
        .transfers
        .start(&core, TransferRequest { host_id: h.id.clone(), direction: "remote".into(), sources: vec![remote_file.clone()], dest_dir: rdir2.clone(), dest_host_id: Some(h2.id.clone()), conflict: None })
        .unwrap();
    assert_eq!(wait_transfer(&core, &rr[0]).await.state, "done");
    assert_eq!(sftp::checksum(&core, &h2.id, &format!("{rdir2}/payload.bin")).await.unwrap(), want);

    println!("e2e {:>6.1}s  tunnels", e2e_t0.elapsed().as_secs_f32());
    // ---- tunnels
    let echo = echo_server().await;
    let save = |name: &str, kind: TunnelKind, bind: &str| {
        core.tunnel_save(Tunnel { name: name.into(), host_id: h.id.clone(), kind, bind_address: bind.into(), bind_port: 0, dest_host: "127.0.0.1".into(), dest_port: echo, ..Default::default() })
            .unwrap()
    };
    let lt = save("local", TunnelKind::Local, "127.0.0.1");
    let st = core.tunnels.start(&core, &lt.id, false).await.unwrap();
    assert_eq!(roundtrip(st.bound_port.unwrap(), b"through-local").await, b"through-local");
    let public = save("public", TunnelKind::Local, "0.0.0.0");
    assert!(core.tunnels.start(&core, &public.id, false).await.is_err(), "public binds need confirmation");
    let dt = save("socks", TunnelKind::Dynamic, "127.0.0.1");
    let ds = core.tunnels.start(&core, &dt.id, false).await.unwrap();
    {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", ds.bound_port.unwrap())).await.unwrap();
        s.write_all(&[5, 1, 0]).await.unwrap();
        let mut r = [0u8; 2];
        s.read_exact(&mut r).await.unwrap();
        assert_eq!(r, [5, 0]);
        let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
        req.extend_from_slice(&echo.to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0, "SOCKS reply {rep:?}");
        s.write_all(b"via-socks").await.unwrap();
        let mut out = [0u8; 9];
        s.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"via-socks");
    }
    let rt = save("remote", TunnelKind::Remote, "127.0.0.1");
    let rst = core.tunnels.start(&core, &rt.id, false).await.unwrap();
    assert_eq!(roundtrip(rst.bound_port.unwrap(), b"through-remote").await, b"through-remote");
    // The -R forward lives on the connection: when it drops the tunnel stops (with an
    // error) and comes back with the next connection.
    core.ssh.existing(&h.id).await.expect("pooled connection").disconnect().await;
    wait_for("the remote tunnel to notice", 10, || !core.tunnels.is_running(&rt.id)).await;
    // The local tunnel's next client reconnects the dropped host by itself, without asking
    // anything (a vault key without passphrase, a known host key); that connection brings
    // the remote tunnel back too.
    let prompts_before = sink.host_key_prompts.lock().unwrap().len();
    assert_eq!(roundtrip(st.bound_port.unwrap(), b"local-after-drop").await, b"local-after-drop");
    assert_eq!(sink.host_key_prompts.lock().unwrap().len(), prompts_before);
    core.ssh.get(&core, &h.id).await.expect("reconnect");
    let start = Instant::now();
    let port = loop {
        if let Some(p) = core.tunnels.statuses().into_iter().find(|s| s.id == rt.id && s.status == "running").and_then(|s| s.bound_port) {
            break p;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "the remote tunnel did not come back");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(roundtrip(port, b"after-reconnect").await, b"after-reconnect");
    // After the user's "Disconnect" it stays stopped.
    core.ssh.close(&core, &h.id).await;
    wait_for("the remote tunnel to stop", 10, || !core.tunnels.is_running(&rt.id)).await;
    assert!(!core.tunnels.is_running(&lt.id) && !core.tunnels.is_running(&dt.id), "Disconnect stops the host's local tunnels too");
    let conn = core.ssh.get(&core, &h.id).await.expect("reconnect");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!core.tunnels.is_running(&rt.id), "a disconnected tunnel doesn't come back by itself");
    core.tunnels.stop_all();

    println!("e2e {:>6.1}s  Disconnect ends terminals instead of bei", e2e_t0.elapsed().as_secs_f32());
    // ---- "Disconnect" ends terminals instead of being undone by auto-reconnect
    let (dsid, buf) = open_term(&core, &h2.id, 80, 24).await;
    core.ssh.close(&core, &h2.id).await;
    wait_for("the terminal to end", 10, || !core.terminals.list().iter().any(|s| s.id == dsid)).await;
    assert!(text_of(&buf).contains("disconnected") && !text_of(&buf).contains("reconnected"), "{}", text_of(&buf));

    println!("e2e {:>6.1}s  jump host chain", e2e_t0.elapsed().as_secs_f32());
    // ---- jump host chain
    let jumped = core.host_save(Host { jump_chain: vec![h.id.clone()], ..host("e2e-jumped", &plain.id) }).unwrap();
    let jc = core.ssh.get(&core, &jumped.id).await.expect("connect through the jump host");
    assert_eq!(jc.details.lock().unwrap().via, vec!["e2e".to_string()]);
    assert_eq!(jc.exec_sh("echo jumped", None, Duration::from_secs(10), 100).await.unwrap().stdout_str().trim(), "jumped");

    println!("e2e {:>6.1}s  passphrase-protected key (asked through ", e2e_t0.elapsed().as_secs_f32());
    // ---- passphrase-protected key (asked through the prompt, then cached)
    let eh = core.host_save(host("e2e-enc", &enc.id)).unwrap();
    core.ssh.get(&core, &eh.id).await.expect("login with the encrypted key");
    *sink.passphrase.lock().unwrap() = None; // a second login must not ask again
    core.ssh.close(&core, &eh.id).await;
    core.ssh.get(&core, &eh.id).await.expect("cached key");

    println!("e2e {:>6.1}s  stats, snippets", e2e_t0.elapsed().as_secs_f32());
    // ---- stats, snippets
    let s1 = ops::server_stats(&core, &h.id).await.unwrap();
    assert!(s1.cores > 0 && s1.mem_total > 0, "{s1:?}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let s2 = ops::server_stats(&core, &h.id).await.unwrap();
    assert!(s2.cpu_percent.is_some());
    let mut vars = BTreeMap::new();
    vars.insert("word".to_string(), "snippet-ok".to_string());
    let res = ops::run_on_hosts(&core, "echo {{word}}", &vars, &[h.id.clone(), h2.id.clone()], false).await.unwrap();
    assert!(res.iter().all(|r| r.stdout.trim() == "snippet-ok" && r.exit_code == Some(0)), "{res:?}");

    println!("e2e {:>6.1}s  installing a key into authorized_keys (i", e2e_t0.elapsed().as_secs_f32());
    // ---- installing a key into authorized_keys (in a throwaway HOME)
    let fake_home = format!("{rdir}/home");
    let line = keys::public_line(&keys::generate("ed25519", "rotated").unwrap());
    let cmd = format!("HOME={}; export HOME; {}", wm_core::sanitize::shell_quote(&fake_home), keys::install_command(&line));
    assert_eq!(conn.exec_sh(&cmd, None, Duration::from_secs(10), 100).await.unwrap().stdout_str().trim(), "added");
    assert_eq!(conn.exec_sh(&cmd, None, Duration::from_secs(10), 100).await.unwrap().stdout_str().trim(), "present");

    println!("e2e {:>6.1}s  a changed host key blocks the connection", e2e_t0.elapsed().as_secs_f32());
    // ---- a changed host key blocks the connection
    core.mutate(|d| {
        for k in d.known_hosts.iter_mut() {
            k.fingerprint = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
        }
        Ok(())
    })
    .unwrap();
    core.ssh.close_all().await;
    *sink.decision.lock().unwrap() = HostKeyDecision::Reject;
    let blocked = core.ssh.get(&core, &h.id).await;
    assert!(matches!(blocked, Err(Error::HostKey(_))), "changed key must block: {:?}", blocked.as_ref().err());
    assert_eq!(sink.host_key_prompts.lock().unwrap().last().map(String::as_str), Some("changed"));
    *sink.decision.lock().unwrap() = HostKeyDecision::Replace;
    core.ssh.get(&core, &h.id).await.expect("replaced key connects");

    println!("e2e {:>6.1}s  only another key type is trusted, one th", e2e_t0.elapsed().as_secs_f32());
    // ---- only another key type is trusted, one this client asks for first: the server
    // not using it means the trusted key is gone (or someone without it is answering).
    // That is a change, listing what is trusted, not a first connection.
    core.mutate(|d| {
        for k in d.known_hosts.iter_mut() {
            k.algorithm = "ecdsa-sha2-nistp256".into();
            k.fingerprint = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".into();
        }
        Ok(())
    })
    .unwrap();
    core.ssh.close_all().await;
    *sink.decision.lock().unwrap() = HostKeyDecision::Trust;
    let refused = sink.host_key_refused.load(std::sync::atomic::Ordering::SeqCst);
    let blocked = core.ssh.get(&core, &h.id).await;
    assert!(matches!(blocked, Err(Error::HostKey(_))), "a skipped trusted type can't just be trusted: {:?}", blocked.as_ref().err());
    assert_eq!(sink.host_key_refused.load(std::sync::atomic::Ordering::SeqCst), refused + 1, "the core refused Trust for a changed key");
    assert_eq!(sink.host_key_prompts.lock().unwrap().last().map(String::as_str), Some("changed"));
    assert!(sink.host_key_known.lock().unwrap().last().is_some_and(|n| *n >= 1));
    *sink.decision.lock().unwrap() = HostKeyDecision::Replace;
    core.ssh.get(&core, &h.id).await.expect("replacing the trusted key connects");
    let kh = core.known_hosts().unwrap();
    assert!(!kh.is_empty() && kh.iter().all(|k| k.algorithm == "ssh-ed25519"), "the host's old keys were replaced: {kh:?}");

    println!("e2e {:>6.1}s  a trusted key of a type this client can'", e2e_t0.elapsed().as_secs_f32());
    // ---- a trusted key of a type this client can't use at all (DSA): "newType", and
    // trusting the new key keeps the other one
    core.mutate(|d| {
        for k in d.known_hosts.iter_mut() {
            k.algorithm = "ssh-dss".into();
            k.fingerprint = "SHA256:CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC".into();
        }
        Ok(())
    })
    .unwrap();
    core.ssh.close_all().await;
    *sink.decision.lock().unwrap() = HostKeyDecision::Trust;
    core.ssh.get(&core, &h.id).await.expect("a new key type is trusted like a first connection");
    assert_eq!(sink.host_key_prompts.lock().unwrap().last().map(String::as_str), Some("newType"));
    assert!(sink.host_key_known.lock().unwrap().last().is_some_and(|n| *n >= 1));
    let kh = core.known_hosts().unwrap();
    assert!(kh.iter().any(|k| k.algorithm == "ssh-dss") && kh.iter().any(|k| k.algorithm == "ssh-ed25519"), "{kh:?}");

    println!("e2e {:>6.1}s  clean up", e2e_t0.elapsed().as_secs_f32());
    // ---- clean up
    sftp::delete(&core, &h.id, &[rdir.clone(), rdir2.clone()]).await.unwrap();
    core.ssh.close_all().await;
}
