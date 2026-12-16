//! GitHub, as the shipped scripts see it: pull requests through `gh api`.
//!
//! Every value from EO Mini (a branch name, a title, a body) goes to `gh` as
//! its own argument, never through a shell.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

/// A pull request, as EO Mini needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub number: i64,
    pub url: String,
    /// `open` or `closed`.
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    /// The commit at the head of the PR's branch, as GitHub last saw it. A
    /// merge counts as the item's when this is the commit EO Mini pushed,
    /// which holds for squash and rebase merges too.
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    /// GitHub's word on merging it: `dirty` means a conflict with the base.
    /// GitHub works it out lazily, so it can be missing or `unknown`.
    pub mergeable_state: Option<String>,
}

#[derive(Deserialize)]
struct RawRef {
    #[serde(default)]
    sha: String,
    #[serde(default, rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct RawPr {
    number: i64,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    merged: Option<bool>,
    head: RawRef,
    base: RawRef,
    #[serde(default)]
    mergeable_state: Option<String>,
}

impl From<RawPr> for Pr {
    fn from(r: RawPr) -> Pr {
        Pr {
            number: r.number,
            url: r.html_url,
            state: r.state,
            draft: r.draft,
            merged: r.merged.unwrap_or(false) || r.merged_at.is_some(),
            head_sha: r.head.sha,
            head_ref: r.head.name,
            base_ref: r.base.name,
            mergeable_state: r.mergeable_state,
        }
    }
}

/// A GitHub repository, reached through the signed-in `gh`.
pub struct Gh {
    pub repo: String,
}

/// What `gh` answered when a call failed.
#[derive(Debug)]
pub struct GhError(pub String);

impl std::fmt::Display for GhError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GhError {}

impl Gh {
    pub fn new(repo: &str) -> Result<Gh> {
        if crate::github::slug_from_url(&format!("https://github.com/{repo}")).as_deref()
            != Some(repo)
        {
            bail!("`{repo}` isn't a GitHub repository name like owner/name");
        }
        Ok(Gh {
            repo: repo.to_string(),
        })
    }

    /// Whether anyone can read the repository; `eom init` puts `approve-push`
    /// in front of `publish` when they can.
    pub fn is_public(&self) -> Result<bool> {
        let v = self.run(&["api", &format!("repos/{}", self.repo)])?;
        Ok(v["private"] == Value::Bool(false))
    }

    pub fn owner(&self) -> &str {
        self.repo.split('/').next().unwrap_or_default()
    }

    /// Runs `gh` with these arguments and returns what it printed.
    pub fn exec(&self, args: &[&str]) -> Result<String> {
        let started = std::time::Instant::now();
        let out = Command::new("gh")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .stdin(Stdio::null())
            .output()
            .context("can't run gh; is the GitHub CLI installed?")?;
        crate::runlog::command("gh", args, started, &out);
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(GhError(if err.is_empty() {
                format!("gh {} failed", args.first().unwrap_or(&""))
            } else {
                err
            })
            .into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs `gh` with these arguments and parses its JSON answer.
    pub fn run(&self, args: &[&str]) -> Result<Value> {
        let text = self.exec(args)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).context("gh's answer wasn't JSON")
    }

    fn api(&self, args: &[&str]) -> Result<Value> {
        let mut all = vec!["api"];
        all.extend_from_slice(args);
        self.run(&all)
    }

    /// Every page of a list (at most 1,000 entries).
    pub fn list(&self, path: &str) -> Result<Vec<Value>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=10 {
            let v = self.api(&[&format!("{path}{sep}per_page=100&page={page}")])?;
            let Value::Array(items) = v else {
                bail!("GitHub's answer for {path} wasn't a list");
            };
            let n = items.len();
            all.extend(items);
            if n < 100 {
                break;
            }
        }
        Ok(all)
    }

    /// The account `gh` is signed in as.
    pub fn login(&self) -> Result<String> {
        let v = self.api(&["user"])?;
        v["login"]
            .as_str()
            .map(str::to_string)
            .context("GitHub didn't say who gh is signed in as")
    }

    /// Asks these people and teams (`org/team`) to review PR `number`.
    /// GitHub keeps reviewers it already has, so asking again is harmless.
    pub fn request_reviewers(&self, number: i64, people: &[String]) -> Result<()> {
        let path = format!("repos/{}/pulls/{number}/requested_reviewers", self.repo);
        let mut fields = Vec::new();
        for p in people {
            match p.split_once('/') {
                Some((_, team)) => fields.push(format!("team_reviewers[]={team}")),
                None => fields.push(format!("reviewers[]={p}")),
            }
        }
        let mut args: Vec<&str> = vec!["-X", "POST", &path];
        for f in &fields {
            args.push("-f");
            args.push(f);
        }
        self.api(&args)?;
        Ok(())
    }

    /// Whether `user` can push to the repository (a collaborator, plan §4).
    pub fn is_collaborator(&self, user: &str) -> bool {
        self.api(&[&format!("repos/{}/collaborators/{user}", self.repo)])
            .is_ok()
    }

    /// The PR's conversation comments, review comments and reviews.
    pub fn issue_comments(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&format!("repos/{}/issues/{number}/comments", self.repo))
    }

    pub fn review_comments(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&format!("repos/{}/pulls/{number}/comments", self.repo))
    }

    pub fn reviews(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&format!("repos/{}/pulls/{number}/reviews", self.repo))
    }

    /// The check runs on a commit: the latest run of each check, so a check
    /// that failed and then passed on a re-run counts as passing.
    pub fn check_runs(&self, sha: &str) -> Result<Vec<Value>> {
        let v = self.api(&[&format!(
            "repos/{}/commits/{sha}/check-runs?filter=latest&per_page=100",
            self.repo
        )])?;
        Ok(latest_runs(
            v["check_runs"].as_array().cloned().unwrap_or_default(),
        ))
    }

    /// Marks a draft PR ready for review. GitHub's REST API can't, so this is
    /// `gh pr ready`.
    pub fn ready(&self, number: i64) -> Result<()> {
        self.exec(&["pr", "ready", &number.to_string(), "--repo", &self.repo])?;
        Ok(())
    }

    /// Posts a comment on the PR's conversation; answers its address.
    pub fn comment(&self, number: i64, body: &str) -> Result<String> {
        let field = format!("body={body}");
        let v = self.api(&[
            "-X",
            "POST",
            &format!("repos/{}/issues/{number}/comments", self.repo),
            "-f",
            &field,
        ])?;
        Ok(v["html_url"].as_str().unwrap_or_default().to_string())
    }

    /// Replies in the thread of inline review comment `id`.
    pub fn reply_inline(&self, number: i64, id: &str, body: &str) -> Result<String> {
        let field = format!("body={body}");
        let v = self.api(&[
            "-X",
            "POST",
            &format!("repos/{}/pulls/{number}/comments/{id}/replies", self.repo),
            "-f",
            &field,
        ])?;
        Ok(v["html_url"].as_str().unwrap_or_default().to_string())
    }

    /// Moves an open PR to another base branch.
    pub fn set_base(&self, number: i64, base: &str) -> Result<Pr> {
        let v = self.api(&[
            "-X",
            "PATCH",
            &format!("repos/{}/pulls/{number}", self.repo),
            "-f",
            &format!("base={base}"),
        ])?;
        parse_pr(v)
    }

    /// Reopens a closed PR.
    pub fn reopen(&self, number: i64) -> Result<Pr> {
        let v = self.api(&[
            "-X",
            "PATCH",
            &format!("repos/{}/pulls/{number}", self.repo),
            "-f",
            "state=open",
        ])?;
        parse_pr(v)
    }

    pub fn pr(&self, number: i64) -> Result<Pr> {
        let v = self.api(&[&format!("repos/{}/pulls/{number}", self.repo)])?;
        Ok(serde_json::from_value::<RawPr>(v)
            .context("GitHub's answer about the PR wasn't what EO Mini expected")?
            .into())
    }

    /// The newest PR whose head is this branch of this repository, open or
    /// not. A branch EO Mini pushed never gets a second PR (plan §10).
    pub fn find_pr(&self, branch: &str) -> Result<Option<Pr>> {
        let v = self.api(&[&format!(
            "repos/{}/pulls?state=all&per_page=100&head={}:{}",
            self.repo,
            self.owner(),
            branch
        )])?;
        let list: Vec<RawPr> = serde_json::from_value(v)
            .context("GitHub's list of PRs wasn't what EO Mini expected")?;
        Ok(list
            .into_iter()
            .map(Pr::from)
            .filter(|p| p.head_ref == branch)
            .max_by_key(|p| p.number))
    }

    /// Opens a PR; as a draft when `draft`. When the repository doesn't
    /// allow drafts it opens a regular PR with `regular_body` if that is
    /// given, and otherwise opens nothing and says so.
    pub fn create_pr(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
        regular_body: Option<&str>,
    ) -> Result<Opened> {
        let path = format!("repos/{}/pulls", self.repo);
        let fields = |body: &str| {
            [
                format!("head={head}"),
                format!("base={base}"),
                format!("title={title}"),
                format!("body={body}"),
            ]
        };
        let call = |fields: &[String], draft: bool| {
            let mut args: Vec<&str> = vec!["-X", "POST", &path];
            for f in fields {
                args.push("-f");
                args.push(f);
            }
            if draft {
                args.extend(["-F", "draft=true"]);
            }
            self.api(&args)
        };
        if draft {
            match call(&fields(body), true) {
                Ok(v) => return Ok(Opened::Pr(parse_pr(v)?, true)),
                Err(e)
                    if e.to_string()
                        .contains("Draft pull requests are not supported") => {}
                Err(e) => return Err(e),
            }
            let Some(regular) = regular_body else {
                return Ok(Opened::DraftsUnsupported);
            };
            return Ok(Opened::Pr(parse_pr(call(&fields(regular), false)?)?, false));
        }
        Ok(Opened::Pr(parse_pr(call(&fields(body), false)?)?, false))
    }
}

/// What `create_pr` did: opened a PR (a draft when the flag says so), or
/// nothing, because the repository doesn't allow drafts and a regular PR
/// wasn't allowed.
pub enum Opened {
    Pr(Pr, bool),
    DraftsUnsupported,
}

fn parse_pr(v: Value) -> Result<Pr> {
    Ok(serde_json::from_value::<RawPr>(v)
        .context("GitHub's answer about the new PR wasn't what EO Mini expected")?
        .into())
}

/// The hidden marker on what EO Mini posts (plan §7).
pub fn marker(project_id: &str, key: &str, marker_id: &str) -> String {
    format!("<!-- eom:{project_id}:{key}:{marker_id} -->")
}

/// Keeps the newest run of each check (by name, and by the app that ran it
/// when GitHub says), as GitHub's `filter=latest` does.
fn latest_runs(runs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for r in runs {
        let key = |v: &Value| (v["name"].clone(), v["app"]["id"].clone());
        let newer = |a: &Value, b: &Value| {
            let at = |v: &Value| v["started_at"].as_str().unwrap_or_default().to_string();
            (at(a), a["id"].as_i64().unwrap_or(0)) > (at(b), b["id"].as_i64().unwrap_or(0))
        };
        match out.iter_mut().find(|o| key(o) == key(&r)) {
            Some(o) if newer(&r, o) => *o = r,
            Some(_) => {}
            None => out.push(r),
        }
    }
    out
}

/// Check conclusions that count as failing.
pub const FAILING: &[&str] = &["failure", "timed_out", "action_required", "startup_failure"];

/// The CI on a commit in short, for an entry: `passing`, `failing`,
/// `pending` or `none`, the counts, and each check's name, status and
/// conclusion (no output: that is untrusted text, reported only on failure).
pub fn ci_summary(runs: &[Value]) -> Value {
    let done = |r: &&Value| r["status"] == "completed";
    let failing = runs
        .iter()
        .filter(done)
        .filter(|r| {
            r["conclusion"]
                .as_str()
                .is_some_and(|c| FAILING.contains(&c))
        })
        .count();
    let pending = runs.iter().filter(|r| !done(r)).count();
    let state = if runs.is_empty() {
        "none"
    } else if failing > 0 {
        "failing"
    } else if pending > 0 {
        "pending"
    } else {
        "passing"
    };
    serde_json::json!({
        "state": state,
        "total": runs.len(),
        "failing": failing,
        "pending": pending,
        "checks": runs
            .iter()
            .map(|r| serde_json::json!({
                "name": r["name"],
                "status": r["status"],
                "conclusion": r["conclusion"],
            }))
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod latest_tests {
    use super::{ci_summary, latest_runs};
    use serde_json::json;

    #[test]
    fn the_ci_summary_says_how_the_checks_stand() {
        assert_eq!(ci_summary(&[])["state"], "none");
        let runs = vec![
            json!({ "name": "test", "status": "completed", "conclusion": "success" }),
            json!({ "name": "lint", "status": "in_progress", "conclusion": null }),
        ];
        let s = ci_summary(&runs);
        assert_eq!(s["state"], "pending");
        assert_eq!(s["pending"], 1);
        assert_eq!(s["checks"][1]["name"], "lint");
        let runs = vec![
            json!({ "name": "test", "status": "completed", "conclusion": "failure" }),
            json!({ "name": "lint", "status": "in_progress", "conclusion": null }),
        ];
        assert_eq!(ci_summary(&runs)["state"], "failing");
        let runs = vec![json!({ "name": "test", "status": "completed", "conclusion": "skipped" })];
        assert_eq!(ci_summary(&runs)["state"], "passing");
    }

    #[test]
    fn a_rerun_replaces_the_failed_run_of_the_same_check() {
        let runs = vec![
            json!({ "id": 1, "name": "test", "conclusion": "failure" }),
            json!({ "id": 2, "name": "lint", "conclusion": "success" }),
            json!({ "id": 3, "name": "test", "conclusion": "success" }),
        ];
        let latest = latest_runs(runs);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0]["id"], 3);
        assert_eq!(latest[1]["id"], 2);
    }
}
