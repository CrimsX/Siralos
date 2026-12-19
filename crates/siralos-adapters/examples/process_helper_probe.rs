//! Test-only marker executable used by the process supervisor tests.
//!
//! The process tests copy this program into a writable directory under a
//! helper name (for example `taskkill.exe` or `ps`) and put that directory
//! on `PATH`. If the production code ever resolved a helper by bare name,
//! this program would run and write `helper-ran.marker` beside itself; the
//! test asserts that marker is absent. It is not part of the product.
//!
//! The target is `harness = false` so `cargo test --all-targets` builds this
//! direct marker executable instead of a libtest harness, and a bare-name
//! lookup that ran it would really write the marker. Cargo may also run this
//! program as a non-harness test; it does nothing unless the command line
//! looks like one of the helper invocations.

fn main() {
    let helper_argument = std::env::args_os().skip(1).any(|argument| {
        matches!(
            argument.to_str(),
            Some(
                "/PID"
                    | "/T"
                    | "/F"
                    | "-NoProfile"
                    | "-NonInteractive"
                    | "-EncodedCommand"
                    | "-e"
                    | "-o"
                    | "pid=,ppid="
                    | "-KILL"
            )
        )
    });
    if !helper_argument {
        return;
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            let _ = std::fs::write(
                directory.join("helper-ran.marker"),
                b"the fake helper ran",
            );
        }
    }
}
