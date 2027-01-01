//! `setup_secrets`: the saved secrets (`eom secret set`) a repository's setup
//! command gets, as environment variables of the same names, so that it can
//! install private packages wherever it runs: in a new worktree and in the
//! verify checkout, started from a terminal, a session or the timer.
//!
//! Only setup gets them. The tests and the hooks don't, even where the
//! environment EO Mini runs in, or `verify.env`, has a variable of that name.
//! What setup prints is redacted before it reaches a file, and when it ends,
//! EO Mini looks through the files it changed for the values and takes out
//! the ones it finds, since some package managers keep a token in a config
//! file the tests could read.
//!
//! The setting holds names only. The job runner reads the values as it starts
//! the job (`crate::jobs`), so none is ever in the store.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::sandbox;
use crate::secrets::valid_name;

/// The shortest value `crate::scan::redact` takes out of text.
const REDACT_MIN: usize = 4;
/// The shortest value taken out of files: a short one could be a word that
/// belongs there.
const FILE_MIN: usize = 8;
/// Files above this size aren't looked through: a config file is small.
const FILE_MAX: u64 = 8 << 20;
/// How much older than setup's start a changed file may look, for file
/// systems that round times.
const SLACK: Duration = Duration::from_secs(2);

/// Why this can't be a name on the list, if it can't.
pub fn problem(name: &str) -> Option<String> {
    if !valid_name(name) {
        // Not repeated: it may be the secret itself, put here by mistake.
        return Some(
            "`setup_secrets` has an entry that isn't a secret name; they're upper-case letters, digits and `_`, like NPM_TOKEN. The value itself never goes here: save it with `eom secret set`".into(),
        );
    }
    let taken = name.starts_with("EOM_")
        || ["HOME", "TMPDIR"].contains(&name)
        || sandbox::PASS_ENV.contains(&name)
        || sandbox::JOBS_ENV.contains(&name)
        || sandbox::CACHES
            .iter()
            .any(|(_, vars)| vars.iter().any(|(var, _)| *var == name));
    taken.then(|| {
        format!(
            "`{name}` in `setup_secrets` is a variable that the system or EO Mini sets for setup itself; save the secret under another name"
        )
    })
}

/// The list as it's kept: each name once.
pub fn list(names: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for n in names.iter().map(|n| n.trim()) {
        if let Some(why) = problem(n) {
            bail!("{why}");
        }
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    Ok(out)
}

/// The list as a person types it: names separated by commas or spaces.
pub fn parse(text: &str) -> Result<Vec<String>> {
    let names: Vec<String> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    list(&names)
}

/// The names a repository's setup lists and the values this computer has for
/// them. It has no `Debug`, so no message can print a value by accident.
#[derive(Clone, Default)]
pub struct SetupSecrets {
    names: Vec<String>,
    values: BTreeMap<String, String>,
}

impl SetupSecrets {
    /// `kept` may hold other secrets too; only the listed ones are taken.
    pub fn new(names: &[String], kept: &BTreeMap<String, String>) -> SetupSecrets {
        SetupSecrets {
            names: names.to_vec(),
            values: kept
                .iter()
                .filter(|(k, _)| names.contains(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The listed names, which no command but setup may have in its
    /// environment.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The variables setup gets.
    pub fn vars(&self) -> &BTreeMap<String, String> {
        &self.values
    }

    /// Why setup can't run yet, when a listed secret isn't saved here. It
    /// doesn't run without one: it would fail on a download instead, with a
    /// message that says nothing of the cause.
    pub fn missing(&self) -> Option<String> {
        let names: Vec<&str> = self
            .names
            .iter()
            .filter(|n| !self.values.contains_key(*n))
            .map(String::as_str)
            .collect();
        (!names.is_empty()).then(|| {
            format!(
                "the setup command needs {} (`setup_secrets`), not saved on this computer for this project, so it didn't run. In a terminal in this repository, run {}, then retry",
                match names.as_slice() {
                    [one] => format!("the secret {one}"),
                    several => format!("the secrets {}", several.join(", ")),
                },
                names
                    .iter()
                    .map(|n| format!("`eom secret set {n}`"))
                    .collect::<Vec<_>>()
                    .join(" and ")
            )
        })
    }

    /// `text` without the values.
    pub fn redact(&self, text: &str) -> String {
        let values: Vec<String> = self.values.values().cloned().collect();
        crate::scan::redact(text, &values)
    }

    /// Copies a command's output from `from` to `to` without the values, as
    /// it comes: only an ending that could be the start of a value waits for
    /// what follows it.
    pub fn copy_redacted(&self, mut from: impl Read, mut to: impl Write) {
        let values: Vec<&str> = self.at_least(REDACT_MIN).collect();
        let Some(find) = any_of(&values) else {
            let _ = std::io::copy(&mut from, &mut to);
            return;
        };
        let mut held: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            held.extend_from_slice(&buf[..n]);
            held = find
                .replace_all(&held, regex::bytes::NoExpand(b"[redacted]"))
                .into_owned();
            let out = held.len() - could_go_on(&held, &values);
            // A full disk loses the log, not the setup: keep reading.
            let _ = to.write_all(&held[..out]);
            held.drain(..out);
        }
        let _ = to.write_all(&held);
    }

    /// Takes the values out of the files under `dirs` that changed since
    /// `since`, putting `*` in place of each letter so nothing else in the
    /// file moves. Returns those files. Links aren't followed, and a folder
    /// that can't be read is passed over. A file that can't be changed is an
    /// error: the tests could read it.
    pub fn take_out(&self, dirs: &[PathBuf], since: SystemTime) -> Result<Vec<PathBuf>> {
        let since = since.checked_sub(SLACK).unwrap_or(since);
        let mut done = Vec::new();
        for dir in dirs {
            // A name that isn't secret, like a user name beside a password,
            // can be part of the folder's own path, which tools write into
            // the files they make.
            let path = dir.to_string_lossy();
            let values: Vec<&str> = self
                .at_least(FILE_MIN)
                .filter(|v| !path.contains(*v))
                .collect();
            if let Some(find) = any_of(&values) {
                take_out_of(dir, since, &find, &mut done)?;
            }
        }
        Ok(done)
    }

    fn at_least(&self, len: usize) -> impl Iterator<Item = &str> {
        self.values
            .values()
            .map(String::as_str)
            .filter(move |v| v.len() >= len)
    }
}

/// What finds any of `values` in bytes, the longest first; `None` for none.
fn any_of(values: &[&str]) -> Option<regex::bytes::Regex> {
    let mut all: Vec<&str> = values.to_vec();
    all.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let any: Vec<String> = all.into_iter().map(regex::escape).collect();
    if any.is_empty() {
        return None;
    }
    Some(regex::bytes::Regex::new(&any.join("|")).expect("escaped text is a pattern"))
}

/// How many bytes at the end of `held` are the start of a value.
fn could_go_on(held: &[u8], values: &[&str]) -> usize {
    let longest = values.iter().map(|v| v.len()).max().unwrap_or(1) - 1;
    (1..=longest.min(held.len()))
        .rev()
        .find(|n| {
            let end = &held[held.len() - n..];
            values.iter().any(|v| v.as_bytes().starts_with(end))
        })
        .unwrap_or(0)
}

fn take_out_of(
    dir: &Path,
    since: SystemTime,
    find: &regex::bytes::Regex,
    done: &mut Vec<PathBuf>,
) -> Result<()> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Of the link itself, where it is one.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            take_out_of(&path, since, find, done)?;
            continue;
        }
        if !meta.is_file()
            || meta.len() > FILE_MAX
            || meta.modified().is_ok_and(|changed| changed < since)
        {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if !find.is_match(&bytes) {
            continue;
        }
        let masked = find.replace_all(&bytes, |m: &regex::bytes::Captures| vec![b'*'; m[0].len()]);
        fs::write(&path, &masked).with_context(|| {
            format!(
                "the setup command left a secret's value in {}, where the tests could read it, and EO Mini can't take it out",
                path.display()
            )
        })?;
        done.push(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "made-up-token-4f1c2a9b";

    fn secrets(pairs: &[(&str, &str)]) -> SetupSecrets {
        let kept: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let names: Vec<String> = kept.keys().cloned().collect();
        SetupSecrets::new(&names, &kept)
    }

    /// Hands out its text a few bytes at a time.
    struct Slowly<'a>(&'a [u8], usize);

    impl Read for Slowly<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.1.min(self.0.len()).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn names_are_secret_names_that_nothing_else_sets() {
        assert_eq!(
            parse("NPM_TOKEN, PIP_INDEX_URL NPM_TOKEN").unwrap(),
            ["NPM_TOKEN", "PIP_INDEX_URL"]
        );
        assert!(parse("").unwrap().is_empty());
        for bad in ["PATH", "HOME", "EOM_ITEM", "CARGO_HOME"] {
            let why = problem(bad).unwrap_or_else(|| panic!("{bad} passed"));
            assert!(why.contains(bad), "{why}");
            assert!(parse(bad).is_err(), "{bad}");
        }
        // What isn't a name may be the value, so it isn't said back.
        let why = problem(TOKEN).unwrap();
        assert!(!why.contains(TOKEN), "{why}");
    }

    #[test]
    fn only_listed_secrets_are_given_and_missing_ones_are_named() {
        let kept = BTreeMap::from([
            ("NPM_TOKEN".to_string(), TOKEN.to_string()),
            ("DEPLOY_KEY".to_string(), "another-made-up-one".to_string()),
        ]);
        let s = SetupSecrets::new(&["NPM_TOKEN".into(), "PIP_TOKEN".into()], &kept);
        assert_eq!(s.vars().keys().collect::<Vec<_>>(), ["NPM_TOKEN"]);
        let why = s.missing().unwrap();
        assert!(why.contains("`eom secret set PIP_TOKEN`"), "{why}");
        assert!(!why.contains("NPM_TOKEN"), "{why}");
        assert!(secrets(&[("NPM_TOKEN", TOKEN)]).missing().is_none());
    }

    #[test]
    fn output_is_redacted_however_it_is_cut() {
        let s = secrets(&[("A", TOKEN), ("B", "made-up-token")]);
        let text = format!("got {TOKEN}\nmade-up-tok and {TOKEN}{TOKEN} end made-up");
        for step in [1, 3, 7, 4096] {
            let mut out = Vec::new();
            s.copy_redacted(Slowly(text.as_bytes(), step), &mut out);
            let out = String::from_utf8(out).unwrap();
            // Cut anywhere, the shorter value may be found first; what's left
            // over is never a whole value.
            assert!(!out.contains("made-up-token"), "{step}: {out}");
            assert!(out.starts_with("got [redacted]"), "{step}: {out}");
            assert!(out.ends_with(" end made-up"), "{step}: {out}");
        }
    }

    #[test]
    fn output_goes_on_as_it_comes() {
        assert_eq!(could_go_on(b"installing\n", &[TOKEN]), 0);
        assert_eq!(could_go_on(b"token: made-up-", &[TOKEN]), 8);
        assert_eq!(could_go_on(b"", &[TOKEN]), 0);
    }

    #[test]
    fn values_are_taken_out_of_changed_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("checkout");
        fs::create_dir_all(dir.join("deep/er")).unwrap();
        let npmrc = dir.join("deep/er/.npmrc");
        let line = format!("//registry.example/:_authToken={TOKEN}\nx=1\n");
        fs::write(&npmrc, &line).unwrap();
        let old = dir.join("old");
        fs::write(&old, TOKEN).unwrap();
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        fs::write(dir.join("plain"), "nothing here").unwrap();

        let s = secrets(&[("NPM_TOKEN", TOKEN), ("SHORT", "x=1")]);
        let since = SystemTime::now() - Duration::from_secs(60);
        let done = s.take_out(std::slice::from_ref(&dir), since).unwrap();
        assert_eq!(done, std::slice::from_ref(&npmrc));
        let now = fs::read_to_string(&npmrc).unwrap();
        assert!(!now.contains(TOKEN), "{now}");
        assert_eq!(now.len(), line.len());
        assert!(now.ends_with("\nx=1\n"), "a short value stays: {now}");
        assert_eq!(fs::read_to_string(&old).unwrap(), TOKEN);
        assert!(s.take_out(&[dir], since).unwrap().is_empty());
    }

    #[test]
    fn a_value_in_the_folders_own_path_stays_in_its_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("jane.doe-made-up").join("checkout");
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("venv.cfg");
        let line = format!("home = {}", dir.display());
        fs::write(&cfg, &line).unwrap();
        let s = secrets(&[("REGISTRY_USER", "jane.doe-made-up")]);
        let since = SystemTime::now() - Duration::from_secs(60);
        assert!(s.take_out(&[dir], since).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), line);
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_folder_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("checkout");
        fs::create_dir_all(&dir).unwrap();
        let outside = tmp.path().join("outside");
        fs::write(&outside, TOKEN).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let s = secrets(&[("NPM_TOKEN", TOKEN)]);
        let since = SystemTime::now() - Duration::from_secs(60);
        assert!(s.take_out(&[dir], since).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&outside).unwrap(), TOKEN);
    }
}
