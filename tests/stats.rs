//! `eom stats`: the numbers of real stores, in total, per project, per
//! repository and per item.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

use common::delivery::{self, watching};
use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};
use eom::stats::{self, Caught, ItemStats, State};

fn create_loop(engine: &Engine, driver: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            pipeline: Some("loop".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn verdict(engine: &Engine, driver: &Driver, key: &str, changes: &[&str]) {
    let tok = lease(engine, driver, key, "review");
    let answer = if changes.is_empty() {
        json!({ "result": "approved", "summary": "Fine." })
    } else {
        json!({ "result": "changes_requested", "summary": "Not yet.", "changes": changes })
    };
    engine.submit(&tok, &answer).unwrap();
}

fn project_id(engine: &Engine) -> String {
    engine.project.info().unwrap().id
}

fn one(engine: &Engine, key: &str) -> ItemStats {
    stats::item(
        &engine.project.repo.toplevel,
        key,
        Some(&project_id(engine)),
    )
    .unwrap()
    .item
}

fn caught(review_changes: usize, failed_tests: usize, failed_checks: usize) -> Caught {
    Caught {
        review_changes,
        failed_tests,
        failed_checks,
    }
}

#[test]
fn it_counts_reviews_and_tries_per_item_and_adds_them_up() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);

    // The reviewer asks for two changes, then approves.
    let finished = create_loop(&engine, &driver, "Reuse the implementer");
    let tok = lease(&engine, &driver, &finished, "implement");
    done(&engine, &tok, "Reuse it");
    verdict(&engine, &driver, &finished, &["Rename it.", "Test it."]);
    let tok = lease(&engine, &driver, &finished, "implement");
    done(&engine, &tok, "Rename and test it");
    verdict(&engine, &driver, &finished, &[]);
    let i = one(&engine, &finished);
    assert_eq!(i.state, State::Finished);
    assert_eq!((i.tries, i.review_rounds), (Some(2), Some(2)));
    assert_eq!(i.caught_before_pr, caught(2, 0, 0));
    assert_eq!(i.caught_after_pr, Caught::default());
    assert_eq!(i.repo, "app");
    // A second verdict on the same entry into the step isn't another round.
    engine
        .store
        .conn()
        .execute(
            "INSERT INTO orders (token_id, item_id, step, entry_id, state, generation, result, created_at)
             SELECT 't_twin', item_id, step, entry_id, 'submitted', 1, result, created_at
             FROM orders WHERE step = 'review' ORDER BY id DESC LIMIT 1",
            [],
        )
        .unwrap();
    assert_eq!(one(&engine, &finished).review_rounds, Some(2));

    // A turn that ended with a question isn't a try; the one at work is.
    let asking = create_loop(&engine, &driver, "Attachments");
    let tok = lease(&engine, &driver, &asking, "implement");
    engine.ask(&tok, "Which folder?").unwrap();
    assert_eq!(one(&engine, &asking).tries, Some(0));
    decide(&engine, &asking, "retry");
    lease(&engine, &driver, &asking, "implement");
    let i = one(&engine, &asking);
    assert_eq!((i.state, i.tries), (State::Open, Some(1)));
    assert_eq!(i.review_rounds, Some(0));

    let dropped = create_loop(&engine, &driver, "A bad idea");
    engine.cancel_item(&dropped, None, None).unwrap();
    assert_eq!(one(&engine, &dropped).state, State::Abandoned);

    let s = stats::read(Some(&project_id(&engine)), None).unwrap();
    assert_eq!(s.projects.len(), 1);
    let p = &s.projects[0];
    let n = &p.numbers;
    assert_eq!((n.items, n.finished, n.abandoned, n.open), (3, 1, 1, 1));
    assert_eq!((n.tries, n.review_rounds), (3, 2));
    assert_eq!(n.caught_before_pr, caught(2, 0, 0));
    // Only the finished item counts towards the averages.
    assert_eq!(n.average_tries, Some(2.0));
    assert_eq!(p.repos.len(), 1);
    assert_eq!(&p.repos[0].numbers, n);
    assert_eq!(&s.total, n);
    assert!(s.problems.is_empty(), "{:?}", s.problems);
}

#[test]
fn a_group_of_reviewers_is_one_round() {
    let repo = Repo::new(&[]);
    let pipeline = "name: Team
steps:
  - id: implement
    kind: agent
    role: implementer
    action: implement
    routes: { done: review, no_change: review, needs_input: needs-attention,
              attempts_exhausted: needs-attention }
  - id: review
    kind: group
    members:
      - { id: security, role: reviewer, action: review }
      - { id: general, role: reviewer, action: review }
    routes: { approved: done, changes_requested: implement, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: needs-attention
    kind: person
    question: \"Retry?\"
    results: [retry]
    routes: { retry: $return }
  - id: done
    kind: done
    outcome: success
";
    std::fs::write(repo.dir.join("eom/pipelines/team.yaml"), pipeline).unwrap();
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "Two reviewers"]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = engine
        .create_item(&NewItem {
            title: "x".into(),
            pipeline: Some("team".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    let approved = json!({ "result": "approved", "summary": "Fine." });

    // Both ask for something: one round, and every change counts.
    let tok = lease(&engine, &driver, &key, "implement");
    done(&engine, &tok, "x");
    let t = lease_group(&engine, &driver, &key);
    for (m, changes) in [
        ("security", vec!["One."]),
        ("general", vec!["Two.", "Three."]),
    ] {
        let answer = json!({ "result": "changes_requested", "summary": "No.", "changes": changes });
        engine.submit(&t[m], &answer).unwrap();
    }
    let i = one(&engine, &key);
    assert_eq!((i.tries, i.review_rounds), (Some(1), Some(1)));
    assert_eq!(i.caught_before_pr, caught(3, 0, 0));

    // One approves and one asks, twice over: the approval kept for the
    // second time isn't a verdict given again.
    let tok = lease(&engine, &driver, &key, "implement");
    done(&engine, &tok, "y");
    let t = lease_group(&engine, &driver, &key);
    engine.submit(&t["general"], &approved).unwrap();
    engine.ask(&t["security"], "Public?").unwrap();
    assert_eq!(one(&engine, &key).review_rounds, Some(2));
    decide(&engine, &key, "retry");
    let t = lease_group(&engine, &driver, &key);
    engine.ask(&t["security"], "Really?").unwrap();
    assert_eq!(one(&engine, &key).review_rounds, Some(2));
}

#[test]
fn a_turn_that_ends_with_no_answer_is_a_try() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_loop(&engine, &driver, "x");
    let tok = lease(&engine, &driver, &key, "implement");
    // Quiet for long enough that the release applies at once.
    engine.clock.set(Some(eom::ids::now_ms() + 30 * 60 * 1000));
    assert_eq!(engine.release(&tok, None).unwrap()["status"], "released");
    assert_eq!(one(&engine, &key).tries, Some(1));
    lease(&engine, &driver, &key, "implement");
    assert_eq!(one(&engine, &key).tries, Some(2));
}

#[test]
fn what_was_caught_is_split_at_the_first_pull_request() {
    let (repo, gh) = delivery::project();
    let engine = repo.engine();
    let driver = Driver::start(&engine);

    // The tests fail once before the pull request opens.
    let failing = engine
        .create_item(&NewItem {
            title: "Break it first".into(),
            pipeline: Some("delivery".into()),
            driver_id: Some(driver.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key;
    plan_approved(&engine, &driver, &failing);
    let tok = lease(&engine, &driver, &failing, "implement");
    let test = repo.worktree(&failing).join("test.sh");
    std::fs::write(&test, "echo broken; exit 1\n").unwrap();
    done(&engine, &tok, "Break the tests");
    wait_for_jobs(&engine, &failing);
    let tok = lease(&engine, &driver, &failing, "implement");
    std::fs::write(&test, "echo better\n").unwrap();
    done(&engine, &tok, "Mend the tests");
    wait_for_step(&engine, &failing, "review");
    let i = one(&engine, &failing);
    assert_eq!(i.caught_before_pr, caught(0, 1, 0));
    // The plan is the driver's own step, not a try.
    assert_eq!((i.tries, i.review_rounds), (Some(2), Some(0)));
    assert_eq!(i.pr_number, None);
    engine.cancel_item(&failing, None, None).unwrap();

    // Another one reaches its pull request with nothing caught. Then its CI
    // fails, and the reviewer asks for a change to the fix.
    let key = watching(&engine, &driver, &repo, &gh);
    let head = engine.item(&key).unwrap().pushed_commit.unwrap();
    gh.check(&head, "lint", "failure");
    run_now(&engine, &key, "watch");
    let tok = lease(&engine, &driver, &key, "implement");
    std::fs::write(repo.worktree(&key).join("hello.txt"), "hi\n").unwrap();
    done(&engine, &tok, "Say hi");
    wait_for_step(&engine, &key, "review");
    verdict(&engine, &driver, &key, &["Say hello."]);
    let i = one(&engine, &key);
    assert!(i.pr_number.is_some());
    assert_eq!(i.caught_before_pr, Caught::default());
    assert_eq!(i.caught_after_pr, caught(1, 0, 0));
    assert_eq!((i.tries, i.review_rounds), (Some(2), Some(2)));

    let id = project_id(&engine);
    let out = eom(&repo.dir, &["stats", "--project", &id]);
    let printed = text(&out);
    assert!(out.status.success(), "{printed}");
    assert!(
        printed.contains("Caught before a pull request opened: 0 changes the reviewer asked for, 1 failed test run and 0 other failed checks."),
        "{printed}"
    );
    assert!(
        printed.contains("Caught after it opened: 1 change the reviewer asked for"),
        "{printed}"
    );
}

#[test]
fn each_repository_has_its_own_numbers() {
    let (api, _gh) = delivery::project();
    let web = Repo::plain("web", &[("test.sh", "echo fine\n")]);
    let out = eom(
        &api.dir,
        &[
            "repo",
            "add",
            web.dir.to_str().unwrap(),
            "--name",
            "stats-web",
            "--description",
            "the web client",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let engine = api.engine();
    let driver = Driver::start(&engine);
    let create = |repo: &str| {
        engine
            .create_item(&NewItem {
                title: format!("In {repo}"),
                pipeline: Some("delivery".into()),
                driver_id: Some(driver.id.clone()),
                repo: Some(repo.into()),
                ..NewItem::default()
            })
            .unwrap()
            .key
    };
    let (a, old, w) = (create("app"), create("app"), create("stats-web"));
    engine.cancel_item(&w, None, None).unwrap();
    // An item from before items had a repository is in the first one.
    engine
        .store
        .conn()
        .execute("UPDATE items SET repo = NULL WHERE key = ?1", [&old])
        .unwrap();

    let id = project_id(&engine);
    let s = stats::read(Some(&id), None).unwrap();
    let by_repo: Vec<(&str, usize, usize)> = s.projects[0]
        .repos
        .iter()
        .map(|r| (r.name.as_str(), r.numbers.open, r.numbers.abandoned))
        .collect();
    assert_eq!(by_repo, [("app", 2, 0), ("stats-web", 0, 1)]);

    // One repository, from any folder: only this project has that name.
    let s = stats::read(None, Some("stats-web")).unwrap();
    assert_eq!(s.projects.len(), 1);
    assert_eq!(s.total.items, 1);
    assert_eq!(s.projects[0].items[0].key, w);
    let out = eom(&web.dir, &["stats", "--repo", "stats-web"]);
    let printed = text(&out);
    assert!(
        printed.contains(" / stats-web. 1 abandoned, 0 open."),
        "{printed}"
    );
    assert!(printed.contains("In stats-web"), "{printed}");
    assert!(!printed.contains(&format!("{a} ")), "{printed}");

    let err = stats::read(Some(&id), Some("mobile")).unwrap_err();
    assert!(format!("{err:#}").contains("no repository named mobile"));
    let err = stats::read(Some("no-such-project"), None).unwrap_err();
    assert!(format!("{err:#}").contains("no EO Mini project named no-such-project"));
}

#[test]
fn unreadable_rules_leave_out_only_tries_and_reviews() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_loop(&engine, &driver, "x");
    let tok = lease(&engine, &driver, &key, "implement");
    done(&engine, &tok, "x");
    verdict(&engine, &driver, &key, &["One.", "Two."]);
    engine
        .store
        .conn()
        .execute("UPDATE snapshots SET content = 'gone'", [])
        .unwrap();
    let s = stats::read(Some(&project_id(&engine)), None).unwrap();
    let i = &s.projects[0].items[0];
    assert_eq!((i.tries, i.review_rounds), (None, None));
    assert_eq!(i.caught_before_pr.review_changes, 2);
    assert_eq!(s.problems.len(), 1, "{:?}", s.problems);
    assert!(s.problems[0].contains(&key), "{:?}", s.problems);
}

/// Runs `eom` with a data folder of its own, so the projects are only these.
fn eom_in(data: &Path, dir: &Path, args: &[&str]) -> Output {
    shared();
    Command::new(eom_bin())
        .args(args)
        .current_dir(dir)
        .env("EOM_DATA_DIR", data)
        .output()
        .unwrap()
}

#[test]
fn every_project_is_added_up_and_one_that_cant_be_read_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let run = |dir: &Path, args: &[&str]| eom_in(&data, dir, args);

    let out = run(tmp.path(), &["stats"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));

    let repos: Vec<Repo> = ["shop", "blog"]
        .iter()
        .map(|n| Repo::plain(n, &[]))
        .collect();
    for r in &repos {
        let out = run(&r.dir, &["init", "--yes", "--no-dry-run", "--no-sandbox"]);
        assert!(out.status.success(), "{}", text(&out));
    }
    let out = run(tmp.path(), &["stats"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("No items yet in 2 projects."));

    // The same key in both projects: the folder says which one is meant.
    let json = |out: &Output| -> Value { serde_json::from_slice(&out.stdout).unwrap() };
    let listed = json(&run(tmp.path(), &["project", "list", "--json"]));
    let store = |name: &str| {
        let rows = listed.as_array().unwrap();
        let p = rows.iter().find(|p| p["name"] == name).unwrap();
        Path::new(p["store_dir"].as_str().unwrap()).join("store.db")
    };
    for name in ["shop", "blog"] {
        eom::store::Store::open(&store(name))
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO items (key, title, pipeline, state, outcome, created_at, updated_at)
                 VALUES ('X-1', ?1, 'delivery', 'done', 'success', 1, 1)",
                [format!("For the {name}")],
            )
            .unwrap();
    }
    let s = json(&run(tmp.path(), &["stats", "--json"]));
    assert_eq!(s["total"]["finished"], 2, "{s}");
    assert_eq!(s["projects"][0]["finished"], 1, "{s}");
    assert_eq!(s["projects"][1]["repos"][0]["finished"], 1, "{s}");
    assert_eq!(s["projects"][1]["items"][0]["key"], "X-1", "{s}");
    let out = run(tmp.path(), &["stats", "X-1"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out).contains("X-1 is in 2 projects"),
        "{}",
        text(&out)
    );
    let i = json(&run(&repos[1].dir, &["stats", "X-1", "--json"]));
    assert_eq!(i["project"], "blog", "{i}");
    assert_eq!(i["title"], "For the blog", "{i}");
    let out = run(tmp.path(), &["stats", "X-9"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("no item X-9"), "{}", text(&out));

    // One store is broken: the rest still counts, and the exit code says so.
    let broken = store("shop");
    std::fs::write(&broken, "not a database").unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut f = broken.clone().into_os_string();
        f.push(suffix);
        let _ = std::fs::remove_file(f);
    }
    let out = run(tmp.path(), &["stats"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("Can't read shop"), "{}", text(&out));
    assert!(
        text(&out).contains("finished 1 item in blog"),
        "{}",
        text(&out)
    );
}

#[test]
fn reading_the_numbers_changes_nothing() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let driver = Driver::start(&engine);
    let key = create_loop(&engine, &driver, "x");
    let before = (events(&engine, &key), step(&engine, &key));
    assert!(eom(&repo.dir, &["stats"]).status.code().is_some());
    one(&engine, &key);
    assert_eq!((events(&engine, &key), step(&engine, &key)), before);
}
