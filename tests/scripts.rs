//! Project scripts. Slice 5.1: the validator checks a manifest with its
//! program, an item's rules keep the committed copy of a script while the
//! working tree changes, and an item refuses to start on a script that isn't
//! committed. Slice 5.2: a job runs the item's copy of the script, outside
//! the sandbox, with its declared secrets and time limit; an answer it
//! doesn't declare, a crash and a timeout are `failed`; a watch script gets
//! its state back.

mod common;

use std::io::Write;

use common::work::*;
use common::*;
use eom::engine::NewItem;

const LINTED: &str = "name: Linted
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: lint, failed: needs-attention }
  - id: lint
    kind: script
    run: lint
    routes: { clean: look, dirty: look, failed: needs-attention }
  - id: look
    kind: person
    question: \"Keep the item, or abandon it?\"
    results: [keep, abandon]
    routes: { keep: done, abandon: abandoned }
  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
    cleanup: [worktree]
  - id: abandoned
    kind: done
    outcome: abandoned
    cleanup: [worktree, branch]
";

const LINT_YAML: &str = "summary: Runs the linter on the item's worktree.
results: [clean, dirty]
time_limit: 2m
";

const LINT_V1: &str = "#!/bin/sh\necho v1\n";
const LINT_V2: &str = "#!/bin/sh\necho v2\n";

fn write(repo: &Repo, path: &str, body: &str) {
    let p = repo.dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn item(title: &str) -> NewItem {
    NewItem {
        title: title.into(),
        body: String::new(),
        pipeline: Some("linted".into()),
        request_id: None,
        blocked_by: vec![],
        driver_id: None,
        repo: None,
        ..NewItem::default()
    }
}

#[test]
fn eom_validate_checks_manifests_and_the_steps_that_run_them() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);

    // A step that runs a script with no manifest names the missing file.
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    let t = text(&out);
    assert!(t.contains("unknown-script"), "{t}");
    assert!(t.contains("eom/scripts/lint.yaml"), "{t}");

    // A manifest whose program is missing is reported against the manifest.
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("script-program"), "{}", text(&out));

    // With its program it's clean.
    write(&repo, "eom/scripts/lint", LINT_V1);
    let out = eom(&repo.dir, &["validate"]);
    assert!(out.status.success(), "{}", text(&out));

    // A result the pipeline doesn't route is an error.
    write(
        &repo,
        "eom/scripts/lint.yaml",
        "results: [clean, dirty, skipped]\n",
    );
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    let t = text(&out);
    assert!(
        t.contains("unrouted-result") && t.contains("skipped"),
        "{t}"
    );
}

#[test]
fn an_item_refuses_a_script_that_isnt_committed() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);
    git(&repo.dir, &["add", "eom/pipelines"]);
    git(&repo.dir, &["commit", "-q", "-m", "linted"]);
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    write(&repo, "eom/scripts/lint", LINT_V1);

    let engine = repo.engine();
    let err = engine.create_item(&item("Lint")).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("lint") && msg.contains("commit"), "{msg}");

    // `eom script list` says the same.
    let out = eom(&repo.dir, &["script", "list"]);
    assert!(out.status.success(), "{}", text(&out));
    let t = text(&out);
    assert!(t.contains("lint (script step)"), "{t}");
    assert!(t.contains("Not committed on main"), "{t}");

    // Once committed, the script is known and the item is made.
    git(&repo.dir, &["add", "eom/scripts"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);
    let out = eom(&repo.dir, &["script", "list"]);
    assert!(
        text(&out).contains("Committed on main at"),
        "{}",
        text(&out)
    );
    engine.create_item(&item("Lint")).unwrap();
}

#[test]
fn rules_keep_the_committed_script_while_the_working_tree_changes() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    write(&repo, "eom/scripts/lint", LINT_V1);
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);
    let head = git(&repo.dir, &["rev-parse", "HEAD"]);
    let head = head.trim();

    // The working tree's program changes but isn't committed.
    write(&repo, "eom/scripts/lint", LINT_V2);

    let g = eom::git::Repo::discover(&repo.dir).unwrap();
    let rules = eom::snapshot::take(&g, &repo.dir.join("eom"), Some(head)).unwrap();
    let kept = &rules.custom_scripts["lint"];
    assert_eq!(kept.content, LINT_V1);
    assert_eq!(kept.program, "lint");
    assert_eq!(kept.manifest, LINT_YAML);
    assert_eq!(kept.hash, eom::custom::hash(LINT_YAML, "lint", LINT_V1));

    // `eom script list` and `eom doctor` both say the working tree changed.
    let t = text(&eom(&repo.dir, &["script", "list"]));
    assert!(t.contains("Changed since main's commit"), "{t}");
    let t = text(&eom(&repo.dir, &["doctor"]));
    assert!(
        t.contains("Script lint has changed since main's commit"),
        "{t}"
    );
}

#[test]
fn doctor_reports_missing_tools_and_secrets() {
    let repo = Repo::new(&[]);
    write(
        &repo,
        "eom/scripts/deploy.yaml",
        "results: [deployed]\nneeds: [eom-no-such-tool]\nsecrets: [DEPLOY_TOKEN]\n",
    );
    write(&repo, "eom/scripts/deploy", LINT_V1);
    let t = text(&eom(&repo.dir, &["doctor"]));
    assert!(t.contains("needs `eom-no-such-tool`"), "{t}");
    assert!(t.contains("DEPLOY_TOKEN"), "{t}");
    assert!(t.contains("isn't committed on main"), "{t}");
}

// ------------------------------------------------------------------ 5.2

/// A repository with `linted.yaml` and the `lint` script committed.
fn linted(manifest: &str, program: &str) -> Repo {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);
    write(&repo, "eom/scripts/lint.yaml", manifest);
    write(&repo, "eom/scripts/lint", program);
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);
    repo
}

/// What the item's last job of `kind` answered, from its events.
fn finished(engine: &eom::engine::Engine, key: &str) -> serde_json::Value {
    events(engine, key)
        .into_iter()
        .rev()
        .find(|(k, d)| k == "job_finished" && d["kind"] == "script")
        .map(|(_, d)| d)
        .expect("a finished script job")
}

const LINT_INPUT: &str =
    "#!/bin/sh\ncat > .lint-input.json\necho '{\"result\": \"dirty\", \"comment\": \"v1 ran\"}'\n";

#[test]
fn a_script_step_runs_the_items_copy_in_its_worktree() {
    let repo = linted(LINT_YAML, LINT_INPUT);
    let engine = repo.engine();
    let key = engine.create_item(&item("Lint it")).unwrap().key;

    // A change committed after the item started doesn't reach it.
    write(
        &repo,
        "eom/scripts/lint",
        "#!/bin/sh\necho '{\"result\": \"clean\", \"comment\": \"v2 ran\"}'\n",
    );
    git(&repo.dir, &["commit", "-qam", "lint v2"]);

    wait_for_step(&engine, &key, "look");
    let f = finished(&engine, &key);
    assert_eq!(f["result"], "dirty", "{f}");
    assert_eq!(f["comment"], "v1 ran", "{f}");

    // It ran in the worktree, with the documented input.
    let input: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo.worktree(&key).join(".lint-input.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(input["script"], "lint");
    assert_eq!(input["step"], "lint");
    assert_eq!(input["item"]["key"], key.as_str());
    assert_eq!(input["item"]["title"], "Lint it");
    assert_eq!(input["base_branch"], "main");
    assert_eq!(input["branch"], format!("eom/{key}"));
    assert!(input["base_commit"].is_string(), "{input}");

    // `eom log` shows which copy ran.
    let hash = eom::custom::hash(LINT_YAML, "lint", LINT_INPUT);
    let queued = events(&engine, &key)
        .into_iter()
        .find(|(k, d)| k == "job_queued" && d["script"] == "lint")
        .unwrap()
        .1;
    assert_eq!(queued["hash"], &hash[..12], "{queued}");
    let log = text(&eom(&repo.dir, &["log", &key]));
    assert!(log.contains(&hash[..12]), "{log}");
}

#[test]
fn undeclared_answers_crashes_and_timeouts_are_failed() {
    for (program, manifest, want) in [
        (
            "#!/bin/sh\necho '{\"result\": \"maybe\"}'\n",
            LINT_YAML,
            "doesn't declare",
        ),
        (
            "#!/bin/sh\necho 'lint broke' >&2\nexit 3\n",
            LINT_YAML,
            "lint broke",
        ),
        (
            "#!/bin/sh\nsleep 30\n",
            "results: [clean, dirty]\ntime_limit: 1s\n",
            "limit",
        ),
        // A declared answer from a script that then fails doesn't count.
        (
            "#!/bin/sh\necho '{\"result\": \"clean\"}'\nexit 2\n",
            LINT_YAML,
            "exited with status 2 after answering `clean`",
        ),
        // Nor does more output than an answer can be.
        (
            "#!/bin/sh\nyes x | head -c 3000000\n",
            LINT_YAML,
            "more than 1 MiB on stdout",
        ),
    ] {
        let repo = linted(manifest, program);
        let engine = repo.engine();
        let key = engine.create_item(&item("Lint it")).unwrap().key;
        wait_for_step(&engine, &key, "needs-attention");
        let f = finished(&engine, &key);
        assert_eq!(f["result"], "failed", "{f}");
        assert!(
            f["comment"].as_str().unwrap_or_default().contains(want),
            "{want}: {f}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_script_stopped_by_a_signal_is_failed_and_says_so() {
    let repo = linted(
        LINT_YAML,
        "#!/bin/sh\necho '{\"result\": \"clean\"}'\nkill -9 $$\n",
    );
    let engine = repo.engine();
    let key = engine.create_item(&item("Lint it")).unwrap().key;
    wait_for_step(&engine, &key, "needs-attention");
    let f = finished(&engine, &key);
    assert_eq!(f["result"], "failed", "{f}");
    assert!(
        f["comment"]
            .as_str()
            .unwrap_or_default()
            .contains("stopped by signal 9"),
        "{f}"
    );
    assert_eq!(f["cause"], "exit", "{f}");
}

/// Everything a timed-out script started stops with it, before its item
/// moves on, so nothing it left behind races the cleanup.
#[cfg(unix)]
#[test]
fn a_timed_out_script_is_stopped_with_everything_it_started() {
    let repo = linted(
        "results: [clean, dirty]\ntime_limit: 1s\n",
        "#!/bin/sh\nsleep 600 &\necho $! > .bg-pid\nsh -c 'sleep 600' &\necho $! > .bg-pid2\nsleep 600\n",
    );
    let engine = repo.engine();
    let key = engine.create_item(&item("Lint it")).unwrap().key;
    wait_for_step(&engine, &key, "needs-attention");
    let f = finished(&engine, &key);
    let evs: String = events(&engine, &key).iter().map(|(k, d)| format!("{k} {d}\n")).collect();
    assert_eq!(f["cause"], "timeout", "PROBE {}\nEVENTS {evs}", f["comment"].as_str().unwrap_or_default());
    for file in [".bg-pid", ".bg-pid2"] {
        let pid: u32 = std::fs::read_to_string(repo.worktree(&key).join(file))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!eom::proc::alive(pid, None), "{file}: {pid} still runs");
    }
}

/// `LINTED` without a worktree: its first job is the script's, run in the
/// repository.
#[cfg(unix)]
const LINT_FIRST: &str = "name: Linted
steps:
  - id: lint
    kind: script
    run: lint
    routes: { clean: done, dirty: done, failed: needs-attention }
  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
  - id: abandoned
    kind: done
    outcome: abandoned
";

/// Freezes one of its own processes, says so, and runs into its time limit.
/// It ignores a hang-up itself, so the only thing that could stop it before
/// the limit is its runner going.
#[cfg(unix)]
const FROZEN: &str = "#!/bin/sh
trap '' HUP
sleep 600 &
until ps -o stat= -p $! | grep -q T; do kill -STOP $!; sleep 0.1; done
touch .frozen
sleep 600
";

/// Not a test of its own: in a process of its own it creates the item for
/// `a_runner_outlives_the_process_that_started_it`, which starts the item's
/// script job, and ends once that script has frozen a process.
#[cfg(unix)]
#[test]
fn starts_a_job_and_goes() {
    let Some(dir) = std::env::var_os("EOM_TEST_STARTS_A_JOB_IN") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let eom::project::Found::Project(project) = eom::project::Project::find(&dir) else {
        panic!("not a project");
    };
    let engine = eom::engine::Engine::open(*project, eom_bin()).unwrap();
    engine.create_item(&item("Lint it")).unwrap();
    eventually("the script to freeze a process", || {
        dir.join(".frozen").exists()
    });
}

/// Stopping a script at its time limit freezes its processes, which are in
/// the runner's process group. When the process that started the runner ends
/// just then, the system hangs that group up (SIGHUP), and that must not end
/// the runner before it has recorded the timeout.
#[cfg(unix)]
#[test]
fn a_runner_outlives_the_process_that_started_it() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINT_FIRST);
    write(
        &repo,
        "eom/scripts/lint.yaml",
        "results: [clean, dirty]\ntime_limit: 4s\n",
    );
    write(&repo, "eom/scripts/lint", FROZEN);
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);

    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "starts_a_job_and_goes", "--nocapture"])
        .env("EOM_TEST_STARTS_A_JOB_IN", &repo.dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));

    let engine = repo.engine();
    wait_for_step(&engine, "APP-1", "needs-attention");
    let f = finished(&engine, "APP-1");
    assert_eq!(f["cause"], "timeout", "PROBE {}", f["comment"].as_str().unwrap_or_default());
}

/// Reads the token from the input and answers with it in its comment.
const ECHO_TOKEN: &str = r#"#!/bin/sh
input=$(cat)
tok=$(printf '%s' "$input" | sed 's/.*"LINT_TOKEN":"\([^"]*\)".*/\1/')
printf '{"result": "clean", "comment": "token %s"}\n' "$tok"
"#;

#[test]
fn a_declared_secret_reaches_the_script_and_is_redacted() {
    let repo = linted(
        "results: [clean, dirty]\nsecrets: [LINT_TOKEN]\n",
        ECHO_TOKEN,
    );
    let mut child = std::process::Command::new(eom_bin())
        .args(["secret", "set", "LINT_TOKEN"])
        .current_dir(&repo.dir)
        .env("EOM_SECRET_STORE", "file")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"tok-7f3a9c2e\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));

    let engine = repo.engine();
    let key = engine.create_item(&item("Lint it")).unwrap().key;
    wait_for_step(&engine, &key, "look");
    let f = finished(&engine, &key);
    assert_eq!(f["result"], "clean", "{f}");
    let comment = f["comment"].as_str().unwrap();
    assert!(!comment.contains("tok-7f3a9c2e"), "the secret leaked: {f}");
    // The script got it: what it echoed was redacted, not left empty.
    assert_ne!(comment.trim(), "token", "{f}");
    let db = std::fs::read(engine.data_dir.join("store.db")).unwrap();
    assert!(!db.windows(12).any(|w| w == b"tok-7f3a9c2e"));
}

const WATCHED: &str = "name: Watched
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: wait-ticket, failed: needs-attention }
  - id: wait-ticket
    kind: watch
    run: ticket
    every: 1h
    routes: { ready: look, failed: needs-attention }
  - id: look
    kind: person
    question: \"Keep the item, or abandon it?\"
    results: [keep, abandon]
    routes: { keep: done, abandon: abandoned }
  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
    cleanup: [worktree]
  - id: abandoned
    kind: done
    outcome: abandoned
    cleanup: [worktree, branch]
";

/// Waits with a state the first time, then answers `ready`.
const TICKET: &str = r#"#!/bin/sh
input=$(cat)
case "$input" in
  *'"state":null'*) echo '{"result": "waiting", "state": {"seen": 1}}' ;;
  *'"seen":1'*) echo '{"result": "ready", "comment": "the ticket is ready"}' ;;
  *) echo '{"result": "nope"}' ;;
esac
"#;

#[test]
fn a_watch_script_waits_with_its_state_and_then_answers() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/watched.yaml", WATCHED);
    write(
        &repo,
        "eom/scripts/ticket.yaml",
        "use: watch\nresults: [ready]\n",
    );
    write(&repo, "eom/scripts/ticket", TICKET);
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "ticket"]);

    let engine = repo.engine();
    let key = engine
        .create_item(&NewItem {
            pipeline: Some("watched".into()),
            ..item("Wait for the ticket")
        })
        .unwrap()
        .key;
    // The first check runs on entering the step and waits.
    wait_for_step(&engine, &key, "wait-ticket");
    eventually("the first check", || {
        let _ = engine.tick();
        events(&engine, &key)
            .iter()
            .any(|(k, d)| k == "job_finished" && d["kind"] == "watch")
    });
    assert_at(&engine, &key, "wait-ticket");
    // The next, due in an hour, gets the state back and answers.
    run_now(&engine, &key, "watch");
    assert_at(&engine, &key, "look");
    let watched: Vec<String> = events(&engine, &key)
        .into_iter()
        .filter(|(k, d)| k == "job_finished" && d["kind"] == "watch")
        .map(|(_, d)| d["result"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(watched, vec!["waiting", "ready"]);
}

#[test]
fn eom_script_test_runs_the_working_tree_copy() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    write(
        &repo,
        "eom/scripts/lint",
        "#!/bin/sh\ncat >/dev/null\necho '{\"result\": \"clean\", \"comment\": \"all good\"}'\n",
    );
    let out = eom(&repo.dir, &["script", "test", "lint"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("lint answered `clean`. all good"),
        "{}",
        text(&out)
    );

    write(
        &repo,
        "eom/scripts/lint",
        "#!/bin/sh\necho '{\"result\": \"maybe\"}'\n",
    );
    let out = eom(&repo.dir, &["script", "test", "lint"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("doesn't declare"), "{}", text(&out));

    // A declared answer followed by a failing exit is a failure here too.
    write(
        &repo,
        "eom/scripts/lint",
        "#!/bin/sh\ncat >/dev/null\necho '{\"result\": \"clean\"}'\necho 'half done' >&2\nexit 4\n",
    );
    let out = eom(&repo.dir, &["script", "test", "lint", "--json"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let t: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(t["exit_status"], 4, "{t}");
    assert_eq!(t["cause"], "exit", "{t}");
    assert!(t["output"].is_null(), "{t}");
    let out = eom(&repo.dir, &["script", "test", "lint"]);
    assert!(
        text(&out).contains("lint exited with status 4 after answering `clean`, so its answer doesn't count; it said: half done"),
        "{}",
        text(&out)
    );
}
