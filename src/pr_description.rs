//! The description of the pull request EO Mini opens for an item: what
//! changed, why, and how it was tested, from what the item's workers and
//! checks recorded, rather than the item's raw text (which goes last, folded
//! away). A repository with its own pull request template gets that one
//! instead, filled in by the reviewer (`pr_template`). `eom:publish` adds its own footer and marker after it. The PR's
//! title starts with the item's reference: its outside ticket when it has
//! one, else EO Mini's own key. A repository whose CI checks titles sets its
//! own format instead (`pr_title`, see [`title_as`]).

use serde_json::Value;

use crate::secret_patterns::Compiled;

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
    if reference.is_empty() || after_start(title, reference).is_some() {
        title.to_string()
    } else {
        format!("{reference}: {title}")
    }
}

/// What follows `start` in `text`, when `text` starts with it (case
/// ignored) and it doesn't end in the middle of a word or number there:
/// `APP-1` doesn't start `APP-12`.
fn after_start<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let head = text.get(..start.len())?;
    let rest = &text[start.len()..];
    let mid_word =
        start.ends_with(char::is_alphanumeric) && rest.starts_with(char::is_alphanumeric);
    (head.eq_ignore_ascii_case(start) && !mid_word).then_some(rest)
}

/// What comes before `end` in `text`, as [`after_start`] from the other side.
fn before_end<'a>(text: &'a str, end: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(end.len())?;
    let tail = text.get(at..)?;
    let rest = &text[..at];
    let mid_word = end.starts_with(char::is_alphanumeric) && rest.ends_with(char::is_alphanumeric);
    (tail.eq_ignore_ascii_case(end) && !mid_word).then_some(rest)
}

/// In a `pr_title` format, the item's own title.
const TITLE: &str = "{title}";
/// In a `pr_title` format, the item's reference (see [`reference`]).
const TICKET: &str = "{ticket}";
/// The longest `pr_title` format.
const FORMAT_LIMIT: usize = 100;
/// The longest title a format makes: GitLab takes 255 characters, with the
/// `Draft: ` it puts in front of a draft's, and GitHub 256.
const TITLE_LIMIT: usize = 248;

/// Why `format` can't be a repository's `pr_title`, for the person, or
/// `None` when it can.
pub fn format_problem(format: &str) -> Option<String> {
    let bad = |why: &str| {
        Some(format!(
            "`{}` can't be the pull request title format (pr_title): {why}. Write it like \"feat: {{title}} ({{ticket}})\", where {{title}} is the item's title and {{ticket}} its outside ticket or else its key",
            format.escape_debug()
        ))
    };
    if format.chars().any(char::is_control) {
        return bad("it must be one line of plain text");
    }
    if format.chars().count() > FORMAT_LIMIT {
        return bad(&format!("it's longer than {FORMAT_LIMIT} characters"));
    }
    if format
        .replace(TITLE, "")
        .replace(TICKET, "")
        .contains(['{', '}'])
    {
        return bad("the only placeholders are {title} and {ticket}, in single braces");
    }
    match format.matches(TITLE).count() {
        0 => return bad("it leaves out {title}, so every pull request would be called the same"),
        1 => {}
        _ => return bad("it has {title} more than once"),
    }
    if crate::shipped::forge::gitlab::undraft(format) != format.trim_start() {
        return bad(
            "it starts with a draft mark, which would make every GitLab merge request a draft",
        );
    }
    None
}

/// The item's PR title in the repository's own format (`pr_title`):
/// `feat: {title} ({ticket})` gives `feat: Add a greeting (APP-1)`. Without
/// a format, or with one that has a problem, it's [`title`].
///
/// What the item's title already says isn't said twice: the words the format
/// puts before or after it, or its reference in front, where the format has
/// a place for that. A long title is cut to what the forges take.
pub fn title_as(format: Option<&str>, item_title: &str, reference: &str) -> String {
    let Some((before, after)) = format
        .map(str::trim)
        .filter(|f| format_problem(f).is_none())
        .and_then(|f| f.split_once(TITLE))
    else {
        return title(item_title, reference);
    };
    let names_ticket = before.contains(TICKET) || after.contains(TICKET);
    let (before, after) = (
        before.replace(TICKET, reference),
        after.replace(TICKET, reference),
    );
    let words = |s: &str| s.contains(char::is_alphanumeric);

    let mut own = item_title.trim();
    if words(&before)
        && let Some(rest) = after_start(own, before.trim())
    {
        own = rest.trim_start();
    }
    if words(&after)
        && let Some(rest) = before_end(own, after.trim())
    {
        own = rest.trim_end();
    }
    if names_ticket
        && !reference.is_empty()
        && let Some(rest) = after_start(own, reference)
    {
        let rest = rest.trim_start();
        own = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    }
    if own.is_empty() {
        own = item_title.trim();
    }

    let room = TITLE_LIMIT.saturating_sub(before.chars().count() + after.chars().count());
    let own = if own.chars().count() <= room {
        own.to_string()
    } else {
        let cut: String = own.chars().take(room.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    };
    format!("{before}{own}{after}").trim().to_string()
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
/// `summary`. A piece the secret scan flags, `own` patterns included, is left
/// out. Without any implementer commit message, the description is the
/// item's text, unless the scan flags it.
pub fn describe(
    title: &str,
    body: &str,
    reference: &str,
    last_verified: Option<&str>,
    payloads: &[Value],
    own: &Compiled,
) -> String {
    let piece = |text: &str| piece(text, own);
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
        let body = body.trim();
        return match crate::scan::scan_text(body, own).is_empty() {
            true => body.to_string(),
            false => LEFT_OUT.to_string(),
        };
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
fn piece(text: &str, own: &Compiled) -> String {
    if !crate::scan::scan_text(text, own).is_empty() {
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

    fn none() -> Compiled {
        Compiled::default()
    }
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
    fn a_format_puts_the_items_title_and_reference_where_it_says() {
        let f = Some("feat: {title} ({ticket})");
        for (format, item, want) in [
            (f, "Add a greeting", "feat: Add a greeting (APP-1)"),
            (Some("{title}"), " Add a greeting ", "Add a greeting"),
            (
                Some("[{ticket}] {title}"),
                "Add a greeting",
                "[APP-1] Add a greeting",
            ),
            (
                Some("feat({ticket}): {title}"),
                "Add a greeting",
                "feat(APP-1): Add a greeting",
            ),
            // The type comes from the item's own title.
            (
                Some("{title} ({ticket})"),
                "fix: Greet by name",
                "fix: Greet by name (APP-1)",
            ),
            // Braces in an item's title are only text.
            (f, "Use {ticket} here", "feat: Use {ticket} here (APP-1)"),
            // No format, or one that can't be used: as without the setting.
            (None, "Add a greeting", "APP-1: Add a greeting"),
            (
                Some("feat: {ticket}"),
                "Add a greeting",
                "APP-1: Add a greeting",
            ),
        ] {
            assert_eq!(title_as(format, item, "APP-1"), want, "{format:?} {item}");
        }
    }

    #[test]
    fn a_format_says_nothing_twice() {
        let f = Some("feat: {title} ({ticket})");
        for (format, item, want) in [
            (f, "feat: Add a greeting", "feat: Add a greeting (APP-1)"),
            (f, "Feat:add it (app-1)", "feat: add it (APP-1)"),
            (f, "APP-1: Add a greeting", "feat: Add a greeting (APP-1)"),
            (f, "app-1 Add a greeting", "feat: Add a greeting (APP-1)"),
            (
                f,
                "APP-12: Add a greeting",
                "feat: APP-12: Add a greeting (APP-1)",
            ),
            (f, "Feature flags", "feat: Feature flags (APP-1)"),
            (f, "APP-1", "feat: APP-1 (APP-1)"),
            // The format has no place for the reference, so it stays.
            (
                Some("feat: {title}"),
                "APP-1: Add a greeting",
                "feat: APP-1: Add a greeting",
            ),
            // Punctuation alone isn't something said already.
            (Some("[{title}]"), "[api] Greet", "[[api] Greet]"),
            (Some("web {title}"), "Webhooks", "web Webhooks"),
            (Some("{title} é"), "Café", "Café é"),
        ] {
            assert_eq!(title_as(format, item, "APP-1"), want, "{format:?} {item}");
        }
    }

    #[test]
    fn a_long_title_is_cut_and_keeps_what_the_format_adds() {
        let item = "ü".repeat(200);
        let ticket = "T".repeat(60);
        let t = title_as(Some("feat: {title} ({ticket})"), &item, &ticket);
        assert_eq!(t.chars().count(), TITLE_LIMIT, "{t}");
        assert!(
            t.starts_with("feat: ü") && t.ends_with(&format!("… ({ticket})")),
            "{t}"
        );
    }

    #[test]
    fn a_format_that_cant_be_used_says_why() {
        for ok in [
            "{title}",
            "feat: {title} ({ticket})",
            "[{ticket}] {title}",
            "Drafting: {title}",
        ] {
            assert_eq!(format_problem(ok), None, "{ok}");
        }
        for (bad, why) in [
            ("", "leaves out {title}"),
            ("feat: {ticket}", "leaves out {title}"),
            ("{title} {title}", "more than once"),
            ("{type}: {title}", "only placeholders"),
            ("feat: {{title}}", "only placeholders"),
            ("feat: {title", "only placeholders"),
            ("feat:\n{title}", "one line"),
            ("Draft: {title}", "draft mark"),
            ("[draft] {title}", "draft mark"),
        ] {
            let p = format_problem(bad).unwrap_or_default();
            assert!(p.contains(why), "{bad}: {p}");
        }
        assert!(format_problem(&format!("{}{{title}}", "x".repeat(100))).is_some());
    }

    #[test]
    fn without_an_implementer_commit_it_is_the_items_text() {
        assert_eq!(
            describe("Title", "  The body.\n", "APP-1", None, &[], &none()),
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
        let d = describe("Add a greeting", "", "APP-1", None, &payloads, &none());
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
            &none(),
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
        let d = describe("T", "", "APP-2", Some("fff000fff000"), &payloads, &none());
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
        let d = describe("T", "", "APP-3", Some("aaa"), &payloads, &none());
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

    #[test]
    fn a_piece_with_a_match_of_the_persons_own_pattern_is_left_out() {
        let own = Compiled::new(&[crate::secret_patterns::SecretPattern {
            name: "internal-host".into(),
            pattern: r"[a-z0-9]+\.corp\.example".into(),
        }])
        .unwrap();
        let payloads = vec![implemented(
            "Read the queue",
            "aaa",
            Some("Checked against queue1.corp.example."),
        )];
        let d = describe("T", "", "APP-3", Some("aaa"), &payloads, &own);
        assert!(!d.contains("corp.example"), "{d}");
        assert!(d.contains(LEFT_OUT) && d.contains("Read the queue"), "{d}");
        let d = describe("T", "", "APP-3", Some("aaa"), &payloads, &none());
        assert!(d.contains("queue1.corp.example"), "{d}");
        let d = describe("T", "On queue1.corp.example.", "APP-3", None, &[], &own);
        assert_eq!(d, LEFT_OUT);
    }
}
