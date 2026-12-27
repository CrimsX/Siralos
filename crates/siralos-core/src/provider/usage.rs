//! Display-only provider usage observed from live response bodies.

use serde_json::Value;

/// Display-only provider usage observed from one completed response.
///
/// This observation is never recorded, digested, or replayed; it exists to
/// drive the session footer. Anthropic cache accounting is normalized to
/// the OpenAI token vocabulary: `input_tokens` carries the whole prompt
/// (fresh input plus cache reads plus cache writes) and `cached_tokens`
/// carries only the tokens served from cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderUsageObservation {
    /// Total prompt tokens (Anthropic: input + cache read + cache write).
    pub input_tokens: Option<u64>,
    /// Output/completion tokens.
    pub output_tokens: Option<u64>,
    /// Tokens served from cache, where the provider reports them.
    pub cached_tokens: Option<u64>,
}

/// Parse a display-only usage observation from a sanitized bounded body.
///
/// Returns `None` when the body carries no usage object or no usable
/// numbers — the footer never fabricates a zero. OpenAI-compatible shapes
/// use `input_tokens`/`prompt_tokens`, `output_tokens`/`completion_tokens`,
/// and a cached count from `cached_tokens`,
/// `prompt_tokens_details.cached_tokens`,
/// `prompt_tokens_details.cached_tokens_details.cached_tokens`, or
/// `input_tokens_details.cached_tokens`. When the Anthropic cache fields
/// (`cache_read_input_tokens`, `cache_creation_input_tokens`) are present,
/// the prompt total is `input_tokens + cache_read + cache_creation` and
/// `cached_tokens` is the cache read. Non-numeric, negative, or
/// non-integer numbers are treated as absent.
#[must_use]
pub fn parse_provider_usage_observation(
    body_text: &str,
) -> Option<ProviderUsageObservation> {
    let value: Value = serde_json::from_str(body_text).ok()?;
    let usage = value.get("usage")?.as_object()?;
    let cache_read = extract_u64_obj(usage, "cache_read_input_tokens");
    let cache_creation = extract_u64_obj(usage, "cache_creation_input_tokens");
    let input_tokens = if cache_read.is_some() || cache_creation.is_some() {
        usage.get("input_tokens").and_then(as_bounded_u64).map(|input| {
            input
                .saturating_add(cache_read.unwrap_or(0))
                .saturating_add(cache_creation.unwrap_or(0))
        })
    } else {
        extract_u64_obj(usage, "input_tokens")
            .or_else(|| extract_u64_obj(usage, "prompt_tokens"))
    };
    let output_tokens = extract_u64_obj(usage, "output_tokens")
        .or_else(|| extract_u64_obj(usage, "completion_tokens"));
    let cached_tokens = if cache_read.is_some() {
        cache_read
    } else {
        extract_u64_obj(usage, "cached_tokens").or_else(|| {
            usage
                .get("prompt_tokens_details")
                .and_then(Value::as_object)
                .and_then(|obj| {
                    extract_u64_obj(obj, "cached_tokens").or_else(|| {
                        obj.get("cached_tokens_details")
                            .and_then(Value::as_object)
                            .and_then(|inner| {
                                extract_u64_obj(inner, "cached_tokens")
                            })
                    })
                })
                .or_else(|| {
                    usage
                        .get("input_tokens_details")
                        .and_then(Value::as_object)
                        .and_then(|obj| extract_u64_obj(obj, "cached_tokens"))
                })
        })
    };
    if input_tokens.is_none()
        && output_tokens.is_none()
        && cached_tokens.is_none()
    {
        return None;
    }
    Some(ProviderUsageObservation {
        input_tokens,
        output_tokens,
        cached_tokens,
    })
}

fn extract_u64_obj(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Option<u64> {
    obj.get(key).and_then(as_bounded_u64)
}

fn as_bounded_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}
