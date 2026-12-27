//! Trusted user-configuration persistence for the provider route (S3.1):
//! observed-byte-consumption writes, model switching, and removal.
//!
//! The route moved out of the workspace `[profile]` table into
//! `~/.siralos/config.json` (ADR 0045 S3.1), so every writer here observes,
//! validates, stages, and commits the user configuration — never a workspace
//! file.

use super::{Path, SessionProvider, display_field_redacted};
use siralos_adapters::atomic::ObservedWriteToken;
use siralos_adapters::user_config::{
    ProviderRouteWrite, UserConfigWriteError, UserConfigWriteErrorKind,
    observe_user_config, remove_provider_route_at, switch_provider_model_at,
    write_provider_route_at,
};
use siralos_core::composition::Protocol;

#[cfg(test)]
static SCRATCH_SEQUENCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(super) fn unique_scratch_name(prefix: &str) -> String {
    use std::sync::atomic::Ordering;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{nonce:x}-{sequence}", std::process::id())
}

/// Machine-branchable class of a user-configuration write failure.
///
/// The `message` phrases stay stable for display and tests; control flow and
/// tests match on `kind`, never on the human-readable string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigWriteErrorKind {
    /// The one-shot authority was already consumed.
    OneShotConsumed,
    /// Bytes or identity moved under the observation.
    StaleConcurrent,
    /// Reading, staging, or verifying the replacement failed.
    StagingFailed,
    /// The candidate route failed validation.
    InvalidConfig,
    /// The identity-bound commit lost its race.
    CommitFailed,
}

/// One user-configuration write failure: a branchable kind plus the stable
/// human-readable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWriteError {
    /// Machine-branchable failure class.
    pub kind: ConfigWriteErrorKind,
    /// Deterministic, human-readable reason (never a value).
    pub message: String,
}

impl std::fmt::Display for ConfigWriteError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn config_error(
    kind: ConfigWriteErrorKind,
    message: impl Into<String>,
) -> ConfigWriteError {
    ConfigWriteError { kind, message: message.into() }
}

fn map_user_config_error(error: UserConfigWriteError) -> ConfigWriteError {
    let kind = match error.kind {
        UserConfigWriteErrorKind::OneShotConsumed => {
            ConfigWriteErrorKind::OneShotConsumed
        }
        UserConfigWriteErrorKind::StaleConcurrent => {
            ConfigWriteErrorKind::StaleConcurrent
        }
        UserConfigWriteErrorKind::StagingFailed => {
            ConfigWriteErrorKind::StagingFailed
        }
        UserConfigWriteErrorKind::InvalidValue => {
            ConfigWriteErrorKind::InvalidConfig
        }
        UserConfigWriteErrorKind::CommitFailed => {
            ConfigWriteErrorKind::CommitFailed
        }
    };
    ConfigWriteError { kind, message: error.message }
}

/// Observe the trusted configuration so a writer can bind this exact revision.
///
/// S3.1: the route lives in `~/.siralos/config.json`, so the observation every
/// route writer carries is the user-configuration one — never a workspace
/// profile snapshot.
#[must_use]
pub(super) fn observe_config_for_write(
    config_path: &Path,
) -> Option<ObservedWriteToken> {
    observe_user_config(config_path)
}

/// Write the provider route after observing the current configuration.
///
/// This convenience boundary is safe for callers that do not already hold an
/// observation: it obtains one immediately before delegating to the
/// observation-bound writer.
///
/// # Errors
///
/// Returns the bounded reason when no observation can be taken or the write is
/// refused. Neither the credential nor the endpoint value is echoed.
pub fn write_provider_config(
    config_path: &Path,
    provider: &str,
    model: &str,
    credential_env: Option<&str>,
    endpoint: Option<&str>,
    protocol: Option<&str>,
    model_display_name: Option<&str>,
) -> Result<(), String> {
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "configuration snapshot is unavailable; reload before retrying"
            .to_owned()
    })?;
    write_provider_config_at(
        config_path,
        &observed,
        provider,
        model,
        credential_env,
        endpoint,
        protocol,
        model_display_name,
    )
    .map_err(|error| error.message)
}

/// Validate the route and write it into the trusted configuration under the
/// caller's exact observation.
///
/// The SAME core route validators, bounds, and record/replay mutual exclusion
/// the retired `[profile]` fields used decide whether the candidate is legal,
/// so one rule set covers the parser, the writer, and the session.
///
/// # Errors
///
/// Returns a branched [`ConfigWriteError`]; a candidate that fails validation
/// never touches disk.
#[allow(clippy::too_many_arguments)]
pub fn write_provider_config_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
    provider: &str,
    model: &str,
    credential_env: Option<&str>,
    endpoint: Option<&str>,
    protocol: Option<&str>,
    model_display_name: Option<&str>,
) -> Result<(), ConfigWriteError> {
    // The write boundary accepts exactly what the loader accepts and stores the
    // canonical spelling. `Protocol::parse` owns the closed set (three canonical
    // names plus the legacy aliases); a narrower set here would refuse a value
    // the loader reads back.
    let parsed_protocol = match protocol {
        Some(proto) => match Protocol::parse(proto) {
            Some(parsed) => Some(parsed),
            None => {
                return Err(config_error(
                    ConfigWriteErrorKind::InvalidConfig,
                    "The protocol must be \"openai-completions\", \"openai-responses\", or \"anthropic-messages\".",
                ));
            }
        },
        None => None,
    };
    let candidate = siralos_core::composition::ProviderRoute {
        provider: Some(provider.to_owned()),
        model: Some(model.to_owned()),
        credential: credential_env.map(str::to_owned),
        endpoint: endpoint.map(str::to_owned),
        protocol: parsed_protocol.unwrap_or_default(),
        model_display_name: model_display_name
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        record_replay: false,
        replay: false,
    };
    candidate.validate().map_err(|error| {
        config_error(ConfigWriteErrorKind::InvalidConfig, error.message)
    })?;
    write_provider_route_at(
        config_path,
        observed,
        &ProviderRouteWrite {
            provider,
            model,
            credential: credential_env,
            endpoint,
            protocol: parsed_protocol,
            model_display_name,
        },
    )
    .map_err(map_user_config_error)
}

/// Validate a candidate live model id with the core predicate
/// (`siralos_core::composition::is_model_id`).
fn validate_live_model_id(id: &str) -> Result<(), String> {
    if !siralos_core::composition::is_model_id(id) {
        return Err(
            "A model must match [a-zA-Z0-9._/:@-]{1,256} with no NUL."
                .to_owned(),
        );
    }
    Ok(())
}

/// Persist a live `/model` switch after observing the trusted configuration.
///
/// # Errors
///
/// Returns the bounded reason when the switch is refused; a refused switch
/// changes neither disk nor the live session.
pub fn persist_switched_model(
    config_path: &Path,
    applied_provider: Option<&str>,
    new_model: &str,
) -> Result<String, String> {
    validate_live_model_id(new_model)
        .map_err(|reason| format!("{reason}\n"))?;
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "model switch refused: configuration snapshot is unavailable; reload before switching\n"
            .to_owned()
    })?;
    persist_switched_model_at(
        config_path,
        &observed,
        applied_provider,
        new_model,
    )
    .map_err(|error| error.message)
}

/// Persist a live `/model` switch against the exact configuration revision the
/// caller observed. Only `provider.model` changes; the previous display name
/// is cleared. The bounded writer is reused for validation, staging, and the
/// final compare-and-swap.
///
/// # Errors
///
/// Same classes as [`write_provider_config_at`], plus a refusal when the
/// configured provider moved or none is configured.
pub fn persist_switched_model_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
    applied_provider: Option<&str>,
    new_model: &str,
) -> Result<String, ConfigWriteError> {
    validate_live_model_id(new_model).map_err(|reason| {
        config_error(
            ConfigWriteErrorKind::InvalidConfig,
            format!("{reason}\n"),
        )
    })?;
    if applied_provider.is_none_or(|provider| provider.is_empty()) {
        return Err(config_error(
            ConfigWriteErrorKind::InvalidConfig,
            "no provider configured; cannot switch model without an applied provider route\n",
        ));
    }
    switch_provider_model_at(
        config_path,
        observed,
        applied_provider,
        new_model,
    )
    .map_err(|error| {
        map_user_config_error(UserConfigWriteError {
            kind: error.kind,
            message: format!("model switch failed: {}\n", error.message),
        })
    })?;
    // The display redactor uses the credential the file NOW declares, so a
    // literal key cannot be echoed back through the switch confirmation.
    let credential_raw =
        siralos_adapters::config::load_user_config(config_path)
            .ok()
            .and_then(|config| config.provider.credential);
    let safe_model =
        display_field_redacted(Some(new_model), credential_raw.as_deref());
    Ok(format!(
        "model switched to {safe_model} — model display name cleared\n"
    ))
}

/// Perform the full live switch: validate + persist through
/// [`persist_switched_model`], then update the live provider cell (so the NEXT
/// provider request uses the new id) and the session display holders in place.
/// The provider cell is only touched after the persist succeeds, so a refused
/// switch changes neither disk nor the live session.
pub(super) fn apply_model_switch(
    config_path: &Path,
    live_provider: &SessionProvider,
    applied_provider: Option<&str>,
    applied_model: &mut Option<String>,
    applied_model_display_name: &mut Option<String>,
    new_model: &str,
) -> Result<String, String> {
    if !live_provider.supports_live_model() {
        return Err(
            "model switch unavailable for this provider mode; restart required\n"
                .to_owned(),
        );
    }
    let message =
        persist_switched_model(config_path, applied_provider, new_model)?;
    if !live_provider.set_live_model(new_model) {
        return Err(
            "model switch was not applied; disk changed but live route did not\n"
                .to_owned(),
        );
    }
    *applied_model = Some(new_model.to_owned());
    *applied_model_display_name = None;
    Ok(message)
}

/// Remove the provider route after observing the trusted configuration.
///
/// # Errors
///
/// Returns the bounded reason when the observation or the removal is refused.
pub fn remove_provider_config(config_path: &Path) -> Result<(), String> {
    let observed = observe_config_for_write(config_path).ok_or_else(|| {
        "configuration snapshot is unavailable; reload before retrying"
            .to_owned()
    })?;
    remove_provider_config_at(config_path, &observed)
        .map_err(|error| error.message)
}

/// Remove the provider section atomically under the caller's exact
/// observation.
///
/// An absent section (or an absent file) is a truthful no-op: it succeeds
/// without rewriting anything only when the caller's token still describes that
/// exact state. Other configuration sections are preserved.
///
/// # Errors
///
/// Same classes as [`write_provider_config_at`].
pub fn remove_provider_config_at(
    config_path: &Path,
    observed: &ObservedWriteToken,
) -> Result<(), ConfigWriteError> {
    remove_provider_route_at(config_path, observed)
        .map_err(map_user_config_error)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        ConfigWriteErrorKind, observe_config_for_write,
        remove_provider_config, unique_scratch_name, write_provider_config,
    };

    fn scratch_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(unique_scratch_name(label));
        std::fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    /// A 67-character `env:` name is 71 bytes with the prefix, so the
    /// whole-value bound and the name rule both fail. The name rule is the
    /// actionable one, and core must report the same rule for the same input.
    #[test]
    fn credential_env_name_rule_is_reported_before_the_whole_value_bound() {
        let root = scratch_directory("config-credential-order");
        let config = root.join("config.json");
        let credential = format!("env:{}", "A".repeat(67));
        let error = write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            Some(&credential),
            Some("https://api.example.com/v1"),
            None,
            None,
        )
        .expect_err("a 67-character env name is refused");
        assert!(
            error.contains("[A-Z0-9_]{1,64}"),
            "the write boundary reports the name rule, got: {error}"
        );
        assert!(!error.contains("70-byte"), "got: {error}");
        assert!(
            !config.exists(),
            "a refused route must not create the configuration"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// The canonical default is omitted from the stored document, and a
    /// canonical non-default protocol is written under its canonical name.
    #[test]
    fn protocol_alias_is_written_as_the_canonical_default() {
        let root = scratch_directory("config-protocol-alias-default");
        let config = root.join("config.json");
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("openai-compatible"),
            None,
        )
        .expect("the legacy alias is accepted at the write boundary");
        let text = std::fs::read_to_string(&config).expect("read");
        assert!(
            !text.contains("\"protocol\""),
            "the canonical default is omitted from the file: {text}"
        );
        // The argument is honoured: a canonical non-default protocol is
        // written, so the omission above is the canonical-default rule rather
        // than an ignored parameter.
        let control = scratch_directory("config-protocol-control");
        let control_config = control.join("config.json");
        write_provider_config(
            &control_config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("openai-responses"),
            None,
        )
        .expect("a canonical protocol is accepted");
        let control_text =
            std::fs::read_to_string(&control_config).expect("read");
        assert!(
            control_text.contains("\"protocol\": \"openai-responses\""),
            "the canonical protocol is written: {control_text}"
        );
        let config_value =
            siralos_adapters::config::load_user_config(&config).expect("load");
        assert_eq!(
            config_value.provider.protocol,
            siralos_core::composition::Protocol::OpenAiCompletions
        );
        let _ = std::fs::remove_dir_all(control);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn protocol_alias_is_stored_under_its_canonical_name() {
        let root = scratch_directory("config-protocol-alias-anthropic");
        let config = root.join("config.json");
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("anthropic"),
            None,
        )
        .expect("the legacy alias is accepted at the write boundary");
        let text = std::fs::read_to_string(&config).expect("read");
        assert!(
            text.contains("\"protocol\": \"anthropic-messages\""),
            "the canonical name is stored: {text}"
        );
        let config_value =
            siralos_adapters::config::load_user_config(&config).expect("load");
        assert_eq!(
            config_value.provider.protocol,
            siralos_core::composition::Protocol::AnthropicMessages
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unknown_protocol_is_still_refused() {
        let root = scratch_directory("config-protocol-unknown");
        let config = root.join("config.json");
        let error = write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            None,
            Some("https://api.example.com/v1"),
            Some("gopher"),
            None,
        )
        .expect_err("an unknown protocol is refused");
        assert!(error.contains("openai-completions"), "got: {error}");
        assert!(
            !config.exists(),
            "a refused protocol must not stage or commit a configuration"
        );
        assert_eq!(
            std::fs::read_dir(&root).expect("read dir").count(),
            0,
            "a refused protocol must leave no temporary file behind"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// ACCEPTANCE: the TUI add/remove/model-switch write the user config and
    /// create no `siralos.toml`.
    #[test]
    fn route_writers_touch_only_the_user_config() {
        let root = scratch_directory("config-only");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let config = root.join("state").join("config.json");
        std::fs::create_dir_all(config.parent().expect("parent"))
            .expect("state dir");
        // add/edit
        write_provider_config(
            &config,
            "openai",
            "gpt-4o",
            Some("key:literal-secret"),
            Some("https://api.example.com/v1"),
            None,
            Some("Example"),
        )
        .expect("add");
        assert!(config.exists(), "the user configuration is written");
        // model switch
        let observed =
            observe_config_for_write(&config).expect("configuration token");
        super::persist_switched_model_at(
            &config,
            &observed,
            Some("openai"),
            "gpt-4.1",
        )
        .expect("model switch");
        assert!(
            std::fs::read_to_string(&config)
                .expect("read")
                .contains("gpt-4.1"),
            "the switch is persisted"
        );
        // remove
        remove_provider_config(&config).expect("remove");
        assert!(
            !std::fs::read_to_string(&config)
                .expect("read")
                .contains("\"provider\""),
            "the provider section is gone"
        );
        assert!(
            !workspace.join("siralos.toml").exists(),
            "no route writer may create a workspace siralos.toml"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A stale observation is refused with the branchable stale kind.
    #[test]
    fn stale_observation_is_refused() {
        let root = scratch_directory("config-stale");
        let config = root.join("config.json");
        std::fs::write(&config, br#"{"godot":{}}"#).expect("seed");
        let observed =
            observe_config_for_write(&config).expect("configuration token");
        std::fs::write(&config, br#"{"godot":{"discoverOnPath":false}}"#)
            .expect("intervening");
        let error = super::write_provider_config_at(
            &config, &observed, "openai", "gpt-4o", None, None, None, None,
        )
        .expect_err("stale revision refused");
        assert_eq!(error.kind, ConfigWriteErrorKind::StaleConcurrent);
        let _ = std::fs::remove_dir_all(root);
    }
}
