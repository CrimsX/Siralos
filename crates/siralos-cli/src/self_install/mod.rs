//! The opt-in `self install` presentation.
//!
//! Each command prints exactly one bounded, path-free line. The adapter owns
//! the launcher installation, image publish, health check, journal write,
//! entry install, and image collection; this module turns the arguments into
//! a request and the result into a line.

use std::io::Write;
use std::path::Path;

use siralos_adapters::self_activate::{
    HostSeam, InstallFailure, InstallRequest, InstallSuccess, install_launcher,
};

use crate::SelfInstallArgs;

/// Why one `self install` invocation exited non-zero.
#[derive(Debug, Clone)]
pub enum InstallRunFailure {
    /// Installation refused or failed with a typed, path-free failure.
    Refused(InstallFailure),
    /// The outcome was real, but its one line could not be written.
    SummaryUnwritten,
}

/// Run one installation or migration and print its one bounded line.
///
/// # Errors
///
/// Returns [InstallRunFailure::Refused] with the typed failure after printing
/// it, and [InstallRunFailure::SummaryUnwritten] when the line could not be
/// written.
pub fn run_install(
    args: &SelfInstallArgs,
    state_dir: &Path,
    entry: &Path,
    launcher: &Path,
    out: &mut dyn Write,
) -> Result<InstallSuccess, InstallRunFailure> {
    let mut request = InstallRequest::new(entry, launcher, state_dir);
    if let Some(stage) = args.stage() {
        request = request.with_stage(stage);
    }
    match install_launcher(&request, &HostSeam) {
        Ok(success) => {
            write_line(out, &success.summary_line())
                .map_err(|_| InstallRunFailure::SummaryUnwritten)?;
            Ok(success)
        }
        Err(failure) => {
            if write_line(out, &failure.summary_line()).is_err() {
                return Err(InstallRunFailure::SummaryUnwritten);
            }
            Err(InstallRunFailure::Refused(failure))
        }
    }
}

fn write_line(out: &mut dyn Write, line: &str) -> std::io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}
