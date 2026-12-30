//! Interactive `/init`: draft the root `AGENTS.md` with a fresh, read-only
//! provider pass and write it only after explicit user confirmation.
//!
//! The draft pass never borrows the live conversation, prompts, plugins, or
//! tools. It builds its own workspace-contained `list`/`search`/`read`
//! registry, so FullAccess and session whitelists do not widen it and ordinary
//! `write`/`edit` remain unable to touch `AGENTS.md` in the default mode.

use super::SessionProvider;
use crate::tui::{SessionMetrics, TuiState, wrap_line_to_width};
use siralos_adapters::atomic::{
    AtomicWriteFailure, MAX_ATOMIC_CONTENT_BYTES, stage_atomic,
};
use siralos_adapters::tool::{
    ReadTool, WorkspaceListTool, WorkspaceSearchTool,
};
use siralos_adapters::workspace::fs::{
    BoundedFileRead, MUTATION_TEMP_PREFIX, read_complete_file_bounded,
};
use siralos_core::identity::sha256_hex;
use siralos_core::projection::ProjectionService;
use siralos_core::projection::capacity::ContextCapacity;
use siralos_core::projection::segments::{SegmentInput, Stability};
use siralos_core::provider::ConversationItem;
use siralos_core::tool::session::ApplicationProjectionConfig;
use siralos_core::tool::{
    ApprovedToolSurface, Conversation, Tool, ToolLoopEvent, ToolRegistry,
};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Maximum UTF-8 bytes accepted for one generated `AGENTS.md` draft.
pub(super) const MAX_AGENTS_INIT_BYTES: usize = 64 * 1024;
/// Maximum draft lines so the complete preview fits the TUI transcript ring.
pub(super) const MAX_AGENTS_DRAFT_LINES: usize = 900;
/// Maximum existing `AGENTS.md` bytes that the atomic compare-and-swap can
/// verify before replacement.
const MAX_EXISTING_AGENTS_BYTES: usize = MAX_ATOMIC_CONTENT_BYTES;
/// Maximum provider tool rounds for one isolated draft pass.
const MAX_INIT_TOOL_ROUNDS: f64 = 8.0;
const AGENTS_FILE_NAME: &str = "AGENTS.md";
const READ_ONLY_TOOL_NAMES: [&str; 3] = ["list", "read", "search"];

/// Host reminder text used only for the `/init` draft request.
const AGENTS_INIT_INSTRUCTIONS: &str = r#"You are drafting the root AGENTS.md file for this repository. Work independently of any earlier conversation. Inspect the repository with the available read-only tools (list, search, read). Describe the project's purpose, layout, real build and test commands, conventions, and constraints that the repository actually supports. Do not invent commands, policies, secrets, or completed work; if something cannot be established, omit it or mark it as uncertain. Do not ask the user questions. Return only the complete raw Markdown content for AGENTS.md: no code fence, no preamble, no explanation, and no trailing commentary. Write and edit tools are unavailable and must not be requested."#;
const AGENTS_INIT_PROMPT: &str = "Draft this repository's root AGENTS.md now.";
pub(super) const AGENTS_INIT_CANCELLED: &str =
    "AGENTS.md drafting was cancelled; no file was written.";
/// TUI review-mode hint appended after the complete draft.
pub(super) const TUI_INIT_REVIEW_HINT: &str = "Type y to write AGENTS.md, or n/Esc to cancel. PageUp/PageDown scrolls this draft.\n";
/// Stdio confirmation prompt appended after the complete draft.
#[cfg(test)]
pub(super) const STDIO_INIT_CONFIRM_PROMPT: &str =
    "Write this AGENTS.md? (y/N)\n";

/// A validated `/init` preview held by the worker until confirmation.
pub(super) struct AgentsInitPending {
    /// Monotonic id correlating one preview with its confirmation.
    pub(super) preview_id: u64,
    /// Validated, bounded Markdown to write.
    pub(super) content: String,
    /// Digest of the root `AGENTS.md` observed at preview time; `None` means
    /// it was absent.
    pub(super) target_sha256: Option<String>,
}

/// What one review-mode keypress means for `/init`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InitReviewKey {
    /// Write the previewed draft.
    Approve,
    /// Drop the draft without writing.
    Deny,
    /// Scroll the transcript preview only.
    Scroll,
    /// Ignore the key while review mode is active.
    Ignore,
}

/// Classify one TUI key while the draft preview awaits a decision.
pub(super) fn classify_init_review_key(
    key: crossterm::event::KeyEvent,
) -> InitReviewKey {
    use crossterm::event::{KeyCode, KeyModifiers};
    let plain =
        !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Char('y' | 'Y') if plain => InitReviewKey::Approve,
        KeyCode::Char('n' | 'N') if plain => InitReviewKey::Deny,
        KeyCode::Esc => InitReviewKey::Deny,
        KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::Home
        | KeyCode::End => InitReviewKey::Scroll,
        _ => InitReviewKey::Ignore,
    }
}

/// What the TUI must do with the worker after one review key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InitReviewAction {
    /// The user approved the preview with this id.
    Approve(u64),
    /// The user declined the preview with this id.
    Deny(u64),
}

/// Apply one review key to frontend state and return a write decision.
///
/// Only an explicit `y`/`Y` returns [`InitReviewAction::Approve`]. `n`/`N`
/// and Esc clear the review and return `Deny`; scroll keys only move the
/// draft view; every other key is ignored without leaving review mode.
pub(super) fn apply_init_review_key(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
    width: u16,
    height: u16,
) -> Option<InitReviewAction> {
    let preview_id = state.init_confirmation?;
    match classify_init_review_key(key) {
        InitReviewKey::Approve => {
            clear_init_review(state);
            Some(InitReviewAction::Approve(preview_id))
        }
        InitReviewKey::Deny => {
            clear_init_review(state);
            Some(InitReviewAction::Deny(preview_id))
        }
        InitReviewKey::Scroll => {
            apply_init_review_scroll(state, key, width, height);
            None
        }
        InitReviewKey::Ignore => None,
    }
}

/// Clear review state and any half-typed input when the review ends.
fn clear_init_review(state: &mut TuiState) {
    state.init_confirmation = None;
    state.init_preview_text.clear();
    state.input.clear();
    state.palette = None;
    state.palette_selected = None;
    state.scroll_offset = 0;
}

/// Wrapped display rows of the complete preview at the transcript width.
///
/// Mirrors the transcript renderer: one stored line per newline and
/// `wrap_line_to_width` for every line. The trailing newline ends the last
/// stored line and is not an extra empty entry.
fn init_preview_rows(text: &str, width: u16) -> usize {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let width = usize::from(width.max(1));
    body.split('\n')
        .map(|line| {
            wrap_line_to_width(
                &crate::sanitize::sanitize_for_display(line),
                width,
            )
            .len()
        })
        .sum()
}

/// Highest scroll offset needed to reach the first preview row.
///
/// The transcript renderer scrolls over wrapped rows, while the ordinary
/// key handler caps at stored-entry count. The preview's own row count is
/// cheap (the draft is bounded), so review may scroll far enough to see the
/// complete draft even when long lines wrap many rows.
pub(super) fn init_review_scroll_limit(
    state: &TuiState,
    width: u16,
    height: u16,
) -> u16 {
    let rows = init_preview_rows(&state.init_preview_text, width);
    let needed = rows
        .saturating_sub(usize::from(height))
        .min(usize::from(u16::MAX)) as u16;
    state.max_scroll(height).max(needed)
}

/// Move the transcript view over the active preview with wrapped-row limits.
fn apply_init_review_scroll(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
    width: u16,
    height: u16,
) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let limit = init_review_scroll_limit(state, width, height);
    match key.code {
        KeyCode::PageUp => {
            state.scroll_offset =
                state.scroll_offset.saturating_add(10).min(limit);
        }
        KeyCode::PageDown => {
            state.scroll_offset = state.scroll_offset.saturating_sub(10);
        }
        KeyCode::Up if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            if state.scroll_offset < limit {
                state.scroll_offset += 1;
            }
        }
        KeyCode::Down if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.scroll_offset = state.scroll_offset.saturating_sub(1);
        }
        KeyCode::Home => state.scroll_offset = limit,
        KeyCode::End => state.scroll_offset = 0,
        _ => {}
    }
}

/// Read the current root `AGENTS.md` state without returning its contents.
///
/// Absence is `None`; a regular file is its SHA-256 digest. Symlinks,
/// special files, unreadable files, and files larger than the atomic
/// compare-and-swap bound are refused.
pub(super) fn observe_target(root: &Path) -> Result<Option<String>, String> {
    let target = root.join(AGENTS_FILE_NAME);
    match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(_) => Err("AGENTS.md could not be inspected; nothing was written.".to_owned()),
        Ok(metadata)
            if metadata.file_type().is_symlink() || !metadata.is_file() =>
        {
            Err(
                "AGENTS.md must be a regular file; refusing to replace a symlink or special file."
                    .to_owned(),
            )
        }
        Ok(_) => match read_complete_file_bounded(
            &target,
            MAX_EXISTING_AGENTS_BYTES,
        ) {
            BoundedFileRead::Complete(bytes) => Ok(Some(sha256_hex(&bytes))),
            BoundedFileRead::TooLarge => Err(
                "AGENTS.md is too large to verify safely; nothing was written."
                    .to_owned(),
            ),
            BoundedFileRead::NotReadable => Err(
                "AGENTS.md must be a regular file; refusing to replace a symlink or special file."
                    .to_owned(),
            ),
            BoundedFileRead::IoError(_) => {
                Err("AGENTS.md could not be read; nothing was written.".to_owned())
            }
        },
    }
}

/// Normalize and validate one raw model draft.
///
/// A single outer Markdown fence is removed when the model wrapped the whole
/// response. The result is a non-empty UTF-8 Markdown file within the host
/// byte and display-line bounds, terminated by a newline when the byte bound
/// leaves room.
pub(super) fn normalize_draft(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "AGENTS.md drafting failed: the model returned an empty draft."
                .to_owned(),
        );
    }
    let body = strip_outer_fence(trimmed).unwrap_or(trimmed);
    // The preview and the written file must be the same text. Normalize CRLF
    // first, then apply the shared terminal sanitizer so escape sequences and
    // other C0 controls are removed or made visible BEFORE the user approves
    // the draft. Newlines and tabs survive, and the display pass is idempotent.
    let normalized = crate::sanitize::sanitize_for_display(
        &body.trim().replace("\r\n", "\n"),
    );
    let mut content = normalized.trim().to_owned();
    if content.is_empty() {
        return Err(
            "AGENTS.md drafting failed: the model returned an empty draft."
                .to_owned(),
        );
    }
    if content.contains('\0') {
        return Err(
            "AGENTS.md drafting failed: the draft contains a NUL byte."
                .to_owned(),
        );
    }
    if !content.ends_with('\n') && content.len() < MAX_AGENTS_INIT_BYTES {
        content.push('\n');
    }
    if content.len() > MAX_AGENTS_INIT_BYTES {
        return Err(format!(
            "AGENTS.md drafting failed: the draft exceeds the {MAX_AGENTS_INIT_BYTES}-byte bound."
        ));
    }
    if content.lines().count() > MAX_AGENTS_DRAFT_LINES {
        return Err(format!(
            "AGENTS.md drafting failed: the draft exceeds the {MAX_AGENTS_DRAFT_LINES}-line preview bound."
        ));
    }
    Ok(content)
}

/// Strip one fence that wraps the entire response.
fn strip_outer_fence(trimmed: &str) -> Option<&str> {
    let first_end = trimmed.find('\n')?;
    let first = trimmed[..first_end].trim().to_ascii_lowercase();
    if !matches!(first.as_str(), "```" | "```md" | "```markdown") {
        return None;
    }
    let last_start = trimmed.rfind('\n')?;
    if last_start <= first_end || trimmed[last_start + 1..].trim() != "```" {
        return None;
    }
    Some(&trimmed[first_end + 1..last_start])
}

/// Render the complete draft body shown before confirmation.
pub(super) fn preview_document(
    content: &str,
    replaces_existing: bool,
) -> String {
    let mut out = String::new();
    if replaces_existing {
        out.push_str(
            "AGENTS.md draft (the existing root AGENTS.md will be replaced after confirmation):\n\n",
        );
    } else {
        out.push_str(
            "AGENTS.md draft (creates the root AGENTS.md after confirmation):\n\n",
        );
    }
    out.push_str(content);
    out
}

/// Run the isolated, tool-using draft pass and return validated Markdown.
///
/// The fresh `Conversation` has no access to the live history, personal or
/// project prompts, skills, plugins, hooks, permissions, or whitelist. Its
/// registry contains only default-mode, workspace-contained built-in
/// `list`/`search`/`read` tools. Provider accounting still uses the live
/// session metrics through the take-once harvest seam.
pub(super) fn draft_content(
    provider: &SessionProvider,
    metrics: &mut SessionMetrics,
    workspace_root: &Path,
    cancelled: Arc<AtomicBool>,
) -> Result<String, String> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(AGENTS_INIT_CANCELLED.to_owned());
    }
    let unavailable =
        || "the workspace root could not be resolved for drafting".to_owned();
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(
            WorkspaceListTool::new(workspace_root)
                .map_err(|_| unavailable())?,
        ),
        Box::new(
            WorkspaceSearchTool::new(workspace_root)
                .map_err(|_| unavailable())?,
        ),
        Box::new(ReadTool::new(workspace_root).map_err(|_| unavailable())?),
    ];
    let registry = ToolRegistry::new(tools).map_err(|_| {
        "the read-only AGENTS.md draft tools could not be registered"
            .to_owned()
    })?;
    let allowed: Vec<String> =
        READ_ONLY_TOOL_NAMES.iter().map(|name| (*name).to_owned()).collect();
    let projection = ApplicationProjectionConfig {
        capacity: Some(ContextCapacity::default()),
        segments: vec![SegmentInput {
            id: "siralos-agents-init".to_owned(),
            stability: Stability::Stable,
            title: "AGENTS.md draft".to_owned(),
            content: AGENTS_INIT_INSTRUCTIONS.to_owned(),
        }],
        allowed_tool_names: Some(allowed.clone()),
        ..ApplicationProjectionConfig::default()
    };
    let mut conversation = Conversation::new(
        provider,
        &registry,
        Some(ApprovedToolSurface::new(allowed)),
        Some(MAX_INIT_TOOL_ROUNDS),
    )
    .with_projection(ProjectionService::new(), projection);
    conversation.set_external_cancel_flag(Arc::clone(&cancelled));
    conversation.send_prompt(AGENTS_INIT_PROMPT.to_owned()).map_err(
        |error| format!("AGENTS.md drafting could not start: {error}"),
    )?;
    let mut terminal: Option<Result<(), String>> = None;
    while let Some(event) = conversation.poll_event() {
        provider.harvest_round(metrics);
        match event {
            ToolLoopEvent::ResponseCompleted => terminal = Some(Ok(())),
            ToolLoopEvent::ResponseCancelled => {
                terminal = Some(Err(AGENTS_INIT_CANCELLED.to_owned()));
            }
            ToolLoopEvent::ResponseFailed { message } => {
                terminal =
                    Some(Err(format!("AGENTS.md drafting failed: {message}")));
            }
            _ => {}
        }
        if cancelled.load(Ordering::SeqCst) {
            conversation.cancel();
        }
    }
    provider.harvest_round(metrics);
    if cancelled.load(Ordering::SeqCst) {
        return Err(AGENTS_INIT_CANCELLED.to_owned());
    }
    match terminal {
        Some(Ok(())) => {}
        Some(Err(message)) => return Err(message),
        None => {
            return Err(
                "AGENTS.md drafting failed: the provider did not finish."
                    .to_owned(),
            );
        }
    }
    let Some(ConversationItem::AssistantMessage { content }) =
        conversation.history().last()
    else {
        return Err(
            "AGENTS.md drafting failed: the model did not return a complete draft."
                .to_owned(),
        );
    };
    normalize_draft(content)
}

/// Recheck the previewed target and atomically write the approved draft.
///
/// A changed, removed, or newly created target is refused before staging. The
/// final commit is compare-and-swap on the previewed digest (or on absence),
/// and the bytes are verified after the rename. Only the hardcoded root
/// `AGENTS.md` name is ever passed to the writer.
pub(super) fn write_confirmed(
    root: &Path,
    pending: &AgentsInitPending,
) -> Result<String, String> {
    let current = observe_target(root)?;
    if current != pending.target_sha256 {
        return Err(
            "AGENTS.md changed after the preview; nothing was written. Run /init again."
                .to_owned(),
        );
    }
    let replaces_existing = pending.target_sha256.is_some();
    let staged = stage_atomic(
        root,
        AGENTS_FILE_NAME,
        MUTATION_TEMP_PREFIX,
        pending.content.as_bytes(),
        Some(0o600),
    )
    .map_err(|error| write_failure(&error))?;
    let committed = match &pending.target_sha256 {
        Some(digest) => staged.commit_if_digest(digest),
        None => staged.commit_if_absent(),
    };
    if let Err(error) = committed {
        return Err(write_failure(&error));
    }
    match read_complete_file_bounded(
        &root.join(AGENTS_FILE_NAME),
        MAX_AGENTS_INIT_BYTES,
    ) {
        BoundedFileRead::Complete(bytes)
            if bytes == pending.content.as_bytes() => {}
        _ => {
            return Err(
                "AGENTS.md was written but could not be verified; inspect it before relying on it."
                    .to_owned(),
            );
        }
    }
    let verb = if replaces_existing { "Replaced" } else { "Wrote" };
    Ok(format!(
        "{verb} AGENTS.md ({} bytes). Restart Siralos to apply the new instructions.\n",
        pending.content.len()
    ))
}

/// Public, path-free wording for every atomic failure class.
fn write_failure(error: &AtomicWriteFailure) -> String {
    match error {
        AtomicWriteFailure::TargetChanged { .. }
        | AtomicWriteFailure::TargetIsNotARegularFile { .. }
        | AtomicWriteFailure::ParentChanged { .. } => {
            "AGENTS.md changed after the preview; nothing was written. Run /init again."
                .to_owned()
        }
        AtomicWriteFailure::Staged { .. }
        | AtomicWriteFailure::StagedTooLarge { .. }
        | AtomicWriteFailure::StagedIdentityUnverifiable { .. }
        | AtomicWriteFailure::RequestedNameMismatch { .. }
        | AtomicWriteFailure::TargetUnreadable { .. } => {
            "AGENTS.md could not be written safely; nothing was changed."
                .to_owned()
        }
        AtomicWriteFailure::ReplaceFailed { .. } => {
            "AGENTS.md could not be replaced; the previous file was left in place."
                .to_owned()
        }
    }
}
