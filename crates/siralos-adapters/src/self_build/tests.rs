//! Hermetic self-build rows plus the one ignored real build.
//!
//! Every hermetic row uses a temporary workspace, stage, and state directory
//! outside the repository, and a fake seam so no child process runs. The rows
//! prove the stage guard order, the typed failure receipt, the bounded stderr
//! tail, and the success record; the single ignored row performs the real
//! release build of this tree and prints its observed digest and duration.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::Value;
use siralos_core::identity::sha256_hex;

use super::seam::{
    BuildInvocation, BuildRun, BuildSeam, HealthReport, SeamFault, Toolchain,
};
use super::{
    BUILD_LOG_FILE, HostSeam, LEDGER_FILE, MAX_BUILD_LOG_BYTES,
    MAX_SUMMARY_LINE_BYTES, PINNED_COMMIT, PINNED_HOST, PINNED_RELEASE,
    RECORD_FILE, SELF_BUILD_ARTIFACT_MISSING, SELF_BUILD_BUILD_EXIT_NONZERO,
    SELF_BUILD_HEALTH_FAILED, SELF_BUILD_RECORD_FAILED,
    SELF_BUILD_STAGE_INVALID, SELF_BUILD_TOOLCHAIN_MISMATCH, SelfBuildRequest,
    candidate_path, run,
};
use crate::self_failure::{
    LAST_FAILURE_FILE, MAX_SELF_FAILURE_RECORD_BYTES,
    MAX_SELF_FAILURE_TAIL_BYTES,
};

/// A fresh scratch directory outside the repository.
fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "siralos-self-build-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

/// A minimal read-only workspace fixture.
fn workspace(label: &str) -> PathBuf {
    let root = scratch(label);
    std::fs::write(root.join("Cargo.toml"), b"[workspace]\nmembers = []\n")
        .expect("workspace manifest");
    std::fs::write(root.join("src.rs"), b"pub fn answer() -> u32 { 42 }\n")
        .expect("workspace source");
    root
}

/// Every entry of a tree, with file digests and directory markers.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut state = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((directory, prefix)) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&directory)
            .expect("read directory")
            .map(|entry| entry.expect("entry"))
            .collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = entry.metadata().expect("metadata");
            if metadata.is_dir() {
                state.insert(format!("{relative}/"), "dir".to_owned());
                stack.push((entry.path(), relative));
            } else {
                let bytes = std::fs::read(entry.path()).expect("read file");
                state.insert(relative, sha256_hex(&bytes));
            }
        }
    }
    state
}

/// The file digest of the running test binary, used as the current-binary proof.
fn running_binary_digest() -> String {
    let path = std::env::current_exe().expect("current executable");
    let bytes = std::fs::read(path).expect("read current executable");
    sha256_hex(&bytes)
}

/// Assert that one printed or recorded line carries no host path.
fn assert_path_free(line: &str) {
    assert!(!line.contains('\\'), "no backslash in {line}");
    assert!(!line.contains('/'), "no slash in {line}");
    assert!(
        line.len() <= MAX_SUMMARY_LINE_BYTES,
        "bounded line: {} bytes",
        line.len()
    );
}

/// The parsed receipt under one stage.
fn receipt(stage: &Path) -> Value {
    let bytes = std::fs::read(stage.join(RECORD_FILE)).expect("receipt");
    serde_json::from_slice(&bytes).expect("receipt JSON")
}

/// The ledger lines under one stage.
fn ledger(stage: &Path) -> Vec<String> {
    let text =
        std::fs::read_to_string(stage.join(LEDGER_FILE)).expect("ledger");
    text.lines().map(str::to_owned).collect()
}

/// The pinned identity every fake seam reports by default.
fn pinned() -> Toolchain {
    Toolchain::new(PINNED_RELEASE, PINNED_COMMIT, PINNED_HOST)
}

/// A configurable fake seam: it never starts a child process.
struct FakeSeam {
    toolchain: Toolchain,
    build_status: Option<i32>,
    stderr: Vec<u8>,
    artifact: Option<Vec<u8>>,
    create_directories: Vec<PathBuf>,
    health: Option<HealthReport>,
    toolchain_calls: Cell<usize>,
    build_calls: Cell<usize>,
}

impl FakeSeam {
    /// A successful build that writes the given candidate bytes.
    fn succeeding(artifact: &[u8]) -> Self {
        Self {
            toolchain: pinned(),
            build_status: Some(0),
            stderr: Vec::new(),
            artifact: Some(artifact.to_vec()),
            create_directories: Vec::new(),
            health: Some(HealthReport { version: "0.0.0".to_owned() }),
            toolchain_calls: Cell::new(0),
            build_calls: Cell::new(0),
        }
    }

    /// A build that exits non-zero with the given stderr.
    fn failing(status: i32, stderr: Vec<u8>) -> Self {
        let mut seam = Self::succeeding(b"");
        seam.build_status = Some(status);
        seam.stderr = stderr;
        seam.artifact = None;
        seam
    }
}

impl BuildSeam for FakeSeam {
    fn toolchain(&self, _workspace: &Path) -> Result<Toolchain, SeamFault> {
        self.toolchain_calls.set(self.toolchain_calls.get() + 1);
        Ok(self.toolchain.clone())
    }

    fn build(
        &self,
        invocation: &BuildInvocation<'_>,
    ) -> Result<BuildRun, SeamFault> {
        self.build_calls.set(self.build_calls.get() + 1);
        for directory in &self.create_directories {
            std::fs::create_dir_all(directory)
                .expect("fixture directory under the stage");
        }
        if let Some(bytes) = &self.artifact {
            let path = candidate_path(invocation.stage_root);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("artifact parent");
            }
            std::fs::write(&path, bytes).expect("fixture artifact");
        }
        Ok(BuildRun {
            status_code: self.build_status,
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_tail: self.stderr.clone(),
        })
    }

    fn health(
        &self,
        _candidate: &Path,
        _workspace: &Path,
        _home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        self.health.clone().ok_or_else(|| SeamFault::new("health"))
    }
}

#[test]
fn a_failed_build_keeps_the_tail_and_leaves_the_workspace_and_binary_unchanged()
 {
    let workspace = workspace("failed-workspace");
    let stage = scratch("failed-stage").join("stage");
    let stderr: Vec<u8> =
        (0..40_000u32).map(|index| b'a' + (index % 26) as u8).collect();
    let seam = FakeSeam::failing(101, stderr.clone());

    let before_workspace = snapshot(&workspace);
    let before_binary = running_binary_digest();

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the build fails");

    assert_eq!(failure.step(), "build");
    assert_eq!(failure.code(), SELF_BUILD_BUILD_EXIT_NONZERO);
    assert_eq!(seam.toolchain_calls.get(), 1);
    assert_eq!(seam.build_calls.get(), 1);
    assert!(!candidate_path(&stage).exists(), "no artifact was produced");

    let log = std::fs::read(stage.join(BUILD_LOG_FILE)).expect("build log");
    assert_eq!(log.len(), MAX_BUILD_LOG_BYTES);
    assert_eq!(
        log.as_slice(),
        &stderr[stderr.len() - MAX_BUILD_LOG_BYTES..],
        "the retained log is the last 16 KiB of stderr"
    );

    let receipt = receipt(&stage);
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["first_failing_step"], "build");
    assert_eq!(receipt["code"], SELF_BUILD_BUILD_EXIT_NONZERO);
    assert_eq!(receipt["log"]["file"], BUILD_LOG_FILE);
    assert_eq!(receipt["log"]["bytes"], MAX_BUILD_LOG_BYTES as u64);
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 5);
    assert_eq!(steps[0]["step"], "stage");
    assert_eq!(steps[0]["status"], "passed");
    assert_eq!(steps[2]["step"], "build");
    assert_eq!(steps[2]["status"], "failed");
    assert_eq!(steps[3]["status"], "skipped");
    assert_eq!(steps[4]["status"], "skipped");

    let records = ledger(&stage);
    assert_eq!(records.len(), 1, "exactly one ledger record");
    assert_eq!(records[0], receipt.to_string());

    assert_path_free(&failure.summary_line());
    assert_path_free(&failure.json_line());
    assert!(failure.summary_line().contains(failure.run_id()));
    assert!(failure.summary_line().contains("build"));
    assert!(failure.summary_line().contains(SELF_BUILD_BUILD_EXIT_NONZERO));

    assert_eq!(snapshot(&workspace), before_workspace, "workspace unchanged");
    assert_eq!(
        running_binary_digest(),
        before_binary,
        "the running binary is byte-identical"
    );
}

#[test]
fn a_successful_build_health_checks_and_records_the_candidate_digest() {
    let workspace = workspace("ok-workspace");
    let stage = scratch("ok-stage").join("stage");
    let artifact = b"the candidate bytes this seam produced".to_vec();
    let seam = FakeSeam::succeeding(&artifact);

    let before_workspace = snapshot(&workspace);
    let before_binary = running_binary_digest();

    let success = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect("the build succeeds");

    assert_eq!(success.candidate_digest(), sha256_hex(&artifact));
    assert_eq!(success.version(), "0.0.0");
    assert_eq!(success.candidate_bytes(), artifact.len() as u64);
    assert!(success.run_id().starts_with("run-"));

    let built = candidate_path(&stage);
    assert!(built.exists(), "the candidate stays where it was built");
    assert_eq!(std::fs::read(&built).expect("candidate"), artifact);

    let receipt = receipt(&stage);
    assert_eq!(receipt["status"], "ok");
    assert_eq!(receipt["candidate_digest"], sha256_hex(&artifact));
    assert_eq!(receipt["version"], "0.0.0");
    assert_eq!(receipt["candidate_bytes"], artifact.len() as u64);
    assert_eq!(receipt["health"]["version"], true);
    assert_eq!(receipt["health"]["help"], true);
    assert_eq!(receipt["health"]["headless"], true);
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 5);
    for step in steps {
        assert_eq!(step["status"], "passed");
    }
    let records = ledger(&stage);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0], receipt.to_string());

    assert_path_free(&success.summary_line());
    assert_path_free(&success.json_line());
    assert!(success.summary_line().contains(success.run_id()));
    assert_eq!(snapshot(&workspace), before_workspace);
    assert_eq!(running_binary_digest(), before_binary);
}

#[test]
fn a_stage_inside_the_repository_is_refused_before_any_spawn() {
    let repository = workspace("inside-repository");
    std::fs::create_dir_all(repository.join(".git")).expect("git marker");
    let stage = repository.join("self-stage");
    let seam = FakeSeam::succeeding(b"candidate");

    let failure = run(
        &SelfBuildRequest::new(&repository, Some(&repository), None)
            .with_stage(&stage),
        &seam,
    )
    .expect_err("the stage is inside the repository");

    assert_eq!(failure.step(), "stage");
    assert_eq!(failure.code(), SELF_BUILD_STAGE_INVALID);
    assert_eq!(seam.toolchain_calls.get(), 0, "no spawn before the guard");
    assert_eq!(seam.build_calls.get(), 0);
    assert!(!stage.exists(), "a refusal creates nothing");
}

#[test]
fn a_stage_inside_the_workspace_is_refused_without_a_repository() {
    let workspace = workspace("inside-workspace");
    let stage = workspace.join("out");
    let seam = FakeSeam::succeeding(b"candidate");

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the stage is inside the workspace");

    assert_eq!(failure.code(), SELF_BUILD_STAGE_INVALID);
    assert_eq!(seam.toolchain_calls.get(), 0);
    assert!(!stage.exists());
}

#[test]
fn a_non_empty_stage_is_refused_and_left_untouched() {
    let workspace = workspace("occupied-workspace");
    let stage = scratch("occupied-stage");
    let kept = stage.join("keep.txt");
    std::fs::write(&kept, b"keep").expect("fixture file");
    let seam = FakeSeam::succeeding(b"candidate");

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the stage is not empty");

    assert_eq!(failure.code(), SELF_BUILD_STAGE_INVALID);
    assert_eq!(seam.build_calls.get(), 0);
    assert_eq!(std::fs::read(&kept).expect("kept file"), b"keep");
}

#[test]
fn an_existing_empty_stage_is_used() {
    let workspace = workspace("empty-stage-workspace");
    let stage = scratch("empty-stage");
    let seam = FakeSeam::succeeding(b"candidate");

    let success = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect("an empty stage is usable");

    assert_eq!(success.stage_root, stage);
    assert!(stage.join(RECORD_FILE).exists());
}

#[test]
fn a_toolchain_mismatch_is_typed_before_the_build() {
    let workspace = workspace("toolchain-workspace");
    let stage = scratch("toolchain-stage").join("stage");
    let mut seam = FakeSeam::succeeding(b"candidate");
    seam.toolchain = Toolchain::new("1.98.0", PINNED_COMMIT, PINNED_HOST);

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the toolchain is not the pin");

    assert_eq!(failure.step(), "toolchain");
    assert_eq!(failure.code(), SELF_BUILD_TOOLCHAIN_MISMATCH);
    assert_eq!(seam.build_calls.get(), 0, "no build after the mismatch");
    let receipt = receipt(&stage);
    assert_eq!(receipt["code"], SELF_BUILD_TOOLCHAIN_MISMATCH);
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps[1]["status"], "failed");
    assert_eq!(steps[2]["status"], "skipped");
}

#[test]
fn a_missing_artifact_is_typed() {
    let workspace = workspace("artifact-workspace");
    let stage = scratch("artifact-stage").join("stage");
    let mut seam = FakeSeam::succeeding(b"unused");
    seam.artifact = None;

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("no binary was produced");

    assert_eq!(failure.step(), "artifact");
    assert_eq!(failure.code(), SELF_BUILD_ARTIFACT_MISSING);
    assert_eq!(seam.build_calls.get(), 1);
    let receipt = receipt(&stage);
    assert_eq!(receipt["code"], SELF_BUILD_ARTIFACT_MISSING);
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps[3]["status"], "failed");
    assert_eq!(steps[4]["status"], "skipped");
    assert!(!stage.join(BUILD_LOG_FILE).exists());
}

#[test]
fn a_failed_health_check_is_typed_and_keeps_the_candidate() {
    let workspace = workspace("health-workspace");
    let stage = scratch("health-stage").join("stage");
    let artifact = b"candidate that fails health".to_vec();
    let mut seam = FakeSeam::succeeding(&artifact);
    seam.health = None;

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the health check fails");

    assert_eq!(failure.step(), "health");
    assert_eq!(failure.code(), SELF_BUILD_HEALTH_FAILED);
    assert_eq!(
        std::fs::read(candidate_path(&stage)).expect("candidate"),
        artifact
    );
    let receipt = receipt(&stage);
    assert_eq!(receipt["code"], SELF_BUILD_HEALTH_FAILED);
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps[4]["status"], "failed");
}

#[test]
fn a_receipt_write_failure_is_typed() {
    let workspace = workspace("record-workspace");
    let stage = scratch("record-stage").join("stage");
    let mut seam = FakeSeam::succeeding(b"candidate");
    seam.create_directories = vec![stage.join(LEDGER_FILE)];

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, None).with_stage(&stage),
        &seam,
    )
    .expect_err("the ledger cannot be appended");

    assert_eq!(failure.step(), "record");
    assert_eq!(failure.code(), SELF_BUILD_RECORD_FAILED);
    assert!(stage.join(RECORD_FILE).exists(), "a receipt is still written");
    assert!(stage.join(LEDGER_FILE).is_dir());
    let receipt = receipt(&stage);
    assert_eq!(
        receipt["status"], "failed",
        "a failed command never leaves a success receipt"
    );
    assert_eq!(receipt["first_failing_step"], "record");
    assert_eq!(receipt["code"], SELF_BUILD_RECORD_FAILED);
    assert!(failure.summary_line().contains(SELF_BUILD_RECORD_FAILED));
}

#[test]
fn the_default_stage_lives_under_the_state_directory() {
    let workspace = workspace("default-workspace");
    let state = scratch("default-state");
    let seam = FakeSeam::succeeding(b"candidate");

    let success = run(
        &SelfBuildRequest::new(&workspace, None, Some(&state))
            .with_run_id("run-test"),
        &seam,
    )
    .expect("the default stage is usable");

    let expected = state.join("self").join("run-test");
    assert_eq!(success.stage_root, expected);
    assert_eq!(success.run_id(), "run-test");
    assert!(expected.join(RECORD_FILE).exists());
    assert!(expected.join(LEDGER_FILE).exists());
}

#[test]
fn a_missing_state_directory_without_a_stage_is_a_stage_refusal() {
    let workspace = workspace("no-state-workspace");
    let seam = FakeSeam::succeeding(b"candidate");

    let failure = run(&SelfBuildRequest::new(&workspace, None, None), &seam)
        .expect_err("no stage can be derived");

    assert_eq!(failure.code(), SELF_BUILD_STAGE_INVALID);
    assert_eq!(seam.toolchain_calls.get(), 0);
}

#[test]
fn a_failed_build_writes_the_last_failure_record_under_the_state_directory() {
    let workspace = workspace("record-failure-workspace");
    let stage = scratch("record-failure-stage").join("stage");
    let state = scratch("record-failure-state");
    let stderr: &[u8] = br#"error[E0425]: cannot find value `x` in this scope
  --> crates/demo/src/lib.rs:12:5
note: C:\Users\test\repo\src\main.rs:1:1
note: /home/test/project/src/lib.rs:2:2
note: \\server\share\src\lib.rs:3:3
"#;
    let seam = FakeSeam::failing(101, stderr.to_vec());

    let failure = run(
        &SelfBuildRequest::new(&workspace, None, Some(&state))
            .with_stage(&stage),
        &seam,
    )
    .expect_err("the build fails");

    let record_path = state.join("self").join(LAST_FAILURE_FILE);
    let bytes = std::fs::read(&record_path).expect("last-failure record");
    assert!(
        bytes.len() <= MAX_SELF_FAILURE_RECORD_BYTES,
        "record is {} bytes",
        bytes.len()
    );
    let record: Value = serde_json::from_slice(&bytes).expect("record JSON");
    assert_eq!(record["schema"], 1);
    assert_eq!(record["run_id"], failure.run_id());
    assert_eq!(record["step"], "build");
    assert_eq!(record["code"], SELF_BUILD_BUILD_EXIT_NONZERO);
    assert_eq!(
        record["detail"],
        "the cargo build did not complete successfully"
    );
    assert!(record["artifact_version"].is_null());
    let tail = record["tail"].as_str().expect("tail string");
    assert!(
        tail.contains("crates/demo/src/lib.rs:12:5"),
        "relative file:line survives: {tail}"
    );
    for forbidden in ["C:\\", "/home/test", "\\\\server"] {
        assert!(!tail.contains(forbidden), "{forbidden:?} in {tail}");
    }
    let human_log =
        std::fs::read_to_string(state.join("self").join("last-failure.log"))
            .expect("human failure log");
    assert!(
        human_log.contains("siralos self build failed at build"),
        "{human_log}"
    );
    assert!(
        human_log.contains("compiler output"),
        "the human log carries the compiler tail: {human_log}"
    );
    assert!(!workspace.join("self").exists(), "the workspace stays read-only");
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_dir_all(stage.parent().expect("stage parent"));
}

#[test]
fn a_successful_build_clears_the_last_failure_record() {
    let workspace = workspace("record-clear-workspace");
    let first_stage = scratch("record-clear-fail-stage").join("stage");
    let second_stage = scratch("record-clear-ok-stage").join("stage");
    let state = scratch("record-clear-state");
    let failing = FakeSeam::failing(101, b"error: boom".to_vec());
    let _ = run(
        &SelfBuildRequest::new(&workspace, None, Some(&state))
            .with_stage(&first_stage),
        &failing,
    )
    .expect_err("the build fails");
    let record_path = state.join("self").join(LAST_FAILURE_FILE);
    assert!(record_path.exists(), "the failure wrote a record");

    let succeeding = FakeSeam::succeeding(b"candidate bytes");
    let _ = run(
        &SelfBuildRequest::new(&workspace, None, Some(&state))
            .with_stage(&second_stage),
        &succeeding,
    )
    .expect("the build succeeds");
    assert!(
        !record_path.exists(),
        "a successful build clears the last-failure record"
    );
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_dir_all(first_stage.parent().expect("parent"));
    let _ = std::fs::remove_dir_all(second_stage.parent().expect("parent"));
}

#[test]
fn a_noisy_failed_build_keeps_the_record_within_its_byte_bound() {
    let workspace = workspace("record-bound-workspace");
    let stage = scratch("record-bound-stage").join("stage");
    let state = scratch("record-bound-state");
    let mut stderr = String::new();
    for index in 0..2_000 {
        stderr.push_str(&format!(
            "error {index}: C:\\Users\\test\\repo\\src\\main.rs:1:1 \"\\\n"
        ));
    }
    let seam = FakeSeam::failing(101, stderr.into_bytes());
    let _ = run(
        &SelfBuildRequest::new(&workspace, None, Some(&state))
            .with_stage(&stage),
        &seam,
    )
    .expect_err("the build fails");
    let record_path = state.join("self").join(LAST_FAILURE_FILE);
    let bytes = std::fs::read(&record_path).expect("record bytes");
    assert!(
        bytes.len() <= MAX_SELF_FAILURE_RECORD_BYTES,
        "record is {} bytes",
        bytes.len()
    );
    let record: Value = serde_json::from_slice(&bytes).expect("record JSON");
    let tail = record["tail"].as_str().expect("bounded tail");
    assert!(
        tail.len() <= MAX_SELF_FAILURE_TAIL_BYTES,
        "tail is {} bytes",
        tail.len()
    );
    assert!(!tail.contains("C:\\"), "{tail}");
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_dir_all(stage.parent().expect("parent"));
}

#[test]
#[ignore = "builds this tree in release mode; run with --ignored --nocapture"]
fn the_real_tree_builds_health_checks_and_prints_its_digest() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root")
        .to_path_buf();
    let state = scratch("real-state");
    let request =
        SelfBuildRequest::new(&repository, Some(&repository), Some(&state));
    let started = Instant::now();
    let outcome = run(&request, &HostSeam).expect("the real build succeeds");
    let elapsed = started.elapsed();

    let artifact = candidate_path(&outcome.stage_root);
    let bytes = std::fs::read(&artifact).expect("built artifact");
    assert_eq!(sha256_hex(&bytes), outcome.candidate_digest());
    assert_eq!(bytes.len() as u64, outcome.candidate_bytes());
    assert_eq!(outcome.candidate_digest().len(), 64, "a full SHA-256 digest");
    assert!(!outcome.version().is_empty());
    println!(
        "self-build real row: version={} digest={} bytes={} duration_ms={} stage={}",
        outcome.version(),
        outcome.candidate_digest(),
        outcome.candidate_bytes(),
        elapsed.as_millis(),
        outcome.stage_root.display(),
    );
}
