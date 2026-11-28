//! Typed unavailable Git inspection (R4, ADR 0006).
//!
//! Git inspection needs Siralos-owned private run directories, and
//! this build does not create them, so inspection reports typed
//! unavailable and Git is never spawned. That refusal is not an
//! isolation claim: since ADR 0043 slice (c) deleted the enforcing
//! backend there is no sandbox boundary to spawn Git inside either,
//! and Git is never spawned outside one. Git is optional integration,
//! never transaction authority, and it never broadens the workspace
//! root.

use siralos_core::workspace::git::{GitErrorCode, GitInspectionDisposition};

/// The typed Git inspection disposition of the Rust candidate at R4.
/// Always `Unavailable`, because the Siralos-owned private run
/// directories this inspection needs are not created by this build;
/// the stable reason class is machine-branchable and the message names
/// the missing primitive, never a claim of availability and never an
/// isolation gate that no longer exists.
pub fn git_inspection_disposition() -> GitInspectionDisposition {
    GitInspectionDisposition::Unavailable {
        code: GitErrorCode::GitUnavailable,
        reason: "Git inspection requires Siralos-owned private run directories, which this build does not create",
    }
}
#[cfg(test)]
mod tests {
    use super::git_inspection_disposition;
    use siralos_core::workspace::git::{
        GitErrorCode, GitInspectionDisposition,
    };

    #[test]
    fn git_inspection_is_unavailable_and_typed() {
        let disposition = git_inspection_disposition();
        assert!(disposition.is_unavailable());
        assert_eq!(
            disposition,
            GitInspectionDisposition::Unavailable {
                code: GitErrorCode::GitUnavailable,
                reason: "Git inspection requires Siralos-owned private run directories, which this build does not create",
            },
        );
    }
}
