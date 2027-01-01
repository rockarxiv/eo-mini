//! `eom logs <item> --follow`: an item's test output while its tests run.
//!
//! The verify job already writes each command's output straight to a file
//! (`shipped::verify`), so following is only reading: it never touches the
//! job, its files or the store, and stopping it stops nothing else.
//!
//! What it shows goes through the redactor's rules first, a whole line at a
//! time: a line that is still being written is held back, so a secret that
//! arrives in two reads is never shown in two halves. The files it reads hold
//! the raw output, except that the saved secrets setup gets (`setup_secrets`)
//! are never written to them. They're cleaned once the item has ended
//! (`verify::clean_logs`), and not before, since following counts on each byte
//! staying in its place; the kept copies of failed runs never hold it raw.

use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::jobs::{self, JobResult};
use crate::shipped::{VerifyInput, strip_ansi, verify};
use crate::store::Store;

/// How often it looks for more.
const POLL: Duration = Duration::from_millis(250);
/// How long a job's process may be gone before its run counts as stopped: a
/// result written as it ended needs a moment to appear.
const GONE_FOR: Duration = Duration::from_millis(500);
/// How much of a file is read at a time.
const READ: u64 = 64 << 10;
/// A line longer than this isn't shown, rather than held in memory whole.
const LINE_MAX: usize = 1 << 20;
/// How much already shown text a secret's rule may look back at.
const CONTEXT_MAX: usize = 4 << 10;

/// A verify job that runs the item's tests.
struct Run {
    job: String,
    started_at: i64,
    stages: Vec<Stage>,
}

/// One command of a run, in the order the job runs them: the setup, the
/// tests, the hooks. Not every run has each of them.
struct Stage {
    title: String,
    log: PathBuf,
    /// The file's size when this was first looked at: an earlier run's file
    /// stays until this run's command starts its own.
    first_len: Option<u64>,
    begun: bool,
    offset: u64,
    clean: Cleaner,
}

impl Stage {
    fn new(title: String, log: PathBuf) -> Stage {
        Stage {
            title,
            first_len: opened(&log).map(|m| m.len()),
            log,
            begun: false,
            offset: 0,
            clean: Cleaner::default(),
        }
    }

    /// Whether the file holds this run's output. Each command starts its
    /// file anew, so it was written since the run started, or its size isn't
    /// the one an earlier run left. Windows needs the second: there the time
    /// may not change until the command closes the file.
    fn live(&self, started_at: i64) -> bool {
        opened(&self.log).is_some_and(|m| {
            Some(m.len()) != self.first_len || crate::runlog::modified_ms(&m) >= started_at
        })
    }

    /// Shows what the file holds beyond what was shown already.
    fn show_new(&mut self, out: &mut impl Write) -> Result<()> {
        // Opened for each look and closed again, so that the file is never
        // held while the job or its cleanup replaces or removes it.
        let Ok(mut f) = fs::File::open(&self.log) else {
            return Ok(());
        };
        f.seek(SeekFrom::Start(self.offset))?;
        loop {
            let mut bytes = Vec::new();
            let n = Read::by_ref(&mut f).take(READ).read_to_end(&mut bytes)?;
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            out.write_all(self.clean.push(&bytes).as_bytes())?;
        }
        out.flush()?;
        Ok(())
    }
}

/// What the file at `path`, once opened, says of itself: on Windows its
/// folder's entry can lag behind while a command writes to it.
fn opened(path: &Path) -> Option<fs::Metadata> {
    fs::File::open(path).and_then(|f| f.metadata()).ok()
}

/// Turns raw output, in whatever pieces it's read, into lines to show:
/// whole ones only, without terminal codes, and with secrets replaced.
#[derive(Default)]
struct Cleaner {
    /// A line that isn't complete yet.
    held: Vec<u8>,
    /// Inside a line that is too long to show.
    skipping: bool,
    /// The end of what was shown, before it was redacted: a secret's name
    /// can stand on the line above it.
    context: String,
}

impl Cleaner {
    fn push(&mut self, mut bytes: &[u8]) -> String {
        if self.skipping {
            let Some(end) = bytes.iter().position(|b| *b == b'\n') else {
                return String::new();
            };
            bytes = &bytes[end + 1..];
            self.skipping = false;
        }
        self.held.extend_from_slice(bytes);
        let mut out = String::new();
        if let Some(end) = self.held.iter().rposition(|b| *b == b'\n') {
            let rest = self.held.split_off(end + 1);
            let lines = std::mem::replace(&mut self.held, rest);
            out = self.clean(&lines);
        }
        if self.held.len() > LINE_MAX {
            self.held.clear();
            self.skipping = true;
            out.push_str(&format!(
                "[a line of more than {} MiB isn't shown]\n",
                LINE_MAX >> 20
            ));
        }
        out
    }

    /// The last line, once nothing more is coming for it.
    fn finish(&mut self) -> String {
        let mut last = std::mem::take(&mut self.held);
        if last.is_empty() {
            return String::new();
        }
        last.push(b'\n');
        self.clean(&last)
    }

    fn clean(&mut self, lines: &[u8]) -> String {
        let from = self.context.len();
        let mut all = std::mem::take(&mut self.context);
        all.push_str(&strip_ansi(&String::from_utf8_lossy(lines)));
        let shown = crate::scan::redact_from(&all, from);
        self.context = last_lines(&all).to_string();
        shown
    }
}

/// The last two lines of `text` that aren't blank, with what follows them:
/// as far back as a redaction rule can reach (a name, a `:`, a value, each
/// on a line of its own).
fn last_lines(text: &str) -> &str {
    let mut start = text.len();
    let mut lines = 0;
    for line in text.split_inclusive('\n').rev() {
        start -= line.len();
        lines += usize::from(!line.trim().is_empty());
        if lines == 2 || text.len() - start > CONTEXT_MAX {
            break;
        }
    }
    start = start.max(text.len().saturating_sub(CONTEXT_MAX));
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Shows the output of `key`'s tests on `out` while they run, and what it's
/// doing on `notes`. With no run under way it waits for the next one; it
/// returns once a run has ended, or once the item has.
pub fn follow(
    store_path: &Path,
    key: &str,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<()> {
    match follow_run(store_path, key, out, notes) {
        // Whoever read the output has seen enough (`… --follow | head`).
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        r => r,
    }
}

fn follow_run(
    store_path: &Path,
    key: &str,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<()> {
    let data_dir = store_path.parent().unwrap_or(store_path);
    let since = crate::ids::now_ms();
    let mut waiting = false;
    let mut run = loop {
        // Opened for each look: where the folder can't be written, an open
        // store may never show what changed since (`store::open_to_read`).
        let store = Store::open_read_only(store_path)?;
        if let Some(run) = find_run(&store, key, since)? {
            break run;
        }
        let item: Option<(String, Option<String>)> = store
            .conn()
            .query_row("SELECT state, step FROM items WHERE key = ?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((state, step)) = item else {
            bail!("there's no item {key}; `eom status` lists them");
        };
        if state == "done" {
            writeln!(
                notes,
                "{key} has ended, so no more tests run for it. `eom logs {key}` lists the logs it has."
            )?;
            return Ok(());
        }
        if !waiting {
            waiting = true;
            writeln!(
                notes,
                "No tests are running for {key}{}. Waiting for the next run; Ctrl-C stops waiting.",
                step.map(|s| format!(" (it's at `{s}`)"))
                    .unwrap_or_default()
            )?;
        }
        drop(store);
        std::thread::sleep(POLL);
    };
    writeln!(
        notes,
        "{key}'s checks are running. Ctrl-C stops watching, not the tests."
    )?;

    let mut at = 0;
    let mut gone_since: Option<Instant> = None;
    loop {
        // Asked before the files are read: what a run wrote before it ended
        // is all there once it has.
        let over = run_over(store_path, data_dir, &run.job, &mut gone_since)?;
        let latest = (at..run.stages.len())
            .rev()
            .find(|i| run.stages[*i].live(run.started_at));
        if let Some(latest) = latest {
            for i in at..=latest {
                let stage = &mut run.stages[i];
                if !stage.begun {
                    if !stage.live(run.started_at) {
                        continue; // this run didn't need it
                    }
                    stage.begun = true;
                    writeln!(notes, "== {}", stage.title)?;
                }
                stage.show_new(out)?;
                if i < latest || over {
                    out.write_all(stage.clean.finish().as_bytes())?;
                    out.flush()?;
                }
            }
            at = latest;
        }
        if over {
            break;
        }
        std::thread::sleep(POLL);
    }
    for line in ending(key, jobs::read_result(data_dir, &run.job)) {
        writeln!(notes, "== {line}")?;
    }
    Ok(())
}

/// The item's run to follow: a verify job with tests that runs now, or one
/// that started since `since` and is already over.
fn find_run(store: &Store, key: &str, since: i64) -> Result<Option<Run>> {
    let mut st = store.conn().prepare(
        "SELECT j.id, j.started_at, j.spec FROM jobs j JOIN items i ON i.id = j.item_id
         WHERE i.key = ?1 AND j.kind = 'verify' AND j.started_at IS NOT NULL
           AND (j.state = 'running' OR j.started_at >= ?2)
         ORDER BY j.started_at DESC",
    )?;
    let mut rows = st.query(rusqlite::params![key, since])?;
    while let Some(r) = rows.next()? {
        let spec: String = r.get(2)?;
        if let Some(stages) = stages(key, &spec) {
            return Ok(Some(Run {
                job: r.get(0)?,
                started_at: r.get(1)?,
                stages,
            }));
        }
    }
    Ok(None)
}

/// The commands a verify job may run, from its spec; `None` when it runs no
/// tests.
fn stages(key: &str, spec: &str) -> Option<Vec<Stage>> {
    let spec: Value = serde_json::from_str(spec).ok()?;
    let v: VerifyInput = serde_json::from_value(spec["input"]["verify"].clone()).ok()?;
    if !v.checks.iter().any(|c| c == "tests") {
        return None;
    }
    let titled = |what: &str, cmd: &str| {
        let cmd = crate::scan::redact(cmd, &[]);
        format!("{what}: {}", cmd.lines().collect::<Vec<_>>().join(" "))
    };
    let given = |cmd: &Option<String>| {
        cmd.as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
    };
    let mut out = Vec::new();
    if let Some(cmd) = given(&v.setup) {
        out.push(Stage::new(
            titled("setup", &cmd),
            verify::setup_log(&v.setup_state),
        ));
    }
    if let Some(cmd) = given(&v.test_cmd) {
        out.push(Stage::new(
            titled("tests", &cmd),
            verify::command_log(&v.setup_state, key, "tests"),
        ));
    }
    for hook in &v.hooks {
        out.push(Stage::new(
            format!("hook {hook}"),
            verify::command_log(&v.setup_state, key, hook),
        ));
    }
    Some(out)
}

/// Whether the job has ended: it wrote its result, it was cancelled or taken
/// for dead, or its process is gone.
fn run_over(
    store_path: &Path,
    data_dir: &Path,
    job: &str,
    gone_since: &mut Option<Instant>,
) -> Result<bool> {
    if jobs::read_result(data_dir, job).is_some() {
        return Ok(true);
    }
    let state: Option<String> = Store::open_read_only(store_path)?
        .conn()
        .query_row("SELECT state FROM jobs WHERE id = ?1", [job], |r| r.get(0))
        .optional()?;
    if state.as_deref() != Some("running") {
        return Ok(true);
    }
    if jobs::runner_gone(data_dir, job) != Some(true) {
        *gone_since = None;
        return Ok(false);
    }
    Ok(gone_since.get_or_insert_with(Instant::now).elapsed() >= GONE_FOR)
}

/// How the run ended, a line for each check that says something about it:
/// the tests, the hooks, and whatever failed.
fn ending(key: &str, result: Option<JobResult>) -> Vec<String> {
    let Some(result) = result else {
        return vec![format!(
            "The run stopped before it ended. `eom status` shows where {key} is."
        )];
    };
    let Some(output) = result.output else {
        return vec![result.error.unwrap_or_else(|| {
            format!("The run ended without a result. `eom status` shows where {key} is.")
        })];
    };
    let mut lines = Vec::new();
    for c in output.entry["checks"].as_array().into_iter().flatten() {
        let name = c["check"].as_str().unwrap_or_default();
        let ok = c["ok"].as_bool().unwrap_or(false);
        if ok && name != "tests" && !name.starts_with("hook ") {
            continue;
        }
        let note = c["note"].as_str().unwrap_or_default();
        // A command's output follows its note, and was shown already.
        let note = note.strip_suffix(" Output:").unwrap_or(note);
        lines.push(format!("{name}: {note}"));
        if let Some(log) = c["log"].as_str() {
            lines.push(format!("The whole output is kept in {log}"));
        }
    }
    if lines.is_empty() {
        lines.extend(output.comment);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Put together here, so this file holds nothing a scanner would flag.
    fn token() -> String {
        format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3rS5tU7vW9xY1zA2b4C")
    }

    /// What is shown when `text` arrives in pieces of `size` bytes, each
    /// piece as it was shown.
    fn in_pieces(text: &str, size: usize) -> Vec<String> {
        let mut c = Cleaner::default();
        let mut out: Vec<String> = text.as_bytes().chunks(size).map(|b| c.push(b)).collect();
        out.push(c.finish());
        out
    }

    #[test]
    fn a_secret_is_hidden_however_it_arrives() {
        let value = "aB3dE5gH7jK9mN1pQ3rS";
        let text = format!(
            "start\nusing {} now\napi_key:\n\n  \"{value}\"\nlast {}",
            token(),
            token()
        );
        let want = "start\nusing [redacted] now\napi_key:\n\n  \"[redacted]\"\nlast [redacted]\n";
        assert_eq!(format!("{}\n", crate::scan::redact(&text, &[])), want);
        for size in 1..=text.len() {
            let shown = in_pieces(&text, size);
            assert_eq!(shown.concat(), want, "in pieces of {size}");
            assert!(shown.iter().all(|s| !s.contains("ghp_")), "{shown:?}");
        }
    }

    #[test]
    fn a_secret_cut_by_color_codes_is_hidden_too() {
        let t = token();
        let text = format!("\u{1b}[32m{}\u{1b}[1m{}\u{1b}[0m ok\n", &t[..12], &t[12..]);
        for size in [1, 7, text.len()] {
            assert_eq!(in_pieces(&text, size).concat(), "[redacted] ok\n");
        }
    }

    #[test]
    fn a_line_shows_once_it_is_whole() {
        let mut c = Cleaner::default();
        assert_eq!(c.push(b"one\ntw"), "one\n");
        assert_eq!(c.push(b""), "");
        // A character split between two reads arrives whole.
        assert_eq!(c.push(&"ö".as_bytes()[..1]), "");
        assert_eq!(c.push(&"ö".as_bytes()[1..]), "");
        assert_eq!(c.push(b"\r\n10%\r100%\n"), "twö\n100%\n");
        assert_eq!(c.finish(), "");
        assert_eq!(c.push(b"no line end"), "");
        assert_eq!(c.finish(), "no line end\n");
    }

    #[test]
    fn a_line_that_never_ends_is_not_held() {
        let mut c = Cleaner::default();
        let chunk = vec![b'x'; READ as usize];
        let mut shown = String::new();
        for _ in 0..3 * LINE_MAX / chunk.len() {
            shown.push_str(&c.push(&chunk));
            assert!(c.held.len() <= LINE_MAX + chunk.len());
        }
        shown.push_str(&c.push(b"xx\nnext\n"));
        assert_eq!(shown, "[a line of more than 1 MiB isn't shown]\nnext\n");
    }

    #[test]
    fn the_context_stays_small() {
        assert_eq!(last_lines("a\nb\n\nc\n\n"), "b\n\nc\n\n");
        assert_eq!(last_lines("only\n"), "only\n");
        assert_eq!(last_lines(""), "");
        let long = format!("{}\n", "é".repeat(CONTEXT_MAX));
        assert!(last_lines(&long).len() <= CONTEXT_MAX);
        assert!(last_lines(&"\n".repeat(3 * CONTEXT_MAX)).len() <= CONTEXT_MAX);
    }

    /// An earlier run's file isn't this run's output until the command
    /// starts it anew.
    #[test]
    fn an_earlier_runs_file_is_not_shown() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("APP-1.tests.log");
        let stage = |p: &Path| Stage::new("tests".into(), p.to_path_buf());
        let none = stage(&log);
        let later = crate::ids::now_ms() + 60_000;
        assert!(!none.live(later));
        fs::write(&log, "earlier\n").unwrap();
        assert!(none.live(later), "a file that wasn't there is this run's");
        let old = stage(&log);
        assert!(!old.live(later));
        assert!(old.live(0), "written since the run started");
        // As on Windows, where its time may not say so yet.
        fs::File::create(&log).unwrap();
        assert!(old.live(later));
        let mut old = old;
        let mut out = Vec::new();
        fs::write(&log, "now\nmore").unwrap();
        old.show_new(&mut out).unwrap();
        assert_eq!(out, b"now\n");
    }

    #[test]
    fn the_ending_names_the_tests_and_what_failed() {
        let result = |checks: Value| {
            Some(JobResult {
                job: "j_1".into(),
                exit_status: Some(0),
                output: Some(crate::shipped::Output {
                    state: Value::Null,
                    result: "verify_failed".into(),
                    comment: Some("all of it".into()),
                    entry: serde_json::json!({ "checks": checks }),
                }),
                error: None,
                cause: None,
                finished_at: 0,
            })
        };
        let ok = result(serde_json::json!([
            { "check": "commit", "ok": true, "note": "1 file(s) changed" },
            { "check": "tests", "ok": true, "note": "`t` passed" },
            { "check": "hook pre-commit", "ok": false, "note": "the pre-commit hook failed", "log": "/x/1.log" },
        ]));
        assert_eq!(
            ending("APP-1", ok),
            [
                "tests: `t` passed",
                "hook pre-commit: the pre-commit hook failed",
                "The whole output is kept in /x/1.log"
            ]
        );
        assert_eq!(ending("APP-1", result(Value::Null)), ["all of it"]);
        assert!(ending("APP-1", None)[0].contains("stopped before it ended"));
        let failed = JobResult::failure("j_1", "eom:verify@1 ran past its limit".into());
        assert_eq!(
            ending("APP-1", Some(failed)),
            ["eom:verify@1 ran past its limit"]
        );
    }
}
