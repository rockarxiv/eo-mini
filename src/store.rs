//! The per-project SQLite store (plan §3, §7).
//!
//! It holds the whole phase 1 data model from the first version, because these
//! are hard to add later (plan §16): items, orders and their lease generations,
//! item ownership (drivers with process id and start time), entries, the
//! `$return` record, both loop counters, jobs (including jobs that start
//! themselves forward), the append-only event log, and the outbox, which
//! nothing drains until phase 2.
//!
//! Migrations only add. `eom migrate` and `eom install` run them, never
//! `eom mcp`, which has to start quickly.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::contract::CONTRACT;
use crate::ids;
use crate::paths;

struct Migration {
    /// The contract a binary needs to understand the store once this has run.
    contract: u32,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        contract: 1,
        sql: SCHEMA_V1,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V2,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V3,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V4,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V5,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V6,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V7,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V8,
    },
    Migration {
        contract: 1,
        sql: SCHEMA_V9,
    },
    // Items in a repository (phase 6): a binary that knows one repository
    // per project would run them in the wrong one, so it must stop.
    Migration {
        contract: 2,
        sql: SCHEMA_V10,
    },
    Migration {
        contract: 2,
        sql: SCHEMA_V11,
    },
    Migration {
        contract: 2,
        sql: SCHEMA_V12,
    },
    Migration {
        contract: 2,
        sql: SCHEMA_V13,
    },
    // Older binaries ignore the call log, so no new contract.
    Migration {
        contract: 2,
        sql: SCHEMA_V14,
    },
    // Older binaries ignore what was shown at a decision, so no new contract.
    Migration {
        contract: 2,
        sql: SCHEMA_V15,
    },
    // An item's own branch name, ticket and base branch, and blockers that
    // wait for a named step. An older binary ignores them: it reads every
    // blocker as "wait until it finishes", which only waits longer, and
    // targets the repository's base branch.
    Migration {
        contract: 2,
        sql: SCHEMA_V16,
    },
    // The test profiles an item picked. An older binary ignores them and
    // runs the whole suite, which only checks more.
    Migration {
        contract: 2,
        sql: SCHEMA_V17,
    },
    // The worker each lease went to, so an item's next lap can carry on
    // with the same implementer. An older binary ignores them and spawns a
    // fresh worker every lap, as it always did.
    Migration {
        contract: 2,
        sql: SCHEMA_V18,
    },
    // Files attached to items. An older binary ignores them: its workers
    // aren't shown the files, which they never were.
    Migration {
        contract: 2,
        sql: SCHEMA_V19,
    },
    // Which member of a group step an order is for. An older binary can't
    // read a pipeline with a group, so it stops on such an item; for every
    // other order the columns are empty.
    Migration {
        contract: 2,
        sql: SCHEMA_V20,
    },
    // Files workers add to items. An older binary ignores them: its workers
    // and the person aren't shown them.
    Migration {
        contract: 2,
        sql: SCHEMA_V21,
    },
    // The PR checks an item ignores. An older binary ignores the list, so
    // those checks send the item back, as every check always did.
    Migration {
        contract: 2,
        sql: SCHEMA_V22,
    },
    // The effort a lease's worker was asked to run at. An older binary
    // ignores it and may carry on with a worker whose effort has since
    // changed, which only keeps the effort it had.
    Migration {
        contract: 2,
        sql: SCHEMA_V23,
    },
    // Who reviews an item's pull request, when it isn't the repository's
    // reviewers. An older binary ignores the list and asks the repository's.
    Migration {
        contract: 2,
        sql: SCHEMA_V24,
    },
];

/// SQL, over `item_blockers b JOIN items bi ON bi.id = b.blocker_id`: the
/// blocker has reached the step its gate waits for (`wait = 'reached'`).
pub const BLOCKER_REACHED: &str = "(b.wait = 'reached' AND EXISTS (SELECT 1 FROM entries e WHERE e.item_id = bi.id AND e.step = b.step))";

/// SQL, over the same join: the blocker still holds the item back.
pub const BLOCKER_OPEN: &str = "(bi.state != 'done' AND NOT (b.wait = 'reached' AND EXISTS (SELECT 1 FROM entries e WHERE e.item_id = bi.id AND e.step = b.step)))";

/// SQL, over the same join: the blocker ended without success before its
/// gate let the item go.
pub const BLOCKER_FAILED: &str = "(bi.state = 'done' AND bi.outcome != 'success' AND NOT (b.wait = 'reached' AND EXISTS (SELECT 1 FROM entries e WHERE e.item_id = bi.id AND e.step = b.step)))";

/// SQL, over the same join: what the gate waits for, as "APP-1 to finish"
/// or "APP-1 to reach review".
pub const BLOCKER_TEXT: &str = "(CASE WHEN b.wait = 'reached' THEN bi.key || ' to reach ' || b.step ELSE bi.key || ' to finish' END)";

/// The schema version this binary writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

const SCHEMA_V1: &str = r#"
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

-- A driver is the host session process an `eom mcp` runs under (plan §7).
CREATE TABLE drivers (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('interactive', 'watcher')),
    host            TEXT,
    pid             INTEGER,
    pid_start_time  INTEGER,
    conversation_id TEXT,
    created_at      INTEGER NOT NULL,
    last_seen_at    INTEGER NOT NULL,
    ended_at        INTEGER
) STRICT;

-- The rules an item runs on: pipeline, actions, project.yaml and script manifests.
CREATE TABLE snapshots (
    id                INTEGER PRIMARY KEY,
    base_commit       TEXT,
    from_working_tree INTEGER NOT NULL DEFAULT 0,
    content           TEXT NOT NULL,
    content_hash      TEXT NOT NULL UNIQUE,
    created_at        INTEGER NOT NULL
) STRICT;

CREATE TABLE items (
    id                   INTEGER PRIMARY KEY,
    key                  TEXT NOT NULL UNIQUE,
    title                TEXT NOT NULL,
    body                 TEXT NOT NULL DEFAULT '',
    fields               TEXT NOT NULL DEFAULT '{}',
    pipeline             TEXT NOT NULL,
    snapshot_id          INTEGER REFERENCES snapshots(id),
    state                TEXT NOT NULL CHECK (state IN ('blocked', 'open', 'done')),
    step                 TEXT,
    outcome              TEXT CHECK (outcome IN ('success', 'abandoned')),
    owner_driver_id      TEXT REFERENCES drivers(id),
    parked               INTEGER NOT NULL DEFAULT 0,
    allow_rule_edits     INTEGER NOT NULL DEFAULT 0,
    request_id           TEXT UNIQUE,
    -- the `$return` record: the step that sent the item to its current step
    return_step          TEXT,
    -- the loop counters: re-entries of the current step, backward moves since the last person decision
    step_attempts        INTEGER NOT NULL DEFAULT 0,
    cycles               INTEGER NOT NULL DEFAULT 0,
    branch               TEXT,
    worktree_path        TEXT,
    verify_path          TEXT,
    base_commit          TEXT,
    last_verified_commit TEXT,
    last_reviewed_commit TEXT,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    ended_at             INTEGER
) STRICT;

CREATE TABLE item_blockers (
    item_id    INTEGER NOT NULL REFERENCES items(id),
    blocker_id INTEGER NOT NULL REFERENCES items(id),
    PRIMARY KEY (item_id, blocker_id)
) STRICT;

-- Why an item is on a step: the result that sent it and what came with it.
CREATE TABLE entries (
    id         INTEGER PRIMARY KEY,
    item_id    INTEGER NOT NULL REFERENCES items(id),
    step       TEXT NOT NULL,
    from_step  TEXT,
    result     TEXT NOT NULL,
    kind       TEXT NOT NULL,
    payload    TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX entries_item ON entries(item_id, id);

-- An order is one entry of an item into a step. A token is `<token_id>.<generation>`.
CREATE TABLE orders (
    id                    INTEGER PRIMARY KEY,
    token_id              TEXT NOT NULL UNIQUE,
    item_id               INTEGER NOT NULL REFERENCES items(id),
    step                  TEXT NOT NULL,
    entry_id              INTEGER REFERENCES entries(id),
    state                 TEXT NOT NULL CHECK (state IN ('open', 'leased', 'release_pending', 'submitted', 'asked', 'released', 'fenced')),
    generation            INTEGER NOT NULL DEFAULT 0,
    answer                TEXT,
    answer_generation     INTEGER,
    result                TEXT,
    release_requested_at  INTEGER,
    release_reason        TEXT,
    -- silence is measured from the worker's own calls, kept apart from lease renewals
    last_worker_call_at   INTEGER,
    created_at            INTEGER NOT NULL,
    ended_at              INTEGER
) STRICT;
CREATE INDEX orders_item ON orders(item_id, state);

-- One row per lease generation of an order.
CREATE TABLE leases (
    order_id         INTEGER NOT NULL REFERENCES orders(id),
    generation       INTEGER NOT NULL,
    driver_id        TEXT NOT NULL REFERENCES drivers(id),
    started_at       INTEGER NOT NULL,
    renewed_at       INTEGER NOT NULL,
    expires_at       INTEGER NOT NULL,
    ended_at         INTEGER,
    end_reason       TEXT,
    counts_as_attempt INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (order_id, generation)
) STRICT;

CREATE TABLE decisions (
    id                   TEXT PRIMARY KEY,
    item_id              INTEGER NOT NULL REFERENCES items(id),
    step                 TEXT NOT NULL,
    order_id             INTEGER REFERENCES orders(id),
    question             TEXT NOT NULL,
    worker_question      TEXT,
    results              TEXT NOT NULL,
    state                TEXT NOT NULL CHECK (state IN ('pending', 'relayed', 'decided', 'stale')),
    relayed_at           INTEGER,
    relayed_to_driver_id TEXT REFERENCES drivers(id),
    result               TEXT,
    answer               TEXT,
    quote                TEXT,
    channel              TEXT CHECK (channel IN ('mcp', 'cli')),
    decided_by_driver_id TEXT REFERENCES drivers(id),
    created_at           INTEGER NOT NULL,
    decided_at           INTEGER
) STRICT;
CREATE INDEX decisions_state ON decisions(state);

-- A job is a detached process. Queued jobs start themselves forward: any
-- long-lived eom process starts them once `not_before` has passed.
CREATE TABLE jobs (
    id              TEXT PRIMARY KEY,
    item_id         INTEGER REFERENCES items(id),
    order_id        INTEGER REFERENCES orders(id),
    kind            TEXT NOT NULL,
    spec            TEXT NOT NULL DEFAULT '{}',
    state           TEXT NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'dead', 'cancelled')),
    not_before      INTEGER,
    safe_to_repeat  INTEGER NOT NULL DEFAULT 0,
    attempt         INTEGER NOT NULL DEFAULT 0,
    time_limit_secs INTEGER,
    pid             INTEGER,
    pid_start_time  INTEGER,
    result_path     TEXT,
    exit_status     INTEGER,
    result          TEXT,
    created_at      INTEGER NOT NULL,
    started_at      INTEGER,
    ended_at        INTEGER
) STRICT;
CREATE INDEX jobs_state ON jobs(state, not_before);

-- Two eom processes never run the same job or route the same item at once.
CREATE TABLE claims (
    name       TEXT PRIMARY KEY,
    holder     TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

-- The append-only event log.
CREATE TABLE events (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER REFERENCES items(id),
    at      INTEGER NOT NULL,
    kind    TEXT NOT NULL,
    data    TEXT NOT NULL DEFAULT '{}'
) STRICT;
CREATE INDEX events_item ON events(item_id, id);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'the event log is append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'the event log is append-only'); END;

-- Outside effects (PR comments, pushes), at least once and deduplicated by marker.
-- Nothing drains it until phase 2.
CREATE TABLE outbox (
    id           INTEGER PRIMARY KEY,
    item_id      INTEGER REFERENCES items(id),
    kind         TEXT NOT NULL,
    payload      TEXT NOT NULL,
    marker_nonce TEXT NOT NULL UNIQUE,
    state        TEXT NOT NULL CHECK (state IN ('pending', 'sent', 'skipped', 'failed')),
    attempts     INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    sent_at      INTEGER
) STRICT;
"#;

/// Files attached to an item (`crate::attachments`): screenshots, logs,
/// specs, with their bytes.
const SCHEMA_V19: &str = r#"
-- One row per file. `added_with` is `item_create` when the file came with
-- the item, `item_update` when the person added it later (that edit's
-- `item_edited` event holds their words).
CREATE TABLE attachments (
    id         TEXT PRIMARY KEY,
    item_id    INTEGER NOT NULL,
    name       TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    sha256     TEXT NOT NULL,
    content    BLOB NOT NULL,
    added_at   INTEGER NOT NULL,
    added_with TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX attachments_item_name ON attachments(item_id, name);
"#;

/// Per lease: the effort EO Mini asked for, beside the `model` of schema 18.
const SCHEMA_V23: &str = r#"
ALTER TABLE leases ADD COLUMN effort TEXT;
"#;

/// The PR's checks an item ignores (`crate::ignore_checks`), as a JSON list;
/// none for the usual, where every check counts.
const SCHEMA_V22: &str = r#"
ALTER TABLE items ADD COLUMN ignore_checks TEXT;
"#;

/// Who reviews the item's PR (`crate::item_reviewers`), as a JSON list, in
/// place of the repository's reviewers: none for those, `[]` for nobody.
const SCHEMA_V24: &str = r#"
ALTER TABLE items ADD COLUMN reviewers TEXT;
"#;

/// Files an item's workers added (`crate::worker_files`): results and
/// evidence, apart from the person's files in `attachments`.
const SCHEMA_V21: &str = r#"
-- One row per file. `asked_name` is the name the worker gave; `name` differs
-- from it when the item had that one already. `order_id` is empty on an
-- imported item, whose orders were another store's.
CREATE TABLE worker_files (
    id         TEXT PRIMARY KEY,
    item_id    INTEGER NOT NULL,
    order_id   INTEGER,
    step       TEXT NOT NULL,
    role       TEXT NOT NULL,
    name       TEXT NOT NULL,
    asked_name TEXT NOT NULL,
    note       TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    sha256     TEXT NOT NULL,
    content    BLOB NOT NULL,
    added_at   INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX worker_files_item_name ON worker_files(item_id, name);
"#;

const SCHEMA_V20: &str = r#"
-- The member of a group step this order is for; NULL for any other step.
ALTER TABLE orders ADD COLUMN member TEXT;
-- The item's last verified commit when the member answered.
ALTER TABLE orders ADD COLUMN reviewed_commit TEXT;
"#;

/// What the person was shown at each decision: the question EO Mini gave the
/// driver when it relayed it (`relayed`, JSON), and what the driver says it
/// put to the person (`shown`, its own words, from `decide`).
/// Branch settings per item and blockers that wait for a step (EO's
/// `wait: reached`). `base_branch` is the item's own base, none for the
/// repository's; `ticket` the outside ticket its branch was named from;
/// `stacked_on` the blocker whose branch the item was cut from.
/// The test profiles an item picked (`crate::profiles`), as a JSON list;
/// none for the whole suite.
/// Per lease: the agent EO Mini named and the model it asked for, the
/// host's own id for the worker the driver ran (`release`'s `worker_id`),
/// and whether that worker carried on from an earlier lap (1) or was
/// spawned fresh (0).
const SCHEMA_V18: &str = r#"
ALTER TABLE leases ADD COLUMN agent TEXT;
ALTER TABLE leases ADD COLUMN model TEXT;
ALTER TABLE leases ADD COLUMN worker_id TEXT;
ALTER TABLE leases ADD COLUMN continued INTEGER;
"#;

const SCHEMA_V17: &str = r#"
ALTER TABLE items ADD COLUMN test_profiles TEXT;
"#;

const SCHEMA_V16: &str = r#"
ALTER TABLE items ADD COLUMN base_branch TEXT;
ALTER TABLE items ADD COLUMN ticket TEXT;
ALTER TABLE items ADD COLUMN stacked_on INTEGER;
ALTER TABLE item_blockers ADD COLUMN wait TEXT NOT NULL DEFAULT 'finished';
ALTER TABLE item_blockers ADD COLUMN step TEXT;
"#;

const SCHEMA_V15: &str = r#"
ALTER TABLE decisions ADD COLUMN relayed TEXT;
ALTER TABLE decisions ADD COLUMN shown TEXT;
"#;

/// The call log: every MCP tool call `eom mcp` answered, with what came in,
/// what went back and how long it took, so a later look at a run can see
/// the briefs, prompts and replies EO Mini sent its agents (`src/calls.rs`).
const SCHEMA_V14: &str = r#"
-- One row per tool call. `args` and `reply` are JSON text, with anything that
-- looks like a secret redacted and each cut at calls::TEXT_MAX bytes
-- (`args_bytes` and `reply_bytes` are the sizes before the cut). `run_id` is
-- the call's `host_runs` row, `driver_id` the session's driver, when known.
CREATE TABLE calls (
    id          INTEGER PRIMARY KEY,
    at          INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    tool        TEXT NOT NULL,
    run_id      TEXT,
    driver_id   TEXT,
    item_id     INTEGER,
    order_id    INTEGER,
    is_error    INTEGER NOT NULL DEFAULT 0,
    args        TEXT NOT NULL DEFAULT '{}',
    args_bytes  INTEGER NOT NULL DEFAULT 0,
    reply       TEXT NOT NULL DEFAULT '',
    reply_bytes INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX calls_item ON calls(item_id, id);
CREATE INDEX calls_at ON calls(at);
"#;

/// An item the person paused: nothing new starts for it until they resume it.
const SCHEMA_V13: &str = r#"
-- When the person paused the item, and their words. NULL while it isn't paused.
ALTER TABLE items ADD COLUMN paused_at INTEGER;
ALTER TABLE items ADD COLUMN paused_quote TEXT;
"#;

/// A decision a scheduled tick put in its reply is offered again while it's
/// unanswered: EO Mini can't see whether the reply reached the person.
const SCHEMA_V12: &str = r#"
-- How many times scheduled ticks have offered this decision in their reply.
-- `watcher_reported_at` is when the last of them did.
ALTER TABLE decisions ADD COLUMN watcher_offers INTEGER NOT NULL DEFAULT 0;
"#;

/// The commit a reviewer approved, kept apart from the last one reviewed,
/// so `sync` can tell when what goes out is no longer what was approved.
const SCHEMA_V11: &str = r#"
-- The last verified commit when a reviewer last answered `approved`. NULL
-- until then, and for items made before this migration.
ALTER TABLE items ADD COLUMN approved_commit TEXT;
"#;

/// Slice 6.2: an item belongs to one of its project's repositories (plan §3).
const SCHEMA_V10: &str = r#"
-- The repository the item is worked in, by its name in the project's
-- registry entry. NULL for an item made before phase 6: the project's
-- first repository.
ALTER TABLE items ADD COLUMN repo TEXT;
"#;

/// Slice 5.4: failed jobs the driver judges first (plan §12).
const SCHEMA_V9: &str = r#"
-- Why a failed job failed: exit, bad_output, timeout, dead, setup, sandbox
-- or host_sandbox. It says whether the driver may judge the failure.
ALTER TABLE jobs ADD COLUMN cause TEXT;
-- What the driver may choose on this decision (a failed job, plan §12), as
-- JSON; NULL when the decision is the person's alone. The choices themselves
-- are `agent_decided` events.
ALTER TABLE decisions ADD COLUMN agent_offer TEXT;
"#;

/// Slice 2.5: replies the person approved, waiting to be posted (plan §5).
/// Slice 3.1: what each `eom mcp` saw of the agent host it ran under, for
/// the Codex experiment (plan §11) and `eom hosts`.
const SCHEMA_V8: &str = r#"
-- An item its owner's chat parked for the Codex scheduled tick (the watcher
-- driver), which may then work on it while the chat is still open.
ALTER TABLE items ADD COLUMN watcher_parked_at INTEGER;
-- When a scheduled tick put this decision in its reply, so it does so once.
ALTER TABLE decisions ADD COLUMN watcher_reported_at INTEGER;
"#;

const SCHEMA_V7: &str = r#"
-- One row per `eom mcp` process in this project: the client it answered,
-- the host process it ran under, whether it could write the data folder and
-- reach GitHub (so whether it ran outside the host's sandbox), and which
-- tools were called and with which `_meta` keys.
CREATE TABLE host_runs (
    id             TEXT PRIMARY KEY,
    started_at     INTEGER NOT NULL,
    pid            INTEGER NOT NULL,
    client         TEXT,
    client_version TEXT,
    protocol       TEXT,
    host           TEXT,
    host_pid       INTEGER,
    data_writable  INTEGER NOT NULL,
    sandbox_env    TEXT NOT NULL DEFAULT '',
    network        TEXT,
    calls          INTEGER NOT NULL DEFAULT 0,
    tools          TEXT NOT NULL DEFAULT '{}',
    meta_keys      TEXT NOT NULL DEFAULT '[]',
    first_call_at  INTEGER,
    last_call_at   INTEGER
) STRICT;
CREATE INDEX host_runs_started ON host_runs(started_at);
"#;

const SCHEMA_V6: &str = r#"
-- A reply to a PR comment. `approved` waits for `eom:reply-pr`; `blocked`
-- held a secret the scan found; `posted` went out; `dropped` the person
-- replaced or turned down.
CREATE TABLE replies (
    id          INTEGER PRIMARY KEY,
    item_id     INTEGER NOT NULL REFERENCES items(id),
    comment_id  TEXT NOT NULL,
    author      TEXT,
    comment_url TEXT,
    body        TEXT NOT NULL,
    state       TEXT NOT NULL CHECK (state IN ('approved', 'blocked', 'posted', 'dropped')),
    decision_id TEXT,
    created_at  INTEGER NOT NULL,
    posted_at   INTEGER,
    url         TEXT
) STRICT;
"#;

/// Slice 2.4: watch state, the PR as last seen, and the PR's branch (plan §10).
const SCHEMA_V5: &str = r#"
-- A watch step's state per item and step (plan §10): what the check script
-- has reported, handed back on its next run. `since` is when give_up_after
-- counts from: the item's last PR activity or person decision.
CREATE TABLE watches (
    item_id    INTEGER NOT NULL REFERENCES items(id),
    step       TEXT NOT NULL,
    state      TEXT NOT NULL DEFAULT '{}',
    since      INTEGER NOT NULL,
    checked_at INTEGER,
    failures   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (item_id, step)
) STRICT;
-- The PR as EO Mini last saw it: draft, open, closed or merged.
ALTER TABLE items ADD COLUMN pr_state TEXT;
-- The branch on the remote, when the person asked for a new PR (`new_pr`).
ALTER TABLE items ADD COLUMN pr_branch TEXT;
"#;

/// Slice 2.3: the item's pull request and what EO Mini last pushed (plan §5).
const SCHEMA_V4: &str = r#"
ALTER TABLE items ADD COLUMN pr_number INTEGER;
ALTER TABLE items ADD COLUMN pr_url TEXT;
-- The last verified commit EO Mini pushed to the item's branch on the remote.
ALTER TABLE items ADD COLUMN pushed_commit TEXT;
"#;

/// Slice 2.2: secret-scan findings and the secret store's names (plan §4).
const SCHEMA_V3: &str = r#"
-- Secret-scan findings on an item's commits (plan §4). `open` until a later
-- commit passes the scan or the person allows it; `allowed` findings are
-- skipped by every later scan of the item. `order_id` is the order whose
-- submission the scan stopped, so an allowed finding can be checked again
-- without a new worker.
CREATE TABLE findings (
    id           INTEGER PRIMARY KEY,
    item_id      INTEGER NOT NULL REFERENCES items(id),
    fingerprint  TEXT NOT NULL,
    rule         TEXT NOT NULL,
    path         TEXT NOT NULL,
    line         INTEGER NOT NULL,
    preview      TEXT NOT NULL,
    commit_sha   TEXT,
    order_id     INTEGER REFERENCES orders(id),
    state        TEXT NOT NULL CHECK (state IN ('open', 'allowed', 'resolved')),
    decision_id  TEXT,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;
CREATE INDEX findings_item ON findings(item_id, state);

-- The names of the secrets kept for this project and where each is kept;
-- never the values (plan §4).
CREATE TABLE secrets (
    name        TEXT PRIMARY KEY,
    backend     TEXT NOT NULL CHECK (backend IN ('keychain', 'secret_service', 'file')),
    created_at  INTEGER NOT NULL
) STRICT;
"#;

/// Slice 6: the `eom wait` listeners and the wake lines they printed (plan §11).
const SCHEMA_V2: &str = r#"
-- One row per `eom wait` process. It pairs with the agent session whose
-- host process it runs under, as `eom mcp` does for drivers.
CREATE TABLE listeners (
    id                  TEXT PRIMARY KEY,
    pid                 INTEGER NOT NULL,
    pid_start_time      INTEGER,
    host                TEXT,
    host_pid            INTEGER,
    host_pid_start_time INTEGER,
    started_at          INTEGER NOT NULL,
    heartbeat_at        INTEGER NOT NULL,
    ended_at            INTEGER
) STRICT;

-- What has been announced, so each line is printed once and then again on
-- the re-announce schedule. `subject` is like order:12:0 or decision:d_19.
CREATE TABLE announcements (
    subject     TEXT PRIMARY KEY,
    item_id     INTEGER NOT NULL REFERENCES items(id),
    first_at    INTEGER NOT NULL,
    last_at     INTEGER NOT NULL,
    count       INTEGER NOT NULL,
    listener_id TEXT
) STRICT;
"#;

/// How a store compares with this binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compat {
    Current,
    /// Older than this binary: `eom migrate` brings it up to date.
    NeedsMigration {
        from: u32,
    },
    /// Written by a newer eom that still speaks this binary's contract.
    NewerCompatible {
        version: u32,
    },
    /// Written by a newer eom with a newer contract: this binary must stop.
    NewerIncompatible {
        version: u32,
        contract: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migrated {
    pub from: u32,
    pub to: u32,
}

pub struct Store {
    conn: Connection,
    path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemSummary {
    pub key: String,
    pub title: String,
    pub state: String,
    pub step: Option<String>,
    pub waiting_on: String,
    /// The driver's choices on failed jobs since the person last decided
    /// (plan §12).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_choices: Vec<AgentChoice>,
}

/// One choice the driver made on a failed job (plan §12).
#[derive(Debug, Clone, Serialize)]
pub struct AgentChoice {
    pub decision: String,
    pub result: String,
    pub reason: String,
    /// The step whose job failed.
    pub step: Option<String>,
    pub cause: Option<String>,
    /// Which of the pipeline's agent_tries this was, and how many it allows.
    #[serde(rename = "try")]
    pub try_no: u64,
    pub of: u64,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingDecision {
    pub id: String,
    pub item: String,
    pub step: String,
    pub question: String,
    pub results: Vec<String>,
    /// What the worker asked, when the item stopped on its `ask`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_question: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub id: i64,
    pub at: i64,
    pub item: Option<String>,
    pub kind: String,
    pub data: serde_json::Value,
}

/// Turns on WAL mode, which every connection to a store or the registry
/// uses. On a new database, SQLite answers "database is locked" to a second
/// connection making the same switch at the same moment without waiting the
/// busy timeout, so this waits and tries again for up to five seconds. Once
/// the file is in WAL mode, which is kept in the file, the switch is a no-op.
pub(crate) fn use_wal(conn: &Connection) -> rusqlite::Result<()> {
    let mut tries = 0;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy && tries < 100 =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

/// Opens an existing database only to read. A WAL database needs its `-shm`
/// file, which SQLite makes when it's gone (the last connection to close
/// removes it), and inside a host's command sandbox it can't: every read
/// then fails, unless another eom has the database open just then. So where
/// that fails and no `-wal` file is left, which means the file itself holds
/// everything, this opens it as a file nobody changes. A command that lives
/// for a moment may do that; anything longer can write, and gets the first way.
pub(crate) fn open_to_read(path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let read = |c: &Connection| {
        c.busy_timeout(Duration::from_secs(5))?;
        c.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
    };
    let conn = Connection::open_with_flags(path, flags)?;
    match read(&conn) {
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::CannotOpen => {
            let mut wal = path.as_os_str().to_owned();
            wal.push("-wal");
            if std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0) {
                return Ok(conn);
            }
            let conn = Connection::open_with_flags(
                format!("{}?immutable=1", file_uri(path)),
                flags | OpenFlags::SQLITE_OPEN_URI,
            )?;
            read(&conn)?;
            Ok(conn)
        }
        // Any other trouble shows on the first real read, as it always did.
        _ => Ok(conn),
    }
}

/// A path as the `file:` address SQLite reads.
fn file_uri(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = if cfg!(windows) {
        format!("/{}", path.replace('\\', "/"))
    } else {
        path.into_owned()
    };
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' | b'~' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Store {
    /// Creates a new store (`0600`, in a `0700` folder) and runs every migration.
    pub fn create(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            paths::ensure_private_dir(dir)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(path)
            .with_context(|| format!("can't create the store at {}", path.display()))?;
        // On Unix the mode above did this; on Windows the store gets this account alone.
        #[cfg(windows)]
        paths::make_private(path, 0o600)
            .with_context(|| format!("can't set permissions on {}", path.display()))?;
        let mut store = Store::open(path)?;
        store.migrate()?;
        Ok(store)
    }

    /// Opens an existing store for reading and writing. Runs no migrations.
    pub fn open(path: &Path) -> Result<Store> {
        if !path.exists() {
            bail!("there's no store at {}", path.display());
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("can't open the store at {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        use_wal(&conn)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(Store {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Opens an existing store only to read, as `eom status` and `eom log` do:
    /// they may run inside a host's command sandbox.
    pub fn open_read_only(path: &Path) -> Result<Store> {
        if !path.exists() {
            bail!("there's no store at {}", path.display());
        }
        let conn = open_to_read(path)
            .with_context(|| format!("can't open the store at {}", path.display()))?;
        Ok(Store {
            conn,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        if self.schema_version()? == 0 {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// How this store compares with this binary.
    pub fn compat(&self) -> Result<Compat> {
        let version = self.schema_version()?;
        if version == SCHEMA_VERSION {
            return Ok(Compat::Current);
        }
        if version < SCHEMA_VERSION {
            return Ok(Compat::NeedsMigration { from: version });
        }
        let contract: u32 = self
            .meta("contract")?
            .and_then(|c| c.parse().ok())
            .unwrap_or(u32::MAX);
        if contract == CONTRACT {
            Ok(Compat::NewerCompatible { version })
        } else {
            Ok(Compat::NewerIncompatible { version, contract })
        }
    }

    /// Fails unless this binary can use the store as it is.
    pub fn ensure_usable(&self) -> Result<()> {
        match self.compat()? {
            Compat::Current | Compat::NewerCompatible { .. } => Ok(()),
            Compat::NeedsMigration { from } => bail!(
                "the store is at schema {from} and this eom needs {SCHEMA_VERSION}; run `eom migrate`"
            ),
            Compat::NewerIncompatible { version, contract } => bail!(
                "the store was written by a newer eom (schema {version}, contract {contract}); this eom speaks contract {CONTRACT}. Update eom, then restart the agent session"
            ),
        }
    }

    /// Runs the migrations this store hasn't had, each in its own transaction.
    pub fn migrate(&mut self) -> Result<Migrated> {
        let from = self.schema_version()?;
        if from > SCHEMA_VERSION {
            bail!(
                "the store is at schema {from}, newer than this eom knows ({SCHEMA_VERSION}); update eom"
            );
        }
        // Each step reads the schema again under the write lock, so two eom
        // processes migrating the same store at once take turns: the second
        // sees the first one's work and skips it rather than running it again.
        loop {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let Some(m) = MIGRATIONS.get(current as usize) else {
                break;
            };
            let version = current + 1;
            tx.execute_batch(m.sql)
                .with_context(|| format!("migration to schema {version} failed"))?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('contract', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [m.contract.to_string()],
            )?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('migrated_at', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [ids::now_ms().to_string()],
            )?;
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
        Ok(Migrated {
            from,
            to: SCHEMA_VERSION.max(from),
        })
    }

    /// The names of the store's tables.
    pub fn tables(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Appends one event to the log.
    pub fn append_event(
        &self,
        item_id: Option<i64>,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO events (item_id, at, kind, data) VALUES (?1, ?2, ?3, ?4)",
            params![item_id, ids::now_ms(), kind, data.to_string()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Keys of the items worked in the repository `repo` that are open or
    /// blocked, or whose cleanup or other job hasn't run yet; with `first`,
    /// also those made before phase 6, which have no repository.
    pub fn open_keys_in_repo(&self, repo: &str, first: bool) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.key FROM items i
             WHERE (i.repo = ?1 OR (i.repo IS NULL AND ?2))
               AND (i.state IN ('open', 'blocked')
                    OR EXISTS (SELECT 1 FROM jobs j WHERE j.item_id = i.id
                               AND j.state IN ('queued', 'running')))
             ORDER BY i.id",
        )?;
        let rows = stmt
            .query_map(params![repo, first], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    }

    /// What a blocked item still waits for, one line per open gate:
    /// "APP-1 to finish", "APP-2 to reach review".
    pub fn open_gates(&self, item_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BLOCKER_TEXT} FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
             WHERE b.item_id = ?1 AND {BLOCKER_OPEN} ORDER BY bi.id"
        ))?;
        let rows = stmt.query_map([item_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Open and blocked items, oldest first, with what each is waiting on.
    pub fn open_items(&self) -> Result<Vec<ItemSummary>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT i.id, i.key, i.title, i.state, i.step,
                    (SELECT d.id FROM decisions d WHERE d.item_id = i.id AND d.state IN ('pending', 'relayed') ORDER BY d.created_at LIMIT 1),
                    (SELECT j.kind FROM jobs j WHERE j.item_id = i.id AND j.state IN ('queued', 'running') ORDER BY j.created_at LIMIT 1),
                    (SELECT o.state FROM orders o WHERE o.item_id = i.id AND o.state IN ('open', 'leased', 'release_pending') ORDER BY o.id DESC LIMIT 1),
                    (SELECT group_concat({BLOCKER_TEXT}, ', ') FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id WHERE b.item_id = i.id AND {BLOCKER_OPEN}),
                    i.watcher_parked_at IS NOT NULL,
                    i.paused_at IS NOT NULL,
                    (SELECT group_concat(bi.key, ', ') FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
                     WHERE b.item_id = i.id AND {BLOCKER_FAILED}),
                    {},
                    (SELECT count(*) FROM orders o WHERE o.item_id = i.id AND o.state = 'leased')
             FROM items i
             WHERE i.state IN ('open', 'blocked')
             ORDER BY i.id",
            crate::transfer::EXPORTED
        ))?;
        let rows = stmt.query_map([], |r| {
            let state: String = r.get(3)?;
            let decision: Option<String> = r.get(5)?;
            let job: Option<String> = r.get(6)?;
            let order: Option<String> = r.get(7)?;
            let blockers: Option<String> = r.get(8)?;
            let parked: bool = r.get(9)?;
            let paused: bool = r.get(10)?;
            let failed: Option<String> = r.get(11)?;
            let workers: i64 = r.get(13)?;
            let waiting_on = if paused && r.get(12)? {
                crate::transfer::EXPORTED_WAITS.to_string()
            } else if paused {
                "you: it's paused; resume it to carry on".to_string()
            } else if let (true, None, Some(f)) = (state == "blocked", &blockers, &failed) {
                format!(
                    "you: {f} ended without success; start it anyway (item_unblock) or cancel it"
                )
            } else if let (true, Some(b)) = (state == "blocked", &blockers) {
                b.clone()
            } else if state == "blocked" {
                "other items".to_string()
            } else if let Some(d) = decision {
                format!("you (decision {d})")
            } else if let Some(j) = job {
                format!("EO Mini ({j})")
            } else {
                match order.as_deref() {
                    // Only a group step has several workers at once.
                    _ if workers > 1 => format!("{workers} workers"),
                    Some("leased") => "a worker".to_string(),
                    Some("release_pending") => "a worker to go quiet".to_string(),
                    Some("open") if parked => "the scheduled tick (parked)".to_string(),
                    Some("open") => "the agent session to pick it up".to_string(),
                    _ => "nothing yet".to_string(),
                }
            };
            Ok((
                r.get::<_, i64>(0)?,
                ItemSummary {
                    key: r.get(1)?,
                    title: r.get(2)?,
                    state,
                    step: r.get(4)?,
                    waiting_on,
                    agent_choices: Vec::new(),
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, mut summary) = row?;
            summary.agent_choices = self.agent_choices(id)?;
            out.push(summary);
        }
        Ok(out)
    }

    /// The driver's choices on an item's failed jobs since the person last
    /// decided, oldest first (plan §12). They're `agent_decided` events.
    pub fn agent_choices(&self, item_id: i64) -> Result<Vec<AgentChoice>> {
        let mut stmt = self.conn.prepare(
            "SELECT at, data FROM events
             WHERE item_id = ?1 AND kind = 'agent_decided'
               AND id > (SELECT COALESCE(MAX(id), 0) FROM events WHERE item_id = ?1 AND kind = 'decided')
             ORDER BY id",
        )?;
        let rows = stmt.query_map([item_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (at, data) = row?;
            let d: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
            let s = |k: &str| d[k].as_str().map(str::to_string);
            out.push(AgentChoice {
                decision: s("decision").unwrap_or_default(),
                result: s("result").unwrap_or_default(),
                reason: s("reason").unwrap_or_default(),
                step: s("failed_step"),
                cause: s("cause"),
                try_no: d["try"].as_u64().unwrap_or(0),
                of: d["of"].as_u64().unwrap_or(0),
                at: ids::format_ms(at),
            });
        }
        Ok(out)
    }

    /// An item's decisions, oldest first, with what was relayed, what the
    /// person was shown and what they chose (`eom decisions`).
    pub fn decisions_of(&self, key: &str) -> Result<Vec<DecisionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT d.id, d.step, d.state, d.question, d.worker_question, d.results,
                    d.created_at, d.relayed_at, d.relayed, d.shown, d.result, d.quote,
                    d.answer, d.channel, d.decided_at
             FROM decisions d JOIN items i ON i.id = d.item_id
             WHERE i.key = ?1 ORDER BY d.created_at, d.id",
        )?;
        let rows = stmt.query_map([key], |r| {
            let json = |v: Option<String>| {
                v.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            };
            Ok(DecisionRecord {
                id: r.get(0)?,
                step: r.get(1)?,
                state: r.get(2)?,
                question: r.get(3)?,
                worker_question: r.get(4)?,
                results: json(r.get(5)?).unwrap_or_default(),
                created_at: r.get(6)?,
                relayed_at: r.get(7)?,
                relayed: json(r.get(8)?),
                shown: r.get(9)?,
                result: r.get(10)?,
                quote: r.get(11)?,
                answer: r.get(12)?,
                channel: r.get(13)?,
                decided_at: r.get(14)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Decisions the person hasn't made yet. An exported item's question is
    /// asked where the item goes on, so it isn't among them.
    pub fn pending_decisions(&self) -> Result<Vec<PendingDecision>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT d.id, i.key, d.step, d.question, d.results, d.worker_question
             FROM decisions d JOIN items i ON i.id = d.item_id
             WHERE d.state IN ('pending', 'relayed') AND NOT {}
             ORDER BY d.created_at",
            crate::transfer::EXPORTED
        ))?;
        let rows = stmt.query_map([], |r| {
            let results: String = r.get(4)?;
            Ok(PendingDecision {
                id: r.get(0)?,
                item: r.get(1)?,
                step: r.get(2)?,
                question: r.get(3)?,
                results: serde_json::from_str(&results).unwrap_or_default(),
                worker_question: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Open items whose owning agent session has ended, or that have no
    /// owner. The next session to call `next` picks them up.
    pub fn orphaned(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.key, i.owner_driver_id, d.pid, d.pid_start_time, d.ended_at
             FROM items i LEFT JOIN drivers d ON d.id = i.owner_driver_id
             WHERE i.state IN ('open', 'blocked') ORDER BY i.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, owner, pid, start, ended) = row?;
            let orphan = match (owner, pid, ended) {
                (None, _, _) | (_, _, Some(_)) => true,
                (Some(_), Some(pid), None) => !crate::proc::alive(pid as u32, start),
                (Some(_), None, None) => false,
            };
            if orphan {
                out.push(key);
            }
        }
        Ok(out)
    }

    /// Whether an item with this key exists.
    pub fn item_exists(&self, key: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM items WHERE key = ?1", [key], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The event log, oldest first, for one item or the whole project.
    pub fn events(&self, item_key: Option<&str>) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.at, i.key, e.kind, e.data
             FROM events e LEFT JOIN items i ON i.id = e.item_id
             WHERE ?1 IS NULL OR i.key = ?1
             ORDER BY e.id",
        )?;
        let rows = stmt.query_map([item_key], |r| {
            let data: String = r.get(4)?;
            Ok(Event {
                id: r.get(0)?,
                at: r.get(1)?,
                item: r.get(2)?,
                kind: r.get(3)?,
                data: serde_json::from_str(&data).unwrap_or(serde_json::Value::String(data)),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Direct access for tests and later slices.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Every store under the data folder.
pub fn all_store_paths() -> Result<Vec<PathBuf>> {
    let dir = paths::projects_dir()?;
    let mut out: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("store.db"))
            .filter(|p| p.is_file())
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("can't read {}", dir.display())),
    };
    out.sort();
    Ok(out)
}

/// One decision, for `eom decisions`.
#[derive(Debug, Clone, Serialize)]
pub struct DecisionRecord {
    pub id: String,
    pub step: String,
    pub state: String,
    pub question: String,
    pub worker_question: Option<String>,
    pub results: serde_json::Value,
    pub created_at: i64,
    pub relayed_at: Option<i64>,
    /// What EO Mini gave the driver to ask the person.
    pub relayed: Option<serde_json::Value>,
    /// What the driver says it put to the person.
    pub shown: Option<String>,
    pub result: Option<String>,
    pub quote: Option<String>,
    pub answer: Option<String>,
    pub channel: Option<String>,
    pub decided_at: Option<i64>,
}
