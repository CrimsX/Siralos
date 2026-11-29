//! Bounded workspace-document parsing (Stage 5.1, decision 47; ADR 0045
//! S3.2 and S3.3).
//!
//! Owns the portable `siralos.toml` workspace declaration shape. Since S3.3
//! the top-level key set is **closed**: exactly `modules`, `context` and
//! `skills` are workspace-document keys. Any other top-level key is refused
//! as unknown, and the retired `[profile]` table is refused with one typed
//! migration message rather than ignored. Parsing is pure, bounded, and
//! deterministic: the document is size-capped, the context control and the
//! skill selection are validated at the boundary, and no filesystem, network,
//! or process access happens here - callers hand in the bytes they hold.
//!
//! **S3.2 (ADR 0045):** the context control and the skill selection are
//! top-level keys and apply whenever the document validates.
//!
//! **S3.1 (ADR 0045):** a workspace cannot express a provider route; the route
//! lives in the trusted user configuration (`~/.siralos/config.json`).

use crate::module::manifest::{
    MAX_SIRALOS_TOML_BYTES, SIRALOS_TOML_FILE_NAME,
};
use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};
use siralos_core::context::ContextPolicy;
use std::path::Path;

use crate::atomic::ObservedFile;
use crate::workspace::fs::capture_file_identity;
/// Maximum complete workspace-document size in UTF-8 bytes.
pub const MAX_WORKSPACE_DOCUMENT_BYTES: usize =
    crate::module::manifest::MAX_SIRALOS_TOML_BYTES;
/// Maximum number of skill names selected by one workspace document.
pub const MAX_WORKSPACE_SKILL_ENTRIES: usize = 128;
/// Maximum UTF-8 bytes in one selected skill name.
pub const MAX_WORKSPACE_SKILL_NAME_BYTES: usize = 128;

/// The hard refusal for the retired `[profile]` table (S3.3).
///
/// Public because the CLI's report projection special-cases exactly these
/// bytes: the message names the retired table and its replacements but never
/// a value, so a generic credential filter must not swallow it.
///
/// The refusal is hard for a reason: ignoring the table would be unsafe by
/// silence. A workspace that narrowed `workspace.write` to `deny` would
/// otherwise run under the Host's Ask rule while its own file claimed to be
/// locked down.
pub const RETIRED_PROFILE_TABLE_MESSAGE: &str = "The [profile] table is retired: a workspace cannot declare a profile, and Host workspace authority is fixed. Modules stay under [modules.<id>], the context control under [context], and the skill selection under [skills]. Remove the [profile] table from siralos.toml.";

/// The hard refusal for any other top-level key (S3.3).
///
/// The offending key is never echoed: a hand-written document can put anything,
/// including a pasted secret, in a quoted key, and this diagnostic travels to
/// report-safe output.
pub const UNKNOWN_TOP_LEVEL_KEY_MESSAGE: &str = "The workspace document declares a top-level key this product does not define: siralos.toml accepts exactly [modules], [context] and [skills]. Remove the unknown key.";

/// A typed workspace-document parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDocumentError {
    /// Deterministic, human-readable reason.
    pub message: String,
}

fn error(message: impl Into<String>) -> WorkspaceDocumentError {
    WorkspaceDocumentError { message: message.into() }
}

/// The validated workspace document.
///
/// S3.2 moved the context control and the skill selection to the document
/// level: they apply whenever the document validates. S3.3 removed the
/// `[profile]` table, so this document carries no authority at all; `modules`
/// is a valid top-level key parsed by the module-declaration loader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDocument {
    /// The top-level context control, when the document declares one.
    pub context: Option<ContextPolicy>,
    /// The top-level skill selection, when the document declares one.
    pub skills: Option<Vec<String>>,
}

/// The bounded workspace-document load outcome (Stage 5.2, decision 48): the
/// validated document when `siralos.toml` declares one, the typed invalid
/// state otherwise. Per decision 48 C3 an invalid state never blocks session
/// composition - the document simply contributes nothing, with a truthful
/// diagnostic - so there is no error variant to propagate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum WorkspaceDocumentLoad {
    /// No workspace document, or one that declares none of the recognised
    /// keys (`context`, `skills`).
    Absent,
    /// A document that validated. Either key may be absent: the context
    /// control and the skill selection are both optional.
    Loaded(WorkspaceDocument),
    /// The document exists but did not validate; the diagnostic records why
    /// (unreadable, oversize, non-UTF-8, syntax, or shape violation).
    Invalid {
        /// Truthful reason the document was not loaded.
        diagnostic: String,
    },
}

/// Load the workspace document from `<root>/siralos.toml`.
///
/// The file is shared with `[modules]` (decision 38/39), so this reader
/// validates only the document keys it owns and treats a missing file, or a
/// document that declares none of them, as [`WorkspaceDocumentLoad::Absent`].
/// The file is lstat-verified as a regular file (symlinks and special files are
/// refused) and byte-bounded before parsing.
#[must_use]
pub fn load_workspace_document(root: &Path) -> WorkspaceDocumentLoad {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WorkspaceDocumentLoad::Absent;
        }
        Err(_error) => {
            return WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml is unreadable".to_owned(),
            };
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return WorkspaceDocumentLoad::Invalid {
            diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
        };
    }
    let bytes = match read_complete_file_bounded(&path, MAX_SIRALOS_TOML_BYTES)
    {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return WorkspaceDocumentLoad::Invalid {
                diagnostic: format!(
                    "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
                ),
            };
        }
        BoundedFileRead::NotReadable => {
            return WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
            };
        }
        BoundedFileRead::IoError(_error) => {
            return WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml is unreadable".to_owned(),
            };
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            return WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml is not valid UTF-8.".to_owned(),
            };
        }
    };
    load_workspace_document_text(&text)
}

/// Parse exact already-read workspace-document bytes without touching the
/// filesystem. Writers use this for staged-file verification so
/// credential-bearing bytes are never copied into a second temporary directory.
#[must_use]
pub fn parse_workspace_document_bytes(bytes: &[u8]) -> WorkspaceDocumentLoad {
    if bytes.len() > MAX_WORKSPACE_DOCUMENT_BYTES {
        return WorkspaceDocumentLoad::Invalid {
            diagnostic: format!(
                "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
            ),
        };
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => load_workspace_document_text(&text),
        Err(_) => WorkspaceDocumentLoad::Invalid {
            diagnostic: "siralos.toml is not valid UTF-8.".to_owned(),
        },
    }
}

/// Load one observed workspace-document revision: the parsed load plus the
/// exact bytes' digest/length/identity evidence that the shared observed-write
/// token binds.
///
/// composition/reload seam; callers retain the returned observation and use
/// this same object for all decisions instead of re-reading a second revision.
#[must_use]
pub fn load_workspace_document_snapshot(
    root: &Path,
) -> ObservedFile<WorkspaceDocumentLoad> {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    // An observation that cannot bind a write still carries its truthful
    // diagnostic; it must never become an absent-target authority.
    let unbound = |load: WorkspaceDocumentLoad, digest: String| {
        ObservedFile::from_observation(load, digest, 0, true, None, false)
    };
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ObservedFile::from_observation(
                WorkspaceDocumentLoad::Absent,
                siralos_core::identity::sha256_hex(&[]),
                0,
                false,
                None,
                true,
            );
        }
        Err(_error) => {
            return unbound(
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: "siralos.toml is unreadable".to_owned(),
                },
                siralos_core::identity::sha256_hex(&[]),
            );
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return unbound(
            WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
            },
            siralos_core::identity::sha256_hex(&[]),
        );
    }
    let file_identity = capture_file_identity(&metadata);
    let bytes = match read_complete_file_bounded(&path, MAX_SIRALOS_TOML_BYTES)
    {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return unbound(
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: format!(
                        "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
                    ),
                },
                String::new(),
            );
        }
        BoundedFileRead::NotReadable => {
            return unbound(
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
                },
                String::new(),
            );
        }
        BoundedFileRead::IoError(_error) => {
            return unbound(
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: "siralos.toml is unreadable".to_owned(),
                },
                String::new(),
            );
        }
    };
    let final_metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata)
            if !metadata.file_type().is_symlink() && metadata.is_file() =>
        {
            metadata
        }
        _ => {
            return unbound(
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: "siralos.toml changed while being read"
                        .to_owned(),
                },
                String::new(),
            );
        }
    };
    let final_identity = capture_file_identity(&final_metadata);
    if file_identity != final_identity {
        return unbound(
            WorkspaceDocumentLoad::Invalid {
                diagnostic: "siralos.toml changed while being read".to_owned(),
            },
            String::new(),
        );
    }
    let raw_len = bytes.len();
    let raw_sha256 = siralos_core::identity::sha256_hex(&bytes);
    let load = match String::from_utf8(bytes) {
        Ok(text) => load_workspace_document_text(&text),
        Err(_) => WorkspaceDocumentLoad::Invalid {
            diagnostic: "siralos.toml is not valid UTF-8.".to_owned(),
        },
    };
    let bindable = file_identity.is_some();
    ObservedFile::from_observation(
        load,
        raw_sha256,
        raw_len,
        true,
        file_identity,
        bindable,
    )
}

fn load_workspace_document_text(text: &str) -> WorkspaceDocumentLoad {
    if text.len() > MAX_WORKSPACE_DOCUMENT_BYTES {
        return WorkspaceDocumentLoad::Invalid {
            diagnostic: format!(
                "siralos.toml exceeds the {MAX_WORKSPACE_DOCUMENT_BYTES}-byte bound."
            ),
        };
    }
    if text.trim().is_empty() {
        return WorkspaceDocumentLoad::Absent;
    }
    match parse_workspace_document(text) {
        Ok(document) => {
            if document.context.is_none() && document.skills.is_none() {
                // A document that carries only `[modules]` declares none of
                // the keys this reader owns, so it is absent to this reader.
                WorkspaceDocumentLoad::Absent
            } else {
                WorkspaceDocumentLoad::Loaded(document)
            }
        }
        Err(error) => {
            WorkspaceDocumentLoad::Invalid { diagnostic: error.message }
        }
    }
}

/// Parse exact already-read workspace-document text.
///
/// The recognized top-level key set is closed: `modules`, `context`, and
/// `skills`. Every other key is refused as unknown; the retired `[profile]`
/// table is refused with [`RETIRED_PROFILE_TABLE_MESSAGE`].
///
/// # Errors
///
/// Returns [`WorkspaceDocumentError`] for oversize documents, TOML syntax
/// errors, an unknown top-level key, the retired `[profile]` table, a
/// malformed control, a malformed selection, and entry overflow.
pub fn parse_workspace_document(
    raw: &str,
) -> Result<WorkspaceDocument, WorkspaceDocumentError> {
    if raw.len() > MAX_WORKSPACE_DOCUMENT_BYTES {
        return Err(error(format!(
            "siralos.toml exceeds the {MAX_WORKSPACE_DOCUMENT_BYTES}-byte bound."
        )));
    }
    let value: toml::Value = toml::from_str(raw)
        .map_err(|_| error("siralos.toml does not parse"))?;
    document_from_value(&value)
}

fn document_from_value(
    value: &toml::Value,
) -> Result<WorkspaceDocument, WorkspaceDocumentError> {
    let Some(root) = value.as_table() else {
        return Err(error("The workspace document must be a table."));
    };
    // The closed key set is checked before any value is read, so a refused
    // document can never half-apply. `toml::Table` iterates in key order, so
    // the first offending key is refused deterministically, and by refusal
    // class only - never by a key or a value it carried.
    for key in root.keys() {
        match key.as_str() {
            "modules" | "context" | "skills" => {}
            "profile" => return Err(error(RETIRED_PROFILE_TABLE_MESSAGE)),
            _ => return Err(error(UNKNOWN_TOP_LEVEL_KEY_MESSAGE)),
        }
    }
    let context = match root.get("context") {
        Some(control) => Some(parse_context_control(control)?),
        None => None,
    };
    let skills = match root.get("skills") {
        Some(selection) => Some(parse_skill_selection(selection)?),
        None => None,
    };
    Ok(WorkspaceDocument { context, skills })
}

/// Parse the top-level `context` control (Stage 5.8, decision 54; S3.2):
/// either the inline string form `context = "live"` or a `[context]`
/// table with a bounded `kind` and an optional `digest`. Validation
/// delegates to the frozen 5.3 constructor, so a malformed control makes the
/// whole document not load (5.2 semantics). `live` must not carry a digest.
fn parse_context_control(
    control: &toml::Value,
) -> Result<ContextPolicy, WorkspaceDocumentError> {
    if let Some(kind) = control.as_str() {
        return ContextPolicy::new(kind, None)
            .map_err(|err| error(err.message));
    }
    let Some(table) = control.as_table() else {
        return Err(error("The [context] entry must be a string or a table."));
    };
    for key in table.keys() {
        if key != "kind" && key != "digest" {
            return Err(error("Unknown context field."));
        }
    }
    let Some(kind) = table.get("kind").and_then(toml::Value::as_str) else {
        return Err(error(
            "The [context] entry requires a string kind.".to_owned(),
        ));
    };
    let digest = match table.get("digest") {
        None => None,
        Some(value) => {
            let Some(text) = value.as_str() else {
                return Err(error(
                    "The context digest must be a string.".to_owned(),
                ));
            };
            Some(text)
        }
    };
    if kind == "live" && digest.is_some() {
        return Err(error(
            "The live context control must not carry a digest.".to_owned(),
        ));
    }
    ContextPolicy::new(kind, digest).map_err(|err| error(err.message))
}

/// Parse the top-level `skills` selection (Stage 5.10, decision 56; S3.2):
/// a bounded array of unique, printable skill names.
fn parse_skill_selection(
    selection: &toml::Value,
) -> Result<Vec<String>, WorkspaceDocumentError> {
    let Some(list) = selection.as_array() else {
        return Err(error("The [skills] entry must be an array."));
    };
    let mut names = Vec::new();
    if list.len() > MAX_WORKSPACE_SKILL_ENTRIES {
        return Err(error(
            "The [skills] selection exceeds its entry bound.".to_owned(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for skill_name in list {
        let Some(text) = skill_name.as_str() else {
            return Err(error("Each skill name must be a string.".to_owned()));
        };
        if text.is_empty()
            || text.len() > MAX_WORKSPACE_SKILL_NAME_BYTES
            || text.chars().any(char::is_control)
            || !seen.insert(text)
        {
            return Err(error(
                "Each skill name must be a unique printable name.".to_owned(),
            ));
        }
        names.push(text.to_owned());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_WORKSPACE_DOCUMENT_BYTES, RETIRED_PROFILE_TABLE_MESSAGE,
        SIRALOS_TOML_FILE_NAME, UNKNOWN_TOP_LEVEL_KEY_MESSAGE,
        WorkspaceDocumentLoad, load_workspace_document,
        load_workspace_document_snapshot, parse_workspace_document,
    };
    use siralos_core::context::ContextPolicy;

    fn workspace() -> std::path::PathBuf {
        // Nanosecond time alone can repeat across parallel test threads; the
        // counter makes each fixture directory unique within the process.
        static NEXT_NONCE: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence =
            NEXT_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "siralos-workspace-config-tests-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp root");
        path
    }

    /// S3.3 ACCEPTANCE (a): a workspace that still declares a profile fails
    /// closed with the migration message, and the message names the retired
    /// table and every replacement while echoing no value.
    #[test]
    fn a_declared_profile_table_is_refused_with_the_migration_message() {
        let root = workspace();
        let document = "[profile]\nname = \"dev\"\n\n[profile.permissions]\n\"workspace.write\" = \"deny\"\n";
        std::fs::write(root.join(SIRALOS_TOML_FILE_NAME), document)
            .expect("workspace document");
        let snapshot = load_workspace_document_snapshot(&root);
        let snapshot_debug = format!("{snapshot:?}");
        let WorkspaceDocumentLoad::Invalid { diagnostic } = snapshot.load()
        else {
            panic!("a declared profile must be refused, got {snapshot:?}");
        };
        assert_eq!(diagnostic, RETIRED_PROFILE_TABLE_MESSAGE);
        for expected in
            ["[profile]", "[modules.<id>]", "[context]", "[skills]", "retired"]
        {
            assert!(diagnostic.contains(expected), "{diagnostic}");
        }
        for rendered in [snapshot_debug, diagnostic.clone()] {
            assert!(!rendered.contains("dev"), "{rendered}");
            assert!(!rendered.contains("deny"), "{rendered}");
        }
        // The same refusal reaches the plain loader as a typed invalid state.
        assert_eq!(
            load_workspace_document(&root),
            WorkspaceDocumentLoad::Invalid {
                diagnostic: RETIRED_PROFILE_TABLE_MESSAGE.to_owned(),
            },
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// S3.3 ACCEPTANCE (b): a top-level provider or model key is refused as
    /// unknown, and the refusal names no key and no value.
    #[test]
    fn a_top_level_route_key_is_refused_as_unknown() {
        for document in [
            "provider = \"openai\"\n",
            "model = \"gpt-4o\"\n",
            "provider = \"openai\"\nskills = [\"alpha\"]\n",
        ] {
            let error = parse_workspace_document(document)
                .expect_err("a route key is refused");
            assert_eq!(error.message, UNKNOWN_TOP_LEVEL_KEY_MESSAGE);
            assert!(!error.message.contains("openai"), "{}", error.message);
            assert!(!error.message.contains("gpt-4o"), "{}", error.message);
        }
    }

    /// S3.3 ACCEPTANCE (c): the surviving top-level keys parse and surface.
    #[test]
    fn top_level_context_and_skills_parse_and_surface() {
        let document = parse_workspace_document(
            "context = \"live\"\nskills = [\"alpha\", \"guest\"]\n",
        )
        .expect("valid document");
        assert_eq!(document.context, Some(ContextPolicy::Live));
        assert_eq!(
            document.skills,
            Some(vec!["alpha".to_owned(), "guest".to_owned()])
        );
        let bound = "a".repeat(64);
        let document = parse_workspace_document(&format!(
            "skills = [\"alpha\"]\n\n[context]\nkind = \"pinned\"\ndigest = \"{bound}\"\n",
        ))
        .expect("valid document");
        assert_eq!(
            document.context,
            Some(ContextPolicy::Pinned { digest: bound })
        );
        // A modules-only document (the module loader's namespace) is not an
        // error here; it declares none of this reader's values.
        let empty = parse_workspace_document(
            "[modules.example]\npath = \"example.wasm\"\n",
        )
        .expect("modules are a valid top-level key");
        assert_eq!(empty.context, None);
        assert_eq!(empty.skills, None);
    }

    /// S3.3 ACCEPTANCE (d): an unknown top-level table refuses, while a
    /// well-formed document still loads through the same reader.
    #[test]
    fn an_unknown_top_level_table_is_refused() {
        for document in [
            "[contxt]\nkind = \"live\"\n",
            "[permissions]\n\"workspace.write\" = \"deny\"\n",
            "[sandbox]\nprofile = \"inspect\"\n",
        ] {
            let error = parse_workspace_document(document)
                .expect_err("an unknown table is refused");
            assert_eq!(error.message, UNKNOWN_TOP_LEVEL_KEY_MESSAGE);
            assert!(!error.message.contains("inspect"), "{}", error.message);
            assert!(!error.message.contains("deny"), "{}", error.message);
        }
    }

    #[test]
    fn malformed_controls_and_selections_still_refuse() {
        for (document, expected) in [
            // The frozen constructor refuses a bare string form, and a
            // pinned table with no digest is refused by the same
            // kind/digest pair the frozen 5.3 constructor owns.
            ("context = \"frozen\"\n", "Unknown context control kind"),
            (
                "[context]\nkind = \"live\"\ndigest = \"ab\"\n",
                "must not carry a digest",
            ),
            ("[context]\nkind = \"pinned\"\n", "Unknown context control kind"),
            ("skills = \"alpha\"\n", "must be an array"),
            ("skills = [1]\n", "must be a string"),
            ("skills = [\"a\", \"a\"]\n", "unique printable name"),
        ] {
            let error = parse_workspace_document(document)
                .expect_err("malformed value refused");
            assert!(
                error.message.contains(expected),
                "{} does not contain {expected}",
                error.message
            );
        }
    }

    #[test]
    fn oversized_and_syntactically_invalid_documents_refuse() {
        let oversized = "a".repeat(MAX_WORKSPACE_DOCUMENT_BYTES + 1);
        let error = parse_workspace_document(&oversized)
            .expect_err("oversize refused");
        assert!(error.message.contains("byte bound"), "{}", error.message);
        let error = parse_workspace_document("[context\n")
            .expect_err("syntax refused");
        assert!(error.message.contains("does not parse"), "{}", error.message);
    }

    #[test]
    fn an_empty_document_is_absent_not_invalid() {
        let root = workspace();
        std::fs::write(root.join(SIRALOS_TOML_FILE_NAME), "  \n")
            .expect("workspace document");
        assert_eq!(
            load_workspace_document(&root),
            WorkspaceDocumentLoad::Absent
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
