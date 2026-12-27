//! Deterministic execution & reproducibility contracts (Stage 3 —
//! Deterministic Execution & Reproducibility, ADR 0029; R10a H2).
//!
//! Mirrors `packages/core/src/determinism/**`. Same authoritative inputs
//! → same host decision. Nondeterministic observations are recorded or
//! typed `unreplayable` — never silently replayed. Adapters own external
//! nondeterminism; core consumes it through explicit ports.
//!
//! Submodules:
//! - [`decisions`] — validation/acceptance/retry/concurrency/lease
//! - [`discovery`] — baseline discovery + ownership index
//! - [`doctor`] — determinism doctor surface
//! - [`environment`] — environment manifest
//! - [`ports`] — clock/random/ordering boundaries
//! - [`reproducibility`] — reproducibility reference set

//! Deterministic execution & reproducibility contracts.
//!
//! `ports` owns the clock/random/ordering boundaries; `provider_replay` and
//! `replay_store` own the recorded provider evidence the live provider path
//! still uses. Same authoritative inputs → same host decision.

pub mod helpers;
pub mod ports;
pub mod provider_replay;
pub mod replay_store;

pub use ports::{
    Clock, FixedClock, IdKeyed, RandomSource, SystemClock, compare_code_units,
    normalize_keyed_results, stable_sort_by_key,
};
pub use provider_replay::{
    CollectingReplayRecorder, MAX_REPLAY_IDENTIFIER_BYTES, NoopReplayRecorder,
    ProviderReplayAvailability, ProviderResponseIdentity,
    REPLAY_SHA256_HEX_LENGTH, ReplayIdentityError, ReplayRecorder,
    ReplayRecording, ReplayRecordingValidationError, RetainingReplayRecorder,
    SessionReplayEvidence, compute_provider_response_identity_digest,
    compute_session_replay_evidence_digest, is_valid_replay_sha256,
};
pub use replay_store::{
    REPLAY_STORE_MAX_RECORDINGS, REPLAY_STORE_MAX_TOTAL_BODY_BYTES,
    ReplayStore, ReplayStoreBoundsError, ReplayStoreValidationError,
    compute_replay_store_digest, try_compute_replay_store_digest,
    validate_replay_store, validate_replay_store_bounds,
};
