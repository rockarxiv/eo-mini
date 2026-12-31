//! `pr_assignees`: whom `publish` assigns the pull requests it opens to.
//! When it isn't set, that is the person: the account `gh` or `glab` is
//! signed in as, on the computer that opens the pull request (`@me`). A list
//! names other people, and an empty one leaves new pull requests to nobody.
//!
//! People go on right after the pull request opens, in a call of their own,
//! so nothing about them can keep it from opening. Both forges drop without
//! a word whom they can't assign, so EO Mini reads their answer and notes
//! who isn't on it, with why.
//!
//! An item takes the setting from its base commit with its other settings. A
//! pull request that is already open keeps the assignees it has: someone may
//! have changed them on purpose.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::registry::{github_login, gitlab_username};
use crate::shipped::forge::{Forge, Pr};

/// The account `gh` or `glab` is signed in as. No username has an `@`.
pub const ME: &str = "@me";

/// The most people GitHub assigns to one pull request.
const MAX: usize = 10;

/// The name without an `@` in front.
fn bare(name: &str) -> &str {
    let name = name.trim();
    name.strip_prefix('@').unwrap_or(name)
}

fn is_me(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(ME)
}

/// Why this can't be a name on the list, if it can't.
pub fn problem(name: &str) -> Option<String> {
    if is_me(name) {
        return None;
    }
    let n = bare(name);
    let why = if n.eq_ignore_ascii_case("me") {
        format!("is somebody else's username; write \"{ME}\" for the account EO Mini uses")
    } else if github_login(n) || gitlab_username(n) {
        return None;
    } else {
        format!(
            "isn't a GitHub or GitLab username; name each person by username, or \"{ME}\" for the account EO Mini uses. Teams and apps can't be assigned"
        )
    };
    Some(format!("`{}` in `pr_assignees` {why}", name.trim()))
}

/// Everything wrong with a list, for `eom validate`.
pub fn problems(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = names.iter().filter_map(|n| problem(n)).collect();
    if names.len() > MAX {
        out.push(format!(
            "`pr_assignees` names {} people; a pull request can have at most {MAX}",
            names.len()
        ));
    }
    out
}

/// The list as it's kept: each name once, without the `@` in front of a
/// username. `none` or `nobody` alone is an empty list, since it would
/// otherwise be a stranger's account.
pub fn list(names: &[String]) -> Result<Vec<String>> {
    if let [one] = names
        && matches!(one.trim().to_ascii_lowercase().as_str(), "none" | "nobody")
    {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let n = if is_me(n) { ME } else { n.trim() };
        let n = if problem(n).is_none() && n != ME {
            bare(n)
        } else {
            n
        };
        if !has(&out, n) {
            out.push(n.to_string());
        }
    }
    if let Some(why) = problems(&out).first() {
        bail!("{why}");
    }
    Ok(out)
}

/// The setting as a person types it: usernames separated by commas or
/// spaces, or `none`. An empty text is no setting at all, which means `@me`.
pub fn parse(text: &str) -> Result<Option<Vec<String>>> {
    let names: Vec<String> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    list(&names).map(Some)
}

/// Whom the setting names: `@me` when there is none.
pub fn wanted(setting: Option<&[String]>) -> Vec<String> {
    setting.map_or_else(|| vec![ME.to_string()], <[String]>::to_vec)
}

/// Whether the name is on the list; neither forge tells upper and lower
/// case apart in usernames.
fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// The assignees for a new pull request, looked up on its forge.
#[derive(Debug, Default)]
pub struct Assignees {
    /// Those who can be assigned, by username.
    pub known: Vec<String>,
    /// Those the pull request goes without, each with why.
    pub left_off: Vec<(String, String)>,
}

impl Assignees {
    /// Looks each person up. Nothing here fails: somebody who can't be
    /// looked up is left off like somebody who can't be assigned.
    pub fn look_up(forge: &dyn Forge, wanted: &[String]) -> Assignees {
        let mut out = Assignees::default();
        for w in wanted {
            let found = if is_me(w) {
                // It can push here, which is enough to be assigned.
                forge.login().map(Some).map_err(|e| {
                    format!(
                        "EO Mini couldn't tell which account `{}` is signed in as: {e:#}. If that isn't a person's account, name somebody in `pr_assignees`, or set it to [] for nobody.",
                        forge.kind().cli()
                    )
                })
            } else if let Some(why) = problem(w) {
                Err(why)
            } else {
                forge
                    .find_assignee(bare(w))
                    .map_err(|e| format!("EO Mini couldn't look them up: {e:#}"))
            };
            match found {
                Ok(Some(name)) => {
                    if !has(&out.known, &name) {
                        out.known.push(name);
                    }
                }
                Ok(None) => out.left_off.push((
                    w.trim().to_string(),
                    format!(
                        "{} can't assign them here: there is no such account, or it has no access to the repository. Give it access, or fix `pr_assignees`.",
                        forge.kind().label()
                    ),
                )),
                Err(why) => out.left_off.push((w.trim().to_string(), why)),
            }
        }
        out
    }

    /// Assigns a pull request EO Mini has just opened to them, and moves
    /// those who aren't on it afterwards to `left_off`. Never an error: the
    /// pull request is open by now.
    pub fn put_on(&mut self, forge: &dyn Forge, pr: &Pr) {
        if self.known.iter().all(|n| has(&pr.assignees, n)) {
            return;
        }
        let label = forge.kind().label();
        let (on, why) = match forge.assign_new_pr(pr, &self.known) {
            Ok(on) => (
                on,
                format!(
                    "{label} didn't assign them: the account EO Mini uses may not be allowed to assign people there, or the {} can't have that many (one on GitLab Free).",
                    forge.kind().pr_word()
                ),
            ),
            Err(e) => (pr.assignees.clone(), format!("{label} refused it: {e:#}")),
        };
        let (on, off): (Vec<String>, Vec<String>) = self.known.drain(..).partition(|n| has(&on, n));
        self.known = on;
        self.left_off
            .extend(off.into_iter().map(|n| (n, why.clone())));
    }

    /// Adds what happened to `publish`'s entry: `assignees`, and
    /// `assignees_left_off` with why. Nothing when there was nobody to
    /// assign.
    pub fn record(&self, entry: &mut Value) {
        if !self.known.is_empty() {
            entry["assignees"] = json!(self.known);
        }
        if !self.left_off.is_empty() {
            entry["assignees_left_off"] = self
                .left_off
                .iter()
                .map(|(name, why)| json!({ "assignee": name, "why": why }))
                .collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_read_from_what_a_person_types() {
        let some = |s: &str| parse(s).unwrap().unwrap();
        assert_eq!(some("@Me, jane.doe @sam SAM"), ["@me", "jane.doe", "sam"]);
        for nobody in ["none", " Nobody "] {
            assert!(some(nobody).is_empty(), "{nobody}");
        }
        // Clearing the setting isn't the same as nobody.
        assert_eq!(parse(" ").unwrap(), None);
        assert_eq!(wanted(None), ["@me"]);
        assert!(wanted(Some(&[])).is_empty());
        assert_eq!(wanted(Some(&["sam".to_string()])), ["sam"]);
    }

    #[test]
    fn who_cant_be_assigned_is_refused() {
        for bad in ["acme/web-team", "review-app[bot]", "jöhn", "@@sam", "@"] {
            let e = parse(bad).unwrap_err().to_string();
            assert!(e.contains("username") && e.contains("pr_assignees"), "{e}");
        }
        // Somebody has the account `me`.
        for me in ["me", "sam, ME"] {
            let e = parse(me).unwrap_err().to_string();
            assert!(e.contains("\"@me\""), "{e}");
        }
        let eleven: Vec<String> = (0..11).map(|n| format!("p{n}")).collect();
        let e = list(&eleven).unwrap_err().to_string();
        assert!(e.contains("at most 10"), "{e}");
        assert_eq!(list(&eleven[1..]).unwrap().len(), 10);
    }
}
