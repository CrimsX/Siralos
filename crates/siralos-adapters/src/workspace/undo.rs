//! Small durable undo entries for approved workspace mutations.
//!
//! Each entry is a private directory under the trusted state root:
//! `meta.json` names the target, operation, after digest, and preimage digest,
//! while `before.bin` holds an update preimage. Targets are workspace-relative
//! for ordinary changes; full-access entries may instead name a normalized
//! absolute host path outside the workspace. A create entry has no preimage and
//! removes the file only when its exact after digest still matches. Legacy
//! checkpoint directories are never read or modified.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use siralos_core::identity::sha256_hex;
use siralos_core::workspace::path::validate_relative_path;

use crate::atomic::stage_atomic;
use crate::workspace::fs::{
    BoundedFileRead, DEFAULT_EXCLUDED_DIRECTORIES,
    is_model_protected_workspace_path, read_complete_file_bounded,
};
use crate::workspace::list::excluded_component;
use crate::workspace::resolve::{resolve_host_path, resolve_workspace_path};
use crate::workspace::root::resolve_workspace_root;

/// Maximum update preimage stored in one undo entry.
pub const MAX_UNDO_PREIMAGE_BYTES: usize = 1024 * 1024;
/// Maximum metadata bytes read from one undo entry.
const MAX_META_BYTES: usize = 16 * 1024;
const META_FILE: &str = "meta.json";
const BEFORE_FILE: &str = "before.bin";

/// Why an undo entry could not be recorded, read, or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoStoreError {
    /// The workspace or state path could not be established.
    RootUnavailable(String),
    /// Stored metadata or preimage bytes are invalid.
    Invalid(String),
    /// The target no longer matches the entry's exact after digest.
    Conflict(String),
    /// Writing, restoring, or removing a file failed.
    Io(String),
}

impl UndoStoreError {
    /// Stable path-free display text.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::RootUnavailable(message)
            | Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Io(message) => message,
        }
    }
}

impl std::fmt::Display for UndoStoreError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for UndoStoreError {}

/// What one recorded change did to its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoOperation {
    /// The mutation created a new file.
    Create,
    /// The mutation replaced existing file bytes.
    Update,
}

/// Metadata for one self-contained undo entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoEntry {
    /// Entry format version.
    pub version: u32,
    /// Stable entry id and directory name.
    pub id: String,
    /// Exact target: workspace-relative, or an absolute host path for a
    /// full-access entry outside the workspace.
    pub path: String,
    /// Create or update.
    pub operation: UndoOperation,
    /// Monotonic ordering key.
    pub created_at_ns: u64,
    /// SHA-256 of the file bytes written by the mutation.
    pub after_sha256: String,
    /// SHA-256 of the update preimage, absent for creates.
    pub before_sha256: Option<String>,
    /// Update preimage byte length, absent for creates.
    pub before_bytes: Option<u64>,
    /// Whether this entry was recorded in full-access permission mode.
    ///
    /// Missing in older metadata and treated as false. Full-access entries may
    /// target protected workspace paths, excluded directories, or absolute host
    /// paths outside the workspace.
    #[serde(default)]
    pub full_access: bool,
}

/// One checked entry ready for a confirmation prompt and application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoPlan {
    /// The entry this plan was checked against.
    pub entry: UndoEntry,
}

/// What applying one undo plan changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoOutcome {
    /// An unchanged created file was removed.
    Removed {
        /// Consumed entry id.
        id: String,
        /// Recorded target path.
        path: String,
    },
    /// An update's exact preimage was restored.
    Restored {
        /// Consumed entry id.
        id: String,
        /// Recorded target path.
        path: String,
    },
}

impl UndoOutcome {
    /// Stable path-free report text.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Removed { path, .. } => {
                format!("Removed the created file {path}.\n")
            }
            Self::Restored { path, .. } => {
                format!("Restored the previous contents of {path}.\n")
            }
        }
    }
}

/// One workspace-bound undo store.
#[derive(Debug, Clone)]
pub struct UndoStore {
    workspace: PathBuf,
    root: PathBuf,
}

impl UndoStore {
    /// Open the undo store for one canonical workspace.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError::RootUnavailable`] when the workspace root
    /// cannot be canonicalized.
    pub fn open(
        workspace_root: &Path,
        root: &Path,
    ) -> Result<Self, UndoStoreError> {
        let workspace =
            resolve_workspace_root(workspace_root).map_err(|_| {
                UndoStoreError::RootUnavailable(
                    "undo store workspace cannot be resolved".to_owned(),
                )
            })?;
        Ok(Self { workspace, root: root.to_path_buf() })
    }

    /// The canonical workspace this store is bound to (host-only).
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace
    }

    /// Record one create operation before the file is written.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when the metadata cannot be stored.
    pub fn prepare_create(
        &self,
        relative_path: &str,
        after_sha256: &str,
    ) -> Result<String, UndoStoreError> {
        self.prepare_create_at(
            relative_path,
            after_sha256,
            next_created_at_ns(),
        )
    }

    pub(crate) fn prepare_create_at(
        &self,
        relative_path: &str,
        after_sha256: &str,
        created_at_ns: u64,
    ) -> Result<String, UndoStoreError> {
        self.prepare_create_in_mode_at(
            relative_path,
            after_sha256,
            created_at_ns,
            false,
        )
    }

    pub(crate) fn prepare_create_in_mode_at(
        &self,
        target_path: &str,
        after_sha256: &str,
        created_at_ns: u64,
        full_access: bool,
    ) -> Result<String, UndoStoreError> {
        self.prepare(
            target_path,
            UndoOperation::Create,
            after_sha256,
            None,
            created_at_ns,
            full_access,
        )
    }

    pub(crate) fn prepare_create_in_mode(
        &self,
        target_path: &str,
        after_sha256: &str,
        full_access: bool,
    ) -> Result<String, UndoStoreError> {
        self.prepare_create_in_mode_at(
            target_path,
            after_sha256,
            next_created_at_ns(),
            full_access,
        )
    }

    /// Record one update operation with its exact preimage before writing.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when the preimage or metadata cannot be
    /// stored.
    pub fn prepare_update(
        &self,
        relative_path: &str,
        before: &[u8],
        after_sha256: &str,
    ) -> Result<String, UndoStoreError> {
        self.prepare_update_at(
            relative_path,
            before,
            after_sha256,
            next_created_at_ns(),
        )
    }

    pub(crate) fn prepare_update_at(
        &self,
        relative_path: &str,
        before: &[u8],
        after_sha256: &str,
        created_at_ns: u64,
    ) -> Result<String, UndoStoreError> {
        self.prepare_update_in_mode_at(
            relative_path,
            before,
            after_sha256,
            created_at_ns,
            false,
        )
    }

    pub(crate) fn prepare_update_in_mode_at(
        &self,
        target_path: &str,
        before: &[u8],
        after_sha256: &str,
        created_at_ns: u64,
        full_access: bool,
    ) -> Result<String, UndoStoreError> {
        if before.len() > MAX_UNDO_PREIMAGE_BYTES {
            return Err(UndoStoreError::Invalid(
                "update preimage exceeds the undo bound".to_owned(),
            ));
        }
        self.prepare(
            target_path,
            UndoOperation::Update,
            after_sha256,
            Some(before),
            created_at_ns,
            full_access,
        )
    }

    pub(crate) fn prepare_update_in_mode(
        &self,
        target_path: &str,
        before: &[u8],
        after_sha256: &str,
        full_access: bool,
    ) -> Result<String, UndoStoreError> {
        self.prepare_update_in_mode_at(
            target_path,
            before,
            after_sha256,
            next_created_at_ns(),
            full_access,
        )
    }

    fn prepare(
        &self,
        target_path: &str,
        operation: UndoOperation,
        after_sha256: &str,
        before: Option<&[u8]>,
        created_at_ns: u64,
        full_access: bool,
    ) -> Result<String, UndoStoreError> {
        if !valid_undo_target_path(target_path, full_access) {
            return Err(UndoStoreError::Invalid(
                "undo target path is invalid".to_owned(),
            ));
        }
        if !is_lower_hex64(after_sha256) {
            return Err(UndoStoreError::Invalid(
                "undo target digest is invalid".to_owned(),
            ));
        }
        match operation {
            UndoOperation::Create if before.is_some() => {
                return Err(UndoStoreError::Invalid(
                    "create undo entry must not carry a preimage".to_owned(),
                ));
            }
            UndoOperation::Update if before.is_none() => {
                return Err(UndoStoreError::Invalid(
                    "update undo entry requires a preimage".to_owned(),
                ));
            }
            _ => {}
        }
        fs::create_dir_all(&self.root).map_err(|_| {
            UndoStoreError::Io(
                "undo store directory could not be created".to_owned(),
            )
        })?;
        let sequence = NEXT_ENTRY.fetch_add(1, Ordering::Relaxed);
        let id = format!("u_{created_at_ns:020}_{sequence:04}");
        let meta = UndoEntry {
            version: 1,
            id: id.clone(),
            path: target_path.to_owned(),
            operation,
            created_at_ns,
            after_sha256: after_sha256.to_owned(),
            before_sha256: before.map(sha256_hex),
            before_bytes: before.map(|bytes| bytes.len() as u64),
            full_access,
        };
        let temp = self.root.join(format!(".tmp-{id}"));
        let final_dir = self.root.join(&id);
        let result = (|| -> Result<(), UndoStoreError> {
            fs::create_dir(&temp).map_err(|_| {
                UndoStoreError::Io(
                    "undo entry could not be prepared".to_owned(),
                )
            })?;
            if let Some(bytes) = before {
                write_private(&temp.join(BEFORE_FILE), bytes)?;
            }
            let encoded = serde_json::to_vec(&meta).map_err(|_| {
                UndoStoreError::Invalid(
                    "undo entry could not be encoded".to_owned(),
                )
            })?;
            write_private(&temp.join(META_FILE), &encoded)?;
            fs::rename(&temp, &final_dir).map_err(|_| {
                UndoStoreError::Io(
                    "undo entry could not be committed".to_owned(),
                )
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&temp);
        }
        result.map(|()| id)
    }

    /// Remove one entry after a failed mutation or completed undo.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError::Io`] when an existing entry cannot be removed.
    pub fn discard(&self, id: &str) -> Result<(), UndoStoreError> {
        if !valid_entry_id(id) {
            return Err(UndoStoreError::Invalid(
                "undo entry id is invalid".to_owned(),
            ));
        }
        match fs::remove_dir_all(self.root.join(id)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(())
            }
            Err(_) => Err(UndoStoreError::Io(
                "undo entry could not be discarded".to_owned(),
            )),
        }
    }

    /// All valid entries, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when stored metadata is invalid.
    pub fn entries(&self) -> Result<Vec<UndoEntry>, UndoStoreError> {
        let read_dir = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(_) => {
                return Err(UndoStoreError::Io(
                    "undo entries could not be read".to_owned(),
                ));
            }
        };
        let mut entries = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !entry.path().is_dir() {
                continue;
            }
            let record = self.load_entry(&name)?;
            entries.push(record);
        }
        entries.sort_by(|left, right| {
            left.created_at_ns
                .cmp(&right.created_at_ns)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(entries)
    }

    /// Number of valid recorded entries.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when stored metadata is invalid.
    pub fn entry_count(&self) -> Result<usize, UndoStoreError> {
        self.entries().map(|entries| entries.len())
    }

    /// Check the newest entry against the current workspace file.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when the newest entry is invalid or its exact
    /// after digest no longer matches.
    pub fn latest_plan(&self) -> Result<Option<UndoPlan>, UndoStoreError> {
        let Some(entry) = self.entries()?.pop() else {
            return Ok(None);
        };
        self.validate_plan(&entry)?;
        Ok(Some(UndoPlan { entry }))
    }

    /// Apply a previously checked plan, rechecking every path and digest.
    ///
    /// # Errors
    ///
    /// Returns [`UndoStoreError`] when the entry changed, the target changed,
    /// or a file operation fails.
    pub fn apply_plan(
        &self,
        plan: &UndoPlan,
    ) -> Result<UndoOutcome, UndoStoreError> {
        let entry = self.load_entry(&plan.entry.id)?;
        let current = self.validate_plan(&entry)?;
        match entry.operation {
            UndoOperation::Create => {
                fs::remove_file(&current).map_err(|_| {
                    UndoStoreError::Io(
                        "the created file could not be removed".to_owned(),
                    )
                })?;
                self.discard(&entry.id)?;
                Ok(UndoOutcome::Removed { id: entry.id, path: entry.path })
            }
            UndoOperation::Update => {
                let before = self.load_before(&entry)?;
                let parent = current.parent().ok_or_else(|| {
                    UndoStoreError::Invalid(
                        "undo target has no parent directory".to_owned(),
                    )
                })?;
                let leaf = current
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| {
                        UndoStoreError::Invalid(
                            "undo target has no valid file name".to_owned(),
                        )
                    })?;
                let staged = stage_atomic(
                    parent,
                    leaf,
                    crate::workspace::fs::MUTATION_TEMP_PREFIX,
                    &before,
                    Some(0o600),
                )
                .map_err(|_| {
                    UndoStoreError::Io(
                        "the previous file contents could not be staged"
                            .to_owned(),
                    )
                })?;
                staged.commit_if_digest(&entry.after_sha256).map_err(
                    |_| {
                        UndoStoreError::Conflict(
                            "the file changed since the mutation".to_owned(),
                        )
                    },
                )?;
                let BoundedFileRead::Complete(bytes) =
                    read_complete_file_bounded(&current, before.len())
                else {
                    return Err(UndoStoreError::Io(
                        "the restored file could not be verified".to_owned(),
                    ));
                };
                if sha256_hex(&bytes)
                    != entry.before_sha256.clone().unwrap_or_default()
                {
                    return Err(UndoStoreError::Io(
                        "the restored file did not match its preimage"
                            .to_owned(),
                    ));
                }
                self.discard(&entry.id)?;
                Ok(UndoOutcome::Restored { id: entry.id, path: entry.path })
            }
        }
    }

    fn validate_plan(
        &self,
        entry: &UndoEntry,
    ) -> Result<PathBuf, UndoStoreError> {
        if !valid_undo_target_path(&entry.path, entry.full_access)
            || !is_lower_hex64(&entry.after_sha256)
        {
            return Err(UndoStoreError::Invalid(
                "undo entry target is invalid".to_owned(),
            ));
        }
        let resolved = if entry.full_access {
            resolve_host_path(&self.workspace, &entry.path)
        } else {
            resolve_workspace_path(&self.workspace, &entry.path)
        }
        .map_err(|_| {
            UndoStoreError::Invalid(
                "undo target cannot be resolved".to_owned(),
            )
        })?;
        if !entry.full_access
            && (excluded_component(
                &resolved.workspace_relative_path,
                &DEFAULT_EXCLUDED_DIRECTORIES,
            )
            .is_some()
                || is_model_protected_workspace_path(
                    &resolved.workspace_relative_path,
                ))
        {
            return Err(UndoStoreError::Invalid(
                "undo target is protected".to_owned(),
            ));
        }
        let BoundedFileRead::Complete(current) = read_complete_file_bounded(
            &resolved.absolute_path,
            MAX_UNDO_PREIMAGE_BYTES,
        ) else {
            return Err(UndoStoreError::Conflict(
                "the mutated file is no longer readable".to_owned(),
            ));
        };
        if sha256_hex(&current) != entry.after_sha256 {
            return Err(UndoStoreError::Conflict(
                "the file changed since the mutation".to_owned(),
            ));
        }
        if entry.operation == UndoOperation::Update {
            let _ = self.load_before(entry)?;
        }
        Ok(resolved.absolute_path)
    }

    fn load_entry(&self, id: &str) -> Result<UndoEntry, UndoStoreError> {
        if !valid_entry_id(id) {
            return Err(UndoStoreError::Invalid(
                "undo entry id is invalid".to_owned(),
            ));
        }
        let meta_path = self.root.join(id).join(META_FILE);
        let BoundedFileRead::Complete(bytes) =
            read_complete_file_bounded(&meta_path, MAX_META_BYTES)
        else {
            return Err(UndoStoreError::Invalid(
                "undo entry metadata is unreadable".to_owned(),
            ));
        };
        let entry: UndoEntry =
            serde_json::from_slice(&bytes).map_err(|_| {
                UndoStoreError::Invalid(
                    "undo entry metadata is invalid".to_owned(),
                )
            })?;
        if entry.version != 1
            || entry.id != id
            || !valid_undo_target_path(&entry.path, entry.full_access)
            || !is_lower_hex64(&entry.after_sha256)
        {
            return Err(UndoStoreError::Invalid(
                "undo entry metadata is invalid".to_owned(),
            ));
        }
        match entry.operation {
            UndoOperation::Create => {
                if entry.before_sha256.is_some()
                    || entry.before_bytes.is_some()
                {
                    return Err(UndoStoreError::Invalid(
                        "create undo entry carries a preimage".to_owned(),
                    ));
                }
            }
            UndoOperation::Update => {
                let Some(digest) = entry.before_sha256.as_deref() else {
                    return Err(UndoStoreError::Invalid(
                        "update undo entry is missing its preimage".to_owned(),
                    ));
                };
                if !is_lower_hex64(digest) || entry.before_bytes.is_none() {
                    return Err(UndoStoreError::Invalid(
                        "update undo entry preimage is invalid".to_owned(),
                    ));
                }
            }
        }
        Ok(entry)
    }

    fn load_before(
        &self,
        entry: &UndoEntry,
    ) -> Result<Vec<u8>, UndoStoreError> {
        let path = self.root.join(&entry.id).join(BEFORE_FILE);
        let BoundedFileRead::Complete(bytes) =
            read_complete_file_bounded(&path, MAX_UNDO_PREIMAGE_BYTES)
        else {
            return Err(UndoStoreError::Invalid(
                "undo entry preimage is unreadable".to_owned(),
            ));
        };
        if entry.before_bytes != Some(bytes.len() as u64)
            || entry.before_sha256.as_deref()
                != Some(sha256_hex(&bytes).as_str())
        {
            return Err(UndoStoreError::Invalid(
                "undo entry preimage does not match its metadata".to_owned(),
            ));
        }
        Ok(bytes)
    }
}

fn valid_undo_target_path(path: &str, full_access: bool) -> bool {
    if path.is_empty() || path.contains('\0') {
        return false;
    }
    if full_access && Path::new(path).is_absolute() {
        !path
            .split(['/', '\\'])
            .any(|component| component == "." || component == "..")
    } else {
        validate_relative_path(path).is_ok()
    }
}

fn valid_entry_id(id: &str) -> bool {
    id.starts_with("u_")
        && id.len() <= 64
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_lower_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn next_created_at_ns() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    loop {
        let previous = LAST.load(Ordering::Relaxed);
        let next = now.max(previous.saturating_add(1));
        if LAST
            .compare_exchange(
                previous,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            return next;
        }
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), UndoStoreError> {
    fs::write(path, bytes).map_err(|_| {
        UndoStoreError::Io("undo entry file could not be written".to_owned())
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

static NEXT_ENTRY: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::{
        MAX_UNDO_PREIMAGE_BYTES, UndoOperation, UndoStore, UndoStoreError,
    };
    use siralos_core::identity::sha256_hex;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(label: &str) -> (PathBuf, PathBuf, UndoStore) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "siralos-undo-store-{}-{nanos}-{}-{label}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let workspace = root.join("workspace");
        let state = root.join("state");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&state).expect("state");
        let store = UndoStore::open(&workspace, &state).expect("store");
        (root, workspace, store)
    }

    #[test]
    fn undo_stack_is_newest_first_and_pops_only_after_success() {
        let (root, workspace, store) = scratch("stack");
        let first_after = b"second".to_vec();
        let second_after = b"third".to_vec();
        std::fs::write(workspace.join("note.txt"), &second_after).unwrap();
        let older = store
            .prepare_update_at(
                "note.txt",
                b"first",
                &sha256_hex(&first_after),
                10,
            )
            .unwrap();
        let newer = store
            .prepare_update_at(
                "note.txt",
                &first_after,
                &sha256_hex(&second_after),
                20,
            )
            .unwrap();
        let entries = store.entries().unwrap();
        assert_eq!(
            entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
            vec![older.as_str(), newer.as_str()]
        );
        let plan = store.latest_plan().unwrap().expect("newest plan");
        assert_eq!(plan.entry.id, newer);
        let outcome = store.apply_plan(&plan).expect("newest restore");
        assert!(outcome.message().contains("Restored"));
        assert_eq!(
            std::fs::read(workspace.join("note.txt")).unwrap(),
            first_after
        );
        assert_eq!(store.entry_count().unwrap(), 1);
        let plan = store.latest_plan().unwrap().expect("older plan");
        assert_eq!(plan.entry.id, older);
        store.apply_plan(&plan).expect("older restore");
        assert_eq!(
            std::fs::read(workspace.join("note.txt")).unwrap(),
            b"first"
        );
        assert_eq!(store.entry_count().unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn create_undo_removes_only_the_unchanged_created_file() {
        let (root, workspace, store) = scratch("create");
        let created = b"created".to_vec();
        std::fs::write(workspace.join("made.txt"), &created).unwrap();
        let id = store
            .prepare_create_at("made.txt", &sha256_hex(&created), 10)
            .unwrap();
        std::fs::write(workspace.join("made.txt"), b"changed").unwrap();
        assert!(matches!(
            store.latest_plan(),
            Err(UndoStoreError::Conflict(_))
        ));
        assert_eq!(store.entry_count().unwrap(), 1);
        std::fs::write(workspace.join("made.txt"), &created).unwrap();
        let plan = store.latest_plan().unwrap().expect("plan");
        assert_eq!(plan.entry.id, id);
        assert_eq!(plan.entry.operation, UndoOperation::Create);
        let outcome = store.apply_plan(&plan).expect("remove");
        assert!(matches!(outcome, super::UndoOutcome::Removed { .. }));
        assert!(!workspace.join("made.txt").exists());
        assert_eq!(store.entry_count().unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tampered_preimage_is_refused_without_touching_the_target() {
        let (root, workspace, store) = scratch("tampered");
        let before = b"before".to_vec();
        let after = b"after".to_vec();
        std::fs::write(workspace.join("note.txt"), &after).unwrap();
        let id = store
            .prepare_update_at("note.txt", &before, &sha256_hex(&after), 10)
            .unwrap();
        std::fs::write(
            root.join("state").join(&id).join("before.bin"),
            b"tampered",
        )
        .unwrap();
        assert!(matches!(
            store.latest_plan(),
            Err(UndoStoreError::Invalid(_))
        ));
        assert_eq!(store.entry_count().unwrap(), 1);
        assert_eq!(std::fs::read(workspace.join("note.txt")).unwrap(), after);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn protected_targets_and_oversized_preimages_are_refused() {
        let (root, workspace, store) = scratch("protected");
        std::fs::create_dir_all(workspace.join(".siralos")).unwrap();
        let bytes = b"evil".to_vec();
        std::fs::write(workspace.join(".siralos/evil.toml"), &bytes).unwrap();
        store
            .prepare_create_at(".siralos/evil.toml", &sha256_hex(&bytes), 10)
            .unwrap();
        assert!(matches!(
            store.latest_plan(),
            Err(UndoStoreError::Invalid(_))
        ));
        assert!(workspace.join(".siralos/evil.toml").exists());
        let too_big = vec![b'x'; MAX_UNDO_PREIMAGE_BYTES + 1];
        assert!(matches!(
            store.prepare_update_at(
                "note.txt",
                &too_big,
                &sha256_hex(b"after"),
                20
            ),
            Err(UndoStoreError::Invalid(_))
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_metadata_without_full_access_flag_still_loads() {
        let (root, workspace, store) = scratch("legacy");
        let after = b"after".to_vec();
        std::fs::write(workspace.join("note.txt"), &after).unwrap();
        let id = store
            .prepare_update_at("note.txt", b"before", &sha256_hex(&after), 10)
            .unwrap();
        let meta_path = root.join("state").join(&id).join("meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta_path).unwrap())
                .unwrap();
        meta.as_object_mut().unwrap().remove("full_access");
        std::fs::write(&meta_path, serde_json::to_vec(&meta).unwrap())
            .unwrap();
        let plan = store.latest_plan().unwrap().expect("legacy plan");
        assert!(!plan.entry.full_access);
        store.apply_plan(&plan).expect("legacy restore");
        assert_eq!(
            std::fs::read(workspace.join("note.txt")).unwrap(),
            b"before"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
