//! Approval-bound command identity (decision 183, slice a1).
//!
//! [`CommandPlan`] is the exact description of one host-prepared
//! command invocation: the command bytes, the host-resolved shell
//! program, the argv words the host will pass, the canonical working
//! directory, the environment policy identifier, and the execution
//! limits. Approval binds exactly those elements and nothing else:
//! [`CommandPlan::binding`] renders them as canonical
//! length-prefixed text, [`CommandPlan::digest`] is that text's
//! SHA-256 identity, and [`CommandPlan::command_digest`] is the
//! identity of the command bytes alone.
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
/// environment policy identifier is validated, and every limit is
/// positive. The fields are private because a plan that changes after
/// approval must not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPlan {
    command: Vec<u8>,
    shell_program: PathBuf,
    shell_args: Vec<String>,
    working_directory: PathBuf,
    env_policy: EnvPolicyId,
    limits: CommandLimits,
}

impl CommandPlan {
    /// Validate and hold one complete invocation.
    ///
    /// `shell_program` is the resolution result (an absolute,
    /// canonical executable path chosen by the host); `shell_args`
    /// are the argv words after the program, never a shell string the
    /// launch boundary would re-split; `working_directory` is the
    /// caller's already-canonicalized workspace directory. Canonicality
    /// is a caller contract because this type performs no filesystem
    /// work: the plan binds the exact bytes it is given, so a second
    /// spelling of one directory would be a second plan, and approval
    /// for one never covers the other.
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
        env_policy: EnvPolicyId,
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
            env_policy,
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

    /// The environment policy identifier.
    #[must_use]
    pub fn env_policy(&self) -> &EnvPolicyId {
        &self.env_policy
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
        push_field(&mut binding, "env.policy", self.env_policy.as_str());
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
        CommandLimits, CommandPlan, CommandPlanError, EnvPolicyId,
        MAX_COMMAND_PLAN_BYTES,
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

    fn plan(command: &[u8]) -> CommandPlan {
        CommandPlan::new(
            command.to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace(),
            policy(),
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
        let variants = [
            plan(b"echo hi "),
            CommandPlan::new(
                b"echo hi".to_vec(),
                abs(&["usr", "bin", "sh"]),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                policy(),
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
                policy(),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace().join("sub"),
                policy(),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                EnvPolicyId::parse("siralos.bash-env.v2").expect("policy"),
                limits(),
            )
            .expect("plan"),
            CommandPlan::new(
                b"echo hi".to_vec(),
                sh(),
                vec!["-c".to_owned(), "echo hi".to_owned()],
                workspace(),
                policy(),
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
            policy(),
            limits(),
        )
        .expect("plan");
        let two_words = CommandPlan::new(
            b"run".to_vec(),
            sh(),
            vec!["-c".to_owned(), "a".to_owned(), "b".to_owned()],
            workspace(),
            policy(),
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
            policy(),
            limits(),
        )
        .expect("plan");
        let split = CommandPlan::new(
            b"a".to_vec(),
            sh(),
            vec!["-c".to_owned(), "echo hi".to_owned()],
            workspace_with_newline_leaf(),
            policy(),
            limits(),
        )
        .expect("plan");
        assert_ne!(newline.digest(), split.digest());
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
                    policy(),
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
                    policy(),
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
                    policy(),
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
                    policy(),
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
                    policy(),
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
                    policy(),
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
                    policy(),
                    limits(),
                )
                .err(),
                Some(CommandPlanError::NonUtf8Path)
            );
        }
    }
}
