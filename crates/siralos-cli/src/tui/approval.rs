//! Approval decisions and modal handling for TUI prompts.

use super::PendingApproval;
use super::{
    APPROVAL_TRUNCATION_MARKER, MAX_APPROVAL_LINES, TuiState,
    safe_approval_message, wrap_line_to_width,
};
use siralos_core::tool::MAX_APPROVAL_FEEDBACK_BYTES;

/// Approval routing decision — host-gated, same gate the stdio path uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// `y` — approve.
    Approve,
    /// `n` or `Esc` — deny.
    Deny,
}

/// Bounded approval modal over the transcript pane (T2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalModal {
    /// Sanitized request lines (already bounded to [`MAX_APPROVAL_LINES`]).
    pub lines: Vec<String>,
    /// Focused choice (0 approve / 1 deny) — kept for completeness; keys
    /// `y`/`n`/`Esc` decide directly, `r` starts a denial note, and
    /// `selected` mirrors the last highlight.
    pub selected: bool,
    /// Denial note currently being typed (tool approvals only).
    pub feedback: String,
    /// Whether the modal is capturing a denial note.
    pub feedback_active: bool,
}

impl ApprovalModal {
    /// Build a modal from already-sanitized lines, bounding to
    /// [`MAX_APPROVAL_LINES`] with a truncation marker when needed.
    pub fn new(mut lines: Vec<String>) -> Self {
        let truncated = lines.len() > MAX_APPROVAL_LINES;
        if truncated {
            lines.truncate(MAX_APPROVAL_LINES);
            lines.push(APPROVAL_TRUNCATION_MARKER.to_owned());
        }
        Self {
            lines,
            selected: false,
            feedback: String::new(),
            feedback_active: false,
        }
    }

    /// The modal title for the current input mode.
    #[must_use]
    pub fn title(&self) -> &'static str {
        if self.feedback_active {
            " Deny with note (Enter/Esc) "
        } else {
            " Approval required (y/n/r, Esc deny) "
        }
    }

    /// The bounded request lines plus the denial-note input while active.
    #[must_use]
    pub fn visible_lines(&self) -> Vec<String> {
        let mut lines = self.lines.clone();
        if self.feedback_active {
            lines.push(format!("Deny note: {}", self.feedback));
        }
        lines
    }
}

/// Hint shown when the approval decision cannot be fully painted.
pub const APPROVAL_RESIZE_HINT: &str =
    "Resize to show the complete decision; y is disabled; Esc denies.";

/// Narrowest approval frame that still shows the modal title without
/// clipping it. The content may widen the frame further; a frame this wide
/// or wider is preferred so a complete one-time decision is readable on the
/// smallest supported terminal.
pub const APPROVAL_MODAL_MIN_WIDTH: u16 = 40;

/// Whether every projected decision line fits the modal's inner area. The
/// renderer uses this same predicate, so the key gate and painting agree.
#[must_use]
pub fn approval_fits(modal: &ApprovalModal, width: u16, height: u16) -> bool {
    let width = usize::from(width);
    let rows: usize = modal
        .visible_lines()
        .into_iter()
        .map(|line| {
            wrap_line_to_width(&safe_approval_message(&line), width).len()
        })
        .sum();
    rows <= usize::from(height)
}

/// Pure predicate shared by all frontends: decides approval from the same
/// host-gated input the stdio path would read. `y` (case-insensitive,
/// trimmed) approves; any other input (including `n` and `Esc`) denies.
/// This function is the SINGLE approval-read helper both loops call (T2
/// consolidation — no parallel logic).
pub fn evaluate_approval_input(input: &str) -> ApprovalDecision {
    if input.trim().eq_ignore_ascii_case("y") {
        ApprovalDecision::Approve
    } else {
        ApprovalDecision::Deny
    }
}

/// Map a typed character (`y`/`n`) to the shared gate without an
/// intermediate parallel code path — used by the TUI modal key handler.
pub fn evaluate_approval_char(ch: char) -> ApprovalDecision {
    evaluate_approval_input(&ch.to_string())
}

/// Returns whether a key should be treated as approval input while a modal is
/// pending. `y` approves, `n` and `Esc` deny; all other keys are ignored.
pub fn modal_key_decision(
    key: crossterm::event::KeyEvent,
) -> Option<ApprovalDecision> {
    if key.kind != crossterm::event::KeyEventKind::Press {
        return None;
    }
    match key.code {
        crossterm::event::KeyCode::Char('y')
        | crossterm::event::KeyCode::Char('Y') => {
            Some(evaluate_approval_char('y'))
        }
        crossterm::event::KeyCode::Char('n')
        | crossterm::event::KeyCode::Char('N') => {
            Some(evaluate_approval_char('n'))
        }
        crossterm::event::KeyCode::Esc => Some(ApprovalDecision::Deny),
        _ => None,
    }
}

/// Handle a key while a modal is pending. Normal mode returns
/// `Some(decision)` for `y`/`n`/`Esc`; a tool approval's `r` starts a
/// denial-note capture, where Enter returns a denial with the stored note and
/// Esc cancels the note. `None` means no decision yet.
pub fn handle_modal_key(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
) -> Option<ApprovalDecision> {
    state.pending_approval.as_ref()?.modal()?;
    let is_tool = matches!(
        state.pending_approval.as_ref(),
        Some(PendingApproval::ToolApproval { .. })
    );
    let fits = state.approval_fits.get();
    let modal = state.pending_approval.as_mut()?.modal_mut()?;
    let is_press = key.kind == crossterm::event::KeyEventKind::Press;
    let is_modified = key.modifiers.intersects(
        crossterm::event::KeyModifiers::CONTROL
            | crossterm::event::KeyModifiers::ALT,
    );
    if modal.feedback_active {
        if !is_press {
            return None;
        }
        match key.code {
            crossterm::event::KeyCode::Enter if !is_modified => {
                modal.feedback_active = false;
                Some(ApprovalDecision::Deny)
            }
            crossterm::event::KeyCode::Esc => {
                modal.feedback_active = false;
                modal.feedback.clear();
                None
            }
            crossterm::event::KeyCode::Backspace => {
                modal.feedback.pop();
                None
            }
            crossterm::event::KeyCode::Char(ch)
                if !is_modified && !ch.is_control() =>
            {
                if modal.feedback.len() + ch.len_utf8()
                    <= MAX_APPROVAL_FEEDBACK_BYTES
                {
                    modal.feedback.push(ch);
                }
                None
            }
            _ => None,
        }
    } else {
        if is_press
            && is_tool
            && fits
            && !is_modified
            && matches!(
                key.code,
                crossterm::event::KeyCode::Char('r')
                    | crossterm::event::KeyCode::Char('R')
            )
        {
            modal.feedback_active = true;
            modal.feedback.clear();
            return None;
        }
        modal_key_decision(key)
    }
}
