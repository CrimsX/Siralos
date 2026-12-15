//! The opt-in `self activate` and `self rollback` presentation.
//!
//! Each command prints exactly one bounded, path-free line. The adapter owns
//! the ordering, refusals, state record, and swap; this module only turns the
//! arguments into a request and the result into a line.

use std::io::Write;
use std::path::Path;

use siralos_adapters::self_activate::{
    ActivateFailure, ActivateRequest, ActivateSuccess, HostSeam,
    RollbackFailure, RollbackRequest, RollbackSuccess,
    activate as run_activation, rollback as run_adapter_rollback,
};

use crate::SelfActivateArgs;

/// Why one `self activate` invocation exited non-zero.
#[derive(Debug, Clone)]
pub enum ActivateRunFailure {
    /// Activation refused or failed with a typed, path-free failure.
    Refused(ActivateFailure),
    /// The outcome was real, but its one line could not be written.
    SummaryUnwritten,
}

/// Why one `self rollback` invocation exited non-zero.
#[derive(Debug, Clone)]
pub enum RollbackRunFailure {
    /// Rollback refused or failed with a typed, path-free failure.
    Refused(RollbackFailure),
    /// The outcome was real, but its one line could not be written.
    SummaryUnwritten,
}

/// Run one activation and print its one bounded line.
///
/// # Errors
///
/// Returns [ActivateRunFailure::Refused] with the typed failure after printing
/// it, and [ActivateRunFailure::SummaryUnwritten] when the line could not be
/// written.
pub fn run_activate(
    args: &SelfActivateArgs,
    state_dir: &Path,
    installation: &Path,
    out: &mut dyn Write,
) -> Result<ActivateSuccess, ActivateRunFailure> {
    let mut request = ActivateRequest::new(installation, state_dir);
    if let Some(stage) = args.stage() {
        request = request.with_stage(stage);
    }
    match run_activation(&request, &HostSeam) {
        Ok(success) => {
            write_line(out, &success.summary_line())
                .map_err(|_| ActivateRunFailure::SummaryUnwritten)?;
            Ok(success)
        }
        Err(failure) => {
            if write_line(out, &failure.summary_line()).is_err() {
                return Err(ActivateRunFailure::SummaryUnwritten);
            }
            Err(ActivateRunFailure::Refused(failure))
        }
    }
}

/// Run one rollback and print its one bounded line.
///
/// # Errors
///
/// Returns [RollbackRunFailure::Refused] with the typed failure after printing
/// it, and [RollbackRunFailure::SummaryUnwritten] when the line could not be
/// written.
pub fn run_rollback(
    state_dir: &Path,
    installation: &Path,
    out: &mut dyn Write,
) -> Result<RollbackSuccess, RollbackRunFailure> {
    let request = RollbackRequest::new(installation, state_dir);
    match run_adapter_rollback(&request, &HostSeam) {
        Ok(success) => {
            write_line(out, &success.summary_line())
                .map_err(|_| RollbackRunFailure::SummaryUnwritten)?;
            Ok(success)
        }
        Err(failure) => {
            if write_line(out, &failure.summary_line()).is_err() {
                return Err(RollbackRunFailure::SummaryUnwritten);
            }
            Err(RollbackRunFailure::Refused(failure))
        }
    }
}

/// Write one summary line and flush it.
fn write_line(out: &mut dyn Write, line: &str) -> std::io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}
