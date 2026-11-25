//! File operations on a host over the shared SFTP session.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::core::Core;
use crate::error::{Error, Result, invalid};
use crate::model::{DirListing, FileEntry};
use crate::prompts::{AuthPrompt, PromptField};
use crate::sanitize::{display_name, join_remote, parent_remote, perm_string, shell_quote};
use crate::ssh::{Connection, ExecOutput};

pub async fn session(core: &Arc<Core>, host_id: &str) -> Result<(Arc<Connection>, Arc<SftpSession>)> {
    let conn = core.ssh.get(core, host_id).await?;
    match conn.sftp().await {
        Ok(s) => Ok((conn, s)),
        Err(_) => {
            conn.reset_sftp().await;
            let s = conn.sftp().await?;
            Ok((conn, s))
        }
    }
}

/// Runs an SFTP operation, reopening the session once if it broke.
async fn with_sftp<T, F, Fut>(core: &Arc<Core>, host_id: &str, f: F) -> Result<T>
where
    F: Fn(Arc<SftpSession>) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, russh_sftp::client::error::Error>>,
{
    let (conn, s) = session(core, host_id).await?;
    match f(s).await {
        Ok(v) => Ok(v),
        Err(russh_sftp::client::error::Error::Status(st)) => Err(Error::Sftp(status_text(&st))),
        Err(_) => {
            conn.reset_sftp().await;
            let s = conn.sftp().await?;
            f(s).await.map_err(|e| match e {
                russh_sftp::client::error::Error::Status(st) => Error::Sftp(status_text(&st)),
                other => Error::Sftp(other.to_string()),
            })
        }
    }
}

fn status_text(st: &russh_sftp::protocol::Status) -> String {
    use russh_sftp::protocol::StatusCode as C;
    match st.status_code {
        C::NoSuchFile => "No such file or folder".into(),
        C::PermissionDenied => "Permission denied".into(),
        C::Failure => if st.error_message.is_empty() { "The server reported a failure".into() } else { st.error_message.clone() },
        _ => if st.error_message.is_empty() { format!("{:?}", st.status_code) } else { st.error_message.clone() },
    }
}

pub fn entry_from(name: &str, a: &FileAttributes) -> FileEntry {
    let ft = a.file_type();
    let kind = if ft.is_dir() {
        "dir"
    } else if ft.is_symlink() {
        "symlink"
    } else if ft.is_file() {
        "file"
    } else {
        "other"
    };
    let mode = a.permissions.unwrap_or(0) & 0o7777;
    let (shown, suspicious) = display_name(name);
    FileEntry {
        name: if suspicious { shown } else { name.to_string() },
        kind: kind.into(),
        size: a.size.unwrap_or(0),
        mtime: a.mtime.unwrap_or(0) as u64,
        permissions: mode,
        perm_string: perm_string(mode, kind),
        owner: a.user.clone().unwrap_or_else(|| a.uid.map(|u| u.to_string()).unwrap_or_default()),
        group: a.group.clone().unwrap_or_else(|| a.gid.map(|g| g.to_string()).unwrap_or_default()),
        link_target: None,
        suspicious_name: suspicious,
        target_is_dir: false,
    }
}

pub async fn home(core: &Arc<Core>, host_id: &str) -> Result<String> {
    with_sftp(core, host_id, |s| async move { s.canonicalize(".").await.map(|p| p.to_string()) }).await
}

pub async fn canonicalize(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    let p = path.to_string();
    with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.canonicalize(p).await.map(|p| p.to_string()) }
    })
    .await
}

pub async fn list(core: &Arc<Core>, host_id: &str, path: &str) -> Result<DirListing> {
    let path = if path.trim().is_empty() { home(core, host_id).await? } else { canonicalize(core, host_id, path).await.unwrap_or_else(|_| path.to_string()) };
    let p = path.clone();
    let (_, s) = session(core, host_id).await?;
    let dir = s.read_dir(p.clone()).await.map_err(|e| match e {
        russh_sftp::client::error::Error::Status(st) => Error::Sftp(status_text(&st)),
        other => Error::Sftp(other.to_string()),
    })?;
    let mut entries = Vec::new();
    let mut links = 0;
    for e in dir {
        let raw = e.file_name();
        let name = raw.to_string();
        if name == "." || name == ".." {
            continue;
        }
        let mut fe = entry_from(&name, &e.metadata());
        if fe.kind == "symlink" && links < 300 {
            links += 1;
            let full = join_remote(&p, &name);
            if let Ok(t) = s.read_link(full.clone()).await {
                fe.link_target = Some(t.to_string());
            }
            if let Ok(m) = s.metadata(full).await {
                fe.target_is_dir = m.file_type().is_dir();
            }
        }
        entries.push(fe);
    }
    entries.sort_by(|a, b| {
        let ad = a.kind == "dir" || a.target_is_dir;
        let bd = b.kind == "dir" || b.target_is_dir;
        bd.cmp(&ad).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(DirListing { path, entries })
}

pub async fn stat(core: &Arc<Core>, host_id: &str, path: &str) -> Result<FileEntry> {
    let p = path.to_string();
    let a = with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.symlink_metadata(p).await }
    })
    .await?;
    Ok(entry_from(crate::sanitize::file_name_remote(path), &a))
}

pub async fn mkdir(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let p = path.to_string();
    with_sftp(core, host_id, |s| {
        let p = p.clone();
        async move { s.create_dir(p).await }
    })
    .await
}

pub async fn create_file(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let (_, s) = session(core, host_id).await?;
    if s.try_exists(path.to_string()).await.unwrap_or(false) {
        return Err(invalid("A file with that name already exists"));
    }
    let f = s.open_with_flags(path.to_string(), OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::EXCLUDE).await?;
    f.close().await.map_err(Error::from)?;
    Ok(())
}

pub async fn rename(core: &Arc<Core>, host_id: &str, from: &str, to: &str) -> Result<()> {
    let (_, s) = session(core, host_id).await?;
    if s.try_exists(to.to_string()).await.unwrap_or(false) {
        return Err(invalid("Something with that name already exists"));
    }
    s.rename(from.to_string(), to.to_string()).await.map_err(|e| Error::Sftp(e.to_string()))
}

/// Deletes files and folders recursively. Symlinks are removed, never followed.
pub async fn delete(core: &Arc<Core>, host_id: &str, paths: &[String]) -> Result<()> {
    let (_, s) = session(core, host_id).await?;
    for p in paths {
        if p.trim().is_empty() || p == "/" {
            return Err(invalid("Refusing to delete the root folder"));
        }
        delete_tree(&s, p).await?;
    }
    Ok(())
}

async fn delete_tree(s: &SftpSession, path: &str) -> Result<()> {
    let meta = s.symlink_metadata(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    if meta.file_type().is_dir() {
        // iterative post-order walk
        let mut stack = vec![(path.to_string(), false)];
        while let Some((dir, visited)) = stack.pop() {
            if visited {
                s.remove_dir(dir.clone()).await.map_err(|e| Error::Sftp(format!("{dir}: {e}")))?;
                continue;
            }
            stack.push((dir.clone(), true));
            for e in s.read_dir(dir.clone()).await.map_err(|e| Error::Sftp(format!("{dir}: {e}")))? {
                let name = e.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let full = join_remote(&dir, &name);
                if e.metadata().file_type().is_dir() {
                    stack.push((full, false));
                } else {
                    s.remove_file(full.clone()).await.map_err(|e| Error::Sftp(format!("{full}: {e}")))?;
                }
            }
        }
        Ok(())
    } else {
        s.remove_file(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))
    }
}

pub async fn chmod(core: &Arc<Core>, host_id: &str, paths: &[String], mode: u32, recursive: bool) -> Result<()> {
    if mode > 0o7777 {
        return Err(invalid("Invalid permission bits"));
    }
    let (_, s) = session(core, host_id).await?;
    for p in paths {
        let mut stack = vec![p.clone()];
        while let Some(cur) = stack.pop() {
            let meta = s.symlink_metadata(cur.clone()).await?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let attrs = FileAttributes { permissions: Some(mode), ..FileAttributes::empty() };
            s.set_metadata(cur.clone(), attrs).await.map_err(|e| Error::Sftp(format!("{cur}: {e}")))?;
            if recursive && meta.file_type().is_dir() {
                for e in s.read_dir(cur.clone()).await? {
                    let n = e.file_name().to_string();
                    if n != "." && n != ".." {
                        stack.push(join_remote(&cur, &n));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Creates `link` pointing at `target`. OpenSSH's sftp-server (nearly every server out
/// there) reads SSH_FXP_SYMLINK's two paths in the opposite order to the draft spec, so
/// the arguments are sent in OpenSSH order.
pub async fn symlink(core: &Arc<Core>, host_id: &str, target: &str, link: &str) -> Result<()> {
    let (_, s) = session(core, host_id).await?;
    if s.symlink_metadata(link.to_string()).await.is_ok() {
        return Err(invalid("Something with that name already exists"));
    }
    s.symlink(target.to_string(), link.to_string()).await.map_err(|e| Error::Sftp(e.to_string()))
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextFile {
    pub path: String,
    pub content: String,
    pub size: u64,
    pub mtime: u64,
    pub binary: bool,
    pub truncated: bool,
    pub permissions: u32,
}

pub async fn read_text(core: &Arc<Core>, host_id: &str, path: &str, max_bytes: u64) -> Result<TextFile> {
    let (_, s) = session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    if meta.file_type().is_dir() {
        return Err(invalid("That is a folder"));
    }
    let size = meta.size.unwrap_or(0);
    let mut f = s.open(path.to_string()).await.map_err(|e| Error::Sftp(format!("{path}: {e}")))?;
    let want = size.min(max_bytes) as usize;
    let mut buf = Vec::with_capacity(want);
    let mut chunk = vec![0u8; 256 * 1024];
    while buf.len() < want {
        let n = f.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let take = n.min(want - buf.len());
        buf.extend_from_slice(&chunk[..take]);
    }
    let binary = buf.iter().take(8192).any(|&b| b == 0);
    Ok(TextFile {
        path: path.into(),
        content: if binary { String::new() } else { String::from_utf8_lossy(&buf).into_owned() },
        size,
        mtime: meta.mtime.unwrap_or(0) as u64,
        binary,
        truncated: size > max_bytes,
        permissions: meta.permissions.unwrap_or(0) & 0o7777,
    })
}

/// Reads up to `max_bytes` as base64 (image previews).
pub async fn read_base64(core: &Arc<Core>, host_id: &str, path: &str, max_bytes: u64) -> Result<String> {
    let (_, s) = session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await?;
    if meta.size.unwrap_or(0) > max_bytes {
        return Err(invalid("The file is too large to preview"));
    }
    let mut f = s.open(path.to_string()).await?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).await?;
    Ok(base64::engine::general_purpose::STANDARD.encode(buf))
}

/// Writes a text file. `expected_mtime` guards against overwriting someone else's
/// change. Without sudo the write is atomic (temp file + rename, permissions kept).
pub async fn write_text(core: &Arc<Core>, host_id: &str, path: &str, content: &str, expected_mtime: Option<u64>, sudo: bool) -> Result<u64> {
    let (conn, s) = session(core, host_id).await?;
    let existing = s.metadata(path.to_string()).await.ok();
    if let (Some(exp), Some(m)) = (expected_mtime, existing.as_ref())
        && m.mtime.unwrap_or(0) as u64 != exp
    {
        return Err(Error::Conflict);
    }
    if sudo {
        let tmp = format!("/tmp/.wm-edit-{}", &crate::model::new_id()[..8]);
        write_file(&s, &tmp, content.as_bytes(), Some(0o600)).await?;
        let cmd = format!("cat {t} > {p} && rm -f {t}", t = shell_quote(&tmp), p = shell_quote(path));
        let out = sudo_exec(core, &conn, &cmd).await;
        let _ = s.remove_file(tmp).await;
        let out = out?;
        if !out.ok() {
            return Err(Error::Other(format!("sudo failed: {}", out.stderr_str().trim())));
        }
    } else {
        let dir = parent_remote(path);
        let name = crate::sanitize::file_name_remote(path);
        let tmp = join_remote(&dir, &format!(".{name}.wm-{}", &crate::model::new_id()[..8]));
        let mode = existing.as_ref().and_then(|m| m.permissions).map(|p| p & 0o7777);
        match write_file(&s, &tmp, content.as_bytes(), mode).await {
            Ok(()) => {
                if !replace(&s, &tmp, path).await? {
                    let _ = s.remove_file(tmp).await;
                    return Err(Error::Sftp("could not replace the file".into()));
                }
            }
            // The folder may be read-only while the file itself is writable.
            Err(_) => {
                let mut f = s.open_with_flags(path.to_string(), OpenFlags::WRITE | OpenFlags::TRUNCATE | OpenFlags::CREATE).await?;
                f.write_all(content.as_bytes()).await?;
                f.shutdown().await?;
            }
        }
    }
    let m = s.metadata(path.to_string()).await?;
    Ok(m.mtime.unwrap_or(0) as u64)
}

pub async fn write_file(s: &SftpSession, path: &str, data: &[u8], mode: Option<u32>) -> Result<()> {
    let mut f = s.open_with_flags(path.to_string(), OpenFlags::WRITE | OpenFlags::TRUNCATE | OpenFlags::CREATE).await?;
    f.write_all(data).await?;
    f.shutdown().await?;
    if let Some(m) = mode {
        let _ = s.set_metadata(path.to_string(), FileAttributes { permissions: Some(m), ..FileAttributes::empty() }).await;
    }
    Ok(())
}

/// Atomically replaces `dst` with `src` (posix-rename), falling back to remove + rename.
pub async fn replace(s: &SftpSession, src: &str, dst: &str) -> Result<bool> {
    if let Ok(true) = s.posix_rename(src.to_string(), dst.to_string()).await {
        return Ok(true);
    }
    if s.rename(src.to_string(), dst.to_string()).await.is_ok() {
        return Ok(true);
    }
    let _ = s.remove_file(dst.to_string()).await;
    Ok(s.rename(src.to_string(), dst.to_string()).await.is_ok())
}

/// Runs a command with sudo: passwordless first, otherwise asks for the password in the
/// secure prompt and feeds it on stdin (`sudo -S`). The password is never stored.
pub async fn sudo_exec(core: &Arc<Core>, conn: &Connection, cmd: &str) -> Result<ExecOutput> {
    let inner = format!("sh -c {}", shell_quote(cmd));
    let out = conn.exec_sh(&format!("sudo -n {inner}"), None, Duration::from_secs(120), 1 << 20).await?;
    if out.ok() {
        return Ok(out);
    }
    let needs_password = out.stderr_str().contains("password") || out.stderr_str().contains("a terminal is required");
    if !needs_password {
        return Ok(out);
    }
    let mut error = None;
    for _ in 0..3 {
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "sudo".into(),
            title: format!("sudo on {}", conn.label),
            host: None,
            user: Some(conn.details.lock().unwrap().user.clone()),
            key_name: None,
            instructions: "Your sudo password is sent to the server once and never saved.".into(),
            fields: vec![PromptField { label: "Password".into(), echo: false }],
            can_remember: false,
            error: error.clone(),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let mut input = ans.answers.first().map(|s| s.as_bytes().to_vec()).unwrap_or_default();
        input.push(b'\n');
        let out = conn.exec_sh(&format!("sudo -S -p '' {inner}"), Some(&input), Duration::from_secs(120), 1 << 20).await?;
        zeroize::Zeroize::zeroize(&mut input);
        if out.ok() || !out.stderr_str().to_lowercase().contains("incorrect password") && !out.stderr_str().contains("Sorry, try again") {
            return Ok(out);
        }
        error = Some("Wrong password".into());
    }
    Err(Error::Auth("sudo password rejected".into()))
}

/// SHA-256 of a remote file, computed on the server.
pub async fn checksum(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    let conn = core.ssh.get(core, host_id).await?;
    let q = shell_quote(path);
    let out = conn.exec_sh(&format!("sha256sum -- {q} 2>/dev/null || shasum -a 256 -- {q} 2>/dev/null || openssl dgst -sha256 -r {q}"), None, Duration::from_secs(600), 4096).await?;
    let text = out.stdout_str();
    let hex = text.split_whitespace().next().unwrap_or("").trim_start_matches('\\').to_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err(Error::Other("the server can't compute SHA-256 (no sha256sum, shasum or openssl)".into()))
    }
}
