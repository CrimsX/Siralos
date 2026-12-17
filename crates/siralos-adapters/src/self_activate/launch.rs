//! Image selection for the stable launcher.
//!
//! The launcher never chooses an arbitrary image from `images/`: it validates
//! the journal's recorded `current` image and, only when that image fails
//! validation, the recorded `rollback` image. An image that is present on disk
//! but not named by the journal is never selected. The launcher never mutates
//! state during an ordinary launch.

use std::path::{Path, PathBuf};

use super::effects::{ActivateSeam, FileState};
use super::journal::{
    Journal, MAX_IMAGE_BYTES, MAX_JOURNAL_BYTES, image_path, journal_path,
};
use super::record::is_sha256_hex;

/// The installation state directory or entry key could not be resolved.
pub const SELF_LAUNCH_STATE_UNAVAILABLE: &str =
    "SELF_LAUNCH_STATE_UNAVAILABLE";
/// The installation journal is missing, oversized, or invalid for this entry.
pub const SELF_LAUNCH_JOURNAL_INVALID: &str = "SELF_LAUNCH_JOURNAL_INVALID";
/// Neither the recorded current image nor the recorded rollback image is
/// valid; nothing was spawned.
pub const SELF_LAUNCH_IMAGE_INVALID: &str = "SELF_LAUNCH_IMAGE_INVALID";
/// The explicit launcher `self rollback` found no recorded rollback image.
pub const SELF_LAUNCH_ROLLBACK_MISSING: &str = "SELF_LAUNCH_ROLLBACK_MISSING";
/// The recorded rollback image failed its health check; the journal is
/// unchanged.
pub const SELF_LAUNCH_HEALTH_FAILED: &str = "SELF_LAUNCH_HEALTH_FAILED";
/// The installation journal changed concurrently; nothing was replaced.
pub const SELF_LAUNCH_JOURNAL_CONFLICT: &str = "SELF_LAUNCH_JOURNAL_CONFLICT";
/// The installation journal could not be written; the old journal is intact.
pub const SELF_LAUNCH_JOURNAL_FAILED: &str = "SELF_LAUNCH_JOURNAL_FAILED";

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

/// Select the image the launcher should spawn for one installation key.
///
/// The current image is selected when its file is a regular non-link file of
/// the recorded byte length whose SHA-256 equals the recorded digest. Only
/// when that validation fails is the recorded rollback image validated the
/// same way. Both failing is a typed refusal. The selection is read-only.
///
/// # Errors
///
/// Returns [SELF_LAUNCH_JOURNAL_INVALID] when the journal is missing or
/// invalid for the key, and [SELF_LAUNCH_IMAGE_INVALID] when neither recorded
/// image validates.
pub fn select_image(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
) -> Result<SelectedImage, LaunchRefusal> {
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
    if let Some(selected) =
        validated_image(state_dir, installation_key, seam, &journal.current)
    {
        return Ok(selected);
    }
    if let Some(slot) = &journal.rollback {
        if let Some(selected) =
            validated_image(state_dir, installation_key, seam, slot)
        {
            return Ok(selected);
        }
    }
    Err(refusal(SELF_LAUNCH_IMAGE_INVALID, IMAGE_DETAIL))
}

pub(super) fn validated_image(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
    slot: &super::journal::JournalSlot,
) -> Option<SelectedImage> {
    let path = image_path(state_dir, installation_key, &slot.digest);
    match seam.file_state(&path) {
        Ok(FileState::Regular { bytes }) if bytes == slot.bytes => {}
        Ok(_) | Err(_) => return None,
    }
    match seam.hash_file(&path, MAX_IMAGE_BYTES) {
        Ok(facts)
            if facts.bytes() == slot.bytes
                && facts.digest() == slot.digest =>
        {
            Some(SelectedImage {
                path,
                digest: slot.digest.clone(),
                bytes: slot.bytes,
                version: slot.version.clone(),
                run_id: slot.run_id.clone(),
            })
        }
        _ => None,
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
    match seam.commit_journal(&path, Some(&bytes), &next_bytes) {
        Ok(()) => Ok(selected),
        Err(super::JournalWriteFault::Conflict) => {
            Err(refusal(SELF_LAUNCH_JOURNAL_CONFLICT, JOURNAL_CONFLICT_DETAIL))
        }
        Err(super::JournalWriteFault::Failed) => {
            Err(refusal(SELF_LAUNCH_JOURNAL_FAILED, JOURNAL_FAILED_DETAIL))
        }
    }
}
