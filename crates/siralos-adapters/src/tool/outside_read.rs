//! One-time outside-folder read proof (Phase 2a; tests only, Windows x86-64).
//!
//! The fixture opens and retains the trusted external parent by path, then
//! opens the leaf relative to that parent handle with no-follow. Both handles
//! withhold delete sharing. It verifies the opened object through the same
//! handle, derives the real name and full path from the held handles, applies
//! the existing excluded/protected-path rules to that exact UTF-8 full path,
//! checks it is outside the original workspace, and keeps the leaf handle.
//! Before reading, the fixture checks that the retained leaf still resolves to
//! the displayed path; ancestor-rename behavior was observed only on the
//! tested Windows host. The model receives only a fresh opaque identifier; no
//! ambient pathname is accepted from the model.
//!
//! One production tool asks for a one-time approval. Its preview is the only
//! place the verified absolute target path appears: the provider input carries
//! the identifier, the tool result carries the identifier, and the denial
//! messages carry neither. The Host ledger binds the tool name, canonical
//! input, and task revision; the one pending slot binds that same request to
//! the retained handle, the identifier, and the fixture-local policy revision.
//! Approval preparation is observational; the slot is consumed before any
//! content read. A decline settles the slot inside the fixture resolver before
//! the verdict returns, and the dispatch lifecycle settles any request left
//! unspent after a refusal or cancellation.
//!
//! The route never widens the workspace: the original root (and its list,
//! search, and read authority) is used only to establish the outside
//! boundary. The production Windows scoped session exposes `outside.request`
//! (the user types one exact path in trusted UI) and `outside.read` (the
//! existing one-time approval and held-handle read).

#![cfg(windows)]

use std::cell::RefCell;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as StdOpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_fs_ext::OpenOptionsFollowExt;
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::Dir;
use cap_std::fs::OpenOptionsExt;
use serde_json::{Value, json};

use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::{ApprovalPreview, CapabilityId, Tool};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::fs::{
    BoundedReadOutcome, DEFAULT_EXCLUDED_DIRECTORIES, is_link_or_reparse,
    is_model_protected_workspace_path, read_complete_bounded,
};
use crate::workspace::handle_read::handle_relative_name;
use crate::workspace::list::excluded_component;
use crate::workspace::read::{ReadInput, ReadMode, project_read_bytes};

use super::workspace_tools::map_read_outcome;

/// The fixture capability the approval policy addresses.
const CAPABILITY: &str = "outside.read";
/// The prepare-only capability; it only asks the trusted UI for a path.
const REQUEST_CAPABILITY: &str = "outside.request";

/// Windows sharing flags: the retained parent and leaf handles share read and
/// write but never delete, so another writer cannot repoint the displayed name
/// while the request is pending.
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
/// Open a directory rather than a file with `std::fs::OpenOptions`.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Open the trusted external parent with delete sharing withheld.
fn open_protected_dir(path: &Path) -> std::io::Result<Dir> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path).map(Dir::from_std_file)
}

/// The trusted-UI callback that asks the user for one exact external file.
pub type OutsidePathResolver = Rc<dyn Fn(&str) -> Option<String>>;

/// Why trusted preparation refused to create a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareRefusal {
    /// A request is already pending; the fixture keeps one slot.
    RequestPending,
    /// The supplied name is not one validated normal component.
    InvalidName,
    /// The external parent could not be opened or inspected.
    ParentUnavailable,
    /// The opened leaf is not a regular file.
    NotRegular,
    /// The opened leaf is a link or reparse point. A no-follow open may refuse
    /// a symlink before this check and report `NotRegular` instead; this
    /// variant covers a handle that opens the reparse point object itself.
    LinkOrReparse,
    /// The verified path is inside the original workspace.
    OutsideWorkspace,
    /// The verified full path is excluded or protected from model inspection.
    ProtectedName,
    /// The handle-derived name or path did not match the supplied name, or the
    /// full path is not exact UTF-8 text.
    NameMismatch,
    /// No trusted terminal path prompt is installed.
    PromptUnavailable,
}

impl PrepareRefusal {
    /// A safe, path-free message for the model-facing result.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::RequestPending => {
                "An outside read request is already pending for this session."
            }
            Self::InvalidName => {
                "The selected path is not one exact file path."
            }
            Self::ParentUnavailable => {
                "The selected file's parent folder cannot be opened."
            }
            Self::NotRegular => "The selected path is not a regular file.",
            Self::LinkOrReparse => {
                "The selected path is a link or reparse point."
            }
            Self::OutsideWorkspace => {
                "The selected file is not outside the workspace."
            }
            Self::ProtectedName => {
                "The selected file is protected from model inspection."
            }
            Self::NameMismatch => {
                "The selected file's identity could not be verified."
            }
            Self::PromptUnavailable => {
                "No trusted outside-file prompt is available."
            }
        }
    }
}

/// One prepared, not yet approved outside read.
struct PreparedRead {
    /// The retained handle, opened with delete sharing withheld: the same
    /// object the approval preview describes.
    file: File,
    /// The name derived from the parent and leaf handles.
    #[cfg(test)]
    verified_name: String,
    /// The handle-derived absolute path used by preparation, preview, and
    /// execution.
    trusted_path: PathBuf,
    /// The fixture-local policy revision this request was prepared under.
    policy_revision: u64,
    /// Metadata size used by the trusted preview.
    size: u64,
}

/// The one pending request slot and its Host policy state.
struct PendingRequest {
    id: String,
    prepared: PreparedRead,
}

#[derive(Default)]
struct HostState {
    policy_revision: u64,
    pending: Option<PendingRequest>,
    hard_denied: bool,
    reads: usize,
    path_resolver: Option<OutsidePathResolver>,
}

/// Host-owned outside-resource state shared with the scoped Windows tools.
#[derive(Clone, Default)]
pub struct OutsideReadHost(Rc<RefCell<HostState>>);

impl OutsideReadHost {
    /// A fresh host with no pending request.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Install the trusted-UI path prompt used by `outside.request`.
    pub fn set_path_resolver(&self, resolver: OutsidePathResolver) {
        self.0.borrow_mut().path_resolver = Some(resolver);
    }

    /// Ask the trusted UI for one exact external file, then prepare it.
    pub fn prepare_from_trusted_prompt(
        &self,
        workspace: &Dir,
        tool_name: &str,
    ) -> Result<String, PrepareRefusal> {
        // A pending prepared request is refused before the chooser opens.
        if self.0.borrow().pending.is_some() {
            return Err(PrepareRefusal::RequestPending);
        }
        let resolver = {
            let state = self.0.borrow();
            state.path_resolver.clone()
        }
        .ok_or(PrepareRefusal::PromptUnavailable)?;
        let selected = resolver(tool_name)
            .filter(|path| !path.trim().is_empty())
            .ok_or(PrepareRefusal::InvalidName)?;
        self.prepare_path(workspace, Path::new(selected.trim()))
    }

    /// Open one user-selected absolute file through its protected parent
    /// handle and prepare it.
    pub fn prepare_path(
        &self,
        workspace: &Dir,
        path: &Path,
    ) -> Result<String, PrepareRefusal> {
        if !path.is_absolute() {
            return Err(PrepareRefusal::InvalidName);
        }
        let parent = path.parent().ok_or(PrepareRefusal::InvalidName)?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(PrepareRefusal::InvalidName)?;
        let parent_dir = open_protected_dir(parent)
            .map_err(|_| PrepareRefusal::ParentUnavailable)?;
        self.prepare(workspace, &parent_dir, file_name)
    }

    /// Prepare one external file and return its fresh opaque identifier.
    ///
    /// Every check runs against the opened handles: the parent path and the
    /// leaf path are handle-derived, the leaf name is derived from the held
    /// handles and re-gated, and only then is the identifier minted.
    fn prepare(
        &self,
        workspace: &Dir,
        external_parent: &Dir,
        file_name: &str,
    ) -> Result<String, PrepareRefusal> {
        if self.0.borrow().pending.is_some() {
            return Err(PrepareRefusal::RequestPending);
        }
        let parsed = WorkspaceRelativePath::parse(file_name)
            .map_err(|_| PrepareRefusal::InvalidName)?;
        if parsed.components().len() != 1 {
            return Err(PrepareRefusal::InvalidName);
        }

        // The workspace boundary comes from the trusted root handle, not from
        // a pathname supplied with the request.
        let workspace_file = workspace
            .try_clone()
            .map_err(|_| PrepareRefusal::ParentUnavailable)?
            .into_std_file();
        let workspace_path = winx::file::get_file_path(&workspace_file)
            .map_err(|_| PrepareRefusal::ParentUnavailable)?;

        let parent_file = external_parent
            .try_clone()
            .map_err(|_| PrepareRefusal::ParentUnavailable)?
            .into_std_file();
        let parent_metadata = parent_file
            .metadata()
            .map_err(|_| PrepareRefusal::ParentUnavailable)?;
        if !parent_metadata.is_dir() || is_link_or_reparse(&parent_metadata) {
            return Err(PrepareRefusal::OutsideWorkspace);
        }
        let parent_path = winx::file::get_file_path(&parent_file)
            .map_err(|_| PrepareRefusal::ParentUnavailable)?;
        if parent_path.strip_prefix(&workspace_path).is_ok() {
            return Err(PrepareRefusal::OutsideWorkspace);
        }

        // The leaf is opened no-follow relative to the trusted parent handle,
        // then checked through that same handle.
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        options.follow(FollowSymlinks::No);
        // Withholding delete sharing pins the displayed name: no other writer
        // can rename or replace this leaf while the request is pending.
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        let file = external_parent
            .open_with(Path::new(file_name), &options)
            .map_err(|_| PrepareRefusal::NotRegular)?
            .into_std();
        let metadata =
            file.metadata().map_err(|_| PrepareRefusal::NotRegular)?;
        if is_link_or_reparse(&metadata) {
            return Err(PrepareRefusal::LinkOrReparse);
        }
        if !metadata.is_file() {
            return Err(PrepareRefusal::NotRegular);
        }

        // The real name comes from the held handles, not from the supplied
        // spelling, and every existing gate runs against that verified name.
        let derived = handle_relative_name(external_parent, &file)
            .ok_or(PrepareRefusal::NameMismatch)?;
        if derived.as_str() != file_name {
            return Err(PrepareRefusal::NameMismatch);
        }
        let trusted_path = winx::file::get_file_path(&file)
            .map_err(|_| PrepareRefusal::NameMismatch)?;
        if trusted_path.parent() != Some(parent_path.as_path()) {
            return Err(PrepareRefusal::NameMismatch);
        }
        if trusted_path.strip_prefix(&workspace_path).is_ok() {
            return Err(PrepareRefusal::OutsideWorkspace);
        }
        // Apply the existing exclusion/protected-path rules to the FULL
        // handle-derived path, normalized to the classifiers' separator, so an
        // ordinary filename under a protected parent is refused too. The path
        // must be exact UTF-8 text before the identifier is minted.
        let Some(full_path) = trusted_path.to_str() else {
            return Err(PrepareRefusal::NameMismatch);
        };
        let normalized = full_path.replace('\\', "/");
        if excluded_component(&normalized, &DEFAULT_EXCLUDED_DIRECTORIES)
            .is_some()
            || is_model_protected_workspace_path(&normalized)
        {
            return Err(PrepareRefusal::ProtectedName);
        }

        let policy_revision = self.0.borrow().policy_revision;
        // Fresh and opaque: a process-local counter, never a path or name.
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = format!(
            "outside-resource-{}",
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        );
        let mut state = self.0.borrow_mut();
        debug_assert!(state.pending.is_none());
        state.hard_denied = false;
        state.pending = Some(PendingRequest {
            id: id.clone(),
            prepared: PreparedRead {
                file,
                #[cfg(test)]
                verified_name: derived.as_str().to_owned(),
                trusted_path,
                policy_revision,
                size: metadata.len(),
            },
        });
        Ok(id)
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        usize::from(self.0.borrow().pending.is_some())
    }

    #[cfg(test)]
    fn reads(&self) -> usize {
        self.0.borrow().reads
    }

    #[cfg(test)]
    fn trusted_path(&self, id: &str) -> Option<PathBuf> {
        self.0
            .borrow()
            .pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| pending.prepared.trusted_path.clone())
    }

    /// The exact UTF-8 target text, derived from the stored `PathBuf`.
    #[cfg(test)]
    fn trusted_path_text(&self, id: &str) -> Option<String> {
        let state = self.0.borrow();
        state
            .pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .and_then(|pending| pending.prepared.trusted_path.to_str())
            .map(str::to_owned)
    }

    #[cfg(test)]
    fn verified_name(&self, id: &str) -> Option<String> {
        self.0
            .borrow()
            .pending
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| pending.prepared.verified_name.clone())
    }

    /// Test-only direct-adapter simulation: replace the displayed path with
    /// one the retained handle does not match, so execution must refuse.
    #[cfg(test)]
    fn poison_path(&self, id: &str) {
        let mut state = self.0.borrow_mut();
        if let Some(pending) = state.pending.as_mut() {
            if pending.id == id {
                pending.prepared.trusted_path = pending
                    .prepared
                    .trusted_path
                    .with_file_name("stale-target.txt");
            }
        }
    }

    /// Settle any unspent request. The trusted dispatch lifecycle calls this
    /// after every response, whether the tool ran, was denied, or the response
    /// was cancelled before execution.
    pub fn settle_unspent(&self) {
        let mut state = self.0.borrow_mut();
        state.pending = None;
        state.hard_denied = false;
    }

    /// A hard Host denial of the pending request: it never prompts, and
    /// execution refuses even a pre-recorded ledger approval.
    #[cfg(test)]
    fn hard_deny(&self, id: &str) {
        let mut state = self.0.borrow_mut();
        if state.pending.as_ref().is_some_and(|pending| pending.id == id) {
            state.hard_denied = true;
        }
    }

    /// Advance the fixture-local policy revision. The pending request becomes
    /// stale; presentation and execution refuse it.
    #[cfg(test)]
    fn advance_policy_revision(&self) {
        self.0.borrow_mut().policy_revision += 1;
    }
}

/// Prepare one external file from a trusted-UI path prompt. This tool never
/// reads bytes and never sees the path in model-facing input or output.
pub struct OutsideRequestTool {
    host: OutsideReadHost,
    workspace: Dir,
    capability: CapabilityId,
}

impl OutsideRequestTool {
    /// Build the request tool over the shared host and workspace handle.
    #[must_use]
    pub fn new(host: OutsideReadHost, workspace: Dir) -> Self {
        Self {
            host,
            workspace,
            capability: CapabilityId::parse(REQUEST_CAPABILITY)
                .expect("request capability is valid"),
        }
    }
}

impl Tool for OutsideRequestTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: REQUEST_CAPABILITY.to_owned(),
            description: "Ask the user to identify one exact external file for a one-time read. The host prepares the selected file and returns an opaque resource identifier; selecting the file reads nothing.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        if !input.as_object().is_some_and(|object| object.is_empty()) {
            return ToolExecutionResult::InvalidInput {
                message: "outside.request accepts exactly an empty object."
                    .to_owned(),
            };
        }
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Outside-file selection was cancelled.".to_owned(),
            };
        }
        match self
            .host
            .prepare_from_trusted_prompt(&self.workspace, REQUEST_CAPABILITY)
        {
            Ok(id) => ToolExecutionResult::Success {
                output: json!({"resource": id}),
                summary: "Outside resource prepared for one-time approval."
                    .to_owned(),
            },
            Err(refusal) => ToolExecutionResult::Denied {
                message: refusal.message().to_owned(),
            },
        }
    }
}

/// One-time approval-gated tool over prepared outside resources.
pub struct OutsideReadTool {
    host: OutsideReadHost,
    capability: CapabilityId,
}

impl OutsideReadTool {
    /// Build the read tool over the shared host.
    #[must_use]
    pub fn new(host: OutsideReadHost) -> Self {
        Self {
            host,
            capability: CapabilityId::parse(CAPABILITY)
                .expect("fixture capability is valid"),
        }
    }

    /// The model may send exactly one opaque identifier and nothing else.
    fn resource_id(input: &Value) -> Option<&str> {
        let object = input.as_object()?;
        if object.len() != 1 {
            return None;
        }
        object.get("resource")?.as_str()
    }
}

impl Tool for OutsideReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: CAPABILITY.to_owned(),
            description: "Read one host-prepared outside-folder resource by its opaque identifier. The identifier grants no authority by itself; every call requires a one-time host approval.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "resource": {
                        "type": "string",
                        "description": "Opaque host-issued resource identifier."
                    }
                },
                "required": ["resource"],
                "additionalProperties": false
            }),
        }
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn approval_preview(&self, input: &Value) -> Option<ApprovalPreview> {
        let id = Self::resource_id(input)?;
        // Observational: presentation never consumes or settles the slot. The
        // Host lifecycle settles an unspent request after the dispatch.
        let state = self.host.0.borrow();
        let pending = state.pending.as_ref()?;
        if pending.id != id
            || state.hard_denied
            || pending.prepared.policy_revision != state.policy_revision
        {
            return None;
        }
        let prepared = &pending.prepared;
        Some(ApprovalPreview {
            title: "Read outside-folder resource".to_owned(),
            lines: vec![
                format!("Tool: {CAPABILITY}"),
                format!("Target: {}", prepared.trusted_path.to_str()?),
                "Operation: Read".to_owned(),
                "Scope: Once".to_owned(),
                format!("Size: {} bytes", prepared.size),
            ],
        })
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let Some(id) = Self::resource_id(input) else {
            return ToolExecutionResult::InvalidInput {
                message: "outside.read accepts exactly one opaque resource identifier.".to_owned(),
            };
        };
        // Consume the one pending slot only when the call names it. A replay,
        // unknown identifier, or different id leaves the slot untouched (and
        // usually finds none); any later refusal drops the consumed handle.
        let pending = {
            let mut state = self.host.0.borrow_mut();
            let matches =
                state.pending.as_ref().is_some_and(|pending| pending.id == id);
            if matches { state.pending.take() } else { None }
        };
        let Some(pending) = pending else {
            return ToolExecutionResult::Denied {
                message: "Unknown or spent outside-folder resource; no request was made and nothing was read.".to_owned(),
            };
        };
        let PendingRequest { prepared, .. } = pending;
        let PreparedRead { mut file, trusted_path, policy_revision, .. } =
            prepared;
        if self.host.0.borrow().hard_denied {
            // A pre-recorded ledger approval cannot revive a hard denial.
            return ToolExecutionResult::Denied {
                message: "The outside-folder resource is denied by host policy; no read was performed.".to_owned(),
            };
        }
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Reading was cancelled.".to_owned(),
            };
        }
        // Final revision and request checks immediately before I/O.
        let revision = self.host.0.borrow().policy_revision;
        if policy_revision != revision {
            return ToolExecutionResult::Denied {
                message: "The outside-folder request is stale; no read was performed.".to_owned(),
            };
        }
        // Tie the preview's target path to the retained object. This is a
        // supplementary check: the delete-sharing guard is the primary
        // protection, and this recheck refuses a stale displayed path before
        // any bytes are read. Ancestor-rename behavior is host-local evidence.
        let current_path = match winx::file::get_file_path(&file) {
            Ok(path) => path,
            Err(_) => {
                return ToolExecutionResult::Failed {
                    message: "The approved resource path cannot be verified."
                        .to_owned(),
                };
            }
        };
        if current_path != trusted_path {
            return ToolExecutionResult::Denied {
                message:
                    "The approved target path changed; no read was performed."
                        .to_owned(),
            };
        }
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                return ToolExecutionResult::Failed {
                    message: "The approved resource cannot be inspected."
                        .to_owned(),
                };
            }
        };
        if !metadata.is_file() || is_link_or_reparse(&metadata) {
            return ToolExecutionResult::Failed {
                message: "The approved resource is no longer a regular file."
                    .to_owned(),
            };
        }

        self.host.0.borrow_mut().reads += 1;
        let bytes = match read_complete_bounded(
            &mut file,
            WORKSPACE_LIMITS.max_read_file_size_bytes,
        ) {
            Ok(BoundedReadOutcome::Complete(bytes)) => bytes,
            _ => {
                return ToolExecutionResult::Failed {
                    message: format!(
                        "Cannot read the approved resource: it is missing, not a regular file, or exceeds the {}-byte limit.",
                        WORKSPACE_LIMITS.max_read_file_size_bytes
                    ),
                };
            }
        };
        // The result carries the opaque identifier, never the absolute path.
        let read_input = ReadInput {
            path: id.to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        let outcome = project_read_bytes(
            &bytes,
            id.to_owned(),
            &read_input,
            &WORKSPACE_LIMITS,
            None,
            false,
        );
        map_read_outcome(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CAPABILITY, FILE_SHARE_READ, FILE_SHARE_WRITE, OutsideReadHost,
        OutsideReadTool, PrepareRefusal,
    };
    use crate::test_support::unique;
    use siralos_core::identity::sha256_hex;
    use siralos_core::provider::{
        CancellationSignal, CancellationToken, ConversationItem, ModelEvent,
        ModelProvider, ModelRequest, ProviderEvent, ToolCallInput,
        ToolExecutionResult,
    };
    use siralos_core::tool::{
        ActionApproval, ActionApprovals, ApprovalRequest, ApprovalVerdict,
        CapabilityId, PermissionPolicy, PermissionRule, PolicyRule,
        SharedApprovalResolver, SiralosApplication, Tool, ToolLoopEvent,
        ToolRegistry, action_digest, canonical_input_json,
    };

    use crate::workspace::fs::{BoundedReadOutcome, read_complete_bounded};

    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt as StdOpenOptionsExt;
    use std::path::PathBuf;
    use std::rc::Rc;

    use serde_json::{Value, json};

    /// Test-owned workspace plus a trusted external parent and its files.
    struct OutsideFixture {
        base: PathBuf,
        external: PathBuf,
        target: PathBuf,
        workspace_dir: Option<cap_std::fs::Dir>,
        external_dir: Option<cap_std::fs::Dir>,
        host: OutsideReadHost,
    }

    impl OutsideFixture {
        fn new(label: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "siralos-outside-read-{label}-{}-{}",
                std::process::id(),
                unique()
            ));
            let _ = fs::remove_dir_all(&base);
            let workspace = base.join("workspace");
            let external = base.join("external");
            fs::create_dir_all(&workspace).expect("workspace dir");
            fs::create_dir_all(&external).expect("external dir");
            fs::write(external.join("outside.txt"), b"approved contents\n")
                .expect("target file");
            fs::write(external.join("sibling.txt"), b"sibling contents\n")
                .expect("sibling file");
            fs::write(workspace.join("denied.txt"), b"workspace denied\n")
                .expect("workspace file");
            let workspace_dir = cap_std::fs::Dir::open_ambient_dir(
                &workspace,
                cap_std::ambient_authority(),
            )
            .expect("workspace handle");
            let external_dir = open_protected_dir(&external);
            let target = external.join("outside.txt");
            Self {
                base,
                external,
                target,
                workspace_dir: Some(workspace_dir),
                external_dir: Some(external_dir),
                host: OutsideReadHost::new(),
            }
        }

        fn workspace_dir(&self) -> &cap_std::fs::Dir {
            self.workspace_dir.as_ref().expect("workspace handle")
        }

        fn external_dir(&self) -> &cap_std::fs::Dir {
            self.external_dir.as_ref().expect("external handle")
        }

        fn prepare(&self, name: &str) -> Result<String, PrepareRefusal> {
            self.host.prepare(self.workspace_dir(), self.external_dir(), name)
        }

        fn registry(&self) -> ToolRegistry {
            ToolRegistry::new(vec![Box::new(OutsideReadTool::new(
                self.host.clone(),
            )) as Box<dyn Tool>])
            .expect("one unique fixture tool")
        }
    }

    impl Drop for OutsideFixture {
        fn drop(&mut self) {
            self.host.settle_unspent();
            self.workspace_dir.take();
            self.external_dir.take();
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    /// A directory handle that withholds delete sharing, like the trusted
    /// external parent the Host supplies for a pending request.
    fn open_protected_dir(path: &std::path::Path) -> cap_std::fs::Dir {
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        cap_std::fs::Dir::from_std_file(
            options.open(path).expect("protected directory handle"),
        )
    }

    fn sharing_refused(result: io::Result<()>) -> bool {
        matches!(
            result,
            Err(error) if matches!(error.raw_os_error(), Some(5 | 32))
        )
    }

    fn write_substitute(fixture: &OutsideFixture) -> PathBuf {
        let path = fixture.external.join("replacement.txt");
        fs::write(&path, b"substitute bytes\n").expect("substitute file");
        path
    }

    struct ScriptProvider {
        turns: Vec<Vec<ProviderEvent>>,
        next: Cell<usize>,
        requests: RefCell<Vec<ModelRequest>>,
    }

    impl ScriptProvider {
        fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
            Self {
                turns,
                next: Cell::new(0),
                requests: RefCell::new(Vec::new()),
            }
        }
    }

    impl ModelProvider for ScriptProvider {
        type Stream<'a>
            = std::vec::IntoIter<ProviderEvent>
        where
            Self: 'a;

        fn id(&self) -> &str {
            "outside-script"
        }

        fn stream<'a>(
            &'a self,
            request: &'a ModelRequest,
            _cancellation: CancellationSignal<'a>,
        ) -> Self::Stream<'a> {
            self.requests.borrow_mut().push(request.clone());
            let index =
                self.next.get().min(self.turns.len().saturating_sub(1));
            self.next.set(index + 1);
            self.turns[index].clone().into_iter()
        }
    }

    fn completed() -> ProviderEvent {
        ProviderEvent::Event(ModelEvent::Completed)
    }

    fn text(value: &str) -> ProviderEvent {
        ProviderEvent::Event(ModelEvent::TextDelta { text: value.to_owned() })
    }

    fn tool_call(call_id: &str, input: Value) -> ProviderEvent {
        ProviderEvent::Event(ModelEvent::ToolCall {
            call_id: call_id.to_owned(),
            tool_name: CAPABILITY.to_owned(),
            input: ToolCallInput::from_value(input),
        })
    }

    /// Drive one dispatch while observing each event, then settle any request
    /// the tool never consumed. The turn-end cleanup covers cancellation and
    /// refusals that happen before execution.
    fn drive_dispatch_observing<P: ModelProvider>(
        app: &mut SiralosApplication<'_, P>,
        host: &OutsideReadHost,
        mut observe: impl FnMut(&ToolLoopEvent),
    ) -> Vec<ToolLoopEvent> {
        let mut events = Vec::new();
        while let Some(event) = app.poll_event() {
            observe(&event);
            events.push(event);
        }
        host.settle_unspent();
        events
    }

    /// Drive one Host dispatch and settle any request the tool never consumed.
    /// This is the fixture's dispatch lifecycle, not a per-test release.
    fn drive_dispatch<P: ModelProvider>(
        app: &mut SiralosApplication<'_, P>,
        host: &OutsideReadHost,
    ) -> Vec<ToolLoopEvent> {
        drive_dispatch_observing(app, host, |_| {})
    }

    /// Fixture-owned resolver wrapper: a decline settles the one pending slot
    /// before the verdict reaches the Host, so the same model turn cannot
    /// re-present the declined request. Presentation stays observational.
    fn settling_resolver(
        host: &OutsideReadHost,
        mut decide: impl FnMut(&ApprovalRequest) -> ApprovalVerdict + 'static,
    ) -> SharedApprovalResolver {
        let host = host.clone();
        SharedApprovalResolver::new(move |request| {
            let verdict = decide(request);
            if verdict == ApprovalVerdict::Deny
                && request.tool_name == CAPABILITY
            {
                host.settle_unspent();
            }
            verdict
        })
    }

    fn result_in_history<'a>(
        history: &'a [ConversationItem],
        call_id: &str,
    ) -> &'a ToolExecutionResult {
        history
            .iter()
            .find_map(|item| match item {
                ConversationItem::ToolResult {
                    call_id: item_call_id,
                    result,
                    ..
                } if item_call_id == call_id => Some(result),
                _ => None,
            })
            .expect("tool result must be paired in history")
    }

    fn success(result: &ToolExecutionResult) -> (&Value, &str) {
        match result {
            ToolExecutionResult::Success { output, summary } => {
                (output, summary.as_str())
            }
            other => panic!("expected a successful read: {other:?}"),
        }
    }

    fn capability() -> CapabilityId {
        CapabilityId::parse(CAPABILITY).expect("fixture capability")
    }

    fn ask_policy() -> PermissionPolicy {
        PermissionPolicy::from_rules([PolicyRule {
            capability: capability(),
            rule: PermissionRule::Ask,
        }])
    }

    fn deny_policy() -> PermissionPolicy {
        PermissionPolicy::from_rules([PolicyRule {
            capability: capability(),
            rule: PermissionRule::Deny,
        }])
    }

    fn recorded_preview(request: &ApprovalRequest, path_text: &str) {
        assert!(
            request
                .preview
                .lines
                .iter()
                .any(|line| line == "Tool: outside.read")
        );
        let expected = format!("Target: {path_text}");
        assert!(
            request.preview.lines.iter().any(|line| line == &expected),
            "the trusted preview shows the verified target path"
        );
        assert!(
            request.preview.lines.iter().any(|line| line == "Operation: Read")
        );
        assert!(
            request.preview.lines.iter().any(|line| line == "Scope: Once")
        );
    }

    /// Whether a rendered string carries the path in plain or Debug/JSON form.
    ///
    /// `Debug` and JSON escape backslashes, so a raw `contains` check is blind
    /// on Windows. The positive-control test below keeps this helper honest.
    fn contains_path(rendered: &str, path_text: &str) -> bool {
        rendered.contains(path_text)
            || rendered.contains(&format!("{path_text:?}"))
            || rendered.contains(&path_text.replace('\\', "\\\\"))
    }

    #[test]
    fn the_path_leak_check_sees_plain_and_debug_escaped_forms() {
        let path = r"C:\siralos-outside-fixture\outside.txt";
        assert!(contains_path(&format!("Target: {path}"), path));
        assert!(contains_path(
            &format!("{:?}", json!({"target": path})),
            path
        ));
        assert!(contains_path(&format!("{:?}", (path,)), path));
        // A path embedded mid-string in a Debug-rendered message escapes the
        // backslashes without a quote immediately before the path.
        let embedded = format!("target={path}");
        assert!(contains_path(&format!("{embedded:?}"), path));
        assert!(!contains_path("no path here", path));
    }

    #[test]
    fn the_trusted_prompt_prepares_one_file_without_reading() {
        let fixture = OutsideFixture::new("prompt-prepare");
        let target = fixture.target.to_string_lossy().to_string();
        let path = target.clone();
        let chooser_calls = Rc::new(Cell::new(0usize));
        let calls = Rc::clone(&chooser_calls);
        fixture.host.set_path_resolver(Rc::new(move |_| {
            calls.set(calls.get() + 1);
            Some(path.clone())
        }));
        let tool = super::OutsideRequestTool::new(
            fixture.host.clone(),
            fixture.workspace_dir().try_clone().expect("workspace clone"),
        );
        for malformed in [json!({"path": "C:\\x"}), json!([])] {
            let invalid =
                tool.execute(&malformed, CancellationToken::new().signal());
            assert!(matches!(
                invalid,
                ToolExecutionResult::InvalidInput { .. }
            ));
        }
        assert_eq!(chooser_calls.get(), 0, "malformed input never prompts");
        let result =
            tool.execute(&json!({}), CancellationToken::new().signal());
        let (output, summary) = success(&result);
        assert_eq!(chooser_calls.get(), 1);
        let id = output["resource"].as_str().expect("resource id");
        assert!(id.starts_with("outside-resource-"));
        assert!(!format!("{output:?}").contains(&target));
        assert!(!summary.contains(&target));
        assert_eq!(fixture.host.reads(), 0, "preparation reads no bytes");
        assert_eq!(fixture.host.pending_len(), 1);
        // A second prompt is refused before the chooser while the prepared
        // slot is pending.
        let second =
            tool.execute(&json!({}), CancellationToken::new().signal());
        assert!(matches!(
            second,
            ToolExecutionResult::Denied { message }
                if message.contains("already pending")
        ));
        assert_eq!(chooser_calls.get(), 1, "pending request never re-prompts");
        fixture.host.settle_unspent();
    }

    #[test]
    fn a_trusted_path_request_prepares_then_one_approved_read_runs() {
        let fixture = OutsideFixture::new("prompt-approved");
        let target = fixture.target.to_string_lossy().to_string();
        let exposed = target.clone();
        fixture
            .host
            .set_path_resolver(Rc::new(move |_| Some(exposed.clone())));
        let request_tool = super::OutsideRequestTool::new(
            fixture.host.clone(),
            fixture.workspace_dir().try_clone().expect("workspace clone"),
        );
        let prepared = request_tool
            .execute(&json!({}), CancellationToken::new().signal());
        let (output, _) = success(&prepared);
        let id = output["resource"].as_str().expect("resource id").to_owned();
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path");
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 1);

        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![
                tool_call("c2", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (count, requests) = (prompts.clone(), seen.clone());
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                count.set(count.get() + 1);
                requests.borrow_mut().push(request.clone());
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read the prepared file".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1, "one approval");
        assert_eq!(fixture.host.reads(), 1, "one held-handle read");
        recorded_preview(&seen.borrow()[0], &path_text);
        let (read, _) = success(result_in_history(app.history(), "c1"));
        assert_eq!(read["content"].as_str(), Some("approved contents"));
        assert!(!contains_path(&format!("{read:?}"), &target));
        assert!(matches!(
            result_in_history(app.history(), "c2"),
            ToolExecutionResult::Denied { .. }
        ));
        assert_eq!(prompts.get(), 1, "reuse does not prompt again");
        assert_eq!(fixture.host.reads(), 1, "reuse does not read again");
        for request in provider.requests.borrow().iter() {
            assert!(!contains_path(&format!("{request:?}"), &path_text));
        }
    }

    #[test]
    fn an_approved_outside_read_runs_once_and_replay_is_refused() {
        let fixture = OutsideFixture::new("approved");
        let id = fixture.prepare("outside.txt").expect("prepare target");
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        assert!(!id.contains("outside.txt"), "the identifier is opaque");
        assert_eq!(
            fixture.host.verified_name(&id).as_deref(),
            Some("outside.txt"),
            "the name was derived from the held handles"
        );

        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![
                tool_call("c2", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let seen: Rc<RefCell<Vec<ApprovalRequest>>> =
            Rc::new(RefCell::new(Vec::new()));
        let (prompt_count, request_log) = (prompts.clone(), seen.clone());
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                prompt_count.set(prompt_count.get() + 1);
                request_log.borrow_mut().push(request.clone());
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read the resource".to_owned()).expect("send prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1, "exactly one prompt");
        assert_eq!(fixture.host.reads(), 1, "exactly one bounded read");
        assert_eq!(fixture.host.pending_len(), 0, "the request was spent");
        let request = &seen.borrow()[0];
        assert_eq!(request.tool_name, CAPABILITY);
        recorded_preview(request, &path_text);

        let (output, summary) =
            success(result_in_history(app.history(), "c1"));
        assert_eq!(output["path"].as_str(), Some(id.as_str()));
        assert_eq!(output["content"].as_str(), Some("approved contents"));
        let digest = sha256_hex(b"approved contents\n");
        assert_eq!(output["sha256"].as_str(), Some(digest.as_str()));
        assert!(!contains_path(&format!("{output:?}"), &path_text));
        assert!(!contains_path(summary, &path_text));

        assert!(matches!(
            result_in_history(app.history(), "c2"),
            ToolExecutionResult::Denied { .. }
        ));
        assert_eq!(prompts.get(), 1, "a replay does not prompt");
        assert_eq!(fixture.host.reads(), 1, "a replay does not read");
        for request in provider.requests.borrow().iter() {
            assert!(
                !contains_path(&format!("{request:?}"), &path_text),
                "the provider request must not carry the target path"
            );
        }

        // Direct adapter check: the spent identifier is refused by the tool
        // even when the preview is bypassed.
        let tool = OutsideReadTool::new(fixture.host.clone());
        let outcome = tool.execute(
            &json!({"resource": id.clone()}),
            CancellationToken::new().signal(),
        );
        assert!(matches!(
            outcome,
            ToolExecutionResult::Denied { message } if message.contains("spent")
        ));
        assert_eq!(fixture.host.reads(), 1);
    }

    #[test]
    fn missing_approval_never_reads() {
        let fixture = OutsideFixture::new("missing");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(fixture.host.reads(), 0);
        let ToolExecutionResult::Denied { message } =
            result_in_history(app.history(), "c1")
        else {
            panic!("missing approval must deny");
        };
        assert!(message.contains("no matching approval"));
        assert_eq!(
            fixture.host.pending_len(),
            0,
            "the dispatch lifecycle settles the unspent request"
        );
    }

    #[test]
    fn an_explicit_denial_never_reads_and_releases_the_handle() {
        let fixture = OutsideFixture::new("denied");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                tool_call("c2", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        let host = fixture.host.clone();
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        app.set_approval_resolver(settling_resolver(
            &fixture.host,
            move |request| {
                count.set(count.get() + 1);
                recorded_preview(request, &path_text);
                assert_eq!(
                    host.pending_len(),
                    1,
                    "presentation is observational; the wrapper settles after the verdict"
                );
                ApprovalVerdict::Deny
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        let first_denial = Rc::new(Cell::new(false));
        let observed = first_denial.clone();
        let observed_host = fixture.host.clone();
        drive_dispatch_observing(&mut app, &fixture.host, move |event| {
            if matches!(
                event,
                ToolLoopEvent::ToolFailed { call_id, .. } if call_id == "c1"
            ) {
                assert_eq!(
                    observed_host.pending_len(),
                    0,
                    "the decline settles before the next call"
                );
                observed.set(true);
            }
        });

        assert!(first_denial.get(), "the first terminal denial was observed");
        assert_eq!(prompts.get(), 1, "exactly one resolver invocation");
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("the host denied the request")
        ));
        assert!(matches!(
            result_in_history(app.history(), "c2"),
            ToolExecutionResult::Denied { message }
                if message.contains("reviewable")
        ));
    }

    #[test]
    fn unknown_identifiers_and_workspace_paths_never_prompt() {
        let fixture = OutsideFixture::new("unknown");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": "no-such-resource"})),
                completed(),
            ],
            vec![
                tool_call("c2", json!({"resource": "denied.txt"})),
                completed(),
            ],
            vec![tool_call("c3", json!({"path": "denied.txt"})), completed()],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 0, "unknown targets never prompt");
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        for call in ["c1", "c2", "c3"] {
            assert!(matches!(
                result_in_history(app.history(), call),
                ToolExecutionResult::Denied { .. }
            ));
        }
        assert!(
            !format!("{:?}", app.history()).contains("workspace denied"),
            "the workspace path was never read through this grant"
        );
    }

    #[test]
    fn hard_denials_never_prompt_or_read() {
        // Capability policy denies the route outright.
        let fixture = OutsideFixture::new("policy-denied");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            deny_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);
        assert_eq!(prompts.get(), 0);
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("denied by policy")
        ));

        // A Host-level hard denial of the prepared resource settles the
        // pending request without a prompt.
        let resource_denied = OutsideFixture::new("resource-denied");
        let id = resource_denied.prepare("outside.txt").expect("prepare");
        resource_denied.host.hard_deny(&id);
        let registry = resource_denied.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &resource_denied.host);
        assert_eq!(prompts.get(), 0);
        assert_eq!(resource_denied.host.reads(), 0);
        assert_eq!(resource_denied.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("reviewable")
        ));

        // A pre-recorded ledger approval is still refused by the execution-
        // time hard-denial check, without consulting a resolver.
        let approved_but_denied = OutsideFixture::new("ledger-denied");
        let id = approved_but_denied.prepare("outside.txt").expect("prepare");
        approved_but_denied.host.hard_deny(&id);
        let input = json!({"resource": id.clone()});
        let approvals = ActionApprovals::new().into_shared();
        let digest =
            action_digest(CAPABILITY, &canonical_input_json(&input), None);
        approvals.approve(
            ActionApproval::new(CAPABILITY, digest, None)
                .expect("approval record"),
        );
        let registry = approved_but_denied.registry();
        let provider = ScriptProvider::new(vec![
            vec![tool_call("c1", input), completed()],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        )
        .with_action_approvals(approvals);
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &approved_but_denied.host);
        assert_eq!(approved_but_denied.host.reads(), 0);
        assert_eq!(approved_but_denied.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("denied by host policy")
        ));
    }

    #[test]
    fn a_changed_policy_revision_during_approval_refuses_and_settles() {
        // The resolver checks the preview, advances the fixture policy
        // revision, then approves. Execution must refuse the now-stale slot.
        let fixture = OutsideFixture::new("stale-during-approval");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        let host = fixture.host.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                count.set(count.get() + 1);
                recorded_preview(request, &path_text);
                assert_eq!(
                    host.pending_len(),
                    1,
                    "presentation is observational"
                );
                host.advance_policy_revision();
                assert_eq!(
                    host.pending_len(),
                    1,
                    "advancing the revision does not consume the slot"
                );
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1);
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(
            fixture.host.pending_len(),
            0,
            "execution consumed and refused the stale request"
        );
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("stale")
        ));

        // A revision advanced before presentation also refuses, without a
        // prompt; the dispatch lifecycle settles the slot.
        let pre = OutsideFixture::new("stale-before");
        let id = pre.prepare("outside.txt").expect("prepare");
        pre.host.advance_policy_revision();
        let registry = pre.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &pre.host);
        assert_eq!(prompts.get(), 0);
        assert_eq!(pre.host.reads(), 0);
        assert_eq!(pre.host.pending_len(), 0);
    }

    #[test]
    fn a_substitution_before_presentation_is_refused() {
        let fixture = OutsideFixture::new("substitute-before");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let substitute = write_substitute(&fixture);

        // The retained leaf handle withholds delete sharing; this replacement
        // is refused before the approval is presented.
        assert!(
            sharing_refused(fs::rename(&substitute, &fixture.target)),
            "the held leaf must refuse the replacement"
        );
        // The open handles pin the parent entry; the attempted rename must be
        // refused.
        assert!(
            sharing_refused(fs::rename(
                &fixture.external,
                fixture.base.join("external-moved")
            )),
            "the open handles must refuse the parent-entry rename"
        );
        assert_eq!(
            fs::read(&fixture.target).expect("target bytes"),
            b"approved contents\n",
            "the displayed target still names the approved object"
        );

        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                count.set(count.get() + 1);
                recorded_preview(request, &path_text);
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1);
        assert_eq!(fixture.host.reads(), 1);
        assert_eq!(fixture.host.pending_len(), 0);
        let (output, _) = success(result_in_history(app.history(), "c1"));
        assert_eq!(output["content"].as_str(), Some("approved contents"));
        let digest = sha256_hex(b"approved contents\n");
        assert_eq!(output["sha256"].as_str(), Some(digest.as_str()));
    }

    #[test]
    fn a_substitution_after_the_preview_is_refused() {
        let fixture = OutsideFixture::new("substitute-after");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let substitute = write_substitute(&fixture);
        let target = fixture.target.clone();
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        let refused = Rc::new(Cell::new(false));
        let refused_in_resolver = refused.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                count.set(count.get() + 1);
                recorded_preview(request, &path_text);
                // The resolver has checked the preview; attempt the
                // replacement now. The held leaf must refuse it.
                refused_in_resolver
                    .set(sharing_refused(fs::rename(&substitute, &target)));
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1);
        assert!(
            refused.get(),
            "the held target must refuse the post-preview replacement"
        );
        assert_eq!(fixture.host.reads(), 1);
        assert_eq!(fixture.host.pending_len(), 0);
        assert_eq!(
            fs::read(&fixture.target).expect("target bytes"),
            b"approved contents\n"
        );
        let (output, _) = success(result_in_history(app.history(), "c1"));
        assert_eq!(output["content"].as_str(), Some("approved contents"));
    }

    #[test]
    fn an_ancestor_change_after_the_preview_is_refused_and_the_original_is_read()
     {
        let fixture = OutsideFixture::new("ancestor-after");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        let moved = fixture.base.parent().expect("temp parent").join(format!(
            "{}-moved",
            fixture.base.file_name().expect("base name").to_string_lossy()
        ));
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        let refused = Rc::new(Cell::new(false));
        let refused_in_resolver = refused.clone();
        let moved_for_resolver = moved.clone();
        let base_for_resolver = fixture.base.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                count.set(count.get() + 1);
                recorded_preview(request, &path_text);
                // The open descendant handles pin the ancestor as well; the
                // attempted rename must be refused after the preview.
                refused_in_resolver.set(sharing_refused(fs::rename(
                    &base_for_resolver,
                    &moved_for_resolver,
                )));
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1);
        assert!(
            refused.get(),
            "the held handles must refuse the ancestor rename"
        );
        assert_eq!(fixture.host.reads(), 1);
        assert_eq!(fixture.host.pending_len(), 0);
        let (output, _) = success(result_in_history(app.history(), "c1"));
        assert_eq!(output["content"].as_str(), Some("approved contents"));
    }

    #[test]
    fn a_stale_displayed_path_is_refused_before_reading() {
        let fixture = OutsideFixture::new("stale-path");
        let id = fixture.prepare("outside.txt").expect("prepare");
        // Direct adapter simulation: the stored display path no longer matches
        // the retained handle. Execution must refuse before any bytes are read.
        fixture.host.poison_path(&id);
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1);
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("approved target path changed")
        ));
    }

    #[test]
    fn the_absolute_path_appears_only_in_the_trusted_approval() {
        let fixture = OutsideFixture::new("path-only");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let path_text =
            fixture.host.trusted_path_text(&id).expect("trusted path text");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![
                tool_call("c2", json!({"resource": "sibling.txt"})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        let prompts = Rc::new(Cell::new(0usize));
        let seen: Rc<RefCell<Vec<ApprovalRequest>>> =
            Rc::new(RefCell::new(Vec::new()));
        let (prompt_count, request_log) = (prompts.clone(), seen.clone());
        app.set_approval_resolver(SharedApprovalResolver::new(
            move |request| {
                prompt_count.set(prompt_count.get() + 1);
                request_log.borrow_mut().push(request.clone());
                ApprovalVerdict::Approve
            },
        ))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive_dispatch(&mut app, &fixture.host);

        assert_eq!(prompts.get(), 1, "the sibling never prompts");
        assert_eq!(fixture.host.reads(), 1);
        assert_eq!(fixture.host.pending_len(), 0);
        recorded_preview(&seen.borrow()[0], &path_text);
        for request in provider.requests.borrow().iter() {
            assert!(!contains_path(&format!("{request:?}"), &path_text));
        }
        let (output, summary) =
            success(result_in_history(app.history(), "c1"));
        assert!(!contains_path(&format!("{output:?}"), &path_text));
        assert!(!contains_path(summary, &path_text));
        let ToolExecutionResult::Denied { message } =
            result_in_history(app.history(), "c2")
        else {
            panic!("the sibling must not gain authority");
        };
        assert!(!contains_path(message, &path_text));
        assert!(
            !format!("{:?}", app.history()).contains("sibling contents"),
            "the sibling's bytes never enter the transcript"
        );
    }

    #[test]
    fn preparation_refuses_invalid_protected_non_regular_and_workspace_targets()
     {
        let fixture = OutsideFixture::new("prepare-refusals");
        assert_eq!(
            fixture.host.prepare(
                fixture.workspace_dir(),
                fixture.external_dir(),
                "../escape.txt"
            ),
            Err(PrepareRefusal::InvalidName)
        );
        fs::write(fixture.external.join(".env"), b"secret")
            .expect("protected file");
        assert_eq!(
            fixture.host.prepare(
                fixture.workspace_dir(),
                fixture.external_dir(),
                ".env"
            ),
            Err(PrepareRefusal::ProtectedName)
        );
        // The verified name is the on-disk name: a case-variant spelling opens
        // the file but is refused by the handle-derived comparison.
        assert_eq!(
            fixture.host.prepare(
                fixture.workspace_dir(),
                fixture.external_dir(),
                "OUTSIDE.TXT"
            ),
            Err(PrepareRefusal::NameMismatch)
        );
        fs::create_dir_all(fixture.external.join("subdir"))
            .expect("external subdir");
        assert_eq!(
            fixture.host.prepare(
                fixture.workspace_dir(),
                fixture.external_dir(),
                "subdir"
            ),
            Err(PrepareRefusal::NotRegular)
        );
        assert_eq!(
            fixture.host.prepare(
                fixture.workspace_dir(),
                fixture.workspace_dir(),
                "denied.txt"
            ),
            Err(PrepareRefusal::OutsideWorkspace)
        );
        assert_eq!(fixture.host.pending_len(), 0);
    }

    #[test]
    fn an_ordinary_file_under_a_protected_parent_is_refused() {
        let fixture = OutsideFixture::new("protected-parent");
        // `.siralos` is protected but not in the default exclusion list;
        // `node_modules` is excluded but not protected, so the pair exercises
        // each predicate independently.
        for parent in [".siralos", "node_modules"] {
            let directory = fixture.external.join(parent);
            fs::create_dir_all(&directory).expect("protected parent");
            fs::write(directory.join("notes.txt"), b"protected\n")
                .expect("ordinary file");
            let handle = open_protected_dir(&directory);
            assert_eq!(
                fixture.host.prepare(
                    fixture.workspace_dir(),
                    &handle,
                    "notes.txt"
                ),
                Err(PrepareRefusal::ProtectedName),
                "{parent}"
            );
            assert_eq!(
                fixture.host.pending_len(),
                0,
                "a refused preparation creates no pending request"
            );
        }
    }

    #[test]
    fn a_second_prepare_is_refused_while_a_request_is_pending() {
        let fixture = OutsideFixture::new("one-slot");
        let id = fixture.prepare("outside.txt").expect("first prepare");
        assert_eq!(
            fixture.prepare("sibling.txt"),
            Err(PrepareRefusal::RequestPending)
        );
        assert_eq!(fixture.host.pending_len(), 1);
        assert!(fixture.host.trusted_path(&id).is_some());
    }

    #[test]
    fn a_cancelled_response_settles_the_request_without_reading() {
        let fixture = OutsideFixture::new("cancelled");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let registry = fixture.registry();
        let provider = ScriptProvider::new(vec![
            vec![
                tool_call("c1", json!({"resource": id.clone()})),
                completed(),
            ],
            vec![text("done"), completed()],
        ]);
        let mut app = SiralosApplication::new(
            &provider,
            &registry,
            ask_policy(),
            None,
            None,
        );
        app.send_prompt("read it".to_owned()).expect("prompt");
        app.cancel();
        let events = drive_dispatch(&mut app, &fixture.host);
        assert!(
            events.iter().any(|event| matches!(
                event,
                ToolLoopEvent::ResponseCancelled
            )),
            "the response must report cancellation"
        );
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(
            fixture.host.pending_len(),
            0,
            "the dispatch lifecycle settles the cancelled request"
        );
        assert!(provider.requests.borrow().is_empty());
    }

    #[test]
    fn a_pre_cancelled_tool_execution_releases_the_slot() {
        let fixture = OutsideFixture::new("cancelled-tool");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let tool = OutsideReadTool::new(fixture.host.clone());
        let token = CancellationToken::new();
        token.cancel();
        let outcome = tool.execute(&json!({"resource": id}), token.signal());
        assert!(matches!(outcome, ToolExecutionResult::Cancelled { .. }));
        assert_eq!(fixture.host.pending_len(), 0);
        assert_eq!(fixture.host.reads(), 0);
    }

    #[test]
    fn without_a_delete_sharing_guard_the_name_can_be_replaced() {
        let fixture = OutsideFixture::new("guard-control");
        // No prepared request: open the leaf with the default share mode and
        // show the rename succeeds, so the guarded cases are refused by the
        // retained handles rather than by the filesystem.
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        let _unguarded = fixture
            .external_dir()
            .open_with(std::path::Path::new("outside.txt"), &options)
            .expect("default-sharing handle");
        let substitute = write_substitute(&fixture);
        assert!(
            fs::rename(&substitute, &fixture.target).is_ok(),
            "without the delete-sharing guard the name can be replaced"
        );
    }

    #[test]
    fn a_retained_handle_reads_the_original_after_the_name_is_replaced() {
        let fixture = OutsideFixture::new("handle-source");
        let original = fs::read(&fixture.target).expect("original bytes");
        let mut handle = fs::File::open(&fixture.target).expect("held handle");
        fs::remove_file(&fixture.target).expect("remove the name");
        fs::write(&fixture.target, b"substitute bytes\n")
            .expect("write the substitute");
        let bytes =
            read_complete_bounded(&mut handle, 1024).expect("handle read");
        let BoundedReadOutcome::Complete(bytes) = bytes else {
            panic!("the retained handle must return complete bytes");
        };
        assert_eq!(bytes, original);
        assert_eq!(
            fs::read(&fixture.target).expect("pathname bytes"),
            b"substitute bytes\n",
            "the pathname now names a different object"
        );
    }
}
