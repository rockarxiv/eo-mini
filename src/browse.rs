//! Reading many items, or a long history, a page at a time, and a note the
//! person leaves for whoever works an item next (review finding 7).
//!
//! `item_list` (`eom item list` in a terminal) filters items by repository,
//! state, outcome, pull request and text, newest first, behind a cursor. The
//! text is looked for in an item's key, title, description and plan, and a
//! hit in the last two comes with the words around it. `item_timeline` gives
//! one item's events a page at a time, newest first, with long values cut, so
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
/// The longest a hit's excerpt gets, in characters, and how many of them come
/// before the match.
pub const EXCERPT_MAX: usize = 160;
const EXCERPT_BEFORE: usize = 50;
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
    /// Text the key, the title, the description or the plan holds
    /// (`Engine::item_plan`), with case and line breaks ignored.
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
    /// Where the text looked for was found first: `key`, `title`,
    /// `description` or `plan`. Only when there was text to look for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_in: Option<&'static str>,
    /// The words around it, for a hit in the description or the plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// `s` on one line: every run of white space and control characters is one
/// space, so a line break in a description doesn't hide a match and nothing
/// in an excerpt moves a terminal's cursor.
fn one_line(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Small letters, in every script (SQLite's `lower` knows only ASCII), one
/// character at a time so `excerpt` can count back to the original.
fn lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// The words of `text` around the first place it holds `needle`, which is
/// already `one_line` and `lower`; none when it doesn't hold it.
fn excerpt(text: &str, needle: &str) -> Option<String> {
    let text = one_line(text);
    let hit = lower(&text).find(needle)?;
    let chars: Vec<char> = text.chars().collect();
    // The hit counts bytes of the small letters, which can be longer or
    // shorter than the ones they came from.
    let mut seen = 0;
    let at = chars
        .iter()
        .position(|c| {
            seen += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            seen > hit
        })
        .unwrap_or(0);
    let mut from = at.saturating_sub(EXCERPT_BEFORE);
    if from > 0 {
        // Start on a whole word, when one starts before the match.
        from = (from..at).find(|i| chars[i - 1] == ' ').unwrap_or(from);
    }
    let mut to = chars.len().min(from + EXCERPT_MAX);
    if to < chars.len() {
        // End on a whole word too, unless that would cut into the match.
        let end = at + needle.chars().count();
        to = (end..to).rev().find(|i| chars[*i] == ' ').unwrap_or(to);
    }
    Some(format!(
        "{}{}{}",
        if from > 0 { "…" } else { "" },
        chars[from..to].iter().collect::<String>(),
        if to < chars.len() { "…" } else { "" },
    ))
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

/// A page of `item_list` as `eom item list` prints it: a line per item, and
/// under it the words around a hit in its description or plan.
pub fn describe(page: &Value) -> String {
    let text = |v: &Value| v.as_str().map(one_line).unwrap_or_default();
    let mut out = String::new();
    for i in page["items"].as_array().into_iter().flatten() {
        let mut stands = match (i["state"].as_str(), i["outcome"].as_str()) {
            (Some("done"), Some(o)) => format!("done ({o})"),
            (Some("open"), _) => match i["step"].as_str() {
                Some(step) => format!("open at {step}"),
                None => "open".to_string(),
            },
            (s, _) => s.unwrap_or_default().to_string(),
        };
        if i["paused"] == true {
            stands.push_str(", paused");
        }
        if let Some(n) = i["pr_number"].as_i64() {
            stands.push_str(&format!(", PR {n}"));
        }
        out.push_str(&format!(
            "{}  {}  {stands}\n",
            text(&i["key"]),
            text(&i["title"])
        ));
        if let Some(words) = i["excerpt"].as_str() {
            out.push_str(&format!("      {}: {words}\n", text(&i["found_in"])));
        }
    }
    if out.is_empty() {
        out.push_str("No items match.\n");
    }
    if let Some(next) = page["next_cursor"].as_str() {
        out.push_str(&format!(
            "There are more: add --cursor {next} to the same command.\n"
        ));
    }
    out
}

impl Engine {
    /// Where an item holds `needle` (`one_line` and `lower`): the first of
    /// its key, title, description and plan, with the words around a hit in
    /// the last two. The plan is the one it's built to now (`item_plan`),
    /// read only when nothing before it matched.
    fn find_in(
        &self,
        id: i64,
        item: &ListedItem,
        body: &str,
        needle: &str,
    ) -> Result<Option<(&'static str, Option<String>)>> {
        for (place, text) in [("key", &item.key), ("title", &item.title)] {
            if lower(&one_line(text)).contains(needle) {
                return Ok(Some((place, None)));
            }
        }
        if let Some(e) = excerpt(body, needle) {
            return Ok(Some(("description", Some(e))));
        }
        Ok(self
            .item_plan(id)?
            .and_then(|p| excerpt(&p.text, needle))
            .map(|e| ("plan", Some(e))))
    }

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
                    paused_at IS NOT NULL, updated_at, body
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
        let needle = filter
            .text
            .as_deref()
            .map(|t| lower(&one_line(t)))
            .filter(|t| !t.is_empty());
        sql.push_str(" ORDER BY id DESC");
        let mut stmt = self.conn().prepare(&sql)?;
        let mut found = stmt.query(rusqlite::params_from_iter(args.iter()))?;
        // Rows are read one at a time and only until the page is full, one
        // more than it holds to know whether there are more.
        let mut rows: Vec<(i64, ListedItem)> = Vec::new();
        while rows.len() <= limit
            && let Some(r) = found.next()?
        {
            let id = r.get(0)?;
            let mut item = ListedItem {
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
                found_in: None,
                excerpt: None,
            };
            if let Some(needle) = &needle {
                let body: String = r.get(11)?;
                let Some((place, words)) = self.find_in(id, &item, &body, needle)? else {
                    continue;
                };
                item.found_in = Some(place);
                item.excerpt = words;
            }
            rows.push((id, item));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_shows_the_match_whatever_surrounds_it() {
        assert_eq!(excerpt("Nothing here.", "login"), None);
        assert_eq!(
            excerpt("Fix\n\n  the Login", "the login").unwrap(),
            "Fix the Login"
        );
        // Small letters can take more bytes than the capitals they come from.
        let text = format!("{} the NEEDLE is here", "İ".repeat(200));
        let e = excerpt(&text, "needle").unwrap();
        assert!(
            e.starts_with('…') && e.contains("the NEEDLE is here"),
            "{e}"
        );
        // One word longer than an excerpt is cut, on characters.
        let text = "ա".repeat(1000);
        let e = excerpt(&text, &"ա".repeat(300)).unwrap();
        assert_eq!(e.chars().count(), EXCERPT_MAX + 1);
        // Nothing in it can move a terminal's cursor.
        assert_eq!(
            excerpt("red \u{1b}[31m text", "text").unwrap(),
            "red [31m text"
        );
    }
}
