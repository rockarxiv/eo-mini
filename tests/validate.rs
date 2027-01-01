//! Every validator rule, run against delivery.yaml, the tests' local minimal.yaml, and broken copies of both.

use std::collections::BTreeMap;

use eom::actions::{self, Action};
use eom::custom;
use eom::project::ProjectConfig;
use eom::roles::Roles;
use eom::templates;
use eom::validate::{self, Context, Finding, Severity};
use serde_yaml_ng::{Mapping, Value};

// ------------------------------------------------------------------ helpers

fn doc(src: &str) -> Value {
    serde_yaml_ng::from_str(src).unwrap()
}

fn minimal() -> Value {
    doc(include_str!("common/minimal.yaml"))
}

fn delivery() -> Value {
    doc(templates::DELIVERY)
}

fn steps(v: &mut Value) -> &mut Vec<Value> {
    v.get_mut("steps").unwrap().as_sequence_mut().unwrap()
}

fn step<'a>(v: &'a mut Value, id: &str) -> &'a mut Mapping {
    steps(v)
        .iter_mut()
        .find(|s| s.get("id").and_then(|i| i.as_str()) == Some(id))
        .unwrap_or_else(|| panic!("no step {id}"))
        .as_mapping_mut()
        .unwrap()
}

fn routes<'a>(v: &'a mut Value, id: &str) -> &'a mut Mapping {
    step(v, id)
        .entry("routes".into())
        .or_insert_with(|| Value::Mapping(Mapping::new()))
        .as_mapping_mut()
        .unwrap()
}

fn set(v: &mut Value, id: &str, key: &str, value: Value) {
    step(v, id).insert(key.into(), value);
}

fn unset(v: &mut Value, id: &str, key: &str) {
    step(v, id).remove(key);
}

fn route(v: &mut Value, id: &str, result: &str, target: &str) {
    routes(v, id).insert(result.into(), target.into());
}

fn unroute(v: &mut Value, id: &str, result: &str) {
    assert!(
        routes(v, id).remove(result).is_some(),
        "{id} had no route {result}"
    );
}

fn check_with(
    v: &Value,
    actions: &BTreeMap<String, Action>,
    project: Option<&ProjectConfig>,
) -> Vec<Finding> {
    let src = serde_yaml_ng::to_string(v).unwrap();
    let scripts = BTreeMap::new();
    let ctx = Context {
        actions,
        project,
        scripts: &scripts,
        roles: &Roles::new(),
    };
    validate::validate_pipeline("test.yaml", &src, &ctx)
}

fn check_scripts(v: &Value, scripts: &BTreeMap<String, custom::Manifest>) -> Vec<Finding> {
    let src = serde_yaml_ng::to_string(v).unwrap();
    let ctx = Context {
        actions: &actions::builtin(),
        project: None,
        scripts,
        roles: &Roles::new(),
    };
    validate::validate_pipeline("test.yaml", &src, &ctx)
}

fn check(v: &Value) -> Vec<Finding> {
    check_with(v, &actions::builtin(), None)
}

fn check_src(src: &str) -> Vec<Finding> {
    let scripts = BTreeMap::new();
    let ctx = Context {
        actions: &actions::builtin(),
        project: None,
        scripts: &scripts,
        roles: &Roles::new(),
    };
    validate::validate_pipeline("test.yaml", src, &ctx)
}

/// Asserts a finding with this code on this step (or the pipeline, for `None`).
#[track_caller]
fn has(findings: &[Finding], code: &str, step: Option<&str>) {
    assert!(
        findings
            .iter()
            .any(|f| f.code == code && f.step.as_deref() == step),
        "expected [{code}] on {step:?}, got:\n{}",
        show(findings)
    );
}

#[track_caller]
fn has_message(findings: &[Finding], code: &str, needle: &str) {
    assert!(
        findings
            .iter()
            .any(|f| f.code == code && f.message.contains(needle)),
        "expected [{code}] mentioning {needle:?}, got:\n{}",
        show(findings)
    );
}

#[track_caller]
fn lacks(findings: &[Finding], code: &str) {
    assert!(
        !findings.iter().any(|f| f.code == code),
        "didn't expect [{code}], got:\n{}",
        show(findings)
    );
}

#[track_caller]
fn clean(findings: &[Finding]) {
    assert!(
        findings.is_empty(),
        "expected no findings, got:\n{}",
        show(findings)
    );
}

fn show(findings: &[Finding]) -> String {
    findings.iter().map(|f| format!("  {f}\n")).collect()
}

// ------------------------------------------------------------------ the shipped templates

#[test]
fn shipped_pipelines_and_actions_are_clean() {
    let report = validate::validate_builtin();
    clean(&report.findings);
    assert_eq!(
        report.files.len(),
        templates::PIPELINES.len() + templates::ACTIONS.len()
    );
}

#[test]
fn minimal_is_clean() {
    clean(&check(&minimal()));
}

#[test]
fn delivery_with_approve_push_is_clean() {
    let src = templates::delivery_with_approve_push();
    let v: Value = serde_yaml_ng::from_str(&src).unwrap();
    clean(&check(&v));
    assert!(src.contains("synced: approve-push"), "{src}");
    assert!(src.contains("- id: approve-push"), "{src}");
    assert!(src.contains("approved: publish"), "{src}");
}

#[test]
fn delivery_is_clean() {
    clean(&check(&delivery()));
}

// ------------------------------------------------------------------ results every step must route

#[test]
fn action_results_must_be_routed() {
    let mut v = minimal();
    unroute(&mut v, "review", "approved");
    let f = check(&v);
    has(&f, "unrouted-result", Some("review"));
    has_message(&f, "unrouted-result", "`approved`");
}

#[test]
fn needs_input_must_be_routed_on_every_agent_step() {
    let mut v = minimal();
    unroute(&mut v, "implement", "needs_input");
    has(&check(&v), "unrouted-result", Some("implement"));

    let mut v = delivery();
    unroute(&mut v, "plan-replies", "needs_input");
    has(&check(&v), "unrouted-result", Some("plan-replies"));
}

#[test]
fn an_unrouted_shipped_result_says_what_it_means() {
    let mut v = delivery();
    unroute(&mut v, "publish", "remote_changed");
    has_message(
        &check(&v),
        "unrouted-result",
        "`eom:publish@3` can answer it: someone else pushed to the PR branch",
    );
}

#[test]
fn verify_failed_and_failed_must_be_routed_on_verify_steps() {
    let mut v = minimal();
    unroute(&mut v, "implement", "verify_failed");
    has_message(&check(&v), "unrouted-result", "`verify_failed`");

    let mut v = minimal();
    unroute(&mut v, "implement", "failed");
    has_message(&check(&v), "unrouted-result", "`failed`");

    // sync is a script step with verify: [tests]
    let mut v = delivery();
    unroute(&mut v, "sync", "verify_failed");
    has(&check(&v), "unrouted-result", Some("sync"));
}

#[test]
fn failed_must_be_routed_on_script_and_watch_steps() {
    let mut v = minimal();
    unroute(&mut v, "worktree", "failed");
    has(&check(&v), "unrouted-result", Some("worktree"));

    let mut v = delivery();
    unroute(&mut v, "watch-pr", "failed");
    has(&check(&v), "unrouted-result", Some("watch-pr"));
}

#[test]
fn script_results_must_be_routed() {
    let mut v = delivery();
    unroute(&mut v, "publish", "remote_changed");
    has_message(&check(&v), "unrouted-result", "`remote_changed`");
}

#[test]
fn attempts_exhausted_must_be_routed_on_agent_steps_and_steps_with_max_attempts() {
    let mut v = minimal();
    unroute(&mut v, "review", "attempts_exhausted");
    has(&check(&v), "unrouted-result", Some("review"));

    let mut v = minimal();
    set(&mut v, "worktree", "max_attempts", 2.into());
    has_message(&check(&v), "unrouted-result", "`attempts_exhausted`");
}

#[test]
fn timed_out_must_be_routed_when_a_watch_gives_up() {
    let mut v = delivery();
    unroute(&mut v, "watch-pr", "timed_out");
    has_message(&check(&v), "unrouted-result", "`timed_out`");

    // Without give_up_after, timed_out can't happen, so routing it is an error too.
    let mut v = delivery();
    unset(&mut v, "watch-pr", "give_up_after");
    has_message(&check(&v), "unknown-result", "`timed_out`");
}

#[test]
fn person_results_must_be_routed() {
    let mut v = minimal();
    unroute(&mut v, "needs-attention", "abandon");
    has(&check(&v), "unrouted-result", Some("needs-attention"));
}

#[test]
fn routes_for_results_a_step_never_produces_are_errors() {
    let mut v = minimal();
    route(&mut v, "review", "approvd", "done");
    has(&check(&v), "unknown-result", Some("review"));

    // A person step can only give the results it offers.
    let mut v = minimal();
    route(&mut v, "needs-attention", "finish", "done");
    has(&check(&v), "unknown-result", Some("needs-attention"));

    // `waiting` keeps an item on a watch step; it's never routed.
    let mut v = delivery();
    route(&mut v, "watch-pr", "waiting", "watch-pr");
    has_message(&check(&v), "unknown-result", "`waiting`");
}

#[test]
fn every_route_must_point_at_a_step() {
    let mut v = minimal();
    route(&mut v, "review", "approved", "shipped");
    has(&check(&v), "unknown-target", Some("review"));
}

// ------------------------------------------------------------------ backward moves

#[test]
fn a_backward_move_needs_cycles_exhausted() {
    let mut v = minimal();
    unroute(&mut v, "review", "cycles_exhausted");
    let f = check(&v);
    has(&f, "backward-needs-cycles", Some("review"));
    has_message(
        &f,
        "backward-needs-cycles",
        "`changes_requested` → `implement`",
    );
}

#[test]
fn a_new_backward_move_without_cycles_exhausted_is_caught() {
    // The "Try it" break: send the reviewer's approval back to the worktree step.
    let mut v = minimal();
    unroute(&mut v, "worktree", "failed");
    route(&mut v, "worktree", "failed", "needs-attention");
    let mut v2 = v.clone();
    route(&mut v2, "implement", "no_change", "worktree");
    has(&check(&v2), "backward-needs-cycles", Some("implement"));
}

#[test]
fn a_step_routing_to_itself_isnt_a_backward_move() {
    // implement's verify_failed: implement is counted by max_attempts instead.
    let f = check(&minimal());
    lacks(&f, "backward-needs-cycles");
}

#[test]
fn routes_out_of_person_steps_are_exempt() {
    // needs-attention's rework: implement moves back, but a person decided.
    let mut v = minimal();
    let f = check(&v);
    lacks(&f, "backward-needs-cycles");
    // Even a new backward person route is fine.
    route(&mut v, "needs-attention", "rework", "worktree");
    lacks(&check(&v), "backward-needs-cycles");
}

#[test]
fn routes_into_watch_steps_are_exempt() {
    // plan-replies' nothing_to_do: watch-pr goes back to waiting; it has no cycles_exhausted.
    let v = delivery();
    lacks(&check(&v), "backward-needs-cycles");
    let mut v = delivery();
    route(&mut v, "plan-replies", "planned_change", "watch-pr");
    lacks(&check(&v), "backward-needs-cycles");
}

#[test]
fn return_on_a_non_person_step_may_move_back() {
    let mut v = minimal();
    route(&mut v, "worktree", "failed", "$return");
    has_message(&check(&v), "backward-needs-cycles", "`$return`");
}

// ------------------------------------------------------------------ $return

#[test]
fn retry_must_return_when_a_person_step_has_several_senders() {
    let mut v = minimal();
    route(&mut v, "needs-attention", "retry", "worktree");
    let f = check(&v);
    has(&f, "return-required", Some("needs-attention"));
    has_message(&f, "return-required", "`implement`");
}

#[test]
fn allow_finding_must_return_too() {
    let mut v = delivery();
    route(&mut v, "approve-reply", "allow_finding", "reply-pr");
    has(&check(&v), "return-required", Some("approve-reply"));
}

#[test]
fn retry_may_name_a_step_when_only_one_step_leads_there() {
    let src = r#"
name: One sender
steps:
  - id: build
    kind: script
    run: eom:worktree@1
    routes: { created: finished, failed: stuck }
  - id: stuck
    kind: person
    results: [retry, abandon]
    routes: { retry: build, abandon: dropped }
  - id: finished
    kind: done
    outcome: success
  - id: dropped
    kind: done
    outcome: abandoned
"#;
    clean(&check_src(src));
}

// ------------------------------------------------------------------ done steps

#[test]
fn done_steps_need_an_outcome_and_never_route() {
    let mut v = minimal();
    unset(&mut v, "done", "outcome");
    has(&check(&v), "missing-field", Some("done"));

    let mut v = minimal();
    set(&mut v, "done", "outcome", "merged".into());
    has(&check(&v), "bad-outcome", Some("done"));

    let mut v = minimal();
    route(&mut v, "done", "again", "implement");
    has(&check(&v), "done-has-routes", Some("done"));

    let mut v = minimal();
    set(
        &mut v,
        "abandoned",
        "cleanup",
        Value::Sequence(vec!["worktree".into(), "remote".into()]),
    );
    has(&check(&v), "bad-cleanup", Some("abandoned"));
}

#[test]
fn a_pipeline_needs_a_done_step_and_cant_start_on_one() {
    let mut v = minimal();
    steps(&mut v).retain(|s| s.get("kind").and_then(|k| k.as_str()) != Some("done"));
    has(&check(&v), "no-done-step", None);

    let src = r#"
name: Starts done
steps:
  - id: finished
    kind: done
    outcome: success
"#;
    has(&check_src(src), "first-step-done", Some("finished"));
}

// ------------------------------------------------------------------ outside text

#[test]
fn pr_comments_must_reach_a_planner_before_a_person() {
    let mut v = delivery();
    route(&mut v, "watch-pr", "others_commented", "approve-change");
    let f = check(&v);
    has(&f, "outside-text-to-person", Some("watch-pr"));
    has_message(&f, "outside-text-to-person", "`others_commented`");

    let mut v = delivery();
    route(&mut v, "watch-pr", "changes_requested", "needs-attention");
    has(&check(&v), "outside-text-to-person", Some("watch-pr"));

    // CI failures carry logs, not comments, and go to the implementer directly.
    lacks(&check(&delivery()), "outside-text-to-person");
}

// ------------------------------------------------------------------ features, scripts, actions

#[test]
fn sealed_isnt_available_yet_and_needs_failed() {
    let mut v = delivery();
    set(&mut v, "review", "isolation", "sealed".into());
    unroute(&mut v, "review", "failed");
    let f = check(&v);
    has(&f, "not-yet-available", Some("review"));
    has_message(&f, "unrouted-result", "sealed run");
}

#[test]
fn unknown_isolation() {
    let mut v = minimal();
    set(&mut v, "review", "isolation", "docker".into());
    has(&check(&v), "bad-isolation", Some("review"));
}

#[test]
fn scripts_must_be_shipped_versions() {
    let mut v = minimal();
    set(&mut v, "worktree", "run", "eom:worktree@2".into());
    has_message(&check(&v), "unknown-script", "@1");

    let mut v = minimal();
    set(&mut v, "worktree", "run", "eom:deploy@1".into());
    has(&check(&v), "unknown-script", Some("worktree"));

    let mut v = minimal();
    set(&mut v, "worktree", "run", "eom:worktree".into());
    has(&check(&v), "bad-run", Some("worktree"));

    let mut v = minimal();
    set(&mut v, "worktree", "run", "my-setup".into());
    has_message(&check(&v), "unknown-script", "eom/scripts/my-setup.yaml");

    let mut v = delivery();
    set(&mut v, "sync", "run", "eom:watch-pr@1".into());
    has(&check(&v), "script-kind-mismatch", Some("sync"));
}

#[test]
fn agent_steps_need_a_known_action_and_role() {
    let mut v = minimal();
    set(&mut v, "review", "action", "audit".into());
    has(&check(&v), "unknown-action", Some("review"));

    let mut v = minimal();
    set(&mut v, "review", "role", "boss".into());
    has(&check(&v), "unknown-role", Some("review"));

    // The driver may do a step itself, but never one that commits.
    let mut v = minimal();
    set(&mut v, "review", "role", "driver".into());
    assert!(check(&v).iter().all(|f| f.code != "unknown-role"));
    let mut v = minimal();
    set(&mut v, "implement", "role", "driver".into());
    has(&check(&v), "driver-step-verify", Some("implement"));

    let mut v = minimal();
    unset(&mut v, "review", "role");
    has(&check(&v), "missing-field", Some("review"));
}

#[test]
fn step_shape() {
    let mut v = minimal();
    set(&mut v, "review", "kind", "robot".into());
    has(&check(&v), "unknown-kind", Some("review"));

    let mut v = minimal();
    set(&mut v, "review", "run", "eom:worktree@1".into());
    has(&check(&v), "field-not-for-kind", Some("review"));

    let mut v = minimal();
    set(&mut v, "review", "id", "implement".into());
    has(&check(&v), "duplicate-step", Some("implement"));

    let mut v = minimal();
    set(&mut v, "review", "id", "Review".into());
    has(&check(&v), "bad-step-id", Some("Review"));

    let mut v = minimal();
    set(
        &mut v,
        "implement",
        "verify",
        Value::Sequence(vec!["commit".into(), "lint".into()]),
    );
    has(&check(&v), "unknown-check", Some("implement"));

    let mut v = minimal();
    set(&mut v, "implement", "max_attempts", 0.into());
    has(&check(&v), "bad-limit", Some("implement"));

    let mut v = minimal();
    v.as_mapping_mut()
        .unwrap()
        .insert("max_cycles".into(), 0.into());
    has(&check(&v), "bad-limit", None);

    let mut v = delivery();
    set(&mut v, "watch-pr", "every", "often".into());
    has(&check(&v), "bad-duration", Some("watch-pr"));

    let mut v = minimal();
    set(
        &mut v,
        "needs-attention",
        "results",
        Value::Sequence(vec![
            "retry".into(),
            "rework".into(),
            "abandon".into(),
            "failed".into(),
        ]),
    );
    has(&check(&v), "reserved-result", Some("needs-attention"));
}

#[test]
fn unknown_fields_and_bad_yaml_are_parse_errors() {
    let mut v = minimal();
    set(&mut v, "review", "rutes", Value::Mapping(Mapping::new()));
    has(&check(&v), "parse", None);
    has(&check_src("name: [unclosed"), "parse", None);
}

#[test]
fn unreachable_steps_are_warnings() {
    let mut v = minimal();
    steps(&mut v).push(doc(
        "{ id: orphan, kind: person, results: [ok], routes: { ok: done } }",
    ));
    let f = check(&v);
    has(&f, "unreachable-step", Some("orphan"));
    assert!(f.iter().all(|f| f.severity == Severity::Warning));
}

#[test]
fn tests_check_warns_when_the_project_has_no_test_command() {
    let project = ProjectConfig {
        project_id: "p_abcdefgh".into(),
        key_prefix: "EOM".into(),
        base_branch: "main".into(),
        default_pipeline: "minimal".into(),
        test_cmd: None,
        setup_cmd: None,
        setup_secrets: Vec::new(),
        test_profiles: Default::default(),
        verify: Default::default(),
        commits: Default::default(),
        github_repo: None,
        forge: None,
        regular_pr_without_drafts: false,
        pr_title: None,
        act_on_comments_from: Vec::new(),
        pr_labels: Vec::new(),
        pr_assignees: None,
        secret_patterns: Default::default(),
        agents: Default::default(),
    };
    let f = check_with(&minimal(), &actions::builtin(), Some(&project));
    has(&f, "tests-without-command", Some("implement"));
    let with_tests = ProjectConfig {
        test_cmd: Some("cargo test".into()),
        ..project
    };
    clean(&check_with(
        &minimal(),
        &actions::builtin(),
        Some(&with_tests),
    ));
}

// ------------------------------------------------------------------ actions and their schemas

fn action_doc() -> Value {
    doc(templates::ACTION_REVIEW)
}

fn check_action(v: &Value) -> Vec<Finding> {
    let src = serde_yaml_ng::to_string(v).unwrap();
    validate::validate_action("review.yaml", &src, Some("review")).1
}

#[test]
fn shipped_actions_are_clean() {
    for (file, src) in templates::ACTIONS {
        let name = file.trim_end_matches(".yaml");
        clean(&validate::validate_action(file, src, Some(name)).1);
    }
}

#[test]
fn the_schema_must_enumerate_the_results() {
    let mut v = action_doc();
    v["results"] = doc("[approved, changes_requested, skipped]");
    has(&check_action(&v), "schema-results", None);

    let mut v = action_doc();
    v["schema"]["required"] = doc("[summary]");
    has_message(&check_action(&v), "schema-results", "required");
}

#[test]
fn the_schema_must_be_valid() {
    let mut v = action_doc();
    v["schema"]["properties"]["summary"]["type"] = doc("strng");
    has(&check_action(&v), "schema-invalid", None);
}

#[test]
fn action_shape() {
    let mut v = action_doc();
    v["results"] = doc("[approved, needs_input]");
    has(&check_action(&v), "reserved-result", None);

    let mut v = action_doc();
    v["handles"] = doc("[handoff, gossip]");
    has(&check_action(&v), "unknown-entry-kind", None);

    let mut v = action_doc();
    v["brief"] = "Look at {{item.key}} and {{secret}}".into();
    has_message(&check_action(&v), "unknown-placeholder", "`secret`");

    let mut v = action_doc();
    v["name"] = "audit".into();
    has(&check_action(&v), "action-name", None);

    has(
        &validate::validate_action("x.yaml", "name: x\nresults: [a]\n", Some("x")).1,
        "action-parse",
        None,
    );
}

#[test]
fn a_project_action_with_a_new_result_needs_routes_for_it() {
    let mut a = action_doc();
    a["results"] = doc("[approved, changes_requested, skipped]");
    a["schema"]["properties"]["result"]["enum"] = doc("[approved, changes_requested, skipped]");
    let src = serde_yaml_ng::to_string(&a).unwrap();
    let (parsed, f) = validate::validate_action("review.yaml", &src, Some("review"));
    clean(&f);
    let mut available = actions::builtin();
    available.insert("review".into(), parsed.unwrap());
    let f = check_with(&minimal(), &available, None);
    has_message(&f, "unrouted-result", "`skipped`");
}

// ------------------------------------------------------------------ project.yaml

#[test]
fn project_settings() {
    let good = "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\n";
    clean(&validate::validate_project_config("project.yaml", good).1);

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: eom\nbase_branch: main\n",
    )
    .1;
    has(&f, "key-prefix", None);

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\nverify:\n  copy: [../secrets.env]\n",
    )
    .1;
    has(&f, "bad-path", None);

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\ngithub_repo: https://github.com/acme/app\n",
    )
    .1;
    has(&f, "bad-github-repo", None);
    clean(
        &validate::validate_project_config(
            "project.yaml",
            "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\ngithub_repo: acme/app\n",
        )
        .1,
    );

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: EOM\n",
    )
    .1;
    has(&f, "project-parse", None);
}

#[test]
fn forge_settings() {
    let base = "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\n";
    let check = |extra: &str| {
        validate::validate_project_config("project.yaml", &format!("{base}{extra}")).1
    };
    clean(&check(
        "forge: { kind: gitlab, host: gitlab.example.com, repo: team/tools/app }\n",
    ));
    clean(&check("forge: { kind: gitlab }\n"));
    clean(&check(
        "forge: { kind: github, host: github.example.com }\n",
    ));
    has(
        &check("forge: { kind: github, repo: a/b/c }\n"),
        "bad-forge",
        None,
    );
    has(
        &check("forge: { kind: gitlab, host: \"https://gitlab.example.com\" }\n"),
        "bad-forge",
        None,
    );
    has(
        &check("forge: { kind: gitlab }\ngithub_repo: acme/app\n"),
        "bad-forge",
        None,
    );
    has(
        &check("forge: { host: git.example.com }\n"),
        "forge-kind-missing",
        None,
    );
    has(
        &check("forge: { kind: bitbucket }\n"),
        "project-parse",
        None,
    );
}

// ------------------------------------------------------------------ the rest of the codes

#[test]
fn more_step_shape() {
    let mut v = minimal();
    set(&mut v, "implement", "verify", Value::Sequence(vec![]));
    has(&check(&v), "bad-verify", Some("implement"));

    let mut v = minimal();
    set(
        &mut v,
        "implement",
        "verify",
        Value::Sequence(vec!["commit".into(), "commit".into()]),
    );
    has(&check(&v), "bad-verify", Some("implement"));

    let mut v = minimal();
    set(
        &mut v,
        "needs-attention",
        "results",
        doc("[retry, rework, abandon, retry]"),
    );
    has(&check(&v), "duplicate-result", Some("needs-attention"));

    let mut v = minimal();
    set(
        &mut v,
        "needs-attention",
        "results",
        doc("[retry, rework, abandon, Not-OK]"),
    );
    has(&check(&v), "bad-result-name", Some("needs-attention"));

    let mut v = minimal();
    v["steps"] = Value::Sequence(vec![]);
    has(&check(&v), "empty-pipeline", None);
}

#[test]
fn more_action_shape() {
    let mut v = action_doc();
    v["results"] = Value::Sequence(vec![]);
    has(&check_action(&v), "action-results", None);

    let mut v = action_doc();
    v["results"] = doc("[approved, approved, changes_requested]");
    has(&check_action(&v), "action-results", None);

    let mut v = action_doc();
    v["results"] = doc("[approved, Changes-Requested]");
    has(&check_action(&v), "bad-result-name", None);

    let mut v = action_doc();
    v["brief"] = "  ".into();
    has(&check_action(&v), "empty-brief", None);
}

#[test]
fn more_project_settings() {
    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: abc\nkey_prefix: EOM\nbase_branch: main\n",
    )
    .1;
    has(&f, "project-id", None);

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: ' '\n",
    )
    .1;
    has(&f, "base-branch", None);

    let f = validate::validate_project_config(
        "project.yaml",
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\ntest_profiles:\n  none: 'true'\n",
    )
    .1;
    has(&f, "test-profile", None);
    let f = validate::validate_project_config(
        "repo.yaml",
        "base_branch: main\ntest_profiles:\n  docs: []\n",
    )
    .1;
    has(&f, "test-profile", None);
    let (c, f) = validate::validate_project_config(
        "repo.yaml",
        "base_branch: main\ntest_profiles:\n  core: cargo test -p core\n  web: [npm test, npm run lint]\n",
    );
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(c.unwrap().test_profiles.len(), 2);
}

#[test]
fn whose_comments_count_is_a_list_of_usernames() {
    let check = |list: &str| {
        validate::validate_project_config(
            "repo.yaml",
            &format!("base_branch: main\nact_on_comments_from: {list}\n"),
        )
    };
    let (c, f) = check("[jane.doe, \"review-app[bot]\"]");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(
        c.unwrap().act_on_comments_from,
        ["jane.doe", "review-app[bot]"]
    );
    let f = check("[jane, acme/web-team]").1;
    has_message(&f, "act-on-comments-from", "acme/web-team");
    assert_eq!(f.len(), 1, "{f:?}");
}

#[test]
fn pull_request_labels_are_a_list_of_names() {
    let check = |list: &str| {
        validate::validate_project_config(
            "repo.yaml",
            &format!("base_branch: main\npr_labels: {list}\n"),
        )
    };
    let (c, f) = check("[automated, needs review, \"type::bug\"]");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(
        c.unwrap().pr_labels,
        ["automated", "needs review", "type::bug"]
    );
    let f = check("[automated, \"bug, ui\"]").1;
    has_message(&f, "pr-labels", "bug, ui");
    assert_eq!(f.len(), 1, "{f:?}");
}

#[test]
fn pull_request_assignees_are_a_list_of_usernames() {
    let check = |list: &str| {
        validate::validate_project_config(
            "repo.yaml",
            &format!("base_branch: main\npr_assignees: {list}\n"),
        )
    };
    for (given, kept) in [
        ("[\"@me\", jane.doe]", Some(vec!["@me", "jane.doe"])),
        // Nobody isn't the same as not set, which is the person.
        ("[]", Some(vec![])),
        ("null", None),
    ] {
        let (c, f) = check(given);
        assert!(f.is_empty(), "{f:?}");
        let c = c.unwrap().pr_assignees;
        assert_eq!(
            c.as_ref().map(|l| l.iter().map(String::as_str).collect()),
            kept
        );
    }
    let f = check("[jane, acme/web-team]").1;
    has_message(&f, "pr-assignees", "acme/web-team");
    assert_eq!(f.len(), 1, "{f:?}");
}

#[test]
fn setup_secrets_are_names_the_tests_never_get() {
    let check = |rest: &str| {
        validate::validate_project_config("repo.yaml", &format!("base_branch: main\n{rest}"))
    };
    let (c, f) = check("setup_secrets: [NPM_TOKEN]\n");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(c.unwrap().setup_secrets, ["NPM_TOKEN"]);
    let f = check("setup_secrets: [npm-made-up-value, PATH]\n").1;
    has_message(&f, "setup-secrets", "isn't a secret name");
    has_message(&f, "setup-secrets", "`PATH`");
    assert_eq!(f.len(), 2, "{f:?}");
    assert!(
        !format!("{f:?}").contains("npm-made-up-value"),
        "what may be the value isn't said back: {f:?}"
    );
    let f = check("setup_secrets: [NPM_TOKEN]\nverify: { env: [NPM_TOKEN] }\n").1;
    has_message(&f, "setup-secrets", "take it out of `verify.env`");
    assert_eq!(f.len(), 1, "{f:?}");
}

#[test]
fn secret_patterns_are_named_regular_expressions() {
    let check = |patterns: &str| {
        validate::validate_project_config(
            "repo.yaml",
            &format!("base_branch: main\nsecret_patterns:\n{patterns}"),
        )
    };
    let (c, f) =
        check("  acme-token: 'acme_[a-z0-9]{32}'\n  internal-host: '(?i)\\.corp\\.example\\b'\n");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(
        c.unwrap().secret_patterns["internal-host"],
        r"(?i)\.corp\.example\b"
    );
    let f = check("  Acme: 'acme_[a-z0-9]{32}'\n  broken: '['\n  wide: '.*'\n").1;
    has_message(&f, "secret-patterns", "`Acme`");
    has_message(&f, "secret-patterns", "`broken`");
    has_message(&f, "secret-patterns", "`wide`");
    assert_eq!(f.len(), 3, "{f:?}");
    // Not the last one of two, as a YAML reader would have it.
    let f = check("  acme: 'one-[0-9]{8}'\n  acme: 'two-[0-9]{8}'\n").1;
    has_message(&f, "project-parse", "`acme` twice");
    // The setting with nothing under it.
    assert!(check("").1.is_empty());
}

#[test]
fn a_pull_request_title_format_has_the_items_title_and_known_placeholders() {
    let check = |format: &str| {
        validate::validate_project_config(
            "repo.yaml",
            &format!("base_branch: main\npr_title: {format}\n"),
        )
    };
    let (c, f) = check("\"feat: {title} ({ticket})\"");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(
        c.unwrap().pr_title.as_deref(),
        Some("feat: {title} ({ticket})")
    );
    // `eom init` writes null: today's titles.
    let (c, f) = check("null");
    assert!(f.is_empty(), "{f:?}");
    assert_eq!(c.unwrap().pr_title, None);
    has_message(&check("\"{type}: {title}\"").1, "pr-title", "{ticket}");
    has_message(&check("'feat: add'").1, "pr-title", "leaves out {title}");
    // Without quotes, the colon makes it no YAML text.
    has(&check("feat: {title}").1, "project-parse", None);
}

#[test]
fn agent_extras_name_real_skills_and_servers() {
    let check = |src: &str| validate::validate_project_config("repo.yaml", src);
    let (c, f) = check(
        "base_branch: main\nagents:\n  implementer:\n    skills: [rust-style, engineering:code-review]\n    mcp_servers: [context7]\n  reviewer:\n    mcp_servers: [plugin_engineering_github]\n",
    );
    assert!(f.is_empty(), "{f:?}");
    let c = c.unwrap();
    assert_eq!(c.agents["implementer"].skills.len(), 2);
    assert_eq!(
        c.agents["reviewer"].mcp_servers,
        ["plugin_engineering_github"]
    );
    for bad in [
        "agents:\n  implementer:\n    skills: ['has space']\n",
        "agents:\n  implementer:\n    mcp_servers: [eom]\n",
        "agents:\n  implementer:\n    mcp_servers: [a.b]\n",
        "agents:\n  implementer:\n    skills: [x, x]\n",
        "agents:\n  Implementer:\n    skills: [x]\n",
    ] {
        has(
            &check(&format!("base_branch: main\n{bad}")).1,
            "agent-extras",
            None,
        );
    }
    // An unknown key under a role is a parse error, not ignored.
    has(
        &check("base_branch: main\nagents:\n  implementer:\n    tools: [x]\n").1,
        "project-parse",
        None,
    );
    let f = check("base_branch: main\nagents:\n  tester:\n    skills: [x]\n").1;
    has(&f, "agent-extras-role", None);
    assert!(
        f.iter().all(|x| x.severity == validate::Severity::Warning),
        "only a warning: {f:?}"
    );
}

fn write_eom_dir(root: &std::path::Path) -> std::path::PathBuf {
    let eom = root.join("eom");
    std::fs::create_dir_all(eom.join("pipelines")).unwrap();
    std::fs::create_dir_all(eom.join("actions")).unwrap();
    std::fs::write(
        eom.join("project.yaml"),
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\ntest_cmd: cargo test\n",
    )
    .unwrap();
    std::fs::write(eom.join("pipelines/delivery.yaml"), templates::DELIVERY).unwrap();
    eom
}

#[test]
fn project_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let eom = write_eom_dir(tmp.path());
    let r = validate::validate_project_dir(&eom, tmp.path());
    clean(&r.findings);

    // Project actions override the built-in ones and are checked too.
    std::fs::write(
        eom.join("actions/review.yaml"),
        "name: review\nresults: []\n",
    )
    .unwrap();
    let r = validate::validate_project_dir(&eom, tmp.path());
    assert!(
        r.has_code("action-parse") || r.has_code("action-results"),
        "{}",
        show(&r.findings)
    );
    std::fs::remove_file(eom.join("actions/review.yaml")).unwrap();

    std::fs::write(
        eom.join("project.yaml"),
        "project_id: p_abcdefgh\nkey_prefix: EOM\nbase_branch: main\ntest_cmd: cargo test\ndefault_pipeline: minimal\n",
    )
    .unwrap();
    assert!(validate::validate_project_dir(&eom, tmp.path()).has_code("default-pipeline"));

    std::fs::remove_file(eom.join("pipelines/delivery.yaml")).unwrap();
    assert!(validate::validate_project_dir(&eom, tmp.path()).has_code("no-pipelines"));

    std::fs::remove_file(eom.join("project.yaml")).unwrap();
    assert!(validate::validate_project_dir(&eom, tmp.path()).has_code("project-missing"));
}

#[test]
fn unreadable_files_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let eom = write_eom_dir(tmp.path());
    // A file that isn't text can't be read as a pipeline.
    std::fs::write(eom.join("pipelines/broken.yaml"), [0xff, 0xfe, 0x00]).unwrap();
    let r = validate::validate_project_dir(&eom, tmp.path());
    assert!(r.has_code("unreadable"), "{}", show(&r.findings));
}

// ------------------------------------------------------------ custom scripts

fn manifest(src: &str) -> custom::Manifest {
    custom::Manifest::parse(src).unwrap()
}

/// minimal.yaml with a custom `lint` step between worktree and implement.
fn with_lint() -> Value {
    let mut v = minimal();
    let lint: Value = doc(
        "id: lint\nkind: script\nrun: lint\nroutes:\n  clean: implement\n  dirty: implement\n  failed: needs-attention\n",
    );
    steps(&mut v).insert(1, lint);
    route(&mut v, "worktree", "created", "lint");
    v
}

#[test]
fn a_step_can_run_a_custom_script_with_a_manifest() {
    let scripts = BTreeMap::from([("lint".to_string(), manifest("results: [clean, dirty]\n"))]);
    let v = with_lint();
    let f = check_scripts(&v, &scripts);
    assert!(
        !f.iter().any(|f| f.severity == Severity::Error),
        "{}",
        show(&f)
    );

    // Without its manifest the step names the missing file.
    has_message(&check(&v), "unknown-script", "eom/scripts/lint.yaml");

    // Every result the manifest declares must be routed.
    let mut v = with_lint();
    unroute(&mut v, "lint", "dirty");
    has_message(&check_scripts(&v, &scripts), "unrouted-result", "dirty");

    // A watch script can't run as a script step, nor the other way round.
    let watch = BTreeMap::from([(
        "lint".to_string(),
        manifest("use: watch\nresults: [clean, dirty]\n"),
    )]);
    has(
        &check_scripts(&with_lint(), &watch),
        "script-kind-mismatch",
        Some("lint"),
    );
}

#[test]
fn a_custom_watch_scripts_outside_text_goes_to_a_planner() {
    let scripts = BTreeMap::from([(
        "ticket".to_string(),
        manifest("use: watch\nresults: [commented, closed]\noutside_text_results: [commented]\n"),
    )]);
    let mut v = delivery();
    set(&mut v, "watch-pr", "run", "ticket".into());
    let routes = routes(&mut v, "watch-pr");
    routes.clear();
    for (r, t) in [
        ("commented", "needs-attention"),
        ("closed", "done"),
        ("failed", "needs-attention"),
        ("timed_out", "needs-attention"),
    ] {
        routes.insert(r.into(), t.into());
    }
    has(
        &check_scripts(&v, &scripts),
        "outside-text-to-person",
        Some("watch-pr"),
    );
}

#[test]
fn script_manifests_are_checked_with_their_program() {
    let dir = tempfile::tempdir().unwrap();
    let scripts = dir.path().join("eom").join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let run = |name: &str, manifest: &str, program: Option<&str>| -> Vec<Finding> {
        let path = scripts.join(format!("{name}.yaml"));
        std::fs::write(&path, manifest).unwrap();
        let prog = scripts.join(name);
        let _ = std::fs::remove_file(&prog);
        if let Some(p) = program {
            std::fs::write(&prog, p).unwrap();
        }
        validate::validate_script_manifest(&path, "m.yaml", manifest)
    };
    assert!(run("ok", "results: [done]\n", Some("#!/bin/sh\n")).is_empty());
    has(&run("a", "results: [done]\n", None), "script-program", None);
    has(
        &run("b", "results: [done]\n", Some("echo hi\n")),
        "script-program",
        None,
    );
    has(
        &run("c", "results: []\n", Some("#!/bin/sh\n")),
        "script-results",
        None,
    );
    has(
        &run("d", "results: [waiting]\n", Some("#!/bin/sh\n")),
        "reserved-result",
        None,
    );
    has(
        &run("e", "results: [Done]\n", Some("#!/bin/sh\n")),
        "bad-result-name",
        None,
    );
    has(
        &run(
            "f",
            "results: [done]\noutside_text_results: [other]\n",
            Some("#!/bin/sh\n"),
        ),
        "script-outside-text",
        None,
    );
    has(
        &run(
            "g",
            "results: [done]\ntime_limit: soon\n",
            Some("#!/bin/sh\n"),
        ),
        "bad-duration",
        None,
    );
    has(
        &run(
            "h",
            "results: [done]\nsecrets: [token]\n",
            Some("#!/bin/sh\n"),
        ),
        "script-secret",
        None,
    );
    has(
        &run(
            "i",
            "results: [done]\nneeds: [\"a b\"]\n",
            Some("#!/bin/sh\n"),
        ),
        "script-needs",
        None,
    );
    has(
        &run("j", "results: [done]\napprove: yes\n", Some("#!/bin/sh\n")),
        "script-parse",
        None,
    );
    has(
        &run("Bad", "results: [done]\n", Some("#!/bin/sh\n")),
        "script-name",
        None,
    );
}

// ------------------------------------------------------------------ group steps

/// The shipped delivery pipeline with its review done by a group of `members`.
fn grouped(members: &str) -> Value {
    let mut v = delivery();
    for field in ["role", "action", "isolation"] {
        unset(&mut v, "review", field);
    }
    set(&mut v, "review", "kind", "group".into());
    set(&mut v, "review", "members", doc(members));
    v
}

const TWO: &str = "[{ id: general, role: reviewer, action: review }, { id: security, role: reviewer, action: review, instructions: Security only. }]";

/// The shipped actions and one that answers `clear` or `risky`.
fn with_triage() -> BTreeMap<String, Action> {
    let mut a = actions::builtin();
    let triage = Action::parse(
        "name: triage\nresults: [clear, risky]\nbrief: Look.\nschema: { type: object, required: [result], properties: { result: { enum: [clear, risky] } } }\n",
    )
    .unwrap();
    a.insert("triage".into(), triage);
    a
}

#[test]
fn a_review_group_is_clean_with_the_routes_a_review_had() {
    clean(&check(&grouped(TWO)));
}

#[test]
fn a_groups_results_must_be_routed() {
    for r in [
        "approved",
        "changes_requested",
        "needs_input",
        "attempts_exhausted",
    ] {
        let mut v = grouped(TWO);
        unroute(&mut v, "review", r);
        has(&check(&v), "unrouted-result", Some("review"));
    }
    let mut v = grouped(TWO);
    unroute(&mut v, "review", "cycles_exhausted");
    has(&check(&v), "backward-needs-cycles", Some("review"));
    let mut v = grouped(TWO);
    route(&mut v, "review", "verify_failed", "implement");
    has(&check(&v), "unknown-result", Some("review"));
}

#[test]
fn a_group_needs_members_of_its_own_kind() {
    let mut v = grouped(TWO);
    unset(&mut v, "review", "members");
    has(&check(&v), "missing-field", Some("review"));
    let mut v = grouped(TWO);
    set(&mut v, "review", "role", "reviewer".into());
    has(&check(&v), "field-not-for-kind", Some("review"));
    let mut v = delivery();
    set(&mut v, "review", "members", doc(TWO));
    has(&check(&v), "field-not-for-kind", Some("review"));
    for (members, code, says) in [
        (
            "[{ id: a, role: reviewer, action: review }]",
            "group-size",
            "2 to 8",
        ),
        (
            "[{ id: a, role: reviewer, action: review }, { id: a, role: reviewer, action: review }]",
            "duplicate-member",
            "`a`",
        ),
        (
            "[{ id: A b, role: reviewer, action: review }, { id: a, role: reviewer, action: review }]",
            "bad-member-id",
            "`A b`",
        ),
        (
            "[{ id: b, action: review }, { id: a, role: reviewer, action: review }]",
            "missing-field",
            "`role`",
        ),
        (
            "[{ id: b, role: reviewer }, { id: a, role: reviewer, action: review }]",
            "missing-field",
            "`action`",
        ),
        (
            "[{ id: b, role: tester, action: review }, { id: a, role: reviewer, action: review }]",
            "unknown-role",
            "`tester`",
        ),
        (
            "[{ id: b, role: reviewer, action: nope }, { id: a, role: reviewer, action: review }]",
            "unknown-action",
            "`nope`",
        ),
        (
            "[{ id: b, role: implementer, action: review }, { id: a, role: reviewer, action: review }]",
            "group-role",
            "only read",
        ),
        (
            "[{ id: b, role: driver, action: review }, { id: a, role: reviewer, action: review }]",
            "group-role",
            "driver",
        ),
        (
            "[{ id: b, role: planner, action: plan }, { id: a, role: reviewer, action: review }]",
            "group-plan",
            "`planned`",
        ),
    ] {
        has_message(&check(&grouped(members)), code, says);
    }
    let nine: Vec<String> = (0..9)
        .map(|i| format!("{{ id: m{i}, role: reviewer, action: review }}"))
        .collect();
    has(
        &check(&grouped(&format!("[{}]", nine.join(", ")))),
        "group-size",
        Some("review"),
    );
}

#[test]
fn a_group_whose_results_differ_says_which_wins() {
    let actions = with_triage();
    let members =
        "[{ id: a, role: reviewer, action: triage }, { id: b, role: planner, action: review }]";
    let with = |precedence: Option<&str>| {
        let mut v = grouped(members);
        route(&mut v, "review", "clear", "sync");
        route(&mut v, "review", "risky", "needs-attention");
        if let Some(p) = precedence {
            set(&mut v, "review", "precedence", doc(p));
        }
        check_with(&v, &actions, None)
    };
    has_message(&with(None), "group-precedence", "which wins");
    clean(&with(Some("[risky, changes_requested, clear, approved]")));
    for (p, says) in [
        ("[risky, changes_requested, approved, clear]", "comes last"),
        ("[risky, changes_requested, approved]", "leaves out `clear`"),
        (
            "[risky, risky, changes_requested, clear, approved]",
            "twice",
        ),
        (
            "[nope, risky, changes_requested, clear, approved]",
            "no member can answer",
        ),
    ] {
        has_message(&with(Some(p)), "group-precedence", says);
    }
}

#[test]
fn a_group_takes_the_projects_own_roles_that_edit_nothing() {
    let with = |access: &str| {
        let mut roles = eom::roles::Roles::new();
        let role = format!(
            "name: security\ndescription: Security.\naccess: {access}\ninstructions: Look.\n"
        );
        roles.insert("security".into(), eom::roles::Role::parse(&role).unwrap());
        let mut v = grouped(
            "[{ id: general, role: reviewer, action: review }, { id: security, role: security, action: review }]",
        );
        // Outside text straight to the group, to see who may read it first.
        route(&mut v, "watch-pr", "others_commented", "review");
        let src = serde_yaml_ng::to_string(&v).unwrap();
        let ctx = Context {
            actions: &actions::builtin(),
            project: None,
            scripts: &BTreeMap::new(),
            roles: &roles,
        };
        validate::validate_pipeline("test.yaml", &src, &ctx)
    };
    clean(&with("read"));
    has(&with("run"), "outside-text-role", Some("watch-pr"));
    lacks(&with("run"), "group-role");
    has(&with("edit"), "group-role", Some("review"));
}
