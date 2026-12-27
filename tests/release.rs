//! Slice 7: `eom self-update` from a release tarball (checksum, binary swap,
//! store migration across a schema change, items in flight kept) and
//! `eom uninstall`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use common::*;
use eom::engine::NewItem;
use eom::orders::{Host, NextOpts};
use eom::{proc, update};

/// A place where eom is "installed": a copy of the test binary, recorded in
/// a config folder of its own.
struct Install {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
    config: PathBuf,
}

impl Install {
    fn new() -> Install {
        shared();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let bin = root.join("bin").join(update::BINARY_NAME);
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::copy(eom_bin(), &bin).unwrap();
        let config = root.join("config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("binary-path"), format!("{}\n", bin.display())).unwrap();
        Install {
            _tmp: tmp,
            root,
            bin,
            config,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(&self.bin)
            .args(args)
            .env("EOM_CONFIG_DIR", &self.config)
            .output()
            .unwrap()
    }

    /// A release tarball holding `binary` as `eom` (a zip holding `eom.exe`
    /// on Windows), with its checksum file.
    fn tarball(&self, binary: &Path) -> PathBuf {
        let target = update::target().unwrap_or("x86_64-unknown-linux-musl");
        let rel = self.root.join("release");
        let dir = rel.join(format!("eom-{target}"));
        fs::create_dir_all(&dir).unwrap();
        fs::copy(binary, dir.join(update::BINARY_NAME)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("eom"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let name = update::asset_name(target);
        let tarball = rel.join(&name);
        // Windows' own tar (bsdtar) writes a zip for a .zip name with -a.
        let tar = if cfg!(windows) {
            Path::new(&std::env::var("SystemRoot").unwrap()).join("System32\\tar.exe")
        } else {
            PathBuf::from("tar")
        };
        let ok = Command::new(tar)
            .arg(if cfg!(windows) { "-acf" } else { "-czf" })
            .arg(&tarball)
            .arg("-C")
            .arg(&rel)
            .arg(format!("eom-{target}"))
            .status()
            .unwrap();
        assert!(ok.success());
        let sum = update::sha256_file(&tarball).unwrap();
        fs::write(
            rel.join(format!("{name}.sha256")),
            format!("{sum}  {name}\n"),
        )
        .unwrap();
        tarball
    }
}

fn store_path(repo: &Repo) -> PathBuf {
    let engine = repo.engine();
    engine.data_dir.join("store.db")
}

#[test]
fn self_update_across_a_schema_change_keeps_items_in_flight() {
    let repo = Repo::new(&[]);
    let session = Session(Command::new("sleep").arg("600").spawn().unwrap());
    let info = proc::info(session.0.id()).unwrap();
    let (key, order) = {
        let engine = repo.engine();
        let driver = engine.register_driver(Some(&info)).unwrap();
        let key = engine
            .create_item(&NewItem {
                title: "Add a greeting".into(),
                pipeline: Some("loop".into()),
                driver_id: Some(driver.clone()),
                ..NewItem::default()
            })
            .unwrap()
            .key;
        let v = engine
            .next(
                &driver,
                &NextOpts {
                    item: None,
                    force: false,
                    host: Host::ClaudePlugin,
                    watcher: false,
                },
            )
            .unwrap();
        assert_eq!(v["kind"], "spawn_subagent", "{v}");
        (key, v["order"].as_str().unwrap().to_string())
    };

    // Take the store back to schema 1, as an older eom left it: schema 2
    // only added the listener tables, schema 3 findings and secret names,
    // schema 4 the item's pull request columns, schema 5 watch state, schema 6
    // replies, schema 7 the host runs, schema 8 the watcher's columns and
    // schema 9 the failure causes and agent offers, schema 10 the item's
    // repository, schema 11 the approved commit, schema 12 the offers,
    // schema 13 the pause, schema 14 the call log, schema 15 what was
    // shown at decisions, schema 16 the item's branch settings and
    // blocker gates, schema 17 the item's test profiles, schema 18 the
    // worker each lease went to, schema 19 attachments, schema 20 the group
    // member an order is for, schema 21 workers' files and schema 22 the
    // checks an item ignores.
    let path = store_path(&repo);
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE items DROP COLUMN pr_number; ALTER TABLE items DROP COLUMN pr_url; ALTER TABLE items DROP COLUMN pushed_commit; ALTER TABLE items DROP COLUMN pr_state; ALTER TABLE items DROP COLUMN pr_branch; ALTER TABLE items DROP COLUMN watcher_parked_at; ALTER TABLE decisions DROP COLUMN watcher_reported_at; ALTER TABLE jobs DROP COLUMN cause; ALTER TABLE decisions DROP COLUMN agent_offer; ALTER TABLE items DROP COLUMN repo; ALTER TABLE items DROP COLUMN approved_commit; ALTER TABLE decisions DROP COLUMN watcher_offers; ALTER TABLE items DROP COLUMN paused_at; ALTER TABLE items DROP COLUMN paused_quote; ALTER TABLE decisions DROP COLUMN relayed; ALTER TABLE decisions DROP COLUMN shown; ALTER TABLE items DROP COLUMN base_branch; ALTER TABLE items DROP COLUMN ticket; ALTER TABLE items DROP COLUMN stacked_on; ALTER TABLE item_blockers DROP COLUMN wait; ALTER TABLE item_blockers DROP COLUMN step; ALTER TABLE items DROP COLUMN test_profiles; ALTER TABLE items DROP COLUMN ignore_checks; ALTER TABLE orders DROP COLUMN member; ALTER TABLE orders DROP COLUMN reviewed_commit; ALTER TABLE leases DROP COLUMN agent; ALTER TABLE leases DROP COLUMN model; ALTER TABLE leases DROP COLUMN worker_id; ALTER TABLE leases DROP COLUMN continued; DROP TABLE attachments; DROP TABLE worker_files; DROP TABLE calls; DROP TABLE watches; DROP TABLE replies; DROP TABLE host_runs; DROP TABLE findings; DROP TABLE secrets; DROP TABLE announcements; DROP TABLE listeners; PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let st = eom(&repo.dir, &["status"]);
    assert!(!st.status.success());
    assert!(text(&st).contains("eom migrate"), "{}", text(&st));

    let install = Install::new();
    let tarball = install.tarball(&eom_bin());
    let out = install.run(&["self-update", "--from", tarball.to_str().unwrap(), "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["updated"], true, "{r}");
    let mine = r["migrated"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| Path::new(m["store"].as_str().unwrap()) == path)
        .unwrap_or_else(|| panic!("our store wasn't migrated: {r}"));
    assert_eq!(
        (mine["from"].as_u64(), mine["to"].as_u64()),
        (Some(1), Some(eom::store::SCHEMA_VERSION as u64)),
        "{r}"
    );

    // The item is where it was, with its worker's lease.
    let engine = repo.engine();
    assert_eq!(
        eom::store::Store::open_read_only(&path)
            .unwrap()
            .schema_version()
            .unwrap(),
        eom::store::SCHEMA_VERSION
    );
    assert_eq!(step(&engine, &key).as_deref(), Some("implement"));
    let driver = engine.register_driver(Some(&info)).unwrap();
    let v = engine
        .next(
            &driver,
            &NextOpts {
                item: None,
                force: false,
                host: Host::ClaudePlugin,
                watcher: false,
            },
        )
        .unwrap();
    assert_eq!(v["kind"], "worker_running", "{v}");
    assert_eq!(v["order"], order, "{v}");
    assert!(eom(&repo.dir, &["status"]).status.success());
    drop(session);
}

/// A stand-in agent session, ended when the test ends, pass or fail.
struct Session(std::process::Child);

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn self_update_refuses_a_bad_checksum_and_a_release_that_drops_a_script_in_use() {
    let install = Install::new();
    let before = update::sha256_file(&install.bin).unwrap();

    let tarball = install.tarball(&eom_bin());
    fs::write(
        PathBuf::from(format!("{}.sha256", tarball.display())),
        format!("{}  x\n", "0".repeat(64)),
    )
    .unwrap();
    let out = install.run(&["self-update", "--from", tarball.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(text(&out).contains("checksum"), "{}", text(&out));
    assert_eq!(update::sha256_file(&install.bin).unwrap(), before);

    // The stand-in release below is a shell script, which Windows doesn't
    // run as a program.
    if cfg!(windows) {
        return;
    }
    // An item on the hold pipeline still has eom:worktree@1 to run; a
    // release without it is refused.
    let repo = Repo::new(&[]);
    let key = repo
        .engine()
        .create_item(&NewItem {
            title: "Keep me".into(),
            pipeline: Some("hold".into()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let fake = install.root.join("fake-eom");
    fs::write(
        &fake,
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'eom 9.9.9 (contract 1, schema 2)' ;;\n  shipped-scripts) echo cleanup@1; echo verify@1 ;;\nesac\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let tarball = install.tarball(&fake);
    let out = install.run(&["self-update", "--from", tarball.to_str().unwrap()]);
    assert!(!out.status.success());
    let said = text(&out);
    assert!(said.contains(&key) && said.contains("worktree@1"), "{said}");
    assert_eq!(update::sha256_file(&install.bin).unwrap(), before);
}

#[test]
fn uninstall_shows_first_then_removes_the_binary_and_its_record() {
    let install = Install::new();
    // The shared data folder exists only once some test has used a project;
    // this test may run first.
    fs::create_dir_all(std::env::var_os("EOM_DATA_DIR").unwrap()).unwrap();
    let out = install.run(&["uninstall"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = text(&out);
    assert!(
        said.contains("Would remove") && said.contains("--yes"),
        "{said}"
    );
    assert!(
        said.contains("claude plugin uninstall eom@eo-mini"),
        "{said}"
    );
    assert!(install.bin.exists() && install.config.join("binary-path").exists());

    let out = install.run(&["uninstall", "--yes", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["binary_removed"], true, "{r}");
    assert_eq!(r["record_removed"], true, "{r}");
    assert!(!install.bin.exists());
    assert!(!install.config.join("binary-path").exists());
    // The data folder stays for the person to decide on.
    assert!(Path::new(r["data_dir"].as_str().unwrap()).exists(), "{r}");
}

#[test]
fn the_shipped_scripts_list_matches_what_the_binary_runs() {
    let out = eom(Path::new("."), &["shipped-scripts"]);
    let listed: Vec<String> = text(&out).lines().map(str::to_string).collect();
    assert_eq!(listed, update::shipped_scripts());
    assert!(listed.contains(&"worktree@1".to_string()));
}
