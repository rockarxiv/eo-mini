//! `eom/project.yaml` and finding the project a command runs in.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::paths;

/// The folder, at the top of the working tree, that holds the committed settings.
pub const EOM_DIR: &str = "eom";
/// Where item worktrees go, inside the repository (excluded from git).
pub const WORKTREES_DIR: &str = ".eom";

/// `eom/project.yaml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// A stable id; with the git common dir it names the project's store.
    pub project_id: String,
    /// Item keys look like `EOM-12`.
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
    #[serde(default)]
    pub verify: VerifyConfig,
    #[serde(default, skip_serializing_if = "CommitsConfig::is_default")]
    pub commits: CommitsConfig,
    /// The GitHub repository pull requests go to, as `owner/name`; taken from
    /// `origin`'s URL when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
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
    "minimal".to_string()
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
            let file = eom_dir.join("project.yaml");
            let Ok(src) = fs::read_to_string(&file) else {
                continue;
            };
            return match ProjectConfig::parse(&src) {
                Ok(config) => Found::Project(Box::new(Project {
                    repo,
                    eom_dir,
                    config,
                })),
                Err(e) => Found::Broken(repo, file, e.to_string()),
            };
        }
        Found::NotSetUp(repo)
    }

    pub fn store_path(&self) -> Result<PathBuf> {
        paths::store_path(&self.config.project_id, &self.repo.common_dir)
            .context("can't work out where the store lives")
    }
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
