#![cfg(windows)]
#![allow(unsafe_code)]
//! Audited Windows handle-relative rename, hard-link, and disposition
//! primitives (ADR 0041).
//!
//! This is the second and final audited unsafe adapter file. It exposes a
//! private, safe surface over `NtSetInformationFile` for exactly three
//! ordinary information classes:
//!
//! - [`FileRenameInformation`] moves the object behind a retained source
//!   handle to `parent_dir` + `leaf` with replacement disabled;
//! - [`FileLinkInformation`] publishes an exclusive hard link to the object
//!   behind a retained source handle at `parent_dir` + `leaf`, also with
//!   replacement disabled;
//! - [`FileDispositionInformation`] marks the object behind one retained
//!   temporary handle for deletion when that handle closes, so the two
//!   temporary names the scoped edit Host creates and holds disappear. It
//!   never accepts a pathname, another handle, or another file.
//!
//! Raw handles and the variable-length Win32 records stay inside this module.
//! The caller passes handles it already authorized and one validated relative
//! leaf; this module never reconstructs or reopens a pathname.
//!
//! The module is compiled only for Windows and its only caller is the
//! unregistered scoped edit install path; the product Edit route remains
//! unavailable.

use siralos_core::workspace::path::WorkspaceRelativePath;
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::io::AsRawHandle;
use std::ptr;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DISPOSITION_INFORMATION, FILE_LINK_INFORMATION,
    FILE_RENAME_INFORMATION, FileDispositionInformation, FileLinkInformation,
    FileRenameInformation, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, STATUS_OBJECT_NAME_COLLISION, STATUS_SUCCESS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// A bounded refusal from the native rename or link primitive.
#[derive(Debug)]
pub(crate) enum HandleMutationError {
    /// The leaf is empty, multi-component, or uses an alternate-stream spelling.
    InvalidLeaf,
    /// The retained source handle does not name a regular file.
    SourceNotRegularFile,
    /// The retained destination handle does not name a directory.
    ParentNotDirectory,
    /// The destination leaf already exists and replacement is disabled.
    Collision,
    /// The kernel returned a status other than success or collision.
    Status(NTSTATUS),
    /// The retained handle metadata could not be inspected.
    Io(io::Error),
}

impl From<io::Error> for HandleMutationError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for HandleMutationError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::InvalidLeaf => formatter.write_str(
                "the destination leaf is not one ordinary relative name",
            ),
            Self::SourceNotRegularFile => formatter
                .write_str("the retained source is not a regular file"),
            Self::ParentNotDirectory => {
                formatter.write_str("the retained parent is not a directory")
            }
            Self::Collision => {
                formatter.write_str("the destination leaf already exists")
            }
            Self::Status(status) => {
                write!(
                    formatter,
                    "native rename/link failed with NTSTATUS 0x{status:08X}"
                )
            }
            Self::Io(error) => {
                write!(
                    formatter,
                    "cannot inspect the retained handle: {error}"
                )
            }
        }
    }
}

impl std::error::Error for HandleMutationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Move the object behind `source` to `parent_dir` + `leaf`, refusing to
/// replace an existing leaf.
///
/// The production caller supplies a distinct sibling quarantine leaf;
/// replacement remains disabled. `source` and `parent_dir` must be handles the
/// Host already authorized. The leaf is validated as one ordinary component;
/// this function never interprets it as a pathname.
pub(crate) fn rename_to_quarantine(
    source: &File,
    parent_dir: &File,
    leaf: &str,
) -> Result<(), HandleMutationError> {
    let name = validated_leaf(leaf)?;
    let name_bytes = name_length(&name)?;
    check_source_and_parent(source, parent_dir)?;
    let header = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let (mut buffer, information_length) =
        info_buffer(size_of::<FILE_RENAME_INFORMATION>(), name_bytes)?;
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let source_handle = source.as_raw_handle() as HANDLE;
    let parent_handle = parent_dir.as_raw_handle() as HANDLE;
    let mut io_status = IO_STATUS_BLOCK::default();

    // SAFETY: `buffer` is a zero-initialized 8-byte-aligned allocation whose
    // real byte length covers the native FILE_RENAME_INFORMATION structure
    // size plus the complete UTF-16 leaf, the documented rename buffer length;
    // `header` is the compiler-reported FileName offset used to place the
    // payload, and `name` is the exact validated leaf. Both handles come from
    // live `File` values borrowed for this call. The kernel receives the
    // initialized prefix (`information_length`) of that allocation and writes
    // only the synchronous status block, which is also owned by this frame.
    let status = unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = parent_handle;
        (*info).FileNameLength = name_bytes;
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<u8>().add(header).cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            source_handle,
            &mut io_status,
            buffer.as_ptr().cast(),
            information_length,
            FileRenameInformation,
        )
    };
    status_result(status)
}

/// Publish an exclusive hard link to the object behind `source` at
/// `parent_dir` + `leaf`, refusing to replace an existing leaf.
///
/// This is the no-clobber install/restore primitive. It retains the object
/// identity and bytes and changes link/metadata state.
pub(crate) fn link_exclusive(
    source: &File,
    parent_dir: &File,
    leaf: &str,
) -> Result<(), HandleMutationError> {
    let name = validated_leaf(leaf)?;
    let name_bytes = name_length(&name)?;
    check_source_and_parent(source, parent_dir)?;
    let header = offset_of!(FILE_LINK_INFORMATION, FileName);
    let (mut buffer, information_length) =
        info_buffer(size_of::<FILE_LINK_INFORMATION>(), name_bytes)?;
    let info = buffer.as_mut_ptr().cast::<FILE_LINK_INFORMATION>();
    let source_handle = source.as_raw_handle() as HANDLE;
    let parent_handle = parent_dir.as_raw_handle() as HANDLE;
    let mut io_status = IO_STATUS_BLOCK::default();

    // SAFETY: `buffer` is a zero-initialized 8-byte-aligned allocation whose
    // real byte length covers the native FILE_LINK_INFORMATION structure size
    // plus the complete UTF-16 leaf, satisfying the documented minimum and
    // payload bound; `header` is the compiler-reported FileName offset used to
    // place the payload, and `name` is the exact validated leaf. Both handles
    // come from live `File` values borrowed for this call. The kernel receives
    // the initialized prefix (`information_length`) of that allocation and
    // writes only the synchronous status block, which is also owned by this
    // frame.
    let status = unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = parent_handle;
        (*info).FileNameLength = name_bytes;
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<u8>().add(header).cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            source_handle,
            &mut io_status,
            buffer.as_ptr().cast(),
            information_length,
            FileLinkInformation,
        )
    };
    status_result(status)
}

/// Mark the file object behind `target` for deletion when its last handle
/// closes, using the ordinary `FileDispositionInformation` class.
///
/// This is the only delete primitive in this module and it is restricted to
/// temporary names the Host itself created and still holds: the staged
/// replacement handle and the quarantined original handle of one scoped
/// edit. It accepts no pathname, no parent handle, and no other file; it does
/// not delete anything at call time (the name disappears when the retained
/// handle closes). The caller's handle must have DELETE access. The
/// quarantined original is marked only after the published edit is verified
/// and its checkpoint finalized; a failure path never marks the only
/// recoverable copy of the original.
pub(crate) fn mark_for_disposition(
    target: &File,
) -> Result<(), HandleMutationError> {
    if !target.metadata()?.is_file() {
        return Err(HandleMutationError::SourceNotRegularFile);
    }
    let information = FILE_DISPOSITION_INFORMATION { DeleteFile: true };
    let mut io_status = IO_STATUS_BLOCK::default();
    let target_handle = target.as_raw_handle() as HANDLE;
    let information_length =
        u32::try_from(size_of::<FILE_DISPOSITION_INFORMATION>())
            .map_err(|_| HandleMutationError::InvalidLeaf)?;

    // SAFETY: `information` is a live, initialized stack
    // FILE_DISPOSITION_INFORMATION with DeleteFile set, and the exact structure
    // size is passed for the documented FileDispositionInformation class;
    // `target` is a live File borrowed for this call and `target_handle` is its
    // raw handle. The kernel receives that initialized buffer and writes only
    // the synchronous status block, which is also owned by this frame.
    let status = unsafe {
        NtSetInformationFile(
            target_handle,
            &mut io_status,
            ptr::from_ref(&information).cast(),
            information_length,
            FileDispositionInformation,
        )
    };
    status_result(status)
}

/// Refuse anything that is not exactly one ordinary relative leaf.
fn validated_leaf(leaf: &str) -> Result<Vec<u16>, HandleMutationError> {
    let parsed = WorkspaceRelativePath::parse(leaf)
        .map_err(|_| HandleMutationError::InvalidLeaf)?;
    let components = parsed.components();
    if components.len() != 1 || components[0] != leaf || leaf.contains(':') {
        return Err(HandleMutationError::InvalidLeaf);
    }
    Ok(leaf.encode_utf16().collect())
}

fn name_length(name: &[u16]) -> Result<u32, HandleMutationError> {
    let bytes = name
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or(HandleMutationError::InvalidLeaf)?;
    u32::try_from(bytes).map_err(|_| HandleMutationError::InvalidLeaf)
}

fn info_buffer(
    structure_size: usize,
    name_bytes: u32,
) -> Result<(Vec<u64>, u32), HandleMutationError> {
    let name_bytes = usize::try_from(name_bytes)
        .map_err(|_| HandleMutationError::InvalidLeaf)?;
    // Microsoft documents the rename buffer as sizeof(FILE_RENAME_INFORMATION)
    // plus the FileName bytes, and the link buffer as at least
    // sizeof(FILE_LINK_INFORMATION). Passing the native structure size plus the
    // checked payload satisfies both; the payload is placed at its offset.
    let total = structure_size
        .checked_add(name_bytes)
        .ok_or(HandleMutationError::InvalidLeaf)?;
    let total =
        u32::try_from(total).map_err(|_| HandleMutationError::InvalidLeaf)?;
    let words = usize::try_from(total)
        .map_err(|_| HandleMutationError::InvalidLeaf)?
        .div_ceil(size_of::<u64>());
    Ok((vec![0; words], total))
}

fn check_source_and_parent(
    source: &File,
    parent_dir: &File,
) -> Result<(), HandleMutationError> {
    if !source.metadata()?.is_file() {
        return Err(HandleMutationError::SourceNotRegularFile);
    }
    if !parent_dir.metadata()?.is_dir() {
        return Err(HandleMutationError::ParentNotDirectory);
    }
    Ok(())
}

fn status_result(status: NTSTATUS) -> Result<(), HandleMutationError> {
    match status {
        STATUS_SUCCESS => Ok(()),
        STATUS_OBJECT_NAME_COLLISION => Err(HandleMutationError::Collision),
        other => Err(HandleMutationError::Status(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HandleMutationError, link_exclusive, mark_for_disposition,
        rename_to_quarantine, validated_leaf,
    };
    use crate::workspace::checkpoint::{
        CheckpointStore, open_checkpoint_store,
    };
    use crate::workspace::fs::{
        BoundedReadOutcome, is_link_or_reparse, read_complete_bounded,
    };
    use crate::workspace::handle_read::{gate_reason, handle_relative_name};
    use crate::workspace::{CheckpointCreation, create_checkpoint};
    use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
    use cap_primitives::fs::FollowSymlinks;
    use cap_std::fs::{
        Dir, OpenOptions as CapOpenOptions,
        OpenOptionsExt as CapOpenOptionsExt,
    };
    use siralos_core::identity::sha256_hex;
    use siralos_core::tool::permission::ReadPolicy;
    use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
    use siralos_core::workspace::checkpoint::{
        CheckpointFileState, CheckpointOperation, CheckpointPreview,
        CheckpointState, CheckpointTerminalState,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;
    use std::fs::{
        File, OpenOptions, create_dir_all, read, remove_dir_all, write,
    };
    use std::io::{Seek, SeekFrom, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use winx::file::{AccessMode, ShareMode};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "siralos-handle-mutation-{label}-{}-{nonce}",
                std::process::id()
            ));
            create_dir_all(&path).expect("scratch");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = remove_dir_all(&self.0);
        }
    }

    fn hold(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .expect("held file")
    }

    fn held_directory(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .expect("held directory")
    }

    fn file_id(file: &File) -> u64 {
        winx::winapi_util::file::information(file)
            .expect("file information")
            .file_index()
    }

    #[test]
    fn held_sharing_mode_refuses_a_second_writer_or_deleter() {
        let scratch = Scratch::new("sharing");
        let original_path = scratch.path().join("original.txt");
        write(&original_path, b"ORIGINAL-BYTES").expect("original");
        let _held = hold(&original_path);

        let error = OpenOptions::new()
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&original_path)
            .expect_err("a second write/delete open must be refused");
        assert_eq!(
            error.raw_os_error(),
            Some(32),
            "expected ERROR_SHARING_VIOLATION, got {error:?}"
        );
    }

    #[test]
    fn same_directory_rename_install_and_restore_keep_identity() {
        let scratch = Scratch::new("mutation");
        let source_dir = scratch.path().join("source");
        let destination_dir = scratch.path().join("destination");
        create_dir_all(&source_dir).expect("source dir");
        create_dir_all(&destination_dir).expect("destination dir");

        let original_path = source_dir.join("original.txt");
        let staged_path = source_dir.join("staged.txt");
        let quarantine_path = source_dir.join("quarantine.txt");
        write(&original_path, b"ORIGINAL-BYTES").expect("original");
        write(&staged_path, b"STAGED-BYTES").expect("staged");

        let original = hold(&original_path);
        let staged = hold(&staged_path);
        let source_handle = held_directory(&source_dir);
        let destination_handle = held_directory(&destination_dir);
        let original_id = file_id(&original);
        let staged_id = file_id(&staged);

        rename_to_quarantine(&original, &source_handle, "quarantine.txt")
            .expect("same-directory quarantine");
        assert!(!original_path.exists());
        assert_eq!(
            read(&quarantine_path).expect("quarantine"),
            b"ORIGINAL-BYTES"
        );
        assert_eq!(file_id(&original), original_id);
        let quarantined =
            File::open(&quarantine_path).expect("quarantine handle");
        assert_eq!(file_id(&quarantined), original_id);

        let occupied_path = destination_dir.join("occupied.txt");
        write(&occupied_path, b"OCCUPIED-BYTES").expect("occupied");
        let occupied_id =
            file_id(&File::open(&occupied_path).expect("occupied handle"));
        let error =
            link_exclusive(&staged, &destination_handle, "occupied.txt")
                .expect_err("occupied destination must be refused");
        assert!(matches!(error, HandleMutationError::Collision));
        assert_eq!(
            read(&occupied_path).expect("occupied bytes"),
            b"OCCUPIED-BYTES"
        );
        assert_eq!(
            file_id(&File::open(&occupied_path).expect("occupied handle")),
            occupied_id
        );
        assert_eq!(read(&staged_path).expect("staged bytes"), b"STAGED-BYTES");
        assert_eq!(file_id(&staged), staged_id);
        assert!(!destination_dir.join("installed.txt").exists());

        // The destination directory is a separate held handle; the install
        // must appear there rather than through the process cwd.
        let installed_path = destination_dir.join("installed.txt");
        link_exclusive(&staged, &destination_handle, "installed.txt")
            .expect("exclusive cross-directory install");
        let installed = File::open(&installed_path).expect("installed");
        assert_eq!(file_id(&installed), staged_id);
        assert_eq!(
            read(&installed_path).expect("installed bytes"),
            b"STAGED-BYTES"
        );

        link_exclusive(&original, &source_handle, "original.txt")
            .expect("restore link from held original");
        let restored = File::open(&original_path).expect("restored");
        assert_eq!(file_id(&restored), original_id);
        assert_eq!(
            read(&original_path).expect("restored bytes"),
            b"ORIGINAL-BYTES"
        );
        assert_eq!(file_id(&original), original_id);
    }

    #[test]
    fn single_unit_destination_leaves_use_the_native_structure_size() {
        let scratch = Scratch::new("single-unit");
        let source_dir = scratch.path().join("source");
        create_dir_all(&source_dir).expect("source dir");

        let original_path = source_dir.join("original.txt");
        let staged_path = source_dir.join("staged.txt");
        write(&original_path, b"ORIGINAL-BYTES").expect("original");
        write(&staged_path, b"STAGED-BYTES").expect("staged");

        let original = hold(&original_path);
        let staged = hold(&staged_path);
        let directory = held_directory(&source_dir);
        let original_id = file_id(&original);
        let staged_id = file_id(&staged);

        rename_to_quarantine(&original, &directory, "q")
            .expect("single-unit rename destination");
        assert_eq!(
            read(source_dir.join("q")).expect("renamed bytes"),
            b"ORIGINAL-BYTES"
        );
        assert_eq!(
            file_id(
                &File::open(source_dir.join("q")).expect("renamed handle")
            ),
            original_id
        );

        link_exclusive(&staged, &directory, "l")
            .expect("single-unit link destination");
        assert_eq!(
            read(source_dir.join("l")).expect("linked bytes"),
            b"STAGED-BYTES"
        );
        assert_eq!(
            file_id(&File::open(source_dir.join("l")).expect("linked handle")),
            staged_id
        );
    }

    #[test]
    fn leaf_validation_refuses_separators_streams_and_non_leaf_input() {
        for leaf in ["", ".", "..", "a/b", "a\\b", "a:stream", "a/"] {
            assert!(
                matches!(
                    validated_leaf(leaf),
                    Err(HandleMutationError::InvalidLeaf)
                ),
                "{leaf:?} must be refused"
            );
        }
        assert!(validated_leaf("note.txt").is_ok());
    }

    #[test]
    fn disposition_removes_only_the_marked_name_when_the_handle_closes() {
        let scratch = Scratch::new("disposition");
        let held_path = scratch.path().join("held-name.txt");
        let alias_path = scratch.path().join("alias-name.txt");
        write(&held_path, b"HELD-BYTES").expect("held bytes");
        std::fs::hard_link(&held_path, &alias_path).expect("alias link");
        let held_id = path_file_id(&held_path);
        assert_eq!(path_file_id(&alias_path), held_id);

        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&held_path)
            .expect("held handle");
        mark_for_disposition(&held).expect("mark held name");
        assert!(
            held_path.exists(),
            "the marked name remains until its handle closes"
        );
        assert_eq!(read(&alias_path).expect("alias bytes"), b"HELD-BYTES");
        drop(held);
        assert!(!held_path.exists(), "the marked name disappears on close");
        assert_eq!(
            read(&alias_path).expect("alias bytes after close"),
            b"HELD-BYTES"
        );
        assert_eq!(
            path_file_id(&alias_path),
            held_id,
            "the other link keeps the object identity and bytes"
        );
    }

    struct HeldTarget {
        parent: Dir,
        original: File,
        preimage: Vec<u8>,
    }

    fn prepare_target(workspace: &Dir, relative: &str) -> HeldTarget {
        let parsed = WorkspaceRelativePath::parse(relative)
            .expect("target is a workspace-relative path");
        let components = parsed.components();
        let (leaf, directories) =
            components.split_last().expect("target has a leaf");
        let mut current: Option<Dir> = None;
        for component in directories {
            let opened = match current.as_ref() {
                None => workspace.open_dir_nofollow(component),
                Some(directory) => directory.open_dir_nofollow(component),
            };
            let directory = opened.expect("no-follow parent");
            let metadata = directory
                .try_clone()
                .expect("parent clone")
                .into_std_file()
                .metadata()
                .expect("parent metadata");
            assert!(metadata.is_dir());
            assert!(!is_link_or_reparse(&metadata));
            current = Some(directory);
        }
        let parent = current.unwrap_or_else(|| {
            workspace.try_clone().expect("retained root handle")
        });

        let mut options = CapOpenOptions::new();
        options.read(true);
        options.follow(FollowSymlinks::No);
        options.access_mode(
            (AccessMode::GENERIC_READ | AccessMode::DELETE).bits(),
        );
        options.share_mode(ShareMode::FILE_SHARE_READ.bits());
        let mut original = parent
            .open_with(*leaf, &options)
            .expect("held original")
            .into_std();
        let metadata = original.metadata().expect("original metadata");
        assert!(metadata.is_file());
        assert!(!is_link_or_reparse(&metadata));
        let derived = handle_relative_name(workspace, &original)
            .expect("held name is derivable");
        assert_eq!(derived.as_str(), relative);
        assert_eq!(gate_reason(relative, &ReadPolicy::allow_all()), None);

        let BoundedReadOutcome::Complete(preimage) = read_complete_bounded(
            &mut original,
            WORKSPACE_LIMITS.max_read_file_size_bytes,
        )
        .expect("bounded original read") else {
            panic!("original exceeds the workspace read bound");
        };
        original.seek(SeekFrom::Start(0)).expect("original rewind");
        HeldTarget { parent, original, preimage }
    }

    fn stage_replacement(parent: &Dir, leaf: &str, bytes: &[u8]) -> File {
        let parsed = WorkspaceRelativePath::parse(leaf)
            .expect("staged leaf is relative");
        assert_eq!(parsed.components().len(), 1);
        let mut options = CapOpenOptions::new();
        options.read(true);
        options.write(true);
        options.create_new(true);
        options.follow(FollowSymlinks::No);
        options.share_mode(ShareMode::FILE_SHARE_READ.bits());
        let mut file = parent
            .open_with(leaf, &options)
            .expect("exclusive staged file")
            .into_std();
        file.write_all(bytes).expect("staged write");
        file.sync_all().expect("staged sync");
        file.seek(SeekFrom::Start(0)).expect("staged rewind");
        let BoundedReadOutcome::Complete(readback) =
            read_complete_bounded(&mut file, bytes.len())
                .expect("staged readback")
        else {
            panic!("staged readback exceeded the written length");
        };
        assert_eq!(readback, bytes);
        file.seek(SeekFrom::Start(0)).expect("staged rewind");
        file
    }

    fn update_creation(
        relative: &str,
        created_at: &str,
        before: &[u8],
        after: &[u8],
    ) -> CheckpointCreation {
        CheckpointCreation {
            relative_path: relative.to_owned(),
            operation: CheckpointOperation::Update,
            tool_name: "edit".to_owned(),
            created_at: created_at.to_owned(),
            before: CheckpointFileState {
                exists: true,
                sha256: Some(sha256_hex(before)),
                byte_length: Some(before.len() as u64),
            },
            before_bytes: Some(before.to_vec()),
            after: CheckpointFileState {
                exists: true,
                sha256: Some(sha256_hex(after)),
                byte_length: Some(after.len() as u64),
            },
            preview: CheckpointPreview { added_lines: 1, removed_lines: 1 },
        }
    }

    fn checkpoint_preimage(store: &CheckpointStore, id: &str) -> Vec<u8> {
        read(
            store
                .checkpoint_directory(id)
                .expect("checkpoint directory")
                .join("preimage.bin"),
        )
        .expect("checkpoint preimage")
    }

    fn path_file_id(path: &Path) -> u64 {
        file_id(&File::open(path).expect("file identity"))
    }

    #[test]
    fn held_preparation_checkpoint_quarantine_and_link_join() {
        let scratch = Scratch::new("interop");
        let store_scratch = Scratch::new("interop-store");
        let folder = scratch.path().join("allowed").join("sub");
        create_dir_all(&folder).expect("fixture tree");
        let note_path = folder.join("note.txt");
        let control_path = folder.join("control.txt");
        let original = b"ORIGINAL-PREIMAGE\n";
        let replacement = b"REPLACEMENT-BYTES\n";
        write(&note_path, original).expect("original bytes");
        write(&control_path, b"CONTROL-BYTES").expect("control bytes");

        let workspace = Dir::open_ambient_dir(
            scratch.path(),
            cap_std::ambient_authority(),
        )
        .expect("workspace handle");
        let target = prepare_target(&workspace, "allowed/sub/note.txt");
        assert_eq!(target.preimage, original);
        let original_id = file_id(&target.original);
        let control_id = path_file_id(&control_path);

        let staged =
            stage_replacement(&target.parent, "staged.txt", replacement);
        let staged_id = file_id(&staged);
        let parent_file = target
            .parent
            .try_clone()
            .expect("retained parent clone")
            .into_std_file();

        let store =
            open_checkpoint_store(scratch.path(), store_scratch.path())
                .expect("checkpoint store");
        let record = create_checkpoint(
            &store,
            &update_creation(
                "allowed/sub/note.txt",
                "interop-install",
                original,
                replacement,
            ),
        )
        .expect("prepared install checkpoint");
        assert_eq!(record.state, CheckpointState::Prepared);
        assert_eq!(record.before.byte_length, Some(original.len() as u64));
        assert_eq!(record.before.sha256, Some(sha256_hex(original)));
        assert_eq!(record.after.byte_length, Some(replacement.len() as u64));
        assert_eq!(checkpoint_preimage(&store, &record.id), original);

        rename_to_quarantine(&target.original, &parent_file, "quarantine.txt")
            .expect("quarantine the held original");
        assert!(!note_path.exists());
        link_exclusive(&staged, &parent_file, "note.txt")
            .expect("publish the staged object");

        let published = File::open(&note_path).expect("published handle");
        assert_eq!(file_id(&published), staged_id);
        assert_eq!(read(&note_path).expect("published bytes"), replacement);
        let quarantine_path = folder.join("quarantine.txt");
        let quarantined =
            File::open(&quarantine_path).expect("quarantine handle");
        assert_eq!(file_id(&quarantined), original_id);
        assert_eq!(
            read(&quarantine_path).expect("quarantine bytes"),
            original
        );
        assert_eq!(file_id(&target.original), original_id);
        assert_eq!(
            read(&control_path).expect("control bytes"),
            b"CONTROL-BYTES"
        );
        assert_eq!(path_file_id(&control_path), control_id);
        assert_eq!(checkpoint_preimage(&store, &record.id), original);

        let applied = store
            .mark_state(&record.id, CheckpointTerminalState::Applied)
            .expect("finalize the checkpoint");
        assert_eq!(applied.state, CheckpointState::Applied);
        let reopened =
            open_checkpoint_store(scratch.path(), store_scratch.path())
                .expect("reopened checkpoint store");
        let loaded = reopened
            .load_metadata(&record.id)
            .expect("reopened install record");
        assert_eq!(loaded.checkpoint, applied);
        assert_eq!(checkpoint_preimage(&reopened, &record.id), original);

        // A prepared checkpoint and the quarantined original stay
        // recoverable when the install is declined; a newer target at the
        // original leaf is not overwritten.
        let declined_path = folder.join("declined.txt");
        let declined_original = b"DECLINED-PREIMAGE\n";
        let declined_replacement = b"DECLINED-REPLACEMENT\n";
        write(&declined_path, declined_original).expect("declined original");
        let declined_target =
            prepare_target(&workspace, "allowed/sub/declined.txt");
        assert_eq!(declined_target.preimage, declined_original);
        let declined_id = file_id(&declined_target.original);
        let declined_staged = stage_replacement(
            &declined_target.parent,
            "declined-staged.txt",
            declined_replacement,
        );
        let declined_staged_id = file_id(&declined_staged);
        let declined_parent_file = declined_target
            .parent
            .try_clone()
            .expect("declined parent clone")
            .into_std_file();
        let declined_record = create_checkpoint(
            &store,
            &update_creation(
                "allowed/sub/declined.txt",
                "interop-declined",
                declined_original,
                declined_replacement,
            ),
        )
        .expect("prepared declined checkpoint");
        rename_to_quarantine(
            &declined_target.original,
            &declined_parent_file,
            "declined-quarantine.txt",
        )
        .expect("quarantine declined original");
        drop(declined_target.original);
        assert!(!declined_path.exists());
        write(&declined_path, b"NEWER-TARGET\n")
            .expect("newer target after decline");
        assert_eq!(
            read(&declined_path).expect("newer target bytes"),
            b"NEWER-TARGET\n"
        );
        let declined_quarantine = folder.join("declined-quarantine.txt");
        assert_eq!(
            file_id(
                &File::open(&declined_quarantine)
                    .expect("declined quarantine handle")
            ),
            declined_id
        );
        assert_eq!(
            read(&declined_quarantine).expect("declined quarantine bytes"),
            declined_original
        );
        assert_eq!(
            path_file_id(&folder.join("declined-staged.txt")),
            declined_staged_id
        );
        let declined_loaded = reopened
            .load_metadata(&declined_record.id)
            .expect("reopened declined record");
        assert_eq!(
            declined_loaded.checkpoint.state,
            CheckpointState::Prepared
        );
        assert_eq!(
            checkpoint_preimage(&reopened, &declined_record.id),
            declined_original
        );
        assert_eq!(
            read(&control_path).expect("control bytes after decline"),
            b"CONTROL-BYTES"
        );
    }

    /// Test-only Host route for one prepared existing-file edit.
    ///
    /// The tool and its exact-file grant are private to this test module.
    /// Product scoped Edit stays unavailable; this fixture only exercises
    /// the reviewed prepared-approval gate through `SiralosApplication`.
    mod scoped_host {
        use super::super::{link_exclusive, rename_to_quarantine};
        use super::{
            Scratch, checkpoint_preimage, file_id, prepare_target,
            stage_replacement, update_creation,
        };
        use crate::workspace::checkpoint::{
            CheckpointStore, open_checkpoint_store,
        };
        use crate::workspace::checkpoint_lifecycle::checkpoint_capacity;
        use crate::workspace::fs::{
            BoundedReadOutcome, read_complete_bounded,
        };
        use crate::workspace::{CheckpointCreation, create_checkpoint};
        use cap_std::fs::Dir;
        use serde_json::{Value, json};
        use siralos_core::identity::sha256_hex;
        use siralos_core::provider::{
            CancellationSignal, ConversationItem, ModelEvent, ModelProvider,
            ModelRequest, ProviderEvent, ToolCallInput, ToolDefinition,
            ToolExecutionResult,
        };
        use siralos_core::tool::permission::{
            PermissionDecision, PermissionPolicy, PermissionRule, PolicyRule,
            ReadPolicy, ReadRule, ReadRuleScope,
        };
        use siralos_core::tool::{
            ApprovalPreparation, ApprovalPreview, ApprovalRequest,
            ApprovalVerdict, CapabilityId, PreparedAction,
            SharedApprovalResolver, SiralosApplication, Tool, ToolLoopEvent,
            ToolRegistry,
        };
        use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
        use siralos_core::workspace::checkpoint::{
            CheckpointState, CheckpointTerminalState,
        };
        use siralos_core::workspace::path::WorkspaceRelativePath;
        use std::cell::{Cell, RefCell};
        use std::fs::{File, create_dir_all, read, write};
        use std::path::{Path, PathBuf};
        use std::rc::Rc;
        use std::sync::atomic::{AtomicU64, Ordering};
        use winx::winapi_util::file::information;

        #[derive(Default)]
        struct ScopedEditState {
            prepared: RefCell<Option<(ApprovalPreview, String)>>,
            reviewer_requests: RefCell<Vec<ApprovalRequest>>,
        }

        struct ScopedEditTool {
            root: PathBuf,
            store: CheckpointStore,
            read_scope: ReadPolicy,
            edit_scope: ReadPolicy,
            capability: CapabilityId,
            state: Rc<ScopedEditState>,
        }

        impl ScopedEditTool {
            fn new(
                root: &Path,
                store: CheckpointStore,
                read_scope: ReadPolicy,
                edit_scope: ReadPolicy,
                state: Rc<ScopedEditState>,
            ) -> Self {
                Self {
                    root: root.to_path_buf(),
                    store,
                    read_scope,
                    edit_scope,
                    capability: CapabilityId::parse("workspace.write")
                        .expect("workspace.write is valid"),
                    state,
                }
            }
        }

        impl Tool for ScopedEditTool {
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: "scoped.edit".to_owned(),
                    description:
                        "Test-only prepared edit of one exact existing file."
                            .to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "required": ["path", "replacement"],
                        "properties": {
                            "path": {"type": "string"},
                            "replacement": {"type": "string"}
                        }
                    }),
                }
            }

            fn capability(&self) -> &CapabilityId {
                &self.capability
            }

            fn requires_approval(&self) -> bool {
                true
            }

            fn approval_preview(
                &self,
                _input: &Value,
            ) -> Option<ApprovalPreview> {
                None
            }

            fn prepare_approval(
                &self,
                input: &Value,
                _cancellation: CancellationSignal<'_>,
            ) -> ApprovalPreparation {
                let path = input
                    .get("path")
                    .and_then(Value::as_str)
                    .expect("test input has a path");
                let replacement = input
                    .get("replacement")
                    .and_then(Value::as_str)
                    .expect("test input has a replacement");
                let relative = WorkspaceRelativePath::parse(path)
                    .expect("test input path is workspace-relative");
                let fold = cfg!(windows);
                if !matches!(
                    self.read_scope.decide(&relative, fold),
                    PermissionDecision::Allow
                ) {
                    return ApprovalPreparation::Refused(
                        "Read path is outside the synthetic scope.".to_owned(),
                    );
                }
                if !matches!(
                    self.edit_scope.decide(&relative, fold),
                    PermissionDecision::Allow
                ) {
                    return ApprovalPreparation::Refused(
                        "Edit path is denied by the default-deny scope."
                            .to_owned(),
                    );
                }
                let replacement = replacement.as_bytes();

                let workspace = Dir::open_ambient_dir(
                    &self.root,
                    cap_std::ambient_authority(),
                )
                .expect("workspace handle");
                let target = prepare_target(&workspace, relative.as_str());

                let identity = file_identity(&target.original);
                let nonce = scoped_nonce();
                let leaf = relative
                    .components()
                    .last()
                    .expect("validated path has a leaf")
                    .to_string();
                let staged_leaf =
                    format!("staged-{}-{nonce}.txt", std::process::id());
                let quarantine_leaf =
                    format!("quarantine-{}-{nonce}.txt", std::process::id());
                let created_at = format!("scoped-host-{nonce}");
                let creation = update_creation(
                    relative.as_str(),
                    &created_at,
                    &target.preimage,
                    replacement,
                );
                let before_sha =
                    creation.before.sha256.clone().unwrap_or_default();
                let before_len =
                    creation.before.byte_length.unwrap_or_default();
                let after_sha =
                    creation.after.sha256.clone().unwrap_or_default();
                let after_len = creation.after.byte_length.unwrap_or_default();
                let preview = ApprovalPreview {
                    title: format!("edit {}", relative.as_str()),
                    lines: vec![
                        format!("path: {}", relative.as_str()),
                        format!("file-id: {}:{}", identity.0, identity.1),
                        format!("before: {before_sha} ({before_len} bytes)"),
                        format!("after: {after_sha} ({after_len} bytes)"),
                    ],
                };
                let binding = format!(
                    "path={}\nidentity={}:{}\nbefore={before_sha}:{before_len}\nafter={after_sha}:{after_len}",
                    relative.as_str(),
                    identity.0,
                    identity.1
                );
                *self.state.prepared.borrow_mut() =
                    Some((preview.clone(), binding.clone()));
                ApprovalPreparation::Prepared(Box::new(ScopedEditAction {
                    parent: target.parent,
                    original: target.original,
                    preimage: target.preimage,
                    replacement: replacement.to_vec(),
                    relative: relative.as_str().to_owned(),
                    leaf,
                    staged_leaf,
                    quarantine_leaf,
                    store: self.store.clone(),
                    creation,
                    preview,
                    binding,
                }))
            }

            fn execute(
                &self,
                _input: &Value,
                _cancellation: CancellationSignal<'_>,
            ) -> ToolExecutionResult {
                ToolExecutionResult::Failed {
                    message: "the legacy execute route must not run"
                        .to_owned(),
                }
            }
        }

        struct ScopedEditAction {
            parent: Dir,
            original: File,
            preimage: Vec<u8>,
            replacement: Vec<u8>,
            relative: String,
            leaf: String,
            staged_leaf: String,
            quarantine_leaf: String,
            store: CheckpointStore,
            creation: CheckpointCreation,
            preview: ApprovalPreview,
            binding: String,
        }

        impl PreparedAction for ScopedEditAction {
            fn preview(&self) -> ApprovalPreview {
                self.preview.clone()
            }

            fn binding(&self) -> String {
                self.binding.clone()
            }

            fn execute(
                self: Box<Self>,
                cancellation: CancellationSignal<'_>,
            ) -> ToolExecutionResult {
                if cancellation.is_cancelled() {
                    return ToolExecutionResult::Cancelled {
                        message:
                            "The prepared action was cancelled before execution."
                                .to_owned(),
                    };
                }
                let staged = stage_replacement(
                    &self.parent,
                    &self.staged_leaf,
                    &self.replacement,
                );
                let parent_file = self
                    .parent
                    .try_clone()
                    .expect("retained prepared parent")
                    .into_std_file();
                let record = create_checkpoint(&self.store, &self.creation)
                    .expect("prepared checkpoint");
                rename_to_quarantine(
                    &self.original,
                    &parent_file,
                    &self.quarantine_leaf,
                )
                .expect("held original quarantine");
                link_exclusive(&staged, &parent_file, &self.leaf)
                    .expect("exclusive staged publish");

                let published = read_parent_file(&self.parent, &self.leaf);
                let quarantined =
                    read_parent_file(&self.parent, &self.quarantine_leaf);
                assert_eq!(
                    file_identity(&published.0),
                    file_identity(&staged),
                    "published identity must be the staged object"
                );
                assert_eq!(
                    published.1, self.replacement,
                    "published bytes must be the replacement"
                );
                assert_eq!(
                    file_identity(&quarantined.0),
                    file_identity(&self.original),
                    "quarantined identity must be the held original"
                );
                assert_eq!(
                    quarantined.1, self.preimage,
                    "quarantined bytes must be the preimage"
                );
                assert_eq!(
                    checkpoint_preimage(&self.store, &record.id),
                    self.preimage,
                    "checkpoint preimage must be the held preimage"
                );
                self.store
                    .mark_state(&record.id, CheckpointTerminalState::Applied)
                    .expect("finalized checkpoint");
                let summary = format!(
                    "edited {} through the prepared approval route",
                    self.relative
                );
                ToolExecutionResult::Success {
                    output: json!({
                        "checkpoint": record.id,
                        "path": self.relative,
                        "bytes": self.replacement.len(),
                        "quarantine": self.quarantine_leaf
                    }),
                    summary,
                }
            }
        }

        fn file_identity(file: &File) -> (u64, u64) {
            let info = information(file).expect("file identity");
            (info.volume_serial_number(), info.file_index())
        }

        fn read_parent_file(parent: &Dir, leaf: &str) -> (File, Vec<u8>) {
            let mut file =
                parent.open(leaf).expect("reopen through parent").into_std();
            let BoundedReadOutcome::Complete(bytes) = read_complete_bounded(
                &mut file,
                WORKSPACE_LIMITS.max_read_file_size_bytes,
            )
            .expect("bounded verification read") else {
                panic!("verification bytes exceed the read bound");
            };
            (file, bytes)
        }

        fn scoped_nonce() -> u64 {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            NEXT.fetch_add(1, Ordering::Relaxed)
        }

        fn scope_with(paths: &[&str]) -> ReadPolicy {
            ReadPolicy::new(
                PermissionRule::Deny,
                paths.iter().map(|path| ReadRule {
                    path: WorkspaceRelativePath::parse(path)
                        .expect("exact scope path"),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Allow,
                }),
            )
        }

        fn scope_allows(scope: &ReadPolicy, path: &str) -> bool {
            let path = WorkspaceRelativePath::parse(path).expect("scope path");
            matches!(
                scope.decide(&path, cfg!(windows)),
                PermissionDecision::Allow
            )
        }

        fn write_capability() -> CapabilityId {
            CapabilityId::parse("workspace.write")
                .expect("workspace.write is valid")
        }

        struct ScriptProvider {
            turns: Vec<Vec<ProviderEvent>>,
            next: Cell<usize>,
        }

        impl ScriptProvider {
            fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
                Self { turns, next: Cell::new(0) }
            }
        }

        impl ModelProvider for ScriptProvider {
            type Stream<'a>
                = std::vec::IntoIter<ProviderEvent>
            where
                Self: 'a;

            fn id(&self) -> &str {
                "scoped-host-script"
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

        fn completed() -> ProviderEvent {
            ProviderEvent::Event(ModelEvent::Completed)
        }

        fn proposed_call(
            call_id: &str,
            tool_name: &str,
            input: Value,
        ) -> ProviderEvent {
            ProviderEvent::Event(ModelEvent::ToolCall {
                call_id: call_id.to_owned(),
                tool_name: tool_name.to_owned(),
                input: ToolCallInput::from_value(input),
            })
        }

        fn drive(
            app: &mut SiralosApplication<'_, ScriptProvider>,
        ) -> Vec<ToolLoopEvent> {
            let mut events = Vec::new();
            while let Some(event) = app.poll_event() {
                events.push(event);
            }
            events
        }

        fn tool_result<'a>(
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

        #[test]
        fn prepared_host_route_edits_one_exact_file_and_denies_the_edit_scope()
        {
            let scratch = Scratch::new("scoped-host");
            let store_scratch = Scratch::new("scoped-host-store");
            let folder = scratch.path().join("allowed");
            create_dir_all(&folder).expect("fixture tree");
            let note_path = folder.join("note.txt");
            let other_path = folder.join("other.txt");
            let original = b"ORIGINAL-PREIMAGE\n";
            let replacement = b"REPLACEMENT-BYTES\n";
            let other = b"UNTOUCHED-OTHER\n";
            write(&note_path, original).expect("note bytes");
            write(&other_path, other).expect("other bytes");
            let before_id =
                file_id(&File::open(&note_path).expect("original identity"));
            let other_id =
                file_id(&File::open(&other_path).expect("other identity"));

            // Test-only reuse of the existing component path evaluator:
            // Read sees both files, Edit is default-deny except one exact
            // file. Product Edit still has no scoped route.
            let read_scope =
                scope_with(&["allowed/note.txt", "allowed/other.txt"]);
            let edit_scope = scope_with(&["allowed/note.txt"]);
            assert!(scope_allows(&read_scope, "allowed/note.txt"));
            assert!(scope_allows(&read_scope, "allowed/other.txt"));
            assert!(scope_allows(&edit_scope, "allowed/note.txt"));
            assert!(
                !scope_allows(&edit_scope, "allowed/other.txt"),
                "Edit is default-deny outside the exact grant"
            );

            let store =
                open_checkpoint_store(scratch.path(), store_scratch.path())
                    .expect("checkpoint store");
            let state = Rc::new(ScopedEditState::default());
            let tool = ScopedEditTool::new(
                scratch.path(),
                store.clone(),
                read_scope,
                edit_scope,
                state.clone(),
            );
            let registry =
                ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                    .expect("tool registry");
            let denied = json!({
                "path": "allowed/other.txt",
                "replacement": "MUST-NOT-WRITE\n"
            });
            let allowed = json!({
                "path": "allowed/note.txt",
                "replacement": "REPLACEMENT-BYTES\n"
            });
            let provider = ScriptProvider::new(vec![
                vec![
                    proposed_call("denied", "scoped.edit", denied),
                    completed(),
                ],
                vec![completed()],
                vec![
                    proposed_call("allowed", "scoped.edit", allowed),
                    completed(),
                ],
                vec![completed()],
            ]);
            let policy = PermissionPolicy::from_rules([PolicyRule {
                capability: write_capability(),
                rule: PermissionRule::Ask,
            }]);
            let mut app = SiralosApplication::new(
                &provider, &registry, policy, None, None,
            );
            let reviewer_state = state.clone();
            app.set_approval_resolver(SharedApprovalResolver::new(
                move |request| {
                    let prepared = reviewer_state.prepared.borrow();
                    let (preview, _) = prepared
                        .as_ref()
                        .expect("a prepared action must be under review");
                    assert_eq!(
                        &request.preview, preview,
                        "the reviewer sees the prepared preview"
                    );
                    reviewer_state
                        .reviewer_requests
                        .borrow_mut()
                        .push(request.clone());
                    ApprovalVerdict::Approve
                },
            ))
            .expect("approval resolver");

            app.send_prompt("try the unshared edit".to_owned())
                .expect("first prompt");
            let first_events = drive(&mut app);
            assert!(first_events.iter().any(|event| matches!(
                event,
                ToolLoopEvent::ResponseCompleted
            )));
            assert!(matches!(
                tool_result(app.history(), "denied"),
                ToolExecutionResult::Denied { message }
                    if message.contains("could not prepare an exact action")
                        && message.contains("Edit path is denied")
            ));
            assert_eq!(read(&other_path).expect("other bytes"), other);
            assert_eq!(
                file_id(&File::open(&other_path).expect("other handle")),
                other_id
            );
            assert_eq!(
                checkpoint_capacity(&store)
                    .expect("checkpoint capacity")
                    .checkpoints,
                0
            );
            assert!(state.reviewer_requests.borrow().is_empty());
            assert!(state.prepared.borrow().is_none());

            app.send_prompt("apply the exact edit".to_owned())
                .expect("second prompt");
            let second_events = drive(&mut app);
            assert!(second_events.iter().any(|event| matches!(
                event,
                ToolLoopEvent::ResponseCompleted
            )));
            let output = match tool_result(app.history(), "allowed") {
                ToolExecutionResult::Success { output, .. } => output.clone(),
                other => {
                    panic!("the prepared edit must succeed: {other:?}")
                }
            };
            assert_eq!(read(&note_path).expect("note bytes"), replacement);
            assert_eq!(read(&other_path).expect("other bytes"), other);
            assert_eq!(
                checkpoint_capacity(&store)
                    .expect("checkpoint capacity")
                    .checkpoints,
                1
            );
            assert_eq!(state.reviewer_requests.borrow().len(), 1);
            let id = output["checkpoint"].as_str().expect("checkpoint id");
            let record = store.get(id).expect("stored checkpoint");
            assert_eq!(record.state, CheckpointState::Applied);
            assert_eq!(checkpoint_preimage(&store, id), original);
            let quarantine = folder
                .join(output["quarantine"].as_str().expect("quarantine leaf"));
            assert_eq!(read(&quarantine).expect("quarantine bytes"), original);
            assert_eq!(
                file_id(&File::open(&quarantine).expect("quarantine handle")),
                before_id
            );
            assert_ne!(
                file_id(&File::open(&note_path).expect("published handle")),
                before_id
            );

            let prepared = state.prepared.borrow();
            let (preview, binding) =
                prepared.as_ref().expect("prepared snapshot");
            assert_eq!(preview.title, "edit allowed/note.txt");
            assert!(
                preview
                    .lines
                    .iter()
                    .any(|line| line == "path: allowed/note.txt")
            );
            assert!(
                preview.lines.iter().any(|line| line.starts_with("file-id: "))
            );
            assert!(
                preview.lines.iter().any(|line| line.starts_with("before: "))
            );
            assert!(
                preview.lines.iter().any(|line| line.starts_with("after: "))
            );
            assert!(binding.contains("identity="));
            assert!(binding.contains(&format!(
                "before={}:{}",
                sha256_hex(original),
                original.len()
            )));
            assert!(binding.contains(&format!(
                "after={}:{}",
                sha256_hex(replacement),
                replacement.len()
            )));
            assert_eq!(&state.reviewer_requests.borrow()[0].preview, preview);

            let reopened =
                open_checkpoint_store(scratch.path(), store_scratch.path())
                    .expect("reopened checkpoint store");
            assert_eq!(
                reopened.get(id).expect("reopened checkpoint").state,
                CheckpointState::Applied
            );
            assert_eq!(checkpoint_preimage(&reopened, id), original);
        }
    }
}
