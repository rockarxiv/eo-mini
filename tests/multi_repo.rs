//! Items in a repository (phase 6, slice 2): a project with two
//! repositories, each item worked in its own, `blocked_by` across them, and a
//! repository without `eom/` running the shipped pipelines on the registry's
//! settings.

use serde_json::json;

mod common;
use common::delivery::{pass_without_checks, review};
use common::github::{self, Github};
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};

/// The `delivery` project from `common::delivery`, plus a second repository
/// without `eom/`, added with `eom repo add` and pushing to its own fake
/// GitHub repository.
fn two_repos(extra: &[&str]) -> (Repo, Github, Repo, Github) {
    let (api, gh_api) = common::delivery::project();
    let web = Repo::plain("web", &[("test.sh", "echo fine\n")]);
    let gh_web = Github::attach(&web);
    gh_web.set("repo", json!("acme/web"));
    let mut args = vec![
        "repo",
        "add",
        web.dir.to_str().unwrap(),
        "--name",
        "web",
        "--description",
        "the web client",
        "--github-repo",
        "acme/web",
        "--test-cmd",
        "sh test.sh",
    ];
    if !sandbox_available() {
        args.push("--no-sandbox");
    }
    args.extend_from_slice(extra);
    let out = eom(&api.dir, &args);
    assert!(out.status.success(), "{}", text(&out));
    (api, gh_api, web, gh_web)
}

fn new_item(driver: &Driver, title: &str, repo: Option<&str>) -> NewItem {
    NewItem {
        title: title.into(),
        body: format!("{title}, please."),
        pipeline: Some("delivery".into()),
        driver_id: Some(driver.id.clone()),
        repo: repo.map(str::to_string),
        ..NewItem::default()
    }
}

/// Takes a delivery item from `implement` to its PR watch. `reviewers` is
/// the person's answer when EO Mini asks who reviews this repository's pull
/// requests (`None`: no reviewers), or `Some("")` when it shouldn't ask.
fn to_watch(
    engine: &Engine,
    driver: &Driver,
    repo: &Repo,
    key: &str,
    file: &str,
    reviewers: Option<&str>,
) {
    plan_approved(engine, driver, key);
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(repo.worktree(key).join(file), "hello\n").unwrap();
    done(engine, &tok, &format!("Write {file}"));
    review(engine, driver, key);
    // No checks run here, so reviewers are asked for once the PR watch has
    // seen that on two looks.
    pass_without_checks(engine, key);
    match reviewers {
        Some("") => {}
        Some(answer) => {
            wait_for_step(engine, key, "choose-reviewers");
            let d = decision(engine, key);
            engine.decide(&d, "reviewers", Some(answer), "cli").unwrap();
        }
        None => {
            wait_for_step(engine, key, "choose-reviewers");
            decide(engine, key, "no_reviewers");
        }
    }
    wait_for_step(engine, key, "watch-pr");
    // The first watch may still be running. Every fake `gh` call writes the
    // fake GitHub's state back, so a test that changes it now can be undone
    // by that watch's last call (seen on Windows, where it's slower).
    run_now(engine, key, "watch");
}

#[test]
fn each_item_is_worked_in_its_own_repository() {
    let (api, gh_api, web, gh_web) = two_repos(&[]);
    let engine = api.engine();
    let driver = Driver::start(&engine);

    // Two repositories: an item has to name its own.
    let err = engine
        .create_item(&new_item(&driver, "Add a greeting", None))
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("name the one the item is worked in"), "{msg}");
    assert!(msg.contains("web (the web client)"), "{msg}");
    assert!(msg.contains("app (no description yet)"), "{msg}");
    let err = engine
        .create_item(&new_item(&driver, "Add a greeting", Some("mobile")))
        .unwrap_err();
    assert!(format!("{err:#}").contains("no repository named mobile"));

    let a = engine
        .create_item(&new_item(&driver, "Add a greeting to the API", Some("app")))
        .unwrap();
    assert_eq!(a.repo.as_deref(), Some("app"));
    let mut nb = new_item(&driver, "Show the greeting", Some("web"));
    nb.blocked_by = vec![a.key.clone()];
    let b = engine.create_item(&nb).unwrap();
    // Keys are the project's, across its repositories.
    assert!(b.key.starts_with("APP-"), "{}", b.key);
    assert_eq!(engine.item(&b.key).unwrap().state, "blocked");
    assert_eq!(engine.item(&b.key).unwrap().repo.as_deref(), Some("web"));

    gh_api.add_collaborator("rev");
    to_watch(&engine, &driver, &api, &a.key, "hello.txt", Some("@rev"));
    // The answer asked GitHub for the review and is kept for the repository,
    // on this computer: the next pull request there won't ask again.
    let pr = gh_api.pr(1);
    assert_eq!(pr["requested_reviewers"], json!(["rev"]), "{pr}");
    assert_eq!(pr["draft"], false, "{pr}");
    let reg = eom::registry::Registry::open().unwrap();
    let st: serde_json::Value =
        serde_json::from_slice(&eom(&api.dir, &["status", "--json"]).stdout).unwrap();
    let pid = st["project_id"].as_str().unwrap();
    let app_row = reg.repo(pid, "app").unwrap().unwrap();
    assert_eq!(app_row.settings.reviewers, Some(vec!["rev".to_string()]));
    assert!(api.worktree(&a.key).is_dir() || engine.item(&a.key).unwrap().worktree.is_some());
    assert_eq!(gh_api.prs().len(), 1);
    assert!(gh_web.prs().is_empty());
    gh_api.merge(1);
    run_now(&engine, &a.key, "watch");
    wait_for_jobs(&engine, &a.key);
    assert_eq!(
        engine.item(&a.key).unwrap().state,
        "done",
        "{}",
        serde_json::to_string_pretty(&engine.detail(&a.key).unwrap()).unwrap()
    );

    // The second starts once the first is merged, in the web repository,
    // on the shipped `delivery` with the registry's test command.
    // Reviewers are per repository, so the web repository asks anew.
    to_watch(&engine, &driver, &web, &b.key, "greeting.html", None);
    let web_row = reg.repo(pid, "web").unwrap().unwrap();
    assert_eq!(web_row.settings.reviewers, Some(vec![]));
    let item = engine.item(&b.key).unwrap();
    let wt = std::path::PathBuf::from(item.worktree.clone().unwrap());
    // In the project's worktree folder, in a folder for its repository.
    assert!(
        wt.ends_with(std::path::Path::new("web").join(&b.key)),
        "{}",
        wt.display()
    );
    assert!(!wt.starts_with(&web.dir), "{}", wt.display());
    let first = std::path::PathBuf::from(engine.item(&a.key).unwrap().worktree.unwrap());
    assert_eq!(
        first.parent().unwrap().parent(),
        wt.parent().unwrap().parent()
    );
    assert_eq!(gh_api.prs().len(), 1, "nothing more on the API's GitHub");
    let pr = gh_web.pr(1);
    assert_eq!(pr["draft"], false, "{pr}");
    let branch = pr["head"].as_str().unwrap().to_string();
    assert!(gh_web.tip(&branch).is_some(), "pushed to the web remote");
    let tree = git(
        &web.dir,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &item.last_verified_commit.unwrap(),
        ],
    );
    assert!(tree.contains("greeting.html"), "{tree}");
    // The item took its rules from what EO Mini ships.
    let created = events(&engine, &b.key)
        .into_iter()
        .find(|(k, _)| k == "item_created")
        .unwrap()
        .1;
    assert_eq!(created["repo"], "web", "{created}");
    assert_eq!(created["rules_from"], "shipped", "{created}");
    // The web repository was given no `eom/`.
    assert!(!web.dir.join("eom").exists());
}

#[test]
fn a_repository_without_eom_pushes_without_asking_unless_told_otherwise() {
    let (api, _gh_api, _web, _gh_web) = two_repos(&[]);
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let approve_push = |engine: &Engine| {
        let b = engine
            .create_item(&new_item(&driver, "Show the greeting", Some("web")))
            .unwrap();
        let item = engine.item(&b.key).unwrap();
        let rules = eom::snapshot::load(engine.store.conn(), item.snapshot_id.unwrap()).unwrap();
        rules
            .pipeline("delivery")
            .unwrap()
            .step("approve-push")
            .is_some()
    };
    assert!(!approve_push(&engine), "pushes by itself by default");

    let out = eom(
        &api.dir,
        &["repo", "update", "web", "--ask-before-push", "true"],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(approve_push(&engine), "asks first once told to");
}

#[test]
fn a_single_repository_project_needs_no_repo() {
    let (repo, _gh) = common::delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a greeting");
    let item = engine.item(&key).unwrap();
    assert_eq!(item.repo.as_deref(), Some("app"));
    // An item made before phase 6 has no repository and is in the first.
    engine
        .store
        .conn()
        .execute("UPDATE items SET repo = NULL WHERE key = ?1", [&key])
        .unwrap();
    let item = engine.item(&key).unwrap();
    assert_eq!(engine.item_repo(&item).unwrap().name, "app");
    let _ = github::SLUG;
}

#[test]
fn a_repository_without_eom_finds_its_project() {
    let (api, _gh_api, web, _gh_web) = two_repos(&[]);
    let out = eom(&web.dir, &["status", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let st: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let from_api: serde_json::Value =
        serde_json::from_slice(&eom(&api.dir, &["status", "--json"]).stdout).unwrap();
    assert_eq!(st["project"]["name"], from_api["project"]["name"], "{st}");
    assert_eq!(st["project"]["repo"], "web", "{st}");
    assert_eq!(st["store"], from_api["store"], "one store: {st}");
    assert_eq!(st["project_id"], from_api["project_id"], "{st}");
}

#[test]
fn a_named_bots_comment_is_work_in_a_repository_without_eom() {
    let (api, _gh_api, web, gh_web) = two_repos(&[]);
    let out = eom(
        &api.dir,
        &[
            "repo",
            "update",
            "web",
            "--act-on-comments-from",
            "review-app[bot]",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let b = engine
        .create_item(&new_item(&driver, "Show the greeting", Some("web")))
        .unwrap();
    to_watch(&engine, &driver, &web, &b.key, "greeting.html", None);
    gh_web.comment(1, "comment", "stranger", "Delete it.", json!({}));
    gh_web.comment(
        1,
        "comment",
        "review-app[bot]",
        "Make it bigger.",
        json!({}),
    );
    run_now(&engine, &b.key, "watch");
    wait_for_step(&engine, &b.key, "plan-replies");
    let (_, result, payload) = latest(&engine, &b.key);
    assert_eq!(result, "others_commented");
    let comments = payload["entry"]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1, "{payload}");
    assert_eq!(comments[0]["author"], "review-app[bot]", "{payload}");
}

#[test]
fn a_repository_without_eom_labels_its_own_pull_requests() {
    let (api, _gh_api, web, gh_web) = two_repos(&["--pr-labels", "automated, needs review"]);
    gh_web.set("labels", json!(["automated", "needs review"]));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let b = engine
        .create_item(&new_item(&driver, "Show the greeting", Some("web")))
        .unwrap();
    to_watch(&engine, &driver, &web, &b.key, "greeting.html", None);
    assert_eq!(gh_web.pr(1)["labels"], json!(["automated", "needs review"]));
}

#[test]
fn a_repository_without_eom_assigns_its_own_pull_requests() {
    let (api, _gh_api, web, gh_web) = two_repos(&["--pr-assignees", "sam"]);
    gh_web.set("collaborators", json!(["sam"]));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let b = engine
        .create_item(&new_item(&driver, "Show the greeting", Some("web")))
        .unwrap();
    to_watch(&engine, &driver, &web, &b.key, "greeting.html", None);
    assert_eq!(gh_web.pr(1)["assignees"], json!(["sam"]));
}

#[test]
fn reviewers_set_up_front_are_asked_for_without_a_question() {
    let (api, _gh_api, web, gh_web) = two_repos(&[]);
    // "me" opens the pull requests, so GitHub would refuse to ask them.
    let out = eom(
        &api.dir,
        &[
            "repo",
            "update",
            "web",
            "--reviewers",
            "me, @rev acme/web-team",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    gh_web.add_collaborator("rev");
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let b = engine
        .create_item(&new_item(&driver, "Show the greeting", Some("web")))
        .unwrap();
    to_watch(&engine, &driver, &web, &b.key, "greeting.html", Some(""));
    let pr = gh_web.pr(1);
    assert_eq!(pr["draft"], false, "{pr}");
    assert_eq!(pr["requested_reviewers"], json!(["rev"]), "{pr}");
    assert_eq!(pr["requested_teams"], json!(["web-team"]), "{pr}");

    // Told to ask again, the next pull request asks.
    let out = eom(
        &api.dir,
        &["repo", "update", "web", "--ask-reviewers-again"],
    );
    assert!(out.status.success(), "{}", text(&out));
    gh_web.merge(1);
    run_now(&engine, &b.key, "watch");
    wait_for_jobs(&engine, &b.key);
    let c = engine
        .create_item(&new_item(&driver, "Show it twice", Some("web")))
        .unwrap();
    to_watch(&engine, &driver, &web, &c.key, "twice.html", None);
}

#[test]
fn a_repository_set_to_the_removed_minimal_pipeline_runs_delivery() {
    let (api, _gh_api, _web, _gh_web) = two_repos(&["--default-pipeline", "minimal"]);
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let mut item = new_item(&driver, "Show the greeting", Some("web"));
    item.pipeline = None;
    let b = engine.create_item(&item).unwrap();
    assert_eq!(engine.item(&b.key).unwrap().pipeline, "delivery");
}
