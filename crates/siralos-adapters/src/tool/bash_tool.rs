//! The `bash` default Tool adapter: one approval-bound shell command.
//!
//! Every call prepares one exact [`CommandPlan`]: the command bytes, the
//! host-resolved shell program, the argv words the host will pass, the
//! canonical working directory, the environment policy identifier, and the
//! execution limits. The Host owns that prepared value across the approval
//! gate, and it is the value that executes without re-deriving argv between
//! approval and launch. The gate's post-approval recheck re-runs the same shell and
//! environment resolution the plan used, so a swap denies instead of running
//! something the user did not approve.
//!
//! Approval is the authority: the prepared, approved call runs on the one
//! permission-only command runner. The child holds the launching account's
//! filesystem and network access, and no filesystem, network, or process-tree
//! isolation is claimed. An unapproved direct call never runs. Commands keep
//! bounded streams with explicit truncation flags, the wall-clock timeout,
//! cancellation, closed stdin, and the explicit environment allowlist.
//!
//! The approval preview renders the plan and states what approval means and
//! what it does not: an approved command runs with the launching account's
//! access, with no isolation claimed.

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
use siralos_core::tool::{
    ApprovalPreparation, ApprovalPreview, CapabilityId,
    MAX_APPROVAL_PREVIEW_LINE_CHARS, PreparedAction, Tool, action_digest,
    canonical_input_json,
};

use crate::process::child_env::{build_child_env, truncate_bounded};
use crate::process::command_runner::PermissionOnlyCommandRunner;
use crate::process::env_source::{EnvironmentSource, ProcessEnvironment};
use crate::process::shell::{
    PathShellResolver, SHELL_COMMAND_FLAG, ShellResolver,
};
use crate::workspace::root::{WorkspaceRootError, resolve_workspace_root};

/// Tool name bound into approvals and digests.
pub const BASH_TOOL_NAME: &str = "bash";
/// Capability guarding command execution.
pub const BASH_CAPABILITY: &str = "process.execute";
/// Maximum accepted command bytes: proposals are bounded before any
/// resolution, approval, or execution.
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
/// What the approved runner does not provide, stated where the tool
/// describes itself and rendered again in the approval preview.
pub const BASH_PERMISSION_ONLY_NOTICE: &str = "The approved command runs with the launching account's filesystem and network access; no filesystem, network, or process-tree isolation is claimed, and timeout or cancellation kills the direct shell child only.";
/// The typed refusal for an unapproved direct call. The direct path never
/// executes: approval is the only authority.
pub const BASH_UNAPPROVED_REFUSAL: &str = "bash requires a one-time host approval: an unapproved call never spawns. Approved commands run with the launching account's OS access.";

fn bash_capability() -> CapabilityId {
    CapabilityId::parse(BASH_CAPABILITY)
        .expect("process.execute is a valid capability id")
}

fn env_policy() -> EnvPolicyId {
    EnvPolicyId::parse(BASH_ENV_POLICY)
        .expect("the bash environment policy identifier is valid")
}

/// The default bash execution bounds: bounded streams and a wall-clock limit.
fn default_tool_limits() -> CommandLimits {
    CommandLimits::new(120_000, 1_048_576, 262_144)
        .expect("the default command limits are valid")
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
/// Requires a one-time host approval bound to the exact command plan. The
/// approved value runs on the permission-only command runner; approval is the
/// authority and no isolation is claimed.
pub struct BashTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    shell: Rc<dyn ShellResolver>,
    env: Rc<dyn EnvironmentSource>,
    workdir: PathBuf,
}

impl BashTool {
    /// Construct the adapter over a canonicalized workspace root, which
    /// becomes the working directory every prepared plan binds. Production
    /// uses the host shell resolver and environment source.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be canonicalized.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Self::with_shell_and_env(
            root,
            Box::new(PathShellResolver),
            Box::new(ProcessEnvironment),
        )
    }

    /// Construct the adapter over an explicit shell resolution seam.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be canonicalized.
    pub fn with_shell(
        root: &Path,
        shell: Box<dyn ShellResolver>,
    ) -> Result<Self, WorkspaceRootError> {
        Self::with_shell_and_env(root, shell, Box::new(ProcessEnvironment))
    }

    /// Construct the adapter over an explicit shell resolution and
    /// environment source. Production uses the host resolver and environment;
    /// tests use the seams to keep resolution and rechecks deterministic.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the root cannot be canonicalized.
    pub fn with_shell_and_env(
        root: &Path,
        shell: Box<dyn ShellResolver>,
        env: Box<dyn EnvironmentSource>,
    ) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: BASH_TOOL_NAME.to_owned(),
                description: format!(
                    "Run one shell command. Manual approval mode requires \
                     one-time host approval for the exact prepared command; \
                     Auto runs it unless a hook asks or denies. \
                     {BASH_PERMISSION_ONLY_NOTICE}"
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "Exact shell command to run."
                        }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            },
            capability: bash_capability(),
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
            build_child_env(&self.env.snapshot(), &[]),
        )
        .map_err(BashPlanError::InvalidPlan)?;
        CommandPlan::new(
            command.as_bytes().to_vec(),
            shell_program,
            vec![SHELL_COMMAND_FLAG.to_owned(), command.to_owned()],
            self.workdir.clone(),
            environment,
            default_tool_limits(),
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
    /// Invalid, oversized, or unresolvable input is refused here, so no
    /// approval prompt ever happens for a call that could not run. On success
    /// the returned value carries the plan, its preview, and its canonical
    /// binding: the Host executes that value, never a re-derived version of it.
    ///
    /// The preview states the permission-only posture and exactly what the
    /// approval binds. It never runs the proposed command.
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
        let preview = plan_preview(&plan);
        let binding = plan.binding();
        let plan_digest = plan.digest();
        let canonical_input = canonical_input_json(input);
        ApprovalPreparation::Prepared(Box::new(BashPreparedAction {
            plan,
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
        // Approval is the only authority: an unapproved direct call never
        // resolves a plan and never spawns.
        ToolExecutionResult::Denied {
            message: BASH_UNAPPROVED_REFUSAL.to_owned(),
        }
    }
}

/// The prepared form of one `bash` call: the exact plan, its preview,
/// and its binding, owned by the Host from preparation to execution.
struct BashPreparedAction {
    plan: CommandPlan,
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
        let current = build_child_env(&self.env.snapshot(), &[]);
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
        run_plan(&self.plan, &self.canonical_input, cancellation)
    }
}

/// Reviewable preview of one prepared plan: the exact command, both
/// digests, the resolved shell program and argv policy, the canonical
/// working directory, the environment policy, the limits, the
/// account-access sentence, and the permission-only posture. Read-only:
/// rendering the preview never runs the proposed command.
fn plan_preview(plan: &CommandPlan) -> ApprovalPreview {
    let command =
        plan.command_text().unwrap_or("<command bytes are not UTF-8>");
    let command_chars = command.chars().count();
    // Character bound is the shared core approval bound, applied to the
    // fully composed line before its one truncation marker; the marker
    // wording stays unit-accurate per tool (characters here, lines in the
    // mutation previews).
    let command_prefix = "command: ";
    let (command_line, kept_line_chars) =
        bounded_line_keeping(&format!("{command_prefix}{command}"));
    let retained_command_chars =
        kept_line_chars.saturating_sub(command_prefix.chars().count());
    let mut lines = vec![
        command_line,
        format!("command sha256 {}", plan.command_digest()),
        format!("plan sha256 {}", plan.digest()),
        bounded_line(&format!("shell: {}", plan.shell_program_text())),
        format!(
            "argv: {} words: {SHELL_COMMAND_FLAG}, then the command word (never re-split)",
            plan.shell_args().len()
        ),
        bounded_line(&format!("cwd: {}", plan.working_directory_text())),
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
    if command_chars > retained_command_chars {
        lines.push(format!(
            "({} more characters)",
            command_chars - retained_command_chars
        ));
    }
    lines.push("enforcement: permission-only".to_owned());
    lines.push(bounded_line(
        "the approved command runs with the launching account's filesystem and network access",
    ));
    lines.push(bounded_line(
        "no filesystem, network, or process-tree isolation is claimed; timeout or cancellation kills the direct shell child only",
    ));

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
    bounded_line_keeping(text).0
}

/// Bound one composed preview line to the shared character cap before
/// its truncation marker, also returning how many characters of the
/// original line were kept (not counting the marker).
fn bounded_line_keeping(text: &str) -> (String, usize) {
    let count = text.chars().count();
    if count <= MAX_APPROVAL_PREVIEW_LINE_CHARS {
        return (text.to_owned(), count);
    }
    let kept: String =
        text.chars().take(MAX_APPROVAL_PREVIEW_LINE_CHARS).collect();
    (format!("{kept}…"), MAX_APPROVAL_PREVIEW_LINE_CHARS)
}

/// Run exactly one prepared plan: the plan's program, argv, working
/// directory, bound environment, and limits, never a re-derivation.
/// Cancellation observed before the outcome is recorded wins over
/// completion. A stream that exceeds its cap is a typed output-limit
/// failure: the runner stopped the child, the retained bytes stop at
/// the cap, and success is unreachable beside truncation.
fn run_plan(
    plan: &CommandPlan,
    canonical_input: &str,
    cancellation: CancellationSignal<'_>,
) -> ToolExecutionResult {
    let limits = plan.limits();
    let outcome =
        match PermissionOnlyCommandRunner::new().run(plan, cancellation) {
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
        truncate_bounded(&outcome.stdout, limits.stdout_max_bytes());
    let (stderr, cut_stderr) =
        truncate_bounded(&outcome.stderr, limits.stderr_max_bytes());
    let stdout_truncated = cut_stdout || outcome.stdout_truncated;
    let stderr_truncated = cut_stderr || outcome.stderr_truncated;
    if stdout_truncated || stderr_truncated {
        let (stream, cap) = if stdout_truncated {
            ("stdout", limits.stdout_max_bytes())
        } else {
            ("stderr", limits.stderr_max_bytes())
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
        BASH_ACCOUNT_ACCESS_NOTICE, BASH_ENV_POLICY,
        BASH_PERMISSION_ONLY_NOTICE, BASH_TOOL_NAME, BASH_UNAPPROVED_REFUSAL,
        BashTool, MAX_APPROVAL_PREVIEW_LINE_CHARS, MAX_BASH_COMMAND_BYTES,
        bounded_line, env_policy, plan_preview, run_plan,
    };
    use crate::process::child_env::build_child_env;
    use crate::process::env_source::EnvironmentSource;
    use crate::process::shell::{
        PathShellResolver, SHELL_COMMAND_FLAG, ShellResolutionError,
        ShellResolver,
    };
    use serde_json::json;
    use siralos_core::provider::{CancellationToken, ToolExecutionResult};
    use siralos_core::runtime::command::{
        CommandEnvironment, CommandLimits, CommandPlan,
    };
    use siralos_core::tool::{ApprovalPreparation, PreparedAction, Tool};
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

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

    fn test_shell() -> PathBuf {
        std::env::temp_dir().join("siralos-test-shell")
    }

    fn other_shell() -> PathBuf {
        std::env::temp_dir().join("siralos-other-shell")
    }

    fn tool_with(shell: Box<dyn ShellResolver>) -> BashTool {
        BashTool::with_shell(&std::env::temp_dir(), shell)
            .expect("test root resolves")
    }

    fn tool_with_env(
        shell: Box<dyn ShellResolver>,
        env: Box<dyn EnvironmentSource>,
    ) -> BashTool {
        BashTool::with_shell_and_env(&std::env::temp_dir(), shell, env)
            .expect("test root resolves")
    }

    fn fixed_environment() -> Rc<RefCell<Vec<(String, String)>>> {
        Rc::new(RefCell::new(vec![
            ("HOME".to_owned(), "/home/testuser".to_owned()),
            ("TEMP".to_owned(), "/tmp/parent".to_owned()),
        ]))
    }

    fn tool() -> BashTool {
        tool_with(Box::new(FixedShell(test_shell())))
    }

    fn plan_for(tool: &BashTool, command: &str) -> CommandPlan {
        tool.plan_for(command).expect("plan builds")
    }

    fn wide_plan() -> CommandPlan {
        let names = (0..24)
            .map(|index| (format!("WIDE_ENV_{index}"), "value".to_owned()))
            .collect();
        let environment = CommandEnvironment::new(env_policy(), names)
            .expect("wide environment");
        CommandPlan::new(
            format!(
                "echo {}",
                "x".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20)
            )
            .into_bytes(),
            std::env::temp_dir()
                .join("s".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20)),
            vec!["-c".to_owned()],
            std::env::temp_dir()
                .join("c".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20)),
            environment,
            CommandLimits::new(30_000, 4_096, 4_096).expect("limits"),
        )
        .expect("wide plan")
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
        assert!(
            tool.definition()
                .description
                .contains("no filesystem, network, or process-tree isolation"),
            "the tool describes the permission-only posture: {}",
            tool.definition().description
        );
        assert!(
            BASH_PERMISSION_ONLY_NOTICE.contains("process-tree isolation"),
            "{BASH_PERMISSION_ONLY_NOTICE}"
        );
    }

    #[test]
    fn malformed_inputs_are_invalid_before_any_resolution() {
        let resolve_calls = Rc::new(Cell::new(0));
        let tool =
            tool_with(Box::new(CountingResolve(Rc::clone(&resolve_calls))));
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
        let valid = tool_with(Box::new(FixedShell(test_shell())));
        assert!(
            matches!(
                valid.prepare_approval(
                    &json!({"command": "ok", "extra": true}),
                    token.signal()
                ),
                ApprovalPreparation::Prepared(_)
            ),
            "unknown fields do not block an otherwise valid command"
        );
    }

    #[test]
    fn direct_calls_refuse_without_resolving_or_spawning() {
        let resolve_calls = Rc::new(Cell::new(0));
        let tool =
            tool_with(Box::new(CountingResolve(Rc::clone(&resolve_calls))));
        let denied = tool.execute(
            &json!({"command": "echo never-runs"}),
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::Denied { message } = denied else {
            panic!("an unapproved direct call is denied: {denied:?}");
        };
        assert_eq!(message, BASH_UNAPPROVED_REFUSAL);
        assert_eq!(
            resolve_calls.get(),
            0,
            "an unapproved call never resolves or spawns"
        );
        let token = CancellationToken::new();
        token.cancel();
        assert!(matches!(
            tool.execute(
                &json!({"command": "echo never-runs"}),
                token.signal()
            ),
            ToolExecutionResult::Cancelled { .. }
        ));
        assert_eq!(resolve_calls.get(), 0, "cancellation precedes resolution");
    }

    #[test]
    fn preview_binds_the_exact_command_and_renders_the_plan() {
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let plan = plan_for(&tool, "echo hi");
        let preview = plan_preview(&plan);
        let text = preview.lines.join("\n");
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
                "{expected:?}\n{text}"
            );
        }
        assert!(
            !text.contains("/home/testuser") && !text.contains("/tmp/parent"),
            "the preview never renders an environment value: {text}"
        );
        assert!(
            preview
                .lines
                .iter()
                .any(|line| line == BASH_ACCOUNT_ACCESS_NOTICE),
            "the account-access sentence renders verbatim: {text}"
        );
        assert!(text.contains("enforcement: permission-only"), "{text}");
        assert!(
            text.contains("no filesystem, network, or process-tree isolation"),
            "{text}"
        );
        assert!(
            text.contains(
                "timeout or cancellation kills the direct shell child only"
            ),
            "{text}"
        );
        assert!(
            BASH_ACCOUNT_ACCESS_NOTICE
                .contains("launching account's OS access"),
            "the sentence states whose access applies"
        );
        assert_eq!(
            preview.title,
            format!("bash {}", &plan.command_digest()[..8])
        );
    }

    #[test]
    fn plan_for_uses_the_resolved_shell_with_the_command_as_one_word() {
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let plan = plan_for(&tool, "echo hi");
        assert_eq!(plan.shell_program(), test_shell().as_path());
        assert_eq!(
            plan.shell_args(),
            &[SHELL_COMMAND_FLAG.to_owned(), "echo hi".to_owned()]
        );
        assert_eq!(plan.working_directory(), tool.workdir.as_path());
        assert!(plan.working_directory().is_absolute());
        assert_eq!(plan.environment().policy().as_str(), BASH_ENV_POLICY);
        let names: Vec<&str> = plan
            .environment()
            .vars()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "HOME",
                "TEMP",
                "NO_COLOR",
                "FORCE_COLOR",
                "TERM",
                "GIT_TERMINAL_PROMPT"
            ],
            "the plan carries only the allowlisted environment"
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
            assert!(binding.contains(&expected), "{expected:?}\n{binding}");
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
        let tool = tool_with(Box::new(SwappableShell(Rc::clone(&shell))));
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
        *shell.borrow_mut() = None;
        let reason = action.recheck().expect_err("the loss must refuse");
        assert!(reason.contains("no longer resolvable"), "{reason:?}");
    }

    #[test]
    fn prepare_refuses_when_the_shell_cannot_be_resolved() {
        let tool = tool_with(Box::new(CountingResolve(Rc::new(Cell::new(0)))));
        let reason = refusal(tool.prepare_approval(
            &json!({"command": "echo hi"}),
            CancellationToken::new().signal(),
        ));
        assert!(reason.contains("not resolvable on PATH"), "{reason:?}");
    }

    #[test]
    fn environment_is_bound_and_a_source_change_after_preparation_denies() {
        let source = fixed_environment();
        let tool = tool_with_env(
            Box::new(FixedShell(test_shell())),
            Box::new(SwappableEnvironment(Rc::clone(&source))),
        );
        let first = prepared(&tool, "echo hi");
        let first_binding = first.binding();
        let first_plan = first.plan_digest().expect("bash binds a plan");
        let second = prepared(&tool, "echo hi");
        assert_eq!(first_binding, second.binding());
        assert_eq!(first_plan, second.plan_digest().expect("plan digest"));
        assert_eq!(first.recheck(), Ok(()), "an unchanged source accepts");
        let preview = first.preview().lines.join("\n");
        assert!(preview.contains("HOME"), "{preview}");
        assert!(preview.contains("TEMP"), "{preview}");
        assert!(!preview.contains("/home/testuser"), "{preview}");
        assert!(!preview.contains("/tmp/parent"), "{preview}");
        source.borrow_mut().push(("PATH".to_owned(), "/usr/bin".to_owned()));
        let reason = first.recheck().expect_err("the change must refuse");
        assert!(
            reason.contains("environment changed after preparation"),
            "{reason:?}"
        );
        assert_eq!(first.binding(), first_binding);
        let third = prepared(&tool, "echo hi");
        let fourth = prepared(&tool, "echo hi");
        assert_eq!(third.binding(), fourth.binding());
        assert_ne!(third.binding(), first_binding);
    }

    #[test]
    fn preview_lines_are_bounded_with_an_explicit_cut() {
        let short = "a".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS);
        assert_eq!(bounded_line(&short), short);
        let long = "b".repeat(MAX_APPROVAL_PREVIEW_LINE_CHARS + 20);
        let bounded = bounded_line(&long);
        assert_eq!(
            bounded.chars().count(),
            MAX_APPROVAL_PREVIEW_LINE_CHARS + 1,
            "the cut keeps the shared cap before its one marker"
        );
        let kept: String =
            bounded.chars().take(MAX_APPROVAL_PREVIEW_LINE_CHARS).collect();
        assert_eq!(
            kept,
            long.chars()
                .take(MAX_APPROVAL_PREVIEW_LINE_CHARS)
                .collect::<String>(),
            "the full shared prefix is retained before the marker"
        );
        assert!(bounded.ends_with('…'), "the cut is explicit: {bounded:?}");
    }

    #[test]
    fn wide_plan_fields_are_bounded_as_fully_composed_lines() {
        let plan = wide_plan();
        let preview = plan_preview(&plan);
        let line = |prefix: &str| -> String {
            preview
                .lines
                .iter()
                .find(|line| line.starts_with(prefix))
                .unwrap_or_else(|| {
                    panic!("missing {prefix:?} line: {preview:?}")
                })
                .clone()
        };
        let assert_cut = |line: &str| {
            assert_eq!(
                line.chars().count(),
                MAX_APPROVAL_PREVIEW_LINE_CHARS + 1,
                "a wide line keeps the shared cap before one marker: {line:?}"
            );
            assert!(line.ends_with('…'), "{line:?}");
        };
        let command_text = plan.command_text().expect("utf-8 command");
        let command_line = line("command: ");
        assert_cut(&command_line);
        assert_eq!(
            command_line,
            bounded_line(&format!("command: {command_text}")),
            "the command line is bounded after its label is composed"
        );
        let retained =
            MAX_APPROVAL_PREVIEW_LINE_CHARS - "command: ".chars().count();
        assert_eq!(
            preview
                .lines
                .iter()
                .find(|line| line.ends_with(" more characters)")),
            Some(&format!(
                "({} more characters)",
                command_text.chars().count() - retained
            )),
            "the omitted count is what the line actually retained"
        );
        let shell_line = line("shell: ");
        assert_cut(&shell_line);
        assert_eq!(
            shell_line,
            bounded_line(&format!("shell: {}", plan.shell_program_text()))
        );
        let cwd_line = line("cwd: ");
        assert_cut(&cwd_line);
        assert_eq!(
            cwd_line,
            bounded_line(&format!("cwd: {}", plan.working_directory_text()))
        );
        let env_line = line("env names: ");
        assert_cut(&env_line);
        assert_eq!(env_line, bounded_line(&super::env_preview_line(&plan)));
        assert!(
            preview.lines.iter().all(|line| {
                let count = line.chars().count();
                count <= MAX_APPROVAL_PREVIEW_LINE_CHARS
                    || (count == MAX_APPROVAL_PREVIEW_LINE_CHARS + 1
                        && line.ends_with('…'))
            }),
            "every preview line respects the shared bound: {preview:?}"
        );
    }

    fn real_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "siralos-bash-real-{label}-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("real root");
        root
    }

    fn real_environment() -> CommandEnvironment {
        CommandEnvironment::new(
            env_policy(),
            build_child_env(&std::env::vars().collect::<Vec<_>>(), &[]),
        )
        .expect("plan environment")
    }

    fn real_plan(
        root: &Path,
        command: &str,
        limits: CommandLimits,
    ) -> CommandPlan {
        let shell = PathShellResolver.resolve().expect("shell resolves");
        CommandPlan::new(
            command.as_bytes().to_vec(),
            shell,
            vec![SHELL_COMMAND_FLAG.to_owned(), command.to_owned()],
            root.to_path_buf(),
            real_environment(),
            limits,
        )
        .expect("real plan")
    }

    fn default_real_limits() -> CommandLimits {
        CommandLimits::new(30_000, 4_096, 4_096).expect("real limits")
    }

    fn real_flood(marker: &str) -> String {
        if cfg!(windows) {
            format!(
                "(for /L %i in (1,1,100000) do @echo \
                 0123456789012345678901234567890123456789) \
                 & ping -n 6 127.0.0.1 >NUL && echo late>{marker}"
            )
        } else {
            format!(
                "i=0; while [ $i -lt 100000 ]; do echo \
                 0123456789012345678901234567890123456789; \
                 i=$((i+1)); done; sleep 5; echo late > {marker}"
            )
        }
    }

    fn real_long_sleep(marker: &str) -> String {
        if cfg!(windows) {
            format!("ping -n 30 127.0.0.1 >NUL && echo late>{marker}")
        } else {
            format!("sleep 30; echo late > {marker}")
        }
    }

    #[test]
    fn prepared_action_executes_the_approved_plan() {
        let root = real_root("prepared");
        let tool = BashTool::new(&root).expect("real tool");
        let marker = "prepared-proof.txt";
        let command = if cfg!(windows) {
            format!("echo prepared>{marker}")
        } else {
            format!("echo prepared > {marker}")
        };
        let action = prepared(&tool, &command);
        let outcome = action.execute(CancellationToken::new().signal());
        assert!(
            matches!(outcome, ToolExecutionResult::Success { .. }),
            "{outcome:?}"
        );
        assert!(
            root.join(marker).exists(),
            "the approved plan ran in the bound working directory"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_permission_only_spawn_returns_the_command_output() {
        let root = real_root("echo");
        let plan = real_plan(&root, "echo hello", default_real_limits());
        let outcome = run_plan(
            &plan,
            r#"{"command":"echo hello"}"#,
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::Success { output, .. } = outcome else {
            panic!("a real approved command succeeds: {outcome:?}");
        };
        assert_eq!(output["status"], 0);
        assert!(
            output["stdout"].as_str().unwrap_or("").contains("hello"),
            "{output}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_nonzero_exit_is_the_typed_failure_with_that_status() {
        let root = real_root("status");
        let exit = if cfg!(windows) { "exit /b 3" } else { "exit 3" };
        let plan = real_plan(&root, exit, default_real_limits());
        let outcome = run_plan(
            &plan,
            r#"{"command":"exit 3"}"#,
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::Failed { message } = outcome else {
            panic!("a nonzero exit is a typed failure: {outcome:?}");
        };
        assert_eq!(message, "bash exited with status 3");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_spawn_starts_in_the_approved_working_directory() {
        let root = real_root("workdir");
        let marker = "cwd-proof.txt";
        let command = if cfg!(windows) {
            format!("echo proof>{marker}")
        } else {
            format!("echo proof > {marker}")
        };
        let plan = real_plan(&root, &command, default_real_limits());
        let outcome = run_plan(
            &plan,
            r#"{"command":"write the marker"}"#,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(outcome, ToolExecutionResult::Success { .. }),
            "{outcome:?}"
        );
        assert!(
            root.join(marker).exists(),
            "the child ran in the approved working directory"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_stdout_flood_is_the_typed_output_limit_and_never_success() {
        let root = real_root("cap");
        let marker = "late-cap.txt";
        let limits = CommandLimits::new(30_000, 128, 128).expect("small caps");
        let plan = real_plan(&root, &real_flood(marker), limits);
        let start = Instant::now();
        let outcome = run_plan(
            &plan,
            r#"{"command":"flood"}"#,
            CancellationToken::new().signal(),
        );
        let ToolExecutionResult::OutputLimit { message } = outcome else {
            panic!("past-cap output is a typed limit: {outcome:?}");
        };
        assert!(message.contains("stdout"), "{message}");
        assert!(message.contains("128-byte limit"), "{message}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap ended the run: {:?}",
            start.elapsed()
        );
        assert!(
            !root.join(marker).exists(),
            "the child was killed before its post-flood command"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_timeout_is_typed_and_kills_the_child() {
        let root = real_root("timeout");
        let marker = "late-timeout.txt";
        let limits = CommandLimits::new(150, 4_096, 4_096).expect("limits");
        let plan = real_plan(&root, &real_long_sleep(marker), limits);
        let start = Instant::now();
        let outcome = run_plan(
            &plan,
            r#"{"command":"sleep"}"#,
            CancellationToken::new().signal(),
        );
        assert!(
            matches!(outcome, ToolExecutionResult::TimedOut { .. }),
            "{outcome:?}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the timeout ended the run: {:?}",
            start.elapsed()
        );
        assert!(!root.join(marker).exists(), "the child was killed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_real_cancellation_is_typed_and_kills_the_child() {
        let root = real_root("cancel");
        let marker = "late-cancel.txt";
        let plan =
            real_plan(&root, &real_long_sleep(marker), default_real_limits());
        let flag =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token =
            CancellationToken::with_external(std::sync::Arc::clone(&flag));
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let outcome =
            run_plan(&plan, r#"{"command":"sleep"}"#, token.signal());
        setter.join().expect("the cancelling thread joins");
        assert!(
            matches!(outcome, ToolExecutionResult::Cancelled { .. }),
            "{outcome:?}"
        );
        assert!(!root.join(marker).exists(), "the child was killed");
        let _ = std::fs::remove_dir_all(&root);
    }
}
