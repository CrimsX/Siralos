//! Checkpoint storage inspection and reconciliation (R4, ADR 0006).
//!
//! Siralos-owned recovery records stored outside the workspace at
//! `~/.siralos/checkpoints/<workspace-fingerprint>/<checkpoint-id>/`
//! with the exact `metadata.json` + `preimage.bin` layout. This module
//! ports the inspection surface (parse, validate, get, list,
//! deterministic state transitions, reconciliation classification and
//! reporting). Bounded creation, byte accounting, automatic pruning,
//! and undo execution live in [`super::checkpoint_lifecycle`] (ADR
//! 0038); checkpoints stay fully independent of Git. Corrupt or
//! invalid metadata fails closed: it is never returned as valid,
//! never repaired, and never deleted.
//!
//! The workspace fingerprint binding is a machine identity, so
//! differential records report fingerprint validity rather than the
//! fingerprint itself. Fingerprints are versioned by preimage. Unix v1
//! hashes the exact canonical path bytes; a valid-Unicode Windows path
//! keeps the existing v1 text SHA-256, while a Windows path that is not
//! valid Unicode (it contains an unpaired UTF-16 surrogate) uses a
//! domain-separated v2 SHA-256 over its exact UTF-16 code units. See
//! [`fingerprint_of`] for the exact encoding and the v1-directory
//! compatibility caveat.

use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

use siralos_core::identity::sha256_hex;
use siralos_core::workspace::checkpoint::{
    CheckpointFileState, CheckpointOperation, CheckpointPreview,
    CheckpointState, CheckpointTerminalState, FileCheckpoint,
    ReconciliationClass, WorkspaceFileState, classify_reconciliation,
    validate_checkpoint_invariant,
};

use std::path::{Path, PathBuf};

/// Stored record schema version.
pub const CHECKPOINT_VERSION: u64 = 1;
/// Maximum serialized metadata bytes.
pub const MAX_METADATA_BYTES: u64 = 64 * 1024;
/// Maximum preimage bytes (before-state byte length bound).
pub const MAX_PREIMAGE_BYTES: u64 = 1024 * 1024;
/// Maximum tool-name length.
pub const MAX_TOOL_NAME_LENGTH: usize = 256;
/// Maximum createdAt length.
pub const MAX_CREATED_AT_LENGTH: usize = 64;
/// Default checkpoint count bound for bounded enumeration.
pub const DEFAULT_MAX_CHECKPOINTS: usize = 100;

fn validate_checkpoint_directory(
    path: &Path,
) -> Result<std::fs::Metadata, CheckpointStoreError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_error| {
        // The OS error text carries the absolute path; the report-safe
        // projection must not.
        CheckpointStoreError::Invalid(
            "Checkpoint directory is unavailable".to_owned(),
        )
    })?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(CheckpointStoreError::Invalid(
            "Checkpoint directory must be a real directory".to_owned(),
        ));
    }
    Ok(metadata)
}

/// Checkpoint id pattern (`cp_<hex-or-dash>`, at least 10 tail chars).
pub fn is_valid_checkpoint_id(id: &str) -> bool {
    id.len() > 3
        && id.starts_with("cp_")
        && id[3..]
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
        && id[3..].chars().count() >= 10
}

/// Why a checkpoint storage operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointStoreError {
    /// The checkpoint root cannot be established.
    RootUnavailable(String),
    /// The checkpoint root is a symbolic link.
    RootIsLink,
    /// The checkpoint root resolves inside the active workspace.
    RootInsideWorkspace,
    /// A checkpoint or its metadata is unknown or invalid.
    Invalid(String),
    /// The checkpoint id is not in the canonical form.
    InvalidId(String),
    /// The metadata transition is not allowed.
    InvalidTransition {
        /// The checkpoint id.
        id: String,
        /// The state the checkpoint is in.
        from: CheckpointState,
        /// The state that was requested.
        to: CheckpointState,
    },
    /// Metadata could not be written.
    WriteFailed(String),
    /// The store cannot accept the record within its count and byte
    /// bounds, even after automatic pruning of evictable records.
    CapacityExceeded(String),
    /// The proposed record's exact serialized size cannot be
    /// measured, so capacity cannot be proven. Creation refuses
    /// rather than estimating low: the byte limit counts exact
    /// metadata and preimage bytes.
    MeasurementFailed,
}

impl std::fmt::Display for CheckpointStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::RootUnavailable(detail) => write!(formatter, "{detail}"),
            Self::RootIsLink => formatter.write_str("The checkpoint root must not be a symbolic link."),
            Self::RootInsideWorkspace => {
                formatter.write_str("The checkpoint store must not resolve inside the active workspace.")
            }
            Self::Invalid(detail) => formatter.write_str(detail),
            Self::InvalidId(id) => write!(formatter, "Invalid checkpoint id: {id}."),
            Self::InvalidTransition { id, from, to } => {
                write!(
                    formatter,
                    "Checkpoint {id} is in state {}, which cannot transition to {}.",
                    from.as_str(),
                    to.as_str(),
                )
            }
            Self::WriteFailed(detail) | Self::CapacityExceeded(detail) => {
                formatter.write_str(detail)
            }
            Self::MeasurementFailed => formatter.write_str(
                "Checkpoint record size cannot be measured.",
            ),
        }
    }
}

impl std::error::Error for CheckpointStoreError {}

/// A bounded checkpoint inspection store over the reference storage
/// layout. One clear owner per workspace checkpoint root.
#[derive(Clone)]
pub struct CheckpointStore {
    workspace_root: PathBuf,
    checkpoint_root: PathBuf,
    workspace_fingerprint: String,
    max_preimage_bytes: u64,
    max_checkpoints: usize,
}

impl std::fmt::Debug for CheckpointStore {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        // Both roots are absolute host paths; a report-safe projection must
        // never carry them.
        formatter
            .debug_struct("CheckpointStore")
            .field("workspace_root", &"[ABSOLUTE]")
            .field("checkpoint_root", &"[ABSOLUTE]")
            .field("workspace_fingerprint", &"[HASH]")
            .field("max_preimage_bytes", &self.max_preimage_bytes)
            .field("max_checkpoints", &self.max_checkpoints)
            .finish()
    }
}

/// Open (or create) a checkpoint store outside the workspace. The root
/// must not be a link and must not resolve inside the workspace; the
/// fingerprint is [`fingerprint_of`]'s canonical-workspace binding.
pub fn open_checkpoint_store(
    workspace_root: &Path,
    checkpoint_root: &Path,
) -> Result<CheckpointStore, CheckpointStoreError> {
    let canonical_workspace =
        std::fs::canonicalize(workspace_root).map_err(|_error| {
            CheckpointStoreError::RootUnavailable(
                "Checkpoint store paths cannot be resolved".to_owned(),
            )
        })?;
    if checkpoint_root.exists() {
        let supplied_metadata = std::fs::symlink_metadata(checkpoint_root)
            .map_err(|_error| {
                CheckpointStoreError::RootUnavailable(
                    "Checkpoint root cannot be inspected".to_owned(),
                )
            })?;
        if is_link_or_reparse(&supplied_metadata)
            || !supplied_metadata.is_dir()
        {
            return Err(CheckpointStoreError::RootIsLink);
        }
    } else {
        std::fs::create_dir_all(checkpoint_root).map_err(|_error| {
            CheckpointStoreError::RootUnavailable(
                "Checkpoint root cannot be created".to_owned(),
            )
        })?;
    }
    let canonical_root =
        std::fs::canonicalize(checkpoint_root).map_err(|_error| {
            CheckpointStoreError::RootUnavailable(
                "Checkpoint root cannot be resolved".to_owned(),
            )
        })?;
    let root_metadata =
        std::fs::symlink_metadata(&canonical_root).map_err(|_error| {
            CheckpointStoreError::RootUnavailable(
                "Checkpoint root cannot be inspected".to_owned(),
            )
        })?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(CheckpointStoreError::RootIsLink);
    }
    if canonical_root == canonical_workspace
        || is_inside(&canonical_workspace, &canonical_root)
    {
        return Err(CheckpointStoreError::RootInsideWorkspace);
    }
    let workspace_fingerprint = fingerprint_of(&canonical_workspace);
    Ok(CheckpointStore {
        workspace_root: canonical_workspace,
        checkpoint_root: canonical_root,
        workspace_fingerprint,
        max_preimage_bytes: MAX_PREIMAGE_BYTES,
        max_checkpoints: DEFAULT_MAX_CHECKPOINTS,
    })
}

#[cfg(windows)]
/// Fixed ASCII domain tag for the Windows non-Unicode (v2) workspace
/// fingerprint preimage. It ends in a NUL byte, which cannot occur in a
/// valid Windows path, so a v2 preimage (this tag plus UTF-16LE code
/// units) cannot equal a v1 path-text preimage.
const WINDOWS_UTF16_FINGERPRINT_DOMAIN_V2: &[u8] =
    b"siralos.workspace-fingerprint.windows-utf16-v2\0";

/// The canonical workspace fingerprint binding: 64 lowercase hex digits.
///
/// The existing v1 binding is preserved for Unix and every valid-Unicode
/// Windows path. Unix v1 is SHA-256 of the exact `OsStr` path bytes. On
/// Windows v1 is SHA-256 of the canonical path's UTF-8 text,
/// `canonical_workspace.as_os_str().to_string_lossy().as_bytes()`, exactly
/// as before.
///
/// A Windows path whose `to_str()` is `None` contains an unpaired UTF-16
/// surrogate, so lossy conversion would map distinct canonical paths to the
/// same text. Those paths use v2: SHA-256 over the fixed ASCII domain tag
/// `siralos.workspace-fingerprint.windows-utf16-v2` followed by a NUL byte,
/// then the path's exact UTF-16 code units from
/// `std::os::windows::ffi::OsStrExt::encode_wide`, each as two little-endian
/// bytes `[lo, hi]`. The NUL cannot occur in a valid Windows path, so v1
/// text preimages and v2 binary preimages are disjoint. Both versions are
/// 64 lowercase hex digits.
///
/// Compatibility: an old v1 checkpoint or thread directory created on
/// Windows for a non-Unicode path used the lossy-text hash. Stored records
/// retain only the fingerprint and a workspace-relative path, not the exact
/// canonical path, so such a directory cannot be unambiguously reattributed
/// to v2. It is left in place untouched (not mapped, migrated, or deleted);
/// new checkpoints and threads for that workspace use its v2 directory.
/// Existing stores for valid-Unicode Windows paths, like all Unix paths,
/// are unchanged.
pub fn fingerprint_of(canonical_workspace: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        sha256_hex(canonical_workspace.as_os_str().as_bytes())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let os_path = canonical_workspace.as_os_str();
        if os_path.to_str().is_some() {
            // v1: valid-Unicode paths keep the existing text fingerprint.
            sha256_hex(os_path.to_string_lossy().as_bytes())
        } else {
            // v2: a lone surrogate has no lossless text form; hash the
            // exact UTF-16 code units behind the NUL-ended domain tag.
            let mut preimage = WINDOWS_UTF16_FINGERPRINT_DOMAIN_V2.to_vec();
            for unit in os_path.encode_wide() {
                preimage.extend_from_slice(&unit.to_le_bytes());
            }
            sha256_hex(&preimage)
        }
    }
}

fn is_inside(root: &Path, target: &Path) -> bool {
    target.starts_with(root)
}
/// One validated metadata document plus its exact byte length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedMetadata {
    /// The validated checkpoint record.
    pub checkpoint: FileCheckpoint,
    /// Exact UTF-8 byte length of the metadata document.
    pub metadata_bytes: u64,
}

/// Parse and fully validate one stored metadata document (exact key
/// set, version, id binding, workspace fingerprint, relative path,
/// enums, operation-state invariant, size and pattern bounds).
pub fn parse_metadata(
    raw: &str,
    id: &str,
    workspace_fingerprint: &str,
    max_preimage_bytes: u64,
) -> Result<LoadedMetadata, CheckpointStoreError> {
    if raw.len() as u64 > MAX_METADATA_BYTES {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata is oversized: {id}."
        )));
    }
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint metadata is not valid JSON: {id}."
            ))
        })?;
    let object = value.as_object().ok_or_else(|| {
        CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata is malformed: {id}."
        ))
    })?;
    const KEYS: [&str; 11] = [
        "version",
        "id",
        "workspaceFingerprint",
        "relativePath",
        "operation",
        "toolName",
        "createdAt",
        "state",
        "before",
        "after",
        "preview",
    ];
    if object.len() != KEYS.len()
        || KEYS.iter().any(|key| !object.contains_key(*key))
    {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata carries unexpected fields: {id}."
        )));
    }
    let version = required_u64(object, "version")?;
    if version != CHECKPOINT_VERSION {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata version or id mismatch: {id}."
        )));
    }
    let record_id = required_string(object, "id")?;
    if record_id != id {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata version or id mismatch: {id}."
        )));
    }
    let record_fingerprint = required_string(object, "workspaceFingerprint")?;
    if record_fingerprint != workspace_fingerprint {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint belongs to a different workspace: {id}."
        )));
    }
    let relative_path = required_string(object, "relativePath")?;
    if siralos_core::workspace::path::validate_relative_path(&relative_path)
        .is_err()
    {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint relative path is invalid: {id}."
        )));
    }
    let state = CheckpointState::parse(&required_string(object, "state")?)
        .ok_or_else(|| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint state is invalid: {id}."
            ))
        })?;
    let tool_name = required_string(object, "toolName")?;
    if tool_name.is_empty() || tool_name.len() > MAX_TOOL_NAME_LENGTH {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint tool name is invalid: {id}."
        )));
    }
    let created_at = required_string(object, "createdAt")?;
    if created_at.is_empty() || created_at.len() > MAX_CREATED_AT_LENGTH {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint creation time is invalid: {id}."
        )));
    }
    let operation_value = required_string(object, "operation")?;
    let operation =
        CheckpointOperation::parse(&operation_value).ok_or_else(|| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint operation is invalid: {id}."
            ))
        })?;
    let before = parse_file_state(
        object.get("before"),
        "before",
        id,
        Some(max_preimage_bytes),
    )?;
    let after = parse_file_state(object.get("after"), "after", id, None)?;
    validate_checkpoint_invariant(operation, before.exists, after.exists).map_err(|_| {
        let expected = siralos_core::workspace::checkpoint::OperationState::for_operation(operation);
        CheckpointStoreError::Invalid(format!("Checkpoint operation \"{operation_value}\" requires the before/after existence transition {}->{}, but the record declares {}->{}", expected.before_exists, expected.after_exists, before.exists, after.exists))
    })?;
    let preview_value = object
        .get("preview")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint preview is malformed: {id}."
            ))
        })?;
    const PREVIEW_KEYS: [&str; 2] = ["addedLines", "removedLines"];
    if preview_value.len() != PREVIEW_KEYS.len()
        || PREVIEW_KEYS.iter().any(|key| !preview_value.contains_key(*key))
    {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint preview carries unexpected fields: {id}."
        )));
    }
    let added_lines = required_u64(preview_value, "addedLines")?;
    let removed_lines = required_u64(preview_value, "removedLines")?;
    let checkpoint = FileCheckpoint {
        version: CHECKPOINT_VERSION,
        id: record_id,
        workspace_fingerprint: record_fingerprint,
        relative_path,
        operation,
        tool_name,
        created_at,
        state,
        before,
        after,
        preview: CheckpointPreview { added_lines, removed_lines },
    };
    Ok(LoadedMetadata { checkpoint, metadata_bytes: raw.len() as u64 })
}

fn required_string(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<String, CheckpointStoreError> {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint metadata is malformed ({key})."
            ))
        })
}

fn required_u64(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<u64, CheckpointStoreError> {
    object.get(key).and_then(serde_json::Value::as_u64).ok_or_else(|| {
        CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata is malformed ({key})."
        ))
    })
}

fn parse_file_state(
    value: Option<&serde_json::Value>,
    label: &str,
    id: &str,
    max_preimage_bytes: Option<u64>,
) -> Result<CheckpointFileState, CheckpointStoreError> {
    let object =
        value.and_then(serde_json::Value::as_object).ok_or_else(|| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint {label} is malformed: {id}."
            ))
        })?;
    const KEYS: [&str; 3] = ["exists", "sha256", "byteLength"];
    if object.len() != KEYS.len()
        || KEYS.iter().any(|key| !object.contains_key(*key))
    {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint {label} carries unexpected fields: {id}."
        )));
    }
    let exists = required_bool(object, "exists")?;
    if !exists {
        let sha256 = object.get("sha256").and_then(serde_json::Value::as_str);
        let byte_length =
            object.get("byteLength").and_then(serde_json::Value::as_u64);
        if sha256.is_some() || byte_length.is_some() {
            return Err(CheckpointStoreError::Invalid(format!(
                "Checkpoint {label} carries a hash or byte length for a state that does not exist: {id}."
            )));
        }
        return Ok(CheckpointFileState {
            exists: false,
            sha256: None,
            byte_length: None,
        });
    }
    let sha256 = required_string(object, "sha256")?;
    if !is_sha256_hex(&sha256) {
        return Err(CheckpointStoreError::Invalid(format!(
            "Checkpoint {label} hash is invalid: {id}."
        )));
    }
    let byte_length = required_u64(object, "byteLength")?;
    if let Some(maximum) = max_preimage_bytes {
        if byte_length > maximum {
            return Err(CheckpointStoreError::Invalid(format!(
                "Checkpoint {label} byte length exceeds the configured maximum: {id}."
            )));
        }
    }
    Ok(CheckpointFileState {
        exists: true,
        sha256: Some(sha256),
        byte_length: Some(byte_length),
    })
}

fn required_bool(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<bool, CheckpointStoreError> {
    object.get(key).and_then(serde_json::Value::as_bool).ok_or_else(|| {
        CheckpointStoreError::Invalid(format!(
            "Checkpoint metadata is malformed ({key})."
        ))
    })
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
impl CheckpointStore {
    /// The workspace fingerprint this store validates records against.
    pub fn workspace_fingerprint(&self) -> &str {
        &self.workspace_fingerprint
    }

    /// Canonical workspace root (host-only absolute path).
    pub(crate) fn workspace_root_path(&self) -> &Path {
        &self.workspace_root
    }

    /// Directory holding this workspace's checkpoint records.
    pub(crate) fn fingerprint_directory(&self) -> PathBuf {
        self.checkpoint_root.join(&self.workspace_fingerprint)
    }

    /// Maximum before-state bytes retained per checkpoint.
    pub(crate) fn max_preimage_bytes_limit(&self) -> u64 {
        self.max_preimage_bytes
    }

    /// Maximum checkpoint records retained per workspace.
    pub(crate) fn max_checkpoints_limit(&self) -> usize {
        self.max_checkpoints
    }

    /// Maximum logical store bytes: every retained record may carry up
    /// to one full metadata document plus one full preimage.
    pub(crate) fn max_store_bytes(&self) -> u64 {
        self.max_checkpoints as u64
            * (MAX_METADATA_BYTES + self.max_preimage_bytes)
    }

    /// Directory of one checkpoint id (id-validated first).
    pub fn checkpoint_directory(
        &self,
        id: &str,
    ) -> Result<PathBuf, CheckpointStoreError> {
        if !is_valid_checkpoint_id(id) {
            return Err(CheckpointStoreError::InvalidId(id.to_owned()));
        }
        Ok(self.checkpoint_root.join(&self.workspace_fingerprint).join(id))
    }

    /// Load and fully validate one checkpoint's metadata.
    pub fn load_metadata(
        &self,
        id: &str,
    ) -> Result<LoadedMetadata, CheckpointStoreError> {
        let directory = self.checkpoint_directory(id)?;
        validate_checkpoint_directory(&directory)?;
        let metadata_path = directory.join("metadata.json");
        let metadata = match std::fs::symlink_metadata(&metadata_path) {
            Ok(metadata) => metadata,
            Err(_) => {
                return Err(CheckpointStoreError::Invalid(format!(
                    "Checkpoint metadata is missing or a symbolic link: {id}."
                )));
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(CheckpointStoreError::Invalid(format!(
                "Checkpoint metadata is missing or a symbolic link: {id}."
            )));
        }
        if metadata.len() > MAX_METADATA_BYTES {
            return Err(CheckpointStoreError::Invalid(format!(
                "Checkpoint metadata is oversized: {id}."
            )));
        }
        let bytes = match read_complete_file_bounded(
            &metadata_path,
            MAX_METADATA_BYTES as usize,
        ) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err(CheckpointStoreError::Invalid(format!(
                    "Checkpoint metadata is oversized: {id}."
                )));
            }
            BoundedFileRead::NotReadable => {
                return Err(CheckpointStoreError::Invalid(format!(
                    "Checkpoint metadata is missing or a symbolic link: {id}."
                )));
            }
            BoundedFileRead::IoError(_error) => {
                return Err(CheckpointStoreError::Invalid(format!(
                    "Checkpoint metadata cannot be read: {id}."
                )));
            }
        };
        let raw = String::from_utf8(bytes).map_err(|_| {
            CheckpointStoreError::Invalid(format!(
                "Checkpoint metadata is not valid UTF-8: {id}."
            ))
        })?;
        parse_metadata(
            &raw,
            id,
            &self.workspace_fingerprint,
            self.max_preimage_bytes,
        )
    }

    /// Get one checkpoint, or `None` when unknown or invalid (the
    /// reference `get()` returns null for every load failure).
    pub fn get(&self, id: &str) -> Option<FileCheckpoint> {
        self.load_metadata(id).ok().map(|loaded| loaded.checkpoint)
    }

    /// List checkpoints with the reference semantics: directory names
    /// starting with `cp_` are loaded (invalid records skipped), states
    /// filtered, then sorted by `createdAt` descending; the enumeration
    /// is capped and the result bounded by `limit`.
    pub fn list(
        &self,
        states: Option<&[CheckpointState]>,
        limit: Option<usize>,
    ) -> Vec<FileCheckpoint> {
        let fingerprint_directory =
            self.checkpoint_root.join(&self.workspace_fingerprint);
        let mut names: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&fingerprint_directory) {
            for entry in entries.flatten() {
                if names.len() > self.max_checkpoints {
                    break;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.starts_with("cp_") {
                    let path = entry.path();
                    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                        continue;
                    }
                    names.push(name);
                }
            }
        }
        let mut checkpoints: Vec<FileCheckpoint> = Vec::new();
        for name in names {
            if let Ok(loaded) = self.load_metadata(&name) {
                checkpoints.push(loaded.checkpoint);
            }
        }
        if let Some(states) = states {
            checkpoints
                .retain(|checkpoint| states.contains(&checkpoint.state));
        }
        checkpoints.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        if let Some(limit) = limit {
            checkpoints.truncate(limit);
        }
        checkpoints
    }

    /// Write one checkpoint's metadata atomically (temp file + rename,
    /// restrictive permissions where supported).
    pub fn write_metadata(
        &self,
        checkpoint: &FileCheckpoint,
    ) -> Result<(), CheckpointStoreError> {
        let serialized =
            serde_json::to_string_pretty(&serialize_checkpoint(checkpoint))
                .map_err(|_error| {
                    CheckpointStoreError::WriteFailed(
                        "Checkpoint metadata cannot be serialized".to_owned(),
                    )
                })?;
        self.write_metadata_serialized(checkpoint, &serialized)
    }

    /// Write exact serialized metadata bytes atomically.
    pub fn write_metadata_serialized(
        &self,
        checkpoint: &FileCheckpoint,
        serialized: &str,
    ) -> Result<(), CheckpointStoreError> {
        let parsed = parse_metadata(
            serialized,
            &checkpoint.id,
            &self.workspace_fingerprint,
            self.max_preimage_bytes,
        )?;
        if &parsed.checkpoint != checkpoint {
            return Err(CheckpointStoreError::WriteFailed(
                "Checkpoint metadata does not match the supplied record"
                    .to_owned(),
            ));
        }
        let directory = self.checkpoint_directory(&checkpoint.id)?;
        validate_checkpoint_directory(&directory).map_err(|_| {
            CheckpointStoreError::WriteFailed(format!(
                "Checkpoint directory is unavailable: {}.",
                checkpoint.id
            ))
        })?;
        let staged = crate::atomic::stage_atomic(
            &directory,
            "metadata.json",
            "metadata.json.tmp",
            serialized.as_bytes(),
            Some(0o600),
        )
        .map_err(|_error| {
            CheckpointStoreError::WriteFailed(
                "Checkpoint metadata cannot be staged".to_owned(),
            )
        })?;
        staged.commit().map_err(|_error| {
            CheckpointStoreError::WriteFailed(
                "Checkpoint metadata cannot be committed".to_owned(),
            )
        })?;
        Ok(())
    }

    /// Transition one checkpoint's state, mirroring the reference
    /// transition table (prepared -> applied/abandoned/conflicted/
    /// uncertain; applied -> uncertain).
    pub fn mark_state(
        &self,
        id: &str,
        state: CheckpointTerminalState,
    ) -> Result<FileCheckpoint, CheckpointStoreError> {
        let loaded = self.load_metadata(id)?;
        let checkpoint = loaded.checkpoint;
        let target = match state {
            CheckpointTerminalState::Abandoned => CheckpointState::Abandoned,
            CheckpointTerminalState::Conflicted => CheckpointState::Conflicted,
            CheckpointTerminalState::Uncertain => CheckpointState::Uncertain,
            CheckpointTerminalState::Applied => CheckpointState::Applied,
        };
        let allowed: &[CheckpointState] = match checkpoint.state {
            CheckpointState::Prepared => &[
                CheckpointState::Applied,
                CheckpointState::Abandoned,
                CheckpointState::Conflicted,
                CheckpointState::Uncertain,
            ],
            CheckpointState::Applied => &[CheckpointState::Uncertain],
            _ => &[],
        };
        if !allowed.contains(&target) {
            return Err(CheckpointStoreError::InvalidTransition {
                id: id.to_owned(),
                from: checkpoint.state,
                to: target,
            });
        }
        let updated = FileCheckpoint { state: target, ..checkpoint };
        self.write_metadata(&updated)?;
        Ok(updated)
    }

    /// Mark a checkpoint undone (prepared or applied).
    pub fn mark_undone(
        &self,
        id: &str,
    ) -> Result<FileCheckpoint, CheckpointStoreError> {
        let loaded = self.load_metadata(id)?;
        let checkpoint = loaded.checkpoint;
        if checkpoint.state != CheckpointState::Prepared
            && checkpoint.state != CheckpointState::Applied
        {
            return Err(CheckpointStoreError::InvalidTransition {
                id: id.to_owned(),
                from: checkpoint.state,
                to: CheckpointState::Undone,
            });
        }
        let updated =
            FileCheckpoint { state: CheckpointState::Undone, ..checkpoint };
        self.write_metadata(&updated)?;
        Ok(updated)
    }
}

/// Reconciliation report counts (reference `ReconciliationReport`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconciliationReport {
    /// Checkpoints inspected and classified.
    pub checked: u64,
    /// Prepared checkpoints whose before-state still holds.
    pub abandoned: u64,
    /// Prepared checkpoints whose after-state now holds.
    pub applied: u64,
    /// Prepared checkpoints where neither state holds.
    pub uncertain: u64,
    /// Applied checkpoints whose file returned to the before-state.
    pub undone_after_restore: u64,
}

/// Startup reconciliation: classify pending checkpoints against the
/// exact current workspace file states and persist the deterministic
/// state transitions (abandoned/applied/uncertain/undone). Never
/// guesses, never mutates the workspace, and a failed transition leaves
/// the checkpoint in its previous state, exactly like the reference.
pub fn reconcile_checkpoints(
    store: &CheckpointStore,
    max_state_bytes: u64,
) -> ReconciliationReport {
    let mut report = ReconciliationReport::default();
    let pending = store.list(
        Some(&[CheckpointState::Prepared, CheckpointState::Applied]),
        None,
    );
    for checkpoint in pending {
        let current = read_workspace_file_state(
            &store.workspace_root,
            &checkpoint.relative_path,
            max_state_bytes,
        );
        match classify_reconciliation(&checkpoint, &current) {
            Some(ReconciliationClass::Abandoned) => {
                report.checked += 1;
                report.abandoned += 1;
                let _ = store.mark_state(
                    &checkpoint.id,
                    CheckpointTerminalState::Abandoned,
                );
            }
            Some(ReconciliationClass::Applied) => {
                report.checked += 1;
                report.applied += 1;
                let _ = store.mark_state(
                    &checkpoint.id,
                    CheckpointTerminalState::Applied,
                );
            }
            Some(ReconciliationClass::Uncertain) => {
                report.checked += 1;
                report.uncertain += 1;
                let _ = store.mark_state(
                    &checkpoint.id,
                    CheckpointTerminalState::Uncertain,
                );
            }
            Some(ReconciliationClass::UndoneAfterRestore) => {
                report.checked += 1;
                report.undone_after_restore += 1;
                let _ = store.mark_undone(&checkpoint.id);
            }
            None => {}
        }
    }
    report
}

/// Read the exact current workspace file state (exists + SHA-256),
/// mirroring `readWorkspaceFileState`: invalid, missing, linked,
/// non-regular, or oversized targets carry `sha256: null`.
///
/// Containment: the record's relative path is lexically validated, then
/// the canonical parent directory must resolve inside the canonical
/// workspace root. A parent symlink/junction/reparse escape fails closed
/// (`exists: true, sha256: null`) exactly like a linked target, so a
/// corrupted or malicious checkpoint record can never cause inspection
/// outside the intended workspace. The leaf is lstat-verified without
/// following and read through the bounded complete-read primitive.
pub fn read_workspace_file_state(
    workspace_root: &Path,
    relative_path: &str,
    max_state_bytes: u64,
) -> WorkspaceFileState {
    if siralos_core::workspace::path::validate_relative_path(relative_path)
        .is_err()
    {
        return WorkspaceFileState { exists: true, sha256: None };
    }
    let canonical_root = match std::fs::canonicalize(workspace_root) {
        Ok(root) => root,
        Err(_) => return WorkspaceFileState { exists: false, sha256: None },
    };
    let (parent, leaf) = match relative_path.rfind('/') {
        Some(index) => (&relative_path[..index], &relative_path[index + 1..]),
        None => (".", relative_path),
    };
    let canonical_parent =
        match std::fs::canonicalize(canonical_root.join(parent)) {
            Ok(parent) => parent,
            Err(_) => {
                return WorkspaceFileState { exists: false, sha256: None };
            }
        };
    if canonical_parent != canonical_root
        && !canonical_parent.starts_with(&canonical_root)
    {
        return WorkspaceFileState { exists: true, sha256: None };
    }
    let absolute = canonical_parent.join(leaf);
    let stats = match std::fs::symlink_metadata(&absolute) {
        Ok(stats) => stats,
        Err(_) => return WorkspaceFileState { exists: false, sha256: None },
    };
    if stats.file_type().is_symlink() || !stats.is_file() {
        return WorkspaceFileState { exists: true, sha256: None };
    }
    if stats.len() > max_state_bytes {
        return WorkspaceFileState { exists: true, sha256: None };
    }
    let bytes = match read_complete_file_bounded(
        &absolute,
        max_state_bytes as usize,
    ) {
        BoundedFileRead::Complete(bytes) => bytes,
        _ => return WorkspaceFileState { exists: true, sha256: None },
    };
    WorkspaceFileState { exists: true, sha256: Some(sha256_hex(&bytes)) }
}

/// Serialize one checkpoint to the exact stored metadata shape
/// (semantic equality with the reference record; key order is
/// canonicalized by the JSON value).
pub(crate) fn serialize_checkpoint(
    checkpoint: &FileCheckpoint,
) -> serde_json::Value {
    let file_state = |state: &CheckpointFileState| {
        serde_json::json!({
            "exists": state.exists,
            "sha256": state.sha256,
            "byteLength": state.byte_length,
        })
    };
    serde_json::json!({
        "version": checkpoint.version,
        "id": checkpoint.id,
        "workspaceFingerprint": checkpoint.workspace_fingerprint,
        "relativePath": checkpoint.relative_path,
        "operation": checkpoint.operation.as_str(),
        "toolName": checkpoint.tool_name,
        "createdAt": checkpoint.created_at,
        "state": checkpoint.state.as_str(),
        "before": file_state(&checkpoint.before),
        "after": file_state(&checkpoint.after),
        "preview": {
            "addedLines": checkpoint.preview.added_lines,
            "removedLines": checkpoint.preview.removed_lines,
        },
    })
}
#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::fingerprint_of;
    use super::{
        ReconciliationReport, is_valid_checkpoint_id, open_checkpoint_store,
        parse_metadata, read_workspace_file_state, reconcile_checkpoints,
        serialize_checkpoint,
    };
    use crate::test_support::unique;
    use siralos_core::workspace::checkpoint::{
        CheckpointFileState, CheckpointOperation, CheckpointPreview,
        CheckpointState, FileCheckpoint, WorkspaceFileState,
    };

    fn scratch(prefix: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn state(
        exists: bool,
        sha256: Option<&str>,
        byte_length: Option<u64>,
    ) -> CheckpointFileState {
        CheckpointFileState {
            exists,
            sha256: sha256.map(str::to_owned),
            byte_length,
        }
    }

    fn checkpoint(
        id: &str,
        fingerprint: &str,
        operation: CheckpointOperation,
        checkpoint_state: CheckpointState,
        created_at: &str,
        before: CheckpointFileState,
        after: CheckpointFileState,
    ) -> FileCheckpoint {
        FileCheckpoint {
            version: 1,
            id: id.to_owned(),
            workspace_fingerprint: fingerprint.to_owned(),
            relative_path: "a.txt".to_owned(),
            operation,
            tool_name: "workspace.edit_file".to_owned(),
            created_at: created_at.to_owned(),
            state: checkpoint_state,
            before,
            after,
            preview: CheckpointPreview { added_lines: 1, removed_lines: 1 },
        }
    }

    #[test]
    fn validates_ids_and_metadata_strictly() {
        assert!(is_valid_checkpoint_id("cp_0123456789abcdef"));
        assert!(!is_valid_checkpoint_id("cp_"));
        assert!(!is_valid_checkpoint_id("cp_abc"));
        assert!(!is_valid_checkpoint_id("other"));
        let raw = r#"{"version":1,"id":"cp_x","workspaceFingerprint":"ws","relativePath":"a.txt","operation":"create","toolName":"t","createdAt":"2024-01-01T00:00:00.000Z","state":"prepared","before":{"exists":false,"sha256":null,"byteLength":null},"after":{"exists":true,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","byteLength":4},"preview":{"addedLines":1,"removedLines":0}}"#;
        let loaded = parse_metadata(raw, "cp_x", "ws", 1024)
            .expect("valid metadata parses");
        assert_eq!(loaded.checkpoint.operation, CheckpointOperation::Create);
        // A create checkpoint with a before-state violates the invariant.
        let invalid = raw.replace(
            "\"before\":{\"exists\":false,\"sha256\":null,\"byteLength\":null}",
            "\"before\":{\"exists\":true,\"sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"byteLength\":4}",
        );
        assert!(parse_metadata(&invalid, "cp_x", "ws", 1024).is_err());
        // A wrong fingerprint fails closed.
        let foreign = raw.replace(
            "\"workspaceFingerprint\":\"ws\"",
            "\"workspaceFingerprint\":\"other\"",
        );
        assert!(parse_metadata(&foreign, "cp_x", "ws", 1024).is_err());
        // Unknown fields are rejected.
        let extra = raw.replace("\"preview\":", "\"extra\":1,\"preview\":");
        assert!(parse_metadata(&extra, "cp_x", "ws", 1024).is_err());
    }

    #[test]
    fn lists_and_gets_with_fail_closed_inspection() {
        let workspace = scratch("siralos-cp-ws");
        let store_root = scratch("siralos-cp-root");
        let store = open_checkpoint_store(&workspace, &store_root)
            .expect("store opens");
        let fingerprint = store.workspace_fingerprint().to_owned();
        let directory = store_root.join(&fingerprint);
        std::fs::create_dir_all(&directory).unwrap();
        let first = checkpoint(
            "cp_0000000001",
            &fingerprint,
            CheckpointOperation::Update,
            CheckpointState::Prepared,
            "2024-01-01T00:00:00.000Z",
            state(
                true,
                Some(
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ),
                Some(4),
            ),
            state(
                true,
                Some(
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                ),
                Some(4),
            ),
        );
        let directory = directory.join("cp_0000000001");
        std::fs::create_dir_all(&directory).unwrap();
        let serialized =
            serde_json::to_string_pretty(&serialize_checkpoint(&first))
                .unwrap();
        std::fs::write(directory.join("metadata.json"), serialized).unwrap();
        assert!(store.get("cp_0000000001").is_some());
        assert!(store.get("cp_missing").is_none());
        let listed = store.list(None, None);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "cp_0000000001");
        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&store_root);
    }

    #[test]
    fn reconciliation_classifies_and_transitions_states() {
        let workspace = scratch("siralos-cp-ws");
        let store_root = scratch("siralos-cp-root");
        let store = open_checkpoint_store(&workspace, &store_root)
            .expect("store opens");
        let fingerprint = store.workspace_fingerprint().to_owned();
        let directory = store_root.join(&fingerprint);
        std::fs::create_dir_all(&directory).unwrap();
        // Workspace file matches the prepared checkpoint's before-state.
        std::fs::write(workspace.join("a.txt"), b"before bytes").unwrap();
        let before_sha = siralos_core::identity::sha256_hex(b"before bytes");
        let after_sha = siralos_core::identity::sha256_hex(b"after bytes");
        let prepared = checkpoint(
            "cp_0000000001",
            &fingerprint,
            CheckpointOperation::Update,
            CheckpointState::Prepared,
            "2024-01-01T00:00:00.000Z",
            state(true, Some(&before_sha), Some(12)),
            state(true, Some(&after_sha), Some(11)),
        );
        let dir = directory.join("cp_0000000001");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("metadata.json"),
            serde_json::to_string_pretty(&serialize_checkpoint(&prepared))
                .unwrap(),
        )
        .unwrap();
        let report = reconcile_checkpoints(&store, 1024 * 1024);
        assert_eq!(
            report,
            ReconciliationReport {
                checked: 1,
                abandoned: 1,
                ..Default::default()
            },
        );
        let after = store.get("cp_0000000001").expect("checkpoint exists");
        assert_eq!(after.state, CheckpointState::Abandoned);
        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&store_root);
    }

    #[test]
    fn workspace_file_state_fails_closed_on_parent_link_escape() {
        // A malicious checkpoint record whose relative path resolves
        // through a workspace symlink/junction to an outside directory
        // must never cause inspection outside the workspace: the state
        // is the same fail-closed "linked" disposition, never the
        // outside file's bytes or hash.
        let workspace = scratch("siralos-cp-esc-ws");
        let outside = scratch("siralos-cp-esc-outside");
        std::fs::write(outside.join("secret.txt"), b"outside secret").unwrap();
        std::fs::create_dir_all(workspace.join("real")).unwrap();
        std::fs::write(workspace.join("real/inner.txt"), b"inside").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, workspace.join("link"))
                .expect("create directory symlink");
        }
        let escape =
            read_workspace_file_state(&workspace, "link/secret.txt", 1024);
        if std::fs::symlink_metadata(workspace.join("link")).is_ok() {
            // The link exists: the escape must fail closed.
            assert_eq!(
                escape,
                WorkspaceFileState { exists: true, sha256: None },
                "a parent link escape must never read outside the workspace",
            );
        } else {
            // The host cannot create the link: the path is unresolvable.
            assert_eq!(
                escape,
                WorkspaceFileState { exists: false, sha256: None },
            );
        }
        // In-workspace paths still read exactly.
        let inner =
            read_workspace_file_state(&workspace, "real/inner.txt", 1024);
        assert_eq!(
            inner,
            WorkspaceFileState {
                exists: true,
                sha256: Some(siralos_core::identity::sha256_hex(b"inside")),
            },
        );
        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn workspace_file_state_reads_are_exact() {
        let workspace = scratch("siralos-cp-ws");
        std::fs::write(workspace.join("a.txt"), b"hello").unwrap();
        let sha = siralos_core::identity::sha256_hex(b"hello");
        assert_eq!(
            read_workspace_file_state(&workspace, "a.txt", 1024),
            WorkspaceFileState { exists: true, sha256: Some(sha) },
        );
        assert_eq!(
            read_workspace_file_state(&workspace, "missing.txt", 1024),
            WorkspaceFileState { exists: false, sha256: None },
        );
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[cfg(windows)]
    fn is_lower_hex_fingerprint(value: &str) -> bool {
        value.len() == 64
            && value.bytes().all(|byte| {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            })
    }

    #[cfg(windows)]
    fn lone_surrogate_path(surrogate: u16) -> std::path::PathBuf {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let mut units: Vec<u16> = "C:/siralos-lone-".encode_utf16().collect();
        units.push(surrogate);
        std::path::PathBuf::from(OsString::from_wide(&units))
    }

    #[cfg(windows)]
    #[test]
    fn windows_non_unicode_fingerprint_separates_lossy_collisions() {
        use siralos_core::identity::sha256_hex;
        use std::os::windows::ffi::OsStrExt;

        let first = lone_surrogate_path(0xD800);
        let second = lone_surrogate_path(0xD801);
        assert!(first.as_os_str().to_str().is_none());
        assert!(second.as_os_str().to_str().is_none());
        let lossy_first = first.as_os_str().to_string_lossy();
        let lossy_second = second.as_os_str().to_string_lossy();
        assert_eq!(lossy_first, lossy_second);
        let legacy_first = sha256_hex(lossy_first.as_bytes());
        let legacy_second = sha256_hex(lossy_second.as_bytes());
        assert_eq!(legacy_first, legacy_second);

        let first_fingerprint = fingerprint_of(&first);
        let second_fingerprint = fingerprint_of(&second);
        assert_eq!(first_fingerprint, fingerprint_of(&first));
        assert_eq!(second_fingerprint, fingerprint_of(&second));
        assert_ne!(first_fingerprint, second_fingerprint);
        assert_ne!(first_fingerprint, legacy_first);
        assert_ne!(second_fingerprint, legacy_second);
        for fingerprint in [&first_fingerprint, &second_fingerprint] {
            assert!(is_lower_hex_fingerprint(fingerprint));
        }

        let mut preimage =
            b"siralos.workspace-fingerprint.windows-utf16-v2\0".to_vec();
        for unit in first.as_os_str().encode_wide() {
            preimage.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(first_fingerprint, sha256_hex(&preimage));
    }

    #[cfg(windows)]
    #[test]
    fn windows_unicode_fingerprint_keeps_the_legacy_text_sha256() {
        use siralos_core::identity::sha256_hex;

        for path in [
            std::path::PathBuf::from("C:/siralos/workspace"),
            std::path::PathBuf::from("C:/siralos-valid-é中文"),
        ] {
            assert!(path.as_os_str().to_str().is_some());
            let lossy = path.as_os_str().to_string_lossy();
            assert_eq!(
                lossy.as_bytes(),
                path.as_os_str().to_str().unwrap().as_bytes()
            );
            assert_eq!(fingerprint_of(&path), sha256_hex(lossy.as_bytes()));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_lone_surrogate_workspaces_open_distinct_stores() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let base = scratch("siralos-cp-lone-ws");
        let name = |surrogate: u16| -> OsString {
            let mut units: Vec<u16> = "ws-".encode_utf16().collect();
            units.push(surrogate);
            OsString::from_wide(&units)
        };
        let first_workspace = base.join(name(0xD800));
        let second_workspace = base.join(name(0xD801));
        if std::fs::create_dir(&first_workspace).is_err()
            || std::fs::create_dir(&second_workspace).is_err()
        {
            eprintln!(
                "skipping: filesystem refuses lone-surrogate directory names"
            );
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let store_root = scratch("siralos-cp-lone-root");
        let first_store = open_checkpoint_store(&first_workspace, &store_root)
            .expect("first checkpoint store opens");
        let second_store =
            open_checkpoint_store(&second_workspace, &store_root)
                .expect("second checkpoint store opens");
        assert_ne!(
            first_store.workspace_fingerprint(),
            second_store.workspace_fingerprint()
        );
        for store in [&first_store, &second_store] {
            assert!(is_lower_hex_fingerprint(store.workspace_fingerprint()));
        }
        assert_eq!(
            first_store.workspace_fingerprint(),
            fingerprint_of(
                &std::fs::canonicalize(&first_workspace)
                    .expect("first workspace canonicalizes")
            )
        );
        assert_eq!(
            second_store.workspace_fingerprint(),
            fingerprint_of(
                &std::fs::canonicalize(&second_workspace)
                    .expect("second workspace canonicalizes")
            )
        );
        let checkpoint_id = "cp_0123456789abcdef";
        let first_checkpoint_directory = first_store
            .checkpoint_directory(checkpoint_id)
            .expect("valid checkpoint id");
        let second_checkpoint_directory = second_store
            .checkpoint_directory(checkpoint_id)
            .expect("valid checkpoint id");
        assert_ne!(first_checkpoint_directory, second_checkpoint_directory);
        for directory in
            [&first_checkpoint_directory, &second_checkpoint_directory]
        {
            std::fs::create_dir_all(directory)
                .expect("checkpoint directory can be created");
            assert!(directory.is_dir());
        }

        let authority = "a".repeat(64);
        let route = "b".repeat(64);
        let first_threads = crate::threads::ThreadStore::open(
            &store_root,
            &first_workspace,
            &authority,
            &route,
        )
        .expect("first thread store opens");
        let second_threads = crate::threads::ThreadStore::open(
            &store_root,
            &second_workspace,
            &authority,
            &route,
        )
        .expect("second thread store opens");
        assert_eq!(
            first_threads.workspace_fingerprint(),
            first_store.workspace_fingerprint()
        );
        assert_eq!(
            second_threads.workspace_fingerprint(),
            second_store.workspace_fingerprint()
        );
        assert_ne!(
            first_threads.authority_directory(),
            second_threads.authority_directory()
        );

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&store_root);
    }
}
