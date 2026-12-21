//! The pipelines and actions EO Mini ships, built into the binary.

pub const DELIVERY: &str = include_str!("../templates/pipelines/delivery.yaml");

pub const ACTION_IMPLEMENT: &str = include_str!("../templates/actions/implement.yaml");
pub const ACTION_REVIEW: &str = include_str!("../templates/actions/review.yaml");
pub const ACTION_PLAN_COMMENT_RESPONSE: &str =
    include_str!("../templates/actions/plan_comment_response.yaml");
pub const ACTION_PLAN: &str = include_str!("../templates/actions/plan.yaml");

/// Every shipped pipeline, by file name.
/// `delivery` is the only one: work ends in a pull request, so it isn't
/// left on a local branch.
pub const PIPELINES: &[(&str, &str)] = &[("delivery.yaml", DELIVERY)];

/// Every shipped action, by file name.
pub const ACTIONS: &[(&str, &str)] = &[
    ("implement.yaml", ACTION_IMPLEMENT),
    ("review.yaml", ACTION_REVIEW),
    ("plan_comment_response.yaml", ACTION_PLAN_COMMENT_RESPONSE),
    ("plan.yaml", ACTION_PLAN),
];

/// The actions `eom init` writes: every shipped one, since `delivery.yaml`
/// uses the driver's plan and the planner's. The pipelines it writes depend on the repository
/// (`init::pipelines`).
pub const INIT_ACTIONS: &[(&str, &str)] = ACTIONS;

/// `delivery.yaml` with an `approve-push` person step between `sync` and
/// `publish`, for a repository where the person asked to say yes before
/// each push (`eom init --ask-before-push`, or `ask_before_push` in the
/// registry). Off by default (plan §4). Edited as text, so the template's comments stay.
pub fn delivery_with_approve_push() -> String {
    let out = DELIVERY.replacen(
        "      synced: publish\n",
        "      synced: approve-push               # you asked to say yes before each push\n",
        1,
    );
    out.replacen(
        "  - id: publish\n",
        "  - id: approve-push
    kind: person
    question: \"The work is verified and scanned. Push it?\"
    results: [approved, rework, abandon]
    routes: { approved: publish, rework: implement, abandon: abandoned }

  - id: publish\n",
        1,
    )
}

/// Every shipped pipeline and action, by its path under `eom/`, as `eom
/// init` writes them (`delivery.yaml` without `approve-push`).
pub fn files() -> Vec<(String, &'static str)> {
    PIPELINES
        .iter()
        .map(|(f, s)| (format!("pipelines/{f}"), *s))
        .chain(
            INIT_ACTIONS
                .iter()
                .map(|(f, s)| (format!("actions/{f}"), *s)),
        )
        .collect()
}
