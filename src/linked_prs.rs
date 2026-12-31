//! The links a new pull request opens with to those it builds on in other
//! repositories: work that spans repositories is one item per repository,
//! linked with `blocked_by`, so a reviewer of one pull request should find
//! the other.
//!
//! `publish` asks the other repository's forge how its pull request stands
//! and links one that is open or merged. A link shows the repository's name
//! to everyone who can read the description, so one that fewer people can
//! read than this one is never named there ([`may_name`]), nor is one whose
//! address the secret scan flags, `secret_patterns` included. What was left out
//! is noted in the entry with why, and never holds the pull request up.
//!
//! The links are written as the pull request opens and not changed later.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::secret_patterns::Compiled;
use crate::shipped::forge::{Forge, Kind, Pr, Remote, Visibility};

/// An item in another repository that this one waited for, as the store has
/// it when `publish` is queued.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LinkedItem {
    pub key: String,
    /// Its repository, by its name in the project.
    #[serde(default)]
    pub repo: String,
    /// Where its pull requests go, when EO Mini knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<Remote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// The pull request as EO Mini last saw it: `draft`, `open`, `closed` or
    /// `merged`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<String>,
    /// The item ended without success.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub abandoned: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Link {
    key: String,
    repo: String,
    url: String,
    merged: bool,
}

/// The links for a new pull request, looked up on their forges.
#[derive(Debug, Default)]
pub struct Links {
    shown: Vec<Link>,
    /// The items whose pull request isn't linked, each with why.
    left_off: Vec<(String, String)>,
}

impl Links {
    /// Looks each item's pull request up. Nothing here fails: one that
    /// can't be linked is left off. `forge` is this repository's client,
    /// `here` where it is and `own` the person's own secret patterns.
    pub fn look_up(
        forge: &dyn Forge,
        here: &Remote,
        items: &[LinkedItem],
        own: &Compiled,
    ) -> Links {
        let mut out = Links::default();
        if items.is_empty() {
            return out;
        }
        // Can't tell counts as public: then only public repositories are named.
        let ours = forge.visibility().unwrap_or(Visibility::Public);
        for item in items {
            match link(item, here, ours) {
                Ok(l) if !crate::scan::scan_text(&l.url, own).is_empty() => out.left_off.push((
                    item.key.clone(),
                    "The secret scan flags its pull request's address, so this pull request doesn't show it.".into(),
                )),
                Ok(l) => {
                    if !out.shown.iter().any(|s| s.url == l.url) {
                        out.shown.push(l);
                    }
                }
                Err(why) => out.left_off.push((item.key.clone(), why)),
            }
        }
        out
    }

    /// What goes above the description; empty without links. No word a
    /// forge closes things on ("closes", "fixes") may stand in it.
    pub fn text(&self) -> String {
        let Some(first) = self.shown.first() else {
            return String::new();
        };
        let several = self.shown.iter().any(|l| l.repo != first.repo);
        let mut out = format!(
            "This change builds on work in {}:\n\n",
            if several {
                "other repositories"
            } else {
                "another repository"
            }
        );
        for l in &self.shown {
            out.push_str(&format!(
                "- {} ({} when this one opened)\n",
                l.url,
                if l.merged {
                    "already merged"
                } else {
                    "not merged yet"
                }
            ));
        }
        out.push('\n');
        out
    }

    /// Adds what happened to `publish`'s entry: `linked_prs`, and
    /// `linked_prs_left_off` with why. Nothing when there were none.
    pub fn record(&self, entry: &mut Value) {
        if !self.shown.is_empty() {
            entry["linked_prs"] = self
                .shown
                .iter()
                .map(|l| json!({ "item": l.key, "url": l.url, "merged": l.merged }))
                .collect();
        }
        if !self.left_off.is_empty() {
            entry["linked_prs_left_off"] = self
                .left_off
                .iter()
                .map(|(item, why)| json!({ "item": item, "why": why }))
                .collect();
        }
    }
}

/// The link to `item`'s pull request, or why there is none.
fn link(item: &LinkedItem, here: &Remote, ours: Visibility) -> Result<Link, String> {
    let Some(number) = item.pr_number else {
        return Err("It had no pull request yet when this one opened.".into());
    };
    let remote = item.forge.as_ref().ok_or_else(|| {
        format!(
            "EO Mini can't tell where the pull requests of its repository {} go.",
            item.repo
        )
    })?;
    let there = remote.open().map_err(|e| format!("{e:#}"))?;

    // As its forge has it now, or as EO Mini last saw it when the forge
    // doesn't answer.
    let (url, merged, closed) = match there.pr(number) {
        Ok(Pr {
            url, merged, state, ..
        }) => (url, merged, state == "closed"),
        Err(_) => (
            item.pr_url.clone().unwrap_or_default(),
            item.pr_state.as_deref() == Some("merged"),
            item.pr_state.as_deref() == Some("closed"),
        ),
    };
    if !merged {
        if closed {
            return Err("Its pull request was closed without being merged.".into());
        }
        if item.abandoned {
            return Err("It ended without its pull request being merged.".into());
        }
    }
    if !is_page(number, &url) {
        return Err("Its pull request has no address EO Mini can link to.".into());
    }
    if ours != Visibility::Private {
        let theirs = there.visibility().map_err(|e| {
            format!("EO Mini couldn't check who can read {}, so this pull request doesn't name it: {e:#}", remote.repo)
        })?;
        if !may_name(here, ours, remote, theirs) {
            return Err(format!(
                "Fewer people can read {} than this repository, so this pull request doesn't name it.",
                remote.repo
            ));
        }
    }
    Ok(Link {
        key: item.key.clone(),
        repo: remote.repo.clone(),
        url,
        merged,
    })
}

/// Whether a pull request in `here` may name the repository `there`: only
/// when everyone who can read `here` could find `there` anyway. A private
/// repository's readers were let in one by one, so it may name any other the
/// person linked it with.
///
/// On another host, only a public repository on the forge's own site
/// (github.com, gitlab.com) counts as one everybody can read: "public" on a
/// company's server may mean everyone in the company. On GitHub, "internal"
/// means the members of the owner's own company, so there both need the same
/// owner.
fn may_name(here: &Remote, ours: Visibility, there: &Remote, theirs: Visibility) -> bool {
    if ours == Visibility::Private {
        return true;
    }
    if here.host.eq_ignore_ascii_case(&there.host) {
        let owner = |r: &Remote| r.repo.split('/').next().map(str::to_ascii_lowercase);
        let same_company = there.kind != Kind::Github || owner(here) == owner(there);
        return theirs >= ours && (theirs == Visibility::Public || same_company);
    }
    theirs == Visibility::Public && there.host.eq_ignore_ascii_case(there.kind.default_host())
}

/// Whether `url` is the pull request's own page (`overview::pr_page`), also
/// on a company's server that has only plain http.
fn is_page(number: i64, url: &str) -> bool {
    let https = match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_string(),
    };
    crate::overview::pr_page(Some(number), Some(&https)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kind: Kind, host: &str) -> Remote {
        Remote {
            kind,
            host: host.into(),
            repo: "acme/api".into(),
        }
    }

    fn shown(repo: &str, n: i64, merged: bool) -> Link {
        Link {
            key: format!("APP-{n}"),
            repo: repo.into(),
            url: format!("https://github.com/{repo}/pull/{n}"),
            merged,
        }
    }

    #[test]
    fn a_repository_fewer_people_can_read_is_not_named() {
        use Visibility::*;
        let github = at(Kind::Github, "github.com");
        let gitlab = at(Kind::Gitlab, "gitlab.com");
        let company = at(Kind::Gitlab, "gitlab.example.com");
        let other = Remote {
            repo: "other/api".into(),
            ..github.clone()
        };
        for (here, ours, there, theirs, want) in [
            (&github, Public, &github, Public, true),
            (&github, Public, &github, Internal, false),
            (&github, Public, &github, Private, false),
            (&github, Internal, &github, Public, true),
            (&github, Internal, &github, Internal, true),
            (&github, Internal, &github, Private, false),
            (&github, Internal, &other, Internal, false),
            (&github, Internal, &other, Public, true),
            (&company, Internal, &company, Internal, true),
            (&github, Private, &github, Private, true),
            (&github, Private, &company, Private, true),
            // From one site to another.
            (&github, Public, &gitlab, Public, true),
            (&github, Public, &gitlab, Private, false),
            (&company, Public, &github, Public, true),
            (&company, Internal, &github, Internal, false),
            // Everyone on the company's server isn't everyone.
            (&github, Public, &company, Public, false),
        ] {
            assert_eq!(
                may_name(here, ours, there, theirs),
                want,
                "{ours:?} on {} naming {theirs:?} on {}",
                here.host,
                there.host
            );
        }
    }

    #[test]
    fn the_text_lists_each_link_and_closes_nothing() {
        assert_eq!(Links::default().text(), "");
        let mut links = Links {
            shown: vec![shown("acme/api", 1, true)],
            left_off: Vec::new(),
        };
        assert_eq!(
            links.text(),
            "This change builds on work in another repository:\n\n- https://github.com/acme/api/pull/1 (already merged when this one opened)\n\n"
        );
        links.shown.push(shown("acme/api", 2, false));
        assert!(links.text().contains("in another repository:"));
        links.shown.push(shown("acme/db", 3, false));
        let text = links.text().to_lowercase();
        assert!(text.contains("in other repositories:"), "{text}");
        assert!(text.contains("pull/3 (not merged yet when"), "{text}");
        for word in ["clos", "fix", "resolv", "implement"] {
            assert!(!text.contains(word), "{text}");
        }
    }

    #[test]
    fn only_a_pull_requests_own_page_is_linked() {
        assert!(is_page(4, "https://github.com/acme/api/pull/4"));
        assert!(is_page(4, "http://git.local/a/b/c/-/merge_requests/4"));
        for bad in [
            "",
            "https://github.com/acme/api/pull/5",
            "https://github.com/acme/api/pull/4\n/merge",
            "file:///acme/api/pull/4",
        ] {
            assert!(!is_page(4, bad), "{bad}");
        }
    }
}
