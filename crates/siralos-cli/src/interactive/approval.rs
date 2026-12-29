//! Approval handling: pending-approval key routing and the shared
//! input-queue approval read.

use super::{
    BufRead, InteractiveError, Path, Write, io, sanitize_for_display,
};
#[cfg(test)]
use super::{Rc, RefCell, render_approval_request};
use siralos_core::tool::{ApprovalRequest, ApprovalVerdict};

/// Synchronous approval prompter for the stdio frontend.
///
/// The stdio loop drives the turn on its own thread, so the hook
/// prompts through the loop's own reader and writer, shared behind
/// `Rc<RefCell<..>>` (every use is one brief borrow; the hook never
/// runs while the loop holds one, and the loop never touches either
/// while blocked in the drain). The input queue stays the single
/// interactive-read owner: the verdict is read from the same queue
/// as prompts. A closed (EOF) or unreadable verdict input denies
/// fail-closed, exactly like the shared gate.
#[cfg(test)]
pub(crate) struct StdioApprovalPrompter<R, W> {
    reader: Rc<RefCell<R>>,
    writer: Rc<RefCell<W>>,
}

#[cfg(test)]
impl<R: BufRead, W: Write> StdioApprovalPrompter<R, W> {
    /// Build the prompter over the loop's shared handles.
    pub fn new(reader: Rc<RefCell<R>>, writer: Rc<RefCell<W>>) -> Self {
        Self { reader, writer }
    }

    /// The executor resolver: present the sanitized request, read
    /// one verdict line, and return it. Write failures are
    /// best-effort (the read still decides); read failures deny.
    /// The handles are `'static` so the resolver closure owns
    /// everything it captures (the application holds it without
    /// borrowing the loop).
    pub fn resolver(
        reader: Rc<RefCell<R>>,
        writer: Rc<RefCell<W>>,
    ) -> siralos_core::tool::SharedApprovalResolver
    where
        R: BufRead + 'static,
        W: Write + 'static,
    {
        let prompter = Self::new(reader, writer);
        siralos_core::tool::SharedApprovalResolver::new(move |request| {
            prompter.resolve(request)
        })
    }

    fn resolve(
        &self,
        request: &siralos_core::tool::ApprovalRequest,
    ) -> siralos_core::tool::ApprovalVerdict {
        use siralos_core::tool::ApprovalVerdict;
        // One borrow per statement: a `RefMut` temporary lives to the
        // end of its full expression, so chaining borrows panics.
        for line in render_approval_request(request) {
            let _ = self.writer.borrow_mut().write_all(line.as_bytes());
            let _ = self.writer.borrow_mut().write_all(b"\n");
        }
        let _ = self.writer.borrow_mut().write_all(b"Approve? (y/N)\n");
        let _ = self.writer.borrow_mut().flush();
        match read_approval_via_input_queue(&mut *self.reader.borrow_mut()) {
            Ok(crate::tui::ApprovalDecision::Approve) => {
                ApprovalVerdict::Approve
            }
            Ok(_) => ApprovalVerdict::Deny,
            Err(_) => ApprovalVerdict::Deny,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ApprovalKeyOutcome {
    pub(super) decision: crate::tui::ApprovalDecision,
    pub(super) clear_thread: bool,
    /// Bounded denial note typed in a tool-approval modal, if any.
    pub(super) feedback: Option<String>,
}

/// Resolve one keypress while a TUI approval modal is pending — the SINGLE
/// step the live event loop calls (same `&RefCell<TuiState>` shape the loop
/// holds). The boolean wrapper preserves the historical public seam.
///
/// Ordinary approvals keep the historical `Approved.` / `Denied.` transcript
/// line.
pub(super) fn handle_pending_approval_key_outcome(
    tui_state: &std::cell::RefCell<crate::tui::TuiState>,
    key: crossterm::event::KeyEvent,
    workspace_root: &Path,
    _config_path: &Path,
    sink: &mut crate::tui::TuiSink,
) -> Option<ApprovalKeyOutcome> {
    // Take the decision first: this block ends the mutable borrow before
    // the body below touches `tui_state` again. (Edition 2024 extends a
    // scrutinee `borrow_mut()` temporary over the whole `if let` body, so
    // borrowing inside that body panics with "already mutably borrowed".)
    let decision = {
        let mut state = tui_state.borrow_mut();
        crate::tui::handle_modal_key(&mut state, key)
    };
    let decision = decision?;
    if decision == crate::tui::ApprovalDecision::Approve
        && !tui_state.borrow().approval_fits.get()
    {
        // The full decision is not painted; approval stays disabled until a
        // resize produces a fitting frame. Deny/Esc remains available.
        return None;
    }
    let feedback = if decision == crate::tui::ApprovalDecision::Deny {
        tui_state.borrow().pending_approval.as_ref().and_then(|pending| {
            match pending {
                crate::tui::PendingApproval::ToolApproval {
                    modal, ..
                } => {
                    let note = modal.feedback.trim();
                    (!note.is_empty()).then(|| note.to_owned())
                }
                crate::tui::PendingApproval::ToolApprovalDecided {
                    ..
                }
                | crate::tui::PendingApproval::UndoRestore { .. }
                | crate::tui::PendingApproval::ClearThread { .. } => None,
            }
        })
    } else {
        None
    };
    // Take the whole approval: a tool verdict closes its modal into
    // the decided state for resume; a removal consumes its staged
    // revision. Anything else leaves no approval behind.
    let taken = tui_state.borrow_mut().pending_approval.take();
    // Undo resolves through the recorded confirmation: approval executes
    // the restore/removal, denial cancels with no effect.
    // Either way the modal is consumed above.
    if let Some(crate::tui::PendingApproval::UndoRestore { undo_id, .. }) =
        taken
    {
        let confirmation = if decision == crate::tui::ApprovalDecision::Approve
        {
            super::undo::UndoConfirmation::Confirmed
        } else {
            super::undo::UndoConfirmation::Unconfirmed
        };
        let text = match super::undo::open_undo_store(workspace_root) {
            Ok(store) => super::undo::execute_undo_restore(
                &store,
                &undo_id,
                confirmation,
            ),
            Err(error) => format!("{}\n", error.message),
        };
        let rendered = sanitize_for_display(&text);
        let _ = sink.write_all(rendered.as_bytes());
        return Some(ApprovalKeyOutcome {
            decision,
            clear_thread: false,
            feedback: None,
        });
    }
    // A `/clear` confirmation needs the worker to remove the saved thread;
    // approval returns that request to the TUI loop, denial changes nothing.
    if let Some(crate::tui::PendingApproval::ClearThread { .. }) = taken {
        if decision == crate::tui::ApprovalDecision::Approve {
            return Some(ApprovalKeyOutcome {
                decision,
                clear_thread: true,
                feedback: None,
            });
        }
        tui_state
            .borrow_mut()
            .push_line("Conversation not cleared.".to_owned());
        return Some(ApprovalKeyOutcome {
            decision,
            clear_thread: false,
            feedback: None,
        });
    }
    let exchange_id = match taken {
        Some(crate::tui::PendingApproval::ToolApproval {
            exchange_id,
            ..
        }) => Some(exchange_id),
        Some(crate::tui::PendingApproval::UndoRestore { .. })
        | Some(crate::tui::PendingApproval::ClearThread { .. })
        | Some(crate::tui::PendingApproval::ToolApprovalDecided { .. })
        | None => None,
    };
    if let Some(exchange_id) = exchange_id {
        tui_state.borrow_mut().pending_approval =
            Some(crate::tui::PendingApproval::ToolApprovalDecided {
                exchange_id,
            });
    }
    let verdict = match decision {
        crate::tui::ApprovalDecision::Approve => "Approved.",
        crate::tui::ApprovalDecision::Deny => {
            if feedback.is_some() {
                "Denied with guidance."
            } else {
                "Denied."
            }
        }
    };
    tui_state.borrow_mut().push_line(verdict.to_owned());
    Some(ApprovalKeyOutcome { decision, clear_thread: false, feedback })
}

/// Resolve one approval-modal key while preserving the historical boolean
/// return used by tests.
pub fn handle_pending_approval_key(
    tui_state: &std::cell::RefCell<crate::tui::TuiState>,
    key: crossterm::event::KeyEvent,
    workspace_root: &Path,
    config_path: &Path,
    sink: &mut crate::tui::TuiSink,
) -> bool {
    handle_pending_approval_key_outcome(
        tui_state,
        key,
        workspace_root,
        config_path,
        sink,
    )
    .is_some()
}

/// Shared approval gate — same function both frontends call (T2 consolidation).
///
/// The stdio path reads a line via the input-queue (`BufRead::read_line`) and
/// the TUI path feeds the modal's `y`/`n` through the same evaluation via a
/// `Cursor` over the modal answer — no parallel approval logic.
pub fn read_approval_via_input_queue<R: BufRead>(
    reader: &mut R,
) -> Result<crate::tui::ApprovalDecision, InteractiveError> {
    const MAX_APPROVAL_INPUT_BYTES: usize = 64 * 1024;
    let mut bytes = Vec::new();
    let n = std::io::Read::take(
        reader,
        u64::try_from(MAX_APPROVAL_INPUT_BYTES + 1).unwrap_or(u64::MAX),
    )
    .read_until(b'\n', &mut bytes)
    .map_err(InteractiveError::Io)?;
    if bytes.len() > MAX_APPROVAL_INPUT_BYTES {
        return Err(InteractiveError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "approval input exceeds the bounded line length",
        )));
    }
    if n == 0 {
        return Ok(crate::tui::ApprovalDecision::Deny);
    }
    let line = String::from_utf8(bytes).map_err(|_| {
        InteractiveError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "approval input is not valid UTF-8",
        ))
    })?;
    Ok(crate::tui::evaluate_approval_input(&line))
}

/// Convenience shared gate for `&str` inputs (both loops call the same
/// `evaluate_approval_input` defined in `tui.rs` — single definition).
pub fn shared_evaluate_approval(input: &str) -> crate::tui::ApprovalDecision {
    crate::tui::evaluate_approval_input(input)
}

/// How long a blocked approval hook waits between shutdown checks.
/// The worker thread cannot serve anything while blocked in the hook,
/// so shutdown unblocks it through the shared stop flag instead of a
/// second channel; 50 ms bounds the exit latency with no busy spin.
const APPROVAL_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(50);

/// Ceiling on how long the worker waits for the frontend's bounded event
/// queue to accept one approval announcement. A full queue is not a verdict:
/// an expired deadline fails closed and stops the worker, mirroring the
/// worker's own bounded event delivery.
const APPROVAL_ANNOUNCE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Worker↔frontend approval exchange for the TUI (Part B).
///
/// The turn runs on the worker thread while the terminal belongs to
/// the UI thread, so the synchronous hook cannot prompt directly.
/// Instead the hook registers a pending request, announces it as a
/// data-only `WorkerEvent::ApprovalRequest`, and blocks for the
/// verdict; the UI thread delivers it straight into the table (no
/// worker cooperation needed, so no deadlock is possible).
///
/// Sharing justification (RUST_STYLE concurrency): the blocked worker
/// and the deciding UI thread are different threads with no
/// pollable common channel (the worker is inside `poll_event`, the
/// UI inside its key pump), so the pending-verdict table is genuinely
/// shared. The lock protects only the table invariant (an entry
/// exists exactly while its hook is blocked); every critical section
/// is insert/remove/send with no blocking and no nesting.
#[derive(Clone)]
pub(crate) struct ApprovalExchange {
    state: std::sync::Arc<std::sync::Mutex<ExchangeState>>,
    events: std::sync::mpsc::SyncSender<crate::session_worker::WorkerEvent>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    announce_timeout: std::time::Duration,
}

#[derive(Default)]
struct ExchangeState {
    next_id: u64,
    pending: std::collections::HashMap<
        u64,
        std::sync::mpsc::Sender<ApprovalVerdict>,
    >,
}

impl std::fmt::Debug for ApprovalExchange {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        let pending = self
            .state
            .lock()
            .map(|state| state.pending.len())
            .unwrap_or(usize::MAX);
        formatter
            .debug_struct("ApprovalExchange")
            .field("pending", &pending)
            .finish_non_exhaustive()
    }
}

impl ApprovalExchange {
    /// Build the exchange both threads share. `events` carries the
    /// request announcement; `stop` unblocks hooks on shutdown.
    pub fn new(
        events: std::sync::mpsc::SyncSender<
            crate::session_worker::WorkerEvent,
        >,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            state: std::sync::Arc::new(std::sync::Mutex::new(
                ExchangeState::default(),
            )),
            events,
            stop,
            announce_timeout: APPROVAL_ANNOUNCE_TIMEOUT,
        }
    }

    /// Tests only: shorten the announcement deadline so the timeout path is
    /// observable without waiting the production bound.
    #[cfg(test)]
    pub(super) fn with_announce_timeout(
        mut self,
        timeout: std::time::Duration,
    ) -> Self {
        self.announce_timeout = timeout;
        self
    }

    /// A disconnected exchange for handles without a worker (tests,
    /// scripted sources): every request denies, nothing blocks.
    #[cfg(test)]
    pub fn detached() -> Self {
        let (events, _) = std::sync::mpsc::sync_channel(1);
        Self::new(
            events,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
    }

    /// Worker side: announce one request and block for its verdict.
    /// A dead frontend, a shutdown, or an unknown failure denies
    /// fail-closed; only an explicit approve approves.
    pub fn request_blocking(
        &self,
        tool_name: &str,
        lines: Vec<String>,
    ) -> ApprovalVerdict {
        let (id, receiver) = {
            let mut state = self.lock_state();
            let id = state.next_id;
            state.next_id = state.next_id.wrapping_add(1);
            let (sender, receiver) = std::sync::mpsc::channel();
            state.pending.insert(id, sender);
            (id, receiver)
        };
        let announced = self.announce(
            crate::session_worker::WorkerEvent::ApprovalRequest {
                id,
                tool_name: tool_name.to_owned(),
                lines,
            },
            self.announce_timeout,
        );
        if !announced {
            self.remove(id);
            return ApprovalVerdict::Deny;
        }
        loop {
            match receiver.recv_timeout(APPROVAL_POLL_INTERVAL) {
                Ok(verdict) => {
                    self.remove(id);
                    return verdict;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.remove(id);
                    return ApprovalVerdict::Deny;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.stop.load(std::sync::atomic::Ordering::SeqCst) {
                        self.remove(id);
                        return ApprovalVerdict::Deny;
                    }
                }
            }
        }
    }

    /// Offer one event to the bounded frontend queue without ever parking the
    /// worker indefinitely. The deadline is the only bounded wait; a stop,
    /// disconnect, or expired deadline fails closed and marks the worker
    /// stopped. The caller removes its pending entry on `false`.
    fn announce(
        &self,
        event: crate::session_worker::WorkerEvent,
        timeout: std::time::Duration,
    ) -> bool {
        let mut event = Some(event);
        let deadline = std::time::Instant::now().checked_add(timeout);
        loop {
            if self.stop.load(std::sync::atomic::Ordering::SeqCst) {
                return false;
            }
            match self.events.try_send(event.take().expect("event sent once"))
            {
                Ok(()) => return true,
                Err(std::sync::mpsc::TrySendError::Full(value)) => {
                    event = Some(value);
                    let expired = match deadline {
                        Some(limit) => std::time::Instant::now() >= limit,
                        None => true,
                    };
                    if expired {
                        self.stop
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        return false;
                    }
                    std::thread::sleep(APPROVAL_POLL_INTERVAL);
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
                    return false;
                }
            }
        }
    }

    /// UI side: deliver one verdict. Returns `false` for an unknown
    /// or already-resolved id. This layer stays silent (the verdict
    /// path renders loudly); an entry orphaned by a dead worker
    /// thread can only make this return `false`, never hang: the
    /// hook it belonged to is gone with its thread.
    pub fn deliver(&self, id: u64, verdict: ApprovalVerdict) -> bool {
        let sender = self.lock_state().pending.remove(&id);
        match sender {
            Some(sender) => sender.send(verdict).is_ok(),
            None => false,
        }
    }

    /// Pending request count (tests only).
    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.lock_state().pending.len()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ExchangeState> {
        self.state.lock().unwrap_or_else(|poison| {
            // Critical sections never panic (insert/remove/send
            // only), so poison means a foreign bug; the table itself
            // stays usable.
            poison.into_inner()
        })
    }

    fn remove(&self, id: u64) {
        self.lock_state().pending.remove(&id);
    }
}

/// Build the executor resolver over one exchange (worker thread).
///
/// Rendering reuses the single shared helper, so the modal shows
/// exactly what stdio would print.
pub(crate) fn exchange_resolver(
    exchange: ApprovalExchange,
) -> siralos_core::tool::SharedApprovalResolver {
    siralos_core::tool::SharedApprovalResolver::new(
        move |request: &ApprovalRequest| {
            exchange.request_blocking(
                &request.tool_name,
                super::render_approval_request(request),
            )
        },
    )
}

/// T2 helper: build a bounded, sanitized approval modal from the lines the
/// session rendered through the sink (exactly as stdio would render them).
/// The stdio render is already bounded; the modal shows at most the last
/// 30 lines with a truncation marker (see `ApprovalModal::new`).
pub fn build_approval_modal(lines: Vec<String>) -> crate::tui::ApprovalModal {
    crate::tui::ApprovalModal::new(lines)
}
