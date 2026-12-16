//! Durable record of the last failed self build and its provider-safe tail.
//!
//! A failed `siralos self build` writes one bounded, sanitized record under
//! the trusted state directory at `<state>/self/last-failure.json`, independent
//! of the run stage. The next composed session reads it once at startup and
//! turns it into one bounded untrusted context segment, so the following
//! session can see why the build failed, edit the source, and rebuild.
//! A successful build or `siralos self failure --clear` removes the record.
//!
//! Compiler output is untrusted and reaches the provider, so the tail is
//! sanitized before it is stored and again before it is read: absolute paths,
//! drive and UNC prefixes, home/registry/cache paths, and environment
//! references or values are replaced while workspace-relative `file:line`
//! locations survive.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use siralos_core::language::sanitize_control_characters;

/// File name of the durable last-failure record under `<state>/self/`.
pub const LAST_FAILURE_FILE: &str = "last-failure.json";

/// The human-readable failure log written beside the durable record: the
/// summary plus the raw compiler tail, kept as emitted (host paths included)
/// for the user who opens the file, never for the provider.
pub const LAST_FAILURE_LOG_FILE: &str = "last-failure.log";
/// Directory under the trusted state directory that owns self-build state.
const SELF_STATE_DIR: &str = "self";
/// Schema version of the last-failure document.
pub const SELF_FAILURE_SCHEMA: u64 = 1;
/// Maximum total serialized size of the last-failure record.
pub const MAX_SELF_FAILURE_RECORD_BYTES: usize = 4096;
/// Maximum byte length of the sanitized compiler tail stored in the record.
pub const MAX_SELF_FAILURE_TAIL_BYTES: usize = 2048;
/// Maximum byte length of the failure context segment.
pub const MAX_SELF_FAILURE_SEGMENT_BYTES: usize = 3072;
/// Stable segment id of the injected failure context.
pub const SELF_FAILURE_SEGMENT_ID: &str = "self-build-failure";

/// Marker prefixed when earlier compiler output was dropped to fit the bound.
const TAIL_OMITTED_MARKER: &str = "[... earlier build output omitted ...]\n";
/// Replacement for one removed path.
const PATH_MARKER: &str = "<path>";
/// Replacement for one removed environment reference or value.
const ENV_MARKER: &str = "<env>";
/// Maximum bytes kept for the run id field.
const MAX_RUN_ID_BYTES: usize = 128;
/// Maximum bytes kept for one fixed metadata field.
const MAX_FIELD_BYTES: usize = 256;
/// Maximum bytes kept for the optional artifact version.
const MAX_VERSION_BYTES: usize = 64;

/// Why one durable last-failure record operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfFailureRecordError {
    /// The record could not be serialized within its bound or written.
    WriteFailed,
    /// The record exists but could not be safely read or parsed.
    ReadFailed,
    /// The record exists but could not be removed.
    ClearFailed,
}

impl std::fmt::Display for SelfFailureRecordError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::WriteFailed => formatter
                .write_str("the last-failure record could not be written"),
            Self::ReadFailed => formatter
                .write_str("the last-failure record could not be read"),
            Self::ClearFailed => formatter
                .write_str("the last-failure record could not be cleared"),
        }
    }
}

impl std::error::Error for SelfFailureRecordError {}

/// One durable record of the last failed self build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfBuildFailureRecord {
    schema: u64,
    run_id: String,
    step: String,
    code: String,
    detail: String,
    artifact_version: Option<String>,
    tail: Option<String>,
}

impl SelfBuildFailureRecord {
    /// Build one bounded, sanitized record from the failure's fields.
    ///
    /// The tail is the raw compiler stderr tail; it is sanitized and bounded
    /// to [`MAX_SELF_FAILURE_TAIL_BYTES`]. Metadata fields are control-
    /// sanitized and bounded, and the fixed detail stays verbatim.
    #[must_use]
    pub fn new(
        run_id: &str,
        step: &str,
        code: &str,
        detail: &str,
        artifact_version: Option<&str>,
        raw_tail: Option<&[u8]>,
    ) -> Self {
        let tail = raw_tail.map(|bytes| {
            let lossy = String::from_utf8_lossy(bytes);
            let sanitized = sanitize_build_tail(&lossy);
            bound_tail(&sanitized, MAX_SELF_FAILURE_TAIL_BYTES)
        });
        Self {
            schema: SELF_FAILURE_SCHEMA,
            run_id: sanitize_metadata_field(run_id, MAX_RUN_ID_BYTES),
            step: sanitize_metadata_field(step, MAX_FIELD_BYTES),
            code: sanitize_metadata_field(code, MAX_FIELD_BYTES),
            detail: sanitize_metadata_field(detail, MAX_FIELD_BYTES),
            artifact_version: artifact_version
                .map(|value| sanitize_version_field(value, MAX_VERSION_BYTES)),
            tail,
        }
    }

    /// The schema version of this record.
    #[must_use]
    pub fn schema(&self) -> u64 {
        self.schema
    }

    /// The run id of the failed build.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The first failing step.
    #[must_use]
    pub fn step(&self) -> &str {
        &self.step
    }

    /// The typed failure code.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The fixed, path-free detail phrase.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// The artifact version, when the build had reached that point.
    #[must_use]
    pub fn artifact_version(&self) -> Option<&str> {
        self.artifact_version.as_deref()
    }

    /// The sanitized, bounded compiler error tail, when one was recorded.
    #[must_use]
    pub fn tail(&self) -> Option<&str> {
        self.tail.as_deref()
    }

    fn document(&self) -> Value {
        json!({
            "schema": self.schema,
            "run_id": self.run_id,
            "step": self.step,
            "code": self.code,
            "detail": self.detail,
            "artifact_version": self.artifact_version,
            "tail": self.tail,
        })
    }

    /// Serialize compactly, shrinking only the tail until the total fits.
    fn encoded_bounded(&self) -> Option<Vec<u8>> {
        let mut tail = self.tail.clone();
        loop {
            let candidate = Self {
                schema: self.schema,
                run_id: self.run_id.clone(),
                step: self.step.clone(),
                code: self.code.clone(),
                detail: self.detail.clone(),
                artifact_version: self.artifact_version.clone(),
                tail: tail.clone(),
            };
            let bytes = serde_json::to_vec(&candidate.document()).ok()?;
            if bytes.len() <= MAX_SELF_FAILURE_RECORD_BYTES {
                return Some(bytes);
            }
            let current = tail.as_deref()?;
            if current.is_empty() {
                return None;
            }
            let overflow = bytes.len() - MAX_SELF_FAILURE_RECORD_BYTES;
            let keep = current.len().saturating_sub(overflow.max(1));
            tail = Some(suffix_utf8(current, keep).to_owned());
        }
    }

    /// Parse one stored document, re-sanitizing its tail for this process.
    fn from_document(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("schema")?.as_u64()? != SELF_FAILURE_SCHEMA {
            return None;
        }
        let run_id = object.get("run_id")?.as_str()?;
        let step = object.get("step")?.as_str()?;
        let code = object.get("code")?.as_str()?;
        let detail = object.get("detail")?.as_str()?;
        let artifact_version = match object.get("artifact_version") {
            None | Some(Value::Null) => None,
            Some(Value::String(version)) => Some(version.as_str()),
            Some(_) => return None,
        };
        let tail = match object.get("tail") {
            None | Some(Value::Null) => None,
            Some(Value::String(tail)) => {
                let sanitized = sanitize_build_tail(tail);
                Some(bound_tail(&sanitized, MAX_SELF_FAILURE_TAIL_BYTES))
            }
            Some(_) => return None,
        };
        let record = Self {
            schema: SELF_FAILURE_SCHEMA,
            run_id: sanitize_metadata_field(run_id, MAX_RUN_ID_BYTES),
            step: sanitize_metadata_field(step, MAX_FIELD_BYTES),
            code: sanitize_metadata_field(code, MAX_FIELD_BYTES),
            detail: sanitize_metadata_field(detail, MAX_FIELD_BYTES),
            artifact_version: artifact_version.map(|version| {
                sanitize_version_field(version, MAX_VERSION_BYTES)
            }),
            tail,
        };
        let encoded = serde_json::to_vec(&record.document()).ok()?;
        (encoded.len() <= MAX_SELF_FAILURE_RECORD_BYTES).then_some(record)
    }
}

/// The record path under one trusted state directory.
#[must_use]
pub fn last_failure_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SELF_STATE_DIR).join(LAST_FAILURE_FILE)
}

/// The human-readable log path under one trusted state directory.
#[must_use]
pub fn last_failure_log_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SELF_STATE_DIR).join(LAST_FAILURE_LOG_FILE)
}

/// Durably and atomically write the human-readable failure log.
///
/// The log is the file the user reads directly, so it keeps the compiler output
/// as emitted, host paths included; the JSON record beside it stays sanitized
/// for provider-facing context.
///
/// # Errors
///
/// Returns [`SelfFailureRecordError::WriteFailed`] when the directory cannot be
/// created or the atomic replacement fails.
pub fn write_last_failure_log(
    state_dir: &Path,
    run_id: &str,
    step: &str,
    code: &str,
    detail: &str,
    artifact_version: Option<&str>,
    raw_tail: &[u8],
) -> Result<(), SelfFailureRecordError> {
    let directory = state_dir.join(SELF_STATE_DIR);
    fs::create_dir_all(&directory)
        .map_err(|_| SelfFailureRecordError::WriteFailed)?;
    let mut text = String::new();
    text.push_str(&format!("siralos self build failed at {step}: {code}\n"));
    text.push_str(&format!("detail: {detail}\n"));
    text.push_str(&format!("run: {run_id}\n"));
    text.push_str(&format!(
        "artifact version: {}\n",
        artifact_version.unwrap_or("unknown")
    ));
    text.push_str("\n--- compiler output (last 16 KiB) ---\n");
    text.push_str(&String::from_utf8_lossy(raw_tail));
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let staged = crate::atomic::stage_atomic(
        &directory,
        LAST_FAILURE_LOG_FILE,
        ".last-failure-log",
        text.as_bytes(),
        Some(0o600),
    )
    .map_err(|_| SelfFailureRecordError::WriteFailed)?;
    staged.commit().map_err(|_| SelfFailureRecordError::WriteFailed)
}

/// Durably and atomically write the last-failure record.
///
/// The record directory is created when absent and the bytes are staged
/// beside the target and renamed over it, so a crash never leaves a
/// truncated record.
///
/// # Errors
///
/// Returns [`SelfFailureRecordError::WriteFailed`] when the record cannot be
/// serialized within its bound, the directory cannot be created, or the atomic
/// replacement fails.
pub fn write_last_failure(
    state_dir: &Path,
    record: &SelfBuildFailureRecord,
) -> Result<(), SelfFailureRecordError> {
    let bytes =
        record.encoded_bounded().ok_or(SelfFailureRecordError::WriteFailed)?;
    let directory = state_dir.join(SELF_STATE_DIR);
    fs::create_dir_all(&directory)
        .map_err(|_| SelfFailureRecordError::WriteFailed)?;
    let staged = crate::atomic::stage_atomic(
        &directory,
        LAST_FAILURE_FILE,
        ".last-failure",
        &bytes,
        Some(0o600),
    )
    .map_err(|_| SelfFailureRecordError::WriteFailed)?;
    staged.commit().map_err(|_| SelfFailureRecordError::WriteFailed)
}

/// Read the last-failure record, if one exists.
///
/// A missing record is `Ok(None)`. A symlink, non-regular file, oversize
/// document, or unparsable document is refused as
/// [`SelfFailureRecordError::ReadFailed`]; the session treats that as no
/// segment, while the explicit view reports it.
///
/// # Errors
///
/// Returns [`SelfFailureRecordError::ReadFailed`] when the record exists but
/// cannot be safely read or is not a valid schema-1 record.
pub fn read_last_failure(
    state_dir: &Path,
) -> Result<Option<SelfBuildFailureRecord>, SelfFailureRecordError> {
    let path = last_failure_path(state_dir);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(_) => return Err(SelfFailureRecordError::ReadFailed),
        Ok(metadata) => {
            if metadata.file_type().is_symlink()
                || !metadata.is_file()
                || metadata.len()
                    > u64::try_from(MAX_SELF_FAILURE_RECORD_BYTES)
                        .unwrap_or(u64::MAX)
            {
                return Err(SelfFailureRecordError::ReadFailed);
            }
        }
    }
    let bytes = match crate::workspace::fs::read_complete_file_bounded(
        &path,
        MAX_SELF_FAILURE_RECORD_BYTES,
    ) {
        crate::workspace::fs::BoundedFileRead::Complete(bytes) => bytes,
        _ => return Err(SelfFailureRecordError::ReadFailed),
    };
    let document = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let value: Value = serde_json::from_slice(document)
        .map_err(|_| SelfFailureRecordError::ReadFailed)?;
    SelfBuildFailureRecord::from_document(&value)
        .map(Some)
        .ok_or(SelfFailureRecordError::ReadFailed)
}

/// Remove the last-failure record, returning whether one existed.
///
/// Clearing is idempotent: an absent record is `Ok(false)` with no error.
///
/// # Errors
///
/// Returns [`SelfFailureRecordError::ClearFailed`] when the path exists but
/// cannot be removed.
pub fn clear_last_failure(
    state_dir: &Path,
) -> Result<bool, SelfFailureRecordError> {
    let path = last_failure_path(state_dir);
    let existed = match fs::remove_file(&path) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(_) => return Err(SelfFailureRecordError::ClearFailed),
    };
    match fs::remove_file(last_failure_log_path(state_dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(SelfFailureRecordError::ClearFailed),
    }
    Ok(existed)
}

/// Sanitize one compiler tail for provider-facing storage and context.
///
/// Every absolute, drive, UNC, home, registry, and cache path is replaced
/// with `<path>`, environment references and values are replaced with
/// `<env>`, and terminal control characters are cleaned. Workspace-relative
/// `file:line` locations emitted by the compiler remain intact.
#[must_use]
pub fn sanitize_build_tail(text: &str) -> String {
    let values = process_environment_values();
    sanitize_build_tail_with_env(text, &values)
}

fn process_environment_values() -> Vec<String> {
    std::env::vars_os()
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .collect()
}

/// The same sanitizer under an explicit environment-value list.
fn sanitize_build_tail_with_env(text: &str, env_values: &[String]) -> String {
    let cleaned = sanitize_control_characters(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let protected = protected_relative_file_ranges(&cleaned);
    let replaced =
        replace_environment_values(&cleaned, env_values, &protected);
    // A replacement can expose a path or cache fragment beside the marker,
    // so scan again until the text is stable (two passes suffice).
    let mut scanned = replaced;
    for _ in 0..2 {
        let next = scan_paths_and_environment_references(&scanned);
        if next == scanned {
            break;
        }
        scanned = next;
    }
    scanned
}

/// Replace every environment value, longest first, while keeping protected
/// workspace-relative `file:line` spans intact.
///
/// A match that overlaps a protected relative location is skipped: the
/// `file:line` preservation rule wins over a coincidental environment-value
/// match inside that path. Padded values are matched both raw and trimmed.
fn replace_environment_values(
    text: &str,
    env_values: &[String],
    protected: &[(usize, usize)],
) -> String {
    let mut selected: Vec<&str> = Vec::new();
    for raw in env_values {
        if raw.is_empty() {
            continue;
        }
        selected.push(raw.as_str());
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != raw {
            selected.push(trimmed);
        }
    }
    selected.sort_by(|left, right| {
        right.len().cmp(&left.len()).then_with(|| left.cmp(right))
    });
    selected.dedup();
    let mut claimed: Vec<(usize, usize)> = Vec::new();
    for value in selected {
        if value.is_empty() {
            continue;
        }
        let token_bounded = value.chars().count() <= 3
            || value.chars().all(|character| character.is_ascii_digit());
        for (start, _) in text.match_indices(value) {
            let end = start + value.len();
            if overlaps_any(start, end, protected)
                || overlaps_any(start, end, &claimed)
                || (token_bounded && !is_token_boundary(text, start, end))
            {
                continue;
            }
            claimed.push((start, end));
        }
    }
    claimed.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in claimed {
        out.push_str(&text[cursor..start]);
        out.push_str(ENV_MARKER);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn overlaps_any(start: usize, end: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|(range_start, range_end)| {
        start < *range_end && *range_start < end
    })
}

/// Whether `text[start..end]` is not embedded inside a word or identifier.
fn is_token_boundary(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let word =
        |character: char| character.is_alphanumeric() || character == '_';
    !before.is_some_and(word) && !after.is_some_and(word)
}

fn scan_paths_and_environment_references(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < chars.len() {
        let current = chars[index];
        if current == '$' {
            if let Some(end) = dollar_environment_end(&chars, index) {
                out.push_str(ENV_MARKER);
                index = end;
                continue;
            }
        } else if current == '%' {
            if let Some(end) = percent_environment_end(&chars, index) {
                out.push_str(ENV_MARKER);
                index = end;
                continue;
            }
        }
        let previous = index.checked_sub(1).and_then(|at| chars.get(at));
        if is_drive_path(&chars, index)
            && (!previous.is_some_and(|character| {
                character.is_ascii_alphanumeric() || *character == '_'
            }) || flag_token_start(&chars, index).is_some())
        {
            let end = path_end(&chars, index);
            out.push_str(PATH_MARKER);
            index = end;
            continue;
        }
        if is_flag_attached_separator(&chars, index) {
            let end = path_end(&chars, index);
            out.push_str(PATH_MARKER);
            index = end;
            continue;
        }
        if is_boundary(previous) {
            if starts_with_ignore_ascii_case(&chars, index, "file:")
                && matches!(chars.get(index + 5), Some('/' | '\\'))
            {
                let end = path_end(&chars, index);
                out.push_str(PATH_MARKER);
                index = end;
                continue;
            }
            if current == '/'
                || current == '\\'
                || (current == '~'
                    && chars
                        .get(index + 1)
                        .is_some_and(|next| !next.is_whitespace()))
            {
                let end = path_end(&chars, index);
                out.push_str(PATH_MARKER);
                index = end;
                continue;
            }
            if registry_root_len(&chars, index).is_some() {
                let end = path_end(&chars, index);
                out.push_str(PATH_MARKER);
                index = end;
                continue;
            }
            let end = token_end(&chars, index);
            let token: String = chars[index..end].iter().collect();
            if is_cache_path(&token) {
                out.push_str(PATH_MARKER);
                index = end;
                continue;
            }
        }
        out.push(current);
        index += 1;
    }
    out
}

fn is_boundary(previous: Option<&char>) -> bool {
    match previous {
        None => true,
        Some(character) => {
            character.is_whitespace()
                || matches!(
                    character,
                    '"' | '\''
                        | '`'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '<'
                        | '='
                        | ','
                        | ';'
                        | '>'
                        | '|'
                        | ':'
                        | '@'
                )
        }
    }
}

/// Whether the separator at `index` starts the path of a flag-attached
/// option, such as `-L/opt/lib`, `-I/opt/include`, or `-L\\server\\share`.
fn is_flag_attached_separator(chars: &[char], index: usize) -> bool {
    if !matches!(chars.get(index), Some('/' | '\\')) {
        return false;
    }
    let Some(previous) = index.checked_sub(1).and_then(|at| chars.get(at))
    else {
        return false;
    };
    if !previous.is_ascii_alphanumeric() {
        return false;
    }
    flag_token_start(chars, index).is_some()
}

/// The start of a `-flag` token whose value is attached at `index`, if any.
fn flag_token_start(chars: &[char], index: usize) -> Option<usize> {
    let mut start = index;
    while start > 0
        && (chars[start - 1].is_ascii_alphanumeric()
            || matches!(chars[start - 1], '-' | '_' | '.'))
    {
        start -= 1;
    }
    (chars.get(start) == Some(&'-')
        && is_boundary(start.checked_sub(1).and_then(|at| chars.get(at))))
    .then_some(start)
}

fn is_drive_path(chars: &[char], index: usize) -> bool {
    let Some(first) = chars.get(index) else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.get(index + 1) == Some(&':')
        && matches!(chars.get(index + 2), Some('/' | '\\'))
}

fn starts_with_ignore_ascii_case(
    chars: &[char],
    start: usize,
    needle: &str,
) -> bool {
    needle.chars().enumerate().all(|(offset, expected)| {
        chars
            .get(start + offset)
            .is_some_and(|actual| actual.eq_ignore_ascii_case(&expected))
    })
}

fn path_end(chars: &[char], start: usize) -> usize {
    let mut end = start;
    while end < chars.len()
        && !matches!(chars[end], '\n' | '\r' | '"' | '\'' | '`')
    {
        end += 1;
    }
    end
}

fn token_end(chars: &[char], start: usize) -> usize {
    let mut end = start;
    while end < chars.len()
        && !chars[end].is_whitespace()
        && !matches!(chars[end], '"' | '\'' | '`')
    {
        end += 1;
    }
    end
}

const REGISTRY_ROOTS: [&str; 11] = [
    "HKEY_LOCAL_MACHINE",
    "HKEY_CURRENT_USER",
    "HKEY_CLASSES_ROOT",
    "HKEY_USERS",
    "HKEY_CURRENT_CONFIG",
    "HKLM",
    "HKCU",
    "HKCR",
    "HKU",
    "HKCC",
    "Registry",
];

fn registry_root_len(chars: &[char], start: usize) -> Option<usize> {
    for root in REGISTRY_ROOTS {
        if !starts_with_ignore_ascii_case(chars, start, root) {
            continue;
        }
        let after = chars.get(start + root.len());
        if after.is_none()
            || after.is_some_and(|character| {
                matches!(character, '\\' | '/' | ' ' | '\t' | ':')
            })
        {
            return Some(root.len());
        }
    }
    None
}

fn is_cache_path(token: &str) -> bool {
    let segments: Vec<String> = token
        .split(['/', '\\'])
        .map(|segment| segment.to_ascii_lowercase())
        .collect();
    for (index, segment) in segments.iter().enumerate() {
        if matches!(
            segment.as_str(),
            ".cargo" | ".rustup" | ".cache" | "appdata" | "cargo-home"
        ) {
            return true;
        }
        if segment.contains("index.crates.io") {
            return true;
        }
        if segment == "registry"
            && matches!(
                segments.get(index + 1).map(String::as_str),
                Some("src" | "cache")
            )
        {
            return true;
        }
    }
    false
}

fn dollar_environment_end(chars: &[char], start: usize) -> Option<usize> {
    if starts_with_ignore_ascii_case(chars, start, "$env:") {
        let mut end = start + 5;
        if chars.get(end) == Some(&'{') {
            end += 1;
            while end < chars.len() && chars[end] != '}' {
                end += 1;
            }
            if end < chars.len() {
                return Some(end + 1);
            }
            return None;
        }
        let name_start = end;
        while end < chars.len()
            && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
        {
            end += 1;
        }
        return (end > name_start).then_some(end);
    }
    let next = *chars.get(start + 1)?;
    if next == '{' {
        let mut end = start + 2;
        while end < chars.len() && chars[end] != '}' && chars[end] != '\n' {
            end += 1;
        }
        return (chars.get(end) == Some(&'}')).then_some(end + 1);
    }
    if next == '(' {
        let mut end = start + 2;
        while end < chars.len() && chars[end] != ')' && chars[end] != '\n' {
            end += 1;
        }
        return (chars.get(end) == Some(&')')).then_some(end + 1);
    }
    if next.is_ascii_alphabetic() || next == '_' {
        let mut end = start + 2;
        while end < chars.len()
            && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
        {
            end += 1;
        }
        return Some(end);
    }
    None
}

fn percent_environment_end(chars: &[char], start: usize) -> Option<usize> {
    let next = *chars.get(start + 1)?;
    if !(next.is_ascii_alphabetic() || next == '_') {
        return None;
    }
    let mut end = start + 2;
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric()
            || matches!(chars[end], '_' | '-' | '(' | ')'))
    {
        end += 1;
    }
    (chars.get(end) == Some(&'%')).then_some(end + 1)
}

/// Sanitize and bound a tail, optionally prefixing the omission marker.
fn bound_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes == 0 {
        return String::new();
    }
    if max_bytes <= TAIL_OMITTED_MARKER.len() {
        return suffix_utf8(text, max_bytes).to_owned();
    }
    let budget = max_bytes - TAIL_OMITTED_MARKER.len();
    format!("{TAIL_OMITTED_MARKER}{}", suffix_utf8(text, budget))
}

/// Keep the last `max_bytes` of `text` at a UTF-8 boundary.
fn suffix_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Identify workspace-relative `file:line` tokens that environment-value
/// replacement must not damage.
fn protected_relative_file_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut index = 0usize;
    while index < text.len() {
        let Some(current) = text[index..].chars().next() else {
            break;
        };
        if current.is_whitespace() || matches!(current, '"' | '\'' | '`') {
            index += current.len_utf8();
            continue;
        }
        let start = index;
        while index < text.len() {
            let Some(character) = text[index..].chars().next() else {
                break;
            };
            if character.is_whitespace()
                || matches!(character, '"' | '\'' | '`')
            {
                break;
            }
            index += character.len_utf8();
        }
        if is_workspace_relative_file_token(&text[start..index]) {
            ranges.push((start, index));
        }
    }
    ranges
}

fn is_workspace_relative_file_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|character: char| {
        matches!(
            character,
            '(' | '[' | '{' | '<' | ',' | ';' | ')' | ']' | '}' | '>'
        )
    });
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with('~')
        || has_drive_prefix(trimmed)
        || (!trimmed.contains('/') && !trimmed.contains('\\'))
    {
        return false;
    }
    let mut path = trimmed;
    let mut numeric_suffixes = 0usize;
    while numeric_suffixes < 2 {
        let Some((prefix, suffix)) = path.rsplit_once(':') else {
            break;
        };
        if suffix.is_empty()
            || !suffix.chars().all(|character| character.is_ascii_digit())
        {
            break;
        }
        path = prefix;
        numeric_suffixes += 1;
    }
    numeric_suffixes > 0 && !path.is_empty()
}

fn has_drive_prefix(text: &str) -> bool {
    let mut characters = text.chars();
    characters.next().is_some_and(|first| first.is_ascii_alphabetic())
        && characters.next() == Some(':')
}

/// Sanitize one metadata field: control characters, paths, environment
/// references, and environment values are removed before the field is bounded.
fn sanitize_metadata_field(text: &str, max_bytes: usize) -> String {
    let values = process_environment_values();
    sanitize_metadata_field_with_env(text, &values, max_bytes)
}

/// A strict numeric `major.minor.patch` artifact version is a validated host
/// value, not free metadata; it stays verbatim even if the same string happens
/// to be an environment value (for example the package version).
fn sanitize_version_field(text: &str, max_bytes: usize) -> String {
    if is_numeric_version(text) {
        if text.len() <= max_bytes {
            return text.to_owned();
        }
        return text[..max_bytes].to_owned();
    }
    sanitize_metadata_field(text, max_bytes)
}

fn is_numeric_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.chars().all(|character| character.is_ascii_digit())
        })
}

fn sanitize_metadata_field_with_env(
    text: &str,
    env_values: &[String],
    max_bytes: usize,
) -> String {
    let clean = sanitize_control_characters(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut scanned = clean;
    for _ in 0..2 {
        let next = scan_paths_and_environment_references(&scanned);
        if next == scanned {
            break;
        }
        scanned = next;
    }
    let scanned = redact_metadata_environment_values(&scanned, env_values);
    let scanned = redact_residual_metadata_paths(&scanned);
    if scanned.len() <= max_bytes {
        return scanned;
    }
    let mut cut = max_bytes;
    while cut > 0 && !scanned.is_char_boundary(cut) {
        cut -= 1;
    }
    scanned[..cut].to_owned()
}

/// Redact environment values from metadata. Ambiguous one/two/three-character
/// or all-digit values only replace standalone whitespace-delimited tokens, so
/// generated ids like `run-1` and semantic versions survive while longer
/// secrets and padded values are removed everywhere. A three-character guard is
/// needed because an environment value such as `run` would otherwise rewrite
/// the generated run id.
fn redact_metadata_environment_values(
    text: &str,
    env_values: &[String],
) -> String {
    let mut selected: Vec<&str> = Vec::new();
    for raw in env_values {
        if raw.is_empty() {
            continue;
        }
        selected.push(raw.as_str());
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != raw {
            selected.push(trimmed);
        }
    }
    selected.sort_by(|left, right| {
        right.len().cmp(&left.len()).then_with(|| left.cmp(right))
    });
    selected.dedup();
    let mut claimed: Vec<(usize, usize)> = Vec::new();
    for value in selected {
        if value.is_empty() {
            continue;
        }
        let ambiguous = value.chars().count() <= 3
            || value.chars().all(|character| character.is_ascii_digit());
        for (start, _) in text.match_indices(value) {
            let end = start + value.len();
            if overlaps_any(start, end, &claimed)
                || (ambiguous && !is_metadata_value_boundary(text, start, end))
            {
                continue;
            }
            claimed.push((start, end));
        }
    }
    claimed.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in claimed {
        out.push_str(&text[cursor..start]);
        out.push_str(ENV_MARKER);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn is_metadata_value_boundary(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let identifier = |character: char| {
        character.is_alphanumeric() || matches!(character, '_' | '-' | '.')
    };
    !before.is_some_and(identifier) && !after.is_some_and(identifier)
}

/// Metadata fields are not paths: any remaining token with a path separator is
/// replaced as a whole, closing embedded forms such as `run-/home/user/repo`.
fn redact_residual_metadata_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for character in text.chars() {
        if character.is_whitespace() {
            push_metadata_token(&mut out, &mut token);
            out.push(character);
        } else {
            token.push(character);
        }
    }
    push_metadata_token(&mut out, &mut token);
    out
}

fn push_metadata_token(out: &mut String, token: &mut String) {
    if token.is_empty() {
        return;
    }
    if token.contains('/') || token.contains('\\') {
        out.push_str(PATH_MARKER);
    } else {
        out.push_str(token);
    }
    token.clear();
}

#[cfg(test)]
mod tests {
    use super::{
        LAST_FAILURE_FILE, LAST_FAILURE_LOG_FILE,
        MAX_SELF_FAILURE_RECORD_BYTES, MAX_SELF_FAILURE_TAIL_BYTES,
        SelfBuildFailureRecord, clear_last_failure, last_failure_log_path,
        last_failure_path, read_last_failure, sanitize_build_tail,
        sanitize_build_tail_with_env, write_last_failure,
        write_last_failure_log,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "siralos-self-failure-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch root");
        path
    }

    fn fixture_tail() -> String {
        [
            "error[E0425]: cannot find value `x` in this scope",
            "  --> crates/demo/src/lib.rs:12:5",
            "   |",
            "12 |     let _ = x;",
            "   |             ^ not found in this scope",
            "error: failed to read C:\\Users\\test\\repo\\src\\main.rs:3:4",
            "note: /home/test/project/src/lib.rs:10:2",
            "note: \\\\server\\share\\src\\lib.rs:1:1",
            "note: \\\\?\\C:\\Users\\test\\file.rs:1:1",
            "note: file:/opt/secret/src/main.rs",
            "note: -L/opt/secret/lib",
            "note: file:\\\\server\\share\\src\\main.rs",
            "note: -L\\\\server\\share\\src\\lib.rs:1:1",
            "note: -LC:\\Users\\test\\repo\\src\\main.rs:1:1",
            "note: @/opt/secret/args.rsp",
            "note: ~/.cargo/registry/src/index.crates.io-123/serde-1.0.0/src/de/mod.rs:55:9",
            "note: /usr/local/cargo/registry/cache/serde-1.0.0.crate",
            "note: $CARGO_HOME/registry/src/index.crates.io-123/serde-1.0.0/src/de/mod.rs:5:5",
            "note: %USERPROFILE%\\.cargo\\registry\\cache\\serde-1.0.0.crate",
            "note: HKLM\\Software\\Microsoft\\Windows\\CurrentVersion: value",
            "note: C:\\Users\\test\\AppData\\Local\\Temp\\out.log",
            "note: $HOME and ${USERPROFILE} and %USERPROFILE% and $env:LOCALAPPDATA",
            "note: relative windows path crates\\demo\\src\\win.rs:7:2",
            "note: env secret SIRALOS-CANARY-7F3A",
            "note: short abc numeric 123456 padded padded-secret and 12 and 5",
        ]
        .join("\n")
    }

    #[test]
    fn sanitizer_removes_absolute_drive_unc_home_registry_cache_and_env_paths()
    {
        let values = vec![
            "SIRALOS-CANARY-7F3A".to_owned(),
            "C:\\Users\\test".to_owned(),
            "abc".to_owned(),
            "123456".to_owned(),
            "  padded-secret  ".to_owned(),
            "12".to_owned(),
            "5".to_owned(),
        ];
        let sanitized = sanitize_build_tail_with_env(&fixture_tail(), &values);
        for forbidden in [
            "C:\\",
            "/home/test",
            "\\\\server\\share",
            "\\\\?\\C:",
            "~/.cargo",
            "/usr/local/cargo/registry",
            "/opt/secret",
            "-L/opt",
            "-LC:",
            "file:/",
            "registry/src",
            ".cargo\\registry",
            "HKLM\\",
            "AppData",
            "$HOME",
            "${USERPROFILE}",
            "%USERPROFILE%",
            "$env:LOCALAPPDATA",
            "SIRALOS-CANARY-7F3A",
            "padded-secret",
        ] {
            assert!(
                !sanitized.contains(forbidden),
                "{forbidden:?} survived in {sanitized:?}"
            );
        }
        assert!(
            sanitized
                .contains("error[E0425]: cannot find value `x` in this scope"),
            "{sanitized}"
        );
        assert!(
            sanitized.contains("--> crates/demo/src/lib.rs:12:5"),
            "workspace-relative file:line must survive: {sanitized}"
        );
        assert!(
            sanitized.contains("crates\\demo\\src\\win.rs:7:2"),
            "relative Windows file:line must survive: {sanitized}"
        );
        assert!(!sanitized.contains("C:/Users"), "{sanitized}");
        assert!(
            sanitized.contains(
                "short <env> numeric <env> padded <env> and <env> and <env>"
            ),
            "short/numeric/padded env values must be redacted: {sanitized}"
        );
        assert!(
            sanitized.contains("crates/demo/src/lib.rs:12:5"),
            "relative line:col survives env numeric values: {sanitized}"
        );
    }

    #[test]
    fn sanitizer_handles_forward_slash_and_file_uri_and_bounds() {
        let fixture = [
            "note: C:/Users/test/repo/src/main.rs:1:1",
            "note: file:///home/test/repo/src/main.rs:2:2",
            "note: /opt/cache/thing:3:3",
            "tail marker relative src/ok.rs:4:4",
        ]
        .join("\n");
        let sanitized = sanitize_build_tail(&fixture);
        for forbidden in ["C:/", "/home/test", "file:///", "/opt/"] {
            assert!(!sanitized.contains(forbidden), "{sanitized}");
        }
        assert!(sanitized.contains("src/ok.rs:4:4"), "{sanitized}");
        let huge = "abs path \\\\server\\share\\x\\y.rs:1:1\n".repeat(2000);
        let bounded = super::bound_tail(
            &sanitize_build_tail(&huge),
            MAX_SELF_FAILURE_TAIL_BYTES,
        );
        assert!(bounded.len() <= MAX_SELF_FAILURE_TAIL_BYTES);
        assert!(!bounded.contains("\\\\server"));
    }

    #[test]
    fn record_metadata_is_path_and_environment_reference_sanitized() {
        let record = SelfBuildFailureRecord::new(
            "run-/home/test/private",
            "build-home",
            "CODE C:\\Users\\test\\repo",
            "detail at /home/test/project and $HOME",
            Some("1.0 /home/test"),
            Some(b"ok"),
        );
        assert!(
            !record.run_id().contains("/home/test"),
            "{}",
            record.run_id()
        );
        assert!(!record.code().contains("C:\\Users"), "{}", record.code());
        assert!(
            !record.detail().contains("/home/test"),
            "{}",
            record.detail()
        );
        assert!(!record.detail().contains("$HOME"), "{}", record.detail());
        assert!(
            !record.artifact_version().unwrap_or("").contains("/home/test")
        );
    }

    #[test]
    fn metadata_env_values_are_redacted_while_generated_ids_survive() {
        let values = vec![
            "SIRALOS-METADATA-SECRET".to_owned(),
            "  padded-meta  ".to_owned(),
            "1".to_owned(),
            "42".to_owned(),
            "run".to_owned(),
        ];
        let sanitized = super::sanitize_metadata_field_with_env(
            "run-1 CUSTOM-SIRALOS-METADATA-SECRET padded-meta 42 0.0.0",
            &values,
            256,
        );
        assert_eq!(sanitized, "run-1 CUSTOM-<env> <env> <env> 0.0.0");
    }

    #[test]
    fn write_read_and_clear_surface_io_failures() {
        let state = scratch("io-errors");
        let blocking = state.join("self").join(LAST_FAILURE_FILE);
        std::fs::create_dir_all(&blocking).expect("blocking directory");
        assert!(
            write_last_failure(&state, &record_for_error()).is_err(),
            "writing over a directory is a typed write failure"
        );
        assert!(
            read_last_failure(&state).is_err(),
            "reading a directory record is a typed read failure"
        );
        assert!(
            clear_last_failure(&state).is_err(),
            "clearing a directory record is a typed clear failure"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    fn record_for_error() -> SelfBuildFailureRecord {
        SelfBuildFailureRecord::new(
            "run-1",
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            None,
            Some(b"error at src/lib.rs:1:1"),
        )
    }

    #[test]
    fn record_round_trips_atomically_reads_and_clears() {
        let state = scratch("roundtrip");
        let record = SelfBuildFailureRecord::new(
            "run-1",
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            Some("0.0.0"),
            Some(fixture_tail().as_bytes()),
        );
        write_last_failure(&state, &record).expect("record written");
        let path = last_failure_path(&state);
        assert_eq!(
            path,
            state.join("self").join(LAST_FAILURE_FILE),
            "record lives under <state>/self/last-failure.json"
        );
        let loaded = read_last_failure(&state)
            .expect("record readable")
            .expect("record present");
        assert_eq!(loaded.run_id(), "run-1");
        assert_eq!(loaded.step(), "build");
        assert_eq!(loaded.code(), "SELF_BUILD_BUILD_EXIT_NONZERO");
        assert_eq!(
            loaded.detail(),
            "the cargo build did not complete successfully"
        );
        assert_eq!(loaded.artifact_version(), Some("0.0.0"));
        let tail = loaded.tail().expect("tail");
        assert!(tail.contains("crates/demo/src/lib.rs:12:5"));
        assert!(!tail.contains("C:\\"));
        let first = std::fs::read(&path).expect("record bytes");
        let replacement = SelfBuildFailureRecord::new(
            "run-2",
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            None,
            Some(b"error: /home/test/repo/src/lib.rs:1:1"),
        );
        write_last_failure(&state, &replacement).expect("replaced");
        let second = std::fs::read(&path).expect("replacement bytes");
        assert_ne!(first, second);
        assert_eq!(
            read_last_failure(&state)
                .expect("readable")
                .expect("present")
                .run_id(),
            "run-2"
        );
        assert!(clear_last_failure(&state).expect("clear"));
        assert!(!clear_last_failure(&state).expect("idempotent clear"));
        assert!(read_last_failure(&state).expect("absent").is_none());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn the_human_failure_log_is_written_readable_and_cleared_with_the_record()
    {
        let state = scratch("human-log");
        let record = SelfBuildFailureRecord::new(
            "run-1",
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            Some("0.0.0"),
            Some(b"error at src/lib.rs:1:1"),
        );
        write_last_failure(&state, &record).expect("record written");
        write_last_failure_log(
            &state,
            "run-1",
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            Some("0.0.0"),
            b"error: C:\\Users\\test\\repo\\src\\main.rs:1:1",
        )
        .expect("human log written");
        let path = last_failure_log_path(&state);
        assert_eq!(
            path,
            state.join("self").join(LAST_FAILURE_LOG_FILE),
            "the human log lives beside the record"
        );
        let text = std::fs::read_to_string(&path).expect("log readable");
        assert!(text.contains(
            "siralos self build failed at build: SELF_BUILD_BUILD_EXIT_NONZERO"
        ));
        assert!(
            text.contains("C:\\Users\\test\\repo\\src\\main.rs:1:1"),
            "the human log keeps the compiler output as emitted"
        );
        assert!(clear_last_failure(&state).expect("clear"));
        assert!(!path.exists(), "clearing removes the human log too");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn record_and_tail_respect_their_byte_bounds() {
        let state = scratch("bounds");
        let noisy = format!(
            "{}{}",
            "C:\\Users\\test\\".repeat(400),
            "\"\\\n".repeat(4000)
        );
        let record = SelfBuildFailureRecord::new(
            &format!("run-{}", "x".repeat(400)),
            "build",
            "SELF_BUILD_BUILD_EXIT_NONZERO",
            "the cargo build did not complete successfully",
            Some(&"9".repeat(200)),
            Some(noisy.as_bytes()),
        );
        write_last_failure(&state, &record).expect("bounded record");
        let bytes =
            std::fs::read(last_failure_path(&state)).expect("record bytes");
        assert!(
            bytes.len() <= MAX_SELF_FAILURE_RECORD_BYTES,
            "record is {} bytes",
            bytes.len()
        );
        let loaded =
            read_last_failure(&state).expect("readable").expect("present");
        assert!(
            loaded.tail().unwrap_or("").len() <= MAX_SELF_FAILURE_TAIL_BYTES,
            "tail must stay within its bound"
        );
        assert!(loaded.run_id().len() <= 128);
        assert!(loaded.artifact_version().unwrap_or("").len() <= 64);
        let _ = std::fs::remove_dir_all(&state);
    }
}
