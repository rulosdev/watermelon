//! Where Watermelon keeps its files. `WATERMELON_HOME` overrides everything (tests, portable mode).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
}

impl Paths {
    pub fn detect() -> Self {
        if let Some(home) = std::env::var_os("WATERMELON_HOME") {
            let base = PathBuf::from(home);
            return Paths { data_dir: base.join("data"), config_dir: base.join("config") };
        }
        let dirs = directories::ProjectDirs::from("dev", "watermelon", "watermelon");
        match dirs {
            Some(d) => Paths { data_dir: d.data_dir().to_path_buf(), config_dir: d.config_dir().to_path_buf() },
            None => {
                let base = std::env::temp_dir().join("watermelon");
                Paths { data_dir: base.join("data"), config_dir: base.join("config") }
            }
        }
    }

    pub fn at(base: &Path) -> Self {
        Paths { data_dir: base.join("data"), config_dir: base.join("config") }
    }

    pub fn vault(&self) -> PathBuf {
        self.data_dir.join("vault.wmv")
    }

    pub fn settings(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    /// Held (advisory lock) by the one process allowed to write this profile's vault and
    /// settings.
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("vault.lock")
    }

    /// Private scratch space (attachments, files opened with other apps). 0700.
    pub fn private_tmp(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [&self.data_dir, &self.config_dir, &self.private_tmp()] {
            std::fs::create_dir_all(d)?;
            restrict_dir(d)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub fn restrict_dir(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub fn restrict_dir(_p: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Takes the exclusive advisory lock on `path` without waiting. Kept while the returned
/// file stays open (the system drops it when the process ends).
pub fn try_lock_exclusive(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path)?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "locked by another process")),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Writes a file atomically (temp + fsync + rename) with owner-only permissions.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    // Unique per process, per call and per thread: concurrent writers never share a temp file.
    let unique = format!("{}-{}-{:08x}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed), u32::from_le_bytes(crate::crypto::random_bytes::<4>()));
    let tmp = dir.join(format!(".{}.tmp-{unique}", path.file_name().and_then(|n| n.to_str()).unwrap_or("file")));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        let written = f.write_all(data).and_then(|_| f.sync_all());
        if let Err(e) = written {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// `path` as people write it. On Windows, `canonicalize` gives `\\?\C:\…` and
/// `\\?\UNC\server\…`: the prefix goes when the plain form names the same file (short
/// enough, plain names only). Anything else comes back as it is.
#[cfg(windows)]
pub fn plain(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let Some(rest) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) else { return path.to_path_buf() };
    let candidate = PathBuf::from(match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => rest.to_string(),
    });
    let mut parts = candidate.components();
    let drive_or_share = matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..)));
    let names_ok = parts.all(|c| match c {
        Component::RootDir => true,
        Component::Normal(n) => n.to_str().is_some_and(crate::sanitize::is_safe_component),
        _ => false,
    });
    if drive_or_share && names_ok && candidate.as_os_str().len() < 260 { candidate } else { path.to_path_buf() }
}

#[cfg(not(windows))]
pub fn plain(path: &Path) -> PathBuf {
    path.to_path_buf()
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("/"))
}

/// `path` in a form two spellings of one file share, to compare paths (never to open
/// one): a leading `~/` is the home folder, and on Windows `/` and `\` are the same
/// separator and letter case doesn't count. ssh_config's `IdentityFile ~/.ssh/id` reads
/// as `C:\Users\me\.ssh/id` there, while the key found on disk is `C:\Users\me\.ssh\id`.
pub fn same_file_key(path: &str) -> String {
    let tilde = path.strip_prefix("~/").or_else(|| if cfg!(windows) { path.strip_prefix(r"~\") } else { None });
    let full = match tilde {
        Some(rest) => home_dir().join(rest),
        None => PathBuf::from(path),
    };
    let normal: PathBuf = plain(&full).components().collect();
    let key = normal.to_string_lossy().into_owned();
    if cfg!(windows) { key.to_lowercase() } else { key }
}

#[cfg(test)]
mod same_file_tests {
    use super::{home_dir, same_file_key};

    #[test]
    fn tilde_and_separators_name_the_same_file() {
        let on_disk = home_dir().join(".ssh").join("id_prisma");
        assert_eq!(same_file_key("~/.ssh/id_prisma"), same_file_key(&on_disk.to_string_lossy()));
        assert_eq!(same_file_key(&home_dir().join(".ssh/id_prisma").to_string_lossy()), same_file_key(&on_disk.to_string_lossy()));
        assert_eq!(same_file_key("/keys//team/./id"), same_file_key("/keys/team/id"));
        assert_ne!(same_file_key("~/.ssh/id_prisma"), same_file_key("~/.ssh/id_prisma.old"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_match_whatever_the_slash_or_case() {
        let key = same_file_key(r"C:\Users\me\.ssh\id_prisma");
        for same in [r"C:\Users\me\.ssh/id_prisma", "C:/Users/me/.ssh/id_prisma", r"c:\users\ME\.ssh\ID_PRISMA", r"\\?\C:\Users\me\.ssh\id_prisma"] {
            assert_eq!(same_file_key(same), key, "{same}");
        }
        assert_eq!(same_file_key(r"~\.ssh\id_prisma"), same_file_key("~/.ssh/id_prisma"));
        assert_ne!(same_file_key(r"D:\Users\me\.ssh\id_prisma"), key);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::path::Path;

    use super::plain;

    #[test]
    fn plain_paths_lose_the_verbatim_prefix_only_when_they_mean_the_same() {
        assert_eq!(plain(Path::new(r"\\?\C:\Users\me\file.txt")), Path::new(r"C:\Users\me\file.txt"));
        assert_eq!(plain(Path::new(r"\\?\UNC\server\share\dir")), Path::new(r"\\server\share\dir"));
        assert_eq!(plain(Path::new(r"C:\already\plain")), Path::new(r"C:\already\plain"));
        // without the prefix Windows would read these as another file (or a device)
        for kept in [r"\\?\C:\dir\con", r"\\?\C:\dir\trailing.", r"\\?\C:\a\..\b", r"\\?\GLOBALROOT\Device\x"] {
            assert_eq!(plain(Path::new(kept)), Path::new(kept), "{kept}");
        }
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(plain(Path::new(&long)), Path::new(&long));
    }
}
