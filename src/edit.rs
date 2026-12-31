//! Changing an item after it was filed, on the person's word (EO's
//! `item_update`).
//!
//! What may change depends on how far the item has got:
//!
//! - Its **title and body**, what the work is, while it hasn't ended, isn't
//!   in review and no worker holds an order on it. A worker that holds one
//!   would be judged against text it never saw, and so would a review that's
//!   under way; once the order is answered or the review is over, the edit
//!   goes through, and every later brief shows the new text with the
//!   person's words.
//! - **What it waits for** (`blocked_by`, and the step each blocker must
//!   reach), its **branch name or ticket**, and its **own base branch**, only
//!   while it is still waiting to start. Blockers hold an item only until it
//!   starts, and its branch and base are used when it starts, so once it has
//!   a worktree they are part of its history. Whether it stacks on a blocker
//!   is worked out when it starts, from what it waits for then.
//!
//! - Its **test profiles**, the tests its checks and its implementer run,
//!   until it ends: the next check and the next brief use them.
//!
//! - The **checks it ignores** on its pull request (`crate::ignore_checks`),
//!   until it ends: an item one of them already sent back goes back to its
//!   PR watch, unless a worker is on it.
//!
//! - **Who reviews its pull request** (`crate::item_reviewers`), until it
//!   ends: they are asked once its checks pass, also when others were asked
//!   before.
//!
//! The whole change is checked before anything is written: an item that
//! isn't there, the item itself as its own blocker, a blocker to remove that
//! isn't one, a loop of items waiting on each other, a step the blocker's
//! pipeline doesn't have, a branch git won't take or that clashes, or a base
//! branch that isn't there refuses all of it. It is logged once, with the
//! person's words, as `item_edited`; a blocked item that no longer waits for
//! anything starts at once.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::branches::{Wanted, branch_commit, check_name, clash};
use crate::engine::{Engine, Item};
use crate::ignore_checks::Moved;
use crate::item_reviewers::Heeded;
use crate::pipeline::Kind;

/// How many of an item's edits a brief shows.
const EDITS_IN_BRIEF: i64 = 10;

/// What `item_update` takes. A field left out stays as it is.
#[derive(Debug, Clone, Default)]
pub struct ItemEdit {
    pub title: Option<String>,
    pub body: Option<String>,
    /// Blockers to add, by key; a key the item already waits on changes
    /// what it waits for to what `blocker_steps` says.
    pub add_blocked_by: Vec<String>,
    /// For keys in `add_blocked_by`: the step of that item to wait for.
    /// None: wait until it finishes.
    pub blocker_steps: BTreeMap<String, String>,
    pub remove_blocked_by: Vec<String>,
    /// The branch's whole name; empty goes back to `<prefix>/<KEY>`.
    pub branch: Option<String>,
    /// An outside ticket: the branch becomes `<prefix>/<ticket>`; empty goes
    /// back to `<prefix>/<KEY>`.
    pub ticket: Option<String>,
    /// The item's own base branch; empty goes back to the repository's.
    pub base_branch: Option<String>,
    /// The test profiles its checks and implementer run; empty goes back
    /// to the whole suite.
    pub test_profiles: Option<Vec<String>>,
    /// The PR's checks it ignores, by name, in full; empty ignores none.
    pub ignore_checks: Option<Vec<String>>,
    /// Who reviews its PR in place of the repository's reviewers, in full;
    /// `none` for nobody, empty goes back to the repository's.
    pub reviewers: Option<Vec<String>>,
    /// Files to attach (`crate::attachments`), already read. Like the title
    /// and body, they are what the item asks for.
    pub add_attachments: Vec<crate::attachments::NewAttachment>,
}

impl ItemEdit {
    fn content(&self) -> bool {
        self.title.is_some() || self.body.is_some() || !self.add_attachments.is_empty()
    }

    fn blockers(&self) -> bool {
        !self.add_blocked_by.is_empty() || !self.remove_blocked_by.is_empty()
    }

    fn branch_name(&self) -> bool {
        self.branch.is_some() || self.ticket.is_some()
    }
}

/// A blocker as the item will have it: who, and the step it waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Gate {
    id: i64,
    key: String,
    step: Option<String>,
}

impl Gate {
    fn text(&self) -> String {
        match &self.step {
            Some(s) => format!("{} to reach {s}", self.key),
            None => format!("{} to finish", self.key),
        }
    }
}

impl Engine {
    /// Changes an item, on the person's words, quoted. Answers what changed
    /// and what the item waits on now.
    pub fn edit_item(
        &self,
        key: &str,
        edit: &ItemEdit,
        quote: &str,
        channel: &str,
    ) -> Result<Value> {
        let quote = quote.trim();
        if quote.is_empty() {
            bail!("item_update needs the person's own words asking for the change, quoted");
        }
        if !edit.content()
            && !edit.blockers()
            && !edit.branch_name()
            && edit.base_branch.is_none()
            && edit.test_profiles.is_none()
            && edit.ignore_checks.is_none()
            && edit.reviewers.is_none()
        {
            bail!(
                "say what to change: title, body, add_attachments, add_blocked_by, remove_blocked_by, branch, ticket, base_branch, test_profiles, ignore_checks or reviewers"
            );
        }
        let item = self.item(key)?;
        let key = item.key.clone();
        if item.state == "done" {
            bail!(
                "{key} already ended, so it can't change; file a new item for the work that's left"
            );
        }

        // What the work is.
        let title = match &edit.title {
            Some(t) => {
                let t = t.trim();
                if t.is_empty() {
                    bail!("the title can't be empty; leave title out to keep it");
                }
                if t.chars().count() > 200 || t.contains('\n') {
                    bail!(
                        "the title must be one line of at most 200 characters; put the rest in the body"
                    );
                }
                (t != item.title).then(|| t.to_string())
            }
            None => None,
        };
        let body = edit.body.clone().filter(|b| *b != item.body);
        let files = !edit.add_attachments.is_empty();
        if files {
            crate::attachments::check_new(&edit.add_attachments, &self.attachment_names(item.id)?)?;
        }
        if title.is_some() || body.is_some() || files {
            self.check_content_editable(&item)?;
        }

        // What it waits for, its branch and its base: only before it starts.
        let started = |what: &str| -> anyhow::Error {
            anyhow!(
                "{key} has started already{}, so {what} can't change any more: that's set only while an item waits to start. Leave a note for its worker with item_note, or cancel it and file a new item",
                item.step
                    .as_deref()
                    .map(|s| format!(" (it's on {s})"))
                    .unwrap_or_default()
            )
        };
        if edit.blockers() && item.state != "blocked" {
            return Err(started("what it waits for"));
        }
        if edit.branch_name() && item.state != "blocked" {
            return Err(started("its branch"));
        }
        if edit.base_branch.is_some() && item.state != "blocked" {
            return Err(started("its base branch"));
        }

        let before = self.gate_list(item.id)?;
        let gates = if edit.blockers() {
            self.new_gates(&item, &before, edit)?
        } else {
            before.clone()
        };

        let repo_needed = edit.branch_name() || edit.base_branch.is_some();
        let ctx = if repo_needed {
            Some(self.item_repo(&item)?)
        } else {
            None
        };

        let branch = match (&ctx, edit.branch_name()) {
            (Some(ctx), true) => {
                let wanted = Wanted::from_params(edit.branch.as_deref(), edit.ticket.as_deref())?;
                let prefix = self.branch_prefix(ctx)?;
                let name = wanted.name(&prefix.value, &key);
                if Some(name.as_str()) != item.branch.as_deref()
                    || wanted.ticket() != item.ticket.as_deref()
                {
                    let top = ctx.top();
                    if Some(name.as_str()) != item.branch.as_deref()
                        && let Some(why) = clash(&top, &name, wanted.chosen())
                    {
                        bail!("{why}");
                    }
                    let taken: Option<String> = self
                        .conn()
                        .query_row(
                            "SELECT key FROM items WHERE branch = ?1 AND state != 'done'
                                 AND COALESCE(repo, '') = ?2 AND id != ?3",
                            params![name, item.repo.clone().unwrap_or_default(), item.id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(other) = taken {
                        bail!(
                            "{other} is already worked on the branch {name}; give {key} another branch or ticket"
                        );
                    }
                    Some((name, wanted.ticket().map(str::to_string)))
                } else {
                    None
                }
            }
            _ => None,
        };

        let base = match (&ctx, &edit.base_branch) {
            (Some(ctx), Some(b)) => {
                let b = b.trim();
                let wanted = if b.is_empty() {
                    None
                } else {
                    check_name(b)?;
                    let in_repo = if ctx.name.is_empty() {
                        String::new()
                    } else {
                        format!(" in the repository {}", ctx.name)
                    };
                    if branch_commit(&ctx.top(), b).is_none() {
                        bail!(
                            "the base branch {b} isn't a branch{in_repo}, here or on origin; fetch it or give another"
                        );
                    }
                    Some(b.to_string())
                };
                (wanted != item.base_branch).then_some(wanted)
            }
            _ => None,
        };

        // Its test profiles: any time before it ends; the next check and
        // the next brief use them.
        let profiles = match &edit.test_profiles {
            Some(asked) => {
                let defined = self.item_rules(&item)?.rules.config()?.test_profiles;
                let picked = crate::profiles::choose(asked, &defined)?;
                (picked != item.test_profiles).then_some(picked)
            }
            None => None,
        };

        // The checks it ignores: any time before it ends.
        let ignored = match &edit.ignore_checks {
            Some(asked) => {
                let names = crate::ignore_checks::choose(asked)?;
                (names != item.ignore_checks).then_some(names)
            }
            None => None,
        };
        // Who reviews its pull request: any time before it ends.
        let reviewers = match &edit.reviewers {
            Some(asked) => {
                let own = crate::item_reviewers::choose(asked)?;
                (own != item.reviewers).then_some(own)
            }
            None => None,
        };
        // Whether its worktree holds nothing beyond the last verified
        // commit, so it can leave a worker's step without one.
        let clean = ignored.is_none()
            || self
                .no_change_refusal(&item)
                .is_ok_and(|refusal| refusal.is_none());

        // An item starts from one branch: at most one blocker it waits on
        // for a step can be the one it stacks on.
        if gates != before || base.is_some() {
            let own_base = match &base {
                Some(b) => b.clone(),
                None => item.base_branch.clone(),
            };
            let with_items = gates
                .iter()
                .map(|g| Ok((self.item_by_id(g.id)?, g.step.clone())))
                .collect::<Result<Vec<(Item, Option<String>)>>>()?;
            self.stack_candidate(item.repo.as_deref(), own_base.as_deref(), &with_items)?;
        }

        let mut changes = serde_json::Map::new();
        if let Some(t) = &title {
            changes.insert("title".into(), json!({ "from": item.title, "to": t }));
        }
        if let Some(b) = &body {
            changes.insert("body".into(), json!({ "from": item.body, "to": b }));
        }
        if files {
            // Replaced by what was written, with ids, once it is.
            changes.insert(
                "attachments".into(),
                json!({ "added": edit.add_attachments.iter().map(|f| f.name.trim()).collect::<Vec<_>>() }),
            );
        }
        if gates != before {
            let added: Vec<String> = gates
                .iter()
                .filter(|g| !before.iter().any(|b| b.id == g.id))
                .map(Gate::text)
                .collect();
            let removed: Vec<String> = before
                .iter()
                .filter(|b| !gates.iter().any(|g| g.id == b.id))
                .map(|b| b.key.clone())
                .collect();
            let changed: Vec<String> = gates
                .iter()
                .filter(|g| before.iter().any(|b| b.id == g.id && b.step != g.step))
                .map(Gate::text)
                .collect();
            changes.insert(
                "blocked_by".into(),
                json!({
                    "added": added,
                    "removed": removed,
                    "changed": changed,
                    "now": gates.iter().map(Gate::text).collect::<Vec<_>>(),
                }),
            );
        }
        if let Some((name, ticket)) = &branch {
            changes.insert(
                "branch".into(),
                json!({ "from": item.branch, "to": name, "ticket": ticket }),
            );
        }
        if let Some(b) = &base {
            changes.insert(
                "base_branch".into(),
                json!({ "from": item.base_branch, "to": b }),
            );
        }
        if let Some(p) = &profiles {
            let text = |p: &Option<Vec<String>>| match p {
                Some(p) => json!(p),
                None => json!([crate::profiles::ALL]),
            };
            changes.insert(
                "test_profiles".into(),
                json!({ "from": text(&item.test_profiles), "to": text(p) }),
            );
        }
        if let Some(names) = &ignored {
            changes.insert(
                "ignore_checks".into(),
                json!({ "from": item.ignore_checks, "to": names }),
            );
        }
        if let Some(own) = &reviewers {
            let text = crate::item_reviewers::shown;
            changes.insert(
                "reviewers".into(),
                json!({ "from": text(item.reviewers.as_ref()), "to": text(own.as_ref()) }),
            );
        }
        if changes.is_empty() {
            return Ok(json!({
                "status": "unchanged",
                "item": key,
                "waiting_on": self.waiting_on(&item)?,
                "rule": "Nothing differed from what the item already has, so nothing was written. Tell the person it already reads that way.",
            }));
        }
        let changed_fields: Vec<String> = changes.keys().cloned().collect();

        let (moved, heeded) = self.tx(|| {
            // Checked again under the write lock: a worker may have taken
            // an order, or the item may have started, since the checks above.
            let now_item = self.item_by_id(item.id)?;
            if now_item.state == "done" {
                bail!("{key} ended meanwhile, so nothing changed");
            }
            if title.is_some() || body.is_some() || files {
                self.check_content_editable(&now_item)?;
            }
            if (gates != before || branch.is_some() || base.is_some())
                && now_item.state != "blocked"
            {
                bail!("{key} started meanwhile, so nothing changed; what it waits for, its branch and its base are set once it starts");
            }
            let now = self.now();
            if let Some(t) = &title {
                self.conn().execute(
                    "UPDATE items SET title = ?1 WHERE id = ?2",
                    params![t, item.id],
                )?;
            }
            if let Some(b) = &body {
                self.conn().execute(
                    "UPDATE items SET body = ?1 WHERE id = ?2",
                    params![b, item.id],
                )?;
            }
            if let Some((name, ticket)) = &branch {
                self.conn().execute(
                    "UPDATE items SET branch = ?1, ticket = ?2 WHERE id = ?3",
                    params![name, ticket, item.id],
                )?;
            }
            if let Some(b) = &base {
                self.conn().execute(
                    "UPDATE items SET base_branch = ?1 WHERE id = ?2",
                    params![b, item.id],
                )?;
            }
            if let Some(p) = &profiles {
                self.conn().execute(
                    "UPDATE items SET test_profiles = ?1 WHERE id = ?2",
                    params![p.as_ref().map(|p| json!(p).to_string()), item.id],
                )?;
            }
            if let Some(names) = &ignored {
                self.conn().execute(
                    "UPDATE items SET ignore_checks = ?1 WHERE id = ?2",
                    params![crate::ignore_checks::column(names), item.id],
                )?;
            }
            if let Some(own) = &reviewers {
                self.conn().execute(
                    "UPDATE items SET reviewers = ?1 WHERE id = ?2",
                    params![crate::item_reviewers::column(own.as_ref()), item.id],
                )?;
            }
            if gates != before {
                self.conn()
                    .execute("DELETE FROM item_blockers WHERE item_id = ?1", [item.id])?;
                for g in &gates {
                    self.conn().execute(
                        "INSERT INTO item_blockers (item_id, blocker_id, wait, step) VALUES (?1, ?2, ?3, ?4)",
                        params![
                            item.id,
                            g.id,
                            if g.step.is_some() { "reached" } else { "finished" },
                            g.step
                        ],
                    )?;
                }
            }
            let mut changes = changes.clone();
            if files {
                let added =
                    self.insert_attachments(item.id, &edit.add_attachments, "item_update")?;
                changes.insert("attachments".into(), json!({ "added": added }));
            }
            self.conn().execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![now, item.id],
            )?;
            self.event(
                Some(item.id),
                "item_edited",
                json!({ "changes": changes, "quote": quote, "channel": channel }),
            )?;
            let moved = match &ignored {
                Some(_) => self.heed_ignored(item.id, clean)?,
                None => Moved::No,
            };
            let heeded = match &reviewers {
                Some(_) => self.heed_reviewers(item.id)?,
                None => Heeded::No,
            };
            Ok((moved, heeded))
        })?;

        if matches!(moved, Moved::Back(_)) {
            // As a worker's `no_change` does.
            self.drop_empty_leftovers(&item)?;
        }
        let mut notes: Vec<String> = Vec::new();
        if gates != before
            || matches!(moved, Moved::LooksNow | Moved::Back(_))
            || heeded != Heeded::No
        {
            // A blocked item that no longer waits for anything starts now,
            // and so does a look at the PR, or a request for reviews, that's
            // due.
            if let Err(e) = self.tick() {
                notes.push(format!("It couldn't start yet: {e:#}"));
            }
        }
        let after = self.item(&key)?;
        if after.state == "blocked" && item.state == "blocked" {
            let held = self.held_on(item.id)?;
            if !held.is_empty() {
                notes.push(format!(
                    "{} ended without success, so it's held until the person says to start it anyway (item_unblock) or it's cancelled.",
                    held.join(", ")
                ));
            }
        } else if item.state == "blocked" && after.state != "blocked" {
            notes.push(format!(
                "It no longer waits for anything, so it started{}.",
                after
                    .step
                    .as_deref()
                    .map(|s| format!(" on {s}"))
                    .unwrap_or_default()
            ));
        }
        if files {
            notes.push(
                "Every later brief for it lists the new files, and its workers read them with attachment_read."
                    .into(),
            );
        }
        if (title.is_some() || body.is_some()) && item.state != "blocked" {
            notes.push(
                "Every later brief for it shows the new text, with the person's words. Work already done isn't redone unless it goes back to a worker."
                    .into(),
            );
            if let Some(n) = after.pr_number {
                notes.push(format!(
                    "Its pull request #{n} keeps the title and description it was opened with; change them on GitHub if they should match."
                ));
            }
        }
        let mut out = json!({
            "status": "edited",
            "item": key,
            "changed": changed_fields,
            "state": after.state,
            "step": after.step,
            "title": after.title,
            "branch": after.branch,
            "waiting_on": self.waiting_on(&after)?,
            "rule": "Tell the person what changed, in a sentence, and what the item waits on now. Then call next if the item started.",
        });
        if let Some(b) = &after.base_branch {
            out["base_branch"] = json!(b);
        }
        if files {
            out["attachments"] = json!(self.attachments(item.id)?);
        }
        if profiles.is_some() {
            out["test_profiles"] = json!(
                after
                    .test_profiles
                    .clone()
                    .unwrap_or_else(|| vec![crate::profiles::ALL.to_string()])
            );
            if item.state != "blocked" {
                notes.push(
                    "Its next check and its implementer's next brief use the new test profiles; checks that already ran stay as they were."
                        .into(),
                );
            }
        }
        if ignored.is_some() {
            out["ignore_checks"] = json!(after.ignore_checks);
            notes.push(if after.ignore_checks.is_empty() {
                "It ignores no check any more: every check on its pull request counts.".into()
            } else {
                crate::ignore_checks::meaning(&after.ignore_checks)
            });
            notes.extend(self.unmatched_note(&after)?);
            match &moved {
                Moved::No => {}
                Moved::LooksNow => {
                    notes.push("EO Mini is looking at its pull request again now.".into())
                }
                Moved::Back(watch) => notes.push(format!(
                    "Only checks it now ignores had sent it back, so it's back at {watch}, watching its pull request, and no worker or answer is needed for that failure."
                )),
                Moved::Held => notes.push(
                    "A worker is already on it because of that failure. Tell the worker, if you can, that the person said to ignore the check: with nothing else to change, it submits no_change."
                        .into(),
                ),
                Moved::Unsaved => notes.push(
                    "It stays where it is, because its worktree holds work that isn't committed yet. The next worker's brief says which checks to ignore."
                        .into(),
                ),
            }
        }
        if reviewers.is_some() {
            out["reviewers"] = crate::item_reviewers::shown(after.reviewers.as_ref());
            notes.extend(self.reviewers_notes(&after, heeded)?);
        }
        if !notes.is_empty() {
            out["notes"] = json!(notes);
        }
        Ok(out)
    }

    /// Refuses a change to what an item is while a worker holds an order on
    /// it or a review of it is under way.
    fn check_content_editable(&self, item: &Item) -> Result<()> {
        let key = &item.key;
        let held: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM orders WHERE item_id = ?1 AND state IN ('leased', 'release_pending'))",
            [item.id],
            |r| r.get(0),
        )?;
        let reviewing = match (&item.step, item.state.as_str()) {
            (Some(s), "open") => self.item_rules(item).ok().is_some_and(|ir| {
                ir.pipeline.step(s).is_some_and(|s| {
                    s.kind() == Some(Kind::Group)
                        || s.action.as_deref() == Some("review")
                        || ir.reviews(s)
                })
            }),
            _ => false,
        };
        if reviewing {
            bail!(
                "{key} is in review (on {}), so what it asks for can't change now: the review would judge work against text the implementer never saw. Try again once the review has answered, or leave a note for whoever works it next with item_note",
                item.step.as_deref().unwrap_or_default()
            );
        }
        if held {
            bail!(
                "a worker holds {key} right now, so what it asks for can't change under it. Try again once the worker has answered, or leave a note for whoever works it next with item_note"
            );
        }
        Ok(())
    }

    /// An item's blockers, by id, with the step each waits for.
    fn gate_list(&self, item_id: i64) -> Result<Vec<Gate>> {
        let mut stmt = self.conn().prepare(
            "SELECT b.blocker_id, bi.key, CASE WHEN b.wait = 'reached' THEN b.step END
             FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
             WHERE b.item_id = ?1 ORDER BY b.blocker_id",
        )?;
        let rows = stmt.query_map([item_id], |r| {
            Ok(Gate {
                id: r.get(0)?,
                key: r.get(1)?,
                step: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The blockers `item` would have after `edit`, checked.
    fn new_gates(&self, item: &Item, before: &[Gate], edit: &ItemEdit) -> Result<Vec<Gate>> {
        let key = &item.key;
        let mut gates: Vec<Gate> = before.to_vec();
        let mut removing: Vec<i64> = Vec::new();
        for k in &edit.remove_blocked_by {
            let k = k.trim();
            if k.is_empty() {
                continue;
            }
            let b = self
                .item(k)
                .map_err(|_| anyhow!("remove_blocked_by names {k}, which isn't an item here"))?;
            if !before.iter().any(|g| g.id == b.id) {
                bail!("{key} doesn't wait for {}, so it can't be removed", b.key);
            }
            removing.push(b.id);
        }
        gates.retain(|g| !removing.contains(&g.id));
        let mut adding: Vec<i64> = Vec::new();
        for k in &edit.add_blocked_by {
            let k = k.trim();
            if k.is_empty() {
                continue;
            }
            let b = self
                .item(k)
                .map_err(|_| anyhow!("add_blocked_by names {k}, which isn't an item here"))?;
            if b.id == item.id {
                bail!("{key} can't wait for itself");
            }
            if removing.contains(&b.id) {
                bail!("{} is both added and removed; give it once", b.key);
            }
            if adding.contains(&b.id) {
                continue;
            }
            adding.push(b.id);
            let step = edit
                .blocker_steps
                .iter()
                .find(|(s, _)| s.trim() == k || s.trim() == b.key)
                .map(|(_, s)| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(step) = &step {
                let steps = self.item_rules(&b)?.pipeline.steps;
                if !steps.iter().any(|s| &s.id == step) {
                    bail!(
                        "{} has no step {step}; its steps are: {}",
                        b.key,
                        steps
                            .iter()
                            .map(|s| s.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
            if let Some(path) = self.waits_on(b.id, item.id)? {
                bail!(
                    "{key} can't wait for {}: {} already waits for {key}, so neither would ever start",
                    b.key,
                    path
                );
            }
            let gate = Gate {
                id: b.id,
                key: b.key.clone(),
                step,
            };
            match gates.iter_mut().find(|g| g.id == b.id) {
                Some(g) => *g = gate,
                None => gates.push(gate),
            }
        }
        for k in edit.blocker_steps.keys() {
            let k = k.trim();
            if !edit.add_blocked_by.iter().any(|a| a.trim() == k)
                && !gates.iter().any(|g| g.key == k)
            {
                bail!("a step to wait for is given for {k}, which isn't in add_blocked_by");
            }
        }
        gates.sort_by_key(|g| g.id);
        Ok(gates)
    }

    /// Whether item `from` waits, directly or through other items, for
    /// `target`: the chain of keys, like "APP-3 (through APP-2)".
    fn waits_on(&self, from: i64, target: i64) -> Result<Option<String>> {
        let mut seen: Vec<i64> = vec![from];
        let mut paths: Vec<(i64, Vec<i64>)> = vec![(from, vec![from])];
        while let Some((at, path)) = paths.pop() {
            let mut stmt = self
                .conn()
                .prepare("SELECT blocker_id FROM item_blockers WHERE item_id = ?1")?;
            let next: Vec<i64> = stmt
                .query_map([at], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for n in next {
                if n == target {
                    let keys = path
                        .iter()
                        .map(|id| self.item_by_id(*id).map(|i| i.key))
                        .collect::<Result<Vec<_>>>()?;
                    let first = keys[0].clone();
                    return Ok(Some(if keys.len() > 1 {
                        format!("{first} (through {})", keys[1..].join(", "))
                    } else {
                        first
                    }));
                }
                if !seen.contains(&n) {
                    seen.push(n);
                    let mut p = path.clone();
                    p.push(n);
                    paths.push((n, p));
                }
            }
        }
        Ok(None)
    }

    /// The person's changes to an item's title or body, oldest first, the
    /// last few, for its briefs.
    pub(crate) fn content_edits(&self, item_id: i64) -> Result<Vec<Value>> {
        let mut stmt = self.conn().prepare(
            "SELECT at, data FROM events WHERE item_id = ?1 AND kind = 'item_edited'
             ORDER BY id DESC",
        )?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut edits: Vec<Value> = rows
            .into_iter()
            .filter_map(|(at, d)| {
                let d: Value = serde_json::from_str(&d).ok()?;
                let fields: Vec<&str> = ["title", "body", "attachments"]
                    .into_iter()
                    .filter(|f| d["changes"].get(*f).is_some())
                    .collect();
                (!fields.is_empty()).then(|| {
                    let mut e = json!({
                        "at": crate::ids::format_ms(at),
                        "changed": fields,
                        "quote": d["quote"],
                    });
                    if let Some(added) = d["changes"]["attachments"]["added"].as_array() {
                        e["files_added"] =
                            json!(added.iter().map(|f| f["name"].clone()).collect::<Vec<_>>());
                    }
                    e
                })
            })
            .take(EDITS_IN_BRIEF as usize)
            .collect();
        edits.reverse();
        Ok(edits)
    }
}
