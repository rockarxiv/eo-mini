//! `eom:worktree@1`: creates or reuses the item's worktree and branch, then
//! runs the project's setup command in it.
//!
//! It's safe to run again: a worktree that git still knows, on the item's
//! branch, is reused as it is, so a retry after a failed setup keeps whatever
//! the first run made.

use std::fs;
use std::path::{Component, Path};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::{Input, Output, RestoreInput, check_pointer, find_admin_dir, tail};
use crate::git::Safe;
use crate::setup_secrets::SetupSecrets;

pub fn run(input: &Input) -> Output {
    match create(input) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn create(input: &Input) -> Result<Output> {
    let path = &input.worktree;
    check_inputs(input)?;
    let repo = Safe::worktree(&input.repo.common_dir, &input.repo.toplevel);

    let mut reused = false;
    let mut base_commit = input.base_commit.clone();
    let mut notes: Vec<String> = Vec::new();
    if path.exists() {
        match find_admin_dir(&input.repo.common_dir, path) {
            Some(admin) => {
                check_pointer(path, &admin)?;
                let wt = Safe::worktree(&admin, path);
                let head = wt.try_run(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
                if head.as_deref() != Some(input.branch.as_str()) {
                    bail!(
                        "the worktree at {} is on {} instead of {}. Switch it back to {} (or remove the worktree), then retry",
                        path.display(),
                        head.as_deref().unwrap_or("a detached commit"),
                        input.branch,
                        input.branch
                    );
                }
                reused = true;
            }
            None => {
                let empty = fs::read_dir(path)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
                if !empty {
                    bail!(
                        "{} exists but isn't a git worktree. Move it out of the way, then retry",
                        path.display()
                    );
                }
                fs::remove_dir(path)
                    .with_context(|| format!("can't remove the empty {}", path.display()))?;
            }
        }
    }

    if !reused {
        // A worktree folder deleted by hand leaves git's record behind.
        let _ = repo.try_run(&["worktree", "prune"]);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("can't create {}", parent.display()))?;
        }
        let path_s = path.to_string_lossy().to_string();
        let branch_ref = format!("refs/heads/{}", input.branch);
        let exists = repo
            .try_run(&["rev-parse", "--verify", "--quiet", &branch_ref])
            .is_some();
        if exists {
            repo.run(&["worktree", "add", "--", &path_s, &input.branch])?;
        } else {
            let fetched = fetch_base(&repo, input);
            if let Some(Ok(commit)) = &fetched {
                base_commit = Some(commit.clone());
            } else if let Some(Err(e)) = &fetched {
                notes.push(format!(
                    "couldn't fetch the base branch, so the branch starts from the local one: {e:#}"
                ));
            }
            let Some(base) = base_commit.as_deref() else {
                bail!("there's no base commit to start {} from", input.branch);
            };
            repo.run(&[
                "worktree",
                "add",
                "--no-track",
                "-b",
                &input.branch,
                "--",
                &path_s,
                base,
            ])?;
        }
        if find_admin_dir(&input.repo.common_dir, path).is_none() {
            bail!(
                "git made the worktree at {} but doesn't list it; run `git worktree list` to see why",
                path.display()
            );
        }
    }

    if let Some(r) = &input.restore {
        restore(input, r)?;
    }

    let copied = copy_files(input)?;

    let mut setup = serde_json::Value::Null;
    if let Some(cmd) = input
        .setup_cmd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        let secrets = SetupSecrets::new(&input.setup_secrets, &input.secrets);
        if let Some(why) = secrets.missing() {
            return Ok(Output::failed(
                format!("{why}; the worktree stays and is reused"),
                json!({
                    "worktree": path,
                    "branch": input.branch,
                    "reused": reused,
                    "setup": { "command": cmd, "ok": false },
                }),
            ));
        }
        let started = std::time::SystemTime::now();
        let out = crate::shell::command(cmd)?
            .current_dir(path)
            .envs(secrets.vars())
            .env("EOM_ITEM", &input.item.key)
            .env("EOM_WORKTREE", path)
            // Not a verify run, even when this eom was started inside one.
            .env_remove("EOM_VERIFY")
            .output()
            .with_context(|| format!("can't run the setup command `{cmd}`"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        // Before it's cut: half a value wouldn't be recognised.
        if !secrets.is_empty() {
            text = secrets.redact(&text);
        }
        let taken_out = secrets.take_out(std::slice::from_ref(path), started)?;
        if !out.status.success() {
            let code = out
                .status
                .code()
                .map(|c| format!("exit status {c}"))
                .unwrap_or_else(|| "a signal".to_string());
            return Ok(Output::failed(
                format!(
                    "the setup command `{cmd}` failed with {code}. Fix it (eom/project.yaml's setup_cmd, or what it needs), then retry; the worktree stays and is reused. Output:\n{}",
                    tail(&text, 2000)
                ),
                json!({
                    "worktree": path,
                    "branch": input.branch,
                    "reused": reused,
                    "setup": { "command": cmd, "ok": false },
                }),
            ));
        }
        setup = json!({ "command": cmd, "ok": true });
        super::note_secrets(&mut setup, &secrets, &taken_out);
    }

    Ok(Output::ok(
        "created",
        json!({
            "worktree": path,
            "branch": input.branch,
            "base_commit": base_commit,
            "reused": reused,
            "copied": copied,
            "setup": setup,
            "notes": notes,
        }),
    ))
}

/// Puts an imported item's worktree back in the state it was exported in:
/// the files as they were, with nothing staged, and a merge that was in
/// progress. Done once per import: a retry leaves the files alone.
fn restore(input: &Input, r: &RestoreInput) -> Result<()> {
    let path = &input.worktree;
    let Some(admin) = find_admin_dir(&input.repo.common_dir, path) else {
        bail!("git doesn't know the worktree at {}", path.display());
    };
    let note = admin.join("eom-restored");
    if fs::read_to_string(&note).is_ok_and(|id| id == r.id) {
        return Ok(());
    }
    let wt = Safe::worktree(&admin, path);
    if let Some(c) = &r.uncommitted {
        wt.run(&["read-tree", "--reset", "-u", c])
            .and_then(|_| wt.run(&["reset", "--quiet"]))
            .context("can't put the item's uncommitted files back")?;
    }
    if let Some(m) = &r.merge {
        // As `git merge` leaves it on a conflict.
        fs::write(admin.join("MERGE_HEAD"), format!("{}\n", m.head))?;
        fs::write(admin.join("MERGE_MSG"), &m.message)?;
        fs::write(admin.join("MERGE_MODE"), "no-ff")?;
    }
    fs::write(&note, &r.id)?;
    for name in &r.refs {
        let _ = wt.try_run(&["update-ref", "-d", name]);
    }
    Ok(())
}

/// From phase 2 a new branch starts from the base branch as the remote has
/// it, so dependent work starts from merged code (plan §7). `None` when the
/// repository has no remote.
///
/// An item stacked on another starts from that item's local branch, which
/// `base_commit` already names, so nothing is fetched.
fn fetch_base(repo: &Safe, input: &Input) -> Option<Result<String>> {
    let remote = input
        .remote
        .as_ref()
        .filter(|r| !r.name.is_empty() && !r.stacked)?;
    let (target, _) = remote.target(repo);
    let tracking = format!("refs/remotes/{}/{target}", remote.name);
    Some(
        repo.run(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            &remote.name,
            &format!("+refs/heads/{target}:{tracking}"),
        ])
        .and_then(|_| repo.run(&["rev-parse", "--verify", &format!("{tracking}^{{commit}}")])),
    )
}

fn check_inputs(input: &Input) -> Result<()> {
    let mut roots = input.worktree_roots.clone();
    if roots.is_empty() {
        roots.push(
            input
                .repo
                .toplevel
                .join(crate::project::WORKTREES_DIR)
                .join("worktrees"),
        );
    }
    let under = roots
        .iter()
        .any(|r| input.worktree.parent() == Some(r.as_path()));
    if !under
        || input
            .worktree
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        bail!(
            "the worktree path {} isn't in {}",
            input.worktree.display(),
            roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(" or ")
        );
    }
    let ok = Command::new("git")
        .args(["check-ref-format", "--branch", &input.branch])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok || input.branch.starts_with('-') {
        bail!("`{}` isn't a usable branch name", input.branch);
    }
    Ok(())
}

/// Copies `verify.copy` files the worktree doesn't have yet.
fn copy_files(input: &Input) -> Result<Vec<String>> {
    copy_into(&input.repo.toplevel, &input.copy, &input.worktree, false)
}

/// Copies the `verify.copy` files that exist in `toplevel` into `dest`.
/// Paths that leave the folder are skipped. Existing files are kept unless
/// `overwrite`.
pub(super) fn copy_into(
    toplevel: &Path,
    copy: &[String],
    dest: &Path,
    overwrite: bool,
) -> Result<Vec<String>> {
    let mut copied = Vec::new();
    for rel in copy {
        let p = Path::new(rel);
        if p.is_absolute() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
            continue;
        }
        let from = toplevel.join(p);
        let to = dest.join(p);
        if !from.is_file() || (to.exists() && !overwrite) {
            continue;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&from, &to)
            .with_context(|| format!("can't copy {} into {}", from.display(), dest.display()))?;
        copied.push(rel.clone());
    }
    Ok(copied)
}
