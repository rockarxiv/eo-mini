//! The Codex scheduled tick as the watcher driver (slice 3.3, plan §7, §11):
//! `poll` says whether there's work, `next(driver: "watcher")` carries on
//! items whose chat is gone or that a chat parked, under one claim, without
//! taking them over, and offers a pending decision in its reply instead of
//! asking, again later while it's unanswered.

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
fn a_tick_offers_a_question_and_never_asks() {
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

    // The next tick, within the hour, doesn't repeat it, but still lists it.
    drop(t);
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], false, "{p}");
    assert_eq!(p["open_decisions"].as_array().unwrap().len(), 1, "{p}");
    assert_eq!(p["open_decisions"][0]["offers"], 1, "{p}");
    assert_eq!(p["open_decisions"][0]["offer_now"], false, "{p}");
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "waiting", "{v}");
    assert_eq!(v["pending_decisions"], json!([]), "{v}");
    assert_eq!(v["open_decisions"].as_array().unwrap().len(), 1, "{v}");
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

/// Moves every offer of a decision back by `ms`, as if that much time passed.
fn age_offers(repo: &Repo, ms: i64) {
    repo.engine()
        .store
        .conn()
        .execute(
            "UPDATE decisions SET watcher_reported_at = watcher_reported_at - ?1
             WHERE watcher_reported_at IS NOT NULL",
            [ms],
        )
        .unwrap();
}

#[test]
fn a_question_a_tick_never_delivered_is_offered_again() {
    let repo = Repo::new(&[]);
    let mut owner = Chat::open(&repo.dir);
    let key = create(&mut owner, "hold");
    owner.close();

    // A tick takes the question, then stops before it writes its reply.
    let mut t = tick(&repo.dir);
    eventually("the question to reach the tick", || {
        call(&mut t, "poll", json!({}))["work"] == true
    });
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "needs_person", "{v}");
    let id = v["decision_id"].as_str().unwrap().to_string();
    drop(t);

    // The decision is still open, and listed with when it's offered again.
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], false, "{p}");
    let open = &p["open_decisions"][0];
    assert_eq!(open["decision_id"], id.as_str(), "{p}");
    assert_eq!(open["item"], key.as_str(), "{p}");
    assert!(open["next_offer_at"].is_string(), "{p}");
    drop(t);

    // An hour on, the next tick gets the same decision to put in its reply.
    age_offers(&repo, 61 * 60 * 1000);
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], true, "{p}");
    let v = watcher_next(&mut t);
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert_eq!(v["decision_id"], id.as_str(), "{v}");
    drop(t);

    // After the second offer it waits twice as long: an hour isn't enough.
    age_offers(&repo, 61 * 60 * 1000);
    let mut t = tick(&repo.dir);
    assert_eq!(call(&mut t, "poll", json!({}))["work"], false);
    age_offers(&repo, 60 * 60 * 1000);
    assert_eq!(call(&mut t, "poll", json!({}))["work"], true);
    drop(t);

    // Once the person answers, no tick offers it again.
    let out = eom(&repo.dir, &["decide", &id, "keep"]);
    assert!(out.status.success(), "{}", text(&out));
    age_offers(&repo, 48 * 60 * 60 * 1000);
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["work"], false, "{p}");
    assert_eq!(p["open_decisions"], json!([]), "{p}");
}

#[test]
fn a_round_whose_checks_fail_is_degraded_not_idle() {
    let repo = Repo::new(&[]);
    let mut t = tick(&repo.dir);
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["state"], "idle", "{p}");
    assert_eq!(p["work"], false, "{p}");

    // An item whose rules can't be read: the round's checks fail on it.
    let mut owner = Chat::open(&repo.dir);
    let key = create(&mut owner, "hold");
    owner.close();
    repo.engine()
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'blocked', pipeline = 'gone' WHERE key = ?1",
            [&key],
        )
        .unwrap();
    let p = call(&mut t, "poll", json!({}));
    assert_eq!(p["state"], "degraded", "{p}");
    assert!(p["tick_error"].is_string(), "{p}");
    let rule = p["rule"].as_str().unwrap();
    assert_ne!(rule, eom::watcher::NO_WORK_RULE, "{p}");
    assert!(rule.contains("couldn't run this round's checks"), "{p}");
    assert!(rule.contains("eom doctor"), "{p}");
}
