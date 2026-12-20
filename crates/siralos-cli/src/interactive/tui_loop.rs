//! The TUI event loop: the TUI slash-command dispatch and the
//! terminal-loop runner that drives the shared worker session.

use super::self_rebuild::{self, RebuildInput, RelaunchPlan};
use super::{
    InteractiveError, InteractiveOptions, ModelListingGate, Path, Rc, RefCell,
    SKILL_USAGE, SessionScope, SlashCommand, TuiState, Until, VecDeque,
    WorkerCommand, WorkerEvent, WorkerGuard, WorkerSource, Write, ask_worker,
    ask_worker_effects, await_worker_ready, drain_pending_worker,
    drain_ui_spec_form, execute_ui_remove,
    handle_pending_approval_key_outcome, handle_tui_mouse, io,
    is_unknown_slash_command, load_sourced_user_specs,
    model_listing_diagnostic, model_listing_gate, observe_config_for_write,
    open_model_picker_via_worker, parse_slash_command, relay_suspended_turn,
    render_answer, render_cost_segment, render_evolve_lines,
    render_model_line, render_modules, render_provider_line_display,
    render_ui_list_text, resolve_workspace_root, safe_alias_for_display,
    sanitize_for_display, slash_command_catalog, spawn_tui_worker,
    switch_model_via_worker, transient_status, write_provider_config_at,
};

/// Whether the running turn is suspended on trusted input or approval.
/// Status requests and queued chat prompts wait until it settles.
fn awaiting_user_input(state: &Rc<RefCell<TuiState>>) -> bool {
    awaiting_user_input_state(&state.borrow())
}

pub(super) fn awaiting_user_input_state(state: &TuiState) -> bool {
    state.outside_path_pending.is_some()
        || state
            .pending_approval
            .as_ref()
            .and_then(|approval| approval.suspended_exchange_id())
            .is_some()
}

/// Close a turn only when no trusted input or approval owns it. Returns
/// whether the turn ended.
pub(super) fn finish_turn_if_settled(state: &Rc<RefCell<TuiState>>) -> bool {
    if awaiting_user_input(state) {
        false
    } else {
        state.borrow_mut().end_turn();
        true
    }
}

/// Take one queued chat prompt only when no trusted input or approval owns
/// the turn. The queue is left untouched while the worker is suspended.
pub(super) fn take_queued_prompt(
    state: &Rc<RefCell<TuiState>>,
    queued: &mut std::collections::VecDeque<String>,
) -> Option<String> {
    if awaiting_user_input_state(&state.borrow()) {
        None
    } else {
        queued.pop_front()
    }
}

/// Drop queued submissions that belong to the conversation being replaced.
/// Returns the count; contents are never surfaced.
#[cfg(any(windows, test))]
pub(super) fn cancel_queued_submissions(
    queued: &mut VecDeque<String>,
) -> usize {
    let count = queued.len();
    queued.clear();
    count
}

/// Whether an idle status restage may run at `now`: due, not busy, and not
/// suspended on trusted path/approval input.
pub(super) fn status_refresh_allowed(
    state: &TuiState,
    now: std::time::Instant,
) -> bool {
    !awaiting_user_input_state(state)
        && state.busy_since.is_none()
        && state.status_tick_due(now)
}

/// Edit the pending outside-path input without ordinary chat handling:
/// no history navigation, palette, slash commands, or reasoning keys. Only
/// text insertion and backspace reach the private buffer.
pub(super) fn handle_outside_path_edit_key(
    state: &mut TuiState,
    key: crossterm::event::KeyEvent,
) {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    if key.kind != KeyEventKind::Press {
        return;
    }
    match key.code {
        KeyCode::Char(ch)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if state.input.len() + ch.len_utf8() <= crate::tui::MAX_INPUT_BYTES
            {
                state.input.push(ch);
            }
        }
        KeyCode::Backspace => {
            state.input.pop();
        }
        _ => {}
    }
}

/// Append trusted pasted text to the path buffer, bounded to the same input
/// ceiling as typed characters.
pub(super) fn append_outside_path_text(state: &mut TuiState, text: &str) {
    let mut remaining =
        crate::tui::MAX_INPUT_BYTES.saturating_sub(state.input.len());
    if remaining == 0 {
        return;
    }
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        if ch.len_utf8() > remaining {
            break;
        }
        remaining -= ch.len_utf8();
        end = index + ch.len_utf8();
    }
    state.input.push_str(&text[..end]);
}

/// Take the path typed for a pending outside request without touching prompt
/// history or the transcript, then restore the saved chat draft. Blank input
/// is a cancellation.
pub(super) fn take_outside_path_input(state: &mut TuiState) -> Option<String> {
    state.take_outside_path()
}

/// UI panels refresh (ADR 0039 P4): entering the view (F2 arm)
/// asks for one panel report; the pump arm stages the snapshot and
/// clears nothing else. Returns whether a fetch ran (test seam; the
/// loop ignores the answer either way).
pub(super) fn refresh_panels_if_requested(
    worker: &mut WorkerSource,
    sink: &mut crate::tui::TuiSink,
    state: &Rc<RefCell<TuiState>>,
    pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    progress: &mut dyn FnMut() -> bool,
    reasoning: &mut dyn FnMut(&str),
) -> bool {
    if awaiting_user_input(state) {
        // The worker is blocked in the path/approval exchange and serves no
        // queue; keep the request pending until the turn settles.
        return false;
    }
    let refresh = {
        let mut guard = state.borrow_mut();
        if guard.panels_view && guard.panels_refresh_pending {
            guard.panels_refresh_pending = false;
            true
        } else {
            false
        }
    };
    if !refresh {
        return false;
    }
    let _ = ask_worker(
        worker,
        sink,
        state,
        pane,
        progress,
        reasoning,
        WorkerCommand::PanelsReport,
        Until::Answer,
    );
    true
}

/// Status strip restaging (ADR 0039 amendment 2026-10-20): the
/// always-visible strip renders the staged panels projection, so the
/// idle loop fetches one `PanelsReport` when never staged, or once
/// per refresh period since the last stamping, and never while the
/// turn marker is up (the worker is blocked in the exchange and
/// serves no queue). Returns whether a fetch ran (test seam; the
/// loop ignores the answer either way).
pub(super) fn stage_status_tick_if_due(
    worker: &mut WorkerSource,
    sink: &mut crate::tui::TuiSink,
    state: &Rc<RefCell<TuiState>>,
    pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    progress: &mut dyn FnMut() -> bool,
    reasoning: &mut dyn FnMut(&str),
) -> bool {
    let due = {
        let guard = state.borrow();
        status_refresh_allowed(&guard, std::time::Instant::now())
    };
    if !due {
        return false;
    }
    let _ = ask_worker(
        worker,
        sink,
        state,
        pane,
        progress,
        reasoning,
        WorkerCommand::PanelsReport,
        Until::Answer,
    );
    true
}

/// Dispatch one parsed [`SlashCommand`] to the TUI sink — the second thin
/// per-frontend writer over the shared parse + render helpers, and since C2
/// step 3 the frontend half of the worker boundary.
///
/// The session is NOT here any more (decision 167). An arm that needs it sends
/// a [`WorkerCommand`] and relays the answer; an arm that only renders reads
/// the cached `Ready` snapshot. The capability state the old signature carried
/// — the tool definitions, the permission policy, the module hosts and
/// manifests, the module selection and the context control — went with it
/// (decision 168 R4: capability is authority, and the frontend may not hold
/// authority it cannot enforce). Returns `true` when the loop must exit.
/// Resolve one undo target and arm its confirmation modal: the
/// TUI shape of the confirmation gate. A refusal renders as text;
/// approval executes the restore behind the recorded confirmation
/// when the modal verdict arrives.
fn arm_undo_modal(
    state: &Rc<RefCell<TuiState>>,
    sink: &mut crate::tui::TuiSink,
    workspace_root: &Path,
    id: &str,
) {
    let store = match crate::interactive::undo::open_undo_store(workspace_root)
    {
        Ok(store) => store,
        Err(error) => {
            let rendered =
                sanitize_for_display(&format!("{}\n", error.message));
            let _ = sink.write_all(rendered.as_bytes());
            return;
        }
    };
    match crate::interactive::undo::plan_undo_restore(&store, id) {
        Err(error) => {
            let rendered =
                sanitize_for_display(&format!("{}\n", error.message));
            let _ = sink.write_all(rendered.as_bytes());
        }
        Ok(plan) => {
            let mut guard = state.borrow_mut();
            guard.pending_approval =
                Some(crate::tui::PendingApproval::UndoRestore {
                    // Sanitize at arming (worker.rs does the same for
                    // tool approvals): record fields are hostile data
                    // until they pass the output boundary, even though
                    // the render path sanitizes again.
                    modal: crate::tui::ApprovalModal::new(
                        crate::interactive::undo::render_undo_prompt(&plan)
                            .lines()
                            .map(sanitize_for_display)
                            .collect(),
                    ),
                    checkpoint_id: plan.id.clone(),
                });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_tui_command(
    command: &SlashCommand<'_>,
    workspace_root: &Path,
    config_path: &Path,
    scoped: bool,
    state: &Rc<RefCell<TuiState>>,
    sink: &mut crate::tui::TuiSink,
    worker: &mut WorkerSource,
    pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    progress: &mut dyn FnMut() -> bool,
    reasoning: &mut dyn FnMut(&str),
) -> Result<bool, InteractiveError> {
    match command {
        // `/context` and `/tools` read capability state to RENDER it, and the
        // render belongs where the control is applied (decision 168 R4): the
        // worker holds the projection, the context control and the audit, and
        // answers with the very bytes the frontend used to build.
        SlashCommand::Context => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::ContextReport,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::Tools => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::ToolsReport,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::Cost => {
            // The frontend mirrors the worker's metrics on every `Ready` —
            // the same `SessionMetrics` the footer row renders — so the
            // report comes from that mirror and cannot disagree with it. No
            // worker round-trip: the value is already here.
            let rendered = {
                let guard = state.borrow();
                render_cost_segment(&guard.metrics)
            };
            let _ = sink.write_all(sanitize_for_display(&rendered).as_bytes());
        }
        SlashCommand::Modules => {
            // Display only. A scoped session owns the resolved module record
            // and its startup lock decision, so the worker renders it; the
            // local path must not re-read declarations the session did not
            // apply.
            if scoped {
                let answer = ask_worker(
                    worker,
                    sink,
                    state,
                    pane,
                    progress,
                    reasoning,
                    WorkerCommand::ModulesReport,
                    Until::Answer,
                )?;
                render_answer(answer, sink)?;
            } else {
                let rendered =
                    sanitize_for_display(&render_modules(workspace_root));
                let _ = sink.write_all(rendered.as_bytes());
            }
        }
        SlashCommand::Permissions => {
            // The live loop intercepts this between turns, where it owns the
            // terminal and the worker replacement. A direct dispatch has no
            // picker and must not pretend to change anything.
            let rendered = sanitize_for_display(
                "permissions can be changed with /permissions between turns in the Windows interactive session\n",
            );
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::New => {
            let effects = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::NewConversation,
                Until::Answer,
            )?;
            match effects.answer {
                Some(WorkerEvent::Report(text)) => {
                    {
                        let mut guard = state.borrow_mut();
                        guard.begin_fresh_conversation();
                        crate::tui::push_banner_and_greeting(&mut guard);
                    }
                    let rendered = sanitize_for_display(&text);
                    let _ = sink.write_all(rendered.as_bytes());
                }
                other => render_answer(other, sink)?,
            }
        }
        SlashCommand::Exit => return Ok(true),
        SlashCommand::SelfRebuild => {
            // The live loop intercepts this BEFORE a turn starts: it owns the
            // terminal and the process handoff. A direct dispatch still
            // applies the idle guard so a busy state gets the clear refusal;
            // an idle direct dispatch has no terminal to restore and cannot
            // rebuild in place.
            let message =
                match self_rebuild::idle_refusal(&state.borrow(), scoped) {
                    Some(refusal) => format!("{refusal}\n"),
                    None => {
                        "self-rebuild runs from the TUI prompt between turns\n"
                            .to_owned()
                    }
                };
            let rendered = sanitize_for_display(&message);
            let _ = sink.write_all(rendered.as_bytes());
        }
        // The module rebuild mutates the session's module registry and
        // activates hosts, so the session does it (decision 168 R4).
        SlashCommand::Rebuild => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::Rebuild,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::UiList => {
            // Display only from the workspace file: local render.
            let rendered =
                sanitize_for_display(&render_ui_list_text(workspace_root));
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::UiAdd => {
            // Opens the spec form; submit drains through the worker
            // boundary via the completed form (input.rs drives).
            state.borrow_mut().ui_spec_form =
                Some(crate::tui::UiSpecForm::new_add());
        }
        SlashCommand::UiEdit(id) => {
            let Some(id) = id.filter(|id| !id.is_empty()) else {
                let _ = sink.write_all(
                    sanitize_for_display("usage: /ui-edit <id>\n").as_bytes(),
                );
                return Ok(false);
            };
            match load_sourced_user_specs(workspace_root)
                .unwrap_or_default()
                .into_iter()
                .find(|each| each.spec.id() == id)
            {
                Some(item) => {
                    state.borrow_mut().ui_spec_form =
                        Some(crate::tui::UiSpecForm::new_edit(id, &item.spec));
                }
                None => {
                    let _ = sink.write_all(
                        sanitize_for_display(&format!(
                            "no ui component {id:?}\n"
                        ))
                        .as_bytes(),
                    );
                }
            }
        }
        SlashCommand::UiRemove(id) => {
            // File-local mutation under a fresh observation: no
            // session state involved, so no worker round trip.
            let rendered = sanitize_for_display(&execute_ui_remove(
                workspace_root,
                id.unwrap_or(""),
            ));
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::Undo(argument) => match argument {
            None => {
                let text = match crate::interactive::undo::open_undo_store(
                    workspace_root,
                ) {
                    Ok(store) => {
                        crate::interactive::undo::render_undo_list(&store)
                    }
                    Err(error) => format!("{}\n", error.message),
                };
                let rendered = sanitize_for_display(&text);
                let _ = sink.write_all(rendered.as_bytes());
            }
            Some(id) => {
                arm_undo_modal(state, sink, workspace_root, id);
            }
        },
        SlashCommand::UndoLast => {
            let store = match crate::interactive::undo::open_undo_store(
                workspace_root,
            ) {
                Ok(store) => store,
                Err(error) => {
                    let rendered =
                        sanitize_for_display(&format!("{}\n", error.message));
                    let _ = sink.write_all(rendered.as_bytes());
                    return Ok(false);
                }
            };
            let id = match crate::interactive::undo::resolve_last_restorable(
                &store,
            ) {
                Ok(id) => id,
                Err(error) => {
                    let rendered =
                        sanitize_for_display(&format!("{}\n", error.message));
                    let _ = sink.write_all(rendered.as_bytes());
                    return Ok(false);
                }
            };
            arm_undo_modal(state, sink, workspace_root, &id);
        }
        SlashCommand::UiPreview(id) => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::UiPreview(id.unwrap_or("").to_owned()),
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::Provider => {
            // Rendered from the cached snapshot. The raw credential never
            // crosses (decision 168 R2), so the display form is what shows —
            // and it is already redacted where it lives.
            let (provider, credential) = {
                let state = state.borrow();
                (state.provider.clone(), state.credential_display.clone())
            };
            let rendered =
                sanitize_for_display(&render_provider_line_display(
                    provider.as_deref(),
                    credential.unwrap_or_else(|| "absent".to_owned()),
                ));
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::ProviderRemove => {
            // Intercepted in-loop (opening the confirmation needs the
            // `TuiState`, which this writer does not hold), so this arm is
            // unreachable — kept only for exhaustiveness.
        }
        SlashCommand::Model(argument) => {
            // Bare `/model` is intercepted in-loop (it opens the switch
            // picker), so the display fallback here is for direct callers.
            // `Some(id)` is the same switch-and-persist as the stdio form,
            // split across the boundary by decision 167 D3.
            match argument {
                None => {
                    let model = state.borrow().model.clone();
                    let rendered = sanitize_for_display(&render_model_line(
                        model.as_deref(),
                        None,
                    ));
                    let _ = sink.write_all(rendered.as_bytes());
                }
                Some(id) => {
                    switch_model_via_worker(
                        config_path,
                        sink,
                        state,
                        worker,
                        pane,
                        progress,
                        reasoning,
                        id,
                    )?;
                }
            }
        }
        SlashCommand::Models => {
            // I6: the fetch reads the endpoint and the credential, so it runs
            // where they live (decision 168 R2) and only the ids cross. The
            // gate is shared with stdio: an absent credential is valid for a
            // public Generic endpoint, while a declared-but-unresolved one is
            // a distinct refusal rather than an anonymous request.
            let gate = {
                let state = state.borrow();
                model_listing_gate(
                    state.provider.as_deref(),
                    state.endpoint.as_deref(),
                    state.credential_display.is_some(),
                    state.credential_resolved,
                )
            };
            if gate != ModelListingGate::Ready {
                let sanitized =
                    sanitize_for_display(model_listing_diagnostic(gate));
                let _ = sink.write_all(sanitized.as_bytes());
            } else {
                let answer = ask_worker(
                    worker,
                    sink,
                    state,
                    pane,
                    progress,
                    reasoning,
                    WorkerCommand::ModelsFetch,
                    Until::Answer,
                )?;
                match answer {
                    Some(WorkerEvent::Models(models)) => {
                        if models.is_empty() {
                            let line = "no models returned\n";
                            let _ = sink.write_all(
                                sanitize_for_display(line).as_bytes(),
                            );
                        } else {
                            for id in models {
                                let line = format!(
                                    "{}\n",
                                    safe_alias_for_display(&id)
                                );
                                let sanitized = sanitize_for_display(&line);
                                let _ = sink.write_all(sanitized.as_bytes());
                            }
                        }
                    }
                    Some(WorkerEvent::Failed(_message)) => {
                        let line = "models fetch error (details hidden)\n";
                        let sanitized = sanitize_for_display(line);
                        let _ = sink.write_all(sanitized.as_bytes());
                    }
                    // The relay has already reported a worker that stopped.
                    _ => {}
                }
            }
        }
        SlashCommand::Evolve => {
            let rendered = sanitize_for_display(&render_evolve_lines());
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::Reload => {
            // The reload READS the profile, RECOMPOSES and moves the live
            // cells, so it runs with the session (decision 167 D3) and returns
            // the report this frontend shows. The header is re-announced with
            // it, so `/reload` no longer leaves a stale one behind.
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::Reload,
                Until::Applied,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::Mouse => {
            // Intercepted in-loop (flipping needs the live `TuiState` plus
            // the `TerminalGuard` re-pair held by the loop), so this
            // sink-only arm is unreachable — kept for exhaustiveness.
        }
        SlashCommand::SkillUsage => {
            let rendered = sanitize_for_display(SKILL_USAGE);
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::Skill { name, task } => {
            let _ = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::Skill {
                    name: (*name).to_owned(),
                    task: (*task).to_owned(),
                },
                Until::TurnFinished,
            )?;
        }
        SlashCommand::Prompt(prompt) => {
            // The turn runs where the session is. The relay renders the whole
            // turn -- deltas through the sanitizer, the thinking to its sink,
            // the pane snapshots, the demand tick's effect and the end signal.
            // A tool approval suspends the turn mid-round instead of ending
            // it: the relay arms the modal (with the exchange id in the
            // `ToolApproval` state) and the main loop below routes its
            // keys, delivers the verdict, and resumes the turn.
            let _ = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::Prompt((*prompt).to_owned()),
                Until::TurnFinished,
            )?;
        }
    }
    Ok(false)
}

/// Deliver one tool-approval modal verdict straight into the shared
/// exchange (Part B).
///
/// Provider-removal confirmations resolve locally and never reach
/// here (their approval carries no exchange id). Returns
/// whether a verdict was delivered: `false` means no tool approval
/// was pending (nothing to do) or the exchange no longer holds the
/// id (stale double keypress after a shutdown unblocked the hook —
/// loud, since the worker may still be waiting on the stop flag).
pub(super) fn deliver_tool_approval_verdict(
    state: &Rc<RefCell<TuiState>>,
    exchange: &super::ApprovalExchange,
    sink: &mut crate::tui::TuiSink,
    decision: crate::tui::ApprovalDecision,
) -> bool {
    let Some(id) = state
        .borrow()
        .pending_approval
        .as_ref()
        .and_then(|approval| approval.suspended_exchange_id())
    else {
        return false;
    };
    let verdict = match decision {
        crate::tui::ApprovalDecision::Approve => {
            siralos_core::tool::ApprovalVerdict::Approve
        }
        crate::tui::ApprovalDecision::Deny => {
            siralos_core::tool::ApprovalVerdict::Deny
        }
    };
    if !exchange.deliver(id, verdict) {
        let _ = sink.write_all(
            sanitize_for_display(
                "approval delivery failed (details hidden)\n",
            )
            .as_bytes(),
        );
        return false;
    }
    true
}

/// Resume a verdict-delivered tool-approval turn (Part B).
///
/// Clears the exchange id first (a fresh suspension re-arms it),
/// re-enters the still-running turn, and ends it when it completes.
/// A re-suspension leaves the turn open for the main loop's next
/// verdict; the `working` clock and thinking anchor stay armed
/// across the whole suspension. A relay error propagates (the loop
/// exits and the worker is shut down; the clock stays armed on that
/// dead session, which is benign because nothing renders it again).
pub(super) fn resume_suspended_turn(
    worker: &mut WorkerSource,
    sink: &mut crate::tui::TuiSink,
    state: &Rc<RefCell<TuiState>>,
    pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    progress: &mut dyn FnMut() -> bool,
    reasoning: &mut dyn FnMut(&str),
) -> Result<(), InteractiveError> {
    state.borrow_mut().pending_approval = None;
    relay_suspended_turn(worker, sink, state, pane, progress, reasoning)?;
    // A fresh suspension re-arms trusted input above; only a completed
    // turn ends (ending a re-suspended turn would stop the `working`
    // clock and disarm the thinking anchor mid-turn).
    finish_turn_if_settled(state);
    Ok(())
}

/// Reopen the workspace permission picker and, on explicit Apply, replace the
/// scoped worker with a fresh scoped conversation.
///
/// From an ordinary (unscoped) TUI session, `/permissions` now opens the same
/// picker the `--permissions` entry uses; Apply always enters scoped mode,
/// even when every entry stays checked, and Esc returns to the existing
/// conversation. When reopening an already scoped session, unchanged choices
/// keep the current worker and conversation (the existing behavior).
///
/// The picker borrows the live terminal, so it uses the same input owner and
/// draw path as the picker that starts the session. A replacement stops and
/// joins the old worker first, clears the model-visible conversation and any
/// queued submission, then composes a fresh scoped worker with the merged
/// policy.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn reopen_session_permissions(
    terminal: &Rc<
        RefCell<
            ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
        >,
    >,
    worker: &mut WorkerGuard,
    scope: &mut Option<SessionScope>,
    config_path: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    workspace_root: &Path,
    state: &Rc<RefCell<TuiState>>,
    pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    sink: &mut crate::tui::TuiSink,
    pending_submits: &mut VecDeque<String>,
    progress: &mut dyn FnMut() -> bool,
    reasoning: &mut dyn FnMut(&str),
) -> Result<(), InteractiveError> {
    // A scoped composition refuses an approved replay profile before it
    // starts. Detect that HERE, before the picker and before any queued
    // prompt is cancelled or the current worker is stopped, so the replay
    // session stays alive (and still answers /context).
    if scope.is_none() {
        let answer = ask_worker(
            worker.source(),
            sink,
            state,
            pane,
            progress,
            reasoning,
            WorkerCommand::ScopedPermissionsCheck,
            Until::Answer,
        )?;
        if let Some(WorkerEvent::Report(message)) = answer {
            if !message.is_empty() {
                let rendered = sanitize_for_display(&format!("{message}\n"));
                sink.write_all(rendered.as_bytes())
                    .map_err(InteractiveError::Io)?;
                return Ok(());
            }
        }
    }
    let selected = {
        let mut terminal = terminal.borrow_mut();
        match scope.as_ref() {
            Some(current) => crate::interactive::pick_session_permissions(
                &mut terminal,
                workspace_root,
                &current.policy,
                &current.edit_grant,
            ),
            None => crate::interactive::pick_new_scope_permissions(
                &mut terminal,
                workspace_root,
            ),
        }
    };
    let selected = match selected {
        Ok(selected) => selected,
        Err(InteractiveError::Permissions(message)) => {
            let _ = sink.write_all(
                sanitize_for_display(&format!(
                    "permissions not applied: {message}\n"
                ))
                .as_bytes(),
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let Some(selection) = selected else {
        let _ = sink.write_all(
            sanitize_for_display("permissions unchanged\n").as_bytes(),
        );
        return Ok(());
    };
    let new_scope = selection.into_scope();
    let denied_items = new_scope.denied_items;
    let edit_items = new_scope.edit_items;
    let cancelled = cancel_queued_submissions(pending_submits);
    if let Err(error) = worker.shutdown_result() {
        let _ = sink.write_all(
            sanitize_for_display(
                "permissions replacement failed; stopping the scoped run\n",
            )
            .as_bytes(),
        );
        return Err(InteractiveError::Worker(error));
    }
    {
        let mut state = state.borrow_mut();
        state.begin_fresh_conversation();
        crate::tui::push_banner_and_greeting(&mut state);
        if cancelled > 0 {
            state.push_line(format!(
                "Cancelled {cancelled} queued submission(s) from the previous conversation."
            ));
        }
    }
    *pane.borrow_mut() = None;
    let source = WorkerSource::new(spawn_tui_worker(
        workspace_root,
        config_path,
        Some(&new_scope),
        approval_audit_root,
    ));
    let source = match await_worker_ready(source, state, pane) {
        Ok(source) => source,
        Err(error) => {
            let _ = sink.write_all(
                sanitize_for_display(
                    "permissions replacement failed; stopping the scoped run\n",
                )
                .as_bytes(),
            );
            return Err(error);
        }
    };
    *worker = WorkerGuard::new(source);
    *scope = Some(new_scope);
    let applied = if edit_items == 0 {
        format!(
            "Read permissions applied: {denied_items} item(s) denied; Edit off for this run; fresh scoped conversation (commands off)"
        )
    } else {
        format!(
            "Read permissions applied: {denied_items} item(s) denied; Edit on for {edit_items} exact file(s); fresh scoped conversation (commands off)"
        )
    };
    state.borrow_mut().push_line(applied);
    Ok(())
}

/// Non-Windows live loops keep the local command but refuse to open the
/// Windows-only picker.
#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn reopen_session_permissions(
    _terminal: &Rc<
        RefCell<
            ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
        >,
    >,
    _worker: &mut WorkerGuard,
    _scope: &mut Option<SessionScope>,
    _config_path: Option<&Path>,
    _approval_audit_root: Option<std::path::PathBuf>,
    _workspace_root: &Path,
    _state: &Rc<RefCell<TuiState>>,
    _pane: &Rc<RefCell<Option<crate::tui::ContextPaneData>>>,
    sink: &mut crate::tui::TuiSink,
    _pending_submits: &mut VecDeque<String>,
    _progress: &mut dyn FnMut() -> bool,
    _reasoning: &mut dyn FnMut(&str),
) -> Result<(), InteractiveError> {
    let _ = sink.write_all(
        sanitize_for_display(
            "permissions: the Read picker is available only in the Windows interactive session\n",
        )
        .as_bytes(),
    );
    Ok(())
}

/// What one TUI run leaves for its caller after the terminal is restored.
#[derive(Debug)]
pub enum TuiRunOutcome {
    /// The session ended normally (`/exit`, Ctrl+C, end of input).
    Closed,
    /// `/self-rebuild` closed the session. The terminal is restored, the
    /// worker is joined, and the conversation thread is saved; the caller
    /// prints the path-free message and opens the replacement.
    Relaunch(RelaunchPlan),
}

/// Run the TUI shell session (the default frontend when stdout is a TTY;
/// `--stdio` forces the stdio frontend, plain non-TTY uses stdio silently).
///
/// T1 composition: this function reuses the SAME seams the stdio loop calls
/// (`ensure_entity`, the command dispatch, `drain_events` with a [`crate::tui::TuiSink`],
/// the sanitizer, the input-queue/command-catalog vocabulary). Because
/// `run_interactive_session` blocks on `BufRead::read_line`, it would starve the
/// `crossterm::event::poll` pump, so this loop calls the SAME shared helpers
/// through its own terminal wiring. T2 consolidated the approval surface; T3
/// consolidated the audit/pane gating; T4 (decision 108) settles the FINAL
/// ledger — shared: `parse_slash_command`,
/// `render_context_segment`/`render_tools_segment` (now called by the worker),
/// `dispatch_stdio_command`/`dispatch_tui_command`, `handle_key`,
/// `flush_record_replay` (now the worker's). Permanent residual: the TUI loop
/// owns the `TerminalGuard`/`Terminal`/`TuiState`/`TuiSink` terminal state (plus
/// Ctrl+C-exit, the PageUp viewport lookup, and the modal verdict lines).
///
/// C2 step 3 (ticket 130): the SESSION IS NOT HERE. The worker composes it
/// (decision 167), this loop holds only commands, events and the cached
/// `Ready`/`Pane` snapshots, and the two talk over the channels in
/// [`crate::session_worker`]. The provider's cadence no longer sets the frame
/// cadence: the relay ticks on its own clock while the worker is silent.
///
/// The terminal state is restored via a drop guard on every exit path
/// (panic-safe), and the worker is stopped and joined before that guard runs
/// (decision 168 R6).
pub fn run_interactive_tui_stdio(
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<TuiRunOutcome, InteractiveError> {
    run_interactive_tui_with_options(
        InteractiveOptions::default(),
        approval_audit_root,
    )
}

/// Run the TUI shell with explicit options (workspace root / config path).
///
/// `approval_audit_root` is the trusted root the binary entry resolved once;
/// the worker composes the session with exactly this value.
pub fn run_interactive_tui_with_options(
    options: InteractiveOptions<'_>,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<TuiRunOutcome, InteractiveError> {
    run_interactive_tui_inner(options, None, approval_audit_root)
}

/// Run the TUI shell with a one-run Workspace Read scope.
pub fn run_interactive_tui_scoped(
    options: InteractiveOptions<'_>,
    scope: SessionScope,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<TuiRunOutcome, InteractiveError> {
    run_interactive_tui_inner(options, Some(scope), approval_audit_root)
}

fn run_interactive_tui_inner(
    options: InteractiveOptions<'_>,
    mut scope: Option<SessionScope>,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<TuiRunOutcome, InteractiveError> {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Instant;

    use crate::tui::{TerminalGuard, TuiSink, TuiState, draw_with_pane};

    // --- The worker composes the session BEFORE the alternate screen (R6) ---
    // Startup diagnostics (lock drift, skill/context warnings, profile and
    // credential errors) are `eprintln` from the worker thread. This waits for
    // its first event, so every one of them is on the normal screen before the
    // alternate screen exists — and a composition failure is reported exactly
    // where the synchronous composition used to report it.
    //
    // R1: the frontend keeps the workspace root, because it owns the profile
    // writes (`/provider`, `/provider remove`, `/model`).
    let workspace_root = match options.workspace_root {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()
            .map_err(InteractiveError::CurrentDirectory)?,
    };
    let workspace_root = resolve_workspace_root(&workspace_root)?;
    // The route writers observe the same trusted file composition reads.
    let config_path =
        crate::configuration::user_config_path(options.config_path)
            .map_err(InteractiveError::Configuration)?;
    let pane_cache: Rc<RefCell<Option<crate::tui::ContextPaneData>>> =
        Rc::new(RefCell::new(None));
    let tui_state = Rc::new(RefCell::new(TuiState::new()));
    let worker = await_worker_ready(
        WorkerSource::new(spawn_tui_worker(
            &workspace_root,
            options.config_path,
            scope.as_ref(),
            approval_audit_root.clone(),
        )),
        &tui_state,
        &pane_cache,
    )?;

    // Guard restores raw mode + alternate screen on every exit path.
    // `mut`: `/mouse` re-pairs the terminal escape through it in-loop.
    let mut _guard = match TerminalGuard::enter() {
        Ok(guard) => guard,
        Err(error) => {
            // No terminal was taken over, but the worker is already running:
            // stop it and WAIT, so its one flush happens on this exit path too.
            let shutdown = WorkerGuard::new(worker).shutdown_result();
            return Err(match shutdown {
                Ok(()) => InteractiveError::Io(error),
                Err(reason) => InteractiveError::Io(io::Error::other(
                    format!("{error}; worker shutdown failed: {reason}"),
                )),
            });
        }
    };
    // C2 step 4: declared AFTER the terminal guard, so it drops FIRST — the
    // worker is stopped and joined (and the recordings flushed exactly once, by
    // the one owner) before the terminal is restored, on EVERY exit path.
    let mut worker = WorkerGuard::new(worker);
    // Set only when a `/self-rebuild` attempt reached its decision. The loop
    // breaks out immediately, so a second command can never start another
    // attempt on this process (no re-entrancy, no queued replay).
    let mut relaunch: Option<RelaunchPlan> = None;
    // Keep every fallible terminal/UI operation inside one fallible scope. The
    // worker is stopped after the scope returns, so an early `?` still gets a
    // typed flush/quiesce result instead of relying only on `Drop`'s log.
    let run_result = (|| -> Result<(), InteractiveError> {
        let backend =
            ratatui::backend::CrosstermBackend::new(std::io::stdout());
        // S2 chunk 4: the terminal is SHARED, because the sink must be able to
        // ask for a frame while a streamed turn is arriving -- the loop itself
        // is blocked inside the drain at that moment.
        let terminal =
            Rc::new(RefCell::new(ratatui::Terminal::new(backend).map_err(
                |e| InteractiveError::Io(io::Error::other(e.to_string())),
            )?));
        {
            // H2: banner + greeting at session start (TUI-only, stdio unchanged).
            // The header itself arrived with `Ready` and was applied before the
            // terminal was taken over, so this only prepends the greeting.
            let mut state = tui_state.borrow_mut();
            crate::tui::push_banner_and_greeting(&mut state);
        }
        let mut sink = TuiSink::new(tui_state.clone());

        // One shared typing timestamp: every handled key press (the
        // active-turn progress closure and the main idle loop) records it, and
        // every automatic reveal path consults it so typing echo is not queued
        // behind automatic reveal frames (TYPING_PAUSE).
        let typing_since: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));

        // One place that paints a frame, callable from the loop and from the
        // sink. It never blocks: a frame already in progress is skipped. The
        // FIRST failure is kept here and reported, so a dead terminal is a
        // diagnostic rather than a frozen UI.
        let draw_error: Rc<RefCell<Option<String>>> =
            Rc::new(RefCell::new(None));
        let draw_now = {
            let terminal = Rc::clone(&terminal);
            let tui_state = Rc::clone(&tui_state);
            let pane_cache = Rc::clone(&pane_cache);
            let draw_error = Rc::clone(&draw_error);
            move || {
                // S3c: every paint releases exactly ONE character of the text the
                // reader is owed (owner ruling: the text renders a character at a
                // time), so the reveal and the frame are the same event -- the
                // cadence at which frames are painted IS the character rate.
                tui_state.borrow_mut().reveal_char();
                if let Ok(mut terminal) = terminal.try_borrow_mut() {
                    // A frame already in progress is skipped, but a REAL failure
                    // (a dead terminal) is kept and reported once, instead of
                    // leaving a frozen UI with no diagnostic.
                    if let Err(error) = terminal.draw(|frame| {
                        // UI panels view (ADR 0039): an explicit mode
                        // with its own draw path. The transcript path
                        // below runs byte-identical when inactive.
                        if tui_state.borrow().panels_view {
                            crate::tui::draw_panels(&tui_state.borrow(), frame)
                        } else {
                            draw_with_pane(
                                &tui_state.borrow(),
                                pane_cache.borrow().as_ref(),
                                frame,
                            )
                        }
                    }) {
                        let mut slot = draw_error.borrow_mut();
                        if slot.is_none() {
                            *slot = Some(error.to_string());
                        }
                    }
                }
            }
        };
        // Each painted frame releases ONE character (the reveal and the frame
        // are the same event), so while the reader is owed text this throttle is
        // OPEN -- except for the short typing pause: a handled key suppresses
        // the automatic reveal frames so typing echo is not queued behind them.
        // After the pause the text tracks the model at whatever rate frames can
        // be painted, which is what "match the speed the model produces it"
        // means. Once nothing is owed the ordinary redraw interval applies
        // again. A key press still draws its echo frame immediately.
        let draw_throttled = {
            let draw_now = draw_now.clone();
            let tui_state = Rc::clone(&tui_state);
            let typing_since = Rc::clone(&typing_since);
            let last = Rc::new(Cell::new(None::<Instant>));
            move || {
                let now = Instant::now();
                let owed = tui_state.borrow().reveal_pending();
                if crate::tui::automatic_redraw_due(
                    last.get(),
                    typing_since.get(),
                    now,
                    owed,
                ) {
                    last.set(Some(now));
                    draw_now();
                }
            }
        };
        {
            let hook: Rc<dyn Fn()> = Rc::new(draw_throttled.clone());
            sink.set_redraw(hook);
        }

        // S3: the thinking sink. It buffers the streamed reasoning (bounded to
        // the tail), crosses the terminal sanitizer, and repaints.
        let mut reasoning_sink = {
            let tui_state = Rc::clone(&tui_state);
            let draw_now = draw_throttled.clone();
            // The reasoning channel is model output too, so it crosses the SAME
            // terminal sanitizer: a stateful one, because an escape can be split
            // across deltas. Without this, raw provider bytes would reach the
            // frame (AGENTS.md: the sanitizer is the single output boundary).
            let mut sanitizer = crate::sanitize::TerminalSanitizer::new();
            let mut last_epoch = 0u64;
            move |text: &str| {
                let epoch = tui_state.borrow().turn_epoch();
                if epoch != last_epoch {
                    let _ = sanitizer.flush();
                    last_epoch = epoch;
                }
                let safe = sanitizer.push(text);
                tui_state.borrow_mut().push_reasoning(&safe);
                draw_now();
            }
        };
        let progress_error: Rc<RefCell<Option<String>>> =
            Rc::new(RefCell::new(None));
        // S2 chunk 4b: what the TUI does with a keep-alive tick -- repaint,
        // keep what the user typed while the model works, and read the
        // interrupt key. Returns true when the user asked to cancel.
        let interrupt = Rc::new(std::cell::Cell::new(false));
        let mut progress = {
            let tui_state = Rc::clone(&tui_state);
            let interrupt = Rc::clone(&interrupt);
            let draw_now = draw_now.clone();
            let draw_throttled = draw_throttled.clone();
            let typing_since = Rc::clone(&typing_since);
            let progress_error = Rc::clone(&progress_error);
            move || -> bool {
                use crossterm::event::Event;
                let mut handled_key = false;
                loop {
                    match crossterm::event::poll(std::time::Duration::ZERO) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => {
                            let mut slot = progress_error.borrow_mut();
                            if slot.is_none() {
                                *slot = Some(error.to_string());
                            }
                            break;
                        }
                    }
                    match crossterm::event::read() {
                        Ok(Event::Key(key)) => {
                            if key.kind
                                != crossterm::event::KeyEventKind::Press
                            {
                                continue;
                            }
                            handled_key = true;
                            typing_since.set(Some(Instant::now()));
                            if crate::tui::apply_turn_key(
                                &mut tui_state.borrow_mut(),
                                key,
                            ) {
                                interrupt.set(true);
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            let mut slot = progress_error.borrow_mut();
                            if slot.is_none() {
                                *slot = Some(error.to_string());
                            }
                            break;
                        }
                    }
                }
                if handled_key {
                    draw_now();
                } else {
                    draw_throttled();
                }
                interrupt.replace(false)
            }
        };

        // Initial draw. The context pane is already cached: the worker pushed it
        // before the header (T3's gate — opted in AND built — is the WORKER's now,
        // and an opted-out session simply receives no pane, byte-identical to T2).
        draw_now();

        // Event loop: P1 zero-timeout drain + immediate draw, outer 50ms idle poll.
        // Keep a bounded FIFO so a burst of Enter presses cannot overwrite an
        // earlier accepted prompt. Each turn consumes one entry; excess entries
        // are rejected visibly rather than silently dropped.
        let mut pending_submits: VecDeque<String> = VecDeque::new();
        loop {
            let mut should_exit_outer = false;
            // Outer bounded idle poll — single wait for idle redraw; inner drain is
            // ZERO. The wait is the idle interval, EXCEPT while the reader is still
            // owed text: a frame releases one character, so painting on a timer
            // would both drain a leftover backlog slowly and cap the text below the
            // rate the model produces it. While a handled key is still inside the
            // typing pause the ordinary idle poll applies instead, so automatic
            // reveal frames do not compete with the echo frame the key asks for.
            let idle_poll = crate::tui::paint_interval_typing(
                tui_state.borrow().reveal_pending(),
                crate::tui::typing_pause_active(
                    typing_since.get(),
                    Instant::now(),
                ),
                crate::tui::TUI_IDLE_POLL,
            );
            let has_event = crossterm::event::poll(idle_poll)
                .map_err(InteractiveError::Io)?;
            if has_event {
                // Drain all already-queued events with ZERO timeout (never waits).
                loop {
                    let event = crossterm::event::read()
                        .map_err(InteractiveError::Io)?;
                    match event {
                        crossterm::event::Event::Key(key) => {
                            if key.kind
                                == crossterm::event::KeyEventKind::Press
                            {
                                typing_since.set(Some(Instant::now()));
                            }
                            if key.kind
                                != crossterm::event::KeyEventKind::Press
                            {
                                // Still check for more queued events via ZERO poll below.
                            } else if key.code
                                == crossterm::event::KeyCode::Char('c')
                                && key.modifiers.contains(
                                    crossterm::event::KeyModifiers::CONTROL,
                                )
                            {
                                should_exit_outer = true;
                                break;
                            } else if tui_state
                                .borrow()
                                .outside_path_pending
                                .is_some()
                            {
                                // A pending outside-file path owns the input
                                // line. It never becomes a chat prompt, a
                                // transcript line, or history entry. Esc and a
                                // blank line cancel.
                                let path_id = tui_state
                                    .borrow()
                                    .outside_path_pending
                                    .as_ref()
                                    .expect("checked above")
                                    .exchange_id;
                                let mut state = tui_state.borrow_mut();
                                let mut decided = false;
                                let path = match key.code {
                                    crossterm::event::KeyCode::Esc => {
                                        state.cancel_outside_path();
                                        decided = true;
                                        None
                                    }
                                    crossterm::event::KeyCode::Enter => {
                                        decided = true;
                                        take_outside_path_input(&mut state)
                                    }
                                    _ => {
                                        handle_outside_path_edit_key(
                                            &mut state, key,
                                        );
                                        None
                                    }
                                };
                                drop(state);
                                if decided {
                                    let delivered = worker
                                        .source()
                                        .approval_exchange()
                                        .deliver_path(path_id, path);
                                    if delivered {
                                        resume_suspended_turn(
                                            worker.source(),
                                            &mut sink,
                                            &tui_state,
                                            &pane_cache,
                                            &mut progress,
                                            &mut reasoning_sink,
                                        )?;
                                    } else {
                                        let _ = sink.write_all(
                                            sanitize_for_display(
                                                "outside-file delivery failed (details hidden)\n",
                                            )
                                            .as_bytes(),
                                        );
                                    }
                                }
                            } else if tui_state
                                .borrow()
                                .pending_approval
                                .as_ref()
                                .and_then(|approval| approval.modal())
                                .is_some()
                            {
                                let removing_provider = tui_state
                                    .borrow()
                                    .pending_approval
                                    .as_ref()
                                    .is_some_and(|approval| {
                                        approval.is_removal_confirm()
                                    });
                                let outcome =
                                    handle_pending_approval_key_outcome(
                                        &tui_state,
                                        key,
                                        &workspace_root,
                                        &config_path,
                                        &mut sink,
                                    );
                                if outcome.is_some() {
                                    let composed = transient_status(
                                        &tui_state.borrow(),
                                        "",
                                    );
                                    tui_state.borrow_mut().status = composed;
                                }
                                if removing_provider
                                    && outcome.is_some_and(|outcome| {
                                        outcome.decision
                                            == crate::tui::ApprovalDecision::Approve
                                            && outcome.removal_committed
                                            && !worker
                                                .source()
                                                .send(WorkerCommand::Reload)
                                    })
                                {
                                    let _ = sink.write_all(
                                        b"reload request failed (details hidden)\n",
                                    );
                                }
                                // A tool-approval verdict goes straight
                                // into the exchange (never a command: the
                                // worker is blocked in the hook and serves
                                // no queue). Provider removal carries no
                                // exchange id and never reaches here.
                                if let Some(outcome) = outcome {
                                    deliver_tool_approval_verdict(
                                        &tui_state,
                                        worker.source().approval_exchange(),
                                        &mut sink,
                                        outcome.decision,
                                    );
                                }
                            } else {
                                let viewport = terminal
                                    .borrow()
                                    .size()
                                    .map_err(|e| {
                                        InteractiveError::Io(io::Error::other(
                                            e.to_string(),
                                        ))
                                    })?
                                    .height
                                    .saturating_sub(3);
                                let submitted = crate::tui::handle_key(
                                    &mut tui_state.borrow_mut(),
                                    key,
                                    viewport,
                                );
                                if submitted {
                                    // S1: the state change is the tested helper;
                                    // the pre-dispatch frame below is what makes
                                    // it visible before the turn runs.
                                    let pending =
                                        crate::tui::accept_submitted_input(
                                            &mut tui_state.borrow_mut(),
                                        );
                                    // The bottom bar no longer says ready or
                                    // working: the indicator above the input owns
                                    // that state.
                                    let base = "";
                                    // One submit per drain: dispatch once, keep
                                    // the last line when several arrive together.
                                    if let Some(prompt) = pending {
                                        if pending_submits.len() >= 8 {
                                            let _ = sink.write_all(
                                            sanitize_for_display(
                                                "input queue full; prompt was not accepted\n",
                                            )
                                            .as_bytes(),
                                        );
                                        } else {
                                            pending_submits.push_back(prompt);
                                        }
                                    } else {
                                        tui_state.borrow_mut().end_turn();
                                    }
                                    let composed = transient_status(
                                        &tui_state.borrow(),
                                        base,
                                    );
                                    tui_state.borrow_mut().status = composed;
                                }
                                refresh_panels_if_requested(
                                    worker.source(),
                                    &mut sink,
                                    &tui_state,
                                    &pane_cache,
                                    &mut progress,
                                    &mut reasoning_sink,
                                );
                            }
                        }
                        crossterm::event::Event::Mouse(mouse) => {
                            let viewport = terminal
                                .borrow()
                                .size()
                                .map_err(|e| {
                                    InteractiveError::Io(io::Error::other(
                                        e.to_string(),
                                    ))
                                })?
                                .height
                                .saturating_sub(3);
                            if handle_tui_mouse(&tui_state, mouse, viewport) {
                                // Changed: the loop-bottom draw is the redraw.
                            }
                        }
                        crossterm::event::Event::Resize(_, _) => {}
                        crossterm::event::Event::Paste(text)
                            if tui_state
                                .borrow()
                                .outside_path_pending
                                .is_some() =>
                        {
                            // Pasted path text belongs only to the pending
                            // outside-file request.
                            let mut state = tui_state.borrow_mut();
                            append_outside_path_text(&mut state, &text);
                        }
                        _ => {}
                    }
                    if should_exit_outer {
                        break;
                    }
                    // Only already-queued events; NEVER waits — immediate draw after drain.
                    if !crossterm::event::poll(crate::tui::TUI_DRAIN_POLL)
                        .map_err(InteractiveError::Io)?
                    {
                        break;
                    }
                }
            }
            if should_exit_outer {
                break;
            }
            // Status strip restaging runs on every outer pass while
            // the loop is idle (ADR 0039 amendment 2026-10-20); the
            // due check makes it a cheap compare across ~50 ms polls.
            // A turn suspended on a path or approval owns no idle request.
            if !awaiting_user_input(&tui_state) {
                stage_status_tick_if_due(
                    worker.source(),
                    &mut sink,
                    &tui_state,
                    &pane_cache,
                    &mut progress,
                    &mut reasoning_sink,
                );
            }
            // Part B: a delivered tool-approval verdict resumes the
            // suspended turn. The modal is closed (verdict above) but
            // the exchange id is still armed; the resume helper clears
            // it, re-enters the still-running turn, and ends it on
            // completion. A Ctrl+C exit above skips this (the worker
            // shutdown unblocks the hook through the stop flag).
            if tui_state
                .borrow()
                .pending_approval
                .as_ref()
                .and_then(|approval| approval.suspended_exchange_id())
                .is_some()
                && tui_state
                    .borrow()
                    .pending_approval
                    .as_ref()
                    .and_then(|approval| approval.modal())
                    .is_none()
            {
                resume_suspended_turn(
                    worker.source(),
                    &mut sink,
                    &tui_state,
                    &pane_cache,
                    &mut progress,
                    &mut reasoning_sink,
                )?;
            }
            // C1/C2: handle completed add-flow form (atomically write profile).
            let completed_opt = {
                let mut guard = tui_state.borrow_mut();
                if let Some(form) = guard.provider_add_form.as_mut() {
                    form.completed.take()
                } else {
                    None
                }
            };
            if let Some(data) = completed_opt {
                let write_result = match observe_config_for_write(&config_path) {
                Some(observed) => write_provider_config_at(
                    &config_path,
                    &observed,
                    &data.provider,
                    &data.model,
                    data.credential_env.as_deref(),
                    data.endpoint.as_deref(),
                    Some(data.protocol.as_str()),
                    data.model_display_name.as_deref(),
                )
                .map_err(|error| error.message),
                None => Err(
                    "configuration snapshot is unavailable; reload before retrying"
                        .to_owned(),
                ),
            };
                match write_result {
                    Ok(()) => {
                        let _ = sink.write_all(
                        sanitize_for_display(
                            "provider saved to ~/.siralos/config.json - restart the session to apply\n",
                        )
                        .as_bytes(),
                    );
                        tui_state.borrow_mut().provider_add_form = None;
                    }
                    Err(err) => {
                        let msg = format!("provider config failed: {err}\n");
                        let _ = sink
                            .write_all(sanitize_for_display(&msg).as_bytes());
                        tui_state.borrow_mut().provider_add_form = None;
                    }
                }
                let composed = transient_status(&tui_state.borrow(), "");
                tui_state.borrow_mut().status = composed;
            }
            // UI spec form drain (ADR 0039 P4): a completed add/edit
            // form writes `.siralos/ui.toml` under a fresh
            // observation. File-local mutation under a one-shot
            // token: no session state involved, so no worker round
            // trip (unlike profile writes, there is no live state
            // to apply).
            let ui_completed = {
                let mut guard = tui_state.borrow_mut();
                if let Some(form) = guard.ui_spec_form.as_mut() {
                    form.completed
                        .take()
                        .map(|data| (form.editing.clone(), data))
                } else {
                    None
                }
            };
            if let Some((editing, data)) = ui_completed {
                let outcome =
                    drain_ui_spec_form(&workspace_root, editing, &data);
                let _ =
                    sink.write_all(sanitize_for_display(&outcome).as_bytes());
                tui_state.borrow_mut().ui_spec_form = None;
                let composed = transient_status(&tui_state.borrow(), "");
                tui_state.borrow_mut().status = composed;
            }
            // S2: model fetch integration — after ApiKey advance, fetch once (blocking, freeze documented).
            let needs_fetch = {
                let guard = tui_state.borrow();
                guard
                    .provider_add_form
                    .as_ref()
                    .is_some_and(|f| f.fetching_models)
            };
            if needs_fetch {
                // Show fetching status while blocking. The add-flow's fetch is
                // FRONTEND-side on purpose: it uses the values the user is typing
                // into the form, not the session's credential (decision 168 R2 is
                // about the composed credential, which stays in the worker).
                {
                    let fetching = transient_status(
                        &tui_state.borrow(),
                        "fetching models...",
                    );
                    tui_state.borrow_mut().status = fetching;
                }
                // Gather the form's provider, protocol, endpoint, and
                // credential. The adapter routes named providers through their
                // fixed effective route; only generic uses this endpoint.
                let (provider_opt, url_opt, protocol_opt, cred_opt) = {
                    let guard = tui_state.borrow();
                    if let Some(form) = guard.provider_add_form.as_ref() {
                        (
                            form.provider.clone(),
                            form.endpoint.clone(),
                            form.protocol.clone(),
                            form.credential_env.clone(),
                        )
                    } else {
                        (None, None, None, None)
                    }
                };
                let named_provider =
                    provider_opt.as_deref().is_some_and(|provider| {
                        matches!(
                            provider.to_ascii_lowercase().as_str(),
                            "openai" | "anthropic"
                        )
                    });
                let protocol =
                    if provider_opt.as_deref().is_some_and(|provider| {
                        provider.eq_ignore_ascii_case("openai")
                    }) {
                        siralos_core::composition::Protocol::OpenAiCompletions
                    } else if provider_opt.as_deref().is_some_and(|provider| {
                        provider.eq_ignore_ascii_case("anthropic")
                    }) {
                        siralos_core::composition::Protocol::AnthropicMessages
                    } else {
                        protocol_opt
                            .as_deref()
                            .and_then(
                                siralos_core::composition::Protocol::parse,
                            )
                            .unwrap_or_default()
                    };
                let url_opt = if named_provider { None } else { url_opt };
                // Do not transmit a pasted credential during the pre-approval add
                // flow. The profile is not written/digest-approved yet, so an
                // endpoint probe has no consent binding; credentialed users enter
                // the model id or fetch it after `/reload` from the worker-owned
                // session. Public endpoints may still be probed without auth.
                let credential = None;
                let fetch_result = if cred_opt.is_some() {
                    Err("credentialed model listing requires an approved provider route; enter the model manually".to_owned())
                } else {
                    siralos_adapters::provider::HostProvider::fetch_models_for_provider(
                    provider_opt.as_deref(),
                    url_opt.as_deref(),
                    credential,
                    protocol,
                )
                };
                {
                    let mut guard = tui_state.borrow_mut();
                    if let Some(form) = guard.provider_add_form.as_mut() {
                        form.apply_fetch_result(fetch_result);
                    }
                }
                // Restore ready status after the fetch.
                {
                    let ready = transient_status(&tui_state.borrow(), "ready");
                    tui_state.borrow_mut().status = ready;
                }
            }
            // S1 (owner QoL 2026-09-12): paint BEFORE the turn runs. The turn is
            // synchronous, so without this frame the input box still shows the
            // submitted text and `working` is never seen until the response
            // arrives -- the "press Enter" and "looks frozen" reports.
            if !pending_submits.is_empty() {
                draw_now();
            }
            if !pending_submits.is_empty()
                && tui_state.borrow().reveal_pending()
            {
                // Do not start the next turn while the previous turn still owns
                // unrevealed stream/reasoning bytes. This keeps the per-turn
                // buffer boundary and thinking anchor truthful.
                continue;
            }
            let next_input =
                take_queued_prompt(&tui_state, &mut pending_submits);
            if let Some(input_line) = next_input {
                // I3 & I6/I7: parse once, handle unknown honesty before dispatch
                // through the single shared helper (decision 114 Q3 — both loops
                // call one definition).
                let trimmed = input_line.trim().to_owned();
                let command = parse_slash_command(&trimmed);
                if let SlashCommand::Permissions = command {
                    // Local between-turn command: it owns the terminal and the
                    // worker replacement, so it never enters the prompt path.
                    reopen_session_permissions(
                        &terminal,
                        &mut worker,
                        &mut scope,
                        options.config_path,
                        approval_audit_root.clone(),
                        &workspace_root,
                        &tui_state,
                        &pane_cache,
                        &mut sink,
                        &mut pending_submits,
                        &mut progress,
                        &mut reasoning_sink,
                    )?;
                    draw_now();
                    continue;
                }
                if let SlashCommand::SelfRebuild = command {
                    // TUI-only between-turn command: it owns the terminal and
                    // the process handoff, so it never enters the prompt path.
                    // The idle guard is evaluated BEFORE `begin_turn` would
                    // make this command itself look like an active turn.
                    if let Some(refusal) = self_rebuild::idle_refusal(
                        &tui_state.borrow(),
                        scope.is_some(),
                    ) {
                        let rendered =
                            sanitize_for_display(&format!("{refusal}\n"));
                        let _ = sink.write_all(rendered.as_bytes());
                        continue;
                    }
                    let Ok(installation) = std::env::current_exe() else {
                        let rendered = sanitize_for_display(
                            "self-rebuild unavailable: the running Siralos executable could not be resolved; this session stays open\n",
                        );
                        let _ = sink.write_all(rendered.as_bytes());
                        continue;
                    };
                    let args: Vec<std::ffi::OsString> =
                        std::env::args_os().skip(1).collect();
                    let input = RebuildInput {
                        workspace_root: workspace_root.clone(),
                        repository: crate::recovery::find_repository_root(
                            &workspace_root,
                        ),
                        state_dir: siralos_adapters::paths::state_dir().ok(),
                        installation,
                    };
                    let mut backend = self_rebuild::HostBackend;
                    let plan = self_rebuild::attempt(
                        &input,
                        &args,
                        &mut backend,
                        &mut |phase| {
                            let line = match phase {
                                self_rebuild::Phase::Building => {
                                    "self-rebuild: building the new Siralos..."
                                }
                                self_rebuild::Phase::Activating => {
                                    "self-rebuild: activating the new Siralos..."
                                }
                            };
                            {
                                let mut state = tui_state.borrow_mut();
                                state.status = line.to_owned();
                                state.push_line(line.to_owned());
                            }
                            draw_now();
                        },
                    );
                    relaunch = Some(plan);
                    break;
                }
                tui_state.borrow_mut().begin_turn(std::time::Instant::now());
                let mut command_exit = false;
                let is_unknown = is_unknown_slash_command(&trimmed);
                if is_unknown {
                    let catalog_names = slash_command_catalog()
                        .iter()
                        .map(|(n, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let msg = format!(
                        "unknown command - available: {catalog_names}\n"
                    );
                    let sanitized = sanitize_for_display(&msg);
                    let _ = sink.write_all(sanitized.as_bytes());
                } else if let SlashCommand::Provider = command {
                    // C1: /provider with no configured provider OR the "add" entry opens the sequential add-flow form.
                    // The values come from the cached `Ready` snapshot (R3).
                    let (provider, model, endpoint) = {
                        let state = tui_state.borrow();
                        (
                            state.provider.clone(),
                            state.model.clone(),
                            state.endpoint.clone(),
                        )
                    };
                    let entries = crate::tui::provider_entries_from_session(
                        provider.as_deref(),
                        model.as_deref(),
                        endpoint.as_deref(),
                    );
                    let observed = observe_config_for_write(&config_path);
                    let mut state = tui_state.borrow_mut();
                    state.pending_approval = Some(
                        crate::tui::PendingApproval::ProviderRemovalArmed {
                            token: observed,
                        },
                    );
                    if entries.is_empty() {
                        crate::tui::open_provider_add_form(&mut state);
                    } else {
                        crate::tui::open_provider_picker(&mut state, entries);
                    }
                } else if let SlashCommand::ProviderRemove = command {
                    // Removal entry point (TUI): absent profile is the truthful
                    // no-op; otherwise arm the y/N confirmation modal (the
                    // decision resolves through the single outcome in the
                    // modal branch below).
                    let (provider, model, endpoint) = {
                        let state = tui_state.borrow();
                        (
                            state.provider.clone(),
                            state.model.clone(),
                            state.endpoint.clone(),
                        )
                    };
                    let entries = crate::tui::provider_entries_from_session(
                        provider.as_deref(),
                        model.as_deref(),
                        endpoint.as_deref(),
                    );
                    if entries.is_empty() {
                        let msg = sanitize_for_display(
                            "no provider configured - nothing to remove\n",
                        );
                        let _ = sink.write_all(msg.as_bytes());
                    } else if let Some(observed) =
                        observe_config_for_write(&config_path)
                    {
                        let mut state = tui_state.borrow_mut();
                        state.pending_approval = Some(
                            crate::tui::PendingApproval::ProviderRemovalArmed {
                                token: Some(observed),
                            },
                        );
                        crate::tui::open_provider_remove_confirm(&mut state);
                    } else {
                        let _ = sink.write_all(
                            sanitize_for_display(
                                "provider removal failed (details hidden)\n",
                            )
                            .as_bytes(),
                        );
                    }
                } else if let SlashCommand::Mouse = command {
                    // `/mouse` in-loop interception (beside `ProviderRemove`
                    // above): flip the live `TuiState` and re-pair the terminal
                    // escape in the same arm so state and terminal stay in
                    // lockstep; the sink-only `dispatch_tui_command` arm below
                    // stays unreachable. A failed escape rolls the flip back.
                    let before = tui_state.borrow().mouse_capture;
                    let message = crate::tui::toggle_mouse_capture(
                        &mut tui_state.borrow_mut(),
                    );
                    let enabled = tui_state.borrow().mouse_capture;
                    if let Err(err) = _guard.set_mouse_capture(enabled) {
                        tui_state.borrow_mut().mouse_capture = before;
                        let msg = sanitize_for_display(&format!(
                            "mouse capture unchanged - terminal escape failed: {err}\n"
                        ));
                        let _ = sink.write_all(msg.as_bytes());
                    } else {
                        let msg =
                            sanitize_for_display(&format!("{message}\n"));
                        let _ = sink.write_all(msg.as_bytes());
                    }
                } else if let SlashCommand::Model(None) = command {
                    open_model_picker_via_worker(
                        &mut sink,
                        &tui_state,
                        worker.source(),
                        &pane_cache,
                        &mut progress,
                        &mut reasoning_sink,
                    )?;
                } else {
                    let should_exit = dispatch_tui_command(
                        &command,
                        &workspace_root,
                        &config_path,
                        scope.is_some(),
                        &tui_state,
                        &mut sink,
                        worker.source(),
                        &pane_cache,
                        &mut progress,
                        &mut reasoning_sink,
                    )?;
                    // The turn is over: the indicator above the input stops, and
                    // the thinking block stays where this turn anchored it.
                    // A tool approval or trusted path request is not over (the
                    // resume block ends it): ending it here would stop the
                    // `working` clock and disarm the thinking anchor mid-turn.
                    command_exit = should_exit;
                }
                // Only a settled turn ends here; trusted input or an approval
                // keeps the working clock and thinking anchor armed.
                finish_turn_if_settled(&tui_state);
                if command_exit {
                    break;
                }
                // Model-switch picker selection: the picker's Enter arms
                // `pending_model_switch`; resolve it through the same
                // switch-and-persist as the explicit-argument form. The header and
                // the displayed model follow from the worker's `Ready` -- the
                // frontend no longer guesses them (decision 168 R3).
                let pending_model =
                    tui_state.borrow_mut().pending_model_switch.take();
                if let Some(selected) = pending_model {
                    switch_model_via_worker(
                        &config_path,
                        &mut sink,
                        &tui_state,
                        worker.source(),
                        &pane_cache,
                        &mut progress,
                        &mut reasoning_sink,
                        &selected,
                    )?;
                }
            }
            // C3: every frame drains the channel first. Anything the worker has
            // already produced -- a pane snapshot, a header the composition moved
            // under, an event nobody is waiting for -- is applied on THIS frame,
            // without waiting for it.
            drain_pending_worker(
                worker.source(),
                &mut sink,
                &tui_state,
                &pane_cache,
            )?;
            if let Some(message) = progress_error.borrow_mut().take() {
                return Err(InteractiveError::Io(io::Error::other(format!(
                    "terminal input failed: {message}"
                ))));
            }
            // A draw failure is reported ONCE (a dead terminal must not spin in
            // silence) and then cleared.
            if let Some(message) = draw_error.borrow_mut().take() {
                return Err(InteractiveError::Io(io::Error::other(format!(
                    "terminal draw failed: {message}"
                ))));
            }
            // One draw at loop bottom — every drained batch or idle tick (P1:
            // immediate after drain). The pane is whatever the worker last pushed
            // (decision 167 D1), so there is nothing to rebuild here.
            draw_now();
        }

        // C2 step 4: stop the worker and WAIT after EVERY fallible UI operation
        // has returned. The recordings' single flush happens inside that join,
        // while `_guard` is still alive and the terminal is still in the alternate
        // screen. Combine a primary UI error with a typed worker failure rather
        // than losing either cause.
        if relaunch.is_some() {
            // Save the settled conversation thread with the live provider
            // route before the session closes. The worker answers path-free
            // notices and a TurnFinished, exactly like a settled turn; then
            // `shutdown_result` below joins the worker, dropping its session
            // and releasing the thread claim.
            let flushed = ask_worker_effects(
                worker.source(),
                &mut sink,
                &tui_state,
                &pane_cache,
                &mut progress,
                &mut reasoning_sink,
                WorkerCommand::FlushThread,
                Until::Answer,
            );
            match flushed {
                Ok(effects) => match effects.answer {
                    Some(WorkerEvent::Report(text)) => {
                        if let Some(plan) = relaunch.as_mut() {
                            plan.push_notice(&text);
                        }
                    }
                    Some(WorkerEvent::Failed(message)) => {
                        if let Some(plan) = relaunch.as_mut() {
                            plan.push_warning(&format!(
                                "the conversation thread could not be flushed: {message}"
                            ));
                        }
                    }
                    _ => {}
                },
                Err(error) => {
                    if let Some(plan) = relaunch.as_mut() {
                        plan.push_warning(&format!(
                            "the conversation thread could not be flushed: {error}"
                        ));
                    }
                }
            }
        }
        Ok(())
    })();
    let shutdown_result = worker.shutdown_result();
    // On a relaunch the terminal is restored HERE, before the caller prints
    // the outcome message and opens the replacement. A teardown failure is
    // reported as a warning line inside that same message rather than
    // swallowing it or abandoning the already-decided handoff.
    let mut restore_error: Option<io::Error> = None;
    if relaunch.is_some()
        && let Err(error) = _guard.restore()
    {
        restore_error = Some(error);
    }
    if let Some(mut plan) = relaunch.take() {
        if let Err(error) = run_result {
            plan.push_warning(&format!(
                "the old session did not close cleanly: {error}"
            ));
        }
        if let Err(reason) = shutdown_result {
            plan.push_warning(&format!(
                "the old session worker did not stop cleanly: {reason}"
            ));
        }
        if let Some(error) = restore_error {
            plan.push_warning(&format!(
                "the terminal could not be fully restored: {error}"
            ));
        }
        return Ok(TuiRunOutcome::Relaunch(plan));
    }
    match (run_result, shutdown_result) {
        (Ok(()), Ok(())) => Ok(TuiRunOutcome::Closed),
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), Err(reason)) => Err(InteractiveError::Worker(reason)),
        (Err(primary), Err(reason)) => Err(InteractiveError::Worker(format!(
            "{primary}; worker shutdown failed: {reason}"
        ))),
    }
}
