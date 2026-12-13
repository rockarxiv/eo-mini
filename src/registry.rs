//! The machine-wide registry of projects and their repositories (plan §3,
//! "Projects and repositories", phase 6).
//!
//! `registry.db` sits in EO Mini's data folder beside `projects/`. Each
//! project keeps its own store as before; the registry says where it is and
//! which repositories belong to the project. Slice 6.1 registers a
//! single-repository project the first time `eom` runs in it; later slices
//! add repositories and the tools that change them.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::project::ProjectConfig;
use crate::{ids, paths};

pub const FILE: &str = "registry.db";

/// Migrations only add; never edit one that has shipped.
const MIGRATIONS: &[&str] = &[REGISTRY_V1];

pub const REGISTRY_VERSION: u32 = MIGRATIONS.len() as u32;

const REGISTRY_V1: &str = r#"
-- A project: its id, the item key prefix, and where its store and worktrees go.
CREATE TABLE projects (
    id               TEXT PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    description      TEXT NOT NULL DEFAULT '',
    key_prefix       TEXT NOT NULL,
    -- The folder that holds the project's store.db, job files and logs.
    store_dir        TEXT NOT NULL UNIQUE,
    -- The id the store, its secrets and its pull request markers carry. The
    -- same as id, except for a second clone of a repository registered
    -- after the first, whose eom/project.yaml names the same id.
    store_project_id TEXT NOT NULL,
    -- Where new items' worktrees go; NULL for the default.
    worktree_folder  TEXT,
    -- Folders that aren't repositories but name this project, as JSON.
    home_folders     TEXT NOT NULL DEFAULT '[]',
    created_at       INTEGER NOT NULL
) STRICT;

-- A repository of a project, known by the real path of its git common
-- directory, so a linked worktree of it is the same repository.
CREATE TABLE repos (
    id           INTEGER PRIMARY KEY,
    project_id   TEXT NOT NULL REFERENCES projects(id),
    name         TEXT NOT NULL,
    path         TEXT NOT NULL,
    common_dir   TEXT NOT NULL UNIQUE,
    github_repo  TEXT,
    base_branch  TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    -- Settings for a repository without eom/repo.yaml (default_pipeline,
    -- test_cmd, setup_cmd), as JSON.
    settings     TEXT NOT NULL DEFAULT '{}',
    created_at   INTEGER NOT NULL,
    UNIQUE (project_id, name)
) STRICT;
"#;

/// A project as the registry has it.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub key_prefix: String,
    pub store_dir: PathBuf,
    pub store_project_id: String,
    pub worktree_folder: Option<PathBuf>,
    pub home_folders: Vec<PathBuf>,
    pub created_at: i64,
}

/// The settings a repository without `eom/` runs on (plan §3): the rest
/// come from the shipped defaults. A committed `eom/repo.yaml` wins.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_pipeline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_cmd: Option<String>,
    /// The shipped `delivery` pushes without asking first. Off unless
    /// someone said the repository is private: `eom init` adds the
    /// `approve-push` step for a public repository or one GitHub won't say
    /// about.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub push_without_asking: bool,
    /// Setup and tests run outside the OS sandbox (`verify.sandbox:
    /// false`), for a machine that has none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_sandbox: bool,
}

/// A repository as the registry has it.
#[derive(Debug, Clone, Serialize)]
pub struct RepoRow {
    /// The order repositories joined their project in; the first one holds
    /// the items made before phase 6.
    #[serde(skip)]
    pub id: i64,
    pub project_id: String,
    pub name: String,
    pub path: PathBuf,
    pub common_dir: PathBuf,
    pub github_repo: Option<String>,
    pub base_branch: String,
    pub description: String,
    pub settings: RepoSettings,
    pub created_at: i64,
}

/// How a session found its project (plan §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// `EOM_PROJECT` in the environment.
    Env,
    /// `--project` on the command line.
    Flag,
    /// The folder is inside one of the project's repositories.
    Repository,
    /// The folder is inside one of the project's home folders.
    HomeFolder,
}

impl Via {
    pub fn describe(self) -> &'static str {
        match self {
            Via::Env => "named by EOM_PROJECT",
            Via::Flag => "named by --project",
            Via::Repository => "the folder is in one of its repositories",
            Via::HomeFolder => "the folder is in one of its home folders",
        }
    }
}

pub struct Registry {
    conn: Connection,
    path: PathBuf,
}

/// The registry's path in EO Mini's data folder.
pub fn path() -> Result<PathBuf> {
    Ok(paths::data_dir()?.join(FILE))
}

/// The real path of a git common directory, as the registry keys it.
pub fn key(common_dir: &Path) -> String {
    paths::canonical(common_dir)
        .unwrap_or_else(|_| common_dir.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

const PROJECT_COLUMNS: &str = "id, name, description, key_prefix, store_dir, store_project_id, worktree_folder, home_folders, created_at";
const REPO_COLUMNS: &str = "project_id, name, path, common_dir, github_repo, base_branch, description, created_at, id, settings";

fn project_row(r: &rusqlite::Row) -> rusqlite::Result<ProjectRow> {
    let homes: String = r.get(7)?;
    Ok(ProjectRow {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        key_prefix: r.get(3)?,
        store_dir: PathBuf::from(r.get::<_, String>(4)?),
        store_project_id: r.get(5)?,
        worktree_folder: r.get::<_, Option<String>>(6)?.map(PathBuf::from),
        home_folders: serde_json::from_str::<Vec<String>>(&homes)
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect(),
        created_at: r.get(8)?,
    })
}

fn repo_row(r: &rusqlite::Row) -> rusqlite::Result<RepoRow> {
    Ok(RepoRow {
        project_id: r.get(0)?,
        name: r.get(1)?,
        path: PathBuf::from(r.get::<_, String>(2)?),
        common_dir: PathBuf::from(r.get::<_, String>(3)?),
        github_repo: r.get(4)?,
        base_branch: r.get(5)?,
        description: r.get(6)?,
        created_at: r.get(7)?,
        id: r.get(8)?,
        settings: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
    })
}

impl Registry {
    /// Opens the registry, creating and migrating it as needed.
    pub fn open() -> Result<Registry> {
        let path = path()?;
        if let Some(dir) = path.parent() {
            paths::ensure_private_dir(dir)?;
        }
        let new = !path.exists();
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("can't open the registry at {}", path.display()))?;
        if new {
            let _ = paths::make_private(&path, 0o600);
        }
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut reg = Registry { conn, path };
        reg.migrate()?;
        Ok(reg)
    }

    /// Opens an existing registry only to read, for commands that may run
    /// inside a host's command sandbox. `None` when there's none yet.
    pub fn open_read_only() -> Result<Option<Registry>> {
        let path = path()?;
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("can't open the registry at {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let reg = Registry { conn, path };
        let v = reg.version()?;
        if v > REGISTRY_VERSION {
            bail!("the registry was written by a newer eom (version {v}); update eom");
        }
        if v < REGISTRY_VERSION {
            // Not migrated yet; a command that can write will do it.
            return Ok(None);
        }
        Ok(Some(reg))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn version(&self) -> Result<u32> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    fn migrate(&mut self) -> Result<()> {
        let from = self.version()?;
        if from > REGISTRY_VERSION {
            bail!("the registry is at version {from}, newer than this eom knows; update eom");
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(from as usize) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("registry migration to version {} failed", i + 1))?;
            tx.pragma_update(None, "user_version", i as u32 + 1)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn projects(&self) -> Result<Vec<ProjectRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects ORDER BY name"
        ))?;
        let rows = stmt.query_map([], project_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A project by its id or its name.
    pub fn project(&self, id_or_name: &str) -> Result<Option<ProjectRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1 OR name = ?1 ORDER BY id = ?1 DESC LIMIT 1"
                ),
                [id_or_name],
                project_row,
            )
            .optional()?)
    }

    pub fn repos(&self, project_id: &str) -> Result<Vec<RepoRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {REPO_COLUMNS} FROM repos WHERE project_id = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([project_id], repo_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The repository with this git common directory, and its project.
    pub fn repo_by_common_dir(&self, common_dir: &Path) -> Result<Option<(ProjectRow, RepoRow)>> {
        let k = key(common_dir);
        let Some(repo) = self
            .conn
            .query_row(
                &format!("SELECT {REPO_COLUMNS} FROM repos WHERE common_dir = ?1"),
                [&k],
                repo_row,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let project = self.project(&repo.project_id)?.ok_or_else(|| {
            anyhow!("the registry lists a repository of a project it doesn't have")
        })?;
        Ok(Some((project, repo)))
    }

    /// The project whose home folder holds `dir`, if any. The deepest home
    /// folder wins.
    pub fn project_by_home_folder(&self, dir: &Path) -> Result<Option<ProjectRow>> {
        let dir = paths::canonical(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut best: Option<(usize, ProjectRow)> = None;
        for p in self.projects()? {
            for home in &p.home_folders {
                let home = paths::canonical(home).unwrap_or_else(|_| home.clone());
                if dir.starts_with(&home) {
                    let depth = home.components().count();
                    if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                        best = Some((depth, p.clone()));
                    }
                }
            }
        }
        Ok(best.map(|(_, p)| p))
    }

    /// Registers a repository set up the phase 5 way, with
    /// `eom/project.yaml`, as a project of its own holding this one
    /// repository and its existing store (plan §3, "Moving from one
    /// repository per project"). The project keeps the file's id when no
    /// other project has it, so its store, secrets and pull request markers
    /// carry on; a second clone gets a fresh id and keeps its own store.
    pub fn register_single(
        &self,
        repo: &Repo,
        config: &ProjectConfig,
    ) -> Result<(ProjectRow, RepoRow)> {
        if config.project_id.is_empty() || config.key_prefix.is_empty() {
            bail!("eom/project.yaml has no project_id or key_prefix to register the project by");
        }
        let common = key(&repo.common_dir);
        let top = repo
            .main_toplevel
            .clone()
            .unwrap_or_else(|| repo.toplevel.clone());
        let store_dir = paths::project_data_dir(&config.project_id, &repo.common_dir)?;
        let folder = top
            .file_name()
            .map(|n| repo_name_from(&n.to_string_lossy()))
            .unwrap_or_else(|| "project".to_string());
        let now = ids::now_ms();
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<()> {
            let held: Option<String> = self
                .conn
                .query_row(
                    "SELECT project_id FROM repos WHERE common_dir = ?1",
                    [&common],
                    |r| r.get(0),
                )
                .optional()?;
            if held.is_some() {
                return Ok(());
            }
            let id_taken: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)",
                [&config.project_id],
                |r| r.get(0),
            )?;
            let id = if id_taken {
                ids::random_id("p_", 16)
            } else {
                config.project_id.clone()
            };
            let name = self.free_name(&folder)?;
            self.conn.execute(
                "INSERT INTO projects (id, name, key_prefix, store_dir, store_project_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    name,
                    config.key_prefix,
                    store_dir.to_string_lossy(),
                    config.project_id,
                    now
                ],
            )?;
            self.conn.execute(
                "INSERT INTO repos (project_id, name, path, common_dir, github_repo, base_branch, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    folder,
                    top.to_string_lossy(),
                    common,
                    config.github_repo,
                    config.base_branch,
                    now
                ],
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => self.conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        self.repo_by_common_dir(&repo.common_dir)?
            .ok_or_else(|| anyhow!("the repository wasn't registered"))
    }

    /// Keeps a repository's GitHub repository and base branch as its
    /// settings file has them, where the file sets them.
    pub fn sync_repo_settings(&self, row: &mut RepoRow, config: &ProjectConfig) -> Result<()> {
        let github = config
            .github_repo
            .clone()
            .or_else(|| row.github_repo.clone());
        if github == row.github_repo && config.base_branch == row.base_branch {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE repos SET github_repo = ?1, base_branch = ?2 WHERE common_dir = ?3",
            params![github, config.base_branch, row.common_dir.to_string_lossy()],
        )?;
        row.github_repo = github;
        row.base_branch = config.base_branch.clone();
        Ok(())
    }

    /// Adds a repository to a project. Slice 6.3 offers it as `repo_add` and
    /// `eom repo add`; until then it's for tests and the library.
    pub fn add_repo(&self, project_id: &str, new: &NewRepo) -> Result<RepoRow> {
        let repo = Repo::discover(&new.path)
            .with_context(|| format!("{} isn't a git repository", new.path.display()))?;
        let common = key(&repo.common_dir);
        let top = repo
            .main_toplevel
            .clone()
            .unwrap_or_else(|| repo.toplevel.clone());
        if !crate::project::valid_repo_name(&new.name) {
            bail!(
                "`{}` can't name a repository: use letters, digits, - and _, starting with a letter",
                new.name
            );
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<()> {
            if self.project(project_id)?.is_none() {
                bail!("there's no project {project_id}");
            }
            if let Some((p, r)) = self.repo_by_common_dir(&repo.common_dir)? {
                bail!(
                    "{} is the repository {} of the project {} already",
                    top.display(),
                    r.name,
                    p.name
                );
            }
            let taken: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM repos WHERE project_id = ?1 AND name = ?2)",
                params![project_id, new.name],
                |r| r.get(0),
            )?;
            if taken {
                bail!("the project has a repository named {} already", new.name);
            }
            let base = new
                .base_branch
                .clone()
                .filter(|b| !b.trim().is_empty())
                .unwrap_or_else(|| repo.default_branch());
            self.conn.execute(
                "INSERT INTO repos (project_id, name, path, common_dir, github_repo, base_branch,
                    description, settings, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    project_id,
                    new.name,
                    top.to_string_lossy(),
                    common,
                    new.github_repo,
                    base,
                    new.description,
                    serde_json::to_string(&new.settings)?,
                    ids::now_ms()
                ],
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => self.conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        self.repo_by_common_dir(&repo.common_dir)?
            .map(|(_, r)| r)
            .ok_or_else(|| anyhow!("the repository wasn't added"))
    }

    /// `base`, or `base-2`, `base-3`, … whichever no project has.
    fn free_name(&self, base: &str) -> Result<String> {
        let mut name = base.to_string();
        let mut n = 1;
        loop {
            let taken: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM projects WHERE name = ?1)",
                [&name],
                |r| r.get(0),
            )?;
            if !taken {
                return Ok(name);
            }
            n += 1;
            name = format!("{base}-{n}");
        }
    }
}

/// A repository name made from a folder's name: other characters become
/// `-`, and a name that doesn't start with a letter gets `repo-` in front.
pub fn repo_name_from(folder: &str) -> String {
    let mut name: String = folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name = format!("repo-{name}");
        name.truncate(40);
    }
    name
}

/// A repository to add to a project.
#[derive(Debug, Clone, Default)]
pub struct NewRepo {
    pub name: String,
    pub path: PathBuf,
    pub description: String,
    pub github_repo: Option<String>,
    /// Default: the repository's default branch.
    pub base_branch: Option<String>,
    pub settings: RepoSettings,
}

/// Whether a store folder is one the registry already records.
pub fn store_dir_registered(reg: &Registry, dir: &Path) -> Result<bool> {
    let d = dir.to_string_lossy();
    Ok(reg.conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM projects WHERE store_dir = ?1)",
        [d.as_ref()],
        |r| r.get(0),
    )?)
}

/// Reads a repository's `eom/project.yaml`, if it has one.
pub fn read_project_yaml(top: &Path) -> Option<ProjectConfig> {
    let src = fs::read_to_string(top.join(crate::project::EOM_DIR).join("project.yaml")).ok()?;
    ProjectConfig::parse(&src).ok()
}
