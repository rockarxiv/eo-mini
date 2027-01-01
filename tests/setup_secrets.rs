//! `setup_secrets`: a repository's setup gets saved secrets in the worktree
//! and in the verify checkout, the tests don't, and no value is left in a
//! log, a file the tests can read, the store or an entry. One that isn't
//! saved on this computer stops setup with what to do. Every token here is
//! made up.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use common::work::*;
use common::*;

const TOKEN: &str = "saved-made-up-9d27c41e";

/// Installs a "private package" with the token, prints it, and leaves it in
/// the config files a package manager would, in the checkout and in the
/// sandbox's home folder (never in a person's own).
const SETUP: &str = r#"case "${ACME_TOKEN:-}" in
  saved-made-up-*) ;;
  *) echo "setup didn't get the saved token"; exit 7 ;;
esac
echo "installing with $ACME_TOKEN"
mkdir -p node_modules/private
echo ok > node_modules/private/index.js
printf '//registry.example/:_authToken=%s\n' "$ACME_TOKEN" > .npmrc
case "$HOME" in */sandbox/home) cp .npmrc "$HOME/.npmrc" ;; esac
if [ -e BREAK ]; then echo "refused $ACME_TOKEN" >&2; exit 9; fi
"#;

const TEST: &str = r#"test -f node_modules/private/index.js || { echo "no private package"; exit 1; }
if [ -n "${ACME_TOKEN:-}" ]; then echo "the tests got a token"; exit 1; fi
grep -q registry.example .npmrc || { echo "the config file is gone"; exit 1; }
for f in .npmrc "$HOME/.npmrc"; do
  if [ -e "$f" ] && grep -q saved-made-up "$f"; then echo "the tests can read the token in $f"; exit 1; fi
done
echo "all good"
"#;

fn save(repo: &Repo, name: &str, value: &str) {
    let mut child = std::process::Command::new(eom_bin())
        .args(["secret", "set", name])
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
        .write_all(format!("{value}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

/// The files under `dir` that hold the token, apart from the store: reading
/// it while this process has it open would drop SQLite's locks on it.
fn holding(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            found.extend(holding(&path));
        } else if meta.is_file() && !is_store(&path) {
            let bytes = std::fs::read(&path).unwrap_or_default();
            if bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()) {
                found.push(path);
            }
        }
    }
    found
}

fn is_store(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("store.db"))
}

#[test]
fn setup_gets_the_secret_and_nothing_else_keeps_it() {
    // SAFETY: set before any job of this test starts; read only by children.
    unsafe { std::env::set_var("ACME_TOKEN", "from-the-shell") };
    let repo = Repo::with(
        &[
            (".gitignore", "node_modules/\n.npmrc\n"),
            ("setup.sh", SETUP),
            ("test.sh", TEST),
        ],
        |c| {
            c.setup_cmd = Some("sh setup.sh".into());
            c.setup_secrets = vec!["ACME_TOKEN".into()];
            c.test_cmd = Some("sh test.sh".into());
        },
    );
    save(&repo, "ACME_TOKEN", TOKEN);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let only_the_secret_store = |when: &str| {
        // The store's own file is found, so the search does find one.
        assert_eq!(
            holding(&engine.data_dir),
            [engine.data_dir.join("secrets.json")],
            "{when}"
        );
    };

    let a = create(&engine, &driver, "Use the private package");
    wait_for_step(&engine, &a, "implement");
    let wt = repo.worktree(&a);
    assert!(wt.join("node_modules/private/index.js").is_file());
    let npmrc = std::fs::read_to_string(wt.join(".npmrc")).unwrap();
    assert!(npmrc.starts_with("//registry.example/:_authToken=***"));
    assert!(holding(&wt).is_empty(), "{:?}", holding(&wt));

    let tok = lease(&engine, &driver, &a, "implement");
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    done(&engine, &tok, "Add a");
    wait_for_jobs(&engine, &a);
    assert_at(&engine, &a, "review");
    let (_, payload) = last_entry(&engine, &a);
    let setup = &payload["verification"]["setup"];
    assert_eq!(setup["secrets"], json!(["ACME_TOKEN"]), "{payload}");
    let cleaned = setup["secrets_taken_out_of"].as_array().unwrap().len();
    let homes = if sandbox_available() { 2 } else { 1 };
    assert_eq!(cleaned, homes, "{setup}");
    let log = std::fs::read_to_string(engine.data_dir.join(format!("verify/{a}.log"))).unwrap();
    assert!(log.contains("installing with [redacted]"), "{log}");
    only_the_secret_store("after a setup that passed");

    // A setup that fails: its log is kept, without the value.
    let b = create(&engine, &driver, "Break the setup");
    wait_for_step(&engine, &b, "implement");
    let tok = lease(&engine, &driver, &b, "implement");
    std::fs::write(repo.worktree(&b).join("BREAK"), "").unwrap();
    done(&engine, &tok, "Break it");
    wait_for_step(&engine, &b, "needs-attention");
    let (_, result, payload) = latest(&engine, &b);
    assert_eq!(result, "failed", "{payload}");
    assert!(
        payload.to_string().contains("refused [redacted]"),
        "{payload}"
    );
    only_the_secret_store("after a setup that failed");

    // The store itself, once nothing here has it open.
    let data = engine.data_dir.clone();
    drop(engine);
    for e in std::fs::read_dir(&data).unwrap().flatten() {
        if is_store(&e.path()) {
            let bytes = std::fs::read(e.path()).unwrap_or_default();
            assert!(
                !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
                "{} has the token",
                e.path().display()
            );
        }
    }
}

#[test]
fn a_secret_that_isnt_saved_stops_setup_and_says_what_to_do() {
    let repo = Repo::with(&[], |c| {
        c.setup_cmd = Some("test -n \"$ACME_OTHER\"".into());
        c.setup_secrets = vec!["ACME_OTHER".into()];
    });
    let doctor = || text(&eom(&repo.dir, &["doctor"]));
    let said = doctor();
    assert!(
        said.contains("Setup needs the secret ACME_OTHER (`setup_secrets`), which isn't saved"),
        "{said}"
    );
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Needs a secret");
    wait_for_step(&engine, &key, "needs-attention");
    let (_, result, payload) = latest(&engine, &key);
    assert_eq!(result, "failed", "{payload}");
    assert!(
        payload.to_string().contains("`eom secret set ACME_OTHER`"),
        "{payload}"
    );

    save(&repo, "ACME_OTHER", "another-made-up-one");
    let said = doctor();
    assert!(
        said.contains("Setup gets the saved secret(s) ACME_OTHER; the tests don't"),
        "{said}"
    );
    decide(&engine, &key, "retry");
    wait_for_step(&engine, &key, "implement");
}

#[test]
fn init_tries_the_setup_with_its_secrets() {
    if !sandbox_available() {
        eprintln!("skipped: the verify sandbox doesn't start here");
        return;
    }
    let repo = Repo::with(&[], |c| {
        c.setup_cmd = Some("test -n \"$ACME_INIT\"".into());
        c.setup_secrets = vec!["ACME_INIT".into()];
        c.test_cmd = Some("test -z \"${ACME_INIT:-}\"".into());
    });
    let init = || -> Value {
        let out = eom(&repo.dir, &["init", "--json"]);
        assert!(out.status.success(), "{}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let v = init();
    assert_eq!(v["dry_run"]["setup"][0], false, "{v}");
    assert!(
        v["dry_run"]["setup"][1]
            .as_str()
            .unwrap()
            .contains("`eom secret set ACME_INIT`"),
        "{v}"
    );
    save(&repo, "ACME_INIT", "a-made-up-one-for-init");
    let v = init();
    assert_eq!(v["dry_run"]["setup"][0], true, "{v}");
    assert_eq!(v["dry_run"]["tests"][0], true, "{v}");
}
