//! `eom:watch-pr@1`: checks the item's PR once and reports at most one result
//! (plan §10). EO Mini runs it on the watch step's interval and hands back
//! the state it returned last time.
//!
//! The results, by priority: `merged`, `merged_unpushed`, `closed`,
//! `conflict`, `checks_failed`, `changes_requested`, `author_commented`,
//! `others_commented`. Only what the reported result covers is marked as
//! reported; anything else new comes back on the next check, and meanwhile
//! goes into the entry as news. Comments from people who can't push to the
//! repository are recorded as news and never turn into work, unless the
//! repository's `act_on_comments_from` names them (`crate::commenters`), and
//! EO Mini's own posts (its marker, from the signed-in account) are skipped. A failing
//! check is reported once per head commit, and once more after each person
//! decision while it still fails. A check the item ignores
//! (`crate::ignore_checks`) never reports: its failure is news, and nothing
//! waits for it to finish. A failed job of the forge's own CI goes back with
//! the end of its log, read only when the failure is reported.
//!
//! `eom:watch-pr@2` adds `checks_passed`, the lowest of its results: the
//! PR's checks have all finished on its head commit and none failed. It is
//! reported once per PR, so a pipeline can ask for reviewers only once CI
//! is in. A repository with no checks at all gets it on the second look at
//! the same head, so a check that hasn't started yet isn't taken for none.
//! When the person names further reviewers for the item after that
//! (`crate::item_reviewers`), it is reported once more, for them.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use super::forge::{Check, Comment, Forge};
use super::pr::state_of;
use super::{Input, Output};
use crate::commenters;
use crate::git::Safe;

/// The most text of one comment or check output passed on.
const TEXT_LIMIT: usize = 4000;

/// The most failed jobs whose logs go with one result: a build matrix can
/// fail in dozens, mostly for the same reason, and a brief has to stay
/// readable.
const LOGS_MAX: usize = 8;

/// No more logs are asked for once reading them took this long, well inside
/// the script's time limit: the failure is worth more than its logs.
const LOGS_TIME: Duration = Duration::from_secs(45);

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

/// What each failing check has to say: the text its CI wrote on it, then for
/// a job the end of its log. A log that can't be read is left out; the
/// check's address goes with it either way.
fn failure_texts(gh: &dyn Forge, failing: &[&Check]) -> Vec<String> {
    let started = Instant::now();
    let mut logs = 0;
    failing
        .iter()
        .map(|c| {
            let own = clip(&c.text);
            if !gh.is_job(c) {
                return own;
            }
            let log = if logs >= LOGS_MAX || started.elapsed() > LOGS_TIME {
                "[This job's log isn't here: too many jobs failed at once to read them all. It's at the address below.]".to_string()
            } else {
                logs += 1;
                gh.job_log(c).unwrap_or_default()
            };
            if log.trim().is_empty() {
                return own;
            }
            if own.trim().is_empty() {
                log
            } else {
                format!("{}\n\nThe end of the job's log:\n{log}", own.trim_end())
            }
        })
        .collect()
}

/// A comment as the entry carries it.
fn comment_json(c: &Comment) -> Value {
    let mut v = json!({
        "id": c.id,
        "kind": c.kind,
        "author": c.author,
        "body": clip(&c.body),
        "url": c.url,
    });
    if let Some(s) = &c.review_state {
        v["review_state"] = json!(s);
    }
    if let Some(p) = &c.path {
        v["path"] = json!(p);
        v["line"] = json!(c.line);
    }
    v
}

/// The PR's comments, without reviews still being written.
fn comments(gh: &dyn Forge, n: i64) -> Result<Vec<Comment>> {
    Ok(gh
        .comments(n)?
        .into_iter()
        .filter(|c| c.review_state.as_deref() != Some("PENDING"))
        .collect())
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
    let gh = remote.forge()?;
    let Some(n) = remote.pr_number else {
        bail!("the item has no pull request to watch");
    };
    let now = crate::ids::now_ms();
    let decided = remote.last_decision_at.unwrap_or(0);
    let mut state = match &remote.watch_state {
        Value::Object(m) => Value::Object(m.clone()),
        _ => Value::Object(Map::new()),
    };
    let pr = gh.pr(n)?;
    // The checks on the head commit, read once: their summary goes in every
    // entry, so the item's log shows how CI stood at each look.
    let runs: Result<Vec<Check>> = gh.checks(&pr.head_sha);
    let mut base = json!({ "pr_number": n, "pr_url": pr.url, "pr_state": state_of(&pr), "pr_head": pr.head_sha });
    if let Ok(runs) = &runs {
        base["ci"] = crate::shipped::forge::ci_summary(runs, &remote.ignore_checks);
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
    let markers: Vec<String> = std::iter::once(&remote.project_id)
        .chain(&remote.earlier_project_ids)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<!-- eom:{p}:"))
        .collect();
    let seen = ids(&state, "seen");
    let mut fresh: Vec<Comment> = Vec::new();
    let mut newly_seen: Vec<String> = Vec::new();
    for c in comments(gh.as_ref(), n)? {
        if seen.contains(&c.id) {
            continue;
        }
        if c.author == me && markers.iter().any(|m| c.body.contains(m)) {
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
    let named = &remote.act_on_comments_from;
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
        } else if !commenters::names(named, &c.author) && !is_collab(&c.author) {
            let hint = commenters::near_miss(named, &c.author)
                .map(|n| {
                    format!(
                        " (`act_on_comments_from` has `{n}`, which is an account's name; this app's is `{}`)",
                        c.author
                    )
                })
                .unwrap_or_default();
            news.push(format!(
                "{} commented on the PR; they can't push to the repository and its `act_on_comments_from` doesn't name them{hint}, so EO Mini only records it: {}",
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
    let (ignored, runs): (Vec<Check>, Vec<Check>) = runs?
        .into_iter()
        .partition(|r| remote.ignore_checks.contains(&r.name));
    news.extend(ignored_news(
        &mut state,
        &remote.ignore_checks,
        &pr.head_sha,
        n,
        &ignored,
        &runs,
    ));
    let mut reported_checks = ids(&state["checks"], &pr.head_sha);
    // One the item stops ignoring later is reported as if it were new.
    let before = reported_checks.len();
    reported_checks.retain(|id| !ignored.iter().any(|r| &r.id == id));
    if reported_checks.len() < before {
        state["checks"][&pr.head_sha] = json!(reported_checks);
    }
    let failing: Vec<&Check> = runs.iter().filter(|r| r.failing()).collect();
    let new_failures = failing.iter().any(|r| !reported_checks.contains(&r.id));
    let reported_at = state["failed_reported_at"][&pr.head_sha]
        .as_i64()
        .unwrap_or(0);
    let again = !failing.is_empty() && !new_failures && reported_at > 0 && decided > reported_at;

    let conflict = pr.mergeable_state.as_deref() == Some("dirty")
        && !(state["conflict_head"].as_str() == Some(pr.head_sha.as_str())
            && state["conflict_at"].as_i64().unwrap_or(0) >= decided);

    // `watch-pr@2`: CI is in and nothing failed, once per PR, and once more
    // for each change that named further reviewers after that.
    let further = remote
        .new_reviewers
        .as_ref()
        .filter(|r| state["reviewers_change"].as_i64() != Some(r.change));
    let checks_passed = version >= 2
        && (state["checks_passed_pr"].as_i64() != Some(n) || further.is_some())
        && failing.is_empty()
        && if runs.is_empty() {
            let looks = state["no_checks_looks"][&pr.head_sha].as_i64().unwrap_or(0) + 1;
            let mut per_head = Map::new();
            per_head.insert(pr.head_sha.clone(), json!(looks));
            state["no_checks_looks"] = Value::Object(per_head);
            looks >= 2
        } else {
            runs.iter().all(Check::completed)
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
            .zip(failure_texts(gh.as_ref(), &failing))
            .map(|(r, text)| {
                reported.insert(r.id.clone());
                json!({
                    "name": r.name,
                    "conclusion": r.conclusion,
                    "title": r.title,
                    "summary": clip(&r.summary),
                    "text": text,
                    "url": r.url,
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
        e["comments"] = json!(list.iter().map(comment_json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        others.retain(|c| c.kind != "review_comment");
        changes.clear();
        ("changes_requested", e)
    } else if !mine.is_empty() {
        mark(&mut state, &mut seen_all, &mine);
        let mut e = base.clone();
        e["comments"] = json!(mine.iter().map(comment_json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        mine.clear();
        ("author_commented", e)
    } else if !others.is_empty() {
        mark(&mut state, &mut seen_all, &others);
        let mut e = base.clone();
        e["comments"] = json!(others.iter().map(comment_json).collect::<Vec<_>>());
        e["untrusted"] = json!(true);
        others.clear();
        ("others_commented", e)
    } else if checks_passed {
        state["checks_passed_pr"] = json!(n);
        let mut e = base.clone();
        if let Some(r) = further {
            state["reviewers_change"] = json!(r.change);
            e["new_reviewers"] = json!(r.people);
        }
        ("checks_passed", e)
    } else {
        ("waiting", base.clone())
    };
    state["seen"] = json!(seen_all.iter().collect::<Vec<_>>());
    news.extend(describe(&changes, "change request(s) are"));
    news.extend(describe(&mine, "comment(s) of yours are"));
    news.extend(describe(&others, "comment(s) from other people are"));
    if result != "waiting" || active {
        state["last_activity"] = json!(now);
    }
    entry = with_news(entry, &news);
    let mut out = Output::ok(result, entry);
    out.state = state;
    Ok(out)
}

/// What there is to say of the checks the item ignores: each failure once
/// per head commit, and once per PR a name that none of its finished checks
/// has.
fn ignored_news(
    state: &mut Value,
    names: &[String],
    head: &str,
    pr: i64,
    ignored: &[Check],
    counted: &[Check],
) -> Vec<String> {
    let mut news = Vec::new();
    let mut told = ids(&state["ignored_failures"], head);
    let before = told.len();
    for r in ignored.iter().filter(|r| r.failing()) {
        if told.insert(r.id.clone()) {
            news.push(format!(
                "The check `{}` failed on the PR's head commit {}. This item ignores it, so it isn't sent back for it.",
                r.name,
                short(head)
            ));
        }
    }
    if told.len() > before {
        state["ignored_failures"] = json!({ head: told });
    }
    if !names.is_empty() && ignored.iter().chain(counted).all(Check::completed) {
        let has: Vec<&str> = ignored
            .iter()
            .chain(counted)
            .map(|r| r.name.as_str())
            .collect();
        let asked = json!({ "pr": pr, "names": names });
        if state["ignored_unmatched"] != asked
            && let Some(note) = crate::ignore_checks::unmatched(names, &has)
        {
            news.push(note);
            state["ignored_unmatched"] = asked;
        }
    }
    news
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
