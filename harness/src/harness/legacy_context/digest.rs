//! Artifact digest primitive retained for the historical graph records.
//!
//! Copied from the product's determinism helper when the graph family moved
//! here; the framing and canonicalization are unchanged so pinned digests
//! stay exact.

use serde_json::Value;
use siralos_core::identity::{canonical_json_value, sha256_hex};

/// Digest a JSON payload through the domain-separated artifact primitive.
pub(crate) fn digest_artifact_payload(
    artifact_type: &str,
    schema_version: u64,
    payload: &Value,
) -> Result<String, String> {
    if schema_version < 1 {
        return Err(
            "An artifact schema version must be a positive safe integer."
                .to_owned(),
        );
    }
    let framed = format!(
        "siralos:{artifact_type}:v{schema_version}\u{0}{}",
        canonical_json_value(payload)
    );
    Ok(sha256_hex(framed.as_bytes()))
}
