//! The pipeline file format (plan §5).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A route target meaning "the step that sent the item here".
pub const RETURN: &str = "$return";

/// Results the system produces, rather than an action or a script.
pub const NEEDS_INPUT: &str = "needs_input";
pub const FAILED: &str = "failed";
pub const VERIFY_FAILED: &str = "verify_failed";
pub const ATTEMPTS_EXHAUSTED: &str = "attempts_exhausted";
pub const CYCLES_EXHAUSTED: &str = "cycles_exhausted";
pub const TIMED_OUT: &str = "timed_out";
/// A watch script's "nothing new"; never a result, never routed.
pub const WAITING: &str = "waiting";

pub const SYSTEM_RESULTS: &[&str] = &[
    NEEDS_INPUT,
    FAILED,
    VERIFY_FAILED,
    ATTEMPTS_EXHAUSTED,
    CYCLES_EXHAUSTED,
    TIMED_OUT,
    WAITING,
];

/// Person results that retry what failed; they must route to `$return` when
/// the person step is reached from more than one step.
pub const RETRY_STYLE_RESULTS: &[&str] = &["retry", "allow_finding"];

/// The checks a `verify:` list may name (plan §7).
pub const VERIFY_CHECKS: &[&str] = &[
    "commit",
    "staged-files",
    "secret-scan",
    "no-rule-edits",
    "agent-config-edits",
    "tests",
];

/// The roles an agent step may name: the workers the shipped agent
/// definitions cover, and the driver itself.
pub const ROLES: &[&str] = &["implementer", "reviewer", "planner", DRIVER_ROLE];

/// The role of a step the driver (the agent session itself) does, with no
/// worker: `next` answers `driver_step` for it, and the driver reads the
/// brief, does the step in its own session and submits.
pub const DRIVER_ROLE: &str = "driver";

/// The shipped roles a `group` step's members may have, beside the
/// project's own that edit nothing. They only read: agents editing one
/// worktree at the same time would undo each other's work.
pub const GROUP_ROLES: &[&str] = &["reviewer", "planner"];

/// How many members a `group` step may have. Hosts cap how many agents one
/// session runs at a time, so a larger group would only queue.
pub const GROUP_SIZE: std::ops::RangeInclusive<usize> = 2..=8;

/// The results of a review, and the only pair a `group` step combines
/// without `precedence`: it approves only when every member does.
pub const APPROVED: &str = "approved";
pub const CHANGES_REQUESTED: &str = "changes_requested";

/// Results of the actions whose answer is a plan the person decides on. A
/// person step reads one plan, so a `group` step can't give them.
pub const PLAN_RESULTS: &[&str] = &["planned", "planned_change", "planned_reply"];

/// What a `done` step's `cleanup:` may name.
pub const CLEANUPS: &[&str] = &["worktree", "branch"];

pub const OUTCOMES: &[&str] = &["success", "abandoned"];

pub const DEFAULT_MAX_CYCLES: u32 = 6;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// How many `retry` and `rework` choices the driver may make on a failed job
/// since the person last decided (plan §12).
pub const DEFAULT_AGENT_TRIES: u32 = 3;
/// Above this, `eom validate` warns that `agent_tries` is a budget, not a backstop.
pub const MAX_AGENT_TRIES: u32 = 10;

/// What the driver may answer on a failed job it judges (plan §12).
pub const AGENT_RETRY: &str = "retry";
pub const AGENT_REWORK: &str = "rework";
pub const ASK_PERSON: &str = "ask_person";
pub const AGENT_RESULTS: &[&str] = &[AGENT_RETRY, AGENT_REWORK, ASK_PERSON];
pub const DEFAULT_WATCH_EVERY: &str = "10m";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pipeline {
    pub name: String,
    #[serde(default)]
    pub max_cycles: Option<u32>,
    /// The driver's `retry` and `rework` choices on failed jobs allowed since
    /// the person last decided (plan §12); 0 turns agent judgment off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_tries: Option<u32>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

impl Pipeline {
    pub fn parse(src: &str) -> Result<Pipeline, serde_yaml_ng::Error> {
        serde_yaml_ng::from_str(src)
    }

    pub fn max_cycles(&self) -> u32 {
        self.max_cycles.unwrap_or(DEFAULT_MAX_CYCLES)
    }

    pub fn agent_tries(&self) -> u32 {
        self.agent_tries.unwrap_or(DEFAULT_AGENT_TRIES)
    }

    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    pub kind: String,
    // agent
    pub role: Option<String>,
    pub action: Option<String>,
    pub isolation: Option<String>,
    // agent and script
    pub verify: Option<Vec<String>>,
    pub max_attempts: Option<u32>,
    // agent, script and watch: `false` keeps this step's failed jobs with the
    // person; the driver never judges them (plan §12)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_judges: Option<bool>,
    // group
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<Member>>,
    /// Which result a group answers when its members' results differ: the
    /// first of these that any member gave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precedence: Option<Vec<String>>,
    // script and watch
    pub run: Option<String>,
    // watch
    pub every: Option<String>,
    pub give_up_after: Option<String>,
    // person
    pub question: Option<String>,
    pub results: Option<Vec<String>>,
    // done
    pub outcome: Option<String>,
    pub cleanup: Option<Vec<String>>,
    #[serde(default)]
    pub routes: BTreeMap<String, String>,
}

/// One agent's part of a `group` step: a worker of its own, started at the
/// same time as the others.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub id: String,
    pub role: Option<String>,
    pub action: Option<String>,
    /// What this member does beyond its action's brief, or which part of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl Step {
    /// A group's members, none for any other step.
    pub fn members(&self) -> &[Member] {
        self.members.as_deref().unwrap_or_default()
    }

    pub fn member(&self, id: &str) -> Option<&Member> {
        self.members().iter().find(|m| m.id == id)
    }

    /// The step as one worker sees it: itself, or for a group's member an
    /// agent step with that member's role and action.
    pub fn for_worker(&self, member: Option<&str>) -> Option<Step> {
        let Some(id) = member else {
            return Some(self.clone());
        };
        let m = self.member(id)?;
        Some(Step {
            role: m.role.clone(),
            action: m.action.clone(),
            members: None,
            precedence: None,
            ..self.clone()
        })
    }

    /// The one result a group answers for its members' results.
    pub fn combine<'a>(&'a self, results: &[&'a str]) -> Option<&'a str> {
        let first = *results.first()?;
        if results.iter().all(|r| *r == first) {
            return Some(first);
        }
        match &self.precedence {
            Some(order) => order
                .iter()
                .map(String::as_str)
                .find(|r| results.contains(r)),
            None => [CHANGES_REQUESTED, APPROVED]
                .into_iter()
                .find(|r| results.contains(r)),
        }
    }

    pub fn kind(&self) -> Option<Kind> {
        Kind::parse(&self.kind)
    }

    /// The fields this step sets, by name, for checking they suit its kind.
    pub fn fields_set(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        let mut add = |set: bool, name: &'static str| {
            if set {
                f.push(name);
            }
        };
        add(self.role.is_some(), "role");
        add(self.action.is_some(), "action");
        add(self.isolation.is_some(), "isolation");
        add(self.verify.is_some(), "verify");
        add(self.max_attempts.is_some(), "max_attempts");
        add(self.agent_judges.is_some(), "agent_judges");
        add(self.members.is_some(), "members");
        add(self.precedence.is_some(), "precedence");
        add(self.run.is_some(), "run");
        add(self.every.is_some(), "every");
        add(self.give_up_after.is_some(), "give_up_after");
        add(self.question.is_some(), "question");
        add(self.results.is_some(), "results");
        add(self.outcome.is_some(), "outcome");
        add(self.cleanup.is_some(), "cleanup");
        add(!self.routes.is_empty(), "routes");
        f
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Agent,
    Group,
    Script,
    Watch,
    Person,
    Done,
}

impl Kind {
    pub const ALL: &'static [&'static str] =
        &["agent", "group", "script", "watch", "person", "done"];

    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "agent" => Kind::Agent,
            "group" => Kind::Group,
            "script" => Kind::Script,
            "watch" => Kind::Watch,
            "person" => Kind::Person,
            "done" => Kind::Done,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Agent => "agent",
            Kind::Group => "group",
            Kind::Script => "script",
            Kind::Watch => "watch",
            Kind::Person => "person",
            Kind::Done => "done",
        }
    }

    /// The step fields this kind uses.
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Kind::Agent => &[
                "role",
                "action",
                "isolation",
                "verify",
                "max_attempts",
                "agent_judges",
                "routes",
            ],
            Kind::Group => &["members", "precedence", "max_attempts", "routes"],
            Kind::Script => &["run", "verify", "max_attempts", "agent_judges", "routes"],
            Kind::Watch => &["run", "every", "give_up_after", "agent_judges", "routes"],
            Kind::Person => &["question", "results", "routes"],
            Kind::Done => &["outcome", "cleanup"],
        }
    }
}

/// Parses durations like `30s`, `10m`, `2h`, `14d`.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = num.parse().ok()?;
    if n == 0 {
        return None;
    }
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

/// Whether a step id or result name has a usable shape.
pub fn valid_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(
            parse_duration("14d"),
            Some(Duration::from_secs(14 * 86_400))
        );
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("m"), None);
        assert_eq!(parse_duration("5w"), None);
    }

    #[test]
    fn a_group_combines_its_members_results() {
        let step = |precedence: Option<Vec<&str>>| Step {
            precedence: precedence.map(|p| p.into_iter().map(str::to_string).collect()),
            ..serde_yaml_ng::from_str("{ id: review, kind: group }").unwrap()
        };
        let plain = step(None);
        assert_eq!(plain.combine(&["approved", "approved"]), Some("approved"));
        assert_eq!(
            plain.combine(&["approved", "changes_requested"]),
            Some("changes_requested")
        );
        assert_eq!(plain.combine(&["done", "done"]), Some("done"));
        assert_eq!(plain.combine(&["done", "nothing"]), None);
        assert_eq!(plain.combine(&[]), None);
        let ordered = step(Some(vec!["found", "nothing"]));
        assert_eq!(ordered.combine(&["nothing", "found"]), Some("found"));
    }

    #[test]
    fn names() {
        assert!(valid_name("needs-attention"));
        assert!(valid_name("needs_input"));
        assert!(!valid_name("Needs"));
        assert!(!valid_name("$return"));
        assert!(!valid_name(""));
    }
}
