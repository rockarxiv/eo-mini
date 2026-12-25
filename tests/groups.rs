//! Group steps: several reviewers on one step at once (`src/groups.rs`).

mod common;

use std::collections::BTreeMap;

use serde_json::{Value, json};

use common::work::{Driver, create, done, lease, wait_for_jobs, wait_for_step};
use common::*;
use eom::engine::{Engine, NewItem};
use eom::ids;
use eom::orders::{Host, NextOpts, QUIET_MS, WorkerReport};

/// Implement, then three reviewers at once; no worktree, so no jobs run.
const TEAM: &str = "name: Team
max_cycles: 2
steps:
  - id: implement
    kind: agent
    role: implementer
    action: implement
    routes: { done: review, no_change: review, needs_input: needs-attention,
              attempts_exhausted: needs-attention }
  - id: review
    kind: group
    max_attempts: 2
    members:
      - { id: general, role: reviewer, action: review }
      - id: security
        role: reviewer
        action: review
        instructions: Look only for security holes.
      - { id: speed, role: planner, action: review }
    routes: { approved: done, changes_requested: implement, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: needs-attention
    kind: person
    question: \"Retry, rework or abandon?\"
    results: [retry, rework, abandon]
    routes: { retry: $return, rework: implement, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
  - id: abandoned
    kind: done
    outcome: abandoned
";

fn repo(pipeline: &str) -> Repo {
    let repo = Repo::new(&[]);
    std::fs::write(repo.dir.join("eom/pipelines/team.yaml"), pipeline).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "a team"]);
    repo
}

struct Run {
    engine: Engine,
    driver: String,
    key: String,
    _repo: Repo,
}

impl Run {
    /// An item on [`TEAM`] whose implementer just finished, the clock held.
    fn at_review() -> Run {
        let run = Run::on(repo(TEAM));
        run.implement();
        run
    }

    /// An item on the repository's `team` pipeline, at its first step.
    fn on(repo: Repo) -> Run {
        let engine = repo.engine();
        engine.clock.set(Some(ids::now_ms()));
        let driver = engine.register_driver(None).unwrap();
        let key = engine
            .create_item(&NewItem {
                title: "Add a flag".into(),
                pipeline: Some("team".into()),
                driver_id: Some(driver.clone()),
                ..NewItem::default()
            })
            .unwrap()
            .key;
        Run {
            engine,
            driver,
            key,
            _repo: repo,
        }
    }

    fn next_on(&self, host: Host) -> Value {
        self.engine
            .next(
                &self.driver,
                &NextOpts {
                    item: None,
                    force: false,
                    host,
                    watcher: false,
                },
            )
            .unwrap()
    }

    fn next(&self) -> Value {
        self.next_on(Host::ClaudePlugin)
    }

    fn implement(&self) -> Value {
        let v = self.next();
        assert_eq!(v["step"], "implement", "{v}");
        let tok = v["order"].as_str().unwrap();
        let brief = self.engine.brief(tok).unwrap();
        self.engine
            .submit(
                tok,
                &json!({ "result": "done", "commit_message": "Add the flag" }),
            )
            .unwrap();
        self.report(tok, "the-implementer");
        brief
    }

    /// The driver's release once a worker finished, with the host's id for it.
    fn report(&self, tok: &str, worker: &str) {
        let report = WorkerReport {
            id: Some(worker.into()),
            continued: Some(false),
        };
        self.engine.release_with(tok, None, &report).unwrap();
    }

    /// Leases the whole group and gives each member's token.
    fn spawn_all(&self) -> BTreeMap<String, String> {
        let v = self.next();
        assert_eq!(v["kind"], "spawn_subagents", "{v}");
        tokens(&v)
    }

    fn submit(&self, tok: &str, answer: Value) -> Value {
        self.engine.submit(tok, &answer).unwrap()
    }

    fn step(&self) -> String {
        self.engine.item(&self.key).unwrap().step.unwrap()
    }

    fn advance(&self, ms: i64) {
        self.engine.clock.set(Some(self.engine.now() + ms));
    }

    /// The worker behind `tok` ends without a word.
    fn give_up(&self, tok: &str) {
        self.advance(QUIET_MS + 1);
        let r = self.engine.release(tok, None).unwrap();
        assert_eq!(r["status"], "released", "{r}");
    }

    fn decide(&self, result: &str, answer: Option<&str>) {
        let v = self.next();
        assert_eq!(v["kind"], "needs_person", "{v}");
        self.decide_shown(&v, result, answer);
    }

    /// The person's answer to the question in `v`.
    fn decide_shown(&self, v: &Value, result: &str, answer: Option<&str>) {
        self.engine
            .decide(v["decision_id"].as_str().unwrap(), result, answer, "mcp")
            .unwrap();
    }

    fn payload(&self, step: &str) -> Value {
        self.engine
            .detail(&self.key)
            .unwrap()
            .entries
            .into_iter()
            .rfind(|e| e.step == step)
            .unwrap()
            .payload
    }
}

fn tokens(v: &Value) -> BTreeMap<String, String> {
    v["workers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["member"].as_str().unwrap().to_string(),
                w["order"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn approve(summary: &str) -> Value {
    json!({ "result": "approved", "summary": summary })
}

fn change(summary: &str, changes: &[&str]) -> Value {
    json!({ "result": "changes_requested", "summary": summary, "changes": changes })
}

// ---------------------------------------------------------------- starting together

#[test]
fn next_hands_out_every_member_at_once_each_with_its_own_brief() {
    let run = Run::at_review();
    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagents", "{v}");
    assert_eq!(v["item"], run.key.as_str());
    assert_eq!(v["step"], "review");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("start all 3 workers"), "{rule}");
    assert!(
        rule.contains("before you wait for any of them") && rule.contains("too many agents"),
        "{rule}"
    );
    let workers = v["workers"].as_array().unwrap();
    let ids: Vec<&str> = workers
        .iter()
        .map(|w| w["member"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["general", "security", "speed"]);
    for w in workers {
        let tok = w["order"].as_str().unwrap();
        assert!(w["prompt"].as_str().unwrap().contains(tok), "{w}");
        assert!(w["rule"].as_str().unwrap().contains("word for word"), "{w}");
        assert!(w.get("kind").is_none(), "{w}");
    }
    assert_eq!(workers[1]["agent"], "eom:eom-reviewer");
    assert_eq!(workers[2]["agent"], "eom:eom-planner");

    // The token says who is calling, so each brief is that member's own.
    let t = tokens(&v);
    assert_eq!(
        t.values().collect::<std::collections::BTreeSet<_>>().len(),
        3
    );
    let b = run.engine.brief(&t["security"]).unwrap();
    assert_eq!(b["group"]["member"], "security", "{b}");
    assert_eq!(
        b["group"]["members"],
        json!(["general", "security", "speed"])
    );
    assert_eq!(b["role"], "reviewer");
    assert_eq!(b["step"], "review");
    assert_eq!(b["max_attempts"], 2);
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("You are reviewing"), "{text}");
    assert!(text.contains("You are `security`"), "{text}");
    assert!(text.ends_with("Look only for security holes."), "{text}");
    let b = run.engine.brief(&t["speed"]).unwrap();
    assert_eq!(b["role"], "planner");
    let text = b["instructions"].as_str().unwrap();
    assert!(!text.contains("security holes"), "{text}");
}

#[test]
fn the_step_waits_for_every_answer_in_any_order() {
    let run = Run::at_review();
    let t = run.spawn_all();
    let v = run.next();
    assert_eq!(v["kind"], "worker_running", "{v}");
    assert_eq!(v["running"].as_array().unwrap().len(), 3, "{v}");
    assert_eq!(
        run.engine
            .waiting_on(&run.engine.item(&run.key).unwrap())
            .unwrap(),
        "3 workers"
    );

    let r = run.submit(&t["speed"], approve("Fast enough."));
    assert_eq!(r["status"], "recorded", "{r}");
    assert_eq!(r["still_out"], json!(["general", "security"]));
    // The same answer again is still only recorded; another is refused.
    let r = run.submit(&t["speed"], approve("Fast enough."));
    assert_eq!(r["status"], "recorded", "{r}");
    assert!(run.engine.submit(&t["speed"], &approve("Else")).is_err());
    assert_eq!(run.step(), "review");
    // A release after an answer is harmless, as on any step.
    let r = run.engine.release(&t["speed"], None).unwrap();
    assert_eq!(r["status"], "nothing_to_do", "{r}");

    run.submit(&t["general"], approve("Fine."));
    assert_eq!(run.step(), "review");
    let v = run.next();
    assert_eq!(v["kind"], "worker_running", "{v}");
    assert_eq!(v["order"], t["security"].as_str(), "{v}");
    let r = run.submit(&t["security"], approve("No holes."));
    assert_eq!(r["status"], "routed", "{r}");
    assert_eq!(run.engine.item(&run.key).unwrap().state, "done");
    let p = run.payload("done");
    assert_eq!(p["result"], "approved");
    assert_eq!(
        p["summary"],
        "general: Fine.\n\nsecurity: No holes.\n\nspeed: Fast enough."
    );
}

#[test]
fn a_listening_session_gets_one_line_for_the_whole_group() {
    let run = Run::at_review();
    let session = std::process::Command::new("sleep").arg("60").spawn();
    let mut session = session.unwrap();
    let info = eom::proc::info(session.id()).unwrap();
    let owner = run.engine.register_driver(Some(&info)).unwrap();
    let opts = NextOpts {
        item: Some(run.key.as_str()),
        force: true,
        host: Host::ClaudePlugin,
        watcher: false,
    };
    let v = run.engine.next(&owner, &opts).unwrap();
    let t = tokens(&v);
    let l = run.engine.register_listener(Some(&info)).unwrap();
    assert!(run.engine.due_lines(&l).unwrap().is_empty());
    run.advance(QUIET_MS + 1);
    for tok in t.values() {
        run.engine.release(tok, None).unwrap();
    }
    run.engine.listener_heartbeat(&l).unwrap();
    let lines = run.engine.due_lines(&l).unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("has work for an agent"), "{lines:?}");
    session.kill().unwrap();
    session.wait().unwrap();
}

// ---------------------------------------------------------------- one result

#[test]
fn any_request_for_changes_gives_the_implementer_one_list_and_all_review_again() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.submit(
        &t["security"],
        change("One hole.", &["Escape the name.", "Drop the eval."]),
    );
    run.submit(&t["general"], approve("Reads well."));
    let r = run.submit(&t["speed"], change("One slow loop.", &["Cache the list."]));
    assert_eq!(r["result"], "changes_requested", "{r}");
    assert_eq!(run.step(), "implement");
    let p = run.payload("implement");
    assert_eq!(
        p["changes"],
        json!([
            "security: Escape the name.",
            "security: Drop the eval.",
            "speed: Cache the list."
        ])
    );

    let brief = run.implement();
    let why = brief["why_here"].as_str().unwrap();
    for part in [
        "The group at review asked for changes.",
        "From general (reviewer), who approved it:\nTheir summary: Reads well.",
        "From security (reviewer), who asked for changes:\n- Escape the name.\n- Drop the eval.\nTheir summary: One hole.",
        "From speed (planner), who asked for changes:\n- Cache the list.",
    ] {
        assert!(why.contains(part), "missing {part:?} in {why}");
    }

    // The code changed, so everyone reviews again, and each reviewer's brief
    // has the whole history: every reviewer's findings, under their names.
    let again = run.spawn_all();
    assert_eq!(again.len(), 3);
    for tok in again.values() {
        let b = run.engine.brief(tok).unwrap();
        let text = b["instructions"].as_str().unwrap();
        for part in [
            "From general (reviewer), who approved it:",
            "- Escape the name.",
            "- Cache the list.",
        ] {
            assert!(text.contains(part), "missing {part:?} in {text}");
        }
    }
    for tok in again.values() {
        run.submit(tok, approve("Good now."));
    }
    assert_eq!(run.engine.item(&run.key).unwrap().state, "done");
}

#[test]
fn going_back_counts_one_cycle_however_many_asked() {
    let run = Run::at_review();
    for lap in 0..2 {
        let t = run.spawn_all();
        for tok in t.values() {
            run.submit(tok, change("No.", &["Fix it."]));
        }
        assert_eq!(run.step(), "implement", "lap {lap}");
        run.implement();
    }
    // The third time is past max_cycles.
    for tok in run.spawn_all().values() {
        run.submit(tok, change("No.", &["Fix it."]));
    }
    assert_eq!(run.step(), "needs-attention");
    // Every member had answered, so a retry starts the whole group over.
    run.decide("retry", None);
    assert_eq!(run.spawn_all().len(), 3);
}

// ---------------------------------------------------------------- one that fails

#[test]
fn a_member_that_ends_without_an_answer_runs_again_alone() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.advance(QUIET_MS + 1);
    run.engine.heartbeat(&t["general"]).unwrap();
    let r = run.engine.release(&t["security"], None).unwrap();
    assert_eq!(r["status"], "released", "{r}");
    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["member"], "security");
    assert_eq!(v["replaces"], t["security"].as_str());
    let second = v["order"].as_str().unwrap().to_string();
    assert_eq!(run.engine.brief(&second).unwrap()["attempt"], 2);
    // The old worker is shut out, and the others never noticed.
    assert!(run.engine.brief(&t["security"]).is_err());
    assert_eq!(run.engine.brief(&t["general"]).unwrap()["attempt"], 1);
    run.submit(&t["general"], approve("Fine."));
    run.submit(&t["speed"], approve("Fine."));
    run.submit(&second, approve("Fine."));
    assert_eq!(run.engine.item(&run.key).unwrap().state, "done");
}

#[test]
fn a_member_out_of_attempts_stops_the_item_only_once_the_others_are_in() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.give_up(&t["security"]);
    let again = run.next()["order"].as_str().unwrap().to_string();
    run.give_up(&again);
    // Security is out of its two attempts; the others' work isn't lost.
    assert_eq!(run.step(), "review");
    let v = run.next();
    assert_eq!(v["kind"], "worker_running", "{v}");
    assert_eq!(v["running"].as_array().unwrap().len(), 2, "{v}");
    run.submit(&t["general"], change("No.", &["Rename it."]));
    run.submit(&t["speed"], approve("Fine."));
    assert_eq!(run.step(), "needs-attention");
    let p = run.payload("needs-attention");
    let why = p["why"].as_str().unwrap();
    assert!(why.starts_with("security was offered 2 times"), "{why}");

    // Retry: only security runs again, and the answers are put together.
    run.decide("retry", None);
    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["member"], "security");
    let tok = v["order"].as_str().unwrap();
    assert_eq!(run.engine.brief(tok).unwrap()["attempt"], 1);
    run.submit(tok, approve("No holes."));
    assert_eq!(run.step(), "implement");
    let p = run.payload("implement");
    assert_eq!(p["changes"], json!(["general: Rename it."]));
    assert_eq!(p["members"][0]["kept"], true);
    assert!(p["members"][1].get("kept").is_none(), "{p}");
}

#[test]
fn a_release_of_one_member_leaves_the_running_ones_alone() {
    let run = Run::at_review();
    let t = run.spawn_all();
    let r = run.engine.release(&t["speed"], None).unwrap();
    assert_eq!(r["status"], "release_pending", "{r}");
    let v = run.next();
    assert_eq!(v["kind"], "release_pending", "{v}");
    assert_eq!(v["member"], "speed");
    assert_eq!(v["running"].as_array().unwrap().len(), 2, "{v}");
    assert!(v["rule"].as_str().unwrap().contains("leave them at work"));
    run.advance(QUIET_MS + 1);
    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["member"], "speed");
}

// ---------------------------------------------------------------- one that asks

#[test]
fn a_question_waits_for_the_others_and_only_that_member_runs_again() {
    let run = Run::at_review();
    let t = run.spawn_all();
    let a = run
        .engine
        .ask(&t["security"], "Is the admin page public?")
        .unwrap();
    assert_eq!(a["status"], "asked", "{a}");
    assert_eq!(a["decision_id"], Value::Null, "{a}");
    assert_eq!(run.step(), "review");
    run.submit(&t["general"], change("Nearly.", &["Rename it."]));
    run.submit(&t["speed"], approve("Fine."));

    let v = run.next();
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert_eq!(
        v["worker_question"],
        "security asks: Is the admin page public?\n\nMeanwhile, general asked for changes; speed approved it."
    );
    run.decide_shown(&v, "retry", Some("Yes, it's public."));

    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["member"], "security");
    let tok = v["order"].as_str().unwrap();
    let b = run.engine.brief(tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("Yes, it's public."), "{why}");
    run.submit(tok, change("A hole.", &["Check the login."]));
    assert_eq!(
        run.payload("implement")["changes"],
        json!(["general: Rename it.", "security: Check the login."])
    );
}

#[test]
fn an_edit_of_the_item_makes_the_kept_answers_run_again() {
    let run = Run::at_review();
    let t = run.spawn_all();
    // What the item asks for can't change under its reviewers.
    let edit = eom::edit::ItemEdit {
        title: Some("Add another flag".into()),
        ..Default::default()
    };
    let e = run
        .engine
        .edit_item(&run.key, &edit, "call it that", "mcp")
        .unwrap_err();
    assert!(format!("{e:#}").contains("is in review"), "{e:#}");
    run.submit(&t["general"], approve("Fine."));
    run.submit(&t["speed"], approve("Fine."));
    run.engine.ask(&t["security"], "Public?").unwrap();
    run.advance(1000);
    run.engine
        .edit_item(&run.key, &edit, "call it that", "mcp")
        .unwrap();
    run.decide("retry", Some("Yes."));
    assert_eq!(run.spawn_all().len(), 3);
}

// ---------------------------------------------------------------- the rest of the loop

#[test]
fn cancelling_shuts_out_every_member() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.submit(&t["speed"], approve("Fine."));
    run.engine
        .cancel_item(&run.key, None, Some("stop"))
        .unwrap();
    for m in ["general", "security"] {
        let e = run.engine.submit(&t[m], &approve("Fine.")).unwrap_err();
        assert!(format!("{e:#}").contains("stopped"), "{e:#}");
    }
    assert_eq!(run.next()["kind"], "idle");
}

#[test]
fn a_paused_group_offers_no_worker_and_keeps_the_answers_that_come_in() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.give_up(&t["security"]);
    run.engine.pause_item(&run.key, "hold it", "mcp").unwrap();
    assert_eq!(run.next()["kind"], "paused");
    run.submit(&t["general"], approve("Fine."));
    run.engine.resume_item(&run.key, "go on", "mcp").unwrap();
    let v = run.next();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["member"], "security");
}

#[test]
fn another_session_that_takes_over_starts_only_the_unanswered_members() {
    let run = Run::at_review();
    let t = run.spawn_all();
    run.submit(&t["general"], approve("Fine."));
    let other = run.engine.register_driver(None).unwrap();
    let opts = |force| NextOpts {
        item: Some(run.key.as_str()),
        force,
        host: Host::CodexAgents,
        watcher: false,
    };
    let v = run.engine.next(&other, &opts(false)).unwrap();
    assert_eq!(v["kind"], "owned_elsewhere", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.contains(&t["speed"]) && rule.contains(&t["security"]),
        "{rule}"
    );
    let v = run.engine.next(&other, &opts(true)).unwrap();
    assert_eq!(v["kind"], "spawn_subagents", "{v}");
    let again = tokens(&v);
    assert_eq!(again.keys().collect::<Vec<_>>(), ["security", "speed"]);
    assert_eq!(v["workers"][0]["agent"], "eom_reviewer");
}

#[test]
fn an_implementer_carries_on_past_the_reviewers_of_a_group() {
    let run = Run::at_review();
    let v = run.next();
    assert!(
        !v["workers"][0]["rule"]
            .as_str()
            .unwrap()
            .contains("worker_id"),
        "{v}"
    );
    for tok in tokens(&v).values() {
        run.submit(tok, change("No.", &["Fix it."]));
        run.report(tok, "a-reviewer");
    }
    let v = run.next();
    assert_eq!(v["step"], "implement", "{v}");
    assert_eq!(v["continue"]["worker_id"], "the-implementer", "{v}");
}

#[test]
fn a_member_in_a_role_of_the_projects_own_works_by_its_rules() {
    let pipeline = TEAM.replace(
        "{ id: speed, role: planner, action: review }",
        "{ id: speed, role: speed-reviewer, action: review }",
    );
    assert_ne!(pipeline, TEAM);
    let repo = repo(&pipeline);
    std::fs::create_dir_all(repo.dir.join("eom/roles")).unwrap();
    std::fs::write(
        repo.dir.join("eom/roles/speed-reviewer.yaml"),
        "name: speed-reviewer\ndescription: Speed.\naccess: run\ninstructions: Look for slow loops.\n",
    )
    .unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "a role"]);
    let run = Run::on(repo);
    run.implement();
    let v = run.next();
    let w = &v["workers"][2];
    assert_eq!(w["role"], "speed-reviewer", "{v}");
    assert_eq!(w["agent"], "eom:eom-reviewer", "{v}");
    let t = tokens(&v);
    let b = run.engine.brief(&t["speed"]).unwrap();
    assert!(b["role_rules"].to_string().contains("slow loops"), "{b}");
    let b = run.engine.brief(&t["general"]).unwrap();
    assert!(b.get("role_rules").is_none(), "{b}");
    run.submit(&t["speed"], change("One.", &["Cache it."]));
    run.submit(&t["general"], approve("Fine."));
    run.submit(&t["security"], approve("Fine."));
    let b = run.implement();
    assert!(
        b["why_here"]
            .as_str()
            .unwrap()
            .contains("From speed (speed-reviewer), who asked for changes:"),
        "{b}"
    );
}

#[test]
fn members_that_differ_answer_by_precedence() {
    let pipeline = TEAM
        .replace(
            "    max_attempts: 2\n",
            "    max_attempts: 2\n    precedence: [risky, unclear, clear]\n",
        )
        .replace("action: review }", "action: triage }")
        .replace("action: review\n", "action: triage\n")
        .replace(
            "routes: { approved: done, changes_requested: implement,",
            "routes: { clear: done, unclear: needs-attention, risky: implement,",
        );
    let repo = repo(&pipeline);
    std::fs::write(
        repo.dir.join("eom/actions/triage.yaml"),
        "name: triage\nresults: [clear, unclear, risky]\nbrief: Look at {{item.key}}.\nschema:\n  type: object\n  required: [result]\n  properties:\n    result: { enum: [clear, unclear, risky] }\n    risks: { type: array }\n",
    )
    .unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "triage"]);
    let run = Run::on(repo);
    run.implement();
    let t = run.spawn_all();
    run.submit(&t["general"], json!({ "result": "clear" }));
    run.submit(
        &t["security"],
        json!({ "result": "risky", "risks": ["eval"] }),
    );
    run.submit(&t["speed"], json!({ "result": "unclear" }));
    assert_eq!(run.step(), "implement");
    let v = run.next();
    let b = run.engine.brief(v["order"].as_str().unwrap()).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("review finished with `risky`."), "{why}");
    assert!(
        why.contains("From security (reviewer), who answered `risky`:\nrisks: [\"eval\"]"),
        "{why}"
    );
}

// ---------------------------------------------------------------- with real commits

/// An item on a pipeline with a real worktree and two reviewers.
struct Real {
    engine: Engine,
    driver: Driver,
    key: String,
    repo: Repo,
}

impl Real {
    fn new() -> Real {
        let pipeline = MINIMAL.replace(
            "    kind: agent\n    role: reviewer\n    action: review\n",
            "    kind: group\n    members:\n      - { id: general, role: reviewer, action: review }\n      - { id: security, role: reviewer, action: review }\n",
        );
        assert_ne!(pipeline, MINIMAL);
        let repo = Repo::with(&[], |_| {});
        std::fs::write(repo.dir.join("eom/pipelines/minimal.yaml"), pipeline).unwrap();
        git(&repo.dir, &["add", "eom"]);
        git(&repo.dir, &["commit", "-q", "-m", "a team"]);
        let engine = repo.engine();
        let driver = Driver::start(&engine);
        let key = create(&engine, &driver, "Say hello");
        Real {
            engine,
            driver,
            key,
            repo,
        }
    }

    /// Implements `text` and leases both reviewers.
    fn implement(&self, text: &str) -> BTreeMap<String, String> {
        wait_for_step(&self.engine, &self.key, "implement");
        let tok = lease(&self.engine, &self.driver, &self.key, "implement");
        std::fs::write(self.repo.worktree(&self.key).join("hello.txt"), text).unwrap();
        done(&self.engine, &tok, "Say hello");
        wait_for_step(&self.engine, &self.key, "review");
        let v = self.driver.next(&self.engine, &self.key);
        assert_eq!(v["kind"], "spawn_subagents", "{v}");
        tokens(&v)
    }
}

#[test]
fn only_a_unanimous_approval_binds_the_commit() {
    let r = Real::new();
    let t = r.implement("hello\n");
    r.engine.submit(&t["general"], &approve("Fine.")).unwrap();
    r.engine
        .submit(&t["security"], &change("No.", &["Say it louder."]))
        .unwrap();
    let item = r.engine.item(&r.key).unwrap();
    assert!(item.last_verified_commit.is_some());
    assert_eq!(item.last_reviewed_commit, item.last_verified_commit);
    assert_eq!(item.approved_commit, None);

    let t = r.implement("HELLO\n");
    r.engine.submit(&t["general"], &approve("Fine.")).unwrap();
    assert_eq!(r.engine.item(&r.key).unwrap().approved_commit, None);
    r.engine.submit(&t["security"], &approve("Fine.")).unwrap();
    let item = r.engine.item(&r.key).unwrap();
    assert_eq!(item.outcome.as_deref(), Some("success"));
    assert!(item.approved_commit.is_some());
    assert_eq!(item.approved_commit, item.last_verified_commit);
    wait_for_jobs(&r.engine, &r.key);
}

#[test]
fn rework_after_a_question_still_tells_the_implementer_what_the_others_found() {
    let r = Real::new();
    let t = r.implement("hello\n");
    r.engine
        .submit(&t["general"], &change("Nearly.", &["Rename it."]))
        .unwrap();
    // The last one out asks, so its question is with the person at once.
    let a = r.engine.ask(&t["security"], "Public?").unwrap();
    r.engine
        .decide(
            a["decision_id"].as_str().unwrap(),
            "rework",
            Some("Make it private."),
            "mcp",
        )
        .unwrap();
    let tok = lease(&r.engine, &r.driver, &r.key, "implement");
    let b = r.engine.brief(&tok).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("- Rename it."), "{text}");
    assert!(text.contains("Make it private."), "{text}");
}
