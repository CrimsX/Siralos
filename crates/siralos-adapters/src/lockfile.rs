//! The workspace `siralos.lock` adapter (Stage 5.4, decision 50).
//!
//! Siralos verifies `siralos.lock` on the composition path and never writes
//! one there; normal execution must not silently modify the lock (ADR 0036
//! §12). The explicit Windows `siralos profile lock` command is the one
//! writer: it recomputes the current lock from the scoped effective profile
//! and the approved prebuilt outline record, then stages its bytes with
//! [`crate::atomic::stage_atomic`] and swaps them with
//! [`crate::atomic::StagedWrite::commit`], which owns the exclusive temporary
//! file, the regular-file check on the target, the symlink and special-target
//! refusals, and the cleanup on any failure. Loading re-derives the lock digest
//! from the parsed identities, so a hand-edited or corrupt lock is typed
//! invalid rather than trusted.

use std::path::Path;

use crate::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, read_complete_file_bounded,
};
use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockModuleIdentity,
    MAX_LOCK_BUILD_INPUTS, MAX_LOCK_PATH_BYTES, WorkspaceLock,
    create_workspace_lock, create_workspace_lock_v2,
};

use crate::build_identity::verify_build_identity;

/// Maximum `siralos.lock` size in bytes.
pub const MAX_SIRALOS_LOCK_BYTES: usize = 64 * 1024;

/// Module-count bound mirrored from the core lock model so untrusted
/// arrays are rejected before their entries are cloned or traversed.
const MAX_LOCK_MODULE_ENTRIES: usize = 16;
/// Build-count bound mirrored from the core lock model.
const MAX_LOCK_BUILD_ENTRIES: usize = 16;
/// Identity-field bounds mirrored from the core lock model so invalid
/// untrusted fields are refused before they are cloned.
const MAX_LOCK_ID_BYTES: usize = 64;
const LOCK_DIGEST_BYTES: usize = 64;

fn invalid_lock_identity() -> LockFailure {
    failure("siralos.lock contains invalid identity data".to_owned())
}

fn is_lock_hex64(value: &str) -> bool {
    value.len() == LOCK_DIGEST_BYTES
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_lock_profile_digest(digest: &str) -> Result<(), LockFailure> {
    if is_lock_hex64(digest) { Ok(()) } else { Err(invalid_lock_identity()) }
}

fn validate_lock_identity_fields(
    id: &str,
    path: &str,
    digest: &str,
) -> Result<(), LockFailure> {
    let id_ok = !id.is_empty()
        && id.len() <= MAX_LOCK_ID_BYTES
        && !id.chars().any(char::is_control);
    let path_ok = !path.is_empty()
        && path.len() <= MAX_LOCK_PATH_BYTES
        && siralos_core::workspace::path::validate_relative_path(path).is_ok();
    if id_ok && path_ok && is_lock_hex64(digest) {
        Ok(())
    } else {
        Err(invalid_lock_identity())
    }
}

fn lock_file_name() -> &'static str {
    "siralos.lock"
}

/// A typed lock-file failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockFailure {
    /// Bounded truthful message.
    pub message: String,
}

fn failure(message: impl Into<String>) -> LockFailure {
    LockFailure { message: message.into() }
}

/// The verification outcome against the on-disk lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockVerification {
    /// No lock file exists.
    Missing,
    /// The stored lock digest matches the recomputed one.
    Current,
    /// The stored lock digest differs; expected/actual recorded.
    Stale {
        /// The recomputed lock digest.
        expected: String,
        /// The stored lock digest.
        actual: String,
    },
}

/// Load and re-derive the workspace lock. `Ok(None)` means no lock file
/// exists (a typed state, not an error).
///
/// The schema marker is optional: a file written before the writer emitted
/// `schemaVersion` is a version-1 lock, and a reader never rewrites the file
/// it read.
///
/// # Errors
///
/// Returns [`LockFailure`] for unreadable/oversize/non-UTF-8 files,
/// syntax errors, unknown fields, digest mismatches, and identity
/// violations.
pub fn load_workspace_lock(
    root: &Path,
) -> Result<Option<WorkspaceLock>, LockFailure> {
    let path = root.join(lock_file_name());
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(_error) => {
            return Err(failure("siralos.lock is unreadable".to_owned()));
        }
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(failure(
                    "siralos.lock must be a regular file; refusing symlink or special file"
                        .to_owned(),
                ));
            }
        }
    }
    let bytes = match read_complete_file_bounded(&path, MAX_SIRALOS_LOCK_BYTES)
    {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return Err(failure(format!(
                "siralos.lock exceeds the {MAX_SIRALOS_LOCK_BYTES}-byte bound."
            )));
        }
        BoundedFileRead::NotReadable => {
            return Err(failure(
                "siralos.lock must be a regular file; refusing symlink or special file"
                    .to_owned(),
            ));
        }
        BoundedFileRead::IoError(_error) => {
            return Err(failure("siralos.lock is unreadable".to_owned()));
        }
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| failure("siralos.lock is not valid UTF-8.".to_owned()))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|_| failure("siralos.lock syntax is invalid".to_owned()))?;
    let root_table = value
        .as_table()
        .ok_or_else(|| failure("siralos.lock must be a table."))?;
    for key in root_table.keys() {
        if key != "lockDigest"
            && key != "modules"
            && key != "profileDigest"
            && key != "schemaVersion"
            && key != "builds"
        {
            return Err(failure(
                "siralos.lock contains an unknown field".to_owned(),
            ));
        }
    }
    // An absent marker predates this writer: every lock written since the
    // marker existed carries it, so a file without one is version 1, the
    // format that predates build identities.
    let schema_version = match value.get("schemaVersion") {
        None => 1,
        Some(marker) => match marker.as_integer() {
            Some(version @ (1 | 2)) => version,
            _ => {
                return Err(failure(
                    "siralos.lock schemaVersion must be the integer 1 or 2."
                        .to_owned(),
                ));
            }
        },
    };
    let profile_digest = match value.get("profileDigest") {
        None => None,
        Some(toml::Value::String(digest)) => {
            validate_lock_profile_digest(digest)?;
            Some(digest.to_owned())
        }
        Some(_) => {
            return Err(failure(
                "The lock profileDigest must be a string.".to_owned(),
            ));
        }
    };
    let mut modules = Vec::new();
    if let Some(entries) = value.get("modules") {
        let Some(list) = entries.as_array() else {
            return Err(failure(
                "The lock modules entry must be an array.".to_owned(),
            ));
        };
        if list.len() > MAX_LOCK_MODULE_ENTRIES {
            return Err(failure(format!(
                "siralos.lock exceeds the {MAX_LOCK_MODULE_ENTRIES}-module bound."
            )));
        }
        for entry in list {
            let Some(table) = entry.as_table() else {
                return Err(failure(
                    "Each lock module entry must be a table.".to_owned(),
                ));
            };
            for key in table.keys() {
                if !matches!(key.as_str(), "id" | "path" | "digest") {
                    return Err(failure(
                        "A lock module entry contains an unknown field."
                            .to_owned(),
                    ));
                }
            }
            let id =
                table.get("id").and_then(toml::Value::as_str).ok_or_else(
                    || failure("A lock module entry requires an id."),
                )?;
            let path =
                table.get("path").and_then(toml::Value::as_str).ok_or_else(
                    || failure("A lock module entry requires a path."),
                )?;
            let digest =
                table.get("digest").and_then(toml::Value::as_str).ok_or_else(
                    || failure("A lock module entry requires a digest."),
                )?;
            validate_lock_identity_fields(id, path, digest)?;
            modules.push(LockModuleIdentity {
                id: id.to_owned(),
                path: path.to_owned(),
                digest: digest.to_owned(),
            });
        }
    }
    let builds = if schema_version == 2 {
        parse_lock_builds(&value)?
    } else {
        if value.get("builds").is_some() {
            return Err(failure(
                "siralos.lock declares builds but is not schema version 2; regenerate it"
                    .to_owned(),
            ));
        }
        Vec::new()
    };
    let recomputed = if schema_version == 2 {
        create_workspace_lock_v2(profile_digest.as_deref(), &modules, &builds)
    } else {
        create_workspace_lock(profile_digest.as_deref(), &modules)
    }
    .map_err(|_| {
        failure("siralos.lock contains invalid identity data".to_owned())
    })?;
    if let Some(stored) = value.get("lockDigest").and_then(toml::Value::as_str)
    {
        if stored != recomputed.lock_digest {
            return Err(failure(
                "The stored lockDigest does not match the recomputed identities; the lock is corrupt or hand-edited."
                    .to_owned(),
            ));
        }
    } else {
        return Err(failure(
            "The lock requires a lockDigest string.".to_owned(),
        ));
    }
    Ok(Some(recomputed))
}

/// Parse the `builds` array of a version-2 lock.
///
/// Every entry is bounded and shape-checked before its fields are cloned;
/// unknown keys are refused so a field that the lock digest does not bind
/// can never sit in the file.
fn parse_lock_builds(
    value: &toml::Value,
) -> Result<Vec<LockBuildIdentity>, LockFailure> {
    let Some(entries) = value.get("builds") else {
        return Ok(Vec::new());
    };
    let Some(list) = entries.as_array() else {
        return Err(failure("The lock builds entry must be an array."));
    };
    if list.len() > MAX_LOCK_BUILD_ENTRIES {
        return Err(failure(format!(
            "siralos.lock exceeds the {MAX_LOCK_BUILD_ENTRIES}-build bound."
        )));
    }
    let mut builds = Vec::with_capacity(list.len());
    for entry in list {
        let Some(table) = entry.as_table() else {
            return Err(failure("Each lock build entry must be a table."));
        };
        for key in table.keys() {
            if !matches!(
                key.as_str(),
                "moduleId"
                    | "recipe"
                    | "toolchain"
                    | "target"
                    | "inputs"
                    | "output"
            ) {
                return Err(failure(
                    "A lock build entry contains an unknown field.".to_owned(),
                ));
            }
        }
        let field = |key: &str| -> Result<String, LockFailure> {
            table
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    failure(format!(
                        "A lock build entry requires a string {key}."
                    ))
                })
        };
        let module_id = field("moduleId")?;
        let recipe = field("recipe")?;
        let toolchain = field("toolchain")?;
        let target = field("target")?;
        let inputs = match table.get("inputs") {
            None => Vec::new(),
            Some(entries) => {
                let Some(list) = entries.as_array() else {
                    return Err(failure(
                        "A lock build inputs entry must be an array."
                            .to_owned(),
                    ));
                };
                if list.len() > MAX_LOCK_BUILD_INPUTS {
                    return Err(failure(format!(
                        "A lock build exceeds the {MAX_LOCK_BUILD_INPUTS}-input bound."
                    )));
                }
                let mut inputs = Vec::with_capacity(list.len());
                for input in list {
                    let Some(input_table) = input.as_table() else {
                        return Err(failure(
                            "Each lock build input must be a table."
                                .to_owned(),
                        ));
                    };
                    for key in input_table.keys() {
                        if !matches!(key.as_str(), "path" | "digest") {
                            return Err(failure(
                                "A lock build input contains an unknown field."
                                    .to_owned(),
                            ));
                        }
                    }
                    let path = input_table
                        .get("path")
                        .and_then(toml::Value::as_str)
                        .ok_or_else(|| {
                            failure(
                                "A lock build input requires a path."
                                    .to_owned(),
                            )
                        })?;
                    let digest = input_table
                        .get("digest")
                        .and_then(toml::Value::as_str)
                        .ok_or_else(|| {
                            failure(
                                "A lock build input requires a digest."
                                    .to_owned(),
                            )
                        })?;
                    inputs.push(LockBuildInput {
                        path: path.to_owned(),
                        digest: digest.to_owned(),
                    });
                }
                inputs
            }
        };
        let Some(output) = table.get("output").and_then(toml::Value::as_table)
        else {
            return Err(failure(
                "A lock build entry requires an output table.".to_owned(),
            ));
        };
        for key in output.keys() {
            if !matches!(key.as_str(), "path" | "digest") {
                return Err(failure(
                    "A lock build output contains an unknown field."
                        .to_owned(),
                ));
            }
        }
        let output_path =
            output.get("path").and_then(toml::Value::as_str).ok_or_else(
                || failure("A lock build output requires a path.".to_owned()),
            )?;
        let output_digest = output
            .get("digest")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| {
                failure("A lock build output requires a digest.".to_owned())
            })?;
        builds.push(LockBuildIdentity {
            module_id,
            recipe,
            toolchain,
            target,
            inputs,
            output_path: output_path.to_owned(),
            output_digest: output_digest.to_owned(),
        });
    }
    Ok(builds)
}

/// Write the lock atomically: a unique temporary file in the lock's
/// directory, then a rename over the target. The target must be absent, or
/// a regular file that is not a symlink; a symlink or special target is
/// refused and the staged file is removed. The temporary file is cleaned up
/// on any failure.
///
/// # Errors
///
/// Returns [`LockFailure`] when serialization or any filesystem step
/// fails.
pub fn write_workspace_lock(
    root: &Path,
    lock: &WorkspaceLock,
) -> Result<(), LockFailure> {
    if lock.modules.len() > MAX_LOCK_MODULE_ENTRIES {
        return Err(failure(format!(
            "siralos.lock exceeds the {MAX_LOCK_MODULE_ENTRIES}-module bound."
        )));
    }
    if let Some(profile_digest) = lock.profile_digest.as_deref() {
        validate_lock_profile_digest(profile_digest)?;
    }
    for identity in &lock.modules {
        validate_lock_identity_fields(
            &identity.id,
            &identity.path,
            &identity.digest,
        )?;
    }
    if lock.schema_version < 2 && !lock.builds.is_empty() {
        return Err(failure(
            "siralos.lock declares builds but is not schema version 2; refusing to drop them"
                .to_owned(),
        ));
    }
    if lock.builds.len() > MAX_LOCK_BUILD_ENTRIES {
        return Err(failure(format!(
            "siralos.lock exceeds the {MAX_LOCK_BUILD_ENTRIES}-build bound."
        )));
    }
    let recomputed = if lock.schema_version >= 2 {
        create_workspace_lock_v2(
            lock.profile_digest.as_deref(),
            &lock.modules,
            &lock.builds,
        )
    } else {
        create_workspace_lock(lock.profile_digest.as_deref(), &lock.modules)
    }
    .map_err(|_| {
        failure("siralos.lock contains invalid identity data".to_owned())
    })?;
    if lock.lock_digest != recomputed.lock_digest
        || lock.profile_digest != recomputed.profile_digest
        || lock.schema_version != recomputed.schema_version
    {
        return Err(failure(
            "siralos.lock identity data does not match its digest".to_owned(),
        ));
    }
    let lock = &recomputed;
    // The declared build is verified against the bytes in the workspace
    // before anything is staged. This lives in the writer, not in one caller,
    // so the invariant holds wherever the lock is written and on every
    // platform that compiles it: a drifted input or output is refused with its
    // typed code and path, and no file is created or replaced.
    for identity in &lock.builds {
        if let Err(drift) = verify_build_identity(root, identity) {
            return Err(failure(format!(
                "build drift: {} {}",
                drift.code, drift.path
            )));
        }
    }
    let mut document = toml::map::Map::new();
    document.insert(
        "lockDigest".to_owned(),
        toml::Value::String(lock.lock_digest.clone()),
    );
    document.insert(
        "schemaVersion".to_owned(),
        toml::Value::Integer(lock.schema_version as i64),
    );
    if let Some(profile_digest) = &lock.profile_digest {
        document.insert(
            "profileDigest".to_owned(),
            toml::Value::String(profile_digest.clone()),
        );
    }
    if !lock.modules.is_empty() {
        let entries = lock
            .modules
            .iter()
            .map(|identity| {
                let mut table = toml::map::Map::new();
                table.insert(
                    "digest".to_owned(),
                    toml::Value::String(identity.digest.clone()),
                );
                table.insert(
                    "id".to_owned(),
                    toml::Value::String(identity.id.clone()),
                );
                table.insert(
                    "path".to_owned(),
                    toml::Value::String(identity.path.clone()),
                );
                toml::Value::Table(table)
            })
            .collect();
        document.insert("modules".to_owned(), toml::Value::Array(entries));
    }
    if !lock.builds.is_empty() {
        let entries = lock
            .builds
            .iter()
            .map(|build| {
                let inputs = build
                    .inputs
                    .iter()
                    .map(|input| {
                        let mut table = toml::map::Map::new();
                        table.insert(
                            "digest".to_owned(),
                            toml::Value::String(input.digest.clone()),
                        );
                        table.insert(
                            "path".to_owned(),
                            toml::Value::String(input.path.clone()),
                        );
                        toml::Value::Table(table)
                    })
                    .collect();
                let mut output = toml::map::Map::new();
                output.insert(
                    "digest".to_owned(),
                    toml::Value::String(build.output_digest.clone()),
                );
                output.insert(
                    "path".to_owned(),
                    toml::Value::String(build.output_path.clone()),
                );
                let mut table = toml::map::Map::new();
                table.insert(
                    "moduleId".to_owned(),
                    toml::Value::String(build.module_id.clone()),
                );
                table.insert(
                    "recipe".to_owned(),
                    toml::Value::String(build.recipe.clone()),
                );
                table.insert(
                    "toolchain".to_owned(),
                    toml::Value::String(build.toolchain.clone()),
                );
                table.insert(
                    "target".to_owned(),
                    toml::Value::String(build.target.clone()),
                );
                table.insert("inputs".to_owned(), toml::Value::Array(inputs));
                table.insert("output".to_owned(), toml::Value::Table(output));
                toml::Value::Table(table)
            })
            .collect();
        document.insert("builds".to_owned(), toml::Value::Array(entries));
    }
    let serialized =
        toml::to_string(&toml::Value::Table(document)).map_err(|_| {
            failure("siralos.lock could not be serialized".to_owned())
        })?;
    let staged = crate::atomic::stage_atomic(
        root,
        lock_file_name(),
        &format!("{MUTATION_TEMP_PREFIX}siralos-lock"),
        serialized.as_bytes(),
        None,
    )
    .map_err(|error| match error {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile { .. } => {
            failure(
                "siralos.lock must be a regular file; refusing symlink or special file"
                    .to_owned(),
            )
        }
        _ => failure("siralos.lock could not be staged".to_owned()),
    })?;
    staged.commit().map_err(|error| match error {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile { .. } => failure(
            "siralos.lock must be a regular file; refusing symlink or special file"
                .to_owned(),
        ),
        _ => failure("siralos.lock could not be replaced".to_owned()),
    })?;
    Ok(())
}

/// Verify the on-disk lock against a recomputed one.
///
/// # Errors
///
/// Returns [`LockFailure`] when the stored lock is unreadable, corrupt,
/// or violates identity bounds.
pub fn verify_workspace_lock(
    root: &Path,
    current: &WorkspaceLock,
) -> Result<LockVerification, LockFailure> {
    match load_workspace_lock(root)? {
        None => Ok(LockVerification::Missing),
        Some(stored) => {
            if stored.lock_digest == current.lock_digest {
                Ok(LockVerification::Current)
            } else {
                Ok(LockVerification::Stale {
                    expected: current.lock_digest.clone(),
                    actual: stored.lock_digest.clone(),
                })
            }
        }
    }
}

#[cfg(test)]
mod lockfile_tests {
    use super::load_workspace_lock;
    use super::{
        LockVerification, MAX_LOCK_MODULE_ENTRIES, verify_workspace_lock,
        write_workspace_lock,
    };
    use siralos_core::composition::lock::{
        LockModuleIdentity, WorkspaceLock, create_workspace_lock,
    };

    fn workspace() -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("siralos-lock-tests-{nonce}"));
        std::fs::create_dir_all(&path).expect("temp root");
        path
    }

    fn sample_lock() -> WorkspaceLock {
        create_workspace_lock(
            Some(&"a".repeat(64)),
            &[LockModuleIdentity {
                id: "guest".to_owned(),
                path: "guest.wasm".to_owned(),
                digest: "b".repeat(64),
            }],
        )
        .expect("lock")
    }

    #[test]
    fn missing_then_roundtrip_then_current() {
        let root = workspace();
        let lock = sample_lock();
        assert_eq!(load_workspace_lock(&root).expect("load"), None);
        assert_eq!(
            verify_workspace_lock(&root, &lock).expect("verify"),
            LockVerification::Missing,
        );
        write_workspace_lock(&root, &lock).expect("write");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("a lock");
        assert_eq!(loaded, lock);
        assert_eq!(
            verify_workspace_lock(&root, &lock).expect("verify"),
            LockVerification::Current,
        );
    }

    #[test]
    fn regenerated_declarations_verify_stale() {
        let root = workspace();
        write_workspace_lock(&root, &sample_lock()).expect("write");
        let mutated =
            create_workspace_lock(Some(&"c".repeat(64)), &[]).expect("lock");
        let verification =
            verify_workspace_lock(&root, &mutated).expect("verify");
        match &verification {
            LockVerification::Stale { expected, actual } => {
                assert_eq!(expected, &mutated.lock_digest);
                assert_eq!(actual, &sample_lock().lock_digest);
            }
            other => panic!("unexpected verification: {other:?}"),
        }
    }

    #[test]
    fn lock_at_module_count_bound_roundtrips() {
        let root = workspace();
        let identities = (0..MAX_LOCK_MODULE_ENTRIES)
            .map(|index| LockModuleIdentity {
                id: format!("module{index}"),
                path: format!("plugins/plugin{index}.wasm"),
                digest: "a".repeat(64),
            })
            .collect::<Vec<_>>();
        let lock = create_workspace_lock(Some(&"b".repeat(64)), &identities)
            .expect("lock");

        write_workspace_lock(&root, &lock).expect("write");
        let loaded = load_workspace_lock(&root).expect("load").expect("lock");

        assert_eq!(loaded, lock);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn load_rejects_module_count_over_limit_before_iterating_entries() {
        let root = workspace();
        let mut entries = vec!["false".to_owned()];
        entries.extend((0..MAX_LOCK_MODULE_ENTRIES).map(|index| {
            format!(
                "{{ id = \"module{index}\", path = \"plugins/plugin{index}.wasm\", digest = \"{}\" }}",
                "a".repeat(64),
            )
        }));
        let text = format!(
            "lockDigest = \"{}\"\nmodules = [{}]\n",
            "0".repeat(64),
            entries.join(","),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");

        let error = load_workspace_lock(&root).expect_err("refused");

        assert_eq!(error.message, "siralos.lock exceeds the 16-module bound.",);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_rejects_module_count_over_limit_before_iterating_entries() {
        let root = workspace();
        let lock = WorkspaceLock {
            profile_digest: None,
            modules: (0..=MAX_LOCK_MODULE_ENTRIES)
                .map(|index| LockModuleIdentity {
                    id: format!("module{index}"),
                    path: format!("plugins/plugin{index}.wasm"),
                    digest: "a".repeat(64),
                })
                .collect(),
            schema_version: 1,
            builds: Vec::new(),
            lock_digest: "0".repeat(64),
        };

        let error = write_workspace_lock(&root, &lock).expect_err("refused");

        assert_eq!(error.message, "siralos.lock exceeds the 16-module bound.",);
        assert!(!root.join("siralos.lock").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn load_rejects_identity_fields_outside_bounds() {
        let root = workspace();
        let good_digest = "a".repeat(64);
        let cases = [
            format!(
                "lockDigest = \"{}\"\nprofileDigest = \"nothex\"\nmodules = []\n",
                "0".repeat(64),
            ),
            format!(
                "lockDigest = \"{}\"\nmodules = [{{ id = \"{}\", path = \"module.wasm\", digest = \"{good_digest}\" }}]\n",
                "0".repeat(64),
                "i".repeat(65),
            ),
            format!(
                "lockDigest = \"{}\"\nmodules = [{{ id = \"\\u0007\", path = \"module.wasm\", digest = \"{good_digest}\" }}]\n",
                "0".repeat(64),
            ),
            format!(
                "lockDigest = \"{}\"\nmodules = [{{ id = \"guest\", path = \"{}\", digest = \"{good_digest}\" }}]\n",
                "0".repeat(64),
                "p".repeat(257),
            ),
            format!(
                "lockDigest = \"{}\"\nmodules = [{{ id = \"guest\", path = \"../outside.wasm\", digest = \"{good_digest}\" }}]\n",
                "0".repeat(64),
            ),
            format!(
                "lockDigest = \"{}\"\nmodules = [{{ id = \"guest\", path = \"module.wasm\", digest = \"{}\" }}]\n",
                "0".repeat(64),
                "d".repeat(65),
            ),
        ];

        for text in cases {
            std::fs::write(root.join("siralos.lock"), text).expect("write");
            let error = load_workspace_lock(&root).expect_err("refused");
            assert_eq!(
                error.message,
                "siralos.lock contains invalid identity data",
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_rejects_identity_fields_outside_bounds() {
        let root = workspace();
        let good_digest = "a".repeat(64);
        let locks = [
            WorkspaceLock {
                profile_digest: Some("nothex".to_owned()),
                modules: Vec::new(),
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
            WorkspaceLock {
                profile_digest: None,
                modules: vec![LockModuleIdentity {
                    id: "i".repeat(65),
                    path: "module.wasm".to_owned(),
                    digest: good_digest.clone(),
                }],
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
            WorkspaceLock {
                profile_digest: None,
                modules: vec![LockModuleIdentity {
                    id: "guest\u{0007}".to_owned(),
                    path: "module.wasm".to_owned(),
                    digest: good_digest.clone(),
                }],
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
            WorkspaceLock {
                profile_digest: None,
                modules: vec![LockModuleIdentity {
                    id: "guest".to_owned(),
                    path: "p".repeat(257),
                    digest: good_digest.clone(),
                }],
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
            WorkspaceLock {
                profile_digest: None,
                modules: vec![LockModuleIdentity {
                    id: "guest".to_owned(),
                    path: "../outside.wasm".to_owned(),
                    digest: good_digest.clone(),
                }],
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
            WorkspaceLock {
                profile_digest: None,
                modules: vec![LockModuleIdentity {
                    id: "guest".to_owned(),
                    path: "module.wasm".to_owned(),
                    digest: "d".repeat(65),
                }],
                schema_version: 1,
                builds: Vec::new(),
                lock_digest: "0".repeat(64),
            },
        ];

        for lock in locks {
            let error =
                write_workspace_lock(&root, &lock).expect_err("refused");
            assert_eq!(
                error.message,
                "siralos.lock contains invalid identity data",
            );
            assert!(!root.join("siralos.lock").exists());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lock_diagnostics_do_not_echo_toml_id_or_path() {
        let root = workspace();
        let entry = |path: &str| {
            format!(
                "{{ id = \"privateplugin\", path = \"{path}\", digest = \"{}\" }}",
                "a".repeat(64),
            )
        };
        let text = format!(
            "lockDigest = \"{}\"\nmodules = [{},{}]\n",
            "0".repeat(64),
            entry("plugins/first.wasm"),
            entry("plugins/private/second.wasm"),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");

        let diagnostic =
            load_workspace_lock(&root).expect_err("refused").message;

        assert!(!diagnostic.contains("privateplugin"));
        assert!(!diagnostic.contains("plugins/private/second.wasm"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lock_parse_diagnostic_does_not_echo_toml_line() {
        let root = workspace();
        std::fs::write(root.join("siralos.lock"), "private_marker = ???\n")
            .expect("write");

        let diagnostic =
            load_workspace_lock(&root).expect_err("refused").message;

        assert!(!diagnostic.contains("private_marker"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_io_diagnostic_does_not_echo_workspace_path() {
        let root = workspace();
        let missing_root = root.join("private-workspace");

        let error = write_workspace_lock(&missing_root, &sample_lock())
            .expect_err("refused");

        assert!(!error.message.contains("private-workspace"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hand_edited_lock_is_typed_invalid() {
        let root = workspace();
        write_workspace_lock(&root, &sample_lock()).expect("write");
        let path = root.join("siralos.lock");
        let text = std::fs::read_to_string(&path).expect("read");
        let tampered = text.replace(&"a".repeat(8), &"f".repeat(8));
        std::fs::write(&path, tampered).expect("rewrite");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(error.message.contains("corrupt or hand-edited"));
    }
}

#[cfg(test)]
mod build_lock_tests {
    use super::{
        load_workspace_lock, verify_workspace_lock, write_workspace_lock,
    };
    use siralos_core::composition::lock::{
        LockBuildIdentity, LockBuildInput, LockModuleIdentity, WorkspaceLock,
        create_workspace_lock, create_workspace_lock_v2,
    };
    use siralos_core::identity::sha256_hex;

    /// A fresh scratch directory. The sequence keeps two tests that start in
    /// the same clock tick from sharing one directory.
    fn workspace() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("siralos-build-lock-{nonce}-{sequence}"));
        std::fs::create_dir_all(&path).expect("temp root");
        path
    }

    fn hex(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn modules() -> Vec<LockModuleIdentity> {
        vec![LockModuleIdentity {
            id: "rust-outline".to_owned(),
            path: "plugins/rust-outline".to_owned(),
            digest: hex(0x33),
        }]
    }

    /// Seed the declared inputs and output with real bytes, then return the
    /// identity that pins them.
    ///
    /// The writer verifies declared bytes before it writes anything, so a
    /// fixture with synthetic digests can only ever test the refusal path.
    fn build(root: &std::path::Path) -> LockBuildIdentity {
        for (path, bytes) in [
            ("Cargo.toml", b"manifest-bytes".as_slice()),
            ("Cargo.lock", b"lock-bytes".as_slice()),
            (
                "plugins/rust-outline/outline.wasm",
                b"artifact-bytes".as_slice(),
            ),
        ] {
            let full = root.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("input dir");
            }
            std::fs::write(&full, bytes).expect("input bytes");
        }
        LockBuildIdentity {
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
            output_path: "plugins/rust-outline/outline.wasm".to_owned(),
            output_digest: sha256_hex(b"artifact-bytes"),
        }
    }

    fn version_two(build: &LockBuildIdentity) -> WorkspaceLock {
        create_workspace_lock_v2(
            Some(&hex(0xaa)),
            &modules(),
            std::slice::from_ref(build),
        )
        .expect("v2 lock")
    }

    #[test]
    fn version_two_roundtrips_with_its_build_identity() {
        let root = workspace();
        let lock = version_two(&build(&root));
        write_workspace_lock(&root, &lock).expect("write");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded, lock);
        assert_eq!(
            verify_workspace_lock(&root, &lock).expect("verify"),
            super::LockVerification::Current,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_writer_always_emits_a_schema_version() {
        let root = workspace();
        write_workspace_lock(&root, &version_two(&build(&root)))
            .expect("write");
        let text =
            std::fs::read_to_string(root.join("siralos.lock")).expect("read");
        assert!(
            text.contains("schemaVersion = 2"),
            "v2 lock must name its format: {text}",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_lock_without_a_schema_marker_is_version_one_and_current() {
        let root = workspace();
        let version_one = create_workspace_lock(Some(&hex(0xaa)), &modules())
            .expect("v1 lock");
        write_workspace_lock(&root, &version_one).expect("write");
        // Strip the marker the writer emits: an older or hand-written file
        // carries no `schemaVersion`, and must still load as version 1.
        let path = root.join("siralos.lock");
        let text = std::fs::read_to_string(&path).expect("read");
        let without_marker = text
            .lines()
            .filter(|line| !line.starts_with("schemaVersion"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_ne!(text, without_marker, "the fixture must drop the marker");
        std::fs::write(&path, without_marker).expect("rewrite");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded.schema_version, 1);
        assert_eq!(loaded, version_one);
        assert_eq!(
            verify_workspace_lock(&root, &version_one).expect("verify"),
            super::LockVerification::Current,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_drifted_input_refuses_the_write_at_the_adapter() {
        let root = workspace();
        let lock = version_two(&build(&root));
        std::fs::write(root.join("Cargo.toml"), b"changed-bytes")
            .expect("drift");
        let error = write_workspace_lock(&root, &lock)
            .expect_err("a drifted input must refuse the write");
        assert_eq!(error.message, "build drift: BUILD_INPUT_DRIFT Cargo.toml");
        assert!(
            !root.join("siralos.lock").exists(),
            "a refused write creates no lock",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_drifted_output_refuses_the_write_and_keeps_the_existing_lock() {
        let root = workspace();
        let lock = version_two(&build(&root));
        write_workspace_lock(&root, &lock).expect("verified write");
        let before = std::fs::read(root.join("siralos.lock")).expect("lock");
        std::fs::write(
            root.join("plugins/rust-outline/outline.wasm"),
            b"rebuilt-differently",
        )
        .expect("drift");
        let error = write_workspace_lock(&root, &lock)
            .expect_err("a drifted output must refuse the write");
        assert_eq!(
            error.message,
            "build drift: BUILD_OUTPUT_DRIFT plugins/rust-outline/outline.wasm",
        );
        assert_eq!(
            std::fs::read(root.join("siralos.lock")).expect("lock"),
            before,
            "a refused write leaves the existing lock byte-identical",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn builds_without_a_version_two_marker_are_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 1\nbuilds = []\n",
            hex(0x00),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("not schema version 2"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unknown_build_field_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 2\nbuilds = [{{ moduleId = \"rust-outline\", recipe = \"r\", toolchain = \"t\", target = \"y\", inputs = [], output = {{ path = \"o.wasm\", digest = \"{}\" }}, surprise = \"no\" }}]\n",
            hex(0x00),
            hex(0x11),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("unknown field"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_changed_input_digest_makes_the_stored_lock_stale() {
        let root = workspace();
        let pinned = build(&root);
        write_workspace_lock(&root, &version_two(&pinned)).expect("write");
        let mut drifted = pinned.clone();
        drifted.inputs[0].digest = hex(0x44);
        let current = version_two(&drifted);
        match verify_workspace_lock(&root, &current).expect("verify") {
            super::LockVerification::Stale { expected, actual } => {
                assert_eq!(expected, current.lock_digest);
                assert_ne!(actual, expected);
            }
            other => panic!("expected a stale lock, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_changed_output_digest_makes_the_stored_lock_stale() {
        let root = workspace();
        let pinned = build(&root);
        write_workspace_lock(&root, &version_two(&pinned)).expect("write");
        let mut drifted = pinned.clone();
        drifted.output_digest = hex(0x55);
        let current = version_two(&drifted);
        assert!(matches!(
            verify_workspace_lock(&root, &current).expect("verify"),
            super::LockVerification::Stale { .. },
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_hand_edited_build_digest_is_typed_invalid() {
        let root = workspace();
        let pinned = build(&root);
        write_workspace_lock(&root, &version_two(&pinned)).expect("write");
        let path = root.join("siralos.lock");
        let text = std::fs::read_to_string(&path).expect("read");
        let tampered = text.replace(&pinned.inputs[0].digest, &hex(0x44));
        assert_ne!(
            text, tampered,
            "the fixture must actually change a digest"
        );
        std::fs::write(&path, tampered).expect("rewrite");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("corrupt or hand-edited"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
