//! The reference an agent reads without EO Mini's repository: `eom reference`
//! and the MCP `guide` topics `reference` and `shipped-scripts`.
//!
//! The pipeline and script formats come from `docs/pipelines.md` and
//! `docs/scripts.md`, built in. The shipped scripts' part is made from
//! [`scripts::SHIPPED`], the manifests `eom validate` routes by, and the
//! meanings below, so a new script or result can't go undocumented: a test
//! fails until it has a line here.

use serde_json::{Value, json};

use crate::scripts::{self, Manifest, Use};

pub const PIPELINES_DOC: &str = include_str!("../docs/pipelines.md");
pub const SCRIPTS_DOC: &str = include_str!("../docs/scripts.md");

/// What each shipped script's result means, one line each: the script, the
/// version (0 for every version without a line of its own), the result, and
/// when it happens.
pub static RESULT_MEANINGS: &[(&str, u32, &str, &str)] = &[
    (
        "worktree",
        0,
        "created",
        "the item's worktree and branch exist (made now, or kept from an earlier run) and the setup command passed",
    ),
    (
        "cleanup",
        0,
        "done",
        "the item's work is archived under refs/eom/archive and the worktree (and branch, if listed) removed",
    ),
    (
        "verify",
        0,
        "verified",
        "the worktree is committed with the worker's message and every check passed on that commit",
    ),
    (
        "verify",
        0,
        "verify_failed",
        "a check failed on the commit; the entry says which, and the item goes where the step routes `verify_failed`",
    ),
    (
        "sync",
        0,
        "synced",
        "the PR branch's new commits and the base branch are merged in (or there was nothing new), with no conflict",
    ),
    (
        "sync",
        0,
        "conflict",
        "a merge stopped on conflicts; it is left in progress in the worktree for an implementer to resolve the markers",
    ),
    (
        "sync",
        0,
        "review_changed",
        "the merge changed the item's diff that a reviewer approved, so it needs reviewing again",
    ),
    (
        "publish",
        1,
        "opened",
        "pushed, and opened a draft PR (a regular one where the repository doesn't allow drafts)",
    ),
    ("publish", 2, "opened", "pushed, and opened a draft PR"),
    (
        "publish",
        3,
        "opened",
        "pushed, and opened a regular PR, ready for review, since the branch never had one",
    ),
    (
        "publish",
        0,
        "opened_regular",
        "pushed, and opened a regular PR where drafts aren't allowed, because the project or the person said that's fine",
    ),
    (
        "publish",
        0,
        "drafts_unsupported",
        "pushed, but opened no PR: the repository doesn't allow drafts and nobody said a regular PR is fine",
    ),
    (
        "publish",
        0,
        "pushed_draft",
        "pushed new verified work to the item's PR, which is a draft on its forge",
    ),
    (
        "publish",
        0,
        "unchanged_draft",
        "nothing new to push, and the item's PR is a draft on its forge",
    ),
    (
        "publish",
        0,
        "pushed",
        "pushed new verified work to the item's open PR",
    ),
    (
        "publish",
        0,
        "unchanged",
        "nothing new to push; the item's PR is open (approved replies may still be pending)",
    ),
    (
        "publish",
        0,
        "remote_changed",
        "someone else pushed to the PR branch; nothing was pushed, and sync should merge their commits first",
    ),
    (
        "publish",
        0,
        "pr_merged",
        "the PR is merged and already holds the last verified commit",
    ),
    (
        "publish",
        0,
        "pr_merged_unpushed",
        "the PR was merged while newer verified work waited to be pushed; the person decides",
    ),
    (
        "publish",
        0,
        "pr_closed",
        "the PR was closed without merging; nothing was pushed, and EO Mini never reopens or replaces it on its own",
    ),
    (
        "publish",
        0,
        "blocked",
        "the scan found something that looks like a secret, or a file over the size limit, in what would be pushed; nothing was pushed",
    ),
    (
        "request-reviewers",
        0,
        "requested",
        "GitHub was asked for a review by the reviewers the person chose for this item, or else for its repository",
    ),
    (
        "request-reviewers",
        0,
        "none",
        "the person chose no reviewers for this item, or else for its repository (or only the PR's own author), so nobody was asked",
    ),
    (
        "request-reviewers",
        0,
        "ask",
        "the person was never asked who reviews this repository's PRs; route it to a person step that asks",
    ),
    ("ready-pr", 0, "done", "the PR is marked ready for review"),
    (
        "reply-pr",
        0,
        "replied",
        "the approved plan's pending replies are posted on the PR",
    ),
    (
        "reply-pr",
        0,
        "nothing_pending",
        "no approved replies were waiting; nothing was posted",
    ),
    (
        "reply-pr",
        0,
        "blocked",
        "a reply looks like it holds a secret, so none was posted; the person edits, drops or allows it",
    ),
    ("reopen-pr", 0, "done", "the closed PR is open again"),
    (
        "pr-state",
        0,
        "checked",
        "the PR's state is read, so the person step offers only the choices that fit it",
    ),
    (
        "watch-pr",
        0,
        "merged",
        "the PR merged and holds the last verified commit",
    ),
    (
        "watch-pr",
        0,
        "merged_unpushed",
        "the PR merged while newer verified work waited to be pushed",
    ),
    ("watch-pr", 0, "closed", "the PR was closed without merging"),
    (
        "watch-pr",
        0,
        "conflict",
        "GitHub says the PR conflicts with its base branch",
    ),
    (
        "watch-pr",
        0,
        "checks_failed",
        "a check on the PR's head commit failed (on GitHub a check run or a commit status, on GitLab a job or a commit status; reported once per head commit, and again after the person decides)",
    ),
    (
        "watch-pr",
        0,
        "changes_requested",
        "a reviewer requested changes; carries their comments, which are other people's text, and the messages before each in its review thread",
    ),
    (
        "watch-pr",
        0,
        "author_commented",
        "the person (the account `gh` is signed in as) commented on the PR; carries the comments, and the messages before each in its review thread",
    ),
    (
        "watch-pr",
        0,
        "others_commented",
        "someone who can push to the repository, or whom its `act_on_comments_from` names, commented; carries their comments, which are other people's text, and the messages before each in its review thread",
    ),
    (
        "watch-pr",
        2,
        "checks_passed",
        "every check on the PR's head commit finished and none failed; a commit status still pending counts as not finished (or the repository has no checks, seen on two looks); reported once per PR, so reviewers can be asked once CI is in, and once more when the person names further reviewers for the item after that",
    ),
];

/// What `failed` means for any script.
pub const FAILED_MEANING: &str =
    "the script crashed, timed out, a tool it needs was missing, or its answer didn't count";

/// What `result` of `name@version` means, if documented.
pub fn meaning(name: &str, version: u32, result: &str) -> Option<&'static str> {
    let find = |v: u32| {
        RESULT_MEANINGS
            .iter()
            .find(|(n, ver, r, _)| *n == name && *ver == v && *r == result)
            .map(|(_, _, _, m)| *m)
    };
    find(version).or_else(|| find(0))
}

fn used_as(m: &Manifest) -> &'static str {
    match m.used_as {
        Use::Step => "run by a script step",
        Use::Watch => "run by a watch step",
        Use::Cleanup => "EO Mini's own, run for a done step's `cleanup:`; never named in `run:`",
        Use::Verify => {
            "EO Mini's own, run on submit for a step with `verify:`; never named in a pipeline"
        }
        Use::Check => {
            "EO Mini's own, run while an item waits at a person step; never named in a pipeline"
        }
    }
}

fn latest(name: &str) -> u32 {
    scripts::shipped_versions(name)
        .into_iter()
        .max()
        .unwrap_or_default()
}

/// One script's entry in the catalogue: its name, where it runs, its summary
/// and each result with its meaning.
pub fn script_text(m: &Manifest) -> String {
    let newest = latest(m.name);
    let older = if m.version < newest {
        format!("; older: items that started on it keep it, new pipelines use @{newest}")
    } else {
        String::new()
    };
    let mut out = format!(
        "eom:{}@{} ({}{older})\n  {}\n",
        m.name,
        m.version,
        used_as(m),
        m.summary
    );
    for r in m.results {
        let text = meaning(m.name, m.version, r).unwrap_or("(undocumented)");
        let outside = if m.outside_text_results.contains(r) {
            " Must go to a planner step first."
        } else {
            ""
        };
        out.push_str(&format!("  - {r}: {text}.{outside}\n"));
    }
    if m.used_as == Use::Watch {
        out.push_str(
            "  Each check answers at most one result, the first that applies in this order.\n",
        );
        out.push_str(
            "  - waiting: nothing new; never routed, the watch checks again after `every`.\n",
        );
    }
    out.push_str(&format!("  - failed: {FAILED_MEANING}.\n"));
    out
}

/// The shipped scripts called `only` (`publish`, `eom:publish@3`: every
/// version), or all of them.
fn selected(only: Option<&str>) -> impl Iterator<Item = &'static Manifest> {
    let only = only.map(|s| {
        let s = s.trim().trim_start_matches("eom:");
        s.split_once('@').map_or(s, |(n, _)| n).to_string()
    });
    scripts::SHIPPED
        .iter()
        .filter(move |m| only.as_deref().is_none_or(|o| o == m.name))
}

/// Every shipped script (or only those called `only`), with its results.
pub fn scripts_text(only: Option<&str>) -> String {
    selected(only)
        .map(script_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The same, as data.
pub fn scripts_json(only: Option<&str>) -> Value {
    Value::Array(
        selected(only)
            .map(|m| {
                json!({
                    "run": format!("eom:{}@{}", m.name, m.version),
                    "use": m.used_as,
                    "latest": m.version == latest(m.name),
                    "summary": m.summary,
                    "results": m.results.iter().map(|r| json!({
                        "result": r,
                        "meaning": meaning(m.name, m.version, r),
                        "outside_text": m.outside_text_results.contains(r),
                    })).collect::<Vec<_>>(),
                    "safe_to_repeat": m.safe_to_repeat,
                    "time_limit_secs": m.time_limit_secs,
                    "needs": m.needs,
                })
            })
            .collect(),
    )
}

/// The whole reference: the pipeline format and every check, the shipped
/// scripts with their results, and the project script contract.
pub fn full() -> String {
    format!(
        "{}\n## Shipped scripts and their results\n\nEvery script this eom carries, by the `run:` that names it. A step routes each result listed, plus `failed`; `eom validate` says which are missing.\n\n```text\n{}```\n\n{}",
        PIPELINES_DOC.trim_end(),
        scripts_text(None),
        SCRIPTS_DOC.trim_end()
    ) + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline;

    #[test]
    fn every_shipped_result_has_a_meaning() {
        for m in scripts::SHIPPED {
            for r in m.results {
                assert!(
                    meaning(m.name, m.version, r).is_some(),
                    "eom:{}@{}'s `{r}` needs a line in RESULT_MEANINGS",
                    m.name,
                    m.version
                );
            }
        }
    }

    #[test]
    fn every_meaning_is_for_a_shipped_result() {
        for (name, version, result, _) in RESULT_MEANINGS {
            let used = scripts::SHIPPED.iter().any(|m| {
                m.name == *name
                    && (*version == 0 || m.version == *version)
                    && m.results.contains(result)
            });
            assert!(used, "{name}@{version} has no result `{result}`");
        }
    }

    #[test]
    fn the_reference_lists_every_script_and_cites_nothing_it_lacks() {
        let text = full();
        for m in scripts::SHIPPED {
            assert!(text.contains(&format!("eom:{}@{}", m.name, m.version)));
        }
        assert!(!text.contains("(undocumented)"));
        for gone in ["§", "plan.md", "](", "phase "] {
            assert!(!text.contains(gone), "the reference cites `{gone}`");
        }
    }

    #[test]
    fn the_reference_names_every_field_check_result_and_placeholder() {
        let text = full();
        let kinds = [
            pipeline::Kind::Agent,
            pipeline::Kind::Script,
            pipeline::Kind::Watch,
            pipeline::Kind::Person,
            pipeline::Kind::Done,
        ];
        let mut names: Vec<&str> = vec!["name", "max_cycles", "agent_tries", "steps", "id", "kind"];
        names.extend(pipeline::Kind::ALL);
        names.extend(kinds.iter().flat_map(|k| k.fields().iter().copied()));
        names.extend(pipeline::VERIFY_CHECKS);
        names.extend(pipeline::ROLES);
        names.extend(pipeline::CLEANUPS);
        names.extend(pipeline::OUTCOMES);
        names.extend(pipeline::SYSTEM_RESULTS);
        names.extend(pipeline::RETRY_STYLE_RESULTS);
        names.extend(crate::actions::ENTRY_KINDS);
        names.extend(crate::roles::FIELDS);
        names.extend(crate::roles::Access::ALL);
        names.push(pipeline::RETURN);
        for n in names {
            assert!(
                text.contains(&format!("`{n}`")),
                "the reference never names `{n}`"
            );
        }
        for p in crate::actions::PLACEHOLDERS {
            assert!(text.contains(&format!("{{{{{p}}}}}")), "{{{{{p}}}}}");
        }
    }

    #[test]
    fn the_reference_lists_every_validate_code() {
        let root = env!("CARGO_MANIFEST_DIR");
        let text = full();
        let mut seen = 0;
        for file in ["src/validate.rs", "src/custom.rs"] {
            let src = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
            for code in codes_in(&src) {
                seen += 1;
                assert!(
                    text.contains(&format!("`{code}`")),
                    "{file} reports `{code}`, which the reference doesn't list"
                );
            }
        }
        assert!(
            seen > 50,
            "found only {seen} codes; has the call shape changed?"
        );
    }

    /// The finding codes a source file passes to `error`/`warn`: the string
    /// literal right after the call's first argument.
    fn codes_in(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for call in ["error(", "warn("] {
            for (at, _) in src.match_indices(call) {
                let rest = &src[at + call.len()..];
                let Some(comma) = rest.find(',') else {
                    continue;
                };
                let rest = rest[comma + 1..].trim_start();
                let Some(rest) = rest.strip_prefix('"') else {
                    continue;
                };
                let Some(end) = rest.find('"') else { continue };
                let code = &rest[..end];
                if !code.is_empty()
                    && code
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && !out.iter().any(|c| c == code)
                {
                    out.push(code.to_string());
                }
            }
        }
        out
    }

    #[test]
    fn finds_codes() {
        let src = "out.error(step, \"unknown-kind\", x);\n out.warn(\n  None,\n  \"unreachable-step\",\n)";
        assert_eq!(codes_in(src), vec!["unknown-kind", "unreachable-step"]);
    }
}
