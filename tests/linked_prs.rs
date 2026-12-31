//! A pull request opens with links to those its item waited for in other
//! repositories (`src/linked_prs.rs`): open or merged, by the forge's own
//! word, never naming a repository fewer people can read, and never twice.

use serde_json::{Value, json};

mod common;
use common::delivery::review;
use common::github::{self, Github};
use common::gitlab::{self, Gitlab};
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};

const API_PR: &str = "https://github.com/acme/app/pull/1";

/// Adds a second repository, `web`, to `api`'s project, pushing to its own
/// fake GitHub repository.
fn add_web(api: &Repo) -> (Repo, Github) {
    let web = Repo::plain("web", &[("test.sh", "echo fine\n")]);
    let gh = Github::attach(&web);
    gh.set("repo", json!("acme/web"));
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
    let out = eom(&api.dir, &args);
    assert!(out.status.success(), "{}", text(&out));
    (web, gh)
}

fn two_repos() -> (Repo, Github, Repo, Github) {
    let (api, gh_api) = common::delivery::project();
    let (web, gh_web) = add_web(&api);
    gh_web.can_read(&gh_api);
    (api, gh_api, web, gh_web)
}

/// Files an item in `repo` that waits until each of `after` watches its PR.
fn file(engine: &Engine, driver: &Driver, title: &str, repo: &str, after: &[&str]) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            body: format!("{title}, please."),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            repo: Some(repo.into()),
            blocked_by: after.iter().map(|k| k.to_string()).collect(),
            blocker_steps: after
                .iter()
                .map(|k| (k.to_string(), "watch-pr".to_string()))
                .collect(),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// Takes an item up to its approval; `publish` runs next.
fn approve(engine: &Engine, driver: &Driver, repo: &Repo, key: &str) {
    plan_approved(engine, driver, key);
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(repo.worktree(key).join(format!("{key}.txt")), "hello\n").unwrap();
    done(engine, &tok, &format!("Write {key}.txt"));
    review(engine, driver, key);
}

/// Takes an item to its open PR, being watched.
fn publish(engine: &Engine, driver: &Driver, repo: &Repo, key: &str) {
    approve(engine, driver, repo, key);
    wait_for_step(engine, key, "watch-pr");
    run_now(engine, key, "watch");
}

fn opened(engine: &Engine, key: &str) -> Value {
    events(engine, key)
        .into_iter()
        .find(|(k, _)| k == "pr_opened")
        .unwrap()
        .1
}

fn body(gh: &Github, n: i64) -> String {
    gh.pr(n)["body"].as_str().unwrap().to_string()
}

/// Why the one item left off isn't linked, by the item's history.
fn why(engine: &Engine, key: &str) -> String {
    let event = opened(engine, key);
    assert!(event["linked_prs"].is_null(), "{event}");
    let off = event["linked_prs_left_off"].as_array().unwrap();
    assert_eq!(off.len(), 1, "{event}");
    off[0]["why"].as_str().unwrap().to_string()
}

#[test]
fn a_pr_opens_with_a_link_to_the_open_one_it_waited_for() {
    let (api, gh_api, web, gh_web) = two_repos();
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    // It waited for nothing, and says nothing.
    assert!(body(&gh_api, 1).starts_with("## What changed"));
    assert!(opened(&engine, &a)["linked_prs"].is_null());

    publish(&engine, &driver, &web, &b);
    let first = body(&gh_web, 1);
    assert!(
        first.starts_with(&format!(
            "This change builds on work in another repository:\n\n- {API_PR} (not merged yet when this one opened)\n\n## What changed"
        )),
        "{first}"
    );
    assert_eq!(
        opened(&engine, &b)["linked_prs"],
        json!([{ "item": a, "url": API_PR, "merged": false }])
    );
    // Merging the other one later changes nothing here.
    gh_api.merge(1);
    run_now(&engine, &a, "watch");
    run_now(&engine, &b, "watch");
    assert_eq!(body(&gh_web, 1), first);
}

#[test]
fn a_merged_pr_is_linked_as_merged_even_before_eom_noticed() {
    let (api, gh_api, web, gh_web) = two_repos();
    gh_web.set("private", json!(false));
    gh_api.set("private", json!(false));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    gh_api.merge(1);
    publish(&engine, &driver, &web, &b);
    let text = body(&gh_web, 1);
    assert!(
        text.contains(&format!(
            "- {API_PR} (already merged when this one opened)\n"
        )),
        "{text}"
    );
}

#[test]
fn a_public_repositorys_pr_never_names_a_private_one() {
    let (api, _gh_api, web, gh_web) = two_repos();
    gh_web.set("private", json!(false));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    publish(&engine, &driver, &web, &b);
    let pr = gh_web.pr(1).to_string();
    assert!(!pr.contains(github::SLUG), "{pr}");
    assert!(
        body(&gh_web, 1).starts_with("## What changed"),
        "nothing hints at it: {pr}"
    );
    let why = why(&engine, &b);
    assert!(why.contains("Fewer people can read acme/app"), "{why}");

    // Nor one it can't check.
    gh_web.set("elsewhere", json!({}));
    let c = file(&engine, &driver, "Show it again", "web", &[&a]);
    publish(&engine, &driver, &web, &c);
    let pr = gh_web.pr(2).to_string();
    assert!(!pr.contains(github::SLUG), "{pr}");
}

#[test]
fn an_address_one_of_the_persons_own_secret_patterns_matches_is_not_linked() {
    let (api, _gh_api, web, gh_web) = two_repos();
    let out = eom(
        &api.dir,
        &[
            "repo",
            "update",
            "web",
            "--secret-pattern",
            r"internal-repo=acme/app\b",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    publish(&engine, &driver, &web, &b);
    let pr = gh_web.pr(1).to_string();
    assert!(!pr.contains(github::SLUG), "{pr}");
    assert!(body(&gh_web, 1).starts_with("## What changed"));
    let why = why(&engine, &b);
    assert!(why.contains("secret scan flags"), "{why}");
}

#[test]
fn a_pr_that_was_closed_or_isnt_there_is_not_linked() {
    let (api, gh_api, web, gh_web) = two_repos();
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    gh_api.set_pr(1, |p| p["state"] = json!("closed"));
    publish(&engine, &driver, &web, &b);
    assert!(body(&gh_web, 1).starts_with("## What changed"));
    assert!(why(&engine, &b).contains("closed without being merged"));

    // One that waits for a step before the other's PR opens.
    let c = file(&engine, &driver, "Say goodbye", "app", &[]);
    let d = engine
        .create_item(&NewItem {
            title: "Show the goodbye".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            repo: Some("web".into()),
            blocked_by: vec![c.clone()],
            blocker_steps: [(c.clone(), "implement".to_string())].into(),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    plan_approved(&engine, &driver, &c);
    let tok = lease(&engine, &driver, &c, "implement");
    std::fs::write(api.worktree(&c).join("bye.txt"), "bye\n").unwrap();
    done(&engine, &tok, "Write bye.txt");
    publish(&engine, &driver, &web, &d);
    assert!(body(&gh_web, 2).starts_with("## What changed"));
    assert!(why(&engine, &d).contains("no pull request yet"));
}

#[test]
fn several_are_listed_and_one_in_the_same_repository_is_not() {
    let (api, _gh_api, web, gh_web) = two_repos();
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Add a goodbye", "app", &[]);
    let w = file(&engine, &driver, "Make room", "web", &[]);
    publish(&engine, &driver, &api, &a);
    publish(&engine, &driver, &api, &b);
    publish(&engine, &driver, &web, &w);
    let c = file(&engine, &driver, "Show both", "web", &[&a, &b, &w]);
    publish(&engine, &driver, &web, &c);
    let text = body(&gh_web, 2);
    let links: Vec<&str> = text.lines().filter(|l| l.contains("https://")).collect();
    assert_eq!(links.len(), 2, "{text}");
    assert!(
        links[0].contains("acme/app/pull/1") && links[1].contains("acme/app/pull/2"),
        "{text}"
    );
    let event = opened(&engine, &c);
    assert!(event["linked_prs_left_off"].is_null(), "{event}");
}

#[test]
fn a_retry_adds_no_second_link() {
    let (api, _gh_api, web, gh_web) = two_repos();
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    // GitHub opens the PR, but its answer never arrives.
    gh_web.set("lose_next_open", json!(true));
    approve(&engine, &driver, &web, &b);
    wait_for_step(&engine, &b, "needs-attention");
    decide(&engine, &b, "retry");
    wait_for_step(&engine, &b, "watch-pr");
    assert_eq!(gh_web.prs().len(), 1);
    assert_eq!(body(&gh_web, 1).matches(API_PR).count(), 1);
}

#[test]
fn a_github_pr_links_a_gitlab_merge_request() {
    let api = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.forge = Some(gitlab::forge());
    });
    let gl = Gitlab::attach(&api);
    let (web, gh_web) = add_web(&api);
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let a = file(&engine, &driver, "Add a greeting", "app", &[]);
    let b = file(&engine, &driver, "Show the greeting", "web", &[&a]);
    publish(&engine, &driver, &api, &a);
    gl.merge(1);
    let _gl = gl.seen_from(&web.dir);
    publish(&engine, &driver, &web, &b);
    let text = body(&gh_web, 1);
    let mr = format!(
        "https://{}/{}/-/merge_requests/1",
        gitlab::HOST,
        gitlab::PATH
    );
    assert!(
        text.contains(&format!("- {mr} (already merged when this one opened)")),
        "{text}"
    );
    // GitLab out of reach: as EO Mini last saw it.
    std::fs::remove_file(web.dir.join(".git/fake-gitlab.json")).unwrap();
    let c = file(&engine, &driver, "Show it again", "web", &[&a]);
    publish(&engine, &driver, &web, &c);
    let text = body(&gh_web, 2);
    assert!(
        text.contains(&format!("- {mr} (not merged yet when this one opened)")),
        "{text}"
    );
}
