//! Interpretable Context Architecture controls (Stage 3 — ICM, ADR 0030;
//! Stage 3R R10b).
//!
//! The product core retains context-control policy and the shared
//! [`ContextError`] boundary. The replay-only ICM artifact, staleness,
//! provenance, and phase-contract modules live in the differential harness;
//! they preserve the frozen oracle vocabulary and are not product API.
//!
//! Submodules:
//! - [`controls`] — context control policy and evidence
//!
//! Scope boundaries (decision 15): the projection extension
//! (`projection.ts`) is covered by the existing `context-projection`
//! subjects; the executor briefing family (`executor/brief-compiler.ts`)
//! waits on S3M8-11 manifests; artifact envelope identity and lineage
//! rendering are not exercised by any wired subject yet.

mod controls;

pub use controls::{
    ContextControlEvidence, ContextControlOutcome, ContextPolicy,
    create_context_control_evidence, evaluate_context_policy,
    render_context_control_evidence,
};

/// Validation failure at an ICM context boundary. Messages mirror the
/// TypeScript oracle exactly so both implementations reject malformed
/// input identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextError {
    /// Bounded truthful message.
    pub message: String,
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ContextError {}

pub(crate) fn context_error(message: impl Into<String>) -> ContextError {
    ContextError { message: message.into() }
}
