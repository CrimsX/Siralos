//! Domain-neutral core of the Siralos harness.
//!
//! `siralos-core` owns host semantics and types that are independent of
//! infrastructure implementations and of any optional domain. It never depends
//! on adapter infrastructure or on a domain implementation, and the crate
//! compiles with every optional domain absent.
//!
//! Dependencies point one way: the CLI depends on adapters, adapters depend on
//! core, and core stays domain-neutral and infrastructure-free.

pub mod composition;
pub mod context;
pub mod identity;
mod js_string;
pub mod projection;
pub mod provider;
pub mod runtime;
pub mod text;
pub mod tool;
pub mod version;
pub mod workspace;

pub use version::Version;
