//! Claude Code: EO Mini's plugin, the agents it ships, and the local
//! permission rules `eom init` proposes (plan §9, §13).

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

/// Permission rules for `.claude/settings.local.json`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    pub fn len(&self) -> usize {
        self.allow.len() + self.deny.len()
    }
}

fn both(prefix: &str) -> [String; 2] {
    [format!("Bash({prefix})"), format!("Bash({prefix} *)")]
}

/// The rules that let the driver and its workers run without a prompt
/// (plan §9): EO Mini's tools, edits in the item worktrees but never their
/// `.git` file, the test command, read-only git, and the read-only `eom`
/// commands the driver runs.
pub fn proposed_rules(top: &Path, test_cmd: Option<&str>) -> Rules {
    let mut allow = vec![
        MCP_SERVER.to_string(),
        "Edit(/.eom/worktrees/**)".to_string(),
        format!("Bash(cd {}/.eom/worktrees/*)", top.display()),
    ];
    if let Some(t) = test_cmd.map(str::trim).filter(|t| !t.is_empty()) {
        allow.extend(both(t));
    }
    for git in ["git status", "git diff", "git log", "git show"] {
        allow.extend(both(git));
    }
    allow.push("Bash(eom job wait *)".to_string());
    for eom in ["eom status", "eom log"] {
        allow.extend(both(eom));
    }
    Rules {
        allow,
        deny: vec!["Edit(/.eom/worktrees/*/.git)".to_string()],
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

/// The proposed rules that aren't in the repository's local settings yet.
pub fn missing_rules(top: &Path, rules: &Rules) -> Result<Rules> {
    let settings = read_settings(&top.join(LOCAL_SETTINGS))?.unwrap_or_else(|| json!({}));
    let allow = rule_list(&settings, "allow");
    let deny = rule_list(&settings, "deny");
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
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Written {
    pub file: PathBuf,
    pub added: Rules,
    /// Whether the file was added to `.git/info/exclude`.
    pub excluded: bool,
}

/// Adds the rules that are missing to `.claude/settings.local.json`, keeping
/// everything else in it, and keeps the file out of git. Only on the person's yes.
pub fn write_rules(repo: &Repo, rules: &Rules) -> Result<Written> {
    let top = &repo.toplevel;
    let file = top.join(LOCAL_SETTINGS);
    let mut settings = read_settings(&file)?.unwrap_or_else(|| json!({}));
    let added = missing_rules(top, rules)?;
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
        for (list, new) in [("allow", &added.allow), ("deny", &added.deny)] {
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
    let excluded = exclude_local_settings(repo)?;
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
        let r = proposed_rules(Path::new("/w/app"), Some("npm test"));
        assert!(r.allow.contains(&"Bash(npm test)".to_string()));
        assert!(r.allow.contains(&"Bash(npm test *)".to_string()));
        assert!(r.allow.contains(&MCP_SERVER.to_string()));
        assert!(
            r.allow
                .contains(&"Bash(cd /w/app/.eom/worktrees/*)".to_string())
        );
        assert_eq!(r.deny, vec!["Edit(/.eom/worktrees/*/.git)".to_string()]);
        let none = proposed_rules(Path::new("/w/app"), Some("  "));
        assert!(!none.allow.iter().any(|a| a.starts_with("Bash(  ")));
    }

    #[test]
    fn agents_for_the_shipped_roles() {
        assert_eq!(agent("implementer"), Some("eom:eom-implementer"));
        assert_eq!(agent("reviewer"), Some("eom:eom-reviewer"));
        assert_eq!(agent("planner"), Some("eom:eom-planner"));
        assert_eq!(agent("tester"), None);
    }
}
