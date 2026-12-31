//! The model each agent role runs on, and how hard it thinks (plan §6,
//! "Models" and "Effort"). EO Mini's shipped agents name neither, so a
//! worker runs as the host would run any subagent of the session unless the
//! person chose a model or an effort for its role. The two choices don't
//! depend on each other. They are kept per person in the registry, never in
//! a repository, one per host (Claude Code and Codex name their models and
//! their effort levels differently).
//!
//! `eom models` and `eom effort` from a terminal and the `agent_models`,
//! `agent_model_set` and `agent_effort_set` tools read and change them;
//! `next` passes what was chosen when it tells the driver to spawn a worker.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::projects::Channel;
use crate::registry::Registry;

/// The hosts a model can be chosen for.
pub const HOSTS: &[&str] = &["claude", "codex"];

/// The roles EO Mini's shipped pipelines use. A custom role works the same
/// way; these are the ones setup asks about.
pub const SHIPPED_ROLES: &[&str] = &["implementer", "reviewer", "planner"];

/// What a person says to go back to the session's own model.
pub const SESSION: &str = "session";

/// What a person says to go back to the effort the host gives a worker when
/// nobody chose one.
pub const DEFAULT_EFFORT: &str = "default";

/// The effort levels each host's spawn call takes, lowest first. Claude
/// Code's Agent tool refuses any other word; Codex refuses one the worker's
/// model doesn't offer. Which of them a model has is the host's to say.
pub const EFFORTS: &[(&str, &[&str])] = &[
    ("claude", &["low", "medium", "high", "xhigh", "max"]),
    (
        "codex",
        &[
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ],
    ),
];

/// The effort levels `host` knows.
fn efforts(host: &str) -> &'static [&'static str] {
    EFFORTS
        .iter()
        .find(|(h, _)| *h == host)
        .map_or(&[], |(_, levels)| levels)
}

/// A host's name for a person.
pub fn host_name(host: &str) -> &'static str {
    if host == "claude" {
        "Claude Code"
    } else {
        "Codex"
    }
}

/// The model chosen for `role` on `host`, if any. Never fails: with no
/// registry, an old one or a read error, the worker runs on the session's
/// model, as before.
pub fn chosen(host: &str, role: &str) -> Option<String> {
    let reg = Registry::open_read_only().ok().flatten()?;
    reg.agent_model(host, role).ok().flatten()
}

/// The effort chosen for `role` on `host`, if any. Never fails, like
/// `chosen`.
pub fn chosen_effort(host: &str, role: &str) -> Option<String> {
    let reg = Registry::open_read_only().ok().flatten()?;
    reg.agent_effort(host, role).ok().flatten()
}

/// Every choice, with the roles setup asks about listed even when unset.
pub fn list() -> Result<Value> {
    let (models, efforts) = match Registry::open_read_only()? {
        Some(reg) => (reg.agent_models()?, reg.agent_efforts()?),
        None => (Vec::new(), Vec::new()),
    };
    let models = models.into_iter().map(|c| (c.host, c.role, c.model));
    let efforts = efforts.into_iter().map(|c| (c.host, c.role, c.effort));
    Ok(json!({
        "models": by_host(models.collect(), SESSION),
        "efforts": by_host(efforts.collect(), DEFAULT_EFFORT),
        "rule": "In models, \"session\" means the worker runs on the session's own model. In efforts, \"default\" means nobody chose one: the worker thinks as hard as the session does, or, where a model was chosen for its role, usually at that model's own default. A model the host doesn't know, or an effort its model doesn't have, makes the spawn fail or fall back. Change them with agent_model_set and agent_effort_set (or `eom models set` and `eom effort set` in a terminal).",
    }))
}

/// `(host, role, value)` rows as `{host: {role: value}}`, with the shipped
/// roles there and `unset` where nothing was chosen.
fn by_host(rows: Vec<(String, String, String)>, unset: &str) -> Value {
    let mut hosts = serde_json::Map::new();
    for host in HOSTS {
        let mut roles = serde_json::Map::new();
        for role in SHIPPED_ROLES {
            roles.insert((*role).into(), json!(unset));
        }
        for (_, role, value) in rows.iter().filter(|(h, ..)| h == host) {
            roles.insert(role.clone(), json!(value));
        }
        hosts.insert((*host).into(), Value::Object(roles));
    }
    Value::Object(hosts)
}

/// Sets the model for `role` on each of `hosts`. `session` (or an empty
/// model) goes back to the session's own model.
pub fn set(
    hosts: &[&str],
    role: &str,
    model: &str,
    q: Option<&str>,
    channel: Channel,
) -> Result<Value> {
    let q = crate::projects::quote_for(q, channel, "changes the model a worker runs on")?;
    let role = check_role(role)?;
    let model = check_model(model)?;
    for h in hosts {
        if !HOSTS.contains(h) {
            bail!("there's no host {h}; use {}", HOSTS.join(" or "));
        }
    }
    let reg =
        Registry::open().map_err(|e| e.context("EO Mini's registry can't be written here"))?;
    reg.tx(|| {
        for h in hosts {
            reg.set_agent_model(h, &role, model.as_deref())?;
        }
        reg.log_change(
            None,
            "agent_model",
            &json!({ "hosts": hosts, "role": role, "model": model.as_deref().unwrap_or(SESSION) }),
            q.as_deref(),
            channel.name(),
        )
    })?;
    let mut v = list()?;
    v["changed"] =
        json!({ "hosts": hosts, "role": role, "model": model.as_deref().unwrap_or(SESSION) });
    Ok(v)
}

/// Sets how hard `role`'s worker thinks on each of `hosts`. `default` (or an
/// empty effort) goes back to choosing none. The role's model stays as it is.
pub fn set_effort(
    hosts: &[&str],
    role: &str,
    effort: &str,
    q: Option<&str>,
    channel: Channel,
) -> Result<Value> {
    let q = crate::projects::quote_for(q, channel, "changes how hard a worker thinks")?;
    let role = check_role(role)?;
    for h in hosts {
        if !HOSTS.contains(h) {
            bail!("there's no host {h}; use {}", HOSTS.join(" or "));
        }
    }
    let effort = check_effort(hosts, effort)?;
    let reg =
        Registry::open().map_err(|e| e.context("EO Mini's registry can't be written here"))?;
    let changed = json!({
        "hosts": hosts,
        "role": role,
        "effort": effort.as_deref().unwrap_or(DEFAULT_EFFORT),
    });
    reg.tx(|| {
        for h in hosts {
            reg.set_agent_effort(h, &role, effort.as_deref())?;
        }
        reg.log_change(None, "agent_effort", &changed, q.as_deref(), channel.name())
    })?;
    let mut v = list()?;
    v["changed"] = changed;
    Ok(v)
}

/// A role's name: letters, digits, - and _, up to 40.
fn check_role(role: &str) -> Result<String> {
    let r = role.trim().to_lowercase();
    if r.is_empty()
        || r.len() > 40
        || !r
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("a role is a name like implementer or reviewer: letters, digits, - and _, up to 40");
    }
    Ok(r)
}

/// A model's name as the host spells it, or `None` for the session's own.
fn check_model(model: &str) -> Result<Option<String>> {
    let m = model.trim();
    if m.is_empty() || m.eq_ignore_ascii_case(SESSION) {
        return Ok(None);
    }
    if m.len() > 100
        || !m
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/[]@".contains(c))
    {
        bail!(
            "{m:?} doesn't look like a model name; give it as the host spells it, like opus or a full model id"
        );
    }
    Ok(Some(m.to_string()))
}

/// An effort level every one of `hosts` knows, or `None` for none chosen.
fn check_effort(hosts: &[&str], effort: &str) -> Result<Option<String>> {
    let e = effort.trim().to_lowercase();
    if e.is_empty() || e == DEFAULT_EFFORT || e == SESSION {
        return Ok(None);
    }
    for h in hosts {
        if efforts(h).contains(&e.as_str()) {
            continue;
        }
        let elsewhere = HOSTS
            .iter()
            .find(|o| hosts.contains(*o) && efforts(o).contains(&e.as_str()))
            .map(|o| {
                format!(
                    " {} has it: name that host alone (`--host {o}`, or host {o}) to set it there.",
                    host_name(o)
                )
            })
            .unwrap_or_default();
        bail!(
            "{} has no effort {e:?}; use {}, or {DEFAULT_EFFORT} to choose none.{elsewhere}",
            host_name(h),
            efforts(h).join(", ")
        );
    }
    Ok(Some(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_levels() {
        let both = HOSTS;
        assert_eq!(
            check_effort(both, " High ").unwrap().as_deref(),
            Some("high")
        );
        for unset in ["", "default", "Session"] {
            assert_eq!(check_effort(both, unset).unwrap(), None);
        }
        let e = check_effort(both, "hihg").unwrap_err().to_string();
        assert!(e.contains("low, medium, high, xhigh, max"), "{e}");
        assert!(!e.contains("has it"), "{e}");
        // A level only one host has.
        let e = check_effort(both, "ultra").unwrap_err().to_string();
        assert!(e.contains("Claude Code has no effort"), "{e}");
        assert!(e.contains("--host codex"), "{e}");
        assert_eq!(
            check_effort(&["codex"], "ultra").unwrap().as_deref(),
            Some("ultra")
        );
        assert!(check_effort(&["claude"], "none").is_err());
        assert!(HOSTS.iter().all(|h| !efforts(h).is_empty()));
    }

    #[test]
    fn names() {
        assert_eq!(check_role(" Reviewer ").unwrap(), "reviewer");
        assert!(check_role("a b").is_err());
        assert_eq!(check_model("Session").unwrap(), None);
        assert_eq!(check_model("").unwrap(), None);
        assert_eq!(
            check_model("vendor-model-2.1").unwrap().as_deref(),
            Some("vendor-model-2.1")
        );
        assert_eq!(
            check_model("opus[1m]").unwrap().as_deref(),
            Some("opus[1m]")
        );
        assert!(check_model("opus; rm -rf").is_err());
        assert!(check_model("two\nlines").is_err());
    }
}
