//! Wake lines (plan §11): `eom wait` registers as a listener, pairs with the
//! agent session it runs in, and prints a line when an item has work for an
//! agent, needs the person, or ends. Lines for an item go to its owner's
//! listener only. The OS poller announces the rest.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::engine::Engine;
use crate::ids;
use crate::proc;
use crate::store::Store;

/// A listener that hasn't beaten its heart for this long is gone.
pub const LISTENER_STALE_MS: i64 = 90_000;
/// The first re-announce of an unanswered line, then the second, then every.
pub const REANNOUNCE_FIRST_MS: i64 = 30 * 60_000;
pub const REANNOUNCE_SECOND_MS: i64 = 60 * 60_000;
pub const REANNOUNCE_EVERY_MS: i64 = 4 * 60 * 60_000;
/// Ended items are announced once, and only if they ended this recently. For
/// `eom poll` that counts from its round before this one, so an item that
/// ended just after a round is still announced when the timer's next round
/// comes late, or only once the computer wakes.
const ENDED_WINDOW_MS: i64 = 10 * 60_000;
/// The furthest back `eom poll` looks for ended items, however long ago its
/// last round was.
const ENDED_MAX_WINDOW_MS: i64 = 7 * 24 * 60 * 60_000;
/// When `eom poll` last looked, in the store's `meta`.
const POLLED_AT: &str = "polled_at";
/// How the lines point back to the driver skill after a `/clear`.
const SKILL: &str = "/eom:eom-drive";

/// When a line first printed at `first` and printed `count` times is due again.
pub fn next_due(first: i64, count: i64) -> i64 {
    match count {
        ..=0 => first,
        1 => first + REANNOUNCE_FIRST_MS,
        2 => first + REANNOUNCE_FIRST_MS + REANNOUNCE_SECOND_MS,
        n => first + REANNOUNCE_FIRST_MS + REANNOUNCE_SECOND_MS + (n - 2) * REANNOUNCE_EVERY_MS,
    }
}

#[derive(Debug, Clone)]
pub struct Live {
    id: String,
    host_pid: Option<i64>,
    host_start: Option<i64>,
}

/// A listener, as `project_status` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct ListenerView {
    pub id: String,
    pub started_at: String,
    /// Whether an agent session that drives items runs it.
    pub paired: bool,
}

/// One thing to announce.
struct Subject {
    key: String,
    item_id: i64,
    item_key: String,
    owner: Option<String>,
    /// Ended items are announced once.
    once: bool,
    line: String,
    /// What the item needs: `agent`, `person` or `ended`.
    needs: &'static str,
}

/// A line `eom poll` announces, for a notification (plan §11).
#[derive(Debug, Clone, Serialize)]
pub struct PollLine {
    pub item: String,
    /// `agent`, `person` or `ended`.
    pub needs: &'static str,
    pub text: String,
    #[serde(skip)]
    item_id: i64,
}

/// How an item ended, in words. Only an item that ended well with its PR
/// merged says so.
fn ended_how(outcome: Option<&str>, pr: Option<i64>, pr_state: Option<&str>) -> String {
    match (outcome, pr, pr_state) {
        (Some("success"), Some(n), Some("merged")) => format!("is done: PR #{n} merged"),
        (Some("success"), ..) => "is done".into(),
        (Some("abandoned"), ..) => "was abandoned".into(),
        _ => "has ended".into(),
    }
}

impl Engine {
    /// Registers this `eom wait` process as a listener in the session `host`.
    pub fn register_listener(&self, host: Option<&proc::Info>) -> Result<String> {
        let now = self.now();
        let id = ids::random_id("l_", 10);
        let me = proc::me();
        self.conn().execute(
            "INSERT INTO listeners (id, pid, pid_start_time, host, host_pid, host_pid_start_time, started_at, heartbeat_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id,
                me as i64,
                proc::start_time(me),
                host.map(|h| h.name.clone()),
                host.map(|h| h.pid as i64),
                host.map(|h| h.start),
                now
            ],
        )?;
        Ok(id)
    }

    pub fn listener_heartbeat(&self, id: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE listeners SET heartbeat_at = ?1 WHERE id = ?2",
            params![self.now(), id],
        )?;
        Ok(())
    }

    pub fn end_listener(&self, id: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE listeners SET ended_at = ?1 WHERE id = ?2 AND ended_at IS NULL",
            params![self.now(), id],
        )?;
        Ok(())
    }

    /// Whether this driver's session has a live `eom wait`, so `next` can
    /// tell it to wait for a line instead of running `eom job wait`.
    pub fn has_listener(&self, driver: &str) -> Result<bool> {
        let live = self.store.live_listeners(self.now())?;
        Ok(self.store.driver_listener(driver, &live)?.is_some())
    }

    /// What there is to announce, with the items that ended after `ended_since`.
    fn subjects(&self, ended_since: i64) -> Result<Vec<Subject>> {
        let mut out = Vec::new();
        // A group step's orders open together and one `next` hands them all
        // out, so an item gets one line for however many are open.
        let mut stmt = self.conn().prepare(&format!(
            "SELECT o.id, o.generation, i.id, i.key, i.owner_driver_id FROM orders o JOIN items i ON i.id = o.item_id
             WHERE o.state = 'open' AND i.state IN ('open', 'blocked') AND i.paused_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM orders f WHERE f.item_id = o.item_id AND f.state = 'open' AND f.id < o.id)
               AND NOT {}
             ORDER BY o.created_at, o.id",
            crate::transfer::RESTORING
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        for row in rows {
            let (order, generation, item_id, key, owner) = row?;
            out.push(Subject {
                key: format!("order:{order}:{generation}"),
                item_id,
                line: format!(
                    "EO Mini: {key} has work for an agent. Call the eom next tool (driver skill: {SKILL})."
                ),
                item_key: key,
                owner,
                once: false,
                needs: "agent",
            });
        }
        drop(stmt);
        let mut stmt = self.conn().prepare(&format!(
            "SELECT d.id, i.id, i.key, i.owner_driver_id FROM decisions d JOIN items i ON i.id = d.item_id
             WHERE d.state = 'pending' AND NOT {} ORDER BY d.created_at",
            crate::transfer::EXPORTED
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (id, item_id, key, owner) = row?;
            out.push(Subject {
                key: format!("decision:{id}"),
                item_id,
                line: format!(
                    "EO Mini: {key} needs the person to decide. Call the eom next tool (driver skill: {SKILL})."
                ),
                item_key: key,
                owner,
                once: false,
                needs: "person",
            });
        }
        drop(stmt);
        let mut stmt = self.conn().prepare(
            "SELECT id, key, owner_driver_id, outcome, pr_number, pr_state FROM items
             WHERE state = 'done' AND ended_at > ?1 ORDER BY ended_at",
        )?;
        let rows = stmt.query_map([ended_since], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (item_id, key, owner, outcome, pr, pr_state) = row?;
            let how = ended_how(outcome.as_deref(), pr, pr_state.as_deref());
            out.push(Subject {
                key: format!("ended:{item_id}"),
                item_id,
                line: format!(
                    "EO Mini: {key} {how}. Call the eom next tool for what's left (driver skill: {SKILL})."
                ),
                item_key: key,
                owner,
                once: true,
                needs: "ended",
            });
        }
        Ok(out)
    }

    /// The lines due for this listener now, recorded as printed. Each
    /// subject goes only to its owner's live listener.
    pub fn due_lines(&self, listener: &str) -> Result<Vec<String>> {
        let now = self.now();
        self.tx(|| {
            let live = self.store.live_listeners(now)?;
            if !live.iter().any(|l| l.id == listener) {
                return Ok(Vec::new());
            }
            let mut lines = Vec::new();
            let mut items_seen = HashSet::new();
            for s in self.subjects(now - ENDED_WINDOW_MS)? {
                let target = match &s.owner {
                    Some(d) => self.store.driver_listener(d, &live)?,
                    None => None,
                };
                if target.map(|t| t.id.as_str()) != Some(listener) {
                    continue;
                }
                if !self.announce(&s.key, s.item_id, s.once, Some(listener), now)? {
                    continue;
                }
                // One line per item per round: the first is enough to send
                // the driver to `next`, which sees everything.
                if items_seen.insert(s.item_key.clone()) {
                    lines.push(s.line);
                }
            }
            Ok(lines)
        })
    }
}

impl Engine {
    /// Whether an announcement for `subject` is due now, recording it as
    /// made when it is.
    fn announce(
        &self,
        subject: &str,
        item_id: i64,
        once: bool,
        listener: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        let seen: Option<(i64, i64)> = self
            .conn()
            .query_row(
                "SELECT first_at, count FROM announcements WHERE subject = ?1",
                [subject],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let due = match seen {
            None => true,
            Some(_) if once => false,
            Some((first, count)) => now >= next_due(first, count),
        };
        if !due {
            return Ok(false);
        }
        match seen {
            None => self.conn().execute(
                "INSERT INTO announcements (subject, item_id, first_at, last_at, count, listener_id)
                 VALUES (?1, ?2, ?3, ?3, 1, ?4)",
                params![subject, item_id, now, listener],
            )?,
            Some(_) => self.conn().execute(
                "UPDATE announcements SET last_at = ?1, count = count + 1, listener_id = ?2 WHERE subject = ?3",
                params![now, listener, subject],
            )?,
        };
        Ok(true)
    }

    /// `eom poll`'s lines (plan §11): what needs an agent or the person,
    /// on the same schedule as `eom wait`. Suppress notifications only
    /// for items whose own session is listening.
    pub fn poll_lines(&self) -> Result<(Vec<PollLine>, usize)> {
        let now = self.now();
        let folder = self
            .project
            .repo
            .toplevel
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project.repo.toplevel.display().to_string());
        self.tx(|| {
            let live = self.store.live_listeners(now)?;
            let mut lines = Vec::new();
            let mut items_seen = HashSet::new();
            for s in self.subjects(self.poll_ended_since(now)?)? {
                if let Some(owner) = &s.owner
                    && self.store.driver_listener(owner, &live)?.is_some()
                {
                    continue;
                }
                // Its session's `eom wait` said so before the session closed.
                if s.once && self.announced(&s.key)? {
                    continue;
                }
                if !self.announce(&format!("poll:{}", s.key), s.item_id, s.once, None, now)? {
                    continue;
                }
                if !items_seen.insert(s.item_key.clone()) {
                    continue;
                }
                let key = &s.item_key;
                let text = match s.needs {
                    "agent" => format!(
                        "{key} has work for an agent. Open a session in {folder} and run {SKILL}."
                    ),
                    "person" => format!(
                        "{key} needs you to decide. Run `eom status` in {folder}, or open a session there."
                    ),
                    _ => s
                        .line
                        .trim_start_matches("EO Mini: ")
                        .split(". Call")
                        .next()
                        .unwrap_or_default()
                        .to_string()
                        + ".",
                };
                let text = match &self.project.registered {
                    Some(r) => format!("{text} Project: {}.", r.project.name),
                    None => format!("{text} Project: {folder}."),
                };
                lines.push(PollLine {
                    item: s.item_key.clone(),
                    needs: s.needs,
                    text,
                    item_id: s.item_id,
                });
            }
            self.store.set_meta(POLLED_AT, &now.to_string())?;
            Ok((lines, live.len()))
        })
    }

    /// How far back this round of `eom poll` looks for ended items: a window
    /// before its last round, or before now when it never ran.
    fn poll_ended_since(&self, now: i64) -> Result<i64> {
        let last = self
            .store
            .meta(POLLED_AT)?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(now);
        Ok((last.min(now) - ENDED_WINDOW_MS).max(now - ENDED_MAX_WINDOW_MS))
    }

    fn announced(&self, subject: &str) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM announcements WHERE subject = ?1)",
            [subject],
            |r| r.get(0),
        )?)
    }

    /// Takes back the ended items among lines whose notification couldn't be
    /// sent. They're announced only once, so the next round tries them again;
    /// the other lines come back on the re-announce schedule anyway.
    pub(crate) fn retry_ended(&self, unsent: &[PollLine]) -> Result<()> {
        self.tx(|| {
            for l in unsent.iter().filter(|l| l.needs == "ended") {
                self.conn().execute(
                    "DELETE FROM announcements WHERE subject = ?1",
                    [format!("poll:ended:{}", l.item_id)],
                )?;
                let ended: i64 = self.conn().query_row(
                    "SELECT ended_at FROM items WHERE id = ?1",
                    [l.item_id],
                    |r| r.get(0),
                )?;
                let polled = self
                    .store
                    .meta(POLLED_AT)?
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(ended);
                self.store
                    .set_meta(POLLED_AT, &polled.min(ended).to_string())?;
            }
            Ok(())
        })
    }
}

impl Store {
    /// Listeners whose heart beats and whose process is still there, oldest first.
    pub fn live_listeners(&self, now: i64) -> Result<Vec<Live>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, pid, pid_start_time, host_pid, host_pid_start_time FROM listeners
             WHERE ended_at IS NULL AND heartbeat_at > ?1 ORDER BY started_at, id",
        )?;
        let rows = stmt.query_map([now - LISTENER_STALE_MS], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, pid, start, host_pid, host_start) = row?;
            if proc::alive(pid as u32, start) {
                out.push(Live {
                    id,
                    host_pid,
                    host_start,
                });
            }
        }
        Ok(out)
    }

    /// The live listener running in the same session as `driver`, if any.
    pub(crate) fn driver_listener<'a>(
        &self,
        driver: &str,
        live: &'a [Live],
    ) -> Result<Option<&'a Live>> {
        let host: Option<(Option<i64>, Option<i64>)> = self
            .conn()
            .query_row(
                "SELECT pid, pid_start_time FROM drivers WHERE id = ?1 AND ended_at IS NULL",
                [driver],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((Some(pid), start)) = host else {
            return Ok(None);
        };
        Ok(live
            .iter()
            .find(|l| l.host_pid == Some(pid) && l.host_start == start)
            .filter(|_| proc::alive(pid as u32, start)))
    }

    /// The live listeners, and whether each runs in a session that drives items.
    pub fn listener_views(&self, now: i64) -> Result<Vec<ListenerView>> {
        let live = self.live_listeners(now)?;
        let mut out = Vec::new();
        for l in &live {
            let started: i64 = self.conn().query_row(
                "SELECT started_at FROM listeners WHERE id = ?1",
                [&l.id],
                |r| r.get(0),
            )?;
            let paired = match l.host_pid {
                Some(pid) => self
                    .conn()
                    .query_row(
                        "SELECT 1 FROM drivers WHERE pid = ?1 AND pid_start_time IS ?2 AND ended_at IS NULL",
                        params![pid, l.host_start],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some(),
                None => false,
            };
            out.push(ListenerView {
                id: l.id.clone(),
                started_at: ids::format_ms(started),
                paired,
            });
        }
        Ok(out)
    }

    /// Open items whose session has no live listener, so their lines wait for the OS poller.
    pub fn items_without_listener(&self, now: i64) -> Result<Vec<String>> {
        let live = self.live_listeners(now)?;
        let mut stmt = self.conn().prepare(
            "SELECT key, owner_driver_id FROM items WHERE state IN ('open', 'blocked') ORDER BY id",
        )?;
        let rows: Vec<(String, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (key, owner) in rows {
            let heard = match owner {
                Some(d) => self.driver_listener(&d, &live)?.is_some(),
                None => false,
            };
            if !heard {
                out.push(key);
            }
        }
        Ok(out)
    }
}

/// What a Claude Code session with no monitor has been told so far, in
/// this `eom mcp` run. Claude Code starts plugin monitors only in a session
/// with a terminal: a Remote Control server session runs `claude --print`,
/// where they never start, so `next` asks the driver to start `eom wait`
/// itself with the Monitor tool, then says plainly that none runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorAsk {
    /// Ask the driver to start the monitor with the Monitor tool.
    Start,
    /// It was asked and none runs: tell the person, once.
    Tell,
    /// The person was told; only say it in the answer.
    Quiet,
}

impl MonitorAsk {
    /// What to say on the next answer after this one was given.
    pub fn after(self) -> MonitorAsk {
        match self {
            MonitorAsk::Start => MonitorAsk::Tell,
            MonitorAsk::Tell | MonitorAsk::Quiet => MonitorAsk::Quiet,
        }
    }
}

/// The answers to `next` in which the driver waits on something, where a
/// missing monitor matters.
const WAITING_KINDS: &[&str] = &[
    "release_pending",
    "eom_working",
    "waiting",
    "awaiting_person",
    "worker_running",
];

/// The longest watch the Monitor tool runs: Claude Code ends every watch it
/// starts by its deadline, at most 30 minutes, and has no persistent watch.
pub const MONITOR_TIMEOUT_MS: u64 = 30 * 60_000;
/// How long an `eom wait` that the Monitor tool started runs before it
/// stops itself, a minute inside that deadline, so its last line can say to
/// start it again and its listener ends at once.
pub const MONITOR_STOP_AFTER_SECS: u64 = 29 * 60;
const _: () = assert!(MONITOR_STOP_AFTER_SECS * 1000 < MONITOR_TIMEOUT_MS);
/// The last line of an `eom wait` that stopped itself at `--stop-after-secs`.
pub const MONITOR_RESTART_LINE: &str = "EO Mini: this monitor stops now, before Claude Code's 30-minute limit on a watch. Start it again: call the Monitor tool with the same command, description and timeout_ms as before, without asking the person, then carry on.";

/// How the Monitor tool's task is named.
pub const MONITOR_DESCRIPTION: &str = "EO Mini: a line when an item needs this session (work for an agent, a decision for the person, or an item that ended)";

/// What a session without a monitor misses, for the answer and the person.
pub const NO_MONITOR_NOTE: &str = "No EO Mini monitor runs in this session. EO Mini still starts its PR checks and jobs while this session is open, but nothing wakes the session when one of them finds something: it notices only when the person writes. `eom timer install` sends the person a desktop notification instead.";

/// The shell command that starts `eom wait` with this binary, for the
/// Monitor tool (which runs it with bash, Git Bash on Windows). It stops
/// itself before the Monitor tool's deadline, with a line that says to
/// start it again. `project`
/// is the project the session named, passed on as `EOM_PROJECT`.
pub fn wait_command(bin: &std::path::Path, project: Option<&str>) -> String {
    fn quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
    let run = format!(
        "{} wait --stop-after-secs {MONITOR_STOP_AFTER_SECS}",
        quote(&bin.display().to_string())
    );
    match project.filter(|p| !p.trim().is_empty()) {
        Some(p) => format!("EOM_PROJECT={} {run}", quote(p.trim())),
        None => run,
    }
}

impl Engine {
    /// Adds what a Claude Code driver needs to know about its monitor to an
    /// answer of `next` in which it waits: `monitor.running`, and when none
    /// runs, `monitor.start` (the Monitor tool call that starts one) or a
    /// note, with the rule saying so first. Returns whether this session has
    /// no monitor, so the caller moves `ask` on; None when the answer isn't
    /// one in which the driver waits.
    pub fn add_monitor_advice(
        &self,
        driver: &str,
        answer: &mut serde_json::Value,
        ask: MonitorAsk,
        command: &str,
    ) -> Result<Option<bool>> {
        use serde_json::json;
        let kind = answer["kind"].as_str().unwrap_or_default();
        if !WAITING_KINDS.contains(&kind) {
            return Ok(None);
        }
        if self.has_listener(driver)? {
            answer["monitor"] = json!({ "running": true });
            return Ok(Some(false));
        }
        let item = answer["item"].as_str().unwrap_or("an item").to_string();
        let rule = answer["rule"].as_str().unwrap_or_default().to_string();
        let (monitor, first) = match ask {
            MonitorAsk::Start => (
                json!({
                    "running": false,
                    "start": {
                        "tool": "Monitor",
                        "command": command,
                        "description": MONITOR_DESCRIPTION,
                        "timeout_ms": MONITOR_TIMEOUT_MS,
                    },
                    "note": NO_MONITOR_NOTE,
                }),
                format!(
                    "No EO Mini monitor runs in this session, so nothing will wake you when {item} needs you (Claude Code doesn't start plugin monitors in every session; a Remote Control server session never starts them). Start it now, one at a time: call the Monitor tool with monitor.start's command, description and timeout_ms, then call next again. Claude Code ends a watch after 30 minutes at most, so the monitor stops itself a minute before with a line that says so; each time it stops, or Claude Code says the watch ended, start it again the same way without asking the person. If you have no Monitor tool, or it refuses, tell the person in one line that no EO Mini monitor runs in this session, so you'll only see what changes when they write, and that `eom timer install` would send them a desktop notification instead. Otherwise:"
                ),
            ),
            MonitorAsk::Tell => (
                json!({ "running": false, "note": NO_MONITOR_NOTE }),
                format!(
                    "Still no EO Mini monitor in this session, so nothing will wake you when {item} needs you. Don't start another. Tell the person in one line that no EO Mini monitor runs here, so you'll only see what changes when they write, and that `eom timer install` would send them a desktop notification instead. Then:"
                ),
            ),
            MonitorAsk::Quiet => (
                json!({ "running": false, "note": NO_MONITOR_NOTE }),
                String::new(),
            ),
        };
        answer["monitor"] = monitor;
        if !first.is_empty() {
            answer["rule"] = json!(format!("{first} {rule}"));
        }
        Ok(Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_merged_pr_is_called_merged() {
        let how = |o, pr, state| ended_how(Some(o), pr, state);
        assert_eq!(
            how("success", Some(93), Some("merged")),
            "is done: PR #93 merged"
        );
        assert_eq!(how("success", None, None), "is done");
        assert_eq!(how("success", Some(93), Some("open")), "is done");
        assert_eq!(how("success", Some(93), Some("closed")), "is done");
        assert_eq!(how("abandoned", Some(93), Some("closed")), "was abandoned");
        assert_eq!(how("abandoned", Some(93), Some("merged")), "was abandoned");
    }

    #[test]
    fn the_reannounce_schedule() {
        let m = 60_000;
        assert_eq!(next_due(0, 0), 0);
        assert_eq!(next_due(0, 1), 30 * m);
        assert_eq!(next_due(0, 2), 90 * m);
        assert_eq!(next_due(0, 3), 90 * m + 240 * m);
        assert_eq!(next_due(0, 4), 90 * m + 480 * m);
    }
}
