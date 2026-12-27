//! `act_on_comments_from`: the people and bots, by username, whose comments
//! and reviews on a pull request `watch-pr` turns into work besides those of
//! everyone who can push to the repository. The list only adds: who can push
//! counts whether or not it's set, and anyone else is still only recorded.
//!
//! An item takes it from its base commit with its other settings, so a pull
//! request can't put its own author on the list. It has nothing to do with
//! `reviewers`, the people EO Mini asks for a review.

use anyhow::{Result, bail};

use crate::registry::{github_login, gitlab_username};

/// What GitHub's API puts after an app's name. No account can have it in
/// its own, so it tells an app from a person with the same name.
const APP: &str = "[bot]";

/// The name without an `@` in front.
fn bare(name: &str) -> &str {
    let name = name.trim();
    name.strip_prefix('@').unwrap_or(name)
}

/// Why this can't be a name on the list, if it can't.
pub fn problem(name: &str) -> Option<String> {
    let n = bare(name);
    let ok = match n.strip_suffix(APP) {
        Some(app) => github_login(app),
        None => github_login(n) || gitlab_username(n),
    };
    (!ok).then(|| {
        format!(
            "`{}` in `act_on_comments_from` isn't a GitHub or GitLab username; name each person or bot by username, and a GitHub app as `name{APP}`",
            name.trim()
        )
    })
}

/// The list as a person types it: usernames separated by commas or spaces.
/// An empty text is an empty list, and so is `none` or `nobody`, which would
/// otherwise put a stranger's account on it.
pub fn parse(text: &str) -> Result<Vec<String>> {
    if matches!(text.trim().to_ascii_lowercase().as_str(), "none" | "nobody") {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = Vec::new();
    for word in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        if let Some(why) = problem(word) {
            bail!("{why}");
        }
        if !names(&out, word) {
            out.push(bare(word).to_string());
        }
    }
    Ok(out)
}

/// Whether the list names the author of a comment, exactly but for upper
/// and lower case, which neither forge tells apart in usernames.
pub fn names(list: &[String], author: &str) -> bool {
    !author.is_empty() && list.iter().any(|n| bare(n).eq_ignore_ascii_case(author))
}

/// For the author of a comment the list doesn't name: the name on it that
/// was probably meant for them, an app's without its `[bot]`.
pub fn near_miss<'a>(list: &'a [String], author: &str) -> Option<&'a str> {
    let app = author.strip_suffix(APP)?;
    list.iter()
        .map(|n| bare(n))
        .find(|n| n.eq_ignore_ascii_case(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_read_from_what_a_person_types() {
        assert_eq!(
            parse("@jane.doe, review-app[bot]  Sam JANE.DOE").unwrap(),
            ["jane.doe", "review-app[bot]", "Sam"]
        );
        for nobody in ["", " None ", "nobody"] {
            assert!(parse(nobody).unwrap().is_empty(), "{nobody}");
        }
        for bad in [
            "acme/web-team",
            "[bot]",
            "review-app [bot]",
            "review.app[bot]",
            "review-app[bot][bot]",
            "a;b",
            "jöhn",
            "*",
        ] {
            let e = parse(bad).unwrap_err().to_string();
            assert!(e.contains("name[bot]"), "{bad}: {e}");
        }
    }

    #[test]
    fn an_app_and_an_account_of_the_same_name_are_two() {
        let list = |s: &str| parse(s).unwrap();
        assert!(names(&list("Review-App[bot]"), "review-app[bot]"));
        assert!(!names(&list("review-app[bot]"), "review-app"));
        assert!(!names(&list("review-app"), "review-app[bot]"));
        assert!(!names(&list("review-app"), "review-app2"));
        assert!(names(&["@jane".to_string()], "Jane"));
        assert!(!names(&["@".to_string()], ""));
        assert_eq!(
            near_miss(&list("sam, Review-App"), "review-app[bot]"),
            Some("Review-App")
        );
        assert_eq!(near_miss(&list("review-app[bot]"), "review-app"), None);
        assert_eq!(near_miss(&list("sam"), "review-app[bot]"), None);
    }
}
