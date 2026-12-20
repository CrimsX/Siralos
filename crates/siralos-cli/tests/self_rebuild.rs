//! Real-process tests for the `/self-rebuild` handoff: the replacement is
//! opened in the same terminal with the original arguments and inherited
//! stdin/stdout/stderr/environment, and its exit status is propagated.
//! The handoff is driven by re-executing this test binary in its
//! `relaunch_handoff_driver` test: the small `siralos-test-helper` image used
//! as the replacement target stays std-only and no test spawns a compiler.
//! Every child on Windows is started with CREATE_NO_WINDOW.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use siralos_adapters::self_activate::{
    ActivateSeam, FileFacts, FileState, HostSeam, InstallRequest,
    JournalWriteFault, SELF_ACTIVATE_INSTALLATION_UNMANAGED, entry_key,
    install_launcher,
};
use siralos_adapters::self_build::{HealthReport, SeamFault};
use siralos_cli::interactive::{
    Activated, ActivationFailed, BuildFailed, Built, HostBackend, Phase,
    RebuildBackend, RebuildInput, RelaunchPlan, attempt, execute_relaunch,
};
use siralos_core::identity::sha256_hex;

fn helper() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siralos-test-helper"))
}

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "siralos-self-rebuild-it-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

/// Run this integration test binary itself in the `relaunch_handoff_driver`
/// test as the process that calls `execute_relaunch`: the helper stays
/// std-only and the whole CLI is linked only by the test binary, never into
/// the small helper image used for health checks.
fn driver() -> Command {
    let mut command = Command::new(
        std::env::current_exe().expect("current test executable"),
    );
    command.args(["--exact", "relaunch_handoff_driver", "--nocapture"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// The re-executed driver mode. With no driver environment this is an
/// ordinary (passing) test; when the forwarding tests spawn this binary with
/// the env set, it builds a real RelaunchPlan and exits its status.
#[test]
fn relaunch_handoff_driver() {
    let Some(program) = std::env::var_os("SIRALOS_RELAUNCH_DRIVER_PROGRAM")
    else {
        return;
    };
    let encoded = std::env::var("SIRALOS_RELAUNCH_DRIVER_ARGS")
        .expect("driver args env");
    let args: Vec<String> =
        serde_json::from_str(&encoded).expect("driver args json");
    let args: Vec<OsString> = args.into_iter().map(OsString::from).collect();
    let plan = RelaunchPlan::new(
        PathBuf::from(program),
        args,
        "RELAUNCH-MESSAGE\n".to_owned(),
    )
    .with_running_claim("siralos: new build is now running\n");
    std::process::exit(execute_relaunch(&plan));
}

const VERSION: &str = "0.1.0";

/// A successful self-build stage: candidate bytes plus the receipt the
/// activation adapter validates. Returns the stage root.
fn write_stage(
    root: &Path,
    name: &str,
    candidate: &[u8],
    run_id: &str,
) -> PathBuf {
    let stage = root.join(name);
    let candidate_path = stage
        .join("build")
        .join("release")
        .join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(
        candidate_path.parent().expect("candidate parent"),
    )
    .expect("stage dirs");
    std::fs::write(&candidate_path, candidate).expect("candidate");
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
    .expect("receipt write");
    stage
}

fn journal_path(state: &Path, entry: &Path) -> PathBuf {
    state
        .join("self")
        .join("installations")
        .join(entry_key(entry).expect("entry key"))
        .join("journal.json")
}

fn image_path(state: &Path, entry: &Path, digest: &str) -> PathBuf {
    state
        .join("self")
        .join("installations")
        .join(entry_key(entry).expect("entry key"))
        .join("images")
        .join(format!("{digest}{}", std::env::consts::EXE_SUFFIX))
}

/// Delegates every file operation to the real host seam and only fakes the
/// binary health check. The bounded receipt still validates the candidate
/// bytes and the real journal compare-and-swap code runs unchanged.
struct HealthFakingSeam;

impl ActivateSeam for HealthFakingSeam {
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
    ) -> Result<Vec<(PathBuf, std::time::SystemTime)>, SeamFault> {
        HostSeam.stage_directories(root)
    }
    fn health(
        &self,
        _binary: &Path,
        _workspace: &Path,
        _home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        Ok(HealthReport { version: VERSION.to_owned() })
    }
}
/// A build seam whose activation is the real production `HostBackend`, so the
/// shared activation adapter, receipt validation, health check, and journal
/// compare-and-swap all run for real without a compiler.
struct HostActivationBackend {
    built: Built,
    activated: Rc<RefCell<Option<Activated>>>,
}

impl HostActivationBackend {
    fn new(built: Built) -> Self {
        Self { built, activated: Rc::new(RefCell::new(None)) }
    }
}

impl RebuildBackend for HostActivationBackend {
    fn build(&mut self, _input: &RebuildInput) -> Result<Built, BuildFailed> {
        Ok(self.built.clone())
    }

    fn activate(
        &mut self,
        input: &RebuildInput,
        built: &Built,
    ) -> Result<Activated, ActivationFailed> {
        let mut host = HostBackend;
        let result = host.activate_with_seam(input, built, &HealthFakingSeam);
        if let Ok(activated) = &result {
            *self.activated.borrow_mut() = Some(activated.clone());
        }
        result
    }
}
#[test]
fn relaunch_forwards_arguments_environment_and_all_three_stdio_streams() {
    let root = scratch("forward");
    let target = helper();
    let target_args = ["--report", "--cwd", "a dir with spaces", "--flag"];
    let mut command = driver();
    command.env("SIRALOS_TEST_ENV", "carried through");
    command.env("SIRALOS_RELAUNCH_DRIVER_PROGRAM", &target);
    command.env(
        "SIRALOS_RELAUNCH_DRIVER_ARGS",
        serde_json::to_string(&target_args).expect("driver args json"),
    );
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.current_dir(&root);
    let mut child = command.spawn().expect("spawn the relaunch driver");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"from the terminal\n")
        .expect("stdin write");
    let output = child.wait_with_output().expect("wait for the driver");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    for expected in [
        "RELAUNCH-MESSAGE",
        "siralos: new build is now running",
        "ARG:0:--report",
        "ARG:1:--cwd",
        "ARG:2:a dir with spaces",
        "ARG:3:--flag",
        "ENV:carried through",
        "STDIN:from the terminal",
        "SELF:",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout:?}"
        );
    }
    assert!(stderr.contains("STDERR:helper"), "stderr: {stderr}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn relaunch_exits_with_the_replacement_status_and_keeps_its_message() {
    let root = scratch("status");
    let target = helper();
    let mut command = driver();
    command.env("SIRALOS_RELAUNCH_DRIVER_PROGRAM", &target);
    command.env(
        "SIRALOS_RELAUNCH_DRIVER_ARGS",
        serde_json::to_string(&["--exit", "7"]).expect("driver args json"),
    );
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.current_dir(&root);
    let output = command.output().expect("run the relaunch driver");
    assert_eq!(output.status.code(), Some(7));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("RELAUNCH-MESSAGE"),
        "the path-free message survives the handoff"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn host_backend_refuses_an_unmanaged_plain_entry_and_reopens_it() {
    let root = scratch("host-unmanaged");
    let state = root.join("state");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let entry = bin.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    let old_bytes = b"last generation plain entry".to_vec();
    std::fs::write(&entry, &old_bytes).expect("old entry");

    let candidate = b"candidate bytes that are never activated".to_vec();
    let stage = write_stage(&root, "stage", &candidate, "build-run-unmanaged");
    let built = Built {
        stage_root: stage,
        run_id: "build-run-unmanaged".to_owned(),
        version: VERSION.to_owned(),
        digest: sha256_hex(&candidate),
    };
    let input = RebuildInput {
        workspace_root: root.join("workspace"),
        repository: None,
        state_dir: Some(state.clone()),
        installation: entry.clone(),
    };
    let args = vec![OsString::from("--cwd"), OsString::from("demo")];
    let mut backend = HostActivationBackend::new(built);
    let mut phases = Vec::new();
    let plan =
        attempt(&input, &args, &mut backend, &mut |phase| phases.push(phase));

    assert_eq!(phases, vec![Phase::Building, Phase::Activating]);
    assert_eq!(plan.executable(), entry.as_path());
    assert_eq!(plan.args(), args.as_slice());
    assert!(plan.message().contains(SELF_ACTIVATE_INSTALLATION_UNMANAGED));
    assert!(plan.message().contains("siralos self install --entry <path>"));
    assert!(plan.message().contains("the new build is not active"));
    assert!(plan.message().contains("opening the last generation"));
    assert!(!plan.message().contains("self-rebuild ok"));
    assert!(plan.running_claim().is_none());
    assert!(backend.activated.borrow().is_none());
    assert_eq!(std::fs::read(&entry).expect("entry"), old_bytes);
    assert!(
        !state.join("self").join("installations").exists(),
        "refusal created no launcher installation state"
    );
    let key = entry_key(&entry).expect("entry key");
    assert!(
        !state.join("self").join(format!("installation-{key}.json")).exists()
    );
    for entry in std::fs::read_dir(&bin).expect("bin dir") {
        let name = entry.expect("entry").file_name();
        assert_eq!(
            name,
            OsString::from(format!("siralos{}", std::env::consts::EXE_SUFFIX)),
            "no staged or rollback files are left beside the entry"
        );
    }
    let record = siralos_adapters::self_failure::read_last_failure(&state)
        .expect("failure record readable")
        .expect("failure record exists");
    assert_eq!(record.step(), "activation");
    assert_eq!(record.code(), SELF_ACTIVATE_INSTALLATION_UNMANAGED);
    assert!(record.detail().contains("siralos self install --entry <path>"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn host_backend_launcher_success_commits_generation_plus_one_and_opens_the_new_image()
 {
    let root = scratch("host-launcher");
    let state = root.join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let entry = bin.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&entry, b"launcher entry placeholder").expect("entry");

    // Generation 1: the actual launcher-owned installation layout. The file,
    // digest and journal operations are the real host seam; only the binary
    // health check result is injected.
    let old_stage = write_stage(
        &root,
        "old-stage",
        b"old launcher image bytes",
        "run-old",
    );
    let launcher = root.join("launcher.bin");
    std::fs::write(&launcher, b"launcher-bytes").expect("launcher");
    let request = InstallRequest::new(&entry, &launcher, &state)
        .with_stage(&old_stage)
        .with_run_id("run-old");
    install_launcher(&request, &HealthFakingSeam)
        .expect("initial launcher installation");
    let initial: serde_json::Value = serde_json::from_slice(
        &std::fs::read(journal_path(&state, &entry)).expect("initial journal"),
    )
    .expect("initial journal json");
    assert_eq!(initial["generation"], 1);
    let old_digest = initial["current"]["digest"]
        .as_str()
        .expect("old current digest")
        .to_owned();
    let old_image = image_path(&state, &entry, &old_digest);
    assert!(old_image.is_file(), "the running image path exists");

    let candidate = b"launcher candidate bytes".to_vec();
    let candidate_digest = sha256_hex(&candidate);
    let stage = write_stage(&root, "stage", &candidate, "build-run-launcher");
    let built = Built {
        stage_root: stage,
        run_id: "build-run-launcher".to_owned(),
        version: VERSION.to_owned(),
        digest: candidate_digest.clone(),
    };
    let input = RebuildInput {
        workspace_root: root.join("workspace"),
        repository: None,
        state_dir: Some(state.clone()),
        installation: old_image.clone(),
    };
    let mut backend = HostActivationBackend::new(built);
    let plan = attempt(
        &input,
        &[OsString::from("--cwd"), OsString::from("demo")],
        &mut backend,
        &mut |_| {},
    );

    let expected = image_path(&state, &entry, &candidate_digest);
    assert_eq!(plan.executable(), expected.as_path());
    assert!(
        plan.running_claim()
            .is_some_and(|claim| claim.contains("new build is now running"))
    );
    assert!(plan.message().contains("self-rebuild ok"), "{}", plan.message());
    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(journal_path(&state, &entry)).expect("journal"),
    )
    .expect("journal json");
    assert_eq!(journal["generation"], 2);
    assert_eq!(journal["current"]["digest"], candidate_digest);
    assert_eq!(journal["rollback"]["digest"], old_digest);
    assert!(
        expected.is_file(),
        "the new content-addressed image was published"
    );
    assert!(
        old_image.is_file(),
        "the previous image stays as the recorded rollback"
    );
    assert!(
        backend.activated.borrow().is_some(),
        "the real HostBackend activation was exercised"
    );
    let _ = std::fs::remove_dir_all(&root);
}
