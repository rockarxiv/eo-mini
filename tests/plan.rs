//! The plan step: before the implementer starts, the driver itself (no
//! worker) writes a plan, the person approves it or asks for changes, and the
//! approved plan stays on the item, in every later brief.

mod common;

use serde_json::json;

use common::delivery::project;
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};

fn new_item(engine: &Engine, driver: &Driver) -> String {
    engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            body: "Add a greeting, please.".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// Leases the item's plan step as the driver's own and returns its token.
fn driver_step(engine: &Engine, driver: &Driver, key: &str) -> String {
    wait_for_step(engine, key, "plan");
    let v = driver.next(engine, key);
    assert_eq!(v["kind"], "driver_step", "{v}");
    assert_eq!(v["step"], "plan", "{v}");
    assert!(v.get("agent").is_none(), "no worker is named: {v}");
    assert!(v.get("prompt").is_none(), "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("don't spawn a subagent"), "{rule}");
    v["order"].as_str().unwrap().to_string()
}

fn plan(engine: &Engine, tok: &str, text: &str, summary: &str) {
    let r = engine
        .submit(
            tok,
            &json!({ "result": "planned", "plan": text, "summary": summary }),
        )
        .unwrap();
    assert_eq!(r["status"], "routed", "{r}");
    assert!(r["rule"].as_str().unwrap().contains("Call next"), "{r}");
}

fn decide_with(engine: &Engine, key: &str, result: &str, answer: Option<&str>) -> String {
    let d = decision(engine, key);
    engine
        .decide_as(&d, result, answer, "mcp", Some("their words"), None, None)
        .map(|_| String::new())
        .unwrap_or_else(|e| e.to_string())
}

#[test]
fn the_driver_plans_the_person_revises_then_approves_and_the_plan_reaches_every_brief() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);

    // The plan step is the driver's own: its brief says so and points at the
    // worktree to read.
    let tok = driver_step(&engine, &driver, &key);
    let b = engine.brief(&tok).unwrap();
    assert_eq!(b["role"], "driver", "{b}");
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("You are planning"), "{text}");
    assert!(
        text.contains(&repo.worktree(&key).display().to_string()),
        "{text}"
    );
    assert!(
        b["rules"]
            .as_str()
            .unwrap()
            .contains("edit, create and delete nothing"),
        "{b}"
    );
    assert!(b["workdir_exists"].as_bool().unwrap(), "{b}");

    // While the driver holds it, next says to finish it or release it.
    let again = driver.next(&engine, &key);
    assert_eq!(again["kind"], "worker_running", "{again}");
    assert_eq!(again["driver_step"], true, "{again}");
    assert!(
        again["rule"]
            .as_str()
            .unwrap()
            .contains("a step you do yourself"),
        "{again}"
    );

    // An answer without the plan isn't taken.
    let r = engine
        .submit(&tok, &json!({ "result": "planned", "summary": "x" }))
        .unwrap();
    assert_eq!(r["status"], "invalid", "{r}");
    plan(
        &engine,
        &tok,
        "Write hello.txt in the root.",
        "A hello file.",
    );

    // The person reads the whole plan in the question.
    wait_for_step(&engine, &key, "approve-plan");
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "needs_person", "{v}");
    let q = v["question"].as_str().unwrap();
    assert!(q.contains("Write hello.txt in the root."), "{q}");
    assert!(q.contains("A hello file."), "{q}");
    assert_eq!(
        v["results"],
        json!(["approved", "revise", "abandon"]),
        "{v}"
    );

    // `revise` needs what to change.
    let e = decide_with(&engine, &key, "revise", None);
    assert!(e.contains("give what the person wants changed"), "{e}");
    assert_eq!(
        decide_with(&engine, &key, "revise", Some("Put it in docs/ instead.")),
        ""
    );

    // Back at plan, the driver hears what to change and the plan the person read.
    let tok = driver_step(&engine, &driver, &key);
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("asked for changes to the plan"), "{why}");
    assert!(why.contains("Put it in docs/ instead."), "{why}");
    assert!(why.contains("Write hello.txt in the root."), "{why}");
    plan(
        &engine,
        &tok,
        "Write docs/hello.txt.",
        "A hello file in docs.",
    );
    wait_for_step(&engine, &key, "approve-plan");
    assert_eq!(
        decide_with(&engine, &key, "approved", Some("Keep it to one line.")),
        ""
    );

    // The plan is kept on the item.
    let detail = engine.detail(&key).unwrap();
    let kept = detail.plan.as_ref().expect("the approved plan");
    assert_eq!(kept.text, "Write docs/hello.txt.");
    assert_eq!(kept.summary.as_deref(), Some("A hello file in docs."));
    assert_eq!(kept.quote.as_deref(), Some("their words"));
    assert_eq!(kept.answer.as_deref(), Some("Keep it to one line."));
    assert!(
        events(&engine, &key)
            .iter()
            .any(|(k, _)| k == "plan_approved"),
        "{:?}",
        events(&engine, &key)
    );

    // The implementer builds to it, with what the person added, and never
    // sees the plan they sent back as the plan.
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("The plan the person approved"), "{text}");
    assert!(text.contains("Write docs/hello.txt."), "{text}");
    assert!(text.contains("Keep it to one line."), "{text}");
    assert!(!text.contains("Write hello.txt in the root."), "{text}");
    assert!(
        b.get("approved_plan").is_none(),
        "it's in the instructions: {b}"
    );
    std::fs::create_dir_all(repo.worktree(&key).join("docs")).unwrap();
    std::fs::write(repo.worktree(&key).join("docs/hello.txt"), "hello\n").unwrap();
    done(&engine, &tok, "Write docs/hello.txt");

    // So does the reviewer.
    wait_for_step(&engine, &key, "review");
    let tok = lease(&engine, &driver, &key, "review");
    let text = engine.brief(&tok).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("Write docs/hello.txt."), "{text}");
    assert!(text.contains("check the change against it"), "{text}");
}

#[test]
fn abandon_at_the_plan_ends_the_item() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);
    let tok = driver_step(&engine, &driver, &key);
    plan(&engine, &tok, "Something nobody wants.", "No.");
    wait_for_step(&engine, &key, "approve-plan");
    assert_eq!(decide_with(&engine, &key, "abandon", None), "");
    wait_for_jobs(&engine, &key);
    let item = engine.item(&key).unwrap();
    assert_eq!(item.state, "done");
    assert_eq!(item.outcome.as_deref(), Some("abandoned"));
    assert!(engine.detail(&key).unwrap().plan.is_none());
}

#[test]
fn an_older_implement_action_still_gets_the_approved_plan() {
    let (repo, _gh) = project();
    let path = repo.dir.join("eom/actions/implement.yaml");
    let old = std::fs::read_to_string(&path).unwrap();
    assert!(old.contains("  {{plan}}\n"), "{old}");
    std::fs::write(&path, old.replace("  {{plan}}\n", "")).unwrap();
    git(
        &repo.dir,
        &["commit", "-q", "-am", "an older implement action"],
    );
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);
    let tok = driver_step(&engine, &driver, &key);
    plan(&engine, &tok, "Write hello.txt.", "A hello file.");
    wait_for_step(&engine, &key, "approve-plan");
    assert_eq!(decide_with(&engine, &key, "approved", None), "");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    assert_eq!(b["approved_plan"]["text"], "Write hello.txt.", "{b}");
    assert!(
        !b["instructions"]
            .as_str()
            .unwrap()
            .contains("The plan the person approved"),
        "{b}"
    );
}

#[test]
fn a_pipeline_without_a_plan_step_gives_no_plan() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "No plan here");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    assert!(
        !b["instructions"]
            .as_str()
            .unwrap()
            .contains("The plan the person approved"),
        "{b}"
    );
    assert!(b.get("approved_plan").is_none(), "{b}");
    assert!(engine.detail(&key).unwrap().plan.is_none());
}
