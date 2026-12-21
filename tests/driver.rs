//! Slice 3: orders and the driver loop. A scripted fake driver makes every
//! mistake plan §17 lists, and unit tests cover routing, `$return`, entries,
//! both loop limits and lease generations.

mod common;

use std::process::{Child, Command};

use serde_json::{Value, json};

use common::*;
use eom::engine::{Engine, NewItem};
use eom::orders::{Host, LEASE_MS, NextOpts, QUIET_MS, WorkerReport};
use eom::{ids, jobs, proc};

/// A fake host session: a process that stands in for the agent session, so
/// EO Mini can tell when it ends.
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

    fn next(&self, engine: &Engine) -> Value {
        self.next_opts(engine, None, false)
    }

    fn next_opts(&self, engine: &Engine, item: Option<&str>, force: bool) -> Value {
        self.next_on(engine, item, force, Host::ClaudeCode)
    }

    fn next_on(&self, engine: &Engine, item: Option<&str>, force: bool, host: Host) -> Value {
        let v = engine
            .next(
                &self.id,
                &NextOpts {
                    item,
                    force,
                    host,
                    watcher: false,
                },
            )
            .unwrap();
        assert_eq!(v["contract"], eom::contract::CONTRACT, "{v}");
        assert!(v["pending_decisions"].is_array(), "{v}");
        assert!(v["rule"].is_string() || v["kind"] == "idle", "{v}");
        v
    }

    /// The agent session ends.
    fn end(mut self) {
        self.session.kill().unwrap();
        self.session.wait().unwrap();
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.session.kill();
        let _ = self.session.wait();
    }
}

fn create(engine: &Engine, driver: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            pipeline: Some("loop".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

/// A spawn answer's token, after checking it's a spawn for `key` at `step`.
fn spawned(v: &Value, key: &str, step: &str) -> String {
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["item"], key, "{v}");
    assert_eq!(v["step"], step, "{v}");
    let token = v["order"].as_str().unwrap().to_string();
    assert!(v["prompt"].as_str().unwrap().contains(&token), "{v}");
    token
}

fn err<T: std::fmt::Debug>(r: anyhow::Result<T>) -> String {
    format!("{:#}", r.unwrap_err())
}

fn done() -> Value {
    json!({ "result": "done", "commit_message": "Add the flag" })
}

fn approved() -> Value {
    json!({ "result": "approved", "summary": "Looks right." })
}

/// An engine with its clock held, so the tests can move time on.
fn held(repo: &Repo) -> (Engine, i64) {
    let engine = repo.engine();
    let t = ids::now_ms();
    engine.clock.set(Some(t));
    (engine, t)
}

fn advance(engine: &Engine, ms: i64) {
    engine.clock.set(Some(engine.now() + ms));
}

// ---------------------------------------------------------------- the happy path

#[test]
fn an_item_runs_implement_then_review_to_done() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "Add a flag");

    let v = d.next(&engine);
    let t = spawned(&v, &key, "implement");
    assert_eq!(v["role"], "implementer");
    assert_eq!(v["agent"], "general-purpose");
    assert!(v.get("replaces").is_none());
    assert!(v["rule"].as_str().unwrap().contains("word for word"));

    let b = engine.brief(&t).unwrap();
    assert_eq!(b["step"], "implement");
    assert_eq!(b["attempt"], 1);
    assert!(b["instructions"].as_str().unwrap().contains("Add a flag"));
    assert!(
        b["why_here"].as_str().unwrap().contains("first step"),
        "{b}"
    );
    assert_eq!(b["answer_schema"]["required"][0], "result");
    // A worker hands in only once nothing it started is still running.
    let rules = b["rules"].as_str().unwrap();
    assert!(
        rules.contains("Call submit or ask only when nothing you started is still running"),
        "{rules}"
    );
    assert!(rules.contains("call heartbeat"), "{rules}");

    let s = engine.submit(&t, &done()).unwrap();
    assert_eq!(s["status"], "routed", "{s}");
    assert_eq!(s["step"], "review");

    let t2 = spawned(&d.next(&engine), &key, "review");
    let b = engine.brief(&t2).unwrap();
    assert!(
        b["why_here"]
            .as_str()
            .unwrap()
            .contains("implement finished with `done`"),
        "{b}"
    );
    engine.submit(&t2, &approved()).unwrap();
    let item = engine.item(&key).unwrap();
    assert_eq!(item.state, "done");
    assert_eq!(item.outcome.as_deref(), Some("success"));
    assert_eq!(d.next(&engine)["kind"], "idle");
}

#[test]
fn an_answer_that_breaks_the_schema_is_refused_and_the_order_stays() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    let v = engine.submit(&t, &json!({ "result": "done" })).unwrap();
    assert_eq!(v["status"], "invalid", "{v}");
    assert!(!v["errors"].as_array().unwrap().is_empty());
    let v = engine.submit(&t, &json!({ "result": "shipped" })).unwrap();
    assert_eq!(v["status"], "invalid", "{v}");
    // Still the worker's order.
    assert_eq!(engine.submit(&t, &done()).unwrap()["status"], "routed");
}

// ---------------------------------------------------------------- the mistakes

#[test]
fn stopping_early_leaves_the_item_open_and_next_says_so() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    // The driver stops calling. The item isn't lost: the next call says
    // what it's waiting on, and never says idle.
    let v = d.next(&engine);
    assert_eq!(v["kind"], "worker_running", "{v}");
    assert_eq!(v["order"], t.as_str());
    assert!(v["rule"].as_str().unwrap().contains("call release now"));
    assert_eq!(v["items"][0]["item"], key.as_str());
}

#[test]
fn a_stale_token_is_refused_once_the_order_is_handed_on() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t1 = spawned(&d.next(&engine), &key, "implement");
    // The worker never called; three quiet minutes later the release applies at once.
    advance(&engine, QUIET_MS + 1);
    let r = engine.release(&t1, Some("worker ended")).unwrap();
    assert_eq!(r["status"], "released", "{r}");

    let v = d.next(&engine);
    let t2 = spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t1.as_str());
    assert!(v["rule"].as_str().unwrap().starts_with("If the worker for"));
    assert_ne!(t1, t2);
    assert!(t2.ends_with(".2"), "{t2}");

    // The slow first worker comes back.
    assert!(err(engine.brief(&t1)).contains("handed to someone else"));
    assert!(err(engine.submit(&t1, &done())).contains("handed to someone else"));
    assert!(err(engine.heartbeat(&t1)).contains("handed to someone else"));
    let again = engine.release(&t1, None).unwrap();
    assert_eq!(again["status"], "nothing_to_do", "{again}");
    // A token that was never handed out.
    let bogus = t2.replace(".2", ".9");
    assert!(err(engine.brief(&bogus)).contains("isn't a token"));
    assert!(err(engine.brief("nonsense")).contains("isn't an order token"));

    let b = engine.brief(&t2).unwrap();
    assert_eq!(b["attempt"], 2);
    assert!(
        b["why_here"].as_str().unwrap().contains("attempt 2 of 2"),
        "{b}"
    );
}

#[test]
fn a_slow_workers_submit_counts_until_the_order_is_re_leased() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t1 = spawned(&d.next(&engine), &key, "implement");
    advance(&engine, QUIET_MS + 1);
    engine.release(&t1, None).unwrap();
    // Released but not yet offered again: the worker's late answer is kept.
    assert_eq!(engine.submit(&t1, &done()).unwrap()["status"], "routed");
    assert_eq!(engine.item(&key).unwrap().step.as_deref(), Some("review"));
}

#[test]
fn a_stale_decision_id_is_refused() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    let a = engine.ask(&t, "Which flag name do you want?").unwrap();
    assert_eq!(a["status"], "asked", "{a}");
    assert!(err(engine.submit(&t, &done())).contains("already"));

    let v = d.next(&engine);
    assert_eq!(v["kind"], "needs_person", "{v}");
    assert_eq!(v["worker_question"], "Which flag name do you want?");
    let id = v["decision_id"].as_str().unwrap().to_string();
    assert_eq!(v["pending_decisions"][0]["decision_id"], id.as_str());

    // The driver relays it once; after that it waits on the person.
    let w = d.next(&engine);
    assert_eq!(w["kind"], "awaiting_person", "{w}");
    assert_eq!(w["decision_id"], id.as_str());

    engine
        .decide_as(
            &id,
            "retry",
            Some("Call it --fast"),
            "mcp",
            Some("retry, call it --fast"),
            Some(&d.id),
            None,
        )
        .unwrap();
    assert!(err(engine.decide(&id, "abandon", None, "mcp")).contains("already made"));

    let t2 = spawned(&d.next(&engine), &key, "implement");
    let b = engine.brief(&t2).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("Which flag name"), "{why}");
    assert!(why.contains("Call it --fast"), "{why}");

    // A decision for an item that ended no longer applies.
    engine.ask(&t2, "Again?").unwrap();
    let id2 = d.next(&engine)["decision_id"].as_str().unwrap().to_string();
    engine.cancel_item(&key, Some("test"), None).unwrap();
    assert!(err(engine.decide(&id2, "retry", None, "cli")).contains("no longer applies"));
}

#[test]
fn submitting_twice_gives_the_same_result_and_refuses_a_different_answer() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    let first = engine.submit(&t, &done()).unwrap();
    let second = engine.submit(&t, &done()).unwrap();
    assert_eq!(second["repeat"], true, "{second}");
    assert_eq!(second["result"], first["result"]);
    assert_eq!(engine.item(&key).unwrap().step.as_deref(), Some("review"));
    let other = json!({ "result": "no_change", "reason": "nothing to do" });
    assert!(err(engine.submit(&t, &other)).contains("different"));
}

#[test]
fn a_release_on_a_background_launch_notice_is_deferred_and_called_off() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    engine.brief(&t).unwrap();
    advance(&engine, 10_000);

    // The driver mistakes the launch notice for the end.
    let r = engine.release(&t, Some("worker finished")).unwrap();
    assert_eq!(r["status"], "release_pending", "{r}");
    let job = r["job"].as_str().unwrap().to_string();
    assert!(
        r["rule"]
            .as_str()
            .unwrap()
            .contains(&format!("eom job wait {job}"))
    );
    // Asking again is harmless.
    assert_eq!(engine.release(&t, None).unwrap()["job"], job.as_str());

    let v = d.next(&engine);
    assert_eq!(v["kind"], "release_pending", "{v}");
    assert_eq!(v["job"], job.as_str());

    // The worker is still at work: its next call calls the release off.
    advance(&engine, 60_000);
    engine.heartbeat(&t).unwrap();
    let w = jobs::wait(&engine.data_dir, &job, std::time::Duration::from_secs(1)).unwrap();
    assert!(w.message().contains("still running"), "{}", w.message());
    let v = d.next(&engine);
    assert_eq!(v["kind"], "worker_running", "{v}");

    // Far past the quiet time, nothing happens: the release is off.
    advance(&engine, 10 * QUIET_MS);
    engine.tick().unwrap();
    assert_eq!(engine.submit(&t, &done()).unwrap()["status"], "routed");
    assert_eq!(engine.item(&key).unwrap().step_attempts, 0);
}

#[test]
fn a_deferred_release_applies_once_the_worker_is_quiet() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    engine.brief(&t).unwrap();
    advance(&engine, 60_000);
    let job = engine.release(&t, None).unwrap()["job"]
        .as_str()
        .unwrap()
        .to_string();
    // Two minutes after the worker's last call: not yet.
    advance(&engine, QUIET_MS - 60_000 - 1);
    engine.tick().unwrap();
    assert_eq!(d.next(&engine)["kind"], "release_pending");
    advance(&engine, 2);
    engine.tick().unwrap();
    let w = jobs::wait(&engine.data_dir, &job, std::time::Duration::from_secs(1)).unwrap();
    assert!(w.message().contains("released"), "{}", w.message());
    let v = d.next(&engine);
    spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t.as_str());
    assert_eq!(engine.item(&key).unwrap().step_attempts, 1);
}

#[test]
fn a_spawn_that_fails_after_next_leased_the_order() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    // The spawn failed; the rule says to release now.
    let v = d.next(&engine);
    assert!(
        v["rule"].as_str().unwrap().contains("call release now"),
        "{v}"
    );
    let r = engine.release(&t, Some("spawn failed")).unwrap();
    // The lease is new, so EO Mini gives a worker that may have started its 3 minutes.
    assert_eq!(r["status"], "release_pending", "{r}");
    advance(&engine, QUIET_MS);
    let v = d.next(&engine);
    let t2 = spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t.as_str());
    engine.brief(&t2).unwrap();
}

#[test]
fn a_driver_restarted_mid_item_picks_it_up() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let a = Driver::start(&engine);
    let key = create(&engine, &a, "x");
    let t1 = spawned(&a.next(&engine), &key, "implement");
    a.end();

    assert_eq!(engine.orphaned().unwrap(), vec![key.clone()]);
    let st = eom(&repo.dir, &["status"]);
    assert!(text(&st).contains("ended"), "{}", text(&st));

    let b = Driver::start(&engine);
    let v = b.next(&engine);
    assert_eq!(v["adopted"], json!([key]), "{v}");
    assert!(
        v["rule"]
            .as_str()
            .unwrap()
            .starts_with("Tell the person you picked up")
    );
    let t2 = spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t1.as_str());
    // The session ending isn't the worker's fault: no attempt is counted.
    assert_eq!(engine.item(&key).unwrap().step_attempts, 0);
    assert!(err(engine.submit(&t1, &done())).contains("handed to someone else"));
    engine.submit(&t2, &done()).unwrap();
    assert!(engine.orphaned().unwrap().is_empty());
}

#[test]
fn two_items_where_one_waits_on_a_question() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let one = create(&engine, &d, "one");
    let t1 = spawned(&d.next(&engine), &one, "implement");
    let two = create(&engine, &d, "two");
    engine.ask(&t1, "Which database?").unwrap();

    // Spawns come before questions.
    let t2 = spawned(&d.next(&engine), &two, "implement");
    let q = d.next(&engine);
    assert_eq!(q["kind"], "needs_person", "{q}");
    assert_eq!(q["item"], one.as_str());

    // Then one passive answer that lists both.
    let v = d.next(&engine);
    assert_eq!(v["kind"], "worker_running", "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["item"], two.as_str());
    assert_eq!(items[1]["item"], one.as_str());
    assert_eq!(items[1]["state"], "awaiting_person");
    assert_eq!(v["pending_decisions"].as_array().unwrap().len(), 1);

    engine.submit(&t2, &done()).unwrap();
    spawned(&d.next(&engine), &two, "review");
}

#[test]
fn another_live_session_owns_the_item_until_the_person_says_take_it() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let a = Driver::start(&engine);
    let key = create(&engine, &a, "x");
    let t1 = spawned(&a.next(&engine), &key, "implement");

    let b = Driver::start(&engine);
    // Never idle while an item is open.
    let v = b.next(&engine);
    assert_eq!(v["kind"], "owned_elsewhere", "{v}");
    assert_eq!(v["items"][0]["item"], key.as_str());
    let v = b.next_opts(&engine, Some(&key), false);
    assert_eq!(v["kind"], "owned_elsewhere", "{v}");
    assert!(v["rule"].as_str().unwrap().contains("force: true"));

    let v = b.next_opts(&engine, Some(&key), true);
    let t2 = spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t1.as_str());
    assert!(
        v["rule"]
            .as_str()
            .unwrap()
            .contains("Ask the person to stop it there")
    );
    assert_eq!(engine.item(&key).unwrap().step_attempts, 0);
    // The first session now has nothing; the item is b's.
    assert_eq!(a.next(&engine)["kind"], "owned_elsewhere");
    engine.submit(&t2, &done()).unwrap();
}

// ---------------------------------------------------------------- leases and limits

#[test]
fn leases_measure_silence() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    // Calls keep the lease alive however long the work takes.
    for _ in 0..3 {
        advance(&engine, LEASE_MS - 1000);
        engine.heartbeat(&t).unwrap();
    }
    engine.tick().unwrap();
    assert_eq!(d.next(&engine)["kind"], "worker_running");
    // Two hours of silence end it, and count as an attempt.
    advance(&engine, LEASE_MS);
    let v = d.next(&engine);
    assert_eq!(v["replaces"], t.as_str(), "{v}");
    assert_eq!(engine.item(&key).unwrap().step_attempts, 1);
}

#[test]
fn max_attempts_ends_in_needs_attention_and_retry_returns() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    for _ in 0..2 {
        let t = spawned(&d.next(&engine), &key, "implement");
        advance(&engine, QUIET_MS + 1);
        engine.release(&t, Some("no answer")).unwrap();
    }
    let item = engine.item(&key).unwrap();
    assert_eq!(item.step.as_deref(), Some("needs-attention"));
    let q = d.next(&engine);
    assert_eq!(q["kind"], "needs_person", "{q}");
    let id = q["decision_id"].as_str().unwrap();
    // Run-time filtering: this item has no worktree, so `rework` isn't offered.
    assert_eq!(q["results"], json!(["retry", "abandon"]));

    engine.decide(id, "retry", None, "cli").unwrap();
    // $return goes back to the step the item came from, with fresh attempts.
    let item = engine.item(&key).unwrap();
    assert_eq!(item.step.as_deref(), Some("implement"));
    assert_eq!(item.step_attempts, 0);
    let t = spawned(&d.next(&engine), &key, "implement");
    let b = engine.brief(&t).unwrap();
    assert_eq!(b["entry"]["kind"], "retry");
    assert!(
        b["why_here"]
            .as_str()
            .unwrap()
            .contains("try implement again")
    );
}

#[test]
fn max_cycles_stops_the_review_loop() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let changes = json!({ "result": "changes_requested", "summary": "Not yet.", "changes": ["Rename the flag"] });

    let t = spawned(&d.next(&engine), &key, "implement");
    engine.submit(&t, &done()).unwrap();
    let t = spawned(&d.next(&engine), &key, "review");
    engine.submit(&t, &changes).unwrap();
    // One backward move is allowed (max_cycles: 1).
    let item = engine.item(&key).unwrap();
    assert_eq!(item.step.as_deref(), Some("implement"));
    assert_eq!(item.cycles, 1);
    let t = spawned(&d.next(&engine), &key, "implement");
    let b = engine.brief(&t).unwrap();
    assert_eq!(b["entry"]["kind"], "changes_requested");
    assert!(
        b["why_here"]
            .as_str()
            .unwrap()
            .contains("- Rename the flag"),
        "{b}"
    );
    engine.submit(&t, &done()).unwrap();
    let t = spawned(&d.next(&engine), &key, "review");
    engine.submit(&t, &changes).unwrap();
    // The second would go back again: cycles_exhausted instead.
    let item = engine.item(&key).unwrap();
    assert_eq!(item.step.as_deref(), Some("needs-attention"));
    let detail = engine.detail(&key).unwrap();
    let last = serde_json::to_value(detail.entries.last().unwrap()).unwrap();
    assert_eq!(last["result"], "cycles_exhausted", "{last}");

    // The person's decision resets the count.
    let id = d.next(&engine)["decision_id"].as_str().unwrap().to_string();
    engine.decide(&id, "retry", None, "cli").unwrap();
    let item = engine.item(&key).unwrap();
    assert_eq!(item.step.as_deref(), Some("review"));
    assert_eq!(item.cycles, 0);
}

#[test]
fn the_release_command_line() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    let out = eom(&repo.dir, &["release", &t, "--reason", "spawn failed"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("eom job wait"), "{}", text(&out));
    let out = eom(&repo.dir, &["release", "t_nope.1"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
}

// ---------------------------------------------------------------- the item's history

#[test]
fn the_reviewer_sees_every_earlier_round() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "Drop the old flag");

    let t = spawned(&d.next(&engine), &key, "implement");
    let first = engine.brief(&t).unwrap();
    let text = first["instructions"].as_str().unwrap();
    assert!(text.contains(eom::orders::NO_HISTORY), "{text}");
    engine
        .submit(
            &t,
            &json!({ "result": "done", "commit_message": "Drop the flag",
                     "notes": "Warning: removing opensPullRequests breaks existing callers." }),
        )
        .unwrap();
    let t = spawned(&d.next(&engine), &key, "review");
    engine
        .submit(
            &t,
            &json!({ "result": "changes_requested", "summary": "Close.",
                     "changes": ["Keep the old name as an alias"] }),
        )
        .unwrap();
    let t = spawned(&d.next(&engine), &key, "implement");
    let b = engine.brief(&t).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("breaks existing callers"), "{text}");
    engine
        .submit(
            &t,
            &json!({ "result": "done", "commit_message": "Fix the test", "notes": "Fixed the test only." }),
        )
        .unwrap();

    // The second review hears about the first round, not only the last one.
    let t = spawned(&d.next(&engine), &key, "review");
    let b = engine.brief(&t).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("Fixed the test only."), "{text}");
    assert!(text.contains("breaks existing callers"), "{text}");
    assert!(text.contains("- Keep the old name as an alias"), "{text}");
    assert!(text.contains("implement → review (done)"), "{text}");
    assert!(
        text.contains("review → implement (changes_requested)"),
        "{text}"
    );
    assert!(text.contains("removed or renamed"), "{text}");
    // The template has the history in it, so it isn't sent twice.
    assert!(b.get("history").is_none(), "{b}");
    // The last round is "why you're here", not history too.
    assert_eq!(text.matches("Fixed the test only.").count(), 1, "{text}");
}

#[test]
fn an_older_action_file_still_gets_the_history() {
    let repo = Repo::new(&[]);
    let path = repo.dir.join("eom/actions/review.yaml");
    let old = std::fs::read_to_string(&path).unwrap();
    let start = old.find("  What happened on this item before").unwrap();
    let end = old.find("  Also look for anything").unwrap();
    std::fs::write(&path, format!("{}{}", &old[..start], &old[end..])).unwrap();
    git(
        &repo.dir,
        &["commit", "-q", "-am", "an older review action"],
    );
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");

    let t = spawned(&d.next(&engine), &key, "implement");
    engine
        .submit(
            &t,
            &json!({ "result": "done", "commit_message": "x", "notes": "Heads up: slow." }),
        )
        .unwrap();
    let t = spawned(&d.next(&engine), &key, "review");
    engine
        .submit(
            &t,
            &json!({ "result": "changes_requested", "summary": "s", "changes": ["Speed it up"] }),
        )
        .unwrap();
    let t = spawned(&d.next(&engine), &key, "implement");
    engine.submit(&t, &done()).unwrap();
    let t = spawned(&d.next(&engine), &key, "review");
    let b = engine.brief(&t).unwrap();
    assert!(
        !b["instructions"].as_str().unwrap().contains("Heads up"),
        "{b}"
    );
    let h = b["history"]["text"].as_str().unwrap();
    assert!(h.contains("Heads up: slow."), "{h}");
    assert!(h.contains("- Speed it up"), "{h}");
}

#[test]
fn the_implementer_runs_only_the_tests_near_its_change() {
    let repo = Repo::new(&[]);
    let yaml = repo.dir.join("eom/project.yaml");
    let mut config =
        eom::project::ProjectConfig::parse(&std::fs::read_to_string(&yaml).unwrap()).unwrap();
    config.test_cmd = Some("make check".into());
    std::fs::write(&yaml, eom::init::render_project_yaml(&config)).unwrap();
    git(&repo.dir, &["commit", "-q", "-am", "a test command"]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let v = d.next(&engine);
    assert!(
        v["prompt"]
            .as_str()
            .unwrap()
            .contains("only the tests that cover the code you changed"),
        "{v}"
    );
    let t = spawned(&v, &key, "implement");
    let b = engine.brief(&t).unwrap();
    let text = b["instructions"].as_str().unwrap();
    assert!(text.contains("Don't run the whole test suite"), "{text}");
    assert!(
        text.contains("`make check` (the project's test command)"),
        "{text}"
    );
    assert!(text.contains("couldn't run"), "{text}");

    // With no test command, the brief says where to find one.
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t = spawned(&d.next(&engine), &key, "implement");
    let text = engine.brief(&t).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("names no test command"), "{text}");
}

// ---------------------------------------------------------------- the same implementer across laps

fn changes() -> Value {
    json!({ "result": "changes_requested", "summary": "Not yet.", "changes": ["Rename the flag"] })
}

fn worker(id: &str, continued: Option<bool>) -> WorkerReport {
    WorkerReport {
        id: Some(id.into()),
        continued,
    }
}

/// Implement, release with `id`, review asks for changes: the item is back
/// at implement with its second order not yet leased.
fn first_lap(engine: &Engine, d: &Driver, key: &str, id: Option<&str>) -> String {
    let v = d.next(engine);
    let t1 = spawned(&v, key, "implement");
    assert!(v.get("continue").is_none(), "{v}");
    assert!(
        v["rule"].as_str().unwrap().contains("pass worker_id"),
        "{v}"
    );
    engine.submit(&t1, &done()).unwrap();
    // The driver releases once the worker's completion notification comes,
    // after it submitted: harmless, and it carries the worker's id.
    let report = id.map(|i| worker(i, Some(false))).unwrap_or_default();
    let r = engine.release_with(&t1, None, &report).unwrap();
    assert_eq!(r["status"], "nothing_to_do", "{r}");
    let v = d.next(engine);
    let t2 = spawned(&v, key, "review");
    // A reviewer starts fresh every time, and isn't asked for an id.
    assert!(v.get("continue").is_none(), "{v}");
    assert!(!v["rule"].as_str().unwrap().contains("worker_id"), "{v}");
    engine.submit(&t2, &changes()).unwrap();
    engine
        .release_with(&t2, None, &worker("rev-1", None))
        .unwrap();
    t1
}

#[test]
fn the_next_lap_carries_on_with_the_same_implementer() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "Add a flag");
    let t1 = first_lap(&engine, &d, &key, Some("a1b2c3d4"));

    let v = d.next(&engine);
    let t3 = spawned(&v, &key, "implement");
    assert_eq!(v["continue"]["worker_id"], "a1b2c3d4", "{v}");
    assert_eq!(v["continue"]["from_order"], t1.as_str(), "{v}");
    let prompt = v["continue"]["prompt"].as_str().unwrap();
    assert!(prompt.contains(&t3) && prompt.contains(&t1), "{prompt}");
    assert!(prompt.contains("brief tool"), "{prompt}");
    assert!(prompt.contains("Don't commit"), "{prompt}");
    // The fresh prompt stays as it was, for the fallback.
    assert!(!v["prompt"].as_str().unwrap().contains(&t1), "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("SendMessage"), "{rule}");
    assert!(rule.contains("`to` set to a1b2c3d4"), "{rule}");
    assert!(rule.contains("Only if that fails"), "{rule}");
    assert!(rule.contains("spawn a general-purpose subagent"), "{rule}");
    assert!(rule.contains("continued set to true"), "{rule}");

    // The brief says why it's back, as for a fresh worker.
    let b = engine.brief(&t3).unwrap();
    assert_eq!(b["entry"]["kind"], "changes_requested");
    engine.submit(&t3, &done()).unwrap();
    engine
        .release_with(&t3, None, &worker("a1b2c3d4", Some(true)))
        .unwrap();
    let events = engine.store.events(Some(&key)).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"worker_continue_offered"), "{kinds:?}");
    assert!(kinds.contains(&"worker_reported"), "{kinds:?}");
    let reported: i64 = engine
        .store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM leases WHERE worker_id = 'a1b2c3d4' AND continued = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reported, 1);
}

#[test]
fn without_a_worker_id_every_lap_spawns_fresh() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    first_lap(&engine, &d, &key, None);
    let v = d.next(&engine);
    spawned(&v, &key, "implement");
    assert!(v.get("continue").is_none(), "{v}");
}

#[test]
fn another_session_never_carries_on_with_the_first_ones_worker() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let a = Driver::start(&engine);
    let key = create(&engine, &a, "x");
    first_lap(&engine, &a, &key, Some("a1b2c3d4"));
    // Another session takes the item over: the first one's subagents aren't
    // its to message.
    let b = Driver::start(&engine);
    let v = b.next_opts(&engine, Some(&key), true);
    spawned(&v, &key, "implement");
    assert!(v.get("continue").is_none(), "{v}");
}

#[test]
fn a_worker_whose_lease_ran_out_is_not_carried_on() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t1 = spawned(&d.next(&engine), &key, "implement");
    engine.brief(&t1).unwrap();
    advance(&engine, LEASE_MS + 1);
    engine.tick_at(engine.now()).unwrap();
    // The driver reports the id late; the worker may still be running.
    engine
        .release_with(&t1, None, &worker("a1b2c3d4", None))
        .unwrap();
    let v = d.next(&engine);
    spawned(&v, &key, "implement");
    assert_eq!(v["replaces"], t1.as_str(), "{v}");
    assert!(v.get("continue").is_none(), "{v}");
    assert!(v["rule"].as_str().unwrap().contains("stop it first"), "{v}");
}

#[test]
fn codex_is_told_to_message_its_agent() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let v = d.next_on(&engine, None, false, Host::Codex);
    let t1 = spawned(&v, &key, "implement");
    assert!(
        v["rule"]
            .as_str()
            .unwrap()
            .contains("Don't close the agent"),
        "{v}"
    );
    engine.submit(&t1, &done()).unwrap();
    engine
        .release_with(&t1, None, &worker("019a-77ee", Some(false)))
        .unwrap();
    let t2 = spawned(
        &d.next_on(&engine, None, false, Host::Codex),
        &key,
        "review",
    );
    engine.submit(&t2, &changes()).unwrap();
    let v = d.next_on(&engine, None, false, Host::Codex);
    spawned(&v, &key, "implement");
    assert_eq!(v["continue"]["worker_id"], "019a-77ee", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(rule.contains("send_input with id 019a-77ee"), "{rule}");
    assert!(rule.contains("resume_agent"), "{rule}");
    assert!(rule.contains("followup_task"), "{rule}");
}

#[test]
fn a_worker_id_that_could_carry_instructions_is_refused() {
    let repo = Repo::new(&[]);
    let (engine, _) = held(&repo);
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "x");
    let t1 = spawned(&d.next(&engine), &key, "implement");
    for bad in ["", "two words", "a\nb", &"x".repeat(201)] {
        let e = err(engine.release_with(&t1, None, &worker(bad, None)));
        assert!(e.contains("worker_id"), "{bad}: {e}");
    }
    assert!(
        engine
            .release_with(&t1, None, &worker("toolu_01AbC-9.x/y:z@1", None))
            .is_ok()
    );
}
