//! Process-boundary adapters: truthful availability reporting, plus
//! the execution paths approval can authorize. ADR 0038 adds the sandbox
//! backend port implementation, whose live probe reports the honest
//! execution state.
//!
//! ADR 0043 slices b and c make the permission-only backend the only
//! executing path: it spawns the approved plan exactly, claims no OS
//! isolation, and is selected on every platform now that the enforcing
//! backend and its pinned runtime are deleted. The host refusal
//! implements the port for the direct callers that construct it
//! (`BashTool::new`), so no approved command is silently downgraded.
//!
//! [`shell`] adds the one host-side shell resolution seam the `bash`
//! command plan binds (decision 183, slice a1): resolution answers
//! which program a launch would run, never whether one may run.

pub mod command_runners;
pub mod env_source;
pub mod output_cap;
pub mod permission_backend;
pub mod sandbox_backend;
pub mod shell;

pub use env_source::{EnvironmentSource, ProcessEnvironment};
pub use output_cap::{BoundedRun, SuperviseFault, supervise_child};
pub use permission_backend::PermissionOnlyBackend;
pub use shell::{
    PathShellResolver, SHELL_COMMAND_FLAG, SHELL_PROGRAM_NAME,
    ShellResolutionError, ShellResolver,
};
