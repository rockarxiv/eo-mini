//! A project with the shipped `delivery.yaml` against the fake GitHub, and
//! an item taken to its PR watch (slices 2.5 and 2.6).

use serde_json::json;

use super::Repo;
use super::github::{self, Github};
use super::work::*;
use eom::engine::{Engine, NewItem};

pub fn project() -> (Repo, Github) {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.github_repo = Some(github::SLUG.into());
    });
    let gh = Github::attach(&repo);
    (repo, gh)
}

pub fn review(engine: &Engine, driver: &Driver, key: &str) {
    wait_for_step(engine, key, "review");
    let tok = lease(engine, driver, key, "review");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Fine." }))
        .unwrap();
}

/// The PR's checks pass on its head: the watch reports `checks_passed`
/// once, and the item goes on to ask for its reviewers.
/// Lets the item's PR watch see that the repository runs no checks: that
/// takes two looks at the same head, so it forces the watch twice.
pub fn pass_without_checks(engine: &Engine, key: &str) {
    wait_for_step(engine, key, "watch-pr");
    run_now(engine, key, "watch");
    run_now(engine, key, "watch");
}

pub fn pass_checks(engine: &Engine, gh: &Github, key: &str) {
    wait_for_step(engine, key, "watch-pr");
    let head = engine.item(key).unwrap().pushed_commit.unwrap();
    gh.check(&head, "ci", "success");
    run_now(engine, key, "watch");
}

/// A new delivery item, through its regular PR, its checks passing and the
/// one-time reviewers question (answered "none"), watching.
pub fn watching(engine: &Engine, driver: &Driver, repo: &Repo, gh: &Github) -> String {
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            body: "Add a greeting, please.".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(engine, &key, "implement");
    let tok = lease(engine, driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(engine, &tok, "Write hello.txt");
    review(engine, driver, &key);
    // The PR's checks pass, and the repository's reviewers were never set,
    // so the person is asked once.
    pass_checks(engine, gh, &key);
    wait_for_step(engine, &key, "choose-reviewers");
    decide(engine, &key, "no_reviewers");
    // request-reviewers again (now "none"), reply-pr with nothing pending, the watch.
    wait_for_step(engine, &key, "watch-pr");
    assert_eq!(gh.pr(1)["draft"], false);
    run_now(engine, &key, "watch");
    assert_at(engine, &key, "watch-pr");
    key
}
