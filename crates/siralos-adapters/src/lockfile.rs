//! The workspace `siralos.lock` adapter (Stage 5.4, decision 50).
//!
//! Siralos verifies `siralos.lock` on the composition path and never writes
//! one there; normal execution must not silently modify the lock (ADR 0036
//! §12). The explicit Windows `siralos lock` command is the ordinary writer:
//! it recomputes the current version-4 lock from the scoped composition and the
//! approved prebuilt outline record, then stages its bytes with
//! [`crate::atomic::stage_atomic`] and swaps them with
//! [`crate::atomic::StagedWrite::commit`], which owns the exclusive temporary
//! file, the regular-file check on the target, the symlink and special-target
//! refusals, and the cleanup on any failure. The recovery keep install has the
//! narrow second writer, [`rewrite_workspace_lock`], which preserves the Host
//! block and commits only against the exact observed lock bytes. Loading
//! re-derives the lock digest from the parsed identities, so a hand-edited or
//! corrupt lock is typed invalid rather than trusted.

use std::path::Path;

use crate::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, read_complete_file_bounded,
};
use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, MAX_LOCK_BUILD_INPUTS, MAX_LOCK_PATH_BYTES, WorkspaceLock,
    create_workspace_lock, create_workspace_lock_v2, create_workspace_lock_v3,
    create_workspace_lock_v4,
};

use crate::build_identity::verify_build_identity;

/// Maximum `siralos.lock` size in bytes.
pub const MAX_SIRALOS_LOCK_BYTES: usize = 64 * 1024;

/// Bound on the declared desktop layout file the writer re-reads.
///
/// The desktop stores one bounded width token for the host layout, so this
/// is the same small bound with room to spare; a larger file is not a layout
/// this build declared and its bytes are never hashed.
const MAX_DECLARED_LAYOUT_BYTES: usize = 64;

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

/// One declared desktop layout the writer must verify before it stages a
/// lock that binds it.
///
/// The layout lives beside the trusted user configuration, not inside the
/// workspace, so the writer cannot derive it from the lock's root: the
/// composing frontend supplies the exact file and its digest, and the
/// writer re-reads those bytes immediately before staging. The host path is
/// never serialized into the lock and never appears in a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredLayout {
    /// Host path of the declared layout token.
    pub path: std::path::PathBuf,
    /// SHA-256 of the exact bytes the lock binds.
    pub digest: String,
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
    // An absent marker predates this writer: every lock written since the
    // marker existed carries it, so a file without one is version 1, the
    // format that predates build identities.
    let schema_version: u64 = match value.get("schemaVersion") {
        None => 1,
        Some(marker) => match marker.as_integer() {
            // The accepted range is 1..=4, so the conversion is total.
            Some(version @ 1..=4) => version as u64,
            _ => {
                return Err(failure(
                    "siralos.lock schemaVersion must be the integer 1, 2, 3 or 4."
                        .to_owned(),
                ));
            }
        },
    };
    for key in root_table.keys() {
        // version 4 dropped the profile dimension, so the key leaves the
        // allowlist with the schema. It is named explicitly rather than
        // reported as a generic unknown field: a stale v3 file relabelled v4
        // is a migration mistake the owner can act on.
        if key == "profileDigest" && schema_version >= LOCK_SCHEMA_VERSION_V4 {
            return Err(failure(format!(
                "siralos.lock schema version {schema_version} does not bind profileDigest; regenerate it"
            )));
        }
        if !ROOT_KEYS.contains(&key.as_str()) {
            return Err(failure(
                "siralos.lock contains an unknown field".to_owned(),
            ));
        }
    }
    // Below version 4 the field is bound; above it the key is refused above.
    let profile_digest = if schema_version >= LOCK_SCHEMA_VERSION_V4 {
        None
    } else {
        match value.get("profileDigest") {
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
    let builds = if schema_version >= 2 {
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
    let recomputed = match schema_version {
        4 => create_workspace_lock_v4(
            &modules,
            &builds,
            &parse_lock_host(&value, LOCK_SCHEMA_VERSION_V4)?,
        ),
        3 => create_workspace_lock_v3(
            profile_digest.as_deref(),
            &modules,
            &builds,
            &parse_lock_host(&value, LOCK_SCHEMA_VERSION_V3)?,
        ),
        2 => {
            refuse_host_fields(&value)?;
            create_workspace_lock_v2(
                profile_digest.as_deref(),
                &modules,
                &builds,
            )
        }
        _ => {
            refuse_host_fields(&value)?;
            create_workspace_lock(profile_digest.as_deref(), &modules)
        }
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

/// The lock schema versions this build reads and writes.
///
/// Mirrored from `siralos_core::composition::lock`, whose constructors own
/// the payload of each version; these constants exist so a schema-version
/// branch in the adapter never carries a bare literal that can drift from
/// the one the core binds.
const LOCK_SCHEMA_VERSION_V3: u64 = 3;
const LOCK_SCHEMA_VERSION_V4: u64 = 4;

/// The typed refusal for a version-3 or version-4 lock that names no binary
/// version.
fn host_version_required(version: u64) -> LockFailure {
    failure(format!(
        "A schema version {version} siralos.lock requires hostVersion."
    ))
}

/// The four fields version 3 added to the root table (version 4 keeps them).
const HOST_FIELDS: [&str; 4] =
    ["hostVersion", "renderer", "layoutDigest", "guidanceDigest"];

/// Every root key this reader knows. `profileDigest` stays in the known set
/// because v1-v3 files still bind it; version 4 refuses it by name before
/// this list is consulted.
const ROOT_KEYS: [&str; 9] = [
    "lockDigest",
    "modules",
    "profileDigest",
    "schemaVersion",
    "builds",
    "hostVersion",
    "renderer",
    "layoutDigest",
    "guidanceDigest",
];

/// Refuse any version-3 field on an older schema.
///
/// A file can never carry a declaration its own format does not bind, exactly
/// as `builds` is refused below version 2.
fn refuse_host_fields(value: &toml::Value) -> Result<(), LockFailure> {
    for field in HOST_FIELDS {
        if value.get(field).is_some() {
            return Err(failure(format!(
                "siralos.lock declares {field} but is not schema version 3 or 4; regenerate it"
            )));
        }
    }
    Ok(())
}

/// Parse the declared Host composition of a version-3 or version-4 lock.
///
/// `hostVersion` is required: a lock at either version states the binary
/// version it was written by. The renderer and the two digests are optional
/// declarations, and an absent one stays absent — the canonical payload
/// binds an explicit null, so adding the key by hand changes the digest and
/// is refused.
fn parse_lock_host(
    value: &toml::Value,
    schema_version: u64,
) -> Result<LockHostIdentity, LockFailure> {
    let host_version = match value.get("hostVersion") {
        None => return Err(host_version_required(schema_version)),
        Some(toml::Value::String(version)) => version.clone(),
        Some(_) => {
            return Err(failure(
                "The lock hostVersion must be a string.".to_owned(),
            ));
        }
    };
    let renderer = match value.get("renderer") {
        None => None,
        Some(toml::Value::String(token)) => {
            let renderer = LockRenderer::parse(token).ok_or_else(|| {
                failure(
                    "The lock renderer must be \"tui\" or \"desktop\"."
                        .to_owned(),
                )
            })?;
            Some(renderer)
        }
        Some(_) => {
            return Err(failure(
                "The lock renderer must be a string.".to_owned(),
            ));
        }
    };
    let digest = |name: &str| -> Result<Option<String>, LockFailure> {
        match value.get(name) {
            None => Ok(None),
            Some(toml::Value::String(digest)) => {
                validate_lock_profile_digest(digest)?;
                Ok(Some(digest.clone()))
            }
            Some(_) => {
                Err(failure(format!("The lock {name} must be a string.")))
            }
        }
    };
    let layout_digest = digest("layoutDigest")?;
    let guidance_digest = digest("guidanceDigest")?;
    Ok(LockHostIdentity {
        host_version,
        renderer,
        layout_digest,
        guidance_digest,
    })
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

/// Verify the declared desktop layout this lock binds, immediately before
/// anything is staged.
///
/// The declaration and the lock must agree in both directions: a lock that
/// binds a `layoutDigest` must be handed the file it describes, and a lock
/// that binds none may not silently drop one the composition found. The
/// bytes are then re-read through the bounded complete-read primitive and
/// hashed, exactly like a declared build input, so a layout that changed
/// after composition refuses the write with a typed code. The layout lives
/// outside the workspace, so no host path reaches the diagnostic.
fn verify_declared_layout(
    lock: &WorkspaceLock,
    layout: Option<&DeclaredLayout>,
) -> Result<(), LockFailure> {
    let bound =
        lock.host.as_ref().and_then(|host| host.layout_digest.as_deref());
    match (bound, layout) {
        (Some(digest), Some(declared)) => {
            if declared.digest != digest {
                return Err(failure(
                    "The declared desktop layout does not match the layoutDigest this lock binds."
                        .to_owned(),
                ));
            }
            match read_complete_file_bounded(
                &declared.path,
                MAX_DECLARED_LAYOUT_BYTES,
            ) {
                BoundedFileRead::Complete(bytes)
                    if siralos_core::identity::sha256_hex(&bytes) == digest =>
                {
                    Ok(())
                }
                BoundedFileRead::Complete(_) => {
                    Err(failure("layout drift: LAYOUT_DRIFT".to_owned()))
                }
                BoundedFileRead::TooLarge => {
                    Err(failure("layout drift: LAYOUT_TOO_LARGE".to_owned()))
                }
                BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                    Err(failure("layout drift: LAYOUT_UNREADABLE".to_owned()))
                }
            }
        }
        (Some(_), None) => Err(failure(
            "siralos.lock binds the declared desktop layout but none was supplied; refusing to skip its byte check"
                .to_owned(),
        )),
        (None, Some(_)) => Err(failure(
            "siralos.lock does not bind the declared desktop layout; regenerate it"
                .to_owned(),
        )),
        (None, None) => Ok(()),
    }
}

/// Serialize one lock without writing anything.
///
/// The identities are re-derived first, so the returned bytes always carry
/// the `lockDigest` their payload produces. A caller that needs the exact
/// bytes of a lock it is not allowed to write (the recovery stage) uses this
/// renderer instead of a second, drifting serializer.
///
/// # Errors
///
/// Returns [`LockFailure`] when an identity is out of bounds, the schema
/// version is unsupported, or the stored digest does not match the
/// recomputed one.
pub fn render_workspace_lock(
    lock: &WorkspaceLock,
) -> Result<String, LockFailure> {
    serialize_workspace_lock(&validated_workspace_lock(lock)?)
}

/// Validate one lock's identities and reproduce its lock digest.
fn validated_workspace_lock(
    lock: &WorkspaceLock,
) -> Result<WorkspaceLock, LockFailure> {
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
    if lock.schema_version < LOCK_SCHEMA_VERSION_V3 && lock.host.is_some() {
        return Err(failure(
            "siralos.lock declares a Host composition but is not schema version 3 or 4; refusing to drop it"
                .to_owned(),
        ));
    }
    let recomputed = match lock.schema_version {
        4 => {
            // A v4 lock has no profile dimension, so a caller that hands the
            // writer one is refused instead of having the value silently
            // dropped from the file it asked for.
            if lock.profile_digest.is_some() {
                return Err(failure(
                    "siralos.lock schema version 4 does not bind a profile digest; refusing to write one"
                        .to_owned(),
                ));
            }
            let Some(host) = lock.host.as_ref() else {
                return Err(host_version_required(LOCK_SCHEMA_VERSION_V4));
            };
            create_workspace_lock_v4(&lock.modules, &lock.builds, host)
        }
        3 => {
            let Some(host) = lock.host.as_ref() else {
                return Err(host_version_required(LOCK_SCHEMA_VERSION_V3));
            };
            create_workspace_lock_v3(
                lock.profile_digest.as_deref(),
                &lock.modules,
                &lock.builds,
                host,
            )
        }
        2 => create_workspace_lock_v2(
            lock.profile_digest.as_deref(),
            &lock.modules,
            &lock.builds,
        ),
        1 => {
            create_workspace_lock(lock.profile_digest.as_deref(), &lock.modules)
        }
        _ => {
            return Err(failure(format!(
                "siralos.lock schema version {} is not supported by this build.",
                lock.schema_version
            )));
        }
    }
    .map_err(|_| {
        failure("siralos.lock contains invalid identity data".to_owned())
    })?;
    if lock.lock_digest != recomputed.lock_digest
        || lock.profile_digest != recomputed.profile_digest
        || lock.schema_version != recomputed.schema_version
        || lock.host != recomputed.host
    {
        return Err(failure(
            "siralos.lock identity data does not match its digest".to_owned(),
        ));
    }
    Ok(recomputed)
}

/// Build the canonical TOML document for one validated lock.
fn serialize_workspace_lock(
    lock: &WorkspaceLock,
) -> Result<String, LockFailure> {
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
    if let Some(host) = &lock.host {
        document.insert(
            "hostVersion".to_owned(),
            toml::Value::String(host.host_version.clone()),
        );
        if let Some(renderer) = host.renderer {
            document.insert(
                "renderer".to_owned(),
                toml::Value::String(renderer.as_str().to_owned()),
            );
        }
        if let Some(layout_digest) = &host.layout_digest {
            document.insert(
                "layoutDigest".to_owned(),
                toml::Value::String(layout_digest.clone()),
            );
        }
        if let Some(guidance_digest) = &host.guidance_digest {
            document.insert(
                "guidanceDigest".to_owned(),
                toml::Value::String(guidance_digest.clone()),
            );
        }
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
    toml::to_string(&toml::Value::Table(document)).map_err(|_| {
        failure("siralos.lock could not be serialized".to_owned())
    })
}

/// Verify every declared build identity against the workspace bytes.
///
/// This lives in the writers, not in one caller, so the invariant holds
/// wherever the lock is written and on every platform that compiles it: a
/// drifted input or output is refused with its typed code and path, and no
/// file is created or replaced.
fn verify_declared_builds(
    root: &Path,
    builds: &[LockBuildIdentity],
) -> Result<(), LockFailure> {
    for identity in builds {
        if let Err(drift) = verify_build_identity(root, identity) {
            return Err(failure(format!(
                "build drift: {} {}",
                drift.code, drift.path
            )));
        }
    }
    Ok(())
}

/// Serialize `lock` and stage its bytes beside the lock through the shared
/// atomic writer.
///
/// The callers keep their own validation order before this point and their
/// own commit path and mapping after it; only the staging call and its
/// failure mapping are shared.
fn stage_workspace_lock(
    root: &Path,
    lock: &WorkspaceLock,
) -> Result<crate::atomic::StagedWrite, LockFailure> {
    let serialized = serialize_workspace_lock(lock)?;
    crate::atomic::stage_atomic(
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
    })
}

/// Write the lock atomically: a unique temporary file in the lock's
/// directory, then a rename over the target. The target must be absent, or
/// a regular file that is not a symlink; a symlink or special target is
/// refused and the staged file is removed. The temporary file is cleaned up
/// on any failure.
///
/// `layout` is the host's declared desktop layout when the composition
/// found one, and must agree with the `layoutDigest` the lock binds: its
/// bytes are re-read and hashed before anything is staged, and a lock that
/// binds a layout without it (or carries none while one is declared) is
/// refused rather than written with the declaration dropped.
///
/// # Errors
///
/// Returns [`LockFailure`] when serialization or any filesystem step
/// fails, when the identities do not reproduce their digest, when a
/// declared build or layout drifted from its bytes, or when the layout
/// declaration and the lock disagree.
pub fn write_workspace_lock(
    root: &Path,
    lock: &WorkspaceLock,
    layout: Option<&DeclaredLayout>,
) -> Result<(), LockFailure> {
    let lock = &validated_workspace_lock(lock)?;
    // The declared build is verified against the bytes in the workspace
    // before anything is staged. This lives in the writer, not in one caller,
    // so the invariant holds wherever the lock is written and on every
    // platform that compiles it: a drifted input or output is refused with its
    // typed code and path, and no file is created or replaced.
    verify_declared_builds(root, &lock.builds)?;
    // The declared desktop layout is verified the same way and for the same
    // reason: the writer re-reads the exact bytes it is about to bind, so a
    // layout that changed after composition is refused instead of being
    // recorded under a stale digest. Its host path stays out of every
    // diagnostic.
    verify_declared_layout(lock, layout)?;
    let staged = stage_workspace_lock(root, lock)?;
    staged.commit().map_err(|error| match error {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile { .. } => failure(
            "siralos.lock must be a regular file; refusing symlink or special file"
                .to_owned(),
        ),
        _ => failure("siralos.lock could not be replaced".to_owned()),
    })?;
    Ok(())
}

/// Rewrite one existing lock after a verified module install.
///
/// This is the narrow second writer beside [`write_workspace_lock`]. The
/// install changes module and build identities only, so the Host composition
/// block must be preserved exactly (`current.host == observed.host`) and the
/// declared desktop layout is deliberately not re-read: it is the same
/// declaration the observed lock already bound and this rewrite does not change
/// it. Every build identity is re-verified against the workspace bytes before
/// anything is staged, exactly as the ordinary writer does, and the replacement
/// is committed only while the target still carries
/// `observed_bytes_digest`.
///
/// # Errors
///
/// Returns [`LockFailure`] when either lock does not reproduce its digest, the
/// Host block changed, the schema is not version 4, a declared build drifted
/// from the workspace bytes, the observed digest is malformed, the target is
/// not a regular file, or the replacement cannot be staged or committed.
pub fn rewrite_workspace_lock(
    root: &Path,
    observed: &WorkspaceLock,
    observed_bytes_digest: &str,
    current: &WorkspaceLock,
) -> Result<(), LockFailure> {
    let observed = validated_workspace_lock(observed)?;
    let current = validated_workspace_lock(current)?;
    if current.host != observed.host {
        return Err(failure(
            "siralos.lock Host composition changed during the install"
                .to_owned(),
        ));
    }
    if current.schema_version != LOCK_SCHEMA_VERSION_V4 {
        return Err(failure(
            "siralos.lock rewrite must write the current schema version"
                .to_owned(),
        ));
    }
    if !is_lock_hex64(observed_bytes_digest) {
        return Err(failure(
            "the observed lock digest is not 64 lowercase hex characters"
                .to_owned(),
        ));
    }
    verify_declared_builds(root, &current.builds)?;
    let staged = stage_workspace_lock(root, &current)?;
    staged.commit_if_digest(observed_bytes_digest).map_err(|error| {
        match error {
            crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile {
                ..
            } => failure(
                "siralos.lock must be a regular file; refusing symlink or special file"
                    .to_owned(),
            ),
            crate::atomic::AtomicWriteFailure::TargetChanged { .. } => {
                failure("siralos.lock changed before replacement".to_owned())
            }
            _ => failure("siralos.lock could not be replaced".to_owned()),
        }
    })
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
        write_workspace_lock(&root, &lock, None).expect("write");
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
        write_workspace_lock(&root, &sample_lock(), None).expect("write");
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

        write_workspace_lock(&root, &lock, None).expect("write");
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
            host: None,
            lock_digest: "0".repeat(64),
        };

        let error =
            write_workspace_lock(&root, &lock, None).expect_err("refused");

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
                host: None,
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
                host: None,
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
                host: None,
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
                host: None,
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
                host: None,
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
                host: None,
                lock_digest: "0".repeat(64),
            },
        ];

        for lock in locks {
            let error =
                write_workspace_lock(&root, &lock, None).expect_err("refused");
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

        let error = write_workspace_lock(&missing_root, &sample_lock(), None)
            .expect_err("refused");

        assert!(!error.message.contains("private-workspace"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hand_edited_lock_is_typed_invalid() {
        let root = workspace();
        write_workspace_lock(&root, &sample_lock(), None).expect("write");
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
        write_workspace_lock(&root, &lock, None).expect("write");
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
        write_workspace_lock(&root, &version_two(&build(&root)), None)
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
        write_workspace_lock(&root, &version_one, None).expect("write");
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
        let error = write_workspace_lock(&root, &lock, None)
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
        write_workspace_lock(&root, &lock, None).expect("verified write");
        let before = std::fs::read(root.join("siralos.lock")).expect("lock");
        std::fs::write(
            root.join("plugins/rust-outline/outline.wasm"),
            b"rebuilt-differently",
        )
        .expect("drift");
        let error = write_workspace_lock(&root, &lock, None)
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
        write_workspace_lock(&root, &version_two(&pinned), None)
            .expect("write");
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
        write_workspace_lock(&root, &version_two(&pinned), None)
            .expect("write");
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
        write_workspace_lock(&root, &version_two(&pinned), None)
            .expect("write");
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

#[cfg(test)]
mod host_lock_tests {
    use super::{
        DeclaredLayout, load_workspace_lock, verify_workspace_lock,
        write_workspace_lock,
    };
    use siralos_core::composition::lock::{
        LockHostIdentity, LockModuleIdentity, LockRenderer, WorkspaceLock,
        create_workspace_lock_v2, create_workspace_lock_v3,
        create_workspace_lock_v4,
    };
    use siralos_core::identity::sha256_hex;

    /// A fresh scratch directory (same sequence discipline as the other
    /// lock tests, so two tests in one clock tick never share a root).
    fn workspace() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("siralos-host-lock-{nonce}-{sequence}"));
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

    /// The declared layout a desktop composition would hand the writer: the
    /// exact file it read, plus that file's digest.
    fn declared_layout(
        root: &std::path::Path,
        bytes: &[u8],
    ) -> DeclaredLayout {
        let directory = root.join("state/desktop-layout");
        std::fs::create_dir_all(&directory).expect("layout directory");
        let path = directory.join("host-default.width");
        std::fs::write(&path, bytes).expect("layout bytes");
        DeclaredLayout { path, digest: sha256_hex(bytes) }
    }

    fn host(layout_digest: Option<String>) -> LockHostIdentity {
        LockHostIdentity {
            host_version: "0.0.0".to_owned(),
            renderer: Some(LockRenderer::Tui),
            layout_digest,
            guidance_digest: Some(hex(0x88)),
        }
    }

    fn version_three(host: &LockHostIdentity) -> WorkspaceLock {
        create_workspace_lock_v3(Some(&hex(0xaa)), &modules(), &[], host)
            .expect("v3 lock")
    }

    fn version_four(host: &LockHostIdentity) -> WorkspaceLock {
        create_workspace_lock_v4(&modules(), &[], host).expect("v4 lock")
    }

    #[test]
    fn version_four_roundtrips_without_a_profile_digest() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_four(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded, lock);
        assert_eq!(loaded.schema_version, 4);
        assert_eq!(loaded.profile_digest, None);
        let text =
            std::fs::read_to_string(root.join("siralos.lock")).expect("read");
        assert!(text.contains("schemaVersion = 4"), "{text}");
        assert!(
            !text.contains("profileDigest"),
            "a v4 lock carries no profile key at all: {text}",
        );
        assert_eq!(
            verify_workspace_lock(&root, &lock).expect("verify"),
            super::LockVerification::Current,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_three_lock_verifies_against_its_own_payload_then_rewrites_as_v4()
     {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let stored = version_three(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &stored, Some(&layout)).expect("write v3");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded, stored, "a v3 lock still reads as v3");
        assert_eq!(
            verify_workspace_lock(&root, &stored).expect("verify"),
            super::LockVerification::Current,
            "an older file re-derives against its OWN payload and is current",
        );
        let current = version_four(&host(Some(layout.digest.clone())));
        match verify_workspace_lock(&root, &current).expect("verify") {
            super::LockVerification::Stale { expected, actual } => {
                assert_eq!(expected, current.lock_digest);
                assert_eq!(actual, stored.lock_digest);
            }
            other => panic!("a v3 file must report stale, got {other:?}"),
        }
        write_workspace_lock(&root, &current, Some(&layout))
            .expect("migrating write");
        let migrated =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(migrated.schema_version, 4);
        assert_eq!(migrated, current);
        let text =
            std::fs::read_to_string(root.join("siralos.lock")).expect("read");
        assert!(text.contains("schemaVersion = 4"), "{text}");
        assert!(!text.contains("profileDigest"), "{text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_four_lock_carrying_a_profile_digest_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 4\nhostVersion = \"0.0.0\"\nprofileDigest = \"{}\"\nmodules = []\n",
            hex(0x00),
            hex(0xaa),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("does not bind profileDigest"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_four_lock_without_a_host_version_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 4\nmodules = []\n",
            hex(0x00),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains(
                "A schema version 4 siralos.lock requires hostVersion"
            ),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_writer_refuses_a_version_four_lock_carrying_a_profile_digest() {
        let root = workspace();
        let mut lock = version_four(&host(None));
        lock.profile_digest = Some(hex(0xaa));
        let error = write_workspace_lock(&root, &lock, None)
            .expect_err("a v4 lock never binds a profile digest");
        assert!(
            error.message.contains("does not bind a profile digest"),
            "got {}",
            error.message,
        );
        assert!(!root.join("siralos.lock").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tampering_a_version_four_field_is_typed_invalid() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_four(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let path = root.join("siralos.lock");
        let original = std::fs::read_to_string(&path).expect("read");
        let tampered = [
            ("hostVersion", "0.0.0".to_owned(), "0.0.1".to_owned()),
            ("renderer", "tui".to_owned(), "desktop".to_owned()),
            ("layoutDigest", layout.digest.clone(), hex(0x99)),
            ("guidanceDigest", hex(0x88), hex(0x77)),
            ("module digest", hex(0x33), hex(0x44)),
        ];
        for (field, from, to) in tampered {
            let text = original.replace(&from, &to);
            assert_ne!(original, text, "the fixture must change {field}");
            std::fs::write(&path, &text).expect("rewrite");
            let error = load_workspace_lock(&root)
                .expect_err("a tampered field must be refused");
            assert!(
                error.message.contains("corrupt or hand-edited"),
                "{field}: got {}",
                error.message,
            );
        }
        std::fs::write(&path, original).expect("restore");
        assert_eq!(
            load_workspace_lock(&root).expect("load").expect("present"),
            lock,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn version_three_roundtrips_with_its_host_and_layout() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_three(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded, lock);
        assert_eq!(loaded.schema_version, 3);
        let declared = loaded.host.clone().expect("host composition");
        assert_eq!(declared.host_version, "0.0.0");
        assert_eq!(declared.renderer, Some(LockRenderer::Tui));
        assert_eq!(declared.layout_digest, Some(sha256_hex(b"wide")));
        assert_eq!(declared.guidance_digest, Some(hex(0x88)));
        assert_eq!(
            verify_workspace_lock(&root, &lock).expect("verify"),
            super::LockVerification::Current,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_written_lock_names_every_declared_host_field() {
        let root = workspace();
        let layout = declared_layout(&root, b"narrow");
        let lock = version_three(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let text =
            std::fs::read_to_string(root.join("siralos.lock")).expect("read");
        assert!(text.contains("schemaVersion = 3"), "{text}");
        assert!(text.contains("hostVersion = \"0.0.0\""), "{text}");
        assert!(text.contains("renderer = \"tui\""), "{text}");
        assert!(
            text.contains(&format!(
                "layoutDigest = \"{}\"",
                sha256_hex(b"narrow")
            )),
            "{text}",
        );
        assert!(
            text.contains(&format!("guidanceDigest = \"{}\"", hex(0x88))),
            "{text}",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn layout_digest_is_null_without_a_layout_and_exact_with_one() {
        let root = workspace();
        let without = version_three(&host(None));
        write_workspace_lock(&root, &without, None).expect("write");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(
            loaded.host.expect("host composition").layout_digest,
            None,
            "no declared layout binds no layout digest",
        );
        let bytes = b"wide";
        let layout = declared_layout(&root, bytes);
        let with = version_three(&host(Some(layout.digest.clone())));
        assert_eq!(
            with.host.as_ref().and_then(|host| host.layout_digest.clone()),
            Some(sha256_hex(bytes)),
            "a declared layout binds the SHA-256 of exactly its bytes",
        );
        write_workspace_lock(&root, &with, Some(&layout)).expect("rewrite");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(
            loaded.host.expect("host composition").layout_digest,
            Some(sha256_hex(bytes)),
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tampering_any_new_field_is_typed_invalid() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_three(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let path = root.join("siralos.lock");
        let original = std::fs::read_to_string(&path).expect("read");
        let tampered = [
            (
                "hostVersion",
                lock.host.as_ref().unwrap().host_version.clone(),
                "0.0.1".to_owned(),
            ),
            ("renderer", "tui".to_owned(), "desktop".to_owned()),
            ("layoutDigest", layout.digest.clone(), hex(0x99)),
            ("guidanceDigest", hex(0x88), hex(0x77)),
        ];
        for (field, from, to) in tampered {
            let text = original.replace(&from, &to);
            assert_ne!(original, text, "the fixture must change {field}");
            std::fs::write(&path, &text).expect("rewrite");
            let error = load_workspace_lock(&root)
                .expect_err("a tampered field must be refused");
            assert!(
                error.message.contains("corrupt or hand-edited"),
                "{field}: got {}",
                error.message,
            );
        }
        std::fs::write(&path, original).expect("restore");
        assert_eq!(
            load_workspace_lock(&root).expect("load").expect("present"),
            lock,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_three_lock_without_a_host_version_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 3\nmodules = []\n",
            hex(0x00),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("requires hostVersion"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_three_lock_with_an_unknown_field_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 3\nhostVersion = \"0.0.0\"\nsurprise = \"no\"\n",
            hex(0x00),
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
    fn a_version_three_lock_with_an_unknown_renderer_is_refused() {
        let root = workspace();
        let text = format!(
            "lockDigest = \"{}\"\nschemaVersion = 3\nhostVersion = \"0.0.0\"\nrenderer = \"web\"\n",
            hex(0x00),
        );
        std::fs::write(root.join("siralos.lock"), text).expect("write");
        let error = load_workspace_lock(&root).expect_err("refused");
        assert!(
            error.message.contains("renderer must be"),
            "got {}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_older_schema_carrying_a_host_field_is_refused() {
        let root = workspace();
        let fields = [
            ("hostVersion", "\"0.0.0\""),
            ("renderer", "\"tui\""),
            ("layoutDigest", "\"\""),
            ("guidanceDigest", "\"\""),
        ];
        for schema in [1, 2] {
            for (field, value) in fields {
                let text = format!(
                    "lockDigest = \"{}\"\nschemaVersion = {schema}\n{field} = {value}\n",
                    hex(0x00),
                );
                std::fs::write(root.join("siralos.lock"), text)
                    .expect("write");
                let error = load_workspace_lock(&root).expect_err("refused");
                assert!(
                    error.message.contains("not schema version 3"),
                    "{field} on schema {schema}: got {}",
                    error.message,
                );
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_string_host_field_is_refused() {
        let root = workspace();
        let cases = [
            ("hostVersion = 3", "hostVersion must be a string"),
            (
                "hostVersion = \"0.0.0\"\nrenderer = 3",
                "renderer must be a string",
            ),
            (
                "hostVersion = \"0.0.0\"\nlayoutDigest = 3",
                "layoutDigest must be a string",
            ),
            (
                "hostVersion = \"0.0.0\"\nguidanceDigest = 3",
                "guidanceDigest must be a string",
            ),
        ];
        for (fields, expected) in cases {
            let text = format!(
                "lockDigest = \"{}\"\nschemaVersion = 3\n{fields}\n",
                hex(0x00),
            );
            std::fs::write(root.join("siralos.lock"), text).expect("write");
            let error = load_workspace_lock(&root).expect_err("refused");
            assert!(
                error.message.contains(expected),
                "{fields}: got {}",
                error.message,
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_oversize_layout_after_composition_refuses_the_write() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_three(&host(Some(layout.digest.clone())));
        // A concurrent writer replaced the token with bytes past the writer's
        // own bound; the declaration can no longer be read completely.
        std::fs::write(&layout.path, vec![b'w'; 65]).expect("oversize");
        let error = write_workspace_lock(&root, &lock, Some(&layout))
            .expect_err("an unreadable layout must refuse the write");
        assert_eq!(error.message, "layout drift: LAYOUT_TOO_LARGE");
        assert!(!root.join("siralos.lock").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_version_two_lock_still_verifies_and_its_rewrite_migrates() {
        let root = workspace();
        let version_two =
            create_workspace_lock_v2(Some(&hex(0xaa)), &modules(), &[])
                .expect("v2 lock");
        write_workspace_lock(&root, &version_two, None).expect("write v2");
        let loaded =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(loaded, version_two, "a v2 lock still reads as v2");
        assert_eq!(
            verify_workspace_lock(&root, &version_two).expect("verify"),
            super::LockVerification::Current,
        );
        // A rewrite of the same identities under the current format migrates
        // the file: v3 changes the digest, so the stored v2 lock reports stale
        // first and then the rewrite lands as v3.
        let layout = declared_layout(&root, b"wide");
        let version_three = version_three(&host(Some(layout.digest.clone())));
        assert!(matches!(
            verify_workspace_lock(&root, &version_three).expect("verify"),
            super::LockVerification::Stale { .. },
        ));
        write_workspace_lock(&root, &version_three, Some(&layout))
            .expect("migrating write");
        let migrated =
            load_workspace_lock(&root).expect("load").expect("present");
        assert_eq!(migrated.schema_version, 3);
        assert_eq!(migrated, version_three);
        let text =
            std::fs::read_to_string(root.join("siralos.lock")).expect("read");
        assert!(text.contains("schemaVersion = 3"), "{text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_layout_that_changed_after_composition_refuses_the_write() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_three(&host(Some(layout.digest.clone())));
        write_workspace_lock(&root, &lock, Some(&layout)).expect("write");
        let before = std::fs::read(root.join("siralos.lock")).expect("lock");
        std::fs::write(&layout.path, b"narrow").expect("layout drift");
        let error = write_workspace_lock(&root, &lock, Some(&layout))
            .expect_err("a drifted layout must refuse the write");
        assert_eq!(error.message, "layout drift: LAYOUT_DRIFT");
        assert!(
            !error.message.contains("desktop-layout"),
            "the diagnostic never echoes the host path: {}",
            error.message,
        );
        assert_eq!(
            std::fs::read(root.join("siralos.lock")).expect("lock"),
            before,
            "a refused write leaves the existing lock byte-identical",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_layout_file_refuses_the_write() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let lock = version_three(&host(Some(layout.digest.clone())));
        std::fs::remove_file(&layout.path).expect("remove layout");
        let error = write_workspace_lock(&root, &lock, Some(&layout))
            .expect_err("an unreadable layout must refuse the write");
        assert_eq!(error.message, "layout drift: LAYOUT_UNREADABLE");
        assert!(!root.join("siralos.lock").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_layout_declaration_and_the_lock_must_agree_in_both_directions() {
        let root = workspace();
        let layout = declared_layout(&root, b"wide");
        let bound = version_three(&host(Some(layout.digest.clone())));
        let error = write_workspace_lock(&root, &bound, None)
            .expect_err("a bound layout must be supplied");
        assert!(
            error.message.contains("none was supplied"),
            "{}",
            error.message
        );
        assert!(!root.join("siralos.lock").exists());
        let unbound = version_three(&host(None));
        let error = write_workspace_lock(&root, &unbound, Some(&layout))
            .expect_err("a declared layout must be bound");
        assert!(
            error
                .message
                .contains("does not bind the declared desktop layout"),
            "{}",
            error.message,
        );
        assert!(!root.join("siralos.lock").exists());
        let mut mismatched = declared_layout(&root, b"narrow");
        mismatched.digest = hex(0x44);
        let error = write_workspace_lock(&root, &bound, Some(&mismatched))
            .expect_err("a disagreeing declaration must refuse");
        assert!(
            error.message.contains("does not match the layoutDigest"),
            "{}",
            error.message,
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod rewrite_tests;
