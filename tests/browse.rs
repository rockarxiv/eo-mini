//! Reading many items and long histories a page at a time, and the person's
//! notes for the next worker (review finding 7). `item_list` and
//! `item_timeline` only read and never answer with more than a page;
//! `item_note` keeps the person's words, which every later brief shows as
//! guidance and which change nothing else.

mod common;

use common::client::Client;
use common::work::*;
use common::*;
use eom::engine::NewItem;
use serde_json::json;

fn keys(v: &serde_json::Value) -> Vec<String> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn item_list_pages_and_filters_newest_first() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    for t in [
        "Add a greeting",
        "Fix the login",
        "Add a farewell",
        "Tidy the docs",
        "Fix the logout",
    ] {
        engine
            .create_item(&NewItem {
                title: t.into(),
                pipeline: Some("hold".into()),
                ..NewItem::default()
            })
            .unwrap();
    }
    let sql = |s: &str| engine.store.conn().execute(s, []).unwrap();
    sql(
        "UPDATE items SET state = 'done', outcome = 'success', step = NULL WHERE key IN ('APP-1', 'APP-2')",
    );
    sql(
        "UPDATE items SET pr_number = 7, pr_url = 'https://example.invalid/pr/7' WHERE key = 'APP-2'",
    );
    let mut c = Client::start(&repo.dir);

    // Pages of two, newest first, until there are no more.
    let (p1, err) = c.call("item_list", json!({ "limit": 2 }));
    assert!(!err, "{p1}");
    assert_eq!(keys(&p1), ["APP-5", "APP-4"]);
    let cursor = p1["next_cursor"].as_str().unwrap();
    let (p2, _) = c.call("item_list", json!({ "limit": 2, "cursor": cursor }));
    assert_eq!(keys(&p2), ["APP-3", "APP-2"]);
    let (p3, _) = c.call(
        "item_list",
        json!({ "limit": 2, "cursor": p2["next_cursor"] }),
    );
    assert_eq!(keys(&p3), ["APP-1"]);
    assert!(p3["next_cursor"].is_null(), "{p3}");
    assert_eq!(p3["rule"], "That's all of them.");

    // Filters, alone and together.
    let (v, _) = c.call("item_list", json!({ "state": "done" }));
    assert_eq!(keys(&v), ["APP-2", "APP-1"]);
    let (v, _) = c.call("item_list", json!({ "state": "active" }));
    assert_eq!(keys(&v), ["APP-5", "APP-4", "APP-3"]);
    let (v, _) = c.call("item_list", json!({ "has_pr": true }));
    assert_eq!(keys(&v), ["APP-2"]);
    assert_eq!(v["items"][0]["pr_number"], 7);
    let (v, _) = c.call("item_list", json!({ "query": "FIX THE" }));
    assert_eq!(keys(&v), ["APP-5", "APP-2"]);
    let (v, _) = c.call("item_list", json!({ "query": "fix", "state": "open" }));
    assert_eq!(keys(&v), ["APP-5"]);
    let (v, _) = c.call("item_list", json!({ "query": "app-3" }));
    assert_eq!(keys(&v), ["APP-3"]);
    let (v, _) = c.call(
        "item_list",
        json!({ "outcome": "success", "has_pr": false }),
    );
    assert_eq!(keys(&v), ["APP-1"]);
    // A wildcard in the text is only text.
    let (v, _) = c.call("item_list", json!({ "query": "%" }));
    assert!(keys(&v).is_empty(), "{v}");

    // A page is never larger than its cap.
    let (v, _) = c.call("item_list", json!({ "limit": 100000 }));
    assert_eq!(keys(&v).len(), 5);

    // Mistakes are refused plainly.
    let (v, err) = c.call("item_list", json!({ "state": "sleeping" }));
    assert!(err, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't one of"), "{v}");
    let (v, err) = c.call("item_list", json!({ "cursor": "APP-3" }));
    assert!(err, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("isn't a cursor"),
        "{v}"
    );
}

/// Five items on the quiet `hold` pipeline, by title and description.
fn described(engine: &eom::engine::Engine) {
    let long = format!(
        "{} The session cookie is dropped\nwhen the login page reloads. {}",
        "Some words before it.".repeat(20),
        "Some words after it.".repeat(20)
    );
    for (title, body) in [
        ("Keep people signed in", long.as_str()),
        ("Fix the login", "The login button does nothing."),
        ("Tidy the docs", "100% of them, in_order."),
        ("Ավելացնել ՈՂՋՈՒՅՆ", "Показать ПРИВЕТСТВИЕ на главной."),
        ("Add a farewell", "After APP-2, on the LOGIN page too."),
    ] {
        engine
            .create_item(&NewItem {
                title: title.into(),
                body: body.into(),
                pipeline: Some("hold".into()),
                ..NewItem::default()
            })
            .unwrap();
    }
}

#[test]
fn item_list_searches_descriptions_and_says_where_it_found_the_text() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    described(&engine);
    let mut c = Client::start(&repo.dir);

    // Newest first, whatever part of the item holds the text. The title
    // comes before the description, and needs no excerpt.
    let (v, err) = c.call("item_list", json!({ "query": "Login" }));
    assert!(!err, "{v}");
    assert_eq!(keys(&v), ["APP-5", "APP-2", "APP-1"]);
    assert_eq!(v["items"][0]["found_in"], "description");
    assert_eq!(
        v["items"][0]["excerpt"],
        "After APP-2, on the LOGIN page too."
    );
    assert_eq!(v["items"][1]["found_in"], "title");
    assert!(v["items"][1].get("excerpt").is_none(), "{v}");
    // A long description gives only the words around the match.
    let words = v["items"][2]["excerpt"].as_str().unwrap();
    assert!(
        words.contains("dropped when the login page reloads."),
        "{words}"
    );
    assert!(words.starts_with('…') && words.ends_with('…'), "{words}");
    assert!(words.chars().count() <= eom::browse::EXCERPT_MAX + 2);

    // Paging and the other filters work the same over what was found.
    let (p1, _) = c.call("item_list", json!({ "query": "login", "limit": 2 }));
    assert_eq!(keys(&p1), ["APP-5", "APP-2"]);
    let (p2, _) = c.call(
        "item_list",
        json!({ "query": "login", "limit": 2, "cursor": p1["next_cursor"] }),
    );
    assert_eq!(keys(&p2), ["APP-1"]);
    assert!(p2["next_cursor"].is_null(), "{p2}");
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'done', outcome = 'success', step = NULL WHERE key = 'APP-1'",
            [],
        )
        .unwrap();
    let (v, _) = c.call("item_list", json!({ "query": "login", "state": "done" }));
    assert_eq!(keys(&v), ["APP-1"]);

    // An item is found by its key and by what mentions the key.
    let (v, _) = c.call("item_list", json!({ "query": "app-2" }));
    assert_eq!(keys(&v), ["APP-5", "APP-2"]);
    assert_eq!(v["items"][1]["found_in"], "key");

    // A line break in either text doesn't matter, nor does case in any
    // script, and wildcards are only text.
    for (text, found) in [
        ("cookie is  dropped when", "APP-1"),
        ("is dropped\nwhen", "APP-1"),
        ("ողջույն", "APP-4"),
        ("приветствие", "APP-4"),
        ("100% OF", "APP-3"),
        ("in_order", "APP-3"),
    ] {
        let (v, _) = c.call("item_list", json!({ "query": text }));
        assert_eq!(keys(&v), [found], "{text}: {v}");
    }
    for text in ["inxorder", "1%them"] {
        let (v, _) = c.call("item_list", json!({ "query": text }));
        assert!(keys(&v).is_empty(), "{text}: {v}");
    }

    // Without text to look for, nothing says where it was found.
    let (v, _) = c.call("item_list", json!({ "query": "  " }));
    assert_eq!(keys(&v).len(), 5);
    assert!(v["items"][0].get("found_in").is_none(), "{v}");
}

#[test]
fn the_terminal_lists_and_searches_items_as_the_tool_does() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    described(&engine);
    engine
        .store
        .conn()
        .execute("UPDATE items SET state = 'done', outcome = 'success', step = NULL, pr_number = 7 WHERE key = 'APP-2'", [])
        .unwrap();

    let out = eom(&repo.dir, &["item", "list", "login", "--limit", "2"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = text(&out);
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].starts_with("APP-5  Add a farewell  open"),
        "{said}"
    );
    assert_eq!(
        lines[1],
        "      description: After APP-2, on the LOGIN page too."
    );
    assert_eq!(lines[2], "APP-2  Fix the login  done (success), PR 7");
    assert_eq!(
        lines[3],
        "There are more: add --cursor c2 to the same command."
    );
    let more = text(&eom(
        &repo.dir,
        &["item", "list", "login", "--limit", "2", "--cursor", "c2"],
    ));
    assert!(more.starts_with("APP-1  "), "{more}");
    assert!(!more.contains("There are more"), "{more}");

    // The same filters, and the same answer as JSON.
    let out = eom(
        &repo.dir,
        &[
            "item", "list", "--state", "done", "--has-pr", "true", "--json",
        ],
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(keys(&v), ["APP-2"]);

    let none = eom(&repo.dir, &["item", "list", "nothing like it"]);
    assert!(none.status.success());
    assert_eq!(text(&none).trim(), "No items match.");
    let wrong = eom(&repo.dir, &["item", "list", "--state", "sleeping"]);
    assert_eq!(wrong.status.code(), Some(1), "{}", text(&wrong));
    assert!(text(&wrong).contains("isn't one of"), "{}", text(&wrong));
}

#[test]
fn item_timeline_pages_newest_first_and_cuts_long_values() {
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
    // Let the worktree job finish first, so the notes below are the newest
    // events on slow machines too.
    wait_for_step(&engine, &key, "look");
    let id = engine.item(&key).unwrap().id;
    let long = "x".repeat(50_000);
    for n in 0..5 {
        engine
            .store
            .conn()
            .execute(
                "INSERT INTO events (item_id, at, kind, data) VALUES (?1, ?2, 'test_note', ?3)",
                rusqlite::params![
                    id,
                    4_000_000_000_000i64 + n,
                    json!({ "n": n, "said": long }).to_string()
                ],
            )
            .unwrap();
    }
    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call("item_timeline", json!({ "key": key, "limit": 3 }));
    assert!(!err, "{v}");
    let events = v["events"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["data"]["n"], 4, "{v}");
    assert_eq!(events[2]["data"]["n"], 2, "{v}");
    let said = events[0]["data"]["said"].as_str().unwrap();
    assert!(said.len() < 1100, "{}", said.len());
    assert!(said.ends_with("(cut; `eom log` has it whole)"), "{said}");
    assert!(v.to_string().len() < 10_000);

    let (older, _) = c.call(
        "item_timeline",
        json!({ "key": key, "limit": 3, "cursor": v["next_cursor"] }),
    );
    let events = older["events"].as_array().unwrap();
    assert_eq!(events[0]["data"]["n"], 1, "{older}");
    assert_eq!(events[1]["data"]["n"], 0, "{older}");
    // Then the item's own events, from its creation on.
    assert!(
        older["next_cursor"].is_string() || events.len() > 2,
        "{older}"
    );

    let (v, err) = c.call("item_timeline", json!({ "key": "APP-99" }));
    assert!(err, "{v}");
}

#[test]
fn a_person_note_reaches_the_next_brief_and_changes_nothing_else() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = create(&engine, &d, "Add a greeting");
    wait_for_step(&engine, &key, "implement");

    let mut c = Client::start(&repo.dir);
    let (v, err) = c.call("item_note", json!({ "item": key, "quote": "  " }));
    assert!(err, "{v}");
    let (v, err) = c.call(
        "item_note",
        json!({ "item": key, "quote": "Keep the old greeting as a fallback." }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["status"], "noted");
    // A note moves nothing on.
    assert_eq!(step(&engine, &key).as_deref(), Some("implement"));

    let tok = lease(&engine, &d, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let notes = &b["person_notes"];
    assert_eq!(
        notes["notes"][0]["note"], "Keep the old greeting as a fallback.",
        "{b}"
    );
    assert_eq!(notes["notes"][0]["via"], "mcp");
    assert!(notes["notes"][0]["at"].is_string());
    assert!(notes["rule"].as_str().unwrap().contains("don't change"));
    // The instructions and the results the worker may give stay as they were.
    assert!(!b["instructions"].as_str().unwrap().contains("fallback"));

    // Once the item ends, a note would reach no one.
    engine
        .store
        .conn()
        .execute(
            "UPDATE items SET state = 'done', outcome = 'abandoned', step = NULL WHERE key = ?1",
            [&key],
        )
        .unwrap();
    let (v, err) = c.call("item_note", json!({ "item": key, "quote": "Too late" }));
    assert!(err, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("already ended"),
        "{v}"
    );
}
