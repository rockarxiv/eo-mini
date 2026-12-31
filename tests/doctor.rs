//! What `eom doctor` and `eom validate` make of a repository that needs no
//! `eom/` of its own, of one that lost files from it, and of a push from the
//! OS timer's environment.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

mod common;
use common::*;

/// A project of one repository without `eom/`, added with `args`.
fn shipped(name: &str, args: &[&str]) -> Repo {
    let repo = Repo::plain(name, &[]);
    let out = eom(
        &repo.dir,
        &[
            "project",
            "create",
            name,
            "--description",
            "a test",
            "--key-prefix",
            "TST",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let mut add = vec![
        "repo",
        "add",
        ".",
        "--project",
        name,
        "--name",
        "app",
        "--description",
        "the app",
    ];
    add.extend_from_slice(args);
    let out = eom(&repo.dir, &add);
    assert!(out.status.success(), "{}", text(&out));
    repo
}

/// `eom doctor`'s checks, each as "level what".
fn doctor(dir: &Path) -> Vec<String> {
    let out = eom(dir, &["doctor", "--json"]);
    let v: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out)));
    v.as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{} {}",
                c["level"].as_str().unwrap(),
                c["what"].as_str().unwrap()
            )
        })
        .collect()
}

fn has(checks: &[String], level: &str, what: &str) -> bool {
    checks
        .iter()
        .any(|c| c.starts_with(level) && c.contains(what))
}

/// The codes `eom validate` gives, and whether it found no errors.
fn validate(dir: &Path) -> (Vec<String>, bool) {
    let out = eom(dir, &["validate", "--json"]);
    let v: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out)));
    let codes = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap().to_string())
        .collect();
    (codes, out.status.success())
}

fn assert_settings_missing(dir: &Path) {
    let (codes, fine) = validate(dir);
    assert!(!fine);
    assert!(codes.contains(&"project-missing".to_string()), "{codes:?}");
    let checks = doctor(dir);
    assert!(has(&checks, "fail", "eom validate finds"), "{checks:#?}");
    assert!(!has(&checks, "ok", "No eom/ here"), "{checks:#?}");
}

#[test]
fn a_repository_that_needs_no_eom_folder_has_nothing_to_fix() {
    for args in [
        &["--test-cmd", "sh test.sh"][..],
        &["--test-cmd", "sh test.sh", "--ask-before-push"][..],
    ] {
        let name = format!("no-eom-{}", args.len());
        let repo = shipped(&name, args);
        assert_eq!(validate(&repo.dir), (vec![], true));
        let out = text(&eom(&repo.dir, &["validate"]));
        assert!(out.contains("No eom/ here"), "{out}");

        let checks = doctor(&repo.dir);
        assert!(has(&checks, "ok", "No eom/ here"), "{checks:#?}");
        assert!(has(&checks, "ok", ".eom/ isn't excluded"), "{checks:#?}");
        for wrong in ["is missing", "isn't committed", "eom validate finds"] {
            assert!(
                !checks.iter().any(|c| c.contains(wrong)),
                "{wrong}: {checks:#?}"
            );
        }
    }
}

#[test]
fn settings_kept_in_the_registry_are_checked_too() {
    let repo = shipped("bad-default", &["--default-pipeline", "mine"]);
    let (codes, fine) = validate(&repo.dir);
    assert!(!fine);
    assert!(codes.contains(&"default-pipeline".to_string()), "{codes:?}");
    let out = text(&eom(&repo.dir, &["validate"]));
    assert!(
        out.contains("eom repo update app --default-pipeline delivery"),
        "{out}"
    );
    assert!(
        out.contains("eom repo update app --test-cmd COMMAND"),
        "{out}"
    );
    let checks = doctor(&repo.dir);
    assert!(
        has(
            &checks,
            "fail",
            "in the settings EO Mini keeps for this repository"
        ),
        "{checks:#?}"
    );
}

#[test]
fn a_repository_that_lost_its_eom_files_still_hears_of_it() {
    let repo = Repo::new(&[]);
    let eom_dir = repo.dir.join("eom");

    // The default pipeline alone.
    std::fs::remove_file(eom_dir.join("pipelines/minimal.yaml")).unwrap();
    assert!(!validate(&repo.dir).1);
    let checks = doctor(&repo.dir);
    assert!(
        has(&checks, "warn", "eom/pipelines/minimal.yaml"),
        "{checks:#?}"
    );
    git(&repo.dir, &["checkout", "-q", "--", "eom"]);

    // The settings file, then all of eom/.
    std::fs::remove_file(eom_dir.join("project.yaml")).unwrap();
    assert_settings_missing(&repo.dir);
    std::fs::remove_dir_all(&eom_dir).unwrap();
    assert_settings_missing(&repo.dir);

    // Taken out on another branch, items still start from main's eom/.
    git(&repo.dir, &["checkout", "-q", "-b", "without"]);
    git(&repo.dir, &["rm", "-rq", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "Take eom/ out"]);
    assert_settings_missing(&repo.dir);

    // Taken out of main as well, it's gone on purpose.
    git(&repo.dir, &["branch", "-f", "main", "without"]);
    assert!(validate(&repo.dir).1);
    assert!(has(&doctor(&repo.dir), "ok", "No eom/ here"));
}

#[test]
fn an_eom_folder_kept_out_of_git_is_missed_when_it_goes() {
    let repo = Repo::plain("ignored", &[]);
    let exclude = repo.dir.join(".git/info/exclude");
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    text.push_str("\n/eom/\n");
    std::fs::write(&exclude, text).unwrap();
    let out = eom(&repo.dir, &["init", "--yes", "--no-dry-run"]);
    assert!(out.status.success(), "{}", common::text(&out));
    assert!(has(&doctor(&repo.dir), "ok", "kept out of git on purpose"));

    // The pipelines are there without their settings file.
    std::fs::remove_file(repo.dir.join("eom/project.yaml")).unwrap();
    assert_settings_missing(&repo.dir);

    // With nothing left, items run, but not on the rules that were there.
    std::fs::remove_dir_all(repo.dir.join("eom")).unwrap();
    let checks = doctor(&repo.dir);
    assert!(
        has(&checks, "warn", "git ignores eom/ here, but there is no"),
        "{checks:#?}"
    );
}

#[test]
fn a_committed_repo_yaml_counts_as_committed() {
    let repo = shipped("repo-yaml", &[]);
    let eom_dir = repo.dir.join("eom");
    std::fs::create_dir_all(eom_dir.join("pipelines")).unwrap();
    std::fs::write(
        eom_dir.join("repo.yaml"),
        "base_branch: main\ntest_cmd: sh test.sh\n",
    )
    .unwrap();
    std::fs::write(
        eom_dir.join("pipelines/delivery.yaml"),
        eom::templates::DELIVERY,
    )
    .unwrap();
    assert!(has(&doctor(&repo.dir), "warn", "isn't committed yet"));
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "Set up EO Mini"]);
    let checks = doctor(&repo.dir);
    assert!(!has(&checks, "warn", "isn't committed yet"), "{checks:#?}");
    assert!(has(&checks, "ok", "eom/ validates"), "{checks:#?}");
}

/// A push over SSH, tried from the timer's environment. The stand-in for ssh
/// gives up without `ProgramData`, as OpenSSH does on Windows, and when it
/// sees a variable only the person's shell has.
#[test]
fn the_push_check_has_what_the_timer_has_and_no_more() {
    let repo = Repo::new(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let slashes = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let origin = tmp.path().join("origin.git");
    git(&repo.dir, &["init", "-q", "--bare", &slashes(&origin)]);
    let ssh = tmp.path().join("ssh.sh");
    std::fs::write(
        &ssh,
        format!(
            "env | grep -qi '^programdata=' || {{ echo 'no ProgramData' >&2; exit 255; }}\n\
             if env | grep -q '^ONLY_THIS_SHELL='; then echo 'the shell leaked in' >&2; exit 255; fi\n\
             exec git receive-pack '{}'\n",
            slashes(&origin)
        ),
    )
    .unwrap();
    for (k, v) in [
        ("remote.origin.url", "ssh://git@example.invalid/app.git"),
        ("ssh.variant", "simple"),
        ("core.sshCommand", &format!("sh '{}'", slashes(&ssh))),
    ] {
        git(&repo.dir, &["config", k, v]);
    }
    git(
        &repo.dir,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );

    let run = |args: &[&str]| {
        let out = Command::new(eom_bin())
            .args(args)
            .env("ProgramData", tmp.path())
            .env("EOM_TIMER_DIR", tmp.path().join("timers"))
            .env("EOM_NOTIFY_CMD", "true")
            .env("ONLY_THIS_SHELL", "1")
            .current_dir(&repo.dir)
            .output()
            .unwrap();
        text(&out)
    };
    run(&["timer", "install", "--no-start"]);

    let t = run(&["doctor"]);
    assert!(
        t.contains("A dry-run push to origin works from the timer's environment"),
        "{t}"
    );
    // A push that really fails is still reported.
    std::fs::write(
        &ssh,
        "echo 'Permission denied (publickey).' >&2\nexit 255\n",
    )
    .unwrap();
    let t = run(&["doctor"]);
    assert!(
        t.contains("A dry-run push to origin fails from the timer's environment"),
        "{t}"
    );
    run(&["timer", "uninstall"]);
}

#[test]
fn the_doctor_names_pr_labels_the_repository_does_not_have() {
    let repo = shipped("labels", &["--pr-labels", "automated,typpo"]);
    let gh = common::github::Github::attach(&repo);
    let out = eom(
        &repo.dir,
        &[
            "repo",
            "update",
            "app",
            "--github-repo",
            common::github::SLUG,
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    gh.set("labels", serde_json::json!(["automated"]));
    let checks = doctor(&repo.dir);
    assert!(
        has(&checks, "ok", "pull requests get the labels automated"),
        "{checks:#?}"
    );
    assert!(has(&checks, "warn", "`typpo`"), "{checks:#?}");
}

#[test]
fn the_doctor_says_who_new_pull_requests_are_assigned_to() {
    let repo = shipped("assignees", &[]);
    let gh = common::github::Github::attach(&repo);
    let update = |args: &[&str]| {
        let out = eom(&repo.dir, &[&["repo", "update", "app"], args].concat());
        assert!(out.status.success(), "{}", text(&out));
        doctor(&repo.dir)
    };
    let checks = update(&["--github-repo", common::github::SLUG]);
    assert!(
        has(&checks, "ok", "pull requests are assigned to me"),
        "{checks:#?}"
    );
    gh.set("collaborators", serde_json::json!(["sam"]));
    let checks = update(&["--pr-assignees", "sam, typpo"]);
    assert!(
        has(&checks, "ok", "pull requests are assigned to sam"),
        "{checks:#?}"
    );
    assert!(has(&checks, "warn", "`typpo`"), "{checks:#?}");
    let checks = update(&["--pr-assignees", "none"]);
    assert!(!has(&checks, "ok", "are assigned to"), "{checks:#?}");
}

#[test]
fn the_doctor_says_when_anyone_can_read_the_secret_patterns() {
    let repo = Repo::with(&[], |c| {
        c.github_repo = Some(common::github::SLUG.into());
        c.secret_patterns
            .insert("acme-token".into(), "acme_[a-z0-9]{16}".into());
    });
    let gh = common::github::Github::attach(&repo);
    let out = eom(
        &repo.dir,
        &[
            "repo",
            "update",
            "app",
            "--secret-pattern",
            r"internal-host=[a-z0-9]+\.corp\.example",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let checks = doctor(&repo.dir);
    assert!(
        has(
            &checks,
            "ok",
            "2 pattern(s) of your own too: acme-token, internal-host"
        ),
        "{checks:#?}"
    );
    assert!(!has(&checks, "warn", "anyone can read"), "{checks:#?}");
    gh.set("private", serde_json::json!(false));
    let checks = doctor(&repo.dir);
    assert!(has(&checks, "warn", "anyone can read"), "{checks:#?}");
}
