//! Sandboxed command-execution port (ADR 0038).
//!
//! Core owns the capability vocabulary for the `bash` default tool:
//! the backend trait, the typed unavailability reasons, the
//! availability report, and the bounded-execution contract types
//! (command, limits, outcome). Core launches nothing — spawning a
//! child is forbidden here by the architecture check — so only an
//! adapter implements [`SandboxBackend`]. A skipped or failed live probe is
//! never availability, and a backend that runs approved commands without
//! OS isolation reports [`SandboxAvailability::PermissionOnly`] instead of
//! an enforcement report it cannot prove.
//!
//! ADR 0043 slice (c) deleted the enforcing backend, so every production
//! backend reports [`SandboxAvailability::PermissionOnly`] or
//! [`SandboxAvailability::Unavailable`]. [`SandboxAvailability::Available`]
//! and [`SandboxEnforcement`] survive for the one caller that still
//! constructs them: the differential harness's scripted backend, which
//! pins the runner mapping without spawning anything. No product code
//! claims enforcement any more.

use std::path::PathBuf;

use crate::provider::CancellationSignal;

/// Why a sandboxed command cannot run.
///
/// Mirrors the SECURITY.md backend states: none of them is treated
/// as secure, and none of them ever authorizes execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxUnavailableReason {
    /// One-time elevated setup never ran (never run automatically,
    /// never UAC from the harness).
    SetupRequired,
    /// A backend dependency (`bwrap`, seatbelt tooling) is absent.
    DependencyMissing,
    /// The backend cannot express the required enforcement
    /// (per-execution filesystem grants, host-read allowlist).
    EnforcementUnsupported,
    /// A live conformance probe did not pass.
    ProbeFailed,
}

impl SandboxUnavailableReason {
    /// The exact externally observable reason.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::SetupRequired => {
                "sandbox setup is required and was never performed"
            }
            Self::DependencyMissing => {
                "a sandbox backend dependency is missing"
            }
            Self::EnforcementUnsupported => {
                "the backend cannot express the required enforcement"
            }
            Self::ProbeFailed => "the live conformance probe did not pass",
        }
    }
}

impl std::fmt::Display for SandboxUnavailableReason {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SandboxUnavailableReason {}

/// What a passing enforcing probe proves, item by item. Every field
/// must hold for [`SandboxAvailability::Available`]; the constructor
/// below is the only one and refuses a partial report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxEnforcement {
    /// The backend grants exactly this execution's filesystem roots.
    pub filesystem_grants: bool,
    /// Host reads are limited to the proven allowlist.
    pub host_read_allowlist: bool,
    /// Outbound network is denied for the child tree.
    pub network_denied: bool,
    /// Grandchildren die with the process tree.
    pub tree_confinement: bool,
}

impl SandboxEnforcement {
    /// The full report an enforcing live probe must produce. A partial
    /// report is not a weaker availability: it is unavailability.
    #[must_use]
    pub fn full() -> Self {
        Self {
            filesystem_grants: true,
            host_read_allowlist: true,
            network_denied: true,
            tree_confinement: true,
        }
    }
}

/// What a permission-only backend can honestly promise: the approved
/// invocation runs, and nothing more. The child holds the launching
/// account's filesystem and network access, so no isolation is
/// claimed; the supervisor kills the direct shell child on timeout or
/// cancellation, and descendants are not guaranteed to follow.
///
/// This is a distinct state, never [`SandboxEnforcement::full`]: a
/// backend that cannot isolate reports it instead of inventing an
/// enforcement report it cannot prove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionOnlyReport {
    /// The child runs with the launching account's filesystem access.
    pub account_filesystem_access: bool,
    /// The child runs with the launching account's network access.
    pub account_network_access: bool,
    /// Timeout and cancellation kill the direct shell child; the
    /// process tree is not guaranteed to follow.
    pub kills_direct_child_only: bool,
}

impl PermissionOnlyReport {
    /// The only report a permission-only backend may make.
    #[must_use]
    pub fn account_access() -> Self {
        Self {
            account_filesystem_access: true,
            account_network_access: true,
            kills_direct_child_only: true,
        }
    }

    /// The exact externally observable statement: what approval means
    /// here, and what is not claimed.
    #[must_use]
    pub fn message(self) -> &'static str {
        "permission-only (the approved command runs with the launching \
         account's access; no filesystem, network, or process-tree \
         isolation is claimed; timeout or cancellation kills the direct \
         shell child only)"
    }
}

/// Whether approved command execution may run, and what it enforces.
///
/// Three states, each honest:
///
/// - [`SandboxAvailability::Available`] - a live probe proved every
///   isolation item. No production backend reports it since ADR 0043
///   slice (c) deleted the enforcing backend; the differential harness's
///   scripted backend constructs it to pin the runner mapping.
/// - [`SandboxAvailability::PermissionOnly`] - the backend runs an
///   approved invocation with the launching account's access and
///   claims no isolation. This is the only executing state in the
///   product.
/// - [`SandboxAvailability::Unavailable`] - execution is refused
///   without spawning anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAvailability {
    /// A live probe proved every enforcement item.
    Available(SandboxEnforcement),
    /// The backend runs an approved invocation without OS isolation.
    PermissionOnly(PermissionOnlyReport),
    /// Execution is refused without spawning anything.
    Unavailable(SandboxUnavailableReason),
}

/// One prepared command: program plus argument words (never a shell
/// string the backend must re-split), an explicit environment, and the
/// working directory the approval bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxCommand {
    /// Executable name or absolute path, resolved by the backend.
    pub program: String,
    /// Argument words, passed without shell interpretation.
    pub args: Vec<String>,
    /// Exact child environment (allowlist-built, never inherited
    /// verbatim).
    pub env: Vec<(String, String)>,
    /// Directory the child starts in: the plan's canonical working
    /// directory, never a re-derived default.
    pub workdir: PathBuf,
}

/// Execution bounds. Cancellation arrives separately through the
/// signal; the timeout kills the supervised child when it wins, and the
/// direct shell child is all that is guaranteed to die (the shared
/// supervisor also asks the platform to terminate the child tree best
/// effort, but no process-tree confinement is claimed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxLimits {
    /// Wall-clock timeout in milliseconds; expiry kills the child.
    pub timeout_ms: u64,
    /// Retained stdout cap in bytes; excess sets truncation.
    pub stdout_max_bytes: usize,
    /// Retained stderr cap in bytes; excess sets truncation.
    pub stderr_max_bytes: usize,
}

impl SandboxLimits {
    /// The default tool bounds (ADR 0038 §5): bounded streams with
    /// explicit truncation flags, never silent prefixes.
    #[must_use]
    pub fn default_tool_limits() -> Self {
        Self {
            timeout_ms: 120_000,
            stdout_max_bytes: 1_048_576,
            stderr_max_bytes: 262_144,
        }
    }
}

/// Bounded outcome of one sandboxed execution. Truncation is always
/// flagged; a prefix is never presented as complete output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxOutput {
    /// Process exit code (`None` when killed or cancelled).
    pub status_code: Option<i32>,
    /// Retained stdout bytes (at most the stream cap).
    pub stdout: Vec<u8>,
    /// Retained stderr bytes (at most the stream cap).
    pub stderr: Vec<u8>,
    /// stdout exceeded its cap and was cut.
    pub stdout_truncated: bool,
    /// stderr exceeded its cap and was cut.
    pub stderr_truncated: bool,
    /// The timeout killed the supervised child.
    pub timed_out: bool,
    /// Cancellation won before completion.
    pub cancelled: bool,
}

/// Why an authorized execution still failed. Unavailability never
/// reaches this type through the tool path: the caller maps a failing
/// probe to the typed refusal without calling `execute`.
/// [`SandboxError::BackendUnavailable`] is the defense-in-depth
/// refusal when `execute` is reached without a usable backend all
/// the same: nothing was spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxError {
    /// Spawn, kill, or wait faulted after the backend accepted the
    /// invocation.
    ExecutionFailed,
    /// Reached without a usable backend; nothing was spawned.
    BackendUnavailable,
}

impl SandboxError {
    /// The exact externally observable message.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::ExecutionFailed => {
                "command execution faulted after the backend accepted it"
            }
            Self::BackendUnavailable => {
                "command execution was requested without a usable backend"
            }
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SandboxError {}

/// The command-execution backend port. Object-safe by construction
/// (no generics, no `Self` in return position); the adapter owns
/// every spawn it performs.
pub trait SandboxBackend {
    /// Report the backend's honest execution state. A probe that
    /// cannot run, or that proves anything less than complete
    /// enforcement, reports [`SandboxAvailability::Unavailable`]; a
    /// backend that can run an approved invocation without isolation
    /// reports [`SandboxAvailability::PermissionOnly`] and never an
    /// enforcement report it cannot prove.
    fn probe(&self) -> SandboxAvailability;

    /// Execute one authorized command. The caller consults
    /// [`probe`](SandboxBackend::probe) first and decides what its
    /// state permits: an unavailable backend is refused without calling
    /// this method, and a permission-only backend runs only after the
    /// approval gate. [`SandboxError`] covers faults after the backend
    /// accepted the invocation, never unavailability itself.
    ///
    /// # Cancellation
    ///
    /// The signal is observed between spawn, wait, and kill; once
    /// the outcome is recorded, cancellation cannot rewrite it.
    fn execute(
        &self,
        command: &SandboxCommand,
        limits: &SandboxLimits,
        cancellation: CancellationSignal<'_>,
    ) -> Result<SandboxOutput, SandboxError>;
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionOnlyReport, SandboxAvailability, SandboxEnforcement,
        SandboxLimits, SandboxUnavailableReason,
    };

    #[test]
    fn default_tool_limits_bound_both_streams() {
        let limits = SandboxLimits::default_tool_limits();
        assert!(limits.timeout_ms > 0);
        assert!(limits.stdout_max_bytes > 0);
        assert!(limits.stderr_max_bytes > 0);
    }

    #[test]
    fn permission_only_is_its_own_honest_state() {
        let report = PermissionOnlyReport::account_access();
        assert!(report.account_filesystem_access);
        assert!(report.account_network_access);
        assert!(report.kills_direct_child_only);
        let availability = SandboxAvailability::PermissionOnly(report);
        assert_ne!(
            availability,
            SandboxAvailability::Available(SandboxEnforcement::full()),
            "permission-only is never reported as full enforcement"
        );
        assert!(
            report.message().contains("no filesystem, network, or"),
            "{}",
            report.message()
        );
        assert!(
            report.message().contains("launching account's access"),
            "{}",
            report.message()
        );
        assert!(
            matches!(
                SandboxAvailability::Unavailable(
                    SandboxUnavailableReason::EnforcementUnsupported
                ),
                SandboxAvailability::Unavailable(_)
            ),
            "unavailability stays distinct from permission-only"
        );
    }
}
