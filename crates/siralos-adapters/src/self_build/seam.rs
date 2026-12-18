//! The external-effects seam for one self build.
//!
//! The orchestrator decides what a self build does; this seam performs the
//! three effects it needs and nothing else. [HostSeam] is the production
//! implementation: it probes the pinned toolchain, runs the locked offline
//! host build, and health-checks the candidate. The trait exists so the
//! failure and success paths can be exercised hermetically without compiling
//! this tree.
//!
//! Every child runs with an allowlisted environment built from scratch, so no
//! inherited build flag can change the recipe: RUSTFLAGS, RUSTDOCFLAGS,
//! CARGO_ENCODED_RUSTFLAGS, CARGO_TARGET_DIR, CARGO_BUILD_TARGET, RUSTC_WRAPPER,
//! and RUSTUP_TOOLCHAIN are all absent. Cargo additionally receives
//! CARGO_NET_OFFLINE=true, and the health-check children get a stage-owned
//! USERPROFILE/HOME so the headless turn cannot read the developer's real
//! configuration or reach a live provider.
//!
//! Child output is bounded: stdout retains at most its head bound and stderr
//! keeps only its tail bound (the last N bytes), while both pipes are drained
//! for the whole child lifetime. A child that exceeds its wall-clock budget is
//! killed and reaped, and a success status is never reported beside a timeout.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{Error as IoError, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use siralos_core::version::Version;

use super::{
    BUILD_DIR_NAME, MAX_BUILD_LOG_BYTES, PINNED_COMMIT, PINNED_HOST,
    PINNED_RELEASE,
};

/// Parent environment names any child may receive.
///
/// The list is deliberately small and contains no build flag: every Cargo and
/// Rust setting that could change the recipe or its output path is either
/// recipe-owned or absent.
const CHILD_ENV: &[&str] = &[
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
    "CARGO_HOME",
];

/// Wall-clock budget of the toolchain probe.
const TOOLCHAIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Wall-clock budget of one host build.
const BUILD_TIMEOUT: Duration = Duration::from_secs(1_800);
/// Wall-clock budget of one health-check child.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(120);
/// Retained head bound of a child's stdout.
const OUTPUT_HEAD_BYTES: usize = 1024 * 1024;
/// Grace period for the pipe readers after the child is reaped.
const READER_GRACE: Duration = Duration::from_millis(500);
/// Poll cadence while waiting on a child.
const WAIT_POLL: Duration = Duration::from_millis(10);

/// One observed compiler identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    release: String,
    commit: String,
    host: String,
}

impl Toolchain {
    /// One observed compiler identity.
    #[must_use]
    pub fn new(
        release: impl Into<String>,
        commit: impl Into<String>,
        host: impl Into<String>,
    ) -> Self {
        Self {
            release: release.into(),
            commit: commit.into(),
            host: host.into(),
        }
    }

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

    /// Whether this identity is the repository pin.
    #[must_use]
    pub(crate) fn is_pinned(&self) -> bool {
        self.release == PINNED_RELEASE
            && self.commit.starts_with(PINNED_COMMIT)
            && self.host == PINNED_HOST
    }
}

/// Why one seam effect could not be performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamFault {
    check: &'static str,
    transient: bool,
}

impl SeamFault {
    /// The fixed name of the effect that failed (never a path or a message).
    #[must_use]
    pub fn check(&self) -> &'static str {
        self.check
    }

    /// Whether the same effect may succeed if retried once.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        self.transient
    }

    pub(crate) fn new(check: &'static str) -> Self {
        Self { check, transient: false }
    }

    pub(crate) fn transient(check: &'static str) -> Self {
        Self { check, transient: true }
    }
}

/// One build request: the read-only workspace and the stage-owned target root.
#[derive(Debug, Clone, Copy)]
pub struct BuildInvocation<'a> {
    /// The workspace to build from; never written.
    pub workspace: &'a Path,
    /// The stage root that owns the target directory and every other write.
    pub stage_root: &'a Path,
}

/// One finished build attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRun {
    /// The process exit code, or None when the child was killed.
    pub status_code: Option<i32>,
    /// The wall clock expired first and the child was killed.
    pub timed_out: bool,
    /// stdout exceeded its head bound; the retained prefix is incomplete.
    pub stdout_truncated: bool,
    /// stderr exceeded the tail bound; earlier bytes were dropped.
    pub stderr_truncated: bool,
    /// The retained tail of stderr (at most the configured bound).
    pub stderr_tail: Vec<u8>,
}

/// One successful health check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    /// The version the candidate reported for its version check.
    pub version: String,
}

/// The three external effects one self build needs.
pub trait BuildSeam {
    /// Observe the toolchain the build would use.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the compiler identity cannot be observed.
    fn toolchain(&self, workspace: &Path) -> Result<Toolchain, SeamFault>;

    /// Run the declared host build.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when the build cannot be started at all.
    fn build(
        &self,
        invocation: &BuildInvocation<'_>,
    ) -> Result<BuildRun, SeamFault>;

    /// Health-check the built candidate.
    ///
    /// # Errors
    ///
    /// Returns a [SeamFault] when any health check fails or cannot run.
    fn health(
        &self,
        candidate: &Path,
        workspace: &Path,
        home: &Path,
    ) -> Result<HealthReport, SeamFault>;
}

/// The production seam: real compiler, real Cargo, real candidate.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostSeam;

impl BuildSeam for HostSeam {
    fn toolchain(&self, workspace: &Path) -> Result<Toolchain, SeamFault> {
        let captured = run_captured(
            OsStr::new("rustc"),
            &[OsString::from("-Vv")],
            workspace,
            &[],
            MAX_BUILD_LOG_BYTES,
            OUTPUT_HEAD_BYTES,
            TOOLCHAIN_TIMEOUT,
        )
        .map_err(|_| SeamFault::new("toolchain"))?;
        if captured.status_code != Some(0) || captured.timed_out {
            return Err(SeamFault::new("toolchain"));
        }
        let text = std::str::from_utf8(&captured.stdout)
            .map_err(|_| SeamFault::new("toolchain"))?;
        parse_rustc_vv(text).ok_or_else(|| SeamFault::new("toolchain"))
    }

    fn build(
        &self,
        invocation: &BuildInvocation<'_>,
    ) -> Result<BuildRun, SeamFault> {
        let arguments = build_arguments(invocation.stage_root);
        let offline = [("CARGO_NET_OFFLINE", OsStr::new("true"))];
        let captured = run_captured(
            OsStr::new("cargo"),
            &arguments,
            invocation.workspace,
            &offline,
            MAX_BUILD_LOG_BYTES,
            OUTPUT_HEAD_BYTES,
            BUILD_TIMEOUT,
        )
        .map_err(|_| SeamFault::new("cargo"))?;
        Ok(BuildRun {
            status_code: captured.status_code,
            timed_out: captured.timed_out,
            stdout_truncated: captured.stdout_truncated,
            stderr_truncated: captured.stderr_truncated,
            stderr_tail: captured.stderr,
        })
    }

    fn health(
        &self,
        candidate: &Path,
        workspace: &Path,
        home: &Path,
    ) -> Result<HealthReport, SeamFault> {
        let home_value = home.as_os_str();
        let overrides: [(&str, &OsStr); 2] =
            [("USERPROFILE", home_value), ("HOME", home_value)];

        let version_run = run_captured(
            candidate.as_os_str(),
            &[OsString::from("--version")],
            workspace,
            &overrides,
            MAX_BUILD_LOG_BYTES,
            OUTPUT_HEAD_BYTES,
            HEALTH_TIMEOUT,
        )
        .map_err(|_| SeamFault::new("version"))?;
        if version_run.status_code != Some(0) || version_run.timed_out {
            return Err(SeamFault::new("version"));
        }
        let version_text = std::str::from_utf8(&version_run.stdout)
            .map_err(|_| SeamFault::new("version"))?;
        let raw = version_text
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("siralos ")
            .ok_or_else(|| SeamFault::new("version"))?;
        let version =
            Version::parse(raw).map_err(|_| SeamFault::new("version"))?;

        let help_run = run_captured(
            candidate.as_os_str(),
            &[OsString::from("--help")],
            workspace,
            &overrides,
            MAX_BUILD_LOG_BYTES,
            OUTPUT_HEAD_BYTES,
            HEALTH_TIMEOUT,
        )
        .map_err(|_| SeamFault::new("help"))?;
        if help_run.status_code != Some(0) || help_run.timed_out {
            return Err(SeamFault::new("help"));
        }
        let help_text = std::str::from_utf8(&help_run.stdout)
            .map_err(|_| SeamFault::new("help"))?;
        if !help_text.contains("USAGE:") {
            return Err(SeamFault::new("help"));
        }

        let turn_run = run_captured(
            candidate.as_os_str(),
            &[
                OsString::from("--print"),
                OsString::from("hello"),
                OsString::from("--json"),
            ],
            workspace,
            &overrides,
            MAX_BUILD_LOG_BYTES,
            OUTPUT_HEAD_BYTES,
            HEALTH_TIMEOUT,
        )
        .map_err(|_| SeamFault::new("headless"))?;
        if turn_run.status_code != Some(0) || turn_run.timed_out {
            return Err(SeamFault::new("headless"));
        }
        let record: Value = serde_json::from_slice(&turn_run.stdout)
            .map_err(|_| SeamFault::new("headless"))?;
        let answered = record.get("failure").is_some_and(Value::is_null)
            && record.get("cancelled").and_then(Value::as_bool) == Some(false)
            && record
                .get("answer")
                .and_then(Value::as_str)
                .is_some_and(|answer| answer.contains("hello"));
        if !answered {
            return Err(SeamFault::new("headless"));
        }

        Ok(HealthReport { version: version.to_string() })
    }
}

/// The exact Cargo argument vector of one host build.
fn build_arguments(stage_root: &Path) -> Vec<OsString> {
    let target = plain_path(&stage_root.join(BUILD_DIR_NAME));
    vec![
        OsString::from("build"),
        OsString::from("--release"),
        OsString::from("--bin"),
        OsString::from("siralos"),
        OsString::from("--locked"),
        OsString::from("--offline"),
        OsString::from("--target-dir"),
        target.into_os_string(),
    ]
}

/// Strip a Windows verbatim prefix from a path handed to a child.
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

/// Parse the release, commit, and host from rustc -Vv.
fn parse_rustc_vv(text: &str) -> Option<Toolchain> {
    let mut release = None;
    let mut commit = None;
    let mut host = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("release: ") {
            release = Some(value.trim().to_owned());
        } else if let Some(value) = line.strip_prefix("commit-hash: ") {
            commit = Some(value.trim().to_owned());
        } else if let Some(value) = line.strip_prefix("host: ") {
            host = Some(value.trim().to_owned());
        }
    }
    Some(Toolchain { release: release?, commit: commit?, host: host? })
}

/// One finished child under bounded capture.
struct Captured {
    status_code: Option<i32>,
    timed_out: bool,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
}

/// Run one child with a cleared environment and bounded output capture.
fn run_captured(
    program: &OsStr,
    arguments: &[OsString],
    cwd: &Path,
    overrides: &[(&str, &OsStr)],
    stderr_cap: usize,
    stdout_cap: usize,
    timeout: Duration,
) -> std::io::Result<Captured> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    for name in CHILD_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for (name, value) in overrides {
        command.env(name, value);
    }
    // Every captured child runs with piped stdio and no console window: on
    // Windows a console-subsystem child of a console-less process would
    // otherwise allocate a visible console. The child never needs a console.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let stdout_pipe = match child.stdout.take() {
        Some(pipe) => pipe,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IoError::other("no stdout pipe"));
        }
    };
    let stderr_pipe = match child.stderr.take() {
        Some(pipe) => pipe,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IoError::other("no stderr pipe"));
        }
    };

    let stdout_sink = HeadSink::new(stdout_cap);
    let stderr_sink = TailSink::new(stderr_cap);
    spawn_head_reader(stdout_pipe, Arc::clone(&stdout_sink));
    spawn_tail_reader(stderr_pipe, Arc::clone(&stderr_sink));

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break None;
        }
        std::thread::sleep(WAIT_POLL);
    };

    wait_for_readers(stdout_sink.finished_flag(), stderr_sink.finished_flag());
    Ok(Captured {
        status_code,
        timed_out,
        stdout: stdout_sink.snapshot(),
        stdout_truncated: stdout_sink.truncated(),
        stderr: stderr_sink.snapshot(),
        stderr_truncated: stderr_sink.truncated(),
    })
}

/// Wait for both pipe readers, bounded by the reader grace period.
fn wait_for_readers(stdout: &AtomicBool, stderr: &AtomicBool) {
    let deadline = Instant::now() + READER_GRACE;
    while !(stdout.load(Ordering::SeqCst) && stderr.load(Ordering::SeqCst))
        && Instant::now() < deadline
    {
        std::thread::sleep(WAIT_POLL);
    }
}

/// The bounded head of a child stdout stream.
struct HeadSink {
    bytes: Mutex<Vec<u8>>,
    cap: usize,
    truncated: AtomicBool,
    finished: AtomicBool,
}

impl HeadSink {
    fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(Vec::new()),
            cap,
            truncated: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        })
    }

    fn push(&self, chunk: &[u8]) {
        let mut bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
        if bytes.len() >= self.cap {
            self.truncated.store(true, Ordering::SeqCst);
            return;
        }
        let room = self.cap - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            self.truncated.store(true, Ordering::SeqCst);
        } else {
            bytes.extend_from_slice(chunk);
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn truncated(&self) -> bool {
        self.truncated.load(Ordering::SeqCst)
    }

    fn finished_flag(&self) -> &AtomicBool {
        &self.finished
    }
}

/// The bounded tail of a child stderr stream.
struct TailSink {
    bytes: Mutex<VecDeque<u8>>,
    cap: usize,
    truncated: AtomicBool,
    finished: AtomicBool,
}

impl TailSink {
    fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(VecDeque::new()),
            cap,
            truncated: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        })
    }

    fn push(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
        if chunk.len() >= self.cap {
            bytes.clear();
            bytes.extend(&chunk[chunk.len() - self.cap..]);
            self.truncated.store(true, Ordering::SeqCst);
            return;
        }
        let overflow = bytes.len() + chunk.len() > self.cap;
        if overflow {
            let drop = bytes.len() + chunk.len() - self.cap;
            bytes.drain(..drop);
            self.truncated.store(true, Ordering::SeqCst);
        }
        bytes.extend(chunk);
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
            .collect()
    }

    fn truncated(&self) -> bool {
        self.truncated.load(Ordering::SeqCst)
    }

    fn finished_flag(&self) -> &AtomicBool {
        &self.finished
    }
}

/// Drain one stdout pipe into a bounded head sink.
fn spawn_head_reader<R: Read + Send + 'static>(
    mut pipe: R,
    sink: Arc<HeadSink>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => sink.push(&buffer[..read]),
                Err(_) => break,
            }
        }
        sink.finished.store(true, Ordering::SeqCst);
    });
}

/// Drain one stderr pipe into a bounded tail sink.
fn spawn_tail_reader<R: Read + Send + 'static>(
    mut pipe: R,
    sink: Arc<TailSink>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => sink.push(&buffer[..read]),
                Err(_) => break,
            }
        }
        sink.finished.store(true, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        CHILD_ENV, HeadSink, PINNED_COMMIT, PINNED_HOST, PINNED_RELEASE,
        TailSink, build_arguments, parse_rustc_vv, plain_path,
    };
    use std::path::{Path, PathBuf};

    const SAMPLE: &str = "rustc 1.97.1 (8bab26f4f 2026-07-14)\n\
binary: rustc\n\
commit-hash: 8bab26f4f68e0e26f0bb7960be334d5b520ea452\n\
commit-date: 2026-07-14\n\
host: x86_64-pc-windows-gnu\n\
release: 1.97.1\n\
LLVM version: 22.1.6\n";

    #[test]
    fn the_build_arguments_are_the_declared_recipe() {
        let stage = Path::new("a-stage");
        let arguments = build_arguments(stage);
        let text: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &text[..7],
            &[
                "build",
                "--release",
                "--bin",
                "siralos",
                "--locked",
                "--offline",
                "--target-dir",
            ]
        );
        assert_eq!(
            arguments[7],
            stage.join(super::BUILD_DIR_NAME).into_os_string()
        );
    }

    #[test]
    fn no_build_flag_is_inherited() {
        for forbidden in [
            "RUSTFLAGS",
            "RUSTDOCFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET",
            "RUSTC_WRAPPER",
            "RUSTUP_TOOLCHAIN",
        ] {
            assert!(
                !CHILD_ENV.contains(&forbidden),
                "{forbidden} must not be inherited"
            );
        }
        assert!(CHILD_ENV.contains(&"PATH"));
    }

    #[test]
    fn the_pinned_identity_parses_from_rustc_vv() {
        let toolchain = parse_rustc_vv(SAMPLE).expect("parsed identity");
        assert!(toolchain.is_pinned());
        assert_eq!(toolchain.release(), PINNED_RELEASE);
        assert_eq!(toolchain.host(), PINNED_HOST);
        assert!(toolchain.commit().starts_with(PINNED_COMMIT));
    }

    #[test]
    fn a_different_release_is_not_the_pin() {
        let text = SAMPLE.replace("release: 1.97.1", "release: 1.96.0");
        let toolchain = parse_rustc_vv(&text).expect("parsed identity");
        assert!(!toolchain.is_pinned());
    }

    #[test]
    fn a_missing_identity_line_is_not_parsed() {
        let text = SAMPLE.replace("host: x86_64-pc-windows-gnu\n", "");
        assert_eq!(parse_rustc_vv(&text), None);
    }

    #[test]
    fn a_verbatim_prefix_is_stripped_for_children() {
        let target = plain_path(Path::new(r"\\?\C:\stage\build"));
        assert_eq!(target, PathBuf::from(r"C:\stage\build"));
    }

    #[test]
    fn the_tail_sink_keeps_only_the_last_bytes() {
        let sink = TailSink::new(8);
        sink.push(b"0123456789");
        assert_eq!(sink.snapshot(), b"23456789".to_vec());
        assert!(sink.truncated());
        sink.push(b"ab");
        assert_eq!(sink.snapshot(), b"456789ab".to_vec());
    }

    #[test]
    fn the_head_sink_bounds_and_flags_truncation() {
        let sink = HeadSink::new(4);
        sink.push(b"abc");
        assert_eq!(sink.snapshot(), b"abc".to_vec());
        assert!(!sink.truncated());
        sink.push(b"def");
        assert_eq!(sink.snapshot(), b"abcd".to_vec());
        assert!(sink.truncated());
    }
}
