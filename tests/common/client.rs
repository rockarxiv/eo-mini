//! A small MCP client over stdio, for the tests.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use serde_json::{Value, json};

use super::{eom_bin, shared};

pub struct Client {
    child: Child,
    stdin: ChildStdin,
    /// Lines from the server, read on a thread of their own so that a
    /// server that stops answering fails the test instead of hanging it.
    lines: Receiver<String>,
    next: u64,
}

/// How long a test waits for one answer from `eom mcp`.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);

impl Client {
    pub fn start(dir: &Path) -> Client {
        Client::start_as(dir, "test")
    }

    pub fn start_as(dir: &Path, client_name: &str) -> Client {
        let mut cmd = Command::new(eom_bin());
        cmd.arg("mcp");
        Client::spawn(cmd, dir, client_name)
    }

    /// Starts `cmd`, which serves MCP, in `dir`.
    pub fn spawn(mut cmd: Command, dir: &Path, client_name: &str) -> Client {
        shared();
        cmd.current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // A test that has just copied a binary can't start it while another
        // test's process, forked meanwhile, still holds the copy open for
        // writing until it execs (Linux answers "Text file busy"); that
        // ends within moments.
        let mut tries = 0;
        let mut child = loop {
            match cmd.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                other => break other.unwrap(),
            }
        };
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut c = Client {
            child,
            stdin,
            lines,
            next: 1,
        };
        let init = c.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": client_name, "version": "1" }
            }),
        );
        assert_eq!(init["serverInfo"]["name"], "eom");
        c.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        c
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = match self.lines.recv_timeout(ANSWER_WITHIN) {
                Ok(line) => line,
                Err(RecvTimeoutError::Disconnected) => panic!("eom mcp closed"),
                Err(RecvTimeoutError::Timeout) => {
                    print_job_logs();
                    panic!(
                        "eom mcp gave no answer to {method} {params} in {}s",
                        ANSWER_WITHIN.as_secs()
                    )
                }
            };
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(id) {
                assert!(v.get("error").is_none(), "{v}");
                return v["result"].clone();
            }
        }
    }

    pub fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Calls a tool; returns its structured content and whether it was an error.
    pub fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }));
        (
            r["structuredContent"].clone(),
            r["isError"].as_bool().unwrap_or(false),
        )
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The end of each job log the tests have written, for a test that timed
/// out waiting on the server.
fn print_job_logs() {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "log") {
                out.push(p);
            }
        }
    }
    let mut logs = Vec::new();
    walk(&shared().join("data"), &mut logs);
    for log in logs {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(30).collect();
        eprintln!("--- {}", log.display());
        for l in tail.into_iter().rev() {
            eprintln!("{l}");
        }
    }
}
