//! Test profiles: named test commands a repository defines, picked per item
//! by the agent filing it (`item_create`'s `test_profiles`), with `all` (the
//! whole suite) and `none` built in. The item's `tests` check runs only the
//! profiles it picked, its implementer only the tests near its change, and
//! CI everything.

mod common;

use serde_json::{Value, json};

use common::work::*;
use common::*;
use eom::edit::ItemEdit;
use eom::engine::{Engine, NewItem};
use eom::profiles::Commands;

/// A repository whose whole suite fails, with a profile that passes
/// (`core`), one whose second command fails (`web`) and one that writes a
/// file the test can see (`mark`).
fn project() -> Repo {
    Repo::with(&[], |c| {
        c.test_cmd = Some("echo the whole suite ran; exit 1".into());
        c.test_profiles
            .insert("core".into(), Commands::One("echo core tests ran".into()));
        c.test_profiles.insert(
            "web".into(),
            Commands::Many(vec!["echo web tests ran".into(), "exit 1".into()]),
        );
    })
}

fn create_with(engine: &Engine, driver: &Driver, profiles: &[&str]) -> anyhow::Result<String> {
    Ok(engine
        .create_item(&NewItem {
            title: "Change something".into(),
            driver_id: Some(driver.id.clone()),
            test_profiles: profiles.iter().map(|s| s.to_string()).collect(),
            ..NewItem::default()
        })?
        .key)
}

/// Submits a change on the item and waits until EO Mini has judged it.
/// Returns the item's step and the `tests` check.
fn judge(engine: &Engine, driver: &Driver, repo: &Repo, key: &str) -> (String, Value) {
    wait_for_step(engine, key, "implement");
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(repo.worktree(key).join("a.txt"), "x\n").unwrap();
    done(engine, &tok, "Add a file");
    eventually(&format!("{key} judged"), || {
        let _ = engine.tick();
        !busy(engine, key)
            && (step(engine, key).as_deref() != Some("implement")
                || last_entry(engine, key).0 == "verify_failed")
    });
    let (_, payload) = last_entry(engine, key);
    let tests = payload["verification"]["checks"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .find(|c| c["check"] == "tests")
        .cloned()
        .unwrap_or_else(|| json!({ "missing": payload }));
    (step(engine, key).unwrap_or_default(), tests)
}

fn implement_brief(engine: &Engine, driver: &Driver, key: &str) -> String {
    wait_for_step(engine, key, "implement");
    let tok = lease(engine, driver, key, "implement");
    engine.brief(&tok).unwrap()["instructions"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn the_checks_run_only_the_profiles_the_item_picked() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);

    // One profile: only its command runs, and the whole suite doesn't.
    let core = create_with(&engine, &driver, &["core"]).unwrap();
    assert_eq!(
        engine.item(&core).unwrap().test_profiles,
        Some(vec!["core".to_string()])
    );
    let (step, tests) = judge(&engine, &driver, &repo, &core);
    assert_eq!(step, "review", "{tests}");
    assert_eq!(tests["ok"], true, "{tests}");
    let text = tests.to_string();
    assert!(text.contains("`core`"), "{text}");
    assert!(!text.contains("whole suite ran"), "{text}");

    // `none`: nothing runs, and the check says so.
    let none = create_with(&engine, &driver, &["none"]).unwrap();
    let (step, tests) = judge(&engine, &driver, &repo, &none);
    assert_eq!(step, "review", "{tests}");
    assert!(tests.to_string().contains("runs no tests"), "{tests}");

    // A profile whose second command fails fails the check.
    let web = create_with(&engine, &driver, &["core", "web"]).unwrap();
    let (_, tests) = judge(&engine, &driver, &repo, &web);
    assert_eq!(tests["ok"], false, "{tests}");
    assert_eq!(last_entry(&engine, &web).0, "verify_failed");

    // Nothing picked, or `all`: the whole suite, which fails here.
    for picked in [&[][..], &["all"][..], &["core", "all"][..]] {
        let key = create_with(&engine, &driver, picked).unwrap();
        assert_eq!(engine.item(&key).unwrap().test_profiles, None, "{picked:?}");
        let (_, tests) = judge(&engine, &driver, &repo, &key);
        assert_eq!(tests["ok"], false, "{picked:?} {tests}");
        assert_eq!(last_entry(&engine, &key).0, "verify_failed", "{picked:?}");
    }
}

#[test]
fn an_unknown_profile_or_none_with_another_is_refused() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let err = create_with(&engine, &driver, &["cor"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("cor"), "{err}");
    assert!(err.contains("core"), "the names there are: {err}");
    assert!(err.contains("web"), "{err}");
    let err = create_with(&engine, &driver, &["none", "core"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("none"), "{err}");
    // Nothing was filed.
    assert!(engine.store.open_items().unwrap().is_empty());
}

#[test]
fn the_brief_names_the_items_tests_and_the_implementer_runs_only_those_near_its_change() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);

    let key = create_with(&engine, &driver, &["core", "web"]).unwrap();
    let text = implement_brief(&engine, &driver, &key);
    assert!(
        text.contains(
            "`echo core tests ran`, then `echo web tests ran`, then `exit 1` (the test profiles `core` and `web`, picked for this item)"
        ),
        "{text}"
    );
    assert!(text.contains("Don't run the whole test suite"), "{text}");
    assert!(!text.contains("whole suite ran"), "{text}");

    let key = create_with(&engine, &driver, &["none"]).unwrap();
    let text = implement_brief(&engine, &driver, &key);
    assert!(
        text.contains("none (the item's test profile is `none`"),
        "{text}"
    );
    assert!(
        text.contains("if the item's tests are none, run no tests"),
        "{text}"
    );

    let key = create_with(&engine, &driver, &[]).unwrap();
    let text = implement_brief(&engine, &driver, &key);
    assert!(
        text.contains("`echo the whole suite ran; exit 1` (the project's test command)"),
        "{text}"
    );
}

#[test]
fn item_update_changes_the_profiles_until_the_item_ends() {
    let repo = project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_with(&engine, &driver, &["core"]).unwrap();
    let edit = |profiles: &[&str]| {
        engine.edit_item(
            &key,
            &ItemEdit {
                test_profiles: Some(profiles.iter().map(|s| s.to_string()).collect()),
                ..ItemEdit::default()
            },
            "only docs change here",
            "cli",
        )
    };

    let v = edit(&["none"]).unwrap();
    assert_eq!(v["status"], "edited", "{v}");
    assert_eq!(v["changed"], json!(["test_profiles"]), "{v}");
    assert_eq!(
        engine.item(&key).unwrap().test_profiles,
        Some(vec!["none".to_string()])
    );
    let edited = events(&engine, &key)
        .into_iter()
        .find(|(k, _)| k == "item_edited")
        .expect("the edit is logged");
    assert_eq!(
        edited.1["changes"]["test_profiles"],
        json!({ "from": ["core"], "to": ["none"] }),
        "{:?}",
        edited.1
    );

    // An unknown name changes nothing.
    let err = edit(&["nope"]).unwrap_err().to_string();
    assert!(err.contains("nope"), "{err}");
    assert_eq!(
        engine.item(&key).unwrap().test_profiles,
        Some(vec!["none".to_string()])
    );

    // [] goes back to the whole suite, and the next check runs it.
    edit(&[]).unwrap();
    assert_eq!(engine.item(&key).unwrap().test_profiles, None);
    let (_, tests) = judge(&engine, &driver, &repo, &key);
    assert_eq!(tests["ok"], false, "{tests}");
}

#[test]
fn the_preview_lists_the_profiles_and_what_the_pick_runs() {
    let repo = project();
    let engine = repo.engine();
    let v = engine
        .item_preview(&NewItem {
            test_profiles: vec!["web".into()],
            ..NewItem::default()
        })
        .unwrap();
    let p = &v["test_profiles"];
    let available = p["available"].as_object().unwrap();
    let names: Vec<&str> = available.keys().map(String::as_str).collect();
    assert_eq!(names, ["all", "none", "core", "web"], "{p}");
    assert!(
        p["available"]["all"]
            .as_str()
            .unwrap()
            .contains("whole suite"),
        "{p}"
    );
    assert_eq!(p["picked"], json!(["web"]), "{p}");

    let v = engine
        .item_preview(&NewItem {
            test_profiles: vec!["nope".into()],
            ..NewItem::default()
        })
        .unwrap();
    assert!(v.to_string().contains("nope"), "{v}");
}

#[test]
fn a_repository_without_eom_keeps_its_profiles_in_the_registry() {
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let here = web.dir.parent().unwrap();
    let out = eom(
        here,
        &[
            "project",
            "create",
            "Profiles",
            "--description",
            "Test profiles",
            "--key-prefix",
            "PR",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = eom(
        here,
        &[
            "repo",
            "add",
            web.dir.to_str().unwrap(),
            "--project",
            "Profiles",
            "--name",
            "web",
            "--description",
            "the browser client",
            "--test-profile",
            "unit=npm test",
            "--test-profile",
            "unit=npm run lint",
            "--test-profile",
            "e2e=npm run e2e",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let show = || {
        let out = eom(&web.dir, &["project", "show", "--json"]);
        assert!(out.status.success(), "{}", text(&out));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["repos"][0]["settings"]["test_profiles"].clone()
    };
    assert_eq!(
        show(),
        json!({ "unit": ["npm test", "npm run lint"], "e2e": "npm run e2e" })
    );

    // NAME= removes one; a built-in name is refused.
    let out = eom(
        &web.dir,
        &["repo", "update", "web", "--test-profile", "e2e="],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(show(), json!({ "unit": ["npm test", "npm run lint"] }));
    let out = eom(
        &web.dir,
        &["repo", "update", "web", "--test-profile", "none=true"],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("none"), "{}", text(&out));
}
