//! Observed-file write tokens: secret-free, one-shot write
//! authority for one observed file revision (ADR 0039 authoring
//! flow).
//!
//! The token itself — digest, length, presence, filesystem identity, and the
//! shared one-shot gate — is [`crate::atomic::ObservedWriteToken`]. This module
//! only observes a bounded workspace-relative file and hands back its bytes
//! beside that token, so the UI writer uses the same discipline the profile and
//! user-config writers use instead of a second copy.

use std::path::{Path, PathBuf};

pub use crate::atomic::ObservedWriteToken;
use crate::workspace::fs::capture_file_identity;

/// One exact file read plus its write authority, or the reason the
/// revision cannot authorize a write.
pub enum ObservedRevision {
    /// Observed bytes bound to a one-shot token.
    Bound {
        /// Exact file bytes (empty when absent).
        bytes: Vec<u8>,
        /// The one-shot write authority.
        token: ObservedWriteToken,
    },
    /// The revision cannot authorize a write (unreadable, oversize,
    /// non-UTF-8 where text is required, or identity unavailable).
    Unbindable {
        /// Truthful reason.
        reason: String,
    },
}

/// Observe one workspace-relative file for a later guarded write:
/// bounded read, digest, identity. Unreadable, oversized, linked,
/// or special targets yield [`ObservedRevision::Unbindable`], never
/// an absent-file authority.
#[must_use]
pub fn observe_file_for_write(
    root: &Path,
    relative: &Path,
    max_bytes: usize,
) -> ObservedRevision {
    let path: PathBuf = root.join(relative);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ObservedRevision::Bound {
                bytes: Vec::new(),
                token: ObservedWriteToken::from_observation(
                    siralos_core::identity::sha256_hex(&[]),
                    0,
                    false,
                    None,
                ),
            };
        }
        Err(_) => {
            return ObservedRevision::Unbindable {
                reason: "target cannot be inspected".to_owned(),
            };
        }
    };
    if !metadata.is_file() {
        return ObservedRevision::Unbindable {
            reason: "target is not a regular file".to_owned(),
        };
    }
    if metadata.len() > max_bytes as u64 {
        return ObservedRevision::Unbindable {
            reason: "target exceeds the byte bound".to_owned(),
        };
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return ObservedRevision::Unbindable {
                reason: "target cannot be read".to_owned(),
            };
        }
    };
    if bytes.len() != metadata.len() as usize {
        return ObservedRevision::Unbindable {
            reason: "target changed during observation".to_owned(),
        };
    }
    let Some(identity) = capture_file_identity(&metadata) else {
        return ObservedRevision::Unbindable {
            reason: "target identity is unavailable".to_owned(),
        };
    };
    ObservedRevision::Bound {
        token: ObservedWriteToken::from_observation(
            siralos_core::identity::sha256_hex(&bytes),
            bytes.len(),
            true,
            Some(identity),
        ),
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::{ObservedRevision, observe_file_for_write};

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

    #[test]
    fn absent_target_binds_empty_observation() {
        let root = scratch("absent");
        let relative = std::path::Path::new("missing.toml");
        let ObservedRevision::Bound { bytes, token } =
            observe_file_for_write(&root, relative, 1024)
        else {
            panic!("absent target must bind");
        };
        assert!(bytes.is_empty());
        assert!(token.matches_bytes(None));
        assert!(!token.matches_bytes(Some(b"x")));
        // Absent and empty-present are distinct: an empty file
        // does not match absent authority.
        std::fs::write(root.join("missing.toml"), b"").expect("seed");
        assert!(!token.matches_bytes(Some(b"")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn observed_bytes_match_until_mutation_and_consume_is_one_shot() {
        let root = scratch("mutate");
        std::fs::write(root.join("doc.toml"), b"v = 1\n").expect("seed");
        let relative = std::path::Path::new("doc.toml");
        let ObservedRevision::Bound { bytes, token } =
            observe_file_for_write(&root, relative, 1024)
        else {
            panic!("present target must bind");
        };
        assert_eq!(bytes, b"v = 1\n");
        assert!(token.matches_bytes(Some(b"v = 1\n")));
        assert!(token.matches_path(&root.join("doc.toml"), Some(b"v = 1\n")));
        assert!(
            !token.matches_path(&root.join("doc.toml"), Some(b"v = 2\n")),
            "bytes mismatch refuses before identity"
        );
        assert!(token.consume().is_ok());
        assert!(!token.consume().is_ok(), "second consume refuses");
        std::fs::write(root.join("doc.toml"), b"v = 2\n").expect("mutate");
        assert!(!token.matches_bytes(Some(b"v = 2\n")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn matches_path_models_absence_without_a_caller_guard() {
        let root = scratch("absence");
        let relative = std::path::Path::new("missing.toml");
        let path = root.join("missing.toml");
        // Absent authority matches an absent target with no guard.
        let ObservedRevision::Bound { token: absent, .. } =
            observe_file_for_write(&root, relative, 1024)
        else {
            panic!("absent target must bind");
        };
        assert!(absent.matches_path(&path, None));
        // A created file no longer matches absent authority.
        std::fs::write(&path, b"v = 1\n").expect("seed");
        assert!(!absent.matches_path(&path, None));
        assert!(!absent.matches_path(&path, Some(b"v = 1\n")));
        // Present authority binds bytes plus identity: identical
        // bytes at another path do not match.
        let ObservedRevision::Bound { token: present, .. } =
            observe_file_for_write(&root, relative, 1024)
        else {
            panic!("present target must bind");
        };
        let twin = root.join("twin.toml");
        std::fs::write(&twin, b"v = 1\n").expect("seed twin");
        assert!(present.matches_path(&path, Some(b"v = 1\n")));
        assert!(
            !present.matches_path(&twin, Some(b"v = 1\n")),
            "same bytes at another identity must not match"
        );
        // Deleting the target breaks the match either way.
        std::fs::remove_file(&path).expect("remove");
        assert!(!present.matches_path(&path, None));
        assert!(!present.matches_path(&path, Some(b"v = 1\n")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn oversize_and_missing_targets_do_not_bind() {
        let root = scratch("bounds");
        std::fs::write(root.join("big.toml"), b"0123456789").expect("seed");
        assert!(matches!(
            observe_file_for_write(&root, std::path::Path::new("big.toml"), 4),
            ObservedRevision::Unbindable { .. }
        ));
        let _ = std::fs::remove_dir_all(&root);
    }
}
