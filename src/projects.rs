//! Reading and changing projects and their repositories (plan §3 and §6,
//! phase 6): what `project_list`, `project_read`, `project_create`,
//! `project_update`, `repo_add`, `repo_update` and `repo_remove` do, and
//! `eom project …` and `eom repo …` from a terminal.
//!
//! A change made through MCP needs the person's words as `quote`; every
//! change is logged in the registry with its channel.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::git::Repo;
use crate::pipeline::Pipeline;
use crate::project::{EOM_DIR, SETTINGS_FILES};
use crate::registry::{
    NewProject, NewRepo, ProjectChanges, ProjectRow, Registry, RepoChanges, RepoRow,
};
use crate::store::Store;
use crate::{ids, paths, templates};

/// Where a change came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// An agent, through `eom mcp`: needs the person's words.
    Mcp,
    /// A person at a terminal.
    Cli,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Mcp => "mcp",
            Channel::Cli => "cli",
        }
    }
}

/// The person's words, required from an agent.
fn quote(q: Option<&str>, channel: Channel) -> Result<Option<String>> {
    quote_for(q, channel, "changes the project")
}

/// The person's words, required from an agent for a change that `what`.
pub fn quote_for(q: Option<&str>, channel: Channel, what: &str) -> Result<Option<String>> {
    let q = q.map(str::trim).filter(|q| !q.is_empty());
    if channel == Channel::Mcp && q.is_none() {
        bail!(
            "this {what}, so it needs the person's own words in quote: show them the change and pass their yes"
        );
    }
    Ok(q.map(str::to_string))
}

fn registry() -> Result<Registry> {
    Registry::open().context("EO Mini's registry can't be written here")
}

fn project_of(reg: &Registry, id_or_name: &str) -> Result<ProjectRow> {
    reg.project(id_or_name.trim())?.ok_or_else(|| {
        anyhow!("there's no EO Mini project named {id_or_name}; project_list shows them")
    })
}

/// The project's worktree folder: the one it sets, or `worktrees/<id>/` in
/// EO Mini's data folder. An item's worktree is `<folder>/<repo>/<KEY>`
/// (plan §3, "Where worktrees go").
pub fn worktree_folder(p: &ProjectRow) -> Result<PathBuf> {
    match &p.worktree_folder {
        Some(f) => Ok(f.clone()),
        None => Ok(paths::data_dir()?.join("worktrees").join(&p.id)),
    }
}

/// Every project: id, name, description and its repositories' names, and
/// which one `current` is.
pub fn list(current: Option<&str>) -> Result<Value> {
    let Some(reg) = Registry::open_read_only()? else {
        return Ok(json!({ "projects": [] }));
    };
    let mut out = Vec::new();
    for p in reg.projects()? {
        let repos: Vec<String> = reg.repos(&p.id)?.into_iter().map(|r| r.name).collect();
        out.push(json!({
            "id": p.id,
            "name": p.name,
            "description": p.description,
            "repos": repos,
            "this_session": current == Some(p.id.as_str()),
        }));
    }
    Ok(json!({ "projects": out }))
}

/// The keys a repository's settings file sets, where it has one.
pub fn file_settings(path: &Path) -> Option<(PathBuf, Vec<String>)> {
    let dir = path.join(EOM_DIR);
    for name in SETTINGS_FILES {
        let file = dir.join(name);
        let Ok(src) = fs::read_to_string(&file) else {
            continue;
        };
        let keys = serde_yaml_ng::from_str::<serde_yaml_ng::Mapping>(&src)
            .map(|m| {
                m.keys()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        return Some((file, keys));
    }
    None
}

/// One line on how a pipeline delivers work.
pub fn delivery_line(file: &str, p: &Pipeline) -> String {
    let runs = |prefix: &str| {
        p.steps
            .iter()
            .any(|s| s.run.as_deref().is_some_and(|r| r.starts_with(prefix)))
    };
    let steps: Vec<&str> = p
        .steps
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "agent" | "script" | "watch"))
        .map(|s| s.id.as_str())
        .collect();
    let mut ends = if runs("eom:publish@1") || runs("eom:publish@2") {
        "ends in a draft pull request you mark ready".to_string()
    } else if runs("eom:publish") {
        "ends in a pull request, ready for review".to_string()
    } else {
        "ends in a local branch, nothing is pushed".to_string()
    };
    if runs("eom:watch-pr") {
        ends.push_str(", then the PR watch");
    }
    if p.steps.iter().any(|s| s.id == "approve-push") {
        ends.push_str("; asks you before each push");
    }
    format!("{file}: {}; {ends}", steps.join(", "))
}

/// The pipelines a repository can run, with a line on each.
fn pipelines(row: &RepoRow, has_file: bool) -> Vec<Value> {
    let mut out = Vec::new();
    if has_file {
        let dir = row.path.join(EOM_DIR).join("pipelines");
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.sort();
        for f in files {
            if f.extension().and_then(|e| e.to_str()) != Some("yaml") {
                continue;
            }
            let name = f
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            match fs::read_to_string(&f)
                .map_err(anyhow::Error::from)
                .and_then(|s| Pipeline::parse(&s).map_err(anyhow::Error::from))
            {
                Ok(p) => out.push(json!({ "name": name, "delivers": delivery_line(&name, &p) })),
                Err(e) => {
                    out.push(json!({ "name": name, "problem": format!("can't be read: {e}") }))
                }
            }
        }
    } else {
        let delivery = if row.settings.ask_before_push {
            templates::delivery_with_approve_push()
        } else {
            templates::DELIVERY.to_string()
        };
        if let Ok(p) = Pipeline::parse(&delivery) {
            out.push(json!({ "name": "delivery", "delivers": delivery_line("delivery", &p) }));
        }
    }
    out
}

/// A setting and where it comes from.
fn setting(v: Value, from_file: bool) -> Value {
    json!({ "value": v, "from": if from_file { "file" } else { "registry" } })
}

/// One repository as `project_read` shows it. A repository with a
/// settings file runs on the file alone; without one, on the registry.
fn read_repo(row: &RepoRow) -> Value {
    let file = file_settings(&row.path).map(|(f, _)| f);
    let config = file.as_ref().and_then(|f| {
        fs::read_to_string(f)
            .ok()
            .and_then(|s| crate::project::ProjectConfig::parse(&s).ok())
    });
    let s = &row.settings;
    let (
        github,
        base,
        pipeline,
        test,
        setup,
        setup_secrets,
        profiles,
        pr_title,
        act_on,
        labels,
        assignees,
    ) = match &config {
        Some(c) => (
            json!(c.github_repo.clone().or(row.github_repo.clone())),
            json!(c.base_branch),
            json!(c.default_pipeline),
            json!(c.test_cmd),
            json!(c.setup_cmd),
            json!(c.setup_secrets),
            json!(c.test_profiles),
            json!(c.pr_title),
            json!(c.act_on_comments_from),
            json!(c.pr_labels),
            json!(crate::pr_assignees::wanted(c.pr_assignees.as_deref())),
        ),
        None => (
            json!(row.github_repo),
            json!(row.base_branch),
            json!(
                s.default_pipeline
                    .clone()
                    .unwrap_or_else(|| "delivery".to_string())
            ),
            json!(s.test_cmd),
            json!(s.setup_cmd),
            json!(s.setup_secrets),
            json!(s.test_profiles),
            json!(s.pr_title),
            json!(s.act_on_comments_from),
            json!(s.pr_labels),
            json!(crate::pr_assignees::wanted(s.pr_assignees.as_deref())),
        ),
    };
    let f = config.is_some();
    let mut problems = Vec::new();
    if let Some(check) = crate::doctor::repo_problem(row, &row.name) {
        problems.push(json!(check.what));
    }
    if file.is_some() && config.is_none() {
        problems.push(json!(
            "its settings file can't be read; `eom validate` says why"
        ));
    }
    if row.description.trim().is_empty() {
        problems.push(json!(
            "it has no description: ask the person for one and set it with repo_update"
        ));
    }
    let mut v = json!({
        "name": row.name,
        "description": row.description,
        "path": row.path,
        "settings_file": file,
        "github_repo": setting(github, f),
        "base_branch": setting(base, f),
        "default_pipeline": setting(pipeline, f),
        "test_cmd": setting(test, f),
        "setup_cmd": setting(setup, f),
        "setup_secrets": setting(setup_secrets, f),
        "test_profiles": setting(profiles, f),
        "pr_title": setting(pr_title, f),
        "act_on_comments_from": setting(act_on, f),
        "pr_labels": setting(labels, f),
        "pr_assignees": setting(assignees, f),
        "secret_patterns": {
            "file": config.as_ref().map(|c| &c.secret_patterns),
            "this_computer": s.secret_patterns,
        },
        "pipelines": pipelines(row, f),
        "problems": problems,
    });
    if !f {
        v["ask_before_push"] = json!(s.ask_before_push);
        v["no_sandbox"] = json!(s.no_sandbox);
    }
    // The person's own list, kept in the registry whether or not the
    // repository has eom/.
    v["reviewers"] = match &s.reviewers {
        Some(r) => json!(r),
        None => json!(null),
    };
    if s.reviewers.is_none() {
        v["reviewers_note"] = json!(
            "Nobody has said who reviews this repository's pull requests yet; EO Mini asks the person when it opens the first one. Ask them earlier if you can, and set it with repo_update (reviewers; [] for nobody)."
        );
    }
    v
}

/// One project, with each repository's settings, pipelines and problems.
pub fn read(id_or_name: &str) -> Result<Value> {
    let reg = Registry::open_read_only()?
        .ok_or_else(|| anyhow!("no EO Mini project is registered yet"))?;
    let p = project_of(&reg, id_or_name)?;
    let repos: Vec<Value> = reg.repos(&p.id)?.iter().map(read_repo).collect();
    let mut problems = Vec::new();
    if p.description.trim().is_empty() {
        problems.push(
            "the project has no description: ask the person for one and set it with project_update",
        );
    }
    if repos.is_empty() {
        problems.push("the project has no repositories yet: add one with repo_add");
    }
    Ok(json!({
        "id": p.id,
        "name": p.name,
        "description": p.description,
        "key_prefix": p.key_prefix,
        "worktree_folder": worktree_folder(&p).ok(),
        "home_folders": p.home_folders,
        "repos": repos,
        "branch_prefixes": crate::branches::show(Some(&p.id))?,
        "problems": problems,
    }))
}

/// Adds a project with a new, empty store.
pub fn create(new: &NewProject, q: Option<&str>, channel: Channel) -> Result<ProjectRow> {
    let q = quote(q, channel)?;
    let reg = registry()?;
    let id = ids::random_id("p_", 16);
    let store_dir = paths::projects_dir()?.join(&id);
    let p = reg.create_project(&id, new, &store_dir)?;
    let made = (|| -> Result<()> {
        let store = Store::create(&store_dir.join("store.db"))?;
        store.set_meta("project_id", &id)?;
        store.set_meta("created_at", &ids::now_ms().to_string())?;
        Ok(())
    })();
    if let Err(e) = made {
        let _ = reg.delete_empty_project(&id);
        return Err(e.context("can't make the project's store"));
    }
    reg.log_change(
        Some(&p.id),
        "project_create",
        &json!({ "name": p.name, "key_prefix": p.key_prefix, "description": p.description }),
        q.as_deref(),
        channel.name(),
    )?;
    Ok(p)
}

pub fn update(
    project: &str,
    c: &ProjectChanges,
    q: Option<&str>,
    channel: Channel,
) -> Result<ProjectRow> {
    let q = quote(q, channel)?;
    let reg = registry()?;
    let p = project_of(&reg, project)?;
    let row = reg.update_project(&p.id, c)?;
    reg.log_change(
        Some(&p.id),
        "project_update",
        &serde_json::to_value(c)?,
        q.as_deref(),
        channel.name(),
    )?;
    Ok(row)
}

/// Adds a repository, reading `origin` where no GitHub repository is given.
pub fn add_repo(
    project: &str,
    new: &NewRepo,
    q: Option<&str>,
    channel: Channel,
) -> Result<(ProjectRow, RepoRow)> {
    let q = quote(q, channel)?;
    let reg = registry()?;
    let p = project_of(&reg, project)?;
    let mut new = new.clone();
    let repo = Repo::discover(&new.path)
        .with_context(|| format!("{} isn't a git repository", new.path.display()))?;
    if new.name.trim().is_empty() {
        let top = repo.main_toplevel.clone().unwrap_or(repo.toplevel.clone());
        new.name = top
            .file_name()
            .map(|n| crate::registry::repo_name_from(&n.to_string_lossy()))
            .unwrap_or_else(|| "repo".to_string());
    }
    if new
        .github_repo
        .as_deref()
        .is_none_or(|g| g.trim().is_empty())
    {
        new.github_repo = crate::github::origin_slug(&repo);
    }
    let row = reg.add_repo(&p.id, &new)?;
    reg.log_change(
        Some(&p.id),
        "repo_add",
        &json!({
            "name": row.name,
            "path": row.path,
            "description": row.description,
            "github_repo": row.github_repo,
            "base_branch": row.base_branch,
            "settings": row.settings,
        }),
        q.as_deref(),
        channel.name(),
    )?;
    Ok((p, row))
}

pub fn update_repo(
    project: &str,
    name: &str,
    c: &RepoChanges,
    q: Option<&str>,
    channel: Channel,
) -> Result<RepoRow> {
    let q = quote(q, channel)?;
    let reg = registry()?;
    let p = project_of(&reg, project)?;
    let row = reg
        .repo(&p.id, name)?
        .ok_or_else(|| anyhow!("the project {} has no repository named {name}", p.name))?;
    if let Some((file, _)) = file_settings(&row.path) {
        let asked = c.file_settings();
        if !asked.is_empty() {
            bail!(
                "the repository {name} keeps its settings in {}, so change {} there and commit it",
                file.display(),
                asked.join(", ")
            );
        }
    }
    let new = reg.update_repo(&p.id, name, c)?;
    reg.log_change(
        Some(&p.id),
        "repo_update",
        &json!({ "repo": name, "changes": c }),
        q.as_deref(),
        channel.name(),
    )?;
    Ok(new)
}

pub fn remove_repo(project: &str, name: &str, q: Option<&str>, channel: Channel) -> Result<()> {
    let q = quote(q, channel)?;
    let reg = registry()?;
    let p = project_of(&reg, project)?;
    let repos = reg.repos(&p.id)?;
    let Some(pos) = repos.iter().position(|r| r.name == name) else {
        bail!("the project {} has no repository named {name}", p.name);
    };
    let store = p.store_dir.join("store.db");
    if store.exists() {
        let s = Store::open_read_only(&store)?;
        let open = s.open_keys_in_repo(name, pos == 0)?;
        if !open.is_empty() {
            bail!(
                "the repository {name} has items still open or cleaning up ({}); finish or cancel them, and let their cleanup run, first",
                open.join(", ")
            );
        }
    }
    reg.remove_repo(&p.id, name)?;
    reg.log_change(
        Some(&p.id),
        "repo_remove",
        &json!({ "repo": name, "path": repos[pos].path }),
        q.as_deref(),
        channel.name(),
    )?;
    Ok(())
}
