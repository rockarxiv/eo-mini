//! `eom doctor`: checks the setup and says what to fix. Each slice adds its own checks.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::claude;
use crate::commands;
use crate::contract::CONTRACT;
use crate::init;
use crate::paths;
use crate::project::{EOM_DIR, Found, Project};
use crate::store::{Compat, SCHEMA_VERSION, Store};
use crate::validate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub level: Level,
    pub what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

fn ok(what: impl Into<String>) -> Check {
    Check {
        level: Level::Ok,
        what: what.into(),
        fix: None,
    }
}

fn warn(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        level: Level::Warn,
        what: what.into(),
        fix: Some(fix.into()),
    }
}

fn fail(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        level: Level::Fail,
        what: what.into(),
        fix: Some(fix.into()),
    }
}

/// Runs every check that applies where `dir` is.
pub fn run(dir: &Path) -> Vec<Check> {
    let mut checks = vec![ok(commands::version_line())];

    // The binary the plugin's shim will run.
    match paths::recorded_binary() {
        Ok(Some(p)) if p.is_file() => {
            let me = std::env::current_exe()
                .ok()
                .and_then(|e| crate::paths::canonical(e).ok());
            let recorded = crate::paths::canonical(&p).ok();
            if me.is_some() && me == recorded {
                checks.push(ok(format!(
                    "eom install recorded this binary ({})",
                    p.display()
                )));
            } else {
                checks.push(warn(
                    format!("eom install recorded another binary ({})", p.display()),
                    "Run `eom install` with the binary you want the plugin to use.",
                ));
            }
        }
        Ok(Some(p)) => checks.push(fail(
            format!("eom install recorded {}, which is gone", p.display()),
            "Run `eom install` again.",
        )),
        Ok(None) => checks.push(fail(
            "eom install hasn't recorded a binary yet",
            "Run `eom install`.",
        )),
        Err(e) => checks.push(fail(
            format!("can't read the install record: {e:#}"),
            "Check the config folder.",
        )),
    }

    tray_check(&mut checks);
    plugin_checks(&mut checks);
    claude_version_checks(&mut checks);

    match crate::git::version() {
        Some(v) => checks.push(ok(v)),
        None => checks.push(fail("git can't be run", "Install git.")),
    }
    match quick_output("gh", &["--version"]) {
        Some(v) => checks.push(ok(format!(
            "{} (eom self-update downloads releases with it)",
            v.lines().next().unwrap_or("gh").trim()
        ))),
        None => checks.push(warn(
            "the GitHub CLI (gh) isn't installed, so `eom self-update` can't download releases",
            "Install gh and run `gh auth login`, or update by building from source.",
        )),
    }
    sandbox_checks(&mut checks);
    registry_checks(&mut checks);

    match Project::find(dir) {
        Found::NotARepo(_) => {
            checks.push(ok("Not in a git repository, so no project checks"));
        }
        Found::NotSetUp(r) => checks.push(warn(
            format!("{} isn't set up for EO Mini", r.toplevel.display()),
            "Run `eom init` here if you want items in this repository.",
        )),
        Found::Broken(_, file, e) => checks.push(fail(
            format!("can't read {}: {e}", file.display()),
            "Fix the file, then run `eom validate`.",
        )),
        Found::Project(p) => project_checks(&p, &mut checks),
    }
    checks
}

/// Whether the tray beside eom, if there is one, is of eom's own version: it
/// reads the same stores, and an older one can misread a newer store.
fn tray_check(checks: &mut Vec<Check>) {
    let Some(tray) = crate::update::installed_binary()
        .ok()
        .and_then(|eom| crate::tray::beside(&eom))
    else {
        return;
    };
    let at = tray.display();
    let said = quick_output(&tray.to_string_lossy(), &["--version"]);
    let version = said.as_deref().and_then(|v| v.trim().split(' ').nth(1));
    checks.push(match version {
        Some(v) if v == crate::VERSION => ok(format!("the tray ({at}) is this eom's version")),
        Some(v) => warn(
            format!("the tray ({at}) is {v}, and this eom is {}", crate::VERSION),
            "Run `eom self-update`, which updates the tray too, or build it at eom's version (INSTALL.md, step 3c).",
        ),
        None => warn(
            format!("the tray ({at}) doesn't run"),
            "Run it with `--version` to see why.",
        ),
    });
}

/// Whether every registered repository is still where the registry says,
/// the same repository, with the GitHub remote it had (phase 6).
fn registry_checks(checks: &mut Vec<Check>) {
    let reg = match crate::registry::Registry::open_read_only() {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(e) => {
            checks.push(fail(
                format!("can't read EO Mini's project registry: {e:#}"),
                "Check the data folder, then run `eom migrate`.",
            ));
            return;
        }
    };
    let projects = match reg.projects() {
        Ok(p) => p,
        Err(e) => {
            checks.push(fail(
                format!("can't read EO Mini's project registry: {e:#}"),
                "Check the data folder, then run `eom migrate`.",
            ));
            return;
        }
    };
    let mut repos = 0;
    let mut problems = 0;
    for p in &projects {
        for r in reg.repos(&p.id).unwrap_or_default() {
            repos += 1;
            let name = format!("{} in the project {}", r.name, p.name);
            if let Some(c) = repo_problem(&r, &name) {
                problems += 1;
                checks.push(c);
            }
        }
    }
    if problems == 0 {
        checks.push(ok(format!(
            "{} registered {} with {} {}, each where the registry says",
            projects.len(),
            if projects.len() == 1 {
                "project"
            } else {
                "projects"
            },
            repos,
            if repos == 1 {
                "repository"
            } else {
                "repositories"
            },
        )));
    }
}

pub fn repo_problem(r: &crate::registry::RepoRow, name: &str) -> Option<Check> {
    if !r.path.exists() {
        return Some(warn(
            format!("the repository {name} is gone from {}", r.path.display()),
            "Put the checkout back at that path; its items can't run until then.",
        ));
    }
    let repo = match crate::git::Repo::discover(&r.path) {
        Ok(repo) => repo,
        Err(_) => {
            return Some(warn(
                format!(
                    "{} (the repository {name}) is no git repository now",
                    r.path.display()
                ),
                "Put the checkout back at that path; its items can't run until then.",
            ));
        }
    };
    if crate::registry::key(&repo.common_dir) != r.common_dir.to_string_lossy() {
        return Some(warn(
            format!(
                "{} (the repository {name}) is another clone now",
                r.path.display()
            ),
            "Put the original checkout back at that path; the project's store belongs to it.",
        ));
    }
    if let (Some(want), Some(have)) = (&r.github_repo, crate::github::origin_slug(&repo))
        && !want.eq_ignore_ascii_case(&have)
    {
        return Some(warn(
            format!("origin of the repository {name} points at {have}, but the project has {want}"),
            "Point origin back at the project's GitHub repository, or change github_repo in its settings.",
        ));
    }
    None
}

/// Whether the verify sandbox can start on this machine (plan §4).
fn sandbox_checks(checks: &mut Vec<Check>) {
    if cfg!(windows) {
        checks.push(warn(
            crate::sandbox::NONE_ON_WINDOWS,
            crate::sandbox::NONE_ON_WINDOWS_FIX,
        ));
        return;
    }
    match crate::sandbox::tool() {
        Err(e) => checks.push(fail(
            format!("the verify sandbox can't run: {e:#}"),
            "Install it, or set `verify.sandbox: false` in eom/project.yaml to run tests without one, on code an agent wrote.",
        )),
        Ok(tool) => {
            let name = match tool {
                crate::sandbox::Tool::Bwrap(_) => "bwrap",
                crate::sandbox::Tool::SandboxExec(_) => "sandbox-exec",
            };
            let dir = std::env::temp_dir().join(crate::ids::random_id("eom-probe-", 10));
            let probe = crate::sandbox::probe(&dir);
            let _ = fs::remove_dir_all(&dir);
            match probe {
                Ok(()) => checks.push(ok(format!(
                    "The verify sandbox ({name}) starts: setup and tests run in it, without your home folder and, for tests, without the network"
                ))),
                Err(e) => checks.push(fail(
                    format!("{e:#}"),
                    "Fix the sandbox, or set `verify.sandbox: false` in eom/project.yaml to run tests without one, on code an agent wrote.",
                )),
            }
        }
    }
}

/// The skills and MCP servers eom/ gives the worker agents: the project's
/// own Claude Code agents that carry them, and, where Codex is set up, the
/// servers and skills Codex would have to give its workers.
fn agent_extras_checks(p: &Project, checks: &mut Vec<Check>) {
    let top = &p.repo.toplevel;
    let roles = crate::roles::in_tree(&p.eom_dir);
    let wanted = crate::agents::claude_files(&p.config, &roles);
    let st = crate::agents::claude_state(top, &wanted);
    if !st.ok() {
        let mut what = Vec::new();
        if !st.missing.is_empty() {
            what.push(format!("missing: {}", st.missing.join(", ")));
        }
        if !st.stale.is_empty() {
            what.push(format!("out of date with eom/: {}", st.stale.join(", ")));
        }
        if !st.leftover.is_empty() {
            what.push(format!(
                "no longer called for by eom/: {}",
                st.leftover.join(", ")
            ));
        }
        if !what.is_empty() {
            checks.push(warn(
                format!(
                    "The project's own Claude Code worker agents in {} don't match the skills and MCP servers eom/ gives the roles ({})",
                    crate::agents::CLAUDE_DIR,
                    what.join("; ")
                ),
                "Run `eom install --agent claude` here, then start a new Claude Code session. Until then, workers on Claude Code go without those skills and MCP servers.",
            ));
        }
        if !st.theirs.is_empty() {
            checks.push(warn(
                format!(
                    "{} in {} is your own agent file, so EO Mini can't give it the skills and MCP servers eom/ names",
                    st.theirs.join(", "),
                    crate::agents::CLAUDE_DIR
                ),
                "Move it away, then run `eom install --agent claude`.",
            ));
        }
    } else if !wanted.is_empty() {
        checks.push(ok(format!(
            "The project's own Claude Code worker agents match the skills and MCP servers eom/ gives the roles ({})",
            wanted
                .iter()
                .map(|(r, _)| crate::agents::claude_name(r))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let codex = crate::codex::setup(top).any() || crate::codex::plugin_install().is_some();
    if codex {
        let (servers, skills) = crate::agents::codex_missing(top, &p.config, &roles);
        if !servers.is_empty() {
            checks.push(warn(
                format!(
                    "Codex has no MCP server called {} in {} or {}, and its workers get only the session's servers",
                    servers.join(", "),
                    crate::codex::CONFIG,
                    crate::codex::user_config().display()
                ),
                "Add each under [mcp_servers.<name>] in one of those files, or take it out of eom/. Nothing to do if you don't use Codex here.",
            ));
        }
        if !skills.is_empty() {
            checks.push(warn(
                format!(
                    "Codex can't find the skills {} in .agents/skills/ or your own skills folders",
                    skills.join(", ")
                ),
                "Put each skill's folder in .agents/skills/ (or ~/.agents/skills/). A skill from a Codex plugin doesn't reach EO Mini's Codex workers, which run with plugins off. Nothing to do if you don't use Codex here.",
            ));
        }
    }
}

/// EO Mini's Codex setup in the project's repository (slice 3.2), or
/// through the Codex plugin with the agents in the user's own Codex folder,
/// and whether its sandbox may write in the worktree folder (slice 6.4).
fn codex_checks(p: &Project, checks: &mut Vec<Check>) {
    let top = &p.repo.toplevel;
    let s = crate::codex::setup(top);
    let plugin = crate::codex::plugin_install();
    let plugin_on = plugin.as_ref().is_some_and(|p| p.enabled);
    if !s.any() && plugin.is_none() {
        if crate::codex::on_path("codex") {
            checks.push(warn(
                "Codex is installed, but EO Mini isn't set up for it, here or through its plugin",
                format!(
                    "Install the Codex plugin (`codex plugin marketplace add rockarxiv/eo-mini`, `codex plugin add {}@{}`) and run `eom install --agent codex --user` once, or run `eom install --agent codex` here. Nothing to do if you don't use Codex here.",
                    crate::codex::PLUGIN,
                    crate::codex::MARKETPLACE
                ),
            ));
        }
        return;
    }
    if let Some(pl) = &plugin {
        plugin_route_checks(pl, &s, checks);
    }
    // The repository's own setup: its MCP entry, agents and skills.
    let repo_route = s.server.is_some() || (!plugin_on && s.any());
    if repo_route {
        match &s.server {
            None => checks.push(fail(
                format!("{} has no `eom` MCP server, so Codex can't call EO Mini", crate::codex::CONFIG),
                "Run `eom install --agent codex`.",
            )),
            Some(e) if e.approval.as_deref() != Some(crate::codex::APPROVAL) => checks.push(warn(
                format!(
                    "Codex asks before each EO Mini tool call (default_tools_approval_mode is {})",
                    e.approval.as_deref().unwrap_or("not set")
                ),
                "Run `eom install --agent codex`, which sets it to \"auto\". A scheduled run fails on a tool that asks.",
            )),
            Some(e) => {
                checks.push(ok(format!(
                    "Codex starts `{}` as the eom MCP server, with its tools approved (auto)",
                    e.command.as_deref().unwrap_or("eom")
                )));
                if e.command.as_deref().unwrap_or("eom") == "eom" && !s.eom_on_path {
                    checks.push(warn(
                        "Codex starts `eom` from PATH, and it isn't on this shell's PATH",
                        "Add the folder eom is in (usually ~/.local/bin) to PATH, then start Codex again.",
                    ));
                }
            }
        }
        if let Some(e) = &s.server {
            let missing = crate::codex::missing_forwards(&e.env_vars);
            if !missing.is_empty() {
                checks.push(warn(
                    format!(
                        "{}'s `eom` entry doesn't ask Codex to pass on {}, so git under EO Mini may not reach your SSH or GPG agent",
                        crate::codex::CONFIG,
                        missing.join(", ")
                    ),
                    "Run `eom install --agent codex`, which adds them to its env_vars, then start a new Codex chat.",
                ));
            }
        }
        if s.missing.is_empty() && s.stale.is_empty() {
            checks.push(ok("Codex's EO Mini agents and skills match this eom"));
        } else {
            let mut what = Vec::new();
            if !s.missing.is_empty() {
                what.push(format!("missing: {}", s.missing.join(", ")));
            }
            if !s.stale.is_empty() {
                what.push(format!("not what this eom ships: {}", s.stale.join(", ")));
            }
            checks.push(warn(
                format!(
                    "Codex's EO Mini files are out of date ({})",
                    what.join("; ")
                ),
                "Run `eom install --agent codex` and commit the files.",
            ));
        }
        if s.trusted {
            checks.push(ok(
                "Codex trusts this repository, so it reads its .codex/config.toml",
            ));
        } else {
            checks.push(warn(
                format!(
                    "Codex doesn't trust {} (per {}), so it won't read its .codex/config.toml",
                    top.display(),
                    crate::codex::user_config().display()
                ),
                "Open the folder in Codex and trust it when asked.",
            ));
        }
    }
    let (worktrees, _) = claude::Worktrees::of(p);
    if worktrees.per_repo {
        match crate::codex::folder_allowed(top, &worktrees.folder) {
            Some(f) => checks.push(ok(format!(
                "Codex's sandbox may write in the worktree folder {} ({})",
                worktrees.folder.display(),
                f.display()
            ))),
            None => checks.push(warn(
                format!(
                    "Codex's sandbox can't write in the worktree folder {}, so its workers can't edit item worktrees",
                    worktrees.folder.display()
                ),
                format!(
                    "With the person's yes, run `{}`, which adds it to writable_roots in their Codex config.",
                    if plugin_on && s.server.is_none() {
                        "eom install --agent codex --user --allow-worktree-folder"
                    } else {
                        "eom install --agent codex --allow-worktree-folder"
                    }
                ),
            )),
        }
    }
}

/// The Codex plugin: switched on, its copy's skills, the `eom` it starts,
/// and the agents it can't carry, in the user's own Codex folder.
fn plugin_route_checks(
    pl: &crate::codex::PluginInstall,
    s: &crate::codex::Setup,
    checks: &mut Vec<Check>,
) {
    if !pl.enabled {
        checks.push(warn(
            format!("Codex's EO Mini plugin ({}) is switched off", pl.key),
            "Switch it on in Codex's plugin settings, then start a new chat. Nothing to do if you set Codex up per repository instead.",
        ));
        return;
    }
    if s.server.is_some() {
        checks.push(warn(
            format!(
                "Codex gets EO Mini both from its plugin ({}) and from this repository's {}",
                pl.key,
                crate::codex::CONFIG
            ),
            format!(
                "Keep one: remove the `eom` entry from {} (and the EO Mini files in .codex/agents/ and .agents/skills/), or uninstall the plugin with `codex plugin remove {}`.",
                crate::codex::CONFIG,
                pl.key
            ),
        ));
    } else {
        checks.push(ok(format!(
            "Codex's EO Mini plugin ({}) is installed; it starts `eom` from PATH as its MCP server",
            pl.key
        )));
        if !s.eom_on_path {
            checks.push(warn(
                "Codex starts `eom` from PATH, and it isn't on this shell's PATH",
                "Add the folder eom is in (usually ~/.local/bin) to PATH, then start Codex again.",
            ));
        }
    }
    if !pl.cached.is_empty()
        && !pl
            .cached
            .iter()
            .any(|c| crate::codex::plugin_skills_match(c))
    {
        checks.push(warn(
            "The Codex plugin's skills aren't the ones this eom ships",
            format!(
                "Update the plugin: `codex plugin marketplace upgrade {}`, then `codex plugin add {}`, and start a new chat.",
                crate::codex::MARKETPLACE,
                pl.key
            ),
        ));
    }
    let stale_env = pl
        .cached
        .iter()
        .filter_map(|c| crate::codex::plugin_env_vars(c))
        .all(|names| !crate::codex::missing_forwards(&names).is_empty());
    if !pl.cached.is_empty() && stale_env {
        checks.push(warn(
            "The Codex plugin doesn't ask Codex to pass SSH_AUTH_SOCK and the other variables git needs on to `eom mcp`, so EO Mini may not reach your SSH or GPG agent",
            format!(
                "Update the plugin: `codex plugin marketplace upgrade {}`, then `codex plugin add {}`, and start a new chat.",
                crate::codex::MARKETPLACE,
                pl.key
            ),
        ));
    }
    if s.server.is_some() {
        // The repository's own setup, agents included, is checked with it.
        return;
    }
    // Agents committed in the repository serve too; else they must be the user's own.
    let repo_agents = crate::codex::agent_files().all(|(n, _)| {
        let rel = format!(".codex/agents/{n}");
        !s.missing.contains(&rel) && !s.stale.contains(&rel)
    });
    if repo_agents {
        checks.push(ok(
            "Codex's EO Mini agents in this repository match this eom",
        ));
        return;
    }
    let (missing, stale) = crate::codex::user_agents();
    let dir = crate::codex::user_agents_dir();
    if missing.is_empty() && stale.is_empty() {
        checks.push(ok(format!(
            "Codex's EO Mini agents in {} match this eom",
            dir.display()
        )));
    } else {
        let mut what = Vec::new();
        if !missing.is_empty() {
            what.push(format!("missing: {}", missing.join(", ")));
        }
        if !stale.is_empty() {
            what.push(format!("not what this eom ships: {}", stale.join(", ")));
        }
        checks.push(warn(
            format!(
                "Codex's EO Mini agents in {} are out of date ({}), and the plugin can't bring them",
                dir.display(),
                what.join("; ")
            ),
            "Run `eom install --agent codex --user`, once for this machine.",
        ));
    }
}

fn project_checks(p: &Project, checks: &mut Vec<Check>) {
    checks.push(ok(format!(
        "Project {} in {}",
        p.config.project_id,
        p.repo.toplevel.display()
    )));
    // A repository the registry holds the settings for needs no eom/.
    let shipped = p.runs_shipped();
    let name = p.home_repo().name;
    if !p.config.verify.sandbox {
        checks.push(if shipped {
            warn(
                "This repository runs setup and tests without the verify sandbox, on code an agent wrote",
                format!("Run `eom repo update {name} --no-sandbox false` once `eom doctor` shows the sandbox starts."),
            )
        } else {
            warn(
                "This project runs setup and tests without the verify sandbox (`verify.sandbox: false`), on code an agent wrote",
                "Turn it back on in eom/project.yaml once `eom doctor` shows the sandbox starts.",
            )
        });
    }

    validation_check(p, shipped, checks);

    script_checks(p, checks);
    setup_secrets_check(p, checks);
    agent_extras_checks(p, checks);

    match p.store_path() {
        Err(e) => checks.push(fail(format!("{e:#}"), "Check the data folder.")),
        Ok(path) if !path.exists() => checks.push(fail(
            format!("no store at {}", path.display()),
            "Run `eom init` again to create it.",
        )),
        Ok(path) => match Store::open_read_only(&path).and_then(|s| s.compat()) {
            Ok(Compat::Current) => {
                checks.push(ok(format!(
                    "Store at schema {SCHEMA_VERSION} ({})",
                    path.display()
                )));
                job_checks(&path, checks);
                order_checks(&path, checks);
                codex_checks(p, checks);
                host_checks(&path, checks);
                ssh_agent_checks(p, &path, checks);
                tick_checks(&path, &p.repo.toplevel, checks);
            }
            Ok(Compat::NeedsMigration { from }) => checks.push(fail(
                format!("the store is at schema {from}; this eom needs {SCHEMA_VERSION}"),
                "Run `eom migrate`.",
            )),
            Ok(Compat::NewerCompatible { version }) => checks.push(warn(
                format!("the store is at schema {version}, newer than this eom"),
                "Update eom when you can; this one still works with it.",
            )),
            Ok(Compat::NewerIncompatible { version, contract }) => checks.push(fail(
                format!(
                    "the store was written by a newer eom (schema {version}, contract {contract})"
                ),
                "Update eom, then restart the agent session.",
            )),
            Err(e) => checks.push(fail(
                format!("can't open the store: {e:#}"),
                "Check the data folder.",
            )),
        },
    }

    forge_checks(p, checks);

    let default = &p.config.default_pipeline;
    if !shipped
        && !p
            .eom_dir
            .join("pipelines")
            .join(format!("{default}.yaml"))
            .is_file()
    {
        checks.push(warn(
            format!("eom/pipelines/{default}.yaml, the default pipeline, is missing"),
            "Run `eom init` again to add it, then commit eom/.",
        ));
    }
    let behind = pipelines_behind(&p.eom_dir.join("pipelines"));
    if !behind.is_empty() || default == "minimal" {
        let mut what = behind;
        if default == "minimal" {
            what.push("new items use minimal, which EO Mini no longer ships and which never opens a pull request".to_string());
        }
        checks.push(warn(
            format!("eom/ is older than this EO Mini: {}", what.join("; ")),
            "Ask your agent to update EO Mini's files in eom/: its eom-update skill merges the new version in and keeps your own changes. `eom template show pipelines/delivery.yaml` prints what this EO Mini ships.",
        ));
    }

    let top = p
        .repo
        .main_toplevel
        .clone()
        .unwrap_or(p.repo.toplevel.clone());
    let cutoff = crate::ids::now_ms() / 1000 - crate::gc::ARCHIVE_DAYS * 24 * 3600;
    let old = crate::engine::archives(&p.repo.common_dir, &top)
        .into_iter()
        .filter(|(_, t)| *t < cutoff)
        .count();
    if old > 0 {
        checks.push(warn(
            format!(
                "{old} archive(s) under refs/eom/archive/ are older than {} days",
                crate::gc::ARCHIVE_DAYS
            ),
            "Run `eom gc` to prune them.",
        ));
    }

    permission_checks(p, checks);
    monitor_checks(p, checks);

    if init::exclude_present(&p.repo) {
        checks.push(ok(".eom/ is excluded from git"));
    } else if shipped {
        checks.push(ok(
            ".eom/ isn't excluded from git yet; the first item here sees to it",
        ));
    } else {
        checks.push(fail(
            ".eom/ isn't excluded from git, so item worktrees would show as untracked",
            "Run `eom init` again; it adds /.eom/ to .git/info/exclude.",
        ));
    }

    if !shipped {
        committed_check(p, checks);
    }
    timer_checks(p, checks);
}

/// Whether the rules the project's items run on are in order: its `eom/`,
/// or the shipped pipelines on the registry's settings.
fn validation_check(p: &Project, shipped: bool, checks: &mut Vec<Check>) {
    let place = if shipped {
        "the settings EO Mini keeps for this repository"
    } else {
        "eom/"
    };
    let report = match validate::validate_project(p) {
        Ok(r) => r,
        Err(e) => {
            checks.push(fail(
                format!("can't check {place}: {e:#}"),
                "Run `eom validate`.",
            ));
            return;
        }
    };
    let errors = report.errors().count();
    let warnings = report.findings.len() - errors;
    if errors > 0 {
        checks.push(fail(
            format!("eom validate finds {errors} error(s) in {place}"),
            "Run `eom validate` to see them.",
        ));
    } else if warnings > 0 {
        checks.push(warn(
            format!("eom validate finds {warnings} warning(s) in {place}"),
            "Run `eom validate` to see them.",
        ));
    } else if !shipped {
        checks.push(ok("eom/ validates"));
    }
    if !shipped {
        return;
    }
    if crate::project::eom_kept_out_of_git(&p.repo, EOM_DIR) {
        checks.push(warn(
            "git ignores eom/ here, but there is no eom/, so items run the shipped pipelines on the settings EO Mini keeps for this repository",
            "If eom/ went missing, put it back. If you don't want one, take eom/ out of .gitignore or .git/info/exclude.",
        ));
    } else if let Some(note) = report.note {
        checks.push(ok(note));
    }
}

/// Whether the rules in `eom/` are committed, so items start from them.
fn committed_check(p: &Project, checks: &mut Vec<Check>) {
    let rel = p
        .eom_dir
        .strip_prefix(&p.repo.toplevel)
        .map(|r| r.to_string_lossy().to_string())
        .unwrap_or_else(|_| EOM_DIR.to_string());
    if crate::project::eom_kept_out_of_git(&p.repo, &rel) {
        checks.push(ok(
            "eom/ is kept out of git on purpose (ignored), so items take their rules from the working tree",
        ));
    } else if !crate::project::settings_tracked(&p.repo, &rel) {
        checks.push(warn(
            "eom/ isn't committed yet, so items would take their rules from the working tree",
            "Commit eom/.",
        ));
    } else if !p.repo.uncommitted(&rel).is_empty() {
        checks.push(warn(
            "eom/ has uncommitted changes; new items use the committed rules",
            "Commit eom/ when the changes are ready.",
        ));
    }
}

/// The OS timer, if this project has one (slice 2.6): what it runs, whether
/// notifications can show, and a dry-run push from its environment.
fn timer_checks(p: &Project, checks: &mut Vec<Check>) {
    let status = match crate::timer::status() {
        Ok(s) => s,
        Err(e) => {
            checks.push(warn(
                format!("can't look for the timer: {e:#}"),
                "Check your home folder.",
            ));
            return;
        }
    };
    for note in &status.notes {
        checks.push(warn(note, "Check `eom timer status`."));
    }
    if !status.installed {
        checks.push(ok(
            "No OS timer is installed. Use `eom timer install` for global background checks.",
        ));
        return;
    }
    if let Some(last) = &status.last_poll {
        checks.push(ok(format!(
            "Last global poll finished at {}",
            last.finished_at
        )));
    }
    let included = status.projects.iter().filter(|p| p.enabled).count();
    checks.push(ok(format!(
        "The global timer covers {included} of {} registered projects",
        status.projects.len()
    )));
    if !status
        .projects
        .iter()
        .any(|row| row.id == p.id() && row.enabled)
    {
        checks.push(ok(format!("This project is excluded from global polling. Use `eom timer enable --project {}` to include it.", p.id())));
        return;
    }
    let text = fs::read_to_string(&status.files[0]).unwrap_or_default();
    match crate::timer::recorded_bin(&text) {
        Some(bin) if bin.is_file() => checks.push(ok(format!(
            "The OS timer {} runs {} every 10 minutes",
            status.name,
            bin.display()
        ))),
        Some(bin) => checks.push(fail(
            format!("The OS timer runs {}, which is gone", bin.display()),
            "Run `eom timer install` again.",
        )),
        None => checks.push(warn(
            format!("can't read what the OS timer {} runs", status.name),
            "Run `eom timer install` again.",
        )),
    }
    if crate::poll::notifier().is_none() {
        checks.push(warn(
            "The timer can't show notifications: no notify-send (or osascript on macOS) on PATH",
            "Install libnotify's notify-send.",
        ));
    }
    // A push from the timer's environment: its PATH and what the OS
    // gives it, nothing this shell added.
    let path = crate::timer::recorded_path(&text);
    if p.repo.config("remote.origin.url").is_none() {
        return;
    }
    let mut cmd = std::process::Command::new("git");
    cmd.env_clear()
        .current_dir(&p.repo.toplevel)
        .args([
            "push",
            "--dry-run",
            "--quiet",
            "origin",
            &format!(
                "refs/remotes/origin/{b}:refs/heads/{b}",
                b = p.config.base_branch
            ),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd.envs(crate::timer::environment(path.as_deref(), |k| {
        std::env::var_os(k)
    }));
    // The timer's eom looks for the SSH agent the same way (ssh_agent.rs).
    if let Some(sock) = crate::ssh_agent::lookup() {
        cmd.env(crate::ssh_agent::VAR, sock);
    }
    match cmd.output() {
        Ok(o) if o.status.success() => checks.push(ok(
            "A dry-run push to origin works from the timer's environment",
        )),
        Ok(o) => checks.push(warn(
            format!(
                "A dry-run push to origin fails from the timer's environment: {}",
                String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("no message").trim()
            ),
            "Check `gh auth status` and that git finds its credential helper with the PATH the timer recorded; run `eom timer install` again from a shell where `git push` works.",
        )),
        Err(e) => checks.push(warn(
            format!("can't run git with the timer's PATH: {e}"),
            "Run `eom timer install` again from a shell where git is on PATH.",
        )),
    }
}

/// The Claude Code plugin and the contracts its shim passes (slice 5).
/// The oldest Claude Code that runs plugin monitors, which wake lines need (§11).
pub const MONITORS_SINCE: (u32, u32, u32) = (2, 1, 105);

/// Runs a program and returns its stdout, giving up after a few seconds.
/// Which forge the project's pull requests go to, and, for one other than
/// GitHub, whether its CLI is installed (gh is checked for every machine).
fn forge_checks(p: &Project, checks: &mut Vec<Check>) {
    use crate::shipped::forge::Kind;
    let Some(remote) = crate::shipped::forge::Remote::for_repo(&p.config, &p.repo) else {
        checks.push(warn(
            "the delivery scripts can't tell which forge this project's pull requests go to",
            "Add an `origin` remote on GitHub or GitLab, or set `forge: {kind, host, repo}` in eom/project.yaml.",
        ));
        secret_patterns_check(p, None, checks);
        return;
    };
    if remote.kind == Kind::Github {
        checks.push(ok(format!("Pull requests go to {}", remote.describe())));
        pr_template_check(p, remote.kind, checks);
        pr_labels_check(p, &remote, checks);
        pr_assignees_check(p, &remote, checks);
        secret_patterns_check(p, Some(&remote), checks);
        return;
    }
    let cli = remote.kind.cli();
    let version = quick_output(cli, &["--version"]);
    let installed = version.is_some();
    match version {
        Some(v) => checks.push(ok(format!(
            "Merge requests go to {} ({})",
            remote.describe(),
            v.lines().next().unwrap_or(cli).trim()
        ))),
        None => checks.push(fail(
            format!(
                "{} isn't installed, so the delivery scripts can't reach {}",
                cli,
                remote.describe()
            ),
            format!(
                "Install the {} CLI ({cli}) and run `{cli} auth login --hostname {}`.",
                remote.kind.label(),
                remote.host
            ),
        )),
    }
    pr_template_check(p, remote.kind, checks);
    if installed {
        pr_labels_check(p, &remote, checks);
        pr_assignees_check(p, &remote, checks);
    }
    secret_patterns_check(p, installed.then_some(&remote), checks);
}

/// The person's own secret patterns an item of this repository is scanned for.
fn own_patterns(p: &Project) -> Vec<crate::secret_patterns::SecretPattern> {
    p.home_repo().secret_patterns(&p.config)
}

/// How many patterns of the person's own the secret scan runs, and whether
/// those in a committed `eom/` can be read by anyone.
fn secret_patterns_check(
    p: &Project,
    remote: Option<&crate::shipped::forge::Remote>,
    checks: &mut Vec<Check>,
) {
    let own = own_patterns(p);
    if own.is_empty() {
        return;
    }
    if let Err(e) = crate::secret_patterns::Compiled::new(&own) {
        checks.push(fail(
            format!("{e:#}"),
            "Fix the pattern in eom/, or with `eom repo update <name> --secret-pattern NAME=REGEX` if it's kept on this computer. Until then no commit here passes its checks.",
        ));
        return;
    }
    checks.push(ok(format!(
        "The secret scan looks for {} pattern(s) of your own too: {}",
        own.len(),
        own.iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )));
    let rel = p.eom_dir.file_name().map_or_else(
        || crate::project::EOM_DIR.to_string(),
        |n| n.to_string_lossy().to_string(),
    );
    if !p.config.secret_patterns.is_empty()
        && !crate::project::eom_kept_out_of_git(&p.repo, &rel)
        && remote
            .and_then(|r| r.open().ok())
            .is_some_and(|f| f.is_public().unwrap_or(false))
    {
        checks.push(warn(
            "This repository is public, so anyone can read the `secret_patterns` in its eom/",
            "A pattern for a token's format is usually fine there. One that spells out an internal name belongs on this computer: take it out of eom/ and add it with `eom repo update <name> --secret-pattern NAME=REGEX`.",
        ));
    }
}

/// Whether the forge has the labels in `pr_labels`, so a typo shows before
/// a pull request opens without its label. `eom validate`'s rules, which the
/// doctor runs too, cover what can't be a label at all.
fn pr_labels_check(p: &Project, remote: &crate::shipped::forge::Remote, checks: &mut Vec<Check>) {
    let wanted: Vec<String> = p
        .config
        .pr_labels
        .iter()
        .filter(|l| crate::pr_labels::problem(l).is_none())
        .cloned()
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(forge) = remote.open() else {
        return;
    };
    let word = remote.kind.pr_word();
    let labels = crate::pr_labels::Labels::look_up(&*forge, &wanted);
    if !labels.known.is_empty() {
        checks.push(ok(format!(
            "New {word}s get the labels {}",
            labels.known.join(", ")
        )));
    }
    for (label, why) in labels.left_off {
        checks.push(warn(
            format!("New {word}s open without the label `{label}` that `pr_labels` names"),
            why,
        ));
    }
}

/// Whom new pull requests are assigned to, so a name that can't be shows
/// before one opens. What can't be a username at all is `eom validate`'s. An
/// account that can't be told is only worth a word where the setting asks
/// for it: other checks say when nobody is signed in.
fn pr_assignees_check(
    p: &Project,
    remote: &crate::shipped::forge::Remote,
    checks: &mut Vec<Check>,
) {
    let setting = p.config.pr_assignees.as_deref();
    let wanted: Vec<String> = crate::pr_assignees::wanted(setting)
        .into_iter()
        .filter(|n| crate::pr_assignees::problem(n).is_none())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(forge) = remote.open() else {
        return;
    };
    let word = remote.kind.pr_word();
    let people = crate::pr_assignees::Assignees::look_up(&*forge, &wanted);
    if !people.known.is_empty() {
        checks.push(ok(format!(
            "New {word}s are assigned to {}",
            people.known.join(", ")
        )));
    }
    if setting.is_none() {
        return;
    }
    for (name, why) in people.left_off {
        checks.push(warn(
            format!("New {word}s open without the assignee `{name}` that `pr_assignees` names"),
            why,
        ));
    }
}

/// Which of the repository's own pull request templates the reviewer fills
/// in, as committed on the base branch; nothing when there is none.
fn pr_template_check(p: &Project, kind: crate::shipped::forge::Kind, checks: &mut Vec<Check>) {
    let top = p
        .repo
        .main_toplevel
        .clone()
        .unwrap_or(p.repo.toplevel.clone());
    // A pattern that can't be used is `eom validate`'s to report.
    let own = own_patterns(p);
    let own = crate::secret_patterns::Compiled::new(&own).unwrap_or_default();
    let found = crate::pr_template::find(&top, &p.config.base_branch, kind, &own);
    let word = kind.pr_word();
    match found.as_slice() {
        [] => {}
        [one] => checks.push(ok(format!(
            "New {word}s use the repository's template, {}: the reviewer fills it in",
            one.path
        ))),
        several => checks.push(ok(format!(
            "New {word}s use one of the repository's {} templates: the reviewer picks it and fills it in",
            several.len()
        ))),
    }
}

fn quick_output(prog: &str, args: &[&str]) -> Option<String> {
    let mut child = std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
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

/// The names of the secrets saved on this computer for the project.
fn stored_secrets(p: &Project) -> Vec<String> {
    p.store_path()
        .ok()
        .filter(|s| s.exists())
        .and_then(|s| Store::open_read_only(&s).ok())
        .and_then(|s| {
            let mut stmt = s.conn().prepare("SELECT name FROM secrets").ok()?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).ok()?;
            Some(rows.filter_map(|r| r.ok()).collect())
        })
        .unwrap_or_default()
}

/// Whether the secrets each repository's setup gets (`setup_secrets`) are
/// saved on this computer. Names that can't be one are `eom validate`'s.
fn setup_secrets_check(p: &Project, checks: &mut Vec<Check>) {
    let mut wanted: Vec<(String, Vec<String>)> = p
        .repo_rows()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| p.repo_ctx(Some(&r.name)).ok())
        .map(|c| (c.name, c.config.setup_secrets))
        .collect();
    if wanted.is_empty() {
        wanted.push((String::new(), p.config.setup_secrets.clone()));
    }
    let several = wanted.len() > 1;
    wanted.retain(|(_, names)| !names.is_empty());
    if wanted.is_empty() {
        return;
    }
    let stored = stored_secrets(p);
    for (repo, names) in wanted {
        let whose = if several {
            format!("The setup of {repo}")
        } else {
            "Setup".to_string()
        };
        let (saved, missing): (Vec<String>, Vec<String>) = names
            .into_iter()
            .filter(|n| crate::setup_secrets::problem(n).is_none())
            .partition(|n| stored.contains(n));
        if !saved.is_empty() {
            checks.push(ok(format!(
                "{whose} gets the saved secret(s) {}; the tests don't",
                saved.join(", ")
            )));
        }
        for n in missing {
            checks.push(warn(
                format!(
                    "{whose} needs the secret {n} (`setup_secrets`), which isn't saved on this computer, so no item's setup runs here"
                ),
                format!("Run `eom secret set {n}` in a terminal in this repository."),
            ));
        }
    }
}

/// "2.1.300 (Claude Code)" → (2, 1, 300).
/// The project's own scripts (phase 5): each reads, what it needs is on
/// `PATH`, its secrets are set, and items can run the committed copy.
fn script_checks(p: &Project, checks: &mut Vec<Check>) {
    let top = p
        .repo
        .main_toplevel
        .clone()
        .unwrap_or(p.repo.toplevel.clone());
    let listed = crate::custom::list(&top, &p.eom_dir, &p.config.base_branch);
    if listed.is_empty() {
        return;
    }
    let stored = stored_secrets(p);
    let base = &p.config.base_branch;
    for l in &listed {
        let name = &l.name;
        if !l.problems.is_empty() {
            checks.push(fail(
                format!("Script {name} has {} problem(s)", l.problems.len()),
                "Run `eom validate` to see them.",
            ));
            continue;
        }
        match l.committed {
            crate::custom::Committed::Same => checks.push(ok(format!(
                "Script {name} is committed on {base} ({})",
                &l.hash.as_deref().unwrap_or_default()[..12]
            ))),
            crate::custom::Committed::Changed => checks.push(warn(
                format!("Script {name} has changed since {base}'s commit, so items still run the committed copy"),
                format!("Commit eom/scripts/ on {base} when the change is ready."),
            )),
            crate::custom::Committed::No => checks.push(warn(
                format!("Script {name} isn't committed on {base}, so items can't run it yet"),
                format!("Commit eom/scripts/{name}.yaml and its program on {base}."),
            )),
        }
        for n in &l.needs {
            if crate::shell::which(n).is_none() {
                checks.push(warn(
                    format!("Script {name} needs `{n}`, which isn't on PATH"),
                    format!("Install {n}, or take it out of the script's `needs`."),
                ));
            }
        }
        for sec in &l.secrets {
            if !stored.contains(sec) {
                checks.push(warn(
                    format!("Script {name} reads the secret {sec}, which isn't set"),
                    format!("Run `eom secret set {sec}`."),
                ));
            }
        }
    }
}

pub fn parse_claude_version(s: &str) -> Option<(u32, u32, u32)> {
    let v = s.split_whitespace().next()?;
    let mut parts = v.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn claude_version_checks(checks: &mut Vec<Check>) {
    let Some(out) = quick_output("claude", &["--version"]) else {
        checks.push(warn(
            "Claude Code (claude) isn't on PATH here",
            "Install Claude Code, or ignore this if you drive EO Mini from another agent.",
        ));
        return;
    };
    let (a, b, c) = MONITORS_SINCE;
    match parse_claude_version(&out) {
        Some(v) if v >= MONITORS_SINCE => checks.push(ok(format!(
            "Claude Code {}.{}.{} runs plugin monitors, so wake lines work",
            v.0, v.1, v.2
        ))),
        Some(v) => checks.push(warn(
            format!(
                "Claude Code {}.{}.{} is older than {a}.{b}.{c}, the first that runs plugin monitors, so no line will wake a session",
                v.0, v.1, v.2
            ),
            "Update Claude Code (`claude update`). Until then sessions wait with `eom job wait`.",
        )),
        None => checks.push(warn(
            format!("can't read Claude Code's version from {:?}", out.trim()),
            format!("Plugin monitors need Claude Code {a}.{b}.{c} or later."),
        )),
    }
}

fn plugin_checks(checks: &mut Vec<Check>) {
    let (root, how) = if let Some(r) =
        std::env::var_os(claude::PLUGIN_ENV).filter(|r| !r.is_empty())
    {
        (std::path::PathBuf::from(r), "running from it")
    } else {
        match claude::installed_plugin() {
            None => {
                checks.push(warn(
                    "Claude Code's EO Mini plugin isn't installed",
                    format!(
                        "To drive EO Mini from Claude Code, run `claude plugin marketplace add rockarxiv/eo-mini` and `claude plugin install {}@{}`, then start a new session. Nothing to do if you don't use Claude Code.",
                        claude::PLUGIN,
                        claude::MARKETPLACE
                    ),
                ));
                return;
            }
            Some(i) if !i.enabled => {
                checks.push(warn(
                    format!("Claude Code's EO Mini plugin ({}) is switched off", i.key),
                    format!(
                        "Run `claude plugin enable {}`, then start a new session.",
                        i.key
                    ),
                ));
                return;
            }
            Some(i) => (i.path, "installed"),
        }
    };
    if !root.join("bin").join("eom").is_file() {
        checks.push(fail(
            format!(
                "Claude Code's EO Mini plugin at {} has no bin/eom",
                root.display()
            ),
            "Reinstall the plugin, then start a new session.",
        ));
        return;
    }
    match claude::shim_contracts(&root) {
        Some(range) if range.contains(CONTRACT) => checks.push(ok(format!(
            "Claude Code's EO Mini plugin is {how} ({}) and speaks contract {range}, as this eom does",
            root.display()
        ))),
        Some(range) => checks.push(fail(
            format!(
                "Claude Code's EO Mini plugin speaks contract {range}, but this eom speaks {CONTRACT}"
            ),
            if CONTRACT < range.min {
                "Update eom (eom self-update), then start a new session."
            } else {
                "Update the plugin (claude plugin update eom@eo-mini), then start a new session."
            },
        )),
        None => checks.push(warn(
            format!(
                "can't tell which contracts the plugin at {} speaks",
                root.display()
            ),
            "Reinstall the plugin.",
        )),
    }
}

/// The `eom wait` monitors that wake quiet sessions (§11). Only worth a
/// warning while items are open: with none, no monitor is fine.
fn monitor_checks(p: &Project, checks: &mut Vec<Check>) {
    let Ok(path) = p.store_path() else { return };
    let Ok(store) = crate::store::Store::open_read_only(&path) else {
        return;
    };
    if store.ensure_usable().is_err() {
        return;
    }
    let now = crate::ids::now_ms();
    let (Ok(listeners), Ok(items)) = (store.listener_views(now), store.open_items()) else {
        return;
    };
    let log = path.parent().map(|d| d.join("wait.log"));
    let log = log
        .as_deref()
        .map(|l| l.display().to_string())
        .unwrap_or_else(|| "wait.log".into());
    if !listeners.is_empty() {
        let unpaired = listeners.iter().filter(|l| !l.paired).count();
        checks.push(ok(format!(
            "{} eom wait monitor(s) running{}; their log is {log}",
            listeners.len(),
            if unpaired > 0 {
                format!(", {unpaired} in a session that drives no item")
            } else {
                String::new()
            }
        )));
    } else if !items.is_empty() {
        checks.push(warn(
            format!(
                "{} open item(s) and no eom wait monitor running, so nothing wakes a quiet session when they need it",
                items.len()
            ),
            format!(
                "Run /eom:eom-drive in a Claude Code session in a terminal (2.1.105 or later); the plugin starts the monitor with it. Claude Code never starts plugin monitors in a Remote Control session or with -p; there, `next` asks the session to start `eom wait` with the Monitor tool. If it still doesn't run, look in {log}. Without it, PR checks still run while a session is open, but nothing wakes it; `eom timer install` sends desktop notifications instead."
            ),
        ));
    }
}

/// The permission mode Claude Code starts in here, and the local rules (§9).
fn permission_checks(p: &Project, checks: &mut Vec<Check>) {
    let top = &p.repo.toplevel;
    match claude::default_mode(top) {
        Some((mode, file)) if mode == "plan" => checks.push(warn(
            format!(
                "Claude Code sessions here start in plan mode ({}), where workers can't edit",
                file.display()
            ),
            "Switch the session out of plan mode (Shift+Tab) before driving items.",
        )),
        Some((mode, file)) => checks.push(ok(format!(
            "Claude Code sessions here start in {mode} mode ({})",
            file.display()
        ))),
        None => checks.push(ok(
            "No Claude Code settings file sets a permission mode here, so sessions start in Claude Code's default",
        )),
    }
    let (worktrees, tests) = claude::Worktrees::of(p);
    let rules = claude::proposed_rules(&worktrees, &tests);
    let local = top.join(claude::LOCAL_SETTINGS);
    let user = claude::Target::user().ok().map(|t| t.file);
    // The rules may be in this folder's local settings or the person's own.
    let mut missing = claude::missing_rules(&local, &rules);
    if let (Ok(m), Some(u)) = (&missing, &user)
        && !m.is_empty()
        && let Ok(in_user) = claude::missing_rules(u, m)
    {
        missing = Ok(in_user);
    }
    match missing {
        Ok(m) if m.is_empty() => checks.push(ok(format!(
            "The Claude Code permission rules are in {}{}",
            claude::LOCAL_SETTINGS,
            if user.is_some() { " or your own settings" } else { "" }
        ))),
        Ok(m) => checks.push(warn(
            format!(
                "{} of EO Mini's {} Claude Code permission rules aren't in {} or your own settings, so workers may stop to ask",
                m.len(),
                rules.len(),
                claude::LOCAL_SETTINGS
            ),
            "Show the person `eom permissions`, and run `eom permissions --write` (or `--write --user`, for every session) only if they say yes.",
        )),
        Err(e) => checks.push(warn(
            format!("{e:#}"),
            "Fix the file so Claude Code and EO Mini can read it.",
        )),
    }
    if worktrees.per_repo {
        match claude::folder_allowed_in(top, &worktrees.folder) {
            Some(f) => checks.push(ok(format!(
                "Claude Code may work in the worktree folder {} ({})",
                worktrees.folder.display(),
                f.display()
            ))),
            None => checks.push(warn(
                format!(
                    "Claude Code sessions started here can't edit the worktree folder {}, so workers will stop to ask or fail",
                    worktrees.folder.display()
                ),
                "Show the person `eom permissions`; it adds the folder to permissions.additionalDirectories with `--write` (or `--write --user`, for every session), only if they say yes.",
            )),
        }
    }
}

/// Leases that ran out without anyone noticing, and items whose agent
/// session ended (slice 3).
fn order_checks(store_path: &Path, checks: &mut Vec<Check>) {
    let Ok(store) = Store::open_read_only(store_path) else {
        return;
    };
    let now = crate::ids::now_ms();
    let late: Vec<String> = store
        .conn()
        .prepare(
            "SELECT o.token_id || '.' || o.generation FROM leases l JOIN orders o ON o.id = l.order_id
             WHERE l.ended_at IS NULL AND l.expires_at <= ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map([now], |r| r.get(0))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
        })
        .unwrap_or_default();
    if !late.is_empty() {
        checks.push(warn(
            format!("{} order lease(s) ran out: {}", late.len(), late.join(", ")),
            "EO Mini offers them again on its next check; open the agent session and call next.",
        ));
    }
    match store.orphaned() {
        Ok(o) if !o.is_empty() => checks.push(warn(
            format!("the agent session driving {} ended", o.join(", ")),
            "The next agent session to call next picks them up.",
        )),
        Ok(_) => checks.push(ok("every open item has a live agent session")),
        Err(_) => {}
    }
}

/// What the last `eom mcp` of each kind of host saw (plan §11's experiment):
/// one that ran sandboxed can't start jobs or reach GitHub.
fn host_checks(store_path: &Path, checks: &mut Vec<Check>) {
    let Ok(store) = Store::open_read_only(store_path) else {
        return;
    };
    let Ok(runs) = store.host_runs(200) else {
        return;
    };
    let mut seen = Vec::new();
    for r in &runs {
        let kind = crate::hosts::host_kind(r.client.as_deref());
        if seen.contains(&kind) {
            continue;
        }
        seen.push(kind);
        let line = format!("Last {kind} session: {}", crate::hosts::describe(r));
        if r.outside_sandbox == Some(false) {
            checks.push(warn(
                line,
                "EO Mini's MCP server has to run outside the agent's sandbox to start jobs and reach GitHub. See docs/watches.md.",
            ));
        } else {
            checks.push(ok(line));
        }
    }
}

/// Why this repository's git needs an SSH agent: pushes to `origin` over
/// SSH, or commits EO Mini signs with an SSH key.
pub fn ssh_needs(p: &Project) -> Vec<&'static str> {
    let mut why = Vec::new();
    let url = p
        .repo
        .config("remote.origin.pushurl")
        .or_else(|| p.repo.config("remote.origin.url"));
    if url.as_deref().is_some_and(crate::ssh_agent::is_ssh_url) {
        why.push("pushes to origin over SSH");
    }
    if p.config.commits.sign && p.repo.config("gpg.format").as_deref() == Some("ssh") {
        why.push("signs EO Mini's commits with an SSH key");
    }
    why
}

/// Whether the last `eom mcp` of each kind of host could reach an SSH agent,
/// in a repository whose git needs one. Codex passes an MCP server only a
/// few variables, and SSH_AUTH_SOCK isn't one unless its config asks.
fn ssh_agent_checks(p: &Project, store_path: &Path, checks: &mut Vec<Check>) {
    let why = ssh_needs(p);
    if why.is_empty() {
        return;
    }
    let Ok(store) = Store::open_read_only(store_path) else {
        return;
    };
    for kind in ["Codex", "Claude Code", "another client"] {
        let Some(r) = crate::ssh_agent::recorded(&store, kind) else {
            continue;
        };
        let agent = r.agent();
        let line = format!(
            "This repository {}; EO Mini's server in the last {kind} session {} ({})",
            why.join(" and "),
            if agent.reachable() {
                "could reach an SSH agent"
            } else {
                "couldn't reach an SSH agent"
            },
            agent.describe()
        );
        if agent.reachable() {
            checks.push(ok(line));
            continue;
        }
        let fix = if kind == "Codex" {
            format!(
                "Update the Codex plugin (`codex plugin marketplace upgrade {m}`, then `codex plugin add {p}@{m}`), or run `eom install --agent codex` again for a setup in the repository; both ask Codex to pass SSH_AUTH_SOCK on. Then start a new Codex chat. If your agent isn't in a usual place, start Codex from a shell that has SSH_AUTH_SOCK set.",
                m = crate::codex::MARKETPLACE,
                p = crate::codex::PLUGIN
            )
        } else {
            "Start the agent session from a shell that has SSH_AUTH_SOCK set, with your key added (`ssh-add -l` lists it).".to_string()
        };
        checks.push(warn(line, fix));
    }
}

/// When the Codex scheduled tick last ran, in a repository set up for Codex (slice 3.3).
fn tick_checks(store_path: &Path, top: &Path, checks: &mut Vec<Check>) {
    let Ok(store) = Store::open_read_only(store_path) else {
        return;
    };
    let ticks = store.watcher_ticks(10).unwrap_or_default();
    let codex =
        crate::codex::setup(top).any() || crate::codex::plugin_install().is_some_and(|p| p.enabled);
    match crate::watcher::describe_ticks(&ticks, crate::ids::now_ms()) {
        Some((line, true)) => checks.push(ok(line)),
        Some((line, false)) => checks.push(warn(
            line,
            "Check the EO Mini tick in the Codex app's Scheduled view. Local tasks run only while the app is open and the computer is awake.",
        )),
        None if codex => checks.push(warn(
            "No Codex scheduled tick has run in this repository yet",
            "In the Codex app, run $eom-setup to create it. Nothing to do if you drive items only from open chats.",
        )),
        None => {}
    }
}

/// Jobs whose process is gone, worktrees left behind by ended items, and
/// whether this process could start jobs at all.
fn job_checks(store_path: &Path, checks: &mut Vec<Check>) {
    let Some(data_dir) = store_path.parent() else {
        return;
    };
    match crate::jobs::probe_writable(&crate::jobs::dir(data_dir)) {
        Ok(()) => checks.push(ok("EO Mini can start jobs from here")),
        Err(e) => checks.push(warn(
            format!("{e:#}"),
            "Nothing to fix if this is an agent's sandbox: `eom mcp` starts the jobs.",
        )),
    }
    let Ok(store) = Store::open_read_only(store_path) else {
        return;
    };
    let conn = store.conn();
    let gone: Vec<String> = conn
        .prepare("SELECT id, pid, pid_start_time FROM jobs WHERE state = 'running'")
        .and_then(|mut stmt| {
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .map(|rows| {
                rows.filter_map(|r| r.ok())
                    .filter(|(_, pid, start)| {
                        pid.is_some_and(|pid| !crate::proc::alive(pid as u32, *start))
                    })
                    .map(|(id, _, _)| id)
                    .collect()
            })
        })
        .unwrap_or_default();
    if !gone.is_empty() {
        checks.push(warn(
            format!(
                "{} running job(s) have no process left: {}",
                gone.len(),
                gone.join(", ")
            ),
            "EO Mini retries or fails them on its next check; open the agent session, or run `eom decide` on a waiting decision, to run that check.",
        ));
    }
    let left: Vec<(String, String)> = conn
        .prepare(
            "SELECT key, worktree_path FROM items i WHERE state = 'done' AND worktree_path IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.item_id = i.id AND j.kind = 'cleanup' AND j.state IN ('queued', 'running'))",
        )
        .and_then(|mut stmt| {
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
        })
        .unwrap_or_default();
    for (key, path) in left {
        if Path::new(&path).exists() {
            checks.push(warn(
                format!("{key} ended but its worktree is still at {path}"),
                format!(
                    "Its cleanup didn't finish; `eom log {key}` says why. Once you've kept what you need, run `git worktree remove --force {path}`."
                ),
            ));
        }
    }
}

pub fn print(checks: &[Check]) {
    for c in checks {
        let mark = match c.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        println!("{mark}  {}", c.what);
        if let Some(fix) = &c.fix {
            println!("      {fix}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_versions() {
        assert_eq!(
            parse_claude_version("2.1.300 (Claude Code)"),
            Some((2, 1, 300))
        );
        assert_eq!(parse_claude_version("2.1.104"), Some((2, 1, 104)));
        assert!(parse_claude_version("2.1.104").unwrap() < MONITORS_SINCE);
        assert_eq!(parse_claude_version("unknown"), None);
    }
}

/// Steps in `dir`'s pipelines that run a shipped script at an older version
/// than this EO Mini's newest, like "delivery.yaml's publish runs
/// eom:publish@2 (this EO Mini has @3)".
pub fn pipelines_behind(dir: &Path) -> Vec<String> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    let mut out = Vec::new();
    for f in files {
        if f.extension().and_then(|e| e.to_str()) != Some("yaml") {
            continue;
        }
        let Ok(p) = fs::read_to_string(&f)
            .map_err(|_| ())
            .and_then(|s| crate::pipeline::Pipeline::parse(&s).map_err(|_| ()))
        else {
            continue;
        };
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        for step in &p.steps {
            let Some(Ok(crate::scripts::ScriptRef::Shipped {
                name: script,
                version,
            })) = step.run.as_deref().map(crate::scripts::parse_run)
            else {
                continue;
            };
            let newest = crate::scripts::shipped_versions(&script).into_iter().max();
            if let Some(newest) = newest.filter(|n| *n > version) {
                out.push(format!(
                    "{name}'s {} runs eom:{script}@{version} (this EO Mini has @{newest})",
                    step.id
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod behind_tests {
    #[test]
    fn the_shipped_pipelines_are_never_behind() {
        let tmp = tempfile::tempdir().unwrap();
        for (file, src) in crate::templates::PIPELINES {
            std::fs::write(tmp.path().join(file), src).unwrap();
        }
        assert!(super::pipelines_behind(tmp.path()).is_empty());
        let old = crate::templates::DELIVERY.replace("eom:publish@3", "eom:publish@2");
        std::fs::write(tmp.path().join("delivery.yaml"), old).unwrap();
        assert_eq!(
            super::pipelines_behind(tmp.path()),
            ["delivery.yaml's publish runs eom:publish@2 (this EO Mini has @3)"]
        );
    }
}
