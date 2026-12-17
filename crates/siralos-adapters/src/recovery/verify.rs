//! Verification of a staged known-good module artifact (item 5, slice S3).
//!
//! `recovery stage` publishes a stage whose `known-good/` side holds the
//! module component, its manifest, a current-schema declaration, and a schema
//! version 4 lock. This module proves the first Phase 7 criterion against that
//! stage: the known-good artifact runs from its stored inputs.
//!
//! The flow never builds and never spawns:
//!
//! 1. the staged known-good root is opened and its stored bytes are
//!    cross-checked (declaration digest, module manifest digest, component
//!    SHA-256, and the restored lock's module digest all agree);
//! 2. the existing selection path names the one rust_outline module, and an
//!    attempt-scoped approval is minted from the staged declaration;
//! 3. the existing activation path validates that exact `(id, ABI, digest)`
//!    approval and compiles the component;
//! 4. one fixture input is stored under the stage at a fixed stage-relative
//!    path and re-read, so the bytes the guest receives are the bytes the
//!    stage holds;
//! 5. the activated tool is invoked exactly once on the stored fixture, and
//!    the canonical result digest is reported.
//!
//! Nothing here writes the recovery ledger (slice S5 owns that). The only
//! write is the fixture file under the stage root: the input the later ledger
//! binds. Every report field is an identifier, a digest, or a stage-relative
//! path, so the report can be printed and bound without carrying a filesystem
//! path.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::json;
use siralos_core::identity::{canonicalize_json, sha256_hex, sha256_hex_str};
use siralos_core::provider::ToolExecutionResult;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};
use siralos_core::tool::permission::{PermissionRule, ReadPolicy};

use crate::config::ModuleApproval;
use crate::module::manifest::load_module_declarations;
use crate::recovery::stage::{
    KNOWN_GOOD_SIDE, canonical_directory, is_within,
};
use crate::tool::rust_outline::{
    PrebuiltOutline, RustOutlineTool, activate_prebuilt_outline,
    select_prebuilt_outline,
};
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

/// The stage-relative directory that holds the verification fixture.
pub const VERIFY_FIXTURE_SIDE: &str = "fixture";
/// The stage-relative fixture file name.
pub const VERIFY_FIXTURE_FILE: &str = "outline-input.rs";
/// The stage-relative path of the stored verification fixture.
pub const VERIFY_FIXTURE_PATH: &str = "fixture/outline-input.rs";
/// Maximum bytes of one verification fixture.
pub const MAX_VERIFY_FIXTURE_BYTES: usize = 128 * 1024;

/// The fixed source the verification guest outlines without `--fixture`.
///
/// The text is intentionally small and declaration-dense: a successful run
/// proves the artifact parsed source and returned a bounded result, not that
/// the fixture happened to be empty.
pub const DEFAULT_FIXTURE_SOURCE: &str = "\
// siralos recovery verify fixture\n\
pub struct StagedKnownGood {\n\
    pub component_digest: u64,\n\
}\n\
\n\
pub enum VerifyOutcome {\n\
    Passed,\n\
    Refused,\n\
}\n\
\n\
pub const VERIFY_ATTEMPTS: u32 = 1;\n\
\n\
pub fn verify_known_good(attempts: u32) -> VerifyOutcome {\n\
    if attempts == VERIFY_ATTEMPTS {\n\
        VerifyOutcome::Passed\n\
    } else {\n\
        VerifyOutcome::Refused\n\
    }\n\
}\n";

/// Digest domain of the canonical tool result.
const RESULT_DIGEST_DOMAIN: &str = "RecoveryVerifyResult";
const NUL_FIELD: char = '\u{0}';

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn stage_path_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StagePathInvalid,
        "the stage root is missing, a link, or not a directory",
    )
}

fn stage_inside() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageInsideRepository,
        "the stage root is inside the repository, the workspace, or the module tree",
    )
}

fn declaration_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StageDeclarationInvalid, detail)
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

fn fixture_invalid(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::VerifyFixtureInvalid, detail)
}

fn stage_io(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::StageIo, detail)
}

fn stage_entry_invalid() -> RecoveryRefusal {
    refusal(
        RefusalCode::StageEntryInvalid,
        "a staged entry is a symlink, a junction, or not a regular file",
    )
}

fn activation_failed() -> RecoveryRefusal {
    refusal(
        RefusalCode::VerifyActivationFailed,
        "the staged known-good artifact was not authorized or activated",
    )
}

/// One staged-known-good verification request.
///
/// The stage root is the directory `recovery stage` published. The repository
/// root is only a containment guard: the fixture is the one write, and it is
/// refused anywhere the staging command would refuse to write. The command
/// derives that guard from the stage root itself (there is no `--repository`
/// override, unlike `recovery stage`), so a stage outside any repository has
/// no repository guard to apply. The fixture path names the source to store;
/// without one the fixed `DEFAULT_FIXTURE_SOURCE` is stored, and the stage
/// keeps only the last stored input.
#[derive(Debug, Clone, Copy)]
pub struct VerifyRequest<'a> {
    stage: &'a Path,
    repository: Option<&'a Path>,
    fixture: Option<&'a Path>,
}

impl<'a> VerifyRequest<'a> {
    /// Build one verification request.
    #[must_use]
    pub fn new(
        stage: &'a Path,
        repository: Option<&'a Path>,
        fixture: Option<&'a Path>,
    ) -> Self {
        Self { stage, repository, fixture }
    }
}

/// One successful staged-known-good verification.
///
/// The module identity is the exact tuple the artifact was activated under;
/// the fixture and result digests are the evidence a later slice binds into
/// the recovery ledger. There is no path field except the fixed
/// stage-relative fixture path, so a report is path-free by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedKnownGood {
    module_id: String,
    module_abi: String,
    module_digest: String,
    fixture_digest: String,
    output_digest: String,
    declarations: usize,
}

impl VerifiedKnownGood {
    /// The module id the artifact was activated under.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The exact module ABI version the approval bound.
    #[must_use]
    pub fn module_abi(&self) -> &str {
        &self.module_abi
    }

    /// The component SHA-256 (lowercase hex, without the `sha256:` prefix).
    #[must_use]
    pub fn module_digest(&self) -> &str {
        &self.module_digest
    }

    /// The stage-relative path of the stored fixture input.
    #[must_use]
    pub fn fixture_path(&self) -> &'static str {
        VERIFY_FIXTURE_PATH
    }

    /// The SHA-256 of the stored fixture bytes the guest received.
    #[must_use]
    pub fn fixture_digest(&self) -> &str {
        &self.fixture_digest
    }

    /// The domain-separated SHA-256 of the canonical tool result.
    #[must_use]
    pub fn output_digest(&self) -> &str {
        &self.output_digest
    }

    /// The number of top-level declarations the guest returned.
    #[must_use]
    pub fn declarations(&self) -> usize {
        self.declarations
    }
}

/// The staged known-good bytes after their cross-check.
struct StagedKnownGood {
    declaration_id: String,
    component_digest: String,
    abi: String,
}

/// The canonical digest of one payload under a domain separator.
fn canonical_digest(domain: &str, payload: &str) -> String {
    let mut text = String::new();
    text.push_str("siralos:");
    text.push_str(domain);
    text.push_str(":v1");
    text.push(NUL_FIELD);
    text.push_str(payload);
    sha256_hex_str(&text)
}

/// The domain-separated digest of one successful tool result.
///
/// The canonical JSON binds the summary and the structured output, so the
/// digest S5 records names the exact result the guest returned; a change to
/// the domain or the canonical form changes the value, which is why the
/// digest is pinned by a test with a fixed payload.
pub(crate) fn result_digest(
    summary: &str,
    output: &serde_json::Value,
) -> String {
    canonical_digest(
        RESULT_DIGEST_DOMAIN,
        &canonicalize_json(&json!({
            "summary": summary,
            "output": output,
        })),
    )
}

/// Resolve the stage root and refuse one that sits inside the repository.
fn resolve_stage(
    stage: &Path,
    repository: Option<&Path>,
) -> Result<PathBuf, RecoveryRefusal> {
    let stage =
        canonical_directory(stage).map_err(|_| stage_path_invalid())?;
    if let Some(repository) = repository {
        let repository = canonical_directory(repository)
            .map_err(|_| stage_path_invalid())?;
        if is_within(&stage, &repository) {
            return Err(stage_inside());
        }
    }
    Ok(stage)
}

/// The canonical known-good root under one stage.
fn known_good_root(stage: &Path) -> Result<PathBuf, RecoveryRefusal> {
    let root = stage.join(KNOWN_GOOD_SIDE);
    let metadata = fs::symlink_metadata(&root).map_err(|_| {
        restore_failed("the staged known-good root is missing")
    })?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(restore_failed(
            "the staged known-good root is a link or not a directory",
        ));
    }
    canonical_directory(&root).map_err(|_| {
        restore_failed("the staged known-good root is unreadable")
    })
}

/// Read the staged known-good bytes and require every stored digest to agree.
///
/// This is the "stored inputs" precondition, not a second selection path:
/// the stage is a narrowed one-module restore, so the declaration, the module
/// manifest, the component, and the restored lock must all name one identity.
/// The cross-check is the restore's own reader, applied to the restored root,
/// so a staged artifact and a freshly staged artifact are judged by the same
/// code. The lock must be the schema version 4 lock the stage writes.
fn read_staged_known_good(
    known_good: &Path,
) -> Result<StagedKnownGood, RecoveryRefusal> {
    let loaded = load_module_declarations(known_good).map_err(|_| {
        declaration_invalid("the staged declaration could not be read")
    })?;
    if !loaded.failures.is_empty() {
        return Err(declaration_invalid(
            "the staged declaration holds an invalid module entry",
        ));
    }
    let [declaration] = loaded.declarations.as_slice() else {
        return Err(declaration_invalid(
            "the staged declaration does not name exactly one module",
        ));
    };
    let source =
        crate::recovery::stage::read_known_good(known_good, declaration)?;
    if source.abi != crate::module::RUST_OUTLINE_ABI {
        return Err(declaration_invalid(
            "the staged module manifest does not declare the outline ABI",
        ));
    }
    if source.lock_schema_version != 4 {
        return Err(restore_failed(
            "the staged known-good lock is not schema version 4",
        ));
    }
    Ok(StagedKnownGood {
        declaration_id: declaration.id.clone(),
        component_digest: source.component_digest,
        abi: source.abi,
    })
}

/// The workspace-read policy the activated verification tool holds.
///
/// The verification path has already read and hashed the exact source it
/// hands the guest, so the tool's own workspace read is denied rather than
/// widened: a verification run that started reading the stage through the
/// model-facing path would be a different effect than the one being proved.
fn verification_policy() -> ReadPolicy {
    ReadPolicy::new(PermissionRule::Deny, Vec::new())
}

/// Mint the attempt-scoped approval from the staged declaration.
///
/// The tuple comes from the selection the staged declaration produced; it is
/// built for this attempt, matched once by the existing activation path, and
/// never persisted or read from the trusted user configuration.
fn attempt_approval(prebuilt: &PrebuiltOutline) -> ModuleApproval {
    ModuleApproval {
        id: prebuilt.id.clone(),
        abi: prebuilt.abi.clone(),
        digest: prebuilt.digest.clone(),
    }
}

/// Select, approve, and activate the staged known-good artifact.
///
/// No fixture is read and nothing is written here, so every refusal in this
/// step leaves the stage byte-unchanged and registers no tool.
fn activate_staged(
    stage: &Path,
) -> Result<(RustOutlineTool, StagedKnownGood), RecoveryRefusal> {
    let known_good = known_good_root(stage)?;
    let staged = read_staged_known_good(&known_good)?;
    let prebuilt = select_prebuilt_outline(&known_good)
        .map_err(|_| {
            declaration_invalid(
                "the staged declaration does not select one rust_outline module",
            )
        })?
        .ok_or_else(|| {
            declaration_invalid(
                "the staged declaration names no rust_outline module",
            )
        })?;
    if prebuilt.id != staged.declaration_id
        || prebuilt.abi != staged.abi
        || prebuilt.digest != staged.component_digest
    {
        return Err(component_mismatch());
    }
    let approval = attempt_approval(&prebuilt);
    let Some((tool, record)) = activate_prebuilt_outline(
        &known_good,
        Some(&approval),
        verification_policy(),
    )
    .map_err(|_| activation_failed())?
    else {
        return Err(activation_failed());
    };
    if record.digest != format!("sha256:{}", staged.component_digest) {
        return Err(component_mismatch());
    }
    Ok((tool, staged))
}

/// Read the fixture source the attempt will store, or the fixed default.
fn read_fixture_source(
    fixture: Option<&Path>,
) -> Result<String, RecoveryRefusal> {
    let Some(fixture) = fixture else {
        return Ok(DEFAULT_FIXTURE_SOURCE.to_owned());
    };
    let bytes =
        match read_complete_file_bounded(fixture, MAX_VERIFY_FIXTURE_BYTES) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err(fixture_invalid(
                    "the fixture exceeds its byte bound",
                ));
            }
            BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                return Err(fixture_invalid(
                    "the fixture is missing or unreadable",
                ));
            }
        };
    String::from_utf8(bytes)
        .map_err(|_| fixture_invalid("the fixture is not valid UTF-8"))
}

/// Store one fixture under the stage at the fixed stage-relative path.
///
/// The write is atomic (a unique sibling file renamed over the target), and
/// byte-identical content is reused rather than rewritten, so a repeated
/// verification of the same stage leaves the same bytes. A refusal before the
/// side directory is created leaves the stage unchanged; a write failure
/// after it is created can leave an empty `fixture/` side, never a partial
/// file.
fn store_fixture(stage: &Path, bytes: &[u8]) -> Result<(), RecoveryRefusal> {
    let side = stage.join(VERIFY_FIXTURE_SIDE);
    match fs::symlink_metadata(&side) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(stage_entry_invalid());
            }
        }
        Err(_) => {
            fs::create_dir(&side).map_err(|_| {
                stage_io(
                    "the verification fixture directory could not be created",
                )
            })?;
        }
    }
    let target = side.join(VERIFY_FIXTURE_FILE);
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(stage_entry_invalid());
        }
        if let BoundedFileRead::Complete(existing) =
            read_complete_file_bounded(&target, MAX_VERIFY_FIXTURE_BYTES)
        {
            if existing == bytes {
                return Ok(());
            }
        }
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let temporary = side.join(format!(
        ".{VERIFY_FIXTURE_FILE}-{}-{nonce}.tmp",
        std::process::id()
    ));
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| fs::rename(&temporary, &target));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(stage_io("the verification fixture could not be stored"));
    }
    Ok(())
}

/// Read the stored fixture back and require it to be the input just written.
fn read_stored_fixture(
    stage: &Path,
    expected: &str,
) -> Result<String, RecoveryRefusal> {
    let path = stage.join(VERIFY_FIXTURE_SIDE).join(VERIFY_FIXTURE_FILE);
    let bytes =
        match read_complete_file_bounded(&path, MAX_VERIFY_FIXTURE_BYTES) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err(fixture_invalid(
                    "the stored fixture exceeds its byte bound",
                ));
            }
            BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                return Err(fixture_invalid(
                    "the stored fixture is missing or unreadable",
                ));
            }
        };
    let stored = String::from_utf8(bytes).map_err(|_| {
        fixture_invalid("the stored fixture is not valid UTF-8")
    })?;
    if stored != expected {
        return Err(fixture_invalid(
            "the stored fixture is not the fixture just written",
        ));
    }
    Ok(stored)
}

/// The fixed, path-free refusal of one non-success tool result.
///
/// The remaining variants are intentionally equivalent here: every one means
/// the guest did not return a bounded outline, and the ledger records the
/// same `RECOVERY_VERIFY_TOOL_CALL_FAILED` code for all of them.
fn tool_failed(result: &ToolExecutionResult) -> RecoveryRefusal {
    let detail = match result {
        ToolExecutionResult::InvalidInput { .. } => {
            "the stored fixture is not valid outline input"
        }
        ToolExecutionResult::Cancelled { .. } => {
            "the verification tool call was cancelled"
        }
        ToolExecutionResult::OutputLimit { .. } => {
            "the verification tool result exceeded its bound"
        }
        ToolExecutionResult::Denied { .. }
        | ToolExecutionResult::SandboxDenied { .. }
        | ToolExecutionResult::SandboxUnavailable { .. } => {
            "the verification tool call was denied"
        }
        ToolExecutionResult::Unavailable { .. } => {
            "the verification tool is unavailable"
        }
        ToolExecutionResult::Success { .. }
        | ToolExecutionResult::Conflict { .. }
        | ToolExecutionResult::Failed { .. }
        | ToolExecutionResult::TimedOut { .. }
        | ToolExecutionResult::WorkspaceViolation { .. } => {
            "the verification tool call failed"
        }
    };
    refusal(RefusalCode::VerifyToolCallFailed, detail)
}

/// Verify one staged known-good artifact against its stored inputs.
///
/// The fixture source is read and validated before the artifact is activated,
/// so an invalid input refuses without compiling the component. The stored
/// known-good bytes are never modified; the only write is the fixture file,
/// and it happens only after the artifact has passed selection and
/// activation. A failure after the fixture side is created can leave an
/// empty `fixture/` side; a stored fixture is never partial.
///
/// # Errors
///
/// Returns a typed `RecoveryRefusal` for a stage that is missing, inside the
/// repository, or not a narrowed single-module stage
/// (`RECOVERY_STAGE_PATH_INVALID`, `RECOVERY_STAGE_INSIDE_REPOSITORY`,
/// `RECOVERY_STAGE_DECLARATION_INVALID`); for a known-good manifest or lock
/// that is missing or invalid, and for a lock that is not schema version 4
/// (`KNOWN_GOOD_RESTORE_FAILED`); for component bytes that disagree with the
/// module manifest, the declaration, or the lock
/// (`COMPONENT_DIGEST_MISMATCH`); for a fixture that is missing, oversized,
/// not UTF-8, or not the bytes the stage holds
/// (`RECOVERY_VERIFY_FIXTURE_INVALID`); for a fixture side or target that is
/// a link or not a regular file (`RECOVERY_STAGE_ENTRY_INVALID`); for a
/// fixture that cannot be stored (`RECOVERY_STAGE_IO`); for an artifact the
/// existing approval gate refuses to activate
/// (`RECOVERY_VERIFY_ACTIVATION_FAILED`); and for a guest call that does not
/// return a bounded outline (`RECOVERY_VERIFY_TOOL_CALL_FAILED`). Every
/// refusal detail is fixed text.
/// `RECOVERY_TIMEOUT` is returned when a caller-supplied attempt deadline
/// has passed at a phase boundary.
pub fn verify(
    request: &VerifyRequest<'_>,
) -> Result<VerifiedKnownGood, RecoveryRefusal> {
    verify_within(request, None)
}

/// Verify one staged known-good artifact, checking the attempt's absolute
/// wall-clock deadline before and after each phase.
///
/// Activation and the single guest call are individually bounded by the
/// component's fixed size and fuel limit; the deadline check makes a step
/// that has already consumed the attempt budget a typed timeout rather than
/// a success or a later-step pass.
pub(crate) fn verify_within(
    request: &VerifyRequest<'_>,
    deadline: Option<Instant>,
) -> Result<VerifiedKnownGood, RecoveryRefusal> {
    check_deadline(deadline)?;
    let fixture = read_fixture_source(request.fixture)?;
    check_deadline(deadline)?;
    let stage = resolve_stage(request.stage, request.repository)?;
    check_deadline(deadline)?;
    let (tool, staged) = activate_staged(&stage)?;
    check_deadline(deadline)?;
    store_fixture(&stage, fixture.as_bytes())?;
    check_deadline(deadline)?;
    let stored = read_stored_fixture(&stage, &fixture)?;
    check_deadline(deadline)?;
    let fixture_digest = sha256_hex(stored.as_bytes());
    let result = tool.execute_source(&stored);
    check_deadline(deadline)?;
    let ToolExecutionResult::Success { summary, output } = result else {
        return Err(tool_failed(&result));
    };
    let declarations = output
        .get("declarations")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let output_digest = result_digest(&summary, &output);
    Ok(VerifiedKnownGood {
        module_id: staged.declaration_id,
        module_abi: staged.abi,
        module_digest: staged.component_digest,
        fixture_digest,
        output_digest,
        declarations,
    })
}

/// Refuse with the one timeout code once the absolute deadline has passed.
fn check_deadline(deadline: Option<Instant>) -> Result<(), RecoveryRefusal> {
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err(refusal(
            RefusalCode::RecoveryTimeout,
            "the verification step outlived the attempt budget",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    use siralos_core::composition::lock::{
        LockHostIdentity, LockModuleIdentity, LockRenderer,
        create_workspace_lock, create_workspace_lock_v4,
    };
    use siralos_core::identity::sha256_hex;
    use siralos_core::recovery::RecoveryRefusal;
    use siralos_core::tool::permission::{PermissionRule, ReadPolicy};
    use siralos_core::tool::registry::{Tool, ToolRegistry};

    use super::{
        DEFAULT_FIXTURE_SOURCE, MAX_VERIFY_FIXTURE_BYTES, VERIFY_FIXTURE_FILE,
        VERIFY_FIXTURE_PATH, VERIFY_FIXTURE_SIDE, VerifyRequest,
        attempt_approval, known_good_root, read_fixture_source,
        read_staged_known_good, read_stored_fixture, store_fixture, verify,
        verify_within,
    };
    use crate::config::ModuleApproval;
    use crate::lockfile::render_workspace_lock;
    use crate::module::{ModuleRecord, RUST_OUTLINE_ABI};
    use crate::recovery::stage::{KNOWN_GOOD_SIDE, StageRequest, stage};
    use crate::tool::rust_outline::{
        RustOutlineTool, activate_prebuilt_outline, select_prebuilt_outline,
    };

    const COMPONENT: &[u8] = b"not a component";
    const MODULE_ID: &str = "rust-outline";
    const MODULE_PATH: &str = "plugins/rust-outline";
    const COMPONENT_FILE: &str = "rust-outline.component.wasm";

    struct Fixture {
        base: PathBuf,
        workspace: PathBuf,
        stages: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-verify-{label}-{}-{}",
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

    fn fixture(label: &str) -> Fixture {
        let base = scratch(label);
        let workspace = base.join("ws");
        let stages = base.join("stages");
        fs::create_dir_all(&stages).expect("stage parent");
        let module = workspace.join(MODULE_PATH);
        let digest = sha256_hex(COMPONENT);
        write_file(
            &module.join("module-manifest.toml"),
            format!(
                "id = \"{MODULE_ID}\"\ndigest = \"{digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
            )
            .as_bytes(),
        );
        write_file(&module.join(COMPONENT_FILE), COMPONENT);
        write_file(
            &workspace.join("siralos.toml"),
            format!(
                "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{digest}\"\n"
            )
            .as_bytes(),
        );
        let lock = create_workspace_lock_v4(
            &[LockModuleIdentity {
                id: MODULE_ID.to_owned(),
                path: MODULE_PATH.to_owned(),
                digest,
            }],
            &[],
            &LockHostIdentity {
                host_version: "0.0.0".to_owned(),
                renderer: Some(LockRenderer::Tui),
                layout_digest: None,
                guidance_digest: None,
            },
        )
        .expect("fixture lock");
        write_file(
            &workspace.join("siralos.lock"),
            render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
        );
        Fixture { base, workspace, stages }
    }

    fn staged(fixture: &Fixture, name: &str) -> PathBuf {
        let root = fixture.stages.join(name);
        stage(&StageRequest::new(&fixture.workspace, None, MODULE_ID, &root))
            .expect("fixture stages");
        root
    }

    fn deny_policy() -> ReadPolicy {
        ReadPolicy::new(PermissionRule::Deny, Vec::new())
    }

    fn refusal_code<T>(result: Result<T, RecoveryRefusal>) -> String {
        match result {
            Ok(_) => panic!("the verification unexpectedly succeeded"),
            Err(refusal) => refusal.code_str().to_owned(),
        }
    }

    /// Register the activation result exactly as a session would: one tool on
    /// success, nothing on a refusal.
    fn activation_error(
        result: Result<Option<(RustOutlineTool, ModuleRecord)>, String>,
    ) -> String {
        match result {
            Ok(_) => panic!("the activation unexpectedly produced a tool"),
            Err(error) => error,
        }
    }

    fn registry_for(
        activation: Result<Option<(RustOutlineTool, ModuleRecord)>, String>,
    ) -> ToolRegistry {
        let tools: Vec<Box<dyn Tool>> = match activation {
            Ok(Some((tool, _record))) => vec![Box::new(tool)],
            Ok(None) | Err(_) => Vec::new(),
        };
        ToolRegistry::new(tools).expect("registry")
    }

    #[test]
    fn a_flipped_component_byte_refuses_with_the_digest_code_and_no_tool() {
        let fixture = fixture("flip");
        let stage_root = staged(&fixture, "kg");
        let component = stage_root
            .join(KNOWN_GOOD_SIDE)
            .join(MODULE_PATH)
            .join(COMPONENT_FILE);
        let mut bytes = fs::read(&component).expect("staged component");
        bytes[0] ^= 0x01;
        fs::write(&component, &bytes).expect("flipped component");

        let refused = verify(&VerifyRequest::new(&stage_root, None, None));
        assert_eq!(refusal_code(refused), "COMPONENT_DIGEST_MISMATCH");
        assert!(
            !stage_root.join(VERIFY_FIXTURE_SIDE).exists(),
            "a refused verification stores no fixture"
        );

        // Even an approval that names the flipped bytes cannot activate the
        // module: the existing selection path re-derives the component
        // digest and refuses before the approval is examined or anything is
        // compiled. What a session's registration seam receives is that Err,
        // so no tool is registered.
        let activation = activate_prebuilt_outline(
            &stage_root.join(KNOWN_GOOD_SIDE),
            Some(&ModuleApproval {
                id: MODULE_ID.to_owned(),
                abi: RUST_OUTLINE_ABI.to_owned(),
                digest: sha256_hex(&bytes),
            }),
            deny_policy(),
        );
        let error = activation_error(activation);
        assert!(error.contains("rust_outline module rejected"), "{error}");
        assert!(error.contains("COMPONENT_DIGEST_MISMATCH"), "{error}");
        let registry = registry_for(Err(error));
        assert!(
            registry.get("rust_outline").is_none(),
            "a refused activation registers no tool"
        );
    }

    #[test]
    fn a_removed_or_mismatched_approval_uses_the_existing_refusal_and_no_tool()
    {
        let fixture = fixture("approval");
        let stage_root = staged(&fixture, "kg");
        let known_good = stage_root.join(KNOWN_GOOD_SIDE);

        let missing =
            activate_prebuilt_outline(&known_good, None, deny_policy());
        let error = activation_error(missing);
        assert_eq!(error, "rust_outline requires Host approval");
        assert!(registry_for(Err(error)).get("rust_outline").is_none());

        let staged = read_staged_known_good(
            &known_good_root(&stage_root).expect("root"),
        )
        .expect("staged known-good");
        for wrong in [
            ModuleApproval {
                id: "other".to_owned(),
                abi: RUST_OUTLINE_ABI.to_owned(),
                digest: staged.component_digest.clone(),
            },
            ModuleApproval {
                id: MODULE_ID.to_owned(),
                abi: "siralos:other-abi@0.1.0".to_owned(),
                digest: staged.component_digest.clone(),
            },
            ModuleApproval {
                id: MODULE_ID.to_owned(),
                abi: RUST_OUTLINE_ABI.to_owned(),
                digest: "0".repeat(64),
            },
        ] {
            let refused = activate_prebuilt_outline(
                &known_good,
                Some(&wrong),
                deny_policy(),
            );
            let error = activation_error(refused);
            assert_eq!(error, "rust_outline Host approval does not match");
            assert!(registry_for(Err(error)).get("rust_outline").is_none());
        }

        // The exact minted approval is the one the verification uses; the fake
        // bytes then reach compilation and fail there, still with no tool.
        let prebuilt = select_prebuilt_outline(&known_good)
            .expect("selection")
            .expect("one module");
        let approval = attempt_approval(&prebuilt);
        let compiled = activate_prebuilt_outline(
            &known_good,
            Some(&approval),
            deny_policy(),
        );
        let error = activation_error(compiled);
        assert!(error.contains("artifact invalid"), "{error}");
        assert!(
            registry_for(Err(error)).get("rust_outline").is_none(),
            "an artifact that fails validation registers no tool"
        );

        let refused = verify(&VerifyRequest::new(&stage_root, None, None));
        assert_eq!(refusal_code(refused), "RECOVERY_VERIFY_ACTIVATION_FAILED");
    }

    #[test]
    fn an_absent_stage_or_known_good_root_is_refused() {
        let base = scratch("absent");
        assert_eq!(
            refusal_code(verify(&VerifyRequest::new(
                &base.join("missing"),
                None,
                None,
            ))),
            "RECOVERY_STAGE_PATH_INVALID"
        );
        let fixture = fixture("no-known-good");
        let empty_stage = fixture.stages.join("empty");
        fs::create_dir_all(&empty_stage).expect("empty stage");
        assert_eq!(
            refusal_code(verify(&VerifyRequest::new(
                &empty_stage,
                None,
                None
            ))),
            "KNOWN_GOOD_RESTORE_FAILED"
        );
        assert!(!empty_stage.join(VERIFY_FIXTURE_SIDE).exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn verify_within_an_expired_budget_is_a_typed_timeout_and_writes_nothing()
    {
        let fixture = fixture("deadline");
        let stage_root = staged(&fixture, "kg");
        let refused = verify_within(
            &VerifyRequest::new(&stage_root, None, None),
            Some(Instant::now()),
        );
        assert_eq!(refusal_code(refused), "RECOVERY_TIMEOUT");
        assert!(
            !stage_root.join(VERIFY_FIXTURE_SIDE).exists(),
            "an expired verification stores no fixture"
        );
    }

    #[test]
    fn a_stage_inside_the_repository_is_refused_before_any_write() {
        let fixture = fixture("inside-repository");
        let stage_root = staged(&fixture, "kg");
        assert_eq!(
            refusal_code(verify(&VerifyRequest::new(
                &stage_root,
                Some(&fixture.base),
                None,
            ))),
            "RECOVERY_STAGE_INSIDE_REPOSITORY"
        );
        assert!(!stage_root.join(VERIFY_FIXTURE_SIDE).exists());
    }

    #[test]
    fn the_fixture_is_stored_under_the_stage_and_reused_or_replaced() {
        let fixture = fixture("store");
        let stage_root = staged(&fixture, "kg");
        assert_eq!(VERIFY_FIXTURE_PATH, "fixture/outline-input.rs");
        assert_eq!(VERIFY_FIXTURE_SIDE, "fixture");
        assert_eq!(VERIFY_FIXTURE_FILE, "outline-input.rs");

        store_fixture(&stage_root, DEFAULT_FIXTURE_SOURCE.as_bytes())
            .expect("stored");
        let path =
            stage_root.join(VERIFY_FIXTURE_SIDE).join(VERIFY_FIXTURE_FILE);
        assert_eq!(
            fs::read(&path).expect("stored fixture"),
            DEFAULT_FIXTURE_SOURCE.as_bytes()
        );
        let entries: Vec<String> =
            fs::read_dir(stage_root.join(VERIFY_FIXTURE_SIDE))
                .expect("fixture side")
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
        assert_eq!(entries, [VERIFY_FIXTURE_FILE.to_owned()]);

        store_fixture(&stage_root, DEFAULT_FIXTURE_SOURCE.as_bytes())
            .expect("identical bytes are reused");
        assert_eq!(
            read_stored_fixture(&stage_root, DEFAULT_FIXTURE_SOURCE)
                .expect("stored fixture"),
            DEFAULT_FIXTURE_SOURCE
        );

        let other = "pub fn other() -> u8 { 1 }\n";
        store_fixture(&stage_root, other.as_bytes()).expect("replaced");
        assert_eq!(
            fs::read(&path).expect("replaced fixture"),
            other.as_bytes()
        );
        assert_eq!(
            refusal_code(read_stored_fixture(
                &stage_root,
                DEFAULT_FIXTURE_SOURCE
            )),
            "RECOVERY_VERIFY_FIXTURE_INVALID"
        );
    }

    #[test]
    fn every_non_success_tool_result_maps_to_the_one_tool_call_code() {
        use siralos_core::provider::ToolExecutionResult;
        let cases = [
            ToolExecutionResult::InvalidInput { message: String::new() },
            ToolExecutionResult::Cancelled { message: String::new() },
            ToolExecutionResult::OutputLimit { message: String::new() },
            ToolExecutionResult::Denied { message: String::new() },
            ToolExecutionResult::Failed { message: String::new() },
            ToolExecutionResult::Unavailable { message: String::new() },
            ToolExecutionResult::TimedOut { message: String::new() },
            ToolExecutionResult::Conflict { message: String::new() },
            ToolExecutionResult::SandboxDenied { message: String::new() },
            ToolExecutionResult::SandboxUnavailable { message: String::new() },
            ToolExecutionResult::WorkspaceViolation { message: String::new() },
        ];
        for result in &cases {
            let refusal = super::tool_failed(result);
            assert_eq!(
                refusal.code_str(),
                "RECOVERY_VERIFY_TOOL_CALL_FAILED",
                "{result:?}"
            );
            assert!(!refusal.detail().is_empty(), "{result:?}");
        }
    }

    #[test]
    fn an_invalid_fixture_source_is_refused_with_its_code() {
        let base = scratch("fixture-source");
        assert_eq!(
            read_fixture_source(None).expect("default fixture"),
            DEFAULT_FIXTURE_SOURCE
        );
        write_file(
            &base.join("big.rs"),
            &vec![b'a'; MAX_VERIFY_FIXTURE_BYTES + 1],
        );
        assert_eq!(
            refusal_code(read_fixture_source(Some(&base.join("big.rs")))),
            "RECOVERY_VERIFY_FIXTURE_INVALID"
        );
        write_file(&base.join("binary.rs"), &[0xff, 0xfe, 0xfd]);
        assert_eq!(
            refusal_code(read_fixture_source(Some(&base.join("binary.rs")))),
            "RECOVERY_VERIFY_FIXTURE_INVALID"
        );
        assert_eq!(
            refusal_code(read_fixture_source(Some(&base.join("missing.rs")))),
            "RECOVERY_VERIFY_FIXTURE_INVALID"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_known_good_lock_that_is_not_schema_version_4_is_refused() {
        let fixture = fixture("legacy-lock");
        let stage_root = staged(&fixture, "kg");
        let legacy = create_workspace_lock(
            Some(&"a".repeat(64)),
            &[LockModuleIdentity {
                id: MODULE_ID.to_owned(),
                path: MODULE_PATH.to_owned(),
                digest: sha256_hex(COMPONENT),
            }],
        )
        .expect("version 1 lock");
        fs::write(
            stage_root.join(KNOWN_GOOD_SIDE).join("siralos.lock"),
            render_workspace_lock(&legacy).expect("version 1 lock bytes"),
        )
        .expect("legacy lock");
        let refused = verify(&VerifyRequest::new(&stage_root, None, None));
        let failure = match refused {
            Ok(_) => panic!("a legacy lock must not verify"),
            Err(refusal) => refusal,
        };
        assert_eq!(failure.code_str(), "KNOWN_GOOD_RESTORE_FAILED");
        assert_eq!(
            failure.detail(),
            "the staged known-good lock is not schema version 4"
        );
        assert!(!stage_root.join(VERIFY_FIXTURE_SIDE).exists());
    }

    #[test]
    fn the_result_digest_is_a_pinned_canonical_value() {
        let output = serde_json::json!({
            "declarations": [
                {"name": "verify_known_good", "kind": "function"},
                {"name": "VerifyOutcome", "kind": "enum"},
            ],
            "truncated": false,
        });
        let digest = super::result_digest(
            "outlined 2 top-level declaration(s)",
            &output,
        );
        assert_eq!(
            digest,
            "db729ce811dc2108102ae47ea94843ccb0f362d05425de1c4fcad8dcad7aaadc"
        );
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
    const RETAINED_COMPONENT_DIGEST: &str =
        "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce";

    #[test]
    #[ignore = "requires the in-tree 889,818-byte example artifact; run with --ignored"]
    fn the_known_good_artifact_runs_from_the_stage_and_survives_the_original_workspace()
     {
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
            &workspace.join(MODULE_PATH).join("module-manifest.toml"),
            RETAINED_MANIFEST.as_bytes(),
        );
        let artifact = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../examples/rust-source-outline/target/wasm32-wasip2/release/siralos_rust_source_outline.wasm",
        );
        let component = fs::read(&artifact)
            .expect("the in-tree 889,818-byte example artifact is required");
        write_file(
            &workspace
                .join(MODULE_PATH)
                .join("rust-source-outline.component.wasm"),
            &component,
        );
        let stage_root = stages.join("retained");
        stage(&StageRequest::new(&workspace, None, MODULE_ID, &stage_root))
            .expect("the retained fixture stages");

        let before = verify(&VerifyRequest::new(&stage_root, None, None))
            .expect("the known-good artifact runs from the stage");
        assert_eq!(before.module_id(), MODULE_ID);
        assert_eq!(before.module_abi(), RUST_OUTLINE_ABI);
        assert_eq!(before.module_digest(), RETAINED_COMPONENT_DIGEST);
        assert_eq!(before.fixture_path(), VERIFY_FIXTURE_PATH);
        assert_eq!(
            before.fixture_digest(),
            sha256_hex(DEFAULT_FIXTURE_SOURCE.as_bytes())
        );
        assert_eq!(
            before.declarations(),
            4,
            "the default fixture has four top-level declarations"
        );
        assert_ne!(before.output_digest(), before.fixture_digest());
        let stored = fs::read(
            stage_root.join(VERIFY_FIXTURE_SIDE).join(VERIFY_FIXTURE_FILE),
        )
        .expect("stored fixture");
        assert_eq!(sha256_hex(&stored), before.fixture_digest());
        assert_eq!(
            fs::read(
                stage_root
                    .join(KNOWN_GOOD_SIDE)
                    .join(MODULE_PATH)
                    .join("rust-source-outline.component.wasm")
            )
            .expect("staged component"),
            component,
            "the stage runs the stored component bytes"
        );

        let again = verify(&VerifyRequest::new(&stage_root, None, None))
            .expect("a second run");
        assert_eq!(again, before, "the output digest is stable across runs");

        fs::remove_dir_all(&workspace)
            .expect("the original workspace is deleted");
        let after = verify(&VerifyRequest::new(&stage_root, None, None))
            .expect("the stage still runs without the original workspace");
        assert_eq!(
            after, before,
            "deleting the original tree does not change the staged result"
        );

        let supplied = base.join("supplied.rs");
        write_file(&supplied, b"pub fn supplied() -> u8 { 1 }\n");
        let supplied_report =
            verify(&VerifyRequest::new(&stage_root, None, Some(&supplied)))
                .expect("a supplied fixture runs");
        assert_eq!(supplied_report.declarations(), 1);
        assert_eq!(
            supplied_report.fixture_digest(),
            sha256_hex(b"pub fn supplied() -> u8 { 1 }\n")
        );
        assert_ne!(supplied_report.output_digest(), before.output_digest());

        let restored = verify(&VerifyRequest::new(&stage_root, None, None))
            .expect("the default fixture is stored again");
        assert_eq!(restored, before);
        let _ = fs::remove_dir_all(base);
    }
}
