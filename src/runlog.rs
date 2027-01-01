//! A job's run log (`jobs/<id>.script.log`): what its script got, the git and
//! gh commands a shipped script ran with what they printed, and what the
//! script itself wrote. It's for reading a run afterwards; nothing acts on it.
//! Secrets are redacted and every part is capped, and `eom gc` removes it
//! with the job's other files.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::OnceLock;
use std::time::Instant;

/// The most of one command's stdout, and of its stderr, that is written.
const COMMAND_OUT_MAX: usize = 8 << 10;
/// The most of a script's input, stdout or stderr that is written.
pub const PART_MAX: usize = 256 << 10;
/// A run log stops growing at this size.
const FILE_MAX: u64 = 4 << 20;

struct Log {
    path: PathBuf,
    secrets: Vec<String>,
}

static LOG: OnceLock<Log> = OnceLock::new();

/// Sends this process's git and gh commands to the run log at `path`
/// (`eom script-run --record`), redacting `secrets`.
pub fn record_to(path: &Path, secrets: Vec<String>) {
    let _ = LOG.set(Log {
        path: path.to_path_buf(),
        secrets,
    });
}

/// Appends `text` to the run log at `path`, redacted, unless it's full.
pub fn append(path: &Path, text: &str, secrets: &[String]) {
    if fs::metadata(path).is_ok_and(|m| m.len() >= FILE_MAX) {
        return;
    }
    let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let mut text = crate::scan::redact(text, secrets);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let _ = f.write_all(text.as_bytes());
    if fs::metadata(path).is_ok_and(|m| m.len() >= FILE_MAX) {
        let _ = f.write_all(b"[the run log is full; nothing more is written]\n");
    }
}

/// The first `max` bytes of `text`, on a character boundary, saying how
/// much was left out.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[… {} more bytes]", &text[..end], text.len() - end)
}

/// Records a command a shipped script ran, when this process records one.
pub fn command(program: &str, args: &[&str], started: Instant, out: &Output) {
    let Some(log) = LOG.get() else {
        return;
    };
    let line = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
    let mut text = format!(
        "$ {program} {}\n[{}, {} ms]\n",
        cut(&line, COMMAND_OUT_MAX),
        match out.status.code() {
            Some(c) => format!("exit {c}"),
            None => "stopped by a signal".to_string(),
        },
        started.elapsed().as_millis()
    );
    for (name, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
        let s = String::from_utf8_lossy(bytes);
        let s = s.trim_end();
        if !s.is_empty() {
            text.push_str(&format!("{name}:\n{}\n", cut(s, COMMAND_OUT_MAX)));
        }
    }
    append(&log.path, &text, &log.secrets);
}

/// An argument as it would be typed, quoted when it needs to be.
fn quote(a: &str) -> String {
    if !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+%^~".contains(c))
    {
        a.to_string()
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// One of an item's logs, for `eom logs`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LogFile {
    /// `job` for a job's run log, `verify` for a verify command's log.
    pub kind: &'static str,
    /// The job's script, or the log's name (`APP-1.tests`).
    pub what: String,
    /// The job, for a run log.
    pub job: Option<String>,
    /// How the job ended, or `failed` for a kept verify log.
    pub result: Option<String>,
    /// When it was last written, in milliseconds.
    pub at: i64,
    pub bytes: u64,
    pub path: PathBuf,
}

/// The log at `path` as `eom logs --last` prints it: without terminal codes,
/// and redacted once more, since `eom` 0.5.0 and older kept a failed
/// command's output as it came.
pub fn to_show(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    let text = crate::shipped::strip_ansi(&String::from_utf8_lossy(&bytes));
    Ok(crate::scan::redact(&text, &[]))
}

pub(crate) fn modified_ms(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The item's job run logs and kept verify logs, oldest first.
pub fn item_logs(
    store: &crate::store::Store,
    data_dir: &Path,
    key: &str,
) -> anyhow::Result<Vec<LogFile>> {
    let mut out = Vec::new();
    let mut st = store.conn().prepare(
        "SELECT j.id, json_extract(j.spec, '$.script'), j.state, j.result
         FROM jobs j JOIN items i ON i.id = j.item_id
         WHERE i.key = ?1 ORDER BY j.created_at, j.id",
    )?;
    let rows = st.query_map([key], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (id, script, state, result) = row?;
        let path = crate::jobs::script_log_path(data_dir, &id);
        let Ok(m) = fs::metadata(&path) else {
            continue;
        };
        let result = result
            .as_deref()
            .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
            .and_then(|v| v["output"]["result"].as_str().map(str::to_string))
            .unwrap_or(state);
        out.push(LogFile {
            kind: "job",
            what: script.unwrap_or_default(),
            job: Some(id),
            result: Some(result),
            at: modified_ms(&m),
            bytes: m.len(),
            path,
        });
    }
    let kept = data_dir.join("verify").join("logs");
    if let Ok(rd) = fs::read_dir(&kept) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix(&format!("{key}.")) else {
                continue;
            };
            let Some((log, _)) = rest.strip_suffix(".log").and_then(|r| r.rsplit_once('.')) else {
                continue;
            };
            let Ok(m) = e.metadata() else {
                continue;
            };
            out.push(LogFile {
                kind: "verify",
                what: format!("{key}.{log}"),
                job: None,
                result: Some("failed".into()),
                at: modified_ms(&m),
                bytes: m.len(),
                path: e.path(),
            });
        }
    }
    out.sort_by_key(|l| l.at);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_is_redacted_capped_and_quoted() {
        // Its own folder, removed even when an assertion fails.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("j.script.log");
        append(&path, "token hunter2 here", &["hunter2".to_string()]);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("--title=x"), "--title=x");
        assert_eq!(cut("abcdef", 3), "abc\n[… 3 more bytes]");
        fs::write(&path, "x".repeat(FILE_MAX as usize)).unwrap();
        append(&path, "more", &[]);
        assert_eq!(fs::metadata(&path).unwrap().len(), FILE_MAX);
    }
}
