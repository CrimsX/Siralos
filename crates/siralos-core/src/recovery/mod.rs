//! Bounded recovery for the child-build acceptance workflow (item 5, slice S1).
//!
//! The repository keeps the invariant that recovery uses existing authority,
//! is bounded, is observable, and is followed by verification
//! (`SECURITY.md` § Bounded recovery). This module supplies the parts of that
//! invariant the generated failure explorer was missing: a closed vocabulary
//! of steps and failure codes, a validated attempt ledger, the new-evidence
//! rule, the attempt bound, and a pure report renderer.
//!
//! Nothing here spawns, writes, stages, or reads the filesystem. The types are
//! vocabulary and validation only; the file discipline lives in
//! `siralos_adapters::recovery::ledger`, and the command lives in the CLI.
//! The renderer accepts only [`ledger::ValidatedLedger`], so a claim cannot be
//! rendered without a record that passed validation.

pub mod attempt;
pub mod ledger;
pub mod report;

use std::fmt;

/// Maximum records in one recovery ledger.
///
/// The bound is shared with the adapter reader so the line bound and the
/// record bound cannot drift apart.
pub const MAX_RECOVERY_RECORDS: usize = 64;

/// Maximum bytes of one encoded ledger line, excluding the newline.
pub const MAX_RECOVERY_LINE_BYTES: usize = 1024;

/// Maximum attempts in one recovery series.
///
/// Two repair attempts follow the first one; a fourth attempt is refused
/// with `RECOVERY_ATTEMPT_LIMIT`.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;

/// Maximum wall-clock budget of one recovery attempt in milliseconds.
///
/// The foreground parent bounds the child with this budget through the
/// shared supervisor, and a detached child bounds its own steps and
/// supervised step processes with the same budget because no parent
/// survives to supervise it.
pub const ATTEMPT_TOTAL_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// Maximum declared input digests in one evidence snapshot.
pub const MAX_RECOVERY_INPUTS: usize = 64;

/// Maximum declared input path bytes.
pub const MAX_RECOVERY_PATH_BYTES: usize = 256;

/// Maximum recipe identity bytes.
pub const MAX_RECOVERY_RECIPE_BYTES: usize = 128;

/// Byte length of one SHA-256 digest in lowercase hex.
pub const RECOVERY_DIGEST_BYTES: usize = 64;

/// The four child-build steps, in execution order.
///
/// The vocabulary is closed: the ledger parser refuses any other token, so a
/// step cannot arrive by spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecoveryStep {
    /// Verify the known-good artifact and the staged candidate.
    Verify,
    /// Build the staged candidate.
    Build,
    /// Run the candidate's tests.
    Test,
    /// Launch the candidate.
    Launch,
}

impl RecoveryStep {
    /// Every step, in execution order.
    pub const ALL: [Self; 4] =
        [Self::Verify, Self::Build, Self::Test, Self::Launch];

    /// The stable token written to the ledger and the report.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verify => "verify",
            Self::Build => "build",
            Self::Test => "test",
            Self::Launch => "launch",
        }
    }

    /// Parse one stored token; `None` for a token the vocabulary lacks.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "verify" => Some(Self::Verify),
            "build" => Some(Self::Build),
            "test" => Some(Self::Test),
            "launch" => Some(Self::Launch),
            _ => None,
        }
    }
}

impl fmt::Display for RecoveryStep {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The closed failure-code vocabulary of one recorded recovery step.
///
/// Codes are stable and machine-branchable. Recovery must never decide from
/// a message substring, so every recorded failure names exactly one of these.
///
/// A code is not bound to one step: a guard code can be recorded at any step,
/// and a verification code can surface at the step that observed it. The
/// report renders the step and the code the record states and never infers one
/// from the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryCode {
    /// The known-good artifact could not be restored.
    KnownGoodRestoreFailed,
    /// A stored component digest does not match the artifact.
    ComponentDigestMismatch,
    /// The candidate stage manifest is not the verified manifest.
    CandidateManifestMismatch,
    /// The candidate build read a file it never declared.
    CandidateUndeclaredBuildFile,
    /// A declared candidate input digest does not match its bytes.
    CandidateDeclaredInputMismatch,
    /// The recipe or toolchain is not the declared one.
    RecipeToolchainMismatch,
    /// The candidate build exited non-zero.
    BuildExitNonzero,
    /// The candidate build output digest drifted.
    BuildOutputDrift,
    /// The candidate test run exited non-zero.
    TestExitNonzero,
    /// The candidate could not be activated.
    CandidateActivationFailed,
    /// A candidate tool call failed.
    CandidateToolCallFailed,
    /// A repair attempt carries no new evidence.
    RecoveryNoNewEvidence,
    /// The attempt bound of the series is reached.
    RecoveryAttemptLimit,
    /// Recovery would recurse into itself.
    RecoveryNoRecursion,
    /// Recovery exceeded its time budget.
    RecoveryTimeout,
    /// Recovery exceeded its output bound.
    RecoveryOutputCap,
    /// Recovery was cancelled.
    RecoveryCancelled,
}

impl RecoveryCode {
    /// Every code in the closed vocabulary, in declaration order.
    pub const ALL: [Self; 17] = [
        Self::KnownGoodRestoreFailed,
        Self::ComponentDigestMismatch,
        Self::CandidateManifestMismatch,
        Self::CandidateUndeclaredBuildFile,
        Self::CandidateDeclaredInputMismatch,
        Self::RecipeToolchainMismatch,
        Self::BuildExitNonzero,
        Self::BuildOutputDrift,
        Self::TestExitNonzero,
        Self::CandidateActivationFailed,
        Self::CandidateToolCallFailed,
        Self::RecoveryNoNewEvidence,
        Self::RecoveryAttemptLimit,
        Self::RecoveryNoRecursion,
        Self::RecoveryTimeout,
        Self::RecoveryOutputCap,
        Self::RecoveryCancelled,
    ];

    /// The stable token written to the ledger and the report.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KnownGoodRestoreFailed => "KNOWN_GOOD_RESTORE_FAILED",
            Self::ComponentDigestMismatch => "COMPONENT_DIGEST_MISMATCH",
            Self::CandidateManifestMismatch => "CANDIDATE_MANIFEST_MISMATCH",
            Self::CandidateUndeclaredBuildFile => {
                "CANDIDATE_UNDECLARED_BUILD_FILE"
            }
            Self::CandidateDeclaredInputMismatch => {
                "CANDIDATE_DECLARED_INPUT_MISMATCH"
            }
            Self::RecipeToolchainMismatch => "RECIPE_TOOLCHAIN_MISMATCH",
            Self::BuildExitNonzero => "BUILD_EXIT_NONZERO",
            Self::BuildOutputDrift => "BUILD_OUTPUT_DRIFT",
            Self::TestExitNonzero => "TEST_EXIT_NONZERO",
            Self::CandidateActivationFailed => "CANDIDATE_ACTIVATION_FAILED",
            Self::CandidateToolCallFailed => "CANDIDATE_TOOL_CALL_FAILED",
            Self::RecoveryNoNewEvidence => "RECOVERY_NO_NEW_EVIDENCE",
            Self::RecoveryAttemptLimit => "RECOVERY_ATTEMPT_LIMIT",
            Self::RecoveryNoRecursion => "RECOVERY_NO_RECURSION",
            Self::RecoveryTimeout => "RECOVERY_TIMEOUT",
            Self::RecoveryOutputCap => "RECOVERY_OUTPUT_CAP",
            Self::RecoveryCancelled => "RECOVERY_CANCELLED",
        }
    }

    /// Parse one stored token; `None` for a token the vocabulary lacks.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == token)
    }
}

impl fmt::Display for RecoveryCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The closed refusal vocabulary of the recovery boundary.
///
/// A refusal is not a recorded failure: it names why a ledger, a record, a
/// report request, a stage request, a staged-known-good verification, or an
/// attempt plan was rejected. The list spans seven boundaries: ledger and
/// report codes, the recovery-level guard tokens the record vocabulary also
/// defines, the slice-S2 staging and known-good codes, the slice-S3 verification
/// codes, the slice-S4 build-recipe codes, the slice-S5 attempt-plan and child
/// codes (including the per-stage pending and stale attempt markers), and the
/// slice-S6 keep preconditions and install codes. A refusal
/// detail is fixed text and never carries a path, an environment value, or an
/// operating-system error message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    /// The ledger holds no records.
    LedgerEmpty,
    /// No ledger file exists under the stage directory.
    LedgerAbsent,
    /// The ledger file could not be read.
    LedgerUnreadable,
    /// A recovery report file could not be written.
    LedgerWriteFailed,
    /// The ledger, the stage directory, or a report target is not a regular
    /// file or directory of the required kind.
    LedgerNotRegularFile,
    /// The ledger file exceeds its byte bound.
    LedgerTooLarge,
    /// One line exceeds the 1 KiB line bound.
    LedgerLineTooLong,
    /// One line is not a valid record.
    LedgerLineMalformed,
    /// One line carries a field the record vocabulary does not declare.
    LedgerUnknownField,
    /// One line lacks a required field.
    LedgerMissingField,
    /// One field is outside its declared bound.
    LedgerFieldBounds,
    /// The ledger exceeds its record bound.
    LedgerRecordLimit,
    /// The same attempt number appears twice.
    LedgerDuplicateAttempt,
    /// Attempt numbers are not monotonic.
    LedgerAttemptOutOfOrder,
    /// Attempt numbers do not run 1, 2, 3 in order.
    LedgerAttemptNumbering,
    /// Observed steps do not follow the step vocabulary order.
    LedgerStepOutOfOrder,
    /// One step is observed twice in one attempt.
    LedgerDuplicateStep,
    /// A step was recorded after a failed step.
    LedgerStepAfterFailure,
    /// An attempt records no observed step.
    LedgerEmptyAttempt,
    /// A declared path is absolute, drive-prefixed, traversing, or not a
    /// plain forward-slash stage-relative path.
    LedgerPathNotRelative,
    /// A field carries an environment reference.
    LedgerEnvironmentValue,
    /// Rendered text would carry a path or environment reference.
    LedgerUnsafeReference,
    /// A repair attempt carries no new evidence.
    NoNewEvidence,
    /// The attempt bound of the series is reached.
    AttemptLimit,
    /// A rendered report would exceed its byte bound.
    OutputCap,
    /// The workspace declaration could not be read, is invalid, or names no
    /// such module.
    StageDeclarationInvalid,
    /// A stage root would sit inside the repository, the workspace, or the
    /// known-good module tree.
    StageInsideRepository,
    /// A stage root already exists, or the two sides of one stage collide.
    StageCollision,
    /// A declared module source path is missing, absolute, or escapes the
    /// workspace.
    StagePathInvalid,
    /// A staged entry is a symlink, a junction, or not a regular file.
    StageEntryInvalid,
    /// Two staged or declared paths differ only by case.
    StageCaseCollision,
    /// A stage would exceed its file, path, per-file, or total byte bound.
    StageBounds,
    /// A stage directory could not be created, written, or published.
    StageIo,
    /// The known-good component, manifest, declaration, or lock could not be
    /// restored from its stored bytes.
    KnownGoodRestoreFailed,
    /// The component bytes disagree with the module manifest, the
    /// declaration, or the lock.
    ComponentDigestMismatch,
    /// The staged crate source carries a build-affecting file the
    /// declaration does not name.
    CandidateUndeclaredBuildFile,
    /// A declared build input is missing from the staged crate source or
    /// hashes to a different digest.
    CandidateDeclaredInputMismatch,
    /// A re-hashed staged side (the candidate or the crate source) is not the
    /// side that was copied.
    CandidateManifestMismatch,
    /// The declared build recipe is not the one this product implements.
    RecipeUnsupported,
    /// The declared or observed toolchain, target, or compiler does not
    /// match the recipe's pinned build identity.
    RecipeToolchainMismatch,
    /// A recipe-owned build directory already exists under the staged crate
    /// source.
    BuildDirectoryExists,
    /// A build input, build directory, or built artifact could not be read,
    /// created, or hashed.
    BuildIo,
    /// The staged crate source build exited non-zero.
    BuildExitNonzero,
    /// The staged candidate test run exited non-zero.
    TestExitNonzero,
    /// The staged crate source build exceeded its wall-clock budget.
    RecoveryTimeout,
    /// The build produced no unique release artifact.
    BuildArtifact,
    /// The built output digest does not match the declared output digest.
    BuildOutputDrift,
    /// The verification fixture is missing, oversized, or not UTF-8.
    VerifyFixtureInvalid,
    /// The staged known-good artifact could not be authorized and activated.
    VerifyActivationFailed,
    /// The activated known-good artifact did not return a tool result.
    VerifyToolCallFailed,
    /// The built candidate could not be installed or activated.
    CandidateActivationFailed,
    /// The built candidate tool call did not return a result.
    CandidateToolCallFailed,
    /// The attempt plan document is absent, unreadable, or not a valid plan.
    AttemptPlanInvalid,
    /// The child attempt ended without recording a step of its attempt.
    AttemptChildFailed,
    /// One detached attempt already owns the stage pending marker.
    AttemptPending,
    /// A pending marker outlived its child and was cleared.
    AttemptStale,
    /// Recovery would recurse into itself: a child plan spawned by a child.
    NoRecursion,
    /// The staged ledger does not end in a complete passing attempt, so there
    /// is no verified artifact to keep.
    KeepIncomplete,
    /// The generated report the passing attempt wrote is missing or is not a
    /// regular file.
    KeepReportMissing,
    /// The declared module path is missing, escapes the workspace, is a link or
    /// junction, or its manifest names no usable component.
    KeepModulePathInvalid,
    /// The workspace lock is absent, invalid, or cannot describe a current
    /// installed module.
    KeepLockInvalid,
    /// An install replacement failed and every replaced target was restored.
    KeepInstallFailed,
    /// An install replacement failed and restoring a replaced target failed, so
    /// the previous bytes are not guaranteed.
    KeepRollbackFailed,
}

impl RefusalCode {
    /// Every refusal code, in declaration order.
    pub const ALL: [Self; 63] = [
        Self::LedgerEmpty,
        Self::LedgerAbsent,
        Self::LedgerUnreadable,
        Self::LedgerWriteFailed,
        Self::LedgerNotRegularFile,
        Self::LedgerTooLarge,
        Self::LedgerLineTooLong,
        Self::LedgerLineMalformed,
        Self::LedgerUnknownField,
        Self::LedgerMissingField,
        Self::LedgerFieldBounds,
        Self::LedgerRecordLimit,
        Self::LedgerDuplicateAttempt,
        Self::LedgerAttemptOutOfOrder,
        Self::LedgerAttemptNumbering,
        Self::LedgerStepOutOfOrder,
        Self::LedgerDuplicateStep,
        Self::LedgerStepAfterFailure,
        Self::LedgerEmptyAttempt,
        Self::LedgerPathNotRelative,
        Self::LedgerEnvironmentValue,
        Self::LedgerUnsafeReference,
        Self::NoNewEvidence,
        Self::AttemptLimit,
        Self::OutputCap,
        Self::StageDeclarationInvalid,
        Self::StageInsideRepository,
        Self::StageCollision,
        Self::StagePathInvalid,
        Self::StageEntryInvalid,
        Self::StageCaseCollision,
        Self::StageBounds,
        Self::StageIo,
        Self::KnownGoodRestoreFailed,
        Self::ComponentDigestMismatch,
        Self::CandidateUndeclaredBuildFile,
        Self::CandidateDeclaredInputMismatch,
        Self::CandidateManifestMismatch,
        Self::RecipeUnsupported,
        Self::RecipeToolchainMismatch,
        Self::BuildDirectoryExists,
        Self::BuildIo,
        Self::BuildExitNonzero,
        Self::TestExitNonzero,
        Self::RecoveryTimeout,
        Self::BuildArtifact,
        Self::BuildOutputDrift,
        Self::VerifyFixtureInvalid,
        Self::VerifyActivationFailed,
        Self::VerifyToolCallFailed,
        Self::CandidateActivationFailed,
        Self::CandidateToolCallFailed,
        Self::AttemptPlanInvalid,
        Self::AttemptChildFailed,
        Self::AttemptPending,
        Self::AttemptStale,
        Self::NoRecursion,
        Self::KeepIncomplete,
        Self::KeepReportMissing,
        Self::KeepModulePathInvalid,
        Self::KeepLockInvalid,
        Self::KeepInstallFailed,
        Self::KeepRollbackFailed,
    ];

    /// The stable machine-readable token of this refusal.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LedgerEmpty => "LEDGER_EMPTY",
            Self::LedgerAbsent => "LEDGER_ABSENT",
            Self::LedgerUnreadable => "LEDGER_UNREADABLE",
            Self::LedgerWriteFailed => "LEDGER_WRITE_FAILED",
            Self::LedgerNotRegularFile => "LEDGER_NOT_REGULAR_FILE",
            Self::LedgerTooLarge => "LEDGER_TOO_LARGE",
            Self::LedgerLineTooLong => "LEDGER_LINE_TOO_LONG",
            Self::LedgerLineMalformed => "LEDGER_LINE_MALFORMED",
            Self::LedgerUnknownField => "LEDGER_UNKNOWN_FIELD",
            Self::LedgerMissingField => "LEDGER_MISSING_FIELD",
            Self::LedgerFieldBounds => "LEDGER_FIELD_BOUNDS",
            Self::LedgerRecordLimit => "LEDGER_RECORD_LIMIT",
            Self::LedgerDuplicateAttempt => "LEDGER_DUPLICATE_ATTEMPT",
            Self::LedgerAttemptOutOfOrder => "LEDGER_ATTEMPT_OUT_OF_ORDER",
            Self::LedgerAttemptNumbering => "LEDGER_ATTEMPT_NUMBERING",
            Self::LedgerStepOutOfOrder => "LEDGER_STEP_OUT_OF_ORDER",
            Self::LedgerDuplicateStep => "LEDGER_DUPLICATE_STEP",
            Self::LedgerStepAfterFailure => "LEDGER_STEP_AFTER_FAILURE",
            Self::LedgerEmptyAttempt => "LEDGER_EMPTY_ATTEMPT",
            Self::LedgerPathNotRelative => "LEDGER_PATH_NOT_RELATIVE",
            Self::LedgerEnvironmentValue => "LEDGER_ENVIRONMENT_VALUE",
            Self::LedgerUnsafeReference => "LEDGER_UNSAFE_REFERENCE",
            Self::NoNewEvidence => "RECOVERY_NO_NEW_EVIDENCE",
            Self::AttemptLimit => "RECOVERY_ATTEMPT_LIMIT",
            Self::OutputCap => "RECOVERY_OUTPUT_CAP",
            Self::StageDeclarationInvalid => {
                "RECOVERY_STAGE_DECLARATION_INVALID"
            }
            Self::StageInsideRepository => "RECOVERY_STAGE_INSIDE_REPOSITORY",
            Self::StageCollision => "RECOVERY_STAGE_COLLISION",
            Self::StagePathInvalid => "RECOVERY_STAGE_PATH_INVALID",
            Self::StageEntryInvalid => "RECOVERY_STAGE_ENTRY_INVALID",
            Self::StageCaseCollision => "RECOVERY_STAGE_CASE_COLLISION",
            Self::StageBounds => "RECOVERY_STAGE_BOUNDS",
            Self::StageIo => "RECOVERY_STAGE_IO",
            Self::KnownGoodRestoreFailed => "KNOWN_GOOD_RESTORE_FAILED",
            Self::ComponentDigestMismatch => "COMPONENT_DIGEST_MISMATCH",
            Self::CandidateUndeclaredBuildFile => {
                "CANDIDATE_UNDECLARED_BUILD_FILE"
            }
            Self::CandidateDeclaredInputMismatch => {
                "CANDIDATE_DECLARED_INPUT_MISMATCH"
            }
            Self::CandidateManifestMismatch => "CANDIDATE_MANIFEST_MISMATCH",
            Self::RecipeUnsupported => "RECIPE_UNSUPPORTED",
            Self::RecipeToolchainMismatch => "RECIPE_TOOLCHAIN_MISMATCH",
            Self::BuildDirectoryExists => "BUILD_DIRECTORY_EXISTS",
            Self::BuildIo => "BUILD_IO",
            Self::BuildExitNonzero => "BUILD_EXIT_NONZERO",
            Self::TestExitNonzero => "TEST_EXIT_NONZERO",
            Self::RecoveryTimeout => "RECOVERY_TIMEOUT",
            Self::BuildArtifact => "BUILD_ARTIFACT_INVALID",
            Self::BuildOutputDrift => "BUILD_OUTPUT_DRIFT",
            Self::VerifyFixtureInvalid => "RECOVERY_VERIFY_FIXTURE_INVALID",
            Self::VerifyActivationFailed => {
                "RECOVERY_VERIFY_ACTIVATION_FAILED"
            }
            Self::VerifyToolCallFailed => "RECOVERY_VERIFY_TOOL_CALL_FAILED",
            Self::CandidateActivationFailed => "CANDIDATE_ACTIVATION_FAILED",
            Self::CandidateToolCallFailed => "CANDIDATE_TOOL_CALL_FAILED",
            Self::AttemptPlanInvalid => "RECOVERY_ATTEMPT_PLAN_INVALID",
            Self::AttemptChildFailed => "RECOVERY_CHILD_FAILED",
            Self::AttemptPending => "RECOVERY_ATTEMPT_PENDING",
            Self::AttemptStale => "RECOVERY_ATTEMPT_STALE",
            Self::NoRecursion => "RECOVERY_NO_RECURSION",
            Self::KeepIncomplete => "RECOVERY_KEEP_INCOMPLETE",
            Self::KeepReportMissing => "RECOVERY_KEEP_REPORT_MISSING",
            Self::KeepModulePathInvalid => "RECOVERY_KEEP_MODULE_PATH_INVALID",
            Self::KeepLockInvalid => "RECOVERY_KEEP_LOCK_INVALID",
            Self::KeepInstallFailed => "RECOVERY_KEEP_INSTALL_FAILED",
            Self::KeepRollbackFailed => "RECOVERY_KEEP_ROLLBACK_FAILED",
        }
    }
}

impl fmt::Display for RefusalCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A typed recovery refusal: a closed code plus fixed, path-free detail.
///
/// The detail is a constant phrase rather than a formatted message, so a
/// refusal can never echo a stage path, a workspace path, an environment
/// value, or an operating-system error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryRefusal {
    code: RefusalCode,
    detail: &'static str,
}

impl RecoveryRefusal {
    /// Build one refusal from a code and a fixed detail phrase.
    #[must_use]
    pub fn new(code: RefusalCode, detail: &'static str) -> Self {
        Self { code, detail }
    }

    /// The closed refusal code.
    #[must_use]
    pub fn code(&self) -> RefusalCode {
        self.code
    }

    /// The stable token of the refusal code.
    #[must_use]
    pub fn code_str(&self) -> &'static str {
        self.code.as_str()
    }

    /// The fixed, path-free detail phrase.
    #[must_use]
    pub fn detail(&self) -> &'static str {
        self.detail
    }
}

impl fmt::Display for RecoveryRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.code.as_str(), self.detail)
    }
}

impl std::error::Error for RecoveryRefusal {}

#[cfg(test)]
mod tests {
    use super::{
        MAX_RECOVERY_ATTEMPTS, RecoveryCode, RecoveryStep, RefusalCode,
    };

    #[test]
    fn step_tokens_are_stable_and_closed() {
        assert_eq!(RecoveryStep::ALL.len(), 4);
        for step in RecoveryStep::ALL {
            assert_eq!(RecoveryStep::parse(step.as_str()), Some(step));
        }
        for token in ["", "Build", "deploy", "verify "] {
            assert_eq!(RecoveryStep::parse(token), None, "{token:?}");
        }
        let tokens: Vec<&str> =
            RecoveryStep::ALL.iter().map(|step| step.as_str()).collect();
        assert_eq!(tokens, ["verify", "build", "test", "launch"]);
    }

    #[test]
    fn failure_codes_are_stable_and_distinct() {
        assert_eq!(RecoveryCode::ALL.len(), 17);
        let tokens: Vec<&str> =
            RecoveryCode::ALL.iter().map(|code| code.as_str()).collect();
        let mut sorted = tokens.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), tokens.len(), "every code token is distinct");
        for token in tokens {
            assert_eq!(
                RecoveryCode::parse(token).map(RecoveryCode::as_str),
                Some(token)
            );
        }
        assert_eq!(RecoveryCode::parse("BUILD_FAILED"), None);
        assert_eq!(
            RecoveryCode::BuildExitNonzero.as_str(),
            "BUILD_EXIT_NONZERO"
        );
    }

    #[test]
    fn refusal_codes_are_stable_and_distinct() {
        assert_eq!(RefusalCode::ALL.len(), 63);
        let tokens: Vec<&str> =
            RefusalCode::ALL.iter().map(|code| code.as_str()).collect();
        let mut sorted = tokens.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            tokens.len(),
            "every refusal token is distinct"
        );
        assert_eq!(
            RefusalCode::NoNewEvidence.as_str(),
            "RECOVERY_NO_NEW_EVIDENCE"
        );
        assert_eq!(
            RefusalCode::AttemptLimit.as_str(),
            "RECOVERY_ATTEMPT_LIMIT"
        );
        assert_eq!(
            RefusalCode::StageInsideRepository.as_str(),
            "RECOVERY_STAGE_INSIDE_REPOSITORY"
        );
        assert_eq!(
            RefusalCode::StageDeclarationInvalid.as_str(),
            "RECOVERY_STAGE_DECLARATION_INVALID"
        );
        assert_eq!(
            RefusalCode::CandidateDeclaredInputMismatch.as_str(),
            "CANDIDATE_DECLARED_INPUT_MISMATCH"
        );
        assert_eq!(
            RefusalCode::RecipeUnsupported.as_str(),
            "RECIPE_UNSUPPORTED"
        );
        assert_eq!(
            RefusalCode::RecipeToolchainMismatch.as_str(),
            "RECIPE_TOOLCHAIN_MISMATCH"
        );
        assert_eq!(
            RefusalCode::BuildDirectoryExists.as_str(),
            "BUILD_DIRECTORY_EXISTS"
        );
        assert_eq!(RefusalCode::BuildIo.as_str(), "BUILD_IO");
        assert_eq!(
            RefusalCode::BuildExitNonzero.as_str(),
            "BUILD_EXIT_NONZERO"
        );
        assert_eq!(RefusalCode::RecoveryTimeout.as_str(), "RECOVERY_TIMEOUT");
        assert_eq!(
            RefusalCode::BuildArtifact.as_str(),
            "BUILD_ARTIFACT_INVALID"
        );
        assert_eq!(
            RefusalCode::BuildOutputDrift.as_str(),
            "BUILD_OUTPUT_DRIFT"
        );
        assert_eq!(
            RefusalCode::VerifyFixtureInvalid.as_str(),
            "RECOVERY_VERIFY_FIXTURE_INVALID"
        );
        assert_eq!(
            RefusalCode::VerifyActivationFailed.as_str(),
            "RECOVERY_VERIFY_ACTIVATION_FAILED"
        );
        assert_eq!(
            RefusalCode::VerifyToolCallFailed.as_str(),
            "RECOVERY_VERIFY_TOOL_CALL_FAILED"
        );
        assert_eq!(
            RefusalCode::KeepIncomplete.as_str(),
            "RECOVERY_KEEP_INCOMPLETE"
        );
        assert_eq!(
            RefusalCode::KeepReportMissing.as_str(),
            "RECOVERY_KEEP_REPORT_MISSING"
        );
        assert_eq!(
            RefusalCode::KeepModulePathInvalid.as_str(),
            "RECOVERY_KEEP_MODULE_PATH_INVALID"
        );
        assert_eq!(
            RefusalCode::KeepLockInvalid.as_str(),
            "RECOVERY_KEEP_LOCK_INVALID"
        );
        assert_eq!(
            RefusalCode::KeepInstallFailed.as_str(),
            "RECOVERY_KEEP_INSTALL_FAILED"
        );
        assert_eq!(
            RefusalCode::KeepRollbackFailed.as_str(),
            "RECOVERY_KEEP_ROLLBACK_FAILED"
        );
        assert_eq!(
            RefusalCode::AttemptPending.as_str(),
            "RECOVERY_ATTEMPT_PENDING"
        );
        assert_eq!(
            RefusalCode::AttemptStale.as_str(),
            "RECOVERY_ATTEMPT_STALE"
        );
    }

    #[test]
    fn the_attempt_bound_is_the_planned_three() {
        assert_eq!(MAX_RECOVERY_ATTEMPTS, 3);
    }
}
