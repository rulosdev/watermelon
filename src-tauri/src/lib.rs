//! Watermelon desktop app: wires wm-core to the webview.

mod clipboard;
mod commands;
#[cfg(debug_assertions)]
mod smoke;
mod updates;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use wm_core::Core;
use wm_core::events::{Event, EventSink};
use wm_core::prompts::{Ending, PromptView};
use wm_core::paths::Paths;

/// Forwards core events to the main window. Secrets and trust decisions open their own
/// prompt window (see `open_prompt_window`).
struct TauriSink {
    app: AppHandle,
    /// Prompts asked while the vault is locked that aren't the vault's own (a reconnect's
    /// host key or password): their windows wait for the unlock instead of popping up
    /// over a locked app. They still time out like any prompt.
    held: Mutex<Vec<String>>,
}

/// Open prompt windows, label → prompt id. A window that goes away by itself (closed
/// before its script could answer, its web process gone) cancels its prompt, instead of
/// leaving the main window waiting for minutes.
static PROMPT_WINDOWS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The label of a prompt's window. Commands answering a prompt check the caller against
/// it, and capabilities/prompt.json grants the prompt commands to "prompt-*" only.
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

/// "full" | "reduced" | "system", from Settings → Appearance.
fn prompt_motion(motion: &str) -> &'static str {
    match motion {
        "full" => "full",
        "reduced" => "reduced",
        _ => "system",
    }
}

/// "en" | "es" | "system", from Settings → General: the prompt window shows its own text
/// in that language ("system": the OS language, as the main window does).
fn prompt_lang(language: &str) -> &'static str {
    match language {
        "en" => "en",
        "es" => "es",
        _ => "system",
    }
}

/// The prompt window's first size. The window then fits its height to what it shows.
fn prompt_size(view: &PromptView) -> (f64, f64) {
    match view {
        PromptView::Auth(p) => {
            let server_box = p.server_message.is_some() || p.kind == "keyboardInteractive";
            (440.0, 330.0 + 56.0 * p.fields.len().saturating_sub(1) as f64 + if server_box { 130.0 } else { 0.0 })
        }
        PromptView::HostKey(p) if p.kind == "new" => (520.0, 500.0),
        PromptView::HostKey(_) => (560.0, 600.0),
        PromptView::Choice(_) => (480.0, 320.0),
        PromptView::Vault(v) => match v.kind.as_str() {
            "create" => (460.0, 450.0),
            "change" | "recover" => (470.0, 490.0),
            _ => (420.0, 340.0),
        },
        PromptView::Secret(s) => (540.0, if s.qr_svg.is_some() { 660.0 } else { 470.0 }),
        PromptView::Text(_) => (440.0, 310.0),
    }
}

fn prompt_id(event: &Event) -> Option<&str> {
    match event {
        Event::AuthPrompt(p) => Some(&p.prompt_id),
        Event::HostKeyPrompt(p) => Some(&p.prompt_id),
        Event::ChoicePrompt(p) => Some(&p.prompt_id),
        Event::SecurePrompt(n) => Some(&n.prompt_id),
        _ => None,
    }
}

impl TauriSink {
    /// A prompt was asked (or asked again): open its window, or refresh the open one.
    fn prompt_asked(&self, id: &str) {
        let Some(state) = self.app.try_state::<commands::App>() else { return };
        // Ordinary choices have no view: the main window asks them.
        let Some(view) = state.core.prompts.view(id) else { return };
        #[cfg(debug_assertions)]
        if smoke::answer(&self.app, id) {
            return;
        }
        if !state.core.is_unlocked() && !matches!(view, PromptView::Vault(_)) {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if !held.iter().any(|h| h == id) {
                held.push(id.to_string());
            }
            return;
        }
        open_prompt_window(&self.app, &state.core, id, &view, true);
    }

    /// After an unlock: the windows of prompts that waited for it, if still open.
    fn release_held(&self) {
        let held = std::mem::take(&mut *self.held.lock().unwrap_or_else(PoisonError::into_inner));
        for id in held {
            self.prompt_asked(&id);
        }
    }
}

impl EventSink for TauriSink {
    fn emit(&self, event: Event) {
        if let Some(id) = prompt_id(&event) {
            self.prompt_asked(id);
        }
        match &event {
            // what an unlock emits
            Event::LibraryChanged => self.release_held(),
            Event::PromptClosed { prompt_id } => {
                self.held.lock().unwrap_or_else(PoisonError::into_inner).retain(|h| h != prompt_id);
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
        // Prompt events tell the main window only that a prompt is open (it shows "answer
        // in the Watermelon window"); none of them carries a secret.
        let _ = self.app.emit_to("main", "wm-event", &event);
    }
}

/// Passwords, the vault's own questions, secrets shown once, host keys and other trust
/// decisions are handled in this small window, which can only read its prompt and answer
/// it (capabilities/prompt.json). The main UI never sees the secret and can't answer for
/// the user. It is transient for the main window, so the window manager keeps it above
/// that window (not above other apps) and centers it there.
///
/// If it is already open, it comes forward; `refresh` also tells it that its prompt was
/// asked again (a wrong password).
fn open_prompt_window(app: &AppHandle, core: &Core, prompt_id: &str, view: &PromptView, refresh: bool) {
    let st = core.settings();
    let (width, height) = prompt_size(view);
    let hash = format!(
        "id={}&accent={}&fg={}&theme={}&motion={}&lang={}",
        prompt_id,
        st.accent.replace('#', "%23"),
        accent_fg(&st.accent).replace('#', "%23"),
        prompt_theme(&st.appearance),
        prompt_motion(&st.motion),
        prompt_lang(&st.language)
    );
    let app2 = app.clone();
    let id = prompt_id.to_string();
    let failed_app = app.clone();
    let failed_id = id.clone();
    let scheduled = app.run_on_main_thread(move || {
        let label = prompt_label(&id);
        if let Some(w) = app2.get_webview_window(&label) {
            if refresh {
                // Never put anything secret in an event: Tauri delivers events by the
                // listener's declared target, so the main window could listen to this one
                // too. It only says "fetch your prompt again"; the prompt itself comes from
                // `prompt_get`, which checks the caller's label.
                let _ = w.emit_to(label.as_str(), "wm-prompt-refresh", ());
            }
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        let builder = || {
            WebviewWindowBuilder::new(&app2, &label, WebviewUrl::App(format!("prompt.html#{hash}").into()))
                .title("Watermelon")
                .inner_size(width, height)
                .min_inner_size(360.0, 240.0)
                .minimizable(false)
                .maximizable(false)
                .focused(true)
        };
        // With a parent, the window manager places it over the main window (an explicit
        // position would override that); without one, center it and keep it on top.
        let b = match app2.get_webview_window("main").map(|main| builder().parent(&main)) {
            Some(Ok(b)) => b,
            _ => builder().center().always_on_top(true),
        };
        match b.build() {
            Ok(_) => {
                PROMPT_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).insert(label, id);
            }
            Err(e) => {
                log::error!("could not open the prompt window: {e}");
                prompt_window_failed(&app2, &id, &e.to_string());
            }
        }
    });
    if let Err(e) = scheduled {
        prompt_window_failed(&failed_app, &failed_id, &e.to_string());
    }
}

/// Brings a prompt's window forward, opening it again if it is gone (`prompt_focus`).
fn show_prompt_window(app: &AppHandle, prompt_id: &str) {
    let Some(state) = app.try_state::<commands::App>() else { return };
    if let Some(view) = state.core.prompts.view(prompt_id) {
        open_prompt_window(app, &state.core, prompt_id, &view, false);
    }
}

/// Without its window the prompt could never be answered: end it (the login or unlock
/// fails right away, with the reason, instead of hanging) and say why.
fn prompt_window_failed(app: &AppHandle, prompt_id: &str, error: &str) {
    if let Some(state) = app.try_state::<commands::App>() {
        state.core.prompts.end(prompt_id, Ending::WindowFailed(error.to_string()));
        state.core.emit(Event::Notify {
            title: "Could not open the Watermelon prompt window".into(),
            body: error.to_string(),
            kind: "error".into(),
            tr: wm_core::texts::Texts::new().with("title", "core.promptWindow.failed.title", &[]),
        });
    }
}

/// A prompt window went away. If its question is still open (it was closed before its
/// script could answer, its web process died, or the main window destroyed it: main may
/// destroy windows), cancel it: the safe answer, never a "yes".
fn prompt_window_gone(app: &AppHandle, label: &str) {
    let id = PROMPT_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).remove(label);
    if let (Some(id), Some(state)) = (id, app.try_state::<commands::App>()) {
        state.core.prompts.cancel(&id);
    }
}

/// No core dumps and no ptrace by other processes of the same user: secrets live in
/// this process' memory. On Windows, crash reports leave the heap out.
fn harden_process() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        let zero = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &zero);
    }
    #[cfg(windows)]
    // SAFETY: only sets this process' error-reporting flags.
    unsafe {
        use windows_sys::Win32::System::ErrorReporting::{WER_FAULT_REPORTING_FLAG_NOHEAP, WerSetFlags};
        WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP);
    }
}

/// Locks the vault when Windows is about to sleep (WM_POWERBROADCAST, PBT_APMSUSPEND) or
/// the session locks (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK). Both are sent to windows,
/// so a hidden one, never shown, listens on a thread of its own.
#[cfg(windows)]
fn watch_sleep_and_lock(core: Arc<Core>) {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PBT_APMSUSPEND, RegisterClassW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW,
        WS_OVERLAPPED, WTS_SESSION_LOCK,
    };

    static CORE: std::sync::OnceLock<Arc<Core>> = std::sync::OnceLock::new();

    unsafe extern "system" fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let sleeping = msg == WM_POWERBROADCAST && wparam as u32 == PBT_APMSUSPEND;
        let locked = msg == WM_WTSSESSION_CHANGE && wparam as u32 == WTS_SESSION_LOCK;
        if (sleeping || locked)
            && let Some(core) = CORE.get()
        {
            let wanted = {
                let s = core.settings();
                (sleeping && s.security.lock_on_sleep) || (locked && s.security.lock_on_screen_lock)
            };
            // Only an open vault: locking again would also cancel an unlock window open on
            // the lock screen.
            if wanted && core.is_unlocked() {
                core.vault_lock();
            }
        }
        // SAFETY: the arguments this window procedure was called with.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    if CORE.set(core).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("wm-sleep-watch".into()).spawn(|| {
        let class: Vec<u16> = "WatermelonSleepWatch\0".encode_utf16().collect();
        // SAFETY: a window of this thread's own; `class` outlives it (both live as long
        // as the thread), and the message loop only dispatches to it.
        unsafe {
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            if RegisterClassW(&wc) == 0 {
                log::info!("not watching for sleep and the screen lock: no window class");
                return;
            }
            let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, null_mut(), null_mut(), instance, null());
            if hwnd.is_null() {
                log::info!("not watching for sleep and the screen lock: no window");
                return;
            }
            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0 {
                log::info!("not watching for the screen lock");
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        }
    });
    if let Err(e) = spawned {
        log::info!("not watching for sleep and the screen lock: {e}");
    }
}

/// Locks the vault when the machine is about to sleep (logind's PrepareForSleep). A
/// "delay" inhibitor makes logind wait for that (at most its InhibitDelayMaxSec, 5 s by
/// default), so the vault is locked before the machine suspends, not only after it wakes
/// up. The inhibitor is released once locked and taken again after resuming.
#[cfg(target_os = "linux")]
fn watch_sleep(core: Arc<Core>) {
    std::thread::Builder::new()
        .name("wm-sleep-watch".into())
        .spawn(move || {
            let run = || -> zbus::Result<()> {
                let conn = zbus::blocking::Connection::system()?;
                let manager = zbus::blocking::Proxy::new(&conn, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager")?;
                let signals = manager.receive_signal("PrepareForSleep")?;
                let inhibit = || match manager.call::<_, _, zbus::zvariant::OwnedFd>("Inhibit", &("sleep", "Watermelon", "Locking the vault", "delay")) {
                    Ok(fd) => Some(fd),
                    Err(e) => {
                        log::info!("could not delay sleep until the vault is locked: {e}");
                        None
                    }
                };
                let mut held = inhibit();
                for msg in signals {
                    match msg.body().deserialize::<bool>() {
                        Ok(true) => {
                            // Only an open vault: locking again would also cancel an unlock
                            // window open on the lock screen.
                            if core.settings().security.lock_on_sleep && core.is_unlocked() {
                                core.vault_lock();
                            }
                            // closing the descriptor lets the sleep go ahead
                            drop(held.take());
                        }
                        Ok(false) if held.is_none() => held = inhibit(),
                        _ => {}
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

/// Locks the vault when the desktop session locks: logind's Lock signal for this session
/// (`loginctl lock-session`, idle daemons) and a screen saver turning on
/// (org.freedesktop.ScreenSaver, which KDE and others implement, or GNOME's own).
#[cfg(target_os = "linux")]
fn watch_screen_lock(core: Arc<Core>) {
    fn lock(core: &Core) {
        if core.settings().security.lock_on_screen_lock && core.is_unlocked() {
            core.vault_lock();
        }
    }
    fn watch(name: &str, run: impl FnOnce() -> zbus::Result<()> + Send + 'static) {
        let what = name.to_string();
        let _ = std::thread::Builder::new().name(what.clone()).spawn(move || {
            if let Err(e) = run() {
                log::info!("{what}: not watching for the screen lock: {e}");
            }
        });
    }
    let c = core.clone();
    watch("wm-lock-watch", move || {
        let conn = zbus::blocking::Connection::system()?;
        let manager = zbus::blocking::Proxy::new(&conn, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager")?;
        let session: zbus::zvariant::OwnedObjectPath = manager.call("GetSessionByPID", &(std::process::id(),)).or_else(|e| match std::env::var("XDG_SESSION_ID") {
            Ok(id) => manager.call("GetSession", &(id,)),
            Err(_) => Err(e),
        })?;
        // Only logind itself can send as org.freedesktop.login1 on the system bus.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.login1")?
            .path(session.as_str())?
            .interface("org.freedesktop.login1.Session")?
            .member("Lock")?
            .build();
        for msg in zbus::blocking::MessageIterator::for_match_rule(rule, &conn, None)? {
            if msg.is_ok() {
                lock(&c);
            }
        }
        Ok(())
    });
    watch("wm-saver-watch", move || {
        let conn = zbus::blocking::Connection::session()?;
        // Any sender: the screen saver service differs between desktops (and a fake signal
        // from one of the user's own programs can only lock the vault).
        let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).member("ActiveChanged")?.build();
        for msg in zbus::blocking::MessageIterator::for_match_rule(rule, &conn, None)? {
            let Ok(msg) = msg else { continue };
            let saver = msg.header().interface().is_some_and(|i| matches!(i.as_str(), "org.freedesktop.ScreenSaver" | "org.gnome.ScreenSaver"));
            if saver && msg.body().deserialize::<bool>().unwrap_or(false) {
                lock(&core);
            }
        }
        Ok(())
    });
}

/// Where the app's windows may navigate: its own pages only (and the dev server in debug
/// builds). Anything else (a link, a redirect, `location = …` after an injection) is
/// refused: web pages open in the browser, through the opener. New windows never open
/// either: WebKitGTK creates none unless a handler is installed, and none is.
fn app_url(url: &tauri::Url, dev: Option<&tauri::Url>) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost") || (cfg!(debug_assertions) && dev.is_some_and(|d| d.origin() == url.origin())),
        _ => false,
    }
}

/// The app's own plugin: the navigation guard, and what the UI reads before any of its
/// scripts runs (`src/lib/state.svelte.ts`): the profile this run opened (each profile
/// keeps its own localStorage keys) and this computer's host name (local shells report
/// it in OSC 7).
fn shell_plugin<R: tauri::Runtime>(profile: &str) -> tauri::plugin::TauriPlugin<R> {
    let boot = serde_json::json!({ "profile": profile, "hostname": wm_core::terminal::local_hostname() });
    tauri::plugin::Builder::new("wm-shell")
        .js_init_script(format!("Object.defineProperty(window, '__WM_BOOT__', {{ value: Object.freeze({boot}) }});"))
        .on_navigation(|webview, url| {
            let ok = app_url(url, webview.config().build.dev_url.as_ref());
            if !ok {
                log::warn!("blocked a navigation of {} to {}://{}", webview.label(), url.scheme(), url.host_str().unwrap_or(""));
            }
            ok
        })
        .build()
}

/// The webview keeps its own data (localStorage with the tab layout and last folders,
/// caches) in folders it creates world-readable: only this user may enter them.
fn restrict_webview_dirs(app: &tauri::App) {
    let path = app.path();
    if let Ok(d) = path.app_local_data_dir()
        && std::fs::create_dir_all(&d).is_ok()
    {
        let _ = wm_core::paths::restrict_dir(&d);
    }
    for d in [path.app_cache_dir(), path.app_config_dir()].into_iter().flatten() {
        if d.is_dir() {
            let _ = wm_core::paths::restrict_dir(&d);
        }
    }
}

fn spawn_background(core: Arc<Core>, app: AppHandle) {
    #[cfg(target_os = "linux")]
    {
        watch_sleep(core.clone());
        watch_screen_lock(core.clone());
    }
    #[cfg(windows)]
    watch_sleep_and_lock(core.clone());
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
                    // (an already locked vault is left alone, see watch_sleep)
                    if lock_now && c.is_unlocked() {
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
                Ok(Ok(report)) => report.warning.map(|w| ("Sync skipped some devices", "core.sync.skipped.title", w, "warning")),
                Ok(Err(e)) if e.to_string() == wm_core::ops::SYNC_BUSY => continue,
                Ok(Err(e)) => Some(("Sync failed", "core.sync.failed.title", e.to_string(), "error")),
                Err(_) => continue,
            };
            let text = problem.as_ref().map(|p| p.2.clone());
            if let Some((title, key, body, kind)) = problem
                && last_problem.as_deref() != Some(body.as_str())
            {
                core.emit(Event::Notify { title: title.into(), body, kind: kind.into(), tr: wm_core::texts::Texts::new().with("title", key, &[]) });
            }
            last_problem = text;
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    harden_process();
    // The open profile decides which vault and settings this run uses.
    let base = Paths::detect();
    let (profile, paths) = wm_core::profiles::active(&base);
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
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(shell_plugin(&profile.id))
        .setup(move |app| {
            restrict_webview_dirs(app);
            let sink = Arc::new(TauriSink { app: app.handle().clone(), held: Mutex::new(Vec::new()) });
            let core = Core::new(paths, sink)?;
            wm_core::ops::clean_attachments(&core);
            // copies left by "Open with local app" when the app last quit or crashed:
            // deleted, or kept in the recovery folder when they hold unsaved edits
            wm_core::ops::clean_open_copies_at_startup(&core);
            app.manage(updates::Updates::new(app.package_info().version.to_string(), &base.data_dir));
            app.manage(commands::App { core: core.clone(), agents_prev: Default::default(), base, profile_id: profile.id });
            updates::spawn(app.handle().clone(), core.clone());
            spawn_background(core, app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label().starts_with("prompt-") && matches!(event, tauri::WindowEvent::Destroyed) {
                prompt_window_gone(window.app_handle(), window.label());
            }
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                let state = window.state::<commands::App>();
                let core = state.core.clone();
                // Disconnecting can hang on a dead network: don't let it keep the app alive.
                tauri::async_runtime::block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(3), core.close_everything()).await;
                });
                updates::install_on_quit(window.app_handle());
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
            commands::prompt_get,
            commands::auth_prompt_respond,
            commands::prompt_host_key_respond,
            commands::prompt_choice_respond,
            commands::prompt_secret_respond,
            commands::prompt_copy_secret,
            commands::prompt_focus,
            commands::prompt_forgot_password,
            commands::clipboard_read_text,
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
            commands::sync_pair,
            commands::sync_join,
            commands::sync_remove_snapshot,
            commands::sync_leave,
            commands::device_revoke,
            commands::device_rename,
            commands::import_scan,
            commands::import_apply,
            commands::hosts_import_file,
            commands::hosts_export_file,
            commands::backup_export,
            commands::backup_import,
            commands::onboarding_done,
            updates::update_status,
            updates::update_check,
            updates::update_install
        ])
        .run(tauri::generate_context!())
        .expect("error while running Watermelon");
}
