//! The child attempt protocol (item 5, slice S5).
//!
//! The child receives one plan document and runs the four steps in order:
//! verify the known-good artifact from its stored inputs, build the staged
//! candidate with the declared recipe, run the candidate's own tests, and
//! launch the built candidate once. It appends one ledger snapshot per
//! completed step before the next step starts, stops at the first failure, and
//! writes the report at the end from the validated ledger. A killed child
//! therefore leaves its first failure on disk, and a report is always derived
//! from records, never from the child's memory of a run.
//!
//! The child has no authority of its own: the plan carries the attempt number
//! and bound, the stage-relative paths, the digests, the recipe identity, and
//! the two attempt-scoped module approvals. No conversation, provider route,
//! credential, parent approval ledger, or configuration path reaches it.

use std::path::Path;
use std::time::{Duration, Instant};

use siralos_core::recovery::attempt::AttemptPlan;
use siralos_core::recovery::ledger::{StepObservation, ValidatedLedger};
use siralos_core::recovery::report::RecoveryReport;
use siralos_core::recovery::{
    ATTEMPT_TOTAL_TIMEOUT_MS, RecoveryCode, RecoveryRefusal, RecoveryStep,
    RefusalCode,
};

use crate::recovery::launch::launch_within;
use crate::recovery::ledger::StageLedger;
use crate::recovery::plan::{bind_plan, read_plan};
use crate::recovery::recipe::{build_staged_within, test_staged_within};
use crate::recovery::verify::{VerifyRequest, verify_within};

/// The wall-clock deadline one child attempt enforces on itself.
///
/// The deadline is absolute so the child can bound the remaining budget of
/// each supervised step process, not merely restart one timeout per spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepDeadline {
    at: Instant,
}

impl StepDeadline {
    /// A deadline `timeout_ms` from now.
    #[must_use]
    pub fn after_ms(timeout_ms: u64) -> Self {
        let now = Instant::now();
        let at = now
            .checked_add(Duration::from_millis(timeout_ms))
            .unwrap_or(now + Duration::from_secs(31_536_000));
        Self { at }
    }

    /// Whether the total budget is spent.
    #[must_use]
    pub fn expired(self) -> bool {
        Instant::now() >= self.at
    }

    /// The remaining budget; zero once the deadline passed.
    #[must_use]
    pub fn remaining(self) -> Duration {
        self.at.saturating_duration_since(Instant::now())
    }

    /// The absolute instant, for the supervised step helpers.
    #[must_use]
    pub fn instant(self) -> Instant {
        self.at
    }
}

/// The one seam the child protocol runs its four steps through.
///
/// The production runner calls the slices this repository already shipped; a
/// test can observe the protocol (snapshot per step, stop at the first
/// failure, report at the end) without a compiler or a built component.
/// The deadline is the child's own remaining total wall-clock budget: the
/// production runner checks it inside every step: activation and verification
/// and launch calls receive the deadline, and the supervised build and test
/// process timeouts can never outlive it.
pub trait AttemptStepRunner {
    /// Run one step and report its typed refusal on failure.
    fn run(
        &mut self,
        step: RecoveryStep,
        plan: &AttemptPlan,
        stage: &Path,
        deadline: StepDeadline,
    ) -> Result<(), RecoveryRefusal>;
}

/// The production runner: the shipped verification, recipe, test, and launch.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProductRunner;

impl AttemptStepRunner for ProductRunner {
    fn run(
        &mut self,
        step: RecoveryStep,
        plan: &AttemptPlan,
        stage: &Path,
        deadline: StepDeadline,
    ) -> Result<(), RecoveryRefusal> {
        match step {
            RecoveryStep::Verify => {
                let report = verify_within(
                    &VerifyRequest::new(stage, None, None),
                    Some(deadline.instant()),
                )?;
                if !plan.known_good_approval().matches(
                    report.module_id(),
                    report.module_abi(),
                    report.module_digest(),
                ) {
                    return Err(refusal(
                        RefusalCode::ComponentDigestMismatch,
                        "the verified known-good artifact is not the approved artifact",
                    ));
                }
                if report.fixture_digest() != plan.evidence().probe_digest() {
                    return Err(refusal(
                        RefusalCode::VerifyFixtureInvalid,
                        "the verified fixture is not the pinned input",
                    ));
                }
                Ok(())
            }
            RecoveryStep::Build => {
                let built = build_staged_within(
                    stage,
                    None,
                    Some(deadline.instant()),
                )?;
                if built.output_digest() != plan.build().output_digest() {
                    return Err(refusal(
                        RefusalCode::BuildOutputDrift,
                        "the built output is not the approved output",
                    ));
                }
                Ok(())
            }
            RecoveryStep::Test => {
                test_staged_within(stage, None, Some(deadline.instant()))
            }
            RecoveryStep::Launch => {
                let launched = launch_within(
                    stage,
                    plan.attempt(),
                    plan.candidate_approval(),
                    plan.evidence().probe_digest(),
                    Some(deadline.instant()),
                )?;
                if launched.component_digest()
                    != plan.candidate_approval().digest()
                {
                    return Err(refusal(
                        RefusalCode::ComponentDigestMismatch,
                        "the launched component is not the approved component",
                    ));
                }
                Ok(())
            }
        }
    }
}

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

/// Map one step's typed refusal onto the ledger's closed failure vocabulary.
///
/// The ledger names coarse failure classes, not every infrastructure outcome
/// the adapters distinguish: a build that cannot start is still a failed
/// build step, and the report renders the step and the code the record states.
/// The mapping is explicit per step so a new step cannot inherit a default by
/// accident.
fn recovery_code(step: RecoveryStep, code: RefusalCode) -> RecoveryCode {
    match code {
        RefusalCode::RecoveryTimeout => RecoveryCode::RecoveryTimeout,
        RefusalCode::OutputCap => RecoveryCode::RecoveryOutputCap,
        RefusalCode::NoRecursion => RecoveryCode::RecoveryNoRecursion,
        RefusalCode::ComponentDigestMismatch => {
            RecoveryCode::ComponentDigestMismatch
        }
        RefusalCode::CandidateDeclaredInputMismatch => {
            RecoveryCode::CandidateDeclaredInputMismatch
        }
        RefusalCode::CandidateUndeclaredBuildFile => {
            RecoveryCode::CandidateUndeclaredBuildFile
        }
        RefusalCode::CandidateManifestMismatch => {
            RecoveryCode::CandidateManifestMismatch
        }
        RefusalCode::RecipeToolchainMismatch => {
            RecoveryCode::RecipeToolchainMismatch
        }
        RefusalCode::BuildOutputDrift => RecoveryCode::BuildOutputDrift,
        RefusalCode::BuildExitNonzero => RecoveryCode::BuildExitNonzero,
        RefusalCode::TestExitNonzero => RecoveryCode::TestExitNonzero,
        RefusalCode::CandidateToolCallFailed => {
            RecoveryCode::CandidateToolCallFailed
        }
        RefusalCode::CandidateActivationFailed => {
            RecoveryCode::CandidateActivationFailed
        }
        RefusalCode::AttemptLimit => RecoveryCode::RecoveryAttemptLimit,
        RefusalCode::NoNewEvidence => RecoveryCode::RecoveryNoNewEvidence,
        RefusalCode::KnownGoodRestoreFailed
        | RefusalCode::VerifyActivationFailed
        | RefusalCode::VerifyFixtureInvalid
        | RefusalCode::VerifyToolCallFailed
        | RefusalCode::StageDeclarationInvalid
        | RefusalCode::StageInsideRepository
        | RefusalCode::StagePathInvalid
        | RefusalCode::StageEntryInvalid
        | RefusalCode::StageIo
        | RefusalCode::StageBounds
        | RefusalCode::LedgerUnreadable
        | RefusalCode::LedgerAbsent
        | RefusalCode::LedgerEmpty
        | RefusalCode::AttemptPlanInvalid
        | RefusalCode::AttemptChildFailed
        | RefusalCode::AttemptPending
        | RefusalCode::AttemptStale => match step {
            RecoveryStep::Verify => RecoveryCode::KnownGoodRestoreFailed,
            RecoveryStep::Build => RecoveryCode::BuildExitNonzero,
            RecoveryStep::Test => RecoveryCode::TestExitNonzero,
            RecoveryStep::Launch => RecoveryCode::CandidateActivationFailed,
        },
        // Every remaining code belongs to a boundary a step call cannot
        // reach (ledger syntax, record shape, report rendering, staging), so
        // it falls into the step's own coarse class rather than inventing a
        // code the vocabulary does not have.
        RefusalCode::LedgerWriteFailed
        | RefusalCode::LedgerNotRegularFile
        | RefusalCode::LedgerTooLarge
        | RefusalCode::LedgerLineTooLong
        | RefusalCode::LedgerLineMalformed
        | RefusalCode::LedgerUnknownField
        | RefusalCode::LedgerMissingField
        | RefusalCode::LedgerFieldBounds
        | RefusalCode::LedgerRecordLimit
        | RefusalCode::LedgerDuplicateAttempt
        | RefusalCode::LedgerAttemptOutOfOrder
        | RefusalCode::LedgerAttemptNumbering
        | RefusalCode::LedgerStepOutOfOrder
        | RefusalCode::LedgerDuplicateStep
        | RefusalCode::LedgerStepAfterFailure
        | RefusalCode::LedgerEmptyAttempt
        | RefusalCode::LedgerPathNotRelative
        | RefusalCode::LedgerEnvironmentValue
        | RefusalCode::LedgerUnsafeReference
        | RefusalCode::StageCollision
        | RefusalCode::StageCaseCollision
        | RefusalCode::RecipeUnsupported
        | RefusalCode::BuildDirectoryExists
        | RefusalCode::BuildIo
        | RefusalCode::BuildArtifact
        | RefusalCode::KeepIncomplete
        | RefusalCode::KeepReportMissing
        | RefusalCode::KeepModulePathInvalid
        | RefusalCode::KeepLockInvalid
        | RefusalCode::KeepInstallFailed
        | RefusalCode::KeepRollbackFailed => match step {
            RecoveryStep::Verify => RecoveryCode::KnownGoodRestoreFailed,
            RecoveryStep::Build => RecoveryCode::BuildExitNonzero,
            RecoveryStep::Test => RecoveryCode::TestExitNonzero,
            RecoveryStep::Launch => RecoveryCode::CandidateActivationFailed,
        },
    }
}

/// What one child attempt did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildOutcome {
    attempt: u32,
    failure: Option<(RecoveryStep, RecoveryCode)>,
    observations: usize,
    ledger: ValidatedLedger,
}

impl ChildOutcome {
    /// The attempt number the child recorded.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The first failed step and its code, when the attempt failed.
    #[must_use]
    pub fn failure(&self) -> Option<(RecoveryStep, RecoveryCode)> {
        self.failure
    }

    /// How many step snapshots the child appended.
    #[must_use]
    pub fn observations(&self) -> usize {
        self.observations
    }

    /// The validated ledger after the child finished.
    #[must_use]
    pub fn ledger(&self) -> &ValidatedLedger {
        &self.ledger
    }
}

/// Write both report files from the current validated ledger.
fn write_report(stage: &Path) -> Result<ValidatedLedger, RecoveryRefusal> {
    let ledger = StageLedger::at(stage).read()?;
    let report = RecoveryReport::render(&ledger)?;
    StageLedger::at(stage).write_reports(report.markdown(), report.json())?;
    Ok(ledger)
}

/// Append one failed step record, write the report, and return that failure.
fn finish_failed(
    plan: &AttemptPlan,
    stage: &Path,
    ledger: &StageLedger,
    mut observations: Vec<StepObservation>,
    step: RecoveryStep,
    code: RecoveryCode,
) -> Result<ChildOutcome, RecoveryRefusal> {
    observations.push(StepObservation::failed(step, code));
    ledger.append_step(
        plan.attempt(),
        plan.evidence(),
        observations.clone(),
    )?;
    let validated = write_report(stage)?;
    Ok(ChildOutcome {
        attempt: plan.attempt(),
        failure: Some((step, code)),
        observations: observations.len(),
        ledger: validated,
    })
}

/// Run the child protocol for one plan document.
///
/// The plan is read and bound to the stage before the first step: the
/// candidate side, the known-good component, and the declared build are
/// re-derived from the stage and must be the plan's. Each completed step is
/// appended to the ledger before the next one starts; the first failure is
/// appended, the report is written, and the child returns that failure.
///
/// The attempt carries its own total wall-clock budget. It is checked before
/// each step, passed into every supervised step process as the remaining
/// time, and checked again when a step returns: a step that outlives the
/// budget is recorded as a failed RECOVERY_TIMEOUT step, never as a pass.
///
/// # Errors
///
/// Returns the plan refusal (RECOVERY_ATTEMPT_PLAN_INVALID,
/// RECOVERY_NO_RECURSION, RECOVERY_ATTEMPT_LIMIT), the stage-binding refusal
/// when the stage changed after the parent wrote the plan, and the ledger
/// refusal when a snapshot cannot be appended or the report cannot be written.
pub fn run_child(
    plan_path: &Path,
    steps: &mut dyn AttemptStepRunner,
) -> Result<ChildOutcome, RecoveryRefusal> {
    run_child_within(plan_path, steps, ATTEMPT_TOTAL_TIMEOUT_MS)
}

/// Run the child protocol with an explicit total wall-clock budget.
///
/// # Errors
///
/// Returns every refusal [run_child] returns.
pub fn run_child_within(
    plan_path: &Path,
    steps: &mut dyn AttemptStepRunner,
    total_timeout_ms: u64,
) -> Result<ChildOutcome, RecoveryRefusal> {
    let deadline = StepDeadline::after_ms(total_timeout_ms);
    let plan = read_plan(plan_path)?;
    let stage = plan_path.parent().ok_or_else(|| {
        refusal(
            RefusalCode::AttemptPlanInvalid,
            "the attempt plan has no parent stage directory",
        )
    })?;
    bind_plan(&plan, stage)?;
    let ledger = StageLedger::at(stage);
    let mut observations: Vec<StepObservation> = Vec::new();
    for step in RecoveryStep::ALL {
        if deadline.expired() {
            return finish_failed(
                &plan,
                stage,
                &ledger,
                observations,
                step,
                RecoveryCode::RecoveryTimeout,
            );
        }
        match steps.run(step, &plan, stage, deadline) {
            Ok(()) if !deadline.expired() => {
                observations.push(StepObservation::passed(step));
            }
            Ok(()) => {
                return finish_failed(
                    &plan,
                    stage,
                    &ledger,
                    observations,
                    step,
                    RecoveryCode::RecoveryTimeout,
                );
            }
            Err(error) => {
                let code = recovery_code(step, error.code());
                return finish_failed(
                    &plan,
                    stage,
                    &ledger,
                    observations,
                    step,
                    code,
                );
            }
        }
        ledger.append_step(
            plan.attempt(),
            plan.evidence(),
            observations.clone(),
        )?;
    }
    let validated = write_report(stage)?;
    Ok(ChildOutcome {
        attempt: plan.attempt(),
        failure: None,
        observations: observations.len(),
        ledger: validated,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use siralos_core::recovery::report::RecoveryReport;
    use siralos_core::recovery::{
        RecoveryCode, RecoveryRefusal, RecoveryStep, RefusalCode,
    };

    use super::{
        AttemptStepRunner, ProductRunner, StepDeadline, run_child,
        run_child_within,
    };
    use crate::recovery::ledger::{
        RECOVERY_LEDGER_FILE, RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
    };
    use crate::recovery::plan::{
        inspect_stage, plan_path, read_plan, write_plan,
    };
    use crate::recovery::test_stage::staged_outline;

    struct FakeRunner {
        failures: Vec<(RecoveryStep, RefusalCode)>,
        calls: Vec<RecoveryStep>,
    }

    impl FakeRunner {
        fn new(failures: Vec<(RecoveryStep, RefusalCode)>) -> Self {
            Self { failures, calls: Vec::new() }
        }
    }

    impl AttemptStepRunner for FakeRunner {
        fn run(
            &mut self,
            step: RecoveryStep,
            _plan: &siralos_core::recovery::attempt::AttemptPlan,
            _stage: &Path,
            _deadline: StepDeadline,
        ) -> Result<(), RecoveryRefusal> {
            self.calls.push(step);
            match self.failures.iter().find(|(failed, _)| *failed == step) {
                Some((_, code)) => {
                    Err(RecoveryRefusal::new(*code, "fixed synthetic failure"))
                }
                None => Ok(()),
            }
        }
    }

    struct WaitingRunner;

    impl AttemptStepRunner for WaitingRunner {
        fn run(
            &mut self,
            _step: RecoveryStep,
            _plan: &siralos_core::recovery::attempt::AttemptPlan,
            _stage: &Path,
            deadline: StepDeadline,
        ) -> Result<(), RecoveryRefusal> {
            while !deadline.expired() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        }
    }

    struct ReadingRunner {
        saw_verify: bool,
    }

    impl AttemptStepRunner for ReadingRunner {
        fn run(
            &mut self,
            step: RecoveryStep,
            _plan: &siralos_core::recovery::attempt::AttemptPlan,
            stage: &Path,
            _deadline: StepDeadline,
        ) -> Result<(), RecoveryRefusal> {
            if step == RecoveryStep::Build {
                let ledger =
                    StageLedger::at(stage).read().expect("mid-run ledger");
                assert_eq!(ledger.attempts(), 1);
                let report = RecoveryReport::render(&ledger)
                    .expect("mid-run report renders");
                let markdown = report.markdown();
                assert!(
                    markdown.contains("| verify | passed | - |"),
                    "{markdown}"
                );
                assert!(
                    markdown.contains("| build | unknown | - |"),
                    "{markdown}"
                );
                assert!(
                    markdown.contains("| test | unknown | - |"),
                    "{markdown}"
                );
                self.saw_verify = true;
            }
            Ok(())
        }
    }

    fn written_plan(stage: &Path) -> PathBuf {
        let facts = inspect_stage(stage, None).expect("inspected");
        let plan = facts.plan(1).expect("plan");
        write_plan(stage, &plan).expect("written");
        plan_path(stage)
    }

    fn cleanup(stage: &Path) {
        if let Some(base) = stage.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(base);
        }
    }

    fn ledger_lines(stage: &Path) -> usize {
        fs::read_to_string(stage.join(RECOVERY_LEDGER_FILE))
            .expect("ledger")
            .lines()
            .count()
    }

    #[test]
    fn a_full_pass_writes_four_records_and_a_report() {
        let stage = staged_outline("child-pass");
        let path = written_plan(&stage);
        let mut runner = FakeRunner::new(Vec::new());
        let outcome = run_child(&path, &mut runner).expect("child pass");
        assert_eq!(runner.calls, RecoveryStep::ALL.to_vec());
        assert_eq!(outcome.failure(), None);
        assert_eq!(outcome.observations(), 4);
        assert_eq!(ledger_lines(&stage), 4, "one record per completed step");
        assert!(
            outcome.ledger().records()[0].is_complete_pass(),
            "the decoded ledger holds one complete attempt"
        );
        let markdown =
            fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("report");
        for step in ["verify", "build", "test", "launch"] {
            assert!(
                markdown.contains(&format!("| {step} | passed | - |")),
                "{markdown}"
            );
        }
        cleanup(&stage);
    }

    #[test]
    fn the_production_runner_checks_the_deadline_inside_verify_and_launch() {
        let stage = staged_outline("child-deadline-steps");
        let path = written_plan(&stage);
        let plan = read_plan(&path).expect("plan");
        let mut runner = ProductRunner;
        let expired = StepDeadline::after_ms(0);
        for step in [RecoveryStep::Verify, RecoveryStep::Launch] {
            let error = runner
                .run(step, &plan, &stage, expired)
                .expect_err("the expired step refuses");
            assert_eq!(error.code(), RefusalCode::RecoveryTimeout);
        }
        cleanup(&stage);
    }

    #[test]
    fn a_build_failure_stops_the_attempt_and_the_report_keeps_unknown_steps() {
        let stage = staged_outline("child-fail");
        let path = written_plan(&stage);
        let mut runner = FakeRunner::new(vec![(
            RecoveryStep::Build,
            RefusalCode::BuildExitNonzero,
        )]);
        let outcome = run_child(&path, &mut runner).expect("recorded failure");
        assert_eq!(
            outcome.failure(),
            Some((RecoveryStep::Build, RecoveryCode::BuildExitNonzero))
        );
        assert_eq!(
            runner.calls,
            vec![RecoveryStep::Verify, RecoveryStep::Build]
        );
        assert_eq!(ledger_lines(&stage), 2, "verify and build only");
        let markdown =
            fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("report");
        assert!(markdown.contains("| verify | passed | - |"), "{markdown}");
        assert!(
            markdown.contains("| build | failed | BUILD_EXIT_NONZERO |"),
            "{markdown}"
        );
        assert!(markdown.contains("| test | unknown | - |"), "{markdown}");
        assert!(markdown.contains("| launch | unknown | - |"), "{markdown}");
        assert!(
            markdown.contains("First failure: attempt 1, step build"),
            "{markdown}"
        );
        // The report is rendered from the ledger, so removing everything the
        // failed build left behind cannot change one byte of it.
        let _ = fs::remove_dir_all(stage.join("source"));
        let ledger = StageLedger::at(&stage).read().expect("ledger");
        let rerendered = RecoveryReport::render(&ledger).expect("rendered");
        assert_eq!(rerendered.markdown(), markdown);
        cleanup(&stage);
    }

    #[test]
    fn a_child_plan_is_refused_as_recursion_before_any_step() {
        let stage = staged_outline("child-recursion");
        let path = written_plan(&stage);
        let text = fs::read_to_string(&path).expect("plan");
        let changed = text.replace("\"childDepth\":1", "\"childDepth\":2");
        assert_ne!(changed, text);
        fs::write(&path, changed).expect("child plan");
        let mut runner = FakeRunner::new(Vec::new());
        let refusal =
            run_child(&path, &mut runner).expect_err("recursion guard");
        assert_eq!(refusal.code(), RefusalCode::NoRecursion);
        assert_eq!(refusal.code_str(), "RECOVERY_NO_RECURSION");
        assert!(runner.calls.is_empty(), "no step ran");
        assert!(
            !stage.join(RECOVERY_LEDGER_FILE).exists(),
            "a refused child writes no ledger"
        );
        cleanup(&stage);
    }

    #[test]
    fn an_attempt_that_outlives_its_total_budget_records_a_timeout() {
        let stage = staged_outline("child-timeout");
        let path = written_plan(&stage);
        let mut runner = WaitingRunner;
        let outcome = run_child_within(&path, &mut runner, 100)
            .expect("recorded timeout");
        assert_eq!(
            outcome.failure(),
            Some((RecoveryStep::Verify, RecoveryCode::RecoveryTimeout))
        );
        assert_eq!(ledger_lines(&stage), 1);
        let markdown =
            fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("report");
        assert!(
            markdown.contains("| verify | failed | RECOVERY_TIMEOUT |"),
            "{markdown}"
        );
        assert!(markdown.contains("| build | unknown | - |"), "{markdown}");
        assert!(markdown.contains("| launch | unknown | - |"), "{markdown}");
        cleanup(&stage);
    }

    #[test]
    fn a_step_output_cap_is_recorded_as_a_typed_cap_not_a_pass() {
        let stage = staged_outline("child-cap");
        let path = written_plan(&stage);
        let mut runner = FakeRunner::new(vec![(
            RecoveryStep::Build,
            RefusalCode::OutputCap,
        )]);
        let outcome = run_child(&path, &mut runner).expect("recorded cap");
        assert_eq!(
            outcome.failure(),
            Some((RecoveryStep::Build, RecoveryCode::RecoveryOutputCap))
        );
        let markdown =
            fs::read_to_string(stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
                .expect("report");
        assert!(
            markdown.contains("| build | failed | RECOVERY_OUTPUT_CAP |"),
            "{markdown}"
        );
        assert!(markdown.contains("| test | unknown | - |"), "{markdown}");
        cleanup(&stage);
    }

    #[test]
    fn the_ledger_and_report_are_readable_while_the_child_runs() {
        let stage = staged_outline("child-midrun");
        let path = written_plan(&stage);
        let mut runner = ReadingRunner { saw_verify: false };
        let outcome = run_child(&path, &mut runner).expect("child pass");
        assert!(runner.saw_verify, "the build step observed the ledger");
        assert_eq!(outcome.failure(), None);
        cleanup(&stage);
    }
}
