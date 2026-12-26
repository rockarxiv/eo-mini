//! `item_preview`: what `item_create` would start from, without making
//! anything (review finding 8). It resolves the repository, the base commit,
//! the rules and the pipeline through the same code as `item_create`
//! (`Engine::resolve_new`), so a preview that says `ok` is one `item_create`
//! accepts, and a problem it lists is the one `item_create` would refuse with.

use anyhow::Result;
use serde_json::{Value, json};

use crate::engine::{Engine, rules_from};
use crate::project::EOM_DIR;
use crate::validate::Severity;

impl Engine {
    /// `ask` carries what item_create would get: the repository, the
    /// pipeline, the branch settings and the blockers.
    pub fn item_preview(&self, ask: &crate::engine::NewItem) -> Result<Value> {
        let repo = ask.repo.as_deref();
        let pipeline = ask.pipeline.as_deref();
        let refused = |why: String, mut v: Value| {
            v["ok"] = json!(false);
            v["problems"] = json!([why]);
            v["rule"] = json!(
                "item_create would refuse this. Tell the person the problem in plain words; fix nothing on your own."
            );
            v
        };
        let ctx = match self.repo_for_new_item(repo) {
            Ok(c) => c,
            Err(e) => return Ok(refused(format!("{e:#}"), json!({}))),
        };
        let mut out = json!({
            "repo": (!ctx.name.is_empty()).then(|| ctx.name.clone()),
            "base_branch": ctx.config.base_branch,
        });
        let has_origin = ctx.repo.config("remote.origin.url").is_some();
        let branch = match self.branch_preview(&ctx, ask) {
            Ok(b) => b,
            Err(e) => return Ok(refused(format!("{e:#}"), out)),
        };
        for (k, v) in branch.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        let own_base = ask
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        let new = match self.resolve_new(ctx, pipeline, own_base) {
            Ok(n) => n,
            Err(e) => return Ok(refused(format!("{e:#}"), out)),
        };
        let file = format!("{EOM_DIR}/pipelines/{}.yaml", new.name);
        out["base_commit"] = json!(new.base_commit);
        out["rules_from"] = json!(rules_from(&new.rules));
        let mut title_warning = None;
        // The test profiles item_create can pick, and what the asked ones run.
        if let Ok(config) = new.rules.config() {
            let mut available = serde_json::Map::new();
            available.insert(
                crate::profiles::ALL.into(),
                json!(match config.test_cmd.as_deref().map(str::trim) {
                    Some(c) if !c.is_empty() => format!("the whole suite: {c}"),
                    _ => "the whole suite (no test_cmd is set, so nothing runs)".to_string(),
                }),
            );
            available.insert(crate::profiles::NONE.into(), json!("no tests"));
            for (name, cmds) in &config.test_profiles {
                if crate::profiles::name_problem(name).is_none() {
                    available.insert(name.clone(), json!(cmds.list().join(", then ")));
                }
            }
            let mut tests = json!({ "available": available });
            match crate::profiles::choose(&ask.test_profiles, &config.test_profiles) {
                Ok(picked) => {
                    let plan = crate::profiles::Plan::of(
                        picked.as_deref(),
                        config.test_cmd.as_deref(),
                        &config.test_profiles,
                    );
                    tests["picked"] =
                        json!(picked.unwrap_or_else(|| vec![crate::profiles::ALL.to_string()]));
                    tests["runs"] = json!(plan.commands);
                }
                Err(e) => return Ok(refused(format!("{e:#}"), out)),
            }
            out["test_profiles"] = tests;
            if let Some(format) = &config.pr_title {
                match crate::pr_description::format_problem(format) {
                    None => {
                        out["pr_title"] = json!({
                            "format": format,
                            "rule": "This repository's pull requests are titled this way: {title} is the item's title and {ticket} its outside ticket or else its key. Its CI may check titles, so give the item a title that fits: where the format has no type like `feat:` in front and the repository's titles have one, start the item's title with it.",
                        });
                    }
                    Some(why) => {
                        title_warning = Some(format!(
                            "{why}. Until it's fixed, pull requests are titled {{ticket}}: {{title}}."
                        ))
                    }
                }
            }
        }
        out["pipeline"] = json!(new.name);

        let mut problems: Vec<String> = Vec::new();
        if let Err(e) = &new.runnable {
            problems.push(format!("{e:#}"));
        }
        let warnings: Vec<String> = new
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| f.to_string())
            .chain(title_warning)
            .collect();
        problems.extend(
            new.findings
                .iter()
                .filter(|f| f.severity == Severity::Error)
                .map(|f| format!("{file} has problems, so no item would be made. {f}")),
        );
        match &new.pipeline {
            Ok(p) => {
                out["delivers"] = json!(crate::projects::delivery_line(&new.name, p));
                out["steps"] = json!(
                    p.steps
                        .iter()
                        .map(|s| json!({ "id": s.id, "kind": s.kind, "run": s.run }))
                        .collect::<Vec<_>>()
                );
                let runs = |prefix: &str| {
                    p.steps
                        .iter()
                        .any(|s| s.run.as_deref().is_some_and(|r| r.starts_with(prefix)))
                };
                let pushes = runs("eom:sync") || runs("eom:publish");
                let config = new.rules.config()?;
                let forge = crate::shipped::forge::Remote::for_repo(&config, &new.ctx.repo);
                let github_repo = forge.as_ref().and_then(|f| f.github_repo());
                let (can_push, why) = if !pushes {
                    (true, "This pipeline pushes nothing.".to_string())
                } else if !has_origin {
                    (
                        false,
                        "This pipeline pushes, but the repository has no `origin` remote.".into(),
                    )
                } else if let Some(f) = &forge {
                    (
                        true,
                        format!(
                            "Checked here: `origin` and the {} repository ({}). Whether `{}` is signed in and may push is checked when the push runs.",
                            f.kind.label(),
                            f.describe(),
                            f.kind.cli()
                        ),
                    )
                } else {
                    (
                        false,
                        "This pipeline opens a pull request, but `origin` isn't on GitHub or GitLab, and neither `forge` nor github_repo is set.".into(),
                    )
                };
                if !can_push {
                    problems.push(format!(
                        "{why} Items would make it as far as the first push, then stop."
                    ));
                }
                out["push"] = json!({
                    "pushes": pushes,
                    "origin": has_origin,
                    "github_repo": github_repo,
                    "forge": forge,
                    "can_push": can_push,
                    "why": why,
                });
            }
            Err(e) => {
                if problems.is_empty() {
                    problems.push(format!("{file} doesn't read: {e:#}"));
                }
            }
        }
        // Only problems that would stop item_create make it refuse; a push
        // that can't happen is reported but doesn't stop the item being made.
        let refuses = new.runnable.is_err()
            || new.pipeline.is_err()
            || new.findings.iter().any(|f| f.severity == Severity::Error);
        out["ok"] = json!(problems.is_empty());
        out["item_create_accepts"] = json!(!refuses);
        out["problems"] = json!(problems);
        out["warnings"] = json!(warnings);
        out["notes"] = json!(new.notes);
        out["rule"] = json!(if problems.is_empty() {
            "item_create would make this item from these rules."
        } else if refuses {
            "item_create would refuse this. Tell the person the problem in plain words; fix nothing on your own."
        } else {
            "item_create would make this item, but it would stop where the problem says. Tell the person before you create it."
        });
        Ok(out)
    }
}
