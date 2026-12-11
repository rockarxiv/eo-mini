//! Where EO Mini keeps its files outside the repository.
//!
//! - The config folder (`~/.config/eom`, or `$XDG_CONFIG_HOME/eom`) holds the
//!   path `eom install` recorded, which the plugin's shim reads.
//! - The data folder (the OS user data folder, then `eom`) holds one folder per
//!   project with its SQLite store. Folders are `0700`, the store `0600`.
//!
//! `EOM_CONFIG_DIR` and `EOM_DATA_DIR` override both, for tests and unusual setups.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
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
    let base = dirs::data_dir().ok_or_else(|| anyhow!("can't find your data folder"))?;
    Ok(base.join("eom"))
}

/// The folder holding every project's store.
pub fn projects_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("projects"))
}

/// The folder for one project: its id plus a hash of the real path of the git
/// common directory, so two clones of one repository don't share state (plan §3).
pub fn project_data_dir(project_id: &str, git_common_dir: &Path) -> Result<PathBuf> {
    let real = fs::canonicalize(git_common_dir).unwrap_or_else(|_| git_common_dir.to_path_buf());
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
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("can't set permissions on {}", dir.display()))?;
    Ok(())
}

/// Writes a file, replacing it atomically.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp-eom");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)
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
