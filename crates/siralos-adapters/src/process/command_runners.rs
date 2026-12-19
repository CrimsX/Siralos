//! Command runner adapters (Stage 3R R13.1).
//!
//! Mirrors the TypeScript reference command-runner surface: neither
//! runner can bind node-script or npm-script execution to the approved
//! bytes, so both report truthful unavailability and never launch a
//! process. That was a ported-parity decision in the TypeScript era and it
//! survives the Sandbox Runtime's deletion (ADR 0043 slice c): the pinned
//! refusals are unchanged. Status display reads
//! [`node_script_is_available`] and [`npm_script_is_available`];
//! preparation refuses before any effect.

/// The node-script runner definition id.
pub const NODE_SCRIPT_RUNNER_ID: &str = "node-script";
/// The npm-script runner definition id.
pub const NPM_SCRIPT_RUNNER_ID: &str = "npm-script";

/// Report whether the node-script runner can currently resolve its
/// trusted executable. Always false at this stage; never launches.
pub fn node_script_is_available() -> bool {
    false
}

/// Report whether the npm-script runner can currently resolve its
/// trusted executable. Always false at this stage; never launches.
pub fn npm_script_is_available() -> bool {
    false
}
