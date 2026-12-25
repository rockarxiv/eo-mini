//! Phase 7: the read-only overview the tray shows, read from the registry
//! and the project's store as `eom status` reads them.

mod common;

use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};
use eom::overview::{Progress, overview};
use serde_json::json;

fn create_loop(engine: &Engine, driver: &Driver, title: &str) -> String {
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

#[test]
fn the_overview_splits_items_into_needs_you_and_running() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);

    // In review: one step of the loop's two done.
    let reviewing = create_loop(&engine, &driver, "Reuse the implementer across laps");
    let tok = lease(&engine, &driver, &reviewing, "implement");
    done(&engine, &tok, "Reuse it");
    // The worker asked the person something.
    let asking = create_loop(&engine, &driver, "Item attachments");
    let tok = lease(&engine, &driver, &asking, "implement");
    engine.ask(&tok, "Which folder?").unwrap();
    // Filed, waiting for the session to pick it up.
    let waiting = create_loop(&engine, &driver, "Plan step before implement");

    let me = engine.project.info().unwrap();
    let o = overview(eom::ids::now_ms()).unwrap();
    let p = o
        .projects
        .iter()
        .find(|p| p.id == me.id)
        .expect("the project is in the overview");
    assert_eq!(p.name, me.name);

    assert_eq!(p.needs_you.len(), 1, "{:?}", p.needs_you);
    let n = &p.needs_you[0];
    assert_eq!(n.key, asking);
    assert_eq!(n.title, "Item attachments");
    assert_eq!(n.label, "question for you");
    assert_eq!(n.progress, None);

    let keys: Vec<&str> = p.running.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, [reviewing.as_str(), waiting.as_str()]);
    let r = &p.running[0];
    assert_eq!(r.label, "review");
    assert_eq!(r.progress, Some(Progress { done: 1, of: 2 }));
    assert_eq!(r.pr, None, "no PR yet, so nothing to open");
    let w = &p.running[1];
    assert_eq!(w.label, "implement");
    assert_eq!(w.progress, Some(Progress { done: 0, of: 2 }));

    // Sent back from review and asking: the card moves to needs you.
    let tok = lease(&engine, &driver, &reviewing, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "One thing.", "changes": ["Rename it."] }),
        )
        .unwrap();
    let tok = lease(&engine, &driver, &reviewing, "implement");
    engine.ask(&tok, "Which name?").unwrap();
    let o = overview(eom::ids::now_ms()).unwrap();
    let p = o.projects.iter().find(|p| p.id == me.id).unwrap();
    let card = p.needs_you.iter().find(|c| c.key == reviewing).unwrap();
    assert_eq!(card.label, "question for you");
    assert_eq!(card.step.as_deref(), Some("needs-attention"));
    assert!(p.running.iter().all(|c| c.key != reviewing));
}

#[test]
fn an_item_with_a_pr_carries_its_page() {
    let (repo, gh) = common::delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = common::delivery::watching(&engine, &driver, &repo, &gh);
    let me = engine.project.info().unwrap();
    let card = || {
        let o = overview(eom::ids::now_ms()).unwrap();
        let p = o.projects.into_iter().find(|p| p.id == me.id).unwrap();
        p.running.into_iter().find(|c| c.key == key).unwrap()
    };
    let c = card();
    assert_eq!(c.label, "watching PR #1");
    let pr = c.pr.expect("the PR's page");
    assert_eq!(pr.number, 1);
    assert_eq!(Some(pr.url), engine.item(&key).unwrap().pr_url);

    // An address that isn't this PR's page is never offered.
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET pr_url = 'https://evil.example/' WHERE key = ?1",
            [key.as_str()],
        )
        .unwrap();
    assert_eq!(card().pr, None);
}

#[test]
fn reading_the_overview_changes_nothing() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_loop(&engine, &driver, "x");
    let events = |e: &Engine| -> i64 {
        e.store
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap()
    };
    let before = (events(&engine), step(&engine, &key));
    overview(eom::ids::now_ms()).unwrap();
    overview(eom::ids::now_ms()).unwrap();
    assert_eq!((events(&engine), step(&engine, &key)), before);
}
