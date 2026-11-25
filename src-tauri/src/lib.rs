//! Watermelon desktop app: wires wm-core to the webview.

mod commands;

use std::sync::Arc;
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

impl EventSink for TauriSink {
    fn emit(&self, event: Event) {
        match &event {
            Event::AuthPrompt(p) => {
                let accent = self.app.try_state::<commands::App>().map(|s| s.core.settings().accent).unwrap_or_else(|| "#C41E3A".into());
                open_prompt_window(&self.app, &p.prompt_id, &accent)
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
fn open_prompt_window(app: &AppHandle, prompt_id: &str, accent: &str) {
    let app2 = app.clone();
    let id = prompt_id.to_string();
    let hash = format!("id={}&accent={}", id, accent.replace('#', "%23"));
    let _ = app.run_on_main_thread(move || {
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
        }
    });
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

fn spawn_background(core: Arc<Core>, app: AppHandle) {
    // auto-lock
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            // The monotonic clock stops while the machine sleeps; the wall clock doesn't.
            let mut mono = std::time::Instant::now();
            let mut wall = std::time::SystemTime::now();
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let slept = wall.elapsed().unwrap_or_default().saturating_sub(mono.elapsed());
                mono = std::time::Instant::now();
                wall = std::time::SystemTime::now();
                if slept > Duration::from_secs(30) && core.settings().security.lock_on_sleep {
                    core.vault_lock();
                }
                core.check_auto_lock();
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
                let state = app.state::<commands::App>();
                let sessions = {
                    let mut prev = state.agents_prev.lock().unwrap();
                    wm_core::ops::agents_tick(&core, &mut prev)
                };
                let key = sessions.iter().map(|s| format!("{}:{}", s.session_id, s.state)).collect::<Vec<_>>().join(",");
                let cpu_changed = !sessions.is_empty();
                if key != last || cpu_changed {
                    last = key;
                    core.emit(Event::AgentSessions { sessions });
                }
            }
        });
    }
    // sync every five minutes
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if core.is_unlocked() && core.settings().sync.enabled {
                let c = core.clone();
                let res = tokio::task::spawn_blocking(move || wm_core::ops::sync_now(&c)).await;
                if let Ok(Err(e)) = res {
                    core.emit(Event::Notify { title: "Sync failed".into(), body: e.to_string(), kind: "error".into() });
                }
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    harden_process();
    tauri::Builder::default()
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
                tauri::async_runtime::block_on(async move { core.close_everything().await });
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
            commands::host_delete,
            commands::host_duplicate,
            commands::folder_save,
            commands::folder_delete,
            commands::identity_save,
            commands::identity_delete,
            commands::password_forget,
            commands::snippets_list,
            commands::snippet_save,
            commands::snippet_delete,
            commands::snippet_run,
            commands::workspaces_list,
            commands::workspace_save,
            commands::workspace_delete,
            commands::known_hosts_list,
            commands::known_host_delete,
            commands::history_get,
            commands::history_add,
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
