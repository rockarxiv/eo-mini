//! `eom mcp` end to end: the MCP handshake, the tool list and its
//! annotations, and an item made, followed and cancelled through the tools.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::*;
use serde_json::{Value, json};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Client {
    fn start(dir: &Path) -> Client {
        shared();
        let mut child = Command::new(eom_bin())
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut c = Client {
            child,
            stdin,
            stdout,
            next: 1,
        };
        let init = c.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }),
        );
        assert_eq!(init["serverInfo"]["name"], "eom");
        c.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        c
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "eom mcp closed"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(id) {
                assert!(v.get("error").is_none(), "{v}");
                return v["result"].clone();
            }
        }
    }

    fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Calls a tool; returns its structured content and whether it was an error.
    fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }));
        (
            r["structuredContent"].clone(),
            r["isError"].as_bool().unwrap_or(false),
        )
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn tools_and_their_annotations() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let tools = c.tools();
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "item_cancel",
            "item_create",
            "item_detail",
            "project_status"
        ]
    );
    let ann = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
    assert_eq!(ann("project_status")["readOnlyHint"], true);
    assert_eq!(ann("item_detail")["readOnlyHint"], true);
    assert_eq!(ann("item_create")["destructiveHint"], false);
    assert_eq!(ann("item_cancel")["destructiveHint"], false);
    assert_eq!(ann("item_cancel")["idempotentHint"], true);
    let create = tools.iter().find(|t| t["name"] == "item_create").unwrap();
    assert!(create["inputSchema"]["properties"]["title"].is_object());
}

#[test]
fn outside_a_project_only_status_is_offered() {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    let mut c = Client::start(tmp.path());
    let tools = c.tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "project_status");
    let (v, err) = c.call("project_status", json!({}));
    assert!(!err);
    assert_eq!(v["set_up"], false);
    assert!(v["message"].as_str().unwrap().contains("eom init"));
}

#[test]
fn an_item_through_the_tools() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);

    let (created, err) = c.call(
        "item_create",
        json!({ "title": "Through MCP", "pipeline": "try", "request_id": "r1" }),
    );
    assert!(!err, "{created}");
    assert_eq!(created["key"], "APP-1");
    assert_eq!(created["created"], true);

    let mut decision = String::new();
    eventually("the decision to show in project_status", || {
        let (st, _) = c.call("project_status", json!({}));
        match st["pending_decisions"].as_array().and_then(|d| d.first()) {
            Some(d) => {
                decision = d["id"].as_str().unwrap().to_string();
                true
            }
            None => false,
        }
    });

    // The person answers on the command line.
    let out = eom(&repo.dir, &["decide", &decision, "nope"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("finish, abandon"), "{}", text(&out));

    let (detail, _) = c.call("item_detail", json!({ "key": "APP-1" }));
    assert_eq!(detail["step"], "look");
    assert_eq!(detail["entries"].as_array().unwrap().len(), 2);

    // Errors come back as tool errors with a plain message.
    let (v, err) = c.call("item_detail", json!({ "key": "APP-99" }));
    assert!(err);
    assert!(v["error"].as_str().unwrap().contains("no item APP-99"));

    let (cancelled, err) = c.call(
        "item_cancel",
        json!({ "key": "APP-1", "reason": "trying it", "quote": "cancel it" }),
    );
    assert!(!err, "{cancelled}");
    eventually("the archive to show in item_detail", || {
        let (d, _) = c.call("item_detail", json!({ "key": "APP-1" }));
        d["archives"].as_array().is_some_and(|a| !a.is_empty())
            && d["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|j| j["state"] != "running" && j["state"] != "queued")
    });
    let (detail, _) = c.call("item_detail", json!({ "key": "APP-1" }));
    assert_eq!(detail["state"], "done");
    assert_eq!(detail["outcome"], "abandoned");
    assert!(!repo.worktree("APP-1").exists());

    let (again, err) = c.call("item_cancel", json!({ "key": "APP-1" }));
    assert!(err);
    assert!(again["error"].as_str().unwrap().contains("already ended"));

    let (st, _) = c.call("project_status", json!({}));
    assert_eq!(st["recently_ended"][0]["key"], "APP-1");
}

#[test]
fn decide_on_the_command_line_finishes_the_item() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let (created, err) = c.call(
        "item_create",
        json!({ "title": "Finish me", "pipeline": "try" }),
    );
    assert!(!err, "{created}");
    let engine = repo.engine();
    eventually("the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let d = decision(&engine, "APP-1");
    let out = eom(&repo.dir, &["decide", &d, "finish"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("Recorded finish for APP-1"),
        "{}",
        text(&out)
    );
    eventually("the worktree to go", || !repo.worktree("APP-1").exists());
    git(
        &repo.dir,
        &["rev-parse", "--verify", "refs/heads/eom/APP-1"],
    );
    let out = eom(&repo.dir, &["decide", &d, "finish"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("already made"), "{}", text(&out));
}
