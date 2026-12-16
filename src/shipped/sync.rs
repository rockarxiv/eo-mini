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
//! diff (each file it changes against the base branch, compared by its
//! content before and after, so whitespace and where an edit lands count),
//! it answers `review_changed` so the pipeline can send the item back to
//! review. A merge that only brings in base branch changes to files the item
//! doesn't touch leaves the diff the same and answers `synced`, as before.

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
        let (target, _) = remote.target(&wt);
        let base = &target;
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

/// What `commit` changes against the base branch: for each path it changes
/// from where it meets `base_ref`, the path with its mode and blob id before
/// and after. Two commits with the same answer leave every changed file
/// exactly the same, byte for byte, starting from the same file, so an edit
/// moved to another place in a file, or a change in whitespace, counts as a
/// change. (A hash of the diff text can't see where in a file an edit lands
/// once line numbers are taken out, and `git patch-id --stable` ignores
/// whitespace too.) A base change in a file the commit doesn't touch leaves
/// the answer the same; one in a file it does touch changes it. A submodule's
/// pointer counts like a file, even where the repository hides submodule
/// changes from its diffs. A commit that changes nothing gives an empty
/// string. When the base can't be found, the
/// commit itself stands in, so any difference counts as a change.
fn effective_diff(wt: &Safe, commit: &str, base_ref: &str) -> Result<String> {
    let Some(base) = wt.try_run(&["merge-base", commit, base_ref]) else {
        return Ok(format!("commit:{commit}"));
    };
    let raw = wt
        .command(&[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-abbrev",
            // A submodule's committed pointer always counts, whatever the
            // repository's `diff.ignoreSubmodules` or `.gitmodules` say.
            "--ignore-submodules=none",
            &base,
            commit,
        ])
        .output()
        .context("can't run git diff")?;
    if !raw.status.success() {
        bail!(
            "git couldn't diff {commit} against its base: {}",
            String::from_utf8_lossy(&raw.stderr).trim()
        );
    }
    Ok(changes_hash(&raw.stdout))
}

/// Hashes `git diff --raw -z` output: each changed path with its modes and
/// blob ids before and after, every byte kept.
fn changes_hash(raw: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    if raw.is_empty() {
        return String::new();
    }
    Sha256::digest(raw)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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
mod tests {
    use super::effective_diff;
    use crate::git::Safe;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Points `sub` at `sha` and commits, without needing the submodule.
    fn commit_gitlink(dir: &Path, sha: &str, message: &str) -> String {
        git(
            dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sha},sub"),
            ],
        );
        git(dir, &["commit", "-q", "-m", message]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_submodule_pointer_change_counts_even_when_the_repo_hides_submodules() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        std::fs::write(
            dir.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ../sub\n\tignore = all\n",
        )
        .unwrap();
        git(dir, &["add", "README.md", ".gitmodules"]);
        git(dir, &["commit", "-q", "-m", "Start"]);
        git(dir, &["branch", "base"]);
        // The repository asks diffs to hide submodule changes.
        git(dir, &["config", "diff.ignoreSubmodules", "all"]);

        let first = commit_gitlink(dir, &"1".repeat(40), "Point sub at one commit");
        let second = commit_gitlink(dir, &"2".repeat(40), "Point sub at another");
        let wt = Safe::worktree(&dir.join(".git"), dir);
        let a = effective_diff(&wt, &first, "base").unwrap();
        let b = effective_diff(&wt, &second, "base").unwrap();
        assert_ne!(a, "", "the pointer change is part of the diff");
        assert_ne!(a, b, "a different pointer is a different change");
    }
}
