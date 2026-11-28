//! Approval-bound command identity (decision 183, slices a1-a2).
//!
//! [`CommandPlan`] is the exact description of one host-prepared
//! command invocation: the command bytes, the host-resolved shell
//! program, the argv words the host will pass, the canonical working
//! directory, the resolved environment the launch will pass, and the
//! execution limits. Approval binds exactly those elements and
//! nothing else: [`CommandPlan::binding`] renders them as canonical
//! length-prefixed text, [`CommandPlan::digest`] is that text's
//! SHA-256 identity, and [`CommandPlan::command_digest`] is the
//! identity of the command bytes alone.
//!
//! The environment element is the resolved ordered name/value list
//! the allowlist builder produced, plus the policy identifier that
//! explains it. Values are bound and never rendered or logged; the
//! approval preview lists names only. With no private run directory,
//! `HOME` and `TEMP` pass through from the parent environment, and
//! the preview says so rather than implying a controlled home.
//!
//! The type is data only. Core resolves no program, reads no
//! environment, and launches nothing: the adapter that owns the
//! launch boundary resolves and validates the values, and the plan
//! carries the result forward so the value approved is the value
//! executed.
//!
//! Length prefixes make the binding unambiguous: a command containing
//! a newline cannot impersonate a second field, and two argv splits
//! of the same characters produce different digests.

use std::path::{Path, PathBuf};

use crate::identity::sha256_hex;

/// Maximum command bytes one plan may carry.
pub const MAX_COMMAND_PLAN_BYTES: usize = 32_768;

/// Maximum bytes of one environment policy identifier.
pub const MAX_ENV_POLICY_BYTES: usize = 64;

/// Maximum environment variables one plan may bind.
pub const MAX_COMMAND_ENV_VARS: usize = 64;

/// Maximum bytes of one bound environment variable name.
pub const MAX_ENV_NAME_BYTES: usize = 64;

/// Maximum bytes of one bound environment variable value.
pub const MAX_ENV_VALUE_BYTES: usize = 32_768;

/// Maximum aggregate name-plus-value bytes one environment may bind.
pub const MAX_COMMAND_ENV_BYTES: usize = 65_536;

/// Domain separator for the canonical plan binding text.
const PLAN_BINDING_DOMAIN: &str = "siralos.command-plan.v1";

/// One validated environment policy identifier.
///
/// The identifier names the host-owned rule that builds the child
/// environment; it never carries the environment itself, so a plan
/// digest binds the policy without embedding secrets.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnvPolicyId(String);

impl EnvPolicyId {
    /// Validate one policy identifier.
    ///
    /// Accepted: 1 to [`MAX_ENV_POLICY_BYTES`] bytes of ASCII
    /// lowercase letters, digits, `.`, and `-` -- for example
    /// `siralos.bash-env.v1`.
    ///
    /// # Errors
    ///
    /// [`CommandPlanError::InvalidEnvPolicy`] for anything else.
    pub fn parse(value: &str) -> Result<Self, CommandPlanError> {
        if value.is_empty()
            || value.len() > MAX_ENV_POLICY_BYTES
            || !value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'.'
                    || byte == b'-'
            })
        {
            return Err(CommandPlanError::InvalidEnvPolicy);
        }
        Ok(Self(value.to_owned()))
    }

    /// The identifier text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The resolved environment one launch will pass.
///
/// The pairs are the exact ordered list the host's allowlist builder
/// produced: names and values, never the parent environment verbatim.
/// The policy identifier explains how the list was derived; it is
/// bound with the list so a policy change re-prompts even when the
/// current pairs happen to match.
///
/// Values are plan material, never presentation: the approval preview
/// lists names only, and the Debug rendering below shows names with the
/// values redacted, so an accidental debug log cannot leak one.
#[derive(Clone, PartialEq, Eq)]
pub struct CommandEnvironment {
    policy: EnvPolicyId,
    vars: Vec<(String, String)>,
}

impl CommandEnvironment {
    /// Validate one resolved environment.
    ///
    /// Names are 1 to [`MAX_ENV_NAME_BYTES`] bytes of ASCII letters,
    /// digits, and underscores, are unique case-insensitively, and
    /// carry no path separators. Values are NUL-free and bounded; the
    /// aggregate of names plus values is bounded by
    /// [`MAX_COMMAND_ENV_BYTES`].
    ///
    /// # Errors
    ///
    /// Returns the matching [`CommandPlanError`] for a malformed or
    /// duplicate name, a NUL-bearing or oversized value, or an
    /// oversized environment.
    pub fn new(
        policy: EnvPolicyId,
        vars: Vec<(String, String)>,
    ) -> Result<Self, CommandPlanError> {
        if vars.len() > MAX_COMMAND_ENV_VARS {
            return Err(CommandPlanError::EnvironmentTooLarge);
        }
        let mut total = 0_usize;
        let mut seen: Vec<&str> = Vec::with_capacity(vars.len());
        for (name, value) in &vars {
            if name.is_empty()
                || name.len() > MAX_ENV_NAME_BYTES
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(CommandPlanError::InvalidEnvName);
            }
            if value.len() > MAX_ENV_VALUE_BYTES
                || value.as_bytes().contains(&0)
            {
                return Err(CommandPlanError::InvalidEnvValue);
            }
            total =
                total.saturating_add(name.len()).saturating_add(value.len());
            if total > MAX_COMMAND_ENV_BYTES {
                return Err(CommandPlanError::EnvironmentTooLarge);
            }
            if seen.iter().any(|existing| existing.eq_ignore_ascii_case(name))
            {
                return Err(CommandPlanError::DuplicateEnvName);
            }
            seen.push(name);
        }
        Ok(Self { policy, vars })
    }

    /// The policy identifier that explains the list.
    #[must_use]
    pub fn policy(&self) -> &EnvPolicyId {
        &self.policy
    }

    /// The resolved ordered name/value pairs.
    ///
    /// These values are bound into the plan digest and passed to the
    /// launch exactly as they appear here.
    #[must_use]
    pub fn vars(&self) -> &[(String, String)] {
        &self.vars
    }

    /// The variable names in binding order. The preview renders these
    /// and never a value.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.vars.iter().map(|(name, _)| name.as_str())
    }
}

impl std::fmt::Debug for CommandEnvironment {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        let names: Vec<&str> = self.names().collect();
        formatter
            .debug_struct("CommandEnvironment")
            .field("policy", &self.policy)
            .field("names", &names)
            .field("values", &"<bound, never rendered>")
            .finish()
    }
}

/// Execution bounds one plan carries.
///
/// Cancellation arrives separately through the execution signal; the
/// timeout kills the child when it wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandLimits {
    timeout_ms: u64,
    stdout_max_bytes: usize,
    stderr_max_bytes: usize,
}

impl CommandLimits {
    /// Build validated limits: every bound must be positive.
    ///
    /// # Errors
    ///
    /// [`CommandPlanError::ZeroLimit`] when any bound is zero.
    pub fn new(
        timeout_ms: u64,
        stdout_max_bytes: usize,
        stderr_max_bytes: usize,
    ) -> Result<Self, CommandPlanError> {
        if timeout_ms == 0 || stdout_max_bytes == 0 || stderr_max_bytes == 0 {
            return Err(CommandPlanError::ZeroLimit);
        }
        Ok(Self { timeout_ms, stdout_max_bytes, stderr_max_bytes })
    }

    /// Wall-clock timeout in milliseconds.
    #[must_use]
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// Retained stdout cap in bytes.
    #[must_use]
    pub fn stdout_max_bytes(&self) -> usize {
        self.stdout_max_bytes
    }

    /// Retained stderr cap in bytes.
    #[must_use]
    pub fn stderr_max_bytes(&self) -> usize {
        self.stderr_max_bytes
    }
}

/// Why a command plan could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPlanError {
    /// The command exceeds [`MAX_COMMAND_PLAN_BYTES`].
    CommandTooLarge,
    /// The command bytes contain a NUL, which no argv word can carry.
    CommandContainsNul,
    /// The shell program is not an absolute path.
    ShellProgramNotAbsolute,
    /// The shell argv is empty.
    ShellArgvEmpty,
    /// A shell argv word contains a NUL.
    ShellArgumentContainsNul,
    /// The working directory is not an absolute path.
    WorkingDirectoryNotAbsolute,
    /// A plan path is not valid UTF-8, so its exact bytes could not be
    /// both bound and reproduced at launch.
    NonUtf8Path,
    /// The environment policy identifier is malformed.
    InvalidEnvPolicy,
    /// An environment variable name is malformed.
    InvalidEnvName,
    /// An environment variable value is oversized or contains a NUL.
    InvalidEnvValue,
    /// Two environment variable names collide case-insensitively.
    DuplicateEnvName,
    /// The environment exceeds its variable or byte bound.
    EnvironmentTooLarge,
    /// One execution limit is zero.
    ZeroLimit,
}

impl CommandPlanError {
    /// The exact externally observable reason.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::CommandTooLarge => "the command exceeds the plan bound",
            Self::CommandContainsNul => "the command contains a NUL byte",
            Self::ShellProgramNotAbsolute => {
                "the shell program is not an absolute path"
            }
            Self::ShellArgvEmpty => "the shell argv is empty",
            Self::ShellArgumentContainsNul => {
                "a shell argument contains a NUL byte"
            }
            Self::WorkingDirectoryNotAbsolute => {
                "the working directory is not an absolute path"
            }
            Self::NonUtf8Path => "a plan path is not valid UTF-8",
            Self::InvalidEnvPolicy => {
                "the environment policy identifier is malformed"
            }
            Self::InvalidEnvName => {
                "an environment variable name is malformed"
            }
            Self::InvalidEnvValue => {
                "an environment variable value is malformed"
            }
            Self::DuplicateEnvName => {
                "two environment variable names collide case-insensitively"
            }
            Self::EnvironmentTooLarge => {
                "the environment exceeds its plan bound"
            }
            Self::ZeroLimit => "an execution limit is zero",
        }
    }
}

impl std::fmt::Display for CommandPlanError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CommandPlanError {}

/// One exact, approval-bound command invocation.
///
/// Every constructed plan is internally consistent: the command is
/// bounded and NUL-free, the shell program and working directory are
/// absolute and valid UTF-8, the argv is non-empty and NUL-free, the
/// environment is a validated resolved list, and every limit is
/// positive. The fields are private because a plan that changes after
/// approval must not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPlan {
    command: Vec<u8>,
    shell_program: PathBuf,
    shell_args: Vec<String>,
    working_directory: PathBuf,
    environment: CommandEnvironment,
    limits: CommandLimits,
}

impl CommandPlan {
    /// Validate and hold one complete invocation.
    ///
    /// `shell_program` is the resolution result (an absolute,
    /// canonical executable path chosen by the host); `shell_args`
    /// are the argv words after the program, never a shell string the
    /// launch boundary would re-split; `working_directory` is the
    /// caller's already-canonicalized workspace directory;
    /// `environment` is the resolved list the launch will pass.
    /// Canonicality is a caller contract because this type performs no
    /// filesystem work: the plan binds the exact bytes it is given, so
    /// a second spelling of one directory would be a second plan, and
    /// approval for one never covers the other.
    ///
    /// # Errors
    ///
    /// Returns the matching [`CommandPlanError`] for a command that is
    /// oversize or contains a NUL, a non-absolute or non-UTF-8
    /// program/working directory, an empty or NUL-bearing argv, and
    /// for a plan whose validated inputs are otherwise malformed.
    pub fn new(
        command: Vec<u8>,
        shell_program: PathBuf,
        shell_args: Vec<String>,
        working_directory: PathBuf,
        environment: CommandEnvironment,
        limits: CommandLimits,
    ) -> Result<Self, CommandPlanError> {
        if command.len() > MAX_COMMAND_PLAN_BYTES {
            return Err(CommandPlanError::CommandTooLarge);
        }
        if command.contains(&0) {
            return Err(CommandPlanError::CommandContainsNul);
        }
        if !shell_program.is_absolute() {
            return Err(CommandPlanError::ShellProgramNotAbsolute);
        }
        if !working_directory.is_absolute() {
            return Err(CommandPlanError::WorkingDirectoryNotAbsolute);
        }
        if shell_program.to_str().is_none()
            || working_directory.to_str().is_none()
        {
            return Err(CommandPlanError::NonUtf8Path);
        }
        if shell_args.is_empty() {
            return Err(CommandPlanError::ShellArgvEmpty);
        }
        if shell_args.iter().any(|arg| arg.as_bytes().contains(&0)) {
            return Err(CommandPlanError::ShellArgumentContainsNul);
        }
        Ok(Self {
            command,
            shell_program,
            shell_args,
            working_directory,
            environment,
            limits,
        })
    }

    /// The exact command bytes.
    #[must_use]
    pub fn command(&self) -> &[u8] {
        &self.command
    }

    /// The command bytes as text when they are valid UTF-8.
    #[must_use]
    pub fn command_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.command).ok()
    }

    /// The host-resolved shell program.
    #[must_use]
    pub fn shell_program(&self) -> &Path {
        &self.shell_program
    }

    /// The resolved shell program in its validated UTF-8 form: the
    /// exact argv word a launch boundary receives.
    #[must_use]
    pub fn shell_program_text(&self) -> &str {
        path_text(&self.shell_program)
    }

    /// The argv words after the shell program.
    #[must_use]
    pub fn shell_args(&self) -> &[String] {
        &self.shell_args
    }

    /// The canonical working directory.
    #[must_use]
    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    /// The canonical working directory in its validated UTF-8 form.
    #[must_use]
    pub fn working_directory_text(&self) -> &str {
        path_text(&self.working_directory)
    }

    /// The resolved environment the launch will pass.
    #[must_use]
    pub fn environment(&self) -> &CommandEnvironment {
        &self.environment
    }

    /// The execution limits.
    #[must_use]
    pub fn limits(&self) -> CommandLimits {
        self.limits
    }

    /// Canonical binding text over exactly the plan elements.
    ///
    /// Every field is `name:length:value` so no element can
    /// impersonate another, and the command is bound as lowercase hex
    /// so arbitrary bytes stay representable in text. Equal plans
    /// always produce equal text; any difference in any element
    /// produces different text.
    #[must_use]
    pub fn binding(&self) -> String {
        let mut binding = String::new();
        binding.push_str(PLAN_BINDING_DOMAIN);
        binding.push('\n');
        push_field(&mut binding, "command", &lower_hex(&self.command));
        push_field(&mut binding, "shell", self.shell_program_text());
        push_field(
            &mut binding,
            "argv.count",
            &self.shell_args.len().to_string(),
        );
        for (index, word) in self.shell_args.iter().enumerate() {
            push_field(&mut binding, &format!("argv.{index}"), word);
        }
        push_field(&mut binding, "cwd", self.working_directory_text());
        push_field(
            &mut binding,
            "env.policy",
            self.environment.policy().as_str(),
        );
        push_field(
            &mut binding,
            "env.count",
            &self.environment.vars().len().to_string(),
        );
        for (index, (name, value)) in
            self.environment.vars().iter().enumerate()
        {
            push_field(&mut binding, &format!("env.{index}.name"), name);
            push_field(&mut binding, &format!("env.{index}.value"), value);
        }
        push_field(
            &mut binding,
            "limits.timeout_ms",
            &self.limits.timeout_ms().to_string(),
        );
        push_field(
            &mut binding,
            "limits.stdout_max_bytes",
            &self.limits.stdout_max_bytes().to_string(),
        );
        push_field(
            &mut binding,
            "limits.stderr_max_bytes",
            &self.limits.stderr_max_bytes().to_string(),
        );
        binding
    }

    /// SHA-256 of [`CommandPlan::binding`]: the plan identity an
    /// approval preview shows and the approval digest folds in.
    #[must_use]
    pub fn digest(&self) -> String {
        sha256_hex(self.binding().as_bytes())
    }

    /// SHA-256 of the exact command bytes.
    #[must_use]
    pub fn command_digest(&self) -> String {
        sha256_hex(&self.command)
    }
}

/// The validated text form of one plan path.
fn path_text(path: &Path) -> &str {
    path.to_str()
        .expect("CommandPlan validates its paths as UTF-8 at construction")
}

/// Append one unambiguous `name:length:value` binding field.
fn push_field(binding: &mut String, name: &str, value: &str) {
    binding.push_str(name);
    binding.push(':');
    binding.push_str(&value.len().to_string());
    binding.push(':');
    binding.push_str(value);
    binding.push('\n');
}

/// Lowercase hex for arbitrary bytes.
fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        CommandEnvironment, CommandLimits, CommandPlan, CommandPlanError,
        EnvPolicyId, MAX_COMMAND_ENV_VARS, MAX_COMMAND_PLAN_BYTES,
    };
    use std::path::PathBuf;

    /// A platform-absolute path built from components.
    fn abs(parts: &[&str]) -> PathBuf {
        let mut path = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        for part in parts {
            path.push(part);
        }
        path
    }

    fn sh() -> PathBuf {
        abs(&["bin", "sh"])
    }

    fn workspace() -> PathBuf {
        abs(&["workspace"])
    }

    /// The workspace path with a newline inside its leaf component:
    /// a legal path that must stay inside one binding field.
    fn workspace_with_newline_leaf() -> PathBuf {
        workspace().join("b\nc")
    }

    fn limits() -> CommandLimits {
        CommandLimits::new(120_000, 1_048_576, 262_144).expect("limits")
    }

    fn policy() -> EnvPolicyId {
        EnvPolicyId::parse("siralos.bash-env.v1").expect("policy")
    }

    fn pairs() -> Vec<(String, String)> {
        vec![
            ("HOME".to_owned(), "/home/testuser".to_owned()),
            ("PATH".to_owned(), "/usr/bin".to_owned()),
        ]
    }

    fn environment() -> CommandEnvironment {
        CommandEnvironment::new(policy(), pairs()).expect("environment")
    }

    fn environment_with(
        policy: EnvPolicyId,
        vars: Vec<(String, String)>,
    ) -> CommandEnvironment {
        CommandEnvironment::new(policy, vars).expect("environment")
    }

    fn plan(command: &[u8]) -> CommandPlan {
        CommandPlan::new(
            command.to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace(),
            environment(),
            limits(),
        )
        .expect("plan")
    }

    #[test]
    fn binding_covers_every_plan_element() {
        let plan = plan(b"echo hi");
        let binding = plan.binding();
        for expected in [
            "siralos.command-plan.v1",
            "command:14:6563686f206869",
            "shell:",
            "argv.count:1:2",
            "argv.0:2:-c",
            "argv.1:7:echo hi",
            "cwd:",
            "env.policy:19:siralos.bash-env.v1",
            "env.count:1:2",
            "env.0.name:4:HOME",
            "env.0.value:14:/home/testuser",
            "env.1.name:4:PATH",
            "env.1.value:8:/usr/bin",
            "limits.timeout_ms:6:120000",
            "limits.stdout_max_bytes:7:1048576",
            "limits.stderr_max_bytes:6:262144",
        ] {
            assert!(binding.contains(expected), "{expected:?}\n{binding}");
        }
        assert!(
            binding.contains(plan.shell_program_text()),
            "the resolved program is bound: {binding}"
        );
        assert!(
            binding.contains(plan.working_directory_text()),
            "the canonical working directory is bound: {binding}"
        );
        assert_eq!(plan.digest().len(), 64);
        assert_eq!(
            plan.command_digest(),
            crate::identity::sha256_hex(b"echo hi")
        );
        // The names are exposed for the preview; values stay in the
        // bound environment only.
        assert_eq!(
            plan.environment().names().collect::<Vec<_>>(),
            ["HOME", "PATH"]
        );
    }

    #[test]
    fn identical_elements_produce_identical_digests() {
        let first = plan(b"echo hi");
        let second = plan(b"echo hi");
        assert_eq!(first.binding(), second.binding());
        assert_eq!(first.digest(), second.digest());
    }

    #[test]
    fn every_changed_element_changes_the_digest() {
        let base = plan(b"echo hi");
        let reordered = environment_with(
            policy(),
            vec![
                ("PATH".to_owned(), "/usr/bin".to_owned()),
                ("HOME".to_owned(), "/home/testuser".to_owned()),
            ],
        );
        let changed_value = environment_with(
            policy(),
            vec![
                ("HOME".to_owned(), "/home/testuser".to_owned()),
                ("PATH".to_owned(), "/usr/local/bin".to_owned()),
            ],
        );
        let variants = [
            plan(b"echo hi "),
            CommandPlan::new(
                b"echo hi".to_vec(),
                abs(&["usr", "bin", "sh"]),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                environment(),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec![
                    "-c".to_owned(),
                    "echo hi".to_owned(),
                    "extra".to_owned(),
                ],
                workspace(),
                environment(),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace().join("sub"),
                environment(),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                EnvPolicyId::parse("siralos.bash-env.v2")
                    .map(|policy| environment_with(policy, pairs()))
                    .expect("policy"),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                reordered,
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                changed_value,
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                environment(),
                CommandLimits::new(1, 1_048_576, 262_144).expect("limits"),
            )
            .expect("plan"),
        ];
        for variant in &variants {
            assert_ne!(base.binding(), variant.binding());
            assert_ne!(base.digest(), variant.digest());
        }
    }

    #[test]
    fn argv_splits_and_embedded_newlines_cannot_impersonate_fields() {
        let one_word = CommandPlan::new(
            b"run".to_vec(),
            sh(),
            vec!["-c".to_owned(), "a b".to_owned()],
            workspace(),
            environment(),
            limits(),
        )
        .expect("plan");
        let two_words = CommandPlan::new(
            b"run".to_vec(),
            sh(),
            vec!["-c".to_owned(), "a".to_owned(), "b".to_owned()],
            workspace(),
            environment(),
            limits(),
        )
        .expect("plan");
        assert_ne!(one_word.digest(), two_words.digest());
        // A newline inside one field stays inside that field because
        // the declared length delimits it.
        let newline = CommandPlan::new(
            b"a\nb".to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace(),
            environment(),
            limits(),
        )
        .expect("plan");
        let split = CommandPlan::new(
            b"a".to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace_with_newline_leaf(),
            environment(),
            limits(),
        )
        .expect("plan");
        assert_ne!(newline.digest(), split.digest());
        // An environment value containing a newline stays inside its
        // own length-prefixed field too.
        let with_newline = environment_with(
            policy(),
            vec![("HOME".to_owned(), "a\nb".to_owned())],
        );
        let with_pair = environment_with(
            policy(),
            vec![
                ("HOME".to_owned(), "a".to_owned()),
                ("PATH".to_owned(), "b".to_owned()),
            ],
        );
        let newline_env = CommandPlan::new(
            b"run".to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace(),
            with_newline,
            limits(),
        )
        .expect("plan");
        let pair_env = CommandPlan::new(
            b"run".to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace(),
            with_pair,
            limits(),
        )
        .expect("plan");
        assert_ne!(newline_env.digest(), pair_env.digest());
    }

    #[test]
    fn command_digest_tracks_the_exact_command_bytes_only() {
        let base = plan(b"echo hi");
        assert_eq!(base.command_digest(), plan(b"echo hi").command_digest());
        assert_ne!(base.command_digest(), plan(b"echo hI").command_digest());
        assert_ne!(base.digest(), base.command_digest());
    }

    #[test]
    fn rejects_malformed_elements() {
        let cases = [
            (
                CommandPlan::new(
                    vec![b'x'; MAX_COMMAND_PLAN_BYTES + 1],
                    sh(),
                    vec!["-c".to_owned()],
                    workspace(),
                    environment(),
                    limits(),
                ),
                CommandPlanError::CommandTooLarge,
            ),
            (
                CommandPlan::new(
                    b"echo\0hi".to_vec(),
                    sh(),
                    vec!["-c".to_owned()],
                    workspace(),
                    environment(),
                    limits(),
                ),
                CommandPlanError::CommandContainsNul,
            ),
            (
                CommandPlan::new(
                    b"echo hi".to_vec(),
                    PathBuf::from("sh"),
                    vec!["-c".to_owned()],
                    workspace(),
                    environment(),
                    limits(),
                ),
                CommandPlanError::ShellProgramNotAbsolute,
            ),
            (
                CommandPlan::new(
                    b"echo hi".to_vec(),
                    sh(),
                    Vec::new(),
                    workspace(),
                    environment(),
                    limits(),
                ),
                CommandPlanError::ShellArgvEmpty,
            ),
            (
                CommandPlan::new(
                    b"echo hi".to_vec(),
                    sh(),
                    vec!["-c\0".to_owned()],
                    workspace(),
                    environment(),
                    limits(),
                ),
                CommandPlanError::ShellArgumentContainsNul,
            ),
            (
                CommandPlan::new(
                    b"echo hi".to_vec(),
                    sh(),
                    vec!["-c".to_owned()],
                    PathBuf::from("workspace"),
                    environment(),
                    limits(),
                ),
                CommandPlanError::WorkingDirectoryNotAbsolute,
            ),
        ];
        for (result, expected) in cases {
            assert_eq!(result.err(), Some(expected));
        }
    }

    #[test]
    fn environment_validation_bounds() {
        assert_eq!(
            CommandEnvironment::new(
                policy(),
                vec![(String::new(), "x".to_owned())],
            )
            .err(),
            Some(CommandPlanError::InvalidEnvName)
        );
        assert_eq!(
            CommandEnvironment::new(
                policy(),
                vec![("BAD NAME".to_owned(), "x".to_owned())],
            )
            .err(),
            Some(CommandPlanError::InvalidEnvName)
        );
        assert_eq!(
            CommandEnvironment::new(
                policy(),
                vec![("A/B".to_owned(), "x".to_owned())],
            )
            .err(),
            Some(CommandPlanError::InvalidEnvName)
        );
        assert_eq!(
            CommandEnvironment::new(
                policy(),
                vec![("HOME".to_owned(), "a\0b".to_owned())],
            )
            .err(),
            Some(CommandPlanError::InvalidEnvValue)
        );
        assert_eq!(
            CommandEnvironment::new(
                policy(),
                vec![
                    ("HOME".to_owned(), "a".to_owned()),
                    ("home".to_owned(), "b".to_owned()),
                ],
            )
            .err(),
            Some(CommandPlanError::DuplicateEnvName)
        );
        let too_many = (0..=MAX_COMMAND_ENV_VARS)
            .map(|index| (format!("V{index}"), "x".to_owned()))
            .collect();
        assert_eq!(
            CommandEnvironment::new(policy(), too_many).err(),
            Some(CommandPlanError::EnvironmentTooLarge)
        );
        // A valid list preserves its exact order.
        assert_eq!(
            environment().names().collect::<Vec<_>>(),
            ["HOME", "PATH"]
        );
    }

    #[test]
    fn debug_rendering_names_variables_and_redacts_values() {
        let rendered = format!("{:?}", environment());
        assert!(rendered.contains("HOME"), "{rendered}");
        assert!(rendered.contains("PATH"), "{rendered}");
        assert!(!rendered.contains("/home/testuser"), "{rendered}");
        assert!(!rendered.contains("/usr/bin"), "{rendered}");
    }

    #[test]
    fn environment_policy_and_limits_validate_their_bounds() {
        assert_eq!(
            EnvPolicyId::parse("").err(),
            Some(CommandPlanError::InvalidEnvPolicy)
        );
        assert_eq!(
            EnvPolicyId::parse("Siralos Env").err(),
            Some(CommandPlanError::InvalidEnvPolicy)
        );
        assert_eq!(
            EnvPolicyId::parse(&"a".repeat(65)).err(),
            Some(CommandPlanError::InvalidEnvPolicy)
        );
        EnvPolicyId::parse("siralos.bash-env.v1").expect("valid policy");
        assert_eq!(
            CommandLimits::new(0, 1, 1).err(),
            Some(CommandPlanError::ZeroLimit)
        );
        assert_eq!(
            CommandLimits::new(1, 0, 1).err(),
            Some(CommandPlanError::ZeroLimit)
        );
        assert_eq!(
            CommandLimits::new(1, 1, 0).err(),
            Some(CommandPlanError::ZeroLimit)
        );
    }

    #[test]
    fn non_utf8_paths_are_rejected() {
        // A lone 0xFF byte cannot become a UTF-8 path on Unix; on
        // Windows the same construction is not expressible this way,
        // so the case runs only where OsStr accepts raw bytes.
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let path = PathBuf::from(OsStr::from_bytes(b"/bin/\xff"));
            assert_eq!(
                CommandPlan::new(
                    b"echo hi".to_vec(),
                    path,
                    vec!["-c".to_owned()],
                    workspace(),
                    environment(),
                    limits(),
                )
                .err(),
                Some(CommandPlanError::NonUtf8Path)
            );
        }
    }
}
