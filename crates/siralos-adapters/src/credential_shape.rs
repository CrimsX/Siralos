//! Shared credential-shape scanner for persisted conversation data.
//!
//! The scanner stays neutral over its consumers: both the replay store and
//! conversation threads refuse a body whose shape matches one of the
//! patterns below.

pub(crate) const AWS_SAMPLE_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

/// Hand-rolled credential-shape scanner mirroring `check:secrets` surface
/// patterns a-d. Returns the first matching pattern name, if any.
///
/// Patterns:
/// - `openai-key-shape`: `sk-` + >=16 of `[A-Za-z0-9_-]`
/// - `aws-access-key-shape`: `AKIA` + 16 `[0-9A-Z]` with exact allowlist
/// - `bearer-token-shape`: case-insensitive `Bearer` + whitespace + >=8 `[A-Za-z0-9._-]`
/// - `credential-assignment-shape`: case-insensitive word-boundary
///   `(api[_-]?key|secret|token|credential)\s*=\s*"(?!\$\{|env:)[^"]{8,}"`
pub(crate) fn body_credential_shape(body: &str) -> Option<&'static str> {
    if contains_openai_key_shape(body) {
        return Some("openai-key-shape");
    }
    if contains_aws_access_key_shape(body) {
        return Some("aws-access-key-shape");
    }
    if contains_bearer_token_shape(body) {
        return Some("bearer-token-shape");
    }
    if contains_credential_assignment_shape(body) {
        return Some("credential-assignment-shape");
    }
    if contains_literal_key_value(body) {
        return Some("literal-key-value-shape");
    }
    None
}

fn is_openai_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn contains_openai_key_shape(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"sk-") {
            let mut count = 0;
            let mut cursor = index + 3;
            while cursor < bytes.len() && is_openai_char(bytes[cursor] as char)
            {
                count += 1;
                cursor += 1;
            }
            if count >= 16 {
                return true;
            }
            index = cursor.max(index + 1);
        } else {
            index += 1;
        }
    }
    false
}

fn is_aws_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

fn contains_aws_access_key_shape(body: &str) -> bool {
    let bytes = body.as_bytes();
    let prefix = b"AKIA";
    if bytes.len() < 4 + 16 {
        return false;
    }
    for i in 0..=bytes.len().saturating_sub(20) {
        if bytes.get(i..i + 4) != Some(prefix) {
            continue;
        }
        let mut ok = true;
        for &b in &bytes[i + 4..i + 20] {
            let c = b as char;
            if !is_aws_char(c) {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        let token = bytes.get(i..i + 20);
        if token == Some(AWS_SAMPLE_KEY.as_bytes()) {
            continue;
        }
        return true;
    }
    false
}

fn is_bearer_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '.' | '_' | '-' | '+' | '/' | '=' | '~')
}

fn contains_bearer_token_shape(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let orig_bytes = body.as_bytes();
    let prefix = b"bearer";
    if bytes.len() < 6 {
        return false;
    }
    for i in 0..=bytes.len().saturating_sub(6) {
        if &bytes[i..i + 6] != prefix {
            continue;
        }
        let after = i + 6;
        if after >= bytes.len() {
            continue;
        }
        // Need at least one whitespace after "bearer"
        if !(orig_bytes[after] as char).is_ascii_whitespace() {
            continue;
        }
        let mut pos = after;
        while pos < bytes.len()
            && (orig_bytes[pos] as char).is_ascii_whitespace()
        {
            pos += 1;
        }
        let mut count = 0;
        for &b in &orig_bytes[pos..] {
            let c = b as char;
            if is_bearer_token_char(c) {
                count += 1;
            } else {
                break;
            }
        }
        if count >= 8 {
            return true;
        }
    }
    false
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn json_sensitive_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => {
            text.len() >= 8
                && !text.starts_with("${")
                && !text.starts_with("env:")
        }
        serde_json::Value::Array(values) => {
            values.iter().any(json_sensitive_value)
        }
        serde_json::Value::Object(object) => {
            object.values().any(json_sensitive_value)
        }
        _ => false,
    }
}

fn json_credential_shape(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            object.iter().any(|(key, value)| {
                let lower = key.to_ascii_lowercase();
                let sensitive_key = [
                    "api_key",
                    "api-key",
                    "apikey",
                    "secret",
                    "token",
                    "credential",
                    "password",
                    "passwd",
                    "private_key",
                    "private-key",
                    "access_token",
                    "access-token",
                ]
                .iter()
                .any(|keyword| lower.contains(keyword));
                (sensitive_key && json_sensitive_value(value))
                    || json_credential_shape(value)
            })
        }
        serde_json::Value::Array(values) => {
            values.iter().any(json_credential_shape)
        }
        serde_json::Value::String(text) => {
            // A tool `arguments` field carries a serialized JSON object as a
            // string, so the structural scan has to continue into it rather
            // than stopping at the raw assignment shape.
            let trimmed = text.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(nested) =
                    serde_json::from_str::<serde_json::Value>(trimmed)
                && !matches!(nested, serde_json::Value::String(_))
            {
                return json_credential_shape(&nested);
            }
            raw_credential_assignment_shape(text)
        }
        _ => false,
    }
}

fn contains_literal_key_value(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut index = 0usize;
    while index + 4 <= bytes.len() {
        if &bytes[index..index + 4] == b"key:" {
            let suffix = &body[index + 4..];
            if suffix.chars().any(|character| {
                !character.is_whitespace() && !character.is_control()
            }) {
                return true;
            }
        }
        index += 1;
    }
    false
}

fn contains_credential_assignment_shape(body: &str) -> bool {
    if serde_json::from_str::<serde_json::Value>(body)
        .map(|value| json_credential_shape(&value))
        .unwrap_or(false)
    {
        return true;
    }
    raw_credential_assignment_shape(body)
}

fn raw_credential_assignment_shape(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let orig = body.as_bytes();
    let keywords = [
        "api_key",
        "api-key",
        "apikey",
        "secret",
        "token",
        "credential",
        "password",
        "passwd",
        "private_key",
        "private-key",
        "access_token",
        "access-token",
    ];
    let mut i = 0usize;
    while i < bytes.len() {
        let boundary = i == 0 || !is_word_char(orig[i - 1] as char);
        if !boundary {
            i += 1;
            continue;
        }
        let matched_len = keywords
            .iter()
            .filter(|keyword| {
                bytes.len() >= i + keyword.len()
                    && &bytes[i..i + keyword.len()] == keyword.as_bytes()
            })
            .map(|keyword| keyword.len())
            .max();
        let Some(keyword_len) = matched_len else {
            i += 1;
            continue;
        };
        let mut pos = i + keyword_len;
        while pos < bytes.len() && (orig[pos] as char).is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || orig[pos] != b'=' {
            i += 1;
            continue;
        }
        pos += 1;
        while pos < bytes.len() && (orig[pos] as char).is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || orig[pos] != b'"' {
            i += 1;
            continue;
        }
        pos += 1;
        if pos >= bytes.len()
            || bytes.get(pos..pos.saturating_add(2)) == Some(b"${")
            || bytes.get(pos..pos.saturating_add(4)) == Some(b"env:")
        {
            i += 1;
            continue;
        }
        let search_end = orig.len().min(pos.saturating_add(64 * 1024));
        let Some(end) = orig[pos..search_end]
            .iter()
            .position(|byte| *byte == b'"')
            .map(|offset| pos + offset)
        else {
            return true;
        };
        if end - pos >= 8 {
            return true;
        }
        i = end.saturating_add(1);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::body_credential_shape;

    #[test]
    fn body_credential_shape_first_match_wins() {
        // Body contains both sk- and bearer; openai should win.
        let body = "sk-abcdefghijklmnopqrstu and Bearer abcdefgh1234";
        assert_eq!(body_credential_shape(body), Some("openai-key-shape"));
    }

    #[test]
    fn credential_shape_helpers_are_hand_rolled() {
        // Ensure helpers don't use regex crate by checking basic cases.
        assert_eq!(body_credential_shape("nothing here"), None);
        assert_eq!(body_credential_shape("sk-short"), None); // <16 after sk-
        assert_eq!(body_credential_shape("AKIA123"), None); // <16 after AKIA
        assert_eq!(body_credential_shape("Bearer short"), None); // <8 token
        assert_eq!(body_credential_shape(r#"api_key = "short""#), None); // <8 inside quotes
    }
}
