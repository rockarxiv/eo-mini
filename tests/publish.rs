//! Slice 2.3: publishing. The proof from docs/slices.md: an item opens a
//! draft PR on GitHub. Against a fake GitHub (a bare repository and the fake
//! `gh`): later laps push to the same PR, a collaborator's push and the base
//! branch are merged in first, a conflict goes back to the worker, a secret
//! the base branch brought in doesn't block, a merged or closed PR ends the
//! lap, and blocked items wait for their blockers.

mod common;

use serde_json::{Value, json};

use common::github::Github;
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};

/// A pipeline with delivery.yaml's sync and publish, and person steps where
/// phase 2's later slices put the PR watch.
const PR: &str = "name: PR
max_cycles: 6
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: implement, failed: needs-attention }
  - id: implement
    kind: agent
    role: implementer
    action: implement
    verify: [commit, staged-files, secret-scan, no-rule-edits, agent-config-edits, tests]
    max_attempts: 3
    routes: { done: review, no_change: review, verify_failed: implement, failed: needs-attention,
              needs_input: needs-attention, attempts_exhausted: needs-attention }
  - id: review
    kind: agent
    role: reviewer
    action: review
    routes: { approved: sync, changes_requested: implement, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: sync
    kind: script
    run: eom:sync@1
    verify: [tests]
    routes: { synced: publish, conflict: implement, verify_failed: implement,
              failed: needs-attention, cycles_exhausted: needs-attention }
  - id: publish
    kind: script
    run: eom:publish@1
    routes: { opened: look, pushed_draft: look, unchanged_draft: look, pushed: look, unchanged: look,
              remote_changed: sync, pr_merged: merged, pr_merged_unpushed: needs-attention,
              pr_closed: needs-attention, blocked: needs-attention, failed: needs-attention,
              cycles_exhausted: needs-attention }
  - id: look
    kind: person
    question: \"The PR is up. Publish again, rework, or finish?\"
    results: [again, rework, finish, abandon]
    routes: { again: sync, rework: implement, finish: merged, abandon: abandoned }
  - id: needs-attention
    kind: person
    results: [retry, rework, allow_finding, finish, abandon]
    routes: { retry: $return, rework: implement, allow_finding: $return, finish: merged, abandon: abandoned }
  - id: merged
    kind: done
    outcome: success
    cleanup: [worktree]
  - id: abandoned
    kind: done
    outcome: abandoned
    cleanup: [worktree, branch]
";

/// The PR pipeline on `sync@2`, which sends a changed approval back to review.
fn pr2() -> String {
    PR.replacen("name: PR", "name: PR2", 1)
        .replacen("run: eom:sync@1", "run: eom:sync@2", 1)
        .replacen(
            "routes: { synced: publish,",
            "routes: { synced: publish, review_changed: review,",
            1,
        )
}

/// The PR pipeline on `publish@2`, which asks before a regular PR when the
/// repository doesn't allow drafts.
fn pr3() -> String {
    pr2()
        .replacen("name: PR2", "name: PR3", 1)
        .replacen("run: eom:publish@1", "run: eom:publish@2", 1)
        .replacen(
            "routes: { opened: look,",
            "routes: { opened: look, opened_regular: look, drafts_unsupported: no-drafts,",
            1,
        )
        .replacen(
            "  - id: look\n",
            "  - id: no-drafts
    kind: person
    results: [regular_pr, abandon]
    routes: { regular_pr: publish, abandon: abandoned }
  - id: look\n",
            1,
        )
}

fn token() -> String {
    format!("ghp_{}{}", "Zx81QmTr5Lk2Wv9Pn4Hs7", "Gd3Jb6Yc0Fa1Ue8Ri2Ko")
}

fn project() -> (Repo, Github) {
    labelled_project(&[])
}

/// The project with these labels in its `pr_labels`.
fn labelled_project(labels: &[&str]) -> (Repo, Github) {
    project_with(|c| c.pr_labels = labels.iter().map(|l| l.to_string()).collect())
}

/// The project with these people in its `pr_assignees`.
fn assigned_project(people: &[&str]) -> (Repo, Github) {
    project_with(|c| c.pr_assignees = Some(people.iter().map(|p| p.to_string()).collect()))
}

fn project_with(set: impl FnOnce(&mut eom::project::ProjectConfig)) -> (Repo, Github) {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.github_repo = Some(common::github::SLUG.into());
        set(c);
    });
    std::fs::write(repo.dir.join("eom/pipelines/pr.yaml"), PR).unwrap();
    std::fs::write(repo.dir.join("eom/pipelines/hold.yaml"), HOLD).unwrap();
    std::fs::write(repo.dir.join("eom/pipelines/pr2.yaml"), pr2()).unwrap();
    std::fs::write(repo.dir.join("eom/pipelines/pr3.yaml"), pr3()).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "PR pipeline"]);
    let gh = Github::attach(&repo);
    (repo, gh)
}

fn create_pr_item(engine: &Engine, driver: &Driver, title: &str, blocked_by: &[&str]) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            body: format!("{title}, please."),
            pipeline: Some("pr".into()),
            blocked_by: blocked_by.iter().map(|s| s.to_string()).collect(),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// Implements `files` and has the reviewer approve, so the item goes on to
/// sync and publish.
fn implement_and_approve(
    engine: &Engine,
    driver: &Driver,
    repo: &Repo,
    key: &str,
    files: &[(&str, &str)],
    message: &str,
) {
    let tok = lease(engine, driver, key, "implement");
    let wt = repo.worktree(key);
    for (path, body) in files {
        std::fs::write(wt.join(path), body).unwrap();
    }
    done(engine, &tok, message);
    wait_for_step(engine, key, "review");
    approve(engine, driver, key);
}

fn approve(engine: &Engine, driver: &Driver, key: &str) {
    let tok = lease(engine, driver, key, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "approved", "summary": "Looks right." }),
        )
        .unwrap();
}

/// The item's latest entry: its kind, result and payload.
fn latest(engine: &Engine, key: &str) -> (String, String, Value) {
    engine
        .store
        .conn()
        .query_row(
            "SELECT kind, result, payload FROM entries WHERE item_id = (SELECT id FROM items WHERE key = ?1)
             ORDER BY id DESC LIMIT 1",
            [key],
            |r| {
                let p: String = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&p).unwrap()))
            },
        )
        .unwrap()
}

fn events(engine: &Engine, key: &str) -> Vec<String> {
    let mut stmt = engine
        .store
        .conn()
        .prepare(
            "SELECT kind FROM events WHERE item_id = (SELECT id FROM items WHERE key = ?1) ORDER BY id",
        )
        .unwrap();
    stmt.query_map([key], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn decide(engine: &Engine, key: &str, result: &str) {
    let d = decision(engine, key);
    engine.decide(&d, result, None, "cli").unwrap();
}

#[test]
fn an_item_opens_a_draft_pr_and_later_laps_push_to_it() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");

    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");

    // A draft PR, opened from the item's branch at the verified commit.
    let item = engine.item(&key).unwrap();
    let verified = item.last_verified_commit.clone().unwrap();
    assert_eq!(gh.tip(&branch).as_deref(), Some(verified.as_str()));
    assert_eq!(item.pushed_commit.as_deref(), Some(verified.as_str()));
    assert_eq!(item.pr_number, Some(1));
    assert_eq!(
        item.pr_url.as_deref(),
        Some("https://github.com/acme/app/pull/1")
    );
    let pr = gh.pr(1);
    assert_eq!(pr["draft"], true, "{pr}");
    assert_eq!(pr["head"], branch.as_str(), "{pr}");
    assert_eq!(pr["base"], "main", "{pr}");
    // The title starts with the item's key, as it has no outside ticket.
    assert_eq!(pr["title"], format!("{key}: Add a greeting"), "{pr}");
    let body = pr["body"].as_str().unwrap();
    // It describes the change from the work: the implementer's commit
    // message, the checks EO Mini ran on the pushed commit and the review,
    // with the item's own text folded away at the end.
    assert!(
        body.starts_with("## What changed\n\nAdd a greeting\n"),
        "{body}"
    );
    assert!(body.contains("## Why"), "{body}");
    assert!(
        body.contains(&format!("The request ({key}) is at the end.")),
        "{body}"
    );
    assert!(body.contains("## How it was tested"), "{body}");
    assert!(
        body.contains(&format!(
            "EO Mini ran these checks on `{}`",
            &verified[..12]
        )),
        "{body}"
    );
    assert!(body.contains("- tests: "), "{body}");
    assert!(body.contains("> Looks right."), "{body}");
    let request = body.find("<details>").expect("the request, folded");
    assert!(
        body[request..].contains("Add a greeting, please."),
        "{body}"
    );
    assert!(body.contains("<!-- eom:"), "{body}");
    let ev = events(&engine, &key);
    assert!(ev.contains(&"pr_opened".to_string()), "{ev:?}");
    // The outside effect's record is settled.
    let sent: i64 = engine
        .store
        .conn()
        .query_row(
            "SELECT count(*) FROM outbox WHERE kind = 'publish' AND state = 'sent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, 1);

    // Another lap pushes to the same PR, which stays a draft.
    decide(&engine, &key, "rework");
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello, world\n")],
        "Say more",
    );
    wait_for_step(&engine, &key, "look");
    let item = engine.item(&key).unwrap();
    let verified2 = item.last_verified_commit.clone().unwrap();
    assert_ne!(verified, verified2);
    assert_eq!(gh.tip(&branch).as_deref(), Some(verified2.as_str()));
    assert_eq!(gh.prs().len(), 1, "no second PR");
    let (kind, result, payload) = latest(&engine, &key);
    assert_eq!(kind, "handoff", "{payload}");
    assert_eq!(result, "pushed_draft", "{payload}");
    // The entry has the PR's head after the push, not before it.
    assert_eq!(payload["entry"]["pr_head"], json!(verified2), "{payload}");

    // Nothing new: the PR is left alone.
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "unchanged_draft", "{payload}");

    // Out of draft on GitHub, a new lap reports a plain push.
    gh.set_pr(1, |p| p["draft"] = json!(false));
    decide(&engine, &key, "rework");
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hi\n")],
        "Shorter",
    );
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "pushed", "{payload}");
}

#[test]
fn an_items_outside_ticket_starts_its_pr_title() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            body: "Add a greeting, please.".into(),
            pipeline: Some("pr".into()),
            ticket: Some("PROJ-123".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    let pr = gh.pr(1);
    assert_eq!(pr["title"], "PROJ-123: Add a greeting", "{pr}");
    let body = pr["body"].as_str().unwrap();
    assert!(
        body.contains("The request (PROJ-123) is at the end."),
        "{body}"
    );
    assert!(
        body.contains("<summary>The request (PROJ-123)</summary>"),
        "{body}"
    );
}

#[test]
fn a_repositorys_own_format_makes_its_pr_titles() {
    let (repo, gh) = project();
    let file = repo.dir.join("eom/project.yaml");
    let set = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        let (from, to) = (format!("pr_title: {from} "), format!("pr_title: {to} "));
        assert!(text.contains(&from), "{text}");
        std::fs::write(&file, text.replacen(&from, &to, 1)).unwrap();
        git(&repo.dir, &["commit", "-q", "-am", "PR titles"]);
        git(&repo.dir, &["push", "-q", "origin", "HEAD:main"]);
    };
    let format = "\"feat: {title} ({ticket})\"";
    set("null", format);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let v = engine.item_preview(&NewItem::default()).unwrap();
    assert_eq!(v["pr_title"]["format"], "feat: {title} ({ticket})", "{v}");

    let first = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    // The item keeps the format it was filed with.
    set(format, "\"{type}: {title}\"");
    let title_of = |key: &str, file: &str, number: i64| {
        wait_for_step(&engine, key, "implement");
        implement_and_approve(&engine, &driver, &repo, key, &[(file, "hello\n")], "Greet");
        wait_for_step(&engine, key, "look");
        gh.pr(number)["title"].as_str().unwrap().to_string()
    };
    assert_eq!(
        title_of(&first, "hello.txt", 1),
        format!("feat: Add a greeting ({first})")
    );

    // A format that can't be used is a warning, and changes nothing.
    let engine = repo.engine();
    let v = engine.item_preview(&NewItem::default()).unwrap();
    assert!(v["pr_title"].is_null(), "{v}");
    assert!(
        v["warnings"].to_string().contains("only placeholders"),
        "{v}"
    );
    let second = create_pr_item(&engine, &driver, "Say goodbye", &[]);
    assert_eq!(
        title_of(&second, "bye.txt", 2),
        format!("{second}: Say goodbye")
    );
}

#[test]
fn a_collaborators_push_and_the_base_branch_are_merged_in_first() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");

    // Someone pushes to the PR branch, and main moves on, with a file that
    // looks like it holds a secret: the base branch's, not the item's.
    let theirs = gh.push_commit(&branch, &[("notes.txt", "from a colleague\n")], "Add notes");
    let base = gh.push_commit(
        "main",
        &[("fixtures/token.txt", &format!("TOKEN={}\n", token()))],
        "Add a fixture",
    );
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "look");

    let item = engine.item(&key).unwrap();
    let verified = item.last_verified_commit.clone().unwrap();
    let wt = repo.worktree(&key);
    git(&wt, &["merge-base", "--is-ancestor", &theirs, &verified]);
    git(&wt, &["merge-base", "--is-ancestor", &base, &verified]);
    assert_eq!(gh.tip(&branch).as_deref(), Some(verified.as_str()));
    let synced: String = engine
        .store
        .conn()
        .query_row(
            "SELECT payload FROM entries WHERE result = 'synced' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let synced: Value = serde_json::from_str(&synced).unwrap();
    assert_eq!(
        synced["entry"]["merged"].as_array().unwrap().len(),
        2,
        "{synced}"
    );
}

#[test]
fn a_worktree_from_a_newer_base_than_the_rules_is_noted() {
    let (repo, gh) = project();
    // main moved on at the remote; the local main, where the rules are read,
    // hasn't fetched it yet.
    let newer = gh.push_commit("main", &[("later.txt", "later\n")], "Later");
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    let rules_from = engine.item(&key).unwrap().base_commit.unwrap();
    wait_for_step(&engine, &key, "implement");
    assert_eq!(engine.item(&key).unwrap().base_commit, Some(newer.clone()));
    let moved: String = engine
        .store
        .conn()
        .query_row(
            "SELECT data FROM events WHERE kind = 'base_moved' AND item_id = (SELECT id FROM items WHERE key = ?1)",
            [&key],
            |r| r.get(0),
        )
        .unwrap();
    let moved: Value = serde_json::from_str(&moved).unwrap();
    assert_eq!(moved["branched_from"], json!(newer), "{moved}");
    assert_eq!(moved["rules_from"], json!(rules_from), "{moved}");
}

#[test]
fn a_base_conflict_goes_back_to_the_worker() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Change the readme", &[]);
    wait_for_step(&engine, &key, "implement");
    gh.push_commit("main", &[("README.md", "app, theirs\n")], "Their readme");

    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("README.md", "app, ours\n")],
        "Our readme",
    );
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "conflict", "{payload}");
    assert_eq!(payload["entry"]["files"], json!(["README.md"]), "{payload}");

    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("README.md"), "{why}");
    let wt = repo.worktree(&key);
    let text = std::fs::read_to_string(wt.join("README.md")).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
    std::fs::write(wt.join("README.md"), "app, ours and theirs\n").unwrap();
    done(&engine, &tok, "Merge main");
    wait_for_step(&engine, &key, "review");
    approve(&engine, &driver, &key);
    wait_for_step(&engine, &key, "look");

    let verified = engine.item(&key).unwrap().last_verified_commit.unwrap();
    let parents = git(&wt, &["rev-list", "--parents", "-n", "1", &verified]);
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "a merge commit: {parents}"
    );
    assert_eq!(
        gh.tip(&format!("eom/{key}")).as_deref(),
        Some(verified.as_str())
    );
}

#[test]
fn a_secret_in_the_items_own_commits_blocks_the_push() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a client", &[]);
    wait_for_step(&engine, &key, "implement");
    // The worker's check found it and the person allowed it for this item,
    // but here publish's own scan sees it first: a person edited it in by hand
    // after verify, simulated by committing in the worktree between laps.
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("client.txt", "ok\n")],
        "Add a client",
    );
    wait_for_step(&engine, &key, "look");
    let wt = repo.worktree(&key);
    std::fs::write(wt.join("client.txt"), format!("TOKEN={}\n", token())).unwrap();
    git(&wt, &["commit", "-q", "-am", "By hand"]);
    // Pretend that commit was verified, as a recheck the person allowed
    // would, so publish's scan is what stands in the way.
    let commit = git(&wt, &["rev-parse", "HEAD"]);
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET last_verified_commit = ?1 WHERE key = ?2",
            [&commit, &key],
        )
        .unwrap();
    let before = gh.tip(&format!("eom/{key}"));
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "needs-attention");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "publish_blocked", "{payload}");
    assert!(!payload.to_string().contains(&token()), "{payload}");
    assert_eq!(
        payload["entry"]["secret_findings"][0]["path"], "client.txt",
        "{payload}"
    );
    assert_eq!(gh.tip(&format!("eom/{key}")), before, "nothing pushed");

    // The person says it isn't a real secret: publish runs again and pushes.
    decide(&engine, &key, "allow_finding");
    wait_for_step(&engine, &key, "look");
    assert_eq!(
        gh.tip(&format!("eom/{key}")).as_deref(),
        Some(commit.as_str())
    );
}

#[test]
fn a_pattern_added_on_this_computer_stops_the_next_push() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a client", &[]);
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(
        repo.worktree(&key).join("client.txt"),
        "https://queue1.corp.example/\n",
    )
    .unwrap();
    done(&engine, &tok, "Read queue1.corp.example");
    wait_for_step(&engine, &key, "review");

    // Verified without the pattern; the push is scanned with it.
    let out = eom(
        &repo.dir,
        &[
            "repo",
            "update",
            "app",
            "--secret-pattern",
            r"internal-host=[a-z0-9]+\.corp\.example",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    approve(&engine, &driver, &key);
    wait_for_step(&engine, &key, "needs-attention");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "publish_blocked", "{payload}");
    assert_eq!(
        payload["entry"]["secret_findings"][0]["rule"], "own:internal-host",
        "{payload}"
    );
    assert!(gh.tip(&format!("eom/{key}")).is_none(), "nothing pushed");

    // Allowed in the code, it still stays out of the PR's description.
    decide(&engine, &key, "allow_finding");
    wait_for_step(&engine, &key, "look");
    let body = gh.pr(1)["body"].as_str().unwrap().to_string();
    assert!(!body.contains("corp.example"), "{body}");
    assert!(body.contains("Left out"), "{body}");
}

/// Whether anything on the fake GitHub holds `text`, in any commit.
fn remote_holds(gh: &Github, text: &str) -> bool {
    let out = std::process::Command::new("git")
        .args([
            "--git-dir",
            gh.remote.to_str().unwrap(),
            "log",
            "--all",
            "-p",
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(text)
}

/// The worker commits a secret, the scan sends it back, and the worker takes
/// it out in a second commit. The secret is still in the first commit, which
/// it can't rewrite, so sync rebuilds the unpushed commits as one before the
/// push: on the base branch the first time, and on the pushed branch later.
fn secret_then_fix(
    engine: &Engine,
    driver: &Driver,
    repo: &Repo,
    key: &str,
    file: &str,
    body: &str,
) {
    let wt = repo.worktree(key);
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(wt.join(file), body).unwrap();
    std::fs::write(wt.join("settings.txt"), format!("TOKEN={}\n", token())).unwrap();
    done(engine, &tok, &format!("Change {file}"));
    wait_for_step(engine, key, "implement");
    let (kind, _) = last_entry(engine, key);
    assert_eq!(kind, "secret_finding");
    let tok = lease(engine, driver, key, "implement");
    std::fs::remove_file(wt.join("settings.txt")).unwrap();
    done(engine, &tok, "Take the token out");
    wait_for_step(engine, key, "review");
    approve(engine, driver, key);
}

#[test]
fn a_secret_the_worker_took_out_never_reaches_github() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    let branch = format!("eom/{key}");
    wait_for_step(&engine, &key, "implement");

    secret_then_fix(&engine, &driver, &repo, &key, "hello.txt", "hello\n");
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "opened", "{payload}");
    assert!(!remote_holds(&gh, &token()), "the token was pushed");
    let tip = gh.tip(&branch).unwrap();
    let main = git(&repo.dir, &["rev-parse", "main"]);
    assert_eq!(git(&repo.dir, &["rev-parse", &format!("{tip}^")]), main);
    let message = git(&repo.dir, &["log", "-1", "--format=%B", &tip]);
    assert!(message.contains("Change hello.txt"), "{message}");
    assert!(
        events(&engine, &key).contains(&"verifying_script_commit".to_string()),
        "the rebuilt commit is verified again"
    );

    // Later, after a push and with the base branch moved on.
    gh.push_commit("main", &[("notes.txt", "notes\n")], "Notes");
    decide(&engine, &key, "rework");
    wait_for_step(&engine, &key, "implement");
    secret_then_fix(&engine, &driver, &repo, &key, "hello.txt", "hello, world\n");
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "pushed_draft", "{payload}");
    assert!(!remote_holds(&gh, &token()), "the token was pushed");
    let new_tip = gh.tip(&branch).unwrap();
    let parents = git(&repo.dir, &["rev-list", "--parents", "-n", "1", &new_tip]);
    let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
    // One rebuilt commit on the pushed tip, then sync's merge of main.
    assert_eq!(parents.len(), 2, "{parents:?}");
    assert_eq!(
        parents[1],
        gh.tip("main").unwrap(),
        "the base branch merged in"
    );
    let rebuilt = git(&repo.dir, &["rev-list", "--parents", "-n", "1", parents[0]]);
    assert_eq!(
        rebuilt.split_whitespace().skip(1).collect::<Vec<_>>(),
        [tip.as_str()]
    );
    let item = engine.item(&key).unwrap();
    assert_eq!(item.last_verified_commit.as_deref(), Some(new_tip.as_str()));
}

#[test]
fn a_merged_or_closed_pr_ends_the_lap() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let a = create_pr_item(&engine, &driver, "First", &[]);
    wait_for_step(&engine, &a, "implement");
    implement_and_approve(&engine, &driver, &repo, &a, &[("a.txt", "a\n")], "First");
    wait_for_step(&engine, &a, "look");
    let verified = engine.item(&a).unwrap().last_verified_commit.unwrap();

    // Merged on GitHub at the verified commit: the item ends as merged.
    gh.set_pr(1, |p| {
        p["state"] = json!("closed");
        p["merged"] = json!(true);
        p["head_sha"] = json!(verified);
    });
    decide(&engine, &a, "again");
    wait_for_step(&engine, &a, "merged");
    let ev = events(&engine, &a);
    assert!(ev.iter().any(|e| e == "item_ended"), "{ev:?}");

    // Closed without merging: the person decides.
    let b = create_pr_item(&engine, &driver, "Second", &[]);
    wait_for_step(&engine, &b, "implement");
    implement_and_approve(&engine, &driver, &repo, &b, &[("b.txt", "b\n")], "Second");
    wait_for_step(&engine, &b, "look");
    let n = engine.item(&b).unwrap().pr_number.unwrap();
    assert_eq!(n, 2);
    gh.set_pr(n, |p| p["state"] = json!("closed"));
    decide(&engine, &b, "rework");
    wait_for_step(&engine, &b, "implement");
    implement_and_approve(&engine, &driver, &repo, &b, &[("b.txt", "bb\n")], "More");
    wait_for_step(&engine, &b, "needs-attention");
    let (_, result, payload) = latest(&engine, &b);
    assert_eq!(result, "pr_closed", "{payload}");
    assert_eq!(gh.prs().len(), 2, "never reopened or replaced");
}

#[test]
fn without_draft_support_a_regular_pr_is_opened() {
    let (repo, gh) = project();
    gh.set("drafts", json!(false));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    assert_eq!(gh.pr(1)["draft"], false);
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "opened", "{payload}");
    assert_eq!(payload["entry"]["draft"], false, "{payload}");
}

#[test]
fn a_blocked_item_waits_for_its_blocker() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let a = engine
        .create_item(&NewItem {
            title: "First".into(),
            pipeline: Some("hold".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let created = engine
        .create_item(&NewItem {
            title: "After the first".into(),
            pipeline: Some("hold".into()),
            blocked_by: vec![a.clone()],
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap();
    let b = created.key;
    assert_eq!(engine.item(&b).unwrap().state, "blocked");
    assert!(
        engine
            .create_item(&NewItem {
                title: "Nope".into(),
                blocked_by: vec!["APP-99".into()],
                ..NewItem::default()
            })
            .is_err()
    );

    wait_for_step(&engine, &a, "look");
    let _ = engine.tick();
    assert_eq!(engine.item(&b).unwrap().state, "blocked");
    decide(&engine, &a, "keep");
    wait_for_jobs(&engine, &a);
    wait_for_step(&engine, &b, "look");
    assert_eq!(engine.item(&b).unwrap().state, "open");

    // A blocker that's abandoned sends the waiting item to the person.
    let c = engine
        .create_item(&NewItem {
            title: "Third".into(),
            pipeline: Some("hold".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let d = engine
        .create_item(&NewItem {
            title: "After the third".into(),
            pipeline: Some("hold".into()),
            blocked_by: vec![c.clone()],
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(&engine, &c, "look");
    decide(&engine, &c, "abandon");
    wait_for_jobs(&engine, &c);
    wait_for_step(&engine, &d, "needs-attention");
    let (_, result, payload) = latest(&engine, &d);
    assert_eq!(result, "blocker_abandoned", "{payload}");
}

fn create_pr2_item(engine: &Engine, driver: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            body: format!("{title}, please."),
            pipeline: Some("pr2".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn approved_commit(engine: &Engine, key: &str) -> Option<String> {
    engine.item(key).unwrap().approved_commit
}

#[test]
fn a_remote_change_after_approval_goes_back_to_review_before_it_is_pushed() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr2_item(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");

    // A reviewer asking for changes approves nothing.
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(&engine, &tok, "Add a greeting");
    wait_for_step(&engine, &key, "review");
    let tok = lease(&engine, &driver, &key, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "Say hi.", "changes": ["Say hi"] }),
        )
        .unwrap();
    assert_eq!(approved_commit(&engine, &key), None);
    let item = engine.item(&key).unwrap();
    assert_eq!(item.last_reviewed_commit, item.last_verified_commit);

    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hi\n")],
        "Say hi",
    );
    wait_for_step(&engine, &key, "look");
    let first = engine.item(&key).unwrap();
    let approved = approved_commit(&engine, &key).expect("the approval is recorded");
    assert_eq!(first.pushed_commit.as_deref(), Some(approved.as_str()));
    assert_eq!(gh.tip(&branch).as_deref(), Some(approved.as_str()));

    // Someone pushes to the PR branch after the approval. The merge changes
    // the item's diff, so it goes back to review instead of being pushed.
    let theirs = gh.push_commit(&branch, &[("notes.txt", "from a colleague\n")], "Add notes");
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "review");
    let (kind, result, payload) = latest(&engine, &key);
    assert_eq!(kind, "review_changed", "{payload}");
    assert_eq!(result, "review_changed", "{payload}");
    assert_eq!(payload["entry"]["approved"], json!(approved), "{payload}");
    assert_eq!(
        gh.tip(&branch).as_deref(),
        Some(theirs.as_str()),
        "nothing went out before the second review"
    );
    let item = engine.item(&key).unwrap();
    let merged = item.last_verified_commit.clone().unwrap();
    assert_ne!(merged, approved);
    assert_eq!(item.approved_commit.as_deref(), Some(approved.as_str()));

    // The reviewer's brief says why it's back.
    let tok = lease(&engine, &driver, &key, "review");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("changed the item's diff"), "{why}");
    engine
        .submit(
            &tok,
            &json!({ "result": "approved", "summary": "The notes are fine." }),
        )
        .unwrap();
    assert_eq!(
        approved_commit(&engine, &key).as_deref(),
        Some(merged.as_str())
    );

    // Approved as merged: nothing new, so sync hands it on and it's pushed.
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "pushed_draft", "{payload}");
    assert_eq!(gh.tip(&branch).as_deref(), Some(merged.as_str()));
}

#[test]
fn an_unrelated_base_change_after_approval_needs_no_second_review() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr2_item(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    let approved = approved_commit(&engine, &key).unwrap();

    // main moves on with a file the item doesn't touch: the item's diff
    // against its base is the same, so the approval still holds.
    let base = gh.push_commit("main", &[("other.txt", "unrelated\n")], "Add other");
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "pushed_draft", "{payload}");
    let second_reviews: i64 = engine
        .store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM entries WHERE result = 'review_changed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(second_reviews, 0, "no second review");
    let verified = engine.item(&key).unwrap().last_verified_commit.unwrap();
    assert_ne!(verified, approved);
    git(
        &repo.worktree(&key),
        &["merge-base", "--is-ancestor", &base, &verified],
    );
    assert_eq!(gh.tip(&branch).as_deref(), Some(verified.as_str()));
}

#[test]
fn a_whitespace_only_change_after_approval_goes_back_to_review() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr2_item(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("greet.py", "def greet():\n    return \"hello there\"\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    let approved = approved_commit(&engine, &key).unwrap();

    // A colleague's push changes only whitespace inside the string. That is
    // a real change to what goes out, so the reviewer sees it again.
    gh.push_commit(
        &branch,
        &[("greet.py", "def greet():\n    return \"hello  there\"\n")],
        "Space it out",
    );
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "review");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "review_changed", "{payload}");
    assert_eq!(payload["entry"]["approved"], json!(approved), "{payload}");
}

#[test]
fn the_same_edit_moved_to_an_identical_looking_section_goes_back_to_review() {
    let (repo, gh) = project();
    // Two sections that read the same, line for line, around the edited line.
    let section = |name: &str, d: &str| {
        format!("[{name}]\na = 1\nb = 2\nc = 3\nd = {d}\ne = 5\nf = 6\ng = 7\n")
    };
    gh.push_commit(
        "main",
        &[(
            "settings.ini",
            &format!("{}{}", section("first", "4"), section("second", "4")),
        )],
        "Add settings",
    );
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr2_item(&engine, &driver, "Raise d");
    wait_for_step(&engine, &key, "implement");
    let branch = format!("eom/{key}");
    let first = format!("{}{}", section("first", "40"), section("second", "4"));
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("settings.ini", &first)],
        "Raise d in the first section",
    );
    wait_for_step(&engine, &key, "look");
    let approved = approved_commit(&engine, &key).unwrap();

    // A colleague's push moves the very same edit to the second section. The
    // diff text, line numbers aside, is identical, but what goes out isn't.
    let second = format!("{}{}", section("first", "4"), section("second", "40"));
    gh.push_commit(
        &branch,
        &[("settings.ini", &second)],
        "Raise d in the second section instead",
    );
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "review");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "review_changed", "{payload}");
    assert_eq!(payload["entry"]["approved"], json!(approved), "{payload}");
}

fn create_item_on(engine: &Engine, driver: &Driver, pipeline: &str, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            body: format!("{title}, please."),
            pipeline: Some(pipeline.into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// A regular PR is recorded like any other open: the item holds the pushed
/// commit and the PR, the publish outbox row is settled, and the history says
/// a PR opened.
fn assert_recorded_open(engine: &Engine, gh: &Github, key: &str) {
    let item = engine.item(key).unwrap();
    let branch = format!("eom/{key}");
    assert_eq!(
        item.pushed_commit.as_deref(),
        gh.tip(&branch).as_deref(),
        "the pushed commit is recorded"
    );
    assert_eq!(item.pushed_commit, item.last_verified_commit);
    assert_eq!(item.pr_number, Some(1));
    let pending: i64 = engine
        .store
        .conn()
        .query_row(
            "SELECT count(*) FROM outbox WHERE kind = 'publish' AND state = 'pending'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0, "the publish is settled");
    let sent: i64 = engine
        .store
        .conn()
        .query_row(
            "SELECT count(*) FROM outbox WHERE kind = 'publish' AND state = 'sent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, 1);
    let ev = events(engine, key);
    assert_eq!(ev.iter().filter(|k| *k == "pr_opened").count(), 1, "{ev:?}");
    assert!(ev.contains(&"pushed".to_string()), "{ev:?}");
}

#[test]
fn without_draft_support_publish2_asks_before_a_regular_pr() {
    let (repo, gh) = project();
    gh.set("drafts", json!(false));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_item_on(&engine, &driver, "pr3", "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "no-drafts");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "drafts_unsupported", "{payload}");
    assert!(gh.prs().is_empty(), "no PR opens without the person");
    assert!(engine.item(&key).unwrap().pr_number.is_none());

    // The person's regular_pr opens one, regular, without the draft line.
    decide(&engine, &key, "regular_pr");
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "opened_regular", "{payload}");
    let pr = gh.pr(1);
    assert_eq!(pr["draft"], false);
    assert!(
        !pr["body"].as_str().unwrap().contains("stays a draft"),
        "{pr}"
    );
    assert_eq!(gh.prs().len(), 1);
    assert_recorded_open(&engine, &gh, &key);
}

#[test]
fn a_project_that_opted_in_gets_a_regular_pr_without_asking() {
    let (repo, gh) = project();
    gh.set("drafts", json!(false));
    let yaml = repo.dir.join("eom/project.yaml");
    let text = std::fs::read_to_string(&yaml).unwrap().replace(
        "regular_pr_without_drafts: false",
        "regular_pr_without_drafts: true",
    );
    assert!(text.contains("regular_pr_without_drafts: true"));
    std::fs::write(&yaml, text).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "opt in"]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_item_on(&engine, &driver, "pr3", "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "opened_regular", "{payload}");
    assert_eq!(gh.pr(1)["draft"], false);
    assert_recorded_open(&engine, &gh, &key);
}

/// A PR item implemented and approved, for `publish` to take up.
fn ready_to_publish(engine: &Engine, driver: &Driver, repo: &Repo) -> String {
    let key = create_pr_item(engine, driver, "Add a greeting", &[]);
    wait_for_step(engine, &key, "implement");
    implement_and_approve(
        engine,
        driver,
        repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    key
}

/// The newest `publish` entry: its result and what the script noted.
fn published(engine: &Engine, key: &str) -> (String, Value) {
    let (_, result, payload) = latest(engine, key);
    (result, payload["entry"].clone())
}

#[test]
fn a_new_pr_gets_the_repositorys_labels_and_an_open_one_keeps_its_own() {
    let (repo, gh) = labelled_project(&["Automated", "needs review", "area/ui", "typpo"]);
    gh.set(
        "labels",
        json!(["automated", "needs review", "area/ui", "bug"]),
    );
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = ready_to_publish(&engine, &driver, &repo);
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "opened", "{entry}");
    // By the repository's own spelling, spaces and slashes included.
    let set = json!(["automated", "needs review", "area/ui"]);
    assert_eq!(gh.pr(1)["labels"], set);
    assert_eq!(entry["labels"], set, "{entry}");
    // A name the repository doesn't have is left off, and not created.
    let off = &entry["labels_left_off"];
    assert_eq!(off.as_array().unwrap().len(), 1, "{entry}");
    assert_eq!(off[0]["label"], "typpo", "{entry}");
    assert!(
        off[0]["why"].as_str().unwrap().contains("no such label"),
        "{entry}"
    );
    assert_eq!(gh.load()["labels"].as_array().unwrap().len(), 4);
    // The history of the item says so too.
    let opened: String = engine
        .store
        .conn()
        .query_row(
            "SELECT data FROM events WHERE kind = 'pr_opened'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let opened: Value = serde_json::from_str(&opened).unwrap();
    assert_eq!(opened["labels"], set, "{opened}");
    assert_eq!(&opened["labels_left_off"], off, "{opened}");

    // Someone relabels the PR; a later push leaves that alone.
    gh.set_pr(1, |p| p["labels"] = json!(["bug"]));
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "unchanged_draft", "{entry}");
    assert_eq!(gh.pr(1)["labels"], json!(["bug"]));
    assert!(entry["labels"].is_null(), "{entry}");
    assert!(entry["labels_left_off"].is_null(), "{entry}");
}

#[test]
fn a_pr_opens_without_labels_the_account_may_not_set() {
    let (repo, gh) = labelled_project(&["automated"]);
    gh.set("labels", json!(["automated"]));
    gh.set("labels_forbidden", json!(true));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = ready_to_publish(&engine, &driver, &repo);
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "opened", "{entry}");
    assert_recorded_open(&engine, &gh, &key);
    assert!(entry["labels"].is_null(), "{entry}");
    let why = entry["labels_left_off"][0]["why"].as_str().unwrap();
    assert!(
        why.contains("GitHub refused it") && why.contains("HTTP 403"),
        "{entry}"
    );
}

#[test]
fn a_retry_labels_the_pr_the_try_before_it_opened() {
    let (repo, gh) = labelled_project(&["automated"]);
    gh.set("labels", json!(["automated"]));
    gh.set("lose_next_open", json!(true));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = ready_to_publish(&engine, &driver, &repo);
    // GitHub opened the PR, but its answer never arrived.
    wait_for_step(&engine, &key, "needs-attention");
    assert_eq!(gh.prs().len(), 1);
    assert!(gh.pr(1)["labels"].is_null());
    decide(&engine, &key, "retry");
    wait_for_step(&engine, &key, "look");
    assert_eq!(gh.prs().len(), 1);
    assert_eq!(gh.pr(1)["labels"], json!(["automated"]));
    let (_, entry) = published(&engine, &key);
    assert_eq!(entry["labels"], json!(["automated"]), "{entry}");
}

#[test]
fn a_pr_someone_opened_by_hand_is_not_labelled_or_assigned() {
    let (repo, gh) = labelled_project(&["automated"]);
    gh.set("labels", json!(["automated"]));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_pr_item(&engine, &driver, "Add a greeting", &[]);
    wait_for_step(&engine, &key, "implement");
    gh.change(|st| {
        st["next"] = json!(2);
        st["prs"] = json!([{
            "number": 1, "title": "Mine", "body": "By hand.", "head": format!("eom/{key}"),
            "base": "main", "state": "open", "draft": false, "user": "me",
        }]);
    });
    implement_and_approve(
        &engine,
        &driver,
        &repo,
        &key,
        &[("hello.txt", "hello\n")],
        "Add a greeting",
    );
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "pushed", "{entry}");
    assert_eq!(gh.prs().len(), 1);
    assert!(gh.pr(1)["labels"].is_null(), "{}", gh.pr(1));
    assert!(entry["labels"].is_null(), "{entry}");
    assert!(gh.pr(1)["assignees"].is_null(), "{}", gh.pr(1));
    assert!(entry["assignees"].is_null(), "{entry}");
}

/// Publishes an item's first pull request: the item, and what `publish`
/// noted.
fn publish_one(repo: &Repo) -> (Engine, Driver, String, Value) {
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = ready_to_publish(&engine, &driver, repo);
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "opened", "{entry}");
    (engine, driver, key, entry)
}

#[test]
fn a_new_pr_is_assigned_to_the_person_unless_the_setting_says_otherwise() {
    let (repo, gh) = project();
    let (engine, _driver, key, entry) = publish_one(&repo);
    assert_eq!(gh.pr(1)["assignees"], json!(["me"]));
    assert_eq!(entry["assignees"], json!(["me"]), "{entry}");
    assert!(entry["assignees_left_off"].is_null(), "{entry}");

    // Someone hands the PR over; a later push leaves that alone.
    gh.set_pr(1, |p| p["assignees"] = json!(["sam"]));
    decide(&engine, &key, "again");
    wait_for_step(&engine, &key, "look");
    let (result, entry) = published(&engine, &key);
    assert_eq!(result, "unchanged_draft", "{entry}");
    assert_eq!(gh.pr(1)["assignees"], json!(["sam"]));
    assert!(entry["assignees"].is_null(), "{entry}");
}

#[test]
fn a_new_pr_is_assigned_to_nobody_when_the_setting_is_empty() {
    let (repo, gh) = assigned_project(&[]);
    let (_engine, _driver, _key, entry) = publish_one(&repo);
    assert!(gh.pr(1)["assignees"].is_null());
    assert!(entry["assignees"].is_null(), "{entry}");
    assert!(entry["assignees_left_off"].is_null(), "{entry}");
    assert!(!gh.load()["calls"].to_string().contains("assignees"));
}

#[test]
fn a_new_pr_is_assigned_to_those_named_who_can_be() {
    let (repo, gh) = assigned_project(&["sam", "stranger", "@me", "ann"]);
    gh.set("collaborators", json!(["sam", "ann"]));
    // As where a repository takes fewer people than are named.
    gh.set("assignee_limit", json!(2));
    let (engine, _driver, _key, entry) = publish_one(&repo);
    let set = json!(["sam", "me"]);
    assert_eq!(gh.pr(1)["assignees"], set);
    assert_eq!(entry["assignees"], set, "{entry}");
    let off = &entry["assignees_left_off"];
    let why = |i: usize| off[i]["why"].as_str().unwrap();
    assert_eq!(off.as_array().unwrap().len(), 2, "{entry}");
    assert_eq!(off[0]["assignee"], "stranger", "{entry}");
    assert!(why(0).contains("no access to the repository"), "{entry}");
    assert_eq!(off[1]["assignee"], "ann", "{entry}");
    assert!(why(1).contains("GitHub didn't assign them"), "{entry}");
    // The history of the item says so too.
    let opened: String = engine
        .store
        .conn()
        .query_row(
            "SELECT data FROM events WHERE kind = 'pr_opened'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let opened: Value = serde_json::from_str(&opened).unwrap();
    assert_eq!(opened["assignees"], set, "{opened}");
    assert_eq!(&opened["assignees_left_off"], off, "{opened}");
}

#[test]
fn a_pr_opens_with_nobody_when_nobody_can_be_assigned() {
    // A token that may not assign people.
    let (repo, gh) = project();
    gh.set("assignees_forbidden", json!(true));
    let (engine, _driver, key, entry) = publish_one(&repo);
    assert_recorded_open(&engine, &gh, &key);
    assert!(entry["assignees"].is_null(), "{entry}");
    let why = entry["assignees_left_off"][0]["why"].as_str().unwrap();
    assert!(
        why.contains("GitHub refused it") && why.contains("HTTP 403"),
        "{entry}"
    );

    // An app's token, which has no person's account behind it.
    let (repo, gh) = project();
    gh.set("app_token", json!(true));
    let (engine, _driver, key, entry) = publish_one(&repo);
    assert_recorded_open(&engine, &gh, &key);
    let off = &entry["assignees_left_off"][0];
    assert_eq!(off["assignee"], "@me", "{entry}");
    let why = off["why"].as_str().unwrap();
    assert!(why.contains("name somebody in `pr_assignees`"), "{entry}");
}

#[test]
fn a_retry_assigns_the_pr_the_try_before_it_opened() {
    let (repo, gh) = project();
    gh.set("lose_next_open", json!(true));
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = ready_to_publish(&engine, &driver, &repo);
    wait_for_step(&engine, &key, "needs-attention");
    assert!(gh.pr(1)["assignees"].is_null());
    decide(&engine, &key, "retry");
    wait_for_step(&engine, &key, "look");
    assert_eq!(gh.prs().len(), 1);
    assert_eq!(gh.pr(1)["assignees"], json!(["me"]));
    let (_, entry) = published(&engine, &key);
    assert_eq!(entry["assignees"], json!(["me"]), "{entry}");
}
