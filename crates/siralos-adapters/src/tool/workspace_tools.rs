//! `list` / `read` / `search` Tool
//! adapters over the R4 workspace primitives.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::{CapabilityId, Tool};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;

use crate::workspace::access::WorkspaceAccess;
use crate::workspace::list::{
    EntryKind, ListOutcome, list_directory_with_access,
};
use crate::workspace::read::{
    ReadInputError, ReadOutcome, parse_read_input, read_file_with_access,
};
use crate::workspace::root::{WorkspaceRootError, resolve_workspace_root};
use crate::workspace::search::{
    SearchOutcome, parse_search_input, search_with_cancellation_and_access,
};

const WORKSPACE_READ_CAPABILITY: &str = "workspace.read";

fn workspace_read_capability() -> CapabilityId {
    CapabilityId::parse(WORKSPACE_READ_CAPABILITY)
        .expect("workspace.read is a valid capability id")
}

fn workspace_root(root: &Path) -> Result<PathBuf, WorkspaceRootError> {
    resolve_workspace_root(root)
}

/// The `list` Tool adapter.
pub struct WorkspaceListTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    access: WorkspaceAccess,
}

impl WorkspaceListTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "list".to_owned(),
                description:
                    "List one directory within the approved workspace, or an accessible host directory in full-access mode."
                        .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Directory path relative to the workspace root, or an absolute host path in full-access mode. Defaults to the workspace root."
                        }
                    },
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            access: WorkspaceAccess::new(),
        })
    }

    /// Share the session workspace whitelist with this tool.
    #[must_use]
    pub fn with_access(mut self, access: WorkspaceAccess) -> Self {
        self.access = access;
        self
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
        if !self.access.allows_read(&requested) {
            return ToolExecutionResult::Denied {
                message: "Path is not in the read whitelist.".to_owned(),
            };
        }
        map_list_outcome(
            list_directory_with_access(
                &self.root,
                &requested,
                &WORKSPACE_LIMITS,
                &self.access,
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

/// The default `read` Tool: the bounded workspace read surface projected
/// under its short name. It shares the bounded backend and the exact-read
/// path with `workspace.read`; the projected definition differs (this one is
/// exact-only) and so does its handling of the unsupported modes.
pub struct ReadTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    access: WorkspaceAccess,
}

impl ReadTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "read".to_owned(),
                description: "Read text from one workspace file, or an accessible host file in full-access mode. Returns the requested line range and content. Read a file before proposing edits."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File path relative to the workspace root, or an absolute host path in full-access mode."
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
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            capability: workspace_read_capability(),
            root: workspace_root(root)?,
            access: WorkspaceAccess::new(),
        })
    }

    /// Share the session workspace whitelist with this tool.
    #[must_use]
    pub fn with_access(mut self, access: WorkspaceAccess) -> Self {
        self.access = access;
        self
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
        if input.get("mode").is_some() {
            return ToolExecutionResult::InvalidInput {
                message: "read does not accept a mode; it always returns exact text."
                    .to_owned(),
            };
        }
        execute_read(&self.root, input, cancellation, &self.access)
    }
}

/// Shared bounded-read execution behind `workspace.read` and `read`.
fn execute_read(
    root: &Path,
    input: &Value,
    cancellation: CancellationSignal<'_>,
    access: &WorkspaceAccess,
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
    if !access.allows_read(&parsed.path) {
        return ToolExecutionResult::Denied {
            message: "Path is not in the read whitelist.".to_owned(),
        };
    }
    map_read_outcome(read_file_with_access(
        root,
        &parsed,
        &WORKSPACE_LIMITS,
        cancellation.is_cancelled(),
        access,
    ))
}

/// Project one [`ReadOutcome`] onto the tool result surface.
///
/// The read adapter and the tool boundary share one outcome mapping, so the
/// JSON shape, summaries, and refusal mapping cannot drift apart.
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
        ReadOutcome::Success {
            path,
            content,
            start_line,
            end_line,
            total_lines,
            truncated,
            ..
        } => {
            let lines = end_line - start_line + 1;
            ToolExecutionResult::Success {
                output: json!({
                    "path": path,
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

/// The `search` Tool adapter.
pub struct WorkspaceSearchTool {
    definition: ToolDefinition,
    capability: CapabilityId,
    root: PathBuf,
    access: WorkspaceAccess,
}

impl WorkspaceSearchTool {
    /// Construct the adapter over a canonicalized workspace root.
    pub fn new(root: &Path) -> Result<Self, WorkspaceRootError> {
        Ok(Self {
            definition: ToolDefinition {
                name: "search".to_owned(),
                description: "Search text files recursively within a bounded workspace directory, or an accessible host directory in full-access mode."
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
                            "description": "Directory path relative to the workspace root, or an absolute host path in full-access mode. Defaults to the workspace root."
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
            access: WorkspaceAccess::new(),
        })
    }

    /// Share the session workspace whitelist with this tool.
    #[must_use]
    pub fn with_access(mut self, access: WorkspaceAccess) -> Self {
        self.access = access;
        self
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
        if !self.access.allows_read(&parsed.path) {
            return ToolExecutionResult::Denied {
                message: "Path is not in the read whitelist.".to_owned(),
            };
        }
        map_search_outcome(
            search_with_cancellation_and_access(
                &self.root,
                &parsed,
                &WORKSPACE_LIMITS,
                cancellation,
                &self.access,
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
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use serde_json::json;
    use siralos_core::provider::{CancellationToken, ToolExecutionResult};
    use siralos_core::tool::Tool;

    use super::{ReadTool, WorkspaceListTool, WorkspaceSearchTool};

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
        assert_eq!(tool.definition().name, "list");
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
    fn read_tool_returns_exact_text_and_line_range() {
        let fixture = Fixture::new();
        let tool = ReadTool::new(&fixture.root).expect("workspace root");
        assert_eq!(tool.definition().name, "read");
        assert_eq!(tool.capability().as_str(), "workspace.read");
        let schema = tool.definition().input_schema;
        assert!(schema["properties"].get("mode").is_none());
        let token = CancellationToken::new();
        let result = tool.execute(&json!({ "path": "a.txt" }), token.signal());
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("read failed: {result:?}");
        };
        assert_eq!(output["path"], "a.txt");
        assert_eq!(output["content"], "hello\nworld");
        assert_eq!(output["totalLines"], 2);
        assert_eq!(summary, "2 lines");
        assert!(output.get("sha256").is_none());
        assert!(output.get("revision").is_none());
        for mode in ["exact", "structural", "summary", "bogus"] {
            let rejected = tool.execute(
                &json!({ "path": "missing.txt", "mode": mode }),
                token.signal(),
            );
            match rejected {
                ToolExecutionResult::InvalidInput { message } => {
                    assert!(message.contains("mode"), "{message}");
                }
                other => panic!("mode must be rejected: {other:?}"),
            }
        }
        let rejected = tool.execute(&json!({}), token.signal());
        assert!(
            matches!(rejected, ToolExecutionResult::InvalidInput { .. }),
            "missing path must be rejected: {rejected:?}"
        );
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

    #[test]
    fn shared_whitelist_restricts_read_list_and_search_until_reset() {
        use crate::workspace::access::WorkspaceAccess;
        let fixture = Fixture::new();
        let access = WorkspaceAccess::new();
        access.allow_write("src", true).expect("narrow to src");
        let token = CancellationToken::new();
        let read =
            ReadTool::new(&fixture.root).unwrap().with_access(access.clone());
        assert!(matches!(
            read.execute(&json!({ "path": "a.txt" }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            read.execute(&json!({ "path": "src/b.txt" }), token.signal()),
            ToolExecutionResult::Success { .. }
        ));
        let list = WorkspaceListTool::new(&fixture.root)
            .unwrap()
            .with_access(access.clone());
        assert!(matches!(
            list.execute(&json!({}), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            list.execute(&json!({ "path": "src" }), token.signal()),
            ToolExecutionResult::Success { .. }
        ));
        let search = WorkspaceSearchTool::new(&fixture.root)
            .unwrap()
            .with_access(access.clone());
        assert!(matches!(
            search.execute(&json!({ "query": "hello" }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            search.execute(
                &json!({ "query": "needle", "path": "src" }),
                token.signal()
            ),
            ToolExecutionResult::Success { .. }
        ));
        access.reset();
        assert!(matches!(
            read.execute(&json!({ "path": "a.txt" }), token.signal()),
            ToolExecutionResult::Success { .. }
        ));
    }

    #[test]
    fn full_access_reads_lists_and_searches_host_and_protected_paths() {
        use std::path::Path;

        use siralos_core::tool::PermissionMode;

        use crate::workspace::access::WorkspaceAccess;

        let fixture = Fixture::new();
        fs::write(fixture.root.join("AGENTS.md"), "protected needle\n")
            .unwrap();
        let outside = std::env::temp_dir().join(format!(
            "siralos-tool-host-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("host.txt"), "outside needle\n").unwrap();
        let outside_file =
            outside.join("host.txt").to_string_lossy().into_owned();
        let outside_file_forward = outside_file.replace('\\', "/");
        let outside_dir = outside.to_string_lossy().into_owned();
        let escaped = format!(
            "../{}/host.txt",
            outside.file_name().unwrap().to_string_lossy()
        );
        let access = WorkspaceAccess::new();
        let token = CancellationToken::new();
        let read =
            ReadTool::new(&fixture.root).unwrap().with_access(access.clone());
        let list = WorkspaceListTool::new(&fixture.root)
            .unwrap()
            .with_access(access.clone());
        let search = WorkspaceSearchTool::new(&fixture.root)
            .unwrap()
            .with_access(access.clone());
        assert!(matches!(
            read.execute(&json!({ "path": "AGENTS.md" }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            read.execute(&json!({ "path": outside_file }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            list.execute(&json!({ "path": outside_dir }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            search.execute(
                &json!({ "query": "outside", "path": outside_dir }),
                token.signal()
            ),
            ToolExecutionResult::Denied { .. }
        ));

        access.set_mode(PermissionMode::FullAccess);
        let ToolExecutionResult::Success { output, .. } =
            read.execute(&json!({ "path": "AGENTS.md" }), token.signal())
        else {
            panic!("protected full-access read failed");
        };
        assert_eq!(output["path"], "AGENTS.md");
        assert_eq!(output["content"], "protected needle");
        for requested in [&outside_file, &outside_file_forward, &escaped] {
            let ToolExecutionResult::Success { output, .. } =
                read.execute(&json!({ "path": requested }), token.signal())
            else {
                panic!("host read failed for {requested}");
            };
            assert_eq!(output["content"], "outside needle");
            let reported = output["path"].as_str().unwrap();
            assert!(Path::new(reported).is_absolute(), "{reported}");
            assert!(reported.ends_with("/host.txt"), "{reported}");
        }
        let ToolExecutionResult::Success { output, .. } =
            list.execute(&json!({ "path": outside_dir }), token.signal())
        else {
            panic!("host list failed");
        };
        assert_eq!(output["entries"][0]["name"], "host.txt");
        let ToolExecutionResult::Success { output, .. } = search.execute(
            &json!({ "query": "outside", "path": outside_dir }),
            token.signal(),
        ) else {
            panic!("host search failed");
        };
        assert!(
            output["matches"][0]["path"]
                .as_str()
                .unwrap()
                .ends_with("/host.txt")
        );
        let ToolExecutionResult::Success { output, .. } =
            list.execute(&json!({}), token.signal())
        else {
            panic!("full-access root list failed");
        };
        let names: Vec<&str> = output["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        assert!(names.contains(&"AGENTS.md"), "{names:?}");
        let ToolExecutionResult::Success { output, .. } =
            search.execute(&json!({ "query": "protected" }), token.signal())
        else {
            panic!("full-access root search failed");
        };
        assert!(
            output["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|found| found["path"] == "AGENTS.md"),
            "{output}"
        );

        access.set_mode(PermissionMode::Default);
        assert!(matches!(
            read.execute(&json!({ "path": "AGENTS.md" }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            read.execute(&json!({ "path": outside_file }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        assert!(matches!(
            list.execute(&json!({ "path": outside_dir }), token.signal()),
            ToolExecutionResult::Denied { .. }
        ));
        let _ = fs::remove_dir_all(outside);
    }
}
