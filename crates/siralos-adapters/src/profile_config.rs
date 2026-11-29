//! Bounded profile-document parsing (Stage 5.1, decision 47).
//!
//! Owns the portable `siralos.toml` profile declaration shape: a `[profile]`
//! table with a bounded `name`, a bounded `[profile.permissions]` table of
//! capability → rule strings, the context control, and the skill selection.
//! Parsing is pure, bounded, and deterministic: the document is size-capped,
//! unknown keys are rejected, every capability id and rule string is validated
//! at the boundary, and the output feeds
//! `siralos_core::composition::resolve_profile_overlay` unchanged. No
//! filesystem, network, or process access happens here — callers hand in the
//! document bytes they already hold.
//!
//! **S3.1 (ADR 0045):** a workspace can no longer express a provider route. The
//! provider, model, credential, endpoint, protocol, model display name, and the
//! replay flags moved to `~/.siralos/config.json`; a document that still
//! declares one is refused whole (see `RETIRED_ROUTE_MESSAGE`) rather than
//! silently ignored.

use crate::module::manifest::{
    MAX_SIRALOS_TOML_BYTES, SIRALOS_TOML_FILE_NAME,
};
use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};
use siralos_core::composition::{
    MAX_PROFILE_NAME_BYTES, MAX_PROFILE_OVERLAY_ENTRIES, ProfileOverlayEntry,
    ProfileRecord,
};
use siralos_core::context::ContextPolicy;
use siralos_core::tool::capability::CapabilityId;
use siralos_core::tool::permission::PermissionRule;
use std::path::Path;

use crate::atomic::{ObservedFile, ObservedWriteToken};
use crate::workspace::fs::capture_file_identity;
/// Maximum complete profile-document size in UTF-8 bytes.
pub const MAX_PROFILE_DOCUMENT_BYTES: usize =
    crate::module::manifest::MAX_SIRALOS_TOML_BYTES;
/// Maximum number of skill names selected by one profile.
pub const MAX_PROFILE_SKILL_ENTRIES: usize = 128;
/// Maximum UTF-8 bytes in one selected skill name.
pub const MAX_PROFILE_SKILL_NAME_BYTES: usize = 128;
/// Maximum number of selected module ids in one profile.
pub const MAX_PROFILE_MODULE_ENTRIES: usize = 16;
/// Maximum bytes in one selected module id.
pub const MAX_PROFILE_MODULE_ID_BYTES: usize = 64;

/// The route keys a workspace used to declare in `[profile]` (S3.1).
///
/// They are refused before any value is read, so a stale document cannot even
/// describe a route that the product would ignore.
const RETIRED_ROUTE_KEYS: [&str; 8] = [
    "provider",
    "model",
    "credential",
    "endpoint",
    "protocol",
    "model_display_name",
    "record-replay",
    "replay",
];

/// The hard-refusal diagnostic for a workspace that still declares a route.
///
/// Public because the CLI's report projection special-cases exactly these
/// bytes: the message names the key `credential` but never a value, so the
/// generic "mentions a credential ⇒ hide" rule must not swallow it.
///
/// It names the keys and never a value: the retired `credential` key used to
/// hold a literal secret here.
pub const RETIRED_ROUTE_MESSAGE: &str = "The [profile] table cannot declare provider, model, credential, endpoint, protocol, model_display_name, record-replay or replay: the provider route lives in the trusted user configuration (~/.siralos/config.json). Remove the route keys from siralos.toml.";

/// The hard refusal for the retired `[profile.context_system]` opt-in.
///
/// Public for the same reason as [`RETIRED_ROUTE_MESSAGE`]: the CLI's report
/// projection must not hide this fixed host string behind its generic
/// credential filter.
pub const RETIRED_CONTEXT_SYSTEM_MESSAGE: &str = "The [profile.context_system] opt-in is retired: the detailed context pane is no longer configured, and /context remains the inspector view. Remove the table from siralos.toml.";

/// A typed profile-document parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDocumentError {
    /// Deterministic, human-readable reason.
    pub message: String,
}

fn error(message: impl Into<String>) -> ProfileDocumentError {
    ProfileDocumentError { message: message.into() }
}

/// The bounded workspace-profile load outcome (Stage 5.2, decision 48):
/// the profile record when a valid `[profile]` document is present, the
/// typed invalid state otherwise. Per decision 48 C3 an invalid state
/// never blocks session composition - it is simply not applied, with a
/// truthful diagnostic - so there is no error variant to propagate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum WorkspaceProfileLoad {
    /// No `siralos.toml` profile document in the workspace.
    Absent,
    /// A valid profile record was loaded.
    Record(ProfileRecord),
    /// The document exists but the profile was not loaded; the
    /// diagnostic records why (unreadable, oversize, non-UTF-8, syntax,
    /// or shape violation).
    Invalid {
        /// Truthful reason the profile was not loaded.
        diagnostic: String,
    },
}

/// One exact profile-document observation plus its parsed load.
///
/// The observed-write discipline itself (digest, length, presence, identity,
/// one-shot gate, and the A→B→A refusal) lives in [`crate::atomic`] once; this
/// alias only names the payload it carries.
pub type WorkspaceProfileSnapshot = ObservedFile<WorkspaceProfileLoad>;

/// A secret-free, one-shot identity for one observed profile-document
/// revision (the shared type in [`crate::atomic`]).
pub type WorkspaceProfileWriteToken = ObservedWriteToken;

/// Load only a secret-free write identity for the workspace profile.
///
/// This convenience seam is for frontends that must retain a revision across
/// an approval or form-completion boundary without carrying the parsed
/// profile (which may contain a credential) into their state.
#[must_use]
pub fn load_workspace_profile_write_token(
    root: &Path,
) -> Option<WorkspaceProfileWriteToken> {
    load_workspace_profile_snapshot(root).write_token()
}

/// Load the workspace profile from `<root>/siralos.toml`. The workspace
/// record file is shared with `[modules]` (decision 38/39), so this
/// reader validates only the `[profile]` subtree and treats a missing
/// file or missing `[profile]` table as [`WorkspaceProfileLoad::Absent`].
/// The file is lstat-verified as a regular file (symlinks and special
/// files are refused) and byte-bounded before parsing.
#[must_use]
pub fn load_workspace_profile(root: &Path) -> WorkspaceProfileLoad {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WorkspaceProfileLoad::Absent;
        }
        Err(_error) => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml is unreadable".to_owned(),
            };
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return WorkspaceProfileLoad::Invalid {
            diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
        };
    }
    let bytes = match read_complete_file_bounded(&path, MAX_SIRALOS_TOML_BYTES)
    {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: format!(
                    "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
                ),
            };
        }
        BoundedFileRead::NotReadable => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
            };
        }
        BoundedFileRead::IoError(_error) => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml is unreadable".to_owned(),
            };
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml is not valid UTF-8.".to_owned(),
            };
        }
    };
    load_workspace_profile_text(&text)
}

/// Parse exact already-read profile bytes without touching the filesystem.
/// Writers use this for staged-file verification so credential-bearing bytes
/// are never copied into a second temporary directory.
#[must_use]
pub fn parse_workspace_profile_bytes(bytes: &[u8]) -> WorkspaceProfileLoad {
    if bytes.len() > MAX_PROFILE_DOCUMENT_BYTES {
        return WorkspaceProfileLoad::Invalid {
            diagnostic: format!(
                "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
            ),
        };
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => load_workspace_profile_text(&text),
        Err(_) => WorkspaceProfileLoad::Invalid {
            diagnostic: "siralos.toml is not valid UTF-8.".to_owned(),
        },
    }
}

/// Load one observed profile revision: the parsed load plus the exact bytes'
/// digest/length/identity evidence that the shared observed-write token binds.
///
/// composition/reload seam; callers retain the returned observation and use
/// this same object for all decisions instead of re-reading a second revision.
#[must_use]
pub fn load_workspace_profile_snapshot(
    root: &Path,
) -> WorkspaceProfileSnapshot {
    let path = root.join(SIRALOS_TOML_FILE_NAME);
    // An observation that cannot bind a write still carries its truthful
    // diagnostic; it must never become an absent-target authority.
    let unbound = |load: WorkspaceProfileLoad, digest: String| {
        ObservedFile::from_observation(load, digest, 0, true, None, false)
    };
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ObservedFile::from_observation(
                WorkspaceProfileLoad::Absent,
                siralos_core::identity::sha256_hex(&[]),
                0,
                false,
                None,
                true,
            );
        }
        Err(_error) => {
            return unbound(
                WorkspaceProfileLoad::Invalid {
                    diagnostic: "siralos.toml is unreadable".to_owned(),
                },
                siralos_core::identity::sha256_hex(&[]),
            );
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return unbound(
            WorkspaceProfileLoad::Invalid {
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
                WorkspaceProfileLoad::Invalid {
                    diagnostic: format!(
                        "siralos.toml exceeds the {MAX_SIRALOS_TOML_BYTES}-byte bound."
                    ),
                },
                String::new(),
            );
        }
        BoundedFileRead::NotReadable => {
            return unbound(
                WorkspaceProfileLoad::Invalid {
                    diagnostic: "siralos.toml must be a regular file; refusing symlink or special file".to_owned(),
                },
                String::new(),
            );
        }
        BoundedFileRead::IoError(_error) => {
            return unbound(
                WorkspaceProfileLoad::Invalid {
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
                WorkspaceProfileLoad::Invalid {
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
            WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml changed while being read".to_owned(),
            },
            String::new(),
        );
    }
    let raw_len = bytes.len();
    let raw_sha256 = siralos_core::identity::sha256_hex(&bytes);
    let load = match String::from_utf8(bytes) {
        Ok(text) => load_workspace_profile_text(&text),
        Err(_) => WorkspaceProfileLoad::Invalid {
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

fn load_workspace_profile_text(text: &str) -> WorkspaceProfileLoad {
    if text.len() > MAX_PROFILE_DOCUMENT_BYTES {
        return WorkspaceProfileLoad::Invalid {
            diagnostic: format!(
                "siralos.toml exceeds the {MAX_PROFILE_DOCUMENT_BYTES}-byte bound."
            ),
        };
    }
    if text.trim().is_empty() {
        return WorkspaceProfileLoad::Absent;
    }
    let value: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(_) => {
            return WorkspaceProfileLoad::Invalid {
                diagnostic: "siralos.toml does not parse".to_owned(),
            };
        }
    };
    let Some(profile) = value.get("profile") else {
        return WorkspaceProfileLoad::Absent;
    };
    match parse_profile_value(profile) {
        Ok(record) => WorkspaceProfileLoad::Record(record),
        Err(error) => {
            WorkspaceProfileLoad::Invalid { diagnostic: error.message }
        }
    }
}
/// Parse a `[profile]` TOML document into a validated `ProfileRecord`.
/// The record is re-validated by
/// `siralos_core::composition::resolve_profile_overlay`; this boundary
/// enforces the document shape and byte bounds.
///
/// # Errors
///
/// Returns `ProfileDocumentError` for oversize documents, TOML syntax
/// errors, unknown keys, malformed names/rules/capability ids, and entry
/// overflow.
pub fn parse_profile_document(
    raw: &str,
) -> Result<ProfileRecord, ProfileDocumentError> {
    if raw.len() > MAX_PROFILE_DOCUMENT_BYTES {
        return Err(error(format!(
            "The profile document exceeds the {MAX_PROFILE_DOCUMENT_BYTES}-byte bound."
        )));
    }
    let value: toml::Value = toml::from_str(raw)
        .map_err(|_| error("The profile document TOML syntax is invalid."))?;
    let root = value
        .as_table()
        .ok_or_else(|| error("The profile document must be a table."))?;
    for key in root.keys() {
        if key != "profile" {
            return Err(error("Unknown document field."));
        }
    }
    let Some(profile) = value.get("profile") else {
        return Err(error("The profile document requires a [profile] table."));
    };
    parse_profile_value(profile)
}

/// Parse the additive `[profile.context]` control (Stage 5.8, decision
/// 54): either the inline string form `context = "live"` or a
/// `[profile.context]` table with a bounded `kind` and an optional
/// `digest`. Validation delegates to the frozen 5.3 constructor, so a
/// malformed control makes the whole profile not applied (5.2
/// semantics). `live` must not carry a digest.
fn parse_context_control(
    control: &toml::Value,
) -> Result<ContextPolicy, ProfileDocumentError> {
    if let Some(kind) = control.as_str() {
        return ContextPolicy::new(kind, None)
            .map_err(|err| error(err.message));
    }
    let Some(table) = control.as_table() else {
        return Err(error(
            "The [profile.context] entry must be a string or a table.",
        ));
    };
    for key in table.keys() {
        if key != "kind" && key != "digest" {
            return Err(error("Unknown profile context field."));
        }
    }
    let Some(kind) = table.get("kind").and_then(toml::Value::as_str) else {
        return Err(error(
            "The [profile.context] entry requires a string kind.".to_owned(),
        ));
    };
    let digest = match table.get("digest") {
        None => None,
        Some(value) => {
            let Some(text) = value.as_str() else {
                return Err(error(
                    "The profile context digest must be a string.".to_owned(),
                ));
            };
            Some(text)
        }
    };
    if kind == "live" && digest.is_some() {
        return Err(error(
            "The live profile context control must not carry a digest."
                .to_owned(),
        ));
    }
    ContextPolicy::new(kind, digest).map_err(|err| error(err.message))
}
/// Validate a `[profile]` table value into a `ProfileRecord`. Shared by
/// [`parse_profile_document`] (full-document input) and
/// [`load_workspace_profile`] (the `[profile]` subtree of the shared
/// workspace `siralos.toml`).
///
/// # Errors
///
/// Returns `ProfileDocumentError` for unknown profile fields, malformed
/// names/rules/capability ids, and entry overflow.
pub fn parse_profile_value(
    profile: &toml::Value,
) -> Result<ProfileRecord, ProfileDocumentError> {
    let Some(profile_table) = profile.as_table() else {
        return Err(error("The [profile] entry must be a table."));
    };
    for key in profile_table.keys() {
        if RETIRED_ROUTE_KEYS.contains(&key.as_str()) {
            return Err(error(RETIRED_ROUTE_MESSAGE));
        }
        if key == "context_system" {
            // The opt-in retired with the route: no configuration expresses
            // it any more, so a stale document is refused with its own reason
            // instead of a generic unknown-key message.
            return Err(error(RETIRED_CONTEXT_SYSTEM_MESSAGE));
        }
        if key != "name"
            && key != "permissions"
            && key != "modules"
            && key != "context"
            && key != "skills"
        {
            return Err(error("Unknown profile field."));
        }
    }
    let Some(name) = profile.get("name").and_then(toml::Value::as_str) else {
        return Err(error("The [profile] table requires a string name."));
    };
    if name.len() > MAX_PROFILE_NAME_BYTES {
        // Bound and validity are distinct diagnostics: the bound case names the
        // limit, and neither message echoes the rejected name.
        return Err(error("The profile name exceeds the 64-byte bound."));
    }
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(error(
            "The profile name must be non-empty and control-free.",
        ));
    }
    let mut overlay = Vec::new();
    if let Some(permissions) = profile.get("permissions") {
        let Some(table) = permissions.as_table() else {
            return Err(error(
                "The [profile.permissions] entry must be a table.",
            ));
        };
        if table.len() > MAX_PROFILE_OVERLAY_ENTRIES {
            return Err(error(format!(
                "The profile exceeds the {MAX_PROFILE_OVERLAY_ENTRIES}-entry bound."
            )));
        }
        for (capability, rule) in table {
            let capability_id =
                CapabilityId::parse(capability).map_err(|_| {
                    error("The profile contains an invalid capability id.")
                })?;
            let Some(rule_text) = rule.as_str() else {
                return Err(error(
                    "The rule for a profile capability must be a string."
                        .to_owned(),
                ));
            };
            let requested = PermissionRule::parse(rule_text).ok_or_else(|| {
                error("The rule for a profile capability must be one of allow, ask, deny.")
            })?;
            overlay.push(ProfileOverlayEntry {
                capability: capability_id,
                requested,
            });
        }
    }
    let mut modules: Option<Vec<String>> = None;
    if let Some(selection) = profile.get("modules") {
        let Some(list) = selection.as_array() else {
            return Err(error(
                "The [profile.modules] entry must be an array.",
            ));
        };
        let mut ids = Vec::new();
        if list.len() > MAX_PROFILE_MODULE_ENTRIES {
            return Err(error(
                "The [profile.modules] selection exceeds its entry bound."
                    .to_owned(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for id in list {
            let Some(text) = id.as_str() else {
                return Err(error(
                    "Each profile module id must be a string.".to_owned(),
                ));
            };
            if text.is_empty()
                || text.len() > MAX_PROFILE_MODULE_ID_BYTES
                || text.chars().any(char::is_control)
                || !seen.insert(text)
            {
                return Err(error(
                    "Each profile module id must be a unique printable name."
                        .to_owned(),
                ));
            }
            ids.push(text.to_owned());
        }
        modules = Some(ids);
    }
    let mut context: Option<ContextPolicy> = None;
    if let Some(control) = profile.get("context") {
        context = Some(parse_context_control(control)?);
    }
    let mut skills: Option<Vec<String>> = None;
    if let Some(selection) = profile.get("skills") {
        let Some(list) = selection.as_array() else {
            return Err(error("The [profile.skills] entry must be an array."));
        };
        let mut names = Vec::new();
        if list.len() > MAX_PROFILE_SKILL_ENTRIES {
            return Err(error(
                "The [profile.skills] selection exceeds its entry bound."
                    .to_owned(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for skill_name in list {
            let Some(text) = skill_name.as_str() else {
                return Err(error(
                    "Each profile skill name must be a string.".to_owned(),
                ));
            };
            if text.is_empty()
                || text.len() > MAX_PROFILE_SKILL_NAME_BYTES
                || text.chars().any(char::is_control)
                || !seen.insert(text)
            {
                return Err(error(
                    "Each profile skill name must be a unique printable name."
                        .to_owned(),
                ));
            }
            names.push(text.to_owned());
        }
        skills = Some(names);
    }
    Ok(ProfileRecord {
        name: name.to_owned(),
        overlay,
        modules,
        context,
        skills,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PROFILE_DOCUMENT_BYTES, SIRALOS_TOML_FILE_NAME,
        WorkspaceProfileLoad, load_workspace_profile_snapshot,
        parse_profile_document,
    };
    use siralos_core::tool::permission::PermissionRule;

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
            "siralos-profile-tests-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp root");
        path
    }

    #[test]
    fn a_declared_route_is_refused_without_echoing_its_values() {
        // S3.1: a workspace used to declare the route here. It is now refused
        // whole, and neither the diagnostic nor any Debug output may echo the
        // retired credential or endpoint values.
        let root = workspace();
        let document = "[profile]\nname = \"dev\"\ncredential = \"key:literal-secret\"\nendpoint = \"https://user:pass@example.com/v1?token=top-secret\"\n";
        std::fs::write(root.join(SIRALOS_TOML_FILE_NAME), document)
            .expect("profile document");
        let snapshot = load_workspace_profile_snapshot(&root);
        let snapshot_debug = format!("{snapshot:?}");
        let WorkspaceProfileLoad::Invalid { diagnostic } = snapshot.load()
        else {
            panic!("a declared route must be refused, got {snapshot:?}");
        };
        assert!(
            diagnostic.contains("cannot declare provider"),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("~/.siralos/config.json"), "{diagnostic}");
        for rendered in [snapshot_debug, diagnostic.clone()] {
            assert!(!rendered.contains("literal-secret"), "{rendered}");
            assert!(!rendered.contains("top-secret"), "{rendered}");
            assert!(!rendered.contains("user:pass"), "{rendered}");
        }
        // A route-free document still loads: the refusal is the route keys,
        // never the profile shape itself.
        std::fs::write(
            root.join(SIRALOS_TOML_FILE_NAME),
            "[profile]\nname = \"dev\"\n",
        )
        .expect("profile document");
        let snapshot = load_workspace_profile_snapshot(&root);
        let WorkspaceProfileLoad::Record(record) = snapshot.load() else {
            panic!("a route-free profile must still load: {snapshot:?}");
        };
        assert_eq!(record.name, "dev");
        let _ = std::fs::remove_dir_all(root);
    }

    /// S3.1: the retired context-system opt-in is refused with its own
    /// reason, and the refusal names the table without echoing source text.
    #[test]
    fn retired_context_system_is_refused_with_its_own_reason() {
        let error = parse_profile_document(
            "[profile]\nname = \"dev\"\n\n[profile.context_system]\nenabled = true\n",
        )
        .expect_err("the retired opt-in is refused");
        assert!(
            error.message.contains("[profile.context_system]"),
            "{}",
            error.message
        );
        assert!(error.message.contains("retired"), "{}", error.message);
    }

    #[test]
    fn parses_a_valid_document() {
        let document = "\n[profile]\nname = \"dev\"\n\n[profile.permissions]\n\"tool.workspace.read\" = \"ask\"\n\"tool.workspace.search\" = \"deny\"\n";
        let record = parse_profile_document(document).expect("valid");
        assert_eq!(record.name, "dev");
        assert_eq!(record.overlay.len(), 2);
        assert_eq!(record.overlay[0].requested, PermissionRule::Ask);
        assert_eq!(record.overlay[1].requested, PermissionRule::Deny);
    }

    #[test]
    fn parses_the_skills_selection_forms() {
        let document =
            "\n[profile]\nname = \"dev\"\nskills = [\"alpha\", \"guest\"]\n";
        let record = parse_profile_document(document).expect("valid");
        assert_eq!(
            record.skills,
            Some(vec!["alpha".to_owned(), "guest".to_owned()])
        );
        let absent = parse_profile_document("\n[profile]\nname = \"dev\"\n")
            .expect("valid");
        assert_eq!(absent.skills, None);
    }

    #[test]
    fn rejects_malformed_skills_selections() {
        let non_array = parse_profile_document(
            "\n[profile]\nname = \"dev\"\nskills = \"alpha\"\n",
        );
        assert!(non_array.is_err());
        let non_string = parse_profile_document(
            "\n[profile]\nname = \"dev\"\nskills = [\"alpha\", 7]\n",
        );
        assert!(non_string.is_err());
    }
    #[test]
    fn parses_the_context_control_forms() {
        let bound = "a".repeat(64);
        let inline = "\n[profile]\nname = \"dev\"\ncontext = \"live\"\n";
        let record = parse_profile_document(inline).expect("valid");
        assert!(matches!(
            record.context,
            Some(siralos_core::context::ContextPolicy::Live)
        ));
        let tabled = format!(
            "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"pinned\"\ndigest = \"{bound}\"\n",
        );
        let record = parse_profile_document(&tabled).expect("valid");
        assert!(matches!(
            record.context,
            Some(siralos_core::context::ContextPolicy::Pinned { .. })
        ));
        let absent = "\n[profile]\nname = \"dev\"\n";
        let record = parse_profile_document(absent).expect("valid");
        assert_eq!(record.context, None);
    }

    #[test]
    fn rejects_malformed_context_controls() {
        let bound = "a".repeat(64);
        for document in [
            "\n[profile]\nname = \"dev\"\ncontext = \"wat\"\n",
            "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"pinned\"\n",
            "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"live\"\ndigest = \"x\"\n",
            "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"pinned\"\ndigest = \"zz\"\n",
            "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"pinned\"\ndigest = \"x\"\nwat = 1\n",
            "\n[profile]\nname = \"dev\"\ncontext = 7\n",
            format!(
                "\n[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"frozen\"\ndigest = \"{bound}\"\nsurprise = true\n",
            )
                .as_str(),
        ] {
            let error = parse_profile_document(document)
                .expect_err("malformed control refused");
            assert!(!error.message.is_empty());
        }
    }
    #[test]
    fn rejects_unknown_fields_and_bad_rules() {
        let error =
            parse_profile_document("[profile]\nname = \"x\"\nextra = 1\n")
                .expect_err("unknown field refused");
        assert!(error.message.contains("Unknown profile field"));
        let error = parse_profile_document(
            "[profile]\nname = \"x\"\n\n[profile.permissions]\n\"tool.a\" = \"grant\"\n",
        )
        .expect_err("bad rule refused");
        assert!(error.message.contains("allow, ask, deny"));
        let error = parse_profile_document("[other]\nname = \"x\"\n")
            .expect_err("missing table refused");
        assert!(error.message.contains("Unknown document field"));
    }

    #[test]
    fn enforces_byte_bounds() {
        let name = "a".repeat(65);
        let document = format!("[profile]\nname = \"{name}\"\n");
        let error =
            parse_profile_document(&document).expect_err("name refused");
        // The bound case names the limit and never the rejected name; the
        // control-free case is a distinct diagnostic.
        assert!(error.message.contains("64-byte bound"));
        assert!(!error.message.contains(&name));
        let control = "[profile]\nname = \"a\\u0001b\"\n";
        let error = parse_profile_document(control)
            .expect_err("control character refused");
        assert!(error.message.contains("control-free"));
        let oversized = format!(
            "[profile]\nname = \"big\"\n\n[profile.permissions]\n\"c.x\" = \"deny\"\n\n[padding]\nvalue = \"{}\"\n",
            "p".repeat(MAX_PROFILE_DOCUMENT_BYTES)
        );
        let error = parse_profile_document(&oversized)
            .expect_err("document size refused");
        assert!(error.message.contains("document exceeds"));
    }

    #[test]
    fn loads_a_valid_workspace_profile() {
        let root = workspace();
        std::fs::write(
            root.join("siralos.toml"),
            "\n[profile]\nname = \"dev\"\n\n[profile.permissions]\n\"tool.workspace.read\" = \"ask\"\n\n[modules]\n\n[modules.guest]\npath = \"guest.wasm\"\ndigest = \"aa\"\n",
        )
        .expect("write record");
        let load = super::load_workspace_profile(&root);
        let super::WorkspaceProfileLoad::Record(record) = load else {
            panic!("expected a record, got {load:?}");
        };
        assert_eq!(record.name, "dev");
        assert_eq!(record.overlay.len(), 1);
    }

    #[test]
    fn profile_modules_parse_and_validate() {
        let document = r#"
[profile]
name = "dev"
modules = ["guest", "alpha"]

[profile.permissions]
"tool.workspace.read" = "ask"
"#;
        let record = parse_profile_document(document).expect("parsed");
        assert_eq!(
            record.modules,
            Some(vec!["guest".to_owned(), "alpha".to_owned()])
        );
        let duplicate = r#"
[profile]
name = "dev"
modules = ["guest", "guest"]
"#;
        let error = parse_profile_document(duplicate)
            .expect_err("dup refused at parse");
        assert!(
            error.message.contains("unique printable name"),
            "{}",
            error.message
        );
        let malformed = r#"
[profile]
name = "dev"
modules = [7]
"#;
        let error = parse_profile_document(malformed).expect_err("type");
        assert!(error.message.contains("must be a string"));
        let unknown = r#"
[profile]
name = "dev"
widgets = ["x"]
"#;
        let error = parse_profile_document(unknown).expect_err("unknown");
        assert!(error.message.contains("Unknown profile field"));
    }

    #[test]
    fn absent_when_no_file_or_no_profile_table() {
        let root = workspace();
        assert_eq!(
            super::load_workspace_profile(&root),
            super::WorkspaceProfileLoad::Absent,
        );
        std::fs::write(root.join("siralos.toml"), "[other]\nx = 1\n")
            .expect("write record");
        assert_eq!(
            super::load_workspace_profile(&root),
            super::WorkspaceProfileLoad::Absent,
        );
    }

    #[test]
    fn invalid_documents_are_typed_not_applied() {
        let root = workspace();
        std::fs::write(
            root.join("siralos.toml"),
            "[profile]\nname = \"x\"\nextra = 1\n",
        )
        .expect("write record");
        let load = super::load_workspace_profile(&root);
        let super::WorkspaceProfileLoad::Invalid { diagnostic } = load else {
            panic!("expected invalid, got {load:?}");
        };
        assert!(diagnostic.contains("Unknown profile field"));
        std::fs::write(root.join("siralos.toml"), "not toml [[[")
            .expect("write record");
        let load = super::load_workspace_profile(&root);
        let super::WorkspaceProfileLoad::Invalid { diagnostic } = load else {
            panic!("expected invalid, got {load:?}");
        };
        assert!(diagnostic.contains("does not parse"));
    }
}
