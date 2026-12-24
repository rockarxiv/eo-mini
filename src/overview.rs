//! A read-only overview of every registered project's open items, for the
//! tray (phase 7, `tray/`): which items need the person, which are running,
//! where each one is, and how far along its pipeline it has come.
//!
//! It reads the registry and each project's store the way `eom status`
//! does, read-only, and changes nothing. The `eom` binary never calls it,
//! so it adds nothing to the binary.

use std::collections::HashMap;

use anyhow::Result;
use serde::Serialize;

use crate::pipeline::{Kind, Pipeline};
use crate::registry::{ProjectRow, Registry};
use crate::store::Store;

/// Every registered project with open items, and the projects that
/// couldn't be read.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Overview {
    pub projects: Vec<ProjectView>,
    /// One plain sentence per project whose store couldn't be read.
    pub problems: Vec<String>,
    /// When the stores were read, in milliseconds since the epoch.
    pub checked_at_ms: i64,
}

impl Overview {
    /// Open items, in every project.
    pub fn active(&self) -> usize {
        self.projects.iter().map(ProjectView::active).sum()
    }

    /// Open items that wait on the person, in every project.
    pub fn needing_you(&self) -> usize {
        self.projects.iter().map(|p| p.needs_you.len()).sum()
    }

    /// The header's right side: the project and how many items are open.
    pub fn summary(&self) -> String {
        let active = self.active();
        let with_items: Vec<&ProjectView> =
            self.projects.iter().filter(|p| p.active() > 0).collect();
        match (self.projects.len(), with_items.as_slice()) {
            (0, _) => "No projects yet".to_string(),
            (1, _) => format!("{} · {active} active", self.projects[0].name),
            (_, [one]) => format!("{} · {active} active", one.name),
            (n, _) => format!("{n} projects · {active} active"),
        }
    }
}

/// One project's open items, split the way the tray shows them.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    /// Items that wait on the person: a decision, a question, a pause.
    pub needs_you: Vec<Card>,
    /// Every other open item.
    pub running: Vec<Card>,
}

impl ProjectView {
    pub fn active(&self) -> usize {
        self.needs_you.len() + self.running.len()
    }
}

/// One item as the tray shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub key: String,
    pub title: String,
    /// The step it's on, as the store has it.
    pub step: Option<String>,
    /// What the card says on the right: what it waits on from the person, or
    /// where it is ("implement · try 2 of 3", "watching PR #93").
    pub label: String,
    /// How far along the pipeline's main line it is; none for an item that
    /// needs the person.
    pub progress: Option<Progress>,
    /// Its PR's page, when it has a PR (see [`pr_page`]).
    pub pr: Option<PrPage>,
}

/// A PR's number and the address of its page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrPage {
    pub number: i64,
    pub url: String,
}

/// The page of an item's PR, from the number and address the forge gave
/// when EO Mini opened it. The tray hands the address to the browser, so it
/// has to be exactly that: https, a plain host and path, and this PR's own
/// page on GitHub (`/pull/93`) or GitLab (`/-/merge_requests/93`).
pub fn pr_page(number: Option<i64>, url: Option<&str>) -> Option<PrPage> {
    let (number, url) = (number.filter(|n| *n > 0)?, url?);
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    let plain = |s: &str, more: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || more.contains(c))
    };
    let (name, port) = host.split_once(':').unwrap_or((host, "443"));
    if !plain(name, ".-") || port.parse::<u16>().is_err() {
        return None;
    }
    let repo = path
        .strip_suffix(&format!("/pull/{number}"))
        .or_else(|| path.strip_suffix(&format!("/-/merge_requests/{number}")))?;
    let parts: Vec<&str> = repo.split('/').collect();
    let named = |p: &&str| plain(p, "._-") && *p != "." && *p != "..";
    (parts.len() >= 2 && parts.iter().all(named)).then(|| PrPage {
        number,
        url: url.to_string(),
    })
}

/// A bar of `of` segments: `done` of them finished, the next one current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub done: usize,
    pub of: usize,
}

/// Reads every project in the registry. A project whose store can't be
/// read is named in `problems` and the rest are still read.
pub fn overview(now_ms: i64) -> Result<Overview> {
    let mut out = Overview {
        checked_at_ms: now_ms,
        ..Overview::default()
    };
    let Some(reg) = Registry::open_read_only()? else {
        return Ok(out);
    };
    for project in reg.projects()? {
        match read_project(&project) {
            Ok(view) => out.projects.push(view),
            Err(e) => out
                .problems
                .push(format!("Can't read {}: {e:#}.", project.name)),
        }
    }
    Ok(out)
}

fn read_project(project: &ProjectRow) -> Result<ProjectView> {
    let path = project.store_dir.join("store.db");
    let mut view = ProjectView {
        id: project.id.clone(),
        name: project.name.clone(),
        ..ProjectView::default()
    };
    if !path.exists() {
        // A project made with `project_create` and no item yet.
        return Ok(view);
    }
    let store = Store::open_read_only(&path)?;
    store.ensure_usable()?;
    let (needs_you, running) = cards(&store)?;
    view.needs_you = needs_you;
    view.running = running;
    Ok(view)
}

/// What the store holds beyond `open_items` for each open item.
struct Extra {
    id: i64,
    attempts: u32,
    pr_number: Option<i64>,
    pr_url: Option<String>,
    snapshot_id: Option<i64>,
    pipeline: String,
}

/// A store's open items, as the cards that need the person and the cards
/// that are running, each in the store's order.
pub fn cards(store: &Store) -> Result<(Vec<Card>, Vec<Card>)> {
    let items = store.open_items()?;
    let decisions = store.pending_decisions()?;
    let conn = store.conn();
    let mut stmt = conn.prepare(
        "SELECT key, id, step_attempts, pr_number, snapshot_id, pipeline, pr_url
         FROM items WHERE state IN ('open', 'blocked')",
    )?;
    let extras: HashMap<String, Extra> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Extra {
                    id: r.get(1)?,
                    attempts: r.get::<_, i64>(2)?.max(0) as u32,
                    pr_number: r.get(3)?,
                    snapshot_id: r.get(4)?,
                    pipeline: r.get(5)?,
                    pr_url: r.get(6)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut pipelines: HashMap<(i64, String), Option<Pipeline>> = HashMap::new();
    let mut needs_you = Vec::new();
    let mut running = Vec::new();
    for item in items {
        let extra = extras.get(&item.key);
        let pr = extra.and_then(|e| pr_page(e.pr_number, e.pr_url.as_deref()));
        if item.waiting_on.starts_with("you") {
            let decision = decisions.iter().find(|d| d.item == item.key);
            let label = match decision {
                Some(d) if d.worker_question.is_some() => "question for you".to_string(),
                Some(d) => waits_for_you(&d.step),
                None if item.waiting_on.contains("paused") => "paused".to_string(),
                None => "blocked; start or cancel it".to_string(),
            };
            needs_you.push(Card {
                key: item.key,
                title: item.title,
                step: item.step,
                label,
                progress: None,
                pr,
            });
            continue;
        }
        let pipeline = extra.and_then(|e| {
            let sid = e.snapshot_id?;
            pipelines
                .entry((sid, e.pipeline.clone()))
                .or_insert_with(|| {
                    crate::snapshot::load(conn, sid)
                        .ok()
                        .and_then(|rules| rules.pipeline(&e.pipeline).ok())
                })
                .clone()
        });
        let line = pipeline.as_ref().map(main_line).unwrap_or_default();
        let progress = match (&item.step, extra) {
            _ if line.is_empty() => None,
            (None, _) => Some(Progress {
                done: 0,
                of: line.len(),
            }),
            (Some(step), Some(e)) => Some(Progress {
                done: position(conn, e.id, step, &line)?,
                of: line.len(),
            }),
            (Some(step), None) => line.iter().position(|s| s == step).map(|done| Progress {
                done,
                of: line.len(),
            }),
        };
        let step = pipeline
            .as_ref()
            .zip(item.step.as_deref())
            .and_then(|(p, id)| p.steps.iter().find(|s| s.id == id));
        let label = if item.state == "blocked" {
            format!("waiting for {}", item.waiting_on)
        } else if let Some(s) = step {
            running_label(
                s,
                extra.map(|e| e.attempts).unwrap_or(0),
                extra.and_then(|e| e.pr_number),
            )
        } else {
            item.step
                .clone()
                .unwrap_or_else(|| "not started".to_string())
        };
        running.push(Card {
            key: item.key,
            title: item.title,
            step: item.step,
            label,
            progress,
            pr,
        });
    }
    Ok((needs_you, running))
}

/// "plan waiting for you" (at `approve-plan`), "needs your attention".
pub fn waits_for_you(step: &str) -> String {
    if step == "needs-attention" {
        return "needs your attention".to_string();
    }
    let what = step.strip_prefix("approve-").unwrap_or(step);
    format!("{} waiting for you", what.replace(['-', '_'], " "))
}

/// Where a running item is: its step, with the try when the step has been
/// entered again, or the PR it watches.
pub fn running_label(step: &crate::pipeline::Step, attempts: u32, pr: Option<i64>) -> String {
    if let (Some(Kind::Watch), Some(n)) = (step.kind(), pr) {
        return format!("watching PR #{n}");
    }
    match step.max_attempts {
        Some(max) if attempts > 0 => {
            format!("{} · try {} of {max}", step.id, (attempts + 1).min(max))
        }
        _ => step.id.clone(),
    }
}

/// Results that move an item forward on its pipeline's main line, most
/// telling first.
const FORWARD: &[&str] = &[
    "created",
    "planned",
    "done",
    "approved",
    "synced",
    "opened",
    "pushed",
    "replied",
    "requested",
    "merged",
    "passed",
    "success",
    "ok",
];

/// A pipeline's main line: from its first step, the steps an item goes
/// through when every step succeeds, up to the first `done` step, leaving
/// out the person's own steps (an approval). Each step
/// follows the route of the first result in `FORWARD` it has; a step with
/// none follows its route to the nearest later step. The shipped delivery
/// pipeline's line is worktree, implement, review, sync, publish, reply-pr
/// and watch-pr.
pub fn main_line(pipeline: &Pipeline) -> Vec<String> {
    let index: HashMap<&str, usize> = pipeline
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect();
    let mut line = Vec::new();
    let mut seen = Vec::new();
    let Some(mut at) = pipeline.steps.first() else {
        return line;
    };
    loop {
        if at.kind() == Some(Kind::Done) || seen.contains(&at.id) {
            break;
        }
        seen.push(at.id.clone());
        // The person's steps show under "Needs you", not on the bar.
        if at.kind() != Some(Kind::Person) {
            line.push(at.id.clone());
        }
        let here = index[at.id.as_str()];
        let next = FORWARD
            .iter()
            .find_map(|r| at.routes.get(*r))
            .and_then(|to| index.get(to.as_str()).copied())
            .or_else(|| {
                at.routes
                    .values()
                    .filter_map(|to| index.get(to.as_str()).copied())
                    .filter(|&i| i > here)
                    .min()
            });
        match next {
            Some(i) => at = &pipeline.steps[i],
            None => break,
        }
    }
    line
}

/// Where on the main line an item is: its step's place there, or for a step
/// off the line (a person step, a side step), the place of the last step on
/// the line it entered.
fn position(
    conn: &rusqlite::Connection,
    item_id: i64,
    step: &str,
    line: &[String],
) -> Result<usize> {
    if let Some(i) = line.iter().position(|s| s == step) {
        return Ok(i);
    }
    let mut stmt = conn.prepare("SELECT step FROM entries WHERE item_id = ?1 ORDER BY id DESC")?;
    let steps = stmt.query_map([item_id], |r| r.get::<_, String>(0))?;
    for s in steps {
        let s = s?;
        if let Some(i) = line.iter().position(|l| *l == s) {
            return Ok(i);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery() -> Pipeline {
        Pipeline::parse(crate::templates::DELIVERY).unwrap()
    }

    #[test]
    fn delivery_main_line() {
        // The shipped pipeline as it is: from the worktree to the PR watch,
        // through implement and review, with no person step on the bar.
        let p = delivery();
        let line = main_line(&p);
        assert_eq!(line.first().map(String::as_str), Some("worktree"));
        assert_eq!(line.last().map(String::as_str), Some("watch-pr"));
        for want in ["implement", "review", "sync", "publish", "reply-pr"] {
            assert!(
                line.iter().any(|s| s == want),
                "{want} missing from {line:?}"
            );
        }
        for s in &line {
            let step = p.steps.iter().find(|x| &x.id == s).unwrap();
            assert_ne!(step.kind(), Some(Kind::Person), "{line:?}");
        }
    }

    #[test]
    fn the_shipped_delivery_bar() {
        // The plan step is on the bar; the person's approval of it stays
        // off it, and shows under Needs you as "plan waiting for you".
        assert_eq!(
            main_line(&delivery()),
            [
                "worktree",
                "plan",
                "implement",
                "review",
                "sync",
                "publish",
                "reply-pr",
                "watch-pr"
            ]
        );
    }

    #[test]
    fn a_line_without_known_results_follows_the_file_order() {
        let p = Pipeline::parse(
            "name: X
steps:
  - id: a
    kind: script
    run: eom:worktree@1
    routes: { yes: c, no: b }
  - id: b
    kind: person
    results: [go]
    routes: { go: c }
  - id: c
    kind: agent
    role: implementer
    action: implement
    routes: { done: a }
  - id: end
    kind: done
    outcome: success
",
        )
        .unwrap();
        // `a` goes on to the nearest later step, `b`, the person's, which
        // stays off the bar; `c`'s `done` loops back, which ends the line.
        assert_eq!(main_line(&p), ["a", "c"]);
    }

    #[test]
    fn labels() {
        let p = delivery();
        let step = |id: &str| p.steps.iter().find(|s| s.id == id).unwrap();
        assert_eq!(running_label(step("implement"), 0, None), "implement");
        assert_eq!(
            running_label(step("implement"), 1, None),
            "implement · try 2 of 3"
        );
        assert_eq!(
            running_label(step("implement"), 7, None),
            "implement · try 3 of 3"
        );
        assert_eq!(running_label(step("review"), 2, None), "review");
        assert_eq!(
            running_label(step("watch-pr"), 0, Some(93)),
            "watching PR #93"
        );
        assert_eq!(running_label(step("watch-pr"), 0, None), "watch-pr");
        assert_eq!(waits_for_you("plan"), "plan waiting for you");
        assert_eq!(waits_for_you("approve-plan"), "plan waiting for you");
        assert_eq!(waits_for_you("mark-ready"), "mark ready waiting for you");
        assert_eq!(waits_for_you("needs-attention"), "needs your attention");
    }

    #[test]
    fn a_pr_page_is_the_items_own_pr_on_its_forge() {
        let page = |url: &str| pr_page(Some(93), Some(url)).map(|p| p.url);
        for url in [
            "https://github.com/rockarxiv/eo-mini/pull/93",
            "https://gitlab.com/group/sub.group/my_app/-/merge_requests/93",
            "https://git.example.com:8443/gitlab/team/app/-/merge_requests/93",
        ] {
            assert_eq!(page(url).as_deref(), Some(url));
        }
        for url in [
            "",
            "file:///etc/passwd",
            "http://github.com/a/b/pull/93",
            "javascript:alert(1)//a/b/pull/93",
            "https:///a/b/pull/93",
            "https://github.com",
            "https://github.com/pull/93",
            // Another PR, or more than the PR's page.
            "https://github.com/a/b/pull/9",
            "https://github.com/a/b/pull/93/files",
            "https://github.com/a/b/pull/93?x=1",
            "https://evil.example/?next=/a/b/pull/93",
            "https://evil.example/#/a/b/pull/93",
            // Another host behind a name, an odd port, a way out of the path.
            "https://github.com@evil.example/a/b/pull/93",
            "https://github.com:x/a/b/pull/93",
            "https://github.com/a/../pull/93",
            "https://github.com/a//pull/93",
            "https://github.com/a/%2e%2e/pull/93",
            "https://github.com/a/b c/pull/93",
            "https://github.com\\evil/a/b/pull/93",
            "https://github.com/a/b/pull/93\n",
        ] {
            assert_eq!(page(url), None, "{url}");
        }
        assert_eq!(pr_page(None, Some("https://github.com/a/b/pull/93")), None);
        assert_eq!(pr_page(Some(93), None), None);
        assert_eq!(
            pr_page(Some(0), Some("https://github.com/a/b/pull/0")),
            None
        );
    }

    #[test]
    fn summary_names_the_project() {
        let card = |k: &str| Card {
            key: k.into(),
            title: "t".into(),
            step: None,
            label: "l".into(),
            progress: None,
            pr: None,
        };
        let mut o = Overview::default();
        assert_eq!(o.summary(), "No projects yet");
        o.projects.push(ProjectView {
            id: "a".into(),
            name: "eo-mini".into(),
            needs_you: vec![card("A-1")],
            running: vec![card("A-2"), card("A-3")],
        });
        assert_eq!(o.summary(), "eo-mini · 3 active");
        assert_eq!((o.active(), o.needing_you()), (3, 1));
        o.projects.push(ProjectView {
            id: "b".into(),
            name: "web".into(),
            ..ProjectView::default()
        });
        assert_eq!(o.summary(), "eo-mini · 3 active");
        o.projects[1].running.push(card("W-1"));
        assert_eq!(o.summary(), "2 projects · 4 active");
    }
}
