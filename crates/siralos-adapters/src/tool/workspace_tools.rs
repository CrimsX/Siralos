//! `workspace.list` / `workspace.read` / `workspace.search` Tool
//! adapters over the R4 workspace primitives.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::permission::ReadPolicy;
use siralos_core::tool::{CapabilityId, Tool};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;

use crate::workspace::list::{EntryKind, ListOutcome, list_directory};
use crate::workspace::read::{
    ReadInputError, ReadOutcome, parse_read_input, read_file,
};
use crate::workspace::root::{WorkspaceRootError, resolve_workspace_root};
use crate::workspace::search::{
    SearchOutcome, parse_search_input, search_with_cancellation,
};

const WORKSPACE_READ_CAPABILITY: &str = "workspace.read";

fn workspace_read_capability() -> CapabilityId {
    CapabilityId::parse(WORKSPACE_READ_CAPABILITY)
        .expect("workspace.read is a valid capability id")
}

fn workspace_root(root: &Path) -> Result<PathBuf, WorkspaceRootError> {
    resolve_workspace_root(root)
}

/// The `workspace.list` Tool adapter.
pub struct WorkspaceListTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    policy: ReadPolicy,
}

impl WorkspaceListTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "workspace.list".to_owned(),
                description:
                    "List one directory within the approved workspace."
                        .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Directory path relative to the workspace root. Defaults to the workspace root."
                        }
                    },
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            policy: ReadPolicy::allow_all(),
        })
    }

    /// Construct the adapter with a Host-supplied path policy.
    ///
    /// The policy can only narrow: the capability gate, containment, and the
    /// protected-path classifiers are decided separately and still apply.
    pub fn with_read_policy(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let mut tool = Self::new(root)?;
        tool.policy = policy;
        Ok(tool)
    }
}

impl Tool for WorkspaceListTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let requested = match parse_list_input(input) {
            Ok(path) => path,
            Err(message) => {
                return ToolExecutionResult::InvalidInput { message };
            }
        };
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Listing was cancelled.".to_owned(),
            };
        }
        map_list_outcome(
            list_directory(
                &self.root,
                &requested,
                &WORKSPACE_LIMITS,
                &self.policy,
            ),
            cancellation,
        )
    }
}

/// Project one [`ListOutcome`] onto the tool result surface.
///
/// The pathname listing and the handle-bound listing share this, so entry JSON,
/// the summary, and the truncated flag cannot drift apart. Cancellation is
/// checked in the success arm only: the frontends must still receive a denial
/// or failure that was decided before the signal arrived.
fn map_list_outcome(
    outcome: ListOutcome,
    cancellation: CancellationSignal<'_>,
) -> ToolExecutionResult {
    match outcome {
        ListOutcome::Denied { message } => {
            ToolExecutionResult::Denied { message }
        }
        ListOutcome::Failed { message } => {
            ToolExecutionResult::Failed { message }
        }
        ListOutcome::Success { path, entries, truncated } => {
            if cancellation.is_cancelled() {
                return ToolExecutionResult::Cancelled {
                    message: "Listing was cancelled.".to_owned(),
                };
            }
            let output_entries: Vec<Value> = entries
                .into_iter()
                .map(|entry| match entry.kind {
                    EntryKind::File { size } => json!({
                        "name": entry.name,
                        "path": entry.path,
                        "type": "file",
                        "size": size,
                    }),
                    EntryKind::Directory => json!({
                        "name": entry.name,
                        "path": entry.path,
                        "type": "directory",
                    }),
                    EntryKind::Symlink => json!({
                        "name": entry.name,
                        "path": entry.path,
                        "type": "symlink",
                    }),
                    EntryKind::Other => json!({
                        "name": entry.name,
                        "path": entry.path,
                        "type": "other",
                    }),
                })
                .collect();
            let count = output_entries.len();
            ToolExecutionResult::Success {
                output: json!({
                    "path": path,
                    "entries": output_entries,
                    "truncated": truncated,
                }),
                summary: format!(
                    "{count} entries{}",
                    if truncated { " (truncated)" } else { "" }
                ),
            }
        }
    }
}

/// The `workspace.read` Tool adapter.
pub struct WorkspaceReadTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    // Frozen for pinned replay: this adapter always reads under the allow-all
    // policy, so its outcomes are byte-identical to before the policy existed.
    policy: ReadPolicy,
}

impl WorkspaceReadTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "workspace.read".to_owned(),
                description: "Read one text file inside the workspace. Modes: exact (authoritative source for editing, returns a revision handle), structural (deterministic GDScript declarations), summary (bounded advisory overview). Summaries/structural views are never authoritative source."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File path relative to the workspace root."
                        },
                        "startLine": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "One-based start line (exact mode). Defaults to 1."
                        },
                        "endLine": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Inclusive one-based end line (exact mode). Defaults to the last line."
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["exact", "structural", "summary"],
                            "description": "exact (default), structural, or summary."
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            policy: ReadPolicy::allow_all(),
        })
    }
}

impl Tool for WorkspaceReadTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        execute_read(&self.root, input, cancellation, &self.policy)
    }
}

/// The default `read` Tool: the bounded workspace read surface projected
/// under its short name. It shares the bounded backend and the exact-read
/// path with `workspace.read`; the projected definition differs (this one is
/// exact-only) and so does its handling of the unsupported modes.
pub struct ReadTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    policy: ReadPolicy,
}

impl ReadTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "read".to_owned(),
                description: "Read exact text from one workspace file. Returns the requested line range, the complete file's SHA-256, and a nullable revision handle (null on this surface). Read a file before proposing edits."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File path relative to the workspace root."
                        },
                        "startLine": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "One-based start line. Defaults to 1."
                        },
                        "endLine": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Inclusive one-based end line. Defaults to the last line."
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["exact"],
                            "description": "Only \"exact\" is accepted; omit or send \"exact\"."
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            policy: ReadPolicy::allow_all(),
        })
    }

    /// Construct the adapter with a Host-supplied path policy.
    ///
    /// The policy can only narrow: the capability gate, containment, and the
    /// protected-path classifiers are decided separately and still apply.
    pub fn with_read_policy(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let mut tool = Self::new(root)?;
        tool.policy = policy;
        Ok(tool)
    }
}

impl Tool for ReadTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        // The live surface is exact-only: every other mode is refused BEFORE
        // any filesystem work. The rejection lives here, not in
        // `execute_read`, because the shared backend keeps the legacy
        // structural/summary dispositions that the frozen `workspace.read`
        // replay adapter still pins.
        if let Some(mode) = input.get("mode") {
            if mode.as_str() != Some("exact") {
                return ToolExecutionResult::InvalidInput {
                    message: "read accepts only mode \"exact\".".to_owned(),
                };
            }
        }
        execute_read(&self.root, input, cancellation, &self.policy)
    }
}

/// Shared bounded-read execution behind `workspace.read` and `read`.
fn execute_read(
    root: &Path,
    input: &Value,
    cancellation: CancellationSignal<'_>,
    policy: &ReadPolicy,
) -> ToolExecutionResult {
    let parsed = match parse_read_input(input) {
        Ok(parsed) => parsed,
        Err(error) => {
            return ToolExecutionResult::InvalidInput {
                message: read_input_error_message(error),
            };
        }
    };
    if cancellation.is_cancelled() {
        return ToolExecutionResult::Cancelled {
            message: "Reading was cancelled.".to_owned(),
        };
    }
    map_read_outcome(read_file(
        root,
        &parsed,
        &WORKSPACE_LIMITS,
        None,
        cancellation.is_cancelled(),
        policy,
    ))
}

/// Project one [`ReadOutcome`] onto the tool result surface.
///
/// The ordinary and handle-bound routes share this, so their JSON shape,
/// summaries, and refusal mapping cannot drift apart.
pub(super) fn map_read_outcome(outcome: ReadOutcome) -> ToolExecutionResult {
    match outcome {
        ReadOutcome::InvalidInput { message } => {
            ToolExecutionResult::InvalidInput { message }
        }
        ReadOutcome::Denied { message } => {
            ToolExecutionResult::Denied { message }
        }
        ReadOutcome::Cancelled => ToolExecutionResult::Cancelled {
            message: "Reading was cancelled.".to_owned(),
        },
        ReadOutcome::Failed { message } => {
            ToolExecutionResult::Failed { message }
        }
        ReadOutcome::Unsupported {
            path,
            mode,
            revision,
            supported,
            reason,
        } => {
            if supported {
                // GDScript structural/summary extraction is Godot
                // language intelligence (R8/R9), not R7.2.
                return ToolExecutionResult::Unavailable { message: reason };
            }
            let mode = mode.as_str();
            ToolExecutionResult::Success {
                output: json!({
                    "path": path,
                    "mode": mode,
                    "revision": revision,
                    "supported": false,
                    "reason": reason,
                }),
                summary: format!("{mode} read unsupported for this file type"),
            }
        }
        ReadOutcome::Success {
            path,
            sha256,
            revision,
            content,
            start_line,
            end_line,
            total_lines,
            truncated,
        } => {
            let lines = end_line - start_line + 1;
            ToolExecutionResult::Success {
                output: json!({
                    "path": path,
                    "sha256": sha256,
                    "revision": revision,
                    "content": content,
                    "startLine": start_line,
                    "endLine": end_line,
                    "totalLines": total_lines,
                    "truncated": truncated,
                }),
                summary: format!(
                    "{lines} lines{}",
                    if truncated { " (truncated)" } else { "" }
                ),
            }
        }
    }
}

/// Windows `read` adapter that serves exact reads through the handle-bound
/// route instead of the pathname route (Phase 2a).
///
/// It shares the live `read` definition, capability, policy, and result
/// mapping, so the only difference is which read path produces the bytes. The
/// one-run scoped session registers this type on Windows.
#[cfg(windows)]
pub struct ScopedReadTool {
    inner: ReadTool,
    workspace: cap_std::fs::Dir,
    policy: ReadPolicy,
}

#[cfg(windows)]
impl ScopedReadTool {
    /// Open the workspace directory handle and bind it to a scoped read.
    pub fn new(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|_| {
            WorkspaceRootError::NotAccessible(
                "workspace handle cannot be opened".to_owned(),
            )
        })?;
        Self::with_workspace(root, workspace, policy)
    }

    /// Bind a scoped read to an already-opened workspace handle.
    pub fn with_workspace(
        root: &Path,
        workspace: cap_std::fs::Dir,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            inner: ReadTool::with_read_policy(root, policy.clone())?,
            workspace,
            policy,
        })
    }
}

#[cfg(windows)]
impl Tool for ScopedReadTool {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    fn capability(&self) -> &CapabilityId {
        self.inner.capability()
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        // The live surface is exact-only, checked before any filesystem work.
        if let Some(mode) = input.get("mode") {
            if mode.as_str() != Some("exact") {
                return ToolExecutionResult::InvalidInput {
                    message: "read accepts only mode \"exact\".".to_owned(),
                };
            }
        }
        let parsed = match parse_read_input(input) {
            Ok(parsed) => parsed,
            Err(error) => {
                return ToolExecutionResult::InvalidInput {
                    message: read_input_error_message(error),
                };
            }
        };
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Reading was cancelled.".to_owned(),
            };
        }
        map_read_outcome(
            crate::workspace::handle_read::read_file_handle_bound(
                &self.workspace,
                &parsed,
                &WORKSPACE_LIMITS,
                &self.policy,
            ),
        )
    }
}

/// Windows `workspace.list` adapter that enumerates from the opened
/// directory handle instead of a reconstructed pathname (Phase 2a).
///
/// It shares the live `workspace.list` definition, capability, policy, and
/// result mapping. The only difference is the route: the walk holds a directory
/// handle, that handle's real name is verified and gated, and the entries come
/// from `GetFileInformationByHandleEx` on that handle through the ADR 0041
/// waiver module.
#[cfg(windows)]
pub struct ScopedListTool {
    inner: WorkspaceListTool,
    workspace: cap_std::fs::Dir,
    policy: ReadPolicy,
}

#[cfg(windows)]
impl ScopedListTool {
    /// Open the workspace directory handle and bind it to a scoped listing.
    pub fn new(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|_| {
            WorkspaceRootError::NotAccessible(
                "workspace handle cannot be opened".to_owned(),
            )
        })?;
        Self::with_workspace(root, workspace, policy)
    }

    /// Bind a scoped listing to an already-opened workspace handle.
    pub fn with_workspace(
        root: &Path,
        workspace: cap_std::fs::Dir,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            inner: WorkspaceListTool::with_read_policy(root, policy.clone())?,
            workspace,
            policy,
        })
    }

    /// Walk to the requested directory and enumerate it from the handle.
    fn list_handle_bound(&self, requested: &str) -> ListOutcome {
        use crate::workspace::handle_dir;
        use crate::workspace::handle_read::{
            gate_reason, handle_relative_name,
        };
        use cap_fs_ext::DirExt;

        let parsed =
            match siralos_core::workspace::path::WorkspaceRelativePath::parse(
                requested,
            ) {
                Ok(path) => path,
                Err(rejection) => {
                    return ListOutcome::Denied {
                        message: rejection.to_string(),
                    };
                }
            };
        let requested_name = parsed.as_str().to_owned();
        if let Some(reason) = gate_reason(&requested_name, &self.policy) {
            return ListOutcome::Denied { message: reason };
        }

        // One validated component per no-follow open, verified from the handle.
        let components = parsed.components();
        let mut current: Option<cap_std::fs::Dir> = None;
        for component in &components {
            let opened = match current.as_ref() {
                None => self.workspace.open_dir_nofollow(component),
                Some(directory) => directory.open_dir_nofollow(component),
            };
            let directory = match opened {
                Ok(directory) => directory,
                Err(error) => {
                    return ListOutcome::Denied {
                        message: list_open_refusal(&error),
                    };
                }
            };
            let metadata = match directory
                .try_clone()
                .ok()
                .and_then(|clone| clone.into_std_file().metadata().ok())
            {
                Some(metadata) => metadata,
                None => {
                    return ListOutcome::Failed {
                        message: "Cannot inspect directory.".to_owned(),
                    };
                }
            };
            if crate::workspace::fs::is_link_or_reparse(&metadata) {
                return ListOutcome::Denied {
                    message: "Path crosses a link or reparse point."
                        .to_owned(),
                };
            }
            if !metadata.is_dir() {
                return ListOutcome::Failed {
                    message: "Target is not a directory.".to_owned(),
                };
            }
            current = Some(directory);
        }
        let directory = match current.as_ref() {
            Some(directory) => directory,
            None => &self.workspace,
        };

        // Verify the directory's real name from the handle, then gate it.
        let verified = if components.is_empty() {
            ".".to_owned()
        } else {
            let handle_file = match directory
                .try_clone()
                .ok()
                .map(|clone| clone.into_std_file())
            {
                Some(file) => file,
                None => {
                    return ListOutcome::Failed {
                        message: "Cannot inspect directory.".to_owned(),
                    };
                }
            };
            match handle_relative_name(&self.workspace, &handle_file) {
                Some(name) => name.as_str().to_owned(),
                None => {
                    return ListOutcome::Denied {
                        message:
                            "Path cannot be verified from the opened handle."
                                .to_owned(),
                    };
                }
            }
        };
        if let Some(reason) = gate_reason(&verified, &self.policy) {
            return ListOutcome::Denied { message: reason };
        }

        // Enumerate the verified handle, then gate each child before it is
        // named in the result.
        let bound = WORKSPACE_LIMITS.max_directory_entries;
        let (found, mut truncated) =
            match handle_dir::entries(directory, bound + 1) {
                Ok(found) => found,
                Err(_) => {
                    return ListOutcome::Failed {
                        message: "Cannot list directory.".to_owned(),
                    };
                }
            };
        let mut names: Vec<(String, String, crate::workspace::EntryKind)> =
            Vec::new();
        for entry in found {
            if entry
                .name
                .starts_with(crate::workspace::fs::MUTATION_TEMP_PREFIX)
            {
                continue;
            }
            let child = if verified == "." {
                entry.name.clone()
            } else {
                format!("{verified}/{}", entry.name)
            };
            if gate_reason(&child, &self.policy).is_some() {
                continue;
            }
            let kind = if entry.is_reparse_point() {
                crate::workspace::EntryKind::Symlink
            } else if entry.is_directory() {
                crate::workspace::EntryKind::Directory
            } else {
                crate::workspace::EntryKind::File { size: entry.size }
            };
            names.push((entry.name, child, kind));
        }
        names.sort_by(|left, right| left.0.cmp(&right.0));
        truncated = truncated || names.len() > bound;
        names.truncate(bound);
        let entries: Vec<crate::workspace::ListEntry> = names
            .into_iter()
            .map(|(name, path, kind)| crate::workspace::ListEntry {
                name,
                path,
                kind,
            })
            .collect();
        ListOutcome::Success { path: verified, entries, truncated }
    }
}

#[cfg(windows)]
impl Tool for ScopedListTool {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    fn capability(&self) -> &CapabilityId {
        self.inner.capability()
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let requested = match parse_list_input(input) {
            Ok(path) => path,
            Err(message) => {
                return ToolExecutionResult::InvalidInput { message };
            }
        };
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Listing was cancelled.".to_owned(),
            };
        }
        map_list_outcome(self.list_handle_bound(&requested), cancellation)
    }
}

/// Map one walk/open failure onto the listing surface.
#[cfg(windows)]
fn list_open_refusal(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        // ERROR_STOPPED_ON_SYMLINK
        Some(681) => "Path crosses a link or reparse point.".to_owned(),
        _ => "Cannot open directory handle-relative.".to_owned(),
    }
}

/// The `workspace.search` Tool adapter.
pub struct WorkspaceSearchTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    policy: ReadPolicy,
}

impl WorkspaceSearchTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "workspace.search".to_owned(),
                description: "Search text files recursively within a bounded workspace directory."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Literal text to search for (case-sensitive)."
                        },
                        "path": {
                            "type": "string",
                            "description": "Directory path relative to the workspace root. Defaults to the workspace root."
                        },
                        "maxResults": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Maximum number of matches to return."
                        }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            policy: ReadPolicy::allow_all(),
        })
    }

    /// Construct the adapter with a Host-supplied path policy.
    ///
    /// The policy can only narrow: the capability gate, containment, and the
    /// protected-path classifiers are decided separately and still apply.
    pub fn with_read_policy(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let mut tool = Self::new(root)?;
        tool.policy = policy;
        Ok(tool)
    }
}

impl Tool for WorkspaceSearchTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let parsed = match parse_search_input(input, &WORKSPACE_LIMITS) {
            Ok(parsed) => parsed,
            Err(message) => {
                return ToolExecutionResult::InvalidInput { message };
            }
        };
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Search was cancelled.".to_owned(),
            };
        }
        map_search_outcome(
            search_with_cancellation(
                &self.root,
                &parsed,
                &WORKSPACE_LIMITS,
                cancellation,
                &self.policy,
            ),
            cancellation,
        )
    }
}

/// Project one [`SearchOutcome`] onto the tool result surface.
///
/// The pathname search and the handle-bound search share this, so match JSON,
/// counters, the truncation reason, and the summary cannot drift apart.
fn map_search_outcome(
    outcome: SearchOutcome,
    cancellation: CancellationSignal<'_>,
) -> ToolExecutionResult {
    match outcome {
        SearchOutcome::InvalidInput { message } => {
            ToolExecutionResult::InvalidInput { message }
        }
        SearchOutcome::Denied { message } => {
            ToolExecutionResult::Denied { message }
        }
        SearchOutcome::Cancelled => ToolExecutionResult::Cancelled {
            message: "Search was cancelled.".to_owned(),
        },
        SearchOutcome::Success {
            query,
            path,
            matches,
            scanned_files,
            skipped_files,
            truncated,
            truncation_reason,
        } => {
            if cancellation.is_cancelled() {
                return ToolExecutionResult::Cancelled {
                    message: "Search was cancelled.".to_owned(),
                };
            }
            let count = matches.len();
            let output_matches: Vec<Value> = matches
                .into_iter()
                .map(|entry| {
                    json!({
                        "path": entry.path,
                        "line": entry.line,
                        "column": entry.column,
                        "text": entry.text,
                    })
                })
                .collect();
            ToolExecutionResult::Success {
                output: json!({
                    "query": query,
                    "path": path,
                    "matches": output_matches,
                    "scannedFiles": scanned_files,
                    "skippedFiles": skipped_files,
                    "truncated": truncated,
                    "truncationReason": truncation_reason
                        .map(|reason| reason.as_str()),
                }),
                summary: format!(
                    "{count} matches{}",
                    if truncated { " (truncated)" } else { "" }
                ),
            }
        }
    }
}

/// Windows `workspace.search` adapter that enumerates and reads authorized
/// handles instead of pathnames (Phase 2a).
///
/// It shares the live `workspace.search` definition, capability, policy, result
/// mapper, matching routine, limits, and truncation vocabulary. The traversal
/// is the only new part: every directory is enumerated from its verified
/// handle and every file is read from its verified handle.
#[cfg(windows)]
pub struct ScopedSearchTool {
    inner: WorkspaceSearchTool,
    workspace: cap_std::fs::Dir,
    policy: ReadPolicy,
}

#[cfg(windows)]
impl ScopedSearchTool {
    /// Open the workspace directory handle and bind it to a scoped search.
    pub fn new(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|_| {
            WorkspaceRootError::NotAccessible(
                "workspace handle cannot be opened".to_owned(),
            )
        })?;
        Self::with_workspace(root, workspace, policy)
    }

    /// Bind a scoped search to an already-opened workspace handle.
    pub fn with_workspace(
        root: &Path,
        workspace: cap_std::fs::Dir,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            inner: WorkspaceSearchTool::with_read_policy(
                root,
                policy.clone(),
            )?,
            workspace,
            policy,
        })
    }
}

#[cfg(windows)]
impl Tool for ScopedSearchTool {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    fn capability(&self) -> &CapabilityId {
        self.inner.capability()
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let parsed = match parse_search_input(input, &WORKSPACE_LIMITS) {
            Ok(parsed) => parsed,
            Err(message) => {
                return ToolExecutionResult::InvalidInput { message };
            }
        };
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "Search was cancelled.".to_owned(),
            };
        }
        map_search_outcome(
            crate::workspace::handle_search::search_handle_bound(
                &self.workspace,
                &parsed,
                &WORKSPACE_LIMITS,
                &self.policy,
                cancellation,
            ),
            cancellation,
        )
    }
}

/// A Windows scoped toolset bound to one opened launch folder.
///
/// All three tools share one `ReadPolicy` and clones of the same directory
/// handle, so the read, list, and search routes authorize and enumerate the
/// same opened folder rather than re-resolving the launch path.
#[cfg(windows)]
pub struct ScopedToolset {
    read: ScopedReadTool,
    list: ScopedListTool,
    search: ScopedSearchTool,
    outside_host: crate::tool::OutsideReadHost,
    outside_request: crate::tool::OutsideRequestTool,
    outside_read: crate::tool::OutsideReadTool,
}

#[cfg(windows)]
impl ScopedToolset {
    /// Open the launch folder once and bind all three scoped tools to it.
    pub fn new(
        root: &Path,
        policy: ReadPolicy,
    ) -> Result<Self, WorkspaceRootError> {
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|_| {
            WorkspaceRootError::NotAccessible(
                "workspace handle cannot be opened".to_owned(),
            )
        })?;
        let clone = |dir: &cap_std::fs::Dir| {
            dir.try_clone().map_err(|_| {
                WorkspaceRootError::NotAccessible(
                    "workspace handle cannot be cloned".to_owned(),
                )
            })
        };
        let read = ScopedReadTool::with_workspace(
            root,
            clone(&workspace)?,
            policy.clone(),
        )?;
        let list = ScopedListTool::with_workspace(
            root,
            clone(&workspace)?,
            policy.clone(),
        )?;
        let search = ScopedSearchTool::with_workspace(
            root,
            clone(&workspace)?,
            policy,
        )?;
        let outside_host = crate::tool::OutsideReadHost::new();
        let outside_request = crate::tool::OutsideRequestTool::new(
            outside_host.clone(),
            workspace,
        );
        let outside_read =
            crate::tool::OutsideReadTool::new(outside_host.clone());
        Ok(Self {
            read,
            list,
            search,
            outside_host,
            outside_request,
            outside_read,
        })
    }

    /// The shared outside-read host, for the worker's trusted UI resolver.
    #[must_use]
    pub fn outside_host(&self) -> crate::tool::OutsideReadHost {
        self.outside_host.clone()
    }

    /// Consume the set into the model-facing tools.
    pub fn into_tools(self) -> Vec<Box<dyn Tool>> {
        vec![
            Box::new(self.read),
            Box::new(self.list),
            Box::new(self.search),
            Box::new(self.outside_request),
            Box::new(self.outside_read),
        ]
    }
}

fn parse_list_input(input: &Value) -> Result<String, String> {
    let object = match input {
        Value::Object(object) => object,
        _ => return Err("Tool input must be a JSON object.".to_owned()),
    };
    match object.get("path") {
        None => Ok(".".to_owned()),
        Some(Value::String(path)) => Ok(path.clone()),
        Some(_) => Err("\"path\" must be a string.".to_owned()),
    }
}

fn read_input_error_message(error: ReadInputError) -> String {
    match error {
        ReadInputError::NotAnObject => {
            "Tool input must be a JSON object.".to_owned()
        }
        ReadInputError::MissingPath => "\"path\" is required.".to_owned(),
        ReadInputError::PathNotString => {
            "\"path\" must be a string.".to_owned()
        }
        ReadInputError::InvalidLineNumber(key) => {
            format!("\"{key}\" must be a positive integer.")
        }
        ReadInputError::EndBeforeStart => {
            "\"endLine\" must not precede \"startLine\".".to_owned()
        }
        ReadInputError::InvalidMode => {
            "\"mode\" must be \"exact\", \"structural\", or \"summary\"."
                .to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use serde_json::json;
    use siralos_core::provider::{CancellationToken, ToolExecutionResult};
    use siralos_core::tool::Tool;
    use siralos_core::tool::permission::{
        PermissionRule, ReadPolicy, ReadRule, ReadRuleScope,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;

    #[cfg(windows)]
    use super::ScopedListTool;
    #[cfg(windows)]
    use super::ScopedReadTool;
    #[cfg(windows)]
    use super::ScopedSearchTool;
    use super::{
        ReadTool, WorkspaceListTool, WorkspaceReadTool, WorkspaceSearchTool,
    };

    use crate::test_support::unique;

    struct Fixture {
        root: std::path::PathBuf,
        before: BTreeMap<String, Vec<u8>>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "siralos-tool-ws-{}-{}",
                std::process::id(),
                unique()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("a.txt"), b"hello\nworld\n").unwrap();
            fs::write(root.join("src/b.txt"), b"needle here\n").unwrap();
            let before = snapshot(&root);
            Self { root, before }
        }

        fn assert_unchanged(&self) {
            assert_eq!(snapshot(&self.root), self.before);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn snapshot(root: &std::path::Path) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let key = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(key, fs::read(&path).unwrap());
                }
            }
        }
        files
    }

    #[test]
    fn list_definition_capability_and_valid_output() {
        let fixture = Fixture::new();
        let tool =
            WorkspaceListTool::new(&fixture.root).expect("workspace root");
        assert_eq!(tool.definition().name, "workspace.list");
        assert_eq!(tool.capability().as_str(), "workspace.read");
        let token = CancellationToken::new();
        let result = tool.execute(&json!({}), token.signal());
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("list failed: {result:?}");
        };
        assert_eq!(summary, "2 entries");
        assert_eq!(output["path"], ".");
        assert_eq!(output["entries"].as_array().unwrap().len(), 2);
        fixture.assert_unchanged();
    }

    #[test]
    fn read_valid_input_returns_identity_and_lines() {
        let fixture = Fixture::new();
        let tool =
            WorkspaceReadTool::new(&fixture.root).expect("workspace root");
        let token = CancellationToken::new();
        let result = tool.execute(&json!({ "path": "a.txt" }), token.signal());
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("read failed: {result:?}");
        };
        assert_eq!(output["path"], "a.txt");
        assert_eq!(output["content"], "hello\nworld");
        assert_eq!(output["totalLines"], 2);
        assert_eq!(output["truncated"], false);
        assert_eq!(summary, "2 lines");
        fixture.assert_unchanged();
    }

    #[test]
    fn read_tool_matches_workspace_read_outcomes() {
        let fixture = Fixture::new();
        let tool = ReadTool::new(&fixture.root).expect("workspace root");
        assert_eq!(tool.definition().name, "read");
        assert_eq!(tool.capability().as_str(), "workspace.read");
        let token = CancellationToken::new();
        // Omitted mode: the live default is an exact read.
        let result = tool.execute(&json!({ "path": "a.txt" }), token.signal());
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("read failed: {result:?}");
        };
        assert_eq!(output["path"], "a.txt");
        assert_eq!(output["content"], "hello\nworld");
        assert_eq!(output["totalLines"], 2);
        assert_eq!(summary, "2 lines");
        // The exact projection carries the complete-file identity and the
        // nullable revision field the live adapter leaves unset. `get` (not
        // indexing) so a MISSING field fails this assertion: indexing a
        // `Value` yields `Null` for an absent key, which would pass silently.
        let omitted = output.clone();
        assert_eq!(
            omitted.get("revision"),
            Some(&serde_json::Value::Null),
            "the revision field is present and null on this surface"
        );
        // Explicit exact mode is the same read.
        let explicit = tool.execute(
            &json!({ "path": "a.txt", "mode": "exact" }),
            token.signal(),
        );
        let ToolExecutionResult::Success { output: exact, .. } = explicit
        else {
            panic!("explicit exact read failed: {explicit:?}");
        };
        assert_eq!(exact, omitted, "the explicit mode changes nothing");
        // Legacy/unknown modes are refused before any file is opened.
        for mode in ["structural", "summary", "bogus"] {
            let rejected = tool.execute(
                &json!({ "path": "a.txt", "mode": mode }),
                token.signal(),
            );
            assert!(
                matches!(rejected, ToolExecutionResult::InvalidInput { .. }),
                "mode `{mode}` must be InvalidInput on the live tool: {rejected:?}"
            );
        }
        // The rejection precedes the read: an unreadable path with a rejected
        // mode still reports the mode error, not a filesystem outcome.
        let rejected = tool.execute(
            &json!({ "path": "missing.txt", "mode": "summary" }),
            token.signal(),
        );
        match rejected {
            ToolExecutionResult::InvalidInput { message } => {
                assert!(message.contains("exact"), "{message}");
            }
            other => panic!("mode must be rejected before opening: {other:?}"),
        }
        let rejected = tool.execute(&json!({}), token.signal());
        assert!(
            matches!(rejected, ToolExecutionResult::InvalidInput { .. }),
            "missing path must be rejected: {rejected:?}"
        );
        fixture.assert_unchanged();
    }

    #[test]
    fn workspace_read_keeps_the_legacy_mode_dispositions() {
        // The frozen `workspace.read` definition is what pinned replay
        // subjects still project; its advertised modes and its dispositions
        // must not move with the live tool's exact-only contract.
        let fixture = Fixture::new();
        let legacy =
            WorkspaceReadTool::new(&fixture.root).expect("workspace root");
        let definition = legacy.definition();
        assert_eq!(definition.name, "workspace.read");
        assert_eq!(
            definition.input_schema["properties"]["mode"]["enum"].to_string(),
            "[\"exact\",\"structural\",\"summary\"]"
        );
        assert!(definition.description.contains("structural"));
        fixture.assert_unchanged();
    }

    #[test]
    fn search_valid_input_returns_typed_matches() {
        let fixture = Fixture::new();
        let tool =
            WorkspaceSearchTool::new(&fixture.root).expect("workspace root");
        let token = CancellationToken::new();
        let result = tool.execute(
            &json!({ "query": "needle", "path": "." }),
            token.signal(),
        );
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("search failed: {result:?}");
        };
        assert_eq!(summary, "1 matches");
        assert_eq!(output["scannedFiles"], 2);
        assert_eq!(output["matches"][0]["path"], "src/b.txt");
        fixture.assert_unchanged();
    }

    #[test]
    fn invalid_inputs_are_rejected_without_workspace_effects() {
        let fixture = Fixture::new();
        let list = WorkspaceListTool::new(&fixture.root).unwrap();
        let read = WorkspaceReadTool::new(&fixture.root).unwrap();
        let search = WorkspaceSearchTool::new(&fixture.root).unwrap();
        let token = CancellationToken::new();
        assert!(matches!(
            list.execute(&json!([]), token.signal()),
            ToolExecutionResult::InvalidInput { .. }
        ));
        assert!(matches!(
            read.execute(&json!({}), token.signal()),
            ToolExecutionResult::InvalidInput { .. }
        ));
        assert!(matches!(
            read.execute(
                &json!({ "path": "a.txt", "startLine": 0 }),
                token.signal()
            ),
            ToolExecutionResult::InvalidInput { .. }
        ));
        assert!(matches!(
            search.execute(&json!({}), token.signal()),
            ToolExecutionResult::InvalidInput { .. }
        ));
        fixture.assert_unchanged();
    }

    #[test]
    fn cancelled_signals_are_observed_read_only() {
        let fixture = Fixture::new();
        let list = WorkspaceListTool::new(&fixture.root).unwrap();
        let read = WorkspaceReadTool::new(&fixture.root).unwrap();
        let search = WorkspaceSearchTool::new(&fixture.root).unwrap();
        let token = CancellationToken::new();
        token.cancel();
        assert!(matches!(
            list.execute(&json!({}), token.signal()),
            ToolExecutionResult::Cancelled { .. }
        ));
        assert!(matches!(
            read.execute(&json!({ "path": "a.txt" }), token.signal()),
            ToolExecutionResult::Cancelled { .. }
        ));
        assert!(matches!(
            search.execute(&json!({ "query": "needle" }), token.signal()),
            ToolExecutionResult::Cancelled { .. }
        ));
        fixture.assert_unchanged();
    }
    #[test]
    fn core_capability_ids_are_opaque_future_optional_module_data() {
        // A future optional-module identifier must enter the generic
        // CapabilityId + policy path without teaching Core any module
        // semantics. The adapter test intentionally uses the real
        // optional-module vocabulary: Core only validates and compares
        // the identifier.
        use siralos_core::tool::{
            CapabilityId, PermissionDecision, PermissionPolicy,
            PermissionRule, PolicyRule, evaluate_permission,
        };
        let id = CapabilityId::parse("godot.inspect").expect("opaque id");
        assert_eq!(id.as_str(), "godot.inspect");
        let policy = PermissionPolicy::from_rules([PolicyRule {
            capability: id.clone(),
            rule: PermissionRule::Allow,
        }]);
        assert_eq!(
            evaluate_permission(&id, &policy),
            PermissionDecision::Allow
        );
        let deny = PermissionPolicy::from_rules([PolicyRule {
            capability: id.clone(),
            rule: PermissionRule::Deny,
        }]);
        assert!(matches!(
            evaluate_permission(&id, &deny),
            PermissionDecision::Deny { .. }
        ));
    }

    /// A workspace with an allowed folder, a denied file inside it, a
    /// lookalike sibling folder, and protected configuration.
    struct PolicyFixture {
        root: std::path::PathBuf,
    }

    impl PolicyFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "siralos-tool-policy-{}-{}",
                std::process::id(),
                unique()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("allowed").join("sub")).unwrap();
            fs::create_dir_all(root.join("allowed2")).unwrap();
            fs::create_dir_all(root.join(".git")).unwrap();
            fs::write(
                root.join("allowed").join("note.txt"),
                b"needle in note\n",
            )
            .unwrap();
            fs::write(
                root.join("allowed").join("secret.txt"),
                b"needle in secret\n",
            )
            .unwrap();
            fs::write(
                root.join("allowed2").join("other.txt"),
                b"needle in other\n",
            )
            .unwrap();
            fs::write(root.join(".git").join("config"), b"needle in git\n")
                .unwrap();
            Self { root }
        }

        /// Root deny, one allowed folder, one denied file inside it.
        fn policy() -> ReadPolicy {
            let rule =
                |path: &str, scope: ReadRuleScope, rule: PermissionRule| {
                    ReadRule {
                        path: WorkspaceRelativePath::parse(path)
                            .expect("rule path"),
                        scope,
                        rule,
                    }
                };
            ReadPolicy::new(
                PermissionRule::Deny,
                [
                    rule(
                        "allowed",
                        ReadRuleScope::Folder,
                        PermissionRule::Allow,
                    ),
                    rule(
                        "allowed/secret.txt",
                        ReadRuleScope::File,
                        PermissionRule::Deny,
                    ),
                ],
            )
        }
    }

    impl Drop for PolicyFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Names in one successful list output.
    fn listed_names(result: ToolExecutionResult) -> Vec<String> {
        let ToolExecutionResult::Success { output, .. } = result else {
            panic!("list failed: {result:?}");
        };
        output["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name").to_owned())
            .collect()
    }

    /// Workspace-relative paths in one successful search output.
    fn searched_paths(result: ToolExecutionResult) -> Vec<String> {
        let ToolExecutionResult::Success { output, .. } = result else {
            panic!("search failed: {result:?}");
        };
        output["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .map(|hit| hit["path"].as_str().expect("path").to_owned())
            .collect()
    }

    #[test]
    fn the_read_policy_allows_denies_and_hides_the_denied_file() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let policy = PolicyFixture::policy();
        let read =
            ReadTool::with_read_policy(&fixture.root, policy.clone()).unwrap();
        // Allowed file: read succeeds through the live tool.
        let allowed = read
            .execute(&json!({ "path": "allowed/note.txt" }), token.signal());
        let ToolExecutionResult::Success { output, .. } = allowed else {
            panic!("allowed read failed: {allowed:?}");
        };
        assert_eq!(output["content"], "needle in note");
        // Explicitly denied file, lookalike sibling (root deny), and an
        // outside-root path are all denied without any effect.
        for path in ["allowed/secret.txt", "allowed2/other.txt", "../x"] {
            let denied =
                read.execute(&json!({ "path": path }), token.signal());
            assert!(
                matches!(denied, ToolExecutionResult::Denied { .. }),
                "{path} must be denied: {denied:?}"
            );
        }
        // The denied file is absent from the listing of its allowed folder.
        let list =
            WorkspaceListTool::with_read_policy(&fixture.root, policy.clone())
                .unwrap();
        let names = listed_names(
            list.execute(&json!({ "path": "allowed" }), token.signal()),
        );
        assert_eq!(names, vec!["note.txt".to_owned(), "sub".to_owned()]);
        // The denied file is absent from search results AND never scanned.
        let search =
            WorkspaceSearchTool::with_read_policy(&fixture.root, policy)
                .unwrap();
        let found = search.execute(
            &json!({ "query": "needle", "path": "allowed" }),
            token.signal(),
        );
        let ToolExecutionResult::Success { output, .. } = found else {
            panic!("search failed: {found:?}");
        };
        let paths: Vec<String> = output["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .map(|hit| hit["path"].as_str().expect("path").to_owned())
            .collect();
        assert_eq!(paths, vec!["allowed/note.txt".to_owned()]);
        assert_eq!(
            output["scannedFiles"], 1,
            "the denied file must never be read for content"
        );
    }

    #[test]
    fn a_file_created_after_the_policy_inherits_its_folder_rule() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        // The policy exists before the file does: inheritance is derived from
        // the target's components, not from a snapshot of the tree.
        let policy = PolicyFixture::policy();
        fs::write(
            fixture.root.join("allowed").join("sub").join("new.txt"),
            b"needle later\n",
        )
        .unwrap();
        let read =
            ReadTool::with_read_policy(&fixture.root, policy.clone()).unwrap();
        let ok = read.execute(
            &json!({ "path": "allowed/sub/new.txt" }),
            token.signal(),
        );
        assert!(
            matches!(ok, ToolExecutionResult::Success { .. }),
            "an inherited allow must cover a new file: {ok:?}"
        );
        let list =
            WorkspaceListTool::with_read_policy(&fixture.root, policy.clone())
                .unwrap();
        assert_eq!(
            listed_names(
                list.execute(
                    &json!({ "path": "allowed/sub" }),
                    token.signal()
                )
            ),
            vec!["new.txt".to_owned()]
        );
        let search =
            WorkspaceSearchTool::with_read_policy(&fixture.root, policy)
                .unwrap();
        assert_eq!(
            searched_paths(search.execute(
                &json!({ "query": "later", "path": "allowed" }),
                token.signal()
            )),
            vec!["allowed/sub/new.txt".to_owned()]
        );
    }

    #[test]
    fn the_read_policy_cannot_widen_protected_paths_or_containment() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        // Allow everything: the protected-path classifier and the containment
        // resolver are separate gates and must still refuse.
        let allow_everything =
            ReadPolicy::new(PermissionRule::Allow, Vec::new());
        let read = ReadTool::with_read_policy(&fixture.root, allow_everything)
            .unwrap();
        for path in [".git/config", "../x", "C:\\Windows\\win.ini"] {
            let denied =
                read.execute(&json!({ "path": path }), token.signal());
            assert!(
                matches!(denied, ToolExecutionResult::Denied { .. }),
                "{path} must stay denied: {denied:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_read_policy_denies_a_case_variant_on_windows() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let read =
            ReadTool::with_read_policy(&fixture.root, PolicyFixture::policy())
                .unwrap();
        let denied = read
            .execute(&json!({ "path": "ALLOWED/secret.txt" }), token.signal());
        assert!(
            matches!(denied, ToolExecutionResult::Denied { .. }),
            "a case variant must not reach the denied file: {denied:?}"
        );
    }

    /// The scoped (handle-bound) read adapter over one fixture workspace.
    #[cfg(windows)]
    fn scoped(root: &std::path::Path, policy: ReadPolicy) -> ScopedReadTool {
        ScopedReadTool::new(root, policy).expect("workspace handle")
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_read_matches_the_pathname_read() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let ordinary =
            ReadTool::with_read_policy(&fixture.root, ReadPolicy::allow_all())
                .unwrap();
        let by_handle = scoped(&fixture.root, ReadPolicy::allow_all());
        let request = json!({ "path": "allowed/note.txt" });
        let by_name = ordinary.execute(&request, token.signal());
        let handle_result = by_handle.execute(&request, token.signal());
        let ToolExecutionResult::Success { output, .. } = &handle_result
        else {
            panic!("handle-bound read failed: {handle_result:?}");
        };
        // The complete-file identity is taken over the bytes read from the
        // authorized handle.
        let expected = siralos_core::identity::sha256_hex(b"needle in note\n");
        assert_eq!(output["sha256"], expected.as_str());
        assert_eq!(
            handle_result, by_name,
            "both read routes must project identically"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_read_refuses_denied_and_protected_targets() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let denied = scoped(&fixture.root, PolicyFixture::policy());
        let result = denied
            .execute(&json!({ "path": "allowed/secret.txt" }), token.signal());
        assert!(
            matches!(result, ToolExecutionResult::Denied { .. }),
            "the policy denial must precede the walk: {result:?}"
        );
        let protected = scoped(&fixture.root, ReadPolicy::allow_all());
        let result = protected
            .execute(&json!({ "path": ".git/config" }), token.signal());
        assert!(
            matches!(result, ToolExecutionResult::Denied { .. }),
            "the protected-path refusal must precede the walk: {result:?}"
        );
    }

    /// Create a directory junction without requiring Developer Mode.
    #[cfg(windows)]
    fn make_junction(
        link: &std::path::Path,
        target: &std::path::Path,
    ) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    #[cfg(windows)]
    fn scratch_dir(label: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "siralos-handle-{label}-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_read_refuses_a_redirected_parent() {
        let fixture = PolicyFixture::new();
        let outside = scratch_dir("outside-parent");
        fs::write(outside.join("note.txt"), b"outside content\n").unwrap();
        let token = CancellationToken::new();
        // The trusted root handle is acquired FIRST, and a normal read is
        // proven through it before anything changes.
        let tool = scoped(&fixture.root, ReadPolicy::allow_all());
        let baseline = tool
            .execute(&json!({ "path": "allowed/note.txt" }), token.signal());
        assert!(
            matches!(baseline, ToolExecutionResult::Success { .. }),
            "baseline read before the redirect: {baseline:?}"
        );
        // Change the parent between requests: the folder is replaced by a
        // junction to a directory outside the workspace. A missing junction is
        // a setup failure, not a pass.
        fs::remove_dir_all(fixture.root.join("allowed")).unwrap();
        let junction = make_junction(&fixture.root.join("allowed"), &outside);
        if !junction {
            let _ = fs::remove_dir_all(&outside);
        }
        assert!(
            junction,
            "SETUP FAILURE: could not create the parent junction fixture"
        );
        eprintln!(
            "fixture: directory junction replaced the parent between requests"
        );
        let result = tool
            .execute(&json!({ "path": "allowed/note.txt" }), token.signal());
        let _ = fs::remove_dir_all(&outside);
        assert!(
            matches!(result, ToolExecutionResult::Denied { .. }),
            "a redirected parent must refuse, not read outside: {result:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_held_parent_handle_prevents_directory_replacement() {
        use cap_fs_ext::DirExt;

        let fixture = PolicyFixture::new();
        // Hold the parent exactly as the scoped read does: from the trusted
        // root handle, one no-follow component open.
        let root = cap_std::fs::Dir::open_ambient_dir(
            &fixture.root,
            cap_std::ambient_authority(),
        )
        .expect("trusted root handle");
        let held =
            root.open_dir_nofollow("allowed").expect("held parent handle");
        let moved = fixture.root.join("allowed-moved");
        let blocked = fs::rename(fixture.root.join("allowed"), &moved);
        drop(held);
        assert!(
            blocked.is_err(),
            "the platform allowed renaming a directory that is held open: {blocked:?}"
        );
        eprintln!(
            "fixture: rename refused while the parent handle was held ({blocked:?})"
        );
        // The same rename succeeds once the handle is dropped, so the refusal
        // above is the held handle's doing and not a broken fixture.
        let allowed = fs::rename(fixture.root.join("allowed"), &moved);
        assert!(
            allowed.is_ok(),
            "the rename must succeed after the handle is dropped: {allowed:?}"
        );
        assert!(
            moved.join("note.txt").exists(),
            "the moved parent keeps its contents"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a Windows host where creating a file symlink is permitted; run with --ignored"]
    fn the_handle_bound_read_refuses_a_redirected_leaf() {
        let fixture = PolicyFixture::new();
        let outside = scratch_dir("outside-leaf");
        let target = outside.join("secret.txt");
        fs::write(&target, b"outside secret\n").unwrap();
        let link = fixture.root.join("link.txt");
        // The claim under test is a FILE link, so a directory junction is not
        // an acceptable substitute, and a missing symlink is a setup failure.
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &link)
        {
            let _ = fs::remove_dir_all(&outside);
            panic!(
                "SETUP FAILURE: this host cannot create a file symlink, so the \
                 leaf-redirect fixture cannot run: {error:?}"
            );
        }
        eprintln!("fixture: file symlink created for the redirected leaf");
        let token = CancellationToken::new();
        let tool = scoped(&fixture.root, ReadPolicy::allow_all());
        let result =
            tool.execute(&json!({ "path": "link.txt" }), token.signal());
        let _ = fs::remove_dir_all(&outside);
        // A leaf reparse is refused at the open: Windows reports the refusal
        // through a different error than the parent case, so the guarantee
        // asserted here is that nothing is read through the link.
        assert!(
            !matches!(result, ToolExecutionResult::Success { .. }),
            "a redirected leaf must never yield content: {result:?}"
        );
    }

    /// A Windows-only read-revocation proof between completed turns.
    ///
    /// The test builds an application over one workspace, drives a successful
    /// handle-bound read, ends that idle session together with its registry,
    /// and then rebuilds with a file-level deny rule and only known-safe
    /// projection guidance. The provider requests are the evidence: the old
    /// file and file-derived segment markers must not survive the cutover,
    /// the revoked read must be a file-policy denial (the capability stays
    /// allowed), and the sibling marker must still reach the provider.
    #[cfg(windows)]
    mod read_revocation {
        use std::cell::{Cell, RefCell};
        use std::fs;
        use std::path::Path;

        use serde_json::json;
        use siralos_core::projection::ProjectionService;
        use siralos_core::projection::segments::{SegmentInput, Stability};
        use siralos_core::provider::{
            CancellationSignal, ConversationItem, ModelEvent, ModelProvider,
            ModelRequest, ProviderEvent, ToolCallInput, ToolExecutionResult,
        };
        use siralos_core::tool::permission::{
            PermissionDecision, PermissionPolicy, PermissionRule, PolicyRule,
            ReadPolicy, ReadRule, ReadRuleScope, evaluate_permission,
        };
        use siralos_core::tool::session::{
            ApplicationProjectionConfig, SiralosApplication,
        };
        use siralos_core::tool::{
            CapabilityId, Tool, ToolLoopEvent, ToolRegistry,
        };
        use siralos_core::workspace::path::WorkspaceRelativePath;

        use super::PolicyFixture;
        use crate::tool::workspace_tools::ScopedReadTool;

        const FILE_MARKER: &str = "needle in secret";
        const SIBLING_MARKER: &str = "needle in note";
        const SEGMENT_MARKER: &str = "REVOKED-SEGMENT-MARKER";
        const SAFE_GUIDANCE: &str = "SAFE-GUIDANCE-MARKER";
        const REVOKED_PATH: &str = "allowed/secret.txt";
        const SIBLING_PATH: &str = "allowed/note.txt";

        fn safe_segment() -> SegmentInput {
            SegmentInput {
                id: "safe-guidance".to_owned(),
                stability: Stability::Stable,
                title: "Known-safe guidance".to_owned(),
                content: format!(
                    "{SAFE_GUIDANCE}: keep the conversation fresh."
                ),
            }
        }

        fn file_segment(root: &Path) -> SegmentInput {
            let revoked = fs::read_to_string(root.join(REVOKED_PATH))
                .expect("revoked file for projection");
            SegmentInput {
                id: "revoked-file-context".to_owned(),
                stability: Stability::Stable,
                title: "Revoked file context".to_owned(),
                content: format!(
                    "Synthetic file-derived context ({SEGMENT_MARKER}):\n{revoked}"
                ),
            }
        }

        fn old_projection(root: &Path) -> ApplicationProjectionConfig {
            ApplicationProjectionConfig {
                segments: vec![safe_segment(), file_segment(root)],
                ..ApplicationProjectionConfig::default()
            }
        }

        fn new_projection() -> ApplicationProjectionConfig {
            ApplicationProjectionConfig {
                segments: vec![safe_segment()],
                ..ApplicationProjectionConfig::default()
            }
        }

        fn allow_workspace_read() -> PermissionPolicy {
            PermissionPolicy::from_rules([PolicyRule {
                capability: CapabilityId::parse("workspace.read")
                    .expect("workspace.read capability"),
                rule: PermissionRule::Allow,
            }])
        }

        fn revoke_one_file() -> ReadPolicy {
            ReadPolicy::new(
                PermissionRule::Allow,
                [ReadRule {
                    path: WorkspaceRelativePath::parse(REVOKED_PATH)
                        .expect("revoked path"),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Deny,
                }],
            )
        }

        struct CaptureProvider {
            turns: Vec<Vec<ProviderEvent>>,
            next: Cell<usize>,
            requests: RefCell<Vec<ModelRequest>>,
        }

        impl CaptureProvider {
            fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
                Self {
                    turns,
                    next: Cell::new(0),
                    requests: RefCell::new(Vec::new()),
                }
            }

            fn requests(&self) -> Vec<ModelRequest> {
                self.requests.borrow().clone()
            }
        }

        impl ModelProvider for CaptureProvider {
            type Stream<'a>
                = std::vec::IntoIter<ProviderEvent>
            where
                Self: 'a;

            fn id(&self) -> &str {
                "read-revocation-script"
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
            ProviderEvent::Event(ModelEvent::TextDelta {
                text: value.to_owned(),
            })
        }

        fn read_call(call_id: &str, path: &str) -> ProviderEvent {
            ProviderEvent::Event(ModelEvent::ToolCall {
                call_id: call_id.to_owned(),
                tool_name: "read".to_owned(),
                input: ToolCallInput::from_value(json!({ "path": path })),
            })
        }

        fn drive<P: ModelProvider>(
            app: &mut SiralosApplication<'_, P>,
        ) -> ToolLoopEvent {
            let mut terminal = None;
            while let Some(event) = app.poll_event() {
                terminal = Some(event);
            }
            terminal.expect("a response must emit at least one event")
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

        #[test]
        fn read_revocation_between_completed_turns_drops_old_context() {
            let fixture = PolicyFixture::new();

            let (old_requests, old_result) = {
                let tool = ScopedReadTool::new(
                    &fixture.root,
                    ReadPolicy::allow_all(),
                )
                .expect("scoped read");
                let registry =
                    ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                        .expect("read registry");
                let provider = CaptureProvider::new(vec![
                    vec![read_call("old-read", REVOKED_PATH), completed()],
                    vec![text("done"), completed()],
                ]);
                let mut app = SiralosApplication::new(
                    &provider,
                    &registry,
                    allow_workspace_read(),
                    None,
                    None,
                )
                .with_projection(
                    ProjectionService::new(),
                    old_projection(&fixture.root),
                );
                app.send_prompt("read the first file".to_owned())
                    .expect("prompt");
                let terminal = drive(&mut app);
                assert!(
                    matches!(terminal, ToolLoopEvent::ResponseCompleted),
                    "the pre-cutover turn must complete: {terminal:?}"
                );
                (
                    provider.requests(),
                    result_in_history(app.history(), "old-read").clone(),
                )
            };

            let old_system =
                old_requests[0].system.as_deref().expect("old system text");
            assert!(old_system.contains(SAFE_GUIDANCE));
            assert!(old_system.contains(SEGMENT_MARKER));
            assert!(old_system.contains(FILE_MARKER));
            let ToolExecutionResult::Success { output, .. } = &old_result
            else {
                panic!("the pre-cutover read must succeed: {old_result:?}");
            };
            assert!(
                output["content"]
                    .as_str()
                    .expect("content")
                    .contains(FILE_MARKER)
            );
            assert!(
                old_requests.len() >= 2,
                "the pre-cutover turn needs a follow-up request"
            );
            let old_projected =
                result_in_history(&old_requests[1].messages, "old-read");
            let ToolExecutionResult::Success { output, .. } = old_projected
            else {
                panic!(
                    "the pre-cutover follow-up result must succeed: {old_projected:?}"
                );
            };
            assert!(
                output["content"]
                    .as_str()
                    .expect("content")
                    .contains(FILE_MARKER),
                "the follow-up request must carry the result marker"
            );

            let (new_requests, new_revoked, new_sibling) = {
                assert!(matches!(
                    evaluate_permission(
                        &CapabilityId::parse("workspace.read")
                            .expect("capability"),
                        &allow_workspace_read()
                    ),
                    PermissionDecision::Allow
                ));
                let tool =
                    ScopedReadTool::new(&fixture.root, revoke_one_file())
                        .expect("scoped read");
                let registry =
                    ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
                        .expect("read registry");
                let provider = CaptureProvider::new(vec![
                    vec![
                        read_call("new-revoked", REVOKED_PATH),
                        read_call("new-sibling", SIBLING_PATH),
                        completed(),
                    ],
                    vec![text("done"), completed()],
                ]);
                let mut app = SiralosApplication::new(
                    &provider,
                    &registry,
                    allow_workspace_read(),
                    None,
                    None,
                )
                .with_projection(ProjectionService::new(), new_projection());
                app.send_prompt("check both files".to_owned())
                    .expect("prompt");
                let terminal = drive(&mut app);
                assert!(
                    matches!(terminal, ToolLoopEvent::ResponseCompleted),
                    "the post-cutover turn must complete: {terminal:?}"
                );
                (
                    provider.requests(),
                    result_in_history(app.history(), "new-revoked").clone(),
                    result_in_history(app.history(), "new-sibling").clone(),
                )
            };

            assert!(
                new_requests.len() >= 2,
                "the post-cutover turn needs a follow-up request"
            );
            let new_system =
                new_requests[0].system.as_deref().expect("new system text");
            assert!(new_system.contains(SAFE_GUIDANCE));
            for request in &new_requests {
                let messages = format!("{:?}", request.messages);
                assert!(!messages.contains("old-read"), "old call leaked");
                assert!(
                    !messages.contains(FILE_MARKER),
                    "revoked file marker leaked"
                );
                assert!(
                    !messages.contains(SEGMENT_MARKER),
                    "revoked segment marker leaked"
                );
                if let Some(system) = &request.system {
                    assert!(!system.contains(FILE_MARKER));
                    assert!(!system.contains(SEGMENT_MARKER));
                }
            }
            let new_projected =
                result_in_history(&new_requests[1].messages, "new-sibling");
            let ToolExecutionResult::Success { output, .. } = new_projected
            else {
                panic!(
                    "the post-cutover sibling follow-up result must succeed: {new_projected:?}"
                );
            };
            assert!(
                output["content"]
                    .as_str()
                    .expect("content")
                    .contains(SIBLING_MARKER),
                "the sibling marker must reach the provider"
            );
            let ToolExecutionResult::Denied { message } = &new_revoked else {
                panic!("the revoked read must be denied: {new_revoked:?}");
            };
            assert!(
                message.contains("Host read policy"),
                "the denial must come from the file rule: {message}"
            );
            let ToolExecutionResult::Success { output, .. } = &new_sibling
            else {
                panic!("the sibling read must succeed: {new_sibling:?}");
            };
            assert!(
                output["content"]
                    .as_str()
                    .expect("content")
                    .contains(SIBLING_MARKER)
            );
        }
    }

    /// The scoped (handle-bound) listing adapter over one fixture workspace.
    #[cfg(windows)]
    fn scoped_list(
        root: &std::path::Path,
        policy: ReadPolicy,
    ) -> ScopedListTool {
        ScopedListTool::new(root, policy).expect("workspace handle")
    }

    /// Names from one successful listing.
    #[cfg(windows)]
    fn scoped_listed_names(result: ToolExecutionResult) -> Vec<String> {
        let ToolExecutionResult::Success { output, .. } = result else {
            panic!("listing failed: {result:?}");
        };
        output["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name").to_owned())
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_list_matches_the_pathname_list() {
        // Entries come from `GetFileInformationByHandleEx` on the directory
        // handle the walk opened (`FileIdBothDirectoryRestartInfo` for the
        // first call of each scan), not from a reconstructed pathname.
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let by_name = WorkspaceListTool::with_read_policy(
            &fixture.root,
            ReadPolicy::allow_all(),
        )
        .unwrap()
        .execute(&json!({ "path": "allowed" }), token.signal());
        let by_handle = scoped_list(&fixture.root, ReadPolicy::allow_all())
            .execute(&json!({ "path": "allowed" }), token.signal());
        assert_eq!(
            by_handle, by_name,
            "both listing routes must project identically"
        );
        assert_eq!(
            scoped_listed_names(by_handle),
            vec![
                "note.txt".to_owned(),
                "secret.txt".to_owned(),
                "sub".to_owned()
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_list_omits_denied_children() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let tool = scoped_list(&fixture.root, PolicyFixture::policy());
        let names = scoped_listed_names(
            tool.execute(&json!({ "path": "allowed" }), token.signal()),
        );
        assert_eq!(names, vec!["note.txt".to_owned(), "sub".to_owned()]);
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_list_omits_protected_entries() {
        let fixture = PolicyFixture::new();
        let token = CancellationToken::new();
        let tool = scoped_list(&fixture.root, ReadPolicy::allow_all());
        let names = scoped_listed_names(
            tool.execute(&json!({ "path": "." }), token.signal()),
        );
        assert!(names.contains(&"allowed".to_owned()), "{names:?}");
        assert!(
            !names.contains(&".git".to_owned()),
            "protected configuration must stay out of the listing: {names:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_list_starts_each_scan_at_the_first_entry() {
        use crate::workspace::handle_dir;

        // Windows resumes enumeration on the same handle across calls, so two
        // sequential scans of ONE held handle must both begin at the first
        // entry. Two tool calls would open two handles and prove nothing.
        let fixture = PolicyFixture::new();
        let dir = cap_std::fs::Dir::open_ambient_dir(
            fixture.root.join("allowed"),
            cap_std::ambient_authority(),
        )
        .expect("held directory handle");
        let first = handle_dir::entries(&dir, 10).expect("first scan");
        let second = handle_dir::entries(&dir, 10).expect("second scan");
        // The kernel's entry order is not part of the guarantee, so each scan's
        // names are sorted before they are compared with the expected list and
        // with each other.
        let names =
            |scan: &(Vec<crate::workspace::handle_dir::HandleEntry>, bool)| {
                let mut names: Vec<String> =
                    scan.0.iter().map(|entry| entry.name.clone()).collect();
                names.sort();
                names
            };
        assert!(!first.0.is_empty(), "the fixture must list entries");
        assert_eq!(
            names(&first),
            names(&second),
            "a sequential scan of a held handle must restart at the first entry"
        );
        assert_eq!(
            names(&first),
            vec![
                "note.txt".to_owned(),
                "secret.txt".to_owned(),
                "sub".to_owned()
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_list_refuses_a_redirected_directory() {
        let fixture = PolicyFixture::new();
        let outside = scratch_dir("outside-list");
        fs::write(outside.join("leak.txt"), b"outside content\n").unwrap();
        let token = CancellationToken::new();
        let tool = scoped_list(&fixture.root, ReadPolicy::allow_all());
        let baseline =
            tool.execute(&json!({ "path": "allowed" }), token.signal());
        assert!(
            matches!(baseline, ToolExecutionResult::Success { .. }),
            "baseline listing before the redirect: {baseline:?}"
        );
        fs::remove_dir_all(fixture.root.join("allowed")).unwrap();
        let junction = make_junction(&fixture.root.join("allowed"), &outside);
        if !junction {
            let _ = fs::remove_dir_all(&outside);
        }
        assert!(
            junction,
            "SETUP FAILURE: could not create the directory junction fixture"
        );
        eprintln!(
            "fixture: directory junction replaced the listed directory between requests"
        );
        let result =
            tool.execute(&json!({ "path": "allowed" }), token.signal());
        let _ = fs::remove_dir_all(&outside);
        assert!(
            matches!(result, ToolExecutionResult::Denied { .. }),
            "a redirected directory must refuse, not list outside: {result:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_enumeration_grows_its_buffer_on_more_data() {
        use crate::workspace::handle_dir;

        let root = scratch_dir("enumeration-retry");
        // A long name makes the single record larger than the first buffer, so
        // the call must report ERROR_MORE_DATA instead of returning a partial
        // listing. The buffer is still above the API's minimum length, which is
        // a different rejection.
        let long_name = format!("{}.txt", "n".repeat(120));
        fs::write(root.join(&long_name), b"payload").unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(
            &root,
            cap_std::ambient_authority(),
        )
        .expect("directory handle");
        let (entries, _) = handle_dir::entries_with_limits(
            &dir,
            10,
            200,
            handle_dir::DEFAULT_MAX_BUFFER_BYTES,
        )
        .expect("the buffer must grow and the scan must finish");
        let names: Vec<&str> =
            entries.iter().map(|entry| entry.name.as_str()).collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(names, vec![long_name.as_str()]);
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_enumeration_refuses_when_the_ceiling_is_reached() {
        use crate::workspace::handle_dir;

        let root = scratch_dir("enumeration-ceiling");
        // Same long-named record as the growth test, but with a ceiling equal
        // to the first buffer: Windows asks for more space and the scan refuses
        // instead of growing past its bound.
        let long_name = format!("{}.txt", "n".repeat(120));
        fs::write(root.join(&long_name), b"payload").unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(
            &root,
            cap_std::ambient_authority(),
        )
        .expect("directory handle");
        let error = handle_dir::entries_with_limits(&dir, 10, 200, 200)
            .expect_err("the ceiling must refuse growth");
        let _ = fs::remove_dir_all(&root);
        assert!(
            error.to_string().contains("exceeded its buffer bound"),
            "{error}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_enumeration_validates_the_initial_buffer_first() {
        use crate::workspace::handle_dir;

        let fixture = PolicyFixture::new();
        let dir = cap_std::fs::Dir::open_ambient_dir(
            fixture.root.join("allowed"),
            cap_std::ambient_authority(),
        )
        .expect("directory handle");
        // Below the API minimum, and above the ceiling: both refuse before any
        // allocation or kernel call.
        let too_small = handle_dir::entries_with_limits(&dir, 10, 8, 4096)
            .expect_err("below the minimum");
        assert!(
            too_small.to_string().contains("below the minimum"),
            "{too_small}"
        );
        let over_ceiling =
            handle_dir::entries_with_limits(&dir, 10, 4096, 1024)
                .expect_err("above the ceiling");
        assert!(
            over_ceiling.to_string().contains("exceeds its ceiling"),
            "{over_ceiling}"
        );
        // Both limits must be multiples of eight before anything is allocated.
        let unaligned_initial =
            handle_dir::entries_with_limits(&dir, 10, 1023, 4096)
                .expect_err("unaligned initial buffer");
        assert!(
            unaligned_initial.to_string().contains("multiples of eight"),
            "{unaligned_initial}"
        );
        let unaligned_ceiling =
            handle_dir::entries_with_limits(&dir, 10, 4096, 4095)
                .expect_err("unaligned ceiling");
        assert!(
            unaligned_ceiling.to_string().contains("multiples of eight"),
            "{unaligned_ceiling}"
        );
    }

    #[test]
    fn a_cancelled_signal_after_enumeration_reports_cancelled() {
        // The success arm checks the signal after enumeration and before the
        // result is projected, so a listing that completed is not reported as
        // success once the frontend cancelled.
        let token = CancellationToken::new();
        token.cancel();
        let outcome = crate::workspace::ListOutcome::Success {
            path: ".".to_owned(),
            entries: Vec::new(),
            truncated: false,
        };
        match super::map_list_outcome(outcome, token.signal()) {
            ToolExecutionResult::Cancelled { message } => {
                assert_eq!(message, "Listing was cancelled.");
            }
            other => {
                panic!(
                    "a cancelled listing must report cancellation: {other:?}"
                );
            }
        }
    }

    /// The scoped (handle-bound) search adapter over one fixture workspace.
    #[cfg(windows)]
    fn scoped_search(
        root: &std::path::Path,
        policy: ReadPolicy,
    ) -> ScopedSearchTool {
        ScopedSearchTool::new(root, policy).expect("workspace handle")
    }

    /// Match paths from one successful search.
    #[cfg(windows)]
    fn scoped_match_paths(result: &ToolExecutionResult) -> Vec<String> {
        let ToolExecutionResult::Success { output, .. } = result else {
            panic!("search failed: {result:?}");
        };
        output["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .map(|hit| hit["path"].as_str().expect("path").to_owned())
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_search_matches_the_pathname_search() {
        let fixture = PolicyFixture::new();
        fs::write(
            fixture.root.join("allowed").join("other.txt"),
            b"needle other\n",
        )
        .unwrap();
        fs::write(
            fixture.root.join("allowed").join("sub").join("deep.txt"),
            b"needle deep\n",
        )
        .unwrap();
        let token = CancellationToken::new();
        let request = json!({ "query": "needle", "path": "allowed" });
        let by_name = WorkspaceSearchTool::with_read_policy(
            &fixture.root,
            ReadPolicy::allow_all(),
        )
        .unwrap()
        .execute(&request, token.signal());
        let by_handle = scoped_search(&fixture.root, ReadPolicy::allow_all())
            .execute(&request, token.signal());
        assert_eq!(
            by_handle, by_name,
            "both search routes must produce the same result"
        );
        let paths = scoped_match_paths(&by_handle);
        assert!(
            paths.len() >= 3,
            "the fixture must exercise several matches: {paths:?}"
        );
        assert!(paths.contains(&"allowed/note.txt".to_owned()), "{paths:?}");
        assert!(
            paths.contains(&"allowed/sub/deep.txt".to_owned()),
            "{paths:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_search_omits_denied_files_and_subtrees() {
        let fixture = PolicyFixture::new();
        fs::write(
            fixture.root.join("allowed").join("sub").join("deep.txt"),
            b"needle deep\n",
        )
        .unwrap();
        // Root deny, `allowed` allowed, one denied file and one denied subtree
        // inside it, each holding matching text.
        let rule = |path: &str, scope: ReadRuleScope, rule: PermissionRule| {
            ReadRule {
                path: WorkspaceRelativePath::parse(path).expect("rule path"),
                scope,
                rule,
            }
        };
        let policy = ReadPolicy::new(
            PermissionRule::Deny,
            [
                rule("allowed", ReadRuleScope::Folder, PermissionRule::Allow),
                rule(
                    "allowed/secret.txt",
                    ReadRuleScope::File,
                    PermissionRule::Deny,
                ),
                rule(
                    "allowed/sub",
                    ReadRuleScope::Folder,
                    PermissionRule::Deny,
                ),
            ],
        );
        let token = CancellationToken::new();
        let request = json!({ "query": "needle", "path": "allowed" });
        let result = scoped_search(&fixture.root, policy.clone())
            .execute(&request, token.signal());
        let ToolExecutionResult::Success { output, .. } = &result else {
            panic!("search failed: {result:?}");
        };
        assert_eq!(
            output["scannedFiles"],
            serde_json::json!(1),
            "only the allowed file may be scanned: {output:?}"
        );
        assert_eq!(
            scoped_match_paths(&result),
            vec!["allowed/note.txt".to_owned()],
            "denied file and denied subtree must contribute no matches"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_handle_bound_search_ignores_a_redirected_subtree() {
        let fixture = PolicyFixture::new();
        let outside = scratch_dir("outside-search");
        fs::write(outside.join("leak.txt"), b"needle outside\n").unwrap();
        let token = CancellationToken::new();
        let tool = scoped_search(&fixture.root, ReadPolicy::allow_all());
        let request = json!({ "query": "needle", "path": "allowed" });
        let baseline = tool.execute(&request, token.signal());
        assert!(
            matches!(baseline, ToolExecutionResult::Success { .. }),
            "baseline search: {baseline:?}"
        );
        // Replace the (empty) subdirectory with a junction to an outside
        // directory that holds matching text.
        fs::remove_dir(fixture.root.join("allowed").join("sub")).unwrap();
        let junction =
            make_junction(&fixture.root.join("allowed").join("sub"), &outside);
        if !junction {
            let _ = fs::remove_dir_all(&outside);
        }
        assert!(
            junction,
            "SETUP FAILURE: could not create the search junction fixture"
        );
        eprintln!("fixture: junction replaced the searched subtree");
        let redirected = tool.execute(&request, token.signal());
        let _ = fs::remove_dir_all(&outside);
        let paths = scoped_match_paths(&redirected);
        assert!(
            !paths.iter().any(|path| path.starts_with("allowed/sub")),
            "a redirected subtree must contribute no matches: {paths:?}"
        );
        assert!(
            paths.contains(&"allowed/note.txt".to_owned()),
            "the rest of the tree must still be searched: {paths:?}"
        );
    }
}
