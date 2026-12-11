//! `eom init`: makes a repository an EO Mini project (plan §3, §14 step 4).
//!
//! It writes `eom/project.yaml`, `eom/pipelines/minimal.yaml` and the default
//! actions, adds `.eom/` to `.git/info/exclude`, asks about `verify.copy`,
//! creates the project's store, and says that phase 1 commits run without
//! hooks or signing. It never overwrites a file that's already there, and it
//! commits nothing.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::git::Repo;
use crate::ids;
use crate::project::{self, EOM_DIR, ProjectConfig, VerifyConfig, WORKTREES_DIR};
use crate::store::Store;
use crate::templates;
use crate::validate;

#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    pub test_cmd: Option<String>,
    pub setup_cmd: Option<String>,
    pub base_branch: Option<String>,
    pub key_prefix: Option<String>,
    /// Files for `verify.copy`, given on the command line.
    pub verify_copy: Vec<String>,
    /// Copy nothing into the verify checkout, without asking.
    pub no_verify_copy: bool,
    /// Never ask; use what was given or detected.
    pub yes: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitReport {
    pub toplevel: PathBuf,
    pub written: Vec<String>,
    pub kept: Vec<String>,
    pub exclude_added: bool,
    pub store: PathBuf,
    pub store_created: bool,
    pub notes: Vec<String>,
    pub next_steps: Vec<String>,
    pub validation: validate::Report,
    /// The Claude Code permission rules still missing from
    /// `.claude/settings.local.json`, before any were written.
    pub permission_rules: crate::claude::Rules,
    /// Whether the person said yes and the rules were written.
    pub permissions_written: bool,
}

/// What `eom init` could tell about the project from its files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detected {
    pub tool: Option<&'static str>,
    pub test_cmd: Option<String>,
    pub setup_cmd: Option<String>,
    pub keep: Vec<String>,
    pub setup_inputs: Vec<String>,
}

/// Looks at the files at the top of the repository for a build tool.
pub fn detect(top: &Path) -> Detected {
    let has = |f: &str| top.join(f).exists();
    let existing = |fs: &[&str]| -> Vec<String> {
        fs.iter()
            .filter(|f| has(f))
            .map(|f| f.to_string())
            .collect()
    };
    if has("Cargo.toml") {
        return Detected {
            tool: Some("cargo"),
            test_cmd: Some("cargo test".into()),
            setup_cmd: None,
            keep: vec!["target".into()],
            setup_inputs: existing(&["Cargo.lock"]),
        };
    }
    if has("package.json") {
        let pkg: serde_json::Value = fs::read_to_string(top.join("package.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let has_test = pkg
            .get("scripts")
            .and_then(|s| s.get("test"))
            .and_then(|t| t.as_str())
            .is_some_and(|t| !t.contains("no test specified"));
        let (setup, lock, runner) = if has("pnpm-lock.yaml") {
            (
                "pnpm install --frozen-lockfile",
                "pnpm-lock.yaml",
                "pnpm test",
            )
        } else if has("yarn.lock") {
            ("yarn install --frozen-lockfile", "yarn.lock", "yarn test")
        } else if has("bun.lock") || has("bun.lockb") {
            (
                "bun install --frozen-lockfile",
                if has("bun.lock") {
                    "bun.lock"
                } else {
                    "bun.lockb"
                },
                "bun run test",
            )
        } else if has("package-lock.json") {
            ("npm ci", "package-lock.json", "npm test")
        } else {
            ("npm install", "package.json", "npm test")
        };
        return Detected {
            tool: Some("node"),
            test_cmd: has_test.then(|| runner.to_string()),
            setup_cmd: Some(setup.into()),
            keep: vec!["node_modules".into()],
            setup_inputs: vec![lock.to_string()],
        };
    }
    if has("go.mod") {
        return Detected {
            tool: Some("go"),
            test_cmd: Some("go test ./...".into()),
            setup_cmd: None,
            keep: vec![],
            setup_inputs: existing(&["go.sum"]),
        };
    }
    if has("pyproject.toml") || has("setup.py") || has("requirements.txt") {
        let (test, setup, inputs) = if has("uv.lock") {
            (
                "uv run pytest",
                Some("uv sync"),
                vec!["uv.lock".to_string()],
            )
        } else if has("poetry.lock") {
            (
                "poetry run pytest",
                Some("poetry install"),
                vec!["poetry.lock".to_string()],
            )
        } else {
            ("pytest", None, existing(&["requirements.txt"]))
        };
        return Detected {
            tool: Some("python"),
            test_cmd: Some(test.into()),
            setup_cmd: setup.map(str::to_string),
            keep: vec![".venv".into()],
            setup_inputs: inputs,
        };
    }
    if let Ok(mk) = fs::read_to_string(top.join("Makefile"))
        && mk.lines().any(|l| l.starts_with("test:"))
    {
        return Detected {
            tool: Some("make"),
            test_cmd: Some("make test".into()),
            ..Detected::default()
        };
    }
    Detected::default()
}

/// Untracked files at the top of the repository that tests often need (`.env` and friends).
pub fn verify_copy_candidates(repo: &Repo) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(&repo.toplevel)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n == ".env" || n.starts_with(".env."))
                .filter(|n| {
                    !n.ends_with(".example") && !n.ends_with(".sample") && !n.ends_with(".template")
                })
                .filter(|n| !repo.is_tracked(n))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// A key prefix from the repository's folder name: its letters and digits, upper case, up to 6.
pub fn derive_key_prefix(top: &Path) -> String {
    let name = top
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let letters: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .skip_while(|c| c.is_ascii_digit())
        .take(6)
        .collect();
    if project::valid_key_prefix(&letters) {
        letters
    } else {
        "EOM".to_string()
    }
}

fn yaml_scalar(v: Option<&str>) -> String {
    match v {
        None => "null".to_string(),
        Some(s) => serde_yaml_ng::to_string(s)
            .map(|y| y.trim_end().to_string())
            .unwrap_or_else(|_| format!("{s:?}")),
    }
}

fn yaml_list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| yaml_scalar(Some(s))).collect();
    format!("[{}]", parts.join(", "))
}

/// The text of `eom/project.yaml`, with a comment on each setting.
pub fn render_project_yaml(c: &ProjectConfig) -> String {
    let verify_setup = c.verify.setup.as_deref();
    format!(
        "# EO Mini project settings. Commit this file with the rest of eom/.
# Each item keeps the settings it started with; changes apply to new items.
project_id: {id}   # stable; with the repository's location it names the project's store
key_prefix: {prefix}   # item keys look like {prefix}-12
base_branch: {base}   # items branch from here
default_pipeline: {pipeline}   # the pipeline in eom/pipelines/ that new items use
test_cmd: {test}   # run by the `tests` check on every commit EO Mini makes
setup_cmd: {setup}   # run in a new worktree and in the verify checkout (installs dependencies)
verify:
  copy: {copy}   # untracked files the tests need, copied from the main checkout; never committed
  keep: {keep}   # folders kept between runs in the verify checkout
  setup: {vsetup}   # setup for the verify checkout; setup_cmd when null
  setup_inputs: {inputs}   # when one of these changes, setup runs again
",
        id = c.project_id,
        prefix = c.key_prefix,
        base = yaml_scalar(Some(&c.base_branch)),
        pipeline = yaml_scalar(Some(&c.default_pipeline)),
        test = yaml_scalar(c.test_cmd.as_deref()),
        setup = yaml_scalar(c.setup_cmd.as_deref()),
        copy = yaml_list(&c.verify.copy),
        keep = yaml_list(&c.verify.keep),
        vsetup = yaml_scalar(verify_setup),
        inputs = yaml_list(&c.verify.setup_inputs),
    )
}

struct Prompter {
    interactive: bool,
}

impl Prompter {
    fn ask(&self, question: &str, default: Option<&str>) -> Result<Option<String>> {
        if !self.interactive {
            return Ok(default.map(str::to_string));
        }
        match default {
            Some(d) => print!("{question} [{d}] (type - for none): "),
            None => print!("{question} (Enter for none): "),
        }
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let line = line.trim();
        Ok(match line {
            "" => default.map(str::to_string),
            "-" => None,
            other => Some(other.to_string()),
        })
    }

    fn yes_no(&self, question: &str) -> Result<bool> {
        if !self.interactive {
            return Ok(false);
        }
        print!("{question} [y/N]: ");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }
}

/// Adds `/.eom/` to the repository's `info/exclude`, once. Returns whether it added it.
pub fn add_exclude(repo: &Repo) -> Result<bool> {
    let file = repo.exclude_file();
    let current = fs::read_to_string(&file).unwrap_or_default();
    let present = current.lines().any(|l| {
        let l = l.trim();
        l == WORKTREES_DIR || l == ".eom/" || l == "/.eom" || l == "/.eom/"
    });
    if present {
        return Ok(false);
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    }
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# EO Mini item worktrees\n/.eom/\n");
    fs::write(&file, text).with_context(|| format!("can't write {}", file.display()))?;
    Ok(true)
}

/// Whether `/.eom/` is excluded already.
pub fn exclude_present(repo: &Repo) -> bool {
    repo.is_ignored(".eom/x")
}

fn tool_exclude_hints(tool: Option<&str>) -> Vec<String> {
    match tool {
        Some("node") => vec![
            "Item worktrees live in .eom/. Tools that don't read git's excludes may see them: add `.eom` to Jest's `testPathIgnorePatterns` or Vitest's `test.exclude`, to tsconfig's `exclude`, and to ESLint's ignores.".into(),
        ],
        Some("python") => vec![
            "Item worktrees live in .eom/. Add `.eom` to pytest's `norecursedirs` so tests aren't collected twice.".into(),
        ],
        Some("cargo") => vec![
            "Item worktrees live in .eom/. If your Cargo workspace lists members with a glob, add `.eom` to `exclude`.".into(),
        ],
        _ => vec![],
    }
}

/// Runs `eom init` in the repository containing `dir`.
pub fn run(dir: &Path, opts: &InitOptions) -> Result<InitReport> {
    let repo = Repo::discover(dir)?;
    let top = repo.toplevel.clone();
    let eom_dir = top.join(EOM_DIR);
    let interactive = !opts.yes && io::stdin().is_terminal() && io::stdout().is_terminal();
    let prompt = Prompter { interactive };

    if let Some(p) = &opts.key_prefix
        && !project::valid_key_prefix(p)
    {
        bail!(
            "`{p}` isn't a usable key prefix: an upper-case letter, then up to 9 upper-case letters or digits"
        );
    }

    let mut written = Vec::new();
    let mut kept = Vec::new();
    let mut notes = Vec::new();
    let project_file = eom_dir.join("project.yaml");
    let detected = detect(&top);

    let config = if project_file.exists() {
        let src = fs::read_to_string(&project_file)?;
        let config = ProjectConfig::parse(&src).with_context(|| {
            format!(
                "{} exists but can't be read; fix it or move it away, then run eom init again",
                project_file.display()
            )
        })?;
        kept.push("eom/project.yaml".to_string());
        config
    } else {
        let test_cmd = match &opts.test_cmd {
            Some(t) => Some(t.clone()).filter(|t| !t.trim().is_empty()),
            None => prompt.ask("Test command", detected.test_cmd.as_deref())?,
        };
        let setup_cmd = match &opts.setup_cmd {
            Some(s) => Some(s.clone()).filter(|s| !s.trim().is_empty()),
            None => prompt.ask(
                "Setup command for a new worktree (installs dependencies)",
                detected.setup_cmd.as_deref(),
            )?,
        };
        let candidates = verify_copy_candidates(&repo);
        let copy = if !opts.verify_copy.is_empty() {
            opts.verify_copy.clone()
        } else if opts.no_verify_copy || candidates.is_empty() {
            Vec::new()
        } else if interactive {
            let q = format!(
                "Your tests may need {}, which git doesn't track. Copy them from this checkout into the checkout where EO Mini runs the tests? EO Mini never commits them.",
                candidates.join(", ")
            );
            if prompt.yes_no(&q)? {
                candidates.clone()
            } else {
                Vec::new()
            }
        } else {
            notes.push(format!(
                "Found {} (not tracked by git). If the tests need it, list it under `verify.copy` in eom/project.yaml; EO Mini copies only what's listed there into the checkout where it runs the tests.",
                candidates.join(", ")
            ));
            Vec::new()
        };
        let config = ProjectConfig {
            project_id: ids::random_id("p_", 16),
            key_prefix: opts
                .key_prefix
                .clone()
                .unwrap_or_else(|| derive_key_prefix(&top)),
            base_branch: opts
                .base_branch
                .clone()
                .unwrap_or_else(|| repo.default_branch()),
            default_pipeline: "minimal".to_string(),
            test_cmd,
            setup_cmd,
            verify: VerifyConfig {
                copy,
                keep: detected.keep.clone(),
                setup: None,
                setup_inputs: detected.setup_inputs.clone(),
            },
        };
        fs::create_dir_all(&eom_dir)
            .with_context(|| format!("can't create {}", eom_dir.display()))?;
        fs::write(&project_file, render_project_yaml(&config))
            .with_context(|| format!("can't write {}", project_file.display()))?;
        written.push("eom/project.yaml".to_string());
        config
    };

    for (sub, files) in [
        ("pipelines", templates::INIT_PIPELINES),
        ("actions", templates::INIT_ACTIONS),
    ] {
        let d = eom_dir.join(sub);
        fs::create_dir_all(&d).with_context(|| format!("can't create {}", d.display()))?;
        for (name, src) in files {
            let path = d.join(name);
            let shown = format!("eom/{sub}/{name}");
            if path.exists() {
                kept.push(shown);
            } else {
                fs::write(&path, src).with_context(|| format!("can't write {}", path.display()))?;
                written.push(shown);
            }
        }
    }

    let exclude_added = add_exclude(&repo)?;

    let store_path = crate::paths::store_path(&config.project_id, &repo.common_dir)?;
    let store_created = !store_path.exists();
    let mut store = if store_created {
        Store::create(&store_path)?
    } else {
        Store::open(&store_path)?
    };
    store.migrate()?;
    if store.meta("project_id")?.is_none() {
        store.set_meta("project_id", &config.project_id)?;
        store.set_meta("git_common_dir", &repo.common_dir.to_string_lossy())?;
        store.set_meta("created_at", &ids::now_ms().to_string())?;
    }

    // Phase 1 commits: no hooks, no signing (plan §16).
    let hooks = repo.active_hooks();
    let signing = repo
        .config("commit.gpgsign")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let mut found = Vec::new();
    if !hooks.is_empty() {
        found.push(format!("git hooks ({})", hooks.join(", ")));
    }
    if signing {
        found.push("commit signing (commit.gpgsign)".to_string());
    }
    let mut hook_note = "In this version, the commits EO Mini makes on an item's branch run without git hooks and without signing. They stay local; from phase 2, when commits are pushed, eom init asks about both.".to_string();
    if !found.is_empty() {
        hook_note.push_str(&format!(" This repository has {}.", found.join(" and ")));
    }
    notes.push(hook_note);
    if config.test_cmd.is_none() {
        notes.push("No test command is set, so the `tests` check runs nothing and passes. Set `test_cmd` in eom/project.yaml so it checks the work.".to_string());
    }
    notes.extend(tool_exclude_hints(detected.tool));

    let validation = validate::validate_project_dir(&eom_dir, &top);

    // The Claude Code permission rules: shown, and written only on a yes (plan §9).
    let rules = crate::claude::proposed_rules(&top, config.test_cmd.as_deref());
    let permission_rules = crate::claude::missing_rules(&top, &rules).unwrap_or(rules);
    let mut permissions_written = false;
    if !permission_rules.is_empty() && interactive {
        println!(
            "For Claude Code, these permission rules let EO Mini's workers edit item worktrees and run the tests without asking each time:"
        );
        for r in &permission_rules.allow {
            println!("  allow {r}");
        }
        for r in &permission_rules.deny {
            println!("  deny  {r}");
        }
        if prompt.yes_no(&format!(
            "Add them to {}? It stays on this computer.",
            crate::claude::LOCAL_SETTINGS
        ))? {
            crate::claude::write_rules(&repo, &permission_rules)?;
            permissions_written = true;
        }
    }

    let mut next_steps = Vec::new();
    if !permission_rules.is_empty() && !permissions_written {
        next_steps.push(format!(
            "For Claude Code, show the person the {} permission rules `eom permissions` lists, and add them with `eom permissions --write` only if they say yes.",
            permission_rules.len()
        ));
    }
    if !repo.uncommitted(EOM_DIR).is_empty() {
        next_steps.push("Commit eom/ (git add eom && git commit -m \"Set up EO Mini\"), so items start from the committed rules.".to_string());
    }
    next_steps.push("Restart any agent session already open in this repository.".to_string());

    Ok(InitReport {
        toplevel: top,
        written,
        kept,
        exclude_added,
        store: store_path,
        store_created,
        notes,
        next_steps,
        validation,
        permission_rules,
        permissions_written,
    })
}
