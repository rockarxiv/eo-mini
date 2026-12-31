//! `eom:publish@1`: pushes the last verified commit and opens a draft PR if
//! the branch never had one (plan §5).
//!
//! `eom:publish@2` is the same, but keeps the draft explicit (review finding
//! 10): when the repository doesn't allow drafts it opens a regular PR only
//! if the project opted in (`regular_pr_without_drafts`) or the person chose
//! `regular_pr`; otherwise it answers `drafts_unsupported` and opens nothing.
//! A regular PR it opens answers `opened_regular`. `publish@1` keeps its
//! silent fallback for the items already on it.
//!
//! `eom:publish@3` opens a regular PR, ready for review, with no draft and
//! nothing for the person to mark ready. A PR someone turned into a draft on
//! GitHub still answers `pushed_draft` or `unchanged_draft`, since taking it
//! out of draft is theirs to decide.
//!
//! Each puts the repository's `pr_labels` on the PR it opens, and never on
//! one that was already open. A label that can't go on is noted in the entry
//! and changes nothing else: the PR is open. The same goes for whom it assigns
//! the PR to (`pr_assignees`, the person themselves unless set).
//!
//! A new PR opens with links to those of the items it waited for in other
//! repositories (`linked_prs`); a PR that is already open keeps its
//! description.
//!
//! It never pushes anything but the last verified commit, only as a
//! fast-forward, and never opens a second PR for a branch that had one. Before
//! a push it scans what the push would add that isn't on the remote yet,
//! neither on the base branch nor on the PR branch (a collaborator's commits
//! there aren't the item's).

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::forge::{Forge, NewPr, Opened, Pr, marker};
use super::verify::{LOCKFILES, binary_paths, item_paths, scan_item};
use super::{Input, Output, RemoteInput};
use crate::git::Safe;
use crate::linked_prs::Links;
use crate::pr_assignees::Assignees;
use crate::pr_labels::Labels;

pub fn run(input: &Input) -> Output {
    match publish(input, 1) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

pub fn run_v2(input: &Input) -> Output {
    match publish(input, 2) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

pub fn run_v3(input: &Input) -> Output {
    match publish(input, 3) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn publish(input: &Input, version: u32) -> Result<Output> {
    let Some(remote) = input.remote.as_ref().filter(|r| !r.name.is_empty()) else {
        bail!(
            "the repository has no `origin` remote to publish to; add one (git remote add origin <url>), then retry"
        );
    };
    let gh = match remote.forge() {
        Ok(f) => f,
        Err(e) => bail!("{e:#} (on the base branch), then retry"),
    };
    let Some(verified) = remote.last_verified.clone() else {
        bail!("the item has no verified commit to publish yet");
    };
    let repo = Safe::repo(&input.repo.common_dir);
    let branch = remote.branch(input);

    // The PR first: a merged or closed PR is the person's to decide on.
    let pr: Option<Pr> = match remote.pr_number {
        Some(n) => Some(gh.pr(n)?),
        None => gh.find_pr(branch)?,
    };
    let (target, target_note) = remote.target(&repo);
    let base_tracking = format!("refs/remotes/{}/{target}", remote.name);
    let branch_tracking = format!("refs/remotes/{}/{branch}", remote.name);
    fetch(&repo, &remote.name, &target, &base_tracking)?;
    let remote_tip = ls_remote(&repo, &remote.name, branch)?;
    if remote_tip.is_some() {
        fetch(&repo, &remote.name, branch, &branch_tracking)?;
    }
    if let Some(pr) = &pr {
        let base = pr_entry(pr, &verified);
        if pr.merged {
            let on_remote = pr.head_sha == verified || is_ancestor(&repo, &verified, &pr.head_sha);
            return Ok(Output::ok(
                if on_remote {
                    "pr_merged"
                } else {
                    "pr_merged_unpushed"
                },
                base,
            ));
        }
        if pr.state == "closed" {
            return Ok(Output::ok("pr_closed", base));
        }
    }

    // Someone else pushed to the branch: sync merges their commits first.
    if let Some(tip) = &remote_tip
        && *tip != verified
        && !is_ancestor(&repo, tip, &verified)
    {
        return Ok(Output::ok(
            "remote_changed",
            json!({ "remote_tip": tip, "verified": verified, "branch": branch }),
        ));
    }

    // Also when there's nothing to push: a pull request's description is
    // scanned for the person's patterns too, before the job is queued.
    let own = crate::secret_patterns::Compiled::new(&remote.secret_patterns)?;
    let to_push = remote_tip.as_deref() != Some(verified.as_str());
    let mut scanned = 0;
    if to_push {
        let (findings, large, allowed, n) = scan_push(
            &repo,
            &verified,
            &base_tracking,
            remote_tip.is_some().then_some(branch_tracking.as_str()),
            remote,
        )?;
        scanned = n;
        if !findings.is_empty() || !large.is_empty() {
            return Ok(Output::ok(
                "blocked",
                json!({
                    "commit": verified,
                    "secret_findings": findings,
                    "large_files": large,
                    "allowed_findings": allowed,
                    "scanned_commits": n,
                    "why": blocked_why(&findings, &large, remote.size_limit_mb),
                }),
            ));
        }
        let refspec = format!("{verified}:refs/heads/{branch}");
        let out = repo
            .command(&["push", "--quiet", "--porcelain", &remote.name, &refspec])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .context("can't run git push")?;
        if !out.status.success() {
            let now = ls_remote(&repo, &remote.name, branch)?;
            if now != remote_tip {
                return Ok(Output::ok(
                    "remote_changed",
                    json!({ "remote_tip": now, "verified": verified, "branch": branch }),
                ));
            }
            bail!(
                "git couldn't push {branch} to {}: {}",
                remote.name,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }

    let mut entry = json!({
        "commit": verified,
        "pushed": to_push,
        "scanned_commits": scanned,
        "branch": branch,
        "target": target,
    });
    if let Some(n) = &target_note {
        entry["target_note"] = json!(n);
    }
    let (result, pr) = match pr {
        Some(pr) => {
            // A stacked item's PR goes to its blocker's branch until that
            // merges, then to the base branch; the forge keeps whatever
            // base the PR was opened with, so EO Mini moves it.
            let pr = if remote.retargets(&pr.base_ref, &target) {
                let from = pr.base_ref.clone();
                let moved = gh.set_base(pr.number, &target)?;
                entry["retargeted"] = json!({ "from": from, "to": target });
                moved
            } else {
                pr
            };
            // An earlier try opened this PR and was cut short before EO Mini
            // knew of it, so its labels and assignees may be missing too.
            if remote.pr_number.is_none() && opened_by_this_step(input, remote, &pr) {
                let mut labels = Labels::look_up(&*gh, &remote.pr_labels);
                labels.put_on(&*gh, &pr);
                labels.record(&mut entry);
                assign(&*gh, remote, &pr, &mut entry);
            }
            let result = match (to_push, pr.draft) {
                (true, true) => "pushed_draft",
                (true, false) => "pushed",
                (false, true) => "unchanged_draft",
                (false, false) => "unchanged",
            };
            (result, pr)
        }
        None => {
            // The id in the PR's hidden marker, by which a retry finds the
            // PR it opened. Stored as `nonce`; it is no secret.
            let marker_id = remote
                .nonce
                .clone()
                .unwrap_or_else(|| crate::ids::random_id("n_", 10));
            let as_draft = version < 3;
            let links = match remote.remote() {
                Some(here) => Links::look_up(&*gh, &here, &remote.linked_items, &own),
                None => Links::default(),
            };
            let body = pr_body(input, remote, &links, &marker_id, as_draft);
            let regular = pr_body(input, remote, &links, &marker_id, false);
            let fallback = match version {
                1 => Some(body.as_str()),
                _ => remote.regular_pr.then_some(regular.as_str()),
            };
            let title = if remote.title.trim().is_empty() {
                &input.item.title
            } else {
                &remote.title
            };
            let mut labels = Labels::look_up(&*gh, &remote.pr_labels);
            let (pr, draft) = match gh.create_pr(&NewPr {
                head: branch,
                base: &target,
                title,
                body: &body,
                draft: as_draft,
                regular_body: fallback,
                labels: &labels.known,
            })? {
                Opened::Pr(pr, draft) => (*pr, draft),
                Opened::DraftsUnsupported => {
                    entry["why"] = json!(
                        "This repository doesn't allow draft pull requests. The branch is pushed; no PR was opened. A regular PR asks for review as soon as it opens."
                    );
                    return Ok(Output::ok("drafts_unsupported", entry));
                }
            };
            links.record(&mut entry);
            labels.put_on(&*gh, &pr);
            labels.record(&mut entry);
            assign(&*gh, remote, &pr, &mut entry);
            if !draft && as_draft {
                entry["note"] = json!(
                    "This repository doesn't allow draft PRs, so EO Mini opened a regular one."
                );
            }
            entry["nonce"] = json!(marker_id);
            (
                if version == 2 && !draft {
                    "opened_regular"
                } else {
                    "opened"
                },
                pr,
            )
        }
    };
    let mut pr_info = pr_entry(&pr, &verified);
    if to_push {
        // The PR was read before the push, so its head is the old one; the
        // push moved the branch to the verified commit.
        pr_info["pr_head"] = json!(verified);
    }
    for (k, v) in pr_info.as_object().into_iter().flatten() {
        entry[k] = v.clone();
    }
    Ok(Output::ok(result, entry))
}

/// Assigns a PR this step opened, and notes in the entry how that went.
fn assign(forge: &dyn Forge, remote: &RemoteInput, pr: &Pr, entry: &mut Value) {
    let mut assignees = Assignees::look_up(forge, &remote.pr_assignees);
    assignees.put_on(forge, pr);
    assignees.record(entry);
}

/// Whether the PR carries the marker of this step's own record, which a
/// retry shares with the try before it.
fn opened_by_this_step(input: &Input, remote: &RemoteInput, pr: &Pr) -> bool {
    remote.nonce.as_ref().is_some_and(|n| {
        pr.body
            .contains(&marker(&remote.project_id, &input.item.key, n))
    })
}

fn pr_entry(pr: &Pr, verified: &str) -> Value {
    json!({
        "pr_number": pr.number,
        "pr_url": pr.url,
        "draft": pr.draft,
        "pr_state": super::pr::state_of(pr),
        "pr_head": pr.head_sha,
        "verified": verified,
    })
}

fn pr_body(
    input: &Input,
    remote: &RemoteInput,
    links: &Links,
    marker_id: &str,
    draft: bool,
) -> String {
    let mut body = links.text();
    body.push_str(match remote.body.trim() {
        "" => &input.item.title,
        text => text,
    });
    if draft {
        body.push_str(&format!(
            "\n\n---\nOpened by EO Mini for {}. It stays a draft until you mark it ready.",
            input.item.key
        ));
    } else {
        body.push_str(&format!(
            "\n\n---\nOpened by EO Mini for {}.",
            input.item.key
        ));
    }
    if !remote.agent_config.is_empty() {
        body.push_str(&format!(
            "\n\nThis change edits agent settings, which need a close look: {}.",
            remote
                .agent_config
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    body.push_str("\n\n");
    body.push_str(&marker(&remote.project_id, &input.item.key, marker_id));
    body
}

fn blocked_why(findings: &[crate::scan::Finding], large: &[Value], limit: Option<u64>) -> String {
    let mut parts = Vec::new();
    if !findings.is_empty() {
        parts.push(format!(
            "what would be pushed has {} thing(s) that look like secrets: {}",
            findings.len(),
            findings
                .iter()
                .map(|f| format!("{}:{} ({})", f.path, f.line, f.rule))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !large.is_empty() {
        parts.push(format!(
            "files over the {} MB limit: {}",
            limit.unwrap_or(super::verify::DEFAULT_SIZE_LIMIT_MB),
            large
                .iter()
                .filter_map(|l| l["path"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    format!(
        "Nothing was pushed: {}. Choose rework to have the implementer take it out, or allow_finding if a finding isn't a real secret.",
        parts.join("; ")
    )
}

pub(super) type ScanResult = (Vec<crate::scan::Finding>, Vec<Value>, Vec<String>, usize);

/// Scans the commits a push of `verified` would add: those on neither the
/// remote base branch nor the remote PR branch (plan §4).
pub(super) fn scan_push(
    repo: &Safe,
    verified: &str,
    base_tracking: &str,
    branch_tracking: Option<&str>,
    remote: &RemoteInput,
) -> Result<ScanResult> {
    let mut args = vec![
        "rev-list".to_string(),
        "--topo-order".to_string(),
        verified.to_string(),
        format!("^{base_tracking}"),
    ];
    if let Some(b) = branch_tracking {
        args.push(format!("^{b}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let commits: Vec<String> = repo
        .run(&args)?
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    let limit = remote
        .size_limit_mb
        .unwrap_or(super::verify::DEFAULT_SIZE_LIMIT_MB)
        * 1024
        * 1024;
    let own = crate::secret_patterns::Compiled::new(&remote.secret_patterns)?;
    let mut findings: Vec<crate::scan::Finding> = Vec::new();
    let mut large: Vec<Value> = Vec::new();
    let mut allowed: Vec<String> = Vec::new();
    for c in &commits {
        let parents: Vec<String> = repo
            .run(&["rev-list", "--parents", "-n", "1", c])?
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect();
        let Some(first) = parents.first() else {
            continue;
        };
        let changed = item_paths(repo, first, c, &parents, None)?;
        for f in scan_item(repo, first, c, &parents, &changed, &own)? {
            if remote.allowed_findings.contains(&f.fingerprint) {
                if !allowed.contains(&f.fingerprint) {
                    allowed.push(f.fingerprint.clone());
                }
            } else if !findings
                .iter()
                .any(|s| s.fingerprint == f.fingerprint && s.path == f.path)
            {
                findings.push(f);
            }
        }
        let mut sized = item_paths(repo, first, c, &parents, Some("A"))?;
        for b in binary_paths(repo, first, c)? {
            if changed.contains(&b) && !sized.contains(&b) {
                sized.push(b);
            }
        }
        for p in sized {
            let size: u64 = repo
                .try_run(&["cat-file", "-s", &format!("{c}:{p}")])
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let lockfile = Path::new(&p)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| LOCKFILES.contains(&n));
            if size > limit && !lockfile && !large.iter().any(|l| l["path"] == p.as_str()) {
                large.push(json!({ "path": p, "bytes": size, "commit": c }));
            }
        }
    }
    Ok((findings, large, allowed, commits.len()))
}

fn fetch(repo: &Safe, remote: &str, branch: &str, into: &str) -> Result<()> {
    repo.run(&[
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

/// The commit the remote's branch points at, if it has the branch.
fn ls_remote(repo: &Safe, remote: &str, branch: &str) -> Result<Option<String>> {
    let out = repo
        .command(&[
            "ls-remote",
            "--heads",
            remote,
            &format!("refs/heads/{branch}"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("can't run git ls-remote")?;
    if !out.status.success() {
        bail!(
            "can't reach {remote}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let (sha, name) = l.split_once('\t')?;
        (name == format!("refs/heads/{branch}")).then(|| sha.to_string())
    }))
}

fn is_ancestor(repo: &Safe, a: &str, b: &str) -> bool {
    repo.try_run(&["merge-base", "--is-ancestor", a, b])
        .is_some()
}
