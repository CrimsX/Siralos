//! Domain-neutral core of the Siralos harness.
//!
//! `siralos-core` owns host semantics and types that are independent of
//! infrastructure implementations and of any optional domain. It must
//! never depend on adapter infrastructure or on a domain implementation;
//! the architecture check (`npm run check:rust`) enforces that boundary
//! mechanically, and the crate compiles with every optional domain
//! absent.
//!
//! The TypeScript implementation is the behavioral migration oracle;
//! see `docs/development/RUST_STYLE.md` and ADR 0032 for the engineering
//! rules this crate follows.

pub mod composition;
pub mod context;
pub mod determinism;
pub mod doctor;
pub mod evaluation;
pub mod evolution;
mod identifier;
pub mod identity;
pub mod instructions;
mod js_string;
pub mod knowledge;
pub mod language;
pub mod module;
pub mod projection;
pub mod provider;
pub mod reference;
pub mod research;
pub mod runtime;
pub mod security;
pub mod skills;
pub mod tool;
pub mod ui;
pub mod version;
pub mod workspace;

pub use identifier::is_element_id;
pub use version::Version;
