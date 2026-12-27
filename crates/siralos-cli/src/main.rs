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
        Ok(Command::Permissions) => {
            #[cfg(not(windows))]
            {
                eprintln!(
                    "siralos: --permissions is available only on Windows; no session was started"
                );
                ExitCode::from(1)
            }
            #[cfg(windows)]
            {
                use std::io::IsTerminal;
                // The picker owns both directions: ratatui paints on stdout
                // and crossterm reads key events from stdin. Redirecting
                // either one means no interactive picker, so refuse before
                // composing anything.
                if !siralos_cli::tui::stdout_is_tty()
                    || !std::io::stdin().is_terminal()
                {
                    eprintln!(
                        "siralos: --permissions requires an interactive terminal; no session was started"
                    );
                    return ExitCode::from(1);
                }
                match siralos_cli::interactive::run_permissions_tui(
                    approval_audit_root,
                ) {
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
        }
        Ok(Command::Interactive) => {
            // The interactive frontend is the TUI. A non-TTY invocation
            // cannot drive it; point the caller at the headless entry.
            if !siralos_cli::tui::stdout_is_tty() {
                eprintln!(
                    "siralos: the interactive session requires a terminal; use --print for non-interactive input"
                );
                return ExitCode::from(1);
            }
            match siralos_cli::interactive::run_interactive_tui_stdio(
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
            match siralos_cli::headless::run_headless(
                args.prompt(),
                args.json(),
                args.workspace_root(),
                approval_audit_root,
                &mut stdout,
            ) {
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
         \x20   siralos --permissions\n\
         \x20   siralos --print <prompt> [--json] [--cwd <dir>]\n\
         \n\
         OPTIONS:\n\
         \x20   -h, --help      Print this usage information\n\
         \x20   -V, --version   Print the version\n\
         \x20       --permissions\n\
         \x20                   On Windows, open the Workspace Read permissions picker and start a scoped one-run session (also /permissions in the TUI)\n\
         \x20   -p, --print <prompt>\n\
         \x20                   Send one prompt, print the answer, and exit without an interactive frontend\n\
         \x20       --json      With --print, emit one structured record instead of the answer text\n\
         \x20       --cwd <dir> With --print, use <dir> as the workspace root (default: the working directory)\n\
         \n\
         With no arguments, start the interactive terminal session (requires a terminal; use --print when stdout is not a terminal).\n\
         Interactive command: /skill <name> <task> loads one selected skill for the next turn (also accepted by --print).\n\
         Interactive command: /new clears the current conversation and starts a new thread (unscoped TUI; processed only while idle).\n\
         Ordinary unscoped TUI sessions resume their active conversation thread at startup; scoped, --permissions, --print, and headless runs never read or save threads.\n\
         \n\
         User state directory: (hidden)"
    );
    ExitCode::SUCCESS
}
