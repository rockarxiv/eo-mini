//! `eom timer` (plan §11): the OS timer that runs `eom poll --once --notify`
//! every 10 minutes while nobody is there: a launchd agent on macOS, a
//! systemd user timer on Linux. One per project, named by its id. The timer
//! runs with the `PATH` recorded at install, so `git`, `gh` and the build
//! tools are found as in the shell that installed it, and pushes over HTTPS
//! use `gh`'s sign-in.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::project::Project;

/// How often the timer runs, in seconds.
pub const EVERY_SECS: u64 = 600;

/// Variables the timer passes on when they're set where it's installed.
const PASSED_ON: &[&str] = &[
    "EOM_DATA_DIR",
    "EOM_CONFIG_DIR",
    "EOM_SECRET_STORE",
    "EOM_NOTIFY_CMD",
];

#[derive(Debug, Clone, Serialize)]
pub struct TimerReport {
    /// `launchd` or `systemd`.
    pub kind: &'static str,
    pub name: String,
    pub files: Vec<PathBuf>,
    pub installed: bool,
    /// Whether the OS was asked to start (or stop) it, and what it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn macos() -> bool {
    cfg!(target_os = "macos")
}

/// The timer's name for a project.
pub fn name(project_id: &str) -> String {
    if macos() {
        format!("com.eo-mini.poll.{project_id}")
    } else {
        format!("eom-poll-{project_id}")
    }
}

/// Where the timer's files go: `EOM_TIMER_DIR` if set, else
/// `~/Library/LaunchAgents` or the systemd user folder.
pub fn dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("EOM_TIMER_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    if macos() {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("can't find your home folder"))?;
        return Ok(home.join("Library/LaunchAgents"));
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => dirs::home_dir()
            .ok_or_else(|| anyhow!("can't find your home folder"))?
            .join(".config"),
    };
    Ok(base.join("systemd/user"))
}

fn files(project_id: &str) -> Result<Vec<PathBuf>> {
    let d = dir()?;
    let n = name(project_id);
    Ok(if macos() {
        vec![d.join(format!("{n}.plist"))]
    } else {
        vec![d.join(format!("{n}.service")), d.join(format!("{n}.timer"))]
    })
}

fn env_pairs() -> Vec<(String, String)> {
    let mut out = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
    )];
    for k in PASSED_ON {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            out.push((k.to_string(), v));
        }
    }
    out
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// systemd quoting for one word of `ExecStart=` or a value of `Environment=`.
fn sd(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

pub fn launchd_plist(
    name: &str,
    bin: &Path,
    top: &Path,
    log: &Path,
    env: &[(String, String)],
) -> String {
    let vars: String = env
        .iter()
        .map(|(k, v)| format!("    <key>{}</key><string>{}</string>\n", xml(k), xml(v)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Written by `eom timer install`; `eom timer uninstall` removes it. -->
<plist version="1.0">
<dict>
  <key>Label</key><string>{name}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>poll</string>
    <string>--once</string>
    <string>--notify</string>
  </array>
  <key>WorkingDirectory</key><string>{top}</string>
  <key>EnvironmentVariables</key>
  <dict>
{vars}  </dict>
  <key>StartInterval</key><integer>{EVERY_SECS}</integer>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        name = xml(name),
        bin = xml(&bin.to_string_lossy()),
        top = xml(&top.to_string_lossy()),
        log = xml(&log.to_string_lossy()),
    )
}

pub fn systemd_units(bin: &Path, top: &Path, env: &[(String, String)]) -> (String, String) {
    let vars: String = env
        .iter()
        .map(|(k, v)| format!("Environment={}\n", sd(&format!("{k}={v}"))))
        .collect();
    let service = format!(
        "# Written by `eom timer install`; `eom timer uninstall` removes it.
[Unit]
Description=EO Mini: check pull requests and run queued jobs for {top}

[Service]
Type=oneshot
WorkingDirectory={wd}
{vars}ExecStart={bin} poll --once --notify
",
        top = top.display(),
        wd = sd(&top.to_string_lossy()),
        bin = sd(&bin.to_string_lossy()),
    );
    let timer = format!(
        "# Written by `eom timer install`; `eom timer uninstall` removes it.
[Unit]
Description=EO Mini: every 10 minutes, for {top}

[Timer]
OnBootSec=2min
OnUnitActiveSec={EVERY_SECS}s
Persistent=true

[Install]
WantedBy=timers.target
",
        top = top.display(),
    );
    (service, timer)
}

fn run(prog: &str, args: &[&str]) -> std::result::Result<(), String> {
    match Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "`{prog} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Err(format!("can't run {prog}: {e}")),
    }
}

fn uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Writes the timer for `project`, running `bin`, and starts it unless
/// `start` is false.
pub fn install(project: &Project, bin: &Path, data_dir: &Path, start: bool) -> Result<TimerReport> {
    if cfg!(windows) {
        bail!(
            "EO Mini has no OS timer on Windows yet. The session's monitor (`eom wait`) still picks up work while Claude Code is open; to poll without it, run `eom poll --once --notify` from Task Scheduler every 10 minutes"
        );
    }
    let id = &project.config.project_id;
    let n = name(id);
    let top = &project.repo.toplevel;
    let paths = files(id)?;
    let d = dir()?;
    fs::create_dir_all(&d).with_context(|| format!("can't create {}", d.display()))?;
    let env = env_pairs();
    let mut notes = Vec::new();
    if macos() {
        let log = data_dir.join("timer.log");
        fs::write(&paths[0], launchd_plist(&n, bin, top, &log, &env))
            .with_context(|| format!("can't write {}", paths[0].display()))?;
    } else {
        let (service, timer) = systemd_units(bin, top, &env);
        fs::write(&paths[0], service)
            .with_context(|| format!("can't write {}", paths[0].display()))?;
        fs::write(&paths[1], timer)
            .with_context(|| format!("can't write {}", paths[1].display()))?;
    }
    let started = if start {
        let r = if macos() {
            let target = format!("gui/{}", uid());
            let plist = paths[0].to_string_lossy().into_owned();
            // A timer installed before is replaced.
            let _ = run("launchctl", &["bootout", &format!("{target}/{n}")]);
            run("launchctl", &["bootstrap", &target, &plist])
        } else {
            run("systemctl", &["--user", "daemon-reload"]).and_then(|_| {
                run(
                    "systemctl",
                    &["--user", "enable", "--now", &format!("{n}.timer")],
                )
            })
        };
        if let Err(e) = &r {
            notes.push(format!(
                "The timer's files are written, but it didn't start: {e}. {}",
                if macos() {
                    format!("Start it with `launchctl bootstrap gui/$(id -u) {}`.", paths[0].display())
                } else {
                    format!("Start it with `systemctl --user enable --now {n}.timer`; on a machine without a systemd user session, run `eom poll --once --notify` from cron instead, though cron usually can't show notifications.")
                }
            ));
        }
        Some(r.is_ok())
    } else {
        None
    };
    if crate::poll::notifier().is_none() {
        notes.push(if macos() {
            "osascript isn't on PATH, so the timer can't show notifications.".to_string()
        } else {
            "notify-send isn't on PATH, so the timer can't show notifications; install libnotify."
                .to_string()
        });
    }
    notes.push(format!(
        "It runs `eom poll --once --notify` every 10 minutes with the PATH of this shell. Run `eom timer install` again after moving eom or changing PATH. Its log is poll.log in {}.",
        data_dir.display()
    ));
    Ok(TimerReport {
        kind: if macos() { "launchd" } else { "systemd" },
        name: n,
        files: paths,
        installed: true,
        started,
        notes,
    })
}

/// Stops the timer and removes its files.
pub fn uninstall(project: &Project) -> Result<TimerReport> {
    let id = &project.config.project_id;
    let n = name(id);
    let paths = files(id)?;
    let installed = paths.iter().any(|p| p.exists());
    let mut notes = Vec::new();
    let mut stopped = None;
    if installed && std::env::var_os("EOM_TIMER_DIR").is_none() {
        let r = if macos() {
            run("launchctl", &["bootout", &format!("gui/{}/{n}", uid())])
        } else {
            run(
                "systemctl",
                &["--user", "disable", "--now", &format!("{n}.timer")],
            )
        };
        if let Err(e) = &r {
            notes.push(format!(
                "Couldn't stop it ({e}); it was probably not running."
            ));
        }
        stopped = Some(r.is_ok());
    }
    for p in &paths {
        if p.exists() {
            fs::remove_file(p).with_context(|| format!("can't remove {}", p.display()))?;
        }
    }
    if installed && !macos() && std::env::var_os("EOM_TIMER_DIR").is_none() {
        let _ = run("systemctl", &["--user", "daemon-reload"]);
    }
    if !installed {
        notes.push("This project had no timer.".to_string());
    }
    Ok(TimerReport {
        kind: if macos() { "launchd" } else { "systemd" },
        name: n,
        files: paths,
        installed: false,
        started: stopped.map(|s| !s),
        notes,
    })
}

/// Whether this project has a timer, and what it runs.
pub fn status(project: &Project) -> Result<TimerReport> {
    let id = &project.config.project_id;
    let paths = files(id)?;
    let installed = paths.iter().all(|p| p.exists());
    let mut notes = Vec::new();
    if installed {
        let text = fs::read_to_string(&paths[0]).unwrap_or_default();
        if let Some(bin) = recorded_bin(&text)
            && !bin.is_file()
        {
            notes.push(format!(
                "The timer runs {}, which is gone. Run `eom timer install` again.",
                bin.display()
            ));
        }
    }
    Ok(TimerReport {
        kind: if macos() { "launchd" } else { "systemd" },
        name: name(id),
        files: paths,
        installed,
        started: None,
        notes,
    })
}

/// The binary a timer file runs.
pub fn recorded_bin(text: &str) -> Option<PathBuf> {
    if let Some(rest) = text.split("<key>ProgramArguments</key>").nth(1) {
        let s = rest.split("<string>").nth(1)?.split("</string>").next()?;
        return Some(PathBuf::from(
            s.replace("&quot;", "\"")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        ));
    }
    let line = text.lines().find(|l| l.starts_with("ExecStart="))?;
    let rest = line.strip_prefix("ExecStart=\"")?;
    let end = rest.find("\" poll")?;
    Some(PathBuf::from(
        rest[..end]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
            .replace("%%", "%"),
    ))
}

/// The PATH a timer file runs with.
pub fn recorded_path(text: &str) -> Option<String> {
    if text.contains("<plist") {
        let s = text.split("<key>PATH</key><string>").nth(1)?;
        return Some(s.split("</string>").next()?.replace("&amp;", "&"));
    }
    let line = text
        .lines()
        .find(|l| l.starts_with("Environment=\"PATH="))?;
    Some(
        line.trim_start_matches("Environment=\"PATH=")
            .trim_end_matches('"')
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
            .replace("%%", "%"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_name_the_binary_and_path() {
        let env = vec![("PATH".to_string(), "/opt/a b:/usr/bin".to_string())];
        let plist = launchd_plist(
            "com.eo-mini.poll.p_1",
            Path::new("/opt/eom & co/eom"),
            Path::new("/src/app"),
            Path::new("/tmp/log"),
            &env,
        );
        assert_eq!(
            recorded_bin(&plist),
            Some(PathBuf::from("/opt/eom & co/eom"))
        );
        assert_eq!(recorded_path(&plist).as_deref(), Some("/opt/a b:/usr/bin"));
        assert!(plist.contains("<integer>600</integer>"));
        let (service, timer) = systemd_units(Path::new("/opt/e o m"), Path::new("/src/app"), &env);
        assert_eq!(recorded_bin(&service), Some(PathBuf::from("/opt/e o m")));
        assert_eq!(
            recorded_path(&service).as_deref(),
            Some("/opt/a b:/usr/bin")
        );
        assert!(service.contains("poll --once --notify"));
        assert!(timer.contains("OnUnitActiveSec=600s"));
    }
}
