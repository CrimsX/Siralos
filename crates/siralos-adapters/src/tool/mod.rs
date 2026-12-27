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

/// Reviewed scoped edit preparation and its scoped `edit` Tool registration.
#[cfg(windows)]
pub mod scoped_edit;
#[cfg(windows)]
pub use scoped_edit::ScopedEditTool;

pub use approval_audit::ApprovalAuditLog;
pub use bash_tool::BashTool;
pub use mutation_tools::{EditTool, WriteTool};
pub use workspace_tools::{
    ReadTool, WorkspaceListTool, WorkspaceReadTool, WorkspaceSearchTool,
};
#[cfg(windows)]
pub use workspace_tools::{
    ScopedListTool, ScopedReadTool, ScopedSearchTool, ScopedToolset,
};
