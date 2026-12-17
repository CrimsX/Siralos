//! End-to-end recovery preview over the built CLI binary.
//!
//! The preview must print the labeled facts path-free, prove the stage and
//! workspace trees unchanged, and keep a later passing attempt separate from
//! the first-failure report body.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use siralos_adapters::lockfile::render_workspace_lock;
use siralos_adapters::module::RUST_OUTLINE_ABI;
use siralos_adapters::recovery::ledger::StageLedger;
use siralos_adapters::recovery::plan::{inspect_stage, write_plan};
use siralos_adapters::recovery::stage::{StageRequest, stage};
use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::ledger::{AttemptEvidence, StepObservation};
use siralos_core::recovery::report::{RecoveryReport, scan_unsafe_reference};
use siralos_core::recovery::{RecoveryCode, RecoveryStep};

const MODULE_ID: &str = "rust-outline";
const MODULE_PATH: &str = "plugins/rust-outline";
const COMPONENT_FILE: &str = "rust-outline.component.wasm";
const ARTIFACT: &[u8] = b"s6 verified artifact bytes";
const OLD_COMPONENT: &[u8] = b"s6 installed component bytes";
const CARGO_TOML: &[u8] = b"[package]\nname = \"demo\"\nversion = \"0.0.0\"\n";
const LIB_RS: &[u8] = b"pub fn answer() -> u32 { 42 }\n";

struct Fixture {
    base: PathBuf,
    workspace: PathBuf,
    stage: PathBuf,
    artifact_digest: String,
}

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "siralos-cli-preview-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch");
    path
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("fixture parent");
    }
    fs::write(path, bytes).expect("fixture file");
}

fn host() -> LockHostIdentity {
    LockHostIdentity {
        host_version: "0.0.0".to_owned(),
        renderer: Some(LockRenderer::Tui),
        layout_digest: None,
        guidance_digest: None,
    }
}

fn build_identity(output_digest: &str) -> LockBuildIdentity {
    LockBuildIdentity {
        module_id: MODULE_ID.to_owned(),
        recipe: "cargo-vendored/1".to_owned(),
        toolchain: "1.97.1".to_owned(),
        target: "wasm32-wasip2".to_owned(),
        inputs: vec![
            LockBuildInput {
                path: "Cargo.toml".to_owned(),
                digest: sha256_hex(CARGO_TOML),
            },
            LockBuildInput {
                path: "src/lib.rs".to_owned(),
                digest: sha256_hex(LIB_RS),
            },
        ],
        output_path: format!("{MODULE_PATH}/{COMPONENT_FILE}"),
        output_digest: output_digest.to_owned(),
    }
}

fn fixture(label: &str) -> Fixture {
    let base = scratch(label);
    let workspace = base.join("ws");
    let crate_dir = base.join("crate");
    let stages = base.join("stages");
    fs::create_dir_all(&stages).expect("stage parent");
    for root in [&workspace, &crate_dir] {
        write_file(&root.join("Cargo.toml"), CARGO_TOML);
        write_file(&root.join("src/lib.rs"), LIB_RS);
    }
    let old_digest = sha256_hex(OLD_COMPONENT);
    let artifact_digest = sha256_hex(ARTIFACT);
    let module_dir = workspace.join(MODULE_PATH);
    write_file(&module_dir.join(COMPONENT_FILE), OLD_COMPONENT);
    write_file(
        &module_dir.join("module-manifest.toml"),
        format!(
            "id = \"{MODULE_ID}\"\ndigest = \"{old_digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
        )
        .as_bytes(),
    );
    let mut declaration = format!(
        "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{old_digest}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
    );
    for (path, bytes) in [("Cargo.toml", CARGO_TOML), ("src/lib.rs", LIB_RS)] {
        declaration.push_str(&format!(
            "  {{ path = \"{path}\", digest = \"sha256:{}\" }},\n",
            sha256_hex(bytes)
        ));
    }
    declaration.push_str(&format!(
        "]\noutput = {{ path = \"{MODULE_PATH}/{COMPONENT_FILE}\", digest = \"sha256:{artifact_digest}\" }}\n"
    ));
    write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
    let lock = create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: old_digest.clone(),
        }],
        &[build_identity(&old_digest)],
        &host(),
    )
    .expect("fixture lock");
    write_file(
        &workspace.join("siralos.lock"),
        render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
    );
    let stage_root = stages.join("s7");
    stage(
        &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
            .with_source(&crate_dir),
    )
    .expect("the fixture stage publishes");
    write_file(
        &stage_root.join("source/target/wasm32-wasip2/release/outline.wasm"),
        ARTIFACT,
    );
    Fixture { base, workspace, stage: stage_root, artifact_digest }
}

fn cleanup(fixture: &Fixture) {
    let _ = fs::remove_dir_all(&fixture.base);
}

fn write_current_report(stage: &Path) {
    let ledger = StageLedger::at(stage).read().expect("ledger");
    let report = RecoveryReport::render(&ledger).expect("report");
    StageLedger::at(stage)
        .write_reports(report.markdown(), report.json())
        .expect("reports");
}

fn passing_attempt(fixture: &Fixture) {
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(1).expect("plan");
    write_plan(&fixture.stage, &plan).expect("plan written");
    let ledger = StageLedger::at(&fixture.stage);
    for count in 1..=RecoveryStep::ALL.len() {
        let observations = RecoveryStep::ALL[..count]
            .iter()
            .copied()
            .map(StepObservation::passed)
            .collect::<Vec<_>>();
        ledger
            .append_step(1, plan.evidence(), observations)
            .expect("step snapshot");
    }
    write_current_report(&fixture.stage);
}

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_siralos"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

fn run_preview(fixture: &Fixture, json: bool) -> String {
    let mut command = cli();
    command.current_dir(&fixture.workspace);
    command.args(["recovery", "preview", "--stage"]);
    command.arg(&fixture.stage);
    if json {
        command.arg("--json");
    }
    let output = command.output().expect("preview spawns");
    assert!(
        output.status.success(),
        "preview failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 preview output")
}

fn assert_no_paths(output: &str, fixture: &Fixture) {
    for path in [&fixture.stage, &fixture.workspace, &fixture.base] {
        let text = path.to_string_lossy();
        assert!(!output.contains(text.as_ref()), "path leaked: {text}");
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EntryState {
    is_dir: bool,
    bytes: Option<Vec<u8>>,
    modified: Option<SystemTime>,
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, EntryState> {
    fn walk(
        root: &Path,
        relative: &str,
        out: &mut BTreeMap<String, EntryState>,
    ) {
        let directory = if relative.is_empty() {
            root.to_path_buf()
        } else {
            root.join(relative)
        };
        let mut entries: Vec<_> = fs::read_dir(&directory)
            .expect("directory")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries");
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            let modified = metadata.modified().ok();
            if metadata.is_dir() {
                out.insert(
                    child.clone(),
                    EntryState { is_dir: true, bytes: None, modified },
                );
                walk(root, &child, out);
            } else {
                out.insert(
                    child,
                    EntryState {
                        is_dir: false,
                        bytes: Some(fs::read(&path).expect("bytes")),
                        modified,
                    },
                );
            }
        }
    }
    let mut state = BTreeMap::new();
    walk(root, "", &mut state);
    state
}

#[test]
fn preview_cli_human_output_is_labeled_path_free_and_writes_nothing() {
    let fixture = fixture("human");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let candidate_digest = facts.evidence().stage_manifest_digest().to_owned();
    let stage_before = snapshot_tree(&fixture.stage);
    let workspace_before = snapshot_tree(&fixture.workspace);
    let stdout = run_preview(&fixture, false);
    assert!(
        scan_unsafe_reference(&stdout).is_none(),
        "human output is not path-free: {stdout}"
    );
    assert_no_paths(&stdout, &fixture);
    for needle in [
        "note: preview writes nothing",
        "attempts: 1",
        "latest attempt: 1 passed",
        &format!("candidate-side staged manifest digest: {candidate_digest}"),
        &format!("built artifact digest: {}", fixture.artifact_digest),
        "keep eligibility: eligible",
        "report body (describes attempt 1):",
        "# Recovery report",
        "## Steps (attempt 1)",
    ] {
        assert!(stdout.contains(needle), "missing {needle:?} in {stdout}");
    }
    assert_eq!(
        snapshot_tree(&fixture.stage),
        stage_before,
        "preview changed the stage tree bytes or mtimes"
    );
    assert_eq!(
        snapshot_tree(&fixture.workspace),
        workspace_before,
        "preview changed the workspace tree bytes or mtimes"
    );
    cleanup(&fixture);
}

#[test]
fn preview_cli_json_record_carries_the_labeled_facts_and_no_path() {
    let fixture = fixture("json");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let candidate_digest = facts.evidence().stage_manifest_digest().to_owned();
    let stdout = run_preview(&fixture, true);
    assert_no_paths(&stdout, &fixture);
    let value: serde_json::Value =
        serde_json::from_str(&stdout).expect("valid JSON record");
    assert_eq!(value["schema"], 1);
    assert_eq!(value["attempts"], 1);
    assert_eq!(value["latest_attempt"]["attempt"], 1);
    assert_eq!(value["latest_attempt"]["result"], "passed");
    assert_eq!(
        value["candidate_side_staged_manifest_digest"],
        candidate_digest.as_str()
    );
    assert_eq!(
        value["built_artifact_digest"],
        fixture.artifact_digest.as_str()
    );
    assert_ne!(
        value["candidate_side_staged_manifest_digest"],
        value["built_artifact_digest"]
    );
    assert_eq!(value["keep_eligibility"]["eligible"], true);
    assert!(value["keep_eligibility"]["refusal"].is_null());
    assert_eq!(value["report_body"]["described_attempt"], 1);
    let markdown = value["report_body"]["markdown"]
        .as_str()
        .expect("report body markdown");
    assert!(markdown.contains("## Steps (attempt 1)"), "{markdown}");
    assert!(scan_unsafe_reference(markdown).is_none());
    assert_eq!(value["writes_nothing"], true);
    let note = value["note"].as_str().expect("note");
    assert!(note.contains("writes nothing"), "{note}");
    cleanup(&fixture);
}

#[test]
fn preview_cli_reports_keep_refusal_code_without_writing() {
    let fixture = fixture("refusal");
    passing_attempt(&fixture);
    fs::remove_file(fixture.stage.join("report.json")).expect("remove report");
    let stage_before = snapshot_tree(&fixture.stage);
    let stdout = run_preview(&fixture, false);
    assert!(scan_unsafe_reference(&stdout).is_none(), "{stdout}");
    assert_no_paths(&stdout, &fixture);
    assert!(
        stdout.contains(
            "keep eligibility: refused RECOVERY_KEEP_REPORT_MISSING"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("report body (describes attempt 1):"), "{stdout}");
    assert!(stdout.contains("latest attempt: 1 passed"), "{stdout}");
    let json = run_preview(&fixture, true);
    assert_no_paths(&json, &fixture);
    let value: serde_json::Value =
        serde_json::from_str(&json).expect("valid JSON record");
    assert_eq!(value["attempts"], 1);
    assert_eq!(value["latest_attempt"]["attempt"], 1);
    assert_eq!(value["latest_attempt"]["result"], "passed");
    assert_eq!(value["report_body"]["described_attempt"], 1);
    assert!(value["candidate_side_staged_manifest_digest"].is_string());
    assert!(value["built_artifact_digest"].is_string());
    assert_eq!(value["keep_eligibility"]["eligible"], false);
    assert_eq!(
        value["keep_eligibility"]["refusal"]["code"],
        "RECOVERY_KEEP_REPORT_MISSING"
    );
    let detail = value["keep_eligibility"]["refusal"]["detail"]
        .as_str()
        .expect("fixed refusal detail");
    assert!(!detail.is_empty());
    assert_eq!(value["writes_nothing"], true);
    assert_eq!(
        snapshot_tree(&fixture.stage),
        stage_before,
        "refused preview wrote to the stage"
    );
    cleanup(&fixture);
}

#[test]
fn preview_cli_labels_an_absent_report_body_when_the_ledger_is_missing() {
    let fixture = fixture("no-ledger");
    let stdout = run_preview(&fixture, false);
    assert!(scan_unsafe_reference(&stdout).is_none(), "{stdout}");
    assert_no_paths(&stdout, &fixture);
    for needle in [
        "attempts: unavailable",
        "latest attempt: absent",
        "candidate-side staged manifest digest: ",
        "built artifact digest: ",
        "keep eligibility: refused LEDGER_ABSENT",
        "report body: absent",
    ] {
        assert!(stdout.contains(needle), "missing {needle:?} in {stdout}");
    }
    cleanup(&fixture);
}

#[test]
fn preview_cli_shows_latest_attempt_separately_from_first_failure_report_body()
{
    let fixture = fixture("two-attempts");
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(2).expect("plan 2");
    write_plan(&fixture.stage, &plan).expect("plan 2 written");
    let ledger = StageLedger::at(&fixture.stage);
    let first_evidence = AttemptEvidence::new(
        facts.evidence().stage_manifest_digest(),
        facts.evidence().inputs().to_vec(),
        facts.evidence().recipe(),
        facts.evidence().known_good_digest(),
        &"f".repeat(64),
    )
    .expect("distinct first evidence");
    ledger
        .append(
            first_evidence,
            vec![
                StepObservation::passed(RecoveryStep::Verify),
                StepObservation::failed(
                    RecoveryStep::Build,
                    RecoveryCode::BuildExitNonzero,
                ),
            ],
        )
        .expect("attempt 1");
    ledger
        .append(
            facts.evidence().clone(),
            RecoveryStep::ALL
                .iter()
                .copied()
                .map(StepObservation::passed)
                .collect(),
        )
        .expect("attempt 2");
    write_current_report(&fixture.stage);
    let stdout = run_preview(&fixture, false);
    assert!(scan_unsafe_reference(&stdout).is_none(), "{stdout}");
    assert_no_paths(&stdout, &fixture);
    assert!(stdout.contains("attempts: 2"), "{stdout}");
    assert!(stdout.contains("latest attempt: 2 passed"), "{stdout}");
    assert!(stdout.contains("report body (describes attempt 1):"), "{stdout}");
    assert!(stdout.contains("## Steps (attempt 1)"), "{stdout}");
    assert!(
        stdout.contains(
            "- First failure: attempt 1, step build, code BUILD_EXIT_NONZERO"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("keep eligibility: eligible"), "{stdout}");
    cleanup(&fixture);
}
