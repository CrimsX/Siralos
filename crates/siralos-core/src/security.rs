//! Concrete authority surface: the protected behavioral-configuration
//! classification (Stage 3R R13.1).
//!
//! The built-in sandbox-profile facts, their preset policy tables, and the
//! profile-constrained permission evaluator are deleted (ADR 0045): the
//! execution posture is one table compiled into the CLI composition root, not
//! a selectable preset, so there is no profile vocabulary left to evaluate
//! against. The generic decision layer remains [`crate::tool::permission`];
//! this module owns no second authority system and grants nothing by itself.

use crate::workspace::path::is_protected_behavioral_config_path;

/// Protected behavioral-configuration classification, re-exported through
/// the authority surface so every consumer classifies identically.
pub fn is_protected_behavioral_config(workspace_relative_path: &str) -> bool {
    is_protected_behavioral_config_path(workspace_relative_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behavioral_config_classification_is_case_insensitive_and_depth_free() {
        assert!(is_protected_behavioral_config("AGENTS.md"));
        assert!(is_protected_behavioral_config("agents.md"));
        assert!(is_protected_behavioral_config("deep/nested/dir/AGENTS.md"));
        assert!(is_protected_behavioral_config(".siralos/config.json"));
        assert!(is_protected_behavioral_config("a\\b\\AGENTS.md"));
        assert!(!is_protected_behavioral_config("src/main.ts"));
        assert!(!is_protected_behavioral_config("AGENTS.md.bak"));
        assert!(!is_protected_behavioral_config(""));
    }
}
