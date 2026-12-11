//! `eom:verify@1`: the commit and verify job (plan §7).
//!
//! On `submit` for a step with `verify:`, it commits the item's worktree with
//! the worker's message, then runs the step's checks on that commit. The
//! `tests` check runs in the item's verify checkout: a linked worktree on a
//! detached `HEAD` in EO Mini's data folder, moved to the commit with
//! `checkout --force` and `clean -fdx` (keeping `verify.keep`), set up again
//! only when it's new or a setup input changed. Phase 1 runs it in the
//! person's own environment, without a sandbox.
//!
//! A check that fails answers `verify_failed`, for the worker; a problem in
//! the job itself (a broken worktree, a setup the item didn't cause to fail)
//! answers `failed`, for the person. It's safe to run again: a retry finds the
//! commit already made and checks it.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{Input, Output, VerifyInput, check_pointer, find_admin_dir, tail};
use crate::git::Safe;

/// New files above this size get a warning (phase 1 only warns).
pub const SIZE_LIMIT: u64 = 1024 * 1024;

/// How much of a failing command's output goes into the entry.
const OUTPUT_TAIL: usize = 4000;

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
struct Check {
    name: String,
    ok: bool,
    note: String,
    output: Option<String>,
}

impl Check {
    fn to_json(&self) -> Value {
        let mut v = json!({ "check": self.name, "ok": self.ok, "note": self.note });
        if let Some(o) = &self.output {
            v["output"] = json!(o);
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
    // never the files `verify.copy` lists.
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
    let mut committed = false;
    if staged || merging {
        let message = v.message.trim();
        if message.is_empty() {
            bail!("the commit message is empty");
        }
        wt.run(&[
            "-c",
            "commit.gpgSign=false",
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
                    }
                } else {
                    Check {
                        name: name.clone(),
                        ok: true,
                        note: format!("{} file(s) changed", changed.len()),
                        output: None,
                    }
                });
            }
            "staged-files" => {
                new_files = added.clone();
                for f in &added {
                    let size: u64 = wt
                        .try_run(&["cat-file", "-s", &format!("{commit}:{f}")])
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let lockfile = Path::new(f)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| LOCKFILES.contains(&n));
                    if size > SIZE_LIMIT && !lockfile {
                        large.push(json!({ "path": f, "bytes": size }));
                    }
                }
                let note = if large.is_empty() {
                    format!("{} new file(s)", added.len())
                } else {
                    format!(
                        "{} new file(s); {} over {} KiB, which phase 1 only warns about",
                        added.len(),
                        large.len(),
                        SIZE_LIMIT / 1024
                    )
                };
                checks.push(Check {
                    name: name.clone(),
                    ok: true,
                    note,
                    output: None,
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
                });
            }
            "tests" => {}
            other => checks.push(Check {
                name: other.to_string(),
                ok: false,
                note: format!("`{other}` isn't a check this eom runs"),
                output: None,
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

    // The tests run last, and only when the quick checks passed.
    let quick_failed = checks.iter().any(|c| !c.ok);
    if v.checks.iter().any(|c| c == "tests") {
        if quick_failed {
            checks.push(Check {
                name: "tests".into(),
                ok: true,
                note: "not run, because another check failed".into(),
                output: None,
            });
        } else {
            match run_tests(input, v, &commit, &previous)? {
                Tests::Ran(check, setup) => {
                    setup_note = setup;
                    checks.push(check);
                }
                Tests::SetupFailed {
                    item_changed_inputs,
                    message,
                    output,
                } => {
                    result_entry["checks"] = json!(
                        checks
                            .iter()
                            .map(Check::to_json)
                            .chain([json!({ "check": "tests", "ok": false, "note": message.clone(), "output": output.clone() })])
                            .collect::<Vec<_>>()
                    );
                    result_entry["failed"] = json!(["tests"]);
                    if item_changed_inputs {
                        return Ok(Output {
                            result: "verify_failed".into(),
                            comment: Some(format!("{message}\n{output}")),
                            entry: result_entry,
                        });
                    }
                    return Ok(Output::failed(format!("{message}\n{output}"), result_entry));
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
            Some(o) => format!("{}: {}\n{}", c.name, c.note, o),
            None => format!("{}: {}", c.name, c.note),
        })
        .collect();
    Ok(Output {
        result: "verify_failed".into(),
        comment: Some(detail.join("\n\n")),
        entry: result_entry,
    })
}

/// A `verify_failed` answer from a check that fails before anything is
/// committed or compared.
fn failed_check(name: &str, note: String, output: Option<String>) -> Output {
    let check = Check {
        name: name.to_string(),
        ok: false,
        note: note.clone(),
        output,
    };
    Output {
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
fn item_paths(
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

enum Tests {
    Ran(Check, Value),
    SetupFailed {
        item_changed_inputs: bool,
        message: String,
        output: String,
    },
}

/// Moves the verify checkout to `commit`, sets it up when needed and runs the
/// test command there.
fn run_tests(input: &Input, v: &VerifyInput, commit: &str, previous: &str) -> Result<Tests> {
    let checkout = input
        .verify_checkout
        .clone()
        .ok_or_else(|| anyhow!("the job has no verify checkout"))?;
    let common = &input.repo.common_dir;
    let repo = Safe::worktree(common, &input.repo.toplevel);
    let mut admin = find_admin_dir(common, &checkout);
    if admin.is_none() && checkout.exists() {
        // Left over from a checkout git no longer knows; it's EO Mini's own folder.
        fs::remove_dir_all(&checkout)
            .with_context(|| format!("can't remove the stale {}", checkout.display()))?;
    }
    if admin.is_some() && !checkout.exists() {
        let _ = repo.try_run(&["worktree", "prune"]);
        admin = None;
    }
    let new = admin.is_none();
    if new {
        let _ = fs::remove_file(&v.setup_state);
        if let Some(parent) = checkout.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("can't create {}", parent.display()))?;
        }
        let path_s = checkout.to_string_lossy().to_string();
        repo.run(&["worktree", "add", "--detach", &path_s, commit])
            .context("can't create the verify checkout")?;
        admin = find_admin_dir(common, &checkout);
    }
    let admin = admin.ok_or_else(|| {
        anyhow!(
            "git made the verify checkout at {} but doesn't list it",
            checkout.display()
        )
    })?;
    let vc = Safe::worktree(&admin, &checkout);
    if !new {
        vc.run(&["checkout", "--quiet", "--force", "--detach", commit])
            .context("can't move the verify checkout to the commit")?;
        let mut clean: Vec<String> = vec!["clean".into(), "-ffdxq".into()];
        for k in &v.keep {
            clean.push("-e".into());
            clean.push(k.clone());
        }
        let refs: Vec<&str> = clean.iter().map(String::as_str).collect();
        vc.run(&refs).context("can't clean the verify checkout")?;
    }
    super::worktree::copy_into(&input.repo.toplevel, &input.copy, &checkout, true)?;

    // Setup, tracked per checkout: when it's new, or a setup input differs
    // from the one at this checkout's last successful setup.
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
            let log = v.setup_state.with_extension("log");
            let (ok, code, output) = run_logged(cmd, &checkout, input, &log)?;
            if !ok {
                let _ = fs::remove_file(&v.setup_state);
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
                });
            }
            fs::write(&v.setup_state, &print).context("can't record the setup")?;
            setup_note = json!({ "command": cmd, "ran": true, "new_checkout": new });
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
        return Ok(Tests::Ran(
            Check {
                name: "tests".into(),
                ok: true,
                note: "eom/project.yaml has no test_cmd, so no tests ran".into(),
                output: None,
            },
            setup_note,
        ));
    };
    let log = v
        .setup_state
        .with_file_name(format!("{}.tests.log", input.item.key));
    let (ok, code, output) = run_logged(test, &checkout, input, &log)?;
    Ok(Tests::Ran(
        Check {
            name: "tests".into(),
            ok,
            note: if ok {
                format!("`{test}` passed")
            } else {
                format!("`{test}` failed with {code} on commit {}", short(commit))
            },
            output: (!ok).then(|| tail(&output, OUTPUT_TAIL)),
        },
        setup_note,
    ))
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

/// Runs a command with `sh -c` in `dir`, its output (both streams) to `log`.
/// Returns whether it passed, how it exited, and the output.
fn run_logged(
    cmd: &str,
    dir: &Path,
    input: &Input,
    log: &PathBuf,
) -> Result<(bool, String, String)> {
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(log).with_context(|| format!("can't create {}", log.display()))?;
    let status = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .env("EOM_ITEM", &input.item.key)
        .env("EOM_WORKTREE", dir)
        .env("EOM_VERIFY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone()?))
        .stderr(Stdio::from(file))
        .status()
        .with_context(|| format!("can't run `{cmd}`"))?;
    let mut text = String::new();
    if let Ok(mut f) = fs::File::open(log) {
        let mut bytes = Vec::new();
        let _ = f.read_to_end(&mut bytes);
        text = String::from_utf8_lossy(&bytes).to_string();
    }
    let code = status
        .code()
        .map(|c| format!("exit status {c}"))
        .unwrap_or_else(|| "a signal".to_string());
    Ok((status.success(), code, text))
}

#[cfg(test)]
mod tests {
    use super::*;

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
