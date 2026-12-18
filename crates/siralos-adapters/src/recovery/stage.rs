//! Exact staging of a candidate module tree, its crate source, and a
//! known-good restore (item 5, slice S2).
//!
//! A stage has up to three sides under one stage root:
//!
//! - `candidate/` is a no-follow copy of the installed module folder the
//!   workspace declaration names (`[modules.<id>].path`): the component, the
//!   module manifest, and whatever else the installed folder carries. It is
//!   written at the module's workspace-relative path and it is the install
//!   target, not a build input.
//! - `source/` is a no-follow copy of the crate tree the declared build
//!   inputs are relative to. Those inputs are crate-relative
//!   (`Cargo.toml`, `Cargo.lock`, `src/...`, `wit/...`), so the installed
//!   module folder cannot satisfy them; this side is what slice S4 builds.
//!   It exists exactly when the module declares a build, and a declared build
//!   without a source root is refused rather than staged without its inputs.
//! - `known-good/` is restored from the stored bytes only: the component and
//!   the module manifest are byte-exact, while the workspace declaration is
//!   re-rendered in the current schema and the advisory lock is re-derived as
//!   schema version 4. The historical declaration and lock bytes are recorded
//!   as provenance, never as expectations.
//!
//! Each side carries `stage-manifest.json`: a sorted list of every staged
//! regular file with its side-relative path, byte length, and SHA-256, plus a
//! canonical digest over that list. A candidate entry keeps the module's
//! workspace-relative path (for example
//! `plugins/rust-outline/module-manifest.toml`); a source entry is relative
//! to the crate source root (for example `Cargo.toml`), which is exactly the
//! form a declared build input uses. The manifest describes the payload, so it
//! never lists itself. Every side's manifest is produced by a second hash pass
//! over the copied tree, never from the copy buffers, so it describes exactly
//! what reached the disk.
//!
//! The whole stage is built in a unique sibling directory and published with
//! one rename. Every refusal therefore leaves no stage root behind: the
//! temporary directory is removed on drop, and the final path either does not
//! exist or holds a complete, manifested stage.
//!
//! Nothing here spawns, builds, or launches anything. The module folder and
//! the crate source are read, the stored known-good bytes are read, and the
//! stage directory is written; that is the whole surface.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, WorkspaceLock, create_workspace_lock_v4,
};
use siralos_core::identity::{canonicalize_json, sha256_hex};
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};
use siralos_core::workspace::path::validate_relative_path;

use crate::lockfile::{
    MAX_SIRALOS_LOCK_BYTES, load_workspace_lock, render_workspace_lock,
};
use crate::module::manifest::{
    BuildDeclaration, ModuleDeclaration, load_manifest,
    load_module_declarations,
};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};
use crate::workspace_config::{
    WorkspaceDocumentLoad, parse_workspace_document_bytes,
};

/// The stage manifest file name under each side directory.
pub const STAGE_MANIFEST_FILE: &str = "stage-manifest.json";
/// The stage manifest schema version written by this build.
pub const STAGE_MANIFEST_SCHEMA_VERSION: u64 = 1;
/// The candidate side directory name under the stage root.
pub const CANDIDATE_SIDE: &str = "candidate";
/// The crate source side directory name under the stage root.
///
/// This side exists exactly when the declared module carries a build block.
pub const SOURCE_SIDE: &str = "source";
/// The known-good side directory name under the stage root.
pub const KNOWN_GOOD_SIDE: &str = "known-good";
/// The workspace declaration file name.
pub const DECLARATION_FILE: &str = "siralos.toml";
/// The workspace advisory lock file name.
pub const LOCK_FILE: &str = "siralos.lock";
/// The module manifest file name inside a module directory.
pub const MODULE_MANIFEST_FILE: &str = "module-manifest.toml";

/// Maximum regular files in one staged side.
pub const MAX_STAGE_FILES: usize = 4096;
/// Maximum bytes of one staged side-relative path.
pub const MAX_STAGE_PATH_BYTES: usize = 256;
/// Maximum bytes of one staged file (the component bound).
pub const MAX_STAGE_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum total bytes in one staged side.
pub const MAX_STAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum directory depth walked in one staged tree.
pub const MAX_STAGE_DEPTH: usize = 64;
/// Maximum bytes accepted for the workspace declaration.
pub const MAX_DECLARATION_BYTES: usize = 1024 * 1024;

const MANIFEST_DIGEST_DOMAIN: &str = "RecoveryStageManifest";
pub(crate) const DECLARED_INPUTS_DIGEST_DOMAIN: &str =
    "RecoveryDeclaredInputs";
const NUL_FIELD: char = '\u{0}';
const NEWLINE: char = '\u{a}';
const BACKSLASH: char = '\u{5c}';

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn stage_declaration_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StageDeclarationInvalid, detail)
}

fn stage_inside() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageInsideRepository,
        "the stage root is inside the repository, the workspace, or the module tree",
    )
}

fn stage_collision() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageCollision,
        "the stage root already exists, so two stages would collide",
    )
}

fn stage_path_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StagePathInvalid, detail)
}

fn stage_entry_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageEntryInvalid,
        "a staged entry is a symlink, a junction, or not a regular file",
    )
}

fn stage_case_collision() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageCaseCollision,
        "two staged paths differ only by case",
    )
}

fn stage_bounds() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageBounds,
        "the stage exceeds its file, path, depth, or byte bound",
    )
}

fn stage_io() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageIo,
        "the stage could not be created, written, or published",
    )
}

fn restore_failed(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::KnownGoodRestoreFailed, detail)
}

fn component_mismatch() -> RecoveryRefusal {
    refusal(
        RefusalCode::ComponentDigestMismatch,
        "the component bytes do not match the module manifest, the declaration, or the lock",
    )
}

fn undeclared_build_file() -> RecoveryRefusal {
    refusal(
        RefusalCode::CandidateUndeclaredBuildFile,
        "the candidate carries a build-affecting file the declaration does not name",
    )
}

fn declared_input_mismatch() -> RecoveryRefusal {
    refusal(
        RefusalCode::CandidateDeclaredInputMismatch,
        "a declared build input is missing from the staged crate source or has a different digest",
    )
}

fn staged_manifest_mismatch(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::CandidateManifestMismatch, detail)
}
/// One staged regular file: its side-relative path, byte length, SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageEntry {
    path: String,
    bytes: u64,
    sha256: String,
}

impl StageEntry {
    /// The side-relative path, using `/` as its only separator.
    ///
    /// A candidate entry keeps the module's workspace-relative path; a
    /// source entry is relative to the crate source root, which is the form
    /// a declared build input uses; a known-good root entry is named from the
    /// known-good side root.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The exact byte length on disk.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The SHA-256 of the exact bytes on disk.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// One side of a published stage: its entries and canonical manifest digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSide {
    side: &'static str,
    module_id: String,
    entries: Vec<StageEntry>,
    manifest_digest: String,
}

impl StagedSide {
    /// The side name written into the manifest document.
    #[must_use]
    pub fn side(&self) -> &'static str {
        self.side
    }

    /// Every staged regular file, sorted by side-relative path.
    #[must_use]
    pub fn entries(&self) -> &[StageEntry] {
        &self.entries
    }

    /// The canonical digest over the sorted entry list.
    #[must_use]
    pub fn manifest_digest(&self) -> &str {
        &self.manifest_digest
    }

    /// The canonical manifest document this side writes to disk.
    #[must_use]
    pub fn manifest_document(&self) -> String {
        let entries: Vec<serde_json::Value> = self
            .entries
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "path": entry.path,
                    "bytes": entry.bytes,
                    "sha256": entry.sha256,
                })
            })
            .collect();
        let document = serde_json::json!({
            "schemaVersion": STAGE_MANIFEST_SCHEMA_VERSION,
            "side": self.side,
            "moduleId": self.module_id,
            "entries": entries,
            "manifestDigest": self.manifest_digest,
        });
        let mut text = canonicalize_json(&document);
        text.push(NEWLINE);
        text
    }
}

/// The published result of one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedRecovery {
    candidate: StagedSide,
    source: Option<StagedSide>,
    known_good: StagedSide,
    declared_inputs_digest: String,
    declaration_digest: String,
    lock_digest: String,
    historical_declaration_digest: String,
    historical_lock_digest: String,
    module_manifest_digest: String,
    component_digest: String,
    dropped_top_level_keys: Vec<String>,
    dropped_module_ids: Vec<String>,
}

impl StagedRecovery {
    /// The candidate side.
    #[must_use]
    pub fn candidate(&self) -> &StagedSide {
        &self.candidate
    }

    /// The crate source side, when the module declares a build.
    ///
    /// Its entries are relative to the crate source root, which is the root
    /// the declared build inputs are relative to.
    #[must_use]
    pub fn source(&self) -> Option<&StagedSide> {
        self.source.as_ref()
    }

    /// The known-good side.
    #[must_use]
    pub fn known_good(&self) -> &StagedSide {
        &self.known_good
    }

    /// The canonical digest over the declared build inputs.
    #[must_use]
    pub fn declared_inputs_digest(&self) -> &str {
        &self.declared_inputs_digest
    }

    /// The SHA-256 of the restored current-schema declaration.
    #[must_use]
    pub fn declaration_digest(&self) -> &str {
        &self.declaration_digest
    }

    /// The SHA-256 of the re-derived schema version 4 lock file.
    #[must_use]
    pub fn lock_digest(&self) -> &str {
        &self.lock_digest
    }

    /// The SHA-256 of the stored declaration bytes (provenance only).
    #[must_use]
    pub fn historical_declaration_digest(&self) -> &str {
        &self.historical_declaration_digest
    }

    /// The SHA-256 of the stored lock bytes (provenance only).
    #[must_use]
    pub fn historical_lock_digest(&self) -> &str {
        &self.historical_lock_digest
    }

    /// The SHA-256 of the byte-exact restored module manifest.
    #[must_use]
    pub fn module_manifest_digest(&self) -> &str {
        &self.module_manifest_digest
    }

    /// The SHA-256 of the restored component bytes.
    #[must_use]
    pub fn component_digest(&self) -> &str {
        &self.component_digest
    }

    /// The top-level declaration keys the current schema no longer accepts.
    #[must_use]
    pub fn dropped_top_level_keys(&self) -> &[String] {
        &self.dropped_top_level_keys
    }

    /// The sibling modules removed from the narrowed declaration.
    #[must_use]
    pub fn dropped_module_ids(&self) -> &[String] {
        &self.dropped_module_ids
    }
}

/// One staging request.
///
/// The workspace root supplies the declaration, the module manifest, the
/// component, and the lock. The repository root is used only by the
/// containment guard and may be absent when the workspace is not a repository.
/// The stage root must be an absolute path outside both.
///
/// The crate source root is required exactly when the declared module carries
/// a build block: the declared inputs are relative to that root, and the
/// installed module folder cannot supply them.
#[derive(Debug, Clone, Copy)]
pub struct StageRequest<'a> {
    workspace: &'a Path,
    repository: Option<&'a Path>,
    module_id: &'a str,
    stage: &'a Path,
    source: Option<&'a Path>,
}

impl<'a> StageRequest<'a> {
    /// Build one staging request.
    #[must_use]
    pub fn new(
        workspace: &'a Path,
        repository: Option<&'a Path>,
        module_id: &'a str,
        stage: &'a Path,
    ) -> Self {
        Self { workspace, repository, module_id, stage, source: None }
    }

    /// Name the crate tree the declared build inputs are relative to.
    #[must_use]
    pub fn with_source(mut self, source: &'a Path) -> Self {
        self.source = Some(source);
        self
    }
}

/// One bounded regular-file read with a typed refusal.
fn read_bounded(
    path: &Path,
    max_bytes: usize,
    too_large: &'static str,
    unreadable: &'static str,
) -> Result<Vec<u8>, RecoveryRefusal> {
    match read_complete_file_bounded(path, max_bytes) {
        BoundedFileRead::Complete(bytes) => Ok(bytes),
        BoundedFileRead::TooLarge => Err(restore_failed(too_large)),
        BoundedFileRead::NotReadable => Err(restore_failed(unreadable)),
        BoundedFileRead::IoError(_) => Err(restore_failed(unreadable)),
    }
}

/// Write one new file, refusing to replace anything that already exists.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), RecoveryRefusal> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| stage_io())?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| stage_io())?;
    file.write_all(bytes).map_err(|_| stage_io())
}

/// Canonicalize one directory, refusing a link, a junction, or a
/// non-directory.
///
/// The final component is lstat-checked before canonicalization. An
/// intermediate reparse point is resolved by canonicalization; every caller
/// then checks the resolved directory against the workspace root, so a link
/// that escapes the workspace is refused there.
pub(crate) fn canonical_directory(
    path: &Path,
) -> Result<PathBuf, RecoveryRefusal> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| stage_path_invalid("the named directory is missing"))?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(stage_path_invalid(
            "the named directory is a link or not a directory",
        ));
    }
    fs::canonicalize(path)
        .map_err(|_| stage_path_invalid("the named directory is unreadable"))
}

/// Find the nearest ancestor that holds a `.git` entry.
///
/// The repository root is only a containment guard input: staging refuses a
/// stage root inside it. A workspace outside any repository has no repository
/// guard.
#[must_use]
pub fn find_repository_root(workspace: &Path) -> Option<PathBuf> {
    workspace
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Resolve a stage argument against one workspace and normalize it lexically.
///
/// An absolute path is normalized; a relative path is resolved against the
/// workspace root. The result is still subject to every stage guard, so a
/// resolved path inside the workspace is refused exactly like an absolute one.
#[must_use]
pub fn resolve_stage_argument(workspace: &Path, stage: &Path) -> PathBuf {
    let base = if stage.is_absolute() {
        stage.to_path_buf()
    } else {
        workspace.join(stage)
    };
    let mut resolved = PathBuf::new();
    for component in base.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Whether one canonical path is the root or sits below it.
pub(crate) fn is_within(path: &Path, root: &Path) -> bool {
    let path_components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let root_components: Vec<String> = root
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if path_components.len() < root_components.len() {
        return false;
    }
    path_components
        .iter()
        .zip(root_components.iter())
        .all(|(left, right)| same_component(left, right))
}

fn same_component(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

/// The pending stage directory, removed on drop unless it was published.
struct PendingStage {
    path: PathBuf,
    committed: bool,
}

impl PendingStage {
    fn create(parent: &Path) -> Result<Self, RecoveryRefusal> {
        for attempt in 0..64u32 {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let path = parent.join(format!(
                ".siralos-stage-{}-{attempt}-{nonce}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, committed: false }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                }
                Err(_) => return Err(stage_io()),
            }
        }
        Err(stage_io())
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn commit(mut self, final_path: &Path) -> Result<(), RecoveryRefusal> {
        if fs::symlink_metadata(final_path).is_ok() {
            return Err(stage_collision());
        }
        match fs::rename(&self.path, final_path) {
            Ok(()) => {
                self.committed = true;
                Ok(())
            }
            Err(_) => {
                if fs::symlink_metadata(final_path).is_ok() {
                    Err(stage_collision())
                } else {
                    Err(stage_io())
                }
            }
        }
    }
}

impl Drop for PendingStage {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Re-walk one published stage side and return its canonical manifest digest.
///
/// The digest is recomputed from the bytes on disk with the same walk, entry
/// form, and domain the stage wrote, so a side that changed after publication
/// has a different digest. Nothing here trusts the side's own manifest file.
///
/// # Errors
///
/// Returns every [walk_regular_files] refusal, the stage's byte and entry
/// bounds, and RECOVERY_STAGE_IO when a file cannot be read.
pub fn published_side_digest(
    side_root: &Path,
) -> Result<String, RecoveryRefusal> {
    let files = walk_regular_files(side_root, "")?;
    let mut entries = Vec::with_capacity(files.len());
    for (path, full_path) in files {
        let (bytes, sha256) = hash_regular_file(&full_path)?;
        entries.push(StageEntry { path, bytes, sha256 });
    }
    Ok(manifest_digest(&entries))
}

/// Walk one tree and return every regular file, sorted by manifest path.
///
/// Directories are traversed without following links; a symlink, a junction,
/// or any other non-regular entry is refused. Names must be UTF-8 and the
/// manifest path must be a bounded, canonical relative path. Two paths that
/// differ only by case are refused.
pub(crate) fn walk_regular_files(
    root: &Path,
    prefix: &str,
) -> Result<Vec<(String, PathBuf)>, RecoveryRefusal> {
    let mut files = Vec::new();
    let mut folded: BTreeMap<String, String> = BTreeMap::new();
    walk_directory(root, prefix, 0, &mut files, &mut folded)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

fn walk_directory(
    directory: &Path,
    prefix: &str,
    depth: usize,
    files: &mut Vec<(String, PathBuf)>,
    folded: &mut BTreeMap<String, String>,
) -> Result<(), RecoveryRefusal> {
    if depth > MAX_STAGE_DEPTH {
        return Err(stage_bounds());
    }
    let mut children: Vec<fs::DirEntry> = fs::read_dir(directory)
        .map_err(|_| stage_io())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| stage_io())?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let name = child.file_name();
        let name = name.to_str().ok_or_else(|| {
            stage_path_invalid("a staged entry name is not valid UTF-8")
        })?;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains(BACKSLASH)
            || name.contains(NUL_FIELD)
        {
            return Err(stage_path_invalid(
                "a staged entry name is not a plain path component",
            ));
        }
        let manifest_path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if manifest_path.len() > MAX_STAGE_PATH_BYTES {
            return Err(stage_bounds());
        }
        validate_relative_path(&manifest_path).map_err(|_| {
            stage_path_invalid("a staged entry path is not relative")
        })?;
        let entry_path = child.path();
        let metadata =
            fs::symlink_metadata(&entry_path).map_err(|_| stage_io())?;
        if is_link_or_reparse(&metadata) {
            return Err(stage_entry_invalid());
        }
        if metadata.is_dir() {
            walk_directory(
                &entry_path,
                &manifest_path,
                depth + 1,
                files,
                folded,
            )?;
            continue;
        }
        if !metadata.is_file() {
            return Err(stage_entry_invalid());
        }
        let folded_path = manifest_path.to_lowercase();
        if let Some(existing) = folded.get(&folded_path) {
            if existing != &manifest_path {
                return Err(stage_case_collision());
            }
        }
        folded.insert(folded_path, manifest_path.clone());
        if files.len() >= MAX_STAGE_FILES {
            return Err(stage_bounds());
        }
        files.push((manifest_path, entry_path));
    }
    Ok(())
}

/// Read and hash one regular file under the stage byte bound.
fn hash_regular_file(path: &Path) -> Result<(u64, String), RecoveryRefusal> {
    match read_complete_file_bounded(path, MAX_STAGE_FILE_BYTES) {
        BoundedFileRead::Complete(bytes) => {
            let digest = sha256_hex(&bytes);
            Ok((bytes.len() as u64, digest))
        }
        BoundedFileRead::TooLarge => Err(stage_bounds()),
        BoundedFileRead::NotReadable => Err(stage_entry_invalid()),
        BoundedFileRead::IoError(_) => Err(stage_io()),
    }
}

/// Copy every regular file of one tree, preserving the manifest path, and
/// return the first-pass entries.
fn copy_regular_files(
    source_root: &Path,
    destination_root: &Path,
    prefix: &str,
) -> Result<Vec<StageEntry>, RecoveryRefusal> {
    let files = walk_regular_files(source_root, prefix)?;
    let mut entries = Vec::with_capacity(files.len());
    let mut total: u64 = 0;
    for (manifest_path, source) in files {
        let bytes =
            match read_complete_file_bounded(&source, MAX_STAGE_FILE_BYTES) {
                BoundedFileRead::Complete(bytes) => bytes,
                BoundedFileRead::TooLarge => return Err(stage_bounds()),
                BoundedFileRead::NotReadable => {
                    return Err(stage_entry_invalid());
                }
                BoundedFileRead::IoError(_) => return Err(stage_io()),
            };
        total =
            total.checked_add(bytes.len() as u64).ok_or_else(stage_bounds)?;
        if total > MAX_STAGE_TOTAL_BYTES {
            return Err(stage_bounds());
        }
        let digest = sha256_hex(&bytes);
        let destination = normalize_relative(destination_root, &manifest_path);
        write_new(&destination, &bytes)?;
        entries.push(StageEntry {
            path: manifest_path,
            bytes: bytes.len() as u64,
            sha256: digest,
        });
    }
    Ok(entries)
}

/// Hash every regular file of one tree into stage entries.
fn hash_regular_files(
    root: &Path,
    prefix: &str,
) -> Result<Vec<StageEntry>, RecoveryRefusal> {
    let files = walk_regular_files(root, prefix)?;
    let mut entries = Vec::with_capacity(files.len());
    let mut total: u64 = 0;
    for (manifest_path, path) in files {
        let (bytes, digest) = hash_regular_file(&path)?;
        total = total.checked_add(bytes).ok_or_else(stage_bounds)?;
        if total > MAX_STAGE_TOTAL_BYTES {
            return Err(stage_bounds());
        }
        entries.push(StageEntry {
            path: manifest_path,
            bytes,
            sha256: digest,
        });
    }
    Ok(entries)
}

/// Join one validated relative path under a root with `/` separators.
fn normalize_relative(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in relative.split('/') {
        if !component.is_empty() && component != "." {
            path.push(component);
        }
    }
    path
}

/// The canonical digest over a sorted list of fields.
pub(crate) fn canonical_digest(domain: &str, lines: &[String]) -> String {
    let mut payload = String::new();
    payload.push_str("siralos:");
    payload.push_str(domain);
    payload.push_str(":v1");
    payload.push(NUL_FIELD);
    for line in lines {
        payload.push_str(line);
        payload.push(NEWLINE);
    }
    sha256_hex(payload.as_bytes())
}

/// The canonical digest over one entry list.
fn manifest_digest(entries: &[StageEntry]) -> String {
    let lines: Vec<String> = entries
        .iter()
        .map(|entry| {
            format!(
                "{}{}{}{}{}",
                entry.path, NUL_FIELD, entry.bytes, NUL_FIELD, entry.sha256
            )
        })
        .collect();
    canonical_digest(MANIFEST_DIGEST_DOMAIN, &lines)
}

/// Strip the optional `sha256:` marker and require lowercase hex.
fn normalize_digest(digest: &str) -> Result<&str, RecoveryRefusal> {
    let value = digest.strip_prefix("sha256:").unwrap_or(digest);
    let valid = value.len() == 64
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(value)
    } else {
        Err(restore_failed("a stored digest is malformed"))
    }
}
/// One loaded stored known-good source.
pub(crate) struct KnownGoodSource {
    declaration_bytes: Vec<u8>,
    document: toml::Value,
    module_manifest_bytes: Vec<u8>,
    module_manifest_digest: String,
    component_relative: String,
    component_bytes: Vec<u8>,
    /// The component SHA-256 every stored digest was checked against.
    pub(crate) component_digest: String,
    /// The module ABI the stored manifest declares.
    pub(crate) abi: String,
    /// The schema version of the stored lock.
    pub(crate) lock_schema_version: u64,
    historical_lock_digest: String,
}
/// Read and cross-check the stored known-good bytes.
///
/// The same reader serves the restore in [`stage`] and the verification in
/// [crate::recovery::verify]: a staged known-good root has exactly the layout
/// this reads, so "the stored bytes agree" has one implementation.
pub(crate) fn read_known_good(
    workspace: &Path,
    declaration: &ModuleDeclaration,
) -> Result<KnownGoodSource, RecoveryRefusal> {
    let declaration_bytes = read_bounded(
        &workspace.join(DECLARATION_FILE),
        MAX_DECLARATION_BYTES,
        "the stored declaration exceeds its byte bound",
        "the stored declaration is missing or unreadable",
    )?;
    let text = String::from_utf8(declaration_bytes.clone()).map_err(|_| {
        restore_failed("the stored declaration is not valid UTF-8")
    })?;
    let document: toml::Value = toml::from_str(&text).map_err(|_| {
        restore_failed("the stored declaration is not valid TOML")
    })?;

    let module_manifest_bytes = read_bounded(
        &workspace.join(&declaration.path).join(MODULE_MANIFEST_FILE),
        crate::module::manifest::MAX_MANIFEST_BYTES,
        "the stored module manifest exceeds its byte bound",
        "the stored module manifest is missing or unreadable",
    )?;
    let module_manifest_digest = sha256_hex(&module_manifest_bytes);

    let manifest = load_manifest(workspace, Path::new(&declaration.path))
        .map_err(|failure| {
            if failure.code() == "COMPONENT_DIGEST_MISMATCH" {
                component_mismatch()
            } else {
                restore_failed("the stored module manifest is invalid")
            }
        })?;
    if manifest.package().id().as_str() != declaration.id {
        return Err(restore_failed(
            "the stored module manifest names a different module",
        ));
    }
    let declared_component_digest = manifest.package().digest().as_str();
    let manifest_text =
        std::str::from_utf8(&module_manifest_bytes).map_err(|_| {
            restore_failed("the stored module manifest is not valid UTF-8")
        })?;
    let manifest_value: toml::Value =
        toml::from_str(manifest_text).map_err(|_| {
            restore_failed("the stored module manifest is not valid TOML")
        })?;
    let component_relative = manifest_value
        .get("component")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            restore_failed("the stored module manifest names no component")
        })?
        .replace(BACKSLASH, "/");
    if manifest.component().is_none() {
        return Err(restore_failed(
            "the stored module manifest names no component",
        ));
    }
    validate_relative_path(&component_relative).map_err(|_| {
        restore_failed("the stored component path is not relative")
    })?;
    if component_relative.split('/').any(|component| component == "..") {
        return Err(restore_failed(
            "the stored component path escapes the module directory",
        ));
    }
    let component_path = normalize_relative(
        &workspace.join(&declaration.path),
        &component_relative,
    );
    let component_bytes = read_bounded(
        &component_path,
        MAX_STAGE_FILE_BYTES,
        "the stored component exceeds its byte bound",
        "the stored component is missing or unreadable",
    )?;
    let component_digest = sha256_hex(&component_bytes);
    if declared_component_digest != component_digest {
        return Err(component_mismatch());
    }
    if let Some(declared) = declaration.digest.as_deref() {
        if normalize_digest(declared)? != component_digest {
            return Err(component_mismatch());
        }
    }

    let lock_bytes = read_bounded(
        &workspace.join(LOCK_FILE),
        MAX_SIRALOS_LOCK_BYTES,
        "the stored lock exceeds its byte bound",
        "the stored lock is missing or unreadable",
    )?;
    let historical_lock_digest = sha256_hex(&lock_bytes);
    let lock = load_workspace_lock(workspace)
        .map_err(|_| restore_failed("the stored lock is invalid"))?
        .ok_or_else(|| restore_failed("the stored lock is missing"))?;
    let identity = lock
        .modules
        .iter()
        .find(|identity| identity.id == declaration.id)
        .ok_or_else(|| {
            restore_failed("the stored lock names a different module")
        })?;
    if identity.digest != component_digest {
        return Err(component_mismatch());
    }

    Ok(KnownGoodSource {
        declaration_bytes,
        document,
        module_manifest_bytes,
        module_manifest_digest,
        component_relative,
        component_bytes,
        abi: manifest.package().abi().as_str().to_owned(),
        component_digest,
        lock_schema_version: lock.schema_version,
        historical_lock_digest,
    })
}

/// The current-schema declaration rendered by [`narrow_declaration`].
///
/// The bytes are narrowed to one module; the two lists name the top-level
/// keys and sibling module ids the narrowing dropped.
struct NarrowedDeclaration {
    bytes: Vec<u8>,
    dropped_top_level_keys: Vec<String>,
    dropped_module_ids: Vec<String>,
}

fn narrow_declaration(
    stored: &toml::Value,
    declaration: &ModuleDeclaration,
) -> Result<NarrowedDeclaration, RecoveryRefusal> {
    let modules =
        stored.get("modules").and_then(toml::Value::as_table).ok_or_else(
            || restore_failed("the stored declaration declares no modules"),
        )?;
    let module = modules
        .get(&declaration.id)
        .and_then(toml::Value::as_table)
        .ok_or_else(|| {
            restore_failed("the stored declaration names no such module")
        })?;
    let stored_path = module.get("path").and_then(toml::Value::as_str);
    if stored_path != Some(declaration.path.as_str()) {
        return Err(restore_failed(
            "the stored declaration changed while it was read",
        ));
    }
    let stored_digest = match module.get("digest") {
        None => None,
        Some(toml::Value::String(digest)) => Some(digest.as_str()),
        Some(_) => {
            return Err(restore_failed(
                "the stored declaration digest is not a string",
            ));
        }
    };
    if stored_digest != declaration.digest.as_deref() {
        return Err(restore_failed(
            "the stored declaration changed while it was read",
        ));
    }

    let mut narrowed_module = toml::map::Map::new();
    narrowed_module.insert(
        "path".to_owned(),
        toml::Value::String(declaration.path.clone()),
    );
    if let Some(digest) = &declaration.digest {
        narrowed_module
            .insert("digest".to_owned(), toml::Value::String(digest.clone()));
    }
    if let Some(build) = &declaration.build {
        narrowed_module.insert(
            "build".to_owned(),
            toml::Value::Table(render_build(build)),
        );
    }
    let mut narrowed_modules = toml::map::Map::new();
    narrowed_modules
        .insert(declaration.id.clone(), toml::Value::Table(narrowed_module));

    let mut document = toml::map::Map::new();
    document
        .insert("modules".to_owned(), toml::Value::Table(narrowed_modules));
    let mut dropped = Vec::new();
    if let Some(root) = stored.as_table() {
        for key in root.keys() {
            match key.as_str() {
                "modules" => {}
                "context" | "skills" => {
                    if let Some(value) = root.get(key) {
                        document.insert(key.clone(), value.clone());
                    }
                }
                other => dropped.push(other.to_owned()),
            }
        }
    }
    dropped.sort();
    let mut dropped_modules: Vec<String> = modules
        .keys()
        .filter(|id| id.as_str() != declaration.id)
        .cloned()
        .collect();
    dropped_modules.sort();

    let mut text = toml::to_string(&toml::Value::Table(document.clone()))
        .map_err(|_| {
            restore_failed("the declaration could not be re-rendered")
        })?;
    if matches!(
        parse_workspace_document_bytes(text.as_bytes()),
        WorkspaceDocumentLoad::Invalid { .. }
    ) {
        // A stored [context] or [skills] table the current schema refuses is
        // dropped rather than allowed to fail the whole restore, and the
        // report names it as dropped provenance.
        for key in ["context", "skills"] {
            if document.remove(key).is_some() {
                dropped.push(key.to_owned());
            }
        }
        dropped.sort();
        text =
            toml::to_string(&toml::Value::Table(document)).map_err(|_| {
                restore_failed("the declaration could not be re-rendered")
            })?;
    }
    Ok(NarrowedDeclaration {
        bytes: text.into_bytes(),
        dropped_top_level_keys: dropped,
        dropped_module_ids: dropped_modules,
    })
}

/// Render one declared build block back to its canonical table.
fn render_build(
    build: &BuildDeclaration,
) -> toml::map::Map<String, toml::Value> {
    let mut table = toml::map::Map::new();
    table.insert(
        "recipe".to_owned(),
        toml::Value::String(build.recipe.clone()),
    );
    table.insert(
        "toolchain".to_owned(),
        toml::Value::String(build.toolchain.clone()),
    );
    table.insert(
        "target".to_owned(),
        toml::Value::String(build.target.clone()),
    );
    let inputs: Vec<toml::Value> = build
        .inputs
        .iter()
        .map(|input| {
            let mut entry = toml::map::Map::new();
            entry.insert(
                "path".to_owned(),
                toml::Value::String(input.path.clone()),
            );
            entry.insert(
                "digest".to_owned(),
                toml::Value::String(input.digest.clone()),
            );
            toml::Value::Table(entry)
        })
        .collect();
    table.insert("inputs".to_owned(), toml::Value::Array(inputs));
    let mut output = toml::map::Map::new();
    output.insert(
        "path".to_owned(),
        toml::Value::String(build.output_path.clone()),
    );
    output.insert(
        "digest".to_owned(),
        toml::Value::String(build.output_digest.clone()),
    );
    table.insert("output".to_owned(), toml::Value::Table(output));
    table
}
/// Refuse any build-affecting candidate file the declaration does not name.
fn refuse_undeclared_build_files(
    entries: &[StageEntry],
    declaration: &ModuleDeclaration,
) -> Result<(), RecoveryRefusal> {
    let declared: BTreeSet<&str> = declaration
        .build
        .as_ref()
        .map(|build| {
            build.inputs.iter().map(|input| input.path.as_str()).collect()
        })
        .unwrap_or_default();
    let module_prefix = format!("{}/", declaration.path);
    for entry in entries {
        if declared.contains(entry.path.as_str()) {
            continue;
        }
        let relative = entry
            .path
            .strip_prefix(&module_prefix)
            .unwrap_or(entry.path.as_str());
        let components: Vec<String> = relative
            .split('/')
            .map(|component| component.to_ascii_lowercase())
            .collect();
        let build_affecting =
            components.iter().any(|component| component == ".cargo")
                || components.last().is_some_and(|name| {
                    name == "build.rs" || name.starts_with("rust-toolchain")
                });
        if build_affecting {
            return Err(undeclared_build_file());
        }
    }
    Ok(())
}

/// Require every declared input in the candidate manifest with equal bytes.
fn check_declared_inputs(
    entries: &[StageEntry],
    declaration: &ModuleDeclaration,
) -> Result<String, RecoveryRefusal> {
    let inputs = declaration
        .build
        .as_ref()
        .map(|build| build.inputs.as_slice())
        .unwrap_or_default();
    let mut by_path: BTreeMap<&str, &StageEntry> = BTreeMap::new();
    let mut by_folded: BTreeMap<String, &str> = BTreeMap::new();
    for entry in entries {
        by_path.insert(entry.path.as_str(), entry);
        by_folded.insert(entry.path.to_lowercase(), entry.path.as_str());
    }
    let mut lines = Vec::with_capacity(inputs.len());
    for input in inputs {
        validate_relative_path(&input.path)
            .map_err(|_| declared_input_mismatch())?;
        let expected = normalize_digest(&input.digest)
            .map_err(|_| declared_input_mismatch())?;
        match by_path.get(input.path.as_str()) {
            Some(entry) => {
                if entry.sha256 != expected {
                    return Err(declared_input_mismatch());
                }
            }
            None => {
                if by_folded.contains_key(&input.path.to_lowercase()) {
                    return Err(stage_case_collision());
                }
                return Err(declared_input_mismatch());
            }
        }
        lines.push(format!("{}{}sha256:{expected}", input.path, NUL_FIELD));
    }
    lines.sort();
    Ok(canonical_digest(DECLARED_INPUTS_DIGEST_DOMAIN, &lines))
}

/// Derive the schema version 4 known-good lock from the narrowed declaration.
///
/// Version 4 requires a declared Host composition, which the stored
/// declaration does not carry: the staging binary supplies its own package
/// version and the terminal renderer. That block grants nothing; it only lets
/// the re-derived lock validate in the schema the product writes today.
fn known_good_lock(
    declaration: &ModuleDeclaration,
    component_digest: &str,
) -> Result<WorkspaceLock, RecoveryRefusal> {
    let module = LockModuleIdentity {
        id: declaration.id.clone(),
        path: declaration.path.clone(),
        digest: component_digest.to_owned(),
    };
    let builds = match &declaration.build {
        None => Vec::new(),
        Some(build) => {
            let inputs = build
                .inputs
                .iter()
                .map(|input| {
                    Ok(LockBuildInput {
                        path: input.path.clone(),
                        digest: normalize_digest(&input.digest)?.to_owned(),
                    })
                })
                .collect::<Result<Vec<_>, RecoveryRefusal>>()?;
            vec![LockBuildIdentity {
                module_id: declaration.id.clone(),
                recipe: build.recipe.clone(),
                toolchain: build.toolchain.clone(),
                target: build.target.clone(),
                inputs,
                output_path: build.output_path.clone(),
                output_digest: normalize_digest(&build.output_digest)?
                    .to_owned(),
            }]
        }
    };
    let host = LockHostIdentity {
        host_version: env!("CARGO_PKG_VERSION").to_owned(),
        renderer: Some(LockRenderer::Tui),
        layout_digest: None,
        guidance_digest: None,
    };
    create_workspace_lock_v4(&[module], &builds, &host).map_err(|_| {
        restore_failed("the known-good lock could not be derived")
    })
}

/// Build one side from its entry list and canonical manifest digest.
fn side_from_entries(
    side: &'static str,
    module_id: &str,
    entries: Vec<StageEntry>,
) -> StagedSide {
    let digest = manifest_digest(&entries);
    StagedSide {
        side,
        module_id: module_id.to_owned(),
        entries,
        manifest_digest: digest,
    }
}

/// Require the restored declaration to validate in the current schema.
fn verify_current_declaration(bytes: &[u8]) -> Result<(), RecoveryRefusal> {
    match parse_workspace_document_bytes(bytes) {
        WorkspaceDocumentLoad::Invalid { .. } => Err(restore_failed(
            "the restored declaration is not accepted by the current workspace schema",
        )),
        WorkspaceDocumentLoad::Absent | WorkspaceDocumentLoad::Loaded(_) => {
            Ok(())
        }
    }
}

/// Stage one module's candidate copy and known-good restore.
///
/// # Errors
///
/// Returns a typed [`RecoveryRefusal`] for every guard: a stage inside the
/// repository, the workspace, the module tree, or the crate source; an
/// existing stage; an invalid or missing module source; a declared build with
/// no crate source root, or a crate source root with no declared build; a link
/// or non-regular entry; a case collision; an out-of-bounds tree; a
/// build-affecting file the declaration does not name; a declared-input
/// mismatch in the staged source; a re-hash mismatch; and every known-good
/// restore or digest disagreement.
pub fn stage(
    request: &StageRequest<'_>,
) -> Result<StagedRecovery, RecoveryRefusal> {
    if request.module_id.is_empty()
        || request.module_id.len() > 64
        || request.module_id.chars().any(char::is_control)
    {
        return Err(stage_declaration_invalid(
            "the module id is not a valid declaration identifier",
        ));
    }
    let workspace = canonical_directory(request.workspace).map_err(|_| {
        stage_path_invalid("the workspace root is not a directory")
    })?;
    let repository = match request.repository {
        Some(path) => Some(canonical_directory(path).map_err(|_| {
            stage_path_invalid("the repository root is not a directory")
        })?),
        None => None,
    };

    let loaded = load_module_declarations(&workspace).map_err(|_| {
        stage_declaration_invalid(
            "the workspace declaration could not be read",
        )
    })?;
    if loaded.failures.iter().any(|failure| failure.id == request.module_id) {
        return Err(stage_declaration_invalid(
            "the module declaration is invalid",
        ));
    }
    let declaration = loaded
        .declarations
        .into_iter()
        .find(|declaration| declaration.id == request.module_id)
        .ok_or_else(|| {
            stage_declaration_invalid(
                "the workspace declaration names no such module",
            )
        })?;
    validate_relative_path(&declaration.path).map_err(|_| {
        stage_path_invalid(
            "the declared module source path is not a relative workspace path",
        )
    })?;

    let module_source = normalize_relative(&workspace, &declaration.path);
    let module_source = canonical_directory(&module_source).map_err(|_| {
        stage_path_invalid(
            "the declared module source directory is missing or not a directory",
        )
    })?;
    if !is_within(&module_source, &workspace) {
        return Err(stage_path_invalid(
            "the declared module source path escapes the workspace",
        ));
    }

    // The declared build inputs are relative to the crate source root, which
    // the installed module folder cannot supply. The source root is therefore
    // required exactly when the module declares a build, and it is refused in
    // the other direction too: a source root with no declared build names no
    // inputs, so staging it would imply a build the declaration does not make.
    let source_root = match (declaration.build.is_some(), request.source) {
        (true, Some(source)) => Some(canonical_directory(source).map_err(|_| {
            stage_path_invalid(
                "the crate source root is missing, a link, or not a directory",
            )
        })?),
        (true, None) => {
            return Err(stage_declaration_invalid(
                "the module declares a build, so a crate source root is required",
            ));
        }
        (false, Some(_)) => {
            return Err(stage_declaration_invalid(
                "the module declares no build, so it has no crate source root",
            ));
        }
        (false, None) => None,
    };

    let final_stage = prepare_stage_path(
        request.stage,
        &workspace,
        repository.as_deref(),
        &module_source,
        source_root.as_deref(),
    )?;
    if fs::symlink_metadata(&final_stage).is_ok() {
        return Err(stage_collision());
    }

    let known = read_known_good(&workspace, &declaration)?;
    let candidate_prefix = declaration.path.clone();
    let pending =
        PendingStage::create(final_stage.parent().ok_or_else(|| {
            stage_path_invalid("the stage root has no parent directory")
        })?)?;

    // Candidate: copy the installed module folder, then re-hash it. This side
    // is the install target; it carries no build authority.
    let candidate_root = pending.path().join(CANDIDATE_SIDE);
    let copied = copy_regular_files(
        &module_source,
        &candidate_root,
        &candidate_prefix,
    )?;
    let candidate_hashed = hash_regular_files(&candidate_root, "")?;
    if candidate_hashed != copied {
        return Err(staged_manifest_mismatch(
            "the re-hashed candidate side is not the copied candidate side",
        ));
    }
    let candidate =
        side_from_entries(CANDIDATE_SIDE, &declaration.id, candidate_hashed);

    // Source: copy the crate tree the declared build inputs are relative to,
    // check every declared input against the copy, then re-hash the copy. The
    // manifest is written from the second hash pass, never from the copy
    // buffers, so it describes exactly what reached the disk.
    let (source, declared_inputs_digest) = match &source_root {
        Some(root) => {
            let source_root_side = pending.path().join(SOURCE_SIDE);
            let copied_source =
                copy_regular_files(root, &source_root_side, "")?;
            refuse_undeclared_build_files(&copied_source, &declaration)?;
            let digest = check_declared_inputs(&copied_source, &declaration)?;
            let source_hashed = hash_regular_files(&source_root_side, "")?;
            if source_hashed != copied_source {
                return Err(staged_manifest_mismatch(
                    "the re-hashed source side is not the copied source side",
                ));
            }
            let side =
                side_from_entries(SOURCE_SIDE, &declaration.id, source_hashed);
            write_new(
                &source_root_side.join(STAGE_MANIFEST_FILE),
                side.manifest_document().as_bytes(),
            )?;
            (Some(side), digest)
        }
        None => (None, canonical_digest(DECLARED_INPUTS_DIGEST_DOMAIN, &[])),
    };

    // Known-good: render the current-schema declaration and a v4 lock, then
    // write the stored component and module manifest byte-exact.
    let NarrowedDeclaration {
        bytes: declaration_bytes,
        dropped_top_level_keys,
        dropped_module_ids,
    } = narrow_declaration(&known.document, &declaration)?;
    verify_current_declaration(&declaration_bytes)?;
    let known_good_root = pending.path().join(KNOWN_GOOD_SIDE);
    write_new(&known_good_root.join(DECLARATION_FILE), &declaration_bytes)?;
    let lock = known_good_lock(&declaration, &known.component_digest)?;
    let lock_bytes = render_workspace_lock(&lock).map_err(|_| stage_io())?;
    write_new(&known_good_root.join(LOCK_FILE), lock_bytes.as_bytes())?;
    let module_destination =
        normalize_relative(&known_good_root, &declaration.path);
    write_new(
        &module_destination.join(MODULE_MANIFEST_FILE),
        &known.module_manifest_bytes,
    )?;
    write_new(
        &normalize_relative(&module_destination, &known.component_relative),
        &known.component_bytes,
    )?;

    // The restored lock must reproduce the component identity it claims.
    let restored_lock = load_workspace_lock(&known_good_root)
        .map_err(|_| {
            restore_failed("the restored lock does not reproduce its digest")
        })?
        .ok_or_else(|| restore_failed("the restored lock is missing"))?;
    let restored_identity = restored_lock
        .modules
        .iter()
        .find(|identity| identity.id == declaration.id)
        .ok_or_else(|| {
            restore_failed("the restored lock names a different module")
        })?;
    if restored_identity.digest != known.component_digest {
        return Err(component_mismatch());
    }

    let known_good_hashed = hash_regular_files(&known_good_root, "")?;
    let known_good =
        side_from_entries(KNOWN_GOOD_SIDE, &declaration.id, known_good_hashed);
    write_new(
        &known_good_root.join(STAGE_MANIFEST_FILE),
        known_good.manifest_document().as_bytes(),
    )?;
    write_new(
        &candidate_root.join(STAGE_MANIFEST_FILE),
        candidate.manifest_document().as_bytes(),
    )?;

    let declaration_digest = sha256_hex(&declaration_bytes);
    let lock_digest = sha256_hex(lock_bytes.as_bytes());
    pending.commit(&final_stage)?;
    Ok(StagedRecovery {
        candidate,
        source,
        known_good,
        declared_inputs_digest,
        declaration_digest,
        lock_digest,
        historical_declaration_digest: sha256_hex(&known.declaration_bytes),
        historical_lock_digest: known.historical_lock_digest,
        module_manifest_digest: known.module_manifest_digest,
        component_digest: known.component_digest,
        dropped_top_level_keys,
        dropped_module_ids,
    })
}
/// Resolve and guard the final stage path.
fn prepare_stage_path(
    stage: &Path,
    workspace: &Path,
    repository: Option<&Path>,
    module_source: &Path,
    source_root: Option<&Path>,
) -> Result<PathBuf, RecoveryRefusal> {
    if !stage.is_absolute() {
        return Err(stage_path_invalid(
            "the stage root must be an absolute path",
        ));
    }
    if stage.components().any(|component| {
        matches!(component, Component::ParentDir | Component::CurDir)
    }) {
        return Err(stage_path_invalid(
            "the stage root must not contain . or .. components",
        ));
    }
    let name = stage.file_name().ok_or_else(|| {
        stage_path_invalid("the stage root must name a directory")
    })?;
    let parent = stage.parent().ok_or_else(|| {
        stage_path_invalid("the stage root has no parent directory")
    })?;
    let parent = canonical_directory(parent).map_err(|_| {
        stage_path_invalid("the stage parent is missing or not a directory")
    })?;
    let final_stage = parent.join(name);
    if is_within(&final_stage, workspace) {
        return Err(stage_inside());
    }
    if let Some(repository) = repository {
        if is_within(&final_stage, repository) {
            return Err(stage_inside());
        }
    }
    if is_within(&final_stage, module_source) {
        return Err(stage_inside());
    }
    if let Some(source_root) = source_root {
        // The source copy must not land in itself and must not be a parent of
        // the stage either, or the copy and the stage would contain each other.
        if is_within(&final_stage, source_root)
            || is_within(source_root, &final_stage)
        {
            return Err(stage_inside());
        }
    }
    Ok(final_stage)
}

#[cfg(test)]
mod tests {
    use super::{
        CANDIDATE_SIDE, KNOWN_GOOD_SIDE, SOURCE_SIDE, STAGE_MANIFEST_FILE,
        StageRequest, find_repository_root, resolve_stage_argument, stage,
    };
    use crate::lockfile::{load_workspace_lock, render_workspace_lock};
    use crate::module::manifest::load_module_declarations;
    use crate::workspace_config::{
        WorkspaceDocumentLoad, parse_workspace_document_bytes,
    };
    use siralos_core::identity::sha256_hex;
    use siralos_core::recovery::RecoveryRefusal;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    const COMPONENT: &[u8] = b"known-good-component-bytes";
    const CARGO_TOML: &[u8] = b"[package]\nname = \"demo\"\n";
    const LIB_RS: &[u8] = b"pub fn answer() -> u32 { 42 }\n";

    fn scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-stage-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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

    struct Fixture {
        base: PathBuf,
        workspace: PathBuf,
        stages: PathBuf,
        crate_source: Option<PathBuf>,
        component: Vec<u8>,
        declaration: Vec<u8>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn fixture(label: &str, with_build: bool) -> Fixture {
        let base = scratch(label);
        let workspace = base.join("ws");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        // The installed module folder is the candidate side and the install
        // target: a component and its manifest, no crate source.
        let module = workspace.join("modules").join("demo");
        write_file(&module.join("demo.component.wasm"), COMPONENT);
        let component_digest = sha256_hex(COMPONENT);
        let manifest = format!(
            "id = \"demo\"\ndigest = \"{component_digest}\"\nabi = \"siralos:demo@0.1.0\"\ncomponent = \"demo.component.wasm\"\n"
        );
        write_file(&module.join("module-manifest.toml"), manifest.as_bytes());
        // The declared build inputs are crate-relative, so they live in a
        // separate crate source root that only a declared build has.
        let crate_source = if with_build {
            let source = base.join("crate");
            write_file(&source.join("Cargo.toml"), CARGO_TOML);
            write_file(&source.join("src").join("lib.rs"), LIB_RS);
            Some(source)
        } else {
            None
        };
        let mut declaration = format!(
            "[modules.demo]\npath = \"modules/demo\"\ndigest = \"sha256:{component_digest}\"\n"
        );
        if crate_source.is_some() {
            let cargo_digest = sha256_hex(CARGO_TOML);
            let lib_digest = sha256_hex(LIB_RS);
            declaration.push_str(&format!(
                "\n[modules.demo.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n  {{ path = \"Cargo.toml\", digest = \"sha256:{cargo_digest}\" }},\n  {{ path = \"src/lib.rs\", digest = \"sha256:{lib_digest}\" }},\n]\noutput = {{ path = \"modules/demo/demo.component.wasm\", digest = \"sha256:{component_digest}\" }}\n"
            ));
        }
        write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
        let loaded =
            load_module_declarations(&workspace).expect("seeded declaration");
        let parsed = loaded
            .declarations
            .iter()
            .find(|entry| entry.id == "demo")
            .expect("seeded module");
        let lock = super::known_good_lock(parsed, &component_digest)
            .expect("seeded lock");
        let lock_bytes =
            render_workspace_lock(&lock).expect("seeded lock bytes");
        write_file(&workspace.join("siralos.lock"), lock_bytes.as_bytes());
        Fixture {
            base,
            workspace,
            stages,
            crate_source,
            component: COMPONENT.to_vec(),
            declaration: declaration.into_bytes(),
        }
    }

    fn stage_at(
        fixture: &Fixture,
        name: &str,
    ) -> Result<super::StagedRecovery, RecoveryRefusal> {
        let path = fixture.stages.join(name);
        let request =
            StageRequest::new(&fixture.workspace, None, "demo", &path);
        let request = match &fixture.crate_source {
            Some(source) => request.with_source(source),
            None => request,
        };
        stage(&request)
    }

    fn code(result: Result<super::StagedRecovery, RecoveryRefusal>) -> String {
        result.expect_err("must be refused").code_str().to_owned()
    }

    /// Re-declare the crate's `src/lib.rs` digest and re-derive the lock.
    ///
    /// An edited input is only stageable when the declaration pins the edited
    /// bytes; that is exactly the difference between a declared-input drift
    /// (refused) and an edit that travels with its declaration (staged).
    fn redeclare_lib(fixture: &Fixture, bytes: &[u8]) {
        let declaration = String::from_utf8(fixture.declaration.clone())
            .expect("declaration text")
            .replace(&sha256_hex(LIB_RS), &sha256_hex(bytes));
        write_file(
            &fixture.workspace.join("siralos.toml"),
            declaration.as_bytes(),
        );
        let loaded = load_module_declarations(&fixture.workspace)
            .expect("re-declared module");
        let parsed = loaded
            .declarations
            .iter()
            .find(|entry| entry.id == "demo")
            .expect("re-declared module");
        let lock = super::known_good_lock(parsed, &sha256_hex(COMPONENT))
            .expect("re-derived lock");
        write_file(
            &fixture.workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
        );
    }

    #[test]
    fn two_stages_of_an_unchanged_tree_have_equal_manifests() {
        let fixture = fixture("stable", false);
        let first = stage_at(&fixture, "first").expect("first stage");
        let second = stage_at(&fixture, "second").expect("second stage");
        assert_eq!(
            first.candidate().manifest_digest(),
            second.candidate().manifest_digest()
        );
        assert_eq!(first.candidate().entries(), second.candidate().entries());
        assert_eq!(
            first.known_good().manifest_digest(),
            second.known_good().manifest_digest()
        );
        assert_eq!(
            first.known_good().entries(),
            second.known_good().entries()
        );
        assert_eq!(
            first.declared_inputs_digest(),
            second.declared_inputs_digest()
        );
        assert_eq!(
            first.candidate().entries()[0].path(),
            "modules/demo/demo.component.wasm"
        );
        assert_eq!(
            first.candidate().entries().len(),
            2,
            "the installed module folder is the component and its manifest"
        );
        assert!(
            first.source().is_none(),
            "a module without a declared build has no crate source side"
        );
    }

    #[test]
    fn a_declared_build_stages_its_crate_source_side() {
        let fixture = fixture("source-side", true);
        let outcome = stage_at(&fixture, "s1").expect("stage");
        let source = outcome.source().expect("a source side");
        assert_eq!(source.side(), SOURCE_SIDE);
        let paths: Vec<&str> =
            source.entries().iter().map(|entry| entry.path()).collect();
        assert_eq!(paths, ["Cargo.toml", "src/lib.rs"]);
        let root = fixture.stages.join("s1").join(SOURCE_SIDE);
        for entry in source.entries() {
            let bytes = fs::read(root.join(entry.path()))
                .expect("source entry on disk");
            assert_eq!(sha256_hex(&bytes), entry.sha256());
        }
        let json = fs::read_to_string(root.join(STAGE_MANIFEST_FILE))
            .expect("source manifest");
        let value: serde_json::Value =
            serde_json::from_str(&json).expect("manifest json");
        assert_eq!(value["side"].as_str(), Some(SOURCE_SIDE));
        assert_eq!(
            value["manifestDigest"].as_str(),
            Some(source.manifest_digest())
        );
    }

    #[test]
    fn a_declared_build_without_a_source_root_is_refused() {
        let fixture = fixture("no-source", true);
        let path = fixture.stages.join("s1");
        let refused =
            stage(&StageRequest::new(&fixture.workspace, None, "demo", &path));
        assert_eq!(
            refused.expect_err("must be refused").code_str(),
            "RECOVERY_STAGE_DECLARATION_INVALID"
        );
        assert!(!path.exists(), "a refusal leaves no stage root");
    }

    #[test]
    fn a_source_root_without_a_declared_build_is_refused() {
        let fixture = fixture("no-build", false);
        let source = fixture.base.join("crate");
        write_file(&source.join("Cargo.toml"), CARGO_TOML);
        let path = fixture.stages.join("s1");
        let refused = stage(
            &StageRequest::new(&fixture.workspace, None, "demo", &path)
                .with_source(&source),
        );
        assert_eq!(
            refused.expect_err("must be refused").code_str(),
            "RECOVERY_STAGE_DECLARATION_INVALID"
        );
        assert!(!path.exists(), "a refusal leaves no stage root");
    }

    #[test]
    fn editing_one_source_file_changes_exactly_one_entry_and_the_digest() {
        let fixture = fixture("edit", true);
        let first = stage_at(&fixture, "before").expect("before");
        let edited = b"pub fn answer() -> u32 { 43 }\n";
        write_file(&fixture.base.join("crate/src/lib.rs"), edited);
        redeclare_lib(&fixture, edited);
        let second = stage_at(&fixture, "after").expect("after");
        let before = first.source().expect("source").entries().to_vec();
        let after = second.source().expect("source").entries().to_vec();
        assert_eq!(before.len(), after.len());
        let changed: Vec<&str> = before
            .iter()
            .zip(after.iter())
            .filter(|(left, right)| left != right)
            .map(|(left, _)| left.path())
            .collect();
        assert_eq!(changed, ["src/lib.rs"]);
        assert_ne!(
            first.source().expect("source").manifest_digest(),
            second.source().expect("source").manifest_digest()
        );
        assert_eq!(
            first.component_digest(),
            second.component_digest(),
            "the stored known-good component does not depend on the crate source"
        );
        assert_eq!(
            first.module_manifest_digest(),
            second.module_manifest_digest(),
            "the stored module manifest does not depend on the crate source"
        );
        assert_ne!(
            first.declaration_digest(),
            second.declaration_digest(),
            "the re-rendered declaration carries the re-declared input digest"
        );
        assert_eq!(
            first.candidate().manifest_digest(),
            second.candidate().manifest_digest(),
            "the installed module folder is not the crate source"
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
    fn an_unknown_module_is_refused_as_a_declaration_problem() {
        let fixture = fixture("unknown-module", false);
        let refused = stage(&StageRequest::new(
            &fixture.workspace,
            None,
            "nope",
            &fixture.stages.join("s1"),
        ));
        assert_eq!(
            refused.expect_err("must be refused").code_str(),
            "RECOVERY_STAGE_DECLARATION_INVALID"
        );
        assert!(!fixture.stages.join("s1").exists());
    }

    #[test]
    fn an_invalid_module_id_is_refused_as_a_declaration_problem() {
        let fixture = fixture("bad-id", false);
        let long = "a".repeat(65);
        let refused = stage(&StageRequest::new(
            &fixture.workspace,
            None,
            &long,
            &fixture.stages.join("s1"),
        ));
        assert_eq!(
            refused.expect_err("must be refused").code_str(),
            "RECOVERY_STAGE_DECLARATION_INVALID"
        );
        assert!(!fixture.stages.join("s1").exists());
    }

    #[test]
    fn an_unreadable_or_invalid_declaration_uses_the_declaration_code() {
        let invalid_entry = format!(
            "[modules.demo]\npath = \"/absolute\"\ndigest = \"sha256:{}\"\n",
            "0".repeat(64)
        );
        for text in [b"[modules.demo".to_vec(), invalid_entry.into_bytes()] {
            let fixture = fixture("bad-declaration", false);
            write_file(&fixture.workspace.join("siralos.toml"), &text);
            assert_eq!(
                code(stage_at(&fixture, "s1")),
                "RECOVERY_STAGE_DECLARATION_INVALID"
            );
            assert!(!fixture.stages.join("s1").exists());
        }
    }

    #[test]
    fn a_link_inside_the_module_is_refused_without_a_partial_stage() {
        let fixture = fixture("link", false);
        let target = fixture.base.join("link-target");
        fs::create_dir_all(&target).expect("link target");
        write_file(&target.join("x.txt"), b"x");
        let link = fixture.workspace.join("modules/demo/linked");
        assert!(
            make_link(&target, &link),
            "the host cannot create a link or junction; this row stays unverified"
        );
        assert_eq!(
            code(stage_at(&fixture, "linked")),
            "RECOVERY_STAGE_ENTRY_INVALID"
        );
        assert!(!fixture.stages.join("linked").exists());
        let _ = fs::remove_dir(&link);
    }

    #[test]
    fn an_undeclared_build_affecting_file_is_refused() {
        for name in ["build.rs", ".cargo/config.toml", "rust-toolchain.toml"] {
            let fixture = fixture("build-file", true);
            write_file(&fixture.base.join("crate").join(name), b"x");
            assert_eq!(
                code(stage_at(&fixture, "build")),
                "CANDIDATE_UNDECLARED_BUILD_FILE",
                "{name}"
            );
            assert!(!fixture.stages.join("build").exists(), "{name}");
        }
    }

    #[test]
    fn a_declared_input_mismatch_is_refused() {
        let fixture = fixture("declared", true);
        write_file(
            &fixture.base.join("crate/src/lib.rs"),
            b"pub fn answer() -> u32 { 43 }\n",
        );
        assert_eq!(
            code(stage_at(&fixture, "drift")),
            "CANDIDATE_DECLARED_INPUT_MISMATCH"
        );
        assert!(!fixture.stages.join("drift").exists());
    }

    #[test]
    fn a_case_collision_is_refused() {
        let fixture = fixture("case", true);
        let declaration = String::from_utf8(fixture.declaration.clone())
            .expect("declaration text")
            .replace("\"Cargo.toml\"", "\"CARGO.TOML\"");
        write_file(
            &fixture.workspace.join("siralos.toml"),
            declaration.as_bytes(),
        );
        assert_eq!(
            code(stage_at(&fixture, "case")),
            "RECOVERY_STAGE_CASE_COLLISION"
        );
        assert!(!fixture.stages.join("case").exists());
    }

    #[test]
    fn a_stage_inside_the_repository_or_workspace_is_refused() {
        let fixture = fixture("inside", false);
        let repository = fixture.base.clone();
        let inside_repository = fixture.base.join("repo-stage");
        let refused = stage(&StageRequest::new(
            &fixture.workspace,
            Some(&repository),
            "demo",
            &inside_repository,
        ));
        assert_eq!(
            refused.expect_err("inside repository").code_str(),
            "RECOVERY_STAGE_INSIDE_REPOSITORY"
        );
        assert!(!inside_repository.exists());
        let inside_workspace = fixture.workspace.join("stage");
        assert_eq!(
            code(stage(&StageRequest::new(
                &fixture.workspace,
                None,
                "demo",
                &inside_workspace,
            ))),
            "RECOVERY_STAGE_INSIDE_REPOSITORY"
        );
        assert!(!inside_workspace.exists());
    }

    #[test]
    fn a_stage_collision_is_refused_and_leaves_the_existing_root_untouched() {
        let fixture = fixture("collision", false);
        let existing = fixture.stages.join("existing");
        fs::create_dir_all(&existing).expect("existing stage");
        write_file(&existing.join("keep.txt"), b"keep");
        assert_eq!(
            code(stage_at(&fixture, "existing")),
            "RECOVERY_STAGE_COLLISION"
        );
        assert_eq!(
            fs::read(existing.join("keep.txt")).expect("kept file"),
            b"keep"
        );
        stage_at(&fixture, "twice").expect("first stage");
        assert_eq!(
            code(stage_at(&fixture, "twice")),
            "RECOVERY_STAGE_COLLISION"
        );
    }

    #[test]
    fn a_tampered_component_is_refused() {
        let fixture = fixture("tamper", false);
        write_file(
            &fixture.workspace.join("modules/demo/demo.component.wasm"),
            b"tampered-component",
        );
        assert_eq!(
            code(stage_at(&fixture, "tamper")),
            "COMPONENT_DIGEST_MISMATCH"
        );
        assert!(!fixture.stages.join("tamper").exists());
    }

    #[test]
    fn the_known_good_restore_reproduces_the_stored_bytes_and_a_v4_lock() {
        let fixture = fixture("known-good", true);
        let outcome = stage_at(&fixture, "kg").expect("stage");
        let root = fixture.stages.join("kg").join(KNOWN_GOOD_SIDE);
        let component =
            fs::read(root.join("modules/demo/demo.component.wasm"))
                .expect("restored component");
        assert_eq!(component, fixture.component);
        assert_eq!(sha256_hex(&component), outcome.component_digest());
        let manifest =
            fs::read(root.join("modules/demo/module-manifest.toml"))
                .expect("restored module manifest");
        assert_eq!(sha256_hex(&manifest), outcome.module_manifest_digest());
        let lock_bytes =
            fs::read(root.join("siralos.lock")).expect("restored lock");
        assert_eq!(sha256_hex(&lock_bytes), outcome.lock_digest());
        let lock = load_workspace_lock(&root)
            .expect("restored lock loads")
            .expect("restored lock exists");
        assert_eq!(lock.schema_version, 4);
        assert_eq!(lock.modules[0].digest, outcome.component_digest());
        let declaration =
            fs::read(root.join("siralos.toml")).expect("restored declaration");
        assert_eq!(sha256_hex(&declaration), outcome.declaration_digest());
        assert!(matches!(
            parse_workspace_document_bytes(&declaration),
            WorkspaceDocumentLoad::Absent | WorkspaceDocumentLoad::Loaded(_)
        ));
        assert_eq!(
            outcome.historical_declaration_digest(),
            sha256_hex(&fixture.declaration)
        );
        assert_eq!(outcome.known_good().entries().len(), 4);
        let json = fs::read_to_string(root.join(STAGE_MANIFEST_FILE))
            .expect("manifest");
        let value: serde_json::Value =
            serde_json::from_str(&json).expect("manifest json");
        assert_eq!(
            value["manifestDigest"].as_str(),
            Some(outcome.known_good().manifest_digest())
        );
        assert_eq!(value["entries"].as_array().expect("entries").len(), 4);
        let candidate_json = fs::read_to_string(
            fixture
                .stages
                .join("kg")
                .join(CANDIDATE_SIDE)
                .join(STAGE_MANIFEST_FILE),
        )
        .expect("candidate manifest");
        let candidate: serde_json::Value =
            serde_json::from_str(&candidate_json).expect("candidate json");
        assert_eq!(
            candidate["manifestDigest"].as_str(),
            Some(outcome.candidate().manifest_digest())
        );
        for expected in outcome.candidate().entries() {
            let bytes = fs::read(
                fixture
                    .stages
                    .join("kg")
                    .join(CANDIDATE_SIDE)
                    .join(expected.path()),
            )
            .expect("candidate entry on disk");
            assert_eq!(sha256_hex(&bytes), expected.sha256());
        }
        for expected in outcome.known_good().entries() {
            let bytes = fs::read(
                fixture
                    .stages
                    .join("kg")
                    .join(KNOWN_GOOD_SIDE)
                    .join(expected.path()),
            )
            .expect("known-good entry on disk");
            assert_eq!(sha256_hex(&bytes), expected.sha256());
        }
    }
    const RETAINED_DECLARATION: &str = r#"[profile]
name = "recovery-proof"
provider = "local-script"
model = "recovery-model"
endpoint = "http://127.0.0.1:18874/v1"
protocol = "openai-completions"

[modules.rust-outline]
path = "plugins/rust-outline"
digest = "sha256:6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce"
"#;
    const RETAINED_MANIFEST: &str = r#"id = "rust-outline"
digest = "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce"
abi = "siralos:rust-source-outline@0.1.0"
component = "rust-source-outline.component.wasm"
"#;
    const RETAINED_LOCK: &str = r#"lockDigest = "8c5306e6788fece32d2139a02ced08589160ae8f0c882425c25298aff445def9"
profileDigest = "88c070f6fb6e94183ae09d1e132e4fd8903ddc0ff4e6b164ed72bf93bb9b4546"

[[modules]]
digest = "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce"
id = "rust-outline"
path = "plugins/rust-outline"
"#;

    #[test]
    #[ignore = "requires the in-tree 889,818-byte example artifact; run with --ignored"]
    fn the_retained_2026_11_26_fixture_reproduces_its_artifact_and_manifest() {
        let base = scratch("retained");
        let workspace = base.join("ws");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        write_file(
            &workspace.join("siralos.toml"),
            RETAINED_DECLARATION.as_bytes(),
        );
        write_file(&workspace.join("siralos.lock"), RETAINED_LOCK.as_bytes());
        write_file(
            &workspace.join("plugins/rust-outline/module-manifest.toml"),
            RETAINED_MANIFEST.as_bytes(),
        );
        let artifact = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../examples/rust-source-outline/target/wasm32-wasip2/release/siralos_rust_source_outline.wasm",
        );
        let component = fs::read(&artifact).expect(
            "the in-tree 889,818-byte example artifact is required for this row",
        );
        write_file(
            &workspace.join(
                "plugins/rust-outline/rust-source-outline.component.wasm",
            ),
            &component,
        );
        let outcome = stage(&StageRequest::new(
            &workspace,
            None,
            "rust-outline",
            &stages.join("retained"),
        ))
        .expect("retained fixture stages");
        assert_eq!(component.len(), 889_818);
        assert_eq!(
            outcome.component_digest(),
            "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce"
        );
        assert_eq!(
            outcome.module_manifest_digest(),
            "868263c42249ab1a290c81eadf33aac15bccb7f3ffde03839dc294a6fcd2618a"
        );
        assert_eq!(
            outcome.historical_declaration_digest(),
            "6b4674f43a2612a09ca55a1c2b1f45dc1da3ffc97c816a14195704205f7319da"
        );
        assert_eq!(
            outcome.historical_lock_digest(),
            "f02d2edf477c85b2c4ef9607d2989dd8667d8cb34e199eca7ca42c1536ab08ba"
        );
        assert_ne!(
            outcome.declaration_digest(),
            outcome.historical_declaration_digest(),
            "the declaration is re-rendered in the current schema"
        );
        assert_ne!(
            outcome.lock_digest(),
            outcome.historical_lock_digest(),
            "the lock is re-derived as schema version 4"
        );
        assert_eq!(outcome.dropped_top_level_keys(), ["profile".to_owned()]);
        let root = stages.join("retained").join(KNOWN_GOOD_SIDE);
        let lock = load_workspace_lock(&root)
            .expect("restored lock loads")
            .expect("restored lock exists");
        assert_eq!(lock.schema_version, 4);
        assert_eq!(lock.modules[0].digest, outcome.component_digest());
        assert_eq!(
            fs::read(root.join(
                "plugins/rust-outline/rust-source-outline.component.wasm"
            ))
            .expect("restored component"),
            component
        );
        assert_eq!(
            fs::read(root.join("plugins/rust-outline/module-manifest.toml"))
                .expect("restored module manifest"),
            RETAINED_MANIFEST.as_bytes()
        );
        let declaration = fs::read_to_string(root.join("siralos.toml"))
            .expect("declaration");
        assert!(!declaration.contains("[profile]"), "{declaration}");
        assert_eq!(outcome.candidate().entries().len(), 2);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn stage_arguments_resolve_lexically_against_the_workspace() {
        let base = scratch("resolve");
        let workspace = base.join("ws");
        fs::create_dir_all(&workspace).expect("workspace");
        assert_eq!(
            resolve_stage_argument(&workspace, Path::new("../out")),
            base.join("out")
        );
        assert_eq!(
            resolve_stage_argument(&workspace, &base.join("a/../b")),
            base.join("b")
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn the_repository_root_walks_to_the_nearest_git_entry() {
        let base = scratch("repo");
        let repo = base.join("repo");
        let nested = repo.join("a/b");
        fs::create_dir_all(&nested).expect("nested");
        fs::create_dir_all(repo.join(".git")).expect("git marker");
        assert_eq!(
            find_repository_root(&nested).as_deref(),
            Some(repo.as_path())
        );
        let outside = base.join("outside");
        fs::create_dir_all(&outside).expect("outside");
        assert_eq!(find_repository_root(&outside), None);
        let _ = fs::remove_dir_all(base);
    }
}
