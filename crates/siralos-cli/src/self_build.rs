//! The opt-in `self build` presentation.
//!
//! The command builds the host binary into one stage, health-checks the
//! candidate, and prints exactly one bounded, path-free line. It never
//! replaces, renames, or activates the running binary; activation is a later
//! slice and no code path here touches it.

use std::io::Write;
use std::path::Path;

use siralos_adapters::self_build::{
    HostSeam, SelfBuildFailure, SelfBuildRequest, SelfBuildSuccess,
    run as run_self_build,
};

use crate::SelfBuildArgs;

/// Why one self-build invocation exited non-zero.
#[derive(Debug, Clone)]
pub enum RunFailure {
    /// The build failed with a typed, path-free failure.
    Refused(SelfBuildFailure),
    /// The outcome was real, but its one line could not be written.
    SummaryUnwritten,
}

/// Run one self-build invocation and print its one bounded line.
///
/// # Errors
///
/// Returns [RunFailure::Refused] with the typed failure after printing it,
/// and [RunFailure::SummaryUnwritten] when the line could not be written.
pub fn run(
    args: &SelfBuildArgs,
    workspace: &Path,
    repository: Option<&Path>,
    state_dir: Option<&Path>,
    out: &mut dyn Write,
) -> Result<SelfBuildSuccess, RunFailure> {
    let mut request = SelfBuildRequest::new(workspace, repository, state_dir);
    if let Some(stage) = args.stage() {
        request = request.with_stage(stage);
    }
    match run_self_build(&request, &HostSeam) {
        Ok(success) => {
            let line = if args.json() {
                success.json_line()
            } else {
                success.summary_line()
            };
            write_line(out, &line)
                .map_err(|_| RunFailure::SummaryUnwritten)?;
            Ok(success)
        }
        Err(failure) => {
            let line = if args.json() {
                failure.json_line()
            } else {
                failure.summary_line()
            };
            if write_line(out, &line).is_err() {
                return Err(RunFailure::SummaryUnwritten);
            }
            Err(RunFailure::Refused(failure))
        }
    }
}

/// Write one summary line and flush it.
fn write_line(out: &mut dyn Write, line: &str) -> std::io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}
