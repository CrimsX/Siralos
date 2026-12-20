//! Atomic staged replacement of single-owner host files (W4.3).
//!
//! Six production writers had grown the same algorithm by copy: stage the bytes in
//! a temporary file beside the target, check that the target is a regular file,
//! rename over it, and clean the temporary up on every failure. This module is
//! that algorithm once.
//!
//! **What the mechanism guarantees.** The temporary pathname is initially claimed
//! in the target's own directory with `create_new` (O_EXCL), so it is on the same
//! filesystem and cannot start as a symlink planted at the nonce path. The bytes are
//! flushed with `sync_all` before the swap, so a crash cannot leave a truncated
//! replacement of a file whose digest gates identity. The swap itself is
//! `std::fs::rename`, which replaces the directory entry atomically.
//!
//! **What it does not guarantee.** The created file handle is retained and its
//! identity evidence is checked against the staged pathname immediately before
//! the swap, and the parent directory's retained identity (canonical path plus
//! device/inode where the platform has one) is checked in the same breath; an
//! observed mismatch on either is refused with no retry, and the substituted
//! object is left alone by cleanup. `std::fs::rename` still takes a pathname,
//! however, so a same-user process can substitute between that final check and
//! the rename itself, and on targets without a stable file index a same-path
//! directory replacement is not detectable. Those residuals are documented,
//! not closed. On non-Unix targets the
//! std metadata snapshot is length plus modification time rather than a native
//! file index, so it is useful defense in depth but not a cryptographic identity
//! proof. The target preconditions are likewise pathname-based. This is defense
//! in depth for these single-owner host files, not a handle-relative identity-bound
//! commit primitive.
//!
//! **Permissions.** On Unix a staged file is created with mode `0600` unless the
//! caller supplies another mode. A replacement therefore adopts the staged file's
//! permissions rather than the replaced file's.
//!
//! **Platform.** Directory-entry replacement is atomic on the filesystems this
//! product targets. On Windows, replacement can fail when an open handle does not
//! permit delete/rename sharing; that surfaces as a typed replacement failure
//! rather than a silent write.

use std::fs::{File, OpenOptions, remove_file, rename, symlink_metadata};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use crate::workspace::fs::{FileIdentity, capture_file_identity};

/// Maximum content bytes accepted by [`stage_atomic`] and by the
/// commit-time compare-and-swap and staged revalidation reads.
///
/// One bound serves both local caps so content this writer accepts can
/// always be verified at commit. Larger content is refused with
/// [`AtomicWriteFailure::StagedTooLarge`] before any staged file exists.
pub const MAX_ATOMIC_CONTENT_BYTES: usize = 16 * 1024 * 1024;

/// Monotonic component of a staged file name, so two stages in the same
/// nanosecond still differ.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Why an atomic replacement failed.
///
/// Every variant names the path it failed on, so a caller can map it into its own
/// error type without guessing which step failed.
pub enum AtomicWriteFailure {
    /// The staged bytes could not be written, a staged name could not be claimed
    /// after one retry, or identity evidence could not be captured.
    Staged {
        /// The staged path that could not be created or written.
        path: PathBuf,
        /// The underlying failure.
        source: std::io::Error,
    },
    /// The content exceeds [`MAX_ATOMIC_CONTENT_BYTES`] and could never be
    /// verified at commit, so staging is refused before any temporary file
    /// is created.
    StagedTooLarge {
        /// The target the oversized content was intended for.
        path: PathBuf,
        /// The rejected content length in bytes.
        length: usize,
        /// The maximum accepted content length in bytes.
        max: usize,
    },
    /// The staged pathname no longer matches the retained identity evidence for
    /// the file created by [`stage_atomic`], so replacement was refused before
    /// rename.
    StagedIdentityUnverifiable {
        /// The staged path whose retained identity evidence did not match.
        path: PathBuf,
    },
    /// The target exists and is a symlink or not a regular file.
    TargetIsNotARegularFile {
        /// The refused target.
        path: PathBuf,
    },
    /// The target changed after the caller observed its digest.
    TargetChanged {
        /// The target whose identity no longer matched.
        path: PathBuf,
    },
    /// The parent directory no longer matches the identity captured
    /// when the replacement was staged (renamed away, replaced, or
    /// swapped for a link). The rename is refused before it runs;
    /// nothing is written and nothing is retried.
    ParentChanged {
        /// The target whose parent directory changed.
        path: PathBuf,
    },
    /// Resolution returned a path that no longer names the request:
    /// the same directory object under a new name (a rename landing
    /// inside canonicalization) or a link whose inside-workspace
    /// target carries another name. The mutation is refused before
    /// staging so the approval stays bound to the requested path.
    /// Unlike [`AtomicWriteFailure::ParentChanged`], this never
    /// claims a directory changed: the object may be untouched.
    RequestedNameMismatch {
        /// The resolved path that failed to name the request.
        path: PathBuf,
    },
    /// The target's metadata could not be read.
    TargetUnreadable {
        /// The unreadable target.
        path: PathBuf,
        /// The underlying failure.
        source: std::io::Error,
    },
    /// The rename over the target failed.
    ReplaceFailed {
        /// The target that could not be replaced.
        path: PathBuf,
        /// The underlying failure.
        source: std::io::Error,
    },
}

/// Redacted diagnostics retain the failure phase and OS error kind, but never
/// format the path or the I/O error message because either can contain a private
/// absolute path.
impl std::fmt::Debug for AtomicWriteFailure {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::Staged { source, .. } => formatter
                .debug_struct("Staged")
                .field("source_kind", &source.kind())
                .field("raw_os_error", &source.raw_os_error())
                .finish(),
            Self::StagedTooLarge { length, max, .. } => formatter
                .debug_struct("StagedTooLarge")
                .field("length", length)
                .field("max", max)
                .finish(),
            Self::StagedIdentityUnverifiable { .. } => {
                formatter.write_str("StagedIdentityUnverifiable")
            }
            Self::TargetIsNotARegularFile { .. } => {
                formatter.write_str("TargetIsNotARegularFile")
            }
            Self::TargetChanged { .. } => formatter.write_str("TargetChanged"),
            Self::ParentChanged { .. } => formatter.write_str("ParentChanged"),
            Self::RequestedNameMismatch { .. } => {
                formatter.write_str("RequestedNameMismatch")
            }
            Self::TargetUnreadable { source, .. } => formatter
                .debug_struct("TargetUnreadable")
                .field("source_kind", &source.kind())
                .field("raw_os_error", &source.raw_os_error())
                .finish(),
            Self::ReplaceFailed { source, .. } => formatter
                .debug_struct("ReplaceFailed")
                .field("source_kind", &source.kind())
                .field("raw_os_error", &source.raw_os_error())
                .finish(),
        }
    }
}

impl std::fmt::Display for AtomicWriteFailure {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::Staged { .. } => {
                write!(formatter, "atomic write could not be staged")
            }
            Self::StagedTooLarge { length, max, .. } => write!(
                formatter,
                "atomic write content of {length} bytes exceeds the {max}-byte staging limit"
            ),
            Self::StagedIdentityUnverifiable { .. } => write!(
                formatter,
                "atomic staged file identity could not be verified"
            ),
            Self::TargetIsNotARegularFile { .. } => write!(
                formatter,
                "atomic target must be a regular file; refusing symlink or special file"
            ),
            Self::TargetChanged { .. } => {
                write!(
                    formatter,
                    "atomic target changed while it was being replaced"
                )
            }
            Self::ParentChanged { .. } => {
                write!(
                    formatter,
                    "atomic parent directory changed while it was being replaced"
                )
            }
            Self::RequestedNameMismatch { .. } => {
                write!(
                    formatter,
                    "atomic resolved path does not name the requested path"
                )
            }
            Self::TargetUnreadable { .. } => {
                write!(formatter, "atomic target is unreadable")
            }
            Self::ReplaceFailed { .. } => {
                write!(formatter, "atomic target could not be replaced")
            }
        }
    }
}

impl std::error::Error for AtomicWriteFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Staged { source, .. }
            | Self::TargetUnreadable { source, .. }
            | Self::ReplaceFailed { source, .. } => Some(source),
            Self::StagedTooLarge { .. } => None,
            Self::StagedIdentityUnverifiable { .. } => None,
            Self::TargetChanged { .. } => None,
            Self::ParentChanged { .. } => None,
            Self::RequestedNameMismatch { .. } => None,
            Self::TargetIsNotARegularFile { .. } => None,
        }
    }
}

/// Filesystem identity evidence retained for the file created by `stage_atomic`.
///
/// Unix has a stable device/inode pair. Other targets use the strongest
/// portable regular-file metadata fingerprint exposed by std; that fallback
/// detects ordinary substitutions but is not a cryptographic object identity.
#[derive(Clone, Eq, PartialEq)]
struct StagedFileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(not(unix))]
    length: u64,
    #[cfg(not(unix))]
    modified: std::time::SystemTime,
}

/// Identity evidence for the directory a staged replacement is
/// committed into, captured when the replacement is staged and
/// re-verified immediately before the final rename.
///
/// A pathname recheck (`canonicalize` + containment) cannot tell a
/// renamed-away parent restored under the same name from the
/// original, nor a same-name replacement, from the original. The
/// canonical path plus the object identity closes the rename-away
/// class on every platform (the path itself changes) and the
/// same-path replacement class on Unix (device/inode change). What
/// remains open: same-path replacement on targets without a stable
/// file index (canonical path identical, length/mtime fallback is
/// not identity), and a substitution landing between this check and
/// the rename syscall (no `renameat` in std). Both are documented,
/// not closed, by this check.
#[derive(Clone, Eq, PartialEq)]
struct ParentIdentity {
    canonical: PathBuf,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

/// Capture the identity of the directory `temporary` was staged
/// into. The directory must be a real (non-link) directory; anything
/// else fails the stage rather than staging unbound.
fn capture_parent_identity(
    directory: &Path,
) -> std::io::Result<ParentIdentity> {
    let metadata = symlink_metadata(directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::other(
            "staged parent is not a real directory",
        ));
    }
    let canonical = std::fs::canonicalize(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(ParentIdentity {
            canonical,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Ok(ParentIdentity { canonical })
    }
}

/// Re-verify that `directory` is still the captured object.
/// Any I/O failure, link, non-directory, path change, or (Unix)
/// device/inode change refuses: the caller must not rename.
fn verify_parent_identity(
    directory: &Path,
    expected: &ParentIdentity,
) -> bool {
    match capture_parent_identity(directory) {
        Ok(identity) => identity == *expected,
        Err(_) => false,
    }
}

/// One staged replacement: the bytes are on disk, the target is untouched.
///
/// Dropping the value attempts conditional cleanup only while an observed check
/// shows that the path still identifies the created object. A substitution that
/// races that check remains a pathname-race limitation.
pub struct StagedWrite {
    temporary: PathBuf,
    target: PathBuf,
    staged_file: Option<File>,
    staged_identity: StagedFileIdentity,
    staged_sha256: String,
    parent_identity: ParentIdentity,
    committed: bool,
}

/// Redacted diagnostics expose lifecycle state without either private path.
impl std::fmt::Debug for StagedWrite {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("StagedWrite")
            .field("committed", &self.committed)
            .finish()
    }
}

impl StagedWrite {
    /// The staged file, for a caller that verifies the bytes before committing.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.temporary
    }

    /// Replace the target with the staged bytes.
    ///
    /// The target must be absent, or a regular file that is not a symlink; a
    /// symlink or special file is refused and the staged file is removed. The staged
    /// pathname is also checked against the retained file identity evidence before
    /// rename, as is the parent directory against its retained identity.
    /// Because the standard-library rename is still pathname-based, this check is
    /// not a complete defense against a same-user process that races the final
    /// rename. On non-Unix targets the retained check uses the portable
    /// length/modified-time snapshot because std exposes no stable file index.
    ///
    /// # Errors
    /// Returns an AtomicWriteFailure when the staged identity cannot be verified,
    /// the target is unreadable or is not a regular file, or the replacement fails.
    pub fn commit(self) -> Result<(), AtomicWriteFailure> {
        self.commit_inner(None, false)
    }

    /// Commit only when the target is still absent. This advisory pathname
    /// check narrows the ordinary first-writer window; it is not a kernel
    /// identity-bound create and does not close the final pathname race.
    pub fn commit_if_absent(self) -> Result<(), AtomicWriteFailure> {
        self.commit_inner(None, true)
    }

    /// Commit only when the target still has the caller's observed SHA-256.
    /// This advisory compare-and-swap narrows the ordinary concurrent-writer
    /// window; the final pathname rename is not identity-bound.
    pub fn commit_if_digest(
        self,
        expected_sha256: &str,
    ) -> Result<(), AtomicWriteFailure> {
        self.commit_inner(Some(expected_sha256), false)
    }

    fn commit_inner(
        mut self,
        expected_sha256: Option<&str>,
        require_absent: bool,
    ) -> Result<(), AtomicWriteFailure> {
        // Final boundary first: the parent directory must still be the
        // object observed at stage time. Namespace binding precedes
        // every object check below — a moved parent makes the target
        // and staged pathnames meaningless, so they are not consulted
        // at all. Any mismatch refuses here, before the rename runs,
        // with no retry into the substituted parent. What remains open
        // on purpose: a swap landing between this check and the rename
        // syscall (no `renameat` in std), and same-path replacement on
        // targets without a stable file index.
        let commit_parent = self.temporary.parent().ok_or_else(|| {
            AtomicWriteFailure::ParentChanged { path: self.target.clone() }
        })?;
        if !verify_parent_identity(commit_parent, &self.parent_identity) {
            return Err(AtomicWriteFailure::ParentChanged {
                path: self.target.clone(),
            });
        }
        match symlink_metadata(&self.target) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(AtomicWriteFailure::TargetIsNotARegularFile {
                        path: self.target.clone(),
                    });
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(source) => {
                return Err(AtomicWriteFailure::TargetUnreadable {
                    path: self.target.clone(),
                    source,
                });
            }
        }
        if require_absent {
            match symlink_metadata(&self.target) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(AtomicWriteFailure::TargetUnreadable {
                        path: self.target.clone(),
                        source,
                    });
                }
                Ok(_) => {
                    return Err(AtomicWriteFailure::TargetChanged {
                        path: self.target.clone(),
                    });
                }
            }
        }
        if let Some(expected) = expected_sha256 {
            use crate::workspace::fs::{
                BoundedFileRead, read_complete_file_bounded,
            };
            let current = match read_complete_file_bounded(
                &self.target,
                MAX_ATOMIC_CONTENT_BYTES,
            ) {
                BoundedFileRead::Complete(bytes) => bytes,
                BoundedFileRead::TooLarge | BoundedFileRead::NotReadable => {
                    return Err(AtomicWriteFailure::TargetChanged {
                        path: self.target.clone(),
                    });
                }
                BoundedFileRead::IoError(source) => {
                    return Err(AtomicWriteFailure::TargetUnreadable {
                        path: self.target.clone(),
                        source,
                    });
                }
            };
            if siralos_core::identity::sha256_hex(&current) != expected {
                return Err(AtomicWriteFailure::TargetChanged {
                    path: self.target.clone(),
                });
            }
        }
        match self.staged_path_matches_identity() {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                return Err(AtomicWriteFailure::StagedIdentityUnverifiable {
                    path: self.temporary.clone(),
                });
            }
        }
        if !self.staged_content_matches_digest() {
            // Identity evidence alone is not content proof: on targets without
            // a stable file index the snapshot is length plus modified time,
            // which a same-user process can reproduce. The commit refuses
            // unless the staged bytes are still exactly what was staged.
            return Err(AtomicWriteFailure::StagedIdentityUnverifiable {
                path: self.temporary.clone(),
            });
        }
        rename(&self.temporary, &self.target).map_err(|source| {
            AtomicWriteFailure::ReplaceFailed {
                path: self.target.clone(),
                source,
            }
        })?;
        self.committed = true;
        Ok(())
    }

    /// Re-read the staged pathname and require the caller's exact bytes.
    fn staged_content_matches_digest(&self) -> bool {
        use crate::workspace::fs::{
            BoundedFileRead, read_complete_file_bounded,
        };
        match read_complete_file_bounded(
            &self.temporary,
            MAX_ATOMIC_CONTENT_BYTES,
        ) {
            BoundedFileRead::Complete(bytes) => {
                siralos_core::identity::sha256_hex(&bytes)
                    == self.staged_sha256
            }
            // An unreadable or oversized staged file cannot be proven to be the
            // caller's bytes, so the commit fails closed.
            BoundedFileRead::TooLarge
            | BoundedFileRead::NotReadable
            | BoundedFileRead::IoError(_) => false,
        }
    }

    /// Check the temporary path against the retained handle and path evidence.
    fn staged_path_matches_identity(&self) -> std::io::Result<bool> {
        let staged_file = self.staged_file.as_ref().ok_or_else(|| {
            std::io::Error::other("staged file handle is unavailable")
        })?;
        let handle_identity = staged_file_identity(&staged_file.metadata()?)?;
        if handle_identity != self.staged_identity {
            return Ok(false);
        }
        let path_metadata = symlink_metadata(&self.temporary)?;
        if path_metadata.file_type().is_symlink() || !path_metadata.is_file() {
            return Ok(false);
        }
        Ok(staged_file_identity(&path_metadata)? == self.staged_identity)
    }
}

impl Drop for StagedWrite {
    fn drop(&mut self) {
        if !self.committed
            && self.staged_path_matches_identity().unwrap_or(false)
        {
            self.staged_file.take();
            remove_staged_if_matching(&self.temporary, &self.staged_identity);
        }
    }
}

/// Stage the bytes beside the target for an atomic replacement.
///
/// The staged name is the stem plus a nonce, in the target's own directory. A name
/// that already exists is retried once with a fresh nonce and then refused, so two
/// concurrent stages cannot share a path.
///
/// The mode, when given, sets the staged file's Unix permission bits and is
/// ignored on platforms without them.
///
/// # Errors
/// Returns an AtomicWriteFailure when the content exceeds
/// [`MAX_ATOMIC_CONTENT_BYTES`], no staged path could be created, the bytes
/// could not be written, or staged-file identity evidence is unavailable.
pub fn stage_atomic(
    directory: &Path,
    file_name: &str,
    temp_stem: &str,
    contents: &[u8],
    mode: Option<u32>,
) -> Result<StagedWrite, AtomicWriteFailure> {
    let target = directory.join(file_name);
    if contents.len() > MAX_ATOMIC_CONTENT_BYTES {
        return Err(AtomicWriteFailure::StagedTooLarge {
            path: target,
            length: contents.len(),
            max: MAX_ATOMIC_CONTENT_BYTES,
        });
    }
    let mut last: Option<(PathBuf, std::io::Error)> = None;
    for _ in 0..2 {
        let temporary =
            directory.join(format!("{temp_stem}-{}", staged_nonce()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode.unwrap_or(0o600));
        }
        match options.open(&temporary) {
            Ok(mut file) => {
                let initial_identity = match file
                    .metadata()
                    .and_then(|metadata| staged_file_identity(&metadata))
                {
                    Ok(identity) => identity,
                    Err(source) => {
                        drop(file);
                        return Err(AtomicWriteFailure::Staged {
                            path: temporary,
                            source,
                        });
                    }
                };
                if let Err(source) =
                    file.write_all(contents).and_then(|()| file.sync_all())
                {
                    let cleanup_identity = file
                        .metadata()
                        .and_then(|metadata| staged_file_identity(&metadata))
                        .unwrap_or(initial_identity);
                    drop(file);
                    remove_staged_if_matching(&temporary, &cleanup_identity);
                    return Err(AtomicWriteFailure::Staged {
                        path: temporary,
                        source,
                    });
                }
                if let Err(source) = apply_mode(&file, mode) {
                    let cleanup_identity = file
                        .metadata()
                        .and_then(|metadata| staged_file_identity(&metadata))
                        .unwrap_or(initial_identity);
                    drop(file);
                    remove_staged_if_matching(&temporary, &cleanup_identity);
                    return Err(AtomicWriteFailure::Staged {
                        path: temporary,
                        source,
                    });
                }
                let staged_identity = match file
                    .metadata()
                    .and_then(|metadata| staged_file_identity(&metadata))
                {
                    Ok(identity) => identity,
                    Err(source) => {
                        drop(file);
                        remove_staged_if_matching(
                            &temporary,
                            &initial_identity,
                        );
                        return Err(AtomicWriteFailure::Staged {
                            path: temporary,
                            source,
                        });
                    }
                };
                let parent_identity = match capture_parent_identity(directory)
                {
                    Ok(identity) => identity,
                    Err(source) => {
                        drop(file);
                        remove_staged_if_matching(
                            &temporary,
                            &staged_identity,
                        );
                        return Err(AtomicWriteFailure::Staged {
                            path: temporary,
                            source,
                        });
                    }
                };
                return Ok(StagedWrite {
                    temporary,
                    target,
                    staged_file: Some(file),
                    staged_identity,
                    staged_sha256: siralos_core::identity::sha256_hex(
                        contents,
                    ),
                    parent_identity,
                    committed: false,
                });
            }
            Err(source) if source.kind() == ErrorKind::AlreadyExists => {
                last = Some((temporary, source));
            }
            Err(source) => {
                return Err(AtomicWriteFailure::Staged {
                    path: temporary,
                    source,
                });
            }
        }
    }
    let (path, source) = last.expect("a retry records its failure");
    Err(AtomicWriteFailure::Staged { path, source })
}

/// Apply the caller's Unix mode through the already-open staged-file handle.
#[cfg(unix)]
fn apply_mode(file: &File, mode: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Platforms without Unix permission bits ignore the requested mode. Their
/// ACL semantics remain an explicit platform limitation rather than being
/// represented as owner-only proof.
#[cfg(not(unix))]
fn apply_mode(_file: &File, _mode: Option<u32>) -> std::io::Result<()> {
    Ok(())
}

/// Read a stable object identity from metadata without following a link.
#[cfg(unix)]
fn staged_file_identity(
    metadata: &std::fs::Metadata,
) -> std::io::Result<StagedFileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Ok(StagedFileIdentity { device: metadata.dev(), inode: metadata.ino() })
}

/// Use the strongest portable regular-file metadata snapshot where std exposes
/// no stable device/inode pair. This mirrors the adapter's existing bounded-read
/// identity boundary; it is intentionally documented as weaker than Unix
/// device/inode identity.
#[cfg(not(unix))]
fn staged_file_identity(
    metadata: &std::fs::Metadata,
) -> std::io::Result<StagedFileIdentity> {
    Ok(StagedFileIdentity {
        length: metadata.len(),
        modified: metadata.modified()?,
    })
}

/// Remove a staged pathname only while an observed fingerprint matches the
/// retained evidence. The check and pathname removal remain susceptible to the
/// same residual substitution race.
fn remove_staged_if_matching(path: &Path, identity: &StagedFileIdentity) {
    let Ok(metadata) = symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || staged_file_identity(&metadata).ok().as_ref() != Some(identity)
    {
        return;
    }
    let _ = remove_file(path);
}

/// A staged name that differs across processes and threads.
///
/// The name is a clock reading plus a process-local counter, so it is guessable.
/// That is not a weakness here: the staged path is created exclusively, and a
/// name someone else already owns is refused rather than reused.
fn staged_nonce() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{sequence:x}")
}

/// Why a one-shot authority refused a mutation attempt.
///
/// The value deliberately carries no state: the caller already holds the token
/// and must reload before it tries again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyConsumed;

/// A secret-free, one-shot identity for one observed file revision.
///
/// This is the ONE observed-write discipline: the bounded bytes' SHA-256 and
/// length, whether the target existed, the filesystem identity captured beside
/// those bytes, and a shared one-shot gate. It carries no parsed fields and no
/// raw bytes, so it is the only write input that may cross a
/// frontend/worker boundary.
///
/// A writer compares the current bounded bytes AND the filesystem identity with
/// this token before it parses or replaces them. Identity alone never
/// authorizes, and content equality never resurrects an A→B→A replacement: each
/// observation mints a distinct identity, so restoring the original bytes at a
/// recreated path still fails `matches_path`. Clones share the one-shot gate,
/// so an attempted mutation consumes the authority and a retry must observe a
/// fresh revision.
#[derive(Clone)]
pub struct ObservedWriteToken {
    raw_sha256: String,
    raw_len: usize,
    present: bool,
    file_identity: Option<FileIdentity>,
    consumed: Arc<AtomicBool>,
}

impl PartialEq for ObservedWriteToken {
    fn eq(&self, other: &Self) -> bool {
        self.raw_sha256 == other.raw_sha256
            && self.raw_len == other.raw_len
            && self.present == other.present
            && self.file_identity == other.file_identity
            && self.is_consumed() == other.is_consumed()
    }
}

impl Eq for ObservedWriteToken {}

impl std::fmt::Debug for ObservedWriteToken {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("ObservedWriteToken")
            .field("raw_len", &self.raw_len)
            .field("present", &self.present)
            .field("identity_present", &self.file_identity.is_some())
            .field("consumed", &self.is_consumed())
            .finish_non_exhaustive()
    }
}

impl ObservedWriteToken {
    /// Mint the authority for one observation a reader just completed.
    ///
    /// The caller owns the observation: a token is only as honest as the bytes
    /// and identity it is handed, and `matches_path` is what refuses a target
    /// that moved after this call.
    #[must_use]
    pub(crate) fn from_observation(
        raw_sha256: String,
        raw_len: usize,
        present: bool,
        file_identity: Option<FileIdentity>,
    ) -> Self {
        Self {
            raw_sha256,
            raw_len,
            present,
            file_identity,
            consumed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Return whether `bytes` are the exact content represented by this token.
    ///
    /// `None` means the target was absent when observed; an empty file is not
    /// equivalent to an absent file.
    #[must_use]
    pub fn matches_bytes(&self, bytes: Option<&[u8]>) -> bool {
        match bytes {
            None => !self.present,
            Some(bytes) => {
                self.present
                    && self.raw_len == bytes.len()
                    && self.raw_sha256
                        == siralos_core::identity::sha256_hex(bytes)
            }
        }
    }

    /// Return whether the path and bytes still represent the exact observed
    /// filesystem revision.
    ///
    /// This catches a normal A→B→A replacement even when the final bytes hash
    /// back to the original content. The atomic commit primitive separately
    /// documents its residual pathname race; this check is the immediately
    /// preceding identity gate, not a cryptographic claim about a hostile
    /// process racing `rename`. The absence case needs no caller guard:
    /// `None` matches only an observed-and-still-absent target.
    #[must_use]
    pub fn matches_path(&self, path: &Path, bytes: Option<&[u8]>) -> bool {
        if !self.matches_bytes(bytes) {
            return false;
        }
        match (&self.file_identity, bytes) {
            (None, None) => matches!(
                std::fs::symlink_metadata(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            ),
            (Some(expected), Some(_)) => {
                let Ok(metadata) = std::fs::symlink_metadata(path) else {
                    return false;
                };
                !metadata.file_type().is_symlink()
                    && capture_file_identity(&metadata).as_ref()
                        == Some(expected)
            }
            _ => false,
        }
    }

    /// Consume this one-shot write authority.
    ///
    /// A token is deliberately not renewable: a failed or stale attempt must be
    /// followed by a fresh observation rather than replaying an old approval
    /// after an intervening edit.
    ///
    /// # Errors
    ///
    /// Returns [`AlreadyConsumed`] when a clone already spent the authority.
    pub fn consume(&self) -> Result<(), AlreadyConsumed> {
        if self.consumed.swap(true, Ordering::AcqRel) {
            Err(AlreadyConsumed)
        } else {
            Ok(())
        }
    }

    /// Whether this token has already been consumed by a mutation attempt.
    #[must_use]
    pub fn is_consumed(&self) -> bool {
        self.consumed.load(Ordering::Acquire)
    }
}

/// One exact file observation plus the value parsed from those bytes.
///
/// The observation (digest, length, presence, filesystem identity, and whether
/// it can bind a write at all) and the detach-safe parsed load travel together,
/// so a caller never pairs bytes from one revision with a value from another.
/// Every token minted from this observation shares one one-shot gate: two
/// independent `write_token` calls cannot replay the same observed revision.
#[derive(Clone)]
pub struct ObservedFile<T> {
    load: T,
    raw_sha256: String,
    raw_len: usize,
    present: bool,
    file_identity: Option<FileIdentity>,
    bindable: bool,
    write_authority: Arc<AtomicBool>,
}

impl<T> ObservedFile<T> {
    /// Pair one parsed load with the exact observation it came from.
    ///
    /// `bindable == false` marks an observation that must never authorize a
    /// write (an unreadable, oversized, or identity-less target), so
    /// [`ObservedFile::write_token`] returns `None` rather than a
    /// falsely-absent authority.
    #[must_use]
    pub(crate) fn from_observation(
        load: T,
        raw_sha256: String,
        raw_len: usize,
        present: bool,
        file_identity: Option<FileIdentity>,
        bindable: bool,
    ) -> Self {
        Self {
            load,
            raw_sha256,
            raw_len,
            present,
            file_identity,
            bindable,
            write_authority: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The detached parse outcome.
    #[must_use]
    pub fn load(&self) -> &T {
        &self.load
    }

    /// SHA-256 over the exact bytes read once for this observation.
    #[must_use]
    pub fn raw_sha256(&self) -> &str {
        &self.raw_sha256
    }

    /// Exact byte length of the observed document.
    #[must_use]
    pub fn raw_len(&self) -> usize {
        self.raw_len
    }

    /// Whether the target existed when this observation was taken.
    #[must_use]
    pub fn present(&self) -> bool {
        self.present
    }

    /// Project this observed revision into a secret-free write token.
    #[must_use]
    pub fn write_token(&self) -> Option<ObservedWriteToken> {
        self.bindable.then(|| ObservedWriteToken {
            raw_sha256: self.raw_sha256.clone(),
            raw_len: self.raw_len,
            present: self.present,
            file_identity: self.file_identity.clone(),
            consumed: Arc::clone(&self.write_authority),
        })
    }
}

impl<T: PartialEq> PartialEq for ObservedFile<T> {
    fn eq(&self, other: &Self) -> bool {
        self.load == other.load
            && self.raw_sha256 == other.raw_sha256
            && self.raw_len == other.raw_len
            && self.present == other.present
            && self.file_identity == other.file_identity
            && self.bindable == other.bindable
    }
}

impl<T: Eq> Eq for ObservedFile<T> {}

impl<T: std::fmt::Debug> std::fmt::Debug for ObservedFile<T> {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("ObservedFile")
            .field("load", &self.load)
            .field("raw_len", &self.raw_len)
            .field("present", &self.present)
            .field("identity_present", &self.file_identity.is_some())
            .field("bindable", &self.bindable)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod observed_file_tests {
    use super::{AlreadyConsumed, ObservedFile};
    use crate::workspace::fs::capture_file_identity;
    use std::path::Path;

    fn scratch(label: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "siralos-observed-{}-{}",
            std::process::id(),
            label
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        root
    }

    /// Observe one target with the same evidence the production loaders
    /// capture: bounded bytes, digest, length, presence, and identity.
    fn observe(path: &Path) -> ObservedFile<Vec<u8>> {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ObservedFile::from_observation(
                    Vec::new(),
                    siralos_core::identity::sha256_hex(&[]),
                    0,
                    false,
                    None,
                    true,
                )
            }
            Ok(metadata) => {
                let bytes = std::fs::read(path).expect("read");
                let identity = capture_file_identity(&metadata);
                ObservedFile::from_observation(
                    bytes.clone(),
                    siralos_core::identity::sha256_hex(&bytes),
                    bytes.len(),
                    true,
                    identity.clone(),
                    identity.is_some(),
                )
            }
            Err(_) => ObservedFile::from_observation(
                Vec::new(),
                String::new(),
                0,
                true,
                None,
                false,
            ),
        }
    }

    #[test]
    fn write_token_distinguishes_absent_from_empty_present() {
        let root = scratch("atomic-absent");
        let absent = observe(&root.join("missing.toml"));
        let token = absent.write_token().expect("absent token");
        assert!(token.matches_bytes(None));
        assert!(!token.matches_bytes(Some(&[])));
        std::fs::write(root.join("missing.toml"), b"").expect("empty file");
        let empty = observe(&root.join("missing.toml"));
        let token = empty.write_token().expect("empty-present token");
        assert!(token.matches_bytes(Some(&[])));
        assert!(!token.matches_bytes(None));
        // Absent authority needs no caller guard: an empty present file does
        // not match it, and neither does the created path.
        let absent = observe(&root.join("other.toml"));
        let token = absent.write_token().expect("absent token");
        assert!(token.matches_path(&root.join("other.toml"), None));
        std::fs::write(root.join("other.toml"), b"v = 1\n").expect("seed");
        assert!(!token.matches_path(&root.join("other.toml"), None));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_token_rejects_aba_identity_and_is_one_shot() {
        let root = scratch("atomic-aba");
        let path = root.join("config.json");
        let original = b"{\"provider\":\"openai\"}\n";
        std::fs::write(&path, original).expect("write original");
        let snapshot = observe(&path);
        let token = snapshot.write_token().expect("original token");
        let sibling = snapshot.write_token().expect("sibling token");
        let cloned_snapshot = snapshot.clone();
        let cloned_sibling =
            cloned_snapshot.write_token().expect("cloned token");
        assert!(token.matches_path(&path, Some(original)));

        // A transient different revision followed by byte-identical A is still
        // a different filesystem observation. Recreating the path gives the
        // portable identity evidence a deterministic A→B→A case.
        std::fs::write(&path, b"{\"provider\":\"anthropic\"}\n")
            .expect("write intervening");
        std::fs::remove_file(&path).expect("remove intervening");
        std::fs::write(&path, original).expect("restore original bytes");
        assert!(
            !token.matches_path(&path, Some(original)),
            "content equality must not resurrect an ABA-stale write authority"
        );

        assert_eq!(token.consume(), Ok(()));
        assert_eq!(sibling.consume(), Err(AlreadyConsumed));
        assert_eq!(cloned_sibling.consume(), Err(AlreadyConsumed));
        assert!(token.is_consumed());

        let one_shot = observe(&path);
        let one_shot = one_shot.write_token().expect("fresh token");
        assert!(one_shot.consume().is_ok());
        assert!(one_shot.consume().is_err());
        // A token minted for an unreadable/identity-less observation never
        // authorizes a write at all.
        let unbindable = ObservedFile::<Vec<u8>>::from_observation(
            Vec::new(),
            String::new(),
            0,
            true,
            None,
            false,
        );
        assert!(unbindable.write_token().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tests {
    use super::{AtomicWriteFailure, stage_atomic};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    /// A scratch directory that removes itself when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir()
                .join("siralos-atomic")
                .join(format!("{label}-{}", super::staged_nonce()));
            fs::create_dir_all(&path).expect("scratch dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// Regular entries in the directory, sorted and named only.
        fn entries(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .expect("read scratch")
                .map(|entry| {
                    entry
                        .expect("dir entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Windows feasibility evidence for a scoped edit of an existing file.
    ///
    /// These tests use only safe APIs. The point is to show, on the real commit
    /// route and against test-owned files, exactly what the commit binds and
    /// what it cannot bind — the evidence behind the Phase 2a decision.
    #[cfg(windows)]
    mod windows_identity_binding {
        use super::{Scratch, stage_atomic};
        use crate::workspace::fs::read_complete_file_bounded;
        use std::fs::{self, OpenOptions};
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;

        /// Read a file's bytes without a pathname race in the test itself.
        fn bytes(path: &std::path::Path) -> Vec<u8> {
            match read_complete_file_bounded(path, 1024 * 1024) {
                crate::workspace::fs::BoundedFileRead::Complete(bytes) => {
                    bytes
                }
                other => panic!("cannot read fixture: {other:?}"),
            }
        }

        /// A substituted target whose bytes are IDENTICAL is not detected: the
        /// commit is content-bound, not identity-bound.
        #[test]
        fn a_same_bytes_substitution_is_committed_by_the_real_route() {
            let scratch = Scratch::new("windows-same-bytes");
            let target = scratch.path().join("note.txt");
            let approved = scratch.path().join("approved.txt");
            let witness = scratch.path().join("staged-witness.txt");
            fs::write(&target, b"preimage\n").expect("preimage");
            // A hard link keeps the approved object observable under a second
            // name, so the test can say which object the commit replaced
            // without any unstable file-identity API.
            fs::hard_link(&target, &approved).expect("hard link");
            let staged = stage_atomic(
                scratch.path(),
                "note.txt",
                ".siralos-tmp",
                b"replacement\n",
                None,
            )
            .expect("stage");
            // A witness link to the staged object: after the commit it must be
            // the same object as the target.
            fs::hard_link(staged.path(), &witness)
                .expect("staged witness link");
            // Substitute the target: a DIFFERENT object with identical bytes.
            fs::remove_file(&target).expect("remove");
            fs::write(&target, b"preimage\n").expect("same-bytes substitute");
            let digest = siralos_core::identity::sha256_hex(b"preimage\n");
            staged
                .commit_if_digest(&digest)
                .expect("a same-bytes substitution passes the digest check");
            assert_eq!(
                fs::read(&target).expect("committed bytes"),
                b"replacement\n",
                "the substitute was replaced"
            );
            assert_eq!(
                bytes(&approved),
                b"preimage\n",
                "the approved object was not the one replaced"
            );
            // Writing through the witness changes the target, so the target is
            // the staged object rather than a re-created file; the approved
            // object still holds its preimage.
            let mut witness_file = OpenOptions::new()
                .append(true)
                .open(&witness)
                .expect("witness handle");
            witness_file
                .write_all(b"witness\n")
                .expect("write through witness");
            drop(witness_file);
            assert_eq!(
                fs::read(&target).expect("committed bytes"),
                b"replacement\nwitness\n",
                "the target and the witness are one object"
            );
            assert_eq!(
                bytes(&approved),
                b"preimage\n",
                "the approved object is still the preimage"
            );
        }

        /// A stale target is refused deterministically, and its bytes are kept.
        #[test]
        fn a_stale_target_is_refused_and_its_bytes_are_kept() {
            let scratch = Scratch::new("windows-stale");
            let target = scratch.path().join("note.txt");
            fs::write(&target, b"preimage\n").expect("preimage");
            let staged = stage_atomic(
                scratch.path(),
                "note.txt",
                ".siralos-tmp",
                b"replacement\n",
                None,
            )
            .expect("stage");
            fs::write(&target, b"someone else\n").expect("stale write");
            let digest = siralos_core::identity::sha256_hex(b"preimage\n");
            let outcome = staged.commit_if_digest(&digest);
            assert!(
                matches!(
                    outcome,
                    Err(
                        super::super::AtomicWriteFailure::TargetChanged { .. }
                    )
                ),
                "a stale target must be refused: {outcome:?}"
            );
            assert_eq!(bytes(&target), b"someone else\n");
        }

        /// Holding the target without delete sharing blocks the replacement, so
        /// the identity protection and the commit cannot be in effect together.
        #[test]
        fn a_held_target_blocks_the_replacement() {
            const FILE_SHARE_READ: u32 = 0x1;
            const FILE_SHARE_WRITE: u32 = 0x2;

            let scratch = Scratch::new("windows-held");
            let target = scratch.path().join("note.txt");
            fs::write(&target, b"preimage\n").expect("preimage");
            let staged = stage_atomic(
                scratch.path(),
                "note.txt",
                ".siralos-tmp",
                b"replacement\n",
                None,
            )
            .expect("stage");
            // The identity-bearing handle: readable, but no delete sharing, so
            // nothing can replace the object while it is held.
            let held = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&target)
                .expect("held target handle");
            let digest = siralos_core::identity::sha256_hex(b"preimage\n");
            let outcome = staged.commit_if_digest(&digest);
            let Err(super::super::AtomicWriteFailure::ReplaceFailed {
                source,
                ..
            }) = outcome
            else {
                panic!("the held handle must block the replace: {outcome:?}");
            };
            // The platform refuses the replace while the destination handle
            // withholds delete sharing. Observed here as ERROR_ACCESS_DENIED;
            // ERROR_SHARING_VIOLATION is the same exclusion on other paths.
            let code = source.raw_os_error();
            assert!(
                matches!(code, Some(5 | 32)),
                "expected an access or sharing refusal: {source:?}"
            );
            assert_eq!(
                bytes(&target),
                b"preimage\n",
                "the protected file keeps its preimage"
            );
            // Control: with the hold released, the same replacement succeeds,
            // so the refusal above is caused by the sharing exclusion.
            drop(held);
            let staged = stage_atomic(
                scratch.path(),
                "note.txt",
                ".siralos-tmp",
                b"replacement\n",
                None,
            )
            .expect("restage");
            staged
                .commit_if_digest(&digest)
                .expect("the commit succeeds once the hold is dropped");
            assert_eq!(
                fs::read(&target).expect("committed bytes"),
                b"replacement\n"
            );
        }
    }

    #[test]
    fn debug_output_redacts_private_paths_and_preserves_failure_phase() {
        #[cfg(windows)]
        let sentinel = r"C:\siralos-private\sentinel\atomic.tmp".to_owned();
        #[cfg(not(windows))]
        let sentinel = "/siralos-private/sentinel/atomic.tmp".to_owned();
        let staged = AtomicWriteFailure::Staged {
            path: PathBuf::from(&sentinel),
            source: io::Error::other(sentinel.clone()),
        };
        assert_eq!(
            format!("{staged:?}"),
            "Staged { source_kind: Other, raw_os_error: None }"
        );
        assert!(!format!("{staged:?}").contains(&sentinel));
        assert!(!staged.to_string().contains(&sentinel));

        let cases = [
            (
                AtomicWriteFailure::StagedIdentityUnverifiable {
                    path: PathBuf::from(&sentinel),
                },
                "StagedIdentityUnverifiable",
            ),
            (
                AtomicWriteFailure::TargetIsNotARegularFile {
                    path: PathBuf::from(&sentinel),
                },
                "TargetIsNotARegularFile",
            ),
            (
                AtomicWriteFailure::TargetChanged {
                    path: PathBuf::from(&sentinel),
                },
                "TargetChanged",
            ),
            (
                AtomicWriteFailure::RequestedNameMismatch {
                    path: PathBuf::from(&sentinel),
                },
                "RequestedNameMismatch",
            ),
            (
                AtomicWriteFailure::TargetUnreadable {
                    path: PathBuf::from(&sentinel),
                    source: io::Error::other(sentinel.clone()),
                },
                "TargetUnreadable",
            ),
            (
                AtomicWriteFailure::ReplaceFailed {
                    path: PathBuf::from(&sentinel),
                    source: io::Error::other(sentinel.clone()),
                },
                "ReplaceFailed",
            ),
            (
                AtomicWriteFailure::StagedTooLarge {
                    path: PathBuf::from(&sentinel),
                    length: usize::MAX,
                    max: super::MAX_ATOMIC_CONTENT_BYTES,
                },
                "StagedTooLarge",
            ),
        ];
        for (error, phase) in cases {
            let debug = format!("{error:?}");
            assert!(debug.contains(phase), "missing phase in {debug}");
            assert!(!debug.contains(&sentinel), "path leaked in {debug}");
            assert!(!error.to_string().contains(&sentinel));
        }
    }

    #[test]
    fn staging_more_than_the_content_bound_is_refused_before_any_file_exists()
    {
        let scratch = Scratch::new("too-large");
        let target = scratch.path().join("target.txt");
        fs::write(&target, b"preimage").expect("seed target");
        let oversized = vec![b'x'; super::MAX_ATOMIC_CONTENT_BYTES + 1];

        let error = stage_atomic(
            scratch.path(),
            "target.txt",
            ".tmp",
            &oversized,
            None,
        )
        .expect_err("content over the shared bound must refuse at stage");

        match error {
            AtomicWriteFailure::StagedTooLarge { path, length, max } => {
                assert_eq!(path, target);
                assert_eq!(length, super::MAX_ATOMIC_CONTENT_BYTES + 1);
                assert_eq!(max, super::MAX_ATOMIC_CONTENT_BYTES);
            }
            other => panic!("expected StagedTooLarge, got {other:?}"),
        }
        assert_eq!(fs::read(&target).expect("target"), b"preimage");
        assert_eq!(scratch.entries(), vec!["target.txt".to_owned()]);
    }

    #[test]
    fn content_at_exactly_the_bound_stages_and_commits() {
        let scratch = Scratch::new("at-bound");
        let contents = vec![b'x'; super::MAX_ATOMIC_CONTENT_BYTES];

        let staged = stage_atomic(
            scratch.path(),
            "target.txt",
            ".tmp",
            &contents,
            None,
        )
        .expect("content at the bound is accepted");

        assert_eq!(
            fs::metadata(staged.path()).expect("staged metadata").len(),
            super::MAX_ATOMIC_CONTENT_BYTES as u64
        );
        assert_eq!(scratch.entries().len(), 1);
        staged.commit().expect("content at the bound commits");
        let target = scratch.path().join("target.txt");
        assert_eq!(
            fs::metadata(&target).expect("target metadata").len(),
            super::MAX_ATOMIC_CONTENT_BYTES as u64
        );
        assert_eq!(scratch.entries(), vec!["target.txt".to_owned()]);
    }

    #[test]
    fn staged_write_debug_omits_private_paths() {
        let scratch = Scratch::new("debug");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None)
                .expect("stage");
        let debug = format!("{staged:?}");
        assert!(debug.contains("StagedWrite"));
        assert!(debug.contains("committed: false"));
        assert!(
            !debug.contains(&scratch.path().to_string_lossy().into_owned())
        );
        drop(staged);
    }

    #[test]
    fn substituted_staged_path_is_refused_without_deleting_the_substitute() {
        let scratch = Scratch::new("substitution");
        let target = scratch.path().join("target.txt");
        fs::write(&target, b"old").expect("seed");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"new", None)
                .expect("stage");
        let staged_path = staged.path().to_path_buf();
        fs::remove_file(&staged_path).expect("remove original staged file");
        fs::write(&staged_path, b"substitute").expect("plant substitute");

        let error = staged
            .commit()
            .expect_err("a substituted staged path must be refused");
        assert!(matches!(
            error,
            AtomicWriteFailure::StagedIdentityUnverifiable { .. }
        ));
        assert_eq!(fs::read(&target).expect("read target"), b"old");
        assert_eq!(
            fs::read(&staged_path).expect("read substitute"),
            b"substitute"
        );
    }

    #[test]
    fn same_length_staged_content_substitution_is_refused() {
        // On targets whose identity snapshot is length plus modified time, a
        // same-user process can rewrite the staged bytes without changing the
        // snapshot. The commit re-reads the bytes and refuses.
        let scratch = Scratch::new("content-substitution");
        let target = scratch.path().join("target.txt");
        fs::write(&target, b"old").expect("seed");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"aaaa", None)
                .expect("stage");
        let staged_path = staged.path().to_path_buf();
        fs::write(&staged_path, b"bbbb").expect("replace staged bytes");

        let error = staged
            .commit()
            .expect_err("replaced staged content must be refused");
        assert!(matches!(
            error,
            AtomicWriteFailure::StagedIdentityUnverifiable { .. }
        ));
        assert_eq!(fs::read(&target).expect("read target"), b"old");
    }

    #[test]
    fn stages_and_replaces_an_absent_target() {
        let scratch = Scratch::new("absent");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"hello", None)
                .expect("stage");
        assert!(
            !scratch.path().join("target.txt").exists(),
            "target written early"
        );
        assert!(staged.path().exists(), "staged file missing");
        staged.commit().expect("commit");
        assert_eq!(
            fs::read(scratch.path().join("target.txt")).expect("read"),
            b"hello"
        );
        assert_eq!(scratch.entries(), vec!["target.txt".to_owned()]);
    }

    #[test]
    fn replaces_existing_contents_exactly_and_leaves_no_temporary() {
        let scratch = Scratch::new("replace");
        fs::write(scratch.path().join("target.txt"), b"old").expect("seed");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"", None)
                .expect("stage");
        staged.commit().expect("commit");
        assert_eq!(
            fs::read(scratch.path().join("target.txt")).expect("read"),
            b""
        );
        assert_eq!(scratch.entries(), vec!["target.txt".to_owned()]);
    }

    #[test]
    fn dropping_without_committing_removes_the_staged_file() {
        let scratch = Scratch::new("drop");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None)
                .expect("stage");
        let staged_path = staged.path().to_path_buf();
        drop(staged);
        assert!(!staged_path.exists(), "staged file survived the drop");
        assert!(scratch.entries().is_empty(), "scratch not clean");
    }

    #[test]
    fn a_refused_commit_removes_the_staged_file_and_keeps_the_target() {
        let scratch = Scratch::new("refused");
        let target = scratch.path().join("target.txt");
        fs::create_dir(&target).expect("seed directory target");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None)
                .expect("stage");
        let error =
            staged.commit().expect_err("directory target must be refused");
        assert!(matches!(
            error,
            AtomicWriteFailure::TargetIsNotARegularFile { .. }
        ));
        assert!(target.is_dir(), "the directory target was disturbed");
        assert_eq!(scratch.entries(), vec!["target.txt".to_owned()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_target_is_refused_and_the_referent_is_untouched() {
        let scratch = Scratch::new("symlink");
        let referent = scratch.path().join("referent.txt");
        fs::write(&referent, b"referent").expect("seed referent");
        let target = scratch.path().join("target.txt");
        std::os::unix::fs::symlink(&referent, &target).expect("symlink");
        let staged =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None)
                .expect("stage");
        let error =
            staged.commit().expect_err("symlink target must be refused");
        assert!(matches!(
            error,
            AtomicWriteFailure::TargetIsNotARegularFile { .. }
        ));
        assert_eq!(fs::read(&referent).expect("read referent"), b"referent");
        assert!(
            fs::symlink_metadata(&target)
                .expect("lstat")
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_requested_unix_mode_is_applied_to_the_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("mode");
        let staged = stage_atomic(
            scratch.path(),
            "target.txt",
            ".tmp",
            b"x",
            Some(0o600),
        )
        .expect("stage");
        staged.commit().expect("commit");
        let mode = fs::metadata(scratch.path().join("target.txt"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn staged_names_are_unique_across_many_calls() {
        let scratch = Scratch::new("unique");
        let mut names = std::collections::BTreeSet::new();
        for _ in 0..64 {
            let staged =
                stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None)
                    .expect("stage");
            assert!(
                names.insert(
                    staged
                        .path()
                        .file_name()
                        .expect("name")
                        .to_string_lossy()
                        .into_owned()
                ),
                "a staged name repeated"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_directory_fails_as_staged() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("readonly");
        fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o500))
            .expect("chmod");
        let result =
            stage_atomic(scratch.path(), "target.txt", ".tmp", b"x", None);
        let _ = fs::set_permissions(
            scratch.path(),
            fs::Permissions::from_mode(0o700),
        );
        let error = result
            .expect_err("a read-only directory must refuse a staged file");
        assert!(matches!(error, AtomicWriteFailure::Staged { .. }));
    }

    /// Renaming a directory that holds an open staged handle is
    /// refused by Windows (Access denied, observed 0/1000 over ~2s),
    /// so a mid-commit substitution cannot be staged deterministically
    /// there; the comparator test below covers the mechanism on every
    /// platform, and the race test covers engagement.
    #[cfg(unix)]
    #[test]
    fn a_renamed_away_parent_refuses_commit() {
        // Deterministic substitution: no threads. The parent moves
        // between stage and commit; the rename boundary must refuse
        // with the parent variant (not a generic replacement I/O
        // error) and create nothing anywhere.
        let scratch = Scratch::new("parent-moved");
        let sub = scratch.path().join("sub");
        fs::create_dir(&sub).expect("seed parent");
        let staged = stage_atomic(&sub, "v.txt", ".tmp", b"payload", None)
            .expect("stage");
        // Renames can fail transiently under antivirus/file locks;
        // retry boundedly — the security assertion below is exact
        // once the swap has happened.
        let parked = scratch.path().join("parked");
        let mut swapped = false;
        for _ in 0..100 {
            if fs::rename(&sub, &parked).is_ok() {
                swapped = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(swapped, "parent swap must happen for the test");
        let error = staged.commit().expect_err("moved parent must refuse");
        assert!(
            matches!(error, AtomicWriteFailure::ParentChanged { .. }),
            "typed refusal, got: {error:?}"
        );
        assert!(!scratch.path().join("sub/v.txt").exists());
        assert!(!scratch.path().join("parked/v.txt").exists());
    }

    #[test]
    fn parent_identity_detects_a_moved_parent_on_every_platform() {
        // No open handles: the comparator itself, which is what the
        // commit boundary consults. Renaming needs no privilege here,
        // so this runs everywhere including Windows.
        use super::{capture_parent_identity, verify_parent_identity};
        let scratch = Scratch::new("parent-identity");
        let sub = scratch.path().join("sub");
        fs::create_dir(&sub).expect("seed parent");
        let captured = capture_parent_identity(&sub).expect("capture parent");
        assert!(verify_parent_identity(&sub, &captured));
        let parked = scratch.path().join("parked");
        fs::rename(&sub, &parked).expect("swap parent away");
        assert!(
            !verify_parent_identity(&sub, &captured),
            "vanished parent must not verify"
        );
        assert!(
            !verify_parent_identity(&parked, &captured),
            "same object under a new path must not verify"
        );
        let fresh = capture_parent_identity(&parked).expect("capture moved");
        assert!(verify_parent_identity(&parked, &fresh));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_swapped_parent_refuses_commit() {
        // Same-name link substitution: the staged pathname still
        // resolves (through the link, to the parked original), so
        // only the retained parent identity can refuse. Pre-fix this
        // commits successfully at the wrong path.
        let scratch = Scratch::new("parent-link");
        let sub = scratch.path().join("sub");
        fs::create_dir(&sub).expect("seed parent");
        let staged = stage_atomic(&sub, "v.txt", ".tmp", b"payload", None)
            .expect("stage");
        let parked = scratch.path().join("parked");
        fs::rename(&sub, &parked).expect("swap parent away");
        std::os::unix::fs::symlink(&parked, &sub).expect("plant link");
        let error = staged.commit().expect_err("linked parent must refuse");
        assert!(
            matches!(error, AtomicWriteFailure::ParentChanged { .. }),
            "typed refusal, got: {error:?}"
        );
        assert!(
            !parked.join("v.txt").exists(),
            "no misdirected write through the link"
        );
        assert!(!sub.join("v.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_recreated_parent_refuses_commit() {
        // Same-path replacement: remove and recreate the directory so
        // the canonical path is identical but the object (dev/ino) is
        // not. Only the retained identity refuses.
        let scratch = Scratch::new("parent-recreated");
        let sub = scratch.path().join("sub");
        fs::create_dir(&sub).expect("seed parent");
        let staged = stage_atomic(&sub, "v.txt", ".tmp", b"payload", None)
            .expect("stage");
        // Move the staged file aside with its directory, then plant a
        // fresh directory at the same path.
        let parked = scratch.path().join("parked");
        fs::rename(&sub, &parked).expect("swap parent away");
        fs::create_dir(&sub).expect("plant replacement parent");
        let error = staged.commit().expect_err("replaced parent must refuse");
        assert!(
            matches!(error, AtomicWriteFailure::ParentChanged { .. }),
            "typed refusal, got: {error:?}"
        );
        assert!(!sub.join("v.txt").exists());
        assert!(!parked.join("v.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_substituted_staged_path_refuses_commit() {
        // Staged-path substitution with a special file: the staged
        // temporary is unlinked and a FIFO is planted at its exact
        // path. The commit must refuse on the staged-identity check
        // (never a regular file) before any content read — opening a
        // FIFO for reading would block — and commit nothing anywhere.
        // FIFOs have no safe std constructor, so the POSIX `mkfifo`
        // helper stages it; the refusal under test is ours, not its.
        let scratch = Scratch::new("staged-fifo");
        let sub = scratch.path().join("sub");
        fs::create_dir(&sub).expect("seed parent");
        let staged = stage_atomic(&sub, "v.txt", ".tmp", b"payload", None)
            .expect("stage");
        let temporary = staged.path().to_path_buf();
        fs::remove_file(&temporary).expect("unlink staged temporary");
        let planted = std::process::Command::new("mkfifo")
            .arg(&temporary)
            .status()
            .expect("mkfifo helper runs on unix test hosts");
        assert!(planted.success(), "mkfifo must plant the fifo");
        let error = staged.commit().expect_err("fifo staged path must refuse");
        assert!(
            matches!(
                error,
                AtomicWriteFailure::StagedIdentityUnverifiable { .. }
            ),
            "typed refusal, got: {error:?}"
        );
        assert!(
            !sub.join("v.txt").exists(),
            "no commit through the substituted staged path"
        );
        fs::remove_file(&temporary).expect("remove planted fifo");
    }
}
