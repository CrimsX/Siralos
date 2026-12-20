//! Shared presentation helpers for the opt-in `self` commands.

use std::io::Write;

/// Write one summary line and flush it.
pub(crate) fn write_line(
    out: &mut dyn Write,
    line: &str,
) -> std::io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}
