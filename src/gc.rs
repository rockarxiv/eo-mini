//! `eom gc`: prunes archives past 30 days, git's records of worktrees that are
//! gone, and the files of jobs that ended long ago.

use std::fs;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::git::Safe;
use crate::jobs;

/// Archives older than this are pruned.
pub const ARCHIVE_DAYS: i64 = 30;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub dry_run: bool,
    /// Archive refs pruned (or that would be).
    pub pruned: Vec<String>,
    /// Archive refs kept, because they're newer.
    pub kept: usize,
    pub job_files_removed: usize,
}

/// Prunes archives older than [`ARCHIVE_DAYS`] as of `now` (seconds).
pub fn run(
    common_dir: &Path,
    toplevel: &Path,
    data_dir: Option<&Path>,
    now_secs: i64,
    dry_run: bool,
) -> Result<Report> {
    let repo = Safe::worktree(common_dir, toplevel);
    let cutoff = now_secs - ARCHIVE_DAYS * 24 * 3600;
    let mut report = Report {
        dry_run,
        ..Report::default()
    };
    for (name, at) in crate::engine::archives(common_dir, toplevel) {
        if at < cutoff {
            if !dry_run {
                repo.run(&["update-ref", "-d", &name])?;
            }
            report.pruned.push(name);
        } else {
            report.kept += 1;
        }
    }
    if !dry_run {
        let _ = repo.try_run(&["worktree", "prune"]);
    }
    if let Some(data_dir) = data_dir
        && let Ok(rd) = fs::read_dir(jobs::dir(data_dir))
    {
        let cutoff = std::time::SystemTime::now()
            - std::time::Duration::from_secs((ARCHIVE_DAYS * 24 * 3600) as u64);
        for e in rd.filter_map(|e| e.ok()) {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t < cutoff);
            if old {
                if !dry_run {
                    let _ = fs::remove_file(e.path());
                }
                report.job_files_removed += 1;
            }
        }
    }
    Ok(report)
}
