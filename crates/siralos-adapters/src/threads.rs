//! Durable, private conversation threads for ordinary unscoped interactive
//! sessions (ADR 0047).
//!
//! A thread stores exactly the provider-visible conversation held in
//! `Conversation::history`: user messages, assistant
//! messages, assistant tool calls (with present or omitted input), and paired
//! typed tool results. System prompts, tool definitions, skills, projections,
//! metrics, streaming chunks, raw provider bodies, hidden reasoning, provider
//! errors, approvals, undo entries, UI notices, credentials, endpoints, and raw
//! paths are never part of a snapshot. A thread file carries only the thread
//! id, timestamps, schema metadata, and the conversation items.
//!
//! Storage lives under the trusted state root at
//! `<state>/threads/v1/<workspace-key>/`: `active.json` and
//! `<thread-id>.json`. The workspace key only chooses a per-workspace
//! directory; it is not stored in thread files and does not gate resume.
//! Authority, provider route, and model changes do not affect which saved
//! conversation resumes.
//!
//! Snapshots are files, not OS locks. No claim file, in-use check, quarantine
//! directory, or compare-and-swap state is kept. Invalid files stay untouched
//! with non-blocking warnings. Thread snapshots and the active pointer are
//! committed as staged atomic overwrites, so the last writer wins. The
//! staged-write residual (a same-user substitution before rename) is unchanged
//! and disclosed.
//!
//! This slice is consumed only by ordinary unscoped TUI and stdio sessions.
//! Scoped sessions, `/permissions`, desktop, headless, evaluation, harness,
//! and self-update health probes never open a thread store.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{
    self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value};
use siralos_core::identity::sha256_hex;
use siralos_core::provider::{
    AssistantToolCallInput, ConversationItem, ToolExecutionResult,
};
use siralos_core::tool::{HistorySeedError, validate_history_seed};

use crate::atomic::stage_atomic;
use crate::credential_shape::body_credential_shape;
use crate::workspace::fs::{
    BoundedFileRead, is_link_or_reparse, read_complete_file_bounded,
};
use crate::workspace::key::workspace_key as derive_workspace_key;

/// Schema version written into every thread and pointer document.
pub const THREAD_SCHEMA_VERSION: u64 = 1;
/// Thread document kind.
pub const THREAD_KIND: &str = "siralos-conversation-thread";
/// Active-pointer document kind.
pub const ACTIVE_POINTER_KIND: &str = "siralos-conversation-thread-active";
/// Maximum bytes of one thread snapshot file (the 8 MiB file cap).
pub const MAX_THREAD_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum bytes of one active-pointer document.
pub const MAX_ACTIVE_POINTER_BYTES: usize = 4096;
/// Maximum bytes of a thread id written to a file name or document.
pub const MAX_THREAD_ID_BYTES: usize = 64;
/// Maximum thread files retained per workspace and authority.
pub const MAX_THREAD_FILES: usize = 64;
/// Maximum aggregate bytes of thread files retained per workspace and authority.
pub const MAX_THREAD_STORE_BYTES: u64 = 64 * 1024 * 1024;
/// Versioned directory under the trusted state root.
const THREADS_DIR: &str = "threads";
const VERSION_DIR: &str = "v1";
const ACTIVE_FILE: &str = "active.json";
const THREAD_SUFFIX: &str = ".json";

const NOTICE_THREAD_MISSING: &str = "siralos: the saved conversation thread is missing; starting a new conversation";
const NOTICE_THREAD_INVALID: &str = "siralos: the saved conversation thread is unreadable and was left untouched; starting a new conversation";
const NOTICE_THREAD_UNSUPPORTED: &str = "siralos: the saved conversation thread uses an unsupported format and was left untouched; starting a new conversation";
const NOTICE_THREAD_TOO_LARGE: &str = "siralos: the saved conversation thread exceeds its size limit and was left untouched; starting a new conversation";
const NOTICE_POINTER_UNSUPPORTED: &str = "siralos: the saved conversation pointer uses an unsupported format and was left untouched; starting a new conversation";
const NOTICE_POINTER_INVALID: &str = "siralos: the saved conversation pointer is unreadable and was left untouched; starting a new conversation";
const NOTICE_SAVE_FAILED: &str =
    "siralos: the conversation thread could not be saved (details hidden)";
const NOTICE_SAVE_CREDENTIAL: &str = "siralos: the conversation thread was not saved: credential-shaped content was detected";
const NOTICE_SAVE_TOO_LARGE: &str = "siralos: the conversation thread was not saved: the snapshot exceeds its size limit";
const NOTICE_SAVE_INVALID: &str = "siralos: the conversation thread was not saved: the history is not a valid provider transcript";
const NOTICE_QUOTA: &str =
    "siralos: the conversation thread was not saved: thread storage is full";
const NOTICE_EVICTION_FAILED: &str = "siralos: some old conversation threads could not be evicted; thread storage may exceed its quota";
const NOTICE_POINTER_FAILED: &str = "siralos: the saved conversation pointer could not be updated (details hidden)";
const NOTICE_STORE_UNAVAILABLE: &str =
    "siralos: conversation threads are unavailable (details hidden)";

/// Why a thread store could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadStoreError {
    /// The trusted state root or store path could not be resolved or verified.
    Unavailable(&'static str),
    /// The store path resolves inside the active workspace.
    RootInsideWorkspace,
    /// A path component is a symbolic link, junction, or reparse point.
    RootIsLink,
}

impl fmt::Display for ThreadStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(_) => formatter.write_str(
                "conversation thread store is unavailable",
            ),
            Self::RootInsideWorkspace => formatter.write_str(
                "the conversation thread store must not be inside the workspace",
            ),
            Self::RootIsLink => formatter.write_str(
                "the conversation thread store must be a real directory, not a link or reparse point",
            ),
        }
    }
}

impl std::error::Error for ThreadStoreError {}

/// Outcome of saving one settled turn.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadSaveOutcome {
    /// Whether the new snapshot was committed to the thread file.
    pub saved: bool,
    /// Path-free notices for the owning frontend, if any.
    pub notices: Vec<String>,
}

/// Outcome of switching to a new conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadNewOutcome {
    /// Whether the in-memory conversation should switch to a new thread.
    pub started: bool,
    /// Path-free notices for the owning frontend, if any.
    pub notices: Vec<String>,
}

/// One bounded, path-free saved-conversation summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    /// Stable saved-thread id.
    pub id: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: u64,
    /// Number of provider-visible history items.
    pub item_count: usize,
}

/// Bounded listing of saved conversations for one workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadListing {
    /// Readable saved conversations, newest update first.
    pub summaries: Vec<ThreadSummary>,
    /// Entries skipped as unreadable, invalid, or unsupported.
    pub skipped: usize,
    /// The directory contained more entries than the listing inspected.
    pub truncated: bool,
}

fn is_valid_thread_id(value: &str) -> bool {
    !value.is_empty()
        && value != "active"
        && value.len() <= MAX_THREAD_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
        })
}

fn fresh_nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    use std::hash::{BuildHasher, Hasher};
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let seeded =
        std::collections::hash_map::RandomState::new().build_hasher().finish();
    let seed = format!(
        "{}-{}-{}-{}-{}",
        std::process::id(),
        sequence,
        nanos,
        seeded,
        std::thread::current().name().unwrap_or("thread")
    );
    let digest = sha256_hex(seed.as_bytes());
    digest[..32].to_owned()
}

fn fresh_thread_id() -> String {
    format!("th_{}", fresh_nonce())
}

/// Resolve an absolute or relative path without creating anything, refusing
/// any existing component that is a link, reparse point, or non-directory.
fn resolve_real_path(path: &Path) -> Result<PathBuf, ThreadStoreError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| {
                ThreadStoreError::Unavailable(
                    "the state or workspace path cannot be resolved",
                )
            })?
            .join(path)
    };
    let mut current = PathBuf::new();
    let mut missing = false;
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => {
                current.push(prefix.as_os_str());
            }
            Component::RootDir => {
                current.push(std::path::MAIN_SEPARATOR_STR);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(ThreadStoreError::Unavailable(
                    "a thread store path contains traversal",
                ));
            }
            Component::Normal(name) => {
                current.push(name);
                if missing {
                    continue;
                }
                match fs::symlink_metadata(&current) {
                    Ok(metadata) => {
                        if is_link_or_reparse(&metadata) || !metadata.is_dir()
                        {
                            return Err(ThreadStoreError::RootIsLink);
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        missing = true;
                    }
                    Err(_) => {
                        return Err(ThreadStoreError::Unavailable(
                            "a thread store path cannot be inspected",
                        ));
                    }
                }
            }
        }
    }
    if !missing {
        return fs::canonicalize(&absolute).map_err(|_| {
            ThreadStoreError::Unavailable(
                "a thread store path cannot be resolved",
            )
        });
    }
    let mut existing = absolute.clone();
    while !existing.exists() {
        if !existing.pop() {
            return Err(ThreadStoreError::Unavailable(
                "a thread store path has no existing ancestor",
            ));
        }
    }
    let canonical_existing = fs::canonicalize(&existing).map_err(|_| {
        ThreadStoreError::Unavailable("a thread store path cannot be resolved")
    })?;
    let remainder = absolute.strip_prefix(&existing).map_err(|_| {
        ThreadStoreError::Unavailable("a thread store path cannot be resolved")
    })?;
    Ok(canonical_existing.join(remainder))
}

fn ensure_directory_chain(
    path: &Path,
    private_from: &Path,
) -> Result<(), ThreadStoreError> {
    #[cfg(not(unix))]
    let _ = private_from;
    if !path.is_absolute() {
        return Err(ThreadStoreError::Unavailable(
            "a directory path must be absolute",
        ));
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        let mut inspect_component = false;
        match component {
            Component::Prefix(prefix) => {
                current.push(prefix.as_os_str());
            }
            Component::RootDir => {
                current.push(std::path::MAIN_SEPARATOR_STR);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(ThreadStoreError::Unavailable(
                    "a directory path contains traversal",
                ));
            }
            Component::Normal(name) => current.push(name),
        }
        if let Component::Normal(_) = component {
            inspect_component = true;
        }
        if !inspect_component {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(ThreadStoreError::RootIsLink);
                }
                #[cfg(unix)]
                if current.starts_with(private_from) {
                    use std::os::unix::fs::PermissionsExt;
                    if metadata.permissions().mode() & 0o777 != 0o700 {
                        fs::set_permissions(
                            &current,
                            fs::Permissions::from_mode(0o700),
                        )
                        .map_err(|_| {
                            ThreadStoreError::Unavailable(
                                "a thread store directory could not be made private",
                            )
                        })?;
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|_| {
                    ThreadStoreError::Unavailable(
                        "a thread store directory could not be created",
                    )
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(
                        &current,
                        fs::Permissions::from_mode(0o700),
                    )
                    .map_err(|_| {
                        ThreadStoreError::Unavailable(
                            "a thread store directory could not be made private",
                        )
                    })?;
                }
            }
            Err(_) => {
                return Err(ThreadStoreError::Unavailable(
                    "a thread store directory cannot be inspected",
                ));
            }
        }
    }
    Ok(())
}

enum BoundedFile {
    Missing,
    Invalid,
    Unreadable,
    TooLarge,
    Bytes(Vec<u8>),
}

fn read_file_bounded(path: &Path, max_bytes: usize) -> BoundedFile {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return BoundedFile::Missing;
        }
        Err(_) => return BoundedFile::Unreadable,
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return BoundedFile::Invalid;
    }
    if metadata.len() > max_bytes as u64 {
        return BoundedFile::TooLarge;
    }
    match read_complete_file_bounded(path, max_bytes) {
        BoundedFileRead::Complete(bytes) => BoundedFile::Bytes(bytes),
        BoundedFileRead::TooLarge => BoundedFile::TooLarge,
        BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
            BoundedFile::Unreadable
        }
    }
}

struct UniqueKeySeed;
impl<'de> DeserializeSeed<'de> for UniqueKeySeed {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<(), D::Error> {
        deserializer.deserialize_any(UniqueKeyVisitor)
    }
}

struct UniqueKeyVisitor;
impl<'de> Visitor<'de> for UniqueKeyVisitor {
    type Value = ();
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut sequence: A,
    ) -> Result<(), A::Error> {
        while sequence.next_element_seed(UniqueKeySeed)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut mapping: A,
    ) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = mapping.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            mapping.next_value_seed(UniqueKeySeed)?;
        }
        Ok(())
    }
}

fn has_unique_object_keys(text: &str) -> bool {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    if UniqueKeySeed.deserialize(&mut deserializer).is_err() {
        return false;
    }
    deserializer.end().is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaClass {
    Known,
    Unsupported,
    Corrupt,
}

fn classify_schema_kind(value: &Value, expected_kind: &str) -> SchemaClass {
    let Some(object) = value.as_object() else {
        return SchemaClass::Corrupt;
    };
    let Some(schema) = object.get("schema") else {
        return SchemaClass::Corrupt;
    };
    match schema.as_u64() {
        Some(1) => match object.get("kind").and_then(Value::as_str) {
            Some(kind) if kind == expected_kind => SchemaClass::Known,
            Some(_) => SchemaClass::Unsupported,
            None => SchemaClass::Corrupt,
        },
        Some(_) => SchemaClass::Unsupported,
        None => SchemaClass::Corrupt,
    }
}

fn object_has_exact_keys(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.len() == keys.len()
        && keys.iter().all(|key| object.contains_key(*key))
}

fn object_has_only_keys(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.keys().all(|key| keys.contains(&key.as_str()))
}

fn parse_tool_result(value: &Value) -> Option<ToolExecutionResult> {
    let object = value.as_object()?;
    let status = object.get("status")?.as_str()?;
    if status == "success" {
        if !object_has_exact_keys(object, &["status", "output", "summary"]) {
            return None;
        }
        let output = object.get("output")?.clone();
        let summary = object.get("summary")?.as_str()?.to_owned();
        return Some(ToolExecutionResult::Success { output, summary });
    }
    if !object_has_exact_keys(object, &["status", "message"]) {
        return None;
    }
    let message = object.get("message")?.as_str()?.to_owned();
    Some(match status {
        "invalid_input" => ToolExecutionResult::InvalidInput { message },
        "denied" => ToolExecutionResult::Denied { message },
        "conflict" => ToolExecutionResult::Conflict { message },
        "failed" => ToolExecutionResult::Failed { message },
        "cancelled" => ToolExecutionResult::Cancelled { message },
        "timed_out" => ToolExecutionResult::TimedOut { message },
        "output_limit" => ToolExecutionResult::OutputLimit { message },
        "sandbox_denied" => ToolExecutionResult::SandboxDenied { message },
        "sandbox_unavailable" => {
            ToolExecutionResult::SandboxUnavailable { message }
        }
        "workspace_violation" => {
            ToolExecutionResult::WorkspaceViolation { message }
        }
        "unavailable" => ToolExecutionResult::Unavailable { message },
        _ => return None,
    })
}

fn encode_tool_result(result: &ToolExecutionResult) -> Value {
    match result {
        ToolExecutionResult::Success { output, summary } => {
            serde_json::json!({
                "status": "success",
                "output": output,
                "summary": summary,
            })
        }
        other => {
            serde_json::json!({
                "status": other.status_str(),
                "message": other.message(),
            })
        }
    }
}

fn decode_conversation_item(value: &Value) -> Option<ConversationItem> {
    let object = value.as_object()?;
    let kind = object.get("type")?.as_str()?;
    match kind {
        "user_message" => {
            if !object_has_exact_keys(object, &["type", "content"]) {
                return None;
            }
            Some(ConversationItem::UserMessage {
                content: object.get("content")?.as_str()?.to_owned(),
            })
        }
        "assistant_message" => {
            if !object_has_exact_keys(object, &["type", "content"]) {
                return None;
            }
            Some(ConversationItem::AssistantMessage {
                content: object.get("content")?.as_str()?.to_owned(),
            })
        }
        "host_reminder" => {
            if !object_has_exact_keys(object, &["type", "content"]) {
                return None;
            }
            Some(ConversationItem::HostReminder {
                content: object.get("content")?.as_str()?.to_owned(),
            })
        }
        "assistant_tool_call" => {
            if !object_has_only_keys(
                object,
                &["type", "call_id", "tool_name", "input"],
            ) || !object.contains_key("call_id")
                || !object.contains_key("tool_name")
            {
                return None;
            }
            let call_id = object.get("call_id")?.as_str()?.to_owned();
            let tool_name = object.get("tool_name")?.as_str()?.to_owned();
            let input = match object.get("input") {
                Some(value) => AssistantToolCallInput::Present(value.clone()),
                None => AssistantToolCallInput::Omitted,
            };
            Some(ConversationItem::AssistantToolCall {
                call_id,
                tool_name,
                input,
            })
        }
        "tool_result" => {
            if !object_has_exact_keys(
                object,
                &["type", "call_id", "tool_name", "result"],
            ) {
                return None;
            }
            let call_id = object.get("call_id")?.as_str()?.to_owned();
            let tool_name = object.get("tool_name")?.as_str()?.to_owned();
            let result = parse_tool_result(object.get("result")?)?;
            Some(ConversationItem::ToolResult { call_id, tool_name, result })
        }
        _ => None,
    }
}

fn encode_conversation_item(item: &ConversationItem) -> Value {
    match item {
        ConversationItem::UserMessage { content } => {
            serde_json::json!({ "type": "user_message", "content": content })
        }
        ConversationItem::AssistantMessage { content } => {
            serde_json::json!({ "type": "assistant_message", "content": content })
        }
        ConversationItem::HostReminder { content } => {
            serde_json::json!({ "type": "host_reminder", "content": content })
        }
        ConversationItem::AssistantToolCall { call_id, tool_name, input } => {
            let mut object = Map::new();
            object
                .insert("type".to_owned(), Value::from("assistant_tool_call"));
            object.insert("call_id".to_owned(), Value::from(call_id.clone()));
            object.insert(
                "tool_name".to_owned(),
                Value::from(tool_name.clone()),
            );
            if let AssistantToolCallInput::Present(value) = input {
                object.insert("input".to_owned(), value.clone());
            }
            Value::Object(object)
        }
        ConversationItem::ToolResult { call_id, tool_name, result } => {
            serde_json::json!({
                "type": "tool_result",
                "call_id": call_id,
                "tool_name": tool_name,
                "result": encode_tool_result(result),
            })
        }
    }
}

struct ThreadHeader<'a> {
    thread_id: &'a str,
    created_at_ms: u64,
    updated_at_ms: u64,
}

fn encode_thread(
    header: &ThreadHeader<'_>,
    items: &[ConversationItem],
) -> Vec<u8> {
    let mut object = Map::new();
    object.insert("schema".to_owned(), Value::from(THREAD_SCHEMA_VERSION));
    object.insert("kind".to_owned(), Value::from(THREAD_KIND));
    object.insert("thread_id".to_owned(), Value::from(header.thread_id));
    object
        .insert("created_at_ms".to_owned(), Value::from(header.created_at_ms));
    object
        .insert("updated_at_ms".to_owned(), Value::from(header.updated_at_ms));
    let encoded_items: Vec<Value> =
        items.iter().map(encode_conversation_item).collect();
    object.insert("items".to_owned(), Value::Array(encoded_items));
    serde_json::to_vec(&Value::Object(object))
        .expect("a thread document is always serializable")
}

struct ValidThread {
    created_at_ms: u64,
    updated_at_ms: u64,
    items: Vec<ConversationItem>,
}

enum ParsedThread {
    Valid(ValidThread),
    Unsupported,
    Corrupt,
}

fn parse_thread(raw: &[u8], expected_id: &str) -> ParsedThread {
    let Ok(text) = std::str::from_utf8(raw) else {
        return ParsedThread::Corrupt;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ParsedThread::Corrupt;
    };
    match classify_schema_kind(&value, THREAD_KIND) {
        SchemaClass::Unsupported => return ParsedThread::Unsupported,
        SchemaClass::Corrupt => return ParsedThread::Corrupt,
        SchemaClass::Known => {}
    }
    if !has_unique_object_keys(text) {
        return ParsedThread::Corrupt;
    }
    let Some(object) = value.as_object() else {
        return ParsedThread::Corrupt;
    };
    if !object_has_exact_keys(
        object,
        &[
            "schema",
            "kind",
            "thread_id",
            "created_at_ms",
            "updated_at_ms",
            "items",
        ],
    ) {
        return ParsedThread::Corrupt;
    }
    if object.get("schema").and_then(Value::as_u64)
        != Some(THREAD_SCHEMA_VERSION)
        || object.get("kind").and_then(Value::as_str) != Some(THREAD_KIND)
    {
        return ParsedThread::Corrupt;
    }
    let Some(thread_id) = object.get("thread_id").and_then(Value::as_str)
    else {
        return ParsedThread::Corrupt;
    };
    if thread_id != expected_id || !is_valid_thread_id(thread_id) {
        return ParsedThread::Corrupt;
    }
    let Some(created_at_ms) =
        object.get("created_at_ms").and_then(Value::as_u64)
    else {
        return ParsedThread::Corrupt;
    };
    let Some(updated_at_ms) =
        object.get("updated_at_ms").and_then(Value::as_u64)
    else {
        return ParsedThread::Corrupt;
    };
    let Some(item_values) = object.get("items").and_then(Value::as_array)
    else {
        return ParsedThread::Corrupt;
    };
    let mut items = Vec::with_capacity(item_values.len());
    for item_value in item_values {
        let Some(item) = decode_conversation_item(item_value) else {
            return ParsedThread::Corrupt;
        };
        items.push(item);
    }
    match validate_history_seed(&items) {
        Ok(()) => {}
        Err(
            HistorySeedError::TooLong | HistorySeedError::InvalidTranscript(_),
        ) => {
            return ParsedThread::Corrupt;
        }
        Err(HistorySeedError::AlreadyResponding) => {
            return ParsedThread::Corrupt;
        }
    }
    ParsedThread::Valid(ValidThread { created_at_ms, updated_at_ms, items })
}

fn encode_active_pointer(thread_id: &str) -> Vec<u8> {
    let value = serde_json::json!({
        "schema": THREAD_SCHEMA_VERSION,
        "kind": ACTIVE_POINTER_KIND,
        "thread_id": thread_id,
    });
    serde_json::to_vec(&value)
        .expect("an active pointer is always serializable")
}

struct ActivePointer {
    thread_id: String,
}

enum ParsedActive {
    Valid(ActivePointer),
    Unsupported,
    Corrupt,
}

fn parse_active_pointer(raw: &[u8]) -> ParsedActive {
    let Ok(text) = std::str::from_utf8(raw) else {
        return ParsedActive::Corrupt;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ParsedActive::Corrupt;
    };
    match classify_schema_kind(&value, ACTIVE_POINTER_KIND) {
        SchemaClass::Unsupported => return ParsedActive::Unsupported,
        SchemaClass::Corrupt => return ParsedActive::Corrupt,
        SchemaClass::Known => {}
    }
    if !has_unique_object_keys(text) {
        return ParsedActive::Corrupt;
    }
    let Some(object) = value.as_object() else {
        return ParsedActive::Corrupt;
    };
    if !object_has_exact_keys(object, &["schema", "kind", "thread_id"]) {
        return ParsedActive::Corrupt;
    }
    if object.get("schema").and_then(Value::as_u64)
        != Some(THREAD_SCHEMA_VERSION)
        || object.get("kind").and_then(Value::as_str)
            != Some(ACTIVE_POINTER_KIND)
    {
        return ParsedActive::Corrupt;
    }
    let Some(thread_id) = object.get("thread_id").and_then(Value::as_str)
    else {
        return ParsedActive::Corrupt;
    };
    if !is_valid_thread_id(thread_id) {
        return ParsedActive::Corrupt;
    }
    ParsedActive::Valid(ActivePointer { thread_id: thread_id.to_owned() })
}

/// One open thread store bound to a workspace under the trusted state root.
#[derive(Clone)]
pub struct ThreadStore {
    state_root: PathBuf,
    store_dir: PathBuf,
    max_thread_files: usize,
    max_thread_bytes: u64,
}

impl fmt::Debug for ThreadStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ThreadStore")
            .field("state_root", &"[ABSOLUTE]")
            .field("canonical_workspace", &"[ABSOLUTE]")
            .field("store_dir", &"[ABSOLUTE]")
            .finish_non_exhaustive()
    }
}

impl ThreadStore {
    /// Open the versioned thread store under the trusted state root.
    ///
    /// Nothing is created or written by opening. The state root and every
    /// existing store component must be real directories, never links or
    /// reparse points, and the store must not resolve inside the canonical
    /// workspace. Directory creation and private modes are established lazily
    /// on the first write.
    ///
    /// # Errors
    ///
    /// Returns [`ThreadStoreError`] when a path cannot be resolved or verified,
    /// a link or reparse point is present, or the store resolves inside the
    /// workspace.
    pub fn open(
        state_root: &Path,
        workspace_root: &Path,
    ) -> Result<Self, ThreadStoreError> {
        let canonical_workspace =
            fs::canonicalize(workspace_root).map_err(|_| {
                ThreadStoreError::Unavailable(
                    "the workspace root cannot be resolved",
                )
            })?;
        let state = resolve_real_path(state_root)?;
        let workspace_key = derive_workspace_key(&canonical_workspace);
        let candidate =
            state.join(THREADS_DIR).join(VERSION_DIR).join(&workspace_key);
        let store_dir = resolve_real_path(&candidate)?;
        if state == canonical_workspace
            || state.starts_with(&canonical_workspace)
            || store_dir == canonical_workspace
            || store_dir.starts_with(&canonical_workspace)
        {
            return Err(ThreadStoreError::RootInsideWorkspace);
        }
        Ok(Self {
            state_root: state,
            store_dir,
            max_thread_files: MAX_THREAD_FILES,
            max_thread_bytes: MAX_THREAD_STORE_BYTES,
        })
    }

    /// The resolved store directory (host-only absolute path).
    ///
    /// Report-safe output must never include this value.
    pub fn store_directory(&self) -> &Path {
        &self.store_dir
    }
    /// List readable saved conversations without exposing store paths.
    ///
    /// The directory is inspected up to twice the retention count plus two
    /// entries. Active-pointer and unknown names are skipped; unreadable or
    /// corrupt snapshots are counted as skipped rather than failing the list.
    pub fn list_threads(&self) -> Result<ThreadListing, String> {
        let entries = match fs::read_dir(&self.store_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(ThreadListing::default());
            }
            Err(_) => {
                return Err(
                    "saved conversations could not be listed".to_owned()
                );
            }
        };
        let limit = MAX_THREAD_FILES * 2 + 2;
        let mut inspected = 0usize;
        let mut skipped = 0usize;
        let mut truncated = false;
        let mut summaries = Vec::new();
        for entry in entries {
            if inspected >= limit {
                truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                skipped += 1;
                continue;
            };
            inspected += 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ACTIVE_FILE {
                continue;
            }
            let Some(id) = name.strip_suffix(THREAD_SUFFIX) else {
                skipped += 1;
                continue;
            };
            if !is_valid_thread_id(id) {
                skipped += 1;
                continue;
            }
            match self.load_thread(id) {
                LoadedThread::Valid(valid) => summaries.push(ThreadSummary {
                    id: id.to_owned(),
                    created_at_ms: valid.created_at_ms,
                    updated_at_ms: valid.updated_at_ms,
                    item_count: valid.items.len(),
                }),
                _ => skipped += 1,
            }
        }
        summaries.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(ThreadListing { summaries, skipped, truncated })
    }

    fn threads_root(&self) -> PathBuf {
        self.state_root.join(THREADS_DIR)
    }

    fn ensure_directories(&self) -> Result<(), ThreadStoreError> {
        ensure_directory_chain(&self.store_dir, &self.threads_root())
    }

    fn thread_path(&self, thread_id: &str) -> PathBuf {
        self.store_dir.join(format!("{thread_id}{THREAD_SUFFIX}"))
    }

    fn active_path(&self) -> PathBuf {
        self.store_dir.join(ACTIVE_FILE)
    }

    fn write_active_pointer(&self, thread_id: &str) -> Result<(), ()> {
        let bytes = encode_active_pointer(thread_id);
        let staged = stage_atomic(
            &self.store_dir,
            ACTIVE_FILE,
            ".thread-active",
            &bytes,
            Some(0o600),
        )
        .map_err(|_| ())?;
        staged.commit().map_err(|_| ())
    }

    fn observe_active_pointer(
        &self,
        notices: &mut Vec<String>,
    ) -> Option<String> {
        let path = self.active_path();
        match read_file_bounded(&path, MAX_ACTIVE_POINTER_BYTES) {
            BoundedFile::Missing => None,
            BoundedFile::Bytes(bytes) => match parse_active_pointer(&bytes) {
                ParsedActive::Valid(pointer) => Some(pointer.thread_id),
                ParsedActive::Unsupported => {
                    notices.push(NOTICE_POINTER_UNSUPPORTED.to_owned());
                    None
                }
                ParsedActive::Corrupt => {
                    notices.push(NOTICE_POINTER_INVALID.to_owned());
                    None
                }
            },
            BoundedFile::TooLarge => {
                notices.push(NOTICE_POINTER_UNSUPPORTED.to_owned());
                None
            }
            BoundedFile::Invalid | BoundedFile::Unreadable => {
                notices.push(NOTICE_POINTER_INVALID.to_owned());
                None
            }
        }
    }

    fn load_thread(&self, thread_id: &str) -> LoadedThread {
        let path = self.thread_path(thread_id);
        match read_file_bounded(&path, MAX_THREAD_FILE_BYTES) {
            BoundedFile::Missing => LoadedThread::Missing,
            BoundedFile::Invalid | BoundedFile::Unreadable => {
                LoadedThread::Invalid
            }
            BoundedFile::TooLarge => LoadedThread::TooLarge,
            BoundedFile::Bytes(bytes) => match parse_thread(&bytes, thread_id)
            {
                ParsedThread::Valid(valid) => LoadedThread::Valid(valid),
                ParsedThread::Unsupported => LoadedThread::Unsupported,
                ParsedThread::Corrupt => LoadedThread::Corrupt,
            },
        }
    }

    fn plan_capacity(&self, current_id: &str, new_bytes: u64) -> CapacityPlan {
        let Ok(entries) = fs::read_dir(&self.store_dir) else {
            return CapacityPlan::Refuse;
        };
        let mut slots: Vec<(String, PathBuf, u64)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ACTIVE_FILE || !name.ends_with(THREAD_SUFFIX) {
                continue;
            }
            let path = entry.path();
            let size = fs::symlink_metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            slots.push((name, path, size));
        }
        let mut other_count = 0usize;
        let mut other_bytes = 0u64;
        for (name, _, size) in &slots {
            let id = name.strip_suffix(THREAD_SUFFIX).unwrap_or("");
            if id == current_id {
                continue;
            }
            other_count += 1;
            other_bytes = other_bytes.saturating_add(*size);
        }
        let mut count = other_count.saturating_add(1);
        let mut bytes = other_bytes.saturating_add(new_bytes);
        if count <= self.max_thread_files && bytes <= self.max_thread_bytes {
            return CapacityPlan::Within;
        }
        let mut candidates: Vec<(u64, String, PathBuf, u64)> = Vec::new();
        for (name, path, size) in &slots {
            let id = name.strip_suffix(THREAD_SUFFIX).unwrap_or("");
            if id == current_id || !is_valid_thread_id(id) {
                continue;
            }
            let BoundedFile::Bytes(raw) =
                read_file_bounded(path, MAX_THREAD_FILE_BYTES)
            else {
                continue;
            };
            let ParsedThread::Valid(valid) = parse_thread(&raw, id) else {
                continue;
            };
            candidates.push((
                valid.created_at_ms,
                id.to_owned(),
                path.clone(),
                *size,
            ));
        }
        candidates.sort_by(|left, right| {
            left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1))
        });
        let mut evictions = Vec::new();
        for (_, _, path, size) in candidates {
            if count <= self.max_thread_files && bytes <= self.max_thread_bytes
            {
                break;
            }
            count = count.saturating_sub(1);
            bytes = bytes.saturating_sub(size);
            evictions.push((path, size));
        }
        if count > self.max_thread_files || bytes > self.max_thread_bytes {
            return CapacityPlan::Refuse;
        }
        CapacityPlan::Evict(evictions)
    }
}

enum CapacityPlan {
    Within,
    Evict(Vec<(PathBuf, u64)>),
    Refuse,
}

enum LoadedThread {
    Missing,
    Invalid,
    Unsupported,
    TooLarge,
    Corrupt,
    Valid(ValidThread),
}

struct CurrentThread {
    id: String,
    created_at_ms: Option<u64>,
}

/// One live thread writer bound to a store.
///
/// The active pointer and saved thread files remain after the session ends.
/// No claim file or in-use lock is kept.
pub struct ThreadSession {
    store: ThreadStore,
    current: CurrentThread,
    resumed_history: Option<Vec<ConversationItem>>,
}

impl ThreadSession {
    /// Resume the active thread when it is compatible and readable.
    ///
    /// Returns the session (which starts fresh when nothing can be resumed)
    /// and path-free startup notices explaining any corrupt or unsupported
    /// state. A resumed thread returns its validated provider-visible items
    /// through [`ThreadSession::resumed_history`].
    pub fn resume(store: ThreadStore) -> (Self, Vec<String>) {
        let mut notices = Vec::new();
        let active_id = store.observe_active_pointer(&mut notices);
        if let Some(thread_id) = active_id {
            match store.load_thread(&thread_id) {
                LoadedThread::Valid(valid) => {
                    let history = valid.items;
                    let session = Self {
                        store,
                        current: CurrentThread {
                            id: thread_id,
                            created_at_ms: Some(valid.created_at_ms),
                        },
                        resumed_history: Some(history),
                    };
                    return (session, notices);
                }
                LoadedThread::Missing => {
                    notices.push(NOTICE_THREAD_MISSING.to_owned());
                }
                LoadedThread::Invalid => {
                    notices.push(NOTICE_THREAD_INVALID.to_owned());
                }
                LoadedThread::Unsupported => {
                    notices.push(NOTICE_THREAD_UNSUPPORTED.to_owned());
                }
                LoadedThread::TooLarge => {
                    notices.push(NOTICE_THREAD_TOO_LARGE.to_owned());
                }
                LoadedThread::Corrupt => {
                    notices.push(NOTICE_THREAD_INVALID.to_owned());
                }
            }
        }
        let session = Self {
            store,
            current: CurrentThread {
                id: fresh_thread_id(),
                created_at_ms: None,
            },
            resumed_history: None,
        };
        (session, notices)
    }

    /// The validated provider-visible items of the resumed thread, if any.
    pub fn resumed_history(&self) -> Option<&[ConversationItem]> {
        self.resumed_history.as_deref()
    }

    /// The current thread id (existing when resumed, otherwise prospective).
    pub fn thread_id(&self) -> &str {
        &self.current.id
    }

    /// List saved conversations for this session's workspace.
    pub fn list_threads(&self) -> Result<ThreadListing, String> {
        self.store.list_threads()
    }

    /// Switch to another saved conversation when idle.
    ///
    /// The thread is fully validated and the active pointer is moved before
    /// the in-memory current id changes. Returns the restored provider-visible
    /// history; the caller owns applying it to the live conversation.
    ///
    /// # Errors
    ///
    /// Returns a path-free refusal when the id is invalid, the thread is
    /// missing, unreadable, unsupported, or the active pointer cannot move.
    pub fn resume_thread(
        &mut self,
        thread_id: &str,
    ) -> Result<Vec<ConversationItem>, String> {
        if !is_valid_thread_id(thread_id) {
            return Err("saved conversation id is invalid".to_owned());
        }
        match self.store.load_thread(thread_id) {
            LoadedThread::Valid(valid) => {
                if self.store.write_active_pointer(thread_id).is_err() {
                    return Err(
                        "the active conversation pointer could not be updated"
                            .to_owned(),
                    );
                }
                self.current = CurrentThread {
                    id: thread_id.to_owned(),
                    created_at_ms: Some(valid.created_at_ms),
                };
                self.resumed_history = Some(valid.items.clone());
                Ok(valid.items)
            }
            LoadedThread::Missing => {
                Err("the saved conversation was not found".to_owned())
            }
            LoadedThread::Invalid
            | LoadedThread::TooLarge
            | LoadedThread::Corrupt => Err(
                "the saved conversation is unreadable and was left untouched"
                    .to_owned(),
            ),
            LoadedThread::Unsupported => Err(
                "the saved conversation uses an unsupported format and was left untouched"
                    .to_owned(),
            ),
        }
    }

    /// Save one settled turn's provider-visible history.
    ///
    /// The snapshot is validated, serialized, credential-scanned, checked
    /// against the retention quota, staged with mode 0600, and committed as an
    /// atomic overwrite (last writer wins). A refusal keeps the previous
    /// snapshot and returns path-free notices; the in-memory conversation is
    /// unaffected.
    pub fn save_snapshot(
        &mut self,
        items: &[ConversationItem],
        now_ms: u64,
    ) -> ThreadSaveOutcome {
        let mut notices = Vec::new();
        if validate_history_seed(items).is_err() {
            notices.push(NOTICE_SAVE_INVALID.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        }
        let created_at_ms = self.current.created_at_ms.unwrap_or(now_ms);
        let updated_at_ms = now_ms.max(created_at_ms);
        let header = ThreadHeader {
            thread_id: &self.current.id,
            created_at_ms,
            updated_at_ms,
        };
        let bytes = encode_thread(&header, items);
        if bytes.len() > MAX_THREAD_FILE_BYTES {
            notices.push(NOTICE_SAVE_TOO_LARGE.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            notices.push(NOTICE_SAVE_FAILED.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        };
        if body_credential_shape(text).is_some() {
            notices.push(NOTICE_SAVE_CREDENTIAL.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        }
        if self.store.ensure_directories().is_err() {
            notices.push(NOTICE_SAVE_FAILED.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        }
        let evictions = match self
            .store
            .plan_capacity(&self.current.id, bytes.len() as u64)
        {
            CapacityPlan::Within => Vec::new(),
            CapacityPlan::Evict(evictions) => evictions,
            CapacityPlan::Refuse => {
                notices.push(NOTICE_QUOTA.to_owned());
                return ThreadSaveOutcome { saved: false, notices };
            }
        };
        let file_name = format!("{}.json", self.current.id);
        let temp_stem = format!(".thread-{}", self.current.id);
        let staged = match stage_atomic(
            &self.store.store_dir,
            &file_name,
            &temp_stem,
            &bytes,
            Some(0o600),
        ) {
            Ok(staged) => staged,
            Err(_) => {
                notices.push(NOTICE_SAVE_FAILED.to_owned());
                return ThreadSaveOutcome { saved: false, notices };
            }
        };
        if staged.commit().is_err() {
            notices.push(NOTICE_SAVE_FAILED.to_owned());
            return ThreadSaveOutcome { saved: false, notices };
        }
        // Evictions are planned before staging but performed only after the
        // replacement is committed: a staging failure must not destroy
        // unrelated conversations.
        let mut eviction_failed = false;
        for (path, _) in evictions {
            if fs::remove_file(&path).is_err()
                && fs::symlink_metadata(&path).is_ok()
            {
                eviction_failed = true;
            }
        }
        if eviction_failed {
            notices.push(NOTICE_EVICTION_FAILED.to_owned());
        }
        self.current.created_at_ms = Some(created_at_ms);
        if self.store.write_active_pointer(&self.current.id).is_err() {
            notices.push(NOTICE_POINTER_FAILED.to_owned());
        }
        ThreadSaveOutcome { saved: true, notices }
    }

    /// Switch to a new thread for `/new`, moving the active pointer first.
    ///
    /// On success the active pointer already names the new thread, and an
    /// empty snapshot is attempted so quitting does not resurrect the old
    /// conversation. The pointer is an atomic overwrite. If it cannot be
    /// written, `started` is false and the caller must keep the existing
    /// conversation.
    pub fn start_new_thread(&mut self, now_ms: u64) -> ThreadNewOutcome {
        let mut notices = Vec::new();
        let new_id = fresh_thread_id();
        if self.store.ensure_directories().is_err() {
            notices.push(NOTICE_POINTER_FAILED.to_owned());
            return ThreadNewOutcome { started: false, notices };
        }
        if self.store.write_active_pointer(&new_id).is_err() {
            notices.push(NOTICE_POINTER_FAILED.to_owned());
            return ThreadNewOutcome { started: false, notices };
        }
        self.current = CurrentThread { id: new_id, created_at_ms: None };
        let save = self.save_snapshot(&[], now_ms);
        notices.extend(save.notices);
        ThreadNewOutcome { started: true, notices }
    }

    /// Clear one saved conversation: remove the current thread file, and the
    /// active pointer when it names that thread, then reset to a fresh id.
    /// In-memory history is owned by the session and cleared there as well.
    ///
    /// # Errors
    ///
    /// Returns a path-free message when a file that must be removed cannot be.
    pub fn clear_current_thread(&mut self) -> Result<(), String> {
        let active_points_current =
            self.store.observe_active_pointer(&mut Vec::new()).as_deref()
                == Some(self.current.id.as_str());
        if active_points_current {
            match fs::remove_file(self.store.active_path()) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => {
                    return Err(
                        "the saved conversation pointer could not be cleared"
                            .to_owned(),
                    );
                }
            }
        }
        match fs::remove_file(self.store.thread_path(&self.current.id)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => {
                return Err(
                    "the saved conversation could not be cleared".to_owned()
                );
            }
        }
        self.current =
            CurrentThread { id: fresh_thread_id(), created_at_ms: None };
        self.resumed_history = None;
        Ok(())
    }
}

/// Open and resume a thread store for one unscoped session.
///
/// This combines [`ThreadStore::open`] and [`ThreadSession::resume`] and maps
/// an open failure to a path-free startup notice plus a disabled thread
/// session. Callers still decide whether a session participates at all.
pub fn open_and_resume(
    state_root: &Path,
    workspace_root: &Path,
) -> (Option<ThreadSession>, Vec<String>) {
    match ThreadStore::open(state_root, workspace_root) {
        Ok(store) => {
            let (session, notices) = ThreadSession::resume(store);
            (Some(session), notices)
        }
        Err(_) => (None, vec![NOTICE_STORE_UNAVAILABLE.to_owned()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch {
        root: PathBuf,
        workspace: PathBuf,
        state: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let root = std::env::temp_dir().join(format!(
                "siralos-threads-{label}-{}-{nanos}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            let workspace = root.join("workspace");
            let state = root.join("state");
            fs::create_dir_all(&workspace).expect("workspace scratch");
            fs::create_dir_all(&state).expect("state scratch");
            Self { root, workspace, state }
        }

        fn store(&self) -> ThreadStore {
            ThreadStore::open(&self.state, &self.workspace)
                .expect("store opens")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn simple_items() -> Vec<ConversationItem> {
        vec![
            ConversationItem::UserMessage { content: "hello".to_owned() },
            ConversationItem::AssistantMessage { content: "hi".to_owned() },
        ]
    }

    fn thread_bytes(
        _store: &ThreadStore,
        id: &str,
        created_at_ms: u64,
        items: &[ConversationItem],
    ) -> Vec<u8> {
        encode_thread(
            &ThreadHeader {
                thread_id: id,
                created_at_ms,
                updated_at_ms: created_at_ms,
            },
            items,
        )
    }

    fn write_thread(
        store: &ThreadStore,
        id: &str,
        created_at_ms: u64,
        items: &[ConversationItem],
    ) {
        store.ensure_directories().expect("store directories");
        fs::write(
            store.thread_path(id),
            thread_bytes(store, id, created_at_ms, items),
        )
        .expect("thread write");
    }

    fn write_active(store: &ThreadStore, id: &str) {
        store.ensure_directories().expect("store directories");
        fs::write(store.active_path(), encode_active_pointer(id))
            .expect("active pointer write");
    }

    fn all_result_variants() -> Vec<ToolExecutionResult> {
        vec![
            ToolExecutionResult::Success {
                output: serde_json::json!({"rows": [1, true, null], "ok": "yes"}),
                summary: "one result".to_owned(),
            },
            ToolExecutionResult::InvalidInput {
                message: "invalid".to_owned(),
            },
            ToolExecutionResult::Denied { message: "denied".to_owned() },
            ToolExecutionResult::Conflict { message: "conflict".to_owned() },
            ToolExecutionResult::Failed { message: "failed".to_owned() },
            ToolExecutionResult::Cancelled { message: "cancelled".to_owned() },
            ToolExecutionResult::TimedOut { message: "timed out".to_owned() },
            ToolExecutionResult::OutputLimit { message: "limit".to_owned() },
            ToolExecutionResult::SandboxDenied {
                message: "sandbox".to_owned(),
            },
            ToolExecutionResult::SandboxUnavailable {
                message: "no sandbox".to_owned(),
            },
            ToolExecutionResult::WorkspaceViolation {
                message: "violation".to_owned(),
            },
            ToolExecutionResult::Unavailable {
                message: "unavailable".to_owned(),
            },
        ]
    }

    #[test]
    fn round_trips_every_item_and_result_variant_including_omitted_input() {
        let scratch = Scratch::new("roundtrip");
        let store = scratch.store();
        let mut items = simple_items();
        items.push(ConversationItem::AssistantToolCall {
            call_id: "null_input".to_owned(),
            tool_name: "read".to_owned(),
            input: AssistantToolCallInput::Present(Value::Null),
        });
        items.push(ConversationItem::ToolResult {
            call_id: "null_input".to_owned(),
            tool_name: "read".to_owned(),
            result: ToolExecutionResult::Success {
                output: serde_json::json!({"path": "notes.txt", "text": "saved"}),
                summary: "read notes".to_owned(),
            },
        });
        items.push(ConversationItem::AssistantToolCall {
            call_id: "omitted_input".to_owned(),
            tool_name: "write".to_owned(),
            input: AssistantToolCallInput::Omitted,
        });
        items.push(ConversationItem::ToolResult {
            call_id: "omitted_input".to_owned(),
            tool_name: "write".to_owned(),
            result: ToolExecutionResult::InvalidInput {
                message: "bad input".to_owned(),
            },
        });
        for (index, result) in all_result_variants().into_iter().enumerate() {
            let call_id = format!("call_{index}");
            items.push(ConversationItem::AssistantToolCall {
                call_id: call_id.clone(),
                tool_name: "tool".to_owned(),
                input: AssistantToolCallInput::Present(
                    serde_json::json!({"index": index}),
                ),
            });
            items.push(ConversationItem::ToolResult {
                call_id,
                tool_name: "tool".to_owned(),
                result,
            });
        }
        items.push(ConversationItem::HostReminder {
            content: "Host reminder: repeated tool call.".to_owned(),
        });
        let bytes = thread_bytes(&store, "thread-one", 100, &items);
        assert!(bytes.len() < MAX_THREAD_FILE_BYTES);
        let parsed = parse_thread(&bytes, "thread-one");
        match parsed {
            ParsedThread::Valid(valid) => {
                assert_eq!(valid.items, items);
                assert_eq!(valid.created_at_ms, 100);
            }
            ParsedThread::Unsupported => {
                panic!("valid thread was unsupported")
            }
            ParsedThread::Corrupt => panic!("valid thread did not decode"),
        }
        let value: Value = serde_json::from_slice(&bytes).expect("json");
        let encoded_items = value["items"].as_array().expect("items");
        let omitted = encoded_items
            .iter()
            .find(|item| {
                item.get("call_id").and_then(Value::as_str)
                    == Some("omitted_input")
            })
            .expect("omitted input call");
        assert!(!omitted.as_object().expect("object").contains_key("input"));
        let null_input = encoded_items
            .iter()
            .find(|item| {
                item.get("call_id").and_then(Value::as_str)
                    == Some("null_input")
            })
            .expect("null input call");
        assert!(null_input.as_object().expect("object").contains_key("input"));
        assert_eq!(null_input["input"], Value::Null);
    }

    #[test]
    fn strict_decode_rejects_unknown_duplicate_and_unsupported_documents() {
        let scratch = Scratch::new("strict");
        let store = scratch.store();
        let bytes = thread_bytes(&store, "t1", 100, &simple_items());
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        let duplicate =
            text.replacen("\"schema\":1", "\"schema\":1,\"schema\":1", 1);
        assert!(matches!(
            parse_thread(duplicate.as_bytes(), "t1"),
            ParsedThread::Corrupt
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["extra"] = Value::Bool(true);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Corrupt
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["schema"] = Value::from(2);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Unsupported
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["kind"] = Value::from("some-future-kind");
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Unsupported
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["items"][0]["type"] = Value::from("mystery");
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Corrupt
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["items"][0]["extra"] = Value::Bool(true);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Corrupt
        ));
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["items"][0]["content"] = Value::from(7);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t1"),
            ParsedThread::Corrupt
        ));
        // A thread id mismatch is corrupt for the expected file name.
        assert!(matches!(
            parse_thread(&bytes, "other-id"),
            ParsedThread::Corrupt
        ));

        let result_items = vec![
            ConversationItem::AssistantToolCall {
                call_id: "c1".to_owned(),
                tool_name: "read".to_owned(),
                input: AssistantToolCallInput::Omitted,
            },
            ConversationItem::ToolResult {
                call_id: "c1".to_owned(),
                tool_name: "read".to_owned(),
                result: ToolExecutionResult::Denied {
                    message: "m".to_owned(),
                },
            },
        ];
        let result_bytes = thread_bytes(&store, "t2", 100, &result_items);
        let mut value: Value =
            serde_json::from_slice(&result_bytes).expect("json");
        value["items"][1]["result"]["status"] = Value::from("mystery");
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t2"),
            ParsedThread::Corrupt
        ));
        let mut value: Value =
            serde_json::from_slice(&result_bytes).expect("json");
        value["items"][1]["result"]["extra"] = Value::Bool(true);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t2"),
            ParsedThread::Corrupt
        ));
        let mut value: Value =
            serde_json::from_slice(&result_bytes).expect("json");
        value["items"][1]["extra"] = Value::Bool(true);
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t2"),
            ParsedThread::Corrupt
        ));
        let mut value: Value =
            serde_json::from_slice(&result_bytes).expect("json");
        value["items"][0]["result"] = Value::Null;
        assert!(matches!(
            parse_thread(&serde_json::to_vec(&value).expect("json"), "t2"),
            ParsedThread::Corrupt
        ));
    }

    #[test]
    fn corrupt_and_oversized_threads_are_left_in_place_with_warnings() {
        // Unknown/newer schema stays in place and is never resumed.
        let scratch = Scratch::new("unsupported");
        let store = scratch.store();
        write_thread(&store, "future1", 100, &simple_items());
        let mut value: Value = serde_json::from_slice(&thread_bytes(
            &store,
            "future1",
            100,
            &simple_items(),
        ))
        .expect("json");
        value["schema"] = Value::from(9);
        fs::write(
            store.thread_path("future1"),
            serde_json::to_vec(&value).expect("json"),
        )
        .expect("write future");
        write_active(&store, "future1");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(store.thread_path("future1").exists());
        assert!(notices.iter().any(|notice| notice.contains("unsupported")));
        drop(session);

        // A corrupt known-schema thread is left untouched and warned about.
        let scratch = Scratch::new("corrupt-thread");
        let store = scratch.store();
        store.ensure_directories().expect("dirs");
        let corrupt = b"{\"schema\":1,\"kind\":\"siralos-conversation-thread\",\"thread_id\":\"broken\"}";
        fs::write(store.thread_path("broken"), corrupt)
            .expect("write corrupt");
        write_active(&store, "broken");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert_eq!(
            fs::read(store.thread_path("broken")).expect("corrupt kept"),
            corrupt
        );
        assert!(store.active_path().exists());
        assert!(notices.iter().any(|notice| notice.contains("unreadable")));
        assert!(!store.store_directory().join("quarantine").exists());
        drop(session);

        // A corrupt active pointer is left untouched; no fallback to an older thread.
        let scratch = Scratch::new("active-corrupt");
        let store = scratch.store();
        write_thread(&store, "older", 100, &simple_items());
        store.ensure_directories().expect("dirs");
        fs::write(store.active_path(), b"not json").expect("corrupt pointer");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert_eq!(
            fs::read(store.active_path()).expect("corrupt pointer kept"),
            b"not json"
        );
        assert!(store.thread_path("older").exists());
        assert!(notices.iter().any(|notice| notice.contains("pointer")));
        drop(session);

        // An oversized thread is left in place and reported as a warning.
        let scratch = Scratch::new("oversized");
        let store = scratch.store();
        let huge = vec![ConversationItem::UserMessage {
            content: "x".repeat(MAX_THREAD_FILE_BYTES),
        }];
        store.ensure_directories().expect("dirs");
        fs::write(
            store.thread_path("huge1"),
            thread_bytes(&store, "huge1", 100, &huge),
        )
        .expect("write huge");
        assert!(
            fs::metadata(store.thread_path("huge1")).expect("meta").len()
                > MAX_THREAD_FILE_BYTES as u64
        );
        write_active(&store, "huge1");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(store.thread_path("huge1").exists());
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("exceeds its size limit"))
        );
        drop(session);
    }

    #[test]
    fn last_writer_wins_and_write_failure_keeps_previous_snapshot() {
        let scratch = Scratch::new("last-writer-wins");
        let store = scratch.store();
        let (mut session, notices) = ThreadSession::resume(store.clone());
        assert!(notices.is_empty());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let path = store.thread_path(&id);
        fs::write(&path, b"someone else").expect("external write");
        let latest = session.save_snapshot(&simple_items(), 200);
        assert!(latest.saved, "last writer wins: {:?}", latest.notices);
        let expected_latest = encode_thread(
            &ThreadHeader {
                thread_id: &id,
                created_at_ms: 100,
                updated_at_ms: 200,
            },
            &simple_items(),
        );
        assert_eq!(fs::read(&path).expect("latest snapshot"), expected_latest);
        drop(session);

        // A write failure (the store directory is replaced by a regular
        // file) refuses the save and leaves the previous snapshot bytes intact
        // in the moved snapshot directory.
        let scratch = Scratch::new("write-failure");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let previous = fs::read(store.thread_path(&id)).expect("snapshot");
        let authority = store.store_directory().to_path_buf();
        let moved = scratch.root.join("moved-store");
        fs::rename(&authority, &moved).expect("move authority");
        fs::write(&authority, b"not a directory").expect("block authority");
        let failed = session.save_snapshot(&simple_items(), 200);
        assert!(!failed.saved);
        assert!(
            failed
                .notices
                .iter()
                .any(|notice| notice.contains("could not be saved"))
        );
        assert_eq!(
            fs::read(moved.join(format!("{id}.json"))).expect("previous"),
            previous
        );
        fs::remove_file(&authority).expect("unblock");
        fs::rename(&moved, &authority).expect("restore authority");
        drop(session);
    }

    #[test]
    fn resumed_sessions_do_not_lock_each_other() {
        let scratch = Scratch::new("no-claims");
        let store = scratch.store();
        let (mut first, _) = ThreadSession::resume(store.clone());
        assert!(first.save_snapshot(&simple_items(), 100).saved);
        let id = first.thread_id().to_owned();
        let (second, notices) = ThreadSession::resume(store.clone());
        assert_eq!(second.resumed_history(), Some(simple_items().as_slice()));
        assert!(notices.is_empty(), "{notices:?}");
        let claim_files = fs::read_dir(store.store_directory())
            .expect("store directory")
            .flatten()
            .filter(|entry| {
                entry.file_name().to_string_lossy().ends_with(".claim")
            })
            .count();
        assert_eq!(claim_files, 0, "no claim files are created");
        drop(second);
        let saved = first.save_snapshot(&simple_items(), 200);
        assert!(
            saved.saved,
            "first session can still save: {:?}",
            saved.notices
        );
        assert!(store.thread_path(&id).exists());
        drop(first);
    }

    #[test]
    fn retention_evicts_oldest_and_refuses_when_protected_files_fill_quota() {
        // Count quota: 3 old valid threads, new thread evicts oldest.
        let scratch = Scratch::new("retention-count");
        let mut store = scratch.store();
        store.max_thread_files = 3;
        store.max_thread_bytes = 1_000_000;
        for (id, created) in [("t1", 100_u64), ("t2", 200), ("t3", 300)] {
            write_thread(&store, id, created, &simple_items());
        }
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 400).saved);
        let current = session.thread_id().to_owned();
        assert!(!store.thread_path("t1").exists());
        assert!(store.thread_path("t2").exists());
        assert!(store.thread_path("t3").exists());
        assert!(store.thread_path(&current).exists());
        drop(session);

        // Protected files: unsupported and invalid threads are never evicted;
        // with only unremovable files the new save is refused.
        let scratch = Scratch::new("retention-protected");
        let mut store = scratch.store();
        store.max_thread_files = 2;
        store.max_thread_bytes = 1_000_000;
        write_thread(&store, "future2", 100, &simple_items());
        let mut future: Value = serde_json::from_slice(&thread_bytes(
            &store,
            "future2",
            100,
            &simple_items(),
        ))
        .expect("json");
        future["schema"] = Value::from(2);
        fs::write(
            store.thread_path("future2"),
            serde_json::to_vec(&future).expect("json"),
        )
        .expect("future write");
        store.ensure_directories().expect("dirs");
        fs::write(store.thread_path("bad2"), b"{broken").expect("bad write");
        let before: Vec<Vec<u8>> = ["future2", "bad2"]
            .iter()
            .map(|id| fs::read(store.thread_path(id)).expect("before"))
            .collect();
        let (mut session, _) = ThreadSession::resume(store.clone());
        let refused = session.save_snapshot(&simple_items(), 500);
        assert!(!refused.saved);
        assert!(
            refused
                .notices
                .iter()
                .any(|notice| notice.contains("storage is full"))
        );
        assert!(!store.thread_path(session.thread_id()).exists());
        for (index, id) in ["future2", "bad2"].iter().enumerate() {
            assert_eq!(
                fs::read(store.thread_path(id)).expect("protected kept"),
                before[index]
            );
        }
        drop(session);

        // Byte quota: eviction is driven by the aggregate byte limit too.
        let scratch = Scratch::new("retention-bytes");
        let mut store = scratch.store();
        store.max_thread_files = 64;
        let sample = thread_bytes(&store, "t1", 100, &simple_items());
        store.max_thread_bytes =
            (sample.len() as u64).saturating_mul(2).saturating_add(100);
        write_thread(&store, "t1", 100, &simple_items());
        write_thread(&store, "t2", 200, &simple_items());
        let t2 = fs::read(store.thread_path("t2")).expect("t2");
        let (mut session, _) = ThreadSession::resume(store.clone());
        let outcome = session.save_snapshot(&simple_items(), 300);
        assert!(outcome.saved);
        assert!(!store.thread_path("t1").exists());
        assert_eq!(fs::read(store.thread_path("t2")).expect("t2 kept"), t2);
        drop(session);
    }

    #[test]
    fn store_rejects_workspace_containment_and_path_links() {
        let scratch = Scratch::new("paths");
        let inside = scratch.workspace.join("state-inside");
        let err = ThreadStore::open(&inside, &scratch.workspace)
            .expect_err("inside workspace refused");
        assert!(matches!(err, ThreadStoreError::RootInsideWorkspace));
        #[cfg(unix)]
        {
            let link = scratch.root.join("linked-state");
            std::os::unix::fs::symlink(&scratch.state, &link)
                .expect("symlink");
            let err = ThreadStore::open(&link, &scratch.workspace)
                .expect_err("link refused");
            assert!(matches!(err, ThreadStoreError::RootIsLink));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_store_directories_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("modes");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let expected_dirs = [
            scratch.state.join("threads"),
            scratch.state.join("threads").join("v1"),
            store.store_directory().to_path_buf(),
        ];
        for directory in expected_dirs {
            let mode = fs::metadata(&directory)
                .expect("dir metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{directory:?}");
        }
        for file in [store.active_path(), store.thread_path(&id)] {
            let mode = fs::metadata(&file)
                .expect("file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{file:?}");
        }
        drop(session);
    }

    #[test]
    fn credential_shape_refuses_the_save_and_keeps_the_previous_snapshot() {
        let scratch = Scratch::new("credential");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let previous = fs::read(store.thread_path(&id)).expect("previous");
        let previous_active = fs::read(store.active_path()).expect("active");
        let leaky = vec![ConversationItem::UserMessage {
            content: "use sk-1234567890abcdef for this".to_owned(),
        }];
        let refused = session.save_snapshot(&leaky, 200);
        assert!(!refused.saved);
        assert!(
            refused
                .notices
                .iter()
                .any(|notice| notice.contains("credential-shaped"))
        );
        assert_eq!(fs::read(store.thread_path(&id)).expect("kept"), previous);
        assert_eq!(
            fs::read(store.active_path()).expect("active kept"),
            previous_active
        );
        // The in-memory session continues and a safe snapshot still saves.
        assert!(session.save_snapshot(&simple_items(), 300).saved);
        drop(session);
    }

    #[test]
    fn metadata_has_no_raw_paths_or_credentials() {
        let scratch = Scratch::new("metadata");
        let store = ThreadStore::open(&scratch.state, &scratch.workspace)
            .expect("store opens");
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let secret = "key:super-secret-value";
        let workspace_text = scratch.workspace.to_string_lossy().into_owned();
        let state_text = scratch.state.to_string_lossy().into_owned();
        for path in [store.thread_path(&id), store.active_path()] {
            let text = fs::read_to_string(&path).expect("utf8 metadata");
            assert!(
                !text.contains(&workspace_text),
                "workspace path in {path:?}"
            );
            assert!(!text.contains(&state_text), "state path in {path:?}");
            assert!(!text.contains(secret), "credential in {path:?}");
        }
        drop(session);
    }

    #[test]
    fn demand_only_resume_creates_nothing_and_reload_resumes_thread() {
        let scratch = Scratch::new("demand-only");
        let store = scratch.store();
        let store_dir = store.store_directory().to_path_buf();
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(notices.is_empty());
        assert!(session.resumed_history().is_none());
        drop(session);
        assert!(
            !store_dir.exists(),
            "opening and quitting with no saved turn creates no store or empty thread"
        );

        write_thread(&store, "saved-thread", 100, &simple_items());
        write_active(&store, "saved-thread");
        let reopened = ThreadStore::open(&scratch.state, &scratch.workspace)
            .expect("reopened store");
        let (session, notices) = ThreadSession::resume(reopened);
        assert_eq!(session.resumed_history(), Some(simple_items().as_slice()));
        assert!(notices.is_empty(), "{notices:?}");
        assert!(store.thread_path("saved-thread").exists());
        drop(session);
    }

    #[test]
    fn clear_current_thread_removes_saved_thread_and_active_pointer() {
        let scratch = Scratch::new("clear");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        assert!(store.thread_path(&id).exists());
        assert!(store.active_path().exists());
        session.clear_current_thread().expect("clear");
        assert!(!store.thread_path(&id).exists());
        assert!(!store.active_path().exists());
        assert_ne!(session.thread_id(), id);
        assert!(session.resumed_history().is_none());
        assert!(session.save_snapshot(&simple_items(), 200).saved);
        assert!(store.active_path().exists());
        assert!(store.thread_path(session.thread_id()).exists());
    }

    #[test]
    fn thread_ids_cannot_collide_with_the_active_pointer_name() {
        assert!(!is_valid_thread_id("active"));
        assert!(is_valid_thread_id("th_0123456789abcdef0123456789abcdef"));
        assert!(!is_valid_thread_id("../escape"));
        assert!(!is_valid_thread_id("a/b"));
    }

    #[test]
    fn listing_reports_valid_threads_newest_first_and_counts_skips() {
        let scratch = Scratch::new("listing");
        let store = scratch.store();
        write_thread(&store, "th_a", 100, &simple_items());
        write_thread(&store, "th_b", 200, &simple_items());
        store.ensure_directories().expect("store directories");
        fs::write(store.thread_path("th_bad"), b"not json").expect("bad file");
        fs::write(store.store_dir.join("junk.txt"), b"junk")
            .expect("junk file");
        write_active(&store, "th_a");
        let listing = store.list_threads().expect("listing");
        assert_eq!(listing.summaries.len(), 2);
        assert_eq!(listing.summaries[0].id, "th_b");
        assert_eq!(listing.summaries[0].updated_at_ms, 200);
        assert_eq!(listing.summaries[0].item_count, 2);
        assert_eq!(listing.summaries[1].id, "th_a");
        assert_eq!(listing.skipped, 2, "bad thread plus junk entry");
        assert!(!listing.truncated);
    }

    #[test]
    fn resume_switches_the_active_thread_and_refuses_unknown_ids() {
        let scratch = Scratch::new("resume");
        let store = scratch.store();
        write_thread(&store, "th_a", 100, &simple_items());
        write_thread(&store, "th_b", 200, &simple_items());
        write_active(&store, "th_a");
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert_eq!(session.thread_id(), "th_a");

        let history = session.resume_thread("th_b").expect("resume");
        assert_eq!(history, simple_items());
        assert_eq!(session.thread_id(), "th_b");
        let (reopened, _) = ThreadSession::resume(store.clone());
        assert_eq!(reopened.thread_id(), "th_b");
        assert_eq!(
            reopened.resumed_history(),
            Some(simple_items().as_slice())
        );

        let invalid =
            session.resume_thread("../escape").expect_err("invalid id");
        assert!(invalid.contains("id is invalid"), "{invalid}");
        let missing =
            session.resume_thread("th_missing").expect_err("missing thread");
        assert!(missing.contains("not found"), "{missing}");
        assert_eq!(session.thread_id(), "th_b");
        assert!(!invalid.contains("th_b"));
    }
}
