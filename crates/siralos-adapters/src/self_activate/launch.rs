//! Image validation, selection, and automatic rollback for the stable launcher.
//!
//! The launcher never chooses an arbitrary image from `images/`: it validates
//! the journal's recorded `current` image and records the observed generation
//! and slot identity. When that image fails launcher validation, or the OS
//! cannot spawn or exec the validated image, the launcher triggers one bounded
//! automatic rollback: it re-reads the journal, proceeds only while the failed
//! image is still the recorded `current` at the same generation, validates and
//! health-checks the recorded `rollback` image at its content-addressed path,
//! commits generation + 1 with `current = rollback` and `rollback = null`
//! through one journal compare-and-swap, and spawns the restored image. A
//! non-zero child exit never triggers rollback, and there is no launch-time
//! health probe or startup-readiness handshake.
//!
//! When another activation or rollback already changed the journal, the
//! launcher does not undo it: it selects and launches the new state once or
//! refuses path-free. A lost commit race is a typed conflict refusal and is
//! not retried against the changed journal. The rollback slot is consumed, so
//! there is no loop: if the restored image fails validation, health, or spawn,
//! the launcher stops with a typed path-free refusal. The explicit `self
//! rollback` command line uses the same rollback operation without an expected
//! failed current.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::effects::{ActivateSeam, FileState, JournalWriteFault};
use super::journal::{
    Journal, JournalSlot, MAX_IMAGE_BYTES, MAX_JOURNAL_BYTES, image_path,
    journal_path,
};
use super::record::is_sha256_hex;

/// The installation state directory or entry key could not be resolved.
pub const SELF_LAUNCH_STATE_UNAVAILABLE: &str =
    "SELF_LAUNCH_STATE_UNAVAILABLE";
/// The installation journal is missing, oversized, or invalid for this entry.
pub const SELF_LAUNCH_JOURNAL_INVALID: &str = "SELF_LAUNCH_JOURNAL_INVALID";
/// The recorded rollback image (or, after a concurrent change, the new
/// current image) failed validation; no rollback was committed and nothing was
/// spawned.
pub const SELF_LAUNCH_IMAGE_INVALID: &str = "SELF_LAUNCH_IMAGE_INVALID";
/// No recorded rollback image exists in the installation journal.
pub const SELF_LAUNCH_ROLLBACK_MISSING: &str = "SELF_LAUNCH_ROLLBACK_MISSING";
/// The recorded rollback image failed its health or version check; the journal
/// is unchanged and nothing was spawned.
pub const SELF_LAUNCH_HEALTH_FAILED: &str = "SELF_LAUNCH_HEALTH_FAILED";
/// The installation journal changed concurrently; nothing was replaced.
pub const SELF_LAUNCH_JOURNAL_CONFLICT: &str = "SELF_LAUNCH_JOURNAL_CONFLICT";
/// The installation journal could not be written; the old journal is intact.
pub const SELF_LAUNCH_JOURNAL_FAILED: &str = "SELF_LAUNCH_JOURNAL_FAILED";
/// The selected image (or the restored image after an automatic rollback
/// commit) could not be started at all.
pub const SELF_LAUNCH_SPAWN_FAILED: &str = "SELF_LAUNCH_SPAWN_FAILED";

const JOURNAL_DETAIL: &str =
    "the installation journal is missing or invalid for this entry";
const IMAGE_DETAIL: &str =
    "no image recorded by the installation journal is valid";
const ROLLBACK_MISSING_DETAIL: &str =
    "no rollback image is recorded in the installation journal";
const ROLLBACK_IMAGE_DETAIL: &str =
    "the recorded rollback image is missing or does not match its digest";
const HEALTH_DETAIL: &str =
    "the recorded rollback image failed its health check";
const HEALTH_WORKSPACE_DETAIL: &str =
    "the rollback health workspace could not be prepared";
const JOURNAL_CONFLICT_DETAIL: &str =
    "the installation journal changed concurrently";
const JOURNAL_FAILED_DETAIL: &str =
    "the installation journal could not be written";
const SPAWN_DETAIL: &str = "the selected image could not be started";
const ROLLBACK_SPAWN_DETAIL: &str = "the restored image could not be started";

/// One selected image and the journal slot that named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedImage {
    path: PathBuf,
    digest: String,
    bytes: u64,
    version: String,
    run_id: String,
}

impl SelectedImage {
    /// The validated content-addressed image path to spawn.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The lowercase hexadecimal SHA-256 of the selected image.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The exact byte length of the selected image.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The version the journal recorded for the selected image.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The build run that produced the selected image.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }
}

/// Why one attempt to start a validated image failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnFailure {
    /// The failure may clear on one immediate retry.
    Transient,
    /// The failure is permanent for this image attempt.
    Permanent,
}

/// The result of one attempt to start a validated image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnOutcome {
    /// The image process ran and exited with this status code.
    Exited(i32),
    /// The image process could not be started at all.
    Failed(SpawnFailure),
}

/// The process seam the launcher uses to start one validated image.
///
/// The production seam forwards the original arguments, environment, stdio,
/// and working directory. On Unix the normal success path replaces the launcher
/// process with `exec`, so [LaunchProcess::start] returns only when the child
/// exited (on non-Unix) or the spawn or exec failed.
pub trait LaunchProcess {
    /// Attempt to start `image` with the forwarded arguments.
    fn start(&self, image: &Path, args: &[OsString]) -> SpawnOutcome;
}

/// What one ordinary launch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// A selected image ran and exited with this status code.
    Exited {
        /// The propagated exit status code.
        code: i32,
        /// Whether an automatic rollback had committed before the launch.
        rolled_back: bool,
    },
    /// The launch was refused path-free and no further image was spawned.
    Refused {
        /// The typed path-free refusal.
        refusal: LaunchRefusal,
        /// Whether an automatic rollback had committed before the refusal.
        rolled_back: bool,
    },
}

/// One path-free launch refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchRefusal {
    code: &'static str,
    detail: &'static str,
}

impl LaunchRefusal {
    /// The typed failure code (never a path or a message).
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The fixed, path-free detail phrase.
    #[must_use]
    pub fn detail(&self) -> &'static str {
        self.detail
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!("siralos: launch failed: {} ({})", self.code, self.detail)
    }
}

fn refusal(code: &'static str, detail: &'static str) -> LaunchRefusal {
    LaunchRefusal { code, detail }
}

/// The generation and slot identity of the image that failed to launch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailedCurrent {
    generation: u64,
    slot: JournalSlot,
}

enum ImageCheck {
    Valid,
    Invalid,
    Transient,
}

/// One observed journal and the exact bytes that were parsed.
struct LoadedJournal {
    bytes: Vec<u8>,
    journal: Journal,
}

fn load_journal(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
) -> Result<LoadedJournal, LaunchRefusal> {
    if !is_sha256_hex(installation_key) {
        return Err(refusal(SELF_LAUNCH_JOURNAL_INVALID, JOURNAL_DETAIL));
    }
    let path = journal_path(state_dir, installation_key);
    let bytes = match seam.read_bounded(&path, MAX_JOURNAL_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) | Err(_) => {
            return Err(refusal(SELF_LAUNCH_JOURNAL_INVALID, JOURNAL_DETAIL));
        }
    };
    let Some(journal) = Journal::decode(&bytes, installation_key) else {
        return Err(refusal(SELF_LAUNCH_JOURNAL_INVALID, JOURNAL_DETAIL));
    };
    Ok(LoadedJournal { bytes, journal })
}

fn check_image_once(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
    slot: &JournalSlot,
) -> ImageCheck {
    let path = image_path(state_dir, installation_key, &slot.digest);
    match seam.file_state(&path) {
        Ok(FileState::Regular { bytes }) if bytes == slot.bytes => {}
        Ok(_) => return ImageCheck::Invalid,
        Err(fault) if fault.is_transient() => return ImageCheck::Transient,
        Err(_) => return ImageCheck::Invalid,
    }
    match seam.hash_file(&path, MAX_IMAGE_BYTES) {
        Ok(facts)
            if facts.bytes() == slot.bytes
                && facts.digest() == slot.digest =>
        {
            ImageCheck::Valid
        }
        Ok(_) => ImageCheck::Invalid,
        Err(fault) if fault.is_transient() => ImageCheck::Transient,
        Err(_) => ImageCheck::Invalid,
    }
}

fn selected_image(path: PathBuf, slot: &JournalSlot) -> SelectedImage {
    SelectedImage {
        path,
        digest: slot.digest.clone(),
        bytes: slot.bytes,
        version: slot.version.clone(),
        run_id: slot.run_id.clone(),
    }
}

/// Validate one recorded image slot, retrying one transient read/open error
/// once. A missing or non-regular image, a wrong byte length, or a digest
/// mismatch is invalid immediately and is never retried.
pub(super) fn validated_image(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
    slot: &JournalSlot,
) -> Option<SelectedImage> {
    let check = match check_image_once(state_dir, installation_key, seam, slot)
    {
        ImageCheck::Valid => true,
        ImageCheck::Invalid => false,
        ImageCheck::Transient => matches!(
            check_image_once(state_dir, installation_key, seam, slot),
            ImageCheck::Valid
        ),
    };
    if !check {
        return None;
    }
    Some(selected_image(
        image_path(state_dir, installation_key, &slot.digest),
        slot,
    ))
}

enum RollbackOutcome {
    Restored(SelectedImage),
    Superseded(Journal),
}

/// The one shared rollback operation: the explicit `self rollback` command
/// line passes no expected failed current, while automatic launcher rollback
/// passes the observed failed current.
fn rollback_expecting(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
    expected_failed_current: Option<&FailedCurrent>,
) -> Result<RollbackOutcome, LaunchRefusal> {
    let LoadedJournal { bytes, journal } =
        load_journal(state_dir, installation_key, seam)?;
    if let Some(expected) = expected_failed_current {
        if journal.generation != expected.generation
            || journal.current != expected.slot
        {
            return Ok(RollbackOutcome::Superseded(journal));
        }
    }
    let Some(rollback) = journal.rollback.clone() else {
        return Err(refusal(
            SELF_LAUNCH_ROLLBACK_MISSING,
            ROLLBACK_MISSING_DETAIL,
        ));
    };
    let Some(next_generation) = journal.generation.checked_add(1) else {
        return Err(refusal(SELF_LAUNCH_JOURNAL_INVALID, JOURNAL_DETAIL));
    };
    let Some(selected) =
        validated_image(state_dir, installation_key, seam, &rollback)
    else {
        return Err(refusal(SELF_LAUNCH_IMAGE_INVALID, ROLLBACK_IMAGE_DETAIL));
    };
    let run_id = super::generate_run_id();
    let health = match super::prepare_health(state_dir, &run_id, seam) {
        Ok(health) => health,
        Err(()) => {
            return Err(refusal(
                SELF_LAUNCH_HEALTH_FAILED,
                HEALTH_WORKSPACE_DETAIL,
            ));
        }
    };
    match seam.health(&selected.path, &health.workspace, &health.home) {
        Ok(report) if report.version == rollback.version => {}
        Ok(_) | Err(_) => {
            return Err(refusal(SELF_LAUNCH_HEALTH_FAILED, HEALTH_DETAIL));
        }
    }
    let next = Journal {
        installation_key: installation_key.to_owned(),
        generation: next_generation,
        current: rollback,
        rollback: None,
    };
    let Some(next_bytes) = next.encode() else {
        return Err(refusal(
            SELF_LAUNCH_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        ));
    };
    let path = journal_path(state_dir, installation_key);
    match seam.commit_journal(&path, Some(&bytes), &next_bytes) {
        Ok(()) => Ok(RollbackOutcome::Restored(selected)),
        Err(JournalWriteFault::Conflict) => {
            Err(refusal(SELF_LAUNCH_JOURNAL_CONFLICT, JOURNAL_CONFLICT_DETAIL))
        }
        Err(JournalWriteFault::Failed) => {
            Err(refusal(SELF_LAUNCH_JOURNAL_FAILED, JOURNAL_FAILED_DETAIL))
        }
    }
}

/// Commit the journal back to its recorded rollback image on the launcher's
/// explicit `self rollback` command line.
///
/// The current image does not need to exist or validate: only the recorded
/// rollback image is verified, health-checked at its content-addressed path
/// with its own isolated workspace and home, and then committed as current
/// with `rollback` cleared. A conflict with another journal writer is a typed
/// refusal and leaves the journal unchanged.
///
/// # Errors
///
/// Returns [SELF_LAUNCH_JOURNAL_INVALID] when the journal is missing or
/// invalid, [SELF_LAUNCH_ROLLBACK_MISSING] when no rollback is recorded,
/// [SELF_LAUNCH_IMAGE_INVALID] when the recorded rollback image does not
/// validate, [SELF_LAUNCH_HEALTH_FAILED] when its health check fails,
/// [SELF_LAUNCH_JOURNAL_CONFLICT] when the journal changed concurrently, and
/// [SELF_LAUNCH_JOURNAL_FAILED] when the journal could not be written.
pub fn recover_rollback(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
) -> Result<SelectedImage, LaunchRefusal> {
    match rollback_expecting(state_dir, installation_key, seam, None)? {
        RollbackOutcome::Restored(selected) => Ok(selected),
        RollbackOutcome::Superseded(_) => {
            Err(refusal(SELF_LAUNCH_JOURNAL_CONFLICT, JOURNAL_CONFLICT_DETAIL))
        }
    }
}

/// Run one ordinary launch: validate the current image, start it, and
/// automatically roll back when the current image cannot be launched at all.
///
/// The one immediate transient-spawn retry applies to the validated current
/// image. A non-zero child exit is propagated and never rolls back. On a
/// validation or spawn failure the shared rollback operation re-reads the
/// journal and refuses to undo a newer concurrent state. A successful automatic
/// rollback writes its path-free notice to `stderr` before the restored image
/// is started; nothing is ever written to stdout here.
pub fn run_launch(
    state_dir: &Path,
    installation_key: &str,
    args: &[OsString],
    seam: &dyn ActivateSeam,
    process: &dyn LaunchProcess,
    stderr: &mut dyn Write,
) -> LaunchOutcome {
    let LoadedJournal { journal, .. } =
        match load_journal(state_dir, installation_key, seam) {
            Ok(loaded) => loaded,
            Err(refusal) => {
                return LaunchOutcome::Refused { refusal, rolled_back: false };
            }
        };
    let failed_current = FailedCurrent {
        generation: journal.generation,
        slot: journal.current.clone(),
    };
    let Some(selected) =
        validated_image(state_dir, installation_key, seam, &journal.current)
    else {
        return automatic_rollback(
            state_dir,
            installation_key,
            args,
            seam,
            process,
            stderr,
            &failed_current,
        );
    };
    match spawn_current(process, selected.path(), args) {
        SpawnOutcome::Exited(code) => {
            LaunchOutcome::Exited { code, rolled_back: false }
        }
        SpawnOutcome::Failed(_) => automatic_rollback(
            state_dir,
            installation_key,
            args,
            seam,
            process,
            stderr,
            &failed_current,
        ),
    }
}

/// One attempt to start the validated current image, with one immediate retry
/// only for a transient spawn failure.
fn spawn_current(
    process: &dyn LaunchProcess,
    image: &Path,
    args: &[OsString],
) -> SpawnOutcome {
    match process.start(image, args) {
        SpawnOutcome::Failed(SpawnFailure::Transient) => {
            process.start(image, args)
        }
        outcome => outcome,
    }
}

#[allow(clippy::too_many_arguments)]
fn automatic_rollback(
    state_dir: &Path,
    installation_key: &str,
    args: &[OsString],
    seam: &dyn ActivateSeam,
    process: &dyn LaunchProcess,
    stderr: &mut dyn Write,
    failed_current: &FailedCurrent,
) -> LaunchOutcome {
    match rollback_expecting(
        state_dir,
        installation_key,
        seam,
        Some(failed_current),
    ) {
        Ok(RollbackOutcome::Restored(selected)) => {
            let _ = writeln!(
                stderr,
                "siralos: automatic rollback: restored version {} (sha256 {}) because the current image could not be started",
                selected.version(),
                selected.digest()
            );
            match process.start(selected.path(), args) {
                SpawnOutcome::Exited(code) => {
                    LaunchOutcome::Exited { code, rolled_back: true }
                }
                SpawnOutcome::Failed(_) => LaunchOutcome::Refused {
                    refusal: refusal(
                        SELF_LAUNCH_SPAWN_FAILED,
                        ROLLBACK_SPAWN_DETAIL,
                    ),
                    rolled_back: true,
                },
            }
        }
        Ok(RollbackOutcome::Superseded(journal)) => {
            let Some(selected) = validated_image(
                state_dir,
                installation_key,
                seam,
                &journal.current,
            ) else {
                return LaunchOutcome::Refused {
                    refusal: refusal(SELF_LAUNCH_IMAGE_INVALID, IMAGE_DETAIL),
                    rolled_back: false,
                };
            };
            match process.start(selected.path(), args) {
                SpawnOutcome::Exited(code) => {
                    LaunchOutcome::Exited { code, rolled_back: false }
                }
                SpawnOutcome::Failed(_) => LaunchOutcome::Refused {
                    refusal: refusal(SELF_LAUNCH_SPAWN_FAILED, SPAWN_DETAIL),
                    rolled_back: false,
                },
            }
        }
        Err(refusal) => LaunchOutcome::Refused { refusal, rolled_back: false },
    }
}
