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
