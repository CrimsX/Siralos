//! Durable, private conversation threads for ordinary unscoped interactive
//! sessions (ADR 0047).
//!
//! A thread stores exactly the provider-visible conversation the application
//! already holds in `SiralosApplication::history`: user messages, assistant
//! messages, assistant tool calls (with present or omitted input), and paired
//! typed tool results. System prompts, tool definitions, skills, projections,
//! metrics, streaming chunks, raw provider bodies, hidden reasoning, provider
//! errors, approvals, checkpoints, UI notices, credentials, endpoints, and raw
//! paths are never part of a snapshot. A thread file carries only the thread
//! id, timestamps, opaque binding fingerprints, and the conversation items.
//!
//! Storage lives under the trusted state root at
//! `<state>/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/`:
//! `active.json`, `<thread-id>.json`, `<thread-id>.claim`, and a private
//! `quarantine/` directory. The workspace fingerprint is the existing
//! canonical-workspace-path SHA-256 from the checkpoint store. The authority
//! fingerprint is a domain-tagged SHA-256 over the effective session
//! authority (scoped vs unscoped, capability rules, Read policy, edit grant);
//! the provider-route fingerprint is a domain-tagged SHA-256 over the provider
//! id and effective endpoint. Neither raw authority values nor raw endpoints
//! are stored. A model change does not change the provider-route binding.
//!
//! Snapshots are files, not OS locks. One live writer is encouraged by a
//! claim file created atomically with `create_new`; claims are advisory and a
//! same-user process can still race the claim and the final staged rename.
//! Saves use the existing staged atomic compare-and-swap (`commit_if_digest`
//! against the observed previous bytes, or `commit_if_absent` for a new
//! thread): a conflict refuses without overwriting the previous snapshot.
//! The staged-write residual (a same-user substitution between the final
//! digest check and rename) is unchanged and disclosed.
//!
//! This slice is consumed only by ordinary unscoped TUI and stdio sessions.
//! Scoped sessions, `/permissions`, desktop, headless, evaluation, harness,
//! and self-update health probes never open a thread store.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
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
use siralos_core::tool::permission::{
    PathGrant, PermissionPolicy, ReadPolicy, ReadRuleScope,
};
use siralos_core::tool::{HistorySeedError, validate_history_seed};

use crate::atomic::{AtomicWriteFailure, stage_atomic};
use crate::credential_shape::body_credential_shape;
use crate::workspace::checkpoint::fingerprint_of;
use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};

/// Schema version written into every thread, pointer, and claim document.
pub const THREAD_SCHEMA_VERSION: u64 = 1;
/// Thread document kind.
pub const THREAD_KIND: &str = "siralos-conversation-thread";
/// Active-pointer document kind.
pub const ACTIVE_POINTER_KIND: &str = "siralos-conversation-thread-active";
/// Claim document kind.
pub const CLAIM_KIND: &str = "siralos-conversation-thread-claim";
/// Maximum bytes of one thread snapshot file (the 8 MiB file cap).
pub const MAX_THREAD_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum bytes of one active-pointer document.
pub const MAX_ACTIVE_POINTER_BYTES: usize = 4096;
/// Maximum bytes of one claim document.
pub const MAX_CLAIM_BYTES: usize = 1024;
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
const QUARANTINE_DIR: &str = "quarantine";
const CLAIM_SUFFIX: &str = ".claim";
const THREAD_SUFFIX: &str = ".json";
const MAX_SCHEMA_PROBE_BYTES: u64 = 64 * 1024 * 1024;

const NOTICE_IN_USE: &str = "siralos: the saved conversation is already in use or its claim could not be verified; starting a new conversation";
const NOTICE_CLAIM_INVALID: &str = "siralos: the saved conversation claim is unreadable and was left untouched; starting a new conversation";
const NOTICE_CLAIM_WRITE: &str = "siralos: the conversation claim could not be created; starting a new conversation";
const NOTICE_CLAIM_STALE_UNMOVED: &str = "siralos: the stale conversation claim could not be cleared; starting a new conversation";
const NOTICE_THREAD_MISSING: &str = "siralos: the saved conversation thread is missing; starting a new conversation";
const NOTICE_THREAD_INVALID: &str = "siralos: the saved conversation thread is unreadable and was left untouched; starting a new conversation";
const NOTICE_THREAD_UNSUPPORTED: &str = "siralos: the saved conversation thread uses an unsupported format and was left untouched; starting a new conversation";
const NOTICE_THREAD_QUARANTINED: &str = "siralos: the saved conversation thread was invalid; it was quarantined and a new conversation was started";
const NOTICE_THREAD_QUARANTINE_FAILED: &str = "siralos: the saved conversation thread was invalid and could not be quarantined; starting a new conversation";
const NOTICE_ROUTE_MISMATCH: &str = "siralos: the saved conversation belongs to a different provider route; starting a new conversation";
const NOTICE_POINTER_UNSUPPORTED: &str = "siralos: the saved conversation pointer uses an unsupported format and was left untouched; starting a new conversation";
const NOTICE_POINTER_INVALID: &str = "siralos: the saved conversation pointer is unreadable and was left untouched; starting a new conversation";
const NOTICE_POINTER_QUARANTINED: &str = "siralos: the saved conversation pointer was invalid; it was quarantined and a new conversation was started";
const NOTICE_POINTER_QUARANTINE_FAILED: &str = "siralos: the saved conversation pointer was invalid and could not be quarantined; starting a new conversation";
const NOTICE_SAVE_CONFLICT: &str = "siralos: the saved conversation changed on disk; this snapshot was not saved";
const NOTICE_SAVE_FAILED: &str =
    "siralos: the conversation thread could not be saved (details hidden)";
const NOTICE_SAVE_CREDENTIAL: &str = "siralos: the conversation thread was not saved: credential-shaped content was detected";
const NOTICE_SAVE_TOO_LARGE: &str = "siralos: the conversation thread was not saved: the snapshot exceeds its size limit";
const NOTICE_SAVE_INVALID: &str = "siralos: the conversation thread was not saved: the history is not a valid provider transcript";
const NOTICE_QUOTA: &str =
    "siralos: the conversation thread was not saved: thread storage is full";
const NOTICE_EVICTION_FAILED: &str = "siralos: some old conversation threads could not be evicted; thread storage may exceed its quota";
const NOTICE_POINTER_CONFLICT: &str = "siralos: the saved conversation pointer changed on disk; it was not replaced";
const NOTICE_POINTER_FAILED: &str = "siralos: the saved conversation pointer could not be updated (details hidden)";
const NOTICE_POINTER_BLOCKED_START: &str = "siralos: the saved conversation pointer could not be replaced; the new conversation will not resume automatically";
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
    /// An authority or provider-route fingerprint is not a lowercase SHA-256.
    InvalidFingerprint,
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
            Self::InvalidFingerprint => formatter.write_str(
                "a conversation thread binding fingerprint is invalid",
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

fn domain_digest(domain: &str, payload: &[u8]) -> String {
    let mut preimage = Vec::with_capacity(domain.len() + 1 + payload.len());
    preimage.extend_from_slice(domain.as_bytes());
    preimage.push(b'\n');
    preimage.extend_from_slice(payload);
    sha256_hex(&preimage)
}

/// Domain-tagged SHA-256 over the effective session authority.
///
/// Binding only: this value is never interpreted as a grant. The preimage
/// includes the scoped/unscoped shape, the capability rule table, the Read
/// policy root and explicit rules, and the exact-file edit grant. Raw paths
/// in the preimage are workspace-relative rules; the digest output never
/// exposes them.
pub fn authority_fingerprint(
    scoped: bool,
    policy: &PermissionPolicy,
    read_policy: &ReadPolicy,
    edit_grant: &PathGrant,
) -> String {
    let capability_rules: Vec<Value> = policy
        .entries()
        .into_iter()
        .map(|(capability, rule)| {
            serde_json::json!({
                "capability": capability.as_str(),
                "rule": rule.as_str(),
            })
        })
        .collect();
    let read_rules: Vec<Value> = read_policy
        .rules()
        .iter()
        .map(|rule| {
            let scope = match rule.scope {
                ReadRuleScope::File => "file",
                ReadRuleScope::Folder => "folder",
            };
            serde_json::json!({
                "path": rule.path.as_str(),
                "scope": scope,
                "rule": rule.rule.as_str(),
            })
        })
        .collect();
    let edit_rules: Vec<Value> = edit_grant
        .rules()
        .iter()
        .map(|rule| {
            serde_json::json!({
                "path": rule.path.as_str(),
                "scope": "file",
            })
        })
        .collect();
    let body = serde_json::json!({
        "scoped": scoped,
        "capability_rules": capability_rules,
        "read_policy": {
            "root": read_policy.root_rule().as_str(),
            "rules": read_rules,
        },
        "edit_grant": edit_rules,
    });
    let bytes = serde_json::to_vec(&body)
        .expect("the authority preimage is always serializable");
    domain_digest("siralos.thread.authority.v1", &bytes)
}

/// Domain-tagged SHA-256 over the provider route binding.
///
/// The preimage carries only the provider id and the effective endpoint;
/// credentials and the model are never included. The raw endpoint never
/// appears in stored metadata or file names.
pub fn provider_route_fingerprint(
    provider_id: &str,
    endpoint: Option<&str>,
) -> String {
    let body = serde_json::json!({
        "provider_id": provider_id,
        "endpoint": endpoint,
    });
    let bytes = serde_json::to_vec(&body)
        .expect("the provider route preimage is always serializable");
    domain_digest("siralos.thread.provider-route.v1", &bytes)
}

fn is_lower_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_valid_thread_id(value: &str) -> bool {
    !value.is_empty()
        && value != "active"
        && value.len() <= MAX_THREAD_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
        })
}

fn is_valid_nonce(value: &str) -> bool {
    !value.is_empty()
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

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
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

fn classify_probe(
    schema: Option<&Value>,
    kind: Option<&Value>,
    expected_kind: &str,
) -> SchemaClass {
    match schema.and_then(Value::as_u64) {
        Some(1) => match kind.and_then(Value::as_str) {
            Some(found) if found == expected_kind => SchemaClass::Known,
            Some(_) => SchemaClass::Unsupported,
            None => SchemaClass::Corrupt,
        },
        Some(_) => SchemaClass::Unsupported,
        None => SchemaClass::Corrupt,
    }
}

struct SchemaProbeVisitor<'a> {
    expected_kind: &'a str,
    result: &'a std::cell::Cell<Option<SchemaClass>>,
}

impl<'de> Visitor<'de> for SchemaProbeVisitor<'_> {
    type Value = SchemaClass;
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a strict bounded JSON object")
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut mapping: A,
    ) -> Result<SchemaClass, A::Error> {
        let mut schema: Option<Value> = None;
        let mut kind: Option<Value> = None;
        let mut duplicate = false;
        while let Some(key) = mapping.next_key::<String>()? {
            match key.as_str() {
                "schema" => {
                    let value: Value = mapping.next_value()?;
                    if schema.is_some() {
                        duplicate = true;
                    } else {
                        schema = Some(value);
                    }
                }
                "kind" => {
                    let value: Value = mapping.next_value()?;
                    if kind.is_some() {
                        duplicate = true;
                    } else {
                        kind = Some(value);
                    }
                }
                _ => {
                    mapping.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            if !duplicate && schema.is_some() && kind.is_some() {
                let class = classify_probe(
                    schema.as_ref(),
                    kind.as_ref(),
                    self.expected_kind,
                );
                self.result.set(Some(class));
                // A huge newer-schema file must be classified before the
                // bounded probe reads unrelated large fields.
                return Err(de::Error::custom("schema probe complete"));
            }
        }
        let class = if duplicate {
            SchemaClass::Corrupt
        } else {
            classify_probe(schema.as_ref(), kind.as_ref(), self.expected_kind)
        };
        self.result.set(Some(class));
        Ok(class)
    }
}

fn probe_schema_stream(
    path: &Path,
    expected_kind: &str,
) -> Option<SchemaClass> {
    let Ok(file) = File::open(path) else {
        return None;
    };
    let reader = std::io::BufReader::new(file.take(MAX_SCHEMA_PROBE_BYTES));
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    let result = std::cell::Cell::new(None);
    let outcome = deserializer.deserialize_map(SchemaProbeVisitor {
        expected_kind,
        result: &result,
    });
    match result.get() {
        Some(class) => Some(class),
        None => outcome.ok(),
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
    workspace_fingerprint: &'a str,
    authority_fingerprint: &'a str,
    provider_route_fingerprint: &'a str,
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
    object.insert(
        "workspace_fingerprint".to_owned(),
        Value::from(header.workspace_fingerprint),
    );
    object.insert(
        "authority_fingerprint".to_owned(),
        Value::from(header.authority_fingerprint),
    );
    object.insert(
        "provider_route_fingerprint".to_owned(),
        Value::from(header.provider_route_fingerprint),
    );
    let encoded_items: Vec<Value> =
        items.iter().map(encode_conversation_item).collect();
    object.insert("items".to_owned(), Value::Array(encoded_items));
    serde_json::to_vec(&Value::Object(object))
        .expect("a thread document is always serializable")
}

struct ValidThread {
    created_at_ms: u64,
    workspace_fingerprint: String,
    authority_fingerprint: String,
    provider_route_fingerprint: String,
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
            "workspace_fingerprint",
            "authority_fingerprint",
            "provider_route_fingerprint",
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
    if object.get("updated_at_ms").and_then(Value::as_u64).is_none() {
        return ParsedThread::Corrupt;
    }
    let Some(workspace_fingerprint) =
        object.get("workspace_fingerprint").and_then(Value::as_str)
    else {
        return ParsedThread::Corrupt;
    };
    let Some(authority_fingerprint) =
        object.get("authority_fingerprint").and_then(Value::as_str)
    else {
        return ParsedThread::Corrupt;
    };
    let Some(provider_route_fingerprint) =
        object.get("provider_route_fingerprint").and_then(Value::as_str)
    else {
        return ParsedThread::Corrupt;
    };
    if !is_lower_hex64(workspace_fingerprint)
        || !is_lower_hex64(authority_fingerprint)
        || !is_lower_hex64(provider_route_fingerprint)
    {
        return ParsedThread::Corrupt;
    }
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
    ParsedThread::Valid(ValidThread {
        created_at_ms,
        workspace_fingerprint: workspace_fingerprint.to_owned(),
        authority_fingerprint: authority_fingerprint.to_owned(),
        provider_route_fingerprint: provider_route_fingerprint.to_owned(),
        items,
    })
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

fn encode_claim(thread_id: &str, owner_pid: u32, nonce: &str) -> Vec<u8> {
    let value = serde_json::json!({
        "schema": THREAD_SCHEMA_VERSION,
        "kind": CLAIM_KIND,
        "thread_id": thread_id,
        "owner_pid": owner_pid,
        "nonce": nonce,
    });
    serde_json::to_vec(&value).expect("a claim is always serializable")
}

struct ClaimRecord {
    thread_id: String,
    owner_pid: u32,
    nonce: String,
}

fn parse_claim(raw: &[u8]) -> Option<ClaimRecord> {
    let text = std::str::from_utf8(raw).ok()?;
    let value = serde_json::from_str::<Value>(text).ok()?;
    if !has_unique_object_keys(text) {
        return None;
    }
    let object = value.as_object()?;
    if !object_has_exact_keys(
        object,
        &["schema", "kind", "thread_id", "owner_pid", "nonce"],
    ) {
        return None;
    }
    if object.get("schema").and_then(Value::as_u64)
        != Some(THREAD_SCHEMA_VERSION)
        || object.get("kind").and_then(Value::as_str) != Some(CLAIM_KIND)
    {
        return None;
    }
    let thread_id = object.get("thread_id")?.as_str()?;
    if !is_valid_thread_id(thread_id) {
        return None;
    }
    let owner_pid = u32::try_from(object.get("owner_pid")?.as_u64()?).ok()?;
    if owner_pid == 0 {
        return None;
    }
    let nonce = object.get("nonce")?.as_str()?;
    if !is_valid_nonce(nonce) {
        return None;
    }
    Some(ClaimRecord {
        thread_id: thread_id.to_owned(),
        owner_pid,
        nonce: nonce.to_owned(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Alive,
    Dead,
    Unknown,
}

/// Observes the claim owner's liveness. Tests may inject a provable liveness
/// state because a restricted test sandbox can deny the `tasklist` child;
/// production always uses the platform check below.
fn observed_process_state(pid: u32) -> ProcessState {
    #[cfg(test)]
    if let Some(state) = TEST_PROCESS_STATE.with(std::cell::Cell::get) {
        return state;
    }
    process_state(pid)
}

#[cfg(test)]
thread_local! {
    static TEST_PROCESS_STATE: std::cell::Cell<Option<ProcessState>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(windows)]
fn process_state(pid: u32) -> ProcessState {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == std::process::id() {
        return ProcessState::Alive;
    }
    let mut program = PathBuf::from("tasklist");
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate =
            PathBuf::from(root).join("System32").join("tasklist.exe");
        if candidate.is_file() {
            program = candidate;
        }
    }
    let Ok(output) = Command::new(program)
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return ProcessState::Unknown;
    };
    if !output.status.success() {
        return ProcessState::Unknown;
    }
    let wanted = format!("\"{pid}\"");
    let found = String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',').nth(1).is_some_and(|field| field.trim() == wanted)
    });
    if found { ProcessState::Alive } else { ProcessState::Dead }
}

#[cfg(unix)]
fn process_state(pid: u32) -> ProcessState {
    use std::process::{Command, Stdio};
    if pid == std::process::id() {
        return ProcessState::Alive;
    }
    if Path::new("/proc").is_dir() {
        return match fs::symlink_metadata(format!("/proc/{pid}")) {
            Ok(_) => ProcessState::Alive,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                ProcessState::Dead
            }
            Err(_) => ProcessState::Unknown,
        };
    }
    let Ok(status) = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    else {
        return ProcessState::Unknown;
    };
    if status.success() {
        return ProcessState::Alive;
    }
    let Ok(output) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return ProcessState::Unknown;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    if output.status.success()
        && text.split_whitespace().any(|field| field == pid.to_string())
    {
        ProcessState::Alive
    } else if output.status.code() == Some(1) && text.trim().is_empty() {
        ProcessState::Dead
    } else {
        ProcessState::Unknown
    }
}

/// One open thread store bound to a workspace, authority, and provider route.
#[derive(Clone)]
pub struct ThreadStore {
    state_root: PathBuf,
    authority_dir: PathBuf,
    workspace_fingerprint: String,
    authority_fingerprint: String,
    provider_route_fingerprint: String,
    max_thread_files: usize,
    max_thread_bytes: u64,
}

impl fmt::Debug for ThreadStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ThreadStore")
            .field("state_root", &"[ABSOLUTE]")
            .field("canonical_workspace", &"[ABSOLUTE]")
            .field("authority_dir", &"[ABSOLUTE]")
            .field("workspace_fingerprint", &"[HASH]")
            .field("authority_fingerprint", &"[HASH]")
            .field("provider_route_fingerprint", &"[HASH]")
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
    /// on the first write, claim, or quarantine.
    ///
    /// # Errors
    ///
    /// Returns [`ThreadStoreError`] when a path cannot be resolved or verified,
    /// a link or reparse point is present, the store resolves inside the
    /// workspace, or a binding fingerprint is malformed.
    pub fn open(
        state_root: &Path,
        workspace_root: &Path,
        authority_fingerprint: &str,
        provider_route_fingerprint: &str,
    ) -> Result<Self, ThreadStoreError> {
        if !is_lower_hex64(authority_fingerprint)
            || !is_lower_hex64(provider_route_fingerprint)
        {
            return Err(ThreadStoreError::InvalidFingerprint);
        }
        let canonical_workspace =
            fs::canonicalize(workspace_root).map_err(|_| {
                ThreadStoreError::Unavailable(
                    "the workspace root cannot be resolved",
                )
            })?;
        let state = resolve_real_path(state_root)?;
        let workspace_fingerprint = fingerprint_of(&canonical_workspace);
        let candidate = state
            .join(THREADS_DIR)
            .join(VERSION_DIR)
            .join(&workspace_fingerprint)
            .join(authority_fingerprint);
        let authority_dir = resolve_real_path(&candidate)?;
        if state == canonical_workspace
            || state.starts_with(&canonical_workspace)
            || authority_dir == canonical_workspace
            || authority_dir.starts_with(&canonical_workspace)
        {
            return Err(ThreadStoreError::RootInsideWorkspace);
        }
        Ok(Self {
            state_root: state,
            authority_dir,
            workspace_fingerprint,
            authority_fingerprint: authority_fingerprint.to_owned(),
            provider_route_fingerprint: provider_route_fingerprint.to_owned(),
            max_thread_files: MAX_THREAD_FILES,
            max_thread_bytes: MAX_THREAD_STORE_BYTES,
        })
    }

    /// The canonical workspace fingerprint this store binds thread files to.
    pub fn workspace_fingerprint(&self) -> &str {
        &self.workspace_fingerprint
    }

    /// The effective authority fingerprint this store is scoped to.
    pub fn authority_fingerprint(&self) -> &str {
        &self.authority_fingerprint
    }

    /// The provider-route fingerprint this store binds new snapshots to.
    pub fn provider_route_fingerprint(&self) -> &str {
        &self.provider_route_fingerprint
    }

    /// The resolved authority directory (host-only absolute path).
    ///
    /// Report-safe output must never include this value.
    pub fn authority_directory(&self) -> &Path {
        &self.authority_dir
    }

    fn threads_root(&self) -> PathBuf {
        self.state_root.join(THREADS_DIR)
    }

    fn ensure_directories(&self) -> Result<(), ThreadStoreError> {
        ensure_directory_chain(&self.authority_dir, &self.threads_root())
    }

    fn thread_path(&self, thread_id: &str) -> PathBuf {
        self.authority_dir.join(format!("{thread_id}{THREAD_SUFFIX}"))
    }

    fn claim_path(&self, thread_id: &str) -> PathBuf {
        self.authority_dir.join(format!("{thread_id}{CLAIM_SUFFIX}"))
    }

    fn active_path(&self) -> PathBuf {
        self.authority_dir.join(ACTIVE_FILE)
    }

    fn quarantine(&self, source: &Path, base_name: &str) -> bool {
        let directory = self.authority_dir.join(QUARANTINE_DIR);
        if ensure_directory_chain(&directory, &self.threads_root()).is_err() {
            return false;
        }
        for _ in 0..3 {
            let target = directory
                .join(format!("{base_name}.{}.quarantined", fresh_nonce()));
            if fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            if fs::rename(source, &target).is_ok() {
                return true;
            }
        }
        false
    }

    fn quarantine_file(&self, thread_id: &str) -> bool {
        self.quarantine(
            &self.thread_path(thread_id),
            &format!("{thread_id}.json"),
        )
    }

    fn quarantine_active(&self) -> bool {
        self.quarantine(&self.active_path(), ACTIVE_FILE)
    }

    fn write_active_pointer(
        &self,
        active: &ActiveObservation,
        thread_id: &str,
    ) -> Result<String, PointerError> {
        let bytes = encode_active_pointer(thread_id);
        let staged = stage_atomic(
            &self.authority_dir,
            ACTIVE_FILE,
            ".thread-active",
            &bytes,
            Some(0o600),
        )
        .map_err(|_| PointerError::Failed)?;
        let result = match active {
            ActiveObservation::Absent => staged.commit_if_absent(),
            ActiveObservation::Digest(digest) => {
                staged.commit_if_digest(digest)
            }
            ActiveObservation::Blocked => return Err(PointerError::Blocked),
        };
        result.map_err(|failure| match failure {
            AtomicWriteFailure::TargetChanged { .. } => PointerError::Conflict,
            _ => PointerError::Failed,
        })?;
        Ok(sha256_hex(&bytes))
    }

    fn observe_active_pointer(
        &self,
        notices: &mut Vec<String>,
    ) -> (ActiveObservation, Option<String>) {
        let path = self.active_path();
        match read_file_bounded(&path, MAX_ACTIVE_POINTER_BYTES) {
            BoundedFile::Missing => (ActiveObservation::Absent, None),
            BoundedFile::Bytes(bytes) => match parse_active_pointer(&bytes) {
                ParsedActive::Valid(pointer) => {
                    let digest = sha256_hex(&bytes);
                    (
                        ActiveObservation::Digest(digest),
                        Some(pointer.thread_id),
                    )
                }
                ParsedActive::Unsupported => {
                    notices.push(NOTICE_POINTER_UNSUPPORTED.to_owned());
                    (ActiveObservation::Blocked, None)
                }
                ParsedActive::Corrupt => {
                    if self.quarantine_active() {
                        notices.push(NOTICE_POINTER_QUARANTINED.to_owned());
                        (ActiveObservation::Absent, None)
                    } else {
                        notices
                            .push(NOTICE_POINTER_QUARANTINE_FAILED.to_owned());
                        (ActiveObservation::Blocked, None)
                    }
                }
            },
            BoundedFile::TooLarge => {
                match probe_schema_stream(&path, ACTIVE_POINTER_KIND) {
                    Some(SchemaClass::Unsupported) | None => {
                        notices.push(NOTICE_POINTER_UNSUPPORTED.to_owned());
                        (ActiveObservation::Blocked, None)
                    }
                    Some(SchemaClass::Known | SchemaClass::Corrupt) => {
                        if self.quarantine_active() {
                            notices
                                .push(NOTICE_POINTER_QUARANTINED.to_owned());
                            (ActiveObservation::Absent, None)
                        } else {
                            notices.push(
                                NOTICE_POINTER_QUARANTINE_FAILED.to_owned(),
                            );
                            (ActiveObservation::Blocked, None)
                        }
                    }
                }
            }
            BoundedFile::Invalid | BoundedFile::Unreadable => {
                notices.push(NOTICE_POINTER_INVALID.to_owned());
                (ActiveObservation::Blocked, None)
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
            BoundedFile::TooLarge => {
                match probe_schema_stream(&path, THREAD_KIND) {
                    Some(SchemaClass::Unsupported) | None => {
                        LoadedThread::Unsupported
                    }
                    Some(SchemaClass::Known | SchemaClass::Corrupt) => {
                        LoadedThread::Corrupt
                    }
                }
            }
            BoundedFile::Bytes(bytes) => {
                let digest = sha256_hex(&bytes);
                match parse_thread(&bytes, thread_id) {
                    ParsedThread::Valid(valid) => {
                        LoadedThread::Valid(LoadedThreadData {
                            valid,
                            raw_digest: digest,
                        })
                    }
                    ParsedThread::Unsupported => LoadedThread::Unsupported,
                    ParsedThread::Corrupt => LoadedThread::Corrupt,
                }
            }
        }
    }

    fn acquire_claim(
        &self,
        thread_id: &str,
        notices: &mut Vec<String>,
    ) -> Result<ThreadClaim, ()> {
        if self.ensure_directories().is_err() {
            notices.push(NOTICE_CLAIM_WRITE.to_owned());
            return Err(());
        }
        let path = self.claim_path(thread_id);
        let mut attempt = 0u8;
        loop {
            match read_file_bounded(&path, MAX_CLAIM_BYTES) {
                BoundedFile::Missing => {
                    match create_claim_file(&path, thread_id) {
                        Ok(nonce) => {
                            return Ok(ThreadClaim {
                                thread_id: thread_id.to_owned(),
                                nonce,
                                path,
                            });
                        }
                        Err(CreateClaimError::AlreadyExists) => {
                            if attempt >= 1 {
                                notices.push(NOTICE_CLAIM_INVALID.to_owned());
                                return Err(());
                            }
                            attempt += 1;
                            continue;
                        }
                        Err(CreateClaimError::Other) => {
                            notices.push(NOTICE_CLAIM_WRITE.to_owned());
                            return Err(());
                        }
                    }
                }
                BoundedFile::Bytes(bytes) => {
                    let Some(record) = parse_claim(&bytes) else {
                        notices.push(NOTICE_CLAIM_INVALID.to_owned());
                        return Err(());
                    };
                    if record.thread_id != thread_id {
                        notices.push(NOTICE_CLAIM_INVALID.to_owned());
                        return Err(());
                    }
                    match observed_process_state(record.owner_pid) {
                        ProcessState::Alive | ProcessState::Unknown => {
                            notices.push(NOTICE_IN_USE.to_owned());
                            return Err(());
                        }
                        ProcessState::Dead => {
                            if attempt >= 1 {
                                notices.push(NOTICE_IN_USE.to_owned());
                                return Err(());
                            }
                            match read_file_bounded(&path, MAX_CLAIM_BYTES) {
                                BoundedFile::Bytes(latest)
                                    if latest == bytes =>
                                {
                                    if fs::remove_file(&path).is_err() {
                                        notices.push(
                                            NOTICE_CLAIM_STALE_UNMOVED
                                                .to_owned(),
                                        );
                                        return Err(());
                                    }
                                }
                                _ => {
                                    notices.push(NOTICE_IN_USE.to_owned());
                                    return Err(());
                                }
                            }
                            attempt += 1;
                            continue;
                        }
                    }
                }
                BoundedFile::Invalid
                | BoundedFile::Unreadable
                | BoundedFile::TooLarge => {
                    notices.push(NOTICE_CLAIM_INVALID.to_owned());
                    return Err(());
                }
            }
        }
    }

    fn plan_capacity(&self, current_id: &str, new_bytes: u64) -> CapacityPlan {
        let Ok(entries) = fs::read_dir(&self.authority_dir) else {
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
            if fs::symlink_metadata(self.claim_path(id)).is_ok() {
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
            if valid.workspace_fingerprint != self.workspace_fingerprint
                || valid.authority_fingerprint != self.authority_fingerprint
            {
                continue;
            }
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

struct LoadedThreadData {
    valid: ValidThread,
    raw_digest: String,
}

enum LoadedThread {
    Missing,
    Invalid,
    Unsupported,
    Corrupt,
    Valid(LoadedThreadData),
}

#[derive(Clone, PartialEq, Eq)]
enum ActiveObservation {
    Absent,
    Digest(String),
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerError {
    Blocked,
    Conflict,
    Failed,
}

struct ThreadClaim {
    thread_id: String,
    nonce: String,
    path: PathBuf,
}

enum CreateClaimError {
    AlreadyExists,
    Other,
}

fn create_claim_file(
    path: &Path,
    thread_id: &str,
) -> Result<String, CreateClaimError> {
    let nonce = fresh_nonce();
    let bytes = encode_claim(thread_id, std::process::id(), &nonce);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            let written =
                file.write_all(&bytes).and_then(|()| file.sync_all());
            if written.is_err() {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(CreateClaimError::Other);
            }
            Ok(nonce)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            Err(CreateClaimError::AlreadyExists)
        }
        Err(_) => Err(CreateClaimError::Other),
    }
}

fn release_claim(claim: &ThreadClaim) {
    let BoundedFile::Bytes(bytes) =
        read_file_bounded(&claim.path, MAX_CLAIM_BYTES)
    else {
        return;
    };
    let Some(record) = parse_claim(&bytes) else {
        return;
    };
    if record.thread_id == claim.thread_id && record.nonce == claim.nonce {
        let _ = fs::remove_file(&claim.path);
    }
}

struct CurrentThread {
    id: String,
    claim: Option<ThreadClaim>,
    saved_digest: Option<String>,
    created_at_ms: Option<u64>,
    active_points_current: bool,
}

/// One live thread writer bound to a store.
///
/// Dropping the session releases its own claim when the claim file still
/// names the same thread and nonce. The active pointer and saved thread files
/// remain; claims are advisory, not an OS lock.
pub struct ThreadSession {
    store: ThreadStore,
    current: CurrentThread,
    active: ActiveObservation,
    resumed_history: Option<Vec<ConversationItem>>,
}

impl ThreadSession {
    /// Resume the active thread when it is compatible and claimable.
    ///
    /// Returns the session (which starts fresh when nothing can be resumed)
    /// and path-free startup notices explaining any corrupt, unsupported,
    /// mismatched, or in-use state. A compatible resumed thread returns its
    /// validated provider-visible items through
    /// [`ThreadSession::resumed_history`].
    pub fn resume(store: ThreadStore) -> (Self, Vec<String>) {
        let mut notices = Vec::new();
        let (active, active_id) = store.observe_active_pointer(&mut notices);
        if let Some(thread_id) = active_id {
            match store.load_thread(&thread_id) {
                LoadedThread::Valid(data) => {
                    let valid = data.valid;
                    if valid.workspace_fingerprint
                        != store.workspace_fingerprint
                        || valid.authority_fingerprint
                            != store.authority_fingerprint
                    {
                        if store.quarantine_file(&thread_id) {
                            notices.push(NOTICE_THREAD_QUARANTINED.to_owned());
                        } else {
                            notices.push(
                                NOTICE_THREAD_QUARANTINE_FAILED.to_owned(),
                            );
                        }
                    } else if valid.provider_route_fingerprint
                        != store.provider_route_fingerprint
                    {
                        notices.push(NOTICE_ROUTE_MISMATCH.to_owned());
                    } else {
                        if let Ok(claim) =
                            store.acquire_claim(&thread_id, &mut notices)
                        {
                            let history = valid.items;
                            let session = Self {
                                store,
                                current: CurrentThread {
                                    id: thread_id,
                                    claim: Some(claim),
                                    saved_digest: Some(data.raw_digest),
                                    created_at_ms: Some(valid.created_at_ms),
                                    active_points_current: true,
                                },
                                active,
                                resumed_history: Some(history),
                            };
                            return (session, notices);
                        }
                    }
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
                LoadedThread::Corrupt => {
                    if store.quarantine_file(&thread_id) {
                        notices.push(NOTICE_THREAD_QUARANTINED.to_owned());
                    } else {
                        notices
                            .push(NOTICE_THREAD_QUARANTINE_FAILED.to_owned());
                    }
                }
            }
        }
        let session = Self {
            store,
            current: CurrentThread {
                id: fresh_thread_id(),
                claim: None,
                saved_digest: None,
                created_at_ms: None,
                active_points_current: false,
            },
            active,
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

    /// Rebind future snapshots to the live provider-route fingerprint.
    ///
    /// `/reload` can change the effective endpoint without restarting the
    /// session. The next save then stamps the live route instead of the
    /// startup route, so a snapshot generated on the new endpoint can never
    /// later resume under the old endpoint and the new endpoint can resume its
    /// own saved thread. Returns whether a well-formed fingerprint was applied.
    pub fn update_provider_route(
        &mut self,
        provider_route_fingerprint: &str,
    ) -> bool {
        if !is_lower_hex64(provider_route_fingerprint) {
            return false;
        }
        self.store.provider_route_fingerprint =
            provider_route_fingerprint.to_owned();
        true
    }

    /// Save one settled turn's provider-visible history.
    ///
    /// The snapshot is validated, serialized, credential-scanned, checked
    /// against the retention quota, staged with mode 0600, and committed with
    /// the observed-digest compare-and-swap (or absence check for a new
    /// thread). Any refusal keeps the previous snapshot and returns path-free
    /// notices; the in-memory conversation is unaffected.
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
            workspace_fingerprint: &self.store.workspace_fingerprint,
            authority_fingerprint: &self.store.authority_fingerprint,
            provider_route_fingerprint: &self.store.provider_route_fingerprint,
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
        let is_new = self.current.saved_digest.is_none();
        let file_name = format!("{}.json", self.current.id);
        let temp_stem = format!(".thread-{}", self.current.id);
        let staged = match stage_atomic(
            &self.store.authority_dir,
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
        if self.current.claim.is_none() {
            match self.store.acquire_claim(&self.current.id, &mut notices) {
                Ok(claim) => self.current.claim = Some(claim),
                Err(()) => {
                    return ThreadSaveOutcome { saved: false, notices };
                }
            }
        }
        let committed = match (&self.current.saved_digest, is_new) {
            (Some(digest), false) => staged.commit_if_digest(digest),
            _ => staged.commit_if_absent(),
        };
        match committed {
            Ok(()) => {}
            Err(AtomicWriteFailure::TargetChanged { .. }) => {
                notices.push(NOTICE_SAVE_CONFLICT.to_owned());
                return ThreadSaveOutcome { saved: false, notices };
            }
            Err(_) => {
                notices.push(NOTICE_SAVE_FAILED.to_owned());
                return ThreadSaveOutcome { saved: false, notices };
            }
        }
        // Evictions are planned before staging but performed only after the
        // replacement is committed: a staging or CAS failure must not destroy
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
        self.current.saved_digest = Some(sha256_hex(&bytes));
        self.current.created_at_ms = Some(created_at_ms);
        if !self.current.active_points_current {
            match self.active.clone() {
                ActiveObservation::Blocked => {}
                observation => match self
                    .store
                    .write_active_pointer(&observation, &self.current.id)
                {
                    Ok(digest) => {
                        self.active = ActiveObservation::Digest(digest);
                        self.current.active_points_current = true;
                    }
                    Err(PointerError::Conflict) => {
                        notices.push(NOTICE_POINTER_CONFLICT.to_owned());
                    }
                    Err(PointerError::Failed) => {
                        notices.push(NOTICE_POINTER_FAILED.to_owned());
                    }
                    Err(PointerError::Blocked) => {}
                },
            }
        }
        ThreadSaveOutcome { saved: true, notices }
    }

    /// Switch to a new thread for `/new`, moving the active pointer first.
    ///
    /// On success the old claim is released, the active pointer already names
    /// the new thread, and an empty snapshot is attempted so quitting does not
    /// resurrect the old conversation. If the pointer cannot be moved (for
    /// example a compare-and-swap conflict), `started` is false and the caller
    /// must keep the existing conversation. A pointer in an unsupported or
    /// unreadable state is left untouched and never overwritten; the switch is
    /// still allowed because that pointer cannot resume an older thread.
    pub fn start_new_thread(&mut self, now_ms: u64) -> ThreadNewOutcome {
        let mut notices = Vec::new();
        let new_id = fresh_thread_id();
        let pointer_written = match self.active.clone() {
            ActiveObservation::Blocked => {
                notices.push(NOTICE_POINTER_BLOCKED_START.to_owned());
                false
            }
            observation => {
                if self.store.ensure_directories().is_err() {
                    notices.push(NOTICE_POINTER_FAILED.to_owned());
                    return ThreadNewOutcome { started: false, notices };
                }
                match self.store.write_active_pointer(&observation, &new_id) {
                    Ok(digest) => {
                        self.active = ActiveObservation::Digest(digest);
                        true
                    }
                    Err(PointerError::Conflict) => {
                        notices.push(NOTICE_POINTER_CONFLICT.to_owned());
                        return ThreadNewOutcome { started: false, notices };
                    }
                    Err(PointerError::Failed) | Err(PointerError::Blocked) => {
                        notices.push(NOTICE_POINTER_FAILED.to_owned());
                        return ThreadNewOutcome { started: false, notices };
                    }
                }
            }
        };
        if let Some(claim) = self.current.claim.take() {
            release_claim(&claim);
        }
        self.current = CurrentThread {
            id: new_id,
            claim: None,
            saved_digest: None,
            created_at_ms: None,
            active_points_current: pointer_written,
        };
        let save = self.save_snapshot(&[], now_ms);
        notices.extend(save.notices);
        ThreadNewOutcome { started: true, notices }
    }
}

impl Drop for ThreadSession {
    fn drop(&mut self) {
        if let Some(claim) = self.current.claim.take() {
            release_claim(&claim);
        }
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
    authority_fingerprint: &str,
    provider_route_fingerprint: &str,
) -> (Option<ThreadSession>, Vec<String>) {
    match ThreadStore::open(
        state_root,
        workspace_root,
        authority_fingerprint,
        provider_route_fingerprint,
    ) {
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
    use siralos_core::tool::CapabilityId;
    use siralos_core::tool::permission::{
        PathGrant, PermissionPolicy, PermissionRule, PolicyRule, ReadPolicy,
        ReadRule, ReadRuleScope,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;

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
            ThreadStore::open(
                &self.state,
                &self.workspace,
                &"a".repeat(64),
                &"b".repeat(64),
            )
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
        store: &ThreadStore,
        id: &str,
        created_at_ms: u64,
        items: &[ConversationItem],
    ) -> Vec<u8> {
        encode_thread(
            &ThreadHeader {
                thread_id: id,
                workspace_fingerprint: &store.workspace_fingerprint,
                authority_fingerprint: &store.authority_fingerprint,
                provider_route_fingerprint: &store.provider_route_fingerprint,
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

    fn write_claim(store: &ThreadStore, id: &str, pid: u32, nonce: &str) {
        store.ensure_directories().expect("store directories");
        fs::write(store.claim_path(id), encode_claim(id, pid, nonce))
            .expect("claim write");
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
        let bytes = thread_bytes(&store, "thread-one", 100, &items);
        assert!(bytes.len() < MAX_THREAD_FILE_BYTES);
        let parsed = parse_thread(&bytes, "thread-one");
        match parsed {
            ParsedThread::Valid(valid) => {
                assert_eq!(valid.items, items);
                assert_eq!(valid.created_at_ms, 100);
                assert_eq!(
                    valid.workspace_fingerprint,
                    store.workspace_fingerprint
                );
                assert_eq!(
                    valid.authority_fingerprint,
                    store.authority_fingerprint
                );
                assert_eq!(
                    valid.provider_route_fingerprint,
                    store.provider_route_fingerprint
                );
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
    fn corrupt_and_oversized_known_threads_are_quarantined_unknown_is_left_in_place()
     {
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

        // A corrupt known-schema thread is quarantined, never deleted.
        let scratch = Scratch::new("quarantine");
        let store = scratch.store();
        store.ensure_directories().expect("dirs");
        let corrupt = b"{\"schema\":1,\"kind\":\"siralos-conversation-thread\",\"thread_id\":\"broken\"}";
        fs::write(store.thread_path("broken"), corrupt)
            .expect("write corrupt");
        write_active(&store, "broken");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(!store.thread_path("broken").exists());
        let quarantine_dir = store.authority_directory().join(QUARANTINE_DIR);
        let quarantined: Vec<_> = fs::read_dir(&quarantine_dir)
            .expect("quarantine directory")
            .flatten()
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            fs::read(quarantined[0].path()).expect("quarantine bytes"),
            corrupt
        );
        assert!(store.active_path().exists());
        assert!(notices.iter().any(|notice| notice.contains("quarantined")));
        drop(session);

        // A corrupt active pointer is quarantined too; no fallback to an older thread.
        let scratch = Scratch::new("active-corrupt");
        let store = scratch.store();
        write_thread(&store, "older", 100, &simple_items());
        store.ensure_directories().expect("dirs");
        fs::write(store.active_path(), b"not json").expect("corrupt pointer");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(!store.active_path().exists());
        assert!(notices.iter().any(|notice| notice.contains("pointer")));
        drop(session);

        // An oversized known-schema thread is quarantined.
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
        assert!(!store.thread_path("huge1").exists());
        assert!(notices.iter().any(|notice| notice.contains("quarantined")));
        drop(session);

        // A >64 MiB newer-schema file is classified before the probe cap is
        // consumed and is left in place, not quarantined.
        let scratch = Scratch::new("oversized-newer");
        let store = scratch.store();
        store.ensure_directories().expect("dirs");
        let mut file = File::create(store.thread_path("newer-huge"))
            .expect("create newer-huge");
        file.write_all(
            b"{\"schema\":2,\"kind\":\"siralos-conversation-thread\",\"items\":\"",
        )
        .expect("prefix");
        file.set_len(MAX_SCHEMA_PROBE_BYTES + 1024).expect("sparse size");
        drop(file);
        write_active(&store, "newer-huge");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(store.thread_path("newer-huge").exists());
        assert!(!store.authority_directory().join(QUARANTINE_DIR).exists());
        assert!(notices.iter().any(|notice| notice.contains("unsupported")));
        drop(session);

        // A >64 MiB file whose schema cannot be determined by the bounded
        // probe is also left in place rather than quarantined.
        let scratch = Scratch::new("oversized-indeterminate");
        let store = scratch.store();
        store.ensure_directories().expect("dirs");
        let mut file = File::create(store.thread_path("unknown-huge"))
            .expect("create unknown-huge");
        file.write_all(b"{\"padding\":\"").expect("prefix");
        file.set_len(MAX_SCHEMA_PROBE_BYTES + 1024).expect("sparse size");
        drop(file);
        write_active(&store, "unknown-huge");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(store.thread_path("unknown-huge").exists());
        assert!(!store.authority_directory().join(QUARANTINE_DIR).exists());
        assert!(notices.iter().any(|notice| notice.contains("unsupported")));
        drop(session);
    }

    #[test]
    fn cas_conflict_and_write_failure_leave_previous_snapshot() {
        let scratch = Scratch::new("cas");
        let store = scratch.store();
        let (mut session, notices) = ThreadSession::resume(store.clone());
        assert!(notices.is_empty());
        let first = session.save_snapshot(&simple_items(), 100);
        assert!(first.saved);
        let id = session.thread_id().to_owned();
        let path = store.thread_path(&id);
        let previous = fs::read(&path).expect("first snapshot");
        let previous_active =
            fs::read(store.active_path()).expect("active pointer");
        fs::write(&path, b"someone else").expect("external write");
        let conflict = session.save_snapshot(&simple_items(), 200);
        assert!(!conflict.saved);
        assert!(
            conflict
                .notices
                .iter()
                .any(|notice| notice.contains("changed on disk"))
        );
        assert_eq!(fs::read(&path).expect("external kept"), b"someone else");
        assert_eq!(
            fs::read(store.active_path()).expect("active kept"),
            previous_active
        );
        drop(session);
        assert_eq!(previous, thread_bytes(&store, &id, 100, &simple_items()));

        // A write failure (the authority directory is replaced by a regular
        // file) refuses the save and leaves the previous snapshot bytes intact
        // in the moved snapshot directory.
        let scratch = Scratch::new("write-failure");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let previous = fs::read(store.thread_path(&id)).expect("snapshot");
        let authority = store.authority_directory().to_path_buf();
        let moved = scratch.root.join("moved-authority");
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
    fn claim_contention_live_dead_and_invalid_claims_are_handled_conservatively()
     {
        let scratch = Scratch::new("claims");
        let store = scratch.store();
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        drop(session);
        assert!(
            !store.claim_path(&id).exists(),
            "drop releases its own claim"
        );
        assert!(store.active_path().exists());

        // Live owner: never resume, never delete the claim.
        write_claim(&store, &id, std::process::id(), "live-nonce");
        let live_claim = fs::read(store.claim_path(&id)).expect("live claim");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(
            notices.iter().any(|notice| notice.contains("already in use"))
        );
        assert_eq!(
            fs::read(store.claim_path(&id)).expect("claim kept"),
            live_claim
        );
        drop(session);

        // Uploaded stale claim: provably dead owner is removed, then claimed.
        fs::remove_file(store.claim_path(&id)).expect("remove live claim");
        write_claim(&store, &id, u32::MAX, "dead-nonce");
        TEST_PROCESS_STATE.with(|state| state.set(Some(ProcessState::Dead)));
        let (session, notices) = ThreadSession::resume(store.clone());
        TEST_PROCESS_STATE.with(|state| state.set(None));
        assert_eq!(session.resumed_history(), Some(simple_items().as_slice()));
        assert!(
            !notices.iter().any(|notice| notice.contains("already in use"))
        );
        let record =
            parse_claim(&fs::read(store.claim_path(&id)).expect("new claim"))
                .expect("claim parses");
        assert_eq!(record.owner_pid, std::process::id());
        assert_ne!(record.nonce, "dead-nonce");
        drop(session);
        assert!(!store.claim_path(&id).exists());

        // Unverifiable owners conservatively block resume and keep the claim.
        write_claim(&store, &id, u32::MAX, "unknown-nonce");
        TEST_PROCESS_STATE
            .with(|state| state.set(Some(ProcessState::Unknown)));
        let (session, notices) = ThreadSession::resume(store.clone());
        TEST_PROCESS_STATE.with(|state| state.set(None));
        assert!(session.resumed_history().is_none());
        assert!(
            notices.iter().any(|notice| notice.contains("already in use"))
        );
        assert!(store.claim_path(&id).exists());
        drop(session);
        fs::remove_file(store.claim_path(&id)).expect("remove unknown claim");

        // Invalid/unreadable claim: never deleted, never resume.
        fs::write(store.claim_path(&id), b"not-a-claim")
            .expect("invalid claim");
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(session.resumed_history().is_none());
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("claim is unreadable"))
        );
        assert_eq!(
            fs::read(store.claim_path(&id)).expect("invalid kept"),
            b"not-a-claim"
        );
        drop(session);
    }

    #[test]
    fn retention_evicts_oldest_unclaimed_and_refuses_when_protected_files_fill_quota()
     {
        // Count quota: 3 old valid unclaimed threads, new thread evicts oldest.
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

        // Protected files: unsupported, invalid, and claimed threads are never
        // evicted; with only protected files the new save is refused.
        let scratch = Scratch::new("retention-protected");
        let mut store = scratch.store();
        store.max_thread_files = 3;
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
        write_thread(&store, "claimed2", 300, &simple_items());
        write_claim(&store, "claimed2", std::process::id(), "claim-nonce");
        let before: Vec<Vec<u8>> = ["future2", "bad2", "claimed2"]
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
        for (index, id) in ["future2", "bad2", "claimed2"].iter().enumerate() {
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
    fn a_failed_cas_does_not_evict_retention_candidates() {
        let scratch = Scratch::new("retention-cas");
        let mut store = scratch.store();
        store.max_thread_files = 2;
        store.max_thread_bytes = 1_000_000;
        let (mut session, _) = ThreadSession::resume(store.clone());
        let id = session.thread_id().to_owned();
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        write_thread(&store, "t2", 50, &simple_items());
        let t2 = fs::read(store.thread_path("t2")).expect("t2");
        let current_bytes = fs::metadata(store.thread_path(&id))
            .expect("current snapshot")
            .len();
        session.store.max_thread_bytes =
            current_bytes.saturating_add(t2.len() as u64).saturating_add(1);
        // A larger replacement needs the older t2 evicted, but the current
        // thread changed on disk and its compare-and-swap must fail.
        fs::write(store.thread_path(&id), b"external")
            .expect("external change");
        let larger = vec![
            ConversationItem::UserMessage { content: "x".repeat(200) },
            ConversationItem::AssistantMessage { content: "y".repeat(200) },
        ];
        let outcome = session.save_snapshot(&larger, 200);
        assert!(!outcome.saved);
        assert!(
            outcome
                .notices
                .iter()
                .any(|notice| notice.contains("changed on disk")),
            "{:?}",
            outcome.notices
        );
        assert_eq!(
            fs::read(store.thread_path("t2")).expect("t2 must survive"),
            t2
        );
        drop(session);
    }

    #[test]
    fn store_rejects_workspace_containment_and_path_links() {
        let scratch = Scratch::new("paths");
        let inside = scratch.workspace.join("state-inside");
        let err = ThreadStore::open(
            &inside,
            &scratch.workspace,
            &"a".repeat(64),
            &"b".repeat(64),
        )
        .expect_err("inside workspace refused");
        assert!(matches!(err, ThreadStoreError::RootInsideWorkspace));
        assert!(matches!(
            ThreadStore::open(
                &scratch.state,
                &scratch.workspace,
                "not-a-fingerprint",
                &"b".repeat(64)
            ),
            Err(ThreadStoreError::InvalidFingerprint)
        ));
        #[cfg(unix)]
        {
            let link = scratch.root.join("linked-state");
            std::os::unix::fs::symlink(&scratch.state, &link)
                .expect("symlink");
            let err = ThreadStore::open(
                &link,
                &scratch.workspace,
                &"a".repeat(64),
                &"b".repeat(64),
            )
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
        let authority = store.authority_directory();
        let expected_dirs = [
            scratch.state.join("threads"),
            scratch.state.join("threads").join("v1"),
            scratch
                .state
                .join("threads")
                .join("v1")
                .join(&store.workspace_fingerprint),
            authority.to_path_buf(),
        ];
        for directory in expected_dirs {
            let mode = fs::metadata(&directory)
                .expect("dir metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{directory:?}");
        }
        for file in [
            store.active_path(),
            store.thread_path(&id),
            store.claim_path(&id),
        ] {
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
    fn metadata_has_no_raw_paths_endpoint_credential_or_workspace_path() {
        let scratch = Scratch::new("metadata");
        let authority = authority_fingerprint(
            false,
            &PermissionPolicy::from_rules([PolicyRule {
                capability: CapabilityId::parse("workspace.read")
                    .expect("cap"),
                rule: PermissionRule::Allow,
            }]),
            &ReadPolicy::new(
                PermissionRule::Allow,
                [ReadRule {
                    path: WorkspaceRelativePath::parse("private/notes.txt")
                        .expect("path"),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Deny,
                }],
            ),
            &PathGrant::none(),
        );
        let route = provider_route_fingerprint(
            "generic",
            Some("https://secret.example/v1"),
        );
        assert_eq!(route.len(), 64);
        assert!(!route.contains("secret.example"));
        assert_ne!(
            route,
            provider_route_fingerprint(
                "generic",
                Some("https://other.example/v1")
            )
        );
        assert_ne!(
            route,
            provider_route_fingerprint(
                "other",
                Some("https://secret.example/v1")
            )
        );
        let store = ThreadStore::open(
            &scratch.state,
            &scratch.workspace,
            &authority,
            &route,
        )
        .expect("store opens");
        let (mut session, _) = ThreadSession::resume(store.clone());
        assert!(session.save_snapshot(&simple_items(), 100).saved);
        let id = session.thread_id().to_owned();
        let secret = "key:super-secret-value";
        let workspace_text = scratch.workspace.to_string_lossy().into_owned();
        let state_text = scratch.state.to_string_lossy().into_owned();
        for path in [
            store.thread_path(&id),
            store.active_path(),
            store.claim_path(&id),
        ] {
            let text = fs::read_to_string(&path).expect("utf8 metadata");
            assert!(
                !text.contains(&workspace_text),
                "workspace path in {path:?}"
            );
            assert!(!text.contains(&state_text), "state path in {path:?}");
            assert!(!text.contains("secret.example"), "endpoint in {path:?}");
            assert!(!text.contains(secret), "credential in {path:?}");
            assert!(
                !text.contains("private/notes.txt"),
                "read rule path in {path:?}"
            );
        }
        drop(session);
    }

    #[test]
    fn demand_only_resume_creates_nothing_and_route_mismatch_is_not_quarantined()
     {
        let scratch = Scratch::new("demand-only");
        let store = scratch.store();
        let authority_dir = store.authority_directory().to_path_buf();
        let (session, notices) = ThreadSession::resume(store.clone());
        assert!(notices.is_empty());
        assert!(session.resumed_history().is_none());
        drop(session);
        assert!(
            !authority_dir.exists(),
            "opening and quitting with no saved turn creates no store or empty thread"
        );

        write_thread(&store, "route-thread", 100, &simple_items());
        write_active(&store, "route-thread");
        let other_route = ThreadStore::open(
            &scratch.state,
            &scratch.workspace,
            &store.authority_fingerprint,
            &"c".repeat(64),
        )
        .expect("other route store");
        let (session, notices) = ThreadSession::resume(other_route);
        assert!(session.resumed_history().is_none());
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("different provider route"))
        );
        assert!(store.thread_path("route-thread").exists());
        assert!(!authority_dir.join(QUARANTINE_DIR).exists());
        drop(session);
    }

    #[test]
    fn thread_ids_cannot_collide_with_the_active_pointer_name() {
        assert!(!is_valid_thread_id("active"));
        assert!(is_valid_thread_id("th_0123456789abcdef0123456789abcdef"));
        assert!(!is_valid_thread_id("../escape"));
        assert!(!is_valid_thread_id("a/b"));
    }

    #[test]
    fn authority_fingerprint_binds_scope_policy_read_rules_and_edit_grant() {
        let policy = PermissionPolicy::from_rules([PolicyRule {
            capability: CapabilityId::parse("workspace.read").expect("cap"),
            rule: PermissionRule::Allow,
        }]);
        let read_all = ReadPolicy::allow_all();
        let no_edit = PathGrant::none();
        let base = authority_fingerprint(false, &policy, &read_all, &no_edit);
        assert_ne!(
            base,
            authority_fingerprint(true, &policy, &read_all, &no_edit)
        );
        let denied_policy = PermissionPolicy::from_rules([PolicyRule {
            capability: CapabilityId::parse("workspace.read").expect("cap"),
            rule: PermissionRule::Deny,
        }]);
        assert_ne!(
            base,
            authority_fingerprint(false, &denied_policy, &read_all, &no_edit)
        );
        let narrowed_read = ReadPolicy::new(
            PermissionRule::Deny,
            [ReadRule {
                path: WorkspaceRelativePath::parse("public").expect("path"),
                scope: ReadRuleScope::Folder,
                rule: PermissionRule::Allow,
            }],
        );
        assert_ne!(
            base,
            authority_fingerprint(false, &policy, &narrowed_read, &no_edit)
        );
        let edit =
            PathGrant::from_files([
                WorkspaceRelativePath::parse("one.txt").expect("path")
            ]);
        assert_ne!(
            base,
            authority_fingerprint(false, &policy, &read_all, &edit)
        );
    }
}
