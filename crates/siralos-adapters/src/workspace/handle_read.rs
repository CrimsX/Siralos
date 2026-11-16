//! Handle-bound exact read (Phase 2a proof; tests only).
//!
//! The ordinary read route authorizes a resolved name and later opens that
//! pathname. The post-open check compares the handle against the stat taken
//! *before* authorization, and `SECURITY.md` says canonicalize-then-open does
//! not bind the opened object against a same-user substitution between
//! validation and open.
//!
//! This route never re-resolves an authorized name. It starts from a directory
//! handle the caller opened, walks one validated component per open with
//! no-follow on each, and reads the bytes from the file handle that walk
//! produced:
//!
//! - the **authorized object** is the file handle returned by the last open;
//!   every step is `openat`-style relative to the handle just opened
//!   (`NtCreateFile` with a root-directory handle on Windows), so no name is
//!   re-resolved after the decision;
//! - the **bytes** come from that same handle through
//!   [`read_complete_bounded`], not from a second open or a re-stat.
//!
//! `cap-std`/`cap-fs-ext` apply no-follow to the final component of each open,
//! which is why the walk is one component per call: a single multi-component
//! open would leave the intermediate components followed.

use cap_fs_ext::{DirExt, OpenOptionsFollowExt};
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::{Dir, OpenOptions};
use std::io;

use siralos_core::tool::permission::ReadPolicy;
use siralos_core::workspace::bounds::WorkspaceLimits;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::authorize_read;
use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES,
    is_model_protected_workspace_path, read_complete_bounded,
};
use crate::workspace::list::excluded_component;
use crate::workspace::read::{ReadInput, ReadOutcome, project_read_bytes};

/// `ERROR_STOPPED_ON_SYMLINK` (Win32 error 681).
const WINDOWS_STOPPED_ON_SYMLINK: i32 = 681;
/// `ELOOP` on the platforms where `libc` is a dependency.
#[cfg(unix)]
const UNIX_ELOOP: i32 = libc::ELOOP;

/// Read one exact file through a handle-relative walk.
///
/// `workspace` is the directory handle the trusted fixture opened for the
/// canonical workspace root. Every refusal happens before any byte is read:
/// the requested name is validated and checked against the excluded-directory,
/// protected-path, and Host read-policy gates first, then the walk runs, and
/// only the handle it produces is read.
pub(crate) fn read_file_handle_bound(
    workspace: &Dir,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    policy: &ReadPolicy,
) -> ReadOutcome {
    // 1. Validate the requested name exactly as the ordinary route does.
    let relative = match WorkspaceRelativePath::parse(&input.path) {
        Ok(path) => path,
        Err(rejection) => {
            return ReadOutcome::Denied { message: rejection.to_string() };
        }
    };
    let relative = relative.as_str().to_owned();
    // 2. The same gates, in the same order, decided against the relative path
    // the walk will use — before anything is opened.
    if excluded_component(&relative, &DEFAULT_EXCLUDED_DIRECTORIES).is_some() {
        return ReadOutcome::Denied {
            message: "Path is inside the excluded directory.".to_owned(),
        };
    }
    if is_model_protected_workspace_path(&relative) {
        return ReadOutcome::Denied {
            message:
                "Path is protected from model-facing workspace inspection."
                    .to_owned(),
        };
    }
    if let Err(reason) = authorize_read(&relative, policy) {
        return ReadOutcome::Denied { message: reason };
    }

    // 3. Walk the parent components, one validated component per no-follow
    // open, each relative to the handle opened before it.
    let parsed = WorkspaceRelativePath::parse(&relative)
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
        match opened {
            Ok(directory) => current = Some(directory),
            Err(error) => return open_refusal(&error),
        }
    }

    // 4. Open the leaf without following a link or reparse point, then confirm
    // from the OPENED HANDLE that it is a regular file.
    let mut options = OpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    let opened = match current.as_ref() {
        None => workspace.open_with(file_name, &options),
        Some(directory) => directory.open_with(file_name, &options),
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(error) => return open_refusal(&error),
    };
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return ReadOutcome::Failed {
                message: "Target is not a regular file.".to_owned(),
            };
        }
        Err(_) => {
            return ReadOutcome::Failed {
                message: "Cannot inspect file.".to_owned(),
            };
        }
    }

    // 5. The bytes come from that handle, through the existing bounded reader.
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

    // 6. Project exactly like the ordinary route.
    project_read_bytes(&bytes, relative, input, limits, None, false)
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
