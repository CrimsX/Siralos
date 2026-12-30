//! The TUI event loop: the TUI slash-command dispatch and the
//! terminal-loop runner that drives the shared worker session.

use super::provider_setup::{ProviderSetup, SetupOutcome};
use super::{
    InteractiveError, InteractiveOptions, Path, Rc, RefCell, SlashCommand,
    TuiState, Until, WorkerCommand, WorkerEvent, WorkerGuard, WorkerSource,
    Write, ask_worker, ask_worker_effects, await_worker_ready,
    drain_pending_worker, handle_pending_approval_key_outcome, io,
    is_unknown_slash_command_for, observe_config_for_write,
    parse_input_command, relay_suspended_turn, remove_provider_config,
    render_answer, render_cost_segment, render_model_line,
    render_provider_line_display, resolve_workspace_root,
    safe_alias_for_display, sanitize_for_display, slash_command_catalog_for,
    slash_command_help_for, spawn_tui_worker, transient_status,
    write_provider_config_at,
};
use std::collections::VecDeque;

/// Whether the running turn is suspended on approval.
/// Status requests and queued chat prompts wait until it settles.
fn awaiting_user_input(state: &Rc<RefCell<TuiState>>) -> bool {
    awaiting_user_input_state(&state.borrow())
}

pub(super) fn awaiting_user_input_state(state: &TuiState) -> bool {
    state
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

/// Take one queued chat prompt only when no approval owns the turn. The
/// queue is left untouched while the worker is suspended.
pub(super) fn take_queued_prompt(
    state: &Rc<RefCell<TuiState>>,
    queued: &mut std::collections::VecDeque<String>,
) -> Option<String> {
    let state = state.borrow();
    // An `/init` review owns the next decision; previously queued prompts
    // wait until the user writes or discards the draft.
    if awaiting_user_input_state(&state) || state.init_confirmation.is_some() {
        None
    } else {
        queued.pop_front()
    }
}

/// Drop queued submissions that belong to the conversation being replaced.
/// Returns the count; contents are never surfaced.
#[cfg(test)]
pub(super) fn cancel_queued_submissions(
    queued: &mut VecDeque<String>,
) -> usize {
    let count = queued.len();
    queued.clear();
    count
}

/// Dispatch one parsed [`SlashCommand`] to the TUI sink — the second thin
/// per-frontend writer over the shared parse + render helpers, and since C2
/// step 3 the frontend half of the worker boundary.
///
/// The session is NOT here any more (decision 167). An arm that needs it sends
/// a [`WorkerCommand`] and relays the answer; an arm that only renders reads
/// the cached `Ready` snapshot. The capability state the old signature carried
/// — tool definitions, approval state, plugin state, and context control
/// — went with it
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
                    undo_id: plan.id.clone(),
                });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_tui_command(
    command: &SlashCommand<'_>,
    workspace_root: &Path,
    config_path: &Path,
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
        SlashCommand::Help => {
            let skills = state.borrow().skills.clone();
            let rendered =
                sanitize_for_display(&slash_command_help_for(&skills));
            let _ = sink.write_all(rendered.as_bytes());
        }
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
        SlashCommand::Compact => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::Compact,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::Init => {
            let effects = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::InitDraft,
                Until::Answer,
            )?;
            match effects.answer {
                Some(WorkerEvent::InitDraft {
                    preview_id,
                    content,
                    replaces_existing,
                }) => {
                    let mut text = super::agents_init::preview_document(
                        &content,
                        replaces_existing,
                    );
                    text.push('\n');
                    text.push_str(super::agents_init::TUI_INIT_REVIEW_HINT);
                    // The TuiSink goes through the shared terminal sanitizer,
                    // bounds each stored line, and makes the complete bounded
                    // draft scrollable in the transcript. Keep the exact
                    // displayed text so review scrolling can measure wrapped
                    // rows without rescanning the whole transcript.
                    let displayed = sanitize_for_display(&text);
                    sink.write_all(displayed.as_bytes())
                        .map_err(InteractiveError::Io)?;
                    let mut view = state.borrow_mut();
                    view.input.clear();
                    view.palette = None;
                    view.palette_selected = None;
                    view.scroll_offset = 0;
                    view.init_preview_text = displayed;
                    view.init_confirmation = Some(preview_id);
                }
                other => render_answer(other, sink)?,
            }
        }
        SlashCommand::Sessions => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::SessionsReport,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::ResumeUsage => {
            let rendered = sanitize_for_display("usage: /resume <id>\n");
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::Resume(id) => {
            let effects = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::ResumeConversation((*id).to_owned()),
                Until::Answer,
            )?;
            match effects.answer {
                Some(WorkerEvent::Report(text)) => {
                    state.borrow_mut().begin_fresh_conversation();
                    let rendered = sanitize_for_display(&text);
                    sink.write_all(rendered.as_bytes())
                        .map_err(InteractiveError::Io)?;
                }
                other => render_answer(other, sink)?,
            }
        }
        SlashCommand::RewindUsage => {
            let rendered = sanitize_for_display("usage: /rewind <turns>\n");
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::Rewind(turns) => {
            let effects = ask_worker_effects(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::RewindConversation(*turns),
                Until::Answer,
            )?;
            match effects.answer {
                Some(WorkerEvent::Report(text)) => {
                    state.borrow_mut().begin_fresh_conversation();
                    let rendered = sanitize_for_display(&text);
                    sink.write_all(rendered.as_bytes())
                        .map_err(InteractiveError::Io)?;
                }
                other => render_answer(other, sink)?,
            }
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
        SlashCommand::Plugins => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::PluginsReport,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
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
        SlashCommand::Clear => {
            let modal = crate::tui::ApprovalModal::new(vec![
                "Clear the current saved conversation?".to_owned(),
                "The saved thread and active pointer will be removed."
                    .to_owned(),
            ]);
            state.borrow_mut().pending_approval =
                Some(crate::tui::PendingApproval::ClearThread { modal });
        }
        SlashCommand::Exit => return Ok(true),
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
        SlashCommand::Undo => {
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
        SlashCommand::PermissionsShow => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::PermissionsReport,
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::PermissionsDefault => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::SetPermissionMode(
                    siralos_core::tool::PermissionMode::Default,
                ),
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::PermissionsFullAccess => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::SetPermissionMode(
                    siralos_core::tool::PermissionMode::FullAccess,
                ),
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::PermissionsRead(path) => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::AllowWhitelist {
                    write: false,
                    path: (*path).to_owned(),
                },
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::PermissionsWrite(path) => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::AllowWhitelist {
                    write: true,
                    path: (*path).to_owned(),
                },
                Until::Answer,
            )?;
            render_answer(answer, sink)?;
        }
        SlashCommand::PermissionsResetWhitelist => {
            let answer = ask_worker(
                worker,
                sink,
                state,
                pane,
                progress,
                reasoning,
                WorkerCommand::ResetWhitelist,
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
        SlashCommand::ProviderSetup => {
            let rendered = sanitize_for_display(
                "provider setup requires the interactive TUI input loop\n",
            );
            let _ = sink.write_all(rendered.as_bytes());
        }
        SlashCommand::ProviderClear => {
            match remove_provider_config(config_path) {
                Ok(()) => {
                    let effects = ask_worker_effects(
                        worker,
                        sink,
                        state,
                        pane,
                        progress,
                        reasoning,
                        WorkerCommand::Reload,
                        Until::Applied,
                    )?;
                    render_answer(effects.answer, sink)?;
                }
                Err(message) => {
                    let rendered = sanitize_for_display(&format!(
                        "provider config failed: {message}\n"
                    ));
                    let _ = sink.write_all(rendered.as_bytes());
                }
            }
        }
        SlashCommand::Model(argument) => match argument {
            None => {
                let model = state.borrow().model.clone();
                let rendered = sanitize_for_display(&render_model_line(
                    model.as_deref(),
                    None,
                ));
                let _ = sink.write_all(rendered.as_bytes());
            }
            Some(id) => {
                if !state.borrow().live_model_switchable {
                    let rendered = sanitize_for_display(
                        "model switch unavailable for this provider mode; restart required\n",
                    );
                    let _ = sink.write_all(rendered.as_bytes());
                } else {
                    let answer = ask_worker(
                        worker,
                        sink,
                        state,
                        pane,
                        progress,
                        reasoning,
                        WorkerCommand::SetModel((*id).to_owned()),
                        Until::Status,
                    )?;
                    match answer {
                        Some(WorkerEvent::Failed(_)) => {
                            render_answer(answer, sink)?;
                        }
                        _ => {
                            let model = state.borrow().model.clone();
                            let rendered = sanitize_for_display(
                                &render_model_line(model.as_deref(), None),
                            );
                            let _ = sink.write_all(rendered.as_bytes());
                        }
                    }
                }
            }
        },
        SlashCommand::Models => {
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
                        let _ = sink
                            .write_all(sanitize_for_display(line).as_bytes());
                    } else {
                        for id in models {
                            let line =
                                format!("{}\n", safe_alias_for_display(&id));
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
        SlashCommand::SkillUsage(name) => {
            let rendered =
                sanitize_for_display(&format!("usage: /{name} <task>\n"));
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
    feedback: Option<&str>,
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
            match feedback.map(str::trim).filter(|note| !note.is_empty()) {
                Some(note) => {
                    siralos_core::tool::ApprovalVerdict::DenyWithFeedback(
                        note.to_owned(),
                    )
                }
                None => siralos_core::tool::ApprovalVerdict::Deny,
            }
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

/// What one TUI run leaves for its caller after the terminal is restored.
#[derive(Debug)]
pub enum TuiRunOutcome {
    /// The session ended normally (`/exit`, Ctrl+C, end of input).
    Closed,
}

/// Run the TUI shell session (the interactive frontend when stdout is a TTY).
///
/// T1 composition: this function reuses the SAME seams the stdio loop calls
/// (`ensure_entity`, the command dispatch, `drain_events` with a [`crate::tui::TuiSink`],
/// the sanitizer, the input-queue/command-catalog vocabulary). Because
/// the test-only blocking session loop blocks on `BufRead::read_line`, it would starve the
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
    run_interactive_tui_inner(options, approval_audit_root)
}

fn run_interactive_tui_inner(
    options: InteractiveOptions<'_>,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<TuiRunOutcome, InteractiveError> {
    use std::cell::RefCell;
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
    let startup = crate::SessionStartup {
        approval_mode: options.approval_mode,
        permission_mode: options.permission_mode,
        read_whitelist: options.read_whitelist.to_vec(),
        write_whitelist: options.write_whitelist.to_vec(),
        enabled_local_plugins: options.enabled_local_plugins.to_vec(),
    };
    let worker = await_worker_ready(
        WorkerSource::new(spawn_tui_worker(
            &workspace_root,
            options.config_path,
            approval_audit_root.clone(),
            startup,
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

        // ONE shared coalescing clock for every automatic frame: the sink
        // hook, the reasoning hook and the loop ticks all ask this throttle.
        // The first request after a quiet period draws at once (leading);
        // bursts inside REDRAW_INTERVAL collapse, and the next request at or
        // after the window draws the latest state (trailing).
        let redraw_throttle =
            Rc::new(RefCell::new(crate::tui::RedrawThrottle::new()));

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
            let redraw_throttle = Rc::clone(&redraw_throttle);
            move || {
                // A direct frame (the initial paint, a handled key's echo, an
                // explicit command redraw) resets the automatic clock so the
                // next automatic frame still waits out REDRAW_INTERVAL.
                redraw_throttle.borrow_mut().mark_drawn(Instant::now());
                if let Ok(mut terminal) = terminal.try_borrow_mut() {
                    // A frame already in progress is skipped, but a REAL failure
                    // (a dead terminal) is kept and reported once, instead of
                    // leaving a frozen UI with no diagnostic.
                    if let Err(error) = terminal.draw(|frame| {
                        draw_with_pane(
                            &tui_state.borrow(),
                            pane_cache.borrow().as_ref(),
                            frame,
                        )
                    }) {
                        let mut slot = draw_error.borrow_mut();
                        if slot.is_none() {
                            *slot = Some(error.to_string());
                        }
                    }
                }
            }
        };
        // The ONE automatic repaint path: streamed text is already in the
        // transcript, so this only coalesces how often the frame is painted.
        // A handled key does not come through here: it echoes at once via
        // `draw_now` after the input queue has been drained.
        let draw_throttled = {
            let draw_now = draw_now.clone();
            let redraw_throttle = Rc::clone(&redraw_throttle);
            move || {
                let due = redraw_throttle.borrow_mut().request(Instant::now());
                if due {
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
                    // One echo frame after the whole pending input drain.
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
        let mut provider_setup: Option<ProviderSetup> = None;
        loop {
            let mut should_exit_outer = false;
            let mut handled_key = false;
            // Outer bounded idle poll — always the same 50 ms wait. Streamed
            // text is already applied; the shared throttle, not a shorter
            // poll, coalesces the automatic frame and never busy-loops.
            let has_event = crossterm::event::poll(crate::tui::TUI_IDLE_POLL)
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
                                handled_key = true;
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
                            } else if provider_setup.is_some() {
                                match key.code {
                                    crossterm::event::KeyCode::Esc => {
                                        provider_setup = None;
                                        tui_state.borrow_mut().input.clear();
                                        let _ = sink.write_all(
                                            sanitize_for_display(
                                                "provider setup cancelled\n",
                                            )
                                            .as_bytes(),
                                        );
                                    }
                                    crossterm::event::KeyCode::Enter => {
                                        let answer = std::mem::take(
                                            &mut tui_state.borrow_mut().input,
                                        );
                                        let outcome = provider_setup
                                            .as_mut()
                                            .expect("setup active")
                                            .advance(&answer);
                                        match outcome {
                                            SetupOutcome::Continue(prompt)
                                            | SetupOutcome::Invalid(prompt) => {
                                                let rendered =
                                                    sanitize_for_display(&prompt);
                                                let _ = sink.write_all(
                                                    rendered.as_bytes(),
                                                );
                                            }
                                            SetupOutcome::Complete(draft) => {
                                                provider_setup = None;
                                                let write_result =
                                                    match observe_config_for_write(
                                                        &config_path,
                                                    ) {
                                                        Some(observed) =>
                                                            write_provider_config_at(
                                                                &config_path,
                                                                &observed,
                                                                &draft.provider,
                                                                &draft.model,
                                                                draft.credential.as_deref(),
                                                                draft.endpoint.as_deref(),
                                                                draft.protocol.as_deref(),
                                                                draft.model_display_name.as_deref(),
                                                            )
                                                            .map_err(|error| error.message),
                                                        None => Err(
                                                            "configuration snapshot is unavailable; reload before retrying"
                                                                .to_owned(),
                                                        ),
                                                    };
                                                let message = match write_result {
                                                    Ok(()) => "provider saved to ~/.siralos/config.json - restart the session to apply\n".to_owned(),
                                                    Err(error) => format!(
                                                        "provider config failed: {error}\n"
                                                    ),
                                                };
                                                let _ = sink.write_all(
                                                    sanitize_for_display(&message)
                                                        .as_bytes(),
                                                );
                                            }
                                        }
                                    }
                                    crossterm::event::KeyCode::Backspace => {
                                        tui_state.borrow_mut().input.pop();
                                    }
                                    crossterm::event::KeyCode::Char(ch)
                                        if !key.modifiers.intersects(
                                            crossterm::event::KeyModifiers::CONTROL
                                                | crossterm::event::KeyModifiers::ALT,
                                        ) && !ch.is_control() =>
                                    {
                                        let mut state =
                                            tui_state.borrow_mut();
                                        if state.input.len() + ch.len_utf8()
                                            <= crate::tui::MAX_INPUT_BYTES
                                        {
                                            state.input.push(ch);
                                        }
                                    }
                                    _ => {}
                                }
                            } else if tui_state
                                .borrow()
                                .init_confirmation
                                .is_some()
                            {
                                let size =
                                    terminal.borrow().size().map_err(|e| {
                                        InteractiveError::Io(io::Error::other(
                                            e.to_string(),
                                        ))
                                    })?;
                                // The transcript loses the fixed pane width when
                                // it is shown, and one row when busy. Review has
                                // no busy row, but measure the rendered window
                                // instead of assuming so a resize remains exact.
                                let width = if pane_cache.borrow().is_some() {
                                    size.width.saturating_sub(
                                        crate::tui::CONTEXT_PANE_WIDTH,
                                    )
                                } else {
                                    size.width
                                };
                                let busy_rows = u16::from(
                                    tui_state.borrow().busy_since.is_some(),
                                );
                                let height = size
                                    .height
                                    .saturating_sub(2)
                                    .saturating_sub(busy_rows);
                                // Only the classifier can approve: scroll keys
                                // adjust the wrapped-row view, and every other
                                // key is consumed without touching the draft or
                                // the input line.
                                let action =
                                    super::agents_init::apply_init_review_key(
                                        &mut tui_state.borrow_mut(),
                                        key,
                                        width.max(1),
                                        height,
                                    );
                                match action {
                                    Some(
                                        super::agents_init::InitReviewAction::Approve(
                                            preview_id,
                                        ),
                                    ) => {
                                        let effects = ask_worker_effects(
                                            worker.source(),
                                            &mut sink,
                                            &tui_state,
                                            &pane_cache,
                                            &mut progress,
                                            &mut reasoning_sink,
                                            WorkerCommand::ConfirmInit(
                                                preview_id,
                                            ),
                                            Until::Answer,
                                        )?;
                                        render_answer(
                                            effects.answer,
                                            &mut sink,
                                        )?;
                                    }
                                    Some(
                                        super::agents_init::InitReviewAction::Deny(
                                            preview_id,
                                        ),
                                    ) => {
                                        let _ = worker.source().send(
                                            WorkerCommand::DiscardInit(
                                                preview_id,
                                            ),
                                        );
                                        let _ = sink.write_all(
                                            sanitize_for_display(
                                                "AGENTS.md not written.\n",
                                            )
                                            .as_bytes(),
                                        );
                                    }
                                    None => {}
                                }
                            } else if tui_state
                                .borrow()
                                .pending_approval
                                .as_ref()
                                .and_then(|approval| approval.modal())
                                .is_some()
                            {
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
                                // A tool-approval verdict goes straight
                                // into the exchange (never a command: the
                                // worker is blocked in the hook and serves
                                // no queue).
                                if let Some(outcome) = outcome {
                                    if outcome.clear_thread {
                                        let effects = ask_worker_effects(
                                            worker.source(),
                                            &mut sink,
                                            &tui_state,
                                            &pane_cache,
                                            &mut progress,
                                            &mut reasoning_sink,
                                            WorkerCommand::ClearThread,
                                            Until::Answer,
                                        )?;
                                        match effects.answer {
                                            Some(WorkerEvent::Report(
                                                text,
                                            )) => {
                                                {
                                                    let mut guard =
                                                        tui_state.borrow_mut();
                                                    guard.begin_fresh_conversation();
                                                    crate::tui::push_banner_and_greeting(&mut guard);
                                                }
                                                let rendered =
                                                    sanitize_for_display(
                                                        &text,
                                                    );
                                                let _ = sink.write_all(
                                                    rendered.as_bytes(),
                                                );
                                            }
                                            other => render_answer(
                                                other, &mut sink,
                                            )?,
                                        }
                                    } else {
                                        deliver_tool_approval_verdict(
                                            &tui_state,
                                            worker
                                                .source()
                                                .approval_exchange(),
                                            &mut sink,
                                            outcome.decision,
                                            outcome.feedback.as_deref(),
                                        );
                                    }
                                }
                            } else if key.code
                                == crossterm::event::KeyCode::BackTab
                                || (key.code == crossterm::event::KeyCode::Tab
                                    && key.modifiers.contains(
                                        crossterm::event::KeyModifiers::SHIFT,
                                    ))
                            {
                                let effects = ask_worker_effects(
                                    worker.source(),
                                    &mut sink,
                                    &tui_state,
                                    &pane_cache,
                                    &mut progress,
                                    &mut reasoning_sink,
                                    WorkerCommand::ToggleApprovalMode,
                                    Until::Applied,
                                )?;
                                render_answer(effects.answer, &mut sink)?;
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
                            }
                        }
                        crossterm::event::Event::Resize(_, _) => {
                            // A resize repaints at once like handled input.
                            handled_key = true;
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
            // S1 (owner QoL 2026-09-12): paint BEFORE the turn runs. The turn is
            // synchronous, so without this frame the input box still shows the
            // submitted text and `working` is never seen until the response
            // arrives -- the "press Enter" and "looks frozen" reports.
            if !pending_submits.is_empty() {
                draw_now();
            }
            let next_input =
                take_queued_prompt(&tui_state, &mut pending_submits);
            if let Some(input_line) = next_input {
                // I3 & I6/I7: parse once, handle unknown honesty before dispatch
                // through the single shared helper (decision 114 Q3 — both loops
                // call one definition).
                let trimmed = input_line.trim().to_owned();
                let skills = tui_state.borrow().skills.clone();
                let command = parse_input_command(&trimmed, &skills);
                tui_state.borrow_mut().begin_turn(std::time::Instant::now());
                let mut command_exit = false;
                let is_unknown =
                    is_unknown_slash_command_for(&trimmed, &skills);
                if is_unknown {
                    let catalog_names = slash_command_catalog_for(&skills)
                        .into_iter()
                        .map(|(n, _)| n)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let msg = format!(
                        "unknown command - available: {catalog_names}\n"
                    );
                    let sanitized = sanitize_for_display(&msg);
                    let _ = sink.write_all(sanitized.as_bytes());
                } else if let SlashCommand::ProviderSetup = command {
                    let setup = ProviderSetup::new();
                    let prompt = setup.prompt();
                    {
                        let mut state = tui_state.borrow_mut();
                        state.input.clear();
                        state.palette = None;
                        state.palette_selected = None;
                    }
                    let _ = sink
                        .write_all(sanitize_for_display(&prompt).as_bytes());
                    provider_setup = Some(setup);
                } else {
                    let should_exit = dispatch_tui_command(
                        &command,
                        &workspace_root,
                        &config_path,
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
            // Loop-bottom paint: a handled key echoes at once (one frame after
            // the whole drain); every other automatic repaint goes through the
            // one coalescing throttle. The pane is whatever the worker last
            // pushed (decision 167 D1), so there is nothing to rebuild here.
            if handled_key {
                draw_now();
            } else {
                draw_throttled();
            }
        }

        // C2 step 4: stop the worker and WAIT after EVERY fallible UI operation
        // has returned. The recordings' single flush happens inside that join,
        // while `_guard` is still alive and the terminal is still in the alternate
        // screen. Combine a primary UI error with a typed worker failure rather
        // than losing either cause.
        Ok(())
    })();
    let shutdown_result = worker.shutdown_result();
    match (run_result, shutdown_result) {
        (Ok(()), Ok(())) => Ok(TuiRunOutcome::Closed),
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), Err(reason)) => Err(InteractiveError::Worker(reason)),
        (Err(primary), Err(reason)) => Err(InteractiveError::Worker(format!(
            "{primary}; worker shutdown failed: {reason}"
        ))),
    }
}
