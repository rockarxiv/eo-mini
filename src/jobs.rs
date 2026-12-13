//! Job processes and their files (plan §8).
//!
//! A job runs as `eom job run`, detached in its own process group. It runs one
//! shipped script through `eom script-run`, writes its result to
//! `<project data>/jobs/<id>.json`, then does the bookkeeping itself and starts
//! the next due job, so jobs carry themselves forward without anyone polling.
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

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("jobs")
}

pub fn result_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.json"))
}

pub fn pid_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.pid"))
}

pub fn log_path(data_dir: &Path, id: &str) -> PathBuf {
    dir(data_dir).join(format!("{id}.log"))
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
    let input = input_value.to_string();
    let limit = Duration::from_secs(limit.unwrap_or(3600).max(1) as u64);

    let cmd = match &custom {
        Some(c) => {
            let mut cmd = crate::custom::command(&c.program)?;
            cmd.current_dir(&c.cwd);
            cmd
        }
        None => {
            let mut cmd = Command::new(eom_bin);
            cmd.args(["script-run", &format!("{script}@{version}")]);
            cmd
        }
    };
    let res = match run_script(cmd, &label, &input, limit) {
        Ok((status, stdout, stderr)) => match serde_json::from_str::<Output>(stdout.trim()) {
            Ok(out) => JobResult {
                job: id.to_string(),
                exit_status: status,
                // Before it reaches the event log or an entry (plan §4).
                output: Some(Output {
                    state: crate::scan::redact_json(&out.state, &secret_values),
                    result: out.result,
                    comment: out.comment.map(|c| crate::scan::redact(&c, &secret_values)),
                    entry: crate::scan::redact_json(&out.entry, &secret_values),
                }),
                error: None,
                cause: None,
                finished_at: ids::now_ms(),
            },
            Err(_) => JobResult {
                job: id.to_string(),
                exit_status: status,
                output: None,
                error: Some(format!(
                    "{label} gave no result{}",
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(
                            ": {}",
                            crate::scan::redact(&shipped::tail(&stderr, 1000), &secret_values)
                        )
                    }
                )),
                cause: None,
                finished_at: ids::now_ms(),
            },
        },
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

/// Runs `cmd` with `input` on stdin, within `limit`.
fn run_script(
    mut cmd: Command,
    label: &str,
    input: &str,
    limit: Duration,
) -> Result<(Option<i32>, String, String)> {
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
    let mut out = child.stdout.take().expect("piped stdout");
    let mut err = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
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
    let take = |h: std::thread::JoinHandle<String>| {
        if h.is_finished() {
            h.join().unwrap_or_default()
        } else {
            String::new()
        }
    };
    let stdout = take(out_reader);
    let stderr = take(err_reader);
    if writer.is_finished() {
        let _ = writer.join();
    }
    Ok((status.code(), stdout, stderr))
}

/// `eom script-run`: runs a shipped script in this process.
pub fn script_run(script: &str, stdin: &str) -> Result<Output> {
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
        let gone = fs::read_to_string(pid_path(data_dir, id))
            .ok()
            .and_then(|t| {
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
    pub output: Option<Output>,
    pub error: Option<String>,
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
            (None, Some(e)) => format!("{} didn't give a result: {e}", self.script),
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
        output: None,
        error: None,
        declared: false,
    };
    match run_script(cmd, &label, &input.to_string(), limit) {
        Ok((status, stdout, stderr)) => {
            tested.exit_status = status;
            match serde_json::from_str::<Output>(stdout.trim()) {
                Ok(out) => {
                    tested.declared = manifest.answers().contains(&out.result);
                    tested.output = Some(Output {
                        state: crate::scan::redact_json(&out.state, &secret_values),
                        result: out.result,
                        comment: out.comment.map(|c| crate::scan::redact(&c, &secret_values)),
                        entry: crate::scan::redact_json(&out.entry, &secret_values),
                    });
                }
                Err(_) => {
                    tested.error = Some(format!(
                        "it wrote no JSON result on stdout{}",
                        if stderr.trim().is_empty() {
                            String::new()
                        } else {
                            format!(
                                "; it said: {}",
                                crate::scan::redact(&shipped::tail(&stderr, 1000), &secret_values)
                            )
                        }
                    ))
                }
            }
        }
        Err(e) => tested.error = Some(format!("{e:#}")),
    }
    Ok(tested)
}
