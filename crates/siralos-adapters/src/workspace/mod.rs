//! Generic workspace/project foundation adapters (Stage 3R R4).
//!
//! Actual bounded workspace filesystem behavior behind the domain-neutral
//! contracts owned by `siralos-core`: canonical root resolution,
//! containment-safe path resolution, bounded reads, deterministic bounded
//! listing and search, and undo-entry storage. No language or
//! domain interpretation lives here: every workspace file remains opaque
//! data.

pub mod access;
pub mod fs;
pub(crate) mod key;
pub mod list;
pub(crate) mod mutation_target;
pub mod read;
pub mod read_baseline;
pub mod resolve;
pub mod root;
pub mod search;
pub mod undo;

pub use list::{EntryKind, ListEntry, ListOutcome, list_directory};
pub use read::{ReadInput, ReadOutcome, read_file};
pub use resolve::{ResolvedWorkspacePath, resolve_workspace_path};
pub use root::{WorkspaceRootError, resolve_workspace_root};
pub use search::{SearchOutcome, TruncationReason, search};
pub use undo::{
    UndoEntry, UndoOperation, UndoOutcome, UndoPlan, UndoStore, UndoStoreError,
};
