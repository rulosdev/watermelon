//! Higher-level operations built on connections: snippets, stats, services, server-side
//! file helpers, key lifecycle, local files, AI agents, sync, imports and backups.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::core::{Core, resolve_in};
use crate::error::{Error, Result, invalid};
use crate::events::{AgentSession, Event};
use crate::model::*;
use crate::prompts::{AuthPrompt, PromptField};
use crate::sanitize::{join_remote, parent_remote, perm_string, shell_quote};
use crate::{agents, import, keys, stats, sync, vault};

// ------------------------------------------------------------------ snippets

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub host_id: Id,
    pub label: String,
    pub exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Replaces `{{name}}` placeholders. Unknown placeholders are an error.
pub fn render_snippet(command: &str, vars: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("}}").ok_or_else(|| invalid("A placeholder is missing its closing }}"))?;
        let name = after[..end].trim();
        let v = vars.get(name).ok_or_else(|| invalid(format!("No value for {{{{{name}}}}}")))?;
        out.push_str(v);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

pub fn snippet_placeholders(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = command;
    while let Some(s) = rest.find("{{") {
        let after = &rest[s + 2..];
        let Some(e) = after.find("}}") else { break };
        let n = after[..e].trim().to_string();
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
        rest = &after[e + 2..];
    }
    out
}

pub async fn run_on_hosts(core: &Arc<Core>, command: &str, vars: &BTreeMap<String, String>, host_ids: &[Id], confirmed: bool) -> Result<Vec<RunResult>> {
    let cmd = render_snippet(command, vars)?;
    if host_ids.is_empty() {
        return Err(invalid("Pick at least one host"));
    }
    let prod: Vec<String> = core.read(|d| {
        host_ids.iter().filter_map(|id| resolve_in(d, id).ok()).filter(|r| r.environment == Environment::Production).map(|r| r.host.label).collect()
    })?;
    if !prod.is_empty() && !confirmed {
        let ok = crate::prompts::confirm(core, "Run on production?", &format!("This runs on {} production host(s): {}.\n\n{cmd}", prod.len(), prod.join(", ")), "Run it").await;
        if !ok {
            return Err(Error::Cancelled);
        }
    }
    let futs = host_ids.iter().map(|id| {
        let (core, cmd, id) = (core.clone(), cmd.clone(), id.clone());
        async move {
            let label = core.host(&id).map(|h| h.label).unwrap_or_default();
            let t = Instant::now();
            let r = async {
                let c = core.ssh.get(&core, &id).await?;
                c.exec(&cmd, None, Duration::from_secs(120), 256 * 1024).await
            }
            .await;
            match r {
                Ok(o) => RunResult {
                    host_id: id,
                    label,
                    exit_code: o.code,
                    stdout: o.stdout_str(),
                    stderr: o.stderr_str(),
                    duration_ms: t.elapsed().as_millis() as u64,
                    error: None,
                },
                Err(e) => RunResult { host_id: id, label, duration_ms: t.elapsed().as_millis() as u64, error: Some(e.to_string()), ..Default::default() },
            }
        }
    });
    Ok(join_all(futs).await)
}

// ------------------------------------------------------------------ stats & services

pub async fn server_stats(core: &Arc<Core>, host_id: &str) -> Result<stats::ServerStats> {
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec(stats::PROBE, None, Duration::from_secs(20), 512 * 1024).await?;
    let cur = stats::parse(&out.stdout_str(), now_ms())?;
    let mut prev = core.stats_prev.lock().await;
    let s = stats::compute(prev.get(host_id), &cur);
    prev.insert(host_id.to_string(), cur);
    Ok(s)
}

fn valid_unit(name: &str) -> bool {
    !name.is_empty() && name.len() < 200 && name.chars().all(|c| c.is_ascii_alphanumeric() || "@._:-".contains(c))
}

pub async fn service_action(core: &Arc<Core>, host_id: &str, name: &str, action: &str) -> Result<String> {
    if !valid_unit(name) {
        return Err(invalid("Invalid service name"));
    }
    if !matches!(action, "start" | "stop" | "restart" | "reload") {
        return Err(invalid("Invalid action"));
    }
    let c = core.ssh.get(core, host_id).await?;
    let out = crate::sftp::sudo_exec(core, &c, &format!("systemctl {action} {}", shell_quote(name))).await?;
    if out.ok() { Ok(out.stdout_str()) } else { Err(Error::Other(out.stderr_str().trim().to_string())) }
}

pub async fn service_logs(core: &Arc<Core>, host_id: &str, name: &str, lines: u32) -> Result<String> {
    if !valid_unit(name) {
        return Err(invalid("Invalid service name"));
    }
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&format!("journalctl -u {} -n {} --no-pager 2>&1", shell_quote(name), lines.min(2000)), None, Duration::from_secs(30), 1 << 20).await?;
    Ok(out.stdout_str())
}

// ------------------------------------------------------------------ server-side file helpers

pub async fn compress(core: &Arc<Core>, host_id: &str, paths: &[String], archive: &str) -> Result<String> {
    if paths.is_empty() {
        return Err(invalid("Nothing to compress"));
    }
    let dir = parent_remote(&paths[0]);
    let names: Vec<String> = paths.iter().map(|p| shell_quote(crate::sanitize::file_name_remote(p))).collect();
    let name = if archive.trim().is_empty() { format!("{}.tar.gz", crate::sanitize::file_name_remote(&paths[0])) } else { archive.trim().to_string() };
    if !crate::sanitize::is_safe_component(&name) {
        return Err(invalid("Invalid archive name"));
    }
    let target = join_remote(&dir, &name);
    let cmd = if name.ends_with(".zip") {
        format!("cd {} && zip -qr {} -- {}", shell_quote(&dir), shell_quote(&name), names.join(" "))
    } else {
        format!("cd {} && tar czf {} -- {}", shell_quote(&dir), shell_quote(&name), names.join(" "))
    };
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&cmd, None, Duration::from_secs(3600), 64 * 1024).await?;
    if out.ok() { Ok(target) } else { Err(Error::Other(out.stderr_str().trim().to_string())) }
}

pub async fn extract(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let dir = parent_remote(path);
    let q = shell_quote(path);
    let cmd = if path.ends_with(".zip") {
        format!("cd {} && unzip -q -n {q}", shell_quote(&dir))
    } else {
        // --no-same-owner / no absolute paths: tar strips leading '/' by default
        format!("cd {} && tar xf {q} --no-same-owner", shell_quote(&dir))
    };
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&cmd, None, Duration::from_secs(3600), 64 * 1024).await?;
    if out.ok() { Ok(()) } else { Err(Error::Other(out.stderr_str().trim().to_string())) }
}

pub async fn disk_usage(core: &Arc<Core>, host_id: &str, path: &str) -> Result<u64> {
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&format!("du -sk -- {} 2>/dev/null", shell_quote(path)), None, Duration::from_secs(300), 4096).await?;
    out.stdout_str().split_whitespace().next().and_then(|k| k.parse::<u64>().ok()).map(|k| k * 1024).ok_or_else(|| Error::Other("du failed".into()))
}

pub async fn search(core: &Arc<Core>, host_id: &str, dir: &str, pattern: &str) -> Result<Vec<String>> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Ok(vec![]);
    }
    let c = core.ssh.get(core, host_id).await?;
    let cmd = format!("find {} -xdev -iname {} 2>/dev/null | head -n 500", shell_quote(dir), shell_quote(&format!("*{pat}*")));
    let out = c.exec_sh(&cmd, None, Duration::from_secs(60), 1 << 20).await?;
    Ok(out.stdout_str().lines().map(|l| l.to_string()).filter(|l| !l.is_empty()).collect())
}

// ------------------------------------------------------------------ keys

async fn ask_new_passphrase(core: &Arc<Core>, title: &str, allow_empty: bool) -> Result<Option<Zeroizing<String>>> {
    let mut error = None;
    loop {
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "newPassphrase".into(),
            title: title.into(),
            host: None,
            user: None,
            key_name: None,
            instructions: if allow_empty { "Leave both empty to store the key without a passphrase.".into() } else { String::new() },
            fields: vec![PromptField { label: "Passphrase".into(), echo: false }, PromptField { label: "Repeat passphrase".into(), echo: false }],
            can_remember: false,
            error: error.clone(),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let a = ans.answers.first().cloned().unwrap_or_default();
        let b = ans.answers.get(1).cloned().unwrap_or_default();
        if *a != *b {
            error = Some("The passphrases don't match".into());
            continue;
        }
        if a.is_empty() {
            if allow_empty {
                return Ok(None);
            }
            error = Some("Enter a passphrase".into());
            continue;
        }
        return Ok(Some(a));
    }
}

pub async fn key_generate(core: &Arc<Core>, name: &str, algorithm: &str, comment: &str, protect: bool) -> Result<KeyRecord> {
    let alg = algorithm.to_string();
    let cm = comment.to_string();
    let key = tokio::task::spawn_blocking(move || keys::generate(&alg, &cm)).await.map_err(|e| Error::Other(e.to_string()))??;
    let pass = if protect { ask_new_passphrase(core, &format!("Passphrase for “{name}”"), false).await? } else { None };
    core.key_add(&key, name, pass.as_deref().map(|s| s.as_str()), None)
}

pub async fn key_import_file(core: &Arc<Core>, path: &str, name: Option<String>) -> Result<KeyRecord> {
    let p = PathBuf::from(path);
    let meta = std::fs::metadata(&p)?;
    if meta.len() > 64 * 1024 {
        return Err(invalid("That file is too large to be a private key"));
    }
    let text = Zeroizing::new(std::fs::read_to_string(&p).map_err(|_| invalid("That file is not a text key file"))?);
    let fname = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "key".into());
    let name = name.filter(|n| !n.trim().is_empty()).unwrap_or(fname.clone());
    if !keys::needs_passphrase(&text) {
        let key = keys::decode(&text, None)?;
        return core.key_add(&key, &name, None, Some(path.to_string()));
    }
    let mut error = None;
    for _ in 0..3 {
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "passphrase".into(),
            title: format!("Passphrase for {fname}"),
            host: None,
            user: None,
            key_name: Some(fname.clone()),
            instructions: "The key is stored in the vault with the same passphrase.".into(),
            fields: vec![PromptField { label: "Passphrase".into(), echo: false }],
            can_remember: false,
            error: error.clone(),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let pass = ans.answers.first().cloned().unwrap_or_default();
        match keys::decode(&text, Some(&pass)) {
            Ok(key) => return core.key_add(&key, &name, Some(&pass), Some(path.to_string())),
            Err(_) => error = Some("Wrong passphrase".into()),
        }
    }
    Err(Error::Auth("wrong passphrase".into()))
}

pub async fn key_change_passphrase(core: &Arc<Core>, id: &str) -> Result<()> {
    let key = crate::ssh::load_key(core, id).await?;
    let (rec, _) = core.key_record(id)?;
    let new = ask_new_passphrase(core, &format!("New passphrase for “{}”", rec.name), true).await?;
    let pem = keys::encode_openssh(&key, new.as_deref().map(|s| s.as_str()))?;
    core.key_set_material(id, &pem, new.is_some())
}

pub fn key_public(core: &Core, id: &str) -> Result<String> {
    Ok(core.key_record(id)?.0.public_key)
}

/// `format`: "openssh" (private, as stored) or "public".
pub fn key_export(core: &Core, id: &str, path: &str, format: &str) -> Result<()> {
    let (rec, pem) = core.key_record(id)?;
    let p = Path::new(path);
    match format {
        "public" => std::fs::write(p, format!("{}\n", rec.public_key))?,
        "openssh" => crate::paths::write_private(p, pem.as_bytes())?,
        _ => return Err(invalid("Unknown export format")),
    }
    Ok(())
}

pub async fn key_install(core: &Arc<Core>, key_id: &str, host_id: &str) -> Result<String> {
    let line = key_public(core, key_id)?;
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&keys::install_command(&line), None, Duration::from_secs(30), 4096).await?;
    if !out.ok() {
        return Err(Error::Other(format!("could not install the key: {}", out.stderr_str().trim())));
    }
    Ok(if out.stdout_str().contains("present") { "present".into() } else { "added".into() })
}

pub async fn key_uninstall(core: &Arc<Core>, key_id: &str, host_id: &str) -> Result<()> {
    let line = key_public(core, key_id)?;
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&keys::remove_command(&line), None, Duration::from_secs(30), 4096).await?;
    if out.ok() { Ok(()) } else { Err(Error::Other(out.stderr_str().trim().to_string())) }
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct RotateStep {
    pub host_id: Id,
    pub label: String,
    pub installed: bool,
    pub verified: bool,
    pub old_removed: bool,
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct RotateReport {
    pub new_key_id: Id,
    pub steps: Vec<RotateStep>,
}

/// Generates a replacement key, installs it everywhere the old one is used, proves it
/// works with a fresh login, then removes the old key from each host.
pub async fn key_rotate(core: &Arc<Core>, old_id: &str, algorithm: &str, protect: bool) -> Result<RotateReport> {
    let (old, _) = core.key_record(old_id)?;
    let new = key_generate(core, &format!("{} (rotated)", old.name), algorithm, &old.comment, protect).await?;
    let hosts: Vec<Host> = core.read(|d| {
        d.hosts
            .iter()
            .filter(|h| {
                h.auth.key_id.as_deref() == Some(old_id)
                    || h.auth.identity_id.as_ref().is_some_and(|i| d.identities.iter().any(|x| &x.id == i && x.key_id.as_deref() == Some(old_id)))
            })
            .cloned()
            .collect()
    })?;
    let mut report = RotateReport { new_key_id: new.id.clone(), steps: vec![] };
    for h in hosts {
        let mut step = RotateStep { host_id: h.id.clone(), label: h.label.clone(), ..Default::default() };
        match key_install(core, &new.id, &h.id).await {
            Ok(_) => step.installed = true,
            Err(e) => {
                step.error = Some(e.to_string());
                report.steps.push(step);
                continue;
            }
        }
        match test_login_with_key(core, &h.id, &new.id).await {
            Ok(()) => step.verified = true,
            Err(e) => {
                step.error = Some(format!("the new key did not work: {e}"));
                report.steps.push(step);
                continue;
            }
        }
        match key_uninstall(core, old_id, &h.id).await {
            Ok(()) => step.old_removed = true,
            Err(e) => step.error = Some(format!("old key not removed: {e}")),
        }
        report.steps.push(step);
    }
    // point hosts and identities at the new key where it was verified
    let verified: Vec<Id> = report.steps.iter().filter(|s| s.verified).map(|s| s.host_id.clone()).collect();
    core.mutate(|d| {
        for h in d.hosts.iter_mut().filter(|h| verified.contains(&h.id) && h.auth.key_id.as_deref() == Some(old_id)) {
            h.auth.key_id = Some(new.id.clone());
            h.updated_at = now_ms();
        }
        let all_ok = report.steps.iter().all(|s| s.verified);
        if all_ok {
            for i in d.identities.iter_mut().filter(|i| i.key_id.as_deref() == Some(old_id)) {
                i.key_id = Some(new.id.clone());
                i.updated_at = now_ms();
            }
        }
        Ok(())
    })?;
    Ok(report)
}

/// A fresh (unpooled) login using only one vault key.
pub async fn test_login_with_key(core: &Arc<Core>, host_id: &str, key_id: &str) -> Result<()> {
    let mut data = core.read(|d| d.clone())?;
    if let Some(h) = data.hosts.iter_mut().find(|h| h.id == host_id) {
        h.auth = HostAuth { key_id: Some(key_id.to_string()), ..Default::default() };
    }
    let r = resolve_in(&data, host_id)?;
    let conn = crate::ssh::connect_resolved(core, &r).await?;
    conn.disconnect().await;
    Ok(())
}

/// Connects once with the given (possibly unsaved) host settings and reports details.
pub async fn connection_test(core: &Arc<Core>, host: Host) -> Result<ConnectionDetails> {
    let mut data = core.read(|d| d.clone())?;
    let mut h = host;
    if h.id.is_empty() {
        h.id = format!("test-{}", new_id());
    }
    if h.port == 0 {
        h.port = 22;
    }
    data.hosts.retain(|x| x.id != h.id);
    data.hosts.push(h.clone());
    let r = resolve_in(&data, &h.id)?;
    let conn = crate::ssh::connect_resolved(core, &r).await?;
    let d = conn.details.lock().unwrap().clone();
    conn.disconnect().await;
    Ok(d)
}

pub async fn agent_identities() -> Vec<BTreeMap<String, String>> {
    let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_env().await else { return vec![] };
    agent
        .request_identities()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| match id {
            russh::keys::agent::AgentIdentity::PublicKey { key, comment } => {
                let mut m = BTreeMap::new();
                m.insert("algorithm".into(), key.algorithm().to_string());
                m.insert("fingerprint".into(), key.fingerprint(russh::keys::HashAlg::Sha256).to_string());
                m.insert("comment".into(), comment);
                Some(m)
            }
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------ local files

pub fn local_home() -> String {
    crate::paths::home_dir().display().to_string()
}

pub fn local_list(path: &str) -> Result<DirListing> {
    let p = if path.trim().is_empty() { crate::paths::home_dir() } else { PathBuf::from(path) };
    let p = std::fs::canonicalize(&p).unwrap_or(p);
    let mut entries = Vec::new();
    for e in std::fs::read_dir(&p)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(lm) = e.path().symlink_metadata() else { continue };
        let ft = lm.file_type();
        let kind = if ft.is_symlink() {
            "symlink"
        } else if ft.is_dir() {
            "dir"
        } else if ft.is_file() {
            "file"
        } else {
            "other"
        };
        let target = if ft.is_symlink() { std::fs::metadata(e.path()).ok() } else { None };
        #[cfg(unix)]
        let (mode, uid, gid) = {
            use std::os::unix::fs::MetadataExt;
            (lm.mode() & 0o7777, lm.uid(), lm.gid())
        };
        #[cfg(not(unix))]
        let (mode, uid, gid) = (0o644u32, 0u32, 0u32);
        let (shown, suspicious) = crate::sanitize::display_name(&name);
        entries.push(FileEntry {
            name: if suspicious { shown } else { name },
            kind: kind.into(),
            size: target.as_ref().map(|m| m.len()).unwrap_or(lm.len()),
            mtime: lm.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0),
            permissions: mode,
            perm_string: perm_string(mode, kind),
            owner: uid.to_string(),
            group: gid.to_string(),
            link_target: if ft.is_symlink() { std::fs::read_link(e.path()).ok().map(|t| t.display().to_string()) } else { None },
            suspicious_name: suspicious,
            target_is_dir: target.map(|m| m.is_dir()).unwrap_or(false),
        });
    }
    entries.sort_by(|a, b| {
        let ad = a.kind == "dir" || a.target_is_dir;
        let bd = b.kind == "dir" || b.target_is_dir;
        bd.cmp(&ad).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(DirListing { path: p.display().to_string(), entries })
}

pub fn local_mkdir(path: &str) -> Result<()> {
    std::fs::create_dir(path)?;
    Ok(())
}

pub fn local_rename(from: &str, to: &str) -> Result<()> {
    if Path::new(to).exists() {
        return Err(invalid("Something with that name already exists"));
    }
    std::fs::rename(from, to)?;
    Ok(())
}

/// Moves to the desktop trash (recoverable). Deletes permanently only when `permanent`
/// is set — the UI asks first when the trash isn't available.
pub fn local_trash(paths: &[String], permanent: bool) -> Result<bool> {
    if !permanent {
        let ok = std::process::Command::new("gio")
            .arg("trash")
            .arg("--")
            .args(paths)
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Ok(true);
        }
        return Err(Error::Other("The trash isn't available here, so nothing was deleted.".into()));
    }
    for p in paths {
        let m = std::fs::symlink_metadata(p)?;
        if m.is_dir() { std::fs::remove_dir_all(p)? } else { std::fs::remove_file(p)? }
    }
    Ok(false)
}

pub fn local_create_file(path: &str) -> Result<()> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists { invalid("A file with that name already exists") } else { Error::Io(e) }
    })?;
    Ok(())
}

/// Copies files and folders into `dest_dir` (keep-both naming on collisions). Symlinks
/// are copied as links, never followed.
pub fn local_copy(sources: &[String], dest_dir: &str) -> Result<usize> {
    fn copy_tree(src: &Path, dst: &Path, count: &mut usize) -> Result<()> {
        let m = std::fs::symlink_metadata(src)?;
        if m.file_type().is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)?;
        } else if m.is_dir() {
            std::fs::create_dir(dst)?;
            for e in std::fs::read_dir(src)? {
                let e = e?;
                copy_tree(&e.path(), &dst.join(e.file_name()), count)?;
            }
        } else {
            std::fs::copy(src, dst)?;
            *count += 1;
        }
        Ok(())
    }
    let dest = Path::new(dest_dir);
    if !dest.is_dir() {
        return Err(invalid("The destination folder doesn't exist"));
    }
    let mut count = 0;
    for s in sources {
        let src = Path::new(s);
        let name = src.file_name().ok_or_else(|| invalid("bad source path"))?;
        let canon_src = std::fs::canonicalize(src)?;
        if std::fs::canonicalize(dest)?.starts_with(&canon_src) {
            return Err(invalid("A folder can't be copied into itself"));
        }
        let mut target = dest.join(name);
        let mut k = 1;
        while target.symlink_metadata().is_ok() {
            target = PathBuf::from(crate::transfers::numbered(&dest.join(name).display().to_string(), k));
            k += 1;
        }
        copy_tree(src, &target, &mut count)?;
    }
    Ok(count)
}

// ------------------------------------------------------------------ AI agents

/// Detects agents in local terminals and derives their state. Call every ~2 s.
pub fn agents_tick(core: &Arc<Core>, prev: &mut HashMap<String, AgentSession>) -> Vec<AgentSession> {
    let roots = core.terminals.local_roots();
    let pids: Vec<u32> = roots.iter().map(|r| r.1).collect();
    let found = {
        let mut g = core.agent_detector.lock().unwrap();
        let det = g.get_or_insert_with(agents::AgentDetector::new);
        det.scan(&pids)
    };
    let now = now_ms();
    let mut out = Vec::new();
    for (sid, pid, last_output, cwd) in &roots {
        let quiet = last_output.elapsed();
        if let Some(a) = found.iter().find(|a| a.root_pid == *pid) {
            let state = if quiet < Duration::from_secs(3) || a.cpu_percent > 8.0 { "working" } else { "waiting" };
            let started = prev.get(sid).map(|p| p.started_at).unwrap_or(now);
            out.push(AgentSession {
                session_id: sid.clone(),
                kind: a.kind.clone(),
                display_name: a.display_name.clone(),
                state: state.into(),
                cwd: a.cwd.clone().or(cwd.clone()),
                pid: a.pid,
                cpu_percent: a.cpu_percent,
                memory_bytes: a.memory_bytes,
                started_at: started,
                last_activity: now - quiet.as_millis() as i64,
                title: None,
            });
        } else if let Some(p) = prev.get(sid)
            && (p.state != "finished" || now - p.last_activity < 10 * 60 * 1000)
        {
            // the agent exited: keep it as finished for a while
            let mut f = p.clone();
            if f.state != "finished" {
                f.state = "finished".into();
                f.last_activity = now;
                f.cpu_percent = 0.0;
            }
            out.push(f);
        }
    }
    prev.clear();
    for s in &out {
        prev.insert(s.session_id.clone(), s.clone());
    }
    out
}

/// Saves a pasted image privately and returns its path for the agent's prompt.
pub fn attach_image(core: &Core, data_b64: &str, ext: &str) -> Result<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data_b64.trim()).map_err(|_| invalid("Invalid image data"))?;
    if bytes.len() > 25 * 1024 * 1024 {
        return Err(invalid("The image is too large"));
    }
    let ext = match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        "gif" => "gif",
        _ => "png",
    };
    let dir = core.paths.private_tmp().join("attachments");
    std::fs::create_dir_all(&dir)?;
    crate::paths::restrict_dir(&dir)?;
    let path = dir.join(format!("image-{}.{ext}", &new_id()[..8]));
    crate::paths::write_private(&path, &bytes)?;
    Ok(path.display().to_string())
}

/// Removes attachments older than a day.
pub fn clean_attachments(core: &Core) {
    let dir = core.paths.private_tmp().join("attachments");
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.metadata().ok().and_then(|m| m.modified().ok()).map(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(86_400)).unwrap_or(false) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

pub fn remember_project(core: &Core, path: &str, name: Option<String>, pinned: Option<bool>) -> Result<()> {
    core.update_settings(|s| {
        let now = now_ms();
        match s.agent_projects.iter_mut().find(|p| p.path == path) {
            Some(p) => {
                p.last_used = now;
                if let Some(n) = name.clone().filter(|n| !n.trim().is_empty()) {
                    p.name = n;
                }
                if let Some(pin) = pinned {
                    p.pinned = pin;
                }
            }
            None => s.agent_projects.push(AgentProject {
                path: path.into(),
                name: name.unwrap_or_else(|| Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.into())),
                pinned: pinned.unwrap_or(false),
                last_used: now,
            }),
        }
        // keep pinned + 32 most recent
        s.agent_projects.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_used.cmp(&a.last_used)));
        let mut unpinned = 0;
        s.agent_projects.retain(|p| {
            if p.pinned {
                true
            } else {
                unpinned += 1;
                unpinned <= 32
            }
        });
    })
}

pub fn forget_project(core: &Core, path: &str) -> Result<()> {
    core.update_settings(|s| s.agent_projects.retain(|p| p.path != path))
}

// ------------------------------------------------------------------ sync

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub settings: SyncSettings,
    pub devices: Vec<DeviceInfo>,
    pub this_device: String,
    pub has_key: bool,
}

pub fn sync_status(core: &Core) -> Result<SyncStatus> {
    let s = core.settings();
    let (devices, has_key) = core.read(|d| (d.devices.clone(), d.sync_key.is_some()))?;
    Ok(SyncStatus { settings: s.sync.clone(), devices, this_device: s.device_id, has_key })
}

fn this_device(core: &Core) -> DeviceInfo {
    let s = core.settings();
    DeviceInfo { id: s.device_id, name: s.device_name, platform: std::env::consts::OS.into(), app_version: crate::version().into(), last_seen: now_ms(), revoked: false }
}

pub fn sync_configure(core: &Core, enabled: bool, folder: Option<String>, what: Option<SyncWhat>) -> Result<SyncStatus> {
    if enabled {
        let f = folder.clone().or(core.settings().sync.folder_path).ok_or_else(|| invalid("Choose the folder to sync through"))?;
        if !Path::new(&f).is_dir() {
            return Err(invalid("That folder doesn't exist"));
        }
        core.mutate(|d| {
            if d.sync_key.is_none() {
                d.sync_key = Some(sync::new_sync_key());
            }
            Ok(())
        })?;
    }
    core.update_settings(|s| {
        s.sync.enabled = enabled;
        if folder.is_some() {
            s.sync.folder_path = folder.clone();
        }
        if let Some(w) = what.clone() {
            s.sync.what = w;
        }
        s.sync.backend = "folder".into();
    })?;
    sync_status(core)
}

pub fn sync_now(core: &Core) -> Result<sync::MergeReport> {
    let s = core.settings();
    if !s.sync.enabled {
        return Err(invalid("Sync is off"));
    }
    let folder = s.sync.folder_path.clone().ok_or_else(|| invalid("No sync folder"))?;
    let key = core.read(|d| d.sync_key.clone())?.ok_or_else(|| invalid("Sync isn't set up on this device"))?;
    let folder = PathBuf::from(folder);
    let snaps = sync::read_snapshots(&folder, &key, &s.device_id)?;
    let me = this_device(core);
    let report = core.mutate(|d| {
        let r = sync::merge(d, &snaps, &s.sync.what);
        match d.devices.iter_mut().find(|x| x.id == me.id) {
            Some(x) => *x = DeviceInfo { revoked: x.revoked, ..me.clone() },
            None => d.devices.push(me.clone()),
        }
        Ok(r)
    })?;
    let snap = core.read(|d| sync::snapshot(d, &s.sync.what, &me))?;
    sync::write_snapshot(&folder, &key, &snap)?;
    core.update_settings(|st| st.sync.last_sync = Some(now_ms()))?;
    Ok(report)
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub code: String,
    pub confirmation: String,
    pub qr_svg: String,
}

pub fn sync_pairing(core: &Core) -> Result<Pairing> {
    let key = core.read(|d| d.sync_key.clone())?.ok_or_else(|| invalid("Turn on sync first"))?;
    let code = sync::pairing_code(&key);
    Ok(Pairing { qr_svg: sync::qr_svg(&code), confirmation: sync::confirmation_code(&key), code })
}

pub fn sync_join(core: &Core, code: &str, folder: &str) -> Result<sync::MergeReport> {
    let key = sync::parse_pairing_code(code)?;
    core.mutate(|d| {
        d.sync_key = Some(key.clone());
        Ok(())
    })?;
    sync_configure(core, true, Some(folder.to_string()), None)?;
    sync_now(core)
}

/// Revokes a device: marks it and rotates the sync key so it can't read new snapshots.
pub fn device_revoke(core: &Core, id: &str) -> Result<()> {
    if id == core.settings().device_id {
        return Err(invalid("You can't revoke this device"));
    }
    core.mutate(|d| {
        if let Some(x) = d.devices.iter_mut().find(|x| x.id == id) {
            x.revoked = true;
        }
        if d.sync_key.is_some() {
            d.sync_key = Some(sync::new_sync_key());
        }
        Ok(())
    })?;
    if let Some(folder) = core.settings().sync.folder_path {
        let _ = std::fs::remove_file(Path::new(&folder).join("watermelon-sync").join(format!("{id}.wms")));
    }
    Ok(())
}

pub fn device_rename(core: &Core, name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(invalid("The name can't be empty"));
    }
    core.update_settings(|s| s.device_name = name.trim().to_string())
}

// ------------------------------------------------------------------ import & backup

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportSelection {
    pub ssh_config_aliases: Vec<String>,
    pub known_hosts: bool,
    pub key_paths: Vec<String>,
    pub putty: bool,
    pub filezilla: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub hosts_added: usize,
    pub keys_added: usize,
    pub known_hosts_added: usize,
    pub skipped: Vec<String>,
}

pub async fn import_apply(core: &Arc<Core>, sel: ImportSelection) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    // keys first, so imported hosts can point at them
    let mut key_by_path: HashMap<String, Id> = HashMap::new();
    for p in &sel.key_paths {
        match key_import_file(core, p, None).await {
            Ok(r) => {
                report.keys_added += 1;
                key_by_path.insert(p.clone(), r.id);
            }
            Err(Error::Invalid(m)) if m.contains("already in the vault") => {
                if let Ok(Some(id)) = core.read(|d| d.keys.iter().find(|k| k.source_path.as_deref() == Some(p.as_str())).map(|k| k.id.clone())) {
                    key_by_path.insert(p.clone(), id);
                }
                report.skipped.push(format!("{p}: already imported"));
            }
            Err(e) => report.skipped.push(format!("{p}: {e}")),
        }
    }
    let scan = import::scan();
    let existing = core.read(|d| d.hosts.clone())?;
    let mut new_hosts = Vec::new();
    let mut new_tunnels = Vec::new();
    if !sel.ssh_config_aliases.is_empty() {
        let chosen: Vec<_> = scan.ssh_config_hosts.iter().filter(|h| sel.ssh_config_aliases.contains(&h.alias)).cloned().collect();
        let hosts = import::hosts_from_ssh_config(&chosen, &existing);
        new_tunnels = import::tunnels_from_ssh_config(&chosen, &hosts);
        new_hosts.extend(hosts);
    }
    if sel.putty {
        new_hosts.extend(import::hosts_from_putty());
    }
    if sel.filezilla {
        new_hosts.extend(import::hosts_from_filezilla());
    }
    // link IdentityFile notes to imported keys
    let home = crate::paths::home_dir();
    for h in new_hosts.iter_mut() {
        for line in h.notes.lines() {
            if let Some(path) = line.strip_prefix("IdentityFile: ") {
                let full = if let Some(rest) = path.strip_prefix("~/") { home.join(rest).display().to_string() } else { path.to_string() };
                if let Some(id) = key_by_path.get(&full).or(key_by_path.get(path)) {
                    h.auth.key_id = Some(id.clone());
                }
            }
        }
    }
    let n = new_hosts.len();
    core.mutate(|d| {
        let now = now_ms();
        for mut h in new_hosts {
            if h.id.is_empty() {
                h.id = new_id();
            }
            h.created_at = now;
            h.updated_at = now;
            d.hosts.push(h);
        }
        for mut t in new_tunnels {
            if t.id.is_empty() {
                t.id = new_id();
            }
            if d.hosts.iter().any(|h| h.id == t.host_id) {
                t.updated_at = now;
                d.tunnels.push(t);
            }
        }
        Ok(())
    })?;
    report.hosts_added = n;
    if sel.known_hosts {
        let path = crate::paths::home_dir().join(".ssh/known_hosts");
        let entries = import::known_hosts_from_file(&path);
        let added = core.mutate(|d| {
            let mut added = 0;
            for k in entries {
                if !d.known_hosts.iter().any(|x| x.host == k.host && x.port == k.port && x.fingerprint == k.fingerprint) {
                    d.known_hosts.push(k);
                    added += 1;
                }
            }
            Ok(added)
        })?;
        report.known_hosts_added = added;
    }
    core.update_settings(|s| s.onboarded = true)?;
    Ok(report)
}

/// Imports hosts from a file: Watermelon JSON export or CSV.
pub fn import_hosts_file(core: &Core, path: &str) -> Result<usize> {
    let text = std::fs::read_to_string(path)?;
    let (folders, hosts) = if text.trim_start().starts_with('{') { import::import_hosts_json(&text)? } else { (vec![], import::hosts_from_csv(&text)?) };
    let n = hosts.len();
    core.mutate(|d| {
        let now = now_ms();
        for f in folders {
            if !d.folders.iter().any(|x| x.id == f.id) {
                d.folders.push(f);
            }
        }
        for mut h in hosts {
            if h.id.is_empty() || d.hosts.iter().any(|x| x.id == h.id) {
                h.id = new_id();
            }
            if let Some(f) = &h.folder_id
                && !d.folders.iter().any(|x| &x.id == f)
            {
                h.folder_id = None;
            }
            h.created_at = now;
            h.updated_at = now;
            d.hosts.push(h);
        }
        Ok(())
    })?;
    Ok(n)
}

pub fn export_hosts_file(core: &Core, path: &str) -> Result<usize> {
    let lib = core.library()?;
    let json = import::export_hosts_json(&lib);
    std::fs::write(path, json)?;
    Ok(lib.hosts.len())
}

async fn ask_backup_password(core: &Arc<Core>, confirm: bool) -> Result<Zeroizing<String>> {
    let mut error = None;
    loop {
        let mut fields = vec![PromptField { label: "Backup password".into(), echo: false }];
        if confirm {
            fields.push(PromptField { label: "Repeat password".into(), echo: false });
        }
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "backupPassword".into(),
            title: if confirm { "Protect the backup".into() } else { "Open the backup".into() },
            host: None,
            user: None,
            key_name: None,
            instructions: if confirm { "The backup contains your passwords and keys. You need this password to restore it.".into() } else { String::new() },
            fields,
            can_remember: false,
            error: error.clone(),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let a = ans.answers.first().cloned().unwrap_or_default();
        if confirm && ans.answers.get(1).map(|b| **b != *a).unwrap_or(true) {
            error = Some("The passwords don't match".into());
            continue;
        }
        if confirm && a.chars().count() < 8 {
            error = Some("Use at least 8 characters".into());
            continue;
        }
        return Ok(a);
    }
}

pub async fn backup_export(core: &Arc<Core>, path: &str) -> Result<()> {
    let pw = ask_backup_password(core, true).await?;
    let mut data = core.read(|d| d.clone())?;
    data.sync_key = None;
    let bytes = tokio::task::spawn_blocking(move || vault::export_backup(&data, &pw)).await.map_err(|e| Error::Other(e.to_string()))??;
    crate::paths::write_private(Path::new(path), &bytes)?;
    Ok(())
}

pub async fn backup_import(core: &Arc<Core>, path: &str) -> Result<ImportReport> {
    let bytes = std::fs::read(path)?;
    let mut error = None;
    for _ in 0..3 {
        let _ = &error;
        let pw = ask_backup_password(core, false).await?;
        let b = bytes.clone();
        match tokio::task::spawn_blocking(move || vault::import_backup(&b, &pw)).await.map_err(|e| Error::Other(e.to_string()))? {
            Ok(data) => {
                let mut report = ImportReport::default();
                core.mutate(|d| {
                    for f in data.folders {
                        if !d.folders.iter().any(|x| x.id == f.id) {
                            d.folders.push(f);
                        }
                    }
                    for i in data.identities {
                        if !d.identities.iter().any(|x| x.id == i.id) {
                            d.identities.push(i);
                        }
                    }
                    for k in data.keys {
                        if !d.keys.iter().any(|x| x.id == k.id || x.fingerprint == k.fingerprint) {
                            if let Some(m) = data.key_material.get(&k.id) {
                                d.key_material.insert(k.id.clone(), m.clone());
                            }
                            d.keys.push(k);
                            report.keys_added += 1;
                        }
                    }
                    for h in data.hosts {
                        if !d.hosts.iter().any(|x| x.id == h.id) {
                            d.hosts.push(h);
                            report.hosts_added += 1;
                        }
                    }
                    for s in data.snippets {
                        if !d.snippets.iter().any(|x| x.id == s.id) {
                            d.snippets.push(s);
                        }
                    }
                    for t in data.tunnels {
                        if !d.tunnels.iter().any(|x| x.id == t.id) {
                            d.tunnels.push(t);
                        }
                    }
                    for k in data.known_hosts {
                        if !d.known_hosts.iter().any(|x| x.host == k.host && x.port == k.port && x.fingerprint == k.fingerprint) {
                            d.known_hosts.push(k);
                            report.known_hosts_added += 1;
                        }
                    }
                    for (k, v) in data.secrets {
                        d.secrets.entry(k).or_insert(v);
                    }
                    Ok(())
                })?;
                return Ok(report);
            }
            Err(Error::WrongPassword) => error = Some("Wrong password"),
            Err(e) => return Err(e),
        }
    }
    Err(Error::WrongPassword)
}

pub fn emit_library(core: &Core) {
    core.emit(Event::LibraryChanged);
}

// ------------------------------------------------------------------ open with a local app

/// Downloads a remote file into a private folder and uploads it back whenever the local
/// copy is saved. Stops (and warns) if the server copy changed in the meantime.
pub async fn edit_locally(core: &Arc<Core>, host_id: &str, path: &str) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let name = crate::sanitize::file_name_remote(path).to_string();
    if !crate::sanitize::is_safe_component(&name) {
        return Err(Error::UnsafePath(name));
    }
    let (_, s) = crate::sftp::session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await?;
    if meta.file_type().is_dir() {
        return Err(invalid("Folders can't be opened in another app"));
    }
    if meta.size.unwrap_or(0) > 200 * 1024 * 1024 {
        return Err(invalid("The file is larger than 200 MB; download it instead"));
    }
    let dir = core.paths.private_tmp().join("open").join(&new_id()[..8]);
    std::fs::create_dir_all(&dir)?;
    crate::paths::restrict_dir(&dir)?;
    let local = dir.join(&name);
    let mut f = s.open(path.to_string()).await?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).await?;
    crate::paths::write_private(&local, &buf)?;
    let mut remote_mtime = meta.mtime.unwrap_or(0);
    let mut local_mtime = std::fs::metadata(&local)?.modified()?;
    let (core2, host, rpath, lpath) = (core.clone(), host_id.to_string(), path.to_string(), local.clone());
    tokio::spawn(async move {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(4 * 3600) {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let Ok(m) = std::fs::metadata(&lpath).and_then(|m| m.modified()) else { break };
            if m == local_mtime {
                continue;
            }
            tokio::time::sleep(Duration::from_millis(400)).await; // let the editor finish writing
            local_mtime = std::fs::metadata(&lpath).and_then(|m| m.modified()).unwrap_or(m);
            let Ok(data) = std::fs::read(&lpath) else { continue };
            let res = async {
                let (_, s) = crate::sftp::session(&core2, &host).await?;
                let cur = s.metadata(rpath.clone()).await?.mtime.unwrap_or(0);
                if cur != remote_mtime {
                    return Err(Error::Conflict);
                }
                let dir = parent_remote(&rpath);
                let tmp = join_remote(&dir, &format!(".{}.wm-{}", crate::sanitize::file_name_remote(&rpath), &new_id()[..8]));
                let mode = s.metadata(rpath.clone()).await.ok().and_then(|m| m.permissions).map(|p| p & 0o7777);
                crate::sftp::write_file(&s, &tmp, &data, mode).await?;
                crate::sftp::replace(&s, &tmp, &rpath).await?;
                Ok::<u32, Error>(s.metadata(rpath.clone()).await?.mtime.unwrap_or(0))
            }
            .await;
            match res {
                Ok(new_m) => {
                    remote_mtime = new_m;
                    core2.emit(Event::Notify { title: "Saved to the server".into(), body: rpath.clone(), kind: "success".into() });
                }
                Err(Error::Conflict) => {
                    core2.emit(Event::Notify {
                        title: "Not uploaded: the server copy changed".into(),
                        body: format!("{rpath} was modified on the server. Your local copy is kept at {}", lpath.display()),
                        kind: "warning".into(),
                    });
                    break;
                }
                Err(e) => core2.emit(Event::Notify { title: "Upload failed".into(), body: format!("{rpath}: {e}"), kind: "error".into() }),
            }
        }
    });
    Ok(local.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_rendering() {
        let mut v = BTreeMap::new();
        v.insert("service".to_string(), "api".to_string());
        assert_eq!(render_snippet("systemctl restart {{service}} && echo {{ service }}", &v).unwrap(), "systemctl restart api && echo api");
        assert!(render_snippet("echo {{missing}}", &v).is_err());
        assert!(render_snippet("echo {{open", &v).is_err());
        assert_eq!(snippet_placeholders("a {{x}} b {{ y }} {{x}}"), vec!["x".to_string(), "y".to_string()]);
    }

    #[test]
    fn unit_names() {
        assert!(valid_unit("nginx.service"));
        assert!(valid_unit("getty@tty1.service"));
        assert!(!valid_unit("nginx; rm -rf /"));
        assert!(!valid_unit(""));
    }

    #[test]
    fn local_copy_and_create() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        std::fs::create_dir(&a).unwrap();
        std::fs::write(a.join("x.txt"), "x").unwrap();
        let out = d.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let src = vec![a.display().to_string()];
        assert_eq!(local_copy(&src, &out.display().to_string()).unwrap(), 1);
        assert_eq!(local_copy(&src, &out.display().to_string()).unwrap(), 1);
        assert!(out.join("a/x.txt").exists() && out.join("a (2)/x.txt").exists());
        assert!(local_copy(&src, &a.display().to_string()).is_err(), "no copying into itself");
        let f = d.path().join("new.txt").display().to_string();
        local_create_file(&f).unwrap();
        assert!(local_create_file(&f).is_err());
        local_trash(std::slice::from_ref(&f), true).unwrap();
        assert!(!Path::new(&f).exists());
    }

    #[test]
    fn local_listing_works() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("b.txt"), "x").unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        let l = local_list(&d.path().display().to_string()).unwrap();
        assert_eq!(l.entries[0].name, "a");
        assert_eq!(l.entries[0].kind, "dir");
        assert_eq!(l.entries[1].name, "b.txt");
    }
}
