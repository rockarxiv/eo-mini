//! The project registry (phase 6, slice 1): registering a repository set up
//! the phase 5 way, two clones, `eom project list|show`, `eom migrate`, and
//! the order a session finds its project in.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::client::Client;

struct Env {
    tmp: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("gitconfig"),
            "[user]\n\tname = Test\n\temail = test@example.com\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        Env { tmp }
    }

    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }

    fn cmd(&self, dir: &Path, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("EOM_DATA_DIR", self.data())
            .env("EOM_CONFIG_DIR", self.tmp.path().join("config"))
            .env("EOM_TIMER_DIR", self.tmp.path().join("timer files"))
            .env_remove("EOM_CONTRACT_RANGE")
            .env_remove("EOM_PROJECT")
            .env("GIT_CONFIG_GLOBAL", self.tmp.path().join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c
    }

    fn eom(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd(dir, env!("CARGO_BIN_EXE_eom"))
            .args(args)
            .output()
            .unwrap()
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let out = self.cmd(dir, "git").args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out));
    }

    /// A repository with EO Mini set up and eom/ committed.
    fn project(&self, name: &str) -> PathBuf {
        let repo = self.tmp.path().join(name);
        std::fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
        self.git(&repo, &["add", "."]);
        self.git(&repo, &["commit", "-q", "-m", "first"]);
        let out = self.eom(&repo, &["init", "--yes", "--no-dry-run"]);
        assert_eq!(code(&out), 0, "{}", text(&out));
        self.git(&repo, &["add", "eom"]);
        self.git(&repo, &["commit", "-q", "-m", "Set up EO Mini"]);
        repo
    }

    fn json(&self, dir: &Path, args: &[&str]) -> serde_json::Value {
        let out = self.eom(dir, args);
        assert_eq!(code(&out), 0, "{}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out)))
    }
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn file_id(repo: &Path) -> String {
    let src = std::fs::read_to_string(repo.join("eom/project.yaml")).unwrap();
    eom::project::ProjectConfig::parse(&src).unwrap().project_id
}

#[test]
fn init_registers_the_project_with_its_one_repository() {
    let env = Env::new();
    let repo = env.project("app");
    let shown = env.json(&repo, &["project", "show", "--json"]);
    assert_eq!(shown["name"], "app", "{shown}");
    assert_eq!(shown["id"], file_id(&repo), "keeps the file's id: {shown}");
    let repos = shown["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1, "{shown}");
    assert_eq!(repos[0]["name"], "app");
    assert_eq!(repos[0]["base_branch"], "main");

    let st = env.json(&repo, &["status", "--json"]);
    assert_eq!(st["project"]["name"], "app", "{st}");
    assert_eq!(st["project"]["found_by"], "repository", "{st}");
    assert_eq!(st["project_id"], file_id(&repo), "{st}");

    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    let out = env.eom(&repo, &["status"]);
    assert!(
        text(&out).contains("EO Mini project app ("),
        "{}",
        text(&out)
    );
}

#[test]
fn a_phase_5_repository_is_registered_on_its_first_command() {
    let env = Env::new();
    let repo = env.project("app");
    // An item in flight before the upgrade.
    let mut c = Client::spawn(
        {
            let mut cmd = env.cmd(&repo, env!("CARGO_BIN_EXE_eom"));
            cmd.arg("mcp");
            cmd
        },
        &repo,
        "test",
    );
    let (created, err) = c.call(
        "item_create",
        serde_json::json!({ "title": "Add a greeting" }),
    );
    assert!(!err, "{created}");
    let key = created["key"].as_str().unwrap().to_string();
    drop(c);
    let store = env.json(&repo, &["status", "--json"])["store"].clone();
    // As before phase 6: no registry, the store where phase 5 kept it.
    std::fs::remove_file(env.data().join("registry.db")).unwrap();
    for f in ["registry.db-wal", "registry.db-shm"] {
        let _ = std::fs::remove_file(env.data().join(f));
    }
    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert!(listed.as_array().unwrap().is_empty(), "{listed}");

    let st = env.json(&repo, &["status", "--json"]);
    assert_eq!(st["store"], store, "the store stays where it is: {st}");
    assert_eq!(st["project"]["id"], file_id(&repo), "{st}");
    assert!(
        st["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["key"] == key),
        "the item carries on: {st}"
    );
    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[test]
fn two_clones_of_one_repository_are_two_projects() {
    let env = Env::new();
    let a = env.project("app");
    let b = env.tmp.path().join("app-copy");
    env.git(
        env.tmp.path(),
        &["clone", "-q", a.to_str().unwrap(), b.to_str().unwrap()],
    );
    let out = env.eom(&b, &["init", "--yes", "--no-dry-run"]);
    assert_eq!(code(&out), 0, "{}", text(&out));

    let sa = env.json(&a, &["status", "--json"]);
    let sb = env.json(&b, &["status", "--json"]);
    assert_ne!(sa["project"]["id"], sb["project"]["id"], "{sa} {sb}");
    assert_ne!(sa["project"]["name"], sb["project"]["name"], "{sa} {sb}");
    assert_ne!(sa["store"], sb["store"], "each keeps its own store");
    // The store, its secrets and markers keep the file's id in both.
    assert_eq!(sa["project_id"], file_id(&a));
    assert_eq!(sb["project_id"], file_id(&b));
    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
}

#[test]
fn a_linked_worktree_is_the_same_project() {
    let env = Env::new();
    let repo = env.project("app");
    let other = env.tmp.path().join("app-feature");
    env.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            other.to_str().unwrap(),
            "-b",
            "feature",
        ],
    );
    let a = env.json(&repo, &["status", "--json"]);
    let b = env.json(&other, &["status", "--json"]);
    assert_eq!(a["project"]["id"], b["project"]["id"], "{a} {b}");
    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[test]
fn migrate_registers_stores_it_can_place() {
    let env = Env::new();
    let repo = env.project("app");
    let gone = env.project("gone");
    std::fs::remove_file(env.data().join("registry.db")).unwrap();
    for f in ["registry.db-wal", "registry.db-shm"] {
        let _ = std::fs::remove_file(env.data().join(f));
    }
    std::fs::remove_dir_all(&gone).unwrap();

    let lines = env.eom(env.tmp.path(), &["migrate", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&lines.stdout).unwrap();
    let lines = v.as_array().unwrap();
    assert_eq!(lines.len(), 2, "{v}");
    let app = lines
        .iter()
        .find(|l| l["project_id"] == file_id(&repo))
        .expect("app's store");
    assert_eq!(app["project"], "app", "{v}");
    let other = lines
        .iter()
        .find(|l| l["project_id"] != file_id(&repo))
        .unwrap();
    assert!(other["project"].is_null(), "{v}");
    assert!(
        other["status"].as_str().unwrap().contains("not registered"),
        "{v}"
    );
    let listed = env.json(env.tmp.path(), &["project", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[test]
fn project_show_names_an_unknown_project_plainly() {
    let env = Env::new();
    env.project("app");
    let out = env.eom(env.tmp.path(), &["project", "show", "nope"]);
    assert_ne!(code(&out), 0);
    assert!(
        text(&out).contains("no EO Mini project named nope"),
        "{}",
        text(&out)
    );
    let out = env.eom(env.tmp.path(), &["project", "show"]);
    assert_ne!(code(&out), 0);
    assert!(
        text(&out).contains("in no EO Mini project"),
        "{}",
        text(&out)
    );
}

#[test]
fn doctor_says_when_a_registered_repository_is_gone() {
    let env = Env::new();
    let repo = env.project("app");
    let gone = env.project("gone");
    let ok = env.eom(&repo, &["doctor", "--json"]);
    let checks: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert!(
        checks.as_array().unwrap().iter().any(|c| c["what"]
            .as_str()
            .unwrap()
            .contains("2 registered projects")),
        "{checks}"
    );
    std::fs::remove_dir_all(&gone).unwrap();
    let out = env.eom(&repo, &["doctor", "--json"]);
    let checks: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let c = checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["what"].as_str().unwrap().contains("is gone from"))
        .unwrap_or_else(|| panic!("{checks}"));
    assert_eq!(c["level"], "warn");
}

/// The order a session finds its project in (plan §3): `--project`, then
/// `EOM_PROJECT`, then the repository it starts in.
#[test]
fn a_session_finds_its_project_in_order() {
    let env = Env::new();
    let a = env.project("alpha");
    let b = env.project("beta");
    let outside = env.tmp.path().join("notes");
    std::fs::create_dir_all(&outside).unwrap();

    let status = |dir: &Path, args: &[&str], project_env: Option<&str>| {
        let mut cmd = env.cmd(dir, env!("CARGO_BIN_EXE_eom"));
        cmd.arg("mcp").args(args);
        if let Some(p) = project_env {
            cmd.env("EOM_PROJECT", p);
        }
        let mut c = Client::spawn(cmd, dir, "test");
        let (v, _) = c.call("project_status", serde_json::json!({}));
        v
    };

    let v = status(&a, &[], None);
    assert_eq!(v["project"]["name"], "alpha", "{v}");
    assert_eq!(v["project"]["found_by"], "repository", "{v}");

    let v = status(&a, &[], Some("beta"));
    assert_eq!(
        v["project"]["name"], "beta",
        "EOM_PROJECT before the folder: {v}"
    );
    assert_eq!(v["project"]["found_by"], "env", "{v}");

    let v = status(&outside, &["--project", "alpha"], Some("beta"));
    assert_eq!(v["project"]["name"], "alpha", "--project first: {v}");
    assert_eq!(v["project"]["found_by"], "flag", "{v}");
    assert!(
        v["project"]["how"].as_str().unwrap().contains("--project"),
        "{v}"
    );

    let v = status(&outside, &[], None);
    assert_eq!(v["set_up"], false, "{v}");

    let v = status(&outside, &[], Some("nope"));
    assert_eq!(v["set_up"], false, "{v}");
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("no EO Mini project named nope"),
        "{v}"
    );
    let _ = b;
}

#[test]
fn repo_yaml_is_read_and_needs_a_registered_project() {
    let env = Env::new();
    let repo = env.project("app");
    let id = file_id(&repo);
    std::fs::rename(repo.join("eom/project.yaml"), repo.join("eom/repo.yaml")).unwrap();
    let st = env.json(&repo, &["status", "--json"]);
    assert_eq!(
        st["project"]["id"], id,
        "the registry knows the repository: {st}"
    );
    let out = env.eom(&repo, &["validate", "--json"]);
    assert!(text(&out).contains("repo-yaml-project"), "{}", text(&out));

    // A repository with only eom/repo.yaml that no project holds.
    let other = env.tmp.path().join("other");
    std::fs::create_dir_all(other.join("eom")).unwrap();
    env.git(&other, &["init", "-q", "-b", "main"]);
    std::fs::write(other.join("eom/repo.yaml"), "base_branch: main\n").unwrap();
    let out = env.eom(&other, &["status"]);
    assert_ne!(code(&out), 0);
    assert!(
        text(&out).contains("isn't set up for EO Mini"),
        "{}",
        text(&out)
    );
}

#[test]
fn global_poll_visits_each_enabled_store_once_and_survives_bad_projects() {
    let env = Env::new();
    let here = env.tmp.path();
    let first = env.project("api");
    let opts = ["poll", "--all", "--once", "--json"];
    // Commands work outside any repository, even before later projects exist.
    let timer = env.json(here, &["timer", "install", "--json"]);
    assert_eq!(timer["projects"].as_array().unwrap().len(), 1);
    env.project("web");
    let second_repo = here.join("assets");
    std::fs::create_dir(&second_repo).unwrap();
    env.git(&second_repo, &["init", "-q", "-b", "main"]);
    let out = env.eom(
        here,
        &[
            "repo",
            "add",
            second_repo.to_str().unwrap(),
            "--project",
            "api",
            "--name",
            "assets",
            "--description",
            "Assets",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let v = env.json(here, &opts);
    let projects = v["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2, "{v}");
    assert!(projects.iter().all(|p| p["report"].is_object()), "{v}");
    let v = env.json(here, &["timer", "disable", "--project", "api", "--json"]);
    assert_eq!(v["projects"][0]["enabled"], false, "{v}");
    let v = env.json(here, &opts);
    assert_eq!(v["projects"][0]["enabled"], false, "{v}");
    assert!(v["projects"][0]["report"].is_null());
    assert!(v["projects"][1]["report"].is_object());
    // A manual single-project poll still works, even when excluded.
    assert!(env.json(&first, &["poll", "--json"])["lines"].is_array());
    let v = env.json(here, &["timer", "enable", "--project", "api", "--json"]);
    assert_eq!(v["projects"][0]["enabled"], true);
    // The second registered repo can stand in when the first is gone.
    std::fs::rename(&first, here.join("gone")).unwrap();
    assert!(env.json(here, &opts)["projects"][0]["report"].is_object());
    std::fs::remove_dir_all(&second_repo).unwrap();
    let out = env.eom(
        here,
        &[
            "project",
            "create",
            "empty",
            "--description",
            "Empty",
            "--key-prefix",
            "EM",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = env.eom(here, &opts);
    assert_eq!(code(&out), 1, "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["projects"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    assert!(
        rows[0]["error"].is_string() && rows[1]["error"].is_string(),
        "{v}"
    );
    assert_eq!(rows[2]["project"], "web");
    assert!(rows[2]["report"].is_object(), "{v}");
    let v = env.json(here, &["timer", "status", "--json"]);
    assert_eq!(
        v["last_poll"]["failed"],
        serde_json::json!(["api", "empty"])
    );
}

#[test]
fn global_poll_skips_overlapping_rounds_and_recovers_when_the_lock_closes() {
    let env = Env::new();
    let here = env.tmp.path();
    env.project("api");
    let lock = std::fs::File::create(env.data().join("poll.lock")).unwrap();
    lock.try_lock().unwrap();
    let opts = ["poll", "--all", "--json"];
    let v = env.json(here, &opts);
    assert_eq!(v["busy"], true, "{v}");
    assert_eq!(v["projects"], serde_json::json!([]));
    drop(lock);
    assert_eq!(env.json(here, &opts)["busy"], false);
}

#[cfg(unix)]
fn legacy_files(here: &Path, id: &str) -> Vec<PathBuf> {
    let dir = here.join("timer files");
    std::fs::create_dir(&dir).unwrap();
    let legacy = if cfg!(target_os = "macos") {
        vec![format!("com.eo-mini.poll.{id}.plist")]
    } else {
        vec![
            format!("eom-poll-{id}.service"),
            format!("eom-poll-{id}.timer"),
        ]
    };
    for name in &legacy {
        std::fs::write(
            dir.join(name),
            "# Written by `eom timer install`; `eom timer uninstall` removes it.\n",
        )
        .unwrap();
    }
    legacy.iter().map(|f| dir.join(f)).collect()
}

#[cfg(unix)]
#[test]
fn legacy_only_uninstall_and_exclusions() {
    let env = Env::new();
    let here = env.tmp.path();
    let id = file_id(&env.project("app"));
    let old = legacy_files(here, &id);
    let disable = ["timer", "disable", "--project", "app", "--json"];
    let out = env.eom(here, &disable);
    assert!(!out.status.success());
    assert!(text(&out).contains("timer install"), "{}", text(&out));
    assert_eq!(
        env.json(here, &["timer", "status", "--json"])["projects"][0]["enabled"],
        true
    );
    env.json(here, &["timer", "uninstall", "--json"]);
    assert!(old.iter().all(|p| !p.exists()));
    assert_eq!(env.json(here, &disable)["projects"][0]["enabled"], false);
}

#[test]
fn global_timer_refuses_collisions_before_changing_any_file() {
    let env = Env::new();
    let here = env.tmp.path();
    let timer = env.json(here, &["timer", "install", "--json"]);
    let paths: Vec<_> = timer["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| PathBuf::from(p.as_str().unwrap()))
        .collect();
    let other = paths.last().unwrap();
    std::fs::write(other, "unrelated").unwrap();
    for action in ["install", "uninstall"] {
        let before = std::fs::read(&paths[0]).unwrap();
        let out = env.eom(here, &["timer", action]);
        assert!(!out.status.success());
        assert!(text(&out).contains("move it aside"), "{}", text(&out));
        assert_eq!(std::fs::read(&paths[0]).unwrap(), before);
        assert_eq!(std::fs::read_to_string(other).unwrap(), "unrelated");
    }
    if paths.len() > 1 {
        std::fs::remove_file(&paths[0]).unwrap();
        for action in ["install", "uninstall"] {
            assert!(!env.eom(here, &["timer", action]).status.success());
            assert!(!paths[0].exists());
            assert_eq!(std::fs::read_to_string(other).unwrap(), "unrelated");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn systemd_poll_keeps_the_service_alive_for_slow_job_runners() {
    let env = Env::new();
    let here = env.tmp.path();
    let repo = env.project("app");
    let file = repo.join("eom/project.yaml");
    let mut config =
        eom::project::ProjectConfig::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
    config.setup_cmd = Some("sleep 1".into());
    std::fs::write(file, eom::init::render_project_yaml(&config)).unwrap();
    std::fs::write(repo.join("eom/pipelines/hold.yaml"), common::HOLD).unwrap();
    env.git(&repo, &["add", "eom"]);
    env.git(&repo, &["commit", "-q", "-m", "Slow setup"]);

    // Only the simulated service may claim this job. Create it with MCP,
    // then disconnect before letting the scheduled poll start the runner.
    let st = env.json(&repo, &["status", "--json"]);
    let db = rusqlite::Connection::open(st["store"].as_str().unwrap()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER delay_claim BEFORE UPDATE OF state ON jobs
        WHEN NEW.state='running' BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    let mut cmd = env.cmd(&repo, env!("CARGO_BIN_EXE_eom"));
    cmd.arg("mcp");
    let mut c = Client::spawn(cmd, &repo, "test");
    let (created, err) = c.call(
        "item_create",
        serde_json::json!({"title":"Slow setup", "pipeline":"hold"}),
    );
    assert!(!err, "{created}");
    drop(c);
    db.execute_batch("DROP TRIGGER delay_claim").unwrap();

    let timer = env.json(here, &["timer", "install", "--json"]);
    let unit = std::fs::read_to_string(timer["files"][0].as_str().unwrap()).unwrap();
    assert!(unit.contains("Type=oneshot"));
    assert!(unit.contains("TimeoutStartSec=infinity"));
    assert!(unit.contains("Environment=EOM_TIMER_WAIT=1"));
    let out = env
        .cmd(here, env!("CARGO_BIN_EXE_eom"))
        .env("EOM_TIMER_WAIT", "1")
        .env("EOM_NOTIFY_CMD", "true")
        .args(["poll", "--all", "--once", "--notify"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    // The service exits here. Any still-running child would now be killed.
    let step: String = db
        .query_row("SELECT step FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(step, "look");
}

#[cfg(unix)]
#[test]
fn global_timer_migrates_generated_project_timers_only_on_activation() {
    let env = Env::new();
    let here = env.tmp.path();
    let project = env.project("project");
    let id = file_id(&project);
    let dir = here.join("timer files");
    let legacy = legacy_files(here, &id);
    let unrelated = dir.join("another.service");
    std::fs::write(&unrelated, "leave alone").unwrap();
    env.json(here, &["timer", "install", "--no-start", "--json"]);
    assert!(legacy.iter().all(|f| f.exists()));
    let timer = env.json(here, &["timer", "install", "--json"]);
    assert!(legacy.iter().all(|f| !f.exists()));
    let second = env.json(here, &["timer", "install", "--json"]);
    assert_eq!(timer["files"], second["files"]);
    env.json(here, &["timer", "uninstall", "--json"]);
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "leave alone");
}

/// Exercise the exact hidden launcher against an empty, isolated registry.
/// No task is registered and there is nothing to notify.
#[cfg(windows)]
#[test]
fn windows_launcher_runs_the_global_poll_from_a_path_with_spaces() {
    let env = Env::new();
    let here = env.tmp.path();
    let timer = env.json(here, &["timer", "install", "--no-start", "--json"]);
    let file = timer["files"][0].as_str().unwrap();
    assert_eq!(timer["kind"], "task-scheduler");
    let out = env
        .cmd(here, "cscript.exe")
        .args(["//NoLogo", "//E:JScript", file])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(env.data().join("last-poll.json").is_file());
}
