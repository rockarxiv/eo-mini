//! EO Mini (working name): the control for a pipeline that an agent session drives.
//!
//! Slice 1 holds the foundations: the project store, `eom init`, the pipeline
//! validator, and the read-only `status` and `log` commands. See docs/slices.md.

pub mod actions;
pub mod commands;
pub mod contract;
pub mod doctor;
pub mod git;
pub mod ids;
pub mod init;
pub mod paths;
pub mod pipeline;
pub mod project;
pub mod scripts;
pub mod store;
pub mod templates;
pub mod validate;

/// The binary's version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
