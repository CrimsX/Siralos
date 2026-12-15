//! Generic workspace Tool adapters (Stage 3R R7.2, ADR 0038).
//!
//! Read tools wrap the R4 read-only primitives; `write` and `edit`
//! wrap the atomic staging and checkpoint lifecycle primitives;
//! `bash` prepares one exact command plan for approval, runs the
//! approved plan through the execution backend port (enforcing where
//! its probe passes, permission-only where approval is the authority),
//! and reports typed unavailability where execution is unproven. Each
//! Tool owns input validation, returns the canonical R7.1
//! `ToolExecutionResult`, and receives only the read-only
//! `CancellationSignal`. Mutation authorization (per-action approval)
//! is decided by the Host application executor, never here.

pub mod approval_audit;
pub mod bash_tool;
pub mod mutation_tools;
pub mod workspace_tools;

#[cfg(windows)]
pub mod rust_outline;

/// Reviewed scoped edit preparation and its scoped `edit` Tool registration.
#[cfg(windows)]
pub mod scoped_edit;
#[cfg(windows)]
pub use rust_outline::{
    PrebuiltOutline, RUST_OUTLINE_ABI, RUST_OUTLINE_TOOL_NAME,
    RustOutlineTool, activate_prebuilt_outline, select_prebuilt_outline,
};
#[cfg(windows)]
pub use scoped_edit::ScopedEditTool;

#[cfg(test)]
#[cfg(windows)]
mod rust_outline_proof;

/// One-time outside-folder Read for the opt-in Windows scoped session.
#[cfg(windows)]
pub(crate) mod outside_read;

pub use approval_audit::ApprovalAuditLog;
pub use bash_tool::BashTool;
pub use mutation_tools::{EditTool, WriteTool};
#[cfg(windows)]
pub use outside_read::{
    OutsidePathResolver, OutsideReadHost, OutsideReadTool, OutsideRequestTool,
};
pub use workspace_tools::{
    ReadTool, WorkspaceListTool, WorkspaceReadTool, WorkspaceSearchTool,
};
#[cfg(windows)]
pub use workspace_tools::{
    ScopedListTool, ScopedReadTool, ScopedSearchTool, ScopedToolset,
};
