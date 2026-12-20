//! Activation, rollback, and launcher installation for the self-update loop.
//!
//! A launcher-owned installation keeps content-addressed images and a bounded
//! journal under `<state>/self/installations/<key>/`. `siralos self activate`
//! validates a successful self-build stage, publishes the candidate image
//! exclusively, health-checks it at its final path, and commits generation + 1
//! through one journal compare-and-swap (`current = candidate`, `rollback = old
//! current`). `siralos self rollback` validates and health-checks the recorded
//! rollback image and commits it back as current. Neither command renames or
//! deletes an installed executable, and the launcher entry is never replaced.
//!
//! Plain entries without a launcher installation journal are unmanaged. They
//! are refused with a typed, bounded, path-free failure that tells the user to
//! migrate once with `siralos self install --entry <path>`. There is no legacy
//! rename-aside activation, rollback, staging, or installation-record path.
//! Existing `installation-<key>.json` files from that retired format are never
//! read or written and are left untouched on disk.
//!
//! `siralos self install --entry <path>` installs a fresh launcher entry or
//! migrates a plain entry: it publishes the initial content-addressed image,
//! health-checks it, commits generation 1 of the journal, writes the launcher
//! into the entry atomically, and collects unreferenced images. `self build`
//! and `/self-rebuild` reuse the same activation path; a refusal leaves the
//! journal unchanged and reopens the last generation.
//!
//! External effects are behind [ActivateSeam] so the failure paths are
//! exercised hermetically; [HostSeam] is the production seam.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use siralos_core::version::Version;

use crate::self_build::{
    MAX_ARTIFACT_BYTES, RECORD_FILE, bounded_line, candidate_path,
    generate_run_id,
};
mod effects;
mod fields;
mod journal;
pub mod launch;
#[cfg(test)]
mod launch_tests;
#[cfg(test)]
mod pointer_tests;
#[cfg(test)]
mod tests;

use fields::{is_plain_file_name, is_safe_run_id, is_sha256_hex};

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
/// journal identifies the key by its canonical entry path. `None` when the
/// candidate digest is not a SHA-256, the installation path has no file name,
/// or the target is not a launcher-owned entry with an installation journal.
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
    None
}

/// The candidate could not be read or does not match the build receipt.
pub const SELF_ACTIVATE_DIGEST_MISMATCH: &str =
    "SELF_ACTIVATE_DIGEST_MISMATCH";
/// The candidate failed a health check before publication or activation.
pub const SELF_ACTIVATE_HEALTH_FAILED: &str = "SELF_ACTIVATE_HEALTH_FAILED";
/// The candidate reported a different version than its receipt.
pub const SELF_ACTIVATE_VERSION_MISMATCH: &str =
    "SELF_ACTIVATE_VERSION_MISMATCH";
/// The installed or explicit path is not a regular executable file.
pub const SELF_ACTIVATE_INSTALLATION_INVALID: &str =
    "SELF_ACTIVATE_INSTALLATION_INVALID";
/// The entry has no launcher installation journal and must be migrated once.
pub const SELF_ACTIVATE_INSTALLATION_UNMANAGED: &str =
    "SELF_ACTIVATE_INSTALLATION_UNMANAGED";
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
/// The installation journal could not be parsed or does not match the entry.
pub const SELF_ACTIVATE_STATE_INVALID: &str = "SELF_ACTIVATE_STATE_INVALID";
/// The content-addressed image exists with different bytes or digest.
pub const SELF_ACTIVATE_IMAGE_INVALID: &str = "SELF_ACTIVATE_IMAGE_INVALID";
/// The candidate image could not be published into the installation root.
pub const SELF_ACTIVATE_IMAGE_FAILED: &str = "SELF_ACTIVATE_IMAGE_FAILED";
/// The installation journal could not be written.
pub const SELF_ACTIVATE_JOURNAL_FAILED: &str = "SELF_ACTIVATE_JOURNAL_FAILED";
/// The installation journal changed after it was read; nothing was replaced.
pub const SELF_ACTIVATE_JOURNAL_CONFLICT: &str =
    "SELF_ACTIVATE_JOURNAL_CONFLICT";

/// No rollback image is recorded or the recorded image is missing.
pub const SELF_ROLLBACK_MISSING: &str = "SELF_ROLLBACK_MISSING";
/// The installation journal could not be parsed or does not match the entry.
pub const SELF_ROLLBACK_STATE_INVALID: &str = "SELF_ROLLBACK_STATE_INVALID";
/// The recorded rollback image is not a regular file.
pub const SELF_ROLLBACK_IMAGE_INVALID: &str = "SELF_ROLLBACK_IMAGE_INVALID";
/// The rollback image bytes do not match the recorded digest.
pub const SELF_ROLLBACK_DIGEST_MISMATCH: &str =
    "SELF_ROLLBACK_DIGEST_MISMATCH";
/// The installation path or run id is not valid.
pub const SELF_ROLLBACK_INSTALLATION_INVALID: &str =
    "SELF_ROLLBACK_INSTALLATION_INVALID";
/// The entry has no launcher installation journal and must be migrated once.
pub const SELF_ROLLBACK_INSTALLATION_UNMANAGED: &str =
    "SELF_ROLLBACK_INSTALLATION_UNMANAGED";
/// The restored rollback image failed its health check.
pub const SELF_ROLLBACK_HEALTH_FAILED: &str = "SELF_ROLLBACK_HEALTH_FAILED";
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
const MIGRATION_DETAIL: &str = "the entry is not launcher-managed; migrate it once with `siralos self install --entry <path>`";
const JOURNAL_INVALID_DETAIL: &str = "the installation journal is not valid";
const IMAGE_INVALID_DETAIL: &str =
    "the content-addressed image does not match its digest";
const IMAGE_FAILED_DETAIL: &str = "the candidate image could not be published";
const JOURNAL_FAILED_DETAIL: &str =
    "the installation journal could not be written";
const JOURNAL_CONFLICT_DETAIL: &str =
    "the installation journal changed concurrently";
const ROLLBACK_JOURNAL_HEALTH_DETAIL: &str = "the recorded rollback image failed its health check and the journal was not changed";
const INSTALL_RUNNING_DETAIL: &str = "the entry is the running executable";
const INSTALL_LAUNCHER_DETAIL: &str =
    "the launcher binary is missing or not a regular file";
const INSTALL_STATE_DETAIL: &str = "the installation state is not valid";
const INSTALL_ENTRY_FAILED_DETAIL: &str =
    "the launcher could not be written to the entry";
const INSTALL_LAUNCHER_STATE_DETAIL: &str =
    "the entry already holds the launcher but no installation journal exists";

const ROLLBACK_MISSING_SLOT_DETAIL: &str = "no rollback image is recorded";
const ROLLBACK_MISSING_IMAGE_DETAIL: &str =
    "the recorded rollback image is missing";
const ROLLBACK_IMAGE_DETAIL: &str =
    "the recorded rollback image is not a regular file";
const ROLLBACK_DIGEST_DETAIL: &str =
    "the rollback image does not match the recorded digest";
const ROLLBACK_INSTALLATION_DETAIL: &str =
    "the installation path is not a regular file";
const ROLLBACK_WORKSPACE_DETAIL: &str =
    "the rollback health workspace could not be prepared";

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
    cleanup: CleanupReport,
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

    /// The previous image file name recorded as the journal's rollback slot.
    #[must_use]
    pub fn rollback_image(&self) -> &str {
        &self.rollback_image
    }

    /// The image garbage-collection outcome.
    #[must_use]
    pub fn cleanup(&self) -> CleanupReport {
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
        line.push_str(", cleanup ");
        line.push_str(&self.cleanup.summary_fragment());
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

    /// The one bounded, path-free summary line.
    #[must_use]
    pub fn summary_line(&self) -> String {
        bounded_line(format!(
            "siralos: self rollback ok: run {}, restored sha256 {}",
            self.run_id, self.restored_digest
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

fn facts_match(facts: &FileFacts, digest: &str, bytes: u64) -> bool {
    facts.digest() == digest && facts.bytes() == bytes
}

/// Activate one successful self-built candidate over a launcher-owned
/// installation.
///
/// The candidate receipt and bytes are validated, the entry must have a valid
/// installation journal, and the candidate image is published and
/// health-checked at its final path before one journal compare-and-swap
/// commits generation + 1. A plain entry without a journal is refused with
/// [SELF_ACTIVATE_INSTALLATION_UNMANAGED] and is never modified.
///
/// # Errors
///
/// Returns [ActivateFailure] with a typed, path-free code when the stage,
/// receipt, candidate, health check, entry, journal, image, or commit refuses
/// or fails.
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
    if plain_file_name(request.installation).is_none() {
        return Err(activate_failure(
            &run_id,
            SELF_ACTIVATE_INSTALLATION_INVALID,
            INSTALLATION_DETAIL,
        ));
    }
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
    let (journal_bytes, journal) =
        match read_journal(request.state_dir, &installation_key, seam) {
            JournalPresence::Absent => {
                if image_origin.is_some() {
                    return Err(activate_failure(
                        &run_id,
                        SELF_ACTIVATE_STATE_INVALID,
                        JOURNAL_INVALID_DETAIL,
                    ));
                }
                return Err(activate_failure(
                    &run_id,
                    SELF_ACTIVATE_INSTALLATION_UNMANAGED,
                    MIGRATION_DETAIL,
                ));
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
                (journal_bytes, journal)
            }
        };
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
    activate_pointer(
        request,
        &run_id,
        receipt,
        &installation_key,
        &journal_bytes,
        journal,
        &candidate,
        seam,
    )
}

/// Roll back one launcher-owned installation to its recorded rollback image.
///
/// The journal's recorded rollback image is validated and health-checked at its
/// content-addressed path before one journal compare-and-swap commits it as
/// current and clears the rollback slot. A plain entry without a journal is
/// refused with [SELF_ROLLBACK_INSTALLATION_UNMANAGED] and is never modified.
///
/// # Errors
///
/// Returns [RollbackFailure] with a typed, path-free code when the entry or
/// journal, recorded rollback image, health check, or journal commit refuses
/// or fails.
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
    if plain_file_name(request.installation).is_none() {
        return Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_INSTALLATION_INVALID,
            ROLLBACK_INSTALLATION_DETAIL,
        ));
    }
    let installation_key = if let Some(key) = image_origin.as_ref() {
        key.clone()
    } else {
        let Ok(key) = seam.installation_key(request.installation) else {
            return Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_INSTALLATION_INVALID,
                ROLLBACK_INSTALLATION_DETAIL,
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
            Err(rollback_failure(
                &run_id,
                SELF_ROLLBACK_INSTALLATION_UNMANAGED,
                MIGRATION_DETAIL,
            ))
        }
        JournalPresence::Invalid => Err(rollback_failure(
            &run_id,
            SELF_ROLLBACK_STATE_INVALID,
            JOURNAL_INVALID_DETAIL,
        )),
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
            rollback_pointer(
                request,
                &run_id,
                &installation_key,
                &journal_bytes,
                journal,
                seam,
            )
        }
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
    let health = match prepare_health(request.state_dir, run_id, seam) {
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
                cleanup,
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
            ROLLBACK_MISSING_SLOT_DETAIL,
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
    let health = match prepare_health(request.state_dir, run_id, seam) {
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
