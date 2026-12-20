//! `/self-rebuild`: rebuild the running Siralos, then close the TUI session
//! and open the result (or the last generation) in the same terminal.
//!
//! The build is the same adapter call as `siralos self build` (stage under
//! the trusted state directory, pinned toolchain, locked offline release
//! build, candidate health check, durable failure record). The activation is
//! the same shared adapter call as `siralos self activate` (launcher journal
//! compare-and-swap or the legacy rename-aside swap). This module only
//! sequences those two steps, derives the path-free terminal message and the
//! executable to open, and hands both to the terminal loop.
//!
//! The terminal loop closes the session (flush the conversation thread,
//! release its claim, stop the worker, restore the terminal) before anything
//! is printed or opened. This module owns no terminal state and no session
//! state; its inputs are plain values so the decisions are hermetically
//! testable with a fake [RebuildBackend] and a fake relaunch seam.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use siralos_adapters::self_activate::{
    ActivateRequest, ActivateSeam, HostSeam as ActivateHostSeam,
    SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH,
    SELF_ACTIVATE_INSTALLED_HEALTH_FAILED, SELF_ACTIVATE_RECORD_FAILED,
    SELF_ACTIVATE_RESTORE_FAILED, SELF_ACTIVATE_SWAP_FAILED, activate,
    activated_executable_path,
};
use siralos_adapters::self_build::{
    HostSeam as BuildHostSeam, SelfBuildRequest, run as run_self_build,
};
use siralos_adapters::self_failure::{
    SelfBuildFailureRecord, write_last_failure,
};

use super::TuiState;

/// The message printed when the session must stay open (and nothing was
/// built): a rebuild was requested while a turn is still active.
pub(super) const BUSY_REFUSAL: &str = "self-rebuild is unavailable while a turn is active; wait for the response to finish and try again";

/// The message printed in a one-run scoped session: its conversation is
/// never persisted, so a rebuild could not carry it across the restart.
pub(super) const SCOPED_REFUSAL: &str =
    "self-rebuild is unavailable in a scoped session; this session stays open";

/// Why `/self-rebuild` cannot run from this TUI state right now.
///
/// `None` means idle: no active model turn and no trusted input modal
/// waiting for the user. Scoped sessions are refused because they never read
/// or save a conversation thread (ADR 0047), so the restart could not carry
/// this conversation.
#[must_use]
pub(super) fn idle_refusal(
    state: &TuiState,
    scoped: bool,
) -> Option<&'static str> {
    if scoped {
        return Some(SCOPED_REFUSAL);
    }
    if state.busy_since.is_some()
        || super::tui_loop::awaiting_user_input_state(state)
    {
        return Some(BUSY_REFUSAL);
    }
    None
}

/// Where one `/self-rebuild` attempt builds from and which installation it
/// may replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildInput {
    /// The workspace whose source is built.
    pub workspace_root: PathBuf,
    /// The repository guard that refuses a stage inside it.
    pub repository: Option<PathBuf>,
    /// The trusted state directory that owns stages and the journal.
    pub state_dir: Option<PathBuf>,
    /// The executable the user was running before the rebuild: the last
    /// generation, and (with `state_dir`) the installation to activate.
    pub installation: PathBuf,
}

/// One successful build, reduced to what activation and the message need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// The stage root the adapter wrote (passed to activation explicitly).
    pub stage_root: PathBuf,
    /// The build run id.
    pub run_id: String,
    /// The candidate version.
    pub version: String,
    /// The candidate SHA-256.
    pub digest: String,
}

/// The path-free first failure of a build: the same fields the self-build
/// summary line prints today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildFailed {
    /// The build run id.
    pub run_id: String,
    /// The first failing step.
    pub step: String,
    /// The typed failure code.
    pub code: String,
    /// The fixed path-free detail phrase.
    pub detail: String,
}

/// One completed activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activated {
    /// The activation run id.
    pub run_id: String,
    /// The activated candidate version.
    pub version: String,
    /// The activated candidate SHA-256.
    pub digest: String,
}

/// One typed activation refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationFailed {
    /// The activation run id.
    pub run_id: String,
    /// The typed refusal code.
    pub code: String,
    /// The fixed path-free detail phrase.
    pub detail: String,
}

/// The two external actions of one attempt: the build seam and the
/// activation seam. Production uses the shared adapters; tests inject a
/// fake so no compiler and no health-check child is ever spawned.
pub trait RebuildBackend {
    /// Run the same build as `siralos self build`.
    fn build(&mut self, input: &RebuildInput) -> Result<Built, BuildFailed>;
    /// Run the same activation as `siralos self activate` for the candidate
    /// that build just produced.
    fn activate(
        &mut self,
        input: &RebuildInput,
        built: &Built,
    ) -> Result<Activated, ActivationFailed>;
}

/// The production backend: the shared self-build and self-activate adapters
/// with their host seams, exactly as the two `siralos self` commands call
/// them.
pub struct HostBackend;

impl RebuildBackend for HostBackend {
    fn build(&mut self, input: &RebuildInput) -> Result<Built, BuildFailed> {
        let request = SelfBuildRequest::new(
            &input.workspace_root,
            input.repository.as_deref(),
            input.state_dir.as_deref(),
        );
        match run_self_build(&request, &BuildHostSeam) {
            Ok(success) => Ok(Built {
                stage_root: success.stage_root().to_path_buf(),
                run_id: success.run_id().to_owned(),
                version: success.version().to_owned(),
                digest: success.candidate_digest().to_owned(),
            }),
            Err(failure) => Err(BuildFailed {
                run_id: failure.run_id().to_owned(),
                step: failure.step().to_owned(),
                code: failure.code().to_owned(),
                detail: failure.detail().to_owned(),
            }),
        }
    }

    fn activate(
        &mut self,
        input: &RebuildInput,
        built: &Built,
    ) -> Result<Activated, ActivationFailed> {
        self.activate_with_seam(input, built, &ActivateHostSeam)
    }
}

impl HostBackend {
    /// Run the shared activation for a candidate through an explicit seam.
    /// Production passes the host seam; tests can substitute one that fakes
    /// only the health check while every file, digest, journal and swap
    /// operation stays real.
    pub fn activate_with_seam(
        &mut self,
        input: &RebuildInput,
        built: &Built,
        seam: &dyn ActivateSeam,
    ) -> Result<Activated, ActivationFailed> {
        let Some(state_dir) = input.state_dir.as_deref() else {
            return Err(ActivationFailed {
                run_id: built.run_id.clone(),
                code: "SELF_ACTIVATE_STATE_INVALID".to_owned(),
                detail: "the trusted state directory is unavailable"
                    .to_owned(),
            });
        };
        let request = ActivateRequest::new(&input.installation, state_dir)
            .with_stage(&built.stage_root);
        match activate(&request, seam) {
            Ok(success) => Ok(Activated {
                run_id: success.run_id().to_owned(),
                version: success.candidate_version().to_owned(),
                digest: success.candidate_digest().to_owned(),
            }),
            Err(failure) => Err(ActivationFailed {
                run_id: failure.run_id().to_owned(),
                code: failure.code().to_owned(),
                detail: failure.detail().to_owned(),
            }),
        }
    }
}

/// One stage of the attempt, for the frontend's building indication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The build is running (blocking; this can take a while).
    Building,
    /// The build passed and activation is running.
    Activating,
}

/// The complete plan after one `/self-rebuild` attempt: the path-free
/// message to print on the restored terminal and the executable to open in
/// its place with the original arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaunchPlan {
    executable: PathBuf,
    args: Vec<OsString>,
    message: String,
    /// Printed only after the replacement process was actually started.
    running_claim: Option<String>,
}

impl RelaunchPlan {
    /// Build one relaunch plan for a caller outside the TUI loop (the
    /// process-handoff API and the integration tests). The `/self-rebuild`
    /// flow builds its own plan from the attempt outcome.
    #[must_use]
    pub fn new(
        executable: PathBuf,
        args: Vec<OsString>,
        message: String,
    ) -> Self {
        Self { executable, args, message, running_claim: None }
    }

    /// Attach the path-free line that may only be printed after the
    /// replacement process actually started.
    #[must_use]
    pub fn with_running_claim(mut self, claim: impl Into<String>) -> Self {
        self.running_claim = Some(claim.into());
        self
    }

    /// The executable to open.
    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// The original arguments, unchanged (without argv[0]).
    #[must_use]
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The path-free message to print on the restored terminal.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The path-free line to print only once the replacement has started.
    #[must_use]
    pub fn running_claim(&self) -> Option<&str> {
        self.running_claim.as_deref()
    }

    /// Append one path-free warning line (for example the terminal could not
    /// be fully restored). The rebuild message is never dropped for it.
    pub(super) fn push_warning(&mut self, warning: &str) {
        if !self.message.ends_with('\n') {
            self.message.push('\n');
        }
        self.message.push_str("siralos: warning: ");
        self.message.push_str(warning);
        self.message.push('\n');
    }

    /// Append one path-free notice line (for example a thread-save refusal
    /// answered by the flush) to the message printed after terminal restore.
    pub(super) fn push_notice(&mut self, notice: &str) {
        let notice = notice.trim_end_matches(['\r', '\n']);
        if notice.is_empty() {
            return;
        }
        if !self.message.ends_with('\n') {
            self.message.push('\n');
        }
        self.message.push_str(notice);
        self.message.push('\n');
    }
}

/// Run one attempt: build, then activate only after a passing build.
///
/// The path-free message names the failing step and code for a build failure,
/// names the typed activation refusal for a refused activation, and never
/// claims the new build is active in either case. On a passing build and a
/// successful activation the executable to open is the new content-addressed
/// image of a launcher-owned installation or the switched legacy entry path.
pub fn attempt(
    input: &RebuildInput,
    args: &[OsString],
    backend: &mut dyn RebuildBackend,
    on_phase: &mut dyn FnMut(Phase),
) -> RelaunchPlan {
    on_phase(Phase::Building);
    let built = match backend.build(input) {
        Ok(built) => built,
        Err(failed) => {
            return RelaunchPlan {
                executable: input.installation.clone(),
                args: args.to_vec(),
                message: failed_build_message(&failed),
                running_claim: None,
            };
        }
    };
    on_phase(Phase::Activating);
    let activated = match backend.activate(input, &built) {
        Ok(activated) => activated,
        Err(failed) => {
            record_activation_failure(
                input.state_dir.as_deref(),
                &built,
                &failed,
            );
            let executable = failed_activation_executable(input, &failed);
            return RelaunchPlan {
                executable,
                args: args.to_vec(),
                message: failed_activation_message(&failed),
                running_claim: None,
            };
        }
    };
    let resolved = input.state_dir.as_deref().and_then(|state_dir| {
        activated_executable_path(
            state_dir,
            &input.installation,
            &activated.digest,
        )
    });
    match resolved {
        Some(executable) => RelaunchPlan {
            executable,
            args: args.to_vec(),
            message: activated_message(&activated),
            running_claim: Some(running_claim_message()),
        },
        None => RelaunchPlan {
            executable: input.installation.clone(),
            args: args.to_vec(),
            message: concat!(
                "siralos: the new Siralos was activated, but its executable could not be resolved; ",
                "opening the last generation\n"
            )
            .to_owned(),
            running_claim: None,
        },
    }
}

/// The path-free terminal message for a failed build: names the step and the
/// code as the self-build summary does, and says the last generation opens.
#[must_use]
pub(super) fn failed_build_message(failed: &BuildFailed) -> String {
    format!(
        "siralos: failed to build the new Siralos\nsiralos: self build failed at {}: {} ({}) for run {}\nsiralos: opening the last generation - the Siralos that was already running\n",
        failed.step, failed.code, failed.detail, failed.run_id
    )
}

/// The path-free terminal message for a refused activation: the typed refusal,
/// the fact that the new build is not active, and the last generation.
#[must_use]
pub(super) fn failed_activation_message(failed: &ActivationFailed) -> String {
    format!(
        "siralos: failed to activate the new Siralos: {} ({}) for run {}\nsiralos: the new build is not active; opening the last generation - the Siralos that was already running\n",
        failed.code, failed.detail, failed.run_id
    )
}

/// The executable that is still the last generation after an activation
/// refusal.
///
/// Launcher-owned installations never rename images: a refusal leaves the
/// journal untouched, so `installation` is still the running binary. A legacy
/// rename-aside activation can refuse after the first rename (a record write
/// or the installed health check failed): the previous image then sits at the
/// run-tied rollback name `<installed>.rollback-<run-id>` while the candidate
/// may occupy the installation path. When that rollback file exists it is the
/// binary the user was running and is the one to open; otherwise the
/// installation path still holds it.
fn failed_activation_executable(
    input: &RebuildInput,
    failed: &ActivationFailed,
) -> PathBuf {
    let post_swap = matches!(
        failed.code.as_str(),
        SELF_ACTIVATE_SWAP_FAILED
            | SELF_ACTIVATE_RECORD_FAILED
            | SELF_ACTIVATE_RESTORE_FAILED
            | SELF_ACTIVATE_INSTALLED_HEALTH_FAILED
            | SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH
    );
    if post_swap && let Some(file_name) = input.installation.file_name() {
        let mut rollback_name = file_name.to_os_string();
        rollback_name.push(format!(".rollback-{}", failed.run_id));
        let rollback = input.installation.with_file_name(rollback_name);
        if rollback.is_file() {
            return rollback;
        }
    }
    input.installation.clone()
}
/// The path-free terminal message for a passing build and activation.
#[must_use]
pub(super) fn activated_message(activated: &Activated) -> String {
    format!(
        "siralos: self-rebuild ok: version {}, sha256 {}, run {}\n",
        activated.version, activated.digest, activated.run_id
    )
}

/// The path-free success line printed only after the replacement started.
#[must_use]
pub(super) fn running_claim_message() -> String {
    "siralos: new build is now running\n".to_owned()
}

/// Record a refused activation in the durable last-failure record so the
/// last-generation session sees the typed refusal in its context (the same
/// context segment a failed build produces). Best effort: the callers still
/// report the refusal if the record cannot be written.
fn record_activation_failure(
    state_dir: Option<&Path>,
    built: &Built,
    failed: &ActivationFailed,
) {
    let Some(state_dir) = state_dir else { return };
    let record = SelfBuildFailureRecord::new(
        &failed.run_id,
        "activation",
        &failed.code,
        &failed.detail,
        Some(&built.version),
        None,
    );
    let _ = write_last_failure(state_dir, &record);
}

/// Build the command that opens the replacement: original arguments, inherited
/// environment and working directory, inherited stdin/stdout/stderr.
pub(super) fn command_for(plan: &RelaunchPlan) -> Command {
    let mut command = Command::new(&plan.executable);
    command.args(&plan.args);
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::inherit());
    command.stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        // Mirror the launcher: an interactive TUI keeps its console, while a
        // non-terminal (test) child is started with CREATE_NO_WINDOW.
        use std::io::IsTerminal as _;
        if !(std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal())
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
    }
    command
}

/// Print the path-free outcome on the restored terminal, open the replacement
/// with the inherited stdio, wait for it, and return its exit status.
///
/// This is the one production relaunch. It runs after the TUI has closed and
/// its terminal has been restored, so the old session can never touch the
/// terminal again and the replacement owns it completely.
pub fn execute_relaunch(plan: &RelaunchPlan) -> i32 {
    use std::io::Write as _;
    {
        let mut out = std::io::stdout();
        let safe = crate::sanitize::sanitize_for_display(&plan.message);
        let _ = out.write_all(safe.as_bytes());
        let _ = out.flush();
    }
    let mut child = match command_for(plan).spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!(
                "siralos: failed to open the replacement Siralos: {error}"
            );
            return 1;
        }
    };
    if let Some(claim) = plan.running_claim() {
        let mut out = std::io::stdout();
        let safe = crate::sanitize::sanitize_for_display(claim);
        let _ = out.write_all(safe.as_bytes());
        let _ = out.flush();
    }
    match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!(
                "siralos: failed to wait for the replacement Siralos: {error}"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn input(root: &Path, installation: &Path) -> RebuildInput {
        RebuildInput {
            workspace_root: root.join("workspace"),
            repository: None,
            state_dir: Some(root.join("state")),
            installation: installation.to_path_buf(),
        }
    }

    fn built(root: &Path) -> Built {
        Built {
            stage_root: root.join("stage"),
            run_id: "run-new".to_owned(),
            version: "1.2.3".to_owned(),
            digest: "a".repeat(64),
        }
    }

    fn activated() -> Activated {
        Activated {
            run_id: "run-activate".to_owned(),
            version: "1.2.3".to_owned(),
            digest: "a".repeat(64),
        }
    }

    struct FakeBackend {
        build: Option<Result<Built, BuildFailed>>,
        activate: Option<Result<Activated, ActivationFailed>>,
        /// The stage root each activation was given, in call order.
        activated_stages: Rc<RefCell<Vec<PathBuf>>>,
    }

    impl FakeBackend {
        fn new(
            build: Result<Built, BuildFailed>,
            activate: Result<Activated, ActivationFailed>,
        ) -> Self {
            Self {
                build: Some(build),
                activate: Some(activate),
                activated_stages: Rc::new(RefCell::new(Vec::new())),
            }
        }
    }

    impl RebuildBackend for FakeBackend {
        fn build(
            &mut self,
            _input: &RebuildInput,
        ) -> Result<Built, BuildFailed> {
            self.build.take().expect("one build")
        }

        fn activate(
            &mut self,
            _input: &RebuildInput,
            _built: &Built,
        ) -> Result<Activated, ActivationFailed> {
            self.activated_stages.borrow_mut().push(_built.stage_root.clone());
            self.activate.take().expect("one activation")
        }
    }

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(0);
            let sequence =
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "siralos-self-rebuild-{label}-{}-{sequence}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("workspace"))
                .expect("workspace");
            std::fs::create_dir_all(root.join("state")).expect("state");
            let bin = root.join("bin");
            std::fs::create_dir_all(&bin).expect("bin");
            Self { root }
        }

        fn installation(&self) -> PathBuf {
            let path = self
                .root
                .join("bin")
                .join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&path, b"last generation").expect("installation");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn failed_build_never_activates_and_opens_the_same_binary_with_the_original_args()
     {
        let scratch = Scratch::new("build-fail");
        let installation = scratch.installation();
        let mut backend = FakeBackend::new(
            Err(BuildFailed {
                run_id: "run-77".to_owned(),
                step: "build".to_owned(),
                code: "SELF_BUILD_BUILD_EXIT_NONZERO".to_owned(),
                detail: "the cargo build did not complete successfully"
                    .to_owned(),
            }),
            Ok(activated()),
        );
        let args = args(&["--cwd", "a dir with spaces", "--stdio"]);
        let mut observed = Vec::new();
        let plan = attempt(
            &input(&scratch.root, &installation),
            &args,
            &mut backend,
            &mut |phase| observed.push(phase),
        );
        assert_eq!(observed, vec![Phase::Building]);
        assert!(
            backend.activated_stages.borrow().is_empty(),
            "no activation attempt"
        );
        assert_eq!(plan.executable(), installation.as_path());
        assert_eq!(plan.args(), args.as_slice());
        assert!(
            plan.message().contains("failed to build"),
            "{}",
            plan.message()
        );
        assert!(
            plan.message().contains("self build failed at build:"),
            "{}",
            plan.message()
        );
        assert!(
            plan.message().contains("SELF_BUILD_BUILD_EXIT_NONZERO"),
            "{}",
            plan.message()
        );
        assert!(!plan.message().contains("new build is now running"));
        assert!(plan.running_claim().is_none());
        assert!(
            !plan
                .message()
                .contains(&scratch.root.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn a_passing_build_activates_and_opens_the_switched_legacy_entry() {
        let scratch = Scratch::new("legacy-ok");
        let installation = scratch.installation();
        let mut backend =
            FakeBackend::new(Ok(built(&scratch.root)), Ok(activated()));
        let args = args(&["--cwd", "demo"]);
        let mut observed = Vec::new();
        let plan = attempt(
            &input(&scratch.root, &installation),
            &args,
            &mut backend,
            &mut |phase| observed.push(phase),
        );
        assert_eq!(observed, vec![Phase::Building, Phase::Activating]);
        assert_eq!(
            backend.activated_stages.borrow().as_slice(),
            [scratch.root.join("stage")].as_slice(),
            "activation is given the stage the build just wrote"
        );
        assert_eq!(plan.executable(), installation.as_path());
        assert_eq!(plan.args(), args.as_slice());
        assert!(
            plan.running_claim().is_some_and(
                |claim| claim.contains("new build is now running")
            ),
            "the running claim is delayed until after spawn: {:?}",
            plan.running_claim()
        );
        assert!(
            plan.message().contains("self-rebuild ok"),
            "{}",
            plan.message()
        );
    }

    #[test]
    fn a_passing_build_on_a_launcher_owned_image_opens_the_new_image() {
        use siralos_adapters::self_activate::entry_key;
        let scratch = Scratch::new("launcher-ok");
        let entry = scratch.installation();
        let key = entry_key(&entry).expect("entry key");
        let images = scratch
            .root
            .join("state")
            .join("self")
            .join("installations")
            .join(&key)
            .join("images");
        std::fs::create_dir_all(&images).expect("images");
        let old = "b".repeat(64);
        let old_image =
            images.join(format!("{old}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&old_image, b"old image").expect("old image");
        let journal =
            images.parent().expect("installation root").join("journal.json");
        std::fs::write(&journal, b"{}").expect("journal placeholder");
        // The running executable is the old content-addressed image, which
        // identifies the installation key by its own path.
        let mut backend =
            FakeBackend::new(Ok(built(&scratch.root)), Ok(activated()));
        let plan = attempt(
            &input(&scratch.root, &old_image),
            &args(&[]),
            &mut backend,
            &mut |_| {},
        );
        let expected = images.join(format!(
            "{}{}",
            "a".repeat(64),
            std::env::consts::EXE_SUFFIX
        ));
        assert_eq!(plan.executable(), expected.as_path());
        assert!(
            plan.running_claim().is_some_and(
                |claim| claim.contains("new build is now running")
            )
        );
    }

    #[test]
    fn a_launcher_owned_entry_opens_the_new_content_addressed_image() {
        use siralos_adapters::self_activate::entry_key;
        let scratch = Scratch::new("launcher-entry");
        let entry = scratch.installation();
        let key = entry_key(&entry).expect("entry key");
        let root = scratch
            .root
            .join("state")
            .join("self")
            .join("installations")
            .join(&key);
        std::fs::create_dir_all(root.join("images")).expect("images");
        std::fs::write(root.join("journal.json"), b"{}").expect("journal");
        let mut backend =
            FakeBackend::new(Ok(built(&scratch.root)), Ok(activated()));
        let plan = attempt(
            &input(&scratch.root, &entry),
            &args(&[]),
            &mut backend,
            &mut |_| {},
        );
        assert_eq!(
            plan.executable(),
            root.join("images")
                .join(format!(
                    "{}{}",
                    "a".repeat(64),
                    std::env::consts::EXE_SUFFIX
                ))
                .as_path()
        );
    }

    #[test]
    fn a_refused_activation_never_claims_the_new_build_and_opens_the_last_generation()
     {
        let scratch = Scratch::new("activate-refused");
        let installation = scratch.installation();
        let mut backend = FakeBackend::new(
            Ok(built(&scratch.root)),
            Err(ActivationFailed {
                run_id: "run-activate".to_owned(),
                code: "SELF_ACTIVATE_JOURNAL_CONFLICT".to_owned(),
                detail: "the installation journal changed concurrently"
                    .to_owned(),
            }),
        );
        let args = args(&["--cwd", "demo"]);
        let plan = attempt(
            &input(&scratch.root, &installation),
            &args,
            &mut backend,
            &mut |_| {},
        );
        assert_eq!(backend.activated_stages.borrow().len(), 1);
        assert_eq!(plan.executable(), installation.as_path());
        assert_eq!(plan.args(), args.as_slice());
        assert!(
            plan.message().contains("SELF_ACTIVATE_JOURNAL_CONFLICT"),
            "{}",
            plan.message()
        );
        assert!(plan.message().contains("the new build is not active"));
        assert!(!plan.message().contains("new build is now running"));
        assert!(plan.running_claim().is_none());
        // The typed refusal lands in the durable last-failure record so the
        // last-generation session gets the context segment.
        let record = siralos_adapters::self_failure::read_last_failure(
            &scratch.root.join("state"),
        )
        .expect("record readable")
        .expect("record exists");
        assert_eq!(record.step(), "activation");
        assert_eq!(record.code(), "SELF_ACTIVATE_JOURNAL_CONFLICT");
    }

    #[test]
    fn idle_guard_refuses_a_busy_turn_waiting_input_and_a_scoped_session() {
        let mut state = TuiState::new();
        assert_eq!(idle_refusal(&state, false), None);
        state.busy_since = Some(std::time::Instant::now());
        assert_eq!(idle_refusal(&state, false), Some(BUSY_REFUSAL));
        state.busy_since = None;
        // Streamed text is applied to the transcript immediately now, so an
        // unfinished answer tail is not a pending-reveal blocker.
        state.push_stream_text("partial");
        assert_eq!(idle_refusal(&state, false), None);
        state.begin_outside_path_prompt(0);
        assert_eq!(idle_refusal(&state, false), Some(BUSY_REFUSAL));
        state.cancel_outside_path();
        assert_eq!(idle_refusal(&state, true), Some(SCOPED_REFUSAL));
        assert_eq!(idle_refusal(&state, false), None);
    }

    #[test]
    fn a_teardown_warning_is_appended_without_losing_the_outcome_message() {
        let mut plan = RelaunchPlan::new(
            PathBuf::from("siralos.exe"),
            args(&[]),
            "siralos: failed to build the new Siralos: step build, code X\n"
                .to_owned(),
        );
        plan.push_warning("the terminal could not be fully restored: io");
        assert!(plan.message().contains("failed to build the new Siralos"));
        assert!(
            plan.message()
                .contains("warning: the terminal could not be fully restored")
        );
        assert!(plan.message().ends_with('\n'));
    }
    #[test]
    fn dispatch_refuses_self_rebuild_while_a_turn_is_active() {
        use crate::interactive::{SlashCommand, tui_loop};
        use crate::session_worker::worker_source_tests::scripted;
        use crate::tui::TuiSink;

        let state = Rc::new(RefCell::new(TuiState::new()));
        state.borrow_mut().busy_since = Some(std::time::Instant::now());
        let mut scripted = scripted();
        let mut sink = TuiSink::new(Rc::clone(&state));
        let pane = Rc::new(RefCell::new(None));
        let mut progress = || false;
        let mut reasoning = |_text: &str| {};
        let exit = tui_loop::dispatch_tui_command(
            &SlashCommand::SelfRebuild,
            Path::new("workspace"),
            Path::new("config.json"),
            false,
            &state,
            &mut sink,
            &mut scripted.source,
            &pane,
            &mut progress,
            &mut reasoning,
        )
        .expect("dispatch");
        assert!(!exit, "the session stays open");
        let transcript = state.borrow().transcript_lines.join("\n");
        assert!(
            transcript.contains("unavailable while a turn is active"),
            "{transcript}"
        );
        assert!(
            scripted.commands.try_recv().is_err(),
            "a refused rebuild sends no worker command"
        );
    }
    #[test]
    fn command_for_keeps_the_original_arguments_and_inherits_stdio() {
        let plan = RelaunchPlan {
            executable: PathBuf::from("C:/somewhere/siralos.exe"),
            args: args(&["--cwd", "a dir with spaces", "--stdio"]),
            message: "message\n".to_owned(),
            running_claim: None,
        };
        let command = command_for(&plan);
        assert_eq!(command.get_program(), plan.executable().as_os_str());
        let got: Vec<OsString> =
            command.get_args().map(|arg| arg.to_os_string()).collect();
        assert_eq!(got, plan.args());
        assert_eq!(command.get_envs().count(), 0, "environment is inherited");
    }

    #[test]
    fn a_failed_legacy_activation_reopens_the_run_tied_rollback_image_not_the_candidate()
     {
        let scratch = Scratch::new("legacy-partial");
        let installation = scratch.installation();
        std::fs::write(&installation, b"the candidate was installed")
            .expect("candidate");
        let rollback = installation.with_file_name(format!(
            "siralos{}.rollback-run-77",
            std::env::consts::EXE_SUFFIX
        ));
        std::fs::write(&rollback, b"the last generation").expect("rollback");
        let mut backend = FakeBackend::new(
            Ok(built(&scratch.root)),
            Err(ActivationFailed {
                run_id: "run-77".to_owned(),
                code: "SELF_ACTIVATE_RECORD_FAILED".to_owned(),
                detail: "the candidate is installed and healthy but the installation record could not be updated".to_owned(),
            }),
        );
        let plan = attempt(
            &input(&scratch.root, &installation),
            &args(&[]),
            &mut backend,
            &mut |_| {},
        );
        assert_eq!(
            plan.executable(),
            rollback.as_path(),
            "the previous image at the run-tied rollback name is the last generation"
        );
        assert!(plan.message().contains("the new build is not active"));
        assert!(plan.running_claim().is_none());
    }

    #[test]
    fn an_early_activation_refusal_does_not_take_a_rollback_named_file_for_the_last_generation()
     {
        let scratch = Scratch::new("legacy-rollback-exists");
        let installation = scratch.installation();
        let rollback = installation.with_file_name(format!(
            "siralos{}.rollback-run-77",
            std::env::consts::EXE_SUFFIX
        ));
        std::fs::write(&rollback, b"not ours").expect("foreign rollback name");
        let mut backend = FakeBackend::new(
            Ok(built(&scratch.root)),
            Err(ActivationFailed {
                run_id: "run-77".to_owned(),
                code: "SELF_ACTIVATE_ROLLBACK_EXISTS".to_owned(),
                detail: "the failed image name is already in use".to_owned(),
            }),
        );
        let plan = attempt(
            &input(&scratch.root, &installation),
            &args(&[]),
            &mut backend,
            &mut |_| {},
        );
        assert_eq!(plan.executable(), installation.as_path());
    }

    #[test]
    fn flush_notices_are_appended_to_the_relaunch_message() {
        let mut plan = RelaunchPlan::new(
            PathBuf::from("siralos.exe"),
            args(&[]),
            "siralos: self-rebuild ok: version 1.0.0\n".to_owned(),
        );
        plan.push_notice("siralos: the saved conversation thread was not saved: the snapshot exceeds its size limit\n");
        let message = plan.message();
        assert!(message.contains("self-rebuild ok"), "{message}");
        assert!(
            message.contains("the saved conversation thread was not saved"),
            "{message}"
        );
        assert!(!message.contains("warning:"));
    }

    #[test]
    fn the_tui_loop_flushes_joins_restores_and_then_returns_the_relaunch() {
        let source = include_str!("tui_loop.rs");
        let branch = source
            .find("if let SlashCommand::SelfRebuild = command")
            .expect("the in-loop self-rebuild branch");
        let guard = branch
            + source[branch..]
                .find("self_rebuild::idle_refusal(")
                .expect("the idle guard");
        let exe = branch
            + source[branch..]
                .find("std::env::current_exe()")
                .expect("the running executable");
        let begin = branch
            + source[branch..]
                .find("tui_state.borrow_mut().begin_turn(")
                .expect("begin_turn after the branch");
        assert!(
            guard < exe && exe < begin,
            "the idle guard is evaluated before the command opens a turn"
        );
        let flush = source
            .find("WorkerCommand::FlushThread")
            .expect("the thread flush command");
        let shutdown = source
            .find("let shutdown_result = worker.shutdown_result();")
            .expect("the worker join");
        let restore =
            source.find("_guard.restore()").expect("terminal restore");
        let returned = source
            .find("return Ok(TuiRunOutcome::Relaunch(plan));")
            .expect("the relaunch outcome");
        assert!(
            branch < flush
                && flush < shutdown
                && shutdown < restore
                && restore < returned,
            "the loop saves the thread, joins the worker, restores the terminal, then returns the relaunch"
        );
    }

    #[test]
    fn the_usage_text_lists_the_self_rebuild_command() {
        assert!(
            include_str!("../main.rs")
                .contains("Interactive command: /self-rebuild")
        );
    }
}
