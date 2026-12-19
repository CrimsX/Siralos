//! The activation half of the self-update loop: `self activate` and `self rollback`.
//!
//! `siralos self activate [--stage DIR] [--installation PATH]` takes one
//! successful self-build stage, re-hashes its candidate, and health-checks the
//! candidate (`--version`, `--help`, and one headless turn against a temporary
//! workspace under the trusted state directory) before any rename. It then
//! copies the candidate beside the installed executable under a unique staged
//! name, writes the bounded installation record, renames the installed image
//! aside to a run-tied rollback name, renames the staged candidate into place,
//! and health-checks the installed path. When that check fails the candidate is
//! moved aside to a failed name and the displaced image is renamed back; the
//! typed failure says the previous installation is back. When it passes the
//! record is updated and both digests are reported.
//!
//! `siralos self rollback [--installation PATH]` reads the record, verifies the
//! recorded rollback image against its digest, moves the current image aside to
//! a failed name (kept for inspection), restores the rollback image, and
//! health-checks the installed path. It refuses with a typed code when no
//! rollback image exists; a rollback image that fails its health check is moved
//! aside and the current installation is restored when one existed.
//!
//! # Swap discipline (measured on Windows)
//!
//! A rename-over of the running executable fails with access denied
//! (`PermissionDenied`, OS error 5), while renaming the running image aside
//! succeeds, a new file can then be created at the old path, and the running
//! image cannot be deleted (nor can its renamed-aside name) until the process
//! exits. Renaming the running image back into place also succeeds. The swap
//! therefore never renames over a file: it stages beside the installation, moves
//! the installed image aside to a rollback name tied to the run, then renames the
//! staged candidate into the now-absent path. Every move refuses an existing
//! destination atomically (the audited no-replace native rename on Windows; an
//! exclusive hard link followed by source unlink on Unix), so a newer object is
//! never overwritten.
//!
//! # Crash window (not automatically recovered)
//!
//! The installation record is written before the first rename and updated after
//! the health check. There is no journal beyond that record. A process killed
//! between the two renames, or after the second rename but before the health
//! check and update, leaves a `pending` record and the two images where the
//! kill left them; the next command does not recover that state automatically.
//! The record lets an operator inspect what was in flight, and `self rollback`
//! can restore a recorded rollback image explicitly, but no automatic recovery
//! is claimed.
//!
//! # Cleanup
//!
//! Cleanup of older rollback images is not performed at all: this module has no
//! cleanup delete path for an image. Older rollback images, failed images, and a
//! staged candidate left by a failed activation all stay under their unique
//! run-tied names for inspection. The running image is therefore never deleted
//! while it runs on Windows (the Unix move's source unlink is part of the move
//! primitive), and no later activation removes an image it did not just create.
//!
//! # State
//!
//! The bounded record lives under the trusted state directory at
//! `<state>/self/installation-<installation-key>.json`, one record per
//! installation (never beside the executable, which may be read-only). The key
//! is the SHA-256 of the canonical installation path, so two installations with
//! the same file name do not share state. The record is written atomically
//! before the first rename and updated after the health check; an update that
//! cannot be written is reported as a typed failure, not discarded. The external
//! effects are behind [ActivateSeam] so the failure paths are exercised
//! hermetically; [HostSeam] is the production seam.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use siralos_core::version::Version;

use crate::self_build::{
    MAX_ARTIFACT_BYTES, MAX_SUMMARY_LINE_BYTES, RECORD_FILE, candidate_path,
};
mod effects;
mod journal;
pub mod launch;
#[cfg(test)]
mod launch_tests;
#[cfg(test)]
mod pointer_tests;
mod record;
#[cfg(test)]
mod tests;

use record::{
    InstallationRecord, InstallationStatus, installation_record_path,
    is_plain_file_name, is_safe_run_id, is_sha256_hex,
};

use journal::{
    Journal, JournalSlot, MAX_IMAGE_BYTES, MAX_JOURNAL_BYTES, image_file_name,
    image_path, images_dir, journal_path,
};

pub use effects::{
    ActivateSeam, FileFacts, FileState, HostSeam, JournalWriteFault,
};
pub use journal::entry_key;

/// The executable path that opens the result of a successful activation of
/// `installation`.
///
/// A launcher-owned installation opens its new content-addressed image.
/// When the running executable is an image below the keyed images root, its
/// own path identifies the installation key; an entry with an installation
/// journal identifies the key by its canonical entry path. A legacy entry
/// without a journal is itself the switched entry path. `None` only when the
/// candidate digest is not a SHA-256 or the installation path has no file
/// name.
#[must_use]
pub fn activated_executable_path(
    state_dir: &Path,
    installation: &Path,
    candidate_digest: &str,
) -> Option<PathBuf> {
    if !is_sha256_hex(candidate_digest) {
        return None;
    }
    if let Some(key) = launcher_image_key(state_dir, installation) {
        return Some(image_path(state_dir, &key, candidate_digest));
    }
    let key = entry_key(installation)?;
    if journal_path(state_dir, &key).is_file() {
        // A launcher-owned entry: activation committed the candidate digest
        // into the journal's current slot, and the content-addressed image
        // is the exact executable to open.
        return Some(image_path(state_dir, &key, candidate_digest));
    }
    Some(installation.to_path_buf())
}

/// The candidate could not be read or does not match the build receipt.
pub const SELF_ACTIVATE_DIGEST_MISMATCH: &str =
    "SELF_ACTIVATE_DIGEST_MISMATCH";
/// The candidate failed a health check before any rename.
pub const SELF_ACTIVATE_HEALTH_FAILED: &str = "SELF_ACTIVATE_HEALTH_FAILED";
/// The candidate reported a different version than its receipt.
pub const SELF_ACTIVATE_VERSION_MISMATCH: &str =
    "SELF_ACTIVATE_VERSION_MISMATCH";
/// The installed or explicit path is not a regular executable file.
pub const SELF_ACTIVATE_INSTALLATION_INVALID: &str =
    "SELF_ACTIVATE_INSTALLATION_INVALID";
/// The candidate binary in the stage is missing or not a regular file.
pub const SELF_ACTIVATE_CANDIDATE_INVALID: &str =
    "SELF_ACTIVATE_CANDIDATE_INVALID";
/// The stage directory could not be used.
pub const SELF_ACTIVATE_STAGE_INVALID: &str = "SELF_ACTIVATE_STAGE_INVALID";
/// No successful self-build stage was found under the state directory.
pub const SELF_ACTIVATE_STAGE_NOT_FOUND: &str =
    "SELF_ACTIVATE_STAGE_NOT_FOUND";
/// The stage has no valid successful self-build receipt.
pub const SELF_ACTIVATE_RECEIPT_INVALID: &str =
    "SELF_ACTIVATE_RECEIPT_INVALID";
/// The existing installation record could not be parsed.
pub const SELF_ACTIVATE_STATE_INVALID: &str = "SELF_ACTIVATE_STATE_INVALID";
/// The installation record could not be written before the swap.
pub const SELF_ACTIVATE_STATE_FAILED: &str = "SELF_ACTIVATE_STATE_FAILED";
/// The candidate could not be staged beside the installation.
pub const SELF_ACTIVATE_STAGE_FAILED: &str = "SELF_ACTIVATE_STAGE_FAILED";
/// The rollback image name already exists and would be overwritten.
pub const SELF_ACTIVATE_ROLLBACK_EXISTS: &str =
    "SELF_ACTIVATE_ROLLBACK_EXISTS";
/// A rename of the swap failed; the previous installation is in place or back.
pub const SELF_ACTIVATE_SWAP_FAILED: &str = "SELF_ACTIVATE_SWAP_FAILED";
/// The installed candidate failed its health check; the previous image is back.
pub const SELF_ACTIVATE_INSTALLED_HEALTH_FAILED: &str =
    "SELF_ACTIVATE_INSTALLED_HEALTH_FAILED";
/// The installed candidate's bytes did not match its receipt; the previous image is back.
pub const SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH: &str =
    "SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH";
/// The previous installation could not be restored.
pub const SELF_ACTIVATE_RESTORE_FAILED: &str = "SELF_ACTIVATE_RESTORE_FAILED";
/// The candidate was activated but the record could not be updated.
pub const SELF_ACTIVATE_RECORD_FAILED: &str = "SELF_ACTIVATE_RECORD_FAILED";
/// The content-addressed image exists with different bytes or digest.
pub const SELF_ACTIVATE_IMAGE_INVALID: &str = "SELF_ACTIVATE_IMAGE_INVALID";
/// The candidate image could not be published into the installation root.
pub const SELF_ACTIVATE_IMAGE_FAILED: &str = "SELF_ACTIVATE_IMAGE_FAILED";
/// The installation journal could not be written.
pub const SELF_ACTIVATE_JOURNAL_FAILED: &str = "SELF_ACTIVATE_JOURNAL_FAILED";
/// The installation journal changed after it was read; nothing was replaced.
pub const SELF_ACTIVATE_JOURNAL_CONFLICT: &str =
    "SELF_ACTIVATE_JOURNAL_CONFLICT";
/// The launcher installation initialization arguments are not valid.
pub const SELF_ACTIVATE_INIT_INVALID: &str = "SELF_ACTIVATE_INIT_INVALID";

/// No rollback image is recorded or the recorded image is missing.
pub const SELF_ROLLBACK_MISSING: &str = "SELF_ROLLBACK_MISSING";
/// The installation record could not be parsed.
pub const SELF_ROLLBACK_STATE_INVALID: &str = "SELF_ROLLBACK_STATE_INVALID";
/// The installation path does not match the recorded installed file.
pub const SELF_ROLLBACK_TARGET_MISMATCH: &str =
    "SELF_ROLLBACK_TARGET_MISMATCH";
/// The recorded rollback image is not a regular file.
pub const SELF_ROLLBACK_IMAGE_INVALID: &str = "SELF_ROLLBACK_IMAGE_INVALID";
/// The rollback image bytes do not match the recorded digest.
pub const SELF_ROLLBACK_DIGEST_MISMATCH: &str =
    "SELF_ROLLBACK_DIGEST_MISMATCH";
/// The installation path is not a regular file and is not absent.
pub const SELF_ROLLBACK_INSTALLATION_INVALID: &str =
    "SELF_ROLLBACK_INSTALLATION_INVALID";
/// The rollback record could not be written before the swap.
pub const SELF_ROLLBACK_STATE_FAILED: &str = "SELF_ROLLBACK_STATE_FAILED";
/// A rollback rename failed; the current installation was left in place or back.
pub const SELF_ROLLBACK_SWAP_FAILED: &str = "SELF_ROLLBACK_SWAP_FAILED";
/// The current installation could not be restored after a failed rollback.
pub const SELF_ROLLBACK_RESTORE_FAILED: &str = "SELF_ROLLBACK_RESTORE_FAILED";
/// The restored rollback image failed its health check.
pub const SELF_ROLLBACK_HEALTH_FAILED: &str = "SELF_ROLLBACK_HEALTH_FAILED";
/// The rollback image was installed but the record could not be updated.
pub const SELF_ROLLBACK_RECORD_FAILED: &str = "SELF_ROLLBACK_RECORD_FAILED";
/// The installation journal could not be written during rollback.
pub const SELF_ROLLBACK_JOURNAL_FAILED: &str = "SELF_ROLLBACK_JOURNAL_FAILED";
/// The installation journal changed during rollback; nothing was replaced.
pub const SELF_ROLLBACK_JOURNAL_CONFLICT: &str =
    "SELF_ROLLBACK_JOURNAL_CONFLICT";
/// The launcher installation arguments are not valid.
pub const SELF_INSTALL_ARGUMENT_INVALID: &str =
    "SELF_INSTALL_ARGUMENT_INVALID";
/// The entry path is not a usable regular file or directory entry.
pub const SELF_INSTALL_ENTRY_INVALID: &str = "SELF_INSTALL_ENTRY_INVALID";
/// The entry is the running executable and cannot be replaced.
pub const SELF_INSTALL_ENTRY_RUNNING: &str = "SELF_INSTALL_ENTRY_RUNNING";
/// The launcher binary could not be written to the entry.
pub const SELF_INSTALL_ENTRY_FAILED: &str = "SELF_INSTALL_ENTRY_FAILED";
/// The launcher binary source is missing or not a regular file.
pub const SELF_INSTALL_LAUNCHER_INVALID: &str =
    "SELF_INSTALL_LAUNCHER_INVALID";
/// The named build stage directory could not be used.
pub const SELF_INSTALL_STAGE_INVALID: &str = "SELF_INSTALL_STAGE_INVALID";
/// No successful build stage was found for the initial image.
pub const SELF_INSTALL_STAGE_NOT_FOUND: &str = "SELF_INSTALL_STAGE_NOT_FOUND";
/// The build stage has no valid successful receipt.
pub const SELF_INSTALL_RECEIPT_INVALID: &str = "SELF_INSTALL_RECEIPT_INVALID";
/// The initial candidate is missing or not a regular file.
pub const SELF_INSTALL_CANDIDATE_INVALID: &str =
    "SELF_INSTALL_CANDIDATE_INVALID";
/// The initial candidate does not match its receipt digest and length.
pub const SELF_INSTALL_DIGEST_MISMATCH: &str = "SELF_INSTALL_DIGEST_MISMATCH";
/// The initial image failed its health check.
pub const SELF_INSTALL_HEALTH_FAILED: &str = "SELF_INSTALL_HEALTH_FAILED";
/// The initial image reported a different version than its receipt.
pub const SELF_INSTALL_VERSION_MISMATCH: &str =
    "SELF_INSTALL_VERSION_MISMATCH";
/// The content-addressed initial image conflicts with its digest.
pub const SELF_INSTALL_IMAGE_INVALID: &str = "SELF_INSTALL_IMAGE_INVALID";
/// The initial image could not be published.
pub const SELF_INSTALL_IMAGE_FAILED: &str = "SELF_INSTALL_IMAGE_FAILED";
/// The existing installation journal or state is not valid.
pub const SELF_INSTALL_STATE_INVALID: &str = "SELF_INSTALL_STATE_INVALID";
/// The installation journal changed concurrently; nothing was replaced.
pub const SELF_INSTALL_JOURNAL_CONFLICT: &str =
    "SELF_INSTALL_JOURNAL_CONFLICT";
/// The installation journal could not be written.
pub const SELF_INSTALL_JOURNAL_FAILED: &str = "SELF_INSTALL_JOURNAL_FAILED";

const SELF_STATE_DIR: &str = "self";
const HEALTH_DIR_NAME: &str = "health";
const HEALTH_WORKSPACE_DIR: &str = "workspace";
const HEALTH_HOME_DIR: &str = "home";
const MAX_RECEIPT_BYTES: usize = 16 * 1024;
const RECEIPT_SCHEMA: u64 = 1;
const RECEIPT_KIND: &str = "self-build";

const STAGE_DETAIL_INVALID: &str = "the stage directory could not be used";
const STAGE_DETAIL_NOT_FOUND: &str =
    "no successful self-build stage was found under the state directory";
const RECEIPT_DETAIL: &str = "the stage has no successful self-build receipt";
const CANDIDATE_DETAIL: &str =
    "the stage candidate is missing or not a regular file";
const DIGEST_DETAIL: &str =
    "the candidate does not match the build receipt digest";
const HEALTH_DETAIL: &str =
    "the candidate binary failed a health check before installation";
const HEALTH_WORKSPACE_DETAIL: &str =
    "the activation health workspace could not be prepared";
const VERSION_DETAIL: &str =
    "the candidate version does not match the build receipt";
const INSTALLATION_DETAIL: &str =
    "the installation path is not a regular executable file";
const RUN_DETAIL: &str = "the run id is not valid";
const STATE_INVALID_DETAIL: &str =
    "the existing installation record is not valid";
const STATE_FAILED_DETAIL: &str =
    "the installation record could not be written";
const STAGE_FAILED_DETAIL: &str =
    "the candidate could not be staged beside the installation";
const STAGE_DIGEST_DETAIL: &str =
    "the staged candidate did not match the build receipt digest";
const ROLLBACK_EXISTS_DETAIL: &str =
    "the rollback image name is already in use";
const SWAP_IN_PLACE_DETAIL: &str = "the previous installation is in place";
const PREVIOUS_BACK_DETAIL: &str = "the previous installation is back";
const RESTORE_FAILED_DETAIL: &str =
    "the previous installation could not be restored";
const RECORD_FAILED_DETAIL: &str = "the candidate is installed and healthy but the installation record could not be updated";
const RECORD_IN_PLACE_DETAIL: &str = "the previous installation is in place but the installation record could not be updated";
const RECORD_BACK_DETAIL: &str = "the previous installation is back but the installation record could not be updated";
const RECORD_RESTORE_FAILED_DETAIL: &str = "the previous installation could not be restored and the installation record could not be updated";
const RECORD_VERIFY_FAILED_DETAIL: &str = "the previous installation could not be verified after a failed swap and the installation record could not be updated";
const JOURNAL_INVALID_DETAIL: &str = "the installation journal is not valid";
const JOURNAL_EXISTS_DETAIL: &str = "the installation journal already exists";
const IMAGE_INVALID_DETAIL: &str =
    "the content-addressed image does not match its digest";
const IMAGE_FAILED_DETAIL: &str = "the candidate image could not be published";
const JOURNAL_FAILED_DETAIL: &str =
    "the installation journal could not be written";
const JOURNAL_CONFLICT_DETAIL: &str =
    "the installation journal changed concurrently";
const INIT_ARGUMENT_DETAIL: &str =
    "the launcher installation arguments are not valid";
const ROLLBACK_JOURNAL_HEALTH_DETAIL: &str = "the recorded rollback image failed its health check and the journal was not changed";
const INSTALL_RUNNING_DETAIL: &str = "the entry is the running executable";
const INSTALL_LAUNCHER_DETAIL: &str =
    "the launcher binary is missing or not a regular file";
const INSTALL_STATE_DETAIL: &str = "the installation state is not valid";
const INSTALL_ENTRY_FAILED_DETAIL: &str =
    "the launcher could not be written to the entry";
const INSTALL_LAUNCHER_STATE_DETAIL: &str =
    "the entry already holds the launcher but no installation journal exists";

const ROLLBACK_MISSING_RECORD_DETAIL: &str = "no rollback image is recorded";
const ROLLBACK_MISSING_IMAGE_DETAIL: &str =
    "the recorded rollback image is missing";
const ROLLBACK_STATE_INVALID_DETAIL: &str =
    "the installation record is not valid";
const ROLLBACK_TARGET_DETAIL: &str =
    "the installation does not match the recorded installation";
const ROLLBACK_IMAGE_DETAIL: &str =
    "the recorded rollback image is not a regular file";
const ROLLBACK_DIGEST_DETAIL: &str =
    "the rollback image does not match the recorded digest";
const ROLLBACK_INSTALLATION_DETAIL: &str =
    "the installation path is not a regular file";
const ROLLBACK_SWAP_DETAIL: &str =
    "the current installation was left in place";
const ROLLBACK_INSTALL_DETAIL: &str =
    "the rollback image could not be installed";
const ROLLBACK_RESTORE_DETAIL: &str =
    "the current installation could not be restored";
const ROLLBACK_HEALTH_BACK_DETAIL: &str = "the rollback image failed its health check and the current installation is back";
const ROLLBACK_HEALTH_NONE_DETAIL: &str = "the rollback image failed its health check and no current installation was available to restore";
const ROLLBACK_WORKSPACE_DETAIL: &str =
    "the rollback health workspace could not be prepared";
const ROLLBACK_RECORD_FAILED_DETAIL: &str = "the rollback image is installed and healthy but the installation record could not be updated";
const ROLLBACK_RECORD_IN_PLACE_DETAIL: &str = "the current installation was left in place but the installation record could not be updated";
const ROLLBACK_RECORD_INSTALL_DETAIL: &str = "the rollback image could not be installed and the installation record could not be updated";
const ROLLBACK_RECORD_RESTORE_FAILED_DETAIL: &str = "the current installation could not be restored and the installation record could not be updated";
const ROLLBACK_RECORD_HEALTH_BACK_DETAIL: &str = "the rollback image failed its health check and the current installation is back but the installation record could not be updated";
const ROLLBACK_RECORD_HEALTH_DETAIL: &str = "the rollback image failed its health check and the installation record could not be updated";
const FAILED_NAME_DETAIL: &str = "the failed image name is already in use";
const FAILED_ROLLBACK_NAME_DETAIL: &str =
    "the failed rollback image name is already in use";

/// One activation request: where to install, where state lives, and the stage.
#[derive(Debug, Clone, Copy)]
pub struct ActivateRequest<'a> {
    installation: &'a Path,
    state_dir: &'a Path,
    stage: Option<&'a Path>,
    run_id: Option<&'a str>,
}

impl<'a> ActivateRequest<'a> {
    /// One activation of the installed executable at `installation`.
    #[must_use]
    pub fn new(installation: &'a Path, state_dir: &'a Path) -> Self {
        Self { installation, state_dir, stage: None, run_id: None }
    }

    /// Use an explicit build stage instead of the latest successful stage.
    #[must_use]
    pub fn with_stage(mut self, stage: &'a Path) -> Self {
        self.stage = Some(stage);
        self
    }

    /// Use an explicit run id (deterministic tests and reproducible records).
    #[must_use]
    pub fn with_run_id(mut self, run_id: &'a str) -> Self {
        self.run_id = Some(run_id);
        self
    }
}

/// One rollback request: the installed executable and the state directory.
#[derive(Debug, Clone, Copy)]
pub struct RollbackRequest<'a> {
    installation: &'a Path,
    state_dir: &'a Path,
    run_id: Option<&'a str>,
}

impl<'a> RollbackRequest<'a> {
    /// One rollback of the installed executable at `installation`.
    #[must_use]
    pub fn new(installation: &'a Path, state_dir: &'a Path) -> Self {
        Self { installation, state_dir, run_id: None }
    }

    /// Use an explicit run id (deterministic tests and reproducible records).
    #[must_use]
    pub fn with_run_id(mut self, run_id: &'a str) -> Self {
        self.run_id = Some(run_id);
        self
    }
}

/// One completed activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivateSuccess {
    run_id: String,
    candidate_digest: String,
    previous_digest: String,
    candidate_version: String,
    rollback_image: String,
    cleanup: Option<CleanupReport>,
}

/// The outcome of one image garbage-collection pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupReport {
    removed: usize,
    failed: usize,
    complete: bool,
}

impl CleanupReport {
    /// Unreferenced image files removed in this pass.
    #[must_use]
    pub fn removed(&self) -> usize {
        self.removed
    }

    /// Unreferenced image files that could not be removed and remain for a
    /// later pass (for example an image that is running on Windows).
    #[must_use]
    pub fn failed(&self) -> usize {
        self.failed
    }

    /// Whether the image directory could be listed; false says the pass was
    /// not checked rather than claiming nothing remained.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.complete
    }

    fn summary_fragment(&self) -> String {
        if !self.complete {
            return "could not be checked".to_owned();
        }
        if self.failed > 0 {
            return format!(
                "incomplete: {} image(s) not removed, {} removed",
                self.failed, self.removed
            );
        }
        format!("{} unreferenced image(s) removed", self.removed)
    }
}

impl ActivateSuccess {
    /// The activation run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The SHA-256 of the installed candidate bytes.
    #[must_use]
    pub fn candidate_digest(&self) -> &str {
        &self.candidate_digest
    }

    /// The SHA-256 of the displaced previous image (the rollback image).
    #[must_use]
    pub fn previous_digest(&self) -> &str {
        &self.previous_digest
    }

    /// The version the candidate reported.
    #[must_use]
    pub fn candidate_version(&self) -> &str {
        &self.candidate_version
    }

    /// The rollback image file name beside the installation.
    #[must_use]
    pub fn rollback_image(&self) -> &str {
        &self.rollback_image
    }

    /// The image garbage-collection outcome, when this activation owned a
    /// journal (None for legacy rename-aside activations).
    #[must_use]
    pub fn cleanup(&self) -> Option<CleanupReport> {
        self.cleanup
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        let mut line = format!(
            "siralos: self activate ok: run {}, version {}, installed sha256 {}, previous sha256 {}, rollback {}",
            self.run_id,
            self.candidate_version,
            self.candidate_digest,
            self.previous_digest,
            self.rollback_image
        );
        if let Some(cleanup) = self.cleanup {
            line.push_str(", cleanup ");
            line.push_str(&cleanup.summary_fragment());
        }
        bounded_line(line)
    }
}

/// One refused or failed activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivateFailure {
    run_id: String,
    code: &'static str,
    detail: &'static str,
}

impl ActivateFailure {
    /// The activation run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The typed failure code.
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
        bounded_line(format!(
            "siralos: self activate failed: {} ({}) for run {}",
            self.code, self.detail, self.run_id
        ))
    }
}

/// One completed rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackSuccess {
    run_id: String,
    restored_digest: String,
    failed_image: Option<String>,
}

impl RollbackSuccess {
    /// The rollback run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The SHA-256 of the restored rollback image (now installed).
    #[must_use]
    pub fn restored_digest(&self) -> &str {
        &self.restored_digest
    }

    /// The failed image file name left beside the installation, when one was moved.
    #[must_use]
    pub fn failed_image(&self) -> Option<&str> {
        self.failed_image.as_deref()
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: self rollback ok: run {}, restored sha256 {}, failed image {}",
            self.run_id,
            self.restored_digest,
            self.failed_image.as_deref().unwrap_or("none")
        ))
    }
}

/// One refused or failed rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackFailure {
    run_id: String,
    code: &'static str,
    detail: &'static str,
}

impl RollbackFailure {
    /// The rollback run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The typed failure code.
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
        bounded_line(format!(
            "siralos: self rollback failed: {} ({}) for run {}",
            self.code, self.detail, self.run_id
        ))
    }
}

fn activate_failure(
    run_id: &str,
    code: &'static str,
    detail: &'static str,
) -> ActivateFailure {
    ActivateFailure { run_id: run_id.to_owned(), code, detail }
}

fn rollback_failure(
    run_id: &str,
    code: &'static str,
    detail: &'static str,
) -> RollbackFailure {
    RollbackFailure { run_id: run_id.to_owned(), code, detail }
}

/// One validated successful self-build receipt.
struct BuildReceipt {
    run_id: String,
    digest: String,
    version: String,
    bytes: u64,
}

fn parse_receipt(bytes: &[u8]) -> Option<BuildReceipt> {
    let document = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let value: Value = serde_json::from_slice(document).ok()?;
    if value.get("schema").and_then(Value::as_u64) != Some(RECEIPT_SCHEMA)
        || value.get("kind").and_then(Value::as_str) != Some(RECEIPT_KIND)
        || value.get("status").and_then(Value::as_str) != Some("ok")
    {
        return None;
    }
    let run_id = value.get("run_id")?.as_str()?;
    if !is_safe_run_id(run_id) {
        return None;
    }
    let digest = value.get("candidate_digest")?.as_str()?;
    if !is_sha256_hex(digest) {
        return None;
    }
    let version = value.get("version")?.as_str()?;
    Version::parse(version).ok()?;
    let bytes = value.get("candidate_bytes")?.as_u64()?;
    if bytes == 0 || bytes > MAX_ARTIFACT_BYTES as u64 {
        return None;
    }
    Some(BuildReceipt {
        run_id: run_id.to_owned(),
        digest: digest.to_owned(),
        version: version.to_owned(),
        bytes,
    })
}

enum ReceiptError {
    StageInvalid,
    ReceiptInvalid,
}

fn read_receipt(
    stage: &Path,
    seam: &dyn ActivateSeam,
) -> Result<BuildReceipt, ReceiptError> {
    if !matches!(seam.is_directory(stage), Ok(true)) {
        return Err(ReceiptError::StageInvalid);
    }
    let Some(bytes) = seam
        .read_bounded(&stage.join(RECORD_FILE), MAX_RECEIPT_BYTES)
        .map_err(|_| ReceiptError::ReceiptInvalid)?
    else {
        return Err(ReceiptError::ReceiptInvalid);
    };
    parse_receipt(&bytes).ok_or(ReceiptError::ReceiptInvalid)
}

/// The most recent successful build stage directly under `<state>/self/`.
fn latest_successful_stage(
    state_dir: &Path,
    seam: &dyn ActivateSeam,
) -> Option<PathBuf> {
    let root = state_dir.join(SELF_STATE_DIR);
    let mut entries = seam.stage_directories(&root).ok()?;
    entries.sort_by(|left, right| {
        left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0))
    });
    entries
        .into_iter()
        .rev()
        .find(|(path, _)| read_receipt(path, seam).is_ok())
        .map(|(path, _)| path)
}

fn plain_file_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    is_plain_file_name(name).then(|| name.to_owned())
}

struct HealthDirs {
    workspace: PathBuf,
    home: PathBuf,
}

fn prepare_health(
    state_dir: &Path,
    run_id: &str,
    seam: &dyn ActivateSeam,
) -> Result<HealthDirs, ()> {
    let root =
        state_dir.join(SELF_STATE_DIR).join(HEALTH_DIR_NAME).join(run_id);
    let workspace = root.join(HEALTH_WORKSPACE_DIR);
    let home = root.join(HEALTH_HOME_DIR);
    seam.create_dir_all(&workspace).map_err(|_| ())?;
    seam.create_dir_all(&home).map_err(|_| ())?;
    Ok(HealthDirs { workspace, home })
}

enum LoadedRecord {
    Absent,
    Invalid,
    Valid(InstallationRecord),
}

fn load_record(
    record_path: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
) -> LoadedRecord {
    match seam.read_bounded(record_path, record::MAX_INSTALLATION_RECORD_BYTES)
    {
        Ok(None) => LoadedRecord::Absent,
        Ok(Some(bytes)) => match InstallationRecord::decode(&bytes) {
            Some(record) if record.installation_key == installation_key => {
                LoadedRecord::Valid(record)
            }
            Some(_) | None => LoadedRecord::Invalid,
        },
        Err(_) => LoadedRecord::Invalid,
    }
}

fn persist_record(
    record_path: &Path,
    record: &InstallationRecord,
    seam: &dyn ActivateSeam,
) -> bool {
    let Some(bytes) = record.encode() else {
        return false;
    };
    seam.write_atomic(record_path, &bytes).is_ok()
}

fn facts_match(facts: &FileFacts, digest: &str, bytes: u64) -> bool {
    facts.digest() == digest && facts.bytes() == bytes
}

fn restore_previous(
    installation: &Path,
    rollback_path: &Path,
    installed_file: &str,
    run_id: &str,
    previous: &FileFacts,
    seam: &dyn ActivateSeam,
) -> Result<(), ()> {
    let failed_path = installation
        .with_file_name(format!("{installed_file}.failed-{run_id}"));
    if !matches!(seam.file_state(&failed_path), Ok(FileState::Absent)) {
        return Err(());
    }
    seam.rename_new(installation, &failed_path).map_err(|_| ())?;
    seam.rename_new(rollback_path, installation).map_err(|_| ())?;
    match seam.hash_file(installation, MAX_ARTIFACT_BYTES) {
        Ok(facts)
            if facts_match(&facts, previous.digest(), previous.bytes()) =>
        {
            Ok(())
        }
        _ => Err(()),
    }
}

/// Activate one successful self-built candidate over an installation.
///
/// The candidate is re-hashed and health-checked before any rename. The
/// installation record is written before the first rename and updated after
/// the installed-path health check. A process killed between the two renames is
/// not automatically recovered; see the module documentation.
///
/// # Errors
///
/// Returns [ActivateFailure] with a typed code when the stage, receipt,
/// candidate, health check, installation path, record, staging copy, swap, or
/// restore refuses or fails.
pub fn activate(
    request: &ActivateRequest<'_>,
    seam: &dyn ActivateSeam,
) -> Result<ActivateSuccess, ActivateFailure> {
    let run_id = request.run_id.map_or_else(generate_run_id, str::to_owned);
    if !is_safe_run_id(&run_id) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_STAGE_INVALID,
            RUN_DETAIL,
        ));
    }
    let image_origin =
        launcher_image_key(request.state_dir, request.installation);
    let Some(installed_file) = plain_file_name(request.installation) else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    let installation_key = if let Some(key) = image_origin.as_ref() {
        key.clone()
    } else {
        let Ok(key) = seam.installation_key(request.installation) else {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_INSTALLATION_INVALID,
                INSTALLATION_DETAIL,
            ));
        };
        key
    };
    let record_path =
        installation_record_path(request.state_dir, &installation_key);
    let stage = match request.stage {
        Some(stage) => stage.to_path_buf(),
        None => match latest_successful_stage(request.state_dir, seam) {
            Some(stage) => stage,
            None => {
                return Err(activate_failure(
                    &run_id,
                    SELF_ACTIVATE_STAGE_NOT_FOUND,
                    STAGE_DETAIL_NOT_FOUND,
                ));
            }
        },
    };
    let receipt = match read_receipt(&stage, seam) {
        Ok(receipt) => receipt,
        Err(ReceiptError::StageInvalid) => {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_STAGE_INVALID,
                STAGE_DETAIL_INVALID,
            ));
        }
        Err(ReceiptError::ReceiptInvalid) => {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_RECEIPT_INVALID,
                RECEIPT_DETAIL,
            ));
        }
    };
    if image_origin.is_none()
        && !matches!(
            seam.file_state(request.installation),
            Ok(FileState::Regular { .. })
        )
    {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    }
    let candidate = candidate_path(&stage);
    let Ok(candidate_facts) = seam.hash_file(&candidate, MAX_ARTIFACT_BYTES)
    else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_CANDIDATE_INVALID,
            CANDIDATE_DETAIL,
        ));
    };
    if !facts_match(&candidate_facts, &receipt.digest, receipt.bytes) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_DIGEST_MISMATCH,
            DIGEST_DETAIL,
        ));
    }
    match read_journal(request.state_dir, &installation_key, seam) {
        JournalPresence::Absent => {
            if image_origin.is_some() {
                return Err(activate_failure(
                    &run_id,
                    SELF_ACTIVATE_STATE_INVALID,
                    JOURNAL_INVALID_DETAIL,
                ));
            }
        }
        JournalPresence::Invalid => {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_STATE_INVALID,
                JOURNAL_INVALID_DETAIL,
            ));
        }
        JournalPresence::Present(journal_bytes) => {
            let Some(journal) =
                Journal::decode(&journal_bytes, &installation_key)
            else {
                return Err(activate_failure(
                    &run_id,
                    SELF_ACTIVATE_STATE_INVALID,
                    JOURNAL_INVALID_DETAIL,
                ));
            };
            return activate_pointer(
                request,
                &run_id,
                receipt,
                &installation_key,
                &journal_bytes,
                journal,
                &candidate,
                seam,
            );
        }
    }
    let Ok(previous) =
        seam.hash_file(request.installation, MAX_ARTIFACT_BYTES)
    else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    if matches!(
        load_record(&record_path, &installation_key, seam),
        LoadedRecord::Invalid
    ) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_STATE_INVALID,
            STATE_INVALID_DETAIL,
        ));
    }
    let health = match prepare_health(request.state_dir, &run_id, seam) {
        Ok(health) => health,
        Err(()) => {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_HEALTH_FAILED,
                HEALTH_WORKSPACE_DETAIL,
            ));
        }
    };
    let report = match seam.health(&candidate, &health.workspace, &health.home)
    {
        Ok(report) => report,
        Err(_) => {
            return Err(activate_failure(
                &run_id,
                SELF_ACTIVATE_HEALTH_FAILED,
                HEALTH_DETAIL,
            ));
        }
    };
    if report.version != receipt.version {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_VERSION_MISMATCH,
            VERSION_DETAIL,
        ));
    }
    let rollback_image = format!("{installed_file}.rollback-{run_id}");
    if !is_plain_file_name(&rollback_image) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    }
    let rollback_path = request.installation.with_file_name(&rollback_image);
    if !matches!(seam.file_state(&rollback_path), Ok(FileState::Absent)) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_ROLLBACK_EXISTS,
            ROLLBACK_EXISTS_DETAIL,
        ));
    }
    let staged_path = request
        .installation
        .with_file_name(format!("{installed_file}.staged-{run_id}"));
    if !matches!(seam.file_state(&staged_path), Ok(FileState::Absent)) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_STAGE_FAILED,
            STAGE_FAILED_DETAIL,
        ));
    }
    let Ok(staged) =
        seam.copy_new(&candidate, &staged_path, MAX_ARTIFACT_BYTES)
    else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_STAGE_FAILED,
            STAGE_FAILED_DETAIL,
        ));
    };
    if !facts_match(&staged, &receipt.digest, receipt.bytes) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_DIGEST_MISMATCH,
            STAGE_DIGEST_DETAIL,
        ));
    }
    let record = InstallationRecord {
        status: InstallationStatus::Pending,
        run_id: run_id.clone(),
        installation_key: installation_key.clone(),
        candidate_run_id: receipt.run_id,
        candidate_digest: receipt.digest.clone(),
        candidate_version: receipt.version.clone(),
        rollback_image: rollback_image.clone(),
        rollback_digest: previous.digest().to_owned(),
        installed_file: installed_file.clone(),
    };
    // Crash window: the record is written before the first rename. A kill
    // between this write and the second rename, or after the second rename and
    // before the installed health check and update, is not recovered
    // automatically; there is no journal beyond this record. The record names
    // the rollback image so an operator can see what was in flight and restore
    // it explicitly.
    if !persist_record(&record_path, &record, seam) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_STATE_FAILED,
            STATE_FAILED_DETAIL,
        ));
    }
    if seam.rename_new(request.installation, &rollback_path).is_err() {
        let still_previous = matches!(
            seam.hash_file(request.installation, MAX_ARTIFACT_BYTES),
            Ok(facts) if facts_match(&facts, previous.digest(), previous.bytes())
        );
        if still_previous {
            let persisted = persist_record(
                &record_path,
                &record.with_status(InstallationStatus::Restored),
                seam,
            );
            return Err(if persisted {
                activate_failure(
                    &run_id,
                    SELF_ACTIVATE_SWAP_FAILED,
                    SWAP_IN_PLACE_DETAIL,
                )
            } else {
                activate_failure(
                    &run_id,
                    SELF_ACTIVATE_RECORD_FAILED,
                    RECORD_IN_PLACE_DETAIL,
                )
            });
        }
        let persisted = persist_record(
            &record_path,
            &record.with_status(InstallationStatus::Inconsistent),
            seam,
        );
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_RESTORE_FAILED,
            if persisted {
                RESTORE_FAILED_DETAIL
            } else {
                RECORD_VERIFY_FAILED_DETAIL
            },
        ));
    }
    if seam.rename_new(&staged_path, request.installation).is_err() {
        let restored = seam
            .rename_new(&rollback_path, request.installation)
            .is_ok()
            && matches!(
                seam.hash_file(request.installation, MAX_ARTIFACT_BYTES),
                Ok(facts) if facts_match(&facts, previous.digest(), previous.bytes())
            );
        if restored {
            let persisted = persist_record(
                &record_path,
                &record.with_status(InstallationStatus::Restored),
                seam,
            );
            return Err(if persisted {
                activate_failure(
                    &run_id,
                    SELF_ACTIVATE_SWAP_FAILED,
                    PREVIOUS_BACK_DETAIL,
                )
            } else {
                activate_failure(
                    &run_id,
                    SELF_ACTIVATE_RECORD_FAILED,
                    RECORD_BACK_DETAIL,
                )
            });
        }
        let persisted = persist_record(
            &record_path,
            &record.with_status(InstallationStatus::Inconsistent),
            seam,
        );
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_RESTORE_FAILED,
            if persisted {
                RESTORE_FAILED_DETAIL
            } else {
                RECORD_RESTORE_FAILED_DETAIL
            },
        ));
    }
    let installed_matches = matches!(
        seam.hash_file(request.installation, MAX_ARTIFACT_BYTES),
        Ok(facts) if facts_match(&facts, &receipt.digest, receipt.bytes)
    );
    let health_ok = matches!(
        seam.health(request.installation, &health.workspace, &health.home),
        Ok(report) if report.version == receipt.version
    );
    if !installed_matches || !health_ok {
        match restore_previous(
            request.installation,
            &rollback_path,
            &installed_file,
            &run_id,
            &previous,
            seam,
        ) {
            Ok(()) => {
                let persisted = persist_record(
                    &record_path,
                    &record.with_status(InstallationStatus::Restored),
                    seam,
                );
                if !persisted {
                    return Err(activate_failure(
                        &run_id,
                        SELF_ACTIVATE_RECORD_FAILED,
                        RECORD_BACK_DETAIL,
                    ));
                }
                let code = if installed_matches {
                    SELF_ACTIVATE_INSTALLED_HEALTH_FAILED
                } else {
                    SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH
                };
                return Err(activate_failure(
                    &run_id,
                    code,
                    PREVIOUS_BACK_DETAIL,
                ));
            }
            Err(()) => {
                let persisted = persist_record(
                    &record_path,
                    &record.with_status(InstallationStatus::Inconsistent),
                    seam,
                );
                return Err(activate_failure(
                    &run_id,
                    SELF_ACTIVATE_RESTORE_FAILED,
                    if persisted {
                        RESTORE_FAILED_DETAIL
                    } else {
                        RECORD_RESTORE_FAILED_DETAIL
                    },
                ));
            }
        }
    }
    if !persist_record(
        &record_path,
        &record.with_status(InstallationStatus::Activated),
        seam,
    ) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_RECORD_FAILED,
            RECORD_FAILED_DETAIL,
        ));
    }
    Ok(ActivateSuccess {
        run_id,
        candidate_digest: receipt.digest,
        previous_digest: previous.digest().to_owned(),
        candidate_version: receipt.version,
        rollback_image,
        cleanup: None,
    })
}

/// Roll back one installation to its recorded rollback image.
///
/// The current image is moved aside to a failed name and left for inspection
/// when it exists; the rollback image is restored and health-checked. A
/// rollback image that fails its health check is moved aside and the current
/// installation is restored when one existed.
///
/// # Errors
///
/// Returns [RollbackFailure] with a typed code when no rollback image exists,
/// the record or image is invalid, the current installation is not usable, or
/// the swap, health check, restore, or record update fails.
pub fn rollback(
    request: &RollbackRequest<'_>,
    seam: &dyn ActivateSeam,
) -> Result<RollbackSuccess, RollbackFailure> {
    let run_id = request.run_id.map_or_else(generate_run_id, str::to_owned);
    if !is_safe_run_id(&run_id) {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_INSTALLATION_INVALID,
            RUN_DETAIL,
        ));
    }
    let image_origin =
        launcher_image_key(request.state_dir, request.installation);
    let Some(installed_file) = plain_file_name(request.installation) else {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_INSTALLATION_INVALID,
            ROLLBACK_INSTALLATION_DETAIL,
        ));
    };
    let installation_key = if let Some(key) = image_origin.as_ref() {
        key.clone()
    } else {
        let Ok(key) = seam.installation_key(request.installation) else {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_MISSING,
                ROLLBACK_MISSING_RECORD_DETAIL,
            ));
        };
        key
    };
    match read_journal(request.state_dir, &installation_key, seam) {
        JournalPresence::Absent => {
            if image_origin.is_some() {
                return Err(rollback_failure(
                    &run_id,
                    SELF_ROLLBACK_STATE_INVALID,
                    JOURNAL_INVALID_DETAIL,
                ));
            }
        }
        JournalPresence::Invalid => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_STATE_INVALID,
                JOURNAL_INVALID_DETAIL,
            ));
        }
        JournalPresence::Present(journal_bytes) => {
            let Some(journal) =
                Journal::decode(&journal_bytes, &installation_key)
            else {
                return Err(rollback_failure(
                    &run_id,
                    SELF_ROLLBACK_STATE_INVALID,
                    JOURNAL_INVALID_DETAIL,
                ));
            };
            return rollback_pointer(
                request,
                &run_id,
                &installation_key,
                &journal_bytes,
                journal,
                seam,
            );
        }
    }
    let record_path =
        installation_record_path(request.state_dir, &installation_key);
    let record = match load_record(&record_path, &installation_key, seam) {
        LoadedRecord::Absent => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_MISSING,
                ROLLBACK_MISSING_RECORD_DETAIL,
            ));
        }
        LoadedRecord::Invalid => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_STATE_INVALID,
                ROLLBACK_STATE_INVALID_DETAIL,
            ));
        }
        LoadedRecord::Valid(record) => record,
    };
    if record.installed_file != installed_file {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_TARGET_MISMATCH,
            ROLLBACK_TARGET_DETAIL,
        ));
    }
    let rollback_path =
        request.installation.with_file_name(&record.rollback_image);
    match seam.file_state(&rollback_path) {
        Ok(FileState::Absent) => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_MISSING,
                ROLLBACK_MISSING_IMAGE_DETAIL,
            ));
        }
        Ok(FileState::Regular { .. }) => {}
        Ok(FileState::Other) | Err(_) => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_IMAGE_INVALID,
                ROLLBACK_IMAGE_DETAIL,
            ));
        }
    }
    let Ok(rollback_facts) =
        seam.hash_file(&rollback_path, MAX_ARTIFACT_BYTES)
    else {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_IMAGE_INVALID,
            ROLLBACK_IMAGE_DETAIL,
        ));
    };
    if rollback_facts.digest() != record.rollback_digest {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_DIGEST_MISMATCH,
            ROLLBACK_DIGEST_DETAIL,
        ));
    }
    let current = match seam.file_state(request.installation) {
        Ok(FileState::Absent) => None,
        Ok(FileState::Regular { .. }) => {
            let Ok(facts) =
                seam.hash_file(request.installation, MAX_ARTIFACT_BYTES)
            else {
                return Err(rollback_failure(
                    &run_id,
                    SELF_ROLLBACK_INSTALLATION_INVALID,
                    ROLLBACK_INSTALLATION_DETAIL,
                ));
            };
            Some(facts)
        }
        Ok(FileState::Other) | Err(_) => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_INSTALLATION_INVALID,
                ROLLBACK_INSTALLATION_DETAIL,
            ));
        }
    };
    let failed_path = request
        .installation
        .with_file_name(format!("{installed_file}.failed-{run_id}"));
    let failed_rollback_path = request
        .installation
        .with_file_name(format!("{installed_file}.failed-rollback-{run_id}"));
    if current.is_some()
        && !matches!(seam.file_state(&failed_path), Ok(FileState::Absent))
    {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_SWAP_FAILED,
            FAILED_NAME_DETAIL,
        ));
    }
    if !matches!(seam.file_state(&failed_rollback_path), Ok(FileState::Absent))
    {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_SWAP_FAILED,
            FAILED_ROLLBACK_NAME_DETAIL,
        ));
    }
    let health = match prepare_health(request.state_dir, &run_id, seam) {
        Ok(health) => health,
        Err(()) => {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_HEALTH_FAILED,
                ROLLBACK_WORKSPACE_DETAIL,
            ));
        }
    };
    let pending =
        record.with_run(&run_id, InstallationStatus::RollbackPending);
    // Crash window: a kill after this record write and before the rollback
    // health check is not recovered automatically; there is no journal beyond
    // this record. The record lets an operator inspect the pending swap and
    // retry the explicit rollback when the rollback image still exists.
    if !persist_record(&record_path, &pending, seam) {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_STATE_FAILED,
            STATE_FAILED_DETAIL,
        ));
    }
    if current.is_some()
        && seam.rename_new(request.installation, &failed_path).is_err()
    {
        if !persist_record(&record_path, &record, seam) {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_RECORD_FAILED,
                ROLLBACK_RECORD_IN_PLACE_DETAIL,
            ));
        }
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_SWAP_FAILED,
            ROLLBACK_SWAP_DETAIL,
        ));
    }
    if seam.rename_new(&rollback_path, request.installation).is_err() {
        if current.is_none() {
            if !persist_record(&record_path, &record, seam) {
                return Err(rollback_failure(
                    &run_id,
                    SELF_ROLLBACK_RECORD_FAILED,
                    ROLLBACK_RECORD_INSTALL_DETAIL,
                ));
            }
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_SWAP_FAILED,
                ROLLBACK_INSTALL_DETAIL,
            ));
        }
        let mut restored = false;
        if seam.rename_new(&failed_path, request.installation).is_ok() {
            restored = match &current {
                Some(facts) => matches!(
                    seam.hash_file(request.installation, MAX_ARTIFACT_BYTES),
                    Ok(check) if facts_match(&check, facts.digest(), facts.bytes())
                ),
                None => false,
            };
        }
        if restored {
            if !persist_record(&record_path, &record, seam) {
                return Err(rollback_failure(
                    &run_id,
                    SELF_ROLLBACK_RECORD_FAILED,
                    ROLLBACK_RECORD_IN_PLACE_DETAIL,
                ));
            }
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_SWAP_FAILED,
                ROLLBACK_SWAP_DETAIL,
            ));
        }
        let inconsistent =
            pending.with_status(InstallationStatus::Inconsistent);
        let persisted = persist_record(&record_path, &inconsistent, seam);
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_RESTORE_FAILED,
            if persisted {
                ROLLBACK_RESTORE_DETAIL
            } else {
                ROLLBACK_RECORD_RESTORE_FAILED_DETAIL
            },
        ));
    }
    let health_ok = seam
        .health(request.installation, &health.workspace, &health.home)
        .is_ok();
    if !health_ok {
        let moved = seam
            .rename_new(request.installation, &failed_rollback_path)
            .is_ok();
        if let Some(facts) = &current {
            if moved
                && seam.rename_new(&failed_path, request.installation).is_ok()
                && matches!(
                    seam.hash_file(request.installation, MAX_ARTIFACT_BYTES),
                    Ok(check) if facts_match(&check, facts.digest(), facts.bytes())
                )
            {
                let reverted =
                    pending.with_status(InstallationStatus::RollbackReverted);
                return Err(
                    if persist_record(&record_path, &reverted, seam) {
                        rollback_failure(
                            &run_id,
                            SELF_ROLLBACK_HEALTH_FAILED,
                            ROLLBACK_HEALTH_BACK_DETAIL,
                        )
                    } else {
                        rollback_failure(
                            &run_id,
                            SELF_ROLLBACK_RECORD_FAILED,
                            ROLLBACK_RECORD_HEALTH_BACK_DETAIL,
                        )
                    },
                );
            }
            let inconsistent =
                pending.with_status(InstallationStatus::Inconsistent);
            let persisted = persist_record(&record_path, &inconsistent, seam);
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_RESTORE_FAILED,
                if persisted {
                    ROLLBACK_RESTORE_DETAIL
                } else {
                    ROLLBACK_RECORD_RESTORE_FAILED_DETAIL
                },
            ));
        }
        let inconsistent =
            pending.with_status(InstallationStatus::Inconsistent);
        return Err(if persist_record(&record_path, &inconsistent, seam) {
            rollback_failure(
                &run_id,
                SELF_ROLLBACK_HEALTH_FAILED,
                ROLLBACK_HEALTH_NONE_DETAIL,
            )
        } else {
            rollback_failure(
                &run_id,
                SELF_ROLLBACK_RECORD_FAILED,
                ROLLBACK_RECORD_HEALTH_DETAIL,
            )
        });
    }
    let rolled_back = pending.with_status(InstallationStatus::RolledBack);
    if !persist_record(&record_path, &rolled_back, seam) {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_RECORD_FAILED,
            ROLLBACK_RECORD_FAILED_DETAIL,
        ));
    }
    let failed_image =
        current.as_ref().map(|_| format!("{installed_file}.failed-{run_id}"));
    Ok(RollbackSuccess {
        run_id,
        restored_digest: record.rollback_digest,
        failed_image,
    })
}

/// One initialized launcher-owned installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInstallSuccess {
    image_digest: String,
    image_version: String,
    image_run_id: String,
}

impl LauncherInstallSuccess {
    /// The SHA-256 of the initial current image.
    #[must_use]
    pub fn image_digest(&self) -> &str {
        &self.image_digest
    }

    /// The version recorded for the initial current image.
    #[must_use]
    pub fn image_version(&self) -> &str {
        &self.image_version
    }

    /// The build run recorded for the initial current image.
    #[must_use]
    pub fn image_run_id(&self) -> &str {
        &self.image_run_id
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: launcher installation initialized: version {}, image sha256 {}, run {}",
            self.image_version, self.image_digest, self.image_run_id
        ))
    }
}

/// One installation or migration request for the stable launcher.
#[derive(Debug, Clone, Copy)]
pub struct InstallRequest<'a> {
    entry: &'a Path,
    launcher: &'a Path,
    state_dir: &'a Path,
    stage: Option<&'a Path>,
    run_id: Option<&'a str>,
}

impl<'a> InstallRequest<'a> {
    /// One launcher installation at `entry` with launcher bytes at `launcher`.
    #[must_use]
    pub fn new(
        entry: &'a Path,
        launcher: &'a Path,
        state_dir: &'a Path,
    ) -> Self {
        Self { entry, launcher, state_dir, stage: None, run_id: None }
    }

    /// Use an explicit self-build stage as the initial image.
    #[must_use]
    pub fn with_stage(mut self, stage: &'a Path) -> Self {
        self.stage = Some(stage);
        self
    }

    /// Use an explicit install run id (deterministic tests).
    #[must_use]
    pub fn with_run_id(mut self, run_id: &'a str) -> Self {
        self.run_id = Some(run_id);
        self
    }
}

/// One completed launcher installation or migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallSuccess {
    image_digest: String,
    image_version: String,
    image_run_id: String,
    entry_installed: bool,
    already_installed: bool,
    cleanup: Option<CleanupReport>,
}

impl InstallSuccess {
    /// The SHA-256 of the initial current image.
    #[must_use]
    pub fn image_digest(&self) -> &str {
        &self.image_digest
    }

    /// The version recorded for the initial current image.
    #[must_use]
    pub fn image_version(&self) -> &str {
        &self.image_version
    }

    /// The build run recorded for the initial current image.
    #[must_use]
    pub fn image_run_id(&self) -> &str {
        &self.image_run_id
    }

    /// Whether the launcher was written to the entry by this call.
    #[must_use]
    pub fn entry_installed(&self) -> bool {
        self.entry_installed
    }

    /// Whether the entry already held the launcher and the journal.
    #[must_use]
    pub fn already_installed(&self) -> bool {
        self.already_installed
    }

    /// The image garbage-collection outcome of this install.
    #[must_use]
    pub fn cleanup(&self) -> Option<CleanupReport> {
        self.cleanup
    }

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        let entry = if self.already_installed {
            "already installed"
        } else {
            "installed"
        };
        let mut line = format!(
            "siralos: self install ok: run {}, version {}, image sha256 {}, entry {}",
            self.image_run_id, self.image_version, self.image_digest, entry
        );
        if let Some(cleanup) = self.cleanup {
            line.push_str(", cleanup ");
            line.push_str(&cleanup.summary_fragment());
        }
        bounded_line(line)
    }
}

/// One refused or failed launcher installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    run_id: String,
    code: &'static str,
    detail: &'static str,
}

impl InstallFailure {
    /// The install run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The typed failure code.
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
        bounded_line(format!(
            "siralos: self install failed: {} ({}) for run {}",
            self.code, self.detail, self.run_id
        ))
    }
}

fn install_failure(
    run_id: &str,
    code: &'static str,
    detail: &'static str,
) -> InstallFailure {
    InstallFailure { run_id: run_id.to_owned(), code, detail }
}

fn same_entry(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => {
            #[cfg(windows)]
            {
                left.to_string_lossy()
                    .eq_ignore_ascii_case(&right.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                left == right
            }
        }
        _ => left == right,
    }
}

/// The installation key of an image launched from `<state>/self/installations/<key>/images/<digest><EXE_SUFFIX>`.
fn launcher_image_key(
    state_dir: &Path,
    installation: &Path,
) -> Option<String> {
    let root = std::fs::canonicalize(
        state_dir.join(SELF_STATE_DIR).join("installations"),
    )
    .ok()?;
    let image = std::fs::canonicalize(installation).ok()?;
    let relative = image.strip_prefix(&root).ok()?;
    let parts: Vec<&std::ffi::OsStr> = relative.iter().collect();
    if parts.len() != 3 || parts[1] != std::ffi::OsStr::new("images") {
        return None;
    }
    let key = parts[0].to_str()?;
    let name = parts[2].to_str()?;
    let digest = name.strip_suffix(std::env::consts::EXE_SUFFIX)?;
    (is_sha256_hex(key) && is_sha256_hex(digest)).then(|| key.to_owned())
}

fn is_running_executable(entry: &Path) -> bool {
    std::env::current_exe().is_ok_and(|current| same_entry(entry, &current))
}

const MAX_LAUNCHER_BYTES: usize = MAX_IMAGE_BYTES;

fn launcher_length(seam: &dyn ActivateSeam, launcher: &Path) -> Option<u64> {
    match seam.file_state(launcher) {
        Ok(FileState::Regular { bytes }) if bytes > 0 => Some(bytes),
        _ => None,
    }
}

fn entry_is_launcher(
    seam: &dyn ActivateSeam,
    entry: &Path,
    launcher: &Path,
    launcher_len: u64,
) -> bool {
    if !matches!(
        seam.file_state(entry),
        Ok(FileState::Regular { bytes }) if bytes == launcher_len
    ) {
        return false;
    }
    match (
        seam.hash_file(entry, MAX_LAUNCHER_BYTES),
        seam.hash_file(launcher, MAX_LAUNCHER_BYTES),
    ) {
        (Ok(entry_facts), Ok(launcher_facts)) => {
            entry_facts.bytes() == launcher_facts.bytes()
                && entry_facts.digest() == launcher_facts.digest()
        }
        _ => false,
    }
}

/// Write the initial launcher journal for an installation whose entry already
/// holds the launcher binary.
///
/// The image is published content-addressed (exclusive create, reused only
/// when its bytes and digest match), health-checked at its final image path,
/// and recorded as generation 1 with no rollback. An existing journal is
/// refused. The entry itself is not modified.
///
/// # Errors
///
/// Returns [ActivateFailure] with a typed code when the arguments, entry,
/// image, health check, image publish, or journal write refuse or fail.
#[allow(clippy::too_many_arguments)]
pub fn initialize_launcher_installation(
    installation: &Path,
    image: &Path,
    state_dir: &Path,
    version: &str,
    run_id: &str,
    seam: &dyn ActivateSeam,
) -> Result<LauncherInstallSuccess, ActivateFailure> {
    if !is_safe_run_id(run_id) {
        return Err(activate_failure(
            "run-init",
            SELF_ACTIVATE_INIT_INVALID,
            RUN_DETAIL,
        ));
    }
    if Version::parse(version).is_err() {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_INIT_INVALID,
            INIT_ARGUMENT_DETAIL,
        ));
    }
    let Some(_installed_file) = plain_file_name(installation) else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    let Ok(key) = seam.installation_key(installation) else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    if !matches!(seam.file_state(installation), Ok(FileState::Regular { .. }))
    {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    }
    match read_journal(state_dir, &key, seam) {
        JournalPresence::Absent => {}
        JournalPresence::Invalid | JournalPresence::Present(_) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_STATE_INVALID,
                JOURNAL_EXISTS_DETAIL,
            ));
        }
    }
    let Ok(facts) = seam.hash_file(image, MAX_IMAGE_BYTES) else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_CANDIDATE_INVALID,
            CANDIDATE_DETAIL,
        ));
    };
    if facts.bytes() == 0 {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_CANDIDATE_INVALID,
            CANDIDATE_DETAIL,
        ));
    }
    if seam.create_dir_all(&images_dir(state_dir, &key)).is_err() {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_IMAGE_FAILED,
            IMAGE_FAILED_DETAIL,
        ));
    }
    let destination = image_path(state_dir, &key, facts.digest());
    match publish_image(
        seam,
        image,
        &destination,
        facts.digest(),
        facts.bytes(),
    ) {
        Ok(_) => {}
        Err(PublishError::ImageInvalid) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_IMAGE_INVALID,
                IMAGE_INVALID_DETAIL,
            ));
        }
        Err(PublishError::ImageFailed) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_IMAGE_FAILED,
                IMAGE_FAILED_DETAIL,
            ));
        }
    }
    let health = match prepare_health(state_dir, run_id, seam) {
        Ok(health) => health,
        Err(()) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_HEALTH_FAILED,
                HEALTH_WORKSPACE_DETAIL,
            ));
        }
    };
    match seam.health(&destination, &health.workspace, &health.home) {
        Ok(report) if report.version == version => {}
        Ok(_) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_VERSION_MISMATCH,
                VERSION_DETAIL,
            ));
        }
        Err(_) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_HEALTH_FAILED,
                HEALTH_DETAIL,
            ));
        }
    }
    let journal = Journal {
        installation_key: key.clone(),
        generation: 1,
        current: JournalSlot {
            digest: facts.digest().to_owned(),
            bytes: facts.bytes(),
            version: version.to_owned(),
            run_id: run_id.to_owned(),
        },
        rollback: None,
    };
    let Some(bytes) = journal.encode() else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        ));
    };
    let path = journal_path(state_dir, &key);
    match seam.commit_journal(&path, None, &bytes) {
        Ok(()) => Ok(LauncherInstallSuccess {
            image_digest: facts.digest().to_owned(),
            image_version: version.to_owned(),
            image_run_id: run_id.to_owned(),
        }),
        Err(JournalWriteFault::Conflict) => Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_CONFLICT,
            JOURNAL_CONFLICT_DETAIL,
        )),
        Err(JournalWriteFault::Failed) => Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        )),
    }
}

/// Install or migrate one stable-launcher entry.
///
/// A fresh installation publishes the initial image (explicit or latest
/// successful stage candidate, else the existing entry bytes, else the
/// running executable), health-checks it at its final image path, commits
/// generation 1 of the journal exclusively, then writes the launcher binary
/// to the entry. An existing journal is completed idempotently: its current
/// image is validated, the entry receives the launcher when its bytes differ,
/// and unreferenced images are collected. An entry that is the running
/// executable is refused before any state is written. Referenced images are
/// kept; unreferenced ones are deleted, and a delete that fails (for example
/// an image that is running on Windows) is reported and retried on a later
/// install or activation.
///
/// # Errors
///
/// Returns [InstallFailure] with a typed, path-free code when the entry,
/// launcher, stage, candidate, health check, image, journal, or entry write
/// refuses or fails.
pub fn install_launcher(
    request: &InstallRequest<'_>,
    seam: &dyn ActivateSeam,
) -> Result<InstallSuccess, InstallFailure> {
    let run_id = request.run_id.map_or_else(generate_run_id, str::to_owned);
    if !is_safe_run_id(&run_id) {
        return Err(install_failure(
            "run-invalid",
            SELF_INSTALL_ARGUMENT_INVALID,
            RUN_DETAIL,
        ));
    }
    let Some(_entry_name) = plain_file_name(request.entry) else {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_ENTRY_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    if is_running_executable(request.entry) {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_ENTRY_RUNNING,
            INSTALL_RUNNING_DETAIL,
        ));
    }
    let Ok(key) = seam.installation_key(request.entry) else {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_ENTRY_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    let Some(launcher_len) = launcher_length(seam, request.launcher) else {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_LAUNCHER_INVALID,
            INSTALL_LAUNCHER_DETAIL,
        ));
    };
    let entry_state = match seam.file_state(request.entry) {
        Ok(FileState::Regular { bytes }) => FileState::Regular { bytes },
        Ok(FileState::Absent) => FileState::Absent,
        Ok(FileState::Other) | Err(_) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_ENTRY_INVALID,
                INSTALLATION_DETAIL,
            ));
        }
    };
    match read_journal(request.state_dir, &key, seam) {
        JournalPresence::Invalid => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_STATE_INVALID,
                INSTALL_STATE_DETAIL,
            ));
        }
        JournalPresence::Present(journal_bytes) => {
            let Some(journal) = Journal::decode(&journal_bytes, &key) else {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_STATE_INVALID,
                    INSTALL_STATE_DETAIL,
                ));
            };
            if launch::validated_image(
                request.state_dir,
                &key,
                seam,
                &journal.current,
            )
            .is_none()
            {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_STATE_INVALID,
                    INSTALL_STATE_DETAIL,
                ));
            }
            let already = matches!(entry_state, FileState::Regular { .. })
                && entry_is_launcher(
                    seam,
                    request.entry,
                    request.launcher,
                    launcher_len,
                );
            if !already
                && seam
                    .install_launcher_entry(request.launcher, request.entry)
                    .is_err()
            {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_ENTRY_FAILED,
                    INSTALL_ENTRY_FAILED_DETAIL,
                ));
            }
            let cleanup =
                collect_garbage(request.state_dir, &key, &journal, seam);
            return Ok(InstallSuccess {
                image_digest: journal.current.digest.clone(),
                image_version: journal.current.version.clone(),
                image_run_id: journal.current.run_id.clone(),
                entry_installed: !already,
                already_installed: already,
                cleanup: Some(cleanup),
            });
        }
        JournalPresence::Absent => {}
    }
    if matches!(entry_state, FileState::Regular { .. })
        && entry_is_launcher(
            seam,
            request.entry,
            request.launcher,
            launcher_len,
        )
    {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_STATE_INVALID,
            INSTALL_LAUNCHER_STATE_DETAIL,
        ));
    }
    let source: PathBuf;
    let mut expected_version: Option<String> = None;
    let mut slot_run_id = run_id.clone();
    if let Some(stage) = request.stage {
        if !matches!(seam.is_directory(stage), Ok(true)) {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_STAGE_INVALID,
                STAGE_DETAIL_INVALID,
            ));
        }
        let receipt = match read_receipt(stage, seam) {
            Ok(receipt) => receipt,
            Err(ReceiptError::StageInvalid) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_STAGE_INVALID,
                    STAGE_DETAIL_INVALID,
                ));
            }
            Err(ReceiptError::ReceiptInvalid) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_RECEIPT_INVALID,
                    RECEIPT_DETAIL,
                ));
            }
        };
        let candidate = candidate_path(stage);
        let Ok(facts) = seam.hash_file(&candidate, MAX_ARTIFACT_BYTES) else {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_CANDIDATE_INVALID,
                CANDIDATE_DETAIL,
            ));
        };
        if !facts_match(&facts, &receipt.digest, receipt.bytes) {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_DIGEST_MISMATCH,
                DIGEST_DETAIL,
            ));
        }
        source = candidate;
        expected_version = Some(receipt.version);
        slot_run_id = receipt.run_id;
    } else if matches!(entry_state, FileState::Regular { .. }) {
        source = request.entry.to_path_buf();
    } else if let Some(stage) =
        latest_successful_stage(request.state_dir, seam)
    {
        let receipt = match read_receipt(&stage, seam) {
            Ok(receipt) => receipt,
            Err(ReceiptError::StageInvalid) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_STAGE_INVALID,
                    STAGE_DETAIL_INVALID,
                ));
            }
            Err(ReceiptError::ReceiptInvalid) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_RECEIPT_INVALID,
                    RECEIPT_DETAIL,
                ));
            }
        };
        let candidate = candidate_path(&stage);
        let Ok(facts) = seam.hash_file(&candidate, MAX_ARTIFACT_BYTES) else {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_CANDIDATE_INVALID,
                CANDIDATE_DETAIL,
            ));
        };
        if !facts_match(&facts, &receipt.digest, receipt.bytes) {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_DIGEST_MISMATCH,
                DIGEST_DETAIL,
            ));
        }
        source = candidate;
        expected_version = Some(receipt.version);
        slot_run_id = receipt.run_id;
    } else {
        match std::env::current_exe() {
            Ok(current) => source = current,
            Err(_) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_ENTRY_INVALID,
                    INSTALLATION_DETAIL,
                ));
            }
        }
    }
    let Ok(facts) = seam.hash_file(&source, MAX_IMAGE_BYTES) else {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_CANDIDATE_INVALID,
            CANDIDATE_DETAIL,
        ));
    };
    if facts.bytes() == 0 {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_CANDIDATE_INVALID,
            CANDIDATE_DETAIL,
        ));
    };
    if seam.create_dir_all(&images_dir(request.state_dir, &key)).is_err() {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_IMAGE_FAILED,
            IMAGE_FAILED_DETAIL,
        ));
    }
    let destination = image_path(request.state_dir, &key, facts.digest());
    match publish_image(
        seam,
        &source,
        &destination,
        facts.digest(),
        facts.bytes(),
    ) {
        Ok(_) => {}
        Err(PublishError::ImageInvalid) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_IMAGE_INVALID,
                IMAGE_INVALID_DETAIL,
            ));
        }
        Err(PublishError::ImageFailed) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_IMAGE_FAILED,
                IMAGE_FAILED_DETAIL,
            ));
        }
    }
    let health = match prepare_health(request.state_dir, &run_id, seam) {
        Ok(health) => health,
        Err(()) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_HEALTH_FAILED,
                HEALTH_WORKSPACE_DETAIL,
            ));
        }
    };
    let report =
        match seam.health(&destination, &health.workspace, &health.home) {
            Ok(report) => report,
            Err(_) => {
                return Err(install_failure(
                    &run_id,
                    SELF_INSTALL_HEALTH_FAILED,
                    HEALTH_DETAIL,
                ));
            }
        };
    if let Some(expected) = &expected_version {
        if &report.version != expected {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_VERSION_MISMATCH,
                VERSION_DETAIL,
            ));
        }
    }
    if Version::parse(&report.version).is_err() {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_VERSION_MISMATCH,
            VERSION_DETAIL,
        ));
    }
    let journal = Journal {
        installation_key: key.clone(),
        generation: 1,
        current: JournalSlot {
            digest: facts.digest().to_owned(),
            bytes: facts.bytes(),
            version: report.version,
            run_id: slot_run_id,
        },
        rollback: None,
    };
    let Some(journal_bytes) = journal.encode() else {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        ));
    };
    let path = journal_path(request.state_dir, &key);
    match seam.commit_journal(&path, None, &journal_bytes) {
        Ok(()) => {}
        Err(JournalWriteFault::Conflict) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_JOURNAL_CONFLICT,
                JOURNAL_CONFLICT_DETAIL,
            ));
        }
        Err(JournalWriteFault::Failed) => {
            return Err(install_failure(
                &run_id,
                SELF_INSTALL_JOURNAL_FAILED,
                JOURNAL_FAILED_DETAIL,
            ));
        }
    }
    let already = matches!(entry_state, FileState::Regular { .. })
        && entry_is_launcher(
            seam,
            request.entry,
            request.launcher,
            launcher_len,
        );
    if !already
        && seam
            .install_launcher_entry(request.launcher, request.entry)
            .is_err()
    {
        return Err(install_failure(
            &run_id,
            SELF_INSTALL_ENTRY_FAILED,
            INSTALL_ENTRY_FAILED_DETAIL,
        ));
    }
    let cleanup = collect_garbage(request.state_dir, &key, &journal, seam);
    Ok(InstallSuccess {
        image_digest: journal.current.digest,
        image_version: journal.current.version,
        image_run_id: journal.current.run_id,
        entry_installed: !already,
        already_installed: already,
        cleanup: Some(cleanup),
    })
}

enum JournalPresence {
    Absent,
    Invalid,
    Present(Vec<u8>),
}

fn read_journal(
    state_dir: &Path,
    installation_key: &str,
    seam: &dyn ActivateSeam,
) -> JournalPresence {
    match seam.read_bounded(
        &journal_path(state_dir, installation_key),
        MAX_JOURNAL_BYTES,
    ) {
        Ok(None) => JournalPresence::Absent,
        Ok(Some(bytes)) => JournalPresence::Present(bytes),
        Err(_) => JournalPresence::Invalid,
    }
}

enum PublishOutcome {
    Created,
    Reused,
}

enum PublishError {
    ImageInvalid,
    ImageFailed,
}

fn image_matches(
    seam: &dyn ActivateSeam,
    path: &Path,
    digest: &str,
    bytes: u64,
) -> bool {
    matches!(
        seam.hash_file(path, MAX_IMAGE_BYTES),
        Ok(facts) if facts.digest() == digest && facts.bytes() == bytes
    )
}

fn publish_temp_path(destination: &Path) -> Option<PathBuf> {
    let parent = destination.parent()?;
    let name = destination.file_name()?.to_str()?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    Some(parent.join(format!(
        ".{name}.partial-{}-{seconds}-{sequence}",
        std::process::id()
    )))
}

fn publish_image(
    seam: &dyn ActivateSeam,
    source: &Path,
    destination: &Path,
    digest: &str,
    bytes: u64,
) -> Result<PublishOutcome, PublishError> {
    match seam.file_state(destination) {
        Ok(FileState::Absent) => {
            let Some(temporary) = publish_temp_path(destination) else {
                return Err(PublishError::ImageFailed);
            };
            match seam.copy_new(source, &temporary, MAX_IMAGE_BYTES) {
                Ok(facts)
                    if facts.digest() == digest && facts.bytes() == bytes =>
                {
                    match seam.rename_new(&temporary, destination) {
                        Ok(()) => Ok(PublishOutcome::Created),
                        Err(_) => {
                            let reused = image_matches(
                                seam,
                                destination,
                                digest,
                                bytes,
                            );
                            let _ = seam.remove_image(&temporary);
                            if reused {
                                Ok(PublishOutcome::Reused)
                            } else if matches!(
                                seam.file_state(destination),
                                Ok(FileState::Absent)
                            ) {
                                Err(PublishError::ImageFailed)
                            } else {
                                Err(PublishError::ImageInvalid)
                            }
                        }
                    }
                }
                Ok(_) => {
                    let _ = seam.remove_image(&temporary);
                    Err(PublishError::ImageInvalid)
                }
                Err(_) => {
                    let _ = seam.remove_image(&temporary);
                    if image_matches(seam, destination, digest, bytes) {
                        Ok(PublishOutcome::Reused)
                    } else {
                        Err(PublishError::ImageFailed)
                    }
                }
            }
        }
        Ok(FileState::Regular { .. }) => {
            if image_matches(seam, destination, digest, bytes) {
                Ok(PublishOutcome::Reused)
            } else {
                Err(PublishError::ImageInvalid)
            }
        }
        Ok(FileState::Other) | Err(_) => Err(PublishError::ImageFailed),
    }
}

fn prepare_journal_health(
    state_dir: &Path,
    run_id: &str,
    seam: &dyn ActivateSeam,
) -> Result<HealthDirs, ()> {
    prepare_health(state_dir, run_id, seam)
}

#[allow(clippy::too_many_arguments)]
fn activate_pointer(
    request: &ActivateRequest<'_>,
    run_id: &str,
    receipt: BuildReceipt,
    installation_key: &str,
    journal_bytes: &[u8],
    journal: Journal,
    candidate: &Path,
    seam: &dyn ActivateSeam,
) -> Result<ActivateSuccess, ActivateFailure> {
    let Some(next_generation) = journal.generation.checked_add(1) else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_STATE_INVALID,
            JOURNAL_INVALID_DETAIL,
        ));
    };
    if seam
        .create_dir_all(&images_dir(request.state_dir, installation_key))
        .is_err()
    {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_IMAGE_FAILED,
            IMAGE_FAILED_DETAIL,
        ));
    }
    let destination =
        image_path(request.state_dir, installation_key, &receipt.digest);
    match publish_image(
        seam,
        candidate,
        &destination,
        &receipt.digest,
        receipt.bytes,
    ) {
        Ok(_) => {}
        Err(PublishError::ImageInvalid) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_IMAGE_INVALID,
                IMAGE_INVALID_DETAIL,
            ));
        }
        Err(PublishError::ImageFailed) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_IMAGE_FAILED,
                IMAGE_FAILED_DETAIL,
            ));
        }
    }
    let health = match prepare_journal_health(request.state_dir, run_id, seam)
    {
        Ok(health) => health,
        Err(()) => {
            return Err(activate_failure(
                run_id,
                SELF_ACTIVATE_HEALTH_FAILED,
                HEALTH_WORKSPACE_DETAIL,
            ));
        }
    };
    let report =
        match seam.health(&destination, &health.workspace, &health.home) {
            Ok(report) => report,
            Err(_) => {
                return Err(activate_failure(
                    run_id,
                    SELF_ACTIVATE_HEALTH_FAILED,
                    HEALTH_DETAIL,
                ));
            }
        };
    if report.version != receipt.version {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_VERSION_MISMATCH,
            VERSION_DETAIL,
        ));
    }
    let next = Journal {
        installation_key: installation_key.to_owned(),
        generation: next_generation,
        current: JournalSlot {
            digest: receipt.digest.clone(),
            bytes: receipt.bytes,
            version: receipt.version.clone(),
            run_id: receipt.run_id.clone(),
        },
        rollback: Some(journal.current.clone()),
    };
    let Some(next_bytes) = next.encode() else {
        return Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        ));
    };
    let path = journal_path(request.state_dir, installation_key);
    match seam.commit_journal(&path, Some(journal_bytes), &next_bytes) {
        Ok(()) => {
            let cleanup = collect_garbage(
                request.state_dir,
                installation_key,
                &next,
                seam,
            );
            Ok(ActivateSuccess {
                run_id: run_id.to_owned(),
                candidate_digest: receipt.digest,
                previous_digest: journal.current.digest.clone(),
                candidate_version: receipt.version,
                rollback_image: image_file_name(&journal.current.digest),
                cleanup: Some(cleanup),
            })
        }
        Err(JournalWriteFault::Conflict) => Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_CONFLICT,
            JOURNAL_CONFLICT_DETAIL,
        )),
        Err(JournalWriteFault::Failed) => Err(activate_failure(
            run_id,
            SELF_ACTIVATE_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        )),
    }
}

fn rollback_pointer(
    request: &RollbackRequest<'_>,
    run_id: &str,
    installation_key: &str,
    journal_bytes: &[u8],
    journal: Journal,
    seam: &dyn ActivateSeam,
) -> Result<RollbackSuccess, RollbackFailure> {
    let Some(rollback) = journal.rollback.clone() else {
        return Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_MISSING,
            ROLLBACK_MISSING_RECORD_DETAIL,
        ));
    };
    let Some(next_generation) = journal.generation.checked_add(1) else {
        return Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_STATE_INVALID,
            JOURNAL_INVALID_DETAIL,
        ));
    };
    let path =
        image_path(request.state_dir, installation_key, &rollback.digest);
    match seam.file_state(&path) {
        Ok(FileState::Absent) => {
            return Err(rollback_failure(
                run_id,
                SELF_ROLLBACK_MISSING,
                ROLLBACK_MISSING_IMAGE_DETAIL,
            ));
        }
        Ok(FileState::Regular { bytes }) if bytes == rollback.bytes => {}
        Ok(FileState::Regular { .. }) | Ok(FileState::Other) | Err(_) => {
            return Err(rollback_failure(
                run_id,
                SELF_ROLLBACK_IMAGE_INVALID,
                ROLLBACK_IMAGE_DETAIL,
            ));
        }
    }
    let Ok(facts) = seam.hash_file(&path, MAX_IMAGE_BYTES) else {
        return Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_IMAGE_INVALID,
            ROLLBACK_IMAGE_DETAIL,
        ));
    };
    if facts.digest() != rollback.digest || facts.bytes() != rollback.bytes {
        return Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_DIGEST_MISMATCH,
            ROLLBACK_DIGEST_DETAIL,
        ));
    }
    let health = match prepare_journal_health(request.state_dir, run_id, seam)
    {
        Ok(health) => health,
        Err(()) => {
            return Err(rollback_failure(
                run_id,
                SELF_ROLLBACK_HEALTH_FAILED,
                ROLLBACK_WORKSPACE_DETAIL,
            ));
        }
    };
    match seam.health(&path, &health.workspace, &health.home) {
        Ok(report) if report.version == rollback.version => {}
        Ok(_) | Err(_) => {
            return Err(rollback_failure(
                run_id,
                SELF_ROLLBACK_HEALTH_FAILED,
                ROLLBACK_JOURNAL_HEALTH_DETAIL,
            ));
        }
    }
    let next = Journal {
        installation_key: installation_key.to_owned(),
        generation: next_generation,
        current: rollback.clone(),
        rollback: None,
    };
    let Some(next_bytes) = next.encode() else {
        return Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        ));
    };
    let journal_path = journal_path(request.state_dir, installation_key);
    match seam.commit_journal(&journal_path, Some(journal_bytes), &next_bytes)
    {
        Ok(()) => Ok(RollbackSuccess {
            run_id: run_id.to_owned(),
            restored_digest: rollback.digest,
            failed_image: None,
        }),
        Err(JournalWriteFault::Conflict) => Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_JOURNAL_CONFLICT,
            JOURNAL_CONFLICT_DETAIL,
        )),
        Err(JournalWriteFault::Failed) => Err(rollback_failure(
            run_id,
            SELF_ROLLBACK_JOURNAL_FAILED,
            JOURNAL_FAILED_DETAIL,
        )),
    }
}

fn is_content_addressed_image_name(name: &str) -> bool {
    let suffix = std::env::consts::EXE_SUFFIX;
    let Some(digest) = name.strip_suffix(suffix) else {
        return false;
    };
    is_sha256_hex(digest)
}

fn is_publish_temp_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('.') else {
        return false;
    };
    let Some((image_name, nonce)) = rest.split_once(".partial-") else {
        return false;
    };
    !nonce.is_empty()
        && nonce.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-')
        && is_content_addressed_image_name(image_name)
}

fn collect_garbage(
    state_dir: &Path,
    installation_key: &str,
    journal: &Journal,
    seam: &dyn ActivateSeam,
) -> CleanupReport {
    let directory = images_dir(state_dir, installation_key);
    let Ok(entries) = seam.list_images(&directory) else {
        return CleanupReport { removed: 0, failed: 0, complete: false };
    };
    let mut keep = std::collections::BTreeSet::new();
    keep.insert(image_file_name(&journal.current.digest));
    if let Some(slot) = &journal.rollback {
        keep.insert(image_file_name(&slot.digest));
    }
    let mut removed = 0usize;
    let mut failed = 0usize;
    let mut paths = entries;
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str)
        else {
            failed += 1;
            continue;
        };
        if keep.contains(name)
            || (!is_content_addressed_image_name(name)
                && !is_publish_temp_name(name))
        {
            continue;
        }
        match seam.file_state(&path) {
            Ok(FileState::Regular { .. }) => {
                if seam.remove_image(&path).is_ok() {
                    removed += 1;
                } else {
                    failed += 1;
                }
            }
            Ok(FileState::Other) | Err(_) => failed += 1,
            Ok(FileState::Absent) => {}
        }
    }
    CleanupReport { removed, failed, complete: true }
}

fn bounded_line(line: String) -> String {
    if line.len() <= MAX_SUMMARY_LINE_BYTES {
        return line;
    }
    let mut cut = MAX_SUMMARY_LINE_BYTES.saturating_sub(3);
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &line[..cut])
}

fn generate_run_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("run-{seconds}-{}-{sequence}", std::process::id())
}
