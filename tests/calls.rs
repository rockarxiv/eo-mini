//! The call log: every tool call `eom mcp` answers is kept with what came
//! in, what went back and how long it took, so a later look at a run sees
//! the orders, briefs and replies EO Mini sent its agents. `item_calls` and
//! `eom calls` read it a page at a time.

mod common;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

fn logged(engine: &eom::engine::Engine, tool: &str) -> i64 {
    engine
        .store
        .conn()
        .query_row("SELECT COUNT(*) FROM calls WHERE tool = ?1", [tool], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn every_call_is_logged_with_what_went_back() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut c = Client::start_as(&repo.dir, "claude-code");

    let (created, err) = c.call(
        "item_create",
        json!({ "title": "Add a greeting", "pipeline": "loop" }),
    );
    assert!(!err, "{created}");
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    let token = v["order"].as_str().unwrap().to_string();
    let (b, err) = c.call("brief", json!({ "order_token": token }));
    assert!(!err, "{b}");
    // A refused answer is logged as an error, with the reason sent back.
    let (bad, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "nonsense" } }),
    );
    assert!(err, "{bad}");
    let (s, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "no_change", "reason": "It already greets." } }),
    );
    assert!(!err, "{s}");

    // Calls are logged behind their answers.
    eventually("the calls to be logged", || {
        logged(&engine, "submit") == 2
            && logged(&engine, "brief") == 1
            && logged(&engine, "next") >= 1
    });

    // The brief is kept as EO Mini sent it, tied to its item and order.
    let (page, err) = c.call(
        "item_calls",
        json!({ "key": "APP-1", "tool": "brief", "full": true }),
    );
    assert!(!err, "{page}");
    let calls = page["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1, "{page}");
    let brief = &calls[0];
    assert_eq!(brief["item"], "APP-1");
    assert!(brief["order_id"].is_i64(), "{brief}");
    assert_eq!(brief["args"]["order_token"], token);
    assert_eq!(brief["reply"]["instructions"], b["instructions"]);
    assert!(brief["duration_ms"].is_i64());

    // Both submits, newest first: the reply to the taken one, then the refusal.
    let (page, _) = c.call(
        "item_calls",
        json!({ "key": "APP-1", "tool": "submit", "full": true }),
    );
    let calls = page["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2, "{page}");
    assert_eq!(calls[0]["is_error"], false);
    assert_eq!(calls[0]["reply"]["step"], s["step"]);
    assert_eq!(calls[1]["is_error"], true);
    assert!(
        calls[1]["reply"]["error"]
            .as_str()
            .unwrap()
            .contains("schema"),
        "{page}"
    );

    // The order next handed out is there too, and a page at a time.
    let (page, _) = c.call("item_calls", json!({ "limit": 1 }));
    assert_eq!(page["calls"].as_array().unwrap().len(), 1);
    assert!(page["next_cursor"].is_string(), "{page}");
    let (all, _) = c.call("item_calls", json!({ "tool": "next", "limit": 50 }));
    let nexts: Vec<&Value> = all["calls"].as_array().unwrap().iter().collect();
    assert!(
        nexts.iter().any(|n| n["reply"]
            .as_str()
            .is_some_and(|r| r.contains("spawn_subagent"))),
        "{all}"
    );
    // Reading the log isn't logged.
    assert_eq!(logged(&engine, "item_calls"), 0);

    // The session's host run is recorded, and each call points at it.
    let runs: i64 = engine
        .store
        .conn()
        .query_row("SELECT COUNT(*) FROM host_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 1);
    let unlinked: i64 = engine
        .store
        .conn()
        .query_row("SELECT COUNT(*) FROM calls WHERE run_id IS NULL", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(unlinked, 0);

    // `eom calls` reads the same log.
    let out = eom(&repo.dir, &["calls", "APP-1", "--tool", "brief"]);
    assert!(out.status.success(), "{}", text(&out));
    let t = text(&out);
    assert!(t.contains("brief APP-1 order"), "{t}");
    let out = eom(&repo.dir, &["calls", "APP-1", "--json"]);
    let v: Value = serde_json::from_str(&text(&out)).unwrap();
    assert!(v["calls"].as_array().unwrap().len() >= 4, "{v}");
}

#[test]
fn calls_are_logged_in_the_order_they_were_answered() {
    const CALLS: i64 = 200;
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let sent: Vec<String> = (0..CALLS).map(|i| format!("NONE-{i}")).collect();
    for key in &sent {
        c.call("item_detail", json!({ "key": key }));
    }
    eventually("the calls to be logged", || {
        logged(&engine, "item_detail") == CALLS
    });
    let mut stmt = engine
        .store
        .conn()
        .prepare("SELECT args ->> 'key' FROM calls WHERE tool = 'item_detail' ORDER BY id")
        .unwrap();
    let kept: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(kept, sent);
}

#[test]
fn secrets_are_redacted_and_long_texts_cut() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let big = "x".repeat(eom::calls::TEXT_MAX + 5000);
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    engine
        .store
        .record_call(&eom::calls::Call {
            at: 1_000,
            duration_ms: 3,
            tool: "item_note",
            run_id: None,
            driver_id: None,
            args: &json!({ "quote": format!("use {secret}") }),
            reply: &json!(big),
            is_error: false,
        })
        .unwrap();
    let page = engine
        .store
        .calls(&eom::calls::CallQuery {
            limit: 10,
            full: true,
            ..Default::default()
        })
        .unwrap();
    let c = &page.calls[0];
    assert!(!c.args.to_string().contains(secret), "{:?}", c.args);
    let reply = c.reply.as_str().unwrap();
    assert!(reply.len() < eom::calls::TEXT_MAX + 100);
    assert!(reply.ends_with("more bytes]"));
    assert_eq!(c.reply_bytes, big.len() as i64);

    // Calls older than the keep period go when the log is pruned.
    let pruned = engine
        .store
        .prune_calls(1_000 + (eom::calls::KEEP_DAYS + 1) * 24 * 3600 * 1000)
        .unwrap();
    assert_eq!(pruned, 1);
}

#[test]
fn a_decision_keeps_what_was_asked_and_what_the_person_was_shown() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (created, err) = c.call(
        "item_create",
        json!({ "title": "Hold it", "pipeline": "hold" }),
    );
    assert!(!err, "{created}");
    let mut asked = json!(null);
    eventually("the person to be asked", || {
        let (v, _) = c.call("next", json!({}));
        let found = v["kind"] == "needs_person";
        if found {
            asked = v;
        }
        found
    });
    assert!(
        asked["rule"].as_str().unwrap().contains("pass as shown"),
        "{asked}"
    );
    let id = asked["decision_id"].as_str().unwrap().to_string();
    let (d, err) = c.call(
        "decide",
        json!({
            "decision_id": id,
            "result": "keep",
            "quote": "keep it",
            "shown": "APP-1's worktree is ready. Keep it or abandon it?",
        }),
    );
    assert!(!err, "{d}");

    let ds = engine.store.decisions_of("APP-1").unwrap();
    assert_eq!(ds.len(), 1);
    let d = &ds[0];
    assert_eq!(d.relayed.as_ref().unwrap()["question"], asked["question"]);
    assert_eq!(
        d.shown.as_deref(),
        Some("APP-1's worktree is ready. Keep it or abandon it?")
    );
    assert_eq!(d.quote.as_deref(), Some("keep it"));
    let out = text(&eom(&repo.dir, &["decisions", "APP-1"]));
    for part in [
        "asked: ",
        "shown: APP-1's worktree is ready",
        "chose: keep (by mcp)",
        "their words: keep it",
    ] {
        assert!(out.contains(part), "{part} missing from:\n{out}");
    }
    let log = text(&eom(&repo.dir, &["log", "APP-1"]));
    assert!(log.contains("\"shown\":\"APP-1's worktree"), "{log}");
}
