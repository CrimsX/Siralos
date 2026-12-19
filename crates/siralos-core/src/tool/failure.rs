//! Bounded, Host-owned failure records for the Tool Loop.
//!
//! A failing Tool call loses its typed category one layer above the
//! retained result: the observable `ToolLoopEvent::ToolFailed` carries
//! only the sanitized message. This module keeps the category. The
//! application records one [`FailureRecord`] per failed call, in call
//! order, with the typed status from
//! [`ToolExecutionResult::status_str`], the tool name, the Host-assigned
//! call id, and one bounded single-line detail. Records are retained in
//! a [`FailureLedger`] capped at [`MAX_FAILURE_RECORDS`]; the oldest
//! record is evicted first.
//!
//! A record is evidence, never authority: it grants no capability, no
//! approval, and no retry. The detail is the Host's already-produced
//! failure text; this module only flattens line breaks and bounds the
//! bytes, appending [`FAILURE_TRUNCATION_MARKER`] so a cut detail is never
//! silently shortened. Terminal sanitization stays at the output
//! boundary, where it already lives.

use crate::language::truncate_utf8_bytes;
use crate::provider::ToolExecutionResult;

/// Maximum number of failure records a ledger retains.
pub const MAX_FAILURE_RECORDS: usize = 64;

/// Maximum byte length of one retained failure detail.
pub const MAX_FAILURE_DETAIL_BYTES: usize = 512;

/// Maximum byte length of one retained Tool name.
pub const MAX_FAILURE_TOOL_NAME_BYTES: usize = 64;

/// Appended exactly once when a failure detail is cut to its byte bound.
///
/// The ellipsis plus `[truncated]` mirrors the projection evidence
/// marker, without its leading line break: a failure detail is one line.
pub const FAILURE_TRUNCATION_MARKER: &str = "… [truncated]";

/// The stable status of an invalid retained call.
///
/// An invalid call never reaches a Tool, so no retained result exists to
/// read a status from; this value is the closed vocabulary's class for
/// input the Host rejected before execution.
pub const INVALID_INPUT_STATUS: &str = "invalid_input";

/// The closed vocabulary's generic failure class.
///
/// A Host diagnostic with no retained typed result to read a status from
/// (the approval-audit write path) records this class rather than
/// inventing one it was never given. Tool failures keep their typed
/// status on the application ledger.
pub const OBSERVED_FAILURE_STATUS: &str = "failed";

/// One failure the Tool Round observed, before the application ledger
/// assigns its Host sequence number.
///
/// The round produces observations in call order; the application ledger
/// assigns the sequence and the byte bounds when it records them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureObservation {
    status: &'static str,
    tool_name: String,
    call_id: String,
    detail: String,
}

impl FailureObservation {
    /// The observation for one retained result.
    ///
    /// `None` for `success` and `cancelled`: success is not a failure,
    /// and a cancelled call is reported through its own event, never as a
    /// failure. Every other typed status is preserved exactly.
    pub fn from_result(
        call_id: &str,
        tool_name: &str,
        result: &ToolExecutionResult,
    ) -> Option<Self> {
        match result {
            ToolExecutionResult::Success { .. }
            | ToolExecutionResult::Cancelled { .. } => None,
            failure => Some(Self {
                status: failure.status_str(),
                tool_name: tool_name.to_owned(),
                call_id: call_id.to_owned(),
                detail: failure.message().to_owned(),
            }),
        }
    }

    /// The observation for one Host diagnostic tied to a call.
    ///
    /// Used by the approval audit path when a record cannot be
    /// persisted: the call's own result is unchanged, and the failure
    /// is reported through this bounded ledger with the generic
    /// observed-failure class.
    pub(crate) fn host_diagnostic(
        call_id: &str,
        tool_name: &str,
        detail: &str,
    ) -> Self {
        Self {
            status: OBSERVED_FAILURE_STATUS,
            tool_name: tool_name.to_owned(),
            call_id: call_id.to_owned(),
            detail: detail.to_owned(),
        }
    }

    /// The observation for one invalid retained call.
    pub fn invalid_input(
        call_id: &str,
        tool_name: &str,
        message: &str,
    ) -> Self {
        Self {
            status: INVALID_INPUT_STATUS,
            tool_name: tool_name.to_owned(),
            call_id: call_id.to_owned(),
            detail: message.to_owned(),
        }
    }

    /// The typed status of the observed failure.
    pub fn status(&self) -> &'static str {
        self.status
    }

    /// Name of the requested tool.
    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    /// Correlation id of the call.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// The failure detail as the caller produced it.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// One bounded, Host-owned failure record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureRecord {
    sequence: u64,
    status: &'static str,
    tool_name: String,
    call_id: String,
    detail: String,
}

impl FailureRecord {
    /// The Host-assigned sequence number (1 for the first record).
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The typed status from `ToolExecutionResult::status_str`, or
    /// [`INVALID_INPUT_STATUS`] for an invalid call.
    pub fn status(&self) -> &'static str {
        self.status
    }

    /// Name of the requested tool, bounded to
    /// [`MAX_FAILURE_TOOL_NAME_BYTES`].
    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    /// Correlation id of the call.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// The single-line detail, bounded to [`MAX_FAILURE_DETAIL_BYTES`].
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// The bounded, ordered failure ledger.
///
/// Records are ordered by their Host sequence number, oldest first. When
/// more than [`MAX_FAILURE_RECORDS`] are recorded, the oldest is evicted
/// before the newest is appended; eviction never renumbers the survivors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailureLedger {
    next_sequence: u64,
    records: Vec<FailureRecord>,
}

impl FailureLedger {
    /// An empty ledger; its first record is assigned sequence 1.
    pub fn new() -> Self {
        Self::default()
    }

    /// The retained records, oldest first.
    pub fn records(&self) -> &[FailureRecord] {
        &self.records
    }

    /// Append one failure and return its retained record.
    ///
    /// The bounds are applied here, once: the tool name to
    /// [`MAX_FAILURE_TOOL_NAME_BYTES`], and the detail to one line and
    /// [`MAX_FAILURE_DETAIL_BYTES`], cut with exactly one
    /// [`FAILURE_TRUNCATION_MARKER`] when it does not fit.
    pub fn record(
        &mut self,
        status: &'static str,
        call_id: &str,
        tool_name: &str,
        detail: &str,
    ) -> &FailureRecord {
        self.next_sequence = self.next_sequence.saturating_add(1);
        let record = FailureRecord {
            sequence: self.next_sequence,
            status,
            tool_name: truncate_utf8_bytes(
                tool_name,
                MAX_FAILURE_TOOL_NAME_BYTES,
            ),
            call_id: call_id.to_owned(),
            detail: bounded_detail(detail),
        };
        if self.records.len() >= MAX_FAILURE_RECORDS {
            self.records.remove(0);
        }
        self.records.push(record);
        self.records.last().expect("the ledger just appended one record")
    }

    /// Clear all retained failure records.
    ///
    /// The next-sequence counter keeps advancing, so a sequence number is
    /// never reused for a different record and a frontend watermark cannot
    /// mistake a later record for one it already received.
    pub fn clear(&mut self) {
        self.records.clear();
    }
}

/// Flatten every line break and tab to one space, then trim.
///
/// Covers the Unicode line-break characters (LF, VT, FF, CR, NEL, LS,
/// PS) so a retained detail is one line on every consumer, not just on
/// the ones whose sanitizer happens to neutralise C0 controls.
fn single_line(text: &str) -> String {
    let flattened: String = text
        .chars()
        .map(|character| match character {
            '\n' | '\u{0b}' | '\u{0c}' | '\r' | '\t' | '\u{85}'
            | '\u{2028}' | '\u{2029}' => ' ',
            other => other,
        })
        .collect();
    flattened.trim().to_owned()
}

/// One detail line, bounded with one explicit truncation marker.
fn bounded_detail(detail: &str) -> String {
    let line = single_line(detail);
    if line.len() <= MAX_FAILURE_DETAIL_BYTES {
        return line;
    }
    let budget = MAX_FAILURE_DETAIL_BYTES
        .saturating_sub(FAILURE_TRUNCATION_MARKER.len());
    let mut bounded = truncate_utf8_bytes(&line, budget);
    bounded.push_str(FAILURE_TRUNCATION_MARKER);
    bounded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded_detail(detail: &str) -> String {
        let mut ledger = FailureLedger::new();
        ledger.record("failed", "c1", "read", detail).detail().to_owned()
    }

    #[test]
    fn detail_is_one_line_and_trimmed() {
        assert_eq!(recorded_detail("a\nb\tc\r\nd"), "a b c  d");
        assert_eq!(recorded_detail("  padded  "), "padded");
        assert_eq!(
            recorded_detail("a\u{0b}b\u{0c}c\u{2028}d\u{2029}e\u{85}f"),
            "a b c d e f"
        );
    }

    #[test]
    fn long_detail_is_cut_once_with_one_marker() {
        let detail = "é".repeat(400);
        let bounded = recorded_detail(&detail);
        assert!(bounded.len() <= MAX_FAILURE_DETAIL_BYTES);
        assert_eq!(bounded.matches(FAILURE_TRUNCATION_MARKER).count(), 1);
        let content = bounded
            .strip_suffix(FAILURE_TRUNCATION_MARKER)
            .expect("the cut detail carries the marker");
        let budget =
            MAX_FAILURE_DETAIL_BYTES - FAILURE_TRUNCATION_MARKER.len();
        assert_eq!(content.chars().count(), budget / 2);
        assert!(content.len() + 2 > budget, "one more code point fits");
        assert!(detail.starts_with(content));
        // Re-recording the already bounded detail never cuts twice.
        let again = recorded_detail(&bounded);
        assert_eq!(again, bounded);
        assert_eq!(again.matches(FAILURE_TRUNCATION_MARKER).count(), 1);
    }

    #[test]
    fn a_detail_cut_never_splits_a_code_point() {
        // The astral character starts at byte 496 and would end at byte
        // 500; the marker budget is 497 bytes, so a cut there would fall
        // inside it. It must be dropped whole, never encoded as a broken
        // prefix.
        let prefix =
            MAX_FAILURE_DETAIL_BYTES - FAILURE_TRUNCATION_MARKER.len() - 1;
        let detail =
            format!("{}\u{1f600}{}", "a".repeat(prefix), "b".repeat(16));
        assert!(detail.len() > MAX_FAILURE_DETAIL_BYTES);
        let bounded = recorded_detail(&detail);
        let content = bounded
            .strip_suffix(FAILURE_TRUNCATION_MARKER)
            .expect("the cut detail carries the marker");
        assert_eq!(content, "a".repeat(prefix));
        assert!(bounded.len() <= MAX_FAILURE_DETAIL_BYTES);
    }

    #[test]
    fn a_detail_at_the_bound_is_not_marked() {
        let detail = "a".repeat(MAX_FAILURE_DETAIL_BYTES);
        let bounded = recorded_detail(&detail);
        assert_eq!(bounded, detail);
        assert!(!bounded.contains(FAILURE_TRUNCATION_MARKER));
    }

    #[test]
    fn tool_name_is_bounded_without_splitting_a_code_point() {
        let mut ledger = FailureLedger::new();
        let long = "t".repeat(100);
        let record = ledger.record("failed", "c1", &long, "detail");
        assert_eq!(record.tool_name().len(), MAX_FAILURE_TOOL_NAME_BYTES);
        let mut ledger = FailureLedger::new();
        let astral = format!("{}\u{1f600}", "n".repeat(63));
        let record = ledger.record("failed", "c1", &astral, "detail");
        assert!(record.tool_name().len() <= MAX_FAILURE_TOOL_NAME_BYTES);
        assert!(astral.starts_with(record.tool_name()));
    }

    #[test]
    fn the_ledger_keeps_the_newest_sixty_four_records_in_sequence_order() {
        let mut ledger = FailureLedger::new();
        for index in 0..65 {
            ledger.record(
                "failed",
                &format!("c{index}"),
                "read",
                &format!("detail {index}"),
            );
        }
        let records = ledger.records();
        assert_eq!(records.len(), MAX_FAILURE_RECORDS);
        assert_eq!(records[0].sequence(), 2);
        assert_eq!(records[0].call_id(), "c1");
        assert_eq!(records[63].sequence(), 65);
        assert_eq!(records[63].call_id(), "c64");
        for pair in records.windows(2) {
            assert!(pair[0].sequence() < pair[1].sequence());
        }
    }

    #[test]
    fn observations_preserve_every_typed_failure_status() {
        let cases = [
            (
                ToolExecutionResult::InvalidInput { message: "m".to_owned() },
                "invalid_input",
            ),
            (
                ToolExecutionResult::Denied { message: "m".to_owned() },
                "denied",
            ),
            (
                ToolExecutionResult::Conflict { message: "m".to_owned() },
                "conflict",
            ),
            (
                ToolExecutionResult::Failed { message: "m".to_owned() },
                "failed",
            ),
            (
                ToolExecutionResult::TimedOut { message: "m".to_owned() },
                "timed_out",
            ),
            (
                ToolExecutionResult::OutputLimit { message: "m".to_owned() },
                "output_limit",
            ),
            (
                ToolExecutionResult::SandboxDenied { message: "m".to_owned() },
                "sandbox_denied",
            ),
            (
                ToolExecutionResult::SandboxUnavailable {
                    message: "m".to_owned(),
                },
                "sandbox_unavailable",
            ),
            (
                ToolExecutionResult::WorkspaceViolation {
                    message: "m".to_owned(),
                },
                "workspace_violation",
            ),
            (
                ToolExecutionResult::Unavailable { message: "m".to_owned() },
                "unavailable",
            ),
        ];
        for (result, expected) in cases {
            let observation =
                FailureObservation::from_result("c1", "read", &result)
                    .expect("a non-success result is a failure observation");
            assert_eq!(observation.status(), expected);
            assert_eq!(observation.tool_name(), "read");
            assert_eq!(observation.call_id(), "c1");
            assert_eq!(observation.detail(), "m");
        }
        assert!(
            FailureObservation::from_result(
                "c1",
                "read",
                &ToolExecutionResult::Success {
                    output: serde_json::json!({}),
                    summary: "ok".to_owned(),
                },
            )
            .is_none()
        );
        assert!(
            FailureObservation::from_result(
                "c1",
                "read",
                &ToolExecutionResult::Cancelled {
                    message: "cancelled".to_owned(),
                },
            )
            .is_none()
        );
    }
}
