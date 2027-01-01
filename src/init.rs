//! `eom init`: makes a repository an EO Mini project (plan §3, §14 step 4).
//!
//! It writes `eom/project.yaml`, `eom/pipelines/delivery.yaml` and the
//! default actions, adds `.eom/` to `.git/info/exclude`, asks about `verify.copy`,
//! the project's git hooks and commit signing, fills in the verify sandbox's
//! caches, creates the project's store, and runs the setup and tests once
//! under the sandbox. It never overwrites a file that's already there, and it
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
    /// Run setup and tests without the OS sandbox (`verify.sandbox: false`).
    pub no_sandbox: bool,
    /// Skip running the setup and tests once under the sandbox.
    pub no_dry_run: bool,
    /// Git hooks to run as a verify check, without asking.
    pub run_hooks: Vec<String>,
    /// Write `delivery.yaml` with the `approve-push` step, so each push
    /// waits for the person's yes.
    pub ask_before_push: bool,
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
    /// The setup and tests run once under the verify sandbox (plan §4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<crate::shipped::verify::DryRun>,
}

/// What `eom init` could tell about the project from its files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detected {
    pub tool: Option<&'static str>,
    pub test_cmd: Option<String>,
    pub setup_cmd: Option<String>,
    pub keep: Vec<String>,
    pub setup_inputs: Vec<String>,
    /// The build caches EO Mini keeps for the tool (`verify.caches`).
    pub caches: Vec<String>,
    /// What fills those caches before the tests run offline (`verify.setup`),
    /// when the setup command doesn't.
    pub verify_setup: Option<String>,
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
            caches: vec!["cargo".into()],
            verify_setup: Some("cargo fetch".into()),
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
            caches: vec!["npm".into()],
            verify_setup: None,
        };
    }
    if has("go.mod") {
        return Detected {
            tool: Some("go"),
            test_cmd: Some("go test ./...".into()),
            setup_cmd: None,
            keep: vec![],
            setup_inputs: existing(&["go.sum"]),
            caches: vec!["go".into()],
            verify_setup: Some("go mod download".into()),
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
            caches: vec!["pip".into()],
            verify_setup: None,
        };
    }
    if has("build.gradle") || has("build.gradle.kts") {
        let gradle = if has("gradlew") {
            "./gradlew"
        } else {
            "gradle"
        };
        return Detected {
            tool: Some("gradle"),
            test_cmd: Some(format!("{gradle} test")),
            setup_cmd: None,
            keep: vec![".gradle".into(), "build".into()],
            setup_inputs: existing(&["gradle.lockfile", "build.gradle", "build.gradle.kts"]),
            caches: vec!["gradle".into()],
            verify_setup: Some(format!("{gradle} dependencies")),
        };
    }
    if has("pom.xml") {
        return Detected {
            tool: Some("maven"),
            test_cmd: Some("mvn -o test".into()),
            setup_cmd: None,
            keep: vec!["target".into()],
            setup_inputs: vec!["pom.xml".into()],
            caches: vec!["maven".into()],
            verify_setup: Some("mvn dependency:go-offline".into()),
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
github_repo: {github}   # owner/name on GitHub, for pull requests; read from origin's URL when null
forge: {forge}   # where pull requests go when origin's URL doesn't say, like {{kind: gitlab, host: gitlab.example.com}}; kind is github or gitlab, host and repo come from origin when left out; github.com, gitlab.com and hosts named gitlab need nothing here
regular_pr_without_drafts: {regular}   # older pipelines on eom:publish@2 only: where GitHub doesn't allow draft PRs, open a regular one without asking you first
pr_title: {pr_title}   # the format of pull request titles, in quotes, like \"feat: {{title}} ({{ticket}})\"; {{title}} is the item's title and {{ticket}} its outside ticket or else its key; \"{{ticket}}: {{title}}\" when null
act_on_comments_from: {act_on}   # usernames of people or bots, a GitHub app as name[bot], like [\"jane.doe\", \"review-app[bot]\"], whose pull request comments and reviews go to the planner too; this only adds to everyone who can push to the repository, and anyone else's are only recorded
pr_labels: {pr_labels}   # labels for the pull requests EO Mini opens, like [\"automated\", \"needs review\"]; only labels the repository already has, since EO Mini creates none
pr_assignees: {pr_assignees}   # who the pull requests EO Mini opens are assigned to, in quotes, like [\"@me\", \"jane.doe\"]; \"@me\" is the account gh or glab is signed in as, and what null means too; [] for nobody
secret_patterns: {secret_patterns}   # regular expressions the secret scan looks for too, besides its built-in ones, by a name of yours, like {{acme-token: 'acme_[a-z0-9]{{32}}'}}; anyone who can read this file can read them, so keep one that gives away what it guards on this computer instead: eom repo update <name> --secret-pattern NAME=REGEX
test_cmd: {test}   # run by the `tests` check on every commit EO Mini makes
setup_cmd: {setup}   # run in a new worktree and in the verify checkout (installs dependencies)
setup_secrets: {setup_secrets}   # names of secrets setup gets as environment variables, to install private packages, like [NPM_TOKEN]; save each value on every computer with `eom secret set NPM_TOKEN`, never here; the tests don't get them
test_profiles: {profiles}   # named test commands an item can pick in place of the whole suite, like {{core: cargo test -p core}}; `all` (test_cmd) and `none` are built in
agents: {agents}   # more skills and MCP servers for a worker role, by the names your agent host knows, like {{implementer: {{skills: [rust-style], mcp_servers: [context7]}}}}; on Claude Code, run `eom install --agent claude` after a change
verify:
  copy: {copy}   # untracked files the tests need, copied from the main checkout; never committed
  keep: {keep}   # folders kept between runs in the verify checkout
  setup: {vsetup}   # setup for the verify checkout; setup_cmd when null
  setup_inputs: {inputs}   # when one of these changes, setup runs again
  sandbox: {sandbox}   # run setup and tests inside the OS sandbox (bwrap on Linux, sandbox-exec on macOS)
  network: {network}   # give the tests the network inside the sandbox (setup always has it)
  caches: {caches}   # build caches EO Mini owns for this project, in its data folder: npm, cargo, go, pip, gradle, maven
  env: {env}   # more environment variables passed into the sandbox, by name
  read: {read}   # folders in your home folder the sandbox may read (toolchains on PATH are found by themselves)
  hooks: {hooks}   # git hooks run as a check inside the sandbox: pre-commit, commit-msg
  size_limit_mb: {size_limit}   # new and binary files over this size fail the staged-files check (lockfiles are exempt)
  reuse_build: {reuse_build}   # each item's check runs reuse its own build folder (EOM_BUILD_DIR; CARGO_TARGET_DIR for cargo)
  jobs: {jobs}   # the most build jobs a check run starts at once; 0 for no limit, null for half the machine's CPUs
commits:
  sign: {sign}   # sign the commits EO Mini makes (eom init checks it works without a prompt)
",
        id = c.project_id,
        prefix = c.key_prefix,
        base = yaml_scalar(Some(&c.base_branch)),
        pipeline = yaml_scalar(Some(&c.default_pipeline)),
        github = yaml_scalar(c.github_repo.as_deref()),
        forge = c
            .forge
            .as_ref()
            .and_then(|f| serde_json::to_string(f).ok())
            .unwrap_or_else(|| "null".into()),
        regular = c.regular_pr_without_drafts,
        pr_title = c
            .pr_title
            .as_ref()
            .and_then(|f| serde_json::to_string(f).ok())
            .unwrap_or_else(|| "null".into()),
        act_on = serde_json::to_string(&c.act_on_comments_from).unwrap_or_else(|_| "[]".into()),
        pr_labels = serde_json::to_string(&c.pr_labels).unwrap_or_else(|_| "[]".into()),
        pr_assignees = serde_json::to_string(&c.pr_assignees).unwrap_or_else(|_| "null".into()),
        secret_patterns = serde_json::to_string(&c.secret_patterns).unwrap_or_else(|_| "{}".into()),
        test = yaml_scalar(c.test_cmd.as_deref()),
        setup = yaml_scalar(c.setup_cmd.as_deref()),
        setup_secrets = yaml_list(&c.setup_secrets),
        profiles = serde_json::to_string(&c.test_profiles).unwrap_or_else(|_| "{}".into()),
        agents = serde_json::to_string(&c.agents).unwrap_or_else(|_| "{}".into()),
        copy = yaml_list(&c.verify.copy),
        keep = yaml_list(&c.verify.keep),
        vsetup = yaml_scalar(verify_setup),
        inputs = yaml_list(&c.verify.setup_inputs),
        sandbox = c.verify.sandbox,
        network = c.verify.network,
        caches = yaml_list(&c.verify.caches),
        env = yaml_list(&c.verify.env),
        read = yaml_list(&c.verify.read),
        hooks = yaml_list(&c.verify.hooks),
        size_limit = c.verify.size_limit_mb,
        reuse_build = c.verify.reuse_build,
        jobs = c
            .verify
            .jobs
            .map(|j| j.to_string())
            .unwrap_or_else(|| "null".into()),
        sign = c.commits.sign,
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
        let (hooks, sign, mut git_notes) = hooks_and_signing(&repo, opts, &prompt)?;
        notes.append(&mut git_notes);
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
            default_pipeline: "delivery".to_string(),
            test_cmd,
            setup_cmd,
            setup_secrets: Vec::new(),
            test_profiles: Default::default(),
            agents: Default::default(),
            verify: VerifyConfig {
                copy,
                keep: detected.keep.clone(),
                setup: detected.verify_setup.clone(),
                setup_inputs: detected.setup_inputs.clone(),
                sandbox: !opts.no_sandbox,
                caches: detected.caches.clone(),
                hooks,
                ..VerifyConfig::default()
            },
            commits: project::CommitsConfig { sign },
            github_repo: None,
            forge: None,
            regular_pr_without_drafts: false,
            pr_title: None,
            act_on_comments_from: Vec::new(),
            pr_labels: Vec::new(),
            pr_assignees: Some(crate::pr_assignees::wanted(None)),
            secret_patterns: Default::default(),
        };
        fs::create_dir_all(&eom_dir)
            .with_context(|| format!("can't create {}", eom_dir.display()))?;
        fs::write(&project_file, render_project_yaml(&config))
            .with_context(|| format!("can't write {}", project_file.display()))?;
        written.push("eom/project.yaml".to_string());
        config
    };

    let (delivery, mut delivery_notes) = delivery_pipeline(&repo, opts.ask_before_push);
    let pipelines: Vec<(&str, String)> = vec![("delivery.yaml", delivery)];
    let actions: Vec<(&str, String)> = templates::INIT_ACTIONS
        .iter()
        .map(|(n, s)| (*n, s.to_string()))
        .collect();
    for (sub, files) in [("pipelines", pipelines), ("actions", actions)] {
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

    if written.iter().any(|w| w == "eom/pipelines/delivery.yaml") {
        notes.append(&mut delivery_notes);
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
    // Registers the project (phase 6), so `eom project show` lists it at
    // once. Best effort: the next command registers it otherwise.
    let found = crate::project::Project::find(&repo.toplevel);

    if kept.contains(&"eom/project.yaml".to_string()) {
        // An existing project.yaml isn't rewritten; say what it lacks.
        let hooks = repo.active_hooks();
        if !hooks.is_empty() && config.verify.hooks.is_empty() {
            notes.push(format!(
                "This repository has git hooks ({}), which EO Mini's commits skip. To run pre-commit or commit-msg as a check inside the verify sandbox, list them under `verify.hooks` in eom/project.yaml.",
                hooks.join(", ")
            ));
        }
        if signing_wanted(&repo) && !config.commits.sign {
            notes.push("This repository signs commits (commit.gpgsign), but EO Mini's commits are unsigned. Set `commits.sign: true` in eom/project.yaml if signing works without a prompt.".to_string());
        }
    }
    if cfg!(windows) && config.verify.sandbox {
        notes.push(format!("{}.", crate::sandbox::NONE_ON_WINDOWS));
    }
    if !config.verify.sandbox {
        notes.push("The verify sandbox is off (`verify.sandbox: false`), so the setup and the tests run in your normal environment, on code an agent wrote. Turn it back on once this machine has bwrap or sandbox-exec.".to_string());
    }
    if config.test_cmd.is_none() {
        notes.push("No test command is set, so the `tests` check runs nothing and passes. Set `test_cmd` in eom/project.yaml so it checks the work.".to_string());
    }
    notes.extend(tool_exclude_hints(detected.tool));

    let validation = validate::validate_project_dir(&eom_dir, &top);

    // The dry run: the setup and the tests once, under the sandbox (plan §4).
    let mut dry_run = None;
    if config.verify.sandbox && !opts.no_dry_run {
        let base = format!("refs/heads/{}^{{commit}}", config.base_branch);
        match crate::git::Safe::repo(&repo.common_dir).try_run(&["rev-parse", "--verify", "--quiet", &base]) {
            Some(commit) => {
                let data_dir = store_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let r = if config.setup_secrets.is_empty() {
                    Ok(Default::default())
                } else {
                    let names: Vec<&str> = config.setup_secrets.iter().map(String::as_str).collect();
                    crate::secrets::SecretStore {
                        conn: store.conn(),
                        project_id: store.meta("project_id")?.unwrap_or_default(),
                        data_dir: data_dir.clone(),
                    }
                    .values(&names)
                };
                let r = match r {
                    Ok(kept) => {
                        let secrets = crate::setup_secrets::SetupSecrets::new(&config.setup_secrets, &kept);
                        crate::shipped::verify::dry_run(&top, &repo.common_dir, &data_dir, &config, &commit, secrets)
                    }
                    Err(e) => crate::shipped::verify::DryRun {
                        setup: None,
                        tests: None,
                        error: Some(format!("{e:#}")),
                    },
                };
                notes.push(dry_run_note(&r));
                dry_run = Some(r);
            }
            None => notes.push(format!(
                "Didn't try the setup and tests {DRY_RUN_WHERE}: {} has no commit yet. Run `eom doctor` once it has one.",
                config.base_branch
            )),
        }
    }

    // The Claude Code permission rules: shown, and written only on a yes (plan §9).
    let (worktrees, tests) = match &found {
        crate::project::Found::Project(p) => crate::claude::Worktrees::of(p),
        _ => (
            crate::claude::Worktrees {
                folder: top.join(crate::project::WORKTREES_DIR).join("worktrees"),
                per_repo: false,
            },
            config.test_cmd.iter().cloned().collect(),
        ),
    };
    let rules = crate::claude::proposed_rules(&worktrees, &tests);
    let target = crate::claude::Target::local(&top);
    let permission_rules = crate::claude::missing_rules(&target.file, &rules).unwrap_or(rules);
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
        for d in &permission_rules.additional_directories {
            println!("  extra folder {d} (where item worktrees are)");
        }
        if prompt.yes_no(&format!(
            "Add them to {}? It stays on this computer.",
            crate::claude::LOCAL_SETTINGS
        ))? {
            crate::claude::write_rules(&target, &permission_rules)?;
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
        dry_run,
    })
}

/// `delivery.yaml` for this repository, and what to tell the person. It
/// pushes each verified, scanned commit and opens a PR on its own; with
/// `approve-push` only when the person asked to say yes before each push
/// (plan §4).
fn delivery_pipeline(repo: &Repo, ask_before_push: bool) -> (String, Vec<String>) {
    let origin = repo
        .config("remote.origin.url")
        .and_then(|u| crate::shipped::forge::Remote::from_url(&u));
    let mut notes = vec![format!(
        "New items use the `delivery` pipeline: it pushes the item's branch, opens a {} on {}, ready for review, and answers its comments.",
        origin.as_ref().map_or("pull request", |o| o.kind.pr_word()),
        origin.as_ref().map_or("GitHub", |o| o.kind.label()),
    )];
    match &origin {
        None => notes.push("EO Mini can't tell from origin's URL which forge this repository is on, and `delivery` pushes there and opens its pull requests there, so items here will stop at the push. Point origin at a GitHub or GitLab repository, or set `forge` in eom/project.yaml (kind: github or gitlab, and host for your company's own server), then sign in with `gh auth login` or `glab auth login`.".to_string()),
        Some(o) if o.kind != crate::shipped::forge::Kind::Github => notes.push(format!(
            "EO Mini reaches {} through `{}`; sign in with `{} auth login{}` if you haven't.",
            o.describe(),
            o.kind.cli(),
            o.kind.cli(),
            if o.host == o.kind.default_host() { String::new() } else { format!(" --hostname {}", o.host) },
        )),
        Some(_) => {}
    }
    if ask_before_push {
        notes.push(
            "`delivery` asks you before each push (its `approve-push` step), as you asked."
                .to_string(),
        );
        return (templates::delivery_with_approve_push(), notes);
    }
    let public = origin.as_ref().and_then(|o| {
        let public = match o.kind {
            crate::shipped::forge::Kind::Github => {
                let path = format!("repos/{}", o.repo);
                crate::github::gh(
                    &["api", &path, "--jq", ".private"],
                    std::time::Duration::from_secs(10),
                )
                .is_some_and(|p| p == "false")
            }
            _ => o.open().and_then(|f| f.is_public()).unwrap_or(false),
        };
        public.then(|| o.repo.clone())
    });
    if let Some(slug) = public {
        notes.push(format!("{slug} is public. `delivery` pushes each verified commit on its own once the secret scan passes; run `eom init --ask-before-push` instead if you want to say yes before each push."));
    }
    (templates::DELIVERY.to_string(), notes)
}

/// Where the dry run ran: Windows has no verify sandbox yet.
const DRY_RUN_WHERE: &str = if cfg!(windows) {
    "without a sandbox (Windows has none yet)"
} else {
    "under the verify sandbox"
};

fn dry_run_note(r: &crate::shipped::verify::DryRun) -> String {
    if let Some(e) = &r.error {
        return format!("The setup and tests couldn't run {DRY_RUN_WHERE}: {e}");
    }
    let mut parts = Vec::new();
    let mut ok = true;
    if let Some((passed, note)) = &r.setup {
        ok &= *passed;
        parts.push(format!("setup: {note}"));
    }
    if let Some((passed, note)) = &r.tests {
        ok &= *passed;
        parts.push(format!("tests: {note}"));
    }
    if parts.is_empty() {
        return if cfg!(windows) {
            "There's no setup or test command to try.".to_string()
        } else {
            "The verify sandbox starts; there's no setup or test command to try in it.".to_string()
        };
    }
    if ok {
        format!(
            "The setup and tests pass {DRY_RUN_WHERE} ({}).",
            parts.join("; ")
        )
    } else {
        format!(
            "{} on the base branch: {}. Fix this before starting items (eom/project.yaml's verify settings), or every verify will fail the same way.",
            if cfg!(windows) {
                "Without a sandbox,"
            } else {
                "Under the verify sandbox,"
            },
            parts.join("; ")
        )
    }
}

/// Whether the repository asks for signed commits.
fn signing_wanted(repo: &Repo) -> bool {
    repo.config("commit.gpgsign")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Asks which git hooks to run as a verify check, and whether EO Mini's
/// commits can be signed (plan §4). Returns `verify.hooks`, `commits.sign`
/// and notes for the person.
fn hooks_and_signing(
    repo: &Repo,
    opts: &InitOptions,
    prompt: &Prompter,
) -> Result<(Vec<String>, bool, Vec<String>)> {
    let mut notes = Vec::new();
    let found = repo.active_hooks();
    let runnable: Vec<String> = found
        .iter()
        .filter(|h| matches!(h.as_str(), "pre-commit" | "commit-msg"))
        .cloned()
        .collect();
    let hooks = if !opts.run_hooks.is_empty() {
        opts.run_hooks.clone()
    } else if runnable.is_empty() {
        Vec::new()
    } else if prompt.interactive {
        if prompt.yes_no(&format!(
            "EO Mini's own commits skip git hooks. Run this repository's {} hook(s) as a check inside the verify sandbox instead?",
            runnable.join(" and ")
        ))? {
            runnable.clone()
        } else {
            Vec::new()
        }
    } else {
        notes.push(format!(
            "This repository has git hooks ({}). EO Mini's commits skip them; to run {} as a check inside the verify sandbox, list them under `verify.hooks` in eom/project.yaml.",
            found.join(", "),
            runnable.join(" and ")
        ));
        Vec::new()
    };
    if !found.is_empty() && runnable.len() < found.len() {
        notes.push(format!(
            "EO Mini's commits skip git hooks; of this repository's hooks ({}), it can run only pre-commit and commit-msg as a check.",
            found.join(", ")
        ));
    }

    let mut sign = false;
    if signing_wanted(repo) {
        match try_signing(repo) {
            Ok(()) => {
                sign = true;
                notes.push("EO Mini signs its commits, as this repository asks (commit.gpgsign); a test signature worked without a prompt.".to_string());
            }
            Err(why) => {
                let q = format!(
                    "This repository signs commits, but a signature from a background process didn't work ({why}). Turn signing off for EO Mini's commits only?"
                );
                let off = !prompt.interactive || prompt.yes_no(&q)?;
                if off {
                    notes.push(format!(
                        "EO Mini's commits are unsigned: a signature from a background process didn't work ({why}). Your own commits are unchanged. Set `commits.sign: true` in eom/project.yaml once signing works without a prompt."
                    ));
                } else {
                    sign = true;
                    notes.push(format!(
                        "EO Mini will sign its commits, but a test signature didn't work ({why}), so its commits will fail until signing works from a background process without a prompt."
                    ));
                }
            }
        }
        if let Some(note) = crate::github::signed_commits_note(repo) {
            notes.push(note);
        }
    }
    Ok((hooks, sign, notes))
}

/// Makes a signed commit object, unattached to any branch, from a process
/// with no terminal, the way EO Mini's jobs commit.
fn try_signing(repo: &Repo) -> std::result::Result<(), String> {
    let safe = crate::git::Safe::repo(&repo.common_dir);
    let tree = safe
        .try_run(&["hash-object", "-t", "tree", "-w", "/dev/null"])
        .ok_or_else(|| "git can't write an empty tree".to_string())?;
    let mut cmd = safe.command(&["commit-tree", "-S", "-m", "EO Mini signing check", &tree]);
    cmd.env_remove("GPG_TTY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("can't run git: {e}"))?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.read_to_string(&mut err);
                }
                let line = err
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("it failed");
                return Err(line.trim().to_string());
            }
            Ok(None) if started.elapsed() > std::time::Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it waited for a prompt".to_string());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}
