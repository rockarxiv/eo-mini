//! The project store: migrations from empty, compatibility with other binaries, the data model.

use eom::contract::CONTRACT;
use eom::store::{Compat, SCHEMA_VERSION, Store};
use rusqlite::{Connection, params};

fn fresh() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("projects/p_test-abc/store.db");
    (tmp, path)
}

const TABLES: &[&str] = &[
    "claims",
    "decisions",
    "drivers",
    "entries",
    "events",
    "item_blockers",
    "items",
    "leases",
    "meta",
    "orders",
    "outbox",
    "jobs",
    "snapshots",
];

#[test]
fn migrates_from_an_empty_store() {
    let (_tmp, path) = fresh();
    // An empty SQLite file, as a crashed first run might leave.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Connection::open(&path).unwrap();

    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 0);
    assert!(matches!(
        store.compat().unwrap(),
        Compat::NeedsMigration { from: 0 }
    ));
    assert!(store.ensure_usable().is_err());

    let m = store.migrate().unwrap();
    assert_eq!((m.from, m.to), (0, SCHEMA_VERSION));
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(matches!(store.compat().unwrap(), Compat::Current));
    store.ensure_usable().unwrap();
    assert_eq!(store.meta("contract").unwrap(), Some(CONTRACT.to_string()));
    assert!(store.meta("migrated_at").unwrap().is_some());

    let tables = store.tables().unwrap();
    for t in TABLES {
        assert!(
            tables.iter().any(|x| x == t),
            "missing table {t}: {tables:?}"
        );
    }
}

#[test]
fn migrating_twice_changes_nothing() {
    let (_tmp, path) = fresh();
    let mut store = Store::create(&path).unwrap();
    let before = store.tables().unwrap();
    let m = store.migrate().unwrap();
    assert_eq!((m.from, m.to), (SCHEMA_VERSION, SCHEMA_VERSION));
    assert_eq!(store.tables().unwrap(), before);
}

#[test]
fn the_store_is_private() {
    let (_tmp, path) = fresh();
    Store::create(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file, 0o600);
        assert_eq!(dir, 0o700);
    }
    // On Windows, an access list with one entry: this account.
    #[cfg(windows)]
    for p in [path.as_path(), path.parent().unwrap()] {
        let out = std::process::Command::new("icacls")
            .arg(p)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let user = std::env::var("USERNAME").unwrap().to_ascii_lowercase();
        let entries: Vec<&str> = text.lines().filter(|l| l.contains(":(")).collect();
        assert_eq!(entries.len(), 1, "{text}");
        assert!(
            entries[0]
                .to_ascii_lowercase()
                .contains(&format!("\\{user}:")),
            "{text}"
        );
    }
}

#[test]
fn a_newer_store_with_the_same_contract_is_usable() {
    let (_tmp, path) = fresh();
    let store = Store::create(&path).unwrap();
    store
        .conn()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(matches!(
        store.compat().unwrap(),
        Compat::NewerCompatible { .. }
    ));
    store.ensure_usable().unwrap();

    // But this binary won't migrate a store it doesn't know.
    let mut store = Store::open(&path).unwrap();
    assert!(store.migrate().is_err());
}

#[test]
fn a_newer_store_with_another_contract_is_refused() {
    let (_tmp, path) = fresh();
    let store = Store::create(&path).unwrap();
    store
        .conn()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    store
        .set_meta("contract", &(CONTRACT + 1).to_string())
        .unwrap();
    assert!(matches!(
        store.compat().unwrap(),
        Compat::NewerIncompatible { .. }
    ));
    let err = store.ensure_usable().unwrap_err().to_string();
    assert!(err.contains("newer eom"), "{err}");
}

#[test]
fn the_event_log_is_append_only() {
    let (_tmp, path) = fresh();
    let store = Store::create(&path).unwrap();
    let id = store
        .append_event(None, "test", &serde_json::json!({ "n": 1 }))
        .unwrap();
    assert!(
        store
            .conn()
            .execute("UPDATE events SET kind = 'changed' WHERE id = ?1", [id])
            .is_err()
    );
    assert!(store.conn().execute("DELETE FROM events", []).is_err());
    assert_eq!(store.events(None).unwrap().len(), 1);
}

#[test]
fn read_only_opens_cant_write() {
    let (_tmp, path) = fresh();
    Store::create(&path).unwrap();
    let ro = Store::open_read_only(&path).unwrap();
    assert!(
        ro.append_event(None, "test", &serde_json::json!({}))
            .is_err()
    );
    assert!(ro.open_items().unwrap().is_empty());
    assert!(ro.pending_decisions().unwrap().is_empty());
}

/// Writes one of everything in the phase 1 data model, so the schema is
/// known to hold what later slices will store.
#[test]
fn holds_the_phase_1_data_model() {
    let (_tmp, path) = fresh();
    let store = Store::create(&path).unwrap();
    let c = store.conn();
    let now = 1_765_000_000_000_i64;

    c.execute(
        "INSERT INTO drivers (id, kind, host, pid, pid_start_time, created_at, last_seen_at)
         VALUES ('d_1', 'interactive', 'claude-code', 4242, 1765000000, ?1, ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO snapshots (content, content_hash, created_at) VALUES ('{}', 'h1', ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO items (key, title, pipeline, snapshot_id, state, step, owner_driver_id,
                            return_step, step_attempts, cycles, created_at, updated_at)
         VALUES ('EOM-1', 'Add a flag', 'minimal', 1, 'open', 'needs-attention', 'd_1',
                 'review', 2, 1, ?1, ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO items (key, title, pipeline, state, created_at, updated_at)
         VALUES ('EOM-2', 'Follow-up', 'minimal', 'blocked', ?1, ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO item_blockers (item_id, blocker_id) VALUES (2, 1)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO entries (item_id, step, from_step, result, kind, created_at)
         VALUES (1, 'implement', 'review', 'changes_requested', 'rework', ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO orders (token_id, item_id, step, entry_id, state, generation, created_at)
         VALUES ('tok', 1, 'implement', 1, 'leased', 2, ?1)",
        [now],
    )
    .unwrap();
    for g in 1..=2 {
        c.execute(
            "INSERT INTO leases (order_id, generation, driver_id, started_at, renewed_at, expires_at)
             VALUES (1, ?1, 'd_1', ?2, ?2, ?2)",
            params![g, now],
        )
        .unwrap();
    }
    // A generation is recorded once.
    assert!(c
        .execute(
            "INSERT INTO leases (order_id, generation, driver_id, started_at, renewed_at, expires_at)
             VALUES (1, 2, 'd_1', ?1, ?1, ?1)",
            [now],
        )
        .is_err());
    c.execute(
        "INSERT INTO decisions (id, item_id, step, question, results, state, created_at)
         VALUES ('q_1', 1, 'needs-attention', 'Retry?', '[\"retry\",\"abandon\"]', 'pending', ?1)",
        [now],
    )
    .unwrap();
    c.execute(
        "INSERT INTO jobs (id, item_id, kind, state, not_before, safe_to_repeat, created_at)
         VALUES ('j_1', 1, 'script', 'queued', ?1, 1, ?1)",
        [now],
    )
    .unwrap();
    c.execute("INSERT INTO claims VALUES ('job:j_1', 'd_1', ?1)", [now])
        .unwrap();
    c.execute(
        "INSERT INTO outbox (item_id, kind, payload, marker_nonce, state, created_at)
         VALUES (1, 'pr_comment', '{}', 'n1', 'pending', ?1)",
        [now],
    )
    .unwrap();
    // Outbox markers deduplicate.
    assert!(
        c.execute(
            "INSERT INTO outbox (item_id, kind, payload, marker_nonce, state, created_at)
             VALUES (1, 'pr_comment', '{}', 'n1', 'pending', ?1)",
            [now],
        )
        .is_err()
    );
    // States are checked.
    assert!(
        c.execute(
            "INSERT INTO items (key, title, pipeline, state, created_at, updated_at)
             VALUES ('EOM-3', 'x', 'minimal', 'running', ?1, ?1)",
            [now],
        )
        .is_err()
    );
    // References are checked.
    assert!(c
        .execute(
            "INSERT INTO entries (item_id, step, result, kind, created_at) VALUES (99, 's', 'r', 'k', ?1)",
            [now],
        )
        .is_err());

    store
        .append_event(Some(1), "moved", &serde_json::json!({"to": "implement"}))
        .unwrap();

    let open = store.open_items().unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(store.pending_decisions().unwrap().len(), 1);
    assert!(store.item_exists("EOM-1").unwrap());
    let events = store.events(Some("EOM-1")).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].item.as_deref(), Some("EOM-1"));
}

#[test]
fn creating_a_store_from_several_processes_at_once_migrates_it_once() {
    for _ in 0..20 {
        let (_tmp, path) = fresh();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let creates: Vec<_> = (0..8)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    Store::create(&path).map(|s| s.schema_version().unwrap())
                })
            })
            .collect();
        for create in creates {
            let version = create.join().unwrap().unwrap();
            assert_eq!(version, SCHEMA_VERSION);
        }
    }
}
