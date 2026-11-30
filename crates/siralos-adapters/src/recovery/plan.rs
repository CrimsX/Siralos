//! The attempt plan file and the stage inspection that produces it (S5).
//!
//! The parent reads one published stage, derives the attempt's evidence, its
//! declared build identity, and its two attempt-scoped module approvals, and
//! writes the plan document under the stage. The child reads that document and
//! nothing else. Every path in the document is stage-relative, so the plan
//! itself is the only input the child needs.
//!
//! The stage is inspected, never modified: the candidate and known-good sides
//! are re-walked with the stage's own no-follow reader, the stored known-good
//! bytes are cross-checked with the reader slice S3 uses, and the declared
//! build identity is bound with the reader slice S4 uses. The one write in this
//! module is the plan file itself.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use siralos_core::composition::lock::LockBuildIdentity;
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::attempt::{
    ATTEMPT_PLAN_FILE, AttemptPlan, ModuleApproval, PlanBuild, PlanSides,
};
use siralos_core::recovery::ledger::{AttemptEvidence, DeclaredInput};
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};

use crate::module::manifest::{load_manifest, load_module_declarations};
use crate::recovery::recipe::check_declared_identity;
use crate::recovery::stage::{
    CANDIDATE_SIDE, KNOWN_GOOD_SIDE, SOURCE_SIDE, is_within,
    published_side_digest,
};
use crate::recovery::verify::{DEFAULT_FIXTURE_SOURCE, VERIFY_FIXTURE_PATH};
use crate::workspace::fs::is_link_or_reparse;

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn plan_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::AttemptPlanInvalid, detail)
}

fn stage_path_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StagePathInvalid, detail)
}

fn declaration_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StageDeclarationInvalid, detail)
}

/// The plan file path under one stage directory.
#[must_use]
pub fn plan_path(stage: &Path) -> PathBuf {
    stage.join(ATTEMPT_PLAN_FILE)
}

/// Every stage-derived fact one attempt plan is built from.
///
/// The evidence is computed once, so the parent's attempt-number pre-flight
/// and the plan the child executes compare the same five dimensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedAttemptFacts {
    sides: PlanSides,
    evidence: AttemptEvidence,
    build: PlanBuild,
    known_good: ModuleApproval,
    candidate: ModuleApproval,
}

impl StagedAttemptFacts {
    /// The evidence snapshot the attempt will record.
    #[must_use]
    pub fn evidence(&self) -> &AttemptEvidence {
        &self.evidence
    }

    /// Project these facts onto the plan for one attempt number.
    ///
    /// # Errors
    ///
    /// Returns every [AttemptPlan::new] refusal: a recursion depth other than
    /// the parent's, an attempt number outside the bound, or an inconsistent
    /// evidence and build declaration.
    pub fn plan(&self, attempt: u32) -> Result<AttemptPlan, RecoveryRefusal> {
        AttemptPlan::new(
            siralos_core::recovery::attempt::CHILD_DEPTH_PARENT,
            attempt,
            siralos_core::recovery::MAX_RECOVERY_ATTEMPTS,
            self.sides.clone(),
            self.evidence.clone(),
            self.build.clone(),
            self.known_good.clone(),
            self.candidate.clone(),
        )
    }
}

/// Resolve one directory without following a link.
fn resolve_directory(
    path: &Path,
    detail: &'static str,
) -> Result<PathBuf, RecoveryRefusal> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| stage_path_invalid(detail))?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(stage_path_invalid(detail));
    }
    fs::canonicalize(path).map_err(|_| stage_path_invalid(detail))
}

/// Inspect one published stage and derive everything the plan states.
///
/// The stage must be a plain directory outside the repository (when a
/// repository root is supplied), carry the candidate, source, and known-good
/// sides, and restore exactly one rust_outline module with a declared
/// cargo-vendored/1 build. The candidate side and the known-good component are
/// re-hashed from their bytes, not read from a manifest, so the evidence
/// describes the stage as it is now.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_PATH_INVALID for a missing or linked stage or side,
/// RECOVERY_STAGE_INSIDE_REPOSITORY when the stage sits in the repository,
/// RECOVERY_STAGE_DECLARATION_INVALID when the staged declaration is not one
/// declared build, every stored known-good refusal, and every recipe identity
/// refusal.
pub fn inspect_stage(
    stage: &Path,
    repository: Option<&Path>,
) -> Result<StagedAttemptFacts, RecoveryRefusal> {
    let stage = resolve_directory(stage, "the stage root is missing")?;
    if let Some(repository) = repository {
        let repository =
            resolve_directory(repository, "the repository root is missing")?;
        if is_within(&stage, &repository) {
            return Err(refusal(
                RefusalCode::StageInsideRepository,
                "the stage root is inside the repository",
            ));
        }
    }
    for side in [CANDIDATE_SIDE, SOURCE_SIDE, KNOWN_GOOD_SIDE] {
        resolve_directory(&stage.join(side), "a stage side is missing")?;
    }
    let known_good = stage.join(KNOWN_GOOD_SIDE);
    let loaded = load_module_declarations(&known_good).map_err(|_| {
        declaration_invalid("the staged declaration is invalid")
    })?;
    if !loaded.failures.is_empty() {
        return Err(declaration_invalid(
            "the staged declaration holds an invalid module entry",
        ));
    }
    let [declaration] = loaded.declarations.as_slice() else {
        return Err(declaration_invalid(
            "the staged declaration does not name exactly one module",
        ));
    };
    let build = declaration.build.as_ref().ok_or_else(|| {
        declaration_invalid("the staged module declares no build")
    })?;
    check_declared_identity(build)?;
    let identity = LockBuildIdentity::try_from(build)
        .map_err(|_| declaration_invalid("the declared build is invalid"))?;
    let source =
        crate::recovery::stage::read_known_good(&known_good, declaration)?;
    if source.abi != crate::module::RUST_OUTLINE_ABI {
        return Err(declaration_invalid(
            "the staged module does not declare the outline ABI",
        ));
    }
    if source.lock_schema_version != 4 {
        return Err(refusal(
            RefusalCode::KnownGoodRestoreFailed,
            "the staged known-good lock is not schema version 4",
        ));
    }
    // The module manifest is read for the same reason slice S3 reads it: the
    // launch approval names the manifest's ABI, not a declaration guess.
    load_manifest(&known_good, Path::new(&declaration.path)).map_err(
        |_| declaration_invalid("the staged module manifest is invalid"),
    )?;
    let inputs: Vec<DeclaredInput> = identity
        .inputs
        .iter()
        .map(|input| {
            DeclaredInput::new(
                &input.path,
                input.digest.strip_prefix("sha256:").unwrap_or(&input.digest),
            )
        })
        .collect::<Result<_, _>>()?;
    let candidate_digest = published_side_digest(&stage.join(CANDIDATE_SIDE))?;
    let probe_digest = sha256_hex(DEFAULT_FIXTURE_SOURCE.as_bytes());
    let evidence = AttemptEvidence::new(
        &candidate_digest,
        inputs.clone(),
        &identity.recipe,
        &source.component_digest,
        &probe_digest,
    )?;
    let build = PlanBuild::new(
        &identity.toolchain,
        &identity.target,
        inputs,
        &identity.output_path,
        &identity.output_digest,
    )?;
    let known_good = ModuleApproval::new(
        &declaration.id,
        &source.abi,
        &source.component_digest,
    )?;
    let candidate = ModuleApproval::new(
        &declaration.id,
        &source.abi,
        &identity.output_digest,
    )?;
    let sides = PlanSides::new(
        CANDIDATE_SIDE,
        SOURCE_SIDE,
        KNOWN_GOOD_SIDE,
        VERIFY_FIXTURE_PATH,
    )?;
    Ok(StagedAttemptFacts { sides, evidence, build, known_good, candidate })
}

/// Write the plan document under the stage directory.
///
/// The write is atomic (a unique sibling renamed over the target), so a reader
/// never sees a partial plan. The plan is the parent's whole hand-off, so a
/// write failure is reported and nothing is launched.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_IO when the stage is not a directory or the document
/// cannot be written.
pub fn write_plan(
    stage: &Path,
    plan: &AttemptPlan,
) -> Result<(), RecoveryRefusal> {
    let metadata = fs::symlink_metadata(stage).map_err(|_| {
        refusal(RefusalCode::StageIo, "the attempt plan could not be written")
    })?;
    if !metadata.is_dir() {
        return Err(stage_path_invalid("the stage root is not a directory"));
    }
    let document = plan.to_document();
    let staged = crate::atomic::stage_atomic(
        stage,
        ATTEMPT_PLAN_FILE,
        "attempt-plan",
        document.as_bytes(),
        Some(0o600),
    )
    .map_err(|_| {
        refusal(RefusalCode::StageIo, "the attempt plan could not be written")
    })?;
    staged.commit().map_err(|failure| match failure {
        crate::atomic::AtomicWriteFailure::TargetIsNotARegularFile {
            ..
        } => {
            stage_path_invalid("the attempt plan target is not a regular file")
        }
        _ => refusal(
            RefusalCode::StageIo,
            "the attempt plan could not be written",
        ),
    })
}

/// Read and validate the plan document at one path.
///
/// The file must be a bounded regular file; a link, a special file, an
/// oversized file, or an invalid document is refused with the attempt-plan
/// code. The caller resolves the stage as the plan file's parent directory.
///
/// # Errors
///
/// Returns RECOVERY_ATTEMPT_PLAN_INVALID for a missing or unreadable plan, a
/// link or non-regular target, an oversized document, or a document that is
/// not a valid plan; RECOVERY_NO_RECURSION for a child depth other than the
/// parent's; and RECOVERY_ATTEMPT_LIMIT for an attempt outside the bound.
pub fn read_plan(plan_path: &Path) -> Result<AttemptPlan, RecoveryRefusal> {
    let metadata = match fs::symlink_metadata(plan_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(plan_invalid("the attempt plan is missing"));
        }
        Err(_) => return Err(plan_invalid("the attempt plan is unreadable")),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(plan_invalid("the attempt plan is not a regular file"));
    }
    if metadata.len()
        > siralos_core::recovery::attempt::MAX_ATTEMPT_PLAN_BYTES as u64
    {
        return Err(plan_invalid("the attempt plan exceeds its byte bound"));
    }
    let bytes = fs::read(plan_path)
        .map_err(|_| plan_invalid("the attempt plan is unreadable"))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| plan_invalid("the attempt plan is not UTF-8"))?;
    AttemptPlan::parse(text)
}
/// Bind one plan to the stage it was written for.
///
/// The parent wrote the plan after inspecting the stage, and the child re-runs
/// that inspection before its first step: the candidate side, the stored
/// known-good component, the declared build, and both approvals must still be
/// the plan's, and the plan must name the fixed stage-relative fixture path.
/// A stage that changed between the two inspections is refused before any
/// step runs, so an attempt cannot record evidence the parent did not present.
///
/// # Errors
///
/// Returns every [inspect_stage] refusal,
/// RECOVERY_CANDIDATE_MANIFEST_MISMATCH when a re-derived stage fact is not
/// the plan's, and RECOVERY_ATTEMPT_PLAN_INVALID when the plan does not name
/// the fixed fixture path.
pub fn bind_plan(
    plan: &AttemptPlan,
    stage: &Path,
) -> Result<(), RecoveryRefusal> {
    if plan.sides().fixture() != VERIFY_FIXTURE_PATH {
        return Err(plan_invalid(
            "the plan does not name the fixed fixture path",
        ));
    }
    let facts = inspect_stage(stage, None)?;
    if facts.evidence() != plan.evidence() {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the stage evidence is not the evidence the plan recorded",
        ));
    }
    if facts.known_good != *plan.known_good_approval() {
        return Err(refusal(
            RefusalCode::ComponentDigestMismatch,
            "the known-good artifact is not the approved artifact",
        ));
    }
    if facts.candidate != *plan.candidate_approval() {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the candidate approval is not the plan's approval",
        ));
    }
    if facts.build != *plan.build() {
        return Err(refusal(
            RefusalCode::CandidateManifestMismatch,
            "the declared build is not the plan's build",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use siralos_core::identity::sha256_hex;
    use siralos_core::recovery::RefusalCode;
    use siralos_core::recovery::attempt::ATTEMPT_PLAN_FILE;

    use super::{bind_plan, inspect_stage, plan_path, read_plan, write_plan};
    use crate::recovery::stage::{CANDIDATE_SIDE, published_side_digest};
    use crate::recovery::test_stage::{
        COMPONENT_FILE, MODULE_PATH, staged_outline,
    };
    use crate::recovery::verify::DEFAULT_FIXTURE_SOURCE;

    fn cleanup(stage: &Path) {
        if let Some(base) = stage.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(base);
        }
    }

    #[test]
    fn the_inspected_stage_yields_the_plan_evidence_and_approvals() {
        let stage = staged_outline("inspect");
        let facts = inspect_stage(&stage, None).expect("inspected");
        assert_eq!(
            facts.evidence().stage_manifest_digest(),
            published_side_digest(&stage.join(CANDIDATE_SIDE))
                .expect("candidate digest")
        );
        assert_eq!(
            facts.evidence().probe_digest(),
            sha256_hex(DEFAULT_FIXTURE_SOURCE.as_bytes()),
            "the probe is the fixed fixture input"
        );
        assert_eq!(facts.evidence().recipe(), "cargo-vendored/1");
        let component = fs::read(
            stage.join("known-good").join(MODULE_PATH).join(COMPONENT_FILE),
        )
        .expect("staged component");
        assert_eq!(
            facts.known_good.digest(),
            sha256_hex(&component),
            "the known-good approval names the restored bytes"
        );
        assert_eq!(facts.candidate.digest(), "e".repeat(64));
        assert_eq!(
            facts.evidence().inputs().len(),
            2,
            "the two declared inputs are the evidence inputs"
        );
        cleanup(&stage);
    }

    #[test]
    fn a_plan_written_under_the_stage_round_trips() {
        let stage = staged_outline("plan");
        let facts = inspect_stage(&stage, None).expect("inspected");
        let plan = facts.plan(1).expect("plan");
        write_plan(&stage, &plan).expect("written");
        assert!(plan_path(&stage).ends_with(ATTEMPT_PLAN_FILE));
        let read = read_plan(&plan_path(&stage)).expect("read");
        assert_eq!(read, plan);
        bind_plan(&read, &stage).expect("bound");
        cleanup(&stage);
    }

    #[test]
    fn a_stage_that_changed_after_the_plan_is_refused_by_the_binding() {
        let stage = staged_outline("changed");
        let facts = inspect_stage(&stage, None).expect("inspected");
        let plan = facts.plan(1).expect("plan");
        let candidate = stage.join(CANDIDATE_SIDE).join(MODULE_PATH);
        fs::write(candidate.join("extra.txt"), b"changed after the plan")
            .expect("candidate edit");
        let refusal = bind_plan(&plan, &stage).expect_err("changed stage");
        assert_eq!(refusal.code(), RefusalCode::CandidateManifestMismatch);
        cleanup(&stage);
    }

    #[test]
    fn a_stage_inside_the_repository_is_refused() {
        let stage = staged_outline("inside");
        let repository = stage.parent().expect("stages").to_path_buf();
        let refusal = inspect_stage(&stage, Some(&repository))
            .expect_err("inside the repository");
        assert_eq!(refusal.code(), RefusalCode::StageInsideRepository);
        cleanup(&stage);
    }

    #[test]
    fn a_missing_plan_is_refused_with_the_plan_code() {
        let stage = staged_outline("missing-plan");
        let refusal = read_plan(&plan_path(&stage)).expect_err("absent");
        assert_eq!(refusal.code(), RefusalCode::AttemptPlanInvalid);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_PLAN_INVALID");
        cleanup(&stage);
    }
}
