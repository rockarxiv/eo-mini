//! `eom poll` (plan §11): one round of what `eom wait` does every minute,
//! for while no session is open. Due PR checks and queued jobs start, ended
//! ones are finished, and items that need an agent or the person are
//! announced, each again on `eom wait`'s re-announce schedule. An item that
//! ended is announced once, and says so when its PR merged. With
//! `--notify` each announcement is a desktop notification; the OS timer
//! (`eom timer install`) runs `eom poll --all --once --notify` every 10 minutes.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::engine::{Engine, RunnerGuard};
use crate::ids;
use crate::listen::PollLine;

/// What one round found.
#[derive(Debug, Clone, Serialize)]
pub struct PollReport {
    /// The items announced this round.
    pub lines: Vec<PollLine>,
    /// Live `eom wait` listeners; only an item's owner gets its line.
    pub listeners: usize,
    /// Notifications sent, with `--notify`.
    pub notified: usize,
    /// Why a notification couldn't be sent, if one couldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ProjectPoll {
    pub project: String,
    pub enabled: bool,
    pub report: Option<PollReport>,
    pub error: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct GlobalPoll {
    pub busy: bool,
    pub projects: Vec<ProjectPoll>,
}

/// Keep a small health record even on hosts where the scheduler discards
/// stdout and stderr. The detailed logs stay with each project.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct LastPoll {
    pub finished_at: String,
    pub failed: Vec<String>,
}

pub fn last_poll() -> Result<Option<LastPoll>> {
    let path = crate::paths::data_dir()?.join("last-poll.json");
    match std::fs::read(path) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Select one working checkout for this store. Item jobs resolve their own
/// repositories. Never poll a replacement checkout under a stale registry path.
fn registered_engine(
    registry: &crate::registry::Registry,
    project: &crate::registry::ProjectRow,
    bin: &Path,
) -> Result<Engine> {
    let repos = registry.repos(&project.id)?;
    let mut problems = Vec::new();
    for repo in repos {
        let open = || -> Result<Engine> {
            let found = crate::git::Repo::discover(&repo.path)?;
            if crate::registry::key(&found.common_dir) != crate::registry::key(&repo.common_dir) {
                bail!("the checkout changed. Check `eom repo list`.");
            }
            let p = crate::commands::require_project(&repo.path)?;
            if p.id() != project.id {
                bail!("the repository belongs to a different project");
            }
            Engine::open(p, bin.to_owned())
        };
        match open() {
            Ok(engine) => return Ok(engine),
            Err(e) => problems.push(format!("{}: {e:#}", repo.path.display())),
        }
    }
    if problems.is_empty() {
        bail!("no repositories yet. Add one with `eom repo add`.");
    }
    bail!("{}", problems.join(", "))
}

/// Hold an OS file lock for the round, never a registry transaction across
/// projects. The OS releases it on exit, even if a poller is killed.
pub fn all(bin: &Path, notify: bool) -> Result<GlobalPoll> {
    let registry = crate::registry::Registry::open()?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(crate::paths::data_dir()?.join("poll.lock"))?;
    let mut result = GlobalPoll::default();
    match lock.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => {
            result.busy = true;
            return Ok(result);
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let mut runners = RunnerGuard::default();
    for project in registry.projects()? {
        let enabled = registry.timer_enabled(&project.id)?;
        let mut entry = ProjectPoll {
            project: project.name.clone(),
            enabled,
            report: None,
            error: None,
        };
        if enabled {
            match registered_engine(&registry, &project, bin)
                .and_then(|engine| round_with_runners(&engine, notify, &mut runners))
            {
                Ok(report) => {
                    entry.error = report.notify_error.clone();
                    entry.report = Some(report);
                }
                Err(e) => entry.error = Some(format!("{e:#}")),
            }
        }
        result.projects.push(entry);
    }
    drop(runners);
    let summary = LastPoll {
        finished_at: ids::format_ms(ids::now_ms()),
        failed: result
            .projects
            .iter()
            .filter(|p| p.error.is_some())
            .map(|p| p.project.clone())
            .collect(),
    };
    crate::paths::write_atomic(
        &crate::paths::data_dir()?.join("last-poll.json"),
        &serde_json::to_string(&summary)?,
    )?;
    Ok(result)
}

/// Runs one round, notifying when asked, and logs it to `poll.log` beside
/// the store.
pub fn round(engine: &Engine, notify: bool) -> Result<PollReport> {
    round_with_runners(engine, notify, &mut RunnerGuard::default())
}

fn round_with_runners(
    engine: &Engine,
    notify: bool,
    runners: &mut RunnerGuard,
) -> Result<PollReport> {
    let ticked = engine.tick_with_runners(engine.now(), runners);
    let (lines, listeners) = engine.poll_lines()?;
    let mut report = PollReport {
        lines,
        listeners,
        notified: 0,
        notify_error: None,
    };
    if notify {
        for (i, l) in report.lines.iter().enumerate() {
            match send("EO Mini", &l.text) {
                Ok(()) => report.notified += 1,
                Err(e) => {
                    report.notify_error = Some(format!("{e:#}"));
                    engine.retry_ended(&report.lines[i..])?;
                    break;
                }
            }
        }
    }
    let mut log = format!(
        "{} poll: {} line(s), {} listener(s)",
        ids::format_ms(ids::now_ms()),
        report.lines.len(),
        report.listeners
    );
    if let Err(e) = &ticked {
        log.push_str(&format!("; tick failed: {e:#}"));
    }
    for l in &report.lines {
        log.push_str(&format!("\n  {}", l.text));
    }
    if let Some(e) = &report.notify_error {
        log.push_str(&format!("\n  couldn't notify: {e}"));
    }
    append_log(&engine.data_dir.join("poll.log"), &log);
    ticked?;
    Ok(report)
}

fn append_log(path: &Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{text}");
    }
}

/// The program that shows notifications here, if there is one: `osascript`
/// on macOS, `notify-send` elsewhere, or `EOM_NOTIFY_CMD` (called with the
/// title and the message as its two arguments).
pub fn notifier() -> Option<String> {
    if let Some(cmd) = std::env::var_os("EOM_NOTIFY_CMD").filter(|v| !v.is_empty()) {
        return Some(cmd.to_string_lossy().into_owned());
    }
    if cfg!(windows) {
        return Some("Windows toast".into());
    }
    let prog = if cfg!(target_os = "macos") {
        "osascript"
    } else {
        "notify-send"
    };
    which(prog).then(|| prog.to_string())
}

fn which(prog: &str) -> bool {
    if cfg!(windows) {
        return crate::shell::which(prog).is_some();
    }
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|d| {
            let p = d.join(prog);
            p.is_file()
        })
    })
}

/// Sends one desktop notification. The text goes as an argument, never
/// into a script, since an item's key is the only part EO Mini didn't write.
pub fn send(title: &str, message: &str) -> Result<()> {
    let Some(prog) = notifier() else {
        bail!(if cfg!(target_os = "macos") {
            "osascript isn't on PATH, so EO Mini can't show notifications"
        } else {
            "notify-send isn't on PATH, so EO Mini can't show notifications; install libnotify (the notify-send command)"
        });
    };
    let custom = std::env::var_os("EOM_NOTIFY_CMD").is_some_and(|v| !v.is_empty());
    #[cfg(windows)]
    if !custom {
        return crate::win::toast(title, message);
    }
    let mut cmd = Command::new(&prog);
    if custom {
        cmd.args([title, message]);
    } else if prog == "osascript" {
        cmd.args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title,
            message,
        ]);
    } else {
        cmd.args(["--app-name=EO Mini", title, message]);
    }
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !out.status.success() {
        bail!(
            "{prog} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}
