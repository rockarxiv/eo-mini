//! Helpers shared by the integration tests: throwaway repositories with EO Mini
//! set up, and an engine on them.

#![allow(dead_code)]

pub mod client;
pub mod delivery;
pub mod github;
pub mod gitlab;
pub mod work;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use eom::engine::Engine;
use eom::project::{Found, Project};

/// One data folder and git config for the whole test process. Tests set no
/// environment of their own, so they can run in parallel.
pub fn shared() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        std::fs::write(
            dir.join("gitconfig"),
            "[user]\n\tname = Test\n\temail = test@example.com\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        // SAFETY: set once, before any test reads these, from inside the OnceLock.
        unsafe {
            std::env::set_var("EOM_DATA_DIR", dir.join("data"));
            std::env::set_var("EOM_CONFIG_DIR", dir.join("config"));
            std::env::set_var("EOM_TIMER_DIR", dir.join("timer"));
            std::env::set_var("GIT_CONFIG_GLOBAL", dir.join("gitconfig"));
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::remove_var("EOM_CONTRACT_RANGE");
            // `eom mcp` doesn't open a connection to GitHub to see whether
            // it can (tests/hosts.rs names an outcome instead).
            std::env::set_var("EOM_NETWORK_PROBE", "not probed in tests");
            // Codex's user config, where trust is recorded (tests/codex.rs).
            std::env::set_var("CODEX_HOME", dir.join("codex-home"));
            // Claude Code's own folder, where the person's own settings are
            // (`eom permissions --user`).
            std::env::set_var("CLAUDE_CONFIG_DIR", dir.join("claude-home"));
            for m in eom::hosts::SANDBOX_MARKERS {
                std::env::remove_var(m);
            }
            // A fake `gh` first on the path: it answers only in repositories
            // a test set up as fake GitHub ones (see `github.rs`).
            let fake = fake_gh_dir(&dir);
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut dirs = vec![fake];
            dirs.extend(std::env::split_paths(&path));
            std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        }
        dir
    })
}

/// The folder with the fake `gh` and `glab`. On Unix that's `tests/fake_gh`,
/// whose `gh` and `glab` are Python scripts. Windows runs only `.exe` files
/// by a bare name, so there it's a folder holding the `fake_gh` example
/// (built by `cargo test`) as `gh.exe` and `glab.exe`, which run those
/// scripts with Python.
fn fake_gh_dir(shared: &Path) -> PathBuf {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_gh");
    if !cfg!(windows) {
        return scripts;
    }
    let exe = eom_bin()
        .parent()
        .expect("target folder")
        .join("examples")
        .join("fake_gh.exe");
    assert!(
        exe.is_file(),
        "{} is missing; run the tests with `cargo test`, which builds it",
        exe.display()
    );
    let dir = shared.join("fake-gh-bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&exe, dir.join("gh.exe")).unwrap();
    std::fs::copy(&exe, dir.join("glab.exe")).unwrap();
    dir
}

/// Whether only this account can reach `path`: mode `0600` or `0700` on
/// Unix, and on Windows an access list with one entry, for this account.
pub fn only_this_account(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        mode == if path.is_dir() { 0o700 } else { 0o600 }
    }
    #[cfg(windows)]
    {
        let out = Command::new("icacls").arg(path).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let user = std::env::var("USERNAME").unwrap().to_ascii_lowercase();
        let entries: Vec<&str> = text.lines().filter(|l| l.contains(":(")).collect();
        entries.len() == 1
            && entries[0]
                .to_ascii_lowercase()
                .contains(&format!("\\{user}:"))
    }
}

/// A command that always succeeds, for a process that ends at once.
pub fn quick_process() -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/c", "exit"]);
        c
    } else {
        Command::new("true")
    }
}

pub fn eom_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_eom"))
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    shared();
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn eom(dir: &Path, args: &[&str]) -> Output {
    shared();
    Command::new(eom_bin())
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

pub fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A local pipeline: worktree, implement, review, done, with nothing pushed.
/// EO Mini shipped it as `minimal.yaml` until December 2026; the tests keep it
/// as a pipeline a person wrote themselves, the default in their repositories,
/// so most tests need no GitHub.
pub const MINIMAL: &str = include_str!("minimal.yaml");

/// Writes [`MINIMAL`] into `dir`'s `eom/` and makes it the default pipeline.
fn use_minimal(dir: &Path) {
    std::fs::write(dir.join("eom/pipelines/minimal.yaml"), MINIMAL).unwrap();
    let yaml = dir.join("eom/project.yaml");
    let src = std::fs::read_to_string(&yaml).unwrap();
    assert!(src.contains("default_pipeline: delivery"), "{src}");
    std::fs::write(
        &yaml,
        src.replacen("default_pipeline: delivery", "default_pipeline: minimal", 1),
    )
    .unwrap();
}

/// A test pipeline that makes the worktree and then waits for the person, so
/// the job and worktree tests need no agent. (Slice 2's temporary pipeline.)
pub const HOLD: &str = "name: Hold
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: look, failed: needs-attention }
  - id: look
    kind: person
    question: \"The item's worktree is ready. Keep the item, or abandon it?\"
    results: [keep, abandon]
    routes: { keep: done, abandon: abandoned }
  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
    cleanup: [worktree]
  - id: abandoned
    kind: done
    outcome: abandoned
    cleanup: [worktree, branch]
";

/// A test pipeline that starts with agent steps and makes no worktree, so
/// the driver tests run without jobs: implement, then review, with small
/// loop limits.
pub const LOOP: &str = "name: Loop
max_cycles: 1
steps:
  - id: implement
    kind: agent
    role: implementer
    action: implement
    max_attempts: 2
    routes: { done: review, no_change: review, needs_input: needs-attention,
              attempts_exhausted: needs-attention }
  - id: review
    kind: agent
    role: reviewer
    action: review
    routes: { approved: done, changes_requested: implement, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: needs-attention
    kind: person
    question: \"Retry, rework or abandon?\"
    results: [retry, rework, abandon]
    routes: { retry: $return, rework: implement, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
  - id: abandoned
    kind: done
    outcome: abandoned
";

/// A repository with one commit, `eom init` run with `init_args`, and `eom/` committed.
pub struct Repo {
    _tmp: tempfile::TempDir,
    pub dir: PathBuf,
}

impl Repo {
    pub fn new(init_args: &[&str]) -> Repo {
        shared();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("app");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "app\n").unwrap();
        std::fs::write(dir.join("old.txt"), "to be deleted\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        let mut args = vec!["init", "--yes", "--key-prefix", "APP"];
        args.extend_from_slice(init_args);
        let out = eom(&dir, &args);
        assert!(out.status.success(), "{}", text(&out));
        use_minimal(&dir);
        std::fs::write(dir.join("eom/pipelines/hold.yaml"), HOLD).unwrap();
        std::fs::write(dir.join("eom/pipelines/loop.yaml"), LOOP).unwrap();
        git(&dir, &["add", "eom"]);
        git(&dir, &["commit", "-q", "-m", "eom"]);
        Repo { _tmp: tmp, dir }
    }

    /// A repository whose first commit holds `files`, set up with `eom
    /// init` and then `project.yaml` changed by `edit` before `eom/` is
    /// committed.
    pub fn with(
        files: &[(&str, &str)],
        edit: impl FnOnce(&mut eom::project::ProjectConfig),
    ) -> Repo {
        shared();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("app");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "app\n").unwrap();
        for (path, body) in files {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        let out = eom(
            &dir,
            &["init", "--yes", "--no-dry-run", "--key-prefix", "APP"],
        );
        assert!(out.status.success(), "{}", text(&out));
        use_minimal(&dir);
        let yaml = dir.join("eom/project.yaml");
        let mut config =
            eom::project::ProjectConfig::parse(&std::fs::read_to_string(&yaml).unwrap()).unwrap();
        config.verify.sandbox = sandbox_available();
        edit(&mut config);
        std::fs::write(&yaml, eom::init::render_project_yaml(&config)).unwrap();
        git(&dir, &["add", "eom"]);
        git(&dir, &["commit", "-q", "-m", "eom"]);
        Repo { _tmp: tmp, dir }
    }

    /// A repository whose first commit holds `files`, with no EO Mini set
    /// up: one a project gains with `eom repo add` (phase 6).
    pub fn plain(name: &str, files: &[(&str, &str)]) -> Repo {
        shared();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), format!("{name}\n")).unwrap();
        for (path, body) in files {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        Repo { _tmp: tmp, dir }
    }

    /// Another computer's clone of the repository at `from`, with EO Mini set
    /// up in it: its own store, worktrees and settings.
    pub fn clone_of(from: &Path) -> Repo {
        shared();
        let tmp = tempfile::tempdir().unwrap();
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--single-branch",
                "--branch",
                "main",
                from.to_str().unwrap(),
                "other-app",
            ],
        );
        let dir = tmp.path().join("other-app");
        let out = eom(&dir, &["init", "--yes", "--no-dry-run"]);
        assert!(out.status.success(), "{}", text(&out));
        Repo { _tmp: tmp, dir }
    }

    pub fn engine(&self) -> Engine {
        let Found::Project(p) = Project::find(&self.dir) else {
            panic!("not a project");
        };
        Engine::open(*p, eom_bin()).unwrap()
    }

    /// The item's worktree, where the item records it: from slice 6.4 in
    /// the project's worktree folder, outside the repository.
    pub fn worktree(&self, key: &str) -> PathBuf {
        let item = self.engine().item(key).unwrap();
        PathBuf::from(item.worktree.expect("the item has a worktree path"))
    }
}

/// Whether the verify sandbox starts on this machine. Projects in tests use
/// it when it does; with `EOM_REQUIRE_SANDBOX` set (as in CI), it must.
/// Windows has no verify sandbox yet, so there it's never available.
pub fn sandbox_available() -> bool {
    if cfg!(windows) {
        return false;
    }
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let tmp = tempfile::tempdir().unwrap();
        match eom::sandbox::probe(tmp.path()) {
            Ok(()) => true,
            Err(e) => {
                if std::env::var_os("EOM_REQUIRE_SANDBOX").is_some() {
                    panic!("EOM_REQUIRE_SANDBOX is set, but {e:#}");
                }
                eprintln!("note: tests run without the verify sandbox here: {e:#}");
                false
            }
        }
    })
}

/// Polls `f` until it's true, for up to 30 seconds.
pub fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

/// The item's step, read from the store without ticking.
pub fn step(engine: &Engine, key: &str) -> Option<String> {
    engine.item(key).unwrap().step
}

/// The one pending decision for `key`.
pub fn decision(engine: &Engine, key: &str) -> String {
    engine
        .store
        .pending_decisions()
        .unwrap()
        .into_iter()
        .find(|d| d.item == key)
        .map(|d| d.id)
        .expect("a pending decision")
}

pub fn job_states(engine: &Engine, key: &str) -> Vec<(String, String)> {
    engine
        .detail(key)
        .unwrap()
        .jobs
        .into_iter()
        .map(|j| (j.kind, j.state))
        .collect()
}
