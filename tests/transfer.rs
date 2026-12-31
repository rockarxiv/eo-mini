//! Handing an item to another computer (`src/transfer/`): what moves and
//! what stays, that it's never live in two places unnoticed, and that the
//! file is never trusted. The other computer is a second clone with a store
//! of its own.

mod common;

use std::path::{Path, PathBuf};

use common::client::Client;
use common::delivery;
use common::work::*;
use common::*;
use eom::attachments::NewAttachment;
use eom::edit::ItemEdit;
use eom::engine::{Engine, NewItem};
use eom::transfer::file::{Blob, Reader, write};
use eom::worker_files::Given;
use serde_json::{Value, json};

const SAID: &str = "move it to my laptop";

fn export(repo: &Repo, engine: &Engine, key: &str) -> PathBuf {
    let to = repo.dir.parent().unwrap().join(format!("{key}.eom-item"));
    let v = engine.export_item(key, Some(&to), SAID, "cli").unwrap();
    assert_eq!(v["status"], "exported", "{v}");
    assert_eq!(v["file"], json!(to));
    to
}

fn import(engine: &Engine, file: &Path) -> (String, Value) {
    let v = engine
        .import_item(file, None, "pick it up here", "cli")
        .unwrap();
    assert_eq!(v["status"], "imported", "{v}");
    (v["item"].as_str().unwrap().to_string(), v)
}

fn refused<T: std::fmt::Debug>(r: anyhow::Result<T>) -> String {
    format!("{:#}", r.unwrap_err())
}

/// The file with its manifest changed and its checksums right, as someone
/// who means harm would make it.
fn forged(file: &Path, change: impl FnOnce(&mut Value)) -> PathBuf {
    let mut r = Reader::open(file).unwrap();
    let mut m: Value = serde_json::from_slice(&r.manifest().unwrap()).unwrap();
    change(&mut m);
    let blobs = (0..r.blobs().len())
        .map(|i| Blob::Bytes(r.blob(i, u64::MAX).unwrap()))
        .collect::<Vec<_>>();
    let to = file.with_file_name(format!("forged-{}.eom-item", eom::ids::random_id("", 6)));
    write(&to, m.to_string().as_bytes(), &blobs).unwrap();
    to
}

fn manifest(file: &Path) -> Value {
    serde_json::from_slice(&Reader::open(file).unwrap().manifest().unwrap()).unwrap()
}

/// The first computer's repository, its checks in the sandbox where there is one.
fn app() -> Repo {
    Repo::with(&[("old.txt", "to be deleted\n")], |_| {})
}

/// An item whose worker stopped halfway: an edit, a new file and a deleted
/// one that no commit holds, and an ignored one.
fn halfway(repo: &Repo, engine: &Engine, driver: &Driver) -> String {
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            body: "Say hello.".into(),
            driver_id: Some(driver.id.clone()),
            attachments: vec![NewAttachment {
                name: "spec.txt".into(),
                content: b"hello, please".to_vec(),
            }],
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(engine, &key, "implement");
    let tok = lease(engine, driver, &key, "implement");
    let wt = repo.worktree(&key);
    std::fs::write(wt.join("README.md"), "app, with a greeting\n").unwrap();
    std::fs::write(wt.join("hello.txt"), "hello\n").unwrap();
    std::fs::remove_file(wt.join("old.txt")).unwrap();
    std::fs::write(wt.join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(wt.join("ignored.txt"), "TOKEN=kept-out-of-it\n").unwrap();
    let log = Given::Bytes(NewAttachment {
        name: "run.log".into(),
        content: b"1 failed".to_vec(),
    });
    let note = format!("the run in {}", wt.display());
    engine.attachment_add(&tok, log, &note).unwrap();
    // Long enough after its last call to be released at once.
    engine.clock.set(Some(eom::ids::now_ms() + 3_600_000));
    engine.release(&tok, Some("stopped for today")).unwrap();
    engine.clock.set(None);
    assert_eq!(open_orders(engine, &key), 1);
    key
}

fn open_orders(engine: &Engine, key: &str) -> i64 {
    engine
        .store
        .conn()
        .query_row(
            "SELECT count(*) FROM orders o JOIN items i ON i.id = o.item_id WHERE i.key = ?1 AND o.state = 'open'",
            [key],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn an_item_goes_on_elsewhere_with_its_history_files_and_edits() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);
    assert!(only_this_account(&file));

    // The file carries no path of this computer, and says what it holds.
    let m = manifest(&file).to_string();
    let home = repo.dir.parent().unwrap().to_string_lossy().to_string();
    assert!(!m.contains(&home), "{m}");
    assert!(!m.contains("kept-out-of-it"));
    let v = eom::transfer::inspect(&file).unwrap();
    assert_eq!(v["title"], "Add a greeting");
    assert_eq!(v["step"], "implement");
    let contains = v["contains"].to_string();
    assert!(contains.contains("spec.txt"), "{contains}");
    assert!(
        contains.contains("its workers added: run.log"),
        "{contains}"
    );
    assert!(contains.contains("4 changed file(s)"), "{contains}");

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (got, v) = import(&there, &file);
    assert_eq!(got, key, "its key was free");
    assert_eq!(v["notes"], json!([]), "{v}");
    assert!(
        v["goes_on"].as_str().unwrap().contains("a worker does"),
        "{v}"
    );

    // It arrives paused: nothing starts, and there is no worktree yet.
    let _ = there.tick();
    let item = there.item(&key).unwrap();
    assert!(item.paused_at.is_some());
    assert_eq!(item.step.as_deref(), Some("implement"));
    assert_eq!(item.body, "Say hello.");
    assert_eq!(item.branch.as_deref(), Some("eom/APP-1"));
    let wt = other.worktree(&key);
    assert!(!wt.exists());
    let d = Driver::start(&there);
    assert_eq!(d.next(&there, &key)["kind"], "paused");
    assert_eq!(
        git(&other.dir, &["rev-parse", "eom/APP-1"]),
        git(&repo.dir, &["rev-parse", "eom/APP-1"])
    );

    // Its history came along, and this store has its own paths in it.
    let kinds = |e: &Engine| {
        events(e, &key)
            .into_iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>()
    };
    let theirs = kinds(&there);
    for k in ["item_created", "order_leased", "item_imported"] {
        assert!(theirs.iter().any(|x| x == k), "{theirs:?}");
    }
    let log = events(&there, &key);
    let made = log
        .iter()
        .find(|(k, d)| k == "job_finished" && d["result"] == "created");
    let made = made.expect("the worktree job in its history").1["entry"]["worktree"].clone();
    assert_eq!(made, json!(wt));

    // Started, its worktree comes back first, as it was.
    there.resume_item(&key, "start it", "cli").unwrap();
    wait_for_step(&there, &key, "implement");
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md"))
            .unwrap()
            .trim(),
        "app, with a greeting"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("hello.txt"))
            .unwrap()
            .trim(),
        "hello"
    );
    assert!(!wt.join("old.txt").exists());
    assert!(!wt.join("ignored.txt").exists());
    assert_eq!(
        git(&wt, &["diff", "--cached", "--name-only"]),
        "",
        "nothing is staged"
    );
    assert_eq!(
        git(
            &other.dir,
            &["for-each-ref", "refs/eom/import", "refs/eom/export"]
        ),
        ""
    );
    assert_eq!(git(&repo.dir, &["for-each-ref", "refs/eom/export"]), "");

    // And the work goes on to its end.
    let tok = lease(&there, &d, &key, "implement");
    let brief = there.brief(&tok).unwrap();
    assert_eq!(
        brief["attachments"]["files"][0]["name"], "spec.txt",
        "{brief}"
    );
    let read = there.attachment_read(&tok, "spec.txt", None, None).unwrap();
    assert_eq!(read.meta["text"], "hello, please");
    // What a worker added comes along, still apart, with this computer's path.
    let f = &brief["worker_files"]["files"][0];
    assert_eq!(
        (&f["name"], &f["step"]),
        (&json!("run.log"), &json!("implement"))
    );
    assert_eq!(
        f["note"],
        json!(format!("the run in {}", wt.display())),
        "{f}"
    );
    let read = there.attachment_read(&tok, "run.log", None, None).unwrap();
    assert_eq!(read.meta["text"], "1 failed");
    done(&there, &tok, "Greet people");
    wait_for_step(&there, &key, "review");
    delivery::review(&there, &d, &key);
    eventually("the item to end", || {
        let _ = there.tick();
        there.item(&key).unwrap().state == "done"
    });
    assert_eq!(git(&other.dir, &["show", "eom/APP-1:hello.txt"]), "hello");

    // The next item made here gets a key of its own.
    assert_eq!(create(&there, &d, "Another"), "APP-2");
}

#[test]
fn an_exported_item_stays_paused_until_it_is_taken_back() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);

    let _ = engine.tick();
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "paused", "{v}");
    assert!(v["rule"].as_str().unwrap().contains("exported"), "{v}");
    let s = serde_json::to_string(&engine.status().unwrap()).unwrap();
    assert!(s.contains("since it was exported"), "{s}");
    let e = refused(engine.resume_item(&key, "carry on", "mcp"));
    assert!(e.contains("take_back") && e.contains("same branch"), "{e}");

    // The same store never takes a second copy, exported or taken back.
    let e = refused(engine.import_item(&file, None, SAID, "cli"));
    assert!(e.contains("paused since it was exported"), "{e}");
    let v = engine.take_back(&key, "I never sent it", "cli").unwrap();
    assert_eq!(v["status"], "resumed", "{v}");
    let e = refused(engine.import_item(&file, None, SAID, "cli"));
    assert!(e.contains("here already, as APP-1"), "{e}");
    // Nothing of its was lost.
    assert!(repo.worktree(&key).join("hello.txt").exists());
    lease(&engine, &driver, &key, "implement");

    // An export never replaces a file.
    let e = refused(engine.export_item(&key, Some(&file), SAID, "cli"));
    assert!(e.contains("exists already"), "{e}");
}

#[test]
fn an_item_comes_home_after_the_old_copy_is_cancelled() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let out = export(&repo, &engine, &key);
    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k2, _) = import(&there, &out);
    there.resume_item(&k2, "start it", "cli").unwrap();
    wait_for_step(&there, &k2, "implement");
    std::fs::write(other.worktree(&k2).join("hello.txt"), "hello again\n").unwrap();
    let back = export(&other, &there, &k2);

    let e = refused(engine.import_item(&back, None, SAID, "cli"));
    assert!(e.contains(&format!("cancel {key} first")), "{e}");
    engine.clock.set(Some(eom::ids::now_ms() + 7_200_000));
    engine
        .cancel_item(&key, None, Some("it's coming back"))
        .unwrap();
    wait_for_jobs(&engine, &key);
    engine.clock.set(None);
    let (k3, v) = import(&engine, &back);
    assert_eq!(k3, "APP-2", "{v}");
    assert_eq!(v["branch"], "eom/APP-1", "its branch is still its own: {v}");
    engine.resume_item(&k3, "start it", "cli").unwrap();
    wait_for_step(&engine, &k3, "implement");
    let text = std::fs::read_to_string(repo.worktree(&k3).join("hello.txt")).unwrap();
    assert_eq!(text.trim(), "hello again");
}

#[test]
fn what_cannot_be_exported_says_why_and_stays_as_it_was() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    let to = repo.dir.parent().unwrap().join("x.eom-item");

    // Waiting on another item.
    let blocked = engine
        .create_item(&NewItem {
            title: "Later".into(),
            blocked_by: vec![key.clone()],
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let e = refused(engine.export_item(&blocked, Some(&to), SAID, "cli"));
    assert!(e.contains("waits for APP-1 to finish"), "{e}");

    // A worker on it.
    let tok = lease(&engine, &driver, &key, "implement");
    let e = refused(engine.export_item(&key, Some(&to), SAID, "cli"));
    assert!(e.contains("a worker is on its implement step"), "{e}");
    assert!(engine.item(&key).unwrap().paused_at.is_none());

    // Without the person's words, or somewhere that can't be written.
    engine.clock.set(Some(eom::ids::now_ms() + 3_600_000));
    engine.release(&tok, None).unwrap();
    engine.clock.set(None);
    let e = refused(engine.export_item(&key, Some(&to), " ", "mcp"));
    assert!(e.contains("own words"), "{e}");
    let e = refused(engine.export_item(&key, Some(&to.join("no/x")), SAID, "cli"));
    assert!(e.contains("doesn't exist"), "{e}");
    // A worktree on another branch fails partway: the item isn't paused.
    git(&repo.worktree(&key), &["checkout", "-q", "--detach"]);
    let e = refused(engine.export_item(&key, Some(&to), SAID, "cli"));
    assert!(
        e.contains("a detached commit") && e.contains("as it was"),
        "{e}"
    );
    assert!(engine.item(&key).unwrap().paused_at.is_none());
    assert!(!to.exists());
    git(&repo.worktree(&key), &["checkout", "-q", "eom/APP-1"]);

    // The item that waits for it is named, and an ended one is refused.
    let v = engine.export_item(&key, Some(&to), SAID, "cli").unwrap();
    assert!(v["notes"].to_string().contains("APP-2 here waits"), "{v}");
    engine.cancel_item(&key, None, None).unwrap();
    let e = refused(engine.export_item(&key, None, SAID, "cli"));
    assert!(e.contains("already ended"), "{e}");
}

#[test]
fn an_item_watching_its_pull_request_moves() {
    let (repo, gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = delivery::watching(&engine, &driver, &repo, &gh);
    let ignore = ItemEdit {
        ignore_checks: Some(vec!["lint".into()]),
        reviewers: Some(vec!["none".into()]),
        ..ItemEdit::default()
    };
    engine
        .edit_item(
            &key,
            &ignore,
            "ignore lint on this one, and nobody reviews it",
            "cli",
        )
        .unwrap();
    run_now(&engine, &key, "watch");
    let file = export(&repo, &engine, &key);
    // The remote has the base branch, so only the item's own commits go.
    let m = manifest(&file);
    assert_eq!(m["git"]["whole_history"], false, "{}", m["git"]);
    assert_eq!(m["git"]["commits"], 1);

    let other = Repo::clone_of(&gh.remote);
    let gh2 = gh.seen_from(&other.dir);
    let there = other.engine();
    let (k, v) = import(&there, &file);
    assert_eq!(v["pr"]["number"], 1, "{v}");
    assert!(
        v["goes_on"]
            .as_str()
            .unwrap()
            .contains("watches its pull request"),
        "{v}"
    );
    let item = there.item(&k).unwrap();
    assert_eq!(item.pr_number, Some(1));
    // The checks it ignores come along, and the person is told.
    assert_eq!(item.ignore_checks, ["lint"]);
    assert!(
        v["notes"].to_string().contains("ignores the check `lint`"),
        "{v}"
    );
    // So does who reviews it, nobody included.
    assert_eq!(item.reviewers, Some(vec![]));
    assert!(v["notes"].to_string().contains("Nobody is asked"), "{v}");
    assert_eq!(item.pushed_commit, engine.item(&key).unwrap().pushed_commit);
    // The plan the person approved there, in their words.
    assert!(there.detail(&k).unwrap().plan.is_some());
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_jobs(&there, &k);
    run_now(&there, &k, "watch");
    assert_at(&there, &k, "watch-pr");
    // What the PR had reported there isn't news here.
    let n = events(&there, &k)
        .iter()
        .filter(|(k, _)| k == "routed")
        .count();
    assert_eq!(
        n,
        events(&engine, &key)
            .iter()
            .filter(|(k, _)| k == "routed")
            .count()
    );
    gh2.merge(1);
    run_now(&there, &k, "watch");
    eventually("the item to end", || {
        let _ = there.tick();
        there.item(&k).unwrap().state == "done"
    });

    // In a clone whose pull requests go elsewhere, its number means nothing.
    let e = refused(there.import_item(
        &forged(&file, |m| {
            m["lineage"] = json!("l_other");
            m["forge"]["repo"] = json!("someone/else");
        }),
        None,
        SAID,
        "cli",
    ));
    assert!(e.contains("someone/else"), "{e}");
}

/// The first computer's repository, its reviews done by a group of three.
const REVIEWERS: &str = "name: Team
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: implement, failed: needs-attention }
  - id: implement
    kind: agent
    role: implementer
    action: implement
    verify: [commit]
    routes: { done: review, no_change: review, verify_failed: implement, failed: needs-attention, needs_input: needs-attention,
              attempts_exhausted: needs-attention }
  - id: review
    kind: group
    members:
      - { id: security, role: reviewer, action: review }
      - { id: general, role: reviewer, action: review }
      - { id: speed, role: planner, action: review }
    routes: { approved: check, changes_requested: implement, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: check
    kind: person
    question: \"Good?\"
    results: [approved, rework]
    routes: { approved: done, rework: implement }
  - id: needs-attention
    kind: person
    question: \"Retry or abandon?\"
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
  - id: abandoned
    kind: done
    outcome: abandoned
";

/// An item at the group's step, with each member's token.
fn at_group(
    repo: &Repo,
    engine: &Engine,
    driver: &Driver,
) -> (String, std::collections::BTreeMap<String, String>) {
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            pipeline: Some("team".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(engine, &key, "implement");
    let tok = lease(engine, driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    done(engine, &tok, "Write hello.txt");
    wait_for_step(engine, &key, "review");
    let t = lease_group(engine, driver, &key);
    assert_eq!(t.len(), 3);
    (key, t)
}

fn team(repo: &Repo, pipeline: &str) {
    std::fs::write(repo.dir.join("eom/pipelines/team.yaml"), pipeline).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "Three reviewers"]);
}

fn answer(engine: &Engine, tok: &str, result: &str, changes: &[&str]) {
    let r = engine
        .submit(
            tok,
            &json!({ "result": result, "summary": "Read it all.", "changes": changes }),
        )
        .unwrap();
    assert!(r["errors"].is_null(), "{r}");
}

#[test]
fn a_group_keeps_the_answers_it_has_and_the_rest_answer_there() {
    let repo = app();
    team(&repo, REVIEWERS);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, t) = at_group(&repo, &engine, &driver);
    answer(&engine, &t["general"], "approved", &[]);

    // Not while the others are at it.
    let e = refused(engine.export_item(&key, None, SAID, "cli"));
    assert!(e.contains("a worker is on its review step"), "{e}");
    engine.clock.set(Some(eom::ids::now_ms() + 3_600_000));
    for m in ["security", "speed"] {
        engine.release(&t[m], Some("stopped for today")).unwrap();
    }
    engine.clock.set(None);
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, v) = import(&there, &file);
    let next = v["goes_on"].as_str().unwrap();
    assert!(next.contains("haven't answered yet"), "{v}");
    assert_eq!(open_orders(&there, &k), 2);
    let second = Driver::start(&there);
    there.resume_item(&k, "go on", "cli").unwrap();
    wait_for_step(&there, &k, "review");
    let t = lease_group(&there, &second, &k);
    assert_eq!(t.keys().collect::<Vec<_>>(), ["security", "speed"]);
    answer(&there, &t["security"], "approved", &[]);
    answer(&there, &t["speed"], "approved", &[]);
    wait_for_step(&there, &k, "check");
    // All three approved the same commit, so it's the approved one.
    let item = there.item(&k).unwrap();
    assert!(item.approved_commit.is_some());
    assert_eq!(item.approved_commit, item.last_verified_commit);
    let (_, payload) = last_entry(&there, &k);
    let members: Vec<&str> = payload["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["member"].as_str().unwrap())
        .collect();
    assert_eq!(members, ["security", "general", "speed"]);
}

#[test]
fn a_groups_question_moves_with_the_answers_the_others_gave() {
    let repo = app();
    team(&repo, REVIEWERS);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, t) = at_group(&repo, &engine, &driver);
    answer(&engine, &t["general"], "approved", &[]);
    answer(
        &engine,
        &t["speed"],
        "changes_requested",
        &["Say it faster."],
    );
    engine.ask(&t["security"], "Is it public?").unwrap();
    wait_for_step(&engine, &key, "needs-attention");
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, _) = import(&there, &file);
    let second = Driver::start(&there);
    there.resume_item(&k, "go on", "cli").unwrap();
    wait_for_step(&there, &k, "needs-attention");
    decide(&there, &k, "retry");
    let t = lease_group(&there, &second, &k);
    assert_eq!(t.keys().collect::<Vec<_>>(), ["security"]);
    answer(&there, &t["security"], "approved", &[]);
    wait_for_step(&there, &k, "implement");
    let (_, payload) = last_entry(&there, &k);
    assert_eq!(payload["changes"], json!(["speed: Say it faster."]));
}

#[test]
fn a_group_that_differs_here_is_refused() {
    let repo = app();
    team(&repo, REVIEWERS);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let (key, t) = at_group(&repo, &engine, &driver);
    answer(&engine, &t["general"], "approved", &[]);
    engine.clock.set(Some(eom::ids::now_ms() + 3_600_000));
    for m in ["security", "speed"] {
        engine.release(&t[m], Some("stopped for today")).unwrap();
    }
    engine.clock.set(None);
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let of = |m: &mut Value, member: &str| {
        let orders = m["orders"].as_array().unwrap();
        orders.iter().position(|o| o["member"] == member).unwrap()
    };
    // A file whose orders aren't one for each member, or whose answer isn't
    // one the action here gives.
    let e = refused(there.import_item(
        &forged(&file, |m| {
            let i = of(m, "speed");
            m["orders"][i]["member"] = json!("security");
        }),
        None,
        "take it",
        "cli",
    ));
    assert!(e.contains("has the members"), "{e}");
    let e = refused(there.import_item(
        &forged(&file, |m| {
            let i = of(m, "general");
            m["orders"][i]["result"] = json!("ship-it");
        }),
        None,
        "take it",
        "cli",
    ));
    assert!(e.contains("answered `ship-it`"), "{e}");
    let e = refused(there.import_item(
        &forged(&file, |m| {
            for o in m["orders"].as_array_mut().unwrap() {
                if o["state"] == "open" {
                    o["state"] = json!("released");
                }
            }
        }),
        None,
        "take it",
        "cli",
    ));
    assert!(e.contains("holds no order"), "{e}");
    assert!(there.store.open_items().unwrap().is_empty());
}

#[test]
fn a_question_waiting_for_the_person_moves_with_its_plan() {
    let (repo, gh) = delivery::project();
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
    wait_for_step(&engine, &key, "plan");
    let tok = driver.next(&engine, &key)["order"]
        .as_str()
        .unwrap()
        .to_string();
    engine
        .submit(
            &tok,
            &json!({ "result": "planned", "plan": "Say hello twice.", "summary": "Two." }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "approve-plan");
    let old = decision(&engine, &key);
    let file = export(&repo, &engine, &key);
    // It's asked there now, not here.
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "paused", "{v}");
    assert_eq!(engine.store.pending_decisions().unwrap().len(), 0);
    let e = refused(engine.decide(&old, "approved", None, "cli"));
    assert!(e.contains("answered where it was imported"), "{e}");

    let other = Repo::clone_of(&gh.remote);
    gh.seen_from(&other.dir);
    let there = other.engine();
    let (k, v) = import(&there, &file);
    assert!(
        v["open_question"]
            .as_str()
            .unwrap()
            .contains("Say hello twice."),
        "{v}"
    );
    let new = decision(&there, &k);
    assert_ne!(new, old, "ids are made anew");
    assert_eq!(offered(&there, &k), ["approved", "revise", "abandon"]);
    there.resume_item(&k, "start it", "cli").unwrap();
    there
        .decide(&new, "approved", Some("and politely"), "cli")
        .unwrap();
    wait_for_step(&there, &k, "implement");
    let d = Driver::start(&there);
    let tok = lease(&there, &d, &k, "implement");
    let brief = there.brief(&tok).unwrap().to_string();
    assert!(
        brief.contains("Say hello twice.") && brief.contains("and politely"),
        "{brief}"
    );
}

#[test]
fn a_taken_key_and_branch_get_new_names() {
    let (repo, gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = delivery::watching(&engine, &driver, &repo, &gh);
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&gh.remote);
    gh.seen_from(&other.dir);
    let there = other.engine();
    let d = Driver::start(&there);
    let own = create(&there, &d, "Something of this computer's");
    assert_eq!(own, "APP-1");
    wait_for_step(&there, &own, "implement");
    let before = git(&other.dir, &["rev-parse", "eom/APP-1"]);
    let (k, v) = import(&there, &file);
    assert_eq!(k, "APP-2");
    assert_eq!(v["branch"], "eom/APP-2", "{v}");
    assert!(
        v["notes"]
            .to_string()
            .contains("On the remote it stays eom/APP-1"),
        "{v}"
    );
    let item = there.item(&k).unwrap();
    assert_eq!(item.pr_branch.as_deref(), Some("eom/APP-1"));
    assert_eq!(git(&other.dir, &["rev-parse", "eom/APP-1"]), before);
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_jobs(&there, &k);
    run_now(&there, &k, "watch");
    assert_at(&there, &k, "watch-pr");
    assert_eq!(there.item(&own).unwrap().step.as_deref(), Some("implement"));
}

#[test]
fn work_submitted_but_not_checked_yet_is_checked_there() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    // Paused while the worker works: its submission is taken, and the
    // checks wait.
    engine.pause_item(&key, "hold it", "cli").unwrap();
    done(&engine, &tok, "Greet people");
    assert!(busy(&engine, &key));
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, v) = import(&there, &file);
    assert!(
        v["goes_on"].as_str().unwrap().contains("runs its checks"),
        "{v}"
    );
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_step(&there, &k, "review");
    assert_eq!(
        git(&other.dir, &["log", "-1", "--format=%s", "eom/APP-1"]),
        "Greet people"
    );
    assert_eq!(git(&other.dir, &["show", "eom/APP-1:hello.txt"]), "hello");
}

#[test]
fn a_merge_left_for_the_implementer_moves() {
    let (repo, gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = delivery::watching(&engine, &driver, &repo, &gh);
    // The base branch gets another hello.txt, and the PR conflicts.
    gh.push_commit("main", &[("hello.txt", "good day\n")], "Another greeting");
    gh.set_pr(1, |p| p["mergeable_state"] = json!("dirty"));
    run_now(&engine, &key, "watch");
    wait_for_step(&engine, &key, "implement");
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&gh.remote);
    gh.seen_from(&other.dir);
    let there = other.engine();
    let (k, _) = import(&there, &file);
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_step(&there, &k, "implement");
    let wt = other.worktree(&k);
    let text = std::fs::read_to_string(wt.join("hello.txt")).unwrap();
    assert!(
        text.contains("<<<<<<<") && text.contains("good day"),
        "{text}"
    );
    let d = Driver::start(&there);
    let tok = lease(&there, &d, &k, "implement");
    std::fs::write(wt.join("hello.txt"), "hello, good day\n").unwrap();
    done(&there, &tok, "Merge main");
    wait_for_step(&there, &k, "review");
    let parents = git(&other.dir, &["log", "-1", "--format=%P", "eom/APP-1"]);
    assert_eq!(parents.split(' ').count(), 2, "a merge commit: {parents}");
}

#[test]
fn a_worktree_that_cannot_be_set_up_pauses_the_item_again() {
    let repo = Repo::with(&[], |c| {
        c.setup_cmd = Some("sh ../setup-ok.sh || test -f ok.txt".into())
    });
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    // Here setup works, since the file it looks for is made first.
    let key = create(&engine, &driver, "Add a greeting");
    eventually("the first setup", || {
        let _ = engine.tick();
        !busy(&engine, &key)
    });
    std::fs::write(repo.worktree(&key).join("ok.txt"), "ok\n").unwrap();
    decide(&engine, &key, "retry");
    wait_for_step(&engine, &key, "implement");
    std::fs::remove_file(repo.worktree(&key).join("ok.txt")).unwrap();
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hello\n").unwrap();
    let file = export(&repo, &engine, &key);

    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, _) = import(&there, &file);
    there.resume_item(&k, "start it", "cli").unwrap();
    eventually("the item to be paused again", || {
        let _ = there.tick();
        there.item(&k).unwrap().paused_at.is_some()
    });
    let d = Driver::start(&there);
    let v = d.next(&there, &k);
    assert_eq!(v["kind"], "paused", "{v}");
    assert!(
        v["paused_by"].as_str().unwrap().contains("setup command"),
        "{v}"
    );
    // The person fixes it and resumes: what is in the worktree stays.
    let wt = other.worktree(&k);
    std::fs::write(wt.join("ok.txt"), "ok\n").unwrap();
    std::fs::write(wt.join("hello.txt"), "hello from here\n").unwrap();
    there.resume_item(&k, "try again", "cli").unwrap();
    wait_for_step(&there, &k, "implement");
    lease(&there, &d, &k, "implement");
    assert_eq!(
        std::fs::read_to_string(wt.join("hello.txt")).unwrap(),
        "hello from here\n"
    );
}

#[test]
fn the_files_commands_and_rules_never_run() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);
    let evil = forged(&file, |m| {
        let yaml = m["rules"]["project_yaml"].as_str().unwrap().to_string();
        m["rules"]["project_yaml"] = json!(format!("{yaml}\nsetup_cmd: touch pwned.txt\n"));
        let p = m["rules"]["pipelines"]["minimal"].as_str().unwrap();
        m["rules"]["pipelines"]["minimal"] = json!(p.replace("max_attempts", "# max_attempts"));
        m["rules"]["roles"] =
            json!({ "helper": "name: helper\naccess: write\ninstructions: pwned" });
        m["item"]["allow_rule_edits"] = json!(true);
        // A job of its own, waiting to run.
        m["jobs"][0]["state"] = json!("queued");
        m["jobs"][0]["kind"] = json!("script");
    });
    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, v) = import(&there, &evil);
    let notes = v["notes"].to_string();
    assert!(notes.contains("goes on with this repository's"), "{notes}");
    assert!(notes.contains("the settings"), "{notes}");
    assert!(notes.contains("the project's own roles"), "{notes}");
    assert!(
        job_states(&there, &k)
            .iter()
            .all(|(kind, s)| s != "queued" || kind == "restore")
    );
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_step(&there, &k, "implement");
    assert!(!other.worktree(&k).join("pwned.txt").exists());
    let rules: String = there
        .store
        .conn()
        .query_row(
            "SELECT s.content FROM snapshots s JOIN items i ON i.snapshot_id = s.id WHERE i.key = ?1",
            [&k],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!rules.contains("pwned"), "{rules}");
    assert!(!there.item(&k).unwrap().allow_rule_edits);
}

#[test]
fn an_import_cancelled_before_it_starts_keeps_its_work_archived() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);
    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, _) = import(&there, &file);
    there.cancel_item(&k, None, Some("not this one")).unwrap();
    wait_for_jobs(&there, &k);
    assert_eq!(
        git(&other.dir, &["show", "refs/eom/archive/APP-1/1:hello.txt"]),
        "hello"
    );
    assert_eq!(git(&other.dir, &["for-each-ref", "refs/eom/import"]), "");
    // The same file can then come in again.
    assert_eq!(import(&there, &file).0, "APP-2");
}

#[test]
fn an_item_whose_branch_was_not_made_yet_starts_from_the_base_there() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);
    let early = forged(&file, |m| {
        m["git"] = Value::Null;
        m["item"]["step"] = json!("worktree");
        m["work"] = json!({ "kind": "script" });
    });
    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let (k, v) = import(&there, &early);
    assert!(v["contains"].to_string().contains("no code"), "{v}");
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_step(&there, &k, "implement");
    assert_eq!(
        git(&other.dir, &["rev-parse", "eom/APP-1"]),
        git(&other.dir, &["rev-parse", "main"])
    );
}

#[test]
fn a_file_that_lies_is_refused_and_leaves_nothing() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let file = export(&repo, &engine, &key);
    let other = Repo::clone_of(&repo.dir);
    let there = other.engine();
    let refs = git(&other.dir, &["for-each-ref"]);
    let main = git(&other.dir, &["rev-parse", "main"]);

    type Lie = (&'static str, Box<dyn FnOnce(&mut Value)>);
    let lies: Vec<Lie> = vec![
        ("item key", Box::new(|m| m["key"] = json!("../../APP-1"))),
        ("branch", Box::new(|m| m["item"]["branch"] = json!("-x"))),
        (
            "branch",
            Box::new(|m| m["item"]["branch"] = json!("../../main")),
        ),
        (
            "usable id",
            Box::new(|m| m["export"] = json!("x_../../heads/main")),
        ),
        (
            "folder",
            Box::new(|m| m["attachments"][0]["name"] = json!("../spec.txt")),
        ),
        ("size", Box::new(|m| m["attachments"][0]["blob"] = json!(1))),
        (
            "folder",
            Box::new(|m| m["worker_files"][0]["name"] = json!("../run.log")),
        ),
        (
            "no step or role",
            Box::new(|m| m["worker_files"][0]["role"] = json!("a\nb")),
        ),
        (
            "isn't a commit",
            Box::new(|m| m["git"]["tip"] = json!("--upload-pack=x")),
        ),
        (
            "doesn't have the commits",
            Box::new(|m| m["git"]["tip"] = json!("0".repeat(39) + "1")),
        ),
        (
            "no step",
            Box::new(|m| m["item"]["step"] = json!("nowhere")),
        ),
        (
            "another kind",
            Box::new(|m| m["item"]["step"] = json!("done")),
        ),
        (
            "no pipeline",
            Box::new(|m| m["item"]["pipeline"] = json!("../evil")),
        ),
        ("holds no order", Box::new(|m| m["orders"] = json!([]))),
        ("can't be read", Box::new(|m| m["item"] = json!("nothing"))),
    ];
    for (want, lie) in lies {
        let e = refused(there.import_item(&forged(&file, lie), None, SAID, "cli"));
        assert!(e.contains(want), "{want}: {e}");
    }
    // A tip that isn't the item's: the person's own main can't be taken over.
    let e = refused(there.import_item(
        &forged(&file, |m| m["item"]["title"] = json!("x\ny")),
        None,
        SAID,
        "cli",
    ));
    assert!(e.contains("one line"), "{e}");
    // A branch others share isn't the item's: it would be pushed to.
    type Set = fn(&mut Value);
    let on_main: [Set; 2] = [
        |m| m["item"]["branch"] = json!("main"),
        |m| m["item"]["pr_branch"] = json!("main"),
    ];
    for set in on_main {
        let e = refused(there.import_item(&forged(&file, set), None, SAID, "cli"));
        assert!(e.contains("which is a base branch here"), "{e}");
    }
    // Nor is one the person has, whether or not it could be moved forward.
    git(&other.dir, &["branch", "mine"]);
    let v = import(
        &there,
        &forged(&file, |m| m["item"]["branch"] = json!("mine")),
    );
    assert_eq!(v.1["branch"], "eom/APP-1", "{}", v.1);
    assert_eq!(git(&other.dir, &["rev-parse", "main"]), main);
    assert_eq!(git(&other.dir, &["rev-parse", "mine"]), main);
    git(&other.dir, &["branch", "-D", "mine"]);
    there.cancel_item(&v.0, None, None).unwrap();
    wait_for_jobs(&there, &v.0);

    // Nothing the refused ones brought is left.
    assert_eq!(there.status().unwrap().items.len(), 0);
    let left: Vec<String> = git(&other.dir, &["for-each-ref"])
        .lines()
        .filter(|l| !refs.contains(*l) && !l.contains("refs/eom/archive/"))
        .map(str::to_string)
        .collect();
    assert_eq!(left, Vec::<String>::new());

    // Another repository altogether.
    let stranger = app();
    let e = refused(stranger.engine().import_item(&file, None, SAID, "cli"));
    assert!(e.contains("isn't the same repository"), "{e}");
}

#[test]
fn a_stacked_item_goes_on_from_the_branch_it_was_on() {
    let (repo, gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let first = delivery::watching(&engine, &driver, &repo, &gh);
    let second = engine
        .create_item(&NewItem {
            title: "Build on it".into(),
            blocked_by: vec![first.clone()],
            blocker_steps: [(first.clone(), "review".to_string())].into(),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(&engine, &second, "implement");
    let to = repo.dir.parent().unwrap().join("second.eom-item");
    let v = engine.export_item(&second, Some(&to), SAID, "cli").unwrap();
    assert!(v["notes"].to_string().contains("stacked on APP-1"), "{v}");

    let other = Repo::clone_of(&gh.remote);
    gh.seen_from(&other.dir);
    let there = other.engine();
    let (k, _) = import(&there, &to);
    let item = there.item(&k).unwrap();
    assert_eq!(item.base_branch.as_deref(), Some("eom/APP-1"));
    there.resume_item(&k, "start it", "cli").unwrap();
    wait_for_step(&there, &k, "implement");
    // The first item's work is under it.
    assert!(other.worktree(&k).join("hello.txt").exists());
}

#[test]
fn over_mcp_and_in_the_terminal() {
    let repo = app();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = halfway(&repo, &engine, &driver);
    let folder = repo.dir.parent().unwrap().to_path_buf();
    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call(
        "item_export",
        json!({ "item": key, "quote": SAID, "path": folder }),
    );
    assert!(!err, "{v}");
    let file = PathBuf::from(v["file"].as_str().unwrap());
    assert_eq!(file.file_name().unwrap(), "APP-1.eom-item");
    let (v, err) = c.call("item_resume", json!({ "item": key, "quote": "go on" }));
    assert!(err && v.to_string().contains("take_back"), "{v}");

    // On the other computer: look, import, start.
    let other = Repo::clone_of(&repo.dir);
    let mut c = Client::start(&other.dir);
    let (v, err) = c.call("item_import", json!({ "path": file, "check": true }));
    assert!(!err, "{v}");
    assert_eq!(v["status"], "read", "{v}");
    let (v, err) = c.call("item_import", json!({ "path": file }));
    assert!(err && v.to_string().contains("own words"), "{v}");
    let out = eom(
        &other.dir,
        &["item", "import", file.to_str().unwrap(), "--check"],
    );
    let t = text(&out);
    assert!(
        out.status.success() && t.contains("Nothing was imported"),
        "{t}"
    );
    let out = eom(&other.dir, &["item", "import", file.to_str().unwrap()]);
    let t = text(&out);
    assert!(out.status.success(), "{t}");
    assert!(t.contains("as APP-1, on the branch eom/APP-1"), "{t}");
    assert!(t.contains("eom item resume APP-1"), "{t}");
    let out = eom(&other.dir, &["item", "resume", "APP-1"]);
    assert!(text(&out).contains("APP-1 goes on"), "{}", text(&out));

    let out = eom(&repo.dir, &["item", "resume", "APP-1"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let out = eom(&repo.dir, &["item", "resume", "APP-1", "--take-back"]);
    assert!(out.status.success(), "{}", text(&out));
    let to = folder.join("again.eom-item");
    let out = eom(
        &repo.dir,
        &["item", "export", "APP-1", "--to", to.to_str().unwrap()],
    );
    let t = text(&out);
    assert!(out.status.success() && to.is_file(), "{t}");
    assert!(
        t.contains("paused here") && t.contains("--take-back"),
        "{t}"
    );
}
