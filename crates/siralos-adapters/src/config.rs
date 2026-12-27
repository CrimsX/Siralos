//! User-level configuration loading and structural validation (Stage 3R R7.4).
//!
//! This module owns the external `~/.siralos/config.json` format: path
//! discovery is read-only, files are lstat-checked and bounded, JSON is
//! decoded strictly, and every accepted field is validated at its boundary.
//! The CLI composition root owns overrides and the provider policy decisions
//! that consume this value. No configuration authority is added to
//! `siralos-core`.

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
/// Parsed user configuration with all absent sections materialized to their
/// deterministic defaults.
#[derive(Clone, PartialEq, Eq)]
pub struct UserConfig {
    /// The trusted provider route (S3.1): provider, model, credential,
    /// endpoint, protocol, display name, and the replay flags. A workspace can
    /// no longer express any of these.
    pub provider: ProviderRoute,
}

impl fmt::Debug for UserConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserConfig")
            .field("provider", &self.provider)
            .finish()
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        Self { provider: ProviderRoute::absent() }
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
    let mut sections =
        [ConfigurationSectionPresence { name: "provider", present: false }];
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
    if first_unknown(root, &["provider"]).is_some() {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "Unknown Siralos configuration section.".to_owned(),
        ));
    }
    Ok(UserConfig {
        provider: match root.get("provider") {
            Some(value) => parse_provider(value)?,
            None => ProviderRoute::absent(),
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

#[cfg(test)]
mod tests {
    use super::{
        MAX_CONFIG_FILE_BYTES, default_user_config_path, load_user_config,
        parse_user_config,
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
        load_user_config(&path).expect("missing config defaults");
        assert!(!path.exists());
        let _ = remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn default_path_is_user_state_config_without_creation() {
        let path = default_user_config_path().expect("home path");
        assert!(path.ends_with(PathBuf::from(".siralos").join("config.json")));
    }

    #[test]
    fn rejects_unknown_keys_at_each_structural_level() {
        assert!(parse_user_config(&json!({ "unknown": true })).is_err());
        // Retired sandbox, Godot, quality, and reference sections are unknown
        // top-level sections, never parsed.
        for retired in [
            json!({ "sandbox": { "profile": "inspect" } }),
            json!({ "sandbox": { "backend": "auto" } }),
            json!({ "sandbox": { "secret": "x" } }),
            json!({ "godot": { "secret": true } }),
            json!({ "quality": { "secret": true } }),
            json!({ "references": { "aa": { "kind": "local-directory", "path": "C:\\\\x" } } }),
        ] {
            assert!(parse_user_config(&retired).is_err());
        }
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
}
