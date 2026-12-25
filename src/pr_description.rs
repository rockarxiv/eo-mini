//! The description of the pull request EO Mini opens for an item: what
//! changed, why, and how it was tested, from what the item's workers and
//! checks recorded, rather than the item's raw text (which goes last, folded
//! away). A repository with its own pull request template gets that one
//! instead, filled in by the reviewer (`pr_template`). `eom:publish` adds its own footer and marker after it. The PR's
//! title starts with the item's reference: its outside ticket when it has
//! one, else EO Mini's own key.

use serde_json::Value;

/// What the item is called outside EO Mini: its outside ticket (a Jira key,
/// say) when one is set, else its own key.
pub fn reference<'a>(ticket: Option<&'a str>, key: &'a str) -> &'a str {
    match ticket.map(str::trim) {
        Some(t) if !t.is_empty() => t,
        _ => key,
    }
}

/// The item's PR title: `<reference>: <title>`, unless the title already
/// starts with the reference.
pub fn title(title: &str, reference: &str) -> String {
    let title = title.trim();
    let starts = title
        .get(..reference.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(reference))
        && !title[reference.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric());
    if starts || reference.is_empty() {
        title.to_string()
    } else {
        format!("{reference}: {title}")
    }
}

/// The most of one piece (a commit message, the notes, a summary, the
/// item's text) put in the description; GitHub caps a body at 65,536 characters.
const PIECE_LIMIT: usize = 8000;

/// What stands in for a piece the secret scan flags.
const LEFT_OUT: &str = "(Left out: it looks like it holds a secret.)";

/// The description for an item's new PR, from its title, its text, its
/// reference (see [`reference`]), the commit it publishes and the payloads
/// of its entries, oldest first.
///
/// The implementer's answers carry `commit_message`, `notes` and the
/// `verification` EO Mini ran on their commit; a reviewer's approval carries
/// `summary`. Without any implementer commit message, the description is the
/// item's text, as before.
pub fn describe(
    title: &str,
    body: &str,
    reference: &str,
    last_verified: Option<&str>,
    payloads: &[Value],
) -> String {
    let commits: Vec<&str> = {
        let mut out: Vec<&str> = Vec::new();
        for p in payloads {
            if p["verification"].is_object()
                && let Some(m) = p["commit_message"].as_str().map(str::trim)
                && !m.is_empty()
                && !out.contains(&m)
            {
                out.push(m);
            }
        }
        out
    };
    if commits.is_empty() {
        return body.trim().to_string();
    }

    let mut out = String::new();
    out.push_str("## What changed\n\n");
    if let [only] = commits.as_slice() {
        out.push_str(&piece(only));
        out.push('\n');
    } else {
        for m in &commits {
            let m = piece(m);
            let mut lines = m.lines();
            out.push_str(&format!("- {}\n", lines.next().unwrap_or_default()));
            for l in lines {
                if l.trim().is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(&format!("  {l}\n"));
                }
            }
        }
    }

    out.push_str("\n## Why\n\n");
    out.push_str(&piece(title.trim()));
    out.push('\n');
    if !body.trim().is_empty() {
        out.push_str(&format!("\nThe request ({reference}) is at the end.\n"));
    }

    // The checks on the commit this PR carries: the newest verification
    // of the last verified commit, or the newest of all.
    let verified = payloads
        .iter()
        .rev()
        .filter(|p| p["verification"]["checks"].is_array())
        .find(|p| last_verified.is_some_and(|c| p["verification"]["commit"].as_str() == Some(c)))
        .or_else(|| {
            payloads
                .iter()
                .rev()
                .find(|p| p["verification"]["checks"].is_array())
        });
    out.push_str("\n## How it was tested\n\n");
    match verified {
        Some(p) => {
            let commit = p["verification"]["commit"].as_str().unwrap_or_default();
            out.push_str(&format!(
                "EO Mini ran these checks on {} before pushing it:\n\n",
                if commit.is_empty() {
                    "the commit".to_string()
                } else {
                    format!("`{}`", &commit[..commit.len().min(12)])
                }
            ));
            for c in p["verification"]["checks"].as_array().into_iter().flatten() {
                let name = c["check"].as_str().unwrap_or("check");
                let mark = if c["ok"].as_bool() == Some(true) {
                    "passed"
                } else {
                    "didn't pass"
                };
                let note = c["note"].as_str().map(str::trim).unwrap_or_default();
                if note.is_empty() {
                    out.push_str(&format!("- {name}: {mark}\n"));
                } else {
                    out.push_str(&format!("- {name}: {}\n", piece(note)));
                }
            }
        }
        None => out.push_str("EO Mini has no record of checks on this commit.\n"),
    }
    let notes = payloads
        .iter()
        .rev()
        .find(|p| p["commit_message"].is_string() && p["verification"].is_object())
        .and_then(|p| p["notes"].as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty());
    if let Some(n) = notes {
        out.push_str("\nThe implementer's notes:\n\n");
        out.push_str(&quote(&piece(n)));
    }

    // The newest approval of each role that reviews: EO Mini's reviewer, and
    // the project's own roles, whose answers name them.
    let mut approvals: Vec<(&str, &str)> = Vec::new();
    for p in payloads.iter().rev().filter(|p| p["result"] == "approved") {
        // A group's summary holds each of its members' own, by name.
        let role = match p["members"].is_array() {
            true => "reviewers",
            false => p["role"].as_str().unwrap_or("reviewer"),
        };
        let summary = p["summary"].as_str().map(str::trim).unwrap_or_default();
        if !summary.is_empty() && !approvals.iter().any(|(r, _)| *r == role) {
            approvals.push((role, summary));
        }
    }
    if !approvals.is_empty() {
        out.push_str("\n## Review\n");
    }
    for (role, summary) in approvals.iter().rev() {
        out.push_str(&format!("\nEO Mini's {role} approved it:\n\n"));
        out.push_str(&quote(&piece(summary)));
    }

    if !body.trim().is_empty() {
        out.push_str(&format!(
            "\n<details>\n<summary>The request ({reference})</summary>\n\n{}\n\n</details>\n",
            piece(body.trim())
        ));
    }
    out.trim_end().to_string()
}

/// `text`, cut to the limit, or a line saying it was left out when the
/// secret scan flags it.
fn piece(text: &str) -> String {
    if !crate::scan::scan_text(text).is_empty() {
        return LEFT_OUT.to_string();
    }
    if text.len() <= PIECE_LIMIT {
        return text.to_string();
    }
    let mut end = PIECE_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[… cut]", &text[..end])
}

/// `text` as a Markdown block quote.
fn quote(text: &str) -> String {
    let mut out = String::new();
    for l in text.lines() {
        if l.trim().is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str(&format!("> {l}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn implemented(message: &str, commit: &str, notes: Option<&str>) -> Value {
        let mut v = json!({
            "result": "done",
            "commit_message": message,
            "verification": {
                "commit": commit,
                "checks": [
                    { "check": "commit", "ok": true, "note": "committed" },
                    { "check": "tests", "ok": true, "note": "`cargo test` passed" },
                ],
            },
        });
        if let Some(n) = notes {
            v["notes"] = json!(n);
        }
        v
    }

    #[test]
    fn without_an_implementer_commit_it_is_the_items_text() {
        assert_eq!(
            describe("Title", "  The body.\n", "APP-1", None, &[]),
            "The body."
        );
    }

    #[test]
    fn each_role_that_approved_is_named_once_with_its_newest_words() {
        let payloads = vec![
            implemented("Add a greeting", "abc123abc123abc123", None),
            json!({ "result": "approved", "summary": "First look." }),
            json!({ "result": "approved", "role": "security-reviewer", "summary": "No new input." }),
            json!({ "result": "approved", "summary": "Second look." }),
            json!({ "result": "approved", "role": "security-reviewer", "summary": "Still none." }),
        ];
        let d = describe("Add a greeting", "", "APP-1", None, &payloads);
        assert!(
            d.contains(
                "## Review\n\nEO Mini's reviewer approved it:\n\n> Second look.\n\nEO Mini's security-reviewer approved it:\n\n> Still none."
            ),
            "{d}"
        );
        assert!(
            !d.contains("First look") && !d.contains("No new input"),
            "{d}"
        );
    }

    #[test]
    fn it_says_what_changed_why_and_how_it_was_tested() {
        let payloads = vec![
            implemented(
                "Add a greeting\n\nWrites hello.txt with a greeting.",
                "abc123abc123abc123",
                Some("Ran the whole suite."),
            ),
            json!({ "result": "approved", "summary": "Small and correct." }),
        ];
        let d = describe(
            "Add a greeting",
            "Please add a greeting file.",
            "APP-1",
            Some("abc123abc123abc123"),
            &payloads,
        );
        assert!(
            d.starts_with("## What changed\n\nAdd a greeting\n\nWrites hello.txt"),
            "{d}"
        );
        assert!(
            d.contains("## Why\n\nAdd a greeting\n\nThe request (APP-1) is at the end."),
            "{d}"
        );
        assert!(
            d.contains("EO Mini ran these checks on `abc123abc123` before pushing it"),
            "{d}"
        );
        assert!(d.contains("- tests: `cargo test` passed"), "{d}");
        assert!(d.contains("> Ran the whole suite."), "{d}");
        assert!(d.contains("## Review"), "{d}");
        assert!(d.contains("> Small and correct."), "{d}");
        assert!(d.contains("<summary>The request (APP-1)</summary>"), "{d}");
        assert!(d.contains("Please add a greeting file."), "{d}");
    }

    #[test]
    fn several_rounds_list_each_commit_and_test_the_last_verified_one() {
        let mut merge = json!({ "verification": {
            "commit": "fff000fff000",
            "checks": [{ "check": "tests", "ok": true, "note": "`sh t.sh` passed on the merge" }],
        }});
        merge["result"] = json!("synced");
        let payloads = vec![
            implemented("First try", "aaa", None),
            implemented("Fix the review's point\n\nRenames the file.", "bbb", None),
            merge,
        ];
        let d = describe("T", "", "APP-2", Some("fff000fff000"), &payloads);
        assert!(
            d.contains("- First try\n- Fix the review's point\n\n  Renames the file."),
            "{d}"
        );
        assert!(d.contains("`sh t.sh` passed on the merge"), "{d}");
        assert!(!d.contains("<details>"), "{d}");
        assert!(!d.contains("is at the end"), "{d}");
    }

    #[test]
    fn a_piece_that_looks_like_a_secret_is_left_out() {
        let token = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3rS5tU7vW9xY1zA2b4C");
        let notes = format!("Used token {token} to test.");
        let payloads = vec![implemented("Add the client", "aaa", Some(&notes))];
        let d = describe("T", "", "APP-3", Some("aaa"), &payloads);
        assert!(!d.contains("ghp_"), "{d}");
        assert!(d.contains(LEFT_OUT), "{d}");
    }

    #[test]
    fn the_title_starts_with_the_ticket_or_else_the_key() {
        assert_eq!(reference(Some("PROJ-123"), "EOMINI-5"), "PROJ-123");
        assert_eq!(reference(Some("  "), "EOMINI-5"), "EOMINI-5");
        assert_eq!(reference(None, "EOMINI-5"), "EOMINI-5");
        assert_eq!(
            title(" Add a greeting ", "PROJ-123"),
            "PROJ-123: Add a greeting"
        );
        // Not twice, whatever the case or what follows it.
        assert_eq!(
            title("PROJ-123: Add a greeting", "PROJ-123"),
            "PROJ-123: Add a greeting"
        );
        assert_eq!(
            title("proj-123 Add a greeting", "PROJ-123"),
            "proj-123 Add a greeting"
        );
        assert_eq!(title("PROJ-123", "PROJ-123"), "PROJ-123");
        // A longer key that only starts the same way is another one.
        assert_eq!(
            title("PROJ-1234 fix", "PROJ-123"),
            "PROJ-123: PROJ-1234 fix"
        );
    }
}
