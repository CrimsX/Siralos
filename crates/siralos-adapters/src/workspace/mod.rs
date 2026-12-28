//! Generic workspace/project foundation adapters (Stage 3R R4).
//!
//! Actual bounded workspace filesystem behavior behind the domain-neutral
//! contracts owned by `siralos-core`: canonical root resolution,
//! containment-safe path resolution, bounded reads, deterministic bounded
//! listing and search, and checkpoint storage inspection. No language or
//! domain interpretation lives here: every workspace file remains opaque
//! data.

pub mod checkpoint;
pub mod checkpoint_lifecycle;
pub mod fs;
pub mod list;
pub mod read;
pub mod resolve;
pub mod root;
pub mod search;

pub use checkpoint_lifecycle::{
    CapacityUsage, CheckpointCreation, PruneReport, UndoApplyOutcome,
    apply_undo, checkpoint_capacity, create_checkpoint, prune_checkpoints,
};
pub use list::{EntryKind, ListEntry, ListOutcome, list_directory};
pub use read::{ReadInput, ReadOutcome, read_file};
pub use resolve::{ResolvedWorkspacePath, resolve_workspace_path};
pub use root::{WorkspaceRootError, resolve_workspace_root};
pub use search::{SearchOutcome, TruncationReason, search};

use siralos_core::tool::permission::{
    PermissionDecision, PermissionRule, ReadPolicy,
};
use siralos_core::workspace::path::WorkspaceRelativePath;

/// Apply one Host read policy to a resolved workspace-relative path.
///
/// This is the single bridge between the core decision and every workspace
/// read adapter: `read_file`, `list_directory`, and `search` all call it with
/// the path the containment resolver produced, so the rule is evaluated
/// against the same path the existing security checks use. `Err` carries the
/// decision's own reason; the caller reports it as a denial and performs no
/// I/O.
///
/// It narrows only. Containment, excluded directories, and the protected-path
/// classifiers are decided before this call and are unaffected by it.
pub(crate) fn authorize_read(
    relative: &str,
    policy: &ReadPolicy,
) -> Result<(), String> {
    // Identity policy: the CLI default and every route that has no path rules.
    // Returning before the parse keeps names the request parser would refuse
    // listed and searched exactly as they were before the policy existed:
    // a:notes.txt is a valid POSIX filename, but the parser reads the colon as
    // a drive prefix.
    if policy.root_rule() == PermissionRule::Allow && policy.rules().is_empty()
    {
        return Ok(());
    }
    let target = WorkspaceRelativePath::parse(relative).map_err(|_| {
        "Path is not a valid workspace-relative path.".to_owned()
    })?;
    match policy.decide(&target, fs::is_case_insensitive_platform()) {
        PermissionDecision::Allow => Ok(()),
        decision => Err(decision.reason().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::authorize_read;
    use siralos_core::tool::permission::{
        PermissionRule, ReadPolicy, ReadRule, ReadRuleScope,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;

    #[test]
    fn the_identity_policy_skips_the_policy_parse() {
        // `a:notes.txt` is a legal POSIX name that the workspace validator
        // refuses as drive-prefixed. Under the CLI default (allow-all, no
        // rules) a discovered name like this must stay listed and searched
        // exactly as it was before the policy existed.
        assert_eq!(
            authorize_read("a:notes.txt", &ReadPolicy::allow_all()),
            Ok(())
        );
        // A narrowing policy still refuses it: an unparseable path cannot be
        // matched against an explicit rule, so it fails closed.
        let narrowing = ReadPolicy::new(
            PermissionRule::Deny,
            [ReadRule {
                path: WorkspaceRelativePath::parse("notes").expect("path"),
                scope: ReadRuleScope::Folder,
                rule: PermissionRule::Allow,
            }],
        );
        assert_eq!(
            authorize_read("a:notes.txt", &narrowing),
            Err("Path is not a valid workspace-relative path.".to_owned())
        );
    }
}
