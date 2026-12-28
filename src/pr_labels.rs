//! `pr_labels`: the labels `publish` puts on the pull requests it opens in a
//! repository. Only labels the repository already has: both forges would
//! make a new one from a name they don't know, so a typo would leave a stray
//! label behind. EO Mini looks each one up first and leaves off, saying why,
//! what it doesn't find or isn't let set. The pull request opens either way.
//!
//! An item takes the list from its base commit with its other settings. A
//! pull request that is already open is never relabelled: someone may have
//! changed its labels on purpose.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::shipped::forge::{Forge, Pr};

/// The longest label either forge takes (GitLab's limit; GitHub's is lower).
const MAX_LABEL: usize = 255;

/// Why this can't be a label on the list, if it can't.
pub fn problem(label: &str) -> Option<String> {
    let l = label.trim();
    let why = if l.is_empty() {
        "is empty"
    } else if l.contains(',') {
        "has a comma, which separates labels; give each label on its own"
    } else if l.chars().any(char::is_control) {
        "has a line break or another control character"
    } else if l.chars().count() > MAX_LABEL {
        "is longer than a label can be"
    } else {
        return None;
    };
    Some(format!(
        "A label in `pr_labels` (`{}`) {why}",
        l.escape_debug()
    ))
}

/// The labels as they're kept: trimmed, each once. Upper and lower case
/// stay, since GitLab tells them apart.
pub fn list(labels: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for l in labels {
        if let Some(why) = problem(l) {
            bail!("{why}");
        }
        if !out.iter().any(|o| o == l.trim()) {
            out.push(l.trim().to_string());
        }
    }
    Ok(out)
}

/// The list as a person types it: labels separated by commas, since a label
/// can have spaces. An empty text is an empty list.
pub fn parse(text: &str) -> Result<Vec<String>> {
    let labels: Vec<String> = text
        .split(',')
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    list(&labels)
}

/// The labels for a new pull request, looked up on its forge.
#[derive(Debug, Default)]
pub struct Labels {
    /// Those the repository has, as it writes them.
    pub known: Vec<String>,
    /// Those the pull request goes without, each with why.
    pub left_off: Vec<(String, String)>,
}

impl Labels {
    /// Looks each label up. Nothing here fails: a label that can't be
    /// looked up is left off like one that isn't there.
    pub fn look_up(forge: &dyn Forge, wanted: &[String]) -> Labels {
        let mut out = Labels::default();
        for l in wanted {
            let l = l.trim();
            if let Some(why) = problem(l) {
                out.left_off.push((l.to_string(), why));
                continue;
            }
            match forge.find_label(l) {
                Ok(Some(name)) => {
                    if !out.known.contains(&name) {
                        out.known.push(name);
                    }
                }
                Ok(None) => out.left_off.push((
                    l.to_string(),
                    "The repository has no such label, and EO Mini creates none. Create it there, or fix `pr_labels`.".into(),
                )),
                Err(e) => out
                    .left_off
                    .push((l.to_string(), format!("EO Mini couldn't look it up: {e:#}"))),
            }
        }
        out
    }

    /// Puts the known labels on a pull request EO Mini has just opened,
    /// where opening it didn't, and moves those that didn't stick to
    /// `left_off`. Never an error: the pull request is open by now.
    pub fn put_on(&mut self, forge: &dyn Forge, pr: &Pr) {
        if self.known.iter().all(|l| pr.labels.contains(l)) {
            return;
        }
        let (on, why) = match forge.label_new_pr(pr, &self.known) {
            Ok(on) => (
                on,
                format!(
                    "{} didn't put it on: the account EO Mini uses may not be allowed to set labels there, or another label took its place.",
                    forge.kind().label()
                ),
            ),
            Err(e) => (
                pr.labels.clone(),
                format!("{} refused it: {e:#}", forge.kind().label()),
            ),
        };
        let (on, off): (Vec<String>, Vec<String>) =
            self.known.drain(..).partition(|l| on.contains(l));
        self.known = on;
        self.left_off
            .extend(off.into_iter().map(|l| (l, why.clone())));
    }

    /// Adds what happened to `publish`'s entry: `labels`, and
    /// `labels_left_off` with why. Nothing when there were none to set.
    pub fn record(&self, entry: &mut Value) {
        if !self.known.is_empty() {
            entry["labels"] = json!(self.known);
        }
        if !self.left_off.is_empty() {
            entry["labels_left_off"] = self
                .left_off
                .iter()
                .map(|(label, why)| json!({ "label": label, "why": why }))
                .collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_separated_by_commas_and_keep_their_spaces_and_case() {
        assert_eq!(
            parse(" needs review, area/ui ,type::bug,, Bug,bug,needs review").unwrap(),
            ["needs review", "area/ui", "type::bug", "Bug", "bug"]
        );
        assert!(parse(" , ").unwrap().is_empty());
        // `none` can be a label like any other.
        assert_eq!(parse("none").unwrap(), ["none"]);
    }

    #[test]
    fn what_cant_be_a_label_is_refused() {
        let one = |l: &str| list(&[l.to_string()]);
        for (bad, why) in [
            ("", "is empty"),
            ("bug, ui", "has a comma"),
            ("two\nlines", "control character"),
            (&*"x".repeat(256), "longer"),
        ] {
            let e = one(bad).unwrap_err().to_string();
            assert!(e.contains(why) && e.contains("pr_labels"), "{bad}: {e}");
        }
        assert_eq!(one(" 🐛 bug ").unwrap(), ["🐛 bug"]);
    }
}
