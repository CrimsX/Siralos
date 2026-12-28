//! PreToolUse hook seam.
//!
//! Hooks are Host-owned decisions evaluated before an allowed tool call. They
//! can further restrict a call (ask or deny) but can never rewrite its input or
//! grant authority. The Host supplies the concrete hook runner; Core only
//! evaluates the closed decision vocabulary.

use std::rc::Rc;

use serde_json::Value;

use crate::provider::CancellationSignal;

/// Closed decision returned by one PreToolUse hook chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreToolUseDecision {
    /// Keep the session's normal permission and approval behavior.
    Allow,
    /// Force manual review even when the session approval mode is Auto.
    Ask,
    /// Deny the call before execution.
    Deny,
}

/// Host-owned PreToolUse hook chain.
///
/// The implementation receives the exact proposed tool name and input and the
/// call's cancellation signal. It must not mutate or rewrite the input; it
/// returns a closed decision only.
pub trait PreToolUseHooks {
    /// Evaluate the configured hook chain for one proposed tool call.
    fn decide(
        &self,
        tool_name: &str,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> PreToolUseDecision;
}

/// Shared handle installed on one application.
pub type SharedPreToolUseHooks = Rc<dyn PreToolUseHooks>;
