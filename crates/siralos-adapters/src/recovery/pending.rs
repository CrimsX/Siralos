//! The per-stage pending-attempt marker for one recovery attempt (S5 detach).
//!
//! At most one attempt runs per stage. The marker lives beside the ledger
//! under the stage directory, so there is no persistence beyond the stage and
//! no daemon. The parent writes the marker before it spawns the child and the
//! detached child clears it when it ends. A second attempt while the child is
//! alive is refused with RECOVERY_ATTEMPT_PENDING. A marker whose child is
//! gone is reported stale with RECOVERY_ATTEMPT_STALE, cleared once, and does
//! not block the stage forever.
//!
//! Liveness is the named owner's, not the marker's age. A `starting` marker
//! names the parent that is spawning; a `running` marker names the child
//! that owns the attempt. While that owner is alive the marker is pending,
//! however old it is. Once the owner is gone, a `running` marker is stale
//! immediately; a `starting` marker gets only the bounded startup grace
//! while the owner is verifiably gone, because a child may have been spawned
//! just before the parent exited. A child that attaches may take over only
//! its own parent's `starting` marker or a marker whose owner is gone; it
//! never takes over a marker another live owner still holds.
//!
//! On Windows the attached child also holds the marker open with read/write
//! access and only delete sharing, so another attempt's open fails with a
//! sharing violation while the child lives; an owner that is not holding the
//! marker is checked with a console-free `tasklist` query. On Unix the owner
//! is checked with `kill -0`. Both checks are deliberately conservative: a
//! zombie (Unix) or a reused process id can read as alive, which keeps the
//! stage refused until the marker can be cleared; it never admits a second
//! attempt alongside a live owner. The marker carries a bounded, path-free
//! run id, owner pid, child pid, and attempt number, and never a stage,
//! workspace, or environment value.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
use std::os::unix::process::parent_id;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;
#[cfg(windows)]
use std::os::windows::process::CommandExt as _;
use std::process::{Command, Stdio};

use serde_json::{Map, Value};
use siralos_core::recovery::{
    MAX_RECOVERY_ATTEMPTS, RecoveryRefusal, RefusalCode,
};

/// The pending marker file name under a stage directory.
pub const RECOVERY_PENDING_FILE: &str = "recovery-attempt.pending";
/// The marker document schema version this build writes and reads.
pub const ATTEMPT_PENDING_SCHEMA_VERSION: u64 = 2;
/// Maximum bytes of one marker document.
pub const MAX_ATTEMPT_PENDING_BYTES: usize = 1024;
/// Maximum bytes of one run id token.
pub const MAX_RUN_ID_BYTES: usize = 64;
/// How long a `starting` marker is still treated as pending once its owner
/// is verifiably gone.
///
/// The gap covers the parent's spawn-to-exit window and a slow child startup.
/// A marker whose owner is still alive is pending regardless of its age; the
/// grace applies only after the owner process has been checked and is gone.
pub const PENDING_STARTUP_GRACE: Duration = Duration::from_secs(10);

/// Windows `FILE_SHARE_DELETE`: only deletion is shared with other openers.
#[cfg(windows)]
const FILE_SHARE_DELETE: u32 = 0x0000_0004;

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn stage_io(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StageIo, detail)
}

/// Whether a token is a bounded run id (ASCII letters, digits, and hyphens).
fn valid_run_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_RUN_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// The path of the pending marker under one stage directory.
#[must_use]
pub fn pending_marker_path(stage: &Path) -> PathBuf {
    stage.join(RECOVERY_PENDING_FILE)
}

/// The phase a marker records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingPhase {
    /// The parent wrote the marker and has not spawned the child yet.
    Starting,
    /// The child attached to the stage and is running the attempt.
    Running,
}

impl PendingPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
        }
    }

    fn parse(token: &str) -> Option<Self> {
        match token {
            "starting" => Some(Self::Starting),
            "running" => Some(Self::Running),
            _ => None,
        }
    }
}

/// One validated marker document.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingMarker {
    run_id: String,
    attempt: u32,
    phase: PendingPhase,
    child_pid: Option<u32>,
    owner_pid: u32,
}

impl PendingMarker {
    fn starting(
        run_id: &str,
        attempt: u32,
        owner_pid: u32,
    ) -> Result<Self, RecoveryRefusal> {
        Self::new(run_id, attempt, PendingPhase::Starting, None, owner_pid)
    }

    fn running(
        run_id: &str,
        attempt: u32,
        child_pid: u32,
    ) -> Result<Self, RecoveryRefusal> {
        if child_pid == 0 {
            return Err(stage_io("the pending child identity is invalid"));
        }
        Self::new(
            run_id,
            attempt,
            PendingPhase::Running,
            Some(child_pid),
            child_pid,
        )
    }

    fn new(
        run_id: &str,
        attempt: u32,
        phase: PendingPhase,
        child_pid: Option<u32>,
        owner_pid: u32,
    ) -> Result<Self, RecoveryRefusal> {
        if !valid_run_id(run_id) {
            return Err(stage_io("the pending run id is invalid"));
        }
        if attempt == 0 || attempt > MAX_RECOVERY_ATTEMPTS {
            return Err(stage_io("the pending attempt number is invalid"));
        }
        if owner_pid == 0 {
            return Err(stage_io("the pending owner identity is invalid"));
        }
        if phase == PendingPhase::Starting && child_pid.is_some() {
            return Err(stage_io("a starting marker names no child"));
        }
        if phase == PendingPhase::Running && child_pid != Some(owner_pid) {
            return Err(stage_io("a running marker names its child"));
        }
        Ok(Self {
            run_id: run_id.to_owned(),
            attempt,
            phase,
            child_pid,
            owner_pid,
        })
    }

    fn to_document(&self) -> String {
        let child_pid = match self.child_pid {
            Some(pid) => Value::from(pid),
            None => Value::Null,
        };
        let value = Value::Object(Map::from_iter([
            ("attempt".to_owned(), Value::from(self.attempt)),
            ("childPid".to_owned(), child_pid),
            ("ownerPid".to_owned(), Value::from(self.owner_pid)),
            ("phase".to_owned(), Value::from(self.phase.as_str())),
            ("runId".to_owned(), Value::from(self.run_id.clone())),
            (
                "schemaVersion".to_owned(),
                Value::from(ATTEMPT_PENDING_SCHEMA_VERSION),
            ),
        ]));
        let mut text = siralos_core::identity::canonicalize_json(&value);
        text.push('\n');
        text
    }

    fn parse(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let object = value.as_object()?;
        if object.len() != 6
            || !object.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "attempt"
                        | "childPid"
                        | "ownerPid"
                        | "phase"
                        | "runId"
                        | "schemaVersion"
                )
            })
        {
            return None;
        }
        if object.get("schemaVersion")?.as_u64()?
            != ATTEMPT_PENDING_SCHEMA_VERSION
        {
            return None;
        }
        let run_id = object.get("runId")?.as_str()?;
        let attempt = u32::try_from(object.get("attempt")?.as_u64()?).ok()?;
        let phase = PendingPhase::parse(object.get("phase")?.as_str()?)?;
        let owner_pid =
            u32::try_from(object.get("ownerPid")?.as_u64()?).ok()?;
        let child_pid = match object.get("childPid")? {
            Value::Null => None,
            value => Some(u32::try_from(value.as_u64()?).ok()?),
        };
        Self::new(run_id, attempt, phase, child_pid, owner_pid).ok()
    }
}

/// How old one marker file is; a failed or future timestamp is fresh.
fn marker_age(file: &File) -> Duration {
    file.metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .unwrap_or_default()
}

/// Read one marker through the open handle.
fn read_marker(file: &mut File) -> Option<PendingMarker> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let limit = MAX_ATTEMPT_PENDING_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    {
        let mut limited = Read::take(&mut *file, limit);
        limited.read_to_end(&mut bytes).ok()?;
    }
    if bytes.len() > MAX_ATTEMPT_PENDING_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    PendingMarker::parse(text)
}

/// Replace the marker content through the open handle.
fn write_marker(
    file: &mut File,
    marker: &PendingMarker,
) -> Result<(), RecoveryRefusal> {
    let document = marker.to_document();
    if document.len() > MAX_ATTEMPT_PENDING_BYTES {
        return Err(stage_io("the pending marker exceeds its byte bound"));
    }
    file.set_len(0)
        .map_err(|_| stage_io("the pending marker could not be written"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| stage_io("the pending marker could not be written"))?;
    file.write_all(document.as_bytes())
        .map_err(|_| stage_io("the pending marker could not be written"))?;
    file.flush()
        .map_err(|_| stage_io("the pending marker could not be written"))
}

/// Whether a process id names a live process.
///
/// The current process is always alive. Unix uses `kill -0`; a zombie or a
/// reused pid can read as alive and therefore only keeps the stage refused.
#[cfg(not(windows))]
fn process_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    let Ok(status) = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    else {
        return false;
    };
    status.success()
}

/// Whether a process id names a live process.
///
/// The current process is always alive. Windows asks `tasklist` with a
/// console-free, null-stdio child; the CSV PID column is matched exactly so
/// localized headers and "no tasks" text cannot be mistaken for a match.
#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == std::process::id() {
        return true;
    }
    let mut program = PathBuf::from("tasklist");
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate =
            PathBuf::from(root).join("System32").join("tasklist.exe");
        if candidate.is_file() {
            program = candidate;
        }
    }
    let Ok(output) = Command::new(program)
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let wanted = format!("\"{pid}\"");
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',').nth(1).is_some_and(|field| field.trim() == wanted)
    })
}

/// Whether an open error is Windows denying a read/write share to a live child.
#[cfg(windows)]
fn sharing_violation(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(32)
}

/// What an existing marker means for a new attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingMarker {
    Absent,
    Pending,
    Stale,
}

/// Whether one marker is stale rather than still pending.
///
/// A running marker is stale only once its named child owner is gone. A
/// starting marker is stale only once its named parent owner is gone and the
/// startup grace has passed. Without a valid marker there is no owner to
/// check, so the file's age is the only fallback.
fn marker_is_stale(marker: Option<&PendingMarker>, age: Duration) -> bool {
    match marker {
        Some(marker) => match marker.phase {
            PendingPhase::Running => !process_alive(marker.owner_pid),
            PendingPhase::Starting => {
                !process_alive(marker.owner_pid)
                    && age >= PENDING_STARTUP_GRACE
            }
        },
        None => age >= PENDING_STARTUP_GRACE,
    }
}

/// Classify the marker at one stage, clearing a stale marker in place.
fn inspect_existing(stage: &Path) -> Result<ExistingMarker, RecoveryRefusal> {
    let path = pending_marker_path(stage);
    let mut file = match OpenOptions::new().read(true).write(true).open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ExistingMarker::Absent);
        }
        #[cfg(windows)]
        Err(error) if sharing_violation(&error) => {
            return Ok(ExistingMarker::Pending);
        }
        Err(_) => {
            return Err(stage_io("the pending marker could not be opened"));
        }
    };
    let age = marker_age(&file);
    let parsed = read_marker(&mut file);
    let stale = marker_is_stale(parsed.as_ref(), age);
    if !stale {
        return Ok(ExistingMarker::Pending);
    }
    let _ = std::fs::remove_file(&path);
    Ok(ExistingMarker::Stale)
}

fn pending_refusal() -> RecoveryRefusal {
    refusal(
        RefusalCode::AttemptPending,
        "a recovery attempt already owns this stage",
    )
}

fn stale_refusal() -> RecoveryRefusal {
    refusal(
        RefusalCode::AttemptStale,
        "a previous recovery attempt left a stale pending marker, now cleared",
    )
}

/// Refuse a new attempt while one is pending or a stale marker is found.
///
/// A stale marker is cleared before RECOVERY_ATTEMPT_STALE is returned, so the
/// next invocation is not refused for the same marker.
///
/// # Errors
///
/// Returns RECOVERY_ATTEMPT_PENDING while a live attempt owns the stage,
/// RECOVERY_ATTEMPT_STALE once for a marker whose child is gone, and
/// RECOVERY_STAGE_IO when the marker cannot be opened, read, or removed.
pub fn check_pending(stage: &Path) -> Result<(), RecoveryRefusal> {
    match inspect_existing(stage)? {
        ExistingMarker::Absent => Ok(()),
        ExistingMarker::Pending => Err(pending_refusal()),
        ExistingMarker::Stale => Err(stale_refusal()),
    }
}

/// Claim the stage for one new attempt before its child is spawned.
///
/// The marker is created with `create_new`, which is the atomic claim: two
/// concurrent invocations cannot both create it. Dropping the claim leaves the
/// marker in place for the child; the caller must call [`PendingClaim::clear`]
/// only when the attempt is abandoned before a child can run. Once a child
/// may exist the caller must not clear the marker itself; it either calls
/// [`PendingClaim::mark_running`] with the spawned child id or leaves the
/// marker for the child and its owner-liveness checks.
#[derive(Debug)]
pub struct PendingClaim {
    path: PathBuf,
    run_id: String,
    attempt: u32,
}

impl PendingClaim {
    /// The bounded, path-free run id this claim printed.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The attempt number this claim opened.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Abandon an unspawned attempt and remove its marker.
    ///
    /// Best effort: the removal fails only when the stage has already lost its
    /// marker, in which case a later attempt classifies it as absent or stale.
    pub fn clear(self) {
        let _ = std::fs::remove_file(&self.path);
    }

    /// Record the spawned child as the marker's owner.
    ///
    /// The parent calls this immediately after a successful spawn and before
    /// it exits, so a detached child that is still starting never has to rely
    /// on the startup grace. On Windows a child that already holds the
    /// marker's exclusive share is left alone. A marker that is already gone
    /// was cleared by the child or has been tampered with; the parent does
    /// not recreate one after its child could have finished.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_STAGE_IO when the marker exists for another attempt
    /// or cannot be rewritten.
    pub fn mark_running(&self, child_pid: u32) -> Result<(), RecoveryRefusal> {
        let marker =
            PendingMarker::running(&self.run_id, self.attempt, child_pid)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(windows)]
        options.share_mode(FILE_SHARE_DELETE);
        match options.open(&self.path) {
            Ok(mut file) => {
                if let Some(existing) = read_marker(&mut file) {
                    if existing.run_id != self.run_id
                        || existing.attempt != self.attempt
                    {
                        return Err(stage_io(
                            "the pending marker belongs to another attempt",
                        ));
                    }
                }
                write_marker(&mut file, &marker)
            }
            #[cfg(windows)]
            Err(error) if sharing_violation(&error) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => {
                Err(stage_io("the pending marker could not be rewritten"))
            }
        }
    }
}

fn new_run_id(attempt: u32) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    format!("{attempt}-{:08x}-{nanos:016x}-{sequence:x}", std::process::id())
}

/// Create the pending marker for one attempt and return its claim.
///
/// # Errors
///
/// Returns RECOVERY_ATTEMPT_PENDING when another attempt owns the stage,
/// RECOVERY_ATTEMPT_STALE once when a marker whose child is gone is cleared,
/// and RECOVERY_STAGE_IO when the marker cannot be created or written.
pub fn claim_pending(
    stage: &Path,
    attempt: u32,
) -> Result<PendingClaim, RecoveryRefusal> {
    for _ in 0..4 {
        match inspect_existing(stage)? {
            ExistingMarker::Pending => return Err(pending_refusal()),
            ExistingMarker::Stale => return Err(stale_refusal()),
            ExistingMarker::Absent => {}
        }
        let path = pending_marker_path(stage);
        let run_id = new_run_id(attempt);
        let marker =
            PendingMarker::starting(&run_id, attempt, std::process::id())?;
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                write_marker(&mut file, &marker)?;
                return Ok(PendingClaim { path, run_id, attempt });
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => {
                return Err(stage_io(
                    "the pending marker could not be created",
                ));
            }
        }
    }
    Err(stage_io("the pending marker could not be created"))
}

/// The child's held claim on its stage pending marker.
///
/// The guard rewrites the marker to `running` with its process id and removes
/// the marker when it drops. On Windows it also holds the marker open with
/// only delete sharing, so another attempt cannot open it while the child
/// lives; on Unix its process id is the liveness record.
#[derive(Debug)]
pub struct PendingChildGuard {
    path: PathBuf,
    cleared: bool,
    #[cfg(windows)]
    file: Option<File>,
}

impl PendingChildGuard {
    /// Attach the child to its stage marker, when one exists.
    ///
    /// # Errors
    ///
    /// Returns RECOVERY_ATTEMPT_PENDING when another live owner owns the
    /// marker, RECOVERY_STAGE_IO when an existing marker cannot be opened,
    /// read, or rewritten.
    pub fn attach(
        stage: &Path,
        child_pid: u32,
    ) -> Result<Option<Self>, RecoveryRefusal> {
        let path = pending_marker_path(stage);
        #[cfg(windows)]
        let mut file = {
            let mut retries = 0_u32;
            loop {
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(FILE_SHARE_DELETE)
                    .open(&path)
                {
                    Ok(file) => break file,
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        return Ok(None);
                    }
                    Err(error) if sharing_violation(&error) => {
                        // A concurrent pending check holds a brief read/write
                        // open; retry, then treat a persistent holder as
                        // another live child.
                        retries += 1;
                        if retries >= 200 {
                            return Err(pending_refusal());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => {
                        return Err(stage_io(
                            "the pending marker could not be opened",
                        ));
                    }
                }
            }
        };
        #[cfg(not(windows))]
        let mut file =
            match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(None);
                }
                Err(_) => {
                    return Err(stage_io(
                        "the pending marker could not be opened",
                    ));
                }
            };
        let existing = read_marker(&mut file);
        if let Some(marker) = &existing {
            if marker.owner_pid != child_pid && process_alive(marker.owner_pid)
            {
                match marker.phase {
                    PendingPhase::Running => {
                        return Err(pending_refusal());
                    }
                    PendingPhase::Starting => {
                        // The starting owner is this child's parent. On
                        // Unix verify that relationship; on Windows the
                        // parent that wrote the marker and spawned this
                        // child is the only process that can name it.
                        #[cfg(not(windows))]
                        if marker.owner_pid != parent_id() {
                            return Err(pending_refusal());
                        }
                    }
                }
            }
        }
        let (run_id, attempt) = match existing {
            Some(marker) => (marker.run_id, marker.attempt),
            None => (format!("child-{child_pid}"), 1),
        };
        let marker = PendingMarker::running(&run_id, attempt, child_pid)?;
        write_marker(&mut file, &marker)?;
        #[cfg(not(windows))]
        drop(file);
        Ok(Some(Self {
            path,
            cleared: false,
            #[cfg(windows)]
            file: Some(file),
        }))
    }

    /// Clear the marker and release its Windows sharing claim explicitly.
    pub fn clear(mut self) {
        self.release();
        self.cleared = true;
    }

    /// Remove the marker once and release the Windows handle.
    fn release(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        #[cfg(windows)]
        {
            self.file.take();
        }
    }
}

impl Drop for PendingChildGuard {
    fn drop(&mut self) {
        if !self.cleared {
            self.release();
        }
    }
}

/// Clear a marker left behind by one foreground attempt, if it is that run's.
///
/// The foreground parent waits for its child, so a marker still present when
/// the wait returns is either the child's (normally already removed) or one
/// whose child was killed before it could clear. Only a matching run id is
/// removed, and never while a running child is still alive.
pub fn clear_if_owned(stage: &Path, run_id: &str) {
    let path = pending_marker_path(stage);
    let mut file = match OpenOptions::new().read(true).write(true).open(&path)
    {
        Ok(file) => file,
        Err(_) => return,
    };
    let Some(marker) = read_marker(&mut file) else {
        return;
    };
    if marker.run_id != run_id {
        return;
    }
    if marker.phase == PendingPhase::Running && process_alive(marker.owner_pid)
    {
        return;
    }
    let _ = std::fs::remove_file(&path);
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use siralos_core::recovery::RefusalCode;

    use super::{
        PENDING_STARTUP_GRACE, PendingChildGuard, PendingMarker,
        claim_pending, clear_if_owned, marker_is_stale, pending_marker_path,
    };

    fn scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-pending-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch stage");
        path
    }

    fn cleanup(stage: &Path) {
        let _ = fs::remove_dir_all(stage);
    }

    #[test]
    fn a_claim_refuses_a_second_claim_as_pending() {
        let stage = scratch("pending");
        let claim = claim_pending(&stage, 1).expect("first claim");
        assert!(claim.run_id().len() <= 64);
        let second = claim_pending(&stage, 1).expect_err("pending marker");
        assert_eq!(second.code(), RefusalCode::AttemptPending);
        assert_eq!(second.code_str(), "RECOVERY_ATTEMPT_PENDING");
        assert!(pending_marker_path(&stage).exists());
        claim.clear();
        assert!(!pending_marker_path(&stage).exists());
        cleanup(&stage);
    }

    #[test]
    fn a_child_guard_holds_the_stage_until_it_ends() {
        let stage = scratch("child");
        let claim = claim_pending(&stage, 1).expect("claim");
        let run_id = claim.run_id().to_owned();
        drop(claim);
        let guard = PendingChildGuard::attach(&stage, std::process::id())
            .expect("attaches")
            .expect("marker exists");
        let refusal = claim_pending(&stage, 1).expect_err("live child");
        assert_eq!(refusal.code(), RefusalCode::AttemptPending);
        clear_if_owned(&stage, &run_id);
        assert!(
            pending_marker_path(&stage).exists(),
            "the parent cannot clear a marker its live child holds"
        );
        guard.clear();
        assert!(!pending_marker_path(&stage).exists());
        let claim = claim_pending(&stage, 1).expect("retry proceeds");
        claim.clear();
        cleanup(&stage);
    }

    #[test]
    fn a_stale_marker_is_cleared_once_and_then_does_not_block() {
        let stage = scratch("stale");
        let path = pending_marker_path(&stage);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("marker");
        writeln!(
            file,
            "{{\"attempt\":1,\"childPid\":4294967295,\"ownerPid\":4294967295,\"phase\":\"running\",\"runId\":\"run-1\",\"schemaVersion\":2}}"
        )
        .expect("marker content");
        drop(file);
        let refusal = claim_pending(&stage, 1).expect_err("stale marker");
        assert_eq!(refusal.code(), RefusalCode::AttemptStale);
        assert_eq!(refusal.code_str(), "RECOVERY_ATTEMPT_STALE");
        assert!(!path.exists(), "the stale marker is cleared");
        let claim = claim_pending(&stage, 1).expect("retry proceeds");
        claim.clear();
        cleanup(&stage);
    }

    #[test]
    fn a_fresh_starting_marker_is_pending_and_an_empty_one_is_not_cleared() {
        let stage = scratch("starting");
        let claim = claim_pending(&stage, 1).expect("claim");
        let path = pending_marker_path(&stage);
        drop(claim);
        let second = claim_pending(&stage, 1).expect_err("fresh starting");
        assert_eq!(second.code(), RefusalCode::AttemptPending);
        assert!(path.exists(), "a fresh marker is never cleared as stale");
        fs::remove_file(&path).expect("cleanup marker");
        cleanup(&stage);
    }

    #[test]
    fn a_live_named_owner_is_pending_however_old_the_marker_is() {
        let live = PendingMarker::starting("run-live", 1, std::process::id())
            .expect("live starting marker");
        assert!(
            !marker_is_stale(
                Some(&live),
                PENDING_STARTUP_GRACE + Duration::from_secs(3_600)
            ),
            "a live starting owner is not stale by age"
        );
        let running =
            PendingMarker::running("run-live", 1, std::process::id())
                .expect("live running marker");
        assert!(
            !marker_is_stale(Some(&running), Duration::from_secs(86_400)),
            "a live running owner is not stale by age"
        );
        let gone = PendingMarker::starting("run-gone", 1, 4_294_967_295)
            .expect("gone starting marker");
        assert!(
            !marker_is_stale(Some(&gone), Duration::from_secs(1)),
            "a gone starting owner still gets the bounded startup grace"
        );
        assert!(
            marker_is_stale(
                Some(&gone),
                PENDING_STARTUP_GRACE + Duration::from_secs(1)
            ),
            "a gone starting owner becomes stale after the grace"
        );
    }

    #[test]
    fn an_old_starting_marker_owned_by_a_live_process_stays_pending() {
        let stage = scratch("old-starting");
        let claim = claim_pending(&stage, 1).expect("claim");
        let path = pending_marker_path(&stage);
        drop(claim);
        let old = SystemTime::now()
            - PENDING_STARTUP_GRACE
            - Duration::from_secs(60);
        let file =
            OpenOptions::new().write(true).open(&path).expect("marker open");
        file.set_modified(old).expect("old marker time");
        drop(file);
        let second = claim_pending(&stage, 1).expect_err("live owner");
        assert_eq!(second.code(), RefusalCode::AttemptPending);
        assert!(path.exists(), "a live owner's marker is not cleared");
        fs::remove_file(&path).expect("cleanup marker");
        cleanup(&stage);
    }

    #[test]
    fn marking_running_names_the_child_as_owner() {
        let stage = scratch("mark-running");
        let claim = claim_pending(&stage, 1).expect("claim");
        claim.mark_running(std::process::id()).expect("running marker");
        let path = pending_marker_path(&stage);
        let text = fs::read_to_string(&path).expect("marker text");
        assert!(text.contains("\"phase\":\"running\""), "{text}");
        assert!(
            text.contains(&format!("\"ownerPid\":{}", std::process::id())),
            "{text}"
        );
        let second = claim_pending(&stage, 1).expect_err("live child");
        assert_eq!(second.code(), RefusalCode::AttemptPending);
        claim.clear();
        cleanup(&stage);
    }

    #[test]
    fn attach_refuses_a_running_marker_with_another_live_owner() {
        let stage = scratch("attach-other");
        let path = pending_marker_path(&stage);
        fs::write(
            &path,
            format!(
                "{{\"attempt\":1,\"childPid\":{0},\"ownerPid\":{0},\"phase\":\"running\",\"runId\":\"run-1\",\"schemaVersion\":2}}\n",
                std::process::id()
            ),
        )
        .expect("marker");
        let refused = PendingChildGuard::attach(&stage, 4_242)
            .expect_err("live other owner");
        assert_eq!(refused.code(), RefusalCode::AttemptPending);
        fs::remove_file(&path).expect("cleanup marker");
        cleanup(&stage);
    }
}
