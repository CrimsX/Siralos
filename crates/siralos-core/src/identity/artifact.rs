//! Typed artifact digests over the crate's canonical JSON and SHA-256.
//!
//! Digest semantics are strictly content identity: a match never implies
//! trust, approval, authorization, or provenance.

use super::{CanonicalValue, canonicalize, sha256_hex};

/// The only digest algorithm in the single-digest architecture.
const ARTIFACT_DIGEST_ALGORITHM: &str = "sha256";

/// Validation failure at the artifact-identity boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactIdentityError {
    /// Bounded truthful message.
    pub message: String,
}

impl std::fmt::Display for ArtifactIdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ArtifactIdentityError {}

fn error(message: impl Into<String>) -> ArtifactIdentityError {
    ArtifactIdentityError { message: message.into() }
}

fn is_valid_artifact_type(artifact_type: &str) -> bool {
    let bytes = artifact_type.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphabetic()
    {
        return false;
    }
    bytes[1..].iter().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
    })
}

/// One typed content digest over a domain-separated canonical payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDigest {
    /// Always sha256.
    pub algorithm: String,
    /// Domain separator, e.g. TaskContract.
    pub artifact_type: String,
    /// Schema version of the canonical payload (not a revision).
    pub schema_version: u64,
    /// 64 lowercase hex characters.
    pub value: String,
}

fn canonical_artifact_payload(
    artifact_type: &str,
    schema_version: u64,
    payload: &CanonicalValue,
) -> Result<String, ArtifactIdentityError> {
    if !is_valid_artifact_type(artifact_type) {
        return Err(error(format!("Invalid artifact type: {artifact_type}")));
    }
    if schema_version < 1 {
        return Err(error(
            "An artifact schema version must be a positive safe integer.",
        ));
    }
    Ok(format!(
        "siralos:{artifact_type}:v{schema_version}\0{}",
        canonicalize(payload)
    ))
}

/// Typed digest of a domain-separated artifact.
///
/// # Errors
///
/// Returns [`ArtifactIdentityError`] for an invalid artifact type or a zero
/// schema version.
pub fn compute_artifact_digest(
    artifact_type: &str,
    schema_version: u64,
    payload: &CanonicalValue,
) -> Result<ArtifactDigest, ArtifactIdentityError> {
    let value = sha256_hex(
        canonical_artifact_payload(artifact_type, schema_version, payload)?
            .as_bytes(),
    );
    Ok(ArtifactDigest {
        algorithm: ARTIFACT_DIGEST_ALGORITHM.to_owned(),
        artifact_type: artifact_type.to_owned(),
        schema_version,
        value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(fields: &[(&str, &str)]) -> CanonicalValue {
        CanonicalValue::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    (
                        (*key).to_owned(),
                        CanonicalValue::Str((*value).to_owned()),
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn artifact_types_follow_the_oracle_pattern() {
        assert_eq!(
            canonical_artifact_payload(
                "TaskContract",
                1,
                &CanonicalValue::Null
            )
            .expect("valid type"),
            "siralos:TaskContract:v1\0null"
        );
        for bad in
            ["", "1abc", ".hidden", "a b", &"a".repeat(65), "has\\slash"]
        {
            assert!(matches!(
                canonical_artifact_payload(bad, 1, &CanonicalValue::Null),
                Err(ArtifactIdentityError { .. })
            ));
        }
        let payload = object(&[("id", "t")]);
        assert_eq!(
            canonical_artifact_payload("TaskPlan", 0, &payload)
                .expect_err("zero version rejected")
                .message,
            "An artifact schema version must be a positive safe integer."
        );
        assert!(
            canonical_artifact_payload("GuidanceManifest", 7, &payload)
                .is_ok()
        );
    }

    #[test]
    fn digest_is_deterministic_and_domain_separated() {
        let payload = object(&[("id", "t"), ("request", "do the thing")]);
        let digest = compute_artifact_digest("TaskContract", 1, &payload)
            .expect("valid digest");
        assert_eq!(digest.algorithm, "sha256");
        assert_eq!(digest.artifact_type, "TaskContract");
        assert_eq!(digest.schema_version, 1);
        assert_eq!(digest.value.len(), 64);
        let expected = sha256_hex(
            format!("siralos:TaskContract:v1\0{}", canonicalize(&payload))
                .as_bytes(),
        );
        assert_eq!(digest.value, expected);
        assert_ne!(
            compute_artifact_digest("TaskPlan", 1, &payload)
                .expect("valid digest")
                .value,
            digest.value
        );
    }
}
