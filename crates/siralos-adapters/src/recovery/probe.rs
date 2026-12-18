//! The shared read-only Keep probe and the stage preview (preview slice 1).
//!
//! `probe_keep` is the one read-only eligibility check `siralos recovery keep`
//! and `siralos recovery preview` share. It canonicalizes the stage and
//! workspace, validates the complete passing ledger record, the generated
//! report files, the attempt plan and its stage binding, and the artifact,
//! declaration, manifest, record, and lock without writing anything. `keep`
//! consumes the returned preparation to install the exact verified bytes and
//! still re-verifies at commit; `preview_keep` calls the same probe for
//! eligibility and adds the ledger-derived display facts: the attempt count,
//! the latest attempt result, the generated report body labeled with the
//! attempt it describes, both digests, and the typed eligibility refusal.
//!
//! Nothing in this module writes, installs, creates a checkpoint, or spawns a
//! process. Every returned value carries identifiers, digests, attempt
//! numbers, fixed notes, and the guarded report body; no filesystem path
//! reaches a preview caller.

use std::path::{Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockHostIdentity, LockModuleIdentity, WorkspaceLock,
    create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::attempt::AttemptPlan;
use siralos_core::recovery::report::RecoveryReport;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};

use crate::lockfile::{MAX_SIRALOS_LOCK_BYTES, load_workspace_lock};
use crate::module::manifest::{
    BuildDeclaration, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES,
    MAX_SIRALOS_TOML_BYTES, MODULE_MANIFEST_FILE_NAME, ModuleDeclaration,
    PreparedModuleRecordUpdate, load_manifest, load_module_declarations,
    prepare_module_digest_update,
};
use crate::recovery::keep::{KeepTarget, install_failed};
use crate::recovery::ledger::{
    RECOVERY_REPORT_JSON_FILE, RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
};
use crate::recovery::plan::{bind_plan, plan_path, read_plan};
use crate::recovery::recipe::{
    MAX_BUILD_ARTIFACT_BYTES, staged_built_component,
};
use crate::recovery::stage::{
    CANDIDATE_SIDE, canonical_directory, find_repository_root, is_within,
    published_side_digest, resolve_stage_argument,
};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn incomplete() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepIncomplete,
        "the staged ledger does not end in a complete passing attempt",
    )
}

fn report_missing() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepReportMissing,
        "the passing attempt's generated report is missing or not a regular file",
    )
}

fn module_path_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepModulePathInvalid,
        "the declared module path or its component is missing, a link, or outside the workspace",
    )
}

fn declaration_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageDeclarationInvalid,
        "the workspace declaration could not be read, is invalid, or names no usable module",
    )
}

fn digest_mismatch() -> RecoveryRefusal {
    refusal(
        RefusalCode::ComponentDigestMismatch,
        "the declared module digest disagrees with the module manifest or its bytes",
    )
}

fn lock_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepLockInvalid,
        "the workspace lock is absent, invalid, or cannot describe the installed module",
    )
}

fn build_io() -> RecoveryRefusal {
    refusal(RefusalCode::BuildIo, "the built artifact could not be read")
}

/// Read one bounded regular file, refusing a link, a special file, an oversize
/// file, or an I/O failure as `None`.
pub(crate) fn read_bounded(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    match read_complete_file_bounded(path, max_bytes) {
        BoundedFileRead::Complete(bytes) => Some(bytes),
        BoundedFileRead::TooLarge
        | BoundedFileRead::NotReadable
        | BoundedFileRead::IoError(_) => None,
    }
}

/// One staged replacement: the exact old bytes and the exact new bytes.
pub(crate) struct Replacement {
    pub(crate) target: KeepTarget,
    pub(crate) directory: PathBuf,
    pub(crate) file_name: String,
    pub(crate) old_bytes: Vec<u8>,
    pub(crate) new_bytes: Vec<u8>,
}

impl Replacement {
    pub(crate) fn new(
        target: KeepTarget,
        path: &Path,
        old_bytes: Vec<u8>,
        new_bytes: Vec<u8>,
    ) -> Result<Option<Self>, RecoveryRefusal> {
        if old_bytes == new_bytes {
            return Ok(None);
        }
        let directory =
            path.parent().ok_or_else(install_failed)?.to_path_buf();
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(install_failed)?
            .to_owned();
        Ok(Some(Self { target, directory, file_name, old_bytes, new_bytes }))
    }
}

/// Everything Keep's read-only pre-write checks derived.
///
/// Holding this value writes and installs nothing: it carries the exact
/// replacements and lock transition the write path executes after re-verifying
/// the installation at commit. Only `keep` executes that replacement plan;
/// the preview reads only its digests.
pub struct PreparedKeep {
    pub(crate) workspace: PathBuf,
    pub(crate) module_id: String,
    pub(crate) artifact_digest: String,
    pub(crate) candidate_manifest_digest: String,
    pub(crate) component_path: PathBuf,
    pub(crate) replacements: Vec<Replacement>,
    pub(crate) observed_lock: WorkspaceLock,
    pub(crate) observed_lock_bytes: Vec<u8>,
    pub(crate) observed_lock_digest: String,
    pub(crate) current_lock: WorkspaceLock,
    pub(crate) lock_current: bool,
}

impl PreparedKeep {
    /// The declared module id the verified artifact belongs to.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The verified built artifact digest, lowercase hexadecimal.
    #[must_use]
    pub fn artifact_digest(&self) -> &str {
        &self.artifact_digest
    }

    /// The candidate-side staged manifest digest the attempt plan recorded.
    #[must_use]
    pub fn candidate_manifest_digest(&self) -> &str {
        &self.candidate_manifest_digest
    }

    /// Whether every target already holds the verified bytes and current lock.
    #[must_use]
    pub fn already_current(&self) -> bool {
        self.replacements.is_empty() && self.lock_current
    }
}

/// Presence of the two generated report files under one stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewReportFiles {
    markdown: bool,
    json: bool,
}

impl PreviewReportFiles {
    /// Whether `report.md` is a regular file directly under the stage root.
    #[must_use]
    pub fn markdown_present(self) -> bool {
        self.markdown
    }

    /// Whether `report.json` is a regular file directly under the stage root.
    #[must_use]
    pub fn json_present(self) -> bool {
        self.json
    }

    /// Whether both generated report files are present.
    #[must_use]
    pub fn all_present(self) -> bool {
        self.markdown && self.json
    }
}

/// Whether one generated report file is a regular, non-link file.
fn report_file_present(stage: &Path, file: &str) -> bool {
    matches!(
        std::fs::symlink_metadata(stage.join(file)),
        Ok(metadata)
            if metadata.is_file() && !metadata.file_type().is_symlink()
    )
}

/// Observe the presence of both generated report files without following links
/// or reading their bytes.
fn observe_report_files(stage: &Path) -> PreviewReportFiles {
    PreviewReportFiles {
        markdown: report_file_present(stage, RECOVERY_REPORT_MARKDOWN_FILE),
        json: report_file_present(stage, RECOVERY_REPORT_JSON_FILE),
    }
}

/// Run every read-only check `keep` requires before it may write a byte.
///
/// The order of checks is the order `keep` reports refusals in. Nothing here
/// writes, creates, installs, sets a checkpoint, or spawns a process; `keep`
/// calls this same function and then executes the returned preparation, so
/// the eligibility probe and the write path cannot drift.
///
/// # Errors
///
/// Returns RECOVERY_KEEP_INCOMPLETE when the staged ledger does not end in a
/// complete pass, RECOVERY_KEEP_REPORT_MISSING when either generated report is
/// absent, RECOVERY_ATTEMPT_PLAN_INVALID when the attempt plan is missing, the
/// binding refusals when the stage changed after the attempt, BUILD_OUTPUT_DRIFT
/// when the staged artifact or the declared output digest drifted,
/// RECOVERY_STAGE_INSIDE_REPOSITORY when the stage sits in the repository,
/// RECOVERY_STAGE_DECLARATION_INVALID when the workspace declaration is not one
/// usable module, RECOVERY_KEEP_MODULE_PATH_INVALID for a missing, linked, or
/// escaping module path, COMPONENT_DIGEST_MISMATCH when the declared digest
/// disagrees with the manifest, RECOVERY_KEEP_LOCK_INVALID when the workspace
/// lock cannot describe the installed module, and every ledger, stage-path,
/// or recipe refusal those checks surface.
pub fn probe_keep(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
) -> Result<PreparedKeep, RecoveryRefusal> {
    let stage = canonical_directory(stage).map_err(|_| {
        refusal(
            RefusalCode::StagePathInvalid,
            "the stage root is missing, a link, or not a directory",
        )
    })?;
    let attempt = verified_attempt(&stage)?;
    let artifact = verified_artifact(&stage, &attempt)?;
    let workspace = canonical_directory(workspace).map_err(|_| {
        refusal(
            RefusalCode::StagePathInvalid,
            "the workspace root is not a directory",
        )
    })?;
    if let Some(repository) = repository {
        let repository = canonical_directory(repository).map_err(|_| {
            refusal(
                RefusalCode::StagePathInvalid,
                "the repository root is not a directory",
            )
        })?;
        if is_within(&stage, &repository) {
            return Err(refusal(
                RefusalCode::StageInsideRepository,
                "the stage root is inside the repository, so the install would write there",
            ));
        }
    }
    workspace_plan(&workspace, &attempt, &artifact)
}

/// Verify the staged ledger and the attempt plan against the stage.
fn verified_attempt(stage: &Path) -> Result<AttemptPlan, RecoveryRefusal> {
    let ledger = StageLedger::at(stage).read()?;
    let record = ledger.records().last().ok_or_else(incomplete)?;
    if !record.is_complete_pass() {
        return Err(incomplete());
    }
    if !observe_report_files(stage).all_present() {
        return Err(report_missing());
    }
    let plan = read_plan(&plan_path(stage))?;
    bind_plan(&plan, stage)?;
    if plan.attempt() != record.attempt()
        || plan.evidence() != record.evidence()
    {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the attempt plan is not the passing attempt's plan",
        ));
    }
    if plan.candidate_approval().digest() != plan.build().output_digest() {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the candidate approval is not the built output",
        ));
    }
    if plan.known_good_approval().digest()
        != plan.evidence().known_good_digest()
    {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the known-good approval is not the attempt evidence",
        ));
    }
    Ok(plan)
}

/// The verified artifact bytes and digest, re-hashed after the attempt.
struct VerifiedArtifact {
    bytes: Vec<u8>,
    digest: String,
}

/// Re-hash the built artifact and require the plan's recorded output digest.
///
/// The digest `staged_built_component` observed while locating the artifact
/// must also still hold, so an artifact changed between the location hash and
/// this read refuses. The workspace declaration's output digest is checked
/// separately in `workspace_plan`.
fn verified_artifact(
    stage: &Path,
    plan: &AttemptPlan,
) -> Result<VerifiedArtifact, RecoveryRefusal> {
    let component = staged_built_component(stage)?;
    let bytes = read_bounded(component.path(), MAX_BUILD_ARTIFACT_BYTES)
        .ok_or_else(build_io)?;
    let digest = sha256_hex(&bytes);
    if digest != component.digest() || digest != plan.build().output_digest() {
        return Err(refusal(
            RefusalCode::BuildOutputDrift,
            "the built artifact hashes to a digest the attempt plan did not record",
        ));
    }
    Ok(VerifiedArtifact { bytes, digest })
}

/// Derive the install plan from the verified artifact and the workspace.
fn workspace_plan(
    workspace: &Path,
    attempt: &AttemptPlan,
    artifact: &VerifiedArtifact,
) -> Result<PreparedKeep, RecoveryRefusal> {
    let module_id = attempt.candidate_approval().id().to_owned();
    // A sibling declaration that failed its own shape check is a pre-existing
    // document problem, not this module's: the loader keeps healthy entries on
    // purpose, and this install changes only the one target's digest.
    let loaded = load_module_declarations(workspace)
        .map_err(|_| declaration_invalid())?;
    let declaration = loaded
        .declarations
        .iter()
        .find(|entry| entry.id == module_id)
        .ok_or_else(declaration_invalid)?;
    let build = declaration.build.as_ref().ok_or_else(declaration_invalid)?;
    let declared_output = build
        .output_digest
        .strip_prefix("sha256:")
        .unwrap_or(&build.output_digest);
    if declared_output != artifact.digest {
        return Err(refusal(
            RefusalCode::BuildOutputDrift,
            "the built artifact hashes to a digest the declaration does not name",
        ));
    }
    let module_folder = module_directory(workspace, &declaration.path)?;
    let declared_digest = declaration
        .digest
        .as_deref()
        .map(|digest| digest.strip_prefix("sha256:").unwrap_or(digest))
        .ok_or_else(digest_mismatch)?;
    let manifest = load_manifest(workspace, Path::new(&declaration.path))
        .map_err(|_| module_path_invalid())?;
    if manifest.package().id().as_str() != module_id {
        return Err(declaration_invalid());
    }
    if declared_digest != manifest.package().digest().as_str() {
        return Err(digest_mismatch());
    }
    let component_path =
        manifest.component().ok_or_else(module_path_invalid)?.to_path_buf();
    let component_bytes = read_bounded(&component_path, MAX_COMPONENT_BYTES)
        .ok_or_else(module_path_invalid)?;
    let manifest_path = module_folder.join(MODULE_MANIFEST_FILE_NAME);
    let manifest_bytes = read_bounded(&manifest_path, MAX_MANIFEST_BYTES)
        .ok_or_else(module_path_invalid)?;
    let new_manifest = manifest_digest_update(
        &manifest_bytes,
        manifest.package().digest().as_str(),
        &artifact.digest,
    )?;
    let record_path = workspace.join("siralos.toml");
    let record_bytes = read_bounded(&record_path, MAX_SIRALOS_TOML_BYTES)
        .ok_or_else(declaration_invalid)?;
    let record_digest = sha256_hex(&record_bytes);
    let record_update = prepared_record_update(
        workspace,
        &module_id,
        &artifact.digest,
        &record_digest,
    )?;
    let lock_path = workspace.join("siralos.lock");
    let lock_bytes = read_bounded(&lock_path, MAX_SIRALOS_LOCK_BYTES)
        .ok_or_else(lock_invalid)?;
    let lock_digest = sha256_hex(&lock_bytes);
    let observed = load_workspace_lock(workspace)
        .map_err(|_| lock_invalid())?
        .ok_or_else(lock_invalid)?;
    let host = observed.host.clone().ok_or_else(lock_invalid)?;
    let current_lock = next_lock(
        &observed,
        &module_id,
        declaration,
        build,
        &artifact.digest,
        &host,
    )?;
    let lock_current = current_lock.lock_digest == observed.lock_digest;
    let mut replacements = Vec::new();
    if let Some(replacement) = Replacement::new(
        KeepTarget::Component,
        &component_path,
        component_bytes,
        artifact.bytes.clone(),
    )? {
        replacements.push(replacement);
    }
    if let Some(new_manifest) = new_manifest {
        if let Some(replacement) = Replacement::new(
            KeepTarget::Manifest,
            &manifest_path,
            manifest_bytes,
            new_manifest,
        )? {
            replacements.push(replacement);
        }
    }
    if let Some(update) = record_update {
        if update.expected_digest() != record_digest {
            return Err(declaration_invalid());
        }
        if let Some(replacement) = Replacement::new(
            KeepTarget::Record,
            &record_path,
            record_bytes,
            update.bytes().to_vec(),
        )? {
            replacements.push(replacement);
        }
    }
    Ok(PreparedKeep {
        workspace: workspace.to_path_buf(),
        module_id,
        artifact_digest: artifact.digest.clone(),
        candidate_manifest_digest: attempt
            .evidence()
            .stage_manifest_digest()
            .to_owned(),
        component_path,
        replacements,
        observed_lock: observed,
        observed_lock_bytes: lock_bytes,
        observed_lock_digest: lock_digest,
        current_lock,
        lock_current,
    })
}

/// Resolve and guard the declared module folder.
fn module_directory(
    workspace: &Path,
    declared: &str,
) -> Result<PathBuf, RecoveryRefusal> {
    let folder = workspace.join(declared);
    match std::fs::symlink_metadata(&folder) {
        Ok(metadata)
            if !is_link_or_reparse(&metadata) && metadata.is_dir() => {}
        _ => return Err(module_path_invalid()),
    }
    let canonical =
        std::fs::canonicalize(&folder).map_err(|_| module_path_invalid())?;
    if canonical != workspace && !is_within(&canonical, workspace) {
        return Err(module_path_invalid());
    }
    Ok(canonical)
}

/// Prepare the module manifest bytes with one new declared digest.
fn manifest_digest_update(
    manifest_bytes: &[u8],
    old_digest: &str,
    new_digest: &str,
) -> Result<Option<Vec<u8>>, RecoveryRefusal> {
    if old_digest == new_digest {
        return Ok(None);
    }
    let text = std::str::from_utf8(manifest_bytes)
        .map_err(|_| module_path_invalid())?;
    let mut document: toml::Table =
        toml::from_str(text).map_err(|_| module_path_invalid())?;
    let stored = document
        .get("digest")
        .and_then(toml::Value::as_str)
        .ok_or_else(module_path_invalid)?;
    if stored != old_digest {
        return Err(digest_mismatch());
    }
    document.insert(
        "digest".to_owned(),
        toml::Value::String(new_digest.to_owned()),
    );
    let bytes = toml::to_string(&toml::Value::Table(document))
        .map_err(|_| module_path_invalid())?
        .into_bytes();
    Ok(Some(bytes))
}

/// Prepare the workspace record's digest update and bind it to the read bytes.
fn prepared_record_update(
    workspace: &Path,
    module_id: &str,
    artifact_digest: &str,
    observed_digest: &str,
) -> Result<Option<PreparedModuleRecordUpdate>, RecoveryRefusal> {
    let digest = format!("sha256:{artifact_digest}");
    let update = prepare_module_digest_update(workspace, module_id, &digest)
        .map_err(|_| declaration_invalid())?;
    if let Some(update) = &update {
        if update.expected_digest() != observed_digest {
            return Err(declaration_invalid());
        }
    }
    Ok(update)
}

/// Build the current lock from the observed lock's Host block and the
/// declaration's build identity.
fn next_lock(
    observed: &WorkspaceLock,
    module_id: &str,
    declaration: &ModuleDeclaration,
    build: &BuildDeclaration,
    artifact_digest: &str,
    host: &LockHostIdentity,
) -> Result<WorkspaceLock, RecoveryRefusal> {
    let mut modules: Vec<LockModuleIdentity> = observed
        .modules
        .iter()
        .filter(|identity| identity.id != module_id)
        .cloned()
        .collect();
    modules.push(LockModuleIdentity {
        id: module_id.to_owned(),
        path: declaration.path.clone(),
        digest: artifact_digest.to_owned(),
    });
    let mut builds: Vec<LockBuildIdentity> = observed
        .builds
        .iter()
        .filter(|identity| identity.module_id != module_id)
        .cloned()
        .collect();
    let mut identity = LockBuildIdentity::try_from(build)
        .map_err(|_| declaration_invalid())?;
    identity.module_id = module_id.to_owned();
    builds.push(identity);
    create_workspace_lock_v4(&modules, &builds, host)
        .map_err(|_| lock_invalid())
}

/// The outcome of the latest recorded attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewResult {
    /// Every step passed.
    Passed,
    /// The attempt recorded a failed step.
    Failed,
    /// The attempt did not fail and did not observe every step.
    Incomplete,
}

impl PreviewResult {
    /// The stable result token matching the recovery report's attempt results.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Incomplete => "incomplete",
        }
    }
}

/// The state of the latest recorded attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewAttempt {
    attempt: u32,
    result: PreviewResult,
}

impl PreviewAttempt {
    /// The latest attempt number.
    #[must_use]
    pub fn attempt(self) -> u32 {
        self.attempt
    }

    /// Whether the latest attempt is a complete pass.
    #[must_use]
    pub fn passed(self) -> bool {
        matches!(self.result, PreviewResult::Passed)
    }

    /// The stable result token: `passed`, `failed`, or `incomplete`.
    #[must_use]
    pub fn result(self) -> &'static str {
        self.result.as_str()
    }
}

/// The generated recovery report body and the attempt it describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewReport {
    described_attempt: u32,
    markdown: String,
}

impl PreviewReport {
    /// The attempt the report body describes (the first-failure attempt, or
    /// the last attempt when nothing failed).
    #[must_use]
    pub fn described_attempt(&self) -> u32 {
        self.described_attempt
    }

    /// The generated Markdown report body.
    #[must_use]
    pub fn markdown(&self) -> &str {
        &self.markdown
    }
}

/// Whether Keep's read-only checks accept one stage and workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepEligibility {
    /// Every shared pre-write check passed, so Keep would install.
    Eligible,
    /// The shared probe's typed refusal code.
    Refused(RecoveryRefusal),
}

impl KeepEligibility {
    /// Whether Keep would be eligible.
    #[must_use]
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }

    /// The typed refusal, when Keep is not eligible.
    #[must_use]
    pub fn refusal(&self) -> Option<RecoveryRefusal> {
        match self {
            Self::Eligible => None,
            Self::Refused(refusal) => Some(*refusal),
        }
    }
}

/// The read-only preview of one staged attempt before Keep.
///
/// Every field is a validated identifier, an observed digest, an attempt
/// number, a fixed token, or the guarded report body; no filesystem path is
/// carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPreview {
    attempts: Option<usize>,
    latest_attempt: Option<PreviewAttempt>,
    report: Option<PreviewReport>,
    report_files: Option<PreviewReportFiles>,
    candidate_manifest_digest: Option<String>,
    built_artifact_digest: Option<String>,
    keep_eligibility: KeepEligibility,
}

impl RecoveryPreview {
    /// How many attempts the stage ledger records, when it can be read.
    #[must_use]
    pub fn attempts(&self) -> Option<usize> {
        self.attempts
    }

    /// The latest recorded attempt and whether it passed.
    #[must_use]
    pub fn latest_attempt(&self) -> Option<PreviewAttempt> {
        self.latest_attempt
    }

    /// The generated report body and the attempt it describes, when the
    /// ledger could be read and rendered; otherwise absent.
    #[must_use]
    pub fn report(&self) -> Option<&PreviewReport> {
        self.report.as_ref()
    }

    /// Which generated report files are present under the stage root when the
    /// stage directory could itself be resolved; the generated report body is
    /// rendered from the ledger and never read from these files.
    #[must_use]
    pub fn report_files(&self) -> Option<PreviewReportFiles> {
        self.report_files
    }

    /// The candidate-side staged manifest digest, lowercase hexadecimal.
    #[must_use]
    pub fn candidate_manifest_digest(&self) -> Option<&str> {
        self.candidate_manifest_digest.as_deref()
    }

    /// The built artifact digest, lowercase hexadecimal.
    #[must_use]
    pub fn built_artifact_digest(&self) -> Option<&str> {
        self.built_artifact_digest.as_deref()
    }

    /// Whether Keep's shared read-only checks accept the stage.
    #[must_use]
    pub fn keep_eligibility(&self) -> KeepEligibility {
        self.keep_eligibility
    }
}

/// Build the read-only preview of one stage before Keep.
///
/// The eligibility is the exact result of [`probe_keep`], the same function
/// `keep` calls before writing. This function never writes, installs, runs
/// the candidate, or creates a checkpoint. A stage the probe refuses is still
/// previewed with its typed eligibility refusal and whatever facts remain
/// readable; the report body is absent when the ledger cannot be read or
/// rendered. The latest attempt is reported separately from the report body,
/// which describes the first-failure attempt when an earlier attempt failed.
/// A digest is absent when the stage bytes it describes cannot be observed;
/// a plan's recorded digest is never substituted for an unobserved artifact.
#[must_use]
pub fn preview_keep(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
) -> RecoveryPreview {
    let canonical_stage = canonical_directory(stage).ok();
    let (keep_eligibility, prepared_candidate, prepared_artifact) =
        match probe_keep(stage, workspace, repository) {
            Ok(prepared) => (
                KeepEligibility::Eligible,
                Some(prepared.candidate_manifest_digest.clone()),
                Some(prepared.artifact_digest.clone()),
            ),
            Err(refusal) => (KeepEligibility::Refused(refusal), None, None),
        };
    let ledger =
        canonical_stage.as_deref().map(|root| StageLedger::at(root).read());
    let report_files = canonical_stage.as_deref().map(observe_report_files);
    let (attempts, latest_attempt, report) = match ledger {
        Some(Ok(ledger)) => {
            let latest = ledger.records().last().expect(
                "a validated ledger holds at least one record by construction",
            );
            let result = if latest.failure().is_some() {
                PreviewResult::Failed
            } else if latest.is_complete_pass() {
                PreviewResult::Passed
            } else {
                PreviewResult::Incomplete
            };
            let latest_attempt =
                PreviewAttempt { attempt: latest.attempt(), result };
            let report =
                RecoveryReport::render(&ledger).ok().map(|rendered| {
                    PreviewReport {
                        described_attempt: ledger.report_attempt().attempt(),
                        markdown: rendered.markdown().to_owned(),
                    }
                });
            (Some(ledger.attempts()), Some(latest_attempt), report)
        }
        Some(Err(_)) | None => (None, None, None),
    };
    let candidate_manifest_digest = prepared_candidate.or_else(|| {
        canonical_stage.as_deref().and_then(|root| {
            published_side_digest(&root.join(CANDIDATE_SIDE)).ok()
        })
    });
    let built_artifact_digest = prepared_artifact.or_else(|| {
        canonical_stage.as_deref().and_then(|root| {
            staged_built_component(root)
                .ok()
                .map(|component| component.digest().to_owned())
        })
    });
    RecoveryPreview {
        attempts,
        latest_attempt,
        report,
        report_files,
        candidate_manifest_digest,
        built_artifact_digest,
        keep_eligibility,
    }
}

/// Preview one stage given as the user typed it against one workspace.
///
/// The stage argument is resolved with the same lexical rules and repository
/// containment guard the CLI uses, and eligibility still comes from
/// [`preview_keep`] alone. Nothing here writes, installs, or spawns a process.
#[must_use]
pub fn preview_stage_argument(
    workspace: &Path,
    stage: &str,
) -> RecoveryPreview {
    let stage_root = resolve_stage_argument(workspace, Path::new(stage));
    let repository = find_repository_root(&stage_root);
    preview_keep(&stage_root, workspace, repository.as_deref())
}

#[cfg(test)]
mod tests;
