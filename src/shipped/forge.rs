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

    /// Runs `gh` with these arguments and parses its JSON answer.
    pub fn run(&self, args: &[&str]) -> Result<Value> {
        let out = Command::new("gh")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .stdin(Stdio::null())
            .output()
            .context("can't run gh; is the GitHub CLI installed?")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(GhError(if err.is_empty() {
                format!("gh {} failed", args.first().unwrap_or(&""))
            } else {
                err
            })
            .into());
        }
        let text = String::from_utf8_lossy(&out.stdout);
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

    /// Opens a PR; as a draft when `draft`, falling back to a regular PR when
    /// the repository doesn't allow drafts. The flag says which it got.
    pub fn create_pr(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<(Pr, bool)> {
        let path = format!("repos/{}/pulls", self.repo);
        let fields = [
            format!("head={head}"),
            format!("base={base}"),
            format!("title={title}"),
            format!("body={body}"),
        ];
        let mut args: Vec<&str> = vec!["-X", "POST", &path];
        for f in &fields {
            args.push("-f");
            args.push(f);
        }
        if draft {
            let mut with_draft = args.clone();
            with_draft.extend(["-F", "draft=true"]);
            match self.api(&with_draft) {
                Ok(v) => return Ok((parse_pr(v)?, true)),
                Err(e)
                    if e.to_string()
                        .contains("Draft pull requests are not supported") => {}
                Err(e) => return Err(e),
            }
        }
        Ok((parse_pr(self.api(&args)?)?, false))
    }
}

fn parse_pr(v: Value) -> Result<Pr> {
    Ok(serde_json::from_value::<RawPr>(v)
        .context("GitHub's answer about the new PR wasn't what EO Mini expected")?
        .into())
}

/// The hidden marker on what EO Mini posts (plan §7).
pub fn marker(project_id: &str, key: &str, nonce: &str) -> String {
    format!("<!-- eom:{project_id}:{key}:{nonce} -->")
}
