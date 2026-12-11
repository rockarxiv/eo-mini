//! What each `eom mcp` saw of the agent host it ran under (plan §11, the
//! phase 3 experiment). Neither Claude Code nor Codex documents whether a
//! stdio MCP server runs inside its command sandbox, whether its tools ran
//! without an approval prompt, or whether it passes a conversation id. So
//! every `eom mcp` records what it can see for itself: the client's name and
//! version, the host process, whether it could write EO Mini's data folder
//! and reach GitHub, the sandbox markers in its environment, and which tools
//! were called with which `_meta` keys. `eom hosts` and `eom doctor` show it.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::engine::Engine;
use crate::store::Store;
use crate::{ids, proc};

/// Environment variables that say a process runs inside an agent's command
/// sandbox. Codex sets the first two for the commands it sandboxes.
pub const SANDBOX_MARKERS: &[&str] = &[
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    "SANDBOX_RUNTIME",
];

/// Where the network probe connects: GitHub's API, which pushes, PR checks
/// and replies need.
pub const PROBE_HOST: &str = "api.github.com";
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// What `eom mcp` knows when the client says hello.
#[derive(Debug, Clone, Default)]
pub struct Hello {
    pub client: Option<String>,
    pub client_version: Option<String>,
    pub protocol: Option<String>,
}

/// One `eom mcp` run, as `eom hosts` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct HostRun {
    pub id: String,
    pub started_at: String,
    pub client: Option<String>,
    pub client_version: Option<String>,
    pub protocol: Option<String>,
    /// The host process `eom mcp` found above it (its driver, plan §7).
    pub host: Option<String>,
    pub host_pid: Option<i64>,
    /// Whether `eom mcp` could write EO Mini's data folder.
    pub data_writable: bool,
    /// Sandbox markers found in its environment.
    pub sandbox_env: Vec<String>,
    /// Whether it reached GitHub: `reached`, `reached through the proxy`,
    /// `unreachable: …`, or none if the probe hadn't finished.
    pub network: Option<String>,
    /// Whether this run looks like it ran outside the host's sandbox: it
    /// could write the data folder, carried no sandbox marker and reached
    /// GitHub. None while the network probe is unfinished.
    pub outside_sandbox: Option<bool>,
    pub calls: i64,
    /// Calls per tool.
    pub tools: BTreeMap<String, i64>,
    /// Every `_meta` key the client sent with a tool call.
    pub meta_keys: Vec<String>,
    pub first_call_at: Option<String>,
    pub last_call_at: Option<String>,
}

/// The sandbox markers set in this process's environment.
pub fn sandbox_markers() -> Vec<String> {
    SANDBOX_MARKERS
        .iter()
        .filter(|m| std::env::var_os(m).is_some())
        .map(|m| m.to_string())
        .collect()
}

/// Whether this process can write `dir` (made if missing).
pub fn can_write(dir: &Path) -> bool {
    let probe = dir.join(format!(".host-probe-{}", std::process::id()));
    let ok = crate::paths::ensure_private_dir(dir).is_ok() && std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// The proxy that HTTPS goes through, as host:port, if one is set.
fn https_proxy() -> Option<String> {
    let url = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))?;
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(&url);
    let authority = rest.split('/').next().unwrap_or(rest);
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if host_port.is_empty() {
        return None;
    }
    Some(
        if host_port
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        {
            host_port.to_string()
        } else {
            format!("{host_port}:443")
        },
    )
}

fn connect(addr: &str) -> std::result::Result<(), String> {
    let addrs: Vec<_> = addr
        .to_socket_addrs()
        .map_err(|e| format!("can't look up {addr}: {e}"))?
        .collect();
    let mut last = format!("no address for {addr}");
    for a in addrs {
        match TcpStream::connect_timeout(&a, PROBE_TIMEOUT) {
            Ok(_) => return Ok(()),
            Err(e) => last = format!("can't connect to {addr}: {e}"),
        }
    }
    Err(last)
}

/// Opens a connection to GitHub's API, or to the HTTPS proxy when one is
/// set, and says how it went. Blocks for a few seconds at most; `eom mcp`
/// runs it on a thread of its own.
pub fn probe_network() -> String {
    // Tests name the outcome instead of opening a connection.
    if let Ok(v) = std::env::var("EOM_NETWORK_PROBE") {
        return v;
    }
    match https_proxy() {
        Some(proxy) => match connect(&proxy) {
            Ok(()) => "reached through the proxy".to_string(),
            Err(e) => format!("unreachable: {e}"),
        },
        None => match connect(&format!("{PROBE_HOST}:443")) {
            Ok(()) => "reached".to_string(),
            Err(e) => format!("unreachable: {e}"),
        },
    }
}

impl Engine {
    /// Records a new `eom mcp` run and returns its id.
    pub fn record_host_run(&self, hello: &Hello, host: Option<&proc::Info>) -> Result<String> {
        let id = ids::random_id("hr_", 10);
        let writable = can_write(&self.data_dir);
        self.conn().execute(
            "INSERT INTO host_runs (id, started_at, pid, client, client_version, protocol, host, host_pid, data_writable, sandbox_env)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                self.now(),
                proc::me() as i64,
                hello.client,
                hello.client_version,
                hello.protocol,
                host.map(|h| h.name.clone()),
                host.map(|h| h.pid as i64),
                writable,
                sandbox_markers().join(","),
            ],
        )?;
        Ok(id)
    }

    pub fn record_host_network(&self, run: &str, network: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE host_runs SET network = ?1 WHERE id = ?2",
            params![network, run],
        )?;
        Ok(())
    }

    /// Counts one tool call on a run, with the `_meta` keys it carried.
    pub fn record_host_call(&self, run: &str, tool: &str, meta_keys: &[String]) -> Result<()> {
        let now = self.now();
        self.tx(|| {
            let row: Option<(String, String)> = self
                .conn()
                .query_row(
                    "SELECT tools, meta_keys FROM host_runs WHERE id = ?1",
                    [run],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((tools, keys)) = row else {
                return Ok(());
            };
            let mut tools: BTreeMap<String, i64> = serde_json::from_str(&tools).unwrap_or_default();
            *tools.entry(tool.to_string()).or_default() += 1;
            let mut keys: Vec<String> = serde_json::from_str(&keys).unwrap_or_default();
            for k in meta_keys {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
            keys.sort();
            self.conn().execute(
                "UPDATE host_runs SET calls = calls + 1, tools = ?1, meta_keys = ?2,
                    first_call_at = COALESCE(first_call_at, ?3), last_call_at = ?3
                 WHERE id = ?4",
                params![
                    serde_json::to_string(&tools)?,
                    serde_json::to_string(&keys)?,
                    now,
                    run
                ],
            )?;
            Ok(())
        })
    }
}

impl Store {
    /// The most recent `eom mcp` runs, newest first.
    pub fn host_runs(&self, limit: usize) -> Result<Vec<HostRun>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, started_at, client, client_version, protocol, host, host_pid, data_writable,
                    sandbox_env, network, calls, tools, meta_keys, first_call_at, last_call_at
             FROM host_runs ORDER BY started_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            let sandbox_env: String = r.get(8)?;
            let network: Option<String> = r.get(9)?;
            let tools: String = r.get(11)?;
            let meta: String = r.get(12)?;
            let writable: bool = r.get(7)?;
            let sandbox_env: Vec<String> = sandbox_env
                .split(',')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let outside = network
                .as_deref()
                .map(|n| writable && sandbox_env.is_empty() && n.starts_with("reached"));
            Ok(HostRun {
                id: r.get(0)?,
                started_at: ids::format_ms(r.get(1)?),
                client: r.get(2)?,
                client_version: r.get(3)?,
                protocol: r.get(4)?,
                host: r.get(5)?,
                host_pid: r.get(6)?,
                data_writable: writable,
                sandbox_env,
                network,
                outside_sandbox: outside,
                calls: r.get(10)?,
                tools: serde_json::from_str(&tools).unwrap_or_default(),
                meta_keys: serde_json::from_str::<Vec<String>>(&meta).unwrap_or_default(),
                first_call_at: r.get::<_, Option<i64>>(13)?.map(ids::format_ms),
                last_call_at: r.get::<_, Option<i64>>(14)?.map(ids::format_ms),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// The kind of host a client name stands for, in words.
pub fn host_kind(client: Option<&str>) -> &'static str {
    let c = client.unwrap_or_default().to_ascii_lowercase();
    if c.contains("codex") {
        "Codex"
    } else if c.contains("claude") {
        "Claude Code"
    } else {
        "another client"
    }
}

/// One line about a run, for `eom hosts` and `eom doctor`.
pub fn describe(r: &HostRun) -> String {
    let who = match (&r.client, &r.client_version) {
        (Some(c), Some(v)) => format!("{} ({c} {v})", host_kind(Some(c))),
        (Some(c), None) => format!("{} ({c})", host_kind(Some(c))),
        _ => "an unnamed client".to_string(),
    };
    let sandbox = match r.outside_sandbox {
        Some(true) => "ran outside the host's sandbox".to_string(),
        Some(false) => {
            let mut why = Vec::new();
            if !r.data_writable {
                why.push("couldn't write the data folder".to_string());
            }
            if !r.sandbox_env.is_empty() {
                why.push(format!("saw {}", r.sandbox_env.join(", ")));
            }
            if let Some(n) = r.network.as_deref().filter(|n| !n.starts_with("reached")) {
                why.push(format!("GitHub {n}"));
            }
            format!("looks sandboxed ({})", why.join("; "))
        }
        None => "network probe unfinished".to_string(),
    };
    let calls = if r.calls == 0 {
        "no tool calls".to_string()
    } else {
        let tools: Vec<String> = r.tools.iter().map(|(t, n)| format!("{t}×{n}")).collect();
        format!("{} tool call(s): {}", r.calls, tools.join(", "))
    };
    let meta = if r.meta_keys.is_empty() {
        String::new()
    } else {
        format!("; _meta keys: {}", r.meta_keys.join(", "))
    };
    let host = r
        .host
        .as_deref()
        .map(|h| format!(" under {h}"))
        .unwrap_or_default();
    format!("{} {who}{host}: {sandbox}; {calls}{meta}", r.started_at)
}

/// The `_meta` keys of a tool call, as names.
pub fn meta_keys(meta: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<String> = meta.keys().cloned().collect();
    keys.sort();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(host_kind(Some("codex-mcp-client")), "Codex");
        assert_eq!(host_kind(Some("claude-code")), "Claude Code");
        assert_eq!(host_kind(None), "another client");
    }
}
