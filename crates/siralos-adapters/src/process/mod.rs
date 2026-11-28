//! Process-boundary adapters: truthful availability reporting, plus
//! the execution paths approval can authorize. Stage 4.1 adds the
//! generic controlled runtime execution adapter, which still reports
//! unavailable when the identity-bound primitive is absent. ADR 0038
//! adds the sandbox backend port implementation, whose live probe
//! reports the honest enforcement state, and Phase C adds the
//! enforcing backend over the pinned Sandbox Runtime CLI: it spawns
//! only after its live canary proves enforcement on this machine right
//! now.
//!
//! ADR 0043 slice b adds the permission-only backend: it spawns the
//! approved plan exactly, claims no OS isolation, and is selected on
//! Windows where the pinned runtime cannot prove enforcement.
//!
//! [`shell`] adds the one host-side shell resolution seam the `bash`
//! command plan binds (decision 183, slice a1): resolution answers
//! which program a launch would run, never whether one may run.

pub mod command_runners;
pub mod enforcing_backend;
pub mod env_source;
pub mod output_cap;
pub mod permission_backend;
pub mod runtime_execution;
pub mod sandbox_backend;
pub mod shell;

pub use env_source::{EnvironmentSource, ProcessEnvironment};
pub use output_cap::{BoundedRun, SuperviseFault, supervise_child};
pub use permission_backend::PermissionOnlyBackend;
pub use runtime_execution::{
    RUNTIME_EXECUTION_UNAVAILABLE_REASON, decide_adapter_runtime_execution,
    is_runtime_execution_available,
};
pub use shell::{
    PathShellResolver, SHELL_COMMAND_FLAG, SHELL_PROGRAM_NAME,
    ShellResolutionError, ShellResolver,
};
