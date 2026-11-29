//! Bounded workspace-document parsing (Stage 5.1, decision 47; S3.2, ADR
//! 0045).
//!
//! Owns the portable `siralos.toml` workspace declaration shape: the
//! top-level `context` control and `skills` selection, plus the
//! `[profile]` table that still carries a bounded `name`, a bounded
//! `[profile.permissions]` table of capability -> rule strings, and the
//! accepted-but-ignored `modules` filter. Parsing is pure, bounded, and
//! deterministic: the document is size-capped, every capability id and rule
//! string is validated at the boundary, and the output feeds
//! `siralos_core::composition::resolve_profile_overlay` unchanged. No
//! filesystem, network, or process access happens here - callers hand in the
//! document bytes they already hold.
//!
//! **S3.2 (ADR 0045):** the context control and the skill selection left the
//! `[profile]` table. They are top-level keys of the workspace document,
//! and they apply whenever the document validates, whether or not a profile is
//! declared. A document that still declares `[profile.context]` or
//! `[profile.skills]` is refused whole with a message that names the
//! top-level replacement rather than silently ignored. The `[profile]` table
//! itself (name, permissions, modules) survives until S3.3.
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
/// Maximum complete workspace-document size in UTF-8 bytes.
pub const MAX_WORKSPACE_DOCUMENT_BYTES: usize =
    crate::module::manifest::MAX_SIRALOS_TOML_BYTES;
/// Maximum number of skill names selected by one workspace document.
pub const MAX_WORKSPACE_SKILL_ENTRIES: usize = 128;
/// Maximum UTF-8 bytes in one selected skill name.
pub const MAX_WORKSPACE_SKILL_NAME_BYTES: usize = 128;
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
/// generic "mentions a credential => hide" rule must not swallow it.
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

/// The hard refusal for the retired `[profile.context]` control (S3.2).
///
/// It names the retired key and the top-level key that replaced it. Silently
/// ignoring it would leave a repository that believes it configures a context
/// policy while the session composes none.
pub const RETIRED_PROFILE_CONTEXT_MESSAGE: &str = "The [profile.context] key is retired: declare the context control at the top level of siralos.toml instead (context = \"live\", or a [context] table with kind and an optional digest).";

/// The hard refusal for the retired `[profile.skills]` selection (S3.2).
///
/// It names the retired key and the top-level key that replaced it.
pub const RETIRED_PROFILE_SKILLS_MESSAGE: &str = "The [profile.skills] key is retired: declare the skill selection at the top level of siralos.toml instead (skills = [\"name\", ...]).";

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
/// level: they are declared beside `[profile]`, not inside it, and they
/// apply whenever the document validates. `profile` therefore stays
/// `None` for a document that declares only `context` or `skills`.
///
/// The profile record never carries the document-level control or selection:
/// those fields on `ProfileRecord` are retired with the table itself in S3.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDocument {
    /// The `[profile]` table, when the document declares one.
    pub profile: Option<ProfileRecord>,
    /// The top-level context control, when the document declares one.
    pub context: Option<ContextPolicy>,
    /// The top-level skill selection, when the document declares one.
    pub skills: Option<Vec<String>>,
}

/// The bounded workspace-document load outcome (Stage 5.2, decision 48): the
/// validated document when `siralos.toml` declares one, the typed invalid
/// state otherwise. Per decision 48 C3 an invalid state never blocks session
/// composition - the profile is simply not applied, with a truthful diagnostic
/// - so there is no error variant to propagate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum WorkspaceDocumentLoad {
    /// No workspace document, or one that declares none of the recognised
    /// keys (`profile`, `context`, `skills`).
    Absent,
    /// A document that validated. `profile` may still be absent: the context
    /// control and skill selection do not require one.
    Loaded(WorkspaceDocument),
    /// The document exists but did not validate; the diagnostic records why
    /// (unreadable, oversize, non-UTF-8, syntax, or shape violation).
    Invalid {
        /// Truthful reason the document was not loaded.
        diagnostic: String,
    },
}

/// One exact workspace-document observation plus its parsed load.
///
/// The observed-write discipline itself (digest, length, presence, identity,
/// one-shot gate, and the A->B->A refusal) lives in [`crate::atomic`] once;
/// this alias only names the payload it carries.
pub type WorkspaceDocumentSnapshot = ObservedFile<WorkspaceDocumentLoad>;

/// A secret-free, one-shot identity for one observed workspace-document
/// revision (the shared type in [`crate::atomic`]).
pub type WorkspaceDocumentWriteToken = ObservedWriteToken;

/// Load only a secret-free write identity for the workspace document.
///
/// This convenience seam is for frontends that must retain a revision across
/// an approval or form-completion boundary without carrying the parsed
/// document (which still carries the `[profile]` permission overlay) into
/// their state.
#[must_use]
pub fn load_workspace_document_write_token(
    root: &Path,
) -> Option<WorkspaceDocumentWriteToken> {
    load_workspace_document_snapshot(root).write_token()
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
) -> WorkspaceDocumentSnapshot {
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
            if document.profile.is_none()
                && document.context.is_none()
                && document.skills.is_none()
            {
                // A document the product does not recognise (for example one
                // that declares only `[modules]`) is absent, exactly as a
                // missing `[profile]` table used to mean.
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
/// The recognised keys are `[profile]` (name, permissions, modules), the
/// top-level `context` control, and the top-level `skills` selection.
/// Every other top-level key is IGNORED here: S3.3 closes the top-level set,
/// and this slice deliberately does not tighten it early. The retired
/// `[profile.context]` and `[profile.skills]` keys are refused by name.
///
/// # Errors
///
/// Returns [`WorkspaceDocumentError`] for oversize documents, TOML syntax
/// errors, unknown `[profile]` fields, retired keys, malformed
/// names/rules/capability ids, malformed controls, malformed selections, and
/// entry overflow.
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

/// Parse the `[profile]` projection of a workspace document.
///
/// This is the shape the differential `composition-profile` and
/// `composition-effective` subjects consume: the document must validate, it
/// must declare a `[profile]` table, and — unlike the workspace document —
/// it keeps the pre-S3.2 CLOSED top-level key set, so an unknown root key is
/// still refused as `Unknown document field.` The context control and skill
/// selection are document-level (S3.2) and are therefore not part of the
/// returned record; use [`parse_workspace_document`] for the complete
/// document.
///
/// # Errors
///
/// Returns [`WorkspaceDocumentError`] for every reason
/// [`parse_workspace_document`] does, plus a non-`profile` top-level key and
/// a missing `[profile]` table.
pub fn parse_profile_document(
    raw: &str,
) -> Result<ProfileRecord, WorkspaceDocumentError> {
    if raw.len() > MAX_WORKSPACE_DOCUMENT_BYTES {
        return Err(error(format!(
            "The profile document exceeds the {MAX_WORKSPACE_DOCUMENT_BYTES}-byte bound."
        )));
    }
    let value: toml::Value = toml::from_str(raw)
        .map_err(|_| error("The profile document TOML syntax is invalid."))?;
    let Some(root) = value.as_table() else {
        return Err(error("The profile document must be a table."));
    };
    for key in root.keys() {
        if key != "profile" {
            return Err(error("Unknown document field."));
        }
    }
    let document = document_from_value(&value)?;
    document.profile.ok_or_else(|| {
        error("The profile document requires a [profile] table.")
    })
}

fn document_from_value(
    value: &toml::Value,
) -> Result<WorkspaceDocument, WorkspaceDocumentError> {
    let Some(root) = value.as_table() else {
        return Err(error("The workspace document must be a table."));
    };
    let profile = match root.get("profile") {
        Some(profile) => Some(parse_profile_value(profile)?),
        None => None,
    };
    let context = match root.get("context") {
        Some(control) => Some(parse_context_control(control)?),
        None => None,
    };
    let skills = match root.get("skills") {
        Some(selection) => Some(parse_skill_selection(selection)?),
        None => None,
    };
    Ok(WorkspaceDocument { profile, context, skills })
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

/// Validate a `[profile]` table value into a `ProfileRecord`. Shared by
/// [`parse_workspace_document`] (whole-document input) and
/// [`load_workspace_document`] (the shared workspace `siralos.toml`).
///
/// The profile table carries only `name`, `[profile.permissions]`, and
/// the accepted-but-ignored `modules` filter after S3.2. The retired
/// `[profile.context]` and `[profile.skills]` keys are refused here with
/// a message naming the top-level replacement.
///
/// # Errors
///
/// Returns [`WorkspaceDocumentError`] for retired keys, unknown profile
/// fields, malformed names/rules/capability ids, and entry overflow.
pub fn parse_profile_value(
    profile: &toml::Value,
) -> Result<ProfileRecord, WorkspaceDocumentError> {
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
        if key == "context" {
            // S3.2: the control is a top-level key now, so the nested spelling
            // is refused by name rather than ignored.
            return Err(error(RETIRED_PROFILE_CONTEXT_MESSAGE));
        }
        if key == "skills" {
            // S3.2: the selection is a top-level key now.
            return Err(error(RETIRED_PROFILE_SKILLS_MESSAGE));
        }
        if key != "name" && key != "permissions" && key != "modules" {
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
    Ok(ProfileRecord {
        name: name.to_owned(),
        overlay,
        modules,
        // S3.2: the context control and skill selection are document-level.
        // The record's fields carry neither and are removed with the table in
        // S3.3.
        context: None,
        skills: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_WORKSPACE_DOCUMENT_BYTES, SIRALOS_TOML_FILE_NAME,
        WorkspaceDocumentLoad, load_workspace_document,
        load_workspace_document_snapshot, parse_profile_document,
        parse_workspace_document,
    };
    use siralos_core::context::ContextPolicy;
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
            "siralos-workspace-config-tests-{}-{nonce}-{sequence}",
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
            .expect("workspace document");
        let snapshot = load_workspace_document_snapshot(&root);
        let snapshot_debug = format!("{snapshot:?}");
        let WorkspaceDocumentLoad::Invalid { diagnostic } = snapshot.load()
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
        .expect("workspace document");
        let snapshot = load_workspace_document_snapshot(&root);
        let WorkspaceDocumentLoad::Loaded(document) = snapshot.load() else {
            panic!("a route-free document must still load: {snapshot:?}");
        };
        let profile = document.profile.as_ref().expect("profile table");
        assert_eq!(profile.name, "dev");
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

    /// S3.2: both retired nested keys are refused by name, each naming the
    /// top-level key that replaced it, while the top-level spelling loads.
    #[test]
    fn retired_profile_context_and_skills_are_refused_by_name() {
        for (document, retired, replacement) in [
            (
                "[profile]\nname = \"dev\"\ncontext = \"live\"\n",
                "[profile.context]",
                "top level of siralos.toml",
            ),
            (
                "[profile]\nname = \"dev\"\n\n[profile.context]\nkind = \"live\"\n",
                "[profile.context]",
                "top level of siralos.toml",
            ),
            (
                "[profile]\nname = \"dev\"\nskills = [\"alpha\"]\n",
                "[profile.skills]",
                "top level of siralos.toml",
            ),
            (
                "[profile]\nname = \"dev\"\n\n[profile.skills]\nalpha = true\n",
                "[profile.skills]",
                "top level of siralos.toml",
            ),
        ] {
            let error = parse_workspace_document(document)
                .expect_err("a retired key is refused");
            assert!(error.message.contains(retired), "{}", error.message);
            assert!(error.message.contains("retired"), "{}", error.message);
            assert!(error.message.contains(replacement), "{}", error.message);
            // The same refusal reaches the workspace loader as a typed state.
            let root = workspace();
            std::fs::write(root.join(SIRALOS_TOML_FILE_NAME), document)
                .expect("workspace document");
            assert_eq!(
                load_workspace_document(&root),
                WorkspaceDocumentLoad::Invalid {
                    diagnostic: error.message.clone(),
                },
            );
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn parses_a_valid_profile_document() {
        let document = "\n[profile]\nname = \"dev\"\n\n[profile.permissions]\n\"tool.workspace.read\" = \"ask\"\n\"tool.workspace.search\" = \"deny\"\n";
        let record = parse_profile_document(document).expect("valid");
        assert_eq!(record.name, "dev");
        assert_eq!(record.overlay.len(), 2);
        assert_eq!(record.overlay[0].requested, PermissionRule::Ask);
        assert_eq!(record.overlay[1].requested, PermissionRule::Deny);
        // S3.2: the profile record carries neither a control nor a selection.
        assert_eq!(record.context, None);
        assert_eq!(record.skills, None);
    }

    /// ACCEPTANCE (S3.2): the top-level keys produce exactly the values the
    /// retired nested keys produced, through the same 5.3 constructor and the
    /// same bounded name validation.
    #[test]
    fn top_level_context_and_skills_carry_the_same_values() {
        let document = parse_workspace_document(
            "context = \"live\"\nskills = [\"alpha\", \"guest\"]\n\n[profile]\nname = \"dev\"\n",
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
            Some(ContextPolicy::Pinned { digest: bound }),
        );
        assert_eq!(document.skills, Some(vec!["alpha".to_owned()]));
        let absent = parse_workspace_document("[profile]\nname = \"dev\"\n")
            .expect("valid document");
        assert_eq!(absent.context, None);
        assert_eq!(absent.skills, None);
    }

    /// The S3.2 behavioural consequence at this boundary: a document that
    /// declares only the top-level keys loads, with no profile at all.
    #[test]
    fn a_document_without_a_profile_still_carries_context_and_skills() {
        let root = workspace();
        std::fs::write(
            root.join(SIRALOS_TOML_FILE_NAME),
            "context = \"live\"\nskills = [\"alpha\"]\n",
        )
        .expect("workspace document");
        let load = load_workspace_document(&root);
        let WorkspaceDocumentLoad::Loaded(document) = load else {
            panic!("expected a loaded document, got {load:?}");
        };
        assert!(document.profile.is_none());
        assert_eq!(document.context, Some(ContextPolicy::Live));
        assert_eq!(document.skills, Some(vec!["alpha".to_owned()]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_malformed_skills_selections() {
        let non_array = parse_workspace_document("skills = \"alpha\"\n");
        assert!(non_array.is_err());
        let non_string = parse_workspace_document("skills = [\"alpha\", 7]\n");
        assert!(non_string.is_err());
        let duplicate =
            parse_workspace_document("skills = [\"alpha\", \"alpha\"]\n");
        assert!(duplicate.is_err());
        let empty = parse_workspace_document("skills = [\"\"]\n");
        assert!(empty.is_err());
    }

    #[test]
    fn parses_the_context_control_forms() {
        let bound = "a".repeat(64);
        let inline =
            parse_workspace_document("context = \"live\"\n").expect("valid");
        assert_eq!(inline.context, Some(ContextPolicy::Live));
        let tabled = parse_workspace_document(&format!(
            "[context]\nkind = \"pinned\"\ndigest = \"{bound}\"\n",
        ))
        .expect("valid");
        assert_eq!(
            tabled.context,
            Some(ContextPolicy::Pinned { digest: bound }),
        );
        let absent = parse_workspace_document("[profile]\nname = \"dev\"\n")
            .expect("valid");
        assert_eq!(absent.context, None);
    }

    #[test]
    fn rejects_malformed_context_controls() {
        let bound = "a".repeat(64);
        for document in [
            "context = \"wat\"\n",
            "[context]\nkind = \"pinned\"\n",
            "[context]\nkind = \"live\"\ndigest = \"x\"\n",
            "[context]\nkind = \"pinned\"\ndigest = \"zz\"\n",
            "[context]\nkind = \"pinned\"\ndigest = \"x\"\nwat = 1\n",
            "context = 7\n",
            format!(
                "[context]\nkind = \"frozen\"\ndigest = \"{bound}\"\nsurprise = true\n",
            )
                .as_str(),
        ] {
            let error = parse_workspace_document(document)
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
            .expect_err("unknown document field refused");
        assert!(
            error.message.contains("Unknown document field"),
            "{}",
            error.message
        );
        let error =
            parse_profile_document("").expect_err("missing table refused");
        assert!(
            error.message.contains("requires a [profile] table"),
            "{}",
            error.message
        );
        // S3.2 leaves the top-level key set open: S3.3 closes it, so an
        // unknown top-level key is still ignored rather than refused.
        let document = parse_workspace_document(
            "surprise = 1\n\n[profile]\nname = \"x\"\n",
        )
        .expect("unknown top-level key ignored");
        assert!(document.profile.is_some());
    }

    /// S3.2: the top-level parser keeps the retired nested parser's
    /// accept/reject cases and bounds. The only wording change is ownership:
    /// a diagnostic that said "profile context" or "profile skill" now names
    /// the top-level key, and the bracketed key path follows the key.
    #[test]
    fn top_level_control_and_selection_diagnostics_are_named() {
        for (document, expected) in [
            (
                "context = 7\n",
                "The [context] entry must be a string or a table.",
            ),
            ("context = \"wat\"\n", "Unknown context control kind."),
            (
                "[context]\nkind = 7\n",
                "The [context] entry requires a string kind.",
            ),
            (
                "[context]\nkind = \"live\"\nwat = 1\n",
                "Unknown context field.",
            ),
            (
                "[context]\nkind = \"pinned\"\ndigest = 7\n",
                "The context digest must be a string.",
            ),
            (
                "[context]\nkind = \"live\"\ndigest = \"x\"\n",
                "The live context control must not carry a digest.",
            ),
            (
                "[context]\nkind = \"pinned\"\ndigest = \"zz\"\n",
                "A context control digest must be 64 lowercase hex characters.",
            ),
            ("skills = \"alpha\"\n", "The [skills] entry must be an array."),
            ("skills = [\"alpha\", 7]\n", "Each skill name must be a string."),
            (
                "skills = [\"alpha\", \"alpha\"]\n",
                "Each skill name must be a unique printable name.",
            ),
            (
                "skills = [\"\"]\n",
                "Each skill name must be a unique printable name.",
            ),
        ] {
            let error = parse_workspace_document(document)
                .expect_err("malformed top-level key refused");
            assert_eq!(error.message, expected, "{document:?}");
        }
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
            "p".repeat(MAX_WORKSPACE_DOCUMENT_BYTES)
        );
        let error = parse_workspace_document(&oversized)
            .expect_err("document size refused");
        assert!(
            error.message.contains("exceeds the")
                && error.message.contains("byte bound"),
            "{}",
            error.message
        );
    }

    #[test]
    fn loads_a_valid_workspace_document() {
        let root = workspace();
        std::fs::write(
            root.join("siralos.toml"),
            "context = \"live\"\nskills = [\"alpha\"]\n\n[profile]\nname = \"dev\"\n\n[profile.permissions]\n\"tool.workspace.read\" = \"ask\"\n\n[modules]\n\n[modules.guest]\npath = \"guest.wasm\"\ndigest = \"aa\"\n",
        )
        .expect("write record");
        let load = load_workspace_document(&root);
        let WorkspaceDocumentLoad::Loaded(document) = load else {
            panic!("expected a loaded document, got {load:?}");
        };
        let profile = document.profile.expect("profile table");
        assert_eq!(profile.name, "dev");
        assert_eq!(profile.overlay.len(), 1);
        assert_eq!(document.context, Some(ContextPolicy::Live));
        assert_eq!(document.skills, Some(vec!["alpha".to_owned()]));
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
    fn absent_when_no_file_or_no_recognised_keys() {
        let root = workspace();
        assert_eq!(
            load_workspace_document(&root),
            WorkspaceDocumentLoad::Absent,
        );
        std::fs::write(root.join("siralos.toml"), "[other]\nx = 1\n")
            .expect("write record");
        assert_eq!(
            load_workspace_document(&root),
            WorkspaceDocumentLoad::Absent,
        );
        std::fs::write(
            root.join("siralos.toml"),
            "[modules.guest]\npath = \"guest.wasm\"\n",
        )
        .expect("write record");
        assert_eq!(
            load_workspace_document(&root),
            WorkspaceDocumentLoad::Absent,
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
        let load = load_workspace_document(&root);
        let WorkspaceDocumentLoad::Invalid { diagnostic } = load else {
            panic!("expected invalid, got {load:?}");
        };
        assert!(diagnostic.contains("Unknown profile field"));
        std::fs::write(root.join("siralos.toml"), "not toml [[[")
            .expect("write record");
        let load = load_workspace_document(&root);
        let WorkspaceDocumentLoad::Invalid { diagnostic } = load else {
            panic!("expected invalid, got {load:?}");
        };
        assert!(diagnostic.contains("does not parse"));
    }
}
