//! The project's own scripts, in `eom/scripts/` (plan §4, §10).
//!
//! A custom script is a manifest, `eom/scripts/<name>.yaml`, beside the
//! program it runs (by default `eom/scripts/<name>`, a text file that starts
//! with `#!`). There's no approval command: like a pipeline edit, the agent
//! writes one only on the person's yes in chat. An item runs the copy
//! committed on the base branch, which its snapshot keeps with a content hash,
//! so a later edit reaches only later items.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::pipeline;
use crate::scripts::Use;

/// The folder under `eom/` that holds them.
pub const DIR: &str = "scripts";

/// How long a script may run when its manifest doesn't say.
pub const DEFAULT_TIME_LIMIT: &str = "10m";

/// The longest time limit a manifest may set.
pub const MAX_TIME_LIMIT_SECS: u64 = 6 * 3600;

/// What `use:` may say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptUse {
    /// Runs as a `script` step.
    #[default]
    Step,
    /// Runs as a `watch` step, every `every`, until it answers something
    /// other than `waiting`.
    Watch,
}

impl ScriptUse {
    pub fn as_use(self) -> Use {
        match self {
            ScriptUse::Step => Use::Step,
            ScriptUse::Watch => Use::Watch,
        }
    }
}

/// `eom/scripts/<name>.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// One line on what it does, for `eom script list` and the person.
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default, rename = "use")]
    pub used_as: ScriptUse,
    /// The program, a file in `eom/scripts/`; by default the script's name.
    #[serde(default)]
    pub program: Option<String>,
    /// The results it can answer, besides `failed` (and `waiting` for a watch).
    #[serde(default)]
    pub results: Vec<String>,
    /// Results that carry other people's text, which must reach a worker's
    /// plan before any person step (plan §4).
    #[serde(default)]
    pub outside_text_results: Vec<String>,
    /// Whether EO Mini may run it again when its job died without a result.
    #[serde(default)]
    pub safe_to_repeat: bool,
    /// Like `10m`; at most 6 hours.
    #[serde(default)]
    pub time_limit: Option<String>,
    /// Programs it needs on `PATH`, for `eom doctor`.
    #[serde(default)]
    pub needs: Vec<String>,
    /// Names from the secret store (`eom secret set`) it gets on stdin.
    #[serde(default)]
    pub secrets: Vec<String>,
}

impl Manifest {
    pub fn parse(src: &str) -> Result<Manifest, serde_yaml_ng::Error> {
        serde_yaml_ng::from_str(src)
    }

    /// The program's file name in `eom/scripts/`.
    pub fn program_for(&self, name: &str) -> String {
        self.program.clone().unwrap_or_else(|| name.to_string())
    }

    pub fn time_limit_secs(&self) -> u64 {
        pipeline::parse_duration(self.time_limit.as_deref().unwrap_or(DEFAULT_TIME_LIMIT))
            .map(|d| d.as_secs())
            .unwrap_or(600)
            .min(MAX_TIME_LIMIT_SECS)
    }

    /// What it may answer: its results, `failed`, and `waiting` for a watch.
    pub fn answers(&self) -> Vec<String> {
        let mut all = self.results.clone();
        all.push(pipeline::FAILED.into());
        if self.used_as == ScriptUse::Watch {
            all.push(pipeline::WAITING.into());
        }
        all
    }
}

/// A problem with a script, with its validator code.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    pub warning: bool,
}

fn problem(code: &'static str, message: String) -> Problem {
    Problem {
        code,
        message,
        warning: false,
    }
}

/// Whether a custom script's name has a usable shape (and can't be read as a
/// shipped one).
pub fn valid_name(name: &str) -> bool {
    pipeline::valid_name(name) && name.len() <= 64
}

/// Checks a manifest and its program's text (`None` when it's missing).
pub fn check(name: &str, m: &Manifest, program: Option<&[u8]>) -> Vec<Problem> {
    let mut out = Vec::new();
    if !valid_name(name) {
        out.push(problem(
            "script-name",
            format!(
                "`{name}` isn't a usable script name: use lower-case letters, digits, `-` and `_`"
            ),
        ));
    }
    let file = m.program_for(name);
    if file.is_empty()
        || file.contains(['/', '\\'])
        || file.starts_with('.')
        || file.ends_with(".yaml")
        || file.ends_with(".yml")
    {
        out.push(problem(
            "script-program",
            format!(
                "`program: {file}` must name a file directly in eom/scripts/, not a manifest or a path"
            ),
        ));
    } else {
        match program {
            None => out.push(problem(
                "script-program",
                format!("eom/scripts/{file} is missing; the manifest runs it"),
            )),
            Some(bytes) => match std::str::from_utf8(bytes) {
                Err(_) => out.push(problem(
                    "script-program",
                    format!("eom/scripts/{file} isn't text; a script is a text file that starts with `#!`"),
                )),
                Ok(text) if !text.starts_with("#!") => out.push(problem(
                    "script-program",
                    format!(
                        "eom/scripts/{file} doesn't start with a `#!` line, like `#!/bin/sh`, which says what runs it"
                    ),
                )),
                Ok(text) if text.split('\n').next().is_some_and(|l| l.ends_with('\r')) => {
                    out.push(problem(
                        "script-program",
                        format!(
                            "eom/scripts/{file} has Windows line endings, so its `#!` line won't work; save it with LF line endings (a `.gitattributes` line `eom/scripts/* text eol=lf` keeps them)"
                        ),
                    ))
                }
                Ok(_) => {}
            },
        }
    }
    if m.results.is_empty() {
        out.push(problem(
            "script-results",
            "the manifest lists no `results`, so no step could route what it answers".into(),
        ));
    }
    let mut seen: Vec<&str> = Vec::new();
    for r in &m.results {
        if seen.contains(&r.as_str()) {
            out.push(problem(
                "script-results",
                format!("`{r}` is listed twice in `results`"),
            ));
        }
        seen.push(r);
        if !pipeline::valid_name(r) {
            out.push(problem(
                "bad-result-name",
                format!(
                    "`{r}` isn't a usable result name: use lower-case letters, digits, `-` and `_`"
                ),
            ));
        } else if pipeline::SYSTEM_RESULTS.contains(&r.as_str()) {
            out.push(problem(
                "reserved-result",
                format!(
                    "`{r}` is a result EO Mini gives itself; a script answers it without listing it"
                ),
            ));
        }
    }
    for r in &m.outside_text_results {
        if !m.results.contains(r) {
            out.push(problem(
                "script-outside-text",
                format!("`outside_text_results` lists `{r}`, which isn't in `results`"),
            ));
        }
    }
    if let Some(t) = &m.time_limit {
        match pipeline::parse_duration(t) {
            None => out.push(problem(
                "bad-duration",
                format!("`time_limit: {t}` isn't a duration like `10m` or `1h`"),
            )),
            Some(d) if d.as_secs() > MAX_TIME_LIMIT_SECS => out.push(problem(
                "bad-duration",
                format!("`time_limit: {t}` is over the longest a script may run, 6 hours"),
            )),
            Some(_) => {}
        }
    }
    for s in &m.secrets {
        if !crate::secrets::valid_name(s) {
            out.push(problem(
                "script-secret",
                format!(
                    "`{s}` isn't a secret name; they're upper-case letters, digits and `_`, like NPM_TOKEN"
                ),
            ));
        }
    }
    for n in &m.needs {
        if n.is_empty() || n.contains(['/', '\\']) || n.contains(char::is_whitespace) {
            out.push(problem(
                "script-needs",
                format!("`needs` lists `{n}`; name programs found on PATH, like `jq`"),
            ));
        }
    }
    out
}

/// A custom script as an item keeps it: its manifest, its program and the
/// hash of both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    /// The manifest's text.
    pub manifest: String,
    /// The program's file name in `eom/scripts/`.
    pub program: String,
    /// The program's text.
    pub content: String,
    /// SHA-256 over the manifest, the program's name and its text.
    pub hash: String,
}

impl Kept {
    pub fn new(manifest: String, program: String, content: String) -> Kept {
        let hash = hash(&manifest, &program, &content);
        Kept {
            manifest,
            program,
            content,
            hash,
        }
    }

    pub fn parsed(&self) -> Result<Manifest> {
        Manifest::parse(&self.manifest).map_err(|e| anyhow!("its manifest can't be read: {e}"))
    }

    /// The first characters of the hash, for messages and the log.
    pub fn short_hash(&self) -> &str {
        &self.hash[..12.min(self.hash.len())]
    }
}

pub fn hash(manifest: &str, program: &str, content: &str) -> String {
    let mut h = Sha256::new();
    h.update(manifest.as_bytes());
    h.update([0]);
    h.update(program.as_bytes());
    h.update([0]);
    h.update(content.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A script as `eom/scripts/` holds it now, for `eom validate`, `eom script
/// list` and `eom doctor`.
#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    pub manifest_path: PathBuf,
    pub manifest_src: String,
    /// `None` when the manifest can't be read.
    pub manifest: Option<Manifest>,
    pub parse_error: Option<String>,
    pub program_path: Option<PathBuf>,
    pub program: Option<Vec<u8>>,
}

impl Found {
    /// The hash an item would keep, when the manifest and the program read.
    pub fn hash(&self) -> Option<String> {
        let m = self.manifest.as_ref()?;
        let content = std::str::from_utf8(self.program.as_deref()?).ok()?;
        Some(hash(
            &self.manifest_src,
            &m.program_for(&self.name),
            content,
        ))
    }
}

/// The scripts in `<eom_dir>/scripts/`, by name.
pub fn find(eom_dir: &Path) -> BTreeMap<String, Found> {
    let dir = eom_dir.join(DIR);
    let mut out = BTreeMap::new();
    let Ok(rd) = fs::read_dir(&dir) else {
        return out;
    };
    let mut manifests: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file() && matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml"))
        })
        .collect();
    manifests.sort();
    for path in manifests {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let src = fs::read_to_string(&path).unwrap_or_default();
        let (manifest, parse_error) = match Manifest::parse(&src) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let program_path = manifest.as_ref().map(|m| dir.join(m.program_for(&name)));
        let program = program_path
            .as_ref()
            .filter(|p| p.is_file())
            .and_then(|p| fs::read(p).ok());
        out.insert(
            name.clone(),
            Found {
                name,
                manifest_path: path,
                manifest_src: src,
                manifest,
                parse_error,
                program_path,
                program,
            },
        );
    }
    out
}

/// The manifests that read, by name, for checking pipelines against.
pub fn manifests(found: &BTreeMap<String, Found>) -> BTreeMap<String, Manifest> {
    found
        .iter()
        .filter_map(|(n, f)| f.manifest.clone().map(|m| (n.clone(), m)))
        .collect()
}

/// The scripts committed at `commit`, under `<rel>/scripts/`. A script whose
/// manifest or program doesn't read is left out; `eom validate` names it.
pub fn at_commit(top: &Path, rel: &str, commit: &str) -> BTreeMap<String, Kept> {
    let mut out = BTreeMap::new();
    let Some(listing) = crate::git::try_run(
        top,
        &["ls-tree", "--name-only", &format!("{commit}:{rel}/{DIR}")],
    ) else {
        return out;
    };
    for file in listing.lines() {
        let Some(name) = file
            .strip_suffix(".yaml")
            .or_else(|| file.strip_suffix(".yml"))
        else {
            continue;
        };
        let Some(manifest) = show_raw(top, &format!("{commit}:{rel}/{DIR}/{file}"))
            .and_then(|b| String::from_utf8(b).ok())
        else {
            continue;
        };
        let Ok(m) = Manifest::parse(&manifest) else {
            continue;
        };
        let program = m.program_for(name);
        let Some(content) = show_raw(top, &format!("{commit}:{rel}/{DIR}/{program}"))
            .and_then(|b| String::from_utf8(b).ok())
        else {
            continue;
        };
        out.insert(name.to_string(), Kept::new(manifest, program, content));
    }
    out
}

/// The scripts in the working tree, as an item would keep them.
pub fn in_tree(eom_dir: &Path) -> BTreeMap<String, Kept> {
    find(eom_dir)
        .into_values()
        .filter_map(|f| {
            let m = f.manifest?;
            let content = String::from_utf8(f.program?).ok()?;
            Some((
                f.name.clone(),
                Kept::new(f.manifest_src, m.program_for(&f.name), content),
            ))
        })
        .collect()
}

/// Whether a script in the working tree is what items get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Committed {
    /// The base branch has the same manifest and program.
    Same,
    /// The base branch has another version; items get that one.
    Changed,
    /// The base branch doesn't have it, so items can't run it yet.
    No,
}

/// One script, for `eom script list` and `eom doctor`.
#[derive(Debug, Clone, Serialize)]
pub struct Listed {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub used_as: Option<ScriptUse>,
    pub results: Vec<String>,
    /// The working tree's hash, when the manifest and program read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The base branch's hash, when it has the script.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_hash: Option<String>,
    pub committed: Committed,
    pub problems: Vec<String>,
    pub needs: Vec<String>,
    pub secrets: Vec<String>,
}

impl Listed {
    pub fn line(&self, base_branch: &str) -> String {
        let kind = match self.used_as {
            Some(ScriptUse::Watch) => "watch step",
            _ => "script step",
        };
        let mut s = format!("{} ({kind})", self.name);
        if let Some(summary) = &self.summary {
            s.push_str(": ");
            s.push_str(summary.trim());
        }
        if !self.results.is_empty() {
            s.push_str(&format!(" Results: {}.", self.results.join(", ")));
        }
        let short = |h: &Option<String>| h.as_deref().map(|h| h[..12.min(h.len())].to_string());
        match (self.committed, short(&self.hash), short(&self.committed_hash)) {
            (Committed::Same, Some(h), _) => {
                s.push_str(&format!(" Committed on {base_branch} at {h}."))
            }
            (Committed::Changed, _, Some(c)) => s.push_str(&format!(
                " Changed since {base_branch}'s commit; items run the committed copy ({c}) until you commit the change."
            )),
            _ => s.push_str(&format!(
                " Not committed on {base_branch}, so items can't run it yet."
            )),
        }
        if !self.problems.is_empty() {
            s.push_str(&format!(
                " {} problem(s); run `eom validate`.",
                self.problems.len()
            ));
        }
        s
    }
}

/// The project's scripts, compared with the base branch's.
pub fn list(top: &Path, eom_dir: &Path, base_branch: &str) -> Vec<Listed> {
    let rel = eom_dir
        .strip_prefix(top)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| crate::project::EOM_DIR.to_string());
    let committed = crate::git::try_run(
        top,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{base_branch}^{{commit}}"),
        ],
    )
    .map(|c| at_commit(top, &rel, &c))
    .unwrap_or_default();
    find(eom_dir)
        .into_values()
        .map(|f| {
            let hash = f.hash();
            let committed_hash = committed.get(&f.name).map(|k| k.hash.clone());
            let state = match (&hash, &committed_hash) {
                (_, None) => Committed::No,
                (Some(h), Some(c)) if h == c => Committed::Same,
                _ => Committed::Changed,
            };
            let problems = match &f.manifest {
                None => vec![f.parse_error.clone().unwrap_or_default()],
                Some(m) => check(&f.name, m, f.program.as_deref())
                    .into_iter()
                    .filter(|p| !p.warning)
                    .map(|p| p.message)
                    .collect(),
            };
            Listed {
                name: f.name.clone(),
                summary: f.manifest.as_ref().and_then(|m| m.summary.clone()),
                used_as: f.manifest.as_ref().map(|m| m.used_as),
                results: f
                    .manifest
                    .as_ref()
                    .map(|m| m.results.clone())
                    .unwrap_or_default(),
                hash,
                committed_hash,
                committed: state,
                problems,
                needs: f
                    .manifest
                    .as_ref()
                    .map(|m| m.needs.clone())
                    .unwrap_or_default(),
                secrets: f
                    .manifest
                    .as_ref()
                    .map(|m| m.secrets.clone())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// A file's exact bytes at a commit (`git show <commit>:<path>`).
fn show_raw(top: &Path, spec: &str) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .current_dir(top)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["show", spec])
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// What a project script reads on stdin (docs/scripts.md). Only these
/// fields are promised; EO Mini's own scripts read a larger input.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Input {
    /// The script's name.
    pub script: String,
    /// The pipeline step that runs it.
    pub step: String,
    pub item: InputItem,
    /// The repository's main checkout.
    pub repo: PathBuf,
    /// The item's worktree, once the `worktree` step made it.
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub base_branch: String,
    /// The base branch commit the item's branch started from.
    pub base_commit: Option<String>,
    /// The newest commit EO Mini's checks passed on.
    pub last_verified_commit: Option<String>,
    /// The newest commit EO Mini pushed.
    pub pushed_commit: Option<String>,
    /// `owner/name` when the repository is on GitHub.
    pub github_repo: Option<String>,
    /// The forge the repository's pull requests go to: `kind` (`github`
    /// or `gitlab`), `host` and `repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<crate::shipped::forge::Remote>,
    pub pr: Option<InputPr>,
    /// For a watch script: the `state` it answered last time, else null.
    #[serde(default)]
    pub state: serde_json::Value,
    /// The secrets the manifest declares, added as the job starts; never
    /// stored with the job.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputItem {
    pub key: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputPr {
    pub number: i64,
    pub url: Option<String>,
    pub state: Option<String>,
}

/// Writes the kept program to `<data>/scripts/<hash>/<program>`, readable and
/// runnable only by this account, and returns its path. An existing copy is
/// reused only when its content matches.
pub fn materialize(data_dir: &Path, kept: &Kept) -> Result<PathBuf> {
    if hash(&kept.manifest, &kept.program, &kept.content) != kept.hash {
        bail!("the item's copy of the script doesn't match its recorded hash");
    }
    let dir = data_dir.join(DIR).join(&kept.hash);
    crate::paths::ensure_private_dir(&data_dir.join(DIR))?;
    crate::paths::ensure_private_dir(&dir)?;
    let path = dir.join(&kept.program);
    if fs::read(&path).ok().as_deref() != Some(kept.content.as_bytes()) {
        crate::paths::write_atomic(&path, &kept.content)
            .with_context(|| format!("can't write {}", path.display()))?;
    }
    crate::paths::make_private(&path, 0o700)
        .with_context(|| format!("can't make {} runnable", path.display()))?;
    Ok(path)
}

/// A command that runs the program at `path`. On Unix it runs directly, by
/// its `#!` line; on Windows through Git for Windows' `sh`, which reads the
/// `#!` line the same way.
pub fn command(path: &Path) -> Result<Command> {
    #[cfg(windows)]
    {
        let mut c = Command::new(crate::shell::sh()?);
        c.arg("-c").arg("exec \"$0\"");
        crate::shell::arg(&mut c, &path.to_string_lossy().replace('\\', "/"));
        Ok(c)
    }
    #[cfg(not(windows))]
    {
        Ok(Command::new(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(src: &str) -> Manifest {
        Manifest::parse(src).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_program_runs_whatever_its_folder_is_called() {
        for folder in ["plain", "two words", "o'hara[1]", "o'hara [1]"] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join(folder);
            fs::create_dir(&dir).unwrap();
            let program = dir.join("lint");
            fs::write(&program, "#!/bin/sh\necho it ran\n").unwrap();
            let out = command(&program).unwrap().output().unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "it ran\n",
                "in {folder:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn a_good_manifest_has_no_problems() {
        let man = m(
            "summary: lint\nresults: [clean, dirty]\ntime_limit: 5m\nsecrets: [NPM_TOKEN]\nneeds: [jq]\n",
        );
        assert!(check("lint", &man, Some(b"#!/bin/sh\necho\n")).is_empty());
        assert_eq!(man.time_limit_secs(), 300);
        assert_eq!(man.used_as, ScriptUse::Step);
        assert_eq!(man.answers(), vec!["clean", "dirty", "failed"]);
    }

    #[test]
    fn problems_have_codes() {
        let codes = |man: &Manifest, prog: Option<&[u8]>| -> Vec<&'static str> {
            check("lint", man, prog)
                .into_iter()
                .map(|p| p.code)
                .collect()
        };
        assert!(codes(&m("results: [ok]"), None).contains(&"script-program"));
        assert!(codes(&m("results: [ok]"), Some(b"echo hi")).contains(&"script-program"));
        assert!(codes(&m("results: [ok]"), Some(b"#!/bin/sh\r\n")).contains(&"script-program"));
        assert!(
            codes(&m("results: [ok]\nprogram: ../x"), Some(b"#!/bin/sh\n"))
                .contains(&"script-program")
        );
        assert!(codes(&m("results: []"), Some(b"#!/bin/sh\n")).contains(&"script-results"));
        assert!(codes(&m("results: [failed]"), Some(b"#!/bin/sh\n")).contains(&"reserved-result"));
        assert!(codes(&m("results: [Ok]"), Some(b"#!/bin/sh\n")).contains(&"bad-result-name"));
        assert!(
            codes(
                &m("results: [ok]\noutside_text_results: [x]"),
                Some(b"#!/bin/sh\n")
            )
            .contains(&"script-outside-text")
        );
        assert!(
            codes(&m("results: [ok]\ntime_limit: 7h"), Some(b"#!/bin/sh\n"))
                .contains(&"bad-duration")
        );
        assert!(
            codes(&m("results: [ok]\nsecrets: [token]"), Some(b"#!/bin/sh\n"))
                .contains(&"script-secret")
        );
        assert!(
            codes(&m("results: [ok]\nneeds: [/bin/jq]"), Some(b"#!/bin/sh\n"))
                .contains(&"script-needs")
        );
        assert!(
            check("Bad", &m("results: [ok]"), Some(b"#!/bin/sh\n"))
                .iter()
                .any(|p| p.code == "script-name")
        );
        assert!(Manifest::parse("results: [ok]\napproved: true").is_err());
    }

    #[test]
    fn the_hash_covers_manifest_program_name_and_text() {
        let a = Kept::new(
            "results: [ok]\n".into(),
            "lint".into(),
            "#!/bin/sh\n".into(),
        );
        let b = Kept::new(
            "results: [ok]\n".into(),
            "lint".into(),
            "#!/bin/sh\necho\n".into(),
        );
        let c = Kept::new(
            "results: [ok]\n".into(),
            "lint2".into(),
            "#!/bin/sh\n".into(),
        );
        assert_ne!(a.hash, b.hash);
        assert_ne!(a.hash, c.hash);
        assert_eq!(a.short_hash().len(), 12);
    }
}
