use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::ledger::{AttemptEvidence, StepObservation};
use siralos_core::recovery::report::RecoveryReport;
use siralos_core::recovery::{
    RecoveryCode, RecoveryRefusal, RecoveryStep, RefusalCode,
};

use super::{
    KeepEligibility, preview_keep, preview_stage_argument, probe_keep,
};
use crate::lockfile::render_workspace_lock;
use crate::module::RUST_OUTLINE_ABI;
use crate::recovery::ledger::{
    RECOVERY_REPORT_JSON_FILE, RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
};
use crate::recovery::plan::{inspect_stage, write_plan};
use crate::recovery::preview::{render_preview_report, render_preview_view};
use crate::recovery::stage::{StageRequest, stage};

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
    old_digest: String,
}

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "s7-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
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
    Fixture { base, workspace, stage: stage_root, artifact_digest, old_digest }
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

fn failing_attempt(fixture: &Fixture) {
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(1).expect("plan");
    write_plan(&fixture.stage, &plan).expect("plan written");
    let ledger = StageLedger::at(&fixture.stage);
    ledger
        .append_step(
            1,
            plan.evidence(),
            vec![StepObservation::passed(RecoveryStep::Verify)],
        )
        .expect("verify snapshot");
    ledger
        .append_step(
            1,
            plan.evidence(),
            vec![
                StepObservation::passed(RecoveryStep::Verify),
                StepObservation::failed(
                    RecoveryStep::Build,
                    RecoveryCode::BuildExitNonzero,
                ),
            ],
        )
        .expect("failed snapshot");
    write_current_report(&fixture.stage);
}

fn unfinished_attempt(fixture: &Fixture) {
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(1).expect("plan");
    write_plan(&fixture.stage, &plan).expect("plan written");
    StageLedger::at(&fixture.stage)
        .append_step(
            1,
            plan.evidence(),
            vec![StepObservation::passed(RecoveryStep::Verify)],
        )
        .expect("verify snapshot");
    write_current_report(&fixture.stage);
}

fn refusal_code<T>(result: Result<T, RecoveryRefusal>) -> RefusalCode {
    match result {
        Ok(_) => panic!("the probe must refuse"),
        Err(refusal) => refusal.code(),
    }
}

fn eligibility_code(preview: &super::RecoveryPreview) -> RefusalCode {
    preview.keep_eligibility().refusal().expect("must be refused").code()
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
fn an_eligible_stage_probes_with_both_digests_and_a_labeled_report() {
    let fixture = fixture("eligible");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let prepared =
        probe_keep(&fixture.stage, &fixture.workspace, None).expect("probe");
    assert_eq!(prepared.module_id(), MODULE_ID);
    assert_eq!(prepared.artifact_digest(), fixture.artifact_digest);
    assert_eq!(
        prepared.candidate_manifest_digest(),
        facts.evidence().stage_manifest_digest()
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(preview.keep_eligibility(), KeepEligibility::Eligible);
    assert_eq!(preview.attempts(), Some(1));
    let latest = preview.latest_attempt().expect("latest attempt");
    assert_eq!(latest.attempt(), 1);
    assert!(latest.passed());
    assert_eq!(latest.result(), "passed");
    let report = preview.report().expect("report body");
    assert_eq!(report.described_attempt(), 1);
    assert!(
        report.markdown().contains("## Steps (attempt 1)"),
        "{}",
        report.markdown()
    );
    assert_eq!(
        preview.candidate_manifest_digest(),
        Some(facts.evidence().stage_manifest_digest())
    );
    assert_eq!(
        preview.built_artifact_digest(),
        Some(fixture.artifact_digest.as_str())
    );
    assert_ne!(
        preview.candidate_manifest_digest(),
        preview.built_artifact_digest(),
        "the two digests are distinct values with distinct labels"
    );
    cleanup(&fixture);
}

#[test]
fn artifact_drift_is_refused_with_build_output_drift() {
    let fixture = fixture("drift");
    passing_attempt(&fixture);
    let artifact_path =
        fixture.stage.join("source/target/wasm32-wasip2/release/outline.wasm");
    let mut bytes = fs::read(&artifact_path).expect("artifact");
    bytes.extend_from_slice(b"tampered");
    let tampered_digest = sha256_hex(&bytes);
    fs::write(&artifact_path, bytes).expect("tampered artifact");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::BuildOutputDrift
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::BuildOutputDrift);
    assert_eq!(
        preview.built_artifact_digest(),
        Some(tampered_digest.as_str()),
        "the preview reports the artifact bytes actually staged"
    );
    assert!(preview.candidate_manifest_digest().is_some());
    assert!(preview.report().is_some());
    cleanup(&fixture);
}

#[test]
fn a_manifest_digest_disagreement_is_refused_with_component_digest_mismatch() {
    let fixture = fixture("manifest");
    passing_attempt(&fixture);
    let manifest_path =
        fixture.workspace.join(MODULE_PATH).join("module-manifest.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("manifest");
    let changed = manifest.replace(&fixture.old_digest, &"0".repeat(64));
    assert_ne!(changed, manifest);
    fs::write(&manifest_path, changed).expect("changed manifest");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::ComponentDigestMismatch
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(
        eligibility_code(&preview),
        RefusalCode::ComponentDigestMismatch
    );
    cleanup(&fixture);
}

#[test]
fn a_declaration_digest_disagreement_is_refused_with_component_digest_mismatch()
 {
    let fixture = fixture("declaration-digest");
    passing_attempt(&fixture);
    let record_path = fixture.workspace.join("siralos.toml");
    let record = fs::read_to_string(&record_path).expect("record");
    let changed = record.replace(
        &format!("sha256:{}", fixture.old_digest),
        &format!("sha256:{}", "0".repeat(64)),
    );
    assert_ne!(changed, record);
    fs::write(&record_path, changed).expect("changed record");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::ComponentDigestMismatch
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(
        eligibility_code(&preview),
        RefusalCode::ComponentDigestMismatch
    );
    cleanup(&fixture);
}

#[test]
fn a_declaration_output_digest_disagreement_is_refused_with_build_output_drift()
 {
    let fixture = fixture("declaration-output");
    passing_attempt(&fixture);
    let record_path = fixture.workspace.join("siralos.toml");
    let record = fs::read_to_string(&record_path).expect("record");
    let output = format!("sha256:{}", fixture.artifact_digest);
    assert!(record.contains(&output));
    let changed =
        record.replace(&output, &format!("sha256:{}", "0".repeat(64)));
    fs::write(&record_path, changed).expect("changed record");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::BuildOutputDrift
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::BuildOutputDrift);
    cleanup(&fixture);
}

#[test]
fn a_declaration_without_the_module_is_refused_with_declaration_invalid() {
    let fixture = fixture("declaration-missing");
    passing_attempt(&fixture);
    let record_path = fixture.workspace.join("siralos.toml");
    let record = fs::read_to_string(&record_path).expect("record");
    let changed = record.replace(MODULE_ID, "other-module");
    assert_ne!(changed, record);
    fs::write(&record_path, changed).expect("changed record");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::StageDeclarationInvalid
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(
        eligibility_code(&preview),
        RefusalCode::StageDeclarationInvalid
    );
    cleanup(&fixture);
}

#[test]
fn a_missing_lock_is_refused_with_keep_lock_invalid() {
    let fixture = fixture("lock");
    passing_attempt(&fixture);
    fs::remove_file(fixture.workspace.join("siralos.lock"))
        .expect("remove lock");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::KeepLockInvalid
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepLockInvalid);
    assert_eq!(preview.attempts(), Some(1));
    assert!(preview.report().is_some());
    cleanup(&fixture);
}

#[test]
fn a_malformed_lock_is_refused_with_keep_lock_invalid() {
    let fixture = fixture("malformed-lock");
    passing_attempt(&fixture);
    fs::write(
        fixture.workspace.join("siralos.lock"),
        b"not a workspace lock\n",
    )
    .expect("malformed lock");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::KeepLockInvalid
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepLockInvalid);
    cleanup(&fixture);
}

#[test]
fn a_missing_artifact_is_refused_with_no_observed_artifact_digest() {
    let fixture = fixture("missing-artifact");
    passing_attempt(&fixture);
    fs::remove_file(
        fixture.stage.join("source/target/wasm32-wasip2/release/outline.wasm"),
    )
    .expect("remove artifact");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::BuildArtifact
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::BuildArtifact);
    assert_eq!(
        preview.built_artifact_digest(),
        None,
        "a plan digest is not substituted for a missing artifact"
    );
    assert!(preview.candidate_manifest_digest().is_some());
    assert!(preview.report().is_some());
    cleanup(&fixture);
}

#[test]
fn an_unobservable_candidate_side_keeps_the_candidate_digest_absent() {
    let fixture = fixture("missing-candidate");
    passing_attempt(&fixture);
    fs::remove_dir_all(fixture.stage.join("candidate"))
        .expect("remove candidate side");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::StagePathInvalid
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::StagePathInvalid);
    assert_eq!(
        preview.candidate_manifest_digest(),
        None,
        "a ledger digest is not substituted for an unobservable side"
    );
    assert!(preview.built_artifact_digest().is_some());
    assert!(preview.report().is_some());
    cleanup(&fixture);
}

#[test]
fn a_missing_report_is_refused_with_keep_report_missing() {
    let fixture = fixture("report");
    passing_attempt(&fixture);
    fs::remove_file(fixture.stage.join(RECOVERY_REPORT_JSON_FILE))
        .expect("remove report");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::KeepReportMissing
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepReportMissing);
    assert_eq!(preview.attempts(), Some(1));
    assert_eq!(
        preview.latest_attempt().map(super::PreviewAttempt::result),
        Some("passed")
    );
    let report = preview.report().expect("report body comes from the ledger");
    assert_eq!(report.described_attempt(), 1);
    cleanup(&fixture);
}

#[test]
fn a_failed_attempt_is_refused_with_keep_incomplete() {
    let fixture = fixture("incomplete");
    failing_attempt(&fixture);
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::KeepIncomplete
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepIncomplete);
    assert_eq!(
        preview.latest_attempt().map(super::PreviewAttempt::result),
        Some("failed")
    );
    cleanup(&fixture);
}

#[test]
fn an_unfinished_attempt_without_a_failure_is_shown_as_incomplete() {
    let fixture = fixture("unfinished");
    unfinished_attempt(&fixture);
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::KeepIncomplete
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepIncomplete);
    let latest = preview.latest_attempt().expect("latest attempt");
    assert_eq!(latest.attempt(), 1);
    assert!(!latest.passed());
    assert_eq!(latest.result(), "incomplete");
    let report = preview.report().expect("report body");
    assert_eq!(report.described_attempt(), 1);
    assert!(report.markdown().contains("| 1 | incomplete | - |"));
    cleanup(&fixture);
}

#[test]
fn a_stage_inside_the_repository_is_refused_with_stage_inside_repository() {
    let fixture = fixture("repository");
    passing_attempt(&fixture);
    assert_eq!(
        refusal_code(probe_keep(
            &fixture.stage,
            &fixture.workspace,
            Some(&fixture.base)
        )),
        RefusalCode::StageInsideRepository
    );
    let preview =
        preview_keep(&fixture.stage, &fixture.workspace, Some(&fixture.base));
    assert_eq!(eligibility_code(&preview), RefusalCode::StageInsideRepository);
    cleanup(&fixture);
}

#[test]
fn a_plan_for_another_attempt_is_refused_with_candidate_manifest_mismatch() {
    let fixture = fixture("plan");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(2).expect("plan 2");
    write_plan(&fixture.stage, &plan).expect("plan rewritten");
    assert_eq!(
        refusal_code(probe_keep(&fixture.stage, &fixture.workspace, None)),
        RefusalCode::CandidateManifestMismatch
    );
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(
        eligibility_code(&preview),
        RefusalCode::CandidateManifestMismatch
    );
    cleanup(&fixture);
}

#[test]
fn preview_writes_nothing_to_the_stage_or_workspace() {
    let fixture = fixture("no-write");
    passing_attempt(&fixture);
    let stage_before = snapshot_tree(&fixture.stage);
    let workspace_before = snapshot_tree(&fixture.workspace);
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(preview.keep_eligibility(), KeepEligibility::Eligible);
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
fn a_later_passing_attempt_is_shown_separately_from_the_first_failure_report_body()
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
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(preview.keep_eligibility(), KeepEligibility::Eligible);
    assert_eq!(preview.attempts(), Some(2));
    let latest = preview.latest_attempt().expect("latest attempt");
    assert_eq!(latest.attempt(), 2);
    assert_eq!(latest.result(), "passed");
    let report = preview.report().expect("report body");
    assert_eq!(
        report.described_attempt(),
        1,
        "the report body still describes the first failed attempt"
    );
    assert!(report.markdown().contains("## Steps (attempt 1)"));
    assert!(report.markdown().contains(
        "- First failure: attempt 1, step build, code BUILD_EXIT_NONZERO"
    ));
    cleanup(&fixture);
}

#[test]
fn a_stage_without_a_ledger_previews_an_absent_report_body_and_typed_refusal()
{
    let fixture = fixture("no-ledger");
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(eligibility_code(&preview), RefusalCode::LedgerAbsent);
    assert_eq!(preview.attempts(), None);
    assert!(preview.latest_attempt().is_none());
    assert!(preview.report().is_none(), "the report body is absent");
    assert!(preview.candidate_manifest_digest().is_some());
    assert!(preview.built_artifact_digest().is_some());
    cleanup(&fixture);
}

#[test]
fn preview_observes_the_generated_report_file_presence() {
    let fixture = fixture("presence");
    passing_attempt(&fixture);
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    let files = preview.report_files().expect("resolved stage");
    assert!(files.markdown_present());
    assert!(files.json_present());
    assert!(files.all_present());
    fs::remove_file(fixture.stage.join(RECOVERY_REPORT_JSON_FILE))
        .expect("remove json report");
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    let files = preview.report_files().expect("resolved stage");
    assert!(files.markdown_present());
    assert!(!files.json_present());
    assert!(!files.all_present());
    assert_eq!(eligibility_code(&preview), RefusalCode::KeepReportMissing);
    let view = render_preview_view(&preview);
    assert!(
        view.contains(
            "generated reports: report.md present, report.json absent"
        ),
        "{view}"
    );
    assert!(view.contains("report body (describes attempt 1):"), "{view}");
    cleanup(&fixture);
}

#[test]
fn preview_body_is_rendered_from_the_ledger_not_a_stale_report_file() {
    let fixture = fixture("stale-report");
    passing_attempt(&fixture);
    fs::write(
        fixture.stage.join(RECOVERY_REPORT_MARKDOWN_FILE),
        b"STALE REPORT FILE\n",
    )
    .expect("stale report file");
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    assert_eq!(preview.keep_eligibility(), KeepEligibility::Eligible);
    let report = preview.report().expect("report body from the ledger");
    assert!(!report.markdown().contains("STALE REPORT FILE"));
    assert!(report.markdown().contains("## Steps (attempt 1)"));
    let view = render_preview_view(&preview);
    assert!(!view.contains("STALE REPORT FILE"), "{view}");
    assert!(view.contains("report body (describes attempt 1):"), "{view}");
    assert!(
        view.contains(
            "generated reports: report.md present, report.json present"
        ),
        "{view}"
    );
    cleanup(&fixture);
}

#[test]
fn the_shared_preview_renderings_agree_and_the_cli_form_stays_unchanged() {
    let fixture = fixture("render");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let preview = preview_keep(&fixture.stage, &fixture.workspace, None);
    let report = render_preview_report(&preview);
    let view = render_preview_view(&preview);
    for text in [&report, &view] {
        for needle in [
            "note: preview writes nothing, installs nothing, and runs nothing; installing stays `siralos recovery keep`",
            "attempts: 1",
            "latest attempt: 1 passed",
            &format!(
                "candidate-side staged manifest digest: {}",
                facts.evidence().stage_manifest_digest()
            ),
            &format!("built artifact digest: {}", fixture.artifact_digest),
            "keep eligibility: eligible",
            "report body (describes attempt 1):",
            "## Steps (attempt 1)",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in {text}");
        }
        assert!(!text.contains(&fixture.stage.to_string_lossy().into_owned()));
        assert!(!text.contains('\\'));
    }
    assert!(
        !report.contains("generated reports:"),
        "the shipped CLI human output is unchanged"
    );
    assert!(view.contains(
        "generated reports: report.md present, report.json present"
    ));
    cleanup(&fixture);
}

#[test]
fn a_typed_stage_argument_resolves_against_the_workspace_and_previews() {
    let fixture = fixture("argument");
    passing_attempt(&fixture);
    let preview = preview_stage_argument(&fixture.workspace, "../stages/s7");
    assert_eq!(preview.keep_eligibility(), KeepEligibility::Eligible);
    assert_eq!(preview.attempts(), Some(1));
    assert_eq!(
        preview.built_artifact_digest(),
        Some(fixture.artifact_digest.as_str())
    );
    fs::create_dir_all(fixture.base.join(".git")).expect("git marker");
    let preview = preview_stage_argument(&fixture.workspace, "../stages/s7");
    assert_eq!(eligibility_code(&preview), RefusalCode::StageInsideRepository);
    cleanup(&fixture);
}

#[test]
fn an_unresolvable_stage_previews_report_file_presence_as_unavailable() {
    let missing = scratch("missing-stage").join("absent");
    let preview = preview_keep(&missing, &missing, None);
    assert!(preview.report_files().is_none());
    let view = render_preview_view(&preview);
    assert!(view.contains("generated reports: unavailable"), "{view}");
    assert!(view.contains("report body: absent"), "{view}");
    let _ = fs::remove_dir_all(missing.parent().expect("scratch parent"));
}
