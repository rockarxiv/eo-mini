//! `eom:cleanup@1`: archives the item's work, then removes its worktree and,
//! when asked, its branch.
//!
//! The archive always comes first. It's one commit under
//! `refs/eom/archive/<KEY>/<n>`: its parent is the worktree's last commit and
//! its tree is the worktree as it was, uncommitted changes included (ignored
//! files aren't kept). docs/troubleshooting.md says how to restore one.

use std::fs;
use std::io::Write;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::{Input, Output, find_admin_dir};
use crate::git::Safe;

pub const ARCHIVE_PREFIX: &str = "refs/eom/archive";

pub fn run(input: &Input) -> Output {
    match clean(input) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn identity(s: Safe) -> Safe {
    s.with_env("GIT_AUTHOR_NAME", "EO Mini")
        .with_env("GIT_AUTHOR_EMAIL", "eom@localhost")
        .with_env("GIT_COMMITTER_NAME", "EO Mini")
        .with_env("GIT_COMMITTER_EMAIL", "eom@localhost")
}

fn clean(input: &Input) -> Result<Output> {
    let key = &input.item.key;
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("`{key}` isn't an item key");
    }
    let repo = identity(Safe::worktree(&input.repo.common_dir, &input.repo.toplevel));
    let path = &input.worktree;
    let admin = if path.as_os_str().is_empty() {
        None
    } else {
        find_admin_dir(&input.repo.common_dir, path)
    };
    let branch_ref = format!("refs/heads/{}", input.branch);
    let branch_tip = if input.branch.is_empty() {
        None
    } else {
        repo.try_run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{branch_ref}^{{commit}}"),
        ])
    };

    // What to archive: the worktree's files on top of its last commit, or the
    // branch tip when there's no worktree left.
    let mut snapshot: Option<(String, String, bool)> = None; // (parent, tree, uncommitted)
    if let Some(admin) = &admin {
        let wt = identity(Safe::worktree(admin, path));
        if let Some(head) = wt.try_run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
            let index = admin.join("eom-archive-index");
            let _ = fs::remove_file(&index);
            let wt = wt.with_env("GIT_INDEX_FILE", index.to_string_lossy().to_string());
            let tree = wt
                .run(&["read-tree", "HEAD"])
                .and_then(|_| wt.run(&["add", "-A", "--", "."]))
                .and_then(|_| wt.run(&["write-tree"]));
            let _ = fs::remove_file(&index);
            let tree = tree.context("can't record the worktree's files for the archive")?;
            let head_tree = wt.run(&["rev-parse", "HEAD^{tree}"])?;
            let uncommitted = tree != head_tree;
            snapshot = Some((head, tree, uncommitted));
        }
    }
    if snapshot.is_none()
        && let Some(tip) = &branch_tip
    {
        let tree = repo.run(&["rev-parse", &format!("{tip}^{{tree}}")])?;
        snapshot = Some((tip.clone(), tree, false));
    }

    let mut archive = serde_json::Value::Null;
    if let Some((parent, tree, uncommitted)) = snapshot {
        let refs = archive_refs(&repo, key);
        let latest = refs.last().cloned();
        let reuse = latest.as_ref().and_then(|(r, n)| {
            let same_tree = repo.try_run(&["rev-parse", &format!("{r}^{{tree}}")])? == tree;
            let same_parent = repo.try_run(&["rev-parse", &format!("{r}^1")])? == parent;
            (same_tree && same_parent).then(|| (r.clone(), *n))
        });
        let (name, commit, created) = match reuse {
            Some((r, _)) => {
                let c = repo.run(&["rev-parse", &r])?;
                (r, c, false)
            }
            None => {
                let n = latest.map(|(_, n)| n + 1).unwrap_or(1);
                let name = format!("{ARCHIVE_PREFIX}/{key}/{n}");
                let mut msg = format!(
                    "EO Mini archive of {key}\n\nItem: {key}\nBranch: {}\nUncommitted changes: {}\n",
                    if input.branch.is_empty() {
                        "(none)"
                    } else {
                        &input.branch
                    },
                    if uncommitted {
                        "yes, in this commit"
                    } else {
                        "none"
                    },
                );
                if let Some(tip) = branch_tip.as_ref().filter(|t| **t != parent) {
                    msg.push_str(&format!("Branch tip: {tip}\n"));
                }
                if let Some(reason) = input.reason.as_deref().filter(|r| !r.is_empty()) {
                    msg.push_str(&format!("Reason: {}\n", one_line(reason)));
                }
                let commit = repo.run(&["commit-tree", &tree, "-p", &parent, "-m", &msg])?;
                create_ref(&repo, &name, &commit)?;
                (name, commit, true)
            }
        };
        archive = json!({
            "ref": name,
            "commit": commit,
            "uncommitted": uncommitted,
            "created": created,
        });
    }

    // A `done` step: the branch must end at the last reviewed, verified
    // commit. A stray commit on top was archived above; move the branch back
    // before anything is removed, so a failed removal leaves it right.
    let mut moved_back = serde_json::Value::Null;
    if let (Some(expect), Some(tip)) = (input.expect_tip.as_deref(), branch_tip.as_deref())
        && expect != tip
        && !input.remove.iter().any(|r| r == "branch")
    {
        if archive.is_null() {
            bail!(
                "the branch {} is at {tip}, not at the last verified commit {expect}, and nothing archived it, so it stays",
                input.branch
            );
        }
        repo.run(&["update-ref", &branch_ref, expect, tip])?;
        moved_back = json!({ "from": tip, "to": expect });
    }
    let mut removed = Vec::new();
    // The verify checkout is EO Mini's own; it goes whenever the worktree does.
    if input.remove.iter().any(|r| r == "worktree")
        && let Some(vc) = input.verify_checkout.as_deref()
    {
        if find_admin_dir(&input.repo.common_dir, vc).is_some() {
            let vc_s = vc.to_string_lossy().to_string();
            repo.run(&["worktree", "remove", "--force", "--force", "--", &vc_s])?;
            removed.push("verify_checkout");
        } else if vc.exists() {
            fs::remove_dir_all(vc).with_context(|| format!("can't remove {}", vc.display()))?;
            removed.push("verify_checkout");
        }
        // Its build folder goes with it.
        let build = crate::sandbox::build_dir(vc);
        if build.exists() {
            fs::remove_dir_all(&build)
                .with_context(|| format!("can't remove {}", build.display()))?;
            removed.push("build_folder");
        }
    }
    if input.remove.iter().any(|r| r == "worktree") {
        if let Some(admin) = &admin {
            if admin.join("MERGE_HEAD").exists() {
                let _ = Safe::worktree(admin, path).try_run(&["merge", "--abort"]);
            }
            let path_s = path.to_string_lossy().to_string();
            repo.run(&["worktree", "remove", "--force", "--force", "--", &path_s])?;
            removed.push("worktree");
        }
        let _ = repo.try_run(&["worktree", "prune"]);
    }
    if input.remove.iter().any(|r| r == "branch") && branch_tip.is_some() {
        if archive.is_null() {
            bail!("nothing archived the branch {}, so it stays", input.branch);
        }
        repo.run(&["update-ref", "-d", &branch_ref])?;
        removed.push("branch");
    }

    Ok(Output::ok(
        "done",
        json!({ "archive": archive, "removed": removed, "moved_back": moved_back }),
    ))
}

fn one_line(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    s.chars().take(300).collect()
}

/// The item's archive refs, oldest first, with their numbers.
pub fn archive_refs(repo: &Safe, key: &str) -> Vec<(String, u64)> {
    let prefix = format!("{ARCHIVE_PREFIX}/{key}/");
    let listing = repo
        .try_run(&["for-each-ref", "--format=%(refname)", &prefix])
        .unwrap_or_default();
    let mut out: Vec<(String, u64)> = listing
        .lines()
        .filter_map(|r| {
            let n = r.strip_prefix(&prefix)?.parse().ok()?;
            Some((r.to_string(), n))
        })
        .collect();
    out.sort_by_key(|(_, n)| *n);
    out
}

/// Creates a ref that must not exist yet.
fn create_ref(repo: &Safe, name: &str, commit: &str) -> Result<()> {
    let mut child = repo
        .command(&["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("can't run git")?;
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(format!("create {name} {commit}\n").as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "can't create {name}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}
