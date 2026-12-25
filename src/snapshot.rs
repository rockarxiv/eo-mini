//! The rules an item runs on (plan §4, §7).
//!
//! When an item is created, EO Mini copies its rules (`project.yaml`, the
//! pipelines, the actions, the manifests of the shipped scripts it uses, and
//! the custom scripts it runs, programs included)
//! from the committed `eom/` at the base branch commit its worktree starts
//! from. Before `eom/` is first committed, it takes them from the working tree
//! and says so, unless the repository keeps `eom/` out of git on purpose
//! (ignored and untracked), where the working tree is always the source. The item keeps that copy however `eom/` changes afterwards.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::actions::Action;
use crate::git::Repo;
use crate::ids;
use crate::pipeline::Pipeline;
use crate::project::ProjectConfig;
use crate::scripts::{self, ScriptRef};

/// Where a snapshot's files came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The committed `eom/` at the base commit.
    Commit,
    /// The working tree, because `eom/` wasn't committed at the base commit yet.
    WorkingTree,
    /// The shipped pipelines and actions, with the settings the registry
    /// holds, for a repository with no `eom/` (phase 6).
    Shipped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub source: Source,
    pub base_commit: Option<String>,
    pub project_yaml: String,
    /// File stem → text.
    pub pipelines: BTreeMap<String, String>,
    pub actions: BTreeMap<String, String>,
    /// The project's own worker roles (`eom/roles/`). Left out when there
    /// are none, so a snapshot without them reads as it always did.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, String>,
    /// `name@version` → SHA-256 of the manifest built into this binary.
    #[serde(default)]
    pub scripts: BTreeMap<String, String>,
    /// The project's own scripts the item's pipeline runs, with their
    /// programs, as committed at the base commit (plan §10).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_scripts: BTreeMap<String, crate::custom::Kept>,
    /// `eom/allowed-findings.yaml`, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_findings: Option<String>,
}

impl Rules {
    pub fn config(&self) -> Result<ProjectConfig> {
        ProjectConfig::parse(&self.project_yaml).context("the item's project.yaml can't be read")
    }

    pub fn pipeline(&self, name: &str) -> Result<Pipeline> {
        let src = self
            .pipelines
            .get(name)
            .ok_or_else(|| anyhow!("there's no pipeline `{name}` in eom/pipelines/"))?;
        Pipeline::parse(src).with_context(|| format!("eom/pipelines/{name}.yaml can't be read"))
    }

    /// The shipped actions, overridden by the project's.
    pub fn actions(&self) -> BTreeMap<String, Action> {
        let mut out = crate::actions::builtin();
        for (name, src) in &self.actions {
            if let Ok(a) = Action::parse(src) {
                out.insert(name.clone(), a);
            }
        }
        out
    }

    /// The project's own roles that read and have no problems.
    pub fn roles(&self) -> crate::roles::Roles {
        crate::roles::usable(&self.roles)
    }

    /// The fingerprints `eom/allowed-findings.yaml` allows for every item.
    pub fn allowed_fingerprints(&self) -> Vec<String> {
        self.allowed_findings
            .as_deref()
            .and_then(|s| crate::scan::AllowedFindings::parse(s).ok())
            .map(|a| a.fingerprints())
            .unwrap_or_default()
    }

    /// The custom scripts' manifests, by name, for checking pipelines.
    pub fn custom_manifests(&self) -> BTreeMap<String, crate::custom::Manifest> {
        self.custom_scripts
            .iter()
            .filter_map(|(n, k)| k.parsed().ok().map(|m| (n.clone(), m)))
            .collect()
    }

    /// Records the manifests of the shipped scripts `pipeline` uses, and
    /// keeps only the custom scripts it uses.
    pub fn record_scripts(&mut self, pipeline: &Pipeline) {
        let mut runs: Vec<(String, u32)> = Vec::new();
        let mut custom: Vec<String> = Vec::new();
        for s in &pipeline.steps {
            match s.run.as_deref().map(scripts::parse_run) {
                Some(Ok(ScriptRef::Shipped { name, version })) => runs.push((name, version)),
                Some(Ok(ScriptRef::Custom(name))) => custom.push(name),
                _ => {}
            }
            if s.cleanup.as_ref().is_some_and(|c| !c.is_empty()) {
                runs.push(("cleanup".into(), 1));
            }
        }
        self.custom_scripts.retain(|name, _| custom.contains(name));
        for (name, version) in runs {
            if let Some(m) = scripts::shipped(&name, version) {
                let json = serde_json::to_string(m).unwrap_or_default();
                self.scripts
                    .insert(format!("{name}@{version}"), hex(&Sha256::digest(json)));
            }
        }
    }

    fn content(&self) -> String {
        serde_json::to_string(self).expect("serializing a snapshot")
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads the rules from `eom/` at `commit`, or from the working tree when
/// `eom/project.yaml` isn't in that commit.
pub fn take(repo: &Repo, eom_dir: &Path, commit: Option<&str>) -> Result<Rules> {
    let top = repo.main_toplevel.clone().unwrap_or(repo.toplevel.clone());
    let rel = eom_dir
        .strip_prefix(&top)
        .or_else(|_| eom_dir.strip_prefix(&repo.toplevel))
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| crate::project::EOM_DIR.to_string());

    if let Some(c) = commit
        && let Some(project_yaml) = committed_settings(&top, &rel, c)
    {
        let mut rules = Rules {
            source: Source::Commit,
            base_commit: Some(c.to_string()),
            project_yaml,
            pipelines: BTreeMap::new(),
            actions: BTreeMap::new(),
            roles: BTreeMap::new(),
            scripts: BTreeMap::new(),
            custom_scripts: crate::custom::at_commit(&top, &rel, c),
            allowed_findings: crate::git::try_run(
                &top,
                &[
                    "show",
                    &format!("{c}:{rel}/{}", crate::scan::ALLOWED_FINDINGS_FILE),
                ],
            ),
        };
        for (sub, map) in [
            ("pipelines", &mut rules.pipelines),
            ("actions", &mut rules.actions),
            (crate::roles::DIR, &mut rules.roles),
        ] {
            let listing = crate::git::try_run(
                &top,
                &["ls-tree", "--name-only", &format!("{c}:{rel}/{sub}")],
            )
            .unwrap_or_default();
            for name in listing.lines() {
                let Some(stem) = name
                    .strip_suffix(".yaml")
                    .or_else(|| name.strip_suffix(".yml"))
                else {
                    continue;
                };
                let text = crate::git::run(&top, &["show", &format!("{c}:{rel}/{sub}/{name}")])?;
                map.insert(stem.to_string(), text);
            }
        }
        return Ok(rules);
    }

    let settings = crate::project::SETTINGS_FILES
        .iter()
        .map(|f| eom_dir.join(f))
        .find(|p| p.is_file())
        .unwrap_or_else(|| eom_dir.join("project.yaml"));
    let project_yaml = fs::read_to_string(&settings)
        .with_context(|| format!("can't read {}", settings.display()))?;
    let mut rules = Rules {
        source: Source::WorkingTree,
        base_commit: commit.map(str::to_string),
        project_yaml,
        pipelines: BTreeMap::new(),
        actions: BTreeMap::new(),
        roles: BTreeMap::new(),
        scripts: BTreeMap::new(),
        custom_scripts: crate::custom::in_tree(eom_dir),
        allowed_findings: fs::read_to_string(eom_dir.join(crate::scan::ALLOWED_FINDINGS_FILE)).ok(),
    };
    for (sub, map) in [
        ("pipelines", &mut rules.pipelines),
        ("actions", &mut rules.actions),
        (crate::roles::DIR, &mut rules.roles),
    ] {
        let Ok(rd) = fs::read_dir(eom_dir.join(sub)) else {
            continue;
        };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if !matches!(p.extension().and_then(|x| x.to_str()), Some("yaml" | "yml")) {
                continue;
            }
            let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            map.insert(stem, fs::read_to_string(&p)?);
        }
    }
    Ok(rules)
}

/// The settings file committed under `rel` at commit `c`: `repo.yaml`, or
/// `project.yaml` before phase 6.
fn committed_settings(top: &Path, rel: &str, c: &str) -> Option<String> {
    crate::project::SETTINGS_FILES
        .iter()
        .find_map(|f| crate::git::try_run(top, &["show", &format!("{c}:{rel}/{f}")]))
}

/// Whether an item started from `commit` runs the shipped pipelines on the
/// registry's settings: no settings file under `eom/`, in the working tree
/// or in that commit.
pub fn runs_shipped(ctx: &crate::repos::RepoCtx, commit: Option<&str>) -> bool {
    !ctx.has_eom
        && !commit
            .is_some_and(|c| committed_settings(&ctx.top(), crate::project::EOM_DIR, c).is_some())
}

/// Reads an item's rules from its repository (plan §3): its committed
/// `eom/` at `commit`, else its working tree, else, for a repository with no
/// `eom/` at all, the shipped pipelines and actions with the settings the
/// registry holds.
pub fn take_for(ctx: &crate::repos::RepoCtx, commit: Option<&str>) -> Result<Rules> {
    if !runs_shipped(ctx, commit) {
        return take(&ctx.repo, &ctx.eom_dir, commit);
    }
    let delivery = if ctx.approve_push() {
        crate::templates::delivery_with_approve_push()
    } else {
        crate::templates::DELIVERY.to_string()
    };
    let mut pipelines = BTreeMap::new();
    pipelines.insert("delivery".to_string(), delivery);
    let actions = crate::templates::INIT_ACTIONS
        .iter()
        .map(|(n, src)| (n.trim_end_matches(".yaml").to_string(), src.to_string()))
        .collect();
    Ok(Rules {
        source: Source::Shipped,
        base_commit: commit.map(str::to_string),
        project_yaml: serde_yaml_ng::to_string(&ctx.config)
            .context("can't write the repository's settings")?,
        pipelines,
        actions,
        roles: BTreeMap::new(),
        scripts: BTreeMap::new(),
        custom_scripts: BTreeMap::new(),
        allowed_findings: None,
    })
}

/// Stores a snapshot, once per distinct content, and returns its id.
pub fn save(conn: &Connection, rules: &Rules) -> Result<i64> {
    let content = rules.content();
    let hash = hex(&Sha256::digest(content.as_bytes()));
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM snapshots WHERE content_hash = ?1",
            [&hash],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO snapshots (base_commit, from_working_tree, content, content_hash, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rules.base_commit,
            (rules.source == Source::WorkingTree) as i64,
            content,
            hash,
            ids::now_ms()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Loads a snapshot by id.
pub fn load(conn: &Connection, id: i64) -> Result<Rules> {
    let content: String = conn
        .query_row("SELECT content FROM snapshots WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or_else(|| anyhow!("snapshot {id} is missing from the store"))?;
    let rules: Rules = serde_json::from_str(&content).context("a stored snapshot can't be read")?;
    if rules.project_yaml.is_empty() {
        bail!("snapshot {id} has no project.yaml");
    }
    Ok(rules)
}
