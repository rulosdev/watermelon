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

/// Writes a file atomically (temp + fsync + rename) with owner-only permissions.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp-{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("file"), std::process::id()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("/"))
}
