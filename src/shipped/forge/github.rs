//! GitHub, as the shipped scripts see it: pull requests through `gh api`,
//! on github.com or a GitHub Enterprise host.
//!
//! CI reports on a commit in two ways there, and a repository can use both:
//! check runs (GitHub Actions and other GitHub Apps) and the older commit
//! statuses (many Jenkins setups). `checks` answers both as one list. Only
//! an Actions job has a log here to read (`job_log`).
//!
//! Every value from EO Mini (a branch name, a title, a body) goes to `gh` as
//! its own argument, never through a shell.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use super::{
    Check, Comment, Forge, Kind, NewPr, Opened, Pr, encode, log_tail, not_found, plain_name,
};

#[derive(Deserialize)]
struct RawRef {
    #[serde(default)]
    sha: String,
    #[serde(default, rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct RawLabel {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RawUser {
    #[serde(default)]
    login: String,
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
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    labels: Vec<RawLabel>,
    #[serde(default)]
    assignees: Vec<RawUser>,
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
            body: r.body.unwrap_or_default(),
            labels: r.labels.into_iter().map(|l| l.name).collect(),
            assignees: r.assignees.into_iter().map(|u| u.login).collect(),
        }
    }
}

/// A GitHub repository, reached through the signed-in `gh`.
pub struct Gh {
    pub repo: String,
    /// `None` for github.com; a GitHub Enterprise host otherwise, passed
    /// to `gh` as `--hostname`.
    pub host: Option<String>,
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
            host: None,
        })
    }

    /// The repository on `host`: github.com, or a GitHub Enterprise host.
    pub fn on_host(host: &str, repo: &str) -> Result<Gh> {
        let mut gh = Gh::new(repo)?;
        if !host.eq_ignore_ascii_case(Kind::Github.default_host()) {
            gh.host = Some(host.to_string());
        }
        Ok(gh)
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

    /// `gh api` on this host; the raw answer.
    fn api_text(&self, args: &[&str]) -> Result<String> {
        let mut all = vec!["api"];
        if let Some(h) = &self.host {
            all.extend(["--hostname", h.as_str()]);
        }
        all.extend_from_slice(args);
        self.exec(&all)
    }

    /// `gh api` on this host; the answer as JSON.
    fn api(&self, args: &[&str]) -> Result<Value> {
        let text = self.api_text(args)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).context("gh's answer wasn't JSON")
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

    /// Every page of a list that comes inside an object, under `key`. There
    /// is no limit on the pages: a list cut short could hide a failed check.
    fn list_in(&self, path: &str, key: &str) -> Result<Vec<Value>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1.. {
            let mut v = self.api(&[&format!("{path}{sep}per_page=100&page={page}")])?;
            let Value::Array(items) = v[key].take() else {
                bail!("GitHub's answer for {path} had no list of {key}");
            };
            let n = items.len();
            all.extend(items);
            if n < 100 {
                break;
            }
        }
        Ok(all)
    }

    /// The repository's path in the API: `repos/owner/name`.
    fn path(&self, rest: &str) -> String {
        format!("repos/{}/{rest}", self.repo)
    }

    /// The PR's conversation comments, review comments and reviews, as
    /// GitHub sends them.
    pub fn issue_comments(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&self.path(&format!("issues/{number}/comments")))
    }

    pub fn review_comments(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&self.path(&format!("pulls/{number}/comments")))
    }

    pub fn reviews(&self, number: i64) -> Result<Vec<Value>> {
        self.list(&self.path(&format!("pulls/{number}/reviews")))
    }
}

impl Forge for Gh {
    fn kind(&self) -> Kind {
        Kind::Github
    }

    /// An old GitHub Enterprise answers only `private`.
    fn visibility(&self) -> Result<super::Visibility> {
        let v = self.api(&[&format!("repos/{}", self.repo)])?;
        v["visibility"]
            .as_str()
            .and_then(super::Visibility::parse)
            .or(match v["private"] {
                Value::Bool(true) => Some(super::Visibility::Private),
                Value::Bool(false) => Some(super::Visibility::Public),
                _ => None,
            })
            .context("GitHub didn't say who can read the repository")
    }

    fn login(&self) -> Result<String> {
        let v = self.api(&["user"])?;
        v["login"]
            .as_str()
            .map(str::to_string)
            .context("GitHub didn't say who gh is signed in as")
    }

    /// Whether `user` can push to the repository (a collaborator, plan §4).
    fn is_collaborator(&self, user: &str) -> bool {
        plain_name("GitHub login", user).is_ok()
            && self
                .api(&[&self.path(&format!("collaborators/{user}"))])
                .is_ok()
    }

    fn pr(&self, number: i64) -> Result<Pr> {
        let v = self.api(&[&self.path(&format!("pulls/{number}"))])?;
        Ok(serde_json::from_value::<RawPr>(v)
            .context("GitHub's answer about the PR wasn't what EO Mini expected")?
            .into())
    }

    fn find_pr(&self, branch: &str) -> Result<Option<Pr>> {
        let v = self.api(&[&self.path(&format!(
            "pulls?state=all&per_page=100&head={}:{}",
            self.owner(),
            branch
        ))])?;
        let list: Vec<RawPr> = serde_json::from_value(v)
            .context("GitHub's list of PRs wasn't what EO Mini expected")?;
        Ok(list
            .into_iter()
            .map(Pr::from)
            .filter(|p| p.head_ref == branch)
            .max_by_key(|p| p.number))
    }

    /// GitHub can't set labels as it opens a PR; `label_new_pr` does it.
    fn create_pr(&self, new: &NewPr) -> Result<Opened> {
        let NewPr {
            head,
            base,
            title,
            body,
            draft,
            regular_body,
            labels: _,
        } = *new;
        let path = self.path("pulls");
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
                Ok(v) => return Ok(Opened::Pr(Box::new(parse_pr(v)?), true)),
                Err(e)
                    if e.to_string()
                        .contains("Draft pull requests are not supported") => {}
                Err(e) => return Err(e),
            }
            let Some(regular) = regular_body else {
                return Ok(Opened::DraftsUnsupported);
            };
            return Ok(Opened::Pr(
                Box::new(parse_pr(call(&fields(regular), false)?)?),
                false,
            ));
        }
        Ok(Opened::Pr(
            Box::new(parse_pr(call(&fields(body), false)?)?),
            false,
        ))
    }

    /// GitHub finds a label whatever the case of its letters, and answers
    /// its own spelling.
    fn find_label(&self, name: &str) -> Result<Option<String>> {
        match self.api(&[&self.path(&format!("labels/{}", encode(name)))]) {
            Ok(v) => Ok(v["name"].as_str().map(str::to_string)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Adds to the labels the PR has, through the issue it also is.
    fn label_new_pr(&self, pr: &Pr, labels: &[String]) -> Result<Vec<String>> {
        let path = self.path(&format!("issues/{}/labels", pr.number));
        let fields: Vec<String> = labels.iter().map(|l| format!("labels[]={l}")).collect();
        let mut args: Vec<&str> = vec!["-X", "POST", &path];
        for f in &fields {
            args.push("-f");
            args.push(f);
        }
        let on = self.api(&args)?;
        Ok(on
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str().map(str::to_string))
            .collect())
    }

    /// GitHub says whether it can assign them in this repository.
    fn find_assignee(&self, name: &str) -> Result<Option<String>> {
        plain_name("GitHub login", name)?;
        match self.api(&[&self.path(&format!("assignees/{name}"))]) {
            Ok(_) => Ok(Some(name.to_string())),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Adds to the people the PR has, through the issue it also is.
    fn assign_new_pr(&self, pr: &Pr, people: &[String]) -> Result<Vec<String>> {
        let path = self.path(&format!("issues/{}/assignees", pr.number));
        let fields: Vec<String> = people.iter().map(|p| format!("assignees[]={p}")).collect();
        let mut args: Vec<&str> = vec!["-X", "POST", &path];
        for f in &fields {
            args.push("-f");
            args.push(f);
        }
        let issue = self.api(&args)?;
        Ok(issue["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| u["login"].as_str().map(str::to_string))
            .collect())
    }

    fn set_base(&self, number: i64, base: &str) -> Result<Pr> {
        let v = self.api(&[
            "-X",
            "PATCH",
            &self.path(&format!("pulls/{number}")),
            "-f",
            &format!("base={base}"),
        ])?;
        parse_pr(v)
    }

    fn reopen(&self, number: i64) -> Result<Pr> {
        let v = self.api(&[
            "-X",
            "PATCH",
            &self.path(&format!("pulls/{number}")),
            "-f",
            "state=open",
        ])?;
        parse_pr(v)
    }

    /// GitHub's REST API can't mark a PR ready, so this is `gh pr ready`.
    fn ready(&self, number: i64) -> Result<()> {
        let repo = match &self.host {
            Some(h) => format!("{h}/{}", self.repo),
            None => self.repo.clone(),
        };
        self.exec(&["pr", "ready", &number.to_string(), "--repo", &repo])?;
        Ok(())
    }

    /// People by login, teams as `org/team`. GitHub keeps reviewers it
    /// already has, so asking again is harmless.
    fn request_reviewers(&self, number: i64, people: &[String]) -> Result<()> {
        let path = self.path(&format!("pulls/{number}/requested_reviewers"));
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

    fn comments(&self, number: i64) -> Result<Vec<Comment>> {
        let mut out = Vec::new();
        let login = |v: &Value| v["user"]["login"].as_str().unwrap_or_default().to_string();
        let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
        for c in self.issue_comments(number)? {
            out.push(Comment {
                id: format!("c{}", c["id"]),
                kind: "comment",
                author: login(&c),
                body: text(&c, "body"),
                review_state: None,
                path: None,
                line: None,
                thread: None,
                url: text(&c, "html_url"),
            });
        }
        for r in self.reviews(number)? {
            let state = text(&r, "state");
            if state == "PENDING" {
                continue;
            }
            out.push(Comment {
                id: format!("r{}", r["id"]),
                kind: "review",
                author: login(&r),
                body: text(&r, "body"),
                review_state: Some(state),
                path: None,
                line: None,
                thread: None,
                url: text(&r, "html_url"),
            });
        }
        for c in self.review_comments(number)? {
            // Every reply names the thread's first comment, also when that
            // one was deleted.
            let first = c["in_reply_to_id"].as_i64().or(c["id"].as_i64());
            out.push(Comment {
                id: format!("i{}", c["id"]),
                kind: "review_comment",
                author: login(&c),
                body: text(&c, "body"),
                review_state: None,
                path: c["path"].as_str().map(str::to_string),
                line: c["line"].as_i64().or(c["original_line"].as_i64()),
                thread: first.map(|id| id.to_string()),
                url: text(&c, "html_url"),
            });
        }
        Ok(out)
    }

    fn comment(&self, number: i64, body: &str) -> Result<String> {
        let field = format!("body={body}");
        let v = self.api(&[
            "-X",
            "POST",
            &self.path(&format!("issues/{number}/comments")),
            "-f",
            &field,
        ])?;
        Ok(v["html_url"].as_str().unwrap_or_default().to_string())
    }

    fn reply_inline(&self, number: i64, comment_id: &str, body: &str) -> Result<String> {
        let id = comment_id.strip_prefix('i').unwrap_or(comment_id);
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            bail!("`{comment_id}` isn't a GitHub inline comment");
        }
        let field = format!("body={body}");
        let v = self.api(&[
            "-X",
            "POST",
            &self.path(&format!("pulls/{number}/comments/{id}/replies")),
            "-f",
            &field,
        ])?;
        Ok(v["html_url"].as_str().unwrap_or_default().to_string())
    }

    /// The commit's check runs and its commit statuses. Both have to be
    /// read: with one of them missing, a failed build could go unseen, so
    /// that is an error rather than a shorter list.
    fn checks(&self, sha: &str) -> Result<Vec<Check>> {
        let runs = self
            .list_in(
                &self.path(&format!("commits/{sha}/check-runs?filter=latest")),
                "check_runs",
            )
            .context("can't read the commit's check runs on GitHub")?;
        // The combined status holds only the newest status of each context.
        let statuses = self
            .list_in(&self.path(&format!("commits/{sha}/status")), "statuses")
            .context(
                "can't read the commit's statuses on GitHub, where some CI reports its results (a fine-grained token needs read access to commit statuses)",
            )?;
        Ok(latest_runs(runs)
            .iter()
            .map(check_of)
            .chain(statuses.iter().map(check_of_status))
            .collect())
    }

    /// An Actions job's check run has the job's own number and its page
    /// (`…/actions/runs/<run>/job/<job>`), which GitHub writes. Another
    /// app's check run has a page of its own (`…/runs/<id>`), also when a
    /// workflow step made it, and a commit status's id isn't a number.
    fn is_job(&self, check: &Check) -> bool {
        let page = check.url.split(['?', '#']).next().unwrap_or_default();
        !check.id.is_empty()
            && check.id.chars().all(|c| c.is_ascii_digit())
            && page.contains("/actions/runs/")
            && page.ends_with(&format!("/job/{}", check.id))
    }

    /// GitHub answers with a redirect to the log's file, which `gh`
    /// follows. It keeps logs for 90 days unless the repository says
    /// otherwise, and a fine-grained token needs read access to Actions.
    fn job_log(&self, check: &Check) -> Result<String> {
        let log = self.api_text(&[&self.path(&format!("actions/jobs/{}/logs", check.id))])?;
        Ok(log_tail(&up_to_the_error(&log)))
    }
}

/// An Actions job's log up to the end of the step that failed, without the
/// time in front of every line and the color codes.
///
/// After a failed step the job still runs its cleanup, which writes more
/// than a log's end holds (`actions/checkout` alone some 4,000 bytes), so
/// the plain end of the log would leave the error out. The failed step's
/// last line starts with `##[error]`; what follows it goes from where the
/// next step starts. A log with no such line is kept whole.
fn up_to_the_error(log: &str) -> String {
    let plain = crate::shipped::strip_ansi(log.trim_start_matches('\u{feff}'));
    let mut lines: Vec<&str> = plain.lines().map(without_time).collect();
    if let Some(error) = lines.iter().rposition(|l| l.starts_with("##[error]")) {
        let next = lines[error..].iter().position(|l| {
            l.starts_with("##[group]Run ")
                || *l == "Post job cleanup."
                || *l == "Cleaning up orphan processes"
        });
        if let Some(n) = next {
            lines.truncate(error + n);
        }
    }
    lines.join("\n")
}

/// A line of an Actions log without the time GitHub puts in front of it:
/// `2026-12-28T21:23:59.3290389Z `.
fn without_time(line: &str) -> &str {
    match line.split_once(' ') {
        Some((time, rest))
            if time.len() >= 20
                && time.ends_with('Z')
                && time.as_bytes()[10] == b'T'
                && time[..time.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | ':' | '.' | 'T')) =>
        {
            rest
        }
        _ => line,
    }
}

fn parse_pr(v: Value) -> Result<Pr> {
    Ok(serde_json::from_value::<RawPr>(v)
        .context("GitHub's answer about the new PR wasn't what EO Mini expected")?
        .into())
}

/// A check run as a [`Check`]. Its id is the run's number as text, which
/// is what the PR watch's state has always kept.
fn check_of(r: &Value) -> Check {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Check {
        id: r["id"].to_string(),
        name: text(&r["name"]),
        status: text(&r["status"]),
        conclusion: r["conclusion"].as_str().map(str::to_string),
        title: r["output"]["title"].as_str().map(str::to_string),
        summary: text(&r["output"]["summary"]),
        text: text(&r["output"]["text"]),
        url: text(&r["html_url"]),
    }
}

/// A commit status as a [`Check`]. Its id starts with `s`, so it can't be
/// taken for a check run's.
fn check_of_status(s: &Value) -> Check {
    let text = |k: &str| s[k].as_str().unwrap_or_default().to_string();
    let (status, conclusion) = match s["state"].as_str().unwrap_or_default() {
        "success" => ("completed", Some("success")),
        // `error` is the CI itself breaking: no result, so not a pass.
        "failure" | "error" => ("completed", Some("failure")),
        // `pending`, or a word EO Mini doesn't know: not finished.
        _ => ("pending", None),
    };
    Check {
        id: format!("s{}", s["id"]),
        name: text("context"),
        status: status.to_string(),
        conclusion: conclusion.map(str::to_string),
        title: s["description"].as_str().map(str::to_string),
        summary: String::new(),
        text: String::new(),
        url: text("target_url"),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    #[test]
    fn commit_statuses_read_as_checks() {
        let status = |state: &str| {
            check_of_status(&json!({
                "id": 7, "context": "ci/jenkins", "state": state,
                "description": "Build #12", "target_url": "https://ci.example.com/12",
            }))
        };
        let c = status("success");
        assert!(c.completed() && !c.failing());
        assert_eq!(c.name, "ci/jenkins");
        assert_eq!(c.title.as_deref(), Some("Build #12"));
        assert_eq!(c.url, "https://ci.example.com/12");
        assert!(status("failure").failing());
        assert!(status("error").failing());
        assert!(!status("pending").completed());
        assert!(!status("something new").completed());
        // GitHub sends null for a description or an address nobody gave.
        let c = check_of_status(&json!({
            "id": 7, "context": "ci", "state": "success", "description": null, "target_url": null,
        }));
        assert_eq!((c.title, c.url.as_str()), (None, ""));
    }

    #[test]
    fn only_an_actions_job_has_a_log() {
        let gh = Gh::new("acme/app").unwrap();
        let run = |url: &str| check_of(&json!({ "id": 7, "name": "test", "html_url": url }));
        let job = "https://github.com/acme/app/actions/runs/5/job/7";
        assert!(gh.is_job(&run(job)));
        assert!(gh.is_job(&run(&format!("{job}?pr=3"))));
        assert!(gh.is_job(&run(
            "https://git.example.com/acme/app/actions/runs/5/job/7"
        )));
        // Another app's check run, or one a workflow step made.
        assert!(!gh.is_job(&run("https://github.com/acme/app/runs/7")));
        // Another job's page.
        assert!(!gh.is_job(&run("https://github.com/acme/app/actions/runs/5/job/17")));
        assert!(!gh.is_job(&run("")));
        // A commit status can name any address.
        let status = check_of_status(&json!({ "id": 7, "context": "ci", "target_url": job }));
        assert!(!gh.is_job(&status));
    }

    #[test]
    fn an_actions_log_ends_with_the_error_not_the_cleanup() {
        let at = "2026-12-28T21:23:59.3290389Z ";
        let log = |lines: &[&str]| -> String {
            let lines: Vec<String> = lines.iter().map(|l| format!("{at}{l}\r\n")).collect();
            format!("\u{feff}{}", lines.concat())
        };
        let failed = log(&[
            "##[group]Run cargo test",
            "\u{1b}[1m\u{1b}[91merror\u{1b}[0m: the greeting is missing",
            "2026-01-01 is the program's own date",
            "",
            "##[error]Process completed with exit code 1.",
            "a second line of the message",
            "Post job cleanup.",
            "[command]/usr/bin/git config --local --unset x",
            "Cleaning up orphan processes",
        ]);
        assert_eq!(
            up_to_the_error(&failed),
            "##[group]Run cargo test\nerror: the greeting is missing\n2026-01-01 is the program's own date\n\n##[error]Process completed with exit code 1.\na second line of the message"
        );
        // A step that runs whatever happened comes after the failed one.
        let more = log(&["##[error]It broke", "##[group]Run ./upload.sh", "uploaded"]);
        assert_eq!(up_to_the_error(&more), "##[error]It broke");
        // Of two errors, the last: a step may fail without failing the job.
        let two = log(&["##[error]allowed", "##[group]Run b", "##[error]real"]);
        assert!(up_to_the_error(&two).ends_with("##[error]real"));
        // No error line: the log as it is.
        assert_eq!(up_to_the_error(&log(&["one", "two"])), "one\ntwo");
        assert_eq!(up_to_the_error(""), "");
    }

    #[test]
    fn the_time_goes_and_the_rest_of_the_line_stays() {
        assert_eq!(
            without_time("2026-12-28T21:23:59.3290389Z   indented"),
            "  indented"
        );
        assert_eq!(without_time("2026-12-28T21:23:59.3290389Z "), "");
        for line in [
            "",
            "plain text",
            "12345678901234567890Z x",
            "2026-12-28 21:23:59 x",
        ] {
            assert_eq!(without_time(line), line);
        }
    }

    #[test]
    fn a_status_and_a_check_run_never_share_an_id() {
        let run = check_of(&json!({ "id": 7, "name": "test", "status": "completed" }));
        let status = check_of_status(&json!({ "id": 7, "context": "test", "state": "success" }));
        assert_eq!(run.id, "7", "what the state of items already watched holds");
        assert_ne!(run.id, status.id);
    }
}
