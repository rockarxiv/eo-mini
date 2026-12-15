//! Driving EO Mini from Codex (slice 3.2, plan §6, §9, §13): what
//! `eom install --agent codex` writes, what `eom doctor` says of it, the
//! agent names `next` gives a Codex driver, and the tool annotations Codex
//! reads to decide whether to ask before a call.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::client::Client;
use common::*;
use serde_json::{Value, json};

fn install(dir: &Path) -> Value {
    let out = eom(dir, &["install", "--agent", "codex", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["codex"].clone()
}

fn statuses(r: &Value) -> Vec<String> {
    let mut v: Vec<String> = r["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["status"].as_str().unwrap().to_string())
        .collect();
    v.push(r["config"]["status"].as_str().unwrap().to_string());
    v
}

#[test]
fn install_writes_the_codex_files_and_keeps_the_rest_of_the_config() {
    let repo = Repo::new(&[]);
    fs::create_dir_all(repo.dir.join(".codex")).unwrap();
    fs::write(
        repo.dir.join(".codex/config.toml"),
        "# the team's settings\nmodel = \"gpt-5\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\n",
    )
    .unwrap();

    let r = install(&repo.dir);
    assert!(statuses(&r).iter().take(7).all(|s| s == "written"), "{r}");
    assert_eq!(r["config"]["status"], "updated", "{r}");
    let config = fs::read_to_string(repo.dir.join(".codex/config.toml")).unwrap();
    assert!(
        config.starts_with("# the team's settings\nmodel = \"gpt-5\""),
        "{config}"
    );
    assert!(config.contains("[mcp_servers.docs]"), "{config}");
    assert!(config.contains("[mcp_servers.eom]\ncommand = \"eom\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"auto\""), "{config}");

    // Each shipped file is the one in the repository's codex/ folder.
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("codex");
    for (dest, shipped) in [
        (
            ".codex/agents/eom_implementer.toml",
            "agents/eom_implementer.toml",
        ),
        (
            ".codex/agents/eom_reviewer.toml",
            "agents/eom_reviewer.toml",
        ),
        (".codex/agents/eom_planner.toml", "agents/eom_planner.toml"),
        (
            ".agents/skills/eom-drive/SKILL.md",
            "skills/eom-drive/SKILL.md",
        ),
        (
            ".agents/skills/eom-drive/agents/openai.yaml",
            "skills/eom-drive/agents/openai.yaml",
        ),
        (
            ".agents/skills/eom-setup/SKILL.md",
            "skills/eom-setup/SKILL.md",
        ),
        (
            ".agents/skills/eom-setup/agents/openai.yaml",
            "skills/eom-setup/agents/openai.yaml",
        ),
        (
            ".agents/skills/eom-pipelines/SKILL.md",
            "skills/eom-pipelines/SKILL.md",
        ),
        (
            ".agents/skills/eom-pipelines/agents/openai.yaml",
            "skills/eom-pipelines/agents/openai.yaml",
        ),
        (
            ".agents/skills/eom-projects/SKILL.md",
            "skills/eom-projects/SKILL.md",
        ),
        (
            ".agents/skills/eom-projects/agents/openai.yaml",
            "skills/eom-projects/agents/openai.yaml",
        ),
        (
            ".agents/skills/eom-scripts/SKILL.md",
            "skills/eom-scripts/SKILL.md",
        ),
        (
            ".agents/skills/eom-scripts/agents/openai.yaml",
            "skills/eom-scripts/agents/openai.yaml",
        ),
        (
            ".agents/skills/eom-update/SKILL.md",
            "skills/eom-update/SKILL.md",
        ),
        (
            ".agents/skills/eom-update/agents/openai.yaml",
            "skills/eom-update/agents/openai.yaml",
        ),
    ] {
        assert_eq!(
            fs::read_to_string(repo.dir.join(dest)).unwrap(),
            fs::read_to_string(src.join(shipped)).unwrap(),
            "{dest}"
        );
    }
    assert!(r["trusted"] == false, "{r}");
    let notes = r["notes"].to_string();
    assert!(notes.contains("trust"), "{notes}");

    // Again: nothing changes.
    let r = install(&repo.dir);
    assert!(statuses(&r).iter().all(|s| s == "unchanged"), "{r}");

    // An edited agent file is put back, and the text output says so.
    fs::write(
        repo.dir.join(".codex/agents/eom_reviewer.toml"),
        "name = \"x\"\n",
    )
    .unwrap();
    let out = eom(&repo.dir, &["install", "--agent", "codex"]);
    let t = text(&out);
    assert!(t.contains("eom_reviewer.toml (updated)"), "{t}");
    assert!(t.contains("$eom-drive"), "{t}");
}

#[test]
fn doctor_checks_the_codex_setup() {
    let repo = Repo::new(&[]);
    let doctor = |codex_home: &Path| {
        let out = Command::new(eom_bin())
            .arg("doctor")
            .current_dir(&repo.dir)
            .env("CODEX_HOME", codex_home)
            .output()
            .unwrap();
        text(&out)
    };
    let home = tempfile::tempdir().unwrap();
    let t = doctor(home.path());
    assert!(!t.contains("Codex's EO Mini"), "{t}");

    install(&repo.dir);
    let t = doctor(home.path());
    assert!(t.contains("with its tools approved (auto)"), "{t}");
    assert!(
        t.contains("Codex's EO Mini agents and skills match this eom"),
        "{t}"
    );
    assert!(t.contains("Codex doesn't trust"), "{t}");

    let top = eom::paths::canonical(&repo.dir).unwrap();
    fs::write(
        home.path().join("config.toml"),
        // A literal (single-quoted) key, so a Windows path's backslashes stay.
        format!(
            "[projects.'{}']\ntrust_level = \"trusted\"\n",
            top.display()
        ),
    )
    .unwrap();
    fs::write(
        repo.dir.join(".codex/config.toml"),
        "[mcp_servers.eom]\ncommand = \"/opt/eom\"\nargs = [\"mcp\"]\ndefault_tools_approval_mode = \"prompt\"\n",
    )
    .unwrap();
    fs::remove_file(repo.dir.join(".agents/skills/eom-drive/SKILL.md")).unwrap();
    let t = doctor(home.path());
    assert!(t.contains("Codex trusts this repository"), "{t}");
    assert!(
        t.contains(
            "Codex asks before each EO Mini tool call (default_tools_approval_mode is prompt)"
        ),
        "{t}"
    );
    assert!(
        t.contains("missing: .agents/skills/eom-drive/SKILL.md"),
        "{t}"
    );

    // Install keeps the person's command and sets the approval back to auto.
    install(&repo.dir);
    let config = fs::read_to_string(repo.dir.join(".codex/config.toml")).unwrap();
    assert!(config.contains("command = \"/opt/eom\""), "{config}");
    assert!(
        config.contains("default_tools_approval_mode = \"auto\""),
        "{config}"
    );
    let t = doctor(home.path());
    assert!(
        t.contains("Codex starts `/opt/eom` as the eom MCP server"),
        "{t}"
    );

    // The worktree folder is outside the repository: writable only once
    // the person says yes to adding it to their own Codex config.
    assert!(
        t.contains("Codex's sandbox can't write in the worktree folder"),
        "{t}"
    );
    let out = Command::new(eom_bin())
        .args(["install", "--agent", "codex", "--json"])
        .current_dir(&repo.dir)
        .env("CODEX_HOME", home.path())
        .output()
        .unwrap();
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(r["codex"]["worktree_folder"]["allowed_in"].is_null(), "{r}");
    assert!(
        r["codex"]["notes"]
            .to_string()
            .contains("--allow-worktree-folder"),
        "{r}"
    );
    let before = fs::read_to_string(home.path().join("config.toml")).unwrap();
    let out = Command::new(eom_bin())
        .args([
            "install",
            "--agent",
            "codex",
            "--allow-worktree-folder",
            "--json",
        ])
        .current_dir(&repo.dir)
        .env("CODEX_HOME", home.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["codex"]["worktree_folder"]["added"], true, "{r}");
    let folder = r["codex"]["worktree_folder"]["folder"]
        .as_str()
        .unwrap()
        .to_string();
    let user = fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(
        user.starts_with(before.trim_end()),
        "the trust entry stays: {user}"
    );
    let doc: toml_edit::DocumentMut = user.parse().unwrap();
    assert_eq!(
        doc["sandbox_workspace_write"]["writable_roots"][0].as_str(),
        Some(folder.as_str())
    );
    let t = doctor(home.path());
    assert!(
        t.contains("Codex's sandbox may write in the worktree folder"),
        "{t}"
    );
}

/// Calls `next` until it gives an order to spawn, while EO Mini prepares the worktree.
fn spawn_order(c: &mut Client) -> Value {
    let mut v = Value::Null;
    eventually("an order to spawn", || {
        v = c.call("next", json!({})).0;
        v["kind"] == "spawn_subagent"
    });
    v
}

#[test]
fn a_codex_driver_spawns_eom_agents_once_they_are_installed() {
    for installed in [false, true] {
        let repo = Repo::new(&[]);
        if installed {
            install(&repo.dir);
        }
        let mut c = Client::start_as(&repo.dir, "codex-mcp-client");
        let (v, err) = c.call("item_create", json!({ "title": "Add a flag" }));
        assert!(!err, "{v}");
        let v = spawn_order(&mut c);
        let agent = if installed {
            "eom_implementer"
        } else {
            "default"
        };
        assert_eq!(v["agent"], agent, "{v}");
        let rule = v["rule"].as_str().unwrap();
        assert!(
            rule.starts_with(&format!("Spawn the {agent} agent")),
            "{rule}"
        );

        // While it works, the rule is Codex's, with no Claude Code words in it.
        let (v, _) = c.call("next", json!({}));
        assert_eq!(v["kind"], "worker_running", "{v}");
        let rule = v["rule"].as_str().unwrap();
        assert!(rule.contains("wait for it to finish"), "{rule}");
        assert!(!rule.contains("/clear"), "{rule}");
    }
}

#[test]
fn every_tool_says_whether_it_changes_anything() {
    let repo = Repo::new(&[]);
    let mut c = Client::start_as(&repo.dir, "codex-mcp-client");
    let tools = c.tools();
    assert!(tools.len() > 10, "{tools:?}");
    for t in &tools {
        let a = &t["annotations"];
        let read_only = a["readOnlyHint"] == true;
        assert!(
            read_only || a["destructiveHint"] == false,
            "{} must be read-only or say it isn't destructive, or Codex asks before every call: {a}",
            t["name"]
        );
    }
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for read in ["project_status", "item_detail", "brief"] {
        let t = tools.iter().find(|t| t["name"] == read).unwrap();
        assert_eq!(
            t["annotations"]["readOnlyHint"], true,
            "{read} in {names:?}"
        );
    }
}

#[test]
fn codex_agents_in_the_users_own_folder_are_used_too() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("agents")).unwrap();
    for (rel, body) in eom::codex::FILES {
        if let Some(name) = rel.strip_prefix(".codex/agents/") {
            fs::write(home.path().join("agents").join(name), body).unwrap();
        }
    }
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp").env("CODEX_HOME", home.path());
    let mut c = Client::spawn(cmd, &repo.dir, "codex-mcp-client");
    let (v, err) = c.call("item_create", json!({ "title": "Add a flag" }));
    assert!(!err, "{v}");
    let v = spawn_order(&mut c);
    assert_eq!(v["agent"], "eom_implementer", "{v}");
    assert_eq!(v["fallback_agent"], "default", "{v}");
}
