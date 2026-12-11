//! Driving items by hand in tests: a stand-in agent session, and helpers to
//! lease, submit and wait.

use std::process::{Child, Command};

use serde_json::{Value, json};

use super::{eventually, step};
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
