//! Watermelon desktop app: wires wm-core to the webview.

mod commands;

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use wm_core::Core;
use wm_core::events::{Event, EventSink};
use wm_core::paths::Paths;

/// Forwards core events to the main window. Secret prompts open their own window.
struct TauriSink {
    app: AppHandle,
}

fn prompt_label(prompt_id: &str) -> String {
    let short: String = prompt_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    format!("prompt-{short}")
}

/// Text color on the accent: white, or near-black on light accents (same rule as the UI).
fn accent_fg(hex: &str) -> &'static str {
    let h = hex.trim().trim_start_matches('#');
    let full: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
    let Ok(n) = u32::from_str_radix(&full, 16) else { return "#ffffff" };
    if full.len() != 6 {
        return "#ffffff";
    }
    let (r, g, b) = ((n >> 16) & 255, (n >> 8) & 255, n & 255);
    let lum = (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
    if lum > 0.72 { "#16171b" } else { "#ffffff" }
}

/// "dark" | "light" | "system" for the prompt window.
fn prompt_theme(appearance: &str) -> &'static str {
    match appearance {
        "light" => "light",
        "system" => "system",
        _ => "dark",
    }
}

impl EventSink for TauriSink {
    fn emit(&self, event: Event) {
        match &event {
            Event::AuthPrompt(p) => {
                let (accent, appearance) = self
                    .app
                    .try_state::<commands::App>()
                    .map(|s| {
                        let st = s.core.settings();
                        (st.accent, st.appearance)
                    })
                    .unwrap_or_else(|| ("#C41E3A".into(), "dark".into()));
                open_prompt_window(&self.app, &p.prompt_id, &accent, prompt_theme(&appearance))
            }
            Event::PromptClosed { prompt_id } => {
                let label = prompt_label(prompt_id);
                let app = self.app.clone();
                let _ = self.app.run_on_main_thread(move || {
                    if let Some(w) = app.get_webview_window(&label) {
                        let _ = w.destroy();
                    }
                });
            }
            _ => {}
        }
        let _ = self.app.emit_to("main", "wm-event", &event);
    }
}

/// Passwords, passphrases and one-time codes are typed into this small window, which
/// can only read its prompt and answer it. The main UI never sees the secret.
fn open_prompt_window(app: &AppHandle, prompt_id: &str, accent: &str, theme: &str) {
    let app2 = app.clone();
    let id = prompt_id.to_string();
    let hash = format!("id={}&accent={}&fg={}&theme={}", id, accent.replace('#', "%23"), accent_fg(accent).replace('#', "%23"), theme);
    let failed_app = app.clone();
    let failed_id = id.clone();
    let scheduled = app.run_on_main_thread(move || {
        let label = prompt_label(&id);
        if app2.get_webview_window(&label).is_some() {
            return;
        }
        let mut b = WebviewWindowBuilder::new(&app2, &label, WebviewUrl::App(format!("prompt.html#{hash}").into()))
            .title("Watermelon")
            .inner_size(440.0, 360.0)
            .resizable(false)
            .minimizable(false)
            .maximizable(false)
            .always_on_top(true)
            .focused(true)
            .center();
        if let Some(main) = app2.get_webview_window("main") {
            b = b.parent(&main).unwrap_or_else(|_| {
                WebviewWindowBuilder::new(&app2, &label, WebviewUrl::App(format!("prompt.html#{hash}").into()))
                    .title("Watermelon")
                    .inner_size(440.0, 360.0)
                    .always_on_top(true)
                    .center()
            });
        }
        if let Err(e) = b.build() {
            log::error!("could not open the prompt window: {e}");
            prompt_window_failed(&app2, &id, &e.to_string());
        }
    });
    if let Err(e) = scheduled {
        prompt_window_failed(&failed_app, &failed_id, &e.to_string());
    }
}

/// Without its window the prompt could never be answered: cancel it (the login or unlock
/// fails right away instead of hanging) and say why.
fn prompt_window_failed(app: &AppHandle, prompt_id: &str, error: &str) {
    if let Some(state) = app.try_state::<commands::App>() {
        let _ = state.core.prompts.respond_auth(prompt_id, None);
        state.core.emit(Event::Notify { title: "Could not open the password prompt".into(), body: error.to_string(), kind: "error".into() });
    }
}

/// No core dumps and no ptrace by other processes of the same user: secrets live in
/// this process' memory.
fn harden_process() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        let zero = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &zero);
    }
}

/// Locks the vault when the machine is about to sleep (logind's PrepareForSleep).
#[cfg(target_os = "linux")]
fn watch_sleep(core: Arc<Core>) {
    std::thread::Builder::new()
        .name("wm-sleep-watch".into())
        .spawn(move || {
            let run = || -> zbus::Result<()> {
                let conn = zbus::blocking::Connection::system()?;
                let proxy = zbus::blocking::Proxy::new(&conn, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager")?;
                for msg in proxy.receive_signal("PrepareForSleep")? {
                    if let Ok(true) = msg.body().deserialize::<bool>()
                        && core.settings().security.lock_on_sleep
                    {
                        core.vault_lock();
                    }
                }
                Ok(())
            };
            if let Err(e) = run() {
                log::info!("not watching for sleep (no logind on the system bus): {e}");
            }
        })
        .ok();
}

fn spawn_background(core: Arc<Core>, app: AppHandle) {
    #[cfg(target_os = "linux")]
    watch_sleep(core.clone());
    // auto-lock, and lock after sleep when logind isn't there to tell us
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            // The monotonic clock stops while the machine sleeps; the wall clock doesn't.
            let mut mono = std::time::Instant::now();
            let mut wall = std::time::SystemTime::now();
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let slept = wall.elapsed().unwrap_or_default().saturating_sub(mono.elapsed());
                mono = std::time::Instant::now();
                wall = std::time::SystemTime::now();
                let lock_now = slept > Duration::from_secs(15) && core.settings().security.lock_on_sleep;
                // Locking saves the vault (encryption, fsync): off the async workers.
                let c = core.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if lock_now {
                        c.vault_lock();
                    }
                    c.check_auto_lock();
                })
                .await;
            }
        });
    }
    // AI agents in local terminals
    {
        let core = core.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let mut last = String::new();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if core.terminals.list().iter().all(|s| s.kind != "local") && last.is_empty() {
                    continue;
                }
                let prev = app.state::<commands::App>().agents_prev.clone();
                let c = core.clone();
                let Ok(sessions) = tokio::task::spawn_blocking(move || {
                    let mut prev = prev.lock().unwrap_or_else(PoisonError::into_inner);
                    wm_core::ops::agents_tick(&c, &mut prev)
                })
                .await
                else {
                    continue;
                };
                // Only on a change: the state, or CPU use moving to another 10 % band.
                let key = sessions.iter().map(|s| format!("{}:{}:{}:{}", s.session_id, s.state, s.pid, (s.cpu_percent / 10.0).round())).collect::<Vec<_>>().join(",");
                if key != last {
                    last = key;
                    core.emit(Event::AgentSessions { sessions });
                }
            }
        });
    }
    // sync every five minutes; a notice only when it starts failing (or fails differently)
    tauri::async_runtime::spawn(async move {
        let mut last_problem: Option<String> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if !(core.is_unlocked() && core.settings().sync.enabled) {
                continue;
            }
            let c = core.clone();
            let problem = match tokio::task::spawn_blocking(move || wm_core::ops::sync_now(&c)).await {
                Ok(Ok(report)) => report.warning.map(|w| ("Sync skipped some devices", w, "warning")),
                Ok(Err(e)) if e.to_string() == wm_core::ops::SYNC_BUSY => continue,
                Ok(Err(e)) => Some(("Sync failed", e.to_string(), "error")),
                Err(_) => continue,
            };
            let text = problem.as_ref().map(|p| p.1.clone());
            if let Some((title, body, kind)) = problem
                && last_problem.as_deref() != Some(body.as_str())
            {
                core.emit(Event::Notify { title: title.into(), body, kind: kind.into() });
            }
            last_problem = text;
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    harden_process();
    tauri::Builder::default()
        // First: a second launch hands over to the running app and exits.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(
            tauri_plugin_window_state::Builder::new()
                // only the main window; prompt windows always open centered
                .with_filter(|label| label == "main")
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let sink = Arc::new(TauriSink { app: app.handle().clone() });
            // The open profile decides which vault and settings this run uses.
            let base = Paths::detect();
            let (profile, paths) = wm_core::profiles::active(&base);
            let core = Core::new(paths, sink)?;
            wm_core::ops::clean_attachments(&core);
            app.manage(commands::App { core: core.clone(), agents_prev: Default::default(), base, profile_id: profile.id });
            spawn_background(core, app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                let state = window.state::<commands::App>();
                let core = state.core.clone();
                // Disconnecting can hang on a dead network: don't let it keep the app alive.
                tauri::async_runtime::block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(3), core.close_everything()).await;
                });
                window.app_handle().exit(0);
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_state,
            commands::vault_create,
            commands::vault_unlock,
            commands::vault_lock,
            commands::vault_recovery_create,
            commands::vault_recovery_remove,
            commands::vault_recover,
            commands::vault_start_over,
            commands::profiles_list,
            commands::profile_create,
            commands::profile_rename,
            commands::profile_remove,
            commands::profile_switch,
            commands::vault_change_password,
            commands::activity,
            commands::settings_get,
            commands::settings_set,
            commands::library_get,
            commands::host_save,
            commands::hosts_save_many,
            commands::host_delete,
            commands::hosts_delete_many,
            commands::hosts_restore,
            commands::host_duplicate,
            commands::folder_save,
            commands::folder_delete,
            commands::identity_save,
            commands::identity_delete,
            commands::password_forget,
            commands::snippets_list,
            commands::snippet_save,
            commands::snippet_delete,
            commands::snippets_export_file,
            commands::snippets_import_file,
            commands::snippet_run,
            commands::workspaces_list,
            commands::workspace_save,
            commands::workspace_delete,
            commands::known_hosts_list,
            commands::known_host_delete,
            commands::history_get,
            commands::history_add,
            commands::history_clear,
            commands::history_remove,
            commands::keys_list,
            commands::key_generate,
            commands::key_import,
            commands::key_rename,
            commands::key_delete,
            commands::key_change_passphrase,
            commands::key_public,
            commands::key_export,
            commands::key_install,
            commands::key_uninstall,
            commands::key_rotate,
            commands::keys_scan,
            commands::agent_identities,
            commands::connection_connect,
            commands::connection_close,
            commands::connections_list,
            commands::connection_test,
            commands::prompt_host_key_respond,
            commands::prompt_choice_respond,
            commands::auth_prompt_get,
            commands::auth_prompt_respond,
            commands::terminal_open,
            commands::terminal_open_local,
            commands::terminal_write,
            commands::terminal_paste,
            commands::terminal_resize,
            commands::terminal_log_start,
            commands::terminal_log_stop,
            commands::terminal_close,
            commands::terminals_list,
            commands::shells_list,
            commands::sftp_home,
            commands::sftp_list,
            commands::sftp_stat,
            commands::sftp_mkdir,
            commands::sftp_create_file,
            commands::sftp_rename,
            commands::sftp_delete,
            commands::sftp_chmod,
            commands::sftp_symlink,
            commands::sftp_read_text,
            commands::sftp_read_base64,
            commands::sftp_write_text,
            commands::sftp_checksum,
            commands::sftp_compress,
            commands::sftp_extract,
            commands::sftp_du,
            commands::sftp_search,
            commands::sftp_open_local,
            commands::local_home,
            commands::local_list,
            commands::local_mkdir,
            commands::local_rename,
            commands::local_trash,
            commands::local_create_file,
            commands::local_copy,
            commands::local_write_text,
            commands::dev_smoke,
            commands::transfer_start,
            commands::transfers_list,
            commands::transfer_pause,
            commands::transfer_resume,
            commands::transfer_cancel,
            commands::transfer_retry,
            commands::transfers_clear,
            commands::transfers_pause_all,
            commands::tunnels_list,
            commands::tunnel_save,
            commands::tunnel_delete,
            commands::tunnel_start,
            commands::tunnel_stop,
            commands::server_stats,
            commands::service_action,
            commands::service_logs,
            commands::agents_list,
            commands::agent_attach_image,
            commands::project_remember,
            commands::project_forget,
            commands::sync_status,
            commands::sync_configure,
            commands::sync_now,
            commands::sync_pairing,
            commands::sync_join,
            commands::device_revoke,
            commands::device_rename,
            commands::import_scan,
            commands::import_apply,
            commands::hosts_import_file,
            commands::hosts_export_file,
            commands::backup_export,
            commands::backup_import,
            commands::onboarding_done
        ])
        .run(tauri::generate_context!())
        .expect("error while running Watermelon");
}
