//! The declared build recipe for a staged crate source (item 5, slice S4).
//!
//! This is the first place the product itself builds a module. The module
//! implements exactly one recipe, cargo-vendored/1, and refuses every other
//! recipe by name before it reads or writes anything.
//!
//! One build is strictly ordered:
//!
//! 1. the declared recipe, target, toolchain spelling, and build-identity
//!    shape are checked;
//! 2. every declared input is re-read through the bounded, no-follow
//!    complete-read primitive and hashed, so no build starts from bytes the
//!    declaration did not pin;
//! 3. the recipe-owned paths under the crate source are required to be absent,
//!    so a stale vendor tree, home, or target directory can never be mistaken
//!    for this build;
//! 4. the pinned toolchain identity is bound the way the two-root Node proof
//!    binds it: the exact release, commit prefix, and host from rustc -Vv,
//!    plus the presence of the wasm32-wasip2 target in that toolchain's
//!    sysroot;
//! 5. the locked dependency tree is vendored offline into the crate source's
//!    vendor directory with a relative source replacement;
//! 6. an owned, empty CARGO_HOME is created under the crate source and the
//!    locked release build runs through the shared process supervisor with a
//!    cleared environment, no inherited RUSTFLAGS or CARGO_ENCODED_RUSTFLAGS,
//!    CARGO_NET_OFFLINE=true, and exactly one path remap of the crate source
//!    root;
//! 7. the one release .wasm artifact is hashed and compared with the declared
//!    output digest.
//!
//! The owned build paths all live under the staged crate source root (the
//! `source/` side), because that is what the single remap covers: source,
//! vendor tree, Cargo home, and target directory all appear under the fixed
//! token to the compiler. That is the layout the two-root proof measured, so
//! the recipe reproduces its digest instead of inventing a second, differently
//! remapped layout. The installed module folder the stage copies as
//! `candidate/` is the install target, not a build input: the declared inputs
//! are crate-relative and the module folder cannot satisfy them.
//!
//! Declared inputs are read relative to that source root, and the root is
//! named at staging time. In a workspace whose advisory lock is verified by
//! `siralos lock`, the same paths are resolved against the workspace root, so
//! that workspace must keep its crate tree at the workspace root -- the
//! single-root layout the two-root proof measured. A stage built from another
//! root is still self-contained and buildable; only the lock's own input
//! check would be reading a different root.
//!
//! The source root must be a clean build tree. A crate tree that already
//! carries `target/`, `.cargo/`, `vendor/`, or `cargo-home/` is refused
//! rather than reused, and a failed build leaves its own directories behind,
//! so the same stage then refuses `BUILD_DIRECTORY_EXISTS`: publish a fresh
//! stage to retry.
//!
//! Nothing here installs the artifact at the declared output path, writes the
//! recovery ledger (slice S5 owns that), or launches a child Siralos process
//! (slice S5 owns that too). The only writes are the recipe-owned build
//! directories under the stage. Every refusal is a fixed, path-free code and
//! detail; child output is retained only in memory under hard caps and is
//! never printed or treated as a success signal.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use siralos_core::composition::lock::LockBuildIdentity;
use siralos_core::identity::sha256_hex;
use siralos_core::provider::CancellationToken;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};
use siralos_core::runtime::sandbox::SandboxLimits;

use crate::module::manifest::{BuildDeclaration, load_module_declarations};
use crate::process::output_cap::{
    BoundedRun, SuperviseFault, supervise_child,
};
use crate::recovery::stage::{
    DECLARED_INPUTS_DIGEST_DOMAIN, KNOWN_GOOD_SIDE, SOURCE_SIDE,
    canonical_digest, canonical_directory, is_within,
};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

/// The one recipe identifier this product implements.
pub const RECIPE_ID: &str = "cargo-vendored/1";
/// The pinned compiler release the recipe was validated with.
pub const PINNED_TOOLCHAIN_RELEASE: &str = "1.97.1";
/// The pinned compiler commit prefix the recipe was validated with.
pub const PINNED_TOOLCHAIN_COMMIT: &str = "8bab26f4f";
/// The pinned compiler host the recipe was validated with.
pub const PINNED_TOOLCHAIN_HOST: &str = "x86_64-pc-windows-gnu";
/// The pinned rustup toolchain name.
pub const PINNED_TOOLCHAIN: &str = "1.97.1-x86_64-pc-windows-gnu";
/// The one target the recipe builds.
pub const PINNED_TARGET: &str = "wasm32-wasip2";
/// The fixed token the crate source root is remapped to.
pub const REMAP_TOKEN: &str = "/build";
/// Maximum retained bytes of the build's standard output.
pub const BUILD_STDOUT_MAX_BYTES: usize = 1024 * 1024;
/// Maximum retained bytes of the build's standard error.
pub const BUILD_STDERR_MAX_BYTES: usize = 1024 * 1024;
/// Maximum wall-clock budget of one recipe child process.
pub const BUILD_TIMEOUT_MS: u64 = 600_000;
/// Maximum bytes of one declared build input or the built artifact.
pub const MAX_BUILD_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
/// The recipe-owned vendor directory under the crate source root.
pub const VENDOR_DIR: &str = "vendor";
/// The recipe-owned Cargo home directory under the crate source root.
pub const CARGO_HOME_DIR: &str = "cargo-home";
/// The recipe-owned Cargo configuration directory under the crate source root.
pub const CARGO_CONFIG_DIR: &str = ".cargo";
/// The recipe-owned Cargo configuration file under the configuration directory.
pub const CARGO_CONFIG_FILE: &str = "config.toml";
/// The recipe-owned target directory under the crate source root.
pub const TARGET_DIR: &str = "target";

/// The relative source replacement and offline settings the recipe writes.
///
/// The directory value is relative to the directory that holds the .cargo
/// directory, which is the crate source root. No absolute path is written, so
/// a stage can be moved without changing its build configuration.
pub const VENDOR_CONFIG: &str = "\
[source.crates-io]\n\
replace-with = \"vendored-sources\"\n\
\n\
[source.vendored-sources]\n\
directory = \"vendor\"\n\
\n\
[net]\n\
offline = true\n";

/// Parent environment names the recipe passes to its children.
///
/// The list is deliberately smaller than the product's command-plan allowlist
/// and never includes a Cargo or Rust flag: the build's Cargo home, offline
/// setting, and remap are recipe-owned values. USERPROFILE and HOME let rustup
/// and Cargo find the host toolchain and registry cache while the vendoring
/// step runs; the build step then gets the owned empty Cargo home.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "TERM",
    "RUSTUP_HOME",
];

/// One validated pinned toolchain identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainIdentity {
    release: String,
    commit: String,
    host: String,
    target: String,
}

impl ToolchainIdentity {
    /// The exact compiler release.
    #[must_use]
    pub fn release(&self) -> &str {
        &self.release
    }

    /// The full compiler commit hash.
    #[must_use]
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The compiler host triple.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The build target triple.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The stable, path-free identity line the CLI prints.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let short = self.commit.get(..9).unwrap_or(self.commit.as_str());
        format!(
            "{} ({short}) host={} target={}",
            self.release, self.host, self.target
        )
    }
}

/// One successful declared build.
///
/// The values are the declaration's recipe and output path plus the observed
/// declared-input, toolchain, and output identities. There is no filesystem
/// path field, so a build report is path-free by construction and can be
/// bound into the recovery ledger by slice S5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltRecipe {
    recipe: String,
    toolchain: ToolchainIdentity,
    declared_inputs_digest: String,
    output_path: String,
    output_digest: String,
    output_bytes: u64,
}

impl BuiltRecipe {
    /// The recipe that was run.
    #[must_use]
    pub fn recipe(&self) -> &str {
        &self.recipe
    }

    /// The pinned toolchain identity the recipe observed and verified.
    #[must_use]
    pub fn toolchain(&self) -> &ToolchainIdentity {
        &self.toolchain
    }

    /// The canonical digest over the verified declared inputs.
    #[must_use]
    pub fn declared_inputs_digest(&self) -> &str {
        &self.declared_inputs_digest
    }

    /// The declared workspace-relative output path.
    #[must_use]
    pub fn output_path(&self) -> &str {
        &self.output_path
    }

    /// The observed output digest (lowercase hex, no sha256: prefix).
    #[must_use]
    pub fn output_digest(&self) -> &str {
        &self.output_digest
    }

    /// The exact built output byte length.
    #[must_use]
    pub fn output_bytes(&self) -> u64 {
        self.output_bytes
    }
}

/// One recipe request: a staged crate source root and its declared build.
#[derive(Debug, Clone, Copy)]
pub struct BuildRequest<'a> {
    source: &'a Path,
    build: &'a BuildDeclaration,
}

impl<'a> BuildRequest<'a> {
    /// Build one request against the root the declared inputs are relative to.
    #[must_use]
    pub fn new(source: &'a Path, build: &'a BuildDeclaration) -> Self {
        Self { source, build }
    }
}

/// Strip a Windows verbatim prefix from a canonical path.
///
/// std::fs::canonicalize returns \\?\C:\... on Windows. The mingw linker this
/// pinned toolchain uses cannot resolve the verbatim form (it reports a
/// missing \\symbols.o), and the two-root proof used the plain path form, so
/// the recipe hands every child and the remap the plain spelling.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn unsupported() -> RecoveryRefusal {
    refusal(
        RefusalCode::RecipeUnsupported,
        "the declared build recipe is not supported",
    )
}

fn toolchain_mismatch() -> RecoveryRefusal {
    refusal(
        RefusalCode::RecipeToolchainMismatch,
        "the declared or observed toolchain is not the pinned build identity",
    )
}

fn declaration_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageDeclarationInvalid,
        "the declared build is not a valid build identity",
    )
}

fn stage_path_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StagePathInvalid,
        "the stage root, known-good side, or crate source side is missing or not a directory",
    )
}

fn stage_inside() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageInsideRepository,
        "the stage root is inside the repository, so the build would write there",
    )
}

fn declared_input_mismatch() -> RecoveryRefusal {
    refusal(
        RefusalCode::CandidateDeclaredInputMismatch,
        "a declared build input is missing from the crate source or has a different digest",
    )
}

fn build_directory_exists() -> RecoveryRefusal {
    refusal(
        RefusalCode::BuildDirectoryExists,
        "a recipe-owned build directory already exists under the crate source",
    )
}

fn build_io(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::BuildIo, detail)
}

fn build_exit_nonzero() -> RecoveryRefusal {
    refusal(RefusalCode::BuildExitNonzero, "the build process exited non-zero")
}

fn build_timeout() -> RecoveryRefusal {
    refusal(
        RefusalCode::RecoveryTimeout,
        "the build process exceeded its time budget",
    )
}

fn build_output_cap() -> RecoveryRefusal {
    refusal(
        RefusalCode::OutputCap,
        "the build process exceeded its output bound",
    )
}

fn build_artifact(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::BuildArtifact, detail)
}

fn output_drift() -> RecoveryRefusal {
    refusal(
        RefusalCode::BuildOutputDrift,
        "the built output digest does not match the declared output digest",
    )
}

/// One parsed rustc -Vv identity.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RustcVersion {
    release: String,
    commit: String,
    host: String,
}

/// Parse the fields the Node proof reads from rustc -Vv.
///
/// Only lowercase field names with a single-space separator are accepted,
/// matching the proof's parser. A missing release, commit, or host is not an
/// identity.
fn parse_rustc_version(text: &str) -> Option<RustcVersion> {
    let mut release = None;
    let mut commit = None;
    let mut host = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(": ") else {
            continue;
        };
        let value = value.trim();
        let valid_name = !name.is_empty()
            && name
                .starts_with(|character: char| character.is_ascii_lowercase())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-');
        if !valid_name {
            continue;
        }
        match name {
            "release" => release = Some(value.to_owned()),
            "commit-hash" => commit = Some(value.to_owned()),
            "host" => host = Some(value.to_owned()),
            _ => {}
        }
    }
    Some(RustcVersion { release: release?, commit: commit?, host: host? })
}

/// Bind the declared toolchain spelling before a compiler is run.
fn check_declared_toolchain(declared: &str) -> Result<(), RecoveryRefusal> {
    if declared == PINNED_TOOLCHAIN_RELEASE || declared == PINNED_TOOLCHAIN {
        Ok(())
    } else {
        Err(toolchain_mismatch())
    }
}

/// Bind the declared recipe, target, and toolchain spelling.
///
/// This runs before the stage sides are resolved, so an unsupported recipe is
/// refused by name even through the staged entry point, and no filesystem
/// read happens first.
pub(crate) fn check_declared_identity(
    declaration: &BuildDeclaration,
) -> Result<(), RecoveryRefusal> {
    if declaration.recipe != RECIPE_ID {
        return Err(unsupported());
    }
    if declaration.target != PINNED_TARGET {
        return Err(toolchain_mismatch());
    }
    check_declared_toolchain(&declaration.toolchain)
}

/// Bind one observed compiler identity and target presence.
///
/// This is the pure half of the toolchain check, so the refusal paths can be
/// proven without a real compiler or a real sysroot.
fn verify_toolchain_identity(
    declared: &str,
    target: &str,
    version: &RustcVersion,
    target_present: bool,
) -> Result<ToolchainIdentity, RecoveryRefusal> {
    check_declared_toolchain(declared)?;
    if target != PINNED_TARGET
        || version.release != PINNED_TOOLCHAIN_RELEASE
        || !version.commit.starts_with(PINNED_TOOLCHAIN_COMMIT)
        || version.host != PINNED_TOOLCHAIN_HOST
        || !target_present
    {
        return Err(toolchain_mismatch());
    }
    Ok(ToolchainIdentity {
        release: version.release.clone(),
        commit: version.commit.clone(),
        host: version.host.clone(),
        target: target.to_owned(),
    })
}

/// Place one environment pair, replacing a same-name entry case-insensitively.
fn place(environment: &mut Vec<(String, String)>, name: &str, value: String) {
    if let Some(slot) = environment
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
    {
        slot.1 = value;
    } else {
        environment.push((name.to_owned(), value));
    }
}

/// Build the exact child environment from an injected parent snapshot.
///
/// Every name outside ENV_ALLOWLIST is dropped, so an inherited RUSTFLAGS,
/// CARGO_ENCODED_RUSTFLAGS, CARGO_HOME, or any other parent value can never
/// reach the compiler. The recipe then places its own offline setting, owned
/// home, and single remap.
fn build_environment(
    parent: &[(String, String)],
    cargo_home: Option<&Path>,
    remap_root: Option<&Path>,
) -> Vec<(String, String)> {
    let mut environment = Vec::new();
    for (name, value) in parent {
        if ENV_ALLOWLIST
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name))
        {
            place(&mut environment, name, value.clone());
        }
    }
    place(&mut environment, "CARGO_NET_OFFLINE", "true".to_owned());
    if let Some(home) = cargo_home {
        place(
            &mut environment,
            "CARGO_HOME",
            home.to_string_lossy().into_owned(),
        );
    }
    if let Some(remap_root) = remap_root {
        place(
            &mut environment,
            "CARGO_ENCODED_RUSTFLAGS",
            format!(
                "--remap-path-prefix={}={REMAP_TOKEN}",
                remap_root.display()
            ),
        );
    }
    environment
}

/// Snapshot the process environment for the production child.
fn process_environment() -> Vec<(String, String)> {
    std::env::vars().collect()
}

fn default_limits() -> SandboxLimits {
    SandboxLimits {
        timeout_ms: BUILD_TIMEOUT_MS,
        stdout_max_bytes: BUILD_STDOUT_MAX_BYTES,
        stderr_max_bytes: BUILD_STDERR_MAX_BYTES,
    }
}

/// Shrink one step's base limits to the attempt's remaining wall clock.
///
/// The step keeps its own per-spawn timeout and both output caps; when an
/// outer attempt deadline is supplied and tighter, only the timeout shrinks
/// so no supervised process can outlive the attempt. An already-spent budget
/// refuses with RECOVERY_TIMEOUT before any process is spawned.
fn limits_within(
    base: SandboxLimits,
    deadline: Option<Instant>,
) -> Result<SandboxLimits, RecoveryRefusal> {
    let Some(deadline) = deadline else {
        return Ok(base);
    };
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(build_timeout)?;
    let remaining_ms =
        u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
    if remaining_ms == 0 {
        return Err(build_timeout());
    }
    Ok(SandboxLimits { timeout_ms: base.timeout_ms.min(remaining_ms), ..base })
}

/// Run one child under the shared output-cap supervisor.
///
/// The returned run is raw: a non-zero status is not mapped here because the
/// toolchain probe has to distinguish an unusable compiler from a failed
/// build. A cap overflow or wall-clock expiry is always mapped to its typed
/// refusal, and the supervisor has already killed and reaped the child.
fn run_supervised(
    program: &str,
    args: &[String],
    workdir: &Path,
    environment: &[(String, String)],
    limits: &SandboxLimits,
    deadline: Option<Instant>,
) -> Result<BoundedRun, RecoveryRefusal> {
    let limits = limits_within(*limits, deadline)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(environment.iter().cloned())
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|_| build_io("the build process could not be started"))?;
    // The recipe has no cancellation source of its own: the token is created
    // here only because the supervisor requires one, so the `cancelled` branch
    // below is defensive rather than reachable from this call site.
    let run = supervise_child(
        &mut child,
        &limits,
        CancellationToken::new().signal(),
    )
    .map_err(|fault| match fault {
        SuperviseFault::Pipes | SuperviseFault::Wait => {
            build_io("the build process could not be supervised")
        }
    })?;
    if run.stdout_truncated || run.stderr_truncated {
        return Err(build_output_cap());
    }
    if run.timed_out {
        return Err(build_timeout());
    }
    if run.cancelled {
        return Err(build_io("the build process was cancelled"));
    }
    Ok(run)
}

/// Run one child and require a zero exit status.
fn run_checked(
    program: &str,
    args: &[String],
    workdir: &Path,
    environment: &[(String, String)],
    limits: &SandboxLimits,
    deadline: Option<Instant>,
) -> Result<BoundedRun, RecoveryRefusal> {
    let run =
        run_supervised(program, args, workdir, environment, limits, deadline)?;
    if run.status_code != Some(0) {
        return Err(build_exit_nonzero());
    }
    Ok(run)
}

/// Probe the declared rustup toolchain and bind its exact identity.
fn probe_toolchain(
    workdir: &Path,
    declared: &str,
    target: &str,
    deadline: Option<Instant>,
) -> Result<ToolchainIdentity, RecoveryRefusal> {
    check_declared_toolchain(declared)?;
    if target != PINNED_TARGET {
        return Err(toolchain_mismatch());
    }
    let environment = build_environment(&process_environment(), None, None);
    let version = run_supervised(
        "rustup",
        &[
            "run".to_owned(),
            declared.to_owned(),
            "rustc".to_owned(),
            "-Vv".to_owned(),
        ],
        workdir,
        &environment,
        &default_limits(),
        deadline,
    )?;
    if version.status_code != Some(0) {
        return Err(toolchain_mismatch());
    }
    let text = std::str::from_utf8(&version.stdout)
        .map_err(|_| toolchain_mismatch())?;
    let parsed = parse_rustc_version(text).ok_or_else(toolchain_mismatch)?;

    let sysroot = run_supervised(
        "rustup",
        &[
            "run".to_owned(),
            declared.to_owned(),
            "rustc".to_owned(),
            "--print".to_owned(),
            "sysroot".to_owned(),
        ],
        workdir,
        &environment,
        &default_limits(),
        deadline,
    )?;
    if sysroot.status_code != Some(0) {
        return Err(toolchain_mismatch());
    }
    let sysroot = std::str::from_utf8(&sysroot.stdout)
        .map_err(|_| toolchain_mismatch())?
        .trim();
    if sysroot.is_empty() {
        return Err(toolchain_mismatch());
    }
    let target_directory = Path::new(sysroot)
        .join("lib")
        .join("rustlib")
        .join(target)
        .join("lib");
    let target_present =
        fs::symlink_metadata(&target_directory).is_ok_and(|metadata| {
            metadata.is_dir() && !is_link_or_reparse(&metadata)
        });
    verify_toolchain_identity(declared, target, &parsed, target_present)
}

/// Re-read and hash every declared input under the crate source root.
///
/// Nothing has been created or spawned by the caller yet: this is the first
/// operation the recipe performs, so a drifted input leaves the stage exactly
/// as it was. The returned digest uses the same canonical domain and line
/// form as slice S2, so the build report and the stage report can be compared
/// directly.
fn verify_declared_inputs(
    source: &Path,
    identity: &LockBuildIdentity,
) -> Result<String, RecoveryRefusal> {
    let mut lines = Vec::with_capacity(identity.inputs.len());
    for input in &identity.inputs {
        let path = crate::workspace::fs::normalize_join(source, &input.path);
        let bytes = match read_complete_file_bounded(
            &path,
            MAX_BUILD_ARTIFACT_BYTES,
        ) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge
            | BoundedFileRead::NotReadable
            | BoundedFileRead::IoError(_) => {
                return Err(declared_input_mismatch());
            }
        };
        if sha256_hex(&bytes) != input.digest {
            return Err(declared_input_mismatch());
        }
        lines.push(format!("{}\u{0}sha256:{}", input.path, input.digest));
    }
    lines.sort();
    Ok(canonical_digest(DECLARED_INPUTS_DIGEST_DOMAIN, &lines))
}

/// Re-walk the staged source side with the no-follow primitive that wrote it.
///
/// Slice S2 refuses a link or junction while it copies, but a stage is an
/// ordinary directory after publication. This walk refuses any reparse point
/// that appeared afterwards, so no declared input is read through one, and it
/// re-applies the same file, path, and depth bounds the stage was written
/// under. The refusal codes are the stage's, because a stage that no longer
/// walks cleanly is no longer the published stage.
fn verify_staged_source_side(source: &Path) -> Result<(), RecoveryRefusal> {
    crate::recovery::stage::walk_regular_files(source, "").map(|_files| ())
}

/// Require every recipe-owned build path to be absent.
fn ensure_build_paths_absent(source: &Path) -> Result<(), RecoveryRefusal> {
    for name in [VENDOR_DIR, CARGO_HOME_DIR, CARGO_CONFIG_DIR, TARGET_DIR] {
        if fs::symlink_metadata(source.join(name)).is_ok() {
            return Err(build_directory_exists());
        }
    }
    Ok(())
}

/// Create the owned, empty Cargo home under the crate source.
fn create_owned_home(source: &Path) -> Result<(), RecoveryRefusal> {
    let home = source.join(CARGO_HOME_DIR);
    fs::create_dir(&home)
        .map_err(|_| build_io("the owned Cargo home could not be created"))?;
    let mut entries = fs::read_dir(&home)
        .map_err(|_| build_io("the owned Cargo home could not be read"))?;
    if entries.next().is_some() {
        return Err(build_io("the owned Cargo home is not empty"));
    }
    Ok(())
}

/// Write the relative source replacement into the crate source's Cargo config.
///
/// The file is created new after the absence check, so an existing project
/// configuration is never overwritten. The value is relative, and the recipe
/// refuses a crate source that already carries .cargo.
fn write_source_replacement(source: &Path) -> Result<(), RecoveryRefusal> {
    let directory = source.join(CARGO_CONFIG_DIR);
    fs::create_dir(&directory).map_err(|_| {
        build_io("the Cargo configuration directory could not be created")
    })?;
    let path = directory.join(CARGO_CONFIG_FILE);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&path).map_err(|_| {
        build_io("the Cargo configuration could not be created")
    })?;
    file.write_all(VENDOR_CONFIG.as_bytes())
        .map_err(|_| build_io("the Cargo configuration could not be written"))
}

/// Vendor the locked dependency tree offline into the crate source.
fn vendor_dependencies(
    source: &Path,
    declared: &str,
    deadline: Option<Instant>,
) -> Result<(), RecoveryRefusal> {
    let vendor = source.join(VENDOR_DIR);
    let vendor_text = vendor.to_string_lossy().into_owned();
    let environment = build_environment(&process_environment(), None, None);
    run_checked(
        "rustup",
        &[
            "run".to_owned(),
            declared.to_owned(),
            "cargo".to_owned(),
            "vendor".to_owned(),
            "--versioned-dirs".to_owned(),
            "--locked".to_owned(),
            "--offline".to_owned(),
            vendor_text,
        ],
        source,
        &environment,
        &default_limits(),
        deadline,
    )?;
    let metadata = fs::symlink_metadata(&vendor).map_err(|_| {
        build_io("the vendored dependency tree was not created")
    })?;
    if !metadata.is_dir() || is_link_or_reparse(&metadata) {
        return Err(build_io(
            "the vendored dependency tree is not a plain directory",
        ));
    }
    Ok(())
}

/// Run the locked release build with the owned home and single remap.
fn run_cargo_build(
    source: &Path,
    declared: &str,
    deadline: Option<Instant>,
) -> Result<(), RecoveryRefusal> {
    let home = source.join(CARGO_HOME_DIR);
    let target_directory = source.join(TARGET_DIR);
    let manifest = source.join("Cargo.toml");
    let environment =
        build_environment(&process_environment(), Some(&home), Some(source));
    let args: Vec<String> = vec![
        "run".to_owned(),
        declared.to_owned(),
        "cargo".to_owned(),
        "build".to_owned(),
        "--locked".to_owned(),
        "--offline".to_owned(),
        "--release".to_owned(),
        "--target".to_owned(),
        PINNED_TARGET.to_owned(),
        "--manifest-path".to_owned(),
        manifest.to_string_lossy().into_owned(),
        "--target-dir".to_owned(),
        target_directory.to_string_lossy().into_owned(),
    ];
    run_checked(
        "rustup",
        &args,
        source,
        &environment,
        &default_limits(),
        deadline,
    )
    .map(|_run| ())
}

/// Locate the one release .wasm artifact the build produced.
fn locate_artifact(
    source: &Path,
    target: &str,
) -> Result<PathBuf, RecoveryRefusal> {
    let release = source.join(TARGET_DIR).join(target).join("release");
    let metadata = fs::symlink_metadata(&release).map_err(|_| {
        build_artifact("the build produced no readable release directory")
    })?;
    if !metadata.is_dir() || is_link_or_reparse(&metadata) {
        return Err(build_artifact(
            "the release directory is a link or not a directory",
        ));
    }
    let mut entries = fs::read_dir(&release)
        .map_err(|_| {
            build_artifact("the release directory could not be read")
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            build_artifact("the release directory could not be read")
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut artifacts = Vec::new();
    for entry in entries {
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| {
            build_artifact("a release entry could not be inspected")
        })?;
        if is_link_or_reparse(&metadata) {
            return Err(build_artifact("a release artifact is a link"));
        }
        if !metadata.is_file() {
            continue;
        }
        let is_wasm = entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("wasm"));
        if is_wasm {
            artifacts.push(entry.path());
        }
    }
    match artifacts.len() {
        0 => {
            Err(build_artifact("the build produced no release wasm artifact"))
        }
        1 => Ok(artifacts.remove(0)),
        _ => Err(build_artifact(
            "the build produced more than one release wasm artifact",
        )),
    }
}

/// Read and hash the built artifact.
fn hash_artifact(path: &Path) -> Result<(u64, String), RecoveryRefusal> {
    match read_complete_file_bounded(path, MAX_BUILD_ARTIFACT_BYTES) {
        BoundedFileRead::Complete(bytes) => {
            Ok((bytes.len() as u64, sha256_hex(&bytes)))
        }
        BoundedFileRead::TooLarge => {
            Err(build_io("the built artifact exceeds its byte bound"))
        }
        BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
            Err(build_io("the built artifact could not be read"))
        }
    }
}

/// Compare the observed output digest with the declared one.
fn verify_output_digest(
    expected: &str,
    observed: &str,
) -> Result<(), RecoveryRefusal> {
    if expected == observed { Ok(()) } else { Err(output_drift()) }
}

/// Run the declared recipe against one staged crate source root.
///
/// The recipe and toolchain bindings are checked before the filesystem is
/// touched; every declared input is then verified before any recipe-owned
/// path is created or any child is spawned. The source root is the root the
/// declared inputs are relative to, so the single remap covers every path the
/// compiler sees.
///
/// # Errors
///
/// Returns RECIPE_UNSUPPORTED for any recipe other than cargo-vendored/1,
/// RECIPE_TOOLCHAIN_MISMATCH for a declared or observed toolchain, target,
/// commit, host, or missing target, and CANDIDATE_DECLARED_INPUT_MISMATCH for
/// a missing or drifted declared input. BUILD_DIRECTORY_EXISTS refuses a
/// reused crate source. RECOVERY_OUTPUT_CAP and RECOVERY_TIMEOUT are the
/// supervised bound outcomes, BUILD_EXIT_NONZERO a failed child, BUILD_IO an
/// unreadable or unwritable build path, BUILD_ARTIFACT_INVALID an absent or
/// ambiguous release artifact, and BUILD_OUTPUT_DRIFT a digest that does not
/// match the declaration.
pub fn build(
    request: &BuildRequest<'_>,
) -> Result<BuiltRecipe, RecoveryRefusal> {
    build_within(request, None)
}

/// Run the declared recipe with an optional total step deadline.
fn build_within(
    request: &BuildRequest<'_>,
    deadline: Option<Instant>,
) -> Result<BuiltRecipe, RecoveryRefusal> {
    let declaration = request.build;
    check_declared_identity(declaration)?;
    let identity = LockBuildIdentity::try_from(declaration)
        .map_err(|_| declaration_invalid())?;
    let source = plain_path(
        &canonical_directory(request.source)
            .map_err(|_| stage_path_invalid())?,
    );
    verify_staged_source_side(&source)?;
    let declared_inputs_digest = verify_declared_inputs(&source, &identity)?;
    ensure_build_paths_absent(&source)?;

    let toolchain = probe_toolchain(
        &source,
        &declaration.toolchain,
        &declaration.target,
        deadline,
    )?;
    vendor_dependencies(&source, &declaration.toolchain, deadline)?;
    create_owned_home(&source)?;
    write_source_replacement(&source)?;
    run_cargo_build(&source, &declaration.toolchain, deadline)?;
    let artifact = locate_artifact(&source, &declaration.target)?;
    let (output_bytes, output_digest) = hash_artifact(&artifact)?;
    verify_output_digest(&identity.output_digest, &output_digest)?;
    Ok(BuiltRecipe {
        recipe: declaration.recipe.clone(),
        toolchain,
        declared_inputs_digest,
        output_path: declaration.output_path.clone(),
        output_digest,
        output_bytes,
    })
}

/// Run the recipe against one published stage.
///
/// The stage root, its known-good declaration, and its crate source side are
/// resolved with the same no-follow directory primitive slice S2 used to
/// publish them. The declaration must name exactly one module with a declared
/// build, and the stage must carry the source side that build was staged
/// from: the installed module folder the candidate side copies is the install
/// target and is never read here. The repository root, when present, is only a
/// containment guard: a stage inside it is refused before any build path is
/// created.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_PATH_INVALID for a missing or linked stage side,
/// RECOVERY_STAGE_INSIDE_REPOSITORY when the stage sits in the repository,
/// RECOVERY_STAGE_DECLARATION_INVALID when the staged declaration names no
/// single declared build, and every build refusal.
pub fn build_staged(
    stage: &Path,
    repository: Option<&Path>,
) -> Result<BuiltRecipe, RecoveryRefusal> {
    build_staged_within(stage, repository, None)
}

/// Run the recipe against one published stage within an attempt deadline.
pub(crate) fn build_staged_within(
    stage: &Path,
    repository: Option<&Path>,
    deadline: Option<Instant>,
) -> Result<BuiltRecipe, RecoveryRefusal> {
    let (source, declaration) = staged_build_context(stage, repository)?;
    build_within(&BuildRequest::new(&source, &declaration), deadline)
}

/// Resolve one published stage's crate source and its declared build.
///
/// The stage root, its known-good declaration, and its crate source side are
/// resolved with the same no-follow directory primitive slice S2 used to
/// publish them. The declaration must name exactly one module with a declared
/// build, and the stage must carry the source side that build was staged from.
/// The recipe identity is bound before the stage sides are resolved, so an
/// unsupported recipe is refused by name without reading the stage.
fn staged_build_context(
    stage: &Path,
    repository: Option<&Path>,
) -> Result<(PathBuf, BuildDeclaration), RecoveryRefusal> {
    let stage = plain_path(
        &canonical_directory(stage).map_err(|_| stage_path_invalid())?,
    );
    if let Some(repository) = repository {
        let repository = plain_path(
            &canonical_directory(repository)
                .map_err(|_| stage_path_invalid())?,
        );
        if is_within(&stage, &repository) {
            return Err(stage_inside());
        }
    }
    let known_good = canonical_directory(&stage.join(KNOWN_GOOD_SIDE))
        .map_err(|_| stage_path_invalid())?;
    let loaded = load_module_declarations(&known_good)
        .map_err(|_| declaration_invalid())?;
    if !loaded.failures.is_empty() {
        return Err(declaration_invalid());
    }
    let [module] = loaded.declarations.as_slice() else {
        return Err(declaration_invalid());
    };
    let declaration = module.build.clone().ok_or_else(declaration_invalid)?;
    check_declared_identity(&declaration)?;
    let source = plain_path(
        &canonical_directory(&stage.join(SOURCE_SIDE))
            .map_err(|_| stage_path_invalid())?,
    );
    if !is_within(&source, &stage) {
        return Err(stage_path_invalid());
    }
    Ok((source, declaration))
}

/// Run the candidate's own tests in the staged crate source.
///
/// The tests run exactly as the declared build left the source: the owned
/// Cargo home, the vendored offline tree, the source replacement, and the
/// target directory the recipe created must all be present and are re-checked
/// before anything is spawned. The pinned toolchain's Cargo runs
/// --locked --offline, and the shared supervisor bounds the run exactly as it
/// bounds the build.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_PATH_INVALID for a missing stage side,
/// RECOVERY_STAGE_INSIDE_REPOSITORY when the stage sits in the repository,
/// RECOVERY_STAGE_DECLARATION_INVALID when the staged declaration names no
/// single declared build, BUILD_IO when a recipe-owned directory is absent,
/// TEST_EXIT_NONZERO when the test run exits non-zero, RECOVERY_TIMEOUT when
/// it exceeds its wall-clock budget, and RECOVERY_OUTPUT_CAP when a stream
/// exceeds its byte bound.
pub fn test_staged(
    stage: &Path,
    repository: Option<&Path>,
) -> Result<(), RecoveryRefusal> {
    test_staged_within(stage, repository, None)
}

/// Run the candidate's tests within an optional attempt deadline.
pub(crate) fn test_staged_within(
    stage: &Path,
    repository: Option<&Path>,
    deadline: Option<Instant>,
) -> Result<(), RecoveryRefusal> {
    let (source, declaration) = staged_build_context(stage, repository)?;
    let home = source.join(CARGO_HOME_DIR);
    let target_directory = source.join(TARGET_DIR);
    let config_directory = source.join(CARGO_CONFIG_DIR);
    let vendor = source.join(VENDOR_DIR);
    for directory in [&home, &target_directory, &config_directory, &vendor] {
        let metadata = fs::symlink_metadata(directory).map_err(|_| {
            build_io("the staged build directories are not present")
        })?;
        if !metadata.is_dir() || is_link_or_reparse(&metadata) {
            return Err(build_io(
                "a staged build directory is a link or not a directory",
            ));
        }
    }
    let manifest = source.join("Cargo.toml");
    let environment =
        build_environment(&process_environment(), Some(&home), Some(&source));
    let args: Vec<String> = vec![
        "run".to_owned(),
        declaration.toolchain.clone(),
        "cargo".to_owned(),
        "test".to_owned(),
        "--locked".to_owned(),
        "--offline".to_owned(),
        "--manifest-path".to_owned(),
        manifest.to_string_lossy().into_owned(),
        "--target-dir".to_owned(),
        target_directory.to_string_lossy().into_owned(),
    ];
    let run = run_supervised(
        "rustup",
        &args,
        &source,
        &environment,
        &default_limits(),
        deadline,
    )?;
    if run.status_code != Some(0) {
        return Err(refusal(
            RefusalCode::TestExitNonzero,
            "the candidate test run exited non-zero",
        ));
    }
    Ok(())
}

/// One built candidate component found under a published stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedComponent {
    path: PathBuf,
    digest: String,
    bytes: u64,
}

impl StagedComponent {
    /// The absolute path of the built component bytes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The observed component digest.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The observed component byte length.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Locate and hash the one built component under a published stage.
///
/// The launch step loads exactly the bytes the declared recipe produced: the
/// declared build is resolved first, then the single release wasm artifact the
/// build left is located and hashed. Nothing is staged or written here.
///
/// # Errors
///
/// Returns every staged_build_context refusal, BUILD_ARTIFACT_INVALID when
/// the release directory holds no unique wasm artifact, and BUILD_IO when the
/// artifact cannot be read.
pub fn staged_built_component(
    stage: &Path,
) -> Result<StagedComponent, RecoveryRefusal> {
    let (source, _declaration) = staged_build_context(stage, None)?;
    let path = locate_artifact(&source, PINNED_TARGET)?;
    let (bytes, digest) = hash_artifact(&path)?;
    Ok(StagedComponent { path, digest, bytes })
}

#[cfg(test)]
mod tests {
    use super::{
        BuildRequest, CARGO_CONFIG_DIR, CARGO_HOME_DIR, ENV_ALLOWLIST,
        PINNED_TARGET, PINNED_TOOLCHAIN, PINNED_TOOLCHAIN_COMMIT,
        PINNED_TOOLCHAIN_HOST, PINNED_TOOLCHAIN_RELEASE, RECIPE_ID,
        REMAP_TOKEN, RustcVersion, SOURCE_SIDE, TARGET_DIR, VENDOR_DIR, build,
        build_environment, build_staged, hash_artifact, locate_artifact,
        parse_rustc_version, run_checked, run_supervised,
        verify_declared_inputs, verify_output_digest,
        verify_toolchain_identity,
    };
    use crate::lockfile::render_workspace_lock;
    use crate::module::manifest::{
        BuildDeclaration, BuildInputDeclaration, load_module_declarations,
    };
    use crate::recovery::stage::{
        KNOWN_GOOD_SIDE, StageRequest, StagedRecovery, stage,
    };
    use siralos_core::composition::lock::{
        LockBuildIdentity, LockHostIdentity, LockModuleIdentity, LockRenderer,
        create_workspace_lock_v4,
    };
    use siralos_core::identity::sha256_hex;
    use siralos_core::recovery::{RecoveryRefusal, RefusalCode};
    use siralos_core::runtime::sandbox::SandboxLimits;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const VERSION_TEXT: &str = "\
rustc 1.97.1 (8bab26f4f 2026-07-14)\n\
binary: rustc\n\
commit-hash: 8bab26f4f68e0e26f0bb7960be334d5b520ea452\n\
commit-date: 2026-07-14\n\
host: x86_64-pc-windows-gnu\n\
release: 1.97.1\n\
LLVM version: 22.1.6\n";

    const CARGO_TOML: &[u8] = b"[package]\nname = \"demo\"\n";
    const LIB_RS: &[u8] = b"pub fn answer() -> u32 { 42 }\n";

    fn scratch(label: &str) -> PathBuf {
        // A short scratch name keeps the crate's nested target paths under
        // the Windows MAX_PATH boundary the mingw linker handles; the label
        // is used only by the assertion messages above it.
        let _ = label;
        let path = std::env::temp_dir().join(format!(
            "s4-{}-{}",
            std::process::id(),
            crate::test_support::unique()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch root");
        path
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture parent");
        }
        fs::write(path, bytes).expect("fixture file");
    }

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn parsed() -> RustcVersion {
        parse_rustc_version(VERSION_TEXT).expect("the pinned identity parses")
    }

    fn declaration(
        recipe: &str,
        toolchain: &str,
        target: &str,
        inputs: Vec<BuildInputDeclaration>,
        output_digest: String,
    ) -> BuildDeclaration {
        let spell = |digest: String| {
            if digest.starts_with("sha256:") {
                digest
            } else {
                format!("sha256:{digest}")
            }
        };
        BuildDeclaration {
            recipe: recipe.to_owned(),
            toolchain: toolchain.to_owned(),
            target: target.to_owned(),
            inputs: inputs
                .into_iter()
                .map(|input| BuildInputDeclaration {
                    path: input.path,
                    digest: spell(input.digest),
                })
                .collect(),
            output_path: "modules/demo/demo.component.wasm".to_owned(),
            output_digest: spell(output_digest),
        }
    }

    fn identity(declaration: &BuildDeclaration) -> LockBuildIdentity {
        LockBuildIdentity::try_from(declaration).expect("valid identity")
    }

    fn code_of<T: std::fmt::Debug>(
        result: Result<T, RecoveryRefusal>,
    ) -> RefusalCode {
        result.expect_err("must be refused").code()
    }

    #[test]
    fn the_pinned_identity_parses_from_rustc_vv() {
        let version = parsed();
        assert_eq!(version.release, PINNED_TOOLCHAIN_RELEASE);
        assert!(version.commit.starts_with(PINNED_TOOLCHAIN_COMMIT));
        assert_eq!(version.host, PINNED_TOOLCHAIN_HOST);
        assert_eq!(parse_rustc_version("rustc 1.97.1\n"), None);
        assert_eq!(parse_rustc_version(""), None);
        assert_eq!(
            parse_rustc_version("release: 1.97.1\nhost: x\n"),
            None,
            "a missing commit is not an identity"
        );
    }

    #[test]
    fn the_pinned_identity_binds_release_commit_host_target_and_presence() {
        let base = parsed();
        let accepted = verify_toolchain_identity(
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            &base,
            true,
        )
        .expect("the pinned identity is accepted");
        assert_eq!(accepted.release(), PINNED_TOOLCHAIN_RELEASE);
        assert_eq!(accepted.target(), PINNED_TARGET);
        assert_eq!(
            accepted.fingerprint(),
            format!(
                "1.97.1 (8bab26f4f) host={PINNED_TOOLCHAIN_HOST} target={PINNED_TARGET}"
            )
        );
        assert!(
            verify_toolchain_identity(
                PINNED_TOOLCHAIN,
                PINNED_TARGET,
                &base,
                true
            )
            .is_ok(),
            "the full rustup spelling is accepted too"
        );

        let mut wrong = base.clone();
        wrong.release = "1.98.0".to_owned();
        assert_eq!(
            code_of(verify_toolchain_identity(
                PINNED_TOOLCHAIN_RELEASE,
                PINNED_TARGET,
                &wrong,
                true
            )),
            RefusalCode::RecipeToolchainMismatch
        );
        let mut wrong = base.clone();
        wrong.commit = "0000000".to_owned();
        assert_eq!(
            code_of(verify_toolchain_identity(
                PINNED_TOOLCHAIN_RELEASE,
                PINNED_TARGET,
                &wrong,
                true
            )),
            RefusalCode::RecipeToolchainMismatch
        );
        let mut wrong = base.clone();
        wrong.host = "x86_64-unknown-linux-gnu".to_owned();
        assert_eq!(
            code_of(verify_toolchain_identity(
                PINNED_TOOLCHAIN_RELEASE,
                PINNED_TARGET,
                &wrong,
                true
            )),
            RefusalCode::RecipeToolchainMismatch
        );
        assert_eq!(
            code_of(verify_toolchain_identity(
                PINNED_TOOLCHAIN_RELEASE,
                PINNED_TARGET,
                &base,
                false
            )),
            RefusalCode::RecipeToolchainMismatch,
            "an absent target is a toolchain mismatch"
        );
        assert_eq!(
            code_of(verify_toolchain_identity(
                PINNED_TOOLCHAIN_RELEASE,
                "wasm32-wasi",
                &base,
                true
            )),
            RefusalCode::RecipeToolchainMismatch
        );
        assert_eq!(
            code_of(verify_toolchain_identity(
                "1.96.0",
                PINNED_TARGET,
                &base,
                true
            )),
            RefusalCode::RecipeToolchainMismatch
        );
    }

    #[test]
    fn an_unknown_recipe_is_refused_by_name_before_any_read() {
        let declaration = declaration(
            "cargo-vendored/2",
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            vec![BuildInputDeclaration {
                path: "Cargo.toml".to_owned(),
                digest: digest('a'),
            }],
            digest('b'),
        );
        let failure = build(&BuildRequest::new(
            Path::new("this-source-does-not-exist"),
            &declaration,
        ))
        .expect_err("unknown recipe");
        assert_eq!(failure.code(), RefusalCode::RecipeUnsupported);
        assert_eq!(failure.code_str(), "RECIPE_UNSUPPORTED");
    }

    #[test]
    fn a_wrong_declared_toolchain_or_target_is_refused_before_any_read() {
        let wrong_toolchain = declaration(
            RECIPE_ID,
            "1.96.0",
            PINNED_TARGET,
            Vec::new(),
            digest('b'),
        );
        assert_eq!(
            code_of(build(&BuildRequest::new(
                Path::new("this-source-does-not-exist"),
                &wrong_toolchain,
            ))),
            RefusalCode::RecipeToolchainMismatch
        );
        let wrong_target = declaration(
            RECIPE_ID,
            PINNED_TOOLCHAIN_RELEASE,
            "wasm32-wasi",
            Vec::new(),
            digest('b'),
        );
        assert_eq!(
            code_of(build(&BuildRequest::new(
                Path::new("this-source-does-not-exist"),
                &wrong_target,
            ))),
            RefusalCode::RecipeToolchainMismatch
        );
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
    fn a_link_inside_the_staged_source_is_refused_before_any_build_path() {
        let root = scratch("linked-source");
        write_file(&root.join("Cargo.toml"), CARGO_TOML);
        write_file(&root.join("src/lib.rs"), LIB_RS);
        let target = root.join("elsewhere");
        fs::create_dir(&target).expect("link target");
        write_file(&target.join("x.txt"), b"x");
        let link = root.join("linked");
        assert!(
            make_link(&target, &link),
            "the host cannot create a link or junction; this row stays unverified"
        );
        let declaration = declaration(
            RECIPE_ID,
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            vec![BuildInputDeclaration {
                path: "Cargo.toml".to_owned(),
                digest: sha256_hex(CARGO_TOML),
            }],
            digest('b'),
        );
        let failure = build(&BuildRequest::new(&root, &declaration))
            .expect_err("a linked source is refused");
        assert_eq!(failure.code_str(), "RECOVERY_STAGE_ENTRY_INVALID");
        for name in [VENDOR_DIR, CARGO_HOME_DIR, CARGO_CONFIG_DIR, TARGET_DIR]
        {
            assert!(!root.join(name).exists(), "nothing was created: {name}");
        }
        let _ = std::fs::remove_dir(&link);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn every_declared_input_is_verified_before_a_build_path_exists() {
        let root = scratch("inputs");
        write_file(&root.join("Cargo.toml"), CARGO_TOML);
        write_file(&root.join("src/lib.rs"), LIB_RS);
        let declaration = declaration(
            RECIPE_ID,
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            vec![
                BuildInputDeclaration {
                    path: "Cargo.toml".to_owned(),
                    digest: sha256_hex(CARGO_TOML),
                },
                BuildInputDeclaration {
                    path: "src/lib.rs".to_owned(),
                    digest: sha256_hex(LIB_RS),
                },
            ],
            digest('b'),
        );
        let identity = identity(&declaration);
        let canonical_digest =
            verify_declared_inputs(&root, &identity).expect("verified");
        assert_eq!(canonical_digest.len(), 64);
        for name in [VENDOR_DIR, CARGO_HOME_DIR, CARGO_CONFIG_DIR, TARGET_DIR]
        {
            assert!(
                !root.join(name).exists(),
                "verification creates nothing: {name}"
            );
        }

        write_file(
            &root.join("src/lib.rs"),
            b"pub fn answer() -> u32 { 43 }\n",
        );
        let failure =
            verify_declared_inputs(&root, &identity).expect_err("drift");
        assert_eq!(
            failure.code(),
            RefusalCode::CandidateDeclaredInputMismatch
        );
        assert_eq!(failure.code_str(), "CANDIDATE_DECLARED_INPUT_MISMATCH");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_missing_declared_input_is_refused() {
        let root = scratch("missing-input");
        let declaration = declaration(
            RECIPE_ID,
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            vec![BuildInputDeclaration {
                path: "Cargo.toml".to_owned(),
                digest: digest('a'),
            }],
            digest('b'),
        );
        let identity = identity(&declaration);
        assert_eq!(
            code_of(verify_declared_inputs(&root, &identity)),
            RefusalCode::CandidateDeclaredInputMismatch
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn output_digest_comparison_refuses_drift() {
        assert_eq!(verify_output_digest(&digest('a'), &digest('a')), Ok(()));
        let failure = verify_output_digest(&digest('a'), &digest('b'))
            .expect_err("drift");
        assert_eq!(failure.code(), RefusalCode::BuildOutputDrift);
        assert_eq!(failure.code_str(), "BUILD_OUTPUT_DRIFT");
    }

    #[test]
    fn a_reused_build_directory_is_refused_before_any_spawn() {
        let root = scratch("reused");
        write_file(&root.join("Cargo.toml"), CARGO_TOML);
        fs::create_dir(root.join(TARGET_DIR)).expect("stale target");
        let declaration = declaration(
            RECIPE_ID,
            PINNED_TOOLCHAIN_RELEASE,
            PINNED_TARGET,
            vec![BuildInputDeclaration {
                path: "Cargo.toml".to_owned(),
                digest: sha256_hex(CARGO_TOML),
            }],
            digest('b'),
        );
        let failure = build(&BuildRequest::new(&root, &declaration))
            .expect_err("reused crate source");
        assert_eq!(failure.code(), RefusalCode::BuildDirectoryExists);
        assert_eq!(failure.code_str(), "BUILD_DIRECTORY_EXISTS");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_environment_is_allowlisted_and_flags_are_never_inherited() {
        let root = scratch("environment");
        let home = root.join(CARGO_HOME_DIR);
        let parent = vec![
            ("PATH".to_owned(), "C:\\tools".to_owned()),
            ("USERPROFILE".to_owned(), "C:\\Users\\test".to_owned()),
            ("RUSTFLAGS".to_owned(), "-C target-cpu=native".to_owned()),
            (
                "CARGO_ENCODED_RUSTFLAGS".to_owned(),
                "--cfg inherited".to_owned(),
            ),
            ("CARGO_HOME".to_owned(), "C:\\host-cargo".to_owned()),
            ("SIRALOS_EVIL".to_owned(), "leak".to_owned()),
            ("rustup_home".to_owned(), "C:\\rustup".to_owned()),
        ];
        let environment = build_environment(&parent, Some(&home), Some(&root));
        let named = |name: &str| {
            environment
                .iter()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(named("PATH"), Some("C:\\tools"));
        assert_eq!(named("USERPROFILE"), Some("C:\\Users\\test"));
        assert_eq!(named("RUSTUP_HOME"), Some("C:\\rustup"));
        assert_eq!(named("RUSTFLAGS"), None);
        assert_eq!(named("SIRALOS_EVIL"), None);
        assert_eq!(named("CARGO_NET_OFFLINE"), Some("true"));
        let home_text = home.to_string_lossy().into_owned();
        assert_eq!(named("CARGO_HOME"), Some(home_text.as_str()));
        let remap = named("CARGO_ENCODED_RUSTFLAGS").expect("remap");
        assert_eq!(
            remap,
            format!("--remap-path-prefix={}={REMAP_TOKEN}", root.display())
        );
        assert_eq!(remap.matches("--remap-path-prefix=").count(), 1);
        assert!(
            ENV_ALLOWLIST.iter().all(|name| {
                !name.eq_ignore_ascii_case("RUSTFLAGS")
                    && !name.eq_ignore_ascii_case("CARGO_ENCODED_RUSTFLAGS")
                    && !name.eq_ignore_ascii_case("CARGO_HOME")
            }),
            "the allowlist never names An inherited build flag"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_artifact_locator_requires_exactly_one_release_wasm() {
        let root = scratch("artifact");
        let release =
            root.join(TARGET_DIR).join(PINNED_TARGET).join("release");
        fs::create_dir_all(&release).expect("release directory");
        assert_eq!(
            code_of(locate_artifact(&root, PINNED_TARGET)),
            RefusalCode::BuildArtifact
        );
        write_file(&release.join("demo.wasm"), b"one");
        let found = locate_artifact(&root, PINNED_TARGET).expect("one");
        assert_eq!(found, release.join("demo.wasm"));
        write_file(&release.join("extra.wasm"), b"two");
        assert_eq!(
            code_of(locate_artifact(&root, PINNED_TARGET)),
            RefusalCode::BuildArtifact
        );
        write_file(&release.join("notes.txt"), b"ignored");
        fs::remove_file(release.join("extra.wasm")).expect("remove");
        assert_eq!(
            locate_artifact(&root, PINNED_TARGET).expect("one again"),
            release.join("demo.wasm")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    fn flood_command(marker: &str) -> (String, String) {
        if cfg!(windows) {
            (
                "cmd".to_owned(),
                format!(
                    "(for /L %i in (1,1,100000) do @echo \
                     0123456789012345678901234567890123456789) \
                     & ping -n 6 127.0.0.1 >NUL & echo late>{marker}"
                ),
            )
        } else {
            (
                "sh".to_owned(),
                format!(
                    "i=0; while [ $i -lt 100000 ]; do echo \
                     0123456789012345678901234567890123456789; \
                     i=$((i+1)); done; sleep 5; echo late > {marker}"
                ),
            )
        }
    }

    fn sleep_command(marker: &str) -> (String, String) {
        if cfg!(windows) {
            (
                "cmd".to_owned(),
                format!("ping -n 30 127.0.0.1 >NUL & echo late>{marker}"),
            )
        } else {
            ("sh".to_owned(), format!("sleep 30; echo late > {marker}"))
        }
    }

    fn small_limits(
        timeout_ms: u64,
        stdout: usize,
        stderr: usize,
    ) -> SandboxLimits {
        SandboxLimits {
            timeout_ms,
            stdout_max_bytes: stdout,
            stderr_max_bytes: stderr,
        }
    }

    /// A step command whose direct child waits on a descendant that writes a
    /// marker after a short delay: only a tree kill stops the marker.
    fn tree_command(root: &Path, marker: &str) -> (String, Vec<String>) {
        if cfg!(windows) {
            fs::write(
                root.join("child.cmd"),
                "@echo off\r\ncmd /C descendant.cmd\r\nping -n 30 127.0.0.1 >NUL\r\n",
            )
            .expect("child script");
            fs::write(
                root.join("descendant.cmd"),
                format!(
                    "@echo off\r\nping -n 4 127.0.0.1 >NUL\r\necho late>{marker}\r\n"
                ),
            )
            .expect("descendant script");
            ("cmd".to_owned(), vec!["/C".to_owned(), "child.cmd".to_owned()])
        } else {
            fs::write(root.join("child.sh"), "sh descendant.sh\nsleep 30\n")
                .expect("child script");
            fs::write(
                root.join("descendant.sh"),
                format!("sleep 3\necho late > {marker}\n"),
            )
            .expect("descendant script");
            ("sh".to_owned(), vec!["child.sh".to_owned()])
        }
    }

    fn supervised_environment() -> Vec<(String, String)> {
        build_environment(&super::process_environment(), None, None)
    }

    fn shell_args(command: String) -> Vec<String> {
        if cfg!(windows) {
            vec!["/C".to_owned(), command]
        } else {
            vec!["-c".to_owned(), command]
        }
    }

    #[test]
    fn a_flooding_build_child_is_killed_and_typed() {
        let root = scratch("flood");
        let (program, command) = flood_command("late-flood.txt");
        let start = Instant::now();
        let failure = run_supervised(
            &program,
            &shell_args(command),
            &root,
            &supervised_environment(),
            &small_limits(30_000, 256, 256),
            None,
        )
        .expect_err("the cap stops the child");
        assert_eq!(failure.code(), RefusalCode::OutputCap);
        assert_eq!(failure.code_str(), "RECOVERY_OUTPUT_CAP");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the cap, not the timeout, ended the run: {:?}",
            start.elapsed()
        );
        assert!(
            !root.join("late-flood.txt").exists(),
            "the child was killed before its post-flood command"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_timing_out_build_child_is_killed_and_typed() {
        let root = scratch("timeout");
        let (program, command) = sleep_command("late-timeout.txt");
        let start = Instant::now();
        let failure = run_supervised(
            &program,
            &shell_args(command),
            &root,
            &supervised_environment(),
            &small_limits(200, 4_096, 4_096),
            None,
        )
        .expect_err("the deadline stops the child");
        assert_eq!(failure.code(), RefusalCode::RecoveryTimeout);
        assert_eq!(failure.code_str(), "RECOVERY_TIMEOUT");
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the timeout ended the run: {:?}",
            start.elapsed()
        );
        assert!(!root.join("late-timeout.txt").exists());
        // The supervisor kills the child and best-effort its process tree;
        // cleanup is best-effort here rather than a second assertion.
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_nonzero_build_child_is_typed_as_a_failed_build() {
        let root = scratch("nonzero");
        let (program, command) = if cfg!(windows) {
            ("cmd".to_owned(), "exit /b 3".to_owned())
        } else {
            ("sh".to_owned(), "exit 3".to_owned())
        };
        let failure = run_checked(
            &program,
            &shell_args(command),
            &root,
            &supervised_environment(),
            &small_limits(30_000, 4_096, 4_096),
            None,
        )
        .expect_err("a nonzero child is refused");
        assert_eq!(failure.code(), RefusalCode::BuildExitNonzero);
        assert_eq!(failure.code_str(), "BUILD_EXIT_NONZERO");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_timing_out_step_kills_its_whole_child_tree_and_is_typed() {
        let root = scratch("tree-timeout");
        let (program, args) = tree_command(&root, "late-tree.txt");
        let failure = run_supervised(
            &program,
            &args,
            &root,
            &supervised_environment(),
            &small_limits(300, 4_096, 4_096),
            None,
        )
        .expect_err("the deadline stops the step tree");
        assert_eq!(failure.code(), RefusalCode::RecoveryTimeout);
        assert_eq!(failure.code_str(), "RECOVERY_TIMEOUT");
        // The direct child is reaped already; give an orphaned descendant
        // more than its own delay to write the marker if it survived.
        std::thread::sleep(Duration::from_millis(4_000));
        assert!(
            !root.join("late-tree.txt").exists(),
            "a descendant outlived the timed-out step tree"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_attempt_deadline_shrinks_the_step_timeout_before_it_elapses() {
        let root = scratch("deadline");
        let (program, command) = sleep_command("late-deadline.txt");
        let start = Instant::now();
        let deadline = Instant::now() + Duration::from_millis(200);
        let failure = run_supervised(
            &program,
            &shell_args(command),
            &root,
            &supervised_environment(),
            &small_limits(30_000, 4_096, 4_096),
            Some(deadline),
        )
        .expect_err("the attempt deadline stops the step");
        assert_eq!(failure.code(), RefusalCode::RecoveryTimeout);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the step did not wait out its 30s process timeout: {:?}",
            start.elapsed()
        );
        assert!(!root.join("late-deadline.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_stage_without_a_crate_source_side_is_refused() {
        let base = scratch("no-source-side");
        let stage_root = base.join("stage");
        let known_good = stage_root.join(KNOWN_GOOD_SIDE);
        fs::create_dir_all(&known_good).expect("known-good");
        fs::write(
            known_good.join("siralos.toml"),
            format!(
                "[modules.demo]\npath = \"modules/demo\"\ndigest = \"sha256:{}\"\n\n[modules.demo.build]\nrecipe = \"{RECIPE_ID}\"\ntoolchain = \"{PINNED_TOOLCHAIN_RELEASE}\"\ntarget = \"{PINNED_TARGET}\"\ninputs = [\n  {{ path = \"Cargo.toml\", digest = \"sha256:{}\" }},\n]\noutput = {{ path = \"modules/demo/demo.wasm\", digest = \"sha256:{}\" }}\n",
                digest('a'),
                digest('b'),
                digest('c')
            ),
        )
        .expect("declaration");
        assert_eq!(
            code_of(build_staged(&stage_root, None)),
            RefusalCode::StagePathInvalid
        );
        fs::remove_dir_all(base).expect("cleanup");
    }

    #[test]
    fn build_staged_refuses_a_directory_that_is_not_a_stage() {
        let root = scratch("not-a-stage");
        assert_eq!(
            code_of(build_staged(&root, None)),
            RefusalCode::StagePathInvalid
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_built_artifact_is_read_and_hashed() {
        let root = scratch("hash");
        let artifact = root.join("demo.wasm");
        write_file(&artifact, b"artifact-bytes");
        let (bytes, digest) = hash_artifact(&artifact).expect("hashed");
        assert_eq!(bytes, 14);
        assert_eq!(digest, sha256_hex(b"artifact-bytes"));
        fs::remove_dir_all(root).expect("cleanup");
    }

    const EXAMPLE_INPUTS: [(&str, &str); 4] = [
        (
            "Cargo.toml",
            "e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991",
        ),
        (
            "Cargo.lock",
            "50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3",
        ),
        (
            "src/lib.rs",
            "771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062",
        ),
        (
            "wit/rust-source-outline.wit",
            "a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9",
        ),
    ];
    const EXAMPLE_OUTPUT_DIGEST: &str =
        "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7";
    const EXAMPLE_OUTPUT_BYTES: u64 = 888_410;

    /// Copy the four tracked build inputs into a fresh crate source root.
    ///
    /// The two-root proof staged exactly these files into a fresh root, so the
    /// fixture never copies the example's own `target/` (which is not a build
    /// input and would blow the stage bounds).
    fn example_source(base: &Path, edited: bool) -> PathBuf {
        let source = base.join("crate");
        let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/rust-source-outline");
        for (path, digest) in EXAMPLE_INPUTS {
            let bytes = fs::read(example.join(path)).expect("tracked input");
            if !edited {
                assert_eq!(
                    sha256_hex(&bytes),
                    digest,
                    "the tracked input matches its recorded digest: {path}"
                );
            }
            let bytes = if edited && path == "src/lib.rs" {
                let text = String::from_utf8(bytes).expect("utf8 source");
                let changed = text.replace("128 * 1024", "128 * 1024 + 1");
                assert_ne!(changed, text, "the drift edit changes the source");
                changed.into_bytes()
            } else {
                bytes
            };
            write_file(&source.join(path), &bytes);
        }
        source
    }

    /// Install one module folder and stage it with its crate source root.
    ///
    /// The module folder is the install target: a component and its manifest,
    /// no crate source. The declaration names the crate-relative inputs and
    /// the recorded output digest, so an edited source still verifies and only
    /// the built output can drift.
    fn example_stage(
        base: &Path,
        source: &Path,
        label: &str,
    ) -> (PathBuf, StagedRecovery) {
        let workspace = base.join("ws");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        let module = workspace.join("plugins/rust-outline");
        let component = b"installed-module-component".to_vec();
        let component_digest = sha256_hex(&component);
        write_file(&module.join("rust-outline.component.wasm"), &component);
        let manifest = format!(
            "id = \"rust-outline\"\ndigest = \"{component_digest}\"\nabi = \"siralos:rust-source-outline@0.1.0\"\ncomponent = \"rust-outline.component.wasm\"\n"
        );
        write_file(&module.join("module-manifest.toml"), manifest.as_bytes());

        let mut declaration = format!(
            "[modules.rust-outline]\npath = \"plugins/rust-outline\"\ndigest = \"sha256:{component_digest}\"\n\n[modules.rust-outline.build]\nrecipe = \"{RECIPE_ID}\"\ntoolchain = \"{PINNED_TOOLCHAIN_RELEASE}\"\ntarget = \"{PINNED_TARGET}\"\ninputs = [\n"
        );
        for (path, _) in EXAMPLE_INPUTS {
            let digest = sha256_hex(
                &fs::read(source.join(path)).expect("staged input"),
            );
            declaration.push_str(&format!(
                "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
            ));
        }
        declaration.push_str(&format!(
            "]\noutput = {{ path = \"plugins/rust-outline/rust-outline.component.wasm\", digest = \"sha256:{EXAMPLE_OUTPUT_DIGEST}\" }}\n"
        ));
        write_file(&workspace.join("siralos.toml"), declaration.as_bytes());

        let loaded =
            load_module_declarations(&workspace).expect("seeded declaration");
        let declared = loaded
            .declarations
            .iter()
            .find(|entry| entry.id == "rust-outline")
            .expect("seeded module");
        let mut identity = LockBuildIdentity::try_from(
            declared.build.as_ref().expect("the module declares a build"),
        )
        .expect("the declared build is valid");
        // The conversion owns the build fields; the module id is the
        // declaration's, exactly as the stage's re-derived lock sets it.
        identity.module_id = "rust-outline".to_owned();
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: "rust-outline".to_owned(),
                path: "plugins/rust-outline".to_owned(),
                digest: component_digest,
            }],
            &[identity],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("seeded lock");
        write_file(
            &workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
        );

        let stage_root = stages.join(label);
        let staged = stage(
            &StageRequest::new(&workspace, None, "rust-outline", &stage_root)
                .with_source(source),
        )
        .expect("the example stages");
        (stage_root, staged)
    }

    /// The full recipe row. It needs the untracked local Cargo registry
    /// cache and the installed wasm32-wasip2 target, so it is opt-in. It
    /// stages the example from a fresh crate source root and builds the
    /// published stage. Run with --ignored --nocapture.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs the local registry cache and wasm32-wasip2; run with --ignored"]
    fn the_unchanged_staged_tree_reproduces_the_two_root_artifact() {
        let base = scratch("full-build");
        let source = example_source(&base, false);
        let (stage_root, staged) = example_stage(&base, &source, "s4");
        let built = build_staged(&stage_root, None)
            .expect("the declared build reproduces its output");
        assert_eq!(built.recipe(), RECIPE_ID);
        assert_eq!(built.toolchain().release(), PINNED_TOOLCHAIN_RELEASE);
        assert!(
            built.toolchain().commit().starts_with(PINNED_TOOLCHAIN_COMMIT)
        );
        assert_eq!(built.toolchain().host(), PINNED_TOOLCHAIN_HOST);
        assert_eq!(built.toolchain().target(), PINNED_TARGET);
        assert_eq!(
            built.declared_inputs_digest(),
            staged.declared_inputs_digest(),
            "the build hashes exactly the inputs the stage pinned"
        );
        assert_eq!(
            built.output_path(),
            "plugins/rust-outline/rust-outline.component.wasm"
        );
        assert_eq!(built.output_digest(), EXAMPLE_OUTPUT_DIGEST);
        assert_eq!(built.output_bytes(), EXAMPLE_OUTPUT_BYTES);
        println!(
            "observed recipe={} toolchain={} declared-inputs={} output={} bytes={} digest={}",
            built.recipe(),
            built.toolchain().fingerprint(),
            built.declared_inputs_digest(),
            built.output_path(),
            built.output_bytes(),
            built.output_digest()
        );
        fs::remove_dir_all(base).expect("cleanup");
    }

    /// The edited-input control. The edit is re-declared in the staged source,
    /// so every declared input verifies; the built output no longer matches
    /// the declared digest, and the recipe refuses with BUILD_OUTPUT_DRIFT.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs the local registry cache and wasm32-wasip2; run with --ignored"]
    fn editing_one_declared_input_changes_the_output_digest() {
        let base = scratch("edited-build");
        let source = example_source(&base, true);
        let (stage_root, staged) = example_stage(&base, &source, "s4");
        let failure = build_staged(&stage_root, None)
            .expect_err("the edited input produces a different output");
        assert_eq!(failure.code(), RefusalCode::BuildOutputDrift);
        assert_eq!(failure.code_str(), "BUILD_OUTPUT_DRIFT");
        assert_eq!(
            staged.source().expect("source").entries().len(),
            4,
            "the edited input was staged from the re-declared crate source"
        );
        let artifact =
            locate_artifact(&stage_root.join(SOURCE_SIDE), PINNED_TARGET)
                .expect("the edited build still produces one artifact");
        let (bytes, digest) = hash_artifact(&artifact).expect("hash");
        assert_ne!(digest, EXAMPLE_OUTPUT_DIGEST);
        println!(
            "edited-input observed bytes={} digest={} (declared {})",
            bytes, digest, EXAMPLE_OUTPUT_DIGEST
        );
        fs::remove_dir_all(base).expect("cleanup");
    }
}
