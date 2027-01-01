//! The repository an item is worked in (plan §3, "Projects and
//! repositories", phase 6).
//!
//! A project has one or more repositories in the registry. Each item
//! records its repository's name; an item made before phase 6 has none and
//! belongs to the project's first repository. A repository keeps its own
//! `eom/` or, without one, runs the shipped pipelines on the settings the
//! registry holds for it.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};

use crate::git::Repo;
use crate::project::{EOM_DIR, Project, ProjectConfig, SETTINGS_FILES};
use crate::registry::{self, Registry, RepoRow};

/// One repository of the project, as an item works in it.
#[derive(Debug, Clone)]
pub struct RepoCtx {
    /// Its name in the project; empty where the project isn't registered.
    pub name: String,
    pub repo: Repo,
    /// `eom/` in its main checkout, whether or not it exists.
    pub eom_dir: PathBuf,
    /// Its settings as the working tree has them, or from the registry
    /// when it has no settings file.
    pub config: ProjectConfig,
    /// Whether the working tree has a settings file under `eom/`.
    pub has_eom: bool,
    pub row: Option<RepoRow>,
    /// The project's first repository, which holds the items made before
    /// phase 6 and keeps the project's original caches.
    pub first: bool,
}

impl RepoCtx {
    /// The main checkout, where the repository's worktrees are made.
    pub fn top(&self) -> PathBuf {
        self.repo
            .main_toplevel
            .clone()
            .unwrap_or_else(|| self.repo.toplevel.clone())
    }

    /// The GitHub repository its pull requests go to, as `owner/name`.
    pub fn github_repo(&self) -> Option<String> {
        self.forge().and_then(|f| f.github_repo())
    }

    /// The forge its pull requests go to.
    pub fn forge(&self) -> Option<crate::shipped::forge::Remote> {
        crate::shipped::forge::Remote::for_repo(&self.config, &self.repo)
    }

    /// Whether the shipped `delivery` asks before each push here: only when
    /// the person asked for that in the registry (`ask_before_push`).
    pub fn approve_push(&self) -> bool {
        self.row
            .as_ref()
            .is_some_and(|r| r.settings.ask_before_push)
    }

    /// What the secret scan looks for in an item of this repository besides
    /// the built-in rules: the patterns in the item's rules, and those kept
    /// on this computer as they are now.
    pub fn secret_patterns(
        &self,
        rules: &ProjectConfig,
    ) -> Vec<crate::secret_patterns::SecretPattern> {
        crate::secret_patterns::for_item(
            &rules.secret_patterns,
            self.row.as_ref().map(|r| &r.settings.secret_patterns),
        )
    }

    /// Who reviews the PRs EO Mini opens here, as the person said: missing
    /// until they say, empty for nobody.
    pub fn reviewers(&self) -> Option<Vec<String>> {
        self.row.as_ref().and_then(|r| r.settings.reviewers.clone())
    }
}

impl Project {
    /// The repository this command found the project by.
    pub fn home_repo(&self) -> RepoCtx {
        RepoCtx {
            name: self
                .registered
                .as_ref()
                .map(|r| r.repo.name.clone())
                .unwrap_or_default(),
            repo: self.repo.clone(),
            eom_dir: self.eom_dir.clone(),
            config: self.config.clone(),
            has_eom: SETTINGS_FILES
                .iter()
                .any(|f| self.eom_dir.join(f).is_file()),
            row: self.registered.as_ref().map(|r| r.repo.clone()),
            first: true,
        }
    }

    /// The project's repositories, first registered first. Empty where the
    /// project isn't registered.
    pub fn repo_rows(&self) -> Result<Vec<RepoRow>> {
        let Some(r) = &self.registered else {
            return Ok(Vec::new());
        };
        match Registry::open_read_only()? {
            Some(reg) => reg.repos(&r.project.id),
            None => Ok(vec![r.repo.clone()]),
        }
    }

    /// The repository `name` names, or the project's first one. An item
    /// made before phase 6 has no name and is in the first.
    pub fn repo_ctx(&self, name: Option<&str>) -> Result<RepoCtx> {
        let name = name.filter(|n| !n.trim().is_empty());
        let rows = self.repo_rows()?;
        if rows.is_empty() {
            let home = self.home_repo();
            return match name {
                Some(n) if !home.name.is_empty() && n != home.name => {
                    bail!("the project has no repository named {n}")
                }
                _ => Ok(home),
            };
        }
        let row = match name {
            Some(n) => rows.iter().find(|r| r.name == n).ok_or_else(|| {
                anyhow!(
                    "the project has no repository named {n}; its repositories are {}",
                    names(&rows)
                )
            })?,
            None => &rows[0],
        };
        let first = row.id == rows[0].id;
        if registry::key(&self.repo.common_dir) == row.common_dir.to_string_lossy() {
            let mut home = self.home_repo();
            home.row = Some(row.clone());
            home.name = row.name.clone();
            home.first = first;
            return Ok(home);
        }
        let mut ctx = open(row, first)?;
        // The project's id and keys are the registry's, not a file's.
        ctx.config.project_id = self.config.project_id.clone();
        ctx.config.key_prefix = self.config.key_prefix.clone();
        Ok(ctx)
    }
}

/// The repositories' names, for a message.
pub fn names(rows: &[RepoRow]) -> String {
    rows.iter()
        .map(|r| r.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A registered repository other than the one the command runs in.
fn open(row: &RepoRow, first: bool) -> Result<RepoCtx> {
    let repo = Repo::discover(&row.path).map_err(|_| {
        anyhow!(
            "the repository {} isn't at {} any more; `eom doctor` says more",
            row.name,
            row.path.display()
        )
    })?;
    if registry::key(&repo.common_dir) != row.common_dir.to_string_lossy() {
        bail!(
            "{} is another clone than the repository {} the project has; `eom doctor` says more",
            row.path.display(),
            row.name
        );
    }
    let top = repo
        .main_toplevel
        .clone()
        .unwrap_or_else(|| repo.toplevel.clone());
    let eom_dir = top.join(EOM_DIR);
    let mut config = None;
    for f in SETTINGS_FILES {
        let file = eom_dir.join(f);
        if let Ok(src) = fs::read_to_string(&file) {
            config = Some(
                ProjectConfig::parse(&src)
                    .with_context(|| format!("can't read {}", file.display()))?,
            );
            break;
        }
    }
    let has_eom = config.is_some();
    let config = match config {
        Some(c) => c,
        None => settings_config(row)?,
    };
    Ok(RepoCtx {
        name: row.name.clone(),
        repo,
        eom_dir,
        config,
        has_eom,
        row: Some(row.clone()),
        first,
    })
}

/// The settings of a repository without `eom/`, from its registry row and
/// the shipped defaults.
pub fn settings_config(row: &RepoRow) -> Result<ProjectConfig> {
    let mut c = ProjectConfig::parse(&format!("base_branch: {}\n", yaml_str(&row.base_branch)))?;
    // `minimal` was shipped until December 2026; a repository that chose it
    // runs `delivery`, the only shipped pipeline now.
    if let Some(p) = row
        .settings
        .default_pipeline
        .as_ref()
        .filter(|p| *p != "minimal")
    {
        c.default_pipeline = p.clone();
    }
    c.test_cmd = row.settings.test_cmd.clone();
    c.setup_cmd = row.settings.setup_cmd.clone();
    c.setup_secrets = row.settings.setup_secrets.clone();
    c.test_profiles = row.settings.test_profiles.clone();
    c.github_repo = row.github_repo.clone();
    c.pr_title = row.settings.pr_title.clone();
    c.act_on_comments_from = row.settings.act_on_comments_from.clone();
    c.pr_labels = row.settings.pr_labels.clone();
    c.pr_assignees = row.settings.pr_assignees.clone();
    // Not `secret_patterns`: a scan takes those from the row itself, for
    // every repository (`RepoCtx::secret_patterns`).
    c.verify.sandbox = !row.settings.no_sandbox;
    Ok(c)
}

fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}
