//! Profiles: separate vaults side by side ("Personal", "Work"), each with its own master
//! password, settings and scratch space.
//!
//! The default profile lives in the base directories, exactly where a single vault always
//! lived, so existing installs need no migration. Other profiles live under
//! `<base data>/profiles/<id>` and `<base config>/profiles/<id>`. The list and the active
//! profile are kept in `<base config>/profiles.json`, which holds names only.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, invalid};
use crate::model::{Id, new_id, now_ms};
use crate::paths::{Paths, restrict_dir, write_private};
use crate::vault;

pub const DEFAULT_ID: &str = "default";
const MAX_NAME: usize = 40;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProfileEntry {
    pub id: Id,
    pub name: String,
    pub created_at: i64,
    #[serde(default)]
    pub last_used: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    pub active: Id,
    pub profiles: Vec<ProfileEntry>,
}

/// What the UI lists.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProfileInfo {
    pub id: Id,
    pub name: String,
    pub active: bool,
    pub vault_exists: bool,
    pub created_at: i64,
    pub last_used: i64,
}

fn registry_file(base: &Paths) -> std::path::PathBuf {
    base.config_dir.join("profiles.json")
}

fn default_registry() -> Registry {
    Registry {
        active: DEFAULT_ID.into(),
        profiles: vec![ProfileEntry { id: DEFAULT_ID.into(), name: "Default".into(), created_at: now_ms(), last_used: 0 }],
    }
}

/// Never fails: a missing or damaged list falls back to the default profile alone, so
/// the app always starts. The default entry is always present.
pub fn load(base: &Paths) -> Registry {
    let mut reg: Registry = std::fs::read(registry_file(base))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(default_registry);
    if !reg.profiles.iter().any(|p| p.id == DEFAULT_ID) {
        reg.profiles.insert(0, default_registry().profiles.remove(0));
    }
    if !reg.profiles.iter().any(|p| p.id == reg.active) {
        reg.active = DEFAULT_ID.into();
    }
    reg
}

fn save(base: &Paths, reg: &Registry) -> Result<()> {
    write_private(&registry_file(base), &serde_json::to_vec_pretty(reg)?)?;
    Ok(())
}

/// Where a profile keeps its files. Only ids from the registry reach here, and ours are
/// UUIDs, but anything that could leave the profiles folder is refused anyway.
pub fn paths_for(base: &Paths, id: &str) -> Result<Paths> {
    if id == DEFAULT_ID {
        return Ok(base.clone());
    }
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(invalid("Bad profile id"));
    }
    Ok(Paths { data_dir: base.data_dir.join("profiles").join(id), config_dir: base.config_dir.join("profiles").join(id) })
}

/// The profile to open at startup, and its paths.
pub fn active(base: &Paths) -> (ProfileEntry, Paths) {
    let reg = load(base);
    let entry = reg.profiles.iter().find(|p| p.id == reg.active).cloned().unwrap_or_else(|| reg.profiles[0].clone());
    let paths = paths_for(base, &entry.id).unwrap_or_else(|_| base.clone());
    (entry, paths)
}

pub fn list(base: &Paths) -> Vec<ProfileInfo> {
    let reg = load(base);
    reg.profiles
        .iter()
        .map(|p| ProfileInfo {
            id: p.id.clone(),
            name: p.name.clone(),
            active: p.id == reg.active,
            vault_exists: paths_for(base, &p.id).map(|x| vault::exists(&x.vault())).unwrap_or(false),
            created_at: p.created_at,
            last_used: p.last_used,
        })
        .collect()
}

fn clean_name(reg: &Registry, name: &str, except: Option<&str>) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(invalid("Give the profile a name"));
    }
    if name.chars().count() > MAX_NAME {
        return Err(invalid(format!("Keep the name under {MAX_NAME} characters")));
    }
    if reg.profiles.iter().any(|p| Some(p.id.as_str()) != except && p.name.eq_ignore_ascii_case(&name)) {
        return Err(invalid("There is already a profile with that name"));
    }
    Ok(name)
}

fn info(base: &Paths, reg: &Registry, id: &str) -> Result<ProfileInfo> {
    list(base).into_iter().find(|p| p.id == id).ok_or_else(|| Error::NotFound(format!("Profile {id}")))
        .map(|mut p| {
            p.active = p.id == reg.active;
            p
        })
}

/// A new, empty profile (its vault is created when it is first opened).
pub fn create(base: &Paths, name: &str) -> Result<ProfileInfo> {
    let mut reg = load(base);
    let name = clean_name(&reg, name, None)?;
    let id = new_id();
    paths_for(base, &id)?.ensure()?;
    reg.profiles.push(ProfileEntry { id: id.clone(), name, created_at: now_ms(), last_used: 0 });
    save(base, &reg)?;
    info(base, &reg, &id)
}

pub fn rename(base: &Paths, id: &str, name: &str) -> Result<ProfileInfo> {
    let mut reg = load(base);
    let name = clean_name(&reg, name, Some(id))?;
    let p = reg.profiles.iter_mut().find(|p| p.id == id).ok_or_else(|| Error::NotFound("Profile".into()))?;
    p.name = name;
    save(base, &reg)?;
    info(base, &reg, id)
}

/// Makes `id` the profile the next start opens.
pub fn set_active(base: &Paths, id: &str) -> Result<()> {
    let mut reg = load(base);
    let p = reg.profiles.iter_mut().find(|p| p.id == id).ok_or_else(|| Error::NotFound("Profile".into()))?;
    p.last_used = now_ms();
    reg.active = id.into();
    save(base, &reg)
}

/// Takes a profile off the list and returns the folders that held it, for the caller to
/// move to the trash. The default profile and the open one can't be removed.
pub fn remove(base: &Paths, id: &str) -> Result<Vec<std::path::PathBuf>> {
    if id == DEFAULT_ID {
        return Err(invalid("The default profile can't be removed"));
    }
    let mut reg = load(base);
    if reg.active == id {
        return Err(invalid("Switch to another profile before removing this one"));
    }
    let before = reg.profiles.len();
    reg.profiles.retain(|p| p.id != id);
    if reg.profiles.len() == before {
        return Err(Error::NotFound("Profile".into()));
    }
    let paths = paths_for(base, id)?;
    save(base, &reg)?;
    Ok([paths.data_dir, paths.config_dir].into_iter().filter(|p| p.exists()).collect())
}

/// "Forgot the password, start over": the locked vault of profile `from` moves, untouched,
/// into a new profile named after it, and `from` is left without a vault so a new one can
/// be created. Nothing is deleted: if the password comes back, that profile still opens.
/// Settings are copied along so the archived profile looks the same.
pub fn archive_vault(base: &Paths, from: &str, today: &str) -> Result<ProfileInfo> {
    let mut reg = load(base);
    let src_entry = reg.profiles.iter().find(|p| p.id == from).cloned().ok_or_else(|| Error::NotFound("Profile".into()))?;
    let src = paths_for(base, from)?;
    if !vault::exists(&src.vault()) {
        return Err(Error::NoVault);
    }
    let mut name = format!("{} (archived {today})", src_entry.name);
    for n in 2.. {
        if !reg.profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
            break;
        }
        name = format!("{} (archived {today}, {n})", src_entry.name);
    }
    let id = new_id();
    let dst = paths_for(base, &id)?;
    dst.ensure()?;
    if let Ok(settings) = std::fs::read(src.settings()) {
        write_private(&dst.settings(), &settings)?;
    }
    move_file(&src.vault(), &dst.vault())?;
    reg.profiles.push(ProfileEntry { id: id.clone(), name: name.chars().take(MAX_NAME + 30).collect(), created_at: now_ms(), last_used: 0 });
    if let Err(e) = save(base, &reg) {
        // put the vault back rather than leave it in a folder nobody lists
        let _ = move_file(&dst.vault(), &src.vault());
        return Err(e);
    }
    info(base, &reg, &id)
}

fn move_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
        restrict_dir(dir)?;
    }
    if std::fs::rename(from, to).is_err() {
        // across filesystems: copy, sync, then remove the original
        let bytes = std::fs::read(from)?;
        write_private(to, &bytes)?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KdfParams;
    use crate::model::VaultData;

    #[test]
    fn default_profile_keeps_the_old_layout() {
        let dir = tempfile::tempdir().unwrap();
        let base = Paths::at(dir.path());
        let (entry, paths) = active(&base);
        assert_eq!(entry.id, DEFAULT_ID);
        assert_eq!(paths.vault(), base.vault(), "existing vaults open as the default profile");
        assert_eq!(list(&base).len(), 1);
        // a damaged list still starts the app on the default profile
        std::fs::create_dir_all(&base.config_dir).unwrap();
        std::fs::write(registry_file(&base), b"{oops").unwrap();
        assert_eq!(active(&base).0.id, DEFAULT_ID);
    }

    #[test]
    fn create_switch_rename_remove() {
        let dir = tempfile::tempdir().unwrap();
        let base = Paths::at(dir.path());
        let work = create(&base, "  Work   stuff ").unwrap();
        assert_eq!(work.name, "Work stuff");
        assert!(!work.active && !work.vault_exists);
        assert!(create(&base, "work STUFF").is_err(), "names are unique, ignoring case");
        assert!(create(&base, "").is_err());
        assert!(create(&base, &"x".repeat(MAX_NAME + 1)).is_err());

        set_active(&base, &work.id).unwrap();
        let (entry, paths) = active(&base);
        assert_eq!(entry.id, work.id);
        assert!(paths.vault().starts_with(dir.path().join("data").join("profiles")));
        assert_ne!(paths.settings(), base.settings());

        assert_eq!(rename(&base, &work.id, "Job").unwrap().name, "Job");
        assert!(rename(&base, DEFAULT_ID, "job").is_err());
        assert!(remove(&base, &work.id).is_err(), "the open profile stays");
        assert!(remove(&base, DEFAULT_ID).is_err());
        set_active(&base, DEFAULT_ID).unwrap();
        let folders = remove(&base, &work.id).unwrap();
        assert_eq!(folders.len(), 2);
        assert_eq!(list(&base).len(), 1);
        assert!(set_active(&base, &work.id).is_err());
    }

    #[test]
    fn bad_ids_never_reach_the_filesystem() {
        let base = Paths::at(Path::new("/tmp/wm-profiles-test"));
        for id in ["../x", "a/b", "", ".", "x y"] {
            assert!(paths_for(&base, id).is_err(), "{id:?}");
        }
    }

    #[test]
    fn start_over_archives_the_vault_as_a_profile() {
        let dir = tempfile::tempdir().unwrap();
        let base = Paths::at(dir.path());
        base.ensure().unwrap();
        assert!(matches!(archive_vault(&base, DEFAULT_ID, "2026-11-25"), Err(Error::NoVault)));
        vault::create_with(&base.vault(), "forgotten pw", &VaultData::default(), KdfParams::fast()).unwrap();
        std::fs::write(base.settings(), br##"{"accent":"#123456"}"##).unwrap();

        let archived = archive_vault(&base, DEFAULT_ID, "2026-11-25").unwrap();
        assert_eq!(archived.name, "Default (archived 2026-11-25)");
        assert!(archived.vault_exists && !archived.active);
        assert!(!vault::exists(&base.vault()), "the current profile can make a new vault");
        let moved = paths_for(&base, &archived.id).unwrap();
        assert!(vault::unlock(&moved.vault(), "forgotten pw").is_ok(), "the old vault still opens");
        assert_eq!(std::fs::read(moved.settings()).unwrap(), br##"{"accent":"#123456"}"##);
        assert_eq!(active(&base).0.id, DEFAULT_ID);

        // a second start over on the same day gets its own name
        vault::create_with(&base.vault(), "another pw", &VaultData::default(), KdfParams::fast()).unwrap();
        let again = archive_vault(&base, DEFAULT_ID, "2026-11-25").unwrap();
        assert_eq!(again.name, "Default (archived 2026-11-25, 2)");
        assert_eq!(list(&base).len(), 3);
    }
}
