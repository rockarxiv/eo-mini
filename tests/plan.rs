//! The plan step: before the implementer starts, the driver itself (no
//! worker) writes a plan, the person approves it or asks for changes, and the
//! approved plan stays on the item, in every later brief.

mod common;

use serde_json::json;

use common::client;
use common::delivery::{project, watching};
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

/// Asks for the item's decision as the driver would, answers it with an
/// updated plan, and returns the error, or nothing.
fn decide_updating(
    engine: &Engine,
    key: &str,
    result: &str,
    answer: Option<&str>,
    updated_plan: &str,
) -> String {
    let d = decision(engine, key);
    engine
        .decide_with_plan(
            &d,
            result,
            answer,
            "mcp",
            Some("no, do it another way"),
            None,
            None,
            Some(updated_plan),
        )
        .map(|_| String::new())
        .unwrap_or_else(|e| e.to_string())
}

/// Submits work whose tests fail until the item stops for the person, and
/// leaves the worktree with the tests as they were.
fn exhaust_implement(repo: &Repo, engine: &Engine, driver: &Driver, key: &str) {
    let test = repo.worktree(key).join("test.sh");
    wait_for_step(engine, key, "implement");
    let fine = std::fs::read_to_string(&test).unwrap();
    std::fs::write(&test, "exit 1\n").unwrap();
    for _ in 0..3 {
        wait_for_step(engine, key, "implement");
        let tok = lease(engine, driver, key, "implement");
        done(engine, &tok, "Break the tests");
    }
    wait_for_step(engine, key, "needs-attention");
    std::fs::write(&test, fine).unwrap();
}

fn instructions(engine: &Engine, tok: &str) -> String {
    engine.brief(tok).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn rework_with_another_approach_updates_the_plan_without_asking_again() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);
    let tok = driver_step(&engine, &driver, &key);
    plan(
        &engine,
        &tok,
        "Write hello.txt in the root.",
        "A hello file.",
    );

    // At the plan's own approval, a change goes through `revise`.
    wait_for_step(&engine, &key, "approve-plan");
    let v = driver.next(&engine, &key);
    assert!(!v["rule"].as_str().unwrap().contains("updated_plan"), "{v}");
    let e = decide_updating(&engine, &key, "approved", Some("Do it."), "Other.");
    assert!(e.contains("deciding on the plan itself"), "{e}");
    assert_eq!(decide_with(&engine, &key, "approved", None), "");

    // The item stops for the person, and the driver hears that it may
    // update the plan from what they say.
    exhaust_implement(&repo, &engine, &driver, &key);
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "needs_person", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("pass it as updated_plan"), "{rule}");
    assert!(
        rule.contains("Don't ask them to approve it again"),
        "{rule}"
    );

    // Only from their instructions, and only when a worker follows.
    let e = decide_updating(&engine, &key, "rework", None, "Other.");
    assert!(e.contains("give their instructions as the answer"), "{e}");
    let e = decide_updating(&engine, &key, "abandon", Some("Stop."), "Other.");
    assert!(e.contains("doesn't send"), "{e}");
    assert_eq!(
        decide_updating(
            &engine,
            &key,
            "rework",
            Some("Print it from a script instead."),
            "Write hello.sh, which prints hello.",
        ),
        ""
    );

    // Straight to the implementer, with the plan as updated: never as one
    // the person approved, with their words beside it.
    wait_for_step(&engine, &key, "implement");
    let kept = engine.detail(&key).unwrap().plan.unwrap();
    assert_eq!(kept.text, "Write hello.sh, which prints hello.");
    assert!(kept.approved_at.is_none() && kept.updated_at.is_some());
    assert!(kept.summary.is_none());
    assert_eq!(kept.quote.as_deref(), Some("no, do it another way"));
    assert!(
        events(&engine, &key)
            .iter()
            .any(|(k, _)| k == "plan_updated")
    );
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("Print it from a script instead."), "{why}");
    assert!(why.contains("updated the item's plan from this"), "{why}");
    let text = b["instructions"].as_str().unwrap();
    for has in [
        "as the main agent updated it",
        "The person hasn't read this version",
        "Write hello.sh, which prints hello.",
        "The person's words: no, do it another way",
        "Their instructions, as passed on: Print it from a script instead.",
        // The earlier approval stays in the history, without its plan.
        "The person approved the plan for this item.",
    ] {
        assert!(text.contains(has), "no `{has}` in: {text}");
    }
    for gone in [
        "The plan the person approved",
        "as the approved plan",
        "Write hello.txt in the root.",
    ] {
        assert!(!text.contains(gone), "`{gone}` in: {text}");
    }
    std::fs::write(repo.worktree(&key).join("hello.sh"), "echo hello\n").unwrap();
    done(&engine, &tok, "Write hello.sh");

    // The reviewer checks against the updated plan, and what it asks to
    // change leaves the plan as it is.
    wait_for_step(&engine, &key, "review");
    let tok = lease(&engine, &driver, &key, "review");
    let text = instructions(&engine, &tok);
    assert!(
        text.contains("Write hello.sh, which prints hello."),
        "{text}"
    );
    assert!(!text.contains("The plan the person approved"), "{text}");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "Close.", "changes": ["Use printf."] }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "implement");
    assert_eq!(
        engine.detail(&key).unwrap().plan.unwrap().text,
        "Write hello.sh, which prints hello."
    );
}

#[test]
fn rework_that_leaves_the_plan_alone_keeps_it_as_approved() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);
    let tok = driver_step(&engine, &driver, &key);
    plan(&engine, &tok, "Write hello.txt.", "A hello file.");
    wait_for_step(&engine, &key, "approve-plan");
    assert_eq!(decide_with(&engine, &key, "approved", None), "");
    exhaust_implement(&repo, &engine, &driver, &key);
    assert_eq!(
        decide_with(&engine, &key, "rework", Some("Fix the typo.")),
        ""
    );
    wait_for_step(&engine, &key, "implement");
    let kept = engine.detail(&key).unwrap().plan.unwrap();
    assert_eq!(kept.text, "Write hello.txt.");
    assert!(kept.approved_at.is_some() && kept.updated_at.is_none());
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("The plan the person approved"), "{text}");
    assert!(text.contains("their later words win"), "{text}");
    assert!(!text.contains("updated the item's plan"), "{text}");
}

#[test]
fn an_answer_through_mcp_updates_the_plan_for_an_older_implement_action_too() {
    let (repo, _gh) = project();
    let path = repo.dir.join("eom/actions/implement.yaml");
    let old = std::fs::read_to_string(&path).unwrap();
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
    engine.ask(&tok, "A text file or a script?").unwrap();
    wait_for_step(&engine, &key, "needs-attention");

    let mut c = client::Client::start(&repo.dir);
    let (v, failed) = c.call(
        "decide",
        json!({
            "decision_id": decision(&engine, &key),
            "result": "retry",
            "answer": "A script.",
            "quote": "make it a script",
            "updated_plan": "Write hello.sh.",
        }),
    );
    assert!(!failed, "{v}");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    assert!(b.get("approved_plan").is_none(), "{b}");
    assert_eq!(b["updated_plan"]["text"], "Write hello.sh.", "{b}");
    assert_eq!(b["updated_plan"]["person_said"], "make it a script", "{b}");
    assert_eq!(b["updated_plan"]["answer"], "A script.", "{b}");
}

#[test]
fn an_approved_change_from_pr_comments_can_update_the_plan() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    gh.add_collaborator("rev");
    gh.comment(1, "comment", "rev", "Make it a script.", json!({}));
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "plan-replies");
    let tok = lease(&engine, &driver, &key, "plan-replies");
    engine
        .submit(
            &tok,
            &json!({
                "result": "planned_change",
                "summary": "Make it a script.",
                "change": "Replace hello.txt with hello.sh.",
            }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "approve-change");
    let v = driver.next(&engine, &key);
    assert!(v["rule"].as_str().unwrap().contains("updated_plan"), "{v}");

    // The approved change is what the plan follows, so no answer is needed.
    assert_eq!(
        decide_updating(&engine, &key, "approved", None, "Write hello.sh."),
        ""
    );
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("Replace hello.txt with hello.sh."), "{why}");
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("Write hello.sh."), "{text}");
    assert!(text.contains("as the main agent updated it"), "{text}");
}

#[test]
fn a_new_plan_has_every_member_of_a_group_look_again() {
    let (repo, _gh) = project();
    let delivery = repo.dir.join("eom/pipelines/delivery.yaml");
    let src = std::fs::read_to_string(&delivery).unwrap();
    std::fs::write(&delivery, grouped_review(&src)).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "Two reviewers"]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);
    plan_approved(&engine, &driver, &key);
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(&engine, &tok, "Write hello.txt");
    wait_for_step(&engine, &key, "review");
    let approved = json!({ "result": "approved", "summary": "Fine." });

    // One approves and one asks, twice: an answer that leaves the plan alone
    // keeps the approval, and one that changes it doesn't.
    let mut t = lease_group(&engine, &driver, &key);
    engine.submit(&t["general"], &approved).unwrap();
    engine.ask(&t["security"], "Is it public?").unwrap();
    wait_for_step(&engine, &key, "needs-attention");
    let e = decide_with(&engine, &key, "retry", Some("Yes."));
    assert_eq!(e, "");
    wait_for_step(&engine, &key, "review");
    t = lease_group(&engine, &driver, &key);
    assert_eq!(t.keys().collect::<Vec<_>>(), ["security"]);
    engine.ask(&t["security"], "In a file?").unwrap();
    wait_for_step(&engine, &key, "needs-attention");
    let v = driver.next(&engine, &key);
    assert!(v["rule"].as_str().unwrap().contains("updated_plan"), "{v}");
    let e = decide_updating(
        &engine,
        &key,
        "retry",
        Some("No, in the README."),
        "Say hello in the README.",
    );
    assert_eq!(e, "");
    wait_for_step(&engine, &key, "review");
    t = lease_group(&engine, &driver, &key);
    assert_eq!(t.len(), 2);
    let text = instructions(&engine, &t["general"]);
    assert!(text.contains("Say hello in the README."), "{text}");
}

#[test]
fn an_item_without_a_plan_has_none_to_update() {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
    });
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "No plan here");
    exhaust_implement(&repo, &engine, &driver, &key);
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert!(!v["rule"].as_str().unwrap().contains("updated_plan"), "{v}");
    let e = decide_updating(&engine, &key, "rework", Some("Another way."), "Other.");
    assert!(e.contains("has no approved plan"), "{e}");
    assert_eq!(
        decide_with(&engine, &key, "rework", Some("Another way.")),
        ""
    );
    wait_for_step(&engine, &key, "implement");
    assert!(engine.detail(&key).unwrap().plan.is_none());
}

/// The items `item_list` finds for a text, each with where it was found.
fn search(engine: &Engine, text: &str) -> Vec<(String, String, String)> {
    let filter = eom::browse::ItemFilter {
        text: Some(text.into()),
        ..Default::default()
    };
    let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    engine.item_list(&filter, None, None).unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (s(&i["key"]), s(&i["found_in"]), s(&i["excerpt"])))
        .collect()
}

#[test]
fn item_list_finds_the_plan_an_item_is_built_to_and_no_other() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, &driver);

    // A plan the person hasn't approved isn't the item's plan yet, and one
    // they sent back never was.
    let tok = driver_step(&engine, &driver, &key);
    plan(&engine, &tok, "Keep it in marzipan.txt.", "A file.");
    wait_for_step(&engine, &key, "approve-plan");
    assert!(search(&engine, "marzipan").is_empty());
    assert_eq!(
        decide_with(&engine, &key, "revise", Some("Another file.")),
        ""
    );
    let tok = driver_step(&engine, &driver, &key);
    plan(&engine, &tok, "Keep it in nougat.txt.", "A file.");
    wait_for_step(&engine, &key, "approve-plan");
    assert!(search(&engine, "nougat").is_empty());

    assert_eq!(decide_with(&engine, &key, "approved", None), "");
    let hit = |text: &str| (key.clone(), "plan".to_string(), text.to_string());
    assert_eq!(search(&engine, "NOUGAT"), [hit("Keep it in nougat.txt.")]);
    assert!(search(&engine, "marzipan").is_empty());

    // On rework the driver's update takes the approved plan's place.
    exhaust_implement(&repo, &engine, &driver, &key);
    assert_eq!(
        decide_updating(
            &engine,
            &key,
            "rework",
            Some("Use a script."),
            "Print it from praline.sh.",
        ),
        ""
    );
    assert_eq!(
        search(&engine, "praline"),
        [hit("Print it from praline.sh.")]
    );
    assert!(search(&engine, "nougat").is_empty());
}
