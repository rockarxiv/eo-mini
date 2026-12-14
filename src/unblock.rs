//! Starting an item whose blocker ended without success, on the person's
//! word (review finding 9).
//!
//! An item made with `blocked_by` starts by itself only when every blocker
//! succeeded. When one ended any other way, the person decides: a pipeline
//! with a person step asks them there (`retry` starts it anyway), and a
//! pipeline without one holds the item, `blocked`, until `item_unblock`
//! with their words. Either way its rules are taken again from the base
//! branch and checked like a new item's before it starts.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::engine::Engine;

impl Engine {
    /// The blockers of `item_id` that ended without success, by key.
    pub(crate) fn failed_blockers(&self, item_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT bi.key FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
             WHERE b.item_id = ?1 AND bi.state = 'done' AND bi.outcome != 'success'
             ORDER BY bi.id",
        )?;
        let rows = stmt.query_map([item_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// For a blocked item whose blockers have all ended, the ones that ended
    /// without success: what it is held on. Empty while any is still open.
    pub(crate) fn held_on(&self, item_id: i64) -> Result<Vec<String>> {
        let open: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
             WHERE b.item_id = ?1 AND bi.state != 'done')",
            [item_id],
            |r| r.get(0),
        )?;
        if open {
            return Ok(Vec::new());
        }
        self.failed_blockers(item_id)
    }

    /// Starts a blocked item anyway, on the person's words, quoted.
    pub fn unblock_item(&self, key: &str, quote: &str, channel: &str) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_unblock needs the person's own words, quoted");
        }
        let item = self.item(key)?;
        if item.state != "blocked" {
            bail!("{key} isn't waiting on other items; it's {}", item.state);
        }
        let open: Vec<String> = {
            let mut stmt = self.conn().prepare(
                "SELECT bi.key FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
                 WHERE b.item_id = ?1 AND bi.state != 'done' ORDER BY bi.id",
            )?;
            let rows = stmt.query_map([item.id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !open.is_empty() {
            bail!(
                "{key} still waits on {}, which hasn't ended; it starts by itself once that succeeds",
                open.join(", ")
            );
        }
        let failed = self.failed_blockers(item.id)?;
        self.tx(|| {
            let item = self.item(key)?;
            if item.state != "blocked" {
                return Ok(());
            }
            self.start_blocked(
                &item,
                &failed,
                Some(json!({ "quote": quote, "channel": channel })),
            )
        })?;
        let _ = self.tick();
        let item = self.item(key)?;
        Ok(json!({
            "status": "started",
            "item": key,
            "step": item.step,
            "rule": "Tell the person it has started anyway, then call next.",
        }))
    }
}
