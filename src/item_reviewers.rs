//! Who reviews one item's pull request, when the person names them for that
//! item: they take the place of the repository's reviewers there
//! (`crate::registry::RepoSettings::reviewers`), and nowhere else. An item
//! nobody named reviewers for goes to the repository's, as ever.
//!
//! The main agent passes them on only from the person's words, when it files
//! the item (`item_create`'s `reviewers`) or any time before it ends
//! (`item_update`). `["none"]` asks nobody; an empty list is the same as
//! none given, the repository's reviewers, so a caller that fills in every
//! field never silences a review by accident. The list stays on the item: it
//! is never kept as the repository's, and the next item doesn't get it.
//!
//! They are asked where the repository's would be: at the step that runs
//! `eom:request-reviewers@1`, in `delivery.yaml` once the PR's checks have
//! passed. A change made after that has the PR watch report `checks_passed`
//! once more, and only the people not asked yet are asked then. A change that
//! answers the question who reviews, or a request the forge refused, runs the
//! step again at once.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::engine::{Engine, Item};
use crate::pipeline::{self, Kind, Pipeline, Step};
use crate::scripts::{self, ScriptRef};
use crate::shipped::NewReviewers;

/// The item's own reviewers from what was asked: `None` for the
/// repository's (nothing named), an empty list for nobody (`none`), else the
/// names, checked like the repository's.
pub fn choose(asked: &[String]) -> Result<Option<Vec<String>>> {
    let text = asked.join(",");
    let words: Vec<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|w| w.trim_start_matches('@'))
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return Ok(None);
    }
    let nobody = |w: &&str| w.eq_ignore_ascii_case("none") || w.eq_ignore_ascii_case("nobody");
    if words.iter().any(nobody) && !words.iter().all(nobody) {
        bail!("reviewers has both `none` and names; give the names, or only none for nobody");
    }
    Ok(Some(crate::registry::parse_reviewers(&text)?))
}

/// The list as the store keeps it.
pub(crate) fn column(own: Option<&Vec<String>>) -> Option<String> {
    own.map(|r| json!(r).to_string())
}

/// The list as an edit's record shows it.
pub(crate) fn shown(own: Option<&Vec<String>>) -> Value {
    match own {
        None => json!("the repository's"),
        Some(r) if r.is_empty() => json!("nobody"),
        Some(r) => json!(r),
    }
}

/// "`ana`", "`ana` and `acme/web`".
fn names(people: &[String]) -> String {
    let quoted: Vec<String> = people.iter().map(|n| format!("`{n}`")).collect();
    match quoted.as_slice() {
        [] => "nobody".into(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// What the item's own list means, for the person; `None` when it has none.
pub(crate) fn meaning(own: Option<&Vec<String>>, p: &Pipeline) -> Option<String> {
    let own = own?;
    if own.is_empty() {
        return Some(
            "Nobody is asked to review this item's pull request; other items still go to their repository's reviewers."
                .into(),
        );
    }
    let mut out = format!(
        "For this item only, {} {} asked to review its pull request, in place of the repository's reviewers",
        names(own),
        if own.len() == 1 { "is" } else { "are" }
    );
    if asks_after_checks(p) {
        out.push_str(", once its checks have passed");
    }
    out.push('.');
    if !p.steps.iter().any(asks) {
        out.push_str(
            " Its pipeline has no step that asks for reviewers, though, so nobody will be asked.",
        );
    }
    Some(out)
}

fn asks(step: &Step) -> bool {
    matches!(
        step.run.as_deref().map(scripts::parse_run),
        Some(Ok(ScriptRef::Shipped { name, .. })) if name == "request-reviewers"
    )
}

/// Whether `step` is a PR watch that goes on to ask for reviewers once the
/// checks have passed.
pub(crate) fn asks_once_passed(p: &Pipeline, step: &Step) -> bool {
    step.kind() == Some(Kind::Watch)
        && step
            .routes
            .get("checks_passed")
            .and_then(|to| p.step(to))
            .is_some_and(asks)
}

fn asks_after_checks(p: &Pipeline) -> bool {
    p.steps.iter().any(|s| asks_once_passed(p, s))
}

/// What asking for reviewers did so far on the item's pull request.
#[derive(Debug, Default)]
struct Asked {
    /// The step has answered for this PR, whoever it asked.
    ran: bool,
    /// The last time, it went by the item's own list.
    own: bool,
    /// Asked, over all its runs.
    people: Vec<String>,
    /// Left out, being the PR's own author.
    skipped: Vec<String>,
}

impl Asked {
    fn covers(&self, who: &str) -> bool {
        self.people
            .iter()
            .chain(&self.skipped)
            .any(|a| a.eq_ignore_ascii_case(who))
    }
}

/// What a change to the item's reviewers set in motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Heeded {
    /// Nothing now: they are asked when the pipeline gets there.
    No,
    /// The PR is looked at again at once.
    LooksNow,
    /// The step that asks for reviewers runs again.
    AsksNow,
}

impl Engine {
    fn asked_reviewers(&self, item: &Item, p: &Pipeline) -> Result<Asked> {
        let mut out = Asked::default();
        let Some(pr) = item.pr_number else {
            return Ok(out);
        };
        let mut stmt = self.conn().prepare(
            "SELECT from_step, payload FROM entries
             WHERE item_id = ?1 AND result IN ('requested', 'none') ORDER BY id",
        )?;
        let rows = stmt
            .query_map([item.id], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (from, payload) in rows {
            if !from.and_then(|f| p.step(&f).map(asks)).unwrap_or(false) {
                continue;
            }
            let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            let entry = &payload["entry"];
            if entry["pr_number"].as_i64() != Some(pr) {
                continue;
            }
            out.ran = true;
            out.own = entry["for_item"].as_bool() == Some(true);
            for (list, key) in [
                (&mut out.people, "reviewers"),
                (&mut out.skipped, "skipped"),
            ] {
                for who in entry[key].as_array().into_iter().flatten() {
                    if let Some(who) = who.as_str()
                        && !list.iter().any(|p| p.eq_ignore_ascii_case(who))
                    {
                        list.push(who.to_string());
                    }
                }
            }
        }
        Ok(out)
    }

    /// The people a change to the item's reviewers added after reviewers
    /// were asked on its PR, still to be asked. A change to the repository's
    /// own list never reaches a PR that has its reviewers.
    pub(crate) fn new_reviewers(
        &self,
        item: &Item,
        p: &Pipeline,
        effective: Option<&Vec<String>>,
    ) -> Result<Option<NewReviewers>> {
        let Some(effective) = effective.filter(|_| item.pr_number.is_some()) else {
            return Ok(None);
        };
        let asked = self.asked_reviewers(item, p)?;
        if !asked.ran || (item.reviewers.is_none() && !asked.own) {
            return Ok(None);
        }
        let people: Vec<String> = effective
            .iter()
            .filter(|w| !asked.covers(w))
            .cloned()
            .collect();
        if people.is_empty() {
            return Ok(None);
        }
        let change: Option<i64> = self.conn().query_row(
            "SELECT MAX(id) FROM events WHERE item_id = ?1 AND kind = 'item_edited'
                AND json_extract(data, '$.changes.reviewers') IS NOT NULL",
            [item.id],
            |r| r.get(0),
        )?;
        Ok(Some(NewReviewers {
            people,
            change: change.unwrap_or(0),
        }))
    }

    /// Runs inside the transaction that wrote the item's new list: asks at
    /// once when the item is stopped at the question who reviews or at a
    /// request that failed, and looks at the PR again now when it is being
    /// watched and its reviewers were asked already.
    pub(crate) fn heed_reviewers(&self, item_id: i64) -> Result<Heeded> {
        let item = self.item_by_id(item_id)?;
        if item.state != "open" || item.parked {
            return Ok(Heeded::No);
        }
        let ir = self.item_rules(&item)?;
        let Some(step) = item
            .step
            .as_deref()
            .and_then(|s| ir.pipeline.step(s))
            .cloned()
        else {
            return Ok(Heeded::No);
        };
        match step.kind() {
            Some(Kind::Watch) => {
                // A look under way ends by queueing the next with the new list.
                let queued: bool = self.conn().query_row(
                    "SELECT EXISTS (SELECT 1 FROM jobs WHERE item_id = ?1 AND kind = 'watch' AND state = 'queued')",
                    [item.id],
                    |r| r.get(0),
                )?;
                if !queued
                    || !asks_once_passed(&ir.pipeline, &step)
                    || !self.asked_reviewers(&item, &ir.pipeline)?.ran
                {
                    return Ok(Heeded::No);
                }
                self.queue_watch(&item, &ir.rules, &step, Some(self.now()))?;
                Ok(Heeded::LooksNow)
            }
            Some(Kind::Person) => {
                let last: Option<(String, Option<String>, String)> = self
                    .conn()
                    .query_row(
                        "SELECT step, from_step, result FROM entries WHERE item_id = ?1 ORDER BY id DESC LIMIT 1",
                        [item.id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((_, Some(from), _)) = last.filter(|(at, _, result)| {
                    *at == step.id && (result == "ask" || result == pipeline::FAILED)
                }) else {
                    return Ok(Heeded::No);
                };
                if !ir.pipeline.step(&from).is_some_and(asks) {
                    return Ok(Heeded::No);
                }
                self.conn().execute(
                    "UPDATE decisions SET state = 'stale' WHERE item_id = ?1 AND state IN ('pending', 'relayed')",
                    params![item.id],
                )?;
                self.enter(
                    item.id,
                    Some(&step.id),
                    &from,
                    "reviewers_changed",
                    "handoff",
                    json!({
                        "why": "the person changed who reviews this item's pull request",
                        "reviewers": shown(item.reviewers.as_ref()),
                    }),
                )?;
                Ok(Heeded::AsksNow)
            }
            _ => Ok(Heeded::No),
        }
    }

    /// What a change to the item's reviewers comes to, for the person.
    pub(crate) fn reviewers_notes(&self, item: &Item, heeded: Heeded) -> Result<Vec<String>> {
        let p = &self.item_rules(item)?.pipeline;
        let mut notes = Vec::new();
        notes.push(
            meaning(item.reviewers.as_ref(), p)
                .unwrap_or_else(|| "It goes by the repository's reviewers again.".into()),
        );
        if heeded == Heeded::AsksNow {
            notes.push(
                "It had stopped over who reviews it, so EO Mini is asking for the review now; that question needs no answer any more."
                    .into(),
            );
            return Ok(notes);
        }
        let asked = self.asked_reviewers(item, p)?;
        if !asked.ran {
            return Ok(notes);
        }
        let pr = item.pr_number.unwrap_or_default();
        let effective = self.reviewers_for(item)?;
        if let Some(new) = self.new_reviewers(item, p, effective.as_ref())? {
            notes.push(
                if asks_after_checks(p) {
                    format!(
                        "PR #{pr} had its reviewers asked already, so {} will be asked at EO Mini's next look at it that finds its checks passed.",
                        names(&new.people)
                    )
                } else {
                    format!(
                        "PR #{pr} had its reviewers asked already, and its pipeline doesn't ask again: add {} on the pull request yourself.",
                        names(&new.people)
                    )
                },
            );
        }
        let gone: Vec<String> = asked
            .people
            .iter()
            .filter(|p| {
                !effective
                    .iter()
                    .flatten()
                    .any(|e| e.eq_ignore_ascii_case(p))
            })
            .cloned()
            .collect();
        if !gone.is_empty() {
            notes.push(format!(
                "Already asked on PR #{pr}, and EO Mini doesn't take that back: {}. Remove them on the pull request if they shouldn't review it.",
                names(&gone)
            ));
        }
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn nothing_named_is_the_repositorys_list_and_none_is_nobody() {
        assert_eq!(choose(&[]).unwrap(), None);
        assert_eq!(choose(&s(&["", " , "])).unwrap(), None);
        for nobody in ["none", "None", "nobody", "@none"] {
            assert_eq!(choose(&s(&[nobody])).unwrap(), Some(vec![]), "{nobody}");
        }
        assert_eq!(
            choose(&s(&["@ana", "acme/web, jane.doe", "Ana"])).unwrap(),
            Some(s(&["ana", "acme/web", "jane.doe"]))
        );
    }

    #[test]
    fn none_beside_a_name_and_what_cant_be_a_name_are_refused() {
        for bad in [
            &["none", "ana"][..],
            &["ana", "nobody"],
            &["a b/c/d"],
            &["x;y"],
        ] {
            assert!(choose(&s(bad)).is_err(), "{bad:?}");
        }
    }
}
