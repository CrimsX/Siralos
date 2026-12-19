//! Hermetic in-memory rows for activation and rollback, plus one real
//! filesystem swap on temp copies.
//!
//! The hermetic rows use an in-memory file/process seam and never touch the
//! repository or a real installation. The real row uses [HostSeam] for every
//! file operation and a scripted health check, so the copy, staging rename,
//! rollback rename, and byte equality are exercised on a temp directory only.
//! Nothing here reads, renames, or replaces the repository's own target binary.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use siralos_core::identity::sha256_hex;

use super::effects::{
    ActivateSeam, FileFacts, FileState, HostSeam, JournalWriteFault,
};
use super::{
    ActivateRequest, RollbackRequest, SELF_ACTIVATE_DIGEST_MISMATCH,
    SELF_ACTIVATE_HEALTH_FAILED, SELF_ACTIVATE_INSTALLATION_INVALID,
    SELF_ACTIVATE_INSTALLED_HEALTH_FAILED, SELF_ACTIVATE_RECEIPT_INVALID,
    SELF_ACTIVATE_RECORD_FAILED, SELF_ACTIVATE_RESTORE_FAILED,
    SELF_ACTIVATE_ROLLBACK_EXISTS, SELF_ACTIVATE_STAGE_FAILED,
    SELF_ACTIVATE_STAGE_INVALID, SELF_ACTIVATE_STATE_FAILED,
    SELF_ACTIVATE_STATE_INVALID, SELF_ACTIVATE_SWAP_FAILED,
    SELF_ACTIVATE_VERSION_MISMATCH, SELF_ROLLBACK_DIGEST_MISMATCH,
    SELF_ROLLBACK_HEALTH_FAILED, SELF_ROLLBACK_MISSING,
    SELF_ROLLBACK_RECORD_FAILED, SELF_ROLLBACK_STATE_FAILED,
    SELF_ROLLBACK_STATE_INVALID, SELF_ROLLBACK_SWAP_FAILED,
    SELF_ROLLBACK_TARGET_MISMATCH, activate, rollback,
};
use crate::self_build::candidate_path;
use crate::self_build::{HealthReport, SeamFault};

const VERSION: &str = "0.1.0";
const RUN: &str = "run-activate";
const ROLLBACK_RUN: &str = "run-rollback";
const PREVIOUS: &[u8] = b"previous-image-bytes";
const CANDIDATE: &[u8] = b"candidate-image-bytes";

fn digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn health_ok(version: &str) -> Result<HealthReport, SeamFault> {
    Ok(HealthReport { version: version.to_owned() })
}

fn health_err() -> Result<HealthReport, SeamFault> {
    Err(SeamFault::new("health"))
}

/// An in-memory installation, stage, and state directory.
struct FakeSeam {
    files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
    directories: RefCell<BTreeSet<PathBuf>>,
    others: RefCell<BTreeSet<PathBuf>>,
    health: RefCell<VecDeque<Result<HealthReport, SeamFault>>>,
    health_calls: RefCell<Vec<PathBuf>>,
    fail_rename_on: Option<usize>,
    rename_calls: RefCell<usize>,
    fail_write_on: Option<usize>,
    write_calls: RefCell<usize>,
    fail_copy: bool,
    fail_remove: RefCell<BTreeSet<PathBuf>>,
    log: RefCell<Vec<&'static str>>,
}

impl FakeSeam {
    fn new() -> Self {
        Self {
            files: RefCell::new(BTreeMap::new()),
            directories: RefCell::new(BTreeSet::new()),
            others: RefCell::new(BTreeSet::new()),
            health: RefCell::new(VecDeque::new()),
            health_calls: RefCell::new(Vec::new()),
            fail_rename_on: None,
            rename_calls: RefCell::new(0),
            fail_write_on: None,
            write_calls: RefCell::new(0),
            fail_copy: false,
            fail_remove: RefCell::new(BTreeSet::new()),
            log: RefCell::new(Vec::new()),
        }
    }

    fn with_failures(
        mut self,
        rename: Option<usize>,
        write: Option<usize>,
    ) -> Self {
        self.fail_rename_on = rename;
        self.fail_write_on = write;
        self
    }

    fn add_dir(&self, path: &Path) {
        self.directories.borrow_mut().insert(path.to_path_buf());
        for ancestor in path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            self.directories.borrow_mut().insert(ancestor.to_path_buf());
        }
    }

    fn add_file(&self, path: &Path, bytes: Vec<u8>) {
        for ancestor in path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            self.directories.borrow_mut().insert(ancestor.to_path_buf());
        }
        self.files.borrow_mut().insert(path.to_path_buf(), bytes);
    }

    fn add_other(&self, path: &Path) {
        self.others.borrow_mut().insert(path.to_path_buf());
    }

    fn script_health(&self, results: Vec<Result<HealthReport, SeamFault>>) {
        self.health.borrow_mut().extend(results);
    }

    fn bytes(&self, path: &Path) -> Option<Vec<u8>> {
        self.files.borrow().get(path).cloned()
    }

    fn exists(&self, path: &Path) -> bool {
        let _ = path;
        matches!(self.file_state(path), Ok(FileState::Regular { .. }))
    }

    fn record(&self, state_dir: &Path) -> Value {
        let bytes = self
            .bytes(&self.record_path(state_dir))
            .expect("installation record");
        serde_json::from_slice(&bytes).expect("record JSON")
    }

    fn record_path(&self, state_dir: &Path) -> PathBuf {
        let key = ActivateSeam::installation_key(self, &installation())
            .expect("installation key");
        state_dir.join("self").join(format!("installation-{key}.json"))
    }

    fn log(&self) -> Vec<&'static str> {
        self.log.borrow().clone()
    }
}

impl ActivateSeam for FakeSeam {
    fn file_state(&self, path: &Path) -> Result<FileState, SeamFault> {
        if self.others.borrow().contains(path)
            || self.directories.borrow().contains(path)
        {
            return Ok(FileState::Other);
        }
        Ok(match self.files.borrow().get(path) {
            Some(bytes) => FileState::Regular { bytes: bytes.len() as u64 },
            None => FileState::Absent,
        })
    }

    fn is_directory(&self, path: &Path) -> Result<bool, SeamFault> {
        Ok(self.directories.borrow().contains(path)
            && !self.others.borrow().contains(path))
    }

    fn read_bounded(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, SeamFault> {
        match self.files.borrow().get(path) {
            None => {
                if self.directories.borrow().contains(path) {
                    Err(SeamFault::new("read"))
                } else {
                    Ok(None)
                }
            }
            Some(bytes) if bytes.len() > max_bytes => {
                Err(SeamFault::new("read"))
            }
            Some(bytes) => Ok(Some(bytes.clone())),
        }
    }

    fn hash_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        match self.files.borrow().get(path) {
            Some(bytes) if bytes.len() <= max_bytes => {
                Ok(FileFacts::new(bytes.len() as u64, digest(bytes)))
            }
            _ => Err(SeamFault::new("hash")),
        }
    }

    fn copy_new(
        &self,
        source: &Path,
        destination: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        if self.fail_copy {
            return Err(SeamFault::new("copy"));
        }
        let bytes = match self.files.borrow().get(source) {
            Some(bytes) if bytes.len() <= max_bytes => bytes.clone(),
            _ => return Err(SeamFault::new("copy")),
        };
        if self.exists(destination) {
            return Err(SeamFault::new("copy"));
        }
        self.add_file(destination, bytes.clone());
        self.log.borrow_mut().push("copy");
        Ok(FileFacts::new(bytes.len() as u64, digest(&bytes)))
    }

    fn write_atomic(
        &self,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), SeamFault> {
        let call = {
            let mut calls = self.write_calls.borrow_mut();
            *calls += 1;
            *calls
        };
        if self.fail_write_on == Some(call) {
            return Err(SeamFault::new("write"));
        }
        self.add_file(path, bytes.to_vec());
        self.log.borrow_mut().push("write");
        Ok(())
    }

    fn commit_journal(
        &self,
        path: &Path,
        expected: Option<&[u8]>,
        bytes: &[u8],
    ) -> Result<(), JournalWriteFault> {
        let matches = match (expected, self.files.borrow().get(path)) {
            (None, None) => true,
            (Some(old), Some(current)) => old == current.as_slice(),
            _ => false,
        };
        if !matches {
            return Err(JournalWriteFault::Conflict);
        }
        self.add_file(path, bytes.to_vec());
        Ok(())
    }

    fn list_images(
        &self,
        directory: &Path,
    ) -> Result<Vec<PathBuf>, SeamFault> {
        let mut paths: Vec<PathBuf> = self
            .files
            .borrow()
            .keys()
            .filter(|path| path.parent() == Some(directory))
            .cloned()
            .collect();
        paths.sort();
        Ok(paths)
    }

    fn remove_image(&self, path: &Path) -> Result<(), SeamFault> {
        if self.fail_remove.borrow().contains(path) {
            return Err(SeamFault::new("remove"));
        }
        if self.files.borrow_mut().remove(path).is_none() {
            return Err(SeamFault::new("remove"));
        }
        self.log.borrow_mut().push("remove");
        Ok(())
    }

    fn install_launcher_entry(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        let bytes = self
            .files
            .borrow()
            .get(source)
            .cloned()
            .ok_or_else(|| SeamFault::new("entry"))?;
        self.add_file(destination, bytes);
        self.log.borrow_mut().push("entry");
        Ok(())
    }

    fn rename_new(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        let call = {
            let mut calls = self.rename_calls.borrow_mut();
            *calls += 1;
            *calls
        };
        if self.fail_rename_on == Some(call) {
            return Err(SeamFault::new("rename"));
        }
        if !self.files.borrow().contains_key(source) {
            return Err(SeamFault::new("rename"));
        }
        if self.exists(destination)
            || self.directories.borrow().contains(destination)
            || self.others.borrow().contains(destination)
        {
            return Err(SeamFault::new("rename"));
        }
        let bytes = self.files.borrow_mut().remove(source).expect("source");
        self.add_file(destination, bytes);
        self.log.borrow_mut().push("rename");
        Ok(())
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), SeamFault> {
        self.add_dir(path);
        Ok(())
    }

    fn installation_key(
        &self,
        installation: &Path,
    ) -> Result<String, SeamFault> {
        Ok(sha256_hex(installation.to_string_lossy().as_bytes()))
    }

    fn stage_directories(
        &self,
        root: &Path,
    ) -> Result<Vec<(PathBuf, SystemTime)>, SeamFault> {
        let mut directories: Vec<(PathBuf, SystemTime)> = self
            .directories
            .borrow()
            .iter()
            .filter(|path| path.parent() == Some(root))
            .map(|path| (path.clone(), UNIX_EPOCH))
            .collect();
        directories.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(directories)
    }

    fn health(
        &self,
        binary: &Path,
        _workspace: &Path,
        _home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        self.health_calls.borrow_mut().push(binary.to_path_buf());
        self.log.borrow_mut().push("health");
        self.health.borrow_mut().pop_front().unwrap_or_else(health_err)
    }
}

fn stage(stage_dir: &Path, seam: &FakeSeam, run_id: &str, candidate: &[u8]) {
    seam.add_dir(stage_dir);
    seam.add_file(&candidate_path(stage_dir), candidate.to_vec());
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": run_id,
        "status": "ok",
        "candidate_digest": digest(candidate),
        "version": VERSION,
        "candidate_bytes": candidate.len(),
        "health": {"version": true, "help": true, "headless": true},
    });
    seam.add_file(
        &stage_dir.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt JSON"),
    );
}

fn installation() -> PathBuf {
    PathBuf::from("install").join("siralos.exe")
}

fn state() -> PathBuf {
    PathBuf::from("state")
}

fn stage_dir() -> PathBuf {
    PathBuf::from("stage")
}

fn requested() -> ActivateRequest<'static> {
    let installation = installation();
    let state = state();
    // The request borrows the static fixture paths through leaked values so the
    // test keeps the call sites compact; this is test-only memory.
    let installation: &'static Path =
        Box::leak(installation.into_boxed_path());
    let state: &'static Path = Box::leak(state.into_boxed_path());
    let stage_dir: &'static Path = Box::leak(stage_dir().into_boxed_path());
    ActivateRequest::new(installation, state)
        .with_stage(stage_dir)
        .with_run_id(RUN)
}

fn rollback_request(run_id: &'static str) -> RollbackRequest<'static> {
    let installation: &'static Path =
        Box::leak(installation().into_boxed_path());
    let state: &'static Path = Box::leak(state().into_boxed_path());
    RollbackRequest::new(installation, state).with_run_id(run_id)
}

fn activated_seam() -> FakeSeam {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);
    let result = activate(&requested(), &seam).expect("activation succeeds");
    assert_eq!(result.run_id(), RUN);
    seam
}

#[test]
fn activation_swaps_bytes_checks_health_and_writes_the_record() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);

    let success = activate(&requested(), &seam).expect("activated");
    assert_eq!(success.candidate_digest(), digest(CANDIDATE));
    assert_eq!(success.previous_digest(), digest(PREVIOUS));
    assert_eq!(success.candidate_version(), VERSION);
    assert_eq!(success.rollback_image(), "siralos.exe.rollback-run-activate");
    assert!(success.summary_line().contains(&digest(CANDIDATE)));
    assert!(success.summary_line().contains(&digest(PREVIOUS)));
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    let staged =
        installation().with_file_name("siralos.exe.staged-run-activate");
    assert!(!seam.exists(&staged), "staged copy moved into place");
    let record = seam.record(&state());
    assert_eq!(record["status"], "activated");
    assert_eq!(record["run_id"], RUN);
    assert_eq!(record["candidate_run_id"], "build-run-1");
    assert_eq!(record["candidate_digest"], digest(CANDIDATE));
    assert_eq!(record["rollback_digest"], digest(PREVIOUS));
    assert_eq!(record["rollback_image"], "siralos.exe.rollback-run-activate");
    assert_eq!(record["installed_file"], "siralos.exe");
    let health_calls = seam.health_calls.borrow().clone();
    assert_eq!(health_calls[0], candidate_path(&stage_dir()));
    assert_eq!(health_calls[1], installation());
    let log = seam.log();
    let first_health =
        log.iter().position(|entry| *entry == "health").unwrap();
    let first_rename =
        log.iter().position(|entry| *entry == "rename").unwrap();
    let last_health =
        log.iter().rposition(|entry| *entry == "health").unwrap();
    assert!(first_health < first_rename, "candidate health precedes rename");
    assert!(first_rename < last_health, "installed health follows swaps");
    assert_eq!(log.iter().filter(|entry| **entry == "rename").count(), 2);
    assert_eq!(log[0], "health");
    assert_eq!(log[1], "copy");
    assert_eq!(log[2], "write");
    assert_eq!(log[3], "rename");
    assert_eq!(log[4], "rename");
    assert_eq!(log[5], "health");
    assert_eq!(log[6], "write");
}

#[test]
fn installed_health_failure_restores_previous_image_and_says_so() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_err()]);

    let failure = activate(&requested(), &seam).expect_err("health failure");
    assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLED_HEALTH_FAILED);
    assert_eq!(failure.detail(), "the previous installation is back");
    assert!(
        failure.summary_line().contains("the previous installation is back")
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(!seam.exists(&rollback_path));
    let failed_path =
        installation().with_file_name("siralos.exe.failed-run-activate");
    assert_eq!(seam.bytes(&failed_path).as_deref(), Some(CANDIDATE));
    assert_eq!(seam.record(&state())["status"], "restored");
}

#[test]
fn unhealthy_candidate_before_the_swap_leaves_everything_untouched() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_err()]);

    let failure =
        activate(&requested(), &seam).expect_err("candidate refused");
    assert_eq!(failure.code(), SELF_ACTIVATE_HEALTH_FAILED);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(!seam.exists(&rollback_path));
    assert!(seam.bytes(&seam.record_path(&state())).is_none());
    assert_eq!(seam.log(), vec!["health"]);
}

#[test]
fn activation_refuses_digest_receipt_version_and_record_problems() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.add_file(
        &stage_dir().join("self-build.json"),
        serde_json::to_vec(&json!({
            "schema": 1,
            "kind": "self-build",
            "run_id": "build-run-1",
            "status": "ok",
            "candidate_digest": digest(b"different-bytes"),
            "version": VERSION,
            "candidate_bytes": CANDIDATE.len(),
        }))
        .unwrap(),
    );
    let failure = activate(&requested(), &seam).expect_err("digest mismatch");
    assert_eq!(failure.code(), SELF_ACTIVATE_DIGEST_MISMATCH);
    assert!(seam.health_calls.borrow().is_empty());
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));

    seam.add_file(&stage_dir().join("self-build.json"), b"not json".to_vec());
    let failure = activate(&requested(), &seam).expect_err("bad receipt");
    assert_eq!(failure.code(), SELF_ACTIVATE_RECEIPT_INVALID);

    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok("9.9.9")]);
    let failure = activate(&requested(), &seam).expect_err("version mismatch");
    assert_eq!(failure.code(), SELF_ACTIVATE_VERSION_MISMATCH);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));

    let non_directory = PathBuf::from("not-a-stage");
    let installation_static: &'static Path =
        Box::leak(installation().into_boxed_path());
    let state_static: &'static Path = Box::leak(state().into_boxed_path());
    let non_directory: &'static Path =
        Box::leak(non_directory.into_boxed_path());
    let request = ActivateRequest::new(installation_static, state_static)
        .with_stage(non_directory)
        .with_run_id(RUN);
    let failure = activate(&request, &seam).expect_err("bad stage");
    assert_eq!(failure.code(), SELF_ACTIVATE_STAGE_INVALID);

    seam.add_file(&seam.record_path(&state()), b"{broken".to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION)]);
    let failure = activate(&requested(), &seam).expect_err("bad record");
    assert_eq!(failure.code(), SELF_ACTIVATE_STATE_INVALID);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
}

#[test]
fn activation_refuses_to_overwrite_an_existing_rollback_name() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    seam.add_file(&rollback_path, b"newer-object".to_vec());
    seam.script_health(vec![health_ok(VERSION)]);

    let failure = activate(&requested(), &seam).expect_err("collision");
    assert_eq!(failure.code(), SELF_ACTIVATE_ROLLBACK_EXISTS);
    assert_eq!(
        seam.bytes(&rollback_path).as_deref(),
        Some(b"newer-object".as_slice())
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
}

#[test]
fn swap_rename_failures_restore_or_report_the_previous_installation() {
    for (rename_call, detail) in [
        (1usize, "the previous installation is in place"),
        (2usize, "the previous installation is back"),
    ] {
        let seam = FakeSeam::new().with_failures(Some(rename_call), None);
        seam.add_file(&installation(), PREVIOUS.to_vec());
        stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
        seam.script_health(vec![health_ok(VERSION)]);
        let failure = activate(&requested(), &seam).expect_err("swap failure");
        assert_eq!(failure.code(), SELF_ACTIVATE_SWAP_FAILED);
        assert_eq!(failure.detail(), detail);
        assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
        assert_eq!(seam.record(&state())["status"], "restored");
        let staged =
            installation().with_file_name("siralos.exe.staged-run-activate");
        assert_eq!(seam.bytes(&staged).as_deref(), Some(CANDIDATE));
    }
}

#[test]
fn failed_restore_is_typed_and_marks_the_record_inconsistent() {
    let seam = FakeSeam::new().with_failures(Some(3), None);
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_err()]);

    let failure = activate(&requested(), &seam).expect_err("restore failure");
    assert_eq!(failure.code(), SELF_ACTIVATE_RESTORE_FAILED);
    assert_eq!(
        failure.detail(),
        "the previous installation could not be restored"
    );
    assert_eq!(seam.record(&state())["status"], "inconsistent");
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
}

#[test]
fn rollback_restores_previous_bytes_and_leaves_the_failed_image() {
    let seam = activated_seam();
    seam.script_health(vec![health_ok(VERSION)]);
    let success =
        rollback(&rollback_request(ROLLBACK_RUN), &seam).expect("rolled back");
    assert_eq!(success.run_id(), ROLLBACK_RUN);
    assert_eq!(success.restored_digest(), digest(PREVIOUS));
    assert_eq!(
        success.failed_image(),
        Some("siralos.exe.failed-run-rollback")
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    let failed =
        installation().with_file_name("siralos.exe.failed-run-rollback");
    assert_eq!(seam.bytes(&failed).as_deref(), Some(CANDIDATE));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(!seam.exists(&rollback_path));
    let record = seam.record(&state());
    assert_eq!(record["status"], "rolled_back");
    assert_eq!(record["run_id"], ROLLBACK_RUN);
}

#[test]
fn rollback_refuses_missing_invalid_and_mismatched_rollback_images() {
    let seam = FakeSeam::new();
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("no record");
    assert_eq!(failure.code(), SELF_ROLLBACK_MISSING);
    assert_eq!(failure.detail(), "no rollback image is recorded");
    assert!(seam.log().is_empty());

    let seam = FakeSeam::new();
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.add_other(&installation());
    seam.script_health(vec![health_ok(VERSION)]);
    let failure =
        activate(&requested(), &seam).expect_err("non-regular install");
    assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLATION_INVALID);

    let seam = activated_seam();
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    seam.add_file(&rollback_path, b"tampered".to_vec());
    seam.script_health(vec![health_ok(VERSION)]);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("digest mismatch");
    assert_eq!(failure.code(), SELF_ROLLBACK_DIGEST_MISMATCH);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));

    let seam = activated_seam();
    seam.add_file(&seam.record_path(&state()), b"[]".to_vec());
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("invalid record");
    assert_eq!(failure.code(), SELF_ROLLBACK_STATE_INVALID);

    let seam = activated_seam();
    let wrong_installation = PathBuf::from("elsewhere").join("siralos.exe");
    let wrong: &'static Path = Box::leak(wrong_installation.into_boxed_path());
    let state_static: &'static Path = Box::leak(state().into_boxed_path());
    let request =
        RollbackRequest::new(wrong, state_static).with_run_id(ROLLBACK_RUN);
    let failure = rollback(&request, &seam).expect_err("other installation");
    assert_eq!(failure.code(), SELF_ROLLBACK_MISSING);
    assert_eq!(failure.detail(), "no rollback image is recorded");

    let seam = activated_seam();
    let mut tampered = seam.record(&state());
    tampered["installed_file"] = json!("other.exe");
    seam.add_file(
        &seam.record_path(&state()),
        serde_json::to_vec(&tampered).expect("tampered record"),
    );
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("tampered target");
    assert_eq!(failure.code(), SELF_ROLLBACK_TARGET_MISMATCH);

    let seam = activated_seam();
    seam.script_health(vec![health_ok(VERSION)]);
    rollback(&rollback_request(ROLLBACK_RUN), &seam).expect("first rollback");
    let failure = rollback(&rollback_request("run-rollback-2"), &seam)
        .expect_err("rollback image already consumed");
    assert_eq!(failure.code(), SELF_ROLLBACK_MISSING);
    assert_eq!(failure.detail(), "the recorded rollback image is missing");
}

#[test]
fn rollback_health_failure_restores_the_current_installation() {
    let seam = activated_seam();
    seam.script_health(vec![health_err()]);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("rollback health failure");
    assert_eq!(failure.code(), SELF_ROLLBACK_HEALTH_FAILED);
    assert_eq!(
        failure.detail(),
        "the rollback image failed its health check and the current installation is back"
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let failed_rollback = installation()
        .with_file_name("siralos.exe.failed-rollback-run-rollback");
    assert_eq!(seam.bytes(&failed_rollback).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "rollback_reverted");
}

#[test]
fn a_later_activation_retains_the_older_rollback_image() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);
    activate(&requested(), &seam).expect("first activation");
    let first_rollback =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(seam.exists(&first_rollback));

    let next = b"next-candidate-bytes";
    stage(&stage_dir(), &seam, "build-run-2", next);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);
    let request = ActivateRequest::new(
        Box::leak(installation().into_boxed_path()),
        Box::leak(state().into_boxed_path()),
    )
    .with_stage(Box::leak(stage_dir().into_boxed_path()))
    .with_run_id("run-activate-2");
    activate(&request, &seam).expect("second activation");
    assert_eq!(
        seam.bytes(&first_rollback).as_deref(),
        Some(PREVIOUS),
        "older rollback image retained"
    );
    let second_rollback =
        installation().with_file_name("siralos.exe.rollback-run-activate-2");
    assert_eq!(seam.bytes(&second_rollback).as_deref(), Some(CANDIDATE));
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(next.as_slice()));
    assert_eq!(seam.record(&state())["run_id"], "run-activate-2");
}

/// A real-filesystem seam with a scripted process health check.
struct RealFilesSeam {
    health: RefCell<VecDeque<Result<HealthReport, SeamFault>>>,
}

impl ActivateSeam for RealFilesSeam {
    fn file_state(&self, path: &Path) -> Result<FileState, SeamFault> {
        HostSeam.file_state(path)
    }

    fn is_directory(&self, path: &Path) -> Result<bool, SeamFault> {
        HostSeam.is_directory(path)
    }

    fn read_bounded(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, SeamFault> {
        HostSeam.read_bounded(path, max_bytes)
    }

    fn hash_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        HostSeam.hash_file(path, max_bytes)
    }

    fn copy_new(
        &self,
        source: &Path,
        destination: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        HostSeam.copy_new(source, destination, max_bytes)
    }

    fn write_atomic(
        &self,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), SeamFault> {
        HostSeam.write_atomic(path, bytes)
    }

    fn commit_journal(
        &self,
        path: &Path,
        expected: Option<&[u8]>,
        bytes: &[u8],
    ) -> Result<(), JournalWriteFault> {
        HostSeam.commit_journal(path, expected, bytes)
    }

    fn list_images(
        &self,
        directory: &Path,
    ) -> Result<Vec<PathBuf>, SeamFault> {
        HostSeam.list_images(directory)
    }

    fn remove_image(&self, path: &Path) -> Result<(), SeamFault> {
        HostSeam.remove_image(path)
    }

    fn install_launcher_entry(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        HostSeam.install_launcher_entry(source, destination)
    }

    fn rename_new(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        HostSeam.rename_new(source, destination)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), SeamFault> {
        HostSeam.create_dir_all(path)
    }

    fn installation_key(
        &self,
        installation: &Path,
    ) -> Result<String, SeamFault> {
        HostSeam.installation_key(installation)
    }

    fn stage_directories(
        &self,
        root: &Path,
    ) -> Result<Vec<(PathBuf, SystemTime)>, SeamFault> {
        HostSeam.stage_directories(root)
    }

    fn health(
        &self,
        _binary: &Path,
        _workspace: &Path,
        _home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        self.health.borrow_mut().pop_front().unwrap_or_else(health_err)
    }
}

fn scratch(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "siralos-self-activate-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

#[test]
fn real_filesystem_swap_installs_candidate_and_rollback_restores_previous() {
    let root = scratch("real-swap");
    let install_dir = root.join("install");
    let stage_root = root.join("stage");
    let state_dir = root.join("state");
    std::fs::create_dir_all(&install_dir).expect("install dir");
    std::fs::create_dir_all(stage_root.join("build").join("release"))
        .expect("stage dirs");
    let exe_name = format!("siralos{}", std::env::consts::EXE_SUFFIX);
    let installed = install_dir.join(&exe_name);
    let rollback_name = format!("{exe_name}.rollback-run-real-activate");
    let staged_name = format!("{exe_name}.staged-run-real-activate");
    let failed_name = format!("{exe_name}.failed-run-real-rollback");
    let candidate = candidate_path(&stage_root);
    std::fs::write(&installed, PREVIOUS).expect("previous write");
    std::fs::write(&candidate, CANDIDATE).expect("candidate write");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": "build-run-real",
        "status": "ok",
        "candidate_digest": digest(CANDIDATE),
        "version": VERSION,
        "candidate_bytes": CANDIDATE.len(),
        "health": {"version": true, "help": true, "headless": true},
    });
    std::fs::write(
        stage_root.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    let seam = RealFilesSeam {
        health: RefCell::new(VecDeque::from([
            health_ok(VERSION),
            health_ok(VERSION),
        ])),
    };
    let request = ActivateRequest::new(&installed, &state_dir)
        .with_stage(&stage_root)
        .with_run_id("run-real-activate");
    let success = activate(&request, &seam).expect("real activation");
    assert_eq!(success.candidate_digest(), digest(CANDIDATE));
    assert_eq!(success.previous_digest(), digest(PREVIOUS));
    assert_eq!(std::fs::read(&installed).expect("installed"), CANDIDATE);
    let rollback_path = install_dir.join(&rollback_name);
    assert_eq!(std::fs::read(&rollback_path).expect("rollback"), PREVIOUS);
    assert_eq!(std::fs::read(&candidate).expect("stage candidate"), CANDIDATE);
    let key = HostSeam.installation_key(&installed).expect("installation key");
    let record_path =
        state_dir.join("self").join(format!("installation-{key}.json"));
    let record: Value =
        serde_json::from_slice(&std::fs::read(record_path).expect("record"))
            .expect("record JSON");
    assert_eq!(record["status"], "activated");
    assert_eq!(record["rollback_image"], json!(rollback_name));
    let staged = install_dir.join(&staged_name);
    assert!(!staged.exists());

    seam.health.borrow_mut().push_back(health_ok(VERSION));
    let rollback_request = RollbackRequest::new(&installed, &state_dir)
        .with_run_id("run-real-rollback");
    rollback(&rollback_request, &seam).expect("real rollback");
    assert_eq!(std::fs::read(&installed).expect("restored"), PREVIOUS);
    assert!(!rollback_path.exists());
    let failed = install_dir.join(&failed_name);
    assert_eq!(std::fs::read(&failed).expect("failed image"), CANDIDATE);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn real_filesystem_activate_and_rollback_leave_thread_files_byte_intact() {
    let root = scratch("real-swap-threads");
    let install_dir = root.join("install");
    let stage_root = root.join("stage");
    let state_dir = root.join("state");
    std::fs::create_dir_all(&install_dir).expect("install dir");
    std::fs::create_dir_all(stage_root.join("build").join("release"))
        .expect("stage dirs");
    let exe_name = format!("siralos{}", std::env::consts::EXE_SUFFIX);
    let installed = install_dir.join(&exe_name);
    std::fs::write(&installed, PREVIOUS).expect("previous write");
    std::fs::write(candidate_path(&stage_root), CANDIDATE)
        .expect("candidate write");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": "build-run-real-threads",
        "status": "ok",
        "candidate_digest": digest(CANDIDATE),
        "version": VERSION,
        "candidate_bytes": CANDIDATE.len(),
        "health": {"version": true, "help": true, "headless": true},
    });
    std::fs::write(
        stage_root.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    let thread_dir = state_dir
        .join("threads")
        .join("v1")
        .join("workspace-fingerprint")
        .join("authority-fingerprint");
    std::fs::create_dir_all(&thread_dir).expect("thread dir");
    let sentinels = [
        ("active.json", b"{\"schema\":1,\"kind\":\"siralos-conversation-thread-active\",\"thread_id\":\"t1\"}".to_vec()),
        ("t1.json", b"{\"thread\":\"payload\"}".to_vec()),
        ("t1.claim", b"{\"claim\":true}".to_vec()),
        ("quarantine-old.json", b"quarantined".to_vec()),
    ];
    for (name, bytes) in &sentinels {
        std::fs::write(thread_dir.join(name), bytes).expect("thread sentinel");
    }
    let seam = RealFilesSeam {
        health: RefCell::new(VecDeque::from([
            health_ok(VERSION),
            health_ok(VERSION),
            health_ok(VERSION),
        ])),
    };
    let request = ActivateRequest::new(&installed, &state_dir)
        .with_stage(&stage_root)
        .with_run_id("run-real-activate-threads");
    activate(&request, &seam).expect("real activation");
    for (name, bytes) in &sentinels {
        assert_eq!(
            std::fs::read(thread_dir.join(name))
                .expect("activation kept thread file"),
            *bytes,
            "{name}"
        );
    }
    let rollback_request = RollbackRequest::new(&installed, &state_dir)
        .with_run_id("run-real-rollback-threads");
    rollback(&rollback_request, &seam).expect("real rollback");
    for (name, bytes) in &sentinels {
        assert_eq!(
            std::fs::read(thread_dir.join(name))
                .expect("rollback kept thread file"),
            *bytes,
            "{name}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn activation_without_a_stage_uses_the_successful_stage_under_state() {
    let root = scratch("default-stage");
    let install_dir = root.join("install");
    let state_dir = root.join("state");
    let stage_root = state_dir.join("self").join("build-run-1");
    std::fs::create_dir_all(&install_dir).expect("install dir");
    std::fs::create_dir_all(stage_root.join("build").join("release"))
        .expect("stage dirs");
    let exe = format!("siralos{}", std::env::consts::EXE_SUFFIX);
    let installed = install_dir.join(&exe);
    std::fs::write(&installed, PREVIOUS).expect("previous write");
    std::fs::write(candidate_path(&stage_root), CANDIDATE)
        .expect("candidate write");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": "build-run-1",
        "status": "ok",
        "candidate_digest": digest(CANDIDATE),
        "version": VERSION,
        "candidate_bytes": CANDIDATE.len(),
    });
    std::fs::write(
        stage_root.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    let seam = RealFilesSeam {
        health: RefCell::new(VecDeque::from([
            health_ok(VERSION),
            health_ok(VERSION),
        ])),
    };
    let request = ActivateRequest::new(&installed, &state_dir)
        .with_run_id("run-default");
    activate(&request, &seam).expect("default stage activation");
    assert_eq!(std::fs::read(&installed).expect("installed"), CANDIDATE);
    let rollback = install_dir.join(format!("{exe}.rollback-run-default"));
    assert_eq!(std::fs::read(&rollback).expect("rollback"), PREVIOUS);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn activation_without_a_stage_refuses_when_no_successful_stage_exists() {
    let root = scratch("no-stage");
    let install_dir = root.join("install");
    let state_dir = root.join("state");
    std::fs::create_dir_all(&install_dir).expect("install dir");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let installed =
        install_dir.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&installed, PREVIOUS).expect("previous write");
    let seam = RealFilesSeam { health: RefCell::new(VecDeque::new()) };
    let request = ActivateRequest::new(&installed, &state_dir)
        .with_run_id("run-missing-stage");
    let failure = activate(&request, &seam).expect_err("no stage");
    assert_eq!(failure.code(), super::SELF_ACTIVATE_STAGE_NOT_FOUND);
    assert_eq!(std::fs::read(&installed).expect("installed"), PREVIOUS);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn host_seam_refuses_to_rename_over_an_existing_destination() {
    let root = scratch("rename-new");
    let source = root.join("source.bin");
    let destination = root.join("destination.bin");
    std::fs::write(&source, b"source-bytes").expect("source write");
    std::fs::write(&destination, b"newer-object").expect("destination write");
    assert!(HostSeam.rename_new(&source, &destination).is_err());
    assert_eq!(std::fs::read(&source).expect("source"), b"source-bytes");
    assert_eq!(
        std::fs::read(&destination).expect("destination"),
        b"newer-object"
    );
    assert!(HostSeam.copy_new(&source, &destination, 1024).is_err());
    assert_eq!(
        std::fs::read(&destination).expect("destination"),
        b"newer-object"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn activation_reports_staging_state_pending_and_record_update_failures() {
    let mut seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION)]);
    seam.fail_copy = true;
    let failure = activate(&requested(), &seam).expect_err("copy failure");
    assert_eq!(failure.code(), SELF_ACTIVATE_STAGE_FAILED);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    assert!(seam.bytes(&seam.record_path(&state())).is_none());
    assert_eq!(seam.log(), vec!["health"]);

    let mut seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION)]);
    seam.fail_write_on = Some(1);
    let failure = activate(&requested(), &seam).expect_err("record write");
    assert_eq!(failure.code(), SELF_ACTIVATE_STATE_FAILED);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    assert!(seam.bytes(&seam.record_path(&state())).is_none());
    let staged =
        installation().with_file_name("siralos.exe.staged-run-activate");
    assert_eq!(seam.bytes(&staged).as_deref(), Some(CANDIDATE));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(!seam.exists(&rollback_path));
    assert_eq!(seam.log(), vec!["health", "copy"]);

    let mut seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);
    seam.fail_write_on = Some(2);
    let failure = activate(&requested(), &seam).expect_err("record update");
    assert_eq!(failure.code(), SELF_ACTIVATE_RECORD_FAILED);
    assert_eq!(
        failure.detail(),
        "the candidate is installed and healthy but the installation record could not be updated"
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "pending");

    let mut seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_err()]);
    seam.fail_write_on = Some(2);
    let failure = activate(&requested(), &seam).expect_err("restore record");
    assert_eq!(failure.code(), SELF_ACTIVATE_RECORD_FAILED);
    assert_eq!(
        failure.detail(),
        "the previous installation is back but the installation record could not be updated"
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    let failed_path =
        installation().with_file_name("siralos.exe.failed-run-activate");
    assert_eq!(seam.bytes(&failed_path).as_deref(), Some(CANDIDATE));
    assert_eq!(seam.record(&state())["status"], "pending");
}

#[test]
fn activation_refuses_a_missing_installation_file() {
    let seam = FakeSeam::new();
    stage(&stage_dir(), &seam, "build-run-1", CANDIDATE);
    let failure = activate(&requested(), &seam).expect_err("missing install");
    assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLATION_INVALID);
    assert!(seam.log().is_empty());
}

#[test]
fn rollback_reports_state_swap_and_record_update_failures() {
    let mut seam = activated_seam();
    seam.script_health(vec![health_ok(VERSION)]);
    seam.fail_write_on = Some(3);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("state write failure");
    assert_eq!(failure.code(), SELF_ROLLBACK_STATE_FAILED);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "activated");

    let mut seam = activated_seam();
    seam.script_health(vec![health_ok(VERSION)]);
    seam.fail_rename_on = Some(3);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("first rollback rename failure");
    assert_eq!(failure.code(), SELF_ROLLBACK_SWAP_FAILED);
    assert_eq!(failure.detail(), "the current installation was left in place");
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "activated");

    let mut seam = activated_seam();
    seam.fail_rename_on = Some(4);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("second rollback rename failure");
    assert_eq!(failure.code(), SELF_ROLLBACK_SWAP_FAILED);
    assert_eq!(failure.detail(), "the current installation was left in place");
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let failed_path =
        installation().with_file_name("siralos.exe.failed-run-rollback");
    assert!(!seam.exists(&failed_path));
    assert_eq!(seam.bytes(&rollback_path).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "activated");

    let mut seam = activated_seam();
    seam.script_health(vec![health_err()]);
    seam.fail_write_on = Some(4);
    let failure = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect_err("rollback record update failure");
    assert_eq!(failure.code(), SELF_ROLLBACK_RECORD_FAILED);
    assert_eq!(
        failure.detail(),
        "the rollback image failed its health check and the current installation is back but the installation record could not be updated"
    );
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(CANDIDATE));
    let failed_rollback = installation()
        .with_file_name("siralos.exe.failed-rollback-run-rollback");
    assert_eq!(seam.bytes(&failed_rollback).as_deref(), Some(PREVIOUS));
    assert_eq!(seam.record(&state())["status"], "rollback_pending");
}

#[test]
fn rollback_restores_a_recorded_rollback_image_when_the_installation_is_absent()
 {
    let seam = activated_seam();
    seam.files.borrow_mut().remove(&installation());
    seam.script_health(vec![health_ok(VERSION)]);
    let success = rollback(&rollback_request(ROLLBACK_RUN), &seam)
        .expect("explicit crash-window rollback");
    assert_eq!(success.failed_image(), None);
    assert_eq!(seam.bytes(&installation()).as_deref(), Some(PREVIOUS));
    let rollback_path =
        installation().with_file_name("siralos.exe.rollback-run-activate");
    assert!(!seam.exists(&rollback_path));
    assert_eq!(seam.record(&state())["status"], "rolled_back");
}

#[test]
fn hermetic_default_stage_discovery_uses_the_injected_seam() {
    let seam = FakeSeam::new();
    seam.add_file(&installation(), PREVIOUS.to_vec());
    let stage_root = state().join("self").join("build-run-1");
    stage(&stage_root, &seam, "build-run-1", CANDIDATE);
    seam.script_health(vec![health_ok(VERSION), health_ok(VERSION)]);
    let request = ActivateRequest::new(
        Box::leak(installation().into_boxed_path()),
        Box::leak(state().into_boxed_path()),
    )
    .with_run_id(RUN);
    let success = activate(&request, &seam).expect("default stage activation");
    assert_eq!(success.candidate_digest(), digest(CANDIDATE));
    assert_eq!(seam.record(&state())["status"], "activated");
}

#[cfg(windows)]
#[test]
fn real_windows_swap_of_a_running_system_copy_uses_rename_aside() {
    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let ping = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("ping.exe"))
        .expect("SystemRoot is set on Windows");
    let previous = std::fs::read(&ping).expect("ping bytes");
    let candidate = CANDIDATE;
    let root = scratch("real-running");
    let install_dir = root.join("install");
    let stage_root = root.join("stage");
    let state_dir = root.join("state");
    std::fs::create_dir_all(&install_dir).expect("install dir");
    std::fs::create_dir_all(stage_root.join("build").join("release"))
        .expect("stage dirs");
    let exe = format!("siralos{}", std::env::consts::EXE_SUFFIX);
    let installed = install_dir.join(&exe);
    let staged_candidate = candidate_path(&stage_root);
    std::fs::write(&installed, &previous).expect("previous write");
    std::fs::write(&staged_candidate, candidate).expect("candidate write");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": "build-run-running",
        "status": "ok",
        "candidate_digest": sha256_hex(candidate),
        "version": "0.1.0",
        "candidate_bytes": candidate.len(),
    });
    std::fs::write(
        stage_root.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    let mut command = std::process::Command::new(&installed);
    command
        .args(["-t", "127.0.0.1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let child = command.spawn().expect("running system copy");
    let mut running = Running(child);
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(
        running.0.try_wait().expect("status").is_none(),
        "the installed copy stays running"
    );
    let probe = root.join("rename-over-probe.bin");
    std::fs::write(&probe, b"probe").expect("probe write");
    let error = std::fs::rename(&probe, &installed)
        .expect_err("rename over the running image must be refused");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(&probe).expect("probe"), b"probe");

    let seam = RealFilesSeam {
        health: RefCell::new(VecDeque::from([
            health_ok(VERSION),
            health_ok(VERSION),
        ])),
    };
    let request = ActivateRequest::new(&installed, &state_dir)
        .with_stage(&stage_root)
        .with_run_id("run-real-running");
    let success =
        activate(&request, &seam).expect("activation of running image");
    assert_eq!(success.candidate_digest(), sha256_hex(candidate));
    assert_eq!(std::fs::read(&installed).expect("installed"), candidate);
    let rollback_path =
        install_dir.join(format!("{exe}.rollback-run-real-running"));
    assert_eq!(std::fs::read(&rollback_path).expect("rollback"), previous);
    let remove_error = std::fs::remove_file(&rollback_path)
        .expect_err("deleting the running image must be refused");
    assert_eq!(remove_error.kind(), std::io::ErrorKind::PermissionDenied);
    drop(running);
    let _ = std::fs::remove_dir_all(&root);
}
