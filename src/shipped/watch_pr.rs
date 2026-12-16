//! `eom:watch-pr@1`: checks the item's PR once and reports at most one result
//! (plan §10). EO Mini runs it on the watch step's interval and hands back
//! the state it returned last time.
//!
//! The results, by priority: `merged`, `merged_unpushed`, `closed`,
//! `conflict`, `checks_failed`, `changes_requested`, `author_commented`,
//! `others_commented`. Only what the reported result covers is marked as
//! reported; anything else new comes back on the next check, and meanwhile
//! goes into the entry as news. Comments from people who can't push to the
//! repository are recorded as news and never turn into work, and EO Mini's
//! own posts (its marker, from the signed-in account) are skipped. A failing
//! check is reported once per head commit, and once more after each person
//! decision while it still fails.
//!
//! `eom:watch-pr@2` adds `checks_passed`, the lowest of its results: the
//! PR's checks have all finished on its head commit and none failed. It is
//! reported once per PR, so a pipeline can ask for reviewers only once CI
//! is in. A repository with no checks at all gets it on the second look at
//! the same head, so a check that hasn't started yet isn't taken for none.

use std::collections::BTreeSet;

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use super::forge::{FAILING, Gh};
use super::pr::state_of;
use super::{Input, Output};
use crate::git::Safe;

/// The most text of one comment or check output passed on.
const TEXT_LIMIT: usize = 4000;

pub fn run(input: &Input) -> Output {
    match watch(input, 1) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

pub fn run_v2(input: &Input) -> Output {
    match watch(input, 2) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn clip(s: &str) -> String {
    if s.len() <= TEXT_LIMIT {
        return s.to_string();
    }
    let mut end = TEXT_LIMIT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[… cut; {} more bytes]", &s[..end], s.len() - end)
}

/// One comment, review or inline comment, as the entry carries it.
#[derive(Clone)]
struct Comment {
    id: String,
    kind: &'static str,
    author: String,
    body: String,
    review_state: Option<String>,
    path: Option<String>,
    line: Option<i64>,
    url: String,
}

impl Comment {
    fn json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "kind": self.kind,
            "author": self.author,
            "body": clip(&self.body),
            "url": self.url,
        });
        if let Some(s) = &self.review_state {
            v["review_state"] = json!(s);
        }
        if let Some(p) = &self.path {
            v["path"] = json!(p);
            v["line"] = json!(self.line);
        }
        v
    }
}

fn comments(gh: &Gh, n: i64) -> Result<Vec<Comment>> {
    let mut out = Vec::new();
    for c in gh.issue_comments(n)? {
        out.push(Comment {
            id: format!("c{}", c["id"]),
            kind: "comment",
            author: c["user"]["login"].as_str().unwrap_or_default().to_string(),
            body: c["body"].as_str().unwrap_or_default().to_string(),
            review_state: None,
            path: None,
            line: None,
            url: c["html_url"].as_str().unwrap_or_default().to_string(),
        });
    }
    for r in gh.reviews(n)? {
        let state = r["state"].as_str().unwrap_or_default().to_string();
        if state == "PENDING" {
            continue;
        }
        out.push(Comment {
            id: format!("r{}", r["id"]),
            kind: "review",
            author: r["user"]["login"].as_str().unwrap_or_default().to_string(),
            body: r["body"].as_str().unwrap_or_default().to_string(),
            review_state: Some(state),
            path: None,
            line: None,
            url: r["html_url"].as_str().unwrap_or_default().to_string(),
        });
    }
    for c in gh.review_comments(n)? {
        out.push(Comment {
            id: format!("i{}", c["id"]),
            kind: "review_comment",
            author: c["user"]["login"].as_str().unwrap_or_default().to_string(),
            body: c["body"].as_str().unwrap_or_default().to_string(),
            review_state: None,
            path: c["path"].as_str().map(str::to_string),
            line: c["line"].as_i64().or(c["original_line"].as_i64()),
            url: c["html_url"].as_str().unwrap_or_default().to_string(),
        });
    }
    Ok(out)
}

fn ids(state: &Value, key: &str) -> BTreeSet<String> {
    state[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn watch(input: &Input, version: u32) -> Result<Output> {
    let Some(remote) = input.remote.as_ref() else {
        bail!("the job has no remote settings");
    };
    let Some(slug) = remote.github_repo.as_deref() else {
        bail!(
            "origin isn't a GitHub repository EO Mini recognises; set github_repo: owner/name in eom/project.yaml"
        );
    };
    let Some(n) = remote.pr_number else {
        bail!("the item has no pull request to watch");
    };
    let gh = Gh::new(slug)?;
    let now = crate::ids::now_ms();
    let decided = remote.last_decision_at.unwrap_or(0);
    let mut state = match &remote.watch_state {
        Value::Object(m) => Value::Object(m.clone()),
        _ => Value::Object(Map::new()),
    };
    let pr = gh.pr(n)?;
    // The checks on the head commit, read once: their summary goes in every
    // entry, so the item's log shows how CI stood at each look.
    let runs = gh.check_runs(&pr.head_sha);
    let mut base = json!({ "pr_number": n, "pr_url": pr.url, "pr_state": state_of(&pr), "pr_head": pr.head_sha });
    if let Ok(runs) = &runs {
        base["ci"] = crate::shipped::forge::ci_summary(runs);
    }
    let mut news: Vec<String> = Vec::new();
    let mut active = false;

    // Someone else's commits on the branch are news, once per head.
    let pushed = remote.pushed.clone().unwrap_or_default();
    if !pr.merged
        && pr.head_sha != pushed
        && state["head_seen"].as_str() != Some(pr.head_sha.as_str())
    {
        news.push(format!(
            "The PR's branch is at {}, not at the commit EO Mini pushed ({}): someone else pushed to it. `sync` merges their commits before the next push.",
            short(&pr.head_sha),
            short(&pushed)
        ));
        state["head_seen"] = json!(pr.head_sha);
        active = true;
    }

    // Merged or closed: the end of watching, whatever else is new.
    if pr.merged {
        let repo = Safe::repo(&input.repo.common_dir);
        let verified = remote.last_verified.clone().unwrap_or_default();
        let ours = verified.is_empty()
            || verified == pr.head_sha
            || verified == pushed
            || repo
                .try_run(&["merge-base", "--is-ancestor", &verified, &pr.head_sha])
                .is_some();
        state["last_activity"] = json!(now);
        let mut out = Output::ok(
            if ours { "merged" } else { "merged_unpushed" },
            with_news(base, &news),
        );
        out.state = state;
        return Ok(out);
    }
    if pr.state == "closed" {
        state["last_activity"] = json!(now);
        let mut out = Output::ok("closed", with_news(base, &news));
        out.state = state;
        return Ok(out);
    }

    // A stacked PR whose blocker merged goes to the base branch now; one
    // whose base branch is gone from the remote goes to the next that's
    // there (plan §5, stacked items).
    let (target, _) = remote.target(&Safe::repo(&input.repo.common_dir));
    if remote.retargets(&pr.base_ref, &target) {
        gh.set_base(n, &target)?;
        news.push(format!(
            "The PR now targets {target} instead of {}.",
            pr.base_ref
        ));
        base["retargeted"] = json!({ "from": pr.base_ref, "to": target });
        active = true;
    }

    let me = gh.login()?;
    let marker = format!("<!-- eom:{}:", remote.project_id);
    let seen = ids(&state, "seen");
    let mut fresh: Vec<Comment> = Vec::new();
    let mut newly_seen: Vec<String> = Vec::new();
    for c in comments(&gh, n)? {
        if seen.contains(&c.id) {
            continue;
        }
        if c.author == me && !remote.project_id.is_empty() && c.body.contains(&marker) {
            newly_seen.push(c.id.clone());
            continue;
        }
        fresh.push(c);
    }
    let mut collaborator = std::collections::HashMap::new();
    let mut is_collab = |who: &str| -> bool {
        *collaborator
            .entry(who.to_string())
            .or_insert_with(|| who == me || gh.is_collaborator(who))
    };
    let mut changes: Vec<Comment> = Vec::new();
    let mut mine: Vec<Comment> = Vec::new();
    let mut others: Vec<Comment> = Vec::new();
    for c in fresh {
        active = true;
        let empty = c.body.trim().is_empty();
        if c.author == me {
            if empty {
                newly_seen.push(c.id.clone());
            } else {
                mine.push(c);
            }
        } else if !is_collab(&c.author) {
            news.push(format!(
                "{} commented on the PR; they can't push to the repository, so EO Mini only records it: {}",
                c.author, c.url
            ));
            newly_seen.push(c.id.clone());
        } else if c.review_state.as_deref() == Some("CHANGES_REQUESTED") {
            changes.push(c);
        } else if empty {
            if c.review_state.as_deref() == Some("APPROVED") {
                news.push(format!("{} approved the PR.", c.author));
            }
            newly_seen.push(c.id.clone());
        } else {
            others.push(c);
        }
    }

    // Checks on the head commit.
    let runs = runs?;
    let reported_checks = ids(&state["checks"], &pr.head_sha);
    let failing: Vec<&Value> = runs
        .iter()
        .filter(|r| {
            r["status"] == "completed"
                && r["conclusion"]
                    .as_str()
                    .is_some_and(|c| FAILING.contains(&c))
        })
        .collect();
    let new_failures = failing
        .iter()
        .any(|r| !reported_checks.contains(&r["id"].to_string()));
    let reported_at = state["failed_reported_at"][&pr.head_sha]
        .as_i64()
        .unwrap_or(0);
    let again = !failing.is_empty() && !new_failures && reported_at > 0 && decided > reported_at;

    let conflict = pr.mergeable_state.as_deref() == Some("dirty")
        && !(state["conflict_head"].as_str() == Some(pr.head_sha.as_str())
            && state["conflict_at"].as_i64().unwrap_or(0) >= decided);

    // `watch-pr@2`: CI is in and nothing failed, once per PR.
    let checks_passed = version >= 2
        && state["checks_passed_pr"].as_i64() != Some(n)
        && failing.is_empty()
        && if runs.is_empty() {
            let looks = state["no_checks_looks"][&pr.head_sha].as_i64().unwrap_or(0) + 1;
            let mut per_head = Map::new();
            per_head.insert(pr.head_sha.clone(), json!(looks));
            state["no_checks_looks"] = Value::Object(per_head);
            looks >= 2
        } else {
            runs.iter().all(|r| r["status"] == "completed")
        };

    let mut seen_all: BTreeSet<String> = seen;
    seen_all.extend(newly_seen);
    let mark = |state: &mut Value, seen_all: &mut BTreeSet<String>, list: &[Comment]| {
        for c in list {
            seen_all.insert(c.id.clone());
        }
        state["seen"] = json!(seen_all.iter().collect::<Vec<_>>());
    };
    let describe = |list: &[Comment], what: &str| -> Option<String> {
        (!list.is_empty()).then(|| format!("{} {what} waiting for a later check.", list.len()))
    };

    let (result, mut entry) = if conflict {
        state["conflict_head"] = json!(pr.head_sha);
        state["conflict_at"] = json!(now);
        ("conflict", base.clone())
    } else if new_failures || again {
        let mut reported: BTreeSet<String> = reported_checks;
        let checks: Vec<Value> = failing
            .iter()
            .map(|r| {
                reported.insert(r["id"].to_string());
                json!({
                    "name": r["name"],
                    "conclusion": r["conclusion"],
                    "title": r["output"]["title"],
                    "summary": clip(r["output"]["summary"].as_str().unwrap_or_default()),
                    "text": clip(r["output"]["text"].as_str().unwrap_or_default()),
                    "url": r["html_url"],
                })
            })
            .collect();
        state["checks"][&pr.head_sha] = json!(reported.iter().collect::<Vec<_>>());
        state["failed_reported_at"][&pr.head_sha] = json!(now);
        let mut e = base.clone();
        e["checks"] = json!(checks);
        e["head"] = json!(pr.head_sha);
        e["untrusted"] = json!(true);
        ("checks_failed", e)
    } else if !changes.is_empty() {
        let mut list = changes.clone();
        // A review's inline comments go with it.
        list.extend(
            others
                .iter()
                .filter(|c| c.kind == "review_comment")
                .cloned(),
        );
        mark(&mut state, &mut seen_all, &list);
        let mut e = base.clone();
        e["comments"] = json!(list.iter().map(Comment::json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        others.retain(|c| c.kind != "review_comment");
        changes.clear();
        ("changes_requested", e)
    } else if !mine.is_empty() {
        mark(&mut state, &mut seen_all, &mine);
        let mut e = base.clone();
        e["comments"] = json!(mine.iter().map(Comment::json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        mine.clear();
        ("author_commented", e)
    } else if !others.is_empty() {
        mark(&mut state, &mut seen_all, &others);
        let mut e = base.clone();
        e["comments"] = json!(others.iter().map(Comment::json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        others.clear();
        ("others_commented", e)
    } else if checks_passed {
        state["checks_passed_pr"] = json!(n);
        ("checks_passed", base.clone())
    } else {
        ("waiting", base.clone())
    };
    state["seen"] = json!(seen_all.iter().collect::<Vec<_>>());
    news.extend(describe(&changes, "change request(s) are"));
    news.extend(describe(&mine, "comment(s) of yours are"));
    news.extend(describe(&others, "collaborator comment(s) are"));
    if result != "waiting" || active {
        state["last_activity"] = json!(now);
    }
    entry = with_news(entry, &news);
    let mut out = Output::ok(result, entry);
    out.state = state;
    Ok(out)
}

fn with_news(mut entry: Value, news: &[String]) -> Value {
    if !news.is_empty() {
        entry["news"] = json!(news);
    }
    entry
}

fn short(c: &str) -> &str {
    &c[..c.len().min(12)]
}
