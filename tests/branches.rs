//! Branch settings per item and blockers that wait for a step: an item's
//! branch name, an outside ticket, the prefix set for every project, a
//! project or a repository, an item's own base branch, and stacked items,
//! whose branch starts from the item they wait on and whose PR targets that
//! item's branch until it merges.

mod common;

use common::delivery::{pass_without_checks, project, review};
use common::work::*;
use common::*;
use eom::branches::{Scope, set};
use eom::engine::{Engine, NewItem};
use eom::projects::Channel;
use std::collections::BTreeMap;

fn ids(engine: &Engine) -> (String, String) {
    let r = engine.project.registered.as_ref().unwrap();
    (r.project.id.clone(), r.repo.name.clone())
}

fn new(title: &str) -> NewItem {
    NewItem {
        title: title.into(),
        pipeline: Some("delivery".into()),
        ..NewItem::default()
    }
}

#[test]
fn an_items_branch_comes_from_its_key_a_ticket_or_a_name() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let (pid, repo_name) = ids(&engine);

    // The default: <prefix>/<KEY>, with this repository's own prefix so
    // nothing else running in these tests changes it.
    set(
        Scope::Repo,
        Some(&pid),
        Some(&repo_name),
        "ana/",
        None,
        Channel::Cli,
    )
    .unwrap();
    let a = engine.create_item(&new("By key")).unwrap();
    assert_eq!(a.branch.as_deref(), Some(format!("ana/{}", a.key).as_str()));
    assert_eq!(a.branch_prefix.as_ref().unwrap().from, "repo");

    let t = engine
        .create_item(&NewItem {
            ticket: Some("PROJ-123".into()),
            ..new("By ticket")
        })
        .unwrap();
    assert_eq!(t.branch.as_deref(), Some("ana/PROJ-123"));
    assert_eq!(
        engine.item(&t.key).unwrap().ticket.as_deref(),
        Some("PROJ-123")
    );

    let n = engine
        .create_item(&NewItem {
            branch: Some("feature/greeting".into()),
            ..new("By name")
        })
        .unwrap();
    assert_eq!(n.branch.as_deref(), Some("feature/greeting"));
    wait_for_step(&engine, &n.key, "implement");
    assert_eq!(
        git(&repo.worktree(&n.key), &["symbolic-ref", "--short", "HEAD"]),
        "feature/greeting"
    );

    // Refused: both at once, a name git won't take, a branch that's taken
    // and one git can't hold beside an existing branch.
    let refused = |item: NewItem| engine.create_item(&item).unwrap_err().to_string();
    let e = refused(NewItem {
        branch: Some("x".into()),
        ticket: Some("Y-1".into()),
        ..new("Both")
    });
    assert!(e.contains("not both"), "{e}");
    let e = refused(NewItem {
        branch: Some("bad..name".into()),
        ..new("Bad")
    });
    assert!(e.contains("can't be a branch name"), "{e}");
    let e = refused(NewItem {
        branch: Some("feature/greeting".into()),
        ..new("Taken")
    });
    assert!(e.contains("exists already"), "{e}");
    let e = refused(NewItem {
        branch: Some("feature/greeting/more".into()),
        ..new("Inside another")
    });
    assert!(e.contains("can't have both"), "{e}");
    let e = refused(NewItem {
        ticket: Some("PROJ-123".into()),
        ..new("Same ticket")
    });
    assert!(e.contains("PROJ-123"), "{e}");

    // The preview shows the same, before there's a key.
    let p = engine
        .item_preview(&NewItem {
            ticket: Some("PROJ-9".into()),
            ..new("")
        })
        .unwrap();
    assert_eq!(p["branch"], "ana/PROJ-9", "{p}");
    assert_eq!(p["pr_targets"], serde_json::json!(["main"]), "{p}");
}

#[test]
fn the_most_specific_prefix_wins() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let (pid, repo_name) = ids(&engine);
    let other = Repo::new(&[]);
    let (other_pid, _) = ids(&other.engine());

    set(Scope::Global, None, None, "everyone", None, Channel::Cli).unwrap();
    set(Scope::Project, Some(&pid), None, "proj", None, Channel::Cli).unwrap();
    let a = engine.create_item(&new("Project prefix")).unwrap();
    assert_eq!(
        a.branch.as_deref(),
        Some(format!("proj/{}", a.key).as_str())
    );
    let shown = eom::branches::show(Some(&other_pid)).unwrap();
    assert_eq!(shown["global"], "everyone", "{shown}");
    assert_eq!(shown["repos"][0]["applies"]["from"], "global", "{shown}");

    set(
        Scope::Repo,
        Some(&pid),
        Some(&repo_name),
        "mine",
        None,
        Channel::Cli,
    )
    .unwrap();
    let b = engine.create_item(&new("Repo prefix")).unwrap();
    assert_eq!(
        b.branch.as_deref(),
        Some(format!("mine/{}", b.key).as_str())
    );
    // Items already made keep their branch.
    assert_eq!(
        engine.item(&a.key).unwrap().branch.as_deref(),
        Some(format!("proj/{}", a.key).as_str())
    );

    // Clearing them goes back to the wider one, then to eom.
    set(
        Scope::Repo,
        Some(&pid),
        Some(&repo_name),
        "",
        None,
        Channel::Cli,
    )
    .unwrap();
    set(Scope::Project, Some(&pid), None, "", None, Channel::Cli).unwrap();
    let c = engine.create_item(&new("Global prefix")).unwrap();
    assert_eq!(
        c.branch.as_deref(),
        Some(format!("everyone/{}", c.key).as_str())
    );
    set(Scope::Global, None, None, "", None, Channel::Cli).unwrap();
    let d = engine.create_item(&new("No prefix set")).unwrap();
    assert_eq!(d.branch.as_deref(), Some(format!("eom/{}", d.key).as_str()));

    assert!(set(Scope::Global, None, None, "bad prefix", None, Channel::Cli).is_err());
    assert!(
        set(
            Scope::Repo,
            Some(&pid),
            Some("nope"),
            "x",
            None,
            Channel::Cli
        )
        .is_err()
    );
}

/// Takes a delivery item through implement and review to its PR watch,
/// past its checks, answering the reviewers question if it's asked.
fn to_watch(engine: &Engine, driver: &Driver, repo: &Repo, key: &str, file: &str) {
    wait_for_step(engine, key, "implement");
    let tok = lease(engine, driver, key, "implement");
    std::fs::write(repo.worktree(key).join(file), format!("{file}\n")).unwrap();
    done(engine, &tok, &format!("Write {file}"));
    review(engine, driver, key);
    // No checks run here, so reviewers are asked for once the PR watch has
    // seen that on two looks.
    pass_without_checks(engine, key);
    eventually(&format!("{key} past its checks"), || {
        let _ = engine.tick();
        !busy(engine, key)
            && matches!(
                step(engine, key).as_deref(),
                Some("choose-reviewers" | "watch-pr")
            )
    });
    if step(engine, key).as_deref() == Some("choose-reviewers") {
        decide(engine, key, "no_reviewers");
    }
    wait_for_step(engine, key, "watch-pr");
}

/// What the item's newest script entry with `field` reported.
fn entry_with(engine: &Engine, key: &str, field: &str) -> serde_json::Value {
    engine
        .detail(key)
        .unwrap()
        .entries
        .iter()
        .rev()
        .find(|e| !e.payload["entry"][field].is_null())
        .map(|e| e.payload["entry"].clone())
        .unwrap_or_else(|| panic!("no entry of {key} has {field}"))
}

fn driven(engine: &Engine) -> Driver {
    Driver::start(engine)
}

#[test]
fn an_items_own_base_branch_is_where_it_starts_and_its_pr_goes() {
    let (repo, gh) = project();
    // `release` is on origin; `local-only` isn't.
    git(&repo.dir, &["branch", "release", "main"]);
    git(&repo.dir, &["push", "-q", "origin", "release"]);
    git(&repo.dir, &["branch", "local-only", "main"]);
    let engine = repo.engine();
    let driver = driven(&engine);

    let r = engine
        .create_item(&NewItem {
            base_branch: Some("release".into()),
            driver_id: Some(driver.id.clone()),
            ..new("Fix on release")
        })
        .unwrap();
    assert_eq!(r.base_branch.as_deref(), Some("release"));
    to_watch(&engine, &driver, &repo, &r.key, "release.txt");
    assert_eq!(gh.pr(1)["base"], "release");

    // A base branch origin doesn't have: the PR goes to the repository's.
    let l = engine
        .create_item(&NewItem {
            base_branch: Some("local-only".into()),
            driver_id: Some(driver.id.clone()),
            ..new("Fix on a local branch")
        })
        .unwrap();
    to_watch(&engine, &driver, &repo, &l.key, "local.txt");
    assert_eq!(gh.pr(2)["base"], "main");
    let entry = entry_with(&engine, &l.key, "target");
    assert_eq!(entry["target"], "main", "{entry}");
    assert!(
        entry["target_note"]
            .as_str()
            .unwrap()
            .contains("local-only"),
        "{entry}"
    );

    // A base branch that isn't anywhere is refused.
    let e = engine
        .create_item(&NewItem {
            base_branch: Some("nowhere".into()),
            ..new("Nowhere")
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("nowhere"), "{e}");
}

#[test]
fn an_item_waiting_for_a_step_stacks_on_its_blocker_and_moves_off_it_when_it_merges() {
    let (repo, gh) = project();
    let engine = repo.engine();
    let driver = driven(&engine);
    let b = engine
        .create_item(&NewItem {
            driver_id: Some(driver.id.clone()),
            ..new("The base change")
        })
        .unwrap()
        .key;
    let a = engine
        .create_item(&NewItem {
            blocked_by: vec![b.clone()],
            blocker_steps: BTreeMap::from([(b.clone(), "review".to_string())]),
            driver_id: Some(driver.id.clone()),
            ..new("On top of it")
        })
        .unwrap()
        .key;
    assert_eq!(engine.item(&a).unwrap().state, "blocked");
    assert!(
        engine
            .waiting_on(&engine.item(&a).unwrap())
            .unwrap()
            .contains(&format!("{b} to reach review")),
    );
    // A step the blocker's pipeline doesn't have is refused.
    let e = engine
        .create_item(&NewItem {
            blocked_by: vec![b.clone()],
            blocker_steps: BTreeMap::from([(b.clone(), "nope".to_string())]),
            ..new("Bad step")
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("has no step nope"), "{e}");

    // B takes its PR; A starts once B reached review, from B's branch.
    to_watch(&engine, &driver, &repo, &b, "base.txt");
    let b_branch = engine.item(&b).unwrap().branch.unwrap();
    wait_for_step(&engine, &a, "implement");
    assert!(repo.worktree(&a).join("base.txt").is_file());
    let unblocked = events(&engine, &a)
        .into_iter()
        .find(|(k, _)| k == "item_unblocked")
        .unwrap()
        .1;
    assert_eq!(unblocked["stacked_on"], b.as_str(), "{unblocked}");

    // A's PR targets B's branch.
    to_watch(&engine, &driver, &repo, &a, "top.txt");
    assert_eq!(gh.pr(1)["base"], "main");
    assert_eq!(gh.pr(2)["base"], b_branch.as_str());

    // B merges: its branch lands on main, and A's watch moves A's PR to main.
    let tip = gh.tip(&b_branch).unwrap();
    git(
        &repo.dir,
        &["push", "-q", "origin", &format!("{tip}:refs/heads/main")],
    );
    gh.merge(1);
    // A watch that was already running when the PR merged reads it open, so
    // look again until the next one sees it.
    for _ in 0..3 {
        run_now(&engine, &b, "watch");
        wait_for_jobs(&engine, &b);
        if engine.item(&b).unwrap().pr_state.as_deref() == Some("merged") {
            break;
        }
    }
    assert_eq!(
        engine.item(&b).unwrap().pr_state.as_deref(),
        Some("merged"),
        "step {:?}, jobs {:?}, events {:?}",
        step(&engine, &b),
        job_states(&engine, &b),
        events(&engine, &b).iter().rev().take(6).collect::<Vec<_>>()
    );
    for _ in 0..3 {
        run_now(&engine, &a, "watch");
        if gh.pr(2)["base"] == "main" {
            break;
        }
    }
    assert_eq!(gh.pr(2)["base"], "main");
    let news = events(&engine, &a)
        .into_iter()
        .filter(|(k, _)| k == "pr_news")
        .map(|(_, v)| v["news"].to_string())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        news.contains(&format!("now targets main instead of {b_branch}")),
        "{news}"
    );
}

#[test]
fn a_stack_is_one_blocker_deep_and_a_reached_step_already_starts_the_item() {
    let (repo, _gh) = project();
    let engine = repo.engine();
    let driver = driven(&engine);
    let mk = |t: &str| {
        engine
            .create_item(&NewItem {
                driver_id: Some(driver.id.clone()),
                ..new(t)
            })
            .unwrap()
            .key
    };
    let b = mk("One");
    let c = mk("Two");
    let e = engine
        .create_item(&NewItem {
            blocked_by: vec![b.clone(), c.clone()],
            blocker_steps: BTreeMap::from([
                (b.clone(), "review".to_string()),
                (c.clone(), "review".to_string()),
            ]),
            ..new("On both")
        })
        .unwrap_err()
        .to_string();
    assert!(e.contains("stacked on one other item only"), "{e}");
    // With its own base branch it isn't stacked, so both may gate it.
    engine
        .create_item(&NewItem {
            blocked_by: vec![b.clone(), c.clone()],
            blocker_steps: BTreeMap::from([
                (b.clone(), "review".to_string()),
                (c.clone(), "review".to_string()),
            ]),
            base_branch: Some("main".into()),
            ..new("On both, from main")
        })
        .unwrap();

    // B is already past implement: an item waiting for that starts now,
    // stacked.
    wait_for_step(&engine, &b, "implement");
    let tok = lease(&engine, &driver, &b, "implement");
    std::fs::write(repo.worktree(&b).join("one.txt"), "one\n").unwrap();
    done(&engine, &tok, "Write one.txt");
    wait_for_step(&engine, &b, "review");
    let s = engine
        .create_item(&NewItem {
            blocked_by: vec![b.clone()],
            blocker_steps: BTreeMap::from([(b.clone(), "review".to_string())]),
            driver_id: Some(driver.id.clone()),
            ..new("Stacked at once")
        })
        .unwrap();
    assert!(
        s.notes.iter().any(|n| n.contains("stacked on")),
        "{:?}",
        s.notes
    );
    wait_for_step(&engine, &s.key, "implement");
    assert!(repo.worktree(&s.key).join("one.txt").is_file());
}

#[test]
fn blocked_by_takes_keys_and_steps() {
    use eom::mcp::{Blocker, blocker_gates};
    let parse = |v: serde_json::Value| {
        let list: Vec<Blocker> = serde_json::from_value(v).unwrap();
        blocker_gates(list)
    };
    let (keys, steps) = parse(serde_json::json!([
        "APP-1",
        { "item": "APP-2", "step": "review" },
        { "item": "APP-3", "wait": "reached", "step": "implement" },
        { "item": "APP-4", "wait": "finished" }
    ]))
    .unwrap();
    assert_eq!(keys, ["APP-1", "APP-2", "APP-3", "APP-4"]);
    assert_eq!(
        steps,
        BTreeMap::from([
            ("APP-2".to_string(), "review".to_string()),
            ("APP-3".to_string(), "implement".to_string()),
        ])
    );
    for bad in [
        serde_json::json!([{ "item": "APP-1", "wait": "reached" }]),
        serde_json::json!([{ "item": "APP-1", "wait": "finished", "step": "x" }]),
        serde_json::json!([{ "item": "APP-1", "wait": "none" }]),
        serde_json::json!([{ "item": "APP-1", "wait": "later" }]),
    ] {
        assert!(parse(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn a_pr_is_moved_only_off_a_branch_eo_mini_chose() {
    let remote = eom::shipped::RemoteInput {
        name: "origin".into(),
        base_branch: "eom/APP-1".into(),
        base_fallbacks: vec!["main".into()],
        stacked_on_branch: Some("eom/APP-1".into()),
        ..Default::default()
    };
    assert!(remote.retargets("main", "eom/APP-1"));
    assert!(remote.retargets("eom/APP-1", "main"));
    assert!(!remote.retargets("someones-branch", "main"));
    assert!(!remote.retargets("main", "main"));
    // An item with nothing to choose between leaves its PR's base alone.
    let plain = eom::shipped::RemoteInput {
        name: "origin".into(),
        base_branch: "main".into(),
        ..Default::default()
    };
    assert!(!plain.retargets("release", "main"));
}
