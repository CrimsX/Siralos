//! Host environment source for command-plan construction (decision 183,
//! slice a2).
//!
//! The bash tool reads one snapshot while it prepares a command plan and
//! binds the allowlist-resolved name/value list into that plan. The same
//! source answers the post-approval recheck, so a change between preparation
//! and launch denies instead of launching an environment the approval did
//! not cover.
//!
//! Production reads the process environment once per call. Tests inject
//! a source and never mutate the real process environment: edition 2024
//! makes environment mutation unsafe, and a test must not race the rest
//! of the suite.

/// One source of ordered parent environment pairs.
pub trait EnvironmentSource {
    /// Take one detached snapshot of the parent environment.
    ///
    /// The returned order is part of the identity: the allowlist builder
    /// preserves it and the plan binding length-prefixes each pair in
    /// that order.
    fn snapshot(&self) -> Vec<(String, String)>;
}

/// The production source: the current process environment.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnvironment;

impl EnvironmentSource for ProcessEnvironment {
    fn snapshot(&self) -> Vec<(String, String)> {
        std::env::vars().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{EnvironmentSource, ProcessEnvironment};

    #[test]
    fn the_process_source_observes_the_real_environment_without_mutating_it() {
        let snapshot = ProcessEnvironment.snapshot();
        // PATH is present in every test process the repository starts.
        assert!(
            snapshot.iter().any(|(name, _)| name.eq_ignore_ascii_case("PATH")),
            "the process source reads the real environment"
        );
    }
}
