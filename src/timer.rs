//! One OS timer per user. Only the registry determines which projects to
//! poll, so adding repositories never requires rewriting a running timer.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::paths;
use crate::registry::Registry;

#[cfg(any(windows, test))]
mod windows;

/// How often the timer runs, in seconds.
pub const EVERY_SECS: u64 = 600;

/// Variables the timer passes on when they're set where it's installed.
const PASSED_ON: &[&str] = &["EOM_SECRET_STORE", "EOM_NOTIFY_CMD"];

/// Variables a program the OS timer starts has without EO Mini setting them:
/// the account's own, and on Windows the ones every signed-in process gets.
/// Programs there break without them in ways that look like something else:
/// OpenSSH finds its machine-wide settings through `ProgramData` and gives
/// up when it's missing.
const FROM_OS: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    // Windows.
    "ALLUSERSPROFILE",
    "APPDATA",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "COMPUTERNAME",
    "ComSpec",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "PUBLIC",
    "SystemDrive",
    "SystemRoot",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "windir",
];

/// The environment the timer's `eom` runs in, as near as this process can
/// tell, for `eom doctor` to try a push from: the `PATH` the timer recorded,
/// EO Mini's folders and what the OS gives. Anything else set here, like a
/// variable only this shell has, is left out, since the timer won't have it.
pub fn environment(
    recorded_path: Option<&str>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    let mut out: Vec<_> = ["EOM_DATA_DIR", "EOM_CONFIG_DIR"]
        .iter()
        .chain(FROM_OS)
        .filter_map(|k| var(k).map(|v| (*k, v)))
        .collect();
    if let Some(p) = recorded_path {
        out.push(("PATH", p.into()));
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct TimerReport {
    /// `launchd`, `systemd` or `task-scheduler`.
    pub kind: &'static str,
    pub name: String,
    pub files: Vec<PathBuf>,
    pub installed: bool,
    pub projects: Vec<Coverage>,
    pub last_poll: Option<crate::poll::LastPoll>,
    /// Whether the OS was asked to start (or stop) it, and what it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn macos() -> bool {
    cfg!(target_os = "macos")
}

#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

fn name() -> Result<String> {
    #[cfg(windows)]
    {
        Ok(format!("EO Mini Poll {}", crate::win::user_sid()?))
    }
    #[cfg(not(windows))]
    Ok(if macos() {
        "com.eo-mini.poll"
    } else {
        "eom-poll"
    }
    .into())
}

fn isolated() -> bool {
    std::env::var_os("EOM_TIMER_DIR").is_some_and(|v| !v.is_empty())
}

/// Where the timer's files go: `EOM_TIMER_DIR` if set, else
/// `~/Library/LaunchAgents` or the systemd user folder.
pub fn dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("EOM_TIMER_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    if cfg!(windows) {
        return Ok(paths::data_dir()?.join("timer"));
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

fn files(n: &str) -> Result<Vec<PathBuf>> {
    let d = dir()?;
    Ok(if cfg!(windows) {
        vec![d.join("eom-poll.js")]
    } else if macos() {
        vec![d.join(format!("{n}.plist"))]
    } else {
        vec![d.join(format!("{n}.service")), d.join(format!("{n}.timer"))]
    })
}

fn env_pairs(data: &Path) -> Result<Vec<(String, String)>> {
    let mut out = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
    )];
    // The scheduler can have a different home or XDG environment.
    out.push(("EOM_DATA_DIR".into(), data.to_string_lossy().into_owned()));
    out.push((
        "EOM_CONFIG_DIR".into(),
        paths::canonical_lenient(&std::path::absolute(paths::config_dir()?)?)
            .to_string_lossy()
            .into_owned(),
    ));
    for k in PASSED_ON {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            out.push((k.to_string(), v));
        }
    }
    Ok(out)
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
            .replace('\n', "\\n")
            .replace('\r', "\\r")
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
    <string>--all</string>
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

pub fn systemd_units(bin: &Path, env: &[(String, String)]) -> (String, String) {
    let vars: String = env
        .iter()
        .map(|(k, v)| format!("Environment={}\n", sd(&format!("{k}={v}"))))
        .collect();
    let service = format!(
        "# Written by `eom timer install`; `eom timer uninstall` removes it.
[Unit]
Description=EO Mini: check pull requests and run queued jobs

[Service]
Type=oneshot
TimeoutStartSec=infinity
Environment=EOM_TIMER_WAIT=1
{vars}ExecStart={bin} poll --all --once --notify
",
        bin = sd(&bin.to_string_lossy()),
    );
    let timer = format!(
        "# Written by `eom timer install`; `eom timer uninstall` removes it.
[Unit]
Description=EO Mini: every 10 minutes

[Timer]
OnBootSec=2min
OnUnitActiveSec={EVERY_SECS}s
Persistent=true

[Install]
WantedBy=timers.target
",
    );
    (service, timer)
}

#[cfg(not(windows))]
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

#[cfg(not(windows))]
fn uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Inspect the whole set before changing any entry, including when just
/// one member of a systemd pair exists. Never follow a symlink to a unit.
fn check_files(files: &[PathBuf]) -> Result<usize> {
    let mut found = 0;
    for f in files {
        let meta = match fs::symlink_metadata(f) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result.with_context(|| format!("Can't inspect {}.", f.display()))?,
        };
        let ours = meta.is_file()
            && fs::read_to_string(f).is_ok_and(|text| {
                if cfg!(windows) {
                    text.starts_with("// eom-bin ")
                        && recorded_bin(&text).is_some()
                        && recorded_path(&text).is_some()
                        && text.contains("poll --all --once --notify")
                } else {
                    text.lines().take(3).any(|line| matches!(line,
                    "# Written by `eom timer install`; `eom timer uninstall` removes it." |
                    "<!-- Written by `eom timer install`; `eom timer uninstall` removes it. -->"))
                }
            });
        if !ours {
            bail!(
                "{} isn't a generated EO Mini timer file. Check it and move it aside before retrying.",
                f.display()
            );
        }
        found += 1;
    }
    Ok(found)
}

/// A scheduler can have loaded the same name from another directory,
/// or kept an entry whose file has been removed. Do not claim either.
#[cfg(not(windows))]
fn check_scheduler(name: &str, files: &[PathBuf]) -> Result<()> {
    if isolated() {
        return Ok(());
    }
    for file in files {
        let registered = if macos() {
            let label = format!("gui/{}/{name}", uid());
            let out = Command::new("launchctl").args(["print", &label]).output()?;
            if !out.status.success() {
                continue;
            }
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|l| l.trim().strip_prefix("path = ").map(PathBuf::from))
        } else {
            let unit = file.file_name().expect("timer file name");
            let out = Command::new("systemctl")
                .args(["--user", "show", "-p", "LoadState", "-p", "FragmentPath"])
                .arg(unit)
                .output()?;
            if !out.status.success() {
                bail!(
                    "Can't inspect {name}. Check your systemd user session and retry. {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            let text = String::from_utf8_lossy(&out.stdout);
            if text.lines().any(|l| l == "LoadState=not-found") {
                continue;
            }
            text.lines()
                .find_map(|l| l.strip_prefix("FragmentPath=").map(PathBuf::from))
        };
        if !file.is_file()
            || !registered
                .is_some_and(|p| paths::canonical_lenient(&p) == paths::canonical_lenient(file))
        {
            bail!(
                "Can't verify that the scheduled entry for {name} belongs to EO Mini. Check its location and resolve the name conflict before retrying."
            );
        }
    }
    Ok(())
}

fn report(reg: &Registry) -> Result<TimerReport> {
    let name = name()?;
    let files = files(&name)?;
    let mut projects = Vec::new();
    for p in reg.projects()? {
        projects.push(Coverage {
            enabled: reg.timer_enabled(&p.id)?,
            id: p.id,
            name: p.name,
        });
    }
    Ok(TimerReport {
        kind: if cfg!(windows) {
            "task-scheduler"
        } else if macos() {
            "launchd"
        } else {
            "systemd"
        },
        name,
        installed: check_files(&files)? == files.len(),
        files,
        started: None,
        projects,
        last_poll: None,
        notes: Vec::new(),
    })
}

#[cfg(not(windows))]
fn loaded(name: &str) -> bool {
    if macos() {
        run("launchctl", &["print", &format!("gui/{}/{name}", uid())]).is_ok()
    } else {
        run(
            "systemctl",
            &["--user", "is-active", "--quiet", &format!("{name}.timer")],
        )
        .is_ok()
    }
}

#[cfg(not(windows))]
fn stop_unix(name: &str) -> Result<()> {
    if macos() {
        if loaded(name) {
            run("launchctl", &["bootout", &format!("gui/{}/{name}", uid())])
                .map_err(anyhow::Error::msg)?;
        }
    } else {
        run(
            "systemctl",
            &["--user", "disable", "--now", &format!("{name}.timer")],
        )
        .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

fn remove_files(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        if let Err(e) = fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e).with_context(|| format!("can't remove {}", path.display()));
        }
    }
    Ok(())
}

/// Old timers used the id in project.yaml, shared by clones. Only touch
/// complete, EO Mini generated units belonging to this registry.
fn legacy(reg: &Registry) -> Result<Vec<String>> {
    let mut names = std::collections::BTreeSet::new();
    if !cfg!(windows) {
        for p in reg.projects()? {
            if !crate::project::valid_project_id(&p.store_project_id) {
                continue;
            }
            let sep = if macos() { "." } else { "-" };
            let n = format!("{}{sep}{}", name()?, p.store_project_id);
            let paths = files(&n)?;
            let count = check_files(&paths)?;
            if count > 0 {
                if count != paths.len() {
                    bail!(
                        "The old timer {n} is incomplete. Check and remove its remaining timer files before retrying."
                    );
                }
                names.insert(n);
            }
        }
    }
    Ok(names.into_iter().collect())
}

#[cfg(not(windows))]
fn checked_legacy(reg: &Registry) -> Result<Vec<String>> {
    let old = legacy(reg)?;
    for n in &old {
        check_scheduler(n, &files(n)?)?;
    }
    Ok(old)
}

#[cfg(not(windows))]
fn remove_legacy(r: &mut TimerReport, old: Vec<String>) -> Result<()> {
    for n in old {
        if !isolated() {
            stop_unix(&n).with_context(|| {
                format!("Couldn't stop the former timer {n}. Check the service and retry.")
            })?;
        }
        remove_files(&files(&n)?)?;
        r.notes
            .push(format!("Removed the former per-project timer {n}."));
    }
    Ok(())
}

#[cfg(not(windows))]
fn start_unix(r: &TimerReport) -> Result<()> {
    if macos() {
        stop_unix(&r.name)?;
        let target = format!("gui/{}", uid());
        run(
            "launchctl",
            &["bootstrap", &target, &r.files[0].to_string_lossy()],
        )
    } else {
        run("systemctl", &["--user", "daemon-reload"]).and_then(|_| {
            run(
                "systemctl",
                &["--user", "enable", "--now", &format!("{}.timer", r.name)],
            )
        })
    }
    .map_err(anyhow::Error::msg)
}

pub fn install(bin: &Path, start: bool) -> Result<TimerReport> {
    let reg = Registry::open()?;
    let mut r = report(&reg)?;
    let bin = paths::canonical(bin)?;
    let data = paths::canonical(paths::data_dir()?)?;
    let env = env_pairs(&data)?;
    #[cfg(not(windows))]
    let old = if start {
        checked_legacy(&reg)?
    } else {
        Vec::new()
    };
    #[cfg(not(windows))]
    if start {
        check_scheduler(&r.name, &r.files)?;
    }
    let d = dir()?;
    if cfg!(windows) && !isolated() {
        paths::ensure_private_dir(&d)?;
    } else {
        fs::create_dir_all(&d).with_context(|| format!("can't create {}", d.display()))?;
    }
    #[cfg(windows)]
    {
        if start && !isolated() {
            windows::manage("status", &r.name, &r.files[0])?;
        }
        paths::write_atomic(&r.files[0], &windows::launcher(&bin, &env)?)?;
        if start && !isolated() {
            if !windows::manage("install", &r.name, &r.files[0])? {
                bail!(
                    "Task Scheduler did not confirm registration. Check Task Scheduler and retry."
                );
            }
            r.started = Some(true);
        }
    }
    #[cfg(not(windows))]
    {
        if macos() {
            let plist = launchd_plist(&r.name, &bin, &data, &data.join("timer.log"), &env);
            paths::write_atomic(&r.files[0], &plist)?;
        } else {
            let (service, timer) = systemd_units(&bin, &env);
            paths::write_atomic(&r.files[0], &service)?;
            paths::write_atomic(&r.files[1], &timer)?;
        }
        if start && !isolated() {
            start_unix(&r).context("Couldn't start the global timer. Check the OS user session and rerun `eom timer install`.")?;
            r.started = Some(true);
        }
        // Never retire a working timer if its replacement failed to start.
        remove_legacy(&mut r, old)?;
    }
    r.installed = true;
    if crate::poll::notifier().is_none() {
        r.notes.push(
            "The timer can't show notifications. Install notify-send or set EOM_NOTIFY_CMD.".into(),
        );
    }
    r.notes.push("The global timer runs `eom poll --all --once --notify` every 10 minutes. This can run queued jobs and scripts unattended in current and future projects. Use `eom timer disable --project NAME` to exclude one. Each project's poll.log records its checks.".into());
    Ok(r)
}

pub fn uninstall() -> Result<TimerReport> {
    let reg = Registry::open()?;
    let mut r = report(&reg)?;
    #[cfg(not(windows))]
    let old = checked_legacy(&reg)?;
    if !isolated() {
        #[cfg(windows)]
        windows::manage("remove", &r.name, &r.files[0])?;
        #[cfg(not(windows))]
        {
            check_scheduler(&r.name, &r.files)?;
            if r.files.last().is_some_and(|f| f.is_file()) || loaded(&r.name) {
                stop_unix(&r.name)?;
            }
        }
    }
    remove_files(&r.files)?;
    #[cfg(not(windows))]
    remove_legacy(&mut r, old)?;
    #[cfg(not(windows))]
    if !isolated() && !macos() {
        let _ = run("systemctl", &["--user", "daemon-reload"]);
    }
    r.installed = false;
    Ok(r)
}

pub fn set_enabled(project: &str, enabled: bool) -> Result<TimerReport> {
    let reg = Registry::open()?;
    if !enabled && !legacy(&reg)?.is_empty() {
        bail!(
            "Old per-project timers ignore exclusions. Run `eom timer install` to migrate them or `eom timer uninstall` to remove them, then retry."
        );
    }
    reg.set_timer_enabled(project, enabled)?;
    status()
}

pub fn status() -> Result<TimerReport> {
    let reg = Registry::open()?;
    let mut r = report(&reg)?;
    match crate::poll::last_poll() {
        Ok(last) => r.last_poll = last,
        Err(e) => r.notes.push(format!(
            "Couldn't read the last poll result ({e}). Run `eom poll --all`."
        )),
    }
    if let Some(last) = &r.last_poll
        && !last.failed.is_empty()
    {
        r.notes.push(format!(
            "The last global poll failed in {}. Run `eom poll --all --json` for details.",
            last.failed.join(", ")
        ));
    }
    let old = legacy(&reg)?;
    if !old.is_empty() {
        r.notes.push(format!(
            "Found old per-project timers ({}). Run `eom timer install` to migrate them.",
            old.join(", ")
        ));
    }
    if r.installed {
        if !isolated() {
            #[cfg(windows)]
            let started = windows::manage("status", &r.name, &r.files[0])?;
            #[cfg(not(windows))]
            let started = loaded(&r.name);
            r.started = Some(started);
            if !started {
                r.notes
                    .push("The global timer isn't active. Run `eom timer install` again.".into());
            }
        }
        let text = fs::read_to_string(&r.files[0])?;
        if let Some(bin) = recorded_bin(&text)
            && !bin.is_file()
        {
            r.notes.push(format!(
                "The timer runs {}, which is gone. Run `eom timer install` again.",
                bin.display()
            ));
        }
    }
    Ok(r)
}

/// The binary a timer file runs.
pub fn recorded_bin(text: &str) -> Option<PathBuf> {
    if let Some(first) = text.strip_prefix("// eom-bin ") {
        return serde_json::from_str(first.lines().next()?).ok();
    }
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
    if let Some(first) = text
        .lines()
        .nth(1)
        .and_then(|l| l.strip_prefix("// eom-path "))
    {
        return serde_json::from_str(first).ok();
    }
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
    fn the_environment_is_what_the_os_gives_and_the_recorded_path() {
        let shell = [
            ("PATH", "/this/shell"),
            ("ProgramData", r"C:\ProgramData"),
            ("USERPROFILE", r"C:\Users\me"),
            ("EOM_DATA_DIR", "/data"),
            ("GIT_SSH_COMMAND", "ssh -i key"),
        ];
        let var = |k: &str| {
            shell
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(v))
        };
        let env = environment(Some("/recorded"), var);
        let mut names: Vec<_> = env.iter().map(|(k, _)| *k).collect();
        names.sort();
        assert_eq!(
            names,
            ["EOM_DATA_DIR", "PATH", "ProgramData", "USERPROFILE"]
        );
        assert!(env.contains(&("PATH", "/recorded".into())));
        assert!(!environment(None, var).iter().any(|(k, _)| *k == "PATH"));
    }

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
        let (service, timer) = systemd_units(Path::new("/opt/e o m"), &env);
        assert_eq!(recorded_bin(&service), Some(PathBuf::from("/opt/e o m")));
        assert_eq!(
            recorded_path(&service).as_deref(),
            Some("/opt/a b:/usr/bin")
        );
        assert!(service.contains("poll --all --once --notify"));
        assert!(timer.contains("OnUnitActiveSec=600s"));
    }
}
