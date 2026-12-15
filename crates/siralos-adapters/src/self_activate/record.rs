//! Bounded installation record for the self-update activation half.
//!
//! The record lives under the trusted state directory at
//! `<state>/self/installation-<installation-key>.json`, one record per
//! installation. The key is the SHA-256 of the canonical installation path, so
//! two installations with the same file name never share or overwrite each
//! other's state. The record names the current run, the installation key, the
//! installed file, the candidate digest and version, and the rollback image (a
//! file name beside the installation) with its digest. The record is written
//! before the first rename and updated after the health check. Its serialized
//! size is bounded and every field is validated before a rollback uses it, so a
//! truncated or tampered record is refused rather than interpreted.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use siralos_core::version::Version;

/// Maximum total serialized size of the installation record.
pub const MAX_INSTALLATION_RECORD_BYTES: usize = 4096;
/// Maximum byte length of a run id stored in the record.
pub const MAX_INSTALLATION_RUN_ID_BYTES: usize = 128;

/// Directory under the trusted state directory that owns self-build state.
const SELF_STATE_DIR: &str = "self";
/// Maximum byte length of one stored file name.
const MAX_FILE_NAME_BYTES: usize = 255;
/// Schema version of the installation document.
const RECORD_SCHEMA: u64 = 1;
/// Document kind of the installation record.
const RECORD_KIND: &str = "self-installation";
/// Prefix of one per-installation record file under `<state>/self/`.
const INSTALLATION_RECORD_PREFIX: &str = "installation-";
/// Suffix of one per-installation record file under `<state>/self/`.
const INSTALLATION_RECORD_SUFFIX: &str = ".json";

/// The lifecycle state recorded for the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallationStatus {
    /// Written before the first activation rename; the swap may be partial.
    Pending,
    /// The candidate was installed and passed its installed-path health check.
    Activated,
    /// The previous installation is back in place after a failed activation.
    Restored,
    /// An activation or rollback left the installation in an unknown state.
    Inconsistent,
    /// Written before the first rollback rename; the swap may be partial.
    RollbackPending,
    /// The rollback image is installed and passed its health check.
    RolledBack,
    /// A failed rollback was reverted so the current installation is back.
    RollbackReverted,
}

impl InstallationStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Activated => "activated",
            Self::Restored => "restored",
            Self::Inconsistent => "inconsistent",
            Self::RollbackPending => "rollback_pending",
            Self::RolledBack => "rolled_back",
            Self::RollbackReverted => "rollback_reverted",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "activated" => Some(Self::Activated),
            "restored" => Some(Self::Restored),
            "inconsistent" => Some(Self::Inconsistent),
            "rollback_pending" => Some(Self::RollbackPending),
            "rolled_back" => Some(Self::RolledBack),
            "rollback_reverted" => Some(Self::RollbackReverted),
            _ => None,
        }
    }
}

/// One validated installation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallationRecord {
    /// The recorded lifecycle state.
    pub(crate) status: InstallationStatus,
    /// The run that wrote this record (activation or rollback).
    pub(crate) run_id: String,
    /// The SHA-256 key of the canonical installation path.
    pub(crate) installation_key: String,
    /// The build run of the candidate receipt.
    pub(crate) candidate_run_id: String,
    /// The SHA-256 of the installed candidate bytes.
    pub(crate) candidate_digest: String,
    /// The version the candidate receipt reported.
    pub(crate) candidate_version: String,
    /// The rollback image file name beside the installation.
    pub(crate) rollback_image: String,
    /// The SHA-256 of the rollback image bytes.
    pub(crate) rollback_digest: String,
    /// The installed executable file name.
    pub(crate) installed_file: String,
}

impl InstallationRecord {
    /// Serialize the record compactly, returning None when the bounds refuse it.
    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        let value = json!({
            "schema": RECORD_SCHEMA,
            "kind": RECORD_KIND,
            "status": self.status.as_str(),
            "run_id": self.run_id,
            "installation_key": self.installation_key,
            "candidate_run_id": self.candidate_run_id,
            "candidate_digest": self.candidate_digest,
            "candidate_version": self.candidate_version,
            "rollback_image": self.rollback_image,
            "rollback_digest": self.rollback_digest,
            "installed_file": self.installed_file,
        });
        let bytes = serde_json::to_vec(&value).ok()?;
        (bytes.len() <= MAX_INSTALLATION_RECORD_BYTES).then_some(bytes)
    }

    /// Parse and validate one record from its bounded bytes.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let document =
            bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let value: Value = serde_json::from_slice(document).ok()?;
        if value.get("schema").and_then(Value::as_u64) != Some(RECORD_SCHEMA)
            || value.get("kind").and_then(Value::as_str) != Some(RECORD_KIND)
        {
            return None;
        }
        let status = InstallationStatus::parse(
            value.get("status").and_then(Value::as_str)?,
        )?;
        let run_id = valid_field(&value, "run_id", is_safe_run_id)?;
        let installation_key =
            valid_field(&value, "installation_key", is_sha256_hex)?;
        let candidate_run_id =
            valid_field(&value, "candidate_run_id", is_safe_run_id)?;
        let candidate_digest =
            valid_field(&value, "candidate_digest", is_sha256_hex)?;
        let candidate_version =
            valid_field(&value, "candidate_version", is_version)?;
        let rollback_image =
            valid_field(&value, "rollback_image", is_plain_file_name)?;
        let rollback_digest =
            valid_field(&value, "rollback_digest", is_sha256_hex)?;
        let installed_file =
            valid_field(&value, "installed_file", is_plain_file_name)?;
        if rollback_image == installed_file {
            return None;
        }
        Some(Self {
            status,
            run_id,
            installation_key,
            candidate_run_id,
            candidate_digest,
            candidate_version,
            rollback_image,
            rollback_digest,
            installed_file,
        })
    }

    /// A copy of this record with one updated status.
    pub(crate) fn with_status(&self, status: InstallationStatus) -> Self {
        let mut next = self.clone();
        next.status = status;
        next
    }

    /// A copy of this record with a new run id and status.
    pub(crate) fn with_run(
        &self,
        run_id: &str,
        status: InstallationStatus,
    ) -> Self {
        let mut next = self.clone();
        next.run_id = run_id.to_owned();
        next.status = status;
        next
    }
}

/// The per-installation record path under one trusted state directory.
pub(crate) fn installation_record_path(
    state_dir: &Path,
    installation_key: &str,
) -> PathBuf {
    state_dir.join(SELF_STATE_DIR).join(format!(
        "{INSTALLATION_RECORD_PREFIX}{installation_key}{INSTALLATION_RECORD_SUFFIX}"
    ))
}

/// Whether one field is a lowercase hexadecimal SHA-256 digest.
pub(crate) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether one run id is bounded and safe to use in a generated file name.
pub(crate) fn is_safe_run_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_INSTALLATION_RUN_ID_BYTES
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
        })
}

/// Whether one value is a single plain file name without a path component.
pub(crate) fn is_plain_file_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_FILE_NAME_BYTES
        && text != "."
        && text != ".."
        && !text
            .chars()
            .any(|character| matches!(character, '/' | '\\' | ':' | '\0'))
}

fn is_version(text: &str) -> bool {
    Version::parse(text).is_ok()
}

fn valid_field(
    value: &Value,
    name: &str,
    predicate: fn(&str) -> bool,
) -> Option<String> {
    let text = value.get(name).and_then(Value::as_str)?;
    predicate(text).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        InstallationRecord, InstallationStatus, is_plain_file_name,
        is_safe_run_id, is_sha256_hex,
    };

    const DIGEST: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn record() -> InstallationRecord {
        InstallationRecord {
            status: InstallationStatus::Pending,
            run_id: "run-1".to_owned(),
            installation_key: DIGEST.to_owned(),
            candidate_run_id: "run-2".to_owned(),
            candidate_digest: DIGEST.to_owned(),
            candidate_version: "0.0.0".to_owned(),
            rollback_image: "siralos.exe.rollback-run-1".to_owned(),
            rollback_digest: DIGEST.to_owned(),
            installed_file: "siralos.exe".to_owned(),
        }
    }

    #[test]
    fn record_round_trips_and_is_bounded() {
        let original = record();
        let bytes = original.encode().expect("encodable");
        assert!(bytes.len() <= super::MAX_INSTALLATION_RECORD_BYTES);
        assert_eq!(InstallationRecord::decode(&bytes), Some(original));
    }

    fn reject(
        original: &InstallationRecord,
        mutate: impl FnOnce(&mut InstallationRecord),
    ) {
        let mut broken = original.clone();
        mutate(&mut broken);
        let bytes = broken.encode().expect("encodable");
        assert_eq!(InstallationRecord::decode(&bytes), None);
    }

    #[test]
    fn record_rejects_invalid_fields_and_separator_names() {
        reject(&record(), |broken| {
            broken.installed_file = "..\\evil".to_owned();
        });
        reject(&record(), |broken| {
            broken.rollback_image = broken.installed_file.clone();
        });
        reject(&record(), |broken| {
            broken.candidate_digest = "ABCD".to_owned();
        });
        reject(&record(), |broken| {
            broken.rollback_image = "nested/rollback".to_owned();
        });
        reject(&record(), |broken| {
            broken.status = InstallationStatus::Pending;
            broken.installed_file = "\\".to_owned();
        });
        reject(&record(), |broken| {
            broken.installation_key = "not-a-digest".to_owned();
        });
    }

    #[test]
    fn name_and_identifier_validators_are_strict() {
        assert!(is_sha256_hex(DIGEST));
        assert!(!is_sha256_hex(&DIGEST.to_uppercase()));
        assert!(is_safe_run_id("run-1"));
        assert!(!is_safe_run_id("../run"));
        assert!(is_plain_file_name("siralos.exe"));
        assert!(!is_plain_file_name("a/b"));
        assert!(!is_plain_file_name(".."));
    }
}
