//! Copies secrets (a recovery key, a pairing code) through the native clipboard instead of
//! the webview's, so the copy can be marked as sensitive and taken back. Also reads text for
//! pasting into a terminal: WebKitGTK refuses the webview's own reader
//! (`navigator.clipboard.readText`).
//!
//! On Linux the copy offers the text plus `x-kde-passwordManagerHint: secret`, which tells
//! Klipper (and the clipboard managers that follow it) to keep it out of their history.
//! On Windows it goes with the formats that keep it out of the clipboard history (Win+V),
//! the cloud clipboard and clipboard monitors. After the configured time it is cleared,
//! but only if the clipboard is still ours: whatever the user copied since is left alone.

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

#[cfg(windows)]
mod imp {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    use wm_core::error::{Error, Result};
    use zeroize::Zeroizing;

    /// The clipboard, open on this thread until dropped.
    struct Open;

    impl Open {
        /// Another program may hold it for a moment: a few tries.
        fn new() -> Option<Open> {
            for _ in 0..10 {
                // SAFETY: no owner window: the clipboard opens for this thread.
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Some(Open);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: `new` opened it on this thread.
            unsafe { CloseClipboard() };
        }
    }

    fn format(name: &str) -> u32 {
        let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `w` is NUL-terminated and outlives the call.
        unsafe { RegisterClipboardFormatW(w.as_ptr()) }
    }

    /// Sets `bytes` as `format` on the clipboard, which this thread has open. The
    /// clipboard owns the memory once it is set.
    fn put(_open: &Open, format: u32, bytes: &[u8]) -> bool {
        // SAFETY: the memory is allocated, filled within its size and handed over here;
        // it is freed only when the clipboard did not take it.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
            if mem.is_null() {
                return false;
            }
            let p = GlobalLock(mem).cast::<u8>();
            if p.is_null() {
                GlobalFree(mem);
                return false;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(mem);
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return false;
            }
        }
        true
    }

    pub fn copy(secret: Zeroizing<String>, clear_after_secs: u32) -> Result<()> {
        let text: Zeroizing<Vec<u8>> = Zeroizing::new(secret.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect());
        let set = {
            let Some(open) = Open::new() else { return Err(Error::Other("The clipboard is busy".into())) };
            let no = 0u32.to_le_bytes();
            // SAFETY: the clipboard is open on this thread.
            let emptied = unsafe { EmptyClipboard() } != 0;
            // The markers go first: without them the text isn't put there at all.
            emptied
                && put(&open, format("ExcludeClipboardContentFromMonitorProcessing"), &no)
                && put(&open, format("CanIncludeInClipboardHistory"), &no)
                && put(&open, format("CanUploadToCloudClipboard"), &no)
                && put(&open, u32::from(CF_UNICODETEXT), &text)
        };
        if !set {
            return Err(Error::Other("The clipboard is not available".into()));
        }
        // SAFETY: no preconditions.
        let ours = unsafe { GetClipboardSequenceNumber() };
        if clear_after_secs > 0 {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(clear_after_secs.into()));
                let Some(_open) = Open::new() else { return };
                // Any later copy, ours or another program's, changed the number.
                // SAFETY: the clipboard is open on this thread.
                unsafe {
                    if GetClipboardSequenceNumber() == ours {
                        EmptyClipboard();
                    }
                }
            });
        }
        Ok(())
    }

    /// The clipboard's text; `done` gets it (None: no text).
    pub fn read_text(done: impl FnOnce(Option<String>) + 'static) {
        done(text());
    }

    fn text() -> Option<String> {
        let _open = Open::new()?;
        // SAFETY: the clipboard is open on this thread; its memory is only read, while
        // locked and within its size.
        unsafe {
            let mem = GetClipboardData(u32::from(CF_UNICODETEXT));
            if mem.is_null() {
                return None;
            }
            let p = GlobalLock(mem).cast::<u16>();
            if p.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(p, GlobalSize(mem) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let s = String::from_utf16_lossy(&units[..end]);
            GlobalUnlock(mem);
            Some(s)
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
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
