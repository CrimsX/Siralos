//! Generic workspace and project foundation (Stage 3R R4, ADR 0016).
//!
//! Domain-neutral host semantics for workspace identity, safe
//! workspace-relative paths, bounded read/list/search contracts, and the
//! fixed workspace limits.
//!
//! `siralos-core` owns no filesystem, process, or domain behavior:
//! actual workspace reads, bounded traversal, and concrete enforcement live
//! in `siralos-adapters`. This module contains
//! no language-specific parsing and treats every workspace file as opaque
//! data.

pub mod bounds;
pub mod path;

pub use bounds::{WORKSPACE_LIMITS, WorkspaceLimits};
pub use path::{
    PathValidationError, WorkspaceRelativePath,
    is_protected_behavioral_config_path, is_protected_write_target,
};
