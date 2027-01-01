//! `eom:verify@1`: the commit and verify job (plan §7).
//!
//! On `submit` for a step with `verify:`, it commits the item's worktree with
//! the worker's message, then runs the step's checks on that commit. The
//! `tests` check runs in the item's verify checkout: a linked worktree on a
//! detached `HEAD` in EO Mini's data folder, moved to the commit with
//! `checkout --force` and `clean -fdx` (keeping `verify.keep`), set up again
//! only when it's new or a setup input changed. From phase 2 the setup and
//! the tests run in the verify sandbox (`crate::sandbox`): setup with the
//! network, the tests without it unless `verify.network` says so. Hooks the
//! project asked for run there too, after the tests pass.
//!
//! A check that fails answers `verify_failed`, for the worker; a problem in
//! the job itself (a broken worktree, a setup the item didn't cause to fail)
//! answers `failed`, for the person. It's safe to run again: a retry finds the
//! commit already made and checks it.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    Input, Output, SandboxInput, VerifyInput, check_pointer, find_admin_dir, strip_ansi, tail,
};
use crate::git::Safe;
use crate::sandbox;
use crate::setup_secrets::SetupSecrets;

/// New files above this size get a warning, for jobs queued without a size
/// limit (as phase 1 did).
pub const SIZE_LIMIT: u64 = 1024 * 1024;

/// The size limit for new and binary files, in megabytes, unless
/// `verify.size_limit_mb` says otherwise.
pub const DEFAULT_SIZE_LIMIT_MB: u64 = 5;

/// How many changed files the secret scan reads at most.
const SCAN_FILES: usize = 5000;

/// How much of a failing command's output goes into the entry.
const OUTPUT_TAIL: usize = 4000;
/// How much of the end of a command's log EO Mini reads back: enough to see
/// why it failed, without holding a runaway log in memory.
const LOG_READ: u64 = 256 << 10;

/// The last `max` bytes of the file at `path`, or nothing when it can't be read.
fn log_tail(path: &Path, max: u64) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max {
        let _ = f.seek(SeekFrom::Start(len - max));
    }
    let mut bytes = Vec::new();
    let _ = f.take(max).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The file the setup command's output goes to, started anew by each run
/// that needs the setup. `eom logs --follow` reads it while it's written.
pub(crate) fn setup_log(setup_state: &Path) -> PathBuf {
    setup_state.with_extension("log")
}

/// The same for the tests (`tests`) and each hook (its name).
pub(crate) fn command_log(setup_state: &Path, key: &str, what: &str) -> PathBuf {
    setup_state.with_file_name(format!("{key}.{what}.log"))
}

/// How many failed logs are kept for each log name (`APP-1.tests`, ...).
const KEEP_FAILED: usize = 10;
/// The most of a failed log that is kept: its last 4 MiB.
const KEEP_BYTES: u64 = 4 << 20;
/// How much before that is read with it, so that a secret the cut falls in
/// is still recognised.
const CUT_CONTEXT: u64 = 4 << 10;

/// A command's log as it may stay on disk: its last [`KEEP_BYTES`], without
/// terminal codes, which can split a secret, and with what looks like a
/// secret replaced by `[redacted]`.
fn fit_to_keep(log: &Path) -> std::io::Result<String> {
    use std::io::{Seek, SeekFrom};
    let mut from = fs::File::open(log)?;
    let cut = from.metadata()?.len().saturating_sub(KEEP_BYTES);
    let before = cut.min(CUT_CONTEXT);
    from.seek(SeekFrom::Start(cut - before))?;
    let mut bytes = Vec::new();
    from.take(before + KEEP_BYTES).read_to_end(&mut bytes)?;
    let plain = |b: &[u8]| strip_ansi(&String::from_utf8_lossy(b));
    let text = plain(&bytes);
    let mut start = plain(&bytes[..bytes.len().min(before as usize)])
        .len()
        .min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let kept = crate::scan::redact_from(&text, start);
    Ok(if cut > 0 {
        format!("[… the first {cut} bytes aren't kept]\n{kept}")
    } else {
        kept
    })
}

/// Makes the files the commands of `checkout`'s last run wrote fit to stay,
/// once no run comes after it. Until then they hold the output as it came,
/// which `eom logs --follow` reads by its place in the file.
pub(crate) fn clean_logs(checkout: &Path) {
    let (Some(dir), Some(key)) = (
        checkout.parent(),
        checkout.file_name().and_then(|n| n.to_str()),
    ) else {
        return;
    };
    let prefix = format!("{key}.");
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let ours = name
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".log"));
        if ours && let Ok(text) = fit_to_keep(&e.path()) {
            let _ = crate::paths::write_atomic(&e.path(), &text);
        }
    }
}

/// Keeps a copy of a failed command's log in `logs/` beside it, named for
/// the log and the time, so the next run can't overwrite it, and keeps only
/// the newest [`KEEP_FAILED`] for that log name. The copy is redacted
/// ([`fit_to_keep`]). Returns its path.
///
/// A copy's number is never below one already kept for that log name, even
/// when several copies land in the same millisecond or the clock steps back:
/// a reused, older number would sort the new copy first and remove it at once.
pub(crate) fn keep_failed(log: &Path) -> Option<PathBuf> {
    let dir = log.parent()?.join("logs");
    let stem = log.file_stem()?.to_str()?.to_string();
    fs::create_dir_all(&dir).ok()?;
    let text = fit_to_keep(log).ok()?;
    let kept_copies = |dir: &Path| -> Option<Vec<(i64, PathBuf)>> {
        let prefix = format!("{stem}.");
        let mut copies: Vec<(i64, PathBuf)> = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                let at = name
                    .strip_prefix(&prefix)?
                    .strip_suffix(".log")?
                    .parse()
                    .ok()?;
                Some((at, e.path()))
            })
            .collect();
        copies.sort();
        Some(copies)
    };
    let newest = kept_copies(&dir)?.last().map(|(at, _)| *at);
    let mut at = match newest {
        Some(n) => crate::ids::now_ms().max(n + 1),
        None => crate::ids::now_ms(),
    };
    let mut kept = dir.join(format!("{stem}.{at}.log"));
    // Another process may keep a copy of the same log at the same moment.
    let mut to = loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&kept)
        {
            Ok(f) => break f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                at += 1;
                kept = dir.join(format!("{stem}.{at}.log"));
            }
            Err(_) => return None,
        }
    };
    to.write_all(text.as_bytes()).ok()?;
    let olds = kept_copies(&dir)?;
    let extra = olds.len().saturating_sub(KEEP_FAILED);
    for (_, p) in olds.into_iter().take(extra) {
        let _ = fs::remove_file(p);
    }
    Some(kept)
}

/// Lockfiles: setup inputs when `verify.setup_inputs` names none, and exempt
/// from the size limit.
pub const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "bun.lock",
    "Cargo.lock",
    "go.sum",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "requirements.txt",
    "Gemfile.lock",
    "composer.lock",
];

/// Paths that configure an agent host (plan §4).
const AGENT_CONFIG_DIRS: &[&str] = &[".claude", ".codex", ".agents"];
const AGENT_CONFIG_FILES: &[&str] = &[".mcp.json", "CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];

pub fn run(input: &Input) -> Output {
    match verify(input) {
        Ok(out) => out,
        Err(e) => Output::failed(format!("{e:#}"), json!({})),
    }
}

/// A check's outcome, for the entry.
#[derive(Default)]
struct Check {
    name: String,
    ok: bool,
    note: String,
    output: Option<String>,
    /// Where the failed command's whole log is kept.
    log: Option<String>,
}

impl Check {
    fn to_json(&self) -> Value {
        let mut v = json!({ "check": self.name, "ok": self.ok, "note": self.note });
        if let Some(o) = &self.output {
            v["output"] = json!(o);
        }
        if let Some(l) = &self.log {
            v["log"] = json!(l);
        }
        v
    }
}

fn verify(input: &Input) -> Result<Output> {
    let v = input
        .verify
        .as_ref()
        .ok_or_else(|| anyhow!("the job has no verify settings"))?;
    let path = &input.worktree;
    let common = &input.repo.common_dir;
    let Some(admin) = find_admin_dir(common, path) else {
        bail!(
            "the item's worktree at {} is gone, so there's nothing to commit",
            path.display()
        );
    };
    // A worker that rewrote the `.git` file could point git anywhere; the
    // person looks at that, not the worker.
    check_pointer(path, &admin)?;
    let wt = identity(Safe::worktree(&admin, path));

    let head_ref = wt.try_run(&["symbolic-ref", "--quiet", "HEAD"]);
    let want_ref = format!("refs/heads/{}", input.branch);
    if head_ref.as_deref() != Some(want_ref.as_str()) {
        return Ok(failed_check(
            "commit",
            format!(
                "the worktree is on {} instead of the item's branch {}. Check out {} again in {}, keeping your changes, and submit again",
                head_ref
                    .as_deref()
                    .map(|r| r.trim_start_matches("refs/heads/"))
                    .unwrap_or("a detached commit"),
                input.branch,
                input.branch,
                path.display()
            ),
            None,
        ));
    }
    let previous = v
        .last_verified
        .clone()
        .or_else(|| input.base_commit.clone())
        .ok_or_else(|| anyhow!("the item has no base commit to compare with"))?;

    // A commit job that died may have left its lock behind; nothing else
    // writes this index while the order is submitted.
    let _ = fs::remove_file(admin.join("index.lock"));

    let merging = admin.join("MERGE_HEAD").exists();
    let markers = conflict_markers(&wt, path)?;
    if !markers.is_empty() {
        return Ok(failed_check(
            "commit",
            format!(
                "these files still have conflict markers, so nothing was committed. Resolve them and submit again:\n{}",
                markers.join("\n")
            ),
            None,
        ));
    }

    // Stage tracked changes and new files that .gitignore doesn't exclude,
    // never the files `verify.copy` lists. A recheck commits nothing: it
    // checks the commit the worktree already holds.
    let mut committed = false;
    if !v.recheck {
        let mut add: Vec<String> = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
        for c in &input.copy {
            add.push(format!(":(exclude,literal){c}"));
        }
        let add_refs: Vec<&str> = add.iter().map(String::as_str).collect();
        wt.run(&add_refs)
            .context("can't stage the worktree's changes")?;
        let staged = wt
            .try_run(&["diff", "--cached", "--quiet", "HEAD", "--"])
            .is_none();
        if staged || merging {
            let message = v.message.trim();
            if message.is_empty() {
                bail!("the commit message is empty");
            }
            wt.run(&[
                "-c",
                if v.sign {
                    "commit.gpgSign=true"
                } else {
                    "commit.gpgSign=false"
                },
                "commit",
                "--quiet",
                "--no-verify",
                "--cleanup=strip",
                "-m",
                message,
            ])
            .context("can't commit the worktree")?;
            committed = true;
        }
    }
    let commit = wt.run(&["rev-parse", "HEAD"])?;
    let parents: Vec<String> = wt
        .run(&["rev-list", "--parents", "-n", "1", &commit])?
        .split_whitespace()
        .skip(1)
        .map(str::to_string)
        .collect();
    let merge = parents.len() > 1;

    // What the item's side changed since the last verified commit. On a merge
    // commit, what came in from the other side isn't the item's.
    let changed = item_paths(&wt, &previous, &commit, &parents, None)?;
    let added = item_paths(&wt, &previous, &commit, &parents, Some("A"))?;

    let mut checks: Vec<Check> = Vec::new();
    let mut new_files: Vec<String> = Vec::new();
    let mut large: Vec<Value> = Vec::new();
    let mut secret_findings: Vec<crate::scan::Finding> = Vec::new();
    let mut allowed_found: Vec<String> = Vec::new();
    let mut agent_config: Vec<String> = Vec::new();
    let mut rule_edits: Vec<String> = Vec::new();
    let mut setup_note = Value::Null;
    for name in &v.checks {
        match name.as_str() {
            "commit" => {
                let same = commit == previous
                    || wt
                        .try_run(&["diff", "--quiet", &previous, &commit, "--"])
                        .is_some();
                checks.push(if same {
                    Check {
                        name: name.clone(),
                        ok: false,
                        note: format!(
                            "there are no changes beyond {}, the last verified commit. Make the change and submit done, or, if nothing needed changing, submit no_change with the reason",
                            short(&previous)
                        ),
                        output: None,
                        log: None,
                    }
                } else {
                    Check {
                        name: name.clone(),
                        ok: true,
                        note: format!("{} file(s) changed", changed.len()),
                        output: None,
                        log: None,
                    }
                });
            }
            "staged-files" => {
                new_files = added.clone();
                let limit = v
                    .size_limit_mb
                    .map(|mb| mb * 1024 * 1024)
                    .unwrap_or(SIZE_LIMIT);
                // New files, and changed files git treats as binary.
                let mut sized: Vec<String> = added.clone();
                if v.size_limit_mb.is_some() {
                    for f in binary_paths(&wt, &previous, &commit)? {
                        if changed.contains(&f) && !sized.contains(&f) {
                            sized.push(f);
                        }
                    }
                }
                for f in &sized {
                    let size: u64 = wt
                        .try_run(&["cat-file", "-s", &format!("{commit}:{f}")])
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let lockfile = Path::new(f)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| LOCKFILES.contains(&n));
                    if size > limit && !lockfile {
                        large.push(json!({ "path": f, "bytes": size }));
                    }
                }
                let names = || {
                    large
                        .iter()
                        .map(|l| {
                            format!(
                                "{} ({:.1} MB)",
                                l["path"].as_str().unwrap_or_default(),
                                l["bytes"].as_u64().unwrap_or(0) as f64 / 1_048_576.0
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                checks.push(match v.size_limit_mb {
                    Some(mb) if !large.is_empty() => Check {
                        name: name.clone(),
                        ok: false,
                        note: format!(
                            "these files are over the {mb} MB limit for new and binary files: {}. Take them out of the change (remove them, or add them to .gitignore) and submit again; if the item needs them, call ask",
                            names()
                        ),
                        output: None,
                        log: None,
                    },
                    Some(_) => Check {
                        name: name.clone(),
                        ok: true,
                        note: format!("{} new file(s)", added.len()),
                        output: None,
                        log: None,
                    },
                    None => Check {
                        name: name.clone(),
                        ok: true,
                        note: if large.is_empty() {
                            format!("{} new file(s)", added.len())
                        } else {
                            format!(
                                "{} new file(s); {} over {} KiB, which this job only warns about",
                                added.len(),
                                large.len(),
                                SIZE_LIMIT / 1024
                            )
                        },
                        output: None,
                        log: None,
                    },
                });
            }
            "secret-scan" => {
                let own = crate::secret_patterns::Compiled::new(&v.secret_patterns)?;
                let found = scan_item(&wt, &previous, &commit, &parents, &changed, &own)?;
                for f in found {
                    if v.allowed_findings.contains(&f.fingerprint) {
                        if !allowed_found.contains(&f.fingerprint) {
                            allowed_found.push(f.fingerprint.clone());
                        }
                    } else if !secret_findings
                        .iter()
                        .any(|s| s.fingerprint == f.fingerprint && s.path == f.path)
                    {
                        secret_findings.push(f);
                    }
                }
                checks.push(if secret_findings.is_empty() {
                    Check {
                        name: name.clone(),
                        ok: true,
                        note: if allowed_found.is_empty() {
                            "nothing that looks like a secret in what the item changed".into()
                        } else {
                            format!(
                                "nothing new that looks like a secret; {} finding(s) the person allowed",
                                allowed_found.len()
                            )
                        },
                        output: None,
                        log: None,
                    }
                } else {
                    Check {
                        name: name.clone(),
                        ok: false,
                        note: format!(
                            "the change adds what looks like a secret:\n{}",
                            secret_findings
                                .iter()
                                .map(|f| format!(
                                    "- {}:{} ({}): {}",
                                    f.path, f.line, f.rule, f.preview
                                ))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                        output: None,
                        log: None,
                    }
                });
            }
            "no-rule-edits" => {
                rule_edits = changed
                    .iter()
                    .filter(|p| {
                        Path::new(p)
                            .components()
                            .next()
                            .and_then(|c| c.as_os_str().to_str())
                            == Some(crate::project::EOM_DIR)
                    })
                    .cloned()
                    .collect();
                checks.push(if rule_edits.is_empty() || v.allow_rule_edits {
                    Check {
                        name: name.clone(),
                        ok: true,
                        note: if rule_edits.is_empty() {
                            "no changes under eom/".into()
                        } else {
                            "changes under eom/, which this item may make".into()
                        },
                        output: None,
                        log: None,
                    }
                } else {
                    Check {
                        name: name.clone(),
                        ok: false,
                        note: format!(
                            "the commit changes EO Mini's rules under eom/ ({}), which this item may not do. Undo those changes and submit again; if the item needs them, call ask",
                            rule_edits.join(", ")
                        ),
                        output: None,
                        log: None,
                    }
                });
            }
            "agent-config-edits" => {
                agent_config = changed
                    .iter()
                    .filter(|p| is_agent_config(p))
                    .cloned()
                    .collect();
                checks.push(Check {
                    name: name.clone(),
                    ok: true,
                    note: if agent_config.is_empty() {
                        "no agent settings changed".into()
                    } else {
                        format!(
                            "the commit changes agent settings, which the reviewer and the person should look at: {}",
                            agent_config.join(", ")
                        )
                    },
                    output: None,
                    log: None,
                });
            }
            "tests" => {}
            other => checks.push(Check {
                name: other.to_string(),
                ok: false,
                note: format!("`{other}` isn't a check this eom runs"),
                output: None,
                log: None,
            }),
        }
    }

    let mut result_entry = json!({
        "commit": commit,
        "previous": previous,
        "committed": committed,
        "merge": merge,
        "new_files": new_files.iter().take(100).collect::<Vec<_>>(),
        "large_files": large,
        "agent_config": agent_config,
        "rule_edits": rule_edits,
    });
    if !secret_findings.is_empty() {
        result_entry["secret_findings"] = json!(secret_findings);
    }
    if !allowed_found.is_empty() {
        result_entry["allowed_findings"] = json!(allowed_found);
    }

    // The tests run last, and only when the quick checks passed.
    let quick_failed = checks.iter().any(|c| !c.ok);
    if v.checks.iter().any(|c| c == "tests") {
        if quick_failed {
            checks.push(Check {
                name: "tests".into(),
                ok: true,
                note: "not run, because another check failed".into(),
                output: None,
                log: None,
            });
        } else {
            match run_tests(input, v, &commit, &previous)? {
                Tests::Ran(check, setup) => {
                    setup_note = setup;
                    let passed = check.ok;
                    checks.push(check);
                    if passed && !v.hooks.is_empty() {
                        checks.extend(run_hooks(input, v, &commit)?);
                    }
                }
                Tests::Blocked {
                    message,
                    output,
                    log,
                } => {
                    let failed = Check {
                        name: "tests".into(),
                        ok: false,
                        note: message.clone(),
                        output: Some(output.clone()),
                        log: log.clone(),
                    };
                    result_entry["checks"] = json!(
                        checks
                            .iter()
                            .chain([&failed])
                            .map(Check::to_json)
                            .collect::<Vec<_>>()
                    );
                    result_entry["failed"] = json!(["tests"]);
                    result_entry["sandbox"] = json!(true);
                    let text = if output.is_empty() {
                        message
                    } else {
                        format!("{message}\n{output}{}", kept_line(&log))
                    };
                    return Ok(Output::failed(text, result_entry));
                }
                Tests::SetupFailed {
                    item_changed_inputs,
                    message,
                    output,
                    log,
                } => {
                    let failed = Check {
                        name: "tests".into(),
                        ok: false,
                        note: message.clone(),
                        output: Some(output.clone()),
                        log: log.clone(),
                    };
                    result_entry["checks"] = json!(
                        checks
                            .iter()
                            .chain([&failed])
                            .map(Check::to_json)
                            .collect::<Vec<_>>()
                    );
                    result_entry["failed"] = json!(["tests"]);
                    if item_changed_inputs {
                        return Ok(Output {
                            state: serde_json::Value::Null,
                            result: "verify_failed".into(),
                            comment: Some(format!("{message}\n{output}{}", kept_line(&log))),
                            entry: result_entry,
                        });
                    }
                    // The setup command broke on something the item didn't
                    // change: a `setup` failure (plan §12).
                    result_entry["setup_failed"] = json!(true);
                    return Ok(Output::failed(
                        format!("{message}\n{output}{}", kept_line(&log)),
                        result_entry,
                    ));
                }
            }
        }
    }

    let failed: Vec<String> = checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| c.name.clone())
        .collect();
    result_entry["checks"] = json!(checks.iter().map(Check::to_json).collect::<Vec<_>>());
    result_entry["setup"] = setup_note;
    if failed.is_empty() {
        let mut comment = format!(
            "EO Mini {} {} and its checks passed.",
            if committed {
                "committed the work as"
            } else {
                "checked"
            },
            short(&commit)
        );
        if !large.is_empty() {
            comment.push_str(&format!(
                " Large new files: {}.",
                large
                    .iter()
                    .filter_map(|l| l["path"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !result_entry["agent_config"]
            .as_array()
            .is_none_or(|a| a.is_empty())
        {
            comment.push_str(" It changes agent settings; look at those files closely.");
        }
        return Ok(Output {
            state: serde_json::Value::Null,
            result: "verified".into(),
            comment: Some(comment),
            entry: result_entry,
        });
    }
    result_entry["failed"] = json!(failed);
    let detail: Vec<String> = checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| match &c.output {
            Some(o) => format!("{}: {}\n{}{}", c.name, c.note, o, kept_line(&c.log)),
            None => format!("{}: {}", c.name, c.note),
        })
        .collect();
    Ok(Output {
        state: serde_json::Value::Null,
        result: "verify_failed".into(),
        comment: Some(detail.join("\n\n")),
        entry: result_entry,
    })
}

/// The line that says where a failed command's whole log is kept.
fn kept_line(log: &Option<String>) -> String {
    log.as_deref()
        .map(|l| format!("\nThe whole output is kept in {l}."))
        .unwrap_or_default()
}

/// A `verify_failed` answer from a check that fails before anything is
/// committed or compared.
fn failed_check(name: &str, note: String, output: Option<String>) -> Output {
    let check = Check {
        name: name.to_string(),
        ok: false,
        note: note.clone(),
        output,
        log: None,
    };
    Output {
        state: serde_json::Value::Null,
        result: "verify_failed".into(),
        comment: Some(format!("{name}: {note}")),
        entry: json!({ "checks": [check.to_json()], "failed": [name] }),
    }
}

/// Commits use the person's git identity, or EO Mini's when there's none.
fn identity(s: Safe) -> Safe {
    let has_name = s.try_run(&["config", "user.name"]).is_some();
    let has_email = s.try_run(&["config", "user.email"]).is_some();
    let mut s = s;
    if !has_name {
        s = s
            .with_env("GIT_AUTHOR_NAME", "EO Mini")
            .with_env("GIT_COMMITTER_NAME", "EO Mini");
    }
    if !has_email {
        s = s
            .with_env("GIT_AUTHOR_EMAIL", "eom@localhost")
            .with_env("GIT_COMMITTER_EMAIL", "eom@localhost");
    }
    s
}

fn short(c: &str) -> String {
    c.chars().take(12).collect()
}

fn is_agent_config(p: &str) -> bool {
    let path = Path::new(p);
    let comps: Vec<&str> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    comps.iter().any(|c| AGENT_CONFIG_DIRS.contains(c))
        || comps.last().is_some_and(|f| AGENT_CONFIG_FILES.contains(f))
}

/// Files in the worktree that still hold conflict markers: what `git diff
/// --check` reports, and a scan of every changed or new file.
fn conflict_markers(wt: &Safe, root: &Path) -> Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    if let Ok(out) = wt.command(&["diff", "--check", "HEAD", "--"]).output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(loc) = line.strip_suffix(": leftover conflict marker") {
                found.push(loc.to_string());
            }
        }
    }
    let status = wt.command(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ]);
    let out = status_output(status)?;
    for rec in out.split('\0').filter(|r| r.len() > 3) {
        let rel = &rec[3..];
        let file = root.join(rel);
        let Ok(meta) = fs::symlink_metadata(&file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            let marker = ["<<<<<<<", ">>>>>>>"].iter().any(|m| {
                line.strip_prefix(m)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
            });
            if marker {
                let loc = format!("{rel}:{}", i + 1);
                if !found.contains(&loc) {
                    found.push(loc);
                }
            }
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn status_output(mut c: Command) -> Result<String> {
    let out = c.output().context("can't run git status")?;
    if !out.status.success() {
        bail!(
            "git status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The paths the item's side changed between `from` and `to`, optionally
/// only those with a diff status (`A` for new files). When `to` is a merge
/// commit, paths whose content matches the merged-in side are left out.
pub(super) fn item_paths(
    wt: &Safe,
    from: &str,
    to: &str,
    parents: &[String],
    filter: Option<&str>,
) -> Result<Vec<String>> {
    let mut args = vec!["diff", "--name-only", "-z", "--no-renames"];
    let f;
    if let Some(x) = filter {
        f = format!("--diff-filter={x}");
        args.push(&f);
    }
    args.extend([from, to, "--"]);
    let out = wt.run(&args)?;
    let mut paths: Vec<String> = out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    if parents.len() > 1 {
        let theirs = &parents[1];
        paths.retain(|p| {
            let ours = wt.try_run(&["rev-parse", "--verify", "--quiet", &format!("{to}:{p}")]);
            let in_theirs =
                wt.try_run(&["rev-parse", "--verify", "--quiet", &format!("{theirs}:{p}")]);
            ours != in_theirs
        });
    }
    Ok(paths)
}

/// Paths git treats as binary between two commits.
pub(super) fn binary_paths(wt: &Safe, from: &str, to: &str) -> Result<Vec<String>> {
    let out = wt.run(&["diff", "--numstat", "-z", "--no-renames", from, to, "--"])?;
    Ok(out
        .split('\0')
        .filter_map(|rec| rec.strip_prefix("-\t-\t"))
        .map(str::to_string)
        .collect())
}

/// The lines a file's diff adds, with their line numbers in `to`.
fn added_lines(wt: &Safe, from: &str, to: &str, path: &str) -> Vec<(u64, String)> {
    let Some(diff) = wt.try_run(&[
        "diff",
        "-U0",
        "--no-color",
        "--no-ext-diff",
        "--no-renames",
        from,
        to,
        "--",
        &format!(":(literal){path}"),
    ]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut line_no: u64 = 0;
    for l in diff.lines() {
        if let Some(h) = l.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            line_no = h
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if l.starts_with("+++") || l.starts_with("---") {
            continue;
        } else if let Some(text) = l.strip_prefix('+') {
            out.push((line_no, text.to_string()));
            line_no += 1;
        }
    }
    out
}

/// What looks like a secret in the lines the item introduced since `previous`
/// (plan §4). On a merge commit, lines that the other side already had came
/// from the base branch, which the item can't change, so they're skipped.
pub(super) fn scan_item(
    wt: &Safe,
    previous: &str,
    commit: &str,
    parents: &[String],
    changed: &[String],
    own: &crate::secret_patterns::Compiled,
) -> Result<Vec<crate::scan::Finding>> {
    let binary = binary_paths(wt, previous, commit)?;
    let mut found = Vec::new();
    for path in changed.iter().take(SCAN_FILES) {
        if binary.contains(path) {
            continue;
        }
        let lines = added_lines(wt, previous, commit, path);
        if lines.is_empty() {
            continue;
        }
        let theirs: std::collections::HashSet<String> = if parents.len() > 1 {
            wt.try_run(&["show", &format!("{}:{path}", parents[1])])
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        } else {
            Default::default()
        };
        for (n, text) in lines {
            if theirs.contains(&text) {
                continue;
            }
            found.extend(crate::scan::scan_line(path, n, &text, own));
        }
    }
    Ok(found)
}

enum Tests {
    Ran(Check, Value),
    SetupFailed {
        item_changed_inputs: bool,
        message: String,
        output: String,
        log: Option<String>,
    },
    /// The sandbox couldn't start, or blocked what the commands needed: for
    /// the person, not the worker.
    Blocked {
        message: String,
        output: String,
        log: Option<String>,
    },
}

/// How the setup and test commands run: in the verify sandbox, or (for a job
/// queued without it, or a project that turned it off) as they are.
pub(crate) struct Runner<'a> {
    pub checkout: PathBuf,
    pub common_dir: PathBuf,
    pub key: String,
    pub sandbox: Option<(sandbox::Tool, &'a SandboxInput)>,
    /// The item's build folder the commands build in (`verify.reuse_build`).
    pub build: Option<PathBuf>,
    /// The most build jobs at once; `None` for no limit (`verify.jobs`).
    pub jobs: Option<u32>,
    /// `verify.env`: the variables whose own value the commands get, a job
    /// limit among them.
    pub env: Vec<String>,
    /// What setup gets, and no other command (`setup_secrets`).
    pub secrets: SetupSecrets,
}

/// How a command ended: whether it passed, its exit, the end of its output,
/// and where a failed run's whole log is kept.
type Ended = (bool, String, String, Option<String>);

impl Runner<'_> {
    pub(crate) fn new<'a>(
        checkout: &Path,
        common_dir: &Path,
        key: &str,
        sb: &'a SandboxInput,
        secrets: SetupSecrets,
    ) -> Result<Runner<'a>> {
        // Windows has no verify sandbox yet: the commands run as they are
        // there, and `eom doctor` says so (`sandbox::NONE_ON_WINDOWS`).
        let sandbox = if sb.enabled && !cfg!(windows) {
            Some((sandbox::tool()?, sb))
        } else {
            None
        };
        Ok(Runner {
            checkout: checkout.to_path_buf(),
            common_dir: common_dir.to_path_buf(),
            key: key.to_string(),
            sandbox,
            build: sb.build_dir.clone(),
            jobs: sandbox::resolve_jobs(sb.jobs),
            env: sb.env.clone(),
            secrets,
        })
    }

    /// The command, with setup's secrets when it's `setup`, and without any
    /// variable of their names when it isn't.
    fn command(&self, cmd: &str, network: bool, setup: bool) -> Result<Command> {
        let mut c = self.plain_command(cmd, network)?;
        for name in self.secrets.names() {
            c.env_remove(name);
        }
        if setup {
            c.envs(self.secrets.vars());
        }
        Ok(c)
    }

    fn plain_command(&self, cmd: &str, network: bool) -> Result<Command> {
        let extra = [
            ("EOM_ITEM", self.key.clone()),
            ("EOM_WORKTREE", self.checkout.to_string_lossy().to_string()),
            ("EOM_VERIFY", "1".to_string()),
        ];
        Ok(match &self.sandbox {
            Some((tool, sb)) => {
                let dirs = sandbox::Dirs::new(&sb.data_dir, &self.key);
                let spec = sandbox::spec(
                    &self.checkout,
                    &self.common_dir,
                    &sb.data_dir,
                    &dirs,
                    &sandbox::Settings {
                        caches: &sb.caches,
                        env: &sb.env,
                        read: &sb.read,
                        build: self.build.as_deref(),
                        jobs: self.jobs,
                    },
                    network,
                    &extra,
                );
                sandbox::command(tool, &spec, cmd)?
            }
            None => {
                let mut c = crate::shell::command(cmd)?;
                c.current_dir(&self.checkout);
                for (k, v) in &extra {
                    c.env(k, v);
                }
                // As in the sandbox, a job limit of the person's own wins
                // only when `verify.env` names it.
                let (vars, dirs) = sandbox::build_env(self.build.as_deref(), self.jobs);
                for (k, v) in vars {
                    let passed_in = sandbox::JOBS_ENV.contains(&k.as_str())
                        && self.env.iter().any(|e| e == &k)
                        && std::env::var_os(&k).is_some();
                    if !passed_in {
                        c.env(k, v);
                    }
                }
                // With no limit or no build folder, ones from the
                // environment EO Mini runs in don't count either, as in the
                // sandbox, which doesn't pass them in.
                let mut unset: Vec<&str> = Vec::new();
                if self.jobs.is_none() {
                    unset.extend(sandbox::JOBS_ENV);
                }
                if self.build.is_none() {
                    unset.extend(["EOM_BUILD_DIR", "CARGO_TARGET_DIR"]);
                }
                for k in unset {
                    if !self.env.iter().any(|e| e == k) {
                        c.env_remove(k);
                    }
                }
                for d in dirs {
                    fs::create_dir_all(&d)
                        .with_context(|| format!("can't create {}", d.display()))?;
                }
                c
            }
        })
    }

    /// Checks that the sandbox starts, with a fresh temporary folder.
    pub(crate) fn start(&self) -> Result<()> {
        let Some((_, sb)) = &self.sandbox else {
            return Ok(());
        };
        let tmp = sandbox::Dirs::new(&sb.data_dir, &self.key).tmp;
        if tmp.exists() {
            fs::remove_dir_all(&tmp).with_context(|| format!("can't empty {}", tmp.display()))?;
        }
        let out = self
            .command("true", false, false)?
            .stdin(Stdio::null())
            .output()
            .context("the verify sandbox can't start")?;
        if !out.status.success() {
            bail!(
                "the verify sandbox can't start: {}. `eom doctor` checks it; set `verify.sandbox: false` in eom/project.yaml only if this machine can't have one",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// Runs the tests or a hook, its output (both streams) to `log`.
    pub(crate) fn run(&self, cmd: &str, log: &Path, network: bool) -> Result<Ended> {
        self.run_logged(cmd, log, network, false)
    }

    /// Runs the setup command, with the network and the secrets it's given.
    /// Their values never reach `log`, and are taken out of the files setup
    /// leaves where the tests can read them; returns those files too.
    pub(crate) fn run_setup(&self, cmd: &str, log: &Path) -> Result<(Ended, Vec<PathBuf>)> {
        if self.secrets.is_empty() {
            return Ok((self.run_logged(cmd, log, true, true)?, Vec::new()));
        }
        // One at a time in a project: the items' setups share the sandbox's
        // home folder, and this one's files are looked through when it ends.
        // The file isn't empty while one is running, so when that one was
        // stopped halfway, this one looks from its start.
        let lock = log.with_file_name("setup-secrets.lock");
        if let Some(parent) = lock.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut held = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock)
            .with_context(|| format!("can't open {}", lock.display()))?;
        held.lock()
            .with_context(|| format!("can't lock {}", lock.display()))?;
        let now = SystemTime::now();
        let before = held.metadata()?;
        let since = if before.len() > 0 {
            before.modified().unwrap_or(now)
        } else {
            held.write_all(b"running\n")?;
            now
        };
        let ended = self.run_logged(cmd, log, true, true);
        let mut dirs = vec![self.checkout.clone()];
        dirs.extend(self.build.clone());
        if let Some((_, sb)) = &self.sandbox {
            let own = sandbox::Dirs::new(&sb.data_dir, &self.key);
            dirs.extend([own.home, own.tmp, own.caches]);
        }
        let taken_out = self.secrets.take_out(&dirs, since)?;
        held.set_len(0)?;
        Ok((ended?, taken_out))
    }

    fn run_logged(&self, cmd: &str, log: &Path, network: bool, setup: bool) -> Result<Ended> {
        if let Some(parent) = log.parent() {
            fs::create_dir_all(parent)?;
        }
        let file =
            fs::File::create(log).with_context(|| format!("can't create {}", log.display()))?;
        let mut c = self.command(cmd, network, setup)?;
        c.stdin(Stdio::null());
        let status = if setup && !self.secrets.is_empty() {
            redacted_status(c, file, self.secrets.clone())
        } else {
            c.stdout(Stdio::from(file.try_clone()?))
                .stderr(Stdio::from(file))
                .status()
                .map_err(anyhow::Error::from)
        }
        .with_context(|| format!("can't run `{cmd}`"))?;
        // Before anyone cuts it: half a secret wouldn't be recognised.
        let text = crate::scan::redact(&strip_ansi(&log_tail(log, LOG_READ)), &[]);
        let code = status
            .code()
            .map(|c| format!("exit status {c}"))
            .unwrap_or_else(|| "a signal".to_string());
        let kept = (!status.success())
            .then(|| keep_failed(log))
            .flatten()
            .map(|p| p.display().to_string());
        Ok((status.success(), code, text, kept))
    }

    /// Why a failure looks like the sandbox's doing, if it does.
    fn blocked(&self, output: &str, network: bool) -> Option<&'static str> {
        self.sandbox
            .as_ref()
            .and_then(|_| sandbox::blocked_by(output, network))
    }
}

/// Runs `c` to its end, both its streams going to `file` without the values
/// of `secrets`, in the order they come.
fn redacted_status(
    mut c: Command,
    file: fs::File,
    secrets: SetupSecrets,
) -> Result<std::process::ExitStatus> {
    let (from, to) = std::io::pipe()?;
    let mut child = c
        .stdout(Stdio::from(to.try_clone()?))
        .stderr(Stdio::from(to))
        .spawn()?;
    // It holds this process's own ends of the pipe open.
    drop(c);
    let copy = std::thread::spawn(move || secrets.copy_redacted(from, file));
    let status = child.wait()?;
    // A process setup left running can hold its output open; don't wait on
    // it past a moment.
    let grace = Instant::now() + Duration::from_secs(2);
    while !copy.is_finished() && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(status)
}

/// Makes the verify checkout (a linked worktree on a detached `HEAD`) or moves
/// it to `commit` and cleans it. Returns git for it and whether it's new.
pub(crate) fn prepare_checkout(
    common: &Path,
    toplevel: &Path,
    checkout: &Path,
    commit: &str,
    keep: &[String],
    setup_state: &Path,
    copy: &[String],
) -> Result<(Safe, bool)> {
    let repo = Safe::worktree(common, toplevel);
    let mut admin = find_admin_dir(common, checkout);
    if admin.is_none() && checkout.exists() {
        // Left over from a checkout git no longer knows; it's EO Mini's own folder.
        fs::remove_dir_all(checkout)
            .with_context(|| format!("can't remove the stale {}", checkout.display()))?;
    }
    if admin.is_some() && !checkout.exists() {
        let _ = repo.try_run(&["worktree", "prune"]);
        admin = None;
    }
    let new = admin.is_none();
    if new {
        let _ = fs::remove_file(setup_state);
        if let Some(parent) = checkout.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("can't create {}", parent.display()))?;
        }
        let path_s = checkout.to_string_lossy().to_string();
        // The folder isn't there now, but git may still list a checkout at
        // this path whose folder was deleted, and `find_admin_dir` can miss
        // that one: with the folder gone it can't resolve the path, and git
        // wrote it another way (`/private/var` for `/var` on macOS, `C:/` on
        // Windows). `--force` lets git reuse the path, as its own message
        // for "a missing but already registered worktree" says; with
        // `--detach` it overrides nothing else.
        repo.run(&["worktree", "add", "--force", "--detach", &path_s, commit])
            .context("can't create the verify checkout")?;
        admin = find_admin_dir(common, checkout);
    }
    let admin = admin.ok_or_else(|| {
        anyhow!(
            "git made the verify checkout at {} but doesn't list it",
            checkout.display()
        )
    })?;
    let vc = Safe::worktree(&admin, checkout);
    if !new {
        vc.run(&["checkout", "--quiet", "--force", "--detach", commit])
            .context("can't move the verify checkout to the commit")?;
        let mut clean: Vec<String> = vec!["clean".into(), "-ffdxq".into()];
        for k in keep {
            clean.push("-e".into());
            clean.push(k.clone());
        }
        let refs: Vec<&str> = clean.iter().map(String::as_str).collect();
        vc.run(&refs).context("can't clean the verify checkout")?;
    }
    super::worktree::copy_into(toplevel, copy, checkout, true)?;
    Ok((vc, new))
}

/// Removes the build folder's contents, keeping the folder.
pub(crate) fn empty_build_dir(build: &Path) -> Result<()> {
    if build.exists() {
        fs::remove_dir_all(build)
            .with_context(|| format!("can't empty the build folder {}", build.display()))?;
    }
    fs::create_dir_all(build).with_context(|| format!("can't create {}", build.display()))
}

/// Moves the verify checkout to `commit`, sets it up when needed and runs the
/// test command there.
fn run_tests(input: &Input, v: &VerifyInput, commit: &str, previous: &str) -> Result<Tests> {
    let checkout = input
        .verify_checkout
        .clone()
        .ok_or_else(|| anyhow!("the job has no verify checkout"))?;
    let common = &input.repo.common_dir;
    let (vc, new) = prepare_checkout(
        common,
        &input.repo.toplevel,
        &checkout,
        commit,
        &v.keep,
        &v.setup_state,
        &input.copy,
    )?;
    // A new checkout starts with an empty build folder: nothing built for
    // an earlier checkout at this path can count for this one. After that,
    // `checkout --force` gives every file the commit changes a new time, so
    // the build tools see what changed.
    if new && let Some(build) = &v.sandbox.build_dir {
        empty_build_dir(build)?;
    }
    let secrets = SetupSecrets::new(&input.setup_secrets, &input.secrets);
    let runner = match Runner::new(&checkout, common, &input.item.key, &v.sandbox, secrets)
        .and_then(|r| r.start().map(|_| r))
    {
        Ok(r) => r,
        Err(e) => {
            return Ok(Tests::Blocked {
                message: format!("{e:#}"),
                output: String::new(),
                log: None,
            });
        }
    };

    // Setup, tracked per checkout: when it's new, or a setup input differs
    // from the one at this checkout's last successful setup. Only then does
    // it run, and with the network, since installing needs it.
    let mut setup_note = Value::Null;
    if let Some(cmd) = v.setup.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        let inputs: Vec<String> = if v.setup_inputs.is_empty() {
            LOCKFILES.iter().map(|s| s.to_string()).collect()
        } else {
            v.setup_inputs.clone()
        };
        let print = fingerprint(&vc, cmd, commit, &inputs);
        let last = fs::read_to_string(&v.setup_state).ok();
        let needed = new || last.as_deref().map(str::trim) != Some(print.as_str());
        if needed {
            if let Some(why) = runner.secrets.missing() {
                return Ok(Tests::SetupFailed {
                    item_changed_inputs: false,
                    message: why,
                    output: String::new(),
                    log: None,
                });
            }
            let log = setup_log(&v.setup_state);
            let ((ok, code, output, kept), taken_out) = runner.run_setup(cmd, &log)?;
            if !ok {
                let _ = fs::remove_file(&v.setup_state);
                if let Some(why) = runner.blocked(&output, true) {
                    return Ok(Tests::Blocked {
                        message: format!(
                            "the setup command `{cmd}` failed with {code} in the verify checkout: {why}. Output:"
                        ),
                        output: tail(&output, OUTPUT_TAIL),
                        log: kept,
                    });
                }
                let changed = inputs.iter().any(|i| {
                    let at = |c: &str| {
                        vc.try_run(&["rev-parse", "--verify", "--quiet", &format!("{c}:{i}")])
                    };
                    let base = input.base_commit.as_deref().unwrap_or(previous);
                    at(base) != at(commit)
                });
                let message = if changed {
                    format!(
                        "the setup command `{cmd}` failed with {code} in the verify checkout, after the item changed a setup input ({}). Fix the dependency change and submit again. Output:",
                        inputs.join(", ")
                    )
                } else {
                    format!(
                        "the setup command `{cmd}` failed with {code} in the verify checkout, and the item didn't change any setup input, so it's for the person to fix (eom/project.yaml's verify.setup or setup_cmd, or what it needs). Output:"
                    )
                };
                return Ok(Tests::SetupFailed {
                    item_changed_inputs: changed,
                    message,
                    output: tail(&output, OUTPUT_TAIL),
                    log: kept,
                });
            }
            fs::write(&v.setup_state, &print).context("can't record the setup")?;
            setup_note =
                json!({ "command": cmd, "ran": true, "new_checkout": new, "network": true });
            super::note_secrets(&mut setup_note, &runner.secrets, &taken_out);
        } else {
            setup_note = json!({ "command": cmd, "ran": false });
        }
    }

    let Some(test) = v
        .test_cmd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        let note = match &v.test_profiles {
            Some(p) => format!(
                "the item's test profile{} ({}) run{} no tests, so none ran; CI runs the whole suite on the pull request",
                if p.len() == 1 { "" } else { "s" },
                quoted(p),
                if p.len() == 1 { "s" } else { "" }
            ),
            None => "eom/project.yaml has no test_cmd, so no tests ran".into(),
        };
        return Ok(Tests::Ran(
            Check {
                name: "tests".into(),
                ok: true,
                note,
                output: None,
                log: None,
            },
            setup_note,
        ));
    };
    // Only the item's test profiles run: say which, so a pass isn't read as
    // the whole suite passing.
    let scope = match &v.test_profiles {
        Some(p) => format!(
            " (only the item's test profile{} {}; CI runs the whole suite)",
            if p.len() == 1 { "" } else { "s" },
            quoted(p)
        ),
        None => String::new(),
    };
    let log = command_log(&v.setup_state, &input.item.key, "tests");
    let network = v.sandbox.network;
    let (ok, code, output, kept) = runner.run(test, &log, network)?;
    if !ok && let Some(why) = runner.blocked(&output, network) {
        return Ok(Tests::Blocked {
            message: format!(
                "`{test}` failed with {code} on commit {}, and it looks like the sandbox's doing, not the change's: {why}. Output:",
                short(commit)
            ),
            output: tail(&output, OUTPUT_TAIL),
            log: kept,
        });
    }
    Ok(Tests::Ran(
        Check {
            name: "tests".into(),
            ok,
            note: if ok {
                format!("`{test}` passed{scope}")
            } else {
                format!(
                    "`{test}` failed with {code} on commit {}{scope}",
                    short(commit)
                )
            },
            output: (!ok).then(|| tail(&output, OUTPUT_TAIL)),
            log: kept,
        },
        setup_note,
    ))
}

/// Runs the git hooks the project asked for, inside the sandbox, in the
/// verify checkout with the item's whole change staged (plan §4).
fn run_hooks(input: &Input, v: &VerifyInput, commit: &str) -> Result<Vec<Check>> {
    let Some(checkout) = input.verify_checkout.clone() else {
        return Ok(Vec::new());
    };
    let common = &input.repo.common_dir;
    let Some(admin) = find_admin_dir(common, &checkout) else {
        return Ok(Vec::new());
    };
    let vc = Safe::worktree(&admin, &checkout);
    let base = input
        .base_commit
        .clone()
        .unwrap_or_else(|| commit.to_string());
    let secrets = SetupSecrets::new(&input.setup_secrets, &input.secrets);
    let runner = Runner::new(&checkout, common, &input.item.key, &v.sandbox, secrets)?;
    let hooks_dir = match crate::git::repo_config(common, "core.hooksPath") {
        Some(p) if Path::new(&p).is_relative() => checkout.join(p),
        Some(p) => PathBuf::from(p),
        None => common.join("hooks"),
    };
    let mut checks = Vec::new();
    for hook in &v.hooks {
        let name = format!("hook {hook}");
        let file = hooks_dir.join(hook);
        if !file.is_file() {
            checks.push(Check {
                name,
                ok: true,
                note: format!("{} doesn't exist, so it didn't run", file.display()),
                output: None,
                log: None,
            });
            continue;
        }
        let args = match hook.as_str() {
            "pre-commit" => String::new(),
            "commit-msg" => {
                let msg = sandbox::Dirs::new(&v.sandbox.data_dir, &input.item.key)
                    .tmp
                    .join("COMMIT_EDITMSG");
                if let Some(d) = msg.parent() {
                    fs::create_dir_all(d)?;
                }
                fs::write(&msg, &v.message)?;
                format!(" {}", shell_quote(&msg.to_string_lossy()))
            }
            other => {
                checks.push(Check {
                    name,
                    ok: true,
                    note: format!("EO Mini runs only pre-commit and commit-msg hooks, not {other}"),
                    output: None,
                    log: None,
                });
                continue;
            }
        };
        // Stage the item's change against its base, as a commit would see it.
        vc.run(&["reset", "--quiet", "--soft", &base])?;
        let log = command_log(&v.setup_state, &input.item.key, hook);
        let script = format!("{}{args}", shell_quote(&file.to_string_lossy()));
        let ran = runner.run(&script, &log, false);
        vc.run(&["reset", "--quiet", "--soft", commit])?;
        let (ok, code, output, kept) = ran?;
        checks.push(Check {
            name,
            ok,
            note: if ok {
                format!("the {hook} hook passed")
            } else {
                format!("the {hook} hook failed with {code}")
            },
            output: (!ok).then(|| tail(&output, OUTPUT_TAIL)),
            log: kept,
        });
    }
    Ok(checks)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What setup depends on: the command and each input's blob at the commit.
fn fingerprint(vc: &Safe, cmd: &str, commit: &str, inputs: &[String]) -> String {
    let mut s = format!("setup {cmd}\n");
    for i in inputs {
        let blob = vc
            .try_run(&["rev-parse", "--verify", "--quiet", &format!("{commit}:{i}")])
            .unwrap_or_else(|| "-".into());
        s.push_str(&format!("{i} {blob}\n"));
    }
    s.trim().to_string()
}

/// What `eom init`'s dry run found (plan §4): the setup and the tests, run
/// once under the sandbox on the base branch.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DryRun {
    pub setup: Option<(bool, String)>,
    pub tests: Option<(bool, String)>,
    /// Why it couldn't run at all.
    pub error: Option<String>,
}

/// Runs the setup and the tests once in a temporary verify checkout of
/// `commit`, the way a verify job would.
pub fn dry_run(
    toplevel: &Path,
    common: &Path,
    data_dir: &Path,
    config: &crate::project::ProjectConfig,
    commit: &str,
    secrets: SetupSecrets,
) -> DryRun {
    let checkout = data_dir.join("verify").join("_init");
    let state = data_dir.join("verify").join("_init.setup");
    let result = (|| -> Result<DryRun> {
        let (_vc, _) = prepare_checkout(
            common,
            toplevel,
            &checkout,
            commit,
            &config.verify.keep,
            &state,
            &config.verify.copy,
        )?;
        let sb = SandboxInput {
            enabled: config.verify.sandbox,
            network: config.verify.network,
            data_dir: data_dir.to_path_buf(),
            caches: config.verify.caches.clone(),
            env: config.verify.env.clone(),
            read: config
                .verify
                .read
                .iter()
                .map(|r| crate::paths::expand_home(r))
                .collect(),
            // The dry run's checkout isn't kept, so it builds inside it.
            build_dir: None,
            jobs: config.verify.jobs,
        };
        let runner = Runner::new(&checkout, common, "init", &sb, secrets)?;
        runner.start()?;
        let mut out = DryRun {
            setup: None,
            tests: None,
            error: None,
        };
        let setup = config
            .verify
            .setup
            .clone()
            .or(config.setup_cmd.clone())
            .filter(|c| !c.trim().is_empty());
        if let Some(cmd) = setup {
            if let Some(why) = runner.secrets.missing() {
                out.setup = Some((false, why));
                return Ok(out);
            }
            let ((ok, code, output, _), _) =
                runner.run_setup(&cmd, &state.with_extension("log"))?;
            let mut note = format!(
                "`{cmd}` {}",
                if ok {
                    "passed".into()
                } else {
                    format!("failed with {code}")
                }
            );
            if !ok {
                if let Some(why) = runner.blocked(&output, true) {
                    note.push_str(&format!(": {why}"));
                }
                note.push_str(&format!("\n{}", tail(&output, 1500)));
            }
            out.setup = Some((ok, note));
            if !ok {
                return Ok(out);
            }
        }
        if let Some(test) = config.test_cmd.clone().filter(|c| !c.trim().is_empty()) {
            let network = config.verify.network;
            let log = state.with_file_name("_init.tests.log");
            let (ok, code, output, _) = runner.run(&test, &log, network)?;
            let mut note = format!(
                "`{test}` {}",
                if ok {
                    "passed".into()
                } else {
                    format!("failed with {code}")
                }
            );
            if !ok {
                if let Some(why) = runner.blocked(&output, network) {
                    note.push_str(&format!(": {why}"));
                }
                note.push_str(&format!("\n{}", tail(&output, 1500)));
            }
            out.tests = Some((ok, note));
        }
        Ok(out)
    })();
    // The dry run's checkout isn't kept.
    let repo = Safe::worktree(common, toplevel);
    let path = checkout.to_string_lossy().to_string();
    let _ = repo.try_run(&["worktree", "remove", "--force", &path]);
    let _ = fs::remove_dir_all(&checkout);
    let _ = repo.try_run(&["worktree", "prune"]);
    let _ = fs::remove_file(&state);
    clean_logs(&checkout);
    match result {
        Ok(r) => r,
        Err(e) => DryRun {
            setup: None,
            tests: None,
            error: Some(format!("{e:#}")),
        },
    }
}

/// Profile names as the check's note gives them: `a`, `b`.
fn quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A checkout whose folder was deleted is made again, even when git
    /// wrote its path another way than EO Mini names it (macOS writes
    /// `/private/var` for `/var`); a link in the path does the same here.
    #[cfg(unix)]
    #[test]
    fn a_deleted_checkout_is_made_again_under_a_linked_path() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let repo = real.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.email=a@b", "-c", "user.name=a"])
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        let commit = git(&["rev-parse", "HEAD"]);
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let checkout = link.join("verify").join("APP-1");
        let state = link.join("verify").join("APP-1.setup");
        let common = repo.join(".git");
        let (_, new) =
            prepare_checkout(&common, &repo, &checkout, &commit, &[], &state, &[]).unwrap();
        assert!(new);
        fs::remove_dir_all(&checkout).unwrap();
        let (_, new) =
            prepare_checkout(&common, &repo, &checkout, &commit, &[], &state, &[]).unwrap();
        assert!(new);
        assert!(checkout.join(".git").is_file());
    }

    #[test]
    fn failed_logs_are_kept_newest_first_up_to_the_limit() {
        // Its own folder, removed even when an assertion fails.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let log = dir.join("APP-1.tests.log");
        let other = dir.join("APP-10.tests.log");
        fs::write(&other, "other item").unwrap();
        keep_failed(&other).unwrap();
        let mut kept = Vec::new();
        for i in 0..KEEP_FAILED + 3 {
            fs::write(&log, format!("\u{1b}[31mrun {i}\u{1b}[0m failed")).unwrap();
            kept.push(keep_failed(&log).unwrap());
        }
        // The copy is the log without its color codes.
        let last = fs::read_to_string(kept.last().unwrap()).unwrap();
        assert_eq!(last, format!("run {} failed", KEEP_FAILED + 2));
        let names: Vec<String> = fs::read_dir(dir.join("logs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names.iter().filter(|n| n.starts_with("APP-1.")).count(),
            KEEP_FAILED
        );
        assert_eq!(names.iter().filter(|n| n.starts_with("APP-10.")).count(), 1);
        assert!(!kept[0].exists() && !kept[2].exists() && kept[3].exists());

        // A huge log keeps its end.
        let mut body = "x".repeat(KEEP_BYTES as usize + 10);
        body.push_str("why it failed");
        fs::write(&log, &body).unwrap();
        let big = fs::read_to_string(keep_failed(&log).unwrap()).unwrap();
        assert!(
            big.starts_with("[… the first 23 bytes aren't kept]"),
            "{}",
            &big[..60]
        );
        assert!(big.ends_with("why it failed"));
    }

    /// Built at run time, so this file doesn't look like it holds one.
    fn fake_token() -> String {
        format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3rS5tU7vW9xY1zA2b4C")
    }

    #[test]
    fn a_kept_log_shows_no_token_wherever_it_stands() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("APP-1.tests.log");
        let token = fake_token();
        let (half, rest) = token.split_at(12);
        fs::write(
            &log,
            format!("{token}\r\n\u{1b}[32m{token}\u{1b}[0m\n{half}\u{1b}[1m{rest}\n{{\"a\":\"b\\n{token}\"}}\nthe end"),
        )
        .unwrap();
        let kept = fs::read_to_string(keep_failed(&log).unwrap()).unwrap();
        assert_eq!(
            kept,
            "[redacted]\n[redacted]\n[redacted]\n{\"a\":\"b\\n[redacted]\"}\nthe end"
        );

        // Where the cut falls in the middle of one, its end doesn't show.
        let after = "\nwhy it failed";
        let fill = KEEP_BYTES as usize - after.len() - rest.len();
        fs::write(
            &log,
            format!("one\n{token} {}{after}", "x".repeat(fill - 1)),
        )
        .unwrap();
        let kept = fs::read_to_string(keep_failed(&log).unwrap()).unwrap();
        assert!(
            kept.starts_with("[… the first 16 bytes aren't kept]\n[redacted] xxx"),
            "{}",
            &kept[..80]
        );
        assert!(kept.ends_with(after));
    }

    #[test]
    fn cleaned_logs_are_the_items_own() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let raw = format!("with {} here\n", fake_token());
        let (ours, others) = (
            ["APP-1.log", "APP-1.tests.log", "APP-1.pre-commit.log"],
            ["APP-10.tests.log", "APP-1.setup"],
        );
        for name in ours.iter().chain(&others) {
            fs::write(dir.join(name), &raw).unwrap();
        }
        fs::create_dir(dir.join("APP-1.build")).unwrap();
        clean_logs(&dir.join("APP-1"));
        for name in ours {
            let text = fs::read_to_string(dir.join(name)).unwrap();
            assert_eq!(text, "with [redacted] here\n", "{name}");
        }
        for name in others {
            assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), raw, "{name}");
        }
        assert_eq!(fs::read_dir(dir).unwrap().count(), 6);
    }

    /// Copies kept within one millisecond, or after the clock stepped back,
    /// still sort after the ones already kept, so the newest copy is never
    /// the one removed.
    #[test]
    fn a_new_copy_sorts_after_every_kept_one() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let log = dir.join("APP-2.tests.log");
        let logs = dir.join("logs");
        fs::create_dir_all(&logs).unwrap();
        // A full set of copies numbered after now, as a clock that stepped
        // back, or many copies in one millisecond, would leave them.
        let ahead = crate::ids::now_ms() + 60_000;
        for i in 0..KEEP_FAILED as i64 {
            fs::write(logs.join(format!("APP-2.tests.{}.log", ahead + i)), "old").unwrap();
        }
        fs::write(&log, "the newest failure").unwrap();
        let kept = keep_failed(&log).unwrap();
        assert!(kept.exists(), "the new copy was removed");
        assert_eq!(fs::read_to_string(&kept).unwrap(), "the newest failure");
        assert_eq!(
            kept.file_name().unwrap().to_string_lossy(),
            format!("APP-2.tests.{}.log", ahead + KEEP_FAILED as i64)
        );
        // The oldest copy made room.
        assert!(!logs.join(format!("APP-2.tests.{ahead}.log")).exists());
        assert_eq!(fs::read_dir(&logs).unwrap().count(), KEEP_FAILED);

        // Many copies in a row, faster than the clock moves: each is the
        // newest, and only the newest are left.
        let mut all = Vec::new();
        for i in 0..2 * KEEP_FAILED {
            fs::write(&log, format!("run {i}")).unwrap();
            let k = keep_failed(&log).unwrap();
            assert!(k.exists(), "run {i}'s copy was removed");
            all.push(k);
        }
        for (i, k) in all.iter().enumerate() {
            assert_eq!(k.exists(), i >= KEEP_FAILED, "run {i}");
        }
    }

    #[test]
    fn without_a_sandbox_the_build_folder_and_job_limit_are_set_the_same_way() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("APP-1.build");
        let env_of = |sb: &SandboxInput| {
            let runner =
                Runner::new(tmp.path(), tmp.path(), "APP-1", sb, Default::default()).unwrap();
            let c = runner.command("true", false, false).unwrap();
            c.get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect::<Vec<_>>()
        };
        let get = |env: &[(String, Option<String>)], k: &str| {
            env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        };
        let env = env_of(&SandboxInput {
            build_dir: Some(build.clone()),
            jobs: Some(3),
            ..SandboxInput::default()
        });
        assert!(build.join("cargo").is_dir());
        assert_eq!(
            get(&env, "CARGO_TARGET_DIR"),
            Some(Some(build.join("cargo").to_string_lossy().into_owned()))
        );
        for var in sandbox::JOBS_ENV {
            assert_eq!(get(&env, var), Some(Some("3".into())), "{var}");
        }
        // No limit and no build folder: what the environment EO Mini runs in
        // has for them doesn't reach the commands, unless `verify.env` says.
        let env = env_of(&SandboxInput {
            jobs: Some(0),
            env: vec!["CMAKE_BUILD_PARALLEL_LEVEL".into()],
            ..SandboxInput::default()
        });
        for var in [
            "EOM_JOBS",
            "CARGO_BUILD_JOBS",
            "EOM_BUILD_DIR",
            "CARGO_TARGET_DIR",
        ] {
            assert_eq!(get(&env, var), Some(None), "{var}");
        }
        assert_eq!(get(&env, "CMAKE_BUILD_PARALLEL_LEVEL"), None);
    }

    /// Not even where `verify.env` or the environment EO Mini runs in would
    /// hand the tests a variable of that name.
    #[test]
    fn only_setup_gets_the_setup_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let names = vec!["ACME_TOKEN".to_string()];
        let kept =
            std::collections::BTreeMap::from([(names[0].clone(), "a-made-up-value".to_string())]);
        let sb = SandboxInput {
            env: names.clone(),
            ..SandboxInput::default()
        };
        let secrets = SetupSecrets::new(&names, &kept);
        let runner = Runner::new(tmp.path(), tmp.path(), "APP-1", &sb, secrets).unwrap();
        let token = |setup: bool| {
            let c = runner.command("true", true, setup).unwrap();
            c.get_envs()
                .find(|(k, _)| *k == "ACME_TOKEN")
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(token(true), Some(Some("a-made-up-value".into())));
        assert_eq!(token(false), Some(None), "taken out, not left alone");
    }

    #[test]
    fn a_long_log_is_read_back_from_its_end_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let log = dir.join("test.log");
        let mut body = "x".repeat(3 * LOG_READ as usize);
        body.push_str("the reason it failed");
        fs::write(&log, &body).unwrap();
        let t = log_tail(&log, LOG_READ);
        assert_eq!(t.len() as u64, LOG_READ);
        assert!(t.ends_with("the reason it failed"));
        assert_eq!(log_tail(&dir.join("missing.log"), LOG_READ), "");
    }

    #[test]
    fn agent_config_paths() {
        assert!(is_agent_config(".claude/settings.json"));
        assert!(is_agent_config("CLAUDE.md"));
        assert!(is_agent_config("docs/AGENTS.md"));
        assert!(is_agent_config(".mcp.json"));
        assert!(is_agent_config("sub/.codex/config.toml"));
        assert!(!is_agent_config("src/claude.rs"));
        assert!(!is_agent_config("README.md"));
    }
}
