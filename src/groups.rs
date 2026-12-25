//! Group steps: one pipeline step held by several agents at once, like a
//! security review and a general review of the same commit.
//!
//! Entering a group opens one order per member, all on the same entry, and
//! `next` hands them out together (`orders.rs`). Each member answers its own
//! order; the step stays open until every member has ended, by answering,
//! asking the person or running out of attempts, and only then routes, by one
//! result worked out from theirs ([`Step::combine`]). A question or a member
//! that never answered comes before any answer, so the item stops for the
//! person once, with everything the others said. When the person sends it
//! back, only the members without an answer run again, as long as nothing
//! they looked at has changed.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::engine::{Engine, Item, max_attempts};
use crate::ids;
use crate::orders::token;
use crate::pipeline::{self, Kind, Step};
use crate::pr_template::FIELD;

/// An answer kept from an earlier visit: the answer, its result, and the
/// commit it was about.
type Kept = (String, String, Option<String>);

/// One member's order on the item's current visit to the group.
struct Part {
    order_id: i64,
    member: String,
    state: String,
    result: Option<String>,
    answer: Value,
    /// Its token, unless the answer was kept from an earlier visit.
    order: Option<String>,
    why: Option<String>,
    commit: Option<String>,
}

impl Part {
    fn live(&self) -> bool {
        matches!(self.state.as_str(), "open" | "leased" | "release_pending")
    }

    /// The member's result as the step sees it.
    fn outcome(&self) -> &str {
        match self.state.as_str() {
            "submitted" => self.result.as_deref().unwrap_or_default(),
            "asked" => pipeline::NEEDS_INPUT,
            _ => pipeline::ATTEMPTS_EXHAUSTED,
        }
    }
}

impl Engine {
    /// The group member an order is for, `None` on any other step.
    pub(crate) fn order_member(&self, order_id: i64) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT member FROM orders WHERE id = ?1", [order_id], |r| {
                r.get(0)
            })
            .optional()?
            .flatten())
    }

    /// Opens an order for each member of the group the item just entered. A
    /// member whose answer still stands (see [`Engine::kept_answers`]) gets
    /// one that is answered already. Runs inside a transaction.
    pub(crate) fn open_group(
        &self,
        item: &Item,
        step: &Step,
        from: Option<Kind>,
        now: i64,
    ) -> Result<()> {
        let entry: i64 = self.conn().query_row(
            "SELECT MAX(id) FROM entries WHERE item_id = ?1",
            [item.id],
            |r| r.get(0),
        )?;
        let kept = if from == Some(Kind::Person) {
            self.kept_answers(item, step, entry)?
        } else {
            BTreeMap::new()
        };
        for m in step.members() {
            let id = ids::random_id("t_", 12);
            match kept.get(&m.id) {
                Some((answer, result, commit)) => self.conn().execute(
                    "INSERT INTO orders (token_id, item_id, step, member, entry_id, state, answer, answer_generation, result, reviewed_commit, created_at, ended_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'submitted', ?6, 0, ?7, ?8, ?9, ?9)",
                    params![id, item.id, step.id, m.id, entry, answer, result, commit, now],
                )?,
                None => self.conn().execute(
                    "INSERT INTO orders (token_id, item_id, step, member, entry_id, state, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)",
                    params![id, item.id, step.id, m.id, entry, now],
                )?,
            };
        }
        let open: Vec<&str> = step
            .members()
            .iter()
            .map(|m| m.id.as_str())
            .filter(|m| !kept.contains_key(*m))
            .collect();
        self.event(
            Some(item.id),
            "order_opened",
            json!({ "step": step.id, "members": open, "kept": kept.keys().collect::<Vec<_>>() }),
        )
    }

    /// The answers that still stand when the person sends an item back to a
    /// group it left because a member asked them something or never
    /// answered: those of the members who did answer, about the commit that
    /// is still the last verified one, with the item's text and its plan
    /// unchanged since.
    /// Empty when every member had answered: the group then starts over.
    fn kept_answers(&self, item: &Item, step: &Step, entry: i64) -> Result<BTreeMap<String, Kept>> {
        let mut kept = BTreeMap::new();
        let last: Option<(i64, i64)> = self
            .conn()
            .query_row(
                "SELECT id, created_at FROM entries WHERE item_id = ?1 AND step = ?2 AND id < ?3
                 ORDER BY id DESC LIMIT 1",
                params![item.id, step.id, entry],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((last, since)) = last else {
            return Ok(kept);
        };
        let parts = self.parts(item.id, step, last)?;
        if parts.iter().all(|p| p.state == "submitted") {
            return Ok(kept);
        }
        let edited: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE item_id = ?1 AND kind = 'item_edited' AND at >= ?2
               AND (json_type(data, '$.changes.title') IS NOT NULL
                    OR json_type(data, '$.changes.body') IS NOT NULL
                    OR json_type(data, '$.changes.attachments') IS NOT NULL))",
            params![item.id, since],
            |r| r.get(0),
        )?;
        // The person's answer may have come with a new plan (`updated_plan`).
        let replanned: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM entries WHERE item_id = ?1 AND id > ?2 AND id <= ?3
               AND json_extract(payload, '$.updated_plan') IS NOT NULL)",
            params![item.id, last, entry],
            |r| r.get(0),
        )?;
        if edited || replanned {
            return Ok(kept);
        }
        for p in parts {
            if p.state == "submitted"
                && p.commit == item.last_verified_commit
                && let Some(result) = p.result
            {
                kept.insert(p.member, (p.answer.to_string(), result, p.commit));
            }
        }
        Ok(kept)
    }

    /// The members' orders on one visit to the group, in the pipeline's order.
    fn parts(&self, item_id: i64, step: &Step, entry: i64) -> Result<Vec<Part>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, member, state, result, answer, token_id, generation, release_reason, reviewed_commit
             FROM orders WHERE item_id = ?1 AND step = ?2 AND entry_id = ?3 AND member IS NOT NULL ORDER BY id",
        )?;
        let mut parts = stmt
            .query_map(params![item_id, step.id, entry], |r| {
                let answer: Option<String> = r.get(4)?;
                let token_id: String = r.get(5)?;
                let generation: i64 = r.get(6)?;
                Ok(Part {
                    order_id: r.get(0)?,
                    member: r.get(1)?,
                    state: r.get(2)?,
                    result: r.get(3)?,
                    answer: answer
                        .and_then(|a| serde_json::from_str(&a).ok())
                        .unwrap_or(Value::Null),
                    order: (generation > 0).then(|| token(&token_id, generation)),
                    why: r.get(7)?,
                    commit: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        parts.sort_by_key(|p| step.members().iter().position(|m| m.id == p.member));
        Ok(parts)
    }

    /// The members of the item's current group that haven't ended yet, empty
    /// once the step has moved on.
    pub(crate) fn group_waits_on(&self, item_id: i64, step: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT member FROM orders WHERE item_id = ?1 AND step = ?2 AND member IS NOT NULL
               AND state IN ('open', 'leased', 'release_pending') ORDER BY id",
        )?;
        let out = stmt
            .query_map(params![item_id, step], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// A member's order ended without an answer: it's offered again until
    /// that member is out of attempts. Runs inside a transaction.
    pub(crate) fn count_member_attempt(
        &self,
        item: &Item,
        step: &str,
        order_id: i64,
        why: &str,
    ) -> Result<()> {
        let ir = self.item_rules(item)?;
        let max = ir.pipeline.step(step).and_then(max_attempts);
        let attempts = self.failed_leases(order_id)?;
        if max.is_none_or(|m| attempts < i64::from(m)) {
            self.conn()
                .execute("UPDATE orders SET state = 'open' WHERE id = ?1", [order_id])?;
            return Ok(());
        }
        self.conn().execute(
            "UPDATE orders SET state = 'released', ended_at = ?1, release_reason = ?2 WHERE id = ?3",
            params![
                self.now(),
                format!(
                    "was offered {attempts} times and ended each time without an answer; the last time {why}"
                ),
                order_id
            ],
        )?;
        self.settle_group(item.id, step)
    }

    /// How often an order was leased and ended without an answer.
    pub(crate) fn failed_leases(&self, order_id: i64) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM leases WHERE order_id = ?1 AND counts_as_attempt = 1",
            [order_id],
            |r| r.get(0),
        )?)
    }

    /// Routes the item on once every member of its group has ended; nothing
    /// before that. Runs inside the transaction that ended a member.
    pub(crate) fn settle_group(&self, item_id: i64, step: &str) -> Result<()> {
        let item = self.item_by_id(item_id)?;
        let ir = self.item_rules(&item)?;
        let step = ir
            .pipeline
            .step(step)
            .ok_or_else(|| anyhow!("{}'s pipeline has no step {step}", item.key))?;
        let entry: i64 = self.conn().query_row(
            "SELECT MAX(id) FROM entries WHERE item_id = ?1",
            [item_id],
            |r| r.get(0),
        )?;
        let parts = self.parts(item_id, step, entry)?;
        if parts.iter().any(Part::live) {
            return Ok(());
        }
        // The filled pull request template is for EO Mini alone: it leaves
        // its member's answer, and counts once the whole group approves.
        let template = ir.fills_template_in(step);
        let members: Vec<Value> = parts
            .iter()
            .map(|p| {
                let mut v = json!({
                    "member": p.member,
                    "role": step.member(&p.member).and_then(|m| m.role.clone()),
                    "result": p.outcome(),
                });
                match p.state.as_str() {
                    "submitted" => {
                        let mut answer = p.answer.clone();
                        if template == Some(p.member.as_str())
                            && answer[FIELD].is_object()
                            && let Some(a) = answer.as_object_mut()
                        {
                            a.remove(FIELD);
                        }
                        v["answer"] = answer;
                    }
                    "asked" => v["question"] = p.answer["question"].clone(),
                    _ => v["why"] = json!(p.why),
                }
                match &p.order {
                    Some(o) => v["order"] = json!(o),
                    None => v["kept"] = json!(true),
                }
                v
            })
            .collect();
        let mut payload = json!({ "group": step.id, "members": members });

        let asked: Vec<&Part> = parts.iter().filter(|p| p.state == "asked").collect();
        if let Some(first) = asked.first() {
            payload["question"] = json!(question(&parts));
            payload["order_id"] = json!(first.order_id);
            return self.route(item_id, &step.id, pipeline::NEEDS_INPUT, "handoff", payload);
        }
        let silent: Vec<String> = parts
            .iter()
            .filter(|p| p.state != "submitted")
            .map(|p| {
                format!(
                    "{} {}",
                    p.member,
                    p.why.as_deref().unwrap_or("gave no answer")
                )
            })
            .collect();
        if !silent.is_empty() {
            payload["why"] = json!(silent.join(". "));
            return self.route(
                item_id,
                &step.id,
                pipeline::ATTEMPTS_EXHAUSTED,
                "handoff",
                payload,
            );
        }

        let results: Vec<&str> = parts.iter().map(Part::outcome).collect();
        let result = step
            .combine(&results)
            .ok_or_else(|| {
                anyhow!(
                    "the members of {} answered {}, and its `precedence` doesn't say which wins",
                    step.id,
                    results.join(", ")
                )
            })?
            .to_string();
        payload["result"] = json!(result);
        if result == pipeline::APPROVED
            && let Some(p) = parts.iter().find(|p| template == Some(p.member.as_str()))
            && p.outcome() == pipeline::APPROVED
            && p.answer[FIELD].is_object()
        {
            payload[FIELD] = p.answer[FIELD].clone();
        }
        let said = |field: &str| -> Vec<String> {
            parts
                .iter()
                .filter_map(|p| {
                    let text = p.answer[field].as_str()?.trim();
                    (!text.is_empty()).then(|| format!("{}: {text}", p.member))
                })
                .collect()
        };
        let summary = said("summary");
        if !summary.is_empty() {
            payload["summary"] = json!(summary.join("\n\n"));
        }
        let changes: Vec<String> = parts
            .iter()
            .flat_map(|p| {
                p.answer["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(move |c| format!("{}: {c}", p.member))
            })
            .collect();
        if !changes.is_empty() {
            payload["changes"] = json!(changes);
        }

        self.conn().execute(
            "UPDATE items SET last_reviewed_commit = last_verified_commit WHERE id = ?1",
            [item_id],
        )?;
        // What may go out (`eom:sync@2`) is what every member approved.
        if results.iter().all(|r| *r == pipeline::APPROVED)
            && parts.iter().all(|p| p.commit == item.last_verified_commit)
        {
            self.conn().execute(
                "UPDATE items SET approved_commit = last_verified_commit WHERE id = ?1",
                [item_id],
            )?;
        }
        let kind = if result == pipeline::CHANGES_REQUESTED {
            "changes_requested"
        } else {
            "handoff"
        };
        self.route(item_id, &step.id, &result, kind, payload)
    }
}

/// The question for the person: each member's that asked, then where the
/// others stand, so they can choose rework without asking again later.
fn question(parts: &[Part]) -> String {
    let mut out: Vec<String> = parts
        .iter()
        .filter(|p| p.state == "asked")
        .map(|p| {
            format!(
                "{} asks: {}",
                p.member,
                p.answer["question"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let others: Vec<String> = parts
        .iter()
        .filter(|p| p.state != "asked")
        .map(|p| format!("{} {}", p.member, verb(p.outcome())))
        .collect();
    if !others.is_empty() {
        out.push(format!("Meanwhile, {}.", others.join("; ")));
    }
    out.join("\n\n")
}

fn verb(result: &str) -> String {
    match result {
        pipeline::APPROVED => "approved it".into(),
        pipeline::CHANGES_REQUESTED => "asked for changes".into(),
        pipeline::NEEDS_INPUT => "asked the person a question".into(),
        pipeline::ATTEMPTS_EXHAUSTED => "ended without an answer".into(),
        r => format!("answered `{r}`"),
    }
}

/// Every member's answer in a group's entry, each under its own name, for
/// the next step's brief and the item's history. Empty for any other entry.
pub fn answers_text(payload: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for m in payload["members"].as_array().into_iter().flatten() {
        let role = m["role"]
            .as_str()
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        lines.push(format!(
            "From {}{role}, who {}{}:",
            m["member"].as_str().unwrap_or("a member"),
            verb(m["result"].as_str().unwrap_or_default()),
            if m["kept"] == true {
                " before the item stopped for the person"
            } else {
                ""
            }
        ));
        let answer = &m["answer"];
        for c in answer["changes"].as_array().into_iter().flatten() {
            if let Some(c) = c.as_str() {
                lines.push(format!("- {c}"));
            }
        }
        if let Some(s) = answer["summary"].as_str() {
            lines.push(format!("Their summary: {s}"));
        }
        for k in ["question", "why"] {
            if let Some(s) = m[k].as_str() {
                lines.push(s.to_string());
            }
        }
        // An action of the project's own may answer with other fields.
        for (k, v) in answer.as_object().into_iter().flatten() {
            if matches!(k.as_str(), "result" | "changes" | "summary") || v.is_null() {
                continue;
            }
            match v.as_str() {
                Some(s) => lines.push(format!("{k}: {s}")),
                None => lines.push(format!("{k}: {v}")),
            }
        }
    }
    lines
}

/// What a member's brief says of its place in the group, after its action's
/// own instructions.
pub(crate) fn part_text(step: &Step, member: &str) -> String {
    let others: Vec<&str> = step
        .members()
        .iter()
        .map(|m| m.id.as_str())
        .filter(|m| *m != member)
        .collect();
    let mut out = format!(
        "\n\n## Your part of this step\n\nYou are `{member}`. {} is a group: {} work{} on it at the same time as you, each with an order of their own. Answer for your part only; EO Mini waits for every answer and puts them together. In the item's history, each earlier answer from this group says which of you gave it.",
        step.id,
        others
            .iter()
            .map(|o| format!("`{o}`"))
            .collect::<Vec<_>>()
            .join(", "),
        if others.len() == 1 { "s" } else { "" }
    );
    if let Some(text) = step
        .member(member)
        .and_then(|m| m.instructions.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        out.push_str("\n\n");
        out.push_str(text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_say_whose_they_are() {
        let text = answers_text(&json!({ "members": [
            { "member": "security", "role": "reviewer", "result": "changes_requested",
              "answer": { "result": "changes_requested", "summary": "One hole.", "changes": ["Escape it."] } },
            { "member": "general", "role": "reviewer", "result": "approved", "kept": true,
              "answer": { "result": "approved", "summary": "Fine.", "risk": 2 } },
            { "member": "speed", "role": "reviewer", "result": "needs_input", "question": "How big?" },
        ] }))
        .join("\n");
        assert_eq!(
            text,
            "From security (reviewer), who asked for changes:\n- Escape it.\nTheir summary: One hole.\n\
             From general (reviewer), who approved it before the item stopped for the person:\nTheir summary: Fine.\nrisk: 2\n\
             From speed (reviewer), who asked the person a question:\nHow big?"
        );
        assert!(answers_text(&json!({ "summary": "x" })).is_empty());
    }
}
