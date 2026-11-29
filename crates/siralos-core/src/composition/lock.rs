//! The machine-generated workspace lock (Stage 5.4, decision 50):
//! resolved portable identities per ADR 0036 §8-9.
//!
//! The lock is derived data: it binds digests of declarations the
//! workspace already holds — the module records (decision 38/39), the
//! declared builds, the declared Host composition, and, in a v1-v3 file
//! only, the retired profile identity (5.1) — and grants nothing.
//! Regeneration is
//! deterministic and idempotent (same declarations → the same lock
//! digest), so verification compares recomputed digests, never file
//! bytes alone. No network, no spawn, no wall clock.
//!
//! Lock schema version 2 adds declared build identities (Phase 3/4,
//! reproducible packages and composition). A build identity names the
//! recipe, toolchain, target, ordered input digests, and output digest a
//! module was produced from. It is bound **inside** the v2 payload, so a
//! drift in any declared build field changes the one lock digest the user
//! holds — the claim stays transitive rather than becoming a second,
//! independent statement. Version 1 payloads are unchanged, so every
//! previously recorded v1 digest still reproduces exactly.
//!
//! Lock schema version 3 adds the declared Host composition: the binary
//! version, the renderer the composition presents through, the declared
//! desktop layout, and the Host's built-in system guidance. All four are
//! declarations, all four are bound **inside** the v3 payload, and the v1
//! and v2 payloads are untouched, so every recorded v1 or v2 digest still
//! reproduces exactly. A personal `prompt.md` is never bound: it is
//! machine-local user text, and the lock is a shared identity artifact that
//! two machines must be able to compare.
//!
//! Lock schema version 4 is the v3 payload **without** `profileDigest`
//! (ADR 0045 S4): the profile table is retired, so a lock no longer has a
//! workspace-profile dimension, and a v4 file that carries the key is
//! refused rather than read as "absent". The v1, v2 and v3 payloads are
//! untouched, so every recorded digest still reproduces against its own
//! schema, and a v4 file is a distinct digest because the schema version is
//! inside the digest frame.

use std::collections::BTreeMap;

use super::CompositionValidationError;
use crate::identity::CanonicalValue;
use crate::identity::compute_artifact_digest;

/// Maximum number of module identities in one lock.
pub(crate) const MAX_LOCK_MODULE_IDENTITIES: usize = 16;
/// Maximum lock identity id length in UTF-8 bytes.
pub(crate) const MAX_LOCK_ID_BYTES: usize = 64;
/// Maximum lock identity path length in UTF-8 bytes.
pub const MAX_LOCK_PATH_BYTES: usize = 256;
/// Maximum number of declared build inputs in one build identity.
pub const MAX_LOCK_BUILD_INPUTS: usize = 64;
/// Maximum declared build field (recipe, toolchain, target) length.
pub const MAX_LOCK_BUILD_FIELD_BYTES: usize = 128;
/// The lock schema version this build writes for every composition.
pub(crate) const LOCK_SCHEMA_VERSION_V4: u64 = 4;
/// The lock schema version that added the declared Host composition.
pub(crate) const LOCK_SCHEMA_VERSION_V3: u64 = 3;
/// The lock schema version that added declared build identities.
pub(crate) const LOCK_SCHEMA_VERSION_V2: u64 = 2;
/// The lock schema version for a composition that declares none.
pub(crate) const LOCK_SCHEMA_VERSION_V1: u64 = 1;
/// Maximum `hostVersion` length in UTF-8 bytes.
pub const MAX_LOCK_HOST_VERSION_BYTES: usize = 64;

fn is_hex64(digest: &str) -> bool {
    digest.len() == 64
        && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_bounded_field(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LOCK_BUILD_FIELD_BYTES
        && !value.chars().any(char::is_control)
}

fn is_bounded_relative_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LOCK_PATH_BYTES
        && !value.chars().any(char::is_control)
        && crate::workspace::path::validate_relative_path(value).is_ok()
}

/// One resolved module identity bound into the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockModuleIdentity {
    /// The module record id.
    pub id: String,
    /// The declared workspace-relative path.
    pub path: String,
    /// The declared content digest (64 lowercase hex characters).
    pub digest: String,
}

impl LockModuleIdentity {
    /// Validate one identity at the lock boundary.
    ///
    /// # Errors
    ///
    /// Returns [`CompositionValidationError`] for empty/oversize ids,
    /// oversize paths, and non-hex digests.
    pub fn validate(&self) -> Result<(), CompositionValidationError> {
        let fail = |message: String| CompositionValidationError { message };
        if self.id.is_empty()
            || self.id.len() > MAX_LOCK_ID_BYTES
            || self.id.chars().any(char::is_control)
        {
            return Err(fail(format!(
                "A lock module id must be 1..={MAX_LOCK_ID_BYTES} bytes without controls."
            )));
        }
        if self.path.is_empty()
            || self.path.len() > MAX_LOCK_PATH_BYTES
            || crate::workspace::path::validate_relative_path(&self.path)
                .is_err()
        {
            return Err(fail(format!(
                "A lock module path must be 1..={MAX_LOCK_PATH_BYTES} bytes and workspace-relative."
            )));
        }
        if !is_hex64(&self.digest) {
            return Err(fail(
                "A lock module digest must be 64 lowercase hex characters."
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// One declared build input: a workspace-relative path plus the exact
/// digest of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockBuildInput {
    /// The workspace-relative input path.
    pub path: String,
    /// The declared content digest (64 lowercase hex characters).
    pub digest: String,
}

impl LockBuildInput {
    fn validate(&self) -> Result<(), CompositionValidationError> {
        if !is_bounded_relative_path(&self.path) {
            return Err(CompositionValidationError {
                message: format!(
                    "A lock build input path must be 1..={MAX_LOCK_PATH_BYTES} bytes and workspace-relative."
                ),
            });
        }
        if !is_hex64(&self.digest) {
            return Err(CompositionValidationError {
                message:
                    "A lock build input digest must be 64 lowercase hex characters."
                        .to_owned(),
            });
        }
        Ok(())
    }

    fn canonical(&self) -> CanonicalValue {
        CanonicalValue::Object(BTreeMap::from([
            ("digest".to_owned(), CanonicalValue::Str(self.digest.clone())),
            ("path".to_owned(), CanonicalValue::Str(self.path.clone())),
        ]))
    }
}

/// The declared build identity bound to one module: how the module's
/// bytes were produced from named inputs.
///
/// The record is declaration-derived: it grants nothing, it is not a
/// trust claim, and it does not assert that the inputs were the only
/// inputs a build saw. It makes the declared chain reproducible and
/// checkable byte-for-byte against the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockBuildIdentity {
    /// The module id this identity belongs to.
    pub module_id: String,
    /// The build recipe identifier (for example `cargo-vendored/1`).
    pub recipe: String,
    /// The pinned toolchain identity.
    pub toolchain: String,
    /// The build target triple.
    pub target: String,
    /// The declared inputs in declaration order; paths are unique.
    pub inputs: Vec<LockBuildInput>,
    /// The workspace-relative output path.
    pub output_path: String,
    /// The declared output digest (64 lowercase hex characters).
    pub output_digest: String,
}

impl LockBuildIdentity {
    /// Validate one build identity at the lock boundary.
    ///
    /// # Errors
    ///
    /// Returns [`CompositionValidationError`] for empty/oversize fields,
    /// non-relative paths, non-hex digests, duplicate input paths, and
    /// input counts above the 64-input build bound.
    pub fn validate(&self) -> Result<(), CompositionValidationError> {
        let fail = |message: String| CompositionValidationError { message };
        if self.module_id.is_empty()
            || self.module_id.len() > MAX_LOCK_ID_BYTES
            || self.module_id.chars().any(char::is_control)
        {
            return Err(fail(format!(
                "A lock build module id must be 1..={MAX_LOCK_ID_BYTES} bytes without controls."
            )));
        }
        for (field, name) in [
            (&self.recipe, "recipe"),
            (&self.toolchain, "toolchain"),
            (&self.target, "target"),
        ] {
            if !is_bounded_field(field) {
                return Err(fail(format!(
                    "A lock build {name} must be 1..={MAX_LOCK_BUILD_FIELD_BYTES} bytes without controls."
                )));
            }
        }
        if self.inputs.len() > MAX_LOCK_BUILD_INPUTS {
            return Err(fail(format!(
                "The lock build exceeds the {MAX_LOCK_BUILD_INPUTS}-input bound."
            )));
        }
        let mut seen = BTreeMap::new();
        for input in &self.inputs {
            input.validate()?;
            if seen.insert(input.path.as_str(), ()).is_some() {
                return Err(fail(format!(
                    "The lock build declares input path {} more than once.",
                    input.path
                )));
            }
        }
        if !is_bounded_relative_path(&self.output_path) {
            return Err(fail(format!(
                "A lock build output path must be 1..={MAX_LOCK_PATH_BYTES} bytes and workspace-relative."
            )));
        }
        if !is_hex64(&self.output_digest) {
            return Err(fail(
                "A lock build output digest must be 64 lowercase hex characters."
                    .to_owned(),
            ));
        }
        if self.inputs.iter().any(|input| input.path == self.output_path) {
            return Err(fail(
                "A lock build output must not also be one of its inputs."
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Canonical payload for this identity (input order is authoritative).
    fn canonical(&self) -> CanonicalValue {
        CanonicalValue::Object(BTreeMap::from([
            (
                "inputs".to_owned(),
                CanonicalValue::Array(
                    self.inputs
                        .iter()
                        .map(LockBuildInput::canonical)
                        .collect(),
                ),
            ),
            (
                "moduleId".to_owned(),
                CanonicalValue::Str(self.module_id.clone()),
            ),
            (
                "output".to_owned(),
                CanonicalValue::Object(BTreeMap::from([
                    (
                        "digest".to_owned(),
                        CanonicalValue::Str(self.output_digest.clone()),
                    ),
                    (
                        "path".to_owned(),
                        CanonicalValue::Str(self.output_path.clone()),
                    ),
                ])),
            ),
            ("recipe".to_owned(), CanonicalValue::Str(self.recipe.clone())),
            ("target".to_owned(), CanonicalValue::Str(self.target.clone())),
            (
                "toolchain".to_owned(),
                CanonicalValue::Str(self.toolchain.clone()),
            ),
        ]))
    }
}

/// The presentation frontend a composition runs through.
///
/// The lock records it because the terminal frontends and the Windows
/// desktop are distinct compositions of the same Host: a v3 lock states
/// which one it describes, and a composition that presents through the
/// other one reports the advisory stale condition instead of pretending to
/// describe it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockRenderer {
    /// The terminal frontend (TUI, stdio, or a one-shot terminal command).
    Tui,
    /// The Windows desktop window.
    Desktop,
}

impl LockRenderer {
    /// The stable token written to the lock and bound inside its digest.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tui => "tui",
            Self::Desktop => "desktop",
        }
    }

    /// Parse one stored token; `None` for a token this schema does not define.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "tui" => Some(Self::Tui),
            "desktop" => Some(Self::Desktop),
            _ => None,
        }
    }
}

/// The declared Host composition bound into a version-3 or version-4 lock.
///
/// Every field is a declaration rather than an observation: the binary
/// version the process runs, the renderer it presents through, the SHA-256
/// of the host's declared desktop layout bytes when that declaration
/// exists, and the SHA-256 of the Host's built-in system guidance. None of
/// it grants authority, and none of it is a trust claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHostIdentity {
    /// The `siralos` binary version (`CARGO_PKG_VERSION`).
    pub host_version: String,
    /// The renderer the composition presents through.
    pub renderer: Option<LockRenderer>,
    /// SHA-256 of the declared desktop layout bytes.
    pub layout_digest: Option<String>,
    /// SHA-256 of the Host's built-in system guidance bytes.
    pub guidance_digest: Option<String>,
}

impl LockHostIdentity {
    /// Validate one Host composition at the lock boundary.
    ///
    /// # Errors
    ///
    /// Returns [`CompositionValidationError`] for an empty, oversize, or
    /// control-bearing host version, and for a non-hex layout or guidance
    /// digest.
    pub fn validate(&self) -> Result<(), CompositionValidationError> {
        let fail = |message: String| CompositionValidationError { message };
        if self.host_version.is_empty()
            || self.host_version.len() > MAX_LOCK_HOST_VERSION_BYTES
            || self.host_version.chars().any(char::is_control)
        {
            return Err(fail(format!(
                "A lock hostVersion must be 1..={MAX_LOCK_HOST_VERSION_BYTES} bytes without controls."
            )));
        }
        for (digest, name) in [
            (&self.layout_digest, "layoutDigest"),
            (&self.guidance_digest, "guidanceDigest"),
        ] {
            if let Some(digest) = digest {
                if !is_hex64(digest) {
                    return Err(fail(format!(
                        "A lock {name} must be 64 lowercase hex characters."
                    )));
                }
            }
        }
        Ok(())
    }

    /// Canonical payload for this identity (absent options stay explicit
    /// nulls, so a hand-edited file cannot drop a key and stay consistent).
    fn canonical(&self) -> CanonicalValue {
        fn optional(value: &Option<String>) -> CanonicalValue {
            match value {
                Some(text) => CanonicalValue::Str(text.clone()),
                None => CanonicalValue::Null,
            }
        }
        CanonicalValue::Object(BTreeMap::from([
            ("guidanceDigest".to_owned(), optional(&self.guidance_digest)),
            (
                "hostVersion".to_owned(),
                CanonicalValue::Str(self.host_version.clone()),
            ),
            ("layoutDigest".to_owned(), optional(&self.layout_digest)),
            (
                "renderer".to_owned(),
                self.renderer.map_or(CanonicalValue::Null, |renderer| {
                    CanonicalValue::Str(renderer.as_str().to_owned())
                }),
            ),
        ]))
    }
}

/// The resolved workspace lock: sorted module identities plus, below
/// schema version 4, the retired profile identity, bound by one lock
/// digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLock {
    /// The lock schema version this lock was built for.
    pub schema_version: u64,
    /// The profile identity digest a v1-v3 lock binds. Always `None` for a
    /// v4 lock, which has no profile dimension at all.
    pub profile_digest: Option<String>,
    /// Sorted module identities.
    pub modules: Vec<LockModuleIdentity>,
    /// Sorted build identities (empty for a v1 lock).
    pub builds: Vec<LockBuildIdentity>,
    /// The declared Host composition (present for a v3 or v4 lock).
    pub host: Option<LockHostIdentity>,
    /// The lock digest binding every identity.
    pub lock_digest: String,
}

/// Create a workspace lock from the declared identities. Idempotent:
/// the same declarations always produce the same lock digest.
///
/// This is the version-1 lock: profile identity plus module identities.
/// It is preserved byte-for-byte so previously recorded v1 digests still
/// reproduce; callers that declare build identities use
/// [`create_workspace_lock_v2`], callers that also declare the Host
/// composition use [`create_workspace_lock_v3`], and production writes
/// [`create_workspace_lock_v4`].
///
/// # Errors
///
/// Returns [`CompositionValidationError`] when the profile digest is not
/// 64 lowercase hex characters, any module identity fails validation,
/// module ids are duplicated, or the count exceeds
/// [`MAX_LOCK_MODULE_IDENTITIES`].
pub fn create_workspace_lock(
    profile_digest: Option<&str>,
    modules: &[LockModuleIdentity],
) -> Result<WorkspaceLock, CompositionValidationError> {
    create_lock(profile_digest, modules, &[], None, LOCK_SCHEMA_VERSION_V1)
}

/// Create a version-2 workspace lock that also binds declared build
/// identities. Any drift in a build field changes [`WorkspaceLock::lock_digest`].
///
/// # Errors
///
/// Returns [`CompositionValidationError`] for every v1 refusal plus an
/// invalid build identity, a duplicate build module id, or a build whose
/// module id is not one of the declared modules.
pub fn create_workspace_lock_v2(
    profile_digest: Option<&str>,
    modules: &[LockModuleIdentity],
    builds: &[LockBuildIdentity],
) -> Result<WorkspaceLock, CompositionValidationError> {
    refuse_builds_without_modules(modules, builds)?;
    create_lock(profile_digest, modules, builds, None, LOCK_SCHEMA_VERSION_V2)
}

/// Create a version-3 workspace lock: the v2 payload plus the declared Host
/// composition. Any drift in the binary version, the renderer, the declared
/// desktop layout, or the built-in guidance changes
/// [`WorkspaceLock::lock_digest`].
///
/// A v1 or v2 lock still loads and re-derives against its own payload, so
/// an existing file reports stale rather than failing; rewriting it
/// migrates it to the version this build writes, now version 4.
///
/// # Errors
///
/// Returns [`CompositionValidationError`] for every v2 refusal plus an empty,
/// oversize, or control-bearing host version and a non-hex layout or
/// guidance digest.
pub fn create_workspace_lock_v3(
    profile_digest: Option<&str>,
    modules: &[LockModuleIdentity],
    builds: &[LockBuildIdentity],
    host: &LockHostIdentity,
) -> Result<WorkspaceLock, CompositionValidationError> {
    refuse_builds_without_modules(modules, builds)?;
    create_lock(
        profile_digest,
        modules,
        builds,
        Some(host),
        LOCK_SCHEMA_VERSION_V3,
    )
}

/// Create a version-4 workspace lock: the v3 payload **without**
/// `profileDigest`. The profile table is retired (ADR 0045 S4), so a lock
/// has no workspace-profile dimension; the declared Host composition,
/// modules and builds are bound exactly as version 3 binds them.
///
/// This is the format production writes. A v1, v2 or v3 lock still loads
/// and re-derives against its own payload, so an existing file reports the
/// advisory stale condition rather than failing; an explicit rewrite
/// migrates it to version 4.
///
/// # Errors
///
/// Returns [`CompositionValidationError`] for every v3 refusal except the
/// profile digest, which this schema does not carry.
pub fn create_workspace_lock_v4(
    modules: &[LockModuleIdentity],
    builds: &[LockBuildIdentity],
    host: &LockHostIdentity,
) -> Result<WorkspaceLock, CompositionValidationError> {
    refuse_builds_without_modules(modules, builds)?;
    create_lock(None, modules, builds, Some(host), LOCK_SCHEMA_VERSION_V4)
}

/// A declared build must belong to a declared module.
fn refuse_builds_without_modules(
    modules: &[LockModuleIdentity],
    builds: &[LockBuildIdentity],
) -> Result<(), CompositionValidationError> {
    for build in builds {
        if !modules.iter().any(|module| module.id == build.module_id) {
            return Err(CompositionValidationError {
                message: format!(
                    "The lock binds a build for {} but declares no such module.",
                    build.module_id
                ),
            });
        }
    }
    Ok(())
}

fn create_lock(
    profile_digest: Option<&str>,
    modules: &[LockModuleIdentity],
    builds: &[LockBuildIdentity],
    host: Option<&LockHostIdentity>,
    schema_version: u64,
) -> Result<WorkspaceLock, CompositionValidationError> {
    let fail = |message: String| CompositionValidationError { message };
    if schema_version >= LOCK_SCHEMA_VERSION_V3 {
        let declared = host.ok_or_else(|| {
            fail(format!(
                "A version-{schema_version} lock requires the declared Host composition."
            ))
        })?;
        declared.validate()?;
    } else if host.is_some() {
        return Err(fail(
            "A lock below schema version 3 cannot bind a Host composition."
                .to_owned(),
        ));
    }
    if let Some(digest) = profile_digest {
        if schema_version >= LOCK_SCHEMA_VERSION_V4 {
            return Err(fail(format!(
                "A version-{schema_version} lock cannot bind a profile digest."
            )));
        }
        if !is_hex64(digest) {
            return Err(fail(
                "A lock profile digest must be 64 lowercase hex characters."
                    .to_owned(),
            ));
        }
    }
    if modules.len() > MAX_LOCK_MODULE_IDENTITIES {
        return Err(fail(format!(
            "The lock exceeds the {MAX_LOCK_MODULE_IDENTITIES}-module bound."
        )));
    }
    if builds.len() > MAX_LOCK_MODULE_IDENTITIES {
        return Err(fail(format!(
            "The lock exceeds the {MAX_LOCK_MODULE_IDENTITIES}-build bound."
        )));
    }
    let mut sorted: Vec<LockModuleIdentity> = modules.to_vec();
    sorted.sort_by(|left, right| left.id.cmp(&right.id));
    let mut seen = BTreeMap::new();
    for identity in &sorted {
        identity.validate()?;
        if seen.contains_key(identity.id.as_str()) {
            return Err(fail(format!(
                "The lock declares module id {} more than once.",
                identity.id
            )));
        }
        seen.insert(identity.id.as_str(), ());
    }
    let mut sorted_builds: Vec<LockBuildIdentity> = builds.to_vec();
    sorted_builds.sort_by(|left, right| left.module_id.cmp(&right.module_id));
    let mut seen_builds = BTreeMap::new();
    for build in &sorted_builds {
        build.validate()?;
        if seen_builds.insert(build.module_id.as_str(), ()).is_some() {
            return Err(fail(format!(
                "The lock declares a build for module id {} more than once.",
                build.module_id
            )));
        }
    }
    let mut module_map = BTreeMap::new();
    for identity in &sorted {
        module_map.insert(
            identity.id.as_str().to_owned(),
            CanonicalValue::Object(BTreeMap::from([
                (
                    "digest".to_owned(),
                    CanonicalValue::Str(identity.digest.clone()),
                ),
                ("id".to_owned(), CanonicalValue::Str(identity.id.clone())),
                (
                    "path".to_owned(),
                    CanonicalValue::Str(identity.path.clone()),
                ),
            ])),
        );
    }
    let mut payload = BTreeMap::from([(
        "modules".to_owned(),
        CanonicalValue::Object(module_map),
    )]);
    // Version 4 has no profile dimension: the key is not part of the
    // payload at all, rather than present-and-null. Below version 4 the
    // payload is byte-identical to what it always was.
    if schema_version < LOCK_SCHEMA_VERSION_V4 {
        payload.insert(
            "profileDigest".to_owned(),
            profile_digest.map_or(CanonicalValue::Null, |digest| {
                CanonicalValue::Str(digest.to_owned())
            }),
        );
    }
    if schema_version >= LOCK_SCHEMA_VERSION_V2 {
        let mut build_map = BTreeMap::new();
        for build in &sorted_builds {
            build_map.insert(build.module_id.clone(), build.canonical());
        }
        payload.insert("builds".to_owned(), CanonicalValue::Object(build_map));
    }
    if let Some(host) =
        host.filter(|_| schema_version >= LOCK_SCHEMA_VERSION_V3)
    {
        if let CanonicalValue::Object(entries) = host.canonical() {
            payload.extend(entries);
        }
    }
    let lock_digest = compute_artifact_digest(
        "WorkspaceLock",
        schema_version,
        &CanonicalValue::Object(payload),
    )
    .map_err(|error| CompositionValidationError { message: error.message })?
    .value;
    Ok(WorkspaceLock {
        schema_version,
        profile_digest: profile_digest.map(str::to_owned),
        modules: sorted,
        builds: sorted_builds,
        host: host
            .filter(|_| schema_version >= LOCK_SCHEMA_VERSION_V3)
            .cloned(),
        lock_digest,
    })
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    /// The frozen corpus pin (`composition-lock.profile-only`): the exact
    /// version-1 digest recorded from the pinned oracle.
    const FROZEN_PROFILE: &str =
        "3338107de9d830fd0c6b5a286e43bae53e5f253ae138231964aa93b1b2b6b9c7";
    const FROZEN_PROFILE_ONLY_LOCK: &str =
        "08e557ad249750fc3c1188e60dec86deedcfc3262c6d46df7d595ad07b30a973";
    const FROZEN_TWO_MODULE_LOCK: &str =
        "6480fa0106243a2ea6c5f50f7688ed7842f0b667810e2fa7c574b8b158aeb6ea";

    fn hex(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn module(id: &str, path: &str, digest: &str) -> LockModuleIdentity {
        LockModuleIdentity {
            id: id.to_owned(),
            path: path.to_owned(),
            digest: digest.to_owned(),
        }
    }

    fn build(module_id: &str) -> LockBuildIdentity {
        LockBuildIdentity {
            module_id: module_id.to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: vec![
                LockBuildInput {
                    path: "Cargo.toml".to_owned(),
                    digest: hex(0x11),
                },
                LockBuildInput {
                    path: "Cargo.lock".to_owned(),
                    digest: hex(0x22),
                },
            ],
            output_path: "plugins/rust-outline/outline.wasm".to_owned(),
            output_digest: hex(0x33),
        }
    }

    fn version_two_digest(build: &LockBuildIdentity) -> String {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        create_workspace_lock_v2(
            Some(FROZEN_PROFILE),
            &modules,
            std::slice::from_ref(build),
        )
        .expect("v2 lock")
        .lock_digest
    }

    #[test]
    fn version_one_digest_still_matches_the_frozen_corpus_record() {
        let lock =
            create_workspace_lock(Some(FROZEN_PROFILE), &[]).expect("v1 lock");
        assert_eq!(lock.lock_digest, FROZEN_PROFILE_ONLY_LOCK);
        assert_eq!(lock.schema_version, 1);
        assert!(lock.builds.is_empty());
    }

    #[test]
    fn version_one_module_digest_still_matches_the_frozen_corpus_record() {
        let modules = [
            module(
                "guest",
                "guest.wasm",
                "018490e721ab3afefd630361b4233aa4c7f66baccf995608268e617d660da6ea",
            ),
            module(
                "alpha",
                "alpha.wasm",
                "c83362b0edcc79dc406892f7ba283560d1cd53423726b41bc3ef50728d36185f",
            ),
        ];
        let lock = create_workspace_lock(Some(FROZEN_PROFILE), &modules)
            .expect("v1 lock");
        assert_eq!(lock.lock_digest, FROZEN_TWO_MODULE_LOCK);
        assert_eq!(lock.modules[0].id, "alpha", "modules are sorted by id");
    }

    fn host(renderer: Option<LockRenderer>) -> LockHostIdentity {
        LockHostIdentity {
            host_version: "0.0.0".to_owned(),
            renderer,
            layout_digest: Some(hex(0x77)),
            guidance_digest: Some(hex(0x88)),
        }
    }

    fn version_three_digest(host: &LockHostIdentity) -> String {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        create_workspace_lock_v3(
            Some(FROZEN_PROFILE),
            &modules,
            &[build("rust-outline")],
            host,
        )
        .expect("v3 lock")
        .lock_digest
    }

    #[test]
    fn the_renderer_tokens_round_trip_and_refuse_anything_else() {
        for renderer in [LockRenderer::Tui, LockRenderer::Desktop] {
            assert_eq!(
                LockRenderer::parse(renderer.as_str()),
                Some(renderer),
                "{} must round-trip",
                renderer.as_str(),
            );
        }
        assert_eq!(LockRenderer::parse("Tui"), None);
        assert_eq!(LockRenderer::parse(""), None);
        assert_eq!(LockRenderer::parse("web"), None);
    }

    #[test]
    fn version_three_binds_the_host_composition_and_keeps_v2_builds() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let declared = build("rust-outline");
        let lock = create_workspace_lock_v3(
            Some(FROZEN_PROFILE),
            &modules,
            std::slice::from_ref(&declared),
            &host(Some(LockRenderer::Tui)),
        )
        .expect("v3 lock");
        assert_eq!(lock.schema_version, 3);
        assert_eq!(lock.builds.len(), 1);
        assert_eq!(lock.builds[0].module_id, "rust-outline");
        let declared_host = lock.host.expect("the v3 lock binds a host");
        assert_eq!(declared_host.host_version, "0.0.0");
        assert_eq!(declared_host.renderer, Some(LockRenderer::Tui));
        assert_eq!(declared_host.layout_digest, Some(hex(0x77)));
        assert_eq!(declared_host.guidance_digest, Some(hex(0x88)));
        // Idempotent: the same declarations reproduce the same digest.
        let again = create_workspace_lock_v3(
            Some(FROZEN_PROFILE),
            &modules,
            std::slice::from_ref(&declared),
            &host(Some(LockRenderer::Tui)),
        )
        .expect("v3 lock");
        assert_eq!(lock.lock_digest, again.lock_digest);
    }

    #[test]
    fn version_three_is_a_distinct_digest_from_version_two() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let builds = [build("rust-outline")];
        let v2 =
            create_workspace_lock_v2(Some(FROZEN_PROFILE), &modules, &builds)
                .expect("v2 lock");
        let v3 = create_workspace_lock_v3(
            Some(FROZEN_PROFILE),
            &modules,
            &builds,
            &host(Some(LockRenderer::Tui)),
        )
        .expect("v3 lock");
        assert_ne!(v2.lock_digest, v3.lock_digest);
        assert_eq!(v2.host, None, "a v2 lock binds no Host composition");
    }

    fn version_four_digest(host: &LockHostIdentity) -> String {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        create_workspace_lock_v4(&modules, &[build("rust-outline")], host)
            .expect("v4 lock")
            .lock_digest
    }

    #[test]
    fn version_four_drops_the_profile_digest_and_still_binds_the_host() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let declared = build("rust-outline");
        let host = host(Some(LockRenderer::Tui));
        let lock = create_workspace_lock_v4(
            &modules,
            std::slice::from_ref(&declared),
            &host,
        )
        .expect("v4 lock");
        assert_eq!(lock.schema_version, 4);
        assert_eq!(
            lock.profile_digest, None,
            "a v4 lock has no profile dimension",
        );
        assert_eq!(lock.modules.len(), 1);
        assert_eq!(lock.builds.len(), 1);
        assert_eq!(lock.host.as_ref(), Some(&host));
        // Idempotent: the same declarations reproduce the same digest.
        let again = create_workspace_lock_v4(
            &modules,
            std::slice::from_ref(&declared),
            &host,
        )
        .expect("v4 lock");
        assert_eq!(lock.lock_digest, again.lock_digest);
        // The version is inside the digest frame, so v4 cannot collide with
        // a v3 lock built from the same declared identities.
        let v3 = create_workspace_lock_v3(
            Some(FROZEN_PROFILE),
            &modules,
            &[declared],
            &host,
        )
        .expect("v3 lock");
        assert_ne!(lock.lock_digest, v3.lock_digest);
    }

    #[test]
    fn version_four_refuses_a_profile_digest() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let declared = host(Some(LockRenderer::Tui));
        let error = create_lock(
            Some(FROZEN_PROFILE),
            &modules,
            &[],
            Some(&declared),
            LOCK_SCHEMA_VERSION_V4,
        )
        .expect_err("a v4 lock must refuse a profile digest");
        assert!(error.message.contains("cannot bind a profile digest"));
    }

    #[test]
    fn version_four_requires_the_declared_host() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let error =
            create_lock(None, &modules, &[], None, LOCK_SCHEMA_VERSION_V4)
                .expect_err("a v4 lock requires a host");
        assert!(error.message.contains("version-4 lock requires"));
    }

    #[test]
    fn version_four_inherits_every_host_field_binding() {
        let base = version_four_digest(&host(Some(LockRenderer::Tui)));
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.host_version = "0.0.1".to_owned();
        assert_ne!(version_four_digest(&drifted), base, "hostVersion");
        let drifted = host(Some(LockRenderer::Desktop));
        assert_ne!(version_four_digest(&drifted), base, "renderer");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.layout_digest = None;
        assert_ne!(version_four_digest(&drifted), base, "absent layout");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.guidance_digest = None;
        assert_ne!(version_four_digest(&drifted), base, "absent guidance");
    }

    #[test]
    fn every_declared_host_field_drifts_the_lock_digest() {
        let base = version_three_digest(&host(Some(LockRenderer::Tui)));
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.host_version = "0.0.1".to_owned();
        assert_ne!(version_three_digest(&drifted), base, "hostVersion");
        let drifted = host(Some(LockRenderer::Desktop));
        assert_ne!(version_three_digest(&drifted), base, "renderer");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.renderer = None;
        assert_ne!(version_three_digest(&drifted), base, "absent renderer");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.layout_digest = Some(hex(0x99));
        assert_ne!(version_three_digest(&drifted), base, "layoutDigest");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.layout_digest = None;
        assert_ne!(version_three_digest(&drifted), base, "absent layout");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.guidance_digest = Some(hex(0xaa));
        assert_ne!(version_three_digest(&drifted), base, "guidanceDigest");
        let mut drifted = host(Some(LockRenderer::Tui));
        drifted.guidance_digest = None;
        assert_ne!(version_three_digest(&drifted), base, "absent guidance");
    }

    #[test]
    fn a_version_three_lock_without_a_host_version_is_refused() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        for host_version in
            [String::new(), "h".repeat(65), "0\u{7}".to_owned()]
        {
            let mut declared = host(Some(LockRenderer::Tui));
            declared.host_version = host_version.clone();
            let error = create_workspace_lock_v3(
                Some(FROZEN_PROFILE),
                &modules,
                &[],
                &declared,
            )
            .expect_err("an invalid hostVersion must refuse the lock");
            assert!(
                error.message.contains("hostVersion"),
                "{}",
                error.message
            );
        }
    }

    #[test]
    fn a_non_hex_host_digest_is_refused() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        for drifted in [
            LockHostIdentity {
                layout_digest: Some("not-hex".to_owned()),
                ..host(Some(LockRenderer::Tui))
            },
            LockHostIdentity {
                guidance_digest: Some("sha256:not-hex".to_owned()),
                ..host(Some(LockRenderer::Tui))
            },
        ] {
            let error = create_workspace_lock_v3(
                Some(FROZEN_PROFILE),
                &modules,
                &[],
                &drifted,
            )
            .expect_err("a non-hex digest must refuse the lock");
            assert!(
                error.message.contains("64 lowercase hex"),
                "{}",
                error.message
            );
        }
    }

    #[test]
    fn version_two_cannot_carry_a_host_composition() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let error = create_lock(
            Some(FROZEN_PROFILE),
            &modules,
            &[],
            Some(&host(Some(LockRenderer::Tui))),
            LOCK_SCHEMA_VERSION_V2,
        )
        .expect_err("v2 must refuse a host composition");
        assert!(error.message.contains("cannot bind a Host composition"));
        let error = create_lock(
            Some(FROZEN_PROFILE),
            &modules,
            &[],
            None,
            LOCK_SCHEMA_VERSION_V3,
        )
        .expect_err("v3 must require a host composition");
        assert!(error.message.contains("requires the declared Host"));
    }

    #[test]
    fn version_two_is_a_distinct_digest_for_the_same_version_one_identities() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let v1 = create_workspace_lock(Some(FROZEN_PROFILE), &modules)
            .expect("v1 lock");
        let v2 = create_workspace_lock_v2(Some(FROZEN_PROFILE), &modules, &[])
            .expect("v2 lock");
        assert_eq!(v2.schema_version, 2);
        assert_ne!(v1.lock_digest, v2.lock_digest);
    }

    fn assert_drifts(
        base: &str,
        field: &str,
        mutate: impl Fn(&mut LockBuildIdentity),
    ) {
        let mut drifted = build("rust-outline");
        mutate(&mut drifted);
        assert_ne!(
            version_two_digest(&drifted),
            base,
            "a changed {field} must change the lock digest",
        );
    }

    #[test]
    fn every_declared_build_field_drifts_the_lock_digest() {
        let base = version_two_digest(&build("rust-outline"));
        assert_drifts(&base, "recipe", |value| {
            value.recipe = "cargo-vendored/2".to_owned();
        });
        assert_drifts(&base, "toolchain", |value| {
            value.toolchain = "1.85.0".to_owned();
        });
        assert_drifts(&base, "target", |value| {
            value.target = "x86_64-unknown-linux-gnu".to_owned();
        });
        assert_drifts(&base, "input digest", |value| {
            value.inputs[0].digest = hex(0x44);
        });
        assert_drifts(&base, "input path", |value| {
            value.inputs[0].path = "build.rs".to_owned();
        });
        assert_drifts(&base, "output digest", |value| {
            value.output_digest = hex(0x55);
        });
        assert_drifts(&base, "output path", |value| {
            value.output_path = "plugins/rust-outline/other.wasm".to_owned();
        });
    }

    #[test]
    fn reordering_inputs_changes_the_lock_digest() {
        let base = version_two_digest(&build("rust-outline"));
        let mut reordered = build("rust-outline");
        reordered.inputs.swap(0, 1);
        assert_ne!(version_two_digest(&reordered), base);
    }

    #[test]
    fn a_build_without_a_declared_module_is_refused() {
        let modules = [module("other", "plugins/other", &hex(0x33))];
        let error = create_workspace_lock_v2(
            Some(FROZEN_PROFILE),
            &modules,
            &[build("rust-outline")],
        )
        .expect_err("a build must name a declared module");
        assert!(error.message.contains("declares no such module"));
    }

    #[test]
    fn duplicate_build_ids_are_refused() {
        let modules =
            [module("rust-outline", "plugins/rust-outline", &hex(0x33))];
        let error = create_workspace_lock_v2(
            Some(FROZEN_PROFILE),
            &modules,
            &[build("rust-outline"), build("rust-outline")],
        )
        .expect_err("duplicate build");
        assert!(error.message.contains("more than once"));
    }

    #[test]
    fn duplicate_input_paths_are_refused() {
        let mut drifted = build("rust-outline");
        drifted.inputs[1].path = drifted.inputs[0].path.clone();
        let error = drifted.validate().expect_err("duplicate input");
        assert!(error.message.contains("more than once"));
    }

    #[test]
    fn a_build_over_the_input_bound_is_refused() {
        let mut drifted = build("rust-outline");
        drifted.inputs = (0..=MAX_LOCK_BUILD_INPUTS)
            .map(|index| LockBuildInput {
                path: format!("input{index}.toml"),
                digest: hex(0x11),
            })
            .collect();
        let error = drifted.validate().expect_err("over the input bound");
        assert!(error.message.contains("64-input bound"));
    }

    #[test]
    fn an_oversize_build_path_is_refused() {
        let mut drifted = build("rust-outline");
        drifted.inputs[0].path = "p".repeat(MAX_LOCK_PATH_BYTES + 1);
        let error = drifted.validate().expect_err("over the path bound");
        assert!(error.message.contains("workspace-relative"));
    }

    #[test]
    fn an_oversize_build_field_is_refused() {
        let mut drifted = build("rust-outline");
        drifted.toolchain = "t".repeat(MAX_LOCK_BUILD_FIELD_BYTES + 1);
        let error = drifted.validate().expect_err("over the field bound");
        assert!(error.message.contains("toolchain"));
    }

    #[test]
    fn a_non_hex_digest_is_refused() {
        let mut drifted = build("rust-outline");
        drifted.output_digest = "sha256:not-hex".to_owned();
        let error = drifted.validate().expect_err("non hex digest");
        assert!(error.message.contains("64 lowercase hex"));
    }

    #[test]
    fn an_output_that_is_also_an_input_is_refused() {
        let mut drifted = build("rust-outline");
        drifted.output_path = drifted.inputs[0].path.clone();
        let error = drifted.validate().expect_err("output is an input");
        assert!(error.message.contains("must not also be one of its inputs"));
    }
}
