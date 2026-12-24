//! A project's own worker roles (`eom/roles/`): `eom validate`'s rules for
//! them, the item that runs one from its own copy of the rules, which agent
//! each host is told to spawn, and what `eom install --agent claude` and
//! `eom doctor` make of a role with skills or MCP servers.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use common::work::*;
use common::*;
use eom::engine::{Engine, NewItem};
use eom::orders::{Host, NextOpts, WorkerReport};
use eom::roles::{self, Roles};
use eom::validate::{self, Context, Finding, Severity};
use serde_json::{Value, json};

const SECURITY: &str = "name: security-reviewer
description: \"Looks for security problems: input, secrets, permissions.\"
access: run
instructions: |
  You look only for security problems in the change.
";

const DOCS: &str = "name: docs-writer
description: Keeps the docs in step with the code.
access: edit
instructions: |
  You write docs, never code.
";

const READER: &str = "name: comment-reader
description: Reads what people wrote on the pull request.
access: read
instructions: |
  You sort comments.
";

/// implement (the project's docs writer), review, security review, done.
const PIPELINE: &str = "name: Secure
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: write, failed: needs-attention }
  - id: write
    kind: agent
    role: docs-writer
    action: implement
    verify: [commit]
    routes: { done: review, no_change: review, verify_failed: write, failed: needs-attention,
              needs_input: needs-attention, attempts_exhausted: needs-attention }
  - id: review
    kind: agent
    role: reviewer
    action: review
    routes: { approved: security, changes_requested: write, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: security
    kind: agent
    role: security-reviewer
    action: review
    routes: { approved: done, changes_requested: write, needs_input: needs-attention,
              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }
  - id: needs-attention
    kind: person
    results: [retry, rework, abandon]
    routes: { retry: $return, rework: write, abandon: abandoned }
  - id: done
    kind: done
    outcome: success
  - id: abandoned
    kind: done
    outcome: abandoned
    cleanup: [worktree, branch]
";

fn put(repo: &Repo, path: &str, text: &str) {
    let p = repo.dir.join("eom").join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn commit(repo: &Repo) {
    git(&repo.dir, &["add", "eom"]);
    git(&repo.dir, &["commit", "-q", "-m", "roles"]);
}

fn project() -> Repo {
    let repo = Repo::new(&[]);
    put(&repo, "roles/security-reviewer.yaml", SECURITY);
    put(&repo, "roles/docs-writer.yaml", DOCS);
    put(&repo, "pipelines/secure.yaml", PIPELINE);
    commit(&repo);
    repo
}

fn item(engine: &Engine, d: &Driver, title: &str) -> String {
    engine
        .create_item(&NewItem {
            title: title.into(),
            pipeline: Some("secure".into()),
            driver_id: Some(d.id.clone()),
            ..NewItem::default()
        })
        .unwrap()
        .key
}

fn next_on(engine: &Engine, d: &Driver, key: &str, host: Host) -> Value {
    let v = engine
        .next(
            &d.id,
            &NextOpts {
                item: Some(key),
                force: false,
                host,
                watcher: false,
            },
        )
        .unwrap();
    assert_eq!(v["kind"], "spawn_subagent", "{v}");
    v
}

fn order(v: &Value) -> String {
    v["order"].as_str().unwrap().to_string()
}

/// Puts the order back as if no one had held it, so the same step can be
/// leased for another host at once (`release` waits for a worker that may
/// still be running).
fn give_back(engine: &Engine, v: &Value) {
    let tok = order(v);
    let id = tok.rsplit_once('.').unwrap().0;
    let conn = engine.store.conn();
    conn.execute(
        "UPDATE leases SET ended_at = 1, end_reason = 'released'
         WHERE ended_at IS NULL AND order_id = (SELECT id FROM orders WHERE token_id = ?1)",
        [id],
    )
    .unwrap();
    conn.execute("UPDATE orders SET state = 'open' WHERE token_id = ?1", [id])
        .unwrap();
}

/// The docs writer writes a file, EO Mini commits and checks it, and the
/// reviewer approves: the item is at `security`.
fn to_security(engine: &Engine, d: &Driver, repo: &Repo, key: &str) {
    wait_for_step(engine, key, "write");
    let tok = lease(engine, d, key, "write");
    fs::write(repo.worktree(key).join("docs.md"), "hello\n").unwrap();
    done(engine, &tok, "Write docs");
    engine
        .release_with(
            &tok,
            None,
            &WorkerReport {
                id: Some("docs-1".into()),
                continued: Some(false),
            },
        )
        .unwrap();
    wait_for_step(engine, key, "review");
    let tok = lease(engine, d, key, "review");
    engine
        .submit(
            &tok,
            &json!({ "result": "approved", "summary": "Reads well." }),
        )
        .unwrap();
    wait_for_step(engine, key, "security");
}

// ---------------------------------------------------------------- validate

fn check(pipeline: &str, sources: &[&str]) -> Vec<Finding> {
    let files: BTreeMap<String, String> = sources
        .iter()
        .map(|s| (roles::Role::parse(s).unwrap().name, s.to_string()))
        .collect();
    let own = roles::usable(&files);
    assert_eq!(own.len(), sources.len(), "every role here is usable");
    let ctx = Context {
        actions: &eom::actions::builtin(),
        project: None,
        scripts: &BTreeMap::new(),
        roles: &own,
    };
    validate::validate_pipeline("p.yaml", pipeline, &ctx)
}

#[track_caller]
fn only(findings: &[Finding], code: &str, step: &str) {
    assert!(
        !findings.is_empty()
            && findings
                .iter()
                .all(|f| f.code == code && f.step.as_deref() == Some(step)),
        "expected only [{code}] on {step}: {findings:?}"
    );
}

#[test]
fn a_pipeline_may_name_the_projects_own_roles() {
    let f = check(PIPELINE, &[SECURITY, DOCS]);
    assert!(f.is_empty(), "{f:?}");
    let f = check(PIPELINE, &[DOCS]);
    only(&f, "unknown-role", "security");
    let m = &f[0].message;
    assert!(m.contains("eom/roles/security-reviewer.yaml"), "{m}");
    assert!(
        m.contains("`docs-writer`") && m.contains("`planner`"),
        "{m}"
    );
}

#[test]
fn verify_goes_with_a_role_that_edits() {
    let f = check(
        &PIPELINE.replace(
            "role: security-reviewer\n    action: review\n    routes: {",
            "role: security-reviewer\n    action: review\n    verify: [commit]\n    routes: { verify_failed: write, failed: needs-attention,",
        ),
        &[SECURITY, DOCS],
    );
    only(&f, "role-verify", "security");
    assert_eq!(f[0].severity, Severity::Error);

    let f = check(
        &PIPELINE
            .replace("    verify: [commit]\n", "")
            .replace("verify_failed: write, ", ""),
        &[SECURITY, DOCS],
    );
    only(&f, "role-edits-unchecked", "write");
    assert_eq!(f[0].severity, Severity::Warning);
}

#[test]
fn other_peoples_text_goes_only_to_a_role_that_reads() {
    let with =
        |role: &str| eom::templates::DELIVERY.replace("role: planner ", &format!("role: {role} "));
    assert_ne!(with("x"), eom::templates::DELIVERY);
    let f = check(&with("comment-reader"), &[READER]);
    assert!(f.is_empty(), "{f:?}");
    for src in [SECURITY, DOCS] {
        let name = roles::Role::parse(src).unwrap().name;
        let f = check(&with(&name), &[src]);
        // One for each of the watch's results that carry comments.
        let hits: Vec<&Finding> = f.iter().filter(|f| f.code == "outside-text-role").collect();
        assert_eq!(hits.len(), 3, "{f:?}");
        assert!(
            hits.iter()
                .all(|f| f.severity == Severity::Error && f.step.as_deref() == Some("watch-pr")),
            "{f:?}"
        );
    }
}

#[test]
fn validate_checks_the_role_files_of_a_project() {
    let repo = project();
    let v = |repo: &Repo| {
        let out = eom(&repo.dir, &["validate", "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let codes: Vec<String> = v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["code"].as_str().unwrap().to_string())
            // The test project names no test command.
            .filter(|c| c != "tests-without-command")
            .collect();
        (v, codes)
    };
    let (r, codes) = v(&repo);
    assert!(codes.is_empty(), "{r}");
    let files = r["files"].to_string().replace("\\\\", "/");
    assert!(files.contains("eom/roles/security-reviewer.yaml"), "{r}");

    // `agents` may add to a role the project defines, not to an unknown one.
    let give = |role: &str| {
        let yaml = repo.dir.join("eom/project.yaml");
        let mut c =
            eom::project::ProjectConfig::parse(&fs::read_to_string(&yaml).unwrap()).unwrap();
        c.agents = BTreeMap::from([(
            role.to_string(),
            eom::agents::Extras {
                skills: vec!["owasp".into()],
                mcp_servers: vec![],
            },
        )]);
        fs::write(&yaml, eom::init::render_project_yaml(&c)).unwrap();
    };
    give("tester");
    assert_eq!(v(&repo).1, ["agent-extras-role"]);
    give("security-reviewer");
    let (r, codes) = v(&repo);
    assert!(codes.is_empty(), "{r}");
    let out = eom(&repo.dir, &["validate", "eom/project.yaml"]);
    assert!(!text(&out).contains("agent-extras-role"), "{}", text(&out));

    // A role with a problem is no role: its own finding, and the step's.
    put(
        &repo,
        "roles/security-reviewer.yaml",
        &SECURITY.replace("access: run\n", ""),
    );
    let (r, codes) = v(&repo);
    assert_eq!(
        codes,
        ["role-parse", "agent-extras-role", "unknown-role"],
        "{r}"
    );
    let out = eom(&repo.dir, &["validate", "eom/roles/security-reviewer.yaml"]);
    assert!(!out.status.success());
    let t = text(&out);
    assert!(t.contains("role-parse") && t.contains("`read`"), "{t}");

    // A shipped role can't be replaced.
    put(&repo, "roles/security-reviewer.yaml", SECURITY);
    put(
        &repo,
        "roles/planner.yaml",
        &SECURITY.replace("name: security-reviewer", "name: planner"),
    );
    let (r, codes) = v(&repo);
    assert_eq!(codes, ["role-name"], "{r}");
}

// ---------------------------------------------------------------- an item

#[test]
fn an_item_runs_on_the_projects_roles_as_they_were_when_it_started() {
    let repo = project();
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = item(&engine, &d, "Document it");

    // The role that edits: its rules in the brief, and it may edit.
    wait_for_step(&engine, &key, "write");
    let v = d.next(&engine, &key);
    assert_eq!(v["role"], "docs-writer", "{v}");
    let prompt = v["prompt"].as_str().unwrap();
    assert!(prompt.contains("own role docs-writer"), "{prompt}");
    assert!(
        prompt.contains("Edit files only in the directory"),
        "{prompt}"
    );
    let b = engine.brief(&order(&v)).unwrap();
    assert_eq!(b["role_rules"]["access"], "edit", "{b}");
    assert_eq!(
        b["role_rules"]["instructions"], "You write docs, never code.",
        "{b}"
    );
    give_back(&engine, &v);

    // The role changes in the repository: this item keeps what it had.
    put(
        &repo,
        "roles/security-reviewer.yaml",
        &SECURITY
            .replace("only for security problems", "for nothing")
            .replace("access: run", "access: edit"),
    );
    commit(&repo);

    to_security(&engine, &d, &repo, &key);
    let v = d.next(&engine, &key);
    assert_eq!(v["role"], "security-reviewer", "{v}");
    assert!(!v["rule"].as_str().unwrap().contains("worker_id"), "{v}");
    let prompt = v["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("edit, create and delete no file"),
        "{prompt}"
    );
    let tok = order(&v);
    let b = engine.brief(&tok).unwrap();
    assert_eq!(b["role_rules"]["role"], "security-reviewer", "{b}");
    assert_eq!(b["role_rules"]["access"], "run", "{b}");
    assert_eq!(
        b["role_rules"]["instructions"], "You look only for security problems in the change.",
        "{b}"
    );
    assert!(b.get("agent_extras").is_none(), "{b}");

    // It's a review: what the item asks for can't change under it, and it
    // sends the work back with what to change.
    let e = engine
        .edit_item(
            &key,
            &eom::edit::ItemEdit {
                title: Some("Something else".into()),
                ..Default::default()
            },
            "say it differently",
            "mcp",
        )
        .unwrap_err()
        .to_string();
    assert!(e.contains("in review"), "{e}");
    engine
        .submit(
            &tok,
            &json!({ "result": "changes_requested", "summary": "A token is shown.", "changes": ["Drop the token"] }),
        )
        .unwrap();
    wait_for_step(&engine, &key, "write");
    assert_eq!(last_entry(&engine, &key).0, "changes_requested");

    // The role that edits carries on with its worker, as the implementer does.
    let v = d.next(&engine, &key);
    assert_eq!(v["continue"]["worker_id"], "docs-1", "{v}");
    let prompt = v["continue"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("own role docs-writer"), "{prompt}");
    let b = engine.brief(&order(&v)).unwrap();
    assert!(b["why_here"].to_string().contains("Drop the token"), "{b}");
    fs::write(repo.worktree(&key).join("docs.md"), "hello again\n").unwrap();
    done(&engine, &order(&v), "Drop the token");
    wait_for_step(&engine, &key, "review");
    let tok = lease(&engine, &d, &key, "review");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Fine." }))
        .unwrap();
    let tok = lease(&engine, &d, &key, "security");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Safe." }))
        .unwrap();
    let it = engine.item(&key).unwrap();
    assert_eq!(it.state, "done", "{:?}", it.step);
}

#[test]
fn an_own_role_that_reviews_binds_what_goes_out() {
    let repo = project();
    // No shipped reviewer in this pipeline at all.
    put(
        &repo,
        "pipelines/secure.yaml",
        &PIPELINE
            .replace("done: review, no_change: review", "done: security, no_change: security")
            .replace("approved: done", "approved: hold")
            .replace(
                "  - id: review\n    kind: agent\n    role: reviewer\n    action: review\n    routes: { approved: security, changes_requested: write, needs_input: needs-attention,\n              attempts_exhausted: needs-attention, cycles_exhausted: needs-attention }\n",
                "  - id: hold\n    kind: person\n    results: [ok]\n    routes: { ok: done }\n",
            ),
    );
    commit(&repo);
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = item(&engine, &d, "Document it");
    wait_for_step(&engine, &key, "write");
    let tok = lease(&engine, &d, &key, "write");
    fs::write(repo.worktree(&key).join("docs.md"), "hello\n").unwrap();
    done(&engine, &tok, "Write docs");
    wait_for_step(&engine, &key, "security");
    assert_eq!(engine.item(&key).unwrap().approved_commit, None);
    let tok = lease(&engine, &d, &key, "security");
    engine
        .submit(&tok, &json!({ "result": "approved", "summary": "Safe." }))
        .unwrap();
    let it = engine.item(&key).unwrap();
    assert!(it.approved_commit.is_some());
    assert_eq!(it.approved_commit, it.last_verified_commit);
    let (_, payload) = last_entry(&engine, &key);
    assert_eq!(payload["role"], "security-reviewer", "{payload}");
}

#[test]
fn an_item_isnt_made_on_a_role_the_base_branch_lacks() {
    let repo = project();
    fs::remove_file(repo.dir.join("eom/roles/security-reviewer.yaml")).unwrap();
    commit(&repo);
    // Back in the working tree only.
    put(&repo, "roles/security-reviewer.yaml", SECURITY);
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let e = engine
        .create_item(&NewItem {
            title: "x".into(),
            pipeline: Some("secure".into()),
            driver_id: Some(d.id.clone()),
            ..NewItem::default()
        })
        .unwrap_err();
    let e = format!("{e:#}");
    assert!(e.contains("security-reviewer"), "{e}");
}

// ---------------------------------------------------------------- hosts

#[test]
fn each_host_spawns_the_shipped_agent_with_the_roles_access() {
    let repo = project();
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = item(&engine, &d, "Document it");
    wait_for_step(&engine, &key, "write");
    for (host, agent) in [
        (Host::ClaudePlugin, "eom:eom-implementer"),
        (Host::CodexAgents, "eom_implementer"),
        (Host::ClaudeCode, "general-purpose"),
        (Host::Codex, "default"),
    ] {
        let v = next_on(&engine, &d, &key, host);
        assert_eq!(v["agent"], agent, "{v}");
        give_back(&engine, &v);
    }
    to_security(&engine, &d, &repo, &key);
    for (host, agent) in [
        (Host::ClaudePlugin, "eom:eom-reviewer"),
        (Host::CodexAgents, "eom_reviewer"),
    ] {
        let v = next_on(&engine, &d, &key, host);
        assert_eq!(v["agent"], agent, "{v}");
        give_back(&engine, &v);
    }
}

fn install(dir: &Path) -> Value {
    let out = eom(dir, &["install", "--agent", "claude", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["claude"].clone()
}

fn doctor(repo: &Repo, codex_home: &Path) -> String {
    let out = Command::new(eom_bin())
        .arg("doctor")
        .current_dir(&repo.dir)
        .env("CODEX_HOME", codex_home)
        .output()
        .unwrap();
    text(&out)
}

#[test]
fn a_role_with_skills_or_servers_gets_its_own_claude_code_agent() {
    let repo = project();
    let codex_home = tempfile::tempdir().unwrap();
    // Without any, there's nothing to write and nothing to say.
    let r = install(&repo.dir);
    assert_eq!(r["files"], json!([]), "{r}");
    assert!(!doctor(&repo, codex_home.path()).contains("worker agents"));

    put(
        &repo,
        "roles/security-reviewer.yaml",
        &format!("{SECURITY}skills: [owasp]\nmcp_servers: [semgrep]\n"),
    );
    commit(&repo);
    let t = doctor(&repo, codex_home.path());
    assert!(t.contains("missing: eom-security-reviewer"), "{t}");

    let file = repo.dir.join(".claude/agents/eom-security-reviewer.md");
    let r = install(&repo.dir);
    assert_eq!(r["files"].as_array().unwrap().len(), 1, "{r}");
    let agent = fs::read_to_string(&file).unwrap();
    let (front, body) = agent
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap();
    let fm: serde_yaml_ng::Value = serde_yaml_ng::from_str(front).unwrap();
    assert_eq!(fm["name"].as_str(), Some("eom-security-reviewer"));
    assert!(
        fm["description"]
            .as_str()
            .unwrap()
            .contains("Looks for security problems: input, secrets, permissions."),
        "{front}"
    );
    let tools: Vec<&str> = fm["tools"].as_str().unwrap().split(", ").collect();
    assert!(tools.contains(&"mcp__semgrep__*") && tools.contains(&"Bash"));
    assert!(!tools.contains(&"Edit") && !tools.contains(&"Write"));
    assert_eq!(fm["skills"][0].as_str(), Some("owasp"));
    assert!(body.contains("role_rules"), "{body}");
    assert!(doctor(&repo, codex_home.path()).contains("gives the roles (eom-security-reviewer)"));

    // next names it, the shipped agent with the same access as the
    // fallback, and the brief lists the extras. On Codex, which gives a
    // worker the session's own, it's the shipped agent.
    let engine = repo.engine();
    let d = Driver::start(&engine);
    let key = item(&engine, &d, "Document it");
    to_security(&engine, &d, &repo, &key);
    let v = next_on(&engine, &d, &key, Host::ClaudePlugin);
    assert_eq!(v["agent"], "eom-security-reviewer", "{v}");
    assert_eq!(v["fallback_agent"], "eom:eom-reviewer", "{v}");
    let b = engine.brief(&order(&v)).unwrap();
    assert_eq!(b["agent_extras"]["skills"], json!(["owasp"]), "{b}");
    assert_eq!(b["agent_extras"]["mcp_servers"], json!(["semgrep"]), "{b}");
    give_back(&engine, &v);
    let v = next_on(&engine, &d, &key, Host::CodexAgents);
    assert_eq!(v["agent"], "eom_reviewer", "{v}");
    give_back(&engine, &v);

    // The file on disk lets the worker edit (the role changed since, or a
    // person's own file is in the way): this item's role may not, so it
    // isn't used.
    fs::write(&file, agent.replace("tools: Read,", "tools: Read, Edit,")).unwrap();
    let v = next_on(&engine, &d, &key, Host::ClaudePlugin);
    assert_eq!(v["agent"], "eom:eom-reviewer", "{v}");
    assert!(
        v["rule"].as_str().unwrap().contains("does more")
            || v["rule"].as_str().unwrap().contains("do more than"),
        "{v}"
    );
    give_back(&engine, &v);

    // The role goes: so does its agent file, and only EO Mini's own.
    let mine = repo.dir.join(".claude/agents/eom-mine.md");
    fs::write(&mine, "---\nname: eom-mine\n---\nMine.\n").unwrap();
    install(&repo.dir);
    fs::remove_file(repo.dir.join("eom/roles/security-reviewer.yaml")).unwrap();
    let t = doctor(&repo, codex_home.path());
    assert!(
        t.contains("no longer called for by eom/: eom-security-reviewer"),
        "{t}"
    );
    let r = install(&repo.dir);
    assert_eq!(r["files"][0]["status"], "removed", "{r}");
    assert!(!file.exists());
    assert!(mine.exists());

    // A role file that doesn't read: nothing is written.
    put(&repo, "roles/broken.yaml", "name: broken\n");
    let out = eom(&repo.dir, &["install", "--agent", "claude"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("eom/roles/broken.yaml"),
        "{}",
        text(&out)
    );
}

#[test]
fn doctor_says_which_of_a_roles_servers_codex_lacks() {
    let repo = project();
    put(
        &repo,
        "roles/security-reviewer.yaml",
        &format!("{SECURITY}mcp_servers: [semgrep]\n"),
    );
    let codex_home = tempfile::tempdir().unwrap();
    let out = eom(&repo.dir, &["install", "--agent", "codex"]);
    assert!(out.status.success(), "{}", text(&out));
    let t = doctor(&repo, codex_home.path());
    assert!(t.contains("Codex has no MCP server called semgrep"), "{t}");
}

#[test]
fn a_snapshot_without_roles_reads_as_before() {
    let repo = Repo::new(&[]);
    let engine = repo.engine();
    let d = Driver::start(&engine);
    create(&engine, &d, "x");
    let content: String = engine
        .store
        .conn()
        .query_row("SELECT content FROM snapshots", [], |r| r.get(0))
        .unwrap();
    let v: Value = serde_json::from_str(&content).unwrap();
    assert!(v.get("roles").is_none(), "{content}");
    let rules: eom::snapshot::Rules = serde_json::from_str(&content).unwrap();
    assert_eq!(rules.roles(), Roles::new());
}
