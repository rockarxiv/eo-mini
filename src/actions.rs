//! Actions: the brief a worker gets and the answer it must send (plan §5).
//!
//! An action lives in `eom/actions/<name>.yaml`. EO Mini ships defaults, and a
//! project's own file overrides the shipped one of the same name.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::templates;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// The results the answer maps to, through `result_field`.
    pub results: Vec<String>,
    /// The answer field that holds the result.
    #[serde(default = "default_result_field")]
    pub result_field: String,
    /// The kinds of entry ("why you're here") this action's brief handles.
    #[serde(default)]
    pub handles: Vec<String>,
    /// The brief template.
    pub brief: String,
    /// The JSON schema of the answer.
    pub schema: serde_json::Value,
}

fn default_result_field() -> String {
    "result".to_string()
}

/// The kinds of entry the router records (plan §5, "Why an item is here").
pub const ENTRY_KINDS: &[&str] = &[
    "first_run",         // the item's first step
    "handoff",           // the step before finished and sent it on
    "answer",            // the person answered a worker's question
    "rework",            // the person asked for rework, with instructions
    "retry",             // the person asked to try the failed step again
    "verify_failed",     // EO Mini's checks failed on the commit
    "changes_requested", // a reviewer asked for changes
    "conflict",          // a merge left conflict markers
    "review_changed",    // sync changed the diff a reviewer approved
    "checks_failed",     // CI failed on the pull request
    "approved_plan",     // the person approved a planner's plan
    "plan_approved",     // the person approved the driver's plan for the item
    "plan_changes",      // the person asked for changes to the driver's plan
    "secret_finding",    // a scan found something that looks like a secret
    "pr_comments",       // new pull request comments
    "publish_blocked",   // publish found a secret or a large file before pushing
    "script_text",       // a project script reported text from outside the project
];

/// The placeholders a brief template may use.
pub const PLACEHOLDERS: &[&str] = &[
    "item.key",
    "item.title",
    "item.body",
    "item.fields",
    "workdir",
    "base_branch",
    "base_commit",
    "last_verified_commit",
    "review_range",
    "entry",
    "history",
    "leftovers",
    "test_cmd",
    "untrusted",
    "plan",
];

impl Action {
    pub fn parse(src: &str) -> Result<Action, serde_yaml_ng::Error> {
        serde_yaml_ng::from_str(src)
    }
}

/// The `{{ name }}` placeholders in a brief, in order, with repeats.
pub fn placeholders(brief: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = brief;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                out.push(after[..end].trim().to_string());
                rest = &after[end + 2..];
            }
            None => {
                out.push(after.trim().to_string());
                break;
            }
        }
    }
    out
}

/// The shipped actions, by name.
pub fn builtin() -> BTreeMap<String, Action> {
    templates::ACTIONS
        .iter()
        .map(|(_, src)| {
            let a = Action::parse(src).expect("a shipped action doesn't parse");
            (a.name.clone(), a)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_placeholders() {
        assert_eq!(
            placeholders("a {{item.key}} b {{ workdir }} {{oops"),
            vec!["item.key", "workdir", "oops"]
        );
    }

    #[test]
    fn builtins_parse() {
        let b = builtin();
        assert!(b.contains_key("implement"));
        assert!(b.contains_key("review"));
        assert!(b.contains_key("plan_comment_response"));
        assert!(b.contains_key("plan"));
    }
}
