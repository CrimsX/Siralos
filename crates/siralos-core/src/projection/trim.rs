//! Disposable conversation reduction preserving atomic pairs.
//!
//! Operates on a detached provider-request copy only. The active turn and
//! its tool results are always kept first; older complete turns are then
//! retained newest-first while they fit, and the result is emitted in
//! chronological order. Whole tool-call/result pairs are atomic. User
//! messages from dropped older turns leave with their turn; the active
//! user message always survives. Invalid transcripts remain unreduced
//! (fail closed), and an active turn that cannot fit is left for the
//! existing hard-limit failure.

use crate::provider::{ConversationItem, validate_conversation_items};

use super::estimator::estimate_conversation_tokens;

/// Result of trimming.
#[derive(Debug, Clone, PartialEq)]
pub struct TrimResult {
    /// Kept items (detached copy).
    pub items: Vec<ConversationItem>,
    /// Tokens of the kept items (re-estimated after trimming).
    pub estimated_tokens: usize,
    /// Number of input items dropped.
    pub dropped_items: usize,
}

fn unchanged(items: &[ConversationItem], tokens: usize) -> TrimResult {
    TrimResult {
        items: items.to_vec(),
        estimated_tokens: tokens,
        dropped_items: 0,
    }
}

/// Trim a conversation to fit `max_tokens` while preserving pair atomicity.
///
/// Contract:
/// - if `original_tokens <= max_tokens`, return a detached copy with 0 dropped
///   without validating the transcript;
/// - if over budget, validate; an invalid transcript is returned unchanged;
/// - the active turn is everything after the final user message. If that turn
///   alone exceeds the budget, return the transcript unchanged so the existing
///   hard-limit failure remains authoritative;
/// - otherwise keep the active turn, then the newest complete earlier turns
///   that fit. Stop at the first earlier turn that does not fit, so older
///   turns are dropped as a contiguous suffix;
/// - emit the kept earlier turns oldest-first, followed by the active turn,
///   with every call/result pair in its original order.
pub fn trim_conversation_preserving_pairs(
    items: &[ConversationItem],
    max_tokens: usize,
) -> TrimResult {
    let original_tokens = estimate_conversation_tokens(items);
    if original_tokens <= max_tokens {
        return unchanged(items, original_tokens);
    }
    if validate_conversation_items(items).is_err() {
        return unchanged(items, original_tokens);
    }
    let Some(active_start) = items.iter().rposition(|item| {
        matches!(item, ConversationItem::UserMessage { .. })
    }) else {
        // No turn boundary: there is no safe active-turn split.
        return unchanged(items, original_tokens);
    };
    let active = &items[active_start..];
    let active_tokens = estimate_conversation_tokens(active);
    if active_tokens > max_tokens {
        // The existing pressure hard-limit owns this failure. Do not split
        // the active turn or drop its tool results.
        return unchanged(items, original_tokens);
    }

    let earlier = &items[..active_start];
    let mut turns: Vec<&[ConversationItem]> = Vec::new();
    let mut start = 0usize;
    for (index, item) in earlier.iter().enumerate() {
        if matches!(item, ConversationItem::UserMessage { .. })
            && index > start
        {
            turns.push(&earlier[start..index]);
            start = index;
        }
    }
    if start < earlier.len() {
        turns.push(&earlier[start..]);
    }

    let mut budget = max_tokens - active_tokens;
    let mut kept_turns: Vec<&[ConversationItem]> = Vec::new();
    for turn in turns.iter().rev() {
        let tokens = estimate_conversation_tokens(turn);
        if tokens > budget {
            break;
        }
        kept_turns.push(turn);
        budget -= tokens;
    }
    kept_turns.reverse();

    let mut kept = Vec::with_capacity(
        kept_turns.iter().map(|turn| turn.len()).sum::<usize>() + active.len(),
    );
    for turn in kept_turns {
        kept.extend_from_slice(turn);
    }
    kept.extend_from_slice(active);
    let dropped = items.len().saturating_sub(kept.len());
    let estimated_tokens = estimate_conversation_tokens(&kept);
    TrimResult { items: kept, estimated_tokens, dropped_items: dropped }
}

#[cfg(test)]
mod tests {
    use super::trim_conversation_preserving_pairs;
    use crate::projection::estimator::estimate_conversation_tokens;
    use crate::provider::{
        AssistantToolCallInput, ConversationItem, ToolExecutionResult,
    };
    use serde_json::json;

    fn user(content: &str) -> ConversationItem {
        ConversationItem::UserMessage { content: content.to_owned() }
    }
    fn assistant(content: &str) -> ConversationItem {
        ConversationItem::AssistantMessage { content: content.to_owned() }
    }
    fn call(call_id: &str) -> ConversationItem {
        ConversationItem::AssistantToolCall {
            call_id: call_id.to_owned(),
            tool_name: "t".to_owned(),
            input: AssistantToolCallInput::Present(json!({})),
        }
    }
    fn result(call_id: &str) -> ConversationItem {
        ConversationItem::ToolResult {
            call_id: call_id.to_owned(),
            tool_name: "t".to_owned(),
            result: ToolExecutionResult::Success {
                output: json!({}),
                summary: format!("r{}", &call_id[1..]),
            },
        }
    }

    #[test]
    fn concrete_fixture_from_spec() {
        let items = vec![
            user("u1"),
            assistant("a1"),
            call("c1"),
            result("c1"),
            assistant("a2"),
            call("c2"),
            result("c2"),
            user("u2"),
        ];
        // Large budget: everything fits.
        let full = trim_conversation_preserving_pairs(&items, 1000);
        assert_eq!(full.dropped_items, 0);
        assert_eq!(full.items.len(), 8);
        // Tight budget: only the active turn (u2) fits.
        let tight = trim_conversation_preserving_pairs(&items, 1);
        assert_eq!(tight.items, vec![user("u2")]);
        assert_eq!(tight.dropped_items, 7);
    }

    #[test]
    fn keeps_current_then_newest_earlier_turns_chronologically() {
        let items = vec![
            user("u1"),
            assistant("a1"),
            call("c1"),
            result("c1"),
            user("u2"),
            assistant("a2"),
            call("c2"),
            result("c2"),
            user("u3"),
            assistant("a3"),
        ];
        let active = &items[8..];
        let newest = &items[4..8];
        let max = estimate_conversation_tokens(active)
            + estimate_conversation_tokens(newest);
        let out = trim_conversation_preserving_pairs(&items, max);
        let expected = [newest, active].concat();
        assert_eq!(out.items, expected);
        assert_eq!(out.dropped_items, 4);
        assert_eq!(out.estimated_tokens, max);
    }

    #[test]
    fn active_turn_too_large_is_left_for_the_hard_limit() {
        let items =
            vec![user("u1"), assistant("a1"), user("u2"), assistant("a2")];
        let active_tokens = estimate_conversation_tokens(&items[2..]);
        let out =
            trim_conversation_preserving_pairs(&items, active_tokens - 1);
        assert_eq!(out.items, items);
        assert_eq!(out.dropped_items, 0);
    }

    #[test]
    fn invalid_transcript_is_not_reduced() {
        // Orphan result - invalid.
        let items = vec![result("c1")];
        let out = trim_conversation_preserving_pairs(&items, 1);
        assert_eq!(out.dropped_items, 0);
        assert_eq!(out.items.len(), 1);
    }

    #[test]
    fn already_fits_returns_copy() {
        let items = vec![user("hello")];
        let out = trim_conversation_preserving_pairs(&items, 1000);
        assert_eq!(out.dropped_items, 0);
        assert_eq!(out.items, items);
    }

    #[test]
    fn no_user_message_is_left_unchanged() {
        let items = vec![assistant("a1"), call("c1"), result("c1")];
        let out = trim_conversation_preserving_pairs(&items, 1);
        assert_eq!(out.items, items);
        assert_eq!(out.dropped_items, 0);
    }
}
