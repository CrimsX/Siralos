//! Trusted user-configuration persistence for the provider route (S3.1):
//! observed-byte-consumption writes, model switching, and removal.
//!
//! The route moved out of the workspace `[profile]` table into
//! `~/.siralos/config.json` (ADR 0045 S3.1), so every writer here observes,
//! validates, stages, and commits the user configuration — never a workspace
//! file.

use super::model::{SIRALOS_SYSTEM_INSTRUCTIONS, composition_renderer};
use super::{
    EffectiveRunPolicy, LockBuildIdentity, LockModuleIdentity,
    LockVerification, LockVerificationDecision, ModuleDeclaration, Path,
    SessionProvider, StoredLockDigest, create_effective_policy_evidence,
    decide_lock_verification, display_field_redacted,
    load_module_declarations, verify_build_identity, verify_workspace_lock,
};
use siralos_adapters::atomic::ObservedWriteToken;
use siralos_adapters::lockfile::DeclaredLayout;
use siralos_adapters::user_config::{
    ProviderRouteWrite, UserConfigWriteError, UserConfigWriteErrorKind,
    observe_user_config, remove_provider_route_at, switch_provider_model_at,
    write_provider_route_at,
};
use siralos_core::composition::Protocol;
use siralos_core::composition::lock::{
    LockHostIdentity, WorkspaceLock, create_workspace_lock_v3,
};

/// Advisory build state of one declared module.
///
/// The declaration names the inputs and the output; verification compares
/// those declared digests against the bytes on disk. The state is advisory:
/// it never gates activation or authority, and it is computed from the same
/// derivation the lock writer uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuildStatus {
    /// Every declared input and the output match their digests.
    Verified,
    /// A declared path does not match its digest.
    Drift {
        /// The typed drift code (`BUILD_INPUT_DRIFT`, `BUILD_OUTPUT_DRIFT`,
        /// or `BUILD_DECLARATION_INVALID`).
        code: &'static str,
        /// The workspace-relative path that drifted, escaped for display.
        path: String,
    },
}

impl BuildStatus {
    /// Render the advisory text shown beside the module in `/modules`.
    pub(crate) fn render(&self) -> String {
        match self {
            Self::Verified => "verified (advisory)".to_owned(),
            Self::Drift { code, path } => {
                format!("drift {code} {path} (advisory)")
            }
        }
    }
}

/// Map one declaration's build block to the lock identity shape.
///
/// Declaration digests are spelled `sha256:<hex>`; the lock identity carries
/// bare lowercase hex, so the prefix is stripped by the adapter conversion
/// rather than at each call site. `None` means the declaration declares no
/// build, or the block does not convert (unreachable for a parsed declaration;
/// `every_parsed_build_declaration_converts` pins that).
pub(crate) fn build_identity_of(
    declaration: &ModuleDeclaration,
) -> Option<LockBuildIdentity> {
    let build = declaration.build.as_ref()?;
    let mut identity = LockBuildIdentity::try_from(build).ok()?;
    identity.module_id = declaration.id.clone();
    Some(identity)
}

/// The declared build identities for the modules this composition resolved.
///
/// This is the ONE derivation: startup verification and the explicit
/// `profile lock` writer both call it with the record set they hold, and it
/// reads the same workspace declarations, so the two can never disagree about
/// which builds are bound. Declarations whose shape failed validation are not
/// in the loaded set, so they bind nothing and their failure stays reported
/// through the existing declaration-failure path.
///
/// An unreadable declaration document is an error, not an empty set: silently
/// dropping the build identities would compute a different lock and report
/// drift that has nothing to do with the declaration.
pub(crate) fn declared_build_identities(
    workspace_root: &Path,
    records: &[siralos_adapters::module::ModuleRecord],
) -> Result<Vec<LockBuildIdentity>, String> {
    let loaded =
        load_module_declarations(workspace_root).map_err(|failure| {
            format!("module declarations rejected (code {})", failure.code())
        })?;
    Ok(loaded
        .declarations
        .iter()
        .filter(|declaration| {
            records.iter().any(|record| record.id == declaration.id)
        })
        .filter_map(build_identity_of)
        .collect())
}

/// The advisory build state of one identity.
pub(crate) fn build_status_of_identity(
    workspace_root: &Path,
    identity: &LockBuildIdentity,
) -> BuildStatus {
    match verify_build_identity(workspace_root, identity) {
        Ok(()) => BuildStatus::Verified,
        Err(drift) => BuildStatus::Drift {
            code: drift.code,
            path: super::sanitize_for_display(
                &crate::sanitize::sanitize_path_for_display(Some(&drift.path)),
            ),
        },
    }
}

/// The advisory build state of one declaration, or `None` when it declares
/// no build.
pub(crate) fn build_status_of(
    workspace_root: &Path,
    declaration: &ModuleDeclaration,
) -> Option<BuildStatus> {
    let identity = build_identity_of(declaration)?;
    Some(build_status_of_identity(workspace_root, &identity))
}

/// Stage 5.9 (decision 55): verify the on-disk `siralos.lock` against
/// the recomputed current lock. The current lock is recomputed from the
/// applied profile's effective-policy identity and the installed module
/// records; the on-disk lock is read through the unchanged 5.4 adapter.
/// The lock never gates authority: every outcome is advisory and the
/// session proceeds on live Host state.
///
/// Decision 114 Q5 — authority-only lock (documented as intentional):
/// the session lock covers AUTHORITY identity (effective policy, modules);
/// provider/model/endpoint are routing configuration set by the workspace
/// owner and intentionally do not drift the lock.
///
/// An effective-policy evidence failure is reported as an untrusted lock
/// rather than silently dropping the profile digest from the comparison.
pub(super) fn verify_session_lock(
    workspace_root: &Path,
    effective: &EffectiveRunPolicy,
    records: &[siralos_adapters::module::ModuleRecord],
) -> LockVerificationDecision {
    decide_from_current(
        workspace_root,
        current_session_lock(workspace_root, effective, records),
    )
}

/// Turn one computed (or refused) current lock into the advisory decision.
fn decide_from_current(
    workspace_root: &Path,
    current: Result<siralos_core::composition::WorkspaceLock, String>,
) -> LockVerificationDecision {
    match current {
        Ok(current_lock) => {
            let stored =
                match verify_workspace_lock(workspace_root, &current_lock) {
                    Ok(LockVerification::Missing) => StoredLockDigest::Missing,
                    Ok(LockVerification::Current) => {
                        StoredLockDigest::Trusted(
                            current_lock.lock_digest.clone(),
                        )
                    }
                    Ok(LockVerification::Stale { actual, .. }) => {
                        StoredLockDigest::Trusted(actual)
                    }
                    Err(failure) => {
                        StoredLockDigest::Untrusted(failure.message)
                    }
                };
            decide_lock_verification(stored, &current_lock.lock_digest)
        }
        Err(message) => {
            decide_lock_verification(StoredLockDigest::Untrusted(message), "")
        }
    }
}

/// The scoped session's lock decision and advisory build state from ONE
/// derivation.
///
/// The build status is read from the identities the lock itself binds, so a
/// concurrent declaration edit cannot make the displayed state and the locked
/// state describe different bytes, and the workspace document is read once.
/// A declaration failure yields no build state and an untrusted lock, which is
/// where that failure is reported.
pub(crate) fn scoped_lock_and_build(
    workspace_root: &Path,
    effective: &EffectiveRunPolicy,
    records: &[siralos_adapters::module::ModuleRecord],
) -> (LockVerificationDecision, Option<BuildStatus>) {
    let current = current_session_lock(workspace_root, effective, records);
    let build =
        current.as_ref().ok().and_then(|lock| lock.builds.first()).map(
            |identity| build_status_of_identity(workspace_root, identity),
        );
    (decide_from_current(workspace_root, current), build)
}

/// Stable identity for presentation preferences bound to the effective
/// Profile.
///
/// The applied profile name is a display label, so this uses the same
/// `create_effective_policy_evidence` digest the advisory workspace lock
/// uses. Two configurations that share a name but compose different effective
/// authority therefore get different identities. An absent profile has no
/// digest and uses the stable Host-default key instead. `None` means the
/// digest could not be derived; callers must not substitute a shared key.
pub(crate) fn effective_profile_identity(
    effective: &EffectiveRunPolicy,
) -> Option<String> {
    if effective.applied_profile.is_none() {
        return Some(
            crate::session_worker::HOST_DEFAULT_PROFILE_IDENTITY.to_owned(),
        );
    }
    create_effective_policy_evidence(effective)
        .ok()
        .map(|evidence| evidence.effective_digest)
}

/// The declared Host composition bound into the advisory lock, beside the
/// layout declaration the writer must re-read before it stages anything.
struct HostDeclaration {
    identity: LockHostIdentity,
    layout: Option<DeclaredLayout>,
}

/// The declared Host composition of this workspace configuration.
///
/// One derivation: the startup verifier and the explicit lock writer both
/// call it, so they cannot record different binary versions, renderers,
/// layouts, or guidance. Every field is a declaration the Host can truthfully
/// establish — the version this binary runs, the frontend this process
/// composes through, the Profile's saved desktop layout, and the built-in
/// system guidance compiled into this binary. The user's personal `prompt.md`
/// is deliberately absent: it is machine-local user text, and a lock two
/// machines compare must not depend on it.
fn lock_host_declaration(
    effective: &EffectiveRunPolicy,
) -> Result<HostDeclaration, String> {
    let layout = declared_desktop_layout(effective)?;
    Ok(HostDeclaration {
        identity: LockHostIdentity {
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            renderer: Some(composition_renderer()),
            layout_digest: declared_layout_digest(layout.as_ref()),
            guidance_digest: Some(siralos_core::identity::sha256_hex(
                SIRALOS_SYSTEM_INSTRUCTIONS.as_bytes(),
            )),
        },
        layout,
    })
}

/// The layout digest a Profile's declaration contributes to the identity.
///
/// The declaration is the file and its exact bytes; the lock binds that
/// digest verbatim. `None` means no declaration exists, which is the only
/// reason the field is ever absent.
pub(super) fn declared_layout_digest(
    layout: Option<&DeclaredLayout>,
) -> Option<String> {
    layout.map(|declared| declared.digest.clone())
}

/// The Profile's declared desktop layout, when the desktop has saved one.
///
/// The declaration is keyed by the same effective-Profile identity the layout
/// store uses, so two Profiles never share one, and it is read as bytes: the
/// bound digest is the SHA-256 of exactly what is on disk. An unreadable or
/// unsupported token is an error rather than a silent absence, because the
/// lock must not claim "no layout" while one exists.
#[cfg(windows)]
fn declared_desktop_layout(
    effective: &EffectiveRunPolicy,
) -> Result<Option<DeclaredLayout>, String> {
    declared_desktop_layout_in(
        &crate::desktop::LayoutStore::load_default(),
        effective,
    )
}

/// The same read against an explicit store.
///
/// Splitting the store out keeps the identity rule (the same effective-Profile
/// identity the desktop saves under) checkable without touching the real user
/// state directory.
#[cfg(windows)]
pub(super) fn declared_desktop_layout_in(
    store: &crate::desktop::LayoutStore,
    effective: &EffectiveRunPolicy,
) -> Result<Option<DeclaredLayout>, String> {
    let identity = effective_profile_identity(effective).ok_or_else(|| {
        "the effective Profile identity could not be derived".to_owned()
    })?;
    store.declared_layout(&identity)
}

/// No desktop renderer exists off Windows, so no layout can be declared.
#[cfg(not(windows))]
fn declared_desktop_layout(
    _effective: &EffectiveRunPolicy,
) -> Result<Option<DeclaredLayout>, String> {
    Ok(None)
}

/// Compute the lock the current authority, module records, and declared
/// build identities describe.
///
/// Kept separate from verification so the explicit `siralos profile lock`
/// command can write exactly the lock the verifier recomputes. Both paths
/// reach the same `create_workspace_lock_v3`, and the declared build set comes
/// from the same one derivation, which is why they cannot disagree.
///
/// Every lock this build produces is version 3: it binds the v2 payload
/// (Profile identity, modules, builds) plus the declared Host composition. An
/// older v1 or v2 file still loads and re-derives against its own payload, so
/// it reports stale rather than failing, and rewriting it migrates it.
pub(super) fn current_session_lock(
    workspace_root: &Path,
    effective: &EffectiveRunPolicy,
    records: &[siralos_adapters::module::ModuleRecord],
) -> Result<WorkspaceLock, String> {
    let declaration = lock_host_declaration(effective)?;
    current_session_lock_with(
        workspace_root,
        effective,
        records,
        &declaration.identity,
    )
}

/// The current lock together with the layout declaration it binds.
///
/// This is the pair the writer needs: the lock's `layoutDigest` and the exact
/// file whose bytes produced it, from one derivation. A caller that writes the
/// lock without the declaration would make the adapter refuse (it never drops
/// a declared layout), so this is the only shape the writer accepts.
pub(super) fn current_lock_and_declaration(
    workspace_root: &Path,
    effective: &EffectiveRunPolicy,
    records: &[siralos_adapters::module::ModuleRecord],
) -> Result<(WorkspaceLock, Option<DeclaredLayout>), String> {
    let declaration = lock_host_declaration(effective)?;
    let lock = current_session_lock_with(
        workspace_root,
        effective,
        records,
        &declaration.identity,
    )?;
    Ok((lock, declaration.layout))
}

/// The same derivation under an explicitly supplied Host composition.
pub(super) fn current_session_lock_with(
    workspace_root: &Path,
    effective: &EffectiveRunPolicy,
    records: &[siralos_adapters::module::ModuleRecord],
    host: &LockHostIdentity,
) -> Result<WorkspaceLock, String> {
    let lock_profile_digest: Option<String> =
        if effective.applied_profile.is_some() {
            Some(
                create_effective_policy_evidence(effective)
                    .map_err(|error| error.message)?
                    .effective_digest,
            )
        } else {
            None
        };
    let lock_identities: Vec<LockModuleIdentity> = records
        .iter()
        .map(|record| LockModuleIdentity {
            id: record.id.clone(),
            path: record.path.clone(),
            digest: record
                .digest
                .strip_prefix("sha256:")
                .unwrap_or(&record.digest)
                .to_owned(),
        })
        .collect();
    let builds = declared_build_identities(workspace_root, records)?;
    create_workspace_lock_v3(
        lock_profile_digest.as_deref(),
        &lock_identities,
        &builds,
        host,
    )
    .map_err(|error| error.message)
}

/// Write the advisory `siralos.lock` for the current scoped composition.
///
/// The effective profile is the same profile and scoped Host rules the
/// Windows scoped startup composes. The one module record is the record a
/// successful prebuilt-outline activation returns: the workspace declaration
/// and manifest are resolved, and the trusted local `moduleApproval` must
/// match the module id, outline ABI, and component digest before the lock is
/// written. Missing or mismatched approval refuses before any write. The
/// command writes only `siralos.lock`; startup and `/rebuild` remain
/// verify-only.
#[cfg(windows)]
pub(super) fn lock_workspace_profile_at(
    workspace_root: &Path,
    config_path: Option<&Path>,
) -> Result<(), String> {
    use siralos_core::tool::permission::{PermissionRule, ReadPolicy};

    let composed = super::load_user_configuration(config_path)
        .map_err(|error| error.to_string())?;
    let host_rules = super::session::composed_host_rules(true);
    // S3.1: the profile carries no route and no approval digest, so the lock
    // verification composes exactly the workspace profile the session would.
    let loaded = super::load_workspace_document(workspace_root);
    let effective = super::declare_and_compose_document(&loaded, &host_rules);
    if let Some(reason) =
        super::session::scoped_route_refusal(&composed.config.provider)
    {
        return Err(reason);
    }
    if let Some(diagnostic) = &effective.diagnostic {
        return Err(format!(
            "profile not applied: {}",
            super::safe_profile_diagnostic(diagnostic)
        ));
    }
    let activation = siralos_adapters::tool::activate_prebuilt_outline(
        workspace_root,
        composed.config.module_approval.as_ref(),
        ReadPolicy::new(PermissionRule::Deny, Vec::new()),
    )?;
    let Some((_tool, record)) = activation else {
        return Err("no rust_outline module is declared".to_owned());
    };
    // ONE derivation: the Host composition the lock records and the layout
    // declaration the writer re-reads both come from here, so the file cannot
    // describe a renderer, layout, or version this composition did not have.
    let (lock, layout) = current_lock_and_declaration(
        workspace_root,
        &effective,
        std::slice::from_ref(&record),
    )?;
    // Declared-build and declared-layout verification live in the adapter
    // writer, so the refusal holds wherever a lock is written rather than on
    // one caller.
    siralos_adapters::lockfile::write_workspace_lock(
        workspace_root,
        &lock,
        layout.as_ref(),
    )
    .map_err(|failure| failure.message)
}

#[cfg(test)]
static SCRATCH_SEQUENCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(super) fn unique_scratch_name(prefix: &str) -> String {
    use std::sync::atomic::Ordering;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{nonce:x}-{sequence}", std::process::id())
}

/// Machine-branchable class of a user-configuration write failure.
///
/// The `message` phrases stay stable for display and tests; control flow and
/// tests match on `kind`, never on the human-readable string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigWriteErrorKind {
    /// The one-shot authority was already consumed.
    OneShotConsumed,
    /// Bytes or identity moved under the observation.
    StaleConcurrent,
    /// Reading, staging, or verifying the replacement failed.
    StagingFailed,
    /// The candidate route failed validation.
    InvalidConfig,
    /// The identity-bound commit lost its race.
    CommitFailed,
}

/// One user-configuration write failure: a branchable kind plus the stable
/// human-readable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWriteError {
    /// Machine-branchable failure class.
    pub kind: ConfigWriteErrorKind,
    /// Deterministic, human-readable reason (never a value).
    pub message: String,
}

impl std::fmt::Display for ConfigWriteError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn config_error(
    kind: ConfigWriteErrorKind,
    message: impl Into<String>,
) -> ConfigWriteError {
    ConfigWriteError { kind, message: message.into() }
}

fn map_user_config_error(error: UserConfigWriteError) -> ConfigWriteError {
    let kind = match error.kind {
        UserConfigWriteErrorKind::OneShotConsumed => {
            ConfigWriteErrorKind::OneShotConsumed
        }
        UserConfigWriteErrorKind::StaleConcurrent => {
            ConfigWriteErrorKind::StaleConcurrent
        }
        UserConfigWriteErrorKind::StagingFailed => {
            ConfigWriteErrorKind::StagingFailed
        }
        UserConfigWriteErrorKind::InvalidValue => {
            ConfigWriteErrorKind::InvalidConfig
        }
        UserConfigWriteErrorKind::CommitFailed => {
            ConfigWriteErrorKind::CommitFailed
        }
    };
    ConfigWriteError { kind, message: error.message }
}

/// Observe the trusted configuration so a writer can bind this exact revision.
///
/// S3.1: the route lives in `~/.siralos/config.json`, so the observation every
/// route writer carries is the user-configuration one — never a workspace
/// profile snapshot.
#[must_use]
pub(super) fn observe_config_for_write(
    config_path: &Path,
) -> Option<ObservedWriteToken> {
    observe_user_config(config_path)
}

/// Write the provider route after observing the current configuration.
///
/// This convenience boundary is safe for callers that do not already hold an
/// observation: it obtains one immediately before delegating to the
/// observation-bound writer.
///
/// # Errors
///
/// Returns the bounded reason when no observation can be taken or the write is
/// refused. Neither the credential nor the endpoint value is echoed.
pub fn write_provider_config(
    config_path: &Path,
    provider: &str,
    model: &str,
    credential_env: Option<&str>,
    endpoint: Option<&str>,
    protocol: Option<&str>,
    model_display_name: Option<&str>,
) -> Result<(), String> {
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "configuration snapshot is unavailable; reload before retrying"
            .to_owned()
    })?;
    write_provider_config_at(
        config_path,
        &observed,
        provider,
        model,
        credential_env,
        endpoint,
        protocol,
        model_display_name,
    )
    .map_err(|error| error.message)
}

/// Validate the route and write it into the trusted configuration under the
/// caller's exact observation.
///
/// The SAME core route validators, bounds, and record/replay mutual exclusion
/// the retired `[profile]` fields used decide whether the candidate is legal,
/// so one rule set covers the parser, the writer, and the session.
///
/// # Errors
///
/// Returns a branched [`ConfigWriteError`]; a candidate that fails validation
/// never touches disk.
#[allow(clippy::too_many_arguments)]
pub fn write_provider_config_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
    provider: &str,
    model: &str,
    credential_env: Option<&str>,
    endpoint: Option<&str>,
    protocol: Option<&str>,
    model_display_name: Option<&str>,
) -> Result<(), ConfigWriteError> {
    // The write boundary accepts exactly what the loader accepts and stores the
    // canonical spelling. `Protocol::parse` owns the closed set (three canonical
    // names plus the legacy aliases); a narrower set here would refuse a value
    // the loader reads back.
    let parsed_protocol = match protocol {
        Some(proto) => match Protocol::parse(proto) {
            Some(parsed) => Some(parsed),
            None => {
                return Err(config_error(
                    ConfigWriteErrorKind::InvalidConfig,
                    "The protocol must be \"openai-completions\", \"openai-responses\", or \"anthropic-messages\".",
                ));
            }
        },
        None => None,
    };
    let candidate = siralos_core::composition::ProviderRoute {
        provider: Some(provider.to_owned()),
        model: Some(model.to_owned()),
        credential: credential_env.map(str::to_owned),
        endpoint: endpoint.map(str::to_owned),
        protocol: parsed_protocol.unwrap_or_default(),
        model_display_name: model_display_name
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        record_replay: false,
        replay: false,
    };
    candidate.validate().map_err(|error| {
        config_error(ConfigWriteErrorKind::InvalidConfig, error.message)
    })?;
    write_provider_route_at(
        config_path,
        observed,
        &ProviderRouteWrite {
            provider,
            model,
            credential: credential_env,
            endpoint,
            protocol: parsed_protocol,
            model_display_name,
        },
    )
    .map_err(map_user_config_error)
}

/// Validate a candidate live model id with the core predicate
/// (`siralos_core::composition::is_model_id`).
fn validate_live_model_id(id: &str) -> Result<(), String> {
    if !siralos_core::composition::is_model_id(id) {
        return Err(
            "A model must match [a-zA-Z0-9._/:@-]{1,256} with no NUL."
                .to_owned(),
        );
    }
    Ok(())
}

/// Persist a live `/model` switch after observing the trusted configuration.
///
/// # Errors
///
/// Returns the bounded reason when the switch is refused; a refused switch
/// changes neither disk nor the live session.
pub fn persist_switched_model(
    config_path: &Path,
    applied_provider: Option<&str>,
    new_model: &str,
) -> Result<String, String> {
    validate_live_model_id(new_model)
        .map_err(|reason| format!("{reason}\n"))?;
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "model switch refused: configuration snapshot is unavailable; reload before switching\n"
            .to_owned()
    })?;
    persist_switched_model_at(
        config_path,
        &observed,
        applied_provider,
        new_model,
    )
    .map_err(|error| error.message)
}

/// Persist a live `/model` switch against the exact configuration revision the
/// caller observed. Only `provider.model` changes; the previous display name
/// is cleared. The bounded writer is reused for validation, staging, and the
/// final compare-and-swap.
///
/// # Errors
///
/// Same classes as [`write_provider_config_at`], plus a refusal when the
/// configured provider moved or none is configured.
pub fn persist_switched_model_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
    applied_provider: Option<&str>,
    new_model: &str,
) -> Result<String, ConfigWriteError> {
    validate_live_model_id(new_model).map_err(|reason| {
        config_error(
            ConfigWriteErrorKind::InvalidConfig,
            format!("{reason}\n"),
        )
    })?;
    if applied_provider.is_none_or(|provider| provider.is_empty()) {
        return Err(config_error(
            ConfigWriteErrorKind::InvalidConfig,
            "no provider configured; cannot switch model without an applied provider route\n",
        ));
    }
    switch_provider_model_at(
        config_path,
        observed,
        applied_provider,
        new_model,
    )
    .map_err(|error| {
        map_user_config_error(UserConfigWriteError {
            kind: error.kind,
            message: format!("model switch failed: {}\n", error.message),
        })
    })?;
    // The display redactor uses the credential the file NOW declares, so a
    // literal key cannot be echoed back through the switch confirmation.
    let credential_raw =
        siralos_adapters::config::load_user_config(config_path)
            .ok()
            .and_then(|config| config.provider.credential);
    let safe_model =
        display_field_redacted(Some(new_model), credential_raw.as_deref());
    Ok(format!(
        "model switched to {safe_model} — model display name cleared\n"
    ))
}

/// Perform the full live switch: validate + persist through
/// [`persist_switched_model`], then update the live provider cell (so the NEXT
/// provider request uses the new id) and the session display holders in place.
/// The provider cell is only touched after the persist succeeds, so a refused
/// switch changes neither disk nor the live session.
pub(super) fn apply_model_switch(
    config_path: &Path,
    live_provider: &SessionProvider,
    applied_provider: Option<&str>,
    applied_model: &mut Option<String>,
    applied_model_display_name: &mut Option<String>,
    new_model: &str,
) -> Result<String, String> {
    if !live_provider.supports_live_model() {
        return Err(
            "model switch unavailable for this provider mode; restart required\n"
                .to_owned(),
        );
    }
    let message =
        persist_switched_model(config_path, applied_provider, new_model)?;
    if !live_provider.set_live_model(new_model) {
        return Err(
            "model switch was not applied; disk changed but live route did not\n"
                .to_owned(),
        );
    }
    *applied_model = Some(new_model.to_owned());
    *applied_model_display_name = None;
    Ok(message)
}

/// Remove the provider route after observing the trusted configuration.
///
/// # Errors
///
/// Returns the bounded reason when the observation or the removal is refused.
pub fn remove_provider_config(config_path: &Path) -> Result<(), String> {
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "configuration snapshot is unavailable; reload before retrying"
            .to_owned()
    })?;
    remove_provider_config_at(config_path, &observed)
        .map_err(|error| error.message)
}

/// Remove the provider section atomically under the caller's exact
/// observation.
///
/// An absent section (or an absent file) is a truthful no-op: it succeeds
/// without rewriting anything only when the caller's token still describes that
/// exact state. Other configuration sections are preserved.
///
/// # Errors
///
/// Same classes as [`write_provider_config_at`].
pub fn remove_provider_config_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
) -> Result<(), ConfigWriteError> {
    remove_provider_route_at(config_path, observed)
        .map_err(map_user_config_error)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        ConfigWriteErrorKind, observe_config_for_write,
        remove_provider_config, unique_scratch_name, write_provider_config,
    };

    fn scratch_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(unique_scratch_name(label));
        std::fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    /// A 67-character `env:` name is 71 bytes with the prefix, so the
    /// whole-value bound and the name rule both fail. The name rule is the
    /// actionable one, and core must report the same rule for the same input.
    #[test]
    fn credential_env_name_rule_is_reported_before_the_whole_value_bound() {
        let root = scratch_directory("config-credential-order");
        let config = root.join("config.json");
        let credential = format!("env:{}", "A".repeat(67));
        let error = write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            Some(&credential),
            Some("https://api.example.com/v1"),
            None,
            None,
        )
        .expect_err("a 67-character env name is refused");
        assert!(
            error.contains("[A-Z0-9_]{1,64}"),
            "the write boundary reports the name rule, got: {error}"
        );
        assert!(!error.contains("70-byte"), "got: {error}");
        assert!(
            !config.exists(),
            "a refused route must not create the configuration"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// The canonical default is omitted from the stored document, and a
    /// canonical non-default protocol is written under its canonical name.
    #[test]
    fn protocol_alias_is_written_as_the_canonical_default() {
        let root = scratch_directory("config-protocol-alias-default");
        let config = root.join("config.json");
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("openai-compatible"),
            None,
        )
        .expect("the legacy alias is accepted at the write boundary");
        let text = std::fs::read_to_string(&config).expect("read");
        assert!(
            !text.contains("\"protocol\""),
            "the canonical default is omitted from the file: {text}"
        );
        // The argument is honoured: a canonical non-default protocol is
        // written, so the omission above is the canonical-default rule rather
        // than an ignored parameter.
        let control = scratch_directory("config-protocol-control");
        let control_config = control.join("config.json");
        write_provider_config(
            &control_config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("openai-responses"),
            None,
        )
        .expect("a canonical protocol is accepted");
        let control_text =
            std::fs::read_to_string(&control_config).expect("read");
        assert!(
            control_text.contains("\"protocol\": \"openai-responses\""),
            "the canonical protocol is written: {control_text}"
        );
        let config_value =
            siralos_adapters::config::load_user_config(&config).expect("load");
        assert_eq!(
            config_value.provider.protocol,
            siralos_core::composition::Protocol::OpenAiCompletions
        );
        let _ = std::fs::remove_dir_all(control);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn protocol_alias_is_stored_under_its_canonical_name() {
        let root = scratch_directory("config-protocol-alias-anthropic");
        let config = root.join("config.json");
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("anthropic"),
            None,
        )
        .expect("the legacy alias is accepted at the write boundary");
        let text = std::fs::read_to_string(&config).expect("read");
        assert!(
            text.contains("\"protocol\": \"anthropic-messages\""),
            "the canonical name is stored: {text}"
        );
        let config_value =
            siralos_adapters::config::load_user_config(&config).expect("load");
        assert_eq!(
            config_value.provider.protocol,
            siralos_core::composition::Protocol::AnthropicMessages
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unknown_protocol_is_still_refused() {
        let root = scratch_directory("config-protocol-unknown");
        let config = root.join("config.json");
        let error = write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("gopher"),
            None,
        )
        .expect_err("an unknown protocol is refused");
        assert!(error.contains("openai-completions"), "got: {error}");
        assert!(
            !config.exists(),
            "a refused protocol must not stage or commit a configuration"
        );
        assert_eq!(
            std::fs::read_dir(&root).expect("read dir").count(),
            0,
            "a refused protocol must leave no temporary file behind"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ACCEPTANCE: the TUI add/remove/model-switch write the user config and
    /// create no `siralos.toml`.
    #[test]
    fn route_writers_touch_only_the_user_config() {
        let root = scratch_directory("config-only");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let config = root.join("state").join("config.json");
        std::fs::create_dir_all(config.parent().expect("parent"))
            .expect("state dir");
        // add/edit
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            Some("key:literal-secret"),
            Some("https://api.example.com/v1"),
            None,
            Some("Example"),
        )
        .expect("add");
        assert!(config.exists(), "the user configuration is written");
        // model switch
        let observed =
            observe_config_for_write(&config).expect("configuration token");
        super::persist_switched_model_at(
            &config,
            &observed,
            Some("openai"),
            "gpt-4.1",
        )
        .expect("model switch");
        assert!(
            std::fs::read_to_string(&config)
                .expect("read")
                .contains("gpt-4.1"),
            "the switch is persisted"
        );
        // remove
        remove_provider_config(&config).expect("remove");
        assert!(
            !std::fs::read_to_string(&config)
                .expect("read")
                .contains("\"provider\""),
            "the provider section is gone"
        );
        assert!(
            !workspace.join("siralos.toml").exists(),
            "no route writer may create a workspace siralos.toml"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A stale observation is refused with the branchable stale kind.
    #[test]
    fn stale_observation_is_refused() {
        let root = scratch_directory("config-stale");
        let config = root.join("config.json");
        std::fs::write(&config, br#"{"godot":{}}"#).expect("seed");
        let observed =
            observe_config_for_write(&config).expect("configuration token");
        std::fs::write(&config, br#"{"godot":{"discoverOnPath":false}}"#)
            .expect("intervening");
        let error = super::write_provider_config_at(
            &config, &observed, "openai", "gpt-4o", None, None, None, None,
        )
        .expect_err("stale revision refused");
        assert_eq!(error.kind, ConfigWriteErrorKind::StaleConcurrent);
        let _ = std::fs::remove_dir_all(root);
    }
}
