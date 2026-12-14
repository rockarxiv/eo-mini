//! Pausing an item on the person's word (review finding 5): a durable stop,
//! kept in the store, that holds across a chat that ends, a restarted
//! `eom mcp` and the scheduled tick, until the person resumes it. It differs
//! from a park (the tick carries the item on) and a cancel (the item ends).

mod common;

use std::process::{Child, Command};

use common::client::Client;
use common::work::*;
use common::*;
use serde_json::{Value, json};

/// A chat: a process standing in for its session, and its `eom mcp`.
struct Chat {
    session: Child,
    client: Client,
}

impl Chat {
    fn open(dir: &std::path::Path) -> Chat {
        let session = Command::new("sleep").arg("600").spawn().unwrap();
        let mut cmd = Command::new(eom_bin());
        cmd.arg("mcp").env("EOM_HOST_PID", session.id().to_string());
        let client = Client::spawn(cmd, dir, "codex-mcp-client");
        Chat { session, client }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        let (v, err) = self.client.call(tool, args);
        assert!(!err, "{tool}: {v}");
        v
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let _ = self.session.kill();
        let _ = self.session.wait();
    }
}

#[test]
fn a_paused_item_stays_paused_across_a_chat_that_ends_and_the_tick() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut chat = Chat::open(&repo.dir);
    let key = chat.call("item_create", json!({ "title": "Add a greeting" }))["key"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_step(&engine, &key, "implement");

    // The quote is required.
    let (v, err) = chat
        .client
        .call("item_pause", json!({ "item": key, "quote": "" }));
    assert!(err, "{v}");
    let v = chat.call(
        "item_pause",
        json!({ "item": key, "quote": "hold APP-1 for now" }),
    );
    assert_eq!(v["status"], "paused", "{v}");
    let v = chat.call("item_pause", json!({ "item": key, "quote": "hold it" }));
    assert_eq!(v["status"], "already_paused", "{v}");

    // No worker for it, here or anywhere else.
    let v = chat.call("next", json!({}));
    assert_eq!(v["kind"], "paused", "{v}");
    assert_eq!(v["paused_by"], "hold APP-1 for now", "{v}");
    drop(chat);

    let mut tick = Client::start_as(&repo.dir, "codex-mcp-client");
    let (v, err) = tick.call("poll", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["state"], "idle", "{v}");
    let (v, err) = tick.call("next", json!({ "driver": "watcher" }));
    assert!(!err, "{v}");
    assert_ne!(v["kind"], "spawn_subagent", "{v}");
    drop(tick);

    let mut chat = Chat::open(&repo.dir);
    let v = chat.call("next", json!({}));
    assert_eq!(v["kind"], "paused", "{v}");
    let d = chat.call("item_detail", json!({ "key": key }));
    assert!(d["paused_at"].is_string(), "{d}");
    let s = chat.call("project_status", json!({}));
    assert!(s.to_string().contains("it's paused"), "{s}");
    let paused: Vec<Value> = events(&engine, &key)
        .into_iter()
        .filter(|(k, _)| k == "item_paused")
        .map(|(_, d)| d)
        .collect();
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0]["quote"], "hold APP-1 for now");

    // Resumed on the person's word, it goes on from where it was.
    let v = chat.call(
        "item_resume",
        json!({ "item": key, "quote": "carry on with APP-1" }),
    );
    assert_eq!(v["status"], "resumed", "{v}");
    assert!(engine.item(&key).unwrap().paused_at.is_none());
    let v = chat.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert!(
        events(&engine, &key)
            .iter()
            .any(|(k, d)| k == "item_resumed" && d["quote"] == "carry on with APP-1")
    );
}

#[test]
fn a_paused_items_jobs_wait_and_its_cancel_still_cleans_up() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let new = |title: &str, blocked_by: Vec<String>| {
        engine
            .create_item(&eom::engine::NewItem {
                title: title.into(),
                blocked_by,
                ..eom::engine::NewItem::default()
            })
            .unwrap()
            .key
    };
    let first = new("Add a greeting", vec![]);
    let second = new("Add a farewell", vec![first.clone()]);
    engine
        .pause_item(&second, "wait on the farewell", "terminal")
        .unwrap();
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'done', outcome = 'success', step = NULL WHERE key = ?1",
            [&first],
        )
        .unwrap();

    // It unblocks into its first step, but its worktree job doesn't start.
    for _ in 0..3 {
        engine.tick().unwrap();
    }
    assert_eq!(engine.item(&second).unwrap().state, "open");
    assert_eq!(
        job_states(&engine, &second),
        vec![("script".to_string(), "queued".to_string())]
    );

    // Resumed, it starts.
    engine
        .resume_item(&second, "go ahead with the farewell", "terminal")
        .unwrap();
    wait_for_step(&engine, &second, "implement");

    // Paused again and cancelled, it still ends and cleans up.
    engine.pause_item(&second, "stop that", "terminal").unwrap();
    engine
        .cancel_item(&second, Some("not needed"), Some("cancel it"))
        .unwrap();
    eventually("the cleanup", || {
        let _ = engine.tick();
        !busy(&engine, &second)
    });
    assert_eq!(engine.item(&second).unwrap().state, "done");
    assert!(!repo.worktree(&second).exists());
}
