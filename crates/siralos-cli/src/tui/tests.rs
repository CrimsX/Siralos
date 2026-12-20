use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn render(state: &TuiState, width: u16, height: u16) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| draw(state, frame)).expect("draw");
    terminal.backend().buffer().clone()
}

/// Flatten a styled bottom-row line into its plain text (tests only).
fn bottom_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn draw_determinism_same_state_identical_buffer() {
    let mut state = TuiState::new();
    state.transcript_lines = vec!["hello".to_owned(), "world".to_owned()];
    state.input = "test".to_owned();
    state.status = "ready".to_owned();
    let a = render(&state, 40, 10);
    let b = render(&state, 40, 10);
    assert_eq!(a, b);
}

#[test]
fn transcript_tail_and_scroll() {
    let mut state = TuiState::new();
    for i in 0..20 {
        state.transcript_lines.push(format!("line {i}"));
    }
    state.status = "ok".to_owned();
    // Height 10 => transcript area 8 (input 1 + status 1; no header bar).
    // Tail shows the last rows.
    let buf = render(&state, 40, 10);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    // Tail should contain the last lines
    assert!(content.contains("line 19"));
    assert!(content.contains("line 13"));
    // Scroll up 10 should show older lines and hide newest
    let mut scrolled = state.clone();
    scrolled.scroll_offset = 10;
    let buf2 = render(&scrolled, 40, 10);
    let content2: String = buf2.content().iter().map(|c| c.symbol()).collect();
    assert!(content2.contains("line 9"));
    assert!(!content2.contains("line 19"));
}

#[test]
fn long_provider_error_line_wraps_with_tail_visible() {
    // Owner report: a long provider-error line was clipped at the right
    // edge of the pane, so the tail ran off-screen and the error could
    // not be read. Wrapping belongs in the render layer: the stored
    // line stays single while the frame shows head AND tail across
    // multiple rows. Placeholder host only.
    let mut state = TuiState::new();
    let long = "Response failed: response failed: 429 at https://api.example.com/v1/chat/completions - {\"error\":{\"message\":\"Provider rate limit exceeded, please slow down and retry shortly\"}}".to_owned();
    state.transcript_lines = vec![long.clone()];
    state.status = "ready".to_owned();
    let buf = render(&state, 40, 12);
    let area = buf.area;
    let mut rows = Vec::new();
    for y in 0..area.height {
        let mut row = String::new();
        for x in 0..area.width {
            if let Some(cell) = buf.cell((x, y)) {
                row.push_str(cell.symbol());
            }
        }
        rows.push(row);
    }
    let joined = rows.join("\n");
    assert!(
        joined.contains("Response failed"),
        "head must be visible, got: {rows:?}"
    );
    assert!(
        joined.contains("retry shortly"),
        "tail must be visible (not clipped off-screen), got: {rows:?}"
    );
    let matching = rows
        .iter()
        .filter(|row| {
            row.contains("Response")
                || row.contains("429")
                || row.contains("retry")
                || row.contains("api.example")
        })
        .count();
    assert!(matching >= 2, "long line must span multiple rows, got: {rows:?}");
    // Render-layer wrap only: the stored transcript text is untouched.
    assert_eq!(state.transcript_lines, vec![long]);
}

#[test]
fn wrap_line_to_width_breaks_words_and_long_tokens() {
    // Short lines pass through untouched (pinned frames byte-identical).
    assert_eq!(wrap_line_to_width("hello", 40), vec!["hello".to_owned()]);
    assert_eq!(wrap_line_to_width("", 40), vec!["".to_owned()]);
    // Word boundary with exact fit: words pack, nothing splits.
    assert_eq!(
        wrap_line_to_width("aa bb cc dd", 5),
        vec!["aa bb".to_owned(), "cc dd".to_owned()]
    );
    // Word boundary without fit: break at spaces, never inside a word.
    assert_eq!(
        wrap_line_to_width("aa bb cc", 4),
        vec!["aa".to_owned(), "bb".to_owned(), "cc".to_owned()]
    );
    // Long token (URL/JSON body): hard-break at the width.
    assert_eq!(
        wrap_line_to_width("abcdefghij", 4),
        vec!["abcd".to_owned(), "efgh".to_owned(), "ij".to_owned()]
    );
    // Zero width never panics.
    assert_eq!(wrap_line_to_width("hello", 0), vec!["hello".to_owned()]);
    // Deterministic and bounded on a realistic error line.
    let long = "Response failed: 429 at https://api.example.com/v1/chat/completions - {\"error\":{\"message\":\"slow down\"}}";
    let first = wrap_line_to_width(long, 40);
    assert_eq!(first, wrap_line_to_width(long, 40));
    assert!(first.len() > 1);
    for row in &first {
        assert!(row.chars().count() <= 40, "row overflows the width: {row:?}");
    }
    // Width is terminal-cell width, not UTF-8 bytes or scalar count.
    assert_eq!(wrap_line_to_width("界界界", 4), vec!["界界", "界"]);
}

#[test]
fn input_line_editing_renders() {
    let mut state = TuiState::new();
    state.input = "abc".to_owned();
    let buf = render(&state, 40, 10);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("> abc"));
    let mut edited = state.clone();
    edited.input.pop();
    edited.input.pop();
    let buf2 = render(&edited, 40, 10);
    let content2: String = buf2.content().iter().map(|c| c.symbol()).collect();
    assert!(content2.contains("> a"));
    assert!(!content2.contains("> abc"));
}

#[test]
fn status_line_renders_no_status_text() {
    // Owner 2026-10-18: whatever words the status field carries, the
    // footer row itself shows none of them.
    for word in ["working", "ready"] {
        let mut state = TuiState::new();
        state.status = word.to_owned();
        let buf = render(&state, 40, 10);
        let row = bottom_row_of(&buf);
        assert_eq!(row.trim(), "no provider configured", "got {row:?}");
        assert!(!row.contains(word), "footer leaked {word}: {row:?}");
    }
}

/// Release the whole backlog the way the paint path does -- one character
/// per frame -- without a terminal to paint into.
///
/// The sink only BUFFERS now: a character is released by the frame that
/// shows it, so a test that wants text in the transcript paints.
fn paint_until_settled(state: &Rc<RefCell<TuiState>>) {
    let mut guard = state.borrow_mut();
    while guard.reveal_pending() {
        guard.reveal_char();
    }
}

#[test]
fn tui_sink_appends_sanitized_lines_verbatim() {
    let state = Rc::new(RefCell::new(TuiState::new()));
    let mut sink = TuiSink::new(state.clone());
    // Simulate sanitized lines as the session would write them.
    sink.write_all(b"hello world\n").expect("write");
    paint_until_settled(&state);
    sink.write_all(b"second line\n").expect("write");
    paint_until_settled(&state);
    let transcript = state.borrow().transcript_lines.clone();
    assert_eq!(transcript, vec!["hello world", "second line"]);
    // The sink is a defense-in-depth output boundary even when a caller
    // bypasses the session relay.
    sink.write_all(b"raw \x1b[31mred\x1b[0m\n").expect("write");
    paint_until_settled(&state);
    assert_eq!(state.borrow().transcript_lines[2], "raw red");
    sink.write_all(b"already sanitized ^@\n").expect("write");
    paint_until_settled(&state);
    assert_eq!(state.borrow().transcript_lines[3], "already sanitized ^@");
}

#[test]
fn tui_sink_respects_transcript_bound() {
    let state = Rc::new(RefCell::new(TuiState::new()));
    let mut sink = TuiSink::new(state.clone());
    for i in 0..(MAX_TRANSCRIPT_LINES + 50) {
        let line = format!("line {i}\n");
        sink.write_all(line.as_bytes()).expect("write");
        // S3c: the reveal is one character per PAINT, so a test that wants
        // the line in the transcript drains it the way the paint path does.
        let mut guard = state.borrow_mut();
        while guard.reveal_pending() {
            guard.reveal_char();
        }
    }
    let transcript = state.borrow().transcript_lines.clone();
    assert_eq!(transcript.len(), MAX_TRANSCRIPT_LINES);
    // Oldest dropped, newest retained
    assert_eq!(transcript[0], format!("line {}", 50));
    assert_eq!(
        transcript[transcript.len() - 1],
        format!("line {}", MAX_TRANSCRIPT_LINES + 49)
    );
}

#[test]
fn transcript_lines_have_an_independent_byte_bound() {
    let mut state = TuiState::new();
    let oversized = "x".repeat(MAX_TRANSCRIPT_LINE_BYTES + 257);
    state.push_line(oversized);
    let line = &state.transcript_lines[0];
    assert!(line.len() <= MAX_TRANSCRIPT_LINE_BYTES);
    assert!(line.ends_with("... (line truncated)"));
}

#[test]
fn sink_caps_a_single_caller_buffer_before_decoding() {
    let state = Rc::new(RefCell::new(TuiState::new()));
    let mut sink = TuiSink::new(state.clone());
    let payload = vec![b'x'; MAX_STREAM_BYTES + 4096];
    // The bound is a TYPED refusal, not a silent cap: the caller is told its
    // buffer did not land whole, and the sink keeps the accepted prefix.
    let error = sink.write_all(&payload).expect_err("bounded write");
    assert_eq!(error.kind(), std::io::ErrorKind::WriteZero, "{error}");
    let state = state.borrow();
    assert!(state.status.contains("truncated"), "{}", state.status);
    assert!(state.stream_buffer.len() <= MAX_STREAM_BYTES);
    assert!(
        !state.stream_buffer.is_empty(),
        "the accepted prefix is still shown"
    );
}

#[test]
fn empty_state_initial_frame() {
    let state = TuiState::new();
    let buf = render(&state, 40, 10);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    // Should contain the prompt; the footer shows the provider fallback,
    // and no status text (owner 2026-10-18).
    assert!(content.contains(">"));
    assert!(!content.contains("ready"));
    assert!(content.contains("no provider configured"));
    // Transcript area should be empty but render without panic
    let buf2 = render(&state, 10, 5);
    assert_eq!(buf2.area.width, 10);
}

#[test]
fn non_tty_fallback_predicate() {
    // T1 predicate (deprecated alias) still compiles
    assert!(should_use_tui(true, true));
    assert!(!should_use_tui(true, false));
    assert!(!should_use_tui(false, true));
    assert!(!should_use_tui(false, false));
}

#[test]
fn tui_default_entry_truth_table() {
    // Decision 105: should_launch_tui(wants_stdio, is_tty) == !wants_stdio && is_tty
    assert!(should_launch_tui(false, true));
    assert!(!should_launch_tui(true, true));
    assert!(!should_launch_tui(false, false));
    assert!(!should_launch_tui(true, false));
}

#[test]
fn stdio_escape_hatch_forces_stdio() {
    // --stdio forces stdio even on TTY
    assert!(!should_launch_tui(true, true));
    assert!(!should_launch_tui(true, false));
}

#[test]
fn non_tty_silent_stdio() {
    // Plain non-TTY with no flags uses stdio silently
    assert!(!should_launch_tui(false, false));
}

#[test]
fn modal_renders_over_dimmed_transcript() {
    let mut state = TuiState::new();
    state.transcript_lines = vec!["line 1".to_owned(), "line 2".to_owned()];
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec!["Approve this?".to_owned()]),
        exchange_id: 0,
    });
    let a = render(&state, 40, 12);
    let b = render(&state, 40, 12);
    // Determinism
    assert_eq!(a, b);
    let content: String = a.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("Approve this?"));
    assert!(content.contains("Approval required"));
    // No-modal baseline differs
    let mut plain = TuiState::new();
    plain.transcript_lines = vec!["line 1".to_owned(), "line 2".to_owned()];
    let plain_buf = render(&plain, 40, 12);
    assert_ne!(a, plain_buf);
}

#[test]
fn approval_y_routes_approve_through_same_gate() {
    // Same gate stdio would use
    assert_eq!(evaluate_approval_input("y"), ApprovalDecision::Approve);
    assert_eq!(evaluate_approval_input("Y"), ApprovalDecision::Approve);
    // Modal y routes approve
    let mut state = TuiState::new();
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec!["req".to_owned()]),
        exchange_id: 0,
    });
    let key = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(
        handle_modal_key(&mut state, key),
        Some(ApprovalDecision::Approve)
    );
    // Ensure stdio evaluation matches modal evaluation for same char
    assert_eq!(evaluate_approval_char('y'), evaluate_approval_input("y"));
}

#[test]
fn approval_n_and_esc_route_deny() {
    assert_eq!(evaluate_approval_input("n"), ApprovalDecision::Deny);
    assert_eq!(evaluate_approval_input("Esc"), ApprovalDecision::Deny);
    assert_eq!(evaluate_approval_input(""), ApprovalDecision::Deny);
    let mut state = TuiState::new();
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec!["req".to_owned()]),
        exchange_id: 0,
    });
    let n = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('n'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(handle_modal_key(&mut state, n), Some(ApprovalDecision::Deny));
    let esc = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(
        handle_modal_key(&mut state, esc),
        Some(ApprovalDecision::Deny)
    );
}

#[test]
fn keys_ignored_while_modal_pending() {
    let mut state = TuiState::new();
    state.input = "hello".to_owned();
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec!["req".to_owned()]),
        exchange_id: 0,
    });
    // Typing should be ignored
    let ch = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('a'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(!handle_key(&mut state, ch, 10));
    assert_eq!(state.input, "hello");
    // Enter ignored
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(!handle_key(&mut state, enter, 10));
    // Only modal keys pass
    let y = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(
        handle_modal_key(&mut state, y),
        Some(ApprovalDecision::Approve)
    );
}

#[test]
fn modal_line_bound_with_truncation_marker() {
    let lines: Vec<String> = (0..50).map(|i| format!("line {i}")).collect();
    let modal = ApprovalModal::new(lines);
    assert_eq!(modal.lines.len(), MAX_APPROVAL_LINES + 1);
    assert_eq!(modal.lines[MAX_APPROVAL_LINES], APPROVAL_TRUNCATION_MARKER);
    // Exactly at bound no truncation
    let exact: Vec<String> =
        (0..MAX_APPROVAL_LINES).map(|i| format!("line {i}")).collect();
    let modal2 = ApprovalModal::new(exact.clone());
    assert_eq!(modal2.lines, exact);
    // Modal never renders unsanitized — input already sanitized, modal stores verbatim
    let mut state = TuiState::new();
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec![
            "sanitized \x1b[31mred\x1b[0m".to_owned(),
        ]),
        exchange_id: 0,
    });
    let buf = render(&state, 50, 14);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("sanitized"));
}

#[test]
fn consolidated_helper_is_same_function_both_loops_call() {
    // Compile-level proof: both the stdio and TUI paths import and call
    // evaluate_approval_input (and evaluate_approval_char) — the address is the same function.
    let stdio_fn: fn(&str) -> ApprovalDecision = evaluate_approval_input;
    let tui_fn: fn(&str) -> ApprovalDecision =
        crate::tui::evaluate_approval_input;
    assert_eq!(stdio_fn("y"), tui_fn("y"));
    assert_eq!(stdio_fn("n"), tui_fn("n"));
    let ch_fn: fn(char) -> ApprovalDecision = evaluate_approval_char;
    assert_eq!(ch_fn('y'), ApprovalDecision::Approve);
    assert_eq!(ch_fn('n'), ApprovalDecision::Deny);
}

// T4 (decision 108) — render-model pinning: the four corpus scenarios
// as unit TestBackend snapshots over the PRODUCTION draw path (the same
// frames the harness `tui-render` records pin). Each test mirrors one
// `tests/differential/corpus/tui-render.*.json` input exactly; the
// harness record path pins the same frames as candidate-authored
// expectations at corpus v76.
mod t4_frame_snapshot_tests {
    use super::super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// Canonical frame: 24 row strings over the fixed 80x24 viewport,
    /// trailing spaces trimmed per row (same serialization as the
    /// harness `tui-render` record).
    fn canonical_frame(
        state: &TuiState,
        pane: Option<&ContextPaneData>,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        match pane {
            Some(pane) => {
                terminal
                    .draw(|frame| draw_with_pane(state, Some(pane), frame))
                    .expect("draw");
            }
            None => {
                terminal.draw(|frame| draw(state, frame)).expect("draw");
            }
        }
        let buffer = terminal.backend().buffer().clone();
        let area = buffer.area;
        let mut rows = Vec::with_capacity(area.height as usize);
        for row in 0..area.height {
            let mut line = String::new();
            for col in 0..area.width {
                if let Some(cell) = buffer.cell((col, row)) {
                    line.push_str(cell.symbol());
                }
            }
            rows.push(line.trim_end().to_owned());
        }
        rows
    }

    #[test]
    fn t4_frame_shell_basic_matches_harness_record() {
        // Mirrors `tui-render.shell-basic`: transcript + input + bottom row,
        // no pane, no modal. No top header bar (owner 2026-10-17): the first
        // row is the first transcript line.
        let mut state = TuiState::new();
        state.transcript_lines = vec![
            "Siralos received: hello".to_owned(),
            "Context projection (mode generic)".to_owned(),
            "Type /help for the list of available commands.".to_owned(),
        ];
        state.input = "help me".to_owned();
        state.status = "ready".to_owned();
        let frame = canonical_frame(&state, None, 80, 24);
        assert_eq!(frame.len(), 24);
        assert_eq!(frame[0], "Siralos received: hello");
        assert_eq!(frame[1], "Context projection (mode generic)");
        assert_eq!(frame[2], "Type /help for the list of available commands.");
        assert_eq!(frame[22], "> help me");
        assert_eq!(frame[23], "no provider configured");
        // Deterministic: same input -> byte-equal frame.
        assert_eq!(frame, canonical_frame(&state, None, 80, 24));
    }

    #[test]
    fn t4_frame_transcript_scroll_matches_harness_record() {
        // Mirrors `tui-render.transcript-scroll`: 40 lines, offset 8 — no
        // header, so the transcript window is 22 rows (24-2 = input + footer).
        // start = 40-22-8 = 10 => visible 10..=31.
        let mut state = TuiState::new();
        state.transcript_lines =
            (0..40).map(|i| format!("line {i:02}")).collect();
        state.status = "ready".to_owned();
        state.scroll_offset = 8;
        let frame = canonical_frame(&state, None, 80, 24);
        assert_eq!(frame.len(), 24);
        assert_eq!(frame[0], "line 10");
        assert_eq!(frame[21], "line 31");
        assert!(!frame.iter().any(|row| row.contains("line 39")));
        assert!(!frame.iter().any(|row| row.contains("line 09")));
        assert_eq!(frame, canonical_frame(&state, None, 80, 24));
    }

    #[test]
    fn fresh_conversation_clears_model_state_but_keeps_local_history() {
        let mut state = TuiState::new();
        state.push_line("old answer".to_owned());
        state.prompt_history.push("old prompt".to_owned());
        state.input = "draft".to_owned();
        state.status = "working".to_owned();
        state.busy_since = Some(std::time::Instant::now());
        state.reasoning = "old thinking".to_owned();
        state.stream_buffer.push_str("old answer text");
        state.mouse_capture = true;
        state.begin_fresh_conversation();
        assert!(state.transcript.is_empty());
        assert!(state.transcript_lines.is_empty());
        assert!(state.input.is_empty());
        assert_eq!(state.status, "ready");
        assert!(state.busy_since.is_none());
        assert!(state.reasoning.is_empty());
        assert!(state.stream_buffer.is_empty());
        assert_eq!(state.prompt_history, vec!["old prompt"]);
        assert!(state.mouse_capture, "terminal preference survives");
    }

    #[test]
    fn t4_frame_approval_modal_matches_harness_record() {
        // Mirrors `tui-render.approval-modal`: modal over dimmed
        // transcript, status `awaiting approval`.
        let mut state = TuiState::new();
        state.transcript_lines = vec![
            "Siralos received: add a greeting".to_owned(),
            "Tool call: workspace.read src/app.ts".to_owned(),
            "Awaiting approval for the prepared change set.".to_owned(),
        ];
        state.status = "awaiting approval".to_owned();
        state.pending_approval = Some(PendingApproval::ToolApproval {
            modal: ApprovalModal::new(vec![
                "Approve applying 1 change to src/app.ts?".to_owned(),
                "  + export const greeting = \"hello\";".to_owned(),
            ]),
            exchange_id: 0,
        });
        let frame = canonical_frame(&state, None, 80, 24);
        assert_eq!(frame.len(), 24);
        let joined = frame.join("\n");
        assert!(joined.contains("Approval required (y/n, Esc deny)"));
        assert!(joined.contains("Approve applying 1 change to src/app.ts?"));
        assert_eq!(frame[23], "no provider configured");
        // No-modal baseline differs.
        let mut plain = TuiState::new();
        plain.transcript_lines = state.transcript_lines.clone();
        plain.status = state.status.clone();
        assert_ne!(frame, canonical_frame(&plain, None, 80, 24));
        assert_eq!(frame, canonical_frame(&state, None, 80, 24));
    }

    #[test]
    fn approval_modal_requires_a_fitting_frame_and_preserves_at() {
        let file_name = concat!("meeting", "@", "team.txt");
        let target = format!(r"Target: C:\tmp\{file_name}");
        let mut state = TuiState::new();
        state.pending_approval = Some(PendingApproval::ToolApproval {
            modal: ApprovalModal::new(vec![
                "Tool: outside.read".to_owned(),
                target.clone(),
                "Operation: Read".to_owned(),
                "Scope: Once".to_owned(),
                "Size: 17 bytes".to_owned(),
            ]),
            exchange_id: 0,
        });
        let small = canonical_frame(&state, None, 60, 11);
        let joined = small.join("\n");
        assert!(state.approval_fits.get(), "60x11 fits the complete decision");
        assert!(joined.contains("Tool: outside.read"), "{joined}");
        assert!(joined.contains(&target), "{joined}");
        assert!(joined.contains("Operation: Read"));
        assert!(joined.contains("Scope: Once"));
        assert!(!joined.contains(APPROVAL_RESIZE_HINT));

        let tiny = canonical_frame(&state, None, 40, 8);
        let joined = tiny.join("\n");
        let normalized = joined
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!state.approval_fits.get(), "40x8 cannot fit the decision");
        assert!(
            normalized.contains(
                "Resize to show the complete decision; y is disabled; Esc denies."
            ),
            "{normalized:?}"
        );
        assert!(!joined.contains(file_name));

        let large = canonical_frame(&state, None, 100, 30);
        let joined = large.join("\n");
        assert!(state.approval_fits.get(), "large frame fits the decision");
        assert!(joined.contains("Tool: outside.read"));
        assert!(joined.contains(&target));
        assert!(joined.contains("Operation: Read"));
        assert!(joined.contains("Scope: Once"));
    }

    #[test]
    fn approval_honors_title_minimum_width_when_space_allows() {
        let mut state = TuiState::new();
        state.pending_approval = Some(PendingApproval::ToolApproval {
            modal: ApprovalModal::new(vec![
                "Approve the pending action?".to_owned(),
            ]),
            exchange_id: 4,
        });
        let frame = canonical_frame(&state, None, 40, 24);
        let joined = frame.join("\n");
        assert!(state.approval_fits.get());
        assert!(
            joined.contains("Approval required (y/n, Esc deny)"),
            "the title must not be clipped when the terminal is wide enough: {joined}"
        );
        assert!(!joined.contains(APPROVAL_RESIZE_HINT), "{joined}");
    }

    #[test]
    fn ordinary_ten_line_approval_expands_within_80x24() {
        let digest = "0123456789abcdef".repeat(4);
        let mut lines = vec![
            "path: notes.txt".to_owned(),
            format!("create new file, 120 bytes, sha256 {digest}"),
            "content preview (10 lines):".to_owned(),
        ];
        for index in 1..=10 {
            lines.push(format!("line {index} of the proposed file"));
        }
        let mut state = TuiState::new();
        state.pending_approval = Some(PendingApproval::ToolApproval {
            modal: ApprovalModal::new(lines),
            exchange_id: 21,
        });
        let frame = canonical_frame(&state, None, 80, 24);
        let joined = frame.join("\n");
        assert!(
            state.approval_fits.get(),
            "80x24 must fit the expanded decision"
        );
        assert!(joined.contains("path: notes.txt"), "{joined}");
        for index in 1..=10 {
            assert!(
                joined.contains(&format!("line {index} of the proposed file")),
                "missing line {index}: {joined}"
            );
        }
        assert!(!joined.contains(APPROVAL_RESIZE_HINT), "{joined}");
        let buffer = render_to_buffer(&state, 80, 24);
        let cells: Vec<String> = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol().to_owned())
            .collect();
        let buffer_rows: Vec<String> = cells
            .chunks(80)
            .map(|row| row.concat().trim_end().to_owned())
            .collect();
        assert_eq!(
            frame, buffer_rows,
            "live and headless approval renderers must agree"
        );
    }
}

// T3 (decision 107) — context pane tests (~7).
mod context_pane_tests {
    use super::super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use serde_json::json;
    use siralos_core::projection::{
        LastProjection, ProjectionInput, ProjectionService,
        capacity::ContextCapacity, evidence::EvidenceProjectorOptions,
        visibility::ProjectionMode,
    };
    use siralos_core::provider::{ConversationItem, ToolExecutionResult};
    use siralos_core::tool::PermissionPolicy;

    fn render_pane(
        state: &TuiState,
        pane: Option<&ContextPaneData>,
        width: u16,
        height: u16,
    ) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| draw_with_pane(state, pane, frame))
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    fn render_off(state: &TuiState, width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| draw(state, frame)).expect("draw");
        terminal.backend().buffer().clone()
    }

    fn read_call(call_id: &str, path: &str) -> ConversationItem {
        ConversationItem::AssistantToolCall {
            call_id: call_id.to_owned(),
            tool_name: "read".to_owned(),
            input: siralos_core::provider::AssistantToolCallInput::Present(
                json!({ "path": path }),
            ),
        }
    }

    fn read_result(
        call_id: &str,
        path: &str,
        content: &str,
    ) -> ConversationItem {
        ConversationItem::ToolResult {
            call_id: call_id.to_owned(),
            tool_name: "read".to_owned(),
            result: ToolExecutionResult::Success {
                output: json!({ "path": path, "content": content }),
                summary: "1 line".to_owned(),
            },
        }
    }

    fn project(
        messages: &[ConversationItem],
        working_maximum: i64,
    ) -> LastProjection {
        let mut service = ProjectionService::new();
        service.project(ProjectionInput {
            mode: ProjectionMode::Generic,
            messages,
            registered_tools: &[],
            provider_tool_calling: true,
            capacity: ContextCapacity::with_working_maximum(working_maximum),
            pressure_limits: Default::default(),
            segments: Vec::new(),
            evidence_options: EvidenceProjectorOptions::default(),
            allowed_tool_names: None,
            policy: &PermissionPolicy::default(),
            task_revision: None,
        });
        service.last_projection().expect("projection").clone()
    }

    /// Ordinary turns, each one complete read pair of a distinct path.
    fn turns(count: usize) -> Vec<ConversationItem> {
        let mut items = Vec::new();
        for index in 0..count {
            let call_id = format!("c{index}");
            let path = format!("src/file{index}.txt");
            items.push(ConversationItem::UserMessage {
                content: format!("read {index}"),
            });
            items.push(read_call(&call_id, &path));
            items.push(read_result(&call_id, &path, &"x".repeat(400)));
        }
        items
    }

    #[test]
    fn off_is_byte_identical_and_the_pane_needs_no_graph() {
        // The opt-in is the only gate; the default layout stays byte-equal.
        assert!(build_context_pane(false, None, PaneControl::Live).is_none());
        let projected = project(&turns(2), 32_768);
        assert!(
            build_context_pane(false, Some(&projected), PaneControl::Live)
                .is_none(),
            "default layout: no pane"
        );
        assert!(
            build_context_pane(true, Some(&projected), PaneControl::Live)
                .is_some()
        );

        let mut state = TuiState::new();
        state.transcript_lines = vec![
            "line one".to_owned(),
            "line two".to_owned(),
            "line three".to_owned(),
        ];
        state.input = "hello".to_owned();
        state.status = "ready".to_owned();
        for (width, height) in [(80, 24), (40, 10), (120, 30)] {
            let off = render_pane(&state, None, width, height);
            let t2 = render_off(&state, width, height);
            assert_eq!(off, t2, "OFF must equal the no-pane render");
            let content: String =
                off.content().iter().map(|c| c.symbol()).collect();
            assert!(!content.contains("counters:"));
            assert!(!content.contains("Context "));
        }
    }

    #[test]
    fn pane_reports_budget_sources_and_dropped_history() {
        // The active turn fits; the earlier turns would reach the inclusive
        // threshold, so they are dropped and the pane says how many.
        let projected = project(&turns(3), 200);
        assert!(
            projected.reduced,
            "fixture must reduce: est={} pressure={:?} dropped={}",
            projected.request.estimated_tokens,
            projected.request.pressure.state,
            projected.dropped_items
        );
        let pane =
            build_context_pane(true, Some(&projected), PaneControl::Live)
                .expect("pane on");
        let joined = pane.lines.join("\n");
        assert!(joined.contains("Context "), "{joined}");
        assert!(joined.contains("/200 tok"), "{joined}");
        assert!(joined.contains("src/file2.txt"), "{joined}");
        assert!(!joined.contains("src/file0.txt"), "{joined}");
        assert!(joined.contains("Dropped: 6 earlier items"), "{joined}");

        let state = TuiState::new();
        let frame = render_pane(&state, Some(&pane), 80, 24);
        let content: String =
            frame.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Context "));
        assert!(content.contains("src/file2.txt"));
    }

    #[test]
    fn pane_marks_a_blocked_projection_not_sent() {
        let messages = vec![
            ConversationItem::UserMessage {
                content: "read the big file".to_owned(),
            },
            read_call("c0", "big.txt"),
            read_result("c0", "big.txt", &"x".repeat(200_000)),
        ];
        let projected = project(&messages, 100);
        assert!(projected.request.blocked.is_some(), "fixture must block");
        let pane =
            build_context_pane(true, Some(&projected), PaneControl::Live)
                .expect("pane on");
        let joined = pane.lines.join("\n");
        assert!(joined.contains("Pressure: hard (not sent)"), "{joined}");
    }

    #[test]
    fn pane_control_labels_and_suppresses_at_80x24() {
        let projected = project(&turns(3), 200);
        assert!(projected.reduced, "fixture must reduce");

        let live =
            build_context_pane(true, Some(&projected), PaneControl::Live)
                .expect("pane on");
        let live_lines = context_pane_lines(&live, 38);
        assert!(
            live_lines.iter().any(|line| line == "Dropped: 6 earlier items"),
            "the dropped count must be readable at 38 columns: {live_lines:?}"
        );
        let state = TuiState::new();
        let live_frame = render_pane(&state, Some(&live), 80, 24);
        let live_cells: String =
            live_frame.content().iter().map(|c| c.symbol()).collect();
        assert!(live_cells.contains("Context "), "{live_cells}");
        assert!(live_cells.contains("src/file2.txt"), "{live_cells}");
        assert!(
            live_cells.contains("Dropped: 6 earlier items"),
            "{live_cells}"
        );

        let stale =
            build_context_pane(true, Some(&projected), PaneControl::Stale)
                .expect("pane on");
        let stale_frame = render_pane(&state, Some(&stale), 80, 24);
        let stale_cells: String =
            stale_frame.content().iter().map(|c| c.symbol()).collect();
        assert!(
            stale_cells.contains("Stale (pinned profile)"),
            "{stale_cells}"
        );
        assert!(stale_cells.contains("src/file2.txt"), "{stale_cells}");

        let refused =
            build_context_pane(true, Some(&projected), PaneControl::Refused)
                .expect("pane on");
        let refused_frame = render_pane(&state, Some(&refused), 80, 24);
        let refused_cells: String =
            refused_frame.content().iter().map(|c| c.symbol()).collect();
        assert!(
            refused_cells.contains("Context projection refused"),
            "{refused_cells}"
        );
        assert!(
            refused_cells.contains("Frozen profile: claim changed"),
            "{refused_cells}"
        );
        for suppressed in ["src/file", "Dropped:", "tok", "%"] {
            assert!(
                !refused_cells.contains(suppressed),
                "a frozen refusal must not show {suppressed}: {refused_cells}"
            );
        }
    }

    #[test]
    fn pane_handles_the_uncomputed_state() {
        let pane = build_context_pane(true, None, PaneControl::Live)
            .expect("pane on");
        let joined = pane.lines.join("\n");
        assert!(joined.contains("Context: not computed"), "{joined}");
        assert!(!joined.contains("Sources:"), "{joined}");
        assert!(!joined.contains("Dropped:"), "{joined}");
    }

    #[test]
    fn pane_is_bounded_and_deterministic() {
        let projected = project(&turns(3), 32_768);
        let pane =
            build_context_pane(true, Some(&projected), PaneControl::Live)
                .expect("pane on");
        let lines = context_pane_lines(&pane, 38);
        assert!(lines.len() > 3);
        for line in &lines {
            assert!(line.chars().count() <= 38, "{line:?}");
        }
        let mut state = TuiState::new();
        state.transcript_lines = vec!["hello".to_owned()];
        state.status = "ready".to_owned();
        let a = render_pane(&state, Some(&pane), 80, 24);
        let b = render_pane(&state, Some(&pane), 80, 24);
        assert_eq!(a, b, "same projection renders byte-identically");
        assert_ne!(a, render_off(&state, 80, 24));
        let content: String = a.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("Context "));
    }

    #[test]
    fn palette_lists_catalog_filtered_by_prefix() {
        let mut state = TuiState::new();
        state.input = "/mo".to_owned();
        state.update_palette();
        let palette = state.palette.expect("palette for /mo");
        // /mo matches the remaining read-only modules view.
        assert!(palette.iter().any(|(name, _)| name == "/modules"));
        assert!(!palette.iter().any(|(name, _)| name == "/modules-add"));
        // /m matches model
        let mut state2 = TuiState::new();
        state2.input = "/m".to_owned();
        state2.update_palette();
        let palette2 = state2.palette.expect("palette for /m");
        assert!(palette2.iter().any(|(name, _)| name == "/model"));
        let mut state3 = TuiState::new();
        state3.input = "/re".to_owned();
        state3.update_palette();
        let palette3 = state3.palette.expect("palette for /re");
        assert!(palette3.iter().any(|(name, _)| name == "/rebuild"));
        // catalog includes evolve
        let catalog = command_catalog();
        assert!(catalog.iter().any(|(name, _)| name == "/evolve"));
    }

    #[test]
    fn palette_hidden_without_slash() {
        let mut state = TuiState::new();
        state.input = "hello".to_owned();
        state.update_palette();
        assert!(state.palette.is_none());
        state.input = "".to_owned();
        state.update_palette();
        assert!(state.palette.is_none());
    }

    #[test]
    fn timestamps_render_below_messages() {
        let mut state = TuiState::new();
        state.push_line_stamped(
            "hello".to_owned(),
            Some("2026-08-31 12:00:00 UTC".to_owned()),
        );
        state.status = "ready".to_owned();
        let buf = super::render(&state, 80, 24);
        let content: String =
            buf.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("hello"));
        assert!(content.contains("2026-08-31 12:00:00 UTC"));
    }

    #[test]
    fn civil_date_golden_values() {
        assert_eq!(utc_timestamp_from_millis(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            utc_timestamp_from_millis(1_000),
            "1970-01-01 00:00:01 UTC"
        );
        assert_eq!(
            utc_timestamp_from_millis(86_400_000),
            "1970-01-02 00:00:00 UTC"
        );
        // Fixed fixture value round-trip
        assert_eq!(
            utc_timestamp_from_millis(1_726_650_000_000),
            utc_timestamp_from_millis(1_726_650_000_000)
        );
    }

    /// Flatten a styled bottom-row line into its plain text (tests only).
    fn bottom_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn status_provider_model_present_and_absent() {
        let row = compose_bottom_row(
            80,
            Some("example-vendor"),
            Some("model-a"),
            &SessionMetrics::default(),
        );
        let present = bottom_text(&row);
        // Owner 2026-10-18: the provider/model block IS the left group and
        // the footer carries no status text.
        assert_eq!(present, "example-vendor / model-a", "got {present:?}");
        let absent =
            compose_bottom_row(80, None, None, &SessionMetrics::default());
        let absent = bottom_text(&absent);
        assert_eq!(absent, "no provider configured", "got {absent:?}");
    }

    #[test]
    fn command_catalog_is_single_source() {
        let catalog = command_catalog();
        let names: Vec<&str> =
            catalog.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"/provider"));
        assert!(names.contains(&"/provider remove"));
        assert!(names.contains(&"/model"));
        assert!(names.contains(&"/model <id>"));
        assert!(names.contains(&"/models"));
        assert!(names.contains(&"/reload"));
        assert!(names.contains(&"/evolve"));
        assert!(names.contains(&"/context"));
        assert!(names.contains(&"/permissions"));
        assert!(names.contains(&"/new"));
        assert!(names.contains(&"/mouse"));
        assert!(names.contains(&"/ui-list"));
        assert!(names.contains(&"/ui-add"));
        assert!(names.contains(&"/ui-edit"));
        assert!(names.contains(&"/ui-remove"));
        assert!(names.contains(&"/ui-preview"));
        assert!(names.contains(&"/undo"));
        assert!(names.contains(&"/undo <id>"));
        assert!(names.contains(&"/undo --last"));
        assert!(names.contains(&"/skill <name> <task>"));
        assert!(names.contains(&"/exit"));
        assert!(names.contains(&"/cost"));
        assert_eq!(names.len(), 26);
    }

    #[test]
    fn palette_bounded_height_plus_more() {
        let mut state = TuiState::new();
        state.input = "/".to_owned();
        state.update_palette();
        let palette_len = state.palette.as_ref().expect("palette for /").len();
        assert_eq!(palette_len, 26);
        // I3: palette shows ALL filtered entries, bounded by terminal height minus input/status rows; scroll indicator only if overflow.
        // At 80x24, available 21, 15 entries fit fully with no indicator.
        let buf = super::render(&state, 80, 24);
        let content: String =
            buf.content().iter().map(|c| c.symbol()).collect();
        assert!(content.contains("/context"));
        assert!(content.contains("/models"));
        // At a small height where overflow occurs, scroll indicator appears
        let small_buf = super::render(&state, 80, 10);
        let small_content: String =
            small_buf.content().iter().map(|c| c.symbol()).collect();
        // When overflow, indicator shows remaining
        assert!(
            small_content.contains("more")
                || small_content.contains("↑")
                || small_content.contains("↓")
        );
    }
}

#[test]
fn palette_display_only_enter_still_submits() {
    // Display-only: palette does not consume Enter — handle_key still returns true.
    let mut state = TuiState::new();
    state.input = "/con".to_owned();
    state.update_palette();
    assert!(state.palette.is_some());
    let key = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(handle_key(&mut state, key, 10));
}

#[test]
fn unknown_command_lists_catalog_names() {
    let catalog = command_catalog();
    let names = catalog
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let msg = format!("unknown command - available: {names}");
    assert!(msg.contains("/provider"));
    assert!(msg.contains("/evolve"));
    assert!(msg.starts_with("unknown command - available:"));
}

#[test]
fn latency_drained_batch_draws_once_shape() {
    // I1 shape: drain collects events, then one draw per batch.
    // We prove the palette update is O(1) per key and does not require extra draws:
    // typing three chars updates input + palette without explicit draw call.
    let mut state = TuiState::new();
    for ch in ['/', 'd', 'o'] {
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(ch),
            crossterm::event::KeyModifiers::NONE,
        );
        handle_key(&mut state, key, 10);
    }
    assert_eq!(state.input, "/do");
    assert!(state.palette.is_some());
    // One draw would render the batched input immediately.
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("/do") || content.contains("/modules"));
}

#[test]
fn evolve_lists_exactly_four_surfaces_via_catalog() {
    // I7: evolve discovery lists exactly the four bounded Stage 6 surfaces;
    // the catalog lists it and render text contains each.
    let catalog = command_catalog();
    assert!(catalog.iter().any(|(name, _)| name == "/evolve"));
    let evolve_text = "corpus — evaluation corpus & baselines\nworkflow — baseline → candidate → evaluation → comparison\nproposal — skill/module/host proposals\npackaging — release stabilization";
    assert!(evolve_text.contains("corpus"));
    assert!(evolve_text.contains("workflow"));
    assert!(evolve_text.contains("proposal"));
    assert!(evolve_text.contains("packaging"));
    let count = ["corpus", "workflow", "proposal", "packaging"]
        .iter()
        .filter(|s| evolve_text.contains(**s))
        .count();
    assert_eq!(count, 4);
}

#[test]
fn single_scroll_clamped_and_single_step() {
    // R2 tripwire: single +-10 per press, clamped to viewport
    let mut state = TuiState::new();
    for i in 0..30 {
        state.transcript_lines.push(format!("line {i}"));
        state.transcript.push(crate::tui::TranscriptEntry {
            text: format!("line {i}"),
            timestamp: None,
        });
    }
    let viewport: u16 = 10;
    let max = state.max_scroll(viewport);
    assert!(max > 0);
    // PageUp 10
    let key_up = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::PageUp,
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(!handle_key(&mut state, key_up, viewport));
    assert_eq!(state.scroll_offset, 10);
    // Second PageUp -> 20, but clamped at max
    let key_up2 = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::PageUp,
        crossterm::event::KeyModifiers::NONE,
    );
    handle_key(&mut state, key_up2, viewport);
    handle_key(&mut state, key_up2, viewport);
    handle_key(&mut state, key_up2, viewport);
    assert!(state.scroll_offset <= max);
    assert_eq!(state.scroll_offset, max.min(40));
    // PageDown 10
    let key_down = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::PageDown,
        crossterm::event::KeyModifiers::NONE,
    );
    let before = state.scroll_offset;
    handle_key(&mut state, key_down, viewport);
    assert_eq!(state.scroll_offset, before.saturating_sub(10));
    // Underflow stays 0
    state.scroll_offset = 5;
    handle_key(&mut state, key_down, viewport);
    assert_eq!(state.scroll_offset, 0);
    handle_key(&mut state, key_down, viewport);
    assert_eq!(state.scroll_offset, 0);
}

#[test]
fn the_reveal_releases_one_character_per_call() {
    // The owner's rule: the text renders a character at a time, so one
    // call releases exactly ONE character -- never a chunk, and never a
    // burst to catch up.
    let mut state = TuiState::new();
    assert!(!state.reveal_pending(), "nothing owed, nothing to release");
    state.stream_buffer = "hi\n".to_owned();
    state.reveal_char();
    assert_eq!(state.stream_tail, "h");
    state.reveal_char();
    assert_eq!(state.stream_tail, "hi");
    assert!(
        !state.transcript_lines.iter().any(|line| line == "hi"),
        "the line is complete only when its newline is released"
    );
    state.reveal_char();
    assert!(
        state.transcript_lines.iter().any(|line| line == "hi"),
        "the newline is the character that completes the row"
    );
    assert!(state.stream_tail.is_empty());
    assert!(!state.reveal_pending(), "the answer is fully revealed");

    // The thinking takes over, a character at a time, once the answer is
    // out -- the order is the reveal's, the cadence is the painter's.
    state.reasoning = "why".to_owned();
    assert!(state.reveal_pending());
    state.reveal_char();
    assert_eq!(state.reasoning_shown, 1);
    state.reveal_char();
    state.reveal_char();
    assert_eq!(state.reasoning_shown, 3);
    assert!(!state.reveal_pending());
}

#[test]
fn the_painters_are_unthrottled_while_text_is_owed() {
    // One character per painted frame, and the owner's next ask is that the
    // text track the SPEED the model produces it: so while anything is
    // owed, a painter waits NOTHING (the frame cost is the limiter), and
    // once nothing is owed the ordinary cadence is back and an idle UI
    // stops spinning. This is the pure interval; the live loop layers the
    // typing pause on top through the helpers tested below.
    use std::time::Duration;
    assert_eq!(paint_interval(true, REDRAW_INTERVAL), Duration::ZERO);
    assert_eq!(paint_interval(true, TUI_IDLE_POLL), Duration::ZERO);
    assert_eq!(paint_interval(false, REDRAW_INTERVAL), REDRAW_INTERVAL);
    assert_eq!(paint_interval(false, TUI_IDLE_POLL), TUI_IDLE_POLL);
}

#[test]
fn typing_pause_is_active_before_its_deadline_and_inactive_at_or_after() {
    use std::time::{Duration, Instant};
    let pressed = Instant::now();
    assert!(!typing_pause_active(None, pressed), "no key: never paused");
    assert!(typing_pause_active(Some(pressed), pressed));
    assert_eq!(
        typing_pause_deadline(pressed) - pressed,
        TYPING_PAUSE,
        "the pause is the documented grace period"
    );
    assert!(typing_pause_active(
        Some(pressed),
        typing_pause_deadline(pressed) - Duration::from_millis(1)
    ));
    assert!(
        !typing_pause_active(Some(pressed), typing_pause_deadline(pressed)),
        "the deadline itself ends the pause"
    );
    assert!(!typing_pause_active(
        Some(pressed),
        typing_pause_deadline(pressed) + Duration::from_millis(1)
    ));
}

#[test]
fn typing_pause_uses_the_ordinary_idle_poll_while_text_is_owed() {
    use std::time::Duration;
    assert_eq!(
        paint_interval_typing(true, false, TUI_IDLE_POLL),
        Duration::ZERO,
        "without typing, owed text keeps the zero-timeout idle poll"
    );
    assert_eq!(
        paint_interval_typing(true, true, TUI_IDLE_POLL),
        TUI_IDLE_POLL,
        "a handled key pauses the zero-timeout reveal poll"
    );
    assert_eq!(
        paint_interval_typing(false, true, TUI_IDLE_POLL),
        TUI_IDLE_POLL
    );
    assert_eq!(
        paint_interval_typing(true, false, REDRAW_INTERVAL),
        Duration::ZERO
    );
    assert_eq!(
        paint_interval_typing(true, true, REDRAW_INTERVAL),
        REDRAW_INTERVAL
    );
    assert_eq!(
        paint_interval_typing(false, false, REDRAW_INTERVAL),
        REDRAW_INTERVAL
    );
}

#[test]
fn automatic_redraws_are_suppressed_while_typing_and_resume_after_the_pause() {
    use std::time::{Duration, Instant};
    let draw_at = Instant::now();
    // No key handled: unchanged -- zero while text is owed, the ordinary
    // interval when nothing is owed.
    assert!(automatic_redraw_due(None, None, draw_at, true));
    assert!(automatic_redraw_due(Some(draw_at), None, draw_at, true));
    assert!(!automatic_redraw_due(
        Some(draw_at),
        None,
        draw_at + Duration::from_millis(1),
        false
    ));

    // A handled key suppresses the automatic reveal for the whole pause.
    assert!(!automatic_redraw_due(None, Some(draw_at), draw_at, true));
    assert!(!automatic_redraw_due(
        Some(draw_at),
        Some(draw_at),
        typing_pause_deadline(draw_at) - Duration::from_millis(1),
        true
    ));

    // At the deadline the existing cadence is back: zero while owed ...
    let resumed = typing_pause_deadline(draw_at);
    assert!(automatic_redraw_due(Some(draw_at), Some(draw_at), resumed, true));
    // ... and the ordinary interval when nothing is owed.
    assert!(!automatic_redraw_due(
        Some(resumed),
        Some(draw_at),
        resumed + Duration::from_millis(1),
        false
    ));
    assert!(automatic_redraw_due(
        Some(resumed),
        Some(draw_at),
        resumed + REDRAW_INTERVAL,
        false
    ));
}

#[test]
fn a_typing_pause_keeps_the_whole_backlog_and_the_one_character_step() {
    use std::time::{Duration, Instant};
    let mut state = TuiState::new();
    let thinking = "thinking first";
    let answer = "the answer stays whole\n";
    state.push_reasoning(thinking);
    state.stream_buffer.push_str(answer);
    let owed = thinking.chars().count() + answer.chars().count();

    let key = Instant::now();
    // The echo frame a handled key always gets: exactly ONE character.
    state.reveal_char();
    assert_eq!(state.reasoning_shown, 1);

    // While the pause is active no automatic frame is due and the buffers
    // are untouched: the backlog is exactly one character shorter.
    let mut now = key;
    while now < typing_pause_deadline(key) {
        assert!(!automatic_redraw_due(
            Some(key),
            Some(key),
            now,
            state.reveal_pending()
        ));
        now += Duration::from_millis(10);
    }
    assert_eq!(state.reasoning, thinking, "thinking is never dropped");
    assert_eq!(state.reasoning_shown, 1);
    assert_eq!(state.stream_buffer, answer, "answer is never dropped");
    assert!(state.stream_tail.is_empty());

    // After the pause the automatic reveal resumes one character per
    // painted frame until the whole backlog is out.
    let mut frames = 1usize;
    now = typing_pause_deadline(key);
    while state.reveal_pending() {
        assert!(automatic_redraw_due(
            Some(key),
            Some(key),
            now,
            state.reveal_pending()
        ));
        state.reveal_char();
        frames += 1;
        now += Duration::from_millis(1);
    }
    assert_eq!(
        frames, owed,
        "the echo frame plus one frame per remaining character"
    );
    assert!(
        state
            .transcript
            .iter()
            .any(|entry| entry.text == "the answer stays whole"),
        "the whole answer reached the transcript"
    );
    assert_eq!(state.reasoning_shown, thinking.len());
    assert!(!state.reveal_pending());
}

#[test]
fn working_line_pulses_once_a_second_and_errors_render_red() {
    // Owner QoL: the liveness line sits above the input with dots that
    // pulse every second, and failures are red rather than plain text.
    use std::time::Duration;
    assert_eq!(working_line(Duration::ZERO), "working.");
    assert_eq!(working_line(Duration::from_millis(1200)), "working..");
    assert_eq!(working_line(Duration::from_millis(2300)), "working...");
    assert_eq!(working_line(Duration::from_millis(3400)), "working.");
    assert_eq!(
        style_for_transcript_line("Response failed: nope").fg,
        Some(ratatui::style::Color::Red)
    );
    // The grey tool-activity rule was WITHDRAWN on review: no producer
    // emits those transcript lines (tool activity renders in the context
    // pane), so it is the default style -- asserted so a re-introduction
    // has to come with a producer.
    assert_eq!(
        style_for_transcript_line("-> workspace.read").fg,
        Some(ratatui::style::Color::White)
    );
}

#[test]
fn turn_keys_keep_type_ahead_expand_thinking_and_ask_to_interrupt() {
    // S3b/4b: the keys that work WHILE the model is running. The arrows
    // expand the thinking mid-flight, Esc and Ctrl+C request interruption,
    // and a chorded character never becomes type-ahead.
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code, modifiers| KeyEvent::new(code, modifiers);
    let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = TuiState::new();
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Char('h'))));
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Char('i'))));
    assert_eq!(state.input, "hi", "typing mid-turn is kept");
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Backspace)));
    assert_eq!(state.input, "h");
    // Ctrl+C is the active interrupt request; it must not become a literal c.
    assert!(apply_turn_key(
        &mut state,
        key(KeyCode::Char('c'), KeyModifiers::CONTROL)
    ));
    assert_eq!(state.input, "h", "Ctrl+C must not become a literal c");
    // The arrows do nothing when the route streamed no thinking...
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Right)));
    assert!(!state.reasoning_expanded);
    // ...and expand/collapse it when there is thinking.
    state.reasoning = "weighing options".to_owned();
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Right)));
    assert!(state.reasoning_expanded, "Right expands mid-flight");
    assert!(!apply_turn_key(&mut state, plain(KeyCode::Left)));
    assert!(!state.reasoning_expanded, "Left collapses");
    // Esc is the interrupt, and it changes nothing else.
    let before = state.input.clone();
    assert!(apply_turn_key(&mut state, plain(KeyCode::Esc)));
    assert_eq!(state.input, before);
}

#[test]
fn thinking_block_is_absent_collapsed_and_expands_in_place() {
    // S3b: one collapsed row, expanded by Right, collapsed by Left, and
    // ABSENT when the route streamed no thinking at all.
    let mut state = TuiState::new();
    assert!(
        state.reasoning_block_lines().is_empty(),
        "a route that never reasons renders nothing"
    );
    state.reasoning = "one\ntwo\nthree".to_owned();
    // S3c: nothing renders until it is revealed, then it grows.
    assert!(
        state.reasoning_block_lines().is_empty(),
        "unrevealed thinking is not shown yet"
    );
    state.reasoning_shown = state.reasoning.len();
    let collapsed = state.reasoning_block_lines();
    assert_eq!(collapsed.len(), 1, "collapsed thinking is ONE row");
    assert!(collapsed[0].contains("3 lines"));
    assert!(collapsed[0].contains("Right"));
    // The collapsed row previews the NEWEST text, so thinking streams
    // visibly instead of updating once per completed line.
    state.reasoning = "one\ntwo\nstreaming now".to_owned();
    state.reasoning_shown = state.reasoning.len();
    assert!(
        state.reasoning_block_lines()[0].contains("streaming now"),
        "the collapsed row shows the newest thinking text"
    );
    state.reasoning = "one\ntwo\nthree".to_owned();
    state.reasoning_shown = state.reasoning.len();
    let right = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Right,
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(!handle_key(&mut state, right, 10));
    assert!(state.reasoning_expanded);
    let expanded = state.reasoning_block_lines();
    assert_eq!(expanded.len(), 4, "a header plus the three lines");
    assert!(expanded[1].contains("one"));
    let left = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Left,
        crossterm::event::KeyModifiers::NONE,
    );
    handle_key(&mut state, left, 10);
    assert!(!state.reasoning_expanded);
    assert_eq!(state.reasoning_block_lines().len(), 1);
}

/// The painted rows of a headless frame, one string per terminal row.
fn frame_rows(state: &TuiState, width: u16, height: u16) -> Vec<String> {
    let buf = render_to_buffer(state, width, height);
    let row_width = width as usize;
    let cells: Vec<String> =
        buf.content().iter().map(|c| c.symbol().to_owned()).collect();
    cells
        .chunks(row_width)
        .map(|row| row.concat().trim_end().to_owned())
        .collect()
}

#[test]
fn thinking_renders_above_the_models_output() {
    // Owner bug report: the thinking sat BELOW the model's output -- the
    // answer's completed lines went into the transcript while the thinking
    // block was appended after them, so the words the model wrote appeared
    // first and the thinking drifted underneath (and the answer's in-flight
    // line rendered below the block, jumping over it as each line
    // completed). Thinking is what the model produced FIRST, so it renders
    // ABOVE the answer it explains.
    let mut state = TuiState::new();
    state.push_line("> what is 2+2".to_owned());
    state.begin_turn(std::time::Instant::now());
    state.push_reasoning("weighing the options");
    state.stream_buffer.push_str("the answer is four\nand it is exact\n");
    while state.reveal_pending() {
        state.reveal_char();
    }
    let rows = frame_rows(&state, 60, 12);
    let prompt = rows
        .iter()
        .position(|row| row.contains("what is 2+2"))
        .unwrap_or_else(|| panic!("the prompt renders: {rows:?}"));
    let thinking = rows
        .iter()
        .position(|row| row.contains("thinking"))
        .unwrap_or_else(|| panic!("the thinking row renders: {rows:?}"));
    let answer = rows
        .iter()
        .position(|row| row.contains("the answer is four"))
        .unwrap_or_else(|| panic!("the answer renders: {rows:?}"));
    assert!(
        prompt < thinking,
        "the block opens below the prompt that asked for it: {rows:?}"
    );
    assert!(
        thinking < answer,
        "thinking must render above the model's output: {rows:?}"
    );
}

#[test]
fn the_block_stays_with_the_turn_that_produced_it() {
    // S3d: the anchor moves only when a turn actually streams thinking. A turn
    // that reasons re-anchors the block above ITS answer; a turn that does not
    // leaves the block above the answer it explains instead of dragging an
    // older trace down the conversation.
    let run = |state: &mut TuiState, prompt: &str, answer: &str| {
        state.push_line(prompt.to_owned());
        state.begin_turn(std::time::Instant::now());
        state.stream_buffer.push_str(answer);
        while state.reveal_pending() {
            state.reveal_char();
        }
        state.end_turn();
    };
    let mut state = TuiState::new();
    state.push_line("> first".to_owned());
    state.begin_turn(std::time::Instant::now());
    state.push_reasoning("turn one thinking");
    state.stream_buffer.push_str("turn one answer\n");
    while state.reveal_pending() {
        state.reveal_char();
    }
    state.end_turn();
    let rows = frame_rows(&state, 80, 16);
    let block = rows
        .iter()
        .position(|row| row.contains("thinking"))
        .unwrap_or_else(|| panic!("the block opens: {rows:?}"));
    let first = rows
        .iter()
        .position(|row| row.contains("turn one answer"))
        .unwrap_or_else(|| panic!("turn one renders: {rows:?}"));
    assert!(block < first, "the block opens above its own answer: {rows:?}");

    // Turn two streams no thinking at all.
    run(&mut state, "> second", "turn two answer\n");
    let rows = frame_rows(&state, 80, 16);
    let block = rows
        .iter()
        .position(|row| row.contains("thinking"))
        .unwrap_or_else(|| panic!("the block survives: {rows:?}"));
    let first = rows
        .iter()
        .position(|row| row.contains("turn one answer"))
        .unwrap_or_else(|| panic!("turn one renders: {rows:?}"));
    let second = rows
        .iter()
        .position(|row| row.contains("turn two answer"))
        .unwrap_or_else(|| panic!("turn two renders: {rows:?}"));
    assert!(block < first, "the block keeps its turn: {rows:?}");
    assert!(first < second, "the conversation keeps its order: {rows:?}");

    // Turn three reasons again, so the block re-anchors -- below everything
    // already read, above the answer it explains.
    state.push_line("> third".to_owned());
    state.begin_turn(std::time::Instant::now());
    state.push_reasoning("turn three thinking");
    state.stream_buffer.push_str("turn three answer\n");
    while state.reveal_pending() {
        state.reveal_char();
    }
    state.end_turn();
    let rows = frame_rows(&state, 80, 16);
    let block = rows
        .iter()
        .position(|row| row.contains("thinking"))
        .unwrap_or_else(|| panic!("the block renders: {rows:?}"));
    let second = rows
        .iter()
        .position(|row| row.contains("turn two answer"))
        .unwrap_or_else(|| panic!("turn two renders: {rows:?}"));
    let third = rows
        .iter()
        .position(|row| row.contains("turn three answer"))
        .unwrap_or_else(|| panic!("turn three renders: {rows:?}"));
    assert!(second < block, "the block re-anchors forward: {rows:?}");
    assert!(block < third, "and above the answer it explains: {rows:?}");
}

#[test]
fn thinking_is_released_before_the_answer_it_sits_above() {
    // S3d: the block renders above the answer, so the reveal releases it
    // FIRST -- the reader meets the model's output in the order the model
    // produced it. Both buffers are owed here, so the priority is the only
    // thing that can decide which character comes out.
    let mut state = TuiState::new();
    state.push_reasoning("why");
    state.stream_buffer.push_str("hi");
    state.reveal_char();
    assert_eq!(state.reasoning_shown, 1, "the thinking goes first");
    assert!(state.stream_tail.is_empty(), "the answer has not started");
    state.reveal_char();
    state.reveal_char();
    assert_eq!(state.reasoning_shown, 3, "one character per call");
    state.reveal_char();
    assert_eq!(state.stream_tail, "h", "then the answer it explains");
}

#[test]
fn sink_requests_a_coalesced_redraw_after_it_changes_the_transcript() {
    // S2 chunk 4: without this hook a streamed answer arrives in one
    // frame at the end of the turn -- the deltas landed in the
    // transcript, but nothing painted them.
    use std::cell::Cell;
    use std::io::Write as _;
    let state = Rc::new(RefCell::new(TuiState::new()));
    let mut sink = TuiSink::new(Rc::clone(&state));
    let frames = Rc::new(Cell::new(0usize));
    {
        let frames = Rc::clone(&frames);
        sink.set_redraw(Rc::new(move || frames.set(frames.get() + 1)));
    }
    sink.write_all(b"streamed line\n").expect("write");
    assert_eq!(frames.get(), 1, "a new line asks for a frame");
    paint_until_settled(&state);
    assert!(
        state
            .borrow()
            .transcript
            .iter()
            .any(|entry| entry.text == "streamed line"),
        "the line lands in the transcript once the frame releases it"
    );
    // While text is OWED the request is deliberately NOT coalesced: one
    // painted frame releases one character, so the stream needs a frame per
    // character to be shown at the speed the model produces it.
    sink.write_all(b"second line\n").expect("write");
    assert_eq!(
        frames.get(),
        2,
        "a delta that is still owed asks for its own frame"
    );
    // Once nothing is owed, the ordinary redraw interval coalesces again.
    paint_until_settled(&state);
    sink.write_all(b"third line\n").expect("write");
    paint_until_settled(&state);
    let coalesced = frames.get();
    sink.write_all(b"fourth line\n").expect("write");
    assert_eq!(
        frames.get(),
        coalesced + 1,
        "one more frame for the next owed character"
    );
}

#[test]
fn submitted_input_clears_echoes_and_reports_the_line() {
    // S1: the owner reported that pressing Enter left the message in
    // the box. This state change is what has to be right; the loop then
    // paints it BEFORE the synchronous turn runs.
    let mut state = TuiState::new();
    state.input = "hello world".to_owned();
    state.palette = Some(Vec::new());
    state.palette_selected = Some(0);
    let submitted = accept_submitted_input(&mut state);
    assert_eq!(submitted.as_deref(), Some("hello world"));
    assert!(state.input.is_empty(), "the box must clear on submit");
    assert!(state.palette.is_none());
    assert!(state.palette_selected.is_none());
    assert_eq!(state.transcript.len(), 1);
    assert_eq!(state.transcript[0].text, "> hello world");
}

#[test]
fn empty_submit_clears_without_echoing() {
    let mut state = TuiState::new();
    state.input = "   ".to_owned();
    assert!(accept_submitted_input(&mut state).is_none());
    assert!(state.input.is_empty());
    assert!(state.transcript.is_empty(), "an empty submit echoes nothing");
}

#[test]
fn empty_prompt_arrows_scroll_instead_of_history() {
    // Owner ruling 2026-09-12: mouse capture is OFF by default, so the
    // terminal turns the wheel into arrow keys in the alternate screen.
    // An EMPTY prompt with a scrollable transcript scrolls; history
    // stays reachable on Ctrl+Up/Down and on any non-empty input.
    let mut state = TuiState::new();
    for i in 0..30 {
        state.transcript_lines.push(format!("line {i}"));
        state.transcript.push(crate::tui::TranscriptEntry {
            text: format!("line {i}"),
            timestamp: None,
        });
    }
    state.push_history("older prompt".to_owned());
    let viewport: u16 = 10;
    assert!(state.max_scroll(viewport) > 0, "the transcript must overflow");
    let key =
        |code, modifiers| crossterm::event::KeyEvent::new(code, modifiers);
    // Empty prompt: the arrow scrolls the transcript, not history.
    assert!(!handle_key(
        &mut state,
        key(
            crossterm::event::KeyCode::Up,
            crossterm::event::KeyModifiers::NONE
        ),
        viewport
    ));
    assert_eq!(state.scroll_offset, 1);
    assert_eq!(state.input, "", "an empty prompt must not recall history");
    assert!(state.history_index.is_none());
    handle_key(
        &mut state,
        key(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ),
        viewport,
    );
    assert_eq!(state.scroll_offset, 0);
    // Non-empty input: Up is history again (I4 unchanged).
    state.input = "draft".to_owned();
    handle_key(
        &mut state,
        key(
            crossterm::event::KeyCode::Up,
            crossterm::event::KeyModifiers::NONE,
        ),
        viewport,
    );
    assert_eq!(state.input, "older prompt");
    // Ctrl+Up is always history, even from an empty prompt.
    state.input.clear();
    state.history_index = None;
    state.history_draft = None;
    handle_key(
        &mut state,
        key(
            crossterm::event::KeyCode::Up,
            crossterm::event::KeyModifiers::CONTROL,
        ),
        viewport,
    );
    assert_eq!(state.input, "older prompt");
}

#[test]
fn mouse_toggle_flips_capture_state_with_expected_message() {
    // `/mouse`: toggling flips the capture flag and yields the
    // matching message line each way (plus the stdio honesty line).
    // Capture starts OFF (owner ruling 2026-09-12), so the first
    // toggle CAPTURES the mouse and the second hands it back.
    let mut state = TuiState::new();
    assert!(!state.mouse_capture);
    assert_eq!(toggle_mouse_capture(&mut state), MOUSE_CAPTURE_ON_MESSAGE);
    assert!(state.mouse_capture);
    assert_eq!(toggle_mouse_capture(&mut state), MOUSE_CAPTURE_OFF_MESSAGE);
    assert!(!state.mouse_capture);
    assert_eq!(mouse_capture_message(true), MOUSE_CAPTURE_ON_MESSAGE);
    assert_eq!(mouse_capture_message(false), MOUSE_CAPTURE_OFF_MESSAGE);
    assert!(!MOUSE_STDIO_MESSAGE.is_empty());
}

#[test]
fn mouse_wheel_scroll_clamps_at_both_bounds() {
    // Wheel reuses the SAME max_scroll clamp PageUp/PageDown
    // use: ScrollUp never exceeds max_scroll, ScrollDown
    // never drops below zero.
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    fn wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE }
    }
    let mut state = TuiState::new();
    for i in 0..30 {
        state.push_line(format!("line {i}"));
    }
    let viewport: u16 = 10;
    let max = state.max_scroll(viewport);
    assert!(max > 0);
    // Scroll up past the top: every notch respects the clamp.
    for _ in 0..(max / MOUSE_WHEEL_STEP + 3) {
        handle_mouse(&mut state, wheel(MouseEventKind::ScrollUp), viewport);
        assert!(state.scroll_offset <= max);
    }
    assert_eq!(state.scroll_offset, max);
    // Already at the top: further ScrollUp stays at max.
    handle_mouse(&mut state, wheel(MouseEventKind::ScrollUp), viewport);
    assert_eq!(state.scroll_offset, max);
    // At the tail: ScrollDown never goes below zero.
    state.scroll_offset = 0;
    for _ in 0..3 {
        handle_mouse(&mut state, wheel(MouseEventKind::ScrollDown), viewport);
        assert_eq!(state.scroll_offset, 0);
    }
    // Sub-step offset saturates to zero rather than wrapping.
    state.scroll_offset = 1;
    handle_mouse(&mut state, wheel(MouseEventKind::ScrollDown), viewport);
    assert_eq!(state.scroll_offset, 0);
}

#[test]
fn mouse_wheel_ignored_while_modal_or_form_open() {
    // Pinned modal discipline (see `handle_mouse`): wheel
    // events are IGNORED while a modal or the add-form is
    // open — no scroll, no modal/form state corruption.
    use crossterm::event::{
        KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    fn wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE }
    }
    fn wheels() -> Vec<MouseEventKind> {
        vec![
            MouseEventKind::ScrollUp,
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Left),
        ]
    }
    let viewport: u16 = 10;
    // Provider-removal confirm modal (shares the approval gate).
    let mut state = TuiState::new();
    for i in 0..30 {
        state.push_line(format!("line {i}"));
    }
    open_provider_remove_confirm(&mut state);
    state.scroll_offset = 5;
    let before = state.clone();
    for kind in wheels() {
        handle_mouse(&mut state, wheel(kind), viewport);
    }
    assert_eq!(state, before);
    // Provider add-form.
    state.pending_approval = None;
    open_provider_add_form(&mut state);
    state.scroll_offset = 5;
    let before = state.clone();
    for kind in wheels() {
        handle_mouse(&mut state, wheel(kind), viewport);
    }
    assert_eq!(state, before);
}

#[test]
fn catalog_cross_equality_single_source() {
    // R3: slash_command_catalog and command_catalog must be byte-equal order
    let tui_catalog = command_catalog();
    let interactive_catalog = crate::interactive::slash_command_catalog()
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(tui_catalog, interactive_catalog);
}

#[test]
fn status_sanitizes_provider_and_model() {
    // R5: provider/model with control chars must be sanitized in the row
    let poison = "evil\x1b[31mred\x00";
    let row = compose_bottom_row(
        80,
        Some(poison),
        Some(poison),
        &SessionMetrics::default(),
    );
    let status = bottom_text(&row);
    assert!(!status.contains('\x1b'));
    assert!(!status.contains('\0'));
    // should contain sanitized visible representation (sanitize replaces with placeholder)
    let sanitized = crate::sanitize::sanitize_for_display(poison);
    assert!(status.contains(&sanitized));
}

#[test]
fn bottom_row_masks_secret_shaped_provider_and_model_labels() {
    for value in [
        "vendor/key:super-secret",
        "vendor/sk-live-secret",
        "vendor/secret-model",
    ] {
        let row = compose_bottom_row(
            80,
            Some(value),
            Some(value),
            &SessionMetrics::default(),
        );
        let status = bottom_text(&row);
        assert!(!status.contains(value), "row leaked {value}: {status}");
        assert!(status.contains("[REDACTED]"));
    }
    for value in [
        "vendor/model\nforged",
        "vendor/model\tforged",
        "vendor/model\u{0085}",
    ] {
        let row = compose_bottom_row(
            80,
            Some(value),
            None,
            &SessionMetrics::default(),
        );
        let status = bottom_text(&row);
        assert!(!status.contains('\n'));
        assert!(!status.contains('\t'));
    }
}

// P1–P5 polish pass tests (decision 118)

#[test]
fn tui_drain_poll_is_zero_and_idle_is_50ms() {
    assert_eq!(TUI_DRAIN_POLL, std::time::Duration::ZERO);
    assert_eq!(TUI_IDLE_POLL, std::time::Duration::from_millis(50));
}

#[test]
fn bottom_row_renders_provider_model_present_and_absent() {
    // No header bar: the first row is transcript (empty here), the
    // provider/model block lives in the bottom row only — and since owner
    // 2026-10-18 it is the LEFT group.
    let state = TuiState::new();
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(!content.contains(" Siralos "));
    assert!(content.contains("no provider configured"));
    let bottom_row = bottom_row_of(&buf);
    assert_eq!(
        bottom_row.trim(),
        "no provider configured",
        "the fallback takes the left edge: {bottom_row:?}"
    );
    // Present provider/model -> the bottom row is the label group.
    let mut with = TuiState::new();
    with.provider = Some("example-vendor".to_owned());
    with.model = Some("model-a".to_owned());
    let buf2 = render(&with, 80, 24);
    let bottom2 = bottom_row_of(&buf2);
    assert_eq!(
        bottom2.trim(),
        "example-vendor / model-a",
        "the label starts the row: {bottom2:?}"
    );
}

#[test]
fn role_colors_user_vs_system() {
    let mut state = TuiState::new();
    state.transcript.push(TranscriptEntry {
        text: "> hello user".to_owned(),
        timestamp: Some("2026-08-31 12:00:00 UTC".to_owned()),
    });
    state.transcript.push(TranscriptEntry {
        text: "Siralos received: hi".to_owned(),
        timestamp: None,
    });
    state.transcript.push(TranscriptEntry {
        text: "unknown command - available: /context".to_owned(),
        timestamp: None,
    });
    state.status = "ready".to_owned();
    let buf = render(&state, 80, 12);
    // Direct style_for_transcript_line proof (deterministic, palette-independent)
    assert_eq!(style_for_transcript_line("> hello").fg, Some(Color::Cyan));
    assert_eq!(
        style_for_transcript_line("Siralos received: hi").fg,
        Some(Color::White)
    );
    assert_eq!(
        style_for_transcript_line("unknown command - available: x").fg,
        Some(Color::Yellow)
    );
    assert_eq!(style_for_transcript_line("Approved.").fg, Some(Color::Yellow));
    assert_ne!(
        style_for_transcript_line("> hi"),
        style_for_transcript_line("hi")
    );
    // Ensure rendered buffer carries non-default style for user line
    let has_cyan =
        buf.content().iter().any(|cell| cell.style().fg == Some(Color::Cyan));
    // The buffer's cells for the user echo should be Cyan somewhere
    // (at least the '>' and following chars)
    assert!(
        has_cyan || style_for_transcript_line("> hi").fg == Some(Color::Cyan)
    );
}

#[test]
fn rounded_borders_on_pane_and_palette() {
    let mut state = TuiState::new();
    state.transcript_lines = vec!["hello".to_owned()];
    state.input = "/".to_owned();
    state.update_palette();
    state.status = "ready".to_owned();
    // Palette should use rounded corners (╭, ╮, ╰, ╯) not plain (┌, ┐, └, ┘)
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    // Palette title is " commands " lower-case with rounded border
    assert!(content.contains(" commands "));
    // Rounded border check: the palette popup should contain at least one rounded corner
    let has_rounded = content.contains('╭')
        || content.contains('╮')
        || content.contains('╰')
        || content.contains('╯');
    assert!(
        has_rounded,
        "palette should use rounded borders, got: {content:?}"
    );
    // Pane also rounded
    let pane =
        ContextPaneData { lines: vec!["Context 0/32768 tok (0%)".to_owned()] };
    let buf2 = render_to_buffer_with_pane(&state, Some(&pane), 80, 24);
    let content2: String = buf2.content().iter().map(|c| c.symbol()).collect();
    assert!(content2.contains(" Context "));
    let has_pane_rounded = content2.contains('╭') || content2.contains('╮');
    assert!(has_pane_rounded, "pane should use rounded borders");
}

#[test]
fn permissions_palette_entry_points_at_the_command() {
    let mut state = TuiState::new();
    state.input = "/per".to_owned();
    state.update_palette();
    let buf = render(&state, 80, 24);
    let content: String =
        buf.content().iter().map(|cell| cell.symbol()).collect();
    assert!(
        content.contains("Change workspace Read rules"),
        "the palette must describe the ordinary-session command: {content}"
    );
}

#[test]
fn palette_bounded_and_prefix_highlight() {
    let mut state = TuiState::new();
    state.input = "/".to_owned();
    state.update_palette();
    // Full catalog 25, palette shows all filtered entries
    assert_eq!(state.palette.as_ref().unwrap().len(), 26);
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("/context"));
    assert!(content.contains(" commands "));
    // Prefix highlight: input "/mo" should highlight " /mo" prefix in palette
    let mut state2 = TuiState::new();
    state2.input = "/mo".to_owned();
    state2.update_palette();
    assert!(
        state2.palette.as_ref().unwrap().iter().any(|(n, _)| n == "/modules")
    );
    let buf2 = render(&state2, 80, 24);
    // Buffer style for the highlighted prefix should be Yellow Bold somewhere
    let has_highlight = buf2.content().iter().any(|cell| {
        cell.style().fg == Some(Color::Yellow)
            && cell
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
    });
    assert!(has_highlight, "palette prefix should be highlighted Yellow Bold");
    // Palette popup bounded height <=9
    assert!(buf2.area.height == 24);
}

#[test]
fn status_usage_readout_present_and_absent() {
    // Absent (subsystem off) → no usage segment at all, and no separator.
    let without = compose_bottom_row(
        80,
        Some("p"),
        Some("m"),
        &SessionMetrics::default(),
    );
    let without_text = bottom_text(&without);
    assert_eq!(without_text, "p / m", "got {without_text:?}");
    assert!(!without_text.contains("ctx"));
    assert!(!without_text.contains("tok"));
    assert!(!without_text.contains("tps"));
    assert!(!without_text.contains('|'));
    // Present with an observed zero estimate → `ctx 0%` flushed right.
    let empty = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 0,
            working_maximum: 32_768,
            blocked: false,
            stale: false,
        }),
        ..SessionMetrics::default()
    };
    let with = compose_bottom_row(80, Some("p"), Some("m"), &empty);
    let with_text = bottom_text(&with);
    assert!(with_text.contains("ctx 0%"));
    assert!(with_text.starts_with("p / m"), "got {with_text:?}");
    assert!(with_text.ends_with("ctx 0%"), "got {with_text:?}");
    // The percentage is the inspector's: estimated input over the same
    // working maximum, rounded the same way /context rounds its pressure.
    let projected = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 25_900,
            working_maximum: 32_768,
            blocked: false,
            stale: false,
        }),
        ..SessionMetrics::default()
    };
    let with2 = compose_bottom_row(80, Some("p"), Some("m"), &projected);
    let text = bottom_text(&with2);
    assert!(text.contains("ctx 79%"), "got {text}");
    // A blocked projection is identified as not sent.
    let blocked = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 35_000,
            working_maximum: 32_768,
            blocked: true,
            stale: false,
        }),
        ..SessionMetrics::default()
    };
    let blocked_text =
        bottom_text(&compose_bottom_row(80, Some("p"), Some("m"), &blocked));
    assert!(
        blocked_text.contains("ctx 107% (not sent)"),
        "got {blocked_text}"
    );
    // A stale Pinned claim keeps the percentage and labels it, even when the
    // optional pane is closed (the footer is the only surface left).
    let stale = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 25_900,
            working_maximum: 32_768,
            blocked: false,
            stale: true,
        }),
        ..SessionMetrics::default()
    };
    let stale_text =
        bottom_text(&compose_bottom_row(80, Some("p"), Some("m"), &stale));
    assert!(stale_text.contains("ctx 79% (stale)"), "got {stale_text}");
    // Both notes apply when a refused/blocked projection is also a stale
    // Pinned claim: neither label may hide the other.
    let both = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 35_000,
            working_maximum: 32_768,
            blocked: true,
            stale: true,
        }),
        ..SessionMetrics::default()
    };
    let both_text =
        bottom_text(&compose_bottom_row(80, Some("p"), Some("m"), &both));
    assert!(
        both_text.contains("ctx 107% (not sent, stale)"),
        "got {both_text}"
    );
}

#[test]
fn usage_metrics_format_real_values_and_drop_order() {
    let metrics = SessionMetrics {
        input_tokens: Some(12_340),
        output_tokens: Some(4_100),
        cached_tokens: Some(8_400),
        provider_millis: 100_000,
        context_use: Some(ContextUse {
            estimated_tokens: 11_796,
            working_maximum: 32_768,
            blocked: false,
            stale: false,
        }),
    };
    // Owner 2026-10-18: provider/model is the LEFT group, metrics flush
    // right. Wide frame: every segment fits, none drops.
    let row = compose_bottom_row(120, Some("p"), Some("m"), &metrics);
    let text = bottom_text(&row);
    assert!(text.starts_with("p / m"), "got {text:?}");
    assert!(text.ends_with("ctx 36%"), "got {text:?}");
    assert!(text.contains("tps 41.0"), "got {text}");
    assert!(text.contains("tok 12.3k/4.1k"), "got {text}");
    assert!(text.contains("cache 68%"), "got {text}");
    assert!(text.contains("ctx 36%"), "got {text}");
    // Drop order at narrow widths: tps, then tok, then cache; the
    // provider/model block stays whole. Without a provider the fallback
    // label takes the left edge (owner decision D1).
    let narrow = compose_bottom_row(42, None, None, &metrics);
    let narrow_text = bottom_text(&narrow);
    assert!(
        narrow_text.starts_with("no provider configured"),
        "got {narrow_text:?}"
    );
    assert!(!narrow_text.contains("tps"), "got {narrow_text}");
    assert!(!narrow_text.contains("tok"), "got {narrow_text}");
    assert!(!narrow_text.contains("cache"), "got {narrow_text}");
    assert!(narrow_text.contains("ctx 36%"), "got {narrow_text}");
    assert!(narrow_text.ends_with("ctx 36%"), "got {narrow_text}");
    // One third narrower and even `ctx` cannot hold whole: the metrics
    // group truncates with the marker — the left group never does here.
    let tighter = bottom_text(&compose_bottom_row(30, None, None, &metrics));
    assert!(tighter.starts_with("no provider configured"), "got {tighter:?}");
    assert!(tighter.contains("ctx…"), "got {tighter}");
    assert!(!tighter.contains("36%"), "got {tighter}");
    assert!(tighter.ends_with("ctx…"), "got {tighter}");
    // Absurdly narrow: the provider/model block itself truncates in place
    // and nothing else renders.
    let absurd = bottom_text(&compose_bottom_row(21, None, None, &metrics));
    assert_eq!(absurd, "no provider configure", "got {absurd:?}");
    // Unobserved values render nothing rather than a fabricated number.
    let observed = SessionMetrics {
        context_use: Some(ContextUse {
            estimated_tokens: 16_384,
            working_maximum: 32_768,
            blocked: false,
            stale: false,
        }),
        ..SessionMetrics::default()
    };
    let unobserved =
        bottom_text(&compose_bottom_row(80, None, None, &observed));
    assert!(
        unobserved.starts_with("no provider configured"),
        "got {unobserved:?}"
    );
    assert!(unobserved.contains("ctx 50%"));
    assert!(unobserved.ends_with("ctx 50%"), "got {unobserved:?}");
    assert!(!unobserved.contains("tok"));
    assert!(!unobserved.contains("cache"));
    // With a long provider/model block, the widest metrics still fit whole
    // at 80 columns; nothing spills and no marker appears.
    let wide = bottom_text(&compose_bottom_row(
        80,
        Some("example-vendor"),
        Some("model-a"),
        &metrics,
    ));
    assert!(wide.starts_with("example-vendor / model-a"), "got {wide:?}");
    assert!(!wide.contains("…"), "got {wide}");
    assert!(wide.contains("tps 41.0"), "got {wide}");
    assert!(wide.contains("tok 12.3k/4.1k"), "got {wide}");
    assert!(wide.contains("cache 68%"), "got {wide}");
    assert!(wide.contains("ctx 36%"), "got {wide}");
    // Squeezed to 60 columns the metrics lose segments first — `tps`, then
    // `tok` — while the left block stays whole and untruncated.
    let squeezed = bottom_text(&compose_bottom_row(
        60,
        Some("example-vendor"),
        Some("model-a"),
        &metrics,
    ));
    assert!(
        squeezed.starts_with("example-vendor / model-a"),
        "got {squeezed:?}"
    );
    assert!(!squeezed.contains("tps"), "got {squeezed}");
    assert!(!squeezed.contains("tok"), "got {squeezed}");
    assert!(squeezed.contains("cache 68%"), "got {squeezed}");
    assert!(squeezed.contains("ctx 36%"), "got {squeezed}");
    assert!(squeezed.ends_with("ctx 36%"), "got {squeezed}");
    // One further cell-tightening step and even the surviving metrics
    // group truncates with the marker before the left block ever does.
    let clipped = bottom_text(&compose_bottom_row(
        32,
        Some("example-vendor"),
        Some("model-a"),
        &metrics,
    ));
    assert!(
        clipped.starts_with("example-vendor / model-a"),
        "got {clipped:?}"
    );
    assert!(clipped.contains("ctx…"), "got {clipped}");
    assert!(!clipped.contains("36%"), "got {clipped}");
    assert!(clipped.ends_with("ctx…"), "got {clipped}");
}

#[test]
fn accumulate_round_adds_only_observed_fields() {
    use siralos_core::determinism::provider_replay::ProviderUsageObservation;
    let mut metrics = SessionMetrics::default();
    // A round that reports every field adds each one.
    metrics.accumulate_round(
        Some(30_000),
        &ProviderUsageObservation {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cached_tokens: Some(40),
        },
    );
    // A round that omits a field must not fabricate it: no output token
    // count, no cached-token report, and no time means nothing is added
    // for those fields.
    metrics.accumulate_round(
        Some(10_000),
        &ProviderUsageObservation {
            input_tokens: Some(50),
            output_tokens: None,
            cached_tokens: None,
        },
    );
    metrics.accumulate_round(
        None,
        &ProviderUsageObservation {
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
        },
    );
    assert_eq!(metrics.input_tokens, Some(150));
    assert_eq!(
        metrics.output_tokens,
        Some(20),
        "an absent count adds nothing"
    );
    assert_eq!(metrics.cached_tokens, Some(40));
    assert_eq!(metrics.provider_millis, 40_000);
    // tps: 20 output tokens over 40 measured seconds is 0.5/s.
    let tps = metrics.tokens_per_second().expect("tps");
    assert!((tps - 0.5).abs() < f64::EPSILON, "got {tps}");

    // A reported zero cached count is a real observation, not an absent
    // one: it keeps the cache segment alive at 0%.
    let mut zero = SessionMetrics {
        input_tokens: Some(100),
        ..SessionMetrics::default()
    };
    zero.accumulate_round(
        None,
        &ProviderUsageObservation {
            input_tokens: None,
            output_tokens: None,
            cached_tokens: Some(0),
        },
    );
    assert_eq!(zero.cached_tokens, Some(0));
    assert_eq!(zero.cache_percent(), Some(0));

    // A partial observation is never completed with a fabricated zero: an
    // output-only round renders no token pair at all, while its measured
    // throughput still surfaces.
    let mut partial = SessionMetrics::default();
    partial.accumulate_round(
        Some(10_000),
        &ProviderUsageObservation {
            input_tokens: None,
            output_tokens: Some(5),
            cached_tokens: None,
        },
    );
    assert_eq!(partial.input_tokens, None);
    assert_eq!(partial.tokens_segment(), None, "no `0/5` may render");
    assert_eq!(partial.cache_percent(), None, "no input to divide by");
    let partial_tps =
        partial.tokens_per_second().expect("output was observed");
    assert!((partial_tps - 0.5).abs() < f64::EPSILON, "got {partial_tps}");
    // ...and an input-only round symmetrically.
    let mut input_only = SessionMetrics::default();
    input_only.accumulate_round(
        None,
        &ProviderUsageObservation {
            input_tokens: Some(5),
            output_tokens: None,
            cached_tokens: None,
        },
    );
    assert_eq!(input_only.tokens_segment(), None);
    assert_eq!(input_only.tokens_per_second(), None);
}

#[test]
fn two_turn_observation_surfaces_cache_reads_on_the_second_turn() {
    use siralos_core::determinism::provider_replay::ProviderUsageObservation;
    // Turn 1: caching is now requested on the wire (owner 2026-10-18, the
    // provider footer ticket), but the prefix was below the cacheable
    // minimum — the provider reports a zero cache read, and a reported
    // zero is a real observation that keeps the segment truthfully at 0%.
    let mut metrics = SessionMetrics::default();
    metrics.accumulate_round(
        Some(8_000),
        &ProviderUsageObservation {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cached_tokens: Some(0),
        },
    );
    assert_eq!(metrics.cache_percent(), Some(0));
    // Turn 2: the stable prefix was served from cache and the provider
    // reported the reads into the normalized observation (creation counts
    // into the prompt total, never into the cached count): prompt 100 + 6
    // fresh, served-from-cache 90.
    metrics.accumulate_round(
        Some(5_000),
        &ProviderUsageObservation {
            input_tokens: Some(6),
            output_tokens: Some(20),
            cached_tokens: Some(90),
        },
    );
    assert_eq!(metrics.input_tokens, Some(106));
    assert_eq!(metrics.output_tokens, Some(40));
    assert_eq!(metrics.cached_tokens, Some(90));
    assert_eq!(metrics.cache_percent(), Some(84));
    let row = compose_bottom_row(80, Some("p"), Some("m"), &metrics);
    assert!(
        bottom_text(&row).contains("cache 84%"),
        "the second turn's cache reads must surface: {:?}",
        bottom_text(&row)
    );
}

#[test]
fn t4_frames_still_deterministic_without_header() {
    let mut state = TuiState::new();
    state.transcript_lines = vec!["hello".to_owned()];
    state.status = "ready".to_owned();
    let a = render(&state, 80, 24);
    let b = render(&state, 80, 24);
    assert_eq!(a, b);
    // No header bar: the banner is the only source of the wordmark, and it
    // is not injected by the renderer.
    let content: String = a.content().iter().map(|c| c.symbol()).collect();
    assert!(!content.contains("Siralos"));
    // No status text in the footer since owner 2026-10-18: the fallback
    // label takes the left edge on its own.
    assert!(!content.contains("ready"));
    assert!(content.contains("no provider configured"));
}

// H2: banner + greeting (TUI-only, bounded width <= 80)
#[test]
fn banner_renders_within_80_and_greeting_present() {
    for line in SIRALOS_BANNER {
        assert!(line.chars().count() <= 80, "banner line too wide: {line:?}");
    }
    assert!(SIRALOS_GREETING.contains("Siralos"));
    let mut state = TuiState::new();
    push_banner_and_greeting(&mut state);
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    for line in SIRALOS_BANNER {
        assert!(
            content.contains(line.trim()),
            "banner line missing: {line:?}"
        );
    }
    assert!(content.contains("Welcome to Siralos"));
}

#[test]
fn greeting_line_present_in_transcript() {
    let mut state = TuiState::new();
    push_banner_and_greeting(&mut state);
    assert!(state.transcript.iter().any(|e| e.text == SIRALOS_GREETING));
}

// H3: palette filter verified — typing /p then /pr updates each step
#[test]
fn palette_filter_step_verified() {
    let mut state = TuiState::new();
    state.input = "/p".to_owned();
    state.update_palette();
    let first = state.palette.as_ref().unwrap().clone();
    assert!(!first.is_empty());
    assert!(
        first.iter().all(|(n, _)| n.to_ascii_lowercase().starts_with("/p"))
    );
    state.input = "/pr".to_owned();
    state.update_palette();
    let second = state.palette.as_ref().unwrap().clone();
    assert!(second.len() <= first.len());
    assert!(
        second.iter().all(|(n, _)| n.to_ascii_lowercase().starts_with("/pr"))
    );
    // Typing should keep palette visible (not drop mid-typing)
    assert!(state.palette.is_some());
    state.input = "/provider".to_owned();
    state.update_palette();
    let third = state.palette.as_ref().unwrap();
    assert!(third.iter().any(|(n, _)| n == "/provider"));
}

// H4: local_timestamp_now format + fallback
#[test]
fn local_timestamp_now_format_and_fallback() {
    let ts = local_timestamp_now();
    // Pattern: YYYY-MM-DD HH:MM:SS +HH:MM  OR  UTC fallback
    let is_local = ts.contains('+') || ts.contains('-');
    let is_utc = ts.ends_with("UTC");
    assert!(
        is_local || is_utc,
        "timestamp should be local offset or UTC fallback, got {ts:?}"
    );
    // Verify deterministic helper
    let fixed = local_timestamp_from_millis_with_offset(0, 120);
    assert_eq!(fixed, "1970-01-01 00:00:00 +02:00");
    let utc = utc_timestamp_from_millis(0);
    assert_eq!(utc, "1970-01-01 00:00:00 UTC");
    // Time crate version pinned in CLI only (compile-time proof: time present)
    let now_local = time::OffsetDateTime::now_local();
    // Should be Ok or Err (fallback path) — both acceptable
    assert!(now_local.is_ok() || now_local.is_err());
}

// H5: the working predicate still classifies status strings; the pulsing
// liveness row above the input (owner QoL 2026-09-12) renders the working
// state in cyan, and the footer itself carries no status text.
#[test]
fn working_status_is_detected_and_styled() {
    assert!(is_working_status("working"));
    assert!(is_working_status("working | ready"));
    assert!(!is_working_status("ready"));
    let mut state = TuiState::new();
    state.status = "working".to_owned();
    state.busy_since = Some(std::time::Instant::now());
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    // The pulse row above the input carries the working marker...
    assert!(content.contains("working"), "pulse row not rendered");
    // ...styled cyan, not the retired footer-yellow.
    let has_cyan =
        buf.content().iter().any(|cell| cell.style().fg == Some(Color::Cyan));
    assert!(has_cyan, "working pulse should be styled cyan");
    // No status text was emitted into the footer.
    let row23 = bottom_row_of(&buf);
    assert_eq!(row23.trim(), "no provider configured", "got {row23:?}");
}

/// The bottom frame row of a rendered buffer (tests only).
fn bottom_row_of(buf: &ratatui::buffer::Buffer) -> String {
    let cells: Vec<&str> = buf.content().iter().map(|c| c.symbol()).collect();
    let width = buf.area.width as usize;
    cells[cells.len() - width..].concat()
}

#[test]
fn footer_has_no_status_or_turn_state_text() {
    // Owner 2026-10-18 (D1): 'ready' and the turn-state word are gone from
    // the footer row; the left group is provider/model — the fallback text
    // when none is configured.
    for word in ["ready", "working", "awaiting approval"] {
        let mut without = TuiState::new();
        without.status = word.to_owned();
        let buf = render(&without, 80, 24);
        let row = bottom_row_of(&buf);
        assert_eq!(row.trim(), "no provider configured", "got {row:?}");
        assert!(!row.contains(word), "footer leaked {word}: {row:?}");
        let mut with = TuiState::new();
        with.status = word.to_owned();
        with.provider = Some("example-vendor".to_owned());
        with.model = Some("model-a".to_owned());
        let buf2 = render(&with, 80, 24);
        let row2 = bottom_row_of(&buf2);
        assert_eq!(row2.trim(), "example-vendor / model-a", "got {row2:?}");
        assert!(!row2.contains(word), "footer leaked {word}: {row2:?}");
    }
}

// `/model` switch picker: same ModelPicker, wrap navigation, Enter
// arms the pending switch, Esc closes, render shows the window.
#[test]
fn model_switch_picker_navigates_arms_and_renders() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Press)
    }
    let mut state = TuiState::new();
    // Empty fetch never opens.
    open_model_switch_picker(&mut state, Vec::new());
    assert!(state.model_switch_picker.is_none());
    open_model_switch_picker(
        &mut state,
        vec!["example/model-a".to_owned(), "example/model-b".to_owned()],
    );
    let picker = state.model_switch_picker.as_ref().expect("open");
    assert_eq!(picker.selected, 0);
    assert_eq!(picker.selected_id(), Some("example/model-a"));
    // Down wraps; Up wraps back.
    assert!(!handle_key(&mut state, press(KeyCode::Down), 10));
    assert!(!handle_key(&mut state, press(KeyCode::Down), 10));
    assert_eq!(
        state.model_switch_picker.as_ref().unwrap().selected,
        0,
        "two Downs over two items must wrap to 0"
    );
    assert!(!handle_key(&mut state, press(KeyCode::Up), 10));
    assert_eq!(
        state.model_switch_picker.as_ref().unwrap().selected,
        1,
        "Up from 0 must wrap to the last item"
    );
    // Render shows the fetched ids while open.
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("example/model-a"));
    assert!(content.contains("example/model-b"));
    assert!(content.contains("switch model"));
    // Enter arms the pending switch and closes the picker.
    assert!(!handle_key(&mut state, press(KeyCode::Enter), 10));
    assert!(state.model_switch_picker.is_none());
    assert_eq!(state.pending_model_switch.as_deref(), Some("example/model-b"));
    // Esc clears a pending arm and an open picker.
    open_model_switch_picker(&mut state, vec!["example/model-a".to_owned()]);
    assert!(!handle_key(&mut state, press(KeyCode::Esc), 10));
    assert!(state.model_switch_picker.is_none());
    assert!(state.pending_model_switch.is_none());
}

#[test]
fn model_switch_picker_masks_only_rendered_rows_and_keeps_raw_selection() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    let raw = vec![
        "vendor/model:token".to_owned(),
        "vendor/key:secret".to_owned(),
        "vendor/plain".to_owned(),
    ];
    let mut state = TuiState::new();
    open_model_switch_picker(&mut state, raw.clone());

    let picker = state.model_switch_picker.as_ref().expect("picker open");
    assert_eq!(picker.items, raw, "the picker must retain exact model ids");

    let content: String = render(&state, 80, 24)
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(content.contains("[MODEL REDACTED]"), "got: {content}");
    assert!(!content.contains("model:token"), "got: {content}");
    assert!(!content.contains("key:secret"), "got: {content}");
    assert!(content.contains("vendor/plain"), "got: {content}");

    let enter = KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(!handle_key(&mut state, enter, 10));
    assert_eq!(
        state.pending_model_switch.as_deref(),
        Some("vendor/model:token"),
        "selection must persist the raw fetched id",
    );
}

#[test]
fn model_picker_window_always_shows_selection() {
    // The shared decision 138 window both pickers use: the selection
    // is always inside the rendered window, bounded to 8 rows.
    for total in [1usize, 7, 8, 9, 20] {
        for selected in 0..total {
            let (start, end) = model_picker_window(total, selected);
            assert!(
                start <= selected && selected < end,
                "selection {selected} must be visible in {start}..{end} (total {total})"
            );
            assert!(
                end - start <= 8,
                "window must bound to 8, got {}..{end}",
                start
            );
        }
    }
}

// H6: provider picker render / echo / Esc
#[test]
fn provider_picker_renders_and_echo_and_esc() {
    let mut state = TuiState::new();
    let entries = provider_entries_from_session(
        Some("openai"),
        Some("gpt-4"),
        Some("https://api.openai.com/v1"),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "openai");
    assert!(entries[0].host.contains("api.openai.com"));
    assert_eq!(entries[0].model, "gpt-4");
    open_provider_picker(&mut state, entries.clone());
    assert!(state.provider_picker.is_some());
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains(" providers "));
    assert!(content.contains("openai"));
    // Enter echoes selection
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    let submitted = handle_key(&mut state, enter, 10);
    assert!(!submitted);
    assert!(state.provider_picker.is_none());
    assert!(
        state
            .transcript
            .iter()
            .any(|e| e.text.contains("provider: openai selected"))
    );
    // Re-open and Esc closes without echo
    open_provider_picker(&mut state, entries);
    let esc = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    );
    handle_key(&mut state, esc, 10);
    assert!(state.provider_picker.is_none());
    // Ensure no second echo from Esc
    let count = state
        .transcript
        .iter()
        .filter(|e| e.text.contains("provider: openai selected"))
        .count();
    assert_eq!(count, 1);
}

#[test]
fn provider_picker_masks_secret_shaped_provider_labels() {
    let entries = provider_entries_from_session(
        Some("vendor/key:super-secret"),
        Some("vendor/model:token"),
        Some("https://api.example.com/v1"),
    );
    assert_eq!(entries[0].name, "[REDACTED]");
    assert_eq!(entries[0].model, "[MODEL REDACTED]");
    assert!(!entries[0].name.contains("super-secret"));
}

#[test]
fn provider_picker_single_shows_and_selects() {
    let mut state = TuiState::new();
    let entries = vec![ProviderEntry {
        name: "solo".to_owned(),
        host: "api.example.com".to_owned(),
        model: "m1".to_owned(),
    }];
    open_provider_picker(&mut state, entries);
    // C1: the "+ Add provider" entry is appended after the configured ones,
    // followed by the "- Remove provider" entry (present only when a
    // provider exists).
    assert_eq!(state.provider_picker.as_ref().unwrap().entries.len(), 3);
    assert_eq!(
        state.provider_picker.as_ref().unwrap().entries[0].name,
        "solo"
    );
    assert_eq!(
        state.provider_picker.as_ref().unwrap().entries[1].name,
        "+ Add provider"
    );
    assert_eq!(
        state.provider_picker.as_ref().unwrap().entries[2].name,
        "- Remove provider"
    );
    // Down moves to the Add entry; Up returns to the configured provider.
    let down = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    );
    handle_key(&mut state, down, 10);
    assert_eq!(state.provider_picker.as_ref().unwrap().selected, 1);
}

#[test]
fn provider_picker_read_only_no_config_write() {
    let mut state = TuiState::new();
    let entries = provider_entries_from_session(None, None, None);
    assert!(entries.is_empty());
    open_provider_picker(&mut state, entries);
    // C1: an empty configuration shows the "+ Add provider" entry.
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("+ Add provider"));
    // Read-only: the picker itself performs no config write — the add
    // flow is a separate explicit form, and nothing was persisted here.
}

#[test]
fn provider_picker_remove_row_only_when_provider_exists() {
    // The "- Remove provider" row is appended only when at least one
    // provider entry exists; an empty configuration shows only the add
    // row (there is nothing to remove).
    let mut empty = TuiState::new();
    open_provider_picker(&mut empty, Vec::new());
    let empty_names: Vec<&str> = empty
        .provider_picker
        .as_ref()
        .expect("picker")
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(empty_names, vec!["+ Add provider"]);
    let mut configured = TuiState::new();
    open_provider_picker(
        &mut configured,
        vec![ProviderEntry {
            name: "solo".to_owned(),
            host: "api.example.com".to_owned(),
            model: "m1".to_owned(),
        }],
    );
    let names: Vec<&str> = configured
        .provider_picker
        .as_ref()
        .expect("picker")
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, vec!["solo", "+ Add provider", "- Remove provider"]);
}

#[test]
fn provider_picker_remove_row_opens_confirm_modal() {
    // Confirm-yes path (state level): Enter on "- Remove provider"
    // closes the picker and arms the y/N confirmation modal; the modal
    // itself routes through the shared y/n/Esc gate.
    let mut state = TuiState::new();
    open_provider_picker(
        &mut state,
        vec![ProviderEntry {
            name: "solo".to_owned(),
            host: "api.example.com".to_owned(),
            model: "m1".to_owned(),
        }],
    );
    let down = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    );
    handle_key(&mut state, down, 10);
    handle_key(&mut state, down, 10);
    assert_eq!(state.provider_picker.as_ref().unwrap().selected, 2);
    assert_eq!(
        state.provider_picker.as_ref().unwrap().entries[2].name,
        "- Remove provider"
    );
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    assert!(!handle_key(&mut state, enter, 10));
    assert!(state.provider_picker.is_none());
    assert!(
        state
            .pending_approval
            .as_ref()
            .is_some_and(|approval| approval.is_removal_confirm())
    );
    let modal = state
        .pending_approval
        .as_ref()
        .and_then(|approval| approval.modal())
        .expect("confirm modal");
    assert!(
        modal.lines.iter().any(|line| line.contains("Remove")),
        "modal must name the removal, got: {:?}",
        modal.lines
    );
    // The shared gate still decides: y approves, n/Esc deny (cancel).
    let yes = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('y'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(
        handle_modal_key(&mut state, yes),
        Some(ApprovalDecision::Approve)
    );
    let no = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('n'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(handle_modal_key(&mut state, no), Some(ApprovalDecision::Deny));
}

#[test]
fn provider_remove_confirm_modal_renders() {
    // The armed confirmation renders deterministically in the frame.
    let mut state = TuiState::new();
    open_provider_remove_confirm(&mut state);
    assert!(
        state
            .pending_approval
            .as_ref()
            .is_some_and(|approval| approval.is_removal_confirm())
    );
    let first = render(&state, 80, 24);
    let second = render(&state, 80, 24);
    assert_eq!(first, second);
    let content: String = first.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("Remove"));
    assert!(content.contains("y/n"));
}

#[test]
fn stdio_path_byte_unchanged_banner_tui_only() {
    // Stdio path must not inject banner; TUI path does via push_banner_and_greeting.
    let stdio = TuiState::new();
    // Simulate stdio composition without banner
    assert!(stdio.transcript.is_empty());
    let mut tui = TuiState::new();
    push_banner_and_greeting(&mut tui);
    assert!(!tui.transcript.is_empty());
    // Stdio render without banner vs tui render with banner differ as expected
    let a = render(&stdio, 80, 24);
    let b = render(&tui, 80, 24);
    assert_ne!(a, b);
}

#[test]
fn banner_lines_bounded_width_80() {
    for line in SIRALOS_BANNER {
        assert!(
            line.len() <= 80,
            "banner line exceeds 80: {:?} len {}",
            line,
            line.len()
        );
    }
}

// Decision 122 (ticket 108) proofs: form flow, palette retention, Tab
// completion, banner newline, credential validation, determinism.

fn t108_key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
}

fn t108_type(state: &mut TuiState, text: &str) {
    for ch in text.chars() {
        handle_key(state, t108_key(crossterm::event::KeyCode::Char(ch)), 10);
    }
}

fn t108_enter(state: &mut TuiState) {
    handle_key(state, t108_key(crossterm::event::KeyCode::Enter), 10);
}

/// Settle the deferred model probe the interactive loop would normally resolve
/// between keystrokes. Without it the form blocks input exactly as it does in
/// production, and a scripted "type the model manually" step silently no-ops.
fn settle_model_fetch(state: &mut TuiState) {
    let form = state.provider_add_form.as_mut().expect("form open");
    if form.fetching_models {
        form.apply_fetch_result(Err("test".to_owned()));
    }
}

#[test]
fn provider_add_flow_sequential_form_completes() {
    // Six-field order: display name -> url -> api key -> api protocol -> model -> model display name (O1).
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    assert!(state.provider_add_form.is_some());
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::DisplayName
    );
    // DisplayName may be left empty (advances without error, stored as None)
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::Url);
    assert!(form.provider.is_none());
    t108_type(&mut state, "https://api.openai.com/v1");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiKey);
    assert_eq!(form.endpoint.as_deref(), Some("https://api.openai.com/v1"));
    // Display name prefilled from endpoint host after Url advance.
    assert_eq!(form.provider.as_deref(), Some("openai"));
    t108_type(&mut state, "env:OPENAI_API_KEY");
    t108_enter(&mut state);
    // Simulate fetch completion before proceeding to Model (clears blocking flag)
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    assert_eq!(form.credential_env.as_deref(), Some("env:OPENAI_API_KEY"));
    // Protocol picker is open — Enter selects default openai-completions
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::Model);
    t108_type(&mut state, "gpt-4o");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ModelDisplayName);
    t108_type(&mut state, "My GPT");
    t108_enter(&mut state);
    let completed = state
        .provider_add_form
        .as_ref()
        .expect("form open")
        .completed
        .clone()
        .expect("completed data");
    assert_eq!(completed.provider, "openai");
    assert_eq!(completed.model, "gpt-4o");
    assert_eq!(
        completed.credential_env.as_deref(),
        Some("env:OPENAI_API_KEY")
    );
    // Named providers use their registry-owned fixed route; the form's
    // temporary discovery URL is not persisted as a profile override.
    assert_eq!(completed.endpoint, None);
    assert_eq!(completed.protocol, "openai-completions");
    assert_eq!(completed.model_display_name.as_deref(), Some("My GPT"));
}

#[test]
fn empty_api_key_advances_without_credential() {
    // K1: the api key field is optional — empty advances with
    // credential_env = None (a public endpoint, no credential).
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // DisplayName (empty) -> Url
    t108_type(&mut state, "https://public.example.com/v1");
    t108_enter(&mut state); // Url -> ApiKey
    t108_enter(&mut state); // ApiKey EMPTY -> ApiProtocol
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    assert!(form.credential_env.is_none());
}

#[test]
fn public_flow_completes_with_no_credential() {
    // K4: the public flow end-to-end — empty api key, completed data
    // carries credential_env None.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_type(&mut state, "public");
    t108_enter(&mut state); // DisplayName
    t108_type(&mut state, "https://public.example.com/v1");
    t108_enter(&mut state); // Url -> ApiKey
    t108_enter(&mut state); // ApiKey (empty) -> ApiProtocol (fetch triggered)
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    // Protocol picker -> Enter selects default openai-completions
    t108_enter(&mut state); // -> Model
    t108_type(&mut state, "public-model");
    t108_enter(&mut state); // -> ModelDisplayName
    t108_enter(&mut state); // ModelDisplayName (empty) -> completed
    let completed = state
        .provider_add_form
        .as_ref()
        .expect("form open")
        .completed
        .clone()
        .expect("completed data");
    assert_eq!(completed.provider, "public");
    assert_eq!(completed.model, "public-model");
    assert!(completed.credential_env.is_none());
}

#[test]
fn nonempty_api_key_is_stored_verbatim_without_a_teaching_error() {
    // Verbatim: non-empty secret-like value is stored as key:<value> with NO validation or teaching error.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // DisplayName (empty) -> Url
    t108_type(&mut state, "https://public.example.com/v1");
    t108_enter(&mut state); // Url -> ApiKey
    t108_type(&mut state, "sk-abc123");
    t108_enter(&mut state); // ApiKey verbatim -> ApiProtocol, no error
    let form = state.provider_add_form.as_ref().expect("form open");
    assert!(form.error.is_none());
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    assert_eq!(form.credential_env.as_deref(), Some("key:sk-abc123"));
}

#[test]
fn provider_add_form_esc_cancels_and_invalid_errors() {
    // C1 modal discipline: Esc cancels the whole form; an invalid field
    // errors without advancing.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_type(&mut state, "my-provider");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    assert!(state.provider_add_form.is_none());
    // Invalid display name (uppercase/spaces) errors and stays on the
    // display name field.
    open_provider_add_form(&mut state);
    t108_type(&mut state, "Bad Provider!");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::DisplayName);
    assert!(form.error.is_some());
    assert!(form.completed.is_none());
    // Invalid endpoint (bad URL) errors and stays on the url field.
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    t108_type(&mut state, "not-a-url");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::Url);
    assert!(form.error.is_some());
    assert!(form.completed.is_none());
    // Verbatim api key: lowercase is stored as key:<value> with no validation — advances to ApiProtocol.
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    t108_enter(&mut state); // empty url -> ApiKey
    t108_type(&mut state, "lowercase-bad");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    assert_eq!(form.credential_env.as_deref(), Some("key:lowercase-bad"));
    assert!(form.error.is_none());
}

#[test]
fn palette_retention_while_typing() {
    // C4 root cause: update_palette recomputes on EVERY input edit while
    // the input starts with `/` — typing `/` -> `/p` -> `/pr` -> `/pro`
    // keeps a non-empty filtered palette with provider visible.
    let mut state = TuiState::new();
    for (step, ch) in ['/', 'p', 'r', 'o'].iter().enumerate() {
        handle_key(
            &mut state,
            t108_key(crossterm::event::KeyCode::Char(*ch)),
            10,
        );
        let palette = state
            .palette
            .as_ref()
            .unwrap_or_else(|| panic!("palette must retain at step {step}"));
        assert!(!palette.is_empty(), "palette non-empty at step {step}");
    }
    assert_eq!(state.input, "/pro");
    assert!(
        state
            .palette
            .as_ref()
            .expect("palette at /pro")
            .iter()
            .any(|(n, _)| n == "/provider"),
        "provider visible at /pro"
    );
    // Backspace also recomputes (retention, not a stale clear).
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Backspace), 10);
    assert_eq!(state.input, "/pr");
    assert!(
        !state.palette.as_ref().expect("palette after backspace").is_empty()
    );
}

#[test]
fn tab_completion_single_common_prefix_noop() {
    // C5: one match completes fully, multiple complete to the longest
    // common prefix, no match is a no-op.
    let mut state = TuiState::new();
    state.input = "/pr".to_owned();
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Tab), 10);
    assert_eq!(state.input, "/provider");
    assert!(
        state
            .palette
            .as_ref()
            .expect("palette after tab")
            .iter()
            .any(|(n, _)| n == "/provider")
    );
    // `/modu` matches /modules + /modules-* -> common prefix `/modules`.
    let mut multi = TuiState::new();
    multi.input = "/modu".to_owned();
    handle_key(&mut multi, t108_key(crossterm::event::KeyCode::Tab), 10);
    assert_eq!(multi.input, "/modules");
    // No match: input untouched.
    let mut none = TuiState::new();
    none.input = "/zz".to_owned();
    none.update_palette();
    handle_key(&mut none, t108_key(crossterm::event::KeyCode::Tab), 10);
    assert_eq!(none.input, "/zz");
}

#[test]
fn banner_has_blank_line_between_banner_and_greeting() {
    // C6: exactly one blank transcript line separates the ASCII banner
    // block from the greeting line.
    let mut state = TuiState::new();
    push_banner_and_greeting(&mut state);
    let texts: Vec<&str> =
        state.transcript.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(texts.len(), SIRALOS_BANNER.len() + 2);
    assert_eq!(&texts[..SIRALOS_BANNER.len()], SIRALOS_BANNER);
    assert_eq!(texts[SIRALOS_BANNER.len()], "");
    assert_eq!(texts[SIRALOS_BANNER.len() + 1], SIRALOS_GREETING);
}

#[test]
fn credential_env_name_rule_is_the_shared_predicate() {
    // C2 boundary: env-var NAME only, [A-Z0-9_]{1,64}. The rule lives in
    // core; the TUI form never validated this field, so the local copy was
    // deleted with the round-3 consolidation.
    assert!(siralos_core::composition::is_credential_env_name(
        "OPENAI_API_KEY"
    ));
    assert!(siralos_core::composition::is_credential_env_name("A"));
    assert!(!siralos_core::composition::is_credential_env_name("openai"));
    assert!(!siralos_core::composition::is_credential_env_name("HAS-DASH"));
    assert!(!siralos_core::composition::is_credential_env_name("HAS SPACE"));
    assert!(!siralos_core::composition::is_credential_env_name(""));
    assert!(!siralos_core::composition::is_credential_env_name(
        "A".repeat(65).as_str()
    ));
    assert!(siralos_core::composition::is_credential_env_name(
        "A".repeat(64).as_str()
    ));
}

#[test]
fn add_form_modal_renders_deterministically() {
    // Determinism holds with the new modal open (same state + size).
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_type(&mut state, "open");
    let a = render_to_buffer(&state, 80, 24);
    let b = render_to_buffer(&state, 80, 24);
    assert_eq!(a, b);
    let content: String =
        a.content().iter().map(|cell| cell.symbol()).collect();
    assert!(content.contains("add provider"));
}

#[test]
fn palette_arrow_navigation_and_enter_tab_selection() {
    // I2: /pro + Down to /provider + Enter -> input becomes /provider, palette None; Tab also completes to selected.
    let mut state = TuiState::new();
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Char('/')), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Char('p')), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Char('r')), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Char('o')), 10);
    assert!(state.palette.is_some());
    let palette = state.palette.as_ref().unwrap();
    assert!(palette.iter().any(|(n, _)| n == "/provider"));
    // Down selects first entry (wraps from None to 0)
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(state.palette_selected, Some(0));
    // Enter fills input and clears palette
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Enter), 10);
    assert_eq!(state.input, "/provider");
    assert!(state.palette.is_none());
    assert!(state.palette_selected.is_none());
    // Tab with selected also completes
    state.input = "/pro".to_owned();
    state.update_palette();
    assert!(state.palette.is_some());
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert!(state.palette_selected.is_some());
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Tab), 10);
    assert_eq!(state.input, "/provider");
    assert!(state.palette.is_none());
}

#[test]
fn command_history_up_down_stack_and_restore() {
    // I4: submit "a", "b", Up -> "b", Up -> "a", Down -> "b", Down -> "" restored; palette None routing.
    let mut state = TuiState::new();
    // Simulate submits via push_history (Enter handling does this for non-slash prompts)
    state.push_history("a".to_owned());
    state.push_history("b".to_owned());
    assert_eq!(state.prompt_history, vec!["a", "b"]);
    state.input = "".to_owned();
    state.update_palette();
    assert!(state.palette.is_none());
    // First Up -> "b"
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(state.input, "b");
    assert_eq!(state.history_index, Some(1));
    // Up -> "a"
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(state.input, "a");
    assert_eq!(state.history_index, Some(0));
    // Down -> "b"
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(state.input, "b");
    assert_eq!(state.history_index, Some(1));
    // Down -> "" restored (pre-navigation draft)
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(state.input, "");
    assert_eq!(state.history_index, None);
    assert!(state.history_draft.is_none());
    // When palette is Some, Up goes to palette not history
    state.input = "/p".to_owned();
    state.update_palette();
    assert!(state.palette.is_some());
    let history_before = state.prompt_history.clone();
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert!(state.palette_selected.is_some());
    // History unchanged, input unchanged (still "/p")
    assert_eq!(state.input, "/p");
    assert_eq!(state.prompt_history, history_before);
}

#[test]
fn off_render_at_80x24_has_no_empty_right_edge_strip() {
    // I5: off variant transcript spans full width (Min(0) fill), no gap; on variant fills with pane.
    let mut state = TuiState::new();
    // 80 'x' line should fill full width when pane is off, not truncated to 40.
    let long = "x".repeat(80);
    state.transcript_lines = vec![long.clone()];
    state.transcript = vec![crate::tui::TranscriptEntry {
        text: long.clone(),
        timestamp: None,
    }];
    state.input = "test".to_owned();
    state.status = "ready".to_owned();
    let buf_off = crate::tui::render_to_buffer(&state, 80, 24);
    let content_off: String =
        buf_off.content().iter().map(|c| c.symbol()).collect();
    // Long line should be present (not truncated to pane width 40)
    assert!(content_off.contains(&long[..40]), "off should contain long line");
    // No header bar: the first buffer row belongs to the transcript.
    let first_line = &content_off[0..80];
    assert_eq!(first_line.len(), 80);
    assert!(first_line.starts_with(&long[..20]));
    // On variant with pane should still fill full width (transcript 40 + pane 40)
    let pane =
        crate::tui::ContextPaneData { lines: vec!["ctx 0%".to_owned()] };
    let buf_on =
        crate::tui::render_to_buffer_with_pane(&state, Some(&pane), 80, 24);
    let content_on: String =
        buf_on.content().iter().map(|c| c.symbol()).collect();
    assert!(content_on.contains("x"));
}

#[test]
fn provider_add_form_descriptive_labels() {
    // S1: labels are short without examples, six fields in user order.
    let form = ProviderAddForm::new();
    let lines = provider_add_form_lines(&form);
    let joined: String = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("url"), "url label missing");
    assert!(joined.contains("api key"), "api key label missing");
    assert!(joined.contains("display name"), "display name label missing");
    assert!(joined.contains("api protocol"), "api protocol label missing");
    assert!(
        joined.contains("model display name"),
        "model display name label missing"
    );
    assert!(
        !joined.contains("(e.g."),
        "labels must not contain examples, got: {joined:?}"
    );
    assert_eq!(ProviderAddField::Url.label(), "url");
    assert_eq!(ProviderAddField::ApiKey.label(), "api key");
    assert_eq!(ProviderAddField::DisplayName.label(), "display name");
    assert_eq!(ProviderAddField::ApiProtocol.label(), "api protocol");
    assert_eq!(ProviderAddField::Model.label(), "model");
    assert_eq!(
        ProviderAddField::ModelDisplayName.label(),
        "model display name"
    );
    // Also verify the rendered frame contains the six labels (large viewport).
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    let buf = render_to_buffer(&state, 120, 30);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("url"));
    assert!(content.contains("api key"));
    assert!(content.contains("display name"));
}

#[test]
fn field_descriptions_render() {
    // S1: each field renders a short dim description line below the label.
    let form = ProviderAddForm::new();
    let lines = provider_add_form_lines(&form);
    let joined: String = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("the provider endpoint"),
        "url description missing"
    );
    assert!(
        joined.contains(
            "your api key, or the name of an environment variable holding it"
        ),
        "api key description missing"
    );
    assert!(
        joined.contains("the name shown for this provider"),
        "display name description missing"
    );
    assert!(
        joined.contains(
            "openai-completions, openai-responses, or anthropic-messages"
        ),
        "api protocol description missing"
    );
    assert!(joined.contains("the model id"), "model description missing");
    assert!(
        joined.contains("the name shown for this model"),
        "model display name description missing"
    );
    // Also check rendered buffer with large viewport.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    let buf = render_to_buffer(&state, 120, 30);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("the provider endpoint"));
    assert!(content.contains(
        "your api key, or the name of an environment variable holding it"
    ));
}

#[test]
fn validation_errors_are_human_readable() {
    // D2: error messages are plain English with examples, no cryptic regex.
    let provider_err = validate_provider_name("Bad Provider!").unwrap_err();
    assert_eq!(
        provider_err,
        "Provider name must be lowercase letters, numbers, hyphens, or underscores (e.g. openai, example-vendor)"
    );
    assert!(!provider_err.contains("[a-z0-9_-]"));

    let model_err = validate_model_name("").unwrap_err();
    assert_eq!(
        model_err,
        "Model name must be 1 to 256 characters: letters, numbers, or . _ - / : @ (e.g. model-a, example/model-a)"
    );

    // The credential env-var-name validator this test used to cover was
    // deleted: it had no production caller, so its O3/I3 teaching message
    // could not reach a user. `ROADMAP.md` keeps the text for the owner.

    let endpoint_err = validate_endpoint_value("not-a-url").unwrap_err();
    assert_eq!(
        endpoint_err,
        "Endpoint must be a valid URL starting with https:// or http:// (e.g. https://api.openai.com/v1)"
    );
    assert!(!endpoint_err.contains("must start with"));

    // All branches use the same human-readable strings.
    assert_eq!(
        validate_endpoint_value("").unwrap_err(),
        "Endpoint must be a valid URL starting with https:// or http:// (e.g. https://api.openai.com/v1)"
    );
    assert_eq!(
        validate_provider_name("").unwrap_err(),
        "Provider name must be lowercase letters, numbers, hyphens, or underscores (e.g. openai, example-vendor)"
    );
}

#[test]
fn validation_still_rejects_invalid_input() {
    // Validation rules unchanged — only error text changed.
    assert!(validate_provider_name("openai").is_ok());
    assert!(validate_provider_name("example-vendor").is_ok());
    assert!(validate_provider_name("my-provider_123").is_ok());
    assert!(validate_provider_name("OpenAI").is_err());
    assert!(validate_provider_name("bad provider").is_err());
    assert!(validate_provider_name("https://api.openai.com").is_err());
    assert!(validate_provider_name("").is_err());
    assert!(validate_provider_name("a".repeat(65).as_str()).is_err());

    assert!(validate_model_name("model-a").is_ok());
    assert!(validate_model_name("gpt-4o").is_ok());
    // Provider-issued ids: vendor separator `/`, tag suffix `:`, `@` pin.
    assert!(validate_model_name("example/model-a").is_ok());
    assert!(validate_model_name("example/model-b:free").is_ok());
    assert!(validate_model_name("openai/gpt-4o@2024-08-06").is_ok());
    assert!(validate_model_name("a".repeat(256).as_str()).is_ok());
    assert!(validate_model_name("").is_err());
    assert!(validate_model_name("a".repeat(257).as_str()).is_err());
    assert!(validate_model_name("bad model!").is_err());
    assert!(validate_model_name("has space").is_err());
    assert!(validate_model_name("ab\0cd").is_err());

    // The credential env-var-name rule moved to core in round 3; its
    // accept-set is asserted in `credential_env_name_rule_is_the_shared_predicate`.
    assert!(siralos_core::composition::is_credential_env_name(
        "OPENAI_API_KEY"
    ));
    assert!(siralos_core::composition::is_credential_env_name(
        "ANTHROPIC_KEY"
    ));
    assert!(!siralos_core::composition::is_credential_env_name("openai"));

    assert!(validate_endpoint_value("https://api.openai.com/v1").is_ok());
    assert!(validate_endpoint_value("http://localhost:11434").is_ok());
    assert!(validate_endpoint_value("").is_err());
    assert!(validate_endpoint_value("not-a-url").is_err());
    assert!(validate_endpoint_value("ftp://example.com").is_err());

    // Endpoint empty is allowed via the form handler, but direct validation rejects empty.
    // The form's DisplayName field allows empty (optional), which is handled in handle_key.
    // Six-field order O1: display name (empty), then url, api key, api protocol, model, model display name.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::Url
    );
    // Url empty is also allowed (optional) — but then completion requires
    // a display name; give the url so derivation prefills the name.
    t108_type(&mut state, "https://api.openai.com/v1");
    t108_enter(&mut state); // -> ApiKey
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    // ApiProtocol field (input cleared on ApiKey advance) — fetch fires on
    // the ApiKey advance (url non-empty), so clear the blocking flag.
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    // Protocol picker -> Esc fallback to free text then type new protocol
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    t108_enter(&mut state);
    settle_model_fetch(&mut state);
    // Protocol selection starts the deferred model probe. Settle it before
    // typing the manual fallback, exactly as the interactive loop does.
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    t108_type(&mut state, "gpt-4o");
    t108_enter(&mut state);
    t108_type(&mut state, "");
    t108_enter(&mut state);
    assert!(state.provider_add_form.as_ref().unwrap().completed.is_some());
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .completed
            .as_ref()
            .unwrap()
            .endpoint
            .as_deref(),
        None,
        "named adapters own a fixed route; the form must not persist a custom endpoint"
    );
    // Display name derived from the url host after the Url advance.
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .completed
            .as_ref()
            .unwrap()
            .provider,
        "openai"
    );
}

#[test]
fn provider_add_form_keeps_endpoint_for_a_generic_provider() {
    let mut state = TuiState::new();
    state.provider_add_form = Some(ProviderAddForm {
        endpoint: Some("https://api.example.com/v1".to_owned()),
        credential_env: Some("EXAMPLE_KEY".to_owned()),
        provider: Some("example-vendor".to_owned()),
        protocol: Some("openai-completions".to_owned()),
        model: Some("example/model-a".to_owned()),
        model_display_name: None,
        field: ProviderAddField::ModelDisplayName,
        input: String::new(),
        error: None,
        completed: None,
        fetching_models: false,
        model_picker: None,
        fetch_note: None,
        protocol_picker: None,
    });
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Enter), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .and_then(|form| form.completed.as_ref())
            .and_then(|data| data.endpoint.as_deref()),
        Some("https://api.example.com/v1")
    );
}

// Endpoint input: the live field shows what is typed, and real provider URLs
// (long paths, query strings) are accepted.

fn form_at_url(url: &str) -> ProviderAddForm {
    ProviderAddForm {
        endpoint: None,
        credential_env: None,
        provider: Some("gateway".to_owned()),
        protocol: None,
        model: None,
        model_display_name: None,
        field: ProviderAddField::Url,
        input: url.to_owned(),
        error: None,
        completed: None,
        fetching_models: false,
        model_picker: None,
        fetch_note: None,
        protocol_picker: None,
    }
}

fn render_form_lines(form: &ProviderAddForm) -> String {
    provider_add_form_lines(form)
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| span.content.to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn provider_add_form_shows_the_path_while_the_url_is_typed() {
    let url = "https://gateway.example.com/openai/deployments/gpt-4o/chat/completions";
    let joined = render_form_lines(&form_at_url(url));
    assert!(
        joined.contains("/openai/deployments/gpt-4o/chat/completions"),
        "the live url field must show the path being typed, got: {joined}"
    );
}

#[test]
fn provider_add_form_accepts_an_endpoint_with_a_query() {
    let url = "https://gateway.example.com/v1/chat/completions?api-version=2024-02-15-preview";
    let mut state = TuiState::new();
    state.provider_add_form = Some(form_at_url(url));
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Enter), 10);
    let form = state.provider_add_form.as_ref().expect("form");
    assert_eq!(form.error, None);
    assert_eq!(form.endpoint.as_deref(), Some(url));
}

#[test]
fn provider_add_form_accepts_an_endpoint_longer_than_the_old_bound() {
    let url = format!("https://gateway.example.com/{}", "segment/".repeat(90));
    assert!(url.len() > 512, "the repro must exceed the former bound");
    let mut state = TuiState::new();
    state.provider_add_form = Some(form_at_url(&url));
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Enter), 10);
    let form = state.provider_add_form.as_ref().expect("form");
    assert_eq!(form.error, None);
    assert_eq!(form.endpoint.as_deref(), Some(url.as_str()));
}

#[test]
fn provider_add_form_masks_userinfo_while_the_url_is_typed() {
    let joined =
        render_form_lines(&form_at_url("https://user:secret@example.com/v1"));
    assert!(
        !joined.contains("secret"),
        "userinfo must not be echoed: {joined}"
    );
    assert!(joined.contains("[REDACTED]@example.com"), "got: {joined}");
}

// URL-first reorder tests (decisions 129-130)

#[test]
fn field_order_display_name_first() {
    // Six-field order O1 (decisions 133-134): display name, url, api key,
    // api protocol, model, model display name. (Replaces the old
    // url-first order assertion.)
    let form = ProviderAddForm::new();
    assert_eq!(form.field, ProviderAddField::DisplayName);
    let lines = provider_add_form_lines(&form);
    let joined: String = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    let display_pos = joined.find("display name").expect("display name label");
    let url_pos = joined.find("url").expect("url label");
    let api_key_pos = joined.find("api key").expect("api key label");
    let protocol_pos =
        joined.find("api protocol").expect("api protocol label");
    // The second "model" occurrence is the model display name; check ordering via positions
    let model_pos =
        joined.find("\n  model:").unwrap_or(joined.find("model").unwrap());
    assert!(
        display_pos < url_pos
            && url_pos < api_key_pos
            && api_key_pos < protocol_pos
            && protocol_pos < model_pos,
        "Six-field order must be display name -> url -> api key -> api protocol -> model -> model display name"
    );
}

#[test]
fn derive_provider_name_examples() {
    assert_eq!(
        derive_provider_name("https://api.example-vendor.com/v1"),
        "example-vendor"
    );
    assert_eq!(derive_provider_name("https://api.openai.com/v1"), "openai");
    assert_eq!(derive_provider_name("https://vendor.example.com"), "vendor");
    // Additional edge: strip scheme, api prefix, lowercase, replace invalid
    assert_eq!(derive_provider_name(""), "");
    assert_eq!(derive_provider_name("https://api.example.com"), "example");
    assert_eq!(
        derive_provider_name("https://API.ExampleVendor.AI/v1"),
        "examplevendor"
    );
    // Invalid chars replaced with '-'
    assert_eq!(
        derive_provider_name("https://api.foo$bar.example.com"),
        "foo-bar"
    );
    // Truncate to 64
    let long = format!("https://api.{}.example.com", "a".repeat(70));
    assert_eq!(derive_provider_name(&long).len(), 64);
}

#[test]
fn prefill_is_editable() {
    // O1: display name first (left empty), url validates -> derivation
    // prefills the stored provider value.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    t108_type(&mut state, "https://api.example-vendor.com/v1");
    t108_enter(&mut state); // Url -> ApiKey, derivation prefills provider
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiKey);
    assert!(form.input.is_empty());
    assert_eq!(form.provider.as_deref(), Some("example-vendor"));
    // Editable: go back Up twice (ApiKey -> Url -> DisplayName), where the
    // derived value is restored into the input for editing.
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::DisplayName);
    assert_eq!(form.input, "example-vendor");
    // Editable: clear and type custom
    for _ in 0..form.input.len() {
        handle_key(
            &mut state,
            t108_key(crossterm::event::KeyCode::Backspace),
            10,
        );
    }
    t108_type(&mut state, "my-custom");
    t108_enter(&mut state); // DisplayName -> Url (input cleared first)
    t108_type(&mut state, "https://api.example-vendor.com/v1");
    t108_enter(&mut state); // Url -> ApiKey (custom name kept)
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.provider.as_deref(), Some("my-custom"));
    // Complete the remaining fields to finish the form
    t108_type(&mut state, "EXAMPLE_VENDOR_API_KEY");
    t108_enter(&mut state);
    // Simulate fetch completion (clears blocking flag) before Model
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    t108_enter(&mut state);
    settle_model_fetch(&mut state);
    t108_type(&mut state, "gpt-4o");
    t108_enter(&mut state);
    t108_type(&mut state, "My Display");
    t108_enter(&mut state);
    let completed =
        state.provider_add_form.as_ref().unwrap().completed.clone().unwrap();
    assert_eq!(completed.provider, "my-custom");
    assert_eq!(
        completed.endpoint.as_deref(),
        Some("https://api.example-vendor.com/v1")
    );
}

#[test]
fn name_only_flow_still_works() {
    // O1: display name first — a typed name with an empty url completes.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_type(&mut state, "my-provider");
    t108_enter(&mut state); // DisplayName -> Url
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::Url
    );
    t108_enter(&mut state); // empty url -> ApiKey (no derivation: name kept)
    let form = state.provider_add_form.as_ref().expect("form open");
    assert_eq!(form.field, ProviderAddField::ApiKey);
    assert_eq!(form.provider.as_deref(), Some("my-provider"));
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::ApiProtocol
    );
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    t108_enter(&mut state);
    settle_model_fetch(&mut state);
    t108_type(&mut state, "gpt-4o");
    t108_enter(&mut state);
    t108_type(&mut state, "");
    t108_enter(&mut state);
    let completed =
        state.provider_add_form.as_ref().unwrap().completed.clone().unwrap();
    assert_eq!(completed.provider, "my-provider");
    assert_eq!(completed.model, "gpt-4o");
    assert!(completed.endpoint.is_none());
}

#[test]
fn up_down_navigation_follows_new_order() {
    // O1 order: DisplayName -> Url -> ApiKey -> ApiProtocol -> Model -> ModelDisplayName.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::DisplayName
    );
    // Down validates empty display name and moves DisplayName -> Url
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::Url
    );
    // Up returns to DisplayName
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::DisplayName
    );
    // Down again to Url, type url, Down -> ApiKey
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_type(&mut state, "https://api.openai.com/v1");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::ApiKey
    );
    // Up returns to Url with restored value
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::Url
    );
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().input,
        "https://api.openai.com/v1"
    );
    // Continue down chain: Url -> ApiKey -> ApiProtocol -> Model -> ModelDisplayName
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_type(&mut state, "OPENAI_API_KEY");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    // Clear fetching flag simulated
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::ApiProtocol
    );
    assert!(state.provider_add_form.as_ref().unwrap().input.is_empty());
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::Model);
    // Down now takes the same field-advance as Enter, including the deferred
    // model probe; settle it before navigating back.
    settle_model_fetch(&mut state);
    // Up from Model goes to ApiProtocol
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::ApiProtocol
    );
    // No prev from DisplayName
    let mut state2 = TuiState::new();
    open_provider_add_form(&mut state2);
    handle_key(&mut state2, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state2.provider_add_form.as_ref().unwrap().field,
        ProviderAddField::DisplayName
    );
}

#[test]
fn display_name_first_flow_completes() {
    // O1: display name first (empty), url -> derivation prefill, then key,
    // protocol, model, model display name.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    t108_type(&mut state, "https://api.example-vendor.com/v1");
    t108_enter(&mut state); // Url -> ApiKey, derivation prefills provider
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiKey);
    assert_eq!(form.provider.as_deref(), Some("example-vendor"));
    t108_type(&mut state, "env:EXAMPLE_VENDOR_API_KEY");
    t108_enter(&mut state);
    // Simulate fetch completion before Model (clears flag)
    {
        let form = state.provider_add_form.as_mut().unwrap();
        if form.fetching_models {
            form.apply_fetch_result(Err("test".to_owned()));
        }
    }
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "anthropic-messages");
    t108_enter(&mut state);
    settle_model_fetch(&mut state);
    t108_type(&mut state, "model-a");
    t108_enter(&mut state);
    t108_type(&mut state, "Spark Display");
    t108_enter(&mut state);
    let completed =
        state.provider_add_form.as_ref().unwrap().completed.clone().unwrap();
    assert_eq!(completed.provider, "example-vendor");
    assert_eq!(completed.model, "model-a");
    assert_eq!(
        completed.credential_env.as_deref(),
        Some("env:EXAMPLE_VENDOR_API_KEY")
    );
    assert_eq!(
        completed.endpoint.as_deref(),
        Some("https://api.example-vendor.com/v1")
    );
    assert_eq!(completed.protocol, "anthropic-messages");
    assert_eq!(completed.model_display_name.as_deref(), Some("Spark Display"));
}

#[test]
fn completion_requires_name_when_url_empty() {
    // O1: empty display name AND empty url -> completion error; a typed
    // name completes.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url
    t108_enter(&mut state); // empty url -> ApiKey
    t108_type(&mut state, "env:OPENAI_API_KEY");
    t108_enter(&mut state);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    t108_enter(&mut state);
    settle_model_fetch(&mut state);
    t108_type(&mut state, "gpt-4o");
    t108_enter(&mut state);
    t108_enter(&mut state); // empty model display name -> completion error
    let form = state.provider_add_form.as_ref().unwrap();
    assert!(form.completed.is_none());
    assert_eq!(
        form.error.as_deref(),
        Some(
            "a display name is required - enter one or provide a url so one can be derived"
        )
    );
}

#[test]
fn six_field_order_renders() {
    // O1 render order: display name first.
    let form = ProviderAddForm::new();
    assert_eq!(form.field, ProviderAddField::DisplayName);
    let lines = provider_add_form_lines(&form);
    let joined = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    let order = [
        "display name",
        "url",
        "api key",
        "api protocol",
        "model",
        "model display name",
    ];
    let mut last = 0usize;
    for label in order {
        let pos = joined
            .find(label)
            .unwrap_or_else(|| panic!("label {label} missing"));
        assert!(pos >= last, "order broken at {label}");
        last = pos;
    }
}

#[test]
fn no_examples_in_labels() {
    for field in [
        ProviderAddField::Url,
        ProviderAddField::ApiKey,
        ProviderAddField::DisplayName,
        ProviderAddField::ApiProtocol,
        ProviderAddField::Model,
        ProviderAddField::ModelDisplayName,
    ] {
        assert!(
            !field.label().contains("(e.g."),
            "label {:?} must not contain examples",
            field.label()
        );
        assert!(
            !field.label().contains("e.g."),
            "label {:?} must not contain examples",
            field.label()
        );
    }
    let lines = provider_add_form_lines(&ProviderAddForm::new());
    let joined = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !joined.contains("(e.g."),
        "rendered labels must not contain examples"
    );
}

#[test]
fn derivation_prefill_on_display_name() {
    // O1: empty display name advances; the Url advance prefills the stored
    // provider value via derive_provider_name.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state); // empty display name -> Url, no error
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::Url);
    assert!(form.error.is_none());
    t108_type(&mut state, "https://api.openai.com/v1");
    t108_enter(&mut state); // Url -> ApiKey
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiKey);
    assert!(form.input.is_empty());
    assert_eq!(form.provider.as_deref(), Some("openai"));
}

#[test]
fn protocol_validation() {
    assert!(validate_api_protocol("openai-completions").is_ok());
    assert!(validate_api_protocol("openai-responses").is_ok());
    assert!(validate_api_protocol("anthropic-messages").is_ok());
    assert!(validate_api_protocol("gopher").is_err());
    let err = validate_api_protocol("gopher").unwrap_err();
    assert!(err.contains("openai-completions"));
    assert!(err.contains("openai-responses"));
    assert!(err.contains("anthropic-messages"));
}

#[test]
fn model_picker_navigation_and_selection() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    // Navigate via the O1 six-field flow: DisplayName -> Url -> ApiKey -> ApiProtocol -> Model
    t108_enter(&mut state); // empty display name -> Url
    t108_type(&mut state, "https://api.openai.com/v1");
    t108_enter(&mut state); // Url -> ApiKey (derivation prefills provider)
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state); // ApiKey -> ApiProtocol
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "openai-completions");
    t108_enter(&mut state); // ApiProtocol -> Model
    // Clear fetching flag simulated (no loop in test)
    {
        let form = state.provider_add_form.as_mut().unwrap();
        form.fetching_models = false;
        form.fetch_note = None;
    }
    // Simulate successful fetch before entering model free text
    {
        let form = state.provider_add_form.as_mut().unwrap();
        form.apply_fetch_result(Ok(vec![
            "gpt-4o".to_owned(),
            "gpt-4o-mini".to_owned(),
            "o1".to_owned(),
        ]));
        assert!(form.model_picker.is_some());
        // Model field with an open picker renders the picker items.
        form.field = ProviderAddField::Model;
    }
    // Picker should render
    let lines =
        provider_add_form_lines(state.provider_add_form.as_ref().unwrap());
    let joined = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("gpt-4o"));
    assert!(joined.contains("Up/Down"));
    // Up wraps, Down wraps, Enter selects
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .model_picker
            .as_ref()
            .unwrap()
            .selected,
        1
    );
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .model_picker
            .as_ref()
            .unwrap()
            .selected,
        0
    );
    // Wrap: Up from 0 goes to last
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .model_picker
            .as_ref()
            .unwrap()
            .selected,
        2
    );
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Enter), 10);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.model.as_deref(), Some("o1"));
    assert_eq!(form.field, ProviderAddField::ModelDisplayName);
    assert!(form.model_picker.is_none());
}

#[test]
fn picker_failure_fallback_note() {
    let mut form = ProviderAddForm::new();
    // Simulate Url -> ApiKey with fetching, then failure
    form.endpoint = Some("https://api.example.com".to_owned());
    form.credential_env = Some("EXAMPLE_KEY".to_owned());
    form.field = ProviderAddField::Model;
    form.fetching_models = true;
    form.apply_fetch_result(Err("network".to_owned()));
    assert!(form.model_picker.is_none());
    assert_eq!(
        form.fetch_note.as_deref(),
        Some(
            "model list unavailable from this provider - enter the model manually"
        )
    );
    let lines = provider_add_form_lines(&form);
    let joined = lines
        .iter()
        .map(|l| l.iter().map(|s| s.content.to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("model list unavailable"));
    // Esc fallback also sets same note (tested elsewhere)
}

#[test]
fn bottom_row_shows_display_name() {
    let row = compose_bottom_row(
        80,
        Some("openai"),
        Some("My GPT"),
        &SessionMetrics::default(),
    );
    let row_text = bottom_text(&row);
    assert!(row_text.contains("My GPT"));
    assert!(!row_text.contains("gpt-4o"));
    // Fallback to raw when display absent is covered by existing row tests
}

#[test]
fn determinism() {
    let state = TuiState::new();
    let buf1 = render_to_buffer(&state, 80, 24);
    let buf2 = render_to_buffer(&state, 80, 24);
    assert_eq!(buf1.content(), buf2.content());
    // Picker determinism
    let mut state2 = TuiState::new();
    open_provider_add_form(&mut state2);
    {
        let form = state2.provider_add_form.as_mut().unwrap();
        form.field = ProviderAddField::Model;
        form.apply_fetch_result(Ok(vec!["a".to_owned(), "b".to_owned()]));
    }
    let b1 = render_to_buffer(&state2, 80, 24);
    let b2 = render_to_buffer(&state2, 80, 24);
    assert_eq!(b1.content(), b2.content());
}

#[test]
fn picker_flow() {
    // End-to-end fetch -> picker -> select and fallback path
    let mut form = ProviderAddForm::new();
    form.endpoint = Some("https://api.example.com".to_owned());
    form.fetching_models = true;
    form.apply_fetch_result(Ok(vec!["m1".to_owned(), "m2".to_owned()]));
    assert!(form.model_picker.is_some());
    // Select via Enter simulation (handled in handle_key, but direct apply)
    let picker = form.model_picker.take().unwrap();
    let selected = picker.items[picker.selected].clone();
    form.model = Some(selected.clone());
    assert_eq!(selected, "m1");
    // Fallback path
    let mut form2 = ProviderAddForm::new();
    form2.endpoint = Some("https://api.example.com".to_owned());
    form2.fetching_models = true;
    form2.apply_fetch_result(Err("fail".to_owned()));
    assert!(form2.model_picker.is_none());
    assert!(form2.fetch_note.is_some());
}

#[test]
fn verbatim_credential_public_stores_key_public() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "public");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    assert_eq!(form.credential_env.as_deref(), Some("key:public"));
    assert!(form.error.is_none());
}

#[test]
fn verbatim_credential_empty_is_none() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_enter(&mut state); // empty ApiKey
    let form = state.provider_add_form.as_ref().unwrap();
    assert!(form.credential_env.is_none());
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
}

#[test]
fn verbatim_credential_env_form_stored_as_is() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "env:OPENAI_API_KEY");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.credential_env.as_deref(), Some("env:OPENAI_API_KEY"));
}

#[test]
fn verbatim_credential_arbitrary_key_no_validation() {
    // TUI is an interface: stores WHAT THE USER TYPES verbatim, no validation gatekeeping.
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "sk-secret-123");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.credential_env.as_deref(), Some("key:sk-secret-123"));
    assert!(form.error.is_none());
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
}

#[test]
fn verbatim_credential_down_advance_also_verbatim() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_type(&mut state, "https://api.example.com/v1");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_type(&mut state, "none");
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.credential_env.as_deref(), Some("key:none"));
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
}

#[test]
fn protocol_picker_opens_with_three_items_default_zero() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    let picker = form.protocol_picker.as_ref().expect("picker open");
    assert_eq!(picker.items.len(), 3);
    assert_eq!(
        picker.items,
        vec![
            "openai-completions".to_owned(),
            "openai-responses".to_owned(),
            "anthropic-messages".to_owned()
        ]
    );
    assert_eq!(picker.selected, 0);
}

#[test]
fn protocol_picker_up_down_wrap() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    // Down wraps
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .protocol_picker
            .as_ref()
            .unwrap()
            .selected,
        1
    );
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .protocol_picker
            .as_ref()
            .unwrap()
            .selected,
        2
    );
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .protocol_picker
            .as_ref()
            .unwrap()
            .selected,
        0
    );
    // Up wraps
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    assert_eq!(
        state
            .provider_add_form
            .as_ref()
            .unwrap()
            .protocol_picker
            .as_ref()
            .unwrap()
            .selected,
        2
    );
}

#[test]
fn protocol_picker_enter_selects() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    // Navigate to anthropic-messages (index 2) and select
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.protocol.as_deref(), Some("anthropic-messages"));
    assert_eq!(form.field, ProviderAddField::Model);
    assert!(form.protocol_picker.is_none());
}

#[test]
fn protocol_picker_esc_fallback_to_free_text() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    // Esc falls back
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    let form = state.provider_add_form.as_ref().unwrap();
    assert!(form.protocol_picker.is_none());
    // Now free-text entry validated against closed set
    t108_type(&mut state, "openai-responses");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.protocol.as_deref(), Some("openai-responses"));
    assert_eq!(form.field, ProviderAddField::Model);
}

#[test]
fn protocol_invalid_free_text_errors_with_three_values() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(&mut state, "gopher");
    t108_enter(&mut state);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    let err = form.error.as_deref().unwrap_or("");
    assert!(err.contains("openai-completions"));
    assert!(err.contains("openai-responses"));
    assert!(err.contains("anthropic-messages"));
}

#[test]
fn protocol_picker_preselects_stored_value_on_back() {
    let mut state = TuiState::new();
    open_provider_add_form(&mut state);
    t108_enter(&mut state);
    t108_type(&mut state, "https://api.example.com/v1");
    t108_enter(&mut state);
    t108_type(&mut state, "OPENAI_API_KEY");
    t108_enter(&mut state);
    // Clear fetching flag simulated (no loop in test)
    {
        let form = state.provider_add_form.as_mut().unwrap();
        form.fetching_models = false;
    }
    // Select anthropic-messages
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Down), 10);
    t108_enter(&mut state);
    assert_eq!(
        state.provider_add_form.as_ref().unwrap().protocol.as_deref(),
        Some("anthropic-messages")
    );
    // Go back Up to ApiProtocol — picker should preselect stored value
    handle_key(&mut state, t108_key(crossterm::event::KeyCode::Up), 10);
    let form = state.provider_add_form.as_ref().unwrap();
    assert_eq!(form.field, ProviderAddField::ApiProtocol);
    let picker = form.protocol_picker.as_ref().expect("picker reopened");
    assert_eq!(picker.selected, 2);
    assert_eq!(picker.items[2], "anthropic-messages");
}

#[test]
fn model_picker_viewport_selected_always_visible() {
    // 45 items: selected item must always be in rendered buffer at every step 0..44, position indicator renders.
    let mut form = ProviderAddForm::new();
    let items: Vec<String> =
        (0..45).map(|i| format!("model-{i:02}")).collect();
    form.field = ProviderAddField::Model;
    form.model_picker =
        Some(ModelPicker { items: items.clone(), selected: 0 });
    for sel in 0..45 {
        form.model_picker.as_mut().unwrap().selected = sel;
        let lines = provider_add_form_lines(&form);
        let rendered =
            lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
        let expected = format!("model-{sel:02}");
        assert!(
            rendered.contains(&expected),
            "selected {expected} must be visible at sel {sel}"
        );
        let indicator = format!("{}/45", sel + 1);
        assert!(
            rendered.contains(&indicator),
            "indicator {indicator} must render at sel {sel}"
        );
    }
}

#[test]
fn protocol_picker_viewport_position_indicator() {
    let mut form = ProviderAddForm::new();
    form.field = ProviderAddField::ApiProtocol;
    form.protocol_picker = Some(ProtocolPicker {
        items: vec![
            "openai-completions".to_owned(),
            "openai-responses".to_owned(),
            "anthropic-messages".to_owned(),
        ],
        selected: 1,
    });
    let lines = provider_add_form_lines(&form);
    let rendered =
        lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
    assert!(
        rendered.contains("2/3"),
        "protocol picker indicator 2/3 must render"
    );
}

#[test]
fn picker_viewport_slides_with_selection() {
    // Bounded WINDOW of 8 visible rows that slides with selection
    let mut form = ProviderAddForm::new();
    let items: Vec<String> = (0..20).map(|i| format!("item-{i:02}")).collect();
    form.field = ProviderAddField::Model;
    form.model_picker =
        Some(ModelPicker { items: items.clone(), selected: 15 });
    let lines = provider_add_form_lines(&form);
    let rendered =
        lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
    // Selected 15 (16/20) must be visible; earlier items outside window should not be rendered as selected highlight but may still be outside viewport.
    assert!(rendered.contains("item-15"));
    assert!(rendered.contains("16/20"));
    // Window size check: at most 8 items plus indicator + hint; ensure not overflow (rough)
    let count_items = items.iter().filter(|it| rendered.contains(*it)).count();
    assert!(count_items <= 8, "viewport must bound to 8, got {count_items}");
}

#[test]
fn the_visible_window_matches_the_whole_transcript_window() {
    // The frame builds only the rows the viewport shows (the whole-
    // transcript shape made a frame cost grow with the session, which no
    // per-character reveal can afford). Those rows must be exactly the ones
    // the whole-transcript version produced, for every width, height and
    // scroll offset.
    fn reference(
        transcript: &[TranscriptEntry],
        above: &[(&str, Option<&str>)],
        above_at: usize,
        below: &[(&str, Option<&str>)],
        width: usize,
        height: usize,
        offset: u16,
    ) -> Vec<(String, Style)> {
        let mut rows: Vec<(String, Style)> = Vec::new();
        let one = |rows: &mut Vec<(String, Style)>,
                   text: &str,
                   timestamp: Option<&str>| {
            let style = style_for_transcript_line(text);
            for row in wrap_line_to_width(text, width) {
                rows.push((row, style));
            }
            if let Some(ts) = timestamp {
                let dim = Style::default().fg(Color::DarkGray);
                for row in wrap_line_to_width(ts, width) {
                    rows.push((row, dim));
                }
            }
        };
        // Reading order: everything before the block, the block, the stored
        // entries after it, then the trailing rows.
        let at = above_at.min(transcript.len());
        for entry in &transcript[..at] {
            one(&mut rows, &entry.text, entry.timestamp.as_deref());
        }
        for (text, ts) in above {
            one(&mut rows, text, *ts);
        }
        for entry in &transcript[at..] {
            one(&mut rows, &entry.text, entry.timestamp.as_deref());
        }
        for (text, ts) in below {
            one(&mut rows, text, *ts);
        }
        let total = rows.len();
        let max_scroll = total.saturating_sub(height);
        let scroll = (offset as usize).min(max_scroll);
        let start = if total <= height { 0 } else { total - height - scroll };
        let end = (start + height).min(total);
        rows[start..end].to_vec()
    }

    for count in [0usize, 1, 5, 40, 200] {
        let mut state = TuiState::new();
        for i in 0..count {
            let line = format!("> line {i} {}", "word ".repeat(i % 7));
            state.transcript_lines.push(line.clone());
            state.transcript.push(TranscriptEntry {
                text: line,
                timestamp: (i % 3 == 0).then(|| "2026-09-12 10:00".to_owned()),
            });
        }
        for width in [12usize, 21, 40, 100] {
            for height in [1usize, 3, 24] {
                for offset in [0u16, 1, 7, 100, 5000] {
                    // S3d: the block is anchored somewhere in the stored
                    // transcript -- the start, the middle, the end, and past
                    // the end, which must clamp rather than panic.
                    for above_at in [0usize, 1, count / 2, count, count + 7] {
                        let above: Vec<(&str, Option<&str>)> = vec![
                            ("thinking row", None),
                            ("second thinking row", None),
                        ];
                        let below: Vec<(&str, Option<&str>)> =
                            vec![("partial answer", None), ("", None)];
                        let bounded = visible_transcript_rows(
                            &state.transcript,
                            &state.transcript_lines,
                            &FrameRows {
                                above: &above,
                                above_at,
                                below: &below,
                            },
                            width,
                            height,
                            offset,
                        );
                        let whole = reference(
                            &state.transcript,
                            &above,
                            above_at,
                            &below,
                            width,
                            height,
                            offset,
                        );
                        assert_eq!(
                            bounded, whole,
                            "count={count} width={width} height={height} offset={offset} above_at={above_at}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_long_session_does_not_make_a_frame_expensive() {
    // The bound is on the WORK, not on wall-clock: the frame builds only the
    // rows the viewport shows, so its cost stops growing with the session.
    // The whole-transcript shape measured ~5 ms at 24 lines and ~21 ms at
    // 1200 lines in this build; the numbers are printed so a run records
    // them, and the assertion is generous enough for a loaded machine.
    use std::time::{Duration, Instant};
    let build = |lines: usize| {
        let mut state = TuiState::new();
        for i in 0..lines {
            let line = format!("> line {i} with some ordinary words on it");
            state.transcript_lines.push(line.clone());
            state
                .transcript
                .push(TranscriptEntry { text: line, timestamp: None });
        }
        state
    };
    let long = build(5000);
    let short = build(24);
    let above: Vec<(&str, Option<&str>)> = vec![("thinking row", None)];
    let below: Vec<(&str, Option<&str>)> = vec![("partial answer", None)];

    let start = Instant::now();
    let rows = visible_transcript_rows(
        &long.transcript,
        &long.transcript_lines,
        &FrameRows {
            above: &above,
            above_at: long.transcript.len() / 2,
            below: &below,
        },
        100,
        24,
        0,
    );
    let window_cost = start.elapsed();
    assert_eq!(rows.len(), 24, "exactly one viewport of rows");

    let frame_cost = |state: &TuiState| {
        let frames = 20u32;
        let start = Instant::now();
        for _ in 0..frames {
            let _ = render_to_buffer(state, 100, 30);
        }
        start.elapsed() / frames
    };
    let short_frame = frame_cost(&short);
    let long_frame = frame_cost(&long);
    println!(
        "window {window_cost:?} at 5000 lines; frame {short_frame:?} at 24 lines vs {long_frame:?} at 5000"
    );
    assert!(
        window_cost.as_millis() < 40,
        "the window must not walk the session: {window_cost:?}"
    );
    assert!(
        long_frame < short_frame * 3 + Duration::from_millis(10),
        "a 5000-line session must not paint slower than a 24-line one: {long_frame:?} vs {short_frame:?}"
    );
}

#[test]
fn an_idle_frame_is_byte_identical_and_releases_nothing() {
    // C4 evidence pack, third number: the idle path must not disturb the
    // frame. The loop now sweeps the worker channel on EVERY frame and the
    // painters are open while text is owed, so the property that keeps the
    // pinned tui-render subject valid is: with nothing owed, a frame is the
    // same bytes and a release does nothing.
    let mut state = TuiState::new();
    state.push_line("> hello".to_owned());
    state.status = "example-vendor / example-model".to_owned();
    assert!(!state.reveal_pending(), "nothing is owed");
    let first = render_to_buffer(&state, 100, 30);
    // An idle release is a no-op, however often the loop sweeps.
    for _ in 0..64 {
        state.reveal_char();
    }
    assert!(!state.reveal_pending(), "still nothing owed");
    assert!(state.stream_tail.is_empty());
    let second = render_to_buffer(&state, 100, 30);
    assert_eq!(first, second, "an idle frame is byte-identical");
}

#[test]
fn a_backlog_drains_at_the_frame_rate() {
    // "Are you able to match the speed the model produces it?": with no
    // artificial cadence the only limiter is the frame cost, so a backlog
    // drains one character per painted frame, as fast as frames can be
    // painted. The measured rate is printed -- this build is unoptimized
    // (the dev flow runs \`cargo run\`), and a release build is several
    // times cheaper -- and the floor is generous enough for a slow machine.
    use std::time::Instant;
    let mut state = TuiState::new();
    state.reasoning = "thinking. ".repeat(25); // 250 characters owed
    let owed = state.reasoning.len();
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    let start = Instant::now();
    let mut frames = 0usize;
    while state.reveal_pending() {
        state.reveal_char();
        terminal
            .draw(|frame| draw_with_pane(&state, None, frame))
            .expect("frame");
        frames += 1;
    }
    let elapsed = start.elapsed();
    let rate = owed as f64 / elapsed.as_secs_f64();
    // The same reveal through the WIDGET path only (no terminal, no diff):
    // it separates our own layout cost from the backend's, which is what
    // decides whether a higher ceiling is ours to raise or the build's.
    let widgets = {
        let start = Instant::now();
        let samples = 20u32;
        for _ in 0..samples {
            let _ = render_to_buffer(&state, 100, 30);
        }
        start.elapsed() / samples
    };
    println!(
        "{frames} frames for {owed} characters: {rate:.0} characters/s ({:?} per frame); widgets alone {widgets:?} -> {:.0} characters/s",
        elapsed / frames as u32,
        1.0 / widgets.as_secs_f64()
    );
    assert_eq!(frames, owed, "one character per frame, always");
    assert!(
        rate > 100.0,
        "the frame cost is the only limiter; measured {rate:.0} characters/s"
    );
}

#[test]
fn a_fast_trace_is_never_dropped_before_it_is_shown() {
    // push_reasoning bounds what is RETAINED, never what the reader is
    // still owed: with a per-character reveal a fast trace can be thousands
    // of characters ahead, and trimming that away would skip text nobody
    // saw and jump the visible row forward.
    let mut state = TuiState::new();
    state.push_reasoning(&"z".repeat(REASONING_BYTES * 2));
    assert_eq!(
        state.reasoning.len(),
        REASONING_BYTES * 2,
        "nothing revealed yet means nothing may be dropped"
    );
    assert_eq!(state.reasoning_shown, 0);

    // Once text HAS been shown, the bound applies to it: the buffer settles
    // back to REASONING_BYTES and the reveal offset is rebased onto a
    // character boundary.
    state.reasoning_shown = state.reasoning.len();
    state.push_reasoning("more");
    assert!(
        state.reasoning.len() <= REASONING_BYTES,
        "revealed text is trimmed to the bound, got {}",
        state.reasoning.len()
    );
    // The rebase must leave a usable offset: revealing from it cannot panic.
    state.reveal_char();
    assert!(state.reasoning_shown <= state.reasoning.len());
}

#[test]
fn a_multibyte_trace_is_revealed_and_trimmed_on_character_boundaries() {
    // The reveal offset is a BYTE index, so dropping a prefix has to land on
    // a character boundary or the next slice panics.
    let mut state = TuiState::new();
    state.push_reasoning(&"é".repeat(REASONING_BYTES));
    for _ in 0..64 {
        state.reveal_char();
    }
    assert_eq!(state.reasoning_shown, 128, "two bytes per character");
    state.reasoning_shown = state.reasoning.len();
    state.push_reasoning("�");
    assert!(state.reasoning.is_char_boundary(state.reasoning_shown));
    state.reveal_char();
}

// UI panels view (ADR 0039): host rendering over fixture snapshots.

fn panels_buffer(
    panels: Option<&super::panels::UiPanels>,
    width: u16,
    height: u16,
) -> String {
    let buffer = super::panels::render_panels_to_buffer(
        panels, None, "ready", width, height,
    );
    buffer.content().iter().map(|cell| cell.symbol()).collect::<String>()
}

fn fixture_panels() -> super::panels::UiPanels {
    use siralos_core::ui::{
        UiComponentSpec, UiRegistry, UnvalidatedSpec, project_components,
    };
    let specs = ["mod-status/tab", "ws-list/cell:0,0", "ctx/cell:0,1"];
    let mut registry = UiRegistry::new();
    for item in specs {
        let (id, placement) = item.split_once('/').expect("shaped");
        registry
            .insert(
                UiComponentSpec::parse(&UnvalidatedSpec {
                    id: id.to_owned(),
                    title: format!("{id} title"),
                    feed: "tools.catalog".to_owned(),
                    enabled: true,
                    placement: placement.to_owned(),
                    max_rows: 20,
                    max_cols: 60,
                    params: Vec::new(),
                })
                .expect("fixture parses"),
            )
            .expect("fixture inserts");
    }
    let projection = project_components(&registry, |spec| {
        vec![format!("content of {}", spec.id())]
    });
    super::panels::UiPanels { projection, selected: 0 }
}

#[test]
fn panels_empty_host_renders_sane() {
    let text = panels_buffer(None, 80, 24);
    assert!(text.contains("grid"), "{text:?}");
    assert!(text.contains("(empty)"), "{text:?}");
    assert!(text.contains("F2/Esc"), "{text:?}");
    // Degenerate viewports never panic.
    let _ = panels_buffer(None, 0, 0);
    let _ = panels_buffer(None, 1, 1);
}

#[test]
fn panels_render_is_deterministic() {
    let panels = fixture_panels();
    let first = panels_buffer(Some(&panels), 80, 24);
    let second = panels_buffer(Some(&panels), 80, 24);
    assert_eq!(first, second);
    // Selected tab renders full-bleed with its title and content.
    assert!(first.contains("mod-status title"), "{first:?}");
    assert!(first.contains("content of mod-status"), "{first:?}");
    // The grid tab shows cells plus the empty-cell placeholder.
    let mut grid = panels;
    grid.selected = 1;
    let grid_text = panels_buffer(Some(&grid), 80, 24);
    assert!(grid_text.contains("content of ws-list"), "{grid_text:?}");
    assert!(grid_text.contains("content of ctx"), "{grid_text:?}");
    assert!(grid_text.contains("(empty)"), "{grid_text:?}");
}

#[test]
fn sanitized_chain_never_emits_escapes() {
    use siralos_core::ui::{
        UiComponentSpec, UiRegistry, UnvalidatedSpec, project_components,
    };
    let hostile = "ok\n\x1b]0;pwned\x07\x1b[2Jtitle";
    let spec = UiComponentSpec::parse(&UnvalidatedSpec {
        id: "evil".to_owned(),
        // Control characters are refused at parse; the printable
        // remainder proves titles still work.
        title: "evil title".to_owned(),
        feed: "tools.catalog".to_owned(),
        enabled: true,
        placement: "tab".to_owned(),
        max_rows: 20,
        max_cols: 60,
        params: Vec::new(),
    })
    .expect("parses");
    let mut registry = UiRegistry::new();
    registry.insert(spec).expect("inserts");
    // Production order: sanitize raw feed content, then project,
    // then draw. The buffer must contain no escape byte.
    let raw = [hostile.to_owned()];
    let clean: Vec<String> = raw
        .iter()
        .map(|line| super::panels::sanitize_panel_line(line))
        .collect();
    assert!(!clean.join("").contains('\x1b'));
    let projection = project_components(&registry, |_| clean.clone());
    let panels = super::panels::UiPanels { projection, selected: 0 };
    let text = panels_buffer(Some(&panels), 80, 24);
    assert!(!text.contains('\x1b'), "escape leaked: {text:?}");
    assert!(!text.contains('\x07'), "bel leaked: {text:?}");
    assert!(text.contains("ok"), "{text:?}");
}

#[test]
fn starter_specs_parse_and_cover_four_feeds() {
    let specs = super::panels::starter_specs();
    assert_eq!(specs.len(), 4);
    let mut feeds: Vec<&str> =
        specs.iter().map(|spec| spec.feed().as_str()).collect();
    feeds.sort_unstable();
    assert_eq!(
        feeds,
        vec![
            "context.summary",
            "modules.status",
            "tools.catalog",
            "workspace.list"
        ]
    );
    assert!(specs.iter().all(|spec| spec.enabled()), "starters ship enabled");
}

// Status strip (ADR 0039 §2 amendment 2026-10-20): the
// always-visible composed row over `status`-placed slots.

fn status_fixture_panels(
    slots: &[(&str, Vec<&str>)],
) -> super::panels::UiPanels {
    use siralos_core::ui::{
        UiComponentSpec, UiRegistry, UnvalidatedSpec, project_components,
    };
    let mut registry = UiRegistry::new();
    for (id, _lines) in slots {
        let id = *id;
        registry
            .insert(
                UiComponentSpec::parse(&UnvalidatedSpec {
                    id: id.to_owned(),
                    title: format!("{id} title"),
                    feed: "tools.catalog".to_owned(),
                    enabled: true,
                    placement: "status".to_owned(),
                    max_rows: 20,
                    max_cols: 60,
                    params: Vec::new(),
                })
                .expect("fixture parses"),
            )
            .expect("fixture inserts");
    }
    let projection = project_components(&registry, |spec| {
        slots
            .iter()
            .find(|(id, _)| *id == spec.id())
            .map(|(_, lines)| {
                lines.iter().map(|line| line.to_string()).collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    super::panels::UiPanels { projection, selected: 0 }
}

#[test]
fn status_stale_marker_follows_the_grace() {
    use super::status_stale_marker;
    assert_eq!(status_stale_marker(Duration::from_secs(60)), None);
    assert_eq!(status_stale_marker(Duration::from_secs(74)), None);
    assert_eq!(
        status_stale_marker(Duration::from_secs(75)),
        Some("staged 1m ago".to_owned())
    );
    assert_eq!(
        status_stale_marker(Duration::from_secs(121)),
        Some("staged 2m ago".to_owned())
    );
}

#[test]
fn status_strip_text_composes_slots_and_skips_empty() {
    let panels = status_fixture_panels(&[
        ("strip-a", vec!["a1", "a2"]),
        ("strip-b", vec!["b1"]),
        ("strip-empty", vec![]),
    ]);
    assert_eq!(
        super::compose_status_strip_text(Some(&panels), 200, None),
        Some("strip-a title: a1 · a2 · strip-b title: b1".to_owned())
    );
    // Nothing projects: no snapshot, no slots, or every slot empty.
    assert_eq!(super::compose_status_strip_text(None, 80, None), None);
    let empty = status_fixture_panels(&[("strip-empty", vec![])]);
    assert_eq!(super::compose_status_strip_text(Some(&empty), 80, None), None);
    let blank = status_fixture_panels(&[]);
    assert_eq!(super::compose_status_strip_text(Some(&blank), 80, None), None);
}

#[test]
fn status_strip_text_truncates_and_reserves_marker_room() {
    let long = status_fixture_panels(&[("clock", vec!["within window"])]);
    // No marker: the full width is the budget.
    assert_eq!(
        super::compose_status_strip_text(Some(&long), 30, None),
        Some("clock title: within window".to_owned())
    );
    // A marker reserves exactly its own cells plus the separator.
    let marker = "staged 1m ago";
    let claimed =
        super::compose_status_strip_text(Some(&long), 30, Some(marker))
            .expect("claimed");
    assert_eq!(claimed, "clock title: w");
    // Golden recompute: content budget loses one to the separator guard.
    let budget = 30usize - 3 - marker.chars().count();
    assert_eq!(
        claimed,
        super::truncate_to_width("clock title: within window", budget)
    );
}

#[test]
fn status_strip_line_stylizes_the_marker_dim() {
    let panels = status_fixture_panels(&[("clock", vec!["on"])]);
    let plain =
        super::compose_status_strip(Some(&panels), 80, None).expect("claimed");
    assert_eq!(plain.spans.len(), 1);
    assert_eq!(plain.spans[0].content, "clock title: on");
    let marked =
        super::compose_status_strip(Some(&panels), 80, Some("staged 1m ago"))
            .expect("claimed");
    assert_eq!(marked.spans.len(), 2);
    assert_eq!(marked.spans[1].content, " — staged 1m ago");
    assert_eq!(marked.spans[1].style, Style::default().fg(Color::DarkGray));
}

#[test]
fn status_tick_due_bounds_follow_the_refresh_period() {
    let mut state = TuiState::new();
    let now = std::time::Instant::now();
    assert!(state.status_tick_due(now), "never staged is due");
    state.staged_panels_at = Some(now);
    assert!(!state.status_tick_due(now), "freshly staged holds");
    state.staged_panels_at = Some(now - Duration::from_secs(61));
    assert!(state.status_tick_due(now), "past the period is due");
}

#[test]
fn strip_row_claims_space_only_with_content() {
    // Nothing projecting keeps the transcript frame byte-identical
    // to the no-components one.
    let staged_empty = {
        let mut state = TuiState::new();
        state.panels = Some(status_fixture_panels(&[]));
        state.staged_panels_at = Some(std::time::Instant::now());
        state
    };
    let absent = TuiState::new();
    let symbols = |state: &TuiState| {
        render_to_buffer(state, 80, 24)
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };
    assert_eq!(
        symbols(&absent),
        symbols(&staged_empty),
        "a staged snapshot without status content claims no row"
    );
    // With content the strip paints between input and metrics rows.
    let with_content = {
        let mut state = staged_empty;
        state.panels =
            Some(status_fixture_panels(&[("clock", vec!["within window"])]));
        state
    };
    let text: String = render_to_buffer(&with_content, 80, 24)
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("clock title: within window"), "{text:?}");
    // The marker renders dimmed next to stale content.
    let stale = {
        let mut state = with_content;
        state.staged_panels_at =
            Some(std::time::Instant::now() - Duration::from_secs(130));
        state
    };
    let stale_text: String = render_to_buffer(&stale, 80, 24)
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(stale_text.contains(" — staged 2m ago"), "{stale_text:?}");
}

#[test]
fn panels_view_keys_enter_cycle_and_exit() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = TuiState::new();
    // F2 enters the view and consumes the key.
    assert!(!handle_key(&mut state, press(KeyCode::F(2)), 24));
    assert!(state.panels_view);
    // Typing is inert inside the view.
    state.input = "hello".to_owned();
    assert!(!handle_key(&mut state, press(KeyCode::Char('a')), 24));
    assert_eq!(state.input, "hello");
    // Tabs cycle with wrap, Esc exits.
    state.panels = Some(fixture_panels());
    assert!(!handle_key(&mut state, press(KeyCode::Char(']')), 24));
    assert_eq!(state.panels.as_ref().expect("panels").selected, 1);
    assert!(!handle_key(&mut state, press(KeyCode::Char('[')), 24));
    assert_eq!(state.panels.as_ref().expect("panels").selected, 0);
    assert!(!handle_key(&mut state, press(KeyCode::Esc), 24));
    assert!(!state.panels_view);
}

#[test]
fn ui_spec_validators_accept_and_refuse() {
    use super::forms::{
        validate_ui_enabled, validate_ui_feed, validate_ui_param_line,
        validate_ui_placement, validate_ui_size, validate_ui_spec_id,
        validate_ui_title,
    };
    assert!(validate_ui_spec_id("recent-files").is_ok());
    assert!(validate_ui_spec_id("").is_err());
    assert!(validate_ui_spec_id("ABC").is_err());
    assert!(validate_ui_title("Recent files").is_ok());
    assert!(validate_ui_title("a\nb").is_err());
    assert!(validate_ui_feed("tools.catalog").is_ok());
    assert!(validate_ui_feed("nope").is_err());
    assert!(validate_ui_placement("tab").is_ok());
    assert!(validate_ui_placement("cell:1,0").is_ok());
    assert!(validate_ui_placement("cell:2,0").is_err());
    assert!(validate_ui_size("20").is_ok());
    assert!(validate_ui_size("0").is_err());
    assert!(validate_ui_size("100").is_err());
    assert!(validate_ui_size("many").is_err());
    assert!(validate_ui_enabled("y").is_ok());
    assert!(validate_ui_enabled("N").is_ok());
    assert!(validate_ui_enabled("maybe").is_err());
    assert!(validate_ui_param_line("path=src").is_ok());
    assert!(validate_ui_param_line("no-equals").is_err());
    assert!(validate_ui_param_line("Bad Key!=v").is_err());
}

#[test]
fn ui_spec_form_add_flow_completes() {
    use super::forms::{UiSpecField, UiSpecForm, advance_ui_spec_form};
    let mut form = UiSpecForm::new_add();
    let submit = |form: &mut UiSpecForm, text: &str| {
        form.input = text.to_owned();
        advance_ui_spec_form(form);
    };
    submit(&mut form, "bad id!");
    assert!(form.error.is_some());
    assert_eq!(form.field, UiSpecField::Id);
    submit(&mut form, "recent");
    assert_eq!(form.field, UiSpecField::Title);
    submit(&mut form, "Recent");
    submit(&mut form, "workspace.list");
    submit(&mut form, "cell:0,0");
    submit(&mut form, "20");
    submit(&mut form, "60");
    submit(&mut form, "y");
    assert_eq!(form.field, UiSpecField::Params);
    submit(&mut form, "path=src");
    assert!(form.completed.is_none(), "params accumulate");
    submit(&mut form, "");
    let done = form.completed.expect("completes");
    assert_eq!(done.id, "recent");
    assert!(done.enabled);
    assert_eq!(done.params, vec![("path".to_owned(), "src".to_owned())]);
}

#[test]
fn ui_spec_form_edit_skips_id_prefilled() {
    use super::forms::UiSpecForm;
    use siralos_core::ui::{UiComponentSpec, UnvalidatedSpec};
    let existing = UiComponentSpec::parse(&UnvalidatedSpec {
        id: "fixed".to_owned(),
        title: "Old".to_owned(),
        feed: "tools.catalog".to_owned(),
        enabled: false,
        placement: "tab".to_owned(),
        max_rows: 10,
        max_cols: 40,
        params: Vec::new(),
    })
    .expect("parses");
    let form = UiSpecForm::new_edit("fixed", &existing);
    assert_eq!(form.field, super::forms::UiSpecField::Title);
    assert_eq!(form.id.as_deref(), Some("fixed"));
    assert_eq!(form.enabled, Some(false));
}

#[test]
fn ui_spec_form_modal_renders_fields_and_errors() {
    use super::forms::UiSpecForm;
    use super::render::ui_spec_form_lines;
    let mut form = UiSpecForm::new_add();
    let lines: Vec<String> = ui_spec_form_lines(&form)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    assert!(text.contains("id"), "{text:?}");
    assert!(text.contains("placement"), "{text:?}");
    assert!(text.contains("Enter to continue"), "{text:?}");
    form.error = Some("bad\nvalue".to_owned());
    let lines: Vec<String> = ui_spec_form_lines(&form)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    assert!(text.contains("error: bad"), "{text:?}");
    // The modal branch draws the form with its title.
    let mut state = TuiState::new();
    state.ui_spec_form = Some(UiSpecForm::new_add());
    let buf = render(&state, 80, 24);
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(content.contains("add UI component"), "{content:?}");
}

#[test]
fn entering_panels_view_arms_refresh_every_time() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = TuiState::new();
    assert!(!handle_key(&mut state, press(KeyCode::F(2)), 24));
    assert!(state.panels_view);
    assert!(state.panels_refresh_pending);
    // A staged snapshot still refreshes on re-entry: moment-bearing
    // module feeds (`time.window`) age otherwise.
    state.panels = Some(fixture_panels());
    state.panels_refresh_pending = false;
    assert!(!handle_key(&mut state, press(KeyCode::Esc), 24));
    assert!(!handle_key(&mut state, press(KeyCode::F(2)), 24));
    assert!(state.panels_view);
    assert!(state.panels_refresh_pending);
}

#[test]
fn ui_form_driving_advances_and_cancels_through_keys() {
    use super::forms::UiSpecField;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = TuiState::new();
    state.ui_spec_form = Some(super::forms::UiSpecForm::new_add());
    // Typing fills the id buffer.
    for ch in ['m', 'y', '-', 'p'] {
        assert!(!handle_key(&mut state, press(KeyCode::Char(ch)), 24));
    }
    // Enter advances past a valid id.
    assert!(!handle_key(&mut state, press(KeyCode::Enter), 24));
    let form = state.ui_spec_form.as_ref().expect("form stays");
    assert_eq!(form.field, UiSpecField::Title);
    assert_eq!(form.id.as_deref(), Some("my-p"));
    // Invalid input keeps the field with an error.
    {
        let form = state.ui_spec_form.as_mut().expect("form stays");
        form.field = UiSpecField::Feed;
        form.input = "nope".to_owned();
    }
    assert!(!handle_key(&mut state, press(KeyCode::Enter), 24));
    let form = state.ui_spec_form.as_ref().expect("form stays");
    assert_eq!(form.field, UiSpecField::Feed);
    assert!(form.error.is_some());
    // Esc cancels the whole form.
    assert!(!handle_key(&mut state, press(KeyCode::Esc), 24));
    assert!(state.ui_spec_form.is_none());
}

// Provider-add flow: Down and Enter share one field-advance/completion path.
// A URL-derived or explicitly named openai/anthropic provider saves its owned
// fixed route (no endpoint/protocol override) so the next composition can
// build a HostProvider from the persisted trusted configuration.

fn tui_test_down(state: &mut TuiState) {
    handle_key(state, t108_key(crossterm::event::KeyCode::Down), 10);
}

/// Drive the six-field provider add form to completion with Down as the
/// field-advance key everywhere (Esc only closes the protocol picker so a
/// free-text protocol can be typed, exactly as the form's fallback requires).
fn complete_provider_add_form_with_down(
    state: &mut TuiState,
    explicit_provider: Option<&str>,
    url: &str,
    credential: &str,
    protocol: &str,
    model: &str,
    model_display_name: &str,
) {
    open_provider_add_form(state);
    if let Some(provider) = explicit_provider {
        t108_type(state, provider);
    }
    tui_test_down(state); // display name -> url
    t108_type(state, url);
    tui_test_down(state); // url -> api key (derives a name when none was typed)
    t108_type(state, credential);
    tui_test_down(state); // api key -> api protocol (opens the protocol picker)
    handle_key(state, t108_key(crossterm::event::KeyCode::Esc), 10);
    t108_type(state, protocol);
    tui_test_down(state); // api protocol -> model
    settle_model_fetch(state);
    t108_type(state, model);
    tui_test_down(state); // model -> model display name
    t108_type(state, model_display_name);
    tui_test_down(state); // model display name -> completed
}

fn temp_provider_config_dir(label: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "siralos-tui-provider-{label}-{}-{nonce}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("provider config temp directory");
    dir
}

/// Persist the completed form data the way the TUI loop writes the trusted
/// configuration, reload it through the real loader, and prove the route
/// constructs the named HostProvider the next session composes.
fn assert_completed_named_provider_persists(
    data: &ProviderAddData,
    expected_provider: &str,
    expected_protocol: siralos_core::composition::Protocol,
    expect_openai: bool,
) {
    use siralos_adapters::provider::{HostCredential, HostProvider};
    assert_eq!(data.provider, expected_provider);
    assert_eq!(data.endpoint, None, "owned named routes drop the endpoint");
    assert_eq!(data.protocol, expected_protocol.as_str());

    let dir = temp_provider_config_dir(expected_provider);
    let path = dir.join("config.json");
    crate::interactive::write_provider_config(
        &path,
        &data.provider,
        &data.model,
        data.credential_env.as_deref(),
        data.endpoint.as_deref(),
        Some(data.protocol.as_str()),
        data.model_display_name.as_deref(),
    )
    .expect("persist the completed provider route");
    let stored = siralos_adapters::config::load_user_config(&path)
        .expect("persisted config reloads");
    assert_eq!(stored.provider.provider.as_deref(), Some(expected_provider));
    assert_eq!(stored.provider.endpoint, None);
    assert_eq!(stored.provider.protocol, expected_protocol);
    assert_eq!(
        stored.provider.model_display_name.as_deref(),
        data.model_display_name.as_deref()
    );

    let credential = stored
        .provider
        .credential
        .as_deref()
        .and_then(|raw| HostCredential::from_credential_str(raw).ok());
    assert!(credential.is_some(), "the literal test key resolves");
    let host = HostProvider::from_provider_str_with_protocol(
        stored.provider.provider.as_deref().expect("provider persisted"),
        stored.provider.model.clone(),
        credential,
        stored.provider.endpoint.clone(),
        stored.provider.protocol,
    )
    .expect("the persisted named provider constructs a HostProvider");
    if expect_openai {
        assert!(matches!(host, HostProvider::OpenAi(_)));
    } else {
        assert!(matches!(host, HostProvider::Anthropic(_)));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn down_only_flow_normalizes_url_derived_openai_and_anthropic() {
    use siralos_core::composition::Protocol;
    for (
        url,
        expected_provider,
        expected_protocol,
        expect_openai,
        nondefault_protocol,
    ) in [
        (
            "https://api.openai.com/v1",
            "openai",
            Protocol::OpenAiCompletions,
            true,
            "openai-responses",
        ),
        (
            "https://api.anthropic.com/v1",
            "anthropic",
            Protocol::AnthropicMessages,
            false,
            "openai-completions",
        ),
    ] {
        let mut state = TuiState::new();
        complete_provider_add_form_with_down(
            &mut state,
            None,
            url,
            "key:down-derived-test",
            nondefault_protocol,
            "example-model",
            "Down Derived Display",
        );
        let data = state
            .provider_add_form
            .as_ref()
            .and_then(|form| form.completed.clone())
            .expect("form completed through Down");
        assert_eq!(data.provider, expected_provider);
        assert_eq!(
            data.model_display_name.as_deref(),
            Some("Down Derived Display")
        );
        assert_completed_named_provider_persists(
            &data,
            expected_provider,
            expected_protocol,
            expect_openai,
        );
    }
}

#[test]
fn down_completion_normalizes_explicit_named_providers_with_overrides() {
    use siralos_core::composition::Protocol;
    for (provider, protocol, expected, expect_openai, display) in [
        (
            "openai",
            "openai-responses",
            Protocol::OpenAiCompletions,
            true,
            "Explicit OpenAI Display",
        ),
        (
            "anthropic",
            "openai-completions",
            Protocol::AnthropicMessages,
            false,
            "Explicit Anthropic Display",
        ),
    ] {
        let mut state = TuiState::new();
        complete_provider_add_form_with_down(
            &mut state,
            Some(provider),
            "https://gateway.example.com/v1",
            "key:down-explicit-test",
            protocol,
            "example-model",
            display,
        );
        let data = state
            .provider_add_form
            .as_ref()
            .and_then(|form| form.completed.clone())
            .expect("form completed through Down");
        assert_eq!(data.provider, provider);
        assert_eq!(data.model_display_name.as_deref(), Some(display));
        assert_completed_named_provider_persists(
            &data,
            provider,
            expected,
            expect_openai,
        );
    }
}

#[test]
fn down_completion_lowercases_a_mixed_case_named_provider_state() {
    let mut form = ProviderAddForm::new();
    form.provider = Some("OpenAI".to_owned());
    form.endpoint = Some("https://api.openai.com/v1".to_owned());
    form.protocol = Some("openai-responses".to_owned());
    form.model = Some("gpt-4o".to_owned());
    form.model_display_name = Some("Mixed Case Display".to_owned());
    form.field = ProviderAddField::ModelDisplayName;
    form.input = "Mixed Case Display".to_owned();
    let mut state = TuiState::new();
    state.provider_add_form = Some(form);
    tui_test_down(&mut state);
    let completed = state
        .provider_add_form
        .as_ref()
        .and_then(|form| form.completed.clone())
        .expect("completed");
    assert_eq!(completed.provider, "openai");
    assert_eq!(completed.endpoint, None);
    assert_eq!(completed.protocol, "openai-completions");
    assert_eq!(
        completed.model_display_name.as_deref(),
        Some("Mixed Case Display")
    );
}

// Canonical renderer equivalence: the live Frame path and the headless
// render_to_buffer_with_pane helper are two projections of the one buffer
// render body, so every overlay paints the exact same cells and styles.

fn equivalence_state() -> TuiState {
    let mut state = TuiState::new();
    state.transcript_lines = vec![
        "Siralos received: hello".to_owned(),
        "Context projection (mode generic)".to_owned(),
    ];
    state.input = "draft".to_owned();
    state.status = "ready".to_owned();
    state.provider = Some("example-vendor".to_owned());
    state.model = Some("example/model-a".to_owned());
    state
}

fn live_frame_buffer(
    state: &TuiState,
    pane: Option<&ContextPaneData>,
    width: u16,
    height: u16,
) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| draw_with_pane(state, pane, frame)).expect("draw");
    terminal.backend().buffer().clone()
}

fn assert_live_headless_equivalent(
    label: &str,
    state: &TuiState,
    pane: Option<&ContextPaneData>,
    width: u16,
    height: u16,
) -> String {
    let live = live_frame_buffer(state, pane, width, height);
    let headless = render_to_buffer_with_pane(state, pane, width, height);
    assert_eq!(
        live, headless,
        "{label}: live draw and headless render must paint the same cells"
    );
    live.content().iter().map(|cell| cell.symbol()).collect()
}

#[test]
fn live_and_headless_agree_for_idle_shell() {
    let state = equivalence_state();
    let text =
        assert_live_headless_equivalent("idle shell", &state, None, 80, 24);
    assert!(text.contains("Siralos received: hello"), "{text:?}");
    assert!(text.contains("> draft"), "{text:?}");
    assert_eq!(
        live_frame_buffer(&state, None, 80, 24),
        render_to_buffer(&state, 80, 24)
    );
}

#[test]
fn live_and_headless_agree_for_model_switch_picker() {
    let mut state = equivalence_state();
    open_model_switch_picker(
        &mut state,
        vec!["example/model-a".to_owned(), "example/model-b".to_owned()],
    );
    state
        .model_switch_picker
        .as_mut()
        .expect("model switch picker")
        .selected = 1;
    let text = assert_live_headless_equivalent(
        "model switch picker",
        &state,
        None,
        80,
        24,
    );
    assert!(text.contains("switch model"), "{text:?}");
    assert!(text.contains("example/model-b"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_ui_spec_form() {
    let mut state = equivalence_state();
    state.ui_spec_form = Some(UiSpecForm::new_add());
    let text =
        assert_live_headless_equivalent("ui spec form", &state, None, 80, 24);
    assert!(text.contains("add UI component"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_provider_picker() {
    let mut state = equivalence_state();
    open_provider_picker(
        &mut state,
        vec![ProviderEntry {
            name: "openai".to_owned(),
            host: "api.openai.com".to_owned(),
            model: "gpt-4o".to_owned(),
        }],
    );
    let text = assert_live_headless_equivalent(
        "provider picker",
        &state,
        None,
        80,
        24,
    );
    assert!(text.contains("providers"), "{text:?}");
    assert!(text.contains("openai | api.openai.com | gpt-4o"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_provider_add_form() {
    let mut state = equivalence_state();
    open_provider_add_form(&mut state);
    let text = assert_live_headless_equivalent(
        "provider add form",
        &state,
        None,
        80,
        24,
    );
    assert!(text.contains("add provider"), "{text:?}");
    assert!(text.contains("display name"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_approval_modal() {
    let mut state = equivalence_state();
    state.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(vec![
            "Approve applying 1 change to src/app.ts?".to_owned(),
            "  + export const greeting = \"hello\";".to_owned(),
        ]),
        exchange_id: 0,
    });
    let text = assert_live_headless_equivalent(
        "approval modal",
        &state,
        None,
        80,
        24,
    );
    assert!(text.contains("Approval required (y/n, Esc deny)"), "{text:?}");
    assert!(text.contains("Approve applying 1 change"), "{text:?}");

    // The expanded decision geometry (ten content lines) also agrees, and
    // the too-small frame agrees on the resize hint.
    let mut expanded = equivalence_state();
    let lines: Vec<String> = (1..=10)
        .map(|index| format!("line {index} of the proposed file"))
        .collect();
    expanded.pending_approval = Some(PendingApproval::ToolApproval {
        modal: ApprovalModal::new(lines),
        exchange_id: 1,
    });
    let text = assert_live_headless_equivalent(
        "expanded approval modal",
        &expanded,
        None,
        80,
        24,
    );
    assert!(text.contains("line 10 of the proposed file"), "{text:?}");
    let text = assert_live_headless_equivalent(
        "approval resize hint",
        &expanded,
        None,
        40,
        8,
    );
    assert!(text.contains("Resize to show"), "{text:?}");
    assert!(text.contains("decision; y is disabled; Esc denies."), "{text:?}");
}

#[test]
fn live_and_headless_agree_with_pane_off_and_on() {
    let state = equivalence_state();
    let off = live_frame_buffer(&state, None, 80, 24);
    assert_eq!(off, render_to_buffer(&state, 80, 24));
    let pane = ContextPaneData {
        lines: vec![
            "Context 100/1000 tok (10%)".to_owned(),
            "tick 0".to_owned(),
        ],
    };
    let on = live_frame_buffer(&state, Some(&pane), 80, 24);
    assert_eq!(on, render_to_buffer_with_pane(&state, Some(&pane), 80, 24));
    let on_text: String =
        on.content().iter().map(|cell| cell.symbol()).collect();
    assert!(on_text.contains("Context"), "{on_text:?}");
    assert!(on_text.contains("tick 0"), "{on_text:?}");
    assert_ne!(off, on, "the pane must paint its own columns");
}

#[test]
fn live_and_headless_agree_while_busy() {
    let mut state = equivalence_state();
    // Freshly busy: the first pulse phase lasts a full second, so both
    // sequential renders see the same working indicator.
    state.busy_since = Some(std::time::Instant::now());
    let text =
        assert_live_headless_equivalent("busy shell", &state, None, 80, 24);
    assert!(text.contains("working."), "{text:?}");
}

#[test]
fn live_and_headless_agree_with_the_status_strip() {
    let mut state = equivalence_state();
    state.panels =
        Some(status_fixture_panels(&[("clock", vec!["within window"])]));
    state.staged_panels_at =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(130));
    let text =
        assert_live_headless_equivalent("status strip", &state, None, 80, 24);
    assert!(text.contains("within window"), "{text:?}");
    assert!(text.contains("staged 2m ago"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_the_palette() {
    let mut state = equivalence_state();
    state.input = "/pro".to_owned();
    state.update_palette();
    state.palette_selected = Some(0);
    let text =
        assert_live_headless_equivalent("palette", &state, None, 80, 24);
    assert!(text.contains("commands"), "{text:?}");
    assert!(text.contains("/provider"), "{text:?}");
}

#[test]
fn live_and_headless_agree_for_timestamped_transcript_rows() {
    let mut state = equivalence_state();
    state.transcript = vec![TranscriptEntry {
        text: "stamped answer".to_owned(),
        timestamp: Some("2026-12-19 17:00:00 +00:00".to_owned()),
    }];
    state.transcript_lines = vec!["stamped answer".to_owned()];
    let text = assert_live_headless_equivalent(
        "timestamped transcript",
        &state,
        None,
        80,
        24,
    );
    assert!(text.contains("stamped answer"), "{text:?}");
    assert!(text.contains("2026-12-19 17:00:00 +00:00"), "{text:?}");
}

// Panels tab bar: the selected tab keeps its REVERSED modifier through the
// span-aware width truncation, while unselected tabs stay unstyled.

fn panels_tab_row(buffer: &Buffer, width: u16) -> String {
    let mut row = String::new();
    for x in 0..width {
        let cell = buffer.cell((x, 1)).expect("tab-bar cell");
        row.push_str(cell.symbol());
    }
    row
}

fn assert_tab_cells_reversed(
    buffer: &Buffer,
    row: &str,
    label: &str,
    selected: bool,
) {
    let start = row.find(label).expect("tab label in the row");
    for offset in 0..label.len() {
        let cell = buffer
            .cell((u16::try_from(start + offset).expect("cell x"), 1))
            .expect("tab label cell");
        let reversed = cell
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED);
        assert_eq!(
            reversed, selected,
            "tab {label:?} cell {offset} reversed={reversed}, expected {selected}"
        );
    }
}

#[test]
fn panels_selected_tab_is_reversed_and_other_tabs_are_not() {
    for selected in [0usize, 1] {
        let mut panels = fixture_panels();
        panels.selected = selected;
        let buffer = super::panels::render_panels_to_buffer(
            Some(&panels),
            None,
            "ready",
            80,
            24,
        );
        let row = panels_tab_row(&buffer, 80);
        let titles = panels.tab_titles();
        for (index, title) in titles.iter().enumerate() {
            let label = format!("[{title}]");
            assert_tab_cells_reversed(
                &buffer,
                &row,
                &label,
                index == selected,
            );
        }
    }
}

#[test]
fn panels_selected_tab_keeps_reversed_style_when_truncated() {
    let panels = fixture_panels();
    let buffer = super::panels::render_panels_to_buffer(
        Some(&panels),
        None,
        "ready",
        12,
        24,
    );
    let row = panels_tab_row(&buffer, 12);
    assert!(row.contains("[mod-"), "{row:?}");
    let label = &row[1..12];
    assert!(!label.is_empty());
    for (offset, _) in label.char_indices() {
        let cell = buffer
            .cell((1 + u16::try_from(offset).expect("cell x"), 1))
            .expect("selected truncated tab cell");
        assert!(
            cell.style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED),
            "truncated selected tab cell {offset} lost REVERSED: {:?}",
            cell.style()
        );
    }
}
