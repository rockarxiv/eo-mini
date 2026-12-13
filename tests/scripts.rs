//! Slice 5.1: custom script manifests. The proof from docs/slices.md: the
//! validator checks a manifest with its program, an item's rules keep the
//! committed copy of a script while the working tree changes, and an item
//! refuses to start on a script that isn't committed.

mod common;

use common::*;
use eom::engine::NewItem;

const LINTED: &str = "name: Linted
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: lint, failed: needs-attention }
  - id: lint
    kind: script
    run: lint
    routes: { clean: look, dirty: look, failed: needs-attention }
  - id: look
    kind: person
    question: \"Keep the item, or abandon it?\"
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

const LINT_YAML: &str = "summary: Runs the linter on the item's worktree.
results: [clean, dirty]
time_limit: 2m
";

const LINT_V1: &str = "#!/bin/sh\necho v1\n";
const LINT_V2: &str = "#!/bin/sh\necho v2\n";

fn write(repo: &Repo, path: &str, body: &str) {
    let p = repo.dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn item(title: &str) -> NewItem {
    NewItem {
        title: title.into(),
        body: String::new(),
        pipeline: Some("linted".into()),
        request_id: None,
        blocked_by: vec![],
        driver_id: None,
    }
}

#[test]
fn eom_validate_checks_manifests_and_the_steps_that_run_them() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);

    // A step that runs a script with no manifest names the missing file.
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    let t = text(&out);
    assert!(t.contains("unknown-script"), "{t}");
    assert!(t.contains("eom/scripts/lint.yaml"), "{t}");

    // A manifest whose program is missing is reported against the manifest.
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("script-program"), "{}", text(&out));

    // With its program it's clean.
    write(&repo, "eom/scripts/lint", LINT_V1);
    let out = eom(&repo.dir, &["validate"]);
    assert!(out.status.success(), "{}", text(&out));

    // A result the pipeline doesn't route is an error.
    write(
        &repo,
        "eom/scripts/lint.yaml",
        "results: [clean, dirty, skipped]\n",
    );
    let out = eom(&repo.dir, &["validate"]);
    assert!(!out.status.success());
    let t = text(&out);
    assert!(
        t.contains("unrouted-result") && t.contains("skipped"),
        "{t}"
    );
}

#[test]
fn an_item_refuses_a_script_that_isnt_committed() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);
    git(&repo.dir, &["add", "eom/pipelines"]);
    git(&repo.dir, &["commit", "-q", "-m", "linted"]);
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    write(&repo, "eom/scripts/lint", LINT_V1);

    let engine = repo.engine();
    let err = engine.create_item(&item("Lint")).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("lint") && msg.contains("commit"), "{msg}");

    // `eom script list` says the same.
    let out = eom(&repo.dir, &["script", "list"]);
    assert!(out.status.success(), "{}", text(&out));
    let t = text(&out);
    assert!(t.contains("lint (script step)"), "{t}");
    assert!(t.contains("Not committed on main"), "{t}");

    // Once committed, the script is known. Running it comes in slice 5.2,
    // so for now the item is still refused, with that reason.
    git(&repo.dir, &["add", "eom/scripts"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);
    let out = eom(&repo.dir, &["script", "list"]);
    assert!(
        text(&out).contains("Committed on main at"),
        "{}",
        text(&out)
    );
    let err = engine.create_item(&item("Lint")).unwrap_err();
    assert!(format!("{err:#}").contains("slice 5.2"), "{err:#}");
}

#[test]
fn rules_keep_the_committed_script_while_the_working_tree_changes() {
    let repo = Repo::new(&[]);
    write(&repo, "eom/pipelines/linted.yaml", LINTED);
    write(&repo, "eom/scripts/lint.yaml", LINT_YAML);
    write(&repo, "eom/scripts/lint", LINT_V1);
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "lint"]);
    let head = git(&repo.dir, &["rev-parse", "HEAD"]);
    let head = head.trim();

    // The working tree's program changes but isn't committed.
    write(&repo, "eom/scripts/lint", LINT_V2);

    let g = eom::git::Repo::discover(&repo.dir).unwrap();
    let rules = eom::snapshot::take(&g, &repo.dir.join("eom"), Some(head)).unwrap();
    let kept = &rules.custom_scripts["lint"];
    assert_eq!(kept.content, LINT_V1);
    assert_eq!(kept.program, "lint");
    assert_eq!(kept.manifest, LINT_YAML);
    assert_eq!(kept.hash, eom::custom::hash(LINT_YAML, "lint", LINT_V1));

    // `eom script list` and `eom doctor` both say the working tree changed.
    let t = text(&eom(&repo.dir, &["script", "list"]));
    assert!(t.contains("Changed since main's commit"), "{t}");
    let t = text(&eom(&repo.dir, &["doctor"]));
    assert!(
        t.contains("Script lint has changed since main's commit"),
        "{t}"
    );
}

#[test]
fn doctor_reports_missing_tools_and_secrets() {
    let repo = Repo::new(&[]);
    write(
        &repo,
        "eom/scripts/deploy.yaml",
        "results: [deployed]\nneeds: [eom-no-such-tool]\nsecrets: [DEPLOY_TOKEN]\n",
    );
    write(&repo, "eom/scripts/deploy", LINT_V1);
    let t = text(&eom(&repo.dir, &["doctor"]));
    assert!(t.contains("needs `eom-no-such-tool`"), "{t}");
    assert!(t.contains("DEPLOY_TOKEN"), "{t}");
    assert!(t.contains("isn't committed on main"), "{t}");
}
