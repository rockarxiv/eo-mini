//! Retries and blocked items (review finding 9): one request_id makes one
//! item even when calls race, a blocked item's new rules are checked like a
//! new item's, and an item whose blocker ended without success starts only
//! on the person's word.

mod common;

use common::client::Client;
use common::work::*;
use common::*;
use eom::engine::NewItem;
use serde_json::json;

/// No person step: before this fix it started by itself after a failed
/// blocker.
const AUTO: &str = "name: Auto
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: done, failed: done }
  - id: done
    kind: done
    outcome: success
    cleanup: [worktree]
";

fn hold(blocked_by: Vec<String>, pipeline: &str) -> NewItem {
    NewItem {
        title: "Add a greeting".into(),
        pipeline: Some(pipeline.into()),
        blocked_by,
        ..NewItem::default()
    }
}

fn events(engine: &eom::engine::Engine, key: &str, kind: &str) -> Vec<serde_json::Value> {
    let id = engine.item(key).unwrap().id;
    let mut stmt = engine
        .store
        .conn()
        .prepare("SELECT data FROM events WHERE item_id = ?1 AND kind = ?2 ORDER BY id")
        .unwrap();
    stmt.query_map(rusqlite::params![id, kind], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
        .collect()
}

#[test]
fn racing_calls_with_one_request_id_get_one_item() {
    let repo = Repo::new(&[]);
    let dir = repo.dir.clone();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let dir = dir.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let eom::project::Found::Project(p) = eom::project::Project::find(&dir) else {
                    panic!("not a project");
                };
                let engine = eom::engine::Engine::open(*p, eom_bin()).unwrap();
                barrier.wait();
                engine
                    .create_item(&NewItem {
                        title: "Once".into(),
                        pipeline: Some("hold".into()),
                        request_id: Some("same-request".into()),
                        ..NewItem::default()
                    })
                    .map(|c| (c.key, c.created))
                    .map_err(|e| format!("{e:#}"))
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for r in &results {
        assert!(r.is_ok(), "{results:?}");
    }
    let keys: std::collections::BTreeSet<_> = results
        .iter()
        .map(|r| r.as_ref().unwrap().0.clone())
        .collect();
    assert_eq!(keys.len(), 1, "{results:?}");
    let made = results.iter().filter(|r| r.as_ref().unwrap().1).count();
    assert_eq!(made, 1, "{results:?}");
    let n: i64 = repo
        .engine()
        .store
        .conn()
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_failed_blocker_holds_an_item_until_the_person_says_to_start_it() {
    let repo = Repo::new(&[]);
    std::fs::write(repo.dir.join("eom/pipelines/auto.yaml"), AUTO).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "auto"]);
    let engine = repo.engine();
    let first = engine.create_item(&hold(vec![], "hold")).unwrap().key;
    let second = engine
        .create_item(&hold(vec![first.clone()], "auto"))
        .unwrap()
        .key;
    assert_eq!(engine.item(&second).unwrap().state, "blocked");
    wait_for_jobs(&engine, &first);
    engine
        .cancel_item(&first, Some("not needed"), Some("cancel it"))
        .unwrap();
    wait_for_jobs(&engine, &first);
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    // Held, not started, with one event saying why.
    let item = engine.item(&second).unwrap();
    assert_eq!(item.state, "blocked");
    assert_eq!(item.step, None);
    let held = events(&engine, &second, "blocker_failed");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["abandoned_blockers"][0], first.as_str());
    let waiting = engine.waiting_on(&item).unwrap();
    assert!(waiting.contains("ended without success"), "{waiting}");
    assert!(waiting.contains("item_unblock"), "{waiting}");

    // The driver hears it as the person's to decide.
    let d = Driver::start(&engine);
    let v = d.next(&engine, &second);
    assert!(v.to_string().contains("item_unblock"), "{v}");

    // Only the person's words start it.
    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call("item_unblock", json!({ "item": second, "quote": "" }));
    assert!(err, "{v}");
    let (v, err) = c.call(
        "item_unblock",
        json!({ "item": second, "quote": "start it anyway" }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["status"], "started");
    let started = events(&engine, &second, "item_unblocked");
    assert_eq!(started[0]["override"]["quote"], "start it anyway");
    assert_ne!(engine.item(&second).unwrap().state, "blocked");

    let (v, err) = c.call("item_unblock", json!({ "item": second, "quote": "again" }));
    assert!(err, "{v}");
}

#[test]
fn an_item_still_waiting_on_open_blockers_cant_be_unblocked() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let first = engine.create_item(&hold(vec![], "hold")).unwrap().key;
    let second = engine
        .create_item(&hold(vec![first.clone()], "hold"))
        .unwrap()
        .key;
    let e = engine
        .unblock_item(&second, "go", "cli")
        .unwrap_err()
        .to_string();
    assert!(e.contains("still waits for"), "{e}");
}

#[test]
fn a_blocked_items_new_rules_are_checked_like_a_new_items() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let first = engine.create_item(&hold(vec![], "hold")).unwrap().key;
    let second = engine
        .create_item(&hold(vec![first.clone()], "hold"))
        .unwrap()
        .key;
    let made_with = engine.item(&second).unwrap().snapshot_id;
    // The base branch's hold.yaml now parses but doesn't validate: a route
    // to a step that isn't there.
    std::fs::write(
        repo.dir.join("eom/pipelines/hold.yaml"),
        HOLD.replace("keep: done", "keep: nowhere"),
    )
    .unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "broken hold"]);

    wait_for_jobs(&engine, &first);
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'done', outcome = 'success', step = NULL WHERE key = ?1",
            [&first],
        )
        .unwrap();
    engine.tick().unwrap();
    let item = engine.item(&second).unwrap();
    assert_eq!(item.state, "open");
    assert_eq!(
        item.snapshot_id, made_with,
        "kept the rules it was made with"
    );
    let started = events(&engine, &second, "item_unblocked");
    let note = started[0]["rules_note"].as_str().unwrap();
    assert!(note.contains("has problems"), "{note}");
    assert!(note.contains("keeps the rules it was made with"), "{note}");
}
