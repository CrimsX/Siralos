//! The supervisor loop (run): private settings file, closed stdin,
//! allowlist environment, piped streams under HARD per-stream caps, and a
//! wait loop honoring cancellation and the wall clock, then the mapping of
//! finished runs to bounded outcomes.
//!
//! Since decision 183 slice a2 the stream caps are enforced, not merely
//! reported: the shared supervisor retains exactly the first cap bytes,
//! kills and reaps the child when either stream crosses it, and reports a
//! run with no status and the matching truncation flag. A success status
//! can never coexist with a truncated stream.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use siralos_core::provider::CancellationSignal;
use siralos_core::runtime::sandbox::{
    SandboxError, SandboxLimits, SandboxOutput,
};

use super::CANARY_SEQUENCE;
use crate::process::output_cap::{SuperviseFault, supervise_child};
use crate::process::sandbox_backend::{build_sandbox_env, is_plan_env_name};

/// Srt stderr line prefixes that name a runtime infrastructure failure
/// rather than child output. They match the CLI's own console.error call
/// sites, which always start the line. A child that prints one of these
/// prefixes at a line start and exits nonzero is misclassified as an
/// infrastructure fault, a documented residual: both mappings refuse
/// success, and the live rows pin the real CLI's behavior, not a hostile
/// child's.
const SRT_INFRA_MARKERS: &[&str] =
    &["Error:", "Failed to execute command:", "Process killed by signal:"];

/// Where the supervisor run stopped before it ever produced child output:
/// a settings file that would not write, a binary missing at spawn, a
/// piped stream unavailable, or a wait failure. Nothing ran; the caller
/// maps every variant to SandboxError::ExecutionFailed.
#[derive(Debug)]
pub(super) enum SrtSpawnFault {
    /// The settings document could not be written.
    Settings,
    /// The supervisor binary could not spawn.
    Spawn,
    /// A piped stream was unavailable at spawn.
    Pipes,
    /// Waiting on the child failed.
    Wait,
    /// The supplied environment was not allowlist-built.
    Environment,
}

/// One finished supervisor run: the raw material classify_run maps.
/// stdout/stderr already respect the hard caps; a truncation flag means
/// the supervisor stopped the child and retained exactly the cap.
pub(super) struct SrtRun {
    pub(super) status_code: Option<i32>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) stdout_truncated: bool,
    pub(super) stderr_truncated: bool,
    pub(super) timed_out: bool,
    pub(super) cancelled: bool,
}

/// Whether a finished run names a runtime infrastructure failure: nonzero
/// exit with one of the CLI's own error prefixes at a stderr line start.
/// Child output without the exit, or an exit without the marker, maps to
/// the child status (see the residual note on SRT_INFRA_MARKERS).
pub(super) fn is_srt_infra_failure(
    status_code: Option<i32>,
    stderr: &[u8],
) -> bool {
    if status_code == Some(0) {
        return false;
    }
    let text = String::from_utf8_lossy(stderr);
    text.lines()
        .any(|line| SRT_INFRA_MARKERS.iter().any(|m| line.starts_with(m)))
}

/// Map a finished supervisor run to the bounded outcome: timeout and
/// cancellation win over completion, infrastructure faults refuse,
/// otherwise the child status passes through with explicit truncation
/// flags (never a silent prefix).
///
/// A truncated stream forces the status to None even if the child exited
/// before the kill landed: the cap stopped it, and a success status must
/// never be reported beside a truncated stream.
pub(super) fn classify_run(
    run: &SrtRun,
    limits: &SandboxLimits,
) -> Result<SandboxOutput, SandboxError> {
    if run.timed_out {
        return Ok(SandboxOutput {
            status_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: true,
            cancelled: false,
        });
    }
    if run.cancelled {
        return Ok(SandboxOutput {
            status_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: true,
        });
    }
    if is_srt_infra_failure(run.status_code, &run.stderr) {
        return Err(SandboxError::ExecutionFailed);
    }
    let stdout_truncated =
        run.stdout_truncated || run.stdout.len() > limits.stdout_max_bytes;
    let stderr_truncated =
        run.stderr_truncated || run.stderr.len() > limits.stderr_max_bytes;
    let stdout =
        run.stdout[..run.stdout.len().min(limits.stdout_max_bytes)].to_vec();
    let stderr =
        run.stderr[..run.stderr.len().min(limits.stderr_max_bytes)].to_vec();
    Ok(SandboxOutput {
        status_code: if stdout_truncated || stderr_truncated {
            None
        } else {
            run.status_code
        },
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        timed_out: false,
        cancelled: false,
    })
}

/// Run one command under the supervisor: private settings file, closed
/// stdin, allowlist environment, piped streams under hard caps, and a
/// wait loop that honors cancellation and the wall-clock limit.
/// argv is the fixed shell program plus the single command word (never a
/// shell string this side re-splits). Err names a spawn fault
/// (SrtSpawnFault): nothing ran, and the caller maps every variant to
/// SandboxError::ExecutionFailed.
pub(super) fn run_srt(
    binary: &Path,
    settings: &serde_json::Value,
    argv: &[String],
    workdir: &Path,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
) -> Result<SrtRun, SrtSpawnFault> {
    run_srt_with_env(
        binary,
        settings,
        argv,
        workdir,
        limits,
        cancellation,
        &[],
    )
}

/// Run the supervisor with a fixed Host-supplied environment layer.
///
/// The canary and stub tests use this seam to add a fixed environment
/// layer to the allowlist. The developer-only Phase 2b build proof uses
/// it to give cargo its fixed PATH/CARGO_HOME/TMPDIR contract. The
/// product launch path passes the plan-bound environment exactly through
/// [`run_srt_with_environment`] instead.
pub(super) fn run_srt_with_env(
    binary: &Path,
    settings: &serde_json::Value,
    argv: &[String],
    workdir: &Path,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
    controlled_env: &[(String, String)],
) -> Result<SrtRun, SrtSpawnFault> {
    let mut env = build_sandbox_env(
        &std::env::vars().collect::<Vec<_>>(),
        controlled_env,
    );
    // The supervisor reads SRT_DEBUG for debug logging (which would log
    // the command string): never forward it.
    env.retain(|(name, _)| name != "SRT_DEBUG");
    run_srt_with_child_env(
        binary,
        settings,
        argv,
        workdir,
        limits,
        cancellation,
        env,
    )
}

/// Run the supervisor with the exact environment one prepared plan bound.
///
/// The pairs are used verbatim (after dropping SRT_DEBUG, which the
/// allowlist never carries): the launch passes the approved environment,
/// never a re-derived one. This is the product path.
pub(super) fn run_srt_with_environment(
    binary: &Path,
    settings: &serde_json::Value,
    argv: &[String],
    workdir: &Path,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
    env: &[(String, String)],
) -> Result<SrtRun, SrtSpawnFault> {
    if env.iter().any(|(name, _)| !is_plan_env_name(name)) {
        // Defense in depth: the plan builder already produced this
        // vocabulary, so a name outside it means a direct caller tried
        // to bypass the credential allowlist. Nothing runs.
        return Err(SrtSpawnFault::Environment);
    }
    let mut env = env.to_vec();
    env.retain(|(name, _)| name != "SRT_DEBUG");
    run_srt_with_child_env(
        binary,
        settings,
        argv,
        workdir,
        limits,
        cancellation,
        env,
    )
}

/// Spawn and supervise one child with exactly the environment given.
fn run_srt_with_child_env(
    binary: &Path,
    settings: &serde_json::Value,
    argv: &[String],
    workdir: &Path,
    limits: &SandboxLimits,
    cancellation: CancellationSignal<'_>,
    env: Vec<(String, String)>,
) -> Result<SrtRun, SrtSpawnFault> {
    use std::process::{Command, Stdio};

    let settings_path = write_settings_file(settings)?;
    let mut child = Command::new(binary)
        .arg("--settings")
        .arg(&settings_path)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(env)
        .current_dir(workdir)
        .spawn()
        .map_err(|_| {
            let _ = std::fs::remove_file(&settings_path);
            SrtSpawnFault::Spawn
        })?;
    let run = match supervise_child(&mut child, limits, cancellation) {
        Ok(run) => run,
        Err(SuperviseFault::Pipes) => {
            let _ = std::fs::remove_file(&settings_path);
            return Err(SrtSpawnFault::Pipes);
        }
        Err(SuperviseFault::Wait) => {
            let _ = std::fs::remove_file(&settings_path);
            return Err(SrtSpawnFault::Wait);
        }
    };
    let _ = std::fs::remove_file(&settings_path);
    Ok(SrtRun {
        status_code: run.status_code,
        stdout: run.stdout,
        stderr: run.stderr,
        stdout_truncated: run.stdout_truncated,
        stderr_truncated: run.stderr_truncated,
        timed_out: run.timed_out,
        cancelled: run.cancelled,
    })
}

/// Write one settings document to a private temp file. Unix permissions
/// are 0600; the caller removes the file after the run (best effort: the
/// document holds paths, never secrets). Err names
/// SrtSpawnFault::Settings.
fn write_settings_file(
    settings: &serde_json::Value,
) -> Result<PathBuf, SrtSpawnFault> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let bytes =
        serde_json::to_vec(settings).map_err(|_| SrtSpawnFault::Settings)?;
    let path = std::env::temp_dir().join(format!(
        "siralos-srt-settings-{}-{}.json",
        std::process::id(),
        CANARY_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    match options.open(&path) {
        Ok(mut file) => {
            use std::io::Write as _;
            if file.write_all(&bytes).is_err() {
                let _ = std::fs::remove_file(&path);
                return Err(SrtSpawnFault::Settings);
            }
        }
        Err(_) => return Err(SrtSpawnFault::Settings),
    }
    Ok(path)
}
