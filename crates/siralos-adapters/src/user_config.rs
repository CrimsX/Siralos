//! Observed writes for the trusted user configuration (S3.1).
//!
//! The provider route lives in ~/.siralos/config.json, so the three writers
//! that used to edit a workspace [profile] table (add/edit, model switch,
//! removal) edit this file instead. Every write observes the current bytes and
//! filesystem identity first, carries only a secret-free
//! [`ObservedWriteToken`](crate::atomic::ObservedWriteToken) across the form or
//! confirmation boundary, consumes that authority once, verifies the exact
//! staged bytes by re-parsing them with the one validator
//! ([`parse_user_config`]), and commits through the shared
//! [`stage_atomic`](crate::atomic::stage_atomic) primitive with mode 0600.
//!
//! Nothing here creates a workspace file: a user-config write touches only the
//! trusted configuration (and, for a first write, its private parent
//! directory).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::atomic::{
    AtomicWriteFailure, ObservedFile, ObservedWriteToken, stage_atomic,
};
use crate::config::{MAX_CONFIG_FILE_BYTES, UserConfig, parse_user_config};
use crate::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, capture_file_identity,
    is_link_or_reparse, read_complete_file_bounded,
};
use siralos_core::composition::{Protocol, ProviderRoute};

/// Machine-branchable class of a user-configuration write failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserConfigWriteErrorKind {
    /// The one-shot authority was already consumed.
    OneShotConsumed,
    /// Bytes or identity moved under the observation.
    StaleConcurrent,
    /// Reading, staging, or verifying the replacement failed.
    StagingFailed,
    /// The candidate document or route failed validation.
    InvalidValue,
    /// The identity-bound commit lost its race.
    CommitFailed,
}

/// One user-config write failure: a branchable kind plus the stable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserConfigWriteError {
    /// Machine-branchable failure class.
    pub kind: UserConfigWriteErrorKind,
    /// Deterministic, human-readable reason (never a value).
    pub message: String,
}

impl std::fmt::Display for UserConfigWriteError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn failure(
    kind: UserConfigWriteErrorKind,
    message: impl Into<String>,
) -> UserConfigWriteError {
    UserConfigWriteError { kind, message: message.into() }
}

fn stale() -> UserConfigWriteError {
    failure(
        UserConfigWriteErrorKind::StaleConcurrent,
        "config.json changed concurrently; reload before retrying",
    )
}

/// The route fields an add/edit form writes. The replay flags are deliberately
/// absent: a form never turns recording or replay on, so an existing value is
/// preserved.
#[derive(Debug, Clone)]
pub struct ProviderRouteWrite<'a> {
    /// Provider id (required by the form).
    pub provider: &'a str,
    /// Model id (required by the form).
    pub model: &'a str,
    /// Credential reference (env:NAME, key:VALUE, or bare env name).
    pub credential: Option<&'a str>,
    /// Endpoint override.
    pub endpoint: Option<&'a str>,
    /// Canonical protocol, when one was declared.
    pub protocol: Option<Protocol>,
    /// Model display name.
    pub model_display_name: Option<&'a str>,
}

/// Observe the exact configuration revision a writer must bind.
///
/// `None` means the target cannot bind a write at all: a symlink, a directory,
/// an oversized or unreadable file, or a target whose identity is unavailable.
/// An absent target binds an absent-revision authority instead.
#[must_use]
pub fn observe_user_config(path: &Path) -> Option<ObservedWriteToken> {
    let observed = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ObservedFile::<()>::from_observation(
                (),
                siralos_core::identity::sha256_hex(&[]),
                0,
                false,
                None,
                true,
            )
            .write_token();
        }
        Err(_) => return None,
    };
    if observed.file_type().is_symlink() || !observed.is_file() {
        return None;
    }
    let identity = capture_file_identity(&observed)?;
    let bytes = match read_complete_file_bounded(path, MAX_CONFIG_FILE_BYTES) {
        BoundedFileRead::Complete(bytes) => bytes,
        _ => return None,
    };
    let final_metadata = std::fs::symlink_metadata(path).ok()?;
    if final_metadata.file_type().is_symlink()
        || !final_metadata.is_file()
        || capture_file_identity(&final_metadata) != Some(identity.clone())
    {
        return None;
    }
    ObservedFile::<()>::from_observation(
        (),
        siralos_core::identity::sha256_hex(&bytes),
        bytes.len(),
        true,
        Some(identity),
        true,
    )
    .write_token()
}

/// Write the provider route into the trusted configuration.
///
/// The credential is stored verbatim as given. The written bytes are verified
/// through [`parse_user_config`] before the rename, and the target is
/// re-observed immediately before the compare-and-swap commit.
///
/// # Errors
///
/// Returns [`UserConfigWriteError`] for a consumed authority, a concurrent
/// change, an invalid route, a staging or verification failure, or a lost
/// commit race.
pub fn write_provider_route_at(
    path: &Path,
    observed: &ObservedWriteToken,
    route: &ProviderRouteWrite<'_>,
) -> Result<(), UserConfigWriteError> {
    commit(path, observed, |document| {
        let existing = existing_provider(document);
        let candidate = ProviderRoute {
            provider: Some(route.provider.to_owned()),
            model: Some(route.model.to_owned()),
            credential: route.credential.map(str::to_owned),
            endpoint: route.endpoint.map(str::to_owned),
            protocol: route.protocol.unwrap_or_default(),
            model_display_name: route
                .model_display_name
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            record_replay: existing
                .get("recordReplay")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            replay: existing
                .get("replay")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        candidate.validate().map_err(|error| {
            failure(UserConfigWriteErrorKind::InvalidValue, error.message)
        })?;
        let mut table = existing;
        table.insert(
            "provider".to_owned(),
            Value::String(route.provider.to_owned()),
        );
        table
            .insert("model".to_owned(), Value::String(route.model.to_owned()));
        set_or_remove(&mut table, "credential", route.credential);
        set_or_remove(&mut table, "endpoint", route.endpoint);
        set_or_remove(
            &mut table,
            "modelDisplayName",
            route.model_display_name.filter(|value| !value.is_empty()),
        );
        match route.protocol {
            Some(protocol) if protocol != Protocol::default() => {
                table.insert(
                    "protocol".to_owned(),
                    Value::String(protocol.as_str().to_owned()),
                );
            }
            _ => {
                table.remove("protocol");
            }
        }
        document.insert("provider".to_owned(), Value::Object(table));
        Ok(())
    })
}

/// Persist a live /model switch: only provider.model changes and any previous
/// display name is cleared.
///
/// # Errors
///
/// Same classes as [`write_provider_route_at`], plus a refusal when no provider
/// route is configured at all.
pub fn switch_provider_model_at(
    path: &Path,
    observed: &ObservedWriteToken,
    applied_provider: Option<&str>,
    model: &str,
) -> Result<(), UserConfigWriteError> {
    commit(path, observed, |document| {
        let mut table = existing_provider(document);
        let configured = table
            .get("provider")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let Some(configured) = configured else {
            return Err(failure(
                UserConfigWriteErrorKind::InvalidValue,
                "no provider configured in the trusted user configuration; cannot switch model",
            ));
        };
        if Some(configured) != applied_provider {
            return Err(failure(
                UserConfigWriteErrorKind::StaleConcurrent,
                "model switch refused: the configured provider changed; reload before switching",
            ));
        }
        let mut candidate = ProviderRoute::absent();
        candidate.model = Some(model.to_owned());
        candidate.validate().map_err(|error| {
            failure(UserConfigWriteErrorKind::InvalidValue, error.message)
        })?;
        table.insert("model".to_owned(), Value::String(model.to_owned()));
        table.remove("modelDisplayName");
        document.insert("provider".to_owned(), Value::Object(table));
        Ok(())
    })
}

/// Remove the whole provider route from the trusted configuration.
///
/// An absent section (or an absent file) is the truthful no-op: it succeeds
/// without rewriting anything only when the caller's token still describes that
/// exact state.
///
/// # Errors
///
/// Same classes as [`write_provider_route_at`].
pub fn remove_provider_route_at(
    path: &Path,
    observed: &ObservedWriteToken,
) -> Result<(), UserConfigWriteError> {
    commit(path, observed, |document| {
        document.remove("provider");
        Ok(())
    })
}

/// The provider section of a document under construction.
fn existing_provider(document: &Map<String, Value>) -> Map<String, Value> {
    document
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn set_or_remove(
    table: &mut Map<String, Value>,
    key: &str,
    value: Option<&str>,
) {
    match value {
        Some(value) if !value.is_empty() => {
            table.insert(key.to_owned(), Value::String(value.to_owned()));
        }
        _ => {
            table.remove(key);
        }
    }
}

/// The one write pipeline: consume, re-observe, mutate, stage with mode 0600,
/// re-parse the staged bytes, re-observe, compare-and-swap.
fn commit(
    path: &Path,
    observed: &ObservedWriteToken,
    mutate: impl FnOnce(
        &mut Map<String, Value>,
    ) -> Result<(), UserConfigWriteError>,
) -> Result<(), UserConfigWriteError> {
    observed.consume().map_err(|_| {
        failure(
            UserConfigWriteErrorKind::OneShotConsumed,
            "configuration write authority is one-shot; reload before retrying",
        )
    })?;
    let current = read_current(path)?;
    if !observed.matches_path(path, current.as_deref()) {
        return Err(stale());
    }
    let mut document = match &current {
        None => Map::new(),
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if text.trim().is_empty() => Map::new(),
            Ok(text) => match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(map)) => map,
                _ => {
                    return Err(failure(
                        UserConfigWriteErrorKind::InvalidValue,
                        "config.json is not a JSON object",
                    ));
                }
            },
            Err(_) => {
                return Err(failure(
                    UserConfigWriteErrorKind::InvalidValue,
                    "config.json is not valid UTF-8",
                ));
            }
        },
    };
    let before = document.clone();
    mutate(&mut document)?;
    if Value::Object(document.clone()) == Value::Object(before) {
        // Nothing changed: a removal of an absent section is a truthful no-op
        // and must not rewrite the file (the mode and bytes stay untouched).
        return Ok(());
    }
    let serialized = match serde_json::to_vec_pretty(&Value::Object(document))
    {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(failure(
                UserConfigWriteErrorKind::StagingFailed,
                "config.json could not be serialized",
            ));
        }
    };
    if serialized.len() > MAX_CONFIG_FILE_BYTES {
        return Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "config.json exceeds the byte bound",
        ));
    }
    let directory = ensure_parent_directory(path)?;
    // The staged file replaces the caller's exact target name: the observation
    // and the commit already bind that path, so a second name would write a
    // different file.
    let Some(file_name) = path.file_name().and_then(|name| name.to_str())
    else {
        return Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "the configuration path has no file name",
        ));
    };
    let staged = stage_atomic(
        &directory,
        file_name,
        &format!("{MUTATION_TEMP_PREFIX}config"),
        &serialized,
        Some(0o600),
    )
    .map_err(|_| {
        failure(
            UserConfigWriteErrorKind::StagingFailed,
            "configuration could not be staged",
        )
    })?;
    // Verify the exact staged bytes through the same validator startup uses.
    let verify =
        match read_complete_file_bounded(staged.path(), MAX_CONFIG_FILE_BYTES)
        {
            BoundedFileRead::Complete(bytes) => bytes,
            _ => {
                return Err(failure(
                    UserConfigWriteErrorKind::StagingFailed,
                    "staged configuration could not be read back",
                ));
            }
        };
    let verified: Result<UserConfig, ()> =
        serde_json::from_slice::<Value>(&verify)
            .map_err(|_| ())
            .and_then(|value| parse_user_config(&value).map_err(|_| ()));
    if verified.is_err() {
        return Err(failure(
            UserConfigWriteErrorKind::InvalidValue,
            "written configuration failed validation (details hidden)",
        ));
    }
    let final_bytes = read_current(path)?;
    if !observed.matches_path(path, final_bytes.as_deref()) {
        return Err(stale());
    }
    let committed =
        match final_bytes.as_deref().map(siralos_core::identity::sha256_hex) {
            Some(digest) => staged.commit_if_digest(&digest),
            None => staged.commit_if_absent(),
        };
    committed.map_err(map_atomic_failure)
}

/// Read the current bytes, treating absence as None and every other failure as
/// a staging refusal.
fn read_current(path: &Path) -> Result<Option<Vec<u8>>, UserConfigWriteError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "config.json could not be inspected",
        )),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "config.json must be a regular file; refusing symlink or special file",
        )),
        Ok(metadata) if !metadata.is_file() => Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "config.json must be a regular file; refusing symlink or special file",
        )),
        Ok(_) => match read_complete_file_bounded(path, MAX_CONFIG_FILE_BYTES)
        {
            BoundedFileRead::Complete(bytes) => Ok(Some(bytes)),
            _ => Err(failure(
                UserConfigWriteErrorKind::StagingFailed,
                "config.json could not be read",
            )),
        },
    }
}

/// Resolve the configuration's parent directory, creating it only when the
/// path itself is a real (non-link) directory or is absent.
fn ensure_parent_directory(
    path: &Path,
) -> Result<PathBuf, UserConfigWriteError> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    match std::fs::symlink_metadata(&directory) {
        Ok(metadata)
            if metadata.is_dir() && !is_link_or_reparse(&metadata) =>
        {
            Ok(directory)
        }
        Ok(_) => Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "the configuration directory must be a real directory",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(not(unix))]
            let builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&directory).map_err(|_| {
                failure(
                    UserConfigWriteErrorKind::StagingFailed,
                    "the configuration directory could not be created",
                )
            })?;
            Ok(directory)
        }
        Err(_) => Err(failure(
            UserConfigWriteErrorKind::StagingFailed,
            "the configuration directory could not be inspected",
        )),
    }
}

fn map_atomic_failure(error: AtomicWriteFailure) -> UserConfigWriteError {
    match error {
        AtomicWriteFailure::TargetChanged { .. }
        | AtomicWriteFailure::ParentChanged { .. }
        | AtomicWriteFailure::RequestedNameMismatch { .. } => stale(),
        AtomicWriteFailure::TargetIsNotARegularFile { .. } => failure(
            UserConfigWriteErrorKind::CommitFailed,
            "config.json must be a regular file; refusing symlink or special file",
        ),
        AtomicWriteFailure::StagedTooLarge { .. } => failure(
            UserConfigWriteErrorKind::CommitFailed,
            "configuration content exceeds the atomic staging bound",
        ),
        AtomicWriteFailure::TargetUnreadable { .. }
        | AtomicWriteFailure::ReplaceFailed { .. }
        | AtomicWriteFailure::Staged { .. }
        | AtomicWriteFailure::StagedIdentityUnverifiable { .. } => failure(
            UserConfigWriteErrorKind::CommitFailed,
            "configuration commit failed (details hidden)",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ProviderRouteWrite, UserConfigWriteErrorKind, observe_user_config,
        remove_provider_route_at, switch_provider_model_at,
        write_provider_route_at,
    };
    use crate::config::{MAX_CONFIG_FILE_BYTES, parse_user_config};
    use siralos_core::composition::Protocol;
    use std::path::{Path, PathBuf};

    fn scratch(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "siralos-user-config-{}-{nonce}-{label}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("scratch");
        root
    }

    fn route() -> ProviderRouteWrite<'static> {
        ProviderRouteWrite {
            provider: "openai",
            model: "gpt-4o",
            credential: Some("key:literal-secret"),
            endpoint: Some("https://api.example.com/v1"),
            protocol: Some(Protocol::OpenAiResponses),
            model_display_name: Some("Example Model"),
        }
    }

    fn parsed(path: &Path) -> crate::config::UserConfig {
        let bytes = std::fs::read(path).expect("read");
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).expect("json");
        parse_user_config(&value).expect("valid config")
    }

    /// A first write creates the file private, with the camelCase shape, and
    /// re-parses through the same validator startup uses.
    #[test]
    fn writer_stages_the_provider_route_with_mode_0600() {
        let root = scratch("write");
        let path = root.join("config.json");
        let observed = observe_user_config(&path).expect("absent observation");
        write_provider_route_at(&path, &observed, &route()).expect("write");
        let config = parsed(&path);
        assert_eq!(config.provider.provider.as_deref(), Some("openai"));
        assert_eq!(config.provider.model.as_deref(), Some("gpt-4o"));
        assert_eq!(
            config.provider.credential.as_deref(),
            Some("key:literal-secret")
        );
        assert_eq!(config.provider.protocol, Protocol::OpenAiResponses);
        let raw = std::fs::read_to_string(&path).expect("read");
        for key in [
            "\"provider\"",
            "\"model\"",
            "\"credential\"",
            "\"endpoint\"",
            "\"protocol\"",
            "\"modelDisplayName\"",
        ] {
            assert!(raw.contains(key), "missing {key} in {raw}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "the configuration file is private");
        }
        // The Debug rendering of the parsed value never echoes the literal.
        let debug = format!("{config:?}");
        assert!(!debug.contains("literal-secret"), "{debug}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The extracted token's A-to-B-to-A and one-shot rules hold at this
    /// boundary too.
    #[test]
    fn writer_refuses_aba_and_one_shot_replay() {
        let root = scratch("aba");
        let path = root.join("config.json");
        std::fs::write(&path, br#"{}"#).expect("seed");
        let observed = observe_user_config(&path).expect("observation");
        std::fs::write(
            &path,
            br#"{"moduleApproval":{"id":"a","abi":"b","digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#,
        )
        .expect("intervening");
        std::fs::remove_file(&path).expect("remove");
        std::fs::write(&path, br#"{}"#).expect("restore");
        let error = write_provider_route_at(&path, &observed, &route())
            .expect_err("ABA must be refused");
        assert_eq!(error.kind, UserConfigWriteErrorKind::StaleConcurrent);
        assert_eq!(
            std::fs::read(&path).expect("bytes"),
            b"{}".to_vec(),
            "a refused write leaves the target untouched"
        );
        // A one-shot authority cannot be replayed even on an unchanged file.
        let observed = observe_user_config(&path).expect("fresh observation");
        write_provider_route_at(&path, &observed, &route()).expect("first");
        let error = write_provider_route_at(&path, &observed, &route())
            .expect_err("second use refused");
        assert_eq!(error.kind, UserConfigWriteErrorKind::OneShotConsumed);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A model switch changes only the model and clears the display name; a
    /// removal deletes the section; unrelated sections survive.
    #[test]
    fn writer_switches_the_model_and_removes_the_route() {
        let root = scratch("switch");
        let path = root.join("config.json");
        std::fs::write(
            &path,
            br#"{"moduleApproval":{"id":"a","abi":"b","digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#,
        )
        .expect("seed");
        let observed = observe_user_config(&path).expect("observation");
        write_provider_route_at(&path, &observed, &route()).expect("write");
        let observed = observe_user_config(&path).expect("observation");
        switch_provider_model_at(&path, &observed, Some("openai"), "gpt-4.1")
            .expect("switch");
        let config = parsed(&path);
        assert_eq!(config.provider.model.as_deref(), Some("gpt-4.1"));
        assert!(config.provider.model_display_name.is_none());
        assert_eq!(config.provider.provider.as_deref(), Some("openai"));
        let observed = observe_user_config(&path).expect("observation");
        remove_provider_route_at(&path, &observed).expect("remove");
        let config = parsed(&path);
        assert!(config.provider.is_absent());
        assert!(config.module_approval.is_some());
        // Removing again is a truthful no-op only under a fresh observation.
        let observed = observe_user_config(&path).expect("observation");
        remove_provider_route_at(&path, &observed).expect("no-op");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A route the validators refuse is refused at the write boundary with the
    /// same rule, and no diagnostic echoes a value.
    #[test]
    fn writer_refuses_invalid_routes_without_echoing_values() {
        let root = scratch("invalid");
        let path = root.join("config.json");
        let bad = ProviderRouteWrite {
            credential: Some("key:literal-secret-must-not-print"),
            ..route()
        };
        let observed = observe_user_config(&path).expect("observation");
        // The empty key form is the refusal; the literal is merely carried.
        let mut empty_key = bad;
        empty_key.credential = Some("key:");
        let error = write_provider_route_at(&path, &observed, &empty_key)
            .expect_err("empty key value refused");
        assert_eq!(error.kind, UserConfigWriteErrorKind::InvalidValue);
        assert!(
            !error.message.contains("literal-secret"),
            "{}",
            error.message
        );
        // A contradictory document is refused by the same mutual exclusion
        // rather than being preserved silently.
        std::fs::write(
            &path,
            br#"{"provider":{"provider":"openai","recordReplay":true,"replay":true}}"#,
        )
        .expect("seed");
        let observed = observe_user_config(&path).expect("observation");
        let error = write_provider_route_at(&path, &observed, &route())
            .expect_err("contradictory flags refused");
        assert_eq!(error.kind, UserConfigWriteErrorKind::InvalidValue);
        let _ = std::fs::remove_dir_all(root);
        // The byte bound refuses the observation rather than binding it.
        let root = scratch("oversize");
        let path = root.join("config.json");
        std::fs::write(
            &path,
            format!("{{}}{}", " ".repeat(MAX_CONFIG_FILE_BYTES)),
        )
        .expect("oversize seed");
        assert!(observe_user_config(&path).is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
