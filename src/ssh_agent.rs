//! The person's SSH agent, for git's pushes over SSH and SSH-signed commits.
//!
//! Codex starts an MCP server with a short list of environment variables
//! (`HOME`, `PATH`, `USER` and a few more), so `eom mcp` can run without
//! `SSH_AUTH_SOCK` even though the person's shell has an agent. The Codex
//! plugin asks Codex to pass it on (`env_vars` in its `.mcp.json`, see
//! `codex::FORWARDED_ENV`). When it's still missing (an older plugin, a
//! config written by hand, a timer), EO Mini looks for the agent in the usual
//! places and sets the variable on its own git commands only. It never makes
//! one up: a socket counts only when something answers on it.
//!
//! On Windows, OpenSSH's agent is a named pipe that needs no variable, so
//! nothing here applies there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::store::Store;

/// The variable ssh and ssh-keygen read the agent's socket from.
pub const VAR: &str = "SSH_AUTH_SOCK";

/// Tests name the places to look instead of the usual ones: socket paths
/// separated like `PATH`. Empty means look nowhere.
pub const PLACES_VAR: &str = "EOM_SSH_AGENT_PLACES";

/// How this process reaches an SSH agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Agent {
    /// `SSH_AUTH_SOCK` was set when the process started.
    Env,
    /// It wasn't, and EO Mini found an agent answering here.
    Found(PathBuf),
    /// Neither: git's SSH and SSH signing can't use an agent.
    Missing,
    /// Windows: OpenSSH's agent needs no variable.
    NotNeeded,
}

impl Agent {
    /// Whether git can reach an agent this way.
    pub fn reachable(&self) -> bool {
        !matches!(self, Agent::Missing)
    }

    /// In words, for `eom doctor`.
    pub fn describe(&self) -> String {
        match self {
            Agent::Env => format!("it had {VAR}"),
            Agent::Found(p) => format!("it found the agent at {}", p.display()),
            Agent::Missing => format!("it had no {VAR} and found no agent"),
            Agent::NotNeeded => "Windows needs no agent variable".to_string(),
        }
    }
}

/// What an `eom mcp` saw of the SSH agent, kept in the project's store for
/// `eom doctor` under `mcp_ssh_agent:<host kind>`, the newest run's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub at: i64,
    /// `env`, `found`, `missing` or `not_needed`.
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
}

impl Record {
    pub fn of(agent: &Agent, at: i64) -> Record {
        let (name, socket) = match agent {
            Agent::Env => ("env", None),
            Agent::Found(p) => ("found", Some(p.display().to_string())),
            Agent::Missing => ("missing", None),
            Agent::NotNeeded => ("not_needed", None),
        };
        Record {
            at,
            agent: name.to_string(),
            socket,
        }
    }

    pub fn agent(&self) -> Agent {
        match self.agent.as_str() {
            "env" => Agent::Env,
            "found" => Agent::Found(PathBuf::from(self.socket.clone().unwrap_or_default())),
            "not_needed" => Agent::NotNeeded,
            _ => Agent::Missing,
        }
    }
}

/// The store key for a kind of host, as `hosts::host_kind` names it.
pub fn record_key(kind: &str) -> String {
    format!("mcp_ssh_agent:{kind}")
}

/// Keeps what this process sees of the agent for `eom doctor`.
pub fn record(store: &Store, kind: &str, at: i64) -> anyhow::Result<()> {
    let r = Record::of(state(), at);
    store.set_meta(&record_key(kind), &serde_json::to_string(&r)?)
}

/// The newest record for a kind of host, if an `eom mcp` left one.
pub fn recorded(store: &Store, kind: &str) -> Option<Record> {
    let text = store.meta(&record_key(kind)).ok()??;
    serde_json::from_str(&text).ok()
}

/// How this process reaches an SSH agent, looked up once.
pub fn state() -> &'static Agent {
    static STATE: OnceLock<Agent> = OnceLock::new();
    STATE.get_or_init(|| {
        if cfg!(windows) {
            return Agent::NotNeeded;
        }
        if std::env::var_os(VAR).is_some_and(|v| !v.is_empty()) {
            return Agent::Env;
        }
        match lookup() {
            Some(p) => Agent::Found(p),
            None => Agent::Missing,
        }
    })
}

/// Sets `SSH_AUTH_SOCK` on a git command when this process lacks it and an
/// agent was found. Leaves a variable this process has alone.
pub fn apply(cmd: &mut Command) {
    if let Agent::Found(p) = state() {
        cmd.env(VAR, p);
    }
}

/// Looks for an agent regardless of this process's own `SSH_AUTH_SOCK`: what
/// a process started without it would find. `None` on Windows.
pub fn lookup() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    if let Some(list) = std::env::var_os(PLACES_VAR) {
        return std::env::split_paths(&list).find(|p| answers(p));
    }
    let session = session_value();
    candidates(
        &|k| std::env::var_os(k),
        dirs::home_dir().as_deref(),
        uid(),
        session.as_deref(),
    )
    .into_iter()
    .find(|p| answers(p))
}

/// Where an agent's socket may be, most likely first: what the login session
/// says (systemd's user environment, or launchd's on macOS), then the
/// sockets common agents make: OpenSSH's systemd user unit, GNOME's gcr and
/// keyring, gpg-agent's SSH socket, and 1Password.
pub fn candidates(
    env: &dyn Fn(&str) -> Option<OsString>,
    home: Option<&Path>,
    uid: Option<u32>,
    session: Option<&str>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(s) = session.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(s));
    }
    let runtime = env("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| uid.map(|u| PathBuf::from(format!("/run/user/{u}"))));
    if let Some(r) = &runtime {
        for rel in [
            "ssh-agent.socket",
            "openssh_agent",
            "gcr/ssh",
            "keyring/ssh",
            "gnupg/S.gpg-agent.ssh",
        ] {
            out.push(r.join(rel));
        }
    }
    if let Some(g) = env("GNUPGHOME").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(g).join("S.gpg-agent.ssh"));
    }
    if let Some(h) = home {
        out.push(h.join(".gnupg/S.gpg-agent.ssh"));
        out.push(h.join(".1password/agent.sock"));
        out.push(h.join("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"));
    }
    let mut seen = Vec::new();
    out.retain(|p| {
        let new = !seen.contains(p);
        seen.push(p.clone());
        new
    });
    out
}

/// `SSH_AUTH_SOCK` from `systemctl --user show-environment`'s output.
pub fn from_systemd(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("SSH_AUTH_SOCK="))
        .map(|v| v.trim().trim_matches(|c| c == '\'' || c == '"').to_string())
        .filter(|v| !v.is_empty())
}

/// What the login session says the agent is.
fn session_value() -> Option<String> {
    if cfg!(target_os = "macos") {
        quick_output("launchctl", &["getenv", VAR]).map(|s| s.trim().to_string())
    } else {
        quick_output("systemctl", &["--user", "show-environment"]).and_then(|s| from_systemd(&s))
    }
}

/// Whether an agent answers on `path`: it is a socket something listens on.
#[cfg(unix)]
pub fn answers(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(not(unix))]
pub fn answers(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn uid() -> Option<u32> {
    // SAFETY: getuid has no preconditions and can't fail.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn uid() -> Option<u32> {
    None
}

/// A short command's stdout, or `None` if it fails or takes over two seconds.
fn quick_output(prog: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out)
}

/// Whether a remote URL is reached over SSH: `ssh://…`, or git's short
/// `user@host:path` form. A local path, Windows drive letters included, isn't.
pub fn is_ssh_url(url: &str) -> bool {
    let u = url.trim();
    if let Some((scheme, _)) = u.split_once("://") {
        return scheme.eq_ignore_ascii_case("ssh") || scheme.eq_ignore_ascii_case("git+ssh");
    }
    match u.find(':') {
        // `C:\repo` or `C:/repo` is a drive letter.
        Some(i) if i == 1 && u.as_bytes()[0].is_ascii_alphabetic() => false,
        Some(i) => {
            let host = &u[..i];
            !host.is_empty() && !host.contains('/') && !host.contains('\\')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_output_names_the_socket() {
        let text = "HOME=/home/a\nSSH_AUTH_SOCK=/run/user/1000/ssh-agent.socket\nPATH=/usr/bin\n";
        assert_eq!(
            from_systemd(text).as_deref(),
            Some("/run/user/1000/ssh-agent.socket")
        );
        assert_eq!(
            from_systemd("SSH_AUTH_SOCK='/tmp/a b'\n").as_deref(),
            Some("/tmp/a b")
        );
        assert_eq!(from_systemd("HOME=/home/a\nSSH_AUTH_SOCK=\n"), None);
        assert_eq!(from_systemd(""), None);
    }

    #[test]
    fn candidates_put_the_session_first_and_fall_back_to_the_runtime_folder() {
        let env = |k: &str| match k {
            "GNUPGHOME" => Some(OsString::from("/g")),
            _ => None,
        };
        let c = candidates(&env, Some(Path::new("/h")), Some(1000), Some("/s/agent"));
        assert_eq!(c[0], PathBuf::from("/s/agent"));
        assert!(c.contains(&PathBuf::from("/run/user/1000/ssh-agent.socket")));
        assert!(c.contains(&PathBuf::from("/run/user/1000/gcr/ssh")));
        assert!(c.contains(&PathBuf::from("/run/user/1000/keyring/ssh")));
        assert!(c.contains(&PathBuf::from("/run/user/1000/gnupg/S.gpg-agent.ssh")));
        assert!(c.contains(&PathBuf::from("/g/S.gpg-agent.ssh")));
        assert!(c.contains(&PathBuf::from("/h/.gnupg/S.gpg-agent.ssh")));
        assert!(c.contains(&PathBuf::from("/h/.1password/agent.sock")));

        let env = |k: &str| (k == "XDG_RUNTIME_DIR").then(|| OsString::from("/xdg"));
        let c = candidates(&env, None, Some(1000), None);
        assert_eq!(c[0], PathBuf::from("/xdg/ssh-agent.socket"));
        assert!(!c.iter().any(|p| p.starts_with("/run/user")));
    }

    #[test]
    fn records_round_trip() {
        for a in [
            Agent::Env,
            Agent::Found(PathBuf::from("/run/user/1000/gcr/ssh")),
            Agent::Missing,
            Agent::NotNeeded,
        ] {
            let r = Record::of(&a, 5);
            let back: Record = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
            assert_eq!(back.agent(), a);
            assert_eq!(a.reachable(), a != Agent::Missing);
        }
    }

    #[test]
    fn ssh_urls() {
        for u in [
            "git@github.com:rockarxiv/eo-mini.git",
            "ssh://git@github.com/rockarxiv/eo-mini.git",
            "SSH://host/x",
            "git+ssh://host/x",
            "host:path/x",
        ] {
            assert!(is_ssh_url(u), "{u}");
        }
        for u in [
            "https://github.com/rockarxiv/eo-mini.git",
            "file:///tmp/x",
            "/tmp/origin.git",
            "../origin",
            "C:\\repos\\origin.git",
            "C:/repos/origin.git",
            "",
        ] {
            assert!(!is_ssh_url(u), "{u}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_socket_something_listens_on_counts() {
        // The verify sandbox's TMPDIR can exceed the Unix socket path limit.
        let tmp = tempfile::tempdir_in("/tmp")
            .or_else(|_| tempfile::tempdir_in("."))
            .unwrap();
        let live = tmp.path().join("live.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        let dead = tmp.path().join("dead.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        let file = tmp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(answers(&live));
        // A process that another test is starting at this moment can hold a
        // copy of the closed listener until it execs (a fork copies open
        // files), so the dead socket may answer for a moment longer.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while answers(&dead) {
            assert!(
                std::time::Instant::now() < until,
                "a socket nobody listens on"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!answers(&file));
        assert!(!answers(&tmp.path().join("missing")));
    }
}
