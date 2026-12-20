//! Reference resolvers and materializer (Stage 3 milestone 5; R13.3).
//!
//! Mirrors `packages/adapters/src/reference/{resolver,materializer}*`.
//!
//! The local-directory resolver maps a declared source to a canonical
//! path plus a bounded manifest fingerprint: every regular file beneath
//! the root is enumerated (symlinks are never traversed; special files
//! make the manifest non-fingerprintable — fail closed with a precise
//! reason) and hashed with SHA-256 under an explicit per-file cap, then
//! the fingerprint is the SHA-256 of the canonical JSON manifest of
//! sorted relative paths + hashes.
//!
//! The REAL production repository backend always reports the source
//! unavailable: repository resolution requires sandboxed git execution,
//! which is unavailable at this stage — nothing is ever spawned or
//! fetched. The deterministic fake repository backend is a replay-only
//! fixture and lives in the harness
//! (`harness/src/harness/replay_fixtures.rs`).

use serde_json::json;
use siralos_core::identity::Sha256;
use siralos_core::identity::{canonicalize_json, sha256_hex_str};
use siralos_core::reference::{
    MaterializationOutcome, MaterializationStatus, ReferenceLimits,
    ReferenceMaterializerPort, ReferenceResolutionOutcome,
    ReferenceResolverPort, ReferenceSource, RepositoryRef,
    ResolvedReferenceIdentity,
};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// REPOSITORY_RESOLUTION_UNAVAILABLE_MESSAGE.
pub const REPOSITORY_RESOLUTION_UNAVAILABLE_MESSAGE: &str = "repository resolution requires sandboxed git execution, which is unavailable at this stage";

/// The REAL production repository backend: always reports the source
/// unavailable. No sandboxed git execution exists at this stage — nothing
/// is spawned and nothing is fetched.
pub struct UnavailableRepositoryBackend;

impl UnavailableRepositoryBackend {
    /// Resolve nothing; report the typed unavailable boundary.
    pub fn resolve_commit(
        &self,
        _origin: &str,
        _ref: &RepositoryRef,
        _allow_mutable_refs: bool,
    ) -> ReferenceResolutionOutcome {
        ReferenceResolutionOutcome::Unavailable {
            reason: REPOSITORY_RESOLUTION_UNAVAILABLE_MESSAGE.to_owned(),
        }
    }
}

/// MUTABLE_REF_REFUSAL_MESSAGE.
pub const MUTABLE_REF_REFUSAL_MESSAGE: &str =
    "mutable repository ref requires an explicit pinned commit/tag";

/// Resolver that routes repository sources through a revision backend.
pub struct RepositoryResolver<B> {
    /// backend.
    pub backend: B,
}

impl<B> ReferenceResolverPort for RepositoryResolver<B>
where
    B: Fn(&str, &RepositoryRef, bool) -> ReferenceResolutionOutcome
        + Send
        + Sync,
{
    fn resolve_identity(
        &self,
        source: &ReferenceSource,
        allow_mutable_refs: bool,
    ) -> ReferenceResolutionOutcome {
        let ReferenceSource::Repository { repository, r#ref } = source else {
            return ReferenceResolutionOutcome::Unavailable {
                reason: "This resolver only handles repository sources."
                    .to_owned(),
            };
        };
        let outcome = (self.backend)(repository, r#ref, allow_mutable_refs);
        match outcome {
            ReferenceResolutionOutcome::Resolved {
                identity:
                    ResolvedReferenceIdentity::Repository {
                        origin,
                        commit,
                        ..
                    },
            } => ReferenceResolutionOutcome::Resolved {
                identity:
                    ResolvedReferenceIdentity::Repository {
                        origin,
                        commit,
                        requested_ref: r#ref.clone(),
                    },
            },
            ReferenceResolutionOutcome::Resolved { .. } => ReferenceResolutionOutcome::Failed {
                reason: "Repository backend returned a non-repository identity.".to_owned(),
            },
            other => other,
        }
    }
}

/// Manifest entry budget factor for non-file entries.
const MAX_DIRECTORY_ENTRIES_FACTOR: usize = 2;
const MAX_MANIFEST_DEPTH: usize = 64;

enum ManifestOutcome {
    /// Successful manifest enumeration.
    Ok {
        /// Sorted (relativePath, sha256) pairs.
        files: Vec<(String, String)>,
    },
    /// Failed outcome.
    Failed {
        /// Exact reference-failure reason.
        reason: String,
    },
}

/// Bounded, deterministic manifest enumeration. Every entry is inspected
/// with symlink metadata (symlinks skipped, never traversed; special
/// files fail the manifest); regular files are size-checked and SHA-256
/// hashed through a bounded read loop (a short read is never treated as
/// EOF, and a file grown past the cap after inspection fails the
/// manifest).
fn build_manifest(root: &Path, limits: &ReferenceLimits) -> ManifestOutcome {
    let mut files: Vec<(String, String)> = Vec::new();
    let mut total_bytes: usize = 0;
    let mut directories_visited: usize = 0;
    let mut entries_examined: usize = 0;
    let mut pending: Vec<(std::path::PathBuf, String)> =
        vec![(root.to_path_buf(), String::new())];
    while let Some((directory, relative)) = pending.pop() {
        directories_visited += 1;
        if directories_visited > limits.max_manifest_entries {
            return ManifestOutcome::Failed {
                reason: format!(
                    "Reference manifest is too large: more than {} directories.",
                    limits.max_manifest_entries
                ),
            };
        }
        if relative.split('/').count() > MAX_MANIFEST_DEPTH {
            return ManifestOutcome::Failed {
                reason: format!(
                    "Reference manifest is too large: directory depth exceeds {MAX_MANIFEST_DEPTH}."
                ),
            };
        }
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                return ManifestOutcome::Failed {
                    reason: format!(
                        "Cannot enumerate reference directory: {}",
                        describe_fs_error(&error)
                    ),
                };
            }
        };
        let mut names: BTreeSet<String> = BTreeSet::new();
        for entry in entries.flatten() {
            entries_examined += 1;
            if entries_examined
                > limits.max_manifest_entries * MAX_DIRECTORY_ENTRIES_FACTOR
            {
                return ManifestOutcome::Failed {
                    reason: "Reference manifest is too large: entry budget exceeded.".to_owned(),
                };
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                return ManifestOutcome::Failed {
                    reason:
                        "Reference manifest contains an unsupported filename"
                            .to_owned(),
                };
            };
            names.insert(name.to_owned());
        }
        for name in names {
            let absolute = directory.join(&name);
            let relative_path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let metadata = match std::fs::symlink_metadata(&absolute) {
                Ok(metadata) => metadata,
                Err(error) => {
                    return ManifestOutcome::Failed {
                        reason: format!(
                            "Cannot inspect reference entry {relative_path}: {}",
                            describe_fs_error(&error)
                        ),
                    };
                }
            };
            let file_type = metadata.file_type();
            if crate::workspace::fs::is_link_or_reparse(&metadata) {
                // Symlinks are never traversed and never enter the manifest.
                continue;
            }
            if file_type.is_dir() {
                pending.push((absolute, relative_path));
                continue;
            }
            if !file_type.is_file() {
                return ManifestOutcome::Failed {
                    reason: format!(
                        "Reference manifest is not fingerprintable: special file at {relative_path}."
                    ),
                };
            }
            if metadata.len() as usize > limits.max_file_sha256_bytes {
                return ManifestOutcome::Failed {
                    reason: format!(
                        "Reference manifest is not fingerprintable: file at {relative_path} is {} bytes (limit {}).",
                        metadata.len(),
                        limits.max_file_sha256_bytes
                    ),
                };
            }
            let hash = match hash_file_bounded(
                &absolute,
                limits.max_file_sha256_bytes,
            ) {
                Ok(hash) => hash,
                Err(reason) => return ManifestOutcome::Failed { reason },
            };
            files.push((relative_path, hash));
            total_bytes += metadata.len() as usize;
            if files.len() > limits.max_manifest_entries {
                return ManifestOutcome::Failed {
                    reason: format!(
                        "Reference manifest is too large: more than {} files.",
                        limits.max_manifest_entries
                    ),
                };
            }
            if total_bytes > limits.max_manifest_bytes {
                return ManifestOutcome::Failed {
                    reason: format!(
                        "Reference manifest is too large: more than {} bytes.",
                        limits.max_manifest_bytes
                    ),
                };
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    ManifestOutcome::Ok { files }
}

/// Bounded SHA-256 of one regular file (explicit-offset read loop).
fn hash_file_bounded(
    absolute: &Path,
    max_bytes: usize,
) -> Result<String, String> {
    let mut file = std::fs::File::open(absolute).map_err(|error| {
        format!("Cannot read reference file: {}", describe_fs_error(&error))
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: usize = 0;
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            format!(
                "Cannot hash reference file: {}",
                describe_fs_error(&error)
            )
        })?;
        if read == 0 {
            break;
        }
        total += read;
        if total > max_bytes {
            return Err(format!(
                "Reference manifest is not fingerprintable: file exceeds {max_bytes} bytes."
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finish())
}

fn describe_fs_error(error: &std::io::Error) -> String {
    // Class only: the OS message carries the absolute path, which must never
    // reach a typed, report-safe reason.
    match error.kind() {
        std::io::ErrorKind::NotFound => "no such file or directory".to_owned(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        _ => "filesystem operation failed".to_owned(),
    }
}

/// Exact UTF-8 text for a canonical local-directory root.
///
/// The canonical path is part of the reference identity. A lossy conversion
/// could collapse distinct roots into one identity, so a non-Unicode root
/// fails closed before any manifest hashing or identity construction.
fn canonical_root_text(
    canonical: &Path,
) -> Result<&str, ReferenceResolutionOutcome> {
    canonical.to_str().ok_or_else(|| ReferenceResolutionOutcome::Failed {
        reason: "Reference path is not valid UTF-8.".to_owned(),
    })
}

/// Local-directory resolver: canonicalize the declared path, require a
/// directory, and fingerprint its bounded manifest.
pub struct LocalDirectoryResolver {
    /// Effective limits.
    pub limits: ReferenceLimits,
}

impl ReferenceResolverPort for LocalDirectoryResolver {
    fn resolve_identity(
        &self,
        source: &ReferenceSource,
        _allow_mutable_refs: bool,
    ) -> ReferenceResolutionOutcome {
        let ReferenceSource::LocalDirectory { path } = source else {
            return ReferenceResolutionOutcome::Unavailable {
                reason: "This resolver only handles local-directory sources."
                    .to_owned(),
            };
        };
        let canonical = match std::fs::canonicalize(path) {
            Ok(canonical) => canonical,
            Err(error) => {
                return ReferenceResolutionOutcome::Unavailable {
                    reason: format!(
                        "Reference path cannot be resolved: {}",
                        describe_fs_error(&error)
                    ),
                };
            }
        };
        let canonical_text = match canonical_root_text(&canonical) {
            Ok(text) => text,
            Err(outcome) => return outcome,
        };
        let metadata = match std::fs::metadata(&canonical) {
            Ok(metadata) => metadata,
            Err(error) => {
                return ReferenceResolutionOutcome::Unavailable {
                    reason: format!(
                        "Reference path is not accessible: {}",
                        describe_fs_error(&error)
                    ),
                };
            }
        };
        if !metadata.is_dir() {
            return ReferenceResolutionOutcome::Failed {
                reason: "Reference path is not a directory.".to_owned(),
            };
        }
        let manifest = build_manifest(&canonical, &self.limits);
        let files = match manifest {
            ManifestOutcome::Ok { files } => files,
            ManifestOutcome::Failed { reason } => {
                return ReferenceResolutionOutcome::Failed { reason };
            }
        };
        let entries: Vec<serde_json::Value> = files
            .iter()
            .map(|(relative_path, hash)| json!({ "relativePath": relative_path, "sha256": hash }))
            .collect();
        let fingerprint =
            sha256_hex_str(&canonicalize_json(&json!({ "files": entries })));
        ReferenceResolutionOutcome::Resolved {
            identity: ResolvedReferenceIdentity::LocalDirectory {
                canonical_path: canonical_text.to_owned(),
                fingerprint,
            },
        }
    }
}

/// Dispatch resolver: routes by source kind; a missing side fails closed
/// as unavailable.
#[derive(Default)]
pub struct ReferenceResolverDispatch {
    /// local.
    pub local: Option<Arc<dyn ReferenceResolverPort>>,
    /// repository.
    pub repository: Option<Arc<dyn ReferenceResolverPort>>,
}

impl ReferenceResolverPort for ReferenceResolverDispatch {
    fn resolve_identity(
        &self,
        source: &ReferenceSource,
        allow_mutable_refs: bool,
    ) -> ReferenceResolutionOutcome {
        match source {
            ReferenceSource::LocalDirectory { .. } => match &self.local {
                Some(local) => {
                    local.resolve_identity(source, allow_mutable_refs)
                }
                None => ReferenceResolutionOutcome::Unavailable {
                    reason: "Local-directory resolution is not configured."
                        .to_owned(),
                },
            },
            ReferenceSource::Repository { .. } => match &self.repository {
                Some(repository) => {
                    repository.resolve_identity(source, allow_mutable_refs)
                }
                None => ReferenceResolutionOutcome::Unavailable {
                    reason: "Repository resolution is not configured."
                        .to_owned(),
                },
            },
        }
    }
}

/// REPOSITORY_MATERIALIZATION_UNAVAILABLE_MESSAGE.
pub const REPOSITORY_MATERIALIZATION_UNAVAILABLE_MESSAGE: &str = "repository materialization requires sandboxed git execution, which is unavailable at this stage";

#[derive(Default)]
struct MaterializerState {
    statuses: HashMap<String, MaterializationStatus>,
}

/// The REAL production materializer: local-directory references need no
/// copy — the directory IS the reference (`materialize` returns the
/// canonical path with zero filesystem operations and status
/// `not-required`); repository references fail closed as `unavailable` —
/// materialization requires sandboxed git execution, which is unavailable
/// at this stage, so nothing is ever created or fetched.
#[derive(Default)]
pub struct ReferenceMaterializer {
    state: std::sync::Mutex<MaterializerState>,
}

impl ReferenceMaterializer {
    #[must_use]
    /// new.
    pub fn new() -> Self {
        Self::default()
    }
}

impl ReferenceMaterializerPort for ReferenceMaterializer {
    /// materialize.
    fn materialize(
        &self,
        reference_id: &str,
        identity: &siralos_core::reference::ResolvedReferenceIdentity,
    ) -> MaterializationOutcome {
        match identity {
            ResolvedReferenceIdentity::LocalDirectory {
                canonical_path,
                ..
            } => {
                // No copy: the directory IS the reference. Zero filesystem
                // operations are performed.
                self.state
                    .lock()
                    .expect("materializer state")
                    .statuses
                    .insert(
                        reference_id.to_owned(),
                        MaterializationStatus::NotRequired,
                    );
                MaterializationOutcome::Materialized {
                    root: canonical_path.clone(),
                }
            }
            ResolvedReferenceIdentity::Repository { .. } => {
                self.state
                    .lock()
                    .expect("materializer state")
                    .statuses
                    .insert(
                        reference_id.to_owned(),
                        MaterializationStatus::Unavailable,
                    );
                MaterializationOutcome::Unavailable {
                    reason: REPOSITORY_MATERIALIZATION_UNAVAILABLE_MESSAGE
                        .to_owned(),
                }
            }
        }
    }

    /// Lifecycle status.
    fn status(&self, reference_id: &str) -> MaterializationStatus {
        self.state
            .lock()
            .expect("materializer state")
            .statuses
            .get(reference_id)
            .copied()
            .unwrap_or(MaterializationStatus::NotMaterialized)
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalDirectoryResolver, canonical_root_text};
    use siralos_core::reference::{
        ReferenceLimits, ReferenceResolutionOutcome, ReferenceResolverPort,
        ReferenceSource, ResolvedReferenceIdentity,
    };
    use std::path::PathBuf;

    fn limits() -> ReferenceLimits {
        ReferenceLimits {
            max_references: 16,
            max_alias_length: 64,
            max_description_bytes: 512,
            max_repository_length: 2048,
            max_local_directory_path_length: 4096,
            max_commit_length: 64,
            max_tag_length: 128,
            max_branch_length: 128,
            max_manifest_entries: 10_000,
            max_manifest_bytes: 8 * 1024 * 1024,
            max_file_sha256_bytes: 1024 * 1024,
            max_revision_bindings: 64,
        }
    }

    fn resolver() -> LocalDirectoryResolver {
        LocalDirectoryResolver { limits: limits() }
    }

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "siralos-reference-{label}-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        root
    }

    fn non_unicode_component() -> std::ffi::OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![b'x', 0xff])
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0x0078u16, 0xD800u16])
        }
    }

    #[test]
    fn canonical_root_text_refuses_a_non_unicode_root() {
        let invalid = std::env::temp_dir().join(non_unicode_component());

        let outcome = canonical_root_text(&invalid)
            .expect_err("a non-Unicode canonical root is refused");

        match outcome {
            ReferenceResolutionOutcome::Failed { reason } => {
                assert_eq!(reason, "Reference path is not valid UTF-8.");
            }
            other => panic!("expected a typed Failed outcome, got {other:?}"),
        }
        assert_eq!(
            canonical_root_text(std::path::Path::new("valid/root"))
                .expect("valid UTF-8"),
            "valid/root"
        );
    }

    #[test]
    fn local_directory_resolver_still_resolves_a_utf8_root() {
        let root = scratch("utf8");
        std::fs::write(root.join("a.txt"), b"alpha").expect("file");
        let canonical = std::fs::canonicalize(&root).expect("canonical");
        let source = ReferenceSource::LocalDirectory {
            path: root.to_string_lossy().into_owned(),
        };

        let outcome = resolver().resolve_identity(&source, false);

        match outcome {
            ReferenceResolutionOutcome::Resolved {
                identity:
                    ResolvedReferenceIdentity::LocalDirectory {
                        canonical_path,
                        ..
                    },
            } => assert_eq!(
                canonical_path,
                canonical.to_str().expect("UTF-8 canonical root")
            ),
            other => panic!("expected a resolved identity, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn local_directory_resolver_refuses_a_non_unicode_canonical_root() {
        use std::os::unix::ffi::OsStringExt;
        let root = scratch("non-unicode");
        let invalid =
            root.join(std::ffi::OsString::from_vec(vec![b'd', 0xff]));
        std::fs::create_dir(&invalid).expect("non-Unicode directory");
        std::fs::write(invalid.join("a.txt"), b"content").expect("file");
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&invalid, &alias).expect("symlink");
        let source = ReferenceSource::LocalDirectory {
            path: alias.to_str().expect("the alias is UTF-8").to_owned(),
        };

        let outcome = resolver().resolve_identity(&source, false);

        match outcome {
            ReferenceResolutionOutcome::Failed { reason } => {
                assert!(reason.contains("UTF-8"), "{reason}");
            }
            other => panic!("expected a typed Failed outcome, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
