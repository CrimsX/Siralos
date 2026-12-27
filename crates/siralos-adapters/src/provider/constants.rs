//! Shared provider constants.
//!
//! The bounded response-body limit and the fixed wire and turn-lifecycle
//! strings that several provider paths share have one home here.

/// Cancellation message for a signal tripped before the provider starts.
pub(crate) const CANCELLED_BEFORE_PROVIDER_START: &str =
    "Host cancelled the turn before provider start";

/// Cancellation message for a signal already tripped before the provider call.
pub(crate) const CANCELLED_BEFORE_HTTP_CALL: &str =
    "Host cancelled before HTTP call";

/// Cancellation message for a signal tripped before the request is sent.
pub(crate) const CANCELLED_BEFORE_HTTP_SEND: &str =
    "Host cancelled before HTTP send";

/// Cancellation message for a signal tripped once the response has arrived.
pub(crate) const CANCELLED_AFTER_HTTP_RESPONSE: &str =
    "Host cancelled after HTTP response";

/// The `anthropic-version` header value every Anthropic-shaped path sends.
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Maximum provider response body bytes accepted before truncation.
pub(crate) const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
