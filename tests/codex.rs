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
            ".agents/skills/eom-agents/SKILL.md",
            "skills/eom-agents/SKILL.md",
        ),
        (
            ".agents/skills/eom-agents/agents/openai.yaml",
            "skills/eom-agents/agents/openai.yaml",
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
    // An entry written before EO Mini asked Codex to pass the agent on.
    assert!(
        t.contains(".codex/config.toml's `eom` entry doesn't ask Codex to pass on SSH_AUTH_SOCK"),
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
    assert!(config.contains("env_vars = [\"SSH_AUTH_SOCK\""), "{config}");
    let t = doctor(home.path());
    assert!(!t.contains("doesn't ask Codex to pass on"), "{t}");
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

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every file under `dir`, relative to it, with forward slashes.
fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                let rel = p.strip_prefix(dir).unwrap().to_string_lossy();
                found.push(rel.replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_codex_plugin_carries_the_server_and_the_same_skills() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plugin = root.join("codex/plugin");

    // The older `.codex-plugin/plugin.json` format, whose MCP server starts
    // in the session's folder, where `eom mcp` finds its project.
    let manifest = read_json(&plugin.join(".codex-plugin/plugin.json"));
    assert_eq!(manifest["name"], eom::codex::PLUGIN);
    // The release workflow checks the tag against it.
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest["skills"], "./skills/");
    assert_eq!(manifest["mcpServers"], "./.mcp.json");

    let mcp = read_json(&plugin.join(".mcp.json"));
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1, "{mcp}");
    let eom = &mcp["mcpServers"][eom::codex::SERVER];
    assert_eq!(eom["command"], "eom", "a bare eom from PATH: {mcp}");
    assert_eq!(eom["args"], json!(["mcp"]));
    assert!(
        eom.get("cwd").is_none(),
        "eom mcp finds its project from the folder it starts in: {mcp}"
    );
    // Codex passes a server only a few variables of its own; the agent's
    // socket and the rest git needs to push and sign are asked for by name.
    let listed: Vec<&str> = eom["env_vars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let forwarded: Vec<&str> = eom::codex::forwarded_names().collect();
    assert_eq!(
        listed, forwarded,
        "codex/plugin/.mcp.json and codex::FORWARDED_ENV"
    );
    assert!(listed.contains(&"SSH_AUTH_SOCK"));
    assert!(
        eom::codex::missing_forwards(&eom::codex::plugin_env_vars(&plugin).unwrap()).is_empty()
    );

    // Codex reads .agents/plugins/marketplace.json ahead of Claude Code's.
    let market = read_json(&root.join(".agents/plugins/marketplace.json"));
    assert_eq!(market["name"], eom::codex::MARKETPLACE);
    let entry = &market["plugins"][0];
    assert_eq!(entry["name"], eom::codex::PLUGIN);
    assert_eq!(entry["source"]["source"], "local");
    assert_eq!(entry["source"]["path"], "./codex/plugin");

    // The plugin's skills are codex/skills, file for file, and what
    // `eom install --agent codex` writes to .agents/skills/.
    let skills = files_under(&plugin.join("skills"));
    assert_eq!(skills, files_under(&root.join("codex/skills")));
    let shipped: Vec<String> = {
        let mut v: Vec<String> = eom::codex::skill_files()
            .map(|(rel, _)| rel.to_string())
            .collect();
        v.sort();
        v
    };
    assert_eq!(skills, shipped, "every skill file is shipped");
    for (rel, body) in eom::codex::skill_files() {
        assert_eq!(
            fs::read_to_string(plugin.join("skills").join(rel)).unwrap(),
            body,
            "codex/plugin/skills/{rel} differs from codex/skills/{rel}"
        );
    }
    assert!(eom::codex::plugin_skills_match(&plugin));
    // Codex loads agents only from its own folders, never from a plugin.
    assert!(!plugin.join("agents").exists());
}

/// Marks the Codex plugin installed in a Codex home, with a cached copy of
/// the repository's plugin folder, as `codex plugin add` leaves it.
fn install_plugin(home: &Path, enabled: bool) {
    let config = home.join("config.toml");
    let old = fs::read_to_string(&config).unwrap_or_default();
    fs::write(
        &config,
        format!(
            "{old}\n[plugins.\"{}@{}\"]\nenabled = {enabled}\n",
            eom::codex::PLUGIN,
            eom::codex::MARKETPLACE
        ),
    )
    .unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("codex/plugin");
    let copy = home
        .join("plugins/cache")
        .join(eom::codex::MARKETPLACE)
        .join(eom::codex::PLUGIN)
        .join(env!("CARGO_PKG_VERSION"));
    for rel in files_under(&src) {
        let to = copy.join(&rel);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(src.join(&rel), to).unwrap();
    }
}

#[test]
fn the_user_install_writes_only_the_agents_and_doctor_accepts_the_plugin() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(eom_bin())
            .args(args)
            .current_dir(&repo.dir)
            .env("CODEX_HOME", home.path())
            .output()
            .unwrap()
    };
    let doctor = || text(&run(&["doctor"]));

    let out = run(&["install", "--agent", "codex", "--user", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice::<Value>(&out.stdout).unwrap()["codex"].clone();
    let files = r["files"].as_array().unwrap();
    assert_eq!(files.len(), 3, "{r}");
    assert!(files.iter().all(|f| f["status"] == "written"), "{r}");
    for (name, body) in eom::codex::agent_files() {
        assert_eq!(
            fs::read_to_string(home.path().join("agents").join(name)).unwrap(),
            body
        );
    }
    // Nothing in the repository.
    assert!(!repo.dir.join(".codex").exists());
    assert!(!repo.dir.join(".agents").exists());
    assert!(r["plugin"].is_null(), "{r}");
    assert!(
        r["notes"]
            .to_string()
            .contains("codex plugin add eom@eo-mini"),
        "{r}"
    );

    // Again: nothing changes, and the text output names the agents folder.
    let out = run(&["install", "--agent", "codex", "--user"]);
    let t = text(&out);
    assert!(t.contains("Codex agents, for every repository"), "{t}");
    assert!(t.contains("eom_planner.toml (unchanged)"), "{t}");

    // Without the plugin, agents alone don't set Codex up.
    let t = doctor();
    assert!(!t.contains("Codex's EO Mini plugin"), "{t}");

    // With the plugin: no repository setup needed, and no trust check.
    install_plugin(home.path(), true);
    let t = doctor();
    assert!(
        t.contains("Codex's EO Mini plugin (eom@eo-mini) is installed"),
        "{t}"
    );
    assert!(t.contains("Codex's EO Mini agents in"), "{t}");
    assert!(t.contains("match this eom"), "{t}");
    // Codex's trust check only (Windows doctor also says "trust a verify").
    assert!(!t.contains("Codex trusts"), "{t}");
    assert!(!t.contains("Codex doesn't trust"), "{t}");
    assert!(!t.contains("has no `eom` MCP server"), "{t}");
    assert!(!t.contains("plugin's skills aren't"), "{t}");
    assert!(
        !t.contains("doesn't ask Codex to pass SSH_AUTH_SOCK"),
        "{t}"
    );
    assert!(
        t.contains("No Codex scheduled tick has run in this repository yet"),
        "{t}"
    );
    let out = run(&["install", "--agent", "codex", "--user", "--json"]);
    let r: Value = serde_json::from_slice::<Value>(&out.stdout).unwrap()["codex"].clone();
    assert_eq!(r["plugin"]["enabled"], true, "{r}");

    // An old agent file, or an old copy of the plugin, is pointed out.
    fs::write(
        home.path().join("agents/eom_reviewer.toml"),
        "name = \"x\"\n",
    )
    .unwrap();
    let skill = home
        .path()
        .join("plugins/cache/eo-mini/eom")
        .join(env!("CARGO_PKG_VERSION"))
        .join("skills/eom-drive/SKILL.md");
    fs::write(&skill, "old").unwrap();
    // A copy from before the plugin passed the SSH agent on.
    fs::write(
        home.path()
            .join("plugins/cache/eo-mini/eom")
            .join(env!("CARGO_PKG_VERSION"))
            .join(".mcp.json"),
        r#"{"mcpServers": {"eom": {"command": "eom", "args": ["mcp"]}}}"#,
    )
    .unwrap();
    let t = doctor();
    assert!(
        t.contains("The Codex plugin doesn't ask Codex to pass SSH_AUTH_SOCK"),
        "{t}"
    );
    assert!(
        t.contains("not what this eom ships: eom_reviewer.toml"),
        "{t}"
    );
    assert!(t.contains("eom install --agent codex --user"), "{t}");
    assert!(
        t.contains("plugin's skills aren't the ones this eom ships"),
        "{t}"
    );

    // Set up per repository as well: doctor says to keep one.
    install(&repo.dir);
    let t = doctor();
    assert!(t.contains("both from its plugin"), "{t}");

    // The worktree folder works from the user install too, on the person's yes.
    let out = run(&[
        "install",
        "--agent",
        "codex",
        "--user",
        "--allow-worktree-folder",
        "--json",
    ]);
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice::<Value>(&out.stdout).unwrap()["codex"].clone();
    assert_eq!(r["worktree_folder"]["added"], true, "{r}");
    let user = fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(user.contains("[plugins.\"eom@eo-mini\"]"), "{user}");
    assert!(user.contains("writable_roots"), "{user}");
}

#[test]
fn a_switched_off_plugin_is_said_so() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), false);
    let out = Command::new(eom_bin())
        .arg("doctor")
        .current_dir(&repo.dir)
        .env("CODEX_HOME", home.path())
        .output()
        .unwrap();
    let t = text(&out);
    assert!(t.contains("plugin (eom@eo-mini) is switched off"), "{t}");
    assert!(!t.contains("has no `eom` MCP server"), "{t}");
}

#[test]
fn with_the_plugin_the_worktree_folder_notes_name_the_user_install() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    install_plugin(home.path(), true);
    let run = |args: &[&str]| {
        Command::new(eom_bin())
            .args(args)
            .current_dir(&repo.dir)
            .env("CODEX_HOME", home.path())
            .output()
            .unwrap()
    };
    let want = "eom install --agent codex --user --allow-worktree-folder";

    let out = run(&["install", "--agent", "codex", "--user", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let r: Value = serde_json::from_slice::<Value>(&out.stdout).unwrap()["codex"].clone();
    assert!(r["worktree_folder"]["allowed_in"].is_null(), "{r}");
    assert!(r["notes"].to_string().contains(want), "{r}");
    // Nothing in the repository.
    assert!(!repo.dir.join(".codex").exists());

    let t = text(&run(&["doctor"]));
    assert!(
        t.contains("Codex's sandbox can't write in the worktree folder"),
        "{t}"
    );
    assert!(t.contains(want), "{t}");
    assert!(
        !t.contains("eom install --agent codex --allow-worktree-folder"),
        "{t}"
    );
}
