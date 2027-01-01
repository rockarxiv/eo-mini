//! Driving items by hand in tests: a stand-in agent session, and helpers to
//! lease, submit and wait.

use std::io::Write;
use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

use super::{Repo, decision, eom_bin, eventually, job_states, step, text};
use eom::engine::{Engine, NewItem};
use eom::orders::{Host, NextOpts};
use eom::proc;

/// A stand-in for the agent session, so EO Mini has a live driver.
pub struct Driver {
    pub id: String,
    session: Child,
}

impl Driver {
    pub fn start(engine: &Engine) -> Driver {
        let session = Command::new("sleep").arg("600").spawn().unwrap();
        let info = proc::info(session.id()).expect("the fake session's process");
        let id = engine.register_driver(Some(&info)).unwrap();
        Driver { id, session }
    }

    pub fn next(&self, engine: &Engine, item: &str) -> Value {
        engine
            .next(
                &self.id,
                &NextOpts {
                    item: Some(item),
                    force: false,
                    host: Host::ClaudeCode,
                    watcher: false,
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

pub fn create(engine: &Engine, driver: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// Saves a secret with `eom secret set`, in the file store.
pub fn save_secret(repo: &Repo, name: &str, value: &str) {
    let mut child = Command::new(eom_bin())
        .args(["secret", "set", name])
        .current_dir(&repo.dir)
        .env("EOM_SECRET_STORE", "file")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{value}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

/// Ticks until the item's jobs are over and it's on `want`.
pub fn busy(engine: &Engine, key: &str) -> bool {
    engine.detail(key).unwrap().jobs.iter().any(|j| {
        !matches!(j.kind.as_str(), "release" | "watch" | "check")
            && (j.state == "running" || j.state == "queued")
    })
}

pub fn wait_for_step(engine: &Engine, key: &str, want: &str) {
    eventually(&format!("{key} at {want}"), || {
        let _ = engine.tick();
        !busy(engine, key) && step(engine, key).as_deref() == Some(want)
    });
}

/// Ticks until the item's jobs, cleanup included, have all finished.
pub fn wait_for_jobs(engine: &Engine, key: &str) {
    eventually(&format!("{key}'s jobs"), || {
        let _ = engine.tick();
        !busy(engine, key)
    });
}

/// Leases the next order and checks it's for `key` at `step`.
pub fn lease(engine: &Engine, driver: &Driver, key: &str, step: &str) -> String {
    let v = driver.next(engine, key);
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["item"], key, "{v}");
    assert_eq!(v["step"], step, "{v}");
    v["order"].as_str().unwrap().to_string()
}

/// The delivery pipeline with its review done by a group: `security`, then
/// `general`, both reviewers.
pub fn grouped_review(delivery: &str) -> String {
    let single = "    kind: agent\n    role: reviewer\n    action: review\n    isolation: in_session                # the default; `sealed` isn't available yet\n";
    let group = "    kind: group\n    members:\n      - { id: security, role: reviewer, action: review }\n      - { id: general, role: reviewer, action: review }\n";
    let delivery = delivery.replace("\r\n", "\n");
    assert!(delivery.contains(single), "{delivery}");
    delivery.replacen(single, group, 1).replacen(
        "      failed: needs-attention            # required once this step is sealed\n",
        "",
        1,
    )
}

/// Leases the orders of the item's group that are open, by member.
pub fn lease_group(
    engine: &Engine,
    driver: &Driver,
    key: &str,
) -> std::collections::BTreeMap<String, String> {
    let v = driver.next(engine, key);
    let name = |w: &Value| {
        (
            w["member"].as_str().unwrap().to_string(),
            w["order"].as_str().unwrap().to_string(),
        )
    };
    match v["kind"].as_str() {
        Some("spawn_subagents") => v["workers"].as_array().unwrap().iter().map(name).collect(),
        Some("spawn_subagent") => [name(&v)].into(),
        _ => panic!("no group to start: {v}"),
    }
}

/// Takes a delivery item through its plan step: the driver leases it as its
/// own step (no worker), submits a plan, and the person approves it, so the
/// item goes on to the implementer.
pub fn plan_approved(engine: &Engine, driver: &Driver, key: &str) {
    wait_for_step(engine, key, "plan");
    let v = driver.next(engine, key);
    assert_eq!(v["kind"], "driver_step", "{v}");
    assert_eq!(v["item"], key, "{v}");
    let tok = v["order"].as_str().unwrap().to_string();
    engine.brief(&tok).unwrap();
    let r = engine
        .submit(
            &tok,
            &json!({ "result": "planned", "plan": "Make the change the item asks for.", "summary": "The change." }),
        )
        .unwrap();
    assert_eq!(r["status"], "routed", "{r}");
    wait_for_step(engine, key, "approve-plan");
    decide(engine, key, "approved");
}

pub fn done(engine: &Engine, tok: &str, message: &str) -> Value {
    engine
        .submit(tok, &json!({ "result": "done", "commit_message": message }))
        .unwrap()
}

pub fn last_entry(engine: &Engine, key: &str) -> (String, Value) {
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

pub fn decide(engine: &Engine, key: &str, result: &str) {
    let d = decision(engine, key);
    engine.decide(&d, result, None, "cli").unwrap();
}

/// What the pending decision for `key` offers.
pub fn offered(engine: &Engine, key: &str) -> Vec<String> {
    let s: String = engine
        .store
        .conn()
        .query_row(
            "SELECT results FROM decisions WHERE id = ?1",
            [decision(engine, key)],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&s).unwrap()
}

/// Runs the item's next `kind` job (watch or check) now rather than when
/// it's due, and waits for it to finish. A job already running when this is
/// called finishes first; if it moved the item on, there's nothing to run.
pub fn run_now(engine: &Engine, key: &str, kind: &str) {
    let first = |states: &str| -> Option<String> {
        engine
            .store
            .conn()
            .query_row(
                &format!(
                    "SELECT id FROM jobs WHERE item_id = (SELECT id FROM items WHERE key = ?1)
                        AND kind = ?2 AND state IN ({states}) ORDER BY created_at DESC LIMIT 1"
                ),
                [key, kind],
                |r| r.get(0),
            )
            .ok()
    };
    let state = |id: &str| -> String {
        engine
            .store
            .conn()
            .query_row("SELECT state FROM jobs WHERE id = ?1", [id], |r| r.get(0))
            .unwrap()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut forced: Option<String> = None;
    loop {
        let _ = engine.tick();
        match &forced {
            None if first("'running'").is_some() => {}
            None => match first("'queued'") {
                Some(id) => {
                    engine
                        .store
                        .conn()
                        .execute(
                            "UPDATE jobs SET not_before = 0 WHERE id = ?1",
                            [id.as_str()],
                        )
                        .unwrap();
                    forced = Some(id);
                }
                None => break,
            },
            Some(id) if !matches!(state(id).as_str(), "queued" | "running") => break,
            Some(_) => {}
        }
        if std::time::Instant::now() > deadline {
            let ev = events(engine, key);
            panic!(
                "no {kind} job for {key} finished; jobs {:?}; events {:#?}",
                job_states(engine, key),
                &ev[ev.len().saturating_sub(4)..]
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = engine.tick();
}

/// Checks the item is on `want`, showing its latest entry and events if not.
pub fn assert_at(engine: &Engine, key: &str, want: &str) {
    let at = step(engine, key);
    if at.as_deref() != Some(want) {
        let ev = events(engine, key);
        panic!(
            "{key} is at {at:?}, not {want}; latest entry {:?}; events {:#?}",
            latest(engine, key),
            &ev[ev.len().saturating_sub(8)..]
        );
    }
}

pub fn latest(engine: &Engine, key: &str) -> (String, String, Value) {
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

pub fn events(engine: &Engine, key: &str) -> Vec<(String, Value)> {
    let mut stmt = engine
        .store
        .conn()
        .prepare(
            "SELECT kind, data FROM events WHERE item_id = (SELECT id FROM items WHERE key = ?1) ORDER BY id",
        )
        .unwrap();
    stmt.query_map([key], |r| {
        let d: String = r.get(1)?;
        Ok((r.get::<_, String>(0)?, serde_json::from_str(&d).unwrap()))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}
