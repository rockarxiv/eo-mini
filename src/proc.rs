//! Processes: is one still alive, who is its parent, and when did it start.
//!
//! A process id can be reused, so EO Mini records a process's start time with
//! its id and only counts it alive while both match (plan §7). On Linux this
//! reads `/proc`, on Windows it asks the system (`crate::win`); elsewhere it
//! asks `ps`.
//!
//! A job runs in a group that stops together: on Unix its own process group,
//! stopped with a signal; on Windows a job object that the runner puts itself
//! in (`enter_job_group`), so its children and theirs join it too.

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
    #[cfg(windows)]
    {
        crate::win::process_info(pid)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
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

#[cfg(unix)]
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
#[cfg_attr(windows, allow(dead_code))]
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
///
/// On Windows there are no signals: the job object of the runner `pgid`
/// names is ended, which stops every process in it at once, and a runner
/// that never made one is ended on its own.
pub fn kill_group(pgid: u32, signal: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: kill(2) with a negative pid signals a process group; it takes plain integers.
        unsafe { libc::kill(-(pgid as i32), signal) == 0 }
    }
    #[cfg(windows)]
    {
        let _ = signal;
        crate::win::end_job_group(pgid)
    }
}

/// Stops `root` and every process under it, so that nothing a timed-out
/// script started outlives it into the item's cleanup. Each round freezes the
/// processes it finds (SIGSTOP), so none can start another, until a round
/// finds no new one; then all of them are killed. Returns their ids.
#[cfg(unix)]
pub fn kill_tree(root: u32) -> Vec<u32> {
    let mut seen: Vec<u32> = Vec::new();
    for _ in 0..10 {
        let new: Vec<u32> = descendants(root)
            .into_iter()
            .filter(|p| !seen.contains(p))
            .collect();
        if new.is_empty() {
            break;
        }
        for p in &new {
            // SAFETY: kill(2) takes plain integers.
            unsafe { libc::kill(*p as i32, libc::SIGSTOP) };
        }
        seen.extend(new);
    }
    for p in &seen {
        // SAFETY: as above.
        unsafe { libc::kill(*p as i32, libc::SIGKILL) };
    }
    seen
}

/// `root` and every process below it, from a snapshot of the process table.
#[cfg(unix)]
fn descendants(root: u32) -> Vec<u32> {
    let table = parents();
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        for (pid, ppid) in &table {
            if *ppid == p && !out.contains(pid) {
                out.push(*pid);
            }
        }
        i += 1;
    }
    out
}

/// Every process with its parent.
#[cfg(unix)]
fn parents() -> Vec<(u32, u32)> {
    #[cfg(target_os = "linux")]
    {
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| linux_info(pid).map(|i| (pid, i.ppid)))
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output() else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace();
                Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
            })
            .collect()
    }
}

#[cfg(unix)]
pub const SIGTERM: i32 = libc::SIGTERM;
#[cfg(unix)]
pub const SIGKILL: i32 = libc::SIGKILL;
// Windows has no signals; `kill_group` ignores these there.
#[cfg(windows)]
pub const SIGTERM: i32 = 15;
#[cfg(windows)]
pub const SIGKILL: i32 = 9;

/// Puts this process at the head of its own group, which every process it
/// starts joins. On Unix the engine already starts the runner in its own
/// process group, so this does nothing there. On Windows it makes a named job
/// object, kept open until this process ends: ending this process ends the
/// group, and `kill_group` from any process ends it early.
pub fn enter_job_group() {
    #[cfg(windows)]
    crate::win::enter_job_group();
}

/// Lets this process, a job's runner, live through a hang-up (SIGHUP).
///
/// Unix hangs up a whole process group when the group is orphaned while a
/// process in it is stopped, and `kill_tree` stops processes in the runner's
/// own group. Without this, the runner could be ended in the middle of
/// stopping a script at its time limit, before it wrote that down, and its
/// job was taken for dead. The group is orphaned when the process that started
/// the runner ends, which is often another runner. On macOS it also happened
/// with that process still there, as the stopped script's own processes ended,
/// when all of them ran in launchd's session.
///
/// It's a handler that does nothing, not `SIG_IGN`: the scripts a runner
/// starts would inherit an ignored signal, and a handler they don't.
pub fn outlive_hang_up() {
    #[cfg(unix)]
    {
        extern "C" fn nothing(_: libc::c_int) {}
        let handler = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler does nothing, which is async-signal-safe.
        unsafe { libc::signal(libc::SIGHUP, handler) };
    }
}

/// Sets how `cmd` starts a job's runner so it leads a group of its own: its
/// own process group on Unix, so a signal reaches its whole tree; on Windows
/// a new console process group without a window, out of the caller's job
/// where the caller's job allows that, so it outlives the session like it
/// does on Unix.
pub fn detach_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::win::DETACHED_GROUP_FLAGS);
    }
}

/// Starts `cmd` with `detach_group`'s settings. On Windows a caller in a job
/// that doesn't allow breaking away refuses the breakaway flag, so the start
/// is tried again without it.
pub fn spawn_detached(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    detach_group(cmd);
    match cmd.spawn() {
        Ok(c) => Ok(c),
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(5) => {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(crate::win::DETACHED_GROUP_FLAGS & !crate::win::BREAKAWAY_FROM_JOB);
            cmd.spawn()
        }
        Err(e) => Err(e),
    }
}

/// Every running process whose program is `eom`, other than this one, by id.
pub fn other_eom_processes() -> Vec<u32> {
    #[cfg(windows)]
    {
        crate::win::processes_named("eom")
            .into_iter()
            .filter(|p| *p != me())
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Whether this person runs a program called `name`.
pub fn mine_named(name: &str) -> bool {
    #[cfg(windows)]
    {
        !crate::win::processes_named(name).is_empty()
    }
    #[cfg(not(windows))]
    {
        // macOS gives the program's whole path.
        let Ok(out) = Command::new("ps").args(["x", "-o", "comm="]).output() else {
            return false;
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.trim().rsplit('/').next() == Some(name))
    }
}

/// The names of the agent hosts EO Mini knows, as their processes call themselves.
pub const HOST_NAMES: &[&str] = &["claude", "codex"];

/// Shells that sit between a host and eom on Windows (see `host_session`).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_shell(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "sh" | "bash" | "dash" | "cmd" | "powershell" | "pwsh"
    )
}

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
    let mut parent = info(me.ppid);
    // On Windows the plugin's shim runs in Git Bash, which starts eom as a
    // child instead of replacing itself, so each launch has a shell of its own
    // between eom and the session. The first ancestor past those shells stands
    // in for the session when no known host is found.
    if cfg!(windows) {
        let mut p = parent.clone();
        for _ in 0..8 {
            match p {
                Some(i) if is_shell(&i.name) && i.ppid > 0 && i.ppid != i.pid => p = info(i.ppid),
                _ => break,
            }
        }
        if p.is_some() {
            parent = p;
        }
    }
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
        let mut child = if cfg!(windows) {
            Command::new("cmd").args(["/c", "exit"]).spawn().unwrap()
        } else {
            Command::new("true").spawn().unwrap()
        };
        let pid = child.id();
        child.wait().unwrap();
        assert!(!alive(pid, None));
    }

    #[cfg(unix)]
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
