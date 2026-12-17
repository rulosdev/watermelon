//! The Windows calls the core needs, each behind a safe function: the Recycle Bin,
//! keeping the machine awake during transfers, and whether WSL has a distribution.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};
use std::ptr::{null, null_mut};

/// `s` as a NUL-terminated wide string.
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

// ------------------------------------------------------------------ Recycle Bin

/// Moves `paths` to the Recycle Bin. Only a local fixed drive has one (Windows deletes
/// files on network shares and removable drives right away), so a path anywhere else
/// refuses the whole call before anything moves. A file too large for the bin makes
/// Windows ask before deleting it for good.
pub fn recycle(paths: &[String]) -> io::Result<()> {
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        let abs = crate::paths::plain(&std::path::absolute(p)?);
        std::fs::symlink_metadata(&abs)?;
        if !on_fixed_drive(&abs) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "this drive has no Recycle Bin"));
        }
        from.extend(abs.as_os_str().encode_wide());
        from.push(0);
    }
    // the list ends with an empty name
    from.push(0);
    let _com = Com::init();
    let mut op = SHFILEOPSTRUCTW {
        hwnd: null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: null_mut(),
        lpszProgressTitle: null(),
    };
    // SAFETY: `op` is fully initialized and points at `from`, a list of NUL-terminated
    // names ending with an empty one, which outlives the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(io::Error::other(format!("the Recycle Bin refused the files (error {r:#x})")));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "moving to the Recycle Bin was cancelled"));
    }
    Ok(())
}

/// Whether `p` is on a lettered local fixed drive.
fn on_fixed_drive(p: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
    let Some(Component::Prefix(prefix)) = p.components().next() else { return false };
    let letter = match prefix.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
        _ => return false,
    };
    let root = wide(OsStr::new(&format!("{}:\\", letter as char)));
    // SAFETY: `root` is a NUL-terminated path that outlives the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

/// COM on this thread while the value lives (the shell's file operations use it). A
/// thread that already has COM in another mode is left as it is.
struct Com(bool);

impl Com {
    fn init() -> Com {
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        // SAFETY: no reserved pointer; every success is balanced in `drop`.
        let hr = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        Com(hr >= 0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx of `init`, on the same thread.
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
        }
    }
}

// ------------------------------------------------------------------ keep awake

/// Keeps the machine from sleeping while it lives. Windows ties that request to the thread
/// that makes it, so a thread of its own holds it until dropped.
pub struct KeepAwake {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl KeepAwake {
    pub fn start() -> Option<KeepAwake> {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("wm-keep-awake".into())
            .spawn(move || {
                // SAFETY: only changes this thread's execution state.
                unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                // until dropped: the sender goes away
                let _ = stopped.recv();
                // SAFETY: as above, back to normal.
                unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            })
            .ok()?;
        Some(KeepAwake { stop: Some(stop), thread: Some(thread) })
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ------------------------------------------------------------------ WSL

/// Whether WSL has a default distribution for this user. `wsl.exe` is there either way,
/// and without one it only explains how to install it.
pub fn wsl_installed() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(OsStr::new(r"Software\Microsoft\Windows\CurrentVersion\Lxss"));
    let value = wide(OsStr::new("DefaultDistribution"));
    let mut size = 0u32;
    // SAFETY: both names are NUL-terminated and outlive the call; no data buffer is
    // passed, only the size is asked for.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only refusals: a real move would fill the Recycle Bin on every run.
    #[test]
    fn recycling_refuses_before_anything_moves() {
        let d = tempfile::tempdir().unwrap();
        let kept = d.path().join("kept.txt");
        std::fs::write(&kept, "x").unwrap();
        let missing = d.path().join("missing.txt");
        assert!(recycle(&[kept.display().to_string(), missing.display().to_string()]).is_err());
        assert!(kept.exists(), "one missing name refuses the whole call");
        assert!(on_fixed_drive(d.path()));
        assert!(!on_fixed_drive(Path::new(r"\\server\share\file.txt")), "network shares have no bin");
        assert!(!on_fixed_drive(Path::new(r"relative\file.txt")));
    }
}
