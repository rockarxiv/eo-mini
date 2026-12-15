//! The call log: every MCP tool call `eom mcp` answered in a project, with
//! the arguments that came in, the reply that went back and how long it
//! took. It is how a later look at a run sees the briefs, the orders `next`
//! handed out and the replies to `submit`, which the rest of the store
//! keeps only as what the agents sent.
//!
//! Each text is redacted with the secret scan's rules and cut at
//! [`TEXT_MAX`] bytes. Rows older than [`KEEP_DAYS`] days, and all but the
//! newest [`KEEP_ROWS`], are pruned as new calls come in.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::ids;
use crate::store::Store;

/// The most of one call's arguments or reply kept, in bytes.
pub const TEXT_MAX: usize = 64 << 10;
/// Calls older than this are pruned.
pub const KEEP_DAYS: i64 = 30;
/// At most this many calls are kept per project.
pub const KEEP_ROWS: i64 = 50_000;
/// Pruning runs once per this many calls.
const PRUNE_EVERY: i64 = 500;
/// How much of a call's arguments and reply a read shows unless asked for
/// all of it.
pub const SHOW_MAX: usize = 2000;
/// The most calls one read returns.
pub const READ_MAX: usize = 200;

/// Tools whose calls aren't logged: reading the log would fill it with
/// copies of itself.
pub const UNLOGGED: &[&str] = &["item_calls"];

/// One call, as `eom mcp` saw it.
pub struct Call<'a> {
    /// When the call came in (ms).
    pub at: i64,
    pub duration_ms: i64,
    pub tool: &'a str,
    pub run_id: Option<&'a str>,
    pub driver_id: Option<&'a str>,
    pub args: &'a Value,
    /// The tool's answer: its structured content, or the whole response.
    pub reply: &'a Value,
    pub is_error: bool,
}

/// `text`, cut at `max` bytes on a character boundary, with a note of how
/// much was left out.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[… cut; {} more bytes]", &text[..end], text.len() - end)
}

/// What a tool's response says, as JSON: its structured content when it has
/// some, otherwise the response itself.
pub fn reply_value(response: &Value) -> Value {
    match response.get("structuredContent") {
        Some(v) if !v.is_null() => v.clone(),
        _ => response.clone(),
    }
}

/// A text for the log: cut first, so the redactor never reads a runaway
/// reply, then redacted.
fn keep(v: &Value) -> (String, i64) {
    let text = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let len = text.len() as i64;
    let kept = cut(&text, TEXT_MAX);
    (crate::scan::redact(&kept, &[]), len)
}

/// One logged call, as `eom calls` and `item_calls` show it.
#[derive(Debug, Clone, Serialize)]
pub struct CallRow {
    pub id: i64,
    pub at: String,
    pub duration_ms: i64,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub is_error: bool,
    pub args: Value,
    pub reply: Value,
    /// The sizes before anything was cut.
    pub args_bytes: i64,
    pub reply_bytes: i64,
}

/// Which calls to read.
#[derive(Debug, Clone, Default)]
pub struct CallQuery {
    /// Only the calls about this item (by key).
    pub item: Option<String>,
    /// Only the calls of this tool.
    pub tool: Option<String>,
    /// Only calls older than this one (`next_cursor` of the page before).
    pub before: Option<i64>,
    pub limit: usize,
    /// The whole kept text of each call, not its first [`SHOW_MAX`] bytes.
    pub full: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallPage {
    pub calls: Vec<CallRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rule: &'static str,
}

const PAGE_RULE: &str = "Newest first. args is what the caller sent, reply what EO Mini answered; both are redacted, and cut at 64 KiB when stored (args_bytes and reply_bytes are the sizes before). Pass full for the whole stored text, next_cursor for older calls.";

impl Store {
    /// Logs one call. Never meant to fail the call it logs: callers ignore
    /// the error.
    pub fn record_call(&self, c: &Call<'_>) -> Result<i64> {
        let (item_id, order_id) = self.call_subject(c.args, c.reply)?;
        let (args, args_bytes) = keep(c.args);
        let (reply, reply_bytes) = keep(c.reply);
        self.conn().execute(
            "INSERT INTO calls (at, duration_ms, tool, run_id, driver_id, item_id, order_id, is_error,
                                args, args_bytes, reply, reply_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                c.at,
                c.duration_ms,
                c.tool,
                c.run_id,
                c.driver_id,
                item_id,
                order_id,
                c.is_error,
                args,
                args_bytes,
                reply,
                reply_bytes,
            ],
        )?;
        let id = self.conn().last_insert_rowid();
        if id % PRUNE_EVERY == 0 {
            self.prune_calls(c.at)?;
        }
        Ok(id)
    }

    /// Removes calls older than [`KEEP_DAYS`] and all but the newest
    /// [`KEEP_ROWS`]. Returns how many went.
    pub fn prune_calls(&self, now_ms: i64) -> Result<usize> {
        let cutoff = now_ms - KEEP_DAYS * 24 * 3600 * 1000;
        let mut n = self
            .conn()
            .execute("DELETE FROM calls WHERE at < ?1", [cutoff])?;
        n += self.conn().execute(
            "DELETE FROM calls WHERE id <= (SELECT id FROM calls ORDER BY id DESC LIMIT 1 OFFSET ?1)",
            [KEEP_ROWS],
        )?;
        Ok(n)
    }

    /// The item and order a call is about, from its arguments (an order
    /// token, an item key, a decision or a job), or else from its reply.
    fn call_subject(&self, args: &Value, reply: &Value) -> Result<(Option<i64>, Option<i64>)> {
        let conn = self.conn();
        let token = args["order_token"]
            .as_str()
            .or(reply["order_token"].as_str())
            .or(reply["worker"]["order_token"].as_str());
        if let Some(tok) = token {
            let token_id = tok.rsplit_once('.').map(|(t, _)| t).unwrap_or(tok);
            if let Some((order, item)) = conn
                .query_row(
                    "SELECT id, item_id FROM orders WHERE token_id = ?1",
                    [token_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?
            {
                return Ok((Some(item), Some(order)));
            }
        }
        for key in [
            args["key"].as_str(),
            args["item"].as_str(),
            reply["item"].as_str(),
            reply["key"].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(id) = conn
                .query_row("SELECT id FROM items WHERE key = ?1", [key], |r| r.get(0))
                .optional()?
            {
                return Ok((Some(id), None));
            }
        }
        if let Some(d) = args["decision_id"].as_str()
            && let Some(id) = conn
                .query_row("SELECT item_id FROM decisions WHERE id = ?1", [d], |r| {
                    r.get(0)
                })
                .optional()?
        {
            return Ok((Some(id), None));
        }
        if let Some(j) = args["job"].as_str()
            && let Some(id) = conn
                .query_row("SELECT item_id FROM jobs WHERE id = ?1", [j], |r| r.get(0))
                .optional()?
        {
            return Ok((id, None));
        }
        Ok((None, None))
    }

    /// A page of logged calls, newest first.
    pub fn calls(&self, q: &CallQuery) -> Result<CallPage> {
        let limit = q.limit.clamp(1, READ_MAX);
        let item_id: Option<i64> = match &q.item {
            Some(key) => Some(
                self.conn()
                    .query_row("SELECT id FROM items WHERE key = ?1", [key], |r| r.get(0))
                    .optional()?
                    .ok_or_else(|| anyhow::anyhow!("there's no item {key}"))?,
            ),
            None => None,
        };
        let mut stmt = self.conn().prepare(
            "SELECT c.id, c.at, c.duration_ms, c.tool, i.key, c.order_id, c.driver_id, c.run_id,
                    c.is_error, c.args, c.reply, c.args_bytes, c.reply_bytes
             FROM calls c LEFT JOIN items i ON i.id = c.item_id
             WHERE (?1 IS NULL OR c.item_id = ?1)
               AND (?2 IS NULL OR c.tool = ?2)
               AND (?3 IS NULL OR c.id < ?3)
             ORDER BY c.id DESC LIMIT ?4",
        )?;
        let show = |text: String| -> Value {
            if q.full {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            } else {
                Value::String(cut(&text, SHOW_MAX))
            }
        };
        let mut calls = stmt
            .query_map(params![item_id, q.tool, q.before, limit as i64 + 1], |r| {
                Ok(CallRow {
                    id: r.get(0)?,
                    at: ids::format_ms(r.get(1)?),
                    duration_ms: r.get(2)?,
                    tool: r.get(3)?,
                    item: r.get(4)?,
                    order_id: r.get(5)?,
                    driver_id: r.get(6)?,
                    run_id: r.get(7)?,
                    is_error: r.get(8)?,
                    args: show(r.get(9)?),
                    reply: show(r.get(10)?),
                    args_bytes: r.get(11)?,
                    reply_bytes: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_cursor = if calls.len() > limit {
            calls.truncate(limit);
            calls.last().map(|c| c.id.to_string())
        } else {
            None
        };
        Ok(CallPage {
            calls,
            next_cursor,
            rule: PAGE_RULE,
        })
    }
}

/// One line per call, for `eom calls`.
pub fn describe(c: &CallRow) -> String {
    let what = match (&c.item, c.order_id) {
        (Some(k), Some(o)) => format!(" {k} order {o}"),
        (Some(k), None) => format!(" {k}"),
        _ => String::new(),
    };
    let err = if c.is_error { " ERROR" } else { "" };
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    format!(
        "#{} {} {}{what} {} ms{err}\n  sent: {}\n  answered: {}",
        c.id,
        c.at,
        c.tool,
        c.duration_ms,
        one_line(&text(&c.args)),
        one_line(&text(&c.reply)),
    )
}

fn one_line(s: &str) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&flat, 300)
}

/// The JSON an error answer carries, for a call whose handler failed before
/// it could answer.
pub fn error_value(message: &str) -> Value {
    json!({ "error": message })
}
