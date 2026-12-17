//! The stable launcher entry point.
//!
//! The installed entry binary reads its own canonical path, computes the
//! installation key, reads the bounded installation journal, validates the
//! recorded current image (regular file, not a reparse point, exact byte
//! length, matching SHA-256) and spawns it with the forwarded arguments,
//! environment, stdio, and exit status. When the current image fails
//! validation, the recorded rollback image is validated and spawned instead;
//! when neither validates, the launcher refuses path-free and spawns nothing.
//! Ordinary launches never mutate state and never roll back because a child
//! exited non-zero.
//!
//! The explicit `self rollback` command line is the one mutating path:
//! without needing the current image to start, the launcher verifies and
//! health-checks the recorded rollback image and commits the journal itself.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use siralos_adapters::paths;
use siralos_adapters::self_activate::launch::{
    self as launch, SELF_LAUNCH_STATE_UNAVAILABLE,
};
use siralos_adapters::self_activate::{HostSeam, entry_key};

/// The launcher binary name the installer looks for beside the running
/// `siralos` executable.
pub const LAUNCHER_BINARY_NAME: &str = "siralos-launcher";

const STATE_DETAIL: &str =
    "the installation entry or state directory could not be resolved";
const SPAWN_FAILED: &str = "SELF_LAUNCH_SPAWN_FAILED";
const SPAWN_DETAIL: &str = "the selected image could not be started";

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
    match launch::select_image(&state_dir, &key, &seam) {
        Ok(selected) => launch_image(selected.path(), &args),
        Err(refusal) => {
            let _ = writeln!(std::io::stderr(), "{}", refusal.summary_line());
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

fn refuse_spawn() {
    let _ = writeln!(
        std::io::stderr(),
        "siralos: launch failed: {SPAWN_FAILED} ({SPAWN_DETAIL})"
    );
}

#[cfg(unix)]
fn launch_image(image: &Path, args: &[OsString]) -> i32 {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(image);
    command.args(args);
    let _ = command.exec();
    refuse_spawn();
    1
}

#[cfg(not(unix))]
fn launch_image(image: &Path, args: &[OsString]) -> i32 {
    let mut command = Command::new(image);
    command.args(args);
    #[cfg(windows)]
    if suppress_console_window() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => {
            refuse_spawn();
            1
        }
    }
}

#[cfg(windows)]
fn suppress_console_window() -> bool {
    use std::io::IsTerminal;
    !(std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || std::io::stderr().is_terminal())
}
