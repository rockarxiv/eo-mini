//! `eom install`, `eom migrate`, `eom status` and `eom log`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::contract::CONTRACT;
use crate::git;
use crate::ids;
use crate::paths;
use crate::project::{EOM_DIR, Found, Project};
use crate::store::{self, Compat, Event, ItemSummary, PendingDecision, SCHEMA_VERSION, Store};

/// Process exit codes.
pub mod exit {
    pub const OK: i32 = 0;
    /// Something to fix: validation errors, doctor findings.
    pub const PROBLEMS: i32 = 1;
    /// The command can't run here: not a project, no store, bad arguments.
    pub const UNUSABLE: i32 = 2;
    /// The caller's contract range doesn't include this binary's contract.
    pub const CONTRACT: i32 = 3;
}

/// What runs and what doesn't while items are open and no monitor runs.
pub const NO_MONITOR_STATUS: &str = "PR checks and jobs can still run: an agent session's EO Mini server starts them every 5 seconds while it is open (and the OS timer every 10 minutes, if installed). But nothing wakes the session when one finds something, such as a new PR comment; it sees the result only when you write to it. Claude Code doesn't start the plugin's monitor in a Remote Control session; there `next` asks the session to start it with the Monitor tool.";

/// The project at `dir`, or a message saying why there isn't one.
pub fn require_project(dir: &Path) -> Result<Project> {
    match Project::find(dir) {
        Found::Project(p) => Ok(*p),
        Found::NotARepo(e) => bail!("{e}. Run eom in a git repository."),
        Found::NotSetUp(r) => bail!(
            "{} isn't set up for EO Mini yet. Run `eom init` there.",
            r.toplevel.display()
        ),
        Found::Broken(_, file, e) => bail!("can't read {}: {e}", file.display()),
    }
}

// ---------------------------------------------------------------- install

#[derive(Debug, Serialize)]
pub struct InstallReport {
    pub binary: PathBuf,
    pub recorded_in: PathBuf,
    pub migrated: Vec<MigrateLine>,
}

/// Records this binary's absolute path for the plugin's shim, then migrates every store.
pub fn install() -> Result<InstallReport> {
    let exe = std::env::current_exe().context("can't tell where this eom binary is")?;
    let binary = crate::paths::canonical(&exe).unwrap_or(exe);
    #[cfg(windows)]
    if let Some(dir) = binary.parent() {
        crate::update::remove_old_binaries(dir);
    }
    let dir = paths::config_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("can't create {}", dir.display()))?;
    let file = dir.join(paths::BINARY_PATH_FILE);
    paths::write_atomic(&file, &format!("{}\n", binary.display()))
        .with_context(|| format!("can't write {}", file.display()))?;
    let migrated = migrate_all()?;
    Ok(InstallReport {
        binary,
        recorded_in: file,
        migrated,
    })
}

// ---------------------------------------------------------------- migrate

#[derive(Debug, Serialize, serde::Deserialize)]
pub struct MigrateLine {
    pub store: PathBuf,
    pub project_id: Option<String>,
    pub from: u32,
    pub to: u32,
    pub status: String,
    /// The registered project that holds the store, by name (phase 6).
    #[serde(default)]
    pub project: Option<String>,
}

fn migrate_one(path: &Path) -> MigrateLine {
    let mut line = MigrateLine {
        store: path.to_path_buf(),
        project_id: None,
        from: 0,
        to: 0,
        status: String::new(),
        project: None,
    };
    let result = (|| -> Result<()> {
        let mut s = Store::open(path)?;
        line.project_id = s.meta("project_id")?;
        line.from = s.schema_version()?;
        match s.compat()? {
            Compat::NewerCompatible { version } | Compat::NewerIncompatible { version, .. } => {
                line.to = version;
                line.status = format!(
                    "newer than this eom (schema {version}, this eom writes {SCHEMA_VERSION}); left as it is. Update eom."
                );
            }
            _ => {
                let m = s.migrate()?;
                line.to = m.to;
                line.status = if m.from == m.to {
                    "up to date".into()
                } else {
                    format!("migrated from schema {} to {}", m.from, m.to)
                };
            }
        }
        Ok(())
    })();
    match result {
        Err(e) => line.status = format!("failed: {e:#}"),
        Ok(()) if line.to <= SCHEMA_VERSION => match register_store(path) {
            Ok(Some(name)) => line.project = Some(name),
            Ok(None) => {}
            Err(note) => line.status = format!("{}; {note}", line.status),
        },
        Ok(()) => {}
    }
    line
}

/// Registers the project whose store this is, if it isn't registered yet,
/// by the repository the store records (plan §3, "Moving from one
/// repository per project"). The project's name, or why it can't be
/// registered.
fn register_store(path: &Path) -> std::result::Result<Option<String>, String> {
    use crate::registry::Registry;
    let dir = path.parent().unwrap_or(path);
    let real = |p: &Path| paths::canonical(p).unwrap_or_else(|_| p.to_path_buf());
    let reg = Registry::open().map_err(|e| format!("can't open the registry: {e:#}"))?;
    if let Some(p) = reg
        .projects()
        .map_err(|e| format!("can't read the registry: {e:#}"))?
        .into_iter()
        .find(|p| real(&p.store_dir) == real(dir))
    {
        return Ok(Some(p.name));
    }
    let common = Store::open_read_only(path)
        .and_then(|s| s.meta("git_common_dir"))
        .ok()
        .flatten()
        .map(PathBuf::from);
    let Some(common) = common else {
        return Err("not registered: the store doesn't say which repository it's for".into());
    };
    if !common.exists() {
        return Err(format!(
            "not registered: its repository ({}) is gone",
            common.display()
        ));
    }
    let top = common.parent().unwrap_or(&common).to_path_buf();
    match Project::find(&top) {
        Found::Project(p) => match &p.registered {
            Some(r) if real(&r.project.store_dir) == real(dir) => Ok(Some(r.project.name.clone())),
            Some(r) => Err(format!(
                "not registered: its repository belongs to the project {}, whose store is elsewhere",
                r.project.name
            )),
            None => Err("not registered: the registry can't be written".into()),
        },
        _ => Err(format!(
            "not registered: {} has no EO Mini settings on its current branch",
            top.display()
        )),
    }
}

/// Migrates every project store under the data folder.
pub fn migrate_all() -> Result<Vec<MigrateLine>> {
    Ok(store::all_store_paths()?
        .iter()
        .map(|p| migrate_one(p))
        .collect())
}

// ---------------------------------------------------------------- projects

/// A project and its repositories, as `eom project list` and `eom project
/// show` give them.
#[derive(Debug, Serialize)]
pub struct ProjectView {
    #[serde(flatten)]
    pub project: crate::registry::ProjectRow,
    pub repos: Vec<crate::registry::RepoRow>,
}

/// Every registered project, oldest first.
pub fn project_list() -> Result<Vec<ProjectView>> {
    let Some(reg) = crate::registry::Registry::open_read_only()? else {
        return Ok(Vec::new());
    };
    reg.projects()?
        .into_iter()
        .map(|p| {
            let repos = reg.repos(&p.id)?;
            Ok(ProjectView { project: p, repos })
        })
        .collect()
}

/// The project `name` names, or else the project of the folder.
pub fn project_show(dir: &Path, name: Option<&str>) -> Result<ProjectView> {
    let id = match name {
        Some(n) => n.to_string(),
        None => match Project::find_for_session(dir, None).0 {
            Found::Project(p) => match &p.registered {
                Some(r) => r.project.id.clone(),
                None => bail!(
                    "EO Mini's registry can't be read here, so this project isn't registered yet"
                ),
            },
            _ => bail!(
                "this folder is in no EO Mini project. Name one: `eom project show NAME`, or see `eom project list`."
            ),
        },
    };
    let reg = crate::registry::Registry::open_read_only()?
        .ok_or_else(|| anyhow!("no EO Mini project is registered yet"))?;
    let p = reg
        .project(&id)?
        .ok_or_else(|| anyhow!("there's no EO Mini project named {id}. See `eom project list`."))?;
    let repos = reg.repos(&p.id)?;
    Ok(ProjectView { project: p, repos })
}

/// The project a terminal command means: the one named, or this folder's.
pub fn project_here(dir: &Path, project: Option<&str>) -> Result<String> {
    if let Some(n) = project.filter(|n| !n.trim().is_empty()) {
        return Ok(n.trim().to_string());
    }
    match Project::find_for_session(dir, None).0 {
        Found::Project(p) => match &p.registered {
            Some(r) => Ok(r.project.id.clone()),
            None => bail!("EO Mini's registry can't be written here"),
        },
        _ => bail!(
            "this folder is in no EO Mini project. Name one with --project, or see `eom project list`."
        ),
    }
}

/// `eom repo add`: adds a repository to the project named, or to this
/// folder's.
pub fn repo_add(
    dir: &Path,
    project: Option<&str>,
    new: &crate::registry::NewRepo,
) -> Result<(crate::registry::ProjectRow, crate::registry::RepoRow)> {
    let id = project_here(dir, project)?;
    crate::projects::add_repo(&id, new, None, crate::projects::Channel::Cli)
}

pub fn print_project(v: &ProjectView, full: bool) {
    let p = &v.project;
    println!(
        "{} ({}; items are {}-1, {}-2, …)",
        p.name, p.id, p.key_prefix, p.key_prefix
    );
    if !p.description.is_empty() {
        println!("  {}", p.description);
    }
    if full {
        println!("  Store: {}", p.store_dir.display());
        if let Some(w) = &p.worktree_folder {
            println!("  Worktrees: {}", w.display());
        }
        for h in &p.home_folders {
            println!("  Home folder: {}", h.display());
        }
    }
    if v.repos.is_empty() {
        println!("  No repositories yet.");
    }
    for r in &v.repos {
        let gh = r
            .github_repo
            .as_deref()
            .map(|g| format!(", {g}"))
            .unwrap_or_default();
        println!(
            "  {}: {} (base {}{gh})",
            r.name,
            r.path.display(),
            r.base_branch
        );
        if full && !r.description.is_empty() {
            println!("    {}", r.description);
        }
    }
}

// ---------------------------------------------------------------- status

#[derive(Debug, Serialize)]
pub struct Status {
    pub contract: u32,
    /// The project in the registry and how it was found; null where the
    /// registry can't be read.
    pub project: Option<crate::project::ProjectInfo>,
    pub project_id: String,
    pub key_prefix: String,
    pub base_branch: String,
    pub store: PathBuf,
    pub schema: u32,
    pub items: Vec<ItemSummary>,
    pub pending_decisions: Vec<PendingDecision>,
    /// Open items whose agent session ended; the next session to call `next` picks them up.
    pub orphaned: Vec<String>,
    /// Files under eom/ that differ from the last commit.
    pub uncommitted_rules: Vec<String>,
    /// The live `eom wait` listeners; an unpaired one runs in no session that drives items.
    pub listeners: Vec<crate::listen::ListenerView>,
    /// Open items whose session has no live listener: no line will wake it.
    pub unheard: Vec<String>,
}

/// Opens a project's store to read, with a clear message when it can't.
fn open_store_read_only(project: &Project) -> Result<Store> {
    let path = project.store_path()?;
    if !path.exists() {
        bail!(
            "this project has no store yet at {}. Run `eom init` again to create it.",
            path.display()
        );
    }
    let s = Store::open_read_only(&path)?;
    s.ensure_usable()?;
    Ok(s)
}

pub fn status(dir: &Path) -> Result<Status> {
    let project = require_project(dir)?;
    let s = open_store_read_only(&project)?;
    let eom_rel = project
        .eom_dir
        .strip_prefix(&project.repo.toplevel)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| EOM_DIR.to_string());
    Ok(Status {
        contract: CONTRACT,
        project: project.info(),
        project_id: project.config.project_id.clone(),
        key_prefix: project.config.key_prefix.clone(),
        base_branch: project.config.base_branch.clone(),
        store: s.path().to_path_buf(),
        schema: s.schema_version()?,
        items: s.open_items()?,
        pending_decisions: s.pending_decisions()?,
        orphaned: s.orphaned()?,
        listeners: s.listener_views(ids::now_ms())?,
        unheard: s.items_without_listener(ids::now_ms())?,
        uncommitted_rules: if project.eom_dir.starts_with(&project.repo.toplevel) {
            project.repo.uncommitted(&eom_rel)
        } else {
            Vec::new()
        },
    })
}

pub fn print_status(st: &Status) {
    match &st.project {
        Some(p) => {
            println!(
                "EO Mini project {} ({}; items are {}-1, {}-2, …)",
                p.name, p.id, st.key_prefix, st.key_prefix
            );
            println!("Repository: {} ({})", p.repo, p.how);
        }
        None => println!(
            "EO Mini project {} (items are {}-1, {}-2, …)",
            st.project_id, st.key_prefix, st.key_prefix
        ),
    }
    println!("Base branch: {}", st.base_branch);
    println!("Store: {} (schema {})", st.store.display(), st.schema);
    println!();
    if st.items.is_empty() {
        println!("No open items.");
    } else {
        println!("Open items:");
        for i in &st.items {
            let step = i.step.as_deref().unwrap_or("not started");
            println!(
                "  {}  {}  on {}, waiting on {}",
                i.key, i.title, step, i.waiting_on
            );
            for c in &i.agent_choices {
                println!("      {}", agent_choice_line(c));
            }
        }
    }
    if st.pending_decisions.is_empty() {
        println!("No decisions waiting for you.");
    } else {
        println!("Decisions waiting for you:");
        for d in &st.pending_decisions {
            // A planner's plan follows the question's first line; the
            // results stay on that line and the plan goes under it.
            let mut lines = d.question.lines();
            println!(
                "  {}  {} at {}: {} ({})",
                d.id,
                d.item,
                d.step,
                lines.next().unwrap_or_default(),
                d.results.join(", ")
            );
            for line in lines.filter(|l| !l.trim().is_empty()) {
                println!("      {line}");
            }
            if let Some(q) = &d.worker_question {
                println!("      The worker asks: {q}");
            }
        }
        println!("Answer with: eom decide <id> <result> [--answer \"…\"]");
    }
    if !st.orphaned.is_empty() {
        println!(
            "The agent session driving {} ended. The next session to call next picks them up.",
            st.orphaned.join(", ")
        );
    }
    let unpaired = st.listeners.iter().filter(|l| !l.paired).count();
    if st.listeners.is_empty() {
        println!(
            "No eom wait monitor is running, so no line will wake a session when an item needs it."
        );
        if !st.items.is_empty() {
            println!("{}", NO_MONITOR_STATUS);
        }
    } else {
        println!(
            "{} eom wait monitor(s) running{}.",
            st.listeners.len(),
            if unpaired > 0 {
                format!(", {unpaired} in a session that drives no item (listener unpaired)")
            } else {
                String::new()
            }
        );
    }
    if !st.unheard.is_empty() && !st.listeners.is_empty() {
        println!(
            "The session driving {} has no monitor of its own; their lines go to another session's monitor.",
            st.unheard.join(", ")
        );
    }
    if !st.uncommitted_rules.is_empty() {
        println!();
        println!(
            "eom/ has changes that aren't committed ({}). New items start from the committed rules once eom/ is committed.",
            st.uncommitted_rules.join(", ")
        );
    }
}

// ---------------------------------------------------------------- log

pub fn log(dir: &Path, item: Option<&str>) -> Result<Vec<Event>> {
    let project = require_project(dir)?;
    let s = open_store_read_only(&project)?;
    if let Some(key) = item
        && !s.item_exists(key)?
    {
        return Err(anyhow!("there's no item {key} in this project"));
    }
    s.events(item)
}

pub fn print_log(events: &[Event], item: Option<&str>) {
    if events.is_empty() {
        match item {
            Some(k) => println!("No events for {k} yet."),
            None => println!("No events yet."),
        }
        return;
    }
    for e in events {
        if e.kind == "agent_decided" {
            println!(
                "{}  {:<8}  {}",
                ids::format_ms(e.at),
                e.item.as_deref().unwrap_or("-"),
                agent_decided_line(&e.data)
            );
            continue;
        }
        let data = if e.data.as_object().is_some_and(|o| o.is_empty()) {
            String::new()
        } else {
            format!("  {}", e.data)
        };
        println!(
            "{}  {:<8}  {}{}",
            ids::format_ms(e.at),
            e.item.as_deref().unwrap_or("-"),
            e.kind,
            data
        );
    }
}

/// One decision as a few lines for `eom decisions`: when and what was
/// asked, what the person was shown, and what they chose.
pub fn decision_lines(d: &crate::store::DecisionRecord) -> String {
    let mut lines = vec![format!(
        "{} {} at {} ({})",
        ids::format_ms(d.created_at),
        d.id,
        d.step,
        d.state
    )];
    let mut push = |label: &str, text: &str| {
        let text = text.trim().replace('\n', "\n    ");
        lines.push(format!("  {label}: {text}"));
    };
    push("asked", &d.question);
    if let Some(q) = &d.worker_question {
        push("worker asked", q);
    }
    if let Some(r) = d.results.as_array() {
        let r: Vec<&str> = r.iter().filter_map(|v| v.as_str()).collect();
        push("results", &r.join(", "));
    }
    match (d.relayed_at, &d.shown) {
        (_, Some(shown)) => push("shown", shown),
        (Some(at), None) => push(
            "shown",
            &format!(
                "(relayed at {}; the agent didn't say what it showed)",
                ids::format_ms(at)
            ),
        ),
        (None, None) => {}
    }
    if let Some(r) = &d.result {
        push(
            "chose",
            &format!(
                "{r}{}{}",
                d.channel
                    .as_deref()
                    .map(|c| format!(" (by {c})"))
                    .unwrap_or_default(),
                d.decided_at
                    .map(|t| format!(" at {}", ids::format_ms(t)))
                    .unwrap_or_default()
            ),
        );
    }
    if let Some(q) = &d.quote {
        push("their words", q);
    }
    if let Some(a) = &d.answer {
        push("answer", a);
    }
    lines.join("\n")
}

/// One driver choice on a failed job, as a sentence for `eom status`.
fn agent_choice_line(c: &crate::store::AgentChoice) -> String {
    let step = c.step.as_deref().unwrap_or("a step");
    let cause = c.cause.as_deref().map(cause_words).unwrap_or("failed");
    match c.result.as_str() {
        "ask_person" => format!(
            "The agent looked at {step} ({cause}) and left it to you: {}",
            c.reason
        ),
        r => format!(
            "The agent chose {r} after {step} {cause} (try {} of {}): {}",
            c.try_no, c.of, c.reason
        ),
    }
}

/// An `agent_decided` event as a sentence for `eom log`. The failure
/// output itself stays in the store; the log shows the choice.
fn agent_decided_line(d: &serde_json::Value) -> String {
    let s = |k: &str| d[k].as_str().unwrap_or_default().to_string();
    let step = d["failed_step"].as_str().unwrap_or("a step");
    let cause = d["cause"].as_str().map(cause_words).unwrap_or("failed");
    let result = s("result");
    let reason = s("reason");
    if result == "ask_person" {
        format!("agent_decided  the agent left {step} ({cause}) to the person: {reason}")
    } else {
        format!(
            "agent_decided  the agent chose {result} after {step} {cause} (try {} of {}): {reason}",
            d["try"].as_u64().unwrap_or(0),
            d["of"].as_u64().unwrap_or(0)
        )
    }
}

/// A failure cause in plain words.
fn cause_words(cause: &str) -> &'static str {
    match cause {
        "timeout" => "timed out",
        "dead" => "stopped unexpectedly",
        "exit" => "failed",
        "bad_output" => "gave output EO Mini couldn't read",
        "setup" => "couldn't set up",
        "sandbox" | "host_sandbox" => "couldn't start its sandbox",
        _ => "failed",
    }
}

/// The version line: `eom 0.1.0 (contract 1, schema 1)`.
pub fn version_line() -> String {
    format!(
        "eom {} (contract {CONTRACT}, schema {SCHEMA_VERSION})",
        crate::VERSION
    )
}

/// Whether git can be run at all.
pub fn git_available() -> bool {
    git::version().is_some()
}
