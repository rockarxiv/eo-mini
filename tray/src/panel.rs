//! The panel the tray opens: the page with its look for each platform, and
//! the part that changes, drawn from an [`Overview`]. It shows; the one
//! thing to press is an item with a PR, which opens the PR in the browser.
//! The person answers in their agent session.
//!
//! The page never holds an address: a press sends the item's name to the
//! app, which looks its PR up in the overview it read ([`pr_to_open`]).

use eom::overview::{Card, Overview, Progress, ProjectView};

/// The look of the panel, one per platform, as in the mocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    /// macOS: a light popover under the menu bar.
    Mac,
    /// Windows: a light flyout above the taskbar.
    Windows,
    /// Linux: a dark popup under GNOME's top bar.
    Gnome,
}

impl Theme {
    pub fn native() -> Theme {
        if cfg!(target_os = "macos") {
            Theme::Mac
        } else if cfg!(windows) {
            Theme::Windows
        } else {
            Theme::Gnome
        }
    }

    fn class(self) -> &'static str {
        match self {
            Theme::Mac => "mac",
            Theme::Windows => "win",
            Theme::Gnome => "gnome",
        }
    }

    /// The panel's width in logical pixels, without the shadow around it.
    pub fn width(self) -> u32 {
        match self {
            Theme::Mac => 340,
            Theme::Windows | Theme::Gnome => 360,
        }
    }

    fn section(self, name: &str) -> String {
        match self {
            // macOS writes its section names in small capitals.
            Theme::Mac => name.to_uppercase(),
            Theme::Windows | Theme::Gnome => name.to_string(),
        }
    }
}

/// The transparent margin around the panel, in logical pixels, that holds
/// its shadow.
pub const MARGIN: u32 = 12;

/// The tallest the panel grows, in logical pixels; past it the list scrolls.
pub const MAX_HEIGHT: u32 = 560;

/// Escapes text for HTML.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// "Checked just now", "Checked 2 min ago", "Checked 3 h ago".
pub fn checked(checked_at_ms: i64, now_ms: i64) -> String {
    let mins = (now_ms - checked_at_ms).max(0) / 60_000;
    match mins {
        0 => "Checked just now".to_string(),
        1..=59 => format!("Checked {mins} min ago"),
        _ => format!("Checked {} h ago", mins / 60),
    }
}

/// The page the panel's webview loads once. [`body`] fills its `#panel`
/// through `eomRender`, which then reports the height the panel needs.
/// `windowed` draws it to fill an ordinary window, for a desktop with no
/// tray (`eom-tray --window`).
pub fn page(theme: Theme, windowed: bool) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
<style>{CSS}</style>
</head>
<body class="{class}{windowed}">
<div class="panel" id="panel" role="region" aria-label="EO Mini"></div>
<script>
document.addEventListener('contextmenu', function (e) {{ e.preventDefault(); }});
window.eomRender = function (html) {{
  var panel = document.getElementById('panel');
  panel.innerHTML = html;
  var height = Math.ceil(panel.getBoundingClientRect().height);
  if (window.ipc) {{ window.ipc.postMessage('height:' + height); }}
}};
function openPr(e) {{
  var card = e.target.closest ? e.target.closest('[data-item]') : null;
  if (card && window.ipc) {{ window.ipc.postMessage('open:' + card.getAttribute('data-item')); }}
}}
document.addEventListener('click', openPr);
document.addEventListener('keydown', function (e) {{ if (e.key === 'Enter') {{ openPr(e); }} }});
</script>
</body>
</html>
"#,
        class = theme.class(),
        windowed = if windowed { " windowed" } else { "" },
    )
}

/// The script that shows `overview` in the page.
pub fn render_script(overview: &Overview, theme: Theme, now_ms: i64) -> String {
    let html = body(overview, theme, now_ms);
    format!("window.eomRender({});", serde_json::Value::String(html))
}

/// What the page tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The height the panel needs, in logical pixels.
    Height(u32),
    /// The person pressed this item (its [`item_ref`]).
    Open(String),
}

impl Message {
    pub fn parse(body: &str) -> Option<Message> {
        let (kind, rest) = body.split_once(':')?;
        match kind {
            "height" => rest.trim().parse().ok().map(Message::Height),
            "open" => Some(Message::Open(rest.to_string())),
            _ => None,
        }
    }
}

/// An item's name in the page: keys are only unique in their project.
fn item_ref(project: &ProjectView, card: &Card) -> String {
    format!("{}/{}", project.id, card.key)
}

/// The address to open for a pressed item: its PR's page as EO Mini's store
/// has it, or nothing for an item without a PR or one no longer listed.
pub fn pr_to_open<'a>(overview: &'a Overview, item: &str) -> Option<&'a str> {
    overview.projects.iter().find_map(|p| {
        let card = p
            .needs_you
            .iter()
            .chain(&p.running)
            .find(|c| item_ref(p, c) == item)?;
        card.pr.as_ref().map(|pr| pr.url.as_str())
    })
}

/// The panel's inner HTML.
pub fn body(overview: &Overview, theme: Theme, now_ms: i64) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        r#"<header><span class="title">EO Mini</span><span class="sub">{}</span></header>"#,
        escape(&overview.summary())
    ));
    out.push_str(r#"<div class="list">"#);
    let projects = &overview.projects;
    let needs_you: Vec<_> = projects
        .iter()
        .flat_map(|p| p.needs_you.iter().map(move |c| (p, c)))
        .collect();
    let running: Vec<_> = projects
        .iter()
        .flat_map(|p| p.running.iter().map(move |c| (p, c)))
        .collect();
    if !needs_you.is_empty() {
        out.push_str(&format!(
            r#"<div class="section needs">{}</div>"#,
            theme.section("Needs you")
        ));
        for (p, c) in needs_you {
            out.push_str(&card(p, c, "card needs-card", "label needs-label"));
        }
    }
    out.push_str(&format!(
        r#"<div class="section running">{}</div>"#,
        theme.section("Running")
    ));
    if running.is_empty() {
        let none = if overview.projects.is_empty() {
            "No EO Mini projects yet."
        } else {
            "Nothing running."
        };
        out.push_str(&format!(r#"<div class="empty">{none}</div>"#));
    }
    for (p, c) in running {
        out.push_str(&card(p, c, "card run-card", "label"));
    }
    for p in &overview.problems {
        out.push_str(&format!(r#"<div class="problem">{}</div>"#, escape(p)));
    }
    out.push_str("</div>");
    out.push_str(&format!(
        r#"<footer><span>Answer in your agent session</span><span>{}</span></footer>"#,
        checked(overview.checked_at_ms, now_ms)
    ));
    out
}

fn card(project: &ProjectView, c: &Card, class: &str, label_class: &str) -> String {
    let press = match &c.pr {
        Some(pr) => format!(
            r#" data-item="{}" role="link" tabindex="0" title="Open PR #{}""#,
            escape(&item_ref(project, c)),
            pr.number
        ),
        None => String::new(),
    };
    let mut out = format!(
        r#"<div class="{class}"{press}><div class="row"><span class="key">{}</span><span class="{label_class}">{}</span></div><span class="item-title">{}</span>"#,
        escape(&c.key),
        escape(&c.label),
        escape(&c.title)
    );
    if let Some(p) = c.progress {
        out.push_str(&bar(p));
    }
    out.push_str("</div>");
    out
}

/// The progress bar: a segment per step on the pipeline's main line,
/// finished ones full, the current one lighter, the rest empty.
pub fn bar(p: Progress) -> String {
    let mut out = format!(
        r#"<div class="bar" role="img" aria-label="step {} of {}">"#,
        (p.done + 1).min(p.of),
        p.of
    );
    for i in 0..p.of {
        let class = if i < p.done {
            "seg done"
        } else if i == p.done {
            "seg now"
        } else {
            "seg"
        };
        out.push_str(&format!(r#"<span class="{class}"></span>"#));
    }
    out.push_str("</div>");
    out
}

/// The three looks, from the mocks. Each body class sets the colours and
/// type; the layout is shared.
const CSS: &str = r#"
html, body { margin: 0; padding: 0; background: transparent; overflow: hidden; }
body { padding: 12px; -webkit-user-select: none; user-select: none; cursor: default; }
.panel { display: flex; flex-direction: column; box-sizing: border-box; max-height: 560px; overflow: hidden; }
header { display: flex; justify-content: space-between; align-items: center; padding: 14px 16px 8px; }
header .title { font-weight: 600; }
header .sub { font-size: 12px; }
.list { padding: 0 8px 8px; display: flex; flex-direction: column; gap: 4px; overflow-y: auto; min-height: 0; }
.section { font-size: 12px; font-weight: 600; padding: 6px 8px 2px; }
.section.running { padding-top: 10px; }
.card { display: flex; flex-direction: column; gap: 6px; padding: 10px; border-radius: 6px; }
.needs-card { gap: 4px; }
.card[data-item] { cursor: pointer; }
.row { display: flex; justify-content: space-between; align-items: center; gap: 12px; }
.key { font-family: "JetBrains Mono", "SF Mono", Menlo, Consolas, "Cascadia Mono", "DejaVu Sans Mono", monospace; font-size: 12px; font-weight: 500; white-space: nowrap; }
.label { font-size: 12px; text-align: right; }
.needs-label { font-weight: 600; }
.item-title { font-size: 13px; overflow-wrap: anywhere; }
.bar { display: flex; gap: 3px; }
.seg { flex: 1; height: 4px; border-radius: 2px; }
.empty, .problem { font-size: 12px; padding: 6px 8px; }
footer { display: flex; justify-content: space-between; padding: 10px 16px; font-size: 12px; }

/* macOS menu bar popover */
.mac { font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", Inter, system-ui, sans-serif; }
.mac .panel { width: 340px; background: rgba(248,249,251,0.94); border-radius: 12px; border: 1px solid rgba(0,0,0,0.12); box-shadow: 0 10px 30px rgba(20,22,30,0.25); color: #1c1d21; }
.mac header { padding: 14px 16px 10px; }
.mac header .title { font-size: 13px; }
.mac header .sub, .mac .label, .mac footer, .mac .empty, .mac .problem { color: #5b5f6a; }
.mac .list { gap: 0; }
.mac .section { font-size: 11px; letter-spacing: 0.04em; padding: 8px 8px 4px; }
.mac .section.needs, .mac .needs-label { color: #8a4b00; }
.mac .section.running { color: #5b5f6a; padding-top: 12px; }
.mac .card { padding: 10px 8px; border-radius: 8px; }
.mac .needs-card { background: #fff6e8; }
.mac .needs-card + .needs-card { margin-top: 4px; }
.mac .card[data-item]:hover { background: rgba(0,0,0,0.05); }
.mac .needs-card[data-item]:hover { background: #fdeccf; }
.mac .label { font-size: 11px; }
.mac footer { border-top: 1px solid #eceef2; }
.mac .seg { background: #e3e6ec; }
.mac .seg.done { background: #2f5bd3; }
.mac .seg.now { background: #9bb1ec; }

/* Windows system tray flyout */
.win { font-family: "Segoe UI Variable", "Segoe UI", Inter, system-ui, sans-serif; }
.win .panel { width: 360px; background: rgba(243,243,243,0.96); border-radius: 8px; border: 1px solid rgba(0,0,0,0.1); box-shadow: 0 8px 24px rgba(0,0,0,0.22); color: #1a1a1a; }
.win header .title { font-size: 14px; }
.win header .sub, .win .label, .win footer, .win .section.running, .win .empty, .win .problem { color: #5c5c5c; }
.win .section.needs, .win .needs-label { color: #8a4b00; }
.win .card { background: #ffffff; }
.win .card[data-item]:hover { background: #f9f9f9; }
.win .needs-card { border-left: 3px solid #e8940c; }
.win footer { border-top: 1px solid #e0e0e0; }
.win .seg { background: #e3e6ec; }
.win .seg.done { background: #0067c0; }
.win .seg.now { background: #8fb8e3; }

/* GNOME top bar popup, dark */
.gnome { font-family: Cantarell, "Noto Sans", Ubuntu, Inter, system-ui, sans-serif; }
.gnome .panel { width: 360px; background: #2b2b2f; border-radius: 14px; border: 1px solid rgba(255,255,255,0.08); box-shadow: 0 8px 24px rgba(0,0,0,0.22); color: #f2f2f2; }
.gnome header .title { font-size: 14px; }
.gnome header .sub, .gnome .label, .gnome footer, .gnome .section.running, .gnome .empty, .gnome .problem { color: #b8b8bd; }
.gnome .section.needs, .gnome .needs-label { color: #f5b45a; }
.gnome .card { background: #38383d; }
.gnome .card[data-item]:hover { background: #404046; }
.gnome .needs-card { border-left: 3px solid #e8940c; }
.gnome footer { border-top: 1px solid #45454b; }
.gnome .seg { background: #505057; }
.gnome .seg.done { background: #78aeed; }
.gnome .seg.now { background: #3f5f86; }

/* `eom-tray --window`: the panel fills an ordinary window */
body.windowed { padding: 0; }
body.windowed .panel { border-radius: 0; border: 0; box-shadow: none; max-height: none; width: auto; }
body.mac.windowed { background: #f8f9fb; }
body.win.windowed { background: #f3f3f3; }
body.gnome.windowed { background: #2b2b2f; }
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use eom::overview::ProjectView;

    fn card(key: &str, title: &str, label: &str, progress: Option<Progress>) -> Card {
        Card {
            key: key.into(),
            title: title.into(),
            step: None,
            label: label.into(),
            progress,
            pr: None,
        }
    }

    fn with_pr(mut c: Card, number: i64) -> Card {
        let url = format!("https://github.com/rockarxiv/eo-mini/pull/{number}");
        c.pr = eom::overview::pr_page(Some(number), Some(&url));
        assert!(c.pr.is_some());
        c
    }

    /// The mocks' content: one item that needs the person, three running.
    pub fn mock() -> Overview {
        Overview {
            projects: vec![ProjectView {
                id: "p".into(),
                name: "eo-mini".into(),
                needs_you: vec![card(
                    "EOM-14",
                    "Item attachments",
                    "plan waiting for you",
                    None,
                )],
                running: vec![
                    card(
                        "EOM-15",
                        "Reuse the implementer across laps",
                        "implement · try 2 of 3",
                        Some(Progress { done: 1, of: 7 }),
                    ),
                    card(
                        "EOM-16",
                        "Plan step before implement",
                        "review",
                        Some(Progress { done: 2, of: 7 }),
                    ),
                    with_pr(
                        card(
                            "EOM-11",
                            "GitLab merge request labels",
                            "watching PR #93",
                            Some(Progress { done: 5, of: 7 }),
                        ),
                        93,
                    ),
                ],
            }],
            problems: vec![],
            checked_at_ms: 0,
        }
    }

    #[test]
    fn the_panel_shows_the_mocks_content() {
        let html = body(&mock(), Theme::Windows, 2 * 60_000 + 5_000);
        for want in [
            "EO Mini",
            "eo-mini · 4 active",
            ">Needs you<",
            "EOM-14",
            "plan waiting for you",
            "Item attachments",
            ">Running<",
            "implement · try 2 of 3",
            "watching PR #93",
            "Answer in your agent session",
            "Checked 2 min ago",
        ] {
            assert!(html.contains(want), "{want} missing from {html}");
        }
        // Needs you comes before running, and there's no control: the only
        // thing to press is the card of the item with a PR.
        assert!(html.find("EOM-14").unwrap() < html.find("EOM-15").unwrap());
        for none in ["<button", "<a ", "<input", "onclick", "<form"] {
            assert!(!html.contains(none), "{none} in {html}");
        }
        assert_eq!(html.matches("data-item=").count(), 1);
        assert!(html.contains(
            r#"<div class="card run-card" data-item="p/EOM-11" role="link" tabindex="0" title="Open PR #93">"#
        ));
        assert!(!html.contains("https://"), "{html}");
        // Each running card has its bar of seven segments.
        assert_eq!(html.matches(r#"class="bar""#).count(), 3);
        assert_eq!(html.matches("<span class=\"seg").count(), 21);
    }

    #[test]
    fn mac_writes_section_names_in_capitals() {
        let html = body(&mock(), Theme::Mac, 0);
        assert!(html.contains(">NEEDS YOU<") && html.contains(">RUNNING<"));
        assert!(html.contains("Checked just now"));
    }

    #[test]
    fn the_bar_marks_done_current_and_left() {
        let b = bar(Progress { done: 2, of: 4 });
        assert_eq!(b.matches(r#""seg done""#).count(), 2);
        assert_eq!(b.matches(r#""seg now""#).count(), 1);
        assert_eq!(b.matches(r#""seg""#).count(), 1);
        assert!(b.contains("step 3 of 4"));
    }

    #[test]
    fn a_pressed_item_opens_its_own_pr_and_nothing_else() {
        let mut o = mock();
        let url = |n: i64| format!("https://github.com/rockarxiv/eo-mini/pull/{n}");
        // Another project has an item with the same key, and one that needs
        // the person has a PR too.
        let mut other = o.projects[0].clone();
        other.id = "q".into();
        other.running[2] = with_pr(other.running[2].clone(), 7);
        other.needs_you[0] = with_pr(other.needs_you[0].clone(), 8);
        o.projects.push(other);
        assert_eq!(pr_to_open(&o, "p/EOM-11"), Some(url(93).as_str()));
        assert_eq!(pr_to_open(&o, "q/EOM-11"), Some(url(7).as_str()));
        assert_eq!(pr_to_open(&o, "q/EOM-14"), Some(url(8).as_str()));
        // No PR, no such item, or an address instead of an item.
        for none in [
            "p/EOM-14",
            "p/EOM-15",
            "p/EOM-99",
            "EOM-11",
            "",
            "https://evil.example/a/b/pull/93",
        ] {
            assert_eq!(pr_to_open(&o, none), None, "{none}");
        }
    }

    #[test]
    fn item_text_cannot_make_itself_pressable() {
        let mut o = mock();
        let trick = r#"x" data-item="p/EOM-11" title="https://evil.example"><a href="https://evil.example">"#;
        let c = &mut o.projects[0].running[0];
        (c.key, c.title, c.label) = (trick.into(), trick.into(), trick.into());
        let html = body(&o, Theme::Gnome, 0);
        assert_eq!(html.matches(r#" data-item=""#).count(), 1, "{html}");
        assert!(!html.contains("<a "), "{html}");
        // Even with a PR of its own, its name stays inside the attribute.
        let c = o.projects[0].running[0].clone();
        o.projects[0].running[0] = with_pr(c, 5);
        let html = body(&o, Theme::Gnome, 0);
        assert_eq!(html.matches(r#" data-item=""#).count(), 2, "{html}");
        assert!(
            html.contains(r#"data-item="p/x&quot; data-item=&quot;p/EOM-11&quot;"#),
            "{html}"
        );
    }

    #[test]
    fn the_page_sends_only_heights_and_pressed_items() {
        let parse = Message::parse;
        assert_eq!(parse("height:412"), Some(Message::Height(412)));
        assert_eq!(
            parse("open:p/EOM-11"),
            Some(Message::Open("p/EOM-11".into()))
        );
        for none in ["height:-1", "height:x", "run:rm", "EOM-11", ""] {
            assert_eq!(parse(none), None, "{none}");
        }
        for t in [Theme::Mac, Theme::Windows, Theme::Gnome] {
            let p = page(t, false);
            assert!(p.contains("postMessage('height:'") && p.contains("postMessage('open:'"));
        }
    }

    #[test]
    fn item_text_is_escaped() {
        let mut o = mock();
        o.projects[0].running[0].title = "<script>alert('x')</script> & co".into();
        o.problems.push("Can't read <web>.".into());
        let html = body(&o, Theme::Gnome, 0);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; co"));
        assert!(html.contains("Can&#39;t read &lt;web&gt;."));
        let js = render_script(&o, Theme::Gnome, 0);
        assert!(js.starts_with("window.eomRender(\"") && js.ends_with("\");"));
        assert!(!js.contains("</script>"));
    }

    #[test]
    fn empty_states() {
        let html = body(&Overview::default(), Theme::Mac, 0);
        assert!(html.contains("No projects yet"));
        assert!(html.contains("No EO Mini projects yet."));
        assert!(!html.contains("NEEDS YOU"));
        let mut o = mock();
        o.projects[0].needs_you.clear();
        o.projects[0].running.clear();
        let html = body(&o, Theme::Mac, 0);
        assert!(html.contains("eo-mini · 0 active") && html.contains("Nothing running."));
    }

    #[test]
    fn checked_reads_as_time_ago() {
        assert_eq!(checked(0, 59_000), "Checked just now");
        assert_eq!(checked(0, 60_000), "Checked 1 min ago");
        assert_eq!(checked(0, 125 * 60_000), "Checked 2 h ago");
        assert_eq!(checked(10, 0), "Checked just now");
    }

    #[test]
    fn each_theme_has_its_look() {
        for t in [Theme::Mac, Theme::Windows, Theme::Gnome] {
            let p = page(t, false);
            assert!(p.contains(&format!(r#"<body class="{}">"#, t.class())));
            assert!(p.contains(&format!(".{} .panel {{ width: {}px;", t.class(), t.width())));
            assert!(p.contains("Content-Security-Policy"));
        }
        assert!(page(Theme::Gnome, false).contains("background: #2b2b2f"));
        assert!(page(Theme::Gnome, true).contains(r#"<body class="gnome windowed">"#));
        // The page leaves room for the shadow the window is sized for.
        assert!(CSS.contains(&format!("body {{ padding: {MARGIN}px;")));
        assert!(CSS.contains(&format!("max-height: {MAX_HEIGHT}px;")));
    }
}
