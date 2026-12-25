//! `eom stats`: what EO Mini has done, in numbers: items finished, problems
//! the reviewer and the checks caught before a pull request opened, tries
//! and review rounds. In total, per project, per repository and per item.
//!
//! Every number is counted from what the stores already hold and nothing is
//! estimated. What was caught comes from the event log, whose order says
//! what happened before the item's first pull request; tries and review
//! rounds come from the orders. It only reads.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use crate::pipeline::{self, Kind, Pipeline, Step};
use crate::project::{Found, Project};
use crate::registry::{ProjectRow, Registry, RepoRow};
use crate::store::Store;

/// What the reviewer and EO Mini's checks caught.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Caught {
    /// Changes the reviewer asked for, each one it listed.
    pub review_changes: usize,
    /// Test runs that failed. How many tests failed in a run isn't recorded.
    pub failed_tests: usize,
    /// Check runs that failed on something else: a secret, an edit to the
    /// rules, a hook.
    pub failed_checks: usize,
}

impl Caught {
    fn add(&mut self, o: &Caught) {
        self.review_changes += o.review_changes;
        self.failed_tests += o.failed_tests;
        self.failed_checks += o.failed_checks;
    }

    fn is_empty(&self) -> bool {
        *self == Caught::default()
    }

    /// "2 changes the reviewer asked for, 1 failed test run and 0 other failed checks".
    fn words(&self) -> String {
        format!(
            "{} the reviewer asked for, {} and {}",
            count(self.review_changes, "change", "changes"),
            count(self.failed_tests, "failed test run", "failed test runs"),
            count(
                self.failed_checks,
                "other failed check",
                "other failed checks"
            ),
        )
    }
}

/// How an item stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Finished,
    Abandoned,
    Open,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Finished => "finished",
            State::Abandoned => "abandoned",
            State::Open => "open",
        }
    }
}

/// One item's numbers.
#[derive(Debug, Clone, Serialize)]
pub struct ItemStats {
    pub key: String,
    pub title: String,
    /// Its repository's name in the project.
    pub repo: String,
    pub state: State,
    pub pr_number: Option<i64>,
    pub pr_url: Option<String>,
    /// Before its first pull request opened, or at all for an item that
    /// never had one.
    pub caught_before_pr: Caught,
    pub caught_after_pr: Caught,
    /// How often an implementer worked on it: each turn that ended with its
    /// work, each that ended with no answer, and the one at work now. A turn
    /// that ended with a question to the person, or with its agent session,
    /// isn't one. None when the item's rules can't be read.
    pub tries: Option<usize>,
    /// How often it was reviewed: each time it reached a review step and got
    /// a verdict there. None as for `tries`.
    pub review_rounds: Option<usize>,
}

/// One item's numbers with the project it's in.
#[derive(Debug, Clone, Serialize)]
pub struct ItemView {
    pub project: String,
    #[serde(flatten)]
    pub item: ItemStats,
}

/// The numbers of a group of items added up.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Numbers {
    pub items: usize,
    pub finished: usize,
    pub abandoned: usize,
    pub open: usize,
    pub caught_before_pr: Caught,
    pub caught_after_pr: Caught,
    pub tries: usize,
    pub review_rounds: usize,
    /// Per finished item, over those whose tries are known. None without one.
    pub average_tries: Option<f64>,
    pub average_review_rounds: Option<f64>,
}

impl Numbers {
    fn of<'a>(items: impl IntoIterator<Item = &'a ItemStats>) -> Numbers {
        let mut n = Numbers::default();
        let (mut known, mut tries, mut rounds) = (0, 0, 0);
        for i in items {
            n.items += 1;
            match i.state {
                State::Finished => n.finished += 1,
                State::Abandoned => n.abandoned += 1,
                State::Open => n.open += 1,
            }
            n.caught_before_pr.add(&i.caught_before_pr);
            n.caught_after_pr.add(&i.caught_after_pr);
            n.tries += i.tries.unwrap_or(0);
            n.review_rounds += i.review_rounds.unwrap_or(0);
            if let (State::Finished, Some(t), Some(r)) = (i.state, i.tries, i.review_rounds) {
                known += 1;
                tries += t;
                rounds += r;
            }
        }
        // One decimal, in the JSON as in the text.
        let average =
            |sum: usize| (known > 0).then(|| (sum as f64 / f64::from(known) * 10.0).round() / 10.0);
        n.average_tries = average(tries);
        n.average_review_rounds = average(rounds);
        n
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoStats {
    pub name: String,
    #[serde(flatten)]
    pub numbers: Numbers,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStats {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub numbers: Numbers,
    pub repos: Vec<RepoStats>,
    /// Oldest first.
    pub items: Vec<ItemStats>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Stats {
    pub total: Numbers,
    pub projects: Vec<ProjectStats>,
    /// One plain sentence per project or item left out of a number because
    /// it couldn't be read.
    pub problems: Vec<String>,
}

/// The numbers of every registered project, or of the project and the
/// repository named.
pub fn read(project: Option<&str>, repo: Option<&str>) -> Result<Stats> {
    let reg = Registry::open_read_only()?
        .ok_or_else(|| anyhow!("no EO Mini project is registered yet"))?;
    let rows = match project {
        Some(p) => vec![reg.project(p)?.ok_or_else(|| {
            anyhow!("there's no EO Mini project named {p}. See `eom project list`.")
        })?],
        None => reg.projects()?,
    };
    let mut out = Stats::default();
    for row in rows {
        match read_project(&row, reg.repos(&row.id)?, repo) {
            Ok(Some(p)) => {
                out.problems
                    .extend(p.items.iter().filter(|i| i.tries.is_none()).map(|i| {
                        format!(
                            "Can't read the rules {} in {} ran on, so its tries and review rounds aren't counted.",
                            i.key, p.name
                        )
                    }));
                out.projects.push(p);
            }
            Ok(None) => {}
            Err(e) => out
                .problems
                .push(format!("Can't read {}: {e:#}.", row.name)),
        }
    }
    if let Some(r) = repo
        && out.projects.is_empty()
        && out.problems.is_empty()
    {
        bail!(
            "{} has no repository named {r}. See `eom project list`.",
            project.map_or("no EO Mini project".to_string(), |p| format!(
                "the project {p}"
            ))
        );
    }
    out.total = Numbers::of(out.projects.iter().flat_map(|p| &p.items));
    Ok(out)
}

/// One item's numbers. Without a project named, the one `dir` is in goes
/// first when several have the key.
pub fn item(dir: &Path, key: &str, project: Option<&str>) -> Result<ItemView> {
    let stats = read(project, None)?;
    let mut found: Vec<(&ProjectStats, &ItemStats)> = stats
        .projects
        .iter()
        .flat_map(|p| p.items.iter().map(move |i| (p, i)))
        .filter(|(_, i)| i.key == key)
        .collect();
    if found.len() > 1
        && let Found::Project(here) = Project::find_for_session(dir, None).0
        && let Some(r) = &here.registered
        && let Some(at) = found.iter().position(|(p, _)| p.id == r.project.id)
    {
        found = vec![found[at]];
    }
    match found.as_slice() {
        [(p, i)] => Ok(ItemView {
            project: p.name.clone(),
            item: (*i).clone(),
        }),
        [] => {
            let unread = if stats.problems.is_empty() {
                String::new()
            } else {
                format!(" {}", stats.problems.join(" "))
            };
            bail!("there's no item {key} in the projects EO Mini can read here.{unread}")
        }
        many => bail!(
            "{key} is in {} projects ({}). Name one with --project.",
            many.len(),
            many.iter()
                .map(|(p, _)| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// One project's numbers; `None` when it has no repository named `only`.
fn read_project(
    row: &ProjectRow,
    repos: Vec<RepoRow>,
    only: Option<&str>,
) -> Result<Option<ProjectStats>> {
    let mut names: Vec<String> = repos.into_iter().map(|r| r.name).collect();
    // A project made with `project_create` has no store until its first item.
    let path = row.store_dir.join("store.db");
    let mut items = if path.exists() {
        let store = Store::open_read_only(&path)?;
        store.ensure_usable()?;
        read_items(&store, names.first().map(String::as_str))?
    } else {
        Vec::new()
    };
    // Items of a repository since taken out of the project still count.
    for i in &items {
        if !names.contains(&i.repo) {
            names.push(i.repo.clone());
        }
    }
    if let Some(r) = only {
        names.retain(|n| n == r);
        if names.is_empty() {
            return Ok(None);
        }
        items.retain(|i| i.repo == r);
    }
    Ok(Some(ProjectStats {
        id: row.id.clone(),
        name: row.name.clone(),
        numbers: Numbers::of(&items),
        repos: names
            .into_iter()
            .map(|name| RepoStats {
                numbers: Numbers::of(items.iter().filter(|i| i.repo == name)),
                name,
            })
            .collect(),
        items,
    }))
}

/// What a step's worker does, for counting its turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Implements,
    Reviews,
    Other,
}

fn work_of(step: &Step) -> Work {
    match step.role.as_deref() {
        Some("implementer") => Work::Implements,
        Some("reviewer") => Work::Reviews,
        Some("planner" | pipeline::DRIVER_ROLE) => Work::Other,
        // An agent step that names no role is the implementer's.
        None if step.kind() == Some(Kind::Agent) => Work::Implements,
        // A role or a kind of step this code doesn't know by name: by what
        // the step does.
        _ if step.verify.as_ref().is_some_and(|v| !v.is_empty()) => Work::Implements,
        _ if step.routes.contains_key("approved") => Work::Reviews,
        _ => Work::Other,
    }
}

/// Every item in a store, oldest first. `first_repo` holds the items made
/// before items had a repository.
fn read_items(store: &Store, first_repo: Option<&str>) -> Result<Vec<ItemStats>> {
    // One transaction, so an item that moves on meanwhile isn't half counted.
    let tx = store.conn().unchecked_transaction()?;
    let mut items: Vec<ItemStats> = Vec::new();
    let mut at: HashMap<i64, usize> = HashMap::new();
    let mut rules: HashMap<i64, (Option<i64>, String)> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, key, title, repo, state, outcome, pr_number, pr_url, snapshot_id, pipeline
             FROM items ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let state: String = r.get(4)?;
            let outcome: Option<String> = r.get(5)?;
            at.insert(id, items.len());
            rules.insert(id, (r.get(8)?, r.get(9)?));
            items.push(ItemStats {
                key: r.get(1)?,
                title: r.get(2)?,
                repo: r
                    .get::<_, Option<String>>(3)?
                    .or_else(|| first_repo.map(str::to_string))
                    .unwrap_or_default(),
                state: match (state.as_str(), outcome.as_deref()) {
                    ("done", Some("success")) => State::Finished,
                    ("done", _) => State::Abandoned,
                    _ => State::Open,
                },
                pr_number: r.get(6)?,
                pr_url: r.get(7)?,
                caught_before_pr: Caught::default(),
                caught_after_pr: Caught::default(),
                tries: Some(0),
                review_rounds: Some(0),
            });
        }
    }

    // Tries and review rounds, and how many changes each review asked for.
    // Several verdicts on one entry into a step, as a group's members give,
    // are one round. An answer a group kept from an earlier visit was never
    // leased (generation 0) and says nothing new.
    let mut reviewed: HashSet<i64> = HashSet::new();
    let mut asked_for: HashMap<String, usize> = HashMap::new();
    let mut pipelines: HashMap<(i64, String), Option<Pipeline>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT o.token_id, o.item_id, o.step, o.state, o.result, o.answer,
                    (SELECT COUNT(*) FROM leases l WHERE l.order_id = o.id AND l.counts_as_attempt = 1),
                    COALESCE(o.entry_id, -o.id), o.generation
             FROM orders o ORDER BY o.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let item_id: i64 = r.get(1)?;
            let Some(&i) = at.get(&item_id) else { continue };
            let (step, state): (String, String) = (r.get(2)?, r.get(3)?);
            if r.get::<_, Option<String>>(4)?.as_deref() == Some("changes_requested") {
                let answer: Value = r
                    .get::<_, Option<String>>(5)?
                    .and_then(|a| serde_json::from_str(&a).ok())
                    .unwrap_or_default();
                // A project's own action may name no single changes.
                let n = answer["changes"].as_array().map_or(1, |c| c.len().max(1));
                asked_for.insert(r.get(0)?, n);
            }
            let (snapshot, name) = &rules[&item_id];
            let pipeline = snapshot.and_then(|sid| {
                pipelines
                    .entry((sid, name.clone()))
                    .or_insert_with(|| {
                        crate::snapshot::load(&tx, sid)
                            .and_then(|rules| rules.pipeline(name))
                            .ok()
                    })
                    .as_ref()
            });
            let Some(s) = pipeline.and_then(|p| p.step(&step)) else {
                items[i].tries = None;
                items[i].review_rounds = None;
                continue;
            };
            let answered = usize::from(state == "submitted");
            let (tries, rounds) = match work_of(s) {
                Work::Implements => {
                    let running = matches!(state.as_str(), "leased" | "release_pending");
                    let silent: i64 = r.get(6)?;
                    (answered + usize::from(running) + silent.max(0) as usize, 0)
                }
                Work::Reviews if answered > 0 && r.get::<_, i64>(8)? > 0 => {
                    (0, usize::from(reviewed.insert(r.get(7)?)))
                }
                Work::Reviews => (0, 0),
                Work::Other => (0, 0),
            };
            let item = &mut items[i];
            item.tries = item.tries.map(|t| t + tries);
            item.review_rounds = item.review_rounds.map(|t| t + rounds);
        }
    }

    // What was caught, in the order it happened.
    let mut has_pr: HashMap<i64, bool> = HashMap::new();
    let mut stmt = tx.prepare(
        "SELECT item_id, kind, data FROM events
         WHERE item_id IS NOT NULL AND kind IN ('submitted', 'verify_failed', 'pushed', 'pr_opened')
         ORDER BY id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let item_id: i64 = r.get(0)?;
        let Some(&i) = at.get(&item_id) else { continue };
        let kind: String = r.get(1)?;
        let data: Value = serde_json::from_str(&r.get::<_, String>(2)?)
            .with_context(|| format!("an event of {} can't be read", items[i].key))?;
        let has_pr = has_pr.entry(item_id).or_default();
        let caught = if *has_pr {
            &mut items[i].caught_after_pr
        } else {
            &mut items[i].caught_before_pr
        };
        match kind.as_str() {
            "pr_opened" => *has_pr = true,
            // The branch already had a pull request someone else opened.
            "pushed" => *has_pr |= data["pr"].is_i64(),
            "verify_failed" => {
                // One run can fail its tests and another check.
                let failed = |tests: bool| {
                    data["failed"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|c| (c.as_str() == Some("tests")) == tests)
                        .count()
                };
                caught.failed_tests += failed(true);
                caught.failed_checks += failed(false);
            }
            _ if data["result"] == "changes_requested" => {
                let token = data["order"].as_str().unwrap_or_default();
                let id = token.split('.').next().unwrap_or_default();
                caught.review_changes += asked_for.get(id).copied().unwrap_or(1);
            }
            _ => {}
        }
    }
    Ok(items)
}

// ---------------------------------------------------------------- text

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Rows under their headings: the columns in `left` go to the left, the rest,
/// numbers, to the right.
fn table(rows: &[Vec<String>], left: &[usize]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            let cells = rows.iter().filter_map(|r| r.get(c));
            cells.map(|s| s.chars().count()).max().unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(c, cell)| {
                let w = widths[c];
                if left.contains(&c) {
                    format!("{cell:<w$}")
                } else {
                    format!("{cell:>w$}")
                }
            })
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out
}

const NUMBER_HEADINGS: [&str; 5] = [
    "Review changes",
    "Failed tests",
    "Other checks",
    "Tries",
    "Review rounds",
];

const LEGEND: &str = "Review changes, Failed tests and Other checks are what was caught before an item's pull request opened.";

fn numbers_row(name: String, n: &Numbers) -> Vec<String> {
    let c = &n.caught_before_pr;
    let numbers = [
        n.finished,
        n.abandoned,
        n.open,
        c.review_changes,
        c.failed_tests,
        c.failed_checks,
        n.tries,
        n.review_rounds,
    ];
    let mut row = vec![name];
    row.extend(numbers.map(|v| v.to_string()));
    row
}

/// The text `eom stats` prints. `scoped` when a project or a repository was
/// named: then each item gets a line too.
pub fn render(s: &Stats, scoped: bool) -> String {
    let t = &s.total;
    let mut out = String::new();
    let whose = match s.projects.as_slice() {
        [p] => match p.repos.as_slice() {
            [r] if scoped => place(&p.name, &r.name),
            _ => p.name.clone(),
        },
        many => count(many.len(), "project", "projects"),
    };
    if s.projects.is_empty() && !s.problems.is_empty() {
        // Only the sentences below that say why nothing could be read.
    } else if t.items == 0 {
        out.push_str(&format!("No items yet in {whose}.\n"));
    } else {
        out.push_str(&format!(
            "EO Mini finished {} in {whose}. {} abandoned, {} open.\n",
            count(t.finished, "item", "items"),
            t.abandoned,
            t.open
        ));
        out.push_str(&format!(
            "Caught before a pull request opened: {}.\n",
            t.caught_before_pr.words()
        ));
        if !t.caught_after_pr.is_empty() {
            out.push_str(&format!(
                "Caught after it opened: {}.\n",
                t.caught_after_pr.words()
            ));
        }
        if let (Some(tries), Some(rounds)) = (t.average_tries, t.average_review_rounds) {
            out.push_str(&format!(
                "On average a finished item took {tries:.1} tries and {rounds:.1} review rounds.\n"
            ));
        }
        out.push('\n');
        out.push_str(&groups(s));
        out.push('\n');
        if scoped {
            out.push_str(&item_lines(s));
            out.push('\n');
        }
        out.push_str(LEGEND);
        out.push('\n');
        if !scoped {
            out.push_str("For each item's numbers: `eom stats --project NAME`, `eom stats --repo NAME` or `eom stats ITEM`.\n");
        }
    }
    for p in &s.problems {
        out.push_str(p);
        out.push('\n');
    }
    out
}

/// A repository with the project it's in: "shop / web", or only "web" when
/// both have that name.
fn place(project: &str, repo: &str) -> String {
    if project == repo {
        project.to_string()
    } else {
        format!("{project} / {repo}")
    }
}

/// A line per project with its repositories under it, one line for both
/// where there's only one repository, and the total.
fn groups(s: &Stats) -> String {
    let mut headings = vec!["Project", "Finished", "Abandoned", "Open"];
    headings.extend(NUMBER_HEADINGS);
    let mut rows = vec![headings.into_iter().map(str::to_string).collect()];
    for p in &s.projects {
        if let [r] = p.repos.as_slice() {
            rows.push(numbers_row(place(&p.name, &r.name), &p.numbers));
            continue;
        }
        rows.push(numbers_row(p.name.clone(), &p.numbers));
        for r in &p.repos {
            rows.push(numbers_row(format!("  {}", r.name), &r.numbers));
        }
    }
    if s.projects.len() > 1 {
        rows.push(numbers_row("Total".into(), &s.total));
    }
    table(&rows, &[0])
}

/// A line per item of the projects shown.
fn item_lines(s: &Stats) -> String {
    let mut headings = vec!["Item", "State", "Repository"];
    headings.extend(NUMBER_HEADINGS);
    headings.push("Title");
    let mut rows = vec![headings.into_iter().map(str::to_string).collect()];
    for p in &s.projects {
        for i in &p.items {
            let c = &i.caught_before_pr;
            rows.push(vec![
                i.key.clone(),
                i.state.word().into(),
                if s.projects.len() > 1 {
                    place(&p.name, &i.repo)
                } else {
                    i.repo.clone()
                },
                c.review_changes.to_string(),
                c.failed_tests.to_string(),
                c.failed_checks.to_string(),
                known(i.tries),
                known(i.review_rounds),
                i.title.clone(),
            ]);
        }
    }
    table(&rows, &[0, 1, 2, 8])
}

fn known(v: Option<usize>) -> String {
    v.map_or("?".to_string(), |v| v.to_string())
}

/// The text `eom stats ITEM` prints.
pub fn render_item(v: &ItemView) -> String {
    let (project, i) = (&v.project, &v.item);
    let mut out = format!(
        "{}  {}\n{} in {project}, repository {}.\n",
        i.key,
        i.title,
        match i.state {
            State::Finished => "Finished",
            State::Abandoned => "Abandoned",
            State::Open => "Open",
        },
        i.repo
    );
    match (&i.pr_url, i.pr_number) {
        (Some(url), _) => out.push_str(&format!("Pull request: {url}\n")),
        (None, Some(n)) => out.push_str(&format!("Pull request: #{n}\n")),
        (None, None) => out.push_str("No pull request.\n"),
    }
    out.push_str(&format!(
        "Caught before a pull request opened: {}.\n",
        i.caught_before_pr.words()
    ));
    if !i.caught_after_pr.is_empty() {
        out.push_str(&format!(
            "Caught after it opened: {}.\n",
            i.caught_after_pr.words()
        ));
    }
    match (i.tries, i.review_rounds) {
        (Some(t), Some(r)) => out.push_str(&format!("Tries: {t}. Review rounds: {r}.\n")),
        _ => out.push_str(
            "Its tries and review rounds aren't counted: the rules it ran on can't be read.\n",
        ),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn an_item(state: State, tries: Option<usize>, rounds: Option<usize>) -> ItemStats {
        ItemStats {
            key: "APP-1".into(),
            title: "Übergröße".into(),
            repo: "app".into(),
            state,
            pr_number: None,
            pr_url: None,
            caught_before_pr: Caught {
                review_changes: 2,
                failed_tests: 1,
                failed_checks: 0,
            },
            caught_after_pr: Caught::default(),
            tries,
            review_rounds: rounds,
        }
    }

    #[test]
    fn averages_are_over_finished_items_with_known_numbers() {
        let items = [
            an_item(State::Finished, Some(3), Some(2)),
            an_item(State::Finished, Some(2), Some(1)),
            an_item(State::Finished, Some(2), Some(1)),
            an_item(State::Finished, None, None),
            an_item(State::Open, Some(9), Some(9)),
            an_item(State::Abandoned, Some(1), Some(0)),
        ];
        let n = Numbers::of(&items);
        assert_eq!((n.items, n.finished, n.abandoned, n.open), (6, 4, 1, 1));
        assert_eq!((n.tries, n.review_rounds), (17, 13));
        assert_eq!(n.average_tries, Some(2.3));
        assert_eq!(n.average_review_rounds, Some(1.3));
        assert_eq!(n.caught_before_pr.review_changes, 12);
        assert_eq!(Numbers::of(&items[4..]).average_tries, None);
    }

    #[test]
    fn a_step_counts_by_its_role() {
        let p = Pipeline::parse(crate::templates::DELIVERY).unwrap();
        let work = |id: &str| work_of(p.step(id).unwrap());
        assert_eq!(work("implement"), Work::Implements);
        assert_eq!(work("review"), Work::Reviews);
        assert_eq!(work("plan"), Work::Other);
        assert_eq!(work("plan-replies"), Work::Other);
        // Roles this eom has no name for count by what their steps do.
        let own = |id: &str| {
            let mut s = p.step(id).unwrap().clone();
            s.role = Some("security".into());
            work_of(&s)
        };
        assert_eq!(own("implement"), Work::Implements);
        assert_eq!(own("review"), Work::Reviews);
        assert_eq!(own("plan-replies"), Work::Other);
        // So does a kind of step this eom doesn't know, with no role.
        let mut s = p.step("review").unwrap().clone();
        (s.kind, s.role) = ("panel".into(), None);
        assert_eq!(work_of(&s), Work::Reviews);
    }

    #[test]
    fn columns_line_up() {
        let rows = [["Item", "Tries", "Title"], ["Übergröße", "2", "x"]]
            .map(|r| r.map(str::to_string).to_vec());
        assert_eq!(
            table(&rows, &[0, 2]),
            "Item       Tries  Title\nÜbergröße      2  x\n"
        );
    }
}
