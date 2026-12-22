//! Slice 2's "Proves it": jobs that start themselves forward, dead-job
//! detection, `eom job wait`, abandoning and restoring an item's work, `eom gc`,
//! and a worktree retry after a failed setup.

mod common;

use std::fs;
use std::process::Command;
use std::time::Duration;

use common::*;
use eom::engine::NewItem;
use eom::{gc, ids, jobs, proc};

fn try_item(title: &str) -> NewItem {
    NewItem {
        title: title.into(),
        pipeline: Some("hold".into()),
        ..NewItem::default()
    }
}

#[test]
fn jobs_start_themselves_forward() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let created = engine.create_item(&try_item("First item")).unwrap();
    assert_eq!(created.key, "APP-1");
    assert_eq!(created.rules_from, "commit");

    // Nothing here ticks: the worktree job finishes, records its own result
    // and routes the item to the person step.
    eventually("the item to reach the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let wt = repo.worktree("APP-1");
    assert!(wt.join("README.md").is_file());
    assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "eom/APP-1");
    assert_eq!(
        job_states(&engine, "APP-1"),
        vec![("script".into(), "done".into())]
    );

    // Finishing removes the worktree and keeps the branch.
    let d = decision(&engine, "APP-1");
    engine.decide(&d, "keep", None, "cli").unwrap();
    eventually("the cleanup to finish", || {
        job_states(&engine, "APP-1")
            .iter()
            .all(|(_, s)| s == "done")
    });
    let item = engine.item("APP-1").unwrap();
    assert_eq!(item.state, "done");
    assert_eq!(item.outcome.as_deref(), Some("success"));
    assert!(!wt.exists());
    git(
        &repo.dir,
        &["rev-parse", "--verify", "refs/heads/eom/APP-1"],
    );
    git(
        &repo.dir,
        &["rev-parse", "--verify", "refs/eom/archive/APP-1/1"],
    );
}

#[test]
fn request_id_makes_one_item() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let mut new = try_item("Once");
    new.request_id = Some("req-1".into());
    let a = engine.create_item(&new).unwrap();
    let b = engine.create_item(&new).unwrap();
    assert!(a.created);
    assert!(!b.created);
    assert_eq!(a.key, b.key);
}

#[test]
fn delivery_runs_and_unknown_blockers_are_refused() {
    // `eom init` writes delivery.yaml too.
    let repo = Repo::new(&[]);
    assert!(repo.dir.join("eom/pipelines/delivery.yaml").exists());
    let engine = repo.engine();
    // The minimal pipeline runs, verify checks and all.
    let made = engine
        .create_item(&NewItem {
            title: "Agent work".into(),
            ..NewItem::default()
        })
        .unwrap();
    assert!(made.created);
    // Delivery runs from slice 2.5, with every shipped script it names.
    let made = engine
        .create_item(&NewItem {
            title: "On GitHub".into(),
            pipeline: Some("delivery".into()),
            ..NewItem::default()
        })
        .unwrap();
    assert!(made.created);
    let err = engine
        .create_item(&NewItem {
            title: "Waits".into(),
            pipeline: Some("hold".into()),
            blocked_by: vec!["APP-9".into()],
            ..NewItem::default()
        })
        .unwrap_err()
        .to_string();
    assert!(err.contains("isn't an item here"), "{err}");
}

/// Waits for the item's running job to record its process, and returns it.
fn running_pid(engine: &eom::engine::Engine, key: &str) -> (String, u32) {
    let mut found = None;
    eventually("a running job with a process", || {
        let item = engine.item(key).unwrap();
        found = engine
            .store
            .conn()
            .query_row(
                "SELECT id, pid FROM jobs WHERE item_id = (SELECT id FROM items WHERE key = ?1)
                 AND state = 'running' AND pid IS NOT NULL",
                [&item.key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .ok();
        found.is_some()
    });
    let (id, pid) = found.unwrap();
    (id, pid as u32)
}

/// Whether the job's recorded process has ended, judged the way the engine
/// judges it (the process id and its start time).
fn job_process_gone(engine: &eom::engine::Engine, job: &str, pid: u32) -> bool {
    let start: Option<i64> = engine
        .store
        .conn()
        .query_row(
            "SELECT pid_start_time FROM jobs WHERE id = ?1",
            [job],
            |r| r.get(0),
        )
        .unwrap();
    !proc::alive(pid, start) && !proc::alive(pid, None)
}

#[test]
fn a_dead_job_is_retried_once_then_fails() {
    let repo = Repo::new(&["--setup-cmd", "sleep 60"]);
    let engine = repo.engine();
    engine.create_item(&try_item("Slow setup")).unwrap();

    // The job's process dies without a result: it's safe to repeat, so it starts again.
    let (job, pid) = running_pid(&engine, "APP-1");
    assert!(proc::kill_group(pid, proc::SIGKILL));
    eventually("the process to go", || job_process_gone(&engine, &job, pid));
    let t = engine.tick().unwrap();
    assert_eq!(t.retried, vec![job.clone()]);
    assert_eq!(t.started, vec![job.clone()]);

    // It dies again: no third start; the item takes its failed route.
    let (_, pid2) = running_pid(&engine, "APP-1");
    assert_ne!(pid, pid2);
    assert!(proc::kill_group(pid2, proc::SIGKILL));
    eventually("the process to go", || {
        job_process_gone(&engine, &job, pid2)
    });
    let t = engine.tick().unwrap();
    assert_eq!(t.dead, vec![job.clone()]);
    assert_eq!(step(&engine, "APP-1").as_deref(), Some("needs-attention"));
    let state: String = engine
        .store
        .conn()
        .query_row("SELECT state FROM jobs WHERE id = ?1", [&job], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "dead");
    let log = engine.store.events(Some("APP-1")).unwrap();
    assert!(log.iter().any(|e| e.kind == "job_retried"));
}

fn insert_running_job(
    engine: &eom::engine::Engine,
    id: &str,
    pid: Option<i64>,
    start: Option<i64>,
    started_at: i64,
) {
    engine
        .store
        .conn()
        .execute(
            "INSERT INTO jobs (id, kind, spec, state, safe_to_repeat, attempt, time_limit_secs, pid, pid_start_time, created_at, started_at)
             VALUES (?1, 'script', '{\"script\":\"worktree\",\"version\":1,\"step\":\"worktree\"}', 'running', 0, 1, 1800, ?2, ?3, ?4, ?4)",
            rusqlite::params![id, pid, start, started_at],
        )
        .unwrap();
}

fn job_state(engine: &eom::engine::Engine, id: &str) -> String {
    engine
        .store
        .conn()
        .query_row("SELECT state FROM jobs WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

#[test]
fn dead_jobs_are_told_by_pid_and_start_time() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let me = proc::me();
    let start = proc::start_time(me).unwrap();
    let now = ids::now_ms();

    // A live process with the recorded start time is the job: it keeps running.
    insert_running_job(&engine, "j_alive", Some(me as i64), Some(start), now);
    // The same pid with another start time is a reused pid: the job is gone.
    insert_running_job(&engine, "j_reused", Some(me as i64), Some(start + 7), now);
    // No process recorded yet: given a grace period, then taken as gone.
    insert_running_job(&engine, "j_unrecorded", None, None, now);
    // What the runner printed before it went comes with the failure.
    fs::create_dir_all(
        jobs::log_path(&engine.data_dir, "j_reused")
            .parent()
            .unwrap(),
    )
    .unwrap();
    fs::write(
        jobs::log_path(&engine.data_dir, "j_reused"),
        "eom: the runner's last words\n",
    )
    .unwrap();

    engine.tick_at(now).unwrap();
    assert_eq!(job_state(&engine, "j_alive"), "running");
    assert_eq!(job_state(&engine, "j_reused"), "dead");
    assert_eq!(job_state(&engine, "j_unrecorded"), "running");
    let said = engine
        .store
        .events(None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "job_finished" && e.data["job"] == "j_reused")
        .map(|e| e.data["comment"].to_string())
        .unwrap();
    assert!(
        said.contains("left no result: eom: the runner's last words"),
        "{said}"
    );

    engine
        .tick_at(now + eom::engine::UNRECORDED_GRACE_MS + 1000)
        .unwrap();
    assert_eq!(job_state(&engine, "j_unrecorded"), "dead");
    assert_eq!(job_state(&engine, "j_alive"), "running");
}

/// A runner's lock is the final word on whether it still runs: a process
/// table that briefly can't see the runner (as `ps` on macOS sometimes
/// can't) doesn't make a running job dead, and a lock nobody holds means the
/// runner is gone even if its pid shows up alive.
#[test]
fn a_held_job_lock_outweighs_the_process_table() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let me = proc::me();
    let start = proc::start_time(me).unwrap();
    let now = ids::now_ms();
    fs::create_dir_all(jobs::dir(&engine.data_dir)).unwrap();

    // Its recorded start time doesn't match, so by the process table it's
    // gone; but its lock is held, so it's running.
    insert_running_job(&engine, "j_locked", Some(me as i64), Some(start + 7), now);
    let lock = fs::File::create(jobs::lock_path(&engine.data_dir, "j_locked")).unwrap();
    lock.lock().unwrap();
    assert_eq!(jobs::runner_gone(&engine.data_dir, "j_locked"), Some(false));
    engine.tick_at(now).unwrap();
    assert_eq!(job_state(&engine, "j_locked"), "running");
    let w = jobs::wait(&engine.data_dir, "j_locked", Duration::from_millis(700)).unwrap();
    assert!(matches!(w, jobs::Waited::Running { .. }), "{w:?}");

    // Once nothing holds the lock and there's no result, it's dead. A
    // process that another test is starting at this moment can share the
    // lock until it execs (a fork copies open files), so give it a moment.
    drop(lock);
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while jobs::runner_gone(&engine.data_dir, "j_locked") != Some(true) {
        assert!(
            std::time::Instant::now() < until,
            "the job's lock was still held long after it was let go"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    engine.tick_at(now).unwrap();
    assert_eq!(job_state(&engine, "j_locked"), "dead");

    // A lock nobody holds outweighs a live pid too.
    insert_running_job(&engine, "j_let_go", Some(me as i64), Some(start), now);
    fs::write(jobs::lock_path(&engine.data_dir, "j_let_go"), "").unwrap();
    engine.tick_at(now).unwrap();
    assert_eq!(job_state(&engine, "j_let_go"), "dead");

    // With no lock file, the process table still decides.
    assert_eq!(jobs::runner_gone(&engine.data_dir, "j_none"), None);
}

#[test]
fn job_wait_waits_for_the_result_file() {
    assert_eq!(jobs::WAIT_DEFAULT, Duration::from_secs(50));
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    fs::create_dir_all(jobs::dir(data)).unwrap();

    // Nothing yet: it waits out its time and says to call again.
    let w = jobs::wait(data, "j_slow", Duration::from_millis(300)).unwrap();
    assert!(matches!(w, jobs::Waited::Running { .. }), "{w:?}");
    assert!(w.message().contains("again"));

    // A result that arrives while it waits ends the wait.
    let path = jobs::result_path(data, "j_soon");
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let res = jobs::JobResult {
            job: "j_soon".into(),
            exit_status: Some(0),
            output: Some(eom::shipped::Output::ok("created", serde_json::json!({}))),
            error: None,
            cause: None,
            finished_at: ids::now_ms(),
        };
        eom::paths::write_atomic(&path, &serde_json::to_string(&res).unwrap()).unwrap();
    });
    let started = std::time::Instant::now();
    let w = jobs::wait(data, "j_soon", Duration::from_secs(20)).unwrap();
    writer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    match w {
        jobs::Waited::Ended { result, .. } => assert_eq!(result.as_deref(), Some("created")),
        other => panic!("{other:?}"),
    }

    // A job whose process is gone with no result is reported as stopped.
    let mut child = quick_process().spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    fs::write(jobs::pid_path(data, "j_gone"), format!("{pid} 0\n")).unwrap();
    let w = jobs::wait(data, "j_gone", Duration::from_secs(20)).unwrap();
    assert!(matches!(w, jobs::Waited::Stopped { .. }), "{w:?}");

    assert!(jobs::wait(data, "../x", Duration::from_millis(10)).is_err());
}

#[test]
fn job_wait_on_the_command_line() {
    let repo = Repo::new(&["--setup-cmd", "sleep 3"]);
    let engine = repo.engine();
    engine.create_item(&try_item("Wait for me")).unwrap();
    let (job, _) = running_pid(&engine, "APP-1");
    let out = eom(&repo.dir, &["job", "wait", &job, "--timeout-secs", "1"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("still running"), "{}", text(&out));
    let out = eom(&repo.dir, &["job", "wait", &job, "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["state"], "ended");
    assert_eq!(v["result"], "created");
}

#[test]
fn abandoned_work_is_archived_and_can_be_restored() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    engine.create_item(&try_item("Throwaway")).unwrap();
    eventually("the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let wt = repo.worktree("APP-1");

    // A commit that was never pushed, then uncommitted work on top of it.
    fs::write(wt.join("committed.txt"), "committed but not pushed\n").unwrap();
    git(&wt, &["add", "committed.txt"]);
    git(&wt, &["commit", "-q", "-m", "work in progress"]);
    let tip = git(&wt, &["rev-parse", "HEAD"]);
    fs::write(wt.join("README.md"), "app, changed\n").unwrap();
    fs::write(wt.join("new.txt"), "never committed\n").unwrap();
    fs::remove_file(wt.join("old.txt")).unwrap();
    fs::write(wt.join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir_all(wt.join("ignored")).unwrap();
    fs::write(wt.join("ignored/big"), "build output\n").unwrap();

    let d = decision(&engine, "APP-1");
    engine.decide(&d, "abandon", None, "cli").unwrap();
    eventually("the cleanup to finish", || {
        job_states(&engine, "APP-1")
            .iter()
            .all(|(_, s)| s == "done")
    });
    let item = engine.item("APP-1").unwrap();
    assert_eq!(item.outcome.as_deref(), Some("abandoned"));
    assert!(!wt.exists(), "the worktree is removed");
    assert!(
        Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", "refs/heads/eom/APP-1"])
            .current_dir(&repo.dir)
            .status()
            .map(|s| !s.success())
            .unwrap(),
        "the branch is removed"
    );
    let archive = "refs/eom/archive/APP-1/1";
    assert_eq!(git(&repo.dir, &["rev-parse", &format!("{archive}~1")]), tip);
    assert!(
        git(&repo.dir, &["log", "-1", "--format=%B", archive]).contains("Uncommitted changes: yes")
    );
    assert_eq!(
        engine.detail("APP-1").unwrap().archives,
        vec![archive.to_string()]
    );

    // The restore recipe in docs/troubleshooting.md.
    let restored = repo.dir.join("..").join("restored");
    let restored_s = restored.to_string_lossy().to_string();
    git(
        &repo.dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "APP-1-restored",
            &restored_s,
            &format!("{archive}~1"),
        ],
    );
    git(
        &restored,
        &[
            "restore",
            &format!("--source={archive}"),
            "--staged",
            "--worktree",
            "--",
            ".",
        ],
    );
    assert_eq!(
        fs::read_to_string(restored.join("committed.txt")).unwrap(),
        "committed but not pushed\n"
    );
    assert_eq!(
        fs::read_to_string(restored.join("README.md")).unwrap(),
        "app, changed\n"
    );
    assert_eq!(
        fs::read_to_string(restored.join("new.txt")).unwrap(),
        "never committed\n"
    );
    assert!(!restored.join("old.txt").exists());
    assert!(
        !restored.join("ignored/big").exists(),
        "ignored files aren't archived"
    );
}

#[test]
fn cleanup_is_safe_to_repeat() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    engine.create_item(&try_item("Twice")).unwrap();
    eventually("the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let wt = repo.worktree("APP-1");
    fs::write(wt.join("new.txt"), "x\n").unwrap();
    let common = git(
        &repo.dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let input = eom::shipped::Input {
        item: eom::shipped::ItemRef {
            key: "APP-1".into(),
            title: String::new(),
        },
        repo: eom::shipped::RepoRef {
            toplevel: repo.dir.clone(),
            common_dir: common.into(),
        },
        worktree: wt.clone(),
        branch: "eom/APP-1".into(),
        remove: vec![],
        ..Default::default()
    };
    let a = eom::shipped::run("cleanup", 1, &input).unwrap();
    let b = eom::shipped::run("cleanup", 1, &input).unwrap();
    assert_eq!(a.result, "done");
    assert_eq!(a.entry["archive"]["created"], true);
    assert_eq!(
        b.entry["archive"]["created"], false,
        "the same work isn't archived twice"
    );
    assert_eq!(a.entry["archive"]["ref"], b.entry["archive"]["ref"]);
    assert!(wt.exists(), "nothing asked to remove the worktree");
}

fn commit_at(repo: &std::path::Path, secs_ago: i64) -> String {
    let when = ids::now_ms() / 1000 - secs_ago;
    let out = Command::new("git")
        .args(["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "archive"])
        .env("GIT_COMMITTER_DATE", format!("@{when} +0000"))
        .env("GIT_AUTHOR_DATE", format!("@{when} +0000"))
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn gc_prunes_only_archives_past_30_days() {
    let repo = Repo::new(&[]);
    let day = 24 * 3600;
    let old = commit_at(&repo.dir, 31 * day);
    let recent = commit_at(&repo.dir, 29 * day);
    git(&repo.dir, &["update-ref", "refs/eom/archive/APP-1/1", &old]);
    git(
        &repo.dir,
        &["update-ref", "refs/eom/archive/APP-2/1", &recent],
    );
    let common = std::path::PathBuf::from(git(
        &repo.dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    let now = ids::now_ms() / 1000;

    let dry = gc::run(&common, &repo.dir, None, now, true).unwrap();
    assert_eq!(dry.pruned, vec!["refs/eom/archive/APP-1/1".to_string()]);
    git(
        &repo.dir,
        &["rev-parse", "--verify", "refs/eom/archive/APP-1/1"],
    );

    let out = eom(&repo.dir, &["doctor"]);
    assert!(text(&out).contains("older than 30 days"), "{}", text(&out));
    assert!(text(&out).contains("eom gc"), "{}", text(&out));

    let out = eom(&repo.dir, &["gc", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["pruned"], serde_json::json!(["refs/eom/archive/APP-1/1"]));
    assert_eq!(r["kept"], 1);
    let refs = git(
        &repo.dir,
        &["for-each-ref", "--format=%(refname)", "refs/eom/archive/"],
    );
    assert_eq!(refs, "refs/eom/archive/APP-2/1");
    let out = eom(&repo.dir, &["doctor"]);
    assert!(!text(&out).contains("older than 30 days"), "{}", text(&out));
}

#[test]
fn worktree_retry_after_a_failed_setup_reuses_the_worktree() {
    // The worktree is outside the repository (slice 6.4), so the marker
    // the setup looks for is at a path of its own.
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join(".setup-ok");
    let setup = format!(
        "touch made-by-setup && test -f '{}'",
        marker.to_string_lossy().replace('\\', "/")
    );
    let repo = Repo::new(&["--setup-cmd", &setup]);
    let engine = repo.engine();
    engine.create_item(&try_item("Setup fails first")).unwrap();
    eventually("the needs-attention step", || {
        step(&engine, "APP-1").as_deref() == Some("needs-attention")
    });
    let wt = repo.worktree("APP-1");
    assert!(
        wt.join("made-by-setup").is_file(),
        "the worktree stays after a failed setup"
    );
    let detail = engine.detail("APP-1").unwrap();
    let failed = detail.entries.last().unwrap();
    assert_eq!(failed.result, "failed");
    assert!(
        failed.payload["comment"]
            .as_str()
            .unwrap()
            .contains("setup command")
    );

    // Something of the first run's is still there after the retry.
    fs::write(wt.join("keep-me.txt"), "from before the retry\n").unwrap();
    fs::write(&marker, "").unwrap();
    let d = decision(&engine, "APP-1");
    engine.decide(&d, "retry", None, "cli").unwrap();
    eventually("the person step", || {
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    assert!(wt.join("keep-me.txt").is_file());
    let detail = engine.detail("APP-1").unwrap();
    let created = detail.entries.last().unwrap();
    assert_eq!(created.result, "created");
    assert_eq!(created.from_step.as_deref(), Some("worktree"));
    assert_eq!(created.payload["entry"]["reused"], true);
    assert_eq!(
        detail
            .entries
            .iter()
            .filter(|e| e.step == "worktree")
            .count(),
        2,
        "retry went back to the worktree step"
    );
}

#[test]
fn cancel_stops_a_running_job_then_cleans_up() {
    let repo = Repo::new(&["--setup-cmd", "sleep 60"]);
    let engine = repo.engine();
    engine.create_item(&try_item("Cancel me")).unwrap();
    let (job, pid) = running_pid(&engine, "APP-1");
    let c = engine
        .cancel_item(
            "APP-1",
            Some("not needed"),
            Some("cancel APP-1, we don't need it"),
        )
        .unwrap();
    assert_eq!(
        c.cleanup,
        vec!["worktree".to_string(), "branch".to_string()]
    );
    assert!(c.cleanup_after.is_none());
    eventually("the job's process to stop", || !proc::alive(pid, None));
    assert_eq!(job_state(&engine, &job), "cancelled");
    eventually("the cleanup to finish", || {
        let _ = engine.tick();
        job_states(&engine, "APP-1")
            .iter()
            .any(|(k, s)| k == "cleanup" && s == "done")
    });
    let item = engine.item("APP-1").unwrap();
    assert_eq!(item.state, "done");
    assert_eq!(item.outcome.as_deref(), Some("abandoned"));
    assert_eq!(item.step.as_deref(), Some("abandoned"));
    assert!(!repo.worktree("APP-1").exists());
    assert!(engine.cancel_item("APP-1", None, None).is_err());
    let log = engine.store.events(Some("APP-1")).unwrap();
    let cancelled = log.iter().find(|e| e.kind == "cancelled").unwrap();
    assert_eq!(cancelled.data["quote"], "cancel APP-1, we don't need it");
}
