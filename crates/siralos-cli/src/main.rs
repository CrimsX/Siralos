//! Entry point of the `siralos` binary.
//!
//! The default invocation enters the synchronous R7.5 interactive session;
//! fixed flags remain deterministic, non-interactive inspection surfaces.

use std::env;
use std::process::ExitCode;

#[cfg(windows)]
use siralos_cli::desktop;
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
        Ok(Command::Stdio) => {
            // --stdio forces the stdio frontend regardless of TTY (decision 105 A2).
            match siralos_cli::interactive::run_interactive_stdio(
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
        Ok(Command::Desktop) => {
            #[cfg(not(windows))]
            {
                eprintln!("siralos: --desktop requires Windows");
                ExitCode::from(1)
            }
            #[cfg(windows)]
            {
                match desktop::run(approval_audit_root) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!(
                            "siralos: {}",
                            siralos_cli::sanitize::sanitize_for_display(
                                &error
                            )
                        );
                        ExitCode::from(1)
                    }
                }
            }
        }
        Ok(Command::Interactive) => {
            // Default: TUI when stdout is a TTY, stdio silently otherwise (A1/A2).
            if siralos_cli::tui::should_launch_tui(
                false,
                siralos_cli::tui::stdout_is_tty(),
            ) {
                match siralos_cli::interactive::run_interactive_tui_stdio(
                    approval_audit_root,
                ) {
                    Ok(siralos_cli::interactive::TuiRunOutcome::Closed) => {
                        ExitCode::SUCCESS
                    }
                    Ok(siralos_cli::interactive::TuiRunOutcome::Relaunch(
                        plan,
                    )) => {
                        let code =
                            siralos_cli::interactive::execute_relaunch(&plan);
                        std::process::exit(code);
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
            } else {
                // Non-TTY silent stdio — no diagnostic (the diagnostic existed only for removed --tui-without-tty mismatch).
                match siralos_cli::interactive::run_interactive_stdio(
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
        Ok(Command::Lock) => {
            #[cfg(not(windows))]
            {
                eprintln!(
                    "siralos: lock is available only on Windows; no lock was written"
                );
                ExitCode::from(1)
            }
            #[cfg(windows)]
            {
                match siralos_cli::interactive::run_lock() {
                    Ok(()) => {
                        println!("siralos.lock written (advisory)");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!(
                            "siralos: {}",
                            siralos_cli::sanitize::sanitize_for_display(
                                &error
                            )
                        );
                        ExitCode::from(1)
                    }
                }
            }
        }
        Ok(Command::Recovery(args)) => {
            // A refusal is reported with its typed code; the exit status and
            // that code are the authority, never the presence of a report file.
            // A successful write names only the two report files, never the
            // stage path.
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run(
                args.stage(),
                args.write(),
                args.json(),
                &mut stdout,
            ) {
                Ok(siralos_cli::recovery::ReportOutcome::Printed) => {
                    ExitCode::SUCCESS
                }
                Ok(siralos_cli::recovery::ReportOutcome::Written) => {
                    println!("siralos: recovery report written");
                    ExitCode::SUCCESS
                }
                Err(failure) => {
                    eprintln!(
                        "siralos: recovery report refused: {} ({})",
                        failure.code(),
                        siralos_cli::sanitize::sanitize_for_display(
                            failure.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryStage(args)) => {
            // The stage root is built outside the repository and published in
            // one rename; a refusal prints only its typed code, and the
            // success report carries digests, fixed provenance notes and
            // sanitized labels only, never a path.
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let repository =
                args.repository().map(std::path::Path::to_path_buf).or_else(
                    || siralos_cli::recovery::find_repository_root(&workspace),
                );
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let source = args.source().map(|source| {
                siralos_cli::recovery::resolve_stage_argument(
                    &workspace, source,
                )
            });
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run_stage(
                &workspace,
                repository.as_deref(),
                args.module(),
                &stage_root,
                source.as_deref(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery stage refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryVerify(args)) => {
            // The known-good artifact is selected, approved, activated, and
            // invoked once by the adapter; the command adds only the stable,
            // path-free summary. No ledger is written (S5 owns that).
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let repository =
                siralos_cli::recovery::find_repository_root(&stage_root);
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run_verify(
                &stage_root,
                repository.as_deref(),
                args.fixture(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery verify refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryBuild(args)) => {
            // The declared recipe runs inside the staged crate source side;
            // the command adds only the stable, path-free summary. No ledger
            // is written and no child Siralos process is started.
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let repository =
                siralos_cli::recovery::find_repository_root(&stage_root);
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run_build(
                &stage_root,
                repository.as_deref(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery build refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryKeep(args)) => {
            // The staged attempt is the authority: keep refuses unless it ended
            // in a complete pass, re-hashes the built artifact, and installs it
            // atomically into the workspace declaration's module path. A refusal
            // prints only its typed code and leaves every target unchanged.
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let repository =
                siralos_cli::recovery::find_repository_root(&stage_root);
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run_keep(
                &stage_root,
                &workspace,
                repository.as_deref(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(siralos_cli::recovery::KeepFailure::Refused(refusal)) => {
                    eprintln!(
                        "siralos: recovery keep refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
                Err(siralos_cli::recovery::KeepFailure::SummaryUnwritten(
                    _,
                )) => {
                    // The bytes were installed; only the presentation failed.
                    // Do not call this a refusal.
                    eprintln!(
                        "siralos: recovery keep installed, but the summary could not be written to the output stream"
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryPreview(args)) => {
            // The preview runs the same read-only Keep probe and prints its
            // path-free facts; it writes nothing, installs nothing, and runs
            // nothing. A stage Keep would refuse is still a successful preview
            // that names the typed refusal code in its eligibility line.
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let repository =
                siralos_cli::recovery::find_repository_root(&stage_root);
            let mut stdout = std::io::stdout();
            match siralos_cli::recovery::run_preview(
                &stage_root,
                &workspace,
                repository.as_deref(),
                args.json(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery preview refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryAttempt(args)) => {
            // The parent validates the stage, writes the plan, spawns this
            // executable as the child, and prints one ledger-derived summary
            // line. A step failure is a failed attempt, not a parent refusal.
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let stage_root = siralos_cli::recovery::resolve_stage_argument(
                &workspace,
                args.stage(),
            );
            let repository =
                siralos_cli::recovery::find_repository_root(&stage_root);
            let mut launcher =
                match siralos_cli::recovery_attempt::ProcessLauncher::current_exe()
                {
                    Ok(launcher) => launcher,
                    Err(refusal) => {
                        eprintln!(
                            "siralos: recovery attempt refused: {} ({})",
                            refusal.code_str(),
                            siralos_cli::sanitize::sanitize_for_display(
                                refusal.detail()
                            )
                        );
                        return ExitCode::from(1);
                    }
                };
            let mut stdout = std::io::stdout();
            if args.detach() {
                return match siralos_cli::recovery_attempt::run_detached_attempt(
                    &stage_root,
                    repository.as_deref(),
                    &mut launcher,
                    &mut stdout,
                ) {
                    Ok(_) => ExitCode::SUCCESS,
                    Err(refusal) => {
                        eprintln!(
                            "siralos: recovery attempt refused: {} ({})",
                            refusal.code_str(),
                            siralos_cli::sanitize::sanitize_for_display(
                                refusal.detail()
                            )
                        );
                        ExitCode::from(1)
                    }
                };
            }
            match siralos_cli::recovery_attempt::run_attempt(
                &stage_root,
                repository.as_deref(),
                &mut launcher,
                &mut stdout,
            ) {
                Ok(summary) => {
                    if summary.complete() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery attempt refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::RecoveryChild(args)) => {
            // The child's whole input is the plan. It prints nothing on
            // success; a recorded step failure exits non-zero, and a refusal
            // prints its typed code and fixed detail only.
            match siralos_cli::recovery_attempt::run_attempt_child(args.plan())
            {
                Ok(outcome) => {
                    if outcome.failure().is_some() {
                        ExitCode::from(1)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(refusal) => {
                    eprintln!(
                        "siralos: recovery child refused: {} ({})",
                        refusal.code_str(),
                        siralos_cli::sanitize::sanitize_for_display(
                            refusal.detail()
                        )
                    );
                    ExitCode::from(1)
                }
            }
        }
        Ok(Command::SelfBuild(args)) => {
            // Builds the host binary into one stage under the trusted state
            // directory and records the candidate; it never installs, renames,
            // or activates the running binary (activation is `self activate`).
            let workspace = env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let repository =
                siralos_cli::recovery::find_repository_root(&workspace);
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let mut stdout = std::io::stdout();
            match siralos_cli::self_build::run(
                &args,
                &workspace,
                repository.as_deref(),
                state_dir.as_deref(),
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            }
        }
        Ok(Command::SelfFailure(args)) => {
            // Reads or clears the durable last-failure record path-free; a
            // clear is idempotent and grants no build or activation authority.
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let mut stdout = std::io::stdout();
            match siralos_cli::self_build::run_failure(
                state_dir.as_deref(),
                args.clear(),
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
        Ok(Command::SelfActivate(args)) => {
            // Activates a successful self-built candidate over the installed
            // executable. The adapter owns the health checks, staging,
            // rename-aside swap, restore, and bounded installation record.
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let installation = args
                .installation()
                .map(std::path::Path::to_path_buf)
                .or_else(|| env::current_exe().ok());
            let (Some(state_dir), Some(installation)) =
                (state_dir, installation)
            else {
                eprintln!(
                    "siralos: self activate unavailable: the installation or trusted state directory could not be resolved"
                );
                return ExitCode::from(1);
            };
            let mut stdout = std::io::stdout();
            match siralos_cli::self_activate::run_activate(
                &args,
                &state_dir,
                &installation,
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            }
        }
        Ok(Command::SelfRollback(args)) => {
            // Restores the recorded rollback image over the installed
            // executable, or over the executable named by --installation.
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let installation = args
                .installation()
                .map(std::path::Path::to_path_buf)
                .or_else(|| env::current_exe().ok());
            let (Some(state_dir), Some(installation)) =
                (state_dir, installation)
            else {
                eprintln!(
                    "siralos: self rollback unavailable: the installation or trusted state directory could not be resolved"
                );
                return ExitCode::from(1);
            };
            let mut stdout = std::io::stdout();
            match siralos_cli::self_activate::run_rollback(
                &state_dir,
                &installation,
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            }
        }
        Ok(Command::SelfInstall(args)) => {
            // Installs or migrates a stable-launcher entry: writes the
            // launcher beside the running binary into the entry (never over
            // the running executable), creates the installation root, journal,
            // and initial image, and collects unreferenced images.
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let entry = args
                .entry()
                .map(std::path::Path::to_path_buf)
                .or_else(|| env::current_exe().ok());
            let launcher =
                siralos_cli::launcher::launcher_binary_beside_current_exe();
            let (Some(state_dir), Some(entry), Some(launcher)) =
                (state_dir, entry, launcher)
            else {
                eprintln!(
                    "siralos: self install unavailable: the entry, launcher, or trusted state directory could not be resolved"
                );
                return ExitCode::from(1);
            };
            let mut stdout = std::io::stdout();
            match siralos_cli::self_install::run_install(
                &args,
                &state_dir,
                &entry,
                &launcher,
                &mut stdout,
            ) {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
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
         \x20   siralos [--help | --version | --stdio]\n\
         \x20   siralos --permissions\n\
         \x20   siralos --desktop\n\
         \x20   siralos --print <prompt> [--json] [--cwd <dir>]\n\
         \x20   siralos lock\n\
         \x20   siralos recovery report --stage <dir> [--write | --json]\n\
         \x20   siralos recovery stage --stage <dir> --module <id> [--source <dir>] [--repository <dir>]\n\
         \x20   siralos recovery verify --stage <dir> [--fixture <path>]\n\
         \x20   siralos recovery build --stage <dir>\n\
         \x20   siralos recovery keep --stage <dir>\n\
         \x20   siralos recovery preview --stage <dir> [--json]\n\
         \x20   siralos recovery attempt --stage <dir> [--detach]\n\
         \x20   siralos self build [--stage <dir>] [--json]\n\
         \x20   siralos self failure [--clear]\n\
         \x20   siralos self install [--entry <path>] [--stage <dir>]\n\
         \x20   siralos self activate [--stage <dir>] [--installation <path>]\n\
         \x20   siralos self rollback [--installation <path>]\n\
         \x20   siralos --child --plan <file>\n\
         \n\
         OPTIONS:\n\
         \x20   -h, --help      Print this usage information\n\
         \x20   -V, --version   Print the version\n\
         \x20       --stdio     Force the stdio frontend even when stdout is a TTY (default is TUI on TTY, stdio silently otherwise; blocking provider rounds freeze the redraw — documented T1 limitation)\n\
         \x20       --permissions\n\
         \x20                   On Windows, open the Workspace Read permissions picker and start a scoped one-run session (also /permissions in the TUI)\n\
         \x20       --desktop\n\
         \x20                   On Windows, choose Read permissions and open the desktop window\n\
         \x20   -p, --print <prompt>\n\
         \x20                   Send one prompt, print the answer, and exit without an interactive frontend\n\
         \x20       --json      With --print, emit one structured record instead of the answer text\n\
         \x20       --cwd <dir> With --print, use <dir> as the workspace root (default: the working directory)\n\
         \x20       lock\n\
         \x20                   On Windows, write the advisory siralos.lock for the current workspace's declared modules and builds and the prebuilt rust_outline plugin\n\
         \x20       --child --plan <file>\n\
         \x20                   Run one recovery attempt child from its plan (the parent's private spawn; the plan is the child's whole input)\n\
         \x20   recovery report\n\
         \x20                   Validate <dir>/recovery-ledger.jsonl and render the recovery report; --write writes report.md and report.json under <dir>, --json prints the JSON rendering, and a malformed ledger is refused with its typed code without writing a report\n\
         \x20   recovery stage\n\
         \x20                   A relative <dir> is resolved against the workspace root; copy the installed module folder named by [modules.<id>].path, copy the --source crate tree its declared build inputs are relative to (required exactly when the module declares a build), and restore the known-good component and module manifest under <dir>, re-render the declaration in the current schema, re-derive a schema version 4 lock, write each side's stage-manifest.json, and print the manifest digests and the declared-input digest; a refusal leaves no stage root\n\
         \x20   recovery build\n\
         \x20                   Read <dir>/known-good's declared build, verify every declared input against <dir>/source, vendor the locked tree offline, build in an owned empty CARGO_HOME with one /build remap, hash the single release wasm artifact, and refuse BUILD_OUTPUT_DRIFT unless it matches the declared digest; the installed module folder is not read, and a failed build leaves its own directories behind so a retry needs a fresh stage\n\
         \x20   recovery keep\n\
         \x20                   Read <dir>'s complete passing ledger, plan, and artifact; re-hash the built artifact, refuse BUILD_OUTPUT_DRIFT on any drift, and install the exact verified component into the module path the workspace declaration names, updating the module manifest, workspace record, and lock atomically; print the module id, artifact digest, and whether the lock now verifies current, and leave every target byte-identical on refusal\n\
         \x20   recovery preview\n\
         \x20                   Run the same read-only Keep checks on <dir> without writing, installing, or running anything, and print the attempt count, the latest attempt result, the generated report body labeled with the attempt it describes, the candidate-side staged manifest digest and the built artifact digest, and Keep eligibility (eligible or its typed refusal code); --json prints the same facts as one path-free JSON record, and a stage Keep would refuse is still a successful preview\n\
         \x20   recovery attempt\n\
         \x20                   Validate <dir>, refuse while another attempt owns the stage marker (RECOVERY_ATTEMPT_PENDING) or clear a stale one once (RECOVERY_ATTEMPT_STALE), compute the next attempt from <dir>/recovery-ledger.jsonl under RECOVERY_NO_NEW_EVIDENCE and RECOVERY_ATTEMPT_LIMIT, write <dir>/attempt-plan.json, and run this executable as --child --plan; with --detach the parent writes the pending marker, spawns the child with null stdio and the allowlisted environment, prints one bounded path-free line with the run id and the report command, and exits immediately while the child enforces its own total wall clock and step bounds, writes the ledger and report, and clears the marker when it ends; without --detach it supervises the child and prints one bounded line naming each step, its code, and the output digest\n\
         \x20   self build\n\
         \x20                   Build the host siralos binary into a stage under the trusted state directory (default .siralos/self/<run-id>/) or under --stage, with a cleared RUSTFLAGS, no inherited CARGO_TARGET_DIR, the pinned toolchain checked, and the locked offline recipe; the workspace stays read-only, a failed build keeps the last 16 KiB of stderr in <stage>/build.log and its typed code in <stage>/self-build.json, and a successful candidate is health-checked but never installed, renamed, or activated; --json prints one bounded JSON record instead of the human line\n\
         \x20   self failure\n\
         \x20                   Print the durable last self-build failure record path-free (step, code, fixed detail, artifact version, sanitized compiler tail) or report that none exists; --clear removes it idempotently so a later session injects no failure context, and a successful self build also clears it\n\
         \x20   self activate\n\
         \x20                   Activate a successful self-build candidate (--stage <dir>; default: the latest successful stage under the trusted state directory) over the installed executable (--installation <path>; default: the running executable): re-hash the candidate against its receipt, health-check it (version, help, and one headless turn), and then either replace a launcher-owned installation by publishing the content-addressed image, health-checking it at its final path, and compare-and-swap replacing the bounded journal (current becomes the candidate, rollback becomes the old current) and deleting unreferenced images while keeping both referenced ones, or, for a legacy entry without a journal, keep the rename-aside swap: stage the candidate beside the installation, write the bounded installation record, rename the installed image aside to a run-tied rollback name, rename the candidate into the absent path, and health-check the installed path; a failed installed health check restores the displaced image; rename-over and deletion of the running image are never used, and the entry of a launcher-owned installation is never replaced\n\
         \x20   self rollback\n\
         \x20                   Restore the recorded rollback image over the installed executable (--installation <path>; default: the running executable): for a launcher-owned installation, health-check the recorded rollback image at its content-addressed path and compare-and-swap replace the journal (current becomes the rollback, rollback is cleared); for a legacy entry, rename the current image aside to a failed name, restore the rollback image, and health-check it; refuse with a typed code when no rollback image exists; the running image is never deleted and a failed rollback health check leaves the current installation\n\
         \x20   self install\n\
         \x20                   Install or migrate a stable-launcher entry (--entry <path>; default: the running executable, which is refused while running): copy the sibling siralos-launcher binary into the entry (never over the running executable), create the installation root, journal, and initial image from an explicit or latest successful build stage candidate, the existing entry bytes, or the running executable, health-check the image at its content-addressed path, and delete unreferenced images while reporting delete failures truthfully\n\
         \x20   recovery verify\n\
         \x20                   Load <dir>/known-good, store the fixture source under <dir> at the fixed stage-relative path, mint an attempt-scoped module approval from the staged declaration, activate the known-good artifact through the existing loader, invoke rust_outline once on the stored fixture, and print the module identity plus the fixture and output digests; a refusal prints its typed code, registers no tool, and writes no ledger\n\
         \n\
         With no arguments, start the interactive terminal session.\n\
         Interactive command: /skill <name> <task> loads one selected skill for the next turn (also accepted by --stdio and --print).\n\
         Interactive command: /new clears the current conversation and starts a new thread (unscoped TUI and --stdio; processed only while idle).\n\
         Interactive command: /self-rebuild (TUI only, while idle) builds Siralos with the same build as `siralos self build`, activates the new build, closes this session, and opens it in the same terminal; a failed build or refused activation reopens the last generation (the Siralos that was running) with the conversation carried over.\n\
         Ordinary unscoped TUI/--stdio sessions resume their active conversation thread at startup; scoped, --permissions, --desktop, --print, headless, evaluation, harness, and health-probe runs never read or save threads.\n\
         \n\
         User state directory: (hidden)"
    );
    ExitCode::SUCCESS
}
