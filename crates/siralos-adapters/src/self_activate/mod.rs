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
mod record;
#[cfg(test)]
mod tests;

use record::{
    InstallationRecord, InstallationStatus, installation_record_path,
    is_plain_file_name, is_safe_run_id, is_sha256_hex,
};

pub use effects::{ActivateSeam, FileFacts, FileState, HostSeam};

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

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: self activate ok: run {}, version {}, installed sha256 {}, previous sha256 {}, rollback {}",
            self.run_id,
            self.candidate_version,
            self.candidate_digest,
            self.previous_digest,
            self.rollback_image
        ))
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
    let Some(installed_file) = plain_file_name(request.installation) else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    };
    let Ok(installation_key) = seam.installation_key(request.installation)
    else {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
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
    if !matches!(
        seam.file_state(request.installation),
        Ok(FileState::Regular { .. })
    ) {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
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
    let Some(installed_file) = plain_file_name(request.installation) else {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_INSTALLATION_INVALID,
            ROLLBACK_INSTALLATION_DETAIL,
        ));
    };
    let Ok(installation_key) = seam.installation_key(request.installation)
    else {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_MISSING,
            ROLLBACK_MISSING_RECORD_DETAIL,
        ));
    };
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
