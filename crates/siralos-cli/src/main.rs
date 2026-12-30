//! Entry point of the `siralos` binary.
//!
//! The default invocation enters the TUI interactive session on a terminal;
//! fixed flags remain deterministic, non-interactive inspection surfaces.

use std::env;
use std::process::ExitCode;

use siralos_cli::{Command, parse_args};

fn main() -> ExitCode {
    let args = env::args_os().skip(1);
    // The trusted approval-audit root is resolved ONCE here, at the binary
    // boundary, and handed to whichever session entry runs. No session entry
    // resolves it itself, so the value a caller injects is the value
    // composition installs.
    let approval_audit_root =
        siralos_cli::interactive::trusted_approval_audit_root();
    match parse_args(args) {
        Ok(Command::Interactive(startup)) => {
            // The interactive frontend is the TUI. A non-TTY invocation
            // cannot drive it; point the caller at the headless entry.
            if !siralos_cli::tui::stdout_is_tty() {
                eprintln!(
                    "siralos: the interactive session requires a terminal; use --print for non-interactive input"
                );
                return ExitCode::from(1);
            }
            let options = siralos_cli::interactive::InteractiveOptions {
                approval_mode: startup.approval_mode,
                permission_mode: startup.permission_mode,
                read_whitelist: &startup.read_whitelist,
                write_whitelist: &startup.write_whitelist,
                enabled_local_plugins: &startup.enabled_local_plugins,
                ..Default::default()
            };
            match siralos_cli::interactive::run_interactive_tui_with_options(
                options,
                approval_audit_root,
            ) {
                Ok(siralos_cli::interactive::TuiRunOutcome::Closed) => {
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!(
                        "siralos: {}",
                        siralos_cli::sanitize::sanitize_for_display(
                            &error.to_string()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::Headless(args)) => {
            // One prompt, one turn, no interactive frontend (headless mode).
            let mut stdout = std::io::stdout();
            let result = if args.stream() {
                siralos_cli::headless::run_headless_streaming_with_settings(
                    args.prompt(),
                    args.workspace_root(),
                    approval_audit_root,
                    args.startup(),
                    &mut stdout,
                )
            } else {
                siralos_cli::headless::run_headless_with_settings(
                    args.prompt(),
                    args.json(),
                    args.workspace_root(),
                    approval_audit_root,
                    args.startup(),
                    &mut stdout,
                )
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!(
                        "siralos: {}",
                        siralos_cli::sanitize::sanitize_for_display(
                            &error.to_string()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::Version) => print_version(),
        Ok(Command::Help) => {
            print_usage();
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "siralos: {}",
                siralos_cli::sanitize::sanitize_for_display(
                    &error.to_string()
                )
            );
            eprintln!("Try `siralos --help` for usage.");
            ExitCode::from(2)
        }
    }
}

/// Print the product version and exit successfully.
fn print_version() -> ExitCode {
    // The package version is declared in Cargo.toml and is always a
    // strict three-part numeric version; a violation is a build-time
    // packaging error, not a runtime failure.
    let version = siralos_core::version::Version::parse(env!(
        "CARGO_PKG_VERSION"
    ))
    .expect(
        "the siralos-cli package version is always a valid numeric version",
    );
    println!("siralos {version}");
    ExitCode::SUCCESS
}

/// Print usage text and exit successfully.
fn print_usage() -> ExitCode {
    let _state_dir = siralos_adapters::paths::state_dir().ok();
    println!(
        "siralos: a deterministic, security-first software-development and QA harness\n\
         \n\
         USAGE:\n\
         \x20   siralos [--help | --version]\n\
         \x20   siralos [session options]\n\
         \x20   siralos --print <prompt> [--json | --stream] [--cwd <dir>] [session options]\n\
         \n\
         OPTIONS:\n\
         \x20   -h, --help      Print this usage information\n\
         \x20   -V, --version   Print the version\n\
         \x20   -p, --print <prompt>\n\
         \x20                   Send one prompt, print the answer, and exit without an interactive frontend\n\
         \x20       --json      With --print, emit one structured record instead of the answer text\n\
         \x20       --stream    With --print, emit NDJSON events as they happen (not with --json)\n\
         \x20       --cwd <dir> With --print, use <dir> as the workspace root (default: the working directory)\n\
         \x20       --auto      Auto approval mode (manual is the default)\n\
         \x20       --manual    Require host approval for reviewable actions (default)\n\
         \x20       --read <path>  Narrow the workspace read whitelist (repeatable)\n\
         \x20       --write <path> Narrow the workspace write whitelist (repeatable; implies read)\n\
         \x20       --full-access  Request host-wide full access\n\
         \x20       --enable-plugin <name>  Enable a local workspace plugin (repeatable)\n\
         \n\
         With no arguments, start the interactive terminal session (requires a terminal; use --print when stdout is not a terminal).\n\
         Interactive command: /new clears the current conversation and starts a new thread (unscoped TUI; processed only while idle).\n\
         Ordinary TUI sessions resume their active conversation thread at startup; --print and headless runs never read or save threads.\n\
         \n\
         User state directory: (hidden)"
    );
    ExitCode::SUCCESS
}
