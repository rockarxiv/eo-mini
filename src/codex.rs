//! Codex: the project config, agent files and skills `eom install --agent
//! codex` writes, and the checks `eom doctor` runs on them (plan §6, §9, §13).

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

/// Whether EO Mini's Codex agent files are where Codex finds them: in the
/// repository at `top` (`.codex/agents/`), or in the user's own Codex folder
/// (`$CODEX_HOME/agents/`, else `~/.codex/agents/`).
pub fn agents_installed(top: &Path) -> bool {
    let agents = || {
        FILES
            .iter()
            .filter(|(rel, _)| rel.starts_with(".codex/agents/"))
    };
    let home = codex_home();
    agents().all(|(rel, _)| top.join(rel).is_file())
        || agents().all(|(rel, _)| {
            Path::new(rel)
                .file_name()
                .is_some_and(|n| home.join("agents").join(n).is_file())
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

/// Writes the project's Codex config entry, agent files and skills in the
/// repository containing `dir`. Running it again changes only what differs.
/// With `allow_folder`, which needs the person's yes, it also adds the
/// project's worktree folder to `sandbox_workspace_write.writable_roots` in
/// the user's Codex config, so workers may edit item worktrees (phase 6).
pub fn install(dir: &Path, allow_folder: bool) -> Result<InstallReport> {
    let repo = Repo::discover(dir)?;
    let top = repo.toplevel;
    let mut files = Vec::new();
    for (rel, contents) in FILES {
        let path = top.join(rel);
        let old = fs::read_to_string(&path).ok();
        let status = match old.as_deref() {
            Some(o) if o == *contents => "unchanged",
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
        files.push(FileLine {
            path,
            status: status.into(),
        });
    }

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
    let folder = match crate::project::Project::find(&top) {
        crate::project::Found::Project(p) => p
            .registered
            .as_ref()
            .and_then(|r| crate::projects::worktree_folder(&r.project).ok()),
        _ => None,
    };
    let worktree_folder = match folder {
        Some(folder) => {
            let mut allowed_in = folder_allowed(&top, &folder);
            let mut added = false;
            if allowed_in.is_none() && allow_folder {
                add_writable_root(&user_config, &folder)?;
                allowed_in = Some(user_config.clone());
                added = true;
            }
            if allowed_in.is_none() {
                notes.push(format!(
                    "Codex's workers edit item worktrees in {}, outside the repository, which the sandbox doesn't let them write yet. With the person's yes, run `eom install --agent codex --allow-worktree-folder` to add it to sandbox_workspace_write.writable_roots in {}.",
                    folder.display(),
                    user_config.display()
                ));
            }
            Some(FolderLine {
                folder,
                allowed_in,
                added,
            })
        }
        None => None,
    };
    if !trusted {
        notes.push(format!(
            "Codex reads {CONFIG} only in a project it trusts. Open {} in Codex and trust it when asked.",
            top.display()
        ));
    }
    if !eom_on_path {
        notes.push(
            "Codex starts `eom` from PATH, and it isn't on this shell's PATH. Add the folder eom is in (usually ~/.local/bin) to PATH, then start Codex again.".into(),
        );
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
        assert_eq!(
            empty.to_string(),
            "[mcp_servers.eom]\ncommand = \"eom\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"auto\"\n"
        );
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
                assert_eq!(doc["features"]["memories"].as_bool(), Some(false), "{rel}");
                assert!(
                    doc.get("model").is_none(),
                    "{rel}: a pinned model would override the person's"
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
