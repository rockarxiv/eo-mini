//! The branch an item is worked on (plan §3, "Branches").
//!
//! By default a new item's branch is `<prefix>/<KEY>`, and the prefix is
//! `eom`. The person can choose another prefix for every project, for one
//! project or for one repository; the most specific one wins. The choice is
//! theirs, like a Git username, so it's kept in the registry on this
//! computer, never in a repository. `item_create` can also name the branch
//! outright (`branch`), or an outside ticket such as a Jira key (`ticket`),
//! which makes `<prefix>/<ticket>`.
//!
//! `eom branch-prefix` from a terminal and the `branch_prefix_set` tool
//! change the prefix; `project_read` and `item_preview` show which applies.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::engine::{Engine, Item};
use crate::projects::Channel;
use crate::registry::Registry;

/// The prefix when the person chose none.
pub const DEFAULT_PREFIX: &str = "eom";

/// A branch prefix and where it was set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Prefix {
    pub value: String,
    /// `repo`, `project`, `global` or `default`.
    pub from: &'static str,
}

impl Prefix {
    pub fn default_prefix() -> Prefix {
        Prefix {
            value: DEFAULT_PREFIX.to_string(),
            from: "default",
        }
    }
}

/// The prefix for new items in `repo` of `project_id`: the repository's,
/// else the project's, else the one for every project, else `eom`.
pub fn prefix_in(reg: &Registry, project_id: &str, repo: &str) -> Result<Prefix> {
    if !repo.is_empty()
        && let Some(p) = reg.branch_prefix_at(project_id, repo)?
    {
        return Ok(Prefix {
            value: p,
            from: "repo",
        });
    }
    if let Some(p) = reg.branch_prefix_at(project_id, "")? {
        return Ok(Prefix {
            value: p,
            from: "project",
        });
    }
    if let Some(p) = reg.branch_prefix_at("", "")? {
        return Ok(Prefix {
            value: p,
            from: "global",
        });
    }
    Ok(Prefix::default_prefix())
}

/// Like `prefix_in`, but never fails: without a registry (inside a host's
/// command sandbox before the first registration, say) it's `eom`.
pub fn prefix_for(project_id: Option<&str>, repo: &str) -> Result<Prefix> {
    let Some(reg) = Registry::open_read_only()? else {
        return Ok(Prefix::default_prefix());
    };
    match project_id {
        Some(id) => prefix_in(&reg, id, repo),
        None => match reg.branch_prefix_at("", "")? {
            Some(p) => Ok(Prefix {
                value: p,
                from: "global",
            }),
            None => Ok(Prefix::default_prefix()),
        },
    }
}

/// Whether `name` is a branch name git accepts, by the rules of
/// `git check-ref-format --branch`, and one that can't be read as an option.
/// The message says what's wrong, for the person.
pub fn check_name(name: &str) -> Result<()> {
    let bad = |why: &str| -> Result<()> { bail!("`{name}` can't be a branch name: {why}") };
    if name.is_empty() {
        return bad("it's empty");
    }
    if name.len() > 200 {
        return bad("it's longer than 200 characters");
    }
    if name.starts_with('-') {
        return bad("it starts with -");
    }
    if name == "@" || name == "HEAD" {
        return bad("git keeps that name for itself");
    }
    if let Some(c) = name
        .chars()
        .find(|c| c.is_ascii_control() || c.is_whitespace() || "~^:?*[\\".contains(*c))
    {
        return match c {
            c if c.is_whitespace() => bad("it has a space in it"),
            c if c.is_ascii_control() => bad("it has a control character in it"),
            c => bad(&format!("git doesn't allow {c} in branch names")),
        };
    }
    if name.contains("..") {
        return bad("git doesn't allow .. in branch names");
    }
    if name.contains("@{") {
        return bad("git doesn't allow @{ in branch names");
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return bad("it starts or ends with /, or has an empty part between two /");
    }
    if name.ends_with('.') {
        return bad("it ends with .");
    }
    for part in name.split('/') {
        if part.starts_with('.') {
            return bad("a part of it starts with .");
        }
        if part.ends_with(".lock") {
            return bad("a part of it ends with .lock");
        }
    }
    Ok(())
}

/// A prefix as the person typed it, trimmed and without a trailing `/`,
/// checked as the start of a branch name. Empty means none was given.
pub fn clean_prefix(prefix: &str) -> Result<Option<String>> {
    let p = prefix.trim().trim_end_matches('/');
    if p.is_empty() {
        return Ok(None);
    }
    check_name(&format!("{p}/X")).map_err(|_| {
        anyhow!(
            "`{p}` can't start a branch name; use letters, digits, - _ . and /, like your Git username"
        )
    })?;
    Ok(Some(p.to_string()))
}

/// An outside ticket's key as it goes into a branch name, like PROJ-123.
pub fn clean_ticket(ticket: &str) -> Result<String> {
    let t = ticket.trim();
    if t.is_empty() {
        bail!("the ticket is empty; give its key, like PROJ-123, or leave ticket out");
    }
    check_name(t).map_err(|e| anyhow!("the ticket {e:#}"))?;
    Ok(t.to_string())
}

/// The branch a new item gets: the name given, `<prefix>/<ticket>`, or
/// `<prefix>/<key>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wanted {
    Named(String),
    Ticket(String),
    Key,
}

impl Wanted {
    /// From `item_create`'s `branch` and `ticket`; at most one of them.
    pub fn from_params(branch: Option<&str>, ticket: Option<&str>) -> Result<Wanted> {
        let branch = branch.map(str::trim).filter(|b| !b.is_empty());
        let ticket = ticket.map(str::trim).filter(|t| !t.is_empty());
        match (branch, ticket) {
            (Some(_), Some(_)) => bail!(
                "give branch or ticket, not both: branch is the whole name, ticket makes <prefix>/<ticket>"
            ),
            (Some(b), None) => {
                check_name(b)?;
                Ok(Wanted::Named(b.to_string()))
            }
            (None, Some(t)) => Ok(Wanted::Ticket(clean_ticket(t)?)),
            (None, None) => Ok(Wanted::Key),
        }
    }

    /// Whether the person or agent chose the name, rather than EO Mini.
    pub fn chosen(&self) -> bool {
        !matches!(self, Wanted::Key)
    }

    /// The branch name for an item with `key`.
    pub fn name(&self, prefix: &str, key: &str) -> String {
        match self {
            Wanted::Named(b) => b.clone(),
            Wanted::Ticket(t) => format!("{prefix}/{t}"),
            Wanted::Key => format!("{prefix}/{key}"),
        }
    }

    /// The name as `item_preview` shows it, before there's a key.
    pub fn shown(&self, prefix: &str) -> String {
        self.name(prefix, "<KEY>")
    }

    pub fn ticket(&self) -> Option<&str> {
        match self {
            Wanted::Ticket(t) => Some(t),
            _ => None,
        }
    }
}

/// Why `branch` can't be made in the repository at `top`: a branch of that
/// name exists already (only when `exact` is asked for), or a branch's name
/// is a folder of it or the other way round, which git can't hold together.
/// Checks the local branches and origin's as this clone last fetched them.
pub fn clash(top: &Path, branch: &str, exact: bool) -> Option<String> {
    let refs = crate::git::try_run(
        top,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/",
            "refs/remotes/origin/",
        ],
    )
    .unwrap_or_default();
    for r in refs.lines() {
        let (other, where_) = if let Some(b) = r.strip_prefix("refs/heads/") {
            (b, "here")
        } else if let Some(b) = r.strip_prefix("refs/remotes/origin/") {
            if b == "HEAD" {
                continue;
            }
            (b, "on origin")
        } else {
            continue;
        };
        if other == branch {
            if exact {
                return Some(format!(
                    "a branch named {branch} exists already {where_}; choose another name, or delete that branch first"
                ));
            }
            continue;
        }
        if branch.starts_with(&format!("{other}/")) || other.starts_with(&format!("{branch}/")) {
            return Some(format!(
                "git can't have both {branch} and the branch {other} that exists {where_}; choose another name or prefix"
            ));
        }
    }
    None
}

/// The prefixes set for every project, the project and each repository,
/// and which applies where.
pub fn show(project_id: Option<&str>) -> Result<Value> {
    let reg = Registry::open_read_only()?;
    let global = match &reg {
        Some(r) => r.branch_prefix_at("", "")?,
        None => None,
    };
    let mut v = json!({
        "default": DEFAULT_PREFIX,
        "global": global,
        "rule": "New items' branches are <prefix>/<KEY>, or <prefix>/<ticket> with item_create's ticket. A repository's prefix wins over its project's, and a project's over the one for every project; with none set it's eom. Change it with branch_prefix_set (or `eom branch-prefix` in a terminal) on the person's yes.",
    });
    if let (Some(reg), Some(id)) = (&reg, project_id) {
        let p = reg
            .project(id)?
            .ok_or_else(|| anyhow!("there's no project {id}"))?;
        v["project"] = json!({
            "name": p.name,
            "prefix": reg.branch_prefix_at(&p.id, "")?,
        });
        let mut repos = Vec::new();
        for r in reg.repos(&p.id)? {
            repos.push(json!({
                "repo": r.name,
                "prefix": reg.branch_prefix_at(&p.id, &r.name)?,
                "applies": prefix_in(reg, &p.id, &r.name)?,
            }));
        }
        v["repos"] = json!(repos);
    }
    Ok(v)
}

/// Where a prefix is set: for every project, a project, or a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
    Repo,
}

impl Scope {
    pub fn parse(s: &str) -> Result<Scope> {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" | "all" | "everywhere" => Ok(Scope::Global),
            "project" => Ok(Scope::Project),
            "repo" | "repository" => Ok(Scope::Repo),
            other => bail!("there's no scope {other:?}; use global, project or repo"),
        }
    }
}

/// Sets (or with an empty `prefix`, clears) the prefix for one scope.
/// `project` and `repo` name where, for the project and repo scopes.
pub fn set(
    scope: Scope,
    project: Option<&str>,
    repo: Option<&str>,
    prefix: &str,
    q: Option<&str>,
    channel: Channel,
) -> Result<Value> {
    let q = crate::projects::quote_for(q, channel, "changes the prefix of new items' branches")?;
    let prefix = clean_prefix(prefix)?;
    let reg =
        Registry::open().map_err(|e| e.context("EO Mini's registry can't be written here"))?;
    let (project_id, repo_name) = match scope {
        Scope::Global => (String::new(), String::new()),
        Scope::Project | Scope::Repo => {
            let name = project
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    anyhow!("name the project; this folder isn't in one, or pass the project")
                })?;
            let p = reg
                .project(name)?
                .ok_or_else(|| anyhow!("there's no project {name}; project_list lists them"))?;
            let repo_name = if scope == Scope::Repo {
                let r = repo
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .ok_or_else(|| anyhow!("name the repository, by its name in the project"))?;
                reg.repo(&p.id, r)?
                    .ok_or_else(|| anyhow!("the project {} has no repository named {r}", p.name))?;
                r.to_string()
            } else {
                String::new()
            };
            (p.id, repo_name)
        }
    };
    let scope_name = match scope {
        Scope::Global => "global",
        Scope::Project => "project",
        Scope::Repo => "repo",
    };
    reg.tx(|| {
        reg.set_branch_prefix(&project_id, &repo_name, prefix.as_deref())?;
        reg.log_change(
            (!project_id.is_empty()).then_some(project_id.as_str()),
            "branch_prefix",
            &json!({ "scope": scope_name, "repo": (!repo_name.is_empty()).then_some(&repo_name), "prefix": prefix }),
            q.as_deref(),
            channel.name(),
        )
    })?;
    drop(reg);
    let mut v = show((!project_id.is_empty()).then_some(project_id.as_str()))?;
    v["changed"] = json!({
        "scope": scope_name,
        "repo": (!repo_name.is_empty()).then_some(&repo_name),
        "prefix": prefix,
        "note": "Items made from now on use it; items already made keep their branch.",
    });
    Ok(v)
}

/// The commit a branch name points at here: the local branch, else
/// origin's as this clone last fetched it.
pub fn branch_commit(top: &Path, name: &str) -> Option<String> {
    crate::git::try_run(
        top,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}^{{commit}}"),
        ],
    )
    .or_else(|| {
        crate::git::try_run(
            top,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/origin/{name}^{{commit}}"),
            ],
        )
    })
}

/// Where an item's work goes: the branches its PR may target, best first
/// (the item it's stacked on while that hasn't merged, its own base branch,
/// the repository's), and what the shipped scripts need about stacking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Targets {
    pub branches: Vec<String>,
    /// Stacked on an item that hasn't merged yet.
    pub stacked: bool,
    /// The remote branch of the item it was stacked on, merged or not.
    pub stacked_on_branch: Option<String>,
}

impl Targets {
    /// The branch the item's work goes to when the remote has it.
    pub fn first(&self) -> &str {
        self.branches
            .first()
            .map(String::as_str)
            .unwrap_or_default()
    }
}

/// The blocker's branch on the remote.
pub fn remote_branch(item: &Item) -> Option<String> {
    item.pr_branch.clone().or_else(|| item.branch.clone())
}

/// Whether a stacked-on item no longer holds the work: its PR merged, or
/// it ended.
pub fn landed(item: &Item) -> bool {
    item.state == "done" || item.pr_state.as_deref() == Some("merged")
}

impl Engine {
    /// The branches `item`'s work goes to, best first; `repo_base` is its
    /// repository's base branch.
    pub(crate) fn targets(&self, item: &Item, repo_base: &str) -> Result<Targets> {
        let mut branches: Vec<String> = Vec::new();
        let mut stacked = false;
        let mut stacked_on_branch = None;
        if let Some(id) = item.stacked_on {
            let b = self.item_by_id(id)?;
            stacked_on_branch = remote_branch(&b);
            if !landed(&b)
                && let Some(br) = &stacked_on_branch
            {
                branches.push(br.clone());
                stacked = true;
            }
        }
        for b in item
            .base_branch
            .iter()
            .map(String::as_str)
            .chain([repo_base])
        {
            if !b.is_empty() && !branches.iter().any(|x| x == b) {
                branches.push(b.to_string());
            }
        }
        Ok(Targets {
            branches,
            stacked,
            stacked_on_branch,
        })
    }

    /// The blocker a new or starting item is stacked on: of its blockers
    /// that wait for a step (not for the whole item), the one in the same
    /// repository that hasn't landed. An item with its own base branch
    /// isn't stacked. More than one is refused, since the item can start
    /// from one branch only.
    pub(crate) fn stack_candidate(
        &self,
        repo: Option<&str>,
        own_base: Option<&str>,
        gates: &[(Item, Option<String>)],
    ) -> Result<Option<Item>> {
        if own_base.is_some() {
            return Ok(None);
        }
        let found: Vec<&Item> = gates
            .iter()
            .filter(|(b, step)| step.is_some() && b.repo.as_deref() == repo && !landed(b))
            .map(|(b, _)| b)
            .collect();
        match found.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some((*one).clone())),
            more => bail!(
                "an item can be stacked on one other item only, but {} each wait for a step in the same repository; give base_branch to choose where it starts, or make all but one wait for the item to finish",
                more.iter()
                    .map(|b| b.key.as_str())
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
        }
    }

    /// What `item_preview` shows of a new item's branch: its name (with
    /// `<KEY>` for the key it doesn't have yet), the prefix and where it was
    /// set, its own base branch, and where its PR would go. Errors are the
    /// ones `item_create` would give.
    pub(crate) fn branch_preview(
        &self,
        ctx: &crate::repos::RepoCtx,
        ask: &crate::engine::NewItem,
    ) -> Result<Value> {
        let wanted = Wanted::from_params(ask.branch.as_deref(), ask.ticket.as_deref())?;
        let prefix = self.branch_prefix(ctx)?;
        let top = ctx.top();
        let branch = wanted.shown(&prefix.value);
        if wanted.chosen()
            && let Some(why) = clash(&top, &branch, true)
        {
            bail!("{why}");
        }
        let own_base = ask
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        if let Some(b) = own_base {
            check_name(b)?;
        }
        let repo = (!ctx.name.is_empty()).then(|| ctx.name.clone());
        let mut gates: Vec<(Item, Option<String>)> = Vec::new();
        for k in &ask.blocked_by {
            let k = k.trim();
            if k.is_empty() {
                continue;
            }
            let b = self
                .item(k)
                .map_err(|_| anyhow!("blocked_by names {k}, which isn't an item here"))?;
            let step = ask
                .blocker_steps
                .iter()
                .find(|(key, _)| key.trim() == k || key.trim() == b.key)
                .map(|(_, s)| s.trim().to_string())
                .filter(|s| !s.is_empty());
            gates.push((b, step));
        }
        let stack = self.stack_candidate(repo.as_deref(), own_base, &gates)?;
        let mut targets: Vec<String> = Vec::new();
        if let Some(b) = &stack
            && let Some(br) = remote_branch(b)
        {
            targets.push(br);
        }
        for b in own_base
            .into_iter()
            .chain([ctx.config.base_branch.as_str()])
        {
            if !targets.iter().any(|t| t == b) {
                targets.push(b.to_string());
            }
        }
        Ok(json!({
            "branch": branch,
            "branch_prefix": prefix,
            "own_base_branch": own_base,
            "stacked_on": stack.as_ref().map(|b| b.key.clone()),
            "pr_targets": targets,
            "pr_target_rule": "The PR goes to the first of pr_targets that origin has when it's opened, and moves to the next once a stacked-on item merges.",
        }))
    }

    /// The branch prefix for new items in `ctx`'s repository.
    pub(crate) fn branch_prefix(&self, ctx: &crate::repos::RepoCtx) -> Result<Prefix> {
        let pid = self
            .project
            .registered
            .as_ref()
            .map(|r| r.project.id.as_str());
        prefix_for(pid, &ctx.name)
    }

    /// Whether blocker `b` lets the item go: it reached `step`, or (with no
    /// step, or when it skipped it) it finished with success.
    pub(crate) fn gate_met(&self, b: &Item, step: Option<&str>) -> Result<bool> {
        if b.state == "done" && b.outcome.as_deref() == Some("success") {
            return Ok(true);
        }
        let Some(step) = step else {
            return Ok(false);
        };
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM entries WHERE item_id = ?1 AND step = ?2)",
            rusqlite::params![b.id, step],
            |r| r.get(0),
        )?)
    }

    /// An item's blockers with the step each waits for (none: the whole
    /// item).
    pub(crate) fn gates(&self, item_id: i64) -> Result<Vec<(Item, Option<String>)>> {
        let rows: Vec<(i64, Option<String>)> = {
            let mut stmt = self.conn().prepare(
                "SELECT blocker_id, CASE WHEN wait = 'reached' THEN step END FROM item_blockers WHERE item_id = ?1 ORDER BY blocker_id",
            )?;
            let rows = stmt.query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        rows.into_iter()
            .map(|(id, step)| Ok((self.item_by_id(id)?, step)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_follow_gits_rules() {
        for ok in [
            "eom/APP-7",
            "lyudvig/PROJ-123",
            "feature/a.b",
            "fix_1",
            "a/b/c",
            "release-1.2",
        ] {
            assert!(check_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "a b",
            "a..b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[",
            "a\\b",
            "a@{1}",
            "/a",
            "a/",
            "a//b",
            "a.",
            ".a",
            "a/.b",
            "a.lock",
            "a/b.lock/c",
            "@",
            "HEAD",
            "a\tb",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_rules_match_git() {
        let names = [
            "eom/APP-7",
            "a..b",
            "a.lock",
            "a/.b",
            "x@{y",
            "a//b",
            "ok-name",
            "a.",
        ];
        // `@` is left out: git reads it as the current branch, and EO
        // Mini refuses it outright.
        for n in names {
            let git = std::process::Command::new("git")
                .args(["check-ref-format", "--branch", n])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(true);
            assert_eq!(check_name(n).is_ok(), git, "{n}");
        }
    }

    #[test]
    fn prefixes_and_tickets() {
        assert_eq!(
            clean_prefix(" lyudvig/ ").unwrap().as_deref(),
            Some("lyudvig")
        );
        assert_eq!(clean_prefix("").unwrap(), None);
        assert!(clean_prefix("a b").is_err());
        assert!(clean_prefix(".x").is_err());
        assert_eq!(clean_ticket(" PROJ-123 ").unwrap(), "PROJ-123");
        assert!(clean_ticket("PROJ 123").is_err());
        assert_eq!(
            Wanted::from_params(None, Some("PROJ-1"))
                .unwrap()
                .name("me", "APP-1"),
            "me/PROJ-1"
        );
        assert_eq!(
            Wanted::from_params(Some("x/y"), None)
                .unwrap()
                .name("me", "APP-1"),
            "x/y"
        );
        assert_eq!(
            Wanted::from_params(None, None)
                .unwrap()
                .name("eom", "APP-1"),
            "eom/APP-1"
        );
        assert!(Wanted::from_params(Some("a"), Some("b")).is_err());
        assert_eq!(Wanted::from_params(Some(" "), None).unwrap(), Wanted::Key);
    }
}
