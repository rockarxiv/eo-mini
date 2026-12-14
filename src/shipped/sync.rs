//! `eom:sync@1` and `eom:sync@2`: bring the item's branch up to date before
//! a push (plan §5).
//!
//! It starts from the last verified commit (leftovers in the worktree are
//! archived first, plan §7), fetches, then merges the PR branch's new commits
//! (a collaborator's) and the base branch. It merges and never rebases, so a
//! pushed branch is never rewritten. On a conflict it leaves the merge in
//! progress, with the markers in the files, for the implementer.
//!
//! `sync@2` also binds the reviewer's approval to what goes out: when the
//! item has an approved commit and the merges changed the item's effective
//! diff (its changes against the base branch, compared byte for byte apart
//! from line numbers, so whitespace counts),
//! it answers `review_changed` so the pipeline can send the item back to
//! review. A merge that only brings in the base branch's unrelated changes
//! leaves the diff the same and answers `synced`, as before.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Input, Output, check_pointer, cleanup, find_admin_dir};
use crate::git::Safe;

pub fn run(input: &Input) -> Output {
    match sync(input, false) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

/// `eom:sync@2`: as `sync@1`, and answers `review_changed` when the merges
/// changed what the reviewer approved.
pub fn run_v2(input: &Input) -> Output {
    match sync(input, true) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn sync(input: &Input, bind_approval: bool) -> Result<Output> {
    let path = &input.worktree;
    let Some(admin) = find_admin_dir(&input.repo.common_dir, path) else {
        bail!(
            "the item's worktree at {} is gone; retry from worktree to make it again",
            path.display()
        );
    };
    check_pointer(path, &admin)?;
    let remote = input.remote.clone().unwrap_or_default();
    let wt = Safe::worktree(&admin, path);
    let head = wt.run(&["rev-parse", "HEAD"])?;
    let start = input
        .remote
        .as_ref()
        .and_then(|r| r.last_verified.clone())
        .or_else(|| input.base_commit.clone())
        .unwrap_or_else(|| head.clone());

    // Leftovers beyond the last verified commit are archived, then the
    // worktree goes back to that commit (plan §7).
    let merging = admin.join("MERGE_HEAD").exists();
    let dirty = !wt
        .run(&["status", "--porcelain", "--untracked-files=normal"])?
        .is_empty();
    let mut archived = Value::Null;
    if head != start || dirty || merging {
        let mut arch = input.clone();
        arch.remove = Vec::new();
        arch.expect_tip = None;
        arch.reason = Some("leftovers in the worktree before sync".into());
        let out = cleanup::run(&arch);
        if out.result != "done" {
            bail!(
                "can't archive the worktree's leftovers before syncing: {}",
                out.comment.unwrap_or_default()
            );
        }
        archived = out.entry["archive"].clone();
        if merging {
            let _ = wt.try_run(&["merge", "--abort"]);
        }
        wt.run(&["reset", "--hard", "--quiet", &start])?;
        wt.run(&["clean", "-fd", "--quiet"])?;
    }

    // Fetch the base branch and the item's branch, when the remote has it.
    let mut fetched: Vec<String> = Vec::new();
    let mut rebuilt = Value::Null;
    let mut merge_from: Vec<(String, &'static str)> = Vec::new();
    let base_ref_for_diff;
    if remote.name.is_empty() {
        let base = format!("refs/heads/{}", remote.base_branch);
        base_ref_for_diff = base.clone();
        merge_from.push((base, "base"));
    } else {
        let name = &remote.name;
        let base = &remote.base_branch;
        let base_ref = format!("refs/remotes/{name}/{base}");
        base_ref_for_diff = base_ref.clone();
        let pr_branch = remote.branch(input).to_string();
        let branch_ref = format!("refs/remotes/{name}/{pr_branch}");
        fetch(&wt, name, base, &base_ref)?;
        fetched.push(base.clone());
        let has_branch = wt
            .try_run(&[
                "ls-remote",
                "--exit-code",
                "--heads",
                name,
                &format!("refs/heads/{pr_branch}"),
            ])
            .is_some();
        if has_branch {
            fetch(&wt, name, &pr_branch, &branch_ref)?;
            fetched.push(pr_branch.clone());
            merge_from.push((branch_ref.clone(), "branch"));
        }
        merge_from.push((base_ref.clone(), "base"));
        if let Some(r) = rebuild(
            &wt,
            &base_ref,
            has_branch.then_some(branch_ref.as_str()),
            &remote,
        )? {
            rebuilt = r;
        }
    }

    let mut merged: Vec<Value> = Vec::new();
    for (from, what) in &merge_from {
        let Some(tip) = wt.try_run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{from}^{{commit}}"),
        ]) else {
            continue;
        };
        if wt
            .try_run(&["merge-base", "--is-ancestor", &tip, "HEAD"])
            .is_some()
        {
            continue;
        }
        let short = from
            .strip_prefix("refs/remotes/")
            .or_else(|| from.strip_prefix("refs/heads/"))
            .unwrap_or(from);
        let message = format!("Merge {short} into {}", input.branch);
        let mut args = vec!["merge", "--no-ff", "--no-edit", "-m", &message];
        let sign = remote.sign;
        if !sign {
            args.push("--no-gpg-sign");
        }
        args.push(&tip);
        let out = wt.command(&args).output().context("can't run git merge")?;
        if !out.status.success() {
            let conflicted: Vec<String> = wt
                .run(&["diff", "--name-only", "--diff-filter=U", "-z"])
                .unwrap_or_default()
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
            if conflicted.is_empty() {
                let _ = wt.try_run(&["merge", "--abort"]);
                bail!(
                    "git couldn't merge {short}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            return Ok(Output::ok(
                "conflict",
                json!({
                    "merging": short,
                    "what": what,
                    "files": conflicted,
                    "previous": start,
                    "merged": merged,
                    "archived": archived,
                    "fetched": fetched,
                    "rebuilt": rebuilt,
                }),
            ));
        }
        merged.push(json!({ "from": short, "what": what, "tip": tip }));
    }
    let commit = wt.run(&["rev-parse", "HEAD"])?;
    if bind_approval
        && let Some(approved) = remote.approved.as_deref()
        && approved != commit
        && effective_diff(&wt, approved, &base_ref_for_diff)?
            != effective_diff(&wt, &commit, &base_ref_for_diff)?
    {
        return Ok(Output::ok(
            "review_changed",
            json!({
                "commit": commit,
                "approved": approved,
                "previous": start,
                "merged": merged,
                "archived": archived,
                "fetched": fetched,
                "rebuilt": rebuilt,
                "why": "Bringing the branch up to date changed the item's diff against its base branch since the reviewer approved it, so it needs reviewing again before it goes out.",
            }),
        ));
    }
    Ok(Output::ok(
        "synced",
        json!({
            "commit": commit,
            "previous": start,
            "merged": merged,
            "archived": archived,
            "fetched": fetched,
            "rebuilt": rebuilt,
        }),
    ))
}

/// When the commits a push would add hold a secret or a large file that the
/// item's current files no longer have (the worker took it out in a later
/// commit), rebuilds them as one commit from the current files, on what the
/// remote already has: the pushed PR branch, and the base branch as a second
/// parent when the item merged it since, so a merge isn't flattened (plan
/// §4). Nothing it drops was pushed. A finding still in the files stays, and
/// `publish` blocks on it as before.
fn rebuild(
    wt: &Safe,
    base_ref: &str,
    branch_ref: Option<&str>,
    remote: &super::RemoteInput,
) -> Result<Option<Value>> {
    let head = wt.run(&["rev-parse", "HEAD"])?;
    let (findings, large, _, _) =
        super::publish::scan_push(wt, &head, base_ref, branch_ref, remote)?;
    if findings.is_empty() && large.is_empty() {
        return Ok(None);
    }
    let merge_base = |r: &str| wt.try_run(&["merge-base", "HEAD", r]);
    let Some(on_base) = merge_base(base_ref) else {
        return Ok(None);
    };
    let mut parents: Vec<String> = Vec::new();
    if let Some(pushed) = branch_ref.and_then(merge_base) {
        let base_in = wt
            .try_run(&["merge-base", "--is-ancestor", &on_base, &pushed])
            .is_some();
        parents.push(pushed);
        if !base_in {
            parents.push(on_base);
        }
    } else {
        parents.push(on_base);
    }
    if parents == [head.clone()] {
        return Ok(None);
    }
    let mut log = vec![
        "log".to_string(),
        "--reverse".into(),
        "--no-merges".into(),
        "--format=%B%x00".into(),
        head.clone(),
    ];
    log.extend(parents.iter().map(|p| format!("^{p}")));
    let log: Vec<&str> = log.iter().map(String::as_str).collect();
    let messages: Vec<String> = wt
        .run(&log)?
        .split('\0')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .collect();
    let message = if messages.is_empty() {
        "Rebuild the item's unpushed work".to_string()
    } else {
        messages.join("\n\n")
    };
    let mut args = vec!["commit-tree".to_string(), format!("{head}^{{tree}}")];
    for p in &parents {
        args.push("-p".into());
        args.push(p.clone());
    }
    if remote.sign {
        args.push("-S".into());
    }
    args.push("-m".into());
    args.push(message);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let candidate = wt
        .run(&args)
        .context("can't rebuild the item's unpushed commits")?;
    let (left, left_large, _, _) =
        super::publish::scan_push(wt, &candidate, base_ref, branch_ref, remote)?;
    if !left.is_empty() || !left_large.is_empty() {
        return Ok(None);
    }
    wt.run(&["reset", "--soft", "--quiet", &candidate])?;
    Ok(Some(json!({
        "commit": candidate,
        "replaced": head,
        "parents": parents,
        "why": format!(
            "the unpushed commits held {} thing(s) the item's files no longer have ({}), so EO Mini rebuilt them as one commit before pushing",
            findings.len() + large.len(),
            findings
                .iter()
                .map(|f| format!("{}:{} ({})", f.path, f.line, f.rule))
                .chain(large.iter().map(|l| l["path"].as_str().unwrap_or_default().to_string()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })))
}

/// What `commit` changes against the base branch: a hash of the diff from
/// where it meets `base_ref` to `commit`, with only the line numbers and blob
/// ids taken out. Two commits with the same hash make the same change, byte
/// for byte, wherever it sits in the file; a change in whitespace, inside a
/// string or in indentation, counts as a change. (`git patch-id --stable`
/// ignores all whitespace, so it can't tell those apart.) A commit that
/// changes nothing gives an empty string. When the base can't be found, the
/// commit itself stands in, so any difference counts as a change.
fn effective_diff(wt: &Safe, commit: &str, base_ref: &str) -> Result<String> {
    let Some(base) = wt.try_run(&["merge-base", commit, base_ref]) else {
        return Ok(format!("commit:{commit}"));
    };
    let diff = wt
        .command(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--full-index",
            "--binary",
            &base,
            commit,
        ])
        .output()
        .context("can't run git diff")?;
    if !diff.status.success() {
        bail!(
            "git couldn't diff {commit} against its base: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        );
    }
    Ok(diff_hash(&diff.stdout))
}

/// Hashes a diff with its hunk positions and `index` lines taken out, and
/// every other byte kept.
fn diff_hash(diff: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    if diff.is_empty() {
        return String::new();
    }
    let mut h = Sha256::new();
    for line in diff.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"index ") {
            continue;
        }
        if line.starts_with(b"@@ ") {
            // `@@ -12,3 +14,4 @@ fn name`: where the hunk sits, and the
            // nearest enclosing line, both of which an unrelated change
            // above it can move.
            h.update(b"@@\n");
            continue;
        }
        h.update(line);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Fetches one branch of the remote into a remote-tracking ref.
fn fetch(wt: &Safe, remote: &str, branch: &str, into: &str) -> Result<()> {
    wt.run(&[
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        remote,
        &format!("+refs/heads/{branch}:{into}"),
    ])
    .with_context(|| format!("can't fetch {branch} from {remote}"))?;
    Ok(())
}

#[cfg(test)]
mod diff_hash_tests {
    use super::diff_hash;

    fn diff(at: &str, line: &str) -> Vec<u8> {
        format!(
            "diff --git a/hello.txt b/hello.txt\nindex 1111..2222 100644\n--- a/hello.txt\n+++ b/hello.txt\n@@ {at} @@ fn greet\n context\n-say(\"hi there\")\n+{line}\n"
        )
        .into_bytes()
    }

    #[test]
    fn the_same_change_elsewhere_in_the_file_hashes_the_same() {
        let a = diff("-1,2 +1,2", "say(\"hello there\")");
        let b = diff("-40,2 +42,2", "say(\"hello there\")");
        assert_eq!(diff_hash(&a), diff_hash(&b));
    }

    #[test]
    fn whitespace_inside_a_string_or_indentation_is_a_change() {
        let a = diff("-1,2 +1,2", "say(\"hello there\")");
        let b = diff("-1,2 +1,2", "say(\"hello  there\")");
        let c = diff("-1,2 +1,2", "    say(\"hello there\")");
        assert_ne!(diff_hash(&a), diff_hash(&b));
        assert_ne!(diff_hash(&a), diff_hash(&c));
        assert_eq!(diff_hash(b""), "");
    }
}
