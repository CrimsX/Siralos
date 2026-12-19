//! Permission-only command execution (ADR 0043, slice b).
//!
//! This backend runs one already-approved invocation - the plan's
//! program, argv words, environment, and working directory - and
//! nothing else. Approval is the authority, so the backend reports
//! [`SandboxAvailability::PermissionOnly`] instead of claiming an
//! isolation it does not have:
//!
//! - no filesystem isolation: the child holds the launching account's
//!   filesystem access;
//! - no network isolation: the child holds the launching account's
//!   network access;
//! - no process-tree guarantee: timeout and cancellation kill the
//!   direct shell child and ask the shared supervisor to terminate its tree
//!   best effort (`taskkill /T` with a PowerShell Toolhelp fallback on
//!   Windows, a `ps`/`kill` walk on Unix); descendants are not guaranteed to
//!   follow, and no process-tree confinement is claimed.
//!
//! The bounds that do exist are enforced by the shared supervisor:
//! stdout and stderr are capped, a cap overflow kills and reaps the
//! child, the wall-clock timeout and the cancellation signal do the
//! same, and stdin is closed. The environment is passed exactly as
//! bound after a defense-in-depth check that every name belongs to the
//! plan vocabulary; the parent environment is never inherited.
//!
//! The legacy direct (unapproved) `bash` path never runs here: the
//! tool keeps its refusal for a permission-only probe result, so this
//! backend executes only the prepared, approved value.

use std::process::{Command, Stdio};

use siralos_core::provider::CancellationSignal;
use siralos_core::runtime::sandbox::{
    PermissionOnlyReport, SandboxAvailability, SandboxBackend, SandboxCommand,
    SandboxError, SandboxLimits, SandboxOutput,
};

use crate::process::output_cap::{SuperviseFault, supervise_child};
use crate::process::sandbox_backend::is_plan_env_name;

/// Windows `CREATE_NO_WINDOW`: the child gets no console window; its
/// standard streams are already redirected to the supervisor's pipes.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The permission-only execution backend.
#[derive(Debug, Clone, Copy, Default)]
pub struct PermissionOnlyBackend;

impl PermissionOnlyBackend {
    /// Construct the backend.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl SandboxBackend for PermissionOnlyBackend {
    fn probe(&self) -> SandboxAvailability {
        SandboxAvailability::PermissionOnly(
            PermissionOnlyReport::account_access(),
        )
    }

    fn execute(
        &self,
        command: &SandboxCommand,
        limits: &SandboxLimits,
        cancellation: CancellationSignal<'_>,
    ) -> Result<SandboxOutput, SandboxError> {
        if command.env.iter().any(|(name, _)| !is_plan_env_name(name)) {
            // Defense in depth: the plan builder already produced this
            // vocabulary, so a name outside it means a direct caller
            // tried to bypass the credential allowlist. Nothing runs.
            return Err(SandboxError::ExecutionFailed);
        }
        let mut process = Command::new(&command.program);
        process
            .args(&command.args)
            .env_clear()
            .envs(command.env.iter().cloned())
            .current_dir(&command.workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            process.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child =
            process.spawn().map_err(|_| SandboxError::ExecutionFailed)?;
        let run = supervise_child(&mut child, limits, cancellation).map_err(
            |fault| match fault {
                SuperviseFault::Pipes
                | SuperviseFault::Wait
                | SuperviseFault::Reader => SandboxError::ExecutionFailed,
            },
        )?;
        Ok(SandboxOutput {
            status_code: run.status_code,
            stdout: run.stdout,
            stderr: run.stderr,
            stdout_truncated: run.stdout_truncated,
            stderr_truncated: run.stderr_truncated,
            timed_out: run.timed_out,
            cancelled: run.cancelled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::PermissionOnlyBackend;
    use crate::process::sandbox_backend::build_sandbox_env;
    use crate::process::shell::{
        PathShellResolver, SHELL_COMMAND_FLAG, ShellResolver,
    };
    use siralos_core::provider::CancellationToken;
    use siralos_core::runtime::sandbox::{
        PermissionOnlyReport, SandboxAvailability, SandboxBackend,
        SandboxCommand, SandboxError, SandboxLimits,
    };
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "siralos-permission-{label}-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    fn shell() -> PathBuf {
        PathShellResolver.resolve().expect("the host shell resolves")
    }

    fn limits(timeout_ms: u64, stdout: usize, stderr: usize) -> SandboxLimits {
        SandboxLimits {
            timeout_ms,
            stdout_max_bytes: stdout,
            stderr_max_bytes: stderr,
        }
    }

    fn command(
        workdir: &Path,
        command: &str,
        env: Vec<(String, String)>,
    ) -> SandboxCommand {
        SandboxCommand {
            program: shell().to_string_lossy().into_owned(),
            args: vec![SHELL_COMMAND_FLAG.to_owned(), command.to_owned()],
            env,
            workdir: workdir.to_path_buf(),
        }
    }

    fn env_from_parent(extra: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut parent: Vec<(String, String)> =
            std::env::vars().collect::<Vec<_>>();
        for (name, value) in extra {
            parent.push(((*name).to_owned(), (*value).to_owned()));
        }
        build_sandbox_env(&parent, &[])
    }

    fn text(output: &[u8]) -> String {
        String::from_utf8_lossy(output).into_owned()
    }

    #[test]
    fn probe_reports_permission_only_account_access() {
        let backend = PermissionOnlyBackend;
        assert_eq!(
            backend.probe(),
            SandboxAvailability::PermissionOnly(
                PermissionOnlyReport::account_access()
            )
        );
        assert_ne!(
            backend.probe(),
            SandboxAvailability::Available(
                siralos_core::runtime::sandbox::SandboxEnforcement::full()
            ),
            "permission-only never claims full enforcement"
        );
    }

    #[test]
    fn spawns_the_bound_program_and_returns_its_status() {
        let root = scratch("echo");
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, "echo hello", env_from_parent(&[])),
                &limits(30_000, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect("the approved command runs");
        assert_eq!(run.status_code, Some(0));
        assert!(text(&run.stdout).contains("hello"), "{:?}", run.stdout);
        assert!(!run.stdout_truncated && !run.stderr_truncated);
        assert!(!run.timed_out && !run.cancelled);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn passes_exactly_the_bound_environment_and_workdir() {
        let root = scratch("environment");
        let env = env_from_parent(&[
            ("LANG", "siralos-approved"),
            ("SIRALOS_UNLISTED", "leak"),
        ]);
        let probe = if cfg!(windows) {
            "if defined SIRALOS_UNLISTED (echo UNLISTED-PRESENT) else \
             (echo UNLISTED-ABSENT) & echo LANG=%LANG% & \
             echo marker>bound-workdir.txt"
        } else {
            "if [ -n \"${SIRALOS_UNLISTED+x}\" ]; then \
             echo UNLISTED-PRESENT; else echo UNLISTED-ABSENT; fi; \
             echo LANG=\"$LANG\"; echo marker > bound-workdir.txt"
        };
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, probe, env),
                &limits(30_000, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect("the approved command runs");
        assert_eq!(run.status_code, Some(0));
        let stdout = text(&run.stdout);
        assert!(stdout.contains("UNLISTED-ABSENT"), "{stdout:?}");
        assert!(!stdout.contains("leak"), "{stdout:?}");
        assert!(stdout.contains("LANG=siralos-approved"), "{stdout:?}");
        assert!(
            root.join("bound-workdir.txt").exists(),
            "the child starts in the bound working directory"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn passes_a_nonzero_exit_status_through() {
        let root = scratch("status");
        let exit = if cfg!(windows) { "exit /b 3" } else { "exit 3" };
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, exit, env_from_parent(&[])),
                &limits(30_000, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect("the approved command runs");
        assert_eq!(run.status_code, Some(3));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_environment_name_outside_the_vocabulary_refuses_before_spawn() {
        let root = scratch("refused-env");
        let marker = root.join("spawned.txt");
        let touch = if cfg!(windows) {
            "echo spawned>spawned.txt".to_owned()
        } else {
            "echo spawned > spawned.txt".to_owned()
        };
        let mut env = env_from_parent(&[]);
        env.push(("SIRALOS_OUTSIDE".to_owned(), "x".to_owned()));
        let error = PermissionOnlyBackend
            .execute(
                &command(&root, &touch, env),
                &limits(30_000, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect_err("a non-plan environment name refuses");
        assert_eq!(error, SandboxError::ExecutionFailed);
        assert!(!marker.exists(), "a refused call never spawns");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn stdout_flood(marker: &str) -> String {
        if cfg!(windows) {
            format!(
                "(for /L %i in (1,1,100000) do @echo \
                 0123456789012345678901234567890123456789) \
                 & ping -n 6 127.0.0.1 >NUL & echo late>{marker}"
            )
        } else {
            format!(
                "i=0; while [ $i -lt 100000 ]; do echo \
                 0123456789012345678901234567890123456789; \
                 i=$((i+1)); done; sleep 5; echo late > {marker}"
            )
        }
    }

    fn long_sleep(marker: &str) -> String {
        if cfg!(windows) {
            format!("ping -n 30 127.0.0.1 >NUL & echo late>{marker}")
        } else {
            format!("sleep 30; echo late > {marker}")
        }
    }

    #[test]
    fn stdout_past_the_cap_kills_the_child_and_flags_truncation() {
        let root = scratch("cap");
        let marker = "late-cap.txt";
        let start = Instant::now();
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, &stdout_flood(marker), env_from_parent(&[])),
                &limits(30_000, 256, 256),
                CancellationToken::new().signal(),
            )
            .expect("supervision completes");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap, not the timeout, ended the run: {:?}",
            start.elapsed()
        );
        assert!(run.stdout_truncated, "stdout overflowed its cap");
        assert_eq!(run.stdout.len(), 256, "retained bytes stop at the cap");
        assert!(run.status_code.is_none(), "a killed child has no status");
        assert!(!run.timed_out && !run.cancelled);
        assert!(
            !root.join(marker).exists(),
            "the child was killed before its post-flood command"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn stderr_flood(marker: &str) -> String {
        if cfg!(windows) {
            format!(
                "(for /L %i in (1,1,100000) do @echo \
                 0123456789012345678901234567890123456789 1>&2) \
                 & ping -n 6 127.0.0.1 >NUL & echo late>{marker}"
            )
        } else {
            format!(
                "i=0; while [ $i -lt 100000 ]; do echo \
                 0123456789012345678901234567890123456789 1>&2; \
                 i=$((i+1)); done; sleep 5; echo late > {marker}"
            )
        }
    }

    #[test]
    fn stderr_past_the_cap_kills_the_child_and_flags_truncation() {
        let root = scratch("stderr-cap");
        let marker = "late-stderr-cap.txt";
        let start = Instant::now();
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, &stderr_flood(marker), env_from_parent(&[])),
                &limits(30_000, 4_096, 256),
                CancellationToken::new().signal(),
            )
            .expect("supervision completes");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap, not the timeout, ended the run: {:?}",
            start.elapsed()
        );
        assert!(run.stderr_truncated, "stderr overflowed its cap");
        assert_eq!(run.stderr.len(), 256, "retained bytes stop at the cap");
        assert!(run.status_code.is_none(), "a killed child has no status");
        assert!(!run.timed_out && !run.cancelled);
        assert!(
            !root.join(marker).exists(),
            "the child was killed before its post-flood command"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stdin_is_closed_at_eof_and_yields_no_input() {
        let root = scratch("stdin");
        let probe = if cfg!(windows) {
            "set /p X= & if defined X (echo GOT) else (echo EMPTY)"
        } else {
            "if read -r line; then echo GOT; else echo EMPTY; fi"
        };
        let start = Instant::now();
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, probe, env_from_parent(&[])),
                &limits(5_000, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect("supervision completes");
        assert_eq!(run.status_code, Some(0));
        assert!(
            text(&run.stdout).contains("EMPTY"),
            "the child saw EOF, never inherited input: {:?}",
            run.stdout
        );
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "a blocked read would have hit the timeout: {:?}",
            start.elapsed()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn timeout_kills_the_child() {
        let root = scratch("timeout");
        let marker = "late-timeout.txt";
        let start = Instant::now();
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, &long_sleep(marker), env_from_parent(&[])),
                &limits(200, 4_096, 4_096),
                CancellationToken::new().signal(),
            )
            .expect("supervision completes");
        assert!(run.timed_out, "the wall clock won");
        assert!(run.status_code.is_none());
        assert!(!run.cancelled);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the timeout ended the run: {:?}",
            start.elapsed()
        );
        assert!(!root.join(marker).exists(), "the child was killed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancellation_kills_the_child() {
        let root = scratch("cancel");
        let marker = "late-cancel.txt";
        let flag =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token =
            CancellationToken::with_external(std::sync::Arc::clone(&flag));
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let run = PermissionOnlyBackend
            .execute(
                &command(&root, &long_sleep(marker), env_from_parent(&[])),
                &limits(30_000, 4_096, 4_096),
                token.signal(),
            )
            .expect("supervision completes");
        setter.join().expect("the cancelling thread joins");
        assert!(run.cancelled, "cancellation won");
        assert!(run.status_code.is_none());
        assert!(!run.timed_out);
        assert!(!root.join(marker).exists(), "the child was killed");
        let _ = std::fs::remove_dir_all(&root);
    }
}
