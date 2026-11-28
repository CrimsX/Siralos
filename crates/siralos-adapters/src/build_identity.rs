//! Byte verification for declared build identities (Phase 3/4).
//!
//! A declared build identity is only meaningful if its declared bytes are
//! the bytes actually in the workspace. This module re-reads every declared
//! input and the declared output through the shared bounded complete-read
//! primitive and reports the first drift as a typed refusal.
//!
//! The verification is read-only by construction: it opens files for
//! reading, hashes the exact complete bytes it read, and never stages,
//! repairs, or rewrites anything. A drift therefore leaves the workspace
//! byte-identical to how it was found.

use std::path::Path;

use siralos_core::composition::lock::LockBuildIdentity;
use siralos_core::identity::sha256_hex;

use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};

/// Stable code for a declared build input that does not match its bytes.
pub const BUILD_INPUT_DRIFT: &str = "BUILD_INPUT_DRIFT";
/// Stable code for a declared build output that does not match its bytes.
pub const BUILD_OUTPUT_DRIFT: &str = "BUILD_OUTPUT_DRIFT";
/// Stable code for a build identity that is not a valid declaration.
pub const BUILD_DECLARATION_INVALID: &str = "BUILD_DECLARATION_INVALID";
/// Maximum bytes accepted for one declared build input or output.
pub const MAX_BUILD_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Why one declared build path could not be confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildDriftReason {
    /// The identity itself is not a valid declaration; nothing was read.
    InvalidDeclaration,
    /// The path does not exist.
    Missing,
    /// The path is a symlink or is not a regular file.
    NotRegular,
    /// The file exceeds [`MAX_BUILD_FILE_BYTES`].
    TooLarge,
    /// The file could not be read for another I/O reason.
    Unreadable,
    /// The bytes were read completely but hash to a different digest.
    DigestMismatch,
}

impl BuildDriftReason {
    /// Stable machine-branchable code for this reason.
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidDeclaration => "INVALID_DECLARATION",
            Self::Missing => "MISSING",
            Self::NotRegular => "NOT_REGULAR",
            Self::TooLarge => "TOO_LARGE",
            Self::Unreadable => "UNREADABLE",
            Self::DigestMismatch => "DIGEST_MISMATCH",
        }
    }
}

/// One typed build-drift refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildDrift {
    /// [`BUILD_INPUT_DRIFT`] or [`BUILD_OUTPUT_DRIFT`].
    pub code: &'static str,
    /// The module whose declared build drifted.
    pub module_id: String,
    /// The workspace-relative path that drifted.
    pub path: String,
    /// The digest the declaration pins.
    pub expected: String,
    /// The digest actually observed, when bytes were read.
    pub actual: Option<String>,
    /// Why the path could not be confirmed.
    pub reason: BuildDriftReason,
    /// The declaration refusal's detail, when the identity itself is invalid.
    pub detail: Option<String>,
}

impl BuildDrift {
    /// Stable machine-branchable code for this refusal.
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl std::fmt::Display for BuildDrift {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        if let Some(detail) = &self.detail {
            return write!(formatter, "{}: {detail}", self.code);
        }
        match &self.actual {
            Some(actual) => write!(
                formatter,
                "{}: {} declares {} but the bytes are {}",
                self.code, self.path, self.expected, actual
            ),
            None => write!(
                formatter,
                "{}: {} ({}) declares {}",
                self.code,
                self.path,
                self.reason.code(),
                self.expected
            ),
        }
    }
}

impl std::error::Error for BuildDrift {}

fn check_path(
    root: &Path,
    module_id: &str,
    code: &'static str,
    path: &str,
    expected: &str,
) -> Result<(), Box<BuildDrift>> {
    let drift = |reason, actual| BuildDrift {
        code,
        module_id: module_id.to_owned(),
        path: path.to_owned(),
        expected: expected.to_owned(),
        actual,
        reason,
        detail: None,
    };
    let joined = crate::workspace::fs::normalize_join(root, path);
    match read_complete_file_bounded(&joined, MAX_BUILD_FILE_BYTES) {
        BoundedFileRead::Complete(bytes) => {
            let computed = sha256_hex(&bytes);
            if computed == expected {
                Ok(())
            } else {
                Err(Box::new(drift(
                    BuildDriftReason::DigestMismatch,
                    Some(computed),
                )))
            }
        }
        BoundedFileRead::TooLarge => {
            Err(Box::new(drift(BuildDriftReason::TooLarge, None)))
        }
        BoundedFileRead::NotReadable => {
            let missing =
                std::fs::symlink_metadata(&joined).is_err_and(|error| {
                    error.kind() == std::io::ErrorKind::NotFound
                });
            Err(Box::new(drift(
                if missing {
                    BuildDriftReason::Missing
                } else {
                    BuildDriftReason::NotRegular
                },
                None,
            )))
        }
        BoundedFileRead::IoError(_) => {
            Err(Box::new(drift(BuildDriftReason::Unreadable, None)))
        }
    }
}

/// Verify one declared build identity against the workspace bytes.
///
/// Inputs are checked in declaration order, then the output, so the first
/// reported drift is the first declared path that does not match. Nothing
/// is written: a refusal leaves every file as it was.
///
/// # Errors
///
/// Returns a boxed [`BuildDrift`] for the first declared path that is
/// missing, is not a regular file, exceeds [`MAX_BUILD_FILE_BYTES`],
/// cannot be read, or hashes to a different digest, and for an identity
/// that is not a valid declaration (checked before any read).
pub fn verify_build_identity(
    root: &Path,
    identity: &LockBuildIdentity,
) -> Result<(), Box<BuildDrift>> {
    // Validate the declaration before touching the filesystem: a public
    // struct with public fields can arrive unvalidated, and an escaping
    // path would otherwise be joined and read. Producers (lock parsing and
    // `create_workspace_lock_v2`) already validate; this is the boundary.
    if let Err(error) = identity.validate() {
        return Err(Box::new(BuildDrift {
            code: BUILD_DECLARATION_INVALID,
            module_id: identity.module_id.clone(),
            path: identity.output_path.clone(),
            expected: String::new(),
            actual: None,
            reason: BuildDriftReason::InvalidDeclaration,
            detail: Some(error.message),
        }));
    }
    for input in &identity.inputs {
        check_path(
            root,
            &identity.module_id,
            BUILD_INPUT_DRIFT,
            &input.path,
            &input.digest,
        )?;
    }
    check_path(
        root,
        &identity.module_id,
        BUILD_OUTPUT_DRIFT,
        &identity.output_path,
        &identity.output_digest,
    )
}

#[cfg(test)]
mod build_identity_tests {
    use super::*;
    use siralos_core::composition::lock::LockBuildInput;
    use std::collections::BTreeMap;
    use std::fs::{create_dir_all, write};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A fresh scratch directory. The sequence keeps two tests that start in
    /// the same clock tick from sharing one directory.
    fn workspace() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("siralos-build-verify-{nonce}-{sequence}"));
        create_dir_all(&path).expect("temp root");
        path
    }

    fn seeded() -> (std::path::PathBuf, LockBuildIdentity) {
        let root = workspace();
        write(root.join("Cargo.toml"), b"manifest-bytes").expect("input");
        write(root.join("Cargo.lock"), b"lock-bytes").expect("input");
        write(root.join("outline.wasm"), b"artifact-bytes").expect("output");
        let identity = LockBuildIdentity {
            module_id: "rust-outline".to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: vec![
                LockBuildInput {
                    path: "Cargo.toml".to_owned(),
                    digest: sha256_hex(b"manifest-bytes"),
                },
                LockBuildInput {
                    path: "Cargo.lock".to_owned(),
                    digest: sha256_hex(b"lock-bytes"),
                },
            ],
            output_path: "outline.wasm".to_owned(),
            output_digest: sha256_hex(b"artifact-bytes"),
        };
        (root, identity)
    }

    fn snapshot(root: &Path) -> BTreeMap<String, String> {
        let mut state = BTreeMap::new();
        for entry in std::fs::read_dir(root).expect("list") {
            let entry = entry.expect("entry");
            if entry.file_type().expect("type").is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let bytes = std::fs::read(entry.path()).expect("read");
                state.insert(name, sha256_hex(&bytes));
            }
        }
        state
    }

    #[test]
    fn matching_inputs_and_output_verify() {
        let (root, identity) = seeded();
        assert_eq!(verify_build_identity(&root, &identity), Ok(()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_input_is_reported_as_input_drift() {
        let (root, identity) = seeded();
        std::fs::remove_file(root.join("Cargo.lock")).expect("remove");
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.code, BUILD_INPUT_DRIFT);
        assert_eq!(drift.path, "Cargo.lock");
        assert_eq!(drift.reason, BuildDriftReason::Missing);
        assert_eq!(drift.reason.code(), "MISSING");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_wrong_digest_is_reported_with_the_observed_digest() {
        let (root, identity) = seeded();
        write(root.join("Cargo.toml"), b"changed-bytes").expect("rewrite");
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.code, BUILD_INPUT_DRIFT);
        assert_eq!(drift.reason, BuildDriftReason::DigestMismatch);
        assert_eq!(drift.actual, Some(sha256_hex(b"changed-bytes")));
        assert_ne!(drift.actual.as_deref(), Some(drift.expected.as_str()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn output_drift_uses_the_output_code() {
        let (root, identity) = seeded();
        write(root.join("outline.wasm"), b"rebuilt-differently")
            .expect("rewrite");
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.code, BUILD_OUTPUT_DRIFT);
        assert_eq!(drift.path, "outline.wasm");
        assert_eq!(drift.code(), BUILD_OUTPUT_DRIFT);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_regular_input_is_refused() {
        let (root, identity) = seeded();
        std::fs::remove_file(root.join("Cargo.toml")).expect("remove");
        std::fs::create_dir(root.join("Cargo.toml")).expect("dir");
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.code, BUILD_INPUT_DRIFT);
        assert_eq!(drift.reason, BuildDriftReason::NotRegular);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_oversized_input_is_refused_without_hashing_a_prefix() {
        let (root, _identity) = seeded();
        let big = vec![0u8; MAX_BUILD_FILE_BYTES + 1];
        write(root.join("Cargo.toml"), &big).expect("oversize input");
        let identity = LockBuildIdentity {
            module_id: "rust-outline".to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: vec![LockBuildInput {
                path: "Cargo.toml".to_owned(),
                digest: sha256_hex(&big),
            }],
            output_path: "outline.wasm".to_owned(),
            output_digest: sha256_hex(b"artifact-bytes"),
        };
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.reason, BuildDriftReason::TooLarge);
        assert_eq!(drift.actual, None, "no partial read is hashed");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_refusal_writes_nothing() {
        let (root, identity) = seeded();
        write(root.join("outline.wasm"), b"drifted").expect("rewrite");
        let before = snapshot(&root);
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.code, BUILD_OUTPUT_DRIFT);
        let after = snapshot(&root);
        assert_eq!(before, after, "verification must not write");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn verified_identities_write_nothing_either() {
        let (root, identity) = seeded();
        let before = snapshot(&root);
        verify_build_identity(&root, &identity).expect("verified");
        assert_eq!(snapshot(&root), before);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A real file symlink needs a privilege this Windows host may not grant;
    /// the row stays unrun rather than passing on a missing fixture.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs file-symlink creation; run with --ignored where allowed"]
    fn a_symlinked_input_is_refused_without_following_it() {
        let (root, mut identity) = seeded();
        let target = root.join("outline.wasm");
        let link = root.join("linked.toml");
        std::os::windows::fs::symlink_file(&target, &link).expect(
            "this host cannot create a file symlink; the row stays unverified",
        );
        identity.inputs.push(LockBuildInput {
            path: "linked.toml".to_owned(),
            digest: sha256_hex(b"artifact-bytes"),
        });
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.reason, BuildDriftReason::NotRegular);
        let _ = std::fs::remove_dir_all(root);
    }

    /// On Unix an ordinary user can create a file symlink, so this row runs
    /// here instead of being deferred.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_input_is_refused_without_following_it() {
        let (root, mut identity) = seeded();
        let target = root.join("outline.wasm");
        let link = root.join("linked.toml");
        std::os::unix::fs::symlink(&target, &link)
            .expect("an ordinary user can create a file symlink on unix");
        identity.inputs.push(LockBuildInput {
            path: "linked.toml".to_owned(),
            digest: sha256_hex(b"artifact-bytes"),
        });
        let drift =
            verify_build_identity(&root, &identity).expect_err("drift");
        assert_eq!(drift.reason, BuildDriftReason::NotRegular);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unvalidated_identity_is_refused_before_any_read() {
        let (root, mut identity) = seeded();
        identity.inputs[0].path = "../outside.toml".to_owned();
        let drift =
            verify_build_identity(&root, &identity).expect_err("refused");
        assert_eq!(drift.code, BUILD_DECLARATION_INVALID);
        assert_eq!(drift.reason, BuildDriftReason::InvalidDeclaration);
        assert!(drift.detail.is_some(), "the refusal carries its reason");
        let _ = std::fs::remove_dir_all(root);
    }
}
