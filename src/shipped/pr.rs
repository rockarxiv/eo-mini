//! The small PR scripts: `eom:ready-pr@1` marks the PR ready for review,
//! `eom:reopen-pr@1` reopens a closed one, and `eom:pr-state@1` reads its
//! state while the item waits at a person step (plan §5).
//! `eom:request-reviewers@1` asks the item's own reviewers, or else the
//! repository's, to review the PR, or answers `ask` when the person hasn't
//! said who they are yet.

use anyhow::{Result, bail};
use serde_json::json;

use super::forge::{Forge, Pr};
use super::{Input, Output, RemoteInput};

fn forge_and_number(input: &Input) -> Result<(Box<dyn Forge>, i64, &RemoteInput)> {
    let Some(remote) = input.remote.as_ref() else {
        bail!("the job has no remote settings");
    };
    let forge = remote.forge()?;
    let Some(n) = remote.pr_number else {
        bail!("the item has no pull request yet");
    };
    Ok((forge, n, remote))
}

/// `draft`, `open`, `closed` or `merged`.
pub fn state_of(pr: &Pr) -> &'static str {
    if pr.merged {
        "merged"
    } else if pr.state == "closed" {
        "closed"
    } else if pr.draft {
        "draft"
    } else {
        "open"
    }
}

fn entry(pr: &Pr) -> serde_json::Value {
    json!({ "pr_number": pr.number, "pr_url": pr.url, "pr_state": state_of(pr), "pr_head": pr.head_sha })
}

pub fn ready(input: &Input) -> Output {
    let go = || -> Result<Output> {
        let (gh, n, _) = forge_and_number(input)?;
        let pr = gh.pr(n)?;
        match state_of(&pr) {
            "merged" => bail!("PR #{n} is already merged"),
            "closed" => bail!("PR #{n} is closed; reopen it first"),
            "open" => return Ok(Output::ok("done", entry(&pr))),
            _ => {}
        }
        gh.ready(n)?;
        let pr = gh.pr(n)?;
        if pr.draft {
            bail!(
                "{} still shows PR #{n} as a draft after EO Mini marked it ready",
                gh.kind().label()
            );
        }
        Ok(Output::ok("done", entry(&pr)))
    };
    go().unwrap_or_else(|e| Output::failed(format!("{e:#}"), json!({})))
}

pub fn reopen(input: &Input) -> Output {
    let go = || -> Result<Output> {
        let (gh, n, _) = forge_and_number(input)?;
        let pr = gh.pr(n)?;
        match state_of(&pr) {
            "merged" => bail!("PR #{n} is merged, and a merged PR can't be reopened"),
            "closed" => {}
            _ => return Ok(Output::ok("done", entry(&pr))),
        }
        let pr = gh.reopen(n)?;
        if pr.state != "open" {
            bail!(
                "{} didn't reopen PR #{n}; it may have been closed by its branch being deleted",
                gh.kind().label()
            );
        }
        Ok(Output::ok("done", entry(&pr)))
    };
    go().unwrap_or_else(|e| Output::failed(format!("{e:#}"), json!({})))
}

pub fn state(input: &Input) -> Output {
    let go = || -> Result<Output> {
        let (gh, n, remote) = forge_and_number(input)?;
        let pr = gh.pr(n)?;
        let mut e = entry(&pr);
        // How CI stands on the head, for the item's log; a check read that
        // fails leaves it out rather than failing the look.
        if let Ok(checks) = gh.checks(&pr.head_sha) {
            e["ci"] = crate::shipped::forge::ci_summary(&checks, &remote.ignore_checks);
        }
        Ok(Output::ok("checked", e))
    };
    go().unwrap_or_else(|e| Output::failed(format!("{e:#}"), json!({})))
}

/// `eom:request-reviewers@1`: asks the reviewers the person chose for this
/// item, or else for its repository, to review the item's PR. `ask` when they
/// haven't chosen yet, `none` when they chose nobody. When they named further
/// people after the first request, only those are asked. The PR's own author
/// (the account the forge's CLI is signed in as) is left out, since GitHub
/// refuses it.
pub fn request_reviewers(input: &Input) -> Output {
    let go = || -> Result<Output> {
        let (gh, n, remote) = forge_and_number(input)?;
        let chosen = match &remote.new_reviewers {
            Some(new) => Some(&new.people),
            None => remote.reviewers.as_ref(),
        };
        let of_item = |mut entry: serde_json::Value| {
            if remote.reviewers_of_item {
                entry["for_item"] = json!(true);
            }
            entry
        };
        let Some(chosen) = chosen else {
            return Ok(Output::ok(
                "ask",
                json!({ "pr_number": n, "why": "Nobody has said yet who reviews pull requests in this repository." }),
            ));
        };
        if chosen.is_empty() {
            return Ok(Output::ok(
                "none",
                of_item(json!({ "pr_number": n, "reviewers": [] })),
            ));
        }
        let me = gh.login().unwrap_or_default();
        let asked: Vec<String> = chosen
            .iter()
            .filter(|r| !r.eq_ignore_ascii_case(&me))
            .cloned()
            .collect();
        let skipped: Vec<&String> = chosen
            .iter()
            .filter(|r| r.eq_ignore_ascii_case(&me))
            .collect();
        if asked.is_empty() {
            return Ok(Output::ok(
                "none",
                of_item(json!({ "pr_number": n, "reviewers": [], "skipped": skipped,
                        "note": "The only reviewer chosen is the PR's own author, who can't be asked." })),
            ));
        }
        if let Err(e) = gh.request_reviewers(n, &asked) {
            let fix = if remote.reviewers_of_item {
                "Fix this item's reviewers (item_update's reviewers), and it asks again by itself."
            } else {
                "Fix the repository's reviewers (repo_update, or eom repo update --reviewers), then retry."
            };
            bail!(
                "{} wouldn't ask {} to review PR #{n}: {e:#}. {fix}",
                gh.kind().label(),
                asked.join(", ")
            );
        }
        Ok(Output::ok(
            "requested",
            of_item(json!({ "pr_number": n, "reviewers": asked, "skipped": skipped })),
        ))
    };
    go().unwrap_or_else(|e| Output::failed(format!("{e:#}"), json!({})))
}
