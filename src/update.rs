//! `eom self-update` and `eom uninstall` (plan §14).
//!
//! A release is a tarball per target, `eom-<target>.tar.gz` (a zip,
//! `eom-<target>.zip`, for Windows), with a `.sha256` file beside it, attached
//! to a GitHub release. `gh release download` fetches them, which works while
//! the repository is private. Each holds `eom` and the tray, `eom-tray`,
//! which `crate::tray` puts in place of the one beside `eom`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::commands::MigrateLine;
use crate::paths;
use crate::proc;
use crate::store::{self, Store};
use crate::tray::{self, TrayReport};

/// Where releases come from. `EOM_RELEASE_REPO` overrides it, for forks.
pub const REPO: &str = "rockarxiv/eo-mini";

fn repo() -> String {
    std::env::var("EOM_RELEASE_REPO")
        .ok()
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| REPO.to_string())
}

/// The release target this binary was built for, if releases cover it.
pub fn target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        Some("x86_64-pc-windows-msvc")
    } else {
        None
    }
}

/// The release file for a target: a zip for Windows, a tarball elsewhere.
pub fn asset_name(target: &str) -> String {
    if target.contains("windows") {
        format!("eom-{target}.zip")
    } else {
        format!("eom-{target}.tar.gz")
    }
}

/// The binary's file name in a release: `eom`, or `eom.exe` on Windows.
pub const BINARY_NAME: &str = if cfg!(windows) { "eom.exe" } else { "eom" };

/// The installed binary: the one `eom install` recorded, else this one.
pub fn installed_binary() -> Result<PathBuf> {
    if let Some(p) = paths::recorded_binary()?
        && p.is_file()
    {
        return Ok(p);
    }
    let exe = std::env::current_exe().context("can't tell where this eom binary is")?;
    Ok(crate::paths::canonical(&exe).unwrap_or(exe))
}

/// The SHA-256 of a file, as lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Checks `file` against a `shasum -a 256` line in `sums`.
fn verify_checksum(file: &Path, sums: &Path) -> Result<()> {
    let text =
        fs::read_to_string(sums).with_context(|| format!("can't read {}", sums.display()))?;
    let want = text
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow!("{} is empty", sums.display()))?
        .to_ascii_lowercase();
    let got = sha256_file(file)?;
    if want != got {
        bail!(
            "the checksum of {} doesn't match {} (expected {want}, got {got}); nothing was changed",
            file.display(),
            sums.display()
        );
    }
    Ok(())
}

fn gh(args: &[&str]) -> Result<String> {
    let out = Command::new("gh").args(args).output().map_err(|e| {
        anyhow!("can't run gh ({e}); install the GitHub CLI and run `gh auth login`")
    })?;
    if !out.status.success() {
        bail!(
            "gh {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The newest release's tag.
pub fn latest_tag() -> Result<String> {
    gh(&[
        "api",
        &format!("repos/{}/releases/latest", repo()),
        "--jq",
        ".tag_name",
    ])
    .map_err(no_release)
}

/// GitHub answers 404 for `releases/latest` when nothing is published yet;
/// say that plainly instead of passing on `gh`'s words.
fn no_release(err: anyhow::Error) -> anyhow::Error {
    let text = format!("{err:#}");
    if text.contains("404") || text.contains("Not Found") {
        anyhow!(
            "{} has no published release yet, so there's nothing to update to; \
             build eom from source (see INSTALL.md)",
            repo()
        )
    } else {
        err
    }
}

/// What `eom --version` of another binary says.
#[derive(Debug, Clone, Serialize)]
pub struct BinaryVersion {
    pub version: String,
    pub contract: u32,
    pub schema: u32,
}

fn version_of(bin: &Path) -> Result<BinaryVersion> {
    let out = Command::new(bin)
        .arg("--version")
        .env_remove(crate::contract::CONTRACT_ENV)
        .output()
        .with_context(|| format!("can't run {}", bin.display()))?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    parse_version_line(&line)
        .ok_or_else(|| anyhow!("{} doesn't look like eom: it says {line:?}", bin.display()))
}

/// Parses "eom 0.1.0 (contract 1, schema 2)".
pub fn parse_version_line(line: &str) -> Option<BinaryVersion> {
    let rest = line.strip_prefix("eom ")?;
    let (version, rest) = rest.split_once(" (contract ")?;
    let (contract, rest) = rest.split_once(", schema ")?;
    let schema = rest.strip_suffix(')')?;
    Some(BinaryVersion {
        version: version.to_string(),
        contract: contract.parse().ok()?,
        schema: schema.parse().ok()?,
    })
}

/// The shipped scripts another binary carries, as `name@version`.
fn scripts_of(bin: &Path) -> Option<BTreeSet<String>> {
    let out = Command::new(bin)
        .arg("shipped-scripts")
        .env_remove(crate::contract::CONTRACT_ENV)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
    )
}

/// The shipped scripts this binary carries, as `name@version`.
pub fn shipped_scripts() -> Vec<String> {
    crate::shipped::RUNNABLE
        .iter()
        .map(|(n, v)| format!("{n}@{v}"))
        .collect()
}

/// The shipped scripts each open item may still run, from its rules and its
/// queued or running jobs. Every item that reaches an agent step runs `verify@1`.
fn scripts_in_flight(store: &Store) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let conn = store.conn();
    let mut stmt = conn.prepare(
        "SELECT i.key, COALESCE(s.content, '') FROM items i LEFT JOIN snapshots s ON s.id = i.snapshot_id
         WHERE i.state IN ('open', 'blocked')",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (key, content) in rows {
        let set = out.entry(key).or_default();
        set.extend(script_refs(&content));
        set.insert("verify@1".to_string());
    }
    let mut stmt = conn.prepare(
        "SELECT i.key, j.spec FROM jobs j JOIN items i ON i.id = j.item_id
         WHERE j.state IN ('queued', 'running')",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (key, spec) in rows {
        let spec: serde_json::Value = serde_json::from_str(&spec).unwrap_or_default();
        if let (Some(s), Some(v)) = (spec["script"].as_str(), spec["version"].as_u64()) {
            out.entry(key).or_default().insert(format!("{s}@{v}"));
        }
    }
    Ok(out)
}

/// Every `eom:<name>@<version>` in a text.
fn script_refs(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (i, _) in text.match_indices("eom:") {
        let rest = &text[i + 4..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        let after = &rest[name.len()..];
        if name.is_empty() || !after.starts_with('@') {
            continue;
        }
        let version: String = after[1..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if !version.is_empty() {
            out.insert(format!("{name}@{version}"));
        }
    }
    out
}

/// `eom mcp` and `eom wait` processes other than this one: they keep running
/// the old binary until their session restarts.
fn running_eom_processes() -> Vec<String> {
    // Windows doesn't show another process's arguments, so every other eom counts.
    if cfg!(windows) {
        return proc::other_eom_processes()
            .into_iter()
            .map(|pid| format!("eom ({pid})"))
            .collect();
    }
    let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,args="]).output() else {
        return Vec::new();
    };
    let me = proc::me().to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let pid = parts.next()?;
            let prog = parts.next()?;
            let sub = parts.next()?;
            let is_eom = Path::new(prog).file_name().is_some_and(|n| n == "eom");
            (is_eom && pid != me && (sub == "mcp" || sub == "wait"))
                .then(|| format!("eom {sub} ({pid})"))
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct UpdateOpts {
    /// A release tag, like v0.2.0. The newest release when empty.
    pub version: Option<String>,
    /// A local release tarball (with its `.sha256` beside it), in place of a download.
    pub from: Option<PathBuf>,
    /// Only say whether there is a newer release.
    pub check: bool,
    /// Install even when the release is the one installed, or lacks a script
    /// version an item in flight uses.
    pub force: bool,
}

#[derive(Debug, Serialize)]
pub struct UpdateReport {
    pub binary: PathBuf,
    pub from: String,
    /// The release looked at: a tag, or the tarball given.
    pub release: String,
    pub to: Option<BinaryVersion>,
    pub updated: bool,
    pub message: String,
    pub migrated: Vec<MigrateLine>,
    /// Items whose script versions the new binary lacks (installed with --force).
    pub items_at_risk: Vec<String>,
    pub running: Vec<String>,
    /// What happened to the tray beside eom. None when there is none, or it
    /// had nothing to do.
    pub tray: Option<TrayReport>,
}

// Explicit tags can also select an older release. Only an exact match skips
// installation. The dev marker is distinct even from a v0.0.0 release.
fn update_available(current: &str, tag: &str) -> bool {
    tag.strip_prefix('v').unwrap_or(tag) != current
}

pub fn self_update(opts: &UpdateOpts) -> Result<UpdateReport> {
    let binary = installed_binary()?;
    let current = crate::VERSION.to_string();
    let mut report = UpdateReport {
        binary: binary.clone(),
        from: current.clone(),
        release: String::new(),
        to: None,
        updated: false,
        message: String::new(),
        migrated: Vec::new(),
        items_at_risk: Vec::new(),
        running: Vec::new(),
        tray: None,
    };
    let tray = tray::beside(&binary);
    // The download folder goes when this returns, whether the update
    // worked or not.
    let work_dir = TempDir(tempfile_dir()?);
    let work = &work_dir.0;
    let (tarball, sums) = if let Some(from) = &opts.from {
        report.release = from.display().to_string();
        let sums = PathBuf::from(format!("{}.sha256", from.display()));
        if !sums.is_file() {
            bail!(
                "{} needs its checksum file {} beside it",
                from.display(),
                sums.display()
            );
        }
        (from.clone(), sums)
    } else {
        let target = target().ok_or_else(|| {
            anyhow!(
                "there's no release build for this machine; build eom from source (see INSTALL.md)"
            )
        })?;
        let tag = match &opts.version {
            Some(v) if v.starts_with('v') => v.clone(),
            Some(v) => format!("v{v}"),
            None => latest_tag()?,
        };
        report.release = tag.clone();
        let newer = update_available(&current, &tag);
        // An eom from before the releases carried the tray leaves it as it
        // was, and so does an update that couldn't finish it. Running the
        // update again then brings the tray up to eom's version.
        let behind = tray
            .as_ref()
            .filter(|t| !newer && tray::version_of(t).ok().as_ref() != Some(&current));
        if opts.check {
            report.message = if newer {
                format!(
                    "{tag} is available; this is {current}. Run `eom self-update` to install it."
                )
            } else if behind.is_some() {
                format!(
                    "eom {current} is the newest release, but the tray is another version. Run `eom self-update` to update it."
                )
            } else {
                format!("eom {current} is the newest release.")
            };
            return Ok(report);
        }
        if !newer && !opts.force {
            report.message = format!("eom {current} is already the newest release.");
            if let Some(t) = behind {
                let (tarball, sums) = download(target, &tag, work)?;
                report.tray = Some(tray::update(t, &unpack(&tarball, &sums, work)?));
            }
            return Ok(report);
        }
        download(target, &tag, work)?
    };
    let unpacked = unpack(&tarball, &sums, work)?;
    let new = find_file(&unpacked, BINARY_NAME)
        .ok_or_else(|| anyhow!("{} has no eom binary in it", tarball.display()))?;
    paths::make_private(&new, 0o755)?;
    let to = version_of(&new)?;

    // A release that drops a script version an item in flight uses would
    // strand that item (plan §12).
    if let Some(theirs) = scripts_of(&new) {
        for path in store::all_store_paths()? {
            let Ok(s) = Store::open_read_only(&path) else {
                continue;
            };
            if s.ensure_usable().is_err() && s.schema_version().unwrap_or(0) == 0 {
                continue;
            }
            for (key, used) in scripts_in_flight(&s).unwrap_or_default() {
                let missing: Vec<_> = used.difference(&theirs).cloned().collect();
                if !missing.is_empty() {
                    report
                        .items_at_risk
                        .push(format!("{key} (uses {})", missing.join(", ")));
                }
            }
        }
    }
    if !report.items_at_risk.is_empty() && !opts.force {
        bail!(
            "eom {} drops script versions that items in flight use: {}. Finish or cancel them first, or pass --force: they then stop at that step, and the pipeline's failure route sends them to the person",
            to.version,
            report.items_at_risk.join("; ")
        );
    }

    swap(&stage(&new, &binary)?, &binary)?;

    // The new binary records itself and migrates every store.
    let out = Command::new(&binary)
        .args(["install", "--json"])
        .env_remove(crate::contract::CONTRACT_ENV)
        .output()
        .with_context(|| format!("can't run {}", binary.display()))?;
    if !out.status.success() {
        bail!(
            "the new eom is in place but `eom install` failed: {}. Run `eom install` yourself",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let installed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    report.migrated = serde_json::from_value(installed["migrated"].clone()).unwrap_or_default();
    report.running = running_eom_processes();
    report.updated = true;
    report.message = format!("Updated eom {current} to {}.", to.version);
    report.to = Some(to);
    // Last, so that whatever happens to the tray, eom itself is updated.
    report.tray = tray.map(|t| tray::update(&t, &unpacked));
    Ok(report)
}

/// Downloads a release's archive for `target` and its checksum file.
fn download(target: &str, tag: &str, work: &Path) -> Result<(PathBuf, PathBuf)> {
    let name = asset_name(target);
    let sums = format!("{name}.sha256");
    gh(&[
        "release",
        "download",
        tag,
        "--repo",
        &repo(),
        "--pattern",
        &name,
        "--pattern",
        &sums,
        "--dir",
        &work.to_string_lossy(),
    ])?;
    Ok((work.join(&name), work.join(&sums)))
}

/// Checks a release's archive against its checksum and unpacks it in `work`.
fn unpack(tarball: &Path, sums: &Path, work: &Path) -> Result<PathBuf> {
    verify_checksum(tarball, sums)?;
    let unpacked = work.join("unpacked");
    fs::create_dir_all(&unpacked)?;
    let status = Command::new(tar())
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&unpacked)
        .status()
        .context("can't run tar")?;
    if !status.success() {
        bail!("can't unpack {}", tarball.display());
    }
    Ok(unpacked)
}

/// Copies `new` into the folder of `installed`, for [`swap`].
pub(crate) fn stage(new: &Path, installed: &Path) -> Result<PathBuf> {
    let staged = own_name(installed, "new")?;
    fs::copy(new, &staged).with_context(|| format!("can't write {}", staged.display()))?;
    paths::make_private(&staged, 0o755)?;
    Ok(staged)
}

/// Puts the `staged` binary in place of the `installed` one in one rename, so
/// nothing ever sees half a file.
pub(crate) fn swap(staged: &Path, installed: &Path) -> Result<()> {
    // Windows won't replace a program that is running, but it lets one be
    // renamed: the old binary moves aside first, and is deleted by a later
    // update or install once nothing runs it.
    #[cfg(windows)]
    let aside = {
        if let Some(dir) = installed.parent() {
            remove_old_binaries(dir);
        }
        let aside = own_name(installed, "old")?;
        if installed.exists()
            && let Err(e) = fs::rename(installed, &aside)
        {
            let _ = fs::remove_file(staged);
            return Err(e).with_context(|| {
                format!("can't move {} aside to replace it", installed.display())
            });
        }
        aside
    };
    if let Err(e) = fs::rename(staged, installed) {
        let _ = fs::remove_file(staged);
        #[cfg(windows)]
        let _ = fs::rename(&aside, installed);
        return Err(e).with_context(|| format!("can't replace {}", installed.display()));
    }
    #[cfg(windows)]
    let _ = fs::remove_file(&aside);
    Ok(())
}

/// A name of this update's own in the folder of `installed`, like
/// `.eom-old-eom-tray-812` ([`remove_old_binaries`] knows its start).
fn own_name(installed: &Path, what: &str) -> Result<PathBuf> {
    let name = installed.file_stem().unwrap_or_default().to_string_lossy();
    let dir = installed
        .parent()
        .ok_or_else(|| anyhow!("{} has no folder", installed.display()))?;
    Ok(dir.join(format!(".eom-{what}-{name}-{}", proc::me())))
}

/// A folder of EO Mini's own that is removed, with everything in it, when
/// this is dropped.
pub(crate) struct TempDir(pub PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The `tar` that unpacks a release. On Windows that's the one Windows ships
/// (bsdtar, which also reads zips), not Git Bash's GNU tar, which reads
/// `C:\...` as a remote host.
fn tar() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let p = PathBuf::from(root).join("System32").join("tar.exe");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("tar")
}

/// Deletes binaries earlier Windows updates moved aside, where nothing runs them now.
pub fn remove_old_binaries(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with(".eom-old-") {
            let _ = fs::remove_file(e.path());
        }
    }
}

fn tempfile_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "eom-update-{}-{}",
        proc::me(),
        crate::ids::random_id("", 6)
    ));
    fs::create_dir_all(&dir).with_context(|| format!("can't create {}", dir.display()))?;
    Ok(dir)
}

/// The first file called `name` in a folder or the folders in it.
pub(crate) fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(b) = find_file(&p, name) {
                return Some(b);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

// ---------------------------------------------------------------- uninstall

#[derive(Debug, Serialize)]
pub struct UninstallReport {
    /// False for a dry run: nothing was removed.
    pub done: bool,
    pub binary: Option<PathBuf>,
    pub binary_removed: bool,
    pub record: PathBuf,
    pub record_removed: bool,
    /// Kept: the person decides whether to delete it.
    pub data_dir: PathBuf,
    pub projects: usize,
    pub open_items: Vec<String>,
    pub running: Vec<String>,
    /// What the person still does by hand.
    pub next_steps: Vec<String>,
}

pub fn uninstall(yes: bool, keep_binary: bool) -> Result<UninstallReport> {
    let record = paths::config_dir()?.join(paths::BINARY_PATH_FILE);
    let binary = paths::recorded_binary()?.filter(|p| p.is_file());
    let data_dir = paths::data_dir()?;
    let stores = store::all_store_paths()?;
    let mut open_items = Vec::new();
    for path in &stores {
        if let Ok(s) = Store::open_read_only(path)
            && s.ensure_usable().is_ok()
            && let Ok(items) = s.open_items()
        {
            let project = s.meta("project_id").ok().flatten().unwrap_or_default();
            for i in items {
                open_items.push(if project.is_empty() {
                    i.key
                } else {
                    format!("{} ({project})", i.key)
                });
            }
        }
    }
    let mut r = UninstallReport {
        done: yes,
        binary: binary.clone(),
        binary_removed: false,
        record: record.clone(),
        record_removed: false,
        data_dir: data_dir.clone(),
        projects: stores.len(),
        open_items,
        running: running_eom_processes(),
        next_steps: vec![
            format!(
                "Remove the Claude Code plugin: `claude plugin uninstall {}@{}`, then `claude plugin marketplace remove {}`.",
                crate::claude::PLUGIN,
                crate::claude::MARKETPLACE,
                crate::claude::MARKETPLACE
            ),
            format!(
                "If Codex has EO Mini's plugin: `codex plugin remove {}@{}`, then `codex plugin marketplace remove {}`, and delete eom_implementer.toml, eom_reviewer.toml and eom_planner.toml from {}.",
                crate::codex::PLUGIN,
                crate::codex::MARKETPLACE,
                crate::codex::MARKETPLACE,
                crate::codex::user_agents_dir().display()
            ),
            "In each repository: delete `.eom/` (the item worktrees) and run `git worktree prune`; remove the `/.eom/` line from `.git/info/exclude` and EO Mini's rules from `.claude/settings.local.json`. `eom/` is committed and stays unless you remove it.".to_string(),
            format!(
                "EO Mini's data (the project stores and job logs) is in {}. Delete it only if the person says so; archived work stays in each repository under refs/eom/archive/.",
                data_dir.display()
            ),
        ],
    };
    if !yes {
        return Ok(r);
    }
    if record.exists() {
        fs::remove_file(&record).with_context(|| format!("can't remove {}", record.display()))?;
        r.record_removed = true;
    }
    if let Some(b) = &binary
        && !keep_binary
    {
        match fs::remove_file(b) {
            Ok(()) => r.binary_removed = true,
            // Windows won't delete a program that is running; it can be moved aside.
            #[cfg(windows)]
            Err(_) if b.parent().is_some() => {
                let aside = b
                    .parent()
                    .expect("checked above")
                    .join(format!(".eom-old-{}", proc::me()));
                fs::rename(b, &aside).with_context(|| format!("can't remove {}", b.display()))?;
                r.binary_removed = true;
                r.next_steps.push(format!(
                    "Delete {} once no eom is running; Windows doesn't delete a program while it runs.",
                    aside.display()
                ));
            }
            Err(e) => {
                return Err(e).with_context(|| format!("can't remove {}", b.display()));
            }
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_missing_release_is_said_plainly() {
        let err = super::no_release(anyhow::anyhow!("gh: Not Found (HTTP 404)"));
        assert!(
            format!("{err}").contains("no published release yet"),
            "{err}"
        );
        let other = super::no_release(anyhow::anyhow!("gh: rate limited"));
        assert_eq!(format!("{other}"), "gh: rate limited");
    }

    use super::*;

    #[test]
    fn the_download_folder_goes_whether_the_update_works_or_not() {
        let dir = tempfile_dir().unwrap();
        fs::write(dir.join("eom.tar.gz"), "x").unwrap();
        drop(TempDir(dir.clone()));
        assert!(!dir.exists());

        // A failing update returns early with `?`, or panics: the folder goes too.
        let dir = tempfile_dir().unwrap();
        let failing = |d: &Path| -> Result<()> {
            let _work = TempDir(d.to_path_buf());
            fs::create_dir_all(d.join("unpacked"))?;
            bail!("can't unpack")
        };
        assert!(failing(&dir).is_err());
        assert!(!dir.exists());
        let dir = tempfile_dir().unwrap();
        let d = dir.clone();
        let panicked = std::panic::catch_unwind(move || {
            let _work = TempDir(d);
            panic!("the update broke");
        });
        assert!(panicked.is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn dev_build_updates_to_every_release() {
        let dev = parse_version_line("eom 0.0.0-dev (contract 2, schema 10)").unwrap();
        assert_eq!(
            (dev.version.as_str(), dev.contract, dev.schema),
            ("0.0.0-dev", 2, 10)
        );
        assert!(update_available(&dev.version, "v0.0.0"));
        assert!(update_available(&dev.version, "v0.1.0"));
        assert!(!update_available("0.1.0", "v0.1.0"));
        assert!(update_available("0.1.0", "v0.2.0"));
    }

    #[test]
    fn version_lines_and_script_references() {
        let v = parse_version_line("eom 0.2.0 (contract 1, schema 3)").unwrap();
        assert_eq!((v.version.as_str(), v.contract, v.schema), ("0.2.0", 1, 3));
        assert!(parse_version_line("git version 2.40").is_none());
        let refs =
            script_refs("run: eom:worktree@1\n cleanup: x\nrun: eom:watch-pr@12 and eom:nope");
        assert_eq!(
            refs.into_iter().collect::<Vec<_>>(),
            vec!["watch-pr@12", "worktree@1"]
        );
        assert!(target().is_some() || cfg!(not(any(target_os = "macos", target_os = "linux"))));
    }
}
