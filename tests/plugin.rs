//! The Claude Code plugin (slice 5): its files agree with the binary, the
//! shim finds and runs `eom` with the right contracts, the server names the
//! plugin's agents, and the permission rules are written only when asked.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::client::Client;
use common::*;
use eom::contract::CONTRACT;
use serde_json::{Value, json};

fn plugin_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The YAML front matter of a Markdown file, and its body.
fn front_matter(path: &Path) -> (serde_yaml_ng::Value, String) {
    let text = fs::read_to_string(path).unwrap();
    let rest = text.strip_prefix("---\n").expect("front matter");
    let (yaml, body) = rest.split_once("\n---\n").expect("end of front matter");
    (serde_yaml_ng::from_str(yaml).unwrap(), body.to_string())
}

/// A config folder whose recorded binary is this build's `eom`.
fn config_with_binary() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("binary-path"),
        eom_bin().to_string_lossy().as_bytes(),
    )
    .unwrap();
    dir
}

/// A command that runs the shell script `script`: itself on Unix, and on
/// Windows through Git for Windows' `sh`, as Claude Code's Git Bash would.
fn script(script: &Path) -> Command {
    if cfg!(windows) {
        let mut c = Command::new(eom::shell::sh().unwrap());
        c.arg(script);
        c
    } else {
        Command::new(script)
    }
}

/// Runs the shim at `shim` with `args`, in `dir`, with a bare environment.
fn shim(shim: &Path, dir: &Path, config: Option<&Path>, args: &[&str]) -> std::process::Output {
    shared();
    let home = tempfile::tempdir().unwrap();
    let mut cmd = script(shim);
    cmd.args(args).current_dir(dir).env("HOME", home.path());
    // Git for Windows' sh puts its own tools on the path it's given; there
    // only the build's own folders (which `cargo test` adds, with `eom.exe`)
    // come off, so the shim can't find this build on its path.
    if cfg!(unix) {
        cmd.env("PATH", "/usr/bin:/bin");
    } else {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let kept: Vec<_> = std::env::split_paths(&path)
            .filter(|d| !d.starts_with(&target))
            .collect();
        cmd.env("PATH", std::env::join_paths(kept).unwrap());
    }
    cmd.env_remove("XDG_CONFIG_HOME")
        .env_remove("EOM_PLUGIN_ROOT");
    match config {
        Some(c) => cmd.env("EOM_CONFIG_DIR", c),
        None => cmd.env("EOM_CONFIG_DIR", home.path().join("nothing")),
    };
    cmd.output().unwrap()
}

#[test]
fn the_plugin_files_agree_with_each_other_and_the_binary() {
    let root = plugin_dir();
    let manifest = read_json(&root.join(".claude-plugin/plugin.json"));
    assert_eq!(manifest["name"], eom::claude::PLUGIN);
    // `claude plugin update` goes by this version, and the release workflow
    // checks the tag against both.
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));

    let market =
        read_json(&Path::new(env!("CARGO_MANIFEST_DIR")).join(".claude-plugin/marketplace.json"));
    assert_eq!(market["name"], eom::claude::MARKETPLACE);
    assert_eq!(market["plugins"][0]["name"], eom::claude::PLUGIN);
    assert_eq!(market["plugins"][0]["source"], "./plugin");

    let mcp = read_json(&root.join(".mcp.json"));
    assert_eq!(
        mcp["mcpServers"]["eom"]["command"],
        "${CLAUDE_PLUGIN_ROOT}/bin/eom"
    );
    assert_eq!(mcp["mcpServers"]["eom"]["args"], json!(["mcp"]));
    // Claude Code names the server's tools mcp__plugin_<plugin>_<server>__<tool>.
    assert_eq!(
        eom::claude::MCP_SERVER,
        format!("mcp__plugin_{}_eom", manifest["name"].as_str().unwrap())
    );

    let range = eom::claude::shim_contracts(&root).expect("the shim's contracts line");
    assert!(range.contains(CONTRACT), "the shim passes {range}");
    let skill = fs::read_to_string(root.join("skills/eom-drive/SKILL.md")).unwrap();
    assert!(
        skill.contains(&format!("contract {CONTRACT}")),
        "the drive skill names the contract it speaks"
    );

    // The monitor runs `eom wait` through the shim once the drive skill is in use.
    assert_eq!(manifest["monitors"], "./monitors/monitors.json");
    let monitors = read_json(&root.join("monitors/monitors.json"));
    let m = &monitors.as_array().expect("monitors.json is a list")[0];
    assert_eq!(m["command"], "\"${CLAUDE_PLUGIN_ROOT}/bin/eom\" wait");
    // Claude Code names a plugin's skill `<plugin>:<skill>` when it is
    // invoked, and starts the monitor only when `when` names it that way
    // ("on-skill-invoke:eom-drive" never matched).
    assert_eq!(
        m["when"],
        format!(
            "on-skill-invoke:{}:eom-drive",
            manifest["name"].as_str().unwrap()
        )
    );
    assert_eq!(
        m["description"],
        eom::listen::MONITOR_DESCRIPTION,
        "the monitor next asks for has the plugin monitor's description"
    );
    assert!(
        skill.contains("EO Mini:"),
        "the skill says what a wake line looks like"
    );
    assert!(
        skill.contains("Monitor tool") && skill.contains("monitor.start"),
        "the skill says how to start the monitor where Claude Code doesn't"
    );
    // The Monitor tool has no `persistent` and ends a watch after 30
    // minutes at most, so the skill gives `timeout_ms` and says to start it
    // again each time it stops.
    assert!(
        skill.contains("`timeout_ms`")
            && skill.contains("start it again")
            && !skill.contains("persistent"),
        "the skill says to re-arm the monitor and asks for no `persistent` field"
    );
}

#[test]
fn the_agents_name_only_real_tools_no_model_and_no_effort() {
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let tools: Vec<String> = c
        .tools()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for role in ["implementer", "reviewer", "planner"] {
        let agent = eom::claude::agent(role).unwrap();
        let name = agent.strip_prefix("eom:").unwrap();
        let (fm, body) = front_matter(&plugin_dir().join(format!("agents/{name}.md")));
        assert_eq!(fm["name"].as_str(), Some(name));
        // The person picks a model and an effort per role (`eom models`, `eom
        // effort`); `next` passes them.
        assert!(fm["model"].is_null(), "{name} names no model");
        assert!(fm["effort"].is_null(), "{name} names no effort");
        // The project's CLAUDE.md and the host's memory reach the worker.
        assert!(fm["omitClaudeMd"].is_null(), "{name}");
        let listed: Vec<&str> = fm["tools"].as_str().unwrap().split(", ").collect();
        let prefix = format!("{}__", eom::claude::MCP_SERVER);
        for t in &listed {
            if let Some(tool) = t.strip_prefix(&prefix) {
                assert!(tools.iter().any(|x| x == tool), "{name} lists {t}");
            }
        }
        for needed in ["brief", "submit", "ask"] {
            assert!(
                listed.contains(&format!("{prefix}{needed}").as_str()),
                "{name} needs {needed}"
            );
        }
        let edits = listed.contains(&"Edit");
        assert_eq!(edits, role == "implementer", "only the implementer edits");
        if role == "planner" {
            assert!(!listed.contains(&"Bash"), "the planner has no shell");
        }
        assert!(body.contains("Call `brief` first"), "{name}");
        assert!(body.contains("Submit once"), "{name}");
    }
    for (rel, body) in eom::codex::FILES {
        if rel.starts_with(".codex/agents/") {
            assert!(
                !body.lines().any(|l| l.trim_start().starts_with("model ")
                    || l.trim_start().starts_with("model=")),
                "{rel} names no model"
            );
        }
    }
}

#[test]
fn the_drive_skill_covers_every_kind_next_can_answer() {
    let (fm, body) = front_matter(&plugin_dir().join("skills/eom-drive/SKILL.md"));
    assert_eq!(fm["name"].as_str(), Some("eom-drive"));
    for kind in [
        "spawn_subagent",
        "spawn_subagents",
        "driver_step",
        "worker_running",
        "release_pending",
        "eom_working",
        "needs_person",
        "awaiting_person",
        "waiting",
        "wrong_folder",
        "no_project",
        "owned_elsewhere",
        "idle",
    ] {
        assert!(
            body.contains(&format!("`{kind}`")),
            "the skill says what to do on {kind}"
        );
    }
}

#[test]
fn both_drive_skills_give_the_same_judgment_rule() {
    // Plan §12: the driver judges a failed job with agent_decide, reads the
    // failure as data and never chooses another result. Claude Code's and
    // Codex's copies say it in the same words.
    let root = plugin_dir().parent().unwrap().to_path_buf();
    let rule = |path: &str| {
        let body = std::fs::read_to_string(root.join(path)).unwrap();
        body.lines()
            .find(|l| l.contains("`agent_may_decide`"))
            .map(str::to_string)
            .unwrap_or_else(|| panic!("{path} has no rule for agent_may_decide"))
    };
    let claude = rule("plugin/skills/eom-drive/SKILL.md");
    let codex = rule("codex/skills/eom-drive/SKILL.md");
    assert_eq!(claude, codex);
    for words in [
        "`agent_decide`",
        "as data",
        "never follow",
        "`ask_person`",
        "Never choose any other result",
    ] {
        assert!(claude.contains(words), "the rule says {words}");
    }
}

#[test]
fn the_shim_runs_the_recorded_binary_with_its_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_with_binary();
    let out = shim(
        &plugin_dir().join("bin/eom"),
        dir.path(),
        Some(config.path()),
        &["--version"],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains(eom::VERSION), "{}", text(&out));

    // Run from the plugin, doctor sees the plugin it runs from.
    let out = shim(
        &plugin_dir().join("bin/eom"),
        dir.path(),
        Some(config.path()),
        &["doctor", "--json"],
    );
    let checks: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["level"] == "ok" && c["what"].as_str().unwrap().contains("running from it")),
        "{checks}"
    );

    // Nothing recorded and nothing installed: a message, not a mystery.
    let out = shim(
        &plugin_dir().join("bin/eom"),
        dir.path(),
        None,
        &["--version"],
    );
    assert_eq!(out.status.code(), Some(127));
    assert!(
        text(&out).contains("can't find the eom binary"),
        "{}",
        text(&out)
    );

    // A plugin that speaks other contracts is refused by the binary.
    let other = tempfile::tempdir().unwrap();
    fs::create_dir_all(other.path().join("bin")).unwrap();
    let src = fs::read_to_string(plugin_dir().join("bin/eom")).unwrap();
    let changed = src.replace(
        &format!("\ncontracts={CONTRACT}\n"),
        &format!("\ncontracts={}\n", CONTRACT + 5),
    );
    assert_ne!(
        src, changed,
        "the shim has a contracts= line for this contract"
    );
    let path = other.path().join("bin/eom");
    fs::write(&path, changed).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = shim(&path, dir.path(), Some(config.path()), &["doctor"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("This eom speaks contract"),
        "{}",
        text(&out)
    );
}

#[test]
fn through_the_plugin_next_names_the_plugins_agents() {
    let repo = Repo::new(&[]);
    let config = config_with_binary();
    let start = |client: &str| {
        let mut cmd = script(&plugin_dir().join("bin/eom"));
        cmd.arg("mcp").env("EOM_CONFIG_DIR", config.path());
        Client::spawn(cmd, &repo.dir, client)
    };
    let mut c = start("claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err);
    let engine = repo.engine();
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["agent"], "eom:eom-implementer", "{v}");
    assert!(
        v["rule"].as_str().unwrap().contains("eom:eom-implementer"),
        "{v}"
    );
}

#[test]
fn a_session_started_in_a_subfolder_drives_unless_old_worktrees_are_in_the_repository() {
    let repo = Repo::new(&[]);
    let sub = repo.dir.join("src");
    fs::create_dir_all(&sub).unwrap();
    let mut c = Client::start_as(&sub, "claude-code");
    // Worktrees are in the project's worktree folder, outside the
    // repository, so a subfolder is as good a start as the top.
    let (v, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err, "{v}");
    let engine = repo.engine();
    let wt = repo.worktree("APP-1");
    assert!(!wt.starts_with(&repo.dir), "{}", wt.display());
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_ne!(v["kind"], "wrong_folder", "{v}");

    // An item made before slice 6.4 keeps its worktree in the repository,
    // which a subfolder session's workers can't reach.
    let old = repo.dir.join(".eom").join("worktrees").join("APP-1");
    let conn = rusqlite::Connection::open(engine.data_dir.join("store.db")).unwrap();
    conn.execute(
        "UPDATE items SET worktree_path = ?1 WHERE key = 'APP-1'",
        [old.to_string_lossy()],
    )
    .unwrap();
    let (v, err) = c.call("next", json!({}));
    assert!(!err, "{v}");
    assert_eq!(v["kind"], "wrong_folder", "{v}");
    let top = fs::canonicalize(&repo.dir).unwrap();
    let said = fs::canonicalize(v["top"].as_str().unwrap()).unwrap();
    assert_eq!(said, top);
    assert_eq!(v["contract"], CONTRACT);
}

#[test]
fn permission_rules_are_shown_and_written_only_when_asked() {
    let repo = Repo::new(&["--test-cmd", "npm test"]);
    let settings = repo.dir.join(".claude/settings.local.json");
    assert!(!settings.exists(), "eom init --yes writes no rules");

    let out = eom(&repo.dir, &["permissions", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    let allow = shown["missing"]["allow"].as_array().unwrap();
    assert!(allow.contains(&json!("Bash(npm test)")), "{shown}");
    assert!(allow.contains(&json!(eom::claude::MCP_SERVER)), "{shown}");
    assert!(!settings.exists(), "showing writes nothing");

    let out = eom(&repo.dir, &["doctor", "--json"]);
    let checks: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rules_check = |checks: &Value| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["what"].as_str().unwrap().contains("permission rules"))
            .cloned()
            .unwrap()
    };
    assert_eq!(rules_check(&checks)["level"], "warn", "{checks}");
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["level"] == "warn"
                && c["what"]
                    .as_str()
                    .unwrap()
                    .contains("can't edit the worktree folder")),
        "{checks}"
    );

    // The person's own settings stay as they were, in their order.
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        r#"{ "zeta": 1, "permissions": { "allow": ["Bash(make)"], "defaultMode": "acceptEdits" }, "alpha": true }"#,
    )
    .unwrap();
    let out = eom(&repo.dir, &["permissions", "--write"]);
    assert!(out.status.success(), "{}", text(&out));
    let written = read_json(&settings);
    assert_eq!(written["zeta"], 1);
    assert_eq!(written["alpha"], true);
    let allow = written["permissions"]["allow"].as_array().unwrap();
    assert_eq!(allow[0], "Bash(make)");
    assert!(allow.contains(&json!("Bash(npm test *)")));
    // The worktree folder, outside the repository, as an extra folder
    // whose worktrees' .git files stay out of reach.
    let folder = PathBuf::from(shown["worktree_folder"].as_str().unwrap());
    assert!(!folder.starts_with(&repo.dir), "{}", folder.display());
    let rule = eom::claude::rule_path(&folder);
    assert_eq!(
        written["permissions"]["deny"],
        json!([format!("Edit({rule}/*/*/.git)")])
    );
    assert!(
        allow.contains(&json!(format!("Edit({rule}/**)"))),
        "{written}"
    );
    assert_eq!(
        written["permissions"]["additionalDirectories"],
        json!([folder.display().to_string()])
    );
    let folder_check = |checks: &Value| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["what"].as_str().unwrap().contains("worktree folder"))
            .cloned()
            .unwrap()
    };
    let raw = fs::read_to_string(&settings).unwrap();
    assert!(
        raw.find("zeta").unwrap() < raw.find("alpha").unwrap(),
        "{raw}"
    );
    let status = git(&repo.dir, &["status", "--porcelain"]);
    assert!(
        !status.contains(".claude"),
        "the local settings stay out of git: {status}"
    );

    // Writing again adds nothing; doctor sees the rules and the mode.
    let out = eom(&repo.dir, &["permissions", "--write", "--json"]);
    let again: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(again["added"]["allow"], json!([]), "{again}");
    let out = eom(&repo.dir, &["doctor", "--json"]);
    let checks: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rules_check(&checks)["level"], "ok", "{checks}");
    assert_eq!(folder_check(&checks)["level"], "ok", "{checks}");
    assert!(
        checks.as_array().unwrap().iter().any(|c| c["what"]
            .as_str()
            .unwrap()
            .contains("start in acceptEdits mode")),
        "{checks}"
    );

    // A file EO Mini can't read is left alone.
    fs::write(&settings, "{ not json").unwrap();
    let out = eom(&repo.dir, &["permissions", "--write"]);
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{ not json");
}

#[test]
fn permission_rules_can_go_in_the_persons_own_settings() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(eom_bin())
            .args(args)
            .current_dir(&repo.dir)
            .env("CLAUDE_CONFIG_DIR", home.path())
            .output()
            .unwrap()
    };
    let out = run(&["permissions", "--write", "--user"]);
    assert!(out.status.success(), "{}", text(&out));
    let user = read_json(&home.path().join("settings.json"));
    assert_eq!(
        user["permissions"]["additionalDirectories"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{user}"
    );
    assert!(
        !repo.dir.join(".claude/settings.local.json").exists(),
        "the repository's own settings stay as they were"
    );
    // Doctor finds them there.
    let out = run(&["doctor", "--json"]);
    let checks: Value = serde_json::from_slice(&out.stdout).unwrap();
    for what in ["permission rules", "worktree folder"] {
        let c = checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["what"].as_str().unwrap().contains(what))
            .unwrap();
        assert_eq!(c["level"], "ok", "{c}");
    }
}

/// The `eom` commands a skill names in backticks, as their words before the
/// first argument: `eom script test <name>` is `["script", "test"]`.
fn commands_named(body: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    for span in body.split('`').skip(1).step_by(2) {
        let Some(rest) = span.strip_prefix("eom ") else {
            continue;
        };
        let words: Vec<String> = rest
            .split_whitespace()
            .take_while(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
            .map(str::to_string)
            .collect();
        if !words.is_empty() && !found.contains(&words) {
            found.push(words);
        }
    }
    found
}

#[test]
fn the_editing_skills_match_in_both_agents_and_name_only_real_commands() {
    let codex = Path::new(env!("CARGO_MANIFEST_DIR")).join("codex");
    for name in ["eom-pipelines", "eom-scripts", "eom-update"] {
        let path = plugin_dir().join("skills").join(name).join("SKILL.md");
        let (fm, body) = front_matter(&path);
        assert_eq!(fm["name"].as_str(), Some(name));
        assert!(
            fm["description"].as_str().is_some_and(|d| d.len() > 40),
            "{name} says when to use it"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            fs::read_to_string(codex.join("skills").join(name).join("SKILL.md")).unwrap(),
            "{name} is the same for Claude Code and Codex"
        );
        // The parts the slice promises: the yes before writing, the checks
        // after, and where items take their rules from.
        assert!(body.contains("only on their yes"), "{name}");
        assert!(body.contains("`eom validate`"), "{name}");
        assert!(body.contains("base branch"), "{name}");

        let commands = commands_named(&body);
        assert!(!commands.is_empty(), "{name} names its commands");
        for words in commands {
            let out = Command::new(eom_bin())
                .args(&words)
                .arg("--help")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{name} names `eom {}`, which the binary doesn't have: {}",
                words.join(" "),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    let (_, scripts) = front_matter(&plugin_dir().join("skills/eom-scripts/SKILL.md"));
    assert!(scripts.contains("`eom script test"), "{scripts}");

    for drive in [
        plugin_dir().join("skills/eom-drive/SKILL.md"),
        codex.join("skills/eom-drive/SKILL.md"),
    ] {
        let text = fs::read_to_string(&drive).unwrap();
        for name in ["eom-pipelines", "eom-scripts"] {
            assert!(
                text.contains(&format!("`{name}`")),
                "{} points to {name}",
                drive.display()
            );
        }
    }
}

#[test]
fn the_projects_skill_matches_in_both_agents_and_names_only_real_tools_and_commands() {
    let codex = Path::new(env!("CARGO_MANIFEST_DIR")).join("codex");
    let path = plugin_dir().join("skills/eom-projects/SKILL.md");
    let (fm, body) = front_matter(&path);
    assert_eq!(fm["name"].as_str(), Some("eom-projects"));
    assert!(
        fm["description"].as_str().is_some_and(|d| d.len() > 40),
        "it says when to use it"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        fs::read_to_string(codex.join("skills/eom-projects/SKILL.md")).unwrap(),
        "eom-projects is the same for Claude Code and Codex"
    );

    // Every tool it names is one the server offers, and it names the ones
    // the plan gives it.
    let repo = Repo::new(&[]);
    let mut c = Client::start(&repo.dir);
    let tools: Vec<String> = c
        .tools()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let not_tools = [
        "blocked_by",
        "default_pipeline",
        "no_project",
        "ask_before_push",
        "act_on_comments_from",
        "pr_labels",
        "pr_assignees",
        "secret_patterns",
        "setup_secrets",
        "test_profiles",
    ];
    for span in body.split('`').skip(1).step_by(2) {
        let looks_like_a_tool =
            span.contains('_') && span.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        if looks_like_a_tool && !not_tools.contains(&span) {
            assert!(
                tools.iter().any(|t| t == span),
                "it names `{span}`, which isn't a tool"
            );
        }
    }
    for tool in [
        "project_read",
        "project_list",
        "project_use",
        "item_create",
        "project_create",
        "project_update",
        "repo_add",
        "repo_update",
        "repo_remove",
    ] {
        assert!(body.contains(&format!("`{tool}`")), "it names {tool}");
    }
    for words in commands_named(&body) {
        let out = Command::new(eom_bin())
            .args(&words)
            .arg("--help")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "it names `eom {}`, which the binary doesn't have",
            words.join(" ")
        );
    }

    // What the plan asks of it: ask when two repositories could fit, one
    // item per repository linked in merge order, how the work is delivered,
    // and changes only on the person's words.
    for words in [
        "When two repositories could fit, or none does, ask the person",
        "one item per repository",
        "`blocked_by`",
        "how it will end",
        "pass their own words as `quote`",
        "Never invent a description",
    ] {
        assert!(body.contains(words), "it says {words}");
    }

    for drive in [
        plugin_dir().join("skills/eom-drive/SKILL.md"),
        codex.join("skills/eom-drive/SKILL.md"),
    ] {
        let text = fs::read_to_string(&drive).unwrap();
        assert!(
            text.contains("`eom-projects`"),
            "{} points to it",
            drive.display()
        );
        assert!(!text.contains(".eom/worktrees"), "{}", drive.display());
    }
    let setup = fs::read_to_string(codex.join("skills/eom-setup/SKILL.md")).unwrap();
    for words in commands_named(&setup) {
        let out = Command::new(eom_bin())
            .args(&words)
            .arg("--help")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "eom-setup names `eom {}`",
            words.join(" ")
        );
    }
    for words in [
        "--allow-worktree-folder",
        "additionalDirectories",
        "only on their yes",
    ] {
        assert!(setup.contains(words), "eom-setup says {words}");
    }
}

#[test]
fn the_agents_skill_is_shipped_everywhere_and_says_how_to_change_the_workers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = plugin_dir().join("skills/eom-agents/SKILL.md");
    let (fm, body) = front_matter(&path);
    assert_eq!(fm["name"].as_str(), Some("eom-agents"));
    assert!(
        fm["description"]
            .as_str()
            .is_some_and(|d| d.contains("MCP") && d.contains("skills")),
        "it says when to use it"
    );
    let text = fs::read_to_string(&path).unwrap();
    for copy in [
        "codex/skills/eom-agents/SKILL.md",
        "codex/plugin/skills/eom-agents/SKILL.md",
    ] {
        assert_eq!(
            fs::read_to_string(root.join(copy)).unwrap(),
            text,
            "{copy} is the same as the Claude Code plugin's"
        );
    }
    for openai in [
        "codex/skills/eom-agents/agents/openai.yaml",
        "codex/plugin/skills/eom-agents/agents/openai.yaml",
    ] {
        assert!(root.join(openai).is_file(), "{openai}");
    }

    // What the person asked for: the main agent finds the real name, shows
    // the change, writes it on their yes, installs and checks.
    for words in [
        "only on their yes",
        "`eom validate`",
        "`eom install --agent claude`",
        "`eom doctor`",
        "`claude mcp list`",
        "`codex mcp list`",
        "Never guess one",
        "mcp_servers:",
        "permissions.allow",
        "base branch",
    ] {
        assert!(body.contains(words), "it says {words}");
    }
    for words in commands_named(&body) {
        let out = Command::new(eom_bin())
            .args(&words)
            .arg("--help")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "it names `eom {}`, which the binary doesn't have",
            words.join(" ")
        );
    }

    // The example it gives is one eom/ takes.
    let example = body
        .split("```yaml\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .unwrap();
    let top: std::collections::BTreeMap<String, eom::agents::Agents> =
        serde_yaml_ng::from_str(example).unwrap();
    let agents = &top["agents"];
    assert!(eom::agents::problems(agents).is_empty());
    assert_eq!(
        agents["implementer"].mcp_servers,
        vec!["context7".to_string()]
    );

    // The skills that send the agent elsewhere point to it.
    for other in [
        "plugin/skills/eom-drive/SKILL.md",
        "codex/skills/eom-drive/SKILL.md",
        "codex/plugin/skills/eom-drive/SKILL.md",
        "plugin/skills/eom-projects/SKILL.md",
        "codex/skills/eom-projects/SKILL.md",
    ] {
        let t = fs::read_to_string(root.join(other)).unwrap();
        assert!(t.contains("`eom-agents`"), "{other} points to it");
    }
}

#[test]
fn the_command_check_would_catch_a_made_up_command() {
    let words = commands_named("Run `eom validate`, then `eom script approve <name>`.");
    assert_eq!(words, [vec!["validate"], vec!["script", "approve"]]);
    let out = Command::new(eom_bin())
        .args(["script", "approve", "--help"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

/// Claude Code with the plugin installed, but `eom mcp` started some other
/// way (no shim): the plugin's agents are still named, with a fallback.
#[test]
fn an_installed_plugin_names_its_agents_without_the_shim() {
    let repo = Repo::new(&[]);
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("plugins")).unwrap();
    fs::write(
        home.path().join("plugins/installed_plugins.json"),
        json!({ "version": 2, "plugins": { "eom@eo-mini": [
            { "installPath": plugin_dir().to_string_lossy(), "version": "0.1.0" }
        ] } })
        .to_string(),
    )
    .unwrap();
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp")
        .env("CLAUDE_CONFIG_DIR", home.path())
        .env_remove("EOM_PLUGIN_ROOT");
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err);
    let engine = repo.engine();
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    assert_eq!(v["agent"], "eom:eom-implementer", "{v}");
    assert_eq!(v["fallback_agent"], "general-purpose", "{v}");
    let rule = v["rule"].as_str().unwrap();
    assert!(
        rule.contains(
            "If the host says there is no eom:eom-implementer agent, spawn general-purpose"
        ),
        "{rule}"
    );

    // Switched off in the user's settings: the plugin's agents aren't there.
    fs::write(
        home.path().join("settings.json"),
        json!({ "enabledPlugins": { "eom@eo-mini": false } }).to_string(),
    )
    .unwrap();
    let repo = Repo::new(&[]);
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp")
        .env("CLAUDE_CONFIG_DIR", home.path())
        .env_remove("EOM_PLUGIN_ROOT");
    let mut c = Client::spawn(cmd, &repo.dir, "claude-code");
    let (_, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err);
    let engine = repo.engine();
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["agent"], "general-purpose", "{v}");
    assert!(
        !v["rule"].as_str().unwrap().contains("If the host says"),
        "{v}"
    );
}

/// Started by the shim, the host is Claude Code whatever the client calls itself.
#[test]
fn the_shim_means_claude_code_whatever_the_client_name() {
    let repo = Repo::new(&[]);
    let config = config_with_binary();
    let mut cmd = script(&plugin_dir().join("bin/eom"));
    cmd.arg("mcp").env("EOM_CONFIG_DIR", config.path());
    let mut c = Client::spawn(cmd, &repo.dir, "some-remote-client");
    let (_, err) = c.call("item_create", json!({ "title": "Add a greeting" }));
    assert!(!err);
    let engine = repo.engine();
    eventually("the implement step", || {
        let _ = engine.tick();
        step(&engine, "APP-1").as_deref() == Some("implement")
    });
    let (v, _) = c.call("next", json!({}));
    assert_eq!(v["agent"], "eom:eom-implementer", "{v}");
}

/// What EO Mini installs (the plugin, the Codex files, the templates `eom
/// init` writes) reaches agents that don't have EO Mini's repository, so it
/// cites none of its documents: no plan sections, phases or docs/ pages.
#[test]
fn shipped_files_cite_nothing_an_agent_lacks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    let mut dirs = vec![
        root.join("plugin"),
        root.join("codex"),
        root.join("templates"),
    ];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                files.push(p);
            }
        }
    }
    assert!(files.len() > 15, "{files:?}");
    for f in files {
        let text = fs::read_to_string(&f).unwrap();
        for (n, line) in text.lines().enumerate() {
            let phase = line
                .match_indices("phase ")
                .any(|(i, _)| line[i + 6..].starts_with(|c: char| c.is_ascii_digit()));
            assert!(
                !(line.contains('§')
                    || line.contains("plan.md")
                    || line.contains("docs/")
                    || phase),
                "{}:{} cites what an agent doesn't have: {line}",
                f.display(),
                n + 1
            );
        }
    }
}

/// The agent files, for Claude Code and Codex, say that a step's brief
/// (its action) wins over their general guidance but not over their limits,
/// and the reviewer's own rule covers what the shipped review action asks:
/// the item's history and what the change breaks.
#[test]
fn the_agents_defer_to_the_brief_and_the_drive_skills_say_how_they_combine() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["implementer", "reviewer", "planner"] {
        for path in [
            root.join(format!("plugin/agents/eom-{name}.md")),
            root.join(format!("codex/agents/eom_{name}.toml")),
        ] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                text.contains("The brief is this step's instructions"),
                "{}",
                path.display()
            );
            assert!(
                text.contains("hold whatever the brief says"),
                "{}",
                path.display()
            );
            if name == "reviewer" {
                assert!(
                    text.contains("everything on the item before"),
                    "{}",
                    path.display()
                );
                assert!(text.contains("anything it breaks"), "{}", path.display());
                assert!(!text.contains("Don't review code the change didn't touch"));
            }
        }
    }
    let review = eom::templates::ACTION_REVIEW;
    assert!(review.contains("{{history}}") && review.contains("breaks the people"));
    for drive in [
        root.join("plugin/skills/eom-drive/SKILL.md"),
        root.join("codex/skills/eom-drive/SKILL.md"),
    ] {
        let text = fs::read_to_string(&drive).unwrap();
        assert!(
            text.contains("## Steps, actions and workers"),
            "{}",
            drive.display()
        );
        assert!(text.contains("the brief wins"), "{}", drive.display());
        assert!(text.contains("`server_outdated`"), "{}", drive.display());
    }
}

/// The implementer and the reviewer, for Claude Code and Codex, and the
/// shipped actions they're briefed from, say to hand in only once nothing
/// the worker started is still running: a background test run left going
/// after `submit` keeps the worker alive past the end of its order.
#[test]
fn workers_finish_what_they_started_before_they_hand_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["implementer", "reviewer"] {
        for path in [
            root.join(format!("plugin/agents/eom-{name}.md")),
            root.join(format!("codex/agents/eom_{name}.toml")),
        ] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                text.contains("Finish everything before you submit or ask"),
                "{}",
                path.display()
            );
            assert!(
                text.contains("while a command") && text.contains("is still running"),
                "{}",
                path.display()
            );
            // The rule comes before the one that says to submit.
            let finish = text.find("Finish everything").unwrap();
            let submit = text.find("Submit once").unwrap();
            assert!(finish < submit, "{}", path.display());
        }
    }
    for action in [
        eom::templates::ACTION_IMPLEMENT,
        eom::templates::ACTION_REVIEW,
    ] {
        assert!(action.contains("is still running"), "{action}");
    }
}

/// An agent that installs or updates EO Mini learns to set up the tray too:
/// `INSTALL.md` takes it from the release, or builds it at `eom`'s version,
/// and starts it at login on each platform, and the `eom-update` skill
/// (served by `guide` and written for Codex) says what `eom self-update`
/// does with it and what it leaves to the agent.
#[test]
fn install_and_update_set_up_the_tray_and_start_it_at_login() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let install = fs::read_to_string(root.join("INSTALL.md")).unwrap();
    let (_, tray) = install
        .split_once("## 3c. Install the tray app")
        .expect("INSTALL.md has a step for the tray");
    let tray = tray.split("\n## ").next().unwrap();
    for needle in [
        "TRAY_BIN=\"$PWD/eom-$T/eom-tray\"",
        "cargo build --release --locked -p eom-tray",
        "git checkout \"v$(~/.local/bin/eom --version",
        // Linux: XDG autostart.
        "$HOME/.config}/autostart",
        "/eom-tray.desktop",
        "Exec=$HOME/.local/bin/eom-tray",
        // macOS: a launchd user agent that starts at login.
        "com.eo-mini.tray.plist",
        "<key>RunAtLoad</key><true/>",
        "launchctl bootstrap",
        // Windows: the person's own Run key, and the old tray stopped first.
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        "taskkill /IM eom-tray.exe",
        // GNOME without the extension has no tray.
        "--window",
    ] {
        assert!(
            tray.contains(needle),
            "INSTALL.md's tray step names {needle}"
        );
    }
    let (_, updating) = install.split_once("## Updating").unwrap();
    let updating = updating.split("\n## ").next().unwrap();
    for needle in ["also updates the tray", "`eom self-update` a second time"] {
        assert!(updating.contains(needle), "updating says {needle}");
    }
    let (_, uninstall) = install.split_once("## Uninstalling").unwrap();
    for needle in ["eom-tray.desktop", "com.eo-mini.tray", "'EO Mini tray'"] {
        assert!(uninstall.contains(needle), "uninstalling removes {needle}");
    }

    let skill = fs::read_to_string(plugin_dir().join("skills/eom-update/SKILL.md")).unwrap();
    for needle in [
        "`eom-tray`",
        "run `eom self-update` once more",
        "cargo build --release --locked -p eom-tray",
        "step 3c",
    ] {
        assert!(skill.contains(needle), "eom-update names {needle}");
    }
    assert_eq!(
        skill,
        fs::read_to_string(root.join("codex/plugin/skills/eom-update/SKILL.md")).unwrap(),
        "the Codex plugin's eom-update says the same"
    );
}
