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
    /// The secrets setup gets, by name, for `worktree` and `verify`
    /// (`crate::setup_secrets`); their values come in `secrets`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_secrets: Vec<String>,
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
    /// The secrets the script declares, or setup's, filled in by the job
    /// runner when it starts the script; never stored with the job.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secrets: std::collections::BTreeMap<String, String>,
    /// For the scripts that talk to the remote and GitHub (phase 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteInput>,
    /// For an imported item's first worktree: what to put in it besides its
    /// branch (`crate::transfer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreInput>,
}

/// The state an imported item's worktree was in where it was exported.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestoreInput {
    /// The export's id, noted in the worktree's admin folder once done, so
    /// a retry never overwrites what a worker wrote since.
    pub id: String,
    /// A commit holding its files as they were, uncommitted ones included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncommitted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeInput>,
    /// The refs that kept these commits, deleted once the worktree has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

/// A merge in progress, for the implementer to finish.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MergeInput {
    pub head: String,
    #[serde(default)]
    pub message: String,
}

/// The remote, the base branch on it and the item's pull request (plan §5).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteInput {
    /// The git remote, `origin`.
    pub name: String,
    /// The base branch, by its name on the remote.
    pub base_branch: String,
    /// The GitHub repository as `owner/name`, when there is one. Kept for
    /// inputs written before `forge`, which say nothing else.
    #[serde(default)]
    pub github_repo: Option<String>,
    /// The forge the repository's pull requests go to, when EO Mini knows
    /// one (`forge::Remote::for_repo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<forge::Remote>,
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
    /// For `request-reviewers@1`: who the person said reviews this item's
    /// PR, or else this repository's PRs (GitHub logins or GitLab usernames,
    /// or a GitHub `org/team`). Missing when they haven't said yet; empty
    /// when they said nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
    /// `reviewers` were named for this item alone (`crate::item_reviewers`),
    /// not for the repository.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewers_of_item: bool,
    /// The people the person added after reviewers were asked on this PR:
    /// `watch-pr@2` says `checks_passed` again for them, and
    /// `request-reviewers@1` asks only them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_reviewers: Option<NewReviewers>,
    /// For `watch-pr`: usernames whose comments and reviews turn into work
    /// besides those of everyone who can push (`crate::commenters`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub act_on_comments_from: Vec<String>,
    /// For `publish`: the labels for a pull request it opens
    /// (`crate::pr_labels`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_labels: Vec<String>,
    /// For `publish`: whom to assign a pull request it opens to
    /// (`crate::pr_assignees`). Empty from an older `eom`: nobody.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_assignees: Vec<String>,
    /// For `publish`: the items in other repositories this one waited for,
    /// whose pull requests a new one links to (`crate::linked_prs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_items: Vec<crate::linked_prs::LinkedItem>,
    /// The title for a new pull request: the item's outside ticket, or else
    /// its key, then its title (`pr_description::title`). Empty from an
    /// older `eom`: the item's title alone.
    #[serde(default)]
    pub title: String,
    /// The description for a new pull request: what changed, why and how
    /// it was tested (`pr_description`), or the item's text.
    #[serde(default)]
    pub body: String,
    /// The project's id, for the hidden marker on what EO Mini posts.
    #[serde(default)]
    pub project_id: String,
    /// The ids of the projects the item was imported from, whose markers are
    /// on what it posted there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_project_ids: Vec<String>,
    /// The outbox row's nonce for this step's outside effect (plan §7).
    #[serde(default)]
    pub nonce: Option<String>,
    /// For the scans before a push: allowed fingerprints and the size limit.
    #[serde(default)]
    pub allowed_findings: Vec<String>,
    /// What the secret scan looks for besides its built-in rules
    /// (`crate::secret_patterns`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_patterns: Vec<crate::secret_patterns::SecretPattern>,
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
    /// The PR's checks this item ignores, by name (`crate::ignore_checks`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_checks: Vec<String>,
    /// Further branches the PR may target, in order, when the remote
    /// doesn't have `base_branch`: an item stacked on another targets that
    /// item's branch, then its own base branch, then the repository's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_fallbacks: Vec<String>,
    /// The item is stacked on another item's branch: its worktree starts
    /// from `base_commit`, that item's local branch, rather than from the
    /// remote's base branch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stacked: bool,
    /// The branch, on the remote, of the item this one was stacked on, kept
    /// after that item merges, so its PR can be moved off it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacked_on_branch: Option<String>,
}

/// Reviewers to ask beyond the ones asked already.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewReviewers {
    pub people: Vec<String>,
    /// The change that named them, by its event's id: a watch reports each
    /// change once.
    #[serde(default)]
    pub change: i64,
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
    /// The repository's forge: `forge`, or GitHub from `github_repo` for
    /// an input written before there was a choice.
    pub fn remote(&self) -> Option<forge::Remote> {
        self.forge.clone().or_else(|| {
            self.github_repo.as_ref().map(|r| forge::Remote {
                kind: forge::Kind::Github,
                host: forge::Kind::Github.default_host().to_string(),
                repo: r.clone(),
            })
        })
    }

    /// The client for the repository's forge, or why there is none.
    pub fn forge(&self) -> Result<Box<dyn forge::Forge>> {
        match self.remote() {
            Some(r) => r.open(),
            None => bail!("{}", forge::unknown_forge_message()),
        }
    }

    /// The item's branch on the remote.
    pub fn branch<'a>(&'a self, input: &'a Input) -> &'a str {
        self.pr_branch.as_deref().unwrap_or(&input.branch)
    }

    /// Whether EO Mini moves a PR that targets `current` to `target`: only
    /// off a branch it chose itself (the stacked-on item's, or one of the
    /// candidates), so a base the person set by hand stays.
    pub fn retargets(&self, current: &str, target: &str) -> bool {
        !target.is_empty()
            && current != target
            && (self.stacked_on_branch.as_deref() == Some(current)
                || (!self.base_fallbacks.is_empty()
                    && (self.base_branch == current
                        || self.base_fallbacks.iter().any(|b| b == current))))
    }

    /// The branch the item's PR targets and its work merges from: the
    /// first of `base_branch` and `base_fallbacks` the remote has. With no
    /// fallbacks it's `base_branch`, unasked. The note says when it isn't
    /// `base_branch`. When the remote can't be asked, `base_branch` stands
    /// and the step that uses it says what went wrong.
    pub fn target(&self, repo: &crate::git::Safe) -> (String, Option<String>) {
        if self.base_fallbacks.is_empty() || self.name.is_empty() {
            return (self.base_branch.clone(), None);
        }
        let all: Vec<&String> = std::iter::once(&self.base_branch)
            .chain(self.base_fallbacks.iter())
            .collect();
        let mut args = vec!["ls-remote".to_string(), "--heads".into(), self.name.clone()];
        args.extend(all.iter().map(|b| format!("refs/heads/{b}")));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let Ok(out) = repo.command(&args).env("GIT_TERMINAL_PROMPT", "0").output() else {
            return (self.base_branch.clone(), None);
        };
        if !out.status.success() {
            return (self.base_branch.clone(), None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let has = |b: &str| {
            text.lines()
                .filter_map(|l| l.split_once('\t'))
                .any(|(_, name)| name == format!("refs/heads/{b}"))
        };
        match all.iter().position(|b| has(b)) {
            Some(0) => (self.base_branch.clone(), None),
            Some(i) => (
                all[i].clone(),
                Some(format!(
                    "{} has no branch {}, so the item's work goes to {} instead.",
                    self.name, self.base_branch, all[i]
                )),
            ),
            // None of them: the last, the repository's base branch, and
            // the step that needs it says it's missing.
            None => (all[all.len() - 1].clone(), None),
        }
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
    /// The item's test profiles, when it picked any: `test_cmd` is then
    /// their commands, not the whole suite (`crate::profiles`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_profiles: Option<Vec<String>>,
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
    /// What the secret scan looks for besides its built-in rules
    /// (`crate::secret_patterns`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_patterns: Vec<crate::secret_patterns::SecretPattern>,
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
    /// The item's build folder, which its check runs reuse
    /// (`sandbox::build_dir`); none when `verify.reuse_build` is off, or for
    /// a job queued before there was one.
    #[serde(default)]
    pub build_dir: Option<PathBuf>,
    /// `verify.jobs`: the most build jobs at once, 0 for no limit; half the
    /// machine's CPUs when not set.
    #[serde(default)]
    pub jobs: Option<u32>,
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

/// Adds to what a job records of its setup which secrets it got, by name,
/// and the files their values were taken out of.
fn note_secrets(
    setup: &mut serde_json::Value,
    secrets: &crate::setup_secrets::SetupSecrets,
    taken_out: &[PathBuf],
) {
    if !secrets.is_empty() {
        setup["secrets"] = serde_json::json!(secrets.names());
    }
    if !taken_out.is_empty() {
        setup["secrets_taken_out_of"] = serde_json::json!(taken_out);
    }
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
        ("watch-pr", 2) => watch_pr::run_v2(input),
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
    ("watch-pr", 2),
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
