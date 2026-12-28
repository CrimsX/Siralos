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
/// Maximum configured PreToolUse hooks.
pub const MAX_PRE_TOOL_USE_HOOKS: usize = 16;
/// Maximum argv words in one hook command.
pub const MAX_HOOK_ARGV_WORDS: usize = 32;
/// Maximum complete bytes in one hook argv.
pub const MAX_HOOK_ARGV_BYTES: usize = 32 * 1024;

/// One configured PreToolUse hook executable argv.
#[derive(Clone, PartialEq, Eq)]
pub struct PreToolUseHook {
    /// Executable followed by its exact arguments.
    pub argv: Vec<String>,
}

impl fmt::Debug for PreToolUseHook {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreToolUseHook")
            .field("argv_words", &self.argv.len())
            .finish()
    }
}

/// Trusted user hook configuration.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct UserHooks {
    /// Commands evaluated before every allowed tool call.
    pub pre_tool_use: Vec<PreToolUseHook>,
}

impl fmt::Debug for UserHooks {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserHooks")
            .field("pre_tool_use", &self.pre_tool_use.len())
            .finish()
    }
}

/// Parsed user configuration with all absent sections materialized to their
/// deterministic defaults.
#[derive(Clone, PartialEq, Eq)]
pub struct UserConfig {
    /// The trusted provider route (S3.1): provider, model, credential,
    /// endpoint, protocol, and display name. A workspace cannot express any
    /// of these.
    pub provider: ProviderRoute,
    /// Trusted PreToolUse hook commands.
    pub hooks: UserHooks,
}

impl fmt::Debug for UserConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserConfig")
            .field("provider", &self.provider)
            .field("hooks", &self.hooks)
            .finish()
    }
}

impl Default for UserConfig {
    fn default() -> Self {
        Self { provider: ProviderRoute::absent(), hooks: UserHooks::default() }
    }
}

/// Stable error categories for configuration diagnostics.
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

/// Parse the JSON representation without accessing the filesystem.
pub fn parse_user_config(value: &Value) -> Result<UserConfig, ConfigError> {
    let root = object(value, "Siralos configuration")?;
    if first_unknown(root, &["provider", "hooks"]).is_some() {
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
        hooks: match root.get("hooks") {
            Some(value) => parse_hooks(value)?,
            None => UserHooks::default(),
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
/// Every value goes through the SAME core validators and bounds the retired
/// `[profile]` route fields used, so a route that is accepted here is one the
/// session could previously have applied. A malformed value refuses the whole
/// section, and no diagnostic echoes a value.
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
                "provider.protocol must be \"openai-completions\" or \"anthropic-messages\".",
            ));
        };
        route.protocol = protocol;
    }
    route.validate().map_err(|error| {
        ConfigError::new(ConfigErrorCategory::InvalidValue, error.message)
    })?;
    Ok(route)
}

/// Parse the trusted PreToolUse hook commands.
///
/// Values are bounded and never echoed in diagnostics. Every hook is an
/// executable argv: an absolute program path or a bare program name resolved
/// from `PATH`. Shell strings are deliberately not accepted.
fn parse_hooks(value: &Value) -> Result<UserHooks, ConfigError> {
    let hooks_object =
        object(value, "Siralos configuration section \"hooks\"")?;
    reject_unknown(
        hooks_object,
        &["preToolUse"],
        "Siralos hooks configuration",
    )?;
    let Some(commands) = hooks_object.get("preToolUse") else {
        return Ok(UserHooks::default());
    };
    let commands = commands.as_array().ok_or_else(|| {
        ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "hooks.preToolUse must be an array.",
        )
    })?;
    if commands.len() > MAX_PRE_TOOL_USE_HOOKS {
        return Err(ConfigError::new(
            ConfigErrorCategory::InvalidValue,
            "hooks.preToolUse exceeds the command bound.",
        ));
    }
    let mut hooks = Vec::with_capacity(commands.len());
    for command in commands {
        let entry = object(command, "hooks.preToolUse entry")?;
        reject_unknown(entry, &["argv"], "hooks.preToolUse entry")?;
        let argv = entry
            .get("argv")
            .ok_or_else(|| {
                ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "hooks.preToolUse entry requires argv.",
                )
            })?
            .as_array()
            .ok_or_else(|| {
                ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "hooks.preToolUse argv must be an array.",
                )
            })?;
        if argv.is_empty() || argv.len() > MAX_HOOK_ARGV_WORDS {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "hooks.preToolUse argv has an invalid word count.",
            ));
        }
        let mut words = Vec::with_capacity(argv.len());
        let mut total_bytes = 0usize;
        for word in argv {
            let word = string_value(word, "hooks.preToolUse argv item")?;
            if word.contains('\0') {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "hooks.preToolUse argv contains a NUL byte.",
                ));
            }
            total_bytes = total_bytes.saturating_add(word.len());
            if total_bytes > MAX_HOOK_ARGV_BYTES {
                return Err(ConfigError::new(
                    ConfigErrorCategory::InvalidValue,
                    "hooks.preToolUse argv exceeds the byte bound.",
                ));
            }
            words.push(word.to_owned());
        }
        let program = &words[0];
        if program.trim().is_empty() {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "hooks.preToolUse program must not be empty.",
            ));
        }
        if !Path::new(program).is_absolute()
            && (program.contains('/') || program.contains('\\'))
        {
            return Err(ConfigError::new(
                ConfigErrorCategory::InvalidValue,
                "hooks.preToolUse program with a path separator must be absolute.",
            ));
        }
        hooks.push(PreToolUseHook { argv: words });
    }
    Ok(UserHooks { pre_tool_use: hooks })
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
    /// retired profile fields used, and no diagnostic echoes the credential.
    #[test]
    fn provider_section_parses_and_does_not_echo_secrets() {
        let config = parse_user_config(&json!({
            "provider": {
                "provider": "openai",
                "model": "gpt-4o",
                "credential": "key:literal-secret",
                "endpoint": "https://api.example.com/v1",
                "protocol": "anthropic",
                "modelDisplayName": "Example"
            }
        }))
        .expect("valid route");
        assert_eq!(config.provider.provider.as_deref(), Some("openai"));
        assert_eq!(
            config.provider.protocol,
            siralos_core::composition::Protocol::AnthropicMessages
        );
        // Neither the Debug projection nor a validation diagnostic echoes it.
        assert!(!format!("{config:?}").contains("literal-secret"));
        let error = parse_user_config(&json!({
            "provider": { "provider": "openai", "replay": true }
        }))
        .expect_err("retired replay flag refused");
        assert_eq!(
            error.message(),
            "Unknown Siralos provider configuration key."
        );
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

    #[test]
    fn hooks_parse_strictly_and_never_echo_argv() {
        let config = parse_user_config(&json!({
            "hooks": {
                "preToolUse": [
                    { "argv": ["hook-bin", "--flag", "a"] },
                    { "argv": ["C:\\tools\\hook.exe"] },
                ]
            }
        }))
        .expect("valid hooks");
        assert_eq!(config.hooks.pre_tool_use.len(), 2);
        assert_eq!(
            config.hooks.pre_tool_use[0].argv,
            vec!["hook-bin".to_owned(), "--flag".to_owned(), "a".to_owned()]
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("hook-bin"), "{debug}");
        assert!(!debug.contains("--flag"), "{debug}");

        for bad in [
            json!({ "hooks": [] }),
            json!({ "hooks": { "unknown": [] } }),
            json!({ "hooks": { "preToolUse": {} } }),
            json!({ "hooks": { "preToolUse": [{}] } }),
            json!({ "hooks": { "preToolUse": [{ "argv": [] }] } }),
            json!({ "hooks": { "preToolUse": [{ "argv": ["relative/script"] }] } }),
            json!({ "hooks": { "preToolUse": [{ "argv": ["hook"], "extra": 1 }] } }),
            json!({ "hooks": { "preToolUse": [{ "argv": ["secret-value", "bad\u{0}"] }] } }),
        ] {
            let error =
                parse_user_config(&bad).expect_err("invalid hooks refused");
            assert!(
                !error.message().contains("secret-value"),
                "{}",
                error.message()
            );
        }
        let too_many: Vec<_> =
            (0..17).map(|_| json!({ "argv": ["hook"] })).collect();
        assert!(
            parse_user_config(&json!({ "hooks": { "preToolUse": too_many } }))
                .is_err()
        );
    }
}
