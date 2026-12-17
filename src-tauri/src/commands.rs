//! IPC commands. Thin wrappers: validation and logic live in wm-core.
//! Only real user activity resets the idle timer used by auto-lock: the UI's activity
//! ping (keys and clicks) and terminal input. Commands the UI calls by itself (lists,
//! reloads, polling) must not, or auto-lock would never come.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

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
    pub agents_prev: Arc<Mutex<std::collections::HashMap<String, wm_core::events::AgentSession>>>,
    /// Where profiles are listed; the open profile's own files are in `core.paths`.
    pub base: wm_core::paths::Paths,
    pub profile_id: String,
}

impl App {
    /// The core, for commands. It does not count as activity (see the module docs).
    fn core(&self) -> &Arc<Core> {
        &self.core
    }
}

type S<'a> = State<'a, App>;

/// Runs file, process and crypto work (every vault or settings save) on the blocking
/// pool: plain commands would otherwise run on the UI's main thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Other(e.to_string()))?
}

// ------------------------------------------------------------------ app & vault

#[tauri::command]
pub fn app_state(s: S<'_>) -> AppState {
    s.core.app_state()
}

// The vault commands take no secrets and return none: the master password, a new one and
// the recovery key are typed (or shown) in the secure prompt window, opened by the core
// (wm_core::vault_flows). Each resolves when that conversation ends; Cancelled when the
// user closes it.

/// The open profile's name, shown in the prompt window.
fn profile_name(s: &App) -> Option<String> {
    wm_core::profiles::list(&s.base).into_iter().find(|p| p.id == s.profile_id).map(|p| p.name)
}

#[tauri::command]
pub async fn vault_create(s: S<'_>) -> Result<()> {
    let profile = profile_name(&s);
    s.core.vault_create_prompt(profile).await
}

#[tauri::command]
pub async fn vault_unlock(s: S<'_>) -> Result<()> {
    let profile = profile_name(&s);
    s.core.vault_unlock_prompt(profile).await
}

#[tauri::command]
pub async fn vault_lock(s: S<'_>) -> Result<()> {
    let core = s.core.clone();
    blocking(move || {
        core.vault_lock();
        Ok(())
    })
    .await
}

// ------------------------------------------------------------------ recovery & profiles

/// Makes (or replaces) the recovery key and shows it once in the prompt window (after the
/// master password, except during setup). True when the user confirmed saving it.
#[tauri::command]
pub async fn vault_recovery_create(s: S<'_>) -> Result<bool> {
    s.core.vault_recovery_create_prompt().await
}

#[tauri::command]
pub async fn vault_recovery_remove(s: S<'_>) -> Result<()> {
    s.core.vault_recovery_remove_prompt().await
}

/// Forgot the password: recovery key and new password in the prompt window.
#[tauri::command]
pub async fn vault_recover(s: S<'_>) -> Result<()> {
    let profile = profile_name(&s);
    s.core.vault_recover_prompt(profile).await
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
pub async fn profile_create(s: S<'_>, name: String) -> Result<wm_core::profiles::ProfileInfo> {
    let base = s.base.clone();
    blocking(move || wm_core::profiles::create(&base, &name)).await
}

#[tauri::command]
pub async fn profile_rename(s: S<'_>, id: String, name: String) -> Result<wm_core::profiles::ProfileInfo> {
    let base = s.base.clone();
    blocking(move || wm_core::profiles::rename(&base, &id, &name)).await
}

/// Moves the profile's folders to the trash, then takes it off the list. If the trash
/// isn't available nothing changes.
#[tauri::command]
pub async fn profile_remove(s: S<'_>, id: String) -> Result<()> {
    let (base, open) = (s.base.clone(), s.profile_id.clone());
    blocking(move || {
        let p = wm_core::profiles::list(&base).into_iter().find(|p| p.id == id).ok_or_else(|| Error::NotFound("Profile".into()))?;
        if p.active || id == open || id == wm_core::profiles::DEFAULT_ID {
            return Err(Error::Invalid("This profile can't be removed while it is open".into()));
        }
        let dirs = wm_core::profiles::paths_for(&base, &id)?;
        let folders: Vec<String> = [dirs.data_dir, dirs.config_dir].into_iter().filter(|d| d.exists()).map(|d| d.display().to_string()).collect();
        if !folders.is_empty() {
            ops::local_trash(&folders, false)?;
        }
        wm_core::profiles::remove(&base, &id).map(|_| ())
    })
    .await
}

/// Opens another profile. Watermelon restarts into it, so nothing from this vault stays
/// in memory next to the other one. The restart goes through the event loop (this runs
/// off the main thread), which also releases the single-instance lock first.
#[tauri::command]
pub async fn profile_switch(app: tauri::AppHandle, s: S<'_>, id: String) -> Result<()> {
    if id == s.profile_id {
        return Ok(());
    }
    let base = s.base.clone();
    blocking(move || wm_core::profiles::set_active(&base, &id)).await?;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), s.core.close_everything()).await;
    #[cfg(all(debug_assertions, unix))]
    restart_in_place(&app);
    crate::updates::quitting_to_restart();
    app.request_restart();
    Ok(())
}

/// Debug builds only. A normal restart starts a new process and exits; under `tauri dev`
/// the dev command sees its app exit and stops, dev server included, so the new process
/// opens on a dead dev URL ("Connection reset by peer"). Here the process image is
/// replaced instead: same pid, so `tauri dev` and the dev server keep running. Plugins
/// release what they hold first (the single-instance name), and every other descriptor
/// (the profile lock) is close-on-exec. Release builds restart the normal way.
#[cfg(all(debug_assertions, unix))]
fn restart_in_place(app: &tauri::AppHandle) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    app.cleanup_before_exit();
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    // Only reached if exec failed: fall back to the normal restart.
    eprintln!("could not restart in place: {err}");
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
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime only writes into `t`, which we own.
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        if t.wYear != 0 {
            return format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay);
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
pub async fn vault_change_password(s: S<'_>) -> Result<()> {
    s.core.vault_change_password_prompt().await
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
pub async fn settings_set(s: S<'_>, settings: Settings) -> Result<Settings> {
    let core = s.core().clone();
    blocking(move || core.set_settings(settings)).await
}

// ------------------------------------------------------------------ library

#[tauri::command]
pub fn library_get(s: S<'_>) -> Result<Library> {
    s.core().library()
}

#[tauri::command]
pub async fn host_save(s: S<'_>, host: Host) -> Result<Host> {
    let core = s.core().clone();
    blocking(move || core.host_save(host)).await
}

/// Saves several hosts at once (one vault write, one change event).
#[tauri::command]
pub async fn hosts_save_many(s: S<'_>, hosts: Vec<Host>) -> Result<Vec<Host>> {
    let core = s.core().clone();
    blocking(move || core.hosts_save_many(hosts)).await
}

#[tauri::command]
pub async fn host_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    core.ssh.close(&core, &id).await;
    blocking(move || core.host_delete(&id)).await
}

/// Deletes hosts in one go; returns a token that `hosts_restore` accepts for two minutes.
#[tauri::command]
pub async fn hosts_delete_many(s: S<'_>, ids: Vec<String>) -> Result<String> {
    let core = s.core().clone();
    for id in &ids {
        core.ssh.close(&core, id).await;
    }
    blocking(move || core.hosts_delete_many(&ids)).await
}

/// Undoes `hosts_delete_many`; returns how many hosts came back.
#[tauri::command]
pub async fn hosts_restore(s: S<'_>, token: String) -> Result<u32> {
    let core = s.core().clone();
    blocking(move || core.hosts_restore(&token)).await
}

#[tauri::command]
pub async fn host_duplicate(s: S<'_>, id: String) -> Result<Host> {
    let core = s.core().clone();
    blocking(move || core.host_duplicate(&id)).await
}

#[tauri::command]
pub async fn folder_save(s: S<'_>, folder: Folder) -> Result<Folder> {
    let core = s.core().clone();
    blocking(move || core.folder_save(folder)).await
}

#[tauri::command]
pub async fn folder_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.folder_delete(&id)).await
}

#[tauri::command]
pub async fn identity_save(s: S<'_>, identity: Identity) -> Result<Identity> {
    let core = s.core().clone();
    blocking(move || core.identity_save(identity)).await
}

#[tauri::command]
pub async fn identity_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.identity_delete(&id)).await
}

#[tauri::command]
pub async fn password_forget(s: S<'_>, owner: String) -> Result<()> {
    if !(owner.starts_with("host:") || owner.starts_with("identity:")) {
        return Err(Error::Invalid("bad owner".into()));
    }
    let core = s.core().clone();
    blocking(move || core.forget_password(&owner)).await
}

#[tauri::command]
pub fn snippets_list(s: S<'_>) -> Result<Vec<Snippet>> {
    s.core().snippets()
}

#[tauri::command]
pub async fn snippet_save(s: S<'_>, snippet: Snippet) -> Result<Snippet> {
    let core = s.core().clone();
    blocking(move || core.snippet_save(snippet)).await
}

#[tauri::command]
pub async fn snippet_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.snippet_delete(&id)).await
}

/// Writes the snippets (all when `ids` is None) to a JSON file; returns how many.
#[tauri::command]
pub async fn snippets_export_file(s: S<'_>, path: String, ids: Option<Vec<String>>) -> Result<u32> {
    let core = s.core().clone();
    blocking(move || ops::snippets_export_file(&core, &path, ids)).await
}

/// Adds the snippets of a JSON file (skipping ones already here); returns how many.
#[tauri::command]
pub async fn snippets_import_file(s: S<'_>, path: String) -> Result<u32> {
    let core = s.core().clone();
    blocking(move || ops::snippets_import_file(&core, &path)).await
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
pub async fn workspace_save(s: S<'_>, workspace: Workspace) -> Result<Workspace> {
    let core = s.core().clone();
    blocking(move || core.workspace_save(workspace)).await
}

#[tauri::command]
pub async fn workspace_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.workspace_delete(&id)).await
}

#[tauri::command]
pub fn known_hosts_list(s: S<'_>) -> Result<Vec<KnownHost>> {
    s.core().known_hosts()
}

#[tauri::command]
pub async fn known_host_delete(s: S<'_>, host: String, port: u16) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.known_host_delete(&host, port)).await
}

#[tauri::command]
pub fn history_get(s: S<'_>, host_id: String) -> Result<Vec<String>> {
    s.core().history(&host_id)
}

/// Cheap: history is kept in memory and saved a moment later.
#[tauri::command]
pub async fn history_add(s: S<'_>, host_id: String, line: String) -> Result<()> {
    s.core().history_add(&host_id, &line)
}

#[tauri::command]
pub async fn history_clear(s: S<'_>, host_id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.history_clear(&host_id)).await
}

#[tauri::command]
pub async fn history_remove(s: S<'_>, host_id: String, line: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.history_remove(&host_id, &line)).await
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
pub async fn key_rename(s: S<'_>, id: String, name: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.key_rename(&id, &name)).await
}

#[tauri::command]
pub async fn key_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.key_delete(&id)).await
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
pub async fn key_export(s: S<'_>, id: String, path: String, format: String) -> Result<()> {
    let core = s.core().clone();
    // Private key material leaves the vault: the master password first, in the prompt
    // window, so a script in the main window can't do this on its own.
    if format != "public" {
        let name = core.read(|d| d.keys.iter().find(|k| k.id == id).map(|k| k.name.clone()))?.ok_or_else(|| Error::NotFound("Key".into()))?;
        core.confirm_master_password(wm_core::texts::Said::new("core.vault.reason.exportKey", &[("name", &name)], format!("Save the private key “{name}” to a file."))).await?;
    }
    blocking(move || ops::key_export(&core, &id, &path, &format)).await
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

// ------------------------------------------------------------------ prompts
//
// Secrets and trust decisions are answered in the prompt window opened for that prompt.
// capabilities/prompt.json grants these commands to "prompt-*" windows only, and each one
// also checks that the caller is the window of that very prompt id, so one prompt window
// can't read or answer another's prompt.

/// Refuses callers other than the window opened for `prompt_id`. Time spent in a prompt
/// window is the user's activity too, so it counts for auto-lock.
fn require_prompt_window(webview: &tauri::Webview, s: &App, prompt_id: &str) -> Result<()> {
    if webview.label() != crate::prompt_label(prompt_id) {
        return Err(Error::Invalid("This window can't answer that prompt".into()));
    }
    s.core.touch();
    Ok(())
}

/// What the prompt window shows (its secret too, for a shown secret).
#[tauri::command]
pub fn prompt_get(webview: tauri::Webview, s: S<'_>, prompt_id: String) -> Result<wm_core::prompts::PromptView> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    s.core.prompts.view(&prompt_id).ok_or_else(|| Error::NotFound("prompt".into()))
}

/// Answers an authentication, vault or text prompt (`answers: null` cancels it).
#[tauri::command]
pub fn auth_prompt_respond(webview: tauri::Webview, s: S<'_>, prompt_id: String, answers: Option<Vec<String>>, remember: bool) -> Result<()> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    let answer = answers.map(|a| AuthAnswer { answers: a.into_iter().map(Zeroizing::new).collect(), remember });
    s.core.prompts.respond_auth(&prompt_id, answer)
}

/// `confirm`: the host name as typed (Replace); `acknowledged`: "I compared the
/// fingerprint" (a new key type). The core enforces both.
#[tauri::command]
pub fn prompt_host_key_respond(
    webview: tauri::Webview,
    s: S<'_>,
    prompt_id: String,
    decision: HostKeyDecision,
    confirm: Option<String>,
    acknowledged: Option<bool>,
) -> Result<()> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    s.core.prompts.respond_host_key(&prompt_id, decision, confirm.as_deref(), acknowledged.unwrap_or(false))
}

/// The main window answers ordinary choices; a secure choice only its prompt window.
#[tauri::command]
pub fn prompt_choice_respond(webview: tauri::Webview, s: S<'_>, prompt_id: String, choice: String) -> Result<()> {
    if webview.label() == "main" {
        s.core.touch();
        return s.core.prompts.respond_choice_in(&prompt_id, &choice, false);
    }
    require_prompt_window(&webview, &s, &prompt_id)?;
    s.core.prompts.respond_choice_in(&prompt_id, &choice, true)
}

/// Closes a shown secret: `acknowledged` when the user pressed Done.
#[tauri::command]
pub fn prompt_secret_respond(webview: tauri::Webview, s: S<'_>, prompt_id: String, acknowledged: bool) -> Result<()> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    s.core.prompts.respond_secret(&prompt_id, acknowledged)
}

/// "Forgot your password?" in the unlock window: the unlock ends with the error kind
/// `forgotPassword`, and the lock screen offers the recovery key or starting over.
#[tauri::command]
pub fn prompt_forgot_password(webview: tauri::Webview, s: S<'_>, prompt_id: String) -> Result<()> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    s.core.prompts.forgot_password(&prompt_id)
}

/// Copies the shown secret with the native clipboard, marked as a password and cleared
/// after Settings → Security → "Clear copied passwords".
#[tauri::command]
pub async fn prompt_copy_secret(app: tauri::AppHandle, webview: tauri::Webview, s: S<'_>, prompt_id: String) -> Result<()> {
    require_prompt_window(&webview, &s, &prompt_id)?;
    let secret = s.core.prompts.secret(&prompt_id).ok_or_else(|| Error::NotFound("prompt".into()))?;
    crate::clipboard::copy_secret(&app, secret, s.core.settings().security.clear_clipboard_seconds).await
}

/// Brings a prompt's window forward (from the main window's "Show" buttons), opening it
/// again if it is gone while its question is still open. False when the question is no
/// longer open: the caller starts over.
#[tauri::command]
pub fn prompt_focus(app: tauri::AppHandle, s: S<'_>, prompt_id: String) -> bool {
    if !s.core.prompts.is_open(&prompt_id) {
        return false;
    }
    crate::show_prompt_window(&app, &prompt_id);
    true
}

/// The clipboard's text, for a paste (Ctrl+Shift+V, the terminal's Paste item): WebKitGTK
/// refuses the webview's own reader. Only for the main window while it has the focus, so a
/// page can't read the clipboard while the user is in another program.
#[tauri::command]
pub async fn clipboard_read_text(app: tauri::AppHandle, window: tauri::Window) -> Result<String> {
    if window.label() != "main" || !window.is_focused().unwrap_or(false) {
        return Err(Error::Invalid("Watermelon reads the clipboard only while its window has the focus".into()));
    }
    Ok(crate::clipboard::read_text(&app).await?.unwrap_or_default())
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

/// Async: it runs inside the Tokio runtime (the output task lives there).
#[tauri::command]
pub async fn terminal_open_local(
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

/// Kept synchronous on purpose: sync commands run one after another on the main thread,
/// so keystrokes, pastes and resizes reach the terminal in the order they were sent
/// (async commands may overtake each other). They only queue the bytes.
///
/// `user` is false for what the terminal answers a program by itself (cursor reports and
/// the like): a program asking every few seconds must not keep auto-lock away.
#[tauri::command]
pub fn terminal_write(s: S<'_>, id: String, data: String, user: Option<bool>) -> Result<()> {
    if user.unwrap_or(true) {
        s.core.touch();
        s.core.terminals.write(&id, data.into_bytes())
    } else {
        // The terminal answering the program: never held back, never counted as activity.
        s.core.terminals.reply(&id, data.into_bytes())
    }
}

/// Pasted text goes through the core: control characters are stripped so the paste
/// can't escape bracketed paste mode. Synchronous, see `terminal_write`.
#[tauri::command]
pub fn terminal_paste(s: S<'_>, id: String, text: String, bracketed: bool) -> Result<()> {
    let clean = wm_core::sanitize::sanitize_paste(&text);
    let data = if bracketed { format!("\x1b[200~{clean}\x1b[201~") } else { clean.replace("\r\n", "\r").replace('\n', "\r") };
    s.core.touch();
    s.core.terminals.write(&id, data.into_bytes())
}

/// Synchronous, see `terminal_write`.
#[tauri::command]
pub fn terminal_resize(s: S<'_>, id: String, cols: u32, rows: u32) -> Result<()> {
    s.core.terminals.resize(&id, cols, rows)
}

/// Copies a terminal's output to `path` (0600, truncated first) until stopped or the
/// terminal closes; `plain` strips escape sequences and CRLF.
#[tauri::command]
pub async fn terminal_log_start(s: S<'_>, id: String, path: String, plain: bool) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.terminals.log_start(&core, &id, &path, plain)).await
}

#[tauri::command]
pub async fn terminal_log_stop(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    core.terminals.log_stop(&core, &id)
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

/// `force`: also overwrite a file whose current bytes aren't valid UTF-8 (refused otherwise).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sftp_write_text(
    s: S<'_>,
    host_id: String,
    path: String,
    content: String,
    expected_mtime: Option<u64>,
    sudo: bool,
    force: Option<bool>,
) -> Result<u64> {
    let core = s.core().clone();
    sftp::write_text_with(&core, &host_id, &path, &content, expected_mtime, sudo, force.unwrap_or(false)).await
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

/// Opens a server file with the desktop's default app, only when the core's check
/// allows its type (`refused` says why not; the UI then offers a download).
#[tauri::command]
pub async fn sftp_open_local(app: tauri::AppHandle, s: S<'_>, host_id: String, path: String) -> Result<ops::OpenLocal> {
    use tauri_plugin_opener::OpenerExt;
    let core = s.core().clone();
    let res = ops::edit_locally(&core, &host_id, &path).await?;
    if let Some(local) = &res.path
        && let Err(e) = app.opener().open_path(local, None::<&str>)
    {
        ops::discard_open_copy(&core, local);
        return Err(Error::Other(format!("no app could open it: {e}")));
    }
    Ok(res)
}

#[tauri::command]
pub fn local_home() -> String {
    ops::local_home()
}

#[tauri::command]
pub async fn local_list(path: String) -> Result<DirListing> {
    blocking(move || ops::local_list(&path)).await
}

#[tauri::command]
pub async fn local_mkdir(path: String) -> Result<()> {
    blocking(move || ops::local_mkdir(&path)).await
}

#[tauri::command]
pub async fn local_rename(from: String, to: String) -> Result<()> {
    blocking(move || ops::local_rename(&from, &to)).await
}

#[tauri::command]
pub async fn local_trash(paths: Vec<String>, permanent: Option<bool>) -> Result<bool> {
    blocking(move || ops::local_trash(&paths, permanent.unwrap_or(false))).await
}

#[tauri::command]
pub async fn local_create_file(path: String) -> Result<()> {
    blocking(move || ops::local_create_file(&path)).await
}

#[tauri::command]
pub async fn local_copy(sources: Vec<String>, dest_dir: String) -> Result<usize> {
    blocking(move || ops::local_copy(&sources, &dest_dir)).await
}

/// Saves UTF-8 text to a local file (atomic, owner-only), e.g. terminal output.
#[tauri::command]
pub async fn local_write_text(path: String, content: String) -> Result<()> {
    blocking(move || ops::local_write_text(&path, &content)).await
}

/// Development smoke test hook (src/lib/smoke.ts). Debug builds with WATERMELON_SMOKE=1
/// print `line`, queue `answers` for the next prompt and return the smoke test's
/// settings (see smoke.rs). Release builds don't contain the smoke test: this is always
/// None there (the command stays so the UI's start-up check works the same).
#[tauri::command]
pub fn dev_smoke(line: Option<String>, answers: Option<Vec<String>>) -> Option<BTreeMap<String, String>> {
    #[cfg(debug_assertions)]
    return crate::smoke::command(line, answers);
    #[cfg(not(debug_assertions))]
    {
        let _ = (line, answers);
        None
    }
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
pub async fn tunnel_save(s: S<'_>, tunnel: Tunnel) -> Result<Tunnel> {
    let core = s.core().clone();
    blocking(move || core.tunnel_save(tunnel)).await
}

#[tauri::command]
pub async fn tunnel_delete(s: S<'_>, id: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.tunnel_delete(&id)).await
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

/// Scans processes: off the main thread.
#[tauri::command]
pub async fn agents_list(s: S<'_>) -> Result<Vec<wm_core::events::AgentSession>> {
    let core = s.core.clone();
    let prev = s.agents_prev.clone();
    blocking(move || {
        let mut prev = prev.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(ops::agents_tick(&core, &mut prev))
    })
    .await
}

#[tauri::command]
pub async fn agent_attach_image(s: S<'_>, data: String, ext: String) -> Result<String> {
    let core = s.core().clone();
    blocking(move || ops::attach_image(&core, &data, &ext)).await
}

#[tauri::command]
pub async fn project_remember(s: S<'_>, path: String, name: Option<String>, pinned: Option<bool>) -> Result<()> {
    let core = s.core().clone();
    blocking(move || ops::remember_project(&core, &path, name, pinned)).await
}

#[tauri::command]
pub async fn project_forget(s: S<'_>, path: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || ops::forget_project(&core, &path)).await
}

// ------------------------------------------------------------------ sync

#[tauri::command]
pub fn sync_status(s: S<'_>) -> Result<ops::SyncStatus> {
    ops::sync_status(s.core())
}

#[tauri::command]
pub async fn sync_configure(s: S<'_>, enabled: bool, folder: Option<String>, what: Option<SyncWhat>) -> Result<ops::SyncStatus> {
    let core = s.core().clone();
    blocking(move || ops::sync_configure(&core, enabled, folder, what)).await
}

#[tauri::command]
pub async fn sync_now(s: S<'_>) -> Result<wm_core::sync::MergeReport> {
    let core = s.core().clone();
    tokio::task::spawn_blocking(move || ops::sync_now(&core)).await.map_err(|e| Error::Other(e.to_string()))?
}

/// Adds a device: the code and the confirmation happen in the secure window, so nothing
/// secret comes back here. Resolves when the device was added (or with Cancelled).
#[tauri::command]
pub async fn sync_pair(s: S<'_>) -> Result<ops::PairResult> {
    let core = s.core().clone();
    ops::sync_pair(&core).await
}

/// Joins the sync in `folder`; the code is typed in the secure window.
#[tauri::command]
pub async fn sync_join(s: S<'_>, folder: String) -> Result<wm_core::sync::MergeReport> {
    let core = s.core().clone();
    ops::sync_join(&core, &folder).await
}

/// Deletes this device's encrypted file from the sync folder.
#[tauri::command]
pub async fn sync_remove_snapshot(s: S<'_>) -> Result<bool> {
    let core = s.core().clone();
    blocking(move || ops::sync_remove_snapshot(&core)).await
}

/// Leaves the sync: this device's files are deleted from the folder and its membership is
/// forgotten (what was synced stays).
#[tauri::command]
pub async fn sync_leave(s: S<'_>) -> Result<()> {
    let core = s.core().clone();
    blocking(move || ops::sync_leave(&core)).await
}

/// The other devices switch to the new key by themselves (a notice explains it).
/// `include_added` (default true) also revokes the devices this one added.
#[tauri::command]
pub async fn device_revoke(s: S<'_>, id: String, include_added: Option<bool>) -> Result<()> {
    let core = s.core().clone();
    blocking(move || ops::device_revoke(&core, &id, include_added.unwrap_or(true))).await
}

#[tauri::command]
pub async fn device_rename(s: S<'_>, name: String) -> Result<()> {
    let core = s.core().clone();
    blocking(move || ops::device_rename(&core, &name)).await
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
pub async fn hosts_import_file(s: S<'_>, path: String) -> Result<ops::ImportReport> {
    let core = s.core().clone();
    blocking(move || ops::import_hosts_file(&core, &path)).await
}

#[tauri::command]
pub async fn hosts_export_file(s: S<'_>, path: String) -> Result<usize> {
    let core = s.core().clone();
    blocking(move || ops::export_hosts_file(&core, &path)).await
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
pub async fn onboarding_done(s: S<'_>) -> Result<()> {
    let core = s.core().clone();
    blocking(move || core.update_settings(|st| st.onboarded = true)).await
}
