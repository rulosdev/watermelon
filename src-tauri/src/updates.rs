//! Updates from the GitHub releases.
//!
//! A release build installed by the Windows installer or as an AppImage asks for
//! `latest.json` a little after it starts and then every few hours, unless Settings →
//! Security switches that off. A newer version is downloaded in the background, its
//! signature checked against the public key in tauri.conf.json, and kept until Watermelon
//! quits (then it installs, and the next start is the new version) or the user restarts
//! for it (the toast, or Settings → About). Installing checks the signature again.
//!
//! A copy installed from a .deb or .rpm is only told that a version is out, with a link to
//! it: updating those needs root, and the plugin would ask for the password in a dialog of
//! its own.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use wm_core::Core;
use wm_core::error::{Error, Result};
use wm_core::model::now_ms;

/// The release pages. A version this copy can't install links to its own.
const RELEASES: &str = "https://github.com/rulosdev/watermelon/releases";
/// How often a running app asks again.
const EVERY_MS: i64 = 6 * 3600 * 1000;
/// How soon it asks again after a check failed (offline, GitHub down).
const RETRY_MS: i64 = 3600 * 1000;
/// How often the background task looks at the clock. A computer that slept through the
/// hours between checks asks soon after it wakes up.
const TICK: Duration = Duration::from_secs(10 * 60);
/// The first check waits a little: the network may still be coming up, and starting
/// should stay quick.
const FIRST: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Downloaded and installed from here (the Windows installer, an AppImage).
    Install,
    /// Only announced, with a link (a .deb or .rpm).
    Link,
}

/// How this copy is updated. None in debug builds, and for a binary none of our installers
/// made (a plain `cargo build`, an MSI).
fn kind() -> Option<Kind> {
    if cfg!(debug_assertions) {
        return None;
    }
    match tauri::utils::platform::bundle_type()? {
        BundleType::Nsis | BundleType::AppImage => Some(Kind::Install),
        BundleType::Deb | BundleType::Rpm => Some(Kind::Link),
        _ => None,
    }
}

/// Where updates stand, for the UI (`update_status` and the `wm-update` event).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// "off": this copy isn't updated from here (a debug build, a plain binary);
    /// "idle": not asked yet; "checking"; "current": this is the newest version;
    /// "downloading"; "ready": downloaded and verified, quitting or a restart installs it;
    /// "available": a newer version is out, to get from its page (a .deb or .rpm);
    /// "failed": the last check or install failed (`error`).
    pub state: &'static str,
    /// This copy's version.
    pub current: String,
    /// The newer version, when there is one.
    pub version: Option<String>,
    /// Its release notes.
    pub notes: Option<String>,
    /// Its release page.
    pub url: Option<String>,
    pub error: Option<String>,
    /// When the last check ended (ms).
    pub checked_at: Option<i64>,
}

/// The app's update state.
pub struct Updates {
    status: Mutex<UpdateStatus>,
    /// The verified download (saved in `file`) until a restart installs it.
    ready: Mutex<Option<Update>>,
    file: PathBuf,
    /// One check at a time.
    running: tokio::sync::Mutex<()>,
}

impl Updates {
    /// `current`: this copy's version. `data_dir`: the app's own folder, not a profile's.
    pub fn new(current: String, data_dir: &Path) -> Self {
        let file = data_dir.join("update.download");
        // left by an earlier run, which either installed it or quit without it
        let _ = std::fs::remove_file(&file);
        let state = if kind().is_some() { "idle" } else { "off" };
        let status = UpdateStatus { state, current, version: None, notes: None, url: None, error: None, checked_at: None };
        Updates { status: Mutex::new(status), ready: Mutex::new(None), file, running: tokio::sync::Mutex::new(()) }
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Changes the status and tells the main window.
    fn set(&self, app: &AppHandle, change: impl FnOnce(&mut UpdateStatus)) {
        let now = {
            let mut s = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            change(&mut s);
            s.clone()
        };
        let _ = app.emit_to("main", "wm-update", &now);
    }

    fn ready(&self) -> std::sync::MutexGuard<'_, Option<Update>> {
        self.ready.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn other(e: impl std::fmt::Display) -> Error {
    Error::Other(e.to_string())
}

/// Asks for a newer version and, when this copy can install it, downloads it. A check
/// already running is not started twice: the caller gets the status as it is.
pub async fn check(app: &AppHandle, core: &Arc<Core>) -> UpdateStatus {
    let me = app.state::<Updates>();
    let Some(kind) = kind() else { return me.status() };
    let Ok(_one) = me.running.try_lock() else { return me.status() };
    me.set(app, |s| {
        s.state = "checking";
        s.error = None;
    });
    let result = find(app, core, kind, &me).await;
    let waiting = me.ready().as_ref().map(|u| (u.version.clone(), u.body.clone()));
    me.set(app, |s| {
        s.checked_at = Some(now_ms());
        match (result, waiting) {
            (Ok(()), _) => {}
            // a download that was verified earlier is still good
            (Err(_), Some((version, notes))) => {
                s.state = "ready";
                s.url = Some(format!("{RELEASES}/tag/v{version}"));
                s.version = Some(version);
                s.notes = notes;
            }
            (Err(e), None) => {
                s.state = "failed";
                s.error = Some(e.to_string());
            }
        }
    });
    me.status()
}

async fn find(app: &AppHandle, core: &Arc<Core>, kind: Kind, me: &Updates) -> Result<()> {
    let updater = app.updater_builder().on_before_exit(before_exit(app, core)).build().map_err(other)?;
    let Some(update) = updater.check().await.map_err(other)? else {
        *me.ready() = None;
        let _ = std::fs::remove_file(&me.file);
        me.set(app, |s| {
            s.state = "current";
            s.version = None;
            s.notes = None;
            s.url = None;
        });
        return Ok(());
    };
    let version = update.version.clone();
    let notes = update.body.clone();
    let url = format!("{RELEASES}/tag/v{version}");
    let found = |s: &mut UpdateStatus, state: &'static str| {
        s.state = state;
        s.version = Some(version.clone());
        s.notes = notes.clone();
        s.url = Some(url.clone());
    };
    if kind == Kind::Link {
        me.set(app, |s| found(s, "available"));
        return Ok(());
    }
    if me.ready().as_ref().is_some_and(|u| u.version == version) {
        me.set(app, |s| found(s, "ready"));
        return Ok(());
    }
    me.set(app, |s| found(s, "downloading"));
    // checks the signature, and that it was made for this version
    let bytes = update.download(|_, _| {}, || {}).await.map_err(other)?;
    *me.ready() = None;
    let file = me.file.clone();
    tokio::task::spawn_blocking(move || wm_core::paths::write_private(&file, &bytes)).await.map_err(other)?.map_err(other)?;
    *me.ready() = Some(update);
    me.set(app, |s| found(s, "ready"));
    Ok(())
}

/// Ends every session before the process goes away, and lets the new version start as the
/// only copy. Runs on a blocking thread.
fn shut_down(app: &AppHandle, core: &Arc<Core>) {
    let core = core.clone();
    // Disconnecting can hang on a dead network: it doesn't hold the update back.
    tauri::async_runtime::block_on(async move {
        let _ = tokio::time::timeout(Duration::from_secs(3), core.close_everything()).await;
    });
    tauri_plugin_single_instance::destroy(app);
}

/// What the Windows installer runs right before it takes over and this process exits.
fn before_exit(app: &AppHandle, core: &Arc<Core>) -> impl Fn() + Send + Sync + 'static {
    let (app, core) = (app.clone(), core.clone());
    move || shut_down(&app, &core)
}

/// Installs the update that is ready and starts the new version. On Windows the installer
/// takes over: this process ends inside `Update::install`, once `before_exit` has run.
pub async fn install(app: AppHandle, core: Arc<Core>) -> Result<()> {
    let me = app.state::<Updates>();
    let Some(update) = me.ready().take() else {
        return Err(Error::Other("No update is ready to install".into()));
    };
    let file = me.file.clone();
    let handle = app.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        let bytes = std::fs::read(&file).map_err(other)?;
        let _ = std::fs::remove_file(&file);
        // checks the signature again first
        update.install(&bytes).map_err(other)?;
        // an AppImage: the file was replaced, start the new one
        shut_down(&handle, &core);
        handle.request_restart();
        Ok(())
    })
    .await
    .map_err(other)
    .and_then(|r| r);
    if let Err(e) = &result {
        me.set(&app, |s| {
            s.state = "failed";
            s.error = Some(e.to_string());
        });
    }
    result
}

/// Set when the app quits only to start again (switching profiles): an update installed on
/// the way out then starts the app again too.
static RESTARTING: AtomicBool = AtomicBool::new(false);

pub fn quitting_to_restart() {
    RESTARTING.store(true, Ordering::Relaxed);
}

/// Quitting with an update ready installs it: the next start is the new version. Runs
/// once the main window is gone and every session is closed. On Windows the installer
/// takes over and this process ends here.
pub fn install_on_quit(app: &AppHandle) {
    let me = app.state::<Updates>();
    let Some(update) = me.ready().take() else { return };
    let Ok(bytes) = std::fs::read(&me.file) else { return };
    let _ = std::fs::remove_file(&me.file);
    // checks the signature again first
    if let Err(e) = update.restart_after_install(RESTARTING.load(Ordering::Relaxed)).install(&bytes) {
        log::warn!("could not install the update on quit: {e}");
    }
}

/// Checks a little after the start and then every few hours, while Settings → Security
/// allows it.
pub fn spawn(app: AppHandle, core: Arc<Core>) {
    if kind().is_none() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST).await;
        loop {
            let s = app.state::<Updates>().status();
            let wait = if s.state == "failed" { RETRY_MS } else { EVERY_MS };
            let due = s.checked_at.is_none_or(|t| now_ms() - t >= wait);
            if due && core.settings().security.check_updates {
                check(&app, &core).await;
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

// ------------------------------------------------------------------ commands

#[tauri::command]
pub fn update_status(app: AppHandle) -> UpdateStatus {
    app.state::<Updates>().status()
}

/// "Check now" in Settings → About: runs even when the automatic check is off.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> UpdateStatus {
    let core = app.state::<crate::commands::App>().core.clone();
    check(&app, &core).await
}

#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<()> {
    let core = app.state::<crate::commands::App>().core.clone();
    install(app, core).await
}
