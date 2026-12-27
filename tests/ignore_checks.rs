//! Checks one item ignores (`ignore_checks`, on the person's words): a named
//! check's failure doesn't send the item back, every other check still
//! counts, and an item such a failure already sent back returns to its PR
//! watch. Against the fake GitHub, on the shipped `delivery.yaml`.

mod common;

use serde_json::{Value, json};

use common::client::Client;
use common::delivery::*;
use common::github::Github;
use common::gitlab;
use common::work::*;
use common::*;
use eom::edit::ItemEdit;
use eom::engine::{Engine, NewItem};

const QUOTE: &str = "ignore the lint check here, it's broken until the fix merges";

fn ignore(engine: &Engine, key: &str, names: &[&str]) -> Value {
    engine
        .edit_item(
            key,
            &ItemEdit {
                ignore_checks: Some(names.iter().map(|s| s.to_string()).collect()),
                ..ItemEdit::default()
            },
            QUOTE,
            "mcp",
        )
        .unwrap()
}

fn notes(v: &Value) -> String {
    v["notes"].to_string()
}

fn head(engine: &Engine, key: &str) -> String {
    engine.item(key).unwrap().pushed_commit.unwrap()
}

/// `lint` fails on the PR, and the item goes back to the implementer.
fn sent_back(engine: &Engine, gh: &Github, key: &str) {
    gh.check(&head(engine, key), "lint", "failure");
    run_now(engine, key, "watch");
    wait_for_step(engine, key, "implement");
    assert_eq!(last_entry(engine, key).0, "checks_failed");
}

fn news(engine: &Engine, key: &str) -> Vec<String> {
    events(engine, key)
        .into_iter()
        .filter(|(k, _)| k == "pr_news")
        .flat_map(|(_, d)| d["news"].as_array().cloned().unwrap_or_default())
        .map(|n| n.as_str().unwrap().to_string())
        .collect()
}

fn last_ci(engine: &Engine, key: &str) -> Value {
    events(engine, key)
        .into_iter()
        .rfind(|(k, _)| k == "pr_ci")
        .expect("a look at the PR's checks")
        .1
}

/// The question of the item's decision that is waiting.
fn question(engine: &Engine, key: &str) -> String {
    engine.detail(key).unwrap().decisions[0].question.clone()
}

#[test]
fn an_ignored_failure_doesnt_send_the_item_back_and_any_other_does() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);

    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["changed"], json!(["ignore_checks"]), "{v}");
    assert_eq!(v["ignore_checks"], json!(["lint"]), "{v}");
    assert!(notes(&v).contains("can still block the merge"), "{v}");
    assert_eq!(engine.item(&key).unwrap().ignore_checks, ["lint"]);

    let pushed = head(&engine, &key);
    gh.check(&pushed, "lint", "failure");
    run_now(&engine, &key, "watch");
    run_now(&engine, &key, "watch");
    assert_at(&engine, &key, "watch-pr");

    // The log says it failed and was ignored, once, and never that it passed.
    let ci = last_ci(&engine, &key);
    let lint = ci["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "lint")
        .unwrap()
        .clone();
    assert_eq!(lint["conclusion"], "failure", "{ci}");
    assert_eq!(lint["ignored"], true, "{ci}");
    assert_eq!((&ci["failing"], &ci["ignored"]), (&json!(0), &json!(1)));
    let said = news(&engine, &key);
    assert_eq!(
        said.iter()
            .filter(|n| n.contains("`lint` failed") && n.contains("ignores it"))
            .count(),
        1,
        "{said:?}"
    );

    // Another check's failure still sends it back, without the ignored one,
    // and the brief says which to leave alone.
    gh.check(&pushed, "test", "failure");
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "implement");
    let (_, payload) = last_entry(&engine, &key);
    let failed: Vec<&str> = payload["entry"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(failed, ["test"], "{payload}");
    let tok = lease(&engine, &driver, &key, "implement");
    let brief = engine.brief(&tok).unwrap();
    assert_eq!(brief["ignored_checks"]["names"], json!(["lint"]), "{brief}");
}

#[test]
fn ignoring_the_check_that_sent_it_back_returns_it_to_the_watch() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    sent_back(&engine, &gh, &key);

    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["step"], "watch-pr", "{v}");
    assert!(notes(&v).contains("back at watch-pr"), "{v}");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "checks_ignored");
    assert_eq!(payload["ignored"], json!(["lint"]), "{payload}");
    // The order it left behind isn't offered to a worker.
    let next = driver.next(&engine, &key);
    assert_ne!(next["kind"], "spawn_subagent", "{next}");
    run_now(&engine, &key, "watch");
    assert_at(&engine, &key, "watch-pr");

    // Once it counts again, the same failure is reported again.
    let v = ignore(&engine, &key, &[]);
    assert_eq!(v["ignore_checks"], json!([]), "{v}");
    wait_for_step(&engine, &key, "implement");
    assert_eq!(last_entry(&engine, &key).0, "checks_failed");
}

#[test]
fn ignoring_it_answers_the_question_a_worker_asked_about_it() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    sent_back(&engine, &gh, &key);
    let tok = lease(&engine, &driver, &key, "implement");

    // While the worker is on it, the item stays with it.
    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["step"], "implement", "{v}");
    assert!(notes(&v).contains("no_change"), "{v}");
    ignore(&engine, &key, &[]);

    engine
        .ask(&tok, "lint is broken on main too. What should I do?")
        .unwrap();
    wait_for_step(&engine, &key, "needs-attention");
    let open = decision(&engine, &key);
    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["step"], "watch-pr", "{v}");
    assert!(engine.detail(&key).unwrap().decisions.is_empty());
    assert!(engine.decide(&open, "retry", None, "cli").is_err());
    run_now(&engine, &key, "watch");
    assert_at(&engine, &key, "watch-pr");
}

#[test]
fn a_look_under_way_when_the_check_was_ignored_doesnt_send_it_back() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    gh.check(&head(&engine, &key), "lint", "failure");
    // The next look was queued with the list as it was; the item's own
    // changes behind its back, as it would while that look runs.
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET ignore_checks = '[\"lint\"]' WHERE key = ?1",
            [&key],
        )
        .unwrap();
    run_now(&engine, &key, "watch");
    run_now(&engine, &key, "watch");
    assert_at(&engine, &key, "watch-pr");
    assert_eq!(last_ci(&engine, &key)["ignored"], 1);
}

#[test]
fn an_item_stays_with_its_worker_while_another_failure_or_loose_work_is_left() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    gh.check(&head(&engine, &key), "test", "failure");
    sent_back(&engine, &gh, &key);

    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["step"], "implement", "`test` failed too: {v}");

    std::fs::write(repo.worktree(&key).join("hello.txt"), "half done\n").unwrap();
    let v = ignore(&engine, &key, &["lint", "test"]);
    assert_eq!(v["step"], "implement", "{v}");
    assert!(notes(&v).contains("isn't committed"), "{v}");
}

#[test]
fn the_checks_pass_without_waiting_for_an_ignored_one_and_the_question_says_so() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "Fix the lint check".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ignore_checks: vec![" lint ".into(), "slow".into(), "lint".into()],
            ..NewItem::default()
        })
        .unwrap();
    assert_eq!(key.ignore_checks, ["lint", "slow"]);
    assert!(key.notes.iter().any(|n| n.contains("`lint` and `slow`")));
    let key = key.key;
    plan_approved(&engine, &driver, &key);
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(&engine, &tok, "Write hello.txt");
    review(&engine, &driver, &key);
    wait_for_step(&engine, &key, "watch-pr");

    let pushed = head(&engine, &key);
    gh.check(&pushed, "lint", "failure");
    gh.check(&pushed, "slow", "success");
    gh.change(|st| {
        let slow = &mut st["checks"][&pushed][1];
        slow["status"] = json!("in_progress");
        slow["conclusion"] = Value::Null;
    });
    gh.check(&pushed, "test", "success");
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "choose-reviewers");
    let q = question(&engine, &key);
    assert!(q.contains("ignored on this item as you asked"), "{q}");
    assert!(q.contains("the check `lint`"), "only the failing one: {q}");
    assert!(!q.contains("slow"), "{q}");
}

#[test]
fn a_name_no_check_has_is_pointed_out() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);

    let v = ignore(&engine, &key, &["Lint"]);
    assert!(notes(&v).contains("no check named `Lint`"), "{v}");
    assert!(notes(&v).contains("`ci`"), "the names there are: {v}");
    run_now(&engine, &key, "watch");
    run_now(&engine, &key, "watch");
    let said = news(&engine, &key);
    assert_eq!(
        said.iter()
            .filter(|n| n.contains("no check named `Lint`"))
            .count(),
        1,
        "{said:?}"
    );

    // Names are exact, so `lint` still counts.
    sent_back(&engine, &gh, &key);

    // An ended item can't change.
    engine.cancel_item(&key, None, Some("drop it")).unwrap();
    let e = engine
        .edit_item(
            &key,
            &ItemEdit {
                ignore_checks: Some(vec!["lint".into()]),
                ..ItemEdit::default()
            },
            QUOTE,
            "mcp",
        )
        .unwrap_err();
    assert!(e.to_string().contains("already ended"), "{e}");
}

#[test]
fn a_gitlab_job_is_ignored_by_its_name() {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.forge = Some(gitlab::forge());
    });
    let gl = gitlab::Gitlab::attach(&repo);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    plan_approved(&engine, &driver, &key);
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(&engine, &tok, "Write hello.txt");
    review(&engine, &driver, &key);
    wait_for_step(&engine, &key, "watch-pr");

    let pushed = head(&engine, &key);
    gl.status(&pushed, "lint", "failed", false, "lint is broken");
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "implement");
    let v = ignore(&engine, &key, &["lint"]);
    assert_eq!(v["step"], "watch-pr", "{v}");
    gl.status(&pushed, "test", "success", false, "ok");
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "choose-reviewers");
}

#[test]
fn over_mcp_when_filing_and_later() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call(
        "item_create",
        json!({ "title": "Fix lint", "ignore_checks": ["lint"] }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["ignore_checks"], json!(["lint"]), "{v}");
    let key = v["key"].as_str().unwrap().to_string();
    let (v, err) = c.call(
        "item_update",
        json!({ "item": key, "quote": "", "ignore_checks": ["lint", "e2e"] }),
    );
    assert!(err, "needs the person's words: {v}");
    let (v, err) = c.call(
        "item_update",
        json!({ "item": key, "quote": "ignore e2e too", "ignore_checks": ["lint", "e2e"] }),
    );
    assert!(!err, "{v}");
    assert_eq!(engine.item(&key).unwrap().ignore_checks, ["lint", "e2e"]);
    let (v, err) = c.call("item_detail", json!({ "key": key }));
    assert!(!err, "{v}");
    assert_eq!(v["ignore_checks"], json!(["lint", "e2e"]), "{v}");
}
