//! The stable launcher entry point.
//!
//! The installed entry binary reads its own canonical path, computes the
//! installation key, reads the bounded installation journal, and validates the
//! recorded current image (regular file, not a reparse point, exact byte
//! length, matching SHA-256). It spawns the validated image with the forwarded
//! arguments, environment, stdio, and exit status. When the current image
//! cannot be launched at all (validation fails, or the OS cannot spawn/exec
//! the validated image after one transient retry), the launcher performs one
//! bounded automatic rollback: it re-reads the journal, validates and
//! health-checks the recorded rollback image, commits generation + 1 with the
//! rollback image as current and the rollback slot cleared through one journal
//! compare-and-swap, writes a path-free notice to stderr, and spawns the
//! restored image. A non-zero child exit never triggers a rollback, and there
//! is no launch-time health probe.
//!
//! The explicit `self rollback` command line uses the same rollback operation
//! without an expected failed current: without needing the current image to
//! start, the launcher verifies and health-checks the recorded rollback image
//! and commits the journal itself.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use siralos_adapters::paths;
use siralos_adapters::self_activate::launch::{
    self, LaunchOutcome, LaunchProcess, SELF_LAUNCH_STATE_UNAVAILABLE,
    SpawnFailure, SpawnOutcome,
};
use siralos_adapters::self_activate::{HostSeam, entry_key};

/// The launcher binary name the installer looks for beside the running
/// `siralos` executable.
pub const LAUNCHER_BINARY_NAME: &str = "siralos-launcher";

const STATE_DETAIL: &str =
    "the installation entry or state directory could not be resolved";

/// The path of the launcher binary beside the running executable.
#[must_use]
pub fn launcher_binary_beside_current_exe() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let parent = current.parent()?;
    Some(parent.join(format!(
        "{LAUNCHER_BINARY_NAME}{}",
        std::env::consts::EXE_SUFFIX
    )))
}

/// Run the launcher for the current process and return its exit code.
#[must_use]
pub fn run() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Ok(state_dir) = paths::state_dir() else {
        refuse_state();
        return 1;
    };
    let Ok(entry) = std::env::current_exe() else {
        refuse_state();
        return 1;
    };
    let Some(key) = entry_key(&entry) else {
        refuse_state();
        return 1;
    };
    let seam = HostSeam;
    if is_explicit_rollback(&args) {
        return match launch::recover_rollback(&state_dir, &key, &seam) {
            Ok(selected) => {
                let _ = writeln!(
                    std::io::stdout(),
                    "siralos: self rollback ok: restored sha256 {}, version {}, image run {}",
                    selected.digest(),
                    selected.version(),
                    selected.run_id()
                );
                0
            }
            Err(refusal) => {
                let _ =
                    writeln!(std::io::stderr(), "{}", refusal.summary_line());
                1
            }
        };
    }
    let process = HostLaunchProcess;
    let mut stderr = std::io::stderr();
    match launch::run_launch(
        &state_dir,
        &key,
        &args,
        &seam,
        &process,
        &mut stderr,
    ) {
        LaunchOutcome::Exited { code, .. } => code,
        LaunchOutcome::Refused { refusal, .. } => {
            let _ = writeln!(stderr, "{}", refusal.summary_line());
            1
        }
    }
}

fn is_explicit_rollback(args: &[OsString]) -> bool {
    args.len() == 2
        && args[0].as_os_str() == OsStr::new("self")
        && args[1].as_os_str() == OsStr::new("rollback")
}

fn refuse_state() {
    let _ = writeln!(
        std::io::stderr(),
        "siralos: launch failed: {SELF_LAUNCH_STATE_UNAVAILABLE} ({STATE_DETAIL})"
    );
}

/// The production process seam. On Unix the normal success path replaces the
/// launcher process with `exec`; an exec failure returns and permits
/// automatic rollback. On other platforms the child inherits arguments,
/// environment, stdio, and working directory, and its exit status is
/// propagated.
struct HostLaunchProcess;

impl LaunchProcess for HostLaunchProcess {
    fn start(&self, image: &Path, args: &[OsString]) -> SpawnOutcome {
        let mut command = Command::new(image);
        command.args(args);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let error = command.exec();
            SpawnOutcome::Failed(classify_spawn_error(&error))
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            if suppress_console_window() {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            match command.status() {
                Ok(status) => SpawnOutcome::Exited(status.code().unwrap_or(1)),
                Err(error) => {
                    SpawnOutcome::Failed(classify_spawn_error(&error))
                }
            }
        }
    }
}

fn classify_spawn_error(error: &std::io::Error) -> SpawnFailure {
    if is_transient_spawn_error(error) {
        SpawnFailure::Transient
    } else {
        SpawnFailure::Permanent
    }
}

fn is_transient_spawn_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        // EINTR (4), EAGAIN (11), ETXTBSY (26): a single immediate retry may
        // succeed without replacing the launcher with a supervising spawn.
        matches!(
            error.raw_os_error(),
            Some(code) if code == 4 || code == 11 || code == 26
        )
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: another handle
        // briefly holds the image; one immediate retry may start it.
        matches!(error.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

#[cfg(windows)]
fn suppress_console_window() -> bool {
    use std::io::IsTerminal;
    !(std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || std::io::stderr().is_terminal())
}
