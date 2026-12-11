//! The pipelines and actions EO Mini ships, built into the binary.

pub const MINIMAL: &str = include_str!("../templates/pipelines/minimal.yaml");
pub const DELIVERY: &str = include_str!("../templates/pipelines/delivery.yaml");
/// A temporary pipeline for trying slice 3 (worktree, then a review step). It
/// goes once minimal.yaml runs, in slice 4.
pub const TRY: &str = include_str!("../templates/pipelines/try.yaml");

pub const ACTION_IMPLEMENT: &str = include_str!("../templates/actions/implement.yaml");
pub const ACTION_REVIEW: &str = include_str!("../templates/actions/review.yaml");
pub const ACTION_PLAN_COMMENT_RESPONSE: &str =
    include_str!("../templates/actions/plan_comment_response.yaml");

/// Every shipped pipeline, by file name.
pub const PIPELINES: &[(&str, &str)] = &[
    ("minimal.yaml", MINIMAL),
    ("delivery.yaml", DELIVERY),
    ("try.yaml", TRY),
];

/// Every shipped action, by file name.
pub const ACTIONS: &[(&str, &str)] = &[
    ("implement.yaml", ACTION_IMPLEMENT),
    ("review.yaml", ACTION_REVIEW),
    ("plan_comment_response.yaml", ACTION_PLAN_COMMENT_RESPONSE),
];

/// What `eom init` writes in phase 1: the minimal pipeline, the actions it
/// uses, and the temporary try pipeline.
pub const INIT_PIPELINES: &[(&str, &str)] = &[("minimal.yaml", MINIMAL), ("try.yaml", TRY)];
pub const INIT_ACTIONS: &[(&str, &str)] = &[
    ("implement.yaml", ACTION_IMPLEMENT),
    ("review.yaml", ACTION_REVIEW),
];
