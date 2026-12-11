//! `eom doctor`: checks the setup and says what to fix. Each slice adds its own checks.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::commands;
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
                .and_then(|e| fs::canonicalize(e).ok());
            let recorded = fs::canonicalize(&p).ok();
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

    match crate::git::version() {
        Some(v) => checks.push(ok(v)),
        None => checks.push(fail("git can't be run", "Install git.")),
    }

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

fn project_checks(p: &Project, checks: &mut Vec<Check>) {
    checks.push(ok(format!(
        "Project {} in {}",
        p.config.project_id,
        p.repo.toplevel.display()
    )));

    let report = validate::validate_project_dir(&p.eom_dir, &p.repo.toplevel);
    let errors = report.errors().count();
    let warnings = report.findings.len() - errors;
    if errors > 0 {
        checks.push(fail(
            format!("eom validate finds {errors} error(s) in eom/"),
            "Run `eom validate` to see them.",
        ));
    } else if warnings > 0 {
        checks.push(warn(
            format!("eom validate finds {warnings} warning(s) in eom/"),
            "Run `eom validate` to see them.",
        ));
    } else {
        checks.push(ok("eom/ validates"));
    }

    match p.store_path() {
        Err(e) => checks.push(fail(format!("{e:#}"), "Check the data folder.")),
        Ok(path) if !path.exists() => checks.push(fail(
            format!("no store at {}", path.display()),
            "Run `eom init` again to create it.",
        )),
        Ok(path) => match Store::open_read_only(&path).and_then(|s| s.compat()) {
            Ok(Compat::Current) => checks.push(ok(format!(
                "Store at schema {SCHEMA_VERSION} ({})",
                path.display()
            ))),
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

    if init::exclude_present(&p.repo) {
        checks.push(ok(".eom/ is excluded from git"));
    } else {
        checks.push(fail(
            ".eom/ isn't excluded from git, so item worktrees would show as untracked",
            "Run `eom init` again; it adds /.eom/ to .git/info/exclude.",
        ));
    }

    let rel = p
        .eom_dir
        .strip_prefix(&p.repo.toplevel)
        .map(|r| r.to_string_lossy().to_string())
        .unwrap_or_else(|_| EOM_DIR.to_string());
    if !p.repo.is_tracked(&format!("{rel}/project.yaml")) {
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
