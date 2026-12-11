//! Slice 4: commits and verification. The proofs from docs/slices.md: a Node
//! project whose `node_modules` isn't committed passes, and a second item's
//! fresh verify checkout runs setup; a `verify_failed` loop ends at
//! `attempts_exhausted`; a stray commit on the branch tip is archived at
//! `done`; a worker that rewrites the worktree's `.git` file is caught.

mod common;

use std::path::Path;
use std::process::{Child, Command};

use serde_json::{Value, json};

use common::*;
use eom::engine::{Engine, NewItem};
use eom::orders::{Host, NextOpts};
use eom::proc;

/// A stand-in for the agent session, so EO Mini has a live driver.
struct Driver {
    id: String,
    session: Child,
}

impl Driver {
    fn start(engine: &Engine) -> Driver {
        let session = Command::new("sleep").arg("600").spawn().unwrap();
        let info = proc::info(session.id()).expect("the fake session's process");
        let id = engine.register_driver(Some(&info)).unwrap();
        Driver { id, session }
    }

    fn next(&self, engine: &Engine, item: &str) -> Value {
        engine
            .next(
                &self.id,
                &NextOpts {
                    item: Some(item),
                    force: false,
                    host: Host::ClaudeCode,
                },
            )
            .unwrap()
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.session.kill();
        let _ = self.session.wait();
    }
}

/// A small Node-like project: dependencies are installed into an ignored
/// `node_modules` by the setup command, and the tests need them. Every setup
/// run is logged in the repository's git folder, as `<verify?>:<item>`.
const SETUP: &str = r#"mkdir -p node_modules/dep
echo "module.exports = 1" > node_modules/dep/index.js
echo "${EOM_VERIFY:-0}:$EOM_ITEM" >> "$(git rev-parse --git-common-dir)/setup.log"
"#;
const TEST: &str = r#"test -f node_modules/dep/index.js || { echo "node_modules is missing"; exit 1; }
if [ -e FAIL ]; then echo "the FAIL file is present"; exit 1; fi
echo "all good"
"#;

fn node_project() -> Repo {
    Repo::with(
        &[
            ("package.json", "{ \"name\": \"app\" }\n"),
            ("package-lock.json", "{ \"lockfileVersion\": 3 }\n"),
            (".gitignore", "node_modules/\n"),
            ("setup.sh", SETUP),
            ("test.sh", TEST),
        ],
        |c| {
            c.setup_cmd = Some("sh setup.sh".into());
            c.test_cmd = Some("sh test.sh".into());
            c.verify.keep = vec!["node_modules".into()];
            c.verify.setup_inputs = vec!["package-lock.json".into()];
        },
    )
}

fn setup_log(repo: &Repo) -> Vec<String> {
    std::fs::read_to_string(repo.dir.join(".git/setup.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn create(engine: &Engine, driver: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// Ticks until the item's jobs are over and it's on `want`.
fn busy(engine: &Engine, key: &str) -> bool {
    engine
        .detail(key)
        .unwrap()
        .jobs
        .iter()
        .any(|j| j.kind != "release" && (j.state == "running" || j.state == "queued"))
}

fn wait_for_step(engine: &Engine, key: &str, want: &str) {
    eventually(&format!("{key} at {want}"), || {
        let _ = engine.tick();
        !busy(engine, key) && step(engine, key).as_deref() == Some(want)
    });
}

/// Ticks until the item's jobs, cleanup included, have all finished.
fn wait_for_jobs(engine: &Engine, key: &str) {
    eventually(&format!("{key}'s jobs"), || {
        let _ = engine.tick();
        !busy(engine, key)
    });
}

/// Leases the next order and checks it's for `key` at `step`.
fn lease(engine: &Engine, driver: &Driver, key: &str, step: &str) -> String {
    let v = driver.next(engine, key);
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["item"], key, "{v}");
    assert_eq!(v["step"], step, "{v}");
    v["order"].as_str().unwrap().to_string()
}

fn done(engine: &Engine, tok: &str, message: &str) -> Value {
    engine
        .submit(tok, &json!({ "result": "done", "commit_message": message }))
        .unwrap()
}

fn last_entry(engine: &Engine, key: &str) -> (String, Value) {
    let item = engine.item(key).unwrap();
    engine
        .store
        .conn()
        .query_row(
            "SELECT kind, payload FROM entries WHERE item_id = (SELECT id FROM items WHERE key = ?1)
             ORDER BY id DESC LIMIT 1",
            [&item.key],
            |r| {
                let p: String = r.get(1)?;
                Ok((r.get(0)?, serde_json::from_str(&p).unwrap()))
            },
        )
        .unwrap()
}

#[test]
fn a_node_project_passes_and_each_verify_checkout_sets_itself_up() {
    let repo = node_project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let a = create(&engine, &driver, "Add a greeting");
    wait_for_step(&engine, &a, "implement");
    let wt = repo.worktree(&a);
    assert!(
        wt.join("node_modules/dep/index.js").is_file(),
        "the worktree's setup ran"
    );

    let tok = lease(&engine, &driver, &a, "implement");
    std::fs::write(wt.join("greeting.js"), "module.exports = 'hi';\n").unwrap();
    let s = done(&engine, &tok, "Add a greeting");
    assert_eq!(s["status"], "verifying", "{s}");
    // A second submit of the same answer is the same answer.
    let again = done(&engine, &tok, "Add a greeting");
    assert_eq!(again["repeat"], true, "{again}");
    wait_for_step(&engine, &a, "review");

    let item = engine.item(&a).unwrap();
    let commit = item.last_verified_commit.clone().unwrap();
    let files = git(&wt, &["ls-tree", "-r", "--name-only", &commit]);
    assert!(files.contains("greeting.js"), "{files}");
    assert!(!files.contains("node_modules"), "{files}");
    let (kind, payload) = last_entry(&engine, &a);
    assert_eq!(kind, "handoff");
    assert_eq!(payload["verification"]["new_files"], json!(["greeting.js"]));
    let tests = payload["verification"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "tests")
        .unwrap()
        .clone();
    assert_eq!(tests["ok"], true, "{payload}");
    let verify_runs = |key: &str| {
        setup_log(&repo)
            .iter()
            .filter(|l| *l == &format!("1:{key}"))
            .count()
    };
    assert_eq!(verify_runs(&a), 1, "{:?}", setup_log(&repo));
    let (checkout, _) = engine.verify_paths(&a);
    assert!(checkout.join("node_modules/dep/index.js").is_file());

    // Back to implement: the same checkout keeps node_modules and skips setup.
    let tok = lease(&engine, &driver, &a, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "More.", "changes": ["Say hello"] }),
        )
        .unwrap();
    let tok = lease(&engine, &driver, &a, "implement");
    std::fs::write(wt.join("greeting.js"), "module.exports = 'hello';\n").unwrap();
    done(&engine, &tok, "Say hello");
    wait_for_step(&engine, &a, "review");
    assert_eq!(verify_runs(&a), 1, "{:?}", setup_log(&repo));
    assert_ne!(
        engine.item(&a).unwrap().last_verified_commit.unwrap(),
        commit
    );

    // A change to the lockfile sets the checkout up again.
    let tok = lease(&engine, &driver, &a, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "Deps.", "changes": ["Bump"] }),
        )
        .unwrap();
    let tok = lease(&engine, &driver, &a, "implement");
    std::fs::write(
        wt.join("package-lock.json"),
        "{ \"lockfileVersion\": 3, \"x\": 1 }\n",
    )
    .unwrap();
    done(&engine, &tok, "Bump the lockfile");
    wait_for_step(&engine, &a, "review");
    assert_eq!(verify_runs(&a), 2, "{:?}", setup_log(&repo));

    // A second item gets its own, fresh checkout, which runs setup.
    let b = create(&engine, &driver, "Another one");
    wait_for_step(&engine, &b, "implement");
    let tok = lease(&engine, &driver, &b, "implement");
    std::fs::write(repo.worktree(&b).join("b.js"), "1\n").unwrap();
    done(&engine, &tok, "Add b");
    wait_for_step(&engine, &b, "review");
    assert_eq!(verify_runs(&b), 1, "{:?}", setup_log(&repo));
    assert_ne!(engine.verify_paths(&a).0, engine.verify_paths(&b).0);

    // Approving ends the item; the verify checkout goes with the worktree.
    let tok = lease(&engine, &driver, &a, "review");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Good." }))
        .unwrap();
    eventually("the cleanup", || {
        let _ = engine.tick();
        !wt.exists() && !checkout.exists()
    });
    wait_for_jobs(&engine, &a);
}

#[test]
fn a_verify_failed_loop_ends_at_attempts_exhausted() {
    let repo = node_project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Break the build");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    // A no_change answer on the first lap is refused: there's nothing to stand.
    let tok = lease(&engine, &driver, &key, "implement");
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "no_change", "reason": "Looks fine." }),
        )
        .unwrap();
    assert_eq!(r["status"], "refused", "{r}");
    assert!(r["why"].as_str().unwrap().contains("call ask"), "{r}");

    std::fs::write(wt.join("FAIL"), "x\n").unwrap();
    done(&engine, &tok, "Add FAIL");
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "verify_failed", "{payload}");
    let failed_commit = payload["verification"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(engine.item(&key).unwrap().last_verified_commit.is_none());

    // The next worker hears why, and what the worktree holds.
    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("the FAIL file is present"), "{why}");
    let instructions = b["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("Unverified commits"),
        "{instructions}"
    );
    assert!(instructions.contains("Add FAIL"), "{instructions}");
    // no_change is refused while unverified work sits in the worktree.
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "no_change", "reason": "It was fine." }),
        )
        .unwrap();
    assert_eq!(r["status"], "refused", "{r}");
    assert!(r["why"].as_str().unwrap().contains("unverified"), "{r}");

    // Submitting the same broken work twice more runs out of attempts.
    done(&engine, &tok, "Still FAIL");
    wait_for_step(&engine, &key, "implement");
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        failed_commit,
        "nothing new to commit"
    );
    let tok = lease(&engine, &driver, &key, "implement");
    done(&engine, &tok, "Still FAIL");
    wait_for_step(&engine, &key, "needs-attention");
    let (_, payload) = last_entry(&engine, &key);
    assert_eq!(payload["last_result"], "verify_failed", "{payload}");
    let log = text(&eom(&repo.dir, &["log", &key]));
    assert!(log.contains("attempts_exhausted"), "{log}");

    // The person hears why the item stopped, not just the choices.
    let d = engine
        .store
        .pending_decisions()
        .unwrap()
        .into_iter()
        .find(|d| d.item == key)
        .expect("a pending decision");
    assert!(
        d.question.contains("implement ran 3 times"),
        "{}",
        d.question
    );
    assert!(d.question.contains("tests:"), "{}", d.question);

    // After a retry, the next worker hears it too.
    engine
        .decide(&d.id, "retry", Some("Try once more"), "cli")
        .unwrap();
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let why = engine.brief(&tok).unwrap()["why_here"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("implement ran 3 times"), "{why}");
    assert!(why.contains("Try once more"), "{why}");
    let instructions = engine.brief(&tok).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!instructions.contains("git reset"), "{instructions}");

    // Putting the files back by hand on the first lap leaves nothing to stand.
    std::fs::remove_file(wt.join("FAIL")).unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "Remove FAIL"]);
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "no_change", "reason": "Back as it was." }),
        )
        .unwrap();
    assert_eq!(r["status"], "refused", "{r}");
    assert!(r["why"].as_str().unwrap().contains("call ask"), "{r}");

    // The person's answer still reaches the worker a lap later.
    done(&engine, &tok, "Nothing left");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    let why = engine.brief(&tok).unwrap()["why_here"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(why.contains("still applies: Try once more"), "{why}");
}

#[test]
fn work_put_back_by_hand_can_end_as_no_change() {
    let repo = node_project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Put it back");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    // A first lap that passes, then a reviewer who wants more.
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("a.js"), "1\n").unwrap();
    done(&engine, &tok, "Add a");
    wait_for_step(&engine, &key, "review");
    let verified = engine.item(&key).unwrap().last_verified_commit.unwrap();
    let tok = lease(&engine, &driver, &key, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "Hm.", "changes": ["Try something"] }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "implement");

    // The second lap breaks the tests; its commit stays in the worktree.
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("FAIL"), "x\n").unwrap();
    done(&engine, &tok, "Add FAIL");
    wait_for_step(&engine, &key, "implement");
    assert_ne!(git(&wt, &["rev-parse", "HEAD"]), verified);

    // The brief says how to undo it without git reset, which workers don't run.
    let tok = lease(&engine, &driver, &key, "implement");
    let instructions = engine.brief(&tok).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!instructions.contains("git reset"), "{instructions}");
    assert!(instructions.contains("submit no_change"), "{instructions}");

    // Half undone is still work beyond the verified commit.
    std::fs::write(wt.join("FAIL"), "y\n").unwrap();
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "no_change", "reason": "Not yet." }),
        )
        .unwrap();
    assert_eq!(r["status"], "refused", "{r}");
    assert!(!r["why"].as_str().unwrap().contains("git reset"), "{r}");

    // Put back by hand, it's taken, and the empty commits are dropped.
    std::fs::remove_file(wt.join("FAIL")).unwrap();
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "no_change", "reason": "The first version stands." }),
        )
        .unwrap();
    assert_ne!(r["status"], "refused", "{r}");
    wait_for_step(&engine, &key, "review");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), verified);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

#[test]
fn a_stray_commit_on_the_branch_tip_is_archived_at_done() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Stray");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    done(&engine, &tok, "Add a");
    wait_for_step(&engine, &key, "review");
    let verified = engine.item(&key).unwrap().last_verified_commit.unwrap();

    // Someone commits on the branch after the work was verified.
    std::fs::write(wt.join("stray.txt"), "stray\n").unwrap();
    git(&wt, &["add", "stray.txt"]);
    git(&wt, &["commit", "-q", "-m", "stray"]);
    let stray = git(&wt, &["rev-parse", "HEAD"]);

    let tok = lease(&engine, &driver, &key, "review");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Good." }))
        .unwrap();
    wait_for_jobs(&engine, &key);
    assert!(!wt.exists(), "the worktree is removed");
    let branch = format!("refs/heads/eom/{key}");
    assert_eq!(git(&repo.dir, &["rev-parse", &branch]), verified);
    let archive = git(
        &repo.dir,
        &["rev-parse", &format!("refs/eom/archive/{key}/1^1")],
    );
    assert_eq!(archive, stray, "the stray commit is kept in the archive");
    let log = text(&eom(&repo.dir, &["log", &key]));
    assert!(log.contains("moved_back"), "{log}");
}

#[test]
fn a_worker_that_rewrites_the_git_file_is_caught() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Rewrite");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);
    let before = git(&repo.dir, &["rev-parse", &format!("refs/heads/eom/{key}")]);

    let elsewhere = tempfile::tempdir().unwrap();
    git(elsewhere.path(), &["init", "-q"]);
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", elsewhere.path().join(".git").display()),
    )
    .unwrap();
    done(&engine, &tok, "Add a");
    wait_for_step(&engine, &key, "needs-attention");
    let (_, payload) = last_entry(&engine, &key);
    let comment = payload["comment"].as_str().unwrap_or_default();
    assert!(comment.contains(".git"), "{payload}");
    assert_eq!(
        git(&repo.dir, &["rev-parse", &format!("refs/heads/eom/{key}")]),
        before,
        "nothing was committed"
    );
}

#[test]
fn conflict_markers_and_rule_edits_send_the_work_back() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Markers");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);
    let before = git(&wt, &["rev-parse", "HEAD"]);

    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(
        wt.join("README.md"),
        "<<<<<<< ours\napp\n=======\nmine\n>>>>>>> theirs\n",
    )
    .unwrap();
    done(&engine, &tok, "Resolve");
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "verify_failed");
    assert!(
        payload["comment"].as_str().unwrap().contains("README.md:1"),
        "{payload}"
    );
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        before,
        "nothing committed"
    );

    // Fix the markers but change EO Mini's rules on the way.
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("README.md"), "app, resolved\n").unwrap();
    let pipeline = wt.join("eom/pipelines/minimal.yaml");
    let text_before = std::fs::read_to_string(&pipeline).unwrap();
    std::fs::write(&pipeline, format!("{text_before}\n# changed\n")).unwrap();
    std::fs::write(wt.join("CLAUDE.md"), "be bold\n").unwrap();
    done(&engine, &tok, "Resolve and tweak");
    wait_for_step(&engine, &key, "implement");
    let log = text(&eom(&repo.dir, &["log", &key]));
    assert!(log.contains("no-rule-edits"), "{log}");
    let commit = git(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(commit, before, "the commit stays as a leftover");
    assert!(
        Path::new(&wt).join("CLAUDE.md").is_file(),
        "the worktree is left as it was"
    );
}
