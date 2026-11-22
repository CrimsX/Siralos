//! The retired context graph family.
//!
//! These modules left the product crates with the live display retirement
//! (Phase 5). They remain here because the differential harness still pins
//! the historical graph, scheduler, session, scan, and benchmark records;
//! the benchmark and pinned subjects exercise exactly these implementations.
//! Nothing in `crates/` depends on them.

#![allow(dead_code, unused_imports)]

pub(crate) mod context_events;
pub(crate) mod context_graph;
pub(crate) mod context_metrics;
pub(crate) mod context_representation;
pub(crate) mod context_scan;
pub(crate) mod context_scheduler;
pub(crate) mod context_session;
pub(crate) mod context_tools;
pub(crate) mod digest;
