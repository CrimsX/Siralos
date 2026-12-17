//! Launch the built candidate component once (item 5, slice S5).
//!
//! The launch step is the fourth and last child step. It loads exactly the
//! bytes the declared recipe built, installs them into an attempt-scoped
//! module folder under the stage, authorizes that folder with the attempt's
//! own approval, and invokes the rust_outline tool once on the fixed fixture
//! the verification step stored.
//!
//! The installed module folder under `candidate/` is the install target the
//! stage copied, not the built artifact: the candidate the attempt launches is
//! the artifact the build produced, which is why the approval the plan carries
//! names the declared output digest rather than the installed component
//! digest. Nothing here reads the trusted user configuration, a provider
//! route, or a conversation: the approval comes from the plan and from
//! nowhere else.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use siralos_core::identity::sha256_hex;
use siralos_core::provider::ToolExecutionResult;
use siralos_core::recovery::attempt::ModuleApproval;
use siralos_core::recovery::{RecoveryRefusal, RefusalCode};
use siralos_core::tool::permission::{PermissionRule, ReadPolicy};

use crate::config::ModuleApproval as HostApproval;
use crate::module::manifest::{load_manifest, load_module_declarations};
use crate::recovery::recipe::{
    check_declared_identity, staged_built_component,
};
use crate::recovery::stage::KNOWN_GOOD_SIDE;
use crate::recovery::verify::{
    MAX_VERIFY_FIXTURE_BYTES, VERIFY_FIXTURE_FILE, VERIFY_FIXTURE_SIDE,
    result_digest,
};
use crate::tool::rust_outline::activate_prebuilt_outline;
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};

/// The attempt-scoped launch side under a stage directory.
pub const LAUNCH_SIDE: &str = "launch";

/// The stage-relative declaration file name the launch folder carries.
const DECLARATION_FILE: &str = "siralos.toml";

fn refusal(code: RefusalCode, detail: &'static str) -> RecoveryRefusal {
    RecoveryRefusal::new(code, detail)
}

fn activation_failed(detail: &'static str) -> RecoveryRefusal {
    refusal(RefusalCode::CandidateActivationFailed, detail)
}

/// One launched candidate component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchedCandidate {
    module_id: String,
    module_abi: String,
    component_digest: String,
    fixture_digest: String,
    output_digest: String,
    declarations: usize,
}

impl LaunchedCandidate {
    /// The module id the approval bound.
    #[must_use]
    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    /// The module ABI the approval bound.
    #[must_use]
    pub fn module_abi(&self) -> &str {
        &self.module_abi
    }

    /// The built component digest the approval bound.
    #[must_use]
    pub fn component_digest(&self) -> &str {
        &self.component_digest
    }

    /// The stored fixture digest the guest received.
    #[must_use]
    pub fn fixture_digest(&self) -> &str {
        &self.fixture_digest
    }

    /// The domain-separated digest of the canonical tool result.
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

/// Read the stored fixture and require it to be the input the plan pinned.
fn read_fixture(
    stage: &Path,
    expected_digest: &str,
) -> Result<(String, String), RecoveryRefusal> {
    let path = stage.join(VERIFY_FIXTURE_SIDE).join(VERIFY_FIXTURE_FILE);
    let bytes =
        match read_complete_file_bounded(&path, MAX_VERIFY_FIXTURE_BYTES) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge
            | BoundedFileRead::NotReadable
            | BoundedFileRead::IoError(_) => {
                return Err(refusal(
                    RefusalCode::VerifyFixtureInvalid,
                    "the stored fixture is missing or unreadable",
                ));
            }
        };
    let digest = sha256_hex(&bytes);
    if digest != expected_digest {
        return Err(refusal(
            RefusalCode::VerifyFixtureInvalid,
            "the stored fixture is not the input the plan pinned",
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        refusal(
            RefusalCode::VerifyFixtureInvalid,
            "the stored fixture is not valid UTF-8",
        )
    })?;
    Ok((text, digest))
}

/// Resolve the stage directory without following a link.
fn resolve_stage(stage: &Path) -> Result<PathBuf, RecoveryRefusal> {
    let metadata = fs::symlink_metadata(stage).map_err(|_| {
        refusal(RefusalCode::StagePathInvalid, "the stage root is missing")
    })?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(refusal(
            RefusalCode::StagePathInvalid,
            "the stage root is a link or not a directory",
        ));
    }
    fs::canonicalize(stage).map_err(|_| {
        refusal(RefusalCode::StagePathInvalid, "the stage root is unreadable")
    })
}

/// Install the built component into an attempt-scoped module folder.
///
/// The folder is written fresh at `launch/<attempt>/`: a folder that already
/// exists is refused rather than reused, so a relaunched attempt cannot
/// inherit bytes from a previous run.
fn install_attempt_module(
    stage: &Path,
    attempt: u32,
    module_path: &str,
    component_name: &str,
    component: &[u8],
    approval: &ModuleApproval,
) -> Result<PathBuf, RecoveryRefusal> {
    let (module_id, abi, component_digest) =
        (approval.id(), approval.abi(), approval.digest());
    let side = stage.join(LAUNCH_SIDE);
    let root = side.join(attempt.to_string());
    fs::create_dir_all(&side).map_err(|_| {
        activation_failed("the attempt launch folder could not be created")
    })?;
    fs::create_dir(&root).map_err(|_| {
        activation_failed("the attempt launch folder already exists")
    })?;
    let module_root = crate::workspace::fs::normalize_join(&root, module_path);
    fs::create_dir_all(&module_root).map_err(|_| {
        activation_failed("the attempt module folder could not be created")
    })?;
    let manifest = format!(
        "id = \"{module_id}\"\ndigest = \"{component_digest}\"\nabi = \"{abi}\"\ncomponent = \"{component_name}\"\n"
    );
    fs::write(module_root.join("module-manifest.toml"), manifest).map_err(
        |_| {
            activation_failed(
                "the attempt module manifest could not be written",
            )
        },
    )?;
    fs::write(module_root.join(component_name), component).map_err(|_| {
        activation_failed("the attempt component could not be written")
    })?;
    let declaration_text = format!(
        "[modules.{module_id}]\npath = \"{module_path}\"\ndigest = \"sha256:{component_digest}\"\n"
    );
    fs::write(root.join(DECLARATION_FILE), declaration_text).map_err(
        |_| activation_failed("the attempt declaration could not be written"),
    )?;
    Ok(root)
}

/// Load the built candidate component and invoke the outline tool once.
///
/// The approval is the plan's attempt-scoped tuple: the module id, the
/// outline ABI, and the exact built component digest. A digest disagreement
/// is refused before anything is compiled; a refused activation and a
/// non-success guest call are distinct typed refusals.
///
/// # Errors
///
/// Returns RECOVERY_STAGE_PATH_INVALID for a missing or linked stage,
/// RECOVERY_STAGE_DECLARATION_INVALID when the staged declaration does not
/// name one declared build, COMPONENT_DIGEST_MISMATCH when the built bytes
/// are not the approved bytes, CANDIDATE_ACTIVATION_FAILED when the built
/// component cannot be installed or activated, RECOVERY_VERIFY_FIXTURE_INVALID
/// when the stored fixture is not the pinned input, and
/// CANDIDATE_TOOL_CALL_FAILED when the guest does not return a result.
/// `RECOVERY_TIMEOUT` is returned when a caller-supplied attempt deadline
/// has passed at a phase boundary.
pub fn launch(
    stage: &Path,
    attempt: u32,
    approval: &ModuleApproval,
    fixture_digest: &str,
) -> Result<LaunchedCandidate, RecoveryRefusal> {
    launch_within(stage, attempt, approval, fixture_digest, None)
}

/// Load and invoke the candidate, checking the attempt deadline before and
/// after each phase. Activation and the guest call are bounded by the
/// component size and fuel limit; an exhausted attempt budget becomes a
/// typed timeout even if the operation itself completed.
pub(crate) fn launch_within(
    stage: &Path,
    attempt: u32,
    approval: &ModuleApproval,
    fixture_digest: &str,
    deadline: Option<Instant>,
) -> Result<LaunchedCandidate, RecoveryRefusal> {
    check_deadline(deadline)?;
    let stage = resolve_stage(stage)?;
    check_deadline(deadline)?;
    let known_good = stage.join(KNOWN_GOOD_SIDE);
    let loaded = load_module_declarations(&known_good).map_err(|_| {
        refusal(
            RefusalCode::StageDeclarationInvalid,
            "the staged declaration could not be read",
        )
    })?;
    if !loaded.failures.is_empty() {
        return Err(refusal(
            RefusalCode::StageDeclarationInvalid,
            "the staged declaration holds an invalid module entry",
        ));
    }
    let [declaration] = loaded.declarations.as_slice() else {
        return Err(refusal(
            RefusalCode::StageDeclarationInvalid,
            "the staged declaration does not name exactly one module",
        ));
    };
    if declaration.id != approval.id() {
        return Err(activation_failed(
            "the built candidate is not the approved module",
        ));
    }
    let build = declaration.build.as_ref().ok_or_else(|| {
        refusal(
            RefusalCode::StageDeclarationInvalid,
            "the staged module declares no build",
        )
    })?;
    check_declared_identity(build)?;
    let manifest = load_manifest(&known_good, Path::new(&declaration.path))
        .map_err(|_| {
            refusal(
                RefusalCode::StageDeclarationInvalid,
                "the staged module manifest is invalid",
            )
        })?;
    check_deadline(deadline)?;
    let abi = manifest.package().abi().as_str().to_owned();
    if abi != approval.abi() {
        return Err(activation_failed(
            "the staged module ABI is not the approved ABI",
        ));
    }
    let component_path = manifest.component().ok_or_else(|| {
        activation_failed("the staged module names no component")
    })?;
    let component_name = component_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            activation_failed("the staged component name is not UTF-8")
        })?
        .to_owned();
    let built = staged_built_component(&stage)?;
    if built.digest() != approval.digest() {
        return Err(refusal(
            RefusalCode::ComponentDigestMismatch,
            "the built candidate component is not the approved component",
        ));
    }
    let component = match read_complete_file_bounded(
        built.path(),
        crate::module::manifest::MAX_COMPONENT_BYTES,
    ) {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge
        | BoundedFileRead::NotReadable
        | BoundedFileRead::IoError(_) => {
            return Err(activation_failed(
                "the built candidate component could not be read",
            ));
        }
    };
    check_deadline(deadline)?;
    let root = install_attempt_module(
        &stage,
        attempt,
        &declaration.path,
        &component_name,
        &component,
        approval,
    )?;
    check_deadline(deadline)?;
    let host_approval = HostApproval {
        id: approval.id().to_owned(),
        abi: approval.abi().to_owned(),
        digest: approval.digest().to_owned(),
    };
    let policy = ReadPolicy::new(PermissionRule::Deny, Vec::new());
    let Some((tool, record)) =
        activate_prebuilt_outline(&root, Some(&host_approval), policy)
            .map_err(|_| {
                activation_failed("the built candidate could not be activated")
            })?
    else {
        return Err(activation_failed(
            "the built candidate did not activate a tool",
        ));
    };
    check_deadline(deadline)?;
    if record.id != approval.id()
        || record.digest != format!("sha256:{}", approval.digest())
    {
        return Err(activation_failed(
            "the activated candidate is not the approved module",
        ));
    }
    let (fixture, stored_digest) = read_fixture(&stage, fixture_digest)?;
    check_deadline(deadline)?;
    let result = tool.execute_source(&fixture);
    check_deadline(deadline)?;
    let ToolExecutionResult::Success { summary, output } = result else {
        return Err(refusal(
            RefusalCode::CandidateToolCallFailed,
            "the built candidate tool call did not return a result",
        ));
    };
    let declarations = output
        .get("declarations")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let output_digest = result_digest(&summary, &output);
    Ok(LaunchedCandidate {
        module_id: approval.id().to_owned(),
        module_abi: approval.abi().to_owned(),
        component_digest: approval.digest().to_owned(),
        fixture_digest: stored_digest,
        output_digest,
        declarations,
    })
}

/// Refuse with the one timeout code once the absolute deadline has passed.
fn check_deadline(deadline: Option<Instant>) -> Result<(), RecoveryRefusal> {
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err(refusal(
            RefusalCode::RecoveryTimeout,
            "the launch step outlived the attempt budget",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use siralos_core::recovery::RefusalCode;
    use siralos_core::recovery::attempt::ModuleApproval;

    use super::launch_within;
    use crate::module::RUST_OUTLINE_ABI;

    #[test]
    fn launch_within_an_expired_budget_is_a_typed_timeout_before_any_stage_read()
     {
        let approval = ModuleApproval::new(
            "rust-outline",
            RUST_OUTLINE_ABI,
            &"a".repeat(64),
        )
        .expect("approval");
        let refused = launch_within(
            Path::new("missing-stage"),
            1,
            &approval,
            &"b".repeat(64),
            Some(Instant::now()),
        )
        .expect_err("expired launch");
        assert_eq!(refused.code(), RefusalCode::RecoveryTimeout);
    }
}
