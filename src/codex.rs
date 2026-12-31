//! Codex: the project config, agent files and skills `eom install --agent
//! codex` writes, and the checks `eom doctor` runs on them (plan §6, §9, §13).
//! With the Codex plugin (`codex/plugin/`, published by
//! `.agents/plugins/marketplace.json`), the plugin brings the MCP server and
//! the skills, and `eom install --agent codex --user` writes only the agents,
//! in the user's own Codex folder, since Codex loads no agents from a plugin.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::git::Repo;
use crate::paths;

/// The project's Codex config, relative to the repository's top.
pub const CONFIG: &str = ".codex/config.toml";
/// What Codex calls EO Mini's MCP server.
pub const SERVER: &str = "eom";
/// The approval mode EO Mini's tools need, so scheduled runs don't stop on them.
pub const APPROVAL: &str = "auto";
/// The Codex plugin's name, as its `.codex-plugin/plugin.json` gives it.
pub const PLUGIN: &str = "eom";
/// The marketplace this repository publishes the Codex plugin in
/// (`.agents/plugins/marketplace.json`).
pub const MARKETPLACE: &str = "eo-mini";
/// Where the skills go in a repository, relative to its top.
const SKILLS: &str = ".agents/skills/";

/// The environment variables Codex is asked to pass on to `eom mcp`, with
/// why. Codex starts an MCP server with only a short list of its own
/// (`HOME`, `PATH`, `USER`, `LANG` and a few more), where Claude Code passes
/// everything; without these, git under `eom mcp` can't reach the SSH or GPG
/// agent to push and sign, and EO Mini could look for its data in the wrong
/// place. A name that isn't set is skipped. The plugin's `.mcp.json` and the
/// `.codex/config.toml` entry `eom install --agent codex` writes both list
/// them as `env_vars`; `tests/codex.rs` keeps the two the same.
pub const FORWARDED_ENV: &[(&str, &str)] = &[
    (
        "SSH_AUTH_SOCK",
        "the SSH agent, for pushes over SSH and SSH-signed commits",
    ),
    ("SSH_ASKPASS", "the program ssh asks for a key's passphrase"),
    ("SSH_ASKPASS_REQUIRE", "when ssh uses it"),
    ("GIT_SSH_COMMAND", "a custom ssh command for git"),
    ("GIT_SSH", "a custom ssh program for git"),
    ("GIT_CONFIG_GLOBAL", "a git config kept somewhere else"),
    ("GNUPGHOME", "the GPG folder, for GPG-signed commits"),
    ("GPG_AGENT_INFO", "the GPG agent, on older GnuPG"),
    ("GPG_TTY", "where GPG's pinentry asks"),
    ("DISPLAY", "where a graphical pinentry or askpass shows"),
    ("WAYLAND_DISPLAY", "the same, on Wayland"),
    ("XDG_RUNTIME_DIR", "where the agents' sockets live"),
    (
        "DBUS_SESSION_BUS_ADDRESS",
        "the keyring (eom secret), notifications and systemd's user session",
    ),
    (
        "XDG_CONFIG_HOME",
        "where git, gh and EO Mini keep their config",
    ),
    ("XDG_DATA_HOME", "where EO Mini keeps its data"),
    ("XDG_STATE_HOME", "where tools keep their state"),
    ("XDG_CACHE_HOME", "where tools keep their caches"),
    ("GH_TOKEN", "gh's token, when it comes from the environment"),
    ("GITHUB_TOKEN", "the same, under gh's other name for it"),
    ("GH_HOST", "the GitHub host gh talks to"),
    ("GH_CONFIG_DIR", "gh's config folder"),
    ("HTTPS_PROXY", "a proxy for GitHub"),
    ("https_proxy", "the same, lower case"),
    ("HTTP_PROXY", "a proxy"),
    ("http_proxy", "the same, lower case"),
    ("ALL_PROXY", "a proxy"),
    ("all_proxy", "the same, lower case"),
    ("NO_PROXY", "hosts that skip the proxy"),
    ("no_proxy", "the same, lower case"),
    (
        "CODEX_HOME",
        "Codex's folder, which eom doctor and eom install read",
    ),
    ("EOM_DATA_DIR", "EO Mini's data folder, when moved"),
    ("EOM_CONFIG_DIR", "EO Mini's config folder, when moved"),
    ("EOM_SH", "the sh that runs setup and test commands"),
];

/// The names in `FORWARDED_ENV`.
pub fn forwarded_names() -> impl Iterator<Item = &'static str> {
    FORWARDED_ENV.iter().map(|(n, _)| *n)
}

/// The files EO Mini ships for Codex: where each goes, relative to the
/// repository's top, and what it holds.
pub const FILES: &[(&str, &str)] = &[
    (
        ".codex/agents/eom_implementer.toml",
        include_str!("../codex/agents/eom_implementer.toml"),
    ),
    (
        ".codex/agents/eom_reviewer.toml",
        include_str!("../codex/agents/eom_reviewer.toml"),
    ),
    (
        ".codex/agents/eom_planner.toml",
        include_str!("../codex/agents/eom_planner.toml"),
    ),
    (
        ".agents/skills/eom-drive/SKILL.md",
        include_str!("../codex/skills/eom-drive/SKILL.md"),
    ),
    (
        ".agents/skills/eom-drive/agents/openai.yaml",
        include_str!("../codex/skills/eom-drive/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-setup/SKILL.md",
        include_str!("../codex/skills/eom-setup/SKILL.md"),
    ),
    (
        ".agents/skills/eom-setup/agents/openai.yaml",
        include_str!("../codex/skills/eom-setup/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-pipelines/SKILL.md",
        include_str!("../codex/skills/eom-pipelines/SKILL.md"),
    ),
    (
        ".agents/skills/eom-pipelines/agents/openai.yaml",
        include_str!("../codex/skills/eom-pipelines/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-projects/SKILL.md",
        include_str!("../codex/skills/eom-projects/SKILL.md"),
    ),
    (
        ".agents/skills/eom-projects/agents/openai.yaml",
        include_str!("../codex/skills/eom-projects/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-scripts/SKILL.md",
        include_str!("../codex/skills/eom-scripts/SKILL.md"),
    ),
    (
        ".agents/skills/eom-scripts/agents/openai.yaml",
        include_str!("../codex/skills/eom-scripts/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-agents/SKILL.md",
        include_str!("../codex/skills/eom-agents/SKILL.md"),
    ),
    (
        ".agents/skills/eom-agents/agents/openai.yaml",
        include_str!("../codex/skills/eom-agents/agents/openai.yaml"),
    ),
    (
        ".agents/skills/eom-update/SKILL.md",
        include_str!("../codex/skills/eom-update/SKILL.md"),
    ),
    (
        ".agents/skills/eom-update/agents/openai.yaml",
        include_str!("../codex/skills/eom-update/agents/openai.yaml"),
    ),
];

/// The Codex agent for a role, if EO Mini ships one.
pub fn agent(role: &str) -> Option<&'static str> {
    match role {
        "implementer" => Some("eom_implementer"),
        "reviewer" => Some("eom_reviewer"),
        "planner" => Some("eom_planner"),
        _ => None,
    }
}

/// The agent files EO Mini ships, as `(file name, contents)`.
pub fn agent_files() -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES
        .iter()
        .filter_map(|(rel, body)| rel.strip_prefix(".codex/agents/").map(|n| (n, *body)))
}

/// The skill files EO Mini ships, relative to a skills folder
/// (`eom-drive/SKILL.md`), and what each holds. The Codex plugin carries the
/// same files under its `skills/`.
pub fn skill_files() -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES
        .iter()
        .filter_map(|(rel, body)| rel.strip_prefix(SKILLS).map(|n| (n, *body)))
}

/// The user's own Codex agents folder: `$CODEX_HOME/agents`, else `~/.codex/agents`.
pub fn user_agents_dir() -> PathBuf {
    codex_home().join("agents")
}

/// Whether EO Mini's Codex agent files are where Codex finds them: in the
/// repository at `top` (`.codex/agents/`), or in the user's own Codex folder
/// (`$CODEX_HOME/agents/`, else `~/.codex/agents/`).
pub fn agents_installed(top: &Path) -> bool {
    let home = user_agents_dir();
    agent_files().all(|(n, _)| top.join(".codex/agents").join(n).is_file())
        || agent_files().all(|(n, _)| home.join(n).is_file())
}

/// The `model_reasoning_effort` the agent file Codex finds for `agent`
/// fixes, if any: the repository's at `top`, else the user's own. Codex lets
/// it win over the effort of the spawn call. EO Mini's files name none, but
/// those of 0.5.0 and older fixed `medium`, and a person can edit
/// theirs.
pub fn fixed_effort(top: &Path, agent: &str) -> Option<String> {
    let file = format!("{agent}.toml");
    let text = [top.join(".codex/agents"), user_agents_dir()]
        .iter()
        .find_map(|dir| fs::read_to_string(dir.join(&file)).ok())?;
    let doc = text.parse::<DocumentMut>().ok()?;
    Some(doc.get("model_reasoning_effort")?.as_str()?.to_string())
}

/// EO Mini's agent files in the user's own Codex folder that are missing,
/// and those that differ from what this eom ships, by file name.
pub fn user_agents() -> (Vec<String>, Vec<String>) {
    let dir = user_agents_dir();
    let mut missing = Vec::new();
    let mut stale = Vec::new();
    for (name, body) in agent_files() {
        match fs::read_to_string(dir.join(name)) {
            Err(_) => missing.push(name.to_string()),
            Ok(s) if s != body => stale.push(name.to_string()),
            Ok(_) => {}
        }
    }
    (missing, stale)
}

/// The Codex plugin as the user's Codex config records it.
#[derive(Debug, Serialize)]
pub struct PluginInstall {
    /// `eom@eo-mini`, the key in the config's `plugins` table.
    pub key: String,
    pub enabled: bool,
    /// The copies Codex keeps of the plugin, one folder per version.
    pub cached: Vec<PathBuf>,
}

/// The Codex plugin, if the user's Codex config has it installed: a
/// `[plugins."eom@eo-mini"]` table. Codex keeps the installed copy under
/// `$CODEX_HOME/plugins/cache/<marketplace>/<plugin>/<version>/`.
pub fn plugin_install() -> Option<PluginInstall> {
    let key = format!("{PLUGIN}@{MARKETPLACE}");
    let doc = fs::read_to_string(user_config())
        .ok()?
        .parse::<DocumentMut>()
        .ok()?;
    let entry = doc.get("plugins")?.get(&key)?;
    let enabled = entry.get("enabled").and_then(Item::as_bool).unwrap_or(true);
    let mut cached: Vec<PathBuf> = fs::read_dir(
        codex_home()
            .join("plugins/cache")
            .join(MARKETPLACE)
            .join(PLUGIN),
    )
    .map(|rd| {
        rd.filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join(".codex-plugin/plugin.json").is_file())
            .collect()
    })
    .unwrap_or_default();
    cached.sort();
    Some(PluginInstall {
        key,
        enabled,
        cached,
    })
}

/// Whether a copy of the plugin has the skills this eom ships.
pub fn plugin_skills_match(copy: &Path) -> bool {
    skill_files().all(|(rel, body)| {
        fs::read_to_string(copy.join("skills").join(rel)).is_ok_and(|s| s == body)
    })
}

/// The user's Codex folder: `$CODEX_HOME`, else `~/.codex`.
pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

#[derive(Debug, Serialize)]
pub struct FileLine {
    pub path: PathBuf,
    /// `written`, `updated` or `unchanged`.
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct InstallReport {
    pub repository: PathBuf,
    pub files: Vec<FileLine>,
    /// What happened to `.codex/config.toml`'s `eom` entry.
    pub config: FileLine,
    /// The user's Codex config, where trust is recorded.
    pub user_config: PathBuf,
    /// Whether Codex trusts the repository, so it reads the project config.
    pub trusted: bool,
    /// Whether a bare `eom` is on this process's `PATH`.
    pub eom_on_path: bool,
    /// The project's worktree folder, and whether Codex may write there.
    pub worktree_folder: Option<FolderLine>,
    /// Plain sentences on what's left for the person.
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct FolderLine {
    pub folder: PathBuf,
    /// The config that lets Codex's sandbox write there, if one does.
    pub allowed_in: Option<PathBuf>,
    /// Whether this run added it to the user's Codex config.
    pub added: bool,
}

/// Writes each of `files` under `base` where it differs, and says what it did.
fn write_files<'a>(
    base: &Path,
    files: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<Vec<FileLine>> {
    let mut lines = Vec::new();
    for (rel, contents) in files {
        let path = base.join(rel);
        let old = fs::read_to_string(&path).ok();
        let status = match old.as_deref() {
            Some(o) if o == contents => "unchanged",
            Some(_) => "updated",
            None => "written",
        };
        if status != "unchanged" {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("can't create {}", parent.display()))?;
            }
            paths::write_atomic(&path, contents)
                .with_context(|| format!("can't write {}", path.display()))?;
        }
        lines.push(FileLine {
            path,
            status: status.into(),
        });
    }
    Ok(lines)
}

/// The project's worktree folder, for the repository at `top`, and whether
/// Codex may write there; with `allow_folder` (the person's yes) it adds the
/// folder to the user's Codex config. A note says what's left, naming
/// `command`, the install command for the route in use.
fn worktree_folder(
    top: &Path,
    user_config: &Path,
    allow_folder: bool,
    command: &str,
    notes: &mut Vec<String>,
) -> Result<Option<FolderLine>> {
    let folder = match crate::project::Project::find(top) {
        crate::project::Found::Project(p) => p
            .registered
            .as_ref()
            .and_then(|r| crate::projects::worktree_folder(&r.project).ok()),
        _ => None,
    };
    let Some(folder) = folder else {
        return Ok(None);
    };
    let mut allowed_in = folder_allowed(top, &folder);
    let mut added = false;
    if allowed_in.is_none() && allow_folder {
        add_writable_root(user_config, &folder)?;
        allowed_in = Some(user_config.to_path_buf());
        added = true;
    }
    if allowed_in.is_none() {
        notes.push(format!(
            "Codex's workers edit item worktrees in {}, outside the repository, which the sandbox doesn't let them write yet. With the person's yes, run `{command} --allow-worktree-folder` to add it to sandbox_workspace_write.writable_roots in {}.",
            folder.display(),
            user_config.display()
        ));
    }
    Ok(Some(FolderLine {
        folder,
        allowed_in,
        added,
    }))
}

const PATH_NOTE: &str = "Codex starts `eom` from PATH, and it isn't on this shell's PATH. Add the folder eom is in (usually ~/.local/bin) to PATH, then start Codex again.";

/// Writes the project's Codex config entry, agent files and skills in the
/// repository containing `dir`. Running it again changes only what differs.
/// With `allow_folder`, which needs the person's yes, it also adds the
/// project's worktree folder to `sandbox_workspace_write.writable_roots` in
/// the user's Codex config, so workers may edit item worktrees (phase 6).
pub fn install(dir: &Path, allow_folder: bool) -> Result<InstallReport> {
    let repo = Repo::discover(dir)?;
    let top = repo.toplevel;
    let files = write_files(&top, FILES.iter().copied())?;

    let config_path = top.join(CONFIG);
    let old = fs::read_to_string(&config_path).ok();
    let mut doc: DocumentMut = old
        .as_deref()
        .unwrap_or_default()
        .parse()
        .with_context(|| format!("can't read {} as TOML", config_path.display()))?;
    set_server(&mut doc);
    let new = doc.to_string();
    let status = match old.as_deref() {
        Some(o) if o == new => "unchanged",
        Some(_) => "updated",
        None => "written",
    };
    if status != "unchanged" {
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("can't create {}", parent.display()))?;
        }
        paths::write_atomic(&config_path, &new)
            .with_context(|| format!("can't write {}", config_path.display()))?;
    }
    let config = FileLine {
        path: config_path,
        status: status.into(),
    };

    let user_config = user_config();
    let trusted = trusted(&user_config, &top);
    let eom_on_path = on_path("eom");
    let mut notes = Vec::new();
    let worktree_folder = worktree_folder(
        &top,
        &user_config,
        allow_folder,
        "eom install --agent codex",
        &mut notes,
    )?;
    if !trusted {
        notes.push(format!(
            "Codex reads {CONFIG} only in a project it trusts. Open {} in Codex and trust it when asked.",
            top.display()
        ));
    }
    if !eom_on_path {
        notes.push(PATH_NOTE.into());
    }
    notes.push(format!(
        "Commit {CONFIG}, .codex/agents/ and .agents/skills/ so they stay with the repository, then start a new Codex chat at {} and run $eom-drive. In the Codex app, $eom-setup creates the 10-minute scheduled tick.",
        top.display()
    ));
    Ok(InstallReport {
        repository: top,
        files,
        config,
        user_config,
        trusted,
        eom_on_path,
        worktree_folder,
        notes,
    })
}

#[derive(Debug, Serialize)]
pub struct UserInstallReport {
    /// The user's own Codex agents folder the agents went to.
    pub agents_folder: PathBuf,
    pub files: Vec<FileLine>,
    /// The user's Codex config, where the plugin and writable_roots are recorded.
    pub user_config: PathBuf,
    /// The Codex plugin, if the user's Codex config has it.
    pub plugin: Option<PluginInstall>,
    pub eom_on_path: bool,
    /// The worktree folder of the project `eom` was run in, if any, and
    /// whether Codex may write there.
    pub worktree_folder: Option<FolderLine>,
    pub notes: Vec<String>,
}

/// The agents-only install for the Codex plugin, once per machine: writes
/// EO Mini's agent files to the user's own Codex folder, where Codex loads
/// them for every repository, and touches no repository. Run in a project,
/// with `allow_folder` (the person's yes), it also lets Codex's sandbox
/// write in that project's worktree folder.
pub fn install_user(dir: &Path, allow_folder: bool) -> Result<UserInstallReport> {
    let agents_folder = user_agents_dir();
    let files = write_files(&agents_folder, agent_files())?;
    let user_config = user_config();
    let plugin = plugin_install();
    let eom_on_path = on_path("eom");
    let mut notes = Vec::new();
    let worktree_folder = match Repo::discover(dir) {
        Ok(repo) => worktree_folder(
            &repo.toplevel,
            &user_config,
            allow_folder,
            "eom install --agent codex --user",
            &mut notes,
        )?,
        Err(_) => None,
    };
    if allow_folder && worktree_folder.is_none() {
        notes.push("No EO Mini project here, so no worktree folder was added. Run this again in a repository of the project.".into());
    }
    match &plugin {
        None => notes.push(format!(
            "The Codex plugin brings EO Mini's MCP server and skills. Install it with `codex plugin marketplace add rockarxiv/eo-mini` and `codex plugin add {PLUGIN}@{MARKETPLACE}`, then start a new Codex chat."
        )),
        Some(p) if !p.enabled => notes.push(format!(
            "The Codex plugin {} is switched off in {}. Switch it on in Codex's plugin settings.",
            p.key,
            user_config.display()
        )),
        Some(_) => {}
    }
    if !eom_on_path {
        notes.push(PATH_NOTE.into());
    }
    notes.push("Start a new Codex chat at a repository's top folder and run $eom-drive. In the Codex app, $eom-setup creates the 10-minute scheduled tick for that repository.".into());
    Ok(UserInstallReport {
        agents_folder,
        files,
        user_config,
        plugin,
        eom_on_path,
        worktree_folder,
        notes,
    })
}

fn writable_roots(doc: &DocumentMut) -> Vec<String> {
    doc.get("sandbox_workspace_write")
        .and_then(|t| t.get("writable_roots"))
        .and_then(Item::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The Codex config whose `sandbox_workspace_write.writable_roots` lets
/// workers write in `folder`: the repository's or the user's.
pub fn folder_allowed(top: &Path, folder: &Path) -> Option<PathBuf> {
    let real = |p: &Path| crate::paths::canonical(p).unwrap_or_else(|_| p.to_path_buf());
    [top.join(CONFIG), user_config()].into_iter().find(|f| {
        fs::read_to_string(f)
            .ok()
            .and_then(|s| s.parse::<DocumentMut>().ok())
            .is_some_and(|doc| {
                writable_roots(&doc).iter().any(|r| {
                    let r = Path::new(r);
                    folder.starts_with(r) || real(folder).starts_with(real(r))
                })
            })
    })
}

/// Adds `folder` to `sandbox_workspace_write.writable_roots` in a Codex
/// config, keeping everything else in it. Only on the person's yes.
pub fn add_writable_root(config: &Path, folder: &Path) -> Result<()> {
    let old = fs::read_to_string(config).unwrap_or_default();
    let mut doc: DocumentMut = old
        .parse()
        .with_context(|| format!("can't read {} as TOML", config.display()))?;
    let table = doc
        .entry("sandbox_workspace_write")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "sandbox_workspace_write in {} isn't a table, so EO Mini leaves the file alone",
                config.display()
            )
        })?;
    let roots = table
        .entry("writable_roots")
        .or_insert_with(|| value(toml_edit::Array::new()));
    let Some(arr) = roots.as_array_mut() else {
        anyhow::bail!(
            "writable_roots in {} isn't a list, so EO Mini leaves the file alone",
            config.display()
        );
    };
    let s = folder.to_string_lossy().into_owned();
    if !arr.iter().any(|v| v.as_str() == Some(s.as_str())) {
        arr.push(s);
    }
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent).with_context(|| format!("can't create {}", parent.display()))?;
    }
    paths::write_atomic(config, &doc.to_string())
        .with_context(|| format!("can't write {}", config.display()))
}

/// Adds the `eom` server to a Codex config, keeping everything else in it.
/// A command the person set is kept; the approval mode is always `auto`.
fn set_server(doc: &mut DocumentMut) {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_like_mut();
    let Some(servers) = servers else {
        doc["mcp_servers"] = Item::Table(Table::new());
        return set_server(doc);
    };
    let entry = servers
        .entry(SERVER)
        .or_insert_with(|| Item::Table(Table::new()));
    let Some(entry) = entry.as_table_like_mut() else {
        *entry = Item::Table(Table::new());
        return set_server(doc);
    };
    if entry.get("command").is_none() {
        entry.insert("command", value("eom"));
    }
    if entry.get("args").is_none() {
        let mut args = toml_edit::Array::new();
        args.push("mcp");
        entry.insert("args", value(args));
    }
    entry.insert("default_tools_approval_mode", value(APPROVAL));
    // Pass on what git needs to push and sign, keeping names the person added.
    let mut names = toml_edit::Array::new();
    if let Some(old) = entry.get("env_vars").and_then(Item::as_array) {
        for v in old.iter() {
            names.push(v.clone());
        }
    }
    for n in forwarded_names() {
        if !names.iter().any(|v| env_var_name(v) == Some(n)) {
            names.push(n);
        }
    }
    entry.insert("env_vars", value(names));
}

/// An `env_vars` entry's name: a plain string, or a table's `name`.
fn env_var_name(v: &toml_edit::Value) -> Option<&str> {
    v.as_str().or_else(|| {
        v.as_inline_table()
            .and_then(|t| t.get("name"))
            .and_then(|n| n.as_str())
    })
}

/// The variables from `FORWARDED_ENV` an `env_vars` list leaves out.
pub fn missing_forwards(listed: &[String]) -> Vec<&'static str> {
    forwarded_names()
        .filter(|n| !listed.iter().any(|l| l == n))
        .collect()
}

/// The `env_vars` names in a copy of the plugin's `.mcp.json`; `None` when
/// it can't be read.
pub fn plugin_env_vars(copy: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(copy.join(".mcp.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let list = v
        .get("mcpServers")?
        .get(SERVER)?
        .get("env_vars")
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default();
    Some(
        list.iter()
            .filter_map(|e| {
                e.as_str()
                    .or_else(|| e.get("name").and_then(|n| n.as_str()))
                    .map(str::to_string)
            })
            .collect(),
    )
}

/// The user's Codex config: `$CODEX_HOME/config.toml`, else `~/.codex/config.toml`.
pub fn user_config() -> PathBuf {
    codex_home().join("config.toml")
}

/// Whether the user's Codex config trusts the repository at `top`.
pub fn trusted(user_config: &Path, top: &Path) -> bool {
    let Some(doc) = fs::read_to_string(user_config)
        .ok()
        .and_then(|s| s.parse::<DocumentMut>().ok())
    else {
        return false;
    };
    let real = |p: &Path| crate::paths::canonical(p).unwrap_or_else(|_| p.to_path_buf());
    let top = real(top);
    doc.get("projects")
        .and_then(Item::as_table_like)
        .is_some_and(|projects| {
            projects.iter().any(|(k, v)| {
                real(Path::new(k)) == top
                    && v.get("trust_level").and_then(Item::as_str) == Some("trusted")
            })
        })
}

/// Whether a file called `name` is in a folder on `PATH`.
pub fn on_path(name: &str) -> bool {
    if cfg!(windows) {
        return crate::shell::which(name).is_some();
    }
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            let f = d.join(name);
            fs::metadata(&f).is_ok_and(|m| m.is_file())
        })
    })
}

/// What `eom doctor` finds of EO Mini's Codex setup in the repository at `top`.
#[derive(Debug, Serialize)]
pub struct Setup {
    /// The `eom` entry in `.codex/config.toml`, if there is one.
    pub server: Option<ServerEntry>,
    /// Shipped files missing from the repository.
    pub missing: Vec<String>,
    /// Shipped files that differ from what this eom ships.
    pub stale: Vec<String>,
    pub trusted: bool,
    pub eom_on_path: bool,
}

#[derive(Debug, Serialize)]
pub struct ServerEntry {
    pub command: Option<String>,
    pub approval: Option<String>,
    /// The variables it asks Codex to pass on (`env_vars`).
    pub env_vars: Vec<String>,
}

impl Setup {
    /// Whether anything of EO Mini's Codex setup is in the repository.
    pub fn any(&self) -> bool {
        self.server.is_some() || self.missing.len() < FILES.len()
    }
}

pub fn setup(top: &Path) -> Setup {
    let server = fs::read_to_string(top.join(CONFIG))
        .ok()
        .and_then(|s| s.parse::<DocumentMut>().ok())
        .and_then(|doc| {
            let e = doc.get("mcp_servers")?.get(SERVER)?;
            Some(ServerEntry {
                command: e.get("command").and_then(Item::as_str).map(str::to_string),
                approval: e
                    .get("default_tools_approval_mode")
                    .and_then(Item::as_str)
                    .map(str::to_string),
                env_vars: e
                    .get("env_vars")
                    .and_then(Item::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(env_var_name)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        });
    let mut missing = Vec::new();
    let mut stale = Vec::new();
    for (rel, contents) in FILES {
        match fs::read_to_string(top.join(rel)) {
            Err(_) => missing.push(rel.to_string()),
            Ok(s) if s != *contents => stale.push(rel.to_string()),
            Ok(_) => {}
        }
    }
    Setup {
        server,
        missing,
        stale,
        trusted: trusted(&user_config(), top),
        eom_on_path: on_path("eom"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_entry_keeps_the_rest() {
        let mut doc: DocumentMut = "model = \"x\"\n\n[mcp_servers.other]\ncommand = \"o\"\n\n[mcp_servers.eom]\ncommand = \"/opt/eom\"\ndefault_tools_approval_mode = \"prompt\"\n"
            .parse()
            .unwrap();
        set_server(&mut doc);
        let s = doc.to_string();
        assert!(s.contains("model = \"x\""), "{s}");
        assert!(s.contains("[mcp_servers.other]"), "{s}");
        assert!(s.contains("command = \"/opt/eom\""), "{s}");
        assert!(s.contains("args = [\"mcp\"]"), "{s}");
        assert!(s.contains("default_tools_approval_mode = \"auto\""), "{s}");
        assert!(!s.contains("prompt"), "{s}");

        let mut empty = DocumentMut::new();
        set_server(&mut empty);
        let s = empty.to_string();
        assert!(
            s.starts_with(
                "[mcp_servers.eom]\ncommand = \"eom\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"auto\"\nenv_vars = [\"SSH_AUTH_SOCK\", "
            ),
            "{s}"
        );
        let names: Vec<String> = empty["mcp_servers"]["eom"]["env_vars"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(missing_forwards(&names).is_empty(), "{s}");
    }

    #[test]
    fn the_server_entry_keeps_the_persons_own_env_vars() {
        let mut doc: DocumentMut = "[mcp_servers.eom]\ncommand = \"eom\"\nenv_vars = [\"MY_TOKEN\", { name = \"SSH_AUTH_SOCK\", source = \"local\" }]\n"
            .parse()
            .unwrap();
        set_server(&mut doc);
        set_server(&mut doc);
        let arr = doc["mcp_servers"]["eom"]["env_vars"].as_array().unwrap();
        let names: Vec<&str> = arr.iter().filter_map(env_var_name).collect();
        assert_eq!(names[0], "MY_TOKEN");
        assert_eq!(names[1], "SSH_AUTH_SOCK");
        assert_eq!(
            names.iter().filter(|n| **n == "SSH_AUTH_SOCK").count(),
            1,
            "{doc}"
        );
        assert_eq!(names.len(), FORWARDED_ENV.len() + 1, "{doc}");
    }

    #[test]
    fn shipped_files_parse() {
        for (rel, contents) in FILES {
            if rel.ends_with(".toml") {
                let doc: DocumentMut = contents.parse().unwrap();
                let name = doc["name"].as_str().unwrap();
                assert!(rel.ends_with(&format!("{name}.toml")), "{rel}");
                for key in ["description", "developer_instructions"] {
                    assert!(doc.get(key).and_then(Item::as_str).is_some(), "{rel} {key}");
                }
                assert!(
                    doc["features"].get("memories").is_none(),
                    "{rel}: the host's memories reach the worker"
                );
                assert!(
                    doc.get("model").is_none(),
                    "{rel}: a pinned model would override the person's"
                );
                assert!(
                    doc.get("model_reasoning_effort").is_none(),
                    "{rel}: a pinned effort would override the person's"
                );
            }
        }
        let planner: DocumentMut = FILES[2].1.parse().unwrap();
        assert_eq!(planner["features"]["shell_tool"].as_bool(), Some(false));
        for role in ["implementer", "reviewer", "planner"] {
            let name = agent(role).unwrap();
            assert!(FILES.iter().any(|(rel, _)| rel.contains(name)));
        }
    }
}
