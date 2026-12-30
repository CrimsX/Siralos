//! Core tool contracts and the conversation loop.
//!
//! This module owns the domain-neutral tool surface: the capability
//! identifier, immutable ordered Tool Registry, callable Tool seam, the
//! one-call/one-result pairing invariant, approved-visible-surface guard,
//! per-dispatch approval resolution, round budget, closed Tool-loop event
//! set, and the synchronous pull-based [`session::Conversation`] around the
//! bounded provider turn. No async runtime, threads, locks, or shared
//! synchronization are introduced.

pub mod approval;
pub mod audit;
pub mod budget;
pub mod capability;
pub mod display_input;
pub mod events;
pub mod failure;
pub mod guidance;
pub mod hook;
pub mod permission;
pub mod registry;
pub mod session;

#[cfg(test)]
mod projection_tests;
#[cfg(test)]
mod tests;

pub use approval::{
    ActionDigest, ApprovalError, ApprovalPreparation, ApprovalPreview,
    ApprovalRequest, ApprovalVerdict, MAX_APPROVAL_FEEDBACK_BYTES,
    MAX_APPROVAL_PREVIEW_LINE_CHARS, MAX_APPROVAL_PREVIEW_LINES,
    PreparedAction, SharedApprovalResolver, action_digest,
    canonical_input_json, prepared_action_digest,
};
pub use audit::{
    ApprovalAudit, ApprovalAuditError, ApprovalAuditRecord,
    ApprovalAuditVerdict, MAX_AUDIT_STATUS_BYTES, MAX_AUDIT_TOOL_BYTES,
};
pub use budget::{DEFAULT_MAX_TOOL_ROUNDS, MAX_TOOL_ROUNDS, RoundBudget};
pub use capability::{
    CapabilityId, CapabilityIdError, MAX_CAPABILITY_ID_BYTES,
};
pub use display_input::{
    DisplayInput, MAX_DISPLAY_INPUT_LENGTH, to_display_input,
};
pub use events::ToolLoopEvent;
pub use failure::{
    FAILURE_TRUNCATION_MARKER, FailureLedger, FailureObservation,
    FailureRecord, INVALID_INPUT_STATUS, MAX_FAILURE_DETAIL_BYTES,
    MAX_FAILURE_RECORDS, MAX_FAILURE_TOOL_NAME_BYTES, OBSERVED_FAILURE_STATUS,
};
pub use guidance::{SharedToolCallGuidance, ToolCallGuidance};
pub use hook::{PreToolUseDecision, PreToolUseHooks, SharedPreToolUseHooks};
pub use permission::{
    ApprovalMode, PermissionMode, WhitelistEntry, WorkspaceWhitelist,
};
pub use registry::{
    ApprovedToolSurface, RegisteredToolInfo, Tool, ToolRegistry,
    ToolRegistryError,
};
pub use session::{
    CompactionError, CompactionReport, Conversation, HistorySeedError,
    MAX_COMPACTION_SUMMARY_BYTES, MAX_REWIND_TURNS, PromptStartError,
    RewindError, RewindReport, validate_history_seed,
};
