//! Generic workspace Tool adapters (Stage 3R R7.2, ADR 0038).
//!
//! Read tools wrap the R4 read-only primitives; `write` and `edit`
//! wrap the atomic staging and checkpoint lifecycle primitives;
//! `bash` wraps the sandbox backend port and reports typed
//! unavailability where enforcement is unproven. Each
//! Tool owns input validation, returns the canonical R7.1
//! `ToolExecutionResult`, and receives only the read-only
//! `CancellationSignal`. Mutation authorization (per-action approval)
//! is decided by the Host application executor, never here.

pub mod bash_tool;
pub mod context;
pub mod context_events;
pub mod mutation_tools;
pub mod workspace_tools;

/// One-time outside-folder Read for the opt-in Windows scoped session.
#[cfg(windows)]
pub(crate) mod outside_read;

pub use bash_tool::BashTool;
pub use context::{
    ContextExpandTool, ContextInspectTool, ContextSearchTool, ContextToolState,
};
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
