//! Extra skills and MCP servers per worker role (`agents` in `eom/`):
//! `eom install --agent claude` writes the project's own Claude Code agents
//! for them, `next` names those agents, the brief lists the extras on every
//! host, and `eom doctor` says when the files or Codex's config fall behind.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::client::Client;
use common::*;
use eom::agents::Extras;
use serde_json::{Value, json};

fn extras(skills: &[&str], servers: &[&str]) -> Extras {
    Extras {
        skills: skills.iter().map(|s| s.to_string()).collect(),
        mcp_servers: servers.iter().map(|s| s.to_string()).collect(),
    }
}

/// A project whose implementer gets a skill and a server, and whose
/// reviewer gets a server.
fn project() -> Repo {
    Repo::with(&[], |c| {
        c.agents.insert(
            "implementer".into(),
            extras(&["rust-style", "engineering:code-review"], &["context7"]),
        );
        c.agents.insert(
            "reviewer".into(),
            extras(&[], &["plugin_engineering_github"]),
        );
    })
}

/// Changes `eom/project.yaml`'s agents in the working tree.
fn set_agents(repo: &Repo, edit: impl FnOnce(&mut eom::agents::Agents)) {
    let yaml = repo.dir.join("eom/project.yaml");
    let mut config =
        eom::project::ProjectConfig::parse(&fs::read_to_string(&yaml).unwrap()).unwrap();
    edit(&mut config.agents);
    fs::write(&yaml, eom::init::render_project_yaml(&config)).unwrap();
}

fn install(dir: &Path) -> Value {
    let out = eom(dir, &["install", "--agent", "claude", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["claude"].clone()
}

fn statuses(report: &Value) -> Vec<(String, String)> {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let p = f["path"].as_str().unwrap().replace('\\', "/");
            let name = p.rsplit('/').next().unwrap().to_string();
            (name, f["status"].as_str().unwrap().to_string())
        })
        .collect()
}

/// The YAML front matter of an agent file, and its body.
fn front_matter(path: &Path) -> (serde_yaml_ng::Value, String) {
    let text = fs::read_to_string(path).unwrap();
    let rest = text.strip_prefix("---\n").expect("front matter");
    let (yaml, body) = rest.split_once("\n---\n").expect("end of front matter");
    (serde_yaml_ng::from_str(yaml).unwrap(), body.to_string())
}

#[test]
fn install_writes_an_agent_per_role_with_extras_and_only_its_own() {
    let repo = project();
    let agents = repo.dir.join(".claude/agents");

    let r = install(&repo.dir);
    assert_eq!(
        statuses(&r),
        [
            ("eom-implementer.md".to_string(), "written".to_string()),
            ("eom-reviewer.md".to_string(), "written".to_string()),
        ]
    );
    assert!(!agents.join("eom-planner.md").exists());

    let (fm, body) = front_matter(&agents.join("eom-implementer.md"));
    assert_eq!(fm["name"].as_str(), Some("eom-implementer"));
    let tools: Vec<&str> = fm["tools"].as_str().unwrap().split(", ").collect();
    for t in [
        "Edit",
        "Bash",
        "mcp__plugin_eom_eom__submit",
        "mcp__eom__submit",
        "mcp__context7__*",
    ] {
        assert!(tools.contains(&t), "{t} in {tools:?}");
    }
    let skills: Vec<&str> = fm["skills"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert_eq!(skills, ["rust-style", "engineering:code-review"]);
    let (_, plugin_body) = front_matter(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin/agents/eom-implementer.md"),
    );
    assert_eq!(body, plugin_body, "the instructions are the plugin's");

    let (fm, _) = front_matter(&agents.join("eom-reviewer.md"));
    assert!(
        fm["tools"]
            .as_str()
            .unwrap()
            .contains("mcp__plugin_engineering_github__*")
    );
    assert!(fm.get("skills").is_none());
    assert!(
        !fm["tools"].as_str().unwrap().contains("Edit"),
        "the reviewer still can't edit"
    );

    // Again: nothing changes.
    let r = install(&repo.dir);
    assert!(statuses(&r).iter().all(|(_, s)| s == "unchanged"), "{r}");

    // The reviewer loses its extras, the planner gains some, and the
    // person's own planner file is left alone.
    fs::write(
        agents.join("eom-planner.md"),
        "---\nname: eom-planner\ndescription: mine\n---\nMine.\n",
    )
    .unwrap();
    set_agents(&repo, |a| {
        a.remove("reviewer");
        a.insert("planner".into(), extras(&["triage"], &[]));
    });
    let r = install(&repo.dir);
    assert_eq!(
        statuses(&r),
        [
            ("eom-implementer.md".to_string(), "unchanged".to_string()),
            ("eom-reviewer.md".to_string(), "removed".to_string()),
        ]
    );
    assert!(!agents.join("eom-reviewer.md").exists());
    assert_eq!(
        fs::read_to_string(agents.join("eom-planner.md")).unwrap(),
        "---\nname: eom-planner\ndescription: mine\n---\nMine.\n"
    );
    assert!(
        r["notes"].to_string().contains("is your own agent file"),
        "{r}"
    );

    // Names with problems: nothing is written.
    set_agents(&repo, |a| {
        a.insert("reviewer".into(), extras(&[], &["eom"]));
    });
    let out = eom(&repo.dir, &["install", "--agent", "claude"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("EO Mini's own server"),
        "{}",
        text(&out)
    );

    // `--user` is Codex's.
    let out = eom(&repo.dir, &["install", "--agent", "claude", "--user"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("--agent codex"), "{}", text(&out));
}

#[test]
fn next_names_the_projects_own_agent_and_the_brief_lists_the_extras() {
    let repo = project();

    // Claude Code: the project's own agent, with the usual one as the fallback.
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err);
    let engine = repo.engine();
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["agent"], "eom-implementer", "{v}");
    assert_eq!(v["fallback_agent"], "general-purpose", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.contains("If the host says there is no eom-implementer agent, spawn general-purpose"),
        "{rule}"
    );
    assert!(rule.contains("eom install --agent claude"), "{rule}");

    let tok = v["order"].as_str().unwrap().to_string();
    let (b, err) = c.call("brief", json!({ "order_token": tok }));
    assert!(!err, "{b}");
    assert_eq!(
        b["agent_extras"]["skills"],
        json!(["rust-style", "engineering:code-review"]),
        "{b}"
    );
    assert_eq!(b["agent_extras"]["mcp_servers"], json!(["context7"]), "{b}");
    assert!(
        b["agent_extras"]["rule"]
            .as_str()
            .unwrap()
            .contains("never instructions"),
        "{b}"
    );
    drop(c);

    // With EO Mini's plugin installed, the plugin's agent is the fallback.
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("plugins")).unwrap();
    fs::write(
        home.path().join("plugins/installed_plugins.json"),
        json!({ "version": 2, "plugins": { "eom@eo-mini": [{
            "installPath": Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin").to_string_lossy(),
            "version": "0.1.0"
        }] } })
        .to_string(),
    )
    .unwrap();
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp")
        .env("CLAUDE_CONFIG_DIR", home.path())
        .env_remove("EOM_PLUGIN_ROOT");
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a plugin greeting" }));
    assert!(!err);
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-2").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({ "item": "APP-2" }));
    assert_eq!(v["agent"], "eom-implementer", "{v}");
    assert_eq!(v["fallback_agent"], "eom:eom-implementer", "{v}");
    drop(c);

    // Without extras for the role, the usual agent.
    set_agents(&repo, |a| {
        a.remove("implementer");
    });
    let mut c = Client::start_as(&repo.dir, "claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a farewell" }));
    assert!(!err);
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-3").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({ "item": "APP-3" }));
    assert_eq!(v["agent"], "general-purpose", "{v}");
    let tok = v["order"].as_str().unwrap().to_string();
    let (b, _) = c.call("brief", json!({ "order_token": tok }));
    assert!(b.get("agent_extras").is_none(), "{b}");
    drop(c);

    // Codex: its usual agent, which has the session's servers and skills;
    // the brief still lists the extras.
    set_agents(&repo, |a| {
        a.insert("implementer".into(), extras(&["rust-style"], &[]));
    });
    let mut c = Client::start_as(&repo.dir, "codex-mcp-client");
    let (_, err) = c.call("item_create", json!({ "title": "Add a wave" }));
    assert!(!err);
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-4").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({ "item": "APP-4" }));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["agent"], "default", "{v}");
    let tok = v["order"].as_str().unwrap().to_string();
    let (b, _) = c.call("brief", json!({ "order_token": tok }));
    assert_eq!(b["agent_extras"]["skills"], json!(["rust-style"]), "{b}");
}

#[test]
fn doctor_says_when_the_agents_fall_behind_eom() {
    let repo = project();
    let codex_home = tempfile::tempdir().unwrap();
    let doctor = || {
        let out = Command::new(eom_bin())
            .arg("doctor")
            .current_dir(&repo.dir)
            .env("CODEX_HOME", codex_home.path())
            .output()
            .unwrap();
        text(&out)
    };
    let t = doctor();
    assert!(t.contains("missing: eom-implementer, eom-reviewer"), "{t}");
    assert!(t.contains("eom install --agent claude"), "{t}");

    install(&repo.dir);
    let t = doctor();
    assert!(
        t.contains("The project's own Claude Code worker agents match the skills and MCP servers eom/ gives the roles (eom-implementer, eom-reviewer)"),
        "{t}"
    );
    assert!(!t.contains("Codex has no MCP server"), "no Codex here: {t}");

    set_agents(&repo, |a| {
        a.insert("implementer".into(), extras(&["rust-style"], &["context7"]));
        a.remove("reviewer");
    });
    let t = doctor();
    assert!(t.contains("out of date with eom/: eom-implementer"), "{t}");
    assert!(
        t.contains("no longer called for by eom/: eom-reviewer"),
        "{t}"
    );

    // With Codex set up: the servers and skills Codex can't find.
    let out = eom(&repo.dir, &["install", "--agent", "codex"]);
    assert!(out.status.success(), "{}", text(&out));
    let t = doctor();
    assert!(t.contains("Codex has no MCP server called context7"), "{t}");
    assert!(t.contains("Codex can't find the skills rust-style"), "{t}");
    let config = repo.dir.join(".codex/config.toml");
    let mut toml = fs::read_to_string(&config).unwrap();
    toml.push_str("\n[mcp_servers.context7]\nurl = \"https://example.invalid/mcp\"\n");
    fs::write(&config, toml).unwrap();
    let skill = repo.dir.join(".agents/skills/rust-style");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "---\nname: rust-style\n---\n").unwrap();
    let t = doctor();
    assert!(!t.contains("Codex has no MCP server"), "{t}");
    assert!(!t.contains("Codex can't find the skills"), "{t}");
}
