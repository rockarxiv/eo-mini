//! Where EO Mini keeps its files outside the repository.
//!
//! - The config folder (`~/.config/eom`, or `$XDG_CONFIG_HOME/eom`) holds the
//!   path `eom install` recorded, which the plugin's shim reads.
//! - The data folder (the OS user data folder, then `eom`) holds one folder per
//!   project with its SQLite store. Folders are `0700`, the store `0600`. On
//!   Windows that's the local (not roaming) app data folder, and the folders
//!   allow only this account (`crate::win::make_private`).
//!
//! `EOM_CONFIG_DIR` and `EOM_DATA_DIR` override both, for tests and unusual setups.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};

/// The file, inside the config folder, that holds the installed binary's absolute path.
pub const BINARY_PATH_FILE: &str = "binary-path";

pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("EOM_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("eom"));
    }
    let home = dirs::home_dir().ok_or_else(|| anyhow!("can't find your home folder"))?;
    Ok(home.join(".config").join("eom"))
}

pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("EOM_DATA_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    // On Windows the roaming folder can be copied between machines; a store
    // and job files belong on this one.
    let base = if cfg!(windows) {
        dirs::data_local_dir()
    } else {
        dirs::data_dir()
    }
    .ok_or_else(|| anyhow!("can't find your data folder"))?;
    Ok(base.join("eom"))
}

/// The folder holding every project's store.
pub fn projects_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("projects"))
}

/// The folder for one project: its id plus a hash of the real path of the git
/// common directory, so two clones of one repository don't share state (plan §3).
pub fn project_data_dir(project_id: &str, git_common_dir: &Path) -> Result<PathBuf> {
    let real = canonical(git_common_dir).unwrap_or_else(|_| git_common_dir.to_path_buf());
    let digest = Sha256::digest(real.as_os_str().as_encoded_bytes());
    let hash: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    Ok(projects_dir()?.join(format!("{project_id}-{hash}")))
}

/// The store file for a project.
pub fn store_path(project_id: &str, git_common_dir: &Path) -> Result<PathBuf> {
    Ok(project_data_dir(project_id, git_common_dir)?.join("store.db"))
}

/// Creates a folder (and its parents) and makes the folder itself `0700`.
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    make_private(dir, 0o700)
        .with_context(|| format!("can't set permissions on {}", dir.display()))?;
    Ok(())
}

/// Lets only this account at a file or folder: `mode` on Unix (`0700`,
/// `0600`, `0755` for a binary everyone may run), and on Windows an access
/// list with this account alone, unless `mode` lets others read it, when the
/// inherited access stays.
pub fn make_private(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        if mode & 0o077 != 0 {
            return Ok(());
        }
        crate::win::make_private(path)
    }
}

/// `fs::canonicalize`, but on Windows without the `\\?\` prefix when the
/// plain form names the same place, since git, Git Bash and people read that
/// form, and it's the one EO Mini records and compares.
pub fn canonical(p: impl AsRef<Path>) -> io::Result<PathBuf> {
    let real = fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = real.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
            && !rest.starts_with("UNC\\")
            && rest.len() < 260
        {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(real)
}

/// [`canonical`] for a path that may not exist (yet, or any more): the
/// longest part of it that exists is made canonical and the rest is joined
/// back on. So `/var/x/gone` on macOS reads `/private/var/x/gone`, as the same
/// place does once it exists.
pub fn canonical_lenient(p: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = p;
    loop {
        if let Ok(real) = canonical(cur) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                cur = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Writes a file, replacing it atomically. Each writer has its own temporary
/// file, so two processes (or threads) writing the same file at once don't
/// rename each other's: the last rename wins and neither fails.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp-eom",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = fs::write(&tmp, contents).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The binary path `eom install` recorded, if any.
pub fn recorded_binary() -> Result<Option<PathBuf>> {
    let file = config_dir()?.join(BINARY_PATH_FILE);
    match fs::read_to_string(&file) {
        Ok(s) if !s.trim().is_empty() => Ok(Some(PathBuf::from(s.trim()))),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("can't read {}", file.display())),
    }
}

/// A path from `project.yaml`, with a leading `~/` meaning the home folder.
pub fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

#[cfg(test)]
mod write_atomic_tests {
    use super::*;

    #[test]
    fn writers_at_once_dont_trip_over_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("binary-path");
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        write_atomic(&file, &format!("{i}\n")).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let left: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "temporary files left behind");
        assert!(fs::read_to_string(&file).unwrap().ends_with('\n'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_missing_path_is_made_canonical_through_its_existing_part() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let gone = link.join(".eom").join("worktrees").join("APP-1");
        let want = canonical(&real).unwrap().join(".eom/worktrees/APP-1");
        assert_eq!(canonical_lenient(&gone), want);
        assert_eq!(canonical_lenient(&link), canonical(&real).unwrap());
    }
}
