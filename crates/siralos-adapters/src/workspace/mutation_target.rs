//! Create-target resolution shared by approved mutation tools.

use std::path::Path;

use crate::workspace::fs::normalize_join;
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

/// Resolve a not-yet-existing creation target in host-wide full-access mode.
///
/// Absolute requests and relative requests that leave the workspace through
/// `..` are allowed. The parent must exist; the target itself must not. The
/// returned leaf is one validated OS file-name component.
pub(crate) fn resolve_host_create_target(
    root: &Path,
    requested: &str,
) -> Result<PendingTarget, PathRejection> {
    if requested.contains('\0') {
        return Err(PathRejection::NullByte);
    }
    if requested.is_empty() {
        return Err(PathRejection::Empty);
    }
    if requested.ends_with('/') || requested.ends_with('\\') {
        return Err(PathRejection::InvalidCharacter);
    }
    let canonical_root = std::fs::canonicalize(root).map_err(|_| {
        PathRejection::Unresolvable(
            "workspace root is not accessible".to_owned(),
        )
    })?;
    let candidate = if std::path::Path::new(requested).is_absolute() {
        std::path::PathBuf::from(requested)
    } else {
        normalize_join(&canonical_root, requested)
    };
    let leaf = candidate
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .ok_or(PathRejection::InvalidCharacter)?;
    let parent = candidate.parent().ok_or(PathRejection::InvalidCharacter)?;
    let canonical_parent = std::fs::canonicalize(parent).map_err(|_| {
        PathRejection::Unresolvable(
            "requested parent is not accessible".to_owned(),
        )
    })?;
    Ok(PendingTarget { parent: canonical_parent, leaf: leaf.to_owned() })
}
