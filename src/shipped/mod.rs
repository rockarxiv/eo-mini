//! The scripts EO Mini ships, built into the binary (plan §10).
//!
//! Each runs as `eom script-run <name>@<version>` inside a job: one JSON object
//! on stdin, one on stdout. Item text (titles, branch names) only ever reaches
//! git as separate arguments, never through a shell.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub mod cleanup;
pub mod forge;
pub mod pr;
pub mod publish;
pub mod reply_pr;
pub mod sync;
pub mod verify;
pub mod watch_pr;
pub mod worktree;

/// The item a script works on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ItemRef {
    pub key: String,
    #[serde(default)]
    pub title: String,
}

/// The repository: its main checkout and its git common directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoRef {
    pub toplevel: PathBuf,
    pub common_dir: PathBuf,
}

/// What a shipped script reads on stdin.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Input {
    pub item: ItemRef,
    pub repo: RepoRef,
    /// The item's worktree: `<worktree folder>/<repo>/<KEY>`, or for an item
    /// made before slice 6.4, `<repository>/.eom/worktrees/<KEY>`.
    pub worktree: PathBuf,
    /// The folders the worktree may be in. Empty from an older input, which
    /// means the repository's `.eom/worktrees`.
    #[serde(default)]
    pub worktree_roots: Vec<PathBuf>,
    /// The item's local branch.
    pub branch: String,
    /// The commit a new branch starts from.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// `project.yaml`'s setup command, run in the worktree.
    #[serde(default)]
    pub setup_cmd: Option<String>,
    /// Untracked files copied from the main checkout (`verify.copy`).
    #[serde(default)]
    pub copy: Vec<String>,
    /// For cleanup: what to remove after archiving (`worktree`, `branch`).
    #[serde(default)]
    pub remove: Vec<String>,
    /// For cleanup: why the item ended, for the archive's message.
    #[serde(default)]
    pub reason: Option<String>,
    /// The item's verify checkout, in EO Mini's data folder (plan §7).
    #[serde(default)]
    pub verify_checkout: Option<PathBuf>,
    /// For cleanup at a `done` step: the commit the branch must end at, the
    /// last reviewed and verified one.
    #[serde(default)]
    pub expect_tip: Option<String>,
    /// For the commit and verify job.
    #[serde(default)]
    pub verify: Option<VerifyInput>,
    /// The secrets the script declares, filled in by the job runner when it
    /// starts the script; never stored with the job.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secrets: std::collections::BTreeMap<String, String>,
    /// For the scripts that talk to the remote and GitHub (phase 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteInput>,
}

/// The remote, the base branch on it and the item's pull request (plan §5).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteInput {
    /// The git remote, `origin`.
    pub name: String,
    /// The base branch, by its name on the remote.
    pub base_branch: String,
    /// The GitHub repository as `owner/name`, when there is one.
    #[serde(default)]
    pub github_repo: Option<String>,
    /// The last verified commit, which is what gets pushed.
    #[serde(default)]
    pub last_verified: Option<String>,
    /// The last verified commit when a reviewer approved, for `sync@2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<String>,
    /// The last verified commit EO Mini pushed.
    #[serde(default)]
    pub pushed: Option<String>,
    /// For `publish@2`: open a regular PR when the repository doesn't allow
    /// drafts. Set by `regular_pr_without_drafts` in the project's settings,
    /// or by the person's `regular_pr` decision that led to this step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regular_pr: bool,
    /// The item's pull request, once there is one.
    #[serde(default)]
    pub pr_number: Option<i64>,
    /// For `request-reviewers@1`: who the person said reviews this
    /// repository's PRs (GitHub logins, or `org/team`). Missing when they
    /// haven't said yet; empty when they said nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
    /// The item's text, for a new pull request.
    #[serde(default)]
    pub body: String,
    /// The project's id, for the hidden marker on what EO Mini posts.
    #[serde(default)]
    pub project_id: String,
    /// The outbox row's nonce for this step's outside effect (plan §7).
    #[serde(default)]
    pub nonce: Option<String>,
    /// For the scans before a push: allowed fingerprints and the size limit.
    #[serde(default)]
    pub allowed_findings: Vec<String>,
    #[serde(default)]
    pub size_limit_mb: Option<u64>,
    /// Agent settings the item's change edits, for the PR's description.
    #[serde(default)]
    pub agent_config: Vec<String>,
    /// Sign the merge commits `sync` makes.
    #[serde(default)]
    pub sign: bool,
    /// The branch on the remote, when it isn't the local branch's name (a
    /// new PR after the person chose `new_pr`).
    #[serde(default)]
    pub pr_branch: Option<String>,
    /// For `reply-pr`: the approved replies not yet posted.
    #[serde(default)]
    pub replies: Vec<ReplyInput>,
    /// For a watch: the state the script returned last time, and when the
    /// person last decided anything on the item (ms).
    #[serde(default)]
    pub watch_state: serde_json::Value,
    #[serde(default)]
    pub last_decision_at: Option<i64>,
}

/// A reply the person approved, for `reply-pr`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReplyInput {
    pub id: i64,
    /// The comment it answers: `c<id>`, `r<id>` or `i<id>` (inline), as
    /// `watch-pr` reported it.
    pub comment_id: String,
    pub body: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

impl RemoteInput {
    /// The item's branch on the remote.
    pub fn branch<'a>(&'a self, input: &'a Input) -> &'a str {
        self.pr_branch.as_deref().unwrap_or(&input.branch)
    }
}

/// What the commit and verify job needs besides the item's worktree.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerifyInput {
    /// The worker's commit message.
    pub message: String,
    /// The step's checks, in order.
    pub checks: Vec<String>,
    /// The last verified commit; the base commit when there's none yet.
    #[serde(default)]
    pub last_verified: Option<String>,
    /// Where the setup fingerprint of the verify checkout is kept.
    pub setup_state: PathBuf,
    #[serde(default)]
    pub test_cmd: Option<String>,
    /// `verify.setup`, or `setup_cmd`.
    #[serde(default)]
    pub setup: Option<String>,
    #[serde(default)]
    pub keep: Vec<String>,
    /// `verify.setup_inputs`; the usual lockfiles when empty.
    #[serde(default)]
    pub setup_inputs: Vec<String>,
    #[serde(default)]
    pub allow_rule_edits: bool,
    /// The verify sandbox; a job queued without it runs as phase 1 did.
    #[serde(default)]
    pub sandbox: SandboxInput,
    /// Git hooks to run as a check inside the sandbox.
    #[serde(default)]
    pub hooks: Vec<String>,
    /// Sign EO Mini's commit.
    #[serde(default)]
    pub sign: bool,
    /// Fingerprints of secret-scan findings the person allowed, for this
    /// item and in `eom/allowed-findings.yaml`.
    #[serde(default)]
    pub allowed_findings: Vec<String>,
    /// New and binary files over this many megabytes fail `staged-files`.
    /// A job queued without it only warns, as phase 1 did.
    #[serde(default)]
    pub size_limit_mb: Option<u64>,
    /// Check the commit already in the worktree again, committing nothing:
    /// after the person allowed a finding (plan §4).
    #[serde(default)]
    pub recheck: bool,
}

/// The verify sandbox's settings for a job (plan §4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxInput {
    #[serde(default)]
    pub enabled: bool,
    /// The tests get the network.
    #[serde(default)]
    pub network: bool,
    /// The project's data folder: hidden from the commands, and home to the
    /// caches and temporary folders EO Mini owns.
    #[serde(default)]
    pub data_dir: PathBuf,
    #[serde(default)]
    pub caches: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub read: Vec<PathBuf>,
}

/// What a shipped script writes on stdout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Output {
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default)]
    pub entry: serde_json::Value,
    /// A watch script's state, handed back on its next run (plan §10).
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub state: serde_json::Value,
}

impl Output {
    pub fn ok(result: &str, entry: serde_json::Value) -> Output {
        Output {
            result: result.to_string(),
            comment: None,
            entry,
            state: serde_json::Value::Null,
        }
    }

    pub fn failed(comment: impl Into<String>, entry: serde_json::Value) -> Output {
        Output {
            result: crate::pipeline::FAILED.to_string(),
            comment: Some(comment.into()),
            entry,
            state: serde_json::Value::Null,
        }
    }
}

/// Runs a shipped script in this process.
pub fn run(name: &str, version: u32, input: &Input) -> Result<Output> {
    Ok(match (name, version) {
        ("worktree", 1) => worktree::run(input),
        ("cleanup", 1) => cleanup::run(input),
        ("verify", 1) => verify::run(input),
        ("sync", 1) => sync::run(input),
        ("sync", 2) => sync::run_v2(input),
        ("publish", 2) => publish::run_v2(input),
        ("publish", 3) => publish::run_v3(input),
        ("request-reviewers", 1) => pr::request_reviewers(input),
        ("ready-pr", 1) => pr::ready(input),
        ("reopen-pr", 1) => pr::reopen(input),
        ("pr-state", 1) => pr::state(input),
        ("watch-pr", 1) => watch_pr::run(input),
        ("reply-pr", 1) => reply_pr::run(input),
        ("publish", 1) => publish::run(input),
        _ => {
            if crate::scripts::shipped(name, version).is_some() {
                bail!("eom:{name}@{version} isn't runnable in this version of eom yet");
            }
            bail!("this eom has no script eom:{name}@{version}");
        }
    })
}

/// The shipped scripts this binary can run.
pub const RUNNABLE: &[(&str, u32)] = &[
    ("worktree", 1),
    ("cleanup", 1),
    ("verify", 1),
    ("sync", 1),
    ("sync", 2),
    ("publish", 1),
    ("publish", 2),
    ("publish", 3),
    ("request-reviewers", 1),
    ("ready-pr", 1),
    ("reopen-pr", 1),
    ("pr-state", 1),
    ("watch-pr", 1),
    ("reply-pr", 1),
];

pub fn runnable(name: &str, version: u32) -> bool {
    RUNNABLE.contains(&(name, version))
}

/// The admin folder under `<common>/worktrees/` that belongs to the worktree
/// at `path`, found from git's side (its `gitdir` file), not from the
/// worktree's own `.git` file, which a worker could rewrite.
pub fn find_admin_dir(common_dir: &Path, path: &Path) -> Option<PathBuf> {
    let want = path.join(".git");
    let want_real = crate::paths::canonical(path).ok().map(|p| p.join(".git"));
    let rd = std::fs::read_dir(common_dir.join("worktrees")).ok()?;
    for e in rd.filter_map(|e| e.ok()) {
        let admin = e.path();
        let Ok(gitdir) = std::fs::read_to_string(admin.join("gitdir")) else {
            continue;
        };
        let gitdir = PathBuf::from(gitdir.trim());
        let real = crate::paths::canonical(&gitdir).ok();
        if gitdir == want || (real.is_some() && real == want_real) {
            return Some(admin);
        }
    }
    None
}

/// Checks that the worktree's `.git` file still points at its admin folder.
pub fn check_pointer(path: &Path, admin: &Path) -> Result<()> {
    let file = path.join(".git");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let Some(target) = text.trim().strip_prefix("gitdir:") else {
        bail!(
            "{} no longer points at its repository; EO Mini won't use a worktree whose .git file was changed. Restore it (it should read `gitdir: {}`), then retry",
            file.display(),
            admin.display()
        );
    };
    let target = PathBuf::from(target.trim());
    let same = target == admin
        || crate::paths::canonical(&target).ok() == crate::paths::canonical(admin).ok();
    if !same {
        bail!(
            "{} points at {} instead of {}; EO Mini won't use a worktree whose .git file was changed. Restore it, then retry",
            file.display(),
            target.display(),
            admin.display()
        );
    }
    Ok(())
}

/// The last `max` characters of some output, on a character boundary, with
/// terminal color and cursor codes taken out so it reads as plain text.
pub fn tail(s: &str, max: usize) -> String {
    let plain = strip_ansi(s);
    let s = plain.trim_end();
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

/// `s` without terminal escape codes: colors and cursor moves (CSI), titles
/// and links (OSC), and other two-character escapes. Carriage returns that
/// redraw a line keep only what was drawn last.
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') && !s.contains('\r') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters and intermediates, then one final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            // A carriage return not followed by a newline redraws the line.
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => {
                let start = out.rfind('\n').map(|i| i + 1).unwrap_or(0);
                out.truncate(start);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod ansi_tests {
    use super::*;

    #[test]
    fn color_codes_and_redrawn_lines_are_taken_out() {
        let raw = "\u{1b}[1m\u{1b}[31merror\u{1b}[0m: it broke\r\n\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{7}\n 10%\r 50%\r100% done\n";
        assert_eq!(strip_ansi(raw), "error: it broke\nlink\n100% done\n");
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(tail("\u{1b}[32mok\u{1b}[0m", 10), "ok");
    }
}
