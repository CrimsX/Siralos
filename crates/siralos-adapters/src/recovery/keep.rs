//! Keeping the exact verified artifact (item 5, slice S6).
//!
//! `siralos recovery keep --stage DIR` is the one action slice S5 left open:
//! install the artifact a complete passing attempt verified, into the module
//! path the workspace declaration names. The command refuses unless the staged
//! ledger ends in a complete pass, both generated report files exist, the
//! attempt plan is the passing attempt's plan, the built artifact still hashes
//! to the plan's recorded output digest and to the workspace declaration's
//! output digest, and the declared module digest agrees with its manifest.
//!
//! Every precondition is decided before a byte is written. The install then
//! stages the replacement component, module manifest, and workspace record
//! beside their targets, and commits them with the repository's atomic writer.
//! The lock is rewritten last through `crate::lockfile::rewrite_workspace_lock`,
//! which re-verifies the declared build against the now-installed bytes and
//! preserves the Host composition block. A failed commit, observer, or final
//! verification restores every replaced target from the exact bytes read
//! before the first replacement, so the previous component, manifest, record,
//! and lock stay byte-identical. Only a restoration failure reports
//! `RECOVERY_KEEP_ROLLBACK_FAILED`; the ordinary failure is a rolled-back
//! `RECOVERY_KEEP_INSTALL_FAILED`.
//!
//! This is an explicit operator command, like `siralos lock`, not a
//! model-facing tool: it grants no approval, checkpoint, or execution authority
//! and its only writes are the four targets above.
//!
//! Scope of the atomicity claim: it covers every failure this command handles,
//! including a failed replacement, a failed observer, and a final verification
//! failure. A process killed between two separate commits cannot be rolled back
//! by the next run (there is no cross-file journal); the coherence checks then
//! refuse with a typed code rather than guess which side to trust, so an
//! operator must reconcile the declaration, manifest, and lock.

use std::path::{Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockHostIdentity, LockModuleIdentity, WorkspaceLock,
    create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::attempt::AttemptPlan;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};

use crate::atomic::{StagedWrite, stage_atomic};
use crate::lockfile::{
    LockVerification, MAX_SIRALOS_LOCK_BYTES, load_workspace_lock,
    rewrite_workspace_lock, verify_workspace_lock,
};
use crate::module::manifest::{
    BuildDeclaration, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES,
    MAX_SIRALOS_TOML_BYTES, MODULE_MANIFEST_FILE_NAME, ModuleDeclaration,
    PreparedModuleRecordUpdate, load_manifest, load_module_declarations,
    prepare_module_digest_update,
};
use crate::recovery::ledger::{
    RECOVERY_REPORT_JSON_FILE, RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
};
use crate::recovery::plan::{bind_plan, plan_path, read_plan};
use crate::recovery::recipe::{
    MAX_BUILD_ARTIFACT_BYTES, staged_built_component,
};
use crate::recovery::stage::{canonical_directory, is_within};
use crate::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, is_link_or_reparse,
    read_complete_file_bounded,
};

/// One file the install may replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepTarget {
    /// The module component named by the module manifest.
    Component,
    /// The module manifest's declared component digest.
    Manifest,
    /// The workspace record's declared component digest.
    Record,
    /// The workspace lock's module and build identities.
    Lock,
}

impl KeepTarget {
    /// The stable token used for the staging file name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Manifest => "manifest",
            Self::Record => "record",
            Self::Lock => "lock",
        }
    }
}

/// Why one install observation failed.
///
/// The observer owns the decision; the install only needs the typed fact that
/// it failed, so the failure carries no message and no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepFault;

/// The seam one install is observed through.
///
/// The production implementation observes nothing. A test can fail the install
/// after every replacement is staged, or after one replacement is committed, to
/// prove that nothing partial survives.
pub trait KeepObserver {
    /// Called once after every replacement is staged and before the first
    /// commit. Returning an error fails the install with nothing replaced.
    ///
    /// # Errors
    ///
    /// The observer decides; the install maps any error to
    /// `RECOVERY_KEEP_INSTALL_FAILED` and restores every replaced target.
    fn after_staging(&mut self) -> Result<(), KeepFault> {
        Ok(())
    }

    /// Called after one target was replaced, in install order. Returning an
    /// error fails the install and restores every replaced target.
    ///
    /// # Errors
    ///
    /// The observer decides; the install maps any error to
    /// `RECOVERY_KEEP_INSTALL_FAILED` and restores every replaced target.
    fn after_commit(&mut self, _target: KeepTarget) -> Result<(), KeepFault> {
        Ok(())
    }
}

/// The production observer: nothing is observed and nothing fails.
#[derive(Debug, Clone, Copy, Default)]
pub struct SilentKeepObserver;

impl KeepObserver for SilentKeepObserver {}

/// What one successful keep invocation installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptArtifact {
    module_id: String,
    artifact_digest: String,
    already_current: bool,
    lock_current: bool,
}

impl KeptArtifact {
    /// The declared module id.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The verified artifact digest, lowercase hexadecimal.
    #[must_use]
    pub fn artifact_digest(&self) -> &str {
        &self.artifact_digest
    }

    /// Whether every target already held the verified bytes, so nothing was
    /// written.
    #[must_use]
    pub fn already_current(&self) -> bool {
        self.already_current
    }

    /// Whether the workspace lock verifies current after the command.
    #[must_use]
    pub fn lock_current(&self) -> bool {
        self.lock_current
    }
}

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

fn install_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepInstallFailed,
        "the install failed and every replaced target was restored",
    )
}

fn rollback_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::KeepRollbackFailed,
        "the install failed and a replaced target could not be restored",
    )
}

fn build_io() -> RecoveryRefusal {
    refusal(RefusalCode::BuildIo, "the built artifact could not be read")
}

/// Read one bounded regular file, refusing a link, a special file, an oversize
/// file, or an I/O failure as `None`.
fn read_bounded(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    match read_complete_file_bounded(path, max_bytes) {
        BoundedFileRead::Complete(bytes) => Some(bytes),
        BoundedFileRead::TooLarge
        | BoundedFileRead::NotReadable
        | BoundedFileRead::IoError(_) => None,
    }
}

/// Keep the exact artifact one complete passing attempt verified.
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
/// lock cannot describe the installed module, and the install refusals when a
/// replacement or its restoration fails.
pub fn keep(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
) -> Result<KeptArtifact, RecoveryRefusal> {
    keep_with_observer(stage, workspace, repository, &mut SilentKeepObserver)
}

/// Keep the exact verified artifact and observe the install boundaries.
///
/// This is `keep` with the one test seam the atomicity proof needs; the
/// production entry passes `SilentKeepObserver`.
///
/// # Errors
///
/// Returns every `keep` refusal.
pub fn keep_with_observer<O: KeepObserver>(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
    observer: &mut O,
) -> Result<KeptArtifact, RecoveryRefusal> {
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
    let plan = workspace_plan(&workspace, &attempt, &artifact)?;
    plan.install(observer)
}

/// Verify the staged ledger and the attempt plan against the stage.
fn verified_attempt(stage: &Path) -> Result<AttemptPlan, RecoveryRefusal> {
    let ledger = StageLedger::at(stage).read()?;
    let record = ledger.records().last().ok_or_else(incomplete)?;
    if !record.is_complete_pass() {
        return Err(incomplete());
    }
    for file in [RECOVERY_REPORT_MARKDOWN_FILE, RECOVERY_REPORT_JSON_FILE] {
        match std::fs::symlink_metadata(stage.join(file)) {
            Ok(metadata)
                if metadata.is_file()
                    && !metadata.file_type().is_symlink() => {}
            _ => return Err(report_missing()),
        }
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

/// One staged replacement: the exact old bytes and the exact new bytes.
struct Replacement {
    target: KeepTarget,
    directory: PathBuf,
    file_name: String,
    old_bytes: Vec<u8>,
    new_bytes: Vec<u8>,
}

impl Replacement {
    fn new(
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

    /// Restore this replacement's old bytes, requiring the new bytes still on
    /// disk (a compare-and-swap so a concurrent change is not overwritten).
    fn restore(&self) -> bool {
        let expected = sha256_hex(&self.new_bytes);
        match stage_atomic(
            &self.directory,
            &self.file_name,
            &format!("{MUTATION_TEMP_PREFIX}keep-{}", self.target.as_str()),
            &self.old_bytes,
            None,
        ) {
            Ok(staged) => staged.commit_if_digest(&expected).is_ok(),
            Err(_) => false,
        }
    }
}

/// Everything one keep install derived before touching the filesystem.
struct WorkspacePlan {
    workspace: PathBuf,
    module_id: String,
    artifact_digest: String,
    component_path: PathBuf,
    replacements: Vec<Replacement>,
    observed_lock: WorkspaceLock,
    observed_lock_bytes: Vec<u8>,
    observed_lock_digest: String,
    current_lock: WorkspaceLock,
    lock_current: bool,
}

impl WorkspacePlan {
    /// Whether every target already held the verified bytes.
    fn already_current(&self) -> bool {
        self.replacements.is_empty() && self.lock_current
    }

    /// Install the planned replacements, or restore everything on failure.
    fn install<O: KeepObserver>(
        mut self,
        observer: &mut O,
    ) -> Result<KeptArtifact, RecoveryRefusal> {
        let already_current = self.already_current();
        if !already_current {
            self.install_inner(observer)?;
        }
        Ok(KeptArtifact {
            module_id: self.module_id,
            artifact_digest: self.artifact_digest,
            already_current,
            lock_current: true,
        })
    }

    fn install_inner<O: KeepObserver>(
        &mut self,
        observer: &mut O,
    ) -> Result<(), RecoveryRefusal> {
        let mut staged: Vec<(Replacement, StagedWrite)> =
            Vec::with_capacity(self.replacements.len());
        for replacement in self.replacements.drain(..) {
            let write = stage_atomic(
                &replacement.directory,
                &replacement.file_name,
                &format!(
                    "{MUTATION_TEMP_PREFIX}keep-{}",
                    replacement.target.as_str()
                ),
                &replacement.new_bytes,
                None,
            );
            match write {
                Ok(write) => staged.push((replacement, write)),
                Err(_) => return Err(install_failed()),
            }
        }
        if observer.after_staging().is_err() {
            return Err(install_failed());
        }
        let mut committed: Vec<Replacement> = Vec::new();
        for (replacement, write) in staged {
            let expected = sha256_hex(&replacement.old_bytes);
            if write.commit_if_digest(&expected).is_err() {
                return Err(self.rollback(&committed, false));
            }
            let target = replacement.target;
            committed.push(replacement);
            if observer.after_commit(target).is_err() {
                return Err(self.rollback(&committed, false));
            }
        }
        if !read_bounded(&self.component_path, MAX_COMPONENT_BYTES)
            .is_some_and(|bytes| sha256_hex(&bytes) == self.artifact_digest)
        {
            return Err(self.rollback(&committed, false));
        }
        let mut lock_written = false;
        if !self.lock_current {
            let rewritten = rewrite_workspace_lock(
                &self.workspace,
                &self.observed_lock,
                &self.observed_lock_digest,
                &self.current_lock,
            );
            if rewritten.is_err() {
                return Err(self.rollback(&committed, false));
            }
            lock_written = true;
            if observer.after_commit(KeepTarget::Lock).is_err() {
                return Err(self.rollback(&committed, lock_written));
            }
        }
        if !matches!(
            verify_workspace_lock(&self.workspace, &self.current_lock),
            Ok(LockVerification::Current)
        ) {
            return Err(self.rollback(&committed, lock_written));
        }
        Ok(())
    }

    /// Restore every replaced target, newest first, then report the right code.
    fn rollback(
        &self,
        committed: &[Replacement],
        lock_written: bool,
    ) -> RecoveryRefusal {
        let mut restored = true;
        if lock_written {
            restored &= self.restore_lock();
        }
        for replacement in committed.iter().rev() {
            restored &= replacement.restore();
        }
        if restored { install_failed() } else { rollback_failed() }
    }

    /// Restore the exact lock bytes observed before the install.
    fn restore_lock(&self) -> bool {
        let Some(current) =
            crate::lockfile::render_workspace_lock(&self.current_lock).ok()
        else {
            return false;
        };
        let expected = sha256_hex(current.as_bytes());
        match stage_atomic(
            &self.workspace,
            "siralos.lock",
            &format!("{MUTATION_TEMP_PREFIX}keep-lock"),
            &self.observed_lock_bytes,
            None,
        ) {
            Ok(staged) => staged.commit_if_digest(&expected).is_ok(),
            Err(_) => false,
        }
    }
}

/// Derive the install plan from the verified artifact and the workspace.
fn workspace_plan(
    workspace: &Path,
    attempt: &AttemptPlan,
    artifact: &VerifiedArtifact,
) -> Result<WorkspacePlan, RecoveryRefusal> {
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
    Ok(WorkspacePlan {
        workspace: workspace.to_path_buf(),
        module_id,
        artifact_digest: artifact.digest.clone(),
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

#[cfg(test)]
mod tests;
