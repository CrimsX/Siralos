//! Runtime command-plan and execution boundaries that remain live.
//!
//! `command` owns the approval-bound command plan identity and bounds;
//! `sandbox` owns the command-execution port the permission-only backend
//! reports through. No process is launched by these types.

pub mod command;
pub mod sandbox;

pub use command::{
    CommandEnvironment, CommandLimits, CommandPlan, CommandPlanError,
    EnvPolicyId, MAX_COMMAND_ENV_BYTES, MAX_COMMAND_ENV_VARS,
    MAX_COMMAND_PLAN_BYTES, MAX_ENV_NAME_BYTES, MAX_ENV_POLICY_BYTES,
    MAX_ENV_VALUE_BYTES,
};

/// Validation failure at a runtime-readiness boundary. The message
/// mirrors the TypeScript oracle exactly so both implementations reject
/// malformed inputs identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError {
    /// Bounded truthful message.
    pub message: String,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RuntimeError {}
