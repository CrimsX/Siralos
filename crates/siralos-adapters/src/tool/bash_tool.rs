//! The `bash` default Tool adapter: one approval-bound shell command.
//!
//! Every call prepares one exact [`CommandPlan`]: the command bytes,
//! the host-resolved shell program, the argv words the host will pass,
//! the canonical working directory, the environment policy identifier,
//! and the execution limits. The Host owns that prepared value across
//! the approval gate, and it is the value that executes - nothing
//! re-derives the argv between grant and launch - while the gate's
//! post-grant recheck re-runs the same shell resolution the plan used,
//! so a `PATH` swap denies instead of running another binary.
//!
//! This slice changes the identity, not the gate: the tool still
//! probes the sandbox backend before any launch and reports the typed
//! `sandbox_unavailable` refusal wherever enforcement is unproven
//! (every platform today). Commands keep bounded streams with explicit
//! truncation flags, the wall-clock timeout, cancellation, closed
//! stdin, and the explicit environment allowlist.
//!
//! The approval preview renders the plan and states, in one sentence,
//! that an approved command runs with the launching account's access:
//! under the permission-only model approval is the authority, and it
//! authorizes one exact invocation, not the repository state.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value, json};
use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::runtime::command::{
    CommandEnvironment, CommandLimits, CommandPlan, CommandPlanError,
    EnvPolicyId, MAX_COMMAND_PLAN_BYTES,
};
use siralos_core::runtime::sandbox::{
    SandboxAvailability, SandboxBackend, SandboxCommand, SandboxLimits,
};
use siralos_core::tool::{
    ApprovalPreparation, ApprovalPreview, CapabilityId,
    MAX_APPROVAL_PREVIEW_LINE_CHARS, PreparedAction, Tool, action_digest,
    canonical_input_json,
};

use crate::process::env_source::{EnvironmentSource, ProcessEnvironment};
use crate::process::sandbox_backend::{
    HostSandboxBackend, build_sandbox_env, truncate_bounded,
};
use crate::process::shell::{
    PathShellResolver, SHELL_COMMAND_FLAG, ShellResolver,
};
use crate::workspace::root::{WorkspaceRootError, resolve_workspace_root};

/// Tool name bound into approvals, digests, and checkpoints.
pub const BASH_TOOL_NAME: &str = "bash";
/// Capability guarding command execution.
pub const BASH_CAPABILITY: &str = "process.execute";
/// Maximum accepted command bytes: proposals are bounded before any
/// resolution, approval, probe, or execution.
pub const MAX_BASH_COMMAND_BYTES: usize = MAX_COMMAND_PLAN_BYTES;
/// The one environment policy this build implements.
///
/// The identifier is recorded beside the resolved environment in the
/// plan (and therefore in the approval digest); the launch passes the
/// bound pairs, never a re-derived list.
pub const BASH_ENV_POLICY: &str = "siralos.bash-env.v1";
/// The one sentence the approval preview states about what approval
/// does and does not mean (decision 183 §§1-2).
pub const BASH_ACCOUNT_ACCESS_NOTICE: &str =
    "An approved command runs with the launching account's OS access.";

fn bash_capability() -> CapabilityId {
    CapabilityId::parse(BASH_CAPABILITY)
        .expect("process.execute is a valid capability id")
}

fn env_policy() -> EnvPolicyId {
    EnvPolicyId::parse(BASH_ENV_POLICY)
        .expect("the bash environment policy identifier is valid")
}

/// The exact typed refusal when enforcement is unproven. One
/// platform-stable text on every host: the differential corpus pins
/// it byte-exactly, so per-platform detail lives in the unit tests
/// and ADR 0038 §2, never in the refusal string.
fn unavailable_message(reason: &str) -> String {
    format!(
        "bash execution is unavailable: {reason}. No enforcing \
        backend is pinned in this repository (ADR 0038 §2)."
    )
}

fn parse_command(input: &Value) -> Result<String, ToolExecutionResult> {
    let object = input.as_object().ok_or_else(|| {
        ToolExecutionResult::InvalidInput {
            message: "Input must be an object.".to_owned(),
        }
    })?;
    match object.get("command") {
        Some(Value::String(command)) => Ok(command.clone()),
        Some(_) => Err(ToolExecutionResult::InvalidInput {
            message: "command must be a string.".to_owned(),
        }),
        None => Err(ToolExecutionResult::InvalidInput {
            message: "command is required.".to_owned(),
        }),
    }
}

/// Why one `bash` call could not become a command plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BashPlanError {
    /// The fixed shell program is not resolvable on `PATH`.
    ShellUnresolved,
    /// The resolved invocation violates the plan invariants.
    InvalidPlan(CommandPlanError),
}

impl BashPlanError {
    fn message(self) -> &'static str {
        match self {
            Self::ShellUnresolved => {
                "the shell program is not resolvable on PATH"
            }
            Self::InvalidPlan(error) => error.message(),
        }
    }
}

/// The default `bash` Tool: one approval-bound shell command.
///
/// Requires a one-time host approval bound to the exact command plan,
/// and reports typed `SandboxUnavailable` wherever enforcement is
/// unproven. Registered in the interactive session tool set so the
/// refusal is reachable; execution runs only under a backend whose
/// live probe passes.
pub struct BashTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    backend: Rc<dyn SandboxBackend>,
    shell: Rc<dyn ShellResolver>,
    env: Rc<dyn EnvironmentSource>,
    workdir: PathBuf,
}

impl BashTool {
    /// Construct the adapter over a canonicalized workspace root,
    /// which becomes the confined working directory for commands
    /// run under an enforcing backend. The host backend answers
    /// every probe honestly negative, so this posture refuses
    /// without spawning on every platform: the differential corpus
    /// pins it byte-exactly through this constructor. Infallible
    /// execution posture is unchanged: the backend probes lazily at
    /// execution, never at construction.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be
    /// canonicalized.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Self::with_backend(root, Box::new(HostSandboxBackend))
    }

    /// Construct the adapter over an explicit backend: the
    /// production session selects the enforcing backend
    /// (`crate::process::enforcing_backend::SrtEnforcingBackend`)
    /// where its live probe passes (falling back to the host
    /// refusal), and the differential harness drives scripted
    /// backends through this constructor to pin the runner mapping
    /// deterministically. The backend probes lazily at execution,
    /// never at construction. Shell resolution stays the production
    /// `PATH` resolver.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be
    /// canonicalized.
    pub fn with_backend(
        root: &Path,
        backend: Box<dyn SandboxBackend>,
    ) -> Result<Self, WorkspaceRootError> {
        Self::with_backend_and_shell(
            root,
            backend,
            Box::new(PathShellResolver),
        )
    }

    /// Construct the adapter over an explicit backend and an explicit
    /// shell resolution seam.
    ///
    /// The seam is the same one preparation and the post-grant recheck
    /// use, so a test can drive a resolution change between the two
    /// without touching the host environment. The backend and the
    /// resolver probe lazily at their call sites, never at
    /// construction.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be
    /// canonicalized.
    pub fn with_backend_and_shell(
        root: &Path,
        backend: Box<dyn SandboxBackend>,
        shell: Box<dyn ShellResolver>,
    ) -> Result<Self, WorkspaceRootError> {
        Self::with_backend_shell_and_env(
            root,
            backend,
            shell,
            Box::new(ProcessEnvironment),
        )
    }

    /// Construct the adapter over an explicit backend, shell resolution,
    /// and environment source.
    ///
    /// The environment source is the seam preparation and the post-grant
    /// recheck both read, so a test can change what the host would launch
    /// without touching the real process environment. Production uses
    /// [`ProcessEnvironment`].
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be
    /// canonicalized.
    pub fn with_backend_shell_and_env(
        root: &Path,
        backend: Box<dyn SandboxBackend>,
        shell: Box<dyn ShellResolver>,
        env: Box<dyn EnvironmentSource>,
    ) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: BASH_TOOL_NAME.to_owned(),
                description:
                    "Run one shell command under sandbox enforcement. Requires a one-time host approval for the exact command; reports typed unavailable where enforcement is unproven."
                        .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "Exact shell command to run under sandbox enforcement."
                        }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            },
            capability: bash_capability(),
            backend: Rc::from(backend),
            shell: Rc::from(shell),
            env: Rc::from(env),
            workdir: resolve_workspace_root(root)?,
        })
    }

    /// Build the one plan a command is approved and executed as.
    ///
    /// Resolution happens here, once, and the result is carried in the
    /// plan: execution never resolves again, so the program that runs
    /// is the program the approval bound.
    fn plan_for(&self, command: &str) -> Result<CommandPlan, BashPlanError> {
        let shell_program = self
            .shell
            .resolve()
            .map_err(|_error| BashPlanError::ShellUnresolved)?;
        let environment = CommandEnvironment::new(
            env_policy(),
            build_sandbox_env(&self.env.snapshot(), &[]),
        )
        .map_err(BashPlanError::InvalidPlan)?;
        let tool_limits = SandboxLimits::default_tool_limits();
        let limits = CommandLimits::new(
            tool_limits.timeout_ms,
            tool_limits.stdout_max_bytes,
            tool_limits.stderr_max_bytes,
        )
        .map_err(BashPlanError::InvalidPlan)?;
        CommandPlan::new(
            command.as_bytes().to_vec(),
            shell_program,
            vec![SHELL_COMMAND_FLAG.to_owned(), command.to_owned()],
            self.workdir.clone(),
            environment,
            limits,
        )
        .map_err(BashPlanError::InvalidPlan)
    }
}

impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn requires_approval(&self) -> bool {
        true
    }

    /// Prepare the exact invocation the approval binds.
    ///
    /// Invalid, oversized, or unresolvable input is refused here, so
    /// no approval prompt and no probe ever happens for a call that
    /// could not run. On success the returned value carries the plan,
    /// its preview, and its canonical binding: the Host executes that
    /// value, never a re-derived version of it.
    ///
    /// The preview reports the backend's live enforcement, so an
    /// approved call probes here (for the reviewer's report) and again
    /// at launch (for the decision). The launch never reuses the
    /// review-time observation: availability observed while a human
    /// reads a prompt is not availability at execution.
    fn prepare_approval(
        &self,
        input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ApprovalPreparation {
        let command = match parse_command(input) {
            Ok(command) => command,
            Err(result) => {
                return ApprovalPreparation::Refused(
                    result.message().to_owned(),
                );
            }
        };
        if command.len() > MAX_BASH_COMMAND_BYTES {
            return ApprovalPreparation::Refused(format!(
                "Command is too large ({} bytes; limit {}).",
                command.len(),
                MAX_BASH_COMMAND_BYTES
            ));
        }
        let plan = match self.plan_for(&command) {
            Ok(plan) => plan,
            Err(error) => {
                return ApprovalPreparation::Refused(
                    error.message().to_owned(),
                );
            }
        };
        let preview = plan_preview(self.backend.as_ref(), &plan);
        let binding = plan.binding();
        let plan_digest = plan.digest();
        let canonical_input = canonical_input_json(input);
        ApprovalPreparation::Prepared(Box::new(BashPreparedAction {
            plan,
            backend: Rc::clone(&self.backend),
            shell: Rc::clone(&self.shell),
            env: Rc::clone(&self.env),
            canonical_input,
            preview,
            binding,
            plan_digest,
        }))
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let command = match parse_command(input) {
            Ok(command) => command,
            Err(result) => return result,
        };
        if command.len() > MAX_BASH_COMMAND_BYTES {
            return ToolExecutionResult::InvalidInput {
                message: format!(
                    "Command is too large ({} bytes; limit {}).",
                    command.len(),
                    MAX_BASH_COMMAND_BYTES
                ),
            };
        }
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Command was cancelled.".to_owned(),
            };
        }
        // The direct (unapproved) path keeps the established order
        // exactly: probe first, then resolve and run. The corpus pins
        // this posture through `BashTool::new` and the scripted
        // backends.
        match self.backend.probe() {
            SandboxAvailability::Available(_) => {
                let plan = match self.plan_for(&command) {
                    Ok(plan) => plan,
                    Err(error) => {
                        return ToolExecutionResult::Failed {
                            message: format!(
                                "bash could not prepare its command plan: {}.",
                                error.message()
                            ),
                        };
                    }
                };
                let canonical_input = canonical_input_json(input);
                run_plan(
                    self.backend.as_ref(),
                    &plan,
                    &canonical_input,
                    cancellation,
                )
            }
            SandboxAvailability::Unavailable(reason) => {
                ToolExecutionResult::SandboxUnavailable {
                    message: unavailable_message(reason.message()),
                }
            }
        }
    }
}

/// The prepared form of one `bash` call: the exact plan, its preview,
/// and its binding, owned by the Host from preparation to execution.
struct BashPreparedAction {
    plan: CommandPlan,
    backend: Rc<dyn SandboxBackend>,
    shell: Rc<dyn ShellResolver>,
    env: Rc<dyn EnvironmentSource>,
    canonical_input: String,
    preview: ApprovalPreview,
    binding: String,
    plan_digest: String,
}

impl BashPreparedAction {
    /// Re-run the shell resolution the plan used and compare.
    ///
    /// A different answer means the host would now launch something
    /// other than the approved program, so the call refuses. The
    /// recorded program is never replaced: this is a denial check, not
    /// a re-resolution.
    fn recheck_shell(&self) -> Result<(), String> {
        match self.shell.resolve() {
            Ok(program) if program == self.plan.shell_program() => Ok(()),
            Ok(_) => {
                Err("the resolved shell program changed after preparation"
                    .to_owned())
            }
            Err(_) => {
                Err("the shell program is no longer resolvable on PATH"
                    .to_owned())
            }
        }
    }

    /// Rebuild the environment the plan bound and compare it exactly.
    ///
    /// A different resolved list means the launch would receive an
    /// environment the approval did not cover, so the call refuses. The
    /// plan is never rewritten.
    fn recheck_environment(&self) -> Result<(), String> {
        let current = build_sandbox_env(&self.env.snapshot(), &[]);
        if current.as_slice() == self.plan.environment().vars() {
            Ok(())
        } else {
            Err("the resolved environment changed after preparation"
                .to_owned())
        }
    }

    /// Both resolution checks, in a stable order.
    fn recheck_resolutions(&self) -> Result<(), String> {
        self.recheck_shell()?;
        self.recheck_environment()
    }
}

impl PreparedAction for BashPreparedAction {
    fn preview(&self) -> ApprovalPreview {
        self.preview.clone()
    }

    fn binding(&self) -> String {
        self.binding.clone()
    }

    fn plan_digest(&self) -> Option<&str> {
        Some(&self.plan_digest)
    }

    fn recheck(&self) -> Result<(), String> {
        self.recheck_resolutions()
    }

    fn execute(
        self: Box<Self>,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "The prepared action was cancelled before execution."
                    .to_owned(),
            };
        }
        // Defense in depth: the same resolutions are rechecked at the
        // launch boundary, and the plan is what runs either way.
        if let Err(reason) = self.recheck_resolutions() {
            return ToolExecutionResult::Denied {
                message: format!("bash denied before launch: {reason}."),
            };
        }
        match self.backend.probe() {
            SandboxAvailability::Available(_) => run_plan(
                self.backend.as_ref(),
                &self.plan,
                &self.canonical_input,
                cancellation,
            ),
            SandboxAvailability::Unavailable(reason) => {
                ToolExecutionResult::SandboxUnavailable {
                    message: unavailable_message(reason.message()),
                }
            }
        }
    }
}

/// Reviewable preview of one prepared plan: the exact command, both
/// digests, the resolved shell program and argv policy, the canonical
/// working directory, the environment policy, the limits, the
/// account-access sentence, and the enforcement the backend's probe
/// reports today. Read-only over the host backend; the enforcing
/// backend's probe runs its live canary (a sandboxed no-op), never
/// the proposed command.
fn plan_preview(
    backend: &dyn SandboxBackend,
    plan: &CommandPlan,
) -> ApprovalPreview {
    let command =
        plan.command_text().unwrap_or("<command bytes are not UTF-8>");
    let command_chars = command.chars().count();
    // Character bound is the shared core approval bound; the marker
    // wording stays unit-accurate per tool (characters here, lines
    // in the mutation previews).
    let shown: String =
        command.chars().take(MAX_APPROVAL_PREVIEW_LINE_CHARS).collect();
    let mut lines = vec![
        format!("command: {shown}"),
        format!("command sha256 {}", plan.command_digest()),
        format!("plan sha256 {}", plan.digest()),
        format!("shell: {}", bounded_line(plan.shell_program_text())),
        format!(
            "argv: {} words: {SHELL_COMMAND_FLAG}, then the command word (never re-split)",
            plan.shell_args().len()
        ),
        format!("cwd: {}", bounded_line(plan.working_directory_text())),
        bounded_line(&env_preview_line(plan)),
        bounded_line(&format!(
            "env: policy {}; values bound, never shown; HOME/USERPROFILE and TEMP/TMP pass through (no private run directory)",
            plan.environment().policy().as_str()
        )),
        format!(
            "limits: timeout {} ms, stdout {} bytes, stderr {} bytes",
            plan.limits().timeout_ms(),
            plan.limits().stdout_max_bytes(),
            plan.limits().stderr_max_bytes()
        ),
        BASH_ACCOUNT_ACCESS_NOTICE.to_owned(),
    ];
    if command_chars > MAX_APPROVAL_PREVIEW_LINE_CHARS {
        lines.push(format!(
            "({} more characters)",
            command_chars - MAX_APPROVAL_PREVIEW_LINE_CHARS
        ));
    }
    match backend.probe() {
        SandboxAvailability::Available(_) => {
            lines.push("enforcement: live probe passed".to_owned());
        }
        SandboxAvailability::Unavailable(reason) => {
            lines.push(format!("enforcement: {}", reason.message()));
        }
    }
    ApprovalPreview {
        title: format!("bash {}", &plan.command_digest()[..8]),
        lines,
    }
}

/// The environment preview: variable names only, never a value.
///
/// Values are bound into the plan digest and passed to the launch, but
/// they are plan material only: no frontend, log, or audit record sees
/// one. The policy identifier and the pass-through statement render on
/// their own line so the name list is not crowded out of its bound.
fn env_preview_line(plan: &CommandPlan) -> String {
    let names: Vec<&str> = plan.environment().names().collect();
    let listed =
        if names.is_empty() { "none".to_owned() } else { names.join(", ") };
    format!("env names: {listed}")
}

/// Bound one host-supplied preview line to the shared character cap,
/// marking a cut explicitly instead of showing a silent prefix.
fn bounded_line(text: &str) -> String {
    if text.chars().count() <= MAX_APPROVAL_PREVIEW_LINE_CHARS {
        return text.to_owned();
    }
    let kept: String = text
        .chars()
        .take(MAX_APPROVAL_PREVIEW_LINE_CHARS.saturating_sub(1))
        .collect();
    format!("{kept}…")
}

/// The backend limits the plan's bounds map onto for this slice.
fn sandbox_limits(limits: CommandLimits) -> SandboxLimits {
    SandboxLimits {
        timeout_ms: limits.timeout_ms(),
        stdout_max_bytes: limits.stdout_max_bytes(),
        stderr_max_bytes: limits.stderr_max_bytes(),
    }
}

/// Run exactly one prepared plan: the plan's program, argv, working
/// directory, bound environment, and limits, never a re-derivation.
/// Cancellation observed before the outcome is recorded wins over
/// completion. A stream that exceeds its cap is a typed output-limit
/// failure: the backend stopped the child, the retained bytes stop at
/// the cap, and success is unreachable beside truncation.
fn run_plan(
    backend: &dyn SandboxBackend,
    plan: &CommandPlan,
    canonical_input: &str,
    cancellation: CancellationSignal<'_>,
) -> ToolExecutionResult {
    let limits = sandbox_limits(plan.limits());
    let env = plan.environment().vars().to_vec();
    let outcome = match backend.execute(
        &SandboxCommand {
            program: plan.shell_program_text().to_owned(),
            args: plan.shell_args().to_vec(),
            env,
            workdir: plan.working_directory().to_path_buf(),
        },
        &limits,
        cancellation,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            return ToolExecutionResult::Failed {
                message: error.message().to_owned(),
            };
        }
    };
    if outcome.cancelled || cancellation.is_cancelled() {
        return ToolExecutionResult::Cancelled {
            message: "Command was cancelled.".to_owned(),
        };
    }
    if outcome.timed_out {
        return ToolExecutionResult::TimedOut {
            message: "Command exceeded its wall-clock limit.".to_owned(),
        };
    }
    let (stdout, cut_stdout) =
        truncate_bounded(&outcome.stdout, limits.stdout_max_bytes);
    let (stderr, cut_stderr) =
        truncate_bounded(&outcome.stderr, limits.stderr_max_bytes);
    let stdout_truncated = cut_stdout || outcome.stdout_truncated;
    let stderr_truncated = cut_stderr || outcome.stderr_truncated;
    if stdout_truncated || stderr_truncated {
        let (stream, cap) = if stdout_truncated {
            ("stdout", limits.stdout_max_bytes)
        } else {
            ("stderr", limits.stderr_max_bytes)
        };
        return ToolExecutionResult::OutputLimit {
            message: format!(
                "bash {stream} output exceeded its {cap}-byte limit; the command was stopped and no further output was retained."
            ),
        };
    }
    let digest = action_digest(BASH_TOOL_NAME, canonical_input, None);
    let status = outcome.status_code;
    let summary = match status {
        Some(0) => "bash exited with status 0".to_owned(),
        Some(code) => format!("bash exited with status {code}"),
        None => "bash ended without a status code".to_owned(),
    };
    let output = json!({
        "command_digest": digest.as_str(),
        "status": status,
        "timed_out": outcome.timed_out,
        "stdout_truncated": false,
        "stderr_truncated": false,
        "stdout": String::from_utf8_lossy(&stdout),
        "stderr": String::from_utf8_lossy(&stderr),
    });
    match status {
        Some(0) => ToolExecutionResult::Success { output, summary },
        _ => ToolExecutionResult::Failed { message: summary },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BASH_ACCOUNT_ACCESS_NOTICE, BASH_ENV_POLICY, BASH_TOOL_NAME, BashTool,
        MAX_APPROVAL_PREVIEW_LINE_CHARS, MAX_BASH_COMMAND_BYTES, bounded_line,
        plan_preview, run_plan, unavailable_message,
    };
    use crate::process::env_source::EnvironmentSource;
    use crate::process::shell::{
        SHELL_COMMAND_FLAG, ShellResolutionError, ShellResolver,
    };
    use serde_json::json;
    use siralos_core::provider::{CancellationToken, ToolExecutionResult};
    use siralos_core::runtime::command::CommandPlan;
    use siralos_core::runtime::sandbox::{
        SandboxAvailability, SandboxBackend, SandboxCommand,
        SandboxEnforcement, SandboxError, SandboxLimits, SandboxOutput,
        SandboxUnavailableReason,
    };
    use siralos_core::tool::{ApprovalPreparation, PreparedAction, Tool};
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::rc::Rc;

    /// A resolver that always answers the same absolute program.
    struct FixedShell(PathBuf);

    impl ShellResolver for FixedShell {
        fn resolve(&self) -> Result<PathBuf, ShellResolutionError> {
            Ok(self.0.clone())
        }
    }

    /// A resolver whose answer a test can swap, or unset.
    #[derive(Clone)]
    struct SwappableShell(Rc<RefCell<Option<PathBuf>>>);

    impl ShellResolver for SwappableShell {
        fn resolve(&self) -> Result<PathBuf, ShellResolutionError> {
            self.0.borrow().clone().ok_or(ShellResolutionError::NotFound)
        }
    }

    /// An environment source whose snapshot a test can swap.
    #[derive(Clone)]
    struct SwappableEnvironment(Rc<RefCell<Vec<(String, String)>>>);

    impl EnvironmentSource for SwappableEnvironment {
        fn snapshot(&self) -> Vec<(String, String)> {
            self.0.borrow().clone()
        }
    }

    /// A resolver that counts its calls and always fails.
    #[derive(Clone, Default)]
    struct CountingResolve(Rc<Cell<usize>>);

    impl ShellResolver for CountingResolve {
        fn resolve(&self) -> Result<PathBuf, ShellResolutionError> {
            self.0.set(self.0.get() + 1);
            Err(ShellResolutionError::NotFound)
        }
    }

    /// A backend that records every probe and execution.
    struct CountingBackend {
        probes: Rc<Cell<usize>>,
        executed: Rc<Cell<usize>>,
        availability: SandboxAvailability,
    }

    impl CountingBackend {
        fn available() -> Self {
            Self {
                probes: Rc::new(Cell::new(0)),
                executed: Rc::new(Cell::new(0)),
                availability: SandboxAvailability::Available(
                    SandboxEnforcement::full(),
                ),
            }
        }

        fn unavailable() -> Self {
            Self {
                probes: Rc::new(Cell::new(0)),
                executed: Rc::new(Cell::new(0)),
                availability: SandboxAvailability::Unavailable(
                    SandboxUnavailableReason::EnforcementUnsupported,
                ),
            }
        }
    }

    impl SandboxBackend for CountingBackend {
        fn probe(&self) -> SandboxAvailability {
            self.probes.set(self.probes.get() + 1);
            self.availability
        }

        fn execute(
            &self,
            _command: &SandboxCommand,
            _limits: &SandboxLimits,
            _cancellation: siralos_core::provider::CancellationSignal<'_>,
        ) -> Result<SandboxOutput, SandboxError> {
            self.executed.set(self.executed.get() + 1);
            Err(SandboxError::ExecutionFailed)
        }
    }

    /// A backend that replays one canned outcome under full
    /// enforcement and captures the exact command it received.
    struct Scripted {
        output: SandboxOutput,
        seen: Rc<RefCell<Option<SandboxCommand>>>,
    }

    impl SandboxBackend for Scripted {
        fn probe(&self) -> SandboxAvailability {
            SandboxAvailability::Available(SandboxEnforcement::full())
        }

        fn execute(
            &self,
            command: &SandboxCommand,
            _limits: &SandboxLimits,
            _cancellation: siralos_core::provider::CancellationSignal<'_>,
        ) -> Result<SandboxOutput, SandboxError> {
            *self.seen.borrow_mut() = Some(command.clone());
            Ok(self.output.clone())
        }
    }

    fn empty_output() -> SandboxOutput {
        SandboxOutput {
            status_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
        }
    }

    fn test_shell() -> PathBuf {
        std::env::temp_dir().join("siralos-test-shell")
    }

    fn other_shell() -> PathBuf {
        std::env::temp_dir().join("siralos-other-shell")
    }

    fn tool_with(
        backend: Box<dyn SandboxBackend>,
        shell: Box<dyn ShellResolver>,
    ) -> BashTool {
        BashTool::with_backend_and_shell(&std::env::temp_dir(), backend, shell)
            .expect("test root resolves")
    }

    fn tool_with_env(
        backend: Box<dyn SandboxBackend>,
        shell: Box<dyn ShellResolver>,
        env: Box<dyn EnvironmentSource>,
    ) -> BashTool {
        BashTool::with_backend_shell_and_env(
            &std::env::temp_dir(),
            backend,
            shell,
            env,
        )
        .expect("test root resolves")
    }

    fn fixed_environment() -> Rc<RefCell<Vec<(String, String)>>> {
        Rc::new(RefCell::new(vec![
            ("HOME".to_owned(), "/home/reviewer".to_owned()),
            ("TEMP".to_owned(), "/tmp/parent".to_owned()),
        ]))
    }

    fn tool() -> BashTool {
        tool_with(
            Box::new(CountingBackend::unavailable()),
            Box::new(FixedShell(test_shell())),
        )
    }

    fn plan_for(tool: &BashTool, command: &str) -> CommandPlan {
        tool.plan_for(command).expect("plan builds")
    }

    fn prepared(tool: &BashTool, command: &str) -> Box<dyn PreparedAction> {
        let token = CancellationToken::new();
        match tool
            .prepare_approval(&json!({"command": command}), token.signal())
        {
            ApprovalPreparation::Prepared(prepared) => prepared,
            other => {
                panic!("expected a prepared action, got {}", kind(&other))
            }
        }
    }

    fn kind(preparation: &ApprovalPreparation) -> &'static str {
        match preparation {
            ApprovalPreparation::Unprepared => "unprepared",
            ApprovalPreparation::Prepared(_) => "prepared",
            ApprovalPreparation::Refused(_) => "refused",
        }
    }

    fn refusal(preparation: ApprovalPreparation) -> String {
        match preparation {
            ApprovalPreparation::Refused(reason) => reason,
            other => panic!("expected a refusal, got {}", kind(&other)),
        }
    }

    #[test]
    fn bash_requires_approval_and_advertises_the_contract() {
        use siralos_core::tool::CapabilityId;
        let tool = tool();
        assert!(tool.requires_approval());
        assert_eq!(tool.definition().name, BASH_TOOL_NAME);
        assert_eq!(
            tool.capability(),
            &CapabilityId::parse(super::BASH_CAPABILITY)
                .expect("test capability parses")
        );
    }

    #[test]
    fn malformed_inputs_are_invalid_before_any_resolution_or_probe() {
        let resolve_calls = Rc::new(Cell::new(0));
        let backend = CountingBackend::unavailable();
        let probes = Rc::clone(&backend.probes);
        let tool = tool_with(
            Box::new(backend),
            Box::new(CountingResolve(Rc::clone(&resolve_calls))),
        );
        let token = CancellationToken::new();
        for input in [json!({}), json!({"command": 42}), json!("bash")] {
            let invalid = match tool.execute(&input, token.signal()) {
                ToolExecutionResult::InvalidInput { message } => message,
                other => {
                    panic!("expected invalid input for {input}: {other:?}")
                }
            };
            let reason =
                refusal(tool.prepare_approval(&input, token.signal()));
            assert_eq!(
                reason, invalid,
                "preparation refuses with the exact input message"
            );
        }
        assert_eq!(
            resolve_calls.get(),
            0,
            "malformed input never reaches shell resolution"
        );
        assert_eq!(probes.get(), 0, "malformed input never probes");
        let oversize = "x".repeat(MAX_BASH_COMMAND_BYTES + 1);
        assert!(matches!(
            tool.execute(&json!({"command": oversize}), token.signal()),
            ToolExecutionResult::InvalidInput { .. }
        ));
        let oversize_reason =
            refusal(tool.prepare_approval(
                &json!({"command": oversize}),
                token.signal(),
            ));
        assert!(oversize_reason.contains("too large"), "{oversize_reason}");
        assert_eq!(
            resolve_calls.get(),
            0,
            "an oversized command never reaches shell resolution"
        );
        assert_eq!(probes.get(), 0);
        // Unknown fields are ignored, exactly like the mutation
        // tools: the schema documents the contract, the parser reads
        // the known fields, and nothing unknown influences execution.
        let with_extra = json!({"command": "ok", "extra": true});
        assert!(
            matches!(
                tool.execute(&with_extra, token.signal()),
                ToolExecutionResult::SandboxUnavailable { .. }
            ),
            "{with_extra}"
        );
        assert_eq!(probes.get(), 1, "a valid call reaches the probe");
    }

    #[test]
    fn preview_binds_the_exact_command_bytes() {
        let tool = tool();
        let preview = prepared(&tool, "echo hi").preview();
        let text = preview.lines.join(
            "
",
        );
        assert!(text.contains("echo hi"), "{text:?}");
        assert!(text.contains("sha256"), "{text:?}");
        assert!(text.contains("enforcement:"), "{text:?}");
    }

    #[test]
    fn preview_renders_the_plan_elements_and_the_account_notice() {
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(CountingBackend::unavailable()),
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let plan = plan_for(&tool, "echo hi");
        let backend = CountingBackend::unavailable();
        let preview = plan_preview(&backend, &plan);
        let text = preview.lines.join(
            "
",
        );
        for expected in [
            "command: echo hi".to_owned(),
            format!("command sha256 {}", plan.command_digest()),
            format!("plan sha256 {}", plan.digest()),
            format!("shell: {}", plan.shell_program_text()),
            format!("argv: 2 words: {SHELL_COMMAND_FLAG}"),
            format!("cwd: {}", plan.working_directory_text()),
            "env names: HOME, TEMP, NO_COLOR, FORCE_COLOR, TERM, GIT_TERMINAL_PROMPT"
                .to_owned(),
            format!(
                "env: policy {BASH_ENV_POLICY}; values bound, never shown; HOME/USERPROFILE and TEMP/TMP pass through (no private run directory)"
            ),
            format!(
                "limits: timeout {} ms, stdout {} bytes, stderr {} bytes",
                plan.limits().timeout_ms(),
                plan.limits().stdout_max_bytes(),
                plan.limits().stderr_max_bytes()
            ),
        ] {
            assert!(
                text.contains(&expected),
                "{expected:?}
{text}"
            );
        }
        assert!(
            !text.contains("/home/reviewer") && !text.contains("/tmp/parent"),
            "the preview never renders an environment value: {text}"
        );
        assert!(
            preview
                .lines
                .iter()
                .any(|line| line == BASH_ACCOUNT_ACCESS_NOTICE),
            "the account-access sentence renders verbatim: {text}"
        );
        assert!(
            BASH_ACCOUNT_ACCESS_NOTICE
                .contains("launching account's OS access"),
            "the sentence states whose access applies"
        );
        assert!(
            text.contains(
                SandboxUnavailableReason::EnforcementUnsupported.message()
            ),
            "the honest refusal stays visible: {text}"
        );
        // The title stays the command-identity prefix the frontends
        // already show.
        assert_eq!(
            preview.title,
            format!("bash {}", &plan.command_digest()[..8])
        );
        // A passing probe reports availability instead of a reason.
        let available = CountingBackend::available();
        let passed = plan_preview(&available, &plan);
        assert!(
            passed
                .lines
                .iter()
                .any(|line| line == "enforcement: live probe passed"),
            "{:?}",
            passed.lines
        );
    }

    #[test]
    fn prepared_approval_carries_the_exact_plan_binding() {
        let tool = tool();
        let first = prepared(&tool, "echo hi");
        let second = prepared(&tool, "echo hi");
        assert_eq!(
            first.binding(),
            second.binding(),
            "the same resolution and command bind identically"
        );
        assert_eq!(first.preview(), second.preview());
        let binding = first.binding();
        for expected in [
            "siralos.command-plan.v1".to_owned(),
            format!("shell:{}:", test_shell().to_string_lossy().len()),
            format!("env.policy:{}:{BASH_ENV_POLICY}", BASH_ENV_POLICY.len()),
            "env.count:".to_owned(),
            "env.0.name:".to_owned(),
            "env.0.value:".to_owned(),
        ] {
            assert!(
                binding.contains(&expected),
                "{expected:?}
{binding}"
            );
        }
        let other = prepared(&tool, "echo mutated");
        assert_ne!(
            other.binding(),
            binding,
            "a different command binds differently"
        );
    }

    #[test]
    fn prepared_recheck_rejects_a_shell_swap() {
        let shell: Rc<RefCell<Option<PathBuf>>> =
            Rc::new(RefCell::new(Some(test_shell())));
        let tool = tool_with(
            Box::new(CountingBackend::unavailable()),
            Box::new(SwappableShell(Rc::clone(&shell))),
        );
        let action = prepared(&tool, "echo hi");
        assert_eq!(action.recheck(), Ok(()), "the same resolution accepts");
        let binding = action.binding();
        *shell.borrow_mut() = Some(other_shell());
        let reason = action.recheck().expect_err("the swap must refuse");
        assert!(reason.contains("changed after preparation"), "{reason:?}");
        assert_eq!(
            action.binding(),
            binding,
            "the refusal never rewrites the prepared binding"
        );
        // A resolution that disappears is refused the same way.
        *shell.borrow_mut() = None;
        let reason = action.recheck().expect_err("the loss must refuse");
        assert!(reason.contains("no longer resolvable"), "{reason:?}");
    }

    #[test]
    fn prepare_refuses_when_the_shell_cannot_be_resolved() {
        let tool = tool_with(
            Box::new(CountingBackend::unavailable()),
            Box::new(CountingResolve(Rc::new(Cell::new(0)))),
        );
        let reason = refusal(tool.prepare_approval(
            &json!({"command": "echo hi"}),
            CancellationToken::new().signal(),
        ));
        assert!(reason.contains("not resolvable on PATH"), "{reason:?}");
    }

    #[test]
    fn cancelled_calls_refuse_before_any_probe() {
        let backend = CountingBackend::unavailable();
        let probes = Rc::clone(&backend.probes);
        let tool =
            tool_with(Box::new(backend), Box::new(FixedShell(test_shell())));
        let token = CancellationToken::new();
        token.cancel();
        assert!(matches!(
            tool.execute(
                &json!({"command": "echo never-runs"}),
                token.signal()
            ),
            ToolExecutionResult::Cancelled { .. }
        ));
        assert_eq!(probes.get(), 0, "cancellation precedes the probe");
    }

    #[test]
    fn execution_without_enforcement_is_typed_unavailable() {
        let tool = BashTool::new(&std::env::temp_dir()).expect("tool");
        let token = CancellationToken::new();
        let refused = tool
            .execute(&json!({"command": "echo never-runs"}), token.signal());
        assert!(
            matches!(refused, ToolExecutionResult::SandboxUnavailable { .. }),
            "{refused:?}"
        );
    }

    #[test]
    fn unavailability_names_the_absent_backend() {
        let message = unavailable_message(
            "the backend cannot express the required enforcement",
        );
        assert!(
            message.contains("bash execution is unavailable")
                && message.contains("No enforcing backend is pinned"),
            "{message:?}"
        );
    }

    #[test]
    fn outcome_mapping_flags_truncation_and_timeout() {
        let tool = tool();
        let plan = plan_for(&tool, "echo hi");
        let input = r#"{"command":"echo hi"}"#;
        // Timeout wins over status.
        let timed = run_plan(
            &Scripted {
                output: SandboxOutput { timed_out: true, ..empty_output() },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(timed, ToolExecutionResult::TimedOut { .. }),
            "{timed:?}"
        );
        // Nonzero status fails even with exact bytes.
        let failed = run_plan(
            &Scripted {
                output: SandboxOutput {
                    status_code: Some(3),
                    stdout: b"out".to_vec(),
                    ..empty_output()
                },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(failed, ToolExecutionResult::Failed { .. }),
            "{failed:?}"
        );
        // Cancellation observed at the boundary wins.
        let cancelled = run_plan(
            &Scripted {
                output: SandboxOutput { cancelled: true, ..empty_output() },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(cancelled, ToolExecutionResult::Cancelled { .. }),
            "{cancelled:?}"
        );
    }

    #[test]
    fn constructed_command_is_shell_shaped_with_confined_workdir() {
        // The contract shape, asserted on the real construction path:
        // the resolved shell program is the program, the model
        // command is one argument word (never a re-split shell
        // string), and the workdir is the canonical workspace root
        // (never an unconfined host default).
        let seen: Rc<RefCell<Option<SandboxCommand>>> =
            Rc::new(RefCell::new(None));
        let tool = tool_with(
            Box::new(Scripted {
                output: empty_output(),
                seen: Rc::clone(&seen),
            }),
            Box::new(FixedShell(test_shell())),
        );
        let outcome = tool.execute(
            &json!({"command": "echo hi"}),
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(outcome, ToolExecutionResult::Success { .. }),
            "{outcome:?}"
        );
        let plan = plan_for(&tool, "echo hi");
        let command = seen.borrow().clone().expect("backend ran");
        assert_eq!(command.program, plan.shell_program_text());
        assert_eq!(
            command.args,
            vec![SHELL_COMMAND_FLAG.to_owned(), "echo hi".to_owned()]
        );
        assert_ne!(command.program, "echo hi");
        assert_eq!(command.workdir, plan.working_directory().to_path_buf());
        assert_ne!(command.workdir, std::env::temp_dir());
    }

    #[test]
    fn prepared_action_executes_the_approved_plan() {
        // The executed command is exactly the prepared plan's: the
        // program, argv, working directory, and environment the approval
        // bound are the ones the backend receives.
        let seen: Rc<RefCell<Option<SandboxCommand>>> =
            Rc::new(RefCell::new(None));
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(Scripted {
                output: empty_output(),
                seen: Rc::clone(&seen),
            }),
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let plan = plan_for(&tool, "echo hi");
        let action = prepared(&tool, "echo hi");
        let outcome = action.execute(CancellationToken::new().signal());
        assert!(
            matches!(outcome, ToolExecutionResult::Success { .. }),
            "{outcome:?}"
        );
        let command = seen.borrow().clone().expect("backend ran");
        assert_eq!(command.program, plan.shell_program_text());
        assert_eq!(command.args, plan.shell_args().to_vec());
        assert_eq!(command.workdir, plan.working_directory().to_path_buf());
        assert_eq!(command.env, plan.environment().vars().to_vec());
        let kept = |name: &str| {
            command
                .env
                .iter()
                .find(|(kept_name, _)| kept_name == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(kept("HOME"), Some("/home/reviewer"));
        assert_eq!(kept("TEMP"), Some("/tmp/parent"));
        assert_eq!(kept("TERM"), Some("dumb"), "fixed values still win");
    }

    #[test]
    fn preview_lines_are_bounded_with_an_explicit_cut() {
        let short = "a".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS);
        assert_eq!(bounded_line(&short), short);
        let long = "b".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20);
        let bounded = bounded_line(&long);
        assert_eq!(
            bounded.chars().count(),
            MAX_APPROVAL_PREVIEW_LINE_CHARS,
            "the cut respects the shared cap"
        );
        assert!(bounded.ends_with('…'), "the cut is explicit: {bounded:?}");
    }

    #[test]
    fn environment_is_bound_and_a_source_change_after_preparation_denies() {
        // The resolved environment is part of the plan identity. The
        // same source re-preparation binds identically; a source change
        // between preparation and launch denies at the recheck, and the
        // preview names the variables without ever rendering a value.
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(CountingBackend::unavailable()),
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let first = prepared(&tool, "echo hi");
        let first_binding = first.binding();
        let first_plan = first.plan_digest().expect("bash binds a plan");
        let second = prepared(&tool, "echo hi");
        assert_eq!(
            first_binding,
            second.binding(),
            "the same source binds identically"
        );
        assert_eq!(first_plan, second.plan_digest().expect("plan digest"));
        assert_eq!(first.recheck(), Ok(()), "an unchanged source accepts");
        let preview = first.preview().lines.join("\n");
        assert!(preview.contains("HOME"), "{preview}");
        assert!(preview.contains("TEMP"), "{preview}");
        assert!(!preview.contains("/home/reviewer"), "{preview}");
        assert!(!preview.contains("/tmp/parent"), "{preview}");
        source.borrow_mut().push(("PATH".to_owned(), "/usr/bin".to_owned()));
        let reason = first.recheck().expect_err("the change must refuse");
        assert!(
            reason.contains("environment changed after preparation"),
            "{reason:?}"
        );
        assert_eq!(
            first.binding(),
            first_binding,
            "the refusal never rewrites the prepared binding"
        );
        let third = prepared(&tool, "echo hi");
        let fourth = prepared(&tool, "echo hi");
        assert_eq!(
            third.binding(),
            fourth.binding(),
            "re-preparing against the same source binds identically"
        );
        assert_ne!(
            third.binding(),
            first_binding,
            "the changed environment changes the plan identity"
        );
    }

    #[test]
    fn output_past_a_cap_is_a_typed_limit_and_never_success() {
        let tool = tool();
        let plan = plan_for(&tool, "echo hi");
        let input = r#"{"command":"echo hi"}"#;
        let over_cap = vec![b'x'; plan.limits().stdout_max_bytes() + 1];
        let overflowed = run_plan(
            &Scripted {
                output: SandboxOutput { stdout: over_cap, ..empty_output() },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::OutputLimit { message } = overflowed else {
            panic!("over-cap output must be a typed limit: {overflowed:?}");
        };
        assert!(message.contains("stdout"), "{message}");
        assert!(message.contains("limit"), "{message}");
        // A backend that reports truncation beside status 0 is still a
        // typed limit: success never coexists with a truncated stream.
        let flagged = run_plan(
            &Scripted {
                output: SandboxOutput {
                    stdout_truncated: true,
                    ..empty_output()
                },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(flagged, ToolExecutionResult::OutputLimit { .. }),
            "{flagged:?}"
        );
        // Under the cap the same status is success, with flags that are
        // structurally false.
        let ok = run_plan(
            &Scripted {
                output: SandboxOutput {
                    stdout: b"ok".to_vec(),
                    ..empty_output()
                },
                seen: Rc::new(RefCell::new(None)),
            },
            &plan,
            input,
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::Success { output, .. } = ok else {
            panic!("under-cap output must succeed: {ok:?}");
        };
        assert_eq!(output["stdout_truncated"], false);
        assert_eq!(output["stderr_truncated"], false);
    }

    #[test]
    fn prepared_action_keeps_the_enforcement_gate() {
        let backend = CountingBackend::unavailable();
        let executed = Rc::clone(&backend.executed);
        let tool =
            tool_with(Box::new(backend), Box::new(FixedShell(test_shell())));
        let action = prepared(&tool, "echo hi");
        let outcome = action.execute(CancellationToken::new().signal());
        assert!(
            matches!(outcome, ToolExecutionResult::SandboxUnavailable { .. }),
            "{outcome:?}"
        );
        assert_eq!(executed.get(), 0, "no backend execution without a probe");
    }
}
