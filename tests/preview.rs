//! `item_preview` (review finding 8): what `item_create` would start from,
//! resolved by the same code, so the preview and the create agree on the
//! base commit, the rules and every problem, and nothing is made.

mod common;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

fn preview(c: &mut Client, args: Value) -> Value {
    let (v, err) = c.call("item_preview", args);
    assert!(!err, "{v}");
    v
}

fn create_error(c: &mut Client, args: Value) -> String {
    let (v, err) = c.call("item_create", args);
    assert!(err, "{v}");
    v["error"].as_str().unwrap().to_string()
}

fn item_count(repo: &Repo) -> i64 {
    repo.engine()
        .store
        .conn()
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn the_preview_matches_what_item_create_starts_from() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let v = preview(&mut c, json!({ "pipeline": "hold" }));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["item_create_accepts"], true, "{v}");
    assert_eq!(v["pipeline"], "hold");
    assert_eq!(v["base_branch"], "main");
    assert_eq!(v["rules_from"], "commit");
    let head = git(&repo.dir, &["rev-parse", "main"]);
    assert_eq!(v["base_commit"], head.trim(), "{v}");
    assert!(v["steps"].as_array().unwrap().len() > 1, "{v}");
    assert_eq!(v["push"]["pushes"], false, "{v}");
    assert_eq!(item_count(&repo), 0, "a preview makes nothing");

    let (created, err) = c.call("item_create", json!({ "title": "x", "pipeline": "hold" }));
    assert!(!err, "{created}");
    assert_eq!(created["base_commit"], v["base_commit"]);
    assert_eq!(created["pipeline"], v["pipeline"]);
    assert_eq!(created["rules_from"], v["rules_from"]);
}

#[test]
fn the_preview_reports_the_problems_item_create_refuses_with() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);

    // No such pipeline.
    let v = preview(&mut c, json!({ "pipeline": "nope" }));
    assert_eq!(v["ok"], false, "{v}");
    let problem = v["problems"][0].as_str().unwrap();
    assert!(problem.contains("there's no pipeline `nope`"), "{v}");
    let e = create_error(&mut c, json!({ "title": "x", "pipeline": "nope" }));
    assert!(e.contains("there's no pipeline `nope`"), "{e}");

    // In the working tree but not committed on the base branch: items take
    // their rules from the commit, so both say so.
    std::fs::write(
        repo.dir.join("eom/pipelines/draft.yaml"),
        std::fs::read_to_string(repo.dir.join("eom/pipelines/hold.yaml")).unwrap(),
    )
    .unwrap();
    let v = preview(&mut c, json!({ "pipeline": "draft" }));
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        v["problems"][0]
            .as_str()
            .unwrap()
            .contains("isn't committed on main"),
        "{v}"
    );
    let e = create_error(&mut c, json!({ "title": "x", "pipeline": "draft" }));
    assert!(e.contains("isn't committed on main"), "{e}");

    // Committed with a step that routes nowhere: invalid, so both refuse.
    std::fs::write(
        repo.dir.join("eom/pipelines/draft.yaml"),
        "name: Broken\nsteps:\n  - id: look\n    kind: person\n    results: [keep]\n    routes: { keep: nowhere }\n",
    )
    .unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "broken"]);
    let v = preview(&mut c, json!({ "pipeline": "draft" }));
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["item_create_accepts"], false, "{v}");
    assert!(
        v["problems"][0].as_str().unwrap().contains("has problems"),
        "{v}"
    );
    let e = create_error(&mut c, json!({ "title": "x", "pipeline": "draft" }));
    assert!(e.contains("has problems"), "{e}");

    // No base branch.
    git(&repo.dir, &["checkout", "-q", "-b", "other"]);
    git(&repo.dir, &["branch", "-q", "-D", "main"]);
    let v = preview(&mut c, json!({ "pipeline": "hold" }));
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        v["problems"][0]
            .as_str()
            .unwrap()
            .contains("base branch main doesn't exist"),
        "{v}"
    );
    assert_eq!(item_count(&repo), 0);
}

#[test]
fn a_pipeline_that_pushes_without_a_remote_is_flagged_but_accepted() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let v = preview(&mut c, json!({ "pipeline": "delivery" }));
    assert_eq!(v["push"]["pushes"], true, "{v}");
    assert_eq!(v["push"]["origin"], false, "{v}");
    assert_eq!(v["push"]["can_push"], false, "{v}");
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["item_create_accepts"], true, "{v}");
    assert!(
        v["problems"][0].as_str().unwrap().contains("no `origin`"),
        "{v}"
    );

    git(
        &repo.dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/app.git",
        ],
    );
    let v = preview(&mut c, json!({ "pipeline": "delivery" }));
    assert_eq!(v["push"]["can_push"], true, "{v}");
    assert_eq!(v["push"]["github_repo"], "example/app", "{v}");
}
