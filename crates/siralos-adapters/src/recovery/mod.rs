//! Recovery files under a candidate stage directory (item 5, slice S1).
//!
//! The core crate owns the vocabularies, the record validation, and the pure
//! report renderer. This module owns only the file discipline: an append-only
//! JSON Lines ledger, its bounds, and the two report files.

pub mod ledger;
