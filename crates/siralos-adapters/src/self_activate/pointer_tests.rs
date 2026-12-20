//! Real-filesystem tests for the stable launcher installation journal,
//! pointer activation and rollback, image publish, selection, garbage
//! collection, install, and launcher-owned recovery.
//!
//! Every test works in a fresh temporary root; no repository target binary
//! is read or replaced. The health check is scripted through a seam that
//! delegates every file effect to [HostSeam].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::SystemTime;

use serde_json::json;
use siralos_core::identity::sha256_hex;

use super::effects::{
    ActivateSeam, FileFacts, FileState, HostSeam, JournalWriteFault,
};
use super::journal::{
    Journal, JournalSlot, image_file_name, image_path, images_dir,
    journal_path,
};
use super::launch::{
    self as launch, LaunchOutcome, LaunchProcess, SELF_LAUNCH_HEALTH_FAILED,
    SELF_LAUNCH_JOURNAL_CONFLICT, SELF_LAUNCH_JOURNAL_FAILED,
    SELF_LAUNCH_ROLLBACK_MISSING, SpawnOutcome,
};
use super::{
    ActivateRequest, InstallRequest, PublishError, PublishOutcome,
    RollbackRequest, SELF_ACTIVATE_CANDIDATE_INVALID,
    SELF_ACTIVATE_DIGEST_MISMATCH, SELF_ACTIVATE_HEALTH_FAILED,
    SELF_ACTIVATE_IMAGE_FAILED, SELF_ACTIVATE_IMAGE_INVALID,
    SELF_ACTIVATE_INSTALLATION_INVALID, SELF_ACTIVATE_JOURNAL_CONFLICT,
    SELF_ACTIVATE_JOURNAL_FAILED, SELF_ACTIVATE_RECEIPT_INVALID,
    SELF_ACTIVATE_STAGE_INVALID, SELF_ACTIVATE_STAGE_NOT_FOUND,
    SELF_ACTIVATE_STATE_INVALID, SELF_ACTIVATE_VERSION_MISMATCH,
    SELF_INSTALL_ENTRY_FAILED, SELF_INSTALL_ENTRY_RUNNING,
    SELF_INSTALL_STATE_INVALID, SELF_ROLLBACK_DIGEST_MISMATCH,
    SELF_ROLLBACK_HEALTH_FAILED, SELF_ROLLBACK_IMAGE_INVALID,
    SELF_ROLLBACK_INSTALLATION_INVALID, SELF_ROLLBACK_JOURNAL_CONFLICT,
    SELF_ROLLBACK_JOURNAL_FAILED, SELF_ROLLBACK_MISSING,
    SELF_ROLLBACK_STATE_INVALID, activate, install_launcher, publish_image,
    rollback,
};
use crate::atomic::stage_atomic;
use crate::self_build::{HealthReport, SeamFault, candidate_path};

const VERSION: &str = "0.1.0";

fn health_ok(version: &str) -> Result<HealthReport, SeamFault> {
    Ok(HealthReport { version: version.to_owned() })
}

fn health_err() -> Result<HealthReport, SeamFault> {
    Err(SeamFault::new("health"))
}

struct RecordingProcess {
    calls: RefCell<Vec<PathBuf>>,
}

impl LaunchProcess for RecordingProcess {
    fn start(
        &self,
        image: &Path,
        _args: &[std::ffi::OsString],
    ) -> SpawnOutcome {
        self.calls.borrow_mut().push(image.to_path_buf());
        SpawnOutcome::Exited(0)
    }
}

struct TestSeam {
    health: RefCell<VecDeque<Result<HealthReport, SeamFault>>>,
    health_calls: RefCell<Vec<PathBuf>>,
    fail_copy: Cell<bool>,
    partial_copy: Cell<bool>,
    fail_create_dir: Cell<bool>,
    fail_commit: Cell<bool>,
    conflict_commit: Cell<bool>,
    journal_calls: Cell<usize>,
    fail_entry: Cell<bool>,
    fail_list: Cell<bool>,
    fail_remove: RefCell<BTreeSet<PathBuf>>,
    copy_calls: Cell<usize>,
    removed: RefCell<Vec<PathBuf>>,
    entry_writes: Cell<usize>,
}

impl TestSeam {
    fn new() -> Self {
        Self {
            health: RefCell::new(VecDeque::new()),
            health_calls: RefCell::new(Vec::new()),
            fail_copy: Cell::new(false),
            partial_copy: Cell::new(false),
            fail_create_dir: Cell::new(false),
            fail_commit: Cell::new(false),
            conflict_commit: Cell::new(false),
            journal_calls: Cell::new(0),
            fail_entry: Cell::new(false),
            fail_list: Cell::new(false),
            fail_remove: RefCell::new(BTreeSet::new()),
            copy_calls: Cell::new(0),
            removed: RefCell::new(Vec::new()),
            entry_writes: Cell::new(0),
        }
    }

    fn script_health(&self, results: Vec<Result<HealthReport, SeamFault>>) {
        self.health.borrow_mut().extend(results);
    }

    fn health_calls(&self) -> Vec<PathBuf> {
        self.health_calls.borrow().clone()
    }

    fn fail_remove(&self, path: &Path) {
        self.fail_remove.borrow_mut().insert(path.to_path_buf());
    }
}

impl ActivateSeam for TestSeam {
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
        self.copy_calls.set(self.copy_calls.get() + 1);
        if self.fail_copy.get() {
            return Err(SeamFault::new("copy"));
        }
        if self.partial_copy.get() {
            let _ = std::fs::write(destination, b"partial-image-bytes");
            return Err(SeamFault::new("copy"));
        }
        HostSeam.copy_new(source, destination, max_bytes)
    }

    fn commit_journal(
        &self,
        path: &Path,
        expected: Option<&[u8]>,
        bytes: &[u8],
    ) -> Result<(), JournalWriteFault> {
        let call = self.journal_calls.get() + 1;
        self.journal_calls.set(call);
        if self.conflict_commit.get() {
            return Err(JournalWriteFault::Conflict);
        }
        let _ = call;
        if self.fail_commit.get() {
            return Err(JournalWriteFault::Failed);
        }
        HostSeam.commit_journal(path, expected, bytes)
    }

    fn list_images(
        &self,
        directory: &Path,
    ) -> Result<Vec<PathBuf>, SeamFault> {
        if self.fail_list.get() {
            return Err(SeamFault::new("list"));
        }
        HostSeam.list_images(directory)
    }

    fn remove_image(&self, path: &Path) -> Result<(), SeamFault> {
        if self.fail_remove.borrow().contains(path) {
            return Err(SeamFault::new("remove"));
        }
        HostSeam.remove_image(path)?;
        self.removed.borrow_mut().push(path.to_path_buf());
        Ok(())
    }

    fn install_launcher_entry(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        if self.fail_entry.get() {
            return Err(SeamFault::new("entry"));
        }
        HostSeam.install_launcher_entry(source, destination)?;
        self.entry_writes.set(self.entry_writes.get() + 1);
        Ok(())
    }

    fn rename_new(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), SeamFault> {
        HostSeam.rename_new(source, destination)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), SeamFault> {
        if self.fail_create_dir.get() {
            return Err(SeamFault::new("create_dir"));
        }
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
        binary: &Path,
        _workspace: &Path,
        _home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        self.health_calls.borrow_mut().push(binary.to_path_buf());
        self.health.borrow_mut().pop_front().unwrap_or_else(health_err)
    }
}

fn scratch(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "siralos-self-launch-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch root");
    root
}

fn write_stage_at(
    stage: &Path,
    candidate: &[u8],
    run_id: &str,
    version: &str,
    digest_override: Option<&str>,
) -> PathBuf {
    let candidate_file = candidate_path(stage);
    std::fs::create_dir_all(candidate_file.parent().expect("parent"))
        .expect("stage dirs");
    std::fs::write(&candidate_file, candidate).expect("candidate");
    let receipt = json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": run_id,
        "status": "ok",
        "candidate_digest": digest_override.unwrap_or(&sha256_hex(candidate)),
        "version": version,
        "candidate_bytes": candidate.len(),
    });
    std::fs::write(
        stage.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt write");
    stage.to_path_buf()
}

fn write_stage(
    root: &Path,
    candidate: &[u8],
    run_id: &str,
    version: &str,
    digest_override: Option<&str>,
) -> PathBuf {
    write_stage_at(
        &root.join("stage"),
        candidate,
        run_id,
        version,
        digest_override,
    )
}

struct Setup {
    root: PathBuf,
    entry: PathBuf,
    state: PathBuf,
    key: String,
    seam: TestSeam,
}

fn fresh_setup(label: &str) -> Setup {
    let root = scratch(label);
    let entry = root.join("install").join("siralos.exe");
    std::fs::create_dir_all(entry.parent().expect("parent"))
        .expect("install dir");
    std::fs::write(&entry, b"launcher-bytes").expect("entry");
    let state = root.join("state");
    let key = super::entry_key(&entry).expect("key");
    Setup { root, entry, state, key, seam: TestSeam::new() }
}

fn retired_record_path(setup: &Setup) -> PathBuf {
    setup.state.join("self").join(format!("installation-{}.json", setup.key))
}

fn initial_image(setup: &Setup, bytes: &[u8]) -> PathBuf {
    let stage = write_stage(&setup.root, bytes, "run-initial", VERSION, None);
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    // install_launcher refuses an entry that already equals the launcher
    // without a journal; a fresh install starts from a plain entry.
    std::fs::write(&setup.entry, bytes).expect("plain entry");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-initial");
    install_launcher(&request, &setup.seam).expect("initialized");
    // install_launcher_entry hardlinks the launcher when the volume allows it;
    // drop this fixture source so a test writing the entry cannot touch it.
    let _ = std::fs::remove_file(&launcher);
    image_path(&setup.state, &setup.key, &sha256_hex(bytes))
}

fn decode_journal(setup: &Setup) -> Journal {
    let bytes = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal bytes");
    Journal::decode(&bytes, &setup.key).expect("valid journal")
}

fn activate_request<'a>(
    setup: &'a Setup,
    stage: &'a Path,
) -> ActivateRequest<'a> {
    ActivateRequest::new(&setup.entry, &setup.state)
        .with_stage(stage)
        .with_run_id("run-activate")
}

#[test]
fn image_publish_is_exclusive_verifies_reuses_and_refuses_mismatch() {
    let root = scratch("publish");
    let source = root.join("source");
    std::fs::write(&source, b"image-bytes").expect("source");
    let digest = sha256_hex(b"image-bytes");
    let destination = root.join("images").join(image_file_name(&digest));
    std::fs::create_dir_all(destination.parent().expect("parent"))
        .expect("images dir");
    let seam = TestSeam::new();
    assert!(matches!(
        publish_image(&seam, &source, &destination, &digest, 11),
        Ok(PublishOutcome::Created)
    ));
    assert_eq!(seam.copy_calls.get(), 1);
    assert_eq!(std::fs::read(&destination).expect("image"), b"image-bytes");
    assert!(matches!(
        publish_image(&seam, &source, &destination, &digest, 11),
        Ok(PublishOutcome::Reused)
    ));
    assert_eq!(seam.copy_calls.get(), 1, "reuse does not copy");
    assert_eq!(std::fs::read(&destination).expect("image"), b"image-bytes");
    let other_digest = sha256_hex(b"other-bytes");
    let mismatched = root.join("images").join(image_file_name(&other_digest));
    std::fs::write(&mismatched, b"tampered").expect("tampered");
    assert!(matches!(
        publish_image(&seam, &source, &mismatched, &other_digest, 11),
        Err(PublishError::ImageInvalid)
    ));
    assert_eq!(seam.copy_calls.get(), 1);
    assert_eq!(std::fs::read(&mismatched).expect("tampered"), b"tampered");
    seam.fail_copy.set(true);
    let absent =
        root.join("images").join(image_file_name(&sha256_hex(b"absent")));
    assert!(matches!(
        publish_image(&seam, &source, &absent, &sha256_hex(b"absent"), 6),
        Err(PublishError::ImageFailed)
    ));
    assert!(!absent.exists());
    seam.fail_copy.set(false);
    let second_source = root.join("source-two");
    std::fs::write(&second_source, b"second-image").expect("source two");
    let second_digest = sha256_hex(b"second-image");
    let second_destination =
        root.join("images").join(image_file_name(&second_digest));
    seam.partial_copy.set(true);
    assert!(matches!(
        publish_image(
            &seam,
            &second_source,
            &second_destination,
            &second_digest,
            12,
        ),
        Err(PublishError::ImageFailed)
    ));
    assert!(
        !second_destination.exists(),
        "failed copy never reaches the digest path"
    );
    assert!(
        std::fs::read_dir(root.join("images"))
            .expect("images dir")
            .filter_map(Result::ok)
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .starts_with('.')),
        "failed copy cleans its partial temp"
    );
    seam.partial_copy.set(false);
    assert!(matches!(
        publish_image(
            &seam,
            &second_source,
            &second_destination,
            &second_digest,
            12,
        ),
        Ok(PublishOutcome::Created)
    ));
    assert_eq!(
        std::fs::read(&second_destination).expect("second image"),
        b"second-image"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn launch_selects_current_then_auto_commits_rollback_and_never_picks_unreferenced()
 {
    let setup = fresh_setup("selection");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let candidate = b"candidate-image-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    assert_eq!(success.candidate_digest(), sha256_hex(candidate));
    let old_digest = sha256_hex(old);
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    let candidate_path =
        image_path(&setup.state, &setup.key, &sha256_hex(candidate));
    let before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let process = RecordingProcess { calls: RefCell::new(Vec::new()) };
    let mut stderr = Vec::new();
    let outcome = launch::run_launch(
        &setup.state,
        &setup.key,
        &[],
        &setup.seam,
        &process,
        &mut stderr,
    );
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(*process.calls.borrow(), vec![candidate_path.clone()]);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        before
    );
    std::fs::write(&candidate_path, vec![b'X'; candidate.len()])
        .expect("corrupt");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let outcome = launch::run_launch(
        &setup.state,
        &setup.key,
        &[],
        &setup.seam,
        &process,
        &mut stderr,
    );
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: true });
    let notice = String::from_utf8(stderr).expect("utf8");
    assert!(
        notice.contains(&format!(
            "automatic rollback: restored version {VERSION} (sha256 {old_digest})"
        )),
        "{notice}"
    );
    assert_eq!(
        *process.calls.borrow(),
        vec![candidate_path, old_path.clone()]
    );
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert!(journal.rollback.is_none());
    let after_rollback = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    std::fs::write(&old_path, b"corrupt").expect("corrupt old");
    let unreferenced = b"unreferenced-image";
    std::fs::write(
        image_path(&setup.state, &setup.key, &sha256_hex(unreferenced)),
        unreferenced,
    )
    .expect("unreferenced image");
    let mut stderr = Vec::new();
    let outcome = launch::run_launch(
        &setup.state,
        &setup.key,
        &[],
        &setup.seam,
        &process,
        &mut stderr,
    );
    match outcome {
        LaunchOutcome::Refused { refusal, rolled_back } => {
            assert_eq!(refusal.code(), SELF_LAUNCH_ROLLBACK_MISSING);
            assert!(!rolled_back);
        }
        other => panic!("expected refusal, got {other:?}"),
    }
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(process.calls.borrow().len(), 2, "nothing new spawned");
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        after_rollback
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn journal_cas_serializes_commits_and_failed_writes_keep_the_old_journal() {
    let setup = fresh_setup("cas");
    let path = journal_path(&setup.state, &setup.key);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("root dir");
    let slot = |digest: &str| JournalSlot {
        digest: digest.to_owned(),
        bytes: 10,
        version: VERSION.to_owned(),
        run_id: "run-1".to_owned(),
    };
    let old = Journal {
        installation_key: setup.key.clone(),
        generation: 1,
        current: slot(&sha256_hex(b"one")),
        rollback: None,
    }
    .encode()
    .expect("old");
    let new_one = Journal {
        installation_key: setup.key.clone(),
        generation: 2,
        current: slot(&sha256_hex(b"two")),
        rollback: Some(slot(&sha256_hex(b"one"))),
    }
    .encode()
    .expect("new one");
    let new_two = Journal {
        installation_key: setup.key.clone(),
        generation: 2,
        current: slot(&sha256_hex(b"three")),
        rollback: Some(slot(&sha256_hex(b"one"))),
    }
    .encode()
    .expect("new two");
    HostSeam.commit_journal(&path, None, &old).expect("initial create");
    assert!(matches!(
        HostSeam.commit_journal(&path, None, &new_one),
        Err(JournalWriteFault::Conflict)
    ));
    HostSeam
        .commit_journal(&path, Some(&old), &new_one)
        .expect("first commit");
    assert!(matches!(
        HostSeam.commit_journal(&path, Some(&old), &new_two),
        Err(JournalWriteFault::Conflict)
    ));
    assert_eq!(std::fs::read(&path).expect("journal"), new_one);
    setup.seam.fail_commit.set(true);
    assert!(matches!(
        setup.seam.commit_journal(&path, Some(&new_one), &new_two),
        Err(JournalWriteFault::Failed)
    ));
    assert_eq!(std::fs::read(&path).expect("journal"), new_one);
    setup.seam.fail_commit.set(false);
    setup.seam.conflict_commit.set(true);
    assert!(matches!(
        setup.seam.commit_journal(&path, Some(&new_one), &new_two),
        Err(JournalWriteFault::Conflict)
    ));
    assert_eq!(std::fs::read(&path).expect("journal"), new_one);
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn journal_kill_points_leave_a_complete_old_or_new_journal() {
    let setup = fresh_setup("kill");
    let path = journal_path(&setup.state, &setup.key);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("root dir");
    let slot = |digest: &str| JournalSlot {
        digest: digest.to_owned(),
        bytes: 10,
        version: VERSION.to_owned(),
        run_id: "run-1".to_owned(),
    };
    let old = Journal {
        installation_key: setup.key.clone(),
        generation: 1,
        current: slot(&sha256_hex(b"old")),
        rollback: None,
    }
    .encode()
    .expect("old");
    let new = Journal {
        installation_key: setup.key.clone(),
        generation: 2,
        current: slot(&sha256_hex(b"new")),
        rollback: Some(slot(&sha256_hex(b"old"))),
    }
    .encode()
    .expect("new");
    HostSeam.commit_journal(&path, None, &old).expect("initial");
    let staged = stage_atomic(
        path.parent().expect("parent"),
        "journal.json",
        ".journal",
        &new,
        Some(0o600),
    )
    .expect("staged");
    let killed_before_rename = std::fs::read(&path).expect("journal");
    assert_eq!(killed_before_rename, old);
    assert_eq!(
        Journal::decode(&killed_before_rename, &setup.key)
            .expect("complete old"),
        Journal {
            installation_key: setup.key.clone(),
            generation: 1,
            current: slot(&sha256_hex(b"old")),
            rollback: None,
        }
    );
    drop(staged);
    HostSeam.commit_journal(&path, Some(&old), &new).expect("commit");
    let killed_after_rename = std::fs::read(&path).expect("journal");
    assert_eq!(killed_after_rename, new);
    let decoded = Journal::decode(&killed_after_rename, &setup.key)
        .expect("complete new");
    assert_eq!(decoded.generation, 2);
    assert_eq!(decoded.rollback.expect("rollback").digest, sha256_hex(b"old"));
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn pointer_activation_commits_a_new_generation_without_touching_the_entry() {
    let setup = fresh_setup("pointer-activate");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let entry_before = std::fs::read(&setup.entry).expect("entry");
    let candidate = b"candidate-image-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    assert_eq!(success.candidate_digest(), sha256_hex(candidate));
    assert_eq!(success.previous_digest(), sha256_hex(old));
    assert_eq!(success.rollback_image(), image_file_name(&sha256_hex(old)));
    let cleanup = success.cleanup();
    assert_eq!(cleanup.removed(), 0);
    assert_eq!(cleanup.failed(), 0);
    assert!(cleanup.complete());
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 2);
    assert_eq!(journal.current.digest, sha256_hex(candidate));
    assert_eq!(journal.current.run_id, "build-run-cand");
    assert_eq!(journal.rollback.expect("rollback").digest, sha256_hex(old));
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), entry_before);
    let health_calls = setup.seam.health_calls();
    assert_eq!(
        health_calls.last().expect("health"),
        &image_path(&setup.state, &setup.key, &sha256_hex(candidate))
    );
    assert!(!retired_record_path(&setup).exists());
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn pointer_activation_failures_leave_the_journal_unchanged() {
    let candidate = b"candidate-image-bytes";
    enum Failure {
        HealthError,
        HealthVersion,
        DigestMismatch,
        ExistingImageMismatch,
        CopyFailed,
        CreateDirFailed,
        JournalFailed,
        JournalConflict,
    }
    let cases = [
        (Failure::HealthError, SELF_ACTIVATE_HEALTH_FAILED),
        (Failure::HealthVersion, SELF_ACTIVATE_VERSION_MISMATCH),
        (Failure::DigestMismatch, SELF_ACTIVATE_DIGEST_MISMATCH),
        (Failure::ExistingImageMismatch, SELF_ACTIVATE_IMAGE_INVALID),
        (Failure::CopyFailed, SELF_ACTIVATE_IMAGE_FAILED),
        (Failure::CreateDirFailed, SELF_ACTIVATE_IMAGE_FAILED),
        (Failure::JournalFailed, SELF_ACTIVATE_JOURNAL_FAILED),
        (Failure::JournalConflict, SELF_ACTIVATE_JOURNAL_CONFLICT),
    ];
    for (case, expected) in cases {
        let setup = fresh_setup("pointer-fail");
        let old = b"old-image-bytes";
        initial_image(&setup, old);
        let journal_before =
            std::fs::read(journal_path(&setup.state, &setup.key))
                .expect("journal");
        let mut stage = write_stage(
            &setup.root,
            candidate,
            "build-run-cand",
            VERSION,
            None,
        );
        match case {
            Failure::HealthError => {
                setup.seam.script_health(vec![health_err()])
            }
            Failure::HealthVersion => {
                setup.seam.script_health(vec![health_ok("9.9.9")]);
            }
            Failure::DigestMismatch => {
                stage = write_stage(
                    &setup.root,
                    candidate,
                    "build-run-cand",
                    VERSION,
                    Some(&sha256_hex(b"different")),
                );
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
            Failure::ExistingImageMismatch => {
                let path = image_path(
                    &setup.state,
                    &setup.key,
                    &sha256_hex(candidate),
                );
                std::fs::create_dir_all(path.parent().expect("parent"))
                    .expect("images dir");
                std::fs::write(&path, b"tampered-image").expect("tampered");
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
            Failure::CopyFailed => {
                setup.seam.fail_copy.set(true);
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
            Failure::CreateDirFailed => {
                setup.seam.fail_create_dir.set(true);
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
            Failure::JournalFailed => {
                setup.seam.fail_commit.set(true);
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
            Failure::JournalConflict => {
                setup.seam.conflict_commit.set(true);
                setup.seam.script_health(vec![health_ok(VERSION)]);
            }
        }
        let failure = activate(&activate_request(&setup, &stage), &setup.seam)
            .expect_err("activation refused");
        assert_eq!(failure.code(), expected);
        assert_eq!(
            std::fs::read(journal_path(&setup.state, &setup.key))
                .expect("journal"),
            journal_before,
            "journal changed after failure"
        );
        let journal = decode_journal(&setup);
        assert_eq!(journal.generation, 1);
        assert_eq!(journal.current.digest, sha256_hex(old));
        assert!(journal.rollback.is_none());
        assert_eq!(
            std::fs::read(&setup.entry).expect("entry"),
            b"launcher-bytes"
        );
        let _ = std::fs::remove_dir_all(&setup.root);
    }
}

#[test]
fn pointer_rollback_restores_the_recorded_image_and_refuses_missing_or_unhealthy()
 {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("pointer-rollback");
    initial_image(&setup, old);
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    let entry_before = std::fs::read(&setup.entry).expect("entry");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let rollback_request = RollbackRequest::new(&setup.entry, &setup.state)
        .with_run_id("run-rollback");
    let success =
        rollback(&rollback_request, &setup.seam).expect("rolled back");
    assert_eq!(success.restored_digest(), sha256_hex(old));
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, sha256_hex(old));
    assert!(journal.rollback.is_none());
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), entry_before);
    assert_eq!(
        setup.seam.health_calls().last().expect("health"),
        &image_path(&setup.state, &setup.key, &sha256_hex(old))
    );
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let failure = rollback(&rollback_request, &setup.seam)
        .expect_err("no rollback image");
    assert_eq!(failure.code(), SELF_ROLLBACK_MISSING);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("pointer-rollback-health");
    let rollback_request = RollbackRequest::new(&setup.entry, &setup.state)
        .with_run_id("run-rollback");
    initial_image(&setup, old);
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    setup.seam.script_health(vec![health_err()]);
    let failure =
        rollback(&rollback_request, &setup.seam).expect_err("health failed");
    assert_eq!(failure.code(), SELF_ROLLBACK_HEALTH_FAILED);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let journal = decode_journal(&setup);
    assert_eq!(journal.current.digest, sha256_hex(candidate));
    assert_eq!(journal.rollback.expect("rollback").digest, sha256_hex(old));
    let old_path = image_path(&setup.state, &setup.key, &sha256_hex(old));
    std::fs::write(&old_path, vec![b'Y'; old.len()])
        .expect("corrupt rollback");
    let failure =
        rollback(&rollback_request, &setup.seam).expect_err("digest mismatch");
    assert_eq!(failure.code(), SELF_ROLLBACK_DIGEST_MISMATCH);
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("pointer-rollback-journal");
    let rollback_request = RollbackRequest::new(&setup.entry, &setup.state)
        .with_run_id("run-rollback");
    initial_image(&setup, old);
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    setup.seam.conflict_commit.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let failure = rollback(&rollback_request, &setup.seam)
        .expect_err("journal conflict");
    assert_eq!(failure.code(), SELF_ROLLBACK_JOURNAL_CONFLICT);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    setup.seam.conflict_commit.set(false);
    setup.seam.fail_commit.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let failure =
        rollback(&rollback_request, &setup.seam).expect_err("journal failed");
    assert_eq!(failure.code(), SELF_ROLLBACK_JOURNAL_FAILED);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    assert_eq!(
        decode_journal(&setup).generation,
        2,
        "journal generation unchanged on failure"
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn garbage_collection_keeps_referenced_images_and_reports_failures_truthfully()
{
    let setup = fresh_setup("gc");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let unref_one = b"unreferenced-one";
    let unref_two = b"unreferenced-two";
    let one_path =
        image_path(&setup.state, &setup.key, &sha256_hex(unref_one));
    let two_path =
        image_path(&setup.state, &setup.key, &sha256_hex(unref_two));
    std::fs::write(&one_path, unref_one).expect("unref one");
    std::fs::write(&two_path, unref_two).expect("unref two");
    let junk = images_dir(&setup.state, &setup.key).join("notes.txt");
    std::fs::write(&junk, b"keep me").expect("junk");
    setup.seam.fail_remove(&two_path);
    let candidate = b"candidate-image-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    let cleanup = success.cleanup();
    assert_eq!(cleanup.removed(), 1);
    assert_eq!(cleanup.failed(), 1);
    assert!(cleanup.complete());
    let line = success.summary_line();
    assert!(
        line.contains("cleanup incomplete: 1 image(s) not removed, 1 removed"),
        "{line}"
    );
    assert!(!one_path.exists(), "unreferenced image removed");
    assert!(two_path.exists(), "failed removal retained");
    assert!(junk.exists(), "unrelated regular file left untouched");
    assert!(image_path(&setup.state, &setup.key, &sha256_hex(old)).exists());
    assert!(
        image_path(&setup.state, &setup.key, &sha256_hex(candidate)).exists()
    );
    setup.seam.fail_remove.borrow_mut().clear();
    let next = b"next-candidate-bytes";
    let stage = {
        let _ = std::fs::remove_dir_all(setup.root.join("stage"));
        write_stage(&setup.root, next, "build-run-next", VERSION, None)
    };
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated next");
    let cleanup = success.cleanup();
    assert_eq!(cleanup.failed(), 0);
    assert_eq!(cleanup.removed(), 2, "failed image plus superseded rollback");
    assert!(
        success.summary_line().contains("2 unreferenced image(s) removed")
    );
    assert!(!two_path.exists());
    assert!(!image_path(&setup.state, &setup.key, &sha256_hex(old)).exists());
    assert!(
        image_path(&setup.state, &setup.key, &sha256_hex(candidate)).exists()
    );
    assert!(image_path(&setup.state, &setup.key, &sha256_hex(next)).exists());
    let dir_entry = images_dir(&setup.state, &setup.key)
        .join(image_file_name(&sha256_hex(b"directory-entry")));
    std::fs::create_dir_all(&dir_entry).expect("directory entry");
    let stale_temp = images_dir(&setup.state, &setup.key).join(format!(
        ".{}.partial-1-2-3",
        image_file_name(&sha256_hex(b"stale-publish"))
    ));
    std::fs::write(&stale_temp, b"stale partial").expect("stale temp");
    let stage = {
        let _ = std::fs::remove_dir_all(setup.root.join("stage"));
        write_stage(
            &setup.root,
            b"dir-candidate",
            "build-run-dir",
            VERSION,
            None,
        )
    };
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated with non-regular leftovers");
    let cleanup = success.cleanup();
    assert!(cleanup.complete());
    assert_eq!(cleanup.failed(), 1, "non-regular unreferenced entry reported");
    assert_eq!(
        cleanup.removed(),
        2,
        "superseded image and stale publish temp removed"
    );
    assert!(dir_entry.exists());
    assert!(!stale_temp.exists(), "stale publish temp removed");
    assert!(junk.exists(), "unrelated regular file still untouched");
    assert!(
        success
            .summary_line()
            .contains("cleanup incomplete: 1 image(s) not removed")
    );
    setup.seam.fail_list.set(true);
    let stage = {
        let _ = std::fs::remove_dir_all(setup.root.join("stage"));
        write_stage(
            &setup.root,
            b"third-candidate",
            "build-run-third",
            VERSION,
            None,
        )
    };
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let success = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated third");
    let cleanup = success.cleanup();
    assert!(!cleanup.complete());
    assert!(success.summary_line().contains("cleanup could not be checked"));
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn launcher_recovery_commits_rollback_without_needing_the_current_image() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("recovery");
    initial_image(&setup, old);
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    let current_path =
        image_path(&setup.state, &setup.key, &sha256_hex(candidate));
    std::fs::write(&current_path, b"broken-current").expect("corrupt current");
    let entry_before = std::fs::read(&setup.entry).expect("entry");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let selected =
        launch::recover_rollback(&setup.state, &setup.key, &setup.seam)
            .expect("rollback recovered");
    assert_eq!(selected.digest(), sha256_hex(old));
    assert_eq!(
        selected.path(),
        image_path(&setup.state, &setup.key, &sha256_hex(old)).as_path()
    );
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, sha256_hex(old));
    assert!(journal.rollback.is_none());
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), entry_before);
    assert_eq!(
        setup.seam.health_calls().last().expect("health"),
        &image_path(&setup.state, &setup.key, &sha256_hex(old))
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("recovery-health");
    initial_image(&setup, old);
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(&activate_request(&setup, &stage), &setup.seam)
        .expect("activated");
    std::fs::write(
        image_path(&setup.state, &setup.key, &sha256_hex(candidate)),
        b"broken-current",
    )
    .expect("corrupt current");
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    setup.seam.script_health(vec![health_err()]);
    let refusal =
        launch::recover_rollback(&setup.state, &setup.key, &setup.seam)
            .expect_err("health failed");
    assert_eq!(refusal.code(), SELF_LAUNCH_HEALTH_FAILED);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    setup.seam.conflict_commit.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let refusal =
        launch::recover_rollback(&setup.state, &setup.key, &setup.seam)
            .expect_err("conflict");
    assert_eq!(refusal.code(), SELF_LAUNCH_JOURNAL_CONFLICT);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    setup.seam.conflict_commit.set(false);
    setup.seam.fail_commit.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let refusal =
        launch::recover_rollback(&setup.state, &setup.key, &setup.seam)
            .expect_err("journal failed");
    assert_eq!(refusal.code(), SELF_LAUNCH_JOURNAL_FAILED);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("recovery-missing");
    initial_image(&setup, old);
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let refusal =
        launch::recover_rollback(&setup.state, &setup.key, &setup.seam)
            .expect_err("no rollback");
    assert_eq!(refusal.code(), SELF_LAUNCH_ROLLBACK_MISSING);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn install_migrates_a_legacy_entry_creates_the_journal_and_collects_images() {
    let setup = fresh_setup("install");
    std::fs::write(&setup.entry, b"legacy-image").expect("legacy entry");
    let retired = retired_record_path(&setup);
    std::fs::create_dir_all(retired.parent().expect("retired parent"))
        .expect("retired record dir");
    let retired_bytes = b"retired installation record sentinel";
    std::fs::write(&retired, retired_bytes).expect("retired record");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-binary").expect("launcher");
    let digest = sha256_hex(b"legacy-image");
    let unreferenced = b"unreferenced-image";
    let unreferenced_path =
        image_path(&setup.state, &setup.key, &sha256_hex(unreferenced));
    std::fs::create_dir_all(unreferenced_path.parent().expect("parent"))
        .expect("images dir");
    std::fs::write(&unreferenced_path, unreferenced).expect("unreferenced");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-install");
    let success = install_launcher(&request, &setup.seam).expect("installed");
    assert_eq!(success.image_digest(), digest);
    assert_eq!(success.image_version(), VERSION);
    assert_eq!(success.image_run_id(), "run-install");
    assert!(success.entry_installed());
    assert!(!success.already_installed());
    assert_eq!(success.cleanup().expect("cleanup").removed(), 1);
    assert_eq!(
        std::fs::read(&setup.entry).expect("entry"),
        b"launcher-binary"
    );
    assert!(!unreferenced_path.exists());
    let image = image_path(&setup.state, &setup.key, &digest);
    assert_eq!(std::fs::read(&image).expect("image"), b"legacy-image");
    assert_eq!(setup.seam.health_calls().last().expect("health"), &image);
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 1);
    assert_eq!(journal.current.digest, digest);
    assert_eq!(journal.current.run_id, "run-install");
    assert!(journal.rollback.is_none());
    assert_eq!(
        std::fs::read(&retired).expect("retired record untouched"),
        retired_bytes,
        "migration never reads, writes, or deletes the retired record file"
    );
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let again = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-install-2");
    let success = install_launcher(&again, &setup.seam).expect("idempotent");
    assert!(success.already_installed());
    assert!(!success.entry_installed());
    assert_eq!(success.image_digest(), digest);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    assert_eq!(
        std::fs::read(&retired).expect("retired record still untouched"),
        retired_bytes
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn install_completes_a_launcher_journal_and_refuses_unsafe_entries() {
    let setup = fresh_setup("install-complete");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    std::fs::write(&setup.entry, b"legacy-entry-again").expect("legacy entry");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-complete");
    let success = install_launcher(&request, &setup.seam).expect("completed");
    assert!(success.entry_installed());
    assert!(!success.already_installed());
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), b"launcher-bytes");
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("install-running");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-binary").expect("launcher");
    let current = std::env::current_exe().expect("current exe");
    let request = InstallRequest::new(&current, &launcher, &setup.state)
        .with_run_id("run-running");
    let failure =
        install_launcher(&request, &setup.seam).expect_err("running entry");
    assert_eq!(failure.code(), SELF_INSTALL_ENTRY_RUNNING);
    assert!(!setup.state.exists(), "no state written before the refusal");
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("install-launcher-no-journal");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-no-journal");
    let failure = install_launcher(&request, &setup.seam)
        .expect_err("launcher without journal");
    assert_eq!(failure.code(), SELF_INSTALL_STATE_INVALID);
    assert!(!setup.state.exists());
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("install-entry-failed");
    std::fs::write(&setup.entry, b"legacy-image").expect("legacy entry");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-binary").expect("launcher");
    setup.seam.fail_entry.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-entry-failed");
    let failure = install_launcher(&request, &setup.seam)
        .expect_err("entry write failed");
    assert_eq!(failure.code(), SELF_INSTALL_ENTRY_FAILED);
    assert_eq!(decode_journal(&setup).generation, 1);
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), b"legacy-image");
    setup.seam.fail_entry.set(false);
    let retry = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-entry-retry");
    let success =
        install_launcher(&retry, &setup.seam).expect("retry completed");
    assert_eq!(
        std::fs::read(&setup.entry).expect("entry"),
        b"launcher-binary"
    );
    assert!(success.entry_installed());
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("install-stage");
    std::fs::remove_file(&setup.entry).expect("absent entry");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-binary").expect("launcher");
    let candidate = b"stage-candidate-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-stage", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-install-stage");
    let success =
        install_launcher(&request, &setup.seam).expect("stage install");
    assert_eq!(success.image_digest(), sha256_hex(candidate));
    assert_eq!(success.image_run_id(), "build-run-stage");
    assert_eq!(
        std::fs::read(&setup.entry).expect("entry"),
        b"launcher-binary"
    );
    let journal = decode_journal(&setup);
    assert_eq!(journal.current.digest, sha256_hex(candidate));
    assert_eq!(journal.current.run_id, "build-run-stage");
    assert!(journal.rollback.is_none());
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn invalid_journal_and_entry_states_are_refused() {
    let setup = fresh_setup("states");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let journal = journal_path(&setup.state, &setup.key);
    std::fs::write(&journal, b"{broken").expect("broken journal");
    let candidate = b"candidate-image-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    let failure = activate(&activate_request(&setup, &stage), &setup.seam)
        .expect_err("invalid journal");
    assert_eq!(failure.code(), SELF_ACTIVATE_STATE_INVALID);
    let failure = rollback(
        &RollbackRequest::new(&setup.entry, &setup.state)
            .with_run_id("run-rollback"),
        &setup.seam,
    )
    .expect_err("invalid journal rollback");
    assert_eq!(failure.code(), SELF_ROLLBACK_STATE_INVALID);
    assert_eq!(std::fs::read(&journal).expect("journal"), b"{broken");
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("init-existing");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    let request = InstallRequest::new(&setup.entry, &launcher, &setup.state)
        .with_run_id("run-second");
    let success = install_launcher(&request, &setup.seam)
        .expect("an existing journal is completed idempotently");
    assert!(success.already_installed());
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}
#[test]
fn two_concurrent_journal_commits_have_one_winner_and_one_typed_loser() {
    let setup = fresh_setup("cas-concurrent");
    let path = journal_path(&setup.state, &setup.key);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("root dir");
    let slot = |digest: &str| JournalSlot {
        digest: digest.to_owned(),
        bytes: 10,
        version: VERSION.to_owned(),
        run_id: "run-1".to_owned(),
    };
    let old = Journal {
        installation_key: setup.key.clone(),
        generation: 1,
        current: slot(&sha256_hex(b"one")),
        rollback: None,
    }
    .encode()
    .expect("old");
    let new_a = Journal {
        installation_key: setup.key.clone(),
        generation: 2,
        current: slot(&sha256_hex(b"two")),
        rollback: Some(slot(&sha256_hex(b"one"))),
    }
    .encode()
    .expect("new a");
    let new_b = Journal {
        installation_key: setup.key.clone(),
        generation: 2,
        current: slot(&sha256_hex(b"three")),
        rollback: Some(slot(&sha256_hex(b"one"))),
    }
    .encode()
    .expect("new b");
    HostSeam.commit_journal(&path, None, &old).expect("initial");
    let barrier = Arc::new(Barrier::new(2));
    let spawn = |new_bytes: Vec<u8>| {
        let path = path.clone();
        let old = old.clone();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            HostSeam.commit_journal(&path, Some(&old), &new_bytes)
        })
    };
    let first = spawn(new_a.clone());
    let second = spawn(new_b.clone());
    let first = first.join().expect("first writer");
    let second = second.join().expect("second writer");
    let wins = usize::from(first.is_ok()) + usize::from(second.is_ok());
    assert_eq!(wins, 1, "exactly one concurrent commit wins");
    let conflicts =
        usize::from(matches!(first, Err(JournalWriteFault::Conflict)))
            + usize::from(matches!(second, Err(JournalWriteFault::Conflict)));
    assert_eq!(conflicts, 1, "the loser is a typed conflict");
    let final_bytes = std::fs::read(&path).expect("journal");
    assert!(final_bytes == new_a || final_bytes == new_b);
    let decoded = Journal::decode(&final_bytes, &setup.key).expect("valid");
    assert_eq!(decoded.generation, 2);
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn activation_and_rollback_from_an_image_path_use_the_journal() {
    let setup = fresh_setup("image-origin");
    let old = b"old-image-bytes";
    let old_image = initial_image(&setup, old);
    let old_digest = sha256_hex(old);
    let entry_before = std::fs::read(&setup.entry).expect("entry");
    let candidate = b"candidate-image-bytes";
    let stage =
        write_stage(&setup.root, candidate, "build-run-cand", VERSION, None);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = ActivateRequest::new(&old_image, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-image-activate");
    let success =
        activate(&request, &setup.seam).expect("image-origin activation");
    assert_eq!(success.candidate_digest(), sha256_hex(candidate));
    assert_eq!(success.previous_digest(), old_digest);
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 2);
    assert_eq!(journal.current.digest, sha256_hex(candidate));
    assert_eq!(journal.rollback.expect("rollback").digest, old_digest);
    assert_eq!(std::fs::read(&old_image).expect("old image"), old);
    assert_eq!(std::fs::read(&setup.entry).expect("entry"), entry_before);
    assert!(!retired_record_path(&setup).exists());
    let candidate_image =
        image_path(&setup.state, &setup.key, &sha256_hex(candidate));
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = RollbackRequest::new(&candidate_image, &setup.state)
        .with_run_id("run-image-rollback");
    let success =
        rollback(&request, &setup.seam).expect("image-origin rollback");
    assert_eq!(success.restored_digest(), old_digest);
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert!(journal.rollback.is_none());
    assert_eq!(std::fs::read(&old_image).expect("old image"), old);
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("image-origin-missing-journal");
    let key = "f".repeat(64);
    let digest = sha256_hex(b"orphan-image");
    let orphan = super::journal::installation_root(&setup.state, &key)
        .join("images")
        .join(image_file_name(&digest));
    std::fs::create_dir_all(orphan.parent().expect("parent")).expect("dirs");
    std::fs::write(&orphan, b"orphan-image").expect("orphan");
    let stage = write_stage(
        &setup.root,
        b"orphan-candidate",
        "build-run-orphan",
        VERSION,
        None,
    );
    let request = ActivateRequest::new(&orphan, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-orphan-activate");
    let failure =
        activate(&request, &setup.seam).expect_err("missing journal refused");
    assert_eq!(failure.code(), SELF_ACTIVATE_STATE_INVALID);
    assert_eq!(std::fs::read(&orphan).expect("orphan"), b"orphan-image");
    let request = RollbackRequest::new(&orphan, &setup.state)
        .with_run_id("run-orphan-rollback");
    let failure = rollback(&request, &setup.seam)
        .expect_err("missing journal rollback refused");
    assert_eq!(failure.code(), SELF_ROLLBACK_STATE_INVALID);
    assert_eq!(std::fs::read(&orphan).expect("orphan"), b"orphan-image");
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn default_activation_uses_the_latest_successful_stage_and_refuses_when_none_exists()
 {
    let setup = fresh_setup("default-stage");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let candidate = b"default-stage-candidate";
    let stage = setup.state.join("self").join("build-run-default");
    write_stage_at(&stage, candidate, "build-run-default", VERSION, None);
    let invalid = setup.state.join("self").join("build-run-invalid");
    std::fs::create_dir_all(&invalid).expect("invalid stage dir");
    std::fs::write(invalid.join("self-build.json"), b"not json")
        .expect("invalid receipt");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = ActivateRequest::new(&setup.entry, &setup.state)
        .with_run_id("run-default");
    let success = activate(&request, &setup.seam).expect("default activation");
    assert_eq!(success.candidate_digest(), sha256_hex(candidate));
    assert_eq!(success.previous_digest(), sha256_hex(old));
    let journal = decode_journal(&setup);
    assert_eq!(journal.generation, 2);
    assert_eq!(journal.current.digest, sha256_hex(candidate));
    assert_eq!(journal.rollback.expect("rollback").digest, sha256_hex(old));
    let _ = std::fs::remove_dir_all(&setup.root);

    let setup = fresh_setup("no-stage");
    initial_image(&setup, old);
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let request = ActivateRequest::new(&setup.entry, &setup.state)
        .with_run_id("run-no-stage");
    let failure =
        activate(&request, &setup.seam).expect_err("no successful stage");
    assert_eq!(failure.code(), SELF_ACTIVATE_STAGE_NOT_FOUND);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn activation_refuses_invalid_stage_receipt_and_candidate_before_any_journal_change()
 {
    let setup = fresh_setup("activation-input-errors");
    let old = b"old-image-bytes";
    initial_image(&setup, old);
    let journal_before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let missing_stage = setup.root.join("missing-stage");
    let request = ActivateRequest::new(&setup.entry, &setup.state)
        .with_stage(&missing_stage)
        .with_run_id("run-missing-stage");
    let failure =
        activate(&request, &setup.seam).expect_err("missing stage dir");
    assert_eq!(failure.code(), SELF_ACTIVATE_STAGE_INVALID);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );

    let candidate = b"candidate-image-bytes";
    let stage = write_stage(
        &setup.root,
        candidate,
        "build-run-bad-receipt",
        VERSION,
        None,
    );
    std::fs::write(stage.join("self-build.json"), b"not json")
        .expect("broken receipt");
    let request = ActivateRequest::new(&setup.entry, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-bad-receipt");
    let failure =
        activate(&request, &setup.seam).expect_err("invalid receipt");
    assert_eq!(failure.code(), SELF_ACTIVATE_RECEIPT_INVALID);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );

    let stage = write_stage(
        &setup.root,
        candidate,
        "build-run-no-candidate",
        VERSION,
        None,
    );
    std::fs::remove_file(candidate_path(&stage)).expect("remove candidate");
    let request = ActivateRequest::new(&setup.entry, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-no-candidate");
    let failure =
        activate(&request, &setup.seam).expect_err("missing candidate");
    assert_eq!(failure.code(), SELF_ACTIVATE_CANDIDATE_INVALID);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        journal_before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn activation_and_rollback_refuse_invalid_entry_paths_and_runs() {
    let setup = fresh_setup("entry-errors");
    let invalid = setup.root.join("install").join("..");
    let request = ActivateRequest::new(&invalid, &setup.state)
        .with_run_id("run-invalid-path");
    let failure = activate(&request, &setup.seam).expect_err("invalid path");
    assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLATION_INVALID);
    let request = RollbackRequest::new(&invalid, &setup.state)
        .with_run_id("run-invalid-path");
    let failure = rollback(&request, &setup.seam).expect_err("invalid path");
    assert_eq!(failure.code(), SELF_ROLLBACK_INSTALLATION_INVALID);
    let request =
        RollbackRequest::new(&setup.entry, &setup.state).with_run_id("../bad");
    let failure = rollback(&request, &setup.seam).expect_err("invalid run id");
    assert_eq!(failure.code(), SELF_ROLLBACK_INSTALLATION_INVALID);
    assert!(!setup.state.exists());
    let _ = std::fs::remove_dir_all(&setup.root);

    for directory in [false, true] {
        let setup = fresh_setup("entry-nonregular");
        std::fs::remove_file(&setup.entry).expect("remove entry");
        if directory {
            std::fs::create_dir(&setup.entry).expect("directory entry");
        }
        let request = ActivateRequest::new(&setup.entry, &setup.state)
            .with_run_id("run-invalid-entry");
        let failure =
            activate(&request, &setup.seam).expect_err("non-regular entry");
        assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLATION_INVALID);
        assert!(!setup.state.exists());
        let _ = std::fs::remove_dir_all(&setup.root);
    }
}

#[test]
fn rollback_refuses_missing_or_non_regular_recorded_images() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    for directory in [false, true] {
        let setup = fresh_setup("rollback-image-invalid");
        initial_image(&setup, old);
        let old_path = image_path(&setup.state, &setup.key, &sha256_hex(old));
        let stage = write_stage(
            &setup.root,
            candidate,
            "build-run-cand",
            VERSION,
            None,
        );
        setup.seam.script_health(vec![health_ok(VERSION)]);
        activate(&activate_request(&setup, &stage), &setup.seam)
            .expect("activated");
        let journal_before =
            std::fs::read(journal_path(&setup.state, &setup.key))
                .expect("journal");
        std::fs::remove_file(&old_path).expect("remove rollback image");
        if directory {
            std::fs::create_dir(&old_path)
                .expect("non-regular rollback image");
        }
        let request = RollbackRequest::new(&setup.entry, &setup.state)
            .with_run_id("run-rollback");
        let failure = rollback(&request, &setup.seam)
            .expect_err("invalid rollback image refused");
        let expected = if directory {
            SELF_ROLLBACK_IMAGE_INVALID
        } else {
            SELF_ROLLBACK_MISSING
        };
        assert_eq!(failure.code(), expected);
        assert_eq!(
            std::fs::read(journal_path(&setup.state, &setup.key))
                .expect("journal"),
            journal_before
        );
        let _ = std::fs::remove_dir_all(&setup.root);
    }
}

#[test]
fn host_seam_no_replace_move_refuses_an_existing_destination() {
    let setup = fresh_setup("rename-existing");
    let source = setup.root.join("source.bin");
    let destination = setup.root.join("destination.bin");
    std::fs::write(&source, b"source-bytes").expect("source");
    std::fs::write(&destination, b"newer-object").expect("destination");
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
    let _ = std::fs::remove_dir_all(&setup.root);
}
