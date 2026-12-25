//! A repository's own pull request template: the reviewer gets it in its
//! brief, sends it filled in with its approval, and the pull request opens
//! with that text; without a template nothing changes.

mod common;

use std::path::Path;

use serde_json::{Value, json};

use common::github::{self, Github};
use common::gitlab::{self, Gitlab};
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};

const TEMPLATE: &str = "\
## Summary

<!-- What does this change, and why? -->

## Testing

## Checklist

- [ ] Tests pass
- [ ] Docs updated
- [ ] I have read the contributing guide
";

const FILLED: &str = "\
## Summary

<!-- What does this change, and why? -->
Adds hello.txt with a greeting, as the item asks.

## Testing

EO Mini ran `sh test.sh` on the change, and it passed. No check by hand is recorded.

## Checklist

- [x] Tests pass
- [ ] Docs updated
- [ ] I have read the contributing guide";

fn commit(repo: &Repo, files: &[(&str, &str)]) {
    for (path, text) in files {
        let file = repo.dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&repo.dir, &["add", "-A"]);
    git(&repo.dir, &["commit", "-q", "-m", "Templates"]);
}

fn on_github(files: &[(&str, &str)]) -> (Repo, Github) {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.github_repo = Some(github::SLUG.into());
    });
    commit(&repo, files);
    let gh = Github::attach(&repo);
    (repo, gh)
}

/// A new delivery item at its review, with the reviewer's token.
fn to_review(engine: &Engine, driver: &Driver, repo: &Repo) -> (String, String) {
    let key = at_implement(engine, driver);
    let tok = implement(engine, driver, repo, &key, "hello\n");
    (key, tok)
}

fn at_implement(engine: &Engine, driver: &Driver) -> String {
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
    plan_approved(engine, driver, &key);
    key
}

fn implement(engine: &Engine, driver: &Driver, repo: &Repo, key: &str, text: &str) -> String {
    write_it(engine, driver, repo, key, text);
    lease(engine, driver, key, "review")
}

fn write_it(engine: &Engine, driver: &Driver, repo: &Repo, key: &str, text: &str) {
    let tok = lease(engine, driver, key, "implement");
    let b = engine.brief(&tok).unwrap();
    assert!(b["pull_request_template"].is_null(), "{b}");
    std::fs::write(Path::new(&repo.worktree(key)).join("hello.txt"), text).unwrap();
    done(engine, &tok, "Write hello.txt");
    wait_for_step(engine, key, "review");
}

fn approval(path: &str, text: &str, ticked: Value) -> Value {
    json!({
        "result": "approved",
        "summary": "Fine.",
        "pr_description": { "template": path, "text": text, "ticked": ticked },
    })
}

fn tests_pass() -> Value {
    json!([{ "box": "Tests pass", "shown_by": "EO Mini's tests check passed." }])
}

fn errors(engine: &Engine, tok: &str, answer: &Value) -> String {
    let r = engine.submit(tok, answer).unwrap();
    assert_eq!(r["status"], "invalid", "{r}");
    r["errors"].to_string()
}

#[test]
fn the_reviewer_fills_in_the_template_and_the_pr_opens_with_it() {
    let path = ".github/pull_request_template.md";
    let (repo, gh) = on_github(&[(path, TEMPLATE)]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);

    let b = engine.brief(&tok).unwrap();
    let part = &b["pull_request_template"];
    assert_eq!(part["templates"][0]["path"], path, "{part}");
    assert_eq!(part["templates"][0]["text"], TEMPLATE.trim_end(), "{part}");
    let instructions = b["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("fill in the repository's own pull request template"),
        "{instructions}"
    );
    // What EO Mini has on record comes with it, without the item's own text,
    // which the brief already has.
    let recorded = part["recorded"].as_str().unwrap();
    assert!(recorded.contains("Write hello.txt"), "{recorded}");
    assert!(recorded.contains("- tests: "), "{recorded}");
    assert!(!recorded.contains("<details>"), "{recorded}");
    assert!(b["answer_schema"]["properties"]["pr_description"].is_object());

    // An approval without it, or with a box nothing shows, isn't taken.
    let plain = json!({ "result": "approved", "summary": "Fine." });
    let e = errors(&engine, &tok, &plain);
    assert!(e.contains("Call brief again"), "{e}");
    let e = errors(&engine, &tok, &approval(path, FILLED, json!([])));
    assert!(e.contains("Tests pass"), "{e}");

    let r = engine
        .submit(&tok, &approval(path, FILLED, tests_pass()))
        .unwrap();
    assert_eq!(r["status"], "routed", "{r}");
    wait_for_step(&engine, &key, "watch-pr");
    let pr = gh.pr(1);
    let body = pr["body"].as_str().unwrap();
    // The team's layout alone, then EO Mini's line and marker.
    assert!(
        body.starts_with(&format!("{FILLED}\n\n---\nOpened by EO Mini for {key}.")),
        "{body}"
    );
    assert!(!body.contains("## What changed"), "{body}");
    assert!(body.contains("<!-- eom:"), "{body}");

    // With the pull request open, a later review isn't asked for it again.
    let head = engine.item(&key).unwrap().pushed_commit.unwrap();
    gh.check(&head, "ci", "failure");
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "implement");
    let tok = implement(&engine, &driver, &repo, &key, "hello again\n");
    let b = engine.brief(&tok).unwrap();
    assert!(b["pull_request_template"].is_null(), "{b}");
    assert!(b["answer_schema"]["properties"]["pr_description"].is_null());
    engine.submit(&tok, &plain).unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    assert_eq!(gh.pr(1)["body"], pr["body"]);
}

#[test]
fn a_projects_own_review_action_needs_no_change() {
    // A copy whose schema was written before templates and refuses any
    // field it doesn't know.
    let copy = "\
name: review
results: [approved, changes_requested]
handles: [handoff]
brief: Review {{item.key}}.
schema:
  type: object
  additionalProperties: false
  required: [result, summary]
  properties:
    result: { enum: [approved, changes_requested] }
    summary: { type: string }
";
    let (repo, gh) = on_github(&[
        ("PULL_REQUEST_TEMPLATE.md", TEMPLATE),
        ("eom/actions/review.yaml", copy),
    ]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);
    let b = engine.brief(&tok).unwrap();
    assert!(b["instructions"].as_str().unwrap().starts_with("Review "));
    assert!(b["pull_request_template"].is_object(), "{b}");

    // Asking for changes carries no description, and what comes with it is
    // dropped.
    let mut early = approval("PULL_REQUEST_TEMPLATE.md", "Too early.", json!([]));
    early["result"] = json!("changes_requested");
    engine.submit(&tok, &early).unwrap();
    wait_for_step(&engine, &key, "implement");
    let tok = implement(&engine, &driver, &repo, &key, "hello there\n");
    engine
        .submit(
            &tok,
            &approval("PULL_REQUEST_TEMPLATE.md", FILLED, tests_pass()),
        )
        .unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    let pr = gh.pr(1);
    assert!(pr["body"].as_str().unwrap().starts_with(FILLED), "{pr}");
}

#[test]
fn a_projects_own_role_fills_it_in_only_where_no_reviewer_does() {
    let path = ".github/pull_request_template.md";
    let role = "name: security-reviewer\ndescription: Looks for security problems.\naccess: run\ninstructions: Look for security problems.\n";
    let own = "eom/roles/security-reviewer.yaml";
    let delivery = "eom/pipelines/delivery.yaml";

    // Reviewed by the project's own role alone: it is asked.
    let (repo, _gh) = on_github(&[(path, TEMPLATE), (own, role)]);
    let src = std::fs::read_to_string(repo.dir.join(delivery)).unwrap();
    let alone = src.replacen("role: reviewer", "role: security-reviewer", 1);
    assert_ne!(src, alone);
    commit(&repo, &[(delivery, &alone)]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (_, tok) = to_review(&engine, &driver, &repo);
    let b = engine.brief(&tok).unwrap();
    assert_eq!(b["pull_request_template"]["templates"][0]["path"], path);

    // After EO Mini's reviewer, who filled it in: it isn't.
    let (repo, _gh) = on_github(&[(path, TEMPLATE), (own, role)]);
    let both = src
        .replacen("approved: sync", "approved: security", 1)
        .replacen(
            "  - id: sync\n",
            "  - id: security\n    kind: agent\n    role: security-reviewer\n    action: review\n    routes: { approved: sync, changes_requested: implement, needs_input: needs-attention,\n              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }\n\n  - id: sync\n",
            1,
        );
    commit(&repo, &[(delivery, &both)]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);
    engine
        .submit(&tok, &approval(path, FILLED, tests_pass()))
        .unwrap();
    wait_for_step(&engine, &key, "security");
    let tok = lease(&engine, &driver, &key, "security");
    let b = engine.brief(&tok).unwrap();
    assert!(b["pull_request_template"].is_null(), "{b}");
    let r = engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Safe." }))
        .unwrap();
    assert_eq!(r["status"], "routed", "{r}");
}

#[test]
fn one_member_of_a_group_fills_it_in_for_all_of_them() {
    let path = ".github/pull_request_template.md";
    let (repo, gh) = on_github(&[(path, TEMPLATE)]);
    let delivery = "eom/pipelines/delivery.yaml";
    let src = std::fs::read_to_string(repo.dir.join(delivery)).unwrap();
    commit(&repo, &[(delivery, &grouped_review(&src))]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = at_implement(&engine, &driver);
    let plain = json!({ "result": "approved", "summary": "Fine." });

    // The first who may is asked, and nobody else.
    write_it(&engine, &driver, &repo, &key, "hello\n");
    let t = lease_group(&engine, &driver, &key);
    let b = engine.brief(&t["security"]).unwrap();
    assert_eq!(b["pull_request_template"]["templates"][0]["path"], path);
    assert!(b["answer_schema"]["properties"]["pr_description"].is_object());
    let b = engine.brief(&t["general"]).unwrap();
    assert!(b["pull_request_template"].is_null(), "{b}");
    assert!(b["answer_schema"]["properties"]["pr_description"].is_null());
    let e = errors(&engine, &t["security"], &plain);
    assert!(e.contains("Call brief again"), "{e}");
    let e = errors(
        &engine,
        &t["general"],
        &approval(path, FILLED, tests_pass()),
    );
    assert!(e.contains("pr_description"), "{e}");

    // Another member asks for changes, so what was filled in is dropped.
    let early = FILLED.replace("Adds hello.txt", "Adds an early hello.txt");
    let r = engine
        .submit(&t["security"], &approval(path, &early, tests_pass()))
        .unwrap();
    assert_eq!(r["status"], "recorded", "{r}");
    engine
        .submit(
            &t["general"],
            &json!({ "result": "changes_requested", "summary": "Nearly.", "changes": ["Say hello twice."] }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "implement");
    let (_, _, back) = latest(&engine, &key);
    assert!(!back.to_string().contains("early hello.txt"), "{back}");

    // Everybody approves the next one, and the pull request opens with it.
    write_it(&engine, &driver, &repo, &key, "hello\nhello\n");
    let t = lease_group(&engine, &driver, &key);
    assert_eq!(t.len(), 2);
    let b = engine.brief(&t["security"]).unwrap();
    assert!(!b.to_string().contains("early hello.txt"), "{b}");
    engine
        .submit(&t["security"], &approval(path, FILLED, tests_pass()))
        .unwrap();
    engine.submit(&t["general"], &plain).unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    let pr = gh.pr(1);
    let body = pr["body"].as_str().unwrap();
    assert!(
        body.starts_with(&format!("{FILLED}\n\n---\nOpened by EO Mini for {key}.")),
        "{body}"
    );
}

#[test]
fn with_several_templates_the_reviewer_picks_one_or_none() {
    let (fix, release) = (
        ".github/PULL_REQUEST_TEMPLATE/fix.md",
        ".github/PULL_REQUEST_TEMPLATE/release.md",
    );
    let (repo, gh) = on_github(&[(fix, "## Fix\n"), (release, "## Release\n")]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);
    let b = engine.brief(&tok).unwrap();
    let part = &b["pull_request_template"];
    assert_eq!(part["templates"].as_array().unwrap().len(), 2, "{part}");
    assert!(part["rule"].as_str().unwrap().contains("no default"));
    // None of them fits, so EO Mini writes its own description.
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Fine." }))
        .unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    let pr = gh.pr(1);
    assert!(
        pr["body"].as_str().unwrap().starts_with("## What changed"),
        "{pr}"
    );
}

#[test]
fn a_merge_request_opens_with_gitlabs_template() {
    let path = ".gitlab/merge_request_templates/Default.md";
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.forge = Some(gitlab::forge());
    });
    commit(&repo, &[(path, "## What\n\n/label ~feature\n")]);
    let gl = Gitlab::attach(&repo);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);
    let b = engine.brief(&tok).unwrap();
    let rule = b["pull_request_template"]["rule"].as_str().unwrap();
    assert!(rule.contains("merge request template"), "{rule}");
    assert!(rule.contains("GitLab runs them"), "{rule}");

    let text = "## What\n\nAdds a greeting.\n\n/label ~feature";
    let e = errors(
        &engine,
        &tok,
        &approval(path, &format!("{text}\n/merge"), json!([])),
    );
    assert!(e.contains("/merge"), "{e}");
    engine
        .submit(&tok, &approval(path, text, json!([])))
        .unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    let mr = gl.mr(1);
    assert!(
        mr["description"].as_str().unwrap().starts_with(text),
        "{mr}"
    );
}

#[test]
fn without_a_template_nothing_is_asked() {
    let (repo, gh) = on_github(&[("docs/notes.md", "Notes.\n")]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, tok) = to_review(&engine, &driver, &repo);
    let b = engine.brief(&tok).unwrap();
    assert!(b["pull_request_template"].is_null(), "{b}");
    assert!(b["answer_schema"]["properties"]["pr_description"].is_null());
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Fine." }))
        .unwrap();
    wait_for_step(&engine, &key, "watch-pr");
    let pr = gh.pr(1);
    assert!(
        pr["body"].as_str().unwrap().starts_with("## What changed"),
        "{pr}"
    );
}

#[test]
fn doctor_names_the_template() {
    let (repo, _gh) = on_github(&[(".github/pull_request_template.md", TEMPLATE)]);
    let out = text(&eom(&repo.dir, &["doctor"]));
    assert!(
        out.contains("use the repository's template, .github/pull_request_template.md"),
        "{out}"
    );
}
