//! `eom validate`: every routing rule in plan §5, plus actions and their schemas.
//!
//! Each problem is a [`Finding`] with a stable `code`, so tests (and people)
//! can tell the rules apart. Errors fail validation; warnings don't.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::actions::{self, Action};
use crate::custom;
use crate::pipeline::{self, Kind, Pipeline, RETURN, Step};
use crate::project::{self, ProjectConfig};
use crate::roles::{self, Access, Roles};
use crate::scripts::{self, ScriptRef, Use};
use crate::templates;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        match &self.step {
            Some(step) => write!(
                f,
                "{sev}: {}: step `{step}`: {} [{}]",
                self.file, self.message, self.code
            ),
            None => write!(f, "{sev}: {}: {} [{}]", self.file, self.message, self.code),
        }
    }
}

/// What a validation run found, and which files it read.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// What was checked, when it isn't the project's own `eom/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub files: Vec<String>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn errors(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
    }

    pub fn has_errors(&self) -> bool {
        self.errors().next().is_some()
    }

    pub fn has_code(&self, code: &str) -> bool {
        self.findings.iter().any(|f| f.code == code)
    }

    fn extend(&mut self, file: String, findings: Vec<Finding>) {
        self.files.push(file);
        self.findings.extend(findings);
    }
}

/// What a pipeline is checked against.
pub struct Context<'a> {
    /// The actions available, by name: the shipped ones, overridden by the project's.
    pub actions: &'a BTreeMap<String, Action>,
    /// The project's settings, when validating inside a project.
    pub project: Option<&'a ProjectConfig>,
    /// The project's own scripts in `eom/scripts/`, by name.
    pub scripts: &'a BTreeMap<String, custom::Manifest>,
    /// The project's own worker roles in `eom/roles/`, by name.
    pub roles: &'a Roles,
}

struct Out {
    file: String,
    findings: Vec<Finding>,
}

impl Out {
    fn new(file: &str) -> Out {
        Out {
            file: file.to_string(),
            findings: Vec::new(),
        }
    }

    fn push(
        &mut self,
        severity: Severity,
        step: Option<&str>,
        code: &'static str,
        message: String,
    ) {
        self.findings.push(Finding {
            severity,
            file: self.file.clone(),
            step: step.map(str::to_string),
            code,
            message,
        });
    }

    fn error(&mut self, step: Option<&str>, code: &'static str, message: String) {
        self.push(Severity::Error, step, code, message);
    }

    fn warn(&mut self, step: Option<&str>, code: &'static str, message: String) {
        self.push(Severity::Warning, step, code, message);
    }
}

fn list(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    items
        .into_iter()
        .map(|s| format!("`{}`", s.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The results a step must route and may route, worked out from its kind.
struct Results {
    /// Must be routed, with the reason.
    required: Vec<(String, String)>,
    /// May be routed (includes `required`).
    allowed: BTreeSet<String>,
}

impl Results {
    fn new() -> Results {
        Results {
            required: Vec::new(),
            allowed: BTreeSet::new(),
        }
    }

    fn require(&mut self, result: &str, why: impl Into<String>) {
        if !self.required.iter().any(|(r, _)| r == result) {
            self.required.push((result.to_string(), why.into()));
        }
        self.allowed.insert(result.to_string());
    }

    fn allow(&mut self, result: &str) {
        self.allowed.insert(result.to_string());
    }
}

/// Validates one pipeline file's text.
pub fn validate_pipeline(file: &str, src: &str, ctx: &Context) -> Vec<Finding> {
    let mut out = Out::new(file);
    let p = match Pipeline::parse(src) {
        Ok(p) => p,
        Err(e) => {
            out.error(None, "parse", format!("can't read this pipeline: {e}"));
            return out.findings;
        }
    };
    check_pipeline(&p, ctx, &mut out);
    out.findings
}

/// Agent-judged failures (plan §12): `agent_tries` is a backstop, and the
/// agent may choose `rework` only where it reaches an agent step.
fn check_agent_judgment(p: &Pipeline, out: &mut Out) {
    if p.agent_tries.is_some_and(|n| n > pipeline::MAX_AGENT_TRIES) {
        out.warn(
            None,
            "agent-tries-large",
            format!(
                "`agent_tries` is a backstop for a judgment that keeps being wrong, not a budget; more than {} lets one item fail that often before the person hears",
                pipeline::MAX_AGENT_TRIES
            ),
        );
    }
    if p.agent_tries() == 0 {
        return;
    }
    for s in &p.steps {
        if s.kind() != Some(pipeline::Kind::Person) {
            continue;
        }
        if let Some(t) = s.routes.get(pipeline::AGENT_REWORK)
            && p.step(t).and_then(pipeline::Step::kind) != Some(pipeline::Kind::Agent)
        {
            out.warn(
                Some(&s.id),
                "agent-choice-route",
                format!("`rework` goes to {t}, which isn't an agent step, so the agent can't choose it here; only the person can"),
            );
        }
    }
}

fn check_pipeline(p: &Pipeline, ctx: &Context, out: &mut Out) {
    if p.name.trim().is_empty() {
        out.error(None, "missing-field", "the pipeline needs a `name`".into());
    }
    if p.max_cycles == Some(0) {
        out.error(
            None,
            "bad-limit",
            "`max_cycles` must be at least 1; it counts backward moves since the person last decided".into(),
        );
    }
    if p.steps.is_empty() {
        out.error(None, "empty-pipeline", "the pipeline has no steps".into());
        return;
    }
    check_agent_judgment(p, out);

    // Step ids: shape and uniqueness. The first step with an id wins.
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, s) in p.steps.iter().enumerate() {
        if !pipeline::valid_name(&s.id) {
            out.error(
                Some(&s.id),
                "bad-step-id",
                "a step id uses lower-case letters, digits, `-` and `_`, starting with a letter or digit".into(),
            );
        }
        if index.contains_key(s.id.as_str()) {
            out.error(
                Some(&s.id),
                "duplicate-step",
                "two steps have this id".into(),
            );
        } else {
            index.insert(&s.id, i);
        }
    }
    let kinds: Vec<Option<Kind>> = p.steps.iter().map(Step::kind).collect();
    let kind_of = |id: &str| index.get(id).and_then(|&i| kinds[i]);

    // Which steps route into each step (not counting a step routing to itself).
    let mut incoming: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for s in &p.steps {
        for target in s.routes.values() {
            if target != &s.id && index.contains_key(target.as_str()) {
                incoming
                    .entry(target.as_str())
                    .or_default()
                    .insert(s.id.as_str());
            }
        }
    }

    for (i, s) in p.steps.iter().enumerate() {
        let step = Some(s.id.as_str());
        let Some(kind) = kinds[i] else {
            out.error(
                step,
                "unknown-kind",
                format!(
                    "`{}` isn't a step kind; use one of {}",
                    s.kind,
                    list(Kind::ALL)
                ),
            );
            continue;
        };
        for field in s.fields_set() {
            if !kind.fields().contains(&field) {
                out.error(
                    step,
                    "field-not-for-kind",
                    format!("`{field}` isn't used by a {} step", kind.name()),
                );
            }
        }

        let results = match kind {
            Kind::Agent => agent_results(s, ctx, out),
            Kind::Group => group_results(s, ctx, out),
            Kind::Script | Kind::Watch => script_results(s, kind, ctx, out),
            Kind::Person => person_results(s, out),
            Kind::Done => {
                check_done(s, out);
                continue;
            }
        };

        if let Some(v) = &s.verify {
            check_verify(s, v, ctx, out);
        }
        if s.max_attempts == Some(0) {
            out.error(
                step,
                "bad-limit",
                "`max_attempts` must be at least 1".into(),
            );
        }

        // Every route must point somewhere, and only at a result the step can produce.
        for (result, target) in &s.routes {
            if target != RETURN && !index.contains_key(target.as_str()) {
                out.error(
                    step,
                    "unknown-target",
                    format!("`{result}` routes to `{target}`, which isn't a step in this pipeline"),
                );
            }
            if result == pipeline::WAITING {
                out.error(
                    step,
                    "unknown-result",
                    "`waiting` isn't a result: it keeps the item on a watch step, so it can't be routed".into(),
                );
            } else if !results.allowed.contains(result) {
                out.error(
                    step,
                    "unknown-result",
                    format!(
                        "routes `{result}`, which this step never produces; it can produce {}",
                        list(&results.allowed)
                    ),
                );
            }
        }
        // Every result the step can produce must be routed.
        for (result, why) in &results.required {
            if !s.routes.contains_key(result) {
                out.error(
                    step,
                    "unrouted-result",
                    format!("`{result}` has no route ({why})"),
                );
            }
        }

        // A backward move needs a way out when the loop runs too long.
        if kind != Kind::Person {
            let backward: Vec<String> = s
                .routes
                .iter()
                .filter(|(r, _)| r.as_str() != pipeline::CYCLES_EXHAUSTED)
                .filter_map(|(r, t)| {
                    if t == RETURN {
                        return Some(format!("`{r}` → `$return` may move back"));
                    }
                    let &j = index.get(t.as_str())?;
                    let is_back = j < i && t != &s.id && kinds[j] != Some(Kind::Watch);
                    is_back.then(|| format!("`{r}` → `{t}` moves back"))
                })
                .collect();
            if !backward.is_empty() && !s.routes.contains_key(pipeline::CYCLES_EXHAUSTED) {
                out.error(
                    step,
                    "backward-needs-cycles",
                    format!(
                        "{}, so the step needs a `cycles_exhausted` route for when the pipeline's {} backward moves run out",
                        backward.join("; "),
                        p.max_cycles()
                    ),
                );
            }
        }

        // Retry-style person results go back to what failed.
        if kind == Kind::Person {
            let senders = incoming.get(s.id.as_str()).map(|s| s.len()).unwrap_or(0);
            if senders > 1 {
                for r in pipeline::RETRY_STYLE_RESULTS {
                    if let Some(t) = s.routes.get(*r)
                        && t != RETURN
                    {
                        out.error(
                                step,
                                "return-required",
                                format!(
                                    "`{r}` routes to `{t}`, but {senders} steps lead here ({}), so it must route to `$return` to retry the one that sent the item",
                                    list(&incoming[s.id.as_str()])
                                ),
                            );
                    }
                }
            }
        }

        // Other people's comments reach a worker's plan before any person step.
        if kind == Kind::Watch
            && let Some(outside) = s.run.as_deref().and_then(|r| outside_text_for(r, ctx))
        {
            for r in &outside {
                let Some(t) = s.routes.get(r) else { continue };
                let to_person = t == RETURN || kind_of(t) == Some(Kind::Person);
                if to_person {
                    out.error(
                            step,
                            "outside-text-to-person",
                            format!(
                                "`{r}` carries other people's comments, so it must go to an agent step that plans the response before any person step, not to `{t}`"
                            ),
                        );
                }
                // A role of the project's own gets it only without a shell
                // or editing tools, like the planner.
                let to = index.get(t.as_str()).map(|&i| &p.steps[i]);
                let named = to.into_iter().flat_map(|s| {
                    let members = s.members().iter().map(|m| m.role.as_deref());
                    members.chain([s.role.as_deref()]).flatten()
                });
                for role in named
                    .filter_map(|r| ctx.roles.get(r))
                    .filter(|r| r.access != Access::Read)
                {
                    out.error(
                        step,
                        "outside-text-role",
                        format!(
                            "`{r}` carries other people's comments, and `{t}` hands them to the role `{}`, which has `access: {}`. Only a role that can't run or edit anything may read them first: the `planner`, or one with `access: read`",
                            role.name,
                            role.access.name()
                        ),
                    );
                }
            }
        }
    }

    // The pipeline as a whole.
    if kinds[0] == Some(Kind::Done) {
        out.error(
            Some(&p.steps[0].id),
            "first-step-done",
            "the first step is where items start, so it can't be a done step".into(),
        );
    }
    if !kinds.contains(&Some(Kind::Done)) {
        out.error(
            None,
            "no-done-step",
            "the pipeline has no done step, so no item could finish".into(),
        );
    }
    let mut reached = vec![false; p.steps.len()];
    let mut queue = VecDeque::from([0usize]);
    reached[0] = true;
    while let Some(i) = queue.pop_front() {
        for t in p.steps[i].routes.values() {
            if let Some(&j) = index.get(t.as_str())
                && !reached[j]
            {
                reached[j] = true;
                queue.push_back(j);
            }
        }
    }
    for (i, s) in p.steps.iter().enumerate() {
        if !reached[i] && index.get(s.id.as_str()) == Some(&i) {
            out.warn(
                Some(&s.id),
                "unreachable-step",
                "no route leads here from the first step".into(),
            );
        }
    }
}

fn agent_results(s: &Step, ctx: &Context, out: &mut Out) -> Results {
    let step = Some(s.id.as_str());
    let mut r = Results::new();
    match s.role.as_deref() {
        None => out.error(step, "missing-field", "an agent step needs a `role`".into()),
        Some(role) if !pipeline::ROLES.contains(&role) => match ctx.roles.get(role) {
            None => out.error(
                step,
                "unknown-role",
                format!(
                    "`{role}` isn't a role EO Mini has a worker for; use one of {}, or define it in eom/roles/{role}.yaml (if that file is there, it has a problem of its own)",
                    list(
                        pipeline::ROLES
                            .iter()
                            .copied()
                            .chain(ctx.roles.keys().map(String::as_str))
                    )
                ),
            ),
            Some(r) if r.access != Access::Edit && s.verify.is_some() => out.error(
                step,
                "role-verify",
                format!(
                    "the role `{role}` has `access: {}`, so it leaves nothing to commit or check, and its step can't have `verify:`",
                    r.access.name()
                ),
            ),
            Some(r) if r.access == Access::Edit && s.verify.is_none() => out.warn(
                step,
                "role-edits-unchecked",
                format!(
                    "the role `{role}` edits files, but the step has no `verify:`, so EO Mini neither commits its work nor checks it; add at least `verify: [commit]`"
                ),
            ),
            Some(_) => {}
        },
        Some(pipeline::DRIVER_ROLE) if s.verify.is_some() => out.error(
            step,
            "driver-step-verify",
            "a `driver` step can't have `verify:`: the driver reads and plans, it never edits the worktree, so there's nothing to commit or check".into(),
        ),
        Some(_) => {}
    }
    match s.action.as_deref() {
        None => out.error(
            step,
            "missing-field",
            "an agent step needs an `action`".into(),
        ),
        Some(name) => match ctx.actions.get(name) {
            None => out.error(
                step,
                "unknown-action",
                format!(
                    "there's no action `{name}`; add eom/actions/{name}.yaml or use a shipped one"
                ),
            ),
            Some(a) => {
                for res in &a.results {
                    r.require(res, format!("action `{name}` can answer it"));
                }
            }
        },
    }
    let sealed = match s.isolation.as_deref() {
        None | Some("in_session") => false,
        Some("sealed") => {
            out.error(
                step,
                "not-yet-available",
                "`isolation: sealed` isn't available yet; this version runs every worker `in_session`"
                    .into(),
            );
            true
        }
        Some(other) => {
            out.error(
                step,
                "bad-isolation",
                format!("`{other}` isn't an isolation; use `in_session` or `sealed`"),
            );
            false
        }
    };
    r.require(pipeline::NEEDS_INPUT, "any worker can ask");
    r.require(
        pipeline::ATTEMPTS_EXHAUSTED,
        format!(
            "every agent step has `max_attempts`, {} unless set",
            s.max_attempts.unwrap_or(pipeline::DEFAULT_MAX_ATTEMPTS)
        ),
    );
    if s.verify.is_some() {
        r.require(pipeline::VERIFY_FAILED, "the step has `verify:`");
        r.require(
            pipeline::FAILED,
            "the step has `verify:`, and a check can crash or time out",
        );
    }
    if sealed {
        r.require(pipeline::FAILED, "a sealed run can end without submitting");
    }
    // A step that may become sealed can route `failed` ahead of time.
    r.allow(pipeline::FAILED);
    r.allow(pipeline::CYCLES_EXHAUSTED);
    r
}

/// A group step: its members, each an agent with a role and an action of its
/// own, and how their results become the step's one result.
fn group_results(s: &Step, ctx: &Context, out: &mut Out) -> Results {
    let step = Some(s.id.as_str());
    let mut r = Results::new();
    let members = s.members();
    if s.members.is_none() {
        out.error(
            step,
            "missing-field",
            "a group step needs `members:`, the agents that run at the same time".into(),
        );
    } else if !pipeline::GROUP_SIZE.contains(&members.len()) {
        out.error(
            step,
            "group-size",
            format!(
                "a group has {} to {} members, and this one has {}; for one agent, use an agent step",
                pipeline::GROUP_SIZE.start(),
                pipeline::GROUP_SIZE.end(),
                members.len()
            ),
        );
    }
    let mut seen = BTreeSet::new();
    let mut given: BTreeSet<&str> = BTreeSet::new();
    for m in members {
        let id = &m.id;
        if !pipeline::valid_name(id) {
            out.error(
                step,
                "bad-member-id",
                format!("the member id `{id}` uses more than lower-case letters, digits, `-` and `_`, starting with a letter or digit"),
            );
        }
        if !seen.insert(id.as_str()) {
            out.error(
                step,
                "duplicate-member",
                format!("two members are called `{id}`"),
            );
        }
        match m.role.as_deref() {
            None => out.error(
                step,
                "missing-field",
                format!("the member `{id}` needs a `role`"),
            ),
            Some(role) if pipeline::GROUP_ROLES.contains(&role) => {}
            Some(role) if ctx.roles.get(role).is_some_and(|r| r.access != Access::Edit) => {}
            Some(role) if pipeline::ROLES.contains(&role) || ctx.roles.contains_key(role) => out
                .error(
                    step,
                    "group-role",
                    format!(
                        "the member `{id}` can't be the {role}: a group's agents run at the same time on one worktree, so they only read; use one of {}, or a role in eom/roles/ with `access: read` or `run`",
                        list(pipeline::GROUP_ROLES)
                    ),
                ),
            Some(role) => out.error(
                step,
                "unknown-role",
                format!(
                    "`{role}`, the role of the member `{id}`, isn't one EO Mini has a worker for; use one of {}, or define it in eom/roles/{role}.yaml (if that file is there, it has a problem of its own)",
                    list(
                        pipeline::GROUP_ROLES
                            .iter()
                            .copied()
                            .chain(ctx.roles.keys().map(String::as_str))
                    )
                ),
            ),
        }
        let Some(name) = m.action.as_deref() else {
            out.error(
                step,
                "missing-field",
                format!("the member `{id}` needs an `action`"),
            );
            continue;
        };
        let Some(a) = ctx.actions.get(name) else {
            out.error(
                step,
                "unknown-action",
                format!(
                    "there's no action `{name}`, which the member `{id}` asks for; add eom/actions/{name}.yaml or use a shipped one"
                ),
            );
            continue;
        };
        if let Some(plan) = a
            .results
            .iter()
            .find(|x| pipeline::PLAN_RESULTS.contains(&x.as_str()))
        {
            out.error(
                step,
                "group-plan",
                format!(
                    "the member `{id}` can answer `{plan}`, a plan for the person to approve; they approve one plan at a time, so plan in an agent step of its own"
                ),
            );
        }
        for res in &a.results {
            given.insert(res);
            r.require(res, format!("the member `{id}` can answer it"));
        }
    }

    // How different results become one.
    let mut listed = BTreeSet::new();
    for p in s.precedence.iter().flatten() {
        if !listed.insert(p.as_str()) {
            out.error(
                step,
                "group-precedence",
                format!("`precedence` lists `{p}` twice"),
            );
        } else if !given.contains(p.as_str()) {
            out.error(
                step,
                "group-precedence",
                format!(
                    "`precedence` lists `{p}`, which no member can answer; they can answer {}",
                    list(&given)
                ),
            );
        }
    }
    let review = [pipeline::APPROVED, pipeline::CHANGES_REQUESTED];
    match &s.precedence {
        Some(p) => {
            let missing: Vec<&str> = given.difference(&listed).copied().collect();
            if !missing.is_empty() {
                out.error(
                    step,
                    "group-precedence",
                    format!("`precedence` leaves out {}", list(missing)),
                );
            }
            // An approval lets the change go out, so one member's can't
            // stand for the rest.
            if p.iter().any(|x| x == pipeline::APPROVED)
                && p.last().is_some_and(|x| x != pipeline::APPROVED)
            {
                out.error(
                    step,
                    "group-precedence",
                    "`approved` comes last in `precedence`, so the group approves only when every member does".into(),
                );
            }
        }
        None if given.len() > 1 && !given.iter().all(|g| review.contains(g)) => out.error(
            step,
            "group-precedence",
            format!(
                "the members can answer {}, so say which wins when they differ: `precedence:` with each of them, the one that wins first",
                list(&given)
            ),
        ),
        None => {}
    }
    r.require(pipeline::NEEDS_INPUT, "any worker can ask");
    r.require(
        pipeline::ATTEMPTS_EXHAUSTED,
        format!(
            "each member has `max_attempts`, {} unless set",
            s.max_attempts.unwrap_or(pipeline::DEFAULT_MAX_ATTEMPTS)
        ),
    );
    // As on an agent step, so turning one into a group keeps its routes.
    r.allow(pipeline::FAILED);
    r.allow(pipeline::CYCLES_EXHAUSTED);
    r
}

/// The results of the script `run` names that carry other people's text.
fn outside_text_for(run: &str, ctx: &Context) -> Option<Vec<String>> {
    match scripts::parse_run(run).ok()? {
        ScriptRef::Shipped { name, version } => scripts::shipped(&name, version).map(|m| {
            m.outside_text_results
                .iter()
                .map(|r| r.to_string())
                .collect()
        }),
        ScriptRef::Custom(name) => ctx
            .scripts
            .get(&name)
            .map(|m| m.outside_text_results.clone()),
    }
}

fn use_name(u: Use) -> &'static str {
    match u {
        Use::Step => "a script step",
        Use::Watch => "a watch step",
        Use::Cleanup => "a done step's cleanup",
        Use::Verify => "EO Mini's commit job, on submit",
        Use::Check => "EO Mini's PR check while the person decides",
    }
}

fn script_results(s: &Step, kind: Kind, ctx: &Context, out: &mut Out) -> Results {
    let step = Some(s.id.as_str());
    let mut r = Results::new();
    let want = if kind == Kind::Watch {
        Use::Watch
    } else {
        Use::Step
    };
    match s.run.as_deref() {
        None => out.error(
            step,
            "missing-field",
            format!("a {} step needs `run:`", kind.name()),
        ),
        Some(run) => match scripts::parse_run(run) {
            Err(e) => out.error(step, "bad-run", e),
            Ok(ScriptRef::Custom(name)) => match ctx.scripts.get(&name) {
                None => out.error(
                    step,
                    "unknown-script",
                    format!(
                        "there's no eom/scripts/{name}.yaml; a custom script is a manifest there beside the program it runs (`eom reference` has the format)"
                    ),
                ),
                Some(m) if m.used_as.as_use() != want => out.error(
                    step,
                    "script-kind-mismatch",
                    format!(
                        "`{name}` runs as {} (its manifest's `use:`), not as a {} step",
                        use_name(m.used_as.as_use()),
                        kind.name()
                    ),
                ),
                Some(m) => {
                    for res in &m.results {
                        r.require(res, format!("`{name}` can answer it"));
                    }
                }
            },
            Ok(ScriptRef::Shipped { name, version }) => match scripts::shipped(&name, version) {
                None => {
                    let versions = scripts::shipped_versions(&name);
                    let msg = if versions.is_empty() {
                        format!(
                            "EO Mini ships no script called `{name}`; `eom reference scripts` lists the ones it ships"
                        )
                    } else {
                        format!(
                            "this eom carries {} of `{name}`, not @{version}; `eom reference scripts {name}` says what each answers",
                            list(versions.iter().map(|v| format!("@{v}")))
                        )
                    };
                    out.error(step, "unknown-script", msg);
                }
                Some(m) if m.used_as != want => out.error(
                    step,
                    "script-kind-mismatch",
                    format!(
                        "`{run}` runs as {}, not as a {} step",
                        use_name(m.used_as),
                        kind.name()
                    ),
                ),
                Some(m) => {
                    for res in m.results {
                        r.require(
                            res,
                            match crate::reference::meaning(&name, version, res) {
                                Some(means) => format!("`{run}` can answer it: {means}"),
                                None => format!("`{run}` can answer it"),
                            },
                        );
                    }
                }
            },
        },
    }
    r.require(
        pipeline::FAILED,
        format!(
            "every {} step can fail: a crash, a timeout or a missing tool",
            kind.name()
        ),
    );
    if kind == Kind::Watch {
        if let Some(every) = &s.every
            && pipeline::parse_duration(every).is_none()
        {
            out.error(
                step,
                "bad-duration",
                format!("`every: {every}` isn't a duration like 10m"),
            );
        }
        if let Some(g) = &s.give_up_after {
            if pipeline::parse_duration(g).is_none() {
                out.error(
                    step,
                    "bad-duration",
                    format!("`give_up_after: {g}` isn't a duration like 14d"),
                );
            }
            r.require(pipeline::TIMED_OUT, "the step has `give_up_after`");
        }
    } else {
        if s.verify.is_some() {
            r.require(pipeline::VERIFY_FAILED, "the step has `verify:`");
        }
        if s.max_attempts.is_some() {
            r.require(pipeline::ATTEMPTS_EXHAUSTED, "the step has `max_attempts`");
        }
    }
    r.allow(pipeline::CYCLES_EXHAUSTED);
    r
}

fn person_results(s: &Step, out: &mut Out) -> Results {
    let step = Some(s.id.as_str());
    let mut r = Results::new();
    let offered = s.results.clone().unwrap_or_default();
    if offered.is_empty() {
        out.error(
            step,
            "missing-field",
            "a person step needs `results:`, the answers the person can give".into(),
        );
    }
    let mut seen = BTreeSet::new();
    for res in &offered {
        if !seen.insert(res.as_str()) {
            out.error(
                step,
                "duplicate-result",
                format!("`{res}` is offered twice"),
            );
        }
        if pipeline::SYSTEM_RESULTS.contains(&res.as_str()) {
            out.error(
                step,
                "reserved-result",
                format!("`{res}` is a result EO Mini itself uses, so a person can't give it"),
            );
        } else if !pipeline::valid_name(res) {
            out.error(
                step,
                "bad-result-name",
                format!("`{res}` isn't a usable result name"),
            );
        }
        r.require(res, "the step offers it to the person");
    }
    r
}

fn check_done(s: &Step, out: &mut Out) {
    let step = Some(s.id.as_str());
    match s.outcome.as_deref() {
        None => out.error(
            step,
            "missing-field",
            "a done step needs `outcome: success` or `outcome: abandoned`".into(),
        ),
        Some(o) if !pipeline::OUTCOMES.contains(&o) => out.error(
            step,
            "bad-outcome",
            format!("`{o}` isn't an outcome; use `success` or `abandoned`"),
        ),
        Some(_) => {}
    }
    if !s.routes.is_empty() {
        out.error(
            step,
            "done-has-routes",
            "a done step ends the item, so it never routes out".into(),
        );
    }
    let mut seen = BTreeSet::new();
    for c in s.cleanup.iter().flatten() {
        if !pipeline::CLEANUPS.contains(&c.as_str()) {
            out.error(
                step,
                "bad-cleanup",
                format!(
                    "`{c}` isn't something cleanup removes; use {}",
                    list(pipeline::CLEANUPS)
                ),
            );
        }
        if !seen.insert(c.as_str()) {
            out.error(step, "bad-cleanup", format!("`{c}` is listed twice"));
        }
    }
}

fn check_verify(s: &Step, checks: &[String], ctx: &Context, out: &mut Out) {
    let step = Some(s.id.as_str());
    if checks.is_empty() {
        out.error(
            step,
            "bad-verify",
            "`verify:` lists no checks; leave it out instead".into(),
        );
    }
    let mut seen = BTreeSet::new();
    for c in checks {
        if !pipeline::VERIFY_CHECKS.contains(&c.as_str()) {
            out.error(
                step,
                "unknown-check",
                format!("`{c}` isn't a check; use {}", list(pipeline::VERIFY_CHECKS)),
            );
        }
        if !seen.insert(c.as_str()) {
            out.error(step, "bad-verify", format!("`{c}` is listed twice"));
        }
    }
    if let Some(project) = ctx.project
        && checks.iter().any(|c| c == "tests")
        && project
            .test_cmd
            .as_deref()
            .is_none_or(|c| c.trim().is_empty())
    {
        out.warn(
            step,
            "tests-without-command",
            "the `tests` check runs `test_cmd`, which eom/project.yaml doesn't set".into(),
        );
    }
}

/// Validates one action file's text. Returns the action when it could be read.
pub fn validate_action(
    file: &str,
    src: &str,
    expected_name: Option<&str>,
) -> (Option<Action>, Vec<Finding>) {
    let mut out = Out::new(file);
    let a = match Action::parse(src) {
        Ok(a) => a,
        Err(e) => {
            out.error(None, "action-parse", format!("can't read this action: {e}"));
            return (None, out.findings);
        }
    };
    if let Some(expected) = expected_name
        && a.name != expected
    {
        out.error(
                None,
                "action-name",
                format!("the file is named `{expected}` but the action says `name: {}`; steps find actions by file name", a.name),
            );
    }
    if a.results.is_empty() {
        out.error(
            None,
            "action-results",
            "an action needs at least one result".into(),
        );
    }
    let mut seen = BTreeSet::new();
    for r in &a.results {
        if !seen.insert(r.as_str()) {
            out.error(None, "action-results", format!("`{r}` is listed twice"));
        }
        if pipeline::SYSTEM_RESULTS.contains(&r.as_str()) {
            out.error(
                None,
                "reserved-result",
                format!("`{r}` is a result EO Mini itself uses, so an answer can't give it"),
            );
        } else if !pipeline::valid_name(r) {
            out.error(
                None,
                "bad-result-name",
                format!("`{r}` isn't a usable result name"),
            );
        }
    }
    for h in &a.handles {
        if !actions::ENTRY_KINDS.contains(&h.as_str()) {
            out.error(
                None,
                "unknown-entry-kind",
                format!(
                    "`{h}` isn't a kind of entry; use {}",
                    list(actions::ENTRY_KINDS)
                ),
            );
        }
    }
    if a.brief.trim().is_empty() {
        out.error(None, "empty-brief", "the brief is empty".into());
    }
    let mut unknown: Vec<String> = actions::placeholders(&a.brief)
        .into_iter()
        .filter(|p| !actions::PLACEHOLDERS.contains(&p.as_str()))
        .collect();
    unknown.dedup();
    if !unknown.is_empty() {
        out.error(
            None,
            "unknown-placeholder",
            format!(
                "the brief uses {}, which EO Mini doesn't fill in; it fills in {}",
                list(&unknown),
                list(actions::PLACEHOLDERS)
            ),
        );
    }
    check_schema(&a, &mut out);
    (Some(a), out.findings)
}

fn check_schema(a: &Action, out: &mut Out) {
    if let Err(e) = jsonschema::meta::validate(&a.schema) {
        out.error(
            None,
            "schema-invalid",
            format!("`schema` isn't a valid JSON schema: {e}"),
        );
        return;
    }
    if let Err(e) = jsonschema::validator_for(&a.schema) {
        out.error(
            None,
            "schema-invalid",
            format!("`schema` can't be used: {e}"),
        );
        return;
    }
    let field = &a.result_field;
    let required = a
        .schema
        .get("required")
        .and_then(|r| r.as_array())
        .is_some_and(|r| r.iter().any(|v| v.as_str() == Some(field)));
    if !required {
        out.error(
            None,
            "schema-results",
            format!(
                "the schema must list `{field}` under `required`, so every answer names its result"
            ),
        );
    }
    let prop = a.schema.get("properties").and_then(|p| p.get(field));
    let values: Option<BTreeSet<String>> = prop.and_then(|p| {
        if let Some(e) = p.get("enum").and_then(|e| e.as_array()) {
            e.iter().map(|v| v.as_str().map(str::to_string)).collect()
        } else {
            p.get("const")
                .and_then(|c| c.as_str())
                .map(|c| BTreeSet::from([c.to_string()]))
        }
    });
    let declared: BTreeSet<String> = a.results.iter().cloned().collect();
    match values {
        None => out.error(
            None,
            "schema-results",
            format!("the schema's `{field}` property must be an `enum` of the action's results"),
        ),
        Some(v) if v != declared => out.error(
            None,
            "schema-results",
            format!(
                "the schema allows `{field}` to be {}, but the action's results are {}",
                list(&v),
                list(&declared)
            ),
        ),
        Some(_) => {}
    }
}

/// Validates `eom/allowed-findings.yaml`: its format, and fingerprints that
/// look like EO Mini's (16 hex digits).
pub fn validate_allowed_findings(file: &str, src: &str) -> Vec<Finding> {
    let mut out = Out::new(file);
    match crate::scan::AllowedFindings::parse(src) {
        Err(e) => out.error(
            None,
            "allowed-findings-parse",
            format!("eom/allowed-findings.yaml isn't in the right format: {e}"),
        ),
        Ok(a) => {
            for f in &a.allowed {
                if f.fingerprint.len() != 16
                    || !f.fingerprint.chars().all(|c| c.is_ascii_hexdigit())
                {
                    out.error(
                        None,
                        "bad-fingerprint",
                        format!(
                            "`{}` isn't a finding's fingerprint; copy fingerprints from `eom log`, or let `decide` add them",
                            f.fingerprint
                        ),
                    );
                }
            }
        }
    }
    out.findings
}

/// Validates one role file's text. Returns the role when it could be read.
pub fn validate_role(file: &str, src: &str, name: &str) -> (Option<roles::Role>, Vec<Finding>) {
    let mut out = Out::new(file);
    match roles::Role::parse(src) {
        Err(e) => {
            out.error(
                None,
                "role-parse",
                format!(
                    "can't read this role: {e}. `access` is one of {}",
                    list(Access::ALL)
                ),
            );
            (None, out.findings)
        }
        Ok(r) => {
            for (code, message) in roles::problems(name, &r) {
                out.error(None, code, message);
            }
            (Some(r), out.findings)
        }
    }
}

/// Validates `eom/repo.yaml`'s or `eom/project.yaml`'s text, for a project
/// with no roles of its own.
pub fn validate_project_config(file: &str, src: &str) -> (Option<ProjectConfig>, Vec<Finding>) {
    validate_settings(file, src, &Roles::new())
}

/// Validates `eom/repo.yaml`'s or `eom/project.yaml`'s text, for a project
/// with these roles of its own.
pub fn validate_settings(
    file: &str,
    src: &str,
    roles: &Roles,
) -> (Option<ProjectConfig>, Vec<Finding>) {
    let mut out = Out::new(file);
    let c = match ProjectConfig::parse(src) {
        Ok(c) => c,
        Err(e) => {
            out.error(
                None,
                "project-parse",
                format!("can't read the project settings: {e}"),
            );
            return (None, out.findings);
        }
    };
    // From phase 6, `eom/repo.yaml` describes one repository; the registry
    // holds the project's id and key prefix.
    if file.ends_with("repo.yaml") {
        if !c.project_id.is_empty() || !c.key_prefix.is_empty() {
            out.warn(
                None,
                "repo-yaml-project",
                "`project_id` and `key_prefix` belong to the project, which EO Mini's registry holds; they're ignored in eom/repo.yaml".into(),
            );
        }
    } else if !project::valid_project_id(&c.project_id) {
        out.error(
            None,
            "project-id",
            format!("`{}` isn't a project id like the ones `eom init` writes (p_ and letters or digits)", c.project_id),
        );
    }
    if !file.ends_with("repo.yaml") && !project::valid_key_prefix(&c.key_prefix) {
        out.error(
            None,
            "key-prefix",
            format!("`{}` isn't a usable key prefix: an upper-case letter, then up to 9 upper-case letters or digits", c.key_prefix),
        );
    }
    if c.base_branch.trim().is_empty() {
        out.error(None, "base-branch", "`base_branch` is empty".into());
    }
    for (name, cmds) in &c.test_profiles {
        if let Some(why) = crate::profiles::name_problem(name) {
            out.error(None, "test-profile", format!("in `test_profiles`, {why}"));
        } else if cmds.list().is_empty() {
            out.error(
                None,
                "test-profile",
                format!("the test profile `{name}` has no command; give it one, or leave it out"),
            );
        }
    }
    if let Some(why) = c
        .pr_title
        .as_deref()
        .and_then(crate::pr_description::format_problem)
    {
        out.error(None, "pr-title", why);
    }
    for name in &c.act_on_comments_from {
        if let Some(why) = crate::commenters::problem(name) {
            out.error(None, "act-on-comments-from", why);
        }
    }
    for label in &c.pr_labels {
        if let Some(why) = crate::pr_labels::problem(label) {
            out.error(None, "pr-labels", why);
        }
    }
    for why in crate::pr_assignees::problems(c.pr_assignees.as_deref().unwrap_or_default()) {
        out.error(None, "pr-assignees", why);
    }
    for (name, pattern) in &c.secret_patterns {
        if let Some(why) = crate::secret_patterns::problem(name, pattern) {
            out.error(None, "secret-patterns", why);
        }
    }
    for name in &c.setup_secrets {
        if let Some(why) = crate::setup_secrets::problem(name) {
            out.error(None, "setup-secrets", why);
        } else if c.verify.env.contains(name) {
            out.error(
                None,
                "setup-secrets",
                format!("`{name}` is in both `setup_secrets` and `verify.env`, which is for the tests too; take it out of `verify.env`, since the tests never get a setup secret"),
            );
        }
    }
    for p in crate::agents::problems(&c.agents) {
        out.error(None, "agent-extras", p);
    }
    for role in crate::agents::unknown_roles(&c.agents, roles) {
        out.warn(
            None,
            "agent-extras-role",
            format!("there's no role `{role}`, so what `agents` gives it reaches no worker: EO Mini doesn't ship it, and no usable eom/roles/{role}.yaml defines it"),
        );
    }
    for (name, paths) in [
        ("verify.copy", &c.verify.copy),
        ("verify.keep", &c.verify.keep),
        ("verify.setup_inputs", &c.verify.setup_inputs),
    ] {
        for p in paths {
            let path = Path::new(p);
            if p.trim().is_empty()
                || path.is_absolute()
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                out.error(
                    None,
                    "bad-path",
                    format!("`{p}` in `{name}` must be a path inside the repository, like .env"),
                );
            }
        }
    }
    for cache in &c.verify.caches {
        if !crate::sandbox::known_cache(cache) {
            out.error(
                None,
                "unknown-cache",
                format!(
                    "`{cache}` in `verify.caches` isn't a cache EO Mini knows: {}",
                    crate::sandbox::CACHES
                        .iter()
                        .map(|(n, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
    }
    for hook in &c.verify.hooks {
        if !matches!(hook.as_str(), "pre-commit" | "commit-msg") {
            out.error(
                None,
                "unknown-hook",
                format!("EO Mini runs only the pre-commit and commit-msg hooks, not `{hook}`, from `verify.hooks`"),
            );
        }
    }
    for name in &c.verify.env {
        let ok = !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        if !ok {
            out.error(
                None,
                "bad-env",
                format!("`{name}` in `verify.env` isn't an environment variable name"),
            );
        }
    }
    if c.verify.size_limit_mb == 0 {
        out.error(
            None,
            "bad-size-limit",
            "`verify.size_limit_mb` must be at least 1".into(),
        );
    }
    if let Some(r) = &c.github_repo
        && crate::shipped::forge::Gh::new(r).is_err()
    {
        out.error(
            None,
            "bad-github-repo",
            format!("`github_repo` is `{r}`; it names a GitHub repository as owner/name"),
        );
    }
    if let Some(f) = &c.forge {
        use crate::shipped::forge::{Kind, repo_path};
        if let (Some(_), Some(k)) = (&c.github_repo, f.kind)
            && k != Kind::Github
        {
            out.error(
                None,
                "bad-forge",
                format!("`github_repo` is set, but `forge.kind` is `{k}`; keep one of them"),
            );
        }
        if let Some(r) = &f.repo
            && repo_path(f.kind.unwrap_or(Kind::Gitlab), r).is_none()
        {
            out.error(
                None,
                "bad-forge",
                format!(
                    "`forge.repo` is `{r}`; it names the repository's path, like owner/name (or group/sub/name on GitLab)"
                ),
            );
        }
        if let Some(h) = &f.host
            && (h.is_empty()
                || !h
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | ':')))
        {
            out.error(
                None,
                "bad-forge",
                format!("`forge.host` is `{h}`; it's a host name like gitlab.example.com, with no https:// or path"),
            );
        }
        if f.kind.is_none() && f.host.as_deref().and_then(Kind::from_host).is_none() {
            out.warn(
                None,
                "forge-kind-missing",
                "`forge` has no `kind`, so EO Mini goes by the host's name; set kind: github or kind: gitlab".into(),
            );
        }
    }
    if !c.verify.sandbox {
        out.warn(
            None,
            "no-sandbox",
            "`verify.sandbox` is off, so setup and tests run in your normal environment, on code an agent wrote".into(),
        );
    }
    (Some(c), out.findings)
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml"))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Validates the rules the project's items run on here: its `eom/`, or, in
/// a repository that needs none, the shipped pipelines on the settings the
/// registry holds.
pub fn validate_project(p: &project::Project) -> anyhow::Result<Report> {
    if p.runs_shipped() {
        validate_shipped(&p.home_repo())
    } else {
        Ok(validate_project_dir(&p.eom_dir, &p.repo.toplevel))
    }
}

/// The shipped pipelines, on the settings the registry holds for a
/// repository without `eom/`.
fn validate_shipped(repo: &crate::repos::RepoCtx) -> anyhow::Result<Report> {
    let mut report = Report {
        note: Some(format!(
            "No eom/ here: items run the shipped pipelines on the settings EO Mini keeps for the repository {} (`eom project show`).",
            repo.name
        )),
        ..Report::default()
    };
    let rules = crate::snapshot::take_for(repo, None)?;
    let ctx = Context {
        actions: &rules.actions(),
        project: Some(&repo.config),
        scripts: &BTreeMap::new(),
        roles: &Roles::new(),
    };
    for (name, src) in &rules.pipelines {
        let shown = format!("templates/pipelines/{name}.yaml");
        let mut findings = validate_pipeline(&shown, src, &ctx);
        for f in &mut findings {
            // The rule's own message sends the person to eom/project.yaml.
            if f.code == "tests-without-command" {
                f.message = format!(
                    "the `tests` check runs the test command, and the repository {n} has none; set it with `eom repo update {n} --test-cmd COMMAND`",
                    n = repo.name
                );
            }
        }
        report.extend(shown, findings);
    }
    let default = &repo.config.default_pipeline;
    if !rules.pipelines.contains_key(default) {
        let mut out = Out::new("the repository's settings");
        out.error(
            None,
            "default-pipeline",
            format!(
                "the default pipeline `{default}` isn't one EO Mini ships; run `eom repo update {} --default-pipeline delivery`, or `eom init` to keep pipelines of your own in eom/",
                repo.name
            ),
        );
        report.findings.extend(out.findings);
    }
    Ok(report)
}

/// Validates everything under a project's `eom/` folder. `display_root` is
/// what file names are shown relative to (usually the top of the working tree).
pub fn validate_project_dir(eom_dir: &Path, display_root: &Path) -> Report {
    let mut report = Report::default();
    let show = |p: &Path| {
        p.strip_prefix(display_root)
            .unwrap_or(p)
            .to_string_lossy()
            .to_string()
    };

    let project_file = project::SETTINGS_FILES
        .iter()
        .map(|n| eom_dir.join(n))
        .find(|f| f.is_file())
        .unwrap_or_else(|| eom_dir.join("project.yaml"));
    let mut own_roles = Roles::new();
    for file in yaml_files(&eom_dir.join(roles::DIR)) {
        let name = stem(&file);
        let shown = show(&file);
        let findings = match fs::read_to_string(&file) {
            Ok(src) => {
                let (r, f) = validate_role(&shown, &src, &name);
                if let Some(r) = r
                    && f.is_empty()
                {
                    own_roles.insert(name, r);
                }
                f
            }
            Err(e) => {
                let mut out = Out::new(&shown);
                out.error(None, "unreadable", format!("can't read the file: {e}"));
                out.findings
            }
        };
        report.extend(shown, findings);
    }

    let config = match fs::read_to_string(&project_file) {
        Ok(src) => {
            let (c, f) = validate_settings(&show(&project_file), &src, &own_roles);
            report.extend(show(&project_file), f);
            c
        }
        Err(_) => {
            let mut out = Out::new(&show(&project_file));
            out.error(
                None,
                "project-missing",
                "eom/project.yaml is missing; run `eom init`".into(),
            );
            report.extend(show(&project_file), out.findings);
            None
        }
    };

    let allowed_file = eom_dir.join(crate::scan::ALLOWED_FINDINGS_FILE);
    if let Ok(src) = fs::read_to_string(&allowed_file) {
        let f = validate_allowed_findings(&show(&allowed_file), &src);
        report.extend(show(&allowed_file), f);
    }

    let mut available = actions::builtin();
    for file in yaml_files(&eom_dir.join("actions")) {
        let name = stem(&file);
        let src = match fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) => {
                let mut out = Out::new(&show(&file));
                out.error(None, "unreadable", format!("can't read the file: {e}"));
                report.extend(show(&file), out.findings);
                continue;
            }
        };
        let (a, f) = validate_action(&show(&file), &src, Some(&name));
        let ok = !f.iter().any(|f| f.severity == Severity::Error);
        report.extend(show(&file), f);
        match a {
            Some(a) if ok => {
                available.insert(name, a);
            }
            // A broken project action hides the shipped one, so steps using it fail too.
            _ => {
                available.remove(&name);
            }
        }
    }

    let found = custom::find(eom_dir);
    for f in found.values() {
        let shown = show(&f.manifest_path);
        let findings = validate_script_manifest(&f.manifest_path, &shown, &f.manifest_src);
        report.extend(shown, findings);
    }
    let scripts = custom::manifests(&found);

    let pipelines = yaml_files(&eom_dir.join("pipelines"));
    if pipelines.is_empty() {
        let dir = show(&eom_dir.join("pipelines"));
        let mut out = Out::new(&dir);
        out.error(
            None,
            "no-pipelines",
            "there are no pipelines; run `eom init` to write delivery.yaml".into(),
        );
        report.extend(dir, out.findings);
    }
    let ctx = Context {
        actions: &available,
        project: config.as_ref(),
        scripts: &scripts,
        roles: &own_roles,
    };
    for file in &pipelines {
        match fs::read_to_string(file) {
            Ok(src) => {
                let f = validate_pipeline(&show(file), &src, &ctx);
                report.extend(show(file), f);
            }
            Err(e) => {
                let mut out = Out::new(&show(file));
                out.error(None, "unreadable", format!("can't read the file: {e}"));
                report.extend(show(file), out.findings);
            }
        }
    }

    if let Some(c) = &config
        && !pipelines.iter().any(|p| stem(p) == c.default_pipeline)
    {
        let mut out = Out::new(&show(&project_file));
        out.error(
            None,
            "default-pipeline",
            format!(
                "`default_pipeline: {}` names no file in eom/pipelines/",
                c.default_pipeline
            ),
        );
        report.findings.extend(out.findings);
    }
    report
}

/// Validates one script manifest, reading its program beside it.
pub fn validate_script_manifest(path: &Path, shown: &str, src: &str) -> Vec<Finding> {
    let mut out = Out::new(shown);
    let name = stem(path);
    match custom::Manifest::parse(src) {
        Err(e) => out.error(
            None,
            "script-parse",
            format!("can't read this script manifest: {e}"),
        ),
        Ok(m) => {
            let program = path
                .parent()
                .map(|d| d.join(m.program_for(&name)))
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok());
            for p in custom::check(&name, &m, program.as_deref()) {
                if p.warning {
                    out.warn(None, p.code, p.message);
                } else {
                    out.error(None, p.code, p.message);
                }
            }
        }
    }
    out.findings
}

/// Validates the pipelines and actions built into this binary.
pub fn validate_builtin() -> Report {
    let mut report = Report::default();
    let mut available = BTreeMap::new();
    for (file, src) in templates::ACTIONS {
        let shown = format!("templates/actions/{file}");
        let name = file.trim_end_matches(".yaml");
        let (a, f) = validate_action(&shown, src, Some(name));
        report.extend(shown, f);
        if let Some(a) = a {
            available.insert(a.name.clone(), a);
        }
    }
    let no_scripts = BTreeMap::new();
    let ctx = Context {
        actions: &available,
        project: None,
        scripts: &no_scripts,
        roles: &Roles::new(),
    };
    for (file, src) in templates::PIPELINES {
        let shown = format!("templates/pipelines/{file}");
        let f = validate_pipeline(&shown, src, &ctx);
        report.extend(shown, f);
    }
    report
}

/// Whether a file looks like an action rather than a pipeline.
fn looks_like_action(path: &Path, src: &str) -> bool {
    if path.components().any(|c| c.as_os_str() == "actions") {
        return true;
    }
    if path.components().any(|c| c.as_os_str() == "pipelines") {
        return false;
    }
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(src)
        .ok()
        .and_then(|v| {
            v.as_mapping()
                .map(|m| m.contains_key("schema") && !m.contains_key("steps"))
        })
        .unwrap_or(false)
}

/// Validates named files: pipelines against the given context, actions on their own.
pub fn validate_files(files: &[PathBuf], ctx: &Context) -> Report {
    let mut report = Report::default();
    for path in files {
        let shown = path.to_string_lossy().to_string();
        let src = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                let mut out = Out::new(&shown);
                out.error(None, "unreadable", format!("can't read the file: {e}"));
                report.extend(shown, out.findings);
                continue;
            }
        };
        if path
            .file_name()
            .is_some_and(|n| n == "project.yaml" || n == "repo.yaml")
        {
            let (_, f) = validate_settings(&shown, &src, ctx.roles);
            report.extend(shown, f);
        } else if path
            .parent()
            .and_then(|d| d.file_name())
            .is_some_and(|d| d == roles::DIR)
        {
            let (_, f) = validate_role(&shown, &src, &stem(path));
            report.extend(shown, f);
        } else if path
            .parent()
            .and_then(|d| d.file_name())
            .is_some_and(|d| d == custom::DIR)
        {
            let f = validate_script_manifest(path, &shown, &src);
            report.extend(shown, f);
        } else if path
            .file_name()
            .is_some_and(|n| n == crate::scan::ALLOWED_FINDINGS_FILE)
        {
            let f = validate_allowed_findings(&shown, &src);
            report.extend(shown, f);
        } else if looks_like_action(path, &src) {
            let (_, f) = validate_action(&shown, &src, Some(&stem(path)));
            report.extend(shown, f);
        } else {
            let f = validate_pipeline(&shown, &src, ctx);
            report.extend(shown, f);
        }
    }
    report
}
