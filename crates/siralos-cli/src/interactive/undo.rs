//! User-facing undo for approved `write`/`edit` changes.
//!
//! `/undo` targets the newest recorded entry. An update restores its exact
//! preimage; a create removes the file only when the exact after digest still
//! matches. The entry is popped only after a verified restore/removal.

use std::path::Path;

use siralos_adapters::workspace::undo::{
    UndoEntry, UndoOperation, UndoStore, UndoStoreError,
};

/// One path-free undo failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoError {
    /// Stable human-readable reason.
    pub message: String,
}

impl UndoError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl std::fmt::Display for UndoError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UndoError {}

/// The recorded confirmation behind one undo. A dedicated type keeps a bare
/// boolean from being mistaken for confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoConfirmation {
    /// The user approved the exact undo prompt.
    Confirmed,
    /// The user declined, or no prompt ran.
    Unconfirmed,
}

impl UndoConfirmation {
    /// Whether undo may touch the recorded target.
    #[must_use]
    pub fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed)
    }
}

/// One newest undo entry resolved for the confirmation prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoPlan {
    /// Entry id consumed on success.
    pub id: String,
    /// Recorded target path (workspace-relative, or absolute for a full-access
    /// host target outside the workspace).
    pub target: String,
    /// Recorded preimage byte length (zero for creates).
    pub bytes: u64,
    /// Exact after digest of the mutated file.
    pub digest: String,
    /// Monotonic creation timestamp in nanoseconds.
    pub created_at: String,
    /// Whether undo removes a created file or restores an update.
    pub operation: UndoOperation,
}

impl UndoPlan {
    fn from_entry(entry: UndoEntry) -> Self {
        Self {
            id: entry.id,
            target: entry.path,
            bytes: entry.before_bytes.unwrap_or(0),
            digest: entry.after_sha256,
            created_at: entry.created_at_ns.to_string(),
            operation: entry.operation,
        }
    }
}

/// Open the workspace undo store used by the default mutation tools.
pub(crate) fn open_undo_store(root: &Path) -> Result<UndoStore, UndoError> {
    siralos_adapters::tool::WriteTool::default_store(root)
        .map_err(|store| UndoError::new(format!("undo unavailable: {store}")))
}

fn map_store_error(error: UndoStoreError) -> UndoError {
    UndoError::new(error.message().to_owned())
}

/// Resolve the newest restorable entry to a checked plan.
///
/// # Errors
///
/// Returns a path-free error when there is no entry, when the newest id is
/// no longer the requested one, or when the exact after digest no longer
/// matches the workspace file.
pub fn plan_undo_restore(
    store: &UndoStore,
    id: &str,
) -> Result<UndoPlan, UndoError> {
    let Some(plan) = store.latest_plan().map_err(map_store_error)? else {
        return Err(UndoError::new("no undo entries"));
    };
    if plan.entry.id != id {
        return Err(UndoError::new(
            "the newest change changed; run /undo again",
        ));
    }
    Ok(UndoPlan::from_entry(plan.entry))
}

/// Resolve the newest entry id that currently passes its exact after check.
///
/// # Errors
///
/// Returns a path-free error when no undo entry is restorable.
pub fn resolve_last_restorable(
    store: &UndoStore,
) -> Result<String, UndoError> {
    let Some(plan) = store.latest_plan().map_err(map_store_error)? else {
        return Err(UndoError::new("no undo entries"));
    };
    Ok(plan.entry.id)
}

/// Render the confirmation prompt: target, operation, digest, and entry id.
/// Raw text; dispatch sites sanitize.
#[must_use]
pub fn render_undo_prompt(plan: &UndoPlan) -> String {
    match plan.operation {
        UndoOperation::Create => format!(
            "Remove created file {}? (sha256:{})\nUndo {} ({}). (y/N)\n",
            plan.target, plan.digest, plan.id, plan.created_at
        ),
        UndoOperation::Update => format!(
            "Restore {} to {} bytes (sha256:{})?\nUndo {} ({}). This overwrites the current content. (y/N)\n",
            plan.target, plan.bytes, plan.digest, plan.id, plan.created_at
        ),
    }
}

/// Execute the newest checked undo behind a recorded confirmation. Raw text;
/// dispatch sites sanitize.
#[must_use]
pub fn execute_undo_restore(
    store: &UndoStore,
    id: &str,
    confirmation: UndoConfirmation,
) -> String {
    if !confirmation.is_confirmed() {
        return "undo cancelled — no changes made\n".to_owned();
    }
    let plan = match store.latest_plan() {
        Ok(Some(plan)) if plan.entry.id == id => plan,
        Ok(Some(_)) => {
            return "undo failed: the newest change changed\n".to_owned();
        }
        Ok(None) => return "undo failed: no undo entries\n".to_owned(),
        Err(error) => {
            return format!("undo failed: {}\n", error.message());
        }
    };
    match store.apply_plan(&plan) {
        Ok(outcome) => outcome.message(),
        Err(error) => format!("undo failed: {}\n", error.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        UndoConfirmation, execute_undo_restore, plan_undo_restore,
        render_undo_prompt, resolve_last_restorable,
    };
    use siralos_adapters::workspace::undo::{UndoOperation, UndoStore};
    use siralos_core::identity::sha256_hex;
    use std::path::PathBuf;

    fn scratch(label: &str) -> (PathBuf, PathBuf) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "siralos-undo-{}-{nonce}-{label}",
            std::process::id()
        ));
        let workspace = root.join("workspace");
        let state = root.join("state");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&state).expect("state");
        (workspace, state)
    }

    #[test]
    fn undo_restores_update_and_pops_once() {
        let (workspace, state) = scratch("update");
        let store = UndoStore::open(&workspace, &state).expect("store");
        let before = b"old text".to_vec();
        let after = b"new text".to_vec();
        std::fs::write(workspace.join("note.txt"), &after).expect("target");
        let id = store
            .prepare_update("note.txt", &before, &sha256_hex(&after))
            .expect("entry");
        assert_eq!(resolve_last_restorable(&store).unwrap(), id);
        let plan = plan_undo_restore(&store, &id).expect("plan");
        assert_eq!(plan.operation, UndoOperation::Update);
        let prompt = render_undo_prompt(&plan);
        assert!(prompt.contains("Restore note.txt to 8 bytes"), "{prompt}");
        let report =
            execute_undo_restore(&store, &id, UndoConfirmation::Confirmed);
        assert!(report.contains("Restored the previous contents"), "{report}");
        assert_eq!(std::fs::read(workspace.join("note.txt")).unwrap(), before);
        assert_eq!(store.entry_count().unwrap(), 0);
        assert!(
            execute_undo_restore(&store, &id, UndoConfirmation::Confirmed)
                .contains("no undo entries")
        );
        let _ = std::fs::remove_dir_all(workspace.parent().unwrap());
    }

    #[test]
    fn undo_removes_unchanged_created_file() {
        let (workspace, state) = scratch("create");
        let store = UndoStore::open(&workspace, &state).expect("store");
        let bytes = b"created".to_vec();
        std::fs::write(workspace.join("new.txt"), &bytes).expect("target");
        let id = store
            .prepare_create("new.txt", &sha256_hex(&bytes))
            .expect("entry");
        let plan = plan_undo_restore(&store, &id).expect("plan");
        assert_eq!(plan.operation, UndoOperation::Create);
        assert!(
            render_undo_prompt(&plan).contains("Remove created file new.txt")
        );
        let report =
            execute_undo_restore(&store, &id, UndoConfirmation::Confirmed);
        assert!(
            report.contains("Removed the created file new.txt"),
            "{report}"
        );
        assert!(!workspace.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(workspace.parent().unwrap());
    }

    #[test]
    fn unconfirmed_and_changed_targets_do_not_restore_or_pop() {
        let (workspace, state) = scratch("conflict");
        let store = UndoStore::open(&workspace, &state).expect("store");
        let before = b"before".to_vec();
        let after = b"after".to_vec();
        std::fs::write(workspace.join("note.txt"), b"changed")
            .expect("target");
        let id = store
            .prepare_update("note.txt", &before, &sha256_hex(&after))
            .expect("entry");
        assert!(plan_undo_restore(&store, &id).is_err());
        let report =
            execute_undo_restore(&store, &id, UndoConfirmation::Unconfirmed);
        assert!(report.contains("cancelled"), "{report}");
        assert_eq!(store.entry_count().unwrap(), 1);
        assert_eq!(
            std::fs::read(workspace.join("note.txt")).unwrap(),
            b"changed"
        );
        let _ = std::fs::remove_dir_all(workspace.parent().unwrap());
    }
}
