//! `eom/project.yaml` and finding the project a command runs in.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::paths;
use crate::registry::{ProjectRow, Registry, RepoRow, Via};

/// The folder, at the top of the working tree, that holds the committed settings.
pub const EOM_DIR: &str = "eom";
/// Where item worktrees go, inside the repository (excluded from git).
pub const WORKTREES_DIR: &str = ".eom";

/// `eom/project.yaml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// A stable id; with the git common dir it names the project's store.
    /// Only in `eom/project.yaml`: from phase 6 the registry holds the
    /// project, and `eom/repo.yaml` has no id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    /// Item keys look like `EOM-12`. Only in `eom/project.yaml`, as above.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_prefix: String,
    /// Items branch from here.
    pub base_branch: String,
    /// The pipeline `item_create` uses when none is named.
    #[serde(default = "default_pipeline")]
    pub default_pipeline: String,
    /// Run on each verified commit by the `tests` check.
    #[serde(default)]
    pub test_cmd: Option<String>,
    /// Run in a new worktree and in the verify checkout.
    #[serde(default)]
    pub setup_cmd: Option<String>,
    /// The saved secrets setup gets as environment variables, by name; the
    /// tests never get them (`crate::setup_secrets`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_secrets: Vec<String>,
    /// Named sets of test commands an item can pick in place of the whole
    /// suite (`crate::profiles`); `all` and `none` are built in.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub test_profiles: crate::profiles::Profiles,
    #[serde(default)]
    pub verify: VerifyConfig,
    #[serde(default, skip_serializing_if = "CommitsConfig::is_default")]
    pub commits: CommitsConfig,
    /// The GitHub repository pull requests go to, as `owner/name`; taken from
    /// `origin`'s URL when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    /// The forge pull requests go to, when `origin`'s URL doesn't say:
    /// `kind` (`github` or `gitlab`), `host` and `repo`, each taken from
    /// `origin` when left out (`shipped::forge::ForgeConfig`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<crate::shipped::forge::ForgeConfig>,
    /// `publish@2`: when the repository doesn't allow draft PRs, open a
    /// regular one without asking. Off unless set: the person decides.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regular_pr_without_drafts: bool,
    /// The format of new pull requests' titles, like
    /// `feat: {title} ({ticket})` (`crate::pr_description::title_as`);
    /// `<ticket or key>: <title>` when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    /// Usernames whose pull request comments and reviews turn into work
    /// besides those of everyone who can push (`crate::commenters`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub act_on_comments_from: Vec<String>,
    /// The labels `publish` puts on the pull requests it opens
    /// (`crate::pr_labels`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_labels: Vec<String>,
    /// Whom `publish` assigns the pull requests it opens to: `@me`, the
    /// account it opens them with, when not set, and nobody when empty
    /// (`crate::pr_assignees`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_assignees: Option<Vec<String>>,
    /// Patterns the secret scan looks for besides its built-in ones
    /// (`crate::secret_patterns`).
    #[serde(
        default,
        deserialize_with = "crate::secret_patterns::deserialize",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub secret_patterns: crate::secret_patterns::SecretPatterns,
    /// Extra skills and MCP servers each role's worker agent gets
    /// (`crate::agents`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agents: crate::agents::Agents,
}

/// How EO Mini makes its own commits (plan §4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommitsConfig {
    /// Sign EO Mini's commits. `eom init` turns it on only when a signed
    /// commit can be made without a prompt.
    #[serde(default)]
    pub sign: bool,
}

impl CommitsConfig {
    pub fn is_default(&self) -> bool {
        self == &CommitsConfig::default()
    }
}

fn default_pipeline() -> String {
    "delivery".to_string()
}

/// The verify options in `project.yaml` (plan §7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VerifyConfig {
    /// Untracked files the tests need, copied from the main checkout and never committed.
    #[serde(default)]
    pub copy: Vec<String>,
    /// Folders `git clean` keeps in the verify checkout between runs.
    #[serde(default)]
    pub keep: Vec<String>,
    /// The setup command for the verify checkout; `setup_cmd` when not set.
    #[serde(default)]
    pub setup: Option<String>,
    /// When one of these changes, setup runs again.
    #[serde(default)]
    pub setup_inputs: Vec<String>,
    /// Run setup and tests inside the OS sandbox (plan §4). Only the person
    /// turns it off, for a machine that has no sandbox.
    #[serde(default = "yes")]
    pub sandbox: bool,
    /// Give the tests the network inside the sandbox.
    #[serde(default)]
    pub network: bool,
    /// The build caches EO Mini owns for this project (`npm`, `cargo`, `go`,
    /// `pip`, `gradle`, `maven`).
    #[serde(default)]
    pub caches: Vec<String>,
    /// Environment variables passed into the sandbox besides the usual ones.
    #[serde(default)]
    pub env: Vec<String>,
    /// Folders the sandbox shows read-only though they're in the home folder.
    #[serde(default)]
    pub read: Vec<String>,
    /// Git hooks run as a check inside the sandbox (`pre-commit`, `commit-msg`).
    #[serde(default)]
    pub hooks: Vec<String>,
    /// New and binary files over this many megabytes fail `staged-files`;
    /// lockfiles are exempt.
    #[serde(default = "size_limit")]
    pub size_limit_mb: u64,
    /// Keep a build folder for each item, beside its verify checkout, that
    /// the item's check runs reuse (`EOM_BUILD_DIR` points at it, and
    /// `CARGO_TARGET_DIR` at its `cargo` folder). Off, each run builds from
    /// cold in the checkout.
    #[serde(default = "yes")]
    pub reuse_build: bool,
    /// The most build jobs a check run starts at once (`CARGO_BUILD_JOBS`,
    /// `CMAKE_BUILD_PARALLEL_LEVEL`, `EOM_JOBS`); 0 for no limit. Unset, half
    /// the machine's CPUs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<u32>,
}

fn yes() -> bool {
    true
}

fn size_limit() -> u64 {
    crate::shipped::verify::DEFAULT_SIZE_LIMIT_MB
}

impl Default for VerifyConfig {
    fn default() -> VerifyConfig {
        VerifyConfig {
            copy: Vec::new(),
            keep: Vec::new(),
            setup: None,
            setup_inputs: Vec::new(),
            sandbox: true,
            network: false,
            caches: Vec::new(),
            env: Vec::new(),
            read: Vec::new(),
            hooks: Vec::new(),
            size_limit_mb: size_limit(),
            reuse_build: true,
            jobs: None,
        }
    }
}

impl ProjectConfig {
    pub fn parse(src: &str) -> Result<ProjectConfig, serde_yaml_ng::Error> {
        serde_yaml_ng::from_str(src)
    }
}

/// A repository that `eom init` has set up.
#[derive(Debug, Clone)]
pub struct Project {
    pub repo: Repo,
    /// The `eom/` folder the settings were read from.
    pub eom_dir: PathBuf,
    pub config: ProjectConfig,
    /// The project as the registry has it, and how this command found it
    /// (phase 6). `None` only where the registry can't be read or written,
    /// as inside a host's command sandbox before the first registration.
    pub registered: Option<Registered>,
}

/// A project's registry rows and how it was found.
#[derive(Debug, Clone)]
pub struct Registered {
    pub project: ProjectRow,
    pub repo: RepoRow,
    pub via: Via,
}

/// Which project a command or session works in, and how it was found, as
/// `eom status` and `project_status` report it.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// The repository this command runs in, by its name in the project.
    pub repo: String,
    pub found_by: Via,
    /// `found_by` as a sentence.
    pub how: String,
}

/// The settings files, newest first: `eom/repo.yaml` from phase 6, and
/// `eom/project.yaml` before it.
pub const SETTINGS_FILES: [&str; 2] = ["repo.yaml", "project.yaml"];

/// Whether the repository keeps `eom/` (at `rel`, from the top of the
/// working tree) out of git on purpose: its settings file is ignored, by a
/// `.gitignore` or `.git/info/exclude`, and not tracked. Such a repository
/// runs items on the working tree's rules, and there's nothing to commit.
pub fn eom_kept_out_of_git(repo: &crate::git::Repo, rel: &str) -> bool {
    SETTINGS_FILES.iter().any(|f| {
        let path = format!("{rel}/{f}");
        repo.is_ignored(&path) && !repo.is_tracked(&path)
    })
}

/// Whether git tracks a settings file under `rel`, from the top of the
/// working tree.
pub fn settings_tracked(repo: &Repo, rel: &str) -> bool {
    SETTINGS_FILES
        .iter()
        .any(|f| repo.is_tracked(&format!("{rel}/{f}")))
}

/// Whether `eom/` holds EO Mini files besides its settings: a pipeline, an
/// action, a role, a script or allowed findings.
fn holds_rules(eom_dir: &Path) -> bool {
    let yaml_in = |sub: &str| {
        fs::read_dir(eom_dir.join(sub)).is_ok_and(|d| {
            d.flatten().any(|e| {
                matches!(
                    e.path().extension().and_then(|x| x.to_str()),
                    Some("yaml" | "yml")
                )
            })
        })
    };
    [
        "pipelines",
        "actions",
        crate::roles::DIR,
        crate::custom::DIR,
    ]
    .into_iter()
    .any(yaml_in)
        || eom_dir.join(crate::scan::ALLOWED_FINDINGS_FILE).is_file()
}

/// What a command finds where it runs.
pub enum Found {
    NotARepo(String),
    NotSetUp(Repo),
    /// `eom/project.yaml` exists but can't be read.
    Broken(Repo, PathBuf, String),
    Project(Box<Project>),
}

impl Project {
    /// Looks for `eom/project.yaml` in this working tree, then in the main one
    /// (a linked worktree of an item may predate the first commit of `eom/`).
    pub fn find(dir: &Path) -> Found {
        let repo = match Repo::discover(dir) {
            Ok(r) => r,
            Err(e) => return Found::NotARepo(e.to_string()),
        };
        let mut candidates = vec![repo.toplevel.join(EOM_DIR)];
        if let Some(main) = &repo.main_toplevel
            && main != &repo.toplevel
        {
            candidates.push(main.join(EOM_DIR));
        }
        for eom_dir in candidates {
            for name in SETTINGS_FILES {
                let file = eom_dir.join(name);
                let Ok(src) = fs::read_to_string(&file) else {
                    continue;
                };
                let config = match ProjectConfig::parse(&src) {
                    Ok(c) => c,
                    Err(e) => return Found::Broken(repo, file, e.to_string()),
                };
                return match register(&repo, config) {
                    Ok(Some((config, registered))) => Found::Project(Box::new(Project {
                        repo,
                        eom_dir,
                        config,
                        registered,
                    })),
                    // `eom/repo.yaml` in a repository no project holds yet.
                    Ok(None) => Found::NotSetUp(repo),
                    Err(e) => Found::Broken(repo, file, format!("{e:#}")),
                };
            }
        }
        // A repository added to a project without `eom/` (phase 6).
        match without_eom(&repo) {
            Ok(Some(p)) => Found::Project(Box::new(p)),
            Ok(None) => Found::NotSetUp(repo),
            Err(e) => {
                let file = crate::registry::path().unwrap_or_default();
                Found::Broken(repo, file, format!("{e:#}"))
            }
        }
    }

    /// Finds the project a session works in (plan §3): the project
    /// `EOM_PROJECT` or `--project` names, else the registered repository
    /// the folder is in, else a project whose home folder holds it. A named
    /// or home-folder project is used through its repository while it has
    /// just one; with several, the session has no project yet.
    pub fn find_for_session(dir: &Path, flag: Option<&str>) -> (Found, Option<Via>) {
        Project::find_for_session_bound(dir, flag, None)
    }

    /// As `find_for_session`, with the project this session chose with
    /// `project_use` last: `bound` where the server holds it, else the
    /// registry's binding for the host session.
    pub fn find_for_session_bound(
        dir: &Path,
        flag: Option<&str>,
        bound: Option<&str>,
    ) -> (Found, Option<Via>) {
        let named = match flag.filter(|f| !f.trim().is_empty()) {
            Some(f) => Some((f.trim().to_string(), Via::Flag)),
            None => std::env::var("EOM_PROJECT")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(|v| (v.trim().to_string(), Via::Env)),
        };
        if let Some((name, via)) = named {
            return match first_repo_of(&name) {
                Ok(path) => (with_via(Project::find(&path), via), Some(via)),
                Err(e) => (Found::NotARepo(format!("{e:#}")), Some(via)),
            };
        }
        let found = Project::find(dir);
        if matches!(found, Found::Project(_)) {
            return (found, Some(Via::Repository));
        }
        let home = Registry::open_read_only()
            .ok()
            .flatten()
            .and_then(|r| r.project_by_home_folder(dir).ok().flatten());
        if let Some(p) = home
            && let Ok(path) = first_repo_of(&p.id)
        {
            return (
                with_via(Project::find(&path), Via::HomeFolder),
                Some(Via::HomeFolder),
            );
        }
        let bound = match bound {
            Some(id) => Some(id.to_string()),
            None => bound_project().map(|p| p.id),
        };
        if let Some(id) = bound {
            return match first_repo_of(&id) {
                Ok(path) => (with_via(Project::find(&path), Via::Bound), Some(Via::Bound)),
                Err(e) => (Found::NotARepo(format!("{e:#}")), Some(Via::Bound)),
            };
        }
        (found, None)
    }

    /// The registry's id for the project, or the file's where it isn't
    /// registered.
    pub fn id(&self) -> &str {
        match &self.registered {
            Some(r) => &r.project.id,
            None => &self.config.project_id,
        }
    }

    /// Which project this is and how it was found, once it's registered.
    pub fn info(&self) -> Option<ProjectInfo> {
        self.registered.as_ref().map(|r| ProjectInfo {
            id: r.project.id.clone(),
            name: r.project.name.clone(),
            repo: r.repo.name.clone(),
            found_by: r.via,
            how: r.via.describe().to_string(),
        })
    }

    /// Records how a session found the project.
    pub fn set_via(&mut self, via: Via) {
        if let Some(r) = &mut self.registered {
            r.via = via;
        }
    }

    /// Whether this repository needs no `eom/` of its own: the registry
    /// holds its settings, and its items run the shipped pipelines. Not
    /// when git still has a settings file for it, here or on the base
    /// branch, or `eom/` holds other EO Mini files: then the settings file
    /// went missing.
    pub fn runs_shipped(&self) -> bool {
        let ctx = self.home_repo();
        if self.registered.is_none() || ctx.has_eom {
            return false;
        }
        let base = crate::branches::branch_commit(&ctx.top(), &ctx.config.base_branch);
        crate::snapshot::runs_shipped(&ctx, base.as_deref())
            && !settings_tracked(&self.repo, EOM_DIR)
            && !holds_rules(&self.eom_dir)
    }

    pub fn store_path(&self) -> Result<PathBuf> {
        if let Some(r) = &self.registered {
            return Ok(r.project.store_dir.join("store.db"));
        }
        paths::store_path(&self.config.project_id, &self.repo.common_dir)
            .context("can't work out where the store lives")
    }
}

/// Looks the repository up in the registry, registering a phase 5
/// repository on first sight, and fills the config's project id and key
/// prefix from the project. `None` for an `eom/repo.yaml` that no project
/// holds. Where the registry can't be written (a host's command sandbox),
/// it reads it; where it can't be read either, a `project.yaml` repository
/// carries on as before phase 6.
fn register(
    repo: &Repo,
    mut config: ProjectConfig,
) -> Result<Option<(ProjectConfig, Option<Registered>)>> {
    let found = match Registry::open() {
        Ok(reg) => match reg.repo_by_common_dir(&repo.common_dir)? {
            Some((project, mut row)) => {
                // Best effort: a stale copy only affects `eom doctor`.
                let _ = reg.sync_repo_settings(&mut row, &config);
                Some((project, row))
            }
            None if !config.project_id.is_empty() => Some(reg.register_single(repo, &config)?),
            None => None,
        },
        Err(_) => Registry::open_read_only()
            .ok()
            .flatten()
            .and_then(|reg| reg.repo_by_common_dir(&repo.common_dir).ok().flatten()),
    };
    match found {
        Some((project, row)) => {
            config.project_id = project.store_project_id.clone();
            config.key_prefix = project.key_prefix.clone();
            Ok(Some((
                config,
                Some(Registered {
                    project,
                    repo: row,
                    via: Via::Repository,
                }),
            )))
        }
        None if config.project_id.is_empty() => Ok(None),
        None => Ok(Some((config, None))),
    }
}

/// The project the host session this process runs under chose with
/// `project_use`, as the registry keeps it.
pub fn bound_project() -> Option<crate::registry::ProjectRow> {
    let host = crate::proc::host_session()?;
    let reg = Registry::open_read_only().ok().flatten()?;
    reg.bound_project(host.pid, host.start).ok().flatten()
}

/// The path of a project's first repository, which a session that named
/// the project works through; each item still runs in its own.
pub fn first_repo_of(name: &str) -> Result<PathBuf> {
    let reg = Registry::open_read_only()?
        .ok_or_else(|| anyhow::anyhow!("no EO Mini project is registered yet"))?;
    let p = reg
        .project(name)?
        .ok_or_else(|| anyhow::anyhow!("there's no EO Mini project named {name}"))?;
    let repos = reg.repos(&p.id)?;
    match repos.first() {
        Some(r) => Ok(r.path.clone()),
        None => anyhow::bail!(
            "the project {} has no repositories yet; add one with repo_add or `eom repo add`",
            p.name
        ),
    }
}

/// A registered repository with no settings file: its project, with the
/// settings the registry keeps for it.
fn without_eom(repo: &Repo) -> Result<Option<Project>> {
    let Some(reg) = Registry::open_read_only()? else {
        return Ok(None);
    };
    let Some((project, row)) = reg.repo_by_common_dir(&repo.common_dir)? else {
        return Ok(None);
    };
    let mut config = crate::repos::settings_config(&row)?;
    config.project_id = project.store_project_id.clone();
    config.key_prefix = project.key_prefix.clone();
    let top = repo
        .main_toplevel
        .clone()
        .unwrap_or_else(|| repo.toplevel.clone());
    Ok(Some(Project {
        repo: repo.clone(),
        eom_dir: top.join(EOM_DIR),
        config,
        registered: Some(Registered {
            project,
            repo: row,
            via: Via::Repository,
        }),
    }))
}

fn with_via(found: Found, via: Via) -> Found {
    match found {
        Found::Project(mut p) => {
            p.set_via(via);
            Found::Project(p)
        }
        other => other,
    }
}

/// Whether `name` can name a repository in a project (`api`, `web-client`).
pub fn valid_repo_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether a project id has the shape `eom init` writes.
pub fn valid_project_id(id: &str) -> bool {
    id.len() >= 6
        && id.len() <= 64
        && id.starts_with("p_")
        && id[2..].chars().all(|c| c.is_ascii_alphanumeric())
}

/// Whether a key prefix is usable: an upper-case letter, then up to 9 letters or digits.
pub fn valid_key_prefix(p: &str) -> bool {
    let mut chars = p.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && p.len() <= 10
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}
