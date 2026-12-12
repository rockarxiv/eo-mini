//! `eom poll` (plan §11): one round of what `eom wait` does every minute,
//! for while no session is open. Due PR checks and queued jobs start, ended
//! ones are finished, and items that need an agent or the person are
//! announced, each again on `eom wait`'s re-announce schedule. With
//! `--notify` each announcement is a desktop notification; the OS timer
//! (`eom timer install`) runs `eom poll --once --notify` every 10 minutes.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::engine::Engine;
use crate::ids;
use crate::listen::PollLine;

/// What one round found.
#[derive(Debug, Clone, Serialize)]
pub struct PollReport {
    /// The items announced this round.
    pub lines: Vec<PollLine>,
    /// Live `eom wait` listeners; while there is one, it gets the lines.
    pub listeners: usize,
    /// Notifications sent, with `--notify`.
    pub notified: usize,
    /// Why a notification couldn't be sent, if one couldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_error: Option<String>,
}

/// Runs one round, notifying when asked, and logs it to `poll.log` beside
/// the store.
pub fn round(engine: &Engine, notify: bool) -> Result<PollReport> {
    let ticked = engine.tick();
    let (lines, listeners) = engine.poll_lines()?;
    let mut report = PollReport {
        lines,
        listeners,
        notified: 0,
        notify_error: None,
    };
    if notify {
        for l in &report.lines {
            match send("EO Mini", &l.text) {
                Ok(()) => report.notified += 1,
                Err(e) => {
                    report.notify_error = Some(format!("{e:#}"));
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
    let mut cmd = Command::new(&prog);
    if std::env::var_os("EOM_NOTIFY_CMD").is_some_and(|v| !v.is_empty()) {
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
