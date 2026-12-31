//! Reviewers named for one item (`reviewers` on `item_create` and
//! `item_update`, on the person's words): they are asked in place of the
//! repository's, the repository's list stays as it was, `none` asks nobody,
//! and a change is heeded at the question who reviews, after a request that
//! failed, and after others were asked. Against the fake GitHub, on the
//! shipped `delivery.yaml`.

mod common;

use serde_json::{Value, json};

use common::client::Client;
use common::delivery::*;
use common::github::Github;
use common::work::*;
use common::*;
use eom::edit::ItemEdit;
use eom::engine::{Created, Engine, NewItem};

fn list(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// Sets the repository's own reviewers, or forgets them.
fn repo_reviewers(repo: &Repo, args: &[&str]) {
    let mut all = vec!["repo", "update", "app"];
    all.extend_from_slice(args);
    let out = eom(&repo.dir, &all);
    assert!(out.status.success(), "{}", text(&out));
}

/// The repository's reviewers as `eom repo` keeps them.
fn kept(repo: &Repo) -> Option<Vec<String>> {
    let st: Value = serde_json::from_slice(&eom(&repo.dir, &["status", "--json"]).stdout).unwrap();
    eom::registry::Registry::open()
        .unwrap()
        .repo(st["project_id"].as_str().unwrap(), "app")
        .unwrap()
        .unwrap()
        .settings
        .reviewers
}

/// Files a delivery item with these reviewers and takes it to its PR watch,
/// its checks not in yet.
fn at_the_watch(
    engine: &Engine,
    driver: &Driver,
    repo: &Repo,
    file: &str,
    reviewers: &[&str],
) -> Created {
    let made = engine
        .create_item(&NewItem {
            title: format!("Add {file}"),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            reviewers: list(reviewers),
            ..NewItem::default()
        })
        .unwrap();
    let key = made.key.clone();
    plan_approved(engine, driver, &key);
    let tok = lease(engine, driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join(file), "hello\n").unwrap();
    done(engine, &tok, &format!("Write {file}"));
    review(engine, driver, &key);
    wait_for_step(engine, &key, "watch-pr");
    made
}

fn name(engine: &Engine, key: &str, reviewers: &[&str]) -> Value {
    engine
        .edit_item(
            key,
            &ItemEdit {
                reviewers: Some(list(reviewers)),
                ..ItemEdit::default()
            },
            "those people for this one",
            "mcp",
        )
        .unwrap()
}

/// What each request for reviewers on the item's PR did, oldest first.
fn requests(engine: &Engine, key: &str) -> Vec<(String, Value)> {
    events(engine, key)
        .into_iter()
        .filter(|(k, d)| {
            k == "job_finished"
                && matches!(d["result"].as_str(), Some("requested" | "none" | "ask"))
        })
        .map(|(_, d)| {
            (
                d["result"].as_str().unwrap().to_string(),
                d["entry"].clone(),
            )
        })
        .collect()
}

/// Looks at the PR now, and lets what it sets in motion end.
fn look(engine: &Engine, key: &str) {
    run_now(engine, key, "watch");
    wait_for_jobs(engine, key);
    wait_for_step(engine, key, "watch-pr");
}

fn asked(gh: &Github, pr: i64) -> Value {
    gh.pr(pr)["requested_reviewers"].clone()
}

#[test]
fn an_items_reviewers_replace_the_repositorys_for_that_item_only() {
    let (repo, gh) = project();
    for who in ["rev", "ana"] {
        gh.add_collaborator(who);
    }
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    repo_reviewers(&repo, &["--reviewers", "rev"]);

    // "me" opens the pull request, so GitHub would refuse to ask them.
    let made = at_the_watch(
        &engine,
        &driver,
        &repo,
        "one.txt",
        &["me", "@ana, acme/docs"],
    );
    assert_eq!(made.reviewers, Some(list(&["me", "ana", "acme/docs"])));
    let notes = made.notes.join("\n");
    assert!(
        notes.contains("in place of the repository's reviewers"),
        "{notes}"
    );
    assert!(notes.contains("once its checks have passed"), "{notes}");
    run_now(&engine, &made.key, "watch");
    assert!(
        requests(&engine, &made.key).is_empty(),
        "not before CI is in"
    );
    pass_checks(&engine, &gh, &made.key);
    wait_for_step(&engine, &made.key, "watch-pr");
    assert_eq!(asked(&gh, 1), json!(["ana"]));
    assert_eq!(gh.pr(1)["requested_teams"], json!(["docs"]));
    let all = requests(&engine, &made.key);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].1["skipped"], json!(["me"]));
    assert_eq!(all[0].1["for_item"], true);

    // The repository keeps its own, and the next item goes to them.
    assert_eq!(kept(&repo), Some(list(&["rev"])));
    let other = at_the_watch(&engine, &driver, &repo, "two.txt", &[]);
    assert_eq!(other.reviewers, None);
    assert!(
        !other.notes.join("\n").contains("review"),
        "{:?}",
        other.notes
    );
    pass_checks(&engine, &gh, &other.key);
    wait_for_step(&engine, &other.key, "watch-pr");
    assert_eq!(asked(&gh, 2), json!(["rev"]));
}

#[test]
fn nobody_for_one_item_asks_no_question_and_isnt_kept_for_the_repository() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let made = at_the_watch(&engine, &driver, &repo, "one.txt", &["none"]);
    assert_eq!(made.reviewers, Some(vec![]));
    assert!(
        made.notes.join("\n").contains("Nobody is asked"),
        "{:?}",
        made.notes
    );
    pass_checks(&engine, &gh, &made.key);
    wait_for_step(&engine, &made.key, "watch-pr");
    let all = requests(&engine, &made.key);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].0, "none");
    assert_eq!(kept(&repo), None, "the next item still asks the person");
}

#[test]
fn naming_them_at_the_question_answers_it_and_a_refused_name_is_mended() {
    let (repo, gh) = project();
    gh.add_collaborator("ana");
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = at_the_watch(&engine, &driver, &repo, "one.txt", &[]).key;
    pass_checks(&engine, &gh, &key);
    wait_for_step(&engine, &key, "choose-reviewers");
    let question = decision(&engine, &key);

    // A name GitHub refuses stops the item, saying how to mend it.
    let v = name(&engine, &key, &["anna"]);
    assert_eq!(v["changed"], json!(["reviewers"]), "{v}");
    assert_eq!(v["reviewers"], json!(["anna"]), "{v}");
    assert!(v["notes"].to_string().contains("needs no answer"), "{v}");
    let gone = engine.decide(&question, "no_reviewers", None, "cli");
    assert!(gone.is_err(), "the question is settled");
    wait_for_step(&engine, &key, "needs-attention");
    let (_, why) = last_entry(&engine, &key);
    assert!(
        why["comment"].as_str().unwrap().contains("item_update"),
        "{why}"
    );

    // The right one is asked at once.
    name(&engine, &key, &["ana"]);
    wait_for_step(&engine, &key, "watch-pr");
    assert_eq!(asked(&gh, 1), json!(["ana"]));
    assert_eq!(kept(&repo), None);
}

#[test]
fn a_change_after_they_were_asked_asks_only_the_new_ones_once_checks_pass() {
    let (repo, gh) = project();
    for who in ["rev", "ana", "bob"] {
        gh.add_collaborator(who);
    }
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    repo_reviewers(&repo, &["--reviewers", "rev"]);
    let key = at_the_watch(&engine, &driver, &repo, "one.txt", &["ana"]).key;
    pass_checks(&engine, &gh, &key);
    look(&engine, &key);
    assert_eq!(requests(&engine, &key).len(), 1);

    // Named and taken back while EO Mini is looking at the PR: nobody is
    // asked, and naming them again later still counts.
    name(&engine, &key, &["ana", "bob"]);
    name(&engine, &key, &["ana"]);
    look(&engine, &key);
    look(&engine, &key);
    assert_eq!(requests(&engine, &key).len(), 1);

    // A check that hasn't finished holds the new one back.
    let head = engine.item(&key).unwrap().pushed_commit.unwrap();
    gh.status(&head, "slow", "pending");
    let v = name(&engine, &key, &["Ana", "bob"]);
    assert!(
        v["notes"].to_string().contains("so `bob` will be asked"),
        "{v}"
    );
    look(&engine, &key);
    assert_eq!(requests(&engine, &key).len(), 1);
    gh.status(&head, "slow", "success");
    look(&engine, &key);
    let all = requests(&engine, &key);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(
        all[1].1["reviewers"],
        json!(["bob"]),
        "ana isn't asked again"
    );
    assert_eq!(asked(&gh, 1), json!(["ana", "bob"]));

    // Taking one off asks nobody, and says what stays.
    let v = name(&engine, &key, &["bob"]);
    let notes = v["notes"].to_string();
    assert!(notes.contains("doesn't take that back: `ana`"), "{v}");
    look(&engine, &key);
    assert_eq!(requests(&engine, &key).len(), 2);

    // Back to the repository's: they haven't been asked here yet.
    let v = name(&engine, &key, &[]);
    assert_eq!(v["reviewers"], "the repository's", "{v}");
    assert_eq!(engine.item(&key).unwrap().reviewers, None);
    look(&engine, &key);
    let all = requests(&engine, &key);
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[2].1["reviewers"], json!(["rev"]));

    // The repository's own list changing never reaches this PR.
    repo_reviewers(&repo, &["--reviewers", "ana, bob, eve"]);
    look(&engine, &key);
    look(&engine, &key);
    assert_eq!(requests(&engine, &key).len(), 3);
    assert_at(&engine, &key, "watch-pr");
}

#[test]
fn a_pipeline_that_asks_nobody_says_so() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let made = engine
        .create_item(&NewItem {
            title: "No pull request".into(),
            pipeline: Some("minimal".into()),
            reviewers: list(&["ana"]),
            ..NewItem::default()
        })
        .unwrap();
    let notes = made.notes.join("\n");
    assert!(notes.contains("no step that asks for reviewers"), "{notes}");
}

#[test]
fn over_mcp_when_filing_and_later() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call(
        "item_create",
        json!({ "title": "Greet", "reviewers": ["none", "ana"] }),
    );
    assert!(err && v.to_string().contains("both"), "{v}");
    let (v, err) = c.call(
        "item_create",
        json!({ "title": "Greet", "reviewers": ["@ana"] }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["reviewers"], json!(["ana"]), "{v}");
    let key = v["key"].as_str().unwrap().to_string();
    let (v, err) = c.call(
        "item_update",
        json!({ "item": key, "quote": "", "reviewers": ["none"] }),
    );
    assert!(err, "needs the person's words: {v}");
    let (v, err) = c.call(
        "item_update",
        json!({ "item": key, "quote": "nobody needs to review this one", "reviewers": ["none"] }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["reviewers"], "nobody", "{v}");
    assert_eq!(engine.item(&key).unwrap().reviewers, Some(vec![]));
    let (v, err) = c.call("item_detail", json!({ "key": key }));
    assert!(!err, "{v}");
    assert_eq!(v["reviewers"], json!([]), "{v}");
    let edit = events(&engine, &key)
        .into_iter()
        .rfind(|(k, _)| k == "item_edited")
        .unwrap()
        .1;
    assert_eq!(
        edit["changes"]["reviewers"],
        json!({ "from": ["ana"], "to": "nobody" }),
        "{edit}"
    );
    assert_eq!(edit["quote"], "nobody needs to review this one");
}
