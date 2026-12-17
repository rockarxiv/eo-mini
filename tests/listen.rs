//! Slice 6: wake lines (plan §11). `eom wait` prints a line when an item
//! needs a session, only to the owner's listener, and
//! repeats it on the re-announce schedule; `next` tells a session with a
//! listener to wait for a line instead of running `eom job wait`.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

use common::client::Client;
use common::*;
use eom::engine::{Engine, NewItem};
use eom::listen::{REANNOUNCE_EVERY_MS, REANNOUNCE_FIRST_MS, REANNOUNCE_SECOND_MS};
use eom::orders::{Host, NextOpts};
use eom::proc;

/// A process that stands in for an agent session.
struct Session(Child);

impl Session {
    fn start() -> Session {
        Session(Command::new("sleep").arg("600").spawn().unwrap())
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn info(&self) -> proc::Info {
        proc::info(self.pid()).unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn item(engine: &Engine, driver: &str, pipeline: &str) -> String {
    engine
        .create_item(&NewItem {
            title: "Add a greeting".into(),
            pipeline: Some(pipeline.into()),
            driver_id: Some(driver.into()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn next(engine: &Engine, driver: &str) -> Value {
    engine
        .next(
            driver,
            &NextOpts {
                item: None,
                force: false,
                host: Host::ClaudePlugin,
                watcher: false,
            },
        )
        .unwrap()
}

#[test]
fn an_item_without_its_own_listener_goes_to_poll_even_when_another_session_listens() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let (a, b) = (Session::start(), Session::start());
    let da = engine.register_driver(Some(&a.info())).unwrap();
    let db = engine.register_driver(Some(&b.info())).unwrap();
    let la = engine.register_listener(Some(&a.info())).unwrap();
    let lb = engine.register_listener(Some(&b.info())).unwrap();
    assert!(engine.has_listener(&da).unwrap());

    let k1 = item(&engine, &da, "loop");
    let k2 = item(&engine, &db, "loop");
    let to_b = engine.due_lines(&lb).unwrap();
    let to_a = engine.due_lines(&la).unwrap();
    assert_eq!(to_a.len(), 1, "{to_a:?}");
    assert!(
        to_a[0].contains(&format!("{k1} has work for an agent")),
        "{to_a:?}"
    );
    assert!(to_a[0].contains("/eom:eom-drive"), "{to_a:?}");
    assert_eq!(to_b.len(), 1, "{to_b:?}");
    assert!(to_b[0].contains(&k2), "{to_b:?}");
    // Printed once: nothing more until the re-announce is due.
    assert!(engine.due_lines(&la).unwrap().is_empty());

    assert!(engine.poll_lines().unwrap().0.is_empty());
    // A's monitor stops. B must neither take the item nor suppress a notification.
    engine.end_listener(&la).unwrap();
    assert!(!engine.has_listener(&da).unwrap());
    let k3 = item(&engine, &da, "loop");
    let to_b = engine.due_lines(&lb).unwrap();
    assert!(to_b.is_empty(), "{to_b:?}");
    let (lines, count) = engine.poll_lines().unwrap();
    assert_eq!(count, 1);
    assert!(lines.iter().any(|l| l.item == k3));
    assert!(lines.iter().all(|l| l.item != k2));
    assert!(engine.poll_lines().unwrap().0.is_empty());
    assert!(engine.due_lines(&la).unwrap().is_empty());

    let st = engine.status().unwrap();
    assert_eq!(st.listeners.len(), 1);
    assert!(st.listeners[0].paired);
    assert!(
        st.unheard.contains(&k1) && st.unheard.contains(&k3),
        "{:?}",
        st.unheard
    );
    assert!(!st.unheard.contains(&k2));
}

#[test]
fn an_unanswered_line_comes_back_after_30_minutes_then_an_hour_then_every_4_hours() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let s = Session::start();
    let driver = engine.register_driver(Some(&s.info())).unwrap();
    let t0 = eom::ids::now_ms();
    engine.clock.set(Some(t0));
    let l = engine.register_listener(Some(&s.info())).unwrap();
    item(&engine, &driver, "loop");
    let lines_at = |t: i64| {
        engine.clock.set(Some(t));
        engine.listener_heartbeat(&l).unwrap();
        engine.due_lines(&l).unwrap().len()
    };
    let first = REANNOUNCE_FIRST_MS;
    let second = first + REANNOUNCE_SECOND_MS;
    assert_eq!(lines_at(t0), 1);
    assert_eq!(lines_at(t0 + first - 1000), 0);
    assert_eq!(lines_at(t0 + first), 1);
    assert_eq!(lines_at(t0 + second - 1000), 0);
    assert_eq!(lines_at(t0 + second), 1);
    assert_eq!(lines_at(t0 + second + REANNOUNCE_EVERY_MS - 1000), 0);
    assert_eq!(lines_at(t0 + second + REANNOUNCE_EVERY_MS), 1);
    assert_eq!(lines_at(t0 + second + 2 * REANNOUNCE_EVERY_MS), 1);
}

#[test]
fn next_says_to_wait_for_a_line_only_when_the_session_has_a_listener() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let s = Session::start();
    let driver = engine.register_driver(Some(&s.info())).unwrap();
    // The hold pipeline starts with a script job: EO Mini works on its own.
    let key = item(&engine, &driver, "hold");
    let v = next(&engine, &driver);
    assert_eq!(v["kind"], "eom_working", "{v}");
    assert!(v["rule"].as_str().unwrap().contains("eom job wait"), "{v}");

    let l = engine.register_listener(Some(&s.info())).unwrap();
    let v = next(&engine, &driver);
    assert_eq!(v["kind"], "eom_working", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.contains("monitor") && !rule.contains("eom job wait"),
        "{v}"
    );

    // Once the worktree is made the item waits for the person: that's a line too.
    eventually("the person step", || {
        let _ = engine.tick();
        step(&engine, &key).as_deref() == Some("look")
    });
    let lines = engine.due_lines(&l).unwrap();
    assert!(
        lines
            .iter()
            .any(|x| x.contains(&format!("{key} needs the person to decide"))),
        "{lines:?}"
    );
}

/// Reads `eom wait`'s stdout lines on a thread.
fn lines_of(child: &mut Child) -> Receiver<String> {
    let out = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

#[test]
fn eom_wait_prints_a_line_for_its_session_and_stops_cleanly() {
    let repo = Repo::new(&[]);
    let s = Session::start();
    let mut wait = Command::new(eom_bin())
        .args(["wait", "--round-ms", "100"])
        .env("EOM_HOST_PID", s.pid().to_string())
        .current_dir(&repo.dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = lines_of(&mut wait);
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp").env("EOM_HOST_PID", s.pid().to_string());
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (v, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err, "{v}");

    // `eom wait` ticks the engine itself, so the worktree job runs and the
    // implement order opens with no one calling.
    let line = lines
        .recv_timeout(Duration::from_secs(60))
        .expect("a wake line");
    assert!(
        line.starts_with("EO Mini: APP-1 has work for an agent"),
        "{line}"
    );
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");

    let (v, _) = c.call("project_status", json!({}));
    assert_eq!(v["listeners"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["listeners"][0]["paired"], true, "{v}");
    let doctor = text(&eom(&repo.dir, &["doctor"]));
    assert!(doctor.contains("1 eom wait monitor(s) running"), "{doctor}");

    // Windows has no SIGTERM to send another process; Ctrl-C reaches `eom
    // wait` only from its own console, so the clean ending isn't tested there.
    if cfg!(windows) {
        let _ = wait.kill();
        let _ = wait.wait();
        return;
    }
    // SIGTERM ends it, and it says so in the store.
    #[cfg(unix)]
    unsafe {
        libc::kill(wait.id() as i32, libc::SIGTERM)
    };
    let status = wait.wait().unwrap();
    assert!(status.success(), "{status:?}");
    let (v, _) = c.call("project_status", json!({}));
    assert!(v["listeners"].as_array().unwrap().is_empty(), "{v}");
    let st = text(&eom(&repo.dir, &["status"]));
    assert!(st.contains("No eom wait monitor is running"), "{st}");
    let doctor = text(&eom(&repo.dir, &["doctor"]));
    assert!(
        doctor.contains("1 open item(s) and no eom wait monitor running"),
        "{doctor}"
    );
}

const WAITING: &[&str] = &[
    "eom_working",
    "awaiting_person",
    "waiting",
    "worker_running",
    "release_pending",
];

/// Claude Code starts no plugin monitor in a Remote Control session (it
/// runs `claude --print`), so a Claude Code driver that waits with no
/// monitor is asked once to start `eom wait` with the Monitor tool, then
/// once to tell the person none runs; once one runs, `next` says so.
#[test]
fn next_asks_a_claude_session_with_no_monitor_to_start_one_then_says_none_runs() {
    let repo = Repo::new(&[]);
    let s = Session::start();
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp").env("EOM_HOST_PID", s.pid().to_string());
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (v, err) = c.call(
        "item_create",
        json!({ "title": "Add a greeting", "pipeline": "hold" }),
    );
    assert!(!err, "{v}");
    // Once the worktree is made the item asks the person, and from then on
    // next says it waits for their answer.
    let engine = repo.engine();
    eventually("the person step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("look")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert!(
        v["monitor"].is_null(),
        "asking the person needs no monitor: {v}"
    );

    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["kind"], "awaiting_person", "{v}");
    assert_eq!(v["monitor"]["running"], false, "{v}");
    let start = &v["monitor"]["start"];
    assert_eq!(start["tool"], "Monitor", "{v}");
    // The Monitor tool has no `persistent` and ends a watch after 30
    // minutes at most: the call gives that deadline, and `eom wait` stops
    // itself a minute inside it.
    assert!(start.get("persistent").is_none(), "{v}");
    assert_eq!(start["timeout_ms"], 30 * 60_000, "{v}");
    assert_eq!(
        start["timeout_ms"].as_u64().unwrap(),
        eom::listen::MONITOR_TIMEOUT_MS
    );
    assert_eq!(start["description"], eom::listen::MONITOR_DESCRIPTION);
    let command = start["command"].as_str().unwrap();
    assert!(
        command.ends_with(&format!(
            " wait --stop-after-secs {}",
            eom::listen::MONITOR_STOP_AFTER_SECS
        )),
        "{command}"
    );
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.starts_with("No EO Mini monitor runs in this session")
            && rule.contains("Monitor tool")
            && rule.contains("timeout_ms")
            && rule.contains("start it again")
            && !rule.contains("persistent")
            && rule.contains("eom timer install"),
        "{v}"
    );

    // Asked once: the next answer says to tell the person, and not to start
    // another.
    let (v, _) = c.call("next", json!({}));
    assert!(WAITING.contains(&v["kind"].as_str().unwrap()), "{v}");
    assert_eq!(v["monitor"]["running"], false, "{v}");
    assert!(v["monitor"]["start"].is_null(), "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.starts_with("Still no EO Mini monitor") && rule.contains("Don't start another"),
        "{v}"
    );

    // Then only the answer says it.
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["monitor"]["running"], false, "{v}");
    assert!(v["monitor"]["note"].is_string(), "{v}");
    assert!(!v["rule"].as_str().unwrap().contains("monitor runs"), "{v}");
    let st = text(&eom(&repo.dir, &["status"]));
    assert!(
        st.contains("No eom wait monitor is running") && st.contains("nothing wakes the session"),
        "{st}"
    );

    // The session starts it, as the Monitor tool would: next says it runs.
    // Ended on drop, so a failing assert doesn't leave it running.
    let _wait = Session(
        Command::new(eom_bin())
            .args(["wait", "--round-ms", "100"])
            .env("EOM_HOST_PID", s.pid().to_string())
            .current_dir(&repo.dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    eventually("the monitor to register", || {
        let (v, _) = c.call("project_status", json!({}));
        !v["listeners"].as_array().unwrap().is_empty()
    });
    let (v, _) = c.call("next", json!({}));
    assert!(WAITING.contains(&v["kind"].as_str().unwrap()), "{v}");
    assert_eq!(v["monitor"], json!({ "running": true }), "{v}");
    assert!(
        !v["rule"].as_str().unwrap().contains("No EO Mini monitor"),
        "{v}"
    );

    // Claude Code ends the watch at its deadline: once it's gone, next
    // asks to start it again, not to give up on it.
    drop(_wait);
    eventually("the monitor to go", || {
        let (v, _) = c.call("project_status", json!({}));
        v["listeners"].as_array().unwrap().is_empty()
    });
    let (v, _) = c.call("next", json!({}));
    assert!(WAITING.contains(&v["kind"].as_str().unwrap()), "{v}");
    assert_eq!(v["monitor"]["start"]["tool"], "Monitor", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.starts_with("No EO Mini monitor runs in this session")
            && !rule.contains("Don't start another"),
        "{v}"
    );
}

/// The Monitor tool ends every watch by its deadline (30 minutes at most),
/// so the `eom wait` it starts runs with `--stop-after-secs`: it stops by
/// itself before that, ends its listener at once, and its last line asks
/// the session to start it again.
#[test]
fn eom_wait_with_a_stop_after_ends_itself_with_a_line_to_start_it_again() {
    let repo = Repo::new(&[]);
    let s = Session::start();
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp").env("EOM_HOST_PID", s.pid().to_string());
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (v, err) = c.call("project_status", json!({}));
    assert!(!err, "{v}");

    let mut wait = Command::new(eom_bin())
        .args(["wait", "--round-ms", "100", "--stop-after-secs", "2"])
        .env("EOM_HOST_PID", s.pid().to_string())
        .current_dir(&repo.dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = lines_of(&mut wait);
    eventually("the monitor to register", || {
        let (v, _) = c.call("project_status", json!({}));
        !v["listeners"].as_array().unwrap().is_empty()
    });
    let line = lines
        .recv_timeout(Duration::from_secs(60))
        .expect("the restart line");
    assert_eq!(line, eom::listen::MONITOR_RESTART_LINE);
    assert!(
        line.starts_with("EO Mini:") && line.contains("Start it again"),
        "{line}"
    );
    let status = wait.wait().unwrap();
    assert!(status.success(), "{status:?}");
    // Its listener ended with it, so next asks for a new one straight away.
    let (v, _) = c.call("project_status", json!({}));
    assert!(v["listeners"].as_array().unwrap().is_empty(), "{v}");
    assert!(lines.recv_timeout(Duration::from_secs(1)).is_err());
}

#[test]
fn the_monitor_command_names_the_binary_and_a_named_project() {
    let bin = std::path::Path::new("/opt/it's here/eom");
    assert_eq!(
        eom::listen::wait_command(bin, None),
        "'/opt/it'\\''s here/eom' wait --stop-after-secs 1740"
    );
    assert_eq!(
        eom::listen::wait_command(bin, Some("web")),
        "EOM_PROJECT='web' '/opt/it'\\''s here/eom' wait --stop-after-secs 1740"
    );
}
