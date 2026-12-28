//! Credential-safe display helpers shared by TUI state and rendering.

fn has_line_control(value: &str) -> bool {
    value.chars().any(|character| {
        matches!(character, '\n' | '\r' | '\t')
            || ((character as u32) >= 0x80 && character.is_control())
    })
}

pub(super) fn safe_provider_message(value: &str) -> String {
    if has_line_control(value)
        || value.contains("key:")
        || value.contains('@')
        || value.contains("://")
    {
        "[provider detail redacted]".to_owned()
    } else {
        crate::sanitize::sanitize_for_display(value)
    }
}

/// Approval-preview line projection for provider details.
pub(super) fn safe_approval_message(value: &str) -> String {
    if has_line_control(value)
        || value.contains("key:")
        || value.contains("://")
    {
        "[provider detail redacted]".to_owned()
    } else {
        crate::sanitize::sanitize_for_display(value)
    }
}

/// Project an untrusted provider/model label into a bounded display value.
pub(super) fn safe_display_label(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if has_line_control(value)
        || lower.starts_with("sk-")
        || lower.starts_with("akia")
        || lower.contains("key:")
        || lower.contains("secret")
        || lower.contains("token")
    {
        return "[REDACTED]".to_owned();
    }
    crate::sanitize::sanitize_for_display(value).chars().take(256).collect()
}

pub(super) fn safe_provider_message_for_credential(
    value: &str,
    credential: Option<&str>,
) -> String {
    if credential.is_some() {
        "[provider detail redacted]".to_owned()
    } else {
        safe_provider_message(value)
    }
}
