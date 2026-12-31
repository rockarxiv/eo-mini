//! Job processes and their files (plan §8).
//!
//! A job runs as `eom job run`, detached in its own process group. It runs one
//! shipped script through `eom script-run`, writes its result to
//! `<project data>/jobs/<id>.json`, then does the bookkeeping itself and starts
//! the next due job, so jobs carry themselves forward without anyone polling.
//! While it runs the job it holds a lock on `<id>.lock`, which is how others
//! tell a running job from a dead one; the pid and its start time are only
//! asked when there's no lock file.
//!
//! `eom job wait` reads only those files, never the store, so it works inside
//! an agent's command sandbox.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::ids;
use crate::paths;
use crate::proc;
use crate::shipped::{self, Input, Output};
use crate::store::Store;

/// How long `eom job wait` waits before it says to call again. Host command
/// tools stop a command after a minute or two; this stays under that.
pub const WAIT_DEFAULT: Duration = Duration::from_secs(50);

/// How long the `job_wait` MCP tool waits by default, and at most. Hosts end
/// an MCP call after about a minute; this stays well under that.
pub const TOOL_WAIT_DEFAULT: Duration = Duration::from_secs(30);
pub const TOOL_WAIT_MAX: Duration = Duration::from_secs(45);

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("jobs")
}

pub fn result_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.json"))
}

pub fn pid_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.pid"))
}

/// The file a job's runner keeps locked for as long as it runs the job, so
/// whether it's still running is the operating system's answer, not a guess
/// from the process table (which `ps` on macOS can briefly get wrong).
pub fn lock_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.lock"))
}

pub fn log_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.log"))
}

/// The job's run log: its script's input, the commands a shipped script ran
/// and what the script wrote (see [`crate::runlog`]).
pub fn script_log_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.script.log"))
}

/// Whether `id` has the shape of a job id, so it's safe in a file name.
pub fn valid_id(id: &str) -> bool {
    id.len() > 2
        && id.len() <= 40
        && id.starts_with("j_")
        && id[2..].chars().all(|c| c.is_ascii_alphanumeric())
}

/// What a finished job wrote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobResult {
    pub job: String,
    pub exit_status: Option<i32>,
    pub output: Option<Output>,
    pub error: Option<String>,
    /// Why a job with no output failed, when the runner knows: `timeout`,
    /// `dead` or `host_sandbox` (plan §7, §12). Otherwise EO Mini works it
    /// out from the output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    pub finished_at: i64,
}

impl JobResult {
    pub fn failure(job: &str, error: String) -> JobResult {
        JobResult {
            job: job.to_string(),
            exit_status: None,
            output: None,
            error: Some(error),
            cause: None,
            finished_at: ids::now_ms(),
        }
    }

    /// The same failure, with the cause the runner knows.
    pub fn because(mut self, cause: &str) -> JobResult {
        self.cause = Some(cause.to_string());
        self
    }
}

/// A script that ran past its time limit.
#[derive(Debug)]
struct TimedOut(String);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TimedOut {}

pub fn read_result(data_dir: &Path, id: &str) -> Option<JobResult> {
    let text = fs::read_to_string(result_path(data_dir, id)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Removes a job's files from an earlier start.
pub fn clear_files(data_dir: &Path, id: &str) {
    let _ = fs::remove_file(result_path(data_dir, id));
    let _ = fs::remove_file(pid_path(data_dir, id));
    let _ = fs::remove_file(lock_path(data_dir, id));
}

/// Locks the job's lock file for this runner and keeps it locked until the
/// returned file is dropped or the process ends, however it ends. The file is
/// locked under another name first and then moved into place, so nobody ever
/// sees it there unlocked while the runner lives. `None` where the file
/// system can't lock: then there's no lock file, and the job is told by its
/// process as before.
fn hold_lock(data_dir: &Path, id: &str) -> Option<fs::File> {
    let path = lock_path(data_dir, id);
    let tmp = path.with_file_name(format!(".{id}.{}.lock-eom", std::process::id()));
    let held = fs::File::create(&tmp)
        .and_then(|f| f.lock().map(|()| f))
        .and_then(|f| fs::rename(&tmp, &path).map(|()| f));
    if held.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    held.ok()
}

/// Whether the job's runner is gone, by its lock: `Some(false)` while a
/// runner holds it, `Some(true)` once nothing does, `None` when there's no
/// lock file to tell by (the runner hasn't started yet, or an older `eom`
/// started it), so the caller goes by the process instead.
pub fn runner_gone(data_dir: &Path, id: &str) -> Option<bool> {
    let file = fs::File::open(lock_path(data_dir, id)).ok()?;
    match file.try_lock_shared() {
        Ok(()) => Some(true),
        Err(fs::TryLockError::WouldBlock) => Some(false),
        Err(fs::TryLockError::Error(_)) => None,
    }
}

/// Checks that this process may write job files, which it can't inside a
/// host's command sandbox.
pub fn probe_writable(dir: &Path) -> Result<()> {
    let sandboxed = std::env::var_os("CODEX_SANDBOX").is_some();
    let probe = dir.join(format!(".probe-{}", std::process::id()));
    let ok = paths::ensure_private_dir(dir).is_ok() && fs::write(&probe, b"").is_ok();
    let _ = fs::remove_file(&probe);
    if !ok || sandboxed {
        bail!(
            "this eom can't start jobs here: {} isn't writable{}. Jobs start from `eom mcp` or a plain terminal, not from inside an agent's command sandbox",
            dir.display(),
            if sandboxed {
                " (it runs in a sandbox)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// `eom job run`: runs one job to the end and writes its result.
pub fn run(store_path: &Path, id: &str, eom_bin: &Path) -> Result<JobResult> {
    if !valid_id(id) {
        bail!("`{id}` isn't a job id");
    }
    let data_dir = store_path
        .parent()
        .ok_or_else(|| anyhow!("the store has no folder"))?
        .to_path_buf();
    let store = Store::open(store_path)?;
    let row: Option<(String, String, Option<i64>)> = {
        use rusqlite::OptionalExtension;
        store
            .conn()
            .query_row(
                "SELECT state, spec, time_limit_secs FROM jobs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
    };
    let Some((state, spec, limit)) = row else {
        bail!("there's no job {id}");
    };
    if state != "running" {
        bail!("job {id} is {state}, not running; nothing to do");
    }
    // A runner inside an agent host's command sandbox can't do a job's work
    // (plan §12: `host_sandbox`, the person's to fix).
    if std::env::var_os("CODEX_SANDBOX").is_some() {
        let res = JobResult::failure(
            id,
            "the job's runner found itself inside an agent host's command sandbox; jobs start from `eom mcp` or a plain terminal".to_string(),
        )
        .because("host_sandbox");
        paths::write_atomic(
            &result_path(&data_dir, id),
            &serde_json::to_string(&res).expect("serializing a job result"),
        )?;
        return Ok(res);
    }
    // Everything this job starts stops with it (on Windows, a job object).
    proc::enter_job_group();
    let me = proc::me();
    let start = proc::start_time(me);
    paths::ensure_private_dir(&dir(&data_dir))?;
    probe_signals();
    probe(&format!("runner start {id}"));
    // Held until this runner has written the job's result and returns (or
    // ends some other way): while it's held, nobody takes the job for dead.
    let _running = hold_lock(&data_dir, id);
    paths::write_atomic(
        &pid_path(&data_dir, id),
        &format!("{me} {}\n", start.unwrap_or(0)),
    )?;
    store.conn().execute(
        "UPDATE jobs SET pid = ?1, pid_start_time = ?2 WHERE id = ?3 AND state = 'running' AND pid IS NULL",
        rusqlite::params![me as i64, start, id],
    )?;

    let spec: serde_json::Value =
        serde_json::from_str(&spec).context("the job's spec can't be read")?;
    let script = spec["script"].as_str().unwrap_or_default().to_string();
    let version = spec["version"].as_u64().unwrap_or(0);
    // A project script runs from the copy the item's rules keep, checked
    // against the hash recorded when the job was queued (docs/scripts.md).
    let custom = match spec.get("custom").filter(|c| c.is_object()) {
        Some(c) => match prepare_custom(&store, &data_dir, &script, c, &spec["input"]) {
            Ok(p) => Some(p),
            Err(e) => {
                let res = JobResult::failure(id, format!("{e:#}"));
                paths::write_atomic(
                    &result_path(&data_dir, id),
                    &serde_json::to_string(&res).expect("serializing a job result"),
                )?;
                return Ok(res);
            }
        },
        None => None,
    };
    let label = match &custom {
        Some(_) => format!("the project script {script}"),
        None => format!("eom:{script}@{version}"),
    };
    // The secrets the script declares go in with its input, never into the
    // job's stored spec, and its output is redacted with their values.
    let declared: Vec<String> = match &custom {
        Some(c) => c.secrets.clone(),
        None => crate::scripts::shipped(&script, version as u32)
            .map(|m| m.secrets.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default(),
    };
    let declared: Vec<&str> = declared.iter().map(String::as_str).collect();
    let mut input_value = spec["input"].clone();
    let mut secret_values: Vec<String> = Vec::new();
    if !declared.is_empty() {
        let secrets = crate::secrets::SecretStore {
            conn: store.conn(),
            project_id: store.meta("project_id")?.unwrap_or_default(),
            data_dir: data_dir.clone(),
        }
        .values(&declared)?;
        secret_values = secrets.values().cloned().collect();
        input_value["secrets"] = serde_json::json!(secrets);
    }
    drop(store);
    probe("locked and recorded");
    let input = input_value.to_string();
    let limit = Duration::from_secs(limit.unwrap_or(3600).max(1) as u64);
    // The run log starts with what the script got, its secrets left out.
    let run_log = script_log_path(&data_dir, id);
    let mut shown = spec["input"].clone();
    if let Some(o) = shown.as_object_mut() {
        o.remove("secrets");
    }
    crate::runlog::append(
        &run_log,
        &format!(
            "# {label}, job {id}\n## input\n{}\n## commands",
            crate::runlog::cut(
                &serde_json::to_string_pretty(&shown).unwrap_or_default(),
                crate::runlog::PART_MAX
            )
        ),
        &secret_values,
    );
    let started = std::time::Instant::now();

    let cmd = match &custom {
        Some(c) => {
            let mut cmd = crate::custom::command(&c.program)?;
            cmd.current_dir(&c.cwd);
            cmd
        }
        None => {
            let mut cmd = Command::new(eom_bin);
            cmd.args(["script-run", &format!("{script}@{version}"), "--record"])
                .arg(&run_log);
            cmd
        }
    };
    let ran = run_script(cmd, &label, &input, limit);
    probe("run_script returned");
    crate::runlog::append(
        &run_log,
        &match &ran {
            Ok(r) => format!(
                "## ended: {} after {} ms\n## stdout\n{}{}\n## stderr\n{}",
                match (r.code, r.signal) {
                    (Some(c), _) => format!("exit {c}"),
                    (None, Some(s)) => format!("signal {s}"),
                    (None, None) => "a signal".to_string(),
                },
                started.elapsed().as_millis(),
                crate::runlog::cut(r.stdout.trim_end(), crate::runlog::PART_MAX),
                if r.stdout_cut {
                    "\n[stdout was cut]"
                } else {
                    ""
                },
                crate::runlog::cut(r.stderr.trim_end(), crate::runlog::PART_MAX),
            ),
            Err(e) => format!("## ended after {} ms: {e:#}", started.elapsed().as_millis()),
        },
        &secret_values,
    );
    let res = match ran {
        Ok(ran) => {
            let exit_status = ran.code;
            match ran.answer(&secret_values) {
                Ok(out) => JobResult {
                    job: id.to_string(),
                    exit_status,
                    output: Some(out),
                    error: None,
                    cause: None,
                    finished_at: ids::now_ms(),
                },
                Err((why, cause)) => JobResult {
                    job: id.to_string(),
                    exit_status,
                    output: None,
                    error: Some(format!("{label} {why}")),
                    cause: Some(cause.to_string()),
                    finished_at: ids::now_ms(),
                },
            }
        }
        Err(e) if e.downcast_ref::<TimedOut>().is_some() => {
            JobResult::failure(id, format!("{e:#}")).because("timeout")
        }
        Err(e) => JobResult::failure(id, format!("{e:#}")),
    };
    paths::write_atomic(
        &result_path(&data_dir, id),
        &serde_json::to_string(&res).expect("serializing a job result"),
    )?;
    Ok(res)
}

/// A project script, ready to run.
struct Prepared {
    program: PathBuf,
    cwd: PathBuf,
    secrets: Vec<String>,
}

/// Finds the item's kept copy of a project script, checks its hash, and
/// writes it out to run.
fn prepare_custom(
    store: &Store,
    data_dir: &Path,
    script: &str,
    custom: &serde_json::Value,
    input: &serde_json::Value,
) -> Result<Prepared> {
    let snapshot = custom["snapshot"]
        .as_i64()
        .ok_or_else(|| anyhow!("the job doesn't name the item's rules"))?;
    let rules = crate::snapshot::load(store.conn(), snapshot)?;
    let kept = rules
        .custom_scripts
        .get(script)
        .ok_or_else(|| anyhow!("the item's rules don't hold the project script {script}"))?;
    if custom["hash"].as_str() != Some(kept.hash.as_str()) {
        bail!("the project script {script} in the item's rules doesn't match the job's hash");
    }
    let manifest = kept.parsed()?;
    let program = crate::custom::materialize(data_dir, kept)?;
    let worktree = input["worktree"]
        .as_str()
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    let cwd = worktree
        .or_else(|| input["repo"].as_str().map(PathBuf::from))
        .ok_or_else(|| anyhow!("the job's input names no folder to run in"))?;
    Ok(Prepared {
        program,
        cwd,
        secrets: manifest.secrets,
    })
}

/// The most of a script's stdout EO Mini reads: an answer is one small JSON
/// object, so more than this is no answer.
pub const STDOUT_MAX: usize = 1 << 20;
/// How much of the end of a script's stderr EO Mini keeps.
pub const STDERR_KEEP: usize = 64 << 10;

/// How a script's process ended (plan §8).
#[derive(Debug)]
pub struct Ran {
    /// Its exit status, when it exited.
    pub code: Option<i32>,
    /// The signal that stopped it, on Unix, when one did.
    pub signal: Option<i32>,
    /// Its stdout, up to `STDOUT_MAX`.
    pub stdout: String,
    /// Whether it wrote more than `STDOUT_MAX` on stdout.
    pub stdout_cut: bool,
    /// The last `STDERR_KEEP` bytes of its stderr.
    pub stderr: String,
}

impl Ran {
    /// The script's answer, which counts only when it exited with status 0
    /// and wrote one JSON object on stdout. Otherwise why it doesn't count
    /// (to follow the script's name) and the failure's cause.
    pub fn answer(
        &self,
        secrets: &[String],
    ) -> std::result::Result<Output, (String, &'static str)> {
        let said = if self.stderr.trim().is_empty() {
            String::new()
        } else {
            format!(
                "; it said: {}",
                crate::scan::redact(&shipped::tail(&self.stderr, 1000), secrets)
            )
        };
        let parsed = if self.stdout_cut {
            None
        } else {
            serde_json::from_str::<Output>(self.stdout.trim()).ok()
        };
        match (self.code, parsed) {
            (Some(0), Some(out)) => Ok(Output {
                state: crate::scan::redact_json(&out.state, secrets),
                result: out.result,
                comment: out.comment.map(|c| crate::scan::redact(&c, secrets)),
                entry: crate::scan::redact_json(&out.entry, secrets),
            }),
            (Some(0), None) if self.stdout_cut => Err((
                format!(
                    "wrote more than {} MiB on stdout, so it gave no result{said}",
                    STDOUT_MAX >> 20
                ),
                "bad_output",
            )),
            (Some(0), None) => Err((format!("gave no result{said}"), "bad_output")),
            (Some(code), out) => Err((
                format!(
                    "exited with status {code}{}, so its answer doesn't count{said}",
                    out.map(|o| format!(" after answering `{}`", o.result))
                        .unwrap_or_default()
                ),
                "exit",
            )),
            (None, _) => Err((
                format!(
                    "was stopped by {}{said}",
                    self.signal
                        .map(|s| format!("signal {s}"))
                        .unwrap_or_else(|| "a signal".to_string())
                ),
                "exit",
            )),
        }
    }
}

/// Reads `r` to the end, keeping at most `max` bytes: the first ones when
/// `keep_end` is false, the last ones when it is true. Returns whether any
/// were dropped.
fn read_bounded(mut r: impl Read, max: usize, keep_end: bool) -> (Vec<u8>, bool) {
    let mut kept: Vec<u8> = Vec::new();
    let mut cut = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if keep_end {
            kept.extend_from_slice(&buf[..n]);
            if kept.len() > max {
                let drop = kept.len() - max;
                kept.drain(..drop);
                cut = true;
            }
        } else if kept.len() < max {
            let room = max - kept.len();
            kept.extend_from_slice(&buf[..n.min(room)]);
            cut |= n > room;
        } else {
            // Keep reading so the script isn't stopped by a full pipe.
            cut = true;
        }
    }
    (kept, cut)
}

/// Stops a script that ran past its limit, with everything it started, and
/// waits for them to end, so its item's cleanup never races them.
fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        probe("stopping");
        let tree = proc::kill_tree(child.id());
        probe(&format!("killed {tree:?}"));
        let w = child.wait();
        probe(&format!("waited {w:?}"));
        let until = Instant::now() + Duration::from_secs(5);
        while tree.iter().any(|p| proc::alive(*p, None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    #[cfg(not(unix))]
    {
        // On Windows the runner's job object ends the rest with the runner.
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(unix)]
pub fn probe(what: &str) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() % 1_000_000;
    let (pid, ppid, pg, sid) = unsafe { (libc::getpid(), libc::getppid(), libc::getpgrp(), libc::getsid(0)) };
    eprintln!("[{t} {pid} ppid {ppid} pg {pg} sid {sid}] {what}");
}

#[cfg(unix)]
extern "C" fn probe_handler(sig: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    unsafe {
        let from = (*info).si_pid();
        let code = (*info).si_code;
        let line = format!("PROBE SIGNAL {sig} code {code} from pid {from}, my ppid {}\n", libc::getppid());
        libc::write(2, line.as_ptr().cast(), line.len());
        if sig != libc::SIGCONT {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }
}

#[cfg(unix)]
fn probe_signals() {
    for sig in 1..32 {
        if [libc::SIGKILL, libc::SIGSTOP, libc::SIGCHLD, libc::SIGPIPE].contains(&sig) { continue; }
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = probe_handler as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// Runs `cmd` with `input` on stdin, within `limit`.
fn run_script(mut cmd: Command, label: &str, input: &str, limit: Duration) -> Result<Ran> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("can't start {label}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.stdout.take().expect("piped stdout");
    let err = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || read_bounded(out, STDOUT_MAX, false));
    let err_reader = std::thread::spawn(move || read_bounded(err, STDERR_KEEP, true));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(TimedOut(format!(
                "{label} ran past its {}-second limit and was stopped",
                limit.as_secs()
            ))
            .into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // A process the script left running in the background can hold its
    // output open; don't wait on it past a moment.
    let grace = Instant::now() + Duration::from_secs(2);
    while !(out_reader.is_finished() && err_reader.is_finished()) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(20));
    }
    let take = |h: std::thread::JoinHandle<(Vec<u8>, bool)>| {
        if h.is_finished() {
            h.join().unwrap_or_default()
        } else {
            (Vec::new(), false)
        }
    };
    let (stdout, stdout_cut) = take(out_reader);
    let (stderr, _) = take(err_reader);
    if writer.is_finished() {
        let _ = writer.join();
    }
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    };
    #[cfg(not(unix))]
    let signal = None;
    Ok(Ran {
        code: status.code(),
        signal,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stdout_cut,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// `eom script-run`: runs a shipped script in this process.
pub fn script_run(script: &str, stdin: &str, record: Option<&Path>) -> Result<Output> {
    let (name, version) = script
        .strip_prefix("eom:")
        .unwrap_or(script)
        .split_once('@')
        .ok_or_else(|| anyhow!("name the script with its version, like worktree@1"))?;
    let version: u32 = version
        .parse()
        .map_err(|_| anyhow!("`{script}` has a version that isn't a number"))?;
    let input: Input =
        serde_json::from_str(stdin).context("the script's input isn't valid JSON")?;
    if let Some(path) = record {
        // The git and gh commands go to the job's run log, redacted with the
        // secrets the script was given.
        let secrets = serde_json::from_str::<serde_json::Value>(stdin)
            .ok()
            .and_then(|v| v["secrets"].as_object().cloned())
            .map(|o| {
                o.values()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        crate::runlog::record_to(path, secrets);
    }
    shipped::run(name, version, &input)
}

/// What `eom job wait` found.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Waited {
    /// The job wrote its result.
    Ended {
        job: String,
        result: Option<String>,
        comment: Option<String>,
        error: Option<String>,
    },
    /// The job's process is gone and it wrote no result.
    Stopped { job: String },
    /// Still running when the wait ran out: call again.
    Running { job: String, waited_secs: u64 },
}

impl Waited {
    pub fn message(&self) -> String {
        match self {
            Waited::Ended {
                job,
                result,
                comment,
                error,
            } => {
                let mut s = match result {
                    Some(r) => format!("Job {job} ended: {r}."),
                    None => format!("Job {job} ended without a result."),
                };
                if let Some(c) = comment.as_deref().or(error.as_deref()) {
                    s.push(' ');
                    s.push_str(c);
                }
                s
            }
            Waited::Stopped { job } => format!(
                "Job {job} stopped without writing a result. EO Mini notices this on its next check and retries it if that's safe; `eom status` shows where the item is."
            ),
            Waited::Running { job, waited_secs } => format!(
                "Job {job} is still running after {waited_secs} seconds. Call `eom job wait {job}` again."
            ),
        }
    }
}

/// Waits up to `timeout` for a job's result file.
pub fn wait(data_dir: &Path, id: &str, timeout: Duration) -> Result<Waited> {
    if !valid_id(id) {
        bail!("`{id}` isn't a job id; they look like j_ followed by letters and digits");
    }
    let started = Instant::now();
    let mut gone_since: Option<Instant> = None;
    loop {
        if let Some(r) = read_result(data_dir, id) {
            return Ok(Waited::Ended {
                job: id.to_string(),
                result: r.output.as_ref().map(|o| o.result.clone()),
                comment: r.output.and_then(|o| o.comment),
                error: r.error,
            });
        }
        let gone = runner_gone(data_dir, id)
            .or_else(|| {
                let t = fs::read_to_string(pid_path(data_dir, id)).ok()?;
                let mut parts = t.split_whitespace();
                let pid: u32 = parts.next()?.parse().ok()?;
                let start: i64 = parts.next()?.parse().ok()?;
                Some(!proc::alive(pid, (start != 0).then_some(start)))
            })
            .unwrap_or(false);
        if gone {
            // Give a result written as the process exited a moment to appear.
            let since = *gone_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(500) {
                return Ok(Waited::Stopped {
                    job: id.to_string(),
                });
            }
        } else {
            gone_since = None;
        }
        if started.elapsed() >= timeout {
            return Ok(Waited::Running {
                job: id.to_string(),
                waited_secs: started.elapsed().as_secs(),
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What `eom script test` saw.
#[derive(Debug, Clone, Serialize)]
pub struct Tested {
    pub script: String,
    pub hash: String,
    pub exit_status: Option<i32>,
    /// The signal that stopped it, on Unix, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    pub output: Option<Output>,
    pub error: Option<String>,
    /// Why it gave no result, as a job would record it: `exit` (it exited
    /// with a status other than 0, or a signal stopped it), `bad_output` or
    /// `timeout`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// Whether the result is one the manifest declares.
    pub declared: bool,
}

impl Tested {
    pub fn message(&self) -> String {
        match (&self.output, &self.error) {
            (Some(o), _) if self.declared => {
                let mut s = format!("{} answered `{}`.", self.script, o.result);
                if let Some(c) = &o.comment {
                    s.push(' ');
                    s.push_str(c);
                }
                s
            }
            (Some(o), _) => format!(
                "{} answered `{}`, which its manifest doesn't declare, so an item would take it as `failed`.",
                self.script, o.result
            ),
            (None, Some(e)) if self.cause.as_deref() == Some("timeout") => {
                format!("{} didn't give a result: {e}", self.script)
            }
            (None, Some(e)) => format!("{} {e}. An item would take that as `failed`.", self.script),
            (None, None) => format!("{} didn't give a result.", self.script),
        }
    }
}

/// `eom script test`: runs the working tree's copy of a project script once,
/// with a sample input (or `input`), its declared secrets and its time limit,
/// as a job would, but for no item.
pub fn test_script(
    engine: &crate::engine::Engine,
    name: &str,
    input: Option<serde_json::Value>,
) -> Result<Tested> {
    let eom_dir = &engine.project.eom_dir;
    let kept = crate::custom::in_tree(eom_dir).remove(name).ok_or_else(|| {
        anyhow!("there's no eom/scripts/{name}.yaml with a program that reads; `eom script list` shows the project's scripts")
    })?;
    let manifest = kept
        .parsed()
        .with_context(|| format!("eom/scripts/{name}.yaml"))?;
    if let Some(p) = crate::custom::check(name, &manifest, Some(kept.content.as_bytes()))
        .into_iter()
        .find(|p| !p.warning)
    {
        bail!(
            "eom/scripts/{name}.yaml has problems; run `eom validate`. First: {} [{}]",
            p.message,
            p.code
        );
    }
    let program = crate::custom::materialize(&engine.data_dir, &kept)?;
    let config = &engine.project.config;
    let mut input = match input {
        Some(v) => v,
        None => serde_json::to_value(crate::custom::Input {
            script: name.to_string(),
            step: "test".to_string(),
            item: crate::custom::InputItem {
                key: format!("{}-0", config.key_prefix),
                title: "A sample item for eom script test".to_string(),
                body: String::new(),
            },
            repo: engine.main_toplevel(),
            base_branch: config.base_branch.clone(),
            github_repo: config.github_repo.clone(),
            forge: crate::shipped::forge::Remote::for_repo(config, &engine.project.repo),
            ..Default::default()
        })?,
    };
    let declared: Vec<&str> = manifest.secrets.iter().map(String::as_str).collect();
    let secrets = engine.secrets().values(&declared)?;
    let secret_values: Vec<String> = secrets.values().cloned().collect();
    if !secrets.is_empty() {
        input["secrets"] = serde_json::json!(secrets);
    }
    let cwd = input["worktree"]
        .as_str()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| engine.main_toplevel());
    let mut cmd = crate::custom::command(&program)?;
    cmd.current_dir(&cwd);
    let label = format!("the project script {name}");
    let limit = Duration::from_secs(manifest.time_limit_secs().max(1));
    let mut tested = Tested {
        script: name.to_string(),
        hash: kept.hash.clone(),
        exit_status: None,
        signal: None,
        output: None,
        error: None,
        cause: None,
        declared: false,
    };
    match run_script(cmd, &label, &input.to_string(), limit) {
        Ok(ran) => {
            tested.exit_status = ran.code;
            tested.signal = ran.signal;
            match ran.answer(&secret_values) {
                Ok(out) => {
                    tested.declared = manifest.answers().contains(&out.result);
                    tested.output = Some(out);
                }
                Err((why, cause)) => {
                    tested.error = Some(why);
                    tested.cause = Some(cause.to_string());
                }
            }
        }
        Err(e) => {
            if e.downcast_ref::<TimedOut>().is_some() {
                tested.cause = Some("timeout".to_string());
            }
            tested.error = Some(format!("{e:#}"))
        }
    }
    Ok(tested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_reads_keep_the_start_of_stdout_and_the_end_of_stderr() {
        let data: Vec<u8> = (0..100u8).collect();
        let (start, cut) = read_bounded(&data[..], 10, false);
        assert_eq!(start, (0..10u8).collect::<Vec<_>>());
        assert!(cut);
        let (end, cut) = read_bounded(&data[..], 10, true);
        assert_eq!(end, (90..100u8).collect::<Vec<_>>());
        assert!(cut);
        let (all, cut) = read_bounded(&data[..], 100, false);
        assert_eq!(all.len(), 100);
        assert!(!cut);
    }
}
