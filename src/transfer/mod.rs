//! Handing an item to another computer: `eom item export` writes one item to
//! a file, and `eom item import` carries it on in another copy of the
//! repository (another machine of the person's, or a colleague's).
//!
//! **What moves**: the item's title, body and files, its history (entries,
//! orders, decisions with the person's words, findings, replies, PR watch
//! state and event log), its branch, the edits in its worktree that no
//! commit holds yet, and its pull request's number. **What stays**: whatever
//! belongs to one computer, which is paths, agent sessions and their leases,
//! the call log, job logs, secrets, reviewers, models and settings.
//!
//! **Never live in two places unnoticed.** An export pauses the item where it
//! was, and that copy can't be resumed without saying so (`take_back`). The
//! import arrives paused too, so nothing runs or is pushed before the person
//! has seen what came. An item already here can't be imported a second time.
//! None of this needs a schema: the events `item_exported`,
//! `item_taken_back` and `item_imported` say where a copy stands, and their
//! `lineage` is the same for every copy of one item.
//!
//! **The file is untrusted** (it may come from someone else). Its commands,
//! scripts and pipeline are never run: the rules an imported item runs on
//! are read from this repository, at the item's base commit when the base
//! branch here holds it, else at the base branch as it is now. The file's
//! rules are only compared with them, to say what differs. Ids are made
//! anew, refs and paths are EO Mini's own, git checks every object, and
//! sizes are bounded. What can't be checked is what the file says happened:
//! the checks that passed and the person's approvals. That is what the pause
//! and the note about where the file came from are for.
//!
//! `file.rs` is the file's layout, `export.rs` and `import.rs` the two ends.

mod export;
pub mod file;
mod import;

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{Engine, Item};
use crate::snapshot::Rules;

pub use import::inspect;

/// The kind of the job that puts an imported item's worktree back together,
/// before anything else runs for it.
pub const RESTORE_JOB: &str = "restore";

/// The file name's ending.
pub const EXTENSION: &str = "eom-item";

/// SQL, over `items i`: its worktree is still being put back together.
pub(crate) const RESTORING: &str = "EXISTS (SELECT 1 FROM jobs rj WHERE rj.item_id = i.id AND rj.kind = 'restore' AND rj.state IN ('queued', 'running'))";

/// SQL, over `items i`: this copy was exported and not taken back since.
pub(crate) const EXPORTED: &str = "COALESCE((SELECT te.kind FROM events te WHERE te.item_id = i.id AND te.kind IN ('item_exported', 'item_taken_back', 'item_imported') ORDER BY te.id DESC LIMIT 1), '') = 'item_exported'";

/// What an exported copy waits on.
pub(crate) const EXPORTED_WAITS: &str =
    "you: it's paused, since it was exported; import it on the other computer, or take it back";

/// Everything about the item but the bytes of its files and its git data.
/// Row ids are the exporting store's, and only tie the rows together: the
/// import gives everything new ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    /// This file's own id.
    export: String,
    /// The same for every copy of this item.
    lineage: String,
    exported_at: i64,
    schema: u32,
    project_id: String,
    key: String,
    /// The repository's name in the project there.
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    forge: Option<crate::shipped::forge::Remote>,
    item: ItemData,
    /// The rules it ran on there: compared, never run.
    rules: Rules,
    #[serde(default)]
    git: Option<GitData>,
    #[serde(default)]
    work: Work,
    #[serde(default)]
    attachments: Vec<FileData>,
    /// Files its workers added. An older eom passes them over.
    #[serde(default)]
    worker_files: Vec<WorkerFileData>,
    #[serde(default)]
    entries: Vec<EntryData>,
    #[serde(default)]
    orders: Vec<OrderData>,
    #[serde(default)]
    decisions: Vec<DecisionData>,
    #[serde(default)]
    jobs: Vec<JobData>,
    #[serde(default)]
    findings: Vec<FindingData>,
    #[serde(default)]
    replies: Vec<ReplyData>,
    #[serde(default)]
    watches: Vec<WatchData>,
    #[serde(default)]
    events: Vec<EventData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ItemData {
    title: String,
    body: String,
    #[serde(default)]
    fields: Value,
    pipeline: String,
    step: String,
    #[serde(default)]
    return_step: Option<String>,
    #[serde(default)]
    step_attempts: i64,
    #[serde(default)]
    cycles: i64,
    #[serde(default)]
    parked: bool,
    branch: String,
    /// Its own base branch, or the branch it was stacked on.
    #[serde(default)]
    base_branch: Option<String>,
    #[serde(default)]
    stacked_on: Option<String>,
    #[serde(default)]
    ticket: Option<String>,
    #[serde(default)]
    base_commit: Option<String>,
    #[serde(default)]
    last_verified_commit: Option<String>,
    #[serde(default)]
    last_reviewed_commit: Option<String>,
    #[serde(default)]
    approved_commit: Option<String>,
    #[serde(default)]
    pushed_commit: Option<String>,
    #[serde(default)]
    pr_number: Option<i64>,
    #[serde(default)]
    pr_url: Option<String>,
    #[serde(default)]
    pr_state: Option<String>,
    #[serde(default)]
    pr_branch: Option<String>,
    #[serde(default)]
    test_profiles: Option<Vec<String>>,
    #[serde(default)]
    ignore_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewers: Option<Vec<String>>,
    created_at: i64,
}

/// The item's commits. `blob` is the bundle; none when every commit is on
/// the remote's base branch already.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GitData {
    tip: String,
    /// A commit on the worktree's last one that holds its files as they
    /// were, when some weren't committed.
    #[serde(default)]
    uncommitted: Option<String>,
    #[serde(default)]
    uncommitted_files: u64,
    #[serde(default)]
    merge: Option<MergeData>,
    /// How many commits the item's branch has beyond the base.
    commits: u64,
    /// The file has the whole history: there was no remote to leave out.
    #[serde(default)]
    whole_history: bool,
    #[serde(default)]
    blob: Option<usize>,
}

/// A merge `sync` left in progress for the implementer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MergeData {
    head: String,
    #[serde(default)]
    message: String,
}

/// What EO Mini had queued for the item, which the import queues again from
/// its own rules and paths.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Work {
    /// What the step itself says: an order, a question, a PR watch.
    #[default]
    Step,
    /// The step's script.
    Script,
    /// The commit and checks of a worker's submitted order, or of a
    /// script's commit.
    Verify {
        #[serde(default)]
        order: Option<i64>,
        #[serde(default)]
        message: String,
        #[serde(default)]
        recheck: bool,
        #[serde(default)]
        then: Option<String>,
        #[serde(default)]
        script_entry: Option<Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileData {
    id: String,
    name: String,
    size: u64,
    added_at: i64,
    added_with: String,
    blob: usize,
}

/// A file a worker added (`crate::worker_files`). The order it came from
/// stays behind; the step and role say who added it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkerFileData {
    id: String,
    name: String,
    note: String,
    step: String,
    role: String,
    size: u64,
    added_at: i64,
    blob: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntryData {
    id: i64,
    step: String,
    from_step: Option<String>,
    result: String,
    kind: String,
    payload: Value,
    created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OrderData {
    id: i64,
    token_id: String,
    step: String,
    entry: Option<i64>,
    state: String,
    generation: i64,
    answer: Option<Value>,
    answer_generation: Option<i64>,
    result: Option<String>,
    /// The member of a group step it's for, and the commit that member's
    /// answer is about (`groups.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    member: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_commit: Option<String>,
    created_at: i64,
    ended_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DecisionData {
    id: String,
    step: String,
    order: Option<i64>,
    question: String,
    worker_question: Option<String>,
    results: Vec<String>,
    state: String,
    result: Option<String>,
    answer: Option<String>,
    quote: Option<String>,
    channel: Option<String>,
    relayed: Option<Value>,
    shown: Option<String>,
    created_at: i64,
    decided_at: Option<i64>,
}

/// A job that ended. Its files stay behind.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobData {
    id: String,
    order: Option<i64>,
    kind: String,
    script: String,
    step: String,
    state: String,
    attempt: i64,
    exit_status: Option<i64>,
    result: Option<String>,
    cause: Option<String>,
    created_at: i64,
    ended_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FindingData {
    fingerprint: String,
    rule: String,
    path: String,
    line: i64,
    preview: String,
    commit: Option<String>,
    order: Option<i64>,
    state: String,
    decision: Option<String>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReplyData {
    comment_id: String,
    author: Option<String>,
    comment_url: Option<String>,
    body: String,
    state: String,
    decision: Option<String>,
    created_at: i64,
    posted_at: Option<i64>,
    url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WatchData {
    step: String,
    state: Value,
    since: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EventData {
    at: i64,
    kind: String,
    data: Value,
}

/// What the file holds, for the person who sends it and the one who gets it.
fn contents(m: &Manifest) -> Vec<String> {
    let mut out = vec![format!(
        "the item's title, description and history: {} step(s), {} decision(s) with the person's words, what its workers answered, and its event log",
        m.entries.len(),
        m.decisions.len()
    )];
    let mine = m.attachments.iter().map(|f| (&f.name, f.size)).collect();
    let workers = m.worker_files.iter().map(|f| (&f.name, f.size)).collect();
    for (what, files) in [
        ("its attached files", mine),
        ("the files its workers added", workers),
    ] {
        let files: Vec<(&String, u64)> = files;
        if !files.is_empty() {
            let list: Vec<String> = files
                .iter()
                .map(|(name, size)| {
                    let size = crate::attachments::size_text(*size as usize);
                    format!("{name} ({size})")
                })
                .collect();
            out.push(format!("{what}: {}", list.join(", ")));
        }
    }
    match &m.git {
        Some(g) => {
            out.push(if g.whole_history {
                format!(
                    "its branch {} with the repository's whole history, since there's no remote to fetch it from",
                    m.item.branch
                )
            } else {
                format!(
                    "the code on its branch {}: {} commit(s) beyond the base branch",
                    m.item.branch, g.commits
                )
            });
            if g.uncommitted.is_some() {
                out.push(format!(
                    "{} changed file(s) from its worktree that no commit holds yet, untracked ones included, ignored ones not. The secret scan hasn't seen them",
                    g.uncommitted_files
                ));
            }
        }
        None => out.push("no code: its branch hasn't been made yet".into()),
    }
    out.push("the pipeline and settings it ran on there, only to compare them".into());
    let open = m.findings.iter().filter(|f| f.state == "open").count();
    if open > 0 {
        out.push(format!(
            "code with {open} open secret finding(s): what looks like a secret is in there"
        ));
    }
    out
}

const NOT_IN_FILE: &[&str] = &[
    "secrets kept with `eom secret`",
    "files git ignores, such as .env, the files `verify.copy` brings in, and what setup installed",
    "the repository's reviewers, the models, reviewer choices and other settings of the computer it came from",
    "the workers' chats, the call log and the job logs",
];

/// Turns the exporting computer's own paths in a text into names the
/// importing one can put its own in, so the file doesn't carry them.
struct Paths(Vec<(String, &'static str)>);

const WORKTREE: &str = "{eom:worktree}";
const VERIFY: &str = "{eom:verify}";
const REPO: &str = "{eom:repo}";
const DATA: &str = "{eom:data}";

impl Paths {
    fn new(list: &[(&Path, &'static str)]) -> Paths {
        let mut out: Vec<(String, &'static str)> = Vec::new();
        for (path, name) in list {
            for p in [path.to_path_buf(), crate::paths::canonical_lenient(path)] {
                // `/`, or a home folder like `/root`, would match too much.
                if !p.is_absolute() || p.components().count() < 3 {
                    continue;
                }
                let s = p
                    .to_string_lossy()
                    .trim_end_matches(['/', '\\'])
                    .to_string();
                for s in [s.clone(), s.replace('\\', "/"), s.replace('\\', "\\\\")] {
                    if !out.iter().any(|(o, _)| *o == s) {
                        out.push((s, name));
                    }
                }
            }
        }
        // The longest first, since one is often inside another.
        out.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
        Paths(out)
    }

    fn hide(&self, text: &str) -> String {
        let mut text = text.to_string();
        for (path, name) in &self.0 {
            if text.contains(path.as_str()) {
                text = replace_path(&text, path, name);
            }
        }
        text
    }

    fn hide_in(&self, v: &mut Value) {
        each_string(v, &mut |s| *s = self.hide(s));
    }
}

/// Replaces `path` where it ends there: `/a/app` isn't in `/a/apple`.
fn replace_path(text: &str, path: &str, name: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(path) {
        let after = &rest[i + path.len()..];
        let mut next = after.chars();
        let inside = match next.next() {
            Some(c) if c.is_alphanumeric() || c == '-' || c == '_' => true,
            Some('.') => next.next().is_some_and(char::is_alphanumeric),
            _ => false,
        };
        out.push_str(&rest[..i]);
        out.push_str(if inside { path } else { name });
        rest = after;
    }
    out.push_str(rest);
    out
}

fn each_string(v: &mut Value, f: &mut dyn FnMut(&mut String)) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter_mut().for_each(|x| each_string(x, f)),
        Value::Object(m) => m.values_mut().for_each(|x| each_string(x, f)),
        _ => {}
    }
}

/// The new ids of what an import made, for the payloads that name them.
#[derive(Default)]
struct NewIds {
    /// Decision, job and attachment ids, and token ids.
    names: HashMap<String, String>,
    orders: HashMap<i64, i64>,
    entries: HashMap<i64, i64>,
    paths: Vec<(&'static str, String)>,
}

impl NewIds {
    fn text(&self, s: &str) -> String {
        if let Some(new) = self.names.get(s) {
            return new.clone();
        }
        if let Some((id, generation)) = s.rsplit_once('.')
            && !generation.is_empty()
            && generation.bytes().all(|b| b.is_ascii_digit())
            && let Some(new) = self.names.get(id)
        {
            return format!("{new}.{generation}");
        }
        let mut out = s.to_string();
        for (name, path) in &self.paths {
            if out.contains(name) {
                out = out.replace(name, path);
            }
        }
        out
    }

    fn value(&self, v: &Value) -> Value {
        let mut v = v.clone();
        each_string(&mut v, &mut |s| *s = self.text(s));
        self.order_ids(&mut v);
        v
    }

    /// `order_id` in a payload is a row's number.
    fn order_ids(&self, v: &mut Value) {
        match v {
            Value::Array(a) => a.iter_mut().for_each(|x| self.order_ids(x)),
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if k == "order_id"
                        && let Some(old) = x.as_i64()
                    {
                        *x = json!(self.orders.get(&old));
                    } else {
                        self.order_ids(x);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Engine {
    /// The latest hand-over event of an item, and what it says.
    fn handed(&self, item_id: i64) -> Result<Option<(String, Value)>> {
        let row: Option<(String, String)> = self
            .conn()
            .query_row(
                "SELECT kind, data FROM events WHERE item_id = ?1
                    AND kind IN ('item_exported', 'item_taken_back', 'item_imported')
                 ORDER BY id DESC LIMIT 1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(k, d)| (k, serde_json::from_str(&d).unwrap_or(Value::Null))))
    }

    /// When this copy of the item was exported, unless it was taken back.
    pub(crate) fn exported_at(&self, item_id: i64) -> Result<Option<String>> {
        Ok(self
            .handed(item_id)?
            .filter(|(k, _)| k == "item_exported")
            .map(|(_, d)| d["at"].as_str().unwrap_or("an unknown time").to_string()))
    }

    /// The id every copy of this item shares, if it was ever handed over.
    fn lineage(&self, item_id: i64) -> Result<Option<String>> {
        Ok(self
            .handed(item_id)?
            .and_then(|(_, d)| d["lineage"].as_str().map(str::to_string)))
    }

    /// The projects on other computers this item was imported from.
    pub(crate) fn earlier_projects(&self, item_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT DISTINCT json_extract(data, '$.from_project') FROM events
             WHERE item_id = ?1 AND kind = 'item_imported'
               AND json_extract(data, '$.from_project') IS NOT NULL",
        )?;
        let rows = stmt
            .query_map([item_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Refuses to resume a copy that was exported: another computer may be
    /// working the same branch and pull request.
    pub(crate) fn refuse_exported(&self, item: &Item) -> Result<()> {
        if let Some(at) = self.exported_at(item.id)? {
            bail!(
                "{} was exported at {at}, so it may be going on from that file on another computer, and resuming it here too would have both push to the same branch and pull request. If the person says it was never imported, or that copy is cancelled, resume it with take_back (`eom item resume {} --take-back` in a terminal)",
                item.key,
                item.key
            );
        }
        Ok(())
    }

    /// What an import still had to put in the item's worktree, when that
    /// never happened: a cancel archives it with the rest.
    pub(crate) fn unrestored(&self, item_id: i64) -> Result<Option<crate::shipped::RestoreInput>> {
        let row: Option<(String, String)> = self
            .conn()
            .query_row(
                "SELECT state, spec FROM jobs WHERE item_id = ?1 AND kind = 'restore'
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row
            .filter(|(state, _)| state != "done")
            .and_then(|(_, spec)| serde_json::from_str::<Value>(&spec).ok())
            .and_then(|spec| serde_json::from_value(spec["input"]["restore"].clone()).ok()))
    }

    /// Resumes a copy that was exported, on the person's words that no other
    /// copy of it is going.
    pub fn take_back(&self, key: &str, quote: &str, channel: &str) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_resume needs the person's own words, quoted");
        }
        let item = self.item(key)?;
        if self.exported_at(item.id)?.is_some() {
            let lineage = self.lineage(item.id)?;
            self.event(
                Some(item.id),
                "item_taken_back",
                json!({ "lineage": lineage, "quote": quote, "channel": channel }),
            )?;
        }
        self.resume_item(key, quote, channel)
    }

    /// The items whose worktree is still being put back together after an
    /// import: nothing else starts for them until it is.
    pub(crate) fn restoring_items(&self) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn()
            .prepare(&format!("SELECT i.id FROM items i WHERE {RESTORING}"))?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(rows)
    }

    /// Takes the end of a restore job. A failure pauses the item again and
    /// queues the job once more, for when the person resumes it: nothing may
    /// run on half a worktree. Runs inside a transaction.
    pub(crate) fn finish_restore(
        &self,
        job: &crate::engine::Job,
        item_id: i64,
        failed: bool,
        comment: Option<&str>,
    ) -> Result<()> {
        if !failed {
            return self.event(Some(item_id), "worktree_restored", json!({ "job": job.id }));
        }
        let why = comment.unwrap_or("the job failed without saying why");
        let now = self.now();
        let again = crate::ids::random_id("j_", 12);
        let result_path = crate::jobs::result_path(&self.data_dir, &again)
            .to_string_lossy()
            .to_string();
        self.conn().execute(
            "UPDATE items SET paused_at = COALESCE(paused_at, ?1), paused_quote = ?2, updated_at = ?1
             WHERE id = ?3 AND state != 'done'",
            params![
                now,
                format!("EO Mini paused it: its worktree couldn't be set up after the import. {why}"),
                item_id
            ],
        )?;
        self.conn().execute(
            "INSERT INTO jobs (id, item_id, kind, spec, state, safe_to_repeat, time_limit_secs, result_path, created_at)
             SELECT ?1, item_id, kind, spec, 'queued', safe_to_repeat, time_limit_secs, ?2, ?3
             FROM jobs WHERE id = ?4 AND EXISTS (SELECT 1 FROM items WHERE id = ?5 AND state != 'done')",
            params![again, result_path, now, job.id, item_id],
        )?;
        self.event(
            Some(item_id),
            "restore_failed",
            json!({ "job": job.id, "why": why }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_hidden_where_they_end() {
        let base = if cfg!(windows) {
            r"C:\home\me\"
        } else {
            "/home/me/"
        };
        let repo = format!("{base}app");
        let wt = format!("{base}app-trees{}APP-1", std::path::MAIN_SEPARATOR);
        let p = Paths::new(&[(Path::new(&repo), REPO), (Path::new(&wt), WORKTREE)]);
        assert_eq!(p.hide(&format!("in {repo}.")), "in {eom:repo}.");
        assert_eq!(p.hide(&format!("{repo}/src")), "{eom:repo}/src");
        assert_eq!(p.hide(&wt), "{eom:worktree}");
        // Another folder that only starts the same.
        for other in [
            format!("{repo}le/x"),
            format!("{repo}.git"),
            format!("{repo}-2"),
        ] {
            assert_eq!(p.hide(&other), other);
        }
        let mut v = json!({ "a": [{ "b": format!("{repo}: x") }], "n": 1 });
        p.hide_in(&mut v);
        assert_eq!(v, json!({ "a": [{ "b": "{eom:repo}: x" }], "n": 1 }));
    }

    #[test]
    fn payloads_follow_their_new_ids() {
        let mut ids = NewIds::default();
        ids.names.insert("d_old".into(), "d_new".into());
        ids.names.insert("t_old".into(), "t_new".into());
        ids.orders.insert(7, 70);
        ids.paths.push((WORKTREE, "/here".into()));
        let v = ids.value(&json!({
            "decision": "d_old", "order": "t_old.3", "order_id": 7, "gone": { "order_id": 8 },
            "text": "d_old in a sentence", "at": "{eom:worktree}/a.rs", "version": "1.2",
        }));
        assert_eq!(
            v,
            json!({
                "decision": "d_new", "order": "t_new.3", "order_id": 70, "gone": { "order_id": null },
                "text": "d_old in a sentence", "at": "/here/a.rs", "version": "1.2",
            })
        );
    }
}
