//! Bounded exact source reads (R4, reference `workspace.read`).
//!
//! The authoritative read path: containment-safe resolution, excluded
//! directories, regular-file verification, bounded complete read (EOF
//! verified; one short read is never treated as EOF and a partial
//! prefix is never returned as complete), binary probe, strict UTF-8
//! decoding, and deterministic line-range slicing with UTF-16-aware
//! content truncation. The path resolver owns containment and the read
//! adapter owns only exact text and its requested line range.

use crate::workspace::access::WorkspaceAccess;
use crate::workspace::fs::{
    BoundedFileRead, DEFAULT_EXCLUDED_DIRECTORIES, decode_utf8,
    is_model_protected_workspace_path, looks_binary,
    read_complete_file_bounded, split_into_lines, utf16_len, utf16_slice,
};
use crate::workspace::list::excluded_component;
use crate::workspace::resolve::{resolve_host_path, resolve_workspace_path};

use siralos_core::identity::sha256_hex;
use siralos_core::workspace::bounds::WorkspaceLimits;
use std::path::{Path, PathBuf};

/// Validated read request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadInput {
    /// Requested workspace-relative path.
    pub path: String,
    /// One-based start line (default 1).
    pub start_line: u64,
    /// Inclusive one-based end line (default: last line).
    pub end_line: Option<u64>,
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
}

/// Parse and validate a read request against the input schema: a JSON
/// object with a required non-empty path and optional positive integer line
/// bounds.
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
    Ok(ReadInput { path, start_line, end_line })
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
}

/// Host-only identity of the exact bytes a successful read observed.
///
/// The canonical absolute path is cache key material and must not reach
/// model-facing output or diagnostics; the digest is never rendered
/// beside the returned text.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ReadIdentity {
    pub(crate) absolute_path: PathBuf,
    pub(crate) sha256: String,
}

/// Read one text file inside the workspace with the reference bounds.
pub fn read_file(
    root: &Path,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    cancelled: bool,
) -> ReadOutcome {
    read_file_impl(root, input, limits, cancelled, false).0
}

/// Read one text file, using host-wide resolution in full-access mode,
/// and return the host-only identity of the bytes read on success.
pub(crate) fn read_file_with_access(
    root: &Path,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    cancelled: bool,
    access: &WorkspaceAccess,
) -> (ReadOutcome, Option<ReadIdentity>) {
    read_file_impl(root, input, limits, cancelled, access.is_full_access())
}

fn read_file_impl(
    root: &Path,
    input: &ReadInput,
    limits: &WorkspaceLimits,
    cancelled: bool,
    full_access: bool,
) -> (ReadOutcome, Option<ReadIdentity>) {
    let resolved = match if full_access {
        resolve_host_path(root, &input.path)
    } else {
        resolve_workspace_path(root, &input.path)
    } {
        Ok(resolved) => resolved,
        Err(rejection) => {
            return (
                ReadOutcome::Denied { message: rejection.to_string() },
                None,
            );
        }
    };
    if !full_access {
        if excluded_component(
            &resolved.workspace_relative_path,
            &DEFAULT_EXCLUDED_DIRECTORIES,
        )
        .is_some()
        {
            return (
                ReadOutcome::Denied {
                    message: "Path is inside the excluded directory."
                        .to_owned(),
                },
                None,
            );
        }
        if is_model_protected_workspace_path(&resolved.workspace_relative_path)
        {
            return (
                ReadOutcome::Denied {
                    message:
                        "Path is protected from model-facing workspace inspection."
                            .to_owned(),
                },
                None,
            );
        }
    }
    if cancelled {
        return (ReadOutcome::Cancelled, None);
    }
    let metadata = match std::fs::symlink_metadata(&resolved.absolute_path) {
        Ok(metadata) => metadata,
        Err(_error) => {
            return (
                ReadOutcome::Failed {
                    message: "Cannot inspect file.".to_owned(),
                },
                None,
            );
        }
    };
    if !metadata.is_file() {
        return (
            ReadOutcome::Failed {
                message: "Target is not a regular file.".to_owned(),
            },
            None,
        );
    }
    let size = metadata.len();
    if size > limits.max_read_file_size_bytes as u64 {
        return (
            ReadOutcome::Failed {
                message: format!(
                    "File is too large ({size} bytes; limit {}).",
                    limits.max_read_file_size_bytes
                ),
            },
            None,
        );
    }
    let bytes = match read_complete_file_bounded(
        &resolved.absolute_path,
        limits.max_read_file_size_bytes,
    ) {
        BoundedFileRead::Complete(bytes) => bytes,
        _ => {
            return (
                ReadOutcome::Failed {
                    message: format!(
                        "Cannot read file: it is missing, not a regular file, or exceeds the {}-byte limit.",
                        limits.max_read_file_size_bytes
                    ),
                },
                None,
            );
        }
    };
    let outcome = project_read_bytes(
        &bytes,
        resolved.workspace_relative_path,
        input,
        limits,
        cancelled,
    );
    let identity =
        matches!(&outcome, ReadOutcome::Success { .. }).then(|| {
            ReadIdentity {
                absolute_path: resolved.absolute_path,
                sha256: sha256_hex(&bytes),
            }
        });
    (outcome, identity)
}

/// Project already-read file bytes into the exact-read outcome: binary and
/// UTF-8 refusals, line-range projection, and bounded content truncation.
fn project_read_bytes(
    bytes: &[u8],
    relative: String,
    input: &ReadInput,
    limits: &WorkspaceLimits,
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
        content,
        start_line: input.start_line,
        end_line,
        total_lines,
        truncated,
    }
}
#[cfg(test)]
mod tests {
    use super::{ReadInput, ReadOutcome, parse_read_input, read_file};
    use crate::test_support::unique;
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
    fn exact_read_returns_content_and_line_range() {
        let base = workspace();
        let input = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 1,
            end_line: None,
        };
        let outcome = read_file(&base, &input, &WORKSPACE_LIMITS, false);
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
    fn line_ranges_clamp_and_fail_at_boundaries() {
        let base = workspace();
        let ranged = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 2,
            end_line: Some(99),
        };
        let ReadOutcome::Success { content, end_line, .. } =
            read_file(&base, &ranged, &WORKSPACE_LIMITS, false)
        else {
            panic!("ranged read failed");
        };
        assert_eq!(content, "line two");
        assert_eq!(end_line, 2);
        let beyond = ReadInput {
            path: "a.txt".to_owned(),
            start_line: 9,
            end_line: None,
        };
        assert!(matches!(
            read_file(&base, &beyond, &WORKSPACE_LIMITS, false),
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
        };
        assert!(matches!(
            read_file(&base, &binary, &WORKSPACE_LIMITS, false),
            ReadOutcome::Failed { .. },
        ));
        let directory = ReadInput {
            path: "dir".to_owned(),
            start_line: 1,
            end_line: None,
        };
        assert!(matches!(
            read_file(&base, &directory, &WORKSPACE_LIMITS, false),
            ReadOutcome::Failed { .. },
        ));
        let excluded = ReadInput {
            path: "node_modules/pkg/x.js".to_owned(),
            start_line: 1,
            end_line: None,
        };
        assert!(matches!(
            read_file(&base, &excluded, &WORKSPACE_LIMITS, false),
            ReadOutcome::Denied { .. },
        ));
        let escape = ReadInput {
            path: "../secret".to_owned(),
            start_line: 1,
            end_line: None,
        };
        assert!(matches!(
            read_file(&base, &escape, &WORKSPACE_LIMITS, false),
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
            };
            assert!(matches!(
                read_file(&base, &input, &WORKSPACE_LIMITS, false),
                ReadOutcome::Denied { .. }
            ));
        }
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
            parse_read_input(&serde_json::json!([1, 2])),
            Err(super::ReadInputError::NotAnObject),
        );
    }
}
