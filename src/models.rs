//! The model each agent role runs on (plan §6, "Which model a worker runs
//! on"). EO Mini's shipped agents name no model, so a worker runs on the
//! session's own model unless the person chose one for its role. The choice
//! is kept per person in the registry, never in a repository, one per host
//! (Claude Code and Codex name their models differently).
//!
//! `eom models` from a terminal and the `agent_models` and
//! `agent_model_set` tools read and change it; `next` passes the chosen
//! model when it tells the driver to spawn a worker.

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

/// The model chosen for `role` on `host`, if any. Never fails: with no
/// registry, an old one or a read error, the worker runs on the session's
/// model, as before.
pub fn chosen(host: &str, role: &str) -> Option<String> {
    let reg = Registry::open_read_only().ok().flatten()?;
    reg.agent_model(host, role).ok().flatten()
}

/// Every choice, with the roles setup asks about listed even when unset.
pub fn list() -> Result<Value> {
    let chosen = match Registry::open_read_only()? {
        Some(reg) => reg.agent_models()?,
        None => Vec::new(),
    };
    let mut hosts = serde_json::Map::new();
    for host in HOSTS {
        let mut roles = serde_json::Map::new();
        for role in SHIPPED_ROLES {
            roles.insert((*role).into(), json!(SESSION));
        }
        for c in chosen.iter().filter(|c| c.host == *host) {
            roles.insert(c.role.clone(), json!(c.model));
        }
        hosts.insert((*host).into(), Value::Object(roles));
    }
    Ok(json!({
        "models": hosts,
        "rule": "\"session\" means the worker runs on the session's own model. A model the host doesn't know makes the spawn fail or fall back; change it with agent_model_set (or `eom models set` in a terminal).",
    }))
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

#[cfg(test)]
mod tests {
    use super::*;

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
