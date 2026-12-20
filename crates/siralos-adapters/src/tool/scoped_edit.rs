//! Scoped per-path edit preparation and installation over retained handles.
//!
//! This module prepares one exact substring replacement in one exact
//! workspace file, holds the object and its parent open, and returns a
//! PreparedAction the Host could bind into a one-time approval. Execute then
//! installs the prepared replacement through the retained handles, records a
//! checkpoint before displacement, and disposes only the two temporary names
//! the Host itself created and held. [`ScopedEditTool`] exposes this route as
//! the scoped session's `edit` tool: it prepares one approval-bound action per
//! call and never executes outside the prepared approval path.
//!
//! The preparation order is the security order:
//!
//! 1. validate the request (path, string sizes, non-empty old string);
//! 2. require the read policy and the edit grant to allow the requested path,
//!    and refuse excluded directories and protected paths, all before any
//!    file is opened;
//! 3. walk the parent components one no-follow open at a time, each verified
//!    through the handle that produced it, and hold the leaf with
//!    GENERIC_READ | DELETE and FILE_SHARE_READ only;
//! 4. derive the workspace-relative name and the file identity from the held
//!    handles and require the name to equal the request;
//! 5. read the bounded preimage from the held handle, require the old string
//!    to occur exactly once, and compute the after bytes;
//! 6. build the preview and the canonical binding.
//!
//! The installation order is:
//!
//! 1. stage the approved after bytes under a new sibling name through the
//!    retained parent (exclusive create, no replace, sync, bounded readback);
//! 2. prove the filesystem can publish the exclusive hard link before any
//!    checkpoint or displacement, and refuse with a typed code if it cannot;
//! 3. create the prepared checkpoint with the held preimage;
//! 4. move the held original to its unique sibling quarantine name (no
//!    replace);
//! 5. hard-link the staged object to the original leaf (exclusive, no
//!    replace);
//! 6. verify the published identity and bytes against the staged object and
//!    the approved after digest, verify the quarantined original against the
//!    held identity and preimage, then mark the checkpoint Applied;
//! 7. mark the held staged and quarantined handles for disposition so both
//!    temporary names disappear when the handles close. A cleanup failure is a
//!    typed outcome that says the edit landed and the temporary names remain;
//!    it never rolls back the verified edit. A failure before publish never
//!    dispositions the quarantined original and restores it when possible.
//!
//! The hold is the authority: while the preparation lives no other opener can
//! obtain write or delete access to the held object, and Windows refuses a
//! rename of the held leaf or of a parent directory that contains it, so the
//! prepared name cannot be pointed at another file. Dropping the value
//! releases every handle; that is the only way the hold ends, and no path
//! here leaks it. Recheck is the backstop for the state the hold is meant to
//! prevent: it re-derives the leaf through the retained parent handle,
//! compares the identity with the held one, and re-applies both policies, so
//! a name that no longer resolves to the prepared object refuses instead of
//! installing onto another file.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::Dir;
use cap_std::fs::OpenOptions as CapOpenOptions;
use cap_std::fs::OpenOptionsExt as CapOpenOptionsExt;

use serde_json::{Value, json};
use siralos_core::identity::sha256_hex;
use siralos_core::provider::ToolDefinition;
use siralos_core::provider::{CancellationSignal, ToolExecutionResult};
use siralos_core::tool::permission::{
    PathGrant, PermissionDecision, ReadPolicy,
};
use siralos_core::tool::{
    ApprovalPreparation, ApprovalPreview, CapabilityId,
    MAX_APPROVAL_PREVIEW_LINE_CHARS, PreparedAction, Tool,
};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::checkpoint::{
    CheckpointFileState, CheckpointOperation, CheckpointPreview,
    CheckpointTerminalState,
};
use siralos_core::workspace::path::WorkspaceRelativePath;
use winx::file::{AccessMode, ShareMode};

use crate::workspace::checkpoint::{CheckpointStore, fingerprint_of};
use crate::workspace::checkpoint_lifecycle::{
    CheckpointCreation, create_checkpoint,
};
use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES,
    is_case_insensitive_platform, is_link_or_reparse,
    is_model_protected_workspace_path, read_complete_bounded,
};
use crate::workspace::handle_mutation::{
    HandleMutationError, link_exclusive, mark_for_disposition,
    rename_to_quarantine,
};
use crate::workspace::handle_read::handle_relative_name;
use crate::workspace::list::excluded_component;
use crate::workspace::root::{WorkspaceRootError, resolve_workspace_root};

/// The typed code carried when cleanup after a verified edit fails.
///
/// The edit landed and its checkpoint is Applied; only the two temporary
/// names remain. The value is reported as a successful edit with this code,
/// never as an edit failure and never with a path.
pub const SCOPED_EDIT_CLEANUP_FAILED: &str = "scoped_edit_cleanup_failed";

/// The typed code carried when the target filesystem cannot publish the
/// absence-preserving hard link.
pub const SCOPED_EDIT_HARD_LINK_UNSUPPORTED: &str =
    "scoped_edit_hard_link_unsupported";

const SCOPED_EDIT_CHECKPOINT_FAILED: &str = "scoped_edit_checkpoint_failed";
const SCOPED_EDIT_STAGE_FAILED: &str = "scoped_edit_stage_failed";
const SCOPED_EDIT_QUARANTINE_FAILED: &str = "scoped_edit_quarantine_failed";
const SCOPED_EDIT_LINK_FAILED: &str = "scoped_edit_link_failed";
const SCOPED_EDIT_VERIFY_FAILED: &str = "scoped_edit_verify_failed";
const SCOPED_EDIT_CHECKPOINT_FINALIZE_FAILED: &str =
    "scoped_edit_checkpoint_finalize_failed";

/// One scoped edit request: an exact substring replacement in one file.
#[derive(Debug, Clone, Copy)]
pub struct ScopedEditInput<'a> {
    /// Workspace-relative path of the exact file to edit.
    pub path: &'a str,
    /// Exact substring that must occur exactly once in the current content.
    pub old_string: &'a str,
    /// Exact replacement text.
    pub new_string: &'a str,
}

/// The identity the preparation holds: volume serial and file index.
///
/// Both halves come from the held handle, so the binding can never describe a
/// pathname. The pair is stable for as long as the object exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    volume: u64,
    index: u64,
}

/// One prepared, unexecuted scoped edit of one exact file.
///
/// The value owns the retained workspace handle, the retained parent handle,
/// and the held original file. Dropping it releases all three; there is no
/// other release path. The binding is computed once, at preparation, and is
/// stable for the value's lifetime.
pub struct PreparedScopedEdit {
    workspace: Dir,
    parent: Dir,
    original: File,
    relative: String,
    leaf: String,
    identity: FileIdentity,
    preimage: Vec<u8>,
    after_bytes: Vec<u8>,
    after_sha256: String,
    store: CheckpointStore,
    staged_leaf: String,
    quarantine_leaf: String,
    checkpoint_preview: CheckpointPreview,
    read_policy: ReadPolicy,
    grant: PathGrant,
    preview: ApprovalPreview,
    binding: String,
}

impl PreparedScopedEdit {
    /// Prepare one scoped edit, or refuse it without changing anything.
    ///
    /// The workspace argument is the directory handle the Host opened for the
    /// canonical workspace root; the read policy and the edit grant are
    /// re-applied to the requested path before anything is opened and to the
    /// derived name after the walk. Both policies fold case under the
    /// platform policy.
    ///
    /// Errors
    ///
    /// The typed ToolExecutionResult the caller reports: InvalidInput for an
    /// empty or oversized string, Denied for a path, exclusion, protection,
    /// read-policy, or grant refusal, Conflict for a stale or ambiguous match
    /// or a name that no longer equals the request, and Failed for an
    /// unreadable or oversized target. No refusal creates a checkpoint,
    /// changes a byte, or retains a handle.
    pub fn prepare(
        workspace: &Dir,
        input: ScopedEditInput<'_>,
        read_policy: &ReadPolicy,
        grant: &PathGrant,
        store: CheckpointStore,
    ) -> Result<Self, ToolExecutionResult> {
        let fold = is_case_insensitive_platform();
        let requested =
            WorkspaceRelativePath::parse(input.path).map_err(|rejection| {
                ToolExecutionResult::Denied { message: rejection.to_string() }
            })?;
        if input.old_string.is_empty() {
            return Err(ToolExecutionResult::InvalidInput {
                message: "oldString must not be empty.".to_owned(),
            });
        }
        for (key, value) in
            [("oldString", input.old_string), ("newString", input.new_string)]
        {
            if value.len() > WORKSPACE_LIMITS.max_replacement_text_bytes {
                return Err(ToolExecutionResult::InvalidInput {
                    message: format!(
                        "{key} is too large ({} bytes; limit {}).",
                        value.len(),
                        WORKSPACE_LIMITS.max_replacement_text_bytes
                    ),
                });
            }
        }
        // Both grants and both path classifiers run before any open, so a
        // refused target is never touched.
        if let Some(refusal) =
            refusal_for(&requested, read_policy, grant, fold)
        {
            return Err(refusal);
        }
        let components = requested.components();
        let Some((leaf, directories)) = components.split_last() else {
            return Err(ToolExecutionResult::Denied {
                message: "Path is empty.".to_owned(),
            });
        };
        let parent = walk_parents(workspace, directories)?;
        let mut original = hold_leaf(&parent, leaf)?;
        let metadata =
            original.metadata().map_err(|_| ToolExecutionResult::Failed {
                message: "Cannot inspect the held file.".to_owned(),
            })?;
        if is_link_or_reparse(&metadata) {
            return Err(ToolExecutionResult::Denied {
                message: "Path crosses a link or reparse point.".to_owned(),
            });
        }
        if !metadata.is_file() {
            return Err(ToolExecutionResult::Failed {
                message: "Target is not a regular file.".to_owned(),
            });
        }
        let declared_length = metadata.len();
        // Identity and name come from the handles that hold the object, never
        // from a second pathname resolution.
        let identity = identity_of(&original).ok_or_else(|| {
            ToolExecutionResult::Failed {
                message: "Cannot read the held file identity.".to_owned(),
            }
        })?;
        let Some(derived) = handle_relative_name(workspace, &original) else {
            return Err(ToolExecutionResult::Conflict {
                message: "The target name cannot be verified.".to_owned(),
            });
        };
        if derived.components() != components {
            return Err(ToolExecutionResult::Conflict {
                message:
                    "The target path changed while the edit was prepared."
                        .to_owned(),
            });
        }
        // The verified name is gated again: the name the handles proved is
        // the name every policy has to allow.
        if let Some(refusal) = refusal_for(&derived, read_policy, grant, fold)
        {
            return Err(refusal);
        }
        let limit = WORKSPACE_LIMITS.max_text_file_size_bytes;
        let before_bytes = match read_complete_bounded(&mut original, limit) {
            Ok(BoundedReadOutcome::Complete(bytes)) => bytes,
            Ok(BoundedReadOutcome::TooLarge) => {
                return Err(ToolExecutionResult::Failed {
                    message: format!(
                        "File is too large ({declared_length} bytes; limit {limit})."
                    ),
                });
            }
            Err(_) => {
                return Err(ToolExecutionResult::Failed {
                    message: "Cannot read the held file.".to_owned(),
                });
            }
        };
        let before_text = String::from_utf8(before_bytes).map_err(|_| {
            ToolExecutionResult::Failed {
                message: "File is not valid UTF-8 text.".to_owned(),
            }
        })?;
        let matches = before_text.match_indices(input.old_string).count();
        if matches != 1 {
            return Err(ToolExecutionResult::Conflict {
                message: if matches == 0 {
                    "The old string does not occur in the current file content."
                        .to_owned()
                } else {
                    format!(
                        "The old string is ambiguous ({matches} occurrences); exactly one is required."
                    )
                },
            });
        }
        let after_text =
            before_text.replacen(input.old_string, input.new_string, 1);
        let after_bytes = after_text.into_bytes();
        let before_length = before_text.len();
        let before_sha256 = sha256_hex(before_text.as_bytes());
        let after_length = after_bytes.len();
        let after_sha256 = sha256_hex(&after_bytes);
        let fields = BindingFields {
            path: derived.as_str(),
            identity,
            before_sha256: &before_sha256,
            before_length,
            after_sha256: &after_sha256,
            after_length,
        };
        let preview = build_preview(&fields);
        let binding = canonical_binding(&fields);
        let nonce = scoped_edit_nonce();
        let staged_leaf = format!("staged-{}-{nonce}.tmp", std::process::id());
        let quarantine_leaf =
            format!("quarantine-{}-{nonce}.tmp", std::process::id());
        let checkpoint_preview = CheckpointPreview {
            added_lines: count_lines(input.new_string),
            removed_lines: count_lines(input.old_string),
        };
        let leaf = derived
            .components()
            .last()
            .map_or_else(String::new, |leaf| (*leaf).to_owned());
        Ok(Self {
            workspace: workspace.try_clone().map_err(|_| {
                ToolExecutionResult::Failed {
                    message: "Cannot retain the workspace handle.".to_owned(),
                }
            })?,
            parent,
            original,
            relative: derived.as_str().to_owned(),
            leaf,
            identity,
            preimage: before_text.into_bytes(),
            after_bytes,
            after_sha256,
            store,
            staged_leaf,
            quarantine_leaf,
            checkpoint_preview,
            read_policy: read_policy.clone(),
            grant: grant.clone(),
            preview,
            binding,
        })
    }

    /// The verified workspace-relative name this preparation binds.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.relative
    }

    /// The exact after bytes the install step publishes.
    #[must_use]
    pub fn after_bytes(&self) -> &[u8] {
        &self.after_bytes
    }
}

/// The scoped session's `edit` Tool.
///
/// Every proposal is prepared before approval: the exact held file, the
/// requested path, both content digests, and the checkpoint store are bound
/// into one [`PreparedScopedEdit`]. Ungranted, read-denied, excluded, and
/// protected paths are refused during preparation, before any open or review
/// request. The legacy direct execution route is refused; only the Host-owned
/// prepared action can install an edit.
pub struct ScopedEditTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    workspace: Dir,
    read_policy: ReadPolicy,
    grant: PathGrant,
    store: CheckpointStore,
}

impl ScopedEditTool {
    /// Construct the scoped edit tool over a canonicalized workspace root.
    ///
    /// The checkpoint store must be bound to the same workspace; a store from
    /// another workspace is refused before any tool can be registered.
    pub fn new(
        root: &Path,
        read_policy: ReadPolicy,
        grant: PathGrant,
        store: CheckpointStore,
    ) -> Result<Self, WorkspaceRootError> {
        let canonical = resolve_workspace_root(root)?;
        if fingerprint_of(&canonical) != store.workspace_fingerprint() {
            return Err(WorkspaceRootError::StoreBindingMismatch);
        }
        let workspace =
            Dir::open_ambient_dir(&canonical, cap_std::ambient_authority())
                .map_err(|_| {
                    WorkspaceRootError::NotAccessible(
                        "workspace handle cannot be opened".to_owned(),
                    )
                })?;
        Ok(Self {
            definition: ToolDefinition {
                name: "edit".to_owned(),
                description:
                    "Replace one exact substring occurrence in one exact file granted for this scoped run. The file must be granted for Edit and allowed by the Read scope. The old string must occur exactly once; ambiguous or stale matches refuse. Requires a one-time host approval for the exact prepared change; the edit is checkpointed before it applies."
                        .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Granted file path relative to the workspace root."
                        },
                        "oldString": {
                            "type": "string",
                            "description": "Exact substring to replace. Must occur exactly once."
                        },
                        "newString": {
                            "type": "string",
                            "description": "Exact replacement text."
                        }
                    },
                    "required": ["path", "oldString", "newString"],
                    "additionalProperties": false
                }),
            },
            capability: CapabilityId::parse("workspace.write")
                .expect("workspace.write is a valid capability id"),
            workspace,
            read_policy,
            grant,
            store,
        })
    }
}

impl Tool for ScopedEditTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn requires_approval(&self) -> bool {
        true
    }

    /// Prepare the exact approved action for this call.
    ///
    /// Invalid input, ungranted or read-denied paths, protected or excluded
    /// paths, stale or ambiguous matches, and cancellation are all refused
    /// before any approval request or execution. A success binds the held
    /// file and the two content digests into the prepared value; the Host
    /// reviews that value's own preview and executes only that value.
    fn prepare_approval(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ApprovalPreparation {
        let path = match required_scoped_string(input, "path") {
            Ok(value) => value,
            Err(reason) => return ApprovalPreparation::Refused(reason),
        };
        let old_string = match required_scoped_string(input, "oldString") {
            Ok(value) => value,
            Err(reason) => return ApprovalPreparation::Refused(reason),
        };
        let new_string = match required_scoped_string(input, "newString") {
            Ok(value) => value,
            Err(reason) => return ApprovalPreparation::Refused(reason),
        };
        if cancellation.is_cancelled() {
            return ApprovalPreparation::Refused(
                "The scoped edit was cancelled before preparation.".to_owned(),
            );
        }
        let workspace = match self.workspace.try_clone() {
            Ok(workspace) => workspace,
            Err(_) => {
                return ApprovalPreparation::Refused(
                    "The workspace handle cannot be retained.".to_owned(),
                );
            }
        };
        match PreparedScopedEdit::prepare(
            &workspace,
            ScopedEditInput { path, old_string, new_string },
            &self.read_policy,
            &self.grant,
            self.store.clone(),
        ) {
            Ok(prepared) => ApprovalPreparation::Prepared(Box::new(prepared)),
            Err(refusal) => {
                ApprovalPreparation::Refused(refusal.message().to_owned())
            }
        }
    }

    /// The scoped edit is reachable only through its prepared approval route;
    /// a direct call is refused without touching any file.
    fn execute(
        &self,
        _input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        ToolExecutionResult::Denied {
            message: "The scoped edit requires its prepared approval route."
                .to_owned(),
        }
    }
}

/// One required string field from a scoped edit proposal.
fn required_scoped_string<'a>(
    input: &'a Value,
    key: &str,
) -> Result<&'a str, String> {
    let object = input
        .as_object()
        .ok_or_else(|| "Input must be an object.".to_owned())?;
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.as_str()),
        Some(_) => Err(format!("{key} must be a string.")),
        None => Err(format!("{key} is required.")),
    }
}

impl PreparedAction for PreparedScopedEdit {
    fn preview(&self) -> ApprovalPreview {
        self.preview.clone()
    }

    fn binding(&self) -> String {
        self.binding.clone()
    }

    /// Re-verify everything the preparation depended on.
    ///
    /// The recorded name is gated again through both policies and the
    /// protected-path refusal, then the leaf is re-opened through the
    /// retained parent handle and its identity and derived name are compared
    /// with the prepared ones. A name that no longer resolves inside the
    /// workspace, or that resolves to a different object, refuses with a
    /// bounded reason.
    fn recheck(&self) -> Result<(), String> {
        let fold = is_case_insensitive_platform();
        let relative =
            WorkspaceRelativePath::parse(&self.relative).map_err(|_| {
                "The prepared edit target is not a valid path.".to_owned()
            })?;
        let gate = |path: &WorkspaceRelativePath| {
            refusal_for(path, &self.read_policy, &self.grant, fold)
                .map(|refusal| refusal.message().to_owned())
        };
        if let Some(reason) = gate(&relative) {
            return Err(reason);
        }
        let Some(leaf) = relative.components().last().copied() else {
            return Err(
                "The prepared edit target has no leaf name.".to_owned()
            );
        };
        let reopened = reopen_leaf(&self.parent, leaf)?;
        let metadata = reopened.metadata().map_err(|_| {
            "The prepared target can no longer be inspected.".to_owned()
        })?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(
                "The prepared target is no longer a regular file.".to_owned()
            );
        }
        // The hold itself must still describe the prepared object, and the
        // leaf re-opened through the retained parent must be that same
        // object. Either mismatch refuses.
        if identity_of(&self.original) != Some(self.identity)
            || identity_of(&reopened) != Some(self.identity)
        {
            return Err("The prepared target is no longer the prepared file."
                .to_owned());
        }
        let derived = handle_relative_name(&self.workspace, &reopened)
            .ok_or_else(|| {
                "The prepared target no longer resolves inside the workspace."
                    .to_owned()
            })?;
        if derived != relative {
            return Err(
                "The prepared target no longer carries the prepared name."
                    .to_owned(),
            );
        }
        if let Some(reason) = gate(&derived) {
            return Err(reason);
        }
        Ok(())
    }

    /// Install the prepared edit through the retained handles.
    ///
    /// Cancellation before the first effect returns Cancelled and changes
    /// nothing. The effect order is the module's installation order: stage,
    /// prove hard-link support before any checkpoint or displacement, create
    /// the checkpoint, quarantine, publish, verify, mark Applied, then dispose
    /// the two Host-held temporary handles. Every refusal carries a fixed
    /// path-free code; a cleanup failure after a verified edit is reported as
    /// a successful edit with `SCOPED_EDIT_CLEANUP_FAILED`, never as an edit
    /// failure and never by rolling the verified edit back.
    fn execute(
        self: Box<Self>,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        execute_scoped_edit(
            self,
            cancellation,
            probe_hard_links,
            link_exclusive,
            mark_for_disposition,
        )
    }
}

/// Whether the target filesystem can publish the absence-preserving link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HardLinkSupport {
    Supported,
    Unsupported,
}

/// Prove hard-link support before any checkpoint or displacement.
///
/// The probe links the staged object to its own existing name through the
/// retained parent. The staged leaf exists and is held, so a filesystem that
/// supports exclusive hard links must answer with the collision refusal; any
/// other answer is a refusal before the checkpoint exists. The probe creates
/// no name and touches no other file.
fn probe_hard_links(
    staged: &File,
    parent_dir: &File,
    staged_leaf: &str,
) -> HardLinkSupport {
    match link_exclusive(staged, parent_dir, staged_leaf) {
        Err(HandleMutationError::Collision) => HardLinkSupport::Supported,
        _ => HardLinkSupport::Unsupported,
    }
}

/// The full install path, with the native probe and disposition injected so
/// tests can exercise refusals and cleanup failures without path-shaped
/// fixtures.
fn execute_scoped_edit<F, L, D>(
    prepared: Box<PreparedScopedEdit>,
    cancellation: CancellationSignal<'_>,
    mut probe: F,
    mut link: L,
    mut dispose: D,
) -> ToolExecutionResult
where
    F: FnMut(&File, &File, &str) -> HardLinkSupport,
    L: FnMut(&File, &File, &str) -> Result<(), HandleMutationError>,
    D: FnMut(&File) -> Result<(), HandleMutationError>,
{
    if cancellation.is_cancelled() {
        return ToolExecutionResult::Cancelled {
            message: "The prepared action was cancelled before execution."
                .to_owned(),
        };
    }
    let Some(created_at) = host_timestamp() else {
        return ToolExecutionResult::Failed {
            message: "Host clock is unavailable; the edit is refused without a creation timestamp."
                .to_owned(),
        };
    };
    let PreparedScopedEdit {
        parent,
        original,
        relative,
        leaf,
        identity,
        preimage,
        after_bytes,
        after_sha256,
        store,
        staged_leaf,
        quarantine_leaf,
        checkpoint_preview,
        ..
    } = *prepared;
    let parent_file = match parent.try_clone() {
        Ok(clone) => clone.into_std_file(),
        Err(_) => {
            return ToolExecutionResult::Failed {
                message: format!(
                    "{SCOPED_EDIT_STAGE_FAILED}: the retained parent handle cannot be cloned; the target was not changed."
                ),
            };
        }
    };

    // Stage the approved bytes to a new sibling name through the retained
    // parent: create_new refuses any existing leaf, the bytes are synced, and
    // the held handle is read back and compared before anything else moves.
    let mut staged = match open_staged(&parent, &staged_leaf) {
        Ok(file) => file,
        Err(_) => {
            return ToolExecutionResult::Failed {
                message: format!(
                    "{SCOPED_EDIT_STAGE_FAILED}: the replacement could not be staged; the target was not changed."
                ),
            };
        }
    };
    match write_sync_verify(&mut staged, &after_bytes) {
        Ok(true) => {}
        Ok(false) | Err(_) => {
            let cleanup_failed = dispose(&staged).is_err();
            drop(staged);
            return failed_after_cleanup(
                SCOPED_EDIT_STAGE_FAILED,
                "the replacement could not be staged and verified; the target was not changed",
                cleanup_failed,
            );
        }
    }

    if probe(&staged, &parent_file, &staged_leaf)
        == HardLinkSupport::Unsupported
    {
        let cleanup_failed = dispose(&staged).is_err();
        drop(staged);
        let mut message = format!(
            "{SCOPED_EDIT_HARD_LINK_UNSUPPORTED}: the target filesystem does not support hard links; no checkpoint was created and the target was not changed"
        );
        if cleanup_failed {
            message.push_str("; a temporary name remains");
        } else {
            message.push('.');
        }
        return ToolExecutionResult::Unavailable { message };
    }

    let creation = CheckpointCreation {
        relative_path: relative.clone(),
        operation: CheckpointOperation::Update,
        tool_name: "edit".to_owned(),
        created_at,
        before: CheckpointFileState {
            exists: true,
            sha256: Some(sha256_hex(&preimage)),
            byte_length: Some(preimage.len() as u64),
        },
        before_bytes: Some(preimage.clone()),
        after: CheckpointFileState {
            exists: true,
            sha256: Some(after_sha256.clone()),
            byte_length: Some(after_bytes.len() as u64),
        },
        preview: checkpoint_preview,
    };
    let record = match create_checkpoint(&store, &creation) {
        Ok(record) => record,
        Err(_) => {
            let cleanup_failed = dispose(&staged).is_err();
            drop(staged);
            return failed_after_cleanup(
                SCOPED_EDIT_CHECKPOINT_FAILED,
                "the edit checkpoint could not be created; the target was not changed",
                cleanup_failed,
            );
        }
    };

    if rename_to_quarantine(&original, &parent_file, &quarantine_leaf).is_err()
    {
        let _ =
            store.mark_state(&record.id, CheckpointTerminalState::Abandoned);
        let cleanup_failed = dispose(&staged).is_err();
        drop(staged);
        return failed_after_cleanup(
            SCOPED_EDIT_QUARANTINE_FAILED,
            "the original was not moved and remains unchanged; the checkpoint is not applied",
            cleanup_failed,
        );
    }

    if link(&staged, &parent_file, &leaf).is_err() {
        let restored =
            rename_to_quarantine(&original, &parent_file, &leaf).is_ok();
        let _ = store.mark_state(
            &record.id,
            if restored {
                CheckpointTerminalState::Abandoned
            } else {
                CheckpointTerminalState::Uncertain
            },
        );
        let cleanup_failed = dispose(&staged).is_err();
        drop(staged);
        return failed_after_cleanup(
            SCOPED_EDIT_LINK_FAILED,
            if restored {
                "the edit was not installed; the original was restored and the checkpoint is not applied"
            } else {
                "the edit was not installed; the original remains recoverable in the same directory under a quarantine name and the checkpoint is not applied"
            },
            cleanup_failed,
        );
    }

    let staged_identity = identity_of(&staged);
    let published_verified = staged_identity.is_some_and(|staged_id| {
        observe_through_parent(&parent, &leaf, after_bytes.len()).is_some_and(
            |(published_id, bytes)| {
                published_id == staged_id
                    && bytes == after_bytes
                    && sha256_hex(&bytes) == after_sha256
            },
        )
    });
    let quarantine_verified = identity_of(&original) == Some(identity)
        && observe_through_parent(&parent, &quarantine_leaf, preimage.len())
            .is_some_and(|(quarantine_id, bytes)| {
                quarantine_id == identity && bytes == preimage
            });
    if !published_verified || !quarantine_verified {
        return ToolExecutionResult::Failed {
            message: format!(
                "{SCOPED_EDIT_VERIFY_FAILED}: the published edit could not be verified; the checkpoint is not applied and the temporary names remain."
            ),
        };
    }

    if store.mark_state(&record.id, CheckpointTerminalState::Applied).is_err()
    {
        return ToolExecutionResult::Failed {
            message: format!(
                "{SCOPED_EDIT_CHECKPOINT_FINALIZE_FAILED}: the edit landed and was verified, but the checkpoint could not be marked applied; the temporary names remain."
            ),
        };
    }

    let staged_cleanup_failed = dispose(&staged).is_err();
    let quarantine_cleanup_failed = dispose(&original).is_err();
    drop(staged);
    drop(original);
    if staged_cleanup_failed || quarantine_cleanup_failed {
        return ToolExecutionResult::Success {
            output: json!({
                "code": SCOPED_EDIT_CLEANUP_FAILED,
                "outcome": "edit_landed_with_temporary_names_remaining",
                "cleanup": "temp_names_remain",
                "checkpoint": record.id,
                "sha256": after_sha256,
                "bytes": after_bytes.len(),
            }),
            summary: format!(
                "{SCOPED_EDIT_CLEANUP_FAILED}: the edit landed and was verified, but one or more temporary names remain."
            ),
        };
    }
    ToolExecutionResult::Success {
        output: json!({
            "path": relative,
            "sha256": after_sha256,
            "bytes": after_bytes.len(),
            "checkpoint": record.id,
            "cleanup": "complete",
        }),
        summary: format!(
            "edited {relative} through the prepared approval route"
        ),
    }
}

/// Map one pre-publish or pre-commit failure to a path-free typed result.
fn failed_after_cleanup(
    code: &str,
    detail: &str,
    cleanup_failed: bool,
) -> ToolExecutionResult {
    let suffix =
        if cleanup_failed { "; a temporary name remains" } else { "." };
    ToolExecutionResult::Failed {
        message: format!("{code}: {detail}{suffix}"),
    }
}

/// Open the staged replacement exclusively through the retained parent with
/// read, write, and delete authority shared for reading only.
fn open_staged(parent: &Dir, leaf: &str) -> io::Result<File> {
    let mut options = CapOpenOptions::new();
    options.read(true);
    options.write(true);
    options.create_new(true);
    options.follow(FollowSymlinks::No);
    options.access_mode(
        (AccessMode::GENERIC_READ
            | AccessMode::GENERIC_WRITE
            | AccessMode::DELETE)
            .bits(),
    );
    options.share_mode(ShareMode::FILE_SHARE_READ.bits());
    parent.open_with(leaf, &options).map(cap_std::fs::File::into_std)
}

/// Write, sync, rewind, and read back the staged handle; `Ok(false)` is a
/// readback mismatch.
fn write_sync_verify(file: &mut File, bytes: &[u8]) -> io::Result<bool> {
    file.write_all(bytes)?;
    file.sync_all()?;
    file.seek(SeekFrom::Start(0))?;
    match read_complete_bounded(&mut *file, bytes.len())? {
        BoundedReadOutcome::Complete(readback) => Ok(readback == bytes),
        BoundedReadOutcome::TooLarge => Ok(false),
    }
}

/// Open one leaf through the retained parent without following a link, bound
/// its read to `max_bytes`, and return its handle-derived identity and exact
/// bytes.
fn observe_through_parent(
    parent: &Dir,
    leaf: &str,
    max_bytes: usize,
) -> Option<(FileIdentity, Vec<u8>)> {
    let mut options = CapOpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    let mut file = parent.open_with(leaf, &options).ok()?.into_std();
    let metadata = file.metadata().ok()?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return None;
    }
    let identity = identity_of(&file)?;
    match read_complete_bounded(&mut file, max_bytes).ok()? {
        BoundedReadOutcome::Complete(bytes) => Some((identity, bytes)),
        BoundedReadOutcome::TooLarge => None,
    }
}

/// Host creation timestamp for one checkpoint record, if the system clock
/// can supply one. A pre-epoch clock is a broken-host condition and refuses.
fn host_timestamp() -> Option<String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| {
            format!("{}.{:09}", duration.as_secs(), duration.subsec_nanos())
        })
}

/// Line count used by the checkpoint preview.
fn count_lines(text: &str) -> u64 {
    if text.is_empty() { 0 } else { text.lines().count() as u64 }
}

/// A process-local nonce for the two sibling temporary names.
fn scoped_edit_nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{sequence:x}")
}

/// The canonical fields one prepared binding covers, in binding order.
struct BindingFields<'a> {
    path: &'a str,
    identity: FileIdentity,
    before_sha256: &'a str,
    before_length: usize,
    after_sha256: &'a str,
    after_length: usize,
}

/// The binding domain tag.
///
/// A prepared edit binding is a distinct protocol value from every other
/// digest Siralos computes.
const BINDING_DOMAIN: &str = "siralos.edit.binding.v1";
/// The prepared operation tag.
const BINDING_OPERATION: &str = "edit";
/// The grant scope tag: one exact file.
const BINDING_SCOPE: &str = "file";

/// The canonical, length-prefixed binding for one prepared edit.
///
/// Fields are appended in one fixed order, each as its UTF-8 byte length, a
/// colon, and its exact bytes. A length prefix makes every field boundary
/// explicit, so a path (or any other field) containing a colon, a digit, or a
/// newline can never impersonate the next field or shift its offset. The
/// domain tag is the first field, so this value can never be confused with
/// the approval digest, a checkpoint digest, or a read identity.
fn canonical_binding(fields: &BindingFields<'_>) -> String {
    let mut binding = String::new();
    push_field(&mut binding, BINDING_DOMAIN);
    push_field(&mut binding, fields.path);
    push_field(&mut binding, &fields.identity.volume.to_string());
    push_field(&mut binding, &fields.identity.index.to_string());
    push_field(&mut binding, fields.before_sha256);
    push_field(&mut binding, &fields.before_length.to_string());
    push_field(&mut binding, fields.after_sha256);
    push_field(&mut binding, &fields.after_length.to_string());
    push_field(&mut binding, BINDING_OPERATION);
    push_field(&mut binding, BINDING_SCOPE);
    binding
}

/// Append one length-prefixed field: the byte length, a colon, the bytes.
fn push_field(binding: &mut String, field: &str) {
    binding.push_str(&field.len().to_string());
    binding.push(':');
    binding.push_str(field);
}

/// The reviewable preview for one prepared edit.
fn build_preview(fields: &BindingFields<'_>) -> ApprovalPreview {
    let lines = vec![
        preview_line(&format!("path: {}", fields.path)),
        preview_line(&format!(
            "file-id: {}:{}",
            fields.identity.volume, fields.identity.index
        )),
        preview_line(&format!(
            "before: {} ({} bytes)",
            fields.before_sha256, fields.before_length
        )),
        preview_line(&format!(
            "after: {} ({} bytes)",
            fields.after_sha256, fields.after_length
        )),
        preview_line("replace exactly once"),
    ];
    ApprovalPreview { title: format!("edit {}", fields.path), lines }
}

/// Bound one preview line to the shared presentation limit.
fn preview_line(text: &str) -> String {
    if text.chars().count() > MAX_APPROVAL_PREVIEW_LINE_CHARS {
        let kept: String =
            text.chars().take(MAX_APPROVAL_PREVIEW_LINE_CHARS).collect();
        format!("{kept}…")
    } else {
        text.to_owned()
    }
}

/// The exact refusal for one edit target, if any.
///
/// The excluded-directory and protected-path classifiers come first, then
/// the Host read policy, then the edit grant. Every stage is decided on the
/// same resolved workspace-relative path, and neither policy can widen
/// another.
fn refusal_for(
    relative: &WorkspaceRelativePath,
    read_policy: &ReadPolicy,
    grant: &PathGrant,
    fold: bool,
) -> Option<ToolExecutionResult> {
    // The classifiers below read one canonical spelling: components split on
    // both separators, empty and dot components dropped, joined with the
    // workspace separator. A backslash or doubled-separator request is
    // therefore classified exactly like the derived name it will resolve to.
    let canonical = relative.components().join("/");
    if excluded_component(&canonical, &DEFAULT_EXCLUDED_DIRECTORIES).is_some()
    {
        return Some(ToolExecutionResult::Denied {
            message: "Path is inside the excluded directory.".to_owned(),
        });
    }
    if is_model_protected_workspace_path(&canonical) {
        return Some(ToolExecutionResult::Denied {
            message: "Path is protected from model-facing workspace mutation."
                .to_owned(),
        });
    }
    match read_policy.decide(relative, fold) {
        PermissionDecision::Allow => {}
        decision => {
            return Some(ToolExecutionResult::Denied {
                message: decision.reason().to_owned(),
            });
        }
    }
    match grant.decide(relative, fold) {
        PermissionDecision::Allow => None,
        decision => Some(ToolExecutionResult::Denied {
            message: decision.reason().to_owned(),
        }),
    }
}

/// Walk one no-follow open per parent component and retain the deepest one.
fn walk_parents(
    workspace: &Dir,
    directories: &[&str],
) -> Result<Dir, ToolExecutionResult> {
    let mut current: Option<Dir> = None;
    for component in directories {
        let opened = match current.as_ref() {
            None => workspace.open_dir_nofollow(component),
            Some(directory) => directory.open_dir_nofollow(component),
        };
        let directory = opened.map_err(|error| open_refusal(&error))?;
        let metadata = directory
            .try_clone()
            .ok()
            .and_then(|clone| clone.into_std_file().metadata().ok())
            .ok_or_else(|| ToolExecutionResult::Failed {
                message: "Cannot inspect the target directory.".to_owned(),
            })?;
        if is_link_or_reparse(&metadata) {
            return Err(ToolExecutionResult::Denied {
                message: "Path crosses a link or reparse point.".to_owned(),
            });
        }
        if !metadata.is_dir() {
            return Err(ToolExecutionResult::Failed {
                message: "Target is not a directory.".to_owned(),
            });
        }
        current = Some(directory);
    }
    match current {
        Some(directory) => Ok(directory),
        None => {
            workspace.try_clone().map_err(|_| ToolExecutionResult::Failed {
                message: "Cannot retain the workspace handle.".to_owned(),
            })
        }
    }
}

/// Hold one leaf with read and delete authority, shared for reading only.
///
/// GENERIC_READ | DELETE is the authority the later install step needs to
/// move this exact object without reopening a pathname. FILE_SHARE_READ alone
/// means no other opener can obtain write or delete access for as long as the
/// preparation lives, so the name cannot be pointed at another object.
fn hold_leaf(parent: &Dir, leaf: &str) -> Result<File, ToolExecutionResult> {
    let mut options = CapOpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    options
        .access_mode((AccessMode::GENERIC_READ | AccessMode::DELETE).bits());
    options.share_mode(ShareMode::FILE_SHARE_READ.bits());
    parent
        .open_with(leaf, &options)
        .map(cap_std::fs::File::into_std)
        .map_err(|error| open_refusal(&error))
}

/// Re-open the leaf through the retained parent, read-only and no-follow.
fn reopen_leaf(parent: &Dir, leaf: &str) -> Result<File, String> {
    let mut options = CapOpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    parent
        .open_with(leaf, &options)
        .map(cap_std::fs::File::into_std)
        .map_err(|_| "The prepared target can no longer be opened.".to_owned())
}

/// `ERROR_STOPPED_ON_SYMLINK` (Win32 error 681).
const WINDOWS_STOPPED_ON_SYMLINK: i32 = 681;

/// Map one walk or open failure onto the preparation surface.
///
/// A link or reparse point on the scoped path is a refusal; anything else is
/// a bounded failure. Neither message carries a path or an OS error string.
fn open_refusal(error: &io::Error) -> ToolExecutionResult {
    if error.raw_os_error() == Some(WINDOWS_STOPPED_ON_SYMLINK) {
        return ToolExecutionResult::Denied {
            message: "Path crosses a link or reparse point.".to_owned(),
        };
    }
    ToolExecutionResult::Failed {
        message: "Cannot open the target file by handle.".to_owned(),
    }
}

/// The held handle's volume serial and file index.
fn identity_of(file: &File) -> Option<FileIdentity> {
    let information = winx::winapi_util::file::information(file).ok()?;
    Some(FileIdentity {
        volume: information.volume_serial_number(),
        index: information.file_index(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        HardLinkSupport, PreparedScopedEdit, SCOPED_EDIT_CLEANUP_FAILED,
        SCOPED_EDIT_HARD_LINK_UNSUPPORTED, ScopedEditInput, ScopedEditTool,
        execute_scoped_edit, probe_hard_links,
    };
    use crate::test_support::unique;
    use crate::workspace::checkpoint::{
        CheckpointStore, open_checkpoint_store,
    };
    use crate::workspace::checkpoint_lifecycle::checkpoint_capacity;
    use crate::workspace::handle_mutation::{
        HandleMutationError, link_exclusive, mark_for_disposition,
    };
    use cap_std::fs::Dir;
    use serde_json::{Value, json};
    use siralos_core::identity::sha256_hex;
    use siralos_core::provider::{
        CancellationSignal, CancellationToken, ConversationItem, ModelEvent,
        ModelProvider, ModelRequest, ProviderEvent, ToolCallInput,
        ToolExecutionResult,
    };
    use siralos_core::tool::PreparedAction;
    use siralos_core::tool::permission::{
        PathGrant, PermissionRule, ReadPolicy,
    };
    use siralos_core::tool::{
        ActionApproval, ActionApprovals, ApprovalPreparation, ApprovalRequest,
        ApprovalVerdict, CapabilityId, PermissionPolicy, PolicyRule,
        SharedApprovalResolver, SiralosApplication, Tool, ToolRegistry,
        action_digest, canonical_input_json, prepared_action_digest,
    };
    use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
    use siralos_core::workspace::checkpoint::CheckpointState;
    use siralos_core::workspace::path::WorkspaceRelativePath;
    use std::cell::{Cell, RefCell};
    use std::fs::{self, File, OpenOptions, create_dir_all};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use windows_sys::Win32::Foundation::GENERIC_WRITE;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use winx::winapi_util::file::information;

    const NOTE: &[u8] = b"alpha\nneedle\nomega\n";
    const EDITED: &[u8] = b"alpha\nhook\nomega\n";

    struct Fixture {
        root: PathBuf,
        store_root: PathBuf,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let tag = format!("{}-{}-{label}", std::process::id(), unique());
            let root = std::env::temp_dir()
                .join(format!("siralos-scoped-edit-ws-{tag}"));
            let store_root = std::env::temp_dir()
                .join(format!("siralos-scoped-edit-st-{tag}"));
            let _ = fs::remove_dir_all(&root);
            let _ = fs::remove_dir_all(&store_root);
            create_dir_all(root.join("docs")).expect("fixture tree");
            Self { root, store_root }
        }

        fn workspace(&self) -> Dir {
            Dir::open_ambient_dir(&self.root, cap_std::ambient_authority())
                .expect("workspace handle")
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.join(relative)
        }

        fn store(&self) -> CheckpointStore {
            open_checkpoint_store(&self.root, &self.store_root)
                .expect("checkpoint store")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
            let _ = fs::remove_dir_all(&self.store_root);
        }
    }

    fn exact_grant(paths: &[&str]) -> PathGrant {
        PathGrant::from_files(paths.iter().map(|value| {
            WorkspaceRelativePath::parse(value).expect("grant path")
        }))
    }

    fn prepare_with(
        fixture: &Fixture,
        path: &str,
        old_string: &str,
        new_string: &str,
        read_policy: &ReadPolicy,
        grant: &PathGrant,
    ) -> Result<PreparedScopedEdit, ToolExecutionResult> {
        let workspace = fixture.workspace();
        PreparedScopedEdit::prepare(
            &workspace,
            ScopedEditInput { path, old_string, new_string },
            read_policy,
            grant,
            fixture.store(),
        )
    }

    fn prepare(
        fixture: &Fixture,
        path: &str,
        old_string: &str,
        new_string: &str,
    ) -> Result<PreparedScopedEdit, ToolExecutionResult> {
        prepare_with(
            fixture,
            path,
            old_string,
            new_string,
            &ReadPolicy::allow_all(),
            &exact_grant(&[path]),
        )
    }

    fn refused(
        result: Result<PreparedScopedEdit, ToolExecutionResult>,
        context: &str,
    ) -> ToolExecutionResult {
        match result {
            Ok(_) => panic!("{context}: the preparation must refuse"),
            Err(refusal) => refusal,
        }
    }

    fn identity(path: &Path) -> (u64, u64) {
        let file = File::open(path).expect("identity handle");
        identity_of_file(&file)
    }

    fn identity_of_file(file: &File) -> (u64, u64) {
        let information = information(file).expect("file information");
        (information.volume_serial_number(), information.file_index())
    }

    fn directory_names(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path)
            .expect("directory entries")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn write_delete_probe(path: &Path) -> std::io::Result<File> {
        OpenOptions::new()
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
    }

    fn assert_held(path: &Path) {
        let error = write_delete_probe(path)
            .expect_err("the prepared hold must refuse write/delete access");
        assert_eq!(
            error.raw_os_error(),
            Some(32),
            "expected a sharing violation, got {error:?}"
        );
    }

    fn assert_released(path: &Path) {
        drop(write_delete_probe(path).expect("the hold must be released"));
    }

    #[test]
    fn preview_line_keeps_the_shared_cap_before_one_marker() {
        use siralos_core::tool::MAX_APPROVAL_PREVIEW_LINE_CHARS;
        let exact = "a".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS);
        assert_eq!(super::preview_line(&exact), exact);
        let long = "b".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20);
        let bounded = super::preview_line(&long);
        assert_eq!(
            bounded.chars().count(),
            MAX_APPROVAL_PREVIEW_LINE_CHARS + 1,
            "the cut keeps the shared cap before its one marker"
        );
        let kept: String =
            bounded.chars().take(MAX_APPROVAL_PREVIEW_LINE_CHARS).collect();
        assert_eq!(
            kept,
            long.chars()
                .take(MAX_APPROVAL_PREVIEW_LINE_CHARS)
                .collect::<String>(),
            "the full shared prefix is retained before the marker"
        );
        assert!(bounded.ends_with('…'), "{bounded:?}");
    }

    #[test]
    fn preparation_holds_the_exact_file_and_leaves_it_unchanged() {
        let fixture = Fixture::new("hold");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let before_identity = identity(&target);
        let store = fixture.store();

        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation succeeds");
        assert_eq!(prepared.path(), "docs/note.txt");
        assert_eq!(prepared.after_bytes(), EDITED);
        let preview = prepared.preview();
        assert_eq!(preview.title, "edit docs/note.txt");
        assert_eq!(preview.lines[0], "path: docs/note.txt");
        assert!(preview.lines[1].starts_with("file-id: "));
        assert!(preview.lines[2].starts_with("before: "));
        assert!(preview.lines[3].starts_with("after: "));
        assert_eq!(preview.lines[4], "replace exactly once");
        let binding = prepared.binding();
        let (volume, index) = before_identity;
        let before_sha256 = sha256_hex(NOTE);
        let after_sha256 = sha256_hex(EDITED);
        let expected_binding = format!(
            "23:siralos.edit.binding.v1\
             13:docs/note.txt\
             {}:{volume}\
             {}:{index}\
             64:{before_sha256}\
             {}:{}\
             64:{after_sha256}\
             {}:{}\
             4:edit\
             4:file",
            volume.to_string().len(),
            index.to_string().len(),
            NOTE.len().to_string().len(),
            NOTE.len(),
            EDITED.len().to_string().len(),
            EDITED.len()
        );
        assert_eq!(binding, expected_binding, "the canonical binding shape");
        assert_eq!(prepared.binding(), binding, "the binding is stable");

        // While held: bytes and identity unchanged, the hold is real, and the
        // checkpoint store gained nothing.
        assert_eq!(fs::read(&target).expect("bytes"), NOTE);
        assert_eq!(
            identity(&target),
            before_identity,
            "the preparation changes no identity"
        );
        assert_held(&target);
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            0
        );

        drop(prepared);
        assert_eq!(fs::read(&target).expect("bytes after drop"), NOTE);
        assert_eq!(identity(&target), before_identity);
        assert_released(&target);
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            0
        );
    }

    #[test]
    fn a_denied_grant_or_read_policy_refuses_before_opening() {
        let fixture = Fixture::new("gates");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");

        let denied_grant = refused(
            prepare_with(
                &fixture,
                "docs/note.txt",
                "needle",
                "hook",
                &ReadPolicy::allow_all(),
                &exact_grant(&["docs/other.txt"]),
            ),
            "a denied edit grant",
        );
        assert_eq!(denied_grant.status_str(), "denied");
        assert_eq!(denied_grant.message(), "Path is not granted for editing.");

        let denied_read = refused(
            prepare_with(
                &fixture,
                "docs/note.txt",
                "needle",
                "hook",
                &ReadPolicy::new(PermissionRule::Deny, []),
                &exact_grant(&["docs/note.txt"]),
            ),
            "a denied read policy",
        );
        assert_eq!(denied_read.status_str(), "denied");
        assert_eq!(
            denied_read.message(),
            "Path is denied by the Host read policy."
        );

        let empty_grant = refused(
            prepare_with(
                &fixture,
                "docs/note.txt",
                "needle",
                "hook",
                &ReadPolicy::allow_all(),
                &PathGrant::none(),
            ),
            "an empty grant",
        );
        assert_eq!(empty_grant.message(), "Path is not granted for editing.");

        // A sibling, a child of the granted file, and a case variant of it.
        for path in
            ["docs/other.txt", "docs/note.txt/child.txt", "DOCS/Note.TXT"]
        {
            let refusal = refused(
                prepare_with(
                    &fixture,
                    path,
                    "needle",
                    "hook",
                    &ReadPolicy::allow_all(),
                    &exact_grant(&["docs/note.txt"]),
                ),
                path,
            );
            assert_eq!(refusal.status_str(), "denied", "{path}");
        }
        let case_variant = refused(
            prepare_with(
                &fixture,
                "DOCS/Note.TXT",
                "needle",
                "hook",
                &ReadPolicy::allow_all(),
                &exact_grant(&["docs/note.txt"]),
            ),
            "a case variant",
        );
        assert!(
            case_variant.message().contains("case variant"),
            "{}",
            case_variant.message()
        );

        // A protected path that does not exist still refuses as protected:
        // the gate runs before any open, so it cannot report an open failure.
        let protected = refused(
            prepare_with(
                &fixture,
                "AGENTS.md",
                "a",
                "b",
                &ReadPolicy::allow_all(),
                &exact_grant(&["AGENTS.md"]),
            ),
            "a protected path",
        );
        assert_eq!(protected.status_str(), "denied");
        assert_eq!(
            protected.message(),
            "Path is protected from model-facing workspace mutation."
        );
        assert!(!fixture.path("AGENTS.md").exists());

        // Excluded directories refuse through the same early gate.
        let excluded = refused(
            prepare_with(
                &fixture,
                ".git/config",
                "a",
                "b",
                &ReadPolicy::allow_all(),
                &exact_grant(&[".git/config"]),
            ),
            "an excluded directory",
        );
        assert_eq!(
            excluded.message(),
            "Path is inside the excluded directory."
        );
        // A backslash-separated spelling is classified the same way before
        // any open: the excluded directory is refused, not opened and then
        // reported as a missing file.
        create_dir_all(fixture.path("dist")).expect("excluded fixture");
        let excluded_backslash = refused(
            prepare_with(
                &fixture,
                "dist\\missing.txt",
                "a",
                "b",
                &ReadPolicy::allow_all(),
                &exact_grant(&["dist/missing.txt"]),
            ),
            "a backslash-separated excluded directory",
        );
        assert_eq!(
            excluded_backslash.message(),
            "Path is inside the excluded directory."
        );

        // Control: the same missing target without a protective classifier
        // reports the open failure instead.
        let missing = refused(
            prepare(&fixture, "docs/missing.txt", "a", "b"),
            "a missing file",
        );
        assert_eq!(missing.status_str(), "failed");
        assert_eq!(
            missing.message(),
            "Cannot open the target file by handle."
        );
        assert_released(&target);
    }

    #[test]
    fn old_string_absent_or_ambiguous_refuses_with_the_conflict_code() {
        let fixture = Fixture::new("conflict");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");

        let absent = refused(
            prepare(&fixture, "docs/note.txt", "absent", "hook"),
            "an absent old string",
        );
        assert_eq!(absent.status_str(), "conflict");
        assert_eq!(
            absent.message(),
            "The old string does not occur in the current file content."
        );
        assert_released(&target);

        fs::write(&target, b"needle\nneedle\n").expect("ambiguous bytes");
        let ambiguous = refused(
            prepare(&fixture, "docs/note.txt", "needle", "hook"),
            "an ambiguous old string",
        );
        assert_eq!(ambiguous.status_str(), "conflict");
        assert!(
            ambiguous.message().contains("ambiguous (2 occurrences)"),
            "{}",
            ambiguous.message()
        );
        assert_released(&target);
        assert_eq!(
            fs::read(&target).expect("bytes"),
            b"needle\nneedle\n",
            "a refused preparation changes no byte"
        );
    }

    #[test]
    fn input_sizes_and_paths_are_validated() {
        let fixture = Fixture::new("input");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");

        let empty = refused(
            prepare(&fixture, "docs/note.txt", "", "hook"),
            "an empty old string",
        );
        assert_eq!(empty.status_str(), "invalid_input");
        assert_eq!(empty.message(), "oldString must not be empty.");

        let oversized =
            "x".repeat(WORKSPACE_LIMITS.max_replacement_text_bytes + 1);
        let old_too_large = refused(
            prepare(&fixture, "docs/note.txt", &oversized, "hook"),
            "an oversized old string",
        );
        assert_eq!(old_too_large.status_str(), "invalid_input");
        assert!(
            old_too_large.message().starts_with("oldString is too large"),
            "{}",
            old_too_large.message()
        );
        let new_too_large = refused(
            prepare(&fixture, "docs/note.txt", "needle", &oversized),
            "an oversized new string",
        );
        assert!(
            new_too_large.message().starts_with("newString is too large"),
            "{}",
            new_too_large.message()
        );

        for path in ["../escape.txt", "/absolute.txt", "C:/windows.txt"] {
            let refusal = refused(
                prepare_with(
                    &fixture,
                    path,
                    "a",
                    "b",
                    &ReadPolicy::allow_all(),
                    &exact_grant(&["docs/note.txt"]),
                ),
                path,
            );
            assert_eq!(refusal.status_str(), "denied", "{path}");
        }
        assert_released(&target);
    }

    #[test]
    fn the_binding_binds_path_identity_and_both_content_digests() {
        let fixture = Fixture::new("binding");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let first_identity = identity(&target);

        let first = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("first preparation");
        let binding = first.binding();
        assert_eq!(
            first.binding(),
            binding,
            "the binding is stable across repeated reads"
        );
        drop(first);

        // Path only: a hard link shares the file identity and the bytes.
        let alias = fixture.path("docs/alias.txt");
        fs::hard_link(&target, &alias).expect("hard link");
        assert_eq!(
            identity(&alias),
            first_identity,
            "the link shares identity"
        );
        let linked = prepare(&fixture, "docs/alias.txt", "needle", "hook")
            .expect("alias preparation");
        assert_ne!(linked.binding(), binding, "the path is bound");
        drop(linked);

        // Identity only: the same path and bytes behind a new object.
        let stale = fixture.path("docs/note-old.txt");
        fs::rename(&target, &stale).expect("retire the first object");
        fs::write(&target, NOTE).expect("fresh object, same bytes");
        let second_identity = identity(&target);
        assert_ne!(
            second_identity, first_identity,
            "the object behind the path changed"
        );
        let replaced = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("replacement preparation");
        assert_ne!(replaced.binding(), binding, "the identity is bound");
        let replaced_binding = replaced.binding();
        drop(replaced);

        // Before digest only: the same path and object, and the same after
        // bytes, so only the before digest and length differ. The whole-file
        // replacement below produces exactly the first after bytes from the
        // second preimage.
        let second_preimage = b"beta\nneedle\nomega\n";
        fs::write(&target, second_preimage).expect("changed preimage");
        assert_eq!(
            identity(&target),
            second_identity,
            "an in-place write keeps the object"
        );
        let before_changed = prepare(
            &fixture,
            "docs/note.txt",
            "beta\nneedle\nomega\n",
            "alpha\nhook\nomega\n",
        )
        .expect("changed preimage preparation");
        assert_eq!(
            before_changed.after_bytes(),
            EDITED,
            "the after bytes are identical to the first preparation"
        );
        assert_ne!(
            before_changed.binding(),
            replaced_binding,
            "the before digest is bound"
        );
        drop(before_changed);

        // After digest only: the same preimage, path, identity, and after
        // length; only the after digest differs.
        let after_hook = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("first replacement preparation");
        let after_hook_binding = after_hook.binding();
        // The hold is exclusive: release it before preparing the same file
        // again.
        drop(after_hook);
        let after_hako = prepare(&fixture, "docs/note.txt", "needle", "hako")
            .expect("second replacement preparation");
        assert_eq!(
            "hook".len(),
            "hako".len(),
            "the after length is unchanged"
        );
        assert_ne!(
            after_hako.binding(),
            after_hook_binding,
            "the after digest is bound"
        );
        drop(after_hako);
        assert_eq!(
            fs::read(&target).expect("bytes"),
            second_preimage,
            "no preparation changed a byte"
        );
    }

    #[test]
    fn recheck_refuses_after_the_leaf_is_swapped_for_another_file() {
        use crate::workspace::handle_mutation::rename_to_quarantine;

        let fixture = Fixture::new("recheck");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let prepared_identity = identity(&target);

        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        prepared.recheck().expect("the untouched preparation rechecks clean");

        // Swap the leaf for another file. The share mode holds the name, so
        // only the held delete authority can displace the object: the test
        // uses the audited primitive to model the install step moving the
        // held original to quarantine, then puts a different
        // file at the prepared name.
        let parent_file = prepared
            .parent
            .try_clone()
            .expect("retained parent")
            .into_std_file();
        rename_to_quarantine(&prepared.original, &parent_file, "note-old.txt")
            .expect("displace the held original");
        fs::write(&target, b"replacement\n").expect("replacement bytes");
        assert_ne!(
            identity(&target),
            prepared_identity,
            "the prepared name is swapped for another file"
        );

        let refusal = prepared
            .recheck()
            .expect_err("the swapped leaf must refuse the recheck");
        assert!(refusal.contains("no longer the prepared file"), "{refusal}");
        let absolute = fixture.root.to_string_lossy().to_string();
        assert!(
            !refusal.contains(&absolute),
            "the reason must not carry an absolute path: {refusal}"
        );
        assert_eq!(
            identity(&fixture.path("docs/note-old.txt")),
            prepared_identity,
            "the held object is recoverable under its quarantine name"
        );
        drop(prepared);
        assert_released(&fixture.path("docs/note-old.txt"));
        assert_eq!(
            fs::read(&target).expect("replacement bytes"),
            b"replacement\n"
        );
    }

    #[test]
    fn execute_publishes_the_edit_and_removes_only_host_temporary_names() {
        let fixture = Fixture::new("execute");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        let other = fixture.path("docs/other.txt");
        let user_staged = fixture.path("docs/staged-user-owned.txt");
        let user_quarantine = fixture.path("docs/quarantine-user-owned.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        fs::write(&other, b"OTHER-BYTES\n").expect("other bytes");
        fs::write(&user_staged, b"USER-STAGED-PATTERN\n").expect("user");
        fs::write(&user_quarantine, b"USER-QUARANTINE-PATTERN\n")
            .expect("user");
        let before_identity = identity(&target);
        let other_identity = identity(&other);
        let user_staged_identity = identity(&user_staged);
        let user_quarantine_identity = identity(&user_quarantine);
        let store = fixture.store();

        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            0,
            "preparation creates no checkpoint"
        );
        let token = CancellationToken::new();
        let result = Box::new(prepared).execute(token.signal());
        assert_eq!(result.status_str(), "success", "{result:?}");
        let ToolExecutionResult::Success { output, summary } = &result else {
            panic!("expected success, got {result:?}");
        };
        assert_eq!(output["path"], "docs/note.txt");
        assert_eq!(output["bytes"], EDITED.len());
        assert_eq!(output["cleanup"], "complete");
        let checkpoint_id =
            output["checkpoint"].as_str().expect("checkpoint id").to_owned();
        assert!(summary.contains("edited docs/note.txt"), "{summary}");

        assert_eq!(fs::read(&target).expect("edited bytes"), EDITED);
        assert_ne!(
            identity(&target),
            before_identity,
            "the published object is the staged object, not the original"
        );
        assert_eq!(
            directory_names(&docs),
            vec![
                "note.txt".to_owned(),
                "other.txt".to_owned(),
                "quarantine-user-owned.txt".to_owned(),
                "staged-user-owned.txt".to_owned(),
            ],
            "only the edited target and the unrelated files remain"
        );
        assert_eq!(fs::read(&other).expect("other"), b"OTHER-BYTES\n");
        assert_eq!(identity(&other), other_identity);
        assert_eq!(
            fs::read(&user_staged).expect("user staged pattern"),
            b"USER-STAGED-PATTERN\n"
        );
        assert_eq!(identity(&user_staged), user_staged_identity);
        assert_eq!(
            fs::read(&user_quarantine).expect("user quarantine pattern"),
            b"USER-QUARANTINE-PATTERN\n"
        );
        assert_eq!(identity(&user_quarantine), user_quarantine_identity);

        let reopened =
            open_checkpoint_store(&fixture.root, &fixture.store_root)
                .expect("fresh checkpoint store");
        let loaded = reopened
            .load_metadata(&checkpoint_id)
            .expect("reopened checkpoint");
        assert_eq!(loaded.checkpoint.state, CheckpointState::Applied);
        assert_eq!(loaded.checkpoint.relative_path, "docs/note.txt");
        assert_eq!(loaded.checkpoint.before.sha256, Some(sha256_hex(NOTE)));
        assert_eq!(
            loaded.checkpoint.before.byte_length,
            Some(NOTE.len() as u64)
        );
        assert_eq!(loaded.checkpoint.after.sha256, Some(sha256_hex(EDITED)));
        let preimage = fs::read(
            reopened
                .checkpoint_directory(&checkpoint_id)
                .expect("checkpoint directory")
                .join("preimage.bin"),
        )
        .expect("stored preimage");
        assert_eq!(preimage, NOTE);
        assert_released(&target);
    }

    #[test]
    fn execute_observes_staged_and_quarantined_handles_before_disposition() {
        let fixture = Fixture::new("observe");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        let other = fixture.path("docs/other.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        fs::write(&other, b"OTHER-BYTES\n").expect("other bytes");
        let original_id = identity(&target);
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let staged_path = docs.join(&staged_leaf);
        let quarantine_path = docs.join(&quarantine_leaf);
        let target_path = target.clone();
        let root = fixture.root.clone();
        let store_root = fixture.store_root.clone();
        let mut observed = 0usize;
        let mut published_identity = None;
        let mut staged_identity = None;
        let mut quarantine_identity = None;
        let mut quarantine_bytes = None;
        let token = CancellationToken::new();
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            probe_hard_links,
            link_exclusive,
            |file| {
                let handle_identity = identity_of_file(file);
                match observed {
                    0 => {
                        assert_eq!(
                            handle_identity,
                            identity(&target_path),
                            "the published name has the staged object's identity"
                        );
                        assert_eq!(
                            fs::read(&target_path).expect("published bytes"),
                            EDITED
                        );
                        assert_eq!(
                            fs::read(&staged_path).expect("staged name"),
                            EDITED
                        );
                        assert_eq!(identity(&staged_path), handle_identity);
                        assert_eq!(
                            identity(&quarantine_path),
                            original_id,
                            "the original is still named in quarantine"
                        );
                        assert_eq!(
                            fs::read(&quarantine_path)
                                .expect("quarantine bytes"),
                            NOTE
                        );
                        let fresh = open_checkpoint_store(&root, &store_root)
                            .expect("fresh store");
                        let records = fresh.list(None, None);
                        assert_eq!(records.len(), 1);
                        assert_eq!(
                            records[0].state,
                            CheckpointState::Applied,
                            "cleanup runs after the checkpoint is Applied"
                        );
                        published_identity = Some(identity(&target_path));
                        staged_identity = Some(handle_identity);
                    }
                    1 => {
                        assert_eq!(
                            handle_identity, original_id,
                            "the quarantined handle is the held original"
                        );
                        quarantine_identity = Some(handle_identity);
                        quarantine_bytes = Some(
                            fs::read(&quarantine_path)
                                .expect("quarantine bytes"),
                        );
                    }
                    _ => panic!("unexpected third disposition handle"),
                }
                observed += 1;
                mark_for_disposition(file)
            },
        );
        assert_eq!(result.status_str(), "success", "{result:?}");
        assert_eq!(observed, 2, "only the two Host-held handles are marked");
        assert_eq!(published_identity, staged_identity);
        assert_eq!(quarantine_identity, Some(original_id));
        assert_eq!(quarantine_bytes.as_deref(), Some(NOTE));
        assert!(!staged_path.exists(), "staged name disappeared on close");
        assert!(
            !quarantine_path.exists(),
            "quarantine name disappeared on close"
        );
        assert_eq!(fs::read(&target).expect("published bytes"), EDITED);
        assert_eq!(identity(&target), published_identity.unwrap());
        assert_eq!(
            directory_names(&docs),
            vec!["note.txt".to_owned(), "other.txt".to_owned()]
        );
        assert_eq!(store.list(None, None).len(), 1);
    }

    #[test]
    fn a_quarantine_collision_after_checkpoint_keeps_the_original_and_not_applied()
     {
        let fixture = Fixture::new("quarantine-collision");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let original_id = identity(&target);
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let occupied = docs.join(&quarantine_leaf);
        fs::write(&occupied, b"USER-OWNED-COLLISION\n")
            .expect("user collision");
        let occupied_id = identity(&occupied);

        let token = CancellationToken::new();
        let result = Box::new(prepared).execute(token.signal());
        assert_eq!(result.status_str(), "failed", "{result:?}");
        let message = result.message();
        assert!(
            message
                .contains("the original was not moved and remains unchanged"),
            "{message}"
        );
        assert!(message.contains("checkpoint is not applied"), "{message}");
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in [
            "note.txt",
            "docs",
            absolute.as_str(),
            staged_leaf.as_str(),
            quarantine_leaf.as_str(),
        ] {
            assert!(
                !message.contains(needle),
                "the failure must be path-free: {message}"
            );
        }
        assert_eq!(fs::read(&target).expect("original bytes"), NOTE);
        assert_eq!(identity(&target), original_id);
        assert_eq!(
            fs::read(&occupied).expect("collision bytes"),
            b"USER-OWNED-COLLISION\n"
        );
        assert_eq!(identity(&occupied), occupied_id);
        assert!(
            !docs.join(&staged_leaf).exists(),
            "the staged temporary name is cleaned up"
        );
        assert_eq!(
            directory_names(&docs),
            vec!["note.txt".to_owned(), quarantine_leaf]
        );
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            1
        );
        let records = store.list(None, None);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, CheckpointState::Abandoned);
        assert_ne!(records[0].state, CheckpointState::Applied);
        let preimage = fs::read(
            store
                .checkpoint_directory(&records[0].id)
                .expect("checkpoint directory")
                .join("preimage.bin"),
        )
        .expect("stored preimage");
        assert_eq!(preimage, NOTE);
        assert_released(&target);
    }

    #[test]
    fn a_filesystem_without_hard_links_refuses_before_checkpoint_or_displacement()
     {
        let fixture = Fixture::new("hard-link-unsupported");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let original_id = identity(&target);
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let token = CancellationToken::new();
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            |_, _, _| HardLinkSupport::Unsupported,
            link_exclusive,
            mark_for_disposition,
        );
        assert_eq!(result.status_str(), "unavailable", "{result:?}");
        let message = result.message();
        assert!(
            message
                .starts_with(&format!("{SCOPED_EDIT_HARD_LINK_UNSUPPORTED}:")),
            "{message}"
        );
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in [
            "note.txt",
            "docs",
            absolute.as_str(),
            staged_leaf.as_str(),
            quarantine_leaf.as_str(),
        ] {
            assert!(
                !message.contains(needle),
                "the refusal must be path-free: {message}"
            );
        }
        assert_eq!(fs::read(&target).expect("original bytes"), NOTE);
        assert_eq!(identity(&target), original_id);
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            0,
            "no checkpoint exists after the refusal"
        );
        assert_eq!(
            directory_names(&docs),
            vec!["note.txt".to_owned()],
            "the staged temporary name was cleaned without displacement"
        );
        assert_released(&target);
    }

    #[test]
    fn a_cleanup_failure_reports_the_edit_landed_and_names_remain() {
        let fixture = Fixture::new("cleanup-failure");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        let other = fixture.path("docs/other.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        fs::write(&other, b"OTHER-BYTES\n").expect("other bytes");
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let token = CancellationToken::new();
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            probe_hard_links,
            link_exclusive,
            |_file| {
                Err(HandleMutationError::Io(std::io::Error::other(
                    "injected disposition refusal",
                )))
            },
        );
        assert_eq!(
            result.status_str(),
            "success",
            "a cleanup failure does not claim the edit failed: {result:?}"
        );
        let ToolExecutionResult::Success { output, summary } = &result else {
            panic!("expected the landed edit outcome, got {result:?}");
        };
        assert_eq!(output["code"], SCOPED_EDIT_CLEANUP_FAILED);
        assert_eq!(
            output["outcome"],
            "edit_landed_with_temporary_names_remaining"
        );
        assert_eq!(output["cleanup"], "temp_names_remain");
        assert!(summary.starts_with(SCOPED_EDIT_CLEANUP_FAILED), "{summary}");
        assert!(summary.contains("edit landed"), "{summary}");
        assert!(summary.contains("temporary names remain"), "{summary}");
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in [
            "note.txt",
            "docs",
            absolute.as_str(),
            staged_leaf.as_str(),
            quarantine_leaf.as_str(),
        ] {
            assert!(
                !summary.contains(needle),
                "the outcome must be path-free: {summary}"
            );
            assert!(
                !output.to_string().contains(needle),
                "the output must be path-free: {output}"
            );
        }
        let checkpoint_id =
            output["checkpoint"].as_str().expect("checkpoint id").to_owned();
        assert_eq!(fs::read(&target).expect("edit bytes"), EDITED);
        let reopened =
            open_checkpoint_store(&fixture.root, &fixture.store_root)
                .expect("fresh checkpoint store");
        let loaded = reopened
            .load_metadata(&checkpoint_id)
            .expect("reopened checkpoint");
        assert_eq!(loaded.checkpoint.state, CheckpointState::Applied);
        let preimage = fs::read(
            reopened
                .checkpoint_directory(&checkpoint_id)
                .expect("checkpoint directory")
                .join("preimage.bin"),
        )
        .expect("stored preimage");
        assert_eq!(preimage, NOTE);
        assert_eq!(
            fs::read(docs.join(&staged_leaf)).expect("staged remains"),
            EDITED
        );
        assert_eq!(
            fs::read(docs.join(&quarantine_leaf)).expect("quarantine remains"),
            NOTE
        );
        assert_eq!(fs::read(&other).expect("other"), b"OTHER-BYTES\n");
        let mut expected = vec![
            "note.txt".to_owned(),
            "other.txt".to_owned(),
            quarantine_leaf,
            staged_leaf,
        ];
        expected.sort();
        assert_eq!(directory_names(&docs), expected);
        assert_eq!(store.list(None, None).len(), 1);
    }

    #[test]
    fn a_single_cleanup_failure_reports_one_or_more_remaining_names() {
        let fixture = Fixture::new("cleanup-partial");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let token = CancellationToken::new();
        let mut calls = 0usize;
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            probe_hard_links,
            link_exclusive,
            |file| {
                calls += 1;
                if calls == 1 {
                    Err(HandleMutationError::Io(std::io::Error::other(
                        "injected first-handle refusal",
                    )))
                } else {
                    mark_for_disposition(file)
                }
            },
        );
        assert_eq!(calls, 2, "both Host-held handles are attempted");
        assert_eq!(result.status_str(), "success", "{result:?}");
        let ToolExecutionResult::Success { output, summary } = &result else {
            panic!("expected the landed edit outcome, got {result:?}");
        };
        assert_eq!(output["code"], SCOPED_EDIT_CLEANUP_FAILED);
        assert_eq!(output["cleanup"], "temp_names_remain");
        assert!(
            summary.contains("one or more temporary names remain"),
            "{summary}"
        );
        let checkpoint_id =
            output["checkpoint"].as_str().expect("checkpoint id").to_owned();
        let reopened =
            open_checkpoint_store(&fixture.root, &fixture.store_root)
                .expect("fresh checkpoint store");
        let loaded = reopened
            .load_metadata(&checkpoint_id)
            .expect("reopened checkpoint");
        assert_eq!(loaded.checkpoint.state, CheckpointState::Applied);
        assert_eq!(fs::read(&target).expect("edit bytes"), EDITED);
        assert_eq!(
            fs::read(docs.join(&staged_leaf)).expect("staged remains"),
            EDITED
        );
        assert!(
            !docs.join(&quarantine_leaf).exists(),
            "the successfully marked quarantine name is gone"
        );
        assert_eq!(
            directory_names(&docs),
            vec!["note.txt".to_owned(), staged_leaf]
        );
        assert_eq!(store.list(None, None).len(), 1);
    }

    #[test]
    fn a_publish_link_failure_restores_the_original_and_abandons_the_checkpoint()
     {
        let fixture = Fixture::new("link-failure-restore");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let original_id = identity(&target);
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let token = CancellationToken::new();
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            probe_hard_links,
            |_, _, _| {
                Err(HandleMutationError::Io(std::io::Error::other(
                    "injected publish link refusal",
                )))
            },
            mark_for_disposition,
        );
        assert_eq!(result.status_str(), "failed", "{result:?}");
        let message = result.message();
        assert!(message.contains("the original was restored"), "{message}");
        assert!(message.contains("checkpoint is not applied"), "{message}");
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in [
            "note.txt",
            "docs",
            absolute.as_str(),
            staged_leaf.as_str(),
            quarantine_leaf.as_str(),
        ] {
            assert!(
                !message.contains(needle),
                "the failure must be path-free: {message}"
            );
        }
        assert_eq!(fs::read(&target).expect("restored bytes"), NOTE);
        assert_eq!(identity(&target), original_id);
        assert_eq!(
            directory_names(&docs),
            vec!["note.txt".to_owned()],
            "the staged temporary name is cleaned and the original is back"
        );
        let records = store.list(None, None);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, CheckpointState::Abandoned);
        assert_ne!(records[0].state, CheckpointState::Applied);
        let preimage = fs::read(
            store
                .checkpoint_directory(&records[0].id)
                .expect("checkpoint directory")
                .join("preimage.bin"),
        )
        .expect("stored preimage");
        assert_eq!(preimage, NOTE);
        assert_released(&target);
    }

    #[test]
    fn a_publish_link_failure_that_cannot_restore_keeps_quarantine_uncertain()
    {
        let fixture = Fixture::new("link-failure-quarantine");
        let docs = fixture.path("docs");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let original_id = identity(&target);
        let store = fixture.store();
        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let staged_leaf = prepared.staged_leaf.clone();
        let quarantine_leaf = prepared.quarantine_leaf.clone();
        let target_path = target.clone();
        let token = CancellationToken::new();
        let result = execute_scoped_edit(
            Box::new(prepared),
            token.signal(),
            probe_hard_links,
            |_, _, _| {
                fs::write(&target_path, b"NEWER-TARGET\n")
                    .expect("newer target after displacement");
                Err(HandleMutationError::Io(std::io::Error::other(
                    "injected publish link refusal",
                )))
            },
            mark_for_disposition,
        );
        assert_eq!(result.status_str(), "failed", "{result:?}");
        let message = result.message();
        assert!(message.contains("remains recoverable"), "{message}");
        assert!(message.contains("checkpoint is not applied"), "{message}");
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in [
            "note.txt",
            "docs",
            absolute.as_str(),
            staged_leaf.as_str(),
            quarantine_leaf.as_str(),
        ] {
            assert!(
                !message.contains(needle),
                "the failure must be path-free: {message}"
            );
        }
        assert_eq!(
            fs::read(&target).expect("newer target"),
            b"NEWER-TARGET\n",
            "the newer object at the leaf is never overwritten"
        );
        let quarantine_path = docs.join(&quarantine_leaf);
        assert_eq!(
            fs::read(&quarantine_path).expect("quarantined original"),
            NOTE
        );
        assert_eq!(
            identity(&quarantine_path),
            original_id,
            "the original remains recoverable under its quarantine name"
        );
        assert!(
            !docs.join(&staged_leaf).exists(),
            "the staged temporary name is cleaned"
        );
        let mut expected = vec!["note.txt".to_owned(), quarantine_leaf];
        expected.sort();
        assert_eq!(directory_names(&docs), expected);
        let records = store.list(None, None);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].state, CheckpointState::Uncertain);
        assert_ne!(records[0].state, CheckpointState::Applied);
        assert_eq!(records[0].before.sha256, Some(sha256_hex(NOTE)));
        assert_released(&quarantine_path);
        assert_released(&target);
    }

    // --- Host and ToolRegistry proofs for the scoped edit tool ---

    struct ScopedHostProvider {
        turns: Vec<Vec<ProviderEvent>>,
        next: Cell<usize>,
    }

    impl ScopedHostProvider {
        fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
            Self { turns, next: Cell::new(0) }
        }
    }

    impl ModelProvider for ScopedHostProvider {
        type Stream<'a>
            = std::vec::IntoIter<ProviderEvent>
        where
            Self: 'a;

        fn id(&self) -> &str {
            "scoped-edit-host-test"
        }

        fn stream<'a>(
            &'a self,
            _request: &'a ModelRequest,
            _cancellation: CancellationSignal<'a>,
        ) -> Self::Stream<'a> {
            let index =
                self.next.get().min(self.turns.len().saturating_sub(1));
            self.next.set(index + 1);
            self.turns[index].clone().into_iter()
        }
    }

    fn host_completed() -> ProviderEvent {
        ProviderEvent::Event(ModelEvent::Completed)
    }

    fn host_edit_call(call_id: &str, input: Value) -> ProviderEvent {
        ProviderEvent::Event(ModelEvent::ToolCall {
            call_id: call_id.to_owned(),
            tool_name: "edit".to_owned(),
            input: ToolCallInput::from_value(input),
        })
    }

    fn edit_input(path: &str, old_string: &str, new_string: &str) -> Value {
        json!({
            "path": path,
            "oldString": old_string,
            "newString": new_string
        })
    }

    fn write_ask_policy() -> PermissionPolicy {
        PermissionPolicy::from_rules([PolicyRule {
            capability: CapabilityId::parse("workspace.write")
                .expect("workspace.write is valid"),
            rule: PermissionRule::Ask,
        }])
    }

    fn drive_host<P: ModelProvider>(
        application: &mut SiralosApplication<'_, P>,
    ) {
        while application.poll_event().is_some() {}
    }

    fn host_result<'a>(
        history: &'a [ConversationItem],
        call_id: &str,
    ) -> &'a ToolExecutionResult {
        history
            .iter()
            .find_map(|item| match item {
                ConversationItem::ToolResult {
                    call_id: item_call_id,
                    result,
                    ..
                } if item_call_id == call_id => Some(result),
                _ => None,
            })
            .expect("tool result must be paired")
    }

    fn scoped_tool(
        fixture: &Fixture,
        read_policy: ReadPolicy,
        grant: PathGrant,
    ) -> ScopedEditTool {
        ScopedEditTool::new(&fixture.root, read_policy, grant, fixture.store())
            .expect("scoped edit tool")
    }

    #[test]
    fn host_approval_prepares_reviews_and_applies_one_checkpointed_edit() {
        let fixture = Fixture::new("host-approve");
        let target = fixture.path("docs/note.txt");
        let other = fixture.path("docs/other.txt");
        fs::write(&target, NOTE).expect("target bytes");
        fs::write(&other, b"OTHER-BYTES\n").expect("other bytes");
        let input = edit_input("docs/note.txt", "needle", "hook");
        let tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/note.txt"]),
        );
        let prepared_preview = match tool
            .prepare_approval(&input, CancellationToken::new().signal())
        {
            ApprovalPreparation::Prepared(prepared) => {
                let preview = prepared.preview();
                assert!(
                    prepared.binding().contains("siralos.edit.binding.v1")
                );
                drop(prepared);
                preview
            }
            ApprovalPreparation::Refused(reason) => {
                panic!("scoped edit refused to prepare: {reason}")
            }
            ApprovalPreparation::Unprepared => {
                panic!("scoped edit must use the prepared approval route")
            }
        };
        let registry =
            ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                .expect("registry");
        let provider = ScopedHostProvider::new(vec![
            vec![host_edit_call("c1", input), host_completed()],
            vec![host_completed()],
        ]);
        let requests = Rc::new(RefCell::new(Vec::<ApprovalRequest>::new()));
        let seen = Rc::clone(&requests);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            write_ask_policy(),
            None,
            None,
        );
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                seen.borrow_mut().push(request.clone());
                ApprovalVerdict::Approve
            },
        ))
        .expect("resolver");
        app.send_prompt("edit the granted file".to_owned()).expect("prompt");
        drive_host(&mut app);

        let captured = requests.borrow();
        assert_eq!(captured.len(), 1, "exactly one resolver request");
        assert_eq!(captured[0].tool_name, "edit");
        assert_eq!(
            captured[0].preview, prepared_preview,
            "the reviewed preview must be byte-equal to the prepared preview"
        );
        drop(captured);
        let result = host_result(app.history(), "c1");
        let ToolExecutionResult::Success { output, .. } = result else {
            panic!("the approved scoped edit must succeed: {result:?}");
        };
        assert_eq!(output["path"], "docs/note.txt");
        assert_eq!(output["cleanup"], "complete");
        assert_eq!(fs::read(&target).expect("edited bytes"), EDITED);
        assert_eq!(fs::read(&other).expect("other bytes"), b"OTHER-BYTES\n");
        assert_eq!(
            directory_names(&fixture.path("docs")),
            vec!["note.txt".to_owned(), "other.txt".to_owned()],
            "no quarantine or staged name remains"
        );
        let store = fixture.store();
        let records = store.list(None, None);
        assert_eq!(records.len(), 1, "exactly one checkpoint");
        assert_eq!(records[0].state, CheckpointState::Applied);
        assert_eq!(records[0].relative_path, "docs/note.txt");
        assert_eq!(
            output["checkpoint"].as_str(),
            Some(records[0].id.as_str())
        );
        let directory = store
            .checkpoint_directory(&records[0].id)
            .expect("checkpoint directory");
        assert_eq!(
            fs::read(directory.join("preimage.bin")).expect("preimage"),
            NOTE
        );
    }

    #[test]
    fn host_denial_leaves_bytes_identity_and_store_untouched() {
        let fixture = Fixture::new("host-deny");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("target bytes");
        let before_identity = identity(&target);
        let input = edit_input("docs/note.txt", "needle", "hook");
        let tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/note.txt"]),
        );
        let registry =
            ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                .expect("registry");
        let provider = ScopedHostProvider::new(vec![
            vec![host_edit_call("c1", input), host_completed()],
            vec![host_completed()],
        ]);
        let requests = Rc::new(Cell::new(0usize));
        let seen = Rc::clone(&requests);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            write_ask_policy(),
            None,
            None,
        );
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            seen.set(seen.get() + 1);
            ApprovalVerdict::Deny
        }))
        .expect("resolver");
        app.send_prompt("edit the granted file".to_owned()).expect("prompt");
        drive_host(&mut app);

        assert_eq!(requests.get(), 1, "one resolver request");
        let result = host_result(app.history(), "c1");
        assert!(
            matches!(result, ToolExecutionResult::Denied { message } if message.contains("the host denied the request")),
            "the denial must be the Host verdict: {result:?}"
        );
        assert_eq!(fs::read(&target).expect("unchanged bytes"), NOTE);
        assert_eq!(identity(&target), before_identity, "identity unchanged");
        assert_eq!(fixture.store().list(None, None).len(), 0);
        assert_eq!(
            checkpoint_capacity(&fixture.store())
                .expect("capacity")
                .checkpoints,
            0
        );
        assert_eq!(
            directory_names(&fixture.path("docs")),
            vec!["note.txt".to_owned()]
        );
        assert_released(&target);
    }

    #[test]
    fn host_cancellation_changes_nothing_and_creates_no_checkpoint() {
        let fixture = Fixture::new("host-cancel");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("target bytes");
        let before_identity = identity(&target);
        let input = edit_input("docs/note.txt", "needle", "hook");
        let tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/note.txt"]),
        );
        let registry =
            ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                .expect("registry");
        let provider = ScopedHostProvider::new(vec![
            vec![host_edit_call("c1", input), host_completed()],
            vec![host_completed()],
        ]);
        let flag = Arc::new(AtomicBool::new(false));
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            write_ask_policy(),
            None,
            None,
        );
        app.set_external_cancel_flag(Arc::clone(&flag));
        let flag_for_resolver = Arc::clone(&flag);
        let requests = Rc::new(Cell::new(0usize));
        let seen = Rc::clone(&requests);
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            seen.set(seen.get() + 1);
            flag_for_resolver.store(true, AtomicOrdering::SeqCst);
            ApprovalVerdict::Approve
        }))
        .expect("resolver");
        app.send_prompt("edit the granted file".to_owned()).expect("prompt");
        drive_host(&mut app);

        assert_eq!(requests.get(), 1, "one resolver request");
        let result = host_result(app.history(), "c1");
        assert!(
            matches!(result, ToolExecutionResult::Cancelled { message } if message == "The prepared action was cancelled before execution."),
            "the prepared action must be cancelled after the grant: {result:?}"
        );
        assert_eq!(fs::read(&target).expect("unchanged bytes"), NOTE);
        assert_eq!(identity(&target), before_identity, "identity unchanged");
        assert_eq!(fixture.store().list(None, None).len(), 0);
        assert_eq!(
            directory_names(&fixture.path("docs")),
            vec!["note.txt".to_owned()]
        );
        assert_released(&target);
    }

    #[test]
    fn legacy_edit_approval_cannot_authorize_the_prepared_action() {
        let fixture = Fixture::new("legacy-not-prepared");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("target bytes");
        let input = edit_input("docs/note.txt", "needle", "hook");
        let legacy_digest =
            action_digest("edit", &canonical_input_json(&input), None);
        let approvals = ActionApprovals::new().into_shared();
        approvals.approve(
            ActionApproval::new("edit", legacy_digest, None)
                .expect("approval mints"),
        );
        let tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/note.txt"]),
        );
        let registry =
            ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                .expect("registry");
        let provider = ScopedHostProvider::new(vec![
            vec![host_edit_call("c1", input), host_completed()],
            vec![host_completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            write_ask_policy(),
            None,
            None,
        )
        .with_action_approvals(approvals.clone());
        app.send_prompt("edit the granted file".to_owned()).expect("prompt");
        drive_host(&mut app);

        let result = host_result(app.history(), "c1");
        assert!(
            matches!(result, ToolExecutionResult::Denied { message } if message.contains("no matching approval was recorded")),
            "the legacy approval must not authorize the prepared action: {result:?}"
        );
        assert_eq!(fs::read(&target).expect("unchanged bytes"), NOTE);
        assert_eq!(fixture.store().list(None, None).len(), 0);
        assert_eq!(approvals.len(), 1, "the legacy approval stays unconsumed");
    }

    #[test]
    fn prepared_approval_cannot_authorize_the_legacy_edit() {
        let fixture = Fixture::new("prepared-not-legacy");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("target bytes");
        let input = edit_input("docs/note.txt", "needle", "hook");
        let scoped = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/note.txt"]),
        );
        let binding = match scoped
            .prepare_approval(&input, CancellationToken::new().signal())
        {
            ApprovalPreparation::Prepared(prepared) => prepared.binding(),
            ApprovalPreparation::Refused(reason) => {
                panic!("scoped edit refused to prepare: {reason}")
            }
            ApprovalPreparation::Unprepared => {
                panic!("scoped edit must use the prepared approval route")
            }
        };
        drop(scoped);
        let prepared_digest = prepared_action_digest(
            "edit",
            &canonical_input_json(&input),
            None,
            &binding,
        );
        let approvals = ActionApprovals::new().into_shared();
        approvals.approve(
            ActionApproval::new("edit", prepared_digest, None)
                .expect("approval mints"),
        );
        let legacy = crate::tool::mutation_tools::EditTool::new(
            &fixture.root,
            fixture.store(),
        )
        .expect("legacy edit tool");
        let registry =
            ToolRegistry::new(vec![Box::new(legacy) as Box<dyn Tool>])
                .expect("registry");
        let provider = ScopedHostProvider::new(vec![
            vec![host_edit_call("c1", input), host_completed()],
            vec![host_completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            write_ask_policy(),
            None,
            None,
        )
        .with_action_approvals(approvals.clone());
        app.send_prompt("edit the granted file".to_owned()).expect("prompt");
        drive_host(&mut app);

        let result = host_result(app.history(), "c1");
        assert!(
            matches!(result, ToolExecutionResult::Denied { message } if message.contains("no matching approval was recorded")),
            "the prepared approval must not authorize the legacy edit: {result:?}"
        );
        assert_eq!(fs::read(&target).expect("unchanged bytes"), NOTE);
        assert_eq!(fixture.store().list(None, None).len(), 0);
        assert_eq!(
            approvals.len(),
            1,
            "the prepared approval stays unconsumed"
        );
    }

    #[test]
    fn scoped_tool_refuses_ungranted_read_denied_and_protected_paths_before_approval()
     {
        let fixture = Fixture::new("tool-refusals");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("target bytes");

        // A missing, ungranted target refuses by grant before any open.
        let ungranted_tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["docs/other.txt"]),
        );
        match ungranted_tool.prepare_approval(
            &edit_input("docs/missing.txt", "a", "b"),
            CancellationToken::new().signal(),
        ) {
            ApprovalPreparation::Refused(reason) => assert_eq!(
                reason, "Path is not granted for editing.",
                "the refusal must come from the grant, not an open failure"
            ),
            _ => panic!("an ungranted path must be refused"),
        }

        // Edit-granted but Read-denied cannot be edited.
        let read_denied_tool = scoped_tool(
            &fixture,
            ReadPolicy::new(PermissionRule::Deny, []),
            exact_grant(&["docs/note.txt"]),
        );
        match read_denied_tool.prepare_approval(
            &edit_input("docs/note.txt", "needle", "hook"),
            CancellationToken::new().signal(),
        ) {
            ApprovalPreparation::Refused(reason) => {
                assert_eq!(reason, "Path is denied by the Host read policy.")
            }
            _ => panic!("a read-denied path must be refused"),
        }

        // A granted protected path is refused before any open or creation.
        let protected_tool = scoped_tool(
            &fixture,
            ReadPolicy::allow_all(),
            exact_grant(&["AGENTS.md"]),
        );
        match protected_tool.prepare_approval(
            &edit_input("AGENTS.md", "a", "b"),
            CancellationToken::new().signal(),
        ) {
            ApprovalPreparation::Refused(reason) => assert_eq!(
                reason,
                "Path is protected from model-facing workspace mutation."
            ),
            _ => panic!("a protected path must be refused"),
        }
        assert!(!fixture.path("AGENTS.md").exists());
        assert_eq!(fs::read(&target).expect("unchanged bytes"), NOTE);
        assert_eq!(fixture.store().list(None, None).len(), 0);
        assert_eq!(
            directory_names(&fixture.path("docs")),
            vec!["note.txt".to_owned()]
        );
    }
}
