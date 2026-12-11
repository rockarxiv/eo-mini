//! The secret store (plan §4).
//!
//! A project's secrets live in the macOS keychain or the Linux Secret
//! Service, under the service `eom` and the account `<project id>/<NAME>`.
//! Where neither works (no keychain, no Secret Service running), they go in a
//! `0600` file in the project's data folder, with a warning. The store keeps
//! only the names and where each is, never a value. A script gets only the
//! secrets its manifest declares, and its output is redacted with their
//! values; a secret never goes into a brief.
//!
//! `EOM_SECRET_STORE=file` uses the file only (for tests, or a machine with a
//! keyring that keeps prompting).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

const SERVICE: &str = "eom";
const FILE: &str = "secrets.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    Keychain,
    SecretService,
    File,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Keychain => "keychain",
            Backend::SecretService => "secret_service",
            Backend::File => "file",
        }
    }

    fn parse(s: &str) -> Backend {
        match s {
            "keychain" => Backend::Keychain,
            "secret_service" => Backend::SecretService,
            _ => Backend::File,
        }
    }

    /// The OS keyring on this platform.
    fn native() -> Backend {
        if cfg!(target_os = "macos") {
            Backend::Keychain
        } else {
            Backend::SecretService
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Backend::Keychain => "the macOS keychain",
            Backend::SecretService => "the Secret Service (your desktop keyring)",
            Backend::File => "a file only you can read, in EO Mini's data folder",
        }
    }
}

/// A secret's name: upper-case letters, digits and `_`, like `NPM_TOKEN`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

pub struct SecretStore<'a> {
    pub conn: &'a Connection,
    pub project_id: String,
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stored {
    pub name: String,
    pub backend: Backend,
    /// Said when the OS keyring couldn't be used.
    pub warning: Option<String>,
}

fn file_only() -> bool {
    std::env::var("EOM_SECRET_STORE").is_ok_and(|v| v == "file")
}

impl SecretStore<'_> {
    fn account(&self, name: &str) -> String {
        format!("{}/{name}", self.project_id)
    }

    fn file(&self) -> PathBuf {
        self.data_dir.join(FILE)
    }

    pub fn set(&self, name: &str, value: &str) -> Result<Stored> {
        if !valid_name(name) {
            bail!(
                "`{name}` isn't a secret name; use upper-case letters, digits and _, like NPM_TOKEN"
            );
        }
        if value.is_empty() {
            bail!("the secret's value is empty");
        }
        let mut warning = None;
        let backend = if file_only() {
            Backend::File
        } else {
            match native_set(&self.account(name), value) {
                Ok(()) => Backend::native(),
                Err(e) => {
                    warning = Some(format!(
                        "{} couldn't be used ({e}), so the secret is in a file only you can read, {}",
                        Backend::native().describe(),
                        self.file().display()
                    ));
                    Backend::File
                }
            }
        };
        if backend == Backend::File {
            let mut all = read_file(&self.file())?;
            all.insert(name.to_string(), value.to_string());
            write_file(&self.file(), &all)?;
        } else {
            // A value that moved to the keyring leaves the file.
            let mut all = read_file(&self.file())?;
            if all.remove(name).is_some() {
                write_file(&self.file(), &all)?;
            }
        }
        self.conn.execute(
            "INSERT INTO secrets (name, backend, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET backend = excluded.backend",
            params![name, backend.as_str(), crate::ids::now_ms()],
        )?;
        Ok(Stored {
            name: name.to_string(),
            backend,
            warning,
        })
    }

    pub fn list(&self) -> Result<Vec<Stored>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, backend FROM secrets ORDER BY name")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|(name, b)| Stored {
                name,
                backend: Backend::parse(&b),
                warning: None,
            })
            .collect())
    }

    /// A secret's value, or `None` when it isn't kept.
    pub fn get(&self, name: &str) -> Result<Option<String>> {
        let backend: Option<String> = self
            .conn
            .query_row("SELECT backend FROM secrets WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(backend) = backend else {
            return Ok(None);
        };
        match Backend::parse(&backend) {
            Backend::File => Ok(read_file(&self.file())?.remove(name)),
            _ => native_get(&self.account(name))
                .map(Some)
                .map_err(|e| anyhow!("can't read the secret {name} from the keyring: {e}")),
        }
    }

    /// Removes a secret. Returns false when there was none.
    pub fn remove(&self, name: &str) -> Result<bool> {
        let backend: Option<String> = self
            .conn
            .query_row("SELECT backend FROM secrets WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(backend) = backend else {
            return Ok(false);
        };
        if Backend::parse(&backend) == Backend::File {
            let mut all = read_file(&self.file())?;
            all.remove(name);
            write_file(&self.file(), &all)?;
        } else {
            native_delete(&self.account(name))
                .map_err(|e| anyhow!("can't remove the secret {name} from the keyring: {e}"))?;
        }
        self.conn
            .execute("DELETE FROM secrets WHERE name = ?1", [name])?;
        Ok(true)
    }

    /// The values of the named secrets that are kept, for a script that
    /// declares them.
    pub fn values(&self, names: &[&str]) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for n in names {
            if let Some(v) = self.get(n)? {
                out.insert((*n).to_string(), v);
            }
        }
        Ok(out)
    }
}

fn native_set(account: &str, value: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())?;
    entry.set_password(value).map_err(|e| e.to_string())
}

fn native_get(account: &str) -> Result<String, String> {
    let entry = keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())?;
    entry.get_password().map_err(|e| e.to_string())
}

fn native_delete(account: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn read_file(path: &Path) -> Result<BTreeMap<String, String>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            serde_json::from_str(&s).with_context(|| format!("{} can't be read", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("can't read {}", path.display())),
    }
}

fn write_file(path: &Path, all: &BTreeMap<String, String>) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp-eom");
    fs::write(&tmp, serde_json::to_string_pretty(all)?)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path).with_context(|| format!("can't write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("NPM_TOKEN"));
        assert!(valid_name("A1"));
        assert!(!valid_name("npm_token"));
        assert!(!valid_name("1ABC"));
        assert!(!valid_name("A-B"));
        assert!(!valid_name(""));
    }
}
