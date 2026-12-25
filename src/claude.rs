//! Claude Code: EO Mini's plugin, the agents it ships, and the permission
//! rules `eom init` and `eom permissions` propose (plan §9, §13), including
//! the project's worktree folder as an extra folder (phase 6).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::contract::ContractRange;
use crate::git::Repo;

/// The plugin's name, as `plugin.json` gives it.
pub const PLUGIN: &str = "eom";
/// The marketplace this repository publishes the plugin in.
pub const MARKETPLACE: &str = "eo-mini";
/// What Claude Code calls the plugin's MCP server: `mcp__plugin_<plugin>_<server>`.
pub const MCP_SERVER: &str = "mcp__plugin_eom_eom";
/// Set by the plugin's shim to the plugin's folder, so `eom` knows it runs from it.
pub const PLUGIN_ENV: &str = "EOM_PLUGIN_ROOT";
/// The local settings file the rules go in, relative to the repository's top.
pub const LOCAL_SETTINGS: &str = ".claude/settings.local.json";

/// The plugin's agent for a role, as Claude Code names it, if the plugin ships one.
pub fn agent(role: &str) -> Option<&'static str> {
    match role {
        "implementer" => Some("eom:eom-implementer"),
        "reviewer" => Some("eom:eom-reviewer"),
        "planner" => Some("eom:eom-planner"),
        _ => None,
    }
}

/// Whether this process was started by the plugin's shim.
pub fn from_plugin() -> bool {
    std::env::var_os(PLUGIN_ENV).is_some_and(|v| !v.is_empty())
}

/// Whether Claude Code has the plugin installed and switched on with its
/// agents, so sessions can spawn them even when `eom` itself was started
/// some other way (a server added with `claude mcp add`, say).
pub fn plugin_agents_installed() -> bool {
    installed_plugin().is_some_and(|p| {
        p.enabled
            && ["eom-implementer", "eom-reviewer", "eom-planner"]
                .iter()
                .all(|a| p.path.join("agents").join(format!("{a}.md")).is_file())
    })
}

/// Permission rules for a Claude Code settings file, and the folders it lets
/// sessions work in besides their own (`permissions.additionalDirectories`).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.additional_directories.is_empty()
    }

    pub fn len(&self) -> usize {
        self.allow.len() + self.deny.len() + self.additional_directories.len()
    }
}

fn both(prefix: &str) -> [String; 2] {
    [format!("Bash({prefix})"), format!("Bash({prefix} *)")]
}

/// A folder as Claude Code's path rules write an absolute path: `//` and
/// the path with forward slashes (on Windows, `C:\x` becomes `//c/x`).
pub fn rule_path(dir: &Path) -> String {
    let s = dir.to_string_lossy().replace('\\', "/");
    let s = match s.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => {
            format!("/{}{}", (*d as char).to_ascii_lowercase(), &s[2..])
        }
        _ => s,
    };
    format!("/{}", s.trim_end_matches('/'))
}

/// Where item worktrees are, for the rules: the project's worktree folder,
/// with a folder per repository (`<folder>/<repo>/<KEY>`), or, for a
/// project the registry can't be read for, `<repository>/.eom/worktrees`.
#[derive(Debug, Clone)]
pub struct Worktrees {
    pub folder: PathBuf,
    /// Whether each worktree is in a folder per repository.
    pub per_repo: bool,
}

impl Worktrees {
    /// The project's worktree folder and its repositories' test commands.
    pub fn of(p: &crate::project::Project) -> (Worktrees, Vec<String>) {
        let folder = p
            .registered
            .as_ref()
            .and_then(|r| crate::projects::worktree_folder(&r.project).ok());
        let wt = match folder {
            Some(folder) => Worktrees {
                folder,
                per_repo: true,
            },
            None => Worktrees {
                folder: p
                    .repo
                    .main_toplevel
                    .clone()
                    .unwrap_or_else(|| p.repo.toplevel.clone())
                    .join(crate::project::WORKTREES_DIR)
                    .join("worktrees"),
                per_repo: false,
            },
        };
        let mut tests: Vec<String> = Vec::new();
        let mut add = |t: Option<&str>| {
            if let Some(t) = t.map(str::trim).filter(|t| !t.is_empty())
                && !tests.iter().any(|x| x == t)
            {
                tests.push(t.to_string());
            }
        };
        // The test command and every test profile's commands: an
        // implementer runs the ones its item picked.
        let mut add_config = |c: &crate::project::ProjectConfig| {
            add(c.test_cmd.as_deref());
            for cmds in c.test_profiles.values() {
                for cmd in cmds.list() {
                    add(Some(&cmd));
                }
            }
        };
        add_config(&p.config);
        for row in p.repo_rows().unwrap_or_default() {
            if let Ok(ctx) = p.repo_ctx(Some(&row.name)) {
                add_config(&ctx.config);
            }
        }
        (wt, tests)
    }
}

/// The rules that let the driver and its workers run without a prompt
/// (plan §9): EO Mini's tools, the worktree folder as an extra folder with
/// edits under it but never a worktree's `.git` file, the test commands,
/// read-only git, the read-only `eom` commands the driver runs, and
/// `eom attach`, with which workers add files to their item.
pub fn proposed_rules(wt: &Worktrees, tests: &[String]) -> Rules {
    let folder = rule_path(&wt.folder);
    let mut allow = vec![
        MCP_SERVER.to_string(),
        format!("Edit({folder}/**)"),
        format!("Bash(cd {}/*)", wt.folder.display()),
    ];
    for t in tests {
        allow.extend(both(t));
    }
    for git in ["git status", "git diff", "git log", "git show"] {
        allow.extend(both(git));
    }
    allow.push("Bash(eom job wait *)".to_string());
    // A worker adding a file to its item; the command before a pipe is
    // asked about on its own.
    allow.push("Bash(eom attach *)".to_string());
    for eom in ["eom status", "eom log"] {
        allow.extend(both(eom));
    }
    let deny = if wt.per_repo {
        format!("Edit({folder}/*/*/.git)")
    } else {
        format!("Edit({folder}/*/.git)")
    };
    Rules {
        allow,
        deny: vec![deny],
        additional_directories: vec![wt.folder.display().to_string()],
    }
}

fn read_settings(file: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(file) {
        Ok(s) if s.trim().is_empty() => Ok(Some(json!({}))),
        Ok(s) => {
            let v: Value = serde_json::from_str(&s)
                .with_context(|| format!("{} isn't valid JSON", file.display()))?;
            if !v.is_object() {
                bail!("{} doesn't hold a JSON object", file.display());
            }
            Ok(Some(v))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("can't read {}", file.display())),
    }
}

fn rule_list<'a>(settings: &'a Value, list: &str) -> Vec<&'a str> {
    settings["permissions"][list]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Whether two folders are the same, by their real paths when they exist.
fn same_dir(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| crate::paths::canonical(p).unwrap_or_else(|_| p.to_path_buf());
    a == b || real(a) == real(b)
}

/// The settings file the rules go in.
#[derive(Debug, Clone, Serialize)]
pub struct Target {
    pub file: PathBuf,
    /// The repository to keep a local settings file out of, if it's in one.
    #[serde(skip)]
    pub repo: Option<Repo>,
}

impl Target {
    /// `.claude/settings.local.json` in the folder sessions start in: the
    /// top of the repository `dir` is in, or `dir` itself outside one.
    pub fn local(dir: &Path) -> Target {
        match Repo::discover(dir) {
            Ok(repo) => Target {
                file: repo.toplevel.join(LOCAL_SETTINGS),
                repo: Some(repo),
            },
            Err(_) => Target {
                file: dir.join(LOCAL_SETTINGS),
                repo: None,
            },
        }
    }

    /// The person's own settings, which every session reads.
    pub fn user() -> Result<Target> {
        let dir = config_dir().ok_or_else(|| anyhow::anyhow!("can't find Claude Code's folder"))?;
        Ok(Target {
            file: dir.join("settings.json"),
            repo: None,
        })
    }
}

/// The proposed rules that aren't in the settings file yet.
pub fn missing_rules(file: &Path, rules: &Rules) -> Result<Rules> {
    let settings = read_settings(file)?.unwrap_or_else(|| json!({}));
    let allow = rule_list(&settings, "allow");
    let deny = rule_list(&settings, "deny");
    let dirs = rule_list(&settings, "additionalDirectories");
    Ok(Rules {
        allow: rules
            .allow
            .iter()
            .filter(|r| !allow.contains(&r.as_str()))
            .cloned()
            .collect(),
        deny: rules
            .deny
            .iter()
            .filter(|r| !deny.contains(&r.as_str()))
            .cloned()
            .collect(),
        additional_directories: rules
            .additional_directories
            .iter()
            .filter(|r| !dirs.iter().any(|d| same_dir(Path::new(d), Path::new(r))))
            .cloned()
            .collect(),
    })
}

/// The settings file that lets sessions started at `top` work in `folder`
/// (`permissions.additionalDirectories`): the local, shared or user one.
pub fn folder_allowed_in(top: &Path, folder: &Path) -> Option<PathBuf> {
    let mut files = vec![top.join(LOCAL_SETTINGS), top.join(".claude/settings.json")];
    if let Some(d) = config_dir() {
        files.push(d.join("settings.json"));
    }
    files.into_iter().find(|f| {
        read_settings(f).ok().flatten().is_some_and(|v| {
            rule_list(&v, "additionalDirectories")
                .iter()
                .any(|d| folder.starts_with(d) || same_dir(Path::new(d), folder))
        })
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Written {
    pub file: PathBuf,
    pub added: Rules,
    /// Whether the file was added to `.git/info/exclude`.
    pub excluded: bool,
}

/// Adds the rules that are missing to the settings file, keeping everything
/// else in it, and keeps a local settings file out of git. Only on the
/// person's yes.
pub fn write_rules(target: &Target, rules: &Rules) -> Result<Written> {
    let file = target.file.clone();
    let mut settings = read_settings(&file)?.unwrap_or_else(|| json!({}));
    let added = missing_rules(&file, rules)?;
    if !added.is_empty() {
        if !settings["permissions"].is_object() {
            if !settings["permissions"].is_null() {
                bail!(
                    "`permissions` in {} isn't an object, so EO Mini leaves the file alone",
                    file.display()
                );
            }
            settings["permissions"] = json!({});
        }
        for (list, new) in [
            ("allow", &added.allow),
            ("deny", &added.deny),
            ("additionalDirectories", &added.additional_directories),
        ] {
            if new.is_empty() {
                continue;
            }
            let entry = &mut settings["permissions"][list];
            if entry.is_null() {
                *entry = json!([]);
            }
            let Some(arr) = entry.as_array_mut() else {
                bail!(
                    "`permissions.{list}` in {} isn't a list, so EO Mini leaves the file alone",
                    file.display()
                );
            };
            arr.extend(new.iter().map(|r| json!(r)));
        }
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
        }
        let mut text = serde_json::to_string_pretty(&settings)?;
        text.push('\n');
        crate::paths::write_atomic(&file, &text)
            .with_context(|| format!("can't write {}", file.display()))?;
    }
    let excluded = match &target.repo {
        Some(repo) if file == repo.toplevel.join(LOCAL_SETTINGS) => exclude_local_settings(repo)?,
        _ => false,
    };
    Ok(Written {
        file,
        added,
        excluded,
    })
}

/// Keeps `.claude/settings.local.json` out of git, as Claude Code itself does.
fn exclude_local_settings(repo: &Repo) -> Result<bool> {
    if repo.is_ignored(LOCAL_SETTINGS) {
        return Ok(false);
    }
    let file = repo.exclude_file();
    let mut text = fs::read_to_string(&file).unwrap_or_default();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "# Claude Code's local settings\n/{LOCAL_SETTINGS}\n"
    ));
    fs::write(&file, text).with_context(|| format!("can't write {}", file.display()))?;
    Ok(true)
}

/// Claude Code's own folder: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    dirs::home_dir().map(|h| h.join(".claude"))
}

/// The permission mode Claude Code sessions start in here, by the settings
/// files, and the file that sets it. None when no file sets one.
pub fn default_mode(top: &Path) -> Option<(String, PathBuf)> {
    let mut files = vec![top.join(LOCAL_SETTINGS), top.join(".claude/settings.json")];
    if let Some(d) = config_dir() {
        files.push(d.join("settings.json"));
    }
    files.into_iter().find_map(|f| {
        let v = read_settings(&f).ok()??;
        let mode = v["permissions"]["defaultMode"].as_str()?.to_string();
        Some((mode, f))
    })
}

/// The plugin as Claude Code installed it.
#[derive(Debug, Clone, Serialize)]
pub struct Installed {
    /// Like `eom@eo-mini`.
    pub key: String,
    pub path: PathBuf,
    /// False when the user settings switch it off.
    pub enabled: bool,
}

/// Finds the installed plugin in Claude Code's plugin record.
pub fn installed_plugin() -> Option<Installed> {
    let dir = config_dir()?;
    let record: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("plugins").join("installed_plugins.json")).ok()?,
    )
    .ok()?;
    let plugins = record
        .get("plugins")
        .and_then(Value::as_object)
        .or(record.as_object())?;
    let (key, entry) = plugins
        .iter()
        .find(|(k, _)| k.split('@').next() == Some(PLUGIN))?;
    // Newer records hold a list of installs per plugin, older ones one object.
    let install = match entry {
        Value::Array(a) => a.iter().find(|i| i["installPath"].is_string())?,
        other => other,
    };
    let path = PathBuf::from(install["installPath"].as_str()?);
    let enabled = read_settings(&dir.join("settings.json"))
        .ok()
        .flatten()
        .and_then(|s| s["enabledPlugins"][key.as_str()].as_bool())
        .unwrap_or(true);
    Some(Installed {
        key: key.clone(),
        path,
        enabled,
    })
}

/// The contracts a plugin folder's shim passes, from its `contracts=` line.
pub fn shim_contracts(plugin_root: &Path) -> Option<ContractRange> {
    let text = fs::read_to_string(plugin_root.join("bin").join("eom")).ok()?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("contracts="))
        .and_then(|r| ContractRange::parse(r.trim_matches(['"', '\''])).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_cover_the_test_command_and_keep_git_files_out() {
        let wt = Worktrees {
            folder: PathBuf::from("/data/eom/worktrees/p_1"),
            per_repo: true,
        };
        let r = proposed_rules(&wt, &["npm test".to_string()]);
        assert!(r.allow.contains(&"Bash(npm test)".to_string()));
        assert!(r.allow.contains(&"Bash(npm test *)".to_string()));
        assert!(r.allow.contains(&MCP_SERVER.to_string()));
        assert!(
            r.allow
                .contains(&"Edit(//data/eom/worktrees/p_1/**)".to_string())
        );
        assert!(
            r.allow
                .contains(&"Bash(cd /data/eom/worktrees/p_1/*)".to_string())
        );
        assert_eq!(
            r.deny,
            vec!["Edit(//data/eom/worktrees/p_1/*/*/.git)".to_string()]
        );
        assert_eq!(r.additional_directories, vec!["/data/eom/worktrees/p_1"]);
        let old = Worktrees {
            folder: PathBuf::from("/w/app/.eom/worktrees"),
            per_repo: false,
        };
        let r = proposed_rules(&old, &[]);
        assert_eq!(
            r.deny,
            vec!["Edit(//w/app/.eom/worktrees/*/.git)".to_string()]
        );
    }

    #[test]
    fn windows_paths_become_rule_paths() {
        assert_eq!(rule_path(Path::new("C:\\Users\\a\\eom")), "//c/Users/a/eom");
        assert_eq!(rule_path(Path::new("/home/a/eom/")), "//home/a/eom");
    }

    #[test]
    fn agents_for_the_shipped_roles() {
        assert_eq!(agent("implementer"), Some("eom:eom-implementer"));
        assert_eq!(agent("reviewer"), Some("eom:eom-reviewer"));
        assert_eq!(agent("planner"), Some("eom:eom-planner"));
        assert_eq!(agent("tester"), None);
    }
}
