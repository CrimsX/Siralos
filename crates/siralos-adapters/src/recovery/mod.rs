//! Recovery files under a candidate stage directory (item 5, slices S1-S5).
//!
//! The core crate owns the vocabularies, the record validation, the refusal
//! codes, the attempt plan document, and the pure report renderer. This module
//! owns only the file and process discipline: an append-only JSON Lines ledger,
//! its bounds, the two report files, the exact candidate/known-good staging of
//! slice S2, the staged-known-good verification of slice S3, the declared build
//! recipe and its staged test run of slice S4, the slice-S5 attempt plan,
//! child protocol, and built-candidate launch, and the shared read-only Keep
//! probe and preview of preview slice 1. The pending-attempt marker beside the
//! ledger serializes attempts per stage, and the child protocol enforces its
//! own total wall clock when no parent survives to supervise it.

pub mod child;
pub mod keep;
pub mod launch;
pub mod ledger;
pub mod pending;
pub mod plan;
pub mod preview;
pub mod probe;
pub mod recipe;
pub mod stage;
#[cfg(test)]
pub(crate) mod test_stage;
pub mod verify;
