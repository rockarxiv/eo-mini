//! Processes: is one still alive, who is its parent, and when did it start.
//!
//! A process id can be reused, so EO Mini records a process's start time with
//! its id and only counts it alive while both match (plan §7). On Linux this
//! reads `/proc`; elsewhere it asks `ps`.

use std::process::Command;

/// What EO Mini knows about a running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub pid: u32,
    pub ppid: u32,
    /// A number that changes when the process id is reused: its start time.
    pub start: i64,
    /// The program's short name, like `claude` or `bash`.
    pub name: String,
    /// A zombie has ended but hasn't been reaped, and a process that is
    /// exiting is on its way out; both count as gone.
    pub zombie: bool,
}

/// Information about `pid`, or `None` when there's no such process.
pub fn info(pid: u32) -> Option<Info> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        linux_info(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        ps_info(pid)
    }
}

#[cfg(target_os = "linux")]
fn linux_info(pid: u32) -> Option<Info> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name is in parentheses and may itself hold spaces or parentheses.
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat[open + 1..close].to_string();
    let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state), rest[1] field 4 (ppid), rest[19] field 22 (starttime).
    let state = rest.first()?;
    let ppid: u32 = rest.get(1)?.parse().ok()?;
    let start: i64 = rest.get(19)?.parse().ok()?;
    Some(Info {
        pid,
        ppid,
        start,
        name,
        zombie: *state == "Z" || *state == "X",
    })
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn ps_info(pid: u32) -> Option<Info> {
    let out = Command::new("ps")
        .args(["-o", "ppid=,stat=,lstart=,comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let parts: Vec<&str> = line.split_whitespace().collect();
    // ppid, stat, then lstart as five words ("Thu Dec 11 13:26:47 2026"), then the
    // command, which a process that is exiting may no longer show.
    if parts.len() < 7 {
        return None;
    }
    let ppid: u32 = parts[0].parse().ok()?;
    // `Z` is a zombie; on macOS `E` marks a process that is trying to exit.
    let zombie = parts[1].starts_with('Z') || parts[1].contains('E');
    let start = stable_hash(&parts[2..7].join(" "));
    let comm = parts[7..].join(" ");
    let name = comm.rsplit('/').next().unwrap_or(&comm).to_string();
    Some(Info {
        pid,
        ppid,
        start,
        name,
        zombie,
    })
}

/// A hash that stays the same across runs and machines (FNV-1a), kept positive.
fn stable_hash(s: &str) -> i64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (h >> 1) as i64
}

/// The start time of `pid`, if it's running.
pub fn start_time(pid: u32) -> Option<i64> {
    info(pid).filter(|i| !i.zombie).map(|i| i.start)
}

/// Whether `pid` is running and, when `start` is given, is the same process
/// that was recorded (its start time matches).
pub fn alive(pid: u32, start: Option<i64>) -> bool {
    match info(pid) {
        Some(i) if !i.zombie => start.is_none_or(|s| s == i.start),
        _ => false,
    }
}

/// This process's own id.
pub fn me() -> u32 {
    std::process::id()
}

/// Sends `signal` to a whole process group. Returns whether it was delivered.
pub fn kill_group(pgid: u32, signal: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    // SAFETY: kill(2) with a negative pid signals a process group; it takes plain integers.
    unsafe { libc::kill(-(pgid as i32), signal) == 0 }
}

pub const SIGTERM: i32 = libc::SIGTERM;
pub const SIGKILL: i32 = libc::SIGKILL;

/// The names of the agent hosts EO Mini knows, as their processes call themselves.
pub const HOST_NAMES: &[&str] = &["claude", "codex"];

/// The host session process an `eom mcp` runs under: the nearest ancestor that
/// is a known agent host (plan §7). The plugin's shim `exec`s the binary and a
/// monitor runs through a shell, so walking up finds the same process from both.
/// When no ancestor is a known host, the direct parent stands in for it.
///
/// `EOM_HOST_PID` names the session process outright, for wrappers and tests
/// that run EO Mini under a host EO Mini doesn't know.
pub fn host_session() -> Option<Info> {
    if let Ok(pid) = std::env::var("EOM_HOST_PID")
        && let Ok(pid) = pid.trim().parse::<u32>()
    {
        return info(pid);
    }
    let me = info(me())?;
    let parent = info(me.ppid);
    let mut pid = me.ppid;
    for _ in 0..32 {
        let Some(i) = info(pid) else { break };
        let lower = i.name.to_ascii_lowercase();
        if HOST_NAMES
            .iter()
            .any(|h| lower == *h || lower.starts_with(&format!("{h}-")))
        {
            return Some(i);
        }
        if i.ppid <= 1 || i.ppid == pid {
            break;
        }
        pid = i.ppid;
    }
    parent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_itself() {
        let i = info(me()).expect("this process");
        assert_eq!(i.pid, me());
        assert!(!i.zombie);
        assert!(alive(me(), Some(i.start)));
        assert!(!alive(me(), Some(i.start + 1)));
    }

    #[test]
    fn a_finished_process_is_gone() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!alive(pid, None));
    }

    #[test]
    fn ps_agrees_on_the_parent() {
        let i = ps_info(me()).expect("ps sees this process");
        assert_eq!(i.ppid, info(me()).unwrap().ppid);
    }

    #[test]
    fn hashes_are_stable() {
        assert_eq!(
            stable_hash("Thu Dec 11 13:26:47 2026"),
            stable_hash("Thu Dec 11 13:26:47 2026")
        );
        assert_ne!(stable_hash("a"), stable_hash("b"));
        assert!(stable_hash("x") >= 0);
    }
}
