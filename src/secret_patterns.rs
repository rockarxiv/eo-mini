//! `secret_patterns`: patterns a person adds to the secret scan's built-in
//! ones, like their company's token format or its internal host names.
//!
//! They're kept in two places, and an item is scanned for both: in the
//! repository's `eom/` settings, with the rest of the item's rules, and on
//! this computer alone (the registry), whether or not the repository has
//! `eom/`. The second is for a repository without `eom/`, and for a pattern
//! that gives away what it guards, which a committed file would publish.
//!
//! They only ever add: `crate::scan` runs the built-in rules on everything
//! first, a finding of one of these is named `own:<name>`, which no built-in
//! rule is, and nothing here can turn one off. A pattern that can't be used
//! stops the scan with an error rather than being passed over.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Deserializer, Serialize};

/// Patterns by name, as a repository's settings hold them.
pub type SecretPatterns = BTreeMap<String, String>;

/// What a finding's rule starts with when the pattern is the person's.
pub const OWN: &str = "own:";

/// The longest pattern.
const MAX_PATTERN: usize = 1000;
/// The most memory one compiled pattern may take.
const MAX_COMPILED: usize = 1 << 20;

/// Lines as most repositories have them. A pattern that finds something in
/// [`TOO_MANY`] of them would send nearly every item back.
const ORDINARY: [&str; 12] = [
    "The quick brown fox jumps over the lazy dog.",
    "    let total = items.iter().map(|i| i.price).sum();",
    "import { useState } from 'react';",
    "    if (count > 10) { return null; }",
    "    name: Build and test",
    "<div class=\"row\">Hello, world!</div>",
    "def main(args):",
    "# Getting started",
    "SELECT id, name FROM users WHERE active = 1;",
    "version = \"1.4.2\"",
    "Fixes the date shown on the invoice page",
    "https://example.com/docs/index.html",
];
const TOO_MANY: usize = 3;

/// One pattern as a job's input carries it. A list of these, not a map: the
/// same name may be in `eom/` and on this computer with two patterns, and
/// both count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretPattern {
    pub name: String,
    pub pattern: String,
}

/// The patterns an item is scanned for besides the built-in ones: those in
/// its rules and those kept on this computer.
pub fn for_item(rules: &SecretPatterns, computer: Option<&SecretPatterns>) -> Vec<SecretPattern> {
    let mut out: Vec<SecretPattern> = Vec::new();
    for (name, pattern) in rules.iter().chain(computer.into_iter().flatten()) {
        let p = SecretPattern {
            name: name.clone(),
            pattern: pattern.clone(),
        };
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn compile(pattern: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .size_limit(MAX_COMPILED)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => "is too big once compiled".to_string(),
            // The error's last line has the reason; the lines above it
            // repeat the pattern, which may say what it guards.
            e => {
                let text = e.to_string();
                let last = text.lines().last().unwrap_or_default().trim();
                format!(
                    "isn't a regular expression EO Mini can use: {}",
                    last.strip_prefix("error:").unwrap_or(last).trim()
                )
            }
        })
}

/// Why this can't be one of the patterns, if it can't. It names the pattern
/// and never repeats its text.
pub fn problem(name: &str, pattern: &str) -> Option<String> {
    let name_ok = name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !name_ok {
        return Some(format!(
            "in `secret_patterns`, the name `{}` must be lowercase letters, digits, - and _, starting with a letter or digit, at most 40 characters",
            name.escape_debug()
        ));
    }
    let why = |w: String| Some(format!("the secret pattern `{name}` {w}"));
    if pattern.trim().is_empty() {
        return why("is empty; give it a pattern, or leave it out".into());
    }
    if pattern.chars().any(char::is_control) {
        return why(
            "has a line break, a tab or another control character; the scan reads one line at a time, so write it on one line, in single quotes in YAML".into(),
        );
    }
    if pattern.len() > MAX_PATTERN {
        return why(format!("is longer than {MAX_PATTERN} characters"));
    }
    if let Some(rule) = crate::scan::holds_token(pattern) {
        return why(format!(
            "looks like it holds a real secret ({rule}); describe what such a secret looks like instead of writing one out"
        ));
    }
    let re = match compile(pattern) {
        Ok(re) => re,
        Err(w) => return why(w),
    };
    let finds_nothing = |line: &str| re.find_iter(line).any(|m| m.is_empty());
    if finds_nothing("") || ORDINARY.iter().any(|l| finds_nothing(l)) {
        return why("can match no text at all, so it would match everywhere; make at least one part of it required".into());
    }
    let hits = ORDINARY.iter().filter(|l| re.is_match(l)).count();
    if hits >= TOO_MANY {
        return why(format!(
            "matches ordinary text ({hits} of {} everyday lines EO Mini tried), so nearly every change would look like it holds a secret; make it more exact",
            ORDINARY.len()
        ));
    }
    None
}

/// Refuses patterns that can't be used.
pub fn check(patterns: &SecretPatterns) -> Result<()> {
    match patterns.iter().find_map(|(n, p)| problem(n, p)) {
        Some(why) => bail!("{why}"),
        None => Ok(()),
    }
}

/// Changes by name, as `repo_update` and `--secret-pattern` make them: an
/// empty pattern takes that one out, and the others stay as they are.
pub fn change(patterns: &mut SecretPatterns, changes: &SecretPatterns) -> Result<()> {
    for (name, pattern) in changes {
        let name = name.trim();
        if pattern.trim().is_empty() {
            // Said, not passed over: with a typo in the name, the pattern
            // the person meant to take out would still be there.
            if patterns.remove(name).is_none() {
                bail!("this computer keeps no secret pattern named `{name}` for the repository");
            }
        } else {
            patterns.insert(name.to_string(), pattern.clone());
        }
    }
    check(patterns)
}

/// `NAME=REGEX`, repeated, as a person types them.
pub fn parse_args(args: &[String]) -> Result<SecretPatterns> {
    let mut out = SecretPatterns::new();
    for a in args {
        // The argument isn't repeated: it may be a pattern without a name.
        let (name, pattern) = a.split_once('=').ok_or_else(|| {
            anyhow!("--secret-pattern takes NAME=REGEX, like acme-token='acme_[a-z0-9]{{32}}'")
        })?;
        if out
            .insert(name.trim().to_string(), pattern.trim().to_string())
            .is_some()
        {
            bail!(
                "--secret-pattern names {} twice; give each pattern its own name",
                name.trim()
            );
        }
    }
    Ok(out)
}

/// Reads the setting, refusing a name given twice: YAML readers keep the
/// last one, and the first pattern would be gone without a word.
pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SecretPatterns, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = SecretPatterns;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a name and a pattern for each secret pattern, like `acme-token: 'acme_[a-z0-9]{32}'`")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<SecretPatterns, A::Error> {
            let mut out = SecretPatterns::new();
            while let Some((name, pattern)) = map.next_entry::<String, String>()? {
                if out.contains_key(&name) {
                    return Err(serde::de::Error::custom(format!(
                        "`secret_patterns` has `{name}` twice; give each pattern its own name"
                    )));
                }
                out.insert(name, pattern);
            }
            Ok(out)
        }

        fn visit_unit<E>(self) -> Result<SecretPatterns, E> {
            Ok(SecretPatterns::new())
        }
    }
    d.deserialize_any(Visitor)
}

/// The patterns, ready to scan with. The default has none: the built-in
/// rules alone.
#[derive(Debug, Clone, Default)]
pub struct Compiled(Vec<(String, Regex)>);

impl Compiled {
    /// An error when one can't be used, so that no scan passes without it.
    pub fn new(patterns: &[SecretPattern]) -> Result<Compiled> {
        patterns
            .iter()
            .map(|p| {
                if let Some(why) = problem(&p.name, &p.pattern) {
                    bail!("the secret scan can't run: {why}");
                }
                let re = compile(&p.pattern).map_err(|why| anyhow!("{why}"))?;
                Ok((format!("{OWN}{}", p.name), re))
            })
            .collect::<Result<_>>()
            .map(Compiled)
    }

    /// Each match in `text`: the finding's rule, and where the match is. The
    /// whole match is the secret, whatever groups the pattern has: a person
    /// who writes `(dev|prod)-db` means all of it.
    pub(crate) fn matches<'a>(
        &'a self,
        text: &'a str,
    ) -> impl Iterator<Item = (&'a str, std::ops::Range<usize>)> {
        self.0
            .iter()
            .flat_map(move |(rule, re)| re.find_iter(text).map(move |m| (rule.as_str(), m.range())))
            .filter(|(_, r)| !r.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(pattern: &str) -> Option<String> {
        problem("acme-token", pattern)
    }

    #[test]
    fn usable_patterns_pass() {
        for p in [
            "acme_[a-z0-9]{32}",
            r"(?i)\b[a-z0-9-]+\.corp\.example\b",
            r"(dev|prod)-db\d+",
            r"\\\\nas01\\",
            "[A-Za-z0-9+/]{40,}",
        ] {
            assert_eq!(one(p), None, "{p}");
        }
    }

    #[test]
    fn patterns_that_cannot_work_are_refused_without_repeating_them() {
        for (p, says) in [
            ("", "is empty"),
            ("  ", "is empty"),
            ("acme-hush[", "isn't a regular expression"),
            ("acme-hush(?=x)", "isn't a regular expression"),
            ("acme-hush\n", "line break"),
            ("(acme-hush)?", "no text at all"),
            (r"\b", "no text at all"),
            ("acme-hush|", "no text at all"),
            (".", "ordinary text"),
            (r"\w+", "ordinary text"),
            ("[a-z]{3,}", "ordinary text"),
            ("=", "ordinary text"),
            (r"[\w.]{900}{900}", "too big"),
        ] {
            let why = one(p).unwrap_or_else(|| panic!("{p:?} was accepted"));
            assert!(why.contains(says), "{p:?}: {why}");
            assert!(why.contains("`acme-token`"), "{why}");
            assert!(!why.contains("hush"), "{why}");
        }
        let long = "a".repeat(MAX_PATTERN + 1);
        assert!(one(&long).unwrap().contains("longer than"));
        let real = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3rS5tU7vW9xY1zA2b4C");
        let why = one(&real).unwrap();
        assert!(why.contains("real secret") && !why.contains(&real), "{why}");
    }

    #[test]
    fn names_are_short_lowercase_words() {
        for bad in [
            "",
            "Acme",
            "acme token",
            "-acme",
            "own:acme",
            &"a".repeat(41),
        ] {
            let why = problem(bad, "acme_[0-9]{8}").unwrap();
            assert!(why.contains("must be lowercase"), "{bad}: {why}");
        }
        // A built-in rule's name is free: the finding says `own:jwt`.
        assert_eq!(problem("jwt", "acme_[0-9]{8}"), None);
    }

    #[test]
    fn both_places_count_and_neither_replaces_the_other() {
        let map = |l: &[(&str, &str)]| -> SecretPatterns {
            l.iter()
                .map(|(n, p)| (n.to_string(), p.to_string()))
                .collect()
        };
        let eom = map(&[("a", "one-x"), ("b", "two-x")]);
        let here = map(&[("a", "three-x"), ("b", "two-x")]);
        let all = for_item(&eom, Some(&here));
        let got: Vec<(&str, &str)> = all
            .iter()
            .map(|p| (p.name.as_str(), p.pattern.as_str()))
            .collect();
        assert_eq!(got, [("a", "one-x"), ("b", "two-x"), ("a", "three-x")]);
        assert_eq!(for_item(&eom, None).len(), 2);
    }

    #[test]
    fn changes_leave_the_other_patterns() {
        let mut p = SecretPatterns::new();
        let args = |l: &[&str]| parse_args(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        change(&mut p, &args(&["a=acme_[0-9]{8}", "b=x=[0-9]{9}"]).unwrap()).unwrap();
        change(&mut p, &args(&["a="]).unwrap()).unwrap();
        assert_eq!(
            p.clone().into_iter().collect::<Vec<_>>(),
            [("b".into(), "x=[0-9]{9}".into())]
        );
        let e = change(&mut p, &args(&["a="]).unwrap()).unwrap_err();
        assert!(e.to_string().contains("no secret pattern named `a`"), "{e}");
        assert!(
            args(&["a=1", "a=2"])
                .unwrap_err()
                .to_string()
                .contains("twice")
        );
        let e = args(&["acme_hush"]).unwrap_err().to_string();
        assert!(e.contains("NAME=REGEX") && !e.contains("hush"), "{e}");
    }

    #[test]
    fn a_pattern_that_cannot_be_used_stops_the_scan() {
        let p = SecretPattern {
            name: "acme".into(),
            pattern: "[".into(),
        };
        let e = Compiled::new(&[p]).unwrap_err().to_string();
        assert!(e.contains("can't run") && e.contains("`acme`"), "{e}");
    }
}
