//! Host-mediated credential handling (Stage 8, decision 67 C2, 68 §1).
//!
//! `HostCredential` is a newtype for the resolved `env:` reference that is
//! `!Serialize`, `!Debug` (redacted), and never written to
//! the trusted configuration, the workspace lock, `Context`, and logs. The `env:` name is
//! validated at the trusted-configuration boundary (`config.rs`), and the
//! Host resolves `std::env::var` at startup, holding the bytes only for the
//! `ModelProvider` call.

use std::fmt;

/// Redacted, non-serializable credential bytes held in memory only for one
/// `ModelProvider` call. `Debug`/`Display` print `[REDACTED]`, and the type
/// is `!Serialize` by not implementing it.
#[derive(Clone)]
pub struct HostCredential {
    bytes: Vec<u8>,
}

impl HostCredential {
    /// Resolve credential string `value` (supports `env:NAME`, `key:VALUE`, or bare legacy env name).
    /// `env:NAME` resolves the env var at use time; `key:VALUE` is the literal Bearer token;
    /// a bare value (legacy) is treated as an env-var name for compat.
    /// Never logs or echoes the value; errors never include the secret bytes.
    pub fn from_credential_str(value: &str) -> Result<Self, String> {
        if value.starts_with("env:") {
            return Self::from_env_ref(value);
        }
        if let Some(inner) = value.strip_prefix("key:") {
            if inner.is_empty() {
                return Err(
                    "A credential key: value must be non-empty.".to_owned()
                );
            }
            if inner.len()
                > siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
            {
                return Err(format!(
                    "The credential key value exceeds the {}-byte bound.",
                    siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
                ));
            }
            if inner.contains('\0') {
                return Err("A credential must not contain NUL.".to_owned());
            }
            return Ok(Self { bytes: inner.as_bytes().to_vec() });
        }
        // Bare legacy compat: treat as env-var name.
        if siralos_core::composition::is_credential_env_name(value) {
            let var = std::env::var(value)
                .map_err(|_| format!("env var {value} is not set"))?;
            if var.is_empty() {
                return Err(
                    "A resolved credential must not be empty.".to_owned()
                );
            }
            if var.len()
                > siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
            {
                return Err(format!(
                    "The resolved credential exceeds the {}-byte bound.",
                    siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
                ));
            }
            if var.contains('\0') {
                return Err(
                    "A resolved credential must not contain NUL.".to_owned()
                );
            }
            return Ok(Self { bytes: var.into_bytes() });
        }
        Err("A credential must be \"env:NAME\" or \"key:VALUE\" where NAME matches [A-Z0-9_]{1,64}.".to_owned())
    }

    /// Resolve `env:` reference `value` (e.g., `"env:OPENAI_API_KEY"`) via
    /// `std::env::var` for the name after `env:`. Returns the redacted
    /// credential on success, or a typed error that never echoes the value.
    ///
    /// The `env:` prefix and name were already validated at the
    /// trusted-configuration boundary, but this re-checks for defense in depth.
    pub fn from_env_ref(value: &str) -> Result<Self, String> {
        if !value.starts_with("env:") {
            return Err("A credential must start with \"env:\".".to_owned());
        }
        let name = &value[4..];
        if !siralos_core::composition::is_credential_env_name(name) {
            return Err(
                "A credential env name must match [A-Z0-9_]{1,64} after \"env:\"."
                    .to_owned(),
            );
        }
        let var = std::env::var(name)
            .map_err(|_| format!("env var {name} is not set"))?;
        if var.is_empty() {
            return Err("A resolved credential must not be empty.".to_owned());
        }
        if var.len()
            > siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
        {
            return Err(format!(
                "The resolved credential exceeds the {}-byte bound.",
                siralos_core::composition::MAX_PROFILE_CREDENTIAL_KEY_BYTES
            ));
        }
        if var.contains('\0') {
            return Err(
                "A resolved credential must not contain NUL.".to_owned()
            );
        }
        Ok(Self { bytes: var.into_bytes() })
    }

    /// Redact this credential's raw and JSON-escaped forms from text that
    /// may cross a diagnostic boundary.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let secret = String::from_utf8_lossy(self.as_bytes());
        crate::provider::redact_sensitive(text, Some(&secret))
    }

    /// Compare two resolved credentials without exposing their bytes.
    #[must_use]
    pub fn same_credential(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }

    /// Expose the bytes only to the `ModelProvider` adapters in this crate.
    /// The returned slice must never be logged, serialized, or stored in
    /// the trusted configuration, the workspace lock, and `Context`.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Test-only constructor that bypasses `env:` resolution. The bytes are
    /// held as `HostCredential` with the same redaction guarantees, but no
    /// `std::env::var` is called, so no `unsafe` is required.
    #[cfg(any(test, feature = "differential-harness"))]
    pub fn from_bytes_for_test(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }
}

impl fmt::Debug for HostCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostCredential([REDACTED])")
    }
}

impl fmt::Display for HostCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::HostCredential;

    #[test]
    fn debug_is_redacted() {
        let cred = HostCredential { bytes: b"sk-secret".to_vec() };
        assert_eq!(format!("{cred:?}"), "HostCredential([REDACTED])");
        assert_eq!(format!("{cred}"), "[REDACTED]");
    }

    #[test]
    fn env_ref_must_be_env_prefix() {
        assert!(HostCredential::from_env_ref("OPENAI_API_KEY").is_err());
        assert!(HostCredential::from_env_ref("env:").is_err());
    }
}
