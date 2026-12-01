use std::fs;
use std::path::{Path, PathBuf};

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
use siralos_core::recovery::ledger::StepObservation;
use siralos_core::recovery::report::RecoveryReport;
use siralos_core::recovery::{RecoveryStep, RefusalCode};

use super::{
    KeepSummary, MAX_KEEP_SUMMARY_BYTES, render_keep_report, run_keep,
};

const MODULE_ID: &str = "rust-outline";
const MODULE_PATH: &str = "plugins/rust-outline";
const COMPONENT_FILE: &str = "rust-outline.component.wasm";
const ARTIFACT: &[u8] = b"cli verified artifact bytes";
const OLD_COMPONENT: &[u8] = b"cli installed component bytes";
const CARGO_TOML: &[u8] = b"[package]\nname = \"demo\"\n";
const LIB_RS: &[u8] = b"pub fn answer() -> u32 { 42 }\n";

struct Fixture {
    base: PathBuf,
    workspace: PathBuf,
    stage: PathBuf,
    artifact_digest: String,
}

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "s6-cli-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch");
    path
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent");
    }
    fs::write(path, bytes).expect("file");
}

fn fixture(label: &str) -> Fixture {
    let base = scratch(label);
    let workspace = base.join("ws");
    let crate_dir = base.join("crate");
    let stages = base.join("stages");
    fs::create_dir_all(&stages).expect("stages");
    for root in [&workspace, &crate_dir] {
        write_file(&root.join("Cargo.toml"), CARGO_TOML);
        write_file(&root.join("src/lib.rs"), LIB_RS);
    }
    let old_digest = sha256_hex(OLD_COMPONENT);
    let artifact_digest = sha256_hex(ARTIFACT);
    write_file(
        &workspace.join(MODULE_PATH).join(COMPONENT_FILE),
        OLD_COMPONENT,
    );
    write_file(
        &workspace.join(MODULE_PATH).join("module-manifest.toml"),
        format!(
            "id = \"{MODULE_ID}\"\ndigest = \"{old_digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
        )
        .as_bytes(),
    );
    let inputs = [
        LockBuildInput {
            path: "Cargo.toml".to_owned(),
            digest: sha256_hex(CARGO_TOML),
        },
        LockBuildInput {
            path: "src/lib.rs".to_owned(),
            digest: sha256_hex(LIB_RS),
        },
    ];
    let mut declaration = format!(
        "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{old_digest}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n  {{ path = \"Cargo.toml\", digest = \"sha256:{}\" }},\n  {{ path = \"src/lib.rs\", digest = \"sha256:{}\" }},\n]\noutput = {{ path = \"{MODULE_PATH}/{COMPONENT_FILE}\", digest = \"sha256:{artifact_digest}\" }}\n",
        inputs[0].digest, inputs[1].digest
    );
    declaration.push('\n');
    write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
    let lock = create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: old_digest.clone(),
        }],
        &[LockBuildIdentity {
            module_id: MODULE_ID.to_owned(),
            recipe: "cargo-vendored/1".to_owned(),
            toolchain: "1.97.1".to_owned(),
            target: "wasm32-wasip2".to_owned(),
            inputs: inputs.to_vec(),
            output_path: format!("{MODULE_PATH}/{COMPONENT_FILE}"),
            output_digest: old_digest,
        }],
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
    let stage_root = stages.join("s6");
    stage(
        &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
            .with_source(&crate_dir),
    )
    .expect("stage");
    write_file(
        &stage_root.join("source/target/wasm32-wasip2/release/outline.wasm"),
        ARTIFACT,
    );
    Fixture { base, workspace, stage: stage_root, artifact_digest }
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
        ledger.append_step(1, plan.evidence(), observations).expect("step");
    }
    let validated = ledger.read().expect("ledger");
    let report = RecoveryReport::render(&validated).expect("report");
    ledger.write_reports(report.markdown(), report.json()).expect("reports");
}

#[test]
fn run_keep_installs_and_prints_a_bounded_path_free_summary() {
    let fixture = fixture("install");
    passing_attempt(&fixture);
    let mut out = Vec::new();
    let kept = run_keep(&fixture.stage, &fixture.workspace, None, &mut out)
        .expect("keep");
    assert_eq!(kept.module_id(), MODULE_ID);
    assert!(!kept.already_current());
    let text = String::from_utf8(out).expect("utf-8 summary");
    assert!(text.contains("module id: rust-outline"), "{text}");
    assert!(
        text.contains(&format!(
            "artifact digest: {}",
            fixture.artifact_digest
        )),
        "{text}"
    );
    assert!(text.contains("lock: current"), "{text}");
    assert!(text.contains("status: installed"), "{text}");
    assert!(text.len() <= MAX_KEEP_SUMMARY_BYTES, "{text}");
    assert!(!text.contains(&fixture.stage.display().to_string()), "{text}");
    assert!(
        !text.contains(&fixture.workspace.display().to_string()),
        "{text}"
    );
    let mut again = Vec::new();
    run_keep(&fixture.stage, &fixture.workspace, None, &mut again)
        .expect("second keep");
    let second = String::from_utf8(again).expect("utf-8 summary");
    assert!(second.contains("status: already current"), "{second}");
    assert!(second.contains("lock: current"), "{second}");
    let _ = fs::remove_dir_all(&fixture.base);
}

#[test]
fn an_oversized_summary_is_withheld_within_the_bound() {
    let summary = KeepSummary {
        module_id: "m".repeat(MAX_KEEP_SUMMARY_BYTES),
        artifact_digest: "a".repeat(64),
        already_current: false,
        lock_current: true,
    };
    let text = render_keep_report(&summary);
    assert!(text.len() <= MAX_KEEP_SUMMARY_BYTES, "{text}");
    assert!(!text.contains("module id:"), "{text}");
    assert_eq!(text, "keep summary withheld: exceeds its byte bound\n");
}

struct FailingWriter;

impl std::io::Write for FailingWriter {
    fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("the output stream is closed"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_summary_stream_failure_after_install_is_not_a_refusal() {
    let fixture = fixture("summary-failed");
    passing_attempt(&fixture);
    let failure =
        run_keep(&fixture.stage, &fixture.workspace, None, &mut FailingWriter)
            .expect_err("summary stream");
    assert!(failure.refusal().is_none(), "{failure:?}");
    let installed = failure.installed().expect("the install completed");
    assert!(!installed.already_current());
    assert_eq!(
        fs::read(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
            .expect("component"),
        ARTIFACT
    );
    let _ = fs::remove_dir_all(&fixture.base);
}

#[test]
fn a_refused_keep_prints_nothing() {
    let fixture = fixture("refused");
    let mut out = Vec::new();
    let failure = run_keep(&fixture.stage, &fixture.workspace, None, &mut out)
        .expect_err("no ledger");
    let refusal = failure.refusal().expect("an install refusal");
    assert_eq!(refusal.code(), RefusalCode::LedgerAbsent);
    assert!(failure.installed().is_none());
    assert!(out.is_empty(), "a refusal prints nothing");
    assert_eq!(
        fs::read(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
            .expect("component"),
        OLD_COMPONENT
    );
    let _ = fs::remove_dir_all(&fixture.base);
}
