//! Recovery files under a candidate stage directory (item 5, slices S1-S3).
//!
//! The core crate owns the vocabularies, the record validation, the refusal
//! codes, and the pure report renderer. This module owns only the file
//! discipline: an append-only JSON Lines ledger, its bounds, the two report
//! files, the exact candidate/known-good staging of slice S2, and the
//! staged-known-good verification of slice S3.

pub mod ledger;
pub mod stage;
pub mod verify;
