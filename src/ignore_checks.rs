//! Checks an item ignores: the names of the pull request's checks, as GitHub
//! or GitLab shows them, whose failure doesn't send this one item back. For a
//! check that is broken for everyone until some other change fixes it. There
//! is no project-wide setting: a check nobody should heed belongs out of CI.
//!
//! The main agent names them only on the person's words, when it files the
//! item (`item_create`'s `ignore_checks`) or any time before it ends
//! (`item_update`). `watch-pr` then leaves them out when it looks for failed
//! checks and doesn't wait for them, and the log still says how they stood,
//! marked as ignored. An item that a check already sent back goes back to its
//! PR watch as soon as every check that did it is ignored, unless a worker is
//! on it. The forge knows nothing of this: a check it requires still blocks
//! the merge there.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::engine::{Engine, Item};
use crate::pipeline::{self, Kind};

/// The most checks one item can ignore, and the longest name of one.
const MAX_CHECKS: usize = 50;
const MAX_NAME: usize = 300;

/// What the item's `ignore_checks` becomes from what was asked: the names
/// trimmed, once each, in the order given.
pub fn choose(asked: &[String]) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for a in asked {
        let a = a.trim();
        if a.is_empty() || names.iter().any(|n| n == a) {
            continue;
        }
        if a.chars().count() > MAX_NAME || a.chars().any(char::is_control) {
            bail!(
                "ignore_checks takes each check's exact name, one line of at most {MAX_NAME} characters"
            );
        }
        names.push(a.to_string());
    }
    if names.len() > MAX_CHECKS {
        bail!("an item can ignore at most {MAX_CHECKS} checks");
    }
    Ok(names)
}

/// The list as the store keeps it: none for an empty one.
pub(crate) fn column(names: &[String]) -> Option<String> {
    (!names.is_empty()).then(|| json!(names).to_string())
}

/// The checks as a phrase: "the check `lint`", "the checks `lint` and `e2e`".
pub fn phrase(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    match quoted.as_slice() {
        [] => "no check".into(),
        [one] => format!("the check {one}"),
        [first @ .., last] => format!("the checks {} and {last}", first.join(", ")),
    }
}

/// What ignoring them means, for the person.
pub fn meaning(names: &[String]) -> String {
    format!(
        "It ignores {}: a failure there doesn't send it back, and every other check still counts. If GitHub or GitLab requires an ignored check, it can still block the merge there.",
        phrase(names)
    )
}

/// How the item came to where it is, when failed checks sent it there.
struct SentBack {
    /// The watch step that saw them fail.
    watch: String,
    checks: Vec<String>,
}

/// What a change to `ignore_checks` set in motion.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// Nothing now: the next look at the PR reads the new list.
    No,
    /// The PR is looked at again at once.
    LooksNow,
    /// The item went back to its PR watch.
    Back(String),
    /// Only checks it now ignores sent it back, but a worker is on it.
    Held,
    /// The same, but its worktree holds work that isn't committed.
    Unsaved,
}

impl Engine {
    /// Runs inside the transaction that wrote the item's new list: looks at
    /// the PR again now if the item is waiting on it, and sends an item back
    /// to that watch when only checks it now ignores took it away. `clean`
    /// says its worktree holds nothing beyond the last verified commit.
    pub(crate) fn heed_ignored(&self, item_id: i64, clean: bool) -> Result<Moved> {
        let item = self.item_by_id(item_id)?;
        if item.state != "open" || item.parked {
            return Ok(Moved::No);
        }
        let ir = self.item_rules(&item)?;
        let Some(step) = item
            .step
            .as_deref()
            .and_then(|s| ir.pipeline.step(s))
            .cloned()
        else {
            return Ok(Moved::No);
        };
        let has = |sql: &str| -> Result<bool> {
            Ok(self.conn().query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {sql})"),
                [item.id],
                |r| r.get(0),
            )?)
        };
        let now = self.now();
        if step.kind() == Some(Kind::Watch) {
            // A look under way ends by queueing the next with the new list.
            if !has("jobs WHERE item_id = ?1 AND kind = 'watch' AND state = 'queued'")? {
                return Ok(Moved::No);
            }
            self.queue_watch(&item, &ir.rules, &step, Some(now))?;
            return Ok(Moved::LooksNow);
        }
        if !matches!(step.kind(), Some(Kind::Agent | Kind::Person)) {
            return Ok(Moved::No);
        }
        let Some(sent) = self.sent_back_by_checks(&item)? else {
            return Ok(Moved::No);
        };
        if !sent.checks.iter().all(|c| item.ignore_checks.contains(c))
            || ir.pipeline.step(&sent.watch).and_then(|s| s.kind()) != Some(Kind::Watch)
        {
            return Ok(Moved::No);
        }
        if step.kind() == Some(Kind::Agent) && !has("orders WHERE item_id = ?1 AND state = 'open'")?
        {
            return Ok(Moved::Held);
        }
        if !clean {
            return Ok(Moved::Unsaved);
        }
        self.conn().execute(
            "UPDATE orders SET state = 'fenced', ended_at = ?1 WHERE item_id = ?2 AND state = 'open'",
            params![now, item.id],
        )?;
        self.conn().execute(
            "UPDATE decisions SET state = 'stale' WHERE item_id = ?1 AND state IN ('pending', 'relayed')",
            [item.id],
        )?;
        self.enter(
            item.id,
            Some(&step.id),
            &sent.watch,
            "checks_ignored",
            "handoff",
            json!({
                "why": format!("the person said to ignore {} on this item", phrase(&sent.checks)),
                "ignored": sent.checks,
            }),
        )?;
        Ok(Moved::Back(sent.watch))
    }

    /// The failed checks that took the item to its current step: straight
    /// from the watch, through the question a worker asked about them, or
    /// through the loop limit they ran into.
    fn sent_back_by_checks(&self, item: &Item) -> Result<Option<SentBack>> {
        struct Entry {
            step: String,
            from: Option<String>,
            result: String,
            kind: String,
            payload: Value,
        }
        let mut stmt = self.conn().prepare(
            "SELECT step, from_step, result, kind, payload FROM entries
             WHERE item_id = ?1 ORDER BY id DESC LIMIT 2",
        )?;
        let last = stmt
            .query_map([item.id], |r| {
                Ok(Entry {
                    step: r.get(0)?,
                    from: r.get(1)?,
                    result: r.get(2)?,
                    kind: r.get(3)?,
                    payload: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(here) = last.first().filter(|e| Some(&e.step) == item.step.as_ref()) else {
            return Ok(None);
        };
        let (watch, entry) = if here.kind == "checks_failed" {
            (&here.from, &here.payload["entry"])
        } else if here.result == pipeline::CYCLES_EXHAUSTED
            && here.payload["last_result"] == "checks_failed"
        {
            (&here.from, &here.payload["last"]["entry"])
        } else if here.result == pipeline::NEEDS_INPUT
            && let Some(asked) = last
                .get(1)
                .filter(|e| e.kind == "checks_failed" && Some(&e.step) == here.from.as_ref())
        {
            (&asked.from, &asked.payload["entry"])
        } else {
            return Ok(None);
        };
        let checks = failed_names(entry);
        Ok(watch
            .clone()
            .filter(|_| !checks.is_empty())
            .map(|watch| SentBack { watch, checks }))
    }

    /// The PR's checks as the last look at them found (`pr_ci`).
    fn last_checks(&self, item_id: i64) -> Result<Vec<Value>> {
        let data: Option<String> = self
            .conn()
            .query_row(
                "SELECT data FROM events WHERE item_id = ?1 AND kind = 'pr_ci' ORDER BY id DESC LIMIT 1",
                [item_id],
                |r| r.get(0),
            )
            .optional()?;
        let data: Value = data
            .and_then(|d| serde_json::from_str(&d).ok())
            .unwrap_or(Value::Null);
        Ok(data["checks"].as_array().cloned().unwrap_or_default())
    }

    /// Says which of the names match no check the PR had when EO Mini last
    /// looked, with the names it has: a typo would ignore nothing.
    pub(crate) fn unmatched_note(&self, item: &Item) -> Result<Option<String>> {
        let checks = self.last_checks(item.id)?;
        let has: Vec<&str> = checks.iter().filter_map(|c| c["name"].as_str()).collect();
        Ok(unmatched(&item.ignore_checks, &has))
    }

    /// The line a question for the person carries while an ignored check is
    /// failing, so "the checks passed" never hides it.
    pub(crate) fn ignored_failing_note(&self, item: &Item) -> Result<Option<String>> {
        if item.ignore_checks.is_empty() || item.pr_number.is_none() {
            return Ok(None);
        }
        let mut failing: Vec<String> = Vec::new();
        for c in self.last_checks(item.id)? {
            if c["conclusion"]
                .as_str()
                .is_some_and(crate::shipped::forge::is_failure)
                && let Some(n) = c["name"].as_str()
                && item.ignore_checks.iter().any(|i| i == n)
                && !failing.iter().any(|f| f == n)
            {
                failing.push(n.to_string());
            }
        }
        Ok((!failing.is_empty()).then(|| {
            format!(
                "Failing on the pull request, and ignored on this item as you asked: {}.",
                phrase(&failing)
            )
        }))
    }
}

/// The names of the failed checks a `checks_failed` entry carries.
pub(crate) fn failed_names(entry: &Value) -> Vec<String> {
    entry["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str().map(str::to_string))
        .collect()
}

/// The note for ignored names that aren't among the PR's checks; none when
/// all are, or when the PR has no checks to compare with.
pub(crate) fn unmatched(ignored: &[String], has: &[&str]) -> Option<String> {
    let missing: Vec<String> = ignored
        .iter()
        .filter(|n| !has.contains(&n.as_str()))
        .cloned()
        .collect();
    if missing.is_empty() || has.is_empty() {
        return None;
    }
    // The names come from the repository's CI: kept short and on one line.
    let mut names: Vec<String> = has
        .iter()
        .map(|n| {
            let n: String = n.chars().filter(|c| !c.is_control()).take(120).collect();
            format!("`{n}`")
        })
        .collect();
    names.sort();
    names.dedup();
    names.truncate(40);
    Some(format!(
        "The pull request has no check named {}, so nothing is ignored for it unless one of that exact name turns up. Its checks are: {}.",
        missing
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(" or "),
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn names_are_kept_exactly_once_each() {
        assert_eq!(
            choose(&s(&[" Lint / js (18) ", "", "e2e", "e2e"])).unwrap(),
            s(&["Lint / js (18)", "e2e"])
        );
        assert!(choose(&s(&["a\nb"])).is_err());
        assert!(choose(&["x".repeat(301)]).is_err());
        let many: Vec<String> = (0..51).map(|n| n.to_string()).collect();
        assert!(choose(&many).is_err());
    }

    #[test]
    fn a_name_no_check_has_is_pointed_out() {
        assert_eq!(unmatched(&s(&["lint"]), &["lint", "test"]), None);
        assert_eq!(unmatched(&s(&["lint"]), &[]), None, "nothing to compare");
        let note = unmatched(&s(&["Lint", "test"]), &["test", "lint", "lint"]).unwrap();
        assert!(note.contains("no check named `Lint`"), "{note}");
        assert!(note.ends_with("Its checks are: `lint`, `test`."), "{note}");
    }
}
