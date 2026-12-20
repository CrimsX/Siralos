//! Opt-in Windows desktop over the shared Host worker.
//!
//! The desktop is presentation only. It sends [`WorkerCommand::Prompt`] and
//! renders real [`WorkerEvent::Session`] outcomes; the worker thread composes
//! the same read-only scoped session the terminal frontend uses, so the active
//! Read policy, tool effects, cancellation, and shutdown stay Host-owned.
//!
//! The window is intentionally small: one conversation transcript, one
//! built-in Tool Failures view, the existing worker's cancellation and
//! shutdown, a native single-file picker for one exact outside path, and an
//! Allow Once / Cancel confirmation for the Host's outside-read request.
//! Other pending approvals are still refused through the existing exchange.
//! The Tool Failures pane renders the application's own failure records: the
//! worker transports a bounded snapshot of that ledger, so the pane shows the
//! same 64-record cap, sequence order, typed status, and bounded detail the
//! application holds. The pane has two widths, and the single width choice is
//! saved per effective Profile beside the trusted user configuration. The one
//! explicit local `/ui-preview <id>` command shares the TUI grammar and
//! dispatches the worker's existing preview report; it never becomes a prompt.
//! The recovery preview window is a local read-only view: the user types one
//! stage directory, the worker runs the same read-only Keep probe the CLI
//! preview uses, and this window renders the facts from the dedicated
//! [`WorkerEvent::RecoveryPreview`] event. It writes nothing, installs nothing,
//! and spawns nothing; installation stays `siralos recovery keep`.

#[cfg(test)]
mod failure_tests;
mod layout;
mod read_picker;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

pub(crate) use layout::LayoutStore;
use layout::{FailuresWidth, WINDOW_WIDTH, geometry};
use native_windows_gui as nwg;
use siralos_adapters::recovery::preview::render_preview_view;
use siralos_adapters::recovery::probe::RecoveryPreview;
use siralos_core::tool::{
    ApprovalVerdict, FailureRecord, MAX_FAILURE_DETAIL_BYTES, ToolLoopEvent,
};

use crate::interactive::{
    desktop_ui_preview_argument, render_startup_notices,
};
use crate::sanitize::{TerminalSanitizer, sanitize_for_display};
use crate::session_worker::{
    MAX_COMMAND_STRING_BYTES, PromptDelivery, WorkerCommand, WorkerEvent,
    WorkerHandle, spawn_worker_with_scope,
};

const WINDOW_TITLE: &str = "Siralos Desktop Proof";
const MAX_CHAT_BYTES: usize = 256 * 1024;
const POLL_INTERVAL_MILLIS: u32 = 50;
const PROMPT_TOO_LONG: &str = "Prompt is too long. Shorten it and send again.";
const WORKER_UNAVAILABLE: &str =
    "Worker is unavailable; the prompt was not applied.";
/// The local notice for a preview command that did not enter the worker queue.
const PREVIEW_UNAVAILABLE: &str =
    "Worker is unavailable; the preview was not applied.";
/// The initial hint in the read-only recovery preview window.
const RECOVERY_PREVIEW_HINT: &str = "Enter a stage directory and choose Preview to show a read-only recovery preview.";
/// Notice for a preview request with an empty stage field.
const RECOVERY_PREVIEW_EMPTY: &str = "Enter a stage directory to preview.";
/// Notice after a preview request enters the worker queue.
const RECOVERY_PREVIEW_REQUESTED: &str = "Read-only preview requested.";
/// Notice for a stage path over the shared worker command bound.
const RECOVERY_PREVIEW_TOO_LONG: &str =
    "Stage path is too long. Shorten it and try again.";
/// Notice when the worker command could not be queued.
const RECOVERY_PREVIEW_UNAVAILABLE: &str =
    "Worker is unavailable; the preview was not requested.";
/// The one approval the desktop can grant: the Host's prepared outside read.
const OUTSIDE_READ_TOOL: &str = "outside.read";

/// One side effect a rendered worker event asks the window to perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DesktopAction {
    /// Refuse one pending tool approval through the existing exchange.
    DenyApproval(u64),
    /// Open the native single-file picker and deliver its path or `None`.
    ChooseOutsidePath(u64),
    /// Show the explicit Allow Once / Cancel confirmation for this exact
    /// Host-supplied outside-read request.
    ConfirmOutsideRead {
        /// Exchange id the verdict delivery references.
        id: u64,
        /// Sanitized Host request lines for the confirmation.
        lines: Vec<String>,
    },
}

/// The presentation state derived only from worker events.
///
/// Keeping this separate from the native controls makes the event-to-view
/// mapping testable without opening a window, while the real worker still owns
/// every decision that produced the event.
#[derive(Debug, Default)]
pub(crate) struct DesktopView {
    chat: String,
    failures: Vec<FailureRecord>,
    recovery_preview: Option<RecoveryPreview>,
    status: String,
    revision: u64,
    sanitizer: TerminalSanitizer,
    assistant_open: bool,
    busy: bool,
    startup_notices_rendered: bool,
    ready: bool,
}

impl DesktopView {
    /// A view that reports the worker is still starting.
    pub(crate) fn new() -> Self {
        Self {
            status: "Starting worker...".to_owned(),
            revision: 1,
            ..Self::default()
        }
    }

    /// The bounded conversation transcript.
    pub(crate) fn chat(&self) -> &str {
        &self.chat
    }

    /// The built-in Tool Failures view contents.
    ///
    /// One `{sequence}. [{status}] {tool} ({call_id}): {detail}` line per
    /// transported record, oldest first. The application owns the cap, the
    /// order, the typed status, and the detail bound; this view renders its
    /// records and sanitizes every untrusted part at this output boundary.
    pub(crate) fn failures(&self) -> String {
        let mut text = String::new();
        for failure in &self.failures {
            text.push_str(&failure.sequence().to_string());
            text.push_str(". [");
            // The status is the closed Host vocabulary, rendered verbatim.
            text.push_str(failure.status());
            text.push_str("] ");
            text.push_str(&single_line(&sanitize_for_display(
                failure.tool_name(),
            )));
            text.push_str(" (");
            text.push_str(&single_line(&sanitize_for_display(
                failure.call_id(),
            )));
            text.push_str("): ");
            // The ledger already flattened this detail to one line and bounded
            // it. Sanitizing can EXPAND a control character ("^A"), so
            // re-bounding here would cut the text and drop the ledger's
            // truncation marker; the raw ledger bound is the only truncation.
            text.push_str(&sanitize_for_display(failure.detail()));
            text.push('\n');
        }
        text
    }

    /// The latest read-only recovery preview delivered by the worker.
    pub(crate) fn recovery_preview(&self) -> Option<&RecoveryPreview> {
        self.recovery_preview.as_ref()
    }

    /// The dedicated read-only recovery preview view contents.
    ///
    /// The facts and the fresh ledger-rendered report body come from the
    /// shared adapter renderer; this view renders no report file itself.
    pub(crate) fn recovery_preview_text(&self) -> String {
        match self.recovery_preview() {
            Some(preview) => recovery_preview_document_for_display(
                &render_preview_view(preview),
            ),
            None => RECOVERY_PREVIEW_HINT.to_owned(),
        }
    }

    /// The current Host status line.
    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    /// A monotonically increasing visible-state counter.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the worker has reported itself ready.
    pub(crate) fn ready(&self) -> bool {
        self.ready
    }

    /// Record that the Tool Failures width was saved.
    ///
    /// The layout has one host token (ADR 0045 S4), so the notice names the
    /// desktop rather than a composition the width is keyed to.
    pub(crate) fn note_layout_saved(&mut self, width: FailuresWidth) {
        self.append_chat(&format!(
            "[layout] Tool Failures width {}; saved for this desktop.\n",
            width.description()
        ));
    }

    /// Record that the width changed but the choice could not be saved.
    pub(crate) fn note_layout_save_failed(
        &mut self,
        width: FailuresWidth,
        message: &str,
    ) {
        self.append_chat(&format!(
            "[layout] Tool Failures width {}; not saved: {}.\n",
            width.description(),
            sanitize_for_display(message)
        ));
    }

    /// Record that an existing layout document was refused.
    pub(crate) fn note_layout_problem(&mut self, message: &str) {
        self.append_chat(&format!(
            "[layout] saved width not applied: {}.\n",
            sanitize_for_display(message)
        ));
    }

    /// Whether a turn is currently in flight.
    pub(crate) fn busy(&self) -> bool {
        self.busy
    }

    /// Record the user's prompt before the worker starts the turn.
    pub(crate) fn note_prompt(&mut self, prompt: &str) {
        self.close_assistant();
        self.append_chat(&format!("You: {prompt}\n"));
        self.busy = true;
    }

    /// Record a local refusal without claiming the turn ran.
    pub(crate) fn note_local(&mut self, message: &str) {
        self.append_chat(&format!("{message}\n"));
    }

    /// Record that the user asked the Host to cancel.
    pub(crate) fn note_cancel_requested(&mut self) {
        self.append_chat("[cancel requested]\n");
    }

    /// Record the picker outcome without ever echoing the selected path.
    pub(crate) fn note_outside_path_delivered(&mut self, selected: bool) {
        if selected {
            self.append_chat(
                "[outside] file selected for one-time preparation.\n",
            );
        } else {
            self.append_chat("[outside] file selection cancelled.\n");
        }
    }

    /// Record the outside-read verdict that was actually delivered.
    pub(crate) fn note_outside_read_verdict(
        &mut self,
        approved: bool,
        delivered: bool,
    ) {
        if !delivered {
            self.append_chat(
                "[outside] approval is no longer pending; no verdict was delivered.\n",
            );
        } else if approved {
            self.append_chat("Outside read allowed once.\n");
        } else {
            self.append_chat("Outside read approval cancelled.\n");
        }
    }

    /// Apply one worker event and return the action it requires.
    pub(crate) fn apply(
        &mut self,
        event: WorkerEvent,
    ) -> Option<DesktopAction> {
        match event {
            WorkerEvent::Session(event) => {
                self.apply_session(event);
                None
            }
            WorkerEvent::Ready(status) => {
                self.status = sanitize_for_display(&status.status);
                self.ready = true;
                if !self.startup_notices_rendered {
                    self.startup_notices_rendered = true;
                    self.append_chat(&render_startup_notices(
                        &status.startup_notices,
                    ));
                }
                self.bump();
                None
            }
            WorkerEvent::Failed(message) => {
                self.close_assistant();
                self.append_chat(&format!(
                    "Worker: {}\n",
                    sanitize_for_display(&message)
                ));
                self.busy = false;
                None
            }
            WorkerEvent::Stopped => {
                self.close_assistant();
                self.append_chat("Worker stopped.\n");
                self.busy = false;
                None
            }
            WorkerEvent::Report(text) => {
                self.close_assistant();
                self.append_chat(&sanitize_for_display(&text));
                None
            }
            WorkerEvent::Failures(records) => {
                // Replace, never merge: the application ledger stays the one
                // authority for sequence, order, bounds, and eviction, so this
                // view holds exactly the records the application holds.
                self.failures = records.into_vec();
                self.bump();
                None
            }
            WorkerEvent::RecoveryPreview(preview) => {
                // Replace the dedicated view state only; never append to the
                // conversation or claim a turn.
                self.recovery_preview = Some(*preview);
                self.bump();
                None
            }
            WorkerEvent::ApprovalRequest { id, tool_name, lines } => {
                self.close_assistant();
                if tool_name == OUTSIDE_READ_TOOL {
                    let lines = lines
                        .iter()
                        .map(|line| sanitize_for_display(line))
                        .collect();
                    self.append_chat(
                        "Choose Allow Once or Cancel for the outside read.\n",
                    );
                    Some(DesktopAction::ConfirmOutsideRead { id, lines })
                } else {
                    self.append_chat(&format!(
                        "Desktop denied approval for {}.\n",
                        sanitize_for_display(&tool_name)
                    ));
                    Some(DesktopAction::DenyApproval(id))
                }
            }
            WorkerEvent::OutsidePathRequest { id, tool_name } => {
                self.close_assistant();
                self.append_chat(&format!(
                    "Choose one file for the {} request.\n",
                    sanitize_for_display(&tool_name)
                ));
                Some(DesktopAction::ChooseOutsidePath(id))
            }
            WorkerEvent::TurnFinished => {
                self.busy = false;
                self.bump();
                None
            }
            WorkerEvent::Pane(_)
            | WorkerEvent::Panels(_)
            | WorkerEvent::Models(_)
            | WorkerEvent::ConversationRestored(_) => None,
        }
    }

    fn apply_session(&mut self, event: ToolLoopEvent) {
        match event {
            ToolLoopEvent::ResponseStarted
            | ToolLoopEvent::ProviderPending => {}
            ToolLoopEvent::TextDelta { text } => {
                let safe = self.sanitizer.push(&text);
                if !safe.is_empty() {
                    if !self.assistant_open {
                        self.assistant_open = true;
                        self.append_chat("Assistant: ");
                    }
                    self.append_chat(&safe);
                }
            }
            ToolLoopEvent::ResponseCompleted => {
                let tail = self.sanitizer.flush();
                if !tail.is_empty() {
                    self.append_chat(&tail);
                }
                self.close_assistant();
            }
            ToolLoopEvent::ResponseCancelled => {
                let tail = self.sanitizer.flush();
                if !tail.is_empty() {
                    self.append_chat(&tail);
                }
                self.close_assistant();
                self.append_chat("[response cancelled]\n");
                self.busy = false;
            }
            ToolLoopEvent::ResponseFailed { message } => {
                let tail = self.sanitizer.flush();
                if !tail.is_empty() {
                    self.append_chat(&tail);
                }
                self.close_assistant();
                self.append_chat(&format!(
                    "Response failed: {}\n",
                    sanitize_for_display(&message)
                ));
                self.busy = false;
            }
            ToolLoopEvent::ToolStarted { tool_name, .. } => {
                self.close_assistant();
                self.append_chat(&format!(
                    "[tool] {} started\n",
                    sanitize_for_display(&tool_name)
                ));
            }
            ToolLoopEvent::ToolCompleted { tool_name, summary, .. } => {
                self.close_assistant();
                self.append_chat(&format!(
                    "[tool] {}: {}\n",
                    sanitize_for_display(&tool_name),
                    single_line(&sanitize_for_display(&summary))
                ));
            }
            ToolLoopEvent::ToolFailed { tool_name, message, .. } => {
                self.close_assistant();
                let tool_name = sanitize_for_display(&tool_name);
                let message = sanitize_for_display(&message);
                self.append_chat(&format!(
                    "[tool] {tool_name} failed: {}\n",
                    single_line(&message)
                ));
                // This event carries no typed status. The failure pane is fed
                // by `WorkerEvent::Failures` (the application's ledger), so the
                // transcript never invents a failure record of its own.
                self.bump();
            }
            ToolLoopEvent::ToolCancelled { tool_name, .. } => {
                self.close_assistant();
                self.append_chat(&format!(
                    "[tool] {} cancelled\n",
                    sanitize_for_display(&tool_name)
                ));
            }
            ToolLoopEvent::ReasoningDelta { .. } => {}
            ToolLoopEvent::ContextPressure { state, .. } => {
                self.append_chat(&format!(
                    "[context] {}\n",
                    sanitize_for_display(&state)
                ));
            }
        }
    }

    fn close_assistant(&mut self) {
        if self.assistant_open {
            self.append_chat("\n");
            self.assistant_open = false;
        }
    }

    fn append_chat(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.chat.push_str(text);
        if self.chat.len() > MAX_CHAT_BYTES {
            let drain_to = self.chat.len() - MAX_CHAT_BYTES;
            let boundary = (drain_to..self.chat.len())
                .find(|index| self.chat.is_char_boundary(*index))
                .unwrap_or(self.chat.len());
            self.chat.drain(..boundary);
        }
        self.bump();
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The dedicated recovery preview is one whole document with meaningful `\n`
/// and `\t`, so its terminal boundary is a fresh, non-stateful sanitize pass
/// over the complete rendered text (never path or single-line formatting). A
/// normal preview with no control bytes is byte-identical through this pass.
fn recovery_preview_document_for_display(rendered: &str) -> String {
    sanitize_for_display(rendered)
}

/// Flatten already-sanitized tool text for one transcript line.
fn single_line(text: &str) -> String {
    let flattened: String = text
        .chars()
        .map(|character| match character {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect();
    siralos_core::language::truncate_utf8_bytes(
        flattened.trim(),
        MAX_FAILURE_DETAIL_BYTES,
    )
}

/// The local notice for a prompt that did not enter the worker queue.
fn prompt_delivery_notice(delivery: PromptDelivery) -> Option<&'static str> {
    match delivery {
        PromptDelivery::Sent => None,
        PromptDelivery::TooLong => Some(PROMPT_TOO_LONG),
        PromptDelivery::Unavailable => Some(WORKER_UNAVAILABLE),
    }
}

struct DesktopApp {
    window: nwg::Window,
    chat_label: nwg::Label,
    failure_label: nwg::Label,
    chat: nwg::TextBox,
    failures: nwg::TextBox,
    failures_toggle: nwg::Button,
    preview_open: nwg::Button,
    preview_window: nwg::Window,
    _preview_stage_label: nwg::Label,
    preview_stage: nwg::TextInput,
    preview_request: nwg::Button,
    _preview_note_label: nwg::Label,
    preview_output: nwg::TextBox,
    preview_status: nwg::Label,
    input: nwg::TextInput,
    send: nwg::Button,
    cancel: nwg::Button,
    status: nwg::Label,
    timer: nwg::AnimationTimer,
    picker: nwg::FileDialog,
    approval_popup: nwg::Window,
    approval_text: nwg::TextBox,
    approval_allow: nwg::Button,
    approval_cancel: nwg::Button,
    worker: RefCell<WorkerHandle>,
    view: RefCell<DesktopView>,
    layout: LayoutStore,
    failures_width: Cell<FailuresWidth>,
    layout_applied: Cell<bool>,
    last_revision: Cell<u64>,
    pending_approval: Cell<Option<u64>>,
    handler: RefCell<Option<nwg::EventHandler>>,
    popup_handler: RefCell<Option<nwg::EventHandler>>,
    preview_handler: RefCell<Option<nwg::EventHandler>>,
}

impl DesktopApp {
    fn build(
        worker: WorkerHandle,
        layout: LayoutStore,
    ) -> Result<Self, String> {
        let initial = geometry(FailuresWidth::Narrow);
        let mut window = nwg::Window::default();
        nwg::Window::builder()
            .title(WINDOW_TITLE)
            .size((WINDOW_WIDTH, 620))
            .position((120, 90))
            .build(&mut window)
            .map_err(|error| error.to_string())?;

        let mut chat_label = nwg::Label::default();
        nwg::Label::builder()
            .parent(&window)
            .text("Conversation")
            .position((12, 10))
            .size((initial.chat_width, 20))
            .build(&mut chat_label)
            .map_err(|error| error.to_string())?;

        let mut failure_label = nwg::Label::default();
        nwg::Label::builder()
            .parent(&window)
            .text("Tool Failures")
            .position((initial.failures_x, 10))
            .size((initial.failures_width.saturating_sub(92), 20))
            .build(&mut failure_label)
            .map_err(|error| error.to_string())?;

        let mut chat = nwg::TextBox::default();
        nwg::TextBox::builder()
            .parent(&window)
            .position((12, 32))
            .size((initial.chat_width, 470))
            .readonly(true)
            .build(&mut chat)
            .map_err(|error| error.to_string())?;

        let mut failures = nwg::TextBox::default();
        nwg::TextBox::builder()
            .parent(&window)
            .position((initial.failures_x, 32))
            .size((initial.failures_width, 470))
            .readonly(true)
            .build(&mut failures)
            .map_err(|error| error.to_string())?;

        let mut failures_toggle = nwg::Button::default();
        nwg::Button::builder()
            .parent(&window)
            .text(FailuresWidth::Narrow.toggle_label())
            .position((initial.failures_x + initial.failures_width - 80, 6))
            .size((80, 24))
            .enabled(false)
            .build(&mut failures_toggle)
            .map_err(|error| error.to_string())?;

        let mut preview_open = nwg::Button::default();
        nwg::Button::builder()
            .parent(&window)
            .text("Recovery Preview...")
            .position((12, 574))
            .size((170, 28))
            .build(&mut preview_open)
            .map_err(|error| error.to_string())?;

        let mut status = nwg::Label::default();
        nwg::Label::builder()
            .parent(&window)
            .text("Starting worker...")
            .position((12, 508))
            .size((956, 20))
            .build(&mut status)
            .map_err(|error| error.to_string())?;

        let mut input = nwg::TextInput::default();
        nwg::TextInput::builder()
            .parent(&window)
            .position((12, 534))
            .size((720, 30))
            .limit(MAX_COMMAND_STRING_BYTES + 1)
            .focus(true)
            .build(&mut input)
            .map_err(|error| error.to_string())?;

        let mut send = nwg::Button::default();
        nwg::Button::builder()
            .parent(&window)
            .text("Send")
            .position((740, 534))
            .size((104, 30))
            .build(&mut send)
            .map_err(|error| error.to_string())?;

        let mut cancel = nwg::Button::default();
        nwg::Button::builder()
            .parent(&window)
            .text("Cancel")
            .position((852, 534))
            .size((104, 30))
            .build(&mut cancel)
            .map_err(|error| error.to_string())?;

        let mut picker = nwg::FileDialog::default();
        nwg::FileDialog::builder()
            .title("Select one outside file")
            .action(nwg::FileDialogAction::Open)
            .multiselect(false)
            .build(&mut picker)
            .map_err(|error| error.to_string())?;

        let mut approval_popup = nwg::Window::default();
        nwg::Window::builder()
            .parent(Some(&window))
            .flags(nwg::WindowFlags::WINDOW)
            .title("Outside read approval")
            .size((640, 380))
            .position((200, 160))
            .build(&mut approval_popup)
            .map_err(|error| error.to_string())?;

        let mut approval_text = nwg::TextBox::default();
        nwg::TextBox::builder()
            .parent(&approval_popup)
            .position((12, 36))
            .size((616, 260))
            .readonly(true)
            .build(&mut approval_text)
            .map_err(|error| error.to_string())?;

        let mut approval_allow = nwg::Button::default();
        nwg::Button::builder()
            .parent(&approval_popup)
            .text("Allow Once")
            .position((12, 306))
            .size((140, 32))
            .build(&mut approval_allow)
            .map_err(|error| error.to_string())?;

        let mut approval_popup_cancel = nwg::Button::default();
        nwg::Button::builder()
            .parent(&approval_popup)
            .text("Cancel")
            .position((164, 306))
            .size((110, 32))
            .build(&mut approval_popup_cancel)
            .map_err(|error| error.to_string())?;

        let mut preview_window = nwg::Window::default();
        nwg::Window::builder()
            .parent(Some(&window))
            .flags(nwg::WindowFlags::WINDOW)
            .title("Recovery Preview (read-only)")
            .size((780, 640))
            .position((120, 80))
            .build(&mut preview_window)
            .map_err(|error| error.to_string())?;
        preview_window.set_visible(false);

        let mut preview_stage_label = nwg::Label::default();
        nwg::Label::builder()
            .parent(&preview_window)
            .text("Stage directory")
            .position((12, 12))
            .size((200, 20))
            .build(&mut preview_stage_label)
            .map_err(|error| error.to_string())?;

        let mut preview_stage = nwg::TextInput::default();
        nwg::TextInput::builder()
            .parent(&preview_window)
            .position((12, 36))
            .size((610, 28))
            .limit(MAX_COMMAND_STRING_BYTES + 1)
            .build(&mut preview_stage)
            .map_err(|error| error.to_string())?;

        let mut preview_request = nwg::Button::default();
        nwg::Button::builder()
            .parent(&preview_window)
            .text("Preview")
            .position((634, 36))
            .size((114, 28))
            .build(&mut preview_request)
            .map_err(|error| error.to_string())?;

        let mut preview_note_label = nwg::Label::default();
        nwg::Label::builder()
            .parent(&preview_window)
            .text("Read-only preview: writes nothing, installs nothing, runs nothing. Keep stays CLI-only.")
            .position((12, 74))
            .size((736, 20))
            .build(&mut preview_note_label)
            .map_err(|error| error.to_string())?;

        let mut preview_output = nwg::TextBox::default();
        nwg::TextBox::builder()
            .parent(&preview_window)
            .position((12, 100))
            .size((736, 440))
            .readonly(true)
            .build(&mut preview_output)
            .map_err(|error| error.to_string())?;

        let mut preview_status = nwg::Label::default();
        nwg::Label::builder()
            .parent(&preview_window)
            .text(RECOVERY_PREVIEW_HINT)
            .position((12, 552))
            .size((736, 20))
            .build(&mut preview_status)
            .map_err(|error| error.to_string())?;

        let mut timer = nwg::AnimationTimer::default();
        nwg::AnimationTimer::builder()
            .parent(&window)
            .interval(Duration::from_millis(u64::from(POLL_INTERVAL_MILLIS)))
            .build(&mut timer)
            .map_err(|error| error.to_string())?;

        Ok(Self {
            window,
            chat_label,
            failure_label,
            chat,
            failures,
            failures_toggle,
            preview_open,
            preview_window,
            _preview_stage_label: preview_stage_label,
            preview_stage,
            preview_request,
            _preview_note_label: preview_note_label,
            preview_output,
            preview_status,
            input,
            send,
            cancel,
            status,
            timer,
            picker,
            approval_popup,
            approval_text,
            approval_allow,
            approval_cancel: approval_popup_cancel,
            worker: RefCell::new(worker),
            view: RefCell::new(DesktopView::new()),
            layout,
            failures_width: Cell::new(FailuresWidth::Narrow),
            layout_applied: Cell::new(false),
            last_revision: Cell::new(0),
            pending_approval: Cell::new(None),
            handler: RefCell::new(None),
            popup_handler: RefCell::new(None),
            preview_handler: RefCell::new(None),
        })
    }

    fn bind(self: &Rc<Self>) {
        let weak: Weak<Self> = Rc::downgrade(self);
        let handler = nwg::full_bind_event_handler(
            &self.window.handle,
            move |event, _, handle| {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                match event {
                    nwg::Event::OnTimerTick => app.pump_worker(),
                    nwg::Event::OnButtonClick if handle == app.send.handle => {
                        app.send_prompt();
                    }
                    nwg::Event::OnButtonClick
                        if handle == app.cancel.handle =>
                    {
                        app.cancel_turn();
                    }
                    nwg::Event::OnButtonClick
                        if handle == app.failures_toggle.handle =>
                    {
                        app.toggle_failures_width();
                    }
                    nwg::Event::OnButtonClick
                        if handle == app.preview_open.handle =>
                    {
                        app.open_recovery_preview();
                    }
                    nwg::Event::OnWindowClose
                        if handle == app.window.handle =>
                    {
                        nwg::stop_thread_dispatch();
                    }
                    _ => {}
                }
            },
        );
        *self.handler.borrow_mut() = Some(handler);

        let popup_weak: Weak<Self> = Rc::downgrade(self);
        let popup_handler = nwg::full_bind_event_handler(
            &self.approval_popup.handle,
            move |event, _, handle| {
                let Some(app) = popup_weak.upgrade() else {
                    return;
                };
                match event {
                    nwg::Event::OnButtonClick
                        if handle == app.approval_allow.handle =>
                    {
                        app.resolve_outside_approval(ApprovalVerdict::Approve);
                    }
                    nwg::Event::OnButtonClick
                        if handle == app.approval_cancel.handle =>
                    {
                        app.resolve_outside_approval(ApprovalVerdict::Deny);
                    }
                    nwg::Event::OnWindowClose
                        if handle == app.approval_popup.handle =>
                    {
                        app.resolve_outside_approval(ApprovalVerdict::Deny);
                    }
                    _ => {}
                }
            },
        );
        *self.popup_handler.borrow_mut() = Some(popup_handler);

        let preview_weak: Weak<Self> = Rc::downgrade(self);
        let preview_handler = nwg::full_bind_event_handler(
            &self.preview_window.handle,
            move |event, _, handle| {
                let Some(app) = preview_weak.upgrade() else {
                    return;
                };
                match event {
                    nwg::Event::OnButtonClick
                        if handle == app.preview_request.handle =>
                    {
                        app.request_recovery_preview();
                    }
                    nwg::Event::OnWindowClose
                        if handle == app.preview_window.handle =>
                    {
                        app.preview_window.set_visible(false);
                    }
                    _ => {}
                }
            },
        );
        *self.preview_handler.borrow_mut() = Some(preview_handler);
    }

    fn pump_worker(&self) {
        let events = self.worker.borrow().try_recv_all();
        for event in events {
            let action = self.view.borrow_mut().apply(event);
            if let Some(action) = action {
                match action {
                    DesktopAction::DenyApproval(id) => {
                        let _ = self
                            .worker
                            .borrow()
                            .approval_exchange()
                            .deliver(id, ApprovalVerdict::Deny);
                    }
                    DesktopAction::ChooseOutsidePath(id) => {
                        let path = self.pick_outside_path();
                        let selected = path.is_some();
                        let _ = self
                            .worker
                            .borrow()
                            .approval_exchange()
                            .deliver_path(id, path);
                        self.view
                            .borrow_mut()
                            .note_outside_path_delivered(selected);
                    }
                    DesktopAction::ConfirmOutsideRead { id, lines } => {
                        self.show_outside_approval(id, lines);
                    }
                }
            }
        }
        self.sync_layout();
        self.sync_view();
    }

    /// Apply the saved width once the worker reports ready.
    ///
    /// The layout is keyed by the one host token, so there is no identity to
    /// wait for and nothing to compare: the saved width is read once, and a
    /// token this build cannot read falls back to the default width with a
    /// display notice instead of blocking the window.
    fn sync_layout(&self) {
        if !self.view.borrow().ready() || self.layout_applied.get() {
            return;
        }
        self.layout_applied.set(true);
        self.failures_toggle.set_enabled(true);
        match self.layout.read_width() {
            Ok(Some(width)) => self.apply_failures_width(width),
            Ok(None) => self.apply_failures_width(FailuresWidth::Narrow),
            Err(problem) => {
                // A token this build cannot read is cosmetic: the window keeps
                // the default width and says so. It never blocks startup, and
                // the token is never repaired or rewritten.
                self.apply_failures_width(FailuresWidth::Narrow);
                self.view.borrow_mut().note_layout_problem(&problem);
            }
        }
    }

    fn apply_failures_width(&self, width: FailuresWidth) {
        let pane = geometry(width);
        let chat_width =
            u32::try_from(pane.chat_width).expect("positive pane width");
        let failures_width =
            u32::try_from(pane.failures_width).expect("positive pane width");
        let failures_label_width =
            u32::try_from(pane.failures_width.saturating_sub(92))
                .expect("positive pane label width");
        self.chat_label.set_size(chat_width, 20);
        self.chat.set_size(chat_width, 470);
        self.failure_label.set_position(pane.failures_x, 10);
        self.failure_label.set_size(failures_label_width, 20);
        self.failures.set_position(pane.failures_x, 32);
        self.failures.set_size(failures_width, 470);
        self.failures_toggle
            .set_position(pane.failures_x + pane.failures_width - 80, 6);
        self.failures_toggle.set_text(width.toggle_label());
        self.failures_width.set(width);
    }

    /// Toggle the one supported width and save that choice for this desktop.
    fn toggle_failures_width(&self) {
        if !self.layout_applied.get() {
            return;
        }
        let width = self.failures_width.get().toggled();
        self.apply_failures_width(width);
        match self.layout.save_width(width) {
            Ok(()) => {
                self.view.borrow_mut().note_layout_saved(width);
            }
            Err(error) => {
                self.view.borrow_mut().note_layout_save_failed(width, &error);
            }
        }
        self.sync_view();
    }

    /// Open the window-owned native picker for one exact outside file.
    ///
    /// The dialog only chooses text; the worker still owns every check that
    /// decides whether the selected path may be prepared.
    fn pick_outside_path(&self) -> Option<String> {
        if !self.picker.run(Some(&self.window)) {
            return None;
        }
        self.picker
            .get_selected_item()
            .ok()
            .and_then(|path| path.into_string().ok())
    }

    /// Show the Host-supplied request behind an explicit Allow Once / Cancel.
    fn show_outside_approval(&self, id: u64, lines: Vec<String>) {
        self.pending_approval.set(Some(id));
        self.approval_text.set_text_unix2dos(&lines.join("\n"));
        self.window.set_enabled(false);
        self.approval_popup.set_visible(true);
        self.approval_popup.set_focus();
        self.approval_cancel.set_focus();
    }

    /// Deliver the chosen verdict for the exact request id being shown.
    ///
    /// Closing the popup counts as Cancel. A verdict that can no longer be
    /// delivered is reported truthfully instead of looking like success.
    fn resolve_outside_approval(&self, verdict: ApprovalVerdict) {
        let Some(id) = self.pending_approval.take() else {
            return;
        };
        let delivered =
            self.worker.borrow().approval_exchange().deliver(id, verdict);
        self.approval_popup.set_visible(false);
        self.window.set_enabled(true);
        self.window.set_focus();
        self.view.borrow_mut().note_outside_read_verdict(
            verdict == ApprovalVerdict::Approve,
            delivered,
        );
        self.sync_view();
    }

    fn sync_view(&self) {
        let revision = self.view.borrow().revision();
        if self.last_revision.get() == revision {
            return;
        }
        let view = self.view.borrow();
        self.chat.set_text_unix2dos(view.chat());
        self.failures.set_text_unix2dos(&view.failures());
        self.preview_output.set_text_unix2dos(&view.recovery_preview_text());
        self.status.set_text(view.status());
        self.chat.scroll_lastline();
        self.failures.scroll_lastline();
        self.last_revision.set(revision);
    }

    fn send_prompt(&self) {
        let prompt = self.input.text();
        // The one explicit local command: the TUI's own `/ui-preview` grammar
        // reaches the worker's existing preview report, so it sends no prompt,
        // adds no model-visible chat item, and never sets the turn busy.
        if let Some(id) = desktop_ui_preview_argument(prompt.trim()) {
            let sent = self.worker.borrow().send(WorkerCommand::UiPreview(
                id.unwrap_or_default().to_owned(),
            ));
            if sent {
                self.input.set_text("");
            } else {
                self.view.borrow_mut().note_local(PREVIEW_UNAVAILABLE);
                self.sync_view();
            }
            return;
        }
        if self.view.borrow().busy() {
            self.view
                .borrow_mut()
                .note_local("A turn is already running; Cancel it first.");
            self.sync_view();
            return;
        }
        if prompt.trim().is_empty() {
            return;
        }
        let delivery = self.worker.borrow().send_prompt(prompt.clone());
        if let Some(notice) = prompt_delivery_notice(delivery) {
            self.view.borrow_mut().note_local(notice);
            self.sync_view();
            return;
        }
        self.view.borrow_mut().note_prompt(&prompt);
        self.input.set_text("");
        self.sync_view();
    }

    fn cancel_turn(&self) {
        self.worker.borrow().cancel_flag().request();
        let _ = self.worker.borrow().send(WorkerCommand::Cancel);
        self.view.borrow_mut().note_cancel_requested();
        self.sync_view();
    }

    /// Open the read-only recovery preview window and focus its stage field.
    fn open_recovery_preview(&self) {
        self.preview_window.set_visible(true);
        self.preview_window.set_focus();
        self.preview_stage.set_focus();
    }

    /// Ask the worker for one read-only preview of the typed stage path.
    ///
    /// The window only sends the local stage directory; the worker resolves
    /// it and runs the shared read-only Keep probe. No install action exists.
    fn request_recovery_preview(&self) {
        let raw = self.preview_stage.text();
        let stage = raw.trim();
        if stage.is_empty() {
            self.preview_status.set_text(RECOVERY_PREVIEW_EMPTY);
            return;
        }
        if stage.len() > MAX_COMMAND_STRING_BYTES {
            self.preview_status.set_text(RECOVERY_PREVIEW_TOO_LONG);
            return;
        }
        let sent = self
            .worker
            .borrow()
            .send(WorkerCommand::RecoveryPreview(stage.to_owned()));
        self.preview_status.set_text(if sent {
            RECOVERY_PREVIEW_REQUESTED
        } else {
            RECOVERY_PREVIEW_UNAVAILABLE
        });
    }
}

impl Drop for DesktopApp {
    fn drop(&mut self) {
        if let Some(handler) = self.preview_handler.borrow_mut().take() {
            nwg::unbind_event_handler(&handler);
        }
        if let Some(handler) = self.popup_handler.borrow_mut().take() {
            nwg::unbind_event_handler(&handler);
        }
        if let Some(handler) = self.handler.borrow_mut().take() {
            nwg::unbind_event_handler(&handler);
        }
    }
}

/// Choose the workspace Read policy, then open the desktop window.
///
/// # Errors
///
/// Returns a bounded diagnostic when the workspace root or picker cannot be
/// prepared, the native window cannot be created, or the worker does not shut
/// down cleanly. The window itself adds no authority.
pub fn run(
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<(), String> {
    // The advisory lock records the renderer of the composition that produced
    // it. This entry point is the one that presents through the window, and
    // the declaration happens before the worker exists.
    crate::interactive::declare_desktop_composition();
    let current = std::env::current_dir().map_err(|error| {
        format!("cannot determine workspace root: {error}")
    })?;
    let root =
        siralos_adapters::workspace::root::resolve_workspace_root(&current)
            .map_err(|error| error.to_string())?;
    nwg::init().map_err(|error| error.to_string())?;
    let _ = nwg::Font::set_global_family("Segoe UI");
    let Some(selection) = read_picker::choose(&root)? else {
        return Ok(());
    };
    let scope = selection.into_scope();
    let worker = spawn_worker_with_scope(
        Some(root),
        None,
        Some(scope),
        approval_audit_root,
    );
    let layout = LayoutStore::load_default();
    let app = Rc::new(DesktopApp::build(worker, layout)?);
    app.bind();
    app.timer.start();
    nwg::dispatch_thread_events();
    let mut worker = app.worker.borrow_mut();
    let outcome = worker.shutdown_bounded(Duration::from_secs(2));
    drop(worker);
    drop(app);
    outcome
}

#[cfg(test)]
mod tests {
    use super::layout::FailuresWidth;
    use super::{
        DesktopAction, DesktopView, MAX_CHAT_BYTES, PROMPT_TOO_LONG,
        RECOVERY_PREVIEW_HINT, WORKER_UNAVAILABLE, prompt_delivery_notice,
    };
    use crate::session_worker::{PromptDelivery, SessionStatus, WorkerEvent};
    use siralos_adapters::recovery::ledger::StageLedger;
    use siralos_adapters::recovery::preview::render_preview_view;
    use siralos_adapters::recovery::probe::preview_keep;
    use siralos_core::recovery::ledger::{
        AttemptEvidence, DeclaredInput, StepObservation,
    };
    use siralos_core::recovery::{RecoveryCode, RecoveryStep};
    use siralos_core::tool::{
        FAILURE_TRUNCATION_MARKER, FailureLedger, MAX_FAILURE_DETAIL_BYTES,
        ToolLoopEvent,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn ready() -> WorkerEvent {
        WorkerEvent::Ready(Box::new(SessionStatus {
            status: "ready".to_owned(),
            provider: None,
            model: None,
            endpoint: None,
            protocol: "openai-completions".to_owned(),
            credential_display: None,
            credential_resolved: false,
            live_model_switchable: false,
            metrics: crate::tui::SessionMetrics::default(),
            startup_notices: Vec::new(),
        }))
    }

    fn failed_read() -> WorkerEvent {
        WorkerEvent::Session(ToolLoopEvent::ToolFailed {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            message: "Path is denied by the Host read policy.".to_owned(),
        })
    }

    #[test]
    fn session_outcomes_fill_the_chat_and_the_pane_mirrors_the_ledger() {
        let mut view = DesktopView::new();
        view.note_prompt("read the denied file");
        view.apply(WorkerEvent::Session(ToolLoopEvent::ResponseStarted));
        view.apply(WorkerEvent::Session(ToolLoopEvent::TextDelta {
            text: "I will inspect it.".to_owned(),
        }));
        view.apply(WorkerEvent::Session(ToolLoopEvent::ResponseCompleted));
        view.apply(failed_read());
        view.apply(WorkerEvent::TurnFinished);

        assert!(
            view.chat().contains("You: read the denied file"),
            "{}",
            view.chat()
        );
        assert!(
            view.chat().contains("Assistant: I will inspect it."),
            "{}",
            view.chat()
        );
        assert!(
            view.chat().contains(
                "read failed: Path is denied by the Host read policy."
            ),
            "{}",
            view.chat()
        );
        // The message-only event can never mint a presentation record: the
        // pane is empty until the application's own ledger arrives.
        assert_eq!(view.failures(), "");
        let mut ledger = FailureLedger::new();
        ledger.record(
            "denied",
            "c1",
            "read",
            "Path is denied by the Host read policy.",
        );
        view.apply(WorkerEvent::Failures(
            ledger.records().to_vec().into_boxed_slice(),
        ));
        assert_eq!(
            view.failures(),
            "1. [denied] read (c1): Path is denied by the Host read policy.\n"
        );
        assert!(!view.busy());
    }

    #[test]
    fn the_failure_pane_renders_the_transported_records_and_sanitizes_them() {
        let mut ledger = FailureLedger::new();
        ledger.record(
            "denied",
            "c1",
            "read",
            "Path is denied by the Host read policy.",
        );
        ledger.record(
            "output_limit",
            "c2",
            "flood\u{1b}[31m",
            &"x".repeat(MAX_FAILURE_DETAIL_BYTES * 2),
        );
        // A detail at the raw byte bound whose sanitized form is longer: the
        // ledger's one truncation marker must survive rendering.
        let expanded = format!("{}{}", "\u{1f}".repeat(248), "y".repeat(249));
        ledger.record(
            "timed_out",
            "c3",
            "read",
            &format!("{expanded}{FAILURE_TRUNCATION_MARKER}"),
        );
        // The core ledger stays raw: the escape is retained as data and only
        // the desktop's own output boundary removes it.
        assert!(
            ledger.records()[1].tool_name().contains('\u{1b}'),
            "the ledger must stay raw"
        );
        let mut view = DesktopView::new();
        view.apply(WorkerEvent::Failures(
            ledger.records().to_vec().into_boxed_slice(),
        ));
        let pane = view.failures();
        let lines: Vec<&str> = pane.lines().collect();
        assert_eq!(lines.len(), 3, "{pane}");
        assert_eq!(
            lines[0],
            "1. [denied] read (c1): Path is denied by the Host read policy."
        );
        let budget =
            MAX_FAILURE_DETAIL_BYTES - FAILURE_TRUNCATION_MARKER.len();
        assert_eq!(
            lines[1],
            format!(
                "2. [output_limit] flood (c2): {}{FAILURE_TRUNCATION_MARKER}",
                "x".repeat(budget)
            )
        );
        assert!(
            lines[2].starts_with("3. [timed_out] read (c3): "),
            "{}",
            lines[2]
        );
        assert!(
            lines[2].contains(&"^_".repeat(248)),
            "sanitizing expands a control character and must not be cut"
        );
        assert!(
            lines[2].ends_with(FAILURE_TRUNCATION_MARKER),
            "the ledger's one truncation marker survives rendering: {}",
            lines[2]
        );
        assert_eq!(lines[2].matches(FAILURE_TRUNCATION_MARKER).count(), 1);
        assert!(!pane.contains('\u{1b}'), "{pane:?}");
    }

    #[test]
    fn outside_requests_open_the_picker_and_confirmation() {
        let mut view = DesktopView::new();
        let approval = view.apply(WorkerEvent::ApprovalRequest {
            id: 7,
            tool_name: "write".to_owned(),
            lines: vec!["write inside".to_owned()],
        });
        assert_eq!(approval, Some(DesktopAction::DenyApproval(7)));
        let outside = view.apply(WorkerEvent::OutsidePathRequest {
            id: 9,
            tool_name: "outside.request".to_owned(),
        });
        assert_eq!(outside, Some(DesktopAction::ChooseOutsidePath(9)));
        let confirmation = view.apply(WorkerEvent::ApprovalRequest {
            id: 11,
            tool_name: "outside.read".to_owned(),
            lines: vec![
                "Read outside-folder resource".to_owned(),
                "Target: C:\\trusted\\file.txt".to_owned(),
                "Scope: Once".to_owned(),
            ],
        });
        assert_eq!(
            confirmation,
            Some(DesktopAction::ConfirmOutsideRead {
                id: 11,
                lines: vec![
                    "Read outside-folder resource".to_owned(),
                    "Target: C:\\trusted\\file.txt".to_owned(),
                    "Scope: Once".to_owned(),
                ],
            })
        );
        assert!(view.chat().contains("Desktop denied approval for"));
        assert!(view.chat().contains("Choose one file"));
        assert!(view.chat().contains("Allow Once or Cancel"));
    }

    #[test]
    fn outside_confirmation_reuses_only_sanitized_host_lines() {
        let mut view = DesktopView::new();
        let confirmation = view.apply(WorkerEvent::ApprovalRequest {
            id: 3,
            tool_name: "outside.read".to_owned(),
            lines: vec!["Target: \u{1b}[31mred\u{1b}[0m".to_owned()],
        });
        let Some(DesktopAction::ConfirmOutsideRead { id, lines }) =
            confirmation
        else {
            panic!("outside read must ask for an explicit confirmation");
        };
        assert_eq!(id, 3);
        assert_eq!(lines, vec!["Target: red".to_owned()]);
        assert!(!lines.iter().any(|line| line.contains('\u{1b}')));
    }

    #[test]
    fn outside_verdict_notes_never_claim_an_undelivered_approval() {
        let mut view = DesktopView::new();
        view.note_outside_path_delivered(true);
        view.note_outside_path_delivered(false);
        view.note_outside_read_verdict(true, true);
        view.note_outside_read_verdict(false, true);
        view.note_outside_read_verdict(true, false);
        assert!(view.chat().contains("[outside] file selected"));
        assert!(view.chat().contains("[outside] file selection cancelled"));
        assert!(view.chat().contains("Outside read allowed once."));
        assert!(view.chat().contains("Outside read approval cancelled."));
        assert!(view.chat().contains("no verdict was delivered"));
    }

    #[test]
    fn ready_marks_the_view_and_the_layout_notice_names_no_profile() {
        let mut view = DesktopView::new();
        assert!(!view.ready());
        view.apply(ready());
        assert!(view.ready());

        view.note_layout_saved(FailuresWidth::Wide);
        view.note_layout_save_failed(FailuresWidth::Wide, "disk full");
        view.note_layout_problem("unknown layout token");
        assert!(view.chat().contains("saved for this desktop"));
        assert!(
            !view.chat().contains("Profile"),
            "the layout has no profile dimension: {}",
            view.chat(),
        );
        assert!(view.chat().contains("not saved: disk full"));
        assert!(view.chat().contains("saved width not applied"));
    }

    #[test]
    fn a_preview_report_is_local_and_does_not_start_a_turn() {
        let mut view = DesktopView::new();
        view.apply(WorkerEvent::Report(
            "catalog - Tools\nfeed: tools.catalog\nplacement: tab\nread (read-only, allowed)\n"
                .to_owned(),
        ));
        assert!(!view.busy());
        assert_eq!(
            view.chat(),
            "catalog - Tools\nfeed: tools.catalog\nplacement: tab\nread (read-only, allowed)\n"
        );

        view.apply(WorkerEvent::Report(
            "usage: /ui-preview <id>\n".to_owned(),
        ));
        assert!(!view.busy());
        assert!(view.chat().ends_with("usage: /ui-preview <id>\n"));
    }

    #[test]
    fn prompt_delivery_notices_keep_the_limit_and_worker_state_distinct() {
        assert_eq!(
            prompt_delivery_notice(PromptDelivery::TooLong),
            Some(PROMPT_TOO_LONG)
        );
        assert_eq!(
            prompt_delivery_notice(PromptDelivery::Unavailable),
            Some(WORKER_UNAVAILABLE)
        );
        assert_eq!(prompt_delivery_notice(PromptDelivery::Sent), None);
        assert_eq!(
            PROMPT_TOO_LONG,
            "Prompt is too long. Shorten it and send again."
        );
        assert!(WORKER_UNAVAILABLE.contains("unavailable"));
    }

    #[test]
    fn hostile_output_is_sanitized_and_the_chat_is_bounded() {
        let mut view = DesktopView::new();
        view.apply(WorkerEvent::Session(ToolLoopEvent::TextDelta {
            text: "\u{1b}[31mred\u{1b}[0m".to_owned(),
        }));
        assert_eq!(view.chat(), "Assistant: red");
        assert!(!view.chat().contains('\u{1b}'));

        view.apply(WorkerEvent::Session(ToolLoopEvent::TextDelta {
            text: "x".repeat(MAX_CHAT_BYTES + 32),
        }));
        assert!(
            view.chat().len() <= MAX_CHAT_BYTES,
            "chat length {}",
            view.chat().len()
        );
    }

    fn preview_scratch(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "siralos-desktop-preview-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("preview scratch");
        path
    }

    fn digest(character: char) -> String {
        character.to_string().repeat(64)
    }

    #[test]
    fn a_recovery_preview_event_fills_only_the_dedicated_view() {
        let stage = preview_scratch("view");
        let evidence = AttemptEvidence::new(
            &digest('a'),
            vec![
                DeclaredInput::new("src/lib.rs", &digest('b')).expect("input"),
            ],
            "cargo-vendored/1",
            &digest('c'),
            &digest('d'),
        )
        .expect("evidence");
        StageLedger::at(&stage)
            .append(
                evidence,
                vec![
                    StepObservation::passed(RecoveryStep::Verify),
                    StepObservation::failed(
                        RecoveryStep::Build,
                        RecoveryCode::BuildExitNonzero,
                    ),
                ],
            )
            .expect("failed attempt");
        let preview = preview_keep(&stage, &stage, None);

        let mut view = DesktopView::new();
        assert_eq!(view.recovery_preview_text(), RECOVERY_PREVIEW_HINT);
        view.note_prompt("preview this stage");
        let chat_before = view.chat().to_owned();
        let revision_before = view.revision();
        let action = view
            .apply(WorkerEvent::RecoveryPreview(Box::new(preview.clone())));
        assert_eq!(action, None);
        assert_eq!(view.chat(), chat_before, "the preview is not transcript");
        assert!(view.busy(), "the unrelated turn state is untouched");
        assert!(view.revision() > revision_before);
        assert_eq!(view.recovery_preview(), Some(&preview));
        let text = view.recovery_preview_text();
        assert_eq!(
            text,
            crate::sanitize::sanitize_for_display(&render_preview_view(
                &preview
            )),
            "the dedicated view is the sanitized shared renderer output"
        );
        for needle in [
            "note: preview writes nothing",
            "attempts: 1",
            "latest attempt: 1 failed",
            "candidate-side staged manifest digest: unavailable",
            "built artifact digest: unavailable",
            "keep eligibility: refused RECOVERY_KEEP_INCOMPLETE",
            "generated reports: report.md absent, report.json absent",
            "report body (describes attempt 1):",
            "## Steps (attempt 1)",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in {text}");
        }
        assert!(!text.contains(&stage.to_string_lossy().into_owned()));
        assert!(!text.contains('\\'));

        // A generic report is a different event and never fills this view.
        let mut other = DesktopView::new();
        other.apply(WorkerEvent::Report("report text".to_owned()));
        assert!(other.recovery_preview().is_none());
        assert_eq!(other.recovery_preview_text(), RECOVERY_PREVIEW_HINT);
        let _ = std::fs::remove_dir_all(stage);
    }

    /// Synthetic whole-document text for the terminal-boundary test. This
    /// bypasses the ledger validators on purpose: it models hostile rendering
    /// input without weakening any validator or producing an invalid ledger.
    fn synthetic_hostile_recovery_preview_document() -> String {
        "note: preview writes nothing\nattempts: 1\n\u{1b}]0;owned\u{07}\u{1b}[2Jkept\tplain\n\u{1b}]8;;https://evil.example\u{07}link\n"
            .to_owned()
    }

    #[test]
    fn hostile_recovery_preview_document_text_is_sanitized_whole() {
        let hostile = synthetic_hostile_recovery_preview_document();
        let shown = super::recovery_preview_document_for_display(&hostile);
        assert_eq!(
            shown,
            "note: preview writes nothing\nattempts: 1\nkept\tplain\nlink\n",
            "the whole document crosses one sanitize pass"
        );
        assert!(!shown.contains('\u{1b}'), "{shown:?}");
        assert!(!shown.contains('\u{07}'), "{shown:?}");
        assert!(!shown.contains("[2J"), "{shown:?}");
        assert!(shown.contains('\t'), "tabs survive the whole-document pass");
        assert!(
            shown.ends_with('\n'),
            "newlines survive the whole-document pass"
        );
        let normal = "note: preview writes nothing\nfacts:\tkept\n";
        assert_eq!(
            super::recovery_preview_document_for_display(normal),
            normal,
            "normal preview bytes are unchanged"
        );
    }
}
