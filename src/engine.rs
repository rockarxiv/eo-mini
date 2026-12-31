//! Items, their routes through a pipeline, decisions and jobs (plan §4–§8).
//!
//! Every change happens in one `BEGIN IMMEDIATE` transaction on the store, so
//! two eom processes never route the same item at once. Jobs run as detached
//! processes (`eom job run`); any eom process that touches the store calls
//! [`Engine::tick`] to finish the jobs that ended, notice the ones whose
//! process is gone, and start the ones that are due.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::git;
use crate::ids;
use crate::jobs::{self, JobResult};
use crate::pipeline::{self, Kind, Pipeline, Step};
use crate::proc;
use crate::project::{EOM_DIR, Project, ProjectConfig, WORKTREES_DIR};
use crate::scripts::{self, ScriptRef};
use crate::secret_patterns::Compiled;
use crate::shipped::{self, Input, ItemRef, RemoteInput, RepoRef, SandboxInput, VerifyInput};
use crate::snapshot::{self, Rules};
use crate::store::{ItemSummary, PendingDecision, Store};
use crate::validate;

/// A running job with no process recorded for this long is taken as dead.
pub const UNRECORDED_GRACE_MS: i64 = 30_000;
/// Cleanup waits this long after a worker's last call, so it doesn't pull the
/// worktree out from under a worker that hasn't noticed the cancel yet.
pub const CLEANUP_DELAY_MS: i64 = 180_000;
/// A job that's safe to repeat is started again once after its process dies.
pub const MAX_STARTS: i64 = 2;
/// How often EO Mini reads the PR's state while a person decides (ms).
pub const PR_CHECK_EVERY_MS: i64 = 600_000;
/// A watch step's `every` and `give_up_after` when the step doesn't say (ms).
pub const DEFAULT_WATCH_EVERY_MS: i64 = 600_000;
pub const DEFAULT_GIVE_UP_MS: i64 = 14 * 24 * 3_600_000;
/// How many failed checks in a row route a watch step by `failed`.
pub const WATCH_FAILURES: i64 = 3;
/// How the job bookkeeping names a project script, apart from shipped ones.
const CUSTOM_PREFIX: &str = "custom:";

pub struct Engine {
    pub project: Project,
    pub store: Store,
    /// `<data>/projects/<id>-<hash>/`, where the store and job files live.
    pub data_dir: PathBuf,
    /// The eom binary that runs jobs.
    pub eom_bin: PathBuf,
    /// A fixed time for tests of leases and releases; `None` uses the clock.
    pub clock: std::cell::Cell<Option<i64>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    #[serde(skip)]
    pub id: i64,
    pub key: String,
    pub title: String,
    pub body: String,
    pub pipeline: String,
    #[serde(skip)]
    pub snapshot_id: Option<i64>,
    pub state: String,
    pub step: Option<String>,
    pub outcome: Option<String>,
    pub return_step: Option<String>,
    pub step_attempts: i64,
    pub cycles: i64,
    pub parked: bool,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub base_commit: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub ended_at: Option<String>,
    /// The item's verify checkout, once it has one.
    #[serde(skip)]
    pub verify_path: Option<String>,
    pub last_verified_commit: Option<String>,
    /// The last verified commit when any reviewer verdict came in.
    pub last_reviewed_commit: Option<String>,
    /// The last verified commit when a reviewer answered `approved`: what
    /// `sync` compares the commit it would hand on against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_commit: Option<String>,
    #[serde(skip)]
    pub allow_rule_edits: bool,
    /// The item's pull request, once `publish` opened or found one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// The last verified commit EO Mini pushed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed_commit: Option<String>,
    /// The PR as EO Mini last saw it: `draft`, `open`, `closed` or `merged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<String>,
    /// The branch on the remote, when it isn't `eom/<KEY>` (after `new_pr`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_branch: Option<String>,
    /// The repository the item is worked in, by its name in the project;
    /// none for an item made before phase 6, which is in the project's
    /// first repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// When the person paused the item; nothing new starts for it until
    /// they resume it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<String>,
    /// The item's own base branch, set at `item_create`; none for the
    /// repository's `base_branch`. Its PR targets it when the remote has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The outside ticket (a Jira key, say) its branch was named from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// The blocker whose branch it was cut from (a stacked item), by id.
    #[serde(skip)]
    pub stacked_on: Option<i64>,
    /// The test profiles it picked (`crate::profiles`); none for the whole
    /// suite.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_profiles: Option<Vec<String>>,
    /// The PR's checks whose failure doesn't send it back, by name
    /// (`crate::ignore_checks`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignore_checks: Vec<String>,
    /// Who reviews its PR, named for this item (`crate::item_reviewers`):
    /// empty for nobody, none for the repository's reviewers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
}

const ITEM_COLUMNS: &str = "id, key, title, body, pipeline, snapshot_id, state, step, outcome,
    return_step, step_attempts, cycles, parked, branch, worktree_path, base_commit,
    created_at, updated_at, ended_at, verify_path, last_verified_commit, last_reviewed_commit,
    allow_rule_edits, pr_number, pr_url, pushed_commit, pr_state, pr_branch, repo, approved_commit, paused_at,
    base_branch, ticket, stacked_on, test_profiles, ignore_checks, reviewers";

fn item_from_row(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        key: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        pipeline: r.get(4)?,
        snapshot_id: r.get(5)?,
        state: r.get(6)?,
        step: r.get(7)?,
        outcome: r.get(8)?,
        return_step: r.get(9)?,
        step_attempts: r.get(10)?,
        cycles: r.get(11)?,
        parked: r.get::<_, i64>(12)? != 0,
        branch: r.get(13)?,
        worktree: r.get(14)?,
        base_commit: r.get(15)?,
        created_at: ids::format_ms(r.get(16)?),
        updated_at: ids::format_ms(r.get(17)?),
        ended_at: r.get::<_, Option<i64>>(18)?.map(ids::format_ms),
        verify_path: r.get(19)?,
        last_verified_commit: r.get(20)?,
        last_reviewed_commit: r.get(21)?,
        allow_rule_edits: r.get::<_, i64>(22)? != 0,
        pr_number: r.get(23)?,
        pr_url: r.get(24)?,
        pushed_commit: r.get(25)?,
        pr_state: r.get(26)?,
        pr_branch: r.get(27)?,
        repo: r.get(28)?,
        approved_commit: r.get(29)?,
        paused_at: r.get::<_, Option<i64>>(30)?.map(ids::format_ms),
        base_branch: r.get(31)?,
        ticket: r.get(32)?,
        stacked_on: r.get(33)?,
        test_profiles: r
            .get::<_, Option<String>>(34)?
            .and_then(|t| serde_json::from_str(&t).ok()),
        ignore_checks: r
            .get::<_, Option<String>>(35)?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default(),
        reviewers: r
            .get::<_, Option<String>>(36)?
            .and_then(|t| serde_json::from_str(&t).ok()),
    })
}

/// What `item_create` takes.
#[derive(Debug, Clone, Default)]
pub struct NewItem {
    pub title: String,
    pub body: String,
    pub pipeline: Option<String>,
    pub request_id: Option<String>,
    pub blocked_by: Vec<String>,
    pub driver_id: Option<String>,
    /// The repository, by its name in the project; needed when the project
    /// has more than one (plan §3).
    pub repo: Option<String>,
    /// The item's branch name, in place of `<prefix>/<KEY>`.
    pub branch: Option<String>,
    /// An outside ticket key (a Jira key, say): the branch is
    /// `<prefix>/<ticket>` in place of `<prefix>/<KEY>`.
    pub ticket: Option<String>,
    /// The item's own base branch, in place of the repository's.
    pub base_branch: Option<String>,
    /// Blockers that wait for a named step of theirs rather than for the
    /// whole item to finish (EO's `wait: reached`): blocker key → step.
    /// Each key must also be in `blocked_by`.
    pub blocker_steps: std::collections::BTreeMap<String, String>,
    /// The test profiles its checks and its implementer run, picked by the
    /// agent filing it; none for the whole suite (`crate::profiles`).
    pub test_profiles: Vec<String>,
    /// The PR's checks it ignores, by name, on the person's words
    /// (`crate::ignore_checks`).
    pub ignore_checks: Vec<String>,
    /// Who reviews its PR in place of the repository's reviewers, on the
    /// person's words (`crate::item_reviewers`): `none` for nobody, empty for
    /// the repository's.
    pub reviewers: Vec<String>,
    /// Files to attach (`crate::attachments`), already read.
    pub attachments: Vec<crate::attachments::NewAttachment>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Created {
    pub key: String,
    /// The repository the item is worked in, when the project is registered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The item's branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The prefix its branch name started from, and where that was set;
    /// shown when EO Mini chose the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<crate::branches::Prefix>,
    /// Its own base branch, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The test profiles it runs, when it picked any; else the whole suite.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_profiles: Option<Vec<String>>,
    /// The PR's checks it ignores, when it ignores any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignore_checks: Vec<String>,
    /// Who reviews its PR, when that isn't the repository's reviewers; empty
    /// for nobody.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
    /// The files attached to it, without their bytes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentView>,
    /// False when `request_id` matched an item made earlier.
    pub created: bool,
    pub pipeline: String,
    pub step: Option<String>,
    pub base_commit: Option<String>,
    /// Where the rules came from: `commit` or `working_tree`.
    pub rules_from: String,
    pub waiting_on: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cancelled {
    pub key: String,
    pub step: Option<String>,
    pub cleanup: Vec<String>,
    /// When the cleanup job may start, if it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_after: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Decided {
    pub decision: String,
    pub item: String,
    pub result: String,
    pub step: Option<String>,
    pub state: String,
    pub waiting_on: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryView {
    pub step: String,
    pub from_step: Option<String>,
    pub result: String,
    pub kind: String,
    pub payload: Value,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobView {
    pub id: String,
    pub kind: String,
    pub step: Option<String>,
    pub state: String,
    pub attempt: i64,
    pub result: Option<String>,
    pub created_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    pub item: Item,
    pub waiting_on: String,
    pub entries: Vec<EntryView>,
    pub decisions: Vec<PendingDecision>,
    pub jobs: Vec<JobView>,
    pub archives: Vec<String>,
    /// The item's plan, if its pipeline has a plan step and the person
    /// approved one: that plan, or the driver's update of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<ItemPlan>,
    /// The files the person attached to it, without their bytes.
    pub attachments: Vec<crate::attachments::AttachmentView>,
    /// The files its workers added to show results, without their bytes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub worker_files: Vec<crate::worker_files::WorkerFileView>,
}

/// The plan an item is built to: the one the driver wrote and the person
/// approved (the `plan` action), or the driver's update of it from what the
/// person said later, which they haven't read. It has either `approved_at`
/// or `updated_at`, never both.
#[derive(Debug, Clone, Serialize)]
pub struct ItemPlan {
    pub text: String,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// The person's words when they approved it, or the ones it was updated
    /// from.
    pub quote: Option<String>,
    /// What they passed on to the worker with them.
    pub answer: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStatus {
    /// The project in the registry and how this session found it; null
    /// where the registry can't be read.
    pub project: Option<crate::project::ProjectInfo>,
    pub project_id: String,
    pub key_prefix: String,
    pub base_branch: String,
    pub items: Vec<ItemSummary>,
    pub pending_decisions: Vec<PendingDecision>,
    pub recently_ended: Vec<Ended>,
    pub running_jobs: Vec<JobView>,
    /// Open items whose agent session ended; the next session to call `next` picks them up.
    pub orphaned: Vec<String>,
    /// The live `eom wait` listeners; an unpaired one runs in no session that drives items.
    pub listeners: Vec<crate::listen::ListenerView>,
    /// Open items whose session has no live listener: no line will wake it.
    pub unheard: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Ended {
    pub key: String,
    pub title: String,
    pub outcome: Option<String>,
    pub ended_at: Option<String>,
}

/// systemd stops the whole service cgroup when a oneshot poller returns.
/// Keep the reapers for its children until all projects have had a turn.
/// Job runners inherit the same setting so chained jobs also finish before
/// their parent exits. Interactive callers continue to detach immediately.
#[derive(Default)]
pub(crate) struct RunnerGuard(Vec<std::thread::JoinHandle<()>>);

impl Drop for RunnerGuard {
    fn drop(&mut self) {
        for reaper in self.0.drain(..) {
            let _ = reaper.join();
        }
    }
}

/// What one [`Engine::tick`] did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Tick {
    pub finished: Vec<String>,
    pub dead: Vec<String>,
    pub retried: Vec<String>,
    pub started: Vec<String>,
}

/// One row of the jobs table.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub item_id: Option<i64>,
    pub kind: String,
    pub spec: Value,
    pub state: String,
    pub not_before: Option<i64>,
    pub safe_to_repeat: bool,
    pub attempt: i64,
    pub time_limit_secs: Option<i64>,
    pub pid: Option<i64>,
    pub pid_start_time: Option<i64>,
    pub started_at: Option<i64>,
    pub order_id: Option<i64>,
}

const JOB_COLUMNS: &str = "id, item_id, kind, spec, state, not_before, safe_to_repeat, attempt,
    time_limit_secs, pid, pid_start_time, started_at, order_id";

fn job_from_row(r: &rusqlite::Row) -> rusqlite::Result<Job> {
    let spec: String = r.get(3)?;
    Ok(Job {
        id: r.get(0)?,
        item_id: r.get(1)?,
        kind: r.get(2)?,
        spec: serde_json::from_str(&spec).unwrap_or(Value::Null),
        state: r.get(4)?,
        not_before: r.get(5)?,
        safe_to_repeat: r.get::<_, i64>(6)? != 0,
        attempt: r.get(7)?,
        time_limit_secs: r.get(8)?,
        pid: r.get(9)?,
        pid_start_time: r.get(10)?,
        started_at: r.get(11)?,
        order_id: r.get(12)?,
    })
}

/// The pipeline and rules an item runs on.
pub(crate) struct ItemRules {
    pub(crate) rules: Rules,
    pub(crate) pipeline: Pipeline,
}

impl ItemRules {
    /// The project's own role behind `name`, in the item's rules; `None`
    /// for a role EO Mini ships.
    pub(crate) fn own_role(&self, name: &str) -> Option<crate::roles::Role> {
        self.rules.roles().remove(name)
    }

    /// Whether `step` judges the change, so its `approved` binds what may
    /// go out: the reviewer's steps, and those of a project's own role that
    /// edits nothing and may answer `approved`.
    pub(crate) fn reviews(&self, step: &pipeline::Step) -> bool {
        let role = step.role.as_deref().unwrap_or_default();
        role == "reviewer"
            || (self
                .own_role(role)
                .is_some_and(|r| r.access != crate::roles::Access::Edit)
                && step
                    .action
                    .as_deref()
                    .and_then(|a| self.rules.actions().remove(a))
                    .is_some_and(|a| a.results.iter().any(|r| r == "approved")))
    }
}

impl Engine {
    /// Opens the project's store. Runs no migrations.
    pub fn open(project: Project, eom_bin: PathBuf) -> Result<Engine> {
        Engine::open_with(project, eom_bin, Store::open)
    }

    /// Opens it only to read, for a command that may run inside a host's
    /// command sandbox.
    pub fn open_read_only(project: Project, eom_bin: PathBuf) -> Result<Engine> {
        Engine::open_with(project, eom_bin, Store::open_read_only)
    }

    fn open_with(
        project: Project,
        eom_bin: PathBuf,
        open: fn(&Path) -> Result<Store>,
    ) -> Result<Engine> {
        let path = project.store_path()?;
        if !path.exists() {
            bail!("this project has no store yet; run `eom init` in the repository");
        }
        let store = open(&path)?;
        store.ensure_usable()?;
        let data_dir = path
            .parent()
            .ok_or_else(|| anyhow!("the store has no folder"))?
            .to_path_buf();
        Ok(Engine {
            project,
            store,
            data_dir,
            eom_bin,
            clock: std::cell::Cell::new(None),
        })
    }

    /// Now, in milliseconds: the test clock when one is set.
    pub fn now(&self) -> i64 {
        self.clock.get().unwrap_or_else(ids::now_ms)
    }

    pub fn jobs_dir(&self) -> PathBuf {
        jobs::dir(&self.data_dir)
    }

    pub(crate) fn conn(&self) -> &Connection {
        self.store.conn()
    }

    /// The repository an item is worked in (plan §3).
    pub fn item_repo(&self, item: &Item) -> Result<crate::repos::RepoCtx> {
        self.project.repo_ctx(item.repo.as_deref())
    }

    /// The folder a new item's worktree goes in: `<worktree folder>/<repo>`
    /// (plan §3, "Where worktrees go"). A project the registry can't be read
    /// for keeps them in `<repository>/.eom/worktrees`, as before phase 6.
    pub fn worktree_root(&self, ctx: &crate::repos::RepoCtx) -> PathBuf {
        let folder = self
            .project
            .registered
            .as_ref()
            .and_then(|r| crate::projects::worktree_folder(&r.project).ok());
        match folder {
            Some(f) => {
                let name = if ctx.name.is_empty() {
                    ctx.top()
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "repo".into())
                } else {
                    ctx.name.clone()
                };
                f.join(name)
            }
            None => ctx.top().join(WORKTREES_DIR).join("worktrees"),
        }
    }

    /// The folders an item's worktree may be in: its repository's
    /// `.eom/worktrees` (items made before slice 6.4) and the project's
    /// worktree folder for that repository.
    fn worktree_roots(&self, ctx: &crate::repos::RepoCtx) -> Vec<PathBuf> {
        let old = ctx.top().join(WORKTREES_DIR).join("worktrees");
        let new = self.worktree_root(ctx);
        if new == old {
            vec![old]
        } else {
            vec![new, old]
        }
    }

    /// Whether an item that hasn't ended has its worktree under `dir`.
    pub fn open_worktrees_under(&self, dir: &Path) -> Result<bool> {
        let mut stmt = self.conn().prepare(
            "SELECT worktree_path FROM items WHERE state != 'done' AND worktree_path IS NOT NULL",
        )?;
        let paths = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Compare canonical forms, since the path recorded for an item and
        // the folder a session names can spell one place two ways (a
        // symlinked temp folder on macOS, for one).
        let dir = crate::paths::canonical_lenient(dir);
        Ok(paths.iter().any(|p| {
            let p = Path::new(p);
            p.starts_with(&dir) || crate::paths::canonical_lenient(p).starts_with(&dir)
        }))
    }

    /// The repository a new item goes in: the one named, or the project's
    /// only one. A project with several needs the name.
    pub(crate) fn repo_for_new_item(&self, name: Option<&str>) -> Result<crate::repos::RepoCtx> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        let rows = self.project.repo_rows()?;
        if name.is_none() && rows.len() > 1 {
            let list = rows
                .iter()
                .map(|r| {
                    let d = if r.description.trim().is_empty() {
                        "no description yet".to_string()
                    } else {
                        r.description.trim().to_string()
                    };
                    format!("{} ({d})", r.name)
                })
                .collect::<Vec<_>>()
                .join("; ");
            bail!(
                "this project has {} repositories, so name the one the item is worked in with `repo`: {list}",
                rows.len()
            );
        }
        self.project.repo_ctx(name)
    }

    /// The command's own repository's main checkout. An item's is
    /// `item_repo(item)?.top()`.
    pub fn main_toplevel(&self) -> PathBuf {
        self.project
            .repo
            .main_toplevel
            .clone()
            .unwrap_or_else(|| self.project.repo.toplevel.clone())
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction.
    pub(crate) fn tx<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn().execute_batch("BEGIN IMMEDIATE")?;
        match f() {
            Ok(v) => {
                if let Err(e) = self.conn().execute_batch("COMMIT") {
                    let _ = self.conn().execute_batch("ROLLBACK");
                    return Err(e.into());
                }
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn().execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub(crate) fn event(&self, item_id: Option<i64>, kind: &str, data: Value) -> Result<()> {
        self.store.append_event(item_id, kind, &data)?;
        Ok(())
    }

    // ---- drivers -------------------------------------------------------

    /// Records the host session this process runs under, or finds its row.
    pub fn register_driver(&self, host: Option<&proc::Info>) -> Result<String> {
        let now = self.now();
        let (pid, start, name) = match host {
            Some(h) => (Some(h.pid as i64), Some(h.start), Some(h.name.clone())),
            None => (None, None, None),
        };
        self.tx(|| {
            if let (Some(pid), Some(start)) = (pid, start)
                && let Some(id) = self
                    .conn()
                    .query_row(
                        "SELECT id FROM drivers WHERE pid = ?1 AND pid_start_time = ?2 AND ended_at IS NULL",
                        params![pid, start],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
            {
                self.conn().execute(
                    "UPDATE drivers SET last_seen_at = ?1 WHERE id = ?2",
                    params![now, id],
                )?;
                return Ok(id);
            }
            let id = ids::random_id("dr_", 10);
            self.conn().execute(
                "INSERT INTO drivers (id, kind, host, pid, pid_start_time, created_at, last_seen_at)
                 VALUES (?1, 'interactive', ?2, ?3, ?4, ?5, ?5)",
                params![id, name, pid, start, now],
            )?;
            self.event(None, "driver_started", json!({ "driver": id, "host": name, "pid": pid }))?;
            Ok(id)
        })
    }

    // ---- items ----------------------------------------------------------

    pub fn item(&self, key: &str) -> Result<Item> {
        self.conn()
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM items WHERE key = ?1"),
                [key],
                item_from_row,
            )
            .optional()?
            .ok_or_else(|| anyhow!("there's no item {key}; `eom status` lists them"))
    }

    pub(crate) fn item_by_id(&self, id: i64) -> Result<Item> {
        Ok(self.conn().query_row(
            &format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1"),
            [id],
            item_from_row,
        )?)
    }

    pub(crate) fn item_rules(&self, item: &Item) -> Result<ItemRules> {
        let id = item
            .snapshot_id
            .ok_or_else(|| anyhow!("{} has no rules recorded", item.key))?;
        let rules = snapshot::load(self.conn(), id)?;
        let pipeline = rules.pipeline(&item.pipeline)?;
        Ok(ItemRules { rules, pipeline })
    }

    /// Resolves a new item's rules the way `item_create` does, without
    /// making anything. Errors are the ones `item_create` gives for a missing
    /// base branch or pipeline; validation problems and scripts that can't
    /// run come back in the result.
    pub(crate) fn resolve_new(
        &self,
        ctx: crate::repos::RepoCtx,
        pipeline: Option<&str>,
        own_base: Option<&str>,
    ) -> Result<NewRules> {
        let base = own_base
            .map(str::to_string)
            .unwrap_or_else(|| ctx.config.base_branch.clone());
        let top = ctx.top();
        let in_repo = if ctx.name.is_empty() {
            String::new()
        } else {
            format!(" in the repository {}", ctx.name)
        };
        let settings_file = if ctx.has_eom {
            "eom/repo.yaml"
        } else {
            "the repository's settings (repo_update)"
        };
        let base_commit = crate::branches::branch_commit(&top, &base).ok_or_else(|| {
            if own_base.is_some() {
                anyhow!(
                    "the base branch {base} isn't a branch{in_repo}, here or on origin; fetch it or give another"
                )
            } else {
                anyhow!(
                    "the base branch {base} doesn't exist{in_repo}; create it, or change base_branch in {settings_file}"
                )
            }
        })?;
        let rules = snapshot::take_for(&ctx, Some(&base_commit))?;
        let config = rules.config()?;
        let name = pipeline
            .map(str::to_string)
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(config.default_pipeline.clone());
        let Some(src) = rules.pipelines.get(&name).cloned() else {
            let in_tree = ctx
                .eom_dir
                .join("pipelines")
                .join(format!("{name}.yaml"))
                .is_file();
            if in_tree && rules.source == snapshot::Source::Commit {
                bail!(
                    "{EOM_DIR}/pipelines/{name}.yaml isn't committed on {base}. Items take their rules from the base branch: commit it there, then try again"
                );
            }
            let known: Vec<&String> = rules.pipelines.keys().collect();
            bail!(
                "there's no pipeline `{name}`; the pipelines are: {}",
                known
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        };
        let (pipeline, findings, runnable) = check_pipeline(&rules, &config, &name, &src, &ctx)?;
        let mut notes = Vec::new();
        let eom_rel = ctx
            .eom_dir
            .strip_prefix(&top)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| EOM_DIR.to_string());
        // A repository that keeps eom/ out of git on purpose has nothing to
        // commit: its items always run on the working tree's rules.
        if rules.source == snapshot::Source::WorkingTree
            && !crate::project::eom_kept_out_of_git(&ctx.repo, &eom_rel)
        {
            notes.push(format!(
                "eom/ isn't committed on {base} yet, so this item took its rules from your working tree. Commit eom/ so later items start from the same rules."
            ));
        }
        Ok(NewRules {
            ctx,
            base_commit,
            rules,
            name,
            pipeline,
            findings,
            runnable,
            notes,
        })
    }

    /// The item an earlier call made with `request_id`, if any.
    fn by_request_id(&self, request_id: Option<&str>) -> Result<Option<String>> {
        let Some(rid) = request_id.filter(|r| !r.is_empty()) else {
            return Ok(None);
        };
        Ok(self
            .conn()
            .query_row("SELECT key FROM items WHERE request_id = ?1", [rid], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// `item_create`'s answer when its request_id made an item already.
    fn already_created(&self, key: &str) -> Result<Created> {
        let item = self.item(key)?;
        Ok(Created {
            waiting_on: self.waiting_on(&item)?,
            repo: item.repo.clone(),
            branch: item.branch.clone(),
            branch_prefix: None,
            base_branch: item.base_branch.clone(),
            test_profiles: item.test_profiles.clone(),
            ignore_checks: item.ignore_checks.clone(),
            reviewers: item.reviewers.clone(),
            attachments: self.attachments(item.id)?,
            key: key.to_string(),
            created: false,
            pipeline: item.pipeline,
            step: item.step,
            base_commit: item.base_commit,
            rules_from: "commit".into(),
            notes: vec![
                "An item with this request_id exists already; nothing new was made.".into(),
            ],
        })
    }

    /// Creates an item and sends it into its pipeline's first step.
    pub fn create_item(&self, new: &NewItem) -> Result<Created> {
        let title = new.title.trim();
        if title.is_empty() {
            bail!("the item needs a title");
        }
        if title.chars().count() > 200 || title.contains('\n') {
            bail!("the title must be one line of at most 200 characters; put the rest in the body");
        }
        crate::attachments::check_new(&new.attachments, &[])?;
        let mut blockers: Vec<(Item, Option<String>)> = Vec::new();
        for k in &new.blocked_by {
            let k = k.trim();
            if k.is_empty() {
                continue;
            }
            let b = self
                .item(k)
                .map_err(|_| anyhow!("blocked_by names {k}, which isn't an item here"))?;
            if !blockers.iter().any(|(x, _)| x.id == b.id) {
                let step = new
                    .blocker_steps
                    .iter()
                    .find(|(key, _)| key.trim() == k || key.trim() == b.key)
                    .map(|(_, s)| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if let Some(step) = &step {
                    let steps = self.item_rules(&b)?.pipeline.steps;
                    if !steps.iter().any(|s| &s.id == step) {
                        bail!(
                            "{} has no step {step}; its steps are: {}",
                            b.key,
                            steps
                                .iter()
                                .map(|s| s.id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                }
                blockers.push((b, step));
            }
        }
        for k in new.blocker_steps.keys() {
            if !blockers.iter().any(|(b, _)| {
                b.key == k.trim() || new.blocked_by.iter().any(|x| x.trim() == k.trim())
            }) {
                bail!("a step to wait for is given for {k}, which isn't in blocked_by");
            }
        }
        let wanted =
            crate::branches::Wanted::from_params(new.branch.as_deref(), new.ticket.as_deref())?;
        let reviewers = crate::item_reviewers::choose(&new.reviewers)?;
        let own_base = new
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| crate::branches::check_name(b).map(|_| b.to_string()))
            .transpose()?;
        if let Some(found) = self.by_request_id(new.request_id.as_deref())? {
            return self.already_created(&found);
        }

        let ctx = self.repo_for_new_item(new.repo.as_deref())?;
        // A repository added to the project without `eom init` hasn't
        // excluded the worktrees folder yet.
        if !crate::init::exclude_present(&ctx.repo) {
            crate::init::add_exclude(&ctx.repo)?;
        }
        let NewRules {
            ctx,
            base_commit,
            mut rules,
            name,
            pipeline,
            findings,
            runnable,
            notes,
            ..
        } = self.resolve_new(ctx, new.pipeline.as_deref(), own_base.as_deref())?;
        let file = format!("{EOM_DIR}/pipelines/{name}.yaml");
        // A script that's only in the working tree gets the clearer message
        // from check_runnable, so it goes first.
        runnable?;
        if let Some(f) = findings
            .into_iter()
            .find(|f| f.severity == validate::Severity::Error)
        {
            bail!("{file} has problems, so no item was made; run `eom validate`. First: {f}");
        }
        let pipeline = pipeline?;
        rules.record_scripts(&pipeline);
        let first = pipeline
            .steps
            .first()
            .ok_or_else(|| anyhow!("{file} has no steps"))?
            .id
            .clone();
        let mut notes = notes;
        let rules_from = rules_from(&rules);
        let test_profiles =
            crate::profiles::choose(&new.test_profiles, &rules.config()?.test_profiles)?;
        if let Some(p) = &test_profiles {
            let plan = crate::profiles::Plan::of(Some(p), None, &rules.config()?.test_profiles);
            notes.push(if plan.commands.is_empty() {
                "Its checks run no tests (test profile `none`); CI runs the whole suite on its pull request.".to_string()
            } else {
                format!(
                    "Its checks run only {}; CI runs the whole suite on its pull request.",
                    plan.profiles_text()
                )
            });
        }
        let ignore_checks = crate::ignore_checks::choose(&new.ignore_checks)?;
        if !ignore_checks.is_empty() {
            notes.push(crate::ignore_checks::meaning(&ignore_checks));
        }
        notes.extend(crate::item_reviewers::meaning(
            reviewers.as_ref(),
            &pipeline,
        ));

        let item_repo = (!ctx.name.is_empty()).then(|| ctx.name.clone());
        let branch_prefix = self.branch_prefix(&ctx)?;
        let top = ctx.top();
        if wanted.chosen() {
            let branch = wanted.name(&branch_prefix.value, "");
            if let Some(why) = crate::branches::clash(&top, &branch, true) {
                bail!("{why}");
            }
        }
        // Stacked on a blocker whose step is already reached: the item
        // starts now, from that blocker's branch.
        let stack = self.stack_candidate(item_repo.as_deref(), own_base.as_deref(), &blockers)?;
        let mut base_commit = base_commit;
        let mut stacked_on: Option<i64> = None;
        if let Some(b) = &stack
            && self.gate_met(
                b,
                blockers
                    .iter()
                    .find(|(x, _)| x.id == b.id)
                    .and_then(|(_, s)| s.as_deref()),
            )?
        {
            let from = b.branch.clone().unwrap_or_default();
            match crate::branches::branch_commit(&top, &from) {
                Some(c) => {
                    base_commit = c;
                    stacked_on = Some(b.id);
                    notes.push(format!(
                        "It's stacked on {}: its branch starts from {from}, and its PR targets that branch until {} merges.",
                        b.key, b.key
                    ));
                }
                None => notes.push(format!(
                    "{}'s branch {from} isn't here, so this item starts from the base branch instead of stacking on it.",
                    b.key
                )),
            }
        }
        let made = self.tx(|| {
            // Checked again under the write lock, so two calls racing with
            // one request_id both get the one item (review finding 9).
            if let Some(found) = self.by_request_id(new.request_id.as_deref())? {
                return Ok(Err(found));
            }
            let snapshot_id = snapshot::save(self.conn(), &rules)?;
            let prefix = &self.project.config.key_prefix;
            let mut n: i64 = self
                .store
                .meta("next_item_number")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(1);
            let mut key = format!("{prefix}-{n}");
            while self.store.item_exists(&key)? {
                n += 1;
                key = format!("{prefix}-{n}");
            }
            self.store
                .set_meta("next_item_number", &(n + 1).to_string())?;
            let worktree = self.worktree_root(&ctx).join(&key);
            let branch = wanted.name(&branch_prefix.value, &key);
            if !wanted.chosen()
                && let Some(why) = crate::branches::clash(&top, &branch, false)
            {
                bail!("{why}");
            }
            let taken: Option<String> = self
                .conn()
                .query_row(
                    "SELECT key FROM items WHERE branch = ?1 AND state != 'done' AND COALESCE(repo, '') = ?2",
                    params![branch, item_repo.clone().unwrap_or_default()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(other) = taken {
                bail!("{other} is already worked on the branch {branch}; give this item another branch or ticket");
            }
            let now = self.now();
            self.conn().execute(
                "INSERT INTO items (key, title, body, pipeline, snapshot_id, state, owner_driver_id,
                    request_id, branch, worktree_path, base_commit, created_at, updated_at, repo,
                    base_branch, ticket, stacked_on, test_profiles, ignore_checks, reviewers)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    key,
                    title,
                    new.body,
                    name,
                    snapshot_id,
                    new.driver_id,
                    new.request_id.as_deref().filter(|r| !r.is_empty()),
                    branch,
                    worktree.to_string_lossy(),
                    base_commit,
                    now,
                    item_repo,
                    own_base,
                    wanted.ticket(),
                    stacked_on,
                    test_profiles.as_ref().map(|p| json!(p).to_string()),
                    crate::ignore_checks::column(&ignore_checks),
                    crate::item_reviewers::column(reviewers.as_ref())
                ],
            )?;
            let id = self.conn().last_insert_rowid();
            for (b, step) in &blockers {
                self.conn().execute(
                    "INSERT INTO item_blockers (item_id, blocker_id, wait, step) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        id,
                        b.id,
                        if step.is_some() { "reached" } else { "finished" },
                        step
                    ],
                )?;
            }
            let attached = self.insert_attachments(id, &new.attachments, "item_create")?;
            let mut waiting = self.store.open_gates(id)?;
            waiting.extend(self.failed_blockers(id)?);
            self.event(
                Some(id),
                "item_created",
                json!({
                    "title": title,
                    "pipeline": name,
                    "repo": item_repo,
                    "branch": branch,
                    "ticket": wanted.ticket(),
                    "base_branch": own_base,
                    "test_profiles": test_profiles,
                    "ignore_checks": ignore_checks,
                    "reviewers": reviewers,
                    "stacked_on": stack.as_ref().filter(|_| stacked_on.is_some()).map(|b| b.key.clone()),
                    "base_commit": base_commit,
                    "rules_from": rules_from,
                    "driver": new.driver_id,
                    "attachments": attached,
                }),
            )?;
            if waiting.is_empty() {
                self.enter(id, None, &first, "created", "first_run", json!({}))?;
            } else {
                self.conn().execute(
                    "UPDATE items SET state = 'blocked' WHERE id = ?1",
                    [id],
                )?;
                self.event(
                    Some(id),
                    "item_blocked",
                    json!({ "blocked_by": blockers.iter().map(|(b, _)| b.key.clone()).collect::<Vec<_>>(), "waits_for": waiting }),
                )?;
            }
            Ok(Ok(key))
        })?;
        let key = match made {
            Ok(key) => key,
            Err(found) => return self.already_created(&found),
        };

        if let Err(e) = self.tick() {
            notes.push(format!("The item's first job didn't start: {e:#}"));
        }
        let item = self.item(&key)?;
        Ok(Created {
            waiting_on: self.waiting_on(&item)?,
            repo: item.repo.clone(),
            branch: item.branch.clone(),
            branch_prefix: Some(branch_prefix),
            base_branch: item.base_branch.clone(),
            test_profiles: item.test_profiles.clone(),
            ignore_checks: item.ignore_checks.clone(),
            reviewers: item.reviewers.clone(),
            attachments: self.attachments(item.id)?,
            key,
            created: true,
            pipeline: name,
            step: item.step,
            base_commit: item.base_commit,
            rules_from: rules_from.to_string(),
            notes,
        })
    }

    /// Routes an item from `from` by `result`.
    pub(crate) fn route(
        &self,
        item_id: i64,
        from: &str,
        result: &str,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        self.route_as(item_id, from, result, kind, payload, false)
    }

    /// Routes an item; `by_agent` when the driver chose the result on a
    /// failed job (plan §12), which isn't a person decision: its route out of
    /// the person step counts as a backward move and resets no loop count.
    fn route_as(
        &self,
        item_id: i64,
        from: &str,
        result: &str,
        kind: &str,
        payload: Value,
        by_agent: bool,
    ) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        let ir = self.item_rules(&item)?;
        let step = ir.pipeline.step(from).ok_or_else(|| {
            anyhow!(
                "{} is on a step its pipeline doesn't have ({from})",
                item.key
            )
        })?;
        let Some(target) = step.routes.get(result) else {
            self.conn().execute(
                "UPDATE items SET parked = 1, updated_at = ?1 WHERE id = ?2",
                params![self.now(), item_id],
            )?;
            self.event(
                Some(item_id),
                "no_route",
                json!({ "step": from, "result": result, "payload": payload }),
            )?;
            return Ok(());
        };
        let target = if target == pipeline::RETURN {
            item.return_step
                .clone()
                .filter(|s| ir.pipeline.step(s).is_some())
                .unwrap_or_else(|| ir.pipeline.steps[0].id.clone())
        } else {
            target.clone()
        };
        // The loop limits (plan §5). The exhausted results themselves are
        // never limited, so routing by them can't loop.
        if result != pipeline::ATTEMPTS_EXHAUSTED && result != pipeline::CYCLES_EXHAUSTED {
            if target == from {
                if let Some(max) = max_attempts(step)
                    && item.step_attempts + 1 >= i64::from(max)
                {
                    return self.route(
                        item_id,
                        from,
                        pipeline::ATTEMPTS_EXHAUSTED,
                        "handoff",
                        json!({
                            "why": format!("{from} ran {max} times without moving on"),
                            "last_result": result,
                            "last": payload,
                        }),
                    );
                }
            } else if is_backward_as(&ir.pipeline, from, &target, by_agent)
                && item.cycles + 1 > i64::from(ir.pipeline.max_cycles())
            {
                return self.route(
                    item_id,
                    from,
                    pipeline::CYCLES_EXHAUSTED,
                    "handoff",
                    json!({
                        "why": format!(
                            "the item went back {} times since the person last decided",
                            ir.pipeline.max_cycles()
                        ),
                        "last_result": result,
                        "would_go_to": target,
                        "last": payload,
                    }),
                );
            }
        }
        self.enter_as(
            item_id,
            Some(from),
            &target,
            result,
            kind,
            payload,
            by_agent,
        )
    }

    /// An order ended without an answer (released or expired): it counts as
    /// an attempt (plan §5). The order goes back to be offered again, or, when
    /// the step is out of attempts, ends and the item routes on. Runs inside a
    /// transaction.
    pub(crate) fn count_failed_attempt(&self, order_id: i64, why: &str) -> Result<()> {
        let (item_id, step): (i64, String) = self.conn().query_row(
            "SELECT item_id, step FROM orders WHERE id = ?1",
            [order_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let item = self.item_by_id(item_id)?;
        let now = self.now();
        if item.state != "open" || item.step.as_deref() != Some(step.as_str()) {
            self.conn().execute(
                "UPDATE orders SET state = 'fenced', ended_at = ?1 WHERE id = ?2",
                params![now, order_id],
            )?;
            return Ok(());
        }
        // A group's member counts its own attempts; the others carry on.
        if self.order_member(order_id)?.is_some() {
            return self.count_member_attempt(&item, &step, order_id, why);
        }
        let ir = self.item_rules(&item)?;
        let attempts = item.step_attempts + 1;
        let max = ir.pipeline.step(&step).and_then(max_attempts);
        if max.is_some_and(|m| attempts >= i64::from(m)) {
            self.conn().execute(
                "UPDATE orders SET state = 'released', ended_at = ?1 WHERE id = ?2",
                params![now, order_id],
            )?;
            self.route(
                item_id,
                &step,
                pipeline::ATTEMPTS_EXHAUSTED,
                "handoff",
                json!({
                    "why": format!(
                        "{step} was offered {} times and ended each time without an answer; the last time {why}",
                        max.unwrap_or_default()
                    ),
                }),
            )
        } else {
            self.conn().execute(
                "UPDATE items SET step_attempts = ?1, updated_at = ?2 WHERE id = ?3",
                params![attempts, now, item_id],
            )?;
            self.conn()
                .execute("UPDATE orders SET state = 'open' WHERE id = ?1", [order_id])?;
            Ok(())
        }
    }

    /// The secret store for this project.
    pub fn secrets(&self) -> crate::secrets::SecretStore<'_> {
        crate::secrets::SecretStore {
            conn: self.conn(),
            project_id: self.project.config.project_id.clone(),
            data_dir: self.data_dir.clone(),
        }
    }

    /// The person's separate yes after allowing a finding: adds the findings
    /// that decision allowed to `eom/allowed-findings.yaml` in the main
    /// checkout, for items that start after it's committed (plan §4).
    /// Returns the file and how many fingerprints it added.
    pub fn allow_for_future_items(
        &self,
        decision_id: &str,
        note: Option<&str>,
    ) -> Result<(PathBuf, usize)> {
        let rows: Vec<(String, String, String)> = {
            let mut stmt = self.conn().prepare(
                "SELECT fingerprint, rule, path FROM findings WHERE decision_id = ?1 AND state = 'allowed' ORDER BY id",
            )?;
            stmt.query_map([decision_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() {
            bail!(
                "decision {decision_id} allowed no findings, so there's nothing to add for future items"
            );
        }
        let file = self
            .project
            .eom_dir
            .join(crate::scan::ALLOWED_FINDINGS_FILE);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut allowed = crate::scan::AllowedFindings::parse(&text)
            .with_context(|| format!("{} can't be read", file.display()))?;
        let mut added = 0;
        for (fp, rule, path) in rows {
            if allowed.allowed.iter().any(|a| a.fingerprint == fp) {
                continue;
            }
            allowed.allowed.push(crate::scan::AllowedFinding {
                fingerprint: fp,
                rule: Some(rule),
                path: Some(path),
                note: note.map(str::to_string),
            });
            added += 1;
        }
        let header = "# Secret-scan findings the person allowed for every item.\n# Each fingerprint is a hash of the rule and the matched text. Commit this file\n# on the base branch; items that start after that skip these findings.\n";
        std::fs::write(
            &file,
            format!("{header}{}", serde_yaml_ng::to_string(&allowed)?),
        )
        .with_context(|| format!("can't write {}", file.display()))?;
        Ok((file, added))
    }

    /// The item's open secret-scan findings.
    pub fn open_findings(&self, item_id: i64) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM findings WHERE item_id = ?1 AND state = 'open'",
            [item_id],
            |r| r.get(0),
        )?)
    }

    /// The fingerprints the person allowed for this item.
    fn allowed_fingerprints(&self, item_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT DISTINCT fingerprint FROM findings WHERE item_id = ?1 AND state = 'allowed' ORDER BY fingerprint",
        )?;
        let rows = stmt
            .query_map([item_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    }

    /// Records a scan's findings as the item's open ones, replacing those of
    /// an earlier scan. Runs inside a transaction.
    fn record_findings(
        &self,
        item_id: i64,
        order_id: Option<i64>,
        commit: Option<&str>,
        findings: &[crate::scan::Finding],
    ) -> Result<()> {
        let now = self.now();
        self.conn().execute(
            "UPDATE findings SET state = 'resolved', updated_at = ?1 WHERE item_id = ?2 AND state = 'open'",
            params![now, item_id],
        )?;
        for f in findings {
            self.conn().execute(
                "INSERT INTO findings (item_id, fingerprint, rule, path, line, preview, commit_sha, order_id, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9, ?9)",
                params![item_id, f.fingerprint, f.rule, f.path, f.line as i64, f.preview, commit, order_id, now],
            )?;
        }
        self.event(
            Some(item_id),
            "secret_finding",
            json!({
                "commit": commit,
                "findings": findings.iter().map(|f| json!({ "path": f.path, "line": f.line, "rule": f.rule, "fingerprint": f.fingerprint })).collect::<Vec<_>>(),
            }),
        )
    }

    /// After the person allowed a finding: records it, and checks the
    /// commit the scan stopped again without a new worker, answering as the
    /// worker did then (plan §4). False when there's no such commit to check,
    /// so the step opens an order as usual. Runs inside a transaction.
    fn recheck_allowed(&self, item: &Item, step: &Step, decision: Option<&str>) -> Result<bool> {
        let now = self.now();
        let open: Vec<(i64, Option<i64>)> = {
            let mut stmt = self.conn().prepare(
                "SELECT id, order_id FROM findings WHERE item_id = ?1 AND state = 'open' ORDER BY id",
            )?;
            stmt.query_map([item.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if open.is_empty() {
            return Ok(false);
        }
        self.conn().execute(
            "UPDATE findings SET state = 'allowed', decision_id = ?1, updated_at = ?2 WHERE item_id = ?3 AND state = 'open'",
            params![decision, now, item.id],
        )?;
        self.event(
            Some(item.id),
            "finding_allowed",
            json!({ "decision": decision, "count": open.len() }),
        )?;
        let Some(order_id) = open.iter().find_map(|(_, o)| *o) else {
            return Ok(false);
        };
        let original: Option<(String, Option<String>, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT step, answer, result FROM orders WHERE id = ?1",
                [order_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((ostep, Some(answer), Some(result))) = original else {
            return Ok(false);
        };
        if ostep != step.id || step.verify.as_ref().is_none_or(|v| v.is_empty()) {
            return Ok(false);
        }
        self.check_again(
            item,
            step,
            &answer,
            &result,
            true,
            "the person allowed the scan's finding",
        )?;
        Ok(true)
    }

    /// After `retry` on a person step that a failed check run sent the item
    /// to (the commit and verify job itself failed: it timed out, died, or
    /// its setup broke): runs the checks again on the work the worker
    /// submitted, without a new worker, answering as the worker did then.
    /// The worker's work is kept; `rework` is the way back to a worker.
    /// False when the step's last order didn't end that way, so the step
    /// opens an order as usual. Runs inside a transaction.
    fn rerun_checks(&self, item: &Item, step: &Step, from: Option<&str>) -> Result<bool> {
        if step.verify.as_ref().is_none_or(|v| v.is_empty()) {
            return Ok(false);
        }
        let Some(person) = from else {
            return Ok(false);
        };
        // The entry that took the item to the person step.
        let stopped: Option<(Option<String>, String, String)> = self
            .conn()
            .query_row(
                "SELECT from_step, result, payload FROM entries WHERE item_id = ?1 AND step = ?2
                 ORDER BY id DESC LIMIT 1",
                params![item.id, person],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((Some(sent_by), stop_result, payload)) = stopped else {
            return Ok(false);
        };
        if sent_by != step.id || stop_result != pipeline::FAILED {
            return Ok(false);
        }
        let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let Some(job) = payload["job"]
            .as_str()
            .map(|j| self.job(j))
            .transpose()?
            .flatten()
        else {
            return Ok(false);
        };
        if job.kind != "verify" || job.spec["step"].as_str() != Some(step.id.as_str()) {
            return Ok(false);
        }
        let Some(order_id) = job.order_id else {
            return Ok(false);
        };
        // The worker's answer the checks ran on, with no newer order since.
        let original: Option<(String, String, Option<String>, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT step, state, answer, result FROM orders WHERE id = ?1 AND item_id = ?2",
                params![order_id, item.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((ostep, ostate, Some(answer), Some(result))) = original else {
            return Ok(false);
        };
        if ostep != step.id || ostate != "submitted" {
            return Ok(false);
        }
        let newer: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM orders WHERE item_id = ?1 AND id > ?2",
            params![item.id, order_id],
            |r| r.get(0),
        )?;
        let has_worktree = item
            .worktree
            .as_deref()
            .is_some_and(|w| Path::new(w).is_dir());
        if newer > 0 || !has_worktree {
            return Ok(false);
        }
        // Not a recheck: a run that broke before its commit left the work
        // uncommitted, and this commits it, as the first run would have.
        self.check_again(
            item,
            step,
            &answer,
            &result,
            false,
            "retry after the check run itself failed; the worker's work is kept",
        )?;
        Ok(true)
    }

    /// Queues the commit and verify job again for a worker's earlier answer,
    /// as a new submitted order, so the checks route by that answer once
    /// they pass. Runs inside a transaction.
    fn check_again(
        &self,
        item: &Item,
        step: &Step,
        answer: &str,
        result: &str,
        recheck: bool,
        why: &str,
    ) -> Result<()> {
        let now = self.now();
        let answer: Value = serde_json::from_str(answer).unwrap_or(Value::Null);
        let token = ids::random_id("t_", 12);
        self.conn().execute(
            "INSERT INTO orders (token_id, item_id, step, entry_id, state, answer, answer_generation, result, created_at, ended_at)
             VALUES (?1, ?2, ?3, (SELECT MAX(id) FROM entries WHERE item_id = ?2), 'submitted', ?4, 0, ?5, ?6, ?6)",
            params![token, item.id, step.id, answer.to_string(), result, now],
        )?;
        let new_order = self.conn().last_insert_rowid();
        let message = answer["commit_message"]
            .as_str()
            .or(answer["summary"].as_str())
            .unwrap_or("EO Mini: the worker's change")
            .to_string();
        let fresh = self.item_by_id(item.id)?;
        let job = self.queue_verify_with(&fresh, Some(new_order), step, &message, recheck, None)?;
        self.event(
            Some(item.id),
            "rechecking",
            json!({ "job": job, "step": step.id, "why": why }),
        )?;
        Ok(())
    }

    /// Puts an item on step `to` and starts what that step does.
    pub(crate) fn enter(
        &self,
        item_id: i64,
        from: Option<&str>,
        to: &str,
        result: &str,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        self.enter_as(item_id, from, to, result, kind, payload, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn enter_as(
        &self,
        item_id: i64,
        from: Option<&str>,
        to: &str,
        result: &str,
        kind: &str,
        payload: Value,
        by_agent: bool,
    ) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        let ir = self.item_rules(&item)?;
        let step = ir
            .pipeline
            .step(to)
            .ok_or_else(|| anyhow!("{}'s pipeline has no step {to}", item.key))?
            .clone();
        let step_attempts = if item.step.as_deref() == Some(to) {
            item.step_attempts + 1
        } else if by_agent && payload["failed_step"].as_str() == Some(to) {
            // The driver's retry doesn't reset the failed step's count.
            payload["attempts_before"].as_i64().unwrap_or(0) + 1
        } else {
            0
        };
        let from_kind = from.and_then(|f| ir.pipeline.step(f)).and_then(Step::kind);
        let cycles = if from_kind == Some(Kind::Person) && !by_agent {
            0
        } else if from.is_some_and(|f| is_backward_as(&ir.pipeline, f, to, by_agent)) {
            item.cycles + 1
        } else {
            item.cycles
        };
        let now = self.now();
        self.conn().execute(
            "UPDATE items SET step = ?1, return_step = ?2, step_attempts = ?3, cycles = ?4,
                parked = 0, updated_at = ?5 WHERE id = ?6",
            params![to, from, step_attempts, cycles, now, item_id],
        )?;
        self.conn().execute(
            "INSERT INTO entries (item_id, step, from_step, result, kind, payload, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![item_id, to, from, result, kind, payload.to_string(), now],
        )?;
        self.event(
            Some(item_id),
            "routed",
            json!({ "from": from, "to": to, "result": result }),
        )?;

        // A new step: the last step's PR watch or check no longer applies.
        self.cancel_queued(item_id, "watch")?;
        self.cancel_queued(item_id, "check")?;
        match step.kind() {
            Some(Kind::Script) => {
                // `publish` found it; the person allowed it, and the script's
                // own scan reads the allowed list when it runs again.
                if result == "allow_finding" {
                    self.recheck_allowed(&item, &step, payload["decision"].as_str())?;
                }
                let run = step.run.as_deref().unwrap_or_default();
                let item = if result == "new_pr"
                    && matches!(scripts::parse_run(run), Ok(ScriptRef::Shipped { .. }))
                {
                    self.start_new_pr(&item)?
                } else {
                    item
                };
                self.queue_script(&item, &ir, &step)?;
            }
            Some(Kind::Person) => {
                // While the person decides, EO Mini keeps an eye on the PR, so
                // a merge or close on GitHub changes what's offered (plan §5).
                if item.pr_number.is_some() {
                    self.queue_pr_check(&item, &ir.rules, &step.id, now + PR_CHECK_EVERY_MS)?;
                }
                let has_findings = self.open_findings(item_id)? > 0;
                let results = applicable_results(
                    &step.results.clone().unwrap_or_default(),
                    &item,
                    has_findings,
                    self.blocked_replies(item_id)? > 0,
                );
                let worker_question = (result == pipeline::NEEDS_INPUT)
                    .then(|| payload["question"].as_str().map(str::to_string))
                    .flatten();
                let mut question = step.question.clone().unwrap_or_else(|| {
                    let why = stop_reason(&payload)
                        .map(|r| format!(" {r}"))
                        .unwrap_or_default();
                    format!(
                        "{} is waiting at {}.{why} Choose one of: {}.",
                        item.key,
                        step.id,
                        results.join(", ")
                    )
                });
                if let Some(plan) = plan_text(&payload) {
                    question.push_str("\n\n");
                    question.push_str(&plan);
                }
                if let Some(ignored) = self.ignored_failing_note(&item)? {
                    question.push_str("\n\n");
                    question.push_str(&ignored);
                }
                // A failed job the driver may judge first (plan §12).
                let offer = if result == pipeline::FAILED {
                    self.agent_offer(&item, &ir.pipeline, &step, from, &payload, &results)?
                } else {
                    None
                };
                let id = ids::random_id("d_", 8);
                self.conn().execute(
                    "INSERT INTO decisions (id, item_id, step, order_id, question, worker_question, results, state, created_at, agent_offer)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
                    params![
                        id,
                        item_id,
                        step.id,
                        payload["order_id"].as_i64(),
                        question,
                        worker_question,
                        json!(results).to_string(),
                        now,
                        offer.as_ref().map(Value::to_string),
                    ],
                )?;
                self.event(
                    Some(item_id),
                    "decision_opened",
                    json!({
                        "decision": id,
                        "step": step.id,
                        "results": results,
                        "agent_may_decide": offer.as_ref().map(|o| o["results"].clone()),
                    }),
                )?;
            }
            Some(Kind::Done) => {
                let outcome = step.outcome.clone().unwrap_or_else(|| "success".into());
                let cleanup = step.cleanup.clone().unwrap_or_default();
                self.end_item(&item, &ir.rules, &outcome, cleanup, None, now)?;
            }
            Some(Kind::Agent)
                if result == "allow_finding"
                    && self.recheck_allowed(&item, &step, payload["decision"].as_str())? => {}
            // `retry` after a check run that itself failed runs the checks
            // again on the submitted work; `rework` is the way to a worker.
            Some(Kind::Agent)
                if result == pipeline::AGENT_RETRY && self.rerun_checks(&item, &step, from)? => {}
            Some(Kind::Agent) => {
                let token = ids::random_id("t_", 12);
                self.conn().execute(
                    "INSERT INTO orders (token_id, item_id, step, entry_id, state, created_at)
                     VALUES (?1, ?2, ?3, (SELECT MAX(id) FROM entries WHERE item_id = ?2), 'open', ?4)",
                    params![token, item_id, step.id, now],
                )?;
                self.event(Some(item_id), "order_opened", json!({ "step": step.id }))?;
            }
            Some(Kind::Group) => self.open_group(&item, &step, from_kind, now)?,
            Some(Kind::Watch) => {
                // Going back to waiting keeps what the watch has reported;
                // give_up_after counts from the last activity or decision.
                let since = self.last_decision_at(item_id)?.unwrap_or(now).max(
                    self.conn()
                        .query_row(
                            "SELECT since FROM watches WHERE item_id = ?1 AND step = ?2",
                            params![item_id, step.id],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()?
                        .unwrap_or(now),
                );
                self.conn().execute(
                    "INSERT INTO watches (item_id, step, since) VALUES (?1, ?2, ?3)
                     ON CONFLICT (item_id, step) DO UPDATE SET since = ?3, failures = 0",
                    params![item_id, step.id, since],
                )?;
                self.queue_watch(&item, &ir.rules, &step, Some(now))?;
            }
            None => {
                bail!("{} steps aren't runnable in this eom yet", step.kind);
            }
        }
        Ok(())
    }

    /// Queues a script step's script. Runs inside a transaction.
    pub(crate) fn queue_script(&self, item: &Item, ir: &ItemRules, step: &Step) -> Result<()> {
        let run = step.run.as_deref().unwrap_or_default();
        let (name, version) = match scripts::parse_run(run) {
            Ok(ScriptRef::Shipped { name, version }) => (name, version),
            Ok(ScriptRef::Custom(name)) => {
                self.queue_custom(
                    item,
                    &ir.rules,
                    "script",
                    &name,
                    &step.id,
                    Value::Null,
                    None,
                )?;
                return Ok(());
            }
            Err(_) => bail!("{run} isn't a script this eom can run"),
        };
        let mut input = self.script_input(item, &ir.rules, Vec::new(), None)?;
        let mut remote = self.remote_input(item, &ir.rules)?;
        if name == "publish" {
            remote.nonce = Some(self.outbox_nonce(item.id, "publish", &step.id)?);
            if item.pr_number.is_none() {
                remote.linked_items = self.linked_items(item, remote.forge.as_ref())?;
            }
        }
        input.remote = Some(remote);
        self.queue_job(
            Some(item.id),
            "script",
            &name,
            version,
            &step.id,
            &input,
            None,
        )?;
        Ok(())
    }

    /// Ends an item: stale decisions, fenced orders, cancelled jobs, and its
    /// cleanup queued. Runs inside a transaction.
    fn end_item(
        &self,
        item: &Item,
        rules: &Rules,
        outcome: &str,
        cleanup: Vec<String>,
        reason: Option<&str>,
        cleanup_not_before: i64,
    ) -> Result<()> {
        let now = self.now();
        self.conn().execute(
            "UPDATE items SET state = 'done', outcome = ?1, ended_at = ?2, updated_at = ?2 WHERE id = ?3",
            params![outcome, now, item.id],
        )?;
        self.conn().execute(
            "UPDATE decisions SET state = 'stale' WHERE item_id = ?1 AND state IN ('pending', 'relayed')",
            [item.id],
        )?;
        self.conn().execute(
            "UPDATE orders SET state = 'fenced', ended_at = ?1
             WHERE item_id = ?2 AND state IN ('open', 'leased', 'release_pending', 'asked')",
            params![now, item.id],
        )?;
        self.conn().execute(
            "UPDATE jobs SET state = 'cancelled', ended_at = ?1
             WHERE item_id = ?2 AND state = 'queued' AND kind != 'cleanup'",
            params![now, item.id],
        )?;
        self.event(
            Some(item.id),
            "item_ended",
            json!({ "outcome": outcome, "cleanup": cleanup }),
        )?;
        if !cleanup.is_empty() {
            let mut input = self.script_input(item, rules, cleanup, reason)?;
            if outcome == "success" {
                input.expect_tip = item.last_verified_commit.clone();
            }
            input.restore = self.unrestored(item.id)?;
            let step = item.step.clone().unwrap_or_default();
            self.queue_job(
                Some(item.id),
                "cleanup",
                "cleanup",
                1,
                &step,
                &input,
                Some(cleanup_not_before),
            )?;
        }
        Ok(())
    }

    pub(crate) fn script_input(
        &self,
        item: &Item,
        rules: &Rules,
        remove: Vec<String>,
        reason: Option<&str>,
    ) -> Result<Input> {
        let config = rules.config()?;
        let ctx = self.item_repo(item)?;
        Ok(Input {
            item: ItemRef {
                key: item.key.clone(),
                title: item.title.clone(),
            },
            repo: RepoRef {
                toplevel: ctx.top(),
                common_dir: ctx.repo.common_dir.clone(),
            },
            worktree: item.worktree.clone().map(PathBuf::from).unwrap_or_default(),
            worktree_roots: self.worktree_roots(&ctx),
            branch: item.branch.clone().unwrap_or_default(),
            base_commit: item.base_commit.clone(),
            setup_cmd: config.setup_cmd.clone(),
            copy: config.verify.copy.clone(),
            remove,
            reason: reason.map(str::to_string),
            verify_checkout: item.verify_path.clone().map(PathBuf::from),
            expect_tip: None,
            verify: None,
            secrets: Default::default(),
            remote: None,
            restore: None,
        })
    }

    /// The remote, the base branch on it and the item's PR, for the scripts
    /// that sync and publish (plan §5).
    fn remote_input(&self, item: &Item, rules: &Rules) -> Result<RemoteInput> {
        let config = rules.config()?;
        let ctx = self.item_repo(item)?;
        let has_origin = ctx.repo.config("remote.origin.url").is_some();
        let forge = crate::shipped::forge::Remote::for_repo(&config, &ctx.repo);
        let github_repo = forge.as_ref().and_then(|f| f.github_repo());
        let reviewers = self.reviewers_for(item)?;
        let new_reviewers =
            self.new_reviewers(item, &rules.pipeline(&item.pipeline)?, reviewers.as_ref())?;
        let agent_config: Vec<String> = {
            let mut stmt = self.conn().prepare(
                "SELECT payload FROM entries WHERE item_id = ?1 AND payload LIKE '%agent_config%' ORDER BY id",
            )?;
            let rows = stmt.query_map([item.id], |r| r.get::<_, String>(0))?;
            let mut all: Vec<String> = Vec::new();
            for p in rows {
                let v: Value = serde_json::from_str(&p?).unwrap_or(Value::Null);
                for f in v["verification"]["agent_config"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(f) = f.as_str()
                        && !all.iter().any(|a| a == f)
                    {
                        all.push(f.to_string());
                    }
                }
            }
            all
        };
        let mut allowed = self.allowed_fingerprints(item.id)?;
        for f in rules.allowed_fingerprints() {
            if !allowed.contains(&f) {
                allowed.push(f);
            }
        }
        let targets = self.targets(item, &config.base_branch)?;
        let secret_patterns = ctx.secret_patterns(&config);
        // With a pattern that can't be used, `publish` stops at its scan,
        // before it needs a description, and says so; a watch goes on.
        let body = match Compiled::new(&secret_patterns) {
            Ok(own) => self.pr_description(item, &own)?,
            Err(_) => String::new(),
        };
        Ok(RemoteInput {
            name: if has_origin {
                "origin".into()
            } else {
                String::new()
            },
            base_branch: targets.first().to_string(),
            base_fallbacks: targets.branches[1..].to_vec(),
            stacked: targets.stacked,
            stacked_on_branch: targets.stacked_on_branch.clone(),
            github_repo,
            forge,
            last_verified: item.last_verified_commit.clone(),
            approved: item.approved_commit.clone(),
            pushed: item.pushed_commit.clone(),
            regular_pr: config.regular_pr_without_drafts || self.entered_by(item, "regular_pr")?,
            pr_number: item.pr_number,
            reviewers,
            reviewers_of_item: item.reviewers.is_some(),
            new_reviewers,
            act_on_comments_from: config.act_on_comments_from.clone(),
            pr_labels: config.pr_labels.clone(),
            pr_assignees: crate::pr_assignees::wanted(config.pr_assignees.as_deref()),
            linked_items: Vec::new(),
            title: crate::pr_description::title_as(
                config.pr_title.as_deref(),
                &item.title,
                Self::reference(item),
            ),
            body,
            // The project's id, which the registry keeps, whatever a
            // repository's settings file says.
            project_id: self.project.config.project_id.clone(),
            earlier_project_ids: self.earlier_projects(item.id)?,
            nonce: None,
            allowed_findings: allowed,
            secret_patterns,
            size_limit_mb: Some(config.verify.size_limit_mb),
            agent_config,
            sign: config.commits.sign,
            pr_branch: item.pr_branch.clone(),
            watch_state: Value::Null,
            last_decision_at: self.last_decision_at(item.id)?,
            ignore_checks: item.ignore_checks.clone(),
            replies: self.pending_replies(item.id)?,
        })
    }

    /// The items in other repositories that `item` waited for, for the links
    /// its new PR opens with (`linked_prs`). `forge` is where its own go.
    fn linked_items(
        &self,
        item: &Item,
        forge: Option<&crate::shipped::forge::Remote>,
    ) -> Result<Vec<crate::linked_prs::LinkedItem>> {
        let gates = self.gates(item.id)?;
        if gates.is_empty() {
            return Ok(Vec::new());
        }
        let here = self.item_repo(item)?.name;
        let mut out = Vec::new();
        for (b, _) in gates {
            // A repository that has left the project, or moved, has no forge
            // here; the script says so.
            let ctx = self.item_repo(&b).ok();
            let name = match &ctx {
                Some(c) => c.name.clone(),
                None => b.repo.clone().unwrap_or_default(),
            };
            let there = ctx.and_then(|c| c.forge());
            if name == here || (there.is_some() && there.as_ref() == forge) {
                continue;
            }
            out.push(crate::linked_prs::LinkedItem {
                key: b.key.clone(),
                repo: name,
                forge: there,
                pr_number: b.pr_number,
                pr_url: b.pr_url.clone(),
                pr_state: b.pr_state.clone(),
                abandoned: b.state == "done" && b.outcome.as_deref() != Some("success"),
            });
        }
        Ok(out)
    }

    /// What the item is called outside EO Mini: its outside ticket, or else
    /// its key.
    fn reference(item: &Item) -> &str {
        crate::pr_description::reference(item.ticket.as_deref(), &item.key)
    }

    /// The description for the item's new PR: the repository's own template
    /// as the reviewer filled it in (see `pr_template`), or else what
    /// changed, why and how it was tested, from its entries (see
    /// `pr_description`).
    fn pr_description(&self, item: &Item, own: &Compiled) -> Result<String> {
        let payloads = self.entry_payloads(item.id)?;
        if let Some(filled) = crate::pr_template::filled(&payloads, own) {
            return Ok(filled);
        }
        Ok(self.describe(item, &item.body, &payloads, own))
    }

    /// What EO Mini recorded of the item's work, without the item's own
    /// text, for the reviewer who fills in the repository's template.
    pub(crate) fn recorded_work(&self, item: &Item, own: &Compiled) -> Result<String> {
        Ok(self.describe(item, "", &self.entry_payloads(item.id)?, own))
    }

    fn describe(&self, item: &Item, body: &str, payloads: &[Value], own: &Compiled) -> String {
        crate::pr_description::describe(
            &item.title,
            body,
            Self::reference(item),
            item.last_verified_commit.as_deref(),
            payloads,
            own,
        )
    }

    /// The payloads of the item's entries, oldest first.
    fn entry_payloads(&self, item_id: i64) -> Result<Vec<Value>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT payload FROM entries WHERE item_id = ?1 ORDER BY id")?;
        Ok(stmt
            .query_map([item_id], |r| r.get::<_, String>(0))?
            .filter_map(|p| p.ok())
            .map(|p| serde_json::from_str(&p).unwrap_or(Value::Null))
            .collect())
    }

    /// Who reviews the item's PR: the people named for the item, or else the
    /// repository's reviewers; none when the person hasn't said.
    pub(crate) fn reviewers_for(&self, item: &Item) -> Result<Option<Vec<String>>> {
        if item.reviewers.is_some() {
            return Ok(item.reviewers.clone());
        }
        match self.item_repo(item)?.reviewers() {
            Some(r) => Ok(Some(r)),
            None => self.reviewers_decided(item.id),
        }
    }

    /// The reviewers the person chose at the item's own `reviewers` or
    /// `no_reviewers` decision, newest first: for a repository the registry
    /// can't keep them for. One chosen on the computer an item was imported
    /// from was that computer's choice.
    fn reviewers_decided(&self, item_id: i64) -> Result<Option<Vec<String>>> {
        let row: Option<(String, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT result, answer FROM decisions
                 WHERE item_id = ?1 AND state = 'decided' AND result IN ('reviewers', 'no_reviewers')
                   AND decided_at > COALESCE((SELECT MAX(at) FROM events
                        WHERE item_id = ?1 AND kind = 'item_imported'), 0)
                 ORDER BY decided_at DESC, rowid DESC LIMIT 1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((r, _)) if r == "no_reviewers" => Some(Vec::new()),
            Some((_, answer)) => crate::registry::parse_reviewers(&answer.unwrap_or_default()).ok(),
            None => None,
        })
    }

    /// Keeps the person's `reviewers` or `no_reviewers` answer for the
    /// item's repository in the registry, with their words, so the next PR
    /// there doesn't ask again. A project the registry doesn't hold keeps it
    /// on the item's decision alone.
    fn remember_reviewers(
        &self,
        item_id: i64,
        reviewers: &[String],
        quote: Option<&str>,
        channel: &str,
    ) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        let ctx = self.item_repo(&item)?;
        let Some(row) = ctx.row.as_ref() else {
            return Ok(());
        };
        let reg = crate::registry::Registry::open()?;
        let changes = crate::registry::RepoChanges {
            reviewers: Some(Some(reviewers.to_vec())),
            ..Default::default()
        };
        reg.update_repo(&row.project_id, &row.name, &changes)?;
        reg.log_change(
            Some(&row.project_id),
            "repo_update",
            &json!({ "repo": row.name, "changes": changes, "item": item.key }),
            quote,
            channel,
        )?;
        Ok(())
    }

    /// Whether the entry that brought the item to its current step came
    /// from `result`, such as the person's `regular_pr`.
    fn entered_by(&self, item: &Item, result: &str) -> Result<bool> {
        let last: Option<(String, String)> = self
            .conn()
            .query_row(
                "SELECT step, result FROM entries WHERE item_id = ?1 ORDER BY id DESC LIMIT 1",
                [item.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        // The newest entry is the one whose result routed the item into its
        // current step, so it belongs to the step before this one.
        Ok(last.is_some_and(|(step, r)| Some(step) != item.step && r == result))
    }

    /// Runs the watch step's check script at `at`.
    pub(crate) fn queue_watch(
        &self,
        item: &Item,
        rules: &Rules,
        step: &Step,
        at: Option<i64>,
    ) -> Result<()> {
        let run = step.run.as_deref().unwrap_or_default();
        let watch_state = self
            .conn()
            .query_row(
                "SELECT state FROM watches WHERE item_id = ?1 AND step = ?2",
                params![item.id, step.id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let (name, version) = match scripts::parse_run(run) {
            Ok(ScriptRef::Shipped { name, version }) => (name, version),
            Ok(ScriptRef::Custom(name)) => {
                self.cancel_queued(item.id, "watch")?;
                self.queue_custom(item, rules, "watch", &name, &step.id, watch_state, at)?;
                return Ok(());
            }
            Err(_) => bail!("{run} isn't a script this eom can run"),
        };
        let mut input = self.script_input(item, rules, Vec::new(), None)?;
        let mut remote = self.remote_input(item, rules)?;
        remote.watch_state = watch_state;
        // Only a watch that goes on to ask them has a use for these.
        if !crate::item_reviewers::asks_once_passed(&rules.pipeline(&item.pipeline)?, step) {
            remote.new_reviewers = None;
        }
        input.remote = Some(remote);
        self.cancel_queued(item.id, "watch")?;
        self.queue_job(Some(item.id), "watch", &name, version, &step.id, &input, at)?;
        Ok(())
    }

    /// Queues a project script (docs/scripts.md): the copy the item's rules
    /// keep, named by its hash, so an edit made since never reaches it.
    #[allow(clippy::too_many_arguments)]
    fn queue_custom(
        &self,
        item: &Item,
        rules: &Rules,
        kind: &str,
        name: &str,
        step: &str,
        state: Value,
        not_before: Option<i64>,
    ) -> Result<String> {
        let kept = rules.custom_scripts.get(name).ok_or_else(|| {
            anyhow!(
                "{}'s rules don't hold the project script `{name}`",
                item.key
            )
        })?;
        let manifest = kept
            .parsed()
            .with_context(|| format!("eom/scripts/{name}.yaml in {}'s rules", item.key))?;
        let snapshot = item
            .snapshot_id
            .ok_or_else(|| anyhow!("{} has no rules recorded", item.key))?;
        let config = rules.config()?;
        let ctx = self.item_repo(item)?;
        let forge = crate::shipped::forge::Remote::for_repo(&config, &ctx.repo);
        let github_repo = forge.as_ref().and_then(|f| f.github_repo());
        let input = crate::custom::Input {
            script: name.to_string(),
            step: step.to_string(),
            item: crate::custom::InputItem {
                key: item.key.clone(),
                title: item.title.clone(),
                body: item.body.clone(),
            },
            repo: ctx.top(),
            worktree: item.worktree.clone().map(PathBuf::from),
            branch: item.branch.clone(),
            base_branch: self.targets(item, &config.base_branch)?.first().to_string(),
            base_commit: item.base_commit.clone(),
            last_verified_commit: item.last_verified_commit.clone(),
            pushed_commit: item.pushed_commit.clone(),
            github_repo,
            forge,
            pr: item.pr_number.map(|number| crate::custom::InputPr {
                number,
                url: item.pr_url.clone(),
                state: item.pr_state.clone(),
            }),
            // A watch that hasn't answered yet has an empty state.
            state: match state {
                Value::Object(m) if m.is_empty() => Value::Null,
                s => s,
            },
            secrets: Default::default(),
        };
        let id = ids::random_id("j_", 12);
        let spec = json!({
            "script": name,
            "step": step,
            "custom": {
                "hash": kept.hash,
                "snapshot": snapshot,
                "answers": manifest.answers(),
                "outside_text": manifest.outside_text_results,
            },
            "input": input,
        });
        let now = self.now();
        self.conn().execute(
            "INSERT INTO jobs (id, item_id, kind, spec, state, not_before, safe_to_repeat,
                time_limit_secs, result_path, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                item.id,
                kind,
                spec.to_string(),
                not_before,
                manifest.safe_to_repeat as i64,
                manifest.time_limit_secs() as i64,
                jobs::result_path(&self.data_dir, &id).to_string_lossy(),
                now
            ],
        )?;
        self.event(
            Some(item.id),
            "job_queued",
            json!({ "job": id, "kind": kind, "script": name, "hash": kept.short_hash(), "step": step }),
        )?;
        Ok(id)
    }

    /// Reads the PR's state at `at` while the item waits at person step `step`.
    pub(crate) fn queue_pr_check(
        &self,
        item: &Item,
        rules: &Rules,
        step: &str,
        at: i64,
    ) -> Result<()> {
        let mut input = self.script_input(item, rules, Vec::new(), None)?;
        input.remote = Some(self.remote_input(item, rules)?);
        self.cancel_queued(item.id, "check")?;
        self.queue_job(
            Some(item.id),
            "check",
            "pr-state",
            1,
            step,
            &input,
            Some(at),
        )?;
        Ok(())
    }

    /// Drops the item's queued jobs of `kind`: a newer one replaces them.
    fn cancel_queued(&self, item_id: i64, kind: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE jobs SET state = 'cancelled', result = 'cancelled', ended_at = ?1
             WHERE item_id = ?2 AND kind = ?3 AND state = 'queued'",
            params![self.now(), item_id, kind],
        )?;
        Ok(())
    }

    /// The person chose `new_pr`: the next push goes to a new branch on the
    /// remote, which gets a PR of its own. The old PR is left as it is.
    fn start_new_pr(&self, item: &Item) -> Result<Item> {
        let base = item
            .branch
            .clone()
            .unwrap_or_else(|| format!("eom/{}", item.key));
        let earlier: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM events WHERE item_id = ?1 AND kind = 'new_pr'",
            params![item.id],
            |r| r.get(0),
        )?;
        let n = earlier + 2;
        let branch = format!("{base}-{n}");
        self.conn().execute(
            "UPDATE items SET pr_number = NULL, pr_url = NULL, pr_state = NULL, pushed_commit = NULL,
                pr_branch = ?1, updated_at = ?2 WHERE id = ?3",
            params![branch, self.now(), item.id],
        )?;
        self.event(
            Some(item.id),
            "new_pr",
            json!({ "previous": item.pr_number, "branch": branch }),
        )?;
        self.item_by_id(item.id)
    }

    /// When the person last decided anything on the item (ms).
    /// Replies blocked by a scan, waiting on the person.
    fn blocked_replies(&self, item_id: i64) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM replies WHERE item_id = ?1 AND state = 'blocked'",
            [item_id],
            |r| r.get(0),
        )?)
    }

    /// Approved and blocked replies, oldest first, for `eom:reply-pr`.
    fn pending_replies(&self, item_id: i64) -> Result<Vec<crate::shipped::ReplyInput>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, comment_id, body, author, comment_url FROM replies
             WHERE item_id = ?1 AND state IN ('approved', 'blocked') ORDER BY id",
        )?;
        let rows = stmt
            .query_map([item_id], |r| {
                Ok(crate::shipped::ReplyInput {
                    id: r.get(0)?,
                    comment_id: r.get(1)?,
                    body: r.get(2)?,
                    author: r.get(3)?,
                    url: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The comments of the item's latest `pr_comments` entry.
    fn latest_comments(&self, item_id: i64) -> Result<Vec<Value>> {
        let payload: Option<String> = self
            .conn()
            .query_row(
                "SELECT payload FROM entries WHERE item_id = ?1 AND kind = 'pr_comments'
                 ORDER BY id DESC LIMIT 1",
                [item_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(payload
            .and_then(|p| serde_json::from_str::<Value>(&p).ok())
            .and_then(|p| p["entry"]["comments"].as_array().cloned())
            .unwrap_or_default())
    }

    fn add_reply(
        &self,
        item_id: i64,
        comment_id: &str,
        body: &str,
        comments: &[Value],
        decision: &str,
    ) -> Result<()> {
        let c = comments
            .iter()
            .find(|c| c["id"].as_str() == Some(comment_id));
        self.conn().execute(
            "INSERT INTO replies (item_id, comment_id, author, comment_url, body, state, decision_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'approved', ?6, ?7)",
            params![
                item_id,
                comment_id,
                c.and_then(|c| c["author"].as_str()),
                c.and_then(|c| c["url"].as_str()),
                body,
                decision,
                self.now()
            ],
        )?;
        Ok(())
    }

    /// What a person decision at a reply step does to the item's replies
    /// (plan §5): approving a planner's plan approves its replies, `edited`
    /// puts the person's own text in their place (or in place of the blocked
    /// ones), `rejected` drops what was blocked. Answers the plan's change
    /// when the person approved one, for the implementer's entry.
    /// The driver's plan the item is waiting on at `step`, if the entry that
    /// brought it there is one (a `planned` answer from the `plan` action):
    /// its text and summary.
    fn driver_plan_at(&self, item_id: i64, step: &str) -> Result<Option<Value>> {
        let latest = self.latest_payload(item_id, step)?;
        if latest["result"].as_str() != Some("planned") {
            return Ok(None);
        }
        let Some(text) = latest["plan"].as_str().filter(|t| !t.trim().is_empty()) else {
            return Ok(None);
        };
        Ok(Some(json!({
            "text": text.trim(),
            "summary": latest["summary"],
        })))
    }

    /// What came with the item when it last reached `step`.
    fn latest_payload(&self, item_id: i64, step: &str) -> Result<Value> {
        Ok(self
            .conn()
            .query_row(
                "SELECT payload FROM entries WHERE item_id = ?1 AND step = ?2 ORDER BY id DESC LIMIT 1",
                params![item_id, step],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or(Value::Null))
    }

    /// Whether the person's `result` at `step` sends the item to a worker,
    /// who then builds to its plan.
    fn goes_to_worker(&self, item: &Item, step: &str, result: &str) -> Result<bool> {
        let ir = self.item_rules(item)?;
        let target = match ir.pipeline.step(step).and_then(|s| s.routes.get(result)) {
            Some(t) if t == pipeline::RETURN => item.return_step.as_ref(),
            t => t,
        };
        Ok(target
            .and_then(|t| ir.pipeline.step(t))
            .is_some_and(|s| match s.kind() {
                Some(Kind::Agent) => s.role.as_deref() != Some(pipeline::DRIVER_ROLE),
                kind => kind == Some(Kind::Group),
            }))
    }

    /// Whether the driver may update the item's plan with the person's
    /// decision at `step`: the item has a plan, the step isn't the plan's own
    /// approval, and one of `results` sends the item to a worker.
    pub(crate) fn plan_may_change(
        &self,
        item: &Item,
        step: &str,
        results: &[String],
    ) -> Result<bool> {
        if self.item_plan(item.id)?.is_none() || self.driver_plan_at(item.id, step)?.is_some() {
            return Ok(false);
        }
        for r in results {
            if self.goes_to_worker(item, step, r)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Refuses an updated plan that has nothing to update, no worker to go
    /// to, or no words of the person's behind it.
    fn check_updated_plan(
        &self,
        item: &Item,
        step: &str,
        result: &str,
        answer: Option<&str>,
    ) -> Result<()> {
        if self.driver_plan_at(item.id, step)?.is_some() {
            bail!(
                "the person is deciding on the plan itself at {step}, so leave updated_plan out; `revise` with what they want changed brings it back to you"
            );
        }
        if self.item_plan(item.id)?.is_none() {
            bail!(
                "{} has no approved plan, so there's none to update; leave updated_plan out. The person's answer reaches the worker without it",
                item.key
            );
        }
        if !self.goes_to_worker(item, step, result)? {
            bail!(
                "`{result}` doesn't send {} to a worker, so leave updated_plan out",
                item.key
            );
        }
        // A change the planner worked out from PR comments carries its own
        // words; anything else needs the person's.
        if answer.is_none_or(|a| a.trim().is_empty())
            && self.latest_payload(item.id, step)?["result"] != "planned_change"
        {
            bail!(
                "updated_plan follows what the person said to change, so give their instructions as the answer, or leave it out"
            );
        }
        Ok(())
    }

    /// The item's plan: the one the person last approved, kept as the entry
    /// their approval made, or the driver's later update of it, kept with the
    /// decision whose words it was updated from.
    pub fn item_plan(&self, item_id: i64) -> Result<Option<ItemPlan>> {
        let row: Option<(String, i64)> = self
            .conn()
            .query_row(
                "SELECT payload, created_at FROM entries WHERE item_id = ?1
                 AND (kind = 'plan_approved' OR json_extract(payload, '$.updated_plan') IS NOT NULL)
                 ORDER BY id DESC LIMIT 1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((payload, at)) = row else {
            return Ok(None);
        };
        let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let updated = p["updated_plan"].as_str();
        let Some(text) = updated.or(p["plan"]["text"].as_str()) else {
            return Ok(None);
        };
        let at = crate::ids::format_ms(at);
        let (approved_at, updated_at) = match updated {
            Some(_) => (None, Some(at)),
            None => (Some(at), None),
        };
        let quote: Option<String> = match p["decision"].as_str() {
            Some(d) => self
                .conn()
                .query_row("SELECT quote FROM decisions WHERE id = ?1", [d], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten(),
            None => None,
        };
        Ok(Some(ItemPlan {
            text: text.to_string(),
            // The approved plan's summary may not fit its update.
            summary: match updated {
                Some(_) => None,
                None => p["plan"]["summary"].as_str().map(str::to_string),
            },
            approved_at,
            updated_at,
            quote,
            answer: p["answer"]
                .as_str()
                .filter(|a| !a.trim().is_empty())
                .map(str::to_string),
        }))
    }

    fn settle_replies(
        &self,
        item_id: i64,
        step: &str,
        result: &str,
        answer: Option<&str>,
        decision: &str,
    ) -> Result<Option<Value>> {
        let latest: Option<String> = self
            .conn()
            .query_row(
                "SELECT payload FROM entries WHERE item_id = ?1 AND step = ?2 ORDER BY id DESC LIMIT 1",
                params![item_id, step],
                |r| r.get(0),
            )
            .optional()?;
        let latest = latest
            .and_then(|p| serde_json::from_str::<Value>(&p).ok())
            .unwrap_or(Value::Null);
        let is_plan = matches!(
            latest["result"].as_str(),
            Some("planned_change" | "planned_reply")
        );
        let blocked: Vec<(i64, String)> = {
            let mut stmt = self.conn().prepare(
                "SELECT id, comment_id FROM replies WHERE item_id = ?1 AND state = 'blocked' ORDER BY id",
            )?;
            stmt.query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !is_plan && blocked.is_empty() {
            return Ok(None);
        }
        let comments = self.latest_comments(item_id)?;
        let planned: Vec<(String, String)> = latest["replies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                Some((
                    r["comment_id"].as_str()?.to_string(),
                    r["body"].as_str()?.to_string(),
                ))
            })
            .collect();
        // The blocked text is gone, and with it what the scan found in it.
        let drop_blocked = || -> Result<()> {
            if blocked.is_empty() {
                return Ok(());
            }
            self.conn().execute(
                "UPDATE replies SET state = 'dropped' WHERE item_id = ?1 AND state = 'blocked'",
                [item_id],
            )?;
            self.conn().execute(
                "UPDATE findings SET state = 'resolved', updated_at = ?1 WHERE item_id = ?2 AND state = 'open'",
                params![self.now(), item_id],
            )?;
            Ok(())
        };
        match result {
            "approved" if is_plan => {
                for (comment_id, body) in &planned {
                    self.add_reply(item_id, comment_id, body, &comments, decision)?;
                }
                if latest["result"].as_str() == Some("planned_change") {
                    return Ok(Some(json!({
                        "change": latest["change"],
                        "summary": latest["summary"],
                        "replies": planned.len(),
                        "comments": comments,
                    })));
                }
            }
            "edited" => {
                let to = blocked
                    .first()
                    .map(|(_, c)| c.clone())
                    .or_else(|| planned.first().map(|(c, _)| c.clone()))
                    .or_else(|| {
                        comments
                            .first()
                            .and_then(|c| c["id"].as_str().map(str::to_string))
                    });
                drop_blocked()?;
                if let Some(to) = to {
                    let text = answer.unwrap_or_default().trim();
                    self.add_reply(item_id, &to, text, &comments, decision)?;
                }
            }
            "rejected" => drop_blocked()?,
            _ => {}
        }
        Ok(None)
    }

    fn last_decision_at(&self, item_id: i64) -> Result<Option<i64>> {
        Ok(self.conn().query_row(
            "SELECT MAX(decided_at) FROM decisions WHERE item_id = ?1 AND state = 'decided'",
            [item_id],
            |r| r.get(0),
        )?)
    }

    /// The nonce of the item's pending outside effect for this step, made in
    /// the step-change transaction and reused by every retry (plan §7).
    fn outbox_nonce(&self, item_id: i64, kind: &str, step: &str) -> Result<String> {
        let found: Option<String> = self
            .conn()
            .query_row(
                "SELECT marker_nonce FROM outbox WHERE item_id = ?1 AND kind = ?2 AND state = 'pending' ORDER BY id DESC LIMIT 1",
                params![item_id, kind],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(n) = found {
            return Ok(n);
        }
        let nonce = ids::random_id("n_", 12);
        self.conn().execute(
            "INSERT INTO outbox (item_id, kind, payload, marker_nonce, state, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
            params![
                item_id,
                kind,
                json!({ "step": step }).to_string(),
                nonce,
                self.now()
            ],
        )?;
        Ok(nonce)
    }

    /// The tests an item runs: its test profiles' commands, or the whole
    /// suite (`test_cmd`) when it picked none, under the rules it keeps.
    pub fn test_plan(&self, item: &Item, config: &ProjectConfig) -> crate::profiles::Plan {
        crate::profiles::Plan::of(
            item.test_profiles.as_deref(),
            config.test_cmd.as_deref(),
            &config.test_profiles,
        )
    }

    /// Where an item's verify checkout lives, and the file that records its
    /// last successful setup.
    pub fn verify_paths(&self, key: &str) -> (PathBuf, PathBuf) {
        let dir = self.data_dir.join("verify");
        (dir.join(key), dir.join(format!("{key}.setup")))
    }

    /// Queues the commit and verify job for a submitted order (plan §7).
    /// Runs inside a transaction.
    pub(crate) fn queue_verify(
        &self,
        item: &Item,
        order_id: i64,
        step: &Step,
        message: &str,
    ) -> Result<String> {
        self.queue_verify_with(item, Some(order_id), step, message, false, None)
    }

    /// Queues the commit and verify job; with `recheck`, it commits nothing
    /// and checks the commit the worktree holds (after an allowed finding).
    /// `then` is the result to route by once the checks pass, for a script
    /// step's commit (a `sync` merge), which has no worker's order.
    pub(crate) fn queue_verify_with(
        &self,
        item: &Item,
        order_id: Option<i64>,
        step: &Step,
        message: &str,
        recheck: bool,
        then: Option<&str>,
    ) -> Result<String> {
        let ir = self.item_rules(item)?;
        let config = ir.rules.config()?;
        let (checkout, setup_state) = self.verify_paths(&item.key);
        let mut input = self.script_input(item, &ir.rules, Vec::new(), None)?;
        input.verify_checkout = Some(checkout.clone());
        let tests = self.test_plan(item, &config);
        input.verify = Some(VerifyInput {
            message: message.to_string(),
            checks: step.verify.clone().unwrap_or_default(),
            last_verified: item.last_verified_commit.clone(),
            setup_state,
            test_cmd: if tests.is_partial() {
                tests.command()
            } else {
                config.test_cmd.clone()
            },
            test_profiles: tests.profiles.clone(),
            setup: config.verify.setup.clone().or(config.setup_cmd.clone()),
            keep: config.verify.keep.clone(),
            setup_inputs: config.verify.setup_inputs.clone(),
            allow_rule_edits: item.allow_rule_edits,
            sandbox: SandboxInput {
                enabled: config.verify.sandbox,
                network: config.verify.network,
                data_dir: self.data_dir.clone(),
                caches: config.verify.caches.clone(),
                env: config.verify.env.clone(),
                read: config
                    .verify
                    .read
                    .iter()
                    .map(|r| crate::paths::expand_home(r))
                    .collect(),
                build_dir: config
                    .verify
                    .reuse_build
                    .then(|| crate::sandbox::build_dir(&checkout)),
                jobs: config.verify.jobs,
            },
            hooks: config.verify.hooks.clone(),
            sign: config.commits.sign,
            allowed_findings: {
                let mut all = self.allowed_fingerprints(item.id)?;
                for f in ir.rules.allowed_fingerprints() {
                    if !all.contains(&f) {
                        all.push(f);
                    }
                }
                all
            },
            secret_patterns: self.item_repo(item)?.secret_patterns(&config),
            size_limit_mb: Some(config.verify.size_limit_mb),
            recheck,
        });
        self.conn().execute(
            "UPDATE items SET verify_path = ?1, updated_at = ?2 WHERE id = ?3",
            params![checkout.to_string_lossy(), self.now(), item.id],
        )?;
        let id = self.queue_job(Some(item.id), "verify", "verify", 1, &step.id, &input, None)?;
        if let Some(order_id) = order_id {
            self.conn().execute(
                "UPDATE jobs SET order_id = ?1 WHERE id = ?2",
                params![order_id, id],
            )?;
        }
        if let Some(then) = then {
            self.conn().execute(
                "UPDATE jobs SET spec = json_set(spec, '$.then', ?1) WHERE id = ?2",
                params![then, id],
            )?;
        }
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_job(
        &self,
        item_id: Option<i64>,
        kind: &str,
        script: &str,
        version: u32,
        step: &str,
        input: &Input,
        not_before: Option<i64>,
    ) -> Result<String> {
        let manifest = scripts::shipped(script, version)
            .ok_or_else(|| anyhow!("this eom has no script eom:{script}@{version}"))?;
        let id = ids::random_id("j_", 12);
        let spec = json!({
            "script": script,
            "version": version,
            "step": step,
            "input": input,
        });
        let now = self.now();
        self.conn().execute(
            "INSERT INTO jobs (id, item_id, kind, spec, state, not_before, safe_to_repeat,
                time_limit_secs, result_path, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                item_id,
                kind,
                spec.to_string(),
                not_before,
                manifest.safe_to_repeat as i64,
                manifest.time_limit_secs as i64,
                jobs::result_path(&self.data_dir, &id).to_string_lossy(),
                now
            ],
        )?;
        self.event(
            item_id,
            "job_queued",
            json!({ "job": id, "kind": kind, "script": format!("eom:{script}@{version}"), "step": step }),
        )?;
        Ok(id)
    }

    /// Cancels an open item: its work stops, it ends as abandoned, and its
    /// cleanup archives the worktree before removing it.
    pub fn cancel_item(
        &self,
        key: &str,
        reason: Option<&str>,
        quote: Option<&str>,
    ) -> Result<Cancelled> {
        let item = self.item(key)?;
        if item.state == "done" {
            bail!(
                "{key} already ended ({}); there's nothing to cancel",
                item.outcome.as_deref().unwrap_or("done")
            );
        }
        let ir = self.item_rules(&item)?;
        let abandoned = ir
            .pipeline
            .steps
            .iter()
            .find(|s| s.kind() == Some(Kind::Done) && s.outcome.as_deref() == Some("abandoned"))
            .cloned();
        let cleanup = abandoned
            .as_ref()
            .and_then(|s| s.cleanup.clone())
            .unwrap_or_else(|| vec!["worktree".to_string()]);
        let now = self.now();
        let mut to_kill: Vec<u32> = Vec::new();
        let mut not_before = now;
        self.tx(|| {
            let last_call: Option<i64> = self.conn().query_row(
                "SELECT MAX(last_worker_call_at) FROM orders WHERE item_id = ?1",
                [item.id],
                |r| r.get(0),
            )?;
            if let Some(t) = last_call
                && t + CLEANUP_DELAY_MS > now
            {
                not_before = t + CLEANUP_DELAY_MS;
            }
            let mut stmt = self.conn().prepare(
                "SELECT pid FROM jobs WHERE item_id = ?1 AND state = 'running' AND pid IS NOT NULL",
            )?;
            to_kill = stmt
                .query_map([item.id], |r| r.get::<_, i64>(0))?
                .filter_map(|p| p.ok())
                .map(|p| p as u32)
                .collect();
            drop(stmt);
            self.conn().execute(
                "UPDATE jobs SET state = 'cancelled', ended_at = ?1
                 WHERE item_id = ?2 AND state IN ('queued', 'running')",
                params![now, item.id],
            )?;
            let to = abandoned.as_ref().map(|s| s.id.clone());
            self.conn().execute(
                "UPDATE items SET step = COALESCE(?1, step), updated_at = ?2 WHERE id = ?3",
                params![to, now, item.id],
            )?;
            self.conn().execute(
                "INSERT INTO entries (item_id, step, from_step, result, kind, payload, created_at)
                 VALUES (?1, ?2, ?3, 'cancelled', 'cancel', ?4, ?5)",
                params![
                    item.id,
                    to.clone().or(item.step.clone()).unwrap_or_default(),
                    item.step,
                    json!({ "reason": reason, "quote": quote }).to_string(),
                    now
                ],
            )?;
            self.event(
                Some(item.id),
                "cancelled",
                json!({ "from": item.step, "reason": reason, "quote": quote }),
            )?;
            let item = self.item_by_id(item.id)?;
            self.end_item(
                &item,
                &ir.rules,
                "abandoned",
                cleanup.clone(),
                reason,
                not_before,
            )
        })?;
        for pid in &to_kill {
            proc::kill_group(*pid, proc::SIGTERM);
        }
        // Give the stopped jobs a moment to exit before the cleanup starts.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while to_kill.iter().any(|p| proc::alive(*p, None)) && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = self.tick();
        let item = self.item(key)?;
        let delayed = not_before > now;
        let message = if delayed {
            format!(
                "{key} is cancelled. A worker called recently, so its cleanup waits until {} before it archives and removes the worktree.",
                ids::format_ms(not_before)
            )
        } else {
            format!(
                "{key} is cancelled. Its cleanup archives the worktree under refs/eom/archive/{key}/ before removing anything."
            )
        };
        Ok(Cancelled {
            key: key.to_string(),
            step: item.step,
            cleanup,
            cleanup_after: delayed.then(|| ids::format_ms(not_before)),
            message,
        })
    }

    /// Why a job failed, once it has.
    pub(crate) fn job_cause(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT cause FROM jobs WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// What the driver may choose on a failed job that sent the item to
    /// `person` (plan §12), or `None` when it's the person's alone: agent
    /// judgment is off for the pipeline or the step, the job's cause isn't
    /// one the agent can fix, or neither `retry` nor `rework` routes the way
    /// the agent's choices must.
    fn agent_offer(
        &self,
        item: &Item,
        p: &Pipeline,
        person: &Step,
        from: Option<&str>,
        payload: &Value,
        results: &[String],
    ) -> Result<Option<Value>> {
        let Some(failed) = from.and_then(|f| p.step(f)) else {
            return Ok(None);
        };
        if p.agent_tries() == 0 || failed.agent_judges == Some(false) {
            return Ok(None);
        }
        let Some(job) = payload["job"]
            .as_str()
            .map(|j| self.job(j))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let cause = self
            .job_cause(&job.id)?
            .unwrap_or_else(|| "exit".to_string());
        if !agent_may_judge(&cause) {
            return Ok(None);
        }
        let custom = job.spec.get("custom").is_some_and(Value::is_object);
        let repeatable = !custom || job.safe_to_repeat;
        let offers = |r: &str| results.iter().any(|x| x == r);
        let mut choices: Vec<&str> = Vec::new();
        if repeatable
            && offers(pipeline::AGENT_RETRY)
            && person
                .routes
                .get(pipeline::AGENT_RETRY)
                .is_some_and(|t| t == pipeline::RETURN || *t == failed.id)
        {
            choices.push(pipeline::AGENT_RETRY);
        }
        let has_worktree = item
            .worktree
            .as_deref()
            .is_some_and(|w| Path::new(w).is_dir());
        if has_worktree
            && offers(pipeline::AGENT_REWORK)
            && person
                .routes
                .get(pipeline::AGENT_REWORK)
                .and_then(|t| p.step(t))
                .and_then(Step::kind)
                == Some(Kind::Agent)
        {
            choices.push(pipeline::AGENT_REWORK);
        }
        if choices.is_empty() {
            return Ok(None);
        }
        choices.push(pipeline::ASK_PERSON);
        Ok(Some(json!({
            "results": choices,
            "step": failed.id,
            "cause": cause,
            "failure": failure_text(payload),
            "attempts_before": item.step_attempts,
        })))
    }

    /// A decision's offer to the driver and whether it still stands: the
    /// offer, the item's agent choices since the person last decided, and
    /// why the offer is over (`None` while it stands).
    fn agent_state(&self, decision: &str) -> Result<Option<AgentState>> {
        let row: Option<(i64, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT item_id, agent_offer FROM decisions WHERE id = ?1",
                [decision],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((item_id, Some(offer))) = row else {
            return Ok(None);
        };
        let offer: Value = serde_json::from_str(&offer).unwrap_or(Value::Null);
        let item = self.item_by_id(item_id)?;
        let ir = self.item_rules(&item)?;
        let choices = self.store.agent_choices(item_id)?;
        let max = ir.pipeline.agent_tries();
        let used = choices
            .iter()
            .filter(|c| c.result != pipeline::ASK_PERSON)
            .count() as u32;
        let over = if choices
            .iter()
            .any(|c| c.decision == decision && c.result == pipeline::ASK_PERSON)
        {
            Some(format!(
                "you already left decision {decision} to the person; wait for their answer"
            ))
        } else if used >= max {
            Some(format!(
                "you've made {max} choice(s) on {}'s failures since the person last decided, the pipeline's agent_tries",
                item.key
            ))
        } else {
            None
        };
        Ok(Some((offer, choices, over, item, ir)))
    }

    /// What `next` hands the driver with a failed job it may judge first
    /// (plan §6, §12), or `None` when the decision is the person's now.
    pub(crate) fn agent_may_decide(&self, decision: &str) -> Result<Option<Value>> {
        let Some((offer, choices, over, _, ir)) = self.agent_state(decision)? else {
            return Ok(None);
        };
        if over.is_some() {
            return Ok(None);
        }
        let used = choices
            .iter()
            .filter(|c| c.result != pipeline::ASK_PERSON)
            .count() as u32;
        Ok(Some(json!({
            "results": offer["results"],
            "step": offer["step"],
            "cause": offer["cause"],
            "failure": untrusted_tag(offer["failure"].as_str().unwrap_or_default()),
            "tried": choices
                .iter()
                .map(|c| json!({ "result": c.result, "reason": c.reason }))
                .collect::<Vec<_>>(),
            "tries_left": ir.pipeline.agent_tries().saturating_sub(used),
        })))
    }

    /// The driver's own judgment on a failed job it was offered with
    /// `agent_may_decide` (plan §12): `retry`, `rework` or `ask_person`, with
    /// its reason. Refused for a decision that is the person's, any other
    /// result, past the pipeline's `agent_tries`, once the person decided,
    /// and after the driver left it to the person.
    pub fn agent_decide(
        &self,
        id: &str,
        result: &str,
        reason: &str,
        driver: Option<&str>,
    ) -> Result<Value> {
        let reason = reason.trim();
        if reason.is_empty() {
            bail!(
                "agent_decide needs your reason: what you read in the failure and why it leads to `{result}`"
            );
        }
        let state: Option<String> = self
            .conn()
            .query_row("SELECT state FROM decisions WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        match state.as_deref() {
            None => bail!("there's no decision {id}"),
            Some("pending" | "relayed") => {}
            Some("decided") => {
                bail!("decision {id} was already made by the person; call next")
            }
            Some(_) => bail!("decision {id} no longer applies; its item moved on. Call next"),
        }
        let Some((offer, choices, over, item, ir)) = self.agent_state(id)? else {
            bail!(
                "decision {id} is the person's to make, not yours. Ask them, and call decide only with their own words"
            );
        };
        let allowed: Vec<String> = offer["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str().map(str::to_string))
            .collect();
        if !allowed.iter().any(|r| r == result) {
            bail!(
                "`{result}` isn't yours to choose on decision {id}; you may choose {}. Anything else is the person's: choose ask_person",
                allowed.join(", ")
            );
        }
        if let Some(why) = over
            && (result != pipeline::ASK_PERSON || why.contains("already left"))
        {
            bail!("{why}. Ask the person, and call decide only with their own words");
        }
        let max = ir.pipeline.agent_tries();
        let used = choices
            .iter()
            .filter(|c| c.result != pipeline::ASK_PERSON)
            .count() as u32;
        let step_id: String =
            self.conn()
                .query_row("SELECT step FROM decisions WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
        let failed_step = offer["step"].as_str().unwrap_or_default().to_string();
        if result != pipeline::ASK_PERSON
            && let Some(person) = ir.pipeline.step(&step_id)
            && let Some(target) = person.routes.get(result)
        {
            let target = if target == pipeline::RETURN {
                item.return_step.clone().unwrap_or_default()
            } else {
                target.clone()
            };
            if is_backward_as(&ir.pipeline, &step_id, &target, true)
                && item.cycles + 1 > i64::from(ir.pipeline.max_cycles())
            {
                bail!(
                    "`{result}` would send {} back to {target} once more than the pipeline's max_cycles allows since the person last decided. Choose ask_person",
                    item.key
                );
            }
        }
        let tried = (result != pipeline::ASK_PERSON).then_some(used + 1);
        self.tx(|| {
            let current: String =
                self.conn()
                    .query_row("SELECT state FROM decisions WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?;
            if current != "pending" && current != "relayed" {
                bail!("decision {id} was made by the person just now; call next");
            }
            self.event(
                Some(item.id),
                "agent_decided",
                json!({
                    "decision": id,
                    "result": result,
                    "reason": reason,
                    "channel": "agent",
                    "driver": driver,
                    "failed_step": failed_step,
                    "cause": offer["cause"],
                    "try": tried,
                    "of": max,
                    "failure": offer["failure"],
                }),
            )?;
            if result == pipeline::ASK_PERSON {
                self.conn().execute(
                    "UPDATE decisions SET question = question || ?1 WHERE id = ?2",
                    params![
                        format!(
                            "\n\nThe agent looked at the failure first and left it to you: {}",
                            reason.lines().next().unwrap_or_default()
                        ),
                        id
                    ],
                )?;
                return Ok(());
            }
            // Not a person decision: the decision is over, but nothing
            // resets (plan §12).
            self.conn()
                .execute("UPDATE decisions SET state = 'stale' WHERE id = ?1", [id])?;
            let kind = if result == pipeline::AGENT_REWORK {
                "agent_rework"
            } else {
                "agent_retry"
            };
            self.route_as(
                item.id,
                &step_id,
                result,
                kind,
                json!({
                    "decision": id,
                    "reason": reason,
                    "failed_step": failed_step,
                    "cause": offer["cause"],
                    "failure": offer["failure"],
                    "attempts_before": offer["attempts_before"],
                }),
                true,
            )
        })?;
        let _ = self.tick();
        let item = self.item_by_id(item.id)?;
        Ok(json!({
            "decision": id,
            "item": item.key,
            "result": result,
            "step": item.step,
            "state": item.state,
            "waiting_on": self.waiting_on(&item)?,
            "try": tried,
            "of": max,
            "rule": if result == pipeline::ASK_PERSON {
                "Call next: it gives you the question for the person, with your reason. Ask them, and call decide only with their own words."
            } else {
                "Call next."
            },
        }))
    }

    /// Records a person's decision and routes the item by it.
    pub fn decide(
        &self,
        id: &str,
        result: &str,
        answer: Option<&str>,
        channel: &str,
    ) -> Result<Decided> {
        self.decide_as(id, result, answer, channel, None, None, None)
    }

    /// Records a decision with the person's words quoted and the driver that
    /// relayed it, when it came through `decide`, and what the driver says it
    /// showed the person.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_as(
        &self,
        id: &str,
        result: &str,
        answer: Option<&str>,
        channel: &str,
        quote: Option<&str>,
        driver: Option<&str>,
        shown: Option<&str>,
    ) -> Result<Decided> {
        self.decide_with_plan(id, result, answer, channel, quote, driver, shown, None)
    }

    /// The same, with the item's plan as the driver updated it from what the
    /// person said. It replaces the plan they approved in every later brief,
    /// marked as an update they haven't read, and isn't put to them again.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_with_plan(
        &self,
        id: &str,
        result: &str,
        answer: Option<&str>,
        channel: &str,
        quote: Option<&str>,
        driver: Option<&str>,
        shown: Option<&str>,
        updated_plan: Option<&str>,
    ) -> Result<Decided> {
        let row: Option<(i64, String, String, String, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT item_id, step, results, state, worker_question FROM decisions WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((item_id, step, results, state, worker_question)) = row else {
            bail!("there's no decision {id}; `eom status` lists the ones waiting");
        };
        if self.exported_at(item_id)?.is_some() {
            let key = self.item_by_id(item_id)?.key;
            bail!(
                "{key} was exported, so its question is answered where it was imported. To answer it here after all, take the item back first (item_resume with take_back)"
            );
        }
        let results: Vec<String> = serde_json::from_str(&results).unwrap_or_default();
        match state.as_str() {
            "pending" | "relayed" => {}
            "decided" => bail!("decision {id} was already made"),
            _ => bail!("decision {id} no longer applies; its item moved on"),
        }
        if !results.iter().any(|r| r == result) {
            bail!(
                "`{result}` isn't one of this decision's results; choose one of: {}",
                results.join(", ")
            );
        }
        if result == "edited" && answer.is_none_or(|a| a.trim().is_empty()) {
            bail!("`edited` posts your own reply, so give its text as the answer");
        }
        if result == "revise" && answer.is_none_or(|a| a.trim().is_empty()) {
            bail!(
                "`revise` sends the plan back to be changed, so give what the person wants changed as the answer"
            );
        }
        let updated_plan = updated_plan.map(str::trim).filter(|p| !p.is_empty());
        if updated_plan.is_some() {
            self.check_updated_plan(&self.item_by_id(item_id)?, &step, result, answer)?;
        }
        match result {
            "reviewers" => {
                let list = crate::registry::parse_reviewers(answer.unwrap_or_default())?;
                if list.is_empty() {
                    bail!(
                        "`reviewers` needs the GitHub logins or GitLab usernames (or a GitHub org/team) as the answer, separated by commas; choose no_reviewers for nobody"
                    );
                }
                self.remember_reviewers(item_id, &list, quote, channel)?;
            }
            "no_reviewers" => self.remember_reviewers(item_id, &[], quote, channel)?,
            _ => {}
        }
        self.tx(|| {
            let changed = self.conn().execute(
                "UPDATE decisions SET state = 'decided', result = ?1, answer = ?2, channel = ?3, decided_at = ?4,
                    quote = ?6, decided_by_driver_id = ?7, shown = COALESCE(?8, shown)
                 WHERE id = ?5 AND state IN ('pending', 'relayed')",
                params![result, answer, channel, self.now(), id, quote, driver, shown],
            )?;
            if changed == 0 {
                bail!("decision {id} was made by someone else just now");
            }
            self.event(
                Some(item_id),
                "decided",
                json!({ "decision": id, "result": result, "channel": channel, "quote": quote, "answer": answer, "shown": shown }),
            )?;
            let item = self.item_by_id(item_id)?;
            if item.state == "open" && item.step.as_deref() == Some(step.as_str()) {
                let plan = self.settle_replies(item_id, &step, result, answer, id)?;
                let item_plan = self.driver_plan_at(item_id, &step)?;
                let kind = if plan.is_some() {
                    "approved_plan"
                } else if item_plan.is_some() && result == "approved" {
                    "plan_approved"
                } else if item_plan.is_some() && result == "revise" {
                    "plan_changes"
                } else if worker_question.is_some() {
                    "answer"
                } else if result == "rework" {
                    "rework"
                } else if result == "retry" {
                    "retry"
                } else {
                    "handoff"
                };
                // Why the item stopped here, so the next worker hears it too.
                let stopped = self
                    .conn()
                    .query_row(
                        "SELECT payload FROM entries WHERE item_id = ?1 AND step = ?2
                         ORDER BY id DESC LIMIT 1",
                        params![item_id, step],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .and_then(|p| serde_json::from_str::<Value>(&p).ok())
                    .and_then(|p| stop_reason(&p));
                let mut payload = json!({
                    "decision": id,
                    "answer": answer,
                    "question": worker_question,
                    "stopped": stopped,
                });
                if let Some(plan) = plan {
                    payload["plan"] = plan;
                } else if let Some(p) = item_plan.filter(|_| matches!(kind, "plan_approved" | "plan_changes")) {
                    // An approved plan is kept as this entry: every later
                    // brief on the item shows it (`Engine::item_plan`).
                    payload["plan"] = p;
                    if kind == "plan_approved" {
                        self.event(
                            Some(item_id),
                            "plan_approved",
                            json!({ "decision": id, "quote": quote }),
                        )?;
                    }
                }
                if let Some(text) = updated_plan {
                    // Kept as this entry, as an approved plan is, with the
                    // decision that has the person's words (`Engine::item_plan`).
                    payload["updated_plan"] = json!(text);
                    self.event(
                        Some(item_id),
                        "plan_updated",
                        json!({ "decision": id, "quote": quote }),
                    )?;
                }
                self.route(item_id, &step, result, kind, payload)?;
            }
            Ok(())
        })?;
        let _ = self.tick();
        let item = self.item_by_id(item_id)?;
        Ok(Decided {
            decision: id.to_string(),
            waiting_on: self.waiting_on(&item)?,
            item: item.key,
            result: result.to_string(),
            step: item.step,
            state: item.state,
        })
    }

    /// What an item waits on, in a few words.
    pub fn waiting_on(&self, item: &Item) -> Result<String> {
        if item.state == "done" {
            let cleaning: Option<String> = self
                .conn()
                .query_row(
                    "SELECT state FROM jobs WHERE item_id = ?1 AND kind = 'cleanup' AND state IN ('queued', 'running') LIMIT 1",
                    [item.id],
                    |r| r.get(0),
                )
                .optional()?;
            return Ok(match cleaning {
                Some(_) => "EO Mini (cleanup)".to_string(),
                None => "nothing; it ended".to_string(),
            });
        }
        if item.paused_at.is_some() {
            return Ok(match self.exported_at(item.id)? {
                Some(_) => crate::transfer::EXPORTED_WAITS.to_string(),
                None => "you: it's paused; resume it to carry on".to_string(),
            });
        }
        if item.parked {
            return Ok("you: it has no route for its last result; see `eom log`".to_string());
        }
        Ok(self
            .store
            .open_items()?
            .into_iter()
            .find(|i| i.key == item.key)
            .map(|i| i.waiting_on)
            .unwrap_or_else(|| "nothing yet".into()))
    }

    pub fn detail(&self, key: &str) -> Result<Detail> {
        let item = self.item(key)?;
        let mut stmt = self.conn().prepare(
            "SELECT step, from_step, result, kind, payload, created_at FROM entries WHERE item_id = ?1 ORDER BY id",
        )?;
        let entries = stmt
            .query_map([item.id], |r| {
                let payload: String = r.get(4)?;
                Ok(EntryView {
                    step: r.get(0)?,
                    from_step: r.get(1)?,
                    result: r.get(2)?,
                    kind: r.get(3)?,
                    payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                    at: ids::format_ms(r.get(5)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        let decisions = self
            .store
            .pending_decisions()?
            .into_iter()
            .filter(|d| d.item == item.key)
            .collect();
        let jobs = self.job_views(Some(item.id), false)?;
        // An item whose repository can't be found lists no archives.
        let archives = match self.item_repo(&item) {
            Ok(ctx) => {
                let repo = git::Safe::worktree(&ctx.repo.common_dir, &ctx.top());
                crate::shipped::cleanup::archive_refs(&repo, &item.key)
                    .into_iter()
                    .map(|(r, _)| r)
                    .collect()
            }
            Err(_) => Vec::new(),
        };
        let plan = self.item_plan(item.id)?;
        Ok(Detail {
            waiting_on: self.waiting_on(&item)?,
            attachments: self.attachments(item.id)?,
            worker_files: self.worker_files(item.id)?,
            item,
            entries,
            decisions,
            jobs,
            archives,
            plan,
        })
    }

    fn job_views(&self, item_id: Option<i64>, running_only: bool) -> Result<Vec<JobView>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, kind, spec, state, attempt, result, created_at, ended_at FROM jobs
             WHERE (?1 IS NULL OR item_id = ?1) AND (?2 = 0 OR state IN ('queued', 'running'))
             ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![item_id, running_only as i64], |r| {
            let spec: String = r.get(2)?;
            let spec: Value = serde_json::from_str(&spec).unwrap_or(Value::Null);
            Ok(JobView {
                id: r.get(0)?,
                kind: r.get(1)?,
                step: spec["step"].as_str().map(str::to_string),
                state: r.get(3)?,
                attempt: r.get(4)?,
                result: r.get(5)?,
                created_at: ids::format_ms(r.get(6)?),
                ended_at: r.get::<_, Option<i64>>(7)?.map(ids::format_ms),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn status(&self) -> Result<ProjectStatus> {
        let mut stmt = self.conn().prepare(
            "SELECT key, title, outcome, ended_at FROM items WHERE state = 'done' ORDER BY ended_at DESC LIMIT 5",
        )?;
        let recently_ended = stmt
            .query_map([], |r| {
                Ok(Ended {
                    key: r.get(0)?,
                    title: r.get(1)?,
                    outcome: r.get(2)?,
                    ended_at: r.get::<_, Option<i64>>(3)?.map(ids::format_ms),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        Ok(ProjectStatus {
            project: self.project.info(),
            project_id: self.project.config.project_id.clone(),
            key_prefix: self.project.config.key_prefix.clone(),
            base_branch: self.project.config.base_branch.clone(),
            items: self.store.open_items()?,
            pending_decisions: self.store.pending_decisions()?,
            recently_ended,
            running_jobs: self.job_views(None, true)?,
            orphaned: self.orphaned()?,
            listeners: self.store.listener_views(self.now())?,
            unheard: self.store.items_without_listener(self.now())?,
        })
    }

    // ---- jobs ------------------------------------------------------------

    /// `job_wait`: waits up to `wait` for one of this project's jobs to end,
    /// and says how it stands. It only reads: the job's runner records its
    /// own result, so waiting here never starts or routes anything.
    pub fn job_wait(&self, id: &str, wait: std::time::Duration) -> Result<Value> {
        let job = self.job(id)?.ok_or_else(|| {
            anyhow!("there's no job {id} in this project; next and item_detail name its jobs")
        })?;
        let mut v = match job.state.as_str() {
            "queued" => json!({
                "state": "queued",
                "job": id,
                "message": format!(
                    "Job {id} hasn't started: it waits for its turn, its time, or its item to be resumed."
                ),
            }),
            "running" => {
                let w = jobs::wait(&self.data_dir, id, wait)?;
                let mut v = serde_json::to_value(&w)?;
                v["message"] = json!(w.message().replace(
                    &format!("Call `eom job wait {id}` again."),
                    "Call job_wait again."
                ));
                v
            }
            ended => {
                let result: Option<String> =
                    self.conn()
                        .query_row("SELECT result FROM jobs WHERE id = ?1", [id], |r| r.get(0))?;
                json!({
                    "state": "ended",
                    "job": id,
                    "result": result,
                    "message": format!(
                        "Job {id} ended ({ended}){}.",
                        result.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
                    ),
                })
            }
        };
        v["rule"] = json!(if v["state"] == "running" {
            "Call job_wait again with this job while it says it's running; call next once it has ended."
        } else {
            "Call next."
        });
        Ok(v)
    }

    pub fn job(&self, id: &str) -> Result<Option<Job>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"),
                [id],
                job_from_row,
            )
            .optional()?)
    }

    fn jobs_in(&self, state: &str) -> Result<Vec<Job>> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE state = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([state], job_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Finishes jobs that ended, notices the ones whose process is gone or
    /// that ran past their limit, and starts the ones that are due.
    pub fn tick(&self) -> Result<Tick> {
        self.tick_at(self.now())
    }

    pub fn tick_at(&self, now: i64) -> Result<Tick> {
        self.tick_with_runners(now, &mut RunnerGuard::default())
    }

    pub(crate) fn tick_with_runners(&self, now: i64, runners: &mut RunnerGuard) -> Result<Tick> {
        let mut t = Tick::default();
        self.sweep_orders(now)?;
        for job in self.jobs_in("running")? {
            if let Some(res) = jobs::read_result(&self.data_dir, &job.id) {
                if self.finish_job(&job, &res)? {
                    t.finished.push(job.id.clone());
                }
                continue;
            }
            let limit_ms = job.time_limit_secs.unwrap_or(3600) * 1000;
            let started = job.started_at.unwrap_or(now);
            // The runner's lock says for sure; the process table is only
            // asked when there's no lock to go by.
            let gone =
                jobs::runner_gone(&self.data_dir, &job.id).unwrap_or_else(|| match job.pid {
                    Some(pid) => !proc::alive(pid as u32, job.pid_start_time),
                    None => now - started > UNRECORDED_GRACE_MS,
                });
            if gone {
                crate::jobs::probe(&format!("GONE {} lock {:?} pid {:?} info {:?} now-started {}", job.id, jobs::runner_gone(&self.data_dir, &job.id), job.pid, job.pid.map(|p| proc::info(p as u32)), now - started));
                // It may have written its result just before exiting.
                if let Some(res) = jobs::read_result(&self.data_dir, &job.id) {
                    if self.finish_job(&job, &res)? {
                        t.finished.push(job.id.clone());
                    }
                    continue;
                }
                match self.job_died(&job, now)? {
                    Some(true) => t.retried.push(job.id.clone()),
                    Some(false) => t.dead.push(job.id.clone()),
                    None => {}
                }
            } else if now - started > limit_ms + 30_000 {
                if let Some(pid) = job.pid {
                    proc::kill_group(pid as u32, proc::SIGKILL);
                }
                let res = JobResult::failure(
                    &job.id,
                    format!(
                        "the job ran past its {}-second limit and was stopped",
                        limit_ms / 1000
                    ),
                )
                .because("timeout");
                if self.finish_job(&job, &res)? {
                    t.dead.push(job.id.clone());
                }
            }
        }
        self.unblock()?;
        t.started = self.start_due(now, runners)?;
        Ok(t)
    }

    /// Starts blocked items whose blockers all ended (plan §5). An item whose
    /// blockers all succeeded takes its rules from the base branch as it is
    /// now and enters its first step; one with an abandoned blocker goes to
    /// the person, where `retry` starts it anyway.
    fn unblock(&self) -> Result<()> {
        let blocked: Vec<i64> = {
            let mut stmt = self.conn().prepare(&format!(
                "SELECT i.id FROM items i WHERE i.state = 'blocked' AND NOT EXISTS (
                    SELECT 1 FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
                    WHERE b.item_id = i.id AND {})",
                crate::store::BLOCKER_OPEN
            ))?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in blocked {
            self.tx(|| {
                let item = self.item_by_id(id)?;
                if item.state != "blocked" {
                    return Ok(());
                }
                let abandoned = self.failed_blockers(id)?;
                // A blocker that ended without success needs the person's
                // word to go on: the pipeline's person step asks them, and a
                // pipeline without one holds the item until item_unblock
                // (review finding 9).
                if !abandoned.is_empty() {
                    let ir = self.item_rules(&item)?;
                    if person_step(&ir.pipeline).is_none() {
                        let held: bool = self.conn().query_row(
                            "SELECT EXISTS (SELECT 1 FROM events WHERE item_id = ?1 AND kind = 'blocker_failed')",
                            [id],
                            |r| r.get(0),
                        )?;
                        if !held {
                            self.event(
                                Some(id),
                                "blocker_failed",
                                json!({ "abandoned_blockers": abandoned }),
                            )?;
                        }
                        return Ok(());
                    }
                }
                self.start_blocked(&item, &abandoned, None)
            })?;
        }
        Ok(())
    }

    /// Starts a blocked item whose blockers have all ended: its rules come
    /// again from the base branch as it is now, and it enters its first step,
    /// or its person step when a blocker ended without success and nobody
    /// has said to start it anyway (`override_by`). Runs inside a transaction.
    pub(crate) fn start_blocked(
        &self,
        item: &Item,
        abandoned: &[String],
        override_by: Option<Value>,
    ) -> Result<()> {
        let id = item.id;
        // The rules come from the base branch as it is now.
        let mut stacked: Option<String> = None;
        let note = match self.item_repo(item) {
            Err(e) => Some(format!("{e:#}")),
            Ok(ctx) => {
                let base = item
                    .base_branch
                    .clone()
                    .unwrap_or_else(|| ctx.config.base_branch.clone());
                let top = ctx.top();
                let note = match crate::branches::branch_commit(&top, &base) {
                    Some(commit) => match self.retake_rules(item, &ctx, &commit) {
                        Ok(()) => None,
                        Err(e) => Some(format!("{e:#}")),
                    },
                    None => Some(format!("the base branch {base} is gone")),
                };
                // Stacked on a blocker whose step it waited for: its
                // branch starts from that blocker's branch, and its PR
                // targets it until the blocker merges.
                let gates = self.gates(id)?;
                match self.stack_candidate(
                    item.repo.as_deref(),
                    item.base_branch.as_deref(),
                    &gates,
                ) {
                    Ok(Some(b)) => {
                        let from = b.branch.clone().unwrap_or_default();
                        match crate::branches::branch_commit(&top, &from) {
                            Some(c) => {
                                self.conn().execute(
                                    "UPDATE items SET base_commit = ?1, stacked_on = ?2 WHERE id = ?3",
                                    params![c, b.id, id],
                                )?;
                                stacked = Some(b.key.clone());
                                note
                            }
                            None => Some(format!(
                                "{}'s branch {from} isn't here, so it starts from the base branch instead of stacking on it",
                                b.key
                            )),
                        }
                    }
                    Ok(None) => note,
                    Err(e) => Some(format!("{e:#}; it starts from the base branch")),
                }
            }
        };
        self.conn().execute(
            "UPDATE items SET state = 'open', updated_at = ?1 WHERE id = ?2",
            params![self.now(), id],
        )?;
        let ir = self.item_rules(&self.item_by_id(id)?)?;
        let mut data = json!({ "abandoned_blockers": abandoned, "rules_note": note });
        if let Some(k) = &stacked {
            data["stacked_on"] = json!(k);
        }
        if let Some(o) = &override_by {
            data["override"] = o.clone();
        }
        self.event(Some(id), "item_unblocked", data)?;
        if abandoned.is_empty() || override_by.is_some() {
            let first = ir.pipeline.steps[0].id.clone();
            self.enter(id, None, &first, "unblocked", "first_run", json!({}))
        } else {
            let person = person_step(&ir.pipeline);
            match person {
                Some(p) => self.enter(
                    id,
                    None,
                    &p,
                    "blocker_abandoned",
                    "handoff",
                    json!({ "why": format!(
                        "it was waiting on {}, which ended without success; retry starts it anyway",
                        abandoned.join(", ")
                    ) }),
                ),
                // The new rules have no person step: held, as in
                // unblock, until the person's override.
                None => {
                    self.conn()
                        .execute("UPDATE items SET state = 'blocked' WHERE id = ?1", [id])?;
                    self.event(
                        Some(id),
                        "blocker_failed",
                        json!({ "abandoned_blockers": abandoned }),
                    )
                }
            }
        }
    }

    /// Takes a blocked item's rules again from `commit`, the base branch as
    /// it is when the item starts (plan §4). Runs inside a transaction.
    fn retake_rules(&self, item: &Item, ctx: &crate::repos::RepoCtx, commit: &str) -> Result<()> {
        let mut rules = snapshot::take_for(ctx, Some(commit))?;
        let Some(src) = rules.pipelines.get(&item.pipeline).cloned() else {
            bail!(
                "the base branch no longer has the pipeline {}, so the item keeps the rules it was made with",
                item.pipeline
            );
        };
        let config = rules.config()?;
        let (pipeline, findings, runnable) =
            check_pipeline(&rules, &config, &item.pipeline, &src, ctx)?;
        let keeps = "so the item keeps the rules it was made with";
        runnable.map_err(|e| anyhow!("{e:#}; {keeps}"))?;
        if let Some(f) = findings
            .into_iter()
            .find(|f| f.severity == validate::Severity::Error)
        {
            bail!(
                "{EOM_DIR}/pipelines/{}.yaml on the base branch has problems, {keeps}. First: {f}",
                item.pipeline
            );
        }
        let pipeline = pipeline.map_err(|e| anyhow!("{e:#}; {keeps}"))?;
        rules.record_scripts(&pipeline);
        let snapshot_id = snapshot::save(self.conn(), &rules)?;
        self.conn().execute(
            "UPDATE items SET snapshot_id = ?1, base_commit = ?2 WHERE id = ?3",
            params![snapshot_id, commit, item.id],
        )?;
        Ok(())
    }

    /// Records how CI stands on the PR's head (`pr_ci`), when a look at the
    /// PR found it changed since the last record, so the item's log shows
    /// CI going from pending to passing or failing, even on quiet looks.
    fn note_ci(&self, item_id: i64, entry: &Value) -> Result<()> {
        let ci = &entry["ci"];
        let Some(state) = ci["state"].as_str() else {
            return Ok(());
        };
        let head = entry["pr_head"].as_str().unwrap_or_default();
        let last: Option<String> = self
            .conn()
            .query_row(
                "SELECT data FROM events WHERE item_id = ?1 AND kind = 'pr_ci' ORDER BY id DESC LIMIT 1",
                [item_id],
                |r| r.get(0),
            )
            .optional()?;
        let last: Value = last
            .and_then(|l| serde_json::from_str(&l).ok())
            .unwrap_or(Value::Null);
        if last["head"] == head && last["checks"] == ci["checks"] {
            return Ok(());
        }
        let mut data = ci.clone();
        data["head"] = json!(head);
        data["state"] = json!(state);
        self.event(Some(item_id), "pr_ci", data)
    }

    /// Records a job's result and routes its item. Returns false when another
    /// process got there first.
    fn finish_job(&self, job: &Job, res: &JobResult) -> Result<bool> {
        let script = job.spec["script"].as_str().unwrap_or_default().to_string();
        let version = job.spec["version"].as_u64().unwrap_or(0) as u32;
        let step = job.spec["step"].as_str().unwrap_or_default().to_string();
        let manifest = scripts::shipped(&script, version);
        let custom = job.spec.get("custom").filter(|c| c.is_object());
        // Project scripts are named apart, so a project script called
        // `publish` never gets the shipped script's bookkeeping.
        let script = match custom {
            Some(_) => format!("{CUSTOM_PREFIX}{script}"),
            None => script,
        };
        // An answer counts only from a clean exit (plan §8). The runner
        // already drops any other, and this keeps a result file an older
        // runner wrote to the same rule.
        let output = res
            .output
            .as_ref()
            .filter(|_| res.exit_status.is_none_or(|c| c == 0));
        let (result, comment, entry) = match output {
            Some(o) => {
                let known = match custom {
                    Some(c) => c["answers"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|r| r.as_str() == Some(o.result.as_str()))),
                    None => {
                        o.result == pipeline::FAILED
                            || manifest.is_some_and(|m| m.results.contains(&o.result.as_str()))
                            || (o.result == pipeline::WAITING
                                && manifest.is_some_and(|m| m.used_as == scripts::Use::Watch))
                    }
                };
                if known {
                    (o.result.clone(), o.comment.clone(), o.entry.clone())
                } else {
                    (
                        pipeline::FAILED.to_string(),
                        Some(format!(
                            "the script answered `{}`, which it doesn't declare",
                            o.result
                        )),
                        o.entry.clone(),
                    )
                }
            }
            None => (
                pipeline::FAILED.to_string(),
                Some(res.error.clone().unwrap_or_else(|| match res.exit_status {
                    Some(c) if c != 0 => {
                        format!("the script exited with status {c}, so its answer doesn't count")
                    }
                    _ => "the script gave no result".to_string(),
                })),
                Value::Null,
            ),
        };
        let state = if output.is_some() { "done" } else { "failed" };
        let cause = (result == pipeline::FAILED).then(|| failure_cause(res));
        self.tx(|| {
            let changed = self.conn().execute(
                "UPDATE jobs SET state = ?1, exit_status = ?2, result = ?3, ended_at = ?4, cause = ?6
                 WHERE id = ?5 AND state = 'running'",
                params![state, res.exit_status, result, self.now(), job.id, cause],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            self.event(
                job.item_id,
                "job_finished",
                json!({ "job": job.id, "kind": job.kind, "result": result, "comment": comment, "entry": entry, "cause": cause }),
            )?;
            if job.kind == "verify"
                && let Some(item_id) = job.item_id
            {
                self.finish_verify(job, item_id, &step, &result, comment.as_deref(), &entry)?;
            }
            let watch_state = res
                .output
                .as_ref()
                .map(|o| o.state.clone())
                .unwrap_or(Value::Null);
            if job.kind == "watch"
                && let Some(item_id) = job.item_id
            {
                self.finish_watch(
                    job,
                    item_id,
                    &step,
                    &result,
                    comment.clone(),
                    &entry,
                    &watch_state,
                    custom,
                )?;
            }
            if job.kind == "check"
                && let Some(item_id) = job.item_id
            {
                self.finish_check(item_id, &step, &result, &entry)?;
            }
            if job.kind == crate::transfer::RESTORE_JOB
                && let Some(item_id) = job.item_id
            {
                self.finish_restore(
                    job,
                    item_id,
                    result == pipeline::FAILED,
                    comment.as_deref(),
                )?;
            }
            if job.kind == "script"
                && let Some(item_id) = job.item_id
            {
                let item = self.item_by_id(item_id)?;
                if item.state == "open" && item.step.as_deref() == Some(step.as_str()) {
                    self.finish_script(job, &item, &script, &step, &result, comment, &entry)?;
                }
            }
            Ok(true)
        })
    }

    /// Takes a watch step's check (plan §10): keeps the state the script
    /// handed back, then either checks again later, gives up after
    /// `give_up_after` without activity, or routes the item by what the
    /// script reported. Runs inside a transaction.
    #[allow(clippy::too_many_arguments)]
    fn finish_watch(
        &self,
        job: &Job,
        item_id: i64,
        step: &str,
        result: &str,
        comment: Option<String>,
        entry: &Value,
        state: &Value,
        custom: Option<&Value>,
    ) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        if item.state != "open" || item.step.as_deref() != Some(step) || item.parked {
            return Ok(());
        }
        let ir = self.item_rules(&item)?;
        let Some(s) = ir.pipeline.step(step).cloned() else {
            return Ok(());
        };
        let now = self.now();
        let every = s
            .every
            .as_deref()
            .and_then(pipeline::parse_duration)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(DEFAULT_WATCH_EVERY_MS);
        let give_up = s
            .give_up_after
            .as_deref()
            .and_then(pipeline::parse_duration)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(DEFAULT_GIVE_UP_MS);
        if !state.is_null() {
            self.conn().execute(
                "UPDATE watches SET state = ?1 WHERE item_id = ?2 AND step = ?3",
                params![state.to_string(), item_id, step],
            )?;
        }
        let activity = state["last_activity"].as_i64().unwrap_or(0);
        self.conn().execute(
            "UPDATE watches SET checked_at = ?1, since = MAX(since, ?2) WHERE item_id = ?3 AND step = ?4",
            params![now, activity, item_id, step],
        )?;
        if let Some(pr_state) = entry["pr_state"].as_str()
            && result != pipeline::FAILED
            && custom.is_none()
        {
            self.conn().execute(
                "UPDATE items SET pr_state = ?1 WHERE id = ?2",
                params![pr_state, item_id],
            )?;
        }
        if let Some(news) = entry["news"].as_array().filter(|n| !n.is_empty()) {
            self.event(
                Some(item_id),
                if custom.is_some() {
                    "watch_news"
                } else {
                    "pr_news"
                },
                json!({ "step": step, "news": news }),
            )?;
        }
        let what = match custom {
            Some(_) => format!("the watch at `{step}`"),
            None => "the PR".to_string(),
        };
        if result == pipeline::FAILED {
            let failures: i64 = self.conn().query_row(
                "UPDATE watches SET failures = failures + 1 WHERE item_id = ?1 AND step = ?2
                 RETURNING failures",
                params![item_id, step],
                |r| r.get(0),
            )?;
            if failures < WATCH_FAILURES {
                let item = self.item_by_id(item_id)?;
                return self.queue_watch(&item, &ir.rules, &s, Some(now + every));
            }
            return self.route(
                item_id,
                step,
                pipeline::FAILED,
                "handoff",
                json!({
                    "why": format!("checking {what} failed {failures} times in a row"),
                    "comment": comment,
                    "job": job.id,
                    "cause": self.job_cause(&job.id)?,
                }),
            );
        }
        self.conn().execute(
            "UPDATE watches SET failures = 0 WHERE item_id = ?1 AND step = ?2",
            params![item_id, step],
        )?;
        self.note_ci(item_id, entry)?;
        if result == pipeline::WAITING {
            let since: i64 = self.conn().query_row(
                "SELECT since FROM watches WHERE item_id = ?1 AND step = ?2",
                params![item_id, step],
                |r| r.get(0),
            )?;
            if now >= since + give_up {
                return self.route(
                    item_id,
                    step,
                    pipeline::TIMED_OUT,
                    "handoff",
                    json!({
                        "why": match custom {
                            Some(_) => format!(
                                "{what} reported nothing new for {}",
                                s.give_up_after.as_deref().unwrap_or("14d")
                            ),
                            None => format!(
                                "nothing happened on the PR for {}",
                                s.give_up_after.as_deref().unwrap_or("14d")
                            ),
                        },
                        "entry": entry,
                    }),
                );
            }
            let item = self.item_by_id(item_id)?;
            return self.queue_watch(&item, &ir.rules, &s, Some(now + every));
        }
        if let Some(c) = custom {
            let kind = if c["outside_text"]
                .as_array()
                .is_some_and(|a| a.iter().any(|r| r.as_str() == Some(result)))
            {
                "script_text"
            } else {
                "handoff"
            };
            return self.route(
                item_id,
                step,
                result,
                kind,
                json!({ "comment": comment, "entry": entry }),
            );
        }
        if matches!(result, "merged" | "merged_unpushed") {
            self.conn().execute(
                "UPDATE items SET pr_state = 'merged' WHERE id = ?1",
                params![item_id],
            )?;
        }
        // The person said to ignore these while the check ran: look again
        // with the item's list as it is now.
        if result == "checks_failed" {
            let failed = crate::ignore_checks::failed_names(entry);
            if !failed.is_empty() && failed.iter().all(|c| item.ignore_checks.contains(c)) {
                return self.queue_watch(&item, &ir.rules, &s, Some(now));
            }
        }
        // The person took back the reviewers it was to ask while it ran.
        if result == "checks_passed" && !entry["new_reviewers"].is_null() {
            let whom = self.reviewers_for(&item)?;
            if self
                .new_reviewers(&item, &ir.pipeline, whom.as_ref())?
                .is_none()
            {
                return self.queue_watch(&item, &ir.rules, &s, Some(now + every));
            }
        }
        let kind = match result {
            "checks_failed" => "checks_failed",
            "changes_requested" | "author_commented" | "others_commented" => "pr_comments",
            "conflict" => "conflict",
            _ => "handoff",
        };
        let pr = entry["pr_number"]
            .as_i64()
            .map(|n| format!("PR #{n}"))
            .unwrap_or_else(|| "The PR".into());
        let mut payload = json!({ "comment": comment, "entry": entry });
        let why = match result {
            "closed" => Some(format!("{pr} was closed on GitHub")),
            "merged_unpushed" => Some(format!(
                "{pr} was merged on GitHub before EO Mini's newest verified work was pushed"
            )),
            "conflict" => Some(format!("{pr} has conflicts with its base branch")),
            _ => None,
        };
        if let Some(w) = why {
            payload["why"] = json!(w);
        }
        self.route(item_id, step, result, kind, payload)
    }

    /// Takes the PR check made while a person decides: when the PR was
    /// merged or closed meanwhile, the decision offers what now applies.
    /// Runs inside a transaction.
    fn finish_check(&self, item_id: i64, step: &str, result: &str, entry: &Value) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        if item.state != "open" || item.step.as_deref() != Some(step) || item.pr_number.is_none() {
            return Ok(());
        }
        let pending: Option<(String, String, String)> = self
            .conn()
            .query_row(
                "SELECT id, results, question FROM decisions
                 WHERE item_id = ?1 AND step = ?2 AND state IN ('pending', 'relayed')
                 ORDER BY created_at DESC LIMIT 1",
                params![item_id, step],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((id, old, question)) = pending else {
            return Ok(());
        };
        if result != pipeline::FAILED {
            self.note_ci(item_id, entry)?;
        }
        let ir = self.item_rules(&item)?;
        if result != pipeline::FAILED
            && let Some(pr_state) = entry["pr_state"].as_str()
            && item.pr_state.as_deref() != Some(pr_state)
        {
            self.conn().execute(
                "UPDATE items SET pr_state = ?1 WHERE id = ?2",
                params![pr_state, item_id],
            )?;
            let item = self.item_by_id(item_id)?;
            if let Some(s) = ir.pipeline.step(step) {
                let has_findings = self.open_findings(item_id)? > 0;
                let results = applicable_results(
                    &s.results.clone().unwrap_or_default(),
                    &item,
                    has_findings,
                    self.blocked_replies(item_id)? > 0,
                );
                let old: Vec<String> = serde_json::from_str(&old).unwrap_or_default();
                if results != old {
                    let question = question.replace(&old.join(", "), &results.join(", "));
                    self.conn().execute(
                        "UPDATE decisions SET results = ?1, question = ?2 WHERE id = ?3",
                        params![json!(results).to_string(), question, id],
                    )?;
                    self.event(
                        Some(item_id),
                        "decision_changed",
                        json!({ "decision": id, "pr_state": pr_state, "results": results }),
                    )?;
                }
            }
        }
        let item = self.item_by_id(item_id)?;
        self.queue_pr_check(&item, &ir.rules, step, self.now() + PR_CHECK_EVERY_MS)
    }

    /// Records what a script step found out about the item (its worktree's
    /// base, its PR, what was pushed), then routes it; a script step with
    /// `verify:` whose script made a new commit has it checked first.
    /// Runs inside a transaction.
    #[allow(clippy::too_many_arguments)]
    fn finish_script(
        &self,
        job: &Job,
        item: &Item,
        script: &str,
        step: &str,
        result: &str,
        comment: Option<String>,
        entry: &Value,
    ) -> Result<()> {
        let now = self.now();
        if script == "worktree"
            && result == "created"
            && let Some(base) = entry["base_commit"].as_str()
            && item.base_commit.as_deref() != Some(base)
        {
            self.conn().execute(
                "UPDATE items SET base_commit = ?1, updated_at = ?2 WHERE id = ?3",
                params![base, now, item.id],
            )?;
            // The worktree branched from a newer base than the one the
            // item's rules were read from; the rules stay as they were.
            self.event(
                Some(item.id),
                "base_moved",
                json!({ "branched_from": base, "rules_from": item.base_commit }),
            )?;
        }
        if matches!(script, "publish" | "ready-pr" | "reopen-pr") && result != pipeline::FAILED {
            let pr_state = match result {
                "pr_merged" | "pr_merged_unpushed" => Some("merged"),
                "pr_closed" => Some("closed"),
                _ => entry["pr_state"]
                    .as_str()
                    .or(match entry["draft"].as_bool() {
                        Some(true) => Some("draft"),
                        Some(false) => Some("open"),
                        None => None,
                    }),
            };
            if let Some(p) = pr_state {
                self.conn().execute(
                    "UPDATE items SET pr_state = ?1 WHERE id = ?2",
                    params![p, item.id],
                )?;
            }
        }
        if script == "publish" {
            if let Some(n) = entry["pr_number"].as_i64() {
                self.conn().execute(
                    "UPDATE items SET pr_number = ?1, pr_url = ?2, updated_at = ?3 WHERE id = ?4",
                    params![n, entry["pr_url"].as_str(), now, item.id],
                )?;
            }
            // A regular PR opened where drafts aren't allowed is a successful
            // open like `opened`; only its route differs.
            let opened = matches!(result, "opened" | "opened_regular");
            if opened
                || matches!(
                    result,
                    "pushed" | "pushed_draft" | "unchanged" | "unchanged_draft"
                )
            {
                self.conn().execute(
                    "UPDATE items SET pushed_commit = ?1, updated_at = ?2 WHERE id = ?3",
                    params![entry["commit"].as_str(), now, item.id],
                )?;
                self.conn().execute(
                    "UPDATE outbox SET state = 'sent', sent_at = ?1, attempts = attempts + 1
                     WHERE item_id = ?2 AND kind = 'publish' AND state = 'pending'",
                    params![now, item.id],
                )?;
                if entry["pushed"].as_bool() == Some(true) {
                    self.event(
                        Some(item.id),
                        "pushed",
                        json!({ "commit": entry["commit"], "branch": entry["branch"], "pr": entry["pr_number"] }),
                    )?;
                }
                if opened {
                    let mut data = json!({ "pr": entry["pr_number"], "url": entry["pr_url"], "draft": entry["draft"] });
                    for k in [
                        "labels",
                        "labels_left_off",
                        "assignees",
                        "assignees_left_off",
                        "linked_prs",
                        "linked_prs_left_off",
                    ] {
                        if !entry[k].is_null() {
                            data[k] = entry[k].clone();
                        }
                    }
                    self.event(Some(item.id), "pr_opened", data)?;
                }
            } else if result == "drafts_unsupported" && entry["pushed"].as_bool() == Some(true) {
                // The branch went out though no PR opened yet; the history
                // says so. The publish stays pending until the person decides.
                self.event(
                    Some(item.id),
                    "pushed",
                    json!({ "commit": entry["commit"], "branch": entry["branch"], "pr": null }),
                )?;
            }
        }
        if script == "reply-pr" {
            for p in entry["posted"].as_array().into_iter().flatten() {
                self.conn().execute(
                    "UPDATE replies SET state = 'posted', posted_at = ?1, url = ?2
                     WHERE id = ?3 AND item_id = ?4 AND state IN ('approved', 'blocked')",
                    params![now, p["url"].as_str(), p["id"].as_i64(), item.id],
                )?;
            }
            if result == "replied" {
                self.event(
                    Some(item.id),
                    "replied",
                    json!({ "pr": entry["pr_number"], "replies": entry["posted"] }),
                )?;
            }
            for id in entry["blocked"].as_array().into_iter().flatten() {
                self.conn().execute(
                    "UPDATE replies SET state = 'blocked' WHERE id = ?1 AND item_id = ?2 AND state = 'approved'",
                    params![id.as_i64(), item.id],
                )?;
            }
        }
        let custom = script.strip_prefix(CUSTOM_PREFIX);
        let findings: Vec<crate::scan::Finding> = entry
            .get("secret_findings")
            .filter(|_| custom.is_none())
            .and_then(|f| serde_json::from_value(f.clone()).ok())
            .unwrap_or_default();
        if !findings.is_empty() {
            self.record_findings(item.id, None, entry["commit"].as_str(), &findings)?;
        }
        let rules = self.item_rules(item)?;
        let with_checks = rules
            .pipeline
            .step(step)
            .filter(|s| s.verify.as_ref().is_some_and(|v| !v.is_empty()))
            .cloned();
        let new_commit = entry["commit"]
            .as_str()
            .filter(|c| item.last_verified_commit.as_deref() != Some(*c));
        if result != pipeline::FAILED
            && let Some(s) = with_checks
            && let Some(commit) = new_commit
        {
            let job_id = self.queue_verify_with(item, None, &s, "", true, Some(result))?;
            self.conn().execute(
                "UPDATE jobs SET spec = json_set(spec, '$.script_entry', json(?1)) WHERE id = ?2",
                params![entry.to_string(), job_id],
            )?;
            self.event(
                Some(item.id),
                "verifying_script_commit",
                json!({ "commit": commit, "step": step, "job": job_id, "then": result }),
            )?;
            return Ok(());
        }
        let kind = match result {
            _ if custom.is_some() => {
                if job.spec["custom"]["outside_text"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|r| r.as_str() == Some(result)))
                {
                    "script_text"
                } else {
                    "handoff"
                }
            }
            "conflict" => "conflict",
            "review_changed" => "review_changed",
            "blocked" if script == "reply-pr" => "handoff",
            "blocked" => "publish_blocked",
            _ => "handoff",
        };
        let pr = entry["pr_number"]
            .as_i64()
            .map(|n| format!("PR #{n}"))
            .unwrap_or_else(|| "The PR".into());
        let why = match result {
            _ if custom.is_some() => None,
            "blocked" => entry["why"].as_str().map(str::to_string),
            "pr_closed" => Some(format!(
                "{pr} was closed on GitHub. EO Mini never reopens or replaces it on its own"
            )),
            "pr_merged_unpushed" => Some(format!(
                "{pr} was merged on GitHub while newer verified work waited to be pushed"
            )),
            _ => None,
        };
        let mut payload = json!({ "job": job.id, "comment": comment, "entry": entry });
        if result == pipeline::FAILED {
            payload["cause"] = json!(self.job_cause(&job.id)?);
        }
        if let Some(w) = why {
            payload["why"] = json!(w);
        }
        self.route(item.id, step, result, kind, payload)
    }

    /// Routes the order a commit and verify job was for: by the worker's
    /// own result once the checks pass, by `verify_failed` or `failed`
    /// otherwise (plan §7). Runs inside a transaction.
    fn finish_verify(
        &self,
        job: &Job,
        item_id: i64,
        step: &str,
        result: &str,
        comment: Option<&str>,
        entry: &Value,
    ) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        if item.state != "open" || item.step.as_deref() != Some(step) {
            return Ok(());
        }
        let order: Option<(String, i64, Option<String>, Option<String>)> = match job.order_id {
            Some(id) => self
                .conn()
                .query_row(
                    "SELECT token_id, generation, answer, result FROM orders WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?,
            None => None,
        };
        let (tok, answer, worker_result) = match &order {
            Some((t, g, a, r)) => (
                crate::orders::token(t, *g),
                a.as_deref()
                    .and_then(|a| serde_json::from_str::<Value>(a).ok())
                    .unwrap_or(Value::Null),
                r.clone().unwrap_or_default(),
            ),
            // A script step's commit: route by the script's own result.
            // Its entry is the script's, kept with the job.
            None => (
                String::new(),
                job.spec
                    .get("script_entry")
                    .map(|e| json!({ "entry": e }))
                    .unwrap_or(Value::Null),
                job.spec["then"].as_str().unwrap_or_default().to_string(),
            ),
        };
        match result {
            "verified" => {
                let commit = entry["commit"].as_str().map(str::to_string);
                // A commit that passes the scan settles the item's open findings.
                self.conn().execute(
                    "UPDATE findings SET state = 'resolved', updated_at = ?1 WHERE item_id = ?2 AND state = 'open'",
                    params![self.now(), item_id],
                )?;
                self.conn().execute(
                    "UPDATE items SET last_verified_commit = ?1, updated_at = ?2 WHERE id = ?3",
                    params![commit, self.now(), item_id],
                )?;
                self.event(
                    Some(item_id),
                    "verified",
                    json!({ "commit": commit, "order": tok, "job": job.id }),
                )?;
                let mut payload = if answer.is_object() {
                    answer.clone()
                } else {
                    json!({})
                };
                payload["order"] = json!(tok);
                payload["verification"] = entry.clone();
                payload["verification"]["summary"] = json!(comment);
                // `sync@2` found the approved diff changed: the reviewer's
                // brief says why it's back.
                let kind = if order.is_none() && worker_result == "review_changed" {
                    "review_changed"
                } else {
                    "handoff"
                };
                self.route(item_id, step, &worker_result, kind, payload)
            }
            "verify_failed" => {
                self.event(
                    Some(item_id),
                    "verify_failed",
                    json!({ "commit": entry["commit"], "failed": entry["failed"], "order": tok, "job": job.id }),
                )?;
                // A secret finding has its own entry kind, so the worker's
                // brief says what to do about it (plan §4).
                let findings: Vec<crate::scan::Finding> = entry
                    .get("secret_findings")
                    .and_then(|f| serde_json::from_value(f.clone()).ok())
                    .unwrap_or_default();
                let kind = if findings.is_empty() {
                    "verify_failed"
                } else {
                    self.record_findings(
                        item_id,
                        job.order_id,
                        entry["commit"].as_str(),
                        &findings,
                    )?;
                    "secret_finding"
                };
                self.route(
                    item_id,
                    step,
                    pipeline::VERIFY_FAILED,
                    kind,
                    json!({ "order": tok, "job": job.id, "comment": comment, "verification": entry }),
                )
            }
            _ => self.route(
                item_id,
                step,
                pipeline::FAILED,
                "handoff",
                json!({ "order": tok, "job": job.id, "comment": comment, "entry": entry,
                        "cause": self.job_cause(&job.id)? }),
            ),
        }
    }

    /// A running job's process is gone without a result. Starts it again once
    /// when it's safe to repeat (`Some(true)`), otherwise fails it
    /// (`Some(false)`). `None` when another process handled it.
    /// `now` is the tick's own time, so the retry is due within that same tick.
    fn job_died(&self, job: &Job, now: i64) -> Result<Option<bool>> {
        if job.safe_to_repeat && job.attempt < MAX_STARTS {
            let changed = self.tx(|| {
                let n = self.conn().execute(
                    "UPDATE jobs SET state = 'queued', pid = NULL, pid_start_time = NULL,
                        started_at = NULL, not_before = ?1
                     WHERE id = ?2 AND state = 'running'",
                    params![now, job.id],
                )?;
                if n > 0 {
                    self.event(
                        job.item_id,
                        "job_retried",
                        json!({ "job": job.id, "attempt": job.attempt, "why": "its process is gone and it left no result" }),
                    )?;
                }
                Ok(n)
            })?;
            return Ok((changed > 0).then_some(true));
        }
        // What the runner itself printed before it went says why, when it
        // printed anything (a script's own output goes to its run log).
        let said = fs::read_to_string(jobs::log_path(&self.data_dir, &job.id))
            .ok()
            .map(|l| crate::shipped::tail(l.trim(), 5000))
            .filter(|l| !l.is_empty());
        let res = JobResult::failure(
            &job.id,
            match said {
                Some(l) => format!("the job's process is gone and it left no result: {l}"),
                None => "the job's process is gone and it left no result".to_string(),
            },
        )
        .because("dead");
        let finished = self.finish_job(job, &res)?;
        if finished {
            self.conn().execute(
                "UPDATE jobs SET state = 'dead' WHERE id = ?1 AND state = 'failed'",
                [&job.id],
            )?;
        }
        Ok(finished.then_some(false))
    }

    /// Moves a queued job to running, in one statement that also checks its
    /// item isn't paused, so a pause recorded after `start_due` read its list
    /// still stops the job. A cleanup job is the exception: a cancelled item
    /// cleans up even while paused. False when the job wasn't claimed (it is
    /// no longer queued, or its item is paused).
    pub fn claim_job(&self, job_id: &str, now: i64) -> Result<bool> {
        let claimed = self.conn().execute(
            "UPDATE jobs SET state = 'running', attempt = attempt + 1, started_at = ?1,
                pid = NULL, pid_start_time = NULL
             WHERE id = ?2 AND state = 'queued'
               AND (kind = 'cleanup' OR item_id IS NULL OR NOT EXISTS (
                    SELECT 1 FROM items WHERE items.id = jobs.item_id
                      AND items.paused_at IS NOT NULL))",
            params![now, job_id],
        )?;
        Ok(claimed > 0)
    }

    /// Starts queued jobs whose time has come.
    fn start_due(&self, now: i64, runners: &mut RunnerGuard) -> Result<Vec<String>> {
        let due: Vec<Job> = self
            .jobs_in("queued")?
            .into_iter()
            .filter(|j| {
                j.kind != crate::orders::RELEASE_JOB && j.not_before.is_none_or(|t| t <= now)
            })
            .collect();
        // Cleanup waits for the item's other jobs, so it never removes a
        // worktree a commit job is still using.
        let busy: Vec<i64> = self
            .jobs_in("running")?
            .into_iter()
            .filter_map(|j| j.item_id)
            .collect();
        // A paused item's jobs wait for its resume; its cleanup doesn't, so
        // a cancelled item still cleans up.
        let paused = self.paused_items()?;
        // An imported item's worktree comes before anything that needs it.
        let restoring = self.restoring_items()?;
        let due: Vec<Job> = due
            .into_iter()
            .filter(|j| !(j.kind == "cleanup" && j.item_id.is_some_and(|i| busy.contains(&i))))
            .filter(|j| {
                matches!(j.kind.as_str(), "cleanup" | crate::transfer::RESTORE_JOB)
                    || j.item_id.is_none_or(|i| !restoring.contains(&i))
            })
            .filter(|j| j.kind == "cleanup" || j.item_id.is_none_or(|i| !paused.contains(&i)))
            .collect();
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let dir = self.jobs_dir();
        jobs::probe_writable(&dir)?;
        let mut started = Vec::new();
        for job in due {
            if !self.claim_job(&job.id, now)? {
                continue;
            }
            jobs::clear_files(&self.data_dir, &job.id);
            match self.spawn_runner(&job.id, job.item_id, runners) {
                Ok((pid, start)) => {
                    self.conn().execute(
                        "UPDATE jobs SET pid = ?1, pid_start_time = ?2 WHERE id = ?3 AND pid IS NULL",
                        params![pid as i64, start, job.id],
                    )?;
                    self.event(
                        job.item_id,
                        "job_started",
                        json!({ "job": job.id, "kind": job.kind, "attempt": job.attempt + 1 }),
                    )?;
                    started.push(job.id.clone());
                }
                Err(e) => {
                    let res = JobResult::failure(&job.id, format!("the job couldn't start: {e:#}"))
                        .because("host_sandbox");
                    let mut running = job.clone();
                    running.state = "running".into();
                    self.finish_job(&running, &res)?;
                }
            }
        }
        Ok(started)
    }

    fn spawn_runner(
        &self,
        id: &str,
        item_id: Option<i64>,
        runners: &mut RunnerGuard,
    ) -> Result<(u32, Option<i64>)> {
        let log = fs::File::create(jobs::log_path(&self.data_dir, id))
            .context("can't create the job's log file")?;
        // A job runs in its item's repository, so git and gh see that one.
        let cwd = item_id
            .and_then(|i| self.item_by_id(i).ok())
            .and_then(|item| self.item_repo(&item).ok())
            .map(|ctx| ctx.top())
            .unwrap_or_else(|| self.main_toplevel());
        let mut cmd = Command::new(&self.eom_bin);
        cmd.args(["job", "run", "--store"])
            .arg(self.store.path())
            .arg(id)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        let mut child = proc::spawn_detached(&mut cmd)
            .with_context(|| format!("can't start {}", self.eom_bin.display()))?;
        let pid = child.id();
        let start = proc::start_time(pid);
        // Reap it when it ends, so a long-lived process doesn't collect zombies.
        let reaper = std::thread::spawn(move || {
            let pid = child.id();
            let w = child.wait();
            crate::jobs::probe(&format!("REAPED runner {pid}: {w:?}"));
        });
        if std::env::var_os("EOM_TIMER_WAIT").as_deref() == Some(std::ffi::OsStr::new("1")) {
            runners.0.push(reaper);
        }
        Ok((pid, start))
    }
}

/// The step a pipeline asks the person at: `needs-attention`, or else its
/// first person step.
fn person_step(p: &Pipeline) -> Option<String> {
    p.step("needs-attention")
        .filter(|s| s.kind() == Some(Kind::Person))
        .or_else(|| p.steps.iter().find(|s| s.kind() == Some(Kind::Person)))
        .map(|s| s.id.clone())
}

/// Checks a pipeline in `rules` the way every item's rules are checked:
/// it parses, validates against the rules' actions and scripts, and each
/// script it runs is there to run. `item_create`, `item_preview` and a
/// blocked item's new snapshot all check through this.
#[allow(clippy::type_complexity)]
pub(crate) fn check_pipeline(
    rules: &Rules,
    config: &ProjectConfig,
    name: &str,
    src: &str,
    ctx: &crate::repos::RepoCtx,
) -> Result<(Result<Pipeline>, Vec<validate::Finding>, Result<()>)> {
    let actions = rules.actions();
    let custom = rules.custom_manifests();
    let roles = rules.roles();
    let vctx = validate::Context {
        actions: &actions,
        project: Some(config),
        scripts: &custom,
        roles: &roles,
    };
    let file = format!("{EOM_DIR}/pipelines/{name}.yaml");
    let findings = validate::validate_pipeline(&file, src, &vctx);
    let pipeline = Pipeline::parse(src).map_err(anyhow::Error::from);
    let runnable = crate::secret_patterns::check(&config.secret_patterns)
        .map_err(|e| anyhow!("the settings in {EOM_DIR}/ on the base branch have a problem: {e:#}"))
        .and_then(|()| match &pipeline {
            Ok(p) => check_runnable(name, p, rules, &ctx.eom_dir),
            Err(_) => Ok(()),
        });
    Ok((pipeline, findings, runnable))
}

/// Where an item's rules came from, as `item_create` and `item_preview` say.
pub(crate) fn rules_from(rules: &Rules) -> &'static str {
    match rules.source {
        snapshot::Source::Commit => "commit",
        snapshot::Source::WorkingTree => "working_tree",
        snapshot::Source::Shipped => "shipped",
    }
}

/// What a new item would start from: the repository, its base commit, the
/// rules taken there and the pipeline in them, checked (review finding 8).
/// `item_create` and `item_preview` both resolve through this, so a preview
/// can't say yes to what creating would refuse.
pub(crate) struct NewRules {
    pub ctx: crate::repos::RepoCtx,
    pub base_commit: String,
    pub rules: Rules,
    pub name: String,
    pub pipeline: Result<Pipeline>,
    pub findings: Vec<validate::Finding>,
    /// Whether every script the pipeline runs is there to run.
    pub runnable: Result<()>,
    pub notes: Vec<String>,
}

/// Refuses pipelines with steps this version can't run yet.
fn check_runnable(name: &str, pipeline: &Pipeline, rules: &Rules, in_tree: &Path) -> Result<()> {
    let base = rules
        .base_commit
        .as_deref()
        .map(|c| format!("the base branch commit {}", &c[..c.len().min(12)]))
        .unwrap_or_else(|| "the base branch".into());
    for s in &pipeline.steps {
        match s.kind() {
            Some(Kind::Script) | Some(Kind::Watch) => {
                let run = s.run.as_deref().unwrap_or_default();
                match scripts::parse_run(run) {
                    Ok(ScriptRef::Shipped { name: n, version })
                        if shipped::runnable(&n, version) => {}
                    Ok(ScriptRef::Shipped { .. }) => bail!(
                        "pipeline `{name}` runs {run} at `{}`, which isn't runnable in this eom yet",
                        s.id
                    ),
                    Ok(ScriptRef::Custom(script)) => match rules.custom_scripts.get(&script) {
                        None if rules.source == snapshot::Source::Commit
                            && in_tree
                                .join(crate::custom::DIR)
                                .join(format!("{script}.yaml"))
                                .is_file() =>
                        {
                            bail!(
                                "pipeline `{name}` runs the project script `{script}` at `{}`, but eom/scripts/{script}.yaml and its program aren't both committed at {base}. Items run the scripts committed on the base branch: commit them there, then try again",
                                s.id
                            )
                        }
                        None => bail!(
                            "pipeline `{name}` runs the project script `{script}` at `{}`, but there's no eom/scripts/{script}.yaml with a program that reads",
                            s.id
                        ),
                        Some(kept) => {
                            let m = kept
                                .parsed()
                                .with_context(|| format!("eom/scripts/{script}.yaml"))?;
                            let content = kept.content.as_bytes();
                            if let Some(p) = crate::custom::check(&script, &m, Some(content))
                                .into_iter()
                                .find(|p| !p.warning)
                            {
                                bail!(
                                    "the project script `{script}` has problems, so no item was made; run `eom validate`. First: {} [{}]",
                                    p.message,
                                    p.code
                                );
                            }
                        }
                    },
                    Err(e) => bail!("pipeline `{name}` at `{}`: {e}", s.id),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// A planner's plan, or the driver's plan for the item, for the person's
/// question (plan §8).
fn plan_text(payload: &Value) -> Option<String> {
    let result = payload["result"].as_str()?;
    if result == "planned" {
        // The driver's plan for the item: the person reads it whole.
        let plan = payload["plan"].as_str()?.trim();
        let mut text = String::from("The plan");
        if let Some(s) = payload["summary"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            text.push_str(&format!(" ({s})"));
        }
        text.push_str(":\n");
        text.push_str(plan);
        return Some(text);
    }
    if !matches!(result, "planned_change" | "planned_reply") {
        return None;
    }
    let mut lines = vec![format!(
        "The planner's plan: {}",
        payload["summary"].as_str().unwrap_or_default().trim()
    )];
    if let Some(c) = payload["change"].as_str() {
        lines.push(format!("Change: {}", c.trim()));
    }
    for r in payload["replies"].as_array().into_iter().flatten() {
        lines.push(format!(
            "Reply to {}: {}",
            r["comment_id"].as_str().unwrap_or("?"),
            r["body"].as_str().unwrap_or_default().trim()
        ));
    }
    Some(lines.join("\n"))
}

/// Every item key with an archive, and each archive's committer time (seconds).
/// Why an item came to a person step, as one or two sentences, from the
/// payload of the entry that brought it there: the loop limit it reached and
/// the first line of what failed last. `None` when the payload says nothing
/// (a worker's question is shown on its own).
pub fn stop_reason(payload: &Value) -> Option<String> {
    fn first_line(v: &Value) -> Option<String> {
        let line = v.as_str()?.lines().map(str::trim).find(|l| !l.is_empty())?;
        let line: String = line.chars().take(300).collect();
        Some(line.trim_end_matches('.').to_string())
    }
    let detail = ["comment", "reason", "error"]
        .iter()
        .find_map(|k| first_line(&payload["last"][*k]).or_else(|| first_line(&payload[*k])));
    match (payload["why"].as_str().filter(|w| !w.is_empty()), detail) {
        (Some(why), Some(d)) => Some(format!(
            "{}; the last try ended with: {d}.",
            why.trim_end_matches('.')
        )),
        (Some(why), None) => Some(format!("{}.", why.trim_end_matches('.'))),
        (None, Some(d)) => Some(format!("It stopped with: {d}.")),
        (None, None) => None,
    }
}

pub fn archives(common_dir: &Path, toplevel: &Path) -> Vec<(String, i64)> {
    let repo = git::Safe::worktree(common_dir, toplevel);
    let listing = repo
        .try_run(&[
            "for-each-ref",
            "--format=%(refname) %(committerdate:unix)",
            crate::shipped::cleanup::ARCHIVE_PREFIX,
        ])
        .unwrap_or_default();
    listing
        .lines()
        .filter_map(|l| {
            let (r, t) = l.rsplit_once(' ')?;
            Some((r.to_string(), t.parse().ok()?))
        })
        .collect()
}

/// Why a failed job failed (plan §7, §12): what the runner knew, or what its
/// output says.
pub(crate) fn failure_cause(res: &JobResult) -> String {
    if let Some(c) = &res.cause {
        return c.clone();
    }
    if res.exit_status.is_some_and(|c| c != 0) {
        return "exit".to_string();
    }
    match &res.output {
        Some(o) if o.result == pipeline::FAILED => {
            if o.entry["sandbox"].as_bool() == Some(true) {
                "sandbox"
            } else if o.entry["setup_failed"].as_bool() == Some(true) {
                "setup"
            } else {
                "exit"
            }
        }
        Some(_) => "bad_output",
        None if res.exit_status == Some(0) => "bad_output",
        None => "exit",
    }
    .to_string()
}

/// Whether the driver may judge a failure with this cause (plan §12). The
/// verify sandbox and a host's sandbox are the person's to fix.
pub fn agent_may_judge(cause: &str) -> bool {
    !matches!(cause, "sandbox" | "host_sandbox")
}

/// The failure's own words for the driver: why it stopped, what the job
/// said, and the output of the checks that failed, trimmed. Already
/// redacted by the job runner.
fn failure_text(payload: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for k in ["why", "comment", "error"] {
        if let Some(t) = payload[k].as_str().filter(|t| !t.trim().is_empty()) {
            parts.push(t.trim().to_string());
        }
    }
    for c in payload["entry"]["checks"].as_array().into_iter().flatten() {
        if c["ok"].as_bool() == Some(false)
            && let Some(o) = c["output"].as_str().filter(|o| !o.is_empty())
            && !parts.iter().any(|p| p.contains(o))
        {
            parts.push(o.to_string());
        }
    }
    shipped::tail(&parts.join("\n\n"), 4000)
}

/// Fences text from outside EO Mini for the driver (plan §4).
/// A decision's offer, the agent's choices since the person last decided,
/// why the offer is over (if it is), the item and its rules.
type AgentState = (
    Value,
    Vec<crate::store::AgentChoice>,
    Option<String>,
    Item,
    ItemRules,
);

fn untrusted_tag(text: &str) -> String {
    let text = text.replace("</untrusted>", "</ untrusted>");
    format!("<untrusted>\n{}\n</untrusted>", text.trim_end())
}

/// How many times a step may run in a row (plan §5): its own `max_attempts`,
/// or the default for agent steps.
pub(crate) fn max_attempts(step: &Step) -> Option<u32> {
    step.max_attempts.or(match step.kind() {
        Some(Kind::Agent | Kind::Group) => Some(pipeline::DEFAULT_MAX_ATTEMPTS),
        _ => None,
    })
}

/// Whether a route from `from` to `to` is a backward move (plan §5): to an
/// earlier step, except into a `watch` step. Routes out of a person step and
/// a step's route to itself are counted elsewhere.
///
/// `by_agent` is for a route the driver chose on a failed job (plan §12):
/// out of a person step, it still counts.
pub(crate) fn is_backward_as(p: &Pipeline, from: &str, to: &str, by_agent: bool) -> bool {
    let index = |id: &str| p.steps.iter().position(|s| s.id == id);
    let from_person = !by_agent && p.step(from).and_then(Step::kind) == Some(Kind::Person);
    let into_watch = p.step(to).and_then(Step::kind) == Some(Kind::Watch);
    !from_person && !into_watch && matches!((index(from), index(to)), (Some(a), Some(b)) if b < a)
}

/// The results of a person step that can apply to this item now (plan §5):
/// `rework` only once a worktree exists, `allow_finding` only after a scan
/// finding, `approved` not while a reply is blocked, `reopen` only for a closed PR, `new_pr` only where there was a
/// PR, `finish` only for a merged one.
pub(crate) fn applicable_results(
    results: &[String],
    item: &Item,
    has_findings: bool,
    blocked_replies: bool,
) -> Vec<String> {
    let has_worktree = item
        .worktree
        .as_deref()
        .is_some_and(|p| Path::new(p).is_dir());
    let keep: Vec<String> = results
        .iter()
        .filter(|r| match r.as_str() {
            "rework" => has_worktree,
            "allow_finding" => has_findings,
            // After a blocked reply, the person edits, drops or allows it.
            "approved" => !blocked_replies,
            "reopen" => item.pr_state.as_deref() == Some("closed"),
            "new_pr" => item.pr_number.is_some(),
            "finish" => item.pr_state.as_deref() == Some("merged"),
            _ => true,
        })
        .cloned()
        .collect();
    if keep.is_empty() {
        results.to_vec()
    } else {
        keep
    }
}
