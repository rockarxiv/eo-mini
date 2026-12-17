//! Slice 2.6: while nobody is there. The proof from docs/slices.md: close
//! every session, leave a review comment, and get a notification. `eom poll
//! --once --notify` does one round of what `eom wait` does (due PR checks,
//! queued jobs, ended ones finished), then notifies about each item that
//! needs an agent or the person, again on the re-announce schedule, and only
//! while that item's session has no listener. `eom timer` writes the OS timer that
//! runs it every 10 minutes, and `eom doctor` checks it.

// Some tests here are Unix-only (see each), and leave these unused on Windows.
#![cfg_attr(windows, allow(unused_imports))]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use common::delivery::{project, watching};
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};
use eom::listen::REANNOUNCE_FIRST_MS;
use eom::proc;

/// A notifier that writes each notification to a file, one line each.
#[cfg_attr(windows, allow(dead_code))]
fn notifier(dir: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join("notified.txt");
    let script = dir.join("notify.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (script, log)
}

#[cfg_attr(windows, allow(dead_code))]
fn poll(dir: &Path, notify_cmd: &Path) -> Output {
    Command::new(eom_bin())
        .args(["poll", "--once", "--notify", "--json"])
        .env("EOM_NOTIFY_CMD", notify_cmd)
        .current_dir(dir)
        .output()
        .unwrap()
}

#[cfg_attr(windows, allow(dead_code))]
fn notified(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

// The notifier here is a shell script, which Windows doesn't run by name.
#[cfg(unix)]
#[test]
fn a_review_comment_with_every_session_closed_becomes_a_notification() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = watching(&engine, &driver, &repo, &gh);
    // Every session closes.
    drop(driver);

    gh.add_collaborator("rev");
    gh.comment(1, "comment", "rev", "Why a text file?", json!({}));
    // The next check is due now rather than in 10 minutes.
    engine
        .store
        .conn()
        .execute(
            "UPDATE jobs SET not_before = 0 WHERE kind = 'watch' AND state = 'queued'
               AND item_id = (SELECT id FROM items WHERE key = ?1)",
            [key.as_str()],
        )
        .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let (cmd, log) = notifier(tmp.path());
    // The first round starts the check; a later one finishes it, moves the
    // item to the planner and announces it.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last = Value::Null;
    while notified(&log).is_empty() {
        let out = poll(&repo.dir, &cmd);
        assert!(out.status.success(), "{}", text(&out));
        last = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            Instant::now() < deadline,
            "no notification; last round {last}; at {:?}",
            step(&engine, &key)
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_at(&engine, &key, "plan-replies");
    let lines = notified(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("EO Mini|{key} has work for an agent.")),
        "{lines:?}"
    );
    assert!(lines[0].contains("/eom:eom-drive"), "{lines:?}");
    assert_eq!(last["notified"], 1, "{last}");
    assert_eq!(last["lines"][0]["item"], key.as_str(), "{last}");
    assert_eq!(last["lines"][0]["needs"], "agent", "{last}");

    // Told once: the next round says nothing until the re-announce is due.
    let out = poll(&repo.dir, &cmd);
    assert!(out.status.success(), "{}", text(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["lines"], json!([]), "{v}");
    assert_eq!(notified(&log).len(), 1);

    // The round is logged beside the store.
    let polled = std::fs::read_to_string(engine.data_dir.join("poll.log")).unwrap();
    assert!(
        polled.contains(&format!("{key} has work for an agent")),
        "{polled}"
    );
}

/// A process that stands in for an agent session.
struct Session(std::process::Child);

impl Session {
    fn start() -> Session {
        Session(Command::new("sleep").arg("600").spawn().unwrap())
    }
    fn info(&self) -> proc::Info {
        proc::info(self.0.id()).unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn loop_item(engine: &Engine) -> String {
    engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            pipeline: Some("loop".into()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

#[test]
fn poll_lines_wait_for_no_listener_and_come_back_on_the_schedule() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let t0 = eom::ids::now_ms();
    engine.clock.set(Some(t0));

    // While a session's `eom wait` listens, it hears about the item instead.
    let s = Session::start();
    let l = engine.register_listener(Some(&s.info())).unwrap();
    let driver = engine.register_driver(Some(&s.info())).unwrap();
    let key = engine
        .create_item(&NewItem {
            title: "A monitored item".into(),
            pipeline: Some("loop".into()),
            driver_id: Some(driver),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let (lines, listeners) = engine.poll_lines().unwrap();
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(listeners, 1);

    // The session closes: poll announces the item, once.
    engine.end_listener(&l).unwrap();
    drop(s);
    let (lines, listeners) = engine.poll_lines().unwrap();
    assert_eq!(listeners, 0);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].item, key);
    let folder = repo.dir.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        lines[0].text,
        format!(
            "{key} has work for an agent. Open a session in {folder} and run /eom:eom-drive. Project: {}.",
            engine.project.info().unwrap().name
        )
    );
    assert!(engine.poll_lines().unwrap().0.is_empty());

    // Unanswered, it comes back on `eom wait`'s schedule.
    engine.clock.set(Some(t0 + REANNOUNCE_FIRST_MS - 1000));
    assert!(engine.poll_lines().unwrap().0.is_empty());
    engine.clock.set(Some(t0 + REANNOUNCE_FIRST_MS));
    assert_eq!(engine.poll_lines().unwrap().0.len(), 1);
}

#[test]
fn a_notifier_that_fails_is_a_problem_and_the_line_is_still_printed() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let key = loop_item(&engine);
    let out = Command::new(eom_bin())
        .args(["poll", "--once", "--notify"])
        .env("EOM_NOTIFY_CMD", "false")
        .current_dir(&repo.dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let t = text(&out);
    assert!(t.contains(&format!("{key} has work for an agent")), "{t}");
    assert!(t.contains("couldn't notify"), "{t}");
}

#[test]
fn the_timer_is_written_reported_by_doctor_and_removed() {
    let repo = Repo::new(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let timers = tmp.path().join("timers");
    let run = |args: &[&str]| {
        Command::new(eom_bin())
            .args(args)
            .env("EOM_TIMER_DIR", &timers)
            .env("EOM_NOTIFY_CMD", "true")
            .current_dir(&repo.dir)
            .output()
            .unwrap()
    };

    let out = run(&["timer", "status", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], false, "{v}");

    let out = run(&["timer", "install", "--no-start", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], true, "{v}");
    let files: Vec<PathBuf> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| PathBuf::from(f.as_str().unwrap()))
        .collect();
    assert!(!files.is_empty());
    for f in &files {
        assert!(f.starts_with(&timers), "{f:?}");
        assert!(f.is_file(), "{f:?}");
    }
    let unit = std::fs::read_to_string(&files[0]).unwrap();
    let bin = eom::paths::canonical(eom_bin()).unwrap();
    assert_eq!(eom::timer::recorded_bin(&unit), Some(bin), "{unit}");
    assert!(unit.contains("--notify"), "{unit}");
    assert!(unit.contains("EOM_DATA_DIR"), "{unit}");
    assert!(eom::timer::recorded_path(&unit).is_some(), "{unit}");

    let out = run(&["timer", "status", "--json"]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], true, "{v}");

    let out = run(&["doctor"]);
    let t = text(&out);
    assert!(t.contains("every 10 minutes"), "{t}");

    let out = run(&["timer", "uninstall", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    for f in &files {
        assert!(!f.exists(), "{f:?}");
    }
    let t = text(&run(&["doctor"]));
    assert!(t.contains("No OS timer"), "{t}");
}

#[test]
fn an_item_waiting_for_the_person_is_announced_as_theirs() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let key = engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            pipeline: Some("hold".into()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    eventually("the person step", || {
        let _ = engine.tick();
        step(&engine, &key).as_deref() == Some("look")
    });
    let (lines, _) = engine.poll_lines().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].needs, "person");
    assert!(
        lines[0]
            .text
            .starts_with(&format!("{key} needs you to decide. Run `eom status`")),
        "{lines:?}"
    );
}
