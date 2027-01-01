//! The project tools (plan §6, phase 6 slice 3): a session in a folder that
//! is no repository sets up a project from two checkouts and files an item;
//! the writes need the person's words and are logged; the refusals; the
//! session's binding kept across an `eom mcp` restart; and the same changes
//! from a terminal.

mod common;

use std::path::Path;
use std::process::{Child, Command, Stdio};

use common::client::Client;
use common::*;
use serde_json::{Value, json};

/// A process standing in for the agent host, so the session has a binding
/// of its own, apart from every other test's.
struct Host(Child);

impl Host {
    fn start() -> Host {
        shared();
        Host(
            Command::new(eom_bin())
                .arg("mcp")
                .current_dir(std::env::temp_dir())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn client(&self, dir: &Path) -> Client {
        let mut cmd = Command::new(eom_bin());
        cmd.arg("mcp").env("EOM_HOST_PID", self.0.id().to_string());
        Client::spawn(cmd, dir, "test")
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn ok(c: &mut Client, tool: &str, args: Value) -> Value {
    let (v, err) = c.call(tool, args);
    assert!(!err, "{tool}: {v}");
    v
}

fn refused(c: &mut Client, tool: &str, args: Value) -> String {
    let (v, err) = c.call(tool, args);
    assert!(err, "{tool} should be refused: {v}");
    v["error"].as_str().unwrap().to_string()
}

/// The registry's changes for a project, as (what, quote, channel).
fn changes(project_id: &str) -> Vec<(String, Option<String>, String)> {
    let path = Path::new(&std::env::var_os("EOM_DATA_DIR").unwrap()).join("registry.db");
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT what, quote, channel FROM changes WHERE project_id = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_session_outside_any_repository_sets_up_a_project_and_files_an_item() {
    let api = Repo::plain("api", &[]);
    let web = Repo::plain("web", &[]);
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());

    let v = ok(&mut c, "next", json!({}));
    assert_eq!(v["kind"], "no_project");
    assert!(!names(&c.tools()).contains(&"item_create".to_string()));

    // Writes need the person's words.
    let args = json!({
        "name": "Shop", "description": "The online shop", "key_prefix": "SHOP", "quote": " "
    });
    assert!(refused(&mut c, "project_create", args).contains("quote"));
    let args = json!({
        "name": "Shop", "description": "", "key_prefix": "SHOP", "quote": "yes, make it"
    });
    assert!(refused(&mut c, "project_create", args).contains("description"));
    let args = json!({
        "name": "Shop", "description": "The online shop", "key_prefix": "shop", "quote": "yes"
    });
    assert!(refused(&mut c, "project_create", args).contains("key prefix"));

    let shop = ok(
        &mut c,
        "project_create",
        json!({
            "name": "Shop", "description": "The online shop", "key_prefix": "SHOP",
            "quote": "Yes, set up Shop"
        }),
    );
    let id = shop["id"].as_str().unwrap().to_string();
    let args = json!({
        "name": "Shop", "description": "Again", "key_prefix": "SHO", "quote": "yes"
    });
    assert!(refused(&mut c, "project_create", args).contains("already"));

    let sandbox = !sandbox_available();
    for (repo, desc) in [(&api, "The Go API"), (&web, "The web client")] {
        let v = ok(
            &mut c,
            "repo_add",
            json!({
                "project": "Shop", "path": repo.dir.to_str().unwrap(), "description": desc,
                "quote": "add both checkouts", "test_cmd": "true", "no_sandbox": sandbox
            }),
        );
        assert_eq!(v["base_branch"], "main");
    }
    // A path another project holds, and one that is no repository.
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Other", "description": "Another one", "key_prefix": "OTH", "quote": "yes" }),
    );
    let args = json!({
        "project": "Other", "path": web.dir.to_str().unwrap(), "description": "again", "quote": "yes"
    });
    assert!(refused(&mut c, "repo_add", args).contains("of the project Shop already"));
    let args = json!({
        "project": "Other", "path": parent.path().to_str().unwrap(), "description": "x", "quote": "yes"
    });
    assert!(refused(&mut c, "repo_add", args).contains("isn't a git repository"));

    let list = ok(&mut c, "project_list", json!({}));
    let row = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Shop")
        .unwrap()
        .clone();
    assert_eq!(row["repos"], json!(["api", "web"]));
    assert_eq!(row["this_session"], false);

    // The person names the project.
    let v = ok(&mut c, "project_use", json!({ "project": "Shop" }));
    assert_eq!(v["set_up"], true, "{v}");
    assert!(names(&c.tools()).contains(&"item_create".to_string()));
    let st = ok(&mut c, "project_status", json!({}));
    assert_eq!(st["project"]["name"], "Shop");
    assert_eq!(st["project"]["found_by"], "bound");

    let read = ok(&mut c, "project_read", json!({}));
    assert_eq!(read["this_session"], true);
    let web_row = &read["repos"][1];
    assert_eq!(web_row["description"], "The web client");
    assert_eq!(
        web_row["test_cmd"],
        json!({ "value": "true", "from": "registry" })
    );
    let lines: Vec<&str> = web_row["pipelines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["delivers"].as_str().unwrap())
        .collect();
    // `delivery` is the only shipped pipeline.
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("delivery:")
            && lines[0].contains("pull request, ready for review")
            && !lines[0].contains("asks you before each push"),
        "{lines:?}"
    );

    // Filing work without naming the repository lists them.
    let e = refused(&mut c, "item_create", json!({ "title": "Fix the login" }));
    assert!(
        e.contains("api (The Go API)") && e.contains("web (The web client)"),
        "{e}"
    );
    let e = refused(
        &mut c,
        "item_create",
        json!({ "title": "Fix the login", "repo": "web", "pipeline": "minimal" }),
    );
    assert!(e.contains("there's no pipeline `minimal`"), "{e}");
    let item = ok(
        &mut c,
        "item_create",
        json!({ "title": "Fix the login", "repo": "web" }),
    );
    assert_eq!(item["key"], "SHOP-1");

    // Changing a repository: the person's words, and no open items to remove it.
    let args = json!({ "repo": "web", "quote": "", "description": "x" });
    assert!(refused(&mut c, "repo_update", args).contains("quote"));
    let v = ok(
        &mut c,
        "repo_update",
        json!({ "repo": "web", "quote": "call it the storefront", "description": "The storefront" }),
    );
    assert_eq!(v["description"], "The storefront");
    let args = json!({ "repo": "web", "quote": "take it out" });
    assert!(refused(&mut c, "repo_remove", args).contains("SHOP-1"));
    let v = ok(
        &mut c,
        "project_update",
        json!({ "quote": "rename it", "description": "The shop and its storefront" }),
    );
    assert_eq!(v["name"], "Shop");

    // The binding outlives this server.
    drop(c);
    let mut c = host.client(parent.path());
    let st = ok(&mut c, "project_status", json!({}));
    assert_eq!(st["project"]["name"], "Shop", "{st}");
    let d = ok(&mut c, "item_detail", json!({ "key": "SHOP-1" }));
    assert_eq!(d["key"], "SHOP-1");
    let v = ok(
        &mut c,
        "item_cancel",
        json!({ "key": "SHOP-1", "quote": "drop it" }),
    );
    assert!(v.is_object());
    eventually("the item to end", || {
        !c.call(
            "repo_remove",
            json!({ "repo": "web", "quote": "take it out" }),
        )
        .1
    });
    let read = ok(&mut c, "project_read", json!({}));
    assert_eq!(read["repos"].as_array().unwrap().len(), 1);

    // Every change is logged with the person's words and the channel.
    let log = changes(&id);
    let whats: Vec<&str> = log.iter().map(|(w, _, _)| w.as_str()).collect();
    assert_eq!(
        whats,
        [
            "project_create",
            "repo_add",
            "repo_add",
            "repo_update",
            "project_update",
            "repo_remove"
        ]
    );
    assert_eq!(log[0].1.as_deref(), Some("Yes, set up Shop"));
    assert!(log.iter().all(|(_, q, ch)| ch == "mcp" && q.is_some()));

    // Another session in the same folder has no project until it's named.
    let other = Host::start();
    let mut c2 = other.client(parent.path());
    assert_eq!(ok(&mut c2, "next", json!({}))["kind"], "no_project");
}

#[test]
fn a_session_in_a_repository_cant_switch_projects() {
    let repo = Repo::new(&[]);
    let host = Host::start();
    let mut c = host.client(&repo.dir);
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Elsewhere", "description": "Another project", "key_prefix": "ELS", "quote": "yes" }),
    );
    let e = refused(&mut c, "project_use", json!({ "project": "Elsewhere" }));
    assert!(e.contains("another project"), "{e}");
    let e = refused(&mut c, "project_use", json!({ "project": "Nowhere" }));
    assert!(e.contains("no EO Mini project named Nowhere"), "{e}");
}

#[test]
fn a_project_with_no_repositories_yet_says_to_add_one() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Empty", "description": "Nothing yet", "key_prefix": "EMP", "quote": "yes" }),
    );
    let v = ok(&mut c, "project_use", json!({ "project": "Empty" }));
    assert_eq!(v["set_up"], false);
    assert!(v["rule"].as_str().unwrap().contains("repo_add"), "{v}");
    let v = ok(&mut c, "next", json!({}));
    assert_eq!(v["kind"], "no_project");
    assert!(
        v["rule"].as_str().unwrap().contains("no repositories"),
        "{v}"
    );
    let read = ok(&mut c, "project_read", json!({}));
    assert_eq!(read["name"], "Empty");

    // Adding the first repository gives the session its project.
    let api = Repo::plain("api", &[]);
    ok(
        &mut c,
        "repo_add",
        json!({ "path": api.dir.to_str().unwrap(), "description": "The API", "quote": "add it" }),
    );
    assert!(names(&c.tools()).contains(&"item_create".to_string()));
    let st = ok(&mut c, "project_status", json!({}));
    assert_eq!(st["project"]["name"], "Empty");
}

#[test]
fn a_repository_without_eom_keeps_its_pr_title_format_in_the_registry() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Titles", "description": "PR titles", "key_prefix": "TIT", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |format: &str| {
        json!({
            "project": "Titles", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "titles start with feat", "pr_title": format
        })
    };
    let e = refused(&mut c, "repo_add", add("{type}: {title}"));
    assert!(e.contains("only placeholders"), "{e}");
    ok(&mut c, "repo_add", add("feat: {title}"));
    ok(&mut c, "project_use", json!({ "project": "Titles" }));
    let v = ok(&mut c, "item_preview", json!({ "repo": "web" }));
    assert_eq!(v["pr_title"]["format"], "feat: {title}", "{v}");

    // Changed on the command line, where "" clears it.
    let change = |format: &str| eom(&web.dir, &["repo", "update", "web", "--pr-title", format]);
    let out = change("no placeholder");
    assert!(!out.status.success());
    assert!(text(&out).contains("leaves out {title}"), "{}", text(&out));
    let mut shown = |format: &str| {
        let out = change(format);
        assert!(out.status.success(), "{}", text(&out));
        ok(&mut c, "project_read", json!({}))["repos"][0]["pr_title"].clone()
    };
    assert_eq!(
        shown("{title} ({ticket})"),
        json!({ "value": "{title} ({ticket})", "from": "registry" })
    );
    assert_eq!(shown(""), json!({ "value": null, "from": "registry" }));
}

#[test]
fn a_repository_without_eom_keeps_its_pr_labels_in_the_registry() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Labels", "description": "PR labels", "key_prefix": "LAB", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |labels: Value| {
        json!({
            "project": "Labels", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "label them automated", "pr_labels": labels
        })
    };
    let e = refused(&mut c, "repo_add", add(json!(["automated, ui"])));
    assert!(e.contains("has a comma"), "{e}");
    ok(&mut c, "repo_add", add(json!([" automated ", "ui"])));
    ok(&mut c, "project_use", json!({ "project": "Labels" }));
    let mut shown = || ok(&mut c, "project_read", json!({}))["repos"][0]["pr_labels"].clone();
    assert_eq!(
        shown(),
        json!({ "value": ["automated", "ui"], "from": "registry" })
    );

    // On the command line it's the whole list; "" clears it, and a change
    // to something else leaves it.
    let change = |args: &[&str]| {
        let out = eom(&web.dir, &[&["repo", "update", "web"], args].concat());
        assert!(out.status.success(), "{}", text(&out));
    };
    change(&["--pr-labels", "needs review, automated"]);
    change(&["--reviewers", "none"]);
    assert_eq!(shown()["value"], json!(["needs review", "automated"]));
    change(&["--pr-labels", ""]);
    assert_eq!(shown()["value"], json!([]));
}

#[test]
fn a_repository_without_eom_keeps_its_setup_secrets_in_the_registry() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Private", "description": "Private packages", "key_prefix": "PRV", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |names: Value| {
        json!({
            "project": "Private", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "setup needs the npm token", "setup_cmd": "npm ci", "setup_secrets": names
        })
    };
    let e = refused(&mut c, "repo_add", add(json!(["npm-made-up-value"])));
    assert!(e.contains("eom secret set"), "{e}");
    assert!(!e.contains("npm-made-up-value"), "{e}");
    ok(&mut c, "repo_add", add(json!(["NPM_TOKEN"])));
    ok(&mut c, "project_use", json!({ "project": "Private" }));
    let mut shown = || ok(&mut c, "project_read", json!({}))["repos"][0]["setup_secrets"].clone();
    assert_eq!(
        shown(),
        json!({ "value": ["NPM_TOKEN"], "from": "registry" })
    );
    // It's among the settings its items run on.
    let eom::project::Found::Project(p) = eom::project::Project::find(&web.dir) else {
        panic!("not a project");
    };
    assert_eq!(p.config.setup_secrets, ["NPM_TOKEN"]);

    let change = |args: &[&str]| {
        let out = eom(&web.dir, &[&["repo", "update", "web"], args].concat());
        assert!(out.status.success(), "{}", text(&out));
    };
    change(&["--setup-secrets", "NPM_TOKEN, PIP_INDEX_URL"]);
    change(&["--reviewers", "none"]);
    assert_eq!(shown()["value"], json!(["NPM_TOKEN", "PIP_INDEX_URL"]));
    change(&["--setup-secrets", ""]);
    assert_eq!(shown()["value"], json!([]));
}

#[test]
fn a_repository_without_eom_keeps_its_pr_assignees_in_the_registry() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Assign", "description": "Assignees", "key_prefix": "ASG", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |extra: Value| {
        let mut v = json!({
            "project": "Assign", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "add the web client"
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    let e = refused(
        &mut c,
        "repo_add",
        add(json!({ "pr_assignees": ["acme/web-team"] })),
    );
    assert!(e.contains("pr_assignees"), "{e}");
    ok(&mut c, "repo_add", add(json!({})));
    ok(&mut c, "project_use", json!({ "project": "Assign" }));
    let shown = |c: &mut Client| {
        ok(c, "project_read", json!({}))["repos"][0]["pr_assignees"]["value"].clone()
    };
    assert_eq!(shown(&mut c), json!(["@me"]), "the person when not set");
    for (given, kept) in [
        (json!(["@me", "@jane.doe"]), json!(["@me", "jane.doe"])),
        (json!([]), json!([])),
    ] {
        ok(
            &mut c,
            "repo_update",
            json!({ "repo": "web", "quote": "assign them so", "pr_assignees": given }),
        );
        assert_eq!(shown(&mut c), kept);
    }

    // On the command line `none` is nobody and "" clears it; a change to
    // something else leaves it.
    let mut change = |args: &[&str], want: Value| {
        let out = eom(&web.dir, &[&["repo", "update", "web"], args].concat());
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(shown(&mut c), want, "{args:?}");
    };
    change(&["--pr-assignees", "sam, @me"], json!(["sam", "@me"]));
    change(&["--reviewers", "none"], json!(["sam", "@me"]));
    change(&["--pr-assignees", "none"], json!([]));
    change(&["--pr-assignees", ""], json!(["@me"]));
}

#[test]
fn a_repository_without_eom_keeps_whose_comments_count_in_the_registry() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Bots", "description": "Review bots", "key_prefix": "BOT", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |names: Value| {
        json!({
            "project": "Bots", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "act on the review bot", "act_on_comments_from": names
        })
    };
    let e = refused(&mut c, "repo_add", add(json!(["acme/web-team"])));
    assert!(e.contains("act_on_comments_from"), "{e}");
    ok(
        &mut c,
        "repo_add",
        add(json!(["@review-app[bot]", "jane.doe"])),
    );
    ok(&mut c, "project_use", json!({ "project": "Bots" }));
    let mut shown = || ok(&mut c, "project_read", json!({}))["repos"][0].clone();
    let v = shown();
    assert_eq!(
        v["act_on_comments_from"],
        json!({ "value": ["review-app[bot]", "jane.doe"], "from": "registry" })
    );
    assert_eq!(v["reviewers"], json!(null), "another list: {v}");

    // On the command line it's the whole list; "" clears it, and a change
    // to something else leaves it.
    let change = |args: &[&str]| {
        let out = eom(&web.dir, &[&["repo", "update", "web"], args].concat());
        assert!(out.status.success(), "{}", text(&out));
    };
    change(&["--act-on-comments-from", "sam, review-app[bot]"]);
    change(&["--reviewers", "none"]);
    assert_eq!(
        shown()["act_on_comments_from"]["value"],
        json!(["sam", "review-app[bot]"])
    );
    change(&["--act-on-comments-from", ""]);
    assert_eq!(shown()["act_on_comments_from"]["value"], json!([]));
    let out = eom(
        &web.dir,
        &[
            "repo",
            "update",
            "web",
            "--act-on-comments-from",
            "review-app [bot]",
        ],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("name[bot]"), "{}", text(&out));
}

#[test]
fn a_setting_the_repositorys_file_keeps_is_refused() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let st = ok(&mut c, "project_status", json!({}));
    let name = st["project"]["repo"].as_str().unwrap().to_string();
    let e = refused(
        &mut c,
        "repo_update",
        json!({ "repo": name, "quote": "use make test", "test_cmd": "make test" }),
    );
    assert!(e.contains("project.yaml") && e.contains("test_cmd"), "{e}");
    let v = ok(
        &mut c,
        "repo_update",
        json!({ "repo": name, "quote": "describe it", "description": "The app" }),
    );
    assert_eq!(v["description"], "The app");
    let read = ok(&mut c, "project_read", json!({}));
    assert_eq!(read["repos"][0]["base_branch"]["from"], "file");
    let g = ok(&mut c, "guide", json!({}));
    assert_eq!(g["topics"].as_array().unwrap().len(), 9);
    let g = ok(&mut c, "guide", json!({ "topic": "drive" }));
    assert!(g["text"].as_str().unwrap().contains("no_project"));
    let g = ok(&mut c, "guide", json!({ "topic": "projects" }));
    assert!(
        g["text"]
            .as_str()
            .unwrap()
            .contains("Picking the repository")
    );
}

#[test]
fn the_same_changes_from_a_terminal() {
    let api = Repo::plain("api", &[]);
    let web = Repo::plain("web", &[]);
    let here = api.dir.parent().unwrap();
    let out = eom(
        here,
        &[
            "project",
            "create",
            "Terminal shop",
            "--description",
            "Made at a terminal",
            "--key-prefix",
            "TS",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = p["id"].as_str().unwrap().to_string();
    for (repo, name) in [(&api, "api"), (&web, "web")] {
        let out = eom(
            here,
            &[
                "repo",
                "add",
                repo.dir.to_str().unwrap(),
                "--project",
                "Terminal shop",
                "--name",
                name,
                "--description",
                "a repository",
            ],
        );
        assert!(out.status.success(), "{}", text(&out));
    }
    // From inside a repository the project needs no name.
    let out = eom(
        &api.dir,
        &["repo", "update", "web", "--test-cmd", "make test"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = eom(&api.dir, &["project", "update", "--description", "Changed"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = eom(&api.dir, &["repo", "remove", "web"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = eom(&api.dir, &["project", "show", "--json"]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["description"], "Changed");
    assert_eq!(v["repos"].as_array().unwrap().len(), 1);
    let log = changes(&id);
    assert_eq!(log.len(), 6, "{log:?}");
    assert!(log.iter().all(|(_, q, ch)| ch == "cli" && q.is_none()));
    // A folder inside a repository can't be a home folder.
    let out = eom(
        here,
        &[
            "project",
            "update",
            "Terminal shop",
            "--home-folder",
            api.dir.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("inside the git repository"),
        "{}",
        text(&out)
    );
}

#[test]
fn secret_patterns_are_kept_on_this_computer_with_or_without_eom() {
    let parent = tempfile::tempdir().unwrap();
    let host = Host::start();
    let mut c = host.client(parent.path());
    ok(
        &mut c,
        "project_create",
        json!({ "name": "Scans", "description": "Scans", "key_prefix": "SCN", "quote": "yes" }),
    );
    let web = Repo::plain("web", &[("README.md", "web\n")]);
    let add = |pattern: &str| {
        json!({
            "project": "Scans", "path": web.dir.to_str().unwrap(), "description": "The web client",
            "quote": "watch for our tokens", "secret_patterns": { "acme-token": pattern }
        })
    };
    let e = refused(&mut c, "repo_add", add("acme_["));
    assert!(e.contains("isn't a regular expression"), "{e}");
    ok(&mut c, "repo_add", add("acme_[a-z0-9]{16}"));
    ok(&mut c, "project_use", json!({ "project": "Scans" }));
    let mut shown = || ok(&mut c, "project_read", json!({}))["repos"][0]["secret_patterns"].clone();
    assert_eq!(
        shown(),
        json!({ "file": null, "this_computer": { "acme-token": "acme_[a-z0-9]{16}" } })
    );

    // One changes without the others; NAME= takes it out.
    let change = |args: &[&str]| eom(&web.dir, &[&["repo", "update", "web"], args].concat());
    let good = |args: &[&str]| {
        let out = change(args);
        assert!(out.status.success(), "{}", text(&out));
    };
    good(&["--secret-pattern", "host=[a-z]+[.]corp[.]example"]);
    good(&["--reviewers", "none"]);
    assert_eq!(shown()["this_computer"].as_object().unwrap().len(), 2);
    let out = change(&["--secret-pattern", "wide=.+"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("ordinary text"), "{}", text(&out));
    good(&["--secret-pattern", "acme-token="]);
    let host_only = json!({ "host": "[a-z]+[.]corp[.]example" });
    assert_eq!(shown()["this_computer"], host_only);

    // With a settings file, that file's patterns and these stand side by
    // side, and these can still be changed here.
    std::fs::create_dir_all(web.dir.join("eom")).unwrap();
    std::fs::write(
        web.dir.join("eom/repo.yaml"),
        "base_branch: main\nsecret_patterns:\n  other: 'other_[0-9]{8}'\n",
    )
    .unwrap();
    assert_eq!(
        shown(),
        json!({ "file": { "other": "other_[0-9]{8}" }, "this_computer": host_only })
    );
    good(&["--secret-pattern", "host="]);
    assert_eq!(shown()["this_computer"], json!({}));
}
