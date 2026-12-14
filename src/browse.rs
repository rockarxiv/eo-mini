//! Reading many items, or a long history, a page at a time, and a note the
//! person leaves for whoever works an item next (review finding 7).
//!
//! `item_list` filters items by repository, state, outcome, pull request and
//! title or key, newest first, behind a cursor; `item_timeline` gives one
//! item's events a page at a time, newest first, with long values cut, so
//! neither ever answers with more than a host can take. Both only read.
//!
//! `item_note` keeps the person's words, attributed and dated, as an event on
//! the item. Every later brief for the item shows them to the worker. A note
//! is guidance only: it never changes a step, a result or a rule.

use anyhow::{Result, bail};
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::ids;

/// Items or events one page holds by default, and at most.
pub const PAGE_DEFAULT: usize = 20;
pub const PAGE_MAX: usize = 100;
/// The longest string value a timeline event keeps, in characters.
pub const VALUE_MAX: usize = 1000;
/// The most notes a brief shows, newest last.
pub const NOTES_IN_BRIEF: usize = 10;

/// What `item_list` filters on. Every field is optional.
#[derive(Debug, Clone, Default)]
pub struct ItemFilter {
    /// The repository, by its name in the project.
    pub repo: Option<String>,
    /// `open`, `blocked`, `done`, or `active` (open or blocked).
    pub state: Option<String>,
    /// For ended items: `success`, `abandoned` and the like.
    pub outcome: Option<String>,
    /// Only items that have (true) or haven't (false) a pull request.
    pub has_pr: Option<bool>,
    /// Text the key or the title holds, case ignored.
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListedItem {
    pub key: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub paused: bool,
    pub updated_at: String,
}

/// A cursor is an opaque string to callers; here it is the last row id seen.
fn cursor_id(cursor: Option<&str>) -> Result<Option<i64>> {
    match cursor.map(str::trim).filter(|c| !c.is_empty()) {
        None => Ok(None),
        Some(c) => match c.strip_prefix("c").and_then(|n| n.parse::<i64>().ok()) {
            Some(n) => Ok(Some(n)),
            None => bail!("`{c}` isn't a cursor this tool gave; leave cursor out to start again"),
        },
    }
}

fn page(limit: Option<usize>) -> usize {
    limit.unwrap_or(PAGE_DEFAULT).clamp(1, PAGE_MAX)
}

/// Cuts every long string in `v` to `max` characters, saying so.
fn shorten(v: &mut Value, max: usize) {
    match v {
        Value::String(s) if s.chars().count() > max => {
            let cut: String = s.chars().take(max).collect();
            *s = format!("{cut}… (cut; `eom log` has it whole)");
        }
        Value::Array(a) => a.iter_mut().for_each(|x| shorten(x, max)),
        Value::Object(o) => o.values_mut().for_each(|x| shorten(x, max)),
        _ => {}
    }
}

impl Engine {
    /// `item_list`: one page of the project's items, newest first.
    pub fn item_list(
        &self,
        filter: &ItemFilter,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value> {
        let after = cursor_id(cursor)?;
        let limit = page(limit);
        let mut sql = String::from(
            "SELECT id, key, title, repo, state, step, outcome, pr_number, pr_url,
                    paused_at IS NOT NULL, updated_at
             FROM items WHERE 1 = 1",
        );
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let mut arg = |sql: &mut String, clause: &str, v: rusqlite::types::Value| {
            args.push(v);
            sql.push_str(&clause.replace('?', &format!("?{}", args.len())));
        };
        if let Some(a) = after {
            arg(&mut sql, " AND id < ?", a.into());
        }
        if let Some(r) = &filter.repo {
            // An item made before phase 6 has no repository of its own: it is
            // worked in the one a blank name resolves to.
            let legacy = self
                .project
                .repo_ctx(None)
                .map(|c| c.name)
                .unwrap_or_default();
            if legacy == *r {
                arg(
                    &mut sql,
                    " AND (repo = ? OR repo IS NULL)",
                    r.clone().into(),
                );
            } else {
                arg(&mut sql, " AND repo = ?", r.clone().into());
            }
        }
        match filter.state.as_deref() {
            None | Some("any") => {}
            Some("active") => sql.push_str(" AND state IN ('open', 'blocked')"),
            Some(s @ ("open" | "blocked" | "done")) => {
                arg(&mut sql, " AND state = ?", s.to_string().into())
            }
            Some(s) => bail!("state `{s}` isn't one of open, blocked, done, active or any"),
        }
        if let Some(o) = &filter.outcome {
            arg(&mut sql, " AND outcome = ?", o.clone().into());
        }
        match filter.has_pr {
            Some(true) => sql.push_str(" AND pr_number IS NOT NULL"),
            Some(false) => sql.push_str(" AND pr_number IS NULL"),
            None => {}
        }
        if let Some(t) = filter
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let like = format!(
                "%{}%",
                t.to_lowercase()
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            );
            // Both LIKEs take the one argument.
            args.push(like.into());
            let n = args.len();
            sql.push_str(&format!(
                " AND (lower(key) LIKE ?{n} ESCAPE '\\' OR lower(title) LIKE ?{n} ESCAPE '\\')"
            ));
        }
        sql.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
        let mut stmt = self.conn().prepare(&sql)?;
        let mut rows = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    ListedItem {
                        key: r.get(1)?,
                        title: r.get(2)?,
                        repo: r.get(3)?,
                        state: r.get(4)?,
                        step: r.get(5)?,
                        outcome: r.get(6)?,
                        pr_number: r.get(7)?,
                        pr_url: r.get(8)?,
                        paused: r.get(9)?,
                        updated_at: ids::format_ms(r.get(10)?),
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = more.then(|| format!("c{}", rows.last().map(|(id, _)| *id).unwrap_or(0)));
        let items: Vec<ListedItem> = rows.into_iter().map(|(_, i)| i).collect();
        Ok(json!({
            "items": items,
            "next_cursor": next,
            "rule": if more {
                "There are more: call item_list again with next_cursor and the same filters."
            } else {
                "That's all of them."
            },
        }))
    }

    /// `item_timeline`: one page of an item's events, newest first, with
    /// long values cut.
    pub fn item_timeline(
        &self,
        key: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value> {
        let item = self.item(key)?;
        let before = cursor_id(cursor)?.unwrap_or(i64::MAX);
        let limit = page(limit);
        let mut stmt = self.conn().prepare(
            "SELECT id, at, kind, data FROM events
             WHERE item_id = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
        )?;
        let mut rows = stmt
            .query_map(params![item.id, before, (limit + 1) as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = more.then(|| format!("c{}", rows.last().map(|r| r.0).unwrap_or(0)));
        let events: Vec<Value> = rows
            .into_iter()
            .map(|(_, at, kind, data)| {
                let mut data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                shorten(&mut data, VALUE_MAX);
                json!({ "at": ids::format_ms(at), "kind": kind, "data": data })
            })
            .collect();
        Ok(json!({
            "item": item.key,
            "events": events,
            "next_cursor": next,
            "rule": if more {
                "These are the newest. Call item_timeline again with next_cursor for older ones."
            } else {
                "That's the whole history."
            },
        }))
    }

    /// `item_note`: keeps the person's words for whoever works the item next.
    pub fn add_note(&self, key: &str, quote: &str, channel: &str) -> Result<Value> {
        let quote = quote.trim();
        if quote.is_empty() {
            bail!("item_note needs the person's own words, quoted");
        }
        if quote.chars().count() > 4000 {
            bail!("that note is longer than 4000 characters; ask the person to shorten it");
        }
        let item = self.item(key)?;
        if item.state == "done" {
            bail!("{key} already ended; a note would reach no one");
        }
        self.tx(|| {
            self.event(
                Some(item.id),
                "person_note",
                json!({ "note": quote, "channel": channel }),
            )
        })?;
        Ok(json!({
            "status": "noted",
            "item": key,
            "rule": "Tell the person the next worker on this item will see their note. It guides the work; it doesn't change the item's step or answer any question.",
        }))
    }

    /// The person's notes on an item, oldest first, the last few.
    pub(crate) fn person_notes(&self, item_id: i64) -> Result<Vec<Value>> {
        let mut stmt = self.conn().prepare(
            "SELECT at, data FROM events WHERE item_id = ?1 AND kind = 'person_note'
             ORDER BY id DESC LIMIT ?2",
        )?;
        let mut notes = stmt
            .query_map(params![item_id, NOTES_IN_BRIEF as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(at, d)| {
                let d: Value = serde_json::from_str(&d).unwrap_or(Value::Null);
                json!({ "at": ids::format_ms(at), "note": d["note"], "via": d["channel"] })
            })
            .collect::<Vec<_>>();
        notes.reverse();
        Ok(notes)
    }
}
