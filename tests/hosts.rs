//! What `eom mcp` records about the agent host it runs under (slice 3.1,
//! plan §11): the client, the host process, whether it could write the data
//! folder and reach GitHub, the tools called and their `_meta` keys. This is
//! what the Codex experiment reads back with `eom hosts` and `eom doctor`.

mod common;

use std::process::Command;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

fn hosts(dir: &std::path::Path) -> Vec<Value> {
    let out = eom(dir, &["hosts", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice::<Vec<Value>>(&out.stdout).unwrap()
}

fn mcp(env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

#[test]
fn a_codex_run_outside_the_sandbox_is_recorded() {
    let repo = Repo::new(&[]);
    let out = eom(&repo.dir, &["hosts"]);
    assert!(text(&out).contains("No agent session"), "{}", text(&out));

    let mut c = Client::spawn(
        mcp(&[("EOM_NETWORK_PROBE", "reached")]),
        &repo.dir,
        "codex-mcp-client",
    );
    let r = c.request(
        "tools/call",
        json!({
            "name": "project_status",
            "arguments": {},
            "_meta": { "x-codex-turn-metadata": { "turn_id": "t1" } }
        }),
    );
    assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
    c.call("next", json!({}));

    let mut run = Value::Null;
    eventually("the run and its network probe", || {
        let h = hosts(&repo.dir);
        run = h.first().cloned().unwrap_or(Value::Null);
        run["network"].is_string() && run["calls"] == 2
    });
    assert_eq!(run["client"], "codex-mcp-client");
    assert_eq!(run["client_version"], "1");
    assert_eq!(run["protocol"], "2025-06-18");
    assert_eq!(run["data_writable"], true);
    assert_eq!(run["outside_sandbox"], true);
    assert_eq!(run["tools"]["project_status"], 1);
    assert_eq!(run["tools"]["next"], 1);
    assert_eq!(run["meta_keys"], json!(["x-codex-turn-metadata"]));

    let out = eom(&repo.dir, &["hosts"]);
    let t = text(&out);
    assert!(t.contains("Codex (codex-mcp-client 1)"), "{t}");
    assert!(t.contains("ran outside the host's sandbox"), "{t}");
    assert!(t.contains("next×1"), "{t}");
    assert!(t.contains("_meta keys: x-codex-turn-metadata"), "{t}");

    let out = eom(&repo.dir, &["doctor"]);
    assert!(text(&out).contains("Last Codex session:"), "{}", text(&out));
}

#[test]
fn a_sandboxed_run_is_flagged_by_doctor() {
    let repo = Repo::new(&[]);
    let mut c = Client::spawn(
        mcp(&[
            ("CODEX_SANDBOX", "seatbelt"),
            (
                "EOM_NETWORK_PROBE",
                "unreachable: can't look up api.github.com",
            ),
        ]),
        &repo.dir,
        "codex-mcp-client",
    );
    c.call("project_status", json!({}));
    let mut run = Value::Null;
    eventually("the run and its network probe", || {
        run = hosts(&repo.dir).first().cloned().unwrap_or(Value::Null);
        run["network"].is_string()
    });
    assert_eq!(run["outside_sandbox"], false);
    assert_eq!(run["sandbox_env"], json!(["CODEX_SANDBOX"]));
    let out = eom(&repo.dir, &["doctor", "--json"]);
    let checks: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let codex = checks
        .iter()
        .find(|c| {
            c["what"]
                .as_str()
                .unwrap()
                .starts_with("Last Codex session")
        })
        .expect("a Codex line");
    assert_eq!(codex["level"], "warn");
    let what = codex["what"].as_str().unwrap();
    assert!(what.contains("looks sandboxed"), "{what}");
    assert!(what.contains("saw CODEX_SANDBOX"), "{what}");
    assert!(codex["fix"].as_str().unwrap().contains("docs/watches.md"));
}

#[test]
fn outside_a_project_nothing_is_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    let mut c = Client::start_as(tmp.path(), "codex-mcp-client");
    let (v, _) = c.call("project_status", json!({}));
    assert_eq!(v["set_up"], false);
    let out = eom(tmp.path(), &["hosts"]);
    assert!(!out.status.success());
}
