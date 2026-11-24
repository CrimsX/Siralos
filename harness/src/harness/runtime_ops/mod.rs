//! The retired visual, interaction, QA, and profiling evidence modules.
//!
//! These modules left the product crates in the Phase 8 extraction. The
//! differential harness still pins their typed `unavailable` outcomes and
//! evidence records, and nothing in `crates/` depends on them. The generic
//! runtime types they reuse (budget, execution, identity, readiness, and the
//! shared error) stay in `siralos_core::runtime`.

#![allow(dead_code, unused_imports)]

pub(crate) mod interaction;
pub(crate) mod profiling;
pub(crate) mod qa;
pub(crate) mod visual;

pub(crate) use siralos_core::runtime::RuntimeError;

/// Construct one bounded runtime validation error.
pub(crate) fn runtime_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError { message: message.into() }
}

/// A runtime budget with only `artifact_bytes` set (module tests).
#[cfg(test)]
#[must_use]
pub(crate) fn budget_with(
    artifact_bytes: u64,
) -> siralos_core::runtime::RuntimeBudget {
    siralos_core::runtime::create_runtime_budget(
        &siralos_core::runtime::RuntimeBudgetInput {
            artifact_bytes: Some(artifact_bytes),
            ..siralos_core::runtime::RuntimeBudgetInput::default()
        },
    )
}
