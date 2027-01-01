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
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::project::ProjectConfig;
use crate::{ids, paths};

pub const FILE: &str = "registry.db";

/// Migrations only add; never edit one that has shipped.
const MIGRATIONS: &[&str] = &[
    REGISTRY_V1,
    REGISTRY_V2,
    REGISTRY_V3,
    REGISTRY_V4,
    REGISTRY_V5,
    REGISTRY_V6,
];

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

const REGISTRY_V2: &str = r#"
-- The project a host session bound itself to with project_use, kept by the
-- host session's process, so an `eom mcp` restart in it keeps the binding.
CREATE TABLE session_bindings (
    host_pid    INTEGER NOT NULL,
    host_start  INTEGER NOT NULL,
    project_id  TEXT NOT NULL REFERENCES projects(id),
    bound_at    INTEGER NOT NULL,
    PRIMARY KEY (host_pid, host_start)
) STRICT;

-- Every change to a project or repository: what changed, the person's
-- words where an agent made it, and the channel (mcp or cli).
CREATE TABLE changes (
    id          INTEGER PRIMARY KEY,
    at          INTEGER NOT NULL,
    project_id  TEXT,
    what        TEXT NOT NULL,
    detail      TEXT NOT NULL DEFAULT '{}',
    quote       TEXT,
    channel     TEXT NOT NULL
) STRICT;
"#;

const REGISTRY_V3: &str = r#"
-- The model the person chose for each agent role on each host (claude or
-- codex). No row: the subagent runs on the session's own model.
CREATE TABLE agent_models (
    host    TEXT NOT NULL,
    role    TEXT NOT NULL,
    model   TEXT NOT NULL,
    set_at  INTEGER NOT NULL,
    PRIMARY KEY (host, role)
) STRICT;
"#;

const REGISTRY_V4: &str = r#"
-- The prefix of the branch names EO Mini makes for new items, as the person
-- chose it: for every project ('' and ''), for one project (its id and ''),
-- or for one repository of a project (its id and the repository's name).
-- No row: the next wider one applies, and with none at all the prefix is eom.
CREATE TABLE branch_prefixes (
    project_id  TEXT NOT NULL DEFAULT '',
    repo        TEXT NOT NULL DEFAULT '',
    prefix      TEXT NOT NULL,
    set_at      INTEGER NOT NULL,
    PRIMARY KEY (project_id, repo)
) STRICT;
"#;

// New registrations are included automatically. Exclusions survive renames.
const REGISTRY_V5: &str = r#"
CREATE TABLE timer_exclusions (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE
) STRICT;
"#;

const REGISTRY_V6: &str = r#"
-- How hard the worker of each agent role thinks on each host, as the person
-- chose it, apart from its model. No row: the host's own default.
CREATE TABLE agent_efforts (
    host    TEXT NOT NULL,
    role    TEXT NOT NULL,
    effort  TEXT NOT NULL,
    set_at  INTEGER NOT NULL,
    PRIMARY KEY (host, role)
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
/// come from the shipped defaults. A committed `eom/repo.yaml` wins, but for
/// `secret_patterns` and `reviewers`, which are this computer's own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_pipeline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_cmd: Option<String>,
    /// The saved secrets setup gets, by name (`crate::setup_secrets`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_secrets: Vec<String>,
    /// Named sets of test commands an item can pick in place of the whole
    /// suite (`crate::profiles`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub test_profiles: crate::profiles::Profiles,
    /// The format of new pull requests' titles
    /// (`crate::pr_description::title_as`).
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
    /// Patterns the secret scan looks for besides its built-in ones and
    /// those in the repository's `eom/` (`crate::secret_patterns`). Kept
    /// here, out of the repository, whether or not it has `eom/`, since a
    /// pattern can give away what it guards.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_patterns: crate::secret_patterns::SecretPatterns,
    /// The shipped `delivery` asks the person before each push (its
    /// `approve-push` step). Off by default: EO Mini pushes the verified,
    /// scanned commit on its own. (Before this setting, `push_without_asking`
    /// turned the question off; a row that still has it is read as not
    /// asking, which is now the default anyway.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_before_push: bool,
    /// Setup and tests run outside the OS sandbox (`verify.sandbox:
    /// false`), for a machine that has none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_sandbox: bool,
    /// Who reviews the pull requests EO Mini opens in this repository:
    /// GitHub logins or GitLab usernames, or a GitHub `org/team`. Missing
    /// until the person says; empty
    /// when they said nobody. Kept here, out of the repository, whether or
    /// not it has `eom/`, since the list is the person's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
}

/// The reviewers in the person's words: GitHub logins or GitLab usernames
/// (an `@` in front is fine), or a GitHub `org/team`, separated by commas or
/// spaces. `none`, `nobody` or an empty answer means no reviewers; whatever
/// follows `none` is ignored.
///
/// The list belongs to the repository, not to a forge, so a name is
/// accepted when it could be either: a GitLab username may have `.` and `_`
/// (as in `jane.doe`), which a GitHub login can't, and GitHub refuses those
/// itself when asked. Anything else (spaces, slashes outside `org/team`,
/// quotes, shell or URL characters, `..`) is refused here.
pub fn parse_reviewers(text: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let words = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|w| w.trim().trim_start_matches('@'))
        .filter(|w| !w.is_empty());
    for (i, r) in words.enumerate() {
        if i == 0 && matches!(r.to_ascii_lowercase().as_str(), "none" | "nobody") {
            break;
        }
        let ok = match r.split_once('/') {
            Some((org, team)) => {
                github_login(org)
                    && !team.is_empty()
                    && team
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            }
            None => github_login(r) || gitlab_username(r),
        };
        if !ok {
            bail!(
                "`{r}` isn't a GitHub login, a GitLab username or a GitHub org/team; give usernames separated by commas, or none"
            );
        }
        if !out.iter().any(|o| o.eq_ignore_ascii_case(r)) {
            out.push(r.to_string());
        }
    }
    Ok(out)
}

/// A GitHub login (or organization): letters, digits and hyphens,
/// not at either end, up to 39 characters.
pub(crate) fn github_login(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A GitLab username, by GitLab's own path rule: letters, digits, `_`, `-`
/// and `.`, up to 255 characters, not starting with `-`, not ending with
/// `.`, and not ending in `.git` or `.atom`. Two dots in a row are refused
/// too, though GitLab never hands those out anyway.
pub(crate) fn gitlab_username(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && !s.ends_with('.')
        && !s.contains("..")
        && !lower.ends_with(".git")
        && !lower.ends_with(".atom")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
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
    /// The session bound itself to the project with `project_use`.
    Bound,
}

impl Via {
    pub fn describe(self) -> &'static str {
        match self {
            Via::Env => "named by EOM_PROJECT",
            Via::Flag => "named by --project",
            Via::Repository => "the folder is in one of its repositories",
            Via::HomeFolder => "the folder is in one of its home folders",
            Via::Bound => "this session chose it with project_use",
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
        Registry::open_at(path()?)
    }

    /// Opens the registry at `path`, creating and migrating it as needed.
    fn open_at(path: PathBuf) -> Result<Registry> {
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
        crate::store::use_wal(&conn)?;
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
        let conn = crate::store::open_to_read(&path)
            .with_context(|| format!("can't open the registry at {}", path.display()))?;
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
        // Each step reads the version again under the write lock, so two eom
        // processes opening a new registry at once take turns: the second
        // sees the first one's work and skips it rather than running it again.
        loop {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let Some(sql) = MIGRATIONS.get(current as usize) else {
                return Ok(());
            };
            tx.execute_batch(sql)
                .with_context(|| format!("registry migration to version {} failed", current + 1))?;
            tx.pragma_update(None, "user_version", current + 1)?;
            tx.commit()?;
        }
    }

    pub fn timer_enabled(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM timer_exclusions WHERE project_id = ?1)",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn set_timer_enabled(&self, project: &str, enabled: bool) -> Result<()> {
        self.tx(|| {
            let row = self
                .project(project)?
                .ok_or_else(|| anyhow!("no project named {project}. Check `eom project list`."))?;
            let sql = if enabled {
                "DELETE FROM timer_exclusions WHERE project_id = ?1"
            } else {
                "INSERT OR IGNORE INTO timer_exclusions(project_id) VALUES (?1)"
            };
            self.conn.execute(sql, [&row.id])?;
            Ok(())
        })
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
        crate::profiles::check_defined(&new.settings.test_profiles)?;
        check_pr_title(new.settings.pr_title.as_deref())?;
        crate::secret_patterns::check(&new.settings.secret_patterns)?;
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

/// A project to add (`project_create`).
#[derive(Debug, Clone, Default)]
pub struct NewProject {
    pub name: String,
    pub description: String,
    pub key_prefix: String,
    pub worktree_folder: Option<PathBuf>,
    pub home_folders: Vec<PathBuf>,
}

/// What `project_update` changes; `None` leaves a field as it is.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProjectChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_folder: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_folders: Option<Vec<PathBuf>>,
}

/// What `repo_update` changes; `None` leaves a field as it is, and an
/// empty string clears an optional setting.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RepoChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_pipeline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_cmd: Option<String>,
    /// The whole list; an empty one clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_secrets: Option<Vec<String>>,
    /// Test profiles to set, by name; `None` removes that profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_profiles:
        Option<std::collections::BTreeMap<String, Option<crate::profiles::Commands>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    /// The whole list; an empty one clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act_on_comments_from: Option<Vec<String>>,
    /// The whole list; an empty one clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_labels: Option<Vec<String>>,
    /// `Some(Some(list))` sets the assignees (an empty list for nobody);
    /// `Some(None)` clears the setting, which means `@me` again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_assignees: Option<Option<Vec<String>>>,
    /// Secret patterns to set, by name; an empty one takes that name out.
    /// Not among `file_settings`: these are kept on this computer beside
    /// whatever the repository's file has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_patterns: Option<crate::secret_patterns::SecretPatterns>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_before_push: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_sandbox: Option<bool>,
    /// `Some(Some(list))` sets the reviewers (an empty list for none);
    /// `Some(None)` forgets them, so EO Mini asks again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Option<Vec<String>>>,
}

impl RepoChanges {
    /// The settings this changes that a committed settings file could set.
    pub fn file_settings(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.base_branch.is_some() {
            v.push("base_branch");
        }
        if self.github_repo.is_some() {
            v.push("github_repo");
        }
        if self.default_pipeline.is_some() {
            v.push("default_pipeline");
        }
        if self.test_cmd.is_some() {
            v.push("test_cmd");
        }
        if self.setup_cmd.is_some() {
            v.push("setup_cmd");
        }
        if self.setup_secrets.is_some() {
            v.push("setup_secrets");
        }
        if self.test_profiles.is_some() {
            v.push("test_profiles");
        }
        if self.pr_title.is_some() {
            v.push("pr_title");
        }
        if self.act_on_comments_from.is_some() {
            v.push("act_on_comments_from");
        }
        if self.pr_labels.is_some() {
            v.push("pr_labels");
        }
        if self.pr_assignees.is_some() {
            v.push("pr_assignees");
        }
        if self.no_sandbox.is_some() {
            v.push("no_sandbox");
        }
        if self.ask_before_push.is_some() {
            v.push("ask_before_push");
        }
        v
    }
}

/// Refuses a `pr_title` that can't be used.
fn check_pr_title(format: Option<&str>) -> Result<()> {
    match format.and_then(crate::pr_description::format_problem) {
        Some(why) => bail!("{why}"),
        None => Ok(()),
    }
}

fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// A home folder as the registry keeps it: a real folder that isn't inside
/// a git repository.
fn home_folder(dir: &Path) -> Result<PathBuf> {
    let real = paths::canonical(dir)
        .with_context(|| format!("{} isn't a folder that exists", dir.display()))?;
    if !real.is_dir() {
        bail!("{} isn't a folder", real.display());
    }
    if let Ok(r) = Repo::discover(&real) {
        bail!(
            "{} is inside the git repository {}; add that as a repository instead",
            real.display(),
            r.toplevel.display()
        );
    }
    Ok(real)
}

impl Registry {
    /// Adds a project with no repositories yet; `store_dir` is the folder
    /// its new store is in.
    pub fn create_project(
        &self,
        id: &str,
        new: &NewProject,
        store_dir: &Path,
    ) -> Result<ProjectRow> {
        validate_project_name(&new.name)?;
        if !crate::project::valid_key_prefix(&new.key_prefix) {
            bail!(
                "`{}` can't be a key prefix: an upper-case letter, then up to 9 upper-case letters or digits, like API",
                new.key_prefix
            );
        }
        let homes = new
            .home_folders
            .iter()
            .map(|h| home_folder(h))
            .collect::<Result<Vec<_>>>()?;
        if self.project(&new.name)?.is_some() {
            bail!("there's a project named {} already", new.name);
        }
        self.conn.execute(
            "INSERT INTO projects (id, name, description, key_prefix, store_dir, store_project_id,
                worktree_folder, home_folders, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?1, ?6, ?7, ?8)",
            params![
                id,
                new.name.trim(),
                new.description.trim(),
                new.key_prefix,
                store_dir.to_string_lossy(),
                new.worktree_folder
                    .as_ref()
                    .map(|w| w.to_string_lossy().into_owned()),
                serde_json::to_string(&homes)?,
                ids::now_ms()
            ],
        )?;
        self.project(id)?
            .ok_or_else(|| anyhow!("the project wasn't added"))
    }

    /// Takes out a project that has no repositories, as when its store
    /// couldn't be made.
    pub fn delete_empty_project(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM projects WHERE id = ?1
               AND NOT EXISTS (SELECT 1 FROM repos WHERE project_id = ?1)",
            [id],
        )?;
        Ok(())
    }

    pub fn update_project(&self, id: &str, c: &ProjectChanges) -> Result<ProjectRow> {
        let p = self
            .project(id)?
            .ok_or_else(|| anyhow!("there's no project {id}"))?;
        if let Some(name) = &c.name {
            validate_project_name(name)?;
            if let Some(other) = self.project(name.trim())?
                && other.id != p.id
            {
                bail!("there's a project named {} already", name.trim());
            }
            self.conn.execute(
                "UPDATE projects SET name = ?1 WHERE id = ?2",
                params![name.trim(), p.id],
            )?;
        }
        if let Some(d) = &c.description {
            self.conn.execute(
                "UPDATE projects SET description = ?1 WHERE id = ?2",
                params![d.trim(), p.id],
            )?;
        }
        if let Some(w) = &c.worktree_folder {
            let w = (!w.as_os_str().is_empty()).then(|| w.to_string_lossy().into_owned());
            self.conn.execute(
                "UPDATE projects SET worktree_folder = ?1 WHERE id = ?2",
                params![w, p.id],
            )?;
        }
        if let Some(h) = &c.home_folders {
            let homes = h
                .iter()
                .map(|d| home_folder(d))
                .collect::<Result<Vec<_>>>()?;
            self.conn.execute(
                "UPDATE projects SET home_folders = ?1 WHERE id = ?2",
                params![serde_json::to_string(&homes)?, p.id],
            )?;
        }
        self.project(&p.id)?
            .ok_or_else(|| anyhow!("the project is gone"))
    }

    pub fn repo(&self, project_id: &str, name: &str) -> Result<Option<RepoRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {REPO_COLUMNS} FROM repos WHERE project_id = ?1 AND name = ?2"),
                params![project_id, name],
                repo_row,
            )
            .optional()?)
    }

    pub fn update_repo(&self, project_id: &str, name: &str, c: &RepoChanges) -> Result<RepoRow> {
        let mut row = self
            .repo(project_id, name)?
            .ok_or_else(|| anyhow!("the project has no repository named {name}"))?;
        if let Some(d) = &c.description {
            row.description = d.trim().to_string();
        }
        if let Some(path) = &c.path {
            let repo = Repo::discover(path)
                .with_context(|| format!("{} isn't a git repository", path.display()))?;
            let common = key(&repo.common_dir);
            if common != row.common_dir.to_string_lossy()
                && let Some((p, r)) = self.repo_by_common_dir(&repo.common_dir)?
            {
                bail!(
                    "{} is the repository {} of the project {} already",
                    path.display(),
                    r.name,
                    p.name
                );
            }
            row.path = repo
                .main_toplevel
                .clone()
                .unwrap_or_else(|| repo.toplevel.clone());
            row.common_dir = PathBuf::from(common);
        }
        if let Some(b) = &c.base_branch {
            match opt(b) {
                Some(b) => row.base_branch = b,
                None => bail!("a repository needs a base branch"),
            }
        }
        if let Some(g) = &c.github_repo {
            row.github_repo = opt(g);
        }
        if let Some(v) = &c.default_pipeline {
            row.settings.default_pipeline = opt(v);
        }
        if let Some(v) = &c.test_cmd {
            row.settings.test_cmd = opt(v);
        }
        if let Some(v) = &c.setup_cmd {
            row.settings.setup_cmd = opt(v);
        }
        if let Some(v) = &c.setup_secrets {
            row.settings.setup_secrets = v.clone();
        }
        if let Some(changes) = &c.test_profiles {
            let mut profiles = row.settings.test_profiles.clone();
            for (name, cmds) in changes {
                let name = name.trim().to_string();
                match cmds.as_ref().filter(|c| !c.list().is_empty()) {
                    Some(c) => {
                        profiles.insert(name, c.clone());
                    }
                    None => {
                        profiles.remove(&name);
                    }
                }
            }
            crate::profiles::check_defined(&profiles)?;
            row.settings.test_profiles = profiles;
        }
        if let Some(v) = &c.pr_title {
            let v = opt(v);
            check_pr_title(v.as_deref())?;
            row.settings.pr_title = v;
        }
        if let Some(v) = &c.act_on_comments_from {
            row.settings.act_on_comments_from = v.clone();
        }
        if let Some(v) = &c.pr_labels {
            row.settings.pr_labels = v.clone();
        }
        if let Some(v) = &c.pr_assignees {
            row.settings.pr_assignees = v.clone();
        }
        if let Some(changes) = &c.secret_patterns {
            crate::secret_patterns::change(&mut row.settings.secret_patterns, changes)?;
        }
        if let Some(v) = c.ask_before_push {
            row.settings.ask_before_push = v;
        }
        if let Some(v) = &c.reviewers {
            row.settings.reviewers = v.clone();
        }
        if let Some(v) = c.no_sandbox {
            row.settings.no_sandbox = v;
        }
        self.conn.execute(
            "UPDATE repos SET description = ?1, path = ?2, common_dir = ?3, base_branch = ?4,
                github_repo = ?5, settings = ?6 WHERE id = ?7",
            params![
                row.description,
                row.path.to_string_lossy(),
                row.common_dir.to_string_lossy(),
                row.base_branch,
                row.github_repo,
                serde_json::to_string(&row.settings)?,
                row.id
            ],
        )?;
        Ok(row)
    }

    pub fn remove_repo(&self, project_id: &str, name: &str) -> Result<()> {
        let n = self.conn.execute(
            "DELETE FROM repos WHERE project_id = ?1 AND name = ?2",
            params![project_id, name],
        )?;
        if n == 0 {
            bail!("the project has no repository named {name}");
        }
        self.set_branch_prefix(project_id, name, None)?;
        Ok(())
    }

    /// Binds a host session (its process and start time) to a project.
    pub fn bind_session(&self, pid: u32, start: i64, project_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO session_bindings (host_pid, host_start, project_id, bound_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (host_pid, host_start) DO UPDATE
               SET project_id = excluded.project_id, bound_at = excluded.bound_at",
            params![pid as i64, start, project_id, ids::now_ms()],
        )?;
        Ok(())
    }

    /// The project a host session bound itself to, if it did.
    pub fn bound_project(&self, pid: u32, start: i64) -> Result<Option<ProjectRow>> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT project_id FROM session_bindings WHERE host_pid = ?1 AND host_start = ?2",
                params![pid as i64, start],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.project(&id),
            None => Ok(None),
        }
    }

    /// Records a change to a project or repository.
    pub fn log_change(
        &self,
        project_id: Option<&str>,
        what: &str,
        detail: &serde_json::Value,
        quote: Option<&str>,
        channel: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO changes (at, project_id, what, detail, quote, channel)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                ids::now_ms(),
                project_id,
                what,
                detail.to_string(),
                quote,
                channel
            ],
        )?;
        Ok(())
    }

    /// The models the person chose, by host and role.
    pub fn agent_models(&self) -> Result<Vec<AgentModel>> {
        let mut stmt = self
            .conn
            .prepare("SELECT host, role, model, set_at FROM agent_models ORDER BY host, role")?;
        let rows = stmt.query_map([], |r| {
            Ok(AgentModel {
                host: r.get(0)?,
                role: r.get(1)?,
                model: r.get(2)?,
                set_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The model the person chose for `role` on `host`, if any.
    pub fn agent_model(&self, host: &str, role: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT model FROM agent_models WHERE host = ?1 AND role = ?2",
                params![host, role],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Sets the model for `role` on `host`; `None` goes back to the
    /// session's own model.
    pub fn set_agent_model(&self, host: &str, role: &str, model: Option<&str>) -> Result<()> {
        match model {
            Some(m) => self.conn.execute(
                "INSERT INTO agent_models (host, role, model, set_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (host, role) DO UPDATE SET model = excluded.model, set_at = excluded.set_at",
                params![host, role, m, ids::now_ms()],
            )?,
            None => self.conn.execute(
                "DELETE FROM agent_models WHERE host = ?1 AND role = ?2",
                params![host, role],
            )?,
        };
        Ok(())
    }

    /// The efforts the person chose, by host and role.
    pub fn agent_efforts(&self) -> Result<Vec<AgentEffort>> {
        let mut stmt = self
            .conn
            .prepare("SELECT host, role, effort, set_at FROM agent_efforts ORDER BY host, role")?;
        let rows = stmt.query_map([], |r| {
            Ok(AgentEffort {
                host: r.get(0)?,
                role: r.get(1)?,
                effort: r.get(2)?,
                set_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The effort the person chose for `role` on `host`, if any.
    pub fn agent_effort(&self, host: &str, role: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT effort FROM agent_efforts WHERE host = ?1 AND role = ?2",
                params![host, role],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Sets the effort for `role` on `host`; `None` goes back to choosing none.
    pub fn set_agent_effort(&self, host: &str, role: &str, effort: Option<&str>) -> Result<()> {
        match effort {
            Some(e) => self.conn.execute(
                "INSERT INTO agent_efforts (host, role, effort, set_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (host, role) DO UPDATE SET effort = excluded.effort, set_at = excluded.set_at",
                params![host, role, e, ids::now_ms()],
            )?,
            None => self.conn.execute(
                "DELETE FROM agent_efforts WHERE host = ?1 AND role = ?2",
                params![host, role],
            )?,
        };
        Ok(())
    }

    /// The branch prefix set for exactly this scope: `("", "")` for every
    /// project, `(id, "")` for a project, `(id, repo)` for a repository.
    pub fn branch_prefix_at(&self, project_id: &str, repo: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT prefix FROM branch_prefixes WHERE project_id = ?1 AND repo = ?2",
                params![project_id, repo],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Sets or (with `None`) clears the branch prefix for one scope.
    pub fn set_branch_prefix(
        &self,
        project_id: &str,
        repo: &str,
        prefix: Option<&str>,
    ) -> Result<()> {
        match prefix {
            Some(p) => self.conn.execute(
                "INSERT INTO branch_prefixes (project_id, repo, prefix, set_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (project_id, repo) DO UPDATE SET prefix = excluded.prefix, set_at = excluded.set_at",
                params![project_id, repo, p, ids::now_ms()],
            )?,
            None => self.conn.execute(
                "DELETE FROM branch_prefixes WHERE project_id = ?1 AND repo = ?2",
                params![project_id, repo],
            )?,
        };
        Ok(())
    }

    /// The changes recorded for a project, oldest first.
    pub fn changes(&self, project_id: &str) -> Result<Vec<Change>> {
        let mut stmt = self.conn.prepare(
            "SELECT at, what, detail, quote, channel FROM changes WHERE project_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([project_id], |r| {
            Ok(Change {
                at: r.get(0)?,
                what: r.get(1)?,
                detail: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                quote: r.get(3)?,
                channel: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction.
    pub fn tx<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f() {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

/// A model the person chose for an agent role on a host.
#[derive(Debug, Clone, Serialize)]
pub struct AgentModel {
    pub host: String,
    pub role: String,
    pub model: String,
    pub set_at: i64,
}

/// An effort the person chose for an agent role on a host.
#[derive(Debug, Clone, Serialize)]
pub struct AgentEffort {
    pub host: String,
    pub role: String,
    pub effort: String,
    pub set_at: i64,
}

/// One recorded change to a project or repository.
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub at: i64,
    pub what: String,
    pub detail: serde_json::Value,
    pub quote: Option<String>,
    pub channel: String,
}

/// A project's name: letters, digits, spaces, - and _, up to 60.
pub fn validate_project_name(name: &str) -> Result<()> {
    let n = name.trim();
    if n.is_empty()
        || n.len() > 60
        || !n.starts_with(|c: char| c.is_alphanumeric())
        || !n
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ' ')
    {
        bail!(
            "`{name}` can't name a project: use letters, digits, spaces, - and _ (up to 60), starting with a letter or digit"
        );
    }
    if n.starts_with("p_") {
        bail!("a project's name can't start with p_, which project ids use");
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewers_are_read_from_what_a_person_types() {
        let v = |s: &str| parse_reviewers(s).unwrap();
        assert_eq!(
            v("@alice, bob  acme/web-team"),
            ["alice", "bob", "acme/web-team"]
        );
        assert_eq!(v("Alice alice ALICE"), ["Alice"]);
        assert!(v("none").is_empty());
        assert!(v("Nobody, thanks").is_empty());
        assert!(v("").is_empty());
        for bad in [
            "-alice",
            ".git",
            "alice.",
            "alice.git",
            "alice.ATOM",
            "a..b",
            "acme/",
            "/team",
            "a/b/c",
            "jane.doe/team",
            "a;b",
            "a$b",
            "a?b",
            "a&b",
            "\"a\"",
            "a=b",
            "a%2eb",
            "jöhn",
            &"x".repeat(256),
        ] {
            assert!(parse_reviewers(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn gitlab_usernames_with_dots_and_underscores_are_reviewers() {
        let v = |s: &str| parse_reviewers(s).unwrap();
        assert_eq!(
            v("riccardo.rossi, @lusine.h gohar_m"),
            ["riccardo.rossi", "lusine.h", "gohar_m"]
        );
        // GitLab's own rule: a `-` may end a username, `_` may start one, and
        // a name may be longer than GitHub's 39.
        assert_eq!(v("alice-"), ["alice-"]);
        assert_eq!(v("_bot"), ["_bot"]);
        assert_eq!(v(&"x".repeat(40)), ["x".repeat(40)]);
        assert_eq!(v("Jane.Doe jane.doe"), ["Jane.Doe"]);
        // A GitHub team keeps GitHub's rule for its organization.
        assert_eq!(v("acme/web.team"), ["acme/web.team"]);
    }

    #[test]
    fn opening_a_new_registry_from_several_processes_at_once_migrates_it_once() {
        for _ in 0..20 {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("eom").join(FILE);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let opens: Vec<_> = (0..8)
                .map(|_| {
                    let (path, barrier) = (path.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        Registry::open_at(path).map(|r| r.version().unwrap())
                    })
                })
                .collect();
            for open in opens {
                let version = open.join().unwrap().unwrap();
                assert_eq!(version, REGISTRY_VERSION);
            }
        }
    }
}
