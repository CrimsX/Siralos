//! Self-build staging for the self-update loop (build half only).
//!
//! `siralos self build [--stage DIR] [--json]` builds the host binary from
//! the current workspace into one stage, keeps the workspace read-only,
//! health-checks the candidate, and records what it observed. It never
//! installs, renames, or activates the running binary: activation lives in
//! [crate::self_activate], and this module deliberately has no code path for
//! it.
//!
//! One run is strictly ordered:
//!
//! 1. the stage path is resolved and guarded before any child process is
//!    started: the default lives under the trusted state directory
//!    (`.siralos/self/<run-id>/`), a stage inside the repository or the
//!    workspace is refused, and an existing non-empty stage is refused;
//! 2. the pinned toolchain identity is confirmed from `rustc -Vv` (release,
//!    commit, and host) before a build is started;
//! 3. `cargo build --release --bin siralos --locked --offline` runs with the
//!    stage-owned target directory, a cleared `RUSTFLAGS`, and no inherited
//!    `CARGO_TARGET_DIR`;
//! 4. the one release binary is located and hashed;
//! 5. the candidate answers `--version`, `--help`, and one headless
//!    `--print hello --json` turn against a stage-owned temporary workspace
//!    whose user home is also stage-owned, so the turn is deterministic and
//!    offline;
//! 6. `self-build.json` and one ledger-style record are written under the
//!    stage.
//!
//! Every build-artifact write goes under the stage. The one durable record
//! outside the stage is the bounded, sanitized last-failure record at
//! `<state>/self/last-failure.json`, rewritten on a failure and cleared on a
//! success. The workspace is read only, and nothing outside the stage and that
//! record is replaced, renamed, or activated. A failure records the first
//! failing step, a typed code, and a fixed path-free detail: the reason is the
//! last 16 KiB of the failed step's stderr kept in `build.log`, while the JSON
//! receipt and the printed line carry no host path.
//!
//! The external effects are behind [BuildSeam] so the failure and success
//! paths are exercised hermetically; [HostSeam] is the production seam.

use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use siralos_core::identity::sha256_hex;

use crate::self_failure::{self, SelfBuildFailureRecord};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

pub mod seam;
#[cfg(test)]
mod tests;

pub use seam::{
    BuildInvocation, BuildRun, BuildSeam, HealthReport, HostSeam, SeamFault,
};

/// The typed code for a stage path that cannot be used.
pub const SELF_BUILD_STAGE_INVALID: &str = "SELF_BUILD_STAGE_INVALID";
/// The typed code for a toolchain that is not the repository pin.
pub const SELF_BUILD_TOOLCHAIN_MISMATCH: &str =
    "SELF_BUILD_TOOLCHAIN_MISMATCH";
/// The typed code for a build that did not exit successfully.
pub const SELF_BUILD_BUILD_EXIT_NONZERO: &str =
    "SELF_BUILD_BUILD_EXIT_NONZERO";
/// The typed code for a missing built binary.
pub const SELF_BUILD_ARTIFACT_MISSING: &str = "SELF_BUILD_ARTIFACT_MISSING";
/// The typed code for a candidate that failed a health check.
pub const SELF_BUILD_HEALTH_FAILED: &str = "SELF_BUILD_HEALTH_FAILED";
/// The typed code for a receipt that could not be written.
pub const SELF_BUILD_RECORD_FAILED: &str = "SELF_BUILD_RECORD_FAILED";

/// The stage directory name under the trusted state directory.
pub const SELF_DIR_NAME: &str = "self";
/// The stage-owned cargo target directory.
pub const BUILD_DIR_NAME: &str = "build";
/// The stage-owned health-check directory.
pub const HEALTH_DIR_NAME: &str = "health";
/// The health-check workspace directory under the health directory.
pub const HEALTH_WORKSPACE_DIR: &str = "workspace";
/// The redirected user home of the health-check child.
pub const HEALTH_HOME_DIR: &str = "home";
/// The retained tail of a failed build's stderr.
pub const BUILD_LOG_FILE: &str = "build.log";
/// The self-build receipt under the stage.
pub const RECORD_FILE: &str = "self-build.json";
/// The append-only self-build ledger under the stage.
pub const LEDGER_FILE: &str = "self-build-ledger.jsonl";
/// Number of bytes of a failed build's stderr that are retained.
pub const MAX_BUILD_LOG_BYTES: usize = 16 * 1024;
/// Maximum size of the self-build ledger file.
pub const MAX_LEDGER_BYTES: u64 = 64 * 1024;
/// Maximum size of one ledger record line.
pub const MAX_LEDGER_LINE_BYTES: usize = 1024;
/// Maximum size of the one printed summary line.
pub const MAX_SUMMARY_LINE_BYTES: usize = 1024;
/// Maximum accepted size of the built binary.
pub const MAX_ARTIFACT_BYTES: usize = 256 * 1024 * 1024;

/// The pinned compiler release the self build requires.
pub const PINNED_RELEASE: &str =
    crate::recovery::recipe::PINNED_TOOLCHAIN_RELEASE;
/// The pinned compiler commit prefix the self build requires.
pub const PINNED_COMMIT: &str =
    crate::recovery::recipe::PINNED_TOOLCHAIN_COMMIT;
/// The pinned compiler host the self build requires.
pub const PINNED_HOST: &str = crate::recovery::recipe::PINNED_TOOLCHAIN_HOST;

const STEP_STAGE: &str = "stage";
const STEP_TOOLCHAIN: &str = "toolchain";
const STEP_BUILD: &str = "build";
const STEP_ARTIFACT: &str = "artifact";
const STEP_HEALTH: &str = "health";
const STEP_RECORD: &str = "record";

/// The step names in execution order (the receipt step is not a build step).
const STEP_ORDER: [&str; 5] =
    [STEP_STAGE, STEP_TOOLCHAIN, STEP_BUILD, STEP_ARTIFACT, STEP_HEALTH];

const STAGE_DETAIL_INSIDE: &str =
    "the stage must be outside the repository and the workspace";
const STAGE_DETAIL_EXISTING: &str =
    "the stage must be absent or an empty directory";
const STAGE_DETAIL_UNRESOLVED: &str = "the stage path could not be resolved";
const STAGE_DETAIL_IO: &str = "the stage directory could not be created";
const STAGE_DETAIL_STATE: &str =
    "the trusted state directory is unavailable and no stage was given";
const TOOLCHAIN_DETAIL: &str = "the pinned toolchain could not be confirmed";
const BUILD_DETAIL: &str = "the cargo build did not complete successfully";
const ARTIFACT_DETAIL: &str =
    "the built siralos binary is missing or not a regular file";
const HEALTH_DETAIL: &str = "the candidate binary failed a health check";
const RECORD_DETAIL: &str = "the self-build record could not be written";

/// One self-build request: where to build from and where the stage lives.
///
/// The values are resolved by the caller; this boundary performs no
/// environment access of its own.
#[derive(Debug, Clone, Copy)]
pub struct SelfBuildRequest<'a> {
    workspace: &'a Path,
    repository: Option<&'a Path>,
    state_dir: Option<&'a Path>,
    stage: Option<&'a Path>,
    run_id: Option<&'a str>,
}

impl<'a> SelfBuildRequest<'a> {
    /// One request for a workspace, its repository guard, and the trusted
    /// state directory that owns the default stage.
    #[must_use]
    pub fn new(
        workspace: &'a Path,
        repository: Option<&'a Path>,
        state_dir: Option<&'a Path>,
    ) -> Self {
        Self { workspace, repository, state_dir, stage: None, run_id: None }
    }

    /// Use an explicit stage instead of the default under the state directory.
    #[must_use]
    pub fn with_stage(mut self, stage: &'a Path) -> Self {
        self.stage = Some(stage);
        self
    }

    /// Use an explicit run id (tests and reproducible stages).
    #[must_use]
    pub fn with_run_id(mut self, run_id: &'a str) -> Self {
        self.run_id = Some(run_id);
        self
    }
}

/// One successful self build.
///
/// The value is path-free for its whole public surface: the stage path is kept
/// only so a caller can reach the files it was told about, and no summary or
/// receipt rendering includes it.
#[derive(Debug, Clone)]
pub struct SelfBuildSuccess {
    run_id: String,
    stage_root: PathBuf,
    candidate_digest: String,
    version: String,
    candidate_bytes: u64,
    steps: Vec<StepRecord>,
    duration_ms: u64,
}

impl SelfBuildSuccess {
    /// The run id of this stage.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The SHA-256 of the candidate binary (lowercase hex).
    #[must_use]
    pub fn candidate_digest(&self) -> &str {
        &self.candidate_digest
    }

    /// The stage root this build wrote, so the caller can activate exactly
    /// this candidate. The path is never part of any summary or receipt.
    #[must_use]
    pub fn stage_root(&self) -> &Path {
        &self.stage_root
    }

    /// The version the candidate reported for `--version`.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The exact candidate byte length.
    #[must_use]
    pub fn candidate_bytes(&self) -> u64 {
        self.candidate_bytes
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: self build ok: run {}, version {}, candidate sha256 {}",
            self.run_id, self.version, self.candidate_digest
        ))
    }

    /// The one bounded JSON record the `--json` form prints.
    #[must_use]
    pub fn json_line(&self) -> String {
        bounded_line(self.document().to_string())
    }

    /// The pretty receipt written to `self-build.json`.
    fn document(&self) -> Value {
        json!({
            "schema": 1,
            "kind": "self-build",
            "run_id": self.run_id,
            "status": "ok",
            "candidate_digest": self.candidate_digest,
            "version": self.version,
            "candidate_bytes": self.candidate_bytes,
            "duration_ms": self.duration_ms,
            "health": {"version": true, "help": true, "headless": true},
            "steps": steps_json(&self.steps),
        })
    }
}

/// One refused or failed self build.
///
/// The step, code, and detail are fixed and path-free by construction.
#[derive(Debug, Clone)]
pub struct SelfBuildFailure {
    run_id: String,
    step: &'static str,
    code: &'static str,
    detail: &'static str,
    steps: Vec<StepRecord>,
    log_bytes: Option<usize>,
}

impl SelfBuildFailure {
    /// The run id of this stage.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The first failing step.
    #[must_use]
    pub fn step(&self) -> &'static str {
        self.step
    }

    /// The typed code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The fixed, path-free detail phrase.
    #[must_use]
    pub fn detail(&self) -> &'static str {
        self.detail
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: self build failed at {}: {} ({}) for run {}",
            self.step, self.code, self.detail, self.run_id
        ))
    }

    /// The one bounded JSON record the `--json` form prints.
    #[must_use]
    pub fn json_line(&self) -> String {
        bounded_line(self.document().to_string())
    }

    /// The pretty receipt written to `self-build.json`.
    fn document(&self) -> Value {
        let log = self.log_bytes.map(|bytes| {
            json!({
                "file": BUILD_LOG_FILE,
                "bytes": bytes,
                "tail": true,
            })
        });
        json!({
            "schema": 1,
            "kind": "self-build",
            "run_id": self.run_id,
            "status": "failed",
            "first_failing_step": self.step,
            "code": self.code,
            "detail": self.detail,
            "steps": steps_json(&self.steps),
            "log": log,
        })
    }

    fn new(
        run_id: &str,
        step: &'static str,
        code: &'static str,
        detail: &'static str,
        steps: Vec<StepRecord>,
        log_bytes: Option<usize>,
    ) -> Self {
        Self {
            run_id: run_id.to_owned(),
            step,
            code,
            detail,
            steps,
            log_bytes,
        }
    }
}

/// One recorded step and its outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StepRecord {
    name: &'static str,
    status: StepStatus,
    duration_ms: u64,
}

impl StepRecord {
    fn passed(name: &'static str, duration_ms: u64) -> Self {
        Self { name, status: StepStatus::Passed, duration_ms }
    }

    fn failed(name: &'static str, duration_ms: u64) -> Self {
        Self { name, status: StepStatus::Failed, duration_ms }
    }

    fn skipped(name: &'static str) -> Self {
        Self { name, status: StepStatus::Skipped, duration_ms: 0 }
    }
}

/// The status of one recorded step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Passed,
    Failed,
    Skipped,
}

impl StepStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

fn steps_json(steps: &[StepRecord]) -> Value {
    Value::Array(
        steps
            .iter()
            .map(|step| {
                json!({
                    "step": step.name,
                    "status": step.status.as_str(),
                    "duration_ms": step.duration_ms,
                })
            })
            .collect(),
    )
}

/// One failure inside the ordered build, before any receipt is written.
#[derive(Debug, Clone)]
struct StepFailure {
    step: &'static str,
    code: &'static str,
    detail: &'static str,
    duration_ms: u64,
    stderr_tail: Option<Vec<u8>>,
}

impl StepFailure {
    fn new(
        step: &'static str,
        code: &'static str,
        detail: &'static str,
        duration_ms: u64,
    ) -> Self {
        Self { step, code, detail, duration_ms, stderr_tail: None }
    }
}

/// What a successful candidate observation returned.
struct Candidate {
    digest: String,
    version: String,
    bytes: u64,
}

/// Run one self build under one seam.
///
/// The stage guard runs before any child process. A stage refusal creates no
/// stage and starts nothing. Once a stage exists, the first failing step and
/// its typed code are recorded under the stage before the failure is returned.
/// Every failure with a trusted state directory also rewrites the durable
/// last-failure record there; a success clears it.
///
/// # Errors
///
/// Returns [SelfBuildFailure] for a stage that cannot be used, a toolchain
/// that is not the pin, a build that did not exit successfully, a missing
/// binary, a failed health check, and a receipt that could not be written.
pub fn run(
    request: &SelfBuildRequest<'_>,
    seam: &dyn BuildSeam,
) -> Result<SelfBuildSuccess, SelfBuildFailure> {
    let started = Instant::now();
    let run_id =
        request.run_id.map(str::to_owned).unwrap_or_else(generate_run_id);

    let mut steps: Vec<StepRecord> = Vec::with_capacity(STEP_ORDER.len());
    let stage_started = Instant::now();
    let stage_root = match prepare_stage(request, &run_id) {
        Ok(stage_root) => stage_root,
        Err(detail) => {
            let failure = SelfBuildFailure::new(
                &run_id,
                STEP_STAGE,
                SELF_BUILD_STAGE_INVALID,
                detail,
                Vec::new(),
                None,
            );
            persist_last_failure(request.state_dir, &failure, None, None);
            return Err(failure);
        }
    };
    steps.push(StepRecord::passed(STEP_STAGE, elapsed_ms(stage_started)));

    match execute(request, &stage_root, seam, &mut steps) {
        Ok(candidate) => {
            let success = SelfBuildSuccess {
                run_id: run_id.clone(),
                stage_root,
                candidate_digest: candidate.digest,
                version: candidate.version,
                candidate_bytes: candidate.bytes,
                steps: steps.clone(),
                duration_ms: elapsed_ms(started),
            };
            if write_receipts(&success.stage_root, &success.document())
                .is_err()
            {
                // The build succeeded; only its record could not be
                // completed. Replace the success receipt with an honest
                // record-step failure when the stage still accepts it.
                let receipt_failure = record_failure(&run_id, steps, None);
                let _ = write_record_file(
                    &success.stage_root,
                    &receipt_failure.document(),
                );
                persist_last_failure(
                    request.state_dir,
                    &receipt_failure,
                    Some(&success.version),
                    None,
                );
                return Err(receipt_failure);
            }
            if let Some(state_dir) = request.state_dir {
                let _ = self_failure::clear_last_failure(state_dir);
            }
            Ok(success)
        }
        Err(failure) => {
            let mut final_steps = steps;
            final_steps
                .push(StepRecord::failed(failure.step, failure.duration_ms));
            let mut reached_failing = false;
            for name in STEP_ORDER {
                if name == failure.step {
                    reached_failing = true;
                    continue;
                }
                if reached_failing {
                    final_steps.push(StepRecord::skipped(name));
                }
            }

            if write_failure_receipt(
                &stage_root,
                &run_id,
                &failure,
                &final_steps,
            )
            .is_err()
            {
                let receipt_failure =
                    record_failure(&run_id, final_steps, None);
                let _ = write_record_file(
                    &stage_root,
                    &receipt_failure.document(),
                );
                persist_last_failure(
                    request.state_dir,
                    &receipt_failure,
                    None,
                    None,
                );
                return Err(receipt_failure);
            }
            let log_bytes = failure.stderr_tail.as_ref().map(Vec::len);
            let last_failure = SelfBuildFailure::new(
                &run_id,
                failure.step,
                failure.code,
                failure.detail,
                final_steps,
                log_bytes,
            );
            persist_last_failure(
                request.state_dir,
                &last_failure,
                None,
                failure.stderr_tail.as_deref(),
            );
            Err(last_failure)
        }
    }
}

/// Run the ordered steps after the stage exists.
fn execute(
    request: &SelfBuildRequest<'_>,
    stage_root: &Path,
    seam: &dyn BuildSeam,
    steps: &mut Vec<StepRecord>,
) -> Result<Candidate, StepFailure> {
    let toolchain_started = Instant::now();
    let toolchain = seam.toolchain(request.workspace).map_err(|_| {
        StepFailure::new(
            STEP_TOOLCHAIN,
            SELF_BUILD_TOOLCHAIN_MISMATCH,
            TOOLCHAIN_DETAIL,
            elapsed_ms(toolchain_started),
        )
    })?;
    if !toolchain.is_pinned() {
        return Err(StepFailure::new(
            STEP_TOOLCHAIN,
            SELF_BUILD_TOOLCHAIN_MISMATCH,
            TOOLCHAIN_DETAIL,
            elapsed_ms(toolchain_started),
        ));
    }
    steps.push(StepRecord::passed(
        STEP_TOOLCHAIN,
        elapsed_ms(toolchain_started),
    ));

    let build_started = Instant::now();
    let invocation =
        BuildInvocation { workspace: request.workspace, stage_root };
    let build = seam.build(&invocation).map_err(|_| {
        StepFailure::new(
            STEP_BUILD,
            SELF_BUILD_BUILD_EXIT_NONZERO,
            BUILD_DETAIL,
            elapsed_ms(build_started),
        )
    })?;
    if build.status_code != Some(0) || build.timed_out {
        let mut failure = StepFailure::new(
            STEP_BUILD,
            SELF_BUILD_BUILD_EXIT_NONZERO,
            BUILD_DETAIL,
            elapsed_ms(build_started),
        );
        let tail = &build.stderr_tail
            [build.stderr_tail.len().saturating_sub(MAX_BUILD_LOG_BYTES)..];
        failure.stderr_tail = Some(tail.to_vec());
        return Err(failure);
    }
    steps.push(StepRecord::passed(STEP_BUILD, elapsed_ms(build_started)));

    let artifact_started = Instant::now();
    let candidate = candidate_path(stage_root);
    let (bytes, digest) = hash_artifact(&candidate).map_err(|()| {
        StepFailure::new(
            STEP_ARTIFACT,
            SELF_BUILD_ARTIFACT_MISSING,
            ARTIFACT_DETAIL,
            elapsed_ms(artifact_started),
        )
    })?;
    steps
        .push(StepRecord::passed(STEP_ARTIFACT, elapsed_ms(artifact_started)));

    let health_started = Instant::now();
    let health_root = stage_root.join(HEALTH_DIR_NAME);
    let workspace = health_root.join(HEALTH_WORKSPACE_DIR);
    let home = health_root.join(HEALTH_HOME_DIR);
    let prepared = fs::create_dir_all(&workspace)
        .and_then(|()| fs::create_dir_all(&home));
    if prepared.is_err() {
        return Err(StepFailure::new(
            STEP_HEALTH,
            SELF_BUILD_HEALTH_FAILED,
            HEALTH_DETAIL,
            elapsed_ms(health_started),
        ));
    }
    let report = seam.health(&candidate, &workspace, &home).map_err(|_| {
        StepFailure::new(
            STEP_HEALTH,
            SELF_BUILD_HEALTH_FAILED,
            HEALTH_DETAIL,
            elapsed_ms(health_started),
        )
    })?;
    steps.push(StepRecord::passed(STEP_HEALTH, elapsed_ms(health_started)));

    Ok(Candidate { digest, version: report.version, bytes })
}

/// Resolve and guard the stage path, creating it only when it is absent.
fn prepare_stage(
    request: &SelfBuildRequest<'_>,
    run_id: &str,
) -> Result<PathBuf, &'static str> {
    let workspace = request
        .workspace
        .canonicalize()
        .map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
    if !workspace.is_dir() {
        return Err(STAGE_DETAIL_UNRESOLVED);
    }
    let repository = match request.repository {
        Some(repository) => {
            let canonical = repository
                .canonicalize()
                .map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
            if !canonical.is_dir() {
                return Err(STAGE_DETAIL_UNRESOLVED);
            }
            Some(canonical)
        }
        None => None,
    };

    let stage = match request.stage {
        Some(stage) => resolve_lexically(&workspace, stage),
        None => {
            let state_dir = request.state_dir.ok_or(STAGE_DETAIL_STATE)?;
            let stage = state_dir.join(SELF_DIR_NAME).join(run_id);
            resolve_lexically(&workspace, &stage)
        }
    };
    if stage.file_name().is_none() {
        return Err(STAGE_DETAIL_UNRESOLVED);
    }

    match fs::symlink_metadata(&stage) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(STAGE_DETAIL_EXISTING);
            }
            let mut entries =
                fs::read_dir(&stage).map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
            if entries.next().is_some() {
                return Err(STAGE_DETAIL_EXISTING);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let ancestor =
                deepest_existing(&stage).ok_or(STAGE_DETAIL_UNRESOLVED)?;
            let canonical = ancestor
                .canonicalize()
                .map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
            ensure_outside(&canonical, &workspace, repository.as_deref())?;
            fs::create_dir_all(&stage).map_err(|_| STAGE_DETAIL_IO)?;
        }
        Err(_) => return Err(STAGE_DETAIL_UNRESOLVED),
    }

    let canonical =
        stage.canonicalize().map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
    ensure_outside(&canonical, &workspace, repository.as_deref())?;
    let metadata =
        fs::symlink_metadata(&stage).map_err(|_| STAGE_DETAIL_UNRESOLVED)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(STAGE_DETAIL_EXISTING);
    }
    Ok(stage)
}

/// Refuse a canonical path inside the workspace or the repository.
fn ensure_outside(
    path: &Path,
    workspace: &Path,
    repository: Option<&Path>,
) -> Result<(), &'static str> {
    if is_within(path, workspace) {
        return Err(STAGE_DETAIL_INSIDE);
    }
    if let Some(repository) = repository {
        if is_within(path, repository) {
            return Err(STAGE_DETAIL_INSIDE);
        }
    }
    Ok(())
}

/// Resolve a stage argument against a workspace and normalize it lexically.
fn resolve_lexically(workspace: &Path, stage: &Path) -> PathBuf {
    let base = if stage.is_absolute() {
        stage.to_path_buf()
    } else {
        workspace.join(stage)
    };
    let mut resolved = PathBuf::new();
    for component in base.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// The nearest existing ancestor (or the path itself) of one target.
fn deepest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|candidate| fs::symlink_metadata(candidate).is_ok())
        .map(Path::to_path_buf)
}

/// Whether one absolute path is the root or lies beneath it.
fn is_within(path: &Path, root: &Path) -> bool {
    let path_components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let root_components: Vec<String> = root
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if path_components.len() < root_components.len() {
        return false;
    }
    path_components
        .iter()
        .zip(root_components.iter())
        .all(|(left, right)| same_component(left, right))
}

fn same_component(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

/// The one release binary a stage build produces.
pub(crate) fn candidate_path(stage_root: &Path) -> PathBuf {
    stage_root
        .join(BUILD_DIR_NAME)
        .join("release")
        .join(format!("siralos{}", std::env::consts::EXE_SUFFIX))
}

/// Locate, bound, and hash the built binary.
fn hash_artifact(path: &Path) -> Result<(u64, String), ()> {
    let metadata = fs::symlink_metadata(path).map_err(|_| ())?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(());
    }
    if metadata.len() == 0 || metadata.len() > MAX_ARTIFACT_BYTES as u64 {
        return Err(());
    }
    match read_complete_file_bounded(path, MAX_ARTIFACT_BYTES) {
        BoundedFileRead::Complete(bytes) => {
            let bytes_len = bytes.len() as u64;
            Ok((bytes_len, sha256_hex(&bytes)))
        }
        _ => Err(()),
    }
}

/// Write the failure reason and the failure receipt under the stage.
fn write_failure_receipt(
    stage_root: &Path,
    run_id: &str,
    failure: &StepFailure,
    steps: &[StepRecord],
) -> Result<(), ()> {
    if let Some(tail) = &failure.stderr_tail {
        let bounded = &tail[tail.len().saturating_sub(MAX_BUILD_LOG_BYTES)..];
        fs::write(stage_root.join(BUILD_LOG_FILE), bounded).map_err(|_| ())?;
    }
    let receipt = SelfBuildFailure::new(
        run_id,
        failure.step,
        failure.code,
        failure.detail,
        steps.to_vec(),
        failure.stderr_tail.as_ref().map(Vec::len),
    );
    write_receipts(stage_root, &receipt.document())
}

/// Write the receipt file and append one ledger-style record.
fn write_record_file(stage_root: &Path, document: &Value) -> Result<(), ()> {
    let path = stage_root.join(RECORD_FILE);
    let temporary = stage_root.join(format!("{RECORD_FILE}.tmp"));
    let pretty = serde_json::to_string_pretty(document).map_err(|_| ())?;
    fs::write(&temporary, pretty).map_err(|_| ())?;
    if fs::rename(&temporary, &path).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(());
    }
    Ok(())
}

/// Write the receipt file and append one ledger-style record.
fn write_receipts(stage_root: &Path, document: &Value) -> Result<(), ()> {
    write_record_file(stage_root, document)?;
    append_ledger(stage_root, document)
}

/// Append exactly one bounded record line to the stage ledger.
fn append_ledger(stage_root: &Path, document: &Value) -> Result<(), ()> {
    let path = stage_root.join(LEDGER_FILE);
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if is_link_or_reparse(&metadata)
            || !metadata.is_file()
            || metadata.len() > MAX_LEDGER_BYTES
        {
            return Err(());
        }
    }
    let line = document.to_string();
    if line.len() > MAX_LEDGER_LINE_BYTES {
        return Err(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|_| ())?;
    file.write_all(line.as_bytes()).map_err(|_| ())?;
    file.write_all(b"\n").map_err(|_| ())
}

/// The receipt-write failure, carrying the steps reached so far.
fn record_failure(
    run_id: &str,
    steps: Vec<StepRecord>,
    log_bytes: Option<usize>,
) -> SelfBuildFailure {
    let mut steps = steps;
    steps.push(StepRecord::failed(STEP_RECORD, 0));
    SelfBuildFailure::new(
        run_id,
        STEP_RECORD,
        SELF_BUILD_RECORD_FAILED,
        RECORD_DETAIL,
        steps,
        log_bytes,
    )
}

/// Write or replace the durable last-failure record for one failure.
///
/// A missing state directory (an explicit stage in a hermetic caller) leaves
/// no durable record. A record-write failure is best-effort: the build's own
/// typed failure is still returned unchanged.
fn persist_last_failure(
    state_dir: Option<&Path>,
    failure: &SelfBuildFailure,
    artifact_version: Option<&str>,
    raw_tail: Option<&[u8]>,
) {
    let Some(state_dir) = state_dir else {
        return;
    };
    let record = SelfBuildFailureRecord::new(
        failure.run_id(),
        failure.step(),
        failure.code(),
        failure.detail(),
        artifact_version,
        raw_tail,
    );
    let _ = self_failure::write_last_failure(state_dir, &record);
    let _ = self_failure::write_last_failure_log(
        state_dir,
        failure.run_id(),
        failure.step(),
        failure.code(),
        failure.detail(),
        artifact_version,
        raw_tail.unwrap_or(b""),
    );
}

/// Bound one printed line at a character boundary.
fn bounded_line(line: String) -> String {
    if line.len() <= MAX_SUMMARY_LINE_BYTES {
        return line;
    }
    let mut cut = MAX_SUMMARY_LINE_BYTES.saturating_sub(3);
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &line[..cut])
}

/// Elapsed milliseconds, saturating at the u64 ceiling.
fn elapsed_ms(started: Instant) -> u64 {
    let millis = started.elapsed().as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Generate one run id without any host path.
fn generate_run_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("run-{seconds}-{}-{sequence}", std::process::id())
}
