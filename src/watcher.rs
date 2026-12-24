//! The watcher driver (plan §7, §11): the Codex app's scheduled tick, which
//! calls `poll` every 10 minutes and, when there's work, `next` with
//! `driver: "watcher"`. It carries on items whose owner's chat is gone, and
//! items a chat parked for it, without taking them over; it never asks the
//! person, but puts a pending decision at the end of its reply.
//!
//! EO Mini can't see whether a tick's reply reached the person: the tick may
//! stop before it writes it. So a decision a tick took is only *offered*,
//! never counted as delivered, and while it's unanswered a later tick offers
//! it again: an hour after the first offer, then after twice as long each
//! time, at most a day apart. The person's answer is what settles it.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::{ids, proc};

/// The claim a tick holds while it works, so two ticks never overlap.
pub const CLAIM: &str = "watcher";
/// How long a tick's claim lasts without a call from it. A tick that held
/// it this recently also counts as working on what it leased.
pub const CLAIM_MS: i64 = 20 * 60 * 1000;

pub const BUSY_RULE: &str = "Another scheduled tick is working on this project. Stop here.";
pub const NO_WORK_RULE: &str = "No work for the scheduled tick. Stop here.";
pub const WAITING_RULE: &str = "Nothing for the scheduled tick on this item now. Stop here.";
pub const IDLE_RULE: &str = "Nothing for the scheduled tick. Stop here.";

/// What `poll` found for the scheduled tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PollState {
    /// Nothing to do, and the round's checks ran.
    Idle,
    /// Another tick is working on the project.
    Busy,
    /// Workers to spawn or questions to offer.
    Work,
    /// The round's checks failed: the project isn't known to be idle.
    Degraded,
}

/// The rule for a round whose checks failed: the person hears about it in
/// the tick's reply, never a quiet "no work".
pub fn degraded_rule(error: &str, work: bool) -> String {
    let mut rule = format!(
        "EO Mini couldn't run this round's checks: {error}. End your reply by telling the person this, and that `eom doctor` in the repository shows more."
    );
    if work {
        rule.push_str(
            " There is also work: call next with driver watcher and follow its answer first.",
        );
    }
    rule
}

/// How long after a tick offered a decision a later tick offers it again,
/// when it's still unanswered; doubled after each offer, up to `REOFFER_MAX_MS`.
pub const REOFFER_FIRST_MS: i64 = 60 * 60 * 1000;
pub const REOFFER_MAX_MS: i64 = 24 * 60 * 60 * 1000;

/// When a decision offered `offers` times, last at `last`, is due again.
/// Never offered: now.
pub fn next_offer_at(last: Option<i64>, offers: i64) -> Option<i64> {
    let last = last?;
    let doublings = (offers.max(1) - 1).min(16) as u32;
    let wait = REOFFER_FIRST_MS
        .saturating_mul(1_i64 << doublings)
        .min(REOFFER_MAX_MS);
    Some(last + wait)
}

/// Whether a decision is due to be put in a tick's reply now.
pub fn offer_due(last: Option<i64>, offers: i64, now: i64) -> bool {
    next_offer_at(last, offers).is_none_or(|at| at <= now)
}

impl Engine {
    /// The watcher driver of this `eom mcp` process: one per process, ending
    /// when it does, so a tick's leases end with its chat's server.
    pub fn register_watcher(&self) -> Result<String> {
        let now = self.now();
        let pid = proc::me();
        let start = proc::start_time(pid);
        self.tx(|| {
            if let Some(id) = self
                .conn()
                .query_row(
                    "SELECT id FROM drivers WHERE kind = 'watcher' AND pid = ?1
                        AND pid_start_time IS ?2 AND ended_at IS NULL",
                    params![pid as i64, start],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                self.conn().execute(
                    "UPDATE drivers SET last_seen_at = ?1 WHERE id = ?2",
                    params![now, id],
                )?;
                return Ok(id);
            }
            let id = ids::random_id("dw_", 10);
            self.conn().execute(
                "INSERT INTO drivers (id, kind, host, pid, pid_start_time, created_at, last_seen_at)
                 VALUES (?1, 'watcher', 'scheduled tick', ?2, ?3, ?4, ?4)",
                params![id, pid as i64, start, now],
            )?;
            self.event(
                None,
                "driver_started",
                json!({ "driver": id, "kind": "watcher", "pid": pid }),
            )?;
            Ok(id)
        })
    }

    pub fn is_watcher(&self, driver: &str) -> Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT kind FROM drivers WHERE id = ?1", [driver], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .is_some_and(|k| k == "watcher"))
    }

    /// The tick that holds the claim now, if it isn't `me`.
    pub(crate) fn watcher_claim_holder(
        &self,
        me: Option<&str>,
        now: i64,
    ) -> Result<Option<String>> {
        let row: Option<(String, i64)> = self
            .conn()
            .query_row(
                "SELECT holder, expires_at FROM claims WHERE name = ?1",
                [CLAIM],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((h, exp)) if Some(h.as_str()) != me && exp > now && self.driver_alive(&h)? => {
                Some(h)
            }
            _ => None,
        })
    }

    /// Takes or renews the claim for `driver`. False when another live tick holds it.
    pub(crate) fn take_watcher_claim(&self, driver: &str, now: i64) -> Result<bool> {
        if self.watcher_claim_holder(Some(driver), now)?.is_some() {
            return Ok(false);
        }
        self.conn().execute(
            "INSERT INTO claims (name, holder, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET holder = excluded.holder, expires_at = excluded.expires_at",
            params![CLAIM, driver, now + CLAIM_MS],
        )?;
        Ok(true)
    }

    /// The open items the watcher may work on: those whose owner's session is
    /// gone (or that have none), and those parked for it.
    pub(crate) fn watcher_scope(&self) -> Result<Vec<i64>> {
        let rows: Vec<(i64, Option<String>, Option<i64>)> = {
            let mut stmt = self.conn().prepare(
                "SELECT id, owner_driver_id, watcher_parked_at FROM items
                 WHERE state IN ('open', 'blocked') ORDER BY id",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut scope = Vec::new();
        for (id, owner, parked) in rows {
            let ours = parked.is_some()
                || match &owner {
                    None => true,
                    Some(o) => !self.driver_alive(o)?,
                };
            if ours {
                scope.push(id);
            }
        }
        Ok(scope)
    }

    /// A live watcher's lease on one of the item's orders, if there is one.
    pub(crate) fn watcher_lease(&self, item_id: i64) -> Result<Option<String>> {
        let holders: Vec<String> = {
            let mut stmt = self.conn().prepare(
                "SELECT l.driver_id FROM leases l
                 JOIN orders o ON o.id = l.order_id AND o.generation = l.generation
                 JOIN drivers d ON d.id = l.driver_id
                 WHERE o.item_id = ?1 AND l.ended_at IS NULL AND d.kind = 'watcher'",
            )?;
            stmt.query_map([item_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for h in holders {
            if self.driver_alive(&h)? {
                return Ok(Some(h));
            }
        }
        Ok(None)
    }

    /// Parks `key` for the scheduled tick, on the person's words. The item
    /// keeps its owner; the owner takes it back with `next(item)`.
    pub fn park_for_watcher(&self, driver: Option<&str>, key: &str, quote: &str) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_park needs the person's own words, quoted");
        }
        let now = self.now();
        let item = self.item(key)?;
        if item.state == "done" {
            bail!("{key} already ended; there's nothing to park");
        }
        self.tx(|| {
            self.conn().execute(
                "UPDATE items SET watcher_parked_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![now, item.id],
            )?;
            self.event(
                Some(item.id),
                "parked_for_watcher",
                json!({ "driver": driver, "quote": quote }),
            )
        })?;
        let mut rule = format!(
            "Tell the person the scheduled tick will carry {key} on. Don't call next for it here; if they want it back in this chat, call next with item {key}."
        );
        if !self.tick_seen(now)? {
            rule.push_str(" No scheduled tick has called poll in this project in the last hour, so tell them to run $eom-setup to create one.");
        }
        Ok(json!({ "status": "parked", "item": key, "rule": rule }))
    }

    /// Whether a scheduled tick has called `poll` in the last hour.
    fn tick_seen(&self, now: i64) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT count(*) FROM host_runs WHERE last_call_at > ?1 AND tools LIKE '%\"poll\"%'",
            [now - 3_600_000],
            |r| r.get::<_, i64>(0),
        )? > 0)
    }

    /// Clears the park of an item its owner takes back.
    pub(crate) fn unpark(&self, item_id: i64, driver: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE items SET watcher_parked_at = NULL WHERE id = ?1 AND watcher_parked_at IS NOT NULL",
            [item_id],
        )?;
        if n > 0 {
            self.event(Some(item_id), "unparked", json!({ "driver": driver }))?;
        }
        Ok(())
    }

    /// One round for the scheduled tick: runs due checks and jobs, then says
    /// whether there's work for it. Never waits, and takes no claim.
    pub fn poll_for_watcher(&self) -> Result<Value> {
        let ticked = self.tick();
        let now = self.now();
        let mut out = json!({ "contract": crate::contract::CONTRACT });
        let tick_error = ticked.as_ref().err().map(|e| format!("{e:#}"));
        if let Some(e) = &tick_error {
            out["tick_error"] = json!(e);
        }
        if self.watcher_claim_holder(None, now)?.is_some_and(|h| {
            // A tick in this same process holds it: that's us, not another.
            !self.is_watcher_of_this_process(&h)
        }) {
            out["work"] = json!(false);
            out["busy"] = json!(true);
            out["state"] = json!(PollState::Busy);
            out["rule"] = json!(BUSY_RULE);
            return Ok(out);
        }
        let mut items = Vec::new();
        let mut paused = self.paused_items()?;
        paused.extend(self.restoring_items()?);
        for id in self.watcher_scope()? {
            let key: String =
                self.conn()
                    .query_row("SELECT key FROM items WHERE id = ?1", [id], |r| r.get(0))?;
            let open: i64 = self.conn().query_row(
                "SELECT count(*) FROM orders WHERE item_id = ?1 AND state = 'open'",
                [id],
                |r| r.get(0),
            )?;
            let due = self
                .open_decisions_of(id, now)?
                .iter()
                .any(|d| d["offer_now"] == true);
            if open > 0 && !paused.contains(&id) {
                items.push(json!({ "item": key, "why": "a worker to spawn" }));
            } else if due {
                items.push(json!({ "item": key, "why": "a question for the person" }));
            }
        }
        let work = !items.is_empty();
        out["work"] = json!(work);
        out["items"] = Value::Array(items);
        out["open_decisions"] = json!(self.watcher_open_decisions(now)?);
        let (state, rule) = match (&tick_error, work) {
            (Some(e), _) => (PollState::Degraded, degraded_rule(e, work)),
            (None, true) => (
                PollState::Work,
                "Call next with driver watcher and follow its answer.".to_string(),
            ),
            (None, false) => (PollState::Idle, NO_WORK_RULE.to_string()),
        };
        out["state"] = json!(state);
        out["rule"] = json!(rule);
        Ok(out)
    }

    fn is_watcher_of_this_process(&self, driver: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT pid FROM drivers WHERE id = ?1 AND kind = 'watcher'",
                [driver],
                |r| r.get::<_, i64>(0),
            )
            .is_ok_and(|pid| pid == proc::me() as i64)
    }

    /// Offers a decision to a tick for its reply, when it's due: never
    /// offered, or last offered long enough ago (`next_offer_at`). True when
    /// the tick should put it in its reply now. This records the offer, not
    /// a delivery: the decision stays open, and is offered again later,
    /// until the person answers it.
    pub(crate) fn offer_to_watcher(&self, decision: &str, now: i64) -> Result<bool> {
        let (last, offers): (Option<i64>, i64) = self.conn().query_row(
            "SELECT watcher_reported_at, watcher_offers FROM decisions WHERE id = ?1",
            [decision],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if !offer_due(last, offers, now) {
            return Ok(false);
        }
        let changed = self.conn().execute(
            "UPDATE decisions SET watcher_reported_at = ?1, watcher_offers = watcher_offers + 1
             WHERE id = ?2 AND watcher_reported_at IS ?3 AND state IN ('pending', 'relayed')",
            params![now, decision, last],
        )?;
        if changed > 0 {
            let item: Option<i64> = self
                .conn()
                .query_row(
                    "SELECT item_id FROM decisions WHERE id = ?1",
                    [decision],
                    |r| r.get(0),
                )
                .optional()?;
            self.event(
                item,
                "decision_offered_to_watcher",
                json!({ "decision": decision, "offer": offers + 1, "next_offer_at": next_offer_at(Some(now), offers + 1).map(ids::format_ms) }),
            )?;
        }
        Ok(changed > 0)
    }

    /// Every unanswered decision on one item, as the scheduled tick sees it.
    pub(crate) fn open_decisions_of(&self, item_id: i64, now: i64) -> Result<Vec<Value>> {
        self.open_decisions_where("d.item_id = ?1", item_id, now)
    }

    /// Every unanswered decision on the items the scheduled tick may work
    /// on: the authoritative list, whether or not a tick offered it yet.
    pub fn watcher_open_decisions(&self, now: i64) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for id in self.watcher_scope()? {
            out.extend(self.open_decisions_of(id, now)?);
        }
        Ok(out)
    }

    fn open_decisions_where(&self, cond: &str, arg: i64, now: i64) -> Result<Vec<Value>> {
        let mut stmt = self.conn().prepare(&format!(
            "SELECT d.id, i.key, d.question, d.results, d.worker_question,
                    d.watcher_reported_at, d.watcher_offers
             FROM decisions d JOIN items i ON i.id = d.item_id
             WHERE d.state IN ('pending', 'relayed') AND {cond} AND NOT {}
             ORDER BY d.created_at",
            crate::transfer::EXPORTED
        ))?;
        let rows = stmt.query_map([arg], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, key, question, results, worker_question, last, offers) = row?;
            let results = serde_json::from_str::<Value>(&results).unwrap_or(Value::Null);
            let command = decide_command(&id, &results, worker_question.is_some());
            out.push(json!({
                "decision_id": id,
                "item": key,
                "question": question,
                "results": results,
                "command": command,
                "offers": offers,
                "last_offered_at": last.map(ids::format_ms),
                "next_offer_at": next_offer_at(last, offers).map(ids::format_ms),
                "offer_now": offer_due(last, offers, now),
            }));
        }
        Ok(out)
    }
}

/// The command the person can run to answer a decision from a terminal.
pub fn decide_command(decision: &str, results: &Value, worker_question: bool) -> String {
    let choices = results
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default();
    let mut cmd = format!("eom decide {decision} <{choices}>");
    if worker_question {
        cmd.push_str(" --answer \"<your answer>\"");
    } else if choices.split('|').any(|c| c == "revise") {
        // `revise` sends a plan back with what to change, so it needs words.
        cmd.push_str(" [--answer \"<what to change, with revise>\"]");
    }
    cmd
}

impl crate::store::Store {
    /// When each `eom mcp` that a scheduled tick used first called `poll`,
    /// newest first: one per tick, as far as EO Mini can tell.
    pub fn watcher_ticks(&self, limit: usize) -> Result<Vec<i64>> {
        let mut stmt = self.conn().prepare(
            "SELECT first_call_at FROM host_runs
             WHERE tools LIKE '%\"poll\"%' AND first_call_at IS NOT NULL
             ORDER BY first_call_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// What `eom doctor` says of the scheduled ticks, from `watcher_ticks`.
/// None when no tick has run. The bool is whether the last one is recent.
pub fn describe_ticks(ticks: &[i64], now: i64) -> Option<(String, bool)> {
    let last = *ticks.first()?;
    let ago = match (now - last + 30_000) / 60_000 {
        0 => "just now".to_string(),
        1 => "1 minute ago".to_string(),
        n => format!("{n} minutes ago"),
    };
    let mut line = format!("The last scheduled tick ran {ago}");
    if ticks.len() > 1 {
        let mut gaps: Vec<i64> = ticks.windows(2).map(|w| w[0] - w[1]).collect();
        gaps.sort_unstable();
        let every = match (gaps[gaps.len() / 2] + 30_000) / 60_000 {
            0 => "less than a minute apart".to_string(),
            1 => "about a minute apart".to_string(),
            n => format!("about {n} minutes apart"),
        };
        line.push_str(&format!("; the last {} ran {every}", ticks.len()));
    }
    Some((line, now - last <= 30 * 60 * 1000))
}
