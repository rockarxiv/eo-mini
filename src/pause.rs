//! Pausing an item on the person's word.
//!
//! A pause is a durable stop, kept in the store, so it holds across a chat
//! that ends, an `eom mcp` that restarts and every scheduled tick. While an
//! item is paused nothing new starts for it: no order is handed to a worker,
//! no queued job starts (worktree, verify, sync, publish or a PR check), and
//! no driver judges its failures. What is already running finishes: a running
//! job ends and is recorded, and a worker that holds an order may still
//! submit; whatever that routes to waits. Questions for the person are still
//! put to them, and their answer is recorded, but the work it leads to waits
//! too. Resuming lets it all go on from where it is.
//!
//! It is neither a park (which hands an item to the scheduled tick to carry
//! on) nor a cancel (which ends it and cleans up); a paused item can still be
//! cancelled, and its cleanup runs.

use anyhow::{Result, bail};
use rusqlite::params;
use serde_json::{Value, json};

use crate::engine::Engine;

impl Engine {
    /// Pauses an open or blocked item, on the person's words, quoted.
    pub fn pause_item(&self, key: &str, quote: &str, channel: &str) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_pause needs the person's own words, quoted");
        }
        let item = self.item(key)?;
        if item.state == "done" {
            bail!("{key} already ended; there's nothing to pause");
        }
        let now = self.now();
        let paused = self.tx(|| {
            let n = self.conn().execute(
                "UPDATE items SET paused_at = ?1, paused_quote = ?2, updated_at = ?1
                 WHERE id = ?3 AND paused_at IS NULL",
                params![now, quote, item.id],
            )?;
            if n > 0 {
                self.event(
                    Some(item.id),
                    "item_paused",
                    json!({ "quote": quote, "channel": channel }),
                )?;
            }
            Ok(n > 0)
        })?;
        let running = self.running_work(item.id)?;
        let mut rule = format!(
            "Tell the person {key} is paused: nothing new starts for it until they ask to resume it, and then call item_resume with their words."
        );
        if running > 0 {
            rule.push_str(
                " Work already running for it (a job, or a worker you spawned) finishes first, and whatever comes next waits.",
            );
        }
        Ok(json!({
            "status": if paused { "paused" } else { "already_paused" },
            "item": key,
            "running": running,
            "rule": rule,
        }))
    }

    /// Lets a paused item go on, on the person's words, quoted.
    pub fn resume_item(&self, key: &str, quote: &str, channel: &str) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_resume needs the person's own words, quoted");
        }
        let item = self.item(key)?;
        if item.paused_at.is_some() {
            self.refuse_exported(&item)?;
        }
        let now = self.now();
        let resumed = self.tx(|| {
            let n = self.conn().execute(
                "UPDATE items SET paused_at = NULL, paused_quote = NULL, updated_at = ?1
                 WHERE id = ?2 AND paused_at IS NOT NULL",
                params![now, item.id],
            )?;
            if n > 0 {
                self.event(
                    Some(item.id),
                    "item_resumed",
                    json!({ "quote": quote, "channel": channel }),
                )?;
            }
            Ok(n > 0)
        })?;
        if resumed {
            // Start what was held, now rather than at the next round.
            let _ = self.tick();
        }
        Ok(json!({
            "status": if resumed { "resumed" } else { "not_paused" },
            "item": key,
            "rule": if resumed {
                "Call next and follow its answer."
            } else {
                "It wasn't paused. Call next and follow its answer."
            },
        }))
    }

    /// The ids of the items that are paused now.
    pub(crate) fn paused_items(&self) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT id FROM items WHERE paused_at IS NOT NULL")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(rows)
    }

    /// The person's words that paused the item, while it is paused.
    pub(crate) fn paused_quote(&self, item_id: i64) -> Result<Option<String>> {
        Ok(self.conn().query_row(
            "SELECT CASE WHEN paused_at IS NULL THEN NULL ELSE coalesce(paused_quote, '') END
             FROM items WHERE id = ?1",
            [item_id],
            |r| r.get(0),
        )?)
    }

    /// Jobs and worker leases of the item that are under way.
    fn running_work(&self, item_id: i64) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT (SELECT count(*) FROM jobs WHERE item_id = ?1 AND state = 'running')
                  + (SELECT count(*) FROM orders WHERE item_id = ?1 AND state IN ('leased', 'release_pending'))",
            [item_id],
            |r| r.get(0),
        )?)
    }
}
