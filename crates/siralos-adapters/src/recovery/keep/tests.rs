use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, WorkspaceLock, create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;
use siralos_core::recovery::ledger::StepObservation;
use siralos_core::recovery::report::RecoveryReport;
use siralos_core::recovery::{RecoveryStep, RefusalCode};

use super::{
    KeepFault, KeepObserver, KeepTarget, SilentKeepObserver, keep,
    keep_with_observer,
};
use crate::lockfile::{
    LockVerification, load_workspace_lock, render_workspace_lock,
    verify_workspace_lock,
};
use crate::module::RUST_OUTLINE_ABI;
use crate::recovery::ledger::{
    RECOVERY_LEDGER_FILE, RECOVERY_REPORT_JSON_FILE,
    RECOVERY_REPORT_MARKDOWN_FILE, StageLedger,
};
use crate::recovery::plan::{inspect_stage, write_plan};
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
        "s6-{label}-{}-{}",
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
    let stage_root = stages.join("s6");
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
                    siralos_core::recovery::RecoveryCode::BuildExitNonzero,
                ),
            ],
        )
        .expect("failed snapshot");
    write_current_report(&fixture.stage);
}

fn snapshot(fixture: &Fixture) -> BTreeMap<String, Vec<u8>> {
    let mut state = BTreeMap::new();
    for (name, path) in [
        (
            "component",
            fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE),
        ),
        (
            "manifest",
            fixture.workspace.join(MODULE_PATH).join("module-manifest.toml"),
        ),
        ("record", fixture.workspace.join("siralos.toml")),
        ("lock", fixture.workspace.join("siralos.lock")),
    ] {
        state.insert(
            name.to_owned(),
            fs::read(path).expect("snapshotted file"),
        );
    }
    state
}

fn assert_no_staging_entries(fixture: &Fixture) {
    for directory in
        [fixture.workspace.clone(), fixture.workspace.join(MODULE_PATH)]
    {
        for entry in fs::read_dir(directory).expect("directory") {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            assert!(
                !name.starts_with(".siralos-mutation-"),
                "staging entry left behind: {name}"
            );
        }
    }
}

fn expected_current_lock(fixture: &Fixture) -> WorkspaceLock {
    create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: fixture.artifact_digest.clone(),
        }],
        &[build_identity(&fixture.artifact_digest)],
        &host(),
    )
    .expect("expected lock")
}

struct Fault {
    after_staging: bool,
    commit_at: Option<KeepTarget>,
}

impl KeepObserver for Fault {
    fn after_staging(&mut self) -> Result<(), KeepFault> {
        if self.after_staging { Err(KeepFault) } else { Ok(()) }
    }

    fn after_commit(&mut self, target: KeepTarget) -> Result<(), KeepFault> {
        if self.commit_at == Some(target) { Err(KeepFault) } else { Ok(()) }
    }
}

#[test]
fn a_verified_artifact_installs_and_the_lock_verifies_current() {
    let fixture = fixture("install");
    passing_attempt(&fixture);
    let artifact =
        keep(&fixture.stage, &fixture.workspace, None).expect("keep");
    assert_eq!(artifact.module_id(), MODULE_ID);
    assert_eq!(artifact.artifact_digest(), fixture.artifact_digest);
    assert!(!artifact.already_current());
    assert!(artifact.lock_current());
    assert_eq!(
        fs::read(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
            .expect("component"),
        ARTIFACT
    );
    let manifest = fs::read_to_string(
        fixture.workspace.join(MODULE_PATH).join("module-manifest.toml"),
    )
    .expect("manifest");
    assert!(
        manifest
            .contains(&format!("digest = \"{}\"", fixture.artifact_digest)),
        "{manifest}"
    );
    let record = fs::read_to_string(fixture.workspace.join("siralos.toml"))
        .expect("record");
    let parsed: toml::Value = toml::from_str(&record).expect("record toml");
    let pinned = format!("sha256:{}", fixture.artifact_digest);
    assert_eq!(
        parsed["modules"][MODULE_ID]["digest"].as_str(),
        Some(pinned.as_str())
    );
    let loaded = load_workspace_lock(&fixture.workspace)
        .expect("lock loads")
        .expect("lock exists");
    assert_eq!(loaded, expected_current_lock(&fixture));
    assert_eq!(
        verify_workspace_lock(
            &fixture.workspace,
            &expected_current_lock(&fixture)
        )
        .expect("verify"),
        LockVerification::Current
    );
    assert_no_staging_entries(&fixture);
    cleanup(&fixture);
}

#[test]
fn an_incomplete_attempt_is_refused_and_nothing_changes() {
    let fixture = fixture("incomplete");
    failing_attempt(&fixture);
    let before = snapshot(&fixture);
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("incomplete");
    assert_eq!(refusal.code(), RefusalCode::KeepIncomplete);
    assert_eq!(refusal.code_str(), "RECOVERY_KEEP_INCOMPLETE");
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn a_missing_report_is_refused_and_nothing_changes() {
    let fixture = fixture("report");
    passing_attempt(&fixture);
    fs::remove_file(fixture.stage.join(RECOVERY_REPORT_JSON_FILE))
        .expect("remove report");
    let before = snapshot(&fixture);
    let refusal =
        keep(&fixture.stage, &fixture.workspace, None).expect_err("report");
    assert_eq!(refusal.code(), RefusalCode::KeepReportMissing);
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn a_tampered_artifact_is_refused_with_the_drift_code() {
    let fixture = fixture("drift");
    passing_attempt(&fixture);
    let artifact_path =
        fixture.stage.join("source/target/wasm32-wasip2/release/outline.wasm");
    let mut bytes = fs::read(&artifact_path).expect("artifact");
    bytes.extend_from_slice(b"tampered");
    fs::write(&artifact_path, bytes).expect("tampered artifact");
    let before = snapshot(&fixture);
    let refusal =
        keep(&fixture.stage, &fixture.workspace, None).expect_err("drift");
    assert_eq!(refusal.code(), RefusalCode::BuildOutputDrift);
    assert_eq!(refusal.code_str(), "BUILD_OUTPUT_DRIFT");
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn a_failure_after_staging_replaces_nothing() {
    let fixture = fixture("after-staging");
    passing_attempt(&fixture);
    let before = snapshot(&fixture);
    let mut fault = Fault { after_staging: true, commit_at: None };
    let refusal = keep_with_observer(
        &fixture.stage,
        &fixture.workspace,
        None,
        &mut fault,
    )
    .expect_err("staging fault");
    assert_eq!(refusal.code(), RefusalCode::KeepInstallFailed);
    assert_eq!(refusal.code_str(), "RECOVERY_KEEP_INSTALL_FAILED");
    assert_eq!(snapshot(&fixture), before);
    assert_no_staging_entries(&fixture);
    cleanup(&fixture);
}

#[test]
fn a_failure_after_one_commit_restores_every_target_byte_identically() {
    for target in [KeepTarget::Component, KeepTarget::Manifest] {
        let fixture = fixture(target.as_str());
        passing_attempt(&fixture);
        let before = snapshot(&fixture);
        let mut fault =
            Fault { after_staging: false, commit_at: Some(target) };
        let refusal = keep_with_observer(
            &fixture.stage,
            &fixture.workspace,
            None,
            &mut fault,
        )
        .expect_err("commit fault");
        assert_eq!(refusal.code(), RefusalCode::KeepInstallFailed);
        assert_eq!(snapshot(&fixture), before, "{target:?}");
        assert_no_staging_entries(&fixture);
        cleanup(&fixture);
    }
}

#[test]
fn a_failure_after_the_lock_commit_restores_the_previous_lock() {
    let fixture = fixture("after-lock");
    passing_attempt(&fixture);
    let before = snapshot(&fixture);
    let mut fault =
        Fault { after_staging: false, commit_at: Some(KeepTarget::Lock) };
    let refusal = keep_with_observer(
        &fixture.stage,
        &fixture.workspace,
        None,
        &mut fault,
    )
    .expect_err("lock fault");
    assert_eq!(refusal.code(), RefusalCode::KeepInstallFailed);
    assert_eq!(snapshot(&fixture), before);
    let observed =
        load_workspace_lock(&fixture.workspace).expect("load").expect("lock");
    assert_ne!(
        observed.lock_digest,
        expected_current_lock(&fixture).lock_digest
    );
    assert_no_staging_entries(&fixture);
    cleanup(&fixture);
}

#[test]
fn re_running_keep_on_a_current_module_is_idempotent() {
    let fixture = fixture("idempotent");
    passing_attempt(&fixture);
    let first = keep(&fixture.stage, &fixture.workspace, None).expect("first");
    assert!(!first.already_current());
    let after_first = snapshot(&fixture);
    let second =
        keep(&fixture.stage, &fixture.workspace, None).expect("second");
    assert!(second.already_current());
    assert!(second.lock_current());
    assert_eq!(second.artifact_digest(), fixture.artifact_digest);
    assert_eq!(snapshot(&fixture), after_first);
    cleanup(&fixture);
}

#[test]
fn a_missing_module_path_is_refused_and_nothing_changes() {
    let fixture = fixture("missing-path");
    passing_attempt(&fixture);
    fs::remove_file(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
        .expect("remove component");
    let record_before =
        fs::read(fixture.workspace.join("siralos.toml")).expect("record");
    let lock_before =
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock");
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("missing module path");
    assert_eq!(refusal.code(), RefusalCode::KeepModulePathInvalid);
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.toml")).expect("record"),
        record_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock"),
        lock_before
    );
    cleanup(&fixture);
}

#[test]
fn a_declared_digest_that_disagrees_with_the_manifest_is_refused() {
    let fixture = fixture("disagree");
    passing_attempt(&fixture);
    let record_path = fixture.workspace.join("siralos.toml");
    let record = fs::read_to_string(&record_path).expect("record");
    let changed = record.replace(
        &format!("sha256:{}", fixture.old_digest),
        &format!("sha256:{}", "0".repeat(64)),
    );
    assert_ne!(changed, record);
    fs::write(&record_path, changed).expect("changed record");
    let before = snapshot(&fixture);
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("digest disagreement");
    assert_eq!(refusal.code(), RefusalCode::ComponentDigestMismatch);
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn a_stage_inside_the_repository_is_refused() {
    let fixture = fixture("repository");
    passing_attempt(&fixture);
    let before = snapshot(&fixture);
    let refusal =
        keep(&fixture.stage, &fixture.workspace, Some(&fixture.base))
            .expect_err("inside repository");
    assert_eq!(refusal.code(), RefusalCode::StageInsideRepository);
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn a_plan_that_is_not_the_passing_attempt_is_refused() {
    let fixture = fixture("plan");
    passing_attempt(&fixture);
    let facts = inspect_stage(&fixture.stage, None).expect("inspected");
    let plan = facts.plan(2).expect("plan 2");
    write_plan(&fixture.stage, &plan).expect("plan rewritten");
    let before = snapshot(&fixture);
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("plan mismatch");
    assert_eq!(refusal.code(), RefusalCode::CandidateManifestMismatch);
    assert_eq!(snapshot(&fixture), before);
    cleanup(&fixture);
}

#[test]
fn the_ledger_and_report_files_stay_untouched() {
    let fixture = fixture("stage-files");
    passing_attempt(&fixture);
    let ledger_before =
        fs::read(fixture.stage.join(RECOVERY_LEDGER_FILE)).expect("ledger");
    let report_before =
        fs::read(fixture.stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
            .expect("report");
    keep(&fixture.stage, &fixture.workspace, None).expect("keep");
    assert_eq!(
        fs::read(fixture.stage.join(RECOVERY_LEDGER_FILE)).expect("ledger"),
        ledger_before
    );
    assert_eq!(
        fs::read(fixture.stage.join(RECOVERY_REPORT_MARKDOWN_FILE))
            .expect("report"),
        report_before
    );
    cleanup(&fixture);
}

#[test]
fn a_link_at_the_module_path_is_refused() {
    let fixture = fixture("linked");
    passing_attempt(&fixture);
    let module_dir = fixture.workspace.join(MODULE_PATH);
    let moved = fixture.base.join("moved-module");
    fs::rename(&module_dir, &moved).expect("moved module");
    if !make_link(&moved, &module_dir) {
        eprintln!(
            "this host cannot create a directory link or junction; the row stays unverified"
        );
        cleanup(&fixture);
        return;
    }
    let record_before =
        fs::read(fixture.workspace.join("siralos.toml")).expect("record");
    let lock_before =
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock");
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("linked module path");
    assert_eq!(refusal.code(), RefusalCode::KeepModulePathInvalid);
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.toml")).expect("record"),
        record_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock"),
        lock_before
    );
    let _ = fs::remove_dir(&module_dir);
    cleanup(&fixture);
}

#[test]
fn a_junction_inside_the_workspace_is_refused_by_the_link_guard() {
    let fixture = fixture("junction-inside");
    passing_attempt(&fixture);
    let module_dir = fixture.workspace.join(MODULE_PATH);
    let real_dir = fixture.workspace.join("plugins/real-outline");
    fs::rename(&module_dir, &real_dir).expect("moved module");
    if !make_link(&real_dir, &module_dir) {
        eprintln!(
            "this host cannot create a directory link or junction; the row stays unverified"
        );
        cleanup(&fixture);
        return;
    }
    // The link target stays inside the workspace, so the containment check
    // alone would accept it: this fixture isolates the link-or-junction guard.
    assert_eq!(
        fs::canonicalize(&module_dir).expect("junction resolves"),
        fs::canonicalize(&real_dir).expect("real module"),
        "the fixture link must resolve inside the workspace"
    );
    let record_before =
        fs::read(fixture.workspace.join("siralos.toml")).expect("record");
    let lock_before =
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock");
    let refusal = keep(&fixture.stage, &fixture.workspace, None)
        .expect_err("junction inside the workspace");
    assert_eq!(refusal.code(), RefusalCode::KeepModulePathInvalid);
    assert_eq!(refusal.code_str(), "RECOVERY_KEEP_MODULE_PATH_INVALID");
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.toml")).expect("record"),
        record_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock"),
        lock_before
    );
    let _ = fs::remove_dir(&module_dir);
    cleanup(&fixture);
}

#[test]
fn a_missing_lock_is_refused_and_nothing_changes() {
    let fixture = fixture("missing-lock");
    passing_attempt(&fixture);
    let component_before =
        fs::read(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
            .expect("component");
    let manifest_before = fs::read(
        fixture.workspace.join(MODULE_PATH).join("module-manifest.toml"),
    )
    .expect("manifest");
    let record_before =
        fs::read(fixture.workspace.join("siralos.toml")).expect("record");
    fs::remove_file(fixture.workspace.join("siralos.lock"))
        .expect("remove lock");
    let refusal =
        keep(&fixture.stage, &fixture.workspace, None).expect_err("no lock");
    assert_eq!(refusal.code(), RefusalCode::KeepLockInvalid);
    assert_eq!(refusal.code_str(), "RECOVERY_KEEP_LOCK_INVALID");
    assert_eq!(
        fs::read(fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE))
            .expect("component"),
        component_before
    );
    assert_eq!(
        fs::read(
            fixture.workspace.join(MODULE_PATH).join("module-manifest.toml")
        )
        .expect("manifest"),
        manifest_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.toml")).expect("record"),
        record_before
    );
    assert!(!fixture.workspace.join("siralos.lock").exists());
    cleanup(&fixture);
}

#[test]
fn an_unrelated_broken_declaration_does_not_block_a_healthy_module() {
    let fixture = fixture("sibling");
    passing_attempt(&fixture);
    let record_path = fixture.workspace.join("siralos.toml");
    let record = fs::read_to_string(&record_path).expect("record");
    fs::write(&record_path, format!("{record}\n[modules.broken]\npath = 3\n"))
        .expect("broken sibling");
    let artifact =
        keep(&fixture.stage, &fixture.workspace, None).expect("keep");
    assert!(!artifact.already_current());
    let repaired = fs::read_to_string(&record_path).expect("repaired record");
    let parsed: toml::Value = toml::from_str(&repaired).expect("record toml");
    let pinned = format!("sha256:{}", fixture.artifact_digest);
    assert_eq!(
        parsed["modules"][MODULE_ID]["digest"].as_str(),
        Some(pinned.as_str())
    );
    assert_eq!(
        parsed["modules"]["broken"]["path"].as_integer(),
        Some(3),
        "the pre-existing broken sibling is preserved, not repaired"
    );
    cleanup(&fixture);
}

struct TamperFault {
    component: PathBuf,
    bytes: Vec<u8>,
}

impl KeepObserver for TamperFault {
    fn after_commit(&mut self, target: KeepTarget) -> Result<(), KeepFault> {
        if target == KeepTarget::Component {
            fs::write(&self.component, &self.bytes).expect("tamper component");
            Err(KeepFault)
        } else {
            Ok(())
        }
    }
}

#[test]
fn a_rollback_that_cannot_restore_reports_the_rollback_code() {
    let fixture = fixture("rollback-failed");
    passing_attempt(&fixture);
    let component_path =
        fixture.workspace.join(MODULE_PATH).join(COMPONENT_FILE);
    let manifest_before = fs::read(
        fixture.workspace.join(MODULE_PATH).join("module-manifest.toml"),
    )
    .expect("manifest");
    let record_before =
        fs::read(fixture.workspace.join("siralos.toml")).expect("record");
    let lock_before =
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock");
    let tampered = b"tampered during rollback".to_vec();
    let mut fault = TamperFault {
        component: component_path.clone(),
        bytes: tampered.clone(),
    };
    let refusal = keep_with_observer(
        &fixture.stage,
        &fixture.workspace,
        None,
        &mut fault,
    )
    .expect_err("rollback");
    assert_eq!(refusal.code(), RefusalCode::KeepRollbackFailed);
    assert_eq!(refusal.code_str(), "RECOVERY_KEEP_ROLLBACK_FAILED");
    assert_eq!(fs::read(&component_path).expect("component"), tampered);
    assert_eq!(
        fs::read(
            fixture.workspace.join(MODULE_PATH).join("module-manifest.toml")
        )
        .expect("manifest"),
        manifest_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.toml")).expect("record"),
        record_before
    );
    assert_eq!(
        fs::read(fixture.workspace.join("siralos.lock")).expect("lock"),
        lock_before
    );
    cleanup(&fixture);
}

fn make_link(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        let (Some(link), Some(target)) = (link.to_str(), target.to_str())
        else {
            return false;
        };
        use std::os::windows::process::CommandExt as _;
        let command = format!("mklink /J \"{link}\" \"{target}\"");
        std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(command)
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (target, link);
        false
    }
}

#[test]
fn the_silent_observer_never_fails() {
    let fixture = fixture("silent");
    passing_attempt(&fixture);
    let mut observer = SilentKeepObserver;
    keep_with_observer(
        &fixture.stage,
        &fixture.workspace,
        None,
        &mut observer,
    )
    .expect("silent keep");
    cleanup(&fixture);
}
