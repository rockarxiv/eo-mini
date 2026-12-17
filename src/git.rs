//! Small, read-mostly git helpers. Arguments are always passed as separate
//! arguments, never through a shell.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

/// Runs git in `dir` and returns its trimmed stdout. Fails on a non-zero exit.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let started = std::time::Instant::now();
    let out = command(dir)
        .args(args)
        .output()
        .with_context(|| "can't run git; is it installed?".to_string())?;
    crate::runlog::command("git", args, started, &out);
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Runs git in `dir`; `None` when it exits non-zero.
pub fn try_run(dir: &Path, args: &[&str]) -> Option<String> {
    let started = std::time::Instant::now();
    let out = command(dir).args(args).output().ok()?;
    crate::runlog::command("git", args, started, &out);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    // git never reads this process's stdin: under `eom mcp` it is the
    // client's pipe (see `is_ignored`).
    c.stdin(std::process::Stdio::null())
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
    // Under Codex, `eom mcp` may start without SSH_AUTH_SOCK (ssh_agent.rs).
    crate::ssh_agent::apply(&mut c);
    c
}

/// The git version, or `None` when git can't be run.
pub fn version() -> Option<String> {
    let out = Command::new("git").arg("--version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Where a repository lives.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The top of the working tree `eom` was run in.
    pub toplevel: PathBuf,
    /// The git common directory: the same for every linked worktree of a repository.
    pub common_dir: PathBuf,
    /// The top of the main working tree, when there is one.
    pub main_toplevel: Option<PathBuf>,
}

impl Repo {
    /// Finds the repository containing `dir`.
    pub fn discover(dir: &Path) -> Result<Repo> {
        let top = try_run(dir, &["rev-parse", "--show-toplevel"])
            .ok_or_else(|| anyhow!("{} isn't inside a git repository", dir.display()))?;
        let toplevel = PathBuf::from(top);
        let common = run(&toplevel, &["rev-parse", "--git-common-dir"])?;
        let mut common_dir = PathBuf::from(common);
        if common_dir.is_relative() {
            common_dir = toplevel.join(common_dir);
        }
        let common_dir = crate::paths::canonical(&common_dir).unwrap_or(common_dir);
        let main_toplevel =
            try_run(&toplevel, &["worktree", "list", "--porcelain"]).and_then(|s| {
                s.lines()
                    .next()
                    .and_then(|l| l.strip_prefix("worktree "))
                    .map(PathBuf::from)
            });
        Ok(Repo {
            toplevel,
            common_dir,
            main_toplevel,
        })
    }

    /// The remote's default branch, else the current branch, else `main`.
    pub fn default_branch(&self) -> String {
        if let Some(r) = try_run(
            &self.toplevel,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        ) && let Some(b) = r.strip_prefix("origin/")
        {
            return b.to_string();
        }
        try_run(
            &self.toplevel,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "main".to_string())
    }

    /// Whether git ignores `path` (relative to the top of the working tree).
    pub fn is_ignored(&self, path: &str) -> bool {
        // Not `status()`, which would hand git this process's stdin and
        // stdout: under `eom mcp` those are the client's pipe, and on
        // Windows starting a child with a pipe another thread is reading
        // blocks until that read ends, which it never does.
        command(&self.toplevel)
            .args(["check-ignore", "-q", "--", path])
            .stdin(std::process::Stdio::null())
            .output()
            .map(|o| o.status)
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Whether `path` is tracked.
    pub fn is_tracked(&self, path: &str) -> bool {
        try_run(&self.toplevel, &["ls-files", "--error-unmatch", "--", path]).is_some()
    }

    /// Paths under `path` with uncommitted changes or untracked files.
    pub fn uncommitted(&self, path: &str) -> Vec<String> {
        try_run(
            &self.toplevel,
            &["status", "--porcelain", "--untracked-files=all", "--", path],
        )
        .map(|s| {
            s.lines()
                .filter(|l| l.len() > 3)
                .map(|l| l[3..].to_string())
                .collect()
        })
        .unwrap_or_default()
    }

    /// A git config value, if set.
    pub fn config(&self, key: &str) -> Option<String> {
        try_run(&self.toplevel, &["config", "--get", key]).filter(|v| !v.is_empty())
    }

    /// The hooks git would run on a commit: files in the hooks folder that
    /// aren't samples, or the folder `core.hooksPath` names.
    pub fn active_hooks(&self) -> Vec<String> {
        let dir = match self.config("core.hooksPath") {
            Some(p) => {
                let p = PathBuf::from(p);
                if p.is_relative() {
                    self.toplevel.join(p)
                } else {
                    p
                }
            }
            None => self.common_dir.join("hooks"),
        };
        let mut hooks: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| e.path().is_file())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| !n.ends_with(".sample"))
                    .collect()
            })
            .unwrap_or_default();
        hooks.sort();
        hooks
    }

    /// The `info/exclude` file shared by every worktree of the repository.
    pub fn exclude_file(&self) -> PathBuf {
        self.common_dir.join("info").join("exclude")
    }
}

/// A setting from the repository's own config (not EO Mini's overrides).
pub fn repo_config(common_dir: &Path, key: &str) -> Option<String> {
    let out = command(common_dir)
        .arg("--git-dir")
        .arg(common_dir)
        .args(["config", "--get", key])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Git as EO Mini's own jobs run it (plan §4): the repository named
/// explicitly with `--git-dir` and `--work-tree`, never through a worktree's
/// `.git` pointer file, with hooks and the file-system monitor off.
#[derive(Debug, Clone)]
pub struct Safe {
    git_dir: PathBuf,
    work_tree: Option<PathBuf>,
    envs: Vec<(String, String)>,
}

impl Safe {
    /// The repository itself, by its common directory.
    pub fn repo(common_dir: &Path) -> Safe {
        Safe {
            git_dir: common_dir.to_path_buf(),
            work_tree: None,
            envs: Vec::new(),
        }
    }

    /// A linked worktree: its admin folder under `<common>/worktrees/` and its files.
    pub fn worktree(admin_dir: &Path, work_tree: &Path) -> Safe {
        Safe {
            git_dir: admin_dir.to_path_buf(),
            work_tree: Some(work_tree.to_path_buf()),
            envs: Vec::new(),
        }
    }

    /// The same, with an extra environment variable on every command.
    pub fn with_env(mut self, key: &str, value: impl Into<String>) -> Safe {
        self.envs.push((key.to_string(), value.into()));
        self
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let dir = self
            .work_tree
            .clone()
            .unwrap_or_else(|| self.git_dir.clone());
        let mut c = command(&dir);
        c.arg("--git-dir").arg(&self.git_dir);
        if let Some(w) = &self.work_tree {
            c.arg("--work-tree").arg(w);
        }
        c.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "advice.detachedHead=false",
        ]);
        c.args(args);
        for (k, v) in &self.envs {
            c.env(k, v);
        }
        c
    }

    /// Runs git and returns its trimmed stdout; fails on a non-zero exit.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let started = std::time::Instant::now();
        let out = self
            .command(args)
            .output()
            .with_context(|| "can't run git; is it installed?".to_string())?;
        crate::runlog::command("git", args, started, &out);
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// Runs git; `None` when it exits non-zero.
    pub fn try_run(&self, args: &[&str]) -> Option<String> {
        let started = std::time::Instant::now();
        let out = self.command(args).output().ok()?;
        crate::runlog::command("git", args, started, &out);
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }
}
