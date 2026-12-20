//! Argument parsing, interactive rendering, and harness logic for the
//! `siralos` binaries.
//!
//! The default binary path composes the read-only R7.4 configuration,
//! deterministic provider, workspace Tools, and R7.3 projection before
//! handing presentation to the CLI-owned interactive session. The
//! projection and permission semantics remain in `siralos-core`.
//!
//! The ADR 0033 differential harness is **not** part of this crate: it
//! lives in the excluded `harness/` workspace, which is also the only
//! component that depends on the external Godot module crate. This crate
//! has no feature flags and no external module dependency, so a bare
//! `git clone` builds the product without a sibling checkout.

pub mod configuration;
#[cfg(windows)]
pub mod desktop;
pub mod evaluation;
pub mod headless;
pub mod interactive;
pub mod launcher;
pub mod output;
pub mod recovery;
pub mod recovery_attempt;
pub mod sanitize;
pub mod self_activate;
pub mod self_build;
pub mod self_install;
mod self_output;
pub mod session_worker;
pub mod tui;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Outcome of parsing the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Start the interactive terminal session (auto: TUI on TTY, stdio otherwise).
    Interactive,
    /// Start the interactive terminal session forced to stdio (`--stdio`).
    Stdio,
    /// Open the one-run Windows Read permission picker before starting a
    /// scoped terminal session (`--permissions`).
    Permissions,
    /// Open the opt-in Windows desktop proof after the same one-run Read
    /// permission startup (`--desktop`).
    Desktop,
    /// Print the version and exit successfully.
    Version,
    /// Print usage and exit successfully.
    Help,
    /// Run one prompt without any interactive frontend (`--print`).
    Headless(HeadlessArgs),
    /// Write the advisory `siralos.lock` for the current workspace
    /// (`lock`).
    Lock,
    /// Validate a stage ledger and print or write its recovery report
    /// (`recovery report`).
    Recovery(RecoveryArgs),
    /// Stage one module folder, its crate source, and its known-good
    /// restore (`recovery stage`).
    RecoveryStage(RecoveryStageArgs),
    /// Verify the staged known-good artifact runs from its stored inputs
    /// (`recovery verify`).
    RecoveryVerify(RecoveryVerifyArgs),
    /// Build the staged crate source with its declared recipe
    /// (`recovery build`).
    RecoveryBuild(RecoveryBuildArgs),
    /// Run one bounded recovery attempt from a published stage
    /// (`recovery attempt`).
    RecoveryAttempt(RecoveryAttemptArgs),
    /// Install the exact verified artifact of a complete passing attempt
    /// (`recovery keep`).
    RecoveryKeep(RecoveryKeepArgs),
    /// Preview one published stage read-only before Keep
    /// (`recovery preview`).
    RecoveryPreview(RecoveryPreviewArgs),
    /// Run one recovery child from a plan (`--child --plan <file>`).
    RecoveryChild(RecoveryChildArgs),
    /// Build the host binary into one stage without activating it
    /// (`self build`).
    SelfBuild(SelfBuildArgs),
    /// Show or clear the durable last self-build failure record
    /// (`self failure [--clear]`).
    SelfFailure(SelfFailureArgs),
    /// Activate a successful self-built candidate over an installed executable
    /// (`self activate`).
    SelfActivate(SelfActivateArgs),
    /// Restore the recorded rollback image over an installed executable
    /// (`self rollback`).
    SelfRollback(SelfRollbackArgs),
    /// Install or migrate a stable-launcher entry (`self install`).
    SelfInstall(SelfInstallArgs),
}

/// Arguments of the `recovery report` invocation.
///
/// The command reads only the named stage directory and grants no authority of
/// its own: it validates the ledger the child wrote and renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryArgs {
    stage: PathBuf,
    write: bool,
    json: bool,
}

/// Arguments of the `recovery stage` invocation.
///
/// The command reads the workspace declaration, the module source tree, the
/// stored known-good bytes, and the stored lock, and writes one new stage
/// directory outside the repository and the workspace. It spawns nothing and
/// grants no authority of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryStageArgs {
    stage: PathBuf,
    module: String,
    source: Option<PathBuf>,
    repository: Option<PathBuf>,
}

impl RecoveryStageArgs {
    /// The stage root to create.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }

    /// The declared module id to stage.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// The crate source root the declared build inputs are relative to.
    #[must_use]
    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    /// An explicit repository root for the containment guard.
    #[must_use]
    pub fn repository(&self) -> Option<&Path> {
        self.repository.as_deref()
    }
}

/// Arguments of the `recovery verify` invocation.
///
/// The command reads one published stage's known-good side, stores the fixture
/// input under the stage, and runs the known-good artifact once through the
/// existing loader. It writes no recovery ledger (slice S5 owns that), builds
/// nothing, and starts no child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryVerifyArgs {
    stage: PathBuf,
    fixture: Option<PathBuf>,
}

impl RecoveryVerifyArgs {
    /// The stage root published by `recovery stage`.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }

    /// The fixture source to store, or `None` for the fixed default source.
    #[must_use]
    pub fn fixture(&self) -> Option<&Path> {
        self.fixture.as_deref()
    }
}

/// Arguments of the `recovery build` invocation.
///
/// The command reads one published stage, runs the declared recipe against its
/// crate source side, and prints a path-free summary. It stages nothing itself,
/// writes no recovery ledger (slice S5 owns that), and starts no child Siralos
/// process (slice S5 owns that too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryBuildArgs {
    stage: PathBuf,
}

impl RecoveryBuildArgs {
    /// One build request for a published stage.
    #[must_use]
    pub fn new(stage: PathBuf) -> Self {
        Self { stage }
    }

    /// The stage root published by `recovery stage`.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }
}

/// Arguments of the `recovery attempt` invocation.
///
/// The command validates one published stage, writes the attempt plan, and
/// launches the running executable as the child. It holds no conversation,
/// provider route, credential, or configuration path, and it hands the child
/// only the plan. With `--detach` the parent prints one bounded line with the
/// run id and returns while the child continues without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryAttemptArgs {
    stage: PathBuf,
    detach: bool,
}

impl RecoveryAttemptArgs {
    /// One attempt request for a published stage.
    #[must_use]
    pub fn new(stage: PathBuf) -> Self {
        Self { stage, detach: false }
    }

    /// The stage root published by `recovery stage`.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }

    /// Whether the parent should return after spawning the child.
    #[must_use]
    pub fn detach(&self) -> bool {
        self.detach
    }

    /// Request a detached attempt that outlives its parent.
    #[must_use]
    pub fn with_detach(mut self, detach: bool) -> Self {
        self.detach = detach;
        self
    }
}

/// Arguments of the `recovery keep` invocation.
///
/// The command reads one published stage and the current workspace, refuses
/// unless the stage holds a complete passing attempt, and installs the verified
/// artifact into the declared module path. It grants no authority of its own
/// and writes only the module component, its manifest, the workspace record,
/// and the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryKeepArgs {
    stage: PathBuf,
}

impl RecoveryKeepArgs {
    /// One keep request for a published stage.
    #[must_use]
    pub fn new(stage: PathBuf) -> Self {
        Self { stage }
    }

    /// The stage root published by `recovery stage`.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }
}

/// Arguments of the `recovery preview` invocation.
///
/// The command reads one published stage and the current workspace through the
/// same shared read-only probe `recovery keep` runs before committing, and
/// prints the attempt state, the generated report body labeled with the attempt
/// it describes, both labeled digests, and Keep eligibility. It writes
/// nothing, installs nothing, and runs nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPreviewArgs {
    stage: PathBuf,
    json: bool,
}

impl RecoveryPreviewArgs {
    /// One preview request for a published stage.
    #[must_use]
    pub fn new(stage: PathBuf) -> Self {
        Self { stage, json: false }
    }

    /// The stage root published by `recovery stage`.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }

    /// Whether to print one JSON record instead of the human summary.
    #[must_use]
    pub fn json(&self) -> bool {
        self.json
    }

    /// Request the JSON rendering.
    #[must_use]
    pub fn with_json(mut self, json: bool) -> Self {
        self.json = json;
        self
    }
}

/// Arguments of the hidden child entry (`--child --plan <file>`).
///
/// The plan is the child's whole input; the entry is started by the parent and
/// is not a user-facing command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryChildArgs {
    plan: PathBuf,
}

impl RecoveryChildArgs {
    /// The plan document to execute.
    #[must_use]
    pub fn plan(&self) -> &Path {
        &self.plan
    }
}

/// Arguments of the opt-in `self build` invocation.
///
/// The command builds the host binary from the current workspace into one
/// stage, health-checks the candidate, and records what it observed. It never
/// replaces, renames, or activates the running binary; `self activate` and
/// `self rollback` are separate commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfBuildArgs {
    stage: Option<PathBuf>,
    json: bool,
}

impl SelfBuildArgs {
    /// The explicit stage directory, or `None` for the default under the
    /// trusted state directory.
    #[must_use]
    pub fn stage(&self) -> Option<&Path> {
        self.stage.as_deref()
    }

    /// Print one bounded JSON record instead of the human summary line.
    #[must_use]
    pub fn json(&self) -> bool {
        self.json
    }
}

/// Arguments of the `self failure` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfFailureArgs {
    clear: bool,
}

impl SelfFailureArgs {
    /// Remove the last self-build failure record instead of printing it.
    #[must_use]
    pub fn clear(&self) -> bool {
        self.clear
    }
}

/// Arguments of the opt-in `self activate` invocation.
///
/// The command activates a successful self-built candidate over a
/// launcher-owned installation, the running executable or the executable
/// named by `--installation`: the candidate image is published
/// content-addressed, health-checked at its final path, and committed through
/// one installation journal compare-and-swap. A plain entry without a journal
/// is refused with a typed migration instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfActivateArgs {
    stage: Option<PathBuf>,
    installation: Option<PathBuf>,
}

impl SelfActivateArgs {
    /// The explicit build stage, or `None` for the latest successful stage
    /// under the trusted state directory.
    #[must_use]
    pub fn stage(&self) -> Option<&Path> {
        self.stage.as_deref()
    }

    /// Another installed executable, or `None` for the running executable.
    #[must_use]
    pub fn installation(&self) -> Option<&Path> {
        self.installation.as_deref()
    }
}

/// Arguments of the opt-in `self rollback` invocation.
///
/// The command restores the recorded rollback image for a launcher-owned
/// installation, the running executable or the executable named by
/// `--installation`, through one journal compare-and-swap. A plain entry
/// without a journal is refused with a typed migration instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfRollbackArgs {
    installation: Option<PathBuf>,
}

impl SelfRollbackArgs {
    /// Another installed executable, or `None` for the running executable.
    #[must_use]
    pub fn installation(&self) -> Option<&Path> {
        self.installation.as_deref()
    }
}

/// Arguments of the opt-in `self install` invocation.
///
/// The command installs or migrates a stable-launcher entry: it writes the
/// launcher binary to the entry (never over the running executable), creates
/// the installation root, journal, and initial image, and collects
/// unreferenced images. `--entry` is required; there is no default entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfInstallArgs {
    entry: PathBuf,
    stage: Option<PathBuf>,
}

impl SelfInstallArgs {
    /// The required entry path to install or migrate.
    #[must_use]
    pub fn entry(&self) -> &Path {
        &self.entry
    }

    /// The explicit build stage for the initial image, or `None` for the
    /// existing entry (migration), the latest successful stage, or the
    /// running executable.
    #[must_use]
    pub fn stage(&self) -> Option<&Path> {
        self.stage.as_deref()
    }
}

impl RecoveryArgs {
    /// The stage directory that holds the ledger.
    #[must_use]
    pub fn stage(&self) -> &Path {
        &self.stage
    }

    /// Write both report files under the stage directory.
    #[must_use]
    pub fn write(&self) -> bool {
        self.write
    }

    /// Print the JSON rendering instead of the Markdown rendering.
    #[must_use]
    pub fn json(&self) -> bool {
        self.json
    }
}

/// Arguments of the headless (`--print`) invocation.
///
/// Headless mode grants no authority of its own: it composes the same
/// session the interactive frontends compose and drains exactly one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessArgs {
    prompt: String,
    json: bool,
    workspace_root: Option<PathBuf>,
}

impl HeadlessArgs {
    /// The prompt to send.
    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    /// Emit one structured record instead of the answer text.
    #[must_use]
    pub fn json(&self) -> bool {
        self.json
    }

    /// The workspace root, or `None` for the process working directory.
    #[must_use]
    pub fn workspace_root(&self) -> Option<&std::path::Path> {
        self.workspace_root.as_deref()
    }
}

/// Parse the argument vector, excluding the program name.
///
/// Grammar:
///
/// ```text
/// siralos [--help | --version | --stdio]
/// siralos --permissions
/// siralos --desktop
/// siralos --print <prompt> [--json] [--cwd <dir>]
/// siralos lock
/// siralos recovery report --stage <dir> [--write | --json]
/// siralos recovery stage --stage <dir> --module <id> [--source <dir>] [--repository <dir>]
/// siralos recovery verify --stage <dir> [--fixture <path>]
/// siralos recovery build --stage <dir>
/// siralos recovery keep --stage <dir>
/// siralos recovery preview --stage <dir> [--json]
/// siralos self build [--stage <dir>] [--json]
/// siralos self failure [--clear]
/// siralos self install --entry <path> [--stage <dir>]
/// siralos self activate [--stage <dir>] [--installation <path>]
/// siralos self rollback [--installation <path>]
/// ```
///
/// `lock` takes no arguments and uses the current working directory as the
/// workspace root. It writes only the advisory `siralos.lock` on Windows.
///
/// `recovery report` validates STAGE/recovery-ledger.jsonl and renders the
/// recovery report. `--write` writes STAGE/report.md and STAGE/report.json;
/// without it the Markdown rendering is printed. `--json` prints the JSON
/// rendering instead. A malformed ledger is refused with its typed code and no
/// report file is written.
///
/// `recovery stage` copies the declared module's installed folder and, when
/// the module declares a build, the crate source root its declared inputs are
/// relative to, then restores the stored known-good component, manifest,
/// declaration, and lock under a new stage root. `--source` is required
/// exactly when the module declares a build. `recovery verify` loads that
/// stage's known-good root, stores the fixture input under the stage at one
/// fixed stage-relative path, and runs the known-good artifact once through
/// the existing loader; a relative `--stage`, `--source`, or `--fixture` is
/// resolved against the working directory. `recovery build` stages nothing
/// itself: it reads the published stage's declaration and crate source side,
/// runs the declared cargo-vendored/1 recipe, and prints the recipe,
/// toolchain identity, declared-input digest, output path, and output digest.
/// The crate source root must be a clean build tree; a failed build leaves its
/// own directories under the stage, so a retry needs a fresh stage.
///
/// `recovery keep` reads the same published stage: it refuses unless the ledger
/// ends in a complete passing attempt and both generated reports exist, re-hashes
/// the built artifact against the declared and recorded output digests, and then
/// installs the exact verified component into the module path the current
/// workspace declaration names, updating the module manifest, the workspace
/// record, and the lock atomically. A refusal leaves every target byte-identical.
///
/// `recovery preview` reads the same published stage and the current workspace
/// through the same shared read-only probe `recovery keep` runs before
/// committing, and prints the attempt count, the latest attempt result, the
/// generated report body labeled with the attempt it describes, the
/// candidate-side staged manifest digest and the built artifact digest, and
/// whether Keep is eligible or which typed code refuses it. It writes nothing,
/// installs nothing, and never runs the candidate; `--json` prints one JSON
/// record with the same facts. A stage Keep would refuse is still a successful
/// preview that reports the typed refusal code and exits successfully.
///
/// `--print` takes the following argument verbatim as its prompt, so a flag
/// written after a completed prompt is still a flag. Repeating `--print`,
/// `--cwd` or `--json` is a usage error rather than last-wins. `--` ends flag
/// parsing; the grammar has no positional arguments, so a token after `--` is
/// a usage error. Inspection flags never combine with headless flags.
///
/// # Errors
///
/// Returns [`UsageError`] when an argument is not valid UTF-8 (the usage
/// boundary is the only place the CLI must convert to text), a flag is
/// unknown, a flag is repeated, a flag that requires a value has none, or two
/// mutually exclusive forms are combined.
pub fn parse_args<I>(args: I) -> Result<Command, UsageError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut inspection: Option<Command> = None;
    let mut prompt: Option<String> = None;
    let mut json = false;
    let mut workspace_root: Option<PathBuf> = None;
    let mut terminated = false;
    let mut args = args.into_iter().peekable();

    // `lock` is the one subcommand. It is recognized before flag parsing so
    // the flag grammar below stays unchanged.
    if args.peek().and_then(|raw| raw.to_str()) == Some("lock") {
        let _ = args.next();
        if args.next().is_some() {
            return Err(UsageError::new("`lock` takes no arguments"));
        }
        return Ok(Command::Lock);
    }
    if args.peek().and_then(|raw| raw.to_str()) == Some("--child") {
        let _ = args.next();
        return parse_recovery_child(&mut args);
    }
    if args.peek().and_then(|raw| raw.to_str()) == Some("self") {
        let _ = args.next();
        return parse_self(&mut args);
    }
    if args.peek().and_then(|raw| raw.to_str()) == Some("recovery") {
        let _ = args.next();
        return parse_recovery(&mut args);
    }

    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        if terminated {
            return Err(UsageError::new("unexpected argument after `--`"));
        }
        match text {
            "--" => terminated = true,
            "-h" | "--help" => {
                set_inspection(&mut inspection, Command::Help, text)?;
            }
            "-V" | "--version" => {
                set_inspection(&mut inspection, Command::Version, text)?;
            }
            "--stdio" => {
                set_inspection(&mut inspection, Command::Stdio, text)?;
            }
            "--permissions" => {
                set_inspection(&mut inspection, Command::Permissions, text)?;
            }
            "--desktop" => {
                set_inspection(&mut inspection, Command::Desktop, text)?;
            }
            "-p" | "--print" => {
                if prompt.is_some() {
                    return Err(UsageError::new(
                        "`--print` was given more than once",
                    ));
                }
                prompt = Some(flag_value(&mut args, text)?);
            }
            "--cwd" => {
                if workspace_root.is_some() {
                    return Err(UsageError::new(
                        "`--cwd` was given more than once",
                    ));
                }
                workspace_root =
                    Some(PathBuf::from(flag_value(&mut args, text)?));
            }
            "--json" => {
                if json {
                    return Err(UsageError::new(
                        "`--json` was given more than once",
                    ));
                }
                json = true;
            }
            _ => {
                return Err(UsageError::new("unknown argument"));
            }
        }
    }

    if inspection.is_some()
        && (prompt.is_some() || json || workspace_root.is_some())
    {
        return Err(UsageError::new(
            "`--help`, `--version`, `--stdio`, `--permissions` and `--desktop` cannot be combined with `--print`, `--json` or `--cwd`",
        ));
    }
    if let Some(command) = inspection {
        return Ok(command);
    }
    if let Some(prompt) = prompt {
        return Ok(Command::Headless(HeadlessArgs {
            prompt,
            json,
            workspace_root,
        }));
    }
    if json || workspace_root.is_some() {
        return Err(UsageError::new("`--json` and `--cwd` require `--print`"));
    }
    Ok(Command::Interactive)
}

/// Parse one `recovery` invocation (`siralos recovery preview ...`,
/// `siralos recovery report ...`, `siralos recovery stage ...`,
/// `siralos recovery verify ...`, `siralos recovery build ...`,
/// `siralos recovery keep ...`, or `siralos recovery attempt ...`).
///
/// The subcommand is recognized before the flag grammar above, exactly like
/// `lock`, so the two forms cannot be combined by accident.
fn parse_recovery<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let missing = || {
        UsageError::new(
            "`recovery` requires the `attempt`, `build`, `keep`, `preview`, `report`, `stage`, or `verify` subcommand",
        )
    };
    let subcommand = args
        .next()
        .and_then(|raw| raw.to_str().map(str::to_owned))
        .ok_or_else(missing)?;
    match subcommand.as_str() {
        "attempt" => parse_recovery_attempt(args),
        "build" => parse_recovery_build(args),
        "keep" => parse_recovery_keep(args),
        "preview" => parse_recovery_preview(args),
        "report" => parse_recovery_report(args),
        "stage" => parse_recovery_stage(args),
        "verify" => parse_recovery_verify(args),
        _ => Err(missing()),
    }
}

/// Parse the child entry (`siralos --child --plan <file>`).
///
/// This form exists only for the parent's spawn: it takes the one plan path and
/// nothing else, so no conversation, provider route, credential, or
/// configuration path can be added to a child invocation.
fn parse_recovery_child<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let flag = args
        .next()
        .and_then(|raw| raw.to_str().map(str::to_owned))
        .ok_or_else(|| {
            UsageError::new("`--child` requires `--plan <file>`")
        })?;
    if flag != "--plan" {
        return Err(UsageError::new("`--child` requires `--plan <file>`"));
    }
    let plan = PathBuf::from(flag_value(args, "--plan")?);
    if args.next().is_some() {
        return Err(UsageError::new("`--child` takes only `--plan <file>`"));
    }
    Ok(Command::RecoveryChild(RecoveryChildArgs { plan }))
}

/// Parse one `self` invocation (`siralos self build [--stage <dir>] [--json]`,
/// `siralos self failure [--clear]`, `siralos self install --entry <path>
/// [--stage <dir>]`, `siralos self activate [--stage <dir>] [--installation
/// <path>]`, or `siralos self rollback [--installation <path>]`).
///
/// The subcommand is recognized before the flag grammar above, exactly like
/// `lock` and `recovery`, so the forms cannot be combined by accident.
fn parse_self<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let missing = || {
        UsageError::new(
            "`self` requires the `activate`, `build`, `failure`, `install`, or `rollback` subcommand",
        )
    };
    let subcommand = args
        .next()
        .and_then(|raw| raw.to_str().map(str::to_owned))
        .ok_or_else(missing)?;
    match subcommand.as_str() {
        "activate" => parse_self_activate(args),
        "build" => parse_self_build(args),
        "failure" => parse_self_failure(args),
        "install" => parse_self_install(args),
        "rollback" => parse_self_rollback(args),
        _ => Err(missing()),
    }
}

/// Parse `siralos self activate [--stage <dir>] [--installation <path>]`.
fn parse_self_activate<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut installation: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--installation" => {
                if installation.is_some() {
                    return Err(UsageError::new(
                        "`--installation` was given more than once",
                    ));
                }
                installation = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    Ok(Command::SelfActivate(SelfActivateArgs { stage, installation }))
}

/// Parse `siralos self rollback [--installation <path>]`.
fn parse_self_rollback<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut installation: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--installation" => {
                if installation.is_some() {
                    return Err(UsageError::new(
                        "`--installation` was given more than once",
                    ));
                }
                installation = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    Ok(Command::SelfRollback(SelfRollbackArgs { installation }))
}

/// Parse `siralos self install --entry <path> [--stage <dir>]`.
fn parse_self_install<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut entry: Option<PathBuf> = None;
    let mut stage: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--entry" => {
                if entry.is_some() {
                    return Err(UsageError::new(
                        "`--entry` was given more than once",
                    ));
                }
                entry = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let entry = entry.ok_or_else(|| {
        UsageError::new("`self install` requires `--entry <path>`")
    })?;
    Ok(Command::SelfInstall(SelfInstallArgs { entry, stage }))
}

/// Parse `siralos self build [--stage <dir>] [--json]`.
fn parse_self_build<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut json = false;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--json" => {
                if json {
                    return Err(UsageError::new(
                        "`--json` was given more than once",
                    ));
                }
                json = true;
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    Ok(Command::SelfBuild(SelfBuildArgs { stage, json }))
}

/// Parse `siralos self failure [--clear]`.
fn parse_self_failure<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut clear = false;
    for raw in args.by_ref() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--clear" => {
                if clear {
                    return Err(UsageError::new(
                        "`--clear` was given more than once",
                    ));
                }
                clear = true;
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    Ok(Command::SelfFailure(SelfFailureArgs { clear }))
}

fn parse_recovery_attempt<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut detach = false;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--detach" => {
                if detach {
                    return Err(UsageError::new(
                        "`--detach` was given more than once",
                    ));
                }
                detach = true;
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery attempt` requires `--stage <dir>`")
    })?;
    Ok(Command::RecoveryAttempt(
        RecoveryAttemptArgs::new(stage).with_detach(detach),
    ))
}

fn parse_recovery_keep<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery keep` requires `--stage <dir>`")
    })?;
    Ok(Command::RecoveryKeep(RecoveryKeepArgs::new(stage)))
}

fn parse_recovery_preview<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut json = false;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--json" => {
                if json {
                    return Err(UsageError::new(
                        "`--json` was given more than once",
                    ));
                }
                json = true;
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery preview` requires `--stage <dir>`")
    })?;
    Ok(Command::RecoveryPreview(
        RecoveryPreviewArgs::new(stage).with_json(json),
    ))
}

fn parse_recovery_build<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery build` requires `--stage <dir>`")
    })?;
    Ok(Command::RecoveryBuild(RecoveryBuildArgs::new(stage)))
}

fn parse_recovery_report<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut write = false;
    let mut json = false;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--write" => {
                if write {
                    return Err(UsageError::new(
                        "`--write` was given more than once",
                    ));
                }
                write = true;
            }
            "--json" => {
                if json {
                    return Err(UsageError::new(
                        "`--json` was given more than once",
                    ));
                }
                json = true;
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery report` requires `--stage <dir>`")
    })?;
    if write && json {
        return Err(UsageError::new(
            "`--write` and `--json` cannot be combined",
        ));
    }
    Ok(Command::Recovery(RecoveryArgs { stage, write, json }))
}

fn parse_recovery_stage<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut module: Option<String> = None;
    let mut source: Option<PathBuf> = None;
    let mut repository: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--source" => {
                if source.is_some() {
                    return Err(UsageError::new(
                        "`--source` was given more than once",
                    ));
                }
                source = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--module" => {
                if module.is_some() {
                    return Err(UsageError::new(
                        "`--module` was given more than once",
                    ));
                }
                module = Some(flag_value(args, text)?);
            }
            "--repository" => {
                if repository.is_some() {
                    return Err(UsageError::new(
                        "`--repository` was given more than once",
                    ));
                }
                repository = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery stage` requires `--stage <dir>`")
    })?;
    let module = module.ok_or_else(|| {
        UsageError::new("`recovery stage` requires `--module <id>`")
    })?;
    Ok(Command::RecoveryStage(RecoveryStageArgs {
        stage,
        module,
        source,
        repository,
    }))
}

fn parse_recovery_verify<I>(
    args: &mut std::iter::Peekable<I>,
) -> Result<Command, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let mut stage: Option<PathBuf> = None;
    let mut fixture: Option<PathBuf> = None;
    while let Some(raw) = args.next() {
        let text = raw
            .to_str()
            .ok_or_else(|| UsageError::new("argument is not valid UTF-8"))?;
        match text {
            "--stage" => {
                if stage.is_some() {
                    return Err(UsageError::new(
                        "`--stage` was given more than once",
                    ));
                }
                stage = Some(PathBuf::from(flag_value(args, text)?));
            }
            "--fixture" => {
                if fixture.is_some() {
                    return Err(UsageError::new(
                        "`--fixture` was given more than once",
                    ));
                }
                fixture = Some(PathBuf::from(flag_value(args, text)?));
            }
            _ => return Err(UsageError::new("unknown argument")),
        }
    }
    let stage = stage.ok_or_else(|| {
        UsageError::new("`recovery verify` requires `--stage <dir>`")
    })?;
    Ok(Command::RecoveryVerify(RecoveryVerifyArgs { stage, fixture }))
}

/// Record an inspection flag, refusing a second one.
fn set_inspection(
    slot: &mut Option<Command>,
    command: Command,
    flag: &str,
) -> Result<(), UsageError> {
    if slot.is_some() {
        return Err(UsageError::new(format!(
            "`{flag}` cannot be combined with another inspection flag"
        )));
    }
    *slot = Some(command);
    Ok(())
}

/// The verbatim value of a flag that requires one.
fn flag_value<I>(args: &mut I, flag: &str) -> Result<String, UsageError>
where
    I: Iterator<Item = OsString>,
{
    let raw = args.next().ok_or_else(|| {
        UsageError::new(format!("`{flag}` requires a value"))
    })?;
    raw.to_str().map(str::to_owned).ok_or_else(|| {
        UsageError::new(format!("the value of `{flag}` is not valid UTF-8"))
    })
}

/// Invalid command-line invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError {
    detail: String,
}

impl UsageError {
    /// A human-readable explanation of the invocation error.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    fn new(detail: impl Into<String>) -> Self {
        Self { detail: detail.into() }
    }
}

impl std::fmt::Display for UsageError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for UsageError {}

#[cfg(test)]
mod tests {
    use super::{Command, UsageError, parse_args};
    use std::ffi::OsString;

    fn args(input: &[&str]) -> Vec<OsString> {
        input.iter().map(OsString::from).collect()
    }

    #[test]
    fn no_arguments_starts_interactive_session() {
        assert_eq!(
            parse_args(args(&[])).expect("valid"),
            Command::Interactive
        );
    }

    #[test]
    fn help_flags_are_accepted() {
        assert_eq!(
            parse_args(args(&["--help"])).expect("valid"),
            Command::Help
        );
        assert_eq!(parse_args(args(&["-h"])).expect("valid"), Command::Help);
    }

    #[test]
    fn version_flags_are_accepted() {
        assert_eq!(
            parse_args(args(&["--version"])).expect("valid"),
            Command::Version
        );
        assert_eq!(
            parse_args(args(&["-V"])).expect("valid"),
            Command::Version
        );
    }

    #[test]
    fn stdio_flag_forces_the_stdio_frontend() {
        // Decision 105 A2: `--stdio` forces stdio regardless of TTY.
        assert_eq!(
            parse_args(args(&["--stdio"])).expect("valid"),
            Command::Stdio
        );
    }

    #[test]
    fn permissions_flag_selects_the_picker_entry() {
        assert_eq!(
            parse_args(args(&["--permissions"])).expect("valid"),
            Command::Permissions
        );
        for input in [
            vec!["--permissions", "--stdio"],
            vec!["--permissions", "--print", "prompt"],
            vec!["--permissions", "--cwd", "workspace"],
            vec!["--permissions", "--json"],
            vec!["--permissions", "--permissions"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn desktop_flag_selects_the_opt_in_window() {
        assert_eq!(
            parse_args(args(&["--desktop"])).expect("valid"),
            Command::Desktop
        );
        for input in [
            vec!["--desktop", "--stdio"],
            vec!["--desktop", "--permissions"],
            vec!["--desktop", "--print", "prompt"],
            vec!["--desktop", "--json"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn profile_digest_flag_is_gone() {
        // S3.1 retired the approval digest, so its flag is an unknown argument.
        for input in
            [vec!["--profile-digest", "workspace"], vec!["--profile-digest"]]
        {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert_eq!(error.detail(), "unknown argument");
            assert!(!error.detail().contains("profile-digest"));
        }
    }

    #[test]
    fn self_build_parses_stage_and_json() {
        match parse_args(args(&["self", "build", "--stage", "out", "--json"]))
        {
            Ok(Command::SelfBuild(build)) => {
                assert_eq!(build.stage(), Some(std::path::Path::new("out")));
                assert!(build.json());
            }
            other => panic!("expected self build, got {other:?}"),
        }
        match parse_args(args(&["self", "build"])) {
            Ok(Command::SelfBuild(build)) => {
                assert!(build.stage().is_none());
                assert!(!build.json());
            }
            other => panic!("expected self build, got {other:?}"),
        }
    }

    #[test]
    fn self_build_refuses_unknown_or_repeated_forms() {
        for input in [
            vec!["self"],
            vec!["self", "run"],
            vec!["self", "build", "--stage"],
            vec!["self", "build", "--json", "--json"],
            vec!["self", "build", "--stage", "a", "--stage", "b"],
            vec!["self", "build", "extra"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn self_failure_parses_and_refuses_unknown_or_repeated_forms() {
        match parse_args(args(&["self", "failure"])) {
            Ok(Command::SelfFailure(failure)) => {
                assert!(!failure.clear());
            }
            other => panic!("expected self failure, got {other:?}"),
        }
        match parse_args(args(&["self", "failure", "--clear"])) {
            Ok(Command::SelfFailure(failure)) => {
                assert!(failure.clear());
            }
            other => panic!("expected self failure --clear, got {other:?}"),
        }
        for input in [
            vec!["self", "failure", "--clear", "--clear"],
            vec!["self", "failure", "--stage", "out"],
            vec!["self", "failure", "extra"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn self_activate_parses_stage_and_installation_as_distinct_flags() {
        match parse_args(args(&[
            "self",
            "activate",
            "--stage",
            "out",
            "--installation",
            "bin/siralos",
        ])) {
            Ok(Command::SelfActivate(activate)) => {
                assert_eq!(
                    activate.stage(),
                    Some(std::path::Path::new("out"))
                );
                assert_eq!(
                    activate.installation(),
                    Some(std::path::Path::new("bin/siralos"))
                );
            }
            other => panic!("expected self activate, got {other:?}"),
        }
        match parse_args(args(&["self", "activate"])) {
            Ok(Command::SelfActivate(activate)) => {
                assert!(activate.stage().is_none());
                assert!(activate.installation().is_none());
            }
            other => panic!("expected self activate, got {other:?}"),
        }
        for input in [
            vec!["self", "activate", "--stage"],
            vec!["self", "activate", "--installation"],
            vec!["self", "activate", "--json"],
            vec!["self", "activate", "--stage", "a", "--stage", "b"],
            vec![
                "self",
                "activate",
                "--installation",
                "a",
                "--installation",
                "b",
            ],
            vec!["self", "activate", "extra"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn self_rollback_parses_installation_only_and_refuses_stage() {
        match parse_args(args(&[
            "self",
            "rollback",
            "--installation",
            "bin/siralos",
        ])) {
            Ok(Command::SelfRollback(rollback)) => {
                assert_eq!(
                    rollback.installation(),
                    Some(std::path::Path::new("bin/siralos"))
                );
            }
            other => panic!("expected self rollback, got {other:?}"),
        }
        match parse_args(args(&["self", "rollback"])) {
            Ok(Command::SelfRollback(rollback)) => {
                assert!(rollback.installation().is_none());
            }
            other => panic!("expected self rollback, got {other:?}"),
        }
        for input in [
            vec!["self", "rollback", "--stage", "out"],
            vec!["self", "rollback", "--installation"],
            vec!["self", "rollback", "--json"],
            vec![
                "self",
                "rollback",
                "--installation",
                "a",
                "--installation",
                "b",
            ],
            vec!["self", "rollback", "extra"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn self_install_parses_entry_and_stage_and_refuses_unknown_forms() {
        match parse_args(args(&[
            "self",
            "install",
            "--entry",
            "bin/siralos",
            "--stage",
            "out",
        ])) {
            Ok(Command::SelfInstall(install)) => {
                assert_eq!(
                    install.entry(),
                    std::path::Path::new("bin/siralos")
                );
                assert_eq!(install.stage(), Some(std::path::Path::new("out")));
            }
            other => panic!("expected self install, got {other:?}"),
        }
        for input in [
            vec!["self", "install", "--entry"],
            vec!["self", "install", "--stage"],
            vec!["self", "install", "--json"],
            vec!["self", "install", "--entry", "a", "--entry", "b"],
            vec!["self", "install", "--stage", "a", "--stage", "b"],
            vec!["self", "install", "extra"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn self_install_requires_an_explicit_entry() {
        for input in [
            vec!["self", "install"],
            vec!["self", "install", "--stage", "out"],
        ] {
            let error = parse_args(args(&input)).expect_err("missing --entry");
            assert_eq!(
                error.detail(),
                "`self install` requires `--entry <path>`"
            );
        }
    }

    #[test]
    fn lock_is_a_one_word_subcommand() {
        assert_eq!(parse_args(args(&["lock"])).expect("valid"), Command::Lock);
        for input in [
            vec!["profile", "lock"],
            vec!["lock", "extra"],
            vec!["lock", "--json"],
        ] {
            assert!(parse_args(args(&input)).is_err(), "{input:?}");
        }
    }

    #[test]
    fn removed_tui_flag_is_rejected_without_echoing_argv() {
        // Decision 105 A2: the one-commit `--tui` flag is removed. The refusal
        // names the accepted vocabulary instead of echoing the offending argv,
        // which could carry a secret in a mistyped flag. Unknown flags in
        // general share the same refusal (merged from
        // `unknown_arguments_are_rejected`).
        for bad in ["--tui", "--unknown"] {
            let error = parse_args(args(&[bad])).expect_err("must fail");
            assert_eq!(error.detail(), "unknown argument");
            assert!(!error.detail().contains(bad));
            assert_eq!(error.to_string(), error.detail());
        }
    }

    #[test]
    fn more_than_one_argument_is_rejected() {
        assert!(matches!(
            parse_args(args(&["--help", "--version"])),
            Err(UsageError { .. })
        ));
    }

    #[test]
    fn non_utf8_arguments_are_rejected() {
        #[cfg(not(windows))]
        use std::os::unix::ffi::OsStringExt;
        #[cfg(windows)]
        use std::os::windows::ffi::OsStringExt;

        #[cfg(not(windows))]
        let invalid = OsString::from_vec(vec![b'-', 0xFF]);
        #[cfg(windows)]
        let invalid = OsString::from_wide(&[0xD800u16, 0x00]);
        assert!(matches!(parse_args([invalid]), Err(UsageError { .. })));
    }

    #[test]
    fn print_takes_the_next_argument_as_the_prompt() {
        match parse_args(args(&["--print", "hello"])).expect("valid") {
            Command::Headless(headless) => {
                assert_eq!(headless.prompt(), "hello");
                assert!(!headless.json());
                assert!(headless.workspace_root().is_none());
            }
            other => panic!("expected headless, got {other:?}"),
        }
    }

    #[test]
    fn short_print_flag_is_equivalent() {
        assert_eq!(
            parse_args(args(&["-p", "x"])).expect("valid"),
            parse_args(args(&["--print", "x"])).expect("valid")
        );
    }

    #[test]
    fn json_and_cwd_modify_the_headless_invocation() {
        let command =
            parse_args(args(&["--json", "--cwd", "/tmp/ws", "-p", "x"]))
                .expect("valid");
        match command {
            Command::Headless(headless) => {
                assert!(headless.json());
                assert_eq!(
                    headless.workspace_root(),
                    Some(std::path::Path::new("/tmp/ws"))
                );
            }
            other => panic!("expected headless, got {other:?}"),
        }
    }

    #[test]
    fn a_flag_after_a_completed_prompt_is_still_a_flag() {
        // `--print` consumes exactly one value, so a trailing flag is parsed.
        match parse_args(args(&["-p", "hello", "--json"])).expect("valid") {
            Command::Headless(headless) => assert!(headless.json()),
            other => panic!("expected headless, got {other:?}"),
        }
    }

    #[test]
    fn repeated_headless_flags_are_rejected() {
        for input in [
            vec!["-p", "a", "-p", "b"],
            vec!["-p", "a", "--cwd", "x", "--cwd", "y"],
            vec!["-p", "a", "--json", "--json"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(
                error.detail().contains("more than once"),
                "{}",
                error.detail()
            );
        }
    }

    #[test]
    fn a_flag_without_its_value_is_rejected() {
        for input in [vec!["-p"], vec!["--cwd"]] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(
                error.detail().contains("requires a value"),
                "{}",
                error.detail()
            );
        }
    }

    #[test]
    fn headless_output_flags_require_print() {
        for input in [vec!["--json"], vec!["--cwd", "x"]] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(
                error.detail().contains("require `--print`"),
                "{}",
                error.detail()
            );
        }
    }

    #[test]
    fn inspection_flags_do_not_combine_with_headless_flags() {
        for input in [
            vec!["-p", "x", "--help"],
            vec!["--version", "-p", "x"],
            vec!["--stdio", "--json", "-p", "x"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(
                error.detail().contains("cannot be combined"),
                "{}",
                error.detail()
            );
        }
    }

    #[test]
    fn recovery_report_parses_the_stage_and_output_flags() {
        match parse_args(args(&["recovery", "report", "--stage", "stages/s1"]))
            .expect("valid")
        {
            Command::Recovery(recovery) => {
                assert_eq!(
                    recovery.stage(),
                    std::path::Path::new("stages/s1")
                );
                assert!(!recovery.write());
                assert!(!recovery.json());
            }
            other => panic!("expected recovery, got {other:?}"),
        }
        match parse_args(args(&[
            "recovery", "report", "--stage", "s", "--write",
        ]))
        .expect("valid")
        {
            Command::Recovery(recovery) => {
                assert!(recovery.write());
                assert!(!recovery.json());
            }
            other => panic!("expected recovery, got {other:?}"),
        }
        match parse_args(args(&[
            "recovery", "report", "--stage", "s", "--json",
        ]))
        .expect("valid")
        {
            Command::Recovery(recovery) => {
                assert!(recovery.json());
                assert!(!recovery.write());
            }
            other => panic!("expected recovery, got {other:?}"),
        }
    }

    #[test]
    fn recovery_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery"],
            vec!["recovery", "lock"],
            vec!["recovery", "report"],
            vec!["recovery", "report", "--stage"],
            vec!["recovery", "report", "--stage", "s", "--write", "--json"],
            vec!["recovery", "report", "--stage", "s", "--stage", "t"],
            vec!["recovery", "report", "--stage", "s", "--tui"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn recovery_stage_parses_the_stage_module_and_repository() {
        match parse_args(args(&[
            "recovery",
            "stage",
            "--stage",
            "stages/s2",
            "--module",
            "rust-outline",
            "--repository",
            "repo",
        ]))
        .expect("valid")
        {
            Command::RecoveryStage(stage) => {
                assert_eq!(stage.stage(), std::path::Path::new("stages/s2"));
                assert_eq!(stage.module(), "rust-outline");
                assert_eq!(
                    stage.repository(),
                    Some(std::path::Path::new("repo"))
                );
            }
            other => panic!("expected recovery stage, got {other:?}"),
        }
        match parse_args(args(&[
            "recovery", "stage", "--stage", "s", "--module", "m",
        ]))
        .expect("valid")
        {
            Command::RecoveryStage(stage) => {
                assert_eq!(stage.repository(), None);
                assert_eq!(stage.source(), None);
            }
            other => panic!("expected recovery stage, got {other:?}"),
        }
        match parse_args(args(&[
            "recovery", "stage", "--stage", "s", "--module", "m", "--source",
            "crate",
        ]))
        .expect("valid")
        {
            Command::RecoveryStage(stage) => {
                assert_eq!(
                    stage.source(),
                    Some(std::path::Path::new("crate"))
                );
            }
            other => panic!("expected recovery stage, got {other:?}"),
        }
    }

    #[test]
    fn recovery_build_parses_the_stage() {
        match parse_args(args(&["recovery", "build", "--stage", "stages/s4"]))
            .expect("valid")
        {
            Command::RecoveryBuild(build) => {
                assert_eq!(build.stage(), std::path::Path::new("stages/s4"));
            }
            other => panic!("expected recovery build, got {other:?}"),
        }
        for input in [
            vec!["recovery", "build"],
            vec!["recovery", "build", "--stage"],
            vec!["recovery", "build", "--stage", "s", "--stage", "t"],
            vec!["recovery", "build", "--stage", "s", "--module", "m"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn recovery_stage_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery", "stage"],
            vec!["recovery", "stage", "--stage", "s"],
            vec!["recovery", "stage", "--module", "m"],
            vec!["recovery", "stage", "--stage"],
            vec!["recovery", "stage", "--stage", "s", "--module"],
            vec![
                "recovery", "stage", "--stage", "s", "--module", "m",
                "--module", "n",
            ],
            vec![
                "recovery", "stage", "--stage", "s", "--stage", "t",
                "--module", "m",
            ],
            vec![
                "recovery",
                "stage",
                "--stage",
                "s",
                "--module",
                "m",
                "--repository",
                "a",
                "--repository",
                "b",
            ],
            vec![
                "recovery", "stage", "--stage", "s", "--module", "m",
                "--write",
            ],
            vec![
                "recovery", "stage", "--stage", "s", "--module", "m", "--json",
            ],
            vec![
                "recovery", "stage", "--stage", "s", "--module", "m",
                "--source", "a", "--source", "b",
            ],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn recovery_verify_parses_the_stage_and_optional_fixture() {
        match parse_args(args(&[
            "recovery",
            "verify",
            "--stage",
            "stages/s3",
            "--fixture",
            "fixtures/probe.rs",
        ]))
        .expect("valid")
        {
            Command::RecoveryVerify(verify) => {
                assert_eq!(verify.stage(), std::path::Path::new("stages/s3"));
                assert_eq!(
                    verify.fixture(),
                    Some(std::path::Path::new("fixtures/probe.rs"))
                );
            }
            other => panic!("expected recovery verify, got {other:?}"),
        }
        match parse_args(args(&["recovery", "verify", "--stage", "s"]))
            .expect("valid")
        {
            Command::RecoveryVerify(verify) => {
                assert_eq!(verify.fixture(), None);
            }
            other => panic!("expected recovery verify, got {other:?}"),
        }
    }

    #[test]
    fn recovery_verify_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery", "verify"],
            vec!["recovery", "verify", "--fixture", "f"],
            vec!["recovery", "verify", "--stage"],
            vec!["recovery", "verify", "--stage", "s", "--stage", "t"],
            vec![
                "recovery",
                "verify",
                "--stage",
                "s",
                "--fixture",
                "a",
                "--fixture",
                "b",
            ],
            vec!["recovery", "verify", "--stage", "s", "--module", "m"],
            vec!["recovery", "verify", "--stage", "s", "--write"],
            vec!["recovery", "verify", "--stage", "s", "--json"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn a_token_after_the_double_dash_is_rejected() {
        // The grammar has no positional arguments, so `--` cannot introduce one.
        assert_eq!(
            parse_args(args(&["--"])).expect("valid"),
            Command::Interactive
        );
        let error = parse_args(args(&["--", "stray"])).expect_err("must fail");
        assert!(error.detail().contains("after `--`"), "{}", error.detail());
    }

    #[test]
    fn recovery_attempt_parses_the_stage() {
        match parse_args(args(&[
            "recovery",
            "attempt",
            "--stage",
            "stages/s5",
        ]))
        .expect("valid")
        {
            Command::RecoveryAttempt(attempt) => {
                assert_eq!(attempt.stage(), std::path::Path::new("stages/s5"));
            }
            other => panic!("expected recovery attempt, got {other:?}"),
        }
    }

    #[test]
    fn recovery_attempt_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery", "attempt"],
            vec!["recovery", "attempt", "--stage"],
            vec!["recovery", "attempt", "--stage", "s", "--stage", "t"],
            vec!["recovery", "attempt", "--stage", "s", "--module", "m"],
            vec!["recovery", "attempt", "--stage", "s", "--write"],
            vec!["recovery", "attempt", "--stage", "s", "--json"],
            vec!["recovery", "attempt", "--stage", "s", "--plan", "p"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn recovery_keep_parses_the_stage() {
        match parse_args(args(&["recovery", "keep", "--stage", "stages/s6"]))
            .expect("valid")
        {
            Command::RecoveryKeep(keep) => {
                assert_eq!(keep.stage(), std::path::Path::new("stages/s6"));
            }
            other => panic!("expected recovery keep, got {other:?}"),
        }
    }

    #[test]
    fn recovery_keep_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery", "keep"],
            vec!["recovery", "keep", "--stage"],
            vec!["recovery", "keep", "--stage", "s", "--stage", "t"],
            vec!["recovery", "keep", "--stage", "s", "--module", "m"],
            vec!["recovery", "keep", "--stage", "s", "--write"],
            vec!["recovery", "keep", "--stage", "s", "--json"],
            vec!["recovery", "keep", "--stage", "s", "--plan", "p"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn recovery_preview_parses_the_stage_and_optional_json() {
        match parse_args(args(&[
            "recovery",
            "preview",
            "--stage",
            "stages/preview",
        ]))
        .expect("valid")
        {
            Command::RecoveryPreview(preview) => {
                assert_eq!(
                    preview.stage(),
                    std::path::Path::new("stages/preview")
                );
                assert!(!preview.json());
            }
            other => panic!("expected recovery preview, got {other:?}"),
        }
        match parse_args(args(&[
            "recovery", "preview", "--stage", "s", "--json",
        ]))
        .expect("valid")
        {
            Command::RecoveryPreview(preview) => {
                assert_eq!(preview.stage(), std::path::Path::new("s"));
                assert!(preview.json());
            }
            other => panic!("expected recovery preview, got {other:?}"),
        }
    }

    #[test]
    fn recovery_preview_refuses_an_incomplete_or_ambiguous_invocation() {
        for input in [
            vec!["recovery", "preview"],
            vec!["recovery", "preview", "--stage"],
            vec!["recovery", "preview", "--stage", "s", "--stage", "t"],
            vec!["recovery", "preview", "--stage", "s", "--json", "--json"],
            vec!["recovery", "preview", "--stage", "s", "--module", "m"],
            vec!["recovery", "preview", "--stage", "s", "--write"],
            vec!["recovery", "preview", "--stage", "s", "--plan", "p"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }

    #[test]
    fn the_child_entry_takes_only_the_plan() {
        match parse_args(args(&[
            "--child",
            "--plan",
            "stages/s5/attempt-plan.json",
        ]))
        .expect("valid")
        {
            Command::RecoveryChild(child) => {
                assert_eq!(
                    child.plan(),
                    std::path::Path::new("stages/s5/attempt-plan.json")
                );
            }
            other => panic!("expected recovery child, got {other:?}"),
        }
        for input in [
            vec!["--child"],
            vec!["--child", "--stage", "s"],
            vec!["--child", "--plan"],
            vec!["--child", "--plan", "p", "--plan", "q"],
            vec!["--child", "--plan", "p", "extra"],
            vec!["--child", "--plan", "p", "--json"],
        ] {
            let error = parse_args(args(&input)).expect_err("must fail");
            assert!(!error.detail().is_empty(), "{input:?}");
        }
    }
}
