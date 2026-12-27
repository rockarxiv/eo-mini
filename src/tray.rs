//! The tray's part of `eom self-update`: the release archives carry
//! `eom-tray` beside `eom`, and an update replaces the one that is installed
//! beside `eom` and starts it again.
//!
//! Only a tray that is already there is touched: `INSTALL.md`, step 3c,
//! installs the first one, with its start-at-login entry, which names the
//! same path before and after an update. A tray that wasn't running stays
//! closed. Nothing that goes wrong here undoes the update of `eom` itself.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::{proc, update};

/// The tray's file name, in a release and beside `eom`.
pub const BINARY_NAME: &str = if cfg!(windows) {
    "eom-tray.exe"
} else {
    "eom-tray"
};

/// The launchd user agent that starts the tray at login (`INSTALL.md`).
#[cfg(target_os = "macos")]
const LAUNCHD_LABEL: &str = "com.eo-mini.tray";

/// How long a tray that was just started has to stay up to count as started.
const SETTLED: Duration = Duration::from_secs(2);

/// What an update did with the tray.
#[derive(Debug, Serialize)]
pub struct TrayReport {
    pub path: PathBuf,
    /// The version that was there, if it said.
    pub from: Option<String>,
    pub to: Option<String>,
    pub updated: bool,
    /// Whether the new one runs in place of the one that ran.
    pub restarted: bool,
    /// Whether something is left for the person to do, as `message` says.
    pub unfinished: bool,
    pub message: String,
}

/// The tray installed beside `eom`, if there is one.
pub fn beside(eom: &Path) -> Option<PathBuf> {
    Some(eom.parent()?.join(BINARY_NAME)).filter(|p| p.is_file())
}

/// What `eom-tray --version` says, or why it doesn't run.
pub fn version_of(tray: &Path) -> Result<String> {
    let said = ask(tray, "--version")?;
    said.strip_prefix("eom-tray ")
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "{} doesn't look like eom-tray: it says {said:?}",
                tray.display()
            )
        })
}

fn ask(tray: &Path, arg: &str) -> Result<String> {
    let out = Command::new(tray)
        .arg(arg)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("can't run {}", tray.display()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        match why.trim() {
            "" => bail!("it ended with {}", out.status),
            why => bail!("{why}"),
        }
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Replaces the tray at `tray` with the one in the unpacked release, and
/// starts it again if it was running.
pub fn update(tray: &Path, unpacked: &Path) -> TrayReport {
    let mut r = TrayReport {
        path: tray.to_path_buf(),
        from: version_of(tray).ok(),
        to: None,
        updated: false,
        restarted: false,
        unfinished: false,
        message: String::new(),
    };
    match replace(tray, unpacked, &mut r) {
        Ok(message) => r.message = message,
        Err(e) => {
            r.unfinished = true;
            r.message = format!("{e:#}");
        }
    }
    r
}

fn replace(tray: &Path, unpacked: &Path, r: &mut TrayReport) -> Result<String> {
    let at = tray.display();
    let new = update::find_file(unpacked, BINARY_NAME).ok_or_else(|| {
        anyhow!("This release doesn't carry the tray, so {at} wasn't updated. Build it at eom's version instead (INSTALL.md, step 3c).")
    })?;
    crate::paths::make_private(&new, 0o755)?;
    // Before the old one is touched: one that can't run here (a library is
    // missing, or an older system) must not take its place.
    let version = version_of(&new).map_err(|e| {
        let needs = if cfg!(target_os = "linux") {
            " It needs GTK 3, WebKitGTK 4.1 and glibc 2.39 or later."
        } else {
            ""
        };
        anyhow!("The release's tray doesn't run on this computer, so {at} wasn't updated: {e:#}.{needs} Install what's missing and run `eom self-update` again, or build the tray here at eom's version (INSTALL.md, step 3c).")
    })?;
    let staged = update::stage(&new, tray)
        .map_err(|e| anyhow!("The tray at {at} wasn't updated: {e:#}."))?;
    // The new one asks, so that a tray that never learned to be asked is fine.
    let running = ask(&new, "--close").map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        anyhow!("The tray at {at} wasn't updated, because the one that runs didn't close ({e:#}). Quit it from its menu, then run `eom self-update` again.")
    })?;
    let window = running == "window";
    let was_running = window || running == "tray";
    if let Err(e) = update::swap(&staged, tray) {
        if was_running {
            let _ = start(tray, window);
        }
        bail!("The tray at {at} wasn't updated: {e:#}.");
    }
    r.updated = true;
    r.to = Some(version.clone());
    let done = format!("Updated the tray at {at} to {version}");
    if was_running {
        start(tray, window).map_err(|e| {
            anyhow!("{done}, but it didn't start again ({e:#}). Start it yourself: run {at}.")
        })?;
        r.restarted = true;
        return Ok(format!("{done} and started it again."));
    }
    // Trays from before 0.4.2 can't be asked to close.
    if proc::mine_named("eom-tray") {
        bail!(
            "{done}, but an older one still runs and can't be told to close. Quit it from its menu, then run {at}."
        );
    }
    Ok(format!(
        "{done}. It wasn't running, so it wasn't started: run {at} to start it."
    ))
}

/// Starts the tray so that it outlives this process and whatever started it.
fn start(tray: &Path, window: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    if !window && started_by_launchd(tray) {
        return Ok(());
    }
    // A caller that reads this process's output until it ends would
    // otherwise wait for the tray to end too.
    #[cfg(windows)]
    crate::win::keep_std_handles();
    let mut cmd = Command::new(tray);
    if window {
        cmd.arg("--window");
    }
    cmd.current_dir(tray.parent().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = proc::spawn_detached(&mut cmd)?;
    let begun = Instant::now();
    while begun.elapsed() < SETTLED {
        match child.try_wait()? {
            // It found another one running, which someone started meanwhile.
            Some(status) if status.success() => return Ok(()),
            Some(status) => bail!("it ended with {status}"),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    Ok(())
}

/// Has the login entry's own agent start the tray, where it's loaded and
/// runs this tray, so that launchd goes on knowing it.
#[cfg(target_os = "macos")]
fn started_by_launchd(tray: &Path) -> bool {
    // SAFETY: getuid only asks.
    let service = format!("gui/{}/{LAUNCHD_LABEL}", unsafe { libc::getuid() });
    let launchctl = |args: &[&str]| {
        let out = Command::new("launchctl").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    launchctl(&["print", &service]).is_some_and(|s| s.contains(&*tray.to_string_lossy()))
        && launchctl(&["kickstart", &service]).is_some()
}
