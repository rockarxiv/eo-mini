//! `eom item export`: writes one item to a file and pauses it here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::params;
use serde_json::{Value, json};

use super::file::{self, Blob};
use super::*;
use crate::git::Safe;
use crate::ids;
use crate::shipped::cleanup::worktree_snapshot;

/// Where this eom keeps the refs of a bundle while it writes or reads one.
/// The export's own id is in the name, so two at once don't meet.
pub(super) fn bundle_ref(export: &str, name: &str) -> String {
    format!("refs/eom/export/{export}/{name}")
}

/// Refs made for a bundle, gone when it is done.
struct Refs<'a> {
    repo: &'a Safe,
    names: Vec<String>,
}

impl Refs<'_> {
    fn add(&mut self, name: String, commit: &str) -> Result<()> {
        self.repo.run(&["update-ref", &name, commit])?;
        self.names.push(name);
        Ok(())
    }
}

impl Drop for Refs<'_> {
    fn drop(&mut self) {
        for n in &self.names {
            let _ = self.repo.try_run(&["update-ref", "-d", n]);
        }
    }
}

/// Deletes the bundle's temporary file.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn json_of(s: Option<String>) -> Option<Value> {
    s.map(|s| serde_json::from_str(&s).unwrap_or(Value::String(s)))
}

impl Engine {
    /// Exports an item to `to` (a file that doesn't exist yet, or a folder
    /// to put it in; the Downloads folder without one), and pauses it here.
    /// When anything fails, the item is as it was.
    pub fn export_item(
        &self,
        key: &str,
        to: Option<&Path>,
        quote: &str,
        channel: &str,
    ) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_export needs the person's own words, quoted");
        }
        // Orders whose worker is long gone are given back first.
        self.sweep_orders(self.now())?;
        let item = self.item(key)?;
        self.check_exportable(&item)?;
        let path = self.export_path(&item, to)?;

        // Paused in the same step that finds nothing running, so nothing can
        // start while the file is written.
        let was_paused = item.paused_at.is_some();
        let now = self.now();
        self.tx(|| {
            if let Some(what) = self.at_work(item.id)? {
                bail!(
                    "{key} can't be exported while {what}. Pause it (item_pause) so nothing new starts, let that end, then export it"
                );
            }
            self.conn().execute(
                "UPDATE items SET paused_at = ?1, paused_quote = ?2 WHERE id = ?3 AND paused_at IS NULL",
                params![now, "EO Mini is exporting it", item.id],
            )?;
            Ok(())
        })?;
        let written = self.write_export(&item, &path);
        let (manifest, size) = match written {
            Ok(w) => w,
            Err(e) => {
                if !was_paused {
                    self.conn().execute(
                        "UPDATE items SET paused_at = NULL, paused_quote = NULL WHERE id = ?1",
                        [item.id],
                    )?;
                }
                return Err(e.context(format!("{key} wasn't exported, and it's as it was")));
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let marked = self.tx(|| {
            self.conn().execute(
                "UPDATE items SET paused_quote = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    format!("exported to {name} on the person's word: {quote}"),
                    self.now(),
                    item.id
                ],
            )?;
            self.event(
                Some(item.id),
                "item_exported",
                json!({
                    "lineage": manifest.lineage,
                    "export": manifest.export,
                    "at": ids::format_ms(manifest.exported_at),
                    "file": path,
                    "size": size,
                    "quote": quote,
                    "channel": channel,
                }),
            )
        });
        if let Err(e) = marked {
            // A file with nothing here saying so could put the item in two
            // places; without the file there's only this one.
            let _ = std::fs::remove_file(&path);
            return Err(e.context(format!(
                "{key} wasn't exported; it's still here, paused: resume it to carry on"
            )));
        }
        let mut notes: Vec<String> = Vec::new();
        let waiting = self.waiting_for(item.id)?;
        if !waiting.is_empty() {
            notes.push(format!(
                "{} here {} for {key}, and won't start by itself while {key} goes on elsewhere.",
                waiting.join(", "),
                if waiting.len() == 1 { "waits" } else { "wait" }
            ));
        }
        if let Some(b) = &manifest.item.stacked_on {
            notes.push(format!(
                "It's stacked on {b}, which stays here. On the other computer its pull request targets {} while the remote has that branch, then the base branch.",
                manifest.item.base_branch.as_deref().unwrap_or("its branch")
            ));
        }
        if manifest.git.as_ref().is_some_and(|g| g.whole_history) {
            notes.push("The repository has no remote base branch to leave out, so the file holds its whole history.".into());
        }
        Ok(json!({
            "status": "exported",
            "item": key,
            "file": path,
            "size": size,
            "contains": contents(&manifest),
            "not_in_file": NOT_IN_FILE,
            "notes": notes,
            "rule": format!(
                "Tell the person where the file is, what it contains and what it doesn't, that anyone who has it can read all of that, and that {key} is paused here so it isn't worked in two places. On the other computer, in a clone of the same repository set up with EO Mini, `eom item import <file>` (or item_import) carries it on. If it never gets imported, item_resume with take_back carries it on here. Don't send the file anywhere yourself unless they ask."
            ),
        }))
    }

    fn check_exportable(&self, item: &Item) -> Result<()> {
        let key = &item.key;
        if item.state == "done" {
            bail!(
                "{key} already ended ({}), so there's nothing to carry on elsewhere",
                item.outcome.as_deref().unwrap_or("done")
            );
        }
        if item.state == "blocked" {
            bail!(
                "{key} hasn't started: it waits for {}, which another computer doesn't have. Export it once it has started, or take out what it waits for first (item_update, remove_blocked_by)",
                self.store.open_gates(item.id)?.join(", ")
            );
        }
        Ok(())
    }

    /// What is running for the item, if anything.
    fn at_work(&self, item_id: i64) -> Result<Option<String>> {
        let order: Option<String> = self
            .conn()
            .query_row(
                "SELECT step FROM orders WHERE item_id = ?1 AND state IN ('leased', 'release_pending') LIMIT 1",
                [item_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(step) = order {
            return Ok(Some(format!("a worker is on its {step} step")));
        }
        let job: Option<String> = self
            .conn()
            .query_row(
                "SELECT kind FROM jobs WHERE item_id = ?1 AND (state = 'running' OR (state = 'queued' AND kind = 'restore')) LIMIT 1",
                [item_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(job.map(|k| match k.as_str() {
            RESTORE_JOB => {
                "its worktree hasn't been put back together after its own import".to_string()
            }
            k => format!("its {k} job is running"),
        }))
    }

    /// The keys of the items here that wait for this one.
    fn waiting_for(&self, item_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT i.key FROM item_blockers b JOIN items i ON i.id = b.item_id
             WHERE b.blocker_id = ?1 AND i.state = 'blocked' ORDER BY i.id",
        )?;
        let rows = stmt.query_map([item_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn export_path(&self, item: &Item, to: Option<&Path>) -> Result<PathBuf> {
        let to = match to {
            Some(p) if p.is_dir() => p.to_path_buf(),
            Some(p) => {
                if !p
                    .parent()
                    .is_none_or(|d| d.as_os_str().is_empty() || d.is_dir())
                {
                    bail!("the folder of {} doesn't exist", p.display());
                }
                if p.exists() {
                    bail!(
                        "{} exists already, and an export never replaces a file; give another name",
                        p.display()
                    );
                }
                return Ok(p.to_path_buf());
            }
            None => dirs::download_dir()
                .filter(|d| d.is_dir())
                .or_else(dirs::home_dir)
                .ok_or_else(|| anyhow!("say where to put the file"))?,
        };
        let mut path = to.join(format!("{}.{EXTENSION}", item.key));
        let mut n = 2;
        while path.exists() {
            path = to.join(format!("{}-{n}.{EXTENSION}", item.key));
            n += 1;
        }
        Ok(path)
    }

    /// Reads the item and writes the file. Changes nothing in the store.
    fn write_export(&self, item: &Item, path: &Path) -> Result<(Manifest, u64)> {
        let export = ids::random_id("x_", 16);
        let mut manifest = self.manifest(item, &export)?;
        let mut blobs = Vec::new();
        for f in &mut manifest.attachments {
            f.blob = blobs.len();
            blobs.push(Blob::Bytes(self.conn().query_row(
                "SELECT content FROM attachments WHERE id = ?1",
                [&f.id],
                |r| r.get(0),
            )?));
        }
        for f in &mut manifest.worker_files {
            f.blob = blobs.len();
            blobs.push(Blob::Bytes(self.conn().query_row(
                "SELECT content FROM worker_files WHERE id = ?1",
                [&f.id],
                |r| r.get(0),
            )?));
        }
        let scratch = Scratch(self.data_dir.join(format!("{export}.bundle")));
        manifest.git = self.git_data(item, &export, &scratch.0)?;
        if let Some(g) = &mut manifest.git
            && scratch.0.exists()
        {
            let size = std::fs::metadata(&scratch.0)?.len();
            if size > file::MAX_BUNDLE {
                bail!(
                    "its code comes to {}, more than an export may hold",
                    crate::attachments::size_text(size as usize)
                );
            }
            g.blob = Some(blobs.len());
            blobs.push(Blob::File(scratch.0.clone()));
        }
        let text = serde_json::to_vec(&manifest)?;
        let size = file::write(path, &text, &blobs)?;
        Ok((manifest, size))
    }

    /// The item's branch and the edits its worktree holds, as a bundle at
    /// `to`. `None` before its branch is made.
    fn git_data(&self, item: &Item, export: &str, to: &Path) -> Result<Option<GitData>> {
        let ctx = self.item_repo(item)?;
        let repo = Safe::worktree(&ctx.repo.common_dir, &ctx.top());
        let branch = item.branch.clone().unwrap_or_default();
        let commit = |name: &str| {
            repo.try_run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{name}^{{commit}}"),
            ])
        };
        let Some(tip) = commit(&format!("refs/heads/{branch}")) else {
            return Ok(None);
        };
        let mut uncommitted = None;
        let mut uncommitted_files = 0;
        let mut merge = None;
        if let Some(path) = item.worktree.as_deref().map(Path::new)
            && path.is_dir()
            && let Some(admin) = crate::shipped::find_admin_dir(&ctx.repo.common_dir, path)
        {
            let wt = Safe::worktree(&admin, path);
            let on = wt.try_run(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
            if on.as_deref() != Some(branch.as_str()) {
                bail!(
                    "its worktree at {} is on {} instead of {branch}. Switch it back, then export it",
                    path.display(),
                    on.as_deref().unwrap_or("a detached commit")
                );
            }
            // Files copied in for the tests (`verify.copy`) aren't the item's,
            // and may well hold secrets.
            let copied = self.item_rules(item)?.rules.config()?.verify.copy;
            if let Some(s) = worktree_snapshot(&admin, path, &copied)?.filter(|s| s.uncommitted) {
                uncommitted_files = repo
                    .run(&["diff-tree", "-r", "--name-only", &s.head, &s.tree])?
                    .lines()
                    .count() as u64;
                uncommitted = Some(crate::shipped::cleanup::identity(repo.clone()).run(&[
                    "commit-tree",
                    &s.tree,
                    "-p",
                    &s.head,
                    "-m",
                    "EO Mini: a worktree's uncommitted files, for an export",
                ])?);
            }
            if let Ok(head) = std::fs::read_to_string(admin.join("MERGE_HEAD")) {
                merge = Some(MergeData {
                    head: head.lines().next().unwrap_or_default().trim().to_string(),
                    message: std::fs::read_to_string(admin.join("MERGE_MSG")).unwrap_or_default(),
                });
            }
        }

        // Left out: what the remote's base branch has, as this clone last saw
        // it. Whoever imports the file can fetch that.
        let base = &ctx.config.base_branch;
        let on_remote = commit(&format!("refs/remotes/origin/{base}"));
        let not = on_remote.as_ref().map(|c| format!("^{c}"));
        let mut refs = Refs {
            repo: &repo,
            names: Vec::new(),
        };
        let mut wanted: Vec<(&str, &str)> = vec![("tip", &tip)];
        if let Some(c) = &uncommitted {
            wanted.push(("uncommitted", c));
        }
        if let Some(m) = &merge {
            wanted.push(("merge", &m.head));
        }
        for (name, c) in wanted {
            // A ref whose commit is left out would only make git complain.
            let new = match &not {
                Some(not) => repo.run(&["rev-list", "--count", "-n", "1", c, not])? != "0",
                None => true,
            };
            if new {
                refs.add(bundle_ref(export, name), c)?;
            }
        }
        if !refs.names.is_empty() {
            let file = to.to_string_lossy().to_string();
            let mut args = vec!["bundle", "create", "--quiet", file.as_str()];
            args.extend(refs.names.iter().map(String::as_str));
            if let Some(not) = &not {
                args.push(not);
            }
            repo.run(&args).context("git couldn't bundle its branch")?;
        }
        let since = on_remote.clone().or_else(|| item.base_commit.clone());
        let commits = match since {
            Some(s) => repo
                .try_run(&["rev-list", "--count", &tip, &format!("^{s}")])
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            None => 0,
        };
        Ok(Some(GitData {
            tip,
            uncommitted,
            uncommitted_files,
            merge,
            commits,
            whole_history: on_remote.is_none(),
            blob: None,
        }))
    }

    /// The item's rows, with this computer's paths taken out.
    fn manifest(&self, item: &Item, export: &str) -> Result<Manifest> {
        let ctx = self.item_repo(item)?;
        let ir = self.item_rules(item)?;
        let (verify, _) = self.verify_paths(&item.key);
        let top = ctx.top();
        let home = dirs::home_dir();
        let mut known: Vec<(&Path, &'static str)> =
            vec![(&verify, VERIFY), (&top, REPO), (&self.data_dir, DATA)];
        if let Some(w) = item.worktree.as_deref() {
            known.push((Path::new(w), WORKTREE));
        }
        if let Some(h) = &home {
            known.push((h, "~"));
        }
        let paths = Paths::new(&known);
        let hide = |s: Option<String>| s.map(|s| paths.hide(&s));
        let hidden = |mut v: Value| {
            paths.hide_in(&mut v);
            v
        };
        let id = item.id;
        let conn = self.conn();
        macro_rules! rows {
            ($sql:expr, $f:expr) => {{
                let mut stmt = conn.prepare($sql)?;
                let rows = stmt
                    .query_map([id], $f)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            }};
        }

        let entries: Vec<EntryData> = rows!(
            "SELECT id, step, from_step, result, kind, payload, created_at FROM entries WHERE item_id = ?1 ORDER BY id",
            |r| Ok(EntryData {
                id: r.get(0)?,
                step: r.get(1)?,
                from_step: r.get(2)?,
                result: r.get(3)?,
                kind: r.get(4)?,
                payload: hidden(json_of(r.get(5)?).unwrap_or_default()),
                created_at: r.get(6)?,
            })
        );
        let orders: Vec<OrderData> = rows!(
            "SELECT id, token_id, step, entry_id, state, generation, answer, answer_generation, result, created_at, ended_at,
                    member, reviewed_commit
             FROM orders WHERE item_id = ?1 ORDER BY id",
            |r| Ok(OrderData {
                id: r.get(0)?,
                token_id: r.get(1)?,
                step: r.get(2)?,
                entry: r.get(3)?,
                state: r.get(4)?,
                generation: r.get(5)?,
                answer: json_of(r.get(6)?).map(hidden),
                answer_generation: r.get(7)?,
                result: r.get(8)?,
                created_at: r.get(9)?,
                ended_at: r.get(10)?,
                member: r.get(11)?,
                reviewed_commit: r.get(12)?,
            })
        );
        let decisions: Vec<DecisionData> = rows!(
            "SELECT id, step, order_id, question, worker_question, results, state, result, answer,
                    quote, channel, relayed, shown, created_at, decided_at
             FROM decisions WHERE item_id = ?1 ORDER BY created_at, rowid",
            |r| Ok(DecisionData {
                id: r.get(0)?,
                step: r.get(1)?,
                order: r.get(2)?,
                question: paths.hide(&r.get::<_, String>(3)?),
                worker_question: hide(r.get(4)?),
                results: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                state: r.get(6)?,
                result: r.get(7)?,
                answer: r.get(8)?,
                quote: r.get(9)?,
                channel: r.get(10)?,
                relayed: json_of(r.get(11)?).map(hidden),
                shown: hide(r.get(12)?),
                created_at: r.get(13)?,
                decided_at: r.get(14)?,
            })
        );
        let jobs: Vec<JobData> = rows!(
            "SELECT id, order_id, kind, spec, state, attempt, exit_status, result, cause, created_at, ended_at
             FROM jobs WHERE item_id = ?1 AND state NOT IN ('queued', 'running') ORDER BY created_at, rowid",
            |r| {
                let spec = json_of(r.get(3)?).unwrap_or_default();
                Ok(JobData {
                    id: r.get(0)?,
                    order: r.get(1)?,
                    kind: r.get(2)?,
                    script: spec["script"].as_str().unwrap_or_default().to_string(),
                    step: spec["step"].as_str().unwrap_or_default().to_string(),
                    state: r.get(4)?,
                    attempt: r.get(5)?,
                    exit_status: r.get(6)?,
                    result: r.get(7)?,
                    cause: r.get(8)?,
                    created_at: r.get(9)?,
                    ended_at: r.get(10)?,
                })
            }
        );
        let findings: Vec<FindingData> = rows!(
            "SELECT fingerprint, rule, path, line, preview, commit_sha, order_id, state, decision_id, created_at, updated_at
             FROM findings WHERE item_id = ?1 ORDER BY id",
            |r| Ok(FindingData {
                fingerprint: r.get(0)?,
                rule: r.get(1)?,
                path: r.get(2)?,
                line: r.get(3)?,
                preview: r.get(4)?,
                commit: r.get(5)?,
                order: r.get(6)?,
                state: r.get(7)?,
                decision: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        );
        let replies: Vec<ReplyData> = rows!(
            "SELECT comment_id, author, comment_url, body, state, decision_id, created_at, posted_at, url
             FROM replies WHERE item_id = ?1 ORDER BY id",
            |r| Ok(ReplyData {
                comment_id: r.get(0)?,
                author: r.get(1)?,
                comment_url: r.get(2)?,
                body: r.get(3)?,
                state: r.get(4)?,
                decision: r.get(5)?,
                created_at: r.get(6)?,
                posted_at: r.get(7)?,
                url: r.get(8)?,
            })
        );
        let watches: Vec<WatchData> = rows!(
            "SELECT step, state, since FROM watches WHERE item_id = ?1 ORDER BY step",
            |r| Ok(WatchData {
                step: r.get(0)?,
                state: hidden(json_of(r.get(1)?).unwrap_or_default()),
                since: r.get(2)?,
            })
        );
        let events: Vec<EventData> = rows!(
            "SELECT at, kind, data FROM events WHERE item_id = ?1 ORDER BY id",
            |r| Ok(EventData {
                at: r.get(0)?,
                kind: r.get(1)?,
                data: hidden(json_of(r.get(2)?).unwrap_or_default()),
            })
        );
        let attachments: Vec<FileData> = rows!(
            "SELECT id, name, size, added_at, added_with FROM attachments WHERE item_id = ?1 ORDER BY added_at, rowid",
            |r| Ok(FileData {
                id: r.get(0)?,
                name: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                added_at: r.get(3)?,
                added_with: r.get(4)?,
                blob: 0,
            })
        );
        let worker_files: Vec<WorkerFileData> = rows!(
            "SELECT id, name, note, step, role, size, added_at FROM worker_files WHERE item_id = ?1 ORDER BY added_at, rowid",
            |r| Ok(WorkerFileData {
                id: r.get(0)?,
                name: r.get(1)?,
                note: hide(Some(r.get(2)?)).unwrap_or_default(),
                step: r.get(3)?,
                role: r.get(4)?,
                size: r.get::<_, i64>(5)? as u64,
                added_at: r.get(6)?,
                blob: 0,
            })
        );
        let (fields, created_at): (Option<String>, i64) = conn.query_row(
            "SELECT fields, created_at FROM items WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        // The item it's stacked on stays behind; its branch is what counts.
        let stacked = item
            .stacked_on
            .map(|b| self.item_by_id(b))
            .transpose()?
            .filter(|b| !crate::branches::landed(b));
        let base_branch = stacked
            .as_ref()
            .and_then(crate::branches::remote_branch)
            .or_else(|| item.base_branch.clone());
        Ok(Manifest {
            export: export.to_string(),
            lineage: self
                .lineage(id)?
                .unwrap_or_else(|| ids::random_id("l_", 16)),
            exported_at: self.now(),
            schema: crate::store::SCHEMA_VERSION,
            project_id: self.project.config.project_id.clone(),
            key: item.key.clone(),
            repo: item.repo.clone(),
            forge: ctx.forge(),
            item: ItemData {
                title: item.title.clone(),
                body: item.body.clone(),
                fields: json_of(fields).unwrap_or_default(),
                pipeline: item.pipeline.clone(),
                step: item
                    .step
                    .clone()
                    .ok_or_else(|| anyhow!("{} isn't on a step yet", item.key))?,
                return_step: item.return_step.clone(),
                step_attempts: item.step_attempts,
                cycles: item.cycles,
                parked: item.parked,
                branch: item.branch.clone().unwrap_or_default(),
                base_branch,
                stacked_on: stacked.map(|b| b.key),
                ticket: item.ticket.clone(),
                base_commit: item.base_commit.clone(),
                last_verified_commit: item.last_verified_commit.clone(),
                last_reviewed_commit: item.last_reviewed_commit.clone(),
                approved_commit: item.approved_commit.clone(),
                pushed_commit: item.pushed_commit.clone(),
                pr_number: item.pr_number,
                pr_url: item.pr_url.clone(),
                pr_state: item.pr_state.clone(),
                pr_branch: item.pr_branch.clone(),
                test_profiles: item.test_profiles.clone(),
                ignore_checks: item.ignore_checks.clone(),
                reviewers: item.reviewers.clone(),
                created_at,
            },
            rules: ir.rules,
            git: None,
            work: self.queued_work(id, &paths)?,
            attachments,
            worker_files,
            entries,
            orders,
            decisions,
            jobs,
            findings,
            replies,
            watches,
            events,
        })
    }

    /// The job the item is waiting to have started, if it's one its step
    /// alone doesn't say.
    fn queued_work(&self, item_id: i64, paths: &Paths) -> Result<Work> {
        let row: Option<(String, Option<i64>, String)> = self
            .conn()
            .query_row(
                "SELECT kind, order_id, spec FROM jobs
                 WHERE item_id = ?1 AND state = 'queued' AND kind IN ('script', 'verify')
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind, order, spec)) = row else {
            return Ok(Work::Step);
        };
        if kind == "script" {
            return Ok(Work::Script);
        }
        let mut spec: Value = serde_json::from_str(&spec).unwrap_or_default();
        paths.hide_in(&mut spec["script_entry"]);
        let verify = &spec["input"]["verify"];
        Ok(Work::Verify {
            order,
            message: verify["message"].as_str().unwrap_or_default().to_string(),
            recheck: verify["recheck"].as_bool().unwrap_or(false),
            then: spec["then"].as_str().map(str::to_string),
            script_entry: spec.get("script_entry").filter(|e| !e.is_null()).cloned(),
        })
    }
}
