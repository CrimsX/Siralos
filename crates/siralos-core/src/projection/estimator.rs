//! Deterministic token estimation.
//!
//! `estimate_tokens("") = 0`, otherwise `ceil(utf8_bytes / 4)`.
//! Conversation item estimation sums the exact frozen field set before
//! ceiling once; structured JSON bytes follow `JSON.stringify`-equivalent
//! serialization and non-serializable values contribute 0.

use serde_json::Value;

use crate::provider::ConversationItem;

/// Estimate tokens for plain text.
///
/// Empty string → 0, otherwise `ceil(utf8_bytes / 4)`.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.len();
    bytes.div_ceil(4)
}

/// Estimate tokens for a JSON value via its compact serialization.
///
/// Non-serializable values contribute 0 (in practice serde_json::Value
/// is always serializable; the 0 path is for non-Value callers).
pub fn estimate_json_tokens(value: &Value) -> usize {
    let Ok(serialized) = serde_json::to_string(value) else {
        return 0;
    };
    estimate_tokens(&serialized)
}

/// Token + byte accounting for one conversation item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenEstimate {
    /// Estimated tokens (ceil of total bytes / 4).
    pub tokens: usize,
    /// Total UTF-8 bytes summed.
    pub bytes: usize,
}

/// Estimate one conversation item using the frozen field set.
///
/// Sums UTF-8 bytes of string fields `content`, `summary`, `message`,
/// `toolName`, `callId`, JSON bytes of `input`, JSON bytes of object
/// `output`, and nested `result.summary`/`result.message` (tool_result
/// case). Non-object items contribute 0.
pub fn estimate_conversation_item_tokens(
    item: &ConversationItem,
) -> TokenEstimate {
    let mut bytes: usize = 0;
    match item {
        ConversationItem::UserMessage { content } => {
            bytes += content.len();
        }
        ConversationItem::AssistantMessage { content } => {
            bytes += content.len();
        }
        ConversationItem::AssistantToolCall { call_id, tool_name, input } => {
            bytes += call_id.len();
            bytes += tool_name.len();
            if let Some(value) = input.value() {
                // JSON.stringify-equivalent; serde_json::Value is always
                // serializable, but we treat failure as 0 per contract.
                if let Ok(serialized) = serde_json::to_string(value) {
                    bytes += serialized.len();
                }
            }
        }
        ConversationItem::ToolResult { call_id, tool_name, result } => {
            bytes += call_id.len();
            bytes += tool_name.len();
            // The provider receives the serialized successful `output`
            // alongside the projected summary. Count both so request
            // budgeting cannot under-estimate a large tool result.
            match result {
                crate::provider::ToolExecutionResult::Success {
                    output,
                    summary,
                } => {
                    bytes += summary.len();
                    if let Ok(serialized) = serde_json::to_string(output) {
                        bytes += serialized.len();
                    }
                }
                other => {
                    bytes += other.message().len();
                }
            }
        }
    }
    let tokens = if bytes == 0 { 0 } else { bytes.div_ceil(4) };
    TokenEstimate { tokens, bytes }
}

/// Estimate tokens for a whole conversation (sum of per-item tokens).
pub fn estimate_conversation_tokens(items: &[ConversationItem]) -> usize {
    items
        .iter()
        .map(|item| estimate_conversation_item_tokens(item).tokens)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{estimate_conversation_item_tokens, estimate_tokens};
    use crate::provider::{
        AssistantToolCallInput, ConversationItem, ToolExecutionResult,
    };
    use serde_json::json;

    #[test]
    fn empty_is_zero() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        // 2 UTF-8 bytes → ceil(2/4)=1
        assert_eq!(estimate_tokens("é"), 1);
        assert_eq!(estimate_tokens("a"), 1);
    }

    #[test]
    fn conversation_items() {
        let item = ConversationItem::UserMessage { content: "u1".to_owned() };
        let est = estimate_conversation_item_tokens(&item);
        assert_eq!(est.tokens, 1);
        assert_eq!(est.bytes, 2);
    }

    #[test]
    fn assistant_tool_call_input() {
        let item = ConversationItem::AssistantToolCall {
            call_id: "c1".to_owned(),
            tool_name: "t".to_owned(),
            input: AssistantToolCallInput::Present(json!({})),
        };
        // callId "c1" 2 + toolName "t" 1 + input "{}" 2 = 5 bytes → ceil(5/4)=2
        let est = estimate_conversation_item_tokens(&item);
        assert_eq!(est.tokens, 2);
    }

    #[test]
    fn tool_result_success() {
        let item = ConversationItem::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "t".to_owned(),
            result: ToolExecutionResult::Success {
                output: json!({"ok": true}),
                summary: "r1".to_owned(),
            },
        };
        // callId 2 + toolName 1 + summary "r1" 2 + output '{"ok":true}' 11
        // = 16 bytes, ceil(16/4) = 4 tokens.
        let est = estimate_conversation_item_tokens(&item);
        assert_eq!(est.tokens, 4);
        assert_eq!(est.bytes, 16);
    }

    #[test]
    fn successful_tool_output_is_counted() {
        let content = "x".repeat(47_000);
        let item = ConversationItem::ToolResult {
            call_id: "read-1".to_owned(),
            tool_name: "read".to_owned(),
            result: ToolExecutionResult::Success {
                output: json!({
                    "path": "large.txt",
                    "content": content,
                    "startLine": 1,
                    "endLine": 1,
                    "totalLines": 1,
                    "truncated": false,
                }),
                summary: "1 lines".to_owned(),
            },
        };
        let est = estimate_conversation_item_tokens(&item);
        assert!(
            est.tokens > 11_000,
            "47 KB of serialized output must be budgeted, got {} tokens",
            est.tokens
        );
    }
}
