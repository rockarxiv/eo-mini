//! GitLab, as the shipped scripts see it: merge requests through `glab api`,
//! on gitlab.com or a company's own GitLab.
//!
//! How GitLab's words map onto EO Mini's (the scripts say "PR" throughout):
//!
//! - A pull request is a merge request; its number is the MR's `iid`.
//! - A draft is an MR whose title starts with `Draft:`. GitLab always
//!   allows drafts, so `publish` never answers `drafts_unsupported` here.
//! - Comments are the MR's notes. A note on the diff is an inline comment
//!   (`i<note>.<discussion>`), and a reply goes into its discussion.
//! - Reviews are GitLab's own system notes: "approved this merge request"
//!   is an approval and "requested changes" a change request. GitLab has
//!   no review body; what the reviewer wrote comes as ordinary notes.
//! - Checks are the commit's statuses: the latest pipeline jobs and any
//!   outside statuses. A failed job with `allow_failure` counts as neutral,
//!   a manual job that never ran as skipped. A failed job comes with the end
//!   of its log (`job_log`).
//! - Reviewers are people only; GitLab can't ask a group to review an MR.
//! - Labels go on with the MR, so a pipeline that looks at them sees them
//!   from the start. GitLab drops them without a word when the account may
//!   not set them; its answer lists the ones the MR has.
//! - Assignees are people only, and on GitLab Free an MR has one. GitLab
//!   drops the ones it can't assign without a word, too.
//! - Someone can push when they're a member with Developer access or more.
//!
//! Every value from EO Mini (a branch name, a title, a body) goes to `glab`
//! as its own argument, never through a shell.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{
    Check, Comment, Forge, Kind, NewPr, Opened, Pr, encode, log_tail, not_found, plain_name,
    repo_path,
};

/// Developer access: enough to push.
const DEVELOPER: i64 = 30;

/// A GitLab project, reached through the signed-in `glab`.
pub struct Glab {
    pub host: String,
    /// `group/sub/name`.
    pub repo: String,
}

/// What `glab` answered when a call failed.
#[derive(Debug)]
pub struct GlabError(pub String);

impl std::fmt::Display for GlabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GlabError {}

impl Glab {
    pub fn new(host: &str, repo: &str) -> Result<Glab> {
        let Some(repo) = repo_path(Kind::Gitlab, repo) else {
            bail!("`{repo}` isn't a GitLab project path like group/name");
        };
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':'))
        {
            bail!("`{host}` isn't a GitLab host name");
        }
        Ok(Glab {
            host: host.to_string(),
            repo,
        })
    }

    /// The project's path in the API: `projects/group%2Fname/…`.
    fn path(&self, rest: &str) -> String {
        let id = encode(&self.repo);
        if rest.is_empty() {
            format!("projects/{id}")
        } else {
            format!("projects/{id}/{rest}")
        }
    }

    fn mr(&self, number: i64, rest: &str) -> String {
        if rest.is_empty() {
            self.path(&format!("merge_requests/{number}"))
        } else {
            self.path(&format!("merge_requests/{number}/{rest}"))
        }
    }

    /// Runs `glab` with these arguments and returns what it printed.
    pub fn exec(&self, args: &[&str]) -> Result<String> {
        let started = std::time::Instant::now();
        let out = Command::new("glab")
            .args(args)
            .env("NO_PROMPT", "1")
            .env("GLAB_CHECK_UPDATE", "false")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .context("can't run glab; is the GitLab CLI installed?")?;
        crate::runlog::command("glab", args, started, &out);
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(GlabError(if err.is_empty() {
                format!("glab {} failed", args.first().unwrap_or(&""))
            } else {
                err
            })
            .into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `glab api` on this host; the raw answer.
    fn api_text(&self, args: &[&str]) -> Result<String> {
        let mut all = vec!["api", "--hostname", self.host.as_str()];
        all.extend_from_slice(args);
        self.exec(&all)
    }

    /// `glab api` on this host; the answer as JSON.
    fn api(&self, args: &[&str]) -> Result<Value> {
        let text = self.api_text(args)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).context("glab's answer wasn't JSON")
    }

    /// Every page of a list (at most 1,000 entries).
    fn list(&self, path: &str) -> Result<Vec<Value>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=10 {
            let v = self.api(&[&format!("{path}{sep}per_page=100&page={page}")])?;
            let Value::Array(items) = v else {
                bail!("GitLab's answer for {path} wasn't a list");
            };
            let n = items.len();
            all.extend(items);
            if n < 100 {
                break;
            }
        }
        Ok(all)
    }

    /// A user's numeric id, by username; `None` when there's no such user.
    fn find_user(&self, username: &str) -> Result<Option<i64>> {
        plain_name("GitLab username", username)?;
        let found = self.api(&[&format!("users?username={username}")])?;
        Ok(found
            .as_array()
            .and_then(|a| a.first())
            .and_then(|u| u["id"].as_i64()))
    }

    fn user_id(&self, username: &str) -> Result<i64> {
        self.find_user(username)?
            .with_context(|| format!("GitLab has no user {username}"))
    }

    /// Adds these people to the ones an MR's `field` (`reviewers`,
    /// `assignees`) has: GitLab takes the whole list, by id, as `param`.
    fn add_people(&self, number: i64, field: &str, param: &str, people: &[String]) -> Result<Pr> {
        let v = self.api(&[&self.mr(number, "")])?;
        let mut ids: Vec<i64> = v[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["id"].as_i64())
            .collect();
        for p in people {
            let id = self.user_id(p)?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let query = ids
            .iter()
            .map(|id| format!("{param}[]={id}"))
            .collect::<Vec<_>>()
            .join("&");
        self.put(number, &query, &[])
    }

    fn put(&self, number: i64, query: &str, fields: &[String]) -> Result<Pr> {
        let mut path = self.mr(number, "");
        if !query.is_empty() {
            path = format!("{path}?{query}");
        }
        let mut args: Vec<&str> = vec!["-X", "PUT", &path];
        for f in fields {
            args.push("-f");
            args.push(f);
        }
        parse_mr(self.api(&args)?)
    }
}

impl Forge for Glab {
    fn kind(&self) -> Kind {
        Kind::Gitlab
    }

    fn visibility(&self) -> Result<super::Visibility> {
        let v = self.api(&[&self.path("")])?;
        v["visibility"]
            .as_str()
            .and_then(super::Visibility::parse)
            .context("GitLab didn't say who can read the project")
    }

    fn login(&self) -> Result<String> {
        let v = self.api(&["user"])?;
        v["username"]
            .as_str()
            .map(str::to_string)
            .context("GitLab didn't say who glab is signed in as")
    }

    fn is_collaborator(&self, user: &str) -> bool {
        let Ok(id) = self.user_id(user) else {
            return false;
        };
        self.api(&[&self.path(&format!("members/all/{id}"))])
            .ok()
            .and_then(|m| m["access_level"].as_i64())
            .is_some_and(|level| level >= DEVELOPER)
    }

    fn pr(&self, number: i64) -> Result<Pr> {
        parse_mr(self.api(&[&self.mr(number, "")])?)
    }

    fn find_pr(&self, branch: &str) -> Result<Option<Pr>> {
        let list = self.api(&[&self.path(&format!(
            "merge_requests?state=all&per_page=100&source_branch={}",
            encode(branch)
        ))])?;
        let Value::Array(list) = list else {
            bail!("GitLab's list of merge requests wasn't a list");
        };
        let mut found = Vec::new();
        for v in list {
            // An MR from a fork has the same branch name but isn't ours.
            if v["source_project_id"] != v["target_project_id"] {
                continue;
            }
            found.push(parse_mr(v)?);
        }
        Ok(found
            .into_iter()
            .filter(|p| p.head_ref == branch)
            .max_by_key(|p| p.number))
    }

    fn create_pr(&self, new: &NewPr) -> Result<Opened> {
        let title = if new.draft {
            format!("Draft: {}", new.title)
        } else {
            new.title.to_string()
        };
        let mut fields = vec![
            format!("source_branch={}", new.head),
            format!("target_branch={}", new.base),
            format!("title={title}"),
            format!("description={}", new.body),
        ];
        if !new.labels.is_empty() {
            fields.push(format!("labels={}", new.labels.join(",")));
        }
        let path = self.path("merge_requests");
        let mut args: Vec<&str> = vec!["-X", "POST", &path];
        for f in &fields {
            args.push("-f");
            args.push(f);
        }
        let pr = parse_mr(self.api(&args)?)?;
        let is_draft = pr.draft;
        Ok(Opened::Pr(Box::new(pr), is_draft))
    }

    /// By its exact title, upper and lower case included, as GitLab tells
    /// labels apart; the groups' labels count too. A title that is a number
    /// can answer another label's id, so the name is compared.
    fn find_label(&self, name: &str) -> Result<Option<String>> {
        match self.api(&[&self.path(&format!("labels/{}", encode(name)))]) {
            Ok(v) => Ok((v["name"] == name).then(|| name.to_string())),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `create_pr` set them already. Asking again wouldn't add one GitLab
    /// left off, and of two labels like `type::a` and `type::b`, which can't
    /// be on one MR, it would only swap them.
    fn label_new_pr(&self, pr: &Pr, _labels: &[String]) -> Result<Vec<String>> {
        Ok(pr.labels.clone())
    }

    /// Members only, their groups' included: anybody else is most likely a
    /// typo, and would hear of the MR where the project is public.
    fn find_assignee(&self, name: &str) -> Result<Option<String>> {
        let Some(id) = self.find_user(name)? else {
            return Ok(None);
        };
        match self.api(&[&self.path(&format!("members/all/{id}"))]) {
            Ok(_) => Ok(Some(name.to_string())),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A quick action in the description may have assigned somebody
    /// already; they stay.
    fn assign_new_pr(&self, pr: &Pr, people: &[String]) -> Result<Vec<String>> {
        let pr = self.add_people(pr.number, "assignees", "assignee_ids", people)?;
        Ok(pr.assignees)
    }

    fn set_base(&self, number: i64, base: &str) -> Result<Pr> {
        self.put(number, "", &[format!("target_branch={base}")])
    }

    fn reopen(&self, number: i64) -> Result<Pr> {
        self.put(number, "", &["state_event=reopen".to_string()])
    }

    /// GitLab marks a draft by its title, so this takes the `Draft:` off.
    fn ready(&self, number: i64) -> Result<()> {
        let v = self.api(&[&self.mr(number, "")])?;
        let title = v["title"].as_str().unwrap_or_default();
        let ready = undraft(title);
        if ready != title {
            self.put(number, "", &[format!("title={ready}")])?;
        }
        Ok(())
    }

    /// Adds these people to the MR's reviewers, keeping the ones it has.
    fn request_reviewers(&self, number: i64, people: &[String]) -> Result<()> {
        if let Some(group) = people.iter().find(|p| p.contains('/')) {
            bail!(
                "GitLab can't ask a group ({group}) to review a merge request; name its people instead"
            );
        }
        self.add_people(number, "reviewers", "reviewer_ids", people)?;
        Ok(())
    }

    fn comments(&self, number: i64) -> Result<Vec<Comment>> {
        let url = self.pr(number)?.url;
        let discussions = self.list(&self.mr(number, "discussions"))?;
        Ok(comments_of(&discussions, &url))
    }

    fn comment(&self, number: i64, body: &str) -> Result<String> {
        let url = self.pr(number)?.url;
        let field = format!("body={body}");
        let v = self.api(&["-X", "POST", &self.mr(number, "notes"), "-f", &field])?;
        Ok(note_url(&url, &v["id"]))
    }

    fn reply_inline(&self, number: i64, comment_id: &str, body: &str) -> Result<String> {
        let Some((_, discussion)) = comment_id
            .strip_prefix('i')
            .and_then(|rest| rest.split_once('.'))
            .filter(|(note, d)| {
                note.chars().all(|c| c.is_ascii_digit())
                    && !d.is_empty()
                    && d.chars().all(|c| c.is_ascii_alphanumeric())
            })
        else {
            bail!("`{comment_id}` isn't a GitLab inline comment");
        };
        let url = self.pr(number)?.url;
        let field = format!("body={body}");
        let v = self.api(&[
            "-X",
            "POST",
            &self.mr(number, &format!("discussions/{discussion}/notes")),
            "-f",
            &field,
        ])?;
        Ok(note_url(&url, &v["id"]))
    }

    fn checks(&self, sha: &str) -> Result<Vec<Check>> {
        if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("`{sha}` isn't a commit");
        }
        let statuses = self.list(&self.path(&format!("repository/commits/{sha}/statuses")))?;
        Ok(latest_statuses(statuses).iter().map(check_of).collect())
    }

    fn is_job(&self, check: &Check) -> bool {
        check.url.contains("/-/jobs/") && check.id.chars().all(|c| c.is_ascii_digit())
    }

    fn job_log(&self, check: &Check) -> Result<String> {
        let log = self.api_text(&[&self.path(&format!("jobs/{}/trace", check.id))])?;
        Ok(log_tail(&log))
    }
}

/// An MR as a [`Pr`].
pub fn parse_mr(v: Value) -> Result<Pr> {
    let Some(number) = v["iid"].as_i64() else {
        bail!("GitLab's answer about the merge request wasn't what EO Mini expected");
    };
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let state = text("state");
    let merged = state == "merged";
    let conflict = v["has_conflicts"].as_bool() == Some(true)
        || v["detailed_merge_status"] == "conflict"
        || v["merge_status"] == "cannot_be_merged";
    Ok(Pr {
        number,
        url: text("web_url"),
        state: if state == "opened" {
            "open".into()
        } else {
            "closed".into()
        },
        draft: v["draft"].as_bool().unwrap_or(false)
            || v["work_in_progress"].as_bool().unwrap_or(false),
        merged,
        head_sha: text("sha"),
        head_ref: text("source_branch"),
        base_ref: text("target_branch"),
        body: text("description"),
        labels: v["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect(),
        assignees: v["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| u["username"].as_str().map(str::to_string))
            .collect(),
        mergeable_state: (!merged).then(|| if conflict { "dirty" } else { "clean" }.to_string()),
    })
}

/// The MR's discussions as comments, reviews and inline comments.
pub fn comments_of(discussions: &[Value], mr_url: &str) -> Vec<Comment> {
    let mut out = Vec::new();
    for d in discussions {
        let did = d["id"].as_str().unwrap_or_default();
        // A note in the conversation can have replies too.
        let thread = (!did.is_empty()).then(|| did.to_string());
        for n in d["notes"].as_array().into_iter().flatten() {
            let id = &n["id"];
            let author = n["author"]["username"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let body = n["body"].as_str().unwrap_or_default().to_string();
            let url = note_url(mr_url, id);
            if n["system"].as_bool() == Some(true) {
                let said = body.trim().to_ascii_lowercase();
                let state = if said.starts_with("approved this merge request") {
                    "APPROVED"
                } else if said.starts_with("requested changes") {
                    "CHANGES_REQUESTED"
                } else {
                    continue;
                };
                out.push(Comment {
                    id: format!("r{id}"),
                    kind: "review",
                    author,
                    body: String::new(),
                    review_state: Some(state.into()),
                    path: None,
                    line: None,
                    thread: None,
                    url,
                });
                continue;
            }
            let pos = &n["position"];
            if n["type"] == "DiffNote" || pos.is_object() {
                let path = pos["new_path"]
                    .as_str()
                    .or(pos["old_path"].as_str())
                    .map(str::to_string);
                out.push(Comment {
                    id: format!("i{id}.{did}"),
                    kind: "review_comment",
                    author,
                    body,
                    review_state: None,
                    path,
                    line: pos["new_line"].as_i64().or(pos["old_line"].as_i64()),
                    thread: thread.clone(),
                    url,
                });
                continue;
            }
            out.push(Comment {
                id: format!("c{id}"),
                kind: "comment",
                author,
                body,
                review_state: None,
                path: None,
                line: None,
                thread: thread.clone(),
                url,
            });
        }
    }
    out
}

fn note_url(mr_url: &str, id: &Value) -> String {
    format!("{mr_url}#note_{id}")
}

/// Keeps the newest status of each name, as a re-run replaces a job.
fn latest_statuses(statuses: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for s in statuses {
        let id = |v: &Value| v["id"].as_i64().unwrap_or(0);
        match out.iter_mut().find(|o| o["name"] == s["name"]) {
            Some(o) if id(&s) > id(o) => *o = s,
            Some(_) => {}
            None => out.push(s),
        }
    }
    out
}

/// A commit status (a pipeline job, or a status another CI set) as a
/// [`Check`].
pub fn check_of(s: &Value) -> Check {
    let status = s["status"].as_str().unwrap_or_default();
    let (status, conclusion) = match status {
        "success" => ("completed", Some("success")),
        "failed" if s["allow_failure"].as_bool() == Some(true) => ("completed", Some("neutral")),
        "failed" => ("completed", Some("failure")),
        "canceled" => ("completed", Some("cancelled")),
        "skipped" | "manual" => ("completed", Some("skipped")),
        other => (other, None),
    };
    let text = |k: &str| s[k].as_str().unwrap_or_default().to_string();
    Check {
        id: s["id"].to_string(),
        name: text("name"),
        status: status.to_string(),
        conclusion: conclusion.map(str::to_string),
        title: s["description"].as_str().map(str::to_string),
        summary: text("description"),
        text: String::new(),
        url: text("target_url"),
    }
}

/// A title without GitLab's draft marks: `Draft:`, `[Draft]`, `(Draft)`.
pub fn undraft(title: &str) -> String {
    let mut t = title.trim_start();
    loop {
        let lower = t.to_ascii_lowercase();
        let cut = ["draft:", "[draft]", "(draft)", "draft -"]
            .iter()
            .find(|p| lower.starts_with(*p))
            .map(|p| p.len());
        match cut {
            Some(n) => t = t[n..].trim_start(),
            None => return t.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_merge_request_reads_as_a_pr() {
        let pr = parse_mr(json!({
            "iid": 7, "web_url": "https://gitlab.com/a/b/-/merge_requests/7",
            "state": "opened", "draft": true, "sha": "abc", "source_branch": "EOM-1",
            "target_branch": "main", "has_conflicts": true,
        }))
        .unwrap();
        assert_eq!(pr.number, 7);
        assert_eq!(pr.state, "open");
        assert!(pr.draft);
        assert_eq!(pr.mergeable_state.as_deref(), Some("dirty"));
        let pr = parse_mr(json!({ "iid": 7, "state": "merged", "sha": "abc" })).unwrap();
        assert!(pr.merged);
        assert_eq!(pr.state, "closed");
        assert_eq!(pr.mergeable_state, None);
        assert!(parse_mr(json!({ "message": "404 Not found" })).is_err());
    }

    #[test]
    fn notes_read_as_comments_reviews_and_inline_comments() {
        let d = vec![
            json!({ "id": "aa11", "notes": [
                { "id": 1, "body": "Looks fine", "author": { "username": "ann" }, "system": false, "type": null },
            ]}),
            json!({ "id": "bb22", "notes": [
                { "id": 2, "body": "approved this merge request", "author": { "username": "bo" }, "system": true },
                { "id": 3, "body": "added 1 commit", "author": { "username": "bo" }, "system": true },
            ]}),
            json!({ "id": "cc33", "notes": [
                { "id": 4, "body": "Rename this", "author": { "username": "bo" }, "system": false, "type": "DiffNote",
                  "position": { "new_path": "src/a.rs", "new_line": 12 } },
            ]}),
            json!({ "id": "dd44", "notes": [
                { "id": 5, "body": "requested changes", "author": { "username": "bo" }, "system": true },
            ]}),
        ];
        let c = comments_of(&d, "https://gitlab.com/a/b/-/merge_requests/7");
        let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c1", "r2", "i4.cc33", "r5"]);
        assert_eq!(c[1].review_state.as_deref(), Some("APPROVED"));
        assert_eq!(c[1].body, "");
        assert_eq!(c[2].kind, "review_comment");
        assert_eq!(
            (c[2].path.as_deref(), c[2].line),
            (Some("src/a.rs"), Some(12))
        );
        assert_eq!(c[3].review_state.as_deref(), Some("CHANGES_REQUESTED"));
        assert_eq!(c[0].url, "https://gitlab.com/a/b/-/merge_requests/7#note_1");
    }

    #[test]
    fn every_note_names_its_discussion() {
        let note = |id: i64, kind: Value| json!({ "id": id, "body": "x", "author": { "username": "ann" }, "system": false, "type": kind });
        let d = vec![
            json!({ "id": "aa11", "notes": [
                note(1, json!("DiffNote")), note(2, json!("DiffNote")),
            ]}),
            json!({ "id": "bb22", "notes": [
                note(3, json!("DiscussionNote")), note(4, json!("DiscussionNote")),
            ]}),
            json!({ "id": "cc33", "notes": [note(5, Value::Null)] }),
        ];
        let threads: Vec<Option<String>> =
            comments_of(&d, "https://gitlab.com/a/b/-/merge_requests/7")
                .into_iter()
                .map(|c| c.thread)
                .collect();
        let threads: Vec<&str> = threads.iter().map(|t| t.as_deref().unwrap()).collect();
        assert_eq!(threads, ["aa11", "aa11", "bb22", "bb22", "cc33"]);
    }

    #[test]
    fn statuses_read_as_checks() {
        let c = check_of(
            &json!({ "id": 9, "name": "test", "status": "failed", "allow_failure": false,
                                  "target_url": "https://gitlab.com/a/b/-/jobs/9" }),
        );
        assert!(c.failing());
        let c = check_of(
            &json!({ "id": 9, "name": "test", "status": "failed", "allow_failure": true }),
        );
        assert!(c.completed() && !c.failing());
        let c = check_of(&json!({ "id": 9, "name": "deploy", "status": "manual" }));
        assert_eq!(c.conclusion.as_deref(), Some("skipped"));
        let c = check_of(&json!({ "id": 9, "name": "test", "status": "running" }));
        assert!(!c.completed());
        let latest = latest_statuses(vec![
            json!({ "id": 1, "name": "test", "status": "failed" }),
            json!({ "id": 3, "name": "test", "status": "success" }),
            json!({ "id": 2, "name": "lint", "status": "success" }),
        ]);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0]["id"], 3);
    }

    #[test]
    fn drafts_lose_their_mark() {
        assert_eq!(undraft("Draft: Fix it"), "Fix it");
        assert_eq!(undraft("[Draft] (draft) Fix it"), "Fix it");
        assert_eq!(undraft("Drafting rules"), "Drafting rules");
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(encode("group/sub/app"), "group%2Fsub%2Fapp");
        assert_eq!(encode("feat/a+b"), "feat%2Fa%2Bb");
        let g = Glab::new("gitlab.example.com", "team/app").unwrap();
        assert_eq!(
            g.mr(3, "notes"),
            "projects/team%2Fapp/merge_requests/3/notes"
        );
        assert!(Glab::new("gitlab.com", "app").is_err());
        assert!(Glab::new("gitlab.com/x", "a/b").is_err());
    }
}
