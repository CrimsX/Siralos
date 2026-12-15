//! The external-effects seam for self activation and rollback.
//!
//! The orchestrator decides every ordering and refusal; this seam performs the
//! file and process effects it needs. [HostSeam] is the production
//! implementation: it uses `std::fs` for regular files and the existing
//! [crate::self_build::HostSeam] health check for one binary. A test can
//! substitute its own seam to fail a health check, a rename, or a record write
//! without touching a real installation.
//!
//! Every move refuses an existing destination atomically, so a swap never
//! replaces a newer object. On Windows [HostSeam] calls the audited no-replace
//! native rename (`NtSetInformationFile` with `ReplaceIfExists = false`) on a
//! retained source handle and a retained parent-directory handle. On Unix it
//! publishes an exclusive hard link (which fails atomically when the
//! destination exists) and then unlinks the source; a process killed inside
//! that two-step move can leave both names, each holding the complete bytes.
//! The measurement behind the swap discipline is recorded in [super] and in
//! `docs/development/SELF_UPDATE.md`.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use siralos_core::identity::Sha256;

use crate::atomic::stage_atomic;
use crate::self_build::{
    BuildSeam as _, HealthReport, HostSeam as BuildHostSeam, SeamFault,
};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

/// One observed regular file: exact byte length and SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFacts {
    bytes: u64,
    digest: String,
}

impl FileFacts {
    pub(crate) fn new(bytes: u64, digest: String) -> Self {
        Self { bytes, digest }
    }

    /// The exact byte length.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The lowercase hexadecimal SHA-256 digest.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// What exists at one path without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// Nothing exists at the path.
    Absent,
    /// A regular file that is not a link or reparse point.
    Regular {
        /// The exact byte length.
        bytes: u64,
    },
    /// A directory, link, reparse point, or other special object.
    Other,
}

/// The file and process effects one activation or rollback uses.
pub trait ActivateSeam {
    /// What exists at one path, without following a link.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the path cannot be inspected.
    fn file_state(&self, path: &Path) -> Result<FileState, SeamFault>;

    /// Whether one path is a real directory (not a link or reparse point).
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the path cannot be inspected.
    fn is_directory(&self, path: &Path) -> Result<bool, SeamFault>;

    /// Read at most `max_bytes` from one regular file; absent is `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the path is unreadable, not a regular file,
    /// or larger than the bound.
    fn read_bounded(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, SeamFault>;

    /// Hash one regular file without loading it whole.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the path is missing, not a regular file,
    /// unreadable, or larger than `max_bytes`.
    fn hash_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault>;

    /// Copy one regular file to a new path, hashing the bytes written.
    ///
    /// The destination is claimed with an exclusive create; an existing
    /// destination refuses the copy. A failed copy leaves whatever was written
    /// at the unique destination rather than deleting a possibly substituted
    /// object.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the source is not a regular file within the
    /// bound, the destination already exists, or the copy cannot be completed.
    fn copy_new(
        &self,
        source: &Path,
        destination: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault>;

    /// Atomically replace one small state file with the exact bytes.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the parent cannot be created or the atomic
    /// replacement fails.
    fn write_atomic(&self, path: &Path, bytes: &[u8])
    -> Result<(), SeamFault>;

    /// Move one regular file to a destination that must be absent, refusing
    /// an existing destination atomically rather than replacing it.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the source is not a regular file, the
    /// destination already exists, or the move fails.
    fn rename_new(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault>;

    /// Create one directory and its missing ancestors.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the directory cannot be created.
    fn create_dir_all(&self, path: &Path) -> Result<(), SeamFault>;

    /// The SHA-256 key of one canonical installation path.
    ///
    /// The parent directory is canonicalized without following the installed
    /// file, the installed file name is kept, and the platform path bytes are
    /// hashed, so two installations with the same file name in different
    /// directories get different keys and the same installation gets the same
    /// key whether its file is present or temporarily absent.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the installation has no parent or name or
    /// the parent cannot be canonicalized.
    fn installation_key(
        &self,
        installation: &Path,
    ) -> Result<String, SeamFault>;

    /// Direct child directories of one root with their modification times.
    ///
    /// A missing root is an empty list. Links, reparse points, and files are
    /// not returned.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the root cannot be enumerated.
    fn stage_directories(
        &self,
        root: &Path,
    ) -> Result<Vec<(PathBuf, SystemTime)>, SeamFault>;

    /// Health-check one binary: version, help, and one headless turn.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when any check fails or cannot run.
    fn health(
        &self,
        binary: &Path,
        workspace: &Path,
        home: &Path,
    ) -> Result<HealthReport, SeamFault>;
}

/// The production seam: real files and the real siralos health check.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostSeam;

fn fault(check: &'static str) -> SeamFault {
    SeamFault::new(check)
}

impl ActivateSeam for HostSeam {
    fn file_state(&self, path: &Path) -> Result<FileState, SeamFault> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Ok(FileState::Absent)
            }
            Err(_) => Err(fault("file_state")),
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_file() {
                    Ok(FileState::Other)
                } else {
                    Ok(FileState::Regular { bytes: metadata.len() })
                }
            }
        }
    }

    fn is_directory(&self, path: &Path) -> Result<bool, SeamFault> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(_) => Err(fault("is_directory")),
            Ok(metadata) => {
                Ok(metadata.is_dir() && !is_link_or_reparse(&metadata))
            }
        }
    }

    fn read_bounded(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, SeamFault> {
        let metadata = match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(_) => return Err(fault("read")),
            Ok(metadata) => metadata,
        };
        if is_link_or_reparse(&metadata)
            || !metadata.is_file()
            || metadata.len() > u64::try_from(max_bytes).unwrap_or(u64::MAX)
        {
            return Err(fault("read"));
        }
        match read_complete_file_bounded(path, max_bytes) {
            BoundedFileRead::Complete(bytes) => Ok(Some(bytes)),
            BoundedFileRead::TooLarge
            | BoundedFileRead::NotReadable
            | BoundedFileRead::IoError(_) => Err(fault("read")),
        }
    }

    fn hash_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        let metadata =
            fs::symlink_metadata(path).map_err(|_| fault("hash"))?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(fault("hash"));
        }
        let declared = metadata.len();
        let bound = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if declared > bound {
            return Err(fault("hash"));
        }
        let mut file = File::open(path).map_err(|_| fault("hash"))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let read = file.read(&mut buffer).map_err(|_| fault("hash"))?;
            if read == 0 {
                break;
            }
            total =
                total.checked_add(read as u64).ok_or_else(|| fault("hash"))?;
            if total > bound {
                return Err(fault("hash"));
            }
            hasher.update(&buffer[..read]);
        }
        if total != declared {
            return Err(fault("hash"));
        }
        Ok(FileFacts::new(total, hasher.finish()))
    }

    fn copy_new(
        &self,
        source: &Path,
        destination: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        let metadata =
            fs::symlink_metadata(source).map_err(|_| fault("copy"))?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(fault("copy"));
        }
        let declared = metadata.len();
        let bound = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if declared > bound {
            return Err(fault("copy"));
        }
        #[cfg(unix)]
        let permissions = metadata.permissions();
        let mut input = File::open(source).map_err(|_| fault("copy"))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|_| fault("copy"))?;
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let result = (|| -> Result<(), SeamFault> {
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read =
                    input.read(&mut buffer).map_err(|_| fault("copy"))?;
                if read == 0 {
                    break;
                }
                total = total
                    .checked_add(read as u64)
                    .ok_or_else(|| fault("copy"))?;
                if total > bound {
                    return Err(fault("copy"));
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|_| fault("copy"))?;
                hasher.update(&buffer[..read]);
            }
            output.sync_all().map_err(|_| fault("copy"))?;
            #[cfg(unix)]
            {
                fs::set_permissions(destination, permissions)
                    .map_err(|_| fault("copy"))?;
            }
            Ok(())
        })();
        drop(output);
        result?;
        if total != declared {
            return Err(fault("copy"));
        }
        Ok(FileFacts::new(total, hasher.finish()))
    }

    fn write_atomic(
        &self,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), SeamFault> {
        let parent = path.parent().ok_or_else(|| fault("write"))?;
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or_else(|| fault("write"))?;
        fs::create_dir_all(parent).map_err(|_| fault("write"))?;
        let staged = stage_atomic(
            parent,
            name,
            ".installation-record",
            bytes,
            Some(0o600),
        )
        .map_err(|_| fault("write"))?;
        staged.commit().map_err(|_| fault("write"))
    }

    fn rename_new(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        match self.file_state(source)? {
            FileState::Regular { .. } => {}
            FileState::Absent | FileState::Other => {
                return Err(fault("rename"));
            }
        }
        #[cfg(windows)]
        {
            use crate::workspace::handle_mutation::rename_to_quarantine;
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Foundation::GENERIC_READ;
            use windows_sys::Win32::Storage::FileSystem::{
                DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
                FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            let parent =
                destination.parent().ok_or_else(|| fault("rename"))?;
            let leaf = destination
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .ok_or_else(|| fault("rename"))?;
            let source_file = OpenOptions::new()
                .read(true)
                .access_mode(GENERIC_READ | DELETE)
                .share_mode(
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                )
                .open(source)
                .map_err(|_| fault("rename"))?;
            let parent_file = OpenOptions::new()
                .read(true)
                .access_mode(GENERIC_READ)
                .share_mode(
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                )
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(parent)
                .map_err(|_| fault("rename"))?;
            rename_to_quarantine(&source_file, &parent_file, leaf)
                .map_err(|_| fault("rename"))?;
            Ok(())
        }
        #[cfg(unix)]
        {
            fs::hard_link(source, destination).map_err(|_| fault("rename"))?;
            fs::remove_file(source).map_err(|_| fault("rename"))?;
            Ok(())
        }
        #[cfg(not(any(windows, unix)))]
        {
            if self.file_state(destination)? != FileState::Absent {
                return Err(fault("rename"));
            }
            fs::rename(source, destination).map_err(|_| fault("rename"))
        }
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), SeamFault> {
        fs::create_dir_all(path).map_err(|_| fault("create_dir"))
    }

    fn installation_key(
        &self,
        installation: &Path,
    ) -> Result<String, SeamFault> {
        let parent = installation.parent().ok_or_else(|| fault("key"))?;
        let name = installation.file_name().ok_or_else(|| fault("key"))?;
        let canonical_parent =
            fs::canonicalize(parent).map_err(|_| fault("key"))?;
        let full = canonical_parent.join(name);
        let mut hasher = Sha256::new();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            for unit in full.as_os_str().encode_wide() {
                hasher.update(&unit.to_le_bytes());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            hasher.update(full.as_os_str().as_bytes());
        }
        #[cfg(not(any(windows, unix)))]
        {
            hasher.update(full.as_os_str().to_string_lossy().as_bytes());
        }
        Ok(hasher.finish())
    }

    fn stage_directories(
        &self,
        root: &Path,
    ) -> Result<Vec<(PathBuf, SystemTime)>, SeamFault> {
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(_) => return Err(fault("stage_directories")),
        };
        let mut directories = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| fault("stage_directories"))?;
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                continue;
            }
            let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
            directories.push((path, modified));
        }
        directories.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(directories)
    }

    fn health(
        &self,
        binary: &Path,
        workspace: &Path,
        home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        BuildHostSeam.health(binary, workspace, home)
    }
}
