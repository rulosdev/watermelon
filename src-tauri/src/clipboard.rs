//! Copies secrets (a recovery key, a pairing code) through the native clipboard instead of
//! the webview's, so the copy can be marked as sensitive and taken back. Also reads text for
//! pasting into a terminal: WebKitGTK refuses the webview's own reader
//! (`navigator.clipboard.readText`).
//!
//! On Linux the copy offers the text plus `x-kde-passwordManagerHint: secret`, which tells
//! Klipper (and the clipboard managers that follow it) to keep it out of their history.
//! After the configured time it is cleared, but only if the clipboard is still ours:
//! whatever the user copied since is left alone.

use tauri::AppHandle;
use wm_core::error::{Error, Result};
use zeroize::Zeroizing;

/// Copies `secret`; clears it after `clear_after_secs` (0: never) if still ours.
pub async fn copy_secret(app: &AppHandle, secret: Zeroizing<String>, clear_after_secs: u32) -> Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // GTK only runs on the main thread.
    app.run_on_main_thread(move || {
        let _ = tx.send(imp::copy(secret, clear_after_secs));
    })
    .map_err(|e| Error::Other(e.to_string()))?;
    rx.await.map_err(|_| Error::Other("the clipboard did not answer".into()))?
}

/// The clipboard's text, if it holds any.
pub async fn read_text(app: &AppHandle) -> Result<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // GTK only runs on the main thread; the text arrives in a callback.
    app.run_on_main_thread(move || imp::read_text(move |text| {
        let _ = tx.send(text);
    }))
    .map_err(|e| Error::Other(e.to_string()))?;
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
        Ok(Ok(text)) => Ok(text),
        _ => Err(Error::Other("The clipboard did not answer".into())),
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::cell::Cell;
    use std::rc::Rc;

    use gtk::{gdk, glib};
    use wm_core::error::{Error, Result};
    use zeroize::Zeroizing;

    const TEXT: u32 = 0;
    const HINT: u32 = 1;
    const HINT_TARGET: &str = "x-kde-passwordManagerHint";

    /// Set to false when GTK drops our data, which it does when another program (or a
    /// later copy) takes the clipboard, or when we clear it.
    struct Owned(Rc<Cell<bool>>);

    impl Drop for Owned {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    pub fn copy(secret: Zeroizing<String>, clear_after_secs: u32) -> Result<()> {
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        let targets = [
            gtk::TargetEntry::new("UTF8_STRING", gtk::TargetFlags::empty(), TEXT),
            gtk::TargetEntry::new("text/plain;charset=utf-8", gtk::TargetFlags::empty(), TEXT),
            gtk::TargetEntry::new(HINT_TARGET, gtk::TargetFlags::empty(), HINT),
        ];
        let owned = Rc::new(Cell::new(true));
        let guard = Owned(owned.clone());
        // The secret lives in this closure, in a Zeroizing string: GTK drops the closure
        // (wiping it) as soon as the clipboard is no longer ours.
        let ok = clipboard.set_with_data(&targets, move |_, data, info| {
            let _ours = &guard;
            if info == HINT {
                data.set(&data.target(), 8, b"secret");
            } else {
                data.set_text(&secret);
            }
        });
        if !ok {
            return Err(Error::Other("The clipboard is not available".into()));
        }
        if clear_after_secs > 0 {
            glib::timeout_add_seconds_local_once(clear_after_secs, move || {
                if owned.get() {
                    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).clear();
                }
            });
        }
        Ok(())
    }

    /// Asks the owner of the clipboard for its text; `done` gets it (None: no text).
    pub fn read_text(done: impl FnOnce(Option<String>) + 'static) {
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).request_text(move |_, text| done(text.map(str::to_string)));
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use wm_core::error::{Error, Result};
    use zeroize::Zeroizing;

    pub fn copy(_secret: Zeroizing<String>, _clear_after_secs: u32) -> Result<()> {
        Err(Error::Other("Copying secrets isn't supported on this system yet".into()))
    }

    pub fn read_text(done: impl FnOnce(Option<String>) + 'static) {
        done(None);
    }
}
