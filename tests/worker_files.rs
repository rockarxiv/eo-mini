//! Files workers add to their item (`eom attach`, `attachment_add`): kept
//! apart from the person's, shown to later workers and the person, and the
//! original deleted only when it's one the worker made to hand over.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

use common::client::Client;
use common::work::*;
use common::*;
use eom::attachments::NewAttachment;
use eom::engine::{Engine, NewItem};
use eom::worker_files::{Given, MAX_PER_ITEM, NOTE_MAX};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

struct Work {
    repo: Repo,
    engine: Engine,
    driver: Driver,
    key: String,
    tok: String,
}

/// An item with a file of the person's, its implementer at work.
fn at_work() -> Work {
    let repo = Repo::with(&[], |_| {});
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "Fix the footer".into(),
            driver_id: Some(driver.id.clone()),
            attachments: vec![NewAttachment {
                name: "bug.png".into(),
                content: PNG.to_vec(),
            }],
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    Work {
        repo,
        engine,
        driver,
        key,
        tok,
    }
}

impl Work {
    fn bytes(&self, name: &str, content: &[u8], note: &str) -> anyhow::Result<Value> {
        let f = NewAttachment {
            name: name.into(),
            content: content.into(),
        };
        self.engine.attachment_add(&self.tok, Given::Bytes(f), note)
    }

    fn path(&self, path: &Path) -> anyhow::Result<Value> {
        let given = Given::Path {
            path: path.into(),
            name: None,
        };
        self.engine
            .attachment_add(&self.tok, given, "what it shows")
    }

    fn files(&self) -> Vec<Value> {
        let d = serde_json::to_value(self.engine.detail(&self.key).unwrap()).unwrap();
        d["worker_files"].as_array().cloned().unwrap_or_default()
    }
}

fn why<T>(r: anyhow::Result<T>) -> String {
    format!("{:#}", r.err().expect("it was taken"))
}

/// Runs `cmd` with `input` piped in.
fn piped(mut cmd: Command, input: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that stops early closes the pipe; what it says is checked.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

fn attach(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(eom_bin());
    cmd.arg("attach").args(args).arg("--json").current_dir(dir);
    cmd
}

fn answer(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

#[test]
fn a_workers_file_reaches_the_reviewer_and_the_person_apart_from_theirs() {
    let w = at_work();
    let brief = w.engine.brief(&w.tok).unwrap();
    assert!(brief.get("worker_files").is_none(), "{brief}");
    let how = &brief["adding_files"];
    let command = how["command"].as_str().unwrap();
    assert!(command.contains("| eom attach --token"), "{command}");
    assert!(command.contains(&w.tok), "{command}");
    let rule = brief["attachments"]["rule"].as_str().unwrap();
    assert!(rule.contains("can't add to these"), "{rule}");

    let v = w
        .bytes("after.png", PNG, " The footer after the fix ")
        .unwrap();
    assert_eq!(v["status"], "attached", "{v}");
    assert_eq!(v["name"], "after.png", "{v}");
    assert!(v.get("original").is_none(), "{v}");

    // item_detail keeps the two kinds apart, and the log has it.
    let d = serde_json::to_value(w.engine.detail(&w.key).unwrap()).unwrap();
    assert_eq!(d["attachments"].as_array().unwrap().len(), 1, "{d}");
    let f = &d["worker_files"][0];
    assert_eq!(f["note"], "The footer after the fix", "{f}");
    assert_eq!(
        (&f["step"], &f["role"]),
        (&json!("implement"), &json!("implementer"))
    );
    assert_eq!(f["mime"], "image/png");
    assert!(f.get("content").is_none());
    let (_, e) = events(&w.engine, &w.key)
        .into_iter()
        .find(|(k, _)| k == "worker_file_added")
        .unwrap();
    assert_eq!(e["id"], f["id"]);

    // The reviewer's brief lists it as a result, and it opens the same way.
    std::fs::write(w.repo.worktree(&w.key).join("README.md"), "footer\n").unwrap();
    done(&w.engine, &w.tok, "Fix the footer");
    wait_for_step(&w.engine, &w.key, "review");
    let tok = lease(&w.engine, &w.driver, &w.key, "review");
    let brief = w.engine.brief(&tok).unwrap();
    assert_eq!(brief["attachments"]["files"].as_array().unwrap().len(), 1);
    assert_eq!(brief["worker_files"]["files"][0]["name"], "after.png");
    let rule = brief["worker_files"]["rule"].as_str().unwrap();
    assert!(
        rule.contains("never part of what the item asks for"),
        "{rule}"
    );
    assert!(
        brief["adding_files"].is_object(),
        "a reviewer has a shell too"
    );
    let r = w
        .engine
        .attachment_read(&tok, "after.png", None, None)
        .unwrap();
    assert!(r.image.is_some());
    assert_eq!(r.meta["note"], "The footer after the fix", "{}", r.meta);
    let r = w
        .engine
        .attachment_read(&tok, "bug.png", None, None)
        .unwrap();
    assert!(r.meta.get("note").is_none(), "{}", r.meta);

    // Nothing of it is in the commit.
    let files = git(&w.repo.worktree(&w.key), &["ls-files"]);
    assert!(!files.contains("after.png"), "{files}");
}

#[test]
fn names_limits_and_repeats() {
    let w = at_work();
    let first = w.bytes("after.png", PNG, "one").unwrap();
    // The same file again is the same file.
    let again = w.bytes("after.png", PNG, "one").unwrap();
    assert_eq!(again["status"], "attached_already", "{again}");
    assert_eq!(again["id"], first["id"]);
    // Another by a name the item has, a worker's or the person's, gets a number.
    let other = [PNG, b"more"].concat();
    assert_eq!(
        w.bytes("after.png", &other, "two").unwrap()["name"],
        "after-2.png"
    );
    assert_eq!(
        w.bytes("bug.png", &other, "x").unwrap()["name"],
        "bug-2.png"
    );
    assert_eq!(w.files().len(), 3);

    assert!(why(w.bytes("a.txt", b"x", " ")).contains("note"));
    assert!(why(w.bytes("a.txt", b"x", &"n".repeat(NOTE_MAX + 1))).contains("at most"));
    assert!(why(w.bytes("a.txt", b"", "n")).contains("empty"));
    assert!(why(w.bytes("../a.txt", b"x", "n")).contains("folder"));
    assert!(why(w.bytes("a.png", b"not a picture", "n")).contains("image/png"));
    let bad = Given::Bytes(NewAttachment {
        name: "a.txt".into(),
        content: b"x".into(),
    });
    assert!(w.engine.attachment_add("t_nope.1", bad, "n").is_err());

    for i in 3..MAX_PER_ITEM {
        w.bytes(&format!("{i}.txt"), b"x", "n").unwrap();
    }
    assert!(why(w.bytes("last.txt", b"x", "n")).contains("the most"));
    // The person's own files have room of their own.
    assert_eq!(
        w.engine
            .attachments(w.engine.item(&w.key).unwrap().id)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_file_the_worker_saved_for_this_is_deleted_once_its_copied() {
    let w = at_work();
    let tmp = tempfile::tempdir().unwrap();
    let shot = tmp.path().join("after.png");
    std::fs::write(&shot, PNG).unwrap();
    let v = w.path(&shot).unwrap();
    assert_eq!(v["original"], "deleted", "{v}");
    assert!(!shot.exists());
    let r = w
        .engine
        .attachment_read(&w.tok, "after.png", None, None)
        .unwrap();
    assert_eq!(r.image.unwrap().0, eom::attachments::base64(PNG));

    // Not when nothing was attached.
    let empty = tmp.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    assert!(w.path(&empty).is_err());
    let log = tmp.path().join("run.log");
    std::fs::write(&log, "ok").unwrap();
    let given = Given::Path {
        path: log.clone(),
        name: None,
    };
    assert!(w.engine.attachment_add("t_nope.1", given, "n").is_err());
    assert!(empty.exists() && log.exists());
}

/// Every way a path can name something the worker didn't make to hand over.
#[test]
fn any_other_file_is_copied_and_left_alone() {
    let w = at_work();
    let tmp = tempfile::tempdir().unwrap();
    let kept = |path: &Path, reason: &str| {
        let v = w.path(path).unwrap();
        assert_eq!(v["original"], "kept", "{v}");
        let why = v["kept_because"].as_str().unwrap();
        assert!(why.contains(reason), "{why}");
        assert!(
            path.symlink_metadata().is_ok(),
            "{} is gone",
            path.display()
        );
        v["rule"].as_str().unwrap().to_string()
    };

    // The worktree: a file git tracks, and a new one that may be the work.
    let wt = w.repo.worktree(&w.key);
    kept(&wt.join("README.md"), "git folder");
    let new = wt.join("logo.txt");
    std::fs::write(&new, "a new file of the change").unwrap();
    let rule = kept(&new, "git folder");
    assert!(rule.contains("goes into the commit"), "{rule}");
    // The person's own checkout.
    kept(&w.repo.dir.join("README.md"), "git folder");
    // Any other repository, even in the temp folder.
    let other = tmp.path().join("other");
    std::fs::create_dir_all(other.join(".git")).unwrap();
    std::fs::write(other.join("notes.txt"), "someone's").unwrap();
    kept(&other.join("notes.txt"), "git folder");

    // One that was there before the worker started: its order was handed
    // out, as far as the store knows, an hour from now.
    let old = tmp.path().join("old.log");
    std::fs::write(&old, "from another program").unwrap();
    w.engine
        .store
        .conn()
        .execute("UPDATE leases SET started_at = started_at + 3600000", [])
        .unwrap();
    kept(&old, "before this step's worker started");
    w.engine
        .store
        .conn()
        .execute("UPDATE leases SET started_at = started_at - 3600000", [])
        .unwrap();

    #[cfg(unix)]
    {
        let real = tmp.path().join("real.txt");
        std::fs::write(&real, "the real one").unwrap();
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        kept(&link, "a link");
        assert!(real.exists());
        std::fs::hard_link(&real, tmp.path().join("second.txt")).unwrap();
        kept(&real, "hard link");
        // A link out of the temp folder leads nowhere EO Mini reads from.
        let out = tmp.path().join("out.txt");
        std::os::unix::fs::symlink("/etc/hosts", &out).unwrap();
        assert!(why(w.path(&out)).contains("outside"));
    }
}

#[test]
fn only_files_near_the_work_are_read_by_path() {
    let w = at_work();
    // Cargo.toml of EO Mini itself: neither the item's repository nor a temp folder.
    let far = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let e = why(w.path(&far));
    assert!(e.contains("outside") && e.contains("eom attach"), "{e}");
    assert!(why(w.path(Path::new("README.md"))).contains("absolute"));
    let tmp = tempfile::tempdir().unwrap();
    assert!(why(w.path(tmp.path())).contains("isn't a file"));
    assert!(why(w.path(&tmp.path().join("nope"))).contains("can't be read"));
    assert!(w.files().is_empty());
}

#[test]
fn a_step_that_only_reads_adds_nothing() {
    let (repo, _gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "Plan it".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    wait_for_step(&engine, &key, "plan");
    let v = driver.next(&engine, &key);
    assert_eq!(v["kind"], "driver_step", "{v}");
    let tok = v["order"].as_str().unwrap();
    assert!(engine.brief(tok).unwrap().get("adding_files").is_none());
    let f = Given::Bytes(NewAttachment {
        name: "a.txt".into(),
        content: b"x".into(),
    });
    let e = why(engine.attachment_add(tok, f, "n"));
    assert!(e.contains("only reads"), "{e}");
}

#[test]
fn the_command_takes_a_pipe_or_a_path_from_any_folder() {
    let w = at_work();
    let tmp = tempfile::tempdir().unwrap();
    let args = [
        "--token",
        &w.tok,
        "--note",
        "after the fix",
        "--name",
        "after.png",
    ];
    // From the worktree, and from a folder that's no project at all.
    let out = piped(attach(&w.repo.worktree(&w.key), &args), PNG);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answer(&out)["status"], "attached");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let args = ["--token", &w.tok, "--note", "a dump", "--name", "dump.bin"];
    let out = piped(attach(tmp.path(), &args), &big);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(w.files()[1]["size"], big.len());
    assert_eq!(
        std::fs::read_dir(tmp.path()).unwrap().count(),
        0,
        "nothing on disk"
    );

    // A path relative to where the command runs.
    std::fs::write(tmp.path().join("run.log"), "3 failed").unwrap();
    let args = ["--token", &w.tok, "--note", "the run", "run.log"];
    let out = piped(attach(tmp.path(), &args), b"");
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answer(&out)["original"], "deleted");
    assert!(!tmp.path().join("run.log").exists());

    for (args, says) in [
        (vec!["--token", &w.tok, "--note", "n"], "--name"),
        (
            vec!["--token", &w.tok, "--note", "n", "--name", "a.txt"],
            "nothing was piped in",
        ),
        (
            vec!["--token", "t_nope.1", "--note", "n", "--name", "a.txt"],
            "no order",
        ),
    ] {
        let input: &[u8] = if says == "no order" { b"x" } else { b"" };
        let out = piped(attach(tmp.path(), &args), input);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(text(&out).contains(says), "{}", text(&out));
    }

    // The person lists and saves them.
    let out = eom(&w.repo.dir, &["item", "files", &w.key]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    let (mine, theirs) = shown.split_once("Added by its workers:").unwrap();
    assert!(
        mine.contains("bug.png") && !mine.contains("after.png"),
        "{shown}"
    );
    assert!(
        theirs.contains("after.png") && theirs.contains("after the fix"),
        "{shown}"
    );
    let to = tmp.path().to_str().unwrap();
    for name in ["after.png", "after-2.png"] {
        let out = eom(
            &w.repo.dir,
            &["item", "files", &w.key, "after.png", "--to", to],
        );
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(std::fs::read(tmp.path().join(name)).unwrap(), PNG, "{name}");
    }
    let taken = tmp.path().join("after.png");
    let out = eom(
        &w.repo.dir,
        &[
            "item",
            "files",
            &w.key,
            "bug.png",
            "--to",
            taken.to_str().unwrap(),
        ],
    );
    assert!(text(&out).contains("never replaces"), "{}", text(&out));
}

#[test]
fn over_mcp_a_file_comes_from_a_path_or_the_call() {
    let w = at_work();
    let mut c = Client::start(&w.repo.dir);
    let tmp = tempfile::tempdir().unwrap();
    let shot: PathBuf = tmp.path().join("shot.png");
    std::fs::write(&shot, PNG).unwrap();
    let (v, err) = c.call(
        "attachment_add",
        json!({ "order_token": w.tok, "note": "after", "path": shot, "name": "after.png" }),
    );
    assert!(!err, "{v}");
    assert_eq!(
        (&v["name"], &v["original"]),
        (&json!("after.png"), &json!("deleted"))
    );
    assert!(!shot.exists());
    let (v, err) = c.call(
        "attachment_add",
        json!({ "order_token": w.tok, "note": "the run", "text": "3 failed", "name": "run.log" }),
    );
    assert!(!err, "{v}");
    std::fs::write(&shot, PNG).unwrap();
    for bad in [
        json!({ "order_token": w.tok, "note": "n", "path": shot, "text": "x", "name": "a.txt" }),
        json!({ "order_token": w.tok, "note": "n", "text": "x" }),
        json!({ "order_token": w.tok, "note": "n" }),
    ] {
        let (v, err) = c.call("attachment_add", bad.clone());
        assert!(err, "{bad} was taken: {v}");
    }
    assert!(shot.exists());
    assert_eq!(w.files().len(), 2);
}

/// `eom attach` in `dir`, where it may write only to `tmp`, or to nothing.
#[cfg(target_os = "linux")]
fn in_a_box(tmp: &Path, writable: bool, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("bwrap");
    cmd.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    if writable {
        cmd.arg("--bind").args([tmp, tmp]);
    }
    cmd.arg(eom_bin())
        .arg("attach")
        .args(args)
        .arg("--json")
        .env("TMPDIR", tmp)
        .current_dir(dir);
    cmd
}

/// A host's sandbox lets the worker's shell read the store and not write
/// it. `bwrap` with the whole disk read-only but one temp folder is what
/// Codex's does on Linux.
#[cfg(target_os = "linux")]
#[test]
fn in_a_hosts_sandbox_the_pipe_is_finished_over_mcp() {
    if !sandbox_available() {
        eprintln!("no sandbox here; skipped");
        return;
    }
    let w = at_work();
    let tmp = tempfile::tempdir().unwrap();
    let boxed = |writable: bool, args: &[&str]| {
        in_a_box(tmp.path(), writable, &w.repo.worktree(&w.key), args)
    };
    let args = [
        "--token",
        &w.tok,
        "--note",
        "after the fix",
        "--name",
        "after.png",
    ];
    let out = piped(boxed(true, &args), PNG);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let v = answer(&out);
    assert_eq!(v["status"], "not_attached_yet", "{v}");
    assert_eq!(v["call"], "attachment_add");
    assert!(w.files().is_empty());
    let held = PathBuf::from(v["arguments"]["path"].as_str().unwrap());
    assert_eq!(std::fs::read(&held).unwrap(), PNG);
    assert!(only_this_account(&held));

    // The call it names, word for word, finishes it and leaves nothing.
    let mut c = Client::start(&w.repo.dir);
    let (done, err) = c.call("attachment_add", v["arguments"].clone());
    assert!(!err, "{done}");
    assert_eq!(
        (&done["name"], &done["original"]),
        (&json!("after.png"), &json!("deleted"))
    );
    assert!(!held.exists());
    assert_eq!(w.files()[0]["note"], "after the fix");

    // A path is passed on as it is; with nowhere to keep a pipe, it says so.
    let log = tmp.path().join("run.log");
    std::fs::write(&log, "ok").unwrap();
    let args = ["--token", &w.tok, "--note", "n", log.to_str().unwrap()];
    let v = answer(&piped(boxed(true, &args), b""));
    assert_eq!(v["arguments"]["path"], json!(log), "{v}");
    let args = ["--token", &w.tok, "--note", "n", "--name", "a.txt"];
    let out = piped(boxed(false, &args), b"x");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("nothing was attached"),
        "{}",
        text(&out)
    );
    let args = ["--token", "t_nope.1", "--note", "n", "--name", "a.txt"];
    let out = piped(boxed(true, &args), b"x");
    assert!(text(&out).contains("no order"), "{}", text(&out));

    // With no other eom holding the store open, SQLite's helper files are
    // gone and the sandbox lets nobody make them; it's still read.
    let store = w.engine.store.path().to_path_buf();
    let wt = w.repo.worktree(&w.key);
    drop(c);
    drop(w.engine);
    let helper = store.with_file_name("store.db-shm");
    eventually("the store to be closed", || !helper.exists());
    let args = ["--token", &w.tok, "--note", "n", "--name", "b.txt"];
    let out = piped(in_a_box(tmp.path(), true, &wt, &args), b"x");
    assert_eq!(answer(&out)["status"], "not_attached_yet", "{}", text(&out));
}
