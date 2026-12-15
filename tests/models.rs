//! The model each agent role runs on (plan §6, "Models"): `eom models`, the
//! `agent_models` and `agent_model_set` tools, and the `model` a spawn
//! order carries. The choices live in the registry this test binary shares,
//! so one test walks through them in order.

mod common;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

fn spawn_order(c: &mut Client) -> Value {
    let mut v = Value::Null;
    eventually("an order to spawn", || {
        v = c.call("next", json!({})).0;
        v["kind"] == "spawn_subagent"
    });
    v
}

fn models(repo: &Repo) -> Value {
    let out = eom(&repo.dir, &["models", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn a_chosen_model_reaches_the_spawn_order() {
    let repo = Repo::new(&[]);

    // Nothing chosen: every role runs on the session's model, and the
    // spawn order names none.
    let v = models(&repo);
    for host in ["claude", "codex"] {
        for role in ["implementer", "reviewer", "planner"] {
            assert_eq!(v["models"][host][role], "session", "{v}");
        }
    }
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (v, err) = c.call("item_create", json!({ "title": "Add a flag" }));
    assert!(!err, "{v}");
    let order = spawn_order(&mut c);
    assert_eq!(order["role"], "implementer", "{order}");
    assert!(order.get("model").is_none(), "{order}");

    // From a terminal: one host, then both.
    let out = eom(
        &repo.dir,
        &["models", "set", "implementer", "opus", "--host", "claude"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = eom(&repo.dir, &["models", "set", "Reviewer", "sonnet"]);
    assert!(out.status.success(), "{}", text(&out));
    let v = models(&repo);
    assert_eq!(v["models"]["claude"]["implementer"], "opus", "{v}");
    assert_eq!(v["models"]["codex"]["implementer"], "session", "{v}");
    assert_eq!(v["models"]["claude"]["reviewer"], "sonnet", "{v}");
    assert_eq!(v["models"]["codex"]["reviewer"], "sonnet", "{v}");
    let out = eom(&repo.dir, &["models"]);
    let t = text(&out);
    assert!(t.contains("implementer: opus"), "{t}");
    assert!(t.contains("planner: the session's own model"), "{t}");
    for bad in [
        vec!["models", "set", "implementer", "opus; rm -rf /"],
        vec!["models", "set", "two words", "opus"],
        vec!["models", "set", "implementer", "opus", "--host", "vim"],
    ] {
        let out = eom(&repo.dir, &bad);
        assert!(!out.status.success(), "{bad:?}: {}", text(&out));
    }

    // The next spawn order for the implementer carries the model.
    let (v, err) = c.call(
        "item_cancel",
        json!({ "key": order["item"], "quote": "cancel it" }),
    );
    assert!(!err, "{v}");
    let (v, err) = c.call("item_create", json!({ "title": "Add another flag" }));
    assert!(!err, "{v}");
    let order = spawn_order(&mut c);
    assert_eq!(order["model"], "opus", "{order}");
    let rule = order["rule"].as_str().unwrap();
    assert!(rule.contains("opus"), "{rule}");
    assert!(rule.contains("the implementer"), "{rule}");
    assert!(rule.contains("spawn without one"), "{rule}");

    // A Codex driver gets its own host's choice: none for the implementer.
    let mut x = Client::start_as(&repo.dir, "codex-mcp-client");
    let (v, err) = x.call(
        "item_cancel",
        json!({ "key": order["item"], "quote": "cancel it" }),
    );
    assert!(!err, "{v}");
    let (v, err) = x.call("item_create", json!({ "title": "A third flag" }));
    assert!(!err, "{v}");
    let order = spawn_order(&mut x);
    assert!(order.get("model").is_none(), "{order}");

    // Over MCP: the person's words are needed, the host defaults to the
    // session's, and any role name works.
    let (v, err) = x.call(
        "agent_model_set",
        json!({ "role": "implementer", "model": "gpt-x", "quote": "" }),
    );
    assert!(err, "{v}");
    let (v, err) = x.call(
        "agent_model_set",
        json!({ "role": "implementer", "model": "gpt-x", "quote": "use gpt-x for the implementer" }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["models"]["codex"]["implementer"], "gpt-x", "{v}");
    assert_eq!(v["models"]["claude"]["implementer"], "opus", "{v}");
    let (v, err) = c.call(
        "agent_model_set",
        json!({ "role": "security-reviewer", "model": "haiku", "quote": "haiku for my security reviewer" }),
    );
    assert!(!err, "{v}");
    let (v, err) = c.call("agent_models", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["this_host"], "claude", "{v}");
    assert_eq!(v["models"]["claude"]["security-reviewer"], "haiku", "{v}");
    let mut other = Client::start_as(&repo.dir, "some-editor");
    let (v, err) = other.call(
        "agent_model_set",
        json!({ "role": "planner", "model": "opus", "quote": "opus for planning" }),
    );
    assert!(err, "{v}");
    assert!(v.to_string().contains("pass host"), "{v}");

    // Going back to the session's model.
    let out = eom(&repo.dir, &["models", "unset", "implementer"]);
    assert!(out.status.success(), "{}", text(&out));
    let (v, err) = c.call(
        "agent_model_set",
        json!({ "role": "reviewer", "model": "session", "quote": "same as my session" }),
    );
    assert!(!err, "{v}");
    let v = models(&repo);
    assert_eq!(v["models"]["claude"]["implementer"], "session", "{v}");
    assert_eq!(v["models"]["codex"]["implementer"], "session", "{v}");
    assert_eq!(v["models"]["claude"]["reviewer"], "session", "{v}");
    assert_eq!(v["models"]["codex"]["reviewer"], "sonnet", "{v}");
}
