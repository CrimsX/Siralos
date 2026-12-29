//! Exact-action digests and synchronous approval resolution (ADR 0038 D4).
//!
//! A Tool opts into approval with `requires_approval`; this module is the
//! reviewable preparation protocol the conversation gate consumes. A Tool
//! either returns a read-only preview or prepares an immutable
//! [`PreparedAction`], whose exact binding is hashed into
//! [`prepared_action_digest`] for review and audit identity.
//!
//! In manual review, the Host resolves each approval-gated dispatch
//! through a [`SharedApprovalResolver`], which sees the preview and returns
//! one verdict for that dispatch. No approval record is retained between
//! calls: a replay, a mutated input, or a later task revision is resolved
//! again. Without a resolver, approval-gated calls are denied.
//!
//! The shared resolver handle lets the conversation's host executor ask
//! the frontend mid-round without borrowing across pull steps. No thread,
//! lock, or cross-thread synchronization is introduced.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use crate::identity::sha256_hex;
use crate::provider::{CancellationSignal, ToolExecutionResult};

/// Maximum UTF-8 bytes of optional operator feedback carried by one
/// approval denial. The model-facing denial is bounded again at dispatch.
pub const MAX_APPROVAL_FEEDBACK_BYTES: usize = 2048;

/// One validated 64-character hexadecimal SHA-256 action digest.
///
/// Validity is established once, in [`ActionDigest::parse`]: holders
/// of this type never re-check length or hex shape at call sites.
/// The digest binds one exact tool call (tool name, canonical input,
/// task revision); see [`action_digest`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActionDigest(String);

impl ActionDigest {
    /// Validate one digest at the host boundary.
    ///
    /// Anything that is not 64 hexadecimal characters is a host
    /// programming defect and fails here, never at execution time.
    pub fn parse(value: &str) -> Result<Self, ApprovalError> {
        if value.len() != 64
            || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ApprovalError::InvalidDigest);
        }
        Ok(Self(value.to_owned()))
    }

    /// The canonical digest text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why an action digest was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalError {
    /// The approval digest is not 64 hexadecimal characters.
    InvalidDigest,
}

impl ApprovalError {
    /// The exact externally observable rejection message.
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidDigest => {
                "approval digest is not a 64-character hexadecimal \
                 SHA-256"
            }
        }
    }
}

impl std::fmt::Display for ApprovalError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ApprovalError {}

/// Compute the stable digest for one plain tool action.
///
/// The preimage is the exact tool name, the task revision
/// (`none` when the machine carries none), and the canonical
/// input JSON ([`canonical_input_json`]), newline-joined. Any
/// byte difference in the model input or any revision change
/// produces a different digest. Prepared actions use the
/// domain-separated [`prepared_action_digest`] instead.
pub fn action_digest(
    tool_name: &str,
    canonical_input: &str,
    task_revision: Option<u64>,
) -> ActionDigest {
    let revision = match task_revision {
        Some(revision) => revision.to_string(),
        None => "none".to_owned(),
    };
    let hex = sha256_hex(
        format!("{tool_name}\n{revision}\n{canonical_input}").as_bytes(),
    );
    ActionDigest::parse(&hex)
        .expect("sha256_hex always yields 64 lowercase hex characters")
}

/// Compute the digest a prepared action approval binds.
///
/// The preimage is domain-separated from [`action_digest`] and adds
/// the exact [`PreparedAction::binding`] text. A plain
/// [`action_digest`] for the same tool name, input, and revision
/// therefore never equals a prepared action digest, and two different
/// preparations of the same input produce different digests.
pub fn prepared_action_digest(
    tool_name: &str,
    canonical_input: &str,
    task_revision: Option<u64>,
    prepared_binding: &str,
) -> ActionDigest {
    let revision = match task_revision {
        Some(revision) => revision.to_string(),
        None => "none".to_owned(),
    };
    let hex = sha256_hex(
        format!(
            "siralos.tool.prepared-approval.v1\n{tool_name}\n{revision}\n{canonical_input}\n{prepared_binding}"
        )
        .as_bytes(),
    );
    ActionDigest::parse(&hex)
        .expect("sha256_hex always yields 64 lowercase hex characters")
}

/// Canonical JSON text for approval binding.
///
/// `serde_json` maps order keys deterministically (no
/// `preserve_order` in this workspace), so serializing the
/// detached input value yields byte-stable text for equal
/// inputs regardless of provider key order.
pub fn canonical_input_json(input: &Value) -> String {
    serde_json::to_string(input)
        .expect("serde_json::Value is always serializable")
}

/// Reviewable preview of one proposed action, built read-only by
/// the Tool itself.
///
/// The preview is advisory, never a promise: the tool re-verifies
/// everything at execution, so content that shifts between preview
/// and execution refuses there. Preview lines may carry
/// model-proposed text, so frontends sanitize them at the single
/// output boundary before display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPreview {
    /// One-line framing (tool name and target path).
    pub title: String,
    /// Detail lines (digests, sizes, diffs, match counts), bounded
    /// by [`MAX_APPROVAL_PREVIEW_LINES`] at every frontend render.
    pub lines: Vec<String>,
}

/// Maximum detail lines one approval render shows, before the
/// truncation marker. Bounds the terminal output of a mistaken or
/// hostile preview; fits the TUI modal line cap with room for its
/// framing.
pub const MAX_APPROVAL_PREVIEW_LINES: usize = 24;

/// Maximum characters in one approval preview line, before the
/// tool's truncation marker. One shared bound so the mutation and
/// execution previews cannot drift apart; each tool keeps its own
/// unit-accurate marker wording (lines vs characters).
pub const MAX_APPROVAL_PREVIEW_LINE_CHARS: usize = 160;

/// One synchronous approval request for a proposed action.
///
/// The executor computes the exact-action identity itself and never
/// hands it out: the frontend sees the human-readable preview and
/// returns a verdict for this dispatch. It receives no reusable token,
/// so it can neither forge nor broaden an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// Exact tool name of the proposed call.
    pub tool_name: String,
    /// Task revision the machine carries.
    pub task_revision: Option<u64>,
    /// Read-only preview built by the Tool.
    pub preview: ApprovalPreview,
}

/// Verdict on one approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalVerdict {
    /// Approve the exact requested action for this dispatch.
    Approve,
    /// Deny without execution.
    Deny,
    /// Deny without execution and return bounded operator guidance to
    /// the model. This is still a denial: it grants no authority and is
    /// never retained as an approval.
    DenyWithFeedback(String),
}

/// One immutable action prepared by a Tool for exact approval.
///
/// A Tool opts into prepared approval by returning this value from
/// [`Tool::prepare_approval`]. The Host owns the value from
/// preparation until execution. If the call is denied, cancelled,
/// fails a review recheck, or panics, dropping the value releases
/// whatever it holds; implementations that retain handles or staging
/// state must release it in `Drop`.
///
/// [`Tool::prepare_approval`]:
///     crate::tool::registry::Tool::prepare_approval
pub trait PreparedAction {
    /// The exact reviewable preview for this prepared state.
    fn preview(&self) -> ApprovalPreview;

    /// Canonical immutable binding material for the action digest.
    ///
    /// The value must describe the exact prepared state, including
    /// the resource identity and its before/after content digests
    /// where applicable. It must stay stable for the value's lifetime.
    fn binding(&self) -> String;

    /// The execution-plan digest this preparation binds, when the
    /// tool binds one.
    ///
    /// A command tool returns the digest of its prepared command plan,
    /// so the Host can record the plan identity beside the approval
    /// digest in the approval audit. Tools without an execution plan
    /// keep the default `None`.
    fn plan_digest(&self) -> Option<&str> {
        None
    }

    /// Re-verify the host resolution this preparation depended on.
    ///
    /// The Host calls this exactly once, after approval and before
    /// execution. A preparation that binds an external resolution
    /// (for example a resolved executable path) re-runs that same
    /// resolution here and refuses when it now names something else,
    /// so an environment swap between approval and launch denies
    /// instead of running a different program. Returning
    /// `Err(reason)` denies the call without executing it; a panic
    /// is contained by the same guard as the other review reads.
    ///
    /// The default accepts: a preparation that binds only content
    /// needs no re-resolution.
    ///
    /// # Errors
    ///
    /// The bounded reason the recheck refused, for the Host denial.
    fn recheck(&self) -> Result<(), String> {
        Ok(())
    }

    /// Execute exactly once, consuming the preparation.
    fn execute(
        self: Box<Self>,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult;
}

/// What a Tool's opt-in preparation hook returned.
#[derive(Default)]
pub enum ApprovalPreparation {
    /// This call uses the Tool's
    /// [`approval_preview`](crate::tool::registry::Tool::approval_preview)
    /// path.
    #[default]
    Unprepared,
    /// This call prepared an immutable action that must be bound into
    /// its exact action digest before approval.
    Prepared(Box<dyn PreparedAction>),
    /// Preparation was attempted and refused. The Host denies the call
    /// without falling back to the plain preview and without execution.
    Refused(String),
}

/// Shared resolver behavior: prompt synchronously for one request,
/// return its verdict.
type ResolverFn = dyn FnMut(&ApprovalRequest) -> ApprovalVerdict;

/// Host-owned synchronous approval resolver shared with per-round
/// executors.
///
/// The resolver runs inside the dispatch it authorizes, so an approved
/// call proceeds under that verdict with no second prompt. The round
/// runner owns its executor by value across pull steps, so the
/// application shares this handle instead of borrowing it across the
/// round; the handle is single-threaded and never crosses threads.
#[derive(Clone)]
pub struct SharedApprovalResolver(Rc<RefCell<ResolverFn>>);

impl SharedApprovalResolver {
    /// Build one resolver from the frontend's prompt behavior.
    pub fn new(
        resolve: impl FnMut(&ApprovalRequest) -> ApprovalVerdict + 'static,
    ) -> Self {
        Self(Rc::new(RefCell::new(resolve)))
    }

    /// Resolve one request (panics only on reentrant resolution,
    /// which the single-threaded pull machine never performs: the
    /// resolver never runs while itself is running).
    pub fn resolve(&self, request: &ApprovalRequest) -> ApprovalVerdict {
        (self.0.borrow_mut())(request)
    }
}

impl std::fmt::Debug for SharedApprovalResolver {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("SharedApprovalResolver(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ActionDigest, action_digest, canonical_input_json,
        prepared_action_digest,
    };
    use serde_json::json;

    fn digest_for(tool: &str, input: &serde_json::Value) -> ActionDigest {
        action_digest(tool, &canonical_input_json(input), Some(7))
    }

    fn parsed(value: &str) -> ActionDigest {
        ActionDigest::parse(value).expect("test digest is valid")
    }

    #[test]
    fn digest_parse_accepts_only_64_hex_characters() {
        let valid = "a".repeat(64);
        assert_eq!(parsed(&valid).as_str(), valid.as_str());
        for digest in ["", "abc", &"g".repeat(64), &"a".repeat(63)] {
            assert_eq!(
                ActionDigest::parse(digest).unwrap_err(),
                super::ApprovalError::InvalidDigest,
                "{digest}"
            );
        }
        // Uppercase hex still validates as a digest value.
        ActionDigest::parse(&"A".repeat(64)).expect("uppercase hex valid");
    }

    #[test]
    fn digest_is_stable_and_binds_tool_input_and_revision() {
        let input = json!({"path": "a.txt", "content": "x"});
        let reordered = serde_json::from_str::<serde_json::Value>(
            r#"{"content":"x","path":"a.txt"}"#,
        )
        .unwrap();
        assert_eq!(
            canonical_input_json(&input),
            canonical_input_json(&reordered)
        );
        let digest = digest_for("write", &input);
        assert_eq!(digest, digest_for("write", &reordered));
        assert_ne!(
            digest,
            action_digest("write", &canonical_input_json(&input), Some(8))
        );
        assert_ne!(
            digest,
            action_digest("edit", &canonical_input_json(&input), Some(7))
        );
        assert_ne!(
            digest,
            digest_for("write", &json!({"path": "a.txt", "content": "y"}))
        );
        assert_eq!(
            digest.as_str(),
            "fc28d8c9e1394c8e5f894a14acf1e010dd3f44890094c0f16da0203a91618033",
            "the plain action digest preimage and value stay unchanged"
        );
    }

    #[test]
    fn prepared_digest_binds_the_exact_preparation_and_not_the_plain_input() {
        let input = json!({"path": "a.txt", "content": "x"});
        let canonical = canonical_input_json(&input);
        let plain = action_digest("edit", &canonical, Some(7));
        let first = prepared_action_digest(
            "edit",
            &canonical,
            Some(7),
            "identity=file-1\nbefore=aa\nafter=bb",
        );
        let second = prepared_action_digest(
            "edit",
            &canonical,
            Some(7),
            "identity=file-1\nbefore=aa\nafter=cc",
        );
        assert_ne!(first, plain);
        assert_ne!(first, second);
        assert_eq!(
            first,
            prepared_action_digest(
                "edit",
                &canonical,
                Some(7),
                "identity=file-1\nbefore=aa\nafter=bb",
            )
        );
        assert_ne!(
            first,
            prepared_action_digest("edit", &canonical, Some(8), "")
        );
    }
}
