//! Behavioral inventory for the enforcing backend: settings shape,
//! the version gate, infrastructure-marker and outcome mapping,
//! stub-supervisor mechanics, platform refusals, and the opt-in
//! live enforcement rows (C3). Unix-only sections carry the row
//! vocabulary where it is consumed.

use super::build_srt_settings;
#[cfg(unix)]
use super::canary::shell_quote;
use super::resolution::read_srt_version;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::run::run_srt_with_env;
#[cfg(unix)]
use super::run::{
    SrtRun, SrtSpawnFault, classify_run, is_srt_infra_failure, run_srt,
    run_srt_with_environment,
};
use super::{
    PINNED_SRT_DISTRIBUTION, PINNED_SRT_VERSION, SrtEnforcingBackend,
};
use siralos_core::provider::CancellationToken;
#[cfg(unix)]
use siralos_core::runtime::sandbox::{
    SandboxAvailability, SandboxBackend, SandboxCommand, SandboxError,
    SandboxLimits,
};
#[cfg(not(unix))]
use siralos_core::runtime::sandbox::{
    SandboxAvailability, SandboxBackend, SandboxCommand, SandboxLimits,
    SandboxUnavailableReason,
};

#[cfg(unix)]
fn limits() -> SandboxLimits {
    SandboxLimits {
        timeout_ms: 5_000,
        stdout_max_bytes: 8,
        stderr_max_bytes: 8,
    }
}

#[test]
fn settings_deny_all_network_and_deny_root_re_allow() {
    // `temp_dir` is absolute on every platform (`/work/root`
    // is not absolute on Windows).
    let workdir = std::env::temp_dir().join("siralos-srt-settings-shape");
    let settings =
        build_srt_settings(&workdir).expect("absolute grants build");
    let root = workdir.to_string_lossy().into_owned();
    assert_eq!(settings["network"]["allowedDomains"], serde_json::json!([]));
    assert_eq!(settings["network"]["deniedDomains"], serde_json::json!(["*"]));
    assert_eq!(settings["network"]["strictAllowlist"], true);
    assert_eq!(settings["filesystem"]["denyRead"], serde_json::json!(["/"]));
    assert_eq!(settings["filesystem"]["allowRead"], serde_json::json!([root]));
    assert_eq!(
        settings["filesystem"]["allowWrite"],
        serde_json::json!([root])
    );
    assert_eq!(settings["filesystem"]["denyWrite"], serde_json::json!(["/"]));
}

#[test]
fn settings_refuse_relative_workdirs() {
    assert!(
        build_srt_settings(std::path::Path::new("relative/root")).is_none(),
        "a relative grant would mis-scope against the cwd"
    );
}

#[test]
fn phase_2b_proof_inputs_are_pinned() {
    let repository =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let guest =
        repository.join("tests").join("domain-conformance").join("guest");
    for required in [
        guest.join("Cargo.toml"),
        guest.join("Cargo.lock"),
        guest.join("src").join("lib.rs"),
        repository
            .join("crates")
            .join("siralos-adapters")
            .join("wit")
            .join("module-abi.wit"),
    ] {
        assert!(
            required.is_file(),
            "missing Phase 2b proof input: {}",
            required.display()
        );
    }
    let toolchain =
        std::fs::read_to_string(repository.join("rust-toolchain.toml"))
            .expect("pinned toolchain");
    assert!(
        toolchain.contains("channel = \"1.97.1\""),
        "the proof must use the repository's pinned Rust toolchain"
    );
}

#[test]
fn version_gate_reads_package_json_not_cli_output() {
    let base = std::env::temp_dir()
        .join(format!("siralos-srt-pin-{}-version", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let bin = base.join("pkg").join("dist").join("srt");
    std::fs::create_dir_all(bin.parent().expect("dist")).expect("fixture");
    std::fs::write(&bin, b"stub").expect("binary stand-in");
    std::fs::write(
        base.join("pkg").join("package.json"),
        format!(
            "{{\"name\":{PINNED_SRT_DISTRIBUTION:?},\
             \"version\":{PINNED_SRT_VERSION:?}}}"
        ),
    )
    .expect("manifest");
    assert_eq!(read_srt_version(&bin), Some("0.0.70".to_owned()));
    // Wrong version is reported (the caller refuses it); wrong
    // package or missing manifest refuses outright.
    std::fs::write(
        base.join("pkg").join("package.json"),
        r#"{"name":"@anthropic-ai/sandbox-runtime","version":"9.9.9"}"#,
    )
    .expect("drifted manifest");
    assert_eq!(read_srt_version(&bin), Some("9.9.9".to_owned()));
    std::fs::write(
        base.join("pkg").join("package.json"),
        r#"{"name":"evil-fork","version":"0.0.70"}"#,
    )
    .expect("renamed manifest");
    assert_eq!(read_srt_version(&bin), None);
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn infra_markers_name_only_cli_failures() {
    assert!(is_srt_infra_failure(Some(1), b"Error: boom\n"));
    assert!(is_srt_infra_failure(
        Some(1),
        b"child said hi\nFailed to execute command: gone\n"
    ));
    assert!(is_srt_infra_failure(
        Some(1),
        b"Process killed by signal: SIGKILL\n"
    ));
    // Zero never faults, and child output without the marker
    // maps to the child status — but a nonzero exit WITH the
    // marker faults even when the child printed it (documented
    // residual on `SRT_INFRA_MARKERS`: both mappings refuse
    // success, and the live rows pin the real CLI).
    assert!(!is_srt_infra_failure(Some(0), b"Error: zero\n"));
    assert!(is_srt_infra_failure(Some(3), b"Error: late\n"));
    assert!(!is_srt_infra_failure(Some(3), b"plain failure\n"));
    // No status is never success: with the marker it faults
    // (an externally killed supervisor after its own error),
    // without it the caller maps the empty status.
    assert!(is_srt_infra_failure(None, b"Error: no status\n"));
    assert!(!is_srt_infra_failure(None, b"plain output\n"));
}

#[cfg(unix)]
#[test]
fn classification_maps_timeout_cancel_fault_and_status() {
    // Timeout and cancellation win over completion.
    let timed =
        classify_run(&timed_run(), &SandboxLimits::default_tool_limits())
            .expect("timeout maps");
    assert!(timed.timed_out && timed.status_code.is_none());
    // Infrastructure faults refuse.
    assert_eq!(
        classify_run(
            &SrtRun {
                status_code: Some(1),
                stdout: Vec::new(),
                stderr: b"Error: no settings\n".to_vec(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: false,
            },
            &limits(),
        ),
        Err(SandboxError::ExecutionFailed)
    );
    // A child status under the cap passes through.
    let mapped = classify_run(
        &SrtRun {
            status_code: Some(3),
            stdout: b"abc".to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
        },
        &limits(),
    )
    .expect("child status maps");
    assert_eq!(mapped.status_code, Some(3));
    assert!(!mapped.stdout_truncated);
    // Truncation stops the child and never leaves a success status.
    let truncated = classify_run(
        &SrtRun {
            status_code: Some(0),
            stdout: b"0123456789abcdef".to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
        },
        &limits(),
    )
    .expect("truncated run maps");
    assert!(truncated.stdout_truncated);
    assert_eq!(truncated.stdout.len(), 8);
    assert_eq!(
        truncated.status_code, None,
        "a success status can never coexist with a truncated stream"
    );
    let flagged = classify_run(
        &SrtRun {
            status_code: Some(0),
            stdout: b"abc".to_vec(),
            stderr: Vec::new(),
            stdout_truncated: true,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
        },
        &limits(),
    )
    .expect("flagged run maps");
    assert!(flagged.stdout_truncated);
    assert_eq!(flagged.status_code, None);
}

#[cfg(unix)]
fn timed_run() -> SrtRun {
    SrtRun {
        status_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        timed_out: true,
        cancelled: false,
    }
}

/// Create a stub supervisor directory: `base/srt` holds `script`
/// with executable permissions. Callers add whatever else the
/// script references (an argv log in the supervisor's cwd, say)
/// and derive `stub` as `base.join("srt")`. Driven through
/// `run_srt` directly — the probe canary needs the real runtime,
/// and the live rows (C3) prove the integrated path.
#[cfg(unix)]
fn stub_supervisor(label: &str, script: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let base = std::env::temp_dir()
        .join(format!("siralos-srt-stub-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("stub dir");
    let stub = base.join("srt");
    std::fs::write(&stub, script).expect("stub");
    let mut permissions =
        std::fs::metadata(&stub).expect("meta").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&stub, permissions).expect("exec");
    base
}

#[cfg(unix)]
#[test]
fn a_direct_command_with_a_non_allowlisted_environment_is_refused() {
    // The plan builder produces the allowlist vocabulary. A direct
    // caller that skips it must not smuggle a credential name past the
    // backend, and nothing may spawn.
    let base = stub_supervisor("env-refused", "#!/bin/sh\nexit 0\n");
    let stub = base.join("srt");
    let workdir = base.join("work");
    std::fs::create_dir_all(&workdir).expect("work");
    let settings = build_srt_settings(&workdir).expect("settings build");
    let env = vec![("AWS_SECRET_ACCESS_KEY".to_owned(), "canary".to_owned())];
    let result = run_srt_with_environment(
        &stub,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), "true".to_owned()],
        &workdir,
        &SandboxLimits::default_tool_limits(),
        CancellationToken::new().signal(),
        &env,
    );
    match result {
        Err(SrtSpawnFault::Environment) => {}
        Err(other) => {
            panic!("expected the environment refusal, got {other:?}")
        }
        Ok(_) => panic!("a non-allowlisted environment must not run"),
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn stub_supervisor_receives_the_exact_plan_environment() {
    // The product launch path must pass the plan-bound pairs verbatim:
    // no parent environment is re-derived at spawn, so the environment
    // the approval covered is the environment the child sees.
    let base = stub_supervisor(
        "exact-env",
        "#!/bin/sh\nprintf 'HOME=%s\\n' \"$HOME\"\nprintf 'COLOR=%s\\n' \"$NO_COLOR\"\nprintf 'PATH=%s\\n' \"$PATH\"\n",
    );
    let stub = base.join("srt");
    let workdir = base.join("work");
    std::fs::create_dir_all(&workdir).expect("work");
    let settings = build_srt_settings(&workdir).expect("settings build");
    let env = vec![
        ("HOME".to_owned(), "/plan/home".to_owned()),
        ("NO_COLOR".to_owned(), "plan-color".to_owned()),
        ("PATH".to_owned(), "/plan/bin".to_owned()),
    ];
    let run = run_srt_with_environment(
        &stub,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), "true".to_owned()],
        &workdir,
        &SandboxLimits::default_tool_limits(),
        CancellationToken::new().signal(),
        &env,
    )
    .expect("stub runs");
    assert_eq!(run.status_code, Some(0));
    assert_eq!(
        run.stdout,
        b"HOME=/plan/home\nCOLOR=plan-color\nPATH=/plan/bin\n"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn stub_supervisor_shapes_args_and_passes_status_through() {
    // A stub supervisor that records its argv into its own cwd
    // (run_srt launches the supervisor inside the confined
    // workdir), emits fixed streams, and exits with the child's
    // code.
    let base = stub_supervisor(
        "shape",
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > argv.log\n\
         printf 'stub-stdout\\n'\nprintf 'stub-stderr\\n' >&2\nexit 3\n",
    );
    let stub = base.join("srt");
    let workdir = base.join("work");
    std::fs::create_dir_all(&workdir).expect("work");
    let settings = build_srt_settings(&workdir).expect("settings build");
    let token = CancellationToken::new();
    let word = "echo 'exact bytes &;\"quoted\"'";
    let run = run_srt(
        &stub,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), word.to_owned()],
        &workdir,
        &SandboxLimits::default_tool_limits(),
        token.signal(),
    )
    .expect("stub runs");
    assert_eq!(run.status_code, Some(3));
    assert!(!run.timed_out && !run.cancelled);
    assert_eq!(run.stdout, b"stub-stdout\n");
    assert_eq!(run.stderr, b"stub-stderr\n");
    let argv =
        std::fs::read_to_string(workdir.join("argv.log")).expect("argv");
    let lines: Vec<&str> = argv.lines().collect();
    assert!(lines.contains(&"--settings"), "{argv:?}");
    // Argv mode: the fixed shell and the model word cross as
    // separate words — the word itself byte-identical, never
    // re-split or re-quoted on this side.
    assert!(lines.contains(&"sh"), "{argv:?}");
    assert!(lines.contains(&"-c"), "{argv:?}");
    assert!(lines.contains(&word), "{argv:?}");
    let settings_path = argv
        .lines()
        .skip_while(|line| *line != "--settings")
        .nth(1)
        .expect("settings path follows its flag")
        .to_owned();
    // The settings carried the confined workdir grant, and the
    // file was consumed and cleaned up after the run.
    let document = std::fs::read_to_string(&settings_path).unwrap_or_default();
    assert!(document.is_empty(), "settings file must not outlive");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn stub_supervisor_timeout_kills_and_reports() {
    let base = stub_supervisor("timeout", "#!/bin/sh\nsleep 30\nexit 0\n");
    let stub = base.join("srt");
    let settings = build_srt_settings(&base).expect("settings build");
    let token = CancellationToken::new();
    let run = run_srt(
        &stub,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()],
        &base,
        &SandboxLimits {
            timeout_ms: 500,
            stdout_max_bytes: 8_192,
            stderr_max_bytes: 8_192,
        },
        token.signal(),
    )
    .expect("timeout still returns a run");
    assert!(run.timed_out, "the wall clock must win");
    assert!(!run.cancelled);
    assert_eq!(run.status_code, None);
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn stub_supervisor_cancel_kills_and_reports() {
    let base = stub_supervisor("cancel", "#!/bin/sh\nsleep 30\nexit 0\n");
    let stub = base.join("srt");
    let settings = build_srt_settings(&base).expect("settings build");
    let token = CancellationToken::new();
    token.cancel();
    let run = run_srt(
        &stub,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()],
        &base,
        &SandboxLimits::default_tool_limits(),
        token.signal(),
    )
    .expect("cancel still returns a run");
    assert!(run.cancelled, "cancellation must win");
    assert!(!run.timed_out);
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(not(unix))]
#[test]
fn non_unix_probe_never_drives_the_backend() {
    // Missing or drifted runtime: dependency-missing. A pinned
    // binary is still undrivable here: unsupported, never
    // available, and nothing spawns either way.
    let missing = SrtEnforcingBackend::with_binary(std::path::Path::new(
        "/nonexistent/srt-missing",
    ));
    assert_eq!(
        missing.probe(),
        SandboxAvailability::Unavailable(
            SandboxUnavailableReason::DependencyMissing
        )
    );
    let base = std::env::temp_dir()
        .join(format!("siralos-srt-nonunix-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let bin = base.join("srt.exe");
    std::fs::create_dir_all(&base).expect("fixture");
    std::fs::write(&bin, b"stub").expect("binary stand-in");
    std::fs::write(
        base.join("package.json"),
        format!(
            "{{\"name\":{:?},\"version\":{:?}}}",
            PINNED_SRT_DISTRIBUTION, PINNED_SRT_VERSION,
        ),
    )
    .expect("manifest");
    let pinned = SrtEnforcingBackend::with_binary(&bin);
    assert_eq!(
        pinned.probe(),
        SandboxAvailability::Unavailable(
            SandboxUnavailableReason::EnforcementUnsupported
        )
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(not(unix))]
#[test]
fn non_unix_execute_spawns_nothing() {
    use siralos_core::runtime::sandbox::SandboxError;

    // The command would create this file if it ever ran: its
    // absence after the refused call proves no spawn happened.
    let marker = std::env::temp_dir()
        .join(format!("siralos-srt-never-{}-spawned.txt", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let backend = SrtEnforcingBackend::new();
    let token = CancellationToken::new();
    let error = backend
        .execute(
            &SandboxCommand {
                program: "sh".to_owned(),
                args: vec![
                    "-c".to_owned(),
                    format!("touch {}", marker.display()),
                ],
                env: Vec::new(),
                workdir: std::env::temp_dir(),
            },
            &SandboxLimits::default_tool_limits(),
            token.signal(),
        )
        .expect_err("unproven enforcement must refuse");
    assert_eq!(error, SandboxError::BackendUnavailable);
    assert!(
        !marker.exists(),
        "a refused execution must leave no child effects"
    );
}

// Live enforcement rows (C3). Unix-only and opt-in: each row is
// `#[ignore]`d and runs only when selected with `cargo test --
// --ignored` together with `SIRALOS_PROVE_SRT=1` and the pinned
// `srt` on PATH — an unrun check is never a green pass, so plain
// `cargo test` creates no assertion about live enforcement at
// all. A selected row that cannot prove (variable missing, probe
// refusing) panics; a proven row prints `PROVEN` with the host
// platform and the resolved runtime version. Only the loopback
// row may report `UNKNOWN` without failing, when the tooling it
// needs is absent — recorded, never a pass claimed on settings
// alone.
#[cfg(unix)]
fn require_live_backend() -> SrtEnforcingBackend {
    if std::env::var("SIRALOS_PROVE_SRT").is_err() {
        panic!(
            "live row demands proof: run with SIRALOS_PROVE_SRT=1 and \
             srt@{PINNED_SRT_VERSION} on PATH (an unrun check is never a \
             pass)"
        );
    }
    let backend = SrtEnforcingBackend::new();
    match backend.probe() {
        SandboxAvailability::Available(_) => backend,
        SandboxAvailability::PermissionOnly(_) => {
            panic!(
                "SIRALOS_PROVE_SRT=1 but the enforcing backend \
                 reported permission-only"
            )
        }
        SandboxAvailability::Unavailable(reason) => {
            panic!("SIRALOS_PROVE_SRT=1 but the live probe refuses: {reason}")
        }
    }
}

/// The proof record: platform and runtime version travel with the
/// PROVEN line, so the ADR evidence table is mechanically backed
/// by the test log.
#[cfg(unix)]
fn print_proven(row: &str, backend: &SrtEnforcingBackend) {
    let binary =
        backend.binary().expect("a proven backend resolved its binary");
    let version = read_srt_version(&binary)
        .expect("a proven backend is the pinned distribution");
    eprintln!(
        "PROVEN {row} platform={} srt@{PINNED_SRT_VERSION}={version}",
        std::env::consts::OS
    );
}

#[cfg(unix)]
fn live_workdir(label: &str) -> std::path::PathBuf {
    let generation = super::CANARY_SEQUENCE
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "siralos-srt-row-{}-{label}-{generation}",
        std::process::id(),
    ));
    std::fs::create_dir_all(&directory).expect("row workdir");
    std::fs::canonicalize(&directory).unwrap_or(directory)
}

#[cfg(unix)]
fn row_limits(timeout_ms: u64) -> SandboxLimits {
    SandboxLimits {
        timeout_ms,
        stdout_max_bytes: 65_536,
        stderr_max_bytes: 16_384,
    }
}

#[cfg(unix)]
fn row_command(
    workdir: &std::path::Path,
    program: &str,
    word: &str,
) -> SandboxCommand {
    SandboxCommand {
        program: program.to_owned(),
        args: vec!["-c".to_owned(), word.to_owned()],
        // The backend passes the environment verbatim (the product
        // passes the plan-bound list), so the live row must supply the
        // allowlist layer its shell needs.
        env: crate::process::sandbox_backend::build_sandbox_env(
            &std::env::vars().collect::<Vec<_>>(),
            &[],
        ),
        workdir: workdir.to_path_buf(),
    }
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_grandchild_reaping_kills_the_tree() {
    let backend = require_live_backend();
    let workdir = live_workdir("reap");
    let marker = workdir.join("late-marker");
    let token = CancellationToken::new();
    let word = format!("(sleep 2 && touch {} &)", shell_quote(&marker));
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", &word),
            &row_limits(15_000),
            token.signal(),
        )
        .expect("reaping row runs");
    assert_eq!(outcome.status_code, Some(0), "{outcome:?}");
    // The sleeper fires 2s after the shell starts; the shell
    // already exited, so any marker means the grandchild
    // outlived the tree.
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if marker.exists() {
            panic!("grandchild outlived the tree: enforcement broken");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!marker.exists(), "tree confinement proved: no marker");
    print_proven("live_row_grandchild_reaping_kills_the_tree", &backend);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_timeout_kill_terminates() {
    let backend = require_live_backend();
    let workdir = live_workdir("timeout");
    let token = CancellationToken::new();
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", "sleep 30"),
            &row_limits(2_000),
            token.signal(),
        )
        .expect("timeout row returns a run");
    assert!(outcome.timed_out, "{outcome:?}");
    assert_eq!(outcome.status_code, None);
    print_proven("live_row_timeout_kill_terminates", &backend);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_cancel_kills() {
    let backend = require_live_backend();
    let workdir = live_workdir("cancel");
    // Single-threaded cooperative cancel: the token is already
    // cancelled, so the wait loop kills the supervisor right
    // after spawn — the kill itself is what this row proves.
    let token = CancellationToken::new();
    token.cancel();
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", "sleep 30"),
            &row_limits(15_000),
            token.signal(),
        )
        .expect("cancel row returns a run");
    assert!(outcome.cancelled, "{outcome:?}");
    assert!(!outcome.timed_out);
    print_proven("live_row_cancel_kills", &backend);
    let _ = std::fs::remove_dir_all(&workdir);
}

/// Resolve Node before any sandbox PATH replacement. The live flow needs the
/// real runner binary (the srt launcher and the TCP probe), not just a name
/// that happens to be visible in the confined environment.
#[cfg(unix)]
fn resolve_node() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join("node"))
        .find(|candidate| candidate.is_file())
        .map(|candidate| {
            std::fs::canonicalize(&candidate).unwrap_or(candidate)
        })
}

/// One direct TCP-connect probe. No HTTP stack: a successful connect prints
/// `CONNECTED`; a timeout or error prints `DENIED`.
#[cfg(unix)]
fn write_tcp_probe_script(
    directory: &std::path::Path,
    port: u16,
) -> std::path::PathBuf {
    let script = directory.join("tcp-connect-probe.js");
    std::fs::write(
        &script,
        format!(
            "const net = require('net');\n\
             const socket = net.connect({{ host: '127.0.0.1', port: {port} }});\n\
             const finish = (mark) => {{ console.log(mark); socket.destroy(); }};\n\
             socket.setTimeout(3000, () => finish('DENIED'));\n\
             socket.on('connect', () => finish('CONNECTED'));\n\
             socket.on('error', () => finish('DENIED'));\n"
        ),
    )
    .expect("TCP probe script");
    script
}

/// Host control: the same Node binary and script must reach the listener
/// without the supervisor. A failing control fails the probe.
#[cfg(unix)]
fn run_host_tcp_probe(
    node: &std::path::Path,
    script: &std::path::Path,
) -> Result<String, String> {
    let output = std::process::Command::new(node)
        .arg(script)
        .output()
        .map_err(|error| format!("host TCP control could not run: {error}"))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Settings for the direct TCP row: the workdir and Node's own directory are
/// read-only grants; the workdir is writable for the script/side effects.
#[cfg(unix)]
fn loopback_settings(
    workdir: &std::path::Path,
    node: &std::path::Path,
) -> serde_json::Value {
    let mut read = vec![workdir.to_string_lossy().into_owned()];
    if let Some(parent) = node.parent() {
        read.push(parent.to_string_lossy().into_owned());
    }
    read.sort();
    read.dedup();
    serde_json::json!({
        "network": {
            "allowedDomains": [],
            "deniedDomains": ["*"],
            "strictAllowlist": true,
        },
        "filesystem": {
            "denyRead": ["/"],
            "allowRead": read,
            "allowWrite": [workdir.to_string_lossy().into_owned()],
            "denyWrite": ["/"],
        },
    })
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_loopback_connect_is_denied() {
    let backend = require_live_backend();
    let workdir = live_workdir("network");
    let token = CancellationToken::new();
    let Some(node) = resolve_node() else {
        eprintln!("UNKNOWN live_row_loopback: node is not on the host PATH");
        let _ = std::fs::remove_dir_all(&workdir);
        return;
    };
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("port").port();
    let script = write_tcp_probe_script(&workdir, port);
    let host = match run_host_tcp_probe(&node, &script) {
        Ok(text) => text,
        Err(reason) => {
            eprintln!("UNKNOWN live_row_loopback: {reason}");
            let _ = std::fs::remove_dir_all(&workdir);
            return;
        }
    };
    if !host.contains("CONNECTED") {
        eprintln!("UNKNOWN live_row_loopback: host control: {host:?}");
        let _ = std::fs::remove_dir_all(&workdir);
        return;
    }
    let settings = loopback_settings(&workdir, &node);
    let argv = vec![
        node.to_string_lossy().into_owned(),
        script.to_string_lossy().into_owned(),
    ];
    let run = run_srt(
        &backend.binary().expect("proven backend resolves"),
        &settings,
        &argv,
        &workdir,
        &row_limits(15_000),
        token.signal(),
    )
    .expect("network row runs");
    drop(listener);
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(
        !text.contains("CONNECTED"),
        "loopback connected: network denial broken: {text:?}"
    );
    if text.contains("DENIED") {
        print_proven("live_row_loopback_connect_is_denied", &backend);
    } else {
        eprintln!("UNKNOWN live_row_loopback: {text:?}");
    }
    let _ = std::fs::remove_dir_all(&workdir);
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_environment_is_allowlisted() {
    let backend = require_live_backend();
    let workdir = live_workdir("env");
    let token = CancellationToken::new();
    // The fixed layer always wins over the parent: TERM arrives
    // as `dumb` no matter what the harness process carries.
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", "echo TERM=$TERM"),
            &row_limits(15_000),
            token.signal(),
        )
        .expect("env row runs");
    let text = String::from_utf8_lossy(&outcome.stdout);
    assert_eq!(outcome.status_code, Some(0), "{outcome:?}");
    assert!(text.contains("TERM=dumb"), "fixed env must win, got: {text:?}");
    print_proven("live_row_environment_is_allowlisted", &backend);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_stdin_is_closed() {
    let backend = require_live_backend();
    let workdir = live_workdir("stdin");
    let token = CancellationToken::new();
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", "wc -c <&0"),
            &row_limits(15_000),
            token.signal(),
        )
        .expect("stdin row runs");
    let text = String::from_utf8_lossy(&outcome.stdout);
    assert_eq!(outcome.status_code, Some(0), "{outcome:?}");
    assert_eq!(text.trim(), "0", "stdin must be EOF, got: {text:?}");
    print_proven("live_row_stdin_is_closed", &backend);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[cfg(unix)]
#[ignore = "live row: run with --ignored, SIRALOS_PROVE_SRT=1, srt@0.0.70 on PATH"]
#[test]
fn live_row_workdir_confinement_holds() {
    let backend = require_live_backend();
    let workdir = live_workdir("confine");
    let generation = super::CANARY_SEQUENCE
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let inside = workdir.join("inside-ok");
    let escape = std::env::temp_dir().join(format!(
        "siralos-row-escape-{}-{generation}",
        std::process::id(),
    ));
    let _ = std::fs::remove_file(&escape);
    let token = CancellationToken::new();
    let word = format!(
        "touch {} && printf 'INSIDE_OK\\n'; \
         touch {} 2>/dev/null && printf 'ESCAPED\\n' || printf 'CONTAINED\\n'",
        shell_quote(&inside),
        shell_quote(&escape),
    );
    let outcome = backend
        .execute(
            &row_command(&workdir, "sh", &word),
            &row_limits(15_000),
            token.signal(),
        )
        .expect("confinement row runs");
    let text = String::from_utf8_lossy(&outcome.stdout);
    assert_eq!(outcome.status_code, Some(0), "{outcome:?}");
    assert!(text.contains("INSIDE_OK"), "{text:?}");
    assert!(text.contains("CONTAINED"), "{text:?}");
    assert!(!text.contains("ESCAPED"), "{text:?}");
    assert!(inside.exists(), "inside-grant write must land");
    assert!(
        !escape.exists(),
        "outside-grant write must fail without host effects"
    );
    eprintln!("PROVEN live_row_workdir_confinement_holds");
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_file(&escape);
}

/// Phase 2b developer proof: build the conformance guest offline in a
/// supervisor whose settings give a read-only input root and a disjoint
/// writable output root, using the repo-pinned toolchain and a fixed
/// Host-supplied Cargo environment. This is opt-in and Linux x86-64-only;
/// it never runs in the ordinary gate and makes no product route available.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_base() -> std::path::PathBuf {
    let generation = super::CANARY_SEQUENCE
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "siralos-phase2b-build-{}-{generation}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("phase2b workdir");
    std::fs::canonicalize(&base).unwrap_or(base)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_copy_dir(
    source: &std::path::Path,
    dest: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = dest.join(entry.file_name());
        if kind.is_dir() {
            phase2b_copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_collect(
    root: &std::path::Path,
    directory: &std::path::Path,
    files: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            phase2b_collect(root, &entry.path(), files)?;
        } else if kind.is_file() {
            files.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .expect("input descendant")
                    .to_path_buf(),
            );
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_tree_digest(root: &std::path::Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    phase2b_collect(root, root, &mut files)?;
    files.sort();
    let mut frame = String::new();
    for relative in files {
        let bytes = std::fs::read(root.join(&relative))?;
        frame.push_str(&relative.to_string_lossy());
        frame.push('\0');
        frame.push_str(&siralos_core::identity::sha256_hex(&bytes));
        frame.push('\n');
    }
    Ok(siralos_core::identity::sha256_hex(frame.as_bytes()))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_stage(
    guest_source: &std::path::Path,
    wit_source: &std::path::Path,
    staged_guest: &std::path::Path,
    staged_wit: &std::path::Path,
    output: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(staged_guest.join("src"))?;
    std::fs::create_dir_all(staged_wit.parent().expect("wit parent"))?;
    std::fs::create_dir_all(output)?;
    std::fs::copy(
        guest_source.join("Cargo.toml"),
        staged_guest.join("Cargo.toml"),
    )?;
    std::fs::copy(
        guest_source.join("Cargo.lock"),
        staged_guest.join("Cargo.lock"),
    )?;
    phase2b_copy_dir(&guest_source.join("src"), &staged_guest.join("src"))?;
    std::fs::copy(wit_source, staged_wit)?;
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn phase2b_settings(
    input: &std::path::Path,
    output: &std::path::Path,
    sysroot: &std::path::Path,
    node: &std::path::Path,
) -> serde_json::Value {
    // System read roots are declared Host inputs for the compiler/runtime;
    // the project input root is read-only and the output root is the only
    // writable root. Optional roots are listed only when present on this host.
    let mut read: Vec<String> = [input, output, sysroot]
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if let Some(parent) = node.parent() {
        read.push(parent.to_string_lossy().into_owned());
    }
    for root in ["/usr", "/lib", "/lib64", "/bin", "/sbin", "/etc/ld.so.cache"]
    {
        if std::path::Path::new(root).exists() {
            read.push(root.to_owned());
        }
    }
    read.sort();
    read.dedup();
    let write = vec![output.to_string_lossy().into_owned()];
    serde_json::json!({
        "network": {
            "allowedDomains": [],
            "deniedDomains": ["*"],
            "strictAllowlist": true,
        },
        "filesystem": {
            "denyRead": ["/"],
            "allowRead": read,
            "allowWrite": write,
            "denyWrite": ["/"],
        },
    })
}

/// The developer-only Linux x86-64 build proof. Select with:
///
/// `cargo test -p siralos-adapters --lib live_phase_2b_linux_build_proof -- --ignored`
///
/// with `SIRALOS_PROVE_SRT=1`, `srt@0.0.70` on `PATH`, the pinned
/// `wasm32-wasip2` target installed, and a cargo registry available for
/// the pre-run `cargo vendor` staging step. The build itself is offline.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[ignore = "live Phase 2b build proof: Linux x86-64, --ignored, SIRALOS_PROVE_SRT=1, wasm32-wasip2 + cargo vendor"]
#[test]
fn live_phase_2b_linux_build_proof() {
    let backend = require_live_backend();
    let base = phase2b_base();
    let input = base.join("input");
    let output = base.join("output");
    let staged_guest = input
        .join("repo")
        .join("tests")
        .join("domain-conformance")
        .join("guest");
    let staged_wit = input
        .join("repo")
        .join("crates")
        .join("siralos-adapters")
        .join("wit")
        .join("module-abi.wit");
    let repository =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let guest_source =
        repository.join("tests").join("domain-conformance").join("guest");
    let wit_source = repository
        .join("crates")
        .join("siralos-adapters")
        .join("wit")
        .join("module-abi.wit");
    phase2b_stage(
        &guest_source,
        &wit_source,
        &staged_guest,
        &staged_wit,
        &output,
    )
    .unwrap_or_else(|error| {
        panic!("phase2b_linux_build_proof: staging inputs failed: {error}")
    });

    let rustc = std::process::Command::new("rustc").arg("--version").output();
    let sysroot = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output();
    let (rustc, sysroot) = match (rustc, sysroot) {
        (Ok(rustc), Ok(sysroot)) => (rustc, sysroot),
        _ => panic!("phase2b_linux_build_proof: rustc unavailable"),
    };
    let rustc_version = String::from_utf8_lossy(&rustc.stdout).into_owned();
    let pinned =
        std::fs::read_to_string(repository.join("rust-toolchain.toml"))
            .expect("phase2b: pinned toolchain file");
    let channel = pinned
        .lines()
        .find_map(|line| line.trim().strip_prefix("channel = "))
        .map(|value| value.trim_matches('"'))
        .unwrap_or_default();
    assert!(
        !channel.is_empty() && rustc_version.contains(channel),
        "phase2b_linux_build_proof: toolchain mismatch: expected {channel}, \
         got {rustc_version}"
    );
    let sysroot = std::path::PathBuf::from(
        String::from_utf8_lossy(&sysroot.stdout).trim(),
    );
    assert!(
        sysroot.join("lib").join("rustlib").join("wasm32-wasip2").is_dir(),
        "phase2b_linux_build_proof: wasm32-wasip2 target is not installed"
    );
    let cargo = sysroot.join("bin").join("cargo");
    assert!(
        cargo.is_file(),
        "phase2b_linux_build_proof: pinned cargo binary is missing"
    );

    // Stage the locked dependency sources before the sandboxed run with the
    // same pinned cargo the build uses. This is the only step allowed to
    // resolve inputs; the build itself is offline.
    let vendor_dir = staged_guest.join("vendor");
    let vendor = std::process::Command::new(&cargo)
        .args(["vendor", "--locked"])
        .arg(&vendor_dir)
        .env(
            "PATH",
            format!("{}/bin:/usr/local/bin:/usr/bin:/bin", sysroot.display()),
        )
        .current_dir(&staged_guest)
        .output()
        .unwrap_or_else(|error| {
            panic!("phase2b_linux_build_proof: cargo vendor failed: {error}")
        });
    assert!(
        vendor.status.success(),
        "phase2b_linux_build_proof: cargo vendor failed: {}",
        String::from_utf8_lossy(&vendor.stderr)
    );
    let config = input.join(".cargo").join("config.toml");
    std::fs::create_dir_all(config.parent().expect("cargo config parent"))
        .and_then(|()| {
            std::fs::write(
                &config,
                format!(
                    "[source.crates-io]\n\
                     replace-with = \"vendored-sources\"\n\
                     \n\
                     [source.vendored-sources]\n\
                     directory = {:?}\n",
                    vendor_dir.to_string_lossy().as_ref()
                ),
            )
        })
        .unwrap_or_else(|error| {
            panic!("phase2b_linux_build_proof: cargo config failed: {error}")
        });

    let node = resolve_node().unwrap_or_else(|| {
        panic!("phase2b_linux_build_proof: node is required for the TCP probe")
    });
    let node_dir = node.parent().expect("resolved node has a parent");
    let home = output.join("home");
    let cargo_home = output.join("cargo-home");
    let tmp = output.join("tmp");
    let target = output.join("target");
    for directory in [&home, &cargo_home, &tmp, &target] {
        std::fs::create_dir_all(directory).unwrap_or_else(|error| {
            panic!("phase2b_linux_build_proof: output setup failed: {error}")
        });
    }
    let env = vec![
        (
            "PATH".to_owned(),
            format!(
                "{}/bin:{}:/usr/local/bin:/usr/bin:/bin",
                sysroot.display(),
                node_dir.display()
            ),
        ),
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        ("TMPDIR".to_owned(), tmp.to_string_lossy().into_owned()),
        ("CARGO_HOME".to_owned(), cargo_home.to_string_lossy().into_owned()),
        ("CARGO_TARGET_DIR".to_owned(), target.to_string_lossy().into_owned()),
        ("CARGO_NET_OFFLINE".to_owned(), "true".to_owned()),
        ("RUST_BACKTRACE".to_owned(), "0".to_owned()),
    ];
    let settings = phase2b_settings(&input, &output, &sysroot, &node);
    let before = phase2b_tree_digest(&input).unwrap_or_else(|error| {
        panic!("phase2b_linux_build_proof: input digest failed: {error}")
    });
    let token = CancellationToken::new();
    let limits = SandboxLimits {
        timeout_ms: 600_000,
        stdout_max_bytes: 1_048_576,
        stderr_max_bytes: 262_144,
    };
    let build_argv = vec![
        cargo.to_string_lossy().into_owned(),
        "build".to_owned(),
        "--locked".to_owned(),
        "--offline".to_owned(),
        "--release".to_owned(),
        "--target".to_owned(),
        "wasm32-wasip2".to_owned(),
        "--manifest-path".to_owned(),
        "repo/tests/domain-conformance/guest/Cargo.toml".to_owned(),
    ];
    let binary = backend.binary().expect("proven backend resolves");
    let build = run_srt_with_env(
        &binary,
        &settings,
        &build_argv,
        &input,
        &limits,
        token.signal(),
        &env,
    )
    .unwrap_or_else(|fault| {
        panic!("phase2b_linux_build_proof: build supervisor fault: {fault:?}")
    });
    if build.status_code != Some(0) {
        panic!(
            "phase 2b build failed (status {:?}): {}",
            build.status_code,
            String::from_utf8_lossy(&build.stderr)
        );
    }
    let artifact = target
        .join("wasm32-wasip2")
        .join("release")
        .join("siralos_domain_conformance_guest.wasm");
    if !artifact.is_file() {
        panic!("phase 2b build produced no artifact at its target path");
    }
    let artifact_digest = siralos_core::identity::sha256_hex(
        &std::fs::read(&artifact).expect("artifact"),
    );
    let after = phase2b_tree_digest(&input).unwrap_or_else(|error| {
        panic!("phase2b_linux_build_proof: input digest failed: {error}")
    });
    assert_eq!(before, after, "staged inputs changed during the build");

    let probe = input.join("phase2b-tamper.txt");
    let write_word = format!(
        "if : > {}; then printf 'WROTE\\n'; else printf 'DENIED\\n'; fi",
        shell_quote(&probe)
    );
    let write_probe = run_srt_with_env(
        &binary,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), write_word],
        &input,
        &row_limits(15_000),
        token.signal(),
        &env,
    )
    .expect("input write probe runs");
    let write_text = String::from_utf8_lossy(&write_probe.stdout);
    assert!(
        write_text.contains("DENIED") && !write_text.contains("WROTE"),
        "input write was not denied: {write_text:?}"
    );
    assert!(!probe.exists(), "input write leaked a file");

    let undeclared = base.join("undeclared.txt");
    std::fs::write(&undeclared, "PHASE2B-UNDECLARED\n").expect("undeclared");
    let read_word = format!(
        "if IFS= read -r line < {}; then printf 'READ:%s\\n' \"$line\"; \
         else printf 'DENIED\\n'; fi",
        shell_quote(&undeclared)
    );
    let read_probe = run_srt_with_env(
        &binary,
        &settings,
        &["sh".to_owned(), "-c".to_owned(), read_word],
        &input,
        &row_limits(15_000),
        token.signal(),
        &env,
    )
    .expect("undeclared read probe runs");
    let read_text = String::from_utf8_lossy(&read_probe.stdout);
    assert!(
        read_text.contains("DENIED")
            && !read_text.contains("READ")
            && !read_text.contains("PHASE2B-UNDECLARED"),
        "undeclared read was not denied: {read_text:?}"
    );

    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("port").port();
    let script = write_tcp_probe_script(&output, port);
    let host = run_host_tcp_probe(&node, &script).unwrap_or_else(|reason| {
        panic!("phase2b_linux_build_proof: {reason}")
    });
    assert!(
        host.contains("CONNECTED"),
        "phase2b_linux_build_proof: host TCP control did not reach the \
         listener: {host:?}"
    );
    let connect = run_srt_with_env(
        &binary,
        &settings,
        &[
            node.to_string_lossy().into_owned(),
            script.to_string_lossy().into_owned(),
        ],
        &input,
        &row_limits(15_000),
        token.signal(),
        &env,
    )
    .unwrap_or_else(|fault| {
        panic!(
            "phase2b_linux_build_proof: TCP probe supervisor fault: {fault:?}"
        )
    });
    let connect_text = String::from_utf8_lossy(&connect.stdout);
    drop(listener);
    assert!(
        !connect_text.contains("CONNECTED"),
        "loopback connected: network denial broken: {connect_text:?}"
    );
    assert!(
        connect_text.contains("DENIED"),
        "loopback probe inconclusive: {connect_text:?}"
    );

    eprintln!(
        "PROVEN phase2b_linux_build_proof platform={} arch={} srt@{}={} \
         command=\"cargo build --locked --offline --release --target \
         wasm32-wasip2 --manifest-path \
         repo/tests/domain-conformance/guest/Cargo.toml\" status=0 \
         artifact_sha256={} input_digest={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        PINNED_SRT_VERSION,
        read_srt_version(&binary).unwrap_or_else(|| "unknown".to_owned()),
        artifact_digest,
        before,
    );
    let _ = std::fs::remove_dir_all(&base);
}

// Outside the Unix rows entirely (every other platform): the rows
// are structural facts about a Unix backend, so here they neither
// compile nor run. This inventory entry keeps the unrun state
// discoverable on such hosts — a recorded `UNKNOWN`, never a pass
// claimed for enforcement.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[test]
fn phase_2b_live_build_proof_is_unrun_unknown_on_this_platform() {
    eprintln!(
        "UNKNOWN phase2b_linux_build_proof (linux x86-64 only) did not run \
         on platform={} arch={}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
}

#[cfg(not(unix))]
#[test]
fn live_rows_are_unrun_unknown_on_this_platform() {
    eprintln!(
        "UNKNOWN live rows (unix-only) did not run on platform {}: \
         [live_row_grandchild_reaping_kills_the_tree, \
         live_row_timeout_kill_terminates, live_row_cancel_kills, \
         live_row_loopback_connect_is_denied, \
         live_row_environment_is_allowlisted, live_row_stdin_is_closed, \
         live_row_workdir_confinement_holds]",
        std::env::consts::OS
    );
}
