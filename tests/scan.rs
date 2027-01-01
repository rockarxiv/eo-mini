//! Slice 2.2: scans and secrets. The proofs from docs/slices.md: a fake key
//! in a commit comes back to the worker, and a fixture the person allows
//! stays allowed. Also: oversized files are refused, test output is
//! redacted, and the secret store keeps names, not values.

mod common;

use serde_json::{Value, json};

use common::work::*;
use common::*;

/// A token-shaped string built at run time, so this file doesn't look like
/// it holds one.
fn fake_token() -> String {
    format!("ghp_{}{}", "Zx81QmTr5Lk2Wv9Pn4Hs7", "Gd3Jb6Yc0Fa1Ue8Ri2Ko")
}

fn project() -> Repo {
    Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
    })
}

fn decision_results(engine: &eom::engine::Engine, key: &str) -> Vec<String> {
    engine
        .store
        .pending_decisions()
        .unwrap()
        .into_iter()
        .find(|d| d.item == key)
        .map(|d| d.results)
        .unwrap_or_default()
}

#[test]
fn a_fake_key_comes_back_to_the_worker_and_an_allowed_fixture_stays_allowed() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a client test");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    // Before any finding, the person isn't offered allow_finding.
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(
        wt.join("client_test.sh"),
        format!("TOKEN=\"{}\"\necho ok\n", fake_token()),
    )
    .unwrap();
    done(&engine, &tok, "Add a client test");
    wait_for_step(&engine, &key, "implement");

    // It comes back to the worker as a secret finding, without the secret.
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "secret_finding", "{payload}");
    let shown = payload.to_string();
    assert!(!shown.contains(&fake_token()), "{shown}");
    let f = &payload["verification"]["secret_findings"][0];
    assert_eq!(f["path"], "client_test.sh", "{payload}");
    assert_eq!(f["line"], 1, "{payload}");
    assert_eq!(f["rule"], "github-token", "{payload}");
    let fingerprint = f["fingerprint"].as_str().unwrap().to_string();
    assert!(engine.item(&key).unwrap().last_verified_commit.is_none());
    let log = engine.store.conn().query_row(
        "SELECT group_concat(data, ' ') FROM events WHERE item_id = (SELECT id FROM items WHERE key = ?1)",
        [&key],
        |r| r.get::<_, String>(0),
    ).unwrap();
    assert!(
        !log.contains(&fake_token()),
        "the event log holds the secret"
    );

    let tok = lease(&engine, &driver, &key, "implement");
    let b = engine.brief(&tok).unwrap();
    let why = b["why_here"].as_str().unwrap();
    assert!(why.contains("client_test.sh:1"), "{why}");
    assert!(why.contains("call ask"), "{why}");

    // The worker thinks it's a fixture and asks; the person allows it.
    let r = engine
        .ask(
            &tok,
            "It's a made-up token for the client test, not a real one. Allow it?",
        )
        .unwrap();
    assert!(r["status"].as_str().is_some(), "{r}");
    wait_for_step(&engine, &key, "needs-attention");
    let results = decision_results(&engine, &key);
    assert!(
        results.contains(&"allow_finding".to_string()),
        "{results:?}"
    );
    let d = decision(&engine, &key);
    engine
        .decide(&d, "allow_finding", Some("It's a test fixture."), "cli")
        .unwrap();

    // EO Mini checks the same commit again itself, with no new worker, and
    // the item moves on as the worker's answer said.
    wait_for_step(&engine, &key, "review");
    let item = engine.item(&key).unwrap();
    let verified = item.last_verified_commit.clone().unwrap();
    assert!(
        git(&wt, &["show", &format!("{verified}:client_test.sh")]).contains("TOKEN="),
        "the allowed commit is the one verified"
    );
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "handoff", "{payload}");
    assert_eq!(
        payload["verification"]["allowed_findings"],
        json!([fingerprint]),
        "{payload}"
    );

    // A later change that keeps the fixture still passes.
    let tok = lease(&engine, &driver, &key, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "More.", "changes": ["Add a README line"] }),
        )
        .unwrap();
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("README.md"), "app\nwith a client test\n").unwrap();
    done(&engine, &tok, "Mention the client test");
    wait_for_step(&engine, &key, "review");

    // As a separate yes, the person allows it for later items too.
    let (file, added) = engine
        .allow_for_future_items(&d, Some("test fixture"))
        .unwrap();
    assert_eq!(added, 1);
    let yaml = std::fs::read_to_string(&file).unwrap();
    assert!(yaml.contains(&fingerprint), "{yaml}");
    let out = eom(&repo.dir, &["validate"]);
    assert!(out.status.success(), "{}", text(&out));
    git(&repo.dir, &["add", "eom/allowed-findings.yaml"]);
    git(
        &repo.dir,
        &["commit", "-q", "-m", "Allow the client test's token"],
    );

    let other = create(&engine, &driver, "Reuse the fixture");
    wait_for_step(&engine, &other, "implement");
    let tok = lease(&engine, &driver, &other, "implement");
    std::fs::write(
        repo.worktree(&other).join("again.sh"),
        format!("T={}\n", fake_token()),
    )
    .unwrap();
    done(&engine, &tok, "Reuse it");
    wait_for_step(&engine, &other, "review");
}

#[test]
fn a_removed_secret_settles_the_finding() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Configure the client");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("config.sh"), format!("TOKEN={}\n", fake_token())).unwrap();
    done(&engine, &tok, "Configure");
    wait_for_step(&engine, &key, "implement");
    assert_eq!(last_entry(&engine, &key).0, "secret_finding");
    let item_id = engine.item(&key).unwrap().id;
    assert_eq!(engine.open_findings(item_id).unwrap(), 1);

    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("config.sh"), "TOKEN=\"$CLIENT_TOKEN\"\n").unwrap();
    done(&engine, &tok, "Read the token from the environment");
    wait_for_step(&engine, &key, "review");
    assert_eq!(engine.open_findings(item_id).unwrap(), 0);
}

#[test]
fn an_oversized_new_file_is_refused() {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.verify.size_limit_mb = 1;
    });
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add data");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(wt.join("big.bin"), vec![7u8; 1024 * 1024 + 10]).unwrap();
    // A big lockfile is fine.
    std::fs::write(wt.join("package-lock.json"), "x".repeat(1024 * 1024 + 10)).unwrap();
    done(&engine, &tok, "Add data");
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "verify_failed", "{payload}");
    assert_eq!(payload["verification"]["failed"], json!(["staged-files"]));
    let large: Vec<&str> = payload["verification"]["large_files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["path"].as_str())
        .collect();
    assert_eq!(large, vec!["big.bin"], "{payload}");
}

#[test]
fn test_output_is_redacted() {
    let repo = Repo::with(
        &[(
            "test.sh",
            "t=\"ghp_$(printf 'Zx81QmTr5Lk2Wv9Pn4Hs7Gd3Jb6Yc0Fa1Ue8Ri2Ko')\"\necho \"calling with $t\"\necho \"$t\"\nprintf '\\033[31m%s\\033[0m\\n' \"$t\"\ntest -e PASS\n",
        )],
        |c| {
            c.test_cmd = Some("sh test.sh".into());
        },
    );
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Make it pass");
    wait_for_step(&engine, &key, "implement");
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("notes.txt"), "hi\n").unwrap();
    done(&engine, &tok, "Notes");
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "verify_failed", "{payload}");
    let text = payload.to_string();
    assert!(!text.contains(&fake_token()), "{text}");
    assert!(text.contains("calling with [redacted]"), "{text}");

    // Nor do the logs hold it: the failed run's kept one and its job's.
    const SHOWN: &str = "calling with [redacted]\n[redacted]\n[redacted]\n";
    let verify = engine.data_dir.join("verify");
    let logs = common::text(&eom(&repo.dir, &["logs", &key, "--json"]));
    let logs: Value = serde_json::from_str(&logs).unwrap();
    let mut kinds = Vec::new();
    for l in logs.as_array().unwrap() {
        let body = std::fs::read_to_string(l["path"].as_str().unwrap()).unwrap();
        assert!(!body.contains(&fake_token()), "{l}:\n{body}");
        if l["kind"] == "verify" {
            assert_eq!(body.replace("\r\n", "\n"), SHOWN, "{l}");
        }
        kinds.push(l["kind"].as_str().unwrap().to_string());
    }
    assert!(kinds.contains(&"verify".into()), "{kinds:?}");
    assert!(kinds.contains(&"job".into()), "{kinds:?}");
    let last = || common::text(&eom(&repo.dir, &["logs", &key, "--last"]));
    let printed = last();
    assert!(printed.contains("calling with [redacted]"), "{printed}");
    assert!(!printed.contains(&fake_token()), "{printed}");

    // One an older eom kept as it came doesn't show it when printed.
    std::fs::write(
        verify.join(format!("logs/{key}.tests.1.log")),
        format!("older\n\u{1b}[31m{}\u{1b}[0m\n", fake_token()),
    )
    .unwrap();
    assert_eq!(last(), "older\n[redacted]\n");

    // The last run's own file is cleaned when the item ends.
    let run = verify.join(format!("{key}.tests.log"));
    let raw = std::fs::read_to_string(&run).unwrap();
    assert!(raw.contains(&fake_token()), "{raw}");
    engine
        .cancel_item(&key, Some("not needed"), Some("cancel it"))
        .unwrap();
    // Its cleanup would wait a few minutes for the worker, which has ended.
    engine
        .store
        .conn()
        .execute(
            "UPDATE jobs SET not_before = 0 WHERE kind = 'cleanup' AND state = 'queued'",
            [],
        )
        .unwrap();
    wait_for_jobs(&engine, &key);
    assert_eq!(std::fs::read_to_string(&run).unwrap(), SHOWN);
}

#[test]
fn the_secret_store_keeps_names_and_a_private_file() {
    let repo = Repo::new(&[]);
    let run = |args: &[&str], stdin: &str| {
        use std::io::Write;
        let mut child = std::process::Command::new(eom_bin())
            .args(args)
            .current_dir(&repo.dir)
            .env("EOM_SECRET_STORE", "file")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run(&["secret", "set", "NPM_TOKEN"], "s3cr3t-value\n");
    assert!(out.status.success(), "{}", text(&out));
    let out = run(&["secret", "set", "lower"], "x\n");
    assert!(!out.status.success());
    let out = run(&["secret", "list", "--json"], "");
    let list: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(list[0]["name"], "NPM_TOKEN", "{list}");
    assert_eq!(list[0]["backend"], "file", "{list}");

    let engine = repo.engine();
    let file = engine.data_dir.join("secrets.json");
    assert!(only_this_account(&file), "{} isn't private", file.display());
    // The store has the name, never the value.
    let db = std::fs::read(engine.data_dir.join("store.db")).unwrap();
    assert!(
        !db.windows(12).any(|w| w == b"s3cr3t-value"),
        "the value is in the store"
    );
    assert_eq!(
        engine.secrets().get("NPM_TOKEN").unwrap().as_deref(),
        Some("s3cr3t-value")
    );

    let out = run(&["secret", "remove", "NPM_TOKEN"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(engine.secrets().list().unwrap().is_empty());
    assert_eq!(engine.secrets().get("NPM_TOKEN").unwrap(), None);
}

/// A made-up company's token and host, and the patterns for them.
const HOST: &str = "queue1.corp.example";
const HOST_PATTERN: &str = r"[a-z0-9]+\.corp\.example";

fn acme_token() -> String {
    format!("acme_{}", "7f3k9q2m5x8b1n4v")
}

#[test]
fn the_persons_own_patterns_are_scanned_for_too() {
    let repo = Repo::with(&[("test.sh", "echo fine\n")], |c| {
        c.test_cmd = Some("sh test.sh".into());
        c.secret_patterns
            .insert("acme-token".into(), "acme_[a-z0-9]{16}".into());
    });
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a client test");
    wait_for_step(&engine, &key, "implement");
    let wt = repo.worktree(&key);

    // The other pattern is kept on this computer, for a repository that has
    // eom/ all the same, and counts for the item already under way.
    let out = eom(
        &repo.dir,
        &[
            "repo",
            "update",
            "app",
            "--secret-pattern",
            &format!("internal-host={HOST_PATTERN}"),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));

    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(
        wt.join("client_test.sh"),
        format!(
            "TOKEN={}\ncurl https://{HOST}/\nOTHER={}\n",
            acme_token(),
            fake_token()
        ),
    )
    .unwrap();
    done(&engine, &tok, "Add a client test");
    wait_for_step(&engine, &key, "implement");
    let (kind, payload) = last_entry(&engine, &key);
    assert_eq!(kind, "secret_finding", "{payload}");
    let found: Vec<(&str, u64)> = payload["verification"]["secret_findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["rule"].as_str().unwrap(), f["line"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("own:acme-token", 1),
            ("own:internal-host", 2),
            ("github-token", 3)
        ],
        "{payload}"
    );

    // Neither value is kept or shown, and the worker hears what `own:` is.
    let events = engine
        .store
        .conn()
        .query_row("SELECT group_concat(data, ' ') FROM events", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    let tok = lease(&engine, &driver, &key, "implement");
    let why = engine.brief(&tok).unwrap()["why_here"].to_string();
    for shown in [payload.to_string(), events, why.clone()] {
        assert!(!shown.contains("acme_7f3k"), "{shown}");
        assert!(!shown.contains("queue1"), "{shown}");
    }
    assert!(
        why.contains("client_test.sh:2 (own:internal-host)"),
        "{why}"
    );
    assert!(why.contains("a pattern the person added"), "{why}");

    // The person allows them like any other finding.
    engine.ask(&tok, "They're made up. Allow them?").unwrap();
    wait_for_step(&engine, &key, "needs-attention");
    let d = decision(&engine, &key);
    engine
        .decide(&d, "allow_finding", Some("They're made up."), "cli")
        .unwrap();
    wait_for_step(&engine, &key, "review");
    let (_, payload) = last_entry(&engine, &key);
    assert_eq!(
        payload["verification"]["allowed_findings"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "{payload}"
    );
}

#[test]
fn no_item_starts_with_a_pattern_that_cannot_be_used() {
    let repo = Repo::with(&[], |c| {
        c.secret_patterns
            .insert("internal-host".into(), ".+".into());
    });
    let engine = repo.engine();
    let e = engine
        .create_item(&eom::engine::NewItem {
            title: "Greet".into(),
            ..Default::default()
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("`internal-host` matches ordinary text"), "{e}");
}
