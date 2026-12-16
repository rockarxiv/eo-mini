//! Changing an item after it was filed (`item_update`): its title and body
//! while no worker holds it and it isn't in review, and what it waits for,
//! its branch and its base branch while it waits to start.

mod common;

use serde_json::json;

use common::client::Client;
use common::work::*;
use common::*;
use eom::edit::ItemEdit;
use eom::engine::{Engine, NewItem};

fn new_item(engine: &Engine, title: &str, driver: Option<&Driver>, blocked_by: &[&str]) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            pipeline: Some("loop".into()),
            driver_id: driver.map(|d| d.id.clone()),
            blocked_by: blocked_by.iter().map(|s| s.to_string()).collect(),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn edit(engine: &Engine, key: &str, e: ItemEdit) -> anyhow::Result<serde_json::Value> {
    engine.edit_item(key, &e, "change it please", "cli")
}

fn refused(engine: &Engine, key: &str, e: ItemEdit) -> String {
    edit(engine, key, e).unwrap_err().to_string()
}

fn blocker_keys(engine: &Engine, key: &str) -> Vec<(String, Option<String>)> {
    let mut stmt = engine
        .store
        .conn()
        .prepare(
            "SELECT bi.key, b.step FROM item_blockers b JOIN items bi ON bi.id = b.blocker_id
             WHERE b.item_id = (SELECT id FROM items WHERE key = ?1) ORDER BY bi.id",
        )
        .unwrap();
    stmt.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn the_title_and_body_change_until_a_worker_or_a_review_holds_the_item() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(&engine, "Add a greting", Some(&driver), &[]);
    assert_eq!(step(&engine, &key).as_deref(), Some("implement"));

    // A typo fixed and the body filled in, before any worker has it.
    let v = edit(
        &engine,
        &key,
        ItemEdit {
            title: Some("  Add a greeting  ".into()),
            body: Some("Say hello on the home page.".into()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["status"], "edited", "{v}");
    assert_eq!(v["changed"], json!(["title", "body"]), "{v}");
    let item = engine.item(&key).unwrap();
    assert_eq!(item.title, "Add a greeting");
    assert_eq!(item.body, "Say hello on the home page.");
    let edited = events(&engine, &key)
        .into_iter()
        .find(|(k, _)| k == "item_edited")
        .expect("the edit is logged");
    assert_eq!(edited.1["quote"], "change it please", "{:?}", edited.1);
    assert_eq!(edited.1["changes"]["title"]["from"], "Add a greting");

    // The same again changes nothing and writes nothing.
    let v = edit(
        &engine,
        &key,
        ItemEdit {
            title: Some("Add a greeting".into()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["status"], "unchanged", "{v}");
    let logged = events(&engine, &key)
        .iter()
        .filter(|(k, _)| k == "item_edited")
        .count();
    assert_eq!(logged, 1);

    // The worker's brief has the new text and the person's words.
    let tok = lease(&engine, &driver, &key, "implement");
    let brief = engine.brief(&tok).unwrap();
    assert!(
        brief["instructions"]
            .as_str()
            .unwrap()
            .contains("Say hello on the home page."),
        "{brief}"
    );
    assert_eq!(
        brief["item_edits"]["edits"][0]["quote"], "change it please",
        "{brief}"
    );
    assert_eq!(
        brief["item_edits"]["edits"][0]["changed"],
        json!(["title", "body"]),
        "{brief}"
    );

    // Not under a worker that holds it.
    let e = refused(
        &engine,
        &key,
        ItemEdit {
            body: Some("Something else".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("a worker holds"), "{e}");
    assert_eq!(
        engine.item(&key).unwrap().body,
        "Say hello on the home page."
    );

    // Not in review.
    done(&engine, &tok, "Add a greeting");
    assert_eq!(step(&engine, &key).as_deref(), Some("review"));
    let e = refused(
        &engine,
        &key,
        ItemEdit {
            title: Some("Add two greetings".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("in review"), "{e}");

    // Not once it has ended.
    let tok = lease(&engine, &driver, &key, "review");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "fine" }))
        .unwrap();
    assert_eq!(engine.item(&key).unwrap().state, "done");
    let e = refused(
        &engine,
        &key,
        ItemEdit {
            title: Some("Too late".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("already ended"), "{e}");
}

#[test]
fn what_an_item_waits_for_changes_until_it_starts() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let a = new_item(&engine, "First", None, &[]);
    let b = new_item(&engine, "Second", None, &[&a]);
    let c = new_item(&engine, "Third", None, &[&b]);
    let d = new_item(&engine, "Fourth", None, &[]);
    assert_eq!(engine.item(&b).unwrap().state, "blocked");

    // The person's words are needed, and something to change.
    let e = engine
        .edit_item(&b, &ItemEdit::default(), "  ", "cli")
        .unwrap_err()
        .to_string();
    assert!(e.contains("person's own words"), "{e}");
    let e = refused(&engine, &b, ItemEdit::default());
    assert!(e.contains("say what to change"), "{e}");

    // Refused, with nothing written: itself, an item that isn't there, a
    // loop, removing what it doesn't wait for, a step the blocker lacks.
    let add = |k: &str| ItemEdit {
        add_blocked_by: vec![k.to_string()],
        ..ItemEdit::default()
    };
    assert!(refused(&engine, &b, add(&b)).contains("itself"));
    assert!(refused(&engine, &b, add("APP-99")).contains("isn't an item"));
    let e = refused(&engine, &a, add(&c));
    assert!(e.contains("has started already"), "{e}");
    let e = refused(&engine, &b, add(&c));
    assert!(e.contains("neither would ever start"), "{e}");
    assert!(e.contains(&c), "{e}");
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            remove_blocked_by: vec![d.clone()],
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("doesn't wait for"), "{e}");
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            add_blocked_by: vec![d.clone()],
            blocker_steps: [(d.clone(), "nowhere".to_string())].into(),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("has no step nowhere"), "{e}");
    assert_eq!(blocker_keys(&engine, &b), vec![(a.clone(), None)]);

    // Added, and one changed to wait for a step.
    let v = edit(
        &engine,
        &b,
        ItemEdit {
            add_blocked_by: vec![d.clone(), a.clone()],
            blocker_steps: [(a.clone(), "review".to_string())].into(),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["status"], "edited", "{v}");
    assert_eq!(
        blocker_keys(&engine, &b),
        vec![(a.clone(), Some("review".into())), (d.clone(), None)]
    );
    let waiting = v["waiting_on"].as_str().unwrap();
    assert!(waiting.contains(&format!("{a} to reach review")), "{v}");
    assert!(waiting.contains(&format!("{d} to finish")), "{v}");

    // It can stack on one item only.
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            add_blocked_by: vec![d.clone()],
            blocker_steps: [(d.clone(), "review".to_string())].into(),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("stacked on one other item only"), "{e}");

    // Removing what's left starts it.
    let v = edit(
        &engine,
        &b,
        ItemEdit {
            remove_blocked_by: vec![a.clone(), d.clone()],
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["state"], "open", "{v}");
    assert_eq!(step(&engine, &b).as_deref(), Some("implement"));
    assert!(v["notes"].to_string().contains("started"), "{v}");
    assert!(blocker_keys(&engine, &b).is_empty());
    let started = events(&engine, &b)
        .into_iter()
        .any(|(k, _)| k == "item_unblocked");
    assert!(started);

    // Once started, what it waits for is fixed.
    let e = refused(&engine, &b, add(&d));
    assert!(e.contains("has started already"), "{e}");
    // C still waits for B.
    assert_eq!(engine.item(&c).unwrap().state, "blocked");
}

#[test]
fn the_branch_and_base_branch_change_until_it_starts() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let a = new_item(&engine, "First", None, &[]);
    let b = new_item(&engine, "Second", None, &[&a]);
    let first = engine.item(&b).unwrap().branch.unwrap();
    assert!(first.ends_with(&format!("/{b}")), "{first}");
    let prefix = first.trim_end_matches(&format!("/{b}")).to_string();

    let v = edit(
        &engine,
        &b,
        ItemEdit {
            ticket: Some("PROJ-7".into()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["branch"], format!("{prefix}/PROJ-7"), "{v}");
    assert_eq!(engine.item(&b).unwrap().ticket.as_deref(), Some("PROJ-7"));

    let e = refused(
        &engine,
        &b,
        ItemEdit {
            branch: Some("x".into()),
            ticket: Some("Y-1".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("not both"), "{e}");
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            branch: Some("bad..name".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("can't be a branch name"), "{e}");
    // A's branch is taken.
    let a_branch = engine.item(&a).unwrap().branch.unwrap();
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            branch: Some(a_branch),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("already worked on the branch"), "{e}");

    // Back to <prefix>/<KEY>.
    edit(
        &engine,
        &b,
        ItemEdit {
            ticket: Some(String::new()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    let item = engine.item(&b).unwrap();
    assert_eq!(item.branch.as_deref(), Some(first.as_str()));
    assert_eq!(item.ticket, None);

    // Its own base: it must be there, and "" goes back to the repository's.
    let e = refused(
        &engine,
        &b,
        ItemEdit {
            base_branch: Some("release/9".into()),
            ..ItemEdit::default()
        },
    );
    assert!(e.contains("isn't a branch"), "{e}");
    git(&repo.dir, &["branch", "release/1"]);
    let v = edit(
        &engine,
        &b,
        ItemEdit {
            base_branch: Some("release/1".into()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(v["base_branch"], "release/1", "{v}");
    edit(
        &engine,
        &b,
        ItemEdit {
            base_branch: Some(String::new()),
            ..ItemEdit::default()
        },
    )
    .unwrap();
    assert_eq!(engine.item(&b).unwrap().base_branch, None);

    // A started item keeps its branch and base.
    for e in [
        ItemEdit {
            branch: Some("feature/late".into()),
            ..ItemEdit::default()
        },
        ItemEdit {
            base_branch: Some("release/1".into()),
            ..ItemEdit::default()
        },
    ] {
        let why = refused(&engine, &a, e);
        assert!(why.contains("has started already"), "{why}");
    }
}

#[test]
fn item_update_over_mcp_needs_the_persons_words() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let a = new_item(&engine, "First", None, &[]);
    let b = new_item(&engine, "Second", None, &[&a]);
    let mut c = Client::start(&repo.dir);

    let (v, err) = c.call(
        "item_update",
        json!({ "item": b, "quote": "", "title": "Renamed" }),
    );
    assert!(err, "{v}");
    let (v, err) = c.call(
        "item_update",
        json!({
            "item": b,
            "quote": "make it wait for review only, and rename it",
            "title": "Second, renamed",
            "add_blocked_by": [{ "item": a, "step": "review" }],
        }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["status"], "edited", "{v}");
    assert_eq!(engine.item(&b).unwrap().title, "Second, renamed");
    assert_eq!(
        blocker_keys(&engine, &b),
        vec![(a.clone(), Some("review".into()))]
    );
}
