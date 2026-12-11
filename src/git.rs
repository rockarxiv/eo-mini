//! Small, read-mostly git helpers. Arguments are always passed as separate
//! arguments, never through a shell.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

/// Runs git in `dir` and returns its trimmed stdout. Fails on a non-zero exit.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command(dir)
        .args(args)
        .output()
        .with_context(|| "can't run git; is it installed?".to_string())?;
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
    let out = command(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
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
        let common_dir = std::fs::canonicalize(&common_dir).unwrap_or(common_dir);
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
        command(&self.toplevel)
            .args(["check-ignore", "-q", "--", path])
            .status()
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
