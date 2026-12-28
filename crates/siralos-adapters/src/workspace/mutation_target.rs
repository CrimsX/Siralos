//! Create-target resolution shared by approved mutation tools.

use std::path::Path;

use crate::workspace::resolve::{PathRejection, resolve_workspace_path};

/// One resolved not-yet-existing workspace target: the canonical parent
/// directory plus the validated leaf name.
pub(crate) struct PendingTarget {
    /// Canonical absolute parent directory (inside the workspace).
    pub(crate) parent: std::path::PathBuf,
    /// Validated leaf file name.
    pub(crate) leaf: String,
}

/// Split one requested workspace path into parent and leaf on either separator.
/// Backslashes are separators everywhere in this repository, so the split sees
/// both and agrees with the name gate about what was requested.
pub(crate) fn split_requested_parent(requested: &str) -> (&str, &str) {
    let index = requested.rfind(['/', '\\']);
    match index {
        Some(index) => (&requested[..index], &requested[index + 1..]),
        None => (".", requested),
    }
}

/// Resolve a target that must not exist yet (creation path).
///
/// The parent directory must resolve inside the canonical workspace root; the
/// leaf is one validated file-name component (no separators, `.`/`..`, NUL, or
/// drive syntax). The target itself is never canonicalized: it does not exist.
pub(crate) fn resolve_create_target(
    root: &Path,
    requested: &str,
) -> Result<PendingTarget, PathRejection> {
    if requested.contains('\0') {
        return Err(PathRejection::NullByte);
    }
    if requested.is_empty() {
        return Err(PathRejection::Empty);
    }
    if siralos_core::workspace::path::is_absolute_pattern(requested) {
        return Err(PathRejection::Absolute);
    }
    let (parent, leaf) = split_requested_parent(requested);
    if leaf.is_empty()
        || leaf == "."
        || leaf == ".."
        || leaf.contains('\\')
        || leaf.contains(':')
        || std::path::Path::new(leaf).components().count() != 1
    {
        return Err(PathRejection::InvalidCharacter);
    }
    if requested.split('/').any(|component| component.contains(':')) {
        return Err(PathRejection::InvalidCharacter);
    }
    let resolved_parent = if parent == "." || parent.is_empty() {
        resolve_workspace_path(root, ".")?
    } else {
        resolve_workspace_path(root, parent)?
    };
    Ok(PendingTarget {
        parent: resolved_parent.absolute_path,
        leaf: leaf.to_owned(),
    })
}
