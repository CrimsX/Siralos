//! Key and mouse handling: turn keys, scrolling, palette completion,
//! and input acceptance for [`TuiState`].

use super::{
    MAX_INPUT_BYTES, TuiState, command_catalog_for, local_timestamp_now,
};

/// Compute the longest common prefix among non-empty strings (case-sensitive,
/// char-level). Empty input returns empty.
fn longest_common_prefix(strs: &[String]) -> String {
    if strs.is_empty() {
        return String::new();
    }
    let mut prefix = strs[0].clone();
    for s in &strs[1..] {
        let mut new_len = 0;
        for (a, b) in prefix.chars().zip(s.chars()) {
            if a == b {
                new_len += a.len_utf8();
            } else {
                break;
            }
        }
        prefix.truncate(new_len);
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

/// Handle Tab completion for the palette (C5 + I2): when input starts with `/` and
/// there are matches, Tab completes the typed prefix. If a palette entry is
/// selected (I2), Tab completes to that entry and clears the palette; otherwise
/// one match -> full, multiple -> common prefix. No match is a no-op.
fn complete_palette_prefix(state: &mut TuiState) {
    if !state.input.starts_with('/') {
        return;
    }
    // I2: Tab on a selected entry completes to that entry and clears palette.
    if let Some(idx) = state.palette_selected {
        if let Some(palette) = &state.palette {
            if let Some((name, _)) = palette.get(idx) {
                state.input = name.clone();
                state.palette = None;
                state.palette_selected = None;
                return;
            }
        }
    }
    let prefix_lower = state.input.to_ascii_lowercase();
    let matches: Vec<String> = command_catalog_for(&state.skills)
        .into_iter()
        .filter(|(name, _)| {
            name.to_ascii_lowercase().starts_with(&prefix_lower)
        })
        .map(|(name, _)| name)
        .collect();
    if matches.is_empty() {
        return;
    }
    if matches.len() == 1 {
        state.input = matches[0].clone();
    } else {
        let common = longest_common_prefix(&matches);
        if common.len() > state.input.len() {
            state.input = common;
        }
    }
    state.update_palette();
}

/// Handle one key pressed WHILE a turn is running (S2 chunk 4b + S3b).
///
/// The input line is busy with the model, so the keys mean: typed characters
/// and backspace are kept as type-ahead for the next prompt, the arrows
/// expand and collapse the thinking block (so thinking is readable MID
/// FLIGHT, not only after the turn), and Esc asks for an interrupt.
///
/// Returns true for Esc or Ctrl+C -- the caller owns cancellation. An idle
/// Ctrl+C remains the loop's exit key.
#[must_use]
pub fn apply_turn_key(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    if key.kind != crossterm::event::KeyEventKind::Press {
        return false;
    }
    // A chorded key belongs to the loop, not to the type-ahead: Ctrl+C
    // interrupts an active turn, and folding it into the prompt would kill
    // it for the whole turn.
    if key.code == KeyCode::Char('c')
        && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        return true;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL)
        || key.modifiers.contains(KeyModifiers::ALT)
    {
        return false;
    }
    match key.code {
        KeyCode::Esc => true,
        KeyCode::Char(ch) => {
            if state.input.len() + ch.len_utf8() <= MAX_INPUT_BYTES {
                state.input.push(ch);
            }
            false
        }
        KeyCode::Backspace => {
            state.input.pop();
            false
        }
        KeyCode::Right => {
            if !state.reasoning.trim().is_empty() {
                state.reasoning_expanded = true;
            }
            false
        }
        KeyCode::Left => {
            state.reasoning_expanded = false;
            false
        }
        _ => false,
    }
}
/// Take the submitted input: clear the box and the palette, echo the line
/// into the transcript, and report the line to run (`None` for an empty
/// submit).
///
/// Owner QoL 2026-09-12 (S1): this was inline in the TUI loop, which is why
/// "pressing Enter should clear the message" had no test behind it. The
/// state change is pure and tested here; the loop only composes the status
/// line and dispatches.
#[must_use]
pub fn accept_submitted_input(state: &mut TuiState) -> Option<String> {
    let line = std::mem::take(&mut state.input);
    state.palette = None;
    state.palette_selected = None;
    if line.trim().is_empty() {
        return None;
    }
    let echo = format!("> {}", crate::sanitize::sanitize_for_display(&line));
    state.push_line_stamped(echo, Some(local_timestamp_now()));
    Some(line)
}

/// Handle a key event for the input line and scroll state. Returns true if the
/// Enter key was pressed (caller should submit `state.input`).
/// While a modal is pending this function returns `false` for all keys
/// (callers must route through [`handle_modal_key`](super::approval::handle_modal_key) first — no typing through
/// a modal).
pub fn handle_key(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
    viewport_height: u16,
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    if state
        .pending_approval
        .as_ref()
        .and_then(|approval| approval.modal())
        .is_some()
    {
        // T2: while a modal is pending, ALL other keys are ignored.
        return false;
    }
    if key.kind != crossterm::event::KeyEventKind::Press {
        return false;
    }
    match (key.code, key.modifiers) {
        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => {
            // Ctrl+C is handled by the outer loop as exit, not here.
            false
        }
        (KeyCode::Right, _) => {
            // S3b: expand the thinking block (no-op when nothing streamed).
            if !state.reasoning.trim().is_empty() {
                state.reasoning_expanded = true;
            }
            false
        }
        (KeyCode::Left, _) => {
            state.reasoning_expanded = false;
            false
        }
        (KeyCode::Esc, _) => {
            // Esc clears palette/picker context or input. Also clears selection/history.
            if state.palette.is_some() {
                state.input.clear();
                state.palette = None;
                state.palette_selected = None;
                state.update_palette();
            } else {
                // When palette is None, Esc clears history navigation state as well
                state.history_index = None;
                state.history_draft = None;
            }
            false
        }
        (KeyCode::Tab, _) | (KeyCode::BackTab, _) => {
            // C5 Tab + I2 Tab with selection: if a palette entry is selected, complete to it and clear palette.
            complete_palette_prefix(state);
            false
        }
        (KeyCode::Up, _) => {
            // I2: when palette is Some, Up navigates palette selection
            if let Some(catalog) = &state.palette {
                if !catalog.is_empty() {
                    // Palette navigation mode
                    let len = catalog.len();
                    state.palette_selected =
                        Some(match state.palette_selected {
                            None => len - 1,
                            Some(0) => len - 1,
                            Some(idx) => idx - 1,
                        });
                    return false;
                }
            }
            // Owner ruling 2026-09-12: mouse capture is OFF by default, so
            // the terminal turns the wheel into arrow keys in the alternate
            // screen. An EMPTY prompt with a scrollable transcript treats
            // plain Up/Down as wheel steps; history stays on Ctrl+Up/Down
            // and on any non-empty input.
            if state.palette.is_none()
                && state.input.is_empty()
                && !key.modifiers.contains(KeyModifiers::CONTROL)
            {
                let max = state.max_scroll(viewport_height);
                if state.scroll_offset < max {
                    state.scroll_offset += 1;
                    return false;
                }
            }
            // I4: when palette is None, Up navigates history
            if state.palette.is_none() {
                if state.prompt_history.is_empty() {
                    return false;
                }
                if state.history_index.is_none() {
                    // Entering history navigation — save draft
                    state.history_draft = Some(state.input.clone());
                    let last = state.prompt_history.len() - 1;
                    state.history_index = Some(last);
                    state.input = state.prompt_history[last].clone();
                    state.update_palette();
                } else if let Some(idx) = state.history_index {
                    if idx > 0 {
                        let prev = idx - 1;
                        state.history_index = Some(prev);
                        state.input = state.prompt_history[prev].clone();
                        state.update_palette();
                    }
                    // at 0, stay
                }
            }
            false
        }
        (KeyCode::Down, _) => {
            // I2: when palette is Some, Down navigates palette selection
            if let Some(catalog) = &state.palette {
                if !catalog.is_empty() {
                    let len = catalog.len();
                    state.palette_selected =
                        Some(match state.palette_selected {
                            None => 0,
                            Some(idx) if idx + 1 >= len => 0,
                            Some(idx) => idx + 1,
                        });
                    return false;
                }
            }
            if state.palette.is_none()
                && state.input.is_empty()
                && !key.modifiers.contains(KeyModifiers::CONTROL)
                && state.scroll_offset > 0
            {
                state.scroll_offset -= 1;
                return false;
            }
            // I4: when palette is None, Down navigates history forward / restores draft
            if state.palette.is_none() {
                if let Some(idx) = state.history_index {
                    if idx + 1 < state.prompt_history.len() {
                        let next = idx + 1;
                        state.history_index = Some(next);
                        state.input = state.prompt_history[next].clone();
                        state.update_palette();
                    } else {
                        // Past newest — restore draft
                        state.history_index = None;
                        let draft =
                            state.history_draft.take().unwrap_or_default();
                        state.input = draft;
                        state.update_palette();
                    }
                }
            }
            false
        }
        (KeyCode::Enter, _) => {
            // I2: Enter on a selected palette entry fills input and clears palette (no submit)
            if let Some(selected) = state.palette_selected {
                if let Some(catalog) = &state.palette {
                    if let Some((name, _)) = catalog.get(selected) {
                        state.input = name.clone();
                        state.palette = None;
                        state.palette_selected = None;
                        return false;
                    }
                }
            }
            // I4: push non-slash prompts to history on submit (bounded, per-session)
            if !state.input.trim().is_empty() && !state.input.starts_with('/')
            {
                let to_push = state.input.clone();
                state.push_history(to_push);
            } else {
                // For slash commands, clear history navigation state but don't push
                state.history_index = None;
                state.history_draft = None;
            }
            true
        }
        (KeyCode::Backspace, _) => {
            state.input.pop();
            state.update_palette();
            false
        }
        (KeyCode::Char(ch), _) => {
            if state.input.len() + ch.len_utf8() <= MAX_INPUT_BYTES {
                state.input.push(ch);
            }
            state.update_palette();
            false
        }
        (KeyCode::PageUp, _) => {
            let max = state.max_scroll(viewport_height);
            state.scroll_offset =
                (state.scroll_offset.saturating_add(10)).min(max);
            false
        }
        (KeyCode::PageDown, _) => {
            state.scroll_offset = state.scroll_offset.saturating_sub(10);
            false
        }
        _ => false,
    }
}
