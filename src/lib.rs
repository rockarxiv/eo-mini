//! EO Mini (working name): the control for a pipeline that an agent session drives.
//!
//! Slice 1 holds the foundations: the project store, `eom init`, the pipeline
//! validator, and the read-only `status` and `log` commands. Slice 2 adds items,
//! the job runner, the worktree and cleanup scripts and `eom mcp`. Slice 3 adds
//! orders and the driver loop (`orders`). See docs/slices.md.

pub mod actions;
pub mod agents;
pub mod attachments;
pub mod branches;
pub mod browse;
pub mod calls;
pub mod claude;
pub mod codex;
pub mod commands;
pub mod commenters;
pub mod contract;
pub mod custom;
pub mod doctor;
pub mod edit;
pub mod engine;
pub mod follow;
pub mod gc;
pub mod git;
pub mod github;
pub mod groups;
pub mod hosts;
pub mod ids;
pub mod ignore_checks;
pub mod init;
pub mod item_reviewers;
pub mod jobs;
pub mod linked_prs;
pub mod listen;
pub mod mcp;
pub mod models;
pub mod orders;
pub mod overview;
pub mod paths;
pub mod pause;
pub mod pipeline;
pub mod poll;
pub mod pr_assignees;
pub mod pr_description;
pub mod pr_labels;
pub mod pr_template;
pub mod preview;
pub mod proc;
pub mod profiles;
pub mod project;
pub mod projects;
pub mod reference;
pub mod registry;
pub mod repos;
pub mod roles;
pub mod runlog;
pub mod sandbox;
pub mod scan;
pub mod scripts;
pub mod secret_patterns;
pub mod secrets;
pub mod setup_secrets;
pub mod shell;
pub mod shipped;
pub mod snapshot;
pub mod ssh_agent;
pub mod stats;
pub mod store;
pub mod templates;
pub mod timer;
pub mod transfer;
pub mod tray;
pub mod unblock;
pub mod update;
pub mod validate;
pub mod wait;
pub mod watcher;
#[cfg(windows)]
pub mod win;
pub mod worker_files;

/// Only the tagged release workflow stamps a version, even with --release.
pub const VERSION: &str = match option_env!("EOM_RELEASE_VERSION") {
    Some(version) => version,
    None => "0.0.0-dev",
};
