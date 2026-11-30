//! The parent-side recovery attempt (item 5, slice S5).
//!
//! `siralos recovery attempt --stage DIR` is the whole parent side: it
//! validates the published stage, reads the ledger to compute the attempt
//! number, applies the new-evidence and attempt-bound rules, writes the
//! stage-relative plan, launches the known-good binary as a child under the
//! shared supervisor, waits, and prints one bounded, path-free summary line.
//!
//! The parent keeps everything a conversation holds - the workspace, the
//! provider route, credentials, its own approval ledger, and the trusted
//! configuration path - to itself. The child receives an empty environment
//! except for the operating-system variables a toolchain launch needs, and one
//! argument pair: `--child --plan <file>`.
//!
//! The summary is derived from the ledger the child wrote, not from the child's
//! exit status: a step is `passed`, `failed` with its typed code, or `unknown`
//! when the attempt never reached it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use siralos_adapters::process::output_cap::{
    BoundedRun, SuperviseFault, supervise_child,
};
use siralos_adapters::recovery::child::{
    ChildOutcome, ProductRunner, run_child,
};
use siralos_adapters::recovery::ledger::StageLedger;
use siralos_adapters::recovery::plan::{
    bind_plan, inspect_stage, plan_path, write_plan,
};
use siralos_core::provider::CancellationToken;
use siralos_core::recovery::attempt::AttemptPlan;
use siralos_core::recovery::ledger::{
    StepObservation, StepStatus, ValidatedLedger,
};
use siralos_core::recovery::{
    MAX_RECOVERY_ATTEMPTS, RecoveryRefusal, RecoveryStep, RefusalCode,
};
use siralos_core::runtime::sandbox::SandboxLimits;

/// Maximum bytes of one printed attempt summary line.
pub const MAX_ATTEMPT_SUMMARY_BYTES: usize = 512;

/// Wall-clock budget of one child attempt.
pub const ATTEMPT_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// Retained stdout cap of one child attempt.
pub const ATTEMPT_STDOUT_MAX_BYTES: usize = 64 * 1024;

/// Retained stderr cap of one child attempt.
pub const ATTEMPT_STDERR_MAX_BYTES: usize = 64 * 1024;

/// The operating-system variables a child may inherit.
///
/// Everything else - a provider route, a credential, a Siralos configuration
/// path, a parent approval ledger - is dropped before the child starts. The
/// list is the minimum a `rustup`/`cargo` launch needs on Windows and POSIX.
const CHILD_ENVIRONMENT: [&str; 18] = [
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "TEMP",
    "TMP",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "USERNAME",
    "COMSPEC",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "LANG",
];

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

/// What one child process did, as the supervisor observed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildRun {
    /// The child's exit code; `None` when the supervisor killed it.
    pub status_code: Option<i32>,
    /// The wall clock expired first and the child was killed.
    pub timed_out: bool,
    /// A piped stream exceeded its cap and the child was killed.
    pub output_capped: bool,
    /// Cancellation won first and the child was killed.
    pub cancelled: bool,
}

/// The seam the parent launches one child through.
///
/// The production implementation spawns this executable; a test observes the
/// parent's plan, refusal, and summary behavior without a real child attempt.
pub trait ChildLauncher {
    /// Run one child attempt for the plan at `plan_path`.
    ///
    /// # Errors
    ///
    /// Returns a typed refusal when the child cannot be started or supervised.
    fn run(
        &mut self,
        plan_path: &Path,
        stage: &Path,
    ) -> Result<ChildRun, RecoveryRefusal>;
}

/// The production launcher: this executable, `--child --plan <file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessLauncher {
    program: PathBuf,
}

impl ProcessLauncher {
    /// Resolve the running executable as the known-good binary to spawn.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_CHILD_FAILED when the running executable cannot be
    /// resolved, because no child could then be started at all.
    pub fn current_exe() -> Result<Self, RecoveryRefusal> {
        let program = std::env::current_exe().map_err(|_| {
            refusal(
                RefusalCode::AttemptChildFailed,
                "the running executable could not be resolved",
            )
        })?;
        Ok(Self { program })
    }
}

/// The child environment: the allowlisted operating-system variables only.
fn child_environment() -> Vec<(String, String)> {
    let mut environment = Vec::new();
    for (name, value) in std::env::vars() {
        if CHILD_ENVIRONMENT
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&name))
        {
            environment.push((name, value));
        }
    }
    environment
}

fn attempt_limits() -> SandboxLimits {
    SandboxLimits {
        timeout_ms: ATTEMPT_TIMEOUT_MS,
        stdout_max_bytes: ATTEMPT_STDOUT_MAX_BYTES,
        stderr_max_bytes: ATTEMPT_STDERR_MAX_BYTES,
    }
}

impl ChildLauncher for ProcessLauncher {
    fn run(
        &mut self,
        plan_path: &Path,
        stage: &Path,
    ) -> Result<ChildRun, RecoveryRefusal> {
        let mut command = Command::new(&self.program);
        command
            .arg("--child")
            .arg("--plan")
            .arg(plan_path)
            .current_dir(stage)
            .env_clear()
            .envs(child_environment())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|_| {
            refusal(
                RefusalCode::AttemptChildFailed,
                "the child attempt could not be started",
            )
        })?;
        let run = supervise_child(
            &mut child,
            &attempt_limits(),
            CancellationToken::new().signal(),
        )
        .map_err(|fault| match fault {
            SuperviseFault::Pipes | SuperviseFault::Wait => refusal(
                RefusalCode::AttemptChildFailed,
                "the child attempt could not be supervised",
            ),
        })?;
        Ok(child_run(run))
    }
}

/// Project one supervised run onto its typed outcome.
fn child_run(run: BoundedRun) -> ChildRun {
    ChildRun {
        status_code: run.status_code,
        timed_out: run.timed_out,
        output_capped: run.stdout_truncated || run.stderr_truncated,
        cancelled: run.cancelled,
    }
}

/// One finished attempt as the ledger records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptSummary {
    attempt: u32,
    steps: Vec<Option<StepObservation>>,
    output_digest: Option<String>,
    complete: bool,
}

impl AttemptSummary {
    /// The attempt number this summary describes.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Whether every step passed.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.complete
    }

    /// Each step's observation, or `None` when the attempt never reached it.
    #[must_use]
    pub fn steps(&self) -> &[Option<StepObservation>] {
        &self.steps
    }

    /// The declared build output digest, when the build step passed.
    #[must_use]
    pub fn output_digest(&self) -> Option<&str> {
        self.output_digest.as_deref()
    }
}

/// Build the summary of one attempt from the validated ledger.
///
/// The ledger is the authority: an attempt that the ledger does not hold is
/// refused as RECOVERY_CHILD_FAILED, and a step the attempt never reached is
/// reported as unknown.
fn summarize(
    plan: &AttemptPlan,
    ledger: &ValidatedLedger,
) -> Result<AttemptSummary, RecoveryRefusal> {
    let record = ledger
        .records()
        .iter()
        .find(|record| record.attempt() == plan.attempt())
        .ok_or_else(|| {
            refusal(
                RefusalCode::AttemptChildFailed,
                "the child attempt recorded no step",
            )
        })?;
    let mut steps = Vec::with_capacity(RecoveryStep::ALL.len());
    for step in RecoveryStep::ALL {
        steps.push(
            record
                .observations()
                .iter()
                .find(|entry| entry.step() == step)
                .cloned(),
        );
    }
    let complete = steps.iter().all(|observation| {
        observation
            .as_ref()
            .is_some_and(|entry| entry.status() == StepStatus::Passed)
    });
    let build_passed = steps.iter().any(|observation| {
        observation.as_ref().is_some_and(|entry| {
            entry.step() == RecoveryStep::Build
                && entry.status() == StepStatus::Passed
        })
    });
    let output_digest =
        build_passed.then(|| plan.build().output_digest().to_owned());
    Ok(AttemptSummary {
        attempt: plan.attempt(),
        steps,
        output_digest,
        complete,
    })
}

/// Render the one bounded, path-free summary line.
///
/// The line names every step and its outcome, the typed code of a failed
/// step, and the output digest when the build passed. It carries identifiers,
/// digests, and fixed words only; no stage, workspace, or fixture path can
/// reach it.
#[must_use]
pub fn render_summary(summary: &AttemptSummary) -> String {
    let mut text = format!(
        "recovery attempt {}/{}: ",
        summary.attempt, MAX_RECOVERY_ATTEMPTS
    );
    for (index, step) in RecoveryStep::ALL.iter().enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        text.push_str(step.as_str());
        text.push(' ');
        match summary.steps.get(index).and_then(Option::as_ref) {
            Some(observation) => {
                text.push_str(observation.status().as_str());
                if let Some(code) = observation.code() {
                    text.push(' ');
                    text.push_str(code.as_str());
                }
            }
            None => text.push_str("unknown"),
        }
    }
    text.push_str("; output digest ");
    text.push_str(summary.output_digest.as_deref().unwrap_or("none"));
    text.push('\n');
    text
}

/// Run one `recovery attempt` invocation.
///
/// The stage is validated and inspected, the attempt number is computed from
/// the ledger under the new-evidence and attempt-bound rules, the plan is
/// written, the child is launched and supervised, and the ledger the child
/// wrote is printed as one bounded line. A refusal writes no plan and launches
/// no child.
///
/// # Errors
///
/// Returns every stage-inspection refusal, RECOVERY_NO_NEW_EVIDENCE and
/// RECOVERY_ATTEMPT_LIMIT from the pre-flight, the plan-write refusal,
/// RECOVERY_TIMEOUT when the supervisor's wall clock killed the child,
/// RECOVERY_OUTPUT_CAP when a stream exceeded its cap, RECOVERY_CHILD_FAILED
/// when the child recorded no step, every ledger refusal, and
/// RECOVERY_STAGE_IO when the summary cannot be written.
pub fn run_attempt(
    stage: &Path,
    repository: Option<&Path>,
    launcher: &mut dyn ChildLauncher,
    out: &mut dyn Write,
) -> Result<AttemptSummary, RecoveryRefusal> {
    let facts = inspect_stage(stage, repository)?;
    let series = match StageLedger::at(stage).read() {
        Ok(ledger) => ledger.into_series(),
        Err(error) if error.code() == RefusalCode::LedgerAbsent => {
            siralos_core::recovery::ledger::AttemptSeries::new()
        }
        Err(error) => return Err(error),
    };
    let attempt = series.begin(facts.evidence())?;
    let plan = facts.plan(attempt)?;
    let path = plan_path(stage);
    write_plan(stage, &plan)?;
    let run = launcher.run(&path, stage)?;
    if run.output_capped {
        return Err(refusal(
            RefusalCode::OutputCap,
            "the child attempt exceeded its output bound",
        ));
    }
    if run.timed_out {
        return Err(refusal(
            RefusalCode::RecoveryTimeout,
            "the child attempt exceeded its time budget",
        ));
    }
    if run.cancelled {
        return Err(refusal(
            RefusalCode::AttemptChildFailed,
            "the child attempt was cancelled",
        ));
    }
    let ledger = StageLedger::at(stage).read()?;
    let summary = summarize(&plan, &ledger)?;
    out.write_all(render_summary(&summary).as_bytes()).map_err(|_| {
        refusal(
            RefusalCode::StageIo,
            "the attempt summary could not be written to the output stream",
        )
    })?;
    Ok(summary)
}

/// Run the child entry for one plan document.
///
/// This is the whole `--child --plan` path: the plan is read, bound to its
/// stage, and executed with the production step runner. Nothing is printed on
/// success; a refusal is returned to the caller, which prints its typed code.
///
/// # Errors
///
/// Returns every [run_child] refusal: the plan, recursion, stage-binding,
/// ledger, and report refusals, plus the step refusal the child recorded and
/// stopped at.
pub fn run_attempt_child(
    plan_path: &Path,
) -> Result<ChildOutcome, RecoveryRefusal> {
    let mut runner = ProductRunner;
    run_child(plan_path, &mut runner)
}

/// Bind a plan to its stage for callers that only have the plan file.
///
/// The child entry already binds the plan it reads; this wrapper exists so the
/// binding can be exercised without running a step.
///
/// # Errors
///
/// Returns every [bind_plan] refusal.
pub fn bind_plan_at(plan_path: &Path) -> Result<AttemptPlan, RecoveryRefusal> {
    let plan = siralos_adapters::recovery::plan::read_plan(plan_path)?;
    let stage = plan_path.parent().ok_or_else(|| {
        refusal(
            RefusalCode::AttemptPlanInvalid,
            "the attempt plan has no parent stage directory",
        )
    })?;
    bind_plan(&plan, stage)?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use siralos_adapters::recovery::ledger::StageLedger;
    use siralos_adapters::recovery::plan::{
        inspect_stage, plan_path, read_plan, write_plan,
    };
    use siralos_core::composition::lock::{
        LockBuildIdentity, LockHostIdentity, LockModuleIdentity, LockRenderer,
        create_workspace_lock_v4,
    };
    use siralos_core::identity::sha256_hex;
    use siralos_core::recovery::ledger::{
        AttemptEvidence, DeclaredInput, StepObservation,
    };
    use siralos_core::recovery::report::RecoveryReport;
    use siralos_core::recovery::{
        MAX_RECOVERY_ATTEMPTS, RecoveryCode, RecoveryRefusal, RecoveryStep,
        RefusalCode,
    };

    use super::{
        AttemptSummary, ChildLauncher, ChildRun, MAX_ATTEMPT_SUMMARY_BYTES,
        render_summary, run_attempt,
    };
    use siralos_adapters::lockfile::render_workspace_lock;
    use siralos_adapters::module::RUST_OUTLINE_ABI;
    use siralos_adapters::recovery::stage::{StageRequest, stage};

    const MODULE_ID: &str = "rust-outline";
    const MODULE_PATH: &str = "plugins/rust-outline";
    const COMPONENT_FILE: &str = "rust-outline.component.wasm";

    fn scratch_unique() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture parent");
        }
        fs::write(path, bytes).expect("fixture file");
    }

    /// One synthetic published stage with a declared build.
    fn staged_outline(label: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "s5-cli-{label}-{}-{}",
            std::process::id(),
            scratch_unique()
        ));
        let _ = fs::remove_dir_all(&base);
        let workspace = base.join("ws");
        let source = base.join("crate");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        write_file(
            &source.join("Cargo.toml"),
            b"[package]\nname = \"demo\"\n",
        );
        write_file(
            &source.join("src/lib.rs"),
            b"pub fn answer() -> u32 { 42 }\n",
        );
        let component = b"synthetic outline component".to_vec();
        let component_digest = sha256_hex(&component);
        write_file(
            &workspace.join(MODULE_PATH).join(COMPONENT_FILE),
            &component,
        );
        write_file(
            &workspace.join(MODULE_PATH).join("module-manifest.toml"),
            format!(
                "id = \"{MODULE_ID}\"\ndigest = \"{component_digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
            )
            .as_bytes(),
        );
        let mut declaration = format!(
            "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{component_digest}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
        );
        for path in ["Cargo.toml", "src/lib.rs"] {
            let digest =
                sha256_hex(&fs::read(source.join(path)).expect("input"));
            declaration.push_str(&format!(
                "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
            ));
        }
        declaration.push_str(&format!(
            "]\noutput = {{ path = \"{MODULE_PATH}/outline.wasm\", digest = \"sha256:{}\" }}\n",
            "e".repeat(64)
        ));
        write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
        let identity = LockBuildIdentity {
            module_id: MODULE_ID.to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: ["Cargo.toml", "src/lib.rs"]
                .into_iter()
                .map(|path| siralos_core::composition::lock::LockBuildInput {
                    path: path.to_owned(),
                    digest: sha256_hex(
                        &fs::read(source.join(path)).expect("input"),
                    ),
                })
                .collect(),
            output_path: format!("{MODULE_PATH}/outline.wasm"),
            output_digest: "e".repeat(64),
        };
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: MODULE_ID.to_owned(),
                path: MODULE_PATH.to_owned(),
                digest: component_digest,
            }],
            &[identity],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("fixture lock");
        write_file(
            &workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
        );
        let stage_root = stages.join("s5");
        stage(
            &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
                .with_source(&source),
        )
        .expect("the synthetic stage publishes");
        stage_root
    }

    fn cleanup(stage: &Path) {
        if let Some(base) = stage.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(base);
        }
    }

    /// A launcher that records the steps a real child would record.
    struct FakeLauncher {
        fail_at: Option<(RecoveryStep, RecoveryCode)>,
        calls: usize,
    }

    impl FakeLauncher {
        fn new(fail_at: Option<(RecoveryStep, RecoveryCode)>) -> Self {
            Self { fail_at, calls: 0 }
        }
    }

    impl ChildLauncher for FakeLauncher {
        fn run(
            &mut self,
            plan_file: &Path,
            stage: &Path,
        ) -> Result<ChildRun, RecoveryRefusal> {
            self.calls += 1;
            let plan =
                read_plan(plan_file).expect("the parent wrote the plan");
            let ledger = StageLedger::at(stage);
            let mut observations: Vec<StepObservation> = Vec::new();
            let mut failed = false;
            for step in RecoveryStep::ALL {
                match self.fail_at {
                    Some((failed_step, code)) if failed_step == step => {
                        observations.push(StepObservation::failed(step, code));
                        ledger
                            .append_step(
                                plan.attempt(),
                                plan.evidence(),
                                observations.clone(),
                            )
                            .expect("snapshot");
                        failed = true;
                        break;
                    }
                    _ => {
                        observations.push(StepObservation::passed(step));
                        ledger
                            .append_step(
                                plan.attempt(),
                                plan.evidence(),
                                observations.clone(),
                            )
                            .expect("snapshot");
                    }
                }
            }
            Ok(ChildRun {
                status_code: Some(if failed { 1 } else { 0 }),
                timed_out: false,
                output_capped: false,
                cancelled: false,
            })
        }
    }

    fn evidence(probe: char) -> AttemptEvidence {
        AttemptEvidence::new(
            &"a".repeat(64),
            vec![
                DeclaredInput::new("src/lib.rs", &"b".repeat(64))
                    .expect("input"),
            ],
            "cargo-vendored/1",
            &"c".repeat(64),
            &probe.to_string().repeat(64),
        )
        .expect("evidence")
    }

    #[test]
    fn a_successful_attempt_prints_one_line_with_every_step() {
        let stage = staged_outline("pass");
        let mut launcher = FakeLauncher::new(None);
        let mut out = Vec::new();
        let summary = run_attempt(&stage, None, &mut launcher, &mut out)
            .expect("attempt");
        assert!(summary.complete());
        assert_eq!(launcher.calls, 1);
        assert!(plan_path(&stage).exists(), "the plan is written");
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(text.lines().count(), 1, "one bounded line: {text}");
        for step in ["verify", "build", "test", "launch"] {
            assert!(text.contains(&format!("{step} passed")), "{text}");
        }
        assert!(
            text.contains(&format!("output digest {}", "e".repeat(64))),
            "{text}"
        );
        assert!(text.len() <= MAX_ATTEMPT_SUMMARY_BYTES, "{text}");
        assert!(
            siralos_core::recovery::report::scan_unsafe_reference(&text)
                .is_none(),
            "{text}"
        );
        assert!(!text.contains(&stage.display().to_string()), "{text}");
        cleanup(&stage);
    }

    #[test]
    fn a_failed_build_prints_unknown_steps_and_no_output_digest() {
        let stage = staged_outline("fail");
        let mut launcher = FakeLauncher::new(Some((
            RecoveryStep::Build,
            RecoveryCode::BuildExitNonzero,
        )));
        let mut out = Vec::new();
        let summary = run_attempt(&stage, None, &mut launcher, &mut out)
            .expect("attempt");
        assert!(!summary.complete());
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("verify passed"), "{text}");
        assert!(text.contains("build failed BUILD_EXIT_NONZERO"), "{text}");
        assert!(text.contains("test unknown"), "{text}");
        assert!(text.contains("launch unknown"), "{text}");
        assert!(text.contains("output digest none"), "{text}");
        cleanup(&stage);
    }

    #[test]
    fn identical_evidence_is_refused_without_spending_budget() {
        let stage = staged_outline("same");
        let facts = inspect_stage(&stage, None).expect("inspected");
        StageLedger::at(&stage)
            .append(
                facts.evidence().clone(),
                vec![StepObservation::failed(
                    RecoveryStep::Verify,
                    RecoveryCode::KnownGoodRestoreFailed,
                )],
            )
            .expect("attempt 1");
        let mut launcher = FakeLauncher::new(None);
        let refusal =
            run_attempt(&stage, None, &mut launcher, &mut Vec::new())
                .expect_err("same evidence");
        assert_eq!(refusal.code(), RefusalCode::NoNewEvidence);
        assert_eq!(refusal.code_str(), "RECOVERY_NO_NEW_EVIDENCE");
        assert_eq!(launcher.calls, 0, "no child was spawned");
        assert!(!plan_path(&stage).exists(), "a refusal writes no plan");
        let ledger = StageLedger::at(&stage).read().expect("ledger");
        assert_eq!(ledger.attempts(), 1, "the refusal spends no budget");
        cleanup(&stage);
    }

    #[test]
    fn a_fourth_attempt_is_refused_with_the_attempt_limit() {
        let stage = staged_outline("limit");
        for probe in ['d', 'e', 'f'] {
            StageLedger::at(&stage)
                .append(
                    evidence(probe),
                    vec![StepObservation::failed(
                        RecoveryStep::Verify,
                        RecoveryCode::KnownGoodRestoreFailed,
                    )],
                )
                .expect("seeded attempt");
        }
        let mut launcher = FakeLauncher::new(None);
        let refusal =
            run_attempt(&stage, None, &mut launcher, &mut Vec::new())
                .expect_err("fourth attempt");
        assert_eq!(refusal.code(), RefusalCode::AttemptLimit);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_LIMIT");
        assert_eq!(launcher.calls, 0);
        assert!(!plan_path(&stage).exists());
        cleanup(&stage);
    }

    #[test]
    fn a_summary_renders_unknown_steps_and_its_bound() {
        let summary = AttemptSummary {
            attempt: 1,
            steps: vec![
                Some(StepObservation::passed(RecoveryStep::Verify)),
                Some(StepObservation::failed(
                    RecoveryStep::Build,
                    RecoveryCode::BuildExitNonzero,
                )),
                None,
                None,
            ],
            output_digest: None,
            complete: false,
        };
        let text = render_summary(&summary);
        assert_eq!(
            text,
            "recovery attempt 1/3: verify passed, build failed BUILD_EXIT_NONZERO, test unknown, launch unknown; output digest none\n"
        );
        assert!(text.len() <= MAX_ATTEMPT_SUMMARY_BYTES);
        assert!(
            siralos_core::recovery::report::scan_unsafe_reference(&text)
                .is_none()
        );
        assert_eq!(MAX_RECOVERY_ATTEMPTS, 3);
    }

    /// The four tracked inputs of the in-tree example and their digests.
    const EXAMPLE_INPUTS: [(&str, &str); 4] = [
        (
            "Cargo.toml",
            "e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991",
        ),
        (
            "Cargo.lock",
            "50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3",
        ),
        (
            "src/lib.rs",
            "771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062",
        ),
        (
            "wit/rust-source-outline.wit",
            "a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9",
        ),
    ];
    const EXAMPLE_COMPONENT_DIGEST: &str =
        "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce";
    const EXAMPLE_OUTPUT_DIGEST: &str =
        "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7";

    /// Stage the real example crate and the in-tree known-good component.
    ///
    /// The source root is a fresh copy of the four tracked build inputs, never
    /// the example tree itself: the tree carries a target directory that is
    /// not a declared input. The caller owns the returned stage under the
    /// system temporary directory.
    fn real_stage(label: &str, portable_tests: bool) -> PathBuf {
        let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/rust-source-outline");
        let base = std::env::temp_dir().join(format!(
            "s5-real-{label}-{}-{}",
            std::process::id(),
            scratch_unique()
        ));
        let _ = fs::remove_dir_all(&base);
        let workspace = base.join("ws");
        let source = base.join("crate");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        for (path, expected) in EXAMPLE_INPUTS {
            let bytes = fs::read(example.join(path)).expect("tracked input");
            assert_eq!(sha256_hex(&bytes), expected, "{path}");
            write_file(&source.join(path), &bytes);
        }
        if portable_tests {
            // The tracked example's own test suite reads a repository path at
            // compile time (`include_str!`), which a staged copy cannot
            // resolve. The candidate below carries that one local edit: the
            // test's fixture becomes an inline module list, so the release
            // bytes are untouched (the edited code is `#[cfg(test)]`) while
            // the candidate's tests are portable. The build step proves the
            // release artifact is still the recorded one.
            let path = source.join("src/lib.rs");
            let text = fs::read_to_string(&path).expect("tracked source");
            let modules = [
                "composition",
                "context",
                "determinism",
                "doctor",
                "evaluation",
                "evolution",
                "executor",
                "identifier",
                "identity",
                "instructions",
                "js_string",
                "knowledge",
                "language",
                "module",
                "planning",
                "projection",
                "provider",
                "reference",
                "research",
                "runtime",
                "security",
                "skills",
                "task",
                "tool",
                "ui",
                "version",
                "workspace",
            ];
            let fixture = modules
                .iter()
                .map(|name| format!("pub mod {name};"))
                .collect::<Vec<_>>()
                .join("\\n");
            let portable = text.replace(
                "include_str!(\"../../../crates/siralos-core/src/lib.rs\")",
                &format!("\"{fixture}\""),
            );
            assert_ne!(portable, text, "the portable edit applies");
            fs::write(&path, portable).expect("portable candidate source");
        }
        let component = fs::read(example.join(
            "target/wasm32-wasip2/release/siralos_rust_source_outline.wasm",
        ))
        .expect("the in-tree example artifact");
        assert_eq!(sha256_hex(&component), EXAMPLE_COMPONENT_DIGEST);
        write_file(
            &workspace.join(MODULE_PATH).join(COMPONENT_FILE),
            &component,
        );
        write_file(
            &workspace.join(MODULE_PATH).join("module-manifest.toml"),
            format!(
                "id = \"{MODULE_ID}\"\ndigest = \"{EXAMPLE_COMPONENT_DIGEST}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
            )
            .as_bytes(),
        );
        let mut declaration = format!(
            "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{EXAMPLE_COMPONENT_DIGEST}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
        );
        for (path, _) in EXAMPLE_INPUTS {
            let digest =
                sha256_hex(&fs::read(source.join(path)).expect("input"));
            declaration.push_str(&format!(
                "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
            ));
        }
        declaration.push_str(&format!(
            "]\noutput = {{ path = \"{MODULE_PATH}/outline.wasm\", digest = \"sha256:{EXAMPLE_OUTPUT_DIGEST}\" }}\n"
        ));
        write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
        let identity = LockBuildIdentity {
            module_id: MODULE_ID.to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: EXAMPLE_INPUTS
                .into_iter()
                .map(|(path, _)| {
                    siralos_core::composition::lock::LockBuildInput {
                        path: path.to_owned(),
                        digest: sha256_hex(
                            &fs::read(source.join(path)).expect("input"),
                        ),
                    }
                })
                .collect(),
            output_path: format!("{MODULE_PATH}/outline.wasm"),
            output_digest: EXAMPLE_OUTPUT_DIGEST.to_owned(),
        };
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: MODULE_ID.to_owned(),
                path: MODULE_PATH.to_owned(),
                digest: EXAMPLE_COMPONENT_DIGEST.to_owned(),
            }],
            &[identity],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("fixture lock");
        write_file(
            &workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
        );
        let stage_root = stages.join("s5");
        stage(
            &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
                .with_source(&source),
        )
        .expect("the real example stages");
        stage_root
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs the local registry cache, wasm32-wasip2, and the in-tree example artifact; run with --ignored"]
    fn the_real_child_attempt_passes_all_four_steps() {
        let stage = real_stage("pass", true);
        let facts = inspect_stage(&stage, None).expect("inspected");
        let plan = facts.plan(1).expect("plan");
        let path = plan_path(&stage);
        write_plan(&stage, &plan).expect("written");
        let outcome = super::run_attempt_child(&path).expect("child attempt");
        assert_eq!(outcome.failure(), None);
        let ledger = StageLedger::at(&stage).read().expect("ledger");
        assert_eq!(ledger.attempts(), 1);
        assert!(ledger.records()[0].is_complete_pass());
        assert_eq!(
            std::fs::read_to_string(stage.join("recovery-ledger.jsonl"))
                .expect("ledger file")
                .lines()
                .count(),
            4,
            "one record per completed step"
        );
        let markdown =
            std::fs::read_to_string(stage.join("report.md")).expect("report");
        for step in ["verify", "build", "test", "launch"] {
            assert!(
                markdown.contains(&format!("| {step} | passed | - |")),
                "{markdown}"
            );
        }
        println!(
            "real attempt: 4 passed; output digest {EXAMPLE_OUTPUT_DIGEST}"
        );
        cleanup(&stage);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs the in-tree example artifact; run with --ignored"]
    fn the_real_broken_candidate_fails_at_build_and_keeps_unknown_steps() {
        let stage = real_stage("broken", false);
        let facts = inspect_stage(&stage, None).expect("inspected");
        let plan = facts.plan(1).expect("plan");
        let path = plan_path(&stage);
        write_plan(&stage, &plan).expect("written");
        // The staged crate source is changed after the parent pinned it, so
        // the build step refuses the candidate's declared input before any
        // compiler runs: the verification step still passes.
        let staged_source = stage.join("source/src/lib.rs");
        let mut bytes = fs::read(&staged_source).expect("staged source");
        bytes.extend_from_slice(b"\n// deliberately broken after staging\n");
        fs::write(&staged_source, bytes).expect("broken candidate");
        let outcome = super::run_attempt_child(&path).expect("child attempt");
        assert_eq!(
            outcome.failure(),
            Some((
                RecoveryStep::Build,
                RecoveryCode::CandidateDeclaredInputMismatch
            ))
        );
        let ledger = StageLedger::at(&stage).read().expect("ledger");
        let record = &ledger.records()[0];
        assert_eq!(record.observations().len(), 2);
        assert_eq!(record.observations()[0].step(), RecoveryStep::Verify);
        assert_eq!(
            record.observations()[1].code(),
            Some(RecoveryCode::CandidateDeclaredInputMismatch)
        );
        let markdown =
            fs::read_to_string(stage.join("report.md")).expect("report");
        assert!(
            markdown.contains(
                "| build | failed | CANDIDATE_DECLARED_INPUT_MISMATCH |"
            ),
            "{markdown}"
        );
        assert!(markdown.contains("| test | unknown | - |"), "{markdown}");
        assert!(markdown.contains("| launch | unknown | - |"), "{markdown}");
        // Removing the build side afterwards cannot change the report.
        let _ = fs::remove_dir_all(stage.join("source"));
        let rerendered = RecoveryReport::render(&ledger).expect("rendered");
        assert_eq!(rerendered.markdown(), markdown);
        println!(
            "broken candidate: verify passed, build failed CANDIDATE_DECLARED_INPUT_MISMATCH, test/launch unknown"
        );
        cleanup(&stage);
    }
}
