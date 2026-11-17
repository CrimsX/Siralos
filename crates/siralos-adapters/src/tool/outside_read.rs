//! One-time outside-folder read proof (Phase 2a; tests only, Windows x86-64).
//!
//! The Host prepares one external file in trusted state: it opens the trusted
//! external parent and the file with a no-follow handle-relative open, verifies
//! the opened object through the same handle, derives the real name from the
//! held handles, applies the existing excluded/protected-path rules to that
//! verified name, checks the handle-derived path is outside the original
//! workspace, and keeps the file handle. The model receives only a fresh
//! opaque identifier; no ambient pathname is accepted from the model.
//!
//! One fixture-only tool asks for a one-time approval. Its preview is the only
//! place the verified absolute target path appears: the provider input carries
//! the identifier, the tool result carries the identifier, and the denial
//! messages carry neither. The Host ledger binds the tool name, canonical
//! input, and task revision; the pending entry binds that same request to the
//! retained handle, the identifier, and the fixture-local policy revision.
//! The pending entry is consumed before any content read, and a stale,
//! declined, cancelled, or spent request releases the handle.
//!
//! The route never widens the workspace: the original root (and its list,
//! search, and read authority) is used only to establish the outside
//! boundary. This module is compiled only for tests.

#![cfg(windows)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cap_fs_ext::OpenOptionsFollowExt;
use cap_primitives::fs::FollowSymlinks;
use cap_std::fs::Dir;
use serde_json::{Value, json};

use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::{
    ApprovalPreview, CapabilityId, Tool, permission::ReadPolicy,
};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::fs::{
    BoundedReadOutcome, is_link_or_reparse, read_complete_bounded,
};
use crate::workspace::handle_read::{gate_reason, handle_relative_name};
use crate::workspace::read::{ReadInput, ReadMode, project_read_bytes};

use super::workspace_tools::map_read_outcome;

/// The fixture capability the approval policy addresses.
const CAPABILITY: &str = "outside.read";

/// Why trusted preparation refused to create a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrepareRefusal {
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
    /// The verified name is excluded or protected from model inspection.
    ProtectedName,
    /// The handle-derived name or path did not match the supplied name.
    NameMismatch,
}

/// One prepared, not yet approved outside read.
struct PreparedRead {
    /// The retained handle: the same object the approval preview describes.
    file: File,
    /// The name derived from the parent and leaf handles and re-gated.
    verified_name: String,
    /// The handle-derived absolute path shown to the trusted frontend.
    trusted_path: PathBuf,
    /// The fixture-local policy revision this request was prepared under.
    policy_revision: u64,
    /// Metadata size used by the trusted preview.
    size: u64,
}

#[derive(Default)]
struct HostState {
    policy_revision: u64,
    pending: BTreeMap<String, PreparedRead>,
    hard_denied: BTreeSet<String>,
    reads: usize,
}

/// Host-owned outside-resource state shared with the fixture-only tool.
#[derive(Clone, Default)]
struct OutsideReadHost(Rc<RefCell<HostState>>);

impl OutsideReadHost {
    fn new() -> Self {
        Self::default()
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
        if gate_reason(derived.as_str(), &ReadPolicy::allow_all()).is_some() {
            return Err(PrepareRefusal::ProtectedName);
        }

        let policy_revision = self.0.borrow().policy_revision;
        // Fresh and opaque: a process-local counter, never a path or name.
        let id = format!("outside-resource-{}", crate::test_support::unique());
        self.0.borrow_mut().pending.insert(
            id.clone(),
            PreparedRead {
                file,
                verified_name: derived.as_str().to_owned(),
                trusted_path,
                policy_revision,
                size: metadata.len(),
            },
        );
        Ok(id)
    }

    fn pending_len(&self) -> usize {
        self.0.borrow().pending.len()
    }

    fn reads(&self) -> usize {
        self.0.borrow().reads
    }

    fn trusted_path(&self, id: &str) -> Option<PathBuf> {
        self.0
            .borrow()
            .pending
            .get(id)
            .map(|prepared| prepared.trusted_path.clone())
    }

    fn verified_name(&self, id: &str) -> Option<String> {
        self.0
            .borrow()
            .pending
            .get(id)
            .map(|prepared| prepared.verified_name.clone())
    }

    /// Release one pending request. The trusted frontend settles a declined
    /// request by calling this; the popup slice owns that hook in the product.
    fn release(&self, id: &str) {
        self.0.borrow_mut().pending.remove(id);
    }

    fn release_all(&self) {
        self.0.borrow_mut().pending.clear();
    }

    /// A hard Host denial: the identifier stays denied and never prompts.
    fn hard_deny(&self, id: &str) {
        self.0.borrow_mut().hard_denied.insert(id.to_owned());
    }

    /// Advance the fixture-local policy revision. Prepared requests are now
    /// stale; the next presentation or execution refuses and releases them.
    fn advance_policy_revision(&self) {
        self.0.borrow_mut().policy_revision += 1;
    }
}

/// Fixture-only approval-gated tool over prepared outside resources.
struct OutsideReadTool {
    host: OutsideReadHost,
    capability: CapabilityId,
}

impl OutsideReadTool {
    fn new(host: OutsideReadHost) -> Self {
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
        let mut state = self.host.0.borrow_mut();
        if state.hard_denied.contains(id) {
            // A hard denial is settled here: no prompt, no retained handle.
            state.pending.remove(id);
            return None;
        }
        let revision = state.policy_revision;
        match state.pending.get(id) {
            Some(prepared) if prepared.policy_revision == revision => {}
            Some(_) => {
                // Revocation invalidates the prepared request before any
                // presentation; release the retained handle.
                state.pending.remove(id);
                return None;
            }
            None => return None,
        }
        let prepared = state.pending.get(id)?;
        Some(ApprovalPreview {
            title: "Read outside-folder resource".to_owned(),
            lines: vec![
                format!("Target: {}", prepared.trusted_path.display()),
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
        // Consume the pending request before any content I/O: a replay finds
        // nothing, and every later refusal still releases the handle.
        let prepared = { self.host.0.borrow_mut().pending.remove(id) };
        let Some(mut prepared) = prepared else {
            return ToolExecutionResult::Denied {
                message: "Unknown or spent outside-folder resource; no request was made and nothing was read.".to_owned(),
            };
        };
        if self.host.0.borrow().hard_denied.contains(id) {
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
        if prepared.policy_revision != revision {
            return ToolExecutionResult::Denied {
                message: "The outside-folder request is stale; no read was performed.".to_owned(),
            };
        }
        let metadata = match prepared.file.metadata() {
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
            &mut prepared.file,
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
        CAPABILITY, OutsideReadHost, OutsideReadTool, PrepareRefusal,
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

    use std::cell::{Cell, RefCell};
    use std::fs;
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
            let external_dir = cap_std::fs::Dir::open_ambient_dir(
                &external,
                cap_std::ambient_authority(),
            )
            .expect("external handle");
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
            self.host.release_all();
            self.workspace_dir.take();
            self.external_dir.take();
            let _ = fs::remove_dir_all(&self.base);
        }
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

    fn drive<P: ModelProvider>(
        app: &mut SiralosApplication<'_, P>,
    ) -> Vec<ToolLoopEvent> {
        let mut events = Vec::new();
        while let Some(event) = app.poll_event() {
            events.push(event);
        }
        events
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
    fn an_approved_outside_read_runs_once_and_replay_is_refused() {
        let fixture = OutsideFixture::new("approved");
        let id = fixture.prepare("outside.txt").expect("prepare target");
        let path = fixture.host.trusted_path(&id).expect("trusted path");
        let path_text = path.display().to_string();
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
        drive(&mut app);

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
        drive(&mut app);

        assert_eq!(fixture.host.reads(), 0);
        let ToolExecutionResult::Denied { message } =
            result_in_history(app.history(), "c1")
        else {
            panic!("missing approval must deny");
        };
        assert!(message.contains("no matching approval"));
        assert_eq!(fixture.host.pending_len(), 1);
        // The Host settles an unapproved request by releasing its handle.
        fixture.host.release(&id);
        assert_eq!(fixture.host.pending_len(), 0);
    }

    #[test]
    fn an_explicit_denial_never_reads_and_releases_the_handle() {
        let fixture = OutsideFixture::new("denied");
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
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        let host = fixture.host.clone();
        let released = id.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            host.release(&released);
            ApprovalVerdict::Deny
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive(&mut app);

        assert_eq!(prompts.get(), 1);
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("the host denied the request")
        ));
    }

    #[test]
    fn unknown_identifiers_and_workspace_paths_never_prompt() {
        let fixture = OutsideFixture::new("unknown");
        let id = fixture.prepare("outside.txt").expect("prepare");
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
        drive(&mut app);

        assert_eq!(prompts.get(), 0, "unknown targets never prompt");
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 1);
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
        fixture.host.release(&id);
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
        drive(&mut app);
        assert_eq!(prompts.get(), 0);
        assert_eq!(fixture.host.reads(), 0);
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
        drive(&mut app);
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
        drive(&mut app);
        assert_eq!(approved_but_denied.host.reads(), 0);
        assert_eq!(approved_but_denied.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { message }
                if message.contains("denied by host policy")
        ));
    }

    #[test]
    fn a_changed_policy_revision_refuses_and_releases() {
        // Presentation path: the pending request is stale before the resolver
        // is consulted, and the retained handle is dropped.
        let fixture = OutsideFixture::new("stale-presentation");
        let id = fixture.prepare("outside.txt").expect("prepare");
        fixture.host.advance_policy_revision();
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
        drive(&mut app);
        assert_eq!(prompts.get(), 0);
        assert_eq!(fixture.host.reads(), 0);
        assert_eq!(fixture.host.pending_len(), 0);
        assert!(matches!(
            result_in_history(app.history(), "c1"),
            ToolExecutionResult::Denied { .. }
        ));

        // Execution path: a revision change after preparation but before the
        // read is refused by the final check. The application's presentation
        // path refuses a stale entry before the resolver, so the execution
        // check is exercised directly here.
        let execution = OutsideFixture::new("stale-execution");
        let id = execution.prepare("outside.txt").expect("prepare");
        execution.host.advance_policy_revision();
        let tool = OutsideReadTool::new(execution.host.clone());
        let token = CancellationToken::new();
        let outcome = tool.execute(&json!({"resource": id}), token.signal());
        assert!(matches!(
            outcome,
            ToolExecutionResult::Denied { message }
                if message.contains("stale")
        ));
        assert_eq!(execution.host.reads(), 0);
        assert_eq!(execution.host.pending_len(), 0);
    }

    #[test]
    fn a_substituted_target_cannot_redirect_the_approved_handle() {
        let fixture = OutsideFixture::new("substituted");
        let id = fixture.prepare("outside.txt").expect("prepare");
        // Replace the name with a different object. On Windows the retained
        // handle still addresses the approved file object, not this name.
        fs::remove_file(&fixture.target).expect("remove the named target");
        fs::write(&fixture.target, b"substitute bytes\n")
            .expect("write the substitute");
        assert_eq!(
            fs::read(&fixture.target).expect("pathname bytes"),
            b"substitute bytes\n",
            "the fixture must change what the name resolves to"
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
        let prompts = Rc::new(Cell::new(0usize));
        let count = prompts.clone();
        app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
            count.set(count.get() + 1);
            ApprovalVerdict::Approve
        }))
        .expect("install resolver");
        app.send_prompt("read it".to_owned()).expect("prompt");
        drive(&mut app);

        let (output, _) = success(result_in_history(app.history(), "c1"));
        assert_eq!(
            output["content"].as_str(),
            Some("approved contents"),
            "the approved handle read the original object"
        );
        let digest = sha256_hex(b"approved contents\n");
        assert_eq!(output["sha256"].as_str(), Some(digest.as_str()));
        assert_ne!(output["content"].as_str(), Some("substitute bytes"));
        assert_eq!(fixture.host.reads(), 1);
    }

    #[test]
    fn the_absolute_path_appears_only_in_the_trusted_approval() {
        let fixture = OutsideFixture::new("path-only");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let path = fixture.host.trusted_path(&id).expect("trusted path");
        let path_text = path.display().to_string();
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
        drive(&mut app);

        assert_eq!(prompts.get(), 1, "the sibling never prompts");
        assert_eq!(fixture.host.reads(), 1);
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
    fn a_cancelled_request_releases_the_handle_without_reading() {
        let fixture = OutsideFixture::new("cancelled");
        let id = fixture.prepare("outside.txt").expect("prepare");
        let tool = OutsideReadTool::new(fixture.host.clone());
        let token = CancellationToken::new();
        token.cancel();
        let outcome = tool.execute(&json!({"resource": id}), token.signal());
        assert!(matches!(outcome, ToolExecutionResult::Cancelled { .. }));
        assert_eq!(fixture.host.pending_len(), 0);
        assert_eq!(fixture.host.reads(), 0);
    }
}
