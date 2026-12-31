//! The scripts EO Mini ships, by name and version (plan §10).
//!
//! Each version is frozen: a manifest that declares its results, whether it's
//! safe to repeat, and its time limit. Slice 1 needs the manifests (so `eom
//! validate` can check routes); the scripts themselves arrive with later slices.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Use {
    /// Runs as a `script` step.
    Step,
    /// Runs as a `watch` step.
    Watch,
    /// Runs from a `done` step's `cleanup:` list.
    Cleanup,
    /// Runs on `submit` for an agent step with `verify:`; never named in a pipeline.
    Verify,
    /// Reads the PR's state while an item waits at a person step; never
    /// named in a pipeline.
    Check,
}

#[derive(Debug, Clone, Serialize)]
pub struct Manifest {
    pub name: &'static str,
    pub version: u32,
    #[serde(rename = "use")]
    pub used_as: Use,
    pub summary: &'static str,
    /// Results the script can answer (besides `failed`, which any script can).
    pub results: &'static [&'static str],
    /// Results that carry other people's text (PR comments). These must reach a
    /// worker's plan before any person step (plan §4).
    pub outside_text_results: &'static [&'static str],
    pub safe_to_repeat: bool,
    pub time_limit_secs: u64,
    /// Programs it needs on `PATH`.
    pub needs: &'static [&'static str],
    /// Secrets from the secret store it gets when it runs (plan §4). Left out
    /// of the manifest's JSON when empty, so older snapshots keep their hash.
    #[serde(skip_serializing_if = "no_secrets")]
    pub secrets: &'static [&'static str],
    /// The slice that makes it runnable.
    pub runnable_from: &'static str,
}

fn no_secrets(s: &&'static [&'static str]) -> bool {
    s.is_empty()
}

pub static SHIPPED: &[Manifest] = &[
    Manifest {
        name: "worktree",
        version: 1,
        used_as: Use::Step,
        summary: "Creates or reuses the item's worktree and branch, then runs the setup command.",
        results: &["created"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 1800,
        needs: &["git"],
        secrets: &[],
        runnable_from: "slice 2",
    },
    Manifest {
        name: "cleanup",
        version: 1,
        used_as: Use::Cleanup,
        summary: "Archives the item's work under refs/eom/archive, then removes its worktree or branch.",
        results: &["done"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 300,
        needs: &["git"],
        secrets: &[],
        runnable_from: "slice 2",
    },
    Manifest {
        name: "verify",
        version: 1,
        used_as: Use::Verify,
        summary: "Commits the worktree with the worker's message, then runs the step's checks on that commit in the verify checkout.",
        results: &["verified", "verify_failed"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 3600,
        needs: &["git", "sh"],
        secrets: &[],
        runnable_from: "slice 4",
    },
    Manifest {
        name: "sync",
        version: 1,
        used_as: Use::Step,
        summary: "Fetches, then merges the PR branch's new commits and the base branch.",
        results: &["synced", "conflict"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 600,
        needs: &["git"],
        secrets: &[],
        runnable_from: "slice 2.3",
    },
    Manifest {
        name: "sync",
        version: 2,
        used_as: Use::Step,
        summary: "Fetches, then merges the PR branch's new commits and the base branch; answers review_changed when that changed the approved diff.",
        results: &["synced", "conflict", "review_changed"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 600,
        needs: &["git"],
        secrets: &[],
        runnable_from: "review fixes",
    },
    Manifest {
        name: "publish",
        version: 1,
        used_as: Use::Step,
        summary: "Scans, pushes the last verified commit and opens a draft PR if the branch never had one.",
        results: &[
            "opened",
            "pushed_draft",
            "unchanged_draft",
            "pushed",
            "unchanged",
            "remote_changed",
            "pr_merged",
            "pr_merged_unpushed",
            "pr_closed",
            "blocked",
        ],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 600,
        needs: &["git", "gh"],
        secrets: &[],
        runnable_from: "slice 2.3",
    },
    Manifest {
        name: "publish",
        version: 2,
        used_as: Use::Step,
        summary: "As publish@1, but where drafts aren't allowed it opens a regular PR only when the project or the person said so, and otherwise answers drafts_unsupported.",
        results: &[
            "opened",
            "opened_regular",
            "drafts_unsupported",
            "pushed_draft",
            "unchanged_draft",
            "pushed",
            "unchanged",
            "remote_changed",
            "pr_merged",
            "pr_merged_unpushed",
            "pr_closed",
            "blocked",
        ],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 600,
        needs: &["git", "gh"],
        secrets: &[],
        runnable_from: "review fixes",
    },
    Manifest {
        name: "publish",
        version: 3,
        used_as: Use::Step,
        summary: "Scans, pushes the last verified commit and opens a regular PR, ready for review, if the branch never had one.",
        results: &[
            "opened",
            "pushed_draft",
            "unchanged_draft",
            "pushed",
            "unchanged",
            "remote_changed",
            "pr_merged",
            "pr_merged_unpushed",
            "pr_closed",
            "blocked",
        ],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 600,
        needs: &["git", "gh"],
        secrets: &[],
        runnable_from: "push and PR without asking",
    },
    Manifest {
        name: "request-reviewers",
        version: 1,
        used_as: Use::Step,
        summary: "Asks the reviewers the person chose, for the item or else for the repository, to review the PR; answers ask when the person hasn't chosen yet.",
        results: &["requested", "none", "ask"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "push and PR without asking",
    },
    Manifest {
        name: "ready-pr",
        version: 1,
        used_as: Use::Step,
        summary: "Marks the PR ready for review.",
        results: &["done"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.4",
    },
    Manifest {
        name: "reply-pr",
        version: 1,
        used_as: Use::Step,
        summary: "Posts the approved plan's replies, if any are pending.",
        results: &["replied", "nothing_pending", "blocked"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 300,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.5",
    },
    Manifest {
        name: "reopen-pr",
        version: 1,
        used_as: Use::Step,
        summary: "Reopens a closed PR.",
        results: &["done"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.4",
    },
    Manifest {
        name: "pr-state",
        version: 1,
        used_as: Use::Check,
        summary: "Reads the PR's state while the item waits for the person, so the right choices are offered.",
        results: &["checked"],
        outside_text_results: &[],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.4",
    },
    Manifest {
        name: "watch-pr",
        version: 1,
        used_as: Use::Watch,
        summary: "Checks the PR for merges, conflicts, failing checks and new comments.",
        results: &[
            "merged",
            "merged_unpushed",
            "closed",
            "conflict",
            "checks_failed",
            "changes_requested",
            "author_commented",
            "others_commented",
        ],
        outside_text_results: &["changes_requested", "author_commented", "others_commented"],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.4",
    },
    Manifest {
        name: "watch-pr",
        version: 2,
        used_as: Use::Watch,
        summary: "Checks the PR for merges, conflicts, failing checks and new comments, and says once when its checks have passed.",
        results: &[
            "merged",
            "merged_unpushed",
            "closed",
            "conflict",
            "checks_failed",
            "changes_requested",
            "author_commented",
            "others_commented",
            "checks_passed",
        ],
        outside_text_results: &["changes_requested", "author_commented", "others_commented"],
        safe_to_repeat: true,
        time_limit_secs: 120,
        needs: &["gh"],
        secrets: &[],
        runnable_from: "slice 2.4",
    },
];

/// What a step's `run:` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptRef {
    Shipped { name: String, version: u32 },
    Custom(String),
}

/// Parses `eom:<name>@<version>` or a custom script's name.
pub fn parse_run(run: &str) -> Result<ScriptRef, String> {
    let run = run.trim();
    if let Some(rest) = run.strip_prefix("eom:") {
        let (name, version) = rest.split_once('@').ok_or_else(|| {
            format!("`{run}` needs a version, like eom:{rest}@1, so items keep the version they started with")
        })?;
        let version: u32 = version
            .parse()
            .map_err(|_| format!("`{run}` has a version that isn't a number"))?;
        return Ok(ScriptRef::Shipped {
            name: name.to_string(),
            version,
        });
    }
    if run.is_empty() || run.contains('/') || run.contains(char::is_whitespace) {
        return Err(format!(
            "`{run}` isn't a script name; use eom:<name>@<version> or the name of a script in eom/scripts/"
        ));
    }
    Ok(ScriptRef::Custom(run.to_string()))
}

pub fn shipped(name: &str, version: u32) -> Option<&'static Manifest> {
    SHIPPED
        .iter()
        .find(|m| m.name == name && m.version == version)
}

/// The versions of a shipped script this binary carries.
pub fn shipped_versions(name: &str) -> Vec<u32> {
    SHIPPED
        .iter()
        .filter(|m| m.name == name)
        .map(|m| m.version)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_run() {
        assert_eq!(
            parse_run("eom:worktree@1").unwrap(),
            ScriptRef::Shipped {
                name: "worktree".into(),
                version: 1
            }
        );
        assert!(parse_run("eom:worktree").is_err());
        assert!(parse_run("eom:worktree@x").is_err());
        assert_eq!(parse_run("lint").unwrap(), ScriptRef::Custom("lint".into()));
        assert!(parse_run("../x").is_err());
    }

    #[test]
    fn manifests_are_unique_and_well_formed() {
        for (i, m) in SHIPPED.iter().enumerate() {
            assert!(
                SHIPPED[i + 1..]
                    .iter()
                    .all(|o| (o.name, o.version) != (m.name, m.version))
            );
            for r in m.outside_text_results {
                assert!(m.results.contains(r));
            }
            // The commit job is EO Mini's own: it answers `verify_failed`
            // for the step it verifies.
            for r in m.results.iter().filter(|_| m.used_as != Use::Verify) {
                assert!(!crate::pipeline::SYSTEM_RESULTS.contains(r), "{r}");
            }
        }
    }
}
