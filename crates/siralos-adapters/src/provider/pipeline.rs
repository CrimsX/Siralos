//! Shared bounded HTTP response reading and blocking-client construction.

use super::constants::MAX_RESPONSE_BYTES;
use super::redaction::redact_sensitive;

pub(super) fn bounded_body_text_from_bytes(
    mut bytes: Vec<u8>,
    secret: Option<&str>,
) -> String {
    let truncated = bytes.len() > MAX_RESPONSE_BYTES;
    bytes.truncate(MAX_RESPONSE_BYTES);
    if truncated {
        if let Some(secret) = secret.filter(|value| !value.is_empty()) {
            let max_encoded_len = secret
                .encode_utf16()
                .count()
                .saturating_mul(6)
                .max(secret.len().saturating_mul(3));
            let overlap = max_encoded_len.saturating_sub(1).min(bytes.len());
            bytes.truncate(bytes.len().saturating_sub(overlap));
        }
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    redact_sensitive(&text, secret)
}

/// Read an HTTP response body bounded at read time while retaining its bytes
/// for exact credential redaction. Control characters are not discarded here;
/// callers must redact the raw bounded text before copying any part of it to a
/// diagnostic or sanitized output surface.
pub(crate) fn bounded_body_text_raw(
    response: reqwest::blocking::Response,
    secret: Option<&str>,
) -> Result<String, String> {
    use std::io::Read;
    let mut limited = response.take((MAX_RESPONSE_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes).map_err(|err| err.to_string())?;
    Ok(bounded_body_text_from_bytes(bytes, secret))
}

/// Build the blocking HTTP client shared by the typed clients and the
/// whole-body generic protocols.
///
/// The openai, anthropic and generic responses/messages paths configure
/// `reqwest::blocking` identically — a 60-second request timeout and a
/// 10-second connect timeout — and differ only in the error prefix each puts
/// on a build failure, which its caller supplies. The generic completions
/// path uses an async client so cancellation can end a held response, and
/// mirrors these timeouts (60 seconds per read, 10 seconds to connect) without
/// calling this helper. The model-listing probe in `generic` deliberately uses
/// tighter timeouts and also does not call this helper.
///
/// # Errors
///
/// Returns the `reqwest` build error unchanged; callers prefix it.
pub(crate) fn build_http_client()
-> Result<reqwest::blocking::Client, reqwest::Error> {
    reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(60))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
}
