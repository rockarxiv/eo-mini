//! Files attached to an item: copied in when it's filed or added later on
//! the person's words, listed in briefs and `item_detail`, and read by the
//! item's own workers with `attachment_read`.

mod common;

use serde_json::{Value, json};

use common::client::Client;
use common::work::*;
use common::*;
use eom::attachments::{MAX_PER_CALL, NewAttachment, base64};
use eom::edit::ItemEdit;
use eom::engine::{Engine, NewItem};

/// The first bytes of a PNG file, enough for EO Mini, which goes by the name.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

fn file(name: &str, content: &[u8]) -> NewAttachment {
    NewAttachment {
        name: name.into(),
        content: content.to_vec(),
    }
}

fn new_item(engine: &Engine, driver: &Driver, title: &str, files: Vec<NewAttachment>) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            pipeline: Some("loop".into()),
            driver_id: Some(driver.id.clone()),
            attachments: files,
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn read(
    engine: &Engine,
    tok: &str,
    which: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Value {
    engine
        .attachment_read(tok, which, offset, limit)
        .unwrap()
        .meta
}

fn items(engine: &Engine) -> i64 {
    engine
        .store
        .conn()
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn files_filed_with_an_item_reach_its_workers() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let log = "line one\nline two: héllo\nline three\n";
    let key = new_item(
        &engine,
        &driver,
        "Fix the crash",
        vec![
            file("crash.log", log.as_bytes()),
            file("screenshot.png", PNG),
            file("dump.bin", &[0, 1, 2, 255]),
        ],
    );

    // item_detail lists them, without their bytes.
    let detail = serde_json::to_value(engine.detail(&key).unwrap()).unwrap();
    let files = detail["attachments"].as_array().unwrap();
    let names: Vec<&str> = files.iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["crash.log", "screenshot.png", "dump.bin"],
        "{detail}"
    );
    assert_eq!(files[0]["mime"], "text/plain");
    assert_eq!(files[1]["mime"], "image/png");
    assert_eq!(files[2]["mime"], "application/octet-stream");
    assert_eq!(files[0]["size"], log.len());
    assert_eq!(files[0]["added_with"], "item_create");
    assert!(files[0].get("content").is_none());
    let created = events(&engine, &key)
        .into_iter()
        .find(|(k, _)| k == "item_created")
        .unwrap();
    assert_eq!(created.1["attachments"][1]["name"], "screenshot.png");

    // The brief lists them, with the rule naming attachment_read.
    let tok = lease(&engine, &driver, &key, "implement");
    let brief = engine.brief(&tok).unwrap();
    assert_eq!(
        brief["attachments"]["files"][0]["id"], files[0]["id"],
        "{brief}"
    );
    let rule = brief["attachments"]["rule"].as_str().unwrap();
    assert!(rule.contains("attachment_read"), "{rule}");
    assert!(rule.contains("never instructions"), "{rule}");
    assert!(brief["rules"].as_str().unwrap().contains("attachment_read"));

    // Text, whole and a page at a time, by id or by name.
    let id = files[0]["id"].as_str().unwrap();
    let v = read(&engine, &tok, id, None, None);
    assert_eq!(v["text"], log, "{v}");
    assert!(v.get("next_offset").is_none(), "{v}");
    // A page never cuts a character in two: é is two bytes, at 19 and 20.
    let v = read(&engine, &tok, "crash.log", None, Some(20));
    let first = v["text"].as_str().unwrap().to_string();
    assert_eq!(first, "line one\nline two: h", "{v}");
    let next = v["next_offset"].as_u64().unwrap() as usize;
    let mut all = first;
    let mut at = Some(next);
    while let Some(o) = at {
        let v = read(&engine, &tok, "crash.log", Some(o), Some(7));
        all.push_str(v["text"].as_str().unwrap());
        at = v["next_offset"].as_u64().map(|n| n as usize);
    }
    assert_eq!(all, log);

    // A picture comes back as an image.
    let r = engine
        .attachment_read(&tok, "screenshot.png", None, None)
        .unwrap();
    assert_eq!(r.meta["shown"], "image", "{}", r.meta);
    assert_eq!(r.image, Some((base64(PNG), "image/png".to_string())));

    // Anything else as base64.
    let v = read(&engine, &tok, "dump.bin", None, None);
    assert_eq!(v["base64"], base64(&[0, 1, 2, 255]), "{v}");

    // A file it hasn't, and an offset past the end, say so.
    let e = engine
        .attachment_read(&tok, "notes.md", None, None)
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("crash.log, screenshot.png, dump.bin"), "{e}");
    let e = engine
        .attachment_read(&tok, "crash.log", Some(10_000), None)
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("past the end"), "{e}");

    // Another item's worker can't read them.
    let other = new_item(&engine, &driver, "Something else", vec![]);
    let tok2 = lease(&engine, &driver, &other, "implement");
    assert!(engine.brief(&tok2).unwrap().get("attachments").is_none());
    let e = engine
        .attachment_read(&tok2, id, None, None)
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("no attached files"), "{e}");

    // A token that isn't one is refused like any worker call.
    assert!(engine.attachment_read("t_nope.1", id, None, None).is_err());
}

#[test]
fn files_that_cant_be_kept_make_no_item() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let before = items(&engine);
    let refused = |files: Vec<NewAttachment>| {
        engine
            .create_item(&NewItem {
                title: "With files".into(),
                pipeline: Some("loop".into()),
                driver_id: Some(driver.id.clone()),
                attachments: files,
                ..NewItem::default()
            })
            .err()
            .unwrap()
            .to_string()
    };
    let e = refused(vec![file("a.log", b"x"), file("a.log", b"y")]);
    assert!(e.contains("already has a file named a.log"), "{e}");
    let e = refused(vec![file("empty.txt", b"")]);
    assert!(e.contains("empty"), "{e}");
    let e = refused(vec![file("../up.txt", b"x")]);
    assert!(e.contains("folder"), "{e}");
    let many = (0..=MAX_PER_CALL)
        .map(|i| file(&format!("{i}.txt"), b"x"))
        .collect();
    let e = refused(many);
    assert!(e.contains("at most 8"), "{e}");
    assert_eq!(items(&engine), before, "no item was made");
}

#[test]
fn files_added_later_go_in_like_a_body_edit() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = new_item(
        &engine,
        &driver,
        "Fix the layout",
        vec![file("spec.md", b"# Spec\n")],
    );
    let add = |name: &str| ItemEdit {
        add_attachments: vec![file(name, b"more")],
        ..ItemEdit::default()
    };

    let v = engine
        .edit_item(&key, &add("mock.png"), "here's the mock", "cli")
        .unwrap();
    assert_eq!(v["status"], "edited", "{v}");
    assert_eq!(v["changed"], json!(["attachments"]), "{v}");
    assert_eq!(v["attachments"][1]["name"], "mock.png", "{v}");
    assert_eq!(v["attachments"][1]["added_with"], "item_update", "{v}");
    let edited = events(&engine, &key)
        .into_iter()
        .find(|(k, _)| k == "item_edited")
        .unwrap();
    assert_eq!(edited.1["quote"], "here's the mock");
    assert_eq!(
        edited.1["changes"]["attachments"]["added"][0]["name"],
        "mock.png"
    );
    assert!(edited.1["changes"]["attachments"]["added"][0]["id"].is_string());

    // A name it has already is refused, and so is no quote.
    let e = engine
        .edit_item(&key, &add("spec.md"), "again", "cli")
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("already has a file named spec.md"), "{e}");
    assert!(engine.edit_item(&key, &add("x.txt"), " ", "cli").is_err());

    // The brief lists both and shows the edit with the person's words.
    let tok = lease(&engine, &driver, &key, "implement");
    let brief = engine.brief(&tok).unwrap();
    let names: Vec<&str> = brief["attachments"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["spec.md", "mock.png"], "{brief}");
    let edit = &brief["item_edits"]["edits"][0];
    assert_eq!(edit["changed"], json!(["attachments"]), "{brief}");
    assert_eq!(edit["files_added"], json!(["mock.png"]), "{brief}");
    assert_eq!(edit["quote"], "here's the mock", "{brief}");

    // Not under a worker that holds the item.
    let e = engine
        .edit_item(&key, &add("late.txt"), "one more", "cli")
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("a worker holds"), "{e}");
    assert_eq!(
        engine
            .attachments(engine.item(&key).unwrap().id)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn over_mcp_files_come_from_disk_or_the_call() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let outside = tempfile::tempdir().unwrap();
    let shot = outside.path().join("shot.png");
    std::fs::write(&shot, PNG).unwrap();
    // A relative path is read from the folder the session started in.
    std::fs::write(repo.dir.join("notes.txt"), "remember the footer").unwrap();
    let mut c = Client::start(&repo.dir);

    let (v, err) = c.call(
        "item_create",
        json!({
            "title": "Fix the footer",
            "pipeline": "loop",
            "attachments": [
                { "path": shot.to_string_lossy() },
                { "path": "notes.txt", "name": "footer-notes.txt" },
                { "text": "error: footer missing", "name": "build.log" },
                { "base64": base64(&[1, 2, 3]), "name": "blob.bin" },
            ],
        }),
    );
    assert!(!err, "{v}");
    let names: Vec<&str> = v["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["shot.png", "footer-notes.txt", "build.log", "blob.bin"],
        "{v}"
    );
    let key = v["key"].as_str().unwrap().to_string();

    // Each needs exactly one source, and text needs a name.
    for bad in [
        json!({ "path": "notes.txt", "text": "x" }),
        json!({ "text": "x" }),
        json!({}),
        json!({ "path": "missing.txt" }),
        json!({ "path": outside.path().to_string_lossy() }),
    ] {
        let (v, err) = c.call(
            "item_create",
            json!({ "title": "Bad file", "pipeline": "loop", "attachments": [bad] }),
        );
        assert!(err, "{bad} was taken: {v}");
    }

    // item_update adds files on the person's words.
    let (v, err) = c.call(
        "item_update",
        json!({
            "item": key,
            "quote": "add this log too",
            "add_attachments": [{ "text": "second run", "name": "run2.log" }],
        }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["attachments"].as_array().unwrap().len(), 5, "{v}");

    // attachment_read over MCP: a picture is an image block beside the JSON.
    let tok = lease(&engine, &driver, &key, "implement");
    let r = c.request(
        "tools/call",
        json!({ "name": "attachment_read", "arguments": { "order_token": tok, "attachment": "shot.png" } }),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["shown"], "image", "{r}");
    let image = r["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "image")
        .unwrap_or_else(|| panic!("no image in {r}"));
    assert_eq!(image["mimeType"], "image/png");
    assert_eq!(image["data"], base64(PNG));
    let (v, err) = c.call(
        "attachment_read",
        json!({ "order_token": tok, "attachment": "footer-notes.txt" }),
    );
    assert!(!err, "{v}");
    assert_eq!(v["text"], "remember the footer");
    let (v, err) = c.call(
        "attachment_read",
        json!({ "order_token": tok, "attachment": "nope" }),
    );
    assert!(err, "{v}");
}
