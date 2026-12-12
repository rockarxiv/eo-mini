//! The shell that runs a project's setup and test commands, and finding
//! programs on `PATH`.
//!
//! On Unix that's `sh`. On Windows it's the `sh` that comes with Git for
//! Windows (EO Mini needs git anyway), so a command line in
//! `eom/project.yaml` means the same thing on every machine: `EOM_SH` names
//! it outright, else it's found beside `git`, on `PATH`, or where Git for
//! Windows installs by default.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

/// A command that runs `script` with `sh -c`. Its folder, environment and
/// stdio are the caller's to set.
pub fn command(script: &str) -> Result<Command> {
    let mut c = Command::new(sh()?);
    c.arg("-c").arg(script);
    Ok(c)
}

/// The `sh` program.
pub fn sh() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
        if let Some(p) = std::env::var_os("EOM_SH").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(p));
        }
        FOUND.get_or_init(windows_sh).clone().ok_or_else(|| {
            anyhow::anyhow!(
                "can't find Git for Windows' sh, which runs the setup and test commands; install Git for Windows (git-scm.com), or set EOM_SH to its bin\\sh.exe"
            )
        })
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from("sh"))
    }
}

/// Git for Windows' `bin\sh.exe`, which sets up `PATH` for the Unix tools
/// before it runs the shell: beside the `git` on `PATH`, then on `PATH`, then
/// in the usual install folders.
#[cfg(windows)]
fn windows_sh() -> Option<PathBuf> {
    let from_git = which("git").and_then(|git| {
        let dir = git.parent()?.to_path_buf();
        // git.exe is in <root>\cmd, <root>\bin or <root>\mingw64\bin.
        [dir.parent(), dir.parent().and_then(Path::parent)]
            .into_iter()
            .flatten()
            .map(|root| root.join("bin").join("sh.exe"))
            .find(|p| p.is_file())
    });
    from_git.or_else(|| which("sh")).or_else(|| {
        ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .flat_map(|base| {
                [
                    base.join("Git").join("bin").join("sh.exe"),
                    base.join("Programs").join("Git").join("bin").join("sh.exe"),
                ]
            })
            .find(|p| p.is_file())
    })
}

/// The program `name` on `PATH`, if it's there. On Windows a name without an
/// extension also matches `name.exe`, `name.cmd` and `name.bat`.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) && Path::new(name).extension().is_none() {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&path).find_map(|d| {
        exts.iter()
            .map(|e| d.join(format!("{name}{e}")))
            .find(|p| p.is_file())
    })
}
