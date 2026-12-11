//! The pipelines and actions EO Mini ships, built into the binary.

pub const MINIMAL: &str = include_str!("../templates/pipelines/minimal.yaml");
pub const DELIVERY: &str = include_str!("../templates/pipelines/delivery.yaml");

pub const ACTION_IMPLEMENT: &str = include_str!("../templates/actions/implement.yaml");
pub const ACTION_REVIEW: &str = include_str!("../templates/actions/review.yaml");
pub const ACTION_PLAN_COMMENT_RESPONSE: &str =
    include_str!("../templates/actions/plan_comment_response.yaml");

/// Every shipped pipeline, by file name.
pub const PIPELINES: &[(&str, &str)] = &[("minimal.yaml", MINIMAL), ("delivery.yaml", DELIVERY)];

/// Every shipped action, by file name.
pub const ACTIONS: &[(&str, &str)] = &[
    ("implement.yaml", ACTION_IMPLEMENT),
    ("review.yaml", ACTION_REVIEW),
    ("plan_comment_response.yaml", ACTION_PLAN_COMMENT_RESPONSE),
];

/// What `eom init` writes in phase 1: the minimal pipeline and the actions it uses.
pub const INIT_PIPELINES: &[(&str, &str)] = &[("minimal.yaml", MINIMAL)];
pub const INIT_ACTIONS: &[(&str, &str)] = &[
    ("implement.yaml", ACTION_IMPLEMENT),
    ("review.yaml", ACTION_REVIEW),
];

/// `delivery.yaml` with an `approve-push` person step between `sync` and
/// `publish`, for a public repository: the person says yes before each push
/// (plan §8). Edited as text, so the template's comments stay.
pub fn delivery_with_approve_push() -> String {
    let out = DELIVERY.replacen(
        "      synced: publish\n",
        "      synced: approve-push               # a public repository: the person says yes before each push\n",
        1,
    );
    out.replacen(
        "  - id: publish\n",
        "  - id: approve-push
    kind: person
    question: \"The work is verified and ready to push to the public repository. Push it?\"
    results: [approved, rework, abandon]
    routes: { approved: publish, rework: implement, abandon: abandoned }

  - id: publish\n",
        1,
    )
}
