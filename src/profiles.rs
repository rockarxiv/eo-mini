//! Test profiles: named sets of test commands a repository defines, so an
//! item can run only the tests for the part of the code it touches.
//!
//! A repository names its profiles under `test_profiles` (in `eom/repo.yaml`
//! or `eom/project.yaml`, or in its registry settings when it has no `eom/`):
//! a name and one command, or a list of commands run in turn. Two profiles
//! are built in and can't be redefined: `all` runs `test_cmd`, the whole
//! suite, and `none` runs no tests (a change to the docs, say).
//!
//! The agent that files an item picks one or more profiles for it
//! (`item_create`'s `test_profiles`); none picked means `all`. The `tests`
//! check and the implementer's own test run then use only those profiles'
//! commands. CI still runs everything on the pull request, so a failure
//! outside the profiles comes back to the item from there.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The built-in profile that runs the whole suite (`test_cmd`).
pub const ALL: &str = "all";
/// The built-in profile that runs no tests.
pub const NONE: &str = "none";

/// A profile's commands: one, or a list run in turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Commands {
    One(String),
    Many(Vec<String>),
}

impl Commands {
    /// The commands, trimmed, without empty ones.
    pub fn list(&self) -> Vec<String> {
        let all: Vec<&String> = match self {
            Commands::One(c) => vec![c],
            Commands::Many(v) => v.iter().collect(),
        };
        all.into_iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect()
    }
}

/// A repository's profiles, by name.
pub type Profiles = BTreeMap<String, Commands>;

/// Why a profile name can't be used, if it can't: the built-in names, and
/// names that aren't short lowercase words.
pub fn name_problem(name: &str) -> Option<String> {
    if name == ALL || name == NONE {
        return Some(format!(
            "`{name}` is a built-in test profile ({}), so it can't be defined again",
            if name == ALL {
                "the whole suite, test_cmd"
            } else {
                "no tests"
            }
        ));
    }
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    (!ok).then(|| {
        format!(
            "the test profile name `{name}` must be lowercase letters, digits, - and _, starting with a letter or digit, at most 40 characters"
        )
    })
}

/// Refuses profiles a repository can't define: a built-in or badly formed
/// name, or a profile with no command.
pub fn check_defined(profiles: &Profiles) -> Result<()> {
    for (name, cmds) in profiles {
        if let Some(why) = name_problem(name) {
            bail!("{why}");
        }
        if cmds.list().is_empty() {
            bail!("the test profile `{name}` has no command; give it one, or leave it out");
        }
    }
    Ok(())
}

/// The names a filing agent can pick from, built-ins first.
pub fn names(defined: &Profiles) -> Vec<String> {
    let mut v = vec![ALL.to_string(), NONE.to_string()];
    v.extend(
        defined
            .keys()
            .filter(|k| name_problem(k).is_none())
            .cloned(),
    );
    v
}

/// The profiles an item asked for, as the item keeps them: `None` for the
/// whole suite (nothing picked, or `all` among them), `["none"]` for no
/// tests, else the named profiles in the order given, once each. Refuses a
/// profile the repository doesn't define, and `none` with others.
pub fn choose(asked: &[String], defined: &Profiles) -> Result<Option<Vec<String>>> {
    let mut picked: Vec<String> = Vec::new();
    for a in asked {
        let a = a.trim();
        if a.is_empty() || picked.iter().any(|p| p == a) {
            continue;
        }
        picked.push(a.to_string());
    }
    if picked.is_empty() {
        return Ok(None);
    }
    let unknown: Vec<&String> = picked
        .iter()
        .filter(|p| {
            p.as_str() != ALL
                && p.as_str() != NONE
                && (!defined.contains_key(p.as_str()) || name_problem(p).is_some())
        })
        .collect();
    if !unknown.is_empty() {
        bail!(
            "the repository has no test profile {}; it has: {}. Profiles are defined under test_profiles in the repository's settings",
            unknown
                .iter()
                .map(|u| format!("`{u}`"))
                .collect::<Vec<_>>()
                .join(", "),
            names(defined).join(", ")
        );
    }
    if picked.iter().any(|p| p == NONE) && picked.len() > 1 {
        bail!("the test profile `none` runs no tests, so it can't be picked with others");
    }
    if picked.iter().any(|p| p == ALL) {
        return Ok(None);
    }
    Ok(Some(picked))
}

/// What the item's tests are: the commands its profiles run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The item's profiles; `None` for the whole suite.
    pub profiles: Option<Vec<String>>,
    /// The commands, in order, once each; empty for none.
    pub commands: Vec<String>,
    /// Profiles the item has that the repository no longer defines; the
    /// whole suite runs instead.
    pub missing: Vec<String>,
}

impl Plan {
    /// The item's tests: the whole suite (`test_cmd`) unless it picked
    /// profiles. A profile the rules no longer define falls back to the
    /// whole suite rather than running less than was asked for.
    pub fn of(chosen: Option<&[String]>, test_cmd: Option<&str>, defined: &Profiles) -> Plan {
        let whole = || {
            test_cmd
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| vec![c.to_string()])
                .unwrap_or_default()
        };
        let Some(chosen) = chosen.filter(|c| !c.is_empty()) else {
            return Plan {
                profiles: None,
                commands: whole(),
                missing: Vec::new(),
            };
        };
        if chosen.iter().any(|c| c == NONE) {
            return Plan {
                profiles: Some(vec![NONE.to_string()]),
                commands: Vec::new(),
                missing: Vec::new(),
            };
        }
        let missing: Vec<String> = chosen
            .iter()
            .filter(|c| c.as_str() != ALL && !defined.contains_key(c.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() || chosen.iter().any(|c| c == ALL) {
            return Plan {
                profiles: None,
                commands: whole(),
                missing,
            };
        }
        let mut commands: Vec<String> = Vec::new();
        for name in chosen {
            for c in defined[name.as_str()].list() {
                if !commands.contains(&c) {
                    commands.push(c);
                }
            }
        }
        Plan {
            profiles: Some(chosen.to_vec()),
            commands,
            missing,
        }
    }

    /// Runs only part of the suite, or none of it.
    pub fn is_partial(&self) -> bool {
        self.profiles.is_some()
    }

    /// The one shell command the `tests` check runs: the commands in turn,
    /// stopping at the first that fails. None when there's nothing to run.
    pub fn command(&self) -> Option<String> {
        match self.commands.len() {
            0 => None,
            1 => Some(self.commands[0].clone()),
            _ => Some(
                self.commands
                    .iter()
                    .map(|c| format!("( {c} )"))
                    .collect::<Vec<_>>()
                    .join(" && "),
            ),
        }
    }

    /// The profiles as a phrase: "the test profiles `core` and `docs`".
    pub fn profiles_text(&self) -> String {
        match &self.profiles {
            None => "the whole suite".to_string(),
            Some(p) => {
                let names: Vec<String> = p.iter().map(|n| format!("`{n}`")).collect();
                let list = match names.len() {
                    1 => names[0].clone(),
                    n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
                };
                if p.len() == 1 {
                    format!("the test profile {list}")
                } else {
                    format!("the test profiles {list}")
                }
            }
        }
    }

    /// How a brief names the item's tests (`{{test_cmd}}`).
    pub fn brief_text(&self) -> String {
        let cmds = || {
            self.commands
                .iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(", then ")
        };
        match &self.profiles {
            Some(p) if p.iter().any(|n| n == NONE) => {
                "none (the item's test profile is `none`, so its checks run no tests)".to_string()
            }
            Some(_) => format!(
                "{} ({}, picked for this item)",
                cmds(),
                self.profiles_text()
            ),
            None if self.commands.is_empty() => "the project names no test command in eom/project.yaml, so use the one its README, CI or build files use".to_string(),
            None => format!("{} (the project's test command)", cmds()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defined() -> Profiles {
        let mut p = Profiles::new();
        p.insert("core".into(), Commands::One("cargo test -p core".into()));
        p.insert(
            "web".into(),
            Commands::Many(vec!["npm test".into(), "cargo test -p core".into()]),
        );
        p
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn blank_or_all_is_the_whole_suite() {
        assert_eq!(choose(&[], &defined()).unwrap(), None);
        assert_eq!(choose(&s(&[" "]), &defined()).unwrap(), None);
        assert_eq!(choose(&s(&["core", "all"]), &defined()).unwrap(), None);
        let plan = Plan::of(None, Some("cargo test"), &defined());
        assert_eq!(plan.command().as_deref(), Some("cargo test"));
        assert!(!plan.is_partial());
    }

    #[test]
    fn named_profiles_run_their_commands_once_each() {
        let picked = choose(&s(&["web", "core", "web"]), &defined())
            .unwrap()
            .unwrap();
        assert_eq!(picked, s(&["web", "core"]));
        let plan = Plan::of(Some(&picked), Some("cargo test"), &defined());
        assert_eq!(plan.commands, s(&["npm test", "cargo test -p core"]));
        assert_eq!(
            plan.command().as_deref(),
            Some("( npm test ) && ( cargo test -p core )")
        );
        assert_eq!(plan.profiles_text(), "the test profiles `web` and `core`");
        assert!(
            plan.brief_text()
                .contains("`npm test`, then `cargo test -p core`")
        );
    }

    #[test]
    fn none_runs_nothing_and_stands_alone() {
        let picked = choose(&s(&["none"]), &defined()).unwrap();
        assert_eq!(picked, Some(s(&["none"])));
        let plan = Plan::of(picked.as_deref(), Some("cargo test"), &defined());
        assert_eq!(plan.command(), None);
        assert!(plan.is_partial());
        let e = choose(&s(&["none", "core"]), &defined()).unwrap_err();
        assert!(e.to_string().contains("can't be picked with others"), "{e}");
    }

    #[test]
    fn unknown_profiles_are_refused_with_the_names_there_are() {
        let e = choose(&s(&["api"]), &defined()).unwrap_err().to_string();
        assert!(
            e.contains("`api`") && e.contains("all, none, core, web"),
            "{e}"
        );
    }

    #[test]
    fn a_profile_gone_from_the_rules_runs_the_whole_suite() {
        let plan = Plan::of(Some(&s(&["api"])), Some("cargo test"), &defined());
        assert_eq!(plan.missing, s(&["api"]));
        assert_eq!(plan.command().as_deref(), Some("cargo test"));
        assert!(!plan.is_partial());
    }

    #[test]
    fn built_in_and_odd_names_can_t_be_defined() {
        let mut p = defined();
        p.insert("all".into(), Commands::One("x".into()));
        assert!(
            check_defined(&p)
                .unwrap_err()
                .to_string()
                .contains("built-in")
        );
        let mut p = defined();
        p.insert("Web UI".into(), Commands::One("x".into()));
        assert!(check_defined(&p).is_err());
        let mut p = defined();
        p.insert("docs".into(), Commands::Many(vec![" ".into()]));
        assert!(
            check_defined(&p)
                .unwrap_err()
                .to_string()
                .contains("no command")
        );
        assert!(check_defined(&defined()).is_ok());
    }
}
