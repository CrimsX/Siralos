//! Replay-only ICM context modules (differential harness).
//!
//! The product core retains context controls and the shared
//! [`siralos_core::context::ContextError`] boundary. These artifact,
//! staleness, provenance, and phase-contract modules preserve the frozen
//! `icm.dependency-manifests` and `icm.phase-contract` vocabulary as internal
//! harness support; they are not product API.
//!
//! The full oracle vocabulary is kept for replay and module tests even where
//! the wired callers consume only part of it.
#![allow(dead_code)]

pub(crate) mod artifacts;
pub(crate) mod phase_contract;
pub(crate) mod provenance;
pub(crate) mod staleness;

pub(crate) use siralos_core::context::ContextError;

fn context_error(message: impl Into<String>) -> ContextError {
    ContextError { message: message.into() }
}
