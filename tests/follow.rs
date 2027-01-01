//! `eom logs <item> --follow`: the output of an item's tests while they run,
//! with secrets hidden, and nothing about the run changed by watching it.

mod common;

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use common::work::*;
use common::*;
use serde_json::Value;

/// A token's two halves, written apart so that this file holds none.
const HALVES: [&str; 2] = ["ghp_aB3dE5gH7j", "K9mN1pQ3rS5tU7vW9xY1zA2b4C"];

/// The tests: a line, half a token, and the rest once `go` is in the
/// repository's git folder, which the verify sandbox lets them read.
fn test_script() -> String {
    format!(
        r#"if [ -e FAIL ]; then echo "it broke"; exit 1; fi
echo "step one"
printf 'token {}'
go="$(git rev-parse --git-common-dir)/go"
n=0
until [ -e "$go" ]; do
  n=$((n + 1))
  if [ "$n" -gt 600 ]; then echo "nobody said go"; exit 9; fi
  sleep 0.1
done
echo '{} is used'
echo "step two"
"#,
        HALVES[0], HALVES[1]
    )
}

const SHOWN: &str = "step one\ntoken [redacted] is used\nstep two\n";

fn project() -> Repo {
    Repo::with(
        &[
            ("package-lock.json", "{}\n"),
            ("setup.sh", "echo installing\n"),
            ("test.sh", &test_script()),
        ],
        |c| {
            c.test_cmd = Some("sh test.sh".into());
            c.verify.setup = Some("sh setup.sh".into());
            c.verify.hooks = vec!["pre-commit".into()];
        },
    )
}

/// Lets the waiting tests go on, now and in every later run.
fn go(repo: &Repo) {
    std::fs::write(repo.dir.join(".git/go"), "").unwrap();
}

/// A hook for the run's last command. Its folder's name has a space: on
/// Windows, Git's `sh` doesn't find a hook whose path has none.
fn add_hook(repo: &Repo, says: &str) {
    let hooks = repo.dir.join(".git").join("my hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    git(
        &repo.dir,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let hook = hooks.join("pre-commit");
    std::fs::write(&hook, format!("#!/bin/sh\necho \"{says}\"\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// `eom logs <key> --follow`, running, with what it printed so far.
struct Follow {
    child: Child,
    out: Arc<Mutex<Vec<u8>>>,
    notes: Arc<Mutex<Vec<u8>>>,
    readers: Vec<JoinHandle<()>>,
}

impl Follow {
    fn start(repo: &Repo, key: &str) -> Follow {
        shared();
        let mut child = Command::new(eom_bin())
            .args(["logs", key, "--follow"])
            .current_dir(&repo.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        fn collect(mut from: impl Read + Send + 'static) -> (Arc<Mutex<Vec<u8>>>, JoinHandle<()>) {
            let all = Arc::new(Mutex::new(Vec::new()));
            let to = all.clone();
            let reader = std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    to.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
            (all, reader)
        }
        let (out, a) = collect(child.stdout.take().unwrap());
        let (notes, b) = collect(child.stderr.take().unwrap());
        Follow {
            child,
            out,
            notes,
            readers: vec![a, b],
        }
    }

    fn out(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    fn notes(&self) -> String {
        String::from_utf8_lossy(&self.notes.lock().unwrap()).into_owned()
    }

    /// Waits for it to end by itself, with all it printed read.
    fn end(&mut self) -> ExitStatus {
        let mut status = None;
        eventually("the follow to end", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        for r in self.readers.drain(..) {
            r.join().unwrap();
        }
        status.unwrap()
    }

    /// Ctrl-C, where a test can send one; otherwise it's just ended.
    fn interrupt(&mut self) {
        #[cfg(unix)]
        // SAFETY: a signal to a child that hasn't been waited for.
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        #[cfg(not(unix))]
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Submits a change to `file` in the item's worktree, which starts its checks.
fn submit(engine: &eom::engine::Engine, driver: &Driver, repo: &Repo, key: &str, file: &str) {
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(repo.worktree(key).join(file), "x\n").unwrap();
    done(engine, &tok, "Change something");
}

/// Ticks until what the follow printed holds `text`.
fn shows(engine: &eom::engine::Engine, f: &Follow, text: &str) {
    eventually(&format!("the follow to show {text:?}"), || {
        let _ = engine.tick();
        f.out().contains(text)
    });
}

#[test]
fn the_tests_show_while_they_run_with_secrets_hidden() {
    let repo = project();
    add_hook(&repo, "from the hook");
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a file");
    wait_for_step(&engine, &key, "implement");

    // Nothing runs yet: it says so and waits.
    let mut f = Follow::start(&repo, &key);
    eventually("the follow to wait", || {
        f.notes().contains("Waiting for the next run")
    });
    assert!(f.notes().contains("it's at `implement`"), "{}", f.notes());
    assert_eq!(f.out(), "");

    submit(&engine, &driver, &repo, &key, "a.txt");
    shows(&engine, &f, "installing\nstep one\n");
    // The tests are still running, and half a token isn't shown.
    assert!(busy(&engine, &key));
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(f.out(), "installing\nstep one\n");

    go(&repo);
    let status = f.end();
    assert!(status.success(), "{status}: {}", f.notes());
    let notes = f.notes();
    assert_eq!(
        f.out(),
        format!("installing\n{SHOWN}from the hook\n"),
        "{notes}"
    );
    for part in [
        "== setup: sh setup.sh\n",
        "== tests: sh test.sh\n",
        "== hook pre-commit\n",
        "== tests: `sh test.sh` passed\n",
        "== hook pre-commit: the pre-commit hook passed\n",
    ] {
        assert!(notes.contains(part), "{part} missing from:\n{notes}");
    }
    wait_for_step(&engine, &key, "review");
}

/// Setup's saved secrets look like nothing the redaction rules know, so only
/// the job can hide them, and it does before the follow reads anything.
#[test]
fn the_saved_secrets_setup_gets_never_show() {
    const TOKEN: &str = "saved-made-up-5b8e20f7";
    let setup = r#"echo "installing with ${ACME_TOKEN:-no token}"
go="$(git rev-parse --git-common-dir)/go"
n=0
until [ -e "$go" ]; do
  n=$((n + 1))
  if [ "$n" -gt 600 ]; then echo "nobody said go"; exit 9; fi
  sleep 0.1
done
echo installed
"#;
    let repo = Repo::with(
        &[
            ("setup.sh", setup),
            (
                "test.sh",
                "echo \"the tests have ${ACME_TOKEN:-no token}\"\n",
            ),
        ],
        |c| {
            c.test_cmd = Some("sh test.sh".into());
            c.setup_secrets = vec!["ACME_TOKEN".into()];
            c.verify.setup = Some("sh setup.sh".into());
            c.verify.hooks = vec!["pre-commit".into()];
        },
    );
    add_hook(&repo, "the hook has ${ACME_TOKEN:-no token}");
    save_secret(&repo, "ACME_TOKEN", TOKEN);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Use the private package");
    wait_for_step(&engine, &key, "implement");

    let mut f = Follow::start(&repo, &key);
    eventually("the follow to wait", || {
        f.notes().contains("Waiting for the next run")
    });
    submit(&engine, &driver, &repo, &key, "a.txt");
    // It shows while setup is still running.
    shows(&engine, &f, "installing with [redacted]\n");
    assert!(busy(&engine, &key));
    assert_eq!(f.out(), "installing with [redacted]\n");

    go(&repo);
    let status = f.end();
    let notes = f.notes();
    assert!(status.success(), "{status}: {notes}");
    assert_eq!(
        f.out(),
        "installing with [redacted]\ninstalled\nthe tests have no token\nthe hook has no token\n",
        "{notes}"
    );
    assert!(!notes.contains(TOKEN), "{notes}");
    wait_for_step(&engine, &key, "review");
}

#[test]
fn a_late_follow_shows_the_run_so_far_and_stopping_it_stops_no_tests() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Add a file");
    wait_for_step(&engine, &key, "implement");
    submit(&engine, &driver, &repo, &key, "a.txt");
    let log = engine.data_dir.join(format!("verify/{key}.tests.log"));
    eventually("the tests to start", || {
        let _ = engine.tick();
        std::fs::read_to_string(&log).is_ok_and(|t| t.contains(HALVES[0]))
    });

    let mut f = Follow::start(&repo, &key);
    shows(&engine, &f, "installing\nstep one\n");
    f.interrupt();
    assert!(busy(&engine, &key));
    go(&repo);
    wait_for_step(&engine, &key, "review");
    let (_, payload) = last_entry(&engine, &key);
    let tests = payload["verification"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "tests")
        .unwrap()
        .clone();
    assert_eq!(tests["ok"], true, "{payload}");
    // What is recorded is what the tests wrote.
    let raw = SHOWN.replace("[redacted]", &HALVES.concat());
    assert_eq!(std::fs::read_to_string(&log).unwrap(), raw);
}

#[test]
fn a_failed_run_says_so_and_the_next_run_shows_only_its_own_output() {
    let repo = project();
    go(&repo);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Break it");
    wait_for_step(&engine, &key, "implement");

    let mut f = Follow::start(&repo, &key);
    eventually("the follow to wait", || {
        f.notes().contains("Waiting for the next run")
    });
    submit(&engine, &driver, &repo, &key, "FAIL");
    shows(&engine, &f, "it broke\n");
    assert!(f.end().success());
    let notes = f.notes();
    for part in [
        "== tests: `sh test.sh` failed with exit status 1",
        "== The whole output is kept in",
    ] {
        assert!(notes.contains(part), "{part} missing from:\n{notes}");
    }
    wait_for_step(&engine, &key, "implement");

    // The failed run's files are still there; none of it shows again.
    let mut f = Follow::start(&repo, &key);
    eventually("the follow to wait", || {
        f.notes().contains("Waiting for the next run")
    });
    std::fs::remove_file(repo.worktree(&key).join("FAIL")).unwrap();
    submit(&engine, &driver, &repo, &key, "a.txt");
    shows(&engine, &f, "step two\n");
    assert!(f.end().success());
    assert_eq!(f.out(), SHOWN);
    assert!(!f.notes().contains("== setup"), "{}", f.notes());
}

#[test]
fn with_no_run_to_come_it_says_why_and_ends() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create(&engine, &driver, "Drop it");
    wait_for_step(&engine, &key, "implement");
    engine
        .cancel_item(&key, Some("not needed"), Some("cancel it"))
        .unwrap();
    wait_for_jobs(&engine, &key);
    let out = eom(&repo.dir, &["logs", &key, "--follow"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("has ended"), "{}", text(&out));
    assert!(out.stdout.is_empty());

    let out = eom(&repo.dir, &["logs", "APP-99", "--follow"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("no item APP-99"), "{}", text(&out));

    for with in ["--last", "--json"] {
        let out = eom(&repo.dir, &["logs", &key, "--follow", with]);
        assert!(!out.status.success());
        assert!(text(&out).contains("cannot be used with"), "{}", text(&out));
    }
    // Without it, `eom logs` is what it was.
    let listed: Value =
        serde_json::from_str(&text(&eom(&repo.dir, &["logs", &key, "--json"]))).unwrap();
    assert!(listed.is_array(), "{listed}");
}
