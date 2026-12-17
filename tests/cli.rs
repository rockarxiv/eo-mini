//! The `eom` binary end to end, in throwaway git repositories.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Env {
    tmp: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    fn repo(&self) -> PathBuf {
        let repo = self.tmp.path().join("app");
        if !repo.exists() {
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", "first"]);
        }
        repo
    }

    fn eom(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_eom"))
            .args(args)
            .current_dir(dir)
            .env("EOM_DATA_DIR", self.tmp.path().join("data"))
            .env("EOM_CONFIG_DIR", self.tmp.path().join("config"))
            .env_remove("EOM_CONTRACT_RANGE")
            .env("GIT_CONFIG_GLOBAL", self.tmp.path().join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }

    fn init(&self) -> PathBuf {
        let repo = self.repo();
        let out = self.eom(&repo, &["init", "--yes"]);
        assert_eq!(code(&out), 0, "{}", text(&out));
        repo
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", text(&out));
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

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

#[test]
fn version() {
    let env = Env::new();
    let out = env.eom(env.tmp.path(), &["--version"]);
    let expected = option_env!("EOM_RELEASE_VERSION").unwrap_or("0.0.0-dev");
    assert_eq!(
        text(&out).trim(),
        format!(
            "eom {expected} (contract {}, schema {})",
            eom::contract::CONTRACT,
            eom::store::SCHEMA_VERSION
        )
    );
    assert_eq!(code(&out), 0);
    assert!(
        text(&out).contains(&format!("contract {}", eom::contract::CONTRACT)),
        "{}",
        text(&out)
    );
}

#[test]
fn install_records_the_binary() {
    let env = Env::new();
    let out = env.eom(env.tmp.path(), &["install"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let recorded = std::fs::read_to_string(env.tmp.path().join("config/binary-path")).unwrap();
    let exe = eom::paths::canonical(env!("CARGO_BIN_EXE_eom")).unwrap();
    assert_eq!(PathBuf::from(recorded.trim()), exe);
}

#[test]
fn init_writes_the_project_and_validates() {
    let env = Env::new();
    let repo = env.init();
    for f in [
        "eom/project.yaml",
        "eom/pipelines/delivery.yaml",
        "eom/actions/implement.yaml",
        "eom/actions/review.yaml",
    ] {
        assert!(repo.join(f).is_file(), "{f} missing");
    }
    let project = std::fs::read_to_string(repo.join("eom/project.yaml")).unwrap();
    assert!(project.contains("test_cmd: cargo test"), "{project}");
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains("/.eom/"), "{exclude}");

    let out = env.eom(&repo, &["validate"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
}

#[test]
fn init_twice_keeps_the_files() {
    let env = Env::new();
    let repo = env.init();
    let before = std::fs::read_to_string(repo.join("eom/project.yaml")).unwrap();
    std::fs::write(repo.join("eom/pipelines/delivery.yaml"), "# mine\n").unwrap();
    let out = env.eom(&repo, &["init", "--yes"]);
    assert_eq!(
        std::fs::read_to_string(repo.join("eom/project.yaml")).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("eom/pipelines/delivery.yaml")).unwrap(),
        "# mine\n"
    );
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches("/.eom/").count(), 1);
    // The broken pipeline is reported, not overwritten.
    assert_ne!(code(&out), 2, "{}", text(&out));
}

#[test]
fn validate_names_a_dropped_route() {
    let env = Env::new();
    let repo = env.init();
    let path = repo.join("eom/pipelines/delivery.yaml");
    let src = std::fs::read_to_string(&path).unwrap();
    let mut v: serde_yaml_ng::Value = serde_yaml_ng::from_str(&src).unwrap();
    let implement = v["steps"]
        .as_sequence_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["id"] == "implement")
        .unwrap();
    implement["routes"]
        .as_mapping_mut()
        .unwrap()
        .remove("needs_input")
        .unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&v).unwrap()).unwrap();

    let out = env.eom(&repo, &["validate"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    let t = text(&out);
    assert!(
        t.contains("implement") && t.contains("needs_input") && t.contains("unrouted-result"),
        "{t}"
    );

    let out = env.eom(&repo, &["validate", "--json"]);
    let j = json(&out);
    assert!(j.to_string().contains("unrouted-result"), "{j}");
}

#[test]
fn validate_names_a_backward_move_without_cycles_exhausted() {
    let env = Env::new();
    let repo = env.init();
    let path = repo.join("eom/pipelines/delivery.yaml");
    let src = std::fs::read_to_string(&path).unwrap();
    let mut v: serde_yaml_ng::Value = serde_yaml_ng::from_str(&src).unwrap();
    let review = v["steps"]
        .as_sequence_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["id"] == "review")
        .unwrap();
    review["routes"]
        .as_mapping_mut()
        .unwrap()
        .remove("cycles_exhausted")
        .unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&v).unwrap()).unwrap();

    let out = env.eom(&repo, &["validate"]);
    assert_eq!(code(&out), 1);
    assert!(
        text(&out).contains("backward-needs-cycles"),
        "{}",
        text(&out)
    );
}

#[test]
fn validate_checks_named_files_and_the_shipped_ones() {
    let env = Env::new();
    let out = env.eom(env.tmp.path(), &["validate", "--builtin"]);
    assert_eq!(code(&out), 0, "{}", text(&out));

    let bad = env.tmp.path().join("bad.yaml");
    std::fs::write(&bad, "name: Bad\nsteps: []\n").unwrap();
    let out = env.eom(env.tmp.path(), &["validate", bad.to_str().unwrap()]);
    assert_eq!(code(&out), 1);
    assert!(text(&out).contains("empty-pipeline"), "{}", text(&out));
}

#[test]
fn status_and_log_answer_with_nothing_yet() {
    let env = Env::new();
    let repo = env.init();
    let out = env.eom(&repo, &["status"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let out = env.eom(&repo, &["status", "--json"]);
    let j = json(&out);
    assert_eq!(j["items"].as_array().map(|a| a.len()), Some(0), "{j}");

    let out = env.eom(&repo, &["log"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert!(text(&out).contains("No events yet"), "{}", text(&out));
    let out = env.eom(&repo, &["log", "--json"]);
    assert_eq!(json(&out), serde_json::json!([]));
}

#[test]
fn refuses_a_contract_outside_its_range() {
    let env = Env::new();
    let repo = env.init();
    let out = Command::new(env!("CARGO_BIN_EXE_eom"))
        .args(["status"])
        .current_dir(&repo)
        .env("EOM_DATA_DIR", env.tmp.path().join("data"))
        .env("EOM_CONFIG_DIR", env.tmp.path().join("config"))
        .env("EOM_CONTRACT_RANGE", "3-4")
        .output()
        .unwrap();
    assert_eq!(code(&out), 3, "{}", text(&out));
    assert!(text(&out).contains("contract"), "{}", text(&out));

    let out = env.eom(&repo, &["--contract-range", "1", "validate"]);
    assert_eq!(code(&out), 3, "{}", text(&out));

    let out = env.eom(&repo, &["--contract-range", "2-3", "status"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
}

#[test]
fn outside_a_project() {
    let env = Env::new();
    let plain = env.tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let out = env.eom(&plain, &["status"]);
    assert_eq!(code(&out), 2, "{}", text(&out));

    // A repo without eom/ says how to set it up.
    let repo = env.repo();
    let out = env.eom(&repo, &["status"]);
    assert_eq!(code(&out), 2);
    assert!(text(&out).contains("eom init"), "{}", text(&out));
}

#[test]
fn linked_worktrees_share_the_project_and_store() {
    let env = Env::new();
    let repo = env.init();
    git(&repo, &["add", "eom"]);
    git(&repo, &["commit", "-q", "-m", "eom"]);
    let other = env.tmp.path().join("app-feature");
    git(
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

    let a = json(&env.eom(&repo, &["status", "--json"]));
    let b = json(&env.eom(&other, &["status", "--json"]));
    assert!(a["project_id"].is_string() && a["store"].is_string(), "{a}");
    assert_eq!(a["project_id"], b["project_id"], "{a} {b}");
    assert_eq!(a["store"], b["store"], "{a} {b}");
}

#[test]
fn doctor_reports_on_a_fresh_project() {
    let env = Env::new();
    let repo = env.init();
    env.eom(&repo, &["install"]);
    let out = env.eom(&repo, &["doctor"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let out = env.eom(&repo, &["doctor", "--json"]);
    let j = json(&out);
    assert!(
        j.to_string().contains("not committed") || j.to_string().contains("commit"),
        "{j}"
    );
}

#[test]
fn migrate_brings_every_store_up_to_date() {
    let env = Env::new();
    env.init();
    let out = env.eom(env.tmp.path(), &["migrate"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
}

#[test]
fn init_pushes_without_asking_unless_told_to_ask() {
    let env = Env::new();
    let repo = env.init();
    let delivery = std::fs::read_to_string(repo.join("eom/pipelines/delivery.yaml")).unwrap();
    assert!(!delivery.contains("approve-push"), "{delivery}");
    assert!(delivery.contains("eom:publish@3"), "{delivery}");

    std::fs::remove_file(repo.join("eom/pipelines/delivery.yaml")).unwrap();
    let out = env.eom(&repo, &["init", "--yes", "--ask-before-push"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let delivery = std::fs::read_to_string(repo.join("eom/pipelines/delivery.yaml")).unwrap();
    assert!(delivery.contains("id: approve-push"), "{delivery}");
}

#[test]
fn init_writes_only_delivery_and_template_shows_what_it_wrote() {
    let env = Env::new();
    let repo = env.init();
    assert!(!repo.join("eom/pipelines/minimal.yaml").exists());
    let project = std::fs::read_to_string(repo.join("eom/project.yaml")).unwrap();
    assert!(project.contains("default_pipeline: delivery"), "{project}");

    let out = env.eom(&repo, &["template", "list"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let listed = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        listed.lines().any(|l| l == "pipelines/delivery.yaml"),
        "{listed}"
    );
    assert!(!listed.contains("minimal"), "{listed}");
    for file in listed.lines() {
        let out = env.eom(&repo, &["template", "show", file]);
        assert_eq!(code(&out), 0, "{}", text(&out));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            std::fs::read_to_string(repo.join("eom").join(file)).unwrap(),
            "{file} is what eom init wrote"
        );
    }
    let out = env.eom(
        &repo,
        &[
            "template",
            "show",
            "pipelines/delivery.yaml",
            "--ask-before-push",
        ],
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("id: approve-push"));
    let out = env.eom(&repo, &["template", "show", "pipelines/minimal.yaml"]);
    assert_ne!(code(&out), 0);
    assert!(text(&out).contains("eom template list"), "{}", text(&out));
}

#[test]
fn reference_prints_the_format_and_every_shipped_script() {
    let env = Env::new();
    let repo = env.init();
    let out = env.eom(&repo, &["reference"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let all = String::from_utf8_lossy(&out.stdout).to_string();
    for want in [
        "## Routing rules",
        "`$return`",
        "## Project scripts",
        "eom:request-reviewers@1",
    ] {
        assert!(all.contains(want), "{want}");
    }

    let out = env.eom(&repo, &["reference", "scripts", "eom:sync@2"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let sync = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        sync.contains("eom:sync@1 (") && sync.contains("new pipelines use @2"),
        "{sync}"
    );
    assert!(sync.contains("- review_changed: "), "{sync}");
    assert!(!sync.contains("publish"), "{sync}");

    let out = env.eom(&repo, &["reference", "scripts", "--json"]);
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let publish = j
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["run"] == "eom:publish@3")
        .unwrap();
    assert_eq!(publish["latest"], true);
    assert!(
        publish["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["meaning"].is_string())
    );

    let out = env.eom(&repo, &["reference", "scripts", "nope"]);
    assert_ne!(code(&out), 0);
    assert!(
        text(&out).contains("eom reference scripts"),
        "{}",
        text(&out)
    );
}
