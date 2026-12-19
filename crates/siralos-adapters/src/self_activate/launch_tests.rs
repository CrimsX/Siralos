//! Hermetic tests for the stable launcher's automatic rollback triggers,
//! retry policy, shared rollback operation, concurrency behavior, and
//! path-free notices. Every test works in a fresh temporary root and never
//! touches the repository's target binaries.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use siralos_core::identity::sha256_hex;

use super::effects::{
    ActivateSeam, FileFacts, FileState, HostSeam, JournalWriteFault,
};
use super::journal::{Journal, JournalSlot, image_path, journal_path};
use super::launch::{
    self as launch, LaunchOutcome, LaunchProcess, SELF_LAUNCH_HEALTH_FAILED,
    SELF_LAUNCH_IMAGE_INVALID, SELF_LAUNCH_JOURNAL_CONFLICT,
    SELF_LAUNCH_JOURNAL_FAILED, SELF_LAUNCH_ROLLBACK_MISSING,
    SELF_LAUNCH_SPAWN_FAILED, SpawnFailure, SpawnOutcome,
};
use super::{ActivateRequest, InstallRequest, activate, install_launcher};
use crate::self_build::{HealthReport, SeamFault, candidate_path};

const VERSION: &str = "0.1.0";

fn health_ok(version: &str) -> Result<HealthReport, SeamFault> {
    Ok(HealthReport { version: version.to_owned() })
}

fn health_err() -> Result<HealthReport, SeamFault> {
    Err(SeamFault::new("health"))
}

struct ScriptedSeam {
    health: RefCell<VecDeque<Result<HealthReport, SeamFault>>>,
    health_calls: RefCell<Vec<(PathBuf, PathBuf, PathBuf)>>,
    file_state_paths: RefCell<Vec<PathBuf>>,
    file_state_script: RefCell<VecDeque<Result<(), SeamFault>>>,
    file_state_override: RefCell<Option<(PathBuf, FileState)>>,
    hash_paths: RefCell<Vec<PathBuf>>,
    hash_script: RefCell<VecDeque<Result<(), SeamFault>>>,
    journal_reads: Cell<usize>,
    journal_mutation_on_read: RefCell<Option<(usize, Vec<u8>)>>,
    journal_mutation_on_commit: RefCell<Option<Vec<u8>>>,
    commit_calls: Cell<usize>,
    fail_commit: Cell<bool>,
    conflict_commit: Cell<bool>,
}

impl ScriptedSeam {
    fn new() -> Self {
        Self {
            health: RefCell::new(VecDeque::new()),
            health_calls: RefCell::new(Vec::new()),
            file_state_paths: RefCell::new(Vec::new()),
            file_state_script: RefCell::new(VecDeque::new()),
            file_state_override: RefCell::new(None),
            hash_paths: RefCell::new(Vec::new()),
            hash_script: RefCell::new(VecDeque::new()),
            journal_reads: Cell::new(0),
            journal_mutation_on_read: RefCell::new(None),
            journal_mutation_on_commit: RefCell::new(None),
            commit_calls: Cell::new(0),
            fail_commit: Cell::new(false),
            conflict_commit: Cell::new(false),
        }
    }

    fn script_health(&self, results: Vec<Result<HealthReport, SeamFault>>) {
        self.health.borrow_mut().extend(results);
    }

    fn script_hash(&self, results: Vec<Result<(), SeamFault>>) {
        self.hash_script.borrow_mut().extend(results);
    }

    fn script_file_state(&self, results: Vec<Result<(), SeamFault>>) {
        self.file_state_script.borrow_mut().extend(results);
    }

    fn reset_records(&self) {
        self.health_calls.borrow_mut().clear();
        self.file_state_paths.borrow_mut().clear();
        self.hash_paths.borrow_mut().clear();
        self.journal_reads.set(0);
        self.commit_calls.set(0);
    }

    fn hash_calls_for(&self, path: &Path) -> usize {
        self.hash_paths.borrow().iter().filter(|entry| *entry == path).count()
    }

    fn file_state_calls_for(&self, path: &Path) -> usize {
        self.file_state_paths
            .borrow()
            .iter()
            .filter(|entry| *entry == path)
            .count()
    }
}

impl ActivateSeam for ScriptedSeam {
    fn file_state(&self, path: &Path) -> Result<FileState, SeamFault> {
        self.file_state_paths.borrow_mut().push(path.to_path_buf());
        if let Some((overridden, state)) =
            self.file_state_override.borrow().as_ref()
        {
            if overridden == path {
                return Ok(*state);
            }
        }
        if let Some(Err(fault)) =
            self.file_state_script.borrow_mut().pop_front()
        {
            return Err(fault);
        }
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
        if path.file_name().and_then(|name| name.to_str())
            == Some("journal.json")
        {
            let read = self.journal_reads.get() + 1;
            self.journal_reads.set(read);
            let mutation = {
                let mut slot = self.journal_mutation_on_read.borrow_mut();
                if slot.as_ref().is_some_and(|(index, _)| *index == read) {
                    slot.take().map(|(_, bytes)| bytes)
                } else {
                    None
                }
            };
            if let Some(bytes) = mutation {
                std::fs::write(path, bytes).expect("journal mutation");
            }
        }
        HostSeam.read_bounded(path, max_bytes)
    }

    fn hash_file(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<FileFacts, SeamFault> {
        self.hash_paths.borrow_mut().push(path.to_path_buf());
        if let Some(Err(fault)) = self.hash_script.borrow_mut().pop_front() {
            return Err(fault);
        }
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
        self.commit_calls.set(self.commit_calls.get() + 1);
        if let Some(concurrent) =
            self.journal_mutation_on_commit.borrow_mut().take()
        {
            std::fs::write(path, concurrent).expect("concurrent journal");
        }
        if self.conflict_commit.get() {
            return Err(JournalWriteFault::Conflict);
        }
        if self.fail_commit.get() {
            return Err(JournalWriteFault::Failed);
        }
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
        binary: &Path,
        workspace: &Path,
        home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        self.health_calls.borrow_mut().push((
            binary.to_path_buf(),
            workspace.to_path_buf(),
            home.to_path_buf(),
        ));
        self.health.borrow_mut().pop_front().unwrap_or_else(health_err)
    }
}

struct FakeProcess {
    calls: RefCell<Vec<(PathBuf, Vec<OsString>)>>,
    outcomes: RefCell<VecDeque<SpawnOutcome>>,
}

impl FakeProcess {
    fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            outcomes: RefCell::new(VecDeque::new()),
        }
    }

    fn script(&self, outcomes: &[SpawnOutcome]) {
        self.outcomes.borrow_mut().extend(outcomes.iter().copied());
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.calls.borrow().iter().map(|(path, _)| path.clone()).collect()
    }
}

impl LaunchProcess for FakeProcess {
    fn start(&self, image: &Path, args: &[OsString]) -> SpawnOutcome {
        self.calls.borrow_mut().push((image.to_path_buf(), args.to_vec()));
        self.outcomes
            .borrow_mut()
            .pop_front()
            .unwrap_or(SpawnOutcome::Exited(0))
    }
}

struct Setup {
    root: PathBuf,
    state: PathBuf,
    key: String,
    seam: ScriptedSeam,
}

fn scratch(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "siralos-launch-auto-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch root");
    root
}

fn fresh_setup(label: &str) -> Setup {
    let root = scratch(label);
    let entry = root.join("install").join("siralos.exe");
    std::fs::create_dir_all(entry.parent().expect("parent"))
        .expect("install dir");
    std::fs::write(&entry, b"launcher-bytes").expect("entry");
    let state = root.join("state");
    let key = super::entry_key(&entry).expect("key");
    Setup { root, state, key, seam: ScriptedSeam::new() }
}

fn entry_path(setup: &Setup) -> PathBuf {
    setup.root.join("install").join("siralos.exe")
}

fn initialize(setup: &Setup, bytes: &[u8]) {
    let entry = entry_path(setup);
    let stage = write_stage(setup, bytes, "run-initial");
    let launcher = setup.root.join("siralos-launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    std::fs::write(&entry, bytes).expect("legacy entry");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let request = InstallRequest::new(&entry, &launcher, &setup.state)
        .with_stage(&stage)
        .with_run_id("run-initial");
    install_launcher(&request, &setup.seam).expect("initialized");
    setup.seam.reset_records();
}

fn write_stage(setup: &Setup, candidate: &[u8], run_id: &str) -> PathBuf {
    let stage = setup.root.join("stage");
    let candidate_file = candidate_path(&stage);
    std::fs::create_dir_all(candidate_file.parent().expect("parent"))
        .expect("stage dirs");
    std::fs::write(&candidate_file, candidate).expect("candidate");
    let receipt = serde_json::json!({
        "schema": 1,
        "kind": "self-build",
        "run_id": run_id,
        "status": "ok",
        "candidate_digest": sha256_hex(candidate),
        "version": VERSION,
        "candidate_bytes": candidate.len(),
    });
    std::fs::write(
        stage.join("self-build.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt");
    stage
}

fn activate_to(setup: &Setup, old: &[u8], candidate: &[u8]) -> PathBuf {
    initialize(setup, old);
    let stage = write_stage(setup, candidate, "build-run-cand");
    setup.seam.script_health(vec![health_ok(VERSION)]);
    activate(
        &ActivateRequest::new(&entry_path(setup), &setup.state)
            .with_stage(&stage)
            .with_run_id("run-activate"),
        &setup.seam,
    )
    .expect("activated");
    setup.seam.reset_records();
    image_path(&setup.state, &setup.key, &sha256_hex(candidate))
}

fn corrupt_current(setup: &Setup, candidate: &[u8]) {
    let current = image_path(&setup.state, &setup.key, &sha256_hex(candidate));
    std::fs::write(current, vec![b'X'; candidate.len()]).expect("corrupt");
}

fn read_journal(setup: &Setup) -> (Vec<u8>, Journal) {
    let bytes = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal bytes");
    let journal = Journal::decode(&bytes, &setup.key).expect("valid journal");
    (bytes, journal)
}

fn run(
    setup: &Setup,
    process: &FakeProcess,
    args: &[&str],
) -> (LaunchOutcome, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut stderr = Vec::new();
    let outcome = launch::run_launch(
        &setup.state,
        &setup.key,
        &args,
        &setup.seam,
        process,
        &mut stderr,
    );
    (outcome, String::from_utf8(stderr).expect("utf8 stderr"))
}

fn assert_path_free(text: &str, setup: &Setup) {
    let root = setup.root.to_string_lossy();
    assert!(!text.contains(root.as_ref()), "path leaked in {text:?}");
}

fn notice_for(digest: &str) -> String {
    format!(
        "siralos: automatic rollback: restored version {VERSION} (sha256 {digest}) because the current image could not be started
"
    )
}

fn slot(bytes: &[u8], run_id: &str) -> JournalSlot {
    JournalSlot {
        digest: sha256_hex(bytes),
        bytes: bytes.len() as u64,
        version: VERSION.to_owned(),
        run_id: run_id.to_owned(),
    }
}

#[test]
fn every_current_validation_failure_triggers_one_auto_rollback() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    enum Corruption {
        Missing,
        Directory,
        FileStateLink,
        WrongLength,
        WrongDigest,
    }
    for (index, corruption) in [
        Corruption::Missing,
        Corruption::Directory,
        Corruption::FileStateLink,
        Corruption::WrongLength,
        Corruption::WrongDigest,
    ]
    .into_iter()
    .enumerate()
    {
        let setup = fresh_setup(&format!("triggers-{index}"));
        activate_to(&setup, old, candidate);
        let current =
            image_path(&setup.state, &setup.key, &sha256_hex(candidate));
        match corruption {
            Corruption::Missing => {
                std::fs::remove_file(&current).expect("remove current");
            }
            Corruption::Directory => {
                std::fs::remove_file(&current).expect("remove current");
                std::fs::create_dir(&current).expect("directory current");
            }
            Corruption::FileStateLink => {
                // The HostSeam reports a link as FileState::Other; this seam
                // override covers the same trigger without requiring symlink
                // privileges on every Windows host.
                *setup.seam.file_state_override.borrow_mut() =
                    Some((current.clone(), FileState::Other));
            }
            Corruption::WrongLength => {
                std::fs::write(&current, b"short").expect("short current");
            }
            Corruption::WrongDigest => {
                std::fs::write(&current, vec![b'Y'; candidate.len()])
                    .expect("same-length corrupt current");
            }
        }
        let process = FakeProcess::new();
        setup.seam.script_health(vec![health_ok(VERSION)]);
        let (outcome, stderr) = run(&setup, &process, &["--report", "x"]);
        assert_eq!(
            outcome,
            LaunchOutcome::Exited { code: 0, rolled_back: true },
            "case {index}: stderr {stderr:?}"
        );
        let old_digest = sha256_hex(old);
        assert_eq!(stderr, notice_for(&old_digest), "case {index}");
        assert_path_free(&stderr, &setup);
        let old_path = image_path(&setup.state, &setup.key, &old_digest);
        assert_eq!(process.paths(), vec![old_path.clone()]);
        assert_eq!(
            process.calls.borrow()[0].1,
            vec![OsString::from("--report"), OsString::from("x")]
        );
        let (_, journal) = read_journal(&setup);
        assert_eq!(journal.generation, 3, "case {index}");
        assert_eq!(journal.current.digest, old_digest, "case {index}");
        assert!(journal.rollback.is_none(), "case {index}");
        assert_eq!(setup.seam.commit_calls.get(), 1, "case {index}");
        let health_calls = setup.seam.health_calls.borrow();
        assert_eq!(health_calls.len(), 1, "case {index}");
        let (health_binary, workspace, home) = &health_calls[0];
        assert_eq!(health_binary, &old_path);
        assert!(
            workspace.starts_with(setup.state.join("self").join("health"))
        );
        assert!(home.starts_with(setup.state.join("self").join("health")));
        assert_ne!(workspace, home);
        let _ = std::fs::remove_dir_all(&setup.root);
    }
}

#[test]
fn transient_validation_errors_retry_once_and_digest_mismatch_never_retries() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let old_digest = sha256_hex(old);
    let candidate_digest = sha256_hex(candidate);

    // A transient read/open error followed by success launches the current
    // image without rolling back.
    let setup = fresh_setup("transient-ok");
    activate_to(&setup, old, candidate);
    let before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    setup.seam.script_hash(vec![Err(SeamFault::transient("hash"))]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    assert_eq!(process.paths(), vec![candidate_path.clone()]);
    assert_eq!(setup.seam.hash_calls_for(&candidate_path), 2);
    assert_eq!(setup.seam.commit_calls.get(), 0);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        before
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    // A transient file_state error followed by success behaves the same way.
    let setup = fresh_setup("transient-file-state");
    activate_to(&setup, old, candidate);
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    setup
        .seam
        .script_file_state(vec![Err(SeamFault::transient("file_state"))]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(process.paths(), vec![candidate_path.clone()]);
    assert_eq!(setup.seam.file_state_calls_for(&candidate_path), 2);
    assert_eq!(setup.seam.commit_calls.get(), 0);
    let _ = std::fs::remove_dir_all(&setup.root);

    // A transient error that persists through the one retry triggers the
    // automatic rollback, and the current image is not retried a third time.
    let setup = fresh_setup("transient-twice");
    activate_to(&setup, old, candidate);
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    setup.seam.script_hash(vec![
        Err(SeamFault::transient("hash")),
        Err(SeamFault::transient("hash")),
    ]);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: true });
    assert_eq!(stderr, notice_for(&old_digest));
    assert_eq!(setup.seam.hash_calls_for(&candidate_path), 2);
    assert_eq!(setup.seam.commit_calls.get(), 1);
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    assert_eq!(process.paths(), vec![old_path]);
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert!(journal.rollback.is_none());
    let _ = std::fs::remove_dir_all(&setup.root);

    // A digest/byte mismatch is never retried: the current image is hashed
    // exactly once before the automatic rollback commits.
    let setup = fresh_setup("digest-mismatch");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: true });
    assert_eq!(stderr, notice_for(&old_digest));
    assert_eq!(setup.seam.hash_calls_for(&candidate_path), 1);
    assert_eq!(setup.seam.file_state_calls_for(&candidate_path), 1);
    assert_eq!(setup.seam.commit_calls.get(), 1);
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn nonzero_child_exit_is_forwarded_and_never_rolls_back() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("nonzero");
    activate_to(&setup, old, candidate);
    let before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let candidate_path =
        image_path(&setup.state, &setup.key, &sha256_hex(candidate));
    let process = FakeProcess::new();
    process.script(&[SpawnOutcome::Exited(5)]);
    let (outcome, stderr) = run(&setup, &process, &["--exit", "5"]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 5, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(process.paths(), vec![candidate_path]);
    assert_eq!(setup.seam.commit_calls.get(), 0);
    assert!(setup.seam.health_calls.borrow().is_empty());
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn rollback_validation_health_and_version_failures_leave_journal_and_spawn_nothing()
 {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    enum Failure {
        MissingSlot,
        MissingImage,
        WrongImage,
        HealthError,
        VersionMismatch,
    }
    let cases = [
        (Failure::MissingSlot, SELF_LAUNCH_ROLLBACK_MISSING),
        (Failure::MissingImage, SELF_LAUNCH_IMAGE_INVALID),
        (Failure::WrongImage, SELF_LAUNCH_IMAGE_INVALID),
        (Failure::HealthError, SELF_LAUNCH_HEALTH_FAILED),
        (Failure::VersionMismatch, SELF_LAUNCH_HEALTH_FAILED),
    ];
    for (index, (case, expected)) in cases.into_iter().enumerate() {
        let setup = fresh_setup(&format!("rollback-fail-{index}"));
        if matches!(case, Failure::MissingSlot) {
            initialize(&setup, old);
            let current =
                image_path(&setup.state, &setup.key, &sha256_hex(old));
            std::fs::remove_file(current).expect("remove current");
        } else {
            activate_to(&setup, old, candidate);
            corrupt_current(&setup, candidate);
            match case {
                Failure::MissingImage => {
                    std::fs::remove_file(image_path(
                        &setup.state,
                        &setup.key,
                        &sha256_hex(old),
                    ))
                    .expect("remove rollback");
                }
                Failure::WrongImage => {
                    std::fs::write(
                        image_path(&setup.state, &setup.key, &sha256_hex(old)),
                        vec![b'Z'; old.len()],
                    )
                    .expect("corrupt rollback");
                }
                Failure::HealthError => {
                    setup.seam.script_health(vec![health_err()])
                }
                Failure::VersionMismatch => {
                    setup.seam.script_health(vec![health_ok("9.9.9")])
                }
                Failure::MissingSlot => unreachable!("handled above"),
            }
        }
        let before = std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal");
        let process = FakeProcess::new();
        let (outcome, stderr) = run(&setup, &process, &[]);
        match outcome {
            LaunchOutcome::Refused { refusal, rolled_back } => {
                assert_eq!(refusal.code(), expected, "case {index}");
                assert!(!rolled_back, "case {index}");
                assert_path_free(&refusal.summary_line(), &setup);
            }
            other => panic!("case {index}: expected refusal, got {other:?}"),
        }
        assert!(
            stderr.is_empty(),
            "case {index}: no notice without a commit: {stderr:?}"
        );
        assert!(
            process.paths().is_empty(),
            "case {index}: nothing is spawned"
        );
        assert_eq!(setup.seam.commit_calls.get(), 0, "case {index}");
        assert_eq!(
            std::fs::read(journal_path(&setup.state, &setup.key))
                .expect("journal"),
            before,
            "case {index}: journal unchanged"
        );
        let _ = std::fs::remove_dir_all(&setup.root);
    }
}

#[test]
fn concurrent_activation_supersedes_or_conflicts_without_undoing_newer_state()
{
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let newer = b"newer-image-bytes";

    // Another activation changed the journal before the automatic rollback
    // re-read it: the newer current is selected and launched once, and the
    // corrupted old current is not restored.
    let setup = fresh_setup("superseded");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let newer_path = image_path(&setup.state, &setup.key, &sha256_hex(newer));
    std::fs::write(&newer_path, newer).expect("newer image");
    let newer_bytes = Journal {
        installation_key: setup.key.clone(),
        generation: 3,
        current: slot(newer, "run-newer"),
        rollback: Some(slot(old, "run-initial")),
    }
    .encode()
    .expect("newer journal");
    *setup.seam.journal_mutation_on_read.borrow_mut() =
        Some((2, newer_bytes.clone()));
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(process.paths(), vec![newer_path]);
    assert_eq!(setup.seam.journal_reads.get(), 2);
    assert_eq!(setup.seam.commit_calls.get(), 0);
    assert!(setup.seam.health_calls.borrow().is_empty());
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        newer_bytes,
        "the newer journal is not undone"
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    // Another writer commits after the rollback re-read; the compare-and-swap
    // loses once and is not retried against the changed journal. The newer
    // journal stays intact and nothing is spawned.
    let setup = fresh_setup("cas-conflict");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let newer_path = image_path(&setup.state, &setup.key, &sha256_hex(newer));
    std::fs::write(&newer_path, newer).expect("newer image");
    let newer_bytes = Journal {
        installation_key: setup.key.clone(),
        generation: 3,
        current: slot(newer, "run-newer"),
        rollback: Some(slot(old, "run-initial")),
    }
    .encode()
    .expect("newer journal");
    *setup.seam.journal_mutation_on_commit.borrow_mut() =
        Some(newer_bytes.clone());
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    match outcome {
        LaunchOutcome::Refused { refusal, rolled_back } => {
            assert_eq!(refusal.code(), SELF_LAUNCH_JOURNAL_CONFLICT);
            assert!(!rolled_back);
        }
        other => panic!("expected conflict refusal, got {other:?}"),
    }
    assert!(stderr.is_empty(), "{stderr:?}");
    assert!(process.paths().is_empty());
    assert_eq!(setup.seam.journal_reads.get(), 2, "at most one re-read");
    assert_eq!(setup.seam.commit_calls.get(), 1);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        newer_bytes,
        "the newer journal is not undone"
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn write_failure_before_rollback_commit_spawns_nothing() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("write-failure");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    setup.seam.fail_commit.set(true);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    match outcome {
        LaunchOutcome::Refused { refusal, rolled_back } => {
            assert_eq!(refusal.code(), SELF_LAUNCH_JOURNAL_FAILED);
            assert!(!rolled_back);
        }
        other => panic!("expected write failure, got {other:?}"),
    }
    assert!(stderr.is_empty(), "{stderr:?}");
    assert!(process.paths().is_empty());
    assert_eq!(setup.seam.commit_calls.get(), 1);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        before
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn rollback_spawn_failure_reports_and_does_not_roll_back_again() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("rollback-spawn");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let old_digest = sha256_hex(old);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    process.script(&[SpawnOutcome::Failed(SpawnFailure::Permanent)]);
    let (outcome, stderr) = run(&setup, &process, &[]);
    match outcome {
        LaunchOutcome::Refused { refusal, rolled_back } => {
            assert_eq!(refusal.code(), SELF_LAUNCH_SPAWN_FAILED);
            assert!(rolled_back);
            assert_path_free(&refusal.summary_line(), &setup);
        }
        other => panic!("expected spawn refusal, got {other:?}"),
    }
    assert_eq!(stderr, notice_for(&old_digest));
    assert_path_free(&stderr, &setup);
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    assert_eq!(
        process.paths(),
        vec![old_path],
        "the restored image is attempted once; no further rollback"
    );
    assert_eq!(setup.seam.commit_calls.get(), 1);
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert!(journal.rollback.is_none());
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn spawn_failure_triggers_rollback_after_one_transient_retry() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let old_digest = sha256_hex(old);
    let candidate_digest = sha256_hex(candidate);

    // One transient spawn failure is retried immediately and the retry's
    // exit status is propagated without any rollback.
    let setup = fresh_setup("spawn-retry-ok");
    activate_to(&setup, old, candidate);
    let before = std::fs::read(journal_path(&setup.state, &setup.key))
        .expect("journal");
    let process = FakeProcess::new();
    process.script(&[
        SpawnOutcome::Failed(SpawnFailure::Transient),
        SpawnOutcome::Exited(7),
    ]);
    let (outcome, stderr) = run(&setup, &process, &["--exit", "7"]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 7, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    assert_eq!(process.paths(), vec![candidate_path.clone(), candidate_path]);
    assert_eq!(setup.seam.commit_calls.get(), 0);
    assert_eq!(
        std::fs::read(journal_path(&setup.state, &setup.key))
            .expect("journal"),
        before
    );
    let _ = std::fs::remove_dir_all(&setup.root);

    // A transient failure that fails again on the retry triggers the rollback
    // once, and the restored image's exit status is propagated.
    let setup = fresh_setup("spawn-retry-fail");
    activate_to(&setup, old, candidate);
    let process = FakeProcess::new();
    process.script(&[
        SpawnOutcome::Failed(SpawnFailure::Transient),
        SpawnOutcome::Failed(SpawnFailure::Transient),
        SpawnOutcome::Exited(9),
    ]);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 9, rolled_back: true });
    assert_eq!(stderr, notice_for(&old_digest));
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    assert_eq!(
        process.paths(),
        vec![candidate_path.clone(), candidate_path, old_path]
    );
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert!(journal.rollback.is_none());
    assert_eq!(setup.seam.commit_calls.get(), 1);
    let _ = std::fs::remove_dir_all(&setup.root);

    // A permanent spawn failure triggers immediately without a retry.
    let setup = fresh_setup("spawn-permanent");
    activate_to(&setup, old, candidate);
    let process = FakeProcess::new();
    process.script(&[SpawnOutcome::Failed(SpawnFailure::Permanent)]);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: true });
    assert_eq!(stderr, notice_for(&old_digest));
    let candidate_path =
        image_path(&setup.state, &setup.key, &candidate_digest);
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    assert_eq!(process.paths(), vec![candidate_path, old_path]);
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn auto_rollback_is_one_commit_with_generation_increment_and_path_free_notice()
{
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("notice");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let old_digest = sha256_hex(old);
    setup.seam.script_health(vec![health_ok(VERSION)]);
    let process = FakeProcess::new();
    let (outcome, stderr) =
        run(&setup, &process, &["--print", "hello", "--json"]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: true });
    assert_eq!(stderr, notice_for(&old_digest));
    assert_path_free(&stderr, &setup);
    assert!(!stderr.contains("stdout"));
    let old_path = image_path(&setup.state, &setup.key, &old_digest);
    assert_eq!(process.paths(), vec![old_path.clone()]);
    assert_eq!(
        process.calls.borrow()[0].1,
        vec![
            OsString::from("--print"),
            OsString::from("hello"),
            OsString::from("--json")
        ]
    );
    let (_, journal) = read_journal(&setup);
    assert_eq!(journal.generation, 3);
    assert_eq!(journal.current.digest, old_digest);
    assert_eq!(journal.current.version, VERSION);
    assert_eq!(journal.current.run_id, "run-initial");
    assert!(journal.rollback.is_none());
    assert_eq!(setup.seam.commit_calls.get(), 1);
    let health_calls = setup.seam.health_calls.borrow();
    assert_eq!(health_calls.len(), 1);
    assert_eq!(health_calls[0].0, old_path);
    let health_root = setup.state.join("self").join("health");
    assert!(health_calls[0].1.starts_with(&health_root));
    assert!(health_calls[0].2.starts_with(&health_root));
    assert_eq!(
        health_calls[0].1.parent(),
        health_calls[0].2.parent(),
        "workspace and home belong to the same isolated run directory"
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn kill_points_around_the_auto_rollback_commit_leave_a_complete_journal() {
    let old = b"old-image-bytes";
    let candidate = b"candidate-image-bytes";
    let setup = fresh_setup("kill-points");
    activate_to(&setup, old, candidate);
    corrupt_current(&setup, candidate);
    let path = journal_path(&setup.state, &setup.key);
    let (old_bytes, old_journal) = read_journal(&setup);
    assert_eq!(old_journal.generation, 2);
    assert_eq!(old_journal.current.digest, sha256_hex(candidate));
    let old_digest = sha256_hex(old);
    let next = Journal {
        installation_key: setup.key.clone(),
        generation: 3,
        current: old_journal.rollback.clone().expect("rollback slot"),
        rollback: None,
    };
    let next_bytes = next.encode().expect("next journal");
    let staged = crate::atomic::stage_atomic(
        path.parent().expect("parent"),
        "journal.json",
        ".journal",
        &next_bytes,
        Some(0o600),
    )
    .expect("staged journal");
    assert_eq!(
        std::fs::read(&path).expect("journal"),
        old_bytes,
        "staging never replaces the journal"
    );
    drop(staged);
    let decoded = Journal::decode(&old_bytes, &setup.key).expect("old valid");
    assert_eq!(decoded.generation, 2);
    assert_eq!(decoded.current.digest, sha256_hex(candidate));
    HostSeam
        .commit_journal(&path, Some(&old_bytes), &next_bytes)
        .expect("auto rollback journal commit");
    let committed = std::fs::read(&path).expect("journal");
    assert_eq!(committed, next_bytes, "committed journal is complete");
    let decoded = Journal::decode(&committed, &setup.key).expect("new valid");
    assert_eq!(decoded.generation, 3);
    assert_eq!(decoded.current.digest, old_digest);
    assert!(decoded.rollback.is_none());
    // After a kill after the commit, the next launch spawns the restored
    // current without another rollback or journal write.
    let process = FakeProcess::new();
    let (outcome, stderr) = run(&setup, &process, &[]);
    assert_eq!(outcome, LaunchOutcome::Exited { code: 0, rolled_back: false });
    assert!(stderr.is_empty(), "{stderr:?}");
    assert_eq!(
        process.paths(),
        vec![image_path(&setup.state, &setup.key, &old_digest)]
    );
    assert_eq!(
        std::fs::read(&path).expect("journal"),
        next_bytes,
        "the next launch does not rewrite the committed journal"
    );
    let _ = std::fs::remove_dir_all(&setup.root);
}
