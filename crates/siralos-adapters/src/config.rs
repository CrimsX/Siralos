//! User-level configuration loading and structural validation (Stage 3R R7.4).
//!
//! This module owns the external `~/.siralos/config.json` format: path
//! discovery is read-only, files are lstat-checked and bounded, JSON is
//! decoded strictly, and every accepted field is validated at its boundary.
//! The CLI composition root owns overrides and the provider/reference policy
//! decisions that consume this value. No configuration authority is added to
//! `siralos-core`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::paths::{StateDirError, state_dir};
use crate::workspace::fs::{
    BoundedFileRead, decode_utf8, read_complete_file_bounded,
};
use siralos_core::composition::{Protocol, ProviderRoute};

/// Maximum complete configuration-file size, including the JSON bytes.
pub const MAX_CONFIG_FILE_BYTES: usize = 1024 * 1024;
/// Maximum configured Godot installations.
pub const MAX_GODOT_INSTALLATIONS: usize = 16;
/// Maximum configured references.
pub const MAX_REFERENCES: usize = 16;
/// Maximum installation and reference identifier length.
pub const MAX_IDENTIFIER_LENGTH: usize = 64;
/// Maximum configured review-provider identifier length.
pub const MAX_REVIEW_PROVIDER_LENGTH: usize = 128;
/// Module approval binds an exact 64-character SHA-256 digest.
pub const MODULE_APPROVAL_DIGEST_LENGTH: usize = 64;
/// Maximum module id length in one Host-owned module approval.
pub const MAX_MODULE_APPROVAL_ID_LENGTH: usize = 64;

/// Maximum module ABI length in one Host-owned module approval.
pub const MAX_MODULE_APPROVAL_ABI_LENGTH: usize = 128;
/// Maximum reference description size in UTF-8 bytes.
pub const MAX_REFERENCE_DESCRIPTION_BYTES: usize = 512;
/// Maximum local-directory reference path length.
pub const MAX_LOCAL_REFERENCE_PATH_LENGTH: usize = 4096;
/// Maximum repository origin length.
pub const MAX_REPOSITORY_LENGTH: usize = 2048;
/// Maximum commit pin length.
pub const MAX_COMMIT_LENGTH: usize = 64;
/// Maximum tag and branch pin length.
pub const MAX_TAG_OR_BRANCH_LENGTH: usize = 128;

/// User-supplied Godot edition hint. It is only a hint and is not engine
/// discovery or semantic edition selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserGodotEditionHint {
    /// Standard Godot edition hint.
    Standard,
    /// .NET Godot edition hint.
    Dotnet,
    /// No edition hint.
    Unknown,
}

impl UserGodotEditionHint {
    /// Return the external configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Dotnet => "dotnet",
            Self::Unknown => "unknown",
        }
    }
}

/// One structurally valid configured installation.
#[derive(Clone, PartialEq, Eq)]
pub struct UserGodotInstallationConfig {
    /// Absolute installation path as supplied by the user.
    pub path: String,
    /// Non-authoritative edition hint.
    pub edition_hint: UserGodotEditionHint,
}

impl fmt::Debug for UserGodotInstallationConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserGodotInstallationConfig")
            .field("path", &"[PATH HIDDEN]")
            .field("edition_hint", &self.edition_hint)
            .finish()
    }
}

/// Generic Godot configuration envelope. R8/R9 own semantic selection and
/// PATH/engine behavior; this type deliberately does not implement them.
#[derive(Clone, PartialEq, Eq)]
pub struct UserGodotConfig {
    /// Optional configured installation id.
    pub active_installation: Option<String>,
    /// Configured installation map in deterministic key order.
    pub installations: BTreeMap<String, UserGodotInstallationConfig>,
    /// Whether the future Godot adapter may use fixed-name PATH discovery.
    pub discover_on_path: bool,
}

impl fmt::Debug for UserGodotConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserGodotConfig")
            .field(
                "active_installation",
                &self.active_installation.as_ref().map(|_| "[CONFIGURED]"),
            )
            .field("installation_count", &self.installations.len())
            .field("discover_on_path", &self.discover_on_path)
            .finish()
    }
}

/// Quality configuration accepted at R7.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserQualityConfig {
    /// Optional registered reviewer provider id.
    pub review_provider: Option<String>,
}

/// Reference declaration kind in the external flattened config format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserReferenceKind {
    /// A local directory reference.
    LocalDirectory,
    /// A repository reference.
    Repository,
}

impl UserReferenceKind {
    /// Return the external configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalDirectory => "local-directory",
            Self::Repository => "repository",
        }
    }
}

/// Repository ref pin in the external config format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserRepositoryRef {
    /// Immutable hexadecimal commit pin.
    Commit(String),
    /// Tag pin.
    Tag(String),
    /// Branch pin, which remains mutable until a later resolver policy.
    Branch(String),
}

impl UserRepositoryRef {
    /// Return the ref kind spelling.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Commit(_) => "commit",
            Self::Tag(_) => "tag",
            Self::Branch(_) => "branch",
        }
    }

    /// Return the pin value.
    pub fn value(&self) -> &str {
        match self {
            Self::Commit(value) | Self::Tag(value) | Self::Branch(value) => {
                value
            }
        }
    }
}

/// One structurally valid external reference declaration. Semantic source
/// validation is exposed separately because the TypeScript application keeps
/// invalid reference declarations nonfatal at startup.
#[derive(Clone, PartialEq, Eq)]
pub struct UserReferenceConfig {
    /// Reference source kind.
    pub kind: UserReferenceKind,
    /// Flattened local-directory path, when applicable.
    pub path: Option<String>,
    /// Flattened repository origin, when applicable.
    pub repository: Option<String>,
    /// Optional repository pin.
    pub reference: Option<UserRepositoryRef>,
    /// Optional bounded description.
    pub description: Option<String>,
}

impl fmt::Debug for UserReferenceConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserReferenceConfig")
            .field("kind", &self.kind)
            .field("path", &self.path.as_ref().map(|_| "[PATH HIDDEN]"))
            .field(
                "repository",
                &self.repository.as_ref().map(|_| "[URI HIDDEN]"),
            )
            .field(
                "reference",
                &self.reference.as_ref().map(|_| "[PROJECTED]"),
            )
            .field(
                "description",
                &self.description.as_ref().map(|_| "[PROJECTED]"),
            )
            .finish()
    }
}

/// Host-owned approval for one prebuilt module artifact.
///
/// The workspace `[modules]` declaration is only the requested selection:
/// the module approval binds one module tuple and deliberately excludes the
/// authorizing an artifact requires this exact `(id, abi, digest)` tuple in
/// the trusted user configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleApproval {
    /// Exact module id the approval binds.
    pub id: String,
    /// Exact module ABI version the approval binds.
    pub abi: String,
    /// Exact component SHA-256 (hex, without the `sha256:` prefix).
    pub digest: String,
}

/// Parsed user configuration with all absent sections materialized to their
/// deterministic defaults.
#[derive(Clone, PartialEq, Eq)]
pub struct UserConfig {
    /// Generic Godot envelope.
    pub godot: UserGodotConfig,
    /// Quality provider selection.
    pub quality: UserQualityConfig,
    /// External reference declarations.
    pub references: BTreeMap<String, UserReferenceConfig>,
    /// The trusted provider route (S3.1): provider, model, credential,
    /// endpoint, protocol, display name, and the replay flags. A workspace can
    /// no longer express any of these.
    pub provider: ProviderRoute,
    /// Optional exact tuple approval for one prebuilt module artifact.
    pub module_approval: Option<ModuleApproval>,
}

impl fmt::Debug for UserConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserConfig")
            .field("godot", &self.godot)
            .field("quality", &self.quality)
            .field("reference_count", &self.references.len())
            .field("provider", &self.provider)
            .field(
                "module_approval",
                &self.module_approval.as_ref().map(|_| "[APPROVED]"),
            )
            .finish()
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            godot: UserGodotConfig {
                active_installation: None,
                installations: BTreeMap::new(),
                discover_on_path: true,
            },
            quality: UserQualityConfig { review_provider: None },
            references: BTreeMap::new(),
            provider: ProviderRoute::absent(),
            module_approval: None,
        }
    }
}

/// Stable error categories for diagnostics and differential canonicalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigErrorCategory {
    /// The process home directory could not be resolved.
    NoHomeDirectory,
    /// The path could not be inspected or read.
    CannotRead,
    /// The path is a symlink or non-regular file.
    NotRegular,
    /// The complete file exceeds the one-MiB bound.
    TooLarge,
    /// The complete file is not UTF-8.
    InvalidUtf8,
    /// The complete UTF-8 file is not valid JSON.
    InvalidJson,
    /// JSON shape or value validation failed.
    InvalidValue,
}

impl ConfigErrorCategory {
    /// Return the stable diagnostic category.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoHomeDirectory => "NO_HOME_DIRECTORY",
            Self::CannotRead => "CANNOT_READ",
            Self::NotRegular => "NOT_REGULAR",
            Self::TooLarge => "TOO_LARGE",
            Self::InvalidUtf8 => "INVALID_UTF8",
            Self::InvalidJson => "INVALID_JSON",
            Self::InvalidValue => "INVALID_VALUE",
        }
    }
}

/// User configuration failure. The message is suitable for a CLI diagnostic
/// after the caller has chosen whether to expose the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    category: ConfigErrorCategory,
    message: String,
}

impl ConfigError {
    fn new(category: ConfigErrorCategory, message: impl Into<String>) -> Self {
        Self { category, message: message.into() }
    }

    /// Return the stable diagnostic category.
    pub const fn category(&self) -> ConfigErrorCategory {
        self.category
    }

    /// Return the user-facing diagnostic message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<StateDirError> for ConfigError {
    fn from(error: StateDirError) -> Self {
        Self::new(ConfigErrorCategory::NoHomeDirectory, error.to_string())
    }
}

/// Resolve the default user configuration path without creating its parent.
pub fn default_user_config_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("config.json"))
}

/// Load one user configuration file using the bounded complete-read
/// primitive. Missing files return defaults and never create a directory or
/// file. Symlinks and non-regular files are rejected before opening.
pub fn load_user_config(path: &Path) -> Result<UserConfig, ConfigError> {
    if let Some(parent) =
        path.parent().filter(|parent| !parent.as_os_str().is_empty())
    {
        // The leaf is lstat-checked below; a redirected state directory would
        // still point the read at a file the user never configured. Ancestor
        // directories above the immediate parent are not constrained here: a
        // home directory may legitimately live under a junction.
        match std::fs::symlink_metadata(parent) {
            Ok(metadata)
                if crate::workspace::fs::is_link_or_reparse(&metadata)
                    || !metadata.is_dir() =>
            {
                return Err(ConfigError::new(
                    ConfigErrorCategory::NotRegular,
                    "Siralos configuration directory (path hidden) must be a real directory."
                        .to_owned(),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // An absent state directory is an absent configuration, and
                // this loader never creates one.
                return Ok(UserConfig::default());
            }
            Err(_error) => {
                return Err(ConfigError::new(
                    ConfigErrorCategory::CannotRead,
                    "Cannot read Siralos configuration (path hidden)."
                        .to_owned(),
                ));
            }
        }
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(UserConfig::default());
        }
        Err(_error) => {
            return Err(ConfigError::new(
                ConfigErrorCategory::CannotRead,
                "Cannot read Siralos configuration (path hidden).".to_owned(),
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ConfigError::new(
            ConfigErrorCategory::NotRegular,
            "Siralos configuration (path hidden) is not a regular file."
                .to_owned(),
        ));
    }
    if metadata.len() > MAX_CONFIG_FILE_BYTES as u64 {
        return Err(ConfigError::new(
            ConfigErrorCategory::TooLarge,
            format!(
                "Siralos configuration (path hidden) exceeds the {MAX_CONFIG_FILE_BYTES}-byte limit."
            ),
        ));
    }
    let bytes = match read_complete_file_bounded(path, MAX_CONFIG_FILE_BYTES) {
        BoundedFileRead::Complete(bytes) => bytes,
        BoundedFileRead::TooLarge => {
            return Err(ConfigError::new(
                ConfigErrorCategory::TooLarge,
                format!(
                    "Siralos configuration (path hidden) could not be read within the {MAX_CONFIG_FILE_BYTES}-byte limit."
                ),
            ));
        }
        BoundedFileRead::NotReadable => {
            return Err(ConfigError::new(
                ConfigErrorCategory::CannotRead,
                format!(
                    "Siralos configuration (path hidden) could not be read within the {MAX_CONFIG_FILE_BYTES}-byte limit."
                ),
            ));
        }
        BoundedFileRead::IoError(_error) => {
            return Err(ConfigError::new(
                ConfigErrorCategory::CannotRead,
                "Cannot read Siralos configuration (path hidden).".to_owned(),
            ));
        }
    };
    let content = decode_utf8(&bytes).ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidUtf8,
            "Siralos configuration (path hidden) is not valid UTF-8."
                .to_owned(),
        )
    })?;
    let value: Value = serde_json::from_str(&content).map_err(|_error| {
        ConfigError::new(
            ConfigErrorCategory::InvalidJson,
            "Siralos configuration at path hidden is not valid JSON."
                .to_owned(),
        )
    })?;
    parse_user_config(&value)
}

/// Stable state of the selected configuration path for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigurationFileState {
    /// The path exists and is a regular file.
    Readable,
    /// The path does not exist.
    Missing,
    /// The path exists but is not a readable regular config file.
    Unreadable,
}

impl ConfigurationFileState {
    /// Return the stable diagnostic spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Readable => "readable",
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
        }
    }
}

/// One fixed-order configuration section presence entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationSectionPresence {
    /// The section name.
    pub name: &'static str,
    /// Whether the raw JSON object declared the section.
    pub present: bool,
}

/// Read-only configuration diagnostics. It reuses [`load_user_config`] as
/// the single validator and never exposes credential values or environment
/// variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationDiagnostics {
    /// Whether loading and validation succeeded, including a missing file.
    pub loaded: bool,
    /// Fixed-order section presence entries.
    pub sections: Vec<ConfigurationSectionPresence>,
    /// Unknown fields are rejected by the validator, so this remains empty.
    pub unknown_fields: Vec<String>,
    /// Validation errors, when loading failed.
    pub validation_errors: Vec<String>,
    /// Credential references; R7.4 has no credential-bearing config.
    pub credential_refs: Vec<String>,
    /// Whether an explicit override is in use; the CLI supplies this context.
    pub override_in_use: bool,
    /// Readability state of the selected path.
    pub file_state: ConfigurationFileState,
}

/// Read configuration diagnostics without creating or mutating anything.
pub fn read_configuration_diagnostics(
    path: &Path,
) -> ConfigurationDiagnostics {
    let file_state = match std::fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file() && !metadata.file_type().is_symlink() =>
        {
            ConfigurationFileState::Readable
        }
        Ok(_) => ConfigurationFileState::Unreadable,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ConfigurationFileState::Missing
        }
        Err(_) => ConfigurationFileState::Unreadable,
    };
    // The diagnostics projection is a digest-bound differential contract: any
    // move in this list is a reviewed corpus amendment, not a code change. The
    // `sandbox` section left with ADR 0045, and S3.1 added `provider`; both
    // moves are pinned by `user-config-matrix.fixed-posture` and the v99
    // supersessions, so the list always names exactly the sections the parser
    // accepts.
    let mut sections = [
        ConfigurationSectionPresence { name: "godot", present: false },
        ConfigurationSectionPresence { name: "quality", present: false },
        ConfigurationSectionPresence { name: "references", present: false },
        ConfigurationSectionPresence { name: "provider", present: false },
    ];
    if let BoundedFileRead::Complete(bytes) =
        read_complete_file_bounded(path, MAX_CONFIG_FILE_BYTES)
    {
        if let Some(value) = decode_utf8(&bytes)
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_object().cloned())
        {
            for section in &mut sections {
                section.present = value.contains_key(section.name);
            }
        }
    }
    let validation_errors = match load_user_config(path) {
        Ok(_) => Vec::new(),
        Err(error) => vec![error.to_string()],
    };
    ConfigurationDiagnostics {
        loaded: validation_errors.is_empty(),
        sections: sections.to_vec(),
        unknown_fields: Vec::new(),
        validation_errors,
        credential_refs: Vec::new(),
        override_in_use: false,
        file_state,
    }
}

/// Parse the JSON representation without accessing the filesystem.
pub fn parse_user_config(value: &Value) -> Result<UserConfig, ConfigError> {
    let root = object(value, "Siralos configuration")?;
    if first_unknown(
        root,
        &["godot", "quality", "references", "provider", "moduleApproval"],
    )
    .is_some()
    {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "Unknown Siralos configuration section.".to_owned(),
        ));
    }
    Ok(UserConfig {
        godot: match root.get("godot") {
            Some(value) => parse_godot(value)?,
            None => UserConfig::default().godot,
        },
        quality: match root.get("quality") {
            Some(value) => parse_quality(value)?,
            None => UserConfig::default().quality,
        },
        references: match root.get("references") {
            Some(value) => parse_references(value)?,
            None => BTreeMap::new(),
        },
        provider: match root.get("provider") {
            Some(value) => parse_provider(value)?,
            None => ProviderRoute::absent(),
        },
        module_approval: match root.get("moduleApproval") {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_module_approval(value)?),
        },
    })
}

fn object<'a>(
    value: &'a Value,
    subject: &str,
) -> Result<&'a Map<String, Value>, ConfigError> {
    value.as_object().ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("{subject} must be a JSON object."),
        )
    })
}

fn reject_unknown(
    object: &Map<String, Value>,
    allowed: &[&str],
    subject: &str,
) -> Result<(), ConfigError> {
    if first_unknown(object, allowed).is_some() {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("Unknown {subject} key."),
        ));
    }
    Ok(())
}

fn first_unknown<'a>(
    object: &'a Map<String, Value>,
    allowed: &[&str],
) -> Option<&'a str> {
    object
        .keys()
        .find(|key| !allowed.contains(&key.as_str()))
        .map(String::as_str)
}

fn string_value<'a>(
    value: &'a Value,
    subject: &str,
) -> Result<&'a str, ConfigError> {
    value.as_str().ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("{subject} must be a string."),
        )
    })
}

fn parse_quality(value: &Value) -> Result<UserQualityConfig, ConfigError> {
    let object = object(value, "Siralos configuration section \"quality\"")?;
    reject_unknown(
        object,
        &["reviewProvider"],
        "Siralos quality configuration",
    )?;
    let review_provider = match object.get("reviewProvider") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let provider = string_value(value, "quality.reviewProvider")?;
            if provider.is_empty()
                || provider.len() > MAX_REVIEW_PROVIDER_LENGTH
                || !provider.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'.' | b'_' | b'-')
                })
            {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "quality.reviewProvider must be a non-empty identifier (letters, digits, dot, dash, underscore) of at most 128 characters.",
                ));
            }
            Some(provider.to_owned())
        }
    };
    Ok(UserQualityConfig { review_provider })
}

/// Parse the trusted provider route (S3.1).
///
/// Every value goes through the SAME core validators, bounds, and mutual
/// exclusion the retired `[profile]` route fields used, so a route that is
/// accepted here is one the session could previously have applied. A malformed
/// value refuses the whole section, and no diagnostic echoes a value.
fn parse_provider(value: &Value) -> Result<ProviderRoute, ConfigError> {
    let object = object(value, "Siralos configuration section \"provider\"")?;
    reject_unknown(
        object,
        &[
            "provider",
            "model",
            "credential",
            "endpoint",
            "protocol",
            "modelDisplayName",
            "recordReplay",
            "replay",
        ],
        "Siralos provider configuration",
    )?;
    let mut route = ProviderRoute::absent();
    if let Some(value) = object.get("provider") {
        route.provider =
            Some(string_value(value, "provider.provider")?.to_owned());
    }
    if let Some(value) = object.get("model") {
        route.model = Some(string_value(value, "provider.model")?.to_owned());
    }
    if let Some(value) = object.get("credential") {
        route.credential =
            Some(string_value(value, "provider.credential")?.to_owned());
    }
    if let Some(value) = object.get("endpoint") {
        route.endpoint =
            Some(string_value(value, "provider.endpoint")?.to_owned());
    }
    if let Some(value) = object.get("modelDisplayName") {
        route.model_display_name =
            Some(string_value(value, "provider.modelDisplayName")?.to_owned());
    }
    if let Some(value) = object.get("protocol") {
        let text = string_value(value, "provider.protocol")?;
        let Some(protocol) = Protocol::parse(text) else {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "provider.protocol must be \"openai-completions\", \"openai-responses\", or \"anthropic-messages\".",
            ));
        };
        route.protocol = protocol;
    }
    if let Some(value) = object.get("recordReplay") {
        route.record_replay = boolean_value(value, "provider.recordReplay")?;
    }
    if let Some(value) = object.get("replay") {
        route.replay = boolean_value(value, "provider.replay")?;
    }
    route.validate().map_err(|error| {
        ConfigError::new(ConfigErrorCategory::InvalidValue, error.message)
    })?;
    Ok(route)
}

fn boolean_value(value: &Value, subject: &str) -> Result<bool, ConfigError> {
    value.as_bool().ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("{subject} must be a boolean."),
        )
    })
}

fn parse_module_approval(
    value: &Value,
) -> Result<ModuleApproval, ConfigError> {
    let object = object(value, "moduleApproval")?;
    reject_unknown(object, &["id", "abi", "digest"], "moduleApproval")?;
    let id = module_approval_field(object, "id")?;
    if id.is_empty() || id.len() > MAX_MODULE_APPROVAL_ID_LENGTH {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!(
                "moduleApproval.id must be 1-{MAX_MODULE_APPROVAL_ID_LENGTH} characters."
            ),
        ));
    }
    let abi = module_approval_field(object, "abi")?;
    if abi.is_empty() || abi.len() > MAX_MODULE_APPROVAL_ABI_LENGTH {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!(
                "moduleApproval.abi must be 1-{MAX_MODULE_APPROVAL_ABI_LENGTH} characters."
            ),
        ));
    }
    let digest = module_approval_field(object, "digest")?;
    let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
    if digest.len() != MODULE_APPROVAL_DIGEST_LENGTH
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "moduleApproval.digest must be 64 hexadecimal SHA-256 characters with an optional lowercase sha256: prefix.",
        ));
    }
    Ok(ModuleApproval {
        id: id.to_owned(),
        abi: abi.to_owned(),
        digest: digest.to_ascii_lowercase(),
    })
}

fn module_approval_field<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a str, ConfigError> {
    let value = object.get(key).ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("moduleApproval requires \"{key}\"."),
        )
    })?;
    value.as_str().ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!("moduleApproval.{key} must be a string."),
        )
    })
}

fn parse_godot(value: &Value) -> Result<UserGodotConfig, ConfigError> {
    let object = object(value, "Siralos configuration section \"godot\"")?;
    reject_unknown(
        object,
        &["activeInstallation", "installations", "discoverOnPath"],
        "Siralos godot configuration",
    )?;
    let active_installation = match object.get("activeInstallation") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let id = string_value(value, "godot.activeInstallation")?;
            if id.is_empty()
                || id.chars().count() > MAX_IDENTIFIER_LENGTH
                || id.chars().any(char::is_control)
            {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    format!(
                        "godot.activeInstallation must be a non-empty string of at most {MAX_IDENTIFIER_LENGTH} characters."
                    ),
                ));
            }
            Some(id.to_owned())
        }
    };
    let discover_on_path = match object.get("discoverOnPath") {
        None => true,
        Some(value) => value.as_bool().ok_or_else(|| {
            ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "godot.discoverOnPath must be a boolean.",
            )
        })?,
    };
    let installations = match object.get("installations") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => parse_installations(value)?,
    };
    Ok(UserGodotConfig {
        active_installation,
        installations,
        discover_on_path,
    })
}

fn parse_installations(
    value: &Value,
) -> Result<BTreeMap<String, UserGodotInstallationConfig>, ConfigError> {
    let entries = object(
        value,
        "Siralos configuration section \"godot.installations\"",
    )?;
    if entries.len() > MAX_GODOT_INSTALLATIONS {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!(
                "godot.installations is limited to {MAX_GODOT_INSTALLATIONS} entries."
            ),
        ));
    }
    let mut installations = BTreeMap::new();
    for (id, value) in entries {
        if id.is_empty()
            || id.chars().count() > MAX_IDENTIFIER_LENGTH
            || id.chars().any(char::is_control)
        {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Godot installation ids must be non-empty, bounded, and control-free."
                    .to_owned(),
            ));
        }
        let installation = object(value, "Godot installation")?;
        if first_unknown(installation, &["path", "editionHint"]).is_some() {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Unknown Godot installation key.".to_owned(),
            ));
        }
        let path = match installation.get("path") {
            Some(value) => string_value(value, "Godot installation path")?,
            None => {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "Godot installation requires an absolute path.".to_owned(),
                ));
            }
        };
        if path.is_empty() {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                format!(
                    "Godot installation \"{id}\" requires an absolute path."
                ),
            ));
        }
        if path.chars().any(char::is_control) {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Godot installation paths must not contain control characters."
                    .to_owned(),
            ));
        }
        if !is_absolute_path(path) {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Godot installation path must be absolute.".to_owned(),
            ));
        }
        let edition_hint = match installation.get("editionHint") {
            None => UserGodotEditionHint::Unknown,
            Some(value) => {
                match string_value(value, "godot.installations.editionHint")? {
                    "standard" => UserGodotEditionHint::Standard,
                    "dotnet" => UserGodotEditionHint::Dotnet,
                    "unknown" => UserGodotEditionHint::Unknown,
                    _other => {
                        return Err(ConfigError::new(
                            ConfigErrorCategory::InvalidValue,
                            "Unknown Godot edition hint; expected standard, dotnet, or unknown."
                                .to_owned(),
                        ));
                    }
                }
            }
        };
        installations.insert(
            id.clone(),
            UserGodotInstallationConfig {
                path: path.to_owned(),
                edition_hint,
            },
        );
    }
    Ok(installations)
}

fn parse_references(
    value: &Value,
) -> Result<BTreeMap<String, UserReferenceConfig>, ConfigError> {
    let entries =
        object(value, "Siralos configuration section \"references\"")?;
    if entries.len() > MAX_REFERENCES {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            format!(
                "The \"references\" section declares {} references; the limit is {MAX_REFERENCES}.",
                entries.len()
            ),
        ));
    }
    let mut references = BTreeMap::new();
    for (alias, value) in entries {
        if !valid_reference_alias(alias) {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                format!(
                    "Reference alias \"{alias}\" is malformed; aliases match ^[a-z][a-z0-9._-]{{1,63}}$."
                ),
            ));
        }
        let declaration = object(value, "Reference declaration")?;
        if first_unknown(
            declaration,
            &["kind", "path", "repository", "ref", "description"],
        )
        .is_some()
        {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Unknown Siralos reference key.".to_owned(),
            ));
        }
        let kind = match declaration.get("kind").and_then(Value::as_str) {
            Some("local-directory") => UserReferenceKind::LocalDirectory,
            Some("repository") => UserReferenceKind::Repository,
            _ => {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "Reference declaration requires a valid kind.".to_owned(),
                ));
            }
        };
        let description = match declaration.get("description") {
            None => None,
            Some(value) => {
                Some(string_value(value, "Reference description")?.to_owned())
            }
        };
        let parsed = match kind {
            UserReferenceKind::LocalDirectory => {
                if declaration.contains_key("repository")
                    || declaration.contains_key("ref")
                {
                    return Err(ConfigError::new(
                        ConfigErrorCategory::InvalidValue,
                        "Local-directory reference must not declare repository or ref."
                            .to_owned(),
                    ));
                }
                let path = declaration
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        ConfigError::new(
                            ConfigErrorCategory::InvalidValue,
                            "Local-directory reference requires a non-empty path."
                                .to_owned(),
                        )
                    })?;
                UserReferenceConfig {
                    kind,
                    path: Some(path.to_owned()),
                    repository: None,
                    reference: None,
                    description,
                }
            }
            UserReferenceKind::Repository => {
                if declaration.contains_key("path") {
                    return Err(ConfigError::new(
                        ConfigErrorCategory::InvalidValue,
                        "Repository reference must not declare a path."
                            .to_owned(),
                    ));
                }
                let repository = declaration
                    .get("repository")
                    .and_then(Value::as_str)
                    .filter(|repository| !repository.is_empty())
                    .ok_or_else(|| {
                        ConfigError::new(
                            ConfigErrorCategory::InvalidValue,
                            "Repository reference requires a non-empty repository."
                                .to_owned(),
                        )
                    })?;
                let reference = declaration
                    .get("ref")
                    .map(|value| parse_reference_pin(value, alias))
                    .transpose()?;
                UserReferenceConfig {
                    kind,
                    path: None,
                    repository: Some(repository.to_owned()),
                    reference,
                    description,
                }
            }
        };
        references.insert(alias.clone(), parsed);
    }
    Ok(references)
}

fn parse_reference_pin(
    value: &Value,
    _alias: &str,
) -> Result<UserRepositoryRef, ConfigError> {
    let object = object(value, "Reference ref")?;
    if first_unknown(object, &["kind", "commit", "tag", "branch"]).is_some() {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "Unknown Siralos reference ref key.".to_owned(),
        ));
    }
    let kind =
        object.get("kind").and_then(Value::as_str).ok_or_else(|| {
            ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Reference ref requires kind commit, tag, or branch."
                    .to_owned(),
            )
        })?;
    let value_for_kind = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "Reference ref requires one non-empty pin value."
                        .to_owned(),
                )
            })
    };
    let parsed = match kind {
        "commit" => {
            UserRepositoryRef::Commit(value_for_kind("commit")?.to_owned())
        }
        "tag" => UserRepositoryRef::Tag(value_for_kind("tag")?.to_owned()),
        "branch" => {
            UserRepositoryRef::Branch(value_for_kind("branch")?.to_owned())
        }
        _ => {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Reference ref requires kind commit, tag, or branch."
                    .to_owned(),
            ));
        }
    };
    for key in ["commit", "tag", "branch"] {
        if key != kind && object.contains_key(key) {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "Reference ref must declare exactly one pin value.".to_owned(),
            ));
        }
    }
    Ok(parsed)
}

/// Validate semantic reference constraints while keeping the failure
/// nonfatal, matching the CLI's startup behavior. `None` means the config is
/// semantically usable; `Some` is surfaced by `/references` while the
/// application keeps an empty registry.
pub fn reference_configuration_error(config: &UserConfig) -> Option<String> {
    for (alias, reference) in &config.references {
        if let Some(description) = &reference.description {
            if description.len() > MAX_REFERENCE_DESCRIPTION_BYTES {
                return Some(format!(
                    "Reference \"{alias}\": The reference description exceeds the limit of {MAX_REFERENCE_DESCRIPTION_BYTES} bytes."
                ));
            }
        }
        match reference.kind {
            UserReferenceKind::LocalDirectory => {
                let path = reference.path.as_deref().unwrap_or_default();
                if path.len() > MAX_LOCAL_REFERENCE_PATH_LENGTH {
                    return Some(format!(
                        "Reference \"{alias}\": The local-directory path exceeds the limit of {MAX_LOCAL_REFERENCE_PATH_LENGTH} characters."
                    ));
                }
                if path.as_bytes().contains(&0) {
                    return Some(format!(
                        "Reference \"{alias}\": The local-directory path must not contain null bytes."
                    ));
                }
                if !is_absolute_path(path) {
                    return Some(format!(
                        "Reference \"{alias}\": The local-directory path must be absolute; relative paths are not resolved."
                    ));
                }
            }
            UserReferenceKind::Repository => {
                let repository =
                    reference.repository.as_deref().unwrap_or_default();
                if let Err(reason) = normalize_repository_origin(repository) {
                    return Some(format!("Reference \"{alias}\": {reason}"));
                }
                if let Some(pin) = &reference.reference {
                    let valid = match pin {
                        UserRepositoryRef::Commit(value) => {
                            value.len() <= MAX_COMMIT_LENGTH
                                && (7..=64).contains(&value.len())
                                && value
                                    .bytes()
                                    .all(|byte| byte.is_ascii_hexdigit())
                        }
                        UserRepositoryRef::Tag(value) => {
                            value.len() <= MAX_TAG_OR_BRANCH_LENGTH
                                && valid_branch_or_tag(value)
                        }
                        UserRepositoryRef::Branch(value) => {
                            value.len() <= MAX_TAG_OR_BRANCH_LENGTH
                                && valid_branch_or_tag(value)
                        }
                    };
                    if !valid {
                        let label = match pin {
                            UserRepositoryRef::Commit(_) => "commit",
                            UserRepositoryRef::Tag(_) => "tag",
                            UserRepositoryRef::Branch(_) => "branch",
                        };
                        return Some(format!(
                            "Reference \"{alias}\": The {label} is malformed; {label}s use letters, digits, \".\", \"_\", \"-\", \"/\" and are at most {} characters.",
                            if label == "commit" {
                                MAX_COMMIT_LENGTH
                            } else {
                                MAX_TAG_OR_BRANCH_LENGTH
                            }
                        ));
                    }
                }
            }
        }
    }
    None
}

/// POSIX absolute path, Windows drive path, or Windows UNC path. This is
/// intentionally lexical: the config contract validates shape only and does
/// not probe or canonicalize a Godot or reference path.
pub fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || path.as_bytes().get(0..3).is_some_and(|prefix| {
            prefix[0].is_ascii_alphabetic()
                && prefix[1] == b':'
                && matches!(prefix[2], b'/' | b'\\')
        })
        || path.starts_with("\\\\")
            && path
                .split(['\\', '/'])
                .filter(|part| !part.is_empty())
                .take(2)
                .count()
                == 2
}

fn valid_reference_alias(alias: &str) -> bool {
    let length = alias.chars().count();
    (2..=MAX_IDENTIFIER_LENGTH).contains(&length)
        && alias.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_lowercase()
            } else {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            }
        })
}

fn valid_branch_or_tag(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-' | b'/')
        })
}

fn normalize_repository_origin(input: &str) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err("A repository origin is required.".to_owned());
    }
    let trimmed = input.trim();
    if trimmed.len() > MAX_REPOSITORY_LENGTH {
        return Err(format!(
            "Repository origin exceeds the limit of {MAX_REPOSITORY_LENGTH} characters."
        ));
    }
    if trimmed.contains('\0') {
        return Err(
            "Repository origins must not contain null bytes.".to_owned()
        );
    }
    if trimmed.contains('#') {
        return Err(
            "Repository origins must not contain a fragment.".to_owned()
        );
    }
    if trimmed.contains('?') {
        return Err(
            "Repository origins must not contain a query string.".to_owned()
        );
    }
    if trimmed.contains('@') {
        return Err("Repository origins must not contain credentials (userinfo is rejected).".to_owned());
    }
    if trimmed.starts_with("http://") {
        return Err("Repository origins must use https, not http.".to_owned());
    }
    let mut rest = trimmed;
    if let Some(stripped) = rest.strip_prefix("https://") {
        rest = stripped;
        if !rest.starts_with("github.com/") {
            let host = rest.split('/').next().unwrap_or_default();
            return Err(format!(
                "Unsupported repository host \"{host}\"; only github.com is supported."
            ));
        }
        rest = &rest["github.com/".len()..];
    }
    rest = rest.trim_end_matches('/');
    if let Some(stripped) = rest.strip_suffix(".git") {
        rest = stripped;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() != 2 {
        return Err("A repository origin must be exactly owner/repo with no additional path segments.".to_owned());
    }
    let owner = segments[0];
    let repo = segments[1];
    if owner.is_empty()
        || !owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(format!("Invalid repository owner \"{owner}\"."));
    }
    if repo.is_empty()
        || !repo.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        return Err(format!("Invalid repository name \"{repo}\"."));
    }
    Ok(format!("https://github.com/{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_CONFIG_FILE_BYTES, UserRepositoryRef, default_user_config_path,
        is_absolute_path, load_user_config, parse_user_config,
        reference_configuration_error,
    };
    use serde_json::json;
    use std::fs::{create_dir, remove_dir_all, remove_file, write};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("siralos-r7-4-{label}-{nonce}"))
    }

    /// ACCEPTANCE (S3.1): the retired workspace approval key is refused as an
    /// unknown top-level section, with the same generic refusal every unknown
    /// section gets (it never names the key back).
    #[test]
    fn retired_profile_approval_is_refused_as_an_unknown_section() {
        let error = parse_user_config(&json!({
            "profileApproval": "a".repeat(64)
        }))
        .expect_err("the retired approval key is refused");
        assert_eq!(error.message(), "Unknown Siralos configuration section.");
        assert!(!error.message().contains("profileApproval"));
        assert!(!error.message().contains(&"a".repeat(64)));
    }

    /// S3.1: the provider section parses through the same core validators the
    /// retired profile fields used, including the record/replay exclusion.
    #[test]
    fn provider_section_parses_and_rejects_contradictory_replay_flags() {
        let config = parse_user_config(&json!({
            "provider": {
                "provider": "openai",
                "model": "gpt-4o",
                "credential": "key:literal-secret",
                "endpoint": "https://api.example.com/v1",
                "protocol": "anthropic",
                "modelDisplayName": "Example",
                "recordReplay": true
            }
        }))
        .expect("valid route");
        assert_eq!(config.provider.provider.as_deref(), Some("openai"));
        assert_eq!(
            config.provider.protocol,
            siralos_core::composition::Protocol::AnthropicMessages
        );
        assert!(config.provider.record_replay);
        // Neither the Debug projection nor a validation diagnostic echoes it.
        assert!(!format!("{config:?}").contains("literal-secret"));
        let error = parse_user_config(&json!({
            "provider": {
                "provider": "openai",
                "recordReplay": true,
                "replay": true
            }
        }))
        .expect_err("contradictory flags refused");
        assert!(error.message().contains("both recordReplay and replay"));
        assert!(!error.message().contains("literal-secret"));
    }

    #[test]
    fn absent_configuration_is_default_and_does_not_create_a_file() {
        let path = temp_path("missing").join("config.json");
        let config = load_user_config(&path).expect("missing config defaults");
        assert!(config.references.is_empty());
        assert!(config.quality.review_provider.is_none());
        assert!(!path.exists());
        let _ = remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn default_path_is_user_state_config_without_creation() {
        let path = default_user_config_path().expect("home path");
        assert!(path.ends_with(PathBuf::from(".siralos").join("config.json")));
    }

    #[test]
    fn parses_full_config_and_keeps_deterministic_maps() {
        let config = parse_user_config(&json!({
            "godot": {
                "activeInstallation": "stable",
                "discoverOnPath": false,
                "installations": {
                    "stable": { "path": "C:\\\\Godot.exe", "editionHint": "standard" }
                }
            },
            "quality": { "reviewProvider": "deterministic-fake" },
            "references": {
                "engine-src": {
                    "kind": "repository",
                    "repository": "godotengine/godot",
                    "ref": { "kind": "commit", "commit": "0123456" },
                    "description": "Engine"
                }
            }
        }))
        .expect("valid config");
        assert_eq!(config.godot.installations.len(), 1);
        assert_eq!(
            config.quality.review_provider.as_deref(),
            Some("deterministic-fake")
        );
        assert_eq!(
            config.references["engine-src"].reference,
            Some(UserRepositoryRef::Commit("0123456".to_owned()))
        );
        assert!(reference_configuration_error(&config).is_none());
    }

    #[test]
    fn module_approval_binds_one_exact_tuple() {
        let digest = "A".repeat(64);
        let config = parse_user_config(&json!({
            "moduleApproval": {
                "id": "rust-outline",
                "abi": "siralos:rust-source-outline@0.1.0",
                "digest": format!("sha256:{}", digest.to_ascii_lowercase()),
            }
        }))
        .expect("valid module approval");
        let approval = config.module_approval.expect("approval is present");
        assert_eq!(approval.id, "rust-outline");
        assert_eq!(approval.abi, "siralos:rust-source-outline@0.1.0");
        assert_eq!(approval.digest, digest.to_ascii_lowercase());
        assert!(
            parse_user_config(&json!({ "moduleApproval": null }))
                .expect("null approval")
                .module_approval
                .is_none()
        );
    }

    #[test]
    fn module_approval_rejects_incomplete_or_malformed_tuples() {
        let digest = "a".repeat(64);
        for approval in [
            json!({ "abi": "abi", "digest": digest.clone() }),
            json!({ "id": "id", "digest": digest.clone() }),
            json!({ "id": "id", "abi": "abi" }),
            json!({ "id": "", "abi": "abi", "digest": digest.clone() }),
            json!({ "id": "id", "abi": "", "digest": digest.clone() }),
            json!({ "id": "id", "abi": "abi", "digest": "a".repeat(63) }),
            json!({ "id": "id", "abi": "abi", "digest": "z".repeat(64) }),
            json!({
                "id": "id",
                "abi": "abi",
                "digest": digest.clone(),
                "extra": true
            }),
            json!({ "id": 7, "abi": "abi", "digest": digest.clone() }),
        ] {
            assert!(
                parse_user_config(&json!({ "moduleApproval": approval }))
                    .is_err()
            );
        }
    }

    #[test]
    fn rejects_unknown_keys_at_each_structural_level() {
        assert!(parse_user_config(&json!({ "unknown": true })).is_err());
        // ADR 0045 deleted the sandbox selection: the whole section is now an
        // unknown section, whether it names a profile, a backend, or a secret.
        for retired in [
            json!({ "sandbox": { "profile": "inspect" } }),
            json!({ "sandbox": { "backend": "auto" } }),
            json!({ "sandbox": { "secret": "x" } }),
        ] {
            assert!(parse_user_config(&retired).is_err());
        }
        assert!(
            parse_user_config(&json!({ "godot": { "secret": true } }))
                .is_err()
        );
        assert!(
            parse_user_config(&json!({ "quality": { "secret": true } }))
                .is_err()
        );
        assert!(parse_user_config(&json!({
            "references": { "aa": { "kind": "local-directory", "path": "C:\\\\x", "secret": true } }
        })).is_err());
        assert!(parse_user_config(&json!({
            "references": { "aa": { "kind": "repository", "repository": "a/b", "ref": { "kind": "tag", "tag": "x", "secret": true } } }
        })).is_err());
    }

    #[test]
    fn rejects_invalid_installation_values_and_relative_paths() {
        assert!(parse_user_config(&json!({
            "godot": { "installations": { "stable": { "path": "godot.exe" } } }
        })).is_err());
        assert!(
            parse_user_config(
                &json!({ "godot": { "discoverOnPath": "yes" } })
            )
            .is_err()
        );
    }

    #[test]
    fn exact_size_is_accepted_and_one_byte_over_is_rejected() {
        let directory = temp_path("bound");
        create_dir(&directory).expect("directory");
        let path = directory.join("config.json");
        let exact = format!("{{}}{}", " ".repeat(MAX_CONFIG_FILE_BYTES - 2));
        assert_eq!(exact.len(), MAX_CONFIG_FILE_BYTES);
        write(&path, exact).expect("exact file");
        assert!(load_user_config(&path).is_ok());
        write(&path, format!("{{}}{}", " ".repeat(MAX_CONFIG_FILE_BYTES - 1)))
            .expect("oversized file");
        assert_eq!(
            load_user_config(&path).expect_err("oversize").category().as_str(),
            "TOO_LARGE"
        );
        let _ = remove_file(path);
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn nonregular_configuration_is_rejected() {
        let directory = temp_path("directory");
        create_dir(&directory).expect("directory");
        let error =
            load_user_config(&directory).expect_err("directory is not config");
        assert_eq!(error.category().as_str(), "NOT_REGULAR");
        let _ = remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_configuration_is_rejected_before_open() {
        use std::os::unix::fs::symlink;
        let directory = temp_path("symlink");
        create_dir(&directory).expect("directory");
        let target = directory.join("target.json");
        let path = directory.join("config.json");
        write(&target, b"{}").expect("target");
        symlink(&target, &path).expect("symlink");
        let error =
            load_user_config(&path).expect_err("symlink is not config");
        assert_eq!(error.category().as_str(), "NOT_REGULAR");
        let _ = remove_file(path);
        let _ = remove_file(target);
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn invalid_reference_paths_are_nonfatal_but_reported() {
        let config = parse_user_config(&json!({
            "references": { "aa": { "kind": "local-directory", "path": "relative" } }
        })).expect("structural config");
        assert_eq!(
            reference_configuration_error(&config).as_deref(),
            // The alias is a user-chosen key, not a filesystem path, so it may
            // be echoed; the offending path value may not.
            Some(
                "Reference \"aa\": The local-directory path must be absolute; relative paths are not resolved."
            )
        );
        let reported =
            reference_configuration_error(&config).unwrap_or_default();
        assert!(!reported.contains("\"relative\""), "{reported}");
    }

    #[test]
    fn absolute_path_shapes_match_the_external_contract() {
        assert!(is_absolute_path("/srv/godot"));
        assert!(is_absolute_path("C:\\\\Godot.exe"));
        assert!(is_absolute_path("\\\\server\\share\\Godot.exe"));
        assert!(!is_absolute_path("relative/godot"));
    }
}
