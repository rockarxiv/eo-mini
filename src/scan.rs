//! The secret scan and the redactor (plan §4).
//!
//! `secret-scan` looks only at lines the item introduces; `scan_text` is the
//! pattern match it runs on them. A finding has a fingerprint, the rule and
//! the matched text hashed, so the same fixture is recognised wherever it
//! moves; the person can allow it per item, and `eom/allowed-findings.yaml`
//! allows it for every later item. The redactor replaces the same patterns,
//! and any secret values a job declared, before text reaches the event log or
//! an entry.
//!
//! A repository can add patterns of its own (`crate::secret_patterns`): the
//! scans take them, and run them besides the built-in rules, never in place
//! of one. The redactor doesn't: what it cleans stays on this computer, and
//! part of it is addresses and paths that later steps use.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secret_patterns::Compiled;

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

/// A secret-looking match in a text.
struct Match<'a> {
    rule: &'a str,
    start: usize,
    end: usize,
    /// Found by one of the person's own patterns.
    own: bool,
}

/// The secret-looking matches in `text`: the built-in rules', then those of
/// the person's own patterns.
fn matches<'a>(text: &'a str, own: &'a Compiled) -> Vec<Match<'a>> {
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
            out.push(Match {
                rule: rule.id,
                start: m.start(),
                end: m.end(),
                own: false,
            });
        }
    }
    out.extend(own.matches(text).map(|(rule, r)| Match {
        rule,
        start: r.start,
        end: r.end,
        own: true,
    }));
    out
}

/// The built-in rule for a token or a key that `text` matches, if any: what
/// a pattern that holds a real secret would match itself.
pub(crate) fn holds_token(text: &str) -> Option<&'static str> {
    rules()
        .iter()
        .filter(|r| !matches!(r.id, "assigned-secret" | "password-in-url"))
        .find(|r| r.re.is_match(text))
        .map(|r| r.id)
}

/// `text` with every match replaced by what `with` makes of it. Matches that
/// overlap are replaced as one, so none leaves a part of another showing;
/// `with` is told whether one of the person's own patterns is among them.
fn replace(text: &str, found: &[Match], with: impl Fn(&str, bool) -> String) -> String {
    let mut spans: Vec<(usize, usize, bool)> =
        found.iter().map(|m| (m.start, m.end, m.own)).collect();
    spans.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((start, mut end, mut own)) = spans.next() {
        while let Some((_, e, o)) = spans.next_if(|(s, ..)| *s < end) {
            end = end.max(e);
            own |= o;
        }
        out.push_str(&text[done..start]);
        out.push_str(&with(&text[start..end], own));
        done = end;
    }
    out.push_str(&text[done..]);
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

/// Scans one line of a file, for the built-in rules and `own` patterns.
pub fn scan_line(path: &str, line_no: u64, line: &str, own: &Compiled) -> Vec<Finding> {
    let found = matches(line, own);
    if found.is_empty() {
        return Vec::new();
    }
    let preview: String = replace(line, &found, mask)
        .trim()
        .chars()
        .take(160)
        .collect();
    let mut out: Vec<Finding> = Vec::new();
    for m in found {
        let fp = fingerprint(m.rule, &line[m.start..m.end]);
        if out.iter().any(|f| f.fingerprint == fp) {
            continue;
        }
        out.push(Finding {
            rule: m.rule.to_string(),
            path: path.to_string(),
            line: line_no,
            preview: preview.clone(),
            fingerprint: fp,
        });
    }
    out
}

/// Scans free text, such as a reply, with no file or line.
pub fn scan_text(text: &str, own: &Compiled) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for f in scan_line("", i as u64 + 1, line, own) {
            if !out.iter().any(|o| o.fingerprint == f.fingerprint) {
                out.push(f);
            }
        }
    }
    out
}

/// Keeps a few characters so a person can tell which value it was; none of
/// what the person's own pattern found, which can be as short as a name.
fn mask(secret: &str, own: bool) -> String {
    if own {
        return "[redacted]".to_string();
    }
    let keep: String = secret.chars().take(4).collect();
    format!("{keep}…[redacted]")
}

/// Replaces secret-looking text and the given secret values with
/// `[redacted]`, also where the text is JSON or quotes some.
pub fn redact(text: &str, values: &[String]) -> String {
    let mut out = text.to_string();
    for v in values {
        if v.len() >= 4 {
            out = out.replace(v.as_str(), "[redacted]");
            let quoted = serde_json::Value::from(v.as_str()).to_string();
            out = out.replace(&quoted[1..quoted.len() - 1], "[redacted]");
        }
    }
    let found = to_hide(&out);
    replace(&out, &found, |_, _| "[redacted]".to_string())
}

/// What the built-in rules find in `text` as it stands, and with its
/// escapes read as what they stand for: in `"…\nghp_…"` the `n` would
/// otherwise run into the token, and hide it from its rule.
fn to_hide(text: &str) -> Vec<Match<'static>> {
    fn spans(text: &str) -> Vec<Match<'static>> {
        matches(text, &Compiled::default())
            .iter()
            .map(|m| Match {
                rule: "",
                start: m.start,
                end: m.end,
                own: false,
            })
            .collect()
    }
    let mut out = spans(text);
    if let Some(plain) = without_escapes(text) {
        out.extend(spans(&plain));
    }
    out
}

/// `text` with spaces in place of its JSON escapes, and quotes in place of
/// escaped ones, every other byte staying where it was. `None` when it has
/// none. JSON inside JSON escapes its backslashes too, so any number of them
/// counts.
fn without_escapes(text: &str) -> Option<String> {
    static ESCAPE: OnceLock<Regex> = OnceLock::new();
    if !text.contains('\\') {
        return None;
    }
    let escape = ESCAPE.get_or_init(|| {
        // A color code is one escape with the letters that end it.
        Regex::new(r#"\\+(?:u001[bB]\[[0-9;?]*[@-~]|u[0-9a-fA-F]{4}|[bfnrt/"])"#)
            .expect("the pattern for escapes")
    });
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for m in escape.find_iter(text) {
        out.push_str(&text[done..m.start()]);
        let blank = " ".repeat(m.len() - 1);
        if !m.as_str().ends_with('"') {
            out.push_str(&blank);
            out.push(' ');
        } else if out.ends_with(|c: char| c.is_whitespace() || matches!(c, ':' | '=')) {
            // It opens a value: the quote stands right before it.
            out.push_str(&blank);
            out.push('"');
        } else {
            out.push('"');
            out.push_str(&blank);
        }
        done = m.end();
    }
    out.push_str(&text[done..]);
    (done > 0).then_some(out)
}

/// What `redact` makes of the part of `text` from `from` on, read with what
/// comes before it: output shown in pieces is hidden as it would be whole.
pub(crate) fn redact_from(text: &str, from: usize) -> String {
    let found: Vec<Match> = to_hide(text)
        .into_iter()
        .filter(|m| m.end > from)
        .map(|m| Match {
            start: m.start.max(from) - from,
            end: m.end - from,
            ..m
        })
        .collect();
    replace(&text[from..], &found, |_, _| "[redacted]".to_string())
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

    fn none() -> Compiled {
        Compiled::default()
    }

    #[test]
    fn known_tokens_are_found_and_masked() {
        let line = format!("let token = \"{}\";", fake_github());
        let f = scan_line("src/a.rs", 3, &line, &none());
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].rule, "github-token");
        assert!(!f[0].preview.contains(&fake_github()), "{}", f[0].preview);
        assert!(f[0].preview.contains("[redacted]"));
        let aws = format!("key = {}{}", "AKIA", "IOSFODNN7EXAMPLQ");
        assert_eq!(scan_line("x", 1, &aws, &none())[0].rule, "aws-access-key");
        let pk = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        assert_eq!(scan_line("x", 1, &pk, &none())[0].rule, "private-key");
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
            assert!(scan_line("x", 1, line, &none()).is_empty(), "{line}");
        }
        let assigned = format!("client_secret = \"{}\"", "Zq8vR2kLm9Tx4Wp7Yb3N");
        assert_eq!(
            scan_line("x", 1, &assigned, &none())[0].rule,
            "assigned-secret"
        );
    }

    #[test]
    fn a_fingerprint_follows_the_value_not_the_place() {
        let a = scan_line("a.rs", 1, &format!("t = \"{}\"", fake_github()), &none());
        let b = scan_line("tests/b.rs", 40, &format!("x({})", fake_github()), &none());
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

    /// A job's run log and the call log hold JSON, where what comes before a
    /// token is often the letter of an escape.
    #[test]
    fn redaction_reads_escaped_text_too() {
        let token = fake_github();
        let said = format!("used:\n{token}\n\u{1b}[31m{token}\u{1b}[0m\tend");
        let once = serde_json::Value::from(said.as_str()).to_string();
        assert!(once.contains(r"\nghp_"), "{once}");
        assert_eq!(
            redact(&once, &[]),
            r#""used:\n[redacted]\n\u001b[31m[redacted]\u001b[0m\tend""#
        );
        // JSON in JSON.
        let twice = serde_json::Value::from(once.as_str()).to_string();
        let out = redact(&twice, &[]);
        assert!(!out.contains("ghp_"), "{out}");
        assert!(out.contains("end"), "{out}");
        // A value in quotes of its own, each of them escaped.
        let value = "q7Rt2Vx9Lm4Kp8Zw3Nc6";
        for line in [
            format!("api_key = \"{value}\" # ours"),
            format!("{{\"api_key\": \"{value}\"}}"),
            format!("api_key:\n  \"{value}\"\n"),
        ] {
            let out = redact(&serde_json::Value::from(line.as_str()).to_string(), &[]);
            assert!(!out.contains(value), "{out}");
            assert!(out.contains("api_key"), "{out}");
        }
        // A declared value that JSON writes another way.
        let declared = "two\"parts\\here".to_string();
        let text = serde_json::json!({ "said": format!("got {declared}") }).to_string();
        assert_eq!(redact(&text, &[declared]), r#"{"said":"got [redacted]"}"#);
        // What isn't a secret stays as it was, whatever its backslashes mean.
        for plain in [r"C:\new\table\bin", r#"{"a":"one\ntwo \"three\" \u00e9"}"#] {
            assert_eq!(redact(plain, &[]), plain);
        }
    }

    #[test]
    fn escapes_keep_every_byte_where_it_was() {
        let text = r#"é\n\\n\u001b[1;31mx\u00e9 = \"y\" \q\"#;
        let plain = without_escapes(text).unwrap();
        assert_eq!(plain.len(), text.len());
        for c in ["é", "x", "y", r"\q\"] {
            assert_eq!(plain.find(c), text.find(c), "{c} in {plain}");
        }
        assert!(plain.contains(r#" "y" "#), "{plain}");
        assert_eq!(without_escapes("nothing here"), None);
        assert_eq!(without_escapes(r"C:\dir"), None);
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

    fn own(patterns: &[(&str, &str)]) -> Compiled {
        let list: Vec<_> = patterns
            .iter()
            .map(|(n, p)| crate::secret_patterns::SecretPattern {
                name: n.to_string(),
                pattern: p.to_string(),
            })
            .collect();
        Compiled::new(&list).unwrap()
    }

    #[test]
    fn own_patterns_are_found_by_name_and_never_shown() {
        let own = own(&[("internal-host", r"(dev|prod)-db\d+\.corp\.example")]);
        let line = "connect(\"prod-db7.corp.example\")";
        let f = scan_line("src/db.rs", 4, line, &own);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].rule, "own:internal-host");
        // The whole match, not the pattern's group, and not one letter of it.
        assert_eq!(f[0].preview, "connect(\"[redacted]\")");
        assert_eq!(
            f[0].fingerprint,
            fingerprint("own:internal-host", "prod-db7.corp.example")
        );
        assert!(scan_line("src/db.rs", 4, line, &none()).is_empty());
        assert_eq!(scan_text(&format!("one\n{line}\n{line}"), &own).len(), 1);
    }

    #[test]
    fn own_patterns_take_nothing_from_the_built_in_rules() {
        // One that matches the middle of a token, and one named like a rule.
        let own = own(&[("middle", "K9mN1pQ3"), ("github-token", "K9mN1pQ3rS")]);
        let line = format!("t = \"{}\"", fake_github());
        let f = scan_line("a.rs", 1, &line, &own);
        let rules: Vec<&str> = f.iter().map(|f| f.rule.as_str()).collect();
        assert_eq!(rules, ["github-token", "own:middle", "own:github-token"]);
        assert_eq!(
            f[0].fingerprint,
            scan_line("a.rs", 1, &line, &none())[0].fingerprint,
            "a finding allowed before the patterns stays allowed"
        );
        // Nothing of the token shows around the smaller match.
        assert_eq!(f[0].preview, "t = \"[redacted]\"");
    }

    #[test]
    fn overlapping_matches_are_masked_whole() {
        // A token in a URL's password: two built-in rules, one in the other.
        let line = format!(
            "git clone https://me:x-{}-AbCdEf1234567890QrSty@git.example/a",
            "glpat"
        );
        let f = scan_line("a.sh", 1, &line, &none());
        assert_eq!(f.len(), 2, "{f:?}");
        assert_eq!(
            f[0].preview,
            "git clone https://me:x-gl…[redacted]@git.example/a"
        );
        assert_eq!(
            redact(&line, &[]),
            "git clone https://me:[redacted]@git.example/a"
        );
    }
}
