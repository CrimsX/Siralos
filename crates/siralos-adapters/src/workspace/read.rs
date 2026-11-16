//! Bounded exact source reads (R4, reference `workspace.read`).
//!
//! The authoritative read path: containment-safe resolution, excluded
//! directories, regular-file verification, bounded complete read (EOF
//! verified; one short read is never treated as EOF and a partial
//! prefix is never returned as complete), binary probe, strict UTF-8
//! decoding, whole-file SHA-256, revision issuance, and deterministic
//! line-range slicing with UTF-16-aware content truncation (whole-file
//! identity is never derived from truncated returned text).
//! Structural/summary modes are language
//! surfaces: for non-GDScript files the reference returns an explicit
//! `supported: false` success; for GDScript files this adapter reports
//! the typed unsupported disposition. The generic structural
//! representation and advisory summary formatter are verified in R5
//! (siralos-core::language); the GDScript scanner itself is Godot-module
//! language intelligence (R8/R9) and lives in the external
//! `siralos-godot` repository, so this adapter stays typed-unsupported.

use crate::workspace::authorize_read;
use crate::workspace::fs::{
    BoundedFileRead, DEFAULT_EXCLUDED_DIRECTORIES, decode_utf8,
    is_model_protected_workspace_path, looks_binary,
    read_complete_file_bounded, split_into_lines, utf16_len, utf16_slice,
};
use crate::workspace::list::excluded_component;
use crate::workspace::resolve::resolve_workspace_path;

use siralos_core::tool::permission::ReadPolicy;
use siralos_core::workspace::bounds::WorkspaceLimits;
use siralos_core::workspace::revision::{
    ObservedReadMode, WorkspaceRevisionRegistry,
};

use std::path::Path;

/// Read mode requested by the caller (protocol vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// Authoritative exact source read.
    Exact,
    /// Structural mode (language surface).
    Structural,
    /// Summary mode (language surface).
    Summary,
}

impl ReadMode {
    /// The canonical protocol string for this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Structural => "structural",
            Self::Summary => "summary",
        }
    }

    /// Parse a protocol mode string.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "exact" => Some(Self::Exact),
            "structural" => Some(Self::Structural),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }
}

/// Validated read request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadInput {
    /// Requested workspace-relative path.
    pub path: String,
    /// One-based start line (default 1).
    pub start_line: u64,
    /// Inclusive one-based end line (default: last line).
    pub end_line: Option<u64>,
    /// Read mode (default exact).
    pub mode: ReadMode,
}

/// Why a read request was rejected as invalid input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadInputError {
    /// The tool input is not a JSON object.
    NotAnObject,
    /// `path` is missing or empty.
    MissingPath,
    /// `path` is not a string.
    PathNotString,
    /// A line number is not a positive integer.
    InvalidLineNumber(String),
    /// `endLine` precedes `startLine`.
    EndBeforeStart,
    /// `mode` is not a read mode.
    InvalidMode,
}

/// Parse and validate a read request against the reference input
/// schema (JSON object, required non-empty path, positive integer line
/// bounds, read-mode enum).
pub fn parse_read_input(
    input: &serde_json::Value,
) -> Result<ReadInput, ReadInputError> {
    let object = match input {
        serde_json::Value::Object(object) => object,
        _ => return Err(ReadInputError::NotAnObject),
    };
    let path = match object.get("path") {
        Some(serde_json::Value::String(value)) if !value.is_empty() => {
            value.clone()
        }
        Some(serde_json::Value::String(_)) => {
            return Err(ReadInputError::MissingPath);
        }
        Some(_) => return Err(ReadInputError::PathNotString),
        None => return Err(ReadInputError::MissingPath),
    };
    let positive = |key: &str| -> Result<Option<u64>, ReadInputError> {
        match object.get(key) {
            None => Ok(None),
            Some(serde_json::Value::Number(number)) => {
                let value = number.as_u64().filter(|value| *value >= 1);
                match value {
                    Some(value) => Ok(Some(value)),
                    None => {
                        Err(ReadInputError::InvalidLineNumber(key.to_owned()))
                    }
                }
            }
            Some(_) => Err(ReadInputError::InvalidLineNumber(key.to_owned())),
        }
    };
    let start_line = positive("startLine")?.unwrap_or(1);
    let end_line = positive("endLine")?;
    if end_line.is_some_and(|end| end < start_line) {
        return Err(ReadInputError::EndBeforeStart);
    }
    let mode = match object.get("mode") {
        None => ReadMode::Exact,
        Some(serde_json::Value::String(value)) => {
            ReadMode::parse(value).ok_or(ReadInputError::InvalidMode)?
        }
        Some(_) => return Err(ReadInputError::InvalidMode),
    };
    Ok(ReadInput { path, start_line, end_line, mode })
}

/// Outcome of one exact read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// The input was invalid.
    InvalidInput {
        /// Stable validation message.
        message: String,
    },
    /// The path was rejected (denied).
    Denied {
        /// Stable rejection message.
        message: String,
    },
    /// The operation was cancelled.
    Cancelled,
    /// The target failed inspection or decoding (failed).
    Failed {
        /// Stable failure message.
        message: String,
    },
    /// Successful read with exact identity.
    Success {
        /// Canonical workspace-relative path.
        path: String,
        /// Whole-file SHA-256 of the exact bytes.
        sha256: String,
        /// Issued revision handle (when a registry is provided).
        revision: Option<String>,
        /// Returned content (line range, UTF-16-truncated).
        content: String,
        /// One-based start line actually returned.
        start_line: u64,
        /// Inclusive one-based end line actually returned.
        end_line: u64,
        /// Total line count of the file.
        total_lines: u64,
        /// True when returned content was truncated to the char bound.
        truncated: bool,
    },
    /// Explicit typed unsupported disposition for language modes: the
    /// reference returns `supported: false` success for non-GDScript
    /// files, and GDScript structural/summary extraction is Godot-module
    /// language intelligence (R8/R9); extraction itself is not ported
    /// at R5.
    Unsupported {
        /// Canonical workspace-relative path.
        path: String,
        /// The requested language mode.
        mode: ReadMode,
        /// Issued revision handle (when a registry is provided).
        revision: Option<String>,
        /// True when the file type is structurally supported (`.gd`);
        /// extraction itself is not ported at R5.
        supported: bool,
        /// Stable reason string.
        reason: String,
    },
}

/// Read one text file inside the workspace with the reference bounds.
pub fn read_file(
    root: &Path,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    revisions: Option<&mut WorkspaceRevisionRegistry>,
    cancelled: bool,
    policy: &ReadPolicy,
) -> ReadOutcome {
    let resolved = match resolve_workspace_path(root, &input.path) {
        Ok(resolved) => resolved,
        Err(rejection) => {
            return ReadOutcome::Denied { message: rejection.to_string() };
        }
    };
    if excluded_component(
        &resolved.workspace_relative_path,
        &DEFAULT_EXCLUDED_DIRECTORIES,
    )
    .is_some()
    {
        return ReadOutcome::Denied {
            message: "Path is inside the excluded directory.".to_owned(),
        };
    }
    if is_model_protected_workspace_path(&resolved.workspace_relative_path) {
        return ReadOutcome::Denied {
            message:
                "Path is protected from model-facing workspace inspection."
                    .to_owned(),
        };
    }
    // Host read policy: decided against the same resolved path the checks
    // above used, before any file is opened.
    if let Err(reason) =
        authorize_read(&resolved.workspace_relative_path, policy)
    {
        return ReadOutcome::Denied { message: reason };
    }
    if cancelled {
        return ReadOutcome::Cancelled;
    }
    let metadata = match std::fs::symlink_metadata(&resolved.absolute_path) {
        Ok(metadata) => metadata,
        Err(_error) => {
            return ReadOutcome::Failed {
                message: "Cannot inspect file.".to_owned(),
            };
        }
    };
    if !metadata.is_file() {
        return ReadOutcome::Failed {
            message: "Target is not a regular file.".to_owned(),
        };
    }
    let size = metadata.len();
    if size > limits.max_read_file_size_bytes as u64 {
        return ReadOutcome::Failed {
            message: format!(
                "File is too large ({size} bytes; limit {}).",
                limits.max_read_file_size_bytes
            ),
        };
    }
    let bytes = match read_complete_file_bounded(
        &resolved.absolute_path,
        limits.max_read_file_size_bytes,
    ) {
        BoundedFileRead::Complete(bytes) => bytes,
        _ => {
            return ReadOutcome::Failed {
                message: format!(
                    "Cannot read file: it is missing, not a regular file, or exceeds the {}-byte limit.",
                    limits.max_read_file_size_bytes
                ),
            };
        }
    };
    project_read_bytes(
        &bytes,
        resolved.workspace_relative_path,
        input,
        limits,
        revisions,
        cancelled,
    )
}

/// Project already-read file bytes into the exact-read outcome.
///
/// The ordinary pathname route and the handle-bound route both call this, so
/// the binary/UTF-8 refusals, the complete-file SHA-256, revision issuance,
/// the non-exact mode dispositions, and the line-range projection are
/// identical by construction rather than by a parallel implementation.
pub(crate) fn project_read_bytes(
    bytes: &[u8],
    relative: String,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    mut revisions: Option<&mut WorkspaceRevisionRegistry>,
    cancelled: bool,
) -> ReadOutcome {
    if cancelled {
        return ReadOutcome::Cancelled;
    }
    if looks_binary(bytes) {
        return ReadOutcome::Failed {
            message: "File appears to be binary.".to_owned(),
        };
    }
    let text = match decode_utf8(bytes) {
        Some(text) => text,
        None => {
            return ReadOutcome::Failed {
                message: "File is not valid UTF-8 text.".to_owned(),
            };
        }
    };
    let sha256 = siralos_core::identity::sha256_hex(bytes);
    let revision =
        revisions.as_mut().map(|registry| registry.issue(&relative, &sha256));
    if let Some(registry) = revisions.as_mut() {
        if let Some(handle) = &revision {
            let mode = match input.mode {
                ReadMode::Exact => ObservedReadMode::Exact,
                ReadMode::Structural => ObservedReadMode::Structural,
                ReadMode::Summary => ObservedReadMode::Summary,
            };
            registry.observe_read(&relative, handle, mode);
        }
    }
    match input.mode {
        ReadMode::Structural | ReadMode::Summary => {
            let mode = input.mode;
            if !relative.to_lowercase().ends_with(".gd") {
                return ReadOutcome::Unsupported {
                    path: relative,
                    mode,
                    revision,
                    supported: false,
                    reason: "Structural and summary modes support GDScript (.gd) files only."
                        .to_owned(),
                };
            }
            return ReadOutcome::Unsupported {
                path: relative,
                mode,
                revision,
                supported: true,
                reason: "GDScript structural/summary extraction is Godot-module language intelligence (R8/R9) and is not ported in R5.".to_owned(),
            };
        }
        ReadMode::Exact => {}
    }
    if input.start_line == 0
        || input.end_line.is_some_and(|end| end < input.start_line)
    {
        return ReadOutcome::Failed {
            message: "line bounds must be positive and ordered".to_owned(),
        };
    }
    let lines = split_into_lines(&text);
    let total_lines = lines.len() as u64;
    if input.start_line > total_lines {
        return ReadOutcome::Failed {
            message: format!(
                "\"startLine\" ({}) is beyond the end of the file ({total_lines} lines).",
                input.start_line
            ),
        };
    }
    let end_line = input.end_line.unwrap_or(total_lines).min(total_lines);
    let mut content = lines
        .iter()
        .skip((input.start_line - 1) as usize)
        .take((end_line - input.start_line + 1) as usize)
        .copied()
        .collect::<Vec<&str>>()
        .join("\n");
    let mut truncated = false;
    if utf16_len(&content) > limits.max_read_content_chars {
        content =
            utf16_slice(&content, limits.max_read_content_chars).to_owned();
        truncated = true;
    }
    ReadOutcome::Success {
        path: relative,
        sha256,
        revision,
        content,
        start_line: input.start_line,
        end_line,
        total_lines,
        truncated,
    }
}
#[cfg(test)]
mod tests {
    use super::{
        ReadInput, ReadMode, ReadOutcome, parse_read_input, read_file,
    };
    use crate::test_support::unique;
    use siralos_core::tool::permission::ReadPolicy;
    use siralos_core::workspace::bounds::WORKSPACE_LIMITS;

    fn workspace() -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "siralos-read-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("dir")).unwrap();
        std::fs::write(base.join("a.txt"), b"line one\nline two\n").unwrap();
        std::fs::write(base.join("dir/f.txt"), b"hello").unwrap();
        std::fs::write(base.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(
            base.join("README.md"),
            b"# Fixture\nPlain markdown.\n",
        )
        .unwrap();
        base
    }

    #[test]
    fn exact_read_returns_identity_and_content() {
        let base = workspace();
        let input = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        let outcome = read_file(
            &base,
            &input,
            &WORKSPACE_LIMITS,
            None,
            false,
            &ReadPolicy::allow_all(),
        );
        let ReadOutcome::Success {
            path,
            content,
            start_line,
            end_line,
            total_lines,
            truncated,
            ..
        } = outcome
        else {
            panic!("read failed: {outcome:?}");
        };
        assert_eq!(path, "a.txt");
        assert_eq!(content, "line one\nline two");
        assert_eq!(start_line, 1);
        assert_eq!(end_line, 2);
        assert_eq!(total_lines, 2);
        assert!(!truncated);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exact_identity_covers_complete_file_bytes_not_a_prefix() {
        // Whole-file source identity: files sharing an identical prefix
        // but differing later bytes must produce different digests, and a
        // short read containing only the common prefix must never
        // produce either authoritative identity. A bounded complete read
        // (EOF verified) is the only basis for digest and revision.
        use siralos_core::identity::sha256_hex;
        let base = workspace();
        let prefix = b"shared prefix line\n";
        let suffix_a = b"suffix A\n";
        let suffix_b = b"suffix B\n";
        std::fs::write(
            base.join("ident-a.txt"),
            [prefix.as_slice(), suffix_a.as_slice()].concat(),
        )
        .unwrap();
        std::fs::write(
            base.join("ident-b.txt"),
            [prefix.as_slice(), suffix_b.as_slice()].concat(),
        )
        .unwrap();
        let read_digest = |name: &str| -> (String, Option<String>) {
            let input = ReadInput {
                path: name.to_owned(),
                start_line: 1,
                end_line: None,
                mode: ReadMode::Exact,
            };
            let mut registry =
                siralos_core::workspace::revision::WorkspaceRevisionRegistry::new(
                    siralos_core::workspace::revision::WorkspaceRevisionRegistryOptions {
                        workspace_fingerprint: "fixture-suffix-identity".to_owned(),
                        max_entries: None,
                    },
                )
                .unwrap();
            match read_file(
                &base,
                &input,
                &WORKSPACE_LIMITS,
                Some(&mut registry),
                false,
                &ReadPolicy::allow_all(),
            ) {
                ReadOutcome::Success { sha256, revision, .. } => {
                    (sha256, revision)
                }
                other => panic!("read failed: {other:?}"),
            }
        };
        let (digest_a, revision_a) = read_digest("ident-a.txt");
        let (digest_b, revision_b) = read_digest("ident-b.txt");
        assert_ne!(
            digest_a, digest_b,
            "suffix change must alter source identity"
        );
        assert_eq!(
            digest_a,
            sha256_hex(&[prefix.as_slice(), suffix_a.as_slice()].concat())
        );
        assert_eq!(
            digest_b,
            sha256_hex(&[prefix.as_slice(), suffix_b.as_slice()].concat())
        );
        // The common prefix alone is not either identity: a short first
        // read containing only the prefix can never masquerade as the
        // complete file.
        let prefix_digest = sha256_hex(prefix);
        assert_ne!(prefix_digest, digest_a);
        assert_ne!(prefix_digest, digest_b);
        // Revision handles are issued per complete content identity.
        let revision_a = revision_a.expect("revision issued for file A");
        let revision_b = revision_b.expect("revision issued for file B");
        assert_ne!(revision_a, revision_b);
        assert!(revision_a.starts_with("rev_"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn line_ranges_clamp_and_fail_at_boundaries() {
        let base = workspace();
        let ranged = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 2,
            end_line: Some(99),
            mode: ReadMode::Exact,
        };
        let ReadOutcome::Success { content, end_line, .. } = read_file(
            &base,
            &ranged,
            &WORKSPACE_LIMITS,
            None,
            false,
            &ReadPolicy::allow_all(),
        ) else {
            panic!("ranged read failed");
        };
        assert_eq!(content, "line two");
        assert_eq!(end_line, 2);
        let beyond = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 9,
            end_line: None,
            mode: ReadMode::Exact,
        };
        assert!(matches!(
            read_file(
                &base,
                &beyond,
                &WORKSPACE_LIMITS,
                None,
                false,
                &ReadPolicy::allow_all()
            ),
            ReadOutcome::Failed { .. },
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_binary_directories_and_excluded_paths() {
        let base = workspace();
        std::fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        std::fs::write(base.join("node_modules/pkg/x.js"), b"x").unwrap();
        let binary = ReadInput {
            path: "bin.dat".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        assert!(matches!(
            read_file(
                &base,
                &binary,
                &WORKSPACE_LIMITS,
                None,
                false,
                &ReadPolicy::allow_all()
            ),
            ReadOutcome::Failed { .. },
        ));
        let directory = ReadInput {
            path: "dir".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        assert!(matches!(
            read_file(
                &base,
                &directory,
                &WORKSPACE_LIMITS,
                None,
                false,
                &ReadPolicy::allow_all()
            ),
            ReadOutcome::Failed { .. },
        ));
        let excluded = ReadInput {
            path: "node_modules/pkg/x.js".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        assert!(matches!(
            read_file(
                &base,
                &excluded,
                &WORKSPACE_LIMITS,
                None,
                false,
                &ReadPolicy::allow_all()
            ),
            ReadOutcome::Denied { .. },
        ));
        let escape = ReadInput {
            path: "../secret".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Exact,
        };
        assert!(matches!(
            read_file(
                &base,
                &escape,
                &WORKSPACE_LIMITS,
                None,
                false,
                &ReadPolicy::allow_all()
            ),
            ReadOutcome::Denied { .. },
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn protected_model_paths_are_denied_before_open() {
        let base = workspace();
        std::fs::write(base.join("siralos.toml"), b"key:secret").unwrap();
        std::fs::write(base.join(".env"), b"SECRET=value").unwrap();
        std::fs::create_dir_all(base.join(".siralos")).unwrap();
        std::fs::write(base.join(".siralos/replay-store.json"), b"{}")
            .unwrap();

        for path in ["siralos.toml", ".env", ".siralos/replay-store.json"] {
            let input = ReadInput {
                path: path.to_owned(),
                start_line: 1,
                end_line: None,
                mode: ReadMode::Exact,
            };
            assert!(matches!(
                read_file(
                    &base,
                    &input,
                    &WORKSPACE_LIMITS,
                    None,
                    false,
                    &ReadPolicy::allow_all()
                ),
                ReadOutcome::Denied { .. }
            ));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsupported_modes_report_the_typed_disposition() {
        let base = workspace();
        let summary = ReadInput {
            path: "README.md".to_owned(),
            start_line: 1,
            end_line: None,
            mode: ReadMode::Summary,
        };
        let outcome = read_file(
            &base,
            &summary,
            &WORKSPACE_LIMITS,
            None,
            false,
            &ReadPolicy::allow_all(),
        );
        let ReadOutcome::Unsupported { supported, mode, .. } = outcome else {
            panic!("expected unsupported disposition: {outcome:?}");
        };
        assert!(!supported);
        assert_eq!(mode, ReadMode::Summary);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn input_validation_mirrors_the_reference() {
        let object = serde_json::json!({ "path": "a.txt" });
        assert!(parse_read_input(&object).is_ok());
        assert_eq!(
            parse_read_input(&serde_json::json!({})),
            Err(super::ReadInputError::MissingPath),
        );
        assert_eq!(
            parse_read_input(
                &serde_json::json!({ "path": "a.txt", "startLine": 0 })
            ),
            Err(super::ReadInputError::InvalidLineNumber(
                "startLine".to_owned()
            )),
        );
        assert_eq!(
            parse_read_input(
                &serde_json::json!({ "path": "a.txt", "startLine": 3, "endLine": 2 })
            ),
            Err(super::ReadInputError::EndBeforeStart),
        );
        assert_eq!(
            parse_read_input(
                &serde_json::json!({ "path": "a.txt", "mode": "fancy" })
            ),
            Err(super::ReadInputError::InvalidMode),
        );
        assert_eq!(
            parse_read_input(&serde_json::json!([1, 2])),
            Err(super::ReadInputError::NotAnObject),
        );
    }
}
