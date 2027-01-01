//! Forges: where pull requests live (GitHub, GitLab), as the shipped scripts
//! see them.
//!
//! The scripts call only the [`Forge`] trait and the types here, so a
//! repository on any forge runs the same pipelines. Each forge is one file
//! beside this one that implements the trait through that forge's own CLI
//! (`gh` for GitHub, `glab` for GitLab), and EO Mini picks one per
//! repository: from `forge` in `eom/project.yaml`, from `github_repo`, or
//! from `origin`'s URL.
//!
//! Adding a forge: a [`Kind`] variant with its name, CLI and default host, a
//! file implementing [`Forge`], its line in [`open`] and, if its hosts can be
//! recognised by name, in [`Kind::from_host`]. Nothing in the scripts or the
//! engine changes.
//!
//! Every value from EO Mini (a branch name, a title, a body) goes to the CLI
//! as its own argument, never through a shell.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub mod github;
pub mod gitlab;

pub use github::Gh;
pub use gitlab::Glab;

/// The forges EO Mini knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Github,
    Gitlab,
}

impl Kind {
    pub const ALL: &'static [Kind] = &[Kind::Github, Kind::Gitlab];

    /// How people write it: `GitHub`.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Github => "GitHub",
            Kind::Gitlab => "GitLab",
        }
    }

    /// The CLI EO Mini drives, which the person signs in to.
    pub fn cli(self) -> &'static str {
        match self {
            Kind::Github => "gh",
            Kind::Gitlab => "glab",
        }
    }

    /// The host when none is given.
    pub fn default_host(self) -> &'static str {
        match self {
            Kind::Github => "github.com",
            Kind::Gitlab => "gitlab.com",
        }
    }

    /// What a pull request is called there: GitLab says merge request.
    pub fn pr_word(self) -> &'static str {
        match self {
            Kind::Github => "pull request",
            Kind::Gitlab => "merge request",
        }
    }

    /// The forge a host name says, when it says one: `github.com`,
    /// `gitlab.com`, and any host with `gitlab` in its name (a company's own
    /// GitLab). Anything else needs `forge` in `eom/project.yaml`.
    pub fn from_host(host: &str) -> Option<Kind> {
        let h = host.to_ascii_lowercase();
        if h == "github.com" || h == "www.github.com" {
            Some(Kind::Github)
        } else if h == "gitlab.com" || h.split(['.', '-']).any(|part| part == "gitlab") {
            Some(Kind::Gitlab)
        } else {
            None
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Github => "github",
            Kind::Gitlab => "gitlab",
        })
    }
}

/// `forge` in `eom/project.yaml`: which forge the repository's pull
/// requests go to. Each part left out comes from `origin`'s URL.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ForgeConfig {
    /// `github` or `gitlab`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// The forge's host, for a company's own GitLab or GitHub Enterprise:
    /// `gitlab.example.com`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The repository's path there: `owner/name`, or on GitLab
    /// `group/subgroup/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// The repository on its forge: what a script needs to reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub kind: Kind,
    pub host: String,
    /// `owner/name`, or on GitLab a path with groups: `group/sub/name`.
    pub repo: String,
}

impl Remote {
    /// The forge, host and path a git remote URL names, when its host says
    /// which forge it is (`Kind::from_host`).
    pub fn from_url(url: &str) -> Option<Remote> {
        let (host, path) = split_url(url)?;
        let kind = Kind::from_host(&host)?;
        let repo = repo_path(kind, &path)?;
        Some(Remote {
            kind,
            host: if kind == Kind::Github {
                kind.default_host().to_string()
            } else {
                host
            },
            repo,
        })
    }

    /// The repository's forge from its settings and `origin`: `forge` wins,
    /// then `github_repo`, then what `origin`'s URL says. `None` when none
    /// of them names one.
    pub fn resolve(
        forge: Option<&ForgeConfig>,
        github_repo: Option<&str>,
        origin_url: Option<&str>,
    ) -> Option<Remote> {
        let from_origin = origin_url.and_then(split_url);
        if let Some(f) = forge {
            let kind = f
                .kind
                .or_else(|| {
                    f.host
                        .as_deref()
                        .or(from_origin.as_ref().map(|(h, _)| h.as_str()))
                        .and_then(Kind::from_host)
                })
                .or_else(|| github_repo.map(|_| Kind::Github))?;
            let host = f
                .host
                .clone()
                .or_else(|| from_origin.as_ref().map(|(h, _)| h.clone()))
                .unwrap_or_else(|| kind.default_host().to_string());
            let repo = match &f.repo {
                Some(r) => repo_path(kind, r)?,
                None => github_repo
                    .map(str::to_string)
                    .or_else(|| from_origin.as_ref().and_then(|(_, p)| repo_path(kind, p)))?,
            };
            return Some(Remote { kind, host, repo });
        }
        if let Some(r) = github_repo {
            return Some(Remote {
                kind: Kind::Github,
                host: Kind::Github.default_host().to_string(),
                repo: r.to_string(),
            });
        }
        origin_url.and_then(Remote::from_url)
    }

    /// The repository's forge from its settings and `origin` (see
    /// [`Remote::resolve`]).
    pub fn for_repo(
        config: &crate::project::ProjectConfig,
        repo: &crate::git::Repo,
    ) -> Option<Remote> {
        let origin = repo.config("remote.origin.url");
        Remote::resolve(
            config.forge.as_ref(),
            config.github_repo.as_deref(),
            origin.as_deref(),
        )
    }

    /// `owner/name` on GitHub, for what still reads `github_repo`.
    pub fn github_repo(&self) -> Option<String> {
        (self.kind == Kind::Github).then(|| self.repo.clone())
    }

    /// Opens the forge's client.
    pub fn open(&self) -> Result<Box<dyn Forge>> {
        open(self)
    }

    /// How a person reads it: `GitLab gitlab.example.com/team/app`.
    pub fn describe(&self) -> String {
        if self.host == self.kind.default_host() {
            format!("{} {}", self.kind.label(), self.repo)
        } else {
            format!("{} {}/{}", self.kind.label(), self.host, self.repo)
        }
    }
}

/// The client for a repository on its forge.
pub fn open(remote: &Remote) -> Result<Box<dyn Forge>> {
    Ok(match remote.kind {
        Kind::Github => Box::new(Gh::on_host(&remote.host, &remote.repo)?),
        Kind::Gitlab => Box::new(Glab::new(&remote.host, &remote.repo)?),
    })
}

/// The host and path of a git remote URL: `https://host/a/b.git`,
/// `git@host:a/b.git`, `ssh://git@host:22/a/b`. `None` for a local path.
pub fn split_url(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme, "https" | "http" | "ssh" | "git" | "git+ssh") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        let host = host.split(':').next()?;
        (host.to_string(), path.to_string())
    } else {
        // scp-like: `user@host:path`. A Windows path (`C:\...`) or a plain
        // path has no `@` before its colon.
        let (before, path) = url.split_once(':')?;
        let (_, host) = before.split_once('@')?;
        (host.to_string(), path.trim_start_matches('/').to_string())
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
    {
        return None;
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).to_string();
    Some((host, path))
}

/// The repository part of a path, checked for its forge: `owner/name` on
/// GitHub, one or more groups and a name on GitLab.
pub fn repo_path(kind: Kind, path: &str) -> Option<String> {
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<&str> = path.split('/').collect();
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let count_ok = match kind {
        Kind::Github => parts.len() == 2,
        Kind::Gitlab => parts.len() >= 2,
    };
    (count_ok && parts.iter().all(|p| ok(p))).then(|| parts.join("/"))
}

/// Who can read a repository, from the fewest people to the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Visibility {
    /// Those who were given access.
    Private,
    /// Everyone signed in to the company's GitHub or GitLab.
    Internal,
    Public,
}

impl Visibility {
    /// From the forge's own word. `None` for one EO Mini doesn't know.
    fn parse(word: &str) -> Option<Visibility> {
        match word {
            "private" => Some(Visibility::Private),
            "internal" => Some(Visibility::Internal),
            "public" => Some(Visibility::Public),
            _ => None,
        }
    }
}

/// A pull request (a merge request on GitLab), as EO Mini needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    /// Its number in the repository (GitLab's `iid`).
    pub number: i64,
    pub url: String,
    /// `open` or `closed` (a merged one is `closed` with `merged`).
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    /// The commit at the head of the PR's branch, as the forge last saw it.
    /// A merge counts as the item's when this is the commit EO Mini pushed,
    /// which holds for squash and rebase merges too.
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    /// The forge's word on merging it: `dirty` means a conflict with the
    /// base. Forges work it out lazily, so it can be missing or `unknown`.
    pub mergeable_state: Option<String>,
    /// Its description, with EO Mini's hidden marker on one it opened.
    pub body: String,
    /// The labels on it, by name.
    pub labels: Vec<String>,
    /// The people assigned to it, by username.
    pub assignees: Vec<String>,
}

/// A pull request to open.
pub struct NewPr<'a> {
    pub head: &'a str,
    pub base: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
    /// The description of the regular PR to open when the repository
    /// doesn't allow drafts; without it, nothing is opened then.
    pub regular_body: Option<&'a str>,
    /// Labels the repository has (`find_label`).
    pub labels: &'a [String],
}

/// What `create_pr` did: opened a PR (a draft when the flag says so), or
/// nothing, because the repository doesn't allow drafts and a regular PR
/// wasn't allowed.
pub enum Opened {
    Pr(Box<Pr>, bool),
    DraftsUnsupported,
}

/// One comment, review or inline comment on a PR, the same on every forge.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    /// Stable across looks, and what a reply names: `c…` for the
    /// conversation, `r…` for a review, `i…` for an inline comment.
    pub id: String,
    /// `comment`, `review` or `review_comment`.
    pub kind: &'static str,
    pub author: String,
    pub body: String,
    /// For a review: `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`.
    pub review_state: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// The thread it's in, the same for every message there. `None` where
    /// the forge has none: a review, or GitHub's conversation.
    pub thread: Option<String>,
    pub url: String,
}

/// One check on a commit: a check run or commit status on GitHub, a job or
/// commit status on GitLab.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    /// Stable for this run of the check; a re-run gets a new one.
    pub id: String,
    pub name: String,
    /// `completed` once it has finished, anything else while it hasn't.
    pub status: String,
    /// When completed: `success`, `failure`, `neutral`, `cancelled`,
    /// `skipped`, `timed_out`, `action_required`.
    pub conclusion: Option<String>,
    pub title: Option<String>,
    pub summary: String,
    /// The text its CI wrote on it, if any; a job's log is apart
    /// (`Forge::job_log`). Untrusted: reported only when the check fails.
    pub text: String,
    pub url: String,
}

impl Check {
    pub fn completed(&self) -> bool {
        self.status == "completed"
    }

    pub fn failing(&self) -> bool {
        self.completed() && self.conclusion.as_deref().is_some_and(is_failure)
    }
}

/// Whether a finished check's conclusion is a failure.
pub fn is_failure(conclusion: &str) -> bool {
    FAILING.contains(&conclusion)
}

/// A forge, as the shipped scripts use it. Every method is one thing a
/// script does to a PR; a forge that can't do one says why in its error.
pub trait Forge {
    fn kind(&self) -> Kind;

    /// Who can read the repository.
    fn visibility(&self) -> Result<Visibility>;

    /// Whether anyone can read the repository.
    fn is_public(&self) -> Result<bool> {
        Ok(self.visibility()? == Visibility::Public)
    }

    /// The account the CLI is signed in as.
    fn login(&self) -> Result<String>;

    /// Whether `user` can push to the repository.
    fn is_collaborator(&self, user: &str) -> bool;

    fn pr(&self, number: i64) -> Result<Pr>;

    /// The newest PR whose head is this branch of this repository, open or
    /// not. A branch EO Mini pushed never gets a second PR.
    fn find_pr(&self, branch: &str) -> Result<Option<Pr>>;

    /// Opens a PR; as a draft when `draft`. When the repository doesn't
    /// allow drafts it opens a regular PR with `regular_body` if that is
    /// given, and otherwise opens nothing and says so. The labels go on with
    /// it where the forge can do that; `label_new_pr` puts them on elsewhere.
    fn create_pr(&self, new: &NewPr) -> Result<Opened>;

    /// The repository's label of this name, as the repository writes it;
    /// `None` when it has none.
    fn find_label(&self, name: &str) -> Result<Option<String>>;

    /// Puts labels the repository has on a PR `create_pr` opened, where
    /// `create_pr` couldn't; answers the labels on the PR.
    fn label_new_pr(&self, pr: &Pr, labels: &[String]) -> Result<Vec<String>>;

    /// The username of somebody who can be assigned a PR here; `None` when
    /// there is no such account or it has no access.
    fn find_assignee(&self, name: &str) -> Result<Option<String>>;

    /// Assigns a PR `create_pr` opened to these people besides whom it has;
    /// answers everyone assigned to it.
    fn assign_new_pr(&self, pr: &Pr, people: &[String]) -> Result<Vec<String>>;

    /// Moves an open PR to another base branch.
    fn set_base(&self, number: i64, base: &str) -> Result<Pr>;

    /// Reopens a closed PR.
    fn reopen(&self, number: i64) -> Result<Pr>;

    /// Marks a draft PR ready for review.
    fn ready(&self, number: i64) -> Result<()>;

    /// Asks these people (and on GitHub teams, `org/team`) to review it.
    /// Asking again is harmless.
    fn request_reviewers(&self, number: i64, people: &[String]) -> Result<()>;

    /// Every comment, review and inline comment on the PR, oldest first;
    /// a review still being written isn't among them.
    fn comments(&self, number: i64) -> Result<Vec<Comment>>;

    /// Posts a comment on the PR's conversation; answers its address.
    fn comment(&self, number: i64, body: &str) -> Result<String>;

    /// Replies in the thread of an inline comment, by the id `comments`
    /// gave it (`i…`); answers the reply's address.
    fn reply_inline(&self, number: i64, comment_id: &str, body: &str) -> Result<String>;

    /// The checks on a commit: the latest run of each, so a check that
    /// failed and then passed on a re-run counts as passing. A forge that
    /// keeps them in more than one place answers all of them, or an error
    /// when it can't read one: never a part that looks complete.
    fn checks(&self, sha: &str) -> Result<Vec<Check>>;

    /// Whether the check is a job of the forge's own CI (GitHub Actions,
    /// GitLab CI), whose log `job_log` can read.
    fn is_job(&self, check: &Check) -> bool;

    /// The end of a failed job's log, where its error is. Untrusted. It's
    /// downloaded on every call, so ask only for a check being reported. An
    /// error when the forge no longer has the log or doesn't give it to this
    /// account.
    fn job_log(&self, check: &Check) -> Result<String>;
}

/// The settings that name no forge, as a sentence for an error.
pub fn unknown_forge_message() -> String {
    "origin isn't on a forge EO Mini recognises (GitHub or GitLab); set `forge` in eom/project.yaml (kind: github or gitlab, and host for a company's own server), or github_repo: owner/name".to_string()
}

/// The hidden marker on what EO Mini posts (plan §7). HTML comments hide
/// it on GitHub and GitLab alike.
pub fn marker(project_id: &str, key: &str, marker_id: &str) -> String {
    format!("<!-- eom:{project_id}:{key}:{marker_id} -->")
}

/// Check conclusions that count as failing.
pub const FAILING: &[&str] = &["failure", "timed_out", "action_required", "startup_failure"];

/// The CI on a commit in short, for an entry: `passing`, `failing`,
/// `pending` or `none`, the counts, and each check's name, status and
/// conclusion (no output: that is untrusted text, reported only on failure).
pub fn ci_summary(checks: &[Check], ignored: &[String]) -> Value {
    let skip = |c: &Check| ignored.contains(&c.name);
    let counted: Vec<&Check> = checks.iter().filter(|c| !skip(c)).collect();
    let failing = counted.iter().filter(|c| c.failing()).count();
    let pending = counted.iter().filter(|c| !c.completed()).count();
    let state = if counted.is_empty() {
        "none"
    } else if failing > 0 {
        "failing"
    } else if pending > 0 {
        "pending"
    } else {
        "passing"
    };
    let mut out = json!({
        "state": state,
        "total": checks.len(),
        "failing": failing,
        "pending": pending,
        "checks": checks
            .iter()
            .map(|c| {
                let mut v = json!({
                    "name": c.name,
                    "status": c.status,
                    "conclusion": c.conclusion,
                });
                if skip(c) {
                    v["ignored"] = json!(true);
                }
                v
            })
            .collect::<Vec<_>>(),
    });
    if counted.len() < checks.len() {
        out["ignored"] = json!(checks.len() - counted.len());
    }
    out
}

/// Fails when the forge can't do something EO Mini asked of it.
pub fn unsupported(kind: Kind, what: &str) -> anyhow::Error {
    anyhow::anyhow!("{} can't {what}", kind.label())
}

/// The most of a failed job's log passed on, from its end.
const LOG_TAIL: usize = 3500;

/// The end of a job's log, which is where its error is.
fn log_tail(log: &str) -> String {
    tail(log, LOG_TAIL)
}

/// The last `limit` bytes of a log, cut at a line.
fn tail(log: &str, limit: usize) -> String {
    if log.len() <= limit {
        return log.to_string();
    }
    let mut start = log.len() - limit;
    while !log.is_char_boundary(start) {
        start += 1;
    }
    let rest = &log[start..];
    let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or(rest);
    format!(
        "[… {} earlier bytes of the log cut]\n{rest}",
        log.len() - rest.len()
    )
}

/// Whether a CLI's error is the forge saying there's no such thing.
fn not_found(e: &anyhow::Error) -> bool {
    let e = e.to_string();
    e.contains("HTTP 404") || e.contains("404 Not") || e.contains("404 Label Not Found")
}

/// Percent-encodes everything but unreserved characters, for a path or a
/// query value.
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Checks a name EO Mini puts in a path it builds (a login, a branch).
pub fn plain_name(what: &str, s: &str) -> Result<()> {
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("`{s}` isn't a {what} EO Mini can look up");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, status: &str, conclusion: Option<&str>) -> Check {
        Check {
            id: name.into(),
            name: name.into(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            title: None,
            summary: String::new(),
            text: String::new(),
            url: String::new(),
        }
    }

    #[test]
    fn the_ci_summary_says_how_the_checks_stand() {
        assert_eq!(ci_summary(&[], &[])["state"], "none");
        let checks = vec![
            check("test", "completed", Some("success")),
            check("lint", "in_progress", None),
        ];
        let s = ci_summary(&checks, &[]);
        assert_eq!(s["state"], "pending");
        assert_eq!(s["pending"], 1);
        assert_eq!(s["checks"][1]["name"], "lint");
        let checks = vec![
            check("test", "completed", Some("failure")),
            check("lint", "in_progress", None),
        ];
        assert_eq!(ci_summary(&checks, &[])["state"], "failing");
        let checks = vec![check("test", "completed", Some("skipped"))];
        assert_eq!(ci_summary(&checks, &[])["state"], "passing");
    }

    #[test]
    fn the_ci_summary_marks_ignored_checks_and_leaves_them_out_of_the_state() {
        let ignored = vec!["lint".to_string(), "e2e".to_string()];
        let checks = vec![
            check("test", "completed", Some("success")),
            check("lint", "completed", Some("failure")),
            check("e2e", "in_progress", None),
        ];
        let s = ci_summary(&checks, &ignored);
        assert_eq!(s["state"], "passing", "{s}");
        assert_eq!((&s["failing"], &s["pending"]), (&json!(0), &json!(0)));
        assert_eq!((&s["total"], &s["ignored"]), (&json!(3), &json!(2)));
        assert_eq!(s["checks"][0].get("ignored"), None, "{s}");
        assert_eq!(s["checks"][1]["ignored"], true, "{s}");
        assert_eq!(s["checks"][1]["conclusion"], "failure", "{s}");
        // With nothing left that counts, it doesn't claim they pass.
        assert_eq!(ci_summary(&checks[1..], &ignored)["state"], "none");
    }

    #[test]
    fn urls_name_their_forge() {
        let r = Remote::from_url("git@github.com:acme/app.git").unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str()),
            (Kind::Github, "github.com", "acme/app")
        );
        let r = Remote::from_url("https://gitlab.com/acme/tools/app.git").unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str()),
            (Kind::Gitlab, "gitlab.com", "acme/tools/app")
        );
        let r = Remote::from_url("ssh://git@gitlab.example.com:2222/team/app").unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str()),
            (Kind::Gitlab, "gitlab.example.com", "team/app")
        );
        let r = Remote::from_url("git@my-gitlab.corp:team/app.git").unwrap();
        assert_eq!(r.kind, Kind::Gitlab);
        assert_eq!(Remote::from_url("https://git.example.com/team/app"), None);
        assert_eq!(Remote::from_url("/srv/git/app.git"), None);
        assert_eq!(Remote::from_url("C:\\repos\\app.git"), None);
        assert_eq!(Remote::from_url("https://github.com/acme/tools/app"), None);
        assert_eq!(Remote::from_url("https://notgitlabs.com/a/b"), None);
    }

    #[test]
    fn settings_win_over_origin() {
        // `forge` with only a kind takes host and path from origin.
        let f = ForgeConfig {
            kind: Some(Kind::Gitlab),
            ..Default::default()
        };
        let r = Remote::resolve(Some(&f), None, Some("git@git.example.com:team/app.git")).unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str()),
            (Kind::Gitlab, "git.example.com", "team/app")
        );
        // A full `forge` needs no origin.
        let f = ForgeConfig {
            kind: Some(Kind::Gitlab),
            host: Some("gitlab.example.com".into()),
            repo: Some("a/b/c".into()),
        };
        let r = Remote::resolve(Some(&f), None, None).unwrap();
        assert_eq!(r.describe(), "GitLab gitlab.example.com/a/b/c");
        // GitHub Enterprise: a host and a kind.
        let f = ForgeConfig {
            kind: Some(Kind::Github),
            host: Some("github.example.com".into()),
            repo: None,
        };
        let r =
            Remote::resolve(Some(&f), None, Some("https://github.example.com/acme/app")).unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str()),
            (Kind::Github, "github.example.com", "acme/app")
        );
        // `github_repo` alone is GitHub, whatever origin says.
        let r = Remote::resolve(None, Some("acme/app"), Some("/srv/app.git")).unwrap();
        assert_eq!(r.github_repo().as_deref(), Some("acme/app"));
        // Nothing names a forge.
        assert_eq!(
            Remote::resolve(None, None, Some("https://git.example.com/a/b")),
            None
        );
        // A kind on an unknown host without a path in origin.
        let f = ForgeConfig {
            kind: Some(Kind::Gitlab),
            ..Default::default()
        };
        assert_eq!(Remote::resolve(Some(&f), None, Some("/srv/app.git")), None);
    }

    #[test]
    fn repo_paths_fit_their_forge() {
        assert_eq!(repo_path(Kind::Github, "a/b").as_deref(), Some("a/b"));
        assert_eq!(repo_path(Kind::Github, "a/b/c"), None);
        assert_eq!(repo_path(Kind::Gitlab, "a/b/c").as_deref(), Some("a/b/c"));
        assert_eq!(repo_path(Kind::Gitlab, "a"), None);
        assert_eq!(repo_path(Kind::Gitlab, "a/../b"), None);
        assert_eq!(repo_path(Kind::Gitlab, "a/b c"), None);
    }

    #[test]
    fn a_long_log_keeps_its_end() {
        let log = format!("{}\nthe error\n", "x".repeat(5000));
        let t = tail(&log, 100);
        assert!(t.ends_with("the error\n"), "{t}");
        assert!(t.starts_with("[… "));
    }
}
