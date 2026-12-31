//! How hard each agent role's worker thinks (plan §6, "Effort"): `eom
//! effort`, the `agent_effort_set` tool, the `effort` a spawn order carries,
//! and a Codex agent file that fixes its own. The choices live in the
//! registry this test binary shares, so the tests take turns.

mod common;

use std::fs;
use std::sync::{Mutex, MutexGuard};

use common::client::Client;
use common::*;
use serde_json::{Value, json};

static TURN: Mutex<()> = Mutex::new(());

/// Waits for this test's turn, with no effort or model chosen.
fn turn(repo: &Repo) -> MutexGuard<'static, ()> {
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    for role in ["implementer", "reviewer", "planner"] {
        run(repo, &["effort", "unset", role]);
        run(repo, &["models", "unset", role]);
    }
    turn
}

fn run(repo: &Repo, args: &[&str]) -> String {
    let out = eom(&repo.dir, args);
    assert!(out.status.success(), "{args:?}: {}", text(&out));
    text(&out)
}

fn chosen(repo: &Repo) -> Value {
    serde_json::from_str(&run(repo, &["effort", "--json"])).unwrap()
}

fn spawn_order(c: &mut Client) -> Value {
    let mut v = Value::Null;
    eventually("an order to spawn", || {
        v = c.call("next", json!({})).0;
        v["kind"] == "spawn_subagent"
    });
    v
}

/// A new item's first order, its implementer's. The item is cancelled, so
/// the next one's order comes first.
fn implementer_order(c: &mut Client) -> Value {
    let (v, err) = c.call("item_create", json!({ "title": "Add a flag" }));
    assert!(!err, "{v}");
    let order = spawn_order(c);
    assert_eq!(order["role"], "implementer", "{order}");
    let (v, err) = c.call(
        "item_cancel",
        json!({ "key": order["item"], "quote": "cancel it" }),
    );
    assert!(!err, "{v}");
    order
}

fn rule(order: &Value) -> &str {
    order["rule"].as_str().unwrap()
}

#[test]
fn a_chosen_effort_reaches_the_spawn_order_apart_from_the_model() {
    let repo = Repo::new(&[]);
    let _turn = turn(&repo);

    // Nothing chosen: the order says nothing of effort.
    let v = chosen(&repo);
    for host in ["claude", "codex"] {
        for role in ["implementer", "reviewer", "planner"] {
            assert_eq!(v["efforts"][host][role], "default", "{v}");
        }
    }
    let mut claude = Client::start_as(&repo.dir, "claude-code");
    let order = implementer_order(&mut claude);
    assert!(order.get("effort").is_none(), "{order}");
    assert!(!rule(&order).contains("effort"), "{order}");

    // An effort with no model, on both hosts: each is told its own argument.
    run(&repo, &["effort", "set", "Implementer", "High"]);
    let order = implementer_order(&mut claude);
    assert_eq!(order["effort"], "high", "{order}");
    assert!(order.get("model").is_none(), "{order}");
    let r = rule(&order);
    assert!(r.contains("the Agent tool's effort: high"), "{r}");
    assert!(r.contains("the person chose for the implementer"), "{r}");
    assert!(r.contains("v2.1.292"), "{r}");
    assert!(r.contains("had no effect"), "{r}");
    let mut codex = Client::start_as(&repo.dir, "codex-mcp-client");
    let order = implementer_order(&mut codex);
    assert_eq!(order["effort"], "high", "{order}");
    let r = rule(&order);
    assert!(r.contains("spawn_agent's reasoning_effort: high"), "{r}");
    assert!(!r.contains("agent file fixes"), "{r}");

    // A host EO Mini doesn't know gets none, as with models.
    let mut other = Client::start_as(&repo.dir, "some-editor");
    let order = implementer_order(&mut other);
    assert!(order.get("effort").is_none(), "{order}");

    // Both, then the model alone: neither changes the other.
    run(&repo, &["models", "set", "implementer", "opus"]);
    let order = implementer_order(&mut claude);
    assert_eq!(order["effort"], "high", "{order}");
    assert_eq!(order["model"], "opus", "{order}");
    let t = run(&repo, &["models"]);
    assert!(t.contains("implementer: opus, high effort"), "{t}");
    assert!(t.contains("planner: the session's own model\n"), "{t}");
    run(&repo, &["effort", "unset", "implementer"]);
    let order = implementer_order(&mut claude);
    assert!(order.get("effort").is_none(), "{order}");
    assert_eq!(order["model"], "opus", "{order}");
}

#[test]
fn each_host_takes_its_own_levels() {
    let repo = Repo::new(&[]);
    let _turn = turn(&repo);
    for (bad, says) in [
        (
            vec!["effort", "set", "reviewer", "hihg"],
            "low, medium, high, xhigh, max",
        ),
        // Only Codex has it, so setting both is refused, and sets neither.
        (vec!["effort", "set", "reviewer", "ultra"], "--host codex"),
        (
            vec!["effort", "set", "reviewer", "none", "--host", "claude"],
            "Claude Code has no effort",
        ),
        (
            vec!["effort", "set", "two words", "low"],
            "a role is a name",
        ),
        (
            vec!["effort", "set", "reviewer", "low", "--host", "vim"],
            "use claude or codex",
        ),
    ] {
        let out = eom(&repo.dir, &bad);
        assert!(!out.status.success(), "{bad:?}: {}", text(&out));
        assert!(text(&out).contains(says), "{bad:?}: {}", text(&out));
    }
    assert_eq!(chosen(&repo)["efforts"]["codex"]["reviewer"], "default");
    run(
        &repo,
        &["effort", "set", "reviewer", "ultra", "--host", "codex"],
    );
    run(&repo, &["effort", "set", "planner", "low"]);
    let v = chosen(&repo);
    assert_eq!(v["efforts"]["codex"]["reviewer"], "ultra", "{v}");
    assert_eq!(v["efforts"]["claude"]["reviewer"], "default", "{v}");
    assert_eq!(v["efforts"]["claude"]["planner"], "low", "{v}");
    let t = run(&repo, &["effort"]);
    assert!(
        t.contains("planner: the session's own model, low effort"),
        "{t}"
    );

    // Over MCP: the person's words are needed, the host defaults to the
    // session's, and a role of the project's own works.
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (v, err) = c.call(
        "agent_effort_set",
        json!({ "role": "reviewer", "effort": "high", "quote": " " }),
    );
    assert!(err, "{v}");
    let (v, err) = c.call(
        "agent_effort_set",
        json!({ "role": "reviewer", "effort": "ultra", "quote": "ultra for reviews" }),
    );
    assert!(err, "{v}");
    let (v, err) = c.call(
        "agent_effort_set",
        json!({ "role": "docs-checker", "effort": "low", "quote": "low is enough for docs" }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["changed"]["effort"], "low", "{v}");
    let (v, err) = c.call("agent_models", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["efforts"]["claude"]["docs-checker"], "low", "{v}");
    assert_eq!(v["efforts"]["codex"].get("docs-checker"), None, "{v}");
    // A role with an effort and no model of its own is listed.
    let t = run(&repo, &["models"]);
    assert!(
        t.contains("docs-checker: the session's own model, low effort"),
        "{t}"
    );
    let (v, err) = c.call(
        "agent_effort_set",
        json!({ "role": "docs-checker", "effort": "default", "quote": "back to normal" }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["efforts"]["claude"].get("docs-checker"), None, "{v}");
}

#[test]
fn a_codex_agent_file_that_fixes_its_effort_is_named() {
    let repo = Repo::new(&[]);
    let _turn = turn(&repo);
    run(&repo, &["install", "--agent", "codex"]);
    run(&repo, &["effort", "set", "implementer", "high"]);
    let mut c = Client::start_as(&repo.dir, "codex-mcp-client");
    let order = implementer_order(&mut c);
    assert_eq!(order["agent"], "eom_implementer", "{order}");
    assert!(!rule(&order).contains("agent file fixes"), "{order}");

    // The file as EO Mini wrote it up to 0.5.0: Codex lets it win.
    let file = repo.dir.join(".codex/agents/eom_implementer.toml");
    let now = fs::read_to_string(&file).unwrap();
    let old = now.replacen(
        "developer_instructions",
        "model_reasoning_effort = \"medium\"\ndeveloper_instructions",
        1,
    );
    assert_ne!(old, now);
    fs::write(&file, old).unwrap();
    let order = implementer_order(&mut c);
    let r = rule(&order);
    assert!(r.contains("still runs at medium effort, not high"), "{r}");
    assert!(r.contains("eom install --agent codex"), "{r}");
    // Where the file fixes the very effort that was chosen, all is well.
    run(&repo, &["effort", "set", "implementer", "medium"]);
    let order = implementer_order(&mut c);
    assert!(!rule(&order).contains("agent file fixes"), "{order}");

    // Installing again replaces the old file.
    run(&repo, &["install", "--agent", "codex"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), now);
}

#[test]
fn a_worker_whose_effort_changed_is_not_carried_on() {
    let repo = Repo::new(&[]);
    let _turn = turn(&repo);
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (v, err) = c.call("item_create", json!({ "title": "Add a flag" }));
    assert!(!err, "{v}");
    for (effort, carries_on) in [("", false), ("", true), ("high", false), ("high", true)] {
        if !effort.is_empty() {
            run(&repo, &["effort", "set", "implementer", effort]);
        }
        let order = spawn_order(&mut c);
        assert_eq!(order["role"], "implementer", "{order}");
        assert_eq!(
            order.get("continue").is_some(),
            carries_on,
            "effort {effort:?}: {order}"
        );
        // The worker asks; the answer brings the item back to the same role.
        let token = order["order"].as_str().unwrap();
        let (v, err) = c.call(
            "ask",
            json!({ "order_token": token, "question": "Which name?" }),
        );
        assert!(!err, "{v} {order}");
        c.call(
            "release",
            json!({ "order_token": token, "worker_id": "a1b2c3d4", "continued": carries_on }),
        );
        let mut asked = Value::Null;
        eventually("the question", || {
            asked = c.call("next", json!({})).0;
            asked["kind"] == "needs_person"
        });
        let (v, err) = c.call(
            "decide",
            json!({ "decision_id": asked["decision_id"], "result": "retry", "answer": "--quiet", "quote": "--quiet" }),
        );
        assert!(!err, "{v}\n{asked}");
    }
}
