//! Handle-bound exact read (Phase 2a; Windows scoped read session).
//!
//! The ordinary read route authorizes a resolved name and later opens that
//! pathname; the bounded reader captures its metadata *after* authorization
//! and *before* open, so the post-open check compares the handle against a
//! snapshot that is itself pathname-derived. `SECURITY.md` says
//! canonicalize-then-open therefore does not bind the opened object against a
//! same-user substitution between validation and open.
//!
//! This route never re-resolves an authorized name. It starts from a directory
//! handle the caller opened, walks one validated component per open with
//! no-follow on each, and reads the bytes from the file handle that walk
//! produced:
//!
//! - every step is `openat`-style relative to the handle just opened
//!   (`NtCreateFile` with a root-directory handle on Windows), and each opened
//!   parent is checked for a reparse point through its own handle metadata;
//! - the leaf is opened with no-follow, checked for a reparse point and for
//!   being a regular file through its handle, and its workspace-relative name
//!   is derived from the held root and leaf handles before any content read;
//! - that derived name — not the requested spelling — is what the scope,
//!   exclusion, and protected-path gates are applied to;
//! - the **bytes** come from the same leaf handle through
//!   [`read_complete_bounded`], not from a second open or a re-stat.
//!
//! `cap-std`/`cap-fs-ext` apply no-follow to the final component of each open,
//! which is why the walk is one component per call: a single multi-component
//! open would leave the intermediate components followed.
//!
//! Name verification needs a handle-to-name query. `winx::file::get_file_path`
//! provides it on Windows; elsewhere no such query is used here, the name
//! cannot be verified, and the route refuses.

#[allow(unused_imports)]
use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::{Dir, OpenOptions};
use std::io;

use siralos_core::tool::permission::ReadPolicy;
use siralos_core::workspace::bounds::WorkspaceLimits;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::authorize_read;
use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES, is_link_or_reparse,
    is_model_protected_workspace_path, read_complete_bounded,
};
use crate::workspace::list::excluded_component;
use crate::workspace::read::{ReadInput, ReadOutcome, project_read_bytes};

/// `ERROR_STOPPED_ON_SYMLINK` (Win32 error 681).
#[cfg(windows)]
const WINDOWS_STOPPED_ON_SYMLINK: i32 = 681;
/// `ELOOP` on the platforms where `libc` is a dependency.
#[cfg(unix)]
const UNIX_ELOOP: i32 = libc::ELOOP;

/// Read one exact file through a handle-relative walk.
///
/// `workspace` is the directory handle the trusted fixture opened for the
/// canonical workspace root. The requested name is validated and gated first;
/// then the walk runs, each opened object is checked through its own handle,
/// the opened leaf's real name is re-gated, and only then is content read from
/// that leaf handle.
pub(crate) fn read_file_handle_bound(
    workspace: &Dir,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    policy: &ReadPolicy,
) -> ReadOutcome {
    // 1. Validate the requested name exactly as the ordinary route does.
    let requested = match WorkspaceRelativePath::parse(&input.path) {
        Ok(path) => path,
        Err(rejection) => {
            return ReadOutcome::Denied { message: rejection.to_string() };
        }
    };
    let requested = requested.as_str().to_owned();
    // 2. Fail fast on the requested name before opening anything.
    if let Some(denial) = gate(&requested, policy) {
        return denial;
    }

    // 3. Walk the parent components: one validated component per no-follow
    // open, each relative to the handle opened before it, each verified from
    // its own handle before it is used for traversal.
    let parsed = WorkspaceRelativePath::parse(&requested)
        .expect("the path was validated above");
    let components = parsed.components();
    let Some((file_name, directories)) = components.split_last() else {
        return ReadOutcome::Denied { message: "Path is empty.".to_owned() };
    };
    let mut current: Option<Dir> = None;
    for component in directories {
        let opened = match current.as_ref() {
            None => workspace.open_dir_nofollow(component),
            Some(directory) => directory.open_dir_nofollow(component),
        };
        let directory = match opened {
            Ok(directory) => directory,
            Err(error) => return open_refusal(&error),
        };
        let Some(metadata) = directory_handle_metadata(&directory) else {
            return ReadOutcome::Failed {
                message: "Cannot inspect directory.".to_owned(),
            };
        };
        if is_link_or_reparse(&metadata) {
            return ReadOutcome::Denied {
                message: "Path crosses a link or reparse point.".to_owned(),
            };
        }
        if !metadata.is_dir() {
            return ReadOutcome::Failed {
                message: "Target is not a directory.".to_owned(),
            };
        }
        current = Some(directory);
    }

    // 4. Open the leaf with no-follow and take the standard handle: the same
    // object is used for the identity checks, the name query, and the bytes.
    let mut options = OpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    let opened = match current.as_ref() {
        None => workspace.open_with(file_name, &options),
        Some(directory) => directory.open_with(file_name, &options),
    };
    let file = match opened {
        Ok(file) => file.into_std(),
        Err(error) => return open_refusal(&error),
    };
    let Some(metadata) = file.metadata().ok() else {
        return ReadOutcome::Failed {
            message: "Cannot inspect file.".to_owned(),
        };
    };
    if is_link_or_reparse(&metadata) {
        return ReadOutcome::Denied {
            message: "Path crosses a link or reparse point.".to_owned(),
        };
    }
    if !metadata.is_file() {
        return ReadOutcome::Failed {
            message: "Target is not a regular file.".to_owned(),
        };
    }

    // 5. Derive the real workspace-relative name from the held handles and
    // re-apply every gate to it before any content is read. A name that cannot
    // be derived or verified is refused rather than trusted.
    let Some(derived) = handle_relative_name(workspace, &file) else {
        return ReadOutcome::Denied {
            message: "Path cannot be verified from the opened handle."
                .to_owned(),
        };
    };
    let derived = derived.as_str().to_owned();
    if let Some(denial) = gate(&derived, policy) {
        return denial;
    }

    // 6. The bytes come from the verified leaf handle.
    let mut file = file;
    let bytes = match read_complete_bounded(
        &mut file,
        limits.max_read_file_size_bytes,
    ) {
        Ok(BoundedReadOutcome::Complete(bytes)) => bytes,
        _ => {
            return ReadOutcome::Failed {
                message: format!(
                    "Cannot read file: it is missing, not a regular file, or exceeds the {}-byte limit.",
                    limits.max_read_file_size_bytes
                ),
            };
        }
    };

    // 7. Project exactly like the ordinary route, naming the verified path.
    project_read_bytes(&bytes, derived, input, limits, None, false)
}

/// Apply the exclusion, protected-path, and Host read-policy gates.
fn gate(relative: &str, policy: &ReadPolicy) -> Option<ReadOutcome> {
    gate_reason(relative, policy)
        .map(|reason| ReadOutcome::Denied { message: reason })
}

/// The reason a relative path is refused, if it is.
///
/// Shared by the handle-bound read and the handle-bound listing so both apply
/// the same exclusion, protected-path, and policy gates to the name they
/// verified against the opened handle.
pub(crate) fn gate_reason(
    relative: &str,
    policy: &ReadPolicy,
) -> Option<String> {
    if excluded_component(relative, &DEFAULT_EXCLUDED_DIRECTORIES).is_some() {
        return Some("Path is inside the excluded directory.".to_owned());
    }
    if is_model_protected_workspace_path(relative) {
        return Some(
            "Path is protected from model-facing workspace inspection."
                .to_owned(),
        );
    }
    authorize_read(relative, policy).err()
}

/// Metadata of an OPENED directory handle.
fn directory_handle_metadata(directory: &Dir) -> Option<std::fs::Metadata> {
    directory.try_clone().ok()?.into_std_file().metadata().ok()
}

/// The workspace-relative name of an opened file, derived from the held root
/// and leaf handles.
///
/// `None` means the name could not be derived or is not a plain relative path:
/// an unresolvable query, a path outside the root, a non-UTF-8 component, a
/// non-normal component, or an alternate-data-stream/device spelling. Every
/// one of those is refused by the caller.
#[cfg(windows)]
pub(crate) fn handle_relative_name(
    workspace: &Dir,
    file: &std::fs::File,
) -> Option<WorkspaceRelativePath> {
    let root = workspace.try_clone().ok()?.into_std_file();
    let root_path = winx::file::get_file_path(&root).ok()?;
    let leaf_path = winx::file::get_file_path(file).ok()?;
    let relative = leaf_path.strip_prefix(&root_path).ok()?;
    let mut parts: Vec<String> = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return None;
        };
        let part = part.to_str()?;
        // Stream and device spellings are not supported names here.
        if part.is_empty() || part.contains(':') {
            return None;
        }
        parts.push(part.to_owned());
    }
    if parts.is_empty() {
        return None;
    }
    WorkspaceRelativePath::parse(&parts.join("/")).ok()
}

/// No supported handle-to-name query here, so the route refuses.
#[cfg(not(windows))]
pub(crate) fn handle_relative_name(
    _workspace: &Dir,
    _file: &std::fs::File,
) -> Option<WorkspaceRelativePath> {
    None
}

/// Map one walk/open failure onto the read surface.
///
/// A link or reparse point on the scoped path is a refusal; anything else is
/// a bounded failure. Neither message carries a path or an OS error string.
fn open_refusal(error: &io::Error) -> ReadOutcome {
    if is_link_refusal(error) {
        return ReadOutcome::Denied {
            message: "Path crosses a link or reparse point.".to_owned(),
        };
    }
    ReadOutcome::Failed {
        message: "Cannot open file handle-relative.".to_owned(),
    }
}

fn is_link_refusal(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(WINDOWS_STOPPED_ON_SYMLINK)
    }
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(UNIX_ELOOP)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = error;
        false
    }
}
