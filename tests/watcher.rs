//! The Codex scheduled tick as the watcher driver (slice 3.3, plan §7, §11):
//! `poll` says whether there's work, `next(driver: "watcher")` carries on
//! items whose chat is gone or that a chat parked, under one claim, without
//! taking them over, and reports a pending decision once instead of asking.

mod common;

use std::process::{Child, Command};

use common::client::Client;
use common::*;
use serde_json::{Value, json};

/// A fake Codex chat: a process standing in for its session, and its `eom mcp`.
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

    /// The chat ends.
    fn close(mut self) {
        let _ = self.session.kill();
        let _ = self.session.wait();
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let _ = self.session.kill();
        let _ = self.session.wait();
    }
}

/// A scheduled tick: a new chat whose `eom mcp` is its own driver.
fn tick(dir: &std::path::Path) -> Client {
    Client::start_as(dir, "codex-mcp-client")
}

fn call(c: &mut Client, tool: &str, args: Value) -> Value {
    let (v, err) = c.call(tool, args);
    assert!(!err, "{tool}: {v}");
    v
}

fn watcher_next(c: &mut Client) -> Value {
    let v = call(c, "next", json!({ "driver": "watcher" }));
    assert_eq!(v["contract"], eom::contract::CONTRACT, "{v}");
    v
}

fn create(chat: &mut Chat, pipeline: &str) -> String {
    let v = chat.call(
        "item_create",
        json!({ "title": "Add a flag", "pipeline": pipeline }),
    );
    v["key"].as_str().unwrap().to_string()
}

#[test]
fn a_tick_carries_on_an_item_whose_chat_ended_without_taking_it_over() {
    let repo = Repo::new(&[]);
    let mut owner = Chat::open(&repo.dir);
    let key = create(&mut owner, "loop");

    // While the chat is open, the item is the chat's: no work for a tick.
    let mut a = tick(&repo.dir);
    let p = call(&mut a, "poll", json!({}));
    assert_eq!(p["work"], false, "{p}");
    assert_eq!(p["rule"], "No work for the scheduled tick. Stop here.");
    owner.close();

    let p = call(&mut a, "poll", json!({}));
    assert_eq!(p["work"], true, "{p}");
    assert_eq!(p["items"][0]["item"], key.as_str(), "{p}");
    let v = watcher_next(&mut a);
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["item"], key.as_str());
    assert!(v.get("adopted").is_none(), "{v}");
    // Still nobody's: the tick doesn't adopt.
    assert!(repo.engine().orphaned().unwrap().contains(&key));

    // A second tick while the first works stops at once.
    let mut b = tick(&repo.dir);
    let p = call(&mut b, "poll", json!({}));
    assert_eq!(p["busy"], true, "{p}");
    let v = watcher_next(&mut b);
    assert_eq!(v["kind"], "watcher_busy", "{v}");
    drop(b);

    // A new chat doesn't take the item while the tick has a worker on it.
    let mut chat = Chat::open(&repo.dir);
    let v = chat.call("next", json!({}));
    assert!(v.get("adopted").is_none(), "{v}");
    assert_eq!(v["kind"], "owned_elsewhere", "{v}");

    // The tick's chat ends with its worker; the open chat picks the item up.
    drop(a);
    let mut v = Value::Null;
    eventually("the chat to adopt the item", || {
        v = chat.call("next", json!({}));
        v["adopted"] == json!([key])
    });
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert!(v["replaces"].is_string(), "{v}");
    // The tick's worker ended with its chat: nothing to stop first.
    assert!(
        v["rule"].as_str().unwrap().starts_with("Tell the person"),
        "{v}"
    );
}

#[test]
fn a_parked_item_goes_to_the_tick_and_back() {
    let repo = Repo::new(&[]);
    let mut owner = Chat::open(&repo.dir);
    let key = create(&mut owner, "loop");

    let (v, err) = owner
        .client
        .call("item_park", json!({ "item": key, "quote": "" }));
    assert!(err, "{v}");
    let v = owner.call(
        "item_park",
        json!({ "item": key, "quote": "keep going while I'm out" }),
    );
    assert_eq!(v["status"], "parked", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("$eom-setup"), "no tick has run yet: {rule}");

    // The chat leaves it alone.
    let v = owner.call("next", json!({}));
    assert_eq!(v["kind"], "parked", "{v}");

    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], true, "{p}");
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "spawn_subagent", "{v}");

    let v = owner.call("next", json!({}));
    assert_eq!(v["kind"], "watcher_working", "{v}");
    assert!(v["rule"].as_str().unwrap().starts_with("Stop here."), "{v}");
    // Taking it back waits for the tick's worker too.
    let v = owner.call("next", json!({ "item": key }));
    assert_eq!(v["kind"], "watcher_working", "{v}");

    // Once the tick's chat has ended, the chat takes it back by name.
    drop(t);
    let mut v = Value::Null;
    eventually("the chat to take the item back", || {
        v = owner.call("next", json!({ "item": key }));
        v["kind"] == "spawn_subagent"
    });
    assert!(v.get("adopted").is_none(), "{v}");
    let v = owner.call("next", json!({}));
    assert_eq!(v["kind"], "worker_running", "{v}");

    // Parking again now says nothing about setting a tick up: one has run.
    let v = owner.call("item_park", json!({ "item": key, "quote": "park it" }));
    assert!(!v["rule"].as_str().unwrap().contains("$eom-setup"), "{v}");
}

#[test]
fn a_tick_reports_a_question_once_and_never_asks() {
    let repo = Repo::new(&[]);
    let mut owner = Chat::open(&repo.dir);
    let key = create(&mut owner, "hold");
    owner.close();

    let mut t = tick(&repo.dir);
    eventually("the question to reach the tick", || {
        call(&mut t, "poll", json!({}))["work"] == true
    });
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert_eq!(v["item"], key.as_str());
    let command = v["command"].as_str().unwrap().to_string();
    assert!(command.starts_with("eom decide "), "{command}");
    assert!(command.ends_with("<keep|abandon>"), "{command}");
    assert!(
        v["rule"].as_str().unwrap().starts_with("Don't ask here."),
        "{v}"
    );
    assert_eq!(v["pending_decisions"].as_array().unwrap().len(), 1, "{v}");

    // The next tick says nothing more about it.
    drop(t);
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], false, "{p}");
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "waiting", "{v}");
    assert_eq!(v["pending_decisions"], json!([]), "{v}");
    assert!(v["on"].as_str().unwrap().contains(&command), "{v}");

    // The person answers from the terminal, as the reply told them.
    let id = v["on"].as_str().unwrap();
    let id = id
        .split_whitespace()
        .find(|w| w.starts_with("d_"))
        .unwrap()
        .to_string();
    let out = eom(&repo.dir, &["decide", &id, "keep"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(repo.engine().item(&key).unwrap().state, "done");
}

#[test]
fn next_takes_only_the_watcher_as_a_driver() {
    let repo = Repo::new(&[]);
    let mut c = tick(&repo.dir);
    let (v, err) = c.call("next", json!({ "driver": "cron" }));
    assert!(err, "{v}");
    assert!(v["error"].as_str().unwrap().contains("watcher"), "{v}");
    let v = watcher_next(&mut c);
    assert_eq!(v["kind"], "idle", "{v}");
    assert_eq!(v["rule"], "Nothing for the scheduled tick. Stop here.");
}
