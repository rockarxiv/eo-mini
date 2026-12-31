//! `eom mcp` end to end: the MCP handshake, the tool list and its
//! annotations, an item made, followed and cancelled through the tools, and
//! the minimal pipeline driven to done with next, brief and submit.

mod common;

use std::path::Path;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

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
            "agent_decide",
            "agent_effort_set",
            "agent_model_set",
            "agent_models",
            "ask",
            "attachment_add",
            "attachment_read",
            "branch_prefix_set",
            "brief",
            "decide",
            "guide",
            "heartbeat",
            "item_calls",
            "item_cancel",
            "item_create",
            "item_detail",
            "item_export",
            "item_import",
            "item_list",
            "item_note",
            "item_park",
            "item_pause",
            "item_preview",
            "item_resume",
            "item_timeline",
            "item_unblock",
            "item_update",
            "job_wait",
            "next",
            "poll",
            "project_create",
            "project_list",
            "project_read",
            "project_status",
            "project_update",
            "project_use",
            "release",
            "repo_add",
            "repo_remove",
            "repo_update",
            "submit",
        ]
    );
    let ann = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
    assert_eq!(ann("project_status")["readOnlyHint"], true);
    assert_eq!(ann("item_detail")["readOnlyHint"], true);
    assert_eq!(ann("job_wait")["readOnlyHint"], true);
    assert_eq!(ann("item_list")["readOnlyHint"], true);
    assert_eq!(ann("item_preview")["readOnlyHint"], true);
    assert_eq!(ann("item_timeline")["readOnlyHint"], true);
    assert_eq!(ann("item_calls")["readOnlyHint"], true);
    assert_eq!(ann("item_note")["destructiveHint"], false);
    assert_eq!(ann("item_create")["destructiveHint"], false);
    assert_eq!(ann("item_cancel")["destructiveHint"], false);
    assert_eq!(ann("item_cancel")["idempotentHint"], true);
    assert_eq!(ann("brief")["readOnlyHint"], true);
    assert_eq!(ann("attachment_read")["readOnlyHint"], true);
    assert_eq!(ann("submit")["idempotentHint"], true);
    assert_eq!(ann("release")["idempotentHint"], true);
    for t in ["project_list", "project_read", "guide", "agent_models"] {
        assert_eq!(ann(t)["readOnlyHint"], true, "{t}");
    }
    for t in [
        "project_use",
        "project_create",
        "project_update",
        "repo_add",
        "repo_update",
        "repo_remove",
        "agent_effort_set",
        "agent_model_set",
        "branch_prefix_set",
    ] {
        assert_eq!(ann(t)["destructiveHint"], false, "{t}");
    }
    for t in [
        "next",
        "submit",
        "ask",
        "heartbeat",
        "release",
        "decide",
        "poll",
        "item_park",
        "item_pause",
        "item_resume",
        "item_export",
        "item_import",
        "item_unblock",
        "item_update",
        "agent_decide",
    ] {
        assert_eq!(ann(t)["destructiveHint"], false, "{t}");
    }
    let create = tools.iter().find(|t| t["name"] == "item_create").unwrap();
    assert!(create["inputSchema"]["properties"]["title"].is_object());
    for f in [
        "branch",
        "ticket",
        "base_branch",
        "blocked_by",
        "attachments",
    ] {
        assert!(create["inputSchema"]["properties"][f].is_object(), "{f}");
    }
}

#[test]
fn outside_a_project_only_the_project_tools_are_offered() {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    let mut c = Client::start(tmp.path());
    let mut names: Vec<String> = c
        .tools()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "agent_effort_set",
            "agent_model_set",
            "agent_models",
            "branch_prefix_set",
            "guide",
            "next",
            "project_create",
            "project_list",
            "project_read",
            "project_status",
            "project_update",
            "project_use",
            "repo_add",
            "repo_remove",
            "repo_update",
        ]
    );
    let (v, err) = c.call("project_status", json!({}));
    assert!(!err);
    assert_eq!(v["set_up"], false);
    assert!(v["message"].as_str().unwrap().contains("eom init"));
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["kind"], "no_project");
    assert!(v["rule"].as_str().unwrap().contains("project_use"));
    // A tool that needs a project isn't there to call.
    let (v, err) = c.call("item_create", json!({ "title": "x" }));
    assert!(err);
    assert!(
        v["error"].as_str().unwrap().contains("needs a project"),
        "{v}"
    );
}

#[test]
fn an_item_through_the_tools() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);

    let (created, err) = c.call(
        "item_create",
        json!({ "title": "Through MCP", "pipeline": "hold", "request_id": "r1" }),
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
    assert!(text(&out).contains("keep, abandon"), "{}", text(&out));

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
        json!({ "title": "Finish me", "pipeline": "hold" }),
    );
    assert!(!err, "{created}");
    let engine = repo.engine();
    eventually("the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let d = decision(&engine, "APP-1");
    let out = eom(&repo.dir, &["decide", &d, "keep"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("Recorded keep for APP-1"),
        "{}",
        text(&out)
    );
    eventually("the worktree to go", || !repo.worktree("APP-1").exists());
    git(
        &repo.dir,
        &["rev-parse", "--verify", "refs/heads/eom/APP-1"],
    );
    let out = eom(&repo.dir, &["decide", &d, "keep"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("already made"), "{}", text(&out));
}

#[test]
fn the_minimal_pipeline_runs_through_next_brief_and_submit() {
    let repo = Repo::new(&[]);
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let engine = repo.engine();

    let (created, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err, "{created}");
    // While the worktree job runs, next says to wait on it. When the job is
    // already done, this first call hands out the implement order.
    let (first, _) = c.call("next", json!({}));
    if first["kind"] == "eom_working" {
        assert!(
            first["rule"].as_str().unwrap().contains("eom job wait"),
            "{first}"
        );
    }
    eventually("the implement step", || {
        step(&engine, "APP-1").as_deref() == Some("implement")
    });

    let (v, err) = if first["kind"] == "spawn_subagent" {
        (first, false)
    } else {
        c.call("next", json!({}))
    };
    assert!(!err, "{v}");
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["role"], "implementer");
    assert_eq!(v["agent"], "general-purpose");
    assert_eq!(v["contract"], eom::contract::CONTRACT);
    assert!(
        v["rule"]
            .as_str()
            .unwrap()
            .contains("completion notification"),
        "{v}"
    );
    let token = v["order"].as_str().unwrap().to_string();
    let (b, err) = c.call("brief", json!({ "order_token": token }));
    assert!(!err, "{b}");
    let workdir = repo.worktree("APP-1").canonicalize().unwrap();
    assert_eq!(
        Path::new(b["workdir"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        workdir
    );
    std::fs::write(workdir.join("greeting.txt"), "hello\n").unwrap();

    // A bad answer is a tool error that says what to fix.
    let (bad, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "done" } }),
    );
    assert!(err, "{bad}");
    assert!(
        bad["error"].as_str().unwrap().contains("commit_message"),
        "{bad}"
    );
    let (s, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "done", "commit_message": "Add a greeting" } }),
    );
    assert!(!err, "{s}");
    assert_eq!(s["status"], "verifying", "{s}");
    eventually("the review step", || {
        step(&engine, "APP-1").as_deref() == Some("review")
    });
    let verified = engine
        .item("APP-1")
        .unwrap()
        .last_verified_commit
        .expect("a verified commit");
    assert_eq!(
        git(&workdir, &["log", "-1", "--format=%s"]),
        "Add a greeting"
    );

    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["role"], "reviewer");
    let token = v["order"].as_str().unwrap().to_string();
    let (b, _) = c.call("brief", json!({ "order_token": token }));
    let text_of = |b: &Value| b["instructions"].as_str().unwrap().to_string();
    assert!(text_of(&b).contains(&verified[..12]), "{b}");
    assert!(
        b["why_here"].as_str().unwrap().contains("greeting.txt"),
        "{b}"
    );
    let (s, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "changes_requested", "summary": "Say more.", "changes": ["Greet the world"] } }),
    );
    assert!(!err, "{s}");
    assert_eq!(s["step"], "implement");

    // Back at implement, a no_change answer is taken: the verified commit stands.
    let (v, _) = c.call("next", json!({}));
    let token = v["order"].as_str().unwrap().to_string();
    let (b, _) = c.call("brief", json!({ "order_token": token }));
    assert!(text_of(&b).contains("Greet the world"), "{b}");
    let (s, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "no_change", "reason": "It already greets." } }),
    );
    assert!(!err, "{s}");
    assert_eq!(s["step"], "review", "{s}");

    let (v, _) = c.call("next", json!({}));
    let token = v["order"].as_str().unwrap().to_string();
    let (s, err) = c.call(
        "submit",
        json!({ "order_token": token, "answer": { "result": "approved", "summary": "Fine." } }),
    );
    assert!(!err, "{s}");
    eventually("the worktree to go", || !repo.worktree("APP-1").exists());
    assert_eq!(
        git(&repo.dir, &["rev-parse", "refs/heads/eom/APP-1"]),
        verified
    );
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "idle", "{v}");
    let log = text(&eom(&repo.dir, &["log", "APP-1"]));
    assert!(log.contains("verified"), "{log}");
}

#[test]
fn item_detail_and_project_status_only_read() {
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
    // The first item's worktree job ticks once when it exits; let it, so
    // that nothing but the calls below can move the items on.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while job_states(&engine, &first)
        .iter()
        .any(|(_, s)| s == "queued" || s == "running")
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the first job never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Its runner goes on to tick after the job has ended (that tick is what
    // would start a blocked item), so wait for the runner itself to exit,
    // not for a fixed moment, which a slow machine can outlast.
    let runners: Vec<(i64, Option<i64>)> = {
        let conn = engine.store.conn();
        let mut st = conn
            .prepare(
                "SELECT pid, pid_start_time FROM jobs
                 WHERE item_id = (SELECT id FROM items WHERE key = ?1) AND pid IS NOT NULL",
            )
            .unwrap();
        st.query_map([&first], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert!(
        !runners.is_empty(),
        "the first job's runner wasn't recorded"
    );
    while runners
        .iter()
        .any(|(pid, start)| eom::proc::alive(*pid as u32, *start))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the first job's runner never exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let key = new("Add a farewell", vec![first.clone()]);
    // The blocker ends; the next tick would start the blocked item.
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'done', outcome = 'success', step = NULL WHERE key = ?1",
            [&first],
        )
        .unwrap();
    let state = || engine.item(&key).unwrap().state;
    assert_eq!(state(), "blocked");

    // Reads never start it. The server's own tick would, five seconds in,
    // which the calls below can outlast on a slow machine, so it waits.
    let mut cmd = std::process::Command::new(eom_bin());
    cmd.arg("mcp").env(eom::mcp::TICK_EVERY_ENV, "3600");
    let mut c = Client::spawn(cmd, &repo.dir, "test");
    assert_eq!(state(), "blocked", "after start");
    for _ in 0..3 {
        let (v, err) = c.call("item_detail", json!({ "key": key }));
        assert!(!err, "{v}");
        assert_eq!(v["key"], key.as_str(), "{v}");
        assert_eq!(state(), "blocked", "after item_detail");
        let (v, err) = c.call("project_status", json!({}));
        assert!(!err, "{v}");
    }
    assert_eq!(state(), "blocked");
    assert!(job_states(&engine, &key).is_empty());

    // A driving call does.
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_eq!(state(), "open");
    assert!(!job_states(&engine, &key).is_empty());
}

#[test]
fn job_wait_waits_on_a_job_within_its_cap() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let engine = repo.engine();
    let (created, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err, "{created}");
    let key = created["key"].as_str().unwrap().to_string();
    let job = engine.detail(&key).unwrap().jobs[0].id.clone();

    let (v, err) = c.call("job_wait", json!({ "job": job, "wait_secs": 20 }));
    assert!(!err, "{v}");
    assert!(
        v["state"] == "ended" || (v["state"] == "running" && v["waited_secs"].is_u64()),
        "{v}"
    );
    eventually("the worktree job's bookkeeping", || {
        step(&engine, &key).as_deref() == Some("implement")
    });
    let (v, err) = c.call("job_wait", json!({ "job": job }));
    assert!(!err, "{v}");
    assert_eq!(v["state"], "ended", "{v}");
    assert_eq!(v["result"], "created", "{v}");
    assert_eq!(v["rule"], "Call next.", "{v}");

    // A wait never runs past its cap, and an unknown job is refused.
    let start = std::time::Instant::now();
    let (v, err) = c.call("job_wait", json!({ "job": "j_nothere", "wait_secs": 600 }));
    assert!(err, "{v}");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn guide_serves_the_reference_built_into_the_binary() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let (list, err) = c.call("guide", json!({}));
    assert!(!err);
    let topics: Vec<&str> = list["topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["topic"].as_str().unwrap())
        .collect();
    assert!(
        topics.contains(&"reference") && topics.contains(&"shipped-scripts"),
        "{topics:?}"
    );

    let (v, err) = c.call("guide", json!({ "topic": "reference" }));
    assert!(!err);
    let text = v["text"].as_str().unwrap();
    for want in [
        "`$return`",
        "`max_cycles`",
        "`give_up_after`",
        "`cleanup`",
        "`secret-scan`",
        "eom:publish@3",
        "remote_changed",
    ] {
        assert!(text.contains(want), "{want}");
    }
    assert!(
        !text.contains("docs/pipelines.md"),
        "the reference doesn't send the agent to the repository"
    );

    let (v, err) = c.call("guide", json!({ "topic": "shipped-scripts" }));
    assert!(!err);
    assert!(
        v["text"]
            .as_str()
            .unwrap()
            .contains("- unchanged_draft: nothing new to push")
    );

    let (v, err) = c.call("guide", json!({ "topic": "nope" }));
    assert!(err);
    assert!(v.to_string().contains("shipped-scripts"), "{v}");
}

/// An update replaces the binary a running `eom mcp` started from; `next`
/// then tells the driver this session runs the old one.
#[cfg(unix)]
#[test]
fn next_says_when_the_binary_was_replaced_under_the_server() {
    let repo = Repo::new(&[]);
    let bin_dir = tempfile::tempdir().unwrap();
    let bin = bin_dir.path().join("eom");
    std::fs::copy(eom_bin(), &bin).unwrap();
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("mcp");
    let mut c = Client::spawn(cmd, &repo.dir, "test");

    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert!(v.get("server_outdated").is_none(), "{v}");

    // As self-update does: a new file renamed over the old one.
    let new = bin_dir.path().join("eom.new");
    std::fs::copy(eom_bin(), &new).unwrap();
    std::fs::rename(&new, &bin).unwrap();
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    let rule = v["server_outdated"]["rule"].as_str().unwrap_or_default();
    assert!(rule.contains("restart this session"), "{v}");
}
