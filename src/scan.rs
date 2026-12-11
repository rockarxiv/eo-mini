//! The secret scan and the redactor (plan §4).
//!
//! `secret-scan` looks only at lines the item introduces; `scan_text` is the
//! pattern match it runs on them. A finding has a fingerprint, the rule and
//! the matched text hashed, so the same fixture is recognised wherever it
//! moves; the person can allow it per item, and `eom/allowed-findings.yaml`
//! allows it for every later item. The redactor replaces the same patterns,
//! and any secret values a job declared, before text reaches the event log or
//! an entry.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One pattern: an id for people, and the regex. The secret is capture
/// group 1 when there is one, else the whole match.
struct Rule {
    id: &'static str,
    re: Regex,
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let r = |id, re: &str| Rule {
            id,
            re: Regex::new(re).expect("a built-in secret pattern"),
        };
        vec![
            r(
                "private-key",
                r"-----BEGIN (?:RSA |DSA |EC |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY(?: BLOCK)?-----",
            ),
            r("aws-access-key", r"\b((?:AKIA|ASIA)[0-9A-Z]{16})\b"),
            r(
                "github-token",
                r"\b((?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36,255}|github_pat_[A-Za-z0-9_]{60,255})\b",
            ),
            r("gitlab-token", r"\b(glpat-[A-Za-z0-9_\-]{20,})\b"),
            r("slack-token", r"\b(xox[abposr]-[A-Za-z0-9\-]{10,})\b"),
            r(
                "slack-webhook",
                r"(https://hooks\.slack\.com/services/T[A-Za-z0-9_]+/B[A-Za-z0-9_]+/[A-Za-z0-9_]+)",
            ),
            r("stripe-key", r"\b((?:sk|rk)_live_[A-Za-z0-9]{20,})\b"),
            r("google-api-key", r"\b(AIza[0-9A-Za-z_\-]{35})\b"),
            r("anthropic-key", r"\b(sk-ant-[A-Za-z0-9_\-]{20,})"),
            r(
                "openai-key",
                r"\b(sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{20,}T3BlbkFJ[A-Za-z0-9_\-]{20,})",
            ),
            r("npm-token", r"\b(npm_[A-Za-z0-9]{36})\b"),
            r("pypi-token", r"\b(pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_\-]{50,})"),
            r(
                "jwt",
                r"\b(eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,})",
            ),
            r(
                "password-in-url",
                r"[a-zA-Z][a-zA-Z0-9+.\-]*://[^/\s:@]{1,64}:([^/\s:@]{6,128})@[A-Za-z0-9.\-]+",
            ),
            r(
                "assigned-secret",
                r#"(?i)\b[a-z0-9_.\-]*(?:secret|password|passwd|api_?key|access_?key|auth_?token|private_?key|client_?secret)[a-z0-9_.\-]*["']?\s*[:=]\s*["']([^"'\s]{16,})["']"#,
            ),
        ]
    })
}

/// A secret-looking match in one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    pub path: String,
    pub line: u64,
    /// The line with the secret masked, for the person and the worker.
    pub preview: String,
    pub fingerprint: String,
}

/// The secret-looking matches in `text`, as (rule, secret, start, end).
fn matches(text: &str) -> Vec<(&'static str, String, usize, usize)> {
    let mut out = Vec::new();
    for rule in rules() {
        for caps in rule.re.captures_iter(text) {
            let m = caps.get(1).unwrap_or_else(|| caps.get(0).expect("match"));
            let secret = m.as_str();
            if rule.id == "assigned-secret" && !looks_random(secret) {
                continue;
            }
            if rule.id == "password-in-url" && looks_like_placeholder(secret) {
                continue;
            }
            out.push((rule.id, secret.to_string(), m.start(), m.end()));
        }
    }
    out
}

/// A value assigned to a secret-sounding name counts only when it looks
/// random enough: mixed character classes and no obvious placeholder.
fn looks_random(s: &str) -> bool {
    if looks_like_placeholder(s) {
        return false;
    }
    let classes = [
        s.chars().any(|c| c.is_ascii_lowercase()),
        s.chars().any(|c| c.is_ascii_uppercase()),
        s.chars().any(|c| c.is_ascii_digit()),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    classes >= 2 && entropy(s) >= 3.0
}

fn looks_like_placeholder(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    s.starts_with('$')
        || s.starts_with('{')
        || s.starts_with('<')
        || s.starts_with('%')
        || [
            "example",
            "placeholder",
            "changeme",
            "your",
            "xxxx",
            "dummy",
            "redacted",
        ]
        .iter()
        .any(|w| l.contains(w))
}

/// Shannon entropy in bits per character.
fn entropy(s: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0u32) += 1;
    }
    let n = s.chars().count() as f64;
    counts
        .values()
        .map(|&c| {
            let p = f64::from(c) / n;
            -p * p.log2()
        })
        .sum()
}

/// The fingerprint of a finding: the rule and the matched text, hashed, so
/// the same fixture keeps its fingerprint when it moves.
pub fn fingerprint(rule: &str, secret: &str) -> String {
    let digest = Sha256::digest(format!("{rule}\0{secret}"));
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Scans one line of a file.
pub fn scan_line(path: &str, line_no: u64, line: &str) -> Vec<Finding> {
    let found = matches(line);
    if found.is_empty() {
        return Vec::new();
    }
    let mut preview = line.to_string();
    // Mask from the end so earlier offsets stay right.
    let mut spans: Vec<(usize, usize)> = found.iter().map(|(_, _, s, e)| (*s, *e)).collect();
    spans.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut last_start = usize::MAX;
    for (s, e) in spans {
        if e > last_start {
            continue;
        }
        preview.replace_range(s..e, &mask(&line[s..e]));
        last_start = s;
    }
    let preview: String = preview.trim().chars().take(160).collect();
    let mut out: Vec<Finding> = Vec::new();
    for (rule, secret, _, _) in found {
        let fp = fingerprint(rule, &secret);
        if out.iter().any(|f| f.fingerprint == fp) {
            continue;
        }
        out.push(Finding {
            rule: rule.to_string(),
            path: path.to_string(),
            line: line_no,
            preview: preview.clone(),
            fingerprint: fp,
        });
    }
    out
}

/// Scans free text, such as a reply, with no file or line.
pub fn scan_text(text: &str) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for f in scan_line("", i as u64 + 1, line) {
            if !out.iter().any(|o| o.fingerprint == f.fingerprint) {
                out.push(f);
            }
        }
    }
    out
}

/// Keeps a few characters so a person can tell which value it was.
fn mask(secret: &str) -> String {
    let keep: String = secret.chars().take(4).collect();
    format!("{keep}…[redacted]")
}

/// Replaces secret-looking text and the given secret values with
/// `[redacted]`.
pub fn redact(text: &str, values: &[String]) -> String {
    let mut out = text.to_string();
    for v in values {
        if v.len() >= 4 {
            out = out.replace(v.as_str(), "[redacted]");
        }
    }
    let mut spans: Vec<(usize, usize)> = matches(&out)
        .into_iter()
        .map(|(_, _, s, e)| (s, e))
        .collect();
    spans.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut last_start = usize::MAX;
    for (s, e) in spans {
        if e > last_start {
            continue;
        }
        out.replace_range(s..e, "[redacted]");
        last_start = s;
    }
    out
}

/// Redacts every string in a JSON value.
pub fn redact_json(v: &serde_json::Value, values: &[String]) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::String(s) => Value::String(redact(s, values)),
        Value::Array(a) => Value::Array(a.iter().map(|x| redact_json(x, values)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), redact_json(x, values)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `eom/allowed-findings.yaml`: findings the person allowed for every item.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowedFindings {
    #[serde(default)]
    pub allowed: Vec<AllowedFinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowedFinding {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why, in the person's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl AllowedFindings {
    pub fn parse(src: &str) -> Result<AllowedFindings, serde_yaml_ng::Error> {
        if src.trim().is_empty() {
            return Ok(AllowedFindings::default());
        }
        serde_yaml_ng::from_str(src)
    }

    pub fn fingerprints(&self) -> Vec<String> {
        self.allowed.iter().map(|a| a.fingerprint.clone()).collect()
    }
}

pub const ALLOWED_FINDINGS_FILE: &str = "allowed-findings.yaml";

#[cfg(test)]
mod tests {
    use super::*;

    // Built at run time so this file doesn't itself look like a secret.
    fn fake_github() -> String {
        format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3rS5tU7vW9xY1zA2b4C")
    }

    #[test]
    fn known_tokens_are_found_and_masked() {
        let line = format!("let token = \"{}\";", fake_github());
        let f = scan_line("src/a.rs", 3, &line);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].rule, "github-token");
        assert!(!f[0].preview.contains(&fake_github()), "{}", f[0].preview);
        assert!(f[0].preview.contains("[redacted]"));
        let aws = format!("key = {}{}", "AKIA", "IOSFODNN7EXAMPLQ");
        assert_eq!(scan_line("x", 1, &aws)[0].rule, "aws-access-key");
        let pk = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        assert_eq!(scan_line("x", 1, &pk)[0].rule, "private-key");
    }

    #[test]
    fn ordinary_code_and_placeholders_pass() {
        for line in [
            "password = \"\"",
            "let api_key = std::env::var(\"API_KEY\")?;",
            "password: \"changeme-changeme-changeme\"",
            "secret = \"${SECRET_FROM_ENV_VARIABLE}\"",
            "git clone https://github.com/rockarxiv/eo-mini",
            "url = \"postgres://user:${PASSWORD}@localhost/db\"",
            "the sha is 4f1c2a9be0d7c3a1f2e9b8c7d6a5b4c3d2e1f0a9",
        ] {
            assert!(scan_line("x", 1, line).is_empty(), "{line}");
        }
        let assigned = format!("client_secret = \"{}\"", "Zq8vR2kLm9Tx4Wp7Yb3N");
        assert_eq!(scan_line("x", 1, &assigned)[0].rule, "assigned-secret");
    }

    #[test]
    fn a_fingerprint_follows_the_value_not_the_place() {
        let a = scan_line("a.rs", 1, &format!("t = \"{}\"", fake_github()));
        let b = scan_line("tests/b.rs", 40, &format!("x({})", fake_github()));
        assert_eq!(a[0].fingerprint, b[0].fingerprint);
    }

    #[test]
    fn redaction_covers_patterns_and_declared_values() {
        let text = format!("token {} and hunter2hunter2 here", fake_github());
        let out = redact(&text, &["hunter2hunter2".to_string()]);
        assert_eq!(out, "token [redacted] and [redacted] here");
        let v = serde_json::json!({ "a": [text] });
        assert!(!redact_json(&v, &[]).to_string().contains("ghp_"));
    }

    #[test]
    fn the_allowed_file_parses() {
        let a = AllowedFindings::parse(
            "allowed:\n  - fingerprint: 0123456789abcdef\n    note: a test fixture\n",
        )
        .unwrap();
        assert_eq!(a.fingerprints(), vec!["0123456789abcdef".to_string()]);
        assert!(AllowedFindings::parse("").unwrap().allowed.is_empty());
    }
}
