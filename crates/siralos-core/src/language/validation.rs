//! Generic validation result model (Stage 3R R5).
//!
//! The status vocabulary is extracted from the reference check-result
//! semantics (ADR 0010). The critical distinction is preserved: SOURCE
//! INVALID is a valid language-intelligence outcome carrying bounded
//! diagnostics, while infrastructure failures (unavailable, unsupported,
//! denied, conflict, cancelled, timed out, failed) are typed statuses
//! with a bounded message. Validation never fabricates diagnostics and
//! never promotes a stale revision: results bind to the exact source
//! revision they validated.

use crate::language::diagnostic::DiagnosticSet;

/// Typed validation status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationStatus {
    /// The source is valid (no diagnostics).
    Valid,
    /// The source is invalid; bounded diagnostics describe the findings.
    Invalid,
    /// Validation is not supported for this input.
    Unsupported,
    /// Validation is unavailable (e.g. no execution surface).
    Unavailable,
    /// Infrastructure failure.
    Failed,
    /// The operation was cancelled.
    Cancelled,
    /// The operation timed out.
    TimedOut,
    /// The operation was denied by policy.
    Denied,
    /// The operation conflicted with current state.
    Conflict,
}

/// One generic validation result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationResult {
    /// Typed status.
    pub status: ValidationStatus,
    /// Bounded, revision-bound diagnostics for invalid sources.
    pub diagnostics: Option<DiagnosticSet>,
    /// Bounded infrastructure message for non-valid/invalid statuses.
    pub message: Option<String>,
}
