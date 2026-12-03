//! Scoped per-path edit preparation over retained handles.
//!
//! This module is the preparation half of the reviewed scoped edit route and
//! nothing more: it prepares one exact substring replacement in one exact
//! workspace file, holds the object and its parent open, and returns a
//! PreparedAction the Host could bind into a one-time approval. Nothing here
//! is registered, wired into the CLI, or reachable from a Tool; the install
//! slice that would change bytes is deliberately not built, so execute
//! refuses with one fixed typed result and touches nothing.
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
use std::io;

use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::Dir;
use cap_std::fs::OpenOptions as CapOpenOptions;
use cap_std::fs::OpenOptionsExt as CapOpenOptionsExt;

use siralos_core::identity::sha256_hex;
use siralos_core::provider::{CancellationSignal, ToolExecutionResult};
use siralos_core::tool::permission::{
    PathGrant, PermissionDecision, ReadPolicy,
};
use siralos_core::tool::{
    ApprovalPreview, MAX_APPROVAL_PREVIEW_LINE_CHARS, PreparedAction,
};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::path::WorkspaceRelativePath;
use winx::file::{AccessMode, ShareMode};

use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES,
    is_case_insensitive_platform, is_link_or_reparse,
    is_model_protected_workspace_path, read_complete_bounded,
};
use crate::workspace::handle_read::handle_relative_name;
use crate::workspace::list::excluded_component;

/// The fixed code the unbuilt install slice refuses with.
///
/// It names the one truth this value can report: preparation succeeded, and
/// installation does not exist yet.
pub const SCOPED_EDIT_INSTALL_UNAVAILABLE: &str =
    "scoped_edit_install_unavailable";

/// The path-free detail carried with SCOPED_EDIT_INSTALL_UNAVAILABLE.
///
/// It never names the target, the workspace, or an OS error: an unavailable
/// refusal must not carry more than the fact that nothing happened.
pub const SCOPED_EDIT_INSTALL_DETAIL: &str = concat!(
    "the scoped edit install step is not built; the target bytes, ",
    "the held file identity, and the checkpoint store are unchanged"
);

/// The one refusal result execute can produce today.
///
/// The typed class is ToolExecutionResult::Unavailable (wire status
/// unavailable), and the message is exactly the fixed code plus the
/// path-free detail.
#[must_use]
pub fn install_unavailable() -> ToolExecutionResult {
    ToolExecutionResult::Unavailable {
        message: format!(
            "{SCOPED_EDIT_INSTALL_UNAVAILABLE}: {SCOPED_EDIT_INSTALL_DETAIL}"
        ),
    }
}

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
    identity: FileIdentity,
    after_bytes: Vec<u8>,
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
        Ok(Self {
            workspace: workspace.try_clone().map_err(|_| {
                ToolExecutionResult::Failed {
                    message: "Cannot retain the workspace handle.".to_owned(),
                }
            })?,
            parent,
            original,
            relative: derived.as_str().to_owned(),
            identity,
            after_bytes,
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

    /// The exact after bytes the unbuilt install step would publish.
    #[must_use]
    pub fn after_bytes(&self) -> &[u8] {
        &self.after_bytes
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

    /// Refuse with the fixed typed result; the install slice is not built.
    ///
    /// Nothing opens, writes, renames, links, checkpoints, or re-reads the
    /// target. Consuming the box drops the retained handles, which is a
    /// release, not an effect.
    fn execute(
        self: Box<Self>,
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        install_unavailable()
    }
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
        PreparedScopedEdit, SCOPED_EDIT_INSTALL_DETAIL,
        SCOPED_EDIT_INSTALL_UNAVAILABLE, ScopedEditInput,
    };
    use crate::test_support::unique;
    use crate::workspace::checkpoint::{
        CheckpointStore, open_checkpoint_store,
    };
    use crate::workspace::checkpoint_lifecycle::checkpoint_capacity;
    use cap_std::fs::Dir;
    use siralos_core::identity::sha256_hex;
    use siralos_core::provider::{CancellationToken, ToolExecutionResult};
    use siralos_core::tool::PreparedAction;
    use siralos_core::tool::permission::{
        PathGrant, PermissionRule, ReadPolicy,
    };
    use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
    use siralos_core::workspace::path::WorkspaceRelativePath;
    use std::fs::{self, File, OpenOptions, create_dir_all};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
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
        let information = information(&file).expect("file information");
        (information.volume_serial_number(), information.file_index())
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
        // uses the audited test-only primitive to model the unbuilt install
        // step moving the held original to quarantine, then puts a different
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
    fn execute_refuses_with_the_fixed_code_and_changes_nothing() {
        let fixture = Fixture::new("execute");
        let target = fixture.path("docs/note.txt");
        fs::write(&target, NOTE).expect("fixture bytes");
        let before_identity = identity(&target);
        let store = fixture.store();

        let prepared = prepare(&fixture, "docs/note.txt", "needle", "hook")
            .expect("preparation");
        let token = CancellationToken::new();
        let result = Box::new(prepared).execute(token.signal());
        assert_eq!(result.status_str(), "unavailable");
        let ToolExecutionResult::Unavailable { message } = &result else {
            panic!("expected the typed unavailable refusal, got {result:?}");
        };
        assert_eq!(
            message,
            &format!(
                "{SCOPED_EDIT_INSTALL_UNAVAILABLE}: {SCOPED_EDIT_INSTALL_DETAIL}"
            )
        );
        let absolute = fixture.root.to_string_lossy().to_string();
        for needle in ["note.txt", "docs", absolute.as_str()] {
            assert!(
                !message.contains(needle),
                "the detail must be path-free: {message}"
            );
        }
        assert_eq!(fs::read(&target).expect("bytes"), NOTE);
        assert_eq!(identity(&target), before_identity);
        assert_eq!(
            checkpoint_capacity(&store).expect("capacity").checkpoints,
            0
        );
        assert_released(&target);
    }
}
