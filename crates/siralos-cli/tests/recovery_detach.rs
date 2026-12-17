//! End-to-end detached recovery attempt over the built CLI binary.
//!
//! The parent must return after spawning the child; the child runs the real
//! attempt protocol, writes the ledger and report, and clears the pending
//! marker, and `recovery report` remains the progress reader.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use siralos_adapters::lockfile::render_workspace_lock;
use siralos_adapters::module::RUST_OUTLINE_ABI;
#[cfg(windows)]
use siralos_adapters::recovery::ledger::StageLedger;
use siralos_adapters::recovery::pending::pending_marker_path;
use siralos_adapters::recovery::stage::{StageRequest, stage};
use siralos_core::composition::lock::{
    LockBuildIdentity, LockHostIdentity, LockModuleIdentity, LockRenderer,
    create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::report::scan_unsafe_reference;

const MODULE_ID: &str = "rust-outline";
const MODULE_PATH: &str = "plugins/rust-outline";
const COMPONENT_FILE: &str = "rust-outline.component.wasm";

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir().join(format!(
        "siralos-cli-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("scratch base");
    base
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("fixture parent");
    }
    fs::write(path, bytes).expect("fixture file");
}

/// One synthetic published stage with a declared build, matching the CLI
/// unit-test fixture.
fn staged_outline(label: &str) -> (PathBuf, PathBuf) {
    let base = scratch(label);
    let workspace = base.join("ws");
    let source = base.join("crate");
    let stages = base.join("stages");
    fs::create_dir_all(&stages).expect("stage parent");
    write_file(&source.join("Cargo.toml"), b"[package]\nname = \"demo\"\n");
    write_file(&source.join("src/lib.rs"), b"pub fn answer() -> u32 { 42 }\n");
    let component = b"synthetic outline component".to_vec();
    let component_digest = sha256_hex(&component);
    write_file(&workspace.join(MODULE_PATH).join(COMPONENT_FILE), &component);
    write_file(
        &workspace.join(MODULE_PATH).join("module-manifest.toml"),
        format!(
            "id = \"{MODULE_ID}\"\ndigest = \"{component_digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
        )
        .as_bytes(),
    );
    let mut declaration = format!(
        "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{component_digest}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
    );
    for path in ["Cargo.toml", "src/lib.rs"] {
        let digest = sha256_hex(&fs::read(source.join(path)).expect("input"));
        declaration.push_str(&format!(
            "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
        ));
    }
    declaration.push_str(&format!(
        "]\noutput = {{ path = \"{MODULE_PATH}/outline.wasm\", digest = \"sha256:{}\" }}\n",
        "e".repeat(64)
    ));
    write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
    let identity = LockBuildIdentity {
        module_id: MODULE_ID.to_owned(),
        recipe: "cargo-vendored/1".to_owned(),
        toolchain: "1.97.1".to_owned(),
        target: "wasm32-wasip2".to_owned(),
        inputs: ["Cargo.toml", "src/lib.rs"]
            .into_iter()
            .map(|path| siralos_core::composition::lock::LockBuildInput {
                path: path.to_owned(),
                digest: sha256_hex(
                    &fs::read(source.join(path)).expect("input"),
                ),
            })
            .collect(),
        output_path: format!("{MODULE_PATH}/outline.wasm"),
        output_digest: "e".repeat(64),
    };
    let lock = create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: component_digest,
        }],
        &[identity],
        &LockHostIdentity {
            host_version: "0.0.0".to_owned(),
            renderer: Some(LockRenderer::Tui),
            layout_digest: None,
            guidance_digest: None,
        },
    )
    .expect("fixture lock");
    write_file(
        &workspace.join("siralos.lock"),
        render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
    );
    let stage_root = stages.join("s5");
    stage(
        &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
            .with_source(&source),
    )
    .expect("the synthetic stage publishes");
    (base, stage_root)
}

/// A console-free invocation of the built CLI for this test host.
fn cli(binary: &str) -> Command {
    let mut command = Command::new(binary);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// The four tracked inputs of the in-tree example and their digests.
#[cfg(windows)]
const EXAMPLE_INPUTS: [(&str, &str); 4] = [
    (
        "Cargo.toml",
        "e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991",
    ),
    (
        "Cargo.lock",
        "50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3",
    ),
    (
        "src/lib.rs",
        "771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062",
    ),
    (
        "wit/rust-source-outline.wit",
        "a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9",
    ),
];
#[cfg(windows)]
const EXAMPLE_COMPONENT_DIGEST: &str =
    "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce";
#[cfg(windows)]
const EXAMPLE_OUTPUT_DIGEST: &str =
    "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7";

/// Stage the real example crate and the in-tree known-good component.
///
/// The source root is a fresh copy of the four tracked build inputs, never
/// the example tree itself: the tree carries a target directory that is
/// not a declared input. The caller owns the returned stage under the
/// system temporary directory.
#[cfg(windows)]
fn real_stage(label: &str, portable_tests: bool) -> PathBuf {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/rust-source-outline");
    let base = scratch(&format!("real-{label}"));
    let workspace = base.join("ws");
    let source = base.join("crate");
    let stages = base.join("stages");
    fs::create_dir_all(&stages).expect("stage parent");
    for (path, expected) in EXAMPLE_INPUTS {
        let bytes = fs::read(example.join(path)).expect("tracked input");
        assert_eq!(sha256_hex(&bytes), expected, "{path}");
        write_file(&source.join(path), &bytes);
    }
    if portable_tests {
        // The tracked example's own test suite reads a repository path at
        // compile time (`include_str!`), which a staged copy cannot
        // resolve. The candidate below carries that one local edit: the
        // test's fixture becomes an inline module list, so the release
        // bytes are untouched (the edited code is `#[cfg(test)]`) while
        // the candidate's tests are portable. The build step proves the
        // release artifact is still the recorded one.
        let path = source.join("src/lib.rs");
        let text = fs::read_to_string(&path).expect("tracked source");
        let modules = [
            "composition",
            "context",
            "determinism",
            "doctor",
            "evaluation",
            "evolution",
            "executor",
            "identifier",
            "identity",
            "instructions",
            "js_string",
            "knowledge",
            "language",
            "module",
            "planning",
            "projection",
            "provider",
            "reference",
            "research",
            "runtime",
            "security",
            "skills",
            "task",
            "tool",
            "ui",
            "version",
            "workspace",
        ];
        let fixture = modules
            .iter()
            .map(|name| format!("pub mod {name};"))
            .collect::<Vec<_>>()
            .join("\\n");
        let portable = text.replace(
            "include_str!(\"../../../crates/siralos-core/src/lib.rs\")",
            &format!("\"{fixture}\""),
        );
        assert_ne!(portable, text, "the portable edit applies");
        fs::write(&path, portable).expect("portable candidate source");
    }
    let component = fs::read(example.join(
        "target/wasm32-wasip2/release/siralos_rust_source_outline.wasm",
    ))
    .expect("the in-tree example artifact");
    assert_eq!(sha256_hex(&component), EXAMPLE_COMPONENT_DIGEST);
    write_file(&workspace.join(MODULE_PATH).join(COMPONENT_FILE), &component);
    write_file(
        &workspace.join(MODULE_PATH).join("module-manifest.toml"),
        format!(
            "id = \"{MODULE_ID}\"\ndigest = \"{EXAMPLE_COMPONENT_DIGEST}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
        )
        .as_bytes(),
    );
    let mut declaration = format!(
        "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{EXAMPLE_COMPONENT_DIGEST}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
    );
    for (path, _) in EXAMPLE_INPUTS {
        let digest = sha256_hex(&fs::read(source.join(path)).expect("input"));
        declaration.push_str(&format!(
            "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
        ));
    }
    declaration.push_str(&format!(
        "]\noutput = {{ path = \"{MODULE_PATH}/outline.wasm\", digest = \"sha256:{EXAMPLE_OUTPUT_DIGEST}\" }}\n"
    ));
    write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
    let identity = LockBuildIdentity {
        module_id: MODULE_ID.to_owned(),
        recipe: "cargo-vendored/1".to_owned(),
        toolchain: "1.97.1".to_owned(),
        target: "wasm32-wasip2".to_owned(),
        inputs: EXAMPLE_INPUTS
            .into_iter()
            .map(|(path, _)| siralos_core::composition::lock::LockBuildInput {
                path: path.to_owned(),
                digest: sha256_hex(
                    &fs::read(source.join(path)).expect("input"),
                ),
            })
            .collect(),
        output_path: format!("{MODULE_PATH}/outline.wasm"),
        output_digest: EXAMPLE_OUTPUT_DIGEST.to_owned(),
    };
    let lock = create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: EXAMPLE_COMPONENT_DIGEST.to_owned(),
        }],
        &[identity],
        &LockHostIdentity {
            host_version: "0.0.0".to_owned(),
            renderer: Some(LockRenderer::Tui),
            layout_digest: None,
            guidance_digest: None,
        },
    )
    .expect("fixture lock");
    write_file(
        &workspace.join("siralos.lock"),
        render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
    );
    let stage_root = stages.join("s5");
    stage(
        &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
            .with_source(&source),
    )
    .expect("the real example stages");
    stage_root
}

/// The real example stage proves the detached parent returns before the
/// child's build/test work finishes and that the child then completes all
/// four steps. It needs the local registry cache, wasm32-wasip2, and the
/// in-tree example artifact, so it is explicit like the other real tests.
#[cfg(windows)]
#[test]
#[ignore = "needs the local registry cache, wasm32-wasip2, and the in-tree example artifact; run with --ignored"]
fn a_detached_real_attempt_returns_while_the_child_runs_and_completes_four_steps()
 {
    let stage = real_stage("detach", true);
    let base = stage
        .parent()
        .and_then(Path::parent)
        .expect("real stage base")
        .to_path_buf();
    let binary = env!("CARGO_BIN_EXE_siralos");
    let stdout_path = base.join("detach-real.stdout");
    let stdout_file =
        fs::File::create(&stdout_path).expect("parent stdout file");
    let stderr_path = base.join("detach-real.stderr");
    let stderr_file =
        fs::File::create(&stderr_path).expect("parent stderr file");
    let mut spawned = cli(binary)
        .args([
            "recovery",
            "attempt",
            "--stage",
            stage.to_str().expect("stage path is UTF-8"),
            "--detach",
        ])
        .current_dir(&base)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("the real detach parent runs");
    let status = spawned.wait().expect("the real parent exits");
    let stdout =
        fs::read_to_string(&stdout_path).expect("parent stdout is written");
    let stderr =
        fs::read_to_string(&stderr_path).expect("parent stderr is readable");
    assert!(
        status.success(),
        "the real parent exits 0: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout.lines().count(), 1, "one bounded line: {stdout}");
    assert!(stdout.contains("detached: run "), "{stdout}");
    assert!(
        stdout.contains("siralos recovery report --stage <dir>"),
        "{stdout}"
    );
    assert!(stdout.len() <= 512, "{stdout}");
    assert!(scan_unsafe_reference(&stdout).is_none(), "{stdout}");
    assert!(
        !stdout.contains(stage.to_string_lossy().as_ref()),
        "the parent line is path-free: {stdout}"
    );
    assert!(
        pending_marker_path(&stage).exists(),
        "the child still owns the stage when the parent exits"
    );
    assert!(
        !stage.join("report.md").exists(),
        "the real child has not finished when the parent exits"
    );
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let ledger = stage.join("recovery-ledger.jsonl");
        if !pending_marker_path(&stage).exists()
            && ledger.exists()
            && stage.join("report.md").exists()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the real detached child completes within its budget"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let ledger = StageLedger::at(&stage).read().expect("real ledger");
    assert_eq!(ledger.attempts(), 1);
    let record = &ledger.records()[0];
    assert!(record.is_complete_pass());
    assert_eq!(
        record.observations().len(),
        4,
        "one observation for every real step"
    );
    let markdown =
        fs::read_to_string(stage.join("report.md")).expect("report");
    for step in ["verify", "build", "test", "launch"] {
        assert!(
            markdown.contains(&format!("| {step} | passed | - |")),
            "{step} missing from report: {markdown}"
        );
    }
    let progress = cli(binary)
        .args([
            "recovery",
            "report",
            "--stage",
            stage.to_str().expect("stage path is UTF-8"),
        ])
        .current_dir(&base)
        .output()
        .expect("the report command runs");
    assert!(
        progress.status.success(),
        "the report reads the finished real ledger: {}",
        String::from_utf8_lossy(&progress.stderr)
    );
    let progress_text = String::from_utf8_lossy(&progress.stdout);
    for step in ["verify", "build", "test", "launch"] {
        assert!(progress_text.contains(step), "{progress_text}");
    }
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_detached_binary_attempt_returns_a_run_line_and_its_child_leaves_the_report()
 {
    let (base, stage) = staged_outline("detach-e2e");
    let binary = env!("CARGO_BIN_EXE_siralos");
    let stdout_path = base.join("detach.stdout");
    let stderr_path = base.join("detach.stderr");
    let stdout_file =
        fs::File::create(&stdout_path).expect("parent stdout file");
    let stderr_file =
        fs::File::create(&stderr_path).expect("parent stderr file");
    let start = Instant::now();
    let mut spawned = cli(binary)
        .args([
            "recovery",
            "attempt",
            "--stage",
            stage.to_str().expect("stage path is UTF-8"),
            "--detach",
        ])
        .current_dir(&base)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("the detach parent runs");
    let status = spawned.wait().expect("the parent process exits");
    let parent_elapsed = start.elapsed();
    let stdout =
        fs::read_to_string(&stdout_path).expect("parent stdout is written");
    let stderr =
        fs::read_to_string(&stderr_path).expect("parent stderr is readable");
    assert!(
        status.success(),
        "the parent exits 0 after spawning: stdout={} stderr={}",
        stdout,
        stderr
    );
    assert_eq!(stdout.lines().count(), 1, "one bounded line: {stdout}");
    assert!(stdout.contains("detached: run "), "{stdout}");
    assert!(
        stdout.contains("siralos recovery report --stage <dir>"),
        "{stdout}"
    );
    assert!(stdout.len() <= 512, "{stdout}");
    assert!(scan_unsafe_reference(&stdout).is_none(), "{stdout}");
    assert!(
        !stdout.contains(stage.to_string_lossy().as_ref()),
        "the parent line is path-free: {stdout}"
    );
    let child_running_at_parent_exit = pending_marker_path(&stage).exists();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let marker_cleared = !pending_marker_path(&stage).exists();
        let ledger = stage.join("recovery-ledger.jsonl");
        let report = stage.join("report.md");
        if marker_cleared && ledger.exists() && report.exists() {
            break;
        }
        assert!(Instant::now() < deadline, "the detached child finished");
        std::thread::sleep(Duration::from_millis(50));
    }
    println!(
        "detached synthetic parent returned in {parent_elapsed:?}; child finished in {:?}; child running at parent exit: {child_running_at_parent_exit}",
        start.elapsed()
    );
    let ledger = fs::read_to_string(stage.join("recovery-ledger.jsonl"))
        .expect("ledger");
    assert!(!ledger.is_empty(), "the child wrote ledger records");
    let report = fs::read_to_string(stage.join("report.md")).expect("report");
    assert!(report.contains("verify"), "{report}");
    let progress = cli(binary)
        .args([
            "recovery",
            "report",
            "--stage",
            stage.to_str().expect("stage path is UTF-8"),
        ])
        .current_dir(&base)
        .output()
        .expect("the report command runs");
    assert!(
        progress.status.success(),
        "the report command reads the finished ledger: {}",
        String::from_utf8_lossy(&progress.stderr)
    );
    assert!(
        String::from_utf8_lossy(&progress.stdout).contains("verify"),
        "{}",
        String::from_utf8_lossy(&progress.stdout)
    );
    let _ = fs::remove_dir_all(&base);
}
