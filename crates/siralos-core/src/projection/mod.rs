//! R7.3 Projection parity — generic Host projection.
//!
//! The frozen §14 contract: capacity, estimator, pressure, reduction,
//! context segments, deterministic ordering/serialization, stable and Tool
//! fingerprints, evidence model-view pipeline, watermark/revision cache,
//! generic Tool visibility with `ApprovedToolSurface` coupling,
//! `ProjectionMode`, and the one Host transformation into a
//! provider-neutral `ProjectedRequest`. R7.5 consumes the detached
//! observability snapshot at the CLI boundary; no R8/R9 or R10 semantics
//! are implemented here.

pub mod cache;
pub mod capacity;
pub mod estimator;
pub mod evidence;
pub mod pressure;
pub mod segments;
pub mod trim;
pub mod visibility;

#[cfg(test)]
mod adversarial;

use crate::identity::{CanonicalValue, canonicalize, sha256_hex};
use crate::provider::{ConversationItem, ToolDefinition, ToolExecutionResult};
use crate::tool::permission::PermissionPolicy;
use crate::tool::registry::RegisteredToolInfo;
use cache::RevisionBoundCache;
use capacity::ContextCapacity;
use estimator::{estimate_conversation_tokens, estimate_tokens};
use evidence::{
    EvidenceProjectorOptions, ModelEvidenceView, project_for_model,
};
use pressure::{
    ContextPressure, PressureLimits, PressureState, classify_pressure,
};
use segments::{
    ContextProjection, SegmentInput, project_segments, serialize_prefix,
};
use std::collections::BTreeMap;
use trim::trim_conversation_preserving_pairs;
use visibility::{
    ProjectionMode, ToolProjection, ToolProjectionInput, project_tools,
};

/// Typed blocked reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedReason {
    /// Working budget exceeded after reduction.
    Hard(String),
    /// Provider does not support tool calling for a requiring mode.
    Unsupported(String),
}

impl BlockedReason {
    /// Wire type string.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Hard(_) => "hard",
            Self::Unsupported(_) => "unsupported",
        }
    }
    /// Message.
    pub fn message(&self) -> &str {
        match self {
            Self::Hard(m) | Self::Unsupported(m) => m,
        }
    }
}

/// The one Host transformation into a provider-neutral request.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedRequest {
    /// Projection mode.
    pub mode: ProjectionMode,
    /// Detached provider-visible messages (tool results projected).
    pub messages: Vec<ConversationItem>,
    /// Provider-visible tool definitions (available+gated, registry order).
    pub tools: Vec<ToolDefinition>,
    /// Provider system prefix (stable+contextual), or None when unsupported-block empty.
    pub system: Option<String>,
    /// Final pressure.
    pub pressure: ContextPressure,
    /// Tool projection (visibility, fingerprint, counts, approved names).
    pub tool_projection: ToolProjection,
    /// Context projection (segments, fingerprints, bytes).
    pub context_projection: ContextProjection,
    /// Final estimated tokens (system+tools+messages after reduction).
    pub estimated_tokens: usize,
    /// Non-null when the request must not be sent to the provider.
    pub blocked: Option<BlockedReason>,
}

/// Typed observability snapshot for the CLI `/context` and `/tools` views.
///
/// Disposable, detached, non-authoritative.
#[derive(Debug, Clone, PartialEq)]
pub struct LastProjection {
    /// Projected request (detached clone).
    pub request: ProjectedRequest,
    /// Cache size at projection time.
    pub evidence_cache_size: usize,
    /// Whether reduction occurred.
    pub reduced: bool,
    /// Dropped item count when reduced.
    pub dropped_items: usize,
}

/// Input to the one-shot projection.
#[derive(Debug, Clone)]
pub struct ProjectionInput<'a> {
    /// Projection mode (validated, domain-neutral).
    pub mode: ProjectionMode,
    /// Authoritative Host messages (detached copy is projected).
    pub messages: &'a [ConversationItem],
    /// Registered tools in registry order.
    pub registered_tools: &'a [RegisteredToolInfo],
    /// Whether the selected provider supports tool calling.
    pub provider_tool_calling: bool,
    /// Context capacity (working maximum is authority).
    pub capacity: ContextCapacity,
    /// Pressure limits (usually default 0.70/0.85/1.00).
    pub pressure_limits: PressureLimits,
    /// Host-supplied stable/contextual/volatile segments (already bounded).
    pub segments: Vec<SegmentInput>,
    /// Evidence projector options (secrets, max bytes).
    pub evidence_options: EvidenceProjectorOptions,
    /// Optional Host-allowed exact Tool names for this mode (None = generic).
    pub allowed_tool_names: Option<Vec<String>>,
    /// Host permission policy (R7.2 owner) for `available/gated/hidden`.
    pub policy: &'a PermissionPolicy,
    /// Task contract revision for cache invalidation (None = no revision).
    pub task_revision: Option<u64>,
}

/// Stateful projection service holding the disposable evidence cache,
/// revision binding, and the detached last projection snapshot.
#[derive(Debug, Clone)]
pub struct ProjectionService {
    cache: RevisionBoundCache<ModelEvidenceView>,
    last_projection: Option<LastProjection>,
}

impl Default for ProjectionService {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectionService {
    /// Create a fresh service with an empty cache.
    pub fn new() -> Self {
        Self { cache: RevisionBoundCache::new(), last_projection: None }
    }

    /// Detached last projection snapshot (disposable, for CLI observability).
    pub fn last_projection(&self) -> Option<&LastProjection> {
        self.last_projection.as_ref()
    }

    /// Project a Host request into a provider-neutral request.
    ///
    /// Never mutates authoritative Host history or raw tool results.
    pub fn project(&mut self, input: ProjectionInput<'_>) -> ProjectedRequest {
        // Ensure cache revision binding before any view is retained.
        self.cache.ensure_revision(input.task_revision);

        // 1. Context projection first (needed for system tokens and pressure).
        let context_projection = project_segments(input.segments);
        let system_text = serialize_prefix(&context_projection);
        let system_tokens = estimate_tokens(&system_text);

        // 2. Tool-calling compatibility check before building the request.
        if !input.provider_tool_calling && input.mode.requires_tool_calling() {
            let empty_projection = empty_tool_projection();
            let pressure = classify_pressure(
                0,
                input.capacity.working_maximum,
                input.pressure_limits,
            );
            let projected = ProjectedRequest {
                mode: input.mode,
                messages: input.messages.to_vec(),
                tools: Vec::new(),
                system: Some(system_text.clone()),
                pressure,
                tool_projection: empty_projection.clone(),
                context_projection: context_projection.clone(),
                estimated_tokens: 0,
                blocked: Some(BlockedReason::Unsupported(
                    "The selected provider route does not support tool calling, which this task requires; the session cannot proceed with hidden or missing tools."
                        .to_owned(),
                )),
            };
            self.last_projection = Some(LastProjection {
                request: projected.clone(),
                evidence_cache_size: self.cache.len(),
                reduced: false,
                dropped_items: 0,
            });
            return projected;
        }

        // 3. Tool visibility → same visible list for request tools and ApprovedToolSurface.
        let tool_projection = project_tools(ToolProjectionInput {
            registered_tools: input.registered_tools,
            policy: input.policy,
            allowed_tool_names: input.allowed_tool_names.as_deref(),
            mode: input.mode,
        });

        // Tool tokens
        let tool_tokens: usize = tool_projection
            .request_tools
            .iter()
            .map(|def| {
                estimate_tokens(&def.name)
                    + estimate_tokens(&def.description)
                    + estimate_tokens(
                        &serde_json::to_string(&def.input_schema)
                            .unwrap_or_default(),
                    )
            })
            .sum();

        let original_estimated = system_tokens
            + tool_tokens
            + estimate_conversation_tokens(input.messages);
        let mut pressure = classify_pressure(
            original_estimated,
            input.capacity.working_maximum,
            input.pressure_limits,
        );
        let mut messages = input.messages.to_vec();
        let mut reduced = false;
        let mut dropped_items = 0usize;

        if matches!(pressure.state, PressureState::Auto | PressureState::Hard)
        {
            let message_budget = (input.capacity.working_maximum
                - system_tokens as i64
                - tool_tokens as i64)
                .max(0) as usize;
            let trimmed =
                trim_conversation_preserving_pairs(&messages, message_budget);
            if trimmed.dropped_items > 0 {
                reduced = true;
                dropped_items = trimmed.dropped_items;
                messages = trimmed.items;
                let new_estimated =
                    system_tokens + tool_tokens + trimmed.estimated_tokens;
                pressure = classify_pressure(
                    new_estimated,
                    input.capacity.working_maximum,
                    input.pressure_limits,
                );
            }
        }

        // Evidence projection for the disposable request copy.
        let mut projected_messages: Vec<ConversationItem> =
            Vec::with_capacity(messages.len());
        for item in messages {
            match item {
                ConversationItem::ToolResult {
                    call_id,
                    tool_name,
                    result,
                } => {
                    let projected = self.project_tool_result(
                        input.task_revision,
                        &tool_name,
                        &result,
                        &input.evidence_options,
                    );
                    projected_messages.push(ConversationItem::ToolResult {
                        call_id,
                        tool_name,
                        result: projected,
                    });
                }
                other => projected_messages.push(other),
            }
        }

        // TS oracle classifies pressure BEFORE evidence sanitization and
        // does not re-derive it from sanitized projected_messages. Sanitization
        // is a disposable view concern; the already-classified pressure and
        // its estimatedTokens remain authoritative for hard-block reasoning.
        let estimated_tokens = pressure.estimated_tokens;
        let final_pressure = pressure;

        let blocked = if final_pressure.state == PressureState::Hard {
            let reason = format!(
                "Projected context is {} tokens against a working maximum of {}; the provider call was blocked.{}",
                estimated_tokens,
                input.capacity.working_maximum,
                if reduced { " (reduction was already applied)" } else { "" }
            );
            Some(BlockedReason::Hard(reason))
        } else {
            None
        };

        let projected = ProjectedRequest {
            mode: input.mode,
            messages: projected_messages,
            tools: tool_projection.request_tools.clone(),
            system: Some(system_text.clone()),
            pressure: final_pressure,
            tool_projection: tool_projection.clone(),
            context_projection: context_projection.clone(),
            estimated_tokens,
            blocked: blocked.clone(),
        };
        self.last_projection = Some(LastProjection {
            request: projected.clone(),
            evidence_cache_size: self.cache.len(),
            reduced,
            dropped_items,
        });
        projected
    }

    /// Project one tool result through the evidence pipeline with caching.
    fn project_tool_result(
        &mut self,
        revision: Option<u64>,
        tool_name: &str,
        result: &ToolExecutionResult,
        options: &EvidenceProjectorOptions,
    ) -> ToolExecutionResult {
        match result {
            ToolExecutionResult::Success { output, summary } => {
                // Cache key: toolName:sha256(output+summary):sha256(
                // canonical projector options plus cache-key schema/version).
                let canonical = format!(
                    "{}:{}",
                    serde_json::to_string(output).unwrap_or_default(),
                    summary
                );
                let options_digest = evidence_projector_cache_digest(options);
                let key = format!(
                    "{}:{}:{}",
                    tool_name,
                    sha256_hex(canonical.as_bytes()),
                    options_digest
                );
                if let Some(cached) = self.cache.get(&key) {
                    return ToolExecutionResult::Success {
                        output: output.clone(),
                        summary: cached.text.clone(),
                    };
                }
                let view = project_for_model(None, None, summary, options);
                self.cache.insert(revision, key, view.clone());
                ToolExecutionResult::Success {
                    output: output.clone(),
                    summary: view.text,
                }
            }
            other => {
                let view =
                    project_for_model(None, None, other.message(), options);
                match other {
                    ToolExecutionResult::InvalidInput { .. } => {
                        ToolExecutionResult::InvalidInput {
                            message: view.text,
                        }
                    }
                    ToolExecutionResult::Denied { .. } => {
                        ToolExecutionResult::Denied { message: view.text }
                    }
                    ToolExecutionResult::Conflict { .. } => {
                        ToolExecutionResult::Conflict { message: view.text }
                    }
                    ToolExecutionResult::Failed { .. } => {
                        ToolExecutionResult::Failed { message: view.text }
                    }
                    ToolExecutionResult::Cancelled { .. } => {
                        ToolExecutionResult::Cancelled { message: view.text }
                    }
                    ToolExecutionResult::TimedOut { .. } => {
                        ToolExecutionResult::TimedOut { message: view.text }
                    }
                    ToolExecutionResult::OutputLimit { .. } => {
                        ToolExecutionResult::OutputLimit { message: view.text }
                    }
                    ToolExecutionResult::SandboxDenied { .. } => {
                        ToolExecutionResult::SandboxDenied {
                            message: view.text,
                        }
                    }
                    ToolExecutionResult::SandboxUnavailable { .. } => {
                        ToolExecutionResult::SandboxUnavailable {
                            message: view.text,
                        }
                    }
                    ToolExecutionResult::WorkspaceViolation { .. } => {
                        ToolExecutionResult::WorkspaceViolation {
                            message: view.text,
                        }
                    }
                    ToolExecutionResult::Unavailable { .. } => {
                        ToolExecutionResult::Unavailable { message: view.text }
                    }
                    ToolExecutionResult::Success { .. } => unreachable!(),
                }
            }
        }
    }
}

fn empty_tool_projection() -> ToolProjection {
    ToolProjection {
        fingerprint: "unsupported".to_owned(),
        tools: Vec::new(),
        counts: visibility::ToolCounts { available: 0, gated: 0, hidden: 0 },
        request_tools: Vec::new(),
        approved_names: Vec::new(),
    }
}

const EVIDENCE_CACHE_KEY_SCHEMA: &str =
    "siralos:evidence-projection-cache-key";
const EVIDENCE_CACHE_KEY_VERSION: u64 = 1;

fn evidence_projector_cache_digest(
    options: &EvidenceProjectorOptions,
) -> String {
    let numeric_budget = |value: usize| {
        CanonicalValue::U64(u64::try_from(value).unwrap_or(u64::MAX))
    };
    let payload = CanonicalValue::Object(BTreeMap::from([
        (
            "schema".to_owned(),
            CanonicalValue::Str(EVIDENCE_CACHE_KEY_SCHEMA.to_owned()),
        ),
        (
            "version".to_owned(),
            CanonicalValue::U64(EVIDENCE_CACHE_KEY_VERSION),
        ),
        (
            "secrets".to_owned(),
            CanonicalValue::Array(
                options
                    .secrets
                    .iter()
                    .cloned()
                    .map(CanonicalValue::Str)
                    .collect(),
            ),
        ),
        ("maxTotalBytes".to_owned(), numeric_budget(options.max_total_bytes)),
        ("maxLineBytes".to_owned(), numeric_budget(options.max_line_bytes)),
    ]));
    sha256_hex(canonicalize(&payload).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{
        ContextCapacity, EvidenceProjectorOptions, PressureLimits,
        ProjectionInput, ProjectionMode, ProjectionService,
    };
    use crate::provider::{ConversationItem, ToolExecutionResult};
    use crate::tool::permission::PermissionPolicy;
    use serde_json::json;

    fn project_summary(
        service: &mut ProjectionService,
        result: &ToolExecutionResult,
        options: EvidenceProjectorOptions,
    ) -> String {
        let messages = [ConversationItem::ToolResult {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.read".to_owned(),
            result: result.clone(),
        }];
        let policy = PermissionPolicy::default();
        let projected = service.project(ProjectionInput {
            mode: ProjectionMode::Generic,
            messages: &messages,
            registered_tools: &[],
            provider_tool_calling: true,
            capacity: ContextCapacity::default(),
            pressure_limits: PressureLimits::default(),
            segments: Vec::new(),
            evidence_options: options,
            allowed_tool_names: None,
            policy: &policy,
            task_revision: Some(7),
        });
        match projected.messages.first().expect("projected message") {
            ConversationItem::ToolResult {
                result: ToolExecutionResult::Success { summary, .. },
                ..
            } => summary.clone(),
            other => {
                panic!("expected projected success result, got {other:?}")
            }
        }
    }

    #[test]
    fn evidence_cache_reprojects_when_secrets_change_in_the_same_revision() {
        let result = ToolExecutionResult::Success {
            output: json!({"value": "same"}),
            summary: "alpha-token beta-token".to_owned(),
        };
        let mut service = ProjectionService::new();
        let first = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions::default(),
        );
        assert_eq!(first, "alpha-token beta-token");

        let second = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: vec!["alpha-token".to_owned()],
                ..EvidenceProjectorOptions::default()
            },
        );
        assert!(!second.contains("alpha-token"));
        assert!(second.contains("[REDACTED]"));
        assert!(second.contains("beta-token"));

        let third = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: vec!["beta-token".to_owned()],
                ..EvidenceProjectorOptions::default()
            },
        );
        assert!(third.contains("alpha-token"));
        assert!(!third.contains("beta-token"));
        assert!(third.contains("[REDACTED]"));
    }

    #[test]
    fn evidence_cache_reprojects_when_total_budget_tightens_in_the_same_revision()
     {
        let summary = "0123456789abcdefghijklmnopqrstuvwxyz".to_owned();
        let result = ToolExecutionResult::Success {
            output: json!({"value": "same"}),
            summary: summary.clone(),
        };
        let mut service = ProjectionService::new();
        let first = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: Vec::new(),
                max_total_bytes: 64,
                max_line_bytes: 128,
            },
        );
        assert_eq!(first, summary);

        let second = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: Vec::new(),
                max_total_bytes: 24,
                max_line_bytes: 128,
            },
        );
        assert_ne!(second, first);
        assert!(second.contains("[truncated]"));
        assert!(second.len() <= 24);
    }

    #[test]
    fn evidence_cache_reprojects_when_line_budget_tightens_in_the_same_revision()
     {
        let summary = "abcdefghijklmnopqrstuvwxyz012345".to_owned();
        let result = ToolExecutionResult::Success {
            output: json!({"value": "same"}),
            summary: summary.clone(),
        };
        let mut service = ProjectionService::new();
        let first = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: Vec::new(),
                max_total_bytes: 256,
                max_line_bytes: 64,
            },
        );
        assert_eq!(first, summary);

        let second = project_summary(
            &mut service,
            &result,
            EvidenceProjectorOptions {
                secrets: Vec::new(),
                max_total_bytes: 256,
                max_line_bytes: 8,
            },
        );
        assert_ne!(second, first);
        assert!(second.contains('\n'));
        assert!(second.lines().all(|line| line.len() <= 8));
    }
}
