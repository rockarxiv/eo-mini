//! `eom item import`: takes an exported item on here, paused.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::params;
use serde_json::{Value, json};

use super::export::bundle_ref;
use super::file::{self, Reader};
use super::*;
use crate::git::Safe;
use crate::ids;
use crate::pipeline::{Kind, Pipeline, Step};
use crate::repos::RepoCtx;
use crate::shipped::{MergeInput, RestoreInput};

const DAMAGED: &str = "the export file is damaged or wasn't made by `eom item export`";

/// Where an import keeps the commits its worktree still needs. Its own id
/// is in the name, so two imports of one file don't share any.
fn import_ref(import: &str, name: &str) -> String {
    format!("refs/eom/import/{import}/{name}")
}

/// Text from the file, safe to print on a terminal.
fn printable(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\r')
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Reads an export file and says what it holds. Changes nothing.
pub fn inspect(path: &Path) -> Result<Value> {
    let (reader, m) = read(path)?;
    Ok(summary(&reader, &m))
}

fn summary(reader: &Reader, m: &Manifest) -> Value {
    let mut v = json!({
        "status": "read",
        "from_key": m.key,
        "title": printable(&m.item.title),
        "body": printable(&m.item.body),
        "step": printable(&m.item.step),
        "pipeline": printable(&m.item.pipeline),
        "branch": m.item.branch,
        "exported_at": ids::format_ms(m.exported_at),
        "written_by_eom": reader.eom(),
        "contains": contents(m).iter().map(|c| printable(c)).collect::<Vec<_>>(),
        "not_in_file": NOT_IN_FILE,
        "rule": "Nothing was imported. Show the person what it is. Import it (without check) only when they ask to, with their words.",
    });
    if let Some(n) = m.item.pr_number {
        v["pr"] = json!({ "number": n, "repository": m.forge.as_ref().map(|f| f.describe()) });
    }
    if let Some(d) = m.decisions.iter().find(|d| is_pending(&d.state)) {
        v["open_question"] = json!(printable(&d.question));
    }
    v
}

fn is_pending(state: &str) -> bool {
    matches!(state, "pending" | "relayed")
}

fn read(path: &Path) -> Result<(Reader, Manifest)> {
    let mut reader = Reader::open(path)?;
    let text = reader.manifest()?;
    let m: Manifest = serde_json::from_slice(&text)
        .with_context(|| format!("{DAMAGED}: its item can't be read"))?;
    check(&m, &reader).with_context(|| DAMAGED.to_string())?;
    Ok((reader, m))
}

/// Checks what the file says before any of it is used for a ref, a path or
/// a row.
fn check(m: &Manifest, reader: &Reader) -> Result<()> {
    let id = |s: &str, prefix: &str| {
        s.strip_prefix(prefix).is_some_and(|t| {
            (1..=40).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    };
    if !id(&m.export, "x_") || !id(&m.lineage, "l_") {
        bail!("it has no usable id");
    }
    let (prefix, n) = m.key.rsplit_once('-').unwrap_or_default();
    if !crate::project::valid_key_prefix(prefix)
        || n.is_empty()
        || n.len() > 9
        || !n.bytes().all(|b| b.is_ascii_digit())
    {
        bail!("it has no usable item key");
    }
    let title = m.item.title.trim();
    if title.is_empty() || title.chars().count() > 200 || title.contains(char::is_control) {
        bail!("the item's title isn't one line of at most 200 characters");
    }
    crate::branches::check_name(&m.item.branch)?;
    for b in [&m.item.base_branch, &m.item.pr_branch]
        .into_iter()
        .flatten()
    {
        crate::branches::check_name(b)?;
    }
    if let Some(t) = &m.item.ticket {
        crate::branches::clean_ticket(t)?;
    }
    let mut commits: Vec<&String> = [
        &m.item.base_commit,
        &m.item.last_verified_commit,
        &m.item.last_reviewed_commit,
        &m.item.approved_commit,
        &m.item.pushed_commit,
    ]
    .into_iter()
    .flatten()
    .collect();
    if let Some(g) = &m.git {
        commits.push(&g.tip);
        commits.extend(g.uncommitted.iter());
        commits.extend(g.merge.iter().map(|x| &x.head));
    }
    commits.extend(m.orders.iter().filter_map(|o| o.reviewed_commit.as_ref()));
    if let Some(c) = commits
        .iter()
        .find(|c| !matches!(c.len(), 40 | 64) || !c.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        bail!("`{c}` isn't a commit");
    }
    if m.attachments.len() > crate::attachments::MAX_PER_ITEM {
        bail!(
            "it has {} files, and an item may carry at most {}",
            m.attachments.len(),
            crate::attachments::MAX_PER_ITEM
        );
    }
    let mut names: Vec<&str> = Vec::new();
    for f in &m.attachments {
        crate::attachments::check_name(&f.name)?;
        if names.contains(&f.name.as_str()) {
            bail!("two of its files are named {}", f.name);
        }
        names.push(&f.name);
        let size = reader.blobs().get(f.blob).map(|b| b.size);
        if size != Some(f.size) || f.size == 0 || f.size > crate::attachments::MAX_FILE_BYTES as u64
        {
            bail!("its file {} isn't the size it says", f.name);
        }
    }
    use crate::worker_files;
    if m.worker_files.len() > worker_files::MAX_PER_ITEM {
        bail!(
            "its workers added {} files, and they may add at most {}",
            m.worker_files.len(),
            worker_files::MAX_PER_ITEM
        );
    }
    names.clear();
    for f in &m.worker_files {
        crate::attachments::check_name(&f.name)?;
        if names.contains(&f.name.as_str()) {
            bail!("two of its workers' files are named {}", f.name);
        }
        names.push(&f.name);
        let size = reader.blobs().get(f.blob).map(|b| b.size);
        if size != Some(f.size) || f.size == 0 || f.size > crate::attachments::MAX_FILE_BYTES as u64
        {
            bail!("its file {} isn't the size it says", f.name);
        }
        worker_files::check_imported(&f.note, &f.step, &f.role)?;
    }
    Ok(())
}

/// The rules the item goes on with here, and how they compare.
struct Here {
    rules: Rules,
    pipeline: Pipeline,
    notes: Vec<String>,
}

/// The commits an import brought in, under refs of EO Mini's own.
struct Fetched {
    repo: Safe,
    refs: Vec<String>,
    /// Set once the store holds the item: the refs then stay for its
    /// worktree, and the restore job deletes them.
    keep: bool,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        for r in &self.refs {
            if !self.keep || r.ends_with("/tip") {
                let _ = self.repo.try_run(&["update-ref", "-d", r]);
            }
        }
    }
}

impl Fetched {
    fn has(&self, commit: &str) -> bool {
        self.repo
            .try_run(&["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .is_some()
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.repo
            .try_run(&["merge-base", "--is-ancestor", a, b])
            .is_some()
    }
}

/// Deletes the bundle taken out of the file.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Engine {
    /// Imports an exported item. It arrives paused: its history, files and
    /// branch are here, its worktree is made and its work goes on once the
    /// person resumes it.
    pub fn import_item(
        &self,
        path: &Path,
        repo: Option<&str>,
        quote: &str,
        channel: &str,
    ) -> Result<Value> {
        if quote.trim().is_empty() {
            bail!("item_import needs the person's own words, quoted");
        }
        let (mut reader, m) = read(path)?;
        self.refuse_second_copy(&m)?;
        let ctx = self.repo_for_import(&m, repo)?;
        if !crate::init::exclude_present(&ctx.repo) {
            crate::init::add_exclude(&ctx.repo)?;
        }
        self.check_forge(&m, &ctx)?;
        self.refuse_shared_branch(&m.item, &ctx)?;
        let mut fetched = self.fetch_bundle(&m, &mut reader, &ctx)?;
        let mut item = m.item.clone();
        let mut notes: Vec<String> = Vec::new();
        self.settle_commits(&mut item, &m, &ctx, &fetched, &mut notes)?;
        let here = self.rules_here(&m, &item, &ctx, &fetched)?;
        notes.extend(here.notes.iter().cloned());
        let profiles = match &item.test_profiles {
            Some(p) => match crate::profiles::choose(p, &here.rules.config()?.test_profiles) {
                Ok(p) => p,
                Err(_) => {
                    notes.push(format!(
                            "This repository doesn't have its test profiles ({}), so its checks run the whole suite.",
                            p.join(", ")
                        ));
                    None
                }
            },
            None => None,
        };
        item.ignore_checks = crate::ignore_checks::choose(&item.ignore_checks)?;
        if !item.ignore_checks.is_empty() {
            notes.push(crate::ignore_checks::meaning(&item.ignore_checks));
        }
        // An empty list is nobody, as the file's own item had it.
        item.reviewers = match item.reviewers.take() {
            Some(own) if own.is_empty() => Some(own),
            Some(own) => crate::item_reviewers::choose(&own)?,
            None => None,
        };
        notes.extend(crate::item_reviewers::meaning(
            item.reviewers.as_ref(),
            &here.pipeline,
        ));
        let step = here
            .pipeline
            .step(&item.step)
            .ok_or_else(|| anyhow!("its step is gone"))?
            .clone();
        let files = m
            .attachments
            .iter()
            .map(|f| f.blob)
            .chain(m.worker_files.iter().map(|f| f.blob))
            .map(|b| reader.blob(b, crate::attachments::MAX_FILE_BYTES as u64))
            .collect::<Result<Vec<_>>>()?;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let (key, branch) = self.tx(|| {
            // Again under the write lock, for two imports of one file at once.
            self.refuse_second_copy(&m)?;
            let key = self.key_for_import(&m.key)?;
            let (branch, old_tip, renamed) =
                self.branch_for_import(&item, &m, &key, &ctx, &fetched)?;
            let mut item = item.clone();
            if let Some(why) = renamed {
                if item.pushed_commit.is_some() || item.pr_number.is_some() {
                    item.pr_branch = item.pr_branch.or(Some(item.branch.clone()));
                    notes.push(format!(
                        "{why}, so its branch here is {branch}. On the remote it stays {}.",
                        item.pr_branch.as_deref().unwrap_or_default()
                    ));
                } else {
                    notes.push(format!("{why}, so its branch here is {branch}."));
                }
                item.branch = branch.clone();
            }
            let worktree = self.worktree_root(&ctx).join(&key);
            if worktree.exists() {
                bail!(
                    "{} is in the way of the item's worktree; move it, then import again",
                    worktree.display()
                );
            }
            let id = self.insert_import(
                &m,
                &item,
                &key,
                &ctx,
                &here.rules,
                &worktree,
                profiles.as_deref(),
                &file_name,
            )?;
            self.insert_history(&m, id, &key, &item, &step, &ctx, &worktree, &files)?;
            self.event(
                Some(id),
                "item_imported",
                json!({
                    "lineage": m.lineage,
                    "export": m.export,
                    "file": file_name,
                    "from_key": m.key,
                    "from_project": m.project_id,
                    "exported_at": ids::format_ms(m.exported_at),
                    "written_by_eom": reader.eom(),
                    "quote": quote,
                    "channel": channel,
                    "notes": notes,
                }),
            )?;
            self.queue_import_work(&m, id, &step, &fetched)?;
            // The branch last: everything before it is undone with the
            // transaction.
            if let Some(g) = &m.git {
                fetched.repo.run(&[
                    "update-ref",
                    "-m",
                    "eom: imported item",
                    &format!("refs/heads/{branch}"),
                    &g.tip,
                    old_tip.as_deref().unwrap_or(""),
                ])?;
            }
            Ok((key, branch))
        })?;
        fetched.keep = true;
        drop(fetched);

        let item = self.item(&key)?;
        for r in m.replies.iter().filter(|r| r.state == "approved") {
            let text: String = printable(&r.body).chars().take(300).collect();
            notes.push(format!(
                "A reply approved there hasn't been posted yet, and goes out from the account signed in here once the item gets to it. To {}: {text}",
                printable(r.author.as_deref().unwrap_or("a comment"))
            ));
        }
        let mut out = summary(&reader, &m);
        out["status"] = json!("imported");
        out["item"] = json!(key);
        out["repo"] = json!(item.repo);
        out["branch"] = json!(branch);
        out["pushes_to"] = json!(item.pr_branch.as_ref().or(item.branch.as_ref()));
        out["base_commit"] = json!(item.base_commit);
        out["goes_on"] = json!(goes_on(&step, &item, &m.work));
        out["notes"] = json!(notes);
        out["rule"] = json!(format!(
            "Tell the person {key} is here and paused: nothing runs or is pushed until they say to start it, and what happens first then is in goes_on. Tell them its notes, the branch on the remote its pushes go to (pushes_to), and that what the file says passed or was approved happened on the other computer, which EO Mini can't confirm, so they should start it only if they trust where the file came from: its setup and tests run the branch's code here, and pushes go out from their account. They can look at the code first ({}). Call item_resume with their words when they say to start it.",
            match (&m.git, &item.base_commit) {
                (Some(_), Some(base)) => format!("`git diff {} {branch}`", &base[..12]),
                _ => "it has none yet".into(),
            }
        ));
        Ok(out)
    }

    /// An item lives here once: a copy of it that hasn't ended is in the way.
    fn refuse_second_copy(&self, m: &Manifest) -> Result<()> {
        let found: Option<(i64, String)> = self
            .conn()
            .query_row(
                "SELECT i.id, i.key FROM events e JOIN items i ON i.id = e.item_id
                 WHERE e.kind IN ('item_exported', 'item_imported')
                   AND json_extract(e.data, '$.lineage') = ?1 AND i.state != 'done'
                 LIMIT 1",
                [&m.lineage],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, key)) = found else {
            return Ok(());
        };
        if self.exported_at(id)?.is_some() {
            bail!(
                "{key} here is the copy this file came from, paused since it was exported. To carry it on as it was then, resume it with take_back. To take the file's version, which may have gone on since, cancel {key} first (its work here is archived, and its pull request is left alone), then import again"
            );
        }
        bail!(
            "this item is here already, as {key}. To take the file's version instead, cancel {key} first (its work is archived), then import again"
        );
    }

    fn repo_for_import(&self, m: &Manifest, named: Option<&str>) -> Result<RepoCtx> {
        let named = named.map(str::trim).filter(|n| !n.is_empty());
        let theirs = m.repo.as_deref().filter(|n| {
            self.project
                .repo_rows()
                .is_ok_and(|rows| rows.iter().any(|r| r.name == **n))
        });
        self.repo_for_new_item(named.or(theirs))
    }

    /// A pull request's number means nothing in another repository.
    fn check_forge(&self, m: &Manifest, ctx: &RepoCtx) -> Result<()> {
        let Some(n) = m.item.pr_number else {
            return Ok(());
        };
        let here = ctx.forge();
        if here == m.forge && here.is_some() {
            return Ok(());
        }
        let name = |f: &Option<crate::shipped::forge::Remote>| {
            f.as_ref()
                .map(|f| printable(&f.describe()))
                .unwrap_or_else(|| "no repository EO Mini knows".into())
        };
        bail!(
            "it has pull request {n} in {}, and this repository's pull requests go to {}. Import it in a clone of the same repository",
            name(&m.forge),
            name(&here)
        );
    }

    /// Takes the item's commits out of the bundle into refs of EO Mini's
    /// own, each object checked by git.
    fn fetch_bundle(&self, m: &Manifest, reader: &mut Reader, ctx: &RepoCtx) -> Result<Fetched> {
        let mut out = Fetched {
            repo: Safe::worktree(&ctx.repo.common_dir, &ctx.top()),
            refs: Vec::new(),
            keep: false,
        };
        let import = ids::random_id("i_", 16);
        let Some(g) = &m.git else {
            return Ok(out);
        };
        let mut wanted: Vec<(&str, &str)> = vec![("tip", &g.tip)];
        if let Some(c) = &g.uncommitted {
            wanted.push(("uncommitted", c));
        }
        if let Some(x) = &g.merge {
            wanted.push(("merge", &x.head));
        }
        let missing = "this clone doesn't have the commits the item started from, and they aren't on origin's base branch. Is this the same repository? If it is, fetch or update it (`git fetch origin`), then import again";
        if let Some(blob) = g.blob {
            let scratch = Scratch(self.data_dir.join(format!("{import}.bundle")));
            let mut f = std::fs::File::create(&scratch.0)
                .with_context(|| format!("can't write {}", scratch.0.display()))?;
            reader.blob_to(blob, file::MAX_BUNDLE, &mut f)?;
            drop(f);
            let bundle = scratch.0.to_string_lossy().to_string();
            let complete = || {
                out.repo
                    .try_run(&["bundle", "verify", "--quiet", &bundle])
                    .is_some()
            };
            if !complete() {
                fetch_bases(&out.repo, &m.item, ctx);
                if !complete() {
                    bail!("{missing}");
                }
            }
            let heads = out
                .repo
                .run(&["bundle", "list-heads", &bundle])
                .context(DAMAGED)?;
            let mut specs = Vec::new();
            for (name, commit) in &wanted {
                let from = bundle_ref(&m.export, name);
                if heads.lines().any(|l| l == format!("{commit} {from}")) {
                    let to = import_ref(&import, name);
                    specs.push(format!("+{from}:{to}"));
                    out.refs.push(to);
                }
            }
            if !specs.is_empty() {
                let mut args = vec![
                    "-c",
                    "fetch.fsckObjects=true",
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    &bundle,
                ];
                args.extend(specs.iter().map(String::as_str));
                out.repo
                    .run(&args)
                    .context("git wouldn't take the item's commits from the file")?;
            }
        }
        if wanted.iter().any(|(_, c)| !out.has(c)) {
            fetch_bases(&out.repo, &m.item, ctx);
        }
        if let Some((name, c)) = wanted.iter().find(|(_, c)| !out.has(c)) {
            if *name == "tip" {
                bail!("{missing}");
            }
            bail!("{DAMAGED}: it doesn't hold the commit {c}");
        }
        // Kept from git's own pruning until the worktree has them.
        for (name, c) in &wanted[1..] {
            let r = import_ref(&import, name);
            if !out.refs.contains(&r) {
                out.repo.run(&["update-ref", &r, c])?;
                out.refs.push(r);
            }
        }
        if let Some(u) = &g.uncommitted
            && out
                .repo
                .try_run(&["rev-parse", &format!("{u}^1")])
                .is_none_or(|p| p != g.tip && !out.is_ancestor(&g.tip, &p))
        {
            bail!("{DAMAGED}: its uncommitted files aren't on its branch");
        }
        Ok(out)
    }

    /// Checks the branch belongs in this repository, and drops commits the
    /// item names that its branch doesn't have.
    fn settle_commits(
        &self,
        item: &mut ItemData,
        m: &Manifest,
        ctx: &RepoCtx,
        fetched: &Fetched,
        notes: &mut Vec<String>,
    ) -> Result<()> {
        let base = &ctx.config.base_branch;
        let base_tip = crate::branches::branch_commit(&ctx.top(), base).ok_or_else(|| {
            anyhow!("the base branch {base} isn't here or on origin; fetch it, then import again")
        })?;
        let Some(g) = &m.git else {
            // Its branch isn't made yet: it starts here as a new item's does.
            item.base_commit = Some(base_tip);
            item.last_verified_commit = None;
            item.last_reviewed_commit = None;
            item.approved_commit = None;
            item.pushed_commit = None;
            return Ok(());
        };
        let Some(fork) = fetched.repo.try_run(&["merge-base", &g.tip, &base_tip]) else {
            bail!(
                "its branch shares no history with {base} here, so this isn't the same repository. Import it in a clone of the repository it came from"
            );
        };
        if !item
            .base_commit
            .as_ref()
            .is_some_and(|b| fetched.has(b) && fetched.is_ancestor(b, &g.tip))
        {
            item.base_commit = Some(fork);
        }
        let had = item.last_verified_commit.is_some();
        for c in [
            &mut item.last_verified_commit,
            &mut item.last_reviewed_commit,
            &mut item.approved_commit,
            &mut item.pushed_commit,
        ] {
            if !c
                .as_ref()
                .is_some_and(|c| fetched.has(c) && fetched.is_ancestor(c, &g.tip))
            {
                *c = None;
            }
        }
        if had && item.last_verified_commit.is_none() {
            notes.push(
                "Its last checked commit isn't on its branch, so its work is checked again.".into(),
            );
        }
        Ok(())
    }

    /// The rules the item runs on here: this repository's own, never the
    /// file's. At the item's base commit when the base branch here has it,
    /// so they're the ones it started with; else at the base branch now.
    fn rules_here(
        &self,
        m: &Manifest,
        item: &ItemData,
        ctx: &RepoCtx,
        fetched: &Fetched,
    ) -> Result<Here> {
        let base = &ctx.config.base_branch;
        let now = crate::branches::branch_commit(&ctx.top(), base);
        // Only a commit this clone's own base branch reaches: one that came
        // with the file could hold any rules.
        let then = item.base_commit.clone().filter(|c| {
            [
                format!("refs/heads/{base}"),
                format!("refs/remotes/origin/{base}"),
            ]
            .iter()
            .any(|r| fetched.is_ancestor(c, r))
        });
        let mut commits: Vec<String> = then.into_iter().chain(now).collect();
        commits.dedup();
        let mut why = anyhow!("the base branch {base} isn't here");
        for commit in commits {
            match self.rules_at(m, item, ctx, &commit) {
                Ok(h) => return Ok(h),
                Err(e) => why = e,
            }
        }
        Err(why.context(format!(
            "the item can't go on with this repository's rules, and EO Mini never runs the ones in the file. Bring {base}'s eom/ in line with where it came from, then import again"
        )))
    }

    fn rules_at(&self, m: &Manifest, item: &ItemData, ctx: &RepoCtx, commit: &str) -> Result<Here> {
        let mut rules = crate::snapshot::take_for(ctx, Some(commit))?;
        let name = printable(&item.pipeline);
        let src = rules
            .pipelines
            .get(&item.pipeline)
            .cloned()
            .ok_or_else(|| anyhow!("there's no pipeline `{name}` here"))?;
        let config = rules.config()?;
        let (pipeline, findings, runnable) =
            crate::engine::check_pipeline(&rules, &config, &item.pipeline, &src, ctx)?;
        runnable?;
        if let Some(f) = findings
            .into_iter()
            .find(|f| f.severity == crate::validate::Severity::Error)
        {
            bail!("the pipeline `{name}` here has problems: {f}");
        }
        let pipeline = pipeline?;
        rules.record_scripts(&pipeline);
        let shown = printable(&item.step);
        let step = pipeline.step(&item.step).ok_or_else(|| {
            anyhow!("the pipeline `{name}` here has no step `{shown}`, where the item is")
        })?;
        let there = m.rules.pipeline(&item.pipeline).ok();
        if step.kind() == Some(Kind::Done)
            || there
                .as_ref()
                .and_then(|p| p.step(&item.step))
                .is_some_and(|s| s.kind() != step.kind())
        {
            bail!(
                "the step `{shown}` of the pipeline `{name}` here is of another kind than where the item is"
            );
        }
        if step.kind() == Some(Kind::Group) && !item.parked {
            group_fits(m, step, &rules)?;
        }
        let mut differ: Vec<String> = Vec::new();
        if m.rules.pipelines.get(&item.pipeline) != Some(&src) {
            differ.push(format!("the pipeline `{name}`"));
        }
        if m.rules.actions != rules.actions {
            differ.push("the actions".into());
        }
        if m.rules.roles != rules.roles {
            differ.push("the project's own roles".into());
        }
        let programs = |r: &Rules| {
            r.custom_scripts
                .iter()
                .map(|(n, k)| (n.clone(), k.hash.clone()))
                .collect::<Vec<_>>()
        };
        if programs(&m.rules) != programs(&rules) {
            differ.push("the project scripts".into());
        }
        let settings = |r: &Rules| {
            r.config().ok().map(|mut c| {
                c.project_id = String::new();
                c.key_prefix = String::new();
                c
            })
        };
        if settings(&m.rules) != settings(&rules) {
            differ.push("the settings".into());
        }
        let notes = if differ.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "This repository's rules aren't the ones it ran on there: {} differ(s). It goes on with this repository's.",
                differ.join(", ")
            )]
        };
        Ok(Here {
            rules,
            pipeline,
            notes,
        })
    }

    /// The item's own key when it's free here and the project uses its
    /// prefix, else the next one.
    fn key_for_import(&self, theirs: &str) -> Result<String> {
        let prefix = &self.project.config.key_prefix;
        if theirs.rsplit_once('-').is_some_and(|(p, _)| p == prefix)
            && !self.store.item_exists(theirs)?
        {
            return Ok(theirs.to_string());
        }
        let mut n: i64 = self
            .store
            .meta("next_item_number")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        while self.store.item_exists(&format!("{prefix}-{n}"))? {
            n += 1;
        }
        self.store
            .set_meta("next_item_number", &(n + 1).to_string())?;
        Ok(format!("{prefix}-{n}"))
    }

    /// The branch the item goes on here, where that branch is now if it
    /// exists, and why it isn't its own name if it can't be.
    fn branch_for_import(
        &self,
        item: &ItemData,
        m: &Manifest,
        key: &str,
        ctx: &RepoCtx,
        fetched: &Fetched,
    ) -> Result<(String, Option<String>, Option<String>)> {
        let top = ctx.top();
        let repo = (!ctx.name.is_empty()).then(|| ctx.name.clone());
        let used = |branch: &str| -> Result<Option<String>> {
            Ok(self
                .conn()
                .query_row(
                    "SELECT key FROM items WHERE branch = ?1 AND state != 'done' AND COALESCE(repo, '') = ?2",
                    params![branch, repo.clone().unwrap_or_default()],
                    |r| r.get(0),
                )
                .optional()?)
        };
        let own = &item.branch;
        let commit = |r: String| {
            fetched.repo.try_run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{r}^{{commit}}"),
            ])
        };
        let tip = commit(format!("refs/heads/{own}"));
        let theirs = m.git.as_ref().map(|g| &g.tip);
        let pushed = item.pushed_commit.is_some() || item.pr_number.is_some();
        let why = if let Some(k) = used(own)? {
            format!("{k} is worked on a branch named {own} here")
        } else if let Some(clash) = crate::branches::clash(&top, own, false) {
            clash.split(';').next().unwrap_or_default().to_string()
        } else if !pushed && commit(format!("refs/remotes/origin/{own}")).is_some() {
            // It never pushed there, so that one is somebody else's.
            format!("origin has a branch named {own} already")
        } else if tip.is_none() {
            return Ok((own.clone(), None, None));
        } else if fetched
            .repo
            .try_run(&["worktree", "list", "--porcelain"])
            .unwrap_or_default()
            .lines()
            .any(|l| l == format!("branch refs/heads/{own}"))
        {
            format!("the branch {own} is checked out here")
        } else if self.had_branch(&m.lineage, own)?
            && tip
                .as_ref()
                .zip(theirs)
                .is_some_and(|(t, g)| fetched.is_ancestor(t, g))
        {
            // Where an earlier copy of the item left it here.
            return Ok((own.clone(), tip, None));
        } else {
            format!("there's another branch named {own} here")
        };
        let prefix = self.branch_prefix(ctx)?.value;
        for n in 1..100 {
            let branch = match n {
                1 => format!("{prefix}/{key}"),
                n => format!("{prefix}/{key}-{n}"),
            };
            if branch != *own
                && crate::branches::check_name(&branch).is_ok()
                && crate::branches::clash(&top, &branch, true).is_none()
                && used(&branch)?.is_none()
            {
                return Ok((branch, None, Some(why)));
            }
        }
        bail!("{why}, and no other name for it is free");
    }

    /// Whether an earlier copy of the item was worked on `branch` here.
    fn had_branch(&self, lineage: &str, branch: &str) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM events e JOIN items i ON i.id = e.item_id
             WHERE e.kind IN ('item_exported', 'item_imported')
               AND json_extract(e.data, '$.lineage') = ?1 AND i.branch = ?2)",
            [lineage, branch],
            |r| r.get(0),
        )?)
    }

    /// An item pushes to its branch, so a file that names a branch others
    /// share as the item's own would have it push there.
    fn refuse_shared_branch(&self, item: &ItemData, ctx: &RepoCtx) -> Result<()> {
        let default = crate::git::try_run(
            &ctx.top(),
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
        .and_then(|b| b.strip_prefix("origin/").map(str::to_string));
        let shared = [
            Some(ctx.config.base_branch.clone()),
            default,
            item.base_branch.clone(),
        ];
        for b in [Some(&item.branch), item.pr_branch.as_ref()]
            .into_iter()
            .flatten()
        {
            if shared.iter().flatten().any(|s| s == b) {
                bail!(
                    "the file says the item's own branch is {b}, which is a base branch here. An item never works on one, so it wasn't imported"
                );
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_import(
        &self,
        m: &Manifest,
        item: &ItemData,
        key: &str,
        ctx: &RepoCtx,
        rules: &Rules,
        worktree: &Path,
        profiles: Option<&[String]>,
        file_name: &str,
    ) -> Result<i64> {
        let now = self.now();
        let snapshot = crate::snapshot::save(self.conn(), rules)?;
        let number = item.pr_number.filter(|n| *n > 0);
        let state = item
            .pr_state
            .as_deref()
            .filter(|s| matches!(*s, "draft" | "open" | "closed" | "merged"));
        let has_step = |s: &String| {
            rules
                .pipeline(&item.pipeline)
                .is_ok_and(|p| p.step(s).is_some())
        };
        self.conn().execute(
            "INSERT INTO items (key, title, body, fields, pipeline, snapshot_id, state, step, return_step,
                step_attempts, cycles, parked, branch, worktree_path, base_commit, last_verified_commit,
                last_reviewed_commit, approved_commit, pushed_commit, pr_number, pr_url, pr_state, pr_branch,
                base_branch, ticket, test_profiles, repo, paused_at, paused_quote, created_at, updated_at, ignore_checks, reviewers)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?27, ?30, ?31)",
            params![
                key,
                item.title.trim(),
                printable(&item.body),
                match &item.fields {
                    f @ Value::Object(_) => f.to_string(),
                    _ => "{}".into(),
                },
                item.pipeline,
                snapshot,
                item.step,
                item.return_step.as_ref().filter(|s| has_step(s)),
                item.step_attempts.clamp(0, 10_000),
                item.cycles.clamp(0, 10_000),
                item.parked as i64,
                item.branch,
                worktree.to_string_lossy(),
                item.base_commit,
                item.last_verified_commit,
                item.last_reviewed_commit,
                item.approved_commit,
                item.pushed_commit,
                number,
                item.pr_url.as_ref().filter(|u| number.is_some() && pr_url_fits(u, m.forge.as_ref())),
                state.filter(|_| number.is_some()),
                item.pr_branch,
                item.base_branch,
                item.ticket,
                profiles.map(|p| json!(p).to_string()),
                (!ctx.name.is_empty()).then(|| ctx.name.clone()),
                now,
                format!("imported from {file_name}; it waits for the person's word to start"),
                item.created_at.clamp(0, now),
                crate::ignore_checks::column(&item.ignore_checks),
                crate::item_reviewers::column(item.reviewers.as_ref()),
            ],
        )?;
        Ok(self.conn().last_insert_rowid())
    }

    /// The item's history and files, with new ids. An order still open and a
    /// question still waiting carry on; nothing else in the file starts
    /// anything.
    #[allow(clippy::too_many_arguments)]
    fn insert_history(
        &self,
        m: &Manifest,
        id: i64,
        key: &str,
        item: &ItemData,
        step: &Step,
        ctx: &RepoCtx,
        worktree: &Path,
        files: &[Vec<u8>],
    ) -> Result<()> {
        let conn = self.conn();
        let now = self.now();
        // A clock that ran ahead there must not date anything in the future.
        let at = |t: i64| t.clamp(0, now);
        let then = |t: Option<i64>| t.map(at);
        let mut new = NewIds {
            paths: vec![
                (WORKTREE, worktree.to_string_lossy().into_owned()),
                (
                    VERIFY,
                    self.verify_paths(key).0.to_string_lossy().into_owned(),
                ),
                (REPO, ctx.top().to_string_lossy().into_owned()),
                (DATA, self.data_dir.to_string_lossy().into_owned()),
            ],
            ..NewIds::default()
        };
        for d in &m.decisions {
            new.names.insert(d.id.clone(), ids::random_id("d_", 8));
        }
        for j in &m.jobs {
            new.names.insert(j.id.clone(), ids::random_id("j_", 12));
        }
        for o in &m.orders {
            new.names
                .insert(o.token_id.clone(), ids::random_id("t_", 12));
        }
        for f in &m.attachments {
            new.names.insert(f.id.clone(), ids::random_id("a_", 12));
        }
        for f in &m.worker_files {
            new.names.insert(f.id.clone(), ids::random_id("w_", 12));
        }
        let name = |old: &str| new.names.get(old).cloned();

        for (f, bytes) in m.attachments.iter().zip(files) {
            conn.execute(
                "INSERT INTO attachments (id, item_id, name, mime, size, sha256, content, added_at, added_with)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    name(&f.id),
                    id,
                    f.name.trim(),
                    crate::attachments::mime_of(&f.name, bytes),
                    bytes.len() as i64,
                    crate::attachments::sha256_hex(bytes),
                    bytes,
                    at(f.added_at),
                    if f.added_with == "item_create" { "item_create" } else { "item_update" },
                ],
            )?;
        }
        // The workers' files come after the person's in `files`.
        for (f, bytes) in m.worker_files.iter().zip(&files[m.attachments.len()..]) {
            conn.execute(
                "INSERT INTO worker_files (id, item_id, step, role, name, asked_name, note, mime, size, sha256, content, added_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    name(&f.id),
                    id,
                    f.step,
                    f.role,
                    f.name.trim(),
                    printable(&new.text(f.note.trim())),
                    crate::attachments::mime_of(&f.name, bytes),
                    bytes.len() as i64,
                    crate::attachments::sha256_hex(bytes),
                    bytes,
                    at(f.added_at),
                ],
            )?;
        }

        // Entries and orders name each other's rows, so both get their new
        // numbers before anything that holds one is written.
        for e in &m.entries {
            conn.execute(
                "INSERT INTO entries (item_id, step, from_step, result, kind, payload, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '{}', ?6)",
                params![id, e.step, e.from_step, e.result, e.kind, at(e.created_at)],
            )?;
            new.entries.insert(e.id, conn.last_insert_rowid());
        }
        let carries_on = |o: &OrderData| {
            o.state == "open"
                && o.step == item.step
                && matches!(step.kind(), Some(Kind::Agent | Kind::Group))
                && matches!(m.work, Work::Step)
                && !item.parked
        };
        // One order, or in a group one for each member who hasn't answered
        // (`group_fits` saw to that).
        let current: Vec<i64> = if step.kind() == Some(Kind::Group) {
            visit(m, step)
                .filter(|o| carries_on(o))
                .map(|o| o.id)
                .collect()
        } else {
            let last = m.orders.iter().rev().find(|o| carries_on(o));
            last.map(|o| o.id).into_iter().collect()
        };
        for o in &m.orders {
            let state = match o.state.as_str() {
                "open" if current.contains(&o.id) => "open",
                s @ ("submitted" | "asked" | "released") => s,
                _ => "fenced",
            };
            conn.execute(
                "INSERT INTO orders (token_id, item_id, step, entry_id, state, generation, answer, answer_generation, result, created_at, ended_at,
                    member, reviewed_commit)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    new.names.get(&o.token_id),
                    id,
                    o.step,
                    o.entry.and_then(|e| new.entries.get(&e)),
                    state,
                    o.generation.clamp(0, 1_000_000),
                    Option::<String>::None,
                    o.answer_generation,
                    o.result,
                    at(o.created_at),
                    if state == "open" { None } else { Some(at(o.ended_at.unwrap_or(now))) },
                    o.member,
                    o.reviewed_commit,
                ],
            )?;
            new.orders.insert(o.id, conn.last_insert_rowid());
        }
        for o in &m.orders {
            if let Some(a) = &o.answer {
                conn.execute(
                    "UPDATE orders SET answer = ?1 WHERE id = ?2",
                    params![new.value(a).to_string(), new.orders[&o.id]],
                )?;
            }
        }
        for e in &m.entries {
            conn.execute(
                "UPDATE entries SET payload = ?1 WHERE id = ?2",
                params![new.value(&e.payload).to_string(), new.entries[&e.id]],
            )?;
        }

        let order = |o: Option<i64>| o.and_then(|o| new.orders.get(&o).copied());
        let decision = |d: &Option<String>| d.as_deref().and_then(|d| new.names.get(d).cloned());
        let waits = m
            .decisions
            .iter()
            .rev()
            .find(|d| {
                is_pending(&d.state)
                    && d.step == item.step
                    && step.kind() == Some(Kind::Person)
                    && !item.parked
            })
            .map(|d| d.id.clone());
        if step.kind() == Some(Kind::Person) && !item.parked && waits.is_none() {
            bail!("{DAMAGED}: the item waits on a question it doesn't hold");
        }
        for d in &m.decisions {
            let pending = waits.as_deref() == Some(d.id.as_str());
            let results: Vec<&String> = d
                .results
                .iter()
                .filter(|r| !pending || step.routes.contains_key(*r))
                .collect();
            if pending && results.is_empty() {
                bail!(
                    "the step `{}` here takes none of the answers the item waits for",
                    step.id
                );
            }
            let state = match d.state.as_str() {
                _ if pending => "pending",
                "decided" => "decided",
                _ => "stale",
            };
            // Only a decided one keeps what was shown: a waiting one is asked
            // again here, and a failed job is then the person's to judge.
            let decided = state == "decided";
            conn.execute(
                "INSERT INTO decisions (id, item_id, step, order_id, question, worker_question, results, state,
                    result, answer, quote, channel, relayed, shown, created_at, decided_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    new.names.get(&d.id),
                    id,
                    d.step,
                    order(d.order),
                    printable(&new.text(&d.question)),
                    d.worker_question.as_deref().map(|q| printable(&new.text(q))),
                    json!(results).to_string(),
                    state,
                    d.result.as_ref().filter(|_| decided),
                    d.answer.as_ref().filter(|_| decided),
                    d.quote.as_ref().filter(|_| decided),
                    d.channel.as_ref().filter(|c| matches!(c.as_str(), "mcp" | "cli")),
                    d.relayed.as_ref().filter(|_| decided).map(|v| new.value(v).to_string()),
                    d.shown.as_ref().filter(|_| decided),
                    at(d.created_at),
                    then(d.decided_at).filter(|_| decided),
                ],
            )?;
        }
        for j in &m.jobs {
            conn.execute(
                "INSERT INTO jobs (id, item_id, order_id, kind, spec, state, attempt, exit_status, result, cause, created_at, ended_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    new.names.get(&j.id),
                    id,
                    order(j.order),
                    j.kind,
                    json!({ "script": j.script, "step": j.step, "imported": true }).to_string(),
                    match j.state.as_str() {
                        s @ ("done" | "failed" | "dead") => s,
                        _ => "cancelled",
                    },
                    j.attempt.clamp(0, 1_000_000),
                    j.exit_status,
                    j.result,
                    j.cause,
                    at(j.created_at),
                    at(j.ended_at.unwrap_or(now)),
                ],
            )?;
        }
        for f in &m.findings {
            conn.execute(
                "INSERT INTO findings (item_id, fingerprint, rule, path, line, preview, commit_sha, order_id, state, decision_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    f.fingerprint,
                    f.rule,
                    f.path,
                    f.line,
                    f.preview,
                    f.commit,
                    order(f.order),
                    match f.state.as_str() {
                        s @ ("open" | "allowed") => s,
                        _ => "resolved",
                    },
                    decision(&f.decision),
                    at(f.created_at),
                    at(f.updated_at),
                ],
            )?;
        }
        for r in &m.replies {
            conn.execute(
                "INSERT INTO replies (item_id, comment_id, author, comment_url, body, state, decision_id, created_at, posted_at, url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    r.comment_id,
                    r.author,
                    r.comment_url,
                    r.body,
                    match r.state.as_str() {
                        s @ ("approved" | "blocked" | "posted") => s,
                        _ => "dropped",
                    },
                    decision(&r.decision),
                    at(r.created_at),
                    then(r.posted_at),
                    r.url,
                ],
            )?;
        }
        for w in &m.watches {
            conn.execute(
                "INSERT OR REPLACE INTO watches (item_id, step, state, since) VALUES (?1, ?2, ?3, ?4)",
                params![id, w.step, new.value(&w.state).to_string(), at(w.since)],
            )?;
        }
        for e in &m.events {
            conn.execute(
                "INSERT INTO events (item_id, at, kind, data) VALUES (?1, ?2, ?3, ?4)",
                params![id, at(e.at), e.kind, new.value(&e.data).to_string()],
            )?;
        }
        if matches!(step.kind(), Some(Kind::Agent | Kind::Group))
            && matches!(m.work, Work::Step)
            && !item.parked
            && current.is_empty()
        {
            bail!("{DAMAGED}: the item waits for a worker, but it holds no order for one");
        }
        // A worker's submitted work whose checks hadn't run.
        if let Work::Verify { order: Some(o), .. } = &m.work
            && !m
                .orders
                .iter()
                .any(|x| x.id == *o && x.state == "submitted" && x.step == item.step)
        {
            bail!("{DAMAGED}: its checks are for an order it doesn't hold");
        }
        if let Work::Verify { order, .. } = &m.work
            && let Some(o) = order
        {
            conn.execute(
                "UPDATE orders SET ended_at = ?1 WHERE id = ?2",
                params![now, new.orders[o]],
            )?;
        }
        Ok(())
    }

    /// Queues what the item needs to go on once it's resumed: its worktree
    /// first, then what its step was waiting for.
    fn queue_import_work(
        &self,
        m: &Manifest,
        id: i64,
        step: &Step,
        fetched: &Fetched,
    ) -> Result<()> {
        let item = self.item_by_id(id)?;
        let ir = self.item_rules(&item)?;
        if let Some(g) = &m.git {
            let mut input = self.script_input(&item, &ir.rules, Vec::new(), None)?;
            input.restore = Some(RestoreInput {
                id: m.export.clone(),
                uncommitted: g.uncommitted.clone(),
                merge: g.merge.as_ref().map(|x| MergeInput {
                    head: x.head.clone(),
                    message: x.message.clone(),
                }),
                refs: fetched
                    .refs
                    .iter()
                    .filter(|r| !r.ends_with("/tip"))
                    .cloned()
                    .collect(),
            });
            self.queue_job(Some(id), RESTORE_JOB, "worktree", 1, &step.id, &input, None)?;
        }
        if item.parked {
            return Ok(());
        }
        match (step.kind(), &m.work) {
            (
                Some(Kind::Agent),
                Work::Verify {
                    order: Some(_),
                    message,
                    recheck,
                    ..
                },
            ) => {
                // The last submitted order is the one its checks are for.
                let order: i64 = self.conn().query_row(
                    "SELECT id FROM orders WHERE item_id = ?1 AND state = 'submitted' ORDER BY id DESC LIMIT 1",
                    [id],
                    |r| r.get(0),
                )?;
                self.queue_verify_with(&item, Some(order), step, message, *recheck, None)?;
            }
            (
                Some(Kind::Script),
                Work::Verify {
                    order: None,
                    then: Some(then),
                    script_entry,
                    ..
                },
            ) if step.routes.contains_key(then) => {
                let job = self.queue_verify_with(&item, None, step, "", true, Some(then))?;
                if let Some(e) = script_entry {
                    self.conn().execute(
                        "UPDATE jobs SET spec = json_set(spec, '$.script_entry', json(?1)) WHERE id = ?2",
                        params![e.to_string(), job],
                    )?;
                }
            }
            (Some(Kind::Script), _) => self.queue_script(&item, &ir, step)?,
            (Some(Kind::Watch), _) => self.queue_watch(&item, &ir.rules, step, Some(self.now()))?,
            (Some(Kind::Person), _) if item.pr_number.is_some() => {
                self.queue_pr_check(&item, &ir.rules, &step.id, self.now())?;
            }
            (Some(Kind::Person), _) | (Some(Kind::Agent | Kind::Group), Work::Step) => {}
            _ => bail!("{DAMAGED}: what it was waiting for doesn't fit its step"),
        }
        Ok(())
    }
}

/// Gets the branches the item's commits may start from, from origin. Best
/// effort: what is still missing is said afterwards.
fn fetch_bases(repo: &Safe, item: &ItemData, ctx: &RepoCtx) {
    if ctx.repo.config("remote.origin.url").is_none() {
        return;
    }
    for b in [Some(&ctx.config.base_branch), item.base_branch.as_ref()]
        .into_iter()
        .flatten()
    {
        let _ = repo.try_run(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "origin",
            &format!("+refs/heads/{b}:refs/remotes/origin/{b}"),
        ]);
    }
}

/// The orders of the item's current visit to a group step.
fn visit<'a>(m: &'a Manifest, step: &'a Step) -> impl Iterator<Item = &'a OrderData> {
    let entry = m.entries.iter().map(|e| e.id).max();
    m.orders
        .iter()
        .filter(move |o| o.step == step.id && o.entry.is_some() && o.entry == entry)
}

/// An item in the middle of a group step keeps the answers its members gave
/// and offers the other orders again, so each member here needs exactly the
/// one order it has there, and an answer its action here knows.
fn group_fits(m: &Manifest, step: &Step, rules: &Rules) -> Result<()> {
    let id = &step.id;
    if !matches!(m.work, Work::Step) {
        bail!("{DAMAGED}: what it was waiting for doesn't fit its step");
    }
    let names = |mut v: Vec<&str>| {
        v.sort_unstable();
        printable(&v.join(", "))
    };
    let there = names(visit(m, step).filter_map(|o| o.member.as_deref()).collect());
    let here = names(step.members().iter().map(|x| x.id.as_str()).collect());
    if there != here {
        bail!("the group `{id}` has the members {here} here, and {there} where the item is");
    }
    let actions = rules.actions();
    for o in visit(m, step).filter(|o| o.state == "submitted") {
        let result = o.result.as_deref().unwrap_or_default();
        let known = o
            .member
            .as_deref()
            .and_then(|x| step.member(x))
            .and_then(|x| actions.get(x.action.as_deref()?))
            .is_some_and(|a| a.results.iter().any(|r| r == result));
        if !known {
            bail!(
                "{} in the group `{id}` answered `{}`, which its action here doesn't have",
                o.member.as_deref().unwrap_or_default(),
                printable(result)
            );
        }
    }
    Ok(())
}

/// Whether a pull request's address is on the forge its number is for, so
/// opening it can't lead anywhere else.
fn pr_url_fits(url: &str, forge: Option<&crate::shipped::forge::Remote>) -> bool {
    let Some(f) = forge else { return false };
    let start = format!("https://{}/{}/", f.host, f.repo).to_ascii_lowercase();
    url.len() < 500
        && url.to_ascii_lowercase().starts_with(&start)
        && url.bytes().all(|b| b.is_ascii_graphic())
}

/// What happens first once the person resumes it.
fn goes_on(step: &Step, item: &Item, work: &Work) -> String {
    let id = &step.id;
    if item.parked {
        return format!(
            "nothing: at `{id}` it has no route for its last result, as it had there; `eom log {}` shows it",
            item.key
        );
    }
    let branch = item
        .pr_branch
        .as_deref()
        .or(item.branch.as_deref())
        .unwrap_or_default();
    let then = match (step.kind(), work) {
        (_, Work::Verify { .. }) => {
            format!("EO Mini commits the work submitted at `{id}` and runs its checks")
        }
        (Some(Kind::Agent), _) if step.role.as_deref() == Some(crate::pipeline::DRIVER_ROLE) => {
            format!("the agent session does the step `{id}`")
        }
        (Some(Kind::Agent), _) => format!("a worker does the step `{id}`"),
        (Some(Kind::Group), _) => {
            format!("those of the group `{id}` who haven't answered yet do their part")
        }
        (Some(Kind::Person), _) => format!("the question at `{id}` waits for the person's answer"),
        (Some(Kind::Watch), _) => format!("EO Mini watches its pull request at `{id}`"),
        _ => {
            let run = step.run.as_deref().unwrap_or_default();
            if run.starts_with("eom:publish@") {
                format!("EO Mini pushes {branch} and opens or updates its pull request (`{id}`)")
            } else {
                format!("EO Mini runs {run} (`{id}`)")
            }
        }
    };
    format!("its worktree is made and set up, then {then}")
}
