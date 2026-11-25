//! IPC commands. Thin wrappers: validation and logic live in wm-core.
//! Every command touches the idle timer used by auto-lock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tauri::State;
use tauri::ipc::{Channel, InvokeResponseBody};
use wm_core::Core;
use wm_core::error::{Error, Result};
use wm_core::model::*;
use wm_core::prompts::{AuthAnswer, HostKeyDecision};
use wm_core::{ops, sftp, terminal};
use zeroize::Zeroizing;

pub struct App {
    pub core: Arc<Core>,
    pub agents_prev: Mutex<std::collections::HashMap<String, wm_core::events::AgentSession>>,
    /// Where profiles are listed; the open profile's own files are in `core.paths`.
    pub base: wm_core::paths::Paths,
    pub profile_id: String,
}

impl App {
    fn core(&self) -> &Arc<Core> {
        self.core.touch();
        &self.core
    }
}

type S<'a> = State<'a, App>;

// ------------------------------------------------------------------ app & vault

#[tauri::command]
pub fn app_state(s: S<'_>) -> AppState {
    s.core.app_state()
}

#[tauri::command]
pub async fn vault_create(s: S<'_>, password: String) -> Result<()> {
    let core = s.core.clone();
    let pw = Zeroizing::new(password);
    tokio::task::spawn_blocking(move || core.vault_create(&pw)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub async fn vault_unlock(s: S<'_>, password: String) -> Result<()> {
    let core = s.core.clone();
    let pw = Zeroizing::new(password);
    tokio::task::spawn_blocking(move || core.vault_unlock(&pw)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub fn vault_lock(s: S<'_>) {
    s.core.vault_lock();
}

// ------------------------------------------------------------------ recovery & profiles

/// Returns the new recovery key, once. The master password is checked first.
#[tauri::command]
pub async fn vault_recovery_create(s: S<'_>, password: String) -> Result<String> {
    let core = s.core().clone();
    let pw = Zeroizing::new(password);
    let key = tokio::task::spawn_blocking(move || core.vault_recovery_create(&pw)).await.map_err(|e| Error::Other(e.to_string()))??;
    Ok(key.to_string())
}

#[tauri::command]
pub async fn vault_recovery_remove(s: S<'_>, password: String) -> Result<()> {
    let core = s.core().clone();
    let pw = Zeroizing::new(password);
    tokio::task::spawn_blocking(move || core.vault_recovery_remove(&pw)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub async fn vault_recover(s: S<'_>, recovery_key: String, new_password: String) -> Result<()> {
    let core = s.core.clone();
    let (k, n) = (Zeroizing::new(recovery_key), Zeroizing::new(new_password));
    tokio::task::spawn_blocking(move || core.vault_recover(&k, &n)).await.map_err(|e| Error::Other(e.to_string()))?
}

/// Forgot the password and has no recovery key: the locked vault moves, untouched, into a
/// new profile named after this one, and this profile starts empty. Sessions end first.
#[tauri::command]
pub async fn vault_start_over(s: S<'_>) -> Result<wm_core::profiles::ProfileInfo> {
    if s.core.is_unlocked() {
        return Err(Error::Invalid("Lock Watermelon before starting over".into()));
    }
    s.core.close_everything().await;
    let archived = wm_core::profiles::archive_vault(&s.base, &s.profile_id, &local_date())?;
    // run the whole setup again, recovery key step included
    s.core.update_settings(|st| st.onboarded = false)?;
    Ok(archived)
}

#[tauri::command]
pub fn profiles_list(s: S<'_>) -> Vec<wm_core::profiles::ProfileInfo> {
    wm_core::profiles::list(&s.base)
}

#[tauri::command]
pub fn profile_create(s: S<'_>, name: String) -> Result<wm_core::profiles::ProfileInfo> {
    wm_core::profiles::create(&s.base, &name)
}

#[tauri::command]
pub fn profile_rename(s: S<'_>, id: String, name: String) -> Result<wm_core::profiles::ProfileInfo> {
    wm_core::profiles::rename(&s.base, &id, &name)
}

/// Moves the profile's folders to the trash, then takes it off the list. If the trash
/// isn't available nothing changes.
#[tauri::command]
pub fn profile_remove(s: S<'_>, id: String) -> Result<()> {
    let p = wm_core::profiles::list(&s.base).into_iter().find(|p| p.id == id).ok_or_else(|| Error::NotFound("Profile".into()))?;
    if p.active || id == s.profile_id || id == wm_core::profiles::DEFAULT_ID {
        return Err(Error::Invalid("This profile can't be removed while it is open".into()));
    }
    let dirs = wm_core::profiles::paths_for(&s.base, &id)?;
    let folders: Vec<String> = [dirs.data_dir, dirs.config_dir].into_iter().filter(|d| d.exists()).map(|d| d.display().to_string()).collect();
    if !folders.is_empty() {
        ops::local_trash(&folders, false)?;
    }
    wm_core::profiles::remove(&s.base, &id).map(|_| ())
}

/// Opens another profile. Watermelon restarts into it, so nothing from this vault stays
/// in memory next to the other one.
#[tauri::command]
pub async fn profile_switch(app: tauri::AppHandle, s: S<'_>, id: String) -> Result<()> {
    if id == s.profile_id {
        return Ok(());
    }
    wm_core::profiles::set_active(&s.base, &id)?;
    s.core.close_everything().await;
    app.restart();
}

/// Today in the local time zone, "YYYY-MM-DD".
fn local_date() -> String {
    #[cfg(unix)]
    {
        // SAFETY: localtime_r writes only into `tm`, which we own.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let t = unsafe { libc::time(std::ptr::null_mut()) };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday);
        }
    }
    // UTC from the Unix day count (civil-from-days)
    let days = wm_core::model::now_ms().div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[tauri::command]
pub async fn vault_change_password(s: S<'_>, old: String, new: String) -> Result<()> {
    let core = s.core().clone();
    let (o, n) = (Zeroizing::new(old), Zeroizing::new(new));
    tokio::task::spawn_blocking(move || core.vault_change_password(&o, &n)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub fn activity(s: S<'_>) {
    s.core.touch();
}

#[tauri::command]
pub fn settings_get(s: S<'_>) -> Settings {
    s.core.settings()
}

#[tauri::command]
pub fn settings_set(s: S<'_>, settings: Settings) -> Result<Settings> {
    s.core().set_settings(settings)
}

// ------------------------------------------------------------------ library

#[tauri::command]
pub fn library_get(s: S<'_>) -> Result<Library> {
    s.core().library()
}

#[tauri::command]
pub fn host_save(s: S<'_>, host: Host) -> Result<Host> {
    s.core().host_save(host)
}

#[tauri::command]
pub async fn host_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    core.ssh.close(&core, &id).await;
    core.host_delete(&id)
}

#[tauri::command]
pub fn host_duplicate(s: S<'_>, id: String) -> Result<Host> {
    s.core().host_duplicate(&id)
}

#[tauri::command]
pub fn folder_save(s: S<'_>, folder: Folder) -> Result<Folder> {
    s.core().folder_save(folder)
}

#[tauri::command]
pub fn folder_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().folder_delete(&id)
}

#[tauri::command]
pub fn identity_save(s: S<'_>, identity: Identity) -> Result<Identity> {
    s.core().identity_save(identity)
}

#[tauri::command]
pub fn identity_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().identity_delete(&id)
}

#[tauri::command]
pub fn password_forget(s: S<'_>, owner: String) -> Result<()> {
    if !(owner.starts_with("host:") || owner.starts_with("identity:")) {
        return Err(Error::Invalid("bad owner".into()));
    }
    s.core().forget_password(&owner)
}

#[tauri::command]
pub fn snippets_list(s: S<'_>) -> Result<Vec<Snippet>> {
    s.core().snippets()
}

#[tauri::command]
pub fn snippet_save(s: S<'_>, snippet: Snippet) -> Result<Snippet> {
    s.core().snippet_save(snippet)
}

#[tauri::command]
pub fn snippet_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().snippet_delete(&id)
}

#[tauri::command]
pub async fn snippet_run(s: S<'_>, command: String, vars: BTreeMap<String, String>, host_ids: Vec<String>, confirmed: bool) -> Result<Vec<ops::RunResult>> {
    let core = s.core().clone();
    ops::run_on_hosts(&core, &command, &vars, &host_ids, confirmed).await
}

#[tauri::command]
pub fn workspaces_list(s: S<'_>) -> Result<Vec<Workspace>> {
    s.core().workspaces()
}

#[tauri::command]
pub fn workspace_save(s: S<'_>, workspace: Workspace) -> Result<Workspace> {
    s.core().workspace_save(workspace)
}

#[tauri::command]
pub fn workspace_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().workspace_delete(&id)
}

#[tauri::command]
pub fn known_hosts_list(s: S<'_>) -> Result<Vec<KnownHost>> {
    s.core().known_hosts()
}

#[tauri::command]
pub fn known_host_delete(s: S<'_>, host: String, port: u16) -> Result<()> {
    s.core().known_host_delete(&host, port)
}

#[tauri::command]
pub fn history_get(s: S<'_>, host_id: String) -> Result<Vec<String>> {
    s.core().history(&host_id)
}

#[tauri::command]
pub fn history_add(s: S<'_>, host_id: String, line: String) -> Result<()> {
    s.core().history_add(&host_id, &line)
}

// ------------------------------------------------------------------ keys

#[tauri::command]
pub fn keys_list(s: S<'_>) -> Result<Vec<KeyInfo>> {
    s.core().keys()
}

#[tauri::command]
pub async fn key_generate(s: S<'_>, name: String, algorithm: String, comment: String, protect: bool) -> Result<KeyRecord> {
    let core = s.core().clone();
    ops::key_generate(&core, &name, &algorithm, &comment, protect).await
}

#[tauri::command]
pub async fn key_import(s: S<'_>, path: String, name: Option<String>) -> Result<KeyRecord> {
    let core = s.core().clone();
    ops::key_import_file(&core, &path, name).await
}

#[tauri::command]
pub fn key_rename(s: S<'_>, id: String, name: String) -> Result<()> {
    s.core().key_rename(&id, &name)
}

#[tauri::command]
pub fn key_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().key_delete(&id)
}

#[tauri::command]
pub async fn key_change_passphrase(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    ops::key_change_passphrase(&core, &id).await
}

#[tauri::command]
pub fn key_public(s: S<'_>, id: String) -> Result<String> {
    ops::key_public(s.core(), &id)
}

#[tauri::command]
pub fn key_export(s: S<'_>, id: String, path: String, format: String) -> Result<()> {
    ops::key_export(s.core(), &id, &path, &format)
}

#[tauri::command]
pub async fn key_install(s: S<'_>, key_id: String, host_id: String) -> Result<String> {
    let core = s.core().clone();
    ops::key_install(&core, &key_id, &host_id).await
}

#[tauri::command]
pub async fn key_uninstall(s: S<'_>, key_id: String, host_id: String) -> Result<()> {
    let core = s.core().clone();
    ops::key_uninstall(&core, &key_id, &host_id).await
}

#[tauri::command]
pub async fn key_rotate(s: S<'_>, id: String, algorithm: String, protect: bool) -> Result<ops::RotateReport> {
    let core = s.core().clone();
    ops::key_rotate(&core, &id, &algorithm, protect).await
}

#[tauri::command]
pub async fn keys_scan(s: S<'_>) -> Result<Vec<wm_core::keys::FoundKey>> {
    s.core.touch();
    tokio::task::spawn_blocking(|| {
        let roots = wm_core::keys::default_scan_roots();
        wm_core::keys::scan_disk(&roots, 4, std::time::Duration::from_secs(8))
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))
}

#[tauri::command]
pub async fn agent_identities() -> Vec<BTreeMap<String, String>> {
    ops::agent_identities().await
}

// ------------------------------------------------------------------ connections

#[tauri::command]
pub async fn connection_connect(s: S<'_>, host_id: String) -> Result<ConnectionDetails> {
    let core = s.core().clone();
    let c = core.ssh.get(&core, &host_id).await?;
    let d = c.details.lock().unwrap().clone();
    Ok(d)
}

#[tauri::command]
pub async fn connection_close(s: S<'_>, host_id: String) -> Result<()> {
    let core = s.core().clone();
    core.ssh.close(&core, &host_id).await;
    Ok(())
}

#[tauri::command]
pub async fn connections_list(s: S<'_>) -> Result<Vec<ConnectionDetails>> {
    Ok(s.core.ssh.connected().await)
}

#[tauri::command]
pub async fn connection_test(s: S<'_>, host: Host) -> Result<ConnectionDetails> {
    let core = s.core().clone();
    ops::connection_test(&core, host).await
}

#[tauri::command]
pub fn prompt_host_key_respond(s: S<'_>, prompt_id: String, decision: HostKeyDecision) -> Result<()> {
    s.core.prompts.respond_host_key(&prompt_id, decision)
}

#[tauri::command]
pub fn prompt_choice_respond(s: S<'_>, prompt_id: String, choice: String) -> Result<()> {
    s.core.prompts.respond_choice(&prompt_id, &choice)
}

/// Only the dedicated prompt window may call these two (see capabilities).
#[tauri::command]
pub fn auth_prompt_get(s: S<'_>, prompt_id: String) -> Result<wm_core::prompts::AuthPrompt> {
    s.core.prompts.auth_prompt(&prompt_id).ok_or_else(|| Error::NotFound("prompt".into()))
}

#[tauri::command]
pub fn auth_prompt_respond(s: S<'_>, prompt_id: String, answers: Option<Vec<String>>, remember: bool) -> Result<()> {
    let answer = answers.map(|a| AuthAnswer { answers: a.into_iter().map(Zeroizing::new).collect(), remember });
    s.core.prompts.respond_auth(&prompt_id, answer)
}

// ------------------------------------------------------------------ terminals

fn sink(ch: Channel<InvokeResponseBody>) -> terminal::Output {
    Arc::new(move |bytes: Vec<u8>| {
        let _ = ch.send(InvokeResponseBody::Raw(bytes));
    })
}

#[tauri::command]
pub async fn terminal_open(s: S<'_>, host_id: String, cols: u32, rows: u32, on_data: Channel<InvokeResponseBody>) -> Result<String> {
    let core = s.core().clone();
    terminal::open_remote(&core, &host_id, cols, rows, sink(on_data)).await
}

#[tauri::command]
pub fn terminal_open_local(
    s: S<'_>,
    cols: u32,
    rows: u32,
    shell: Option<String>,
    cwd: Option<String>,
    command: Option<String>,
    on_data: Channel<InvokeResponseBody>,
) -> Result<String> {
    let core = s.core().clone();
    terminal::open_local(&core, cols, rows, shell, cwd, command, sink(on_data))
}

#[tauri::command]
pub fn terminal_write(s: S<'_>, id: String, data: String) -> Result<()> {
    s.core().terminals.write(&id, data.into_bytes())
}

/// Pasted text goes through the core: control characters are stripped so the paste
/// can't escape bracketed paste mode.
#[tauri::command]
pub fn terminal_paste(s: S<'_>, id: String, text: String, bracketed: bool) -> Result<()> {
    let clean = wm_core::sanitize::sanitize_paste(&text);
    let data = if bracketed { format!("\x1b[200~{clean}\x1b[201~") } else { clean.replace("\r\n", "\r").replace('\n', "\r") };
    s.core().terminals.write(&id, data.into_bytes())
}

#[tauri::command]
pub fn terminal_resize(s: S<'_>, id: String, cols: u32, rows: u32) -> Result<()> {
    s.core.terminals.resize(&id, cols, rows)
}

#[tauri::command]
pub fn terminal_close(s: S<'_>, id: String) {
    s.core.terminals.close(&id);
}

#[tauri::command]
pub fn terminals_list(s: S<'_>) -> Vec<terminal::SessionInfo> {
    s.core.terminals.list()
}

#[tauri::command]
pub fn shells_list() -> Vec<String> {
    terminal::available_shells()
}

// ------------------------------------------------------------------ sftp

#[tauri::command]
pub async fn sftp_home(s: S<'_>, host_id: String) -> Result<String> {
    let core = s.core().clone();
    sftp::home(&core, &host_id).await
}

#[tauri::command]
pub async fn sftp_list(s: S<'_>, host_id: String, path: String) -> Result<DirListing> {
    let core = s.core().clone();
    sftp::list(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_stat(s: S<'_>, host_id: String, path: String) -> Result<FileEntry> {
    let core = s.core().clone();
    sftp::stat(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_mkdir(s: S<'_>, host_id: String, path: String) -> Result<()> {
    let core = s.core().clone();
    sftp::mkdir(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_create_file(s: S<'_>, host_id: String, path: String) -> Result<()> {
    let core = s.core().clone();
    sftp::create_file(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_rename(s: S<'_>, host_id: String, from: String, to: String) -> Result<()> {
    let core = s.core().clone();
    sftp::rename(&core, &host_id, &from, &to).await
}

#[tauri::command]
pub async fn sftp_delete(s: S<'_>, host_id: String, paths: Vec<String>) -> Result<()> {
    let core = s.core().clone();
    sftp::delete(&core, &host_id, &paths).await
}

#[tauri::command]
pub async fn sftp_chmod(s: S<'_>, host_id: String, paths: Vec<String>, mode: u32, recursive: bool) -> Result<()> {
    let core = s.core().clone();
    sftp::chmod(&core, &host_id, &paths, mode, recursive).await
}

#[tauri::command]
pub async fn sftp_symlink(s: S<'_>, host_id: String, target: String, link: String) -> Result<()> {
    let core = s.core().clone();
    sftp::symlink(&core, &host_id, &target, &link).await
}

#[tauri::command]
pub async fn sftp_read_text(s: S<'_>, host_id: String, path: String, max_bytes: Option<u64>) -> Result<sftp::TextFile> {
    let core = s.core().clone();
    sftp::read_text(&core, &host_id, &path, max_bytes.unwrap_or(5 * 1024 * 1024).min(50 * 1024 * 1024)).await
}

#[tauri::command]
pub async fn sftp_read_base64(s: S<'_>, host_id: String, path: String) -> Result<String> {
    let core = s.core().clone();
    sftp::read_base64(&core, &host_id, &path, 15 * 1024 * 1024).await
}

#[tauri::command]
pub async fn sftp_write_text(s: S<'_>, host_id: String, path: String, content: String, expected_mtime: Option<u64>, sudo: bool) -> Result<u64> {
    let core = s.core().clone();
    sftp::write_text(&core, &host_id, &path, &content, expected_mtime, sudo).await
}

#[tauri::command]
pub async fn sftp_checksum(s: S<'_>, host_id: String, path: String) -> Result<String> {
    let core = s.core().clone();
    sftp::checksum(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_compress(s: S<'_>, host_id: String, paths: Vec<String>, archive: String) -> Result<String> {
    let core = s.core().clone();
    ops::compress(&core, &host_id, &paths, &archive).await
}

#[tauri::command]
pub async fn sftp_extract(s: S<'_>, host_id: String, path: String) -> Result<()> {
    let core = s.core().clone();
    ops::extract(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_du(s: S<'_>, host_id: String, path: String) -> Result<u64> {
    let core = s.core().clone();
    ops::disk_usage(&core, &host_id, &path).await
}

#[tauri::command]
pub async fn sftp_search(s: S<'_>, host_id: String, dir: String, pattern: String) -> Result<Vec<String>> {
    let core = s.core().clone();
    ops::search(&core, &host_id, &dir, &pattern).await
}

#[tauri::command]
pub async fn sftp_open_local(app: tauri::AppHandle, s: S<'_>, host_id: String, path: String) -> Result<String> {
    use tauri_plugin_opener::OpenerExt;
    let core = s.core().clone();
    let local = ops::edit_locally(&core, &host_id, &path).await?;
    app.opener().open_path(local.clone(), None::<&str>).map_err(|e| Error::Other(format!("no app could open it: {e}")))?;
    Ok(local)
}

#[tauri::command]
pub fn local_home() -> String {
    ops::local_home()
}

#[tauri::command]
pub fn local_list(path: String) -> Result<DirListing> {
    ops::local_list(&path)
}

#[tauri::command]
pub fn local_mkdir(path: String) -> Result<()> {
    ops::local_mkdir(&path)
}

#[tauri::command]
pub fn local_rename(from: String, to: String) -> Result<()> {
    ops::local_rename(&from, &to)
}

#[tauri::command]
pub fn local_trash(paths: Vec<String>, permanent: Option<bool>) -> Result<bool> {
    ops::local_trash(&paths, permanent.unwrap_or(false))
}

#[tauri::command]
pub fn local_create_file(path: String) -> Result<()> {
    ops::local_create_file(&path)
}

#[tauri::command]
pub fn local_copy(sources: Vec<String>, dest_dir: String) -> Result<usize> {
    ops::local_copy(&sources, &dest_dir)
}

/// Development smoke test hook. Inert unless WATERMELON_SMOKE=1 is set in the
/// environment; then it prints `line` and returns the smoke test's settings.
#[tauri::command]
pub fn dev_smoke(line: Option<String>) -> Option<BTreeMap<String, String>> {
    if std::env::var("WATERMELON_SMOKE").as_deref() != Ok("1") {
        return None;
    }
    if let Some(l) = line {
        eprintln!("[smoke] {l}");
    }
    let mut cfg = BTreeMap::new();
    for (k, env) in [("key", "WATERMELON_SMOKE_KEY"), ("port", "WATERMELON_SMOKE_PORT"), ("user", "USER")] {
        cfg.insert(k.to_string(), std::env::var(env).unwrap_or_default());
    }
    Some(cfg)
}

// ------------------------------------------------------------------ transfers

/// Async so it runs inside the Tokio runtime (it spawns the transfer tasks).
#[tauri::command]
pub async fn transfer_start(s: S<'_>, request: wm_core::transfers::TransferRequest) -> Result<Vec<String>> {
    let core = s.core().clone();
    core.transfers.start(&core, request)
}

#[tauri::command]
pub fn transfers_list(s: S<'_>) -> Vec<wm_core::events::TransferInfo> {
    s.core.transfers.list()
}

#[tauri::command]
pub fn transfer_pause(s: S<'_>, id: String) -> Result<()> {
    let core = s.core();
    core.transfers.pause(core, &id)
}

#[tauri::command]
pub fn transfer_resume(s: S<'_>, id: String) -> Result<()> {
    let core = s.core();
    core.transfers.resume(core, &id)
}

#[tauri::command]
pub fn transfer_cancel(s: S<'_>, id: String) -> Result<()> {
    let core = s.core();
    core.transfers.cancel(core, &id)
}

#[tauri::command]
pub async fn transfer_retry(s: S<'_>, id: String) -> Result<String> {
    let core = s.core().clone();
    core.transfers.retry(&core, &id)
}

#[tauri::command]
pub fn transfers_clear(s: S<'_>) {
    s.core.transfers.clear_finished();
}

#[tauri::command]
pub fn transfers_pause_all(s: S<'_>) {
    let core = s.core();
    core.transfers.pause_all(core);
}

// ------------------------------------------------------------------ tunnels

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelsView {
    tunnels: Vec<Tunnel>,
    statuses: Vec<wm_core::events::TunnelStatus>,
}

#[tauri::command]
pub fn tunnels_list(s: S<'_>) -> Result<TunnelsView> {
    let core = s.core();
    Ok(TunnelsView { tunnels: core.tunnels_list()?, statuses: core.tunnels.statuses() })
}

#[tauri::command]
pub fn tunnel_save(s: S<'_>, tunnel: Tunnel) -> Result<Tunnel> {
    s.core().tunnel_save(tunnel)
}

#[tauri::command]
pub fn tunnel_delete(s: S<'_>, id: String) -> Result<()> {
    s.core().tunnel_delete(&id)
}

#[tauri::command]
pub async fn tunnel_start(s: S<'_>, id: String, allow_public: bool) -> Result<wm_core::events::TunnelStatus> {
    let core = s.core().clone();
    core.tunnels.start(&core, &id, allow_public).await
}

#[tauri::command]
pub fn tunnel_stop(s: S<'_>, id: String) {
    s.core().tunnels.stop(&id);
}

// ------------------------------------------------------------------ stats

#[tauri::command]
pub async fn server_stats(s: S<'_>, host_id: String) -> Result<wm_core::stats::ServerStats> {
    let core = s.core.clone();
    ops::server_stats(&core, &host_id).await
}

#[tauri::command]
pub async fn service_action(s: S<'_>, host_id: String, name: String, action: String) -> Result<String> {
    let core = s.core().clone();
    ops::service_action(&core, &host_id, &name, &action).await
}

#[tauri::command]
pub async fn service_logs(s: S<'_>, host_id: String, name: String) -> Result<String> {
    let core = s.core().clone();
    ops::service_logs(&core, &host_id, &name, 200).await
}

// ------------------------------------------------------------------ agents

#[tauri::command]
pub fn agents_list(s: S<'_>) -> Vec<wm_core::events::AgentSession> {
    let mut prev = s.agents_prev.lock().unwrap();
    ops::agents_tick(&s.core, &mut prev)
}

#[tauri::command]
pub fn agent_attach_image(s: S<'_>, data: String, ext: String) -> Result<String> {
    ops::attach_image(s.core(), &data, &ext)
}

#[tauri::command]
pub fn project_remember(s: S<'_>, path: String, name: Option<String>, pinned: Option<bool>) -> Result<()> {
    ops::remember_project(s.core(), &path, name, pinned)
}

#[tauri::command]
pub fn project_forget(s: S<'_>, path: String) -> Result<()> {
    ops::forget_project(s.core(), &path)
}

// ------------------------------------------------------------------ sync

#[tauri::command]
pub fn sync_status(s: S<'_>) -> Result<ops::SyncStatus> {
    ops::sync_status(s.core())
}

#[tauri::command]
pub fn sync_configure(s: S<'_>, enabled: bool, folder: Option<String>, what: Option<SyncWhat>) -> Result<ops::SyncStatus> {
    ops::sync_configure(s.core(), enabled, folder, what)
}

#[tauri::command]
pub async fn sync_now(s: S<'_>) -> Result<wm_core::sync::MergeReport> {
    let core = s.core().clone();
    tokio::task::spawn_blocking(move || ops::sync_now(&core)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub fn sync_pairing(s: S<'_>) -> Result<ops::Pairing> {
    ops::sync_pairing(s.core())
}

#[tauri::command]
pub async fn sync_join(s: S<'_>, code: String, folder: String) -> Result<wm_core::sync::MergeReport> {
    let core = s.core().clone();
    tokio::task::spawn_blocking(move || ops::sync_join(&core, &code, &folder)).await.map_err(|e| Error::Other(e.to_string()))?
}

#[tauri::command]
pub fn device_revoke(s: S<'_>, id: String) -> Result<()> {
    ops::device_revoke(s.core(), &id)
}

#[tauri::command]
pub fn device_rename(s: S<'_>, name: String) -> Result<()> {
    ops::device_rename(s.core(), &name)
}

// ------------------------------------------------------------------ import / export

#[tauri::command]
pub async fn import_scan(s: S<'_>) -> Result<wm_core::import::ImportScan> {
    s.core.touch();
    tokio::task::spawn_blocking(wm_core::import::scan).await.map_err(|e| Error::Other(e.to_string()))
}

#[tauri::command]
pub async fn import_apply(s: S<'_>, selection: ops::ImportSelection) -> Result<ops::ImportReport> {
    let core = s.core().clone();
    ops::import_apply(&core, selection).await
}

#[tauri::command]
pub fn hosts_import_file(s: S<'_>, path: String) -> Result<usize> {
    ops::import_hosts_file(s.core(), &path)
}

#[tauri::command]
pub fn hosts_export_file(s: S<'_>, path: String) -> Result<usize> {
    ops::export_hosts_file(s.core(), &path)
}

#[tauri::command]
pub async fn backup_export(s: S<'_>, path: String) -> Result<()> {
    let core = s.core().clone();
    ops::backup_export(&core, &path).await
}

#[tauri::command]
pub async fn backup_import(s: S<'_>, path: String) -> Result<ops::ImportReport> {
    let core = s.core().clone();
    ops::backup_import(&core, &path).await
}

#[tauri::command]
pub fn onboarding_done(s: S<'_>) -> Result<()> {
    s.core().update_settings(|st| st.onboarded = true)
}
