//! Fixed presentation limits, redraw timing, and the static host copy
//! (banner, greeting, mouse-capture messages) the TUI shows.

use std::time::Instant;

use super::Duration;

/// Zero-timeout drain poll — only already-queued events, NEVER waits (P1).
pub const TUI_DRAIN_POLL: Duration = Duration::ZERO;

/// Bounded idle poll for status/pane redraw when idle (P1 — raised 15ms → 50ms).
pub const TUI_IDLE_POLL: Duration = Duration::from_millis(50);

/// How often the idle loop restages the panels snapshot that feeds
/// the status strip (ADR 0039 amendment 2026-10-20). One offline
/// `PanelsReport` per period; skipped entirely while a turn runs.
pub const STATUS_STRIP_REFRESH: Duration = Duration::from_secs(60);

/// Staleness grace before the strip shows its marker: staged
/// content younger than this is assumed fresh (one refresh period
/// plus margin); older content earns an honest "staged Nm ago"
/// marker instead of pretending liveness.
pub const STATUS_STRIP_STALE: Duration = Duration::from_secs(75);

/// Maximum number of transcript lines retained (bounded ring).
pub const MAX_TRANSCRIPT_LINES: usize = 1000;
/// Maximum bytes retained in one transcript line (the ring is also bounded).
pub const MAX_TRANSCRIPT_LINE_BYTES: usize = 64 * 1024;

/// Maximum number of lines shown in the approval modal (bounded).
pub const MAX_APPROVAL_LINES: usize = 30;

/// Marker appended when the approval request is truncated to the bound.
pub const APPROVAL_TRUNCATION_MARKER: &str = "... (truncated)";

/// Transcript rows per mouse-wheel notch (option b): a small step reusing
/// the existing `scroll_offset` clamp/max logic — not a second mechanism.
/// PageUp/PageDown keep their 10-row step; the wheel is the fine control.
pub const MOUSE_WHEEL_STEP: u16 = 3;

/// Minimum gap between automatic redraws (about 60 frames a second).
///
/// Streamed text is applied to the transcript immediately; this interval
/// only bounds how often the frame is repainted. One shared
/// [`RedrawThrottle`] gives leading and trailing semantics: the first
/// request after a quiet period paints at once, bursts inside the window
/// collapse to the latest state, and the last state is painted when the
/// window closes.
pub const REDRAW_INTERVAL: Duration = Duration::from_millis(16);

/// A leading-plus-trailing automatic redraw clock.
///
/// The live loop shares ONE instance between the sink hook, the reasoning
/// hook and its own ticks. [`request`](Self::request) answers whether an
/// automatic frame is due at `now`: the first call after a quiet period is
/// granted immediately (leading), calls inside [`REDRAW_INTERVAL`] are
/// coalesced, and the first call at or after the window is granted again
/// (trailing) so the latest state is always painted.
#[derive(Debug, Clone, Default)]
pub struct RedrawThrottle {
    last_draw: Option<Instant>,
    pending: bool,
}

impl RedrawThrottle {
    /// A throttle that has not drawn yet: its first request is granted.
    #[must_use]
    pub const fn new() -> Self {
        Self { last_draw: None, pending: false }
    }

    /// Ask for an automatic frame at `now`; `true` means paint it now.
    pub fn request(&mut self, now: Instant) -> bool {
        if self.last_draw.is_some_and(|last| {
            now.saturating_duration_since(last) < REDRAW_INTERVAL
        }) {
            self.pending = true;
            return false;
        }
        self.last_draw = Some(now);
        self.pending = false;
        true
    }

    /// Record a frame painted outside the request path (the initial frame,
    /// a handled key's echo, an explicit command redraw), so the next
    /// automatic frame still waits out [`REDRAW_INTERVAL`].
    pub fn mark_drawn(&mut self, now: Instant) {
        self.last_draw = Some(now);
        self.pending = false;
    }

    /// Whether a request was coalesced and has not been painted yet.
    #[must_use]
    pub const fn pending(&self) -> bool {
        self.pending
    }
}

/// How much streamed thinking the TUI keeps (the tail), so a long reasoning
/// trace cannot grow the state without bound.
pub const REASONING_BYTES: usize = 8192;

/// How many thinking rows the expanded block shows (the tail).
pub const REASONING_ROWS: usize = 8;

/// How much of the newest thinking line the COLLAPSED row previews.
pub const THINKING_TAIL_CHARS: usize = 60;
/// Maximum bytes accepted in the main prompt or provider-add form input.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
/// Maximum streamed answer bytes accepted from one sink write, and the
/// bound of the current incomplete line (`stream_tail`).
pub const MAX_STREAM_BYTES: usize = 1024 * 1024;
/// Toggle result line when mouse capture turns on: states the result and
/// the copy trade (capture steals click-drag selection) with the way back.
pub const MOUSE_CAPTURE_ON_MESSAGE: &str = "mouse capture on - the wheel scrolls the transcript directly; /mouse again hands the mouse back to the terminal";

/// Toggle result line when mouse capture turns off: states the result and
/// the way back to wheel scrolling.
pub const MOUSE_CAPTURE_OFF_MESSAGE: &str = "mouse capture off - the terminal selects text and pastes; the wheel scrolls via arrow keys; /mouse captures the mouse";

/// Honest stdio answer for `/mouse`: the stdio frontend has no TTY mouse,
/// so it reports that instead of pretending to toggle anything.
pub const MOUSE_STDIO_MESSAGE: &str = "mouse capture unavailable - the stdio frontend has no TTY mouse; use the TUI for wheel scrolling";

/// Map a capture state to its toggle result line (pure, headlessly tested).
#[must_use]
pub fn mouse_capture_message(enabled: bool) -> &'static str {
    if enabled { MOUSE_CAPTURE_ON_MESSAGE } else { MOUSE_CAPTURE_OFF_MESSAGE }
}

/// ASCII banner for Siralos — hand-drawn static block, bounded width <= 80 cols (H2).
/// TUI-only: pushed into the transcript at session start via `push_line` (stdio unchanged).
pub const SIRALOS_BANNER: &[&str] = &[
    "  ___ ___ ___  _   _    ___  ___",
    " / __|_ _| _ \\/ \\ | |  / _ \\/ __|",
    " \\__ \\| ||   / _ \\| |_| (_) \\__ \\",
    " |___/___|_|_/_/ \\_\\___\\___/|___/",
];

/// Greeting line shown below the banner at TUI session start (H2).
pub const SIRALOS_GREETING: &str =
    "Welcome to Siralos. Type / to browse commands, or just start typing.";
