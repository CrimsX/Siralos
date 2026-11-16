//! Generic workspace/project foundation adapters (Stage 3R R4).
//!
//! Actual bounded workspace filesystem behavior behind the
//! domain-neutral contracts owned by `siralos-core`: canonical root
//! resolution, containment-safe path resolution, bounded reads,
//! deterministic bounded listing and search, the fail-closed
//! mutation-preparation boundary, checkpoint storage inspection and
//! reconciliation, and the typed unavailable Git disposition. No
//! language or domain interpretation lives here: `project.godot`,
//! `.gd` sources, and every other file remain opaque workspace data.
//! Structural/summary read modes are generic language surfaces; the
//! Rust workspace adapter reports an explicit typed unsupported
//! disposition (the generic representation is verified in
//! `siralos-core::language`; the GDScript scanner implementation is
//! the later Godot milestones' surface).

pub mod checkpoint;
pub mod checkpoint_lifecycle;
pub mod effects;
pub mod fs;
pub mod git;
pub mod list;
pub mod read;
pub mod resolve;
pub mod root;
pub mod search;

pub use checkpoint_lifecycle::{
    CapacityUsage, CheckpointCreation, PruneReport, UndoApplyOutcome,
    apply_undo, checkpoint_capacity, create_checkpoint, prune_checkpoints,
};
pub use effects::{ApplicationOutcome, MutationTool, PreparationOutcome};
pub use git::git_inspection_disposition;
pub use list::{EntryKind, ListEntry, ListOutcome, list_directory};
pub use read::{ReadInput, ReadMode, ReadOutcome, read_file};
pub use resolve::{ResolvedWorkspacePath, resolve_workspace_path};
pub use root::{WorkspaceRootError, resolve_workspace_root};
pub use search::{SearchOutcome, TruncationReason, search};

use siralos_core::tool::permission::{PermissionDecision, ReadPolicy};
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
    let target = WorkspaceRelativePath::parse(relative).map_err(|_| {
        "Path is not a valid workspace-relative path.".to_owned()
    })?;
    match policy.decide(&target, fs::is_case_insensitive_platform()) {
        PermissionDecision::Allow => Ok(()),
        decision => Err(decision.reason().to_owned()),
    }
}
