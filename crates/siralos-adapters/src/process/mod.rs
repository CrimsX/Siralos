//! Process-boundary adapters: the one permission-only command runner,
//! its bounded supervisor, and the pure environment allowlist used by
//! approved shell plans. The runner spawns the approved plan exactly,
//! claims no OS isolation, and is selected on every platform.
//!
//! [`shell`] adds the one host-side shell resolution seam the `bash`
//! command plan binds (decision 183, slice a1): resolution answers
//! which program a launch would run, never whether one may run.

pub mod child_env;
pub mod command_runner;
pub mod env_source;
pub mod output_cap;
pub mod shell;

pub use command_runner::PermissionOnlyCommandRunner;
pub use env_source::{EnvironmentSource, ProcessEnvironment};
pub use output_cap::{BoundedRun, SuperviseFault, supervise_child};
pub use shell::{
    PathShellResolver, SHELL_COMMAND_FLAG, SHELL_PROGRAM_NAME,
    ShellResolutionError, ShellResolver,
};
