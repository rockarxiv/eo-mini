//! `eom:reply-pr@1`: posts the replies the person approved (plan §5, §10).
//!
//! Each reply is scanned for secrets first; one that holds a secret the
//! person hasn't allowed is not posted, and the step answers `blocked` so the
//! person can edit, drop or allow it. A reply to an inline review comment goes
//! into that comment's thread; any other reply goes on the PR's conversation,
//! quoting who it answers. Every reply carries EO Mini's marker with the
//! reply's id, so a retry finds a reply it already posted instead of posting
//! it twice, and the PR watch skips it.

use anyhow::{Result, bail};
use serde_json::json;

use super::forge;
use super::{Input, Output};

pub fn run(input: &Input) -> Output {
    match reply(input) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

fn reply(input: &Input) -> Result<Output> {
    let Some(remote) = input.remote.as_ref() else {
        bail!("the job has no remote settings");
    };
    if remote.replies.is_empty() {
        return Ok(Output::ok("nothing_pending", json!({ "posted": [] })));
    }
    let gh = remote.forge()?;
    let Some(n) = remote.pr_number else {
        bail!("the item has no pull request to reply on");
    };

    // Scan every reply before posting any, so a blocked one doesn't leave
    // the others half posted in a different order than planned.
    let own = crate::secret_patterns::Compiled::new(&remote.secret_patterns)?;
    let mut findings = Vec::new();
    let mut blocked = Vec::new();
    for r in &remote.replies {
        let found: Vec<_> = crate::scan::scan_text(&r.body, &own)
            .into_iter()
            .filter(|f| !remote.allowed_findings.contains(&f.fingerprint))
            .map(|mut f| {
                f.path = format!("reply to {}", r.comment_id);
                f
            })
            .collect();
        if !found.is_empty() {
            blocked.push(r.id);
            findings.extend(found);
        }
    }
    if !findings.is_empty() {
        return Ok(Output::ok(
            "blocked",
            json!({
                "blocked": blocked,
                "secret_findings": findings,
                "why": format!(
                    "{} of the approved replies look{} like {} a secret, so EO Mini didn't post {}. Edit the reply, drop it, or allow the finding if it isn't a real secret",
                    blocked.len(),
                    if blocked.len() == 1 { "s" } else { "" },
                    if blocked.len() == 1 { "it holds" } else { "they hold" },
                    if blocked.len() == 1 { "it" } else { "them" },
                ),
            }),
        ));
    }

    let existing = gh.comments(n)?;
    let mut posted = Vec::new();
    for r in &remote.replies {
        let mark = forge::marker(
            &remote.project_id,
            &input.item.key,
            &format!("reply-{}", r.id),
        );
        if let Some(c) = existing.iter().find(|c| c.body.contains(&mark)) {
            posted.push(json!({ "id": r.id, "url": c.url, "again": false }));
            continue;
        }
        let url = if r.comment_id.starts_with('i') {
            // An inline review comment: answer in its thread.
            gh.reply_inline(n, &r.comment_id, &format!("{}\n\n{mark}", r.body))?
        } else {
            let who = r
                .author
                .as_deref()
                .map(|a| format!("@{a} "))
                .unwrap_or_default();
            let to = r
                .url
                .as_deref()
                .map(|u| format!("{who}([comment]({u}))\n\n"))
                .unwrap_or_else(|| {
                    if who.is_empty() {
                        String::new()
                    } else {
                        format!("{who}\n\n")
                    }
                });
            gh.comment(n, &format!("{to}{}\n\n{mark}", r.body))?
        };
        posted.push(json!({ "id": r.id, "url": url }));
    }
    Ok(Output::ok(
        "replied",
        json!({ "posted": posted, "pr_number": n }),
    ))
}
