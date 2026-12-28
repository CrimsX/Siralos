//! TUI shell — pure render model over the live interactive session (T1).
//!
//! The terminal sanitizer stays the single output boundary: every line entering
//! the transcript via [`TuiSink`] is already sanitized by the session (the same
//! `sanitize` code path the stdio frontend uses). The TUI adds no unsanitized
//! content of its own. The input queue stays the single interactive-read owner
//! and the command catalog the vocabulary source; approvals stay host-gated.
//!
//! T3 adds the context pane: for opted-in sessions the decision 100 audit
//! (counters + tick ring) and host-observed tool activity render as a live
//! right-hand pane, single-sourced from the same `ContextMetrics` the
//! `/context` audit segment uses. When the subsystem is off, rendering is
//! byte-identical to T2's (no pane, no placeholder).
//!
//! No threads are used anywhere in the session path: the event loop uses
//! `crossterm::event::poll` with a bounded timeout, blocking provider rounds
//! freeze the redraw (documented T1 limitation). A live spinner would require
//! a UI event-pump thread (recorded as open architecture question, decision 119).

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget};

// Submodules hold the implementation; this module root keeps the
// public surface at `crate::tui::*` through explicit
// re-exports below.
mod approval;
mod context_pane;
mod input;
mod limits;
mod render;
mod safety;
mod state;
mod status;
mod terminal;
mod text;

pub use approval::APPROVAL_MODAL_MIN_WIDTH;
pub use approval::APPROVAL_RESIZE_HINT;
pub use approval::ApprovalDecision;
pub use approval::ApprovalModal;
pub use approval::approval_fits;
pub use approval::evaluate_approval_char;
pub use approval::evaluate_approval_input;
pub use approval::handle_modal_key;
pub use approval::modal_key_decision;
pub use context_pane::CONTEXT_PANE_WIDTH;
pub use context_pane::ContextPaneData;
pub use context_pane::PaneControl;
pub use context_pane::build_context_pane;
pub use context_pane::context_pane_lines;
pub use input::accept_submitted_input;
pub use input::apply_turn_key;
pub use input::handle_key;
pub use limits::APPROVAL_TRUNCATION_MARKER;
pub use limits::MAX_APPROVAL_LINES;
pub use limits::MAX_INPUT_BYTES;
pub use limits::MAX_STREAM_BYTES;
pub use limits::MAX_TRANSCRIPT_LINE_BYTES;
pub use limits::MAX_TRANSCRIPT_LINES;
pub use limits::REASONING_BYTES;
pub use limits::REASONING_ROWS;
pub use limits::REDRAW_INTERVAL;
pub use limits::RedrawThrottle;
pub use limits::SIRALOS_BANNER;
pub use limits::SIRALOS_GREETING;
pub use limits::THINKING_TAIL_CHARS;
pub use limits::TUI_DRAIN_POLL;
pub use limits::TUI_IDLE_POLL;
#[cfg(test)]
use render::FrameRows;
pub use render::draw;
pub use render::draw_with_pane;
pub use render::render_to_buffer;
pub use render::render_to_buffer_with_pane;
pub use render::style_for_transcript_line;
#[cfg(test)]
use render::visible_transcript_rows;
use safety::safe_approval_message;
use safety::safe_display_label;
use safety::safe_provider_message_for_credential;
pub use state::PendingApproval;
pub use state::TranscriptEntry;
pub use state::TuiState;
pub use state::push_banner_and_greeting;
pub use state::{command_catalog, command_catalog_for};
pub use status::ContextUse;
pub use status::SessionMetrics;
pub use status::WORKING_PULSE;
pub use status::compose_bottom_row;
pub use status::context_percent;
pub use status::is_working_status;
pub use status::local_timestamp_from_millis_with_offset;
pub use status::local_timestamp_now;
pub use status::utc_timestamp_from_millis;
pub use status::utc_timestamp_now;
pub use status::working_line;
pub use terminal::TerminalGuard;
pub use terminal::TuiSink;
pub use terminal::stdout_is_tty;
use text::display_width;
pub(crate) use text::truncate_to_width;
pub use text::wrap_line_to_width;

#[cfg(test)]
mod tests;
