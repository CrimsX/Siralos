//! Synchronous pull-based Application Tool Loop around the R7.1
//! bounded provider turn.
//!
//! The TypeScript reference exposes an async generator. Rust represents
//! the same observable behavior as an explicit pull machine: the Host
//! calls [`SiralosApplication::poll_event`] one event at a time,
//! cancellation is Host-owned between polls, and a second
//! [`SiralosApplication::send_prompt`] while a response is active
//! receives the typed `AlreadyResponding` rejection. No async runtime,
//! thread, lock, or shared synchronization is introduced.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::projection::{
    LastProjection, ProjectedRequest, ProjectionInput, ProjectionService,
    capacity::ContextCapacity, evidence::EvidenceProjectorOptions,
    pressure::PressureState, segments::SegmentInput,
    visibility::ProjectionMode,
};
use crate::provider::{
    AssistantToolCallInput, CancellationToken, ConversationItem,
    ModelProvider, ProviderEvent, ToolDefinition, ToolExecutionResult,
    TranscriptFailure, TurnOutcome, TurnStep, TurnToolCall,
    open_provider_turn, validate_conversation_items,
};
use crate::tool::approval::{
    ApprovalPreparation, ApprovalPreview, ApprovalRequest, ApprovalVerdict,
    PreparedAction, SharedApprovalResolver, canonical_input_json,
    prepared_action_digest,
};
use crate::tool::audit::{
    ApprovalAudit, ApprovalAuditRecord, ApprovalAuditVerdict,
};
use crate::tool::budget::RoundBudget;
use crate::tool::capability::CapabilityId;
use crate::tool::display_input::{DisplayInput, to_display_input};
use crate::tool::events::ToolLoopEvent;
use crate::tool::failure::{FailureLedger, FailureObservation, FailureRecord};
use crate::tool::hook::{PreToolUseDecision, SharedPreToolUseHooks};
use crate::tool::permission::ApprovalMode;
use crate::tool::registry::{ApprovedToolSurface, Tool, ToolRegistry};

/// Maximum bytes accepted for one user prompt.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// Maximum number of detached conversation items retained at idle.
pub const MAX_HISTORY_ITEMS: usize = 256;
/// Maximum aggregate serialized bytes retained at idle.
pub const MAX_HISTORY_BYTES: usize = 1024 * 1024;

/// Deterministic skipped-call cancellation message.
const CANCELLED_BEFORE_EXECUTION_MESSAGE: &str =
    "The tool call was cancelled before it executed.";

/// View of one executable tool call supplied by the model.
#[derive(Debug, Clone, Copy)]
struct ToolCallView<'a> {
    call_id: &'a str,
    tool_name: &'a str,
    input: &'a serde_json::Value,
    ordered_json: Option<&'a str>,
}

impl ToolCallView<'_> {
    fn display_input(&self) -> DisplayInput {
        let serialized = match self.ordered_json {
            Some(json) => json.to_owned(),
            None => serde_json::to_string(self.input)
                .expect("serde_json::Value is always serializable"),
        };
        to_display_input(&serialized)
    }
}

/// Events plus the owned result of one executable call.
struct ToolCallExecution {
    events: Vec<ToolLoopEvent>,
    result: ToolExecutionResult,
}

/// Why a prompt could not be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptStartError {
    /// Another prompt response is still active.
    AlreadyResponding,
    /// The prompt or resulting history exceeds the Host byte/item budget.
    TooLong,
}

impl PromptStartError {
    /// The exact externally observable message.
    pub fn message(&self) -> &'static str {
        match self {
            Self::AlreadyResponding => {
                "Siralos is already responding to a prompt."
            }
            Self::TooLong => "Prompt exceeds the Host conversation budget.",
        }
    }
}

impl fmt::Display for PromptStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for PromptStartError {}

/// Why a seeded conversation history was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistorySeedError {
    /// Another prompt response is still active.
    AlreadyResponding,
    /// The seed exceeds the Host item or byte budget.
    TooLong,
    /// The seed is not a paired provider transcript.
    InvalidTranscript(TranscriptFailure),
}

impl HistorySeedError {
    /// The exact externally observable message.
    pub fn message(&self) -> String {
        match self {
            Self::AlreadyResponding => {
                "Siralos is already responding to a prompt.".to_owned()
            }
            Self::TooLong => {
                "Conversation history exceeds the Host conversation budget."
                    .to_owned()
            }
            Self::InvalidTranscript(failure) => {
                format!(
                    "Conversation history is not a paired transcript: {}",
                    failure.message()
                )
            }
        }
    }
}

impl fmt::Display for HistorySeedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for HistorySeedError {}

/// Validate one conversation seed against the application's own logical
/// limits and the core transcript-pairing validator.
///
/// The limits are the exact ones [`SiralosApplication::send_prompt`] and
/// the idle restore path enforce: at most [`MAX_HISTORY_ITEMS`] items and
/// at most [`MAX_HISTORY_BYTES`] serialized history bytes.
pub fn validate_history_seed(
    items: &[ConversationItem],
) -> Result<(), HistorySeedError> {
    if items.len() > MAX_HISTORY_ITEMS
        || history_bytes(items) > MAX_HISTORY_BYTES
    {
        return Err(HistorySeedError::TooLong);
    }
    validate_conversation_items(items)
        .map_err(HistorySeedError::InvalidTranscript)
}

/// Denial text for a call whose action cannot be presented for
/// review. Shared by the gate and the plain-tool Ask arm so the
/// frozen wording lives once.
fn unreviewable_denial(capability: &CapabilityId) -> String {
    format!(
        "Capability {capability} requires approval, but this tool does not support a reviewable preparation protocol; the call was denied without execution."
    )
}

/// Denial text for an approval-gated call when no resolver is configured.
fn missing_approval_denial(capability: &CapabilityId) -> String {
    format!(
        "Capability {capability} requires a one-time host approval for this exact action; no matching approval was recorded, so the call was denied without execution."
    )
}

/// Denial text for an approval-gated call the host reviewer declined.
fn host_denied_denial(capability: &CapabilityId) -> String {
    format!(
        "Capability {capability} requires a one-time host approval for this exact action; the host denied the request, so the call was denied without execution."
    )
}

/// Denial text for a prepared action whose preparation failed.
fn preparation_refused_denial(
    capability: &CapabilityId,
    reason: &str,
) -> String {
    let reason = reason.trim();
    if reason.is_empty() {
        return format!(
            "Capability {capability} could not prepare an exact action for approval; the call was denied without execution."
        );
    }
    format!(
        "Capability {capability} could not prepare an exact action for approval: {reason} The call was denied without execution."
    )
}

/// Denial text for a prepared action whose post-approval recheck
/// refused the resolution it depended on.
fn prepared_recheck_denial(capability: &CapabilityId, reason: &str) -> String {
    let reason = reason.trim();
    if reason.is_empty() {
        return format!(
            "Capability {capability} prepared action failed its post-approval recheck; the call was denied without execution."
        );
    }
    format!(
        "Capability {capability} prepared action failed its post-approval recheck: {reason} The call was denied without execution."
    )
}

/// Denial text for a prepared action that changed while under review.
fn prepared_review_mismatch_denial(capability: &CapabilityId) -> String {
    format!(
        "Capability {capability} prepared action changed before execution; the call was denied without execution."
    )
}

/// Denial text for a prepared action without an exact binding.
fn prepared_missing_binding_denial(capability: &CapabilityId) -> String {
    format!(
        "Capability {capability} prepared action did not provide an exact binding; the call was denied without execution."
    )
}

/// Generic reviewable preview for a plain tool forced to manual review by a
/// PreToolUse hook. It carries a bounded exact-input prefix; approval remains
/// bound to the complete canonical action digest.
fn generic_approval_preview(
    tool_name: &str,
    input: &serde_json::Value,
) -> ApprovalPreview {
    let canonical = canonical_input_json(input);
    let mut preview: String = canonical.chars().take(160).collect();
    if canonical.chars().count() > 160 {
        preview.push_str("...");
    }
    ApprovalPreview {
        title: format!("run {tool_name}"),
        lines: vec![format!("input: {preview}")],
    }
}

/// Exact cancellation text for an approved-or-pending prepared action.
const PREPARED_CANCELLED_MESSAGE: &str =
    "The prepared action was cancelled before execution.";

/// The existing generic failed-tool outcome used for guarded panics.
const GENERIC_TOOL_FAILURE_MESSAGE: &str =
    "The provider failed with an unknown error.";

/// Build the existing generic failed-tool outcome.
fn generic_tool_failure() -> ToolExecutionResult {
    ToolExecutionResult::Failed {
        message: GENERIC_TOOL_FAILURE_MESSAGE.to_owned(),
    }
}

/// Read both review-state fields under the same panic guard.
///
/// A panic in either new read becomes `Err(())`; the caller returns the
/// generic failed outcome and drops the prepared value it still owns.
fn read_prepared_review_state(
    prepared: &dyn PreparedAction,
) -> Result<(ApprovalPreview, String), ()> {
    let preview = catch_unwind(AssertUnwindSafe(|| prepared.preview()))
        .map_err(|_| ())?;
    let binding = catch_unwind(AssertUnwindSafe(|| prepared.binding()))
        .map_err(|_| ())?;
    Ok((preview, binding))
}

/// Read the plan digest under the same panic guard as the review state.
///
/// A panicking read is a Host programming defect, never a decision: the
/// caller returns the existing generic failed outcome and drops the
/// prepared value.
fn read_prepared_plan_digest(
    prepared: &dyn PreparedAction,
) -> Result<Option<String>, ()> {
    catch_unwind(AssertUnwindSafe(|| {
        prepared.plan_digest().map(str::to_owned)
    }))
    .map_err(|_| ())
}

/// The plan and approval identity one prepared decision is audited
/// against.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedAudit {
    tool_name: String,
    call_id: String,
    plan_digest: Option<String>,
    approval_digest: String,
    task_revision: Option<u64>,
}

/// Outcome of the per-action approval gate for one dispatch.
enum ApprovalGate {
    /// Plain path: invoke the Tool's normal `execute`.
    Execute,
    /// Reviewable prepared action running under Auto approval: execute the
    /// reviewed preparation without a user decision or approval audit record.
    AutoPrepared(Box<dyn PreparedAction>),
    /// Exact prepared action: invoke the preparation instead, with the
    /// identity the audit ties the decision and terminal status to.
    Prepared(Box<dyn PreparedAction>, PreparedAudit),
    /// Deny with the exact Host message, plus an audit-write diagnostic
    /// when the record could not be appended.
    Denied { message: String, audit_failure: Option<String> },
    /// Stop with the exact Host cancellation message, plus an
    /// audit-write diagnostic when the record could not be appended.
    Cancelled { message: String, audit_failure: Option<String> },
    /// Stop with the existing generic failed-tool outcome.
    Failed,
}

/// Host Tool-call executor: the exact per-call authorization gate order
/// plus guarded `Tool::execute`.
#[derive(Clone)]
struct HostToolExecutor<'a> {
    registry: &'a ToolRegistry,
    approval_mode: ApprovalMode,
    pre_tool_use: Option<SharedPreToolUseHooks>,
    surface: Option<ApprovedToolSurface>,
    /// Task revision the current machine carries (the projection
    /// configuration revision; `None` on the direct R7.2 path).
    /// Prepared approval digests and requests carry this revision.
    task_revision: Option<u64>,
    /// Synchronous approval resolver for the interactive frontends
    /// (see [`SharedApprovalResolver`]). `None` everywhere else:
    /// headless, harness, and evaluation deny without asking.
    resolver: Option<SharedApprovalResolver>,
    /// Host-owned approval audit sink; `None` writes nothing.
    audit: Option<Rc<dyn ApprovalAudit>>,
    /// Bounded diagnostics shared with the application: an audit write
    /// failure is reported here and lands in the failure ledger.
    audit_diagnostics: Rc<RefCell<Vec<FailureObservation>>>,
}

impl HostToolExecutor<'_> {
    /// Provider-visible definitions in registry order.
    fn provider_tool_definitions(&self) -> Vec<ToolDefinition> {
        self.registry
            .definitions()
            .into_iter()
            .map(|info| info.definition)
            .collect()
    }

    /// The per-action approval gate for one `requires_approval` call.
    ///
    /// The Tool's opt-in preparation hook decides which path runs. The
    /// default `Unprepared` path asks the synchronous resolver using the
    /// Tool's preview and denies when no resolver is configured.
    /// A `Prepared` path prepares once before approval, binds the exact
    /// preparation into the digest, and fails closed without executing
    /// when preparation is refused, the reviewer declines, a recheck
    /// changes, the post-approval resolution recheck refuses, or
    /// cancellation arrives. Dropping the prepared value on every refusal
    /// releases whatever it holds.
    fn approval_gate(
        &mut self,
        tool: &dyn Tool,
        capability: &CapabilityId,
        call: ToolCallView<'_>,
        cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ApprovalGate {
        self.approval_gate_with_fallback(
            tool,
            capability,
            call,
            cancellation,
            false,
        )
    }

    fn approval_gate_with_fallback(
        &mut self,
        tool: &dyn Tool,
        capability: &CapabilityId,
        call: ToolCallView<'_>,
        cancellation: crate::provider::CancellationSignal<'_>,
        allow_generic_preview: bool,
    ) -> ApprovalGate {
        let preparation = match catch_unwind(AssertUnwindSafe(|| {
            tool.prepare_approval(call.input, cancellation)
        })) {
            Ok(preparation) => preparation,
            Err(_) => return ApprovalGate::Failed,
        };
        match preparation {
            ApprovalPreparation::Unprepared => self.plain_approval_gate(
                tool,
                capability,
                call,
                allow_generic_preview,
            ),
            ApprovalPreparation::Prepared(prepared) => self
                .prepared_approval_gate(
                    capability,
                    call,
                    prepared,
                    cancellation,
                ),
            ApprovalPreparation::Refused(reason) => ApprovalGate::Denied {
                message: preparation_refused_denial(capability, &reason),
                audit_failure: None,
            },
        }
    }

    /// Auto-mode reviewable path: prepare and recheck the exact action, then
    /// execute it without recording a human approval that never happened.
    fn auto_approval_gate(
        &mut self,
        capability: &CapabilityId,
        call: ToolCallView<'_>,
        cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ApprovalGate {
        let preparation = match catch_unwind(AssertUnwindSafe(|| {
            let tool = self
                .registry
                .get(call.tool_name)
                .expect("tool resolved before approval gate");
            tool.prepare_approval(call.input, cancellation)
        })) {
            Ok(preparation) => preparation,
            Err(_) => return ApprovalGate::Failed,
        };
        match preparation {
            ApprovalPreparation::Unprepared => ApprovalGate::Execute,
            ApprovalPreparation::Prepared(prepared) => {
                self.auto_prepared_gate(capability, prepared, cancellation)
            }
            ApprovalPreparation::Refused(reason) => ApprovalGate::Denied {
                message: preparation_refused_denial(capability, &reason),
                audit_failure: None,
            },
        }
    }

    fn auto_prepared_gate(
        &mut self,
        capability: &CapabilityId,
        prepared: Box<dyn PreparedAction>,
        cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ApprovalGate {
        let (preview, binding) =
            match read_prepared_review_state(prepared.as_ref()) {
                Ok(state) => state,
                Err(()) => return ApprovalGate::Failed,
            };
        if binding.trim().is_empty() {
            return ApprovalGate::Denied {
                message: prepared_missing_binding_denial(capability),
                audit_failure: None,
            };
        }
        if cancellation.is_cancelled() {
            return ApprovalGate::Cancelled {
                message: PREPARED_CANCELLED_MESSAGE.to_owned(),
                audit_failure: None,
            };
        }
        let (current_preview, current_binding) =
            match read_prepared_review_state(prepared.as_ref()) {
                Ok(state) => state,
                Err(()) => return ApprovalGate::Failed,
            };
        if current_binding != binding || current_preview != preview {
            return ApprovalGate::Denied {
                message: prepared_review_mismatch_denial(capability),
                audit_failure: None,
            };
        }
        match catch_unwind(AssertUnwindSafe(|| prepared.recheck())) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                return ApprovalGate::Denied {
                    message: prepared_recheck_denial(capability, &reason),
                    audit_failure: None,
                };
            }
            Err(_) => return ApprovalGate::Failed,
        }
        ApprovalGate::AutoPrepared(prepared)
    }

    /// The approval path for tools without prepared state.
    fn plain_approval_gate(
        &mut self,
        tool: &dyn Tool,
        capability: &CapabilityId,
        call: ToolCallView<'_>,
        allow_generic_preview: bool,
    ) -> ApprovalGate {
        let preview = tool.approval_preview(call.input).or_else(|| {
            allow_generic_preview
                .then(|| generic_approval_preview(call.tool_name, call.input))
        });
        let Some(preview) = preview else {
            return ApprovalGate::Denied {
                message: unreviewable_denial(capability),
                audit_failure: None,
            };
        };
        match self.resolve_approval(capability, call.tool_name, preview) {
            Ok(_) => ApprovalGate::Execute,
            Err(message) => {
                ApprovalGate::Denied { message, audit_failure: None }
            }
        }
    }

    /// Ask the Host resolver about one exact action.
    ///
    /// The preview is moved into the request and returned on approval, so
    /// prepared callers can run their post-approval recheck without cloning.
    fn resolve_approval(
        &mut self,
        capability: &CapabilityId,
        tool_name: &str,
        preview: ApprovalPreview,
    ) -> Result<ApprovalPreview, String> {
        let Some(resolver) = &self.resolver else {
            return Err(missing_approval_denial(capability));
        };
        let request = ApprovalRequest {
            tool_name: tool_name.to_owned(),
            task_revision: self.task_revision,
            preview,
        };
        match resolver.resolve(&request) {
            ApprovalVerdict::Deny => Err(host_denied_denial(capability)),
            ApprovalVerdict::Approve => Ok(request.preview),
        }
    }

    /// Append one audit record, returning the bounded diagnostic when
    /// the record could not be written.
    ///
    /// The failure is queued on the existing failure ledger and also
    /// returned so the caller can mark the Tool result: the call keeps
    /// its own outcome, and an unrecorded approval is never silent.
    fn record_audit(
        &self,
        subject: &PreparedAudit,
        verdict: ApprovalAuditVerdict,
        terminal_status: &'static str,
    ) -> Option<String> {
        let audit = self.audit.as_ref()?;
        let record = match ApprovalAuditRecord::new(
            &subject.tool_name,
            subject.plan_digest.as_deref(),
            &subject.approval_digest,
            subject.task_revision,
            verdict,
            terminal_status,
        ) {
            Ok(record) => record,
            Err(error) => {
                return Some(
                    self.report_audit_failure(subject, error.message()),
                );
            }
        };
        match audit.record(&record) {
            Ok(()) => None,
            Err(reason) => Some(self.report_audit_failure(subject, &reason)),
        }
    }

    /// Report one audit failure on the existing diagnostic surfaces:
    /// the bounded failure ledger, plus the returned text the caller
    /// adds to the Tool result.
    fn report_audit_failure(
        &self,
        subject: &PreparedAudit,
        reason: &str,
    ) -> String {
        let detail =
            format!("approval audit record could not be written: {reason}");
        self.audit_diagnostics.borrow_mut().push(
            FailureObservation::host_diagnostic(
                &subject.call_id,
                &subject.tool_name,
                &detail,
            ),
        );
        detail
    }

    /// The exact prepared approval path.
    ///
    /// Preparation already succeeded and the value is owned by this
    /// gate. The preview, binding, and plan digest are captured, the
    /// prepared digest is computed, and the Host resolver is asked about
    /// the exact preview. After approval, the review state is read again
    /// and the preparation rechecks every external resolution it bound.
    /// Every exit other than Prepared drops the value, which is the
    /// cleanup seam. New preparation, review-state reads, and the
    /// recheck are panic-contained and produce the existing generic
    /// failed outcome.
    ///
    /// Exactly one audit record is written per decision: approved plus
    /// the terminal status at execution, denied, recheck-denied, or
    /// cancelled.
    fn prepared_approval_gate(
        &mut self,
        capability: &CapabilityId,
        call: ToolCallView<'_>,
        prepared: Box<dyn PreparedAction>,
        cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ApprovalGate {
        let (preview, binding) =
            match read_prepared_review_state(prepared.as_ref()) {
                Ok(state) => state,
                Err(()) => return ApprovalGate::Failed,
            };
        if binding.trim().is_empty() {
            return ApprovalGate::Denied {
                message: prepared_missing_binding_denial(capability),
                audit_failure: None,
            };
        }
        let plan_digest = match read_prepared_plan_digest(prepared.as_ref()) {
            Ok(digest) => digest,
            Err(()) => return ApprovalGate::Failed,
        };
        let digest = prepared_action_digest(
            call.tool_name,
            &canonical_input_json(call.input),
            self.task_revision,
            &binding,
        );
        let subject = PreparedAudit {
            tool_name: call.tool_name.to_owned(),
            call_id: call.call_id.to_owned(),
            plan_digest,
            approval_digest: digest.as_str().to_owned(),
            task_revision: self.task_revision,
        };
        if cancellation.is_cancelled() {
            let audit_failure = self.record_audit(
                &subject,
                ApprovalAuditVerdict::Cancelled,
                "cancelled",
            );
            return ApprovalGate::Cancelled {
                message: PREPARED_CANCELLED_MESSAGE.to_owned(),
                audit_failure,
            };
        }
        let approval =
            self.resolve_approval(capability, call.tool_name, preview);
        if cancellation.is_cancelled() {
            let audit_failure = self.record_audit(
                &subject,
                ApprovalAuditVerdict::Cancelled,
                "cancelled",
            );
            return ApprovalGate::Cancelled {
                message: PREPARED_CANCELLED_MESSAGE.to_owned(),
                audit_failure,
            };
        }
        let preview = match approval {
            Ok(preview) => preview,
            Err(message) => {
                let audit_failure = self.record_audit(
                    &subject,
                    ApprovalAuditVerdict::Denied,
                    "denied",
                );
                return ApprovalGate::Denied { message, audit_failure };
            }
        };
        let (current_preview, current_binding) =
            match read_prepared_review_state(prepared.as_ref()) {
                Ok(state) => state,
                Err(()) => return ApprovalGate::Failed,
            };
        if current_binding != binding || current_preview != preview {
            let audit_failure = self.record_audit(
                &subject,
                ApprovalAuditVerdict::Denied,
                "denied",
            );
            return ApprovalGate::Denied {
                message: prepared_review_mismatch_denial(capability),
                audit_failure,
            };
        }
        // Post-approval resolution recheck: a preparation that binds an
        // external resolution (a resolved executable path or the
        // resolved environment) re-runs that resolution through the
        // same seam the preparation used, so a swap between approval
        // and launch denies here instead of running another program or
        // another environment.
        match catch_unwind(AssertUnwindSafe(|| prepared.recheck())) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                let audit_failure = self.record_audit(
                    &subject,
                    ApprovalAuditVerdict::RecheckDenied,
                    "denied",
                );
                return ApprovalGate::Denied {
                    message: prepared_recheck_denial(capability, &reason),
                    audit_failure,
                };
            }
            Err(_) => return ApprovalGate::Failed,
        }
        ApprovalGate::Prepared(prepared, subject)
    }
}

impl HostToolExecutor<'_> {
    fn execute_call(
        &mut self,
        call: ToolCallView<'_>,
        cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ToolCallExecution {
        let mut events = vec![ToolLoopEvent::ToolStarted {
            call_id: call.call_id.to_owned(),
            tool_name: call.tool_name.to_owned(),
            display_input: call.display_input(),
        }];
        let Some(tool) = self.registry.get(call.tool_name) else {
            let message = format!("Unknown tool: {}.", call.tool_name);
            events.push(failure_event(call.call_id, call.tool_name, &message));
            return ToolCallExecution {
                events,
                result: ToolExecutionResult::Failed { message },
            };
        };
        if let Some(surface) = &self.surface {
            if !surface.contains(call.tool_name) {
                let message = format!(
                    "Tool {} is not in the projected tool schema for this session and was denied before execution.",
                    call.tool_name
                );
                events.push(failure_event(
                    call.call_id,
                    call.tool_name,
                    &message,
                ));
                return ToolCallExecution {
                    events,
                    result: ToolExecutionResult::Denied { message },
                };
            }
        }
        let capability = tool.capability();
        let hook_decision = match &self.pre_tool_use {
            Some(hooks) => catch_unwind(AssertUnwindSafe(|| {
                hooks.decide(call.tool_name, call.input, cancellation)
            }))
            .unwrap_or(PreToolUseDecision::Deny),
            None => PreToolUseDecision::Allow,
        };
        if hook_decision == PreToolUseDecision::Deny {
            let message = "PreToolUse hook denied this tool call.".to_owned();
            events.push(failure_event(call.call_id, call.tool_name, &message));
            return ToolCallExecution {
                events,
                result: ToolExecutionResult::Denied { message },
            };
        }
        let gate = match hook_decision {
            PreToolUseDecision::Deny => unreachable!(),
            PreToolUseDecision::Ask => {
                if tool.requires_approval() {
                    self.approval_gate(tool, capability, call, cancellation)
                } else {
                    self.approval_gate_with_fallback(
                        tool,
                        capability,
                        call,
                        cancellation,
                        true,
                    )
                }
            }
            PreToolUseDecision::Allow if tool.requires_approval() => {
                if self.approval_mode == ApprovalMode::Auto {
                    self.auto_approval_gate(capability, call, cancellation)
                } else {
                    self.approval_gate(tool, capability, call, cancellation)
                }
            }
            PreToolUseDecision::Allow => ApprovalGate::Execute,
        };
        let result = match gate {
            ApprovalGate::Execute => {
                execute_guarded(tool, call.input, cancellation)
            }
            ApprovalGate::AutoPrepared(prepared) => {
                execute_prepared_guarded(prepared, cancellation)
            }
            ApprovalGate::Prepared(prepared, subject) => {
                let result = execute_prepared_guarded(prepared, cancellation);
                if self
                    .record_audit(
                        &subject,
                        ApprovalAuditVerdict::Approved,
                        result.status_str(),
                    )
                    .is_some()
                {
                    mark_audit_failure(result)
                } else {
                    result
                }
            }
            ApprovalGate::Denied { message, audit_failure } => {
                let message =
                    with_audit_failure_marker(message, audit_failure);
                events.push(failure_event(
                    call.call_id,
                    call.tool_name,
                    &message,
                ));
                return ToolCallExecution {
                    events,
                    result: ToolExecutionResult::Denied { message },
                };
            }
            ApprovalGate::Cancelled { message, audit_failure } => {
                let message =
                    with_audit_failure_marker(message, audit_failure);
                events.push(ToolLoopEvent::ToolCancelled {
                    call_id: call.call_id.to_owned(),
                    tool_name: call.tool_name.to_owned(),
                });
                return ToolCallExecution {
                    events,
                    result: ToolExecutionResult::Cancelled { message },
                };
            }
            ApprovalGate::Failed => {
                let result = generic_tool_failure();
                events.push(outcome_event(
                    call.call_id,
                    call.tool_name,
                    &result,
                ));
                return ToolCallExecution { events, result };
            }
        };
        events.push(outcome_event(call.call_id, call.tool_name, &result));
        ToolCallExecution { events, result }
    }
}

/// Invoke a Tool exactly once; no automatic retries. A panicking Tool
/// implementation is converted to the reference non-Error throw result
/// (the Tool boundary is trusted Host code and the conversion is the
/// observable TypeScript catch semantics).
fn execute_guarded(
    tool: &dyn Tool,
    input: &serde_json::Value,
    cancellation: crate::provider::CancellationSignal<'_>,
) -> ToolExecutionResult {
    match catch_unwind(AssertUnwindSafe(|| tool.execute(input, cancellation)))
    {
        Ok(result) => result,
        Err(_) => generic_tool_failure(),
    }
}

/// Invoke one prepared action exactly once. Cancellation before the
/// call drops the preparation without executing it; a panic is contained
/// the same way as the plain Tool boundary and also drops the preparation.
fn execute_prepared_guarded(
    prepared: Box<dyn PreparedAction>,
    cancellation: crate::provider::CancellationSignal<'_>,
) -> ToolExecutionResult {
    if cancellation.is_cancelled() {
        return ToolExecutionResult::Cancelled {
            message: PREPARED_CANCELLED_MESSAGE.to_owned(),
        };
    }
    match catch_unwind(AssertUnwindSafe(|| prepared.execute(cancellation))) {
        Ok(result) => result,
        Err(_) => generic_tool_failure(),
    }
}

fn failure_event(
    call_id: &str,
    tool_name: &str,
    message: &str,
) -> ToolLoopEvent {
    ToolLoopEvent::ToolFailed {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        message: message.to_owned(),
    }
}

fn outcome_event(
    call_id: &str,
    tool_name: &str,
    result: &ToolExecutionResult,
) -> ToolLoopEvent {
    match result {
        ToolExecutionResult::Success { summary, .. } => {
            ToolLoopEvent::ToolCompleted {
                call_id: call_id.to_owned(),
                tool_name: tool_name.to_owned(),
                summary: summary.clone(),
            }
        }
        ToolExecutionResult::Cancelled { .. } => {
            ToolLoopEvent::ToolCancelled {
                call_id: call_id.to_owned(),
                tool_name: tool_name.to_owned(),
            }
        }
        other => ToolLoopEvent::ToolFailed {
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            message: other.message().to_owned(),
        },
    }
}

/// Marker appended to a Tool result when its approval audit record was
/// not written. The call keeps its own typed outcome; the marker keeps
/// the missing record visible on the same surface as every other Tool
/// result.
const AUDIT_FAILURE_MARKER: &str =
    " (approval audit record could not be written)";

/// Append the audit diagnostic marker to one gate message.
fn with_audit_failure_marker(
    message: String,
    audit_failure: Option<String>,
) -> String {
    match audit_failure {
        Some(_) => format!("{message}{AUDIT_FAILURE_MARKER}"),
        None => message,
    }
}

/// Append the audit diagnostic marker to a Tool result message.
fn mark_audit_failure(result: ToolExecutionResult) -> ToolExecutionResult {
    match result {
        ToolExecutionResult::Success { output, summary } => {
            ToolExecutionResult::Success {
                output,
                summary: format!("{summary}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::InvalidInput { message } => {
            ToolExecutionResult::InvalidInput {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::Denied { message } => {
            ToolExecutionResult::Denied {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::Conflict { message } => {
            ToolExecutionResult::Conflict {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::Failed { message } => {
            ToolExecutionResult::Failed {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::Cancelled { message } => {
            ToolExecutionResult::Cancelled {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::TimedOut { message } => {
            ToolExecutionResult::TimedOut {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::OutputLimit { message } => {
            ToolExecutionResult::OutputLimit {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::SandboxDenied { message } => {
            ToolExecutionResult::SandboxDenied {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::SandboxUnavailable { message } => {
            ToolExecutionResult::SandboxUnavailable {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::WorkspaceViolation { message } => {
            ToolExecutionResult::WorkspaceViolation {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
        ToolExecutionResult::Unavailable { message } => {
            ToolExecutionResult::Unavailable {
                message: format!("{message}{AUDIT_FAILURE_MARKER}"),
            }
        }
    }
}
/// One collected successful provider turn pending text replay and Tool
/// Round handling.
struct CollectedTurn {
    assistant_text: String,
    text_deltas: VecDeque<String>,
    tool_calls: Vec<TurnToolCall>,
}

enum Phase<'a> {
    Start,
    CollectTurn,
    // This request is disposable: after a Tool round, the machine returns to
    // CollectTurn and projects again from the current authoritative history.
    InvokeProvider {
        request: ProviderRequest,
        pressure_pending: bool,
    },
    EmitText {
        turn: CollectedTurn,
    },
    /// Streaming collection (S2 chunk 2): the machine pulls ONE provider
    /// event per step, so a frontend gets control (and can repaint)
    /// between events. Text deltas leave as they arrive; the collector
    /// keeps validating to the same outcome as the whole-turn path.
    StreamTurn {
        stream: Box<dyn Iterator<Item = ProviderEvent> + 'a>,
        collector: Box<crate::provider::ProviderTurnCollector>,
    },
    RunningRound {
        assistant_text: String,
    },
    Terminal {
        event: ToolLoopEvent,
    },
    Done,
}

enum ProviderRequest {
    Raw,
    Projected(Box<ProjectedRequest>),
}

/// One active prompt response machine.
struct ResponseMachine<'a, P: ModelProvider> {
    provider: &'a P,
    host: HostToolExecutor<'a>,
    token: CancellationToken,
    external_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    max_tool_rounds: RoundBudget,
    history: Vec<ConversationItem>,
    attempted_tool_rounds: u32,
    completed_tool_rounds: u32,
    provider_turns: u32,
    /// Whether to emit the `ProviderPending` keep-alive tick (S2 chunk
    /// 4b). OFF by default so the pinned event sequences -- the corpus and
    /// every unit test -- stay byte-identical; a frontend that can repaint
    /// turns it on.
    progress_ticks: bool,
    /// Retained tool calls still to execute in the active round.
    round_calls: VecDeque<TurnToolCall>,
    /// Assistant calls and tool results accumulated for the active round.
    round_transcript: Vec<ConversationItem>,
    /// Events produced by the current call, drained before the next call.
    round_pending_events: VecDeque<ToolLoopEvent>,
    /// Failures observed by the active round, drained by the application.
    round_pending_failures: Vec<FailureObservation>,
    /// Whether a tool returned cancelled and the remaining calls must be
    /// paired as skipped after the current events drain.
    round_finish_cancelled_after_events: bool,
    phase: Phase<'a>,
}

impl<'a, P: ModelProvider> ResponseMachine<'a, P> {
    fn new(
        provider: &'a P,
        host: HostToolExecutor<'a>,
        max_tool_rounds: RoundBudget,
        external_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Self {
        Self {
            provider,
            host,
            token: external_cancel.clone().map_or_else(
                CancellationToken::new,
                CancellationToken::with_external,
            ),
            external_cancel,
            max_tool_rounds,
            history: Vec::new(),
            attempted_tool_rounds: 0,
            completed_tool_rounds: 0,
            provider_turns: 0,
            progress_ticks: false,
            round_calls: VecDeque::new(),
            round_transcript: Vec::new(),
            round_pending_events: VecDeque::new(),
            round_pending_failures: Vec::new(),
            round_finish_cancelled_after_events: false,
            phase: Phase::Start,
        }
    }

    fn cancel(&self) {
        self.token.cancel();
    }

    /// Failures the active round observed since the last drain.
    ///
    /// The typed status exists only inside the round; the application
    /// ledger owns the sequence number and the byte bounds.
    fn take_failures(&mut self) -> Vec<FailureObservation> {
        std::mem::take(&mut self.round_pending_failures)
    }

    fn next_event(
        &mut self,
        mut projection_service: Option<&mut ProjectionService>,
        projection_config: &ApplicationProjectionConfig,
    ) -> Option<ToolLoopEvent> {
        loop {
            let phase = std::mem::replace(&mut self.phase, Phase::Done);
            match phase {
                Phase::Start => {
                    self.phase = Phase::CollectTurn;
                    return Some(ToolLoopEvent::ResponseStarted);
                }
                Phase::CollectTurn => {
                    if self.token.is_cancelled() {
                        self.phase = Phase::Terminal {
                            event: ToolLoopEvent::ResponseCancelled,
                        };
                        continue;
                    }
                    if let Some(service) = projection_service.as_deref_mut() {
                        let request = self.project_current_provider_turn(
                            service,
                            projection_config,
                        );
                        let pressure_pending =
                            request.pressure.state != PressureState::Normal;
                        self.phase = Phase::InvokeProvider {
                            request: ProviderRequest::Projected(Box::new(
                                request,
                            )),
                            pressure_pending,
                        };
                    } else {
                        self.phase = Phase::InvokeProvider {
                            request: ProviderRequest::Raw,
                            pressure_pending: false,
                        };
                    }
                }
                Phase::InvokeProvider { request, pressure_pending } => {
                    if self.token.is_cancelled() {
                        self.phase = Phase::Terminal {
                            event: ToolLoopEvent::ResponseCancelled,
                        };
                        continue;
                    }
                    if pressure_pending {
                        let (state, estimated_tokens, working_maximum) =
                            match &request {
                                ProviderRequest::Projected(request) => (
                                    request.pressure.state.as_str().to_owned(),
                                    request.pressure.estimated_tokens,
                                    request.pressure.working_maximum,
                                ),
                                ProviderRequest::Raw => {
                                    unreachable!(
                                        "raw provider requests have no pressure"
                                    )
                                }
                            };
                        self.phase = Phase::InvokeProvider {
                            request,
                            pressure_pending: false,
                        };
                        return Some(ToolLoopEvent::ContextPressure {
                            state,
                            estimated_tokens,
                            working_maximum,
                        });
                    }
                    if let ProviderRequest::Projected(projected) = &request {
                        if let Some(blocked) = &projected.blocked {
                            let message = blocked.message().to_owned();
                            self.phase = Phase::Terminal {
                                event: ToolLoopEvent::ResponseFailed {
                                    message,
                                },
                            };
                            continue;
                        }
                    }
                    self.provider_turns += 1;
                    // S2 chunk 2: OPEN the turn, then stream it one event
                    // per step instead of collecting it in one call.
                    let opened = match request {
                        ProviderRequest::Raw => {
                            let definitions =
                                self.host.provider_tool_definitions();
                            open_provider_turn(
                                self.provider,
                                self.history.as_slice(),
                                &definitions,
                                None,
                                &self.token,
                                self.external_cancel.clone(),
                            )
                        }
                        ProviderRequest::Projected(projected) => {
                            let projected = *projected;
                            open_provider_turn(
                                self.provider,
                                projected.messages.as_slice(),
                                &projected.tools,
                                projected.system,
                                &self.token,
                                self.external_cancel.clone(),
                            )
                        }
                    };
                    self.phase = match opened {
                        Ok((stream, collector)) => Phase::StreamTurn {
                            stream,
                            collector: Box::new(collector),
                        },
                        Err(outcome) => self.handle_provider_outcome(outcome),
                    };
                    // S2 chunk 4b: one keep-alive tick BEFORE the first
                    // pull. Waiting for the first byte can take seconds, and
                    // this is the last moment a frontend can paint
                    // "working" and read an interrupt key.
                    if self.progress_ticks
                        && matches!(self.phase, Phase::StreamTurn { .. })
                    {
                        return Some(ToolLoopEvent::ProviderPending);
                    }
                }
                Phase::StreamTurn { mut stream, mut collector } => {
                    // The generic stream holds the frontend's shared cancel
                    // flag; the Host is still the authority and checks its
                    // own token between pulls.
                    if self.token.is_cancelled() {
                        self.phase = Phase::Terminal {
                            event: ToolLoopEvent::ResponseCancelled,
                        };
                        continue;
                    }
                    match stream.next() {
                        None => {
                            let outcome =
                                Self::without_text_deltas(collector.finish());
                            self.phase = self.handle_provider_outcome(outcome);
                        }
                        Some(event) => {
                            // Ask the collector what this event ADDED
                            // instead of matching the event shape: a RAW
                            // event is validated (and becomes a delta)
                            // inside the collector.
                            let before = collector.text_delta_count();
                            let before_reasoning = collector.reasoning_count();
                            let step = collector.push(event);
                            let live_text = collector
                                .text_delta_at(before)
                                .map(str::to_owned);
                            let live_reasoning = collector
                                .reasoning_at(before_reasoning)
                                .map(str::to_owned);
                            match step {
                                TurnStep::Terminal(outcome) => {
                                    self.phase =
                                        self.handle_provider_outcome(outcome);
                                }
                                TurnStep::Stop => {
                                    let outcome = Self::without_text_deltas(
                                        collector.finish(),
                                    );
                                    self.phase =
                                        self.handle_provider_outcome(outcome);
                                }
                                TurnStep::Continue => {
                                    self.phase = Phase::StreamTurn {
                                        stream,
                                        collector,
                                    };
                                    if let Some(text) = live_text {
                                        // Live: the frontend sees the
                                        // answer as it arrives.
                                        return Some(
                                            ToolLoopEvent::TextDelta { text },
                                        );
                                    }
                                    if let Some(text) = live_reasoning {
                                        // Thinking streams too, on its own
                                        // channel: it never becomes the
                                        // answer or the history.
                                        return Some(
                                            ToolLoopEvent::ReasoningDelta {
                                                text,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Phase::EmitText { mut turn } => {
                    match turn.text_deltas.pop_front() {
                        Some(text) => {
                            self.phase = Phase::EmitText { turn };
                            return Some(ToolLoopEvent::TextDelta { text });
                        }
                        None => {
                            self.phase = self.handle_collected_turn(turn);
                        }
                    }
                }
                Phase::RunningRound { assistant_text } => {
                    if let Some(event) = self.round_pending_events.pop_front()
                    {
                        self.phase = Phase::RunningRound { assistant_text };
                        return Some(event);
                    }
                    if self.round_finish_cancelled_after_events {
                        self.phase = self.finish_cancelled_round();
                        continue;
                    }
                    if self.round_calls.is_empty() {
                        self.phase =
                            self.finish_completed_round(assistant_text);
                        continue;
                    }
                    if self.token.is_cancelled() {
                        self.phase = self.finish_cancelled_round();
                        continue;
                    }
                    let call = self
                        .round_calls
                        .pop_front()
                        .expect("checked non-empty");
                    match call {
                        TurnToolCall::Invalid {
                            call_id,
                            tool_name,
                            message,
                        } => {
                            self.round_pending_events.push_back(
                                ToolLoopEvent::ToolFailed {
                                    call_id: call_id.clone(),
                                    tool_name: tool_name.clone(),
                                    message: message.clone(),
                                },
                            );
                            self.round_pending_failures.push(
                                FailureObservation::invalid_input(
                                    &call_id, &tool_name, &message,
                                ),
                            );
                            self.round_transcript.push(
                                ConversationItem::ToolResult {
                                    call_id,
                                    tool_name,
                                    result: ToolExecutionResult::Failed {
                                        message,
                                    },
                                },
                            );
                        }
                        TurnToolCall::Execute {
                            call_id,
                            tool_name,
                            input,
                        } => {
                            let ordered_json =
                                input.ordered_json().map(str::to_owned);
                            let view = ToolCallView {
                                call_id: &call_id,
                                tool_name: &tool_name,
                                input: input.value(),
                                ordered_json: ordered_json.as_deref(),
                            };
                            let cancellation = self.token.signal();
                            let execution =
                                self.host.execute_call(view, cancellation);
                            self.round_pending_events.extend(execution.events);
                            if let Some(failure) =
                                FailureObservation::from_result(
                                    &call_id,
                                    &tool_name,
                                    &execution.result,
                                )
                            {
                                self.round_pending_failures.push(failure);
                            }
                            let cancelled =
                                execution.result.status_str() == "cancelled";
                            self.round_transcript.push(
                                ConversationItem::ToolResult {
                                    call_id,
                                    tool_name,
                                    result: execution.result,
                                },
                            );
                            if cancelled {
                                self.round_finish_cancelled_after_events =
                                    true;
                            }
                        }
                    }
                    self.phase = Phase::RunningRound { assistant_text };
                }
                Phase::Terminal { event } => {
                    self.phase = Phase::Done;
                    return Some(event);
                }
                Phase::Done => return None,
            }
        }
    }

    fn project_current_provider_turn(
        &mut self,
        service: &mut ProjectionService,
        config: &ApplicationProjectionConfig,
    ) -> ProjectedRequest {
        let registered_tools = self.host.registry.definitions();
        let projected = service.project(ProjectionInput {
            mode: config.mode.unwrap_or(ProjectionMode::Generic),
            messages: &self.history,
            registered_tools: &registered_tools,
            provider_tool_calling: config
                .provider_tool_calling
                .unwrap_or(true),
            capacity: config.capacity.clone().unwrap_or_default(),
            pressure_limits:
                crate::projection::pressure::PressureLimits::default(),
            segments: config.segments.clone(),
            evidence_options: config
                .evidence_options
                .clone()
                .unwrap_or_default(),
            allowed_tool_names: config.allowed_tool_names.clone(),
        });
        self.host.surface = Some(ApprovedToolSurface::new(
            projected.tool_projection.approved_names.clone(),
        ));
        projected
    }

    /// The turn outcome with its text deltas REMOVED: the streaming phase
    /// already emitted them as they arrived (S2 chunk 2), so replaying them
    /// through `EmitText` would double the answer. The assistant text and the
    /// tool calls -- everything the later phases act on -- are kept.
    fn without_text_deltas(outcome: TurnOutcome) -> TurnOutcome {
        match outcome {
            TurnOutcome::Turn { assistant_text, tool_calls, .. } => {
                TurnOutcome::Turn {
                    assistant_text,
                    text_deltas: Vec::new(),
                    tool_calls,
                }
            }
            other => other,
        }
    }

    fn handle_provider_outcome(&mut self, outcome: TurnOutcome) -> Phase<'a> {
        match outcome {
            TurnOutcome::Cancelled => {
                Phase::Terminal { event: ToolLoopEvent::ResponseCancelled }
            }
            TurnOutcome::Failed { failure } => Phase::Terminal {
                event: ToolLoopEvent::ResponseFailed {
                    message: failure.application_message(),
                },
            },
            TurnOutcome::Turn { assistant_text, text_deltas, tool_calls } => {
                let turn = CollectedTurn {
                    assistant_text,
                    text_deltas: text_deltas.into(),
                    tool_calls,
                };
                if turn.text_deltas.is_empty() {
                    self.handle_collected_turn(turn)
                } else {
                    Phase::EmitText { turn }
                }
            }
        }
    }

    fn handle_collected_turn(&mut self, turn: CollectedTurn) -> Phase<'a> {
        if turn.tool_calls.is_empty() {
            if !turn.assistant_text.is_empty() {
                self.history.push(ConversationItem::AssistantMessage {
                    content: turn.assistant_text,
                });
            }
            return Phase::Terminal {
                event: ToolLoopEvent::ResponseCompleted,
            };
        }
        if self.attempted_tool_rounds >= self.max_tool_rounds.get() {
            return Phase::Terminal {
                event: ToolLoopEvent::ResponseFailed {
                    message: self.max_tool_rounds.cap_message(),
                },
            };
        }
        self.attempted_tool_rounds += 1;
        self.round_transcript = seed_round_transcript(&turn.tool_calls);
        self.round_calls = turn.tool_calls.into_iter().collect();
        self.round_pending_events.clear();
        self.round_pending_failures.clear();
        self.round_finish_cancelled_after_events = false;
        Phase::RunningRound { assistant_text: turn.assistant_text }
    }

    fn finish_completed_round(&mut self, assistant_text: String) -> Phase<'a> {
        self.completed_tool_rounds += 1;
        if !assistant_text.is_empty() {
            self.history.push(ConversationItem::AssistantMessage {
                content: assistant_text,
            });
        }
        let transcript = std::mem::take(&mut self.round_transcript);
        self.history.extend(transcript);
        Phase::CollectTurn
    }

    fn finish_cancelled_round(&mut self) -> Phase<'a> {
        self.round_finish_cancelled_after_events = false;
        for call in std::mem::take(&mut self.round_calls) {
            let (call_id, tool_name) = match call {
                TurnToolCall::Execute { call_id, tool_name, .. }
                | TurnToolCall::Invalid { call_id, tool_name, .. } => {
                    (call_id, tool_name)
                }
            };
            self.round_transcript.push(ConversationItem::ToolResult {
                call_id,
                tool_name,
                result: ToolExecutionResult::Cancelled {
                    message: CANCELLED_BEFORE_EXECUTION_MESSAGE.to_owned(),
                },
            });
        }
        // A cancelled mixed turn commits the full paired round transcript
        // but never the assistant text.
        let transcript = std::mem::take(&mut self.round_transcript);
        self.history.extend(transcript);
        Phase::Terminal { event: ToolLoopEvent::ResponseCancelled }
    }

    fn provider_turn_count(&self) -> u32 {
        self.provider_turns
    }
}

/// Seed one assistant tool-call item per retained call in provider order.
fn seed_round_transcript(calls: &[TurnToolCall]) -> Vec<ConversationItem> {
    calls
        .iter()
        .map(|call| match call {
            TurnToolCall::Execute { call_id, tool_name, input } => {
                ConversationItem::AssistantToolCall {
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    input: AssistantToolCallInput::Present(
                        input.value().clone(),
                    ),
                }
            }
            TurnToolCall::Invalid { call_id, tool_name, .. } => {
                ConversationItem::AssistantToolCall {
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    input: AssistantToolCallInput::Omitted,
                }
            }
        })
        .collect()
}

enum AppState<'a, P: ModelProvider> {
    Idle,
    Responding(Box<ResponseMachine<'a, P>>),
}

/// Per-application projection configuration (R7.3).
///
/// When present, the application projects every provider request through
/// [`ProjectionService`] before invoking the provider. The same projection
/// supplies both provider-visible `ToolDefinition`s and the
/// `ApprovedToolSurface`; the R7.2 lower-level loop remains available when
/// no projection is configured.
#[derive(Debug, Clone, Default)]
pub struct ApplicationProjectionConfig {
    /// Projection mode (validated, domain-neutral).
    pub mode: Option<ProjectionMode>,
    /// Whether the selected provider supports tool calling (default true).
    pub provider_tool_calling: Option<bool>,
    /// Working context capacity (default 32_768).
    pub capacity: Option<ContextCapacity>,
    /// Explicit segments for this application (empty = default stable instructions).
    pub segments: Vec<SegmentInput>,
    /// Evidence projector options (secrets/bytes).
    pub evidence_options: Option<EvidenceProjectorOptions>,
    /// Optional allow-list of exact Tool names for the mode.
    pub allowed_tool_names: Option<Vec<String>>,
    /// Optional task revision for cache invalidation.
    pub task_revision: Option<u64>,
}

/// Generic single-flight Application Tool Loop.
///
/// The application owns authoritative history. One prompt response is
/// active at a time; starting another while responding fails with the
/// exact `AlreadyResponding` message.
pub struct SiralosApplication<'a, P: ModelProvider> {
    provider: &'a P,
    registry: &'a ToolRegistry,
    approval_mode: ApprovalMode,
    pre_tool_use: Option<SharedPreToolUseHooks>,
    surface: Option<ApprovedToolSurface>,
    max_tool_rounds: RoundBudget,
    history: Vec<ConversationItem>,
    completed_tool_rounds: u32,
    provider_turn_count: u32,
    state: AppState<'a, P>,
    /// R7.3 projection service (None = R7.2 direct loop).
    projection_service: Option<ProjectionService>,
    /// R7.3 projection configuration (only when service is Some).
    projection_config: ApplicationProjectionConfig,
    /// Whether a started turn carries the `ProviderPending` keep-alive tick.
    /// Session configuration (set by the CLI for a frontend that can
    /// repaint), so `send_prompt` can hand it to every machine it builds.
    progress_ticks: bool,
    /// Synchronous approval resolver for the interactive frontends.
    /// `None` everywhere else: without it, approval-gated calls are
    /// denied without asking (headless, harness, evaluation).
    approval_resolver: Option<SharedApprovalResolver>,
    /// Shared frontend cancel flag observed by each new response machine.
    /// The worker sets this once at composition; the provider's streaming
    /// read observes it while the response body is blocked.
    external_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Bounded ordered record of every failed Tool call this application
    /// observed, with the typed status the event surface drops.
    failures: FailureLedger,
    /// Host-owned approval audit sink installed by the interactive
    /// frontend. `None` in headless, harness, evaluation, and unit
    /// tests: no sink means no audit record is attempted.
    audit: Option<Rc<dyn ApprovalAudit>>,
    /// Bounded diagnostics shared with every per-prompt executor: an
    /// audit write failure is reported through the failure ledger, never
    /// silently dropped.
    audit_diagnostics: Rc<RefCell<Vec<FailureObservation>>>,
}

impl<'a, P: ModelProvider> SiralosApplication<'a, P> {
    /// Compose the loop from Host-owned dependencies.
    ///
    /// `max_tool_rounds` is normalized with the exact reference rules
    /// (missing/non-finite → 8; floor; clamp to `0..=32`).
    pub fn new(
        provider: &'a P,
        registry: &'a ToolRegistry,
        surface: Option<ApprovedToolSurface>,
        max_tool_rounds: Option<f64>,
    ) -> Self {
        Self {
            provider,
            registry,
            approval_mode: ApprovalMode::Manual,
            pre_tool_use: None,
            surface,
            max_tool_rounds: RoundBudget::normalize(max_tool_rounds),
            history: Vec::new(),
            completed_tool_rounds: 0,
            provider_turn_count: 0,
            state: AppState::Idle,
            projection_service: None,
            projection_config: ApplicationProjectionConfig::default(),
            progress_ticks: false,
            approval_resolver: None,
            external_cancel: None,
            failures: FailureLedger::new(),
            audit: None,
            audit_diagnostics: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// Observe the frontend's shared cancel flag on the next prompt.
    ///
    /// The worker calls this once before its loop starts. An already-active
    /// response machine keeps its token; the next prompt reads the flag.
    pub fn set_external_cancel_flag(
        &mut self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.external_cancel = Some(flag);
    }

    /// Set the session approval behavior (manual by default).
    ///
    /// Runtime changes are accepted only while no turn is active so an
    /// in-flight approval cannot change meaning mid-turn.
    pub fn set_approval_mode(
        &mut self,
        mode: ApprovalMode,
    ) -> Result<(), PromptStartError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(PromptStartError::AlreadyResponding);
        }
        self.approval_mode = mode;
        Ok(())
    }

    /// The current session approval behavior.
    #[must_use]
    pub fn approval_mode(&self) -> ApprovalMode {
        self.approval_mode
    }

    /// Set the startup approval behavior for a fresh application.
    #[must_use]
    pub fn with_approval_mode(mut self, mode: ApprovalMode) -> Self {
        self.approval_mode = mode;
        self
    }

    /// Install the Host-owned PreToolUse hook chain.
    pub fn with_pre_tool_use_hooks(
        mut self,
        hooks: SharedPreToolUseHooks,
    ) -> Self {
        self.pre_tool_use = Some(hooks);
        self
    }

    /// Install the host-owned approval audit sink.
    ///
    /// The interactive frontend installs a file-backed sink under the
    /// trusted user state directory; every prepared approval decision
    /// then appends exactly one bounded record. Without a sink, no audit
    /// record is attempted (headless, harness, evaluation, unit tests).
    pub fn with_approval_audit(
        mut self,
        audit: Rc<dyn ApprovalAudit>,
    ) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Install the synchronous approval resolver (interactive
    /// frontends only).
    ///
    /// Without a resolver the application denies approval-gated
    /// calls without asking; that is the headless, harness, and
    /// evaluation behavior and it never changes implicitly.
    pub fn set_approval_resolver(
        &mut self,
        resolver: SharedApprovalResolver,
    ) -> Result<(), PromptStartError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(PromptStartError::AlreadyResponding);
        }
        self.approval_resolver = Some(resolver);
        Ok(())
    }

    /// Configure R7.3 projection for this application.
    ///
    /// When configured, every provider request is projected through
    /// `ProjectionService` before the provider is invoked. The same
    /// projection supplies both provider-visible tool definitions and
    /// `ApprovedToolSurface`; the R7.2 lower-level per-call permission
    /// check remains mandatory.
    pub fn with_projection(
        mut self,
        service: ProjectionService,
        config: ApplicationProjectionConfig,
    ) -> Self {
        self.projection_service = Some(service);
        self.projection_config = config;
        self
    }

    /// Replace only the projection segments for the next turn (only when
    /// not currently responding).
    ///
    /// The CLI uses this for one-turn selected-skill guidance: the
    /// projection service, mode, tool surface, and cache stay in place
    /// while the next turn carries one additional untrusted segment.
    pub fn set_projection_segments(
        &mut self,
        segments: Vec<SegmentInput>,
    ) -> Result<(), PromptStartError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(PromptStartError::AlreadyResponding);
        }
        self.projection_config.segments = segments;
        Ok(())
    }

    /// Detached last projection snapshot (disposable, for CLI observability).
    pub fn last_projection(&self) -> Option<&LastProjection> {
        self.projection_service.as_ref().and_then(|svc| svc.last_projection())
    }

    /// Start one prompt response.
    ///
    /// Appends the user message exactly once and emits
    /// `response_started` as the first pull event. Returns a typed
    /// [`PromptStartError`] when the turn is active or the Host budget is
    /// exceeded.
    pub fn send_prompt(
        &mut self,
        text: String,
    ) -> Result<(), PromptStartError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(PromptStartError::AlreadyResponding);
        }
        if text.len() > MAX_PROMPT_BYTES {
            return Err(PromptStartError::TooLong);
        }
        let mut history = self.history.clone();
        let prompt_item = ConversationItem::UserMessage { content: text };
        let prompt_bytes = history_item_bytes(&prompt_item);
        if !prune_history_for_prompt(&mut history, prompt_bytes) {
            return Err(PromptStartError::TooLong);
        }
        history.push(prompt_item);
        let host = HostToolExecutor {
            registry: self.registry,
            approval_mode: self.approval_mode,
            pre_tool_use: self.pre_tool_use.clone(),
            // R7.3 refreshes the surface from the current projection before
            // each provider request. The direct R7.2 path keeps its caller-
            // supplied surface unchanged.
            surface: if self.projection_service.is_some() {
                None
            } else {
                self.surface.clone()
            },
            task_revision: self.projection_config.task_revision,
            resolver: self.approval_resolver.clone(),
            audit: self.audit.clone(),
            audit_diagnostics: Rc::clone(&self.audit_diagnostics),
        };
        let mut machine = ResponseMachine::new(
            self.provider,
            host,
            self.max_tool_rounds,
            self.external_cancel.clone(),
        );
        machine.history = history;
        // Session configuration, not per-machine: a frontend that asked for
        // the keep-alive tick gets it on EVERY turn it starts.
        machine.progress_ticks = self.progress_ticks;
        self.state = AppState::Responding(Box::new(machine));
        Ok(())
    }

    /// The bounded failure ledger, oldest record first.
    ///
    /// Every failed Tool call the application observed is recorded here
    /// with its typed status and Host sequence number, including calls a
    /// Host gate denied before execution. Read-only: the ledger is
    /// evidence and grants no authority.
    pub fn failures(&self) -> &[FailureRecord] {
        self.failures.records()
    }

    /// Pull the next Tool-loop event, advancing at most one observable
    /// step.
    ///
    /// Returns `None` after the terminal event has been consumed; the
    /// authoritative history and counters are restored to the
    /// application at that point.
    pub fn poll_event(&mut self) -> Option<ToolLoopEvent> {
        let (event, failures) = {
            let projection_service = self.projection_service.as_mut();
            match &mut self.state {
                AppState::Idle => return None,
                AppState::Responding(machine) => {
                    let event = machine.next_event(
                        projection_service,
                        &self.projection_config,
                    );
                    let failures = machine.take_failures();
                    (event, failures)
                }
            }
        };
        let audit_diagnostics = {
            let mut queue = self.audit_diagnostics.borrow_mut();
            std::mem::take(&mut *queue)
        };
        for failure in failures.into_iter().chain(audit_diagnostics) {
            self.failures.record(
                failure.status(),
                failure.call_id(),
                failure.tool_name(),
                failure.detail(),
            );
        }
        if event.is_none() {
            self.restore_machine();
        }
        event
    }

    /// Host cancellation authority. Tools and providers only ever
    /// observe the read-only signal.
    pub fn cancel(&mut self) {
        if let AppState::Responding(machine) = &self.state {
            machine.cancel();
        }
    }

    /// Ask for the `ProviderPending` keep-alive tick while a response is
    /// being collected (S2 chunk 4b).
    ///
    /// A frontend that can repaint (and read an interrupt key) turns this
    /// on; it is OFF by default so the pinned event sequences stay
    /// byte-identical. It is SESSION configuration: the frontend calls it
    /// once, and every turn it starts afterwards carries the tick. (Setting
    /// it only on an already-running machine made the tick unreachable, since
    /// `send_prompt` builds a fresh machine.)
    pub fn enable_provider_progress_ticks(&mut self) {
        self.progress_ticks = true;
        if let AppState::Responding(machine) = &mut self.state {
            machine.progress_ticks = true;
        }
    }

    /// Whether a response is currently active.
    pub fn is_responding(&self) -> bool {
        matches!(&self.state, AppState::Responding(_))
    }

    /// The authoritative Host-owned conversation history.
    pub fn history(&self) -> &[ConversationItem] {
        match &self.state {
            AppState::Idle => &self.history,
            AppState::Responding(machine) => &machine.history,
        }
    }

    /// Seed the Host-owned conversation history from validated data.
    ///
    /// This is the only way an already-composed application accepts
    /// conversation items from outside a prompt. The seed is validated with
    /// the same item count, byte budget, and transcript-pairing rules the
    /// application uses for live history; an invalid or oversized seed is
    /// refused whole and the existing history is left untouched. Seeding is
    /// only allowed while idle. Seeded items are untrusted provider-visible
    /// data: they grant no approval, capability, or authority.
    ///
    /// # Errors
    ///
    /// Returns [`HistorySeedError::AlreadyResponding`] while a response is
    /// active, [`HistorySeedError::TooLong`] over the Host history budget,
    /// or [`HistorySeedError::InvalidTranscript`] when transcript pairing
    /// fails.
    pub fn seed_history(
        &mut self,
        items: Vec<ConversationItem>,
    ) -> Result<(), HistorySeedError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(HistorySeedError::AlreadyResponding);
        }
        validate_history_seed(&items)?;
        self.history = items;
        Ok(())
    }

    /// Clear the Host-owned conversation state while idle.
    ///
    /// The authoritative history and bounded failure ledger are cleared.
    /// Tool registrations, the approval resolver, and provider configuration
    /// belong to the composition and are not changed.
    ///
    /// # Errors
    ///
    /// Returns [`PromptStartError::AlreadyResponding`] while a response is
    /// active; nothing is cleared in that case.
    pub fn clear_conversation(&mut self) -> Result<(), PromptStartError> {
        if matches!(&self.state, AppState::Responding(_)) {
            return Err(PromptStartError::AlreadyResponding);
        }
        self.history.clear();
        self.failures.clear();
        self.completed_tool_rounds = 0;
        self.provider_turn_count = 0;
        Ok(())
    }

    /// The number of completed Tool Rounds in the current (or most
    /// recent) response.
    pub fn completed_tool_rounds(&self) -> u32 {
        match &self.state {
            AppState::Idle => self.completed_tool_rounds,
            AppState::Responding(machine) => machine.completed_tool_rounds,
        }
    }

    fn restore_machine(&mut self) {
        let state = std::mem::replace(&mut self.state, AppState::Idle);
        if let AppState::Responding(machine) = state {
            let provider_turn_count = machine.provider_turn_count();
            self.history = machine.history;
            self.completed_tool_rounds = machine.completed_tool_rounds;
            self.provider_turn_count = provider_turn_count;
            prune_history(&mut self.history);
        }
    }
}

fn history_bytes(history: &[ConversationItem]) -> usize {
    history.iter().fold(0usize, |total, item| {
        total.saturating_add(history_item_bytes(item))
    })
}

fn history_item_bytes(item: &ConversationItem) -> usize {
    match item {
        ConversationItem::UserMessage { content }
        | ConversationItem::AssistantMessage { content } => content.len() + 32,
        ConversationItem::AssistantToolCall { call_id, tool_name, input } => {
            let input_bytes = input.serialized_json().len();
            call_id.len() + tool_name.len() + input_bytes + 48
        }
        ConversationItem::ToolResult { call_id, tool_name, result } => {
            let output_bytes = match result {
                crate::provider::ToolExecutionResult::Success {
                    output,
                    summary,
                } => serde_json::to_string(output)
                    .map_or(0, |value| value.len())
                    .saturating_add(summary.len()),
                other => other.message().len(),
            };
            call_id.len() + tool_name.len() + output_bytes + 48
        }
    }
}

fn is_user_item(item: &ConversationItem) -> bool {
    matches!(item, ConversationItem::UserMessage { .. })
}

fn prune_history(history: &mut Vec<ConversationItem>) {
    while history.len() > MAX_HISTORY_ITEMS
        || history_bytes(history) > MAX_HISTORY_BYTES
    {
        let Some(next_user) = history.iter().skip(1).position(is_user_item)
        else {
            // There is no complete earlier turn to remove. An oversized
            // terminal assistant/tool group cannot be admitted again; drop
            // the orphaned tail so the next prompt can start cleanly.
            history.clear();
            break;
        };
        // `next_user` is relative to `skip(1)`, so the selected user is at
        // absolute index `next_user + 1`. Remove everything before that item
        // and retain the user/assistant turn as the new context boundary.
        history.drain(..next_user + 1);
    }
}

/// Drop the oldest complete turns until the next prompt fits the Host budget.
///
/// Returns `false` when no earlier complete turn can be dropped. This is the
/// exact-boundary path: a validated seed may sit at exactly the item or byte
/// limit, so pruning only after adding a prompt (or only when already over)
/// would make a legal saved thread reject every subsequent prompt.
fn prune_history_for_prompt(
    history: &mut Vec<ConversationItem>,
    prompt_bytes: usize,
) -> bool {
    while history.len().saturating_add(1) > MAX_HISTORY_ITEMS
        || history_bytes(history).saturating_add(prompt_bytes)
            > MAX_HISTORY_BYTES
    {
        let Some(next_user) = history.iter().skip(1).position(is_user_item)
        else {
            // One complete turn has no earlier user boundary to cut at. Keep
            // the prompt admissible by dropping that terminal turn, matching
            // the oversized-tail fallback of the restore-time prune.
            history.clear();
            break;
        };
        history.drain(..next_user + 1);
    }
    history.len().saturating_add(1) <= MAX_HISTORY_ITEMS
        && history_bytes(history).saturating_add(prompt_bytes)
            <= MAX_HISTORY_BYTES
}
