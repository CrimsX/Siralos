//! The blocking stdio frontend loop and its slash-command dispatch.

use super::apply_declared_modules;
use super::session::SessionComposition;
use super::{
    BTreeMap, BufRead, ContextPolicy, HostCredential, InteractiveError,
    InteractiveOptions, ModelListingGate, ModuleHost, ModuleLifecycle,
    ModuleManifest, Path, PermissionPolicy, Rc, RefCell, SKILL_USAGE,
    SessionProvider, SiralosApplication, SlashCommand, StdioApprovalPrompter,
    Write, apply_model_switch, apply_provider_remove_confirmation_at,
    compose_session_with_scope_and_threads, drain_events, execute_ui_remove,
    io, is_unknown_slash_command, model_listing_diagnostic,
    model_listing_gate, observe_config_for_write, parse_slash_command,
    read_approval_via_input_queue, render_context_segment,
    render_cost_segment, render_evolve_lines, render_model_line,
    render_modules, render_provider_line, render_startup_notices,
    render_tools_segment, render_ui_list_text, render_ui_preview_text,
    safe_alias_for_display, sanitize_for_display, slash_command_catalog,
    verify_session_lock,
};
/// Run the default interactive session over process stdin/stdout.
///
/// `approval_audit_root` is the trusted root the binary entry resolved once;
/// composition installs exactly this value (or no sink when it is `None`).
pub fn run_interactive_stdio(
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<(), InteractiveError> {
    // Owned buffered handles (not held locks): the approval hook
    // shares these same objects, so reads and writes stay ordered on
    // the one queue in every configuration.
    run_interactive_session(
        io::BufReader::new(io::stdin()),
        io::stdout(),
        approval_audit_root,
    )
}

/// Run a synchronous interactive session with the default composition.
pub fn run_interactive_session<R, W>(
    reader: R,
    writer: W,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<(), InteractiveError>
where
    R: BufRead + 'static,
    W: Write + 'static,
{
    run_interactive_session_with_options(
        reader,
        writer,
        InteractiveOptions::default(),
        approval_audit_root,
    )
}

/// Maximum bytes accepted for one stdio input line.
const MAX_STDIO_INPUT_BYTES: usize = 64 * 1024;

struct BoundedInputLine {
    text: String,
    overlong: bool,
}

fn read_bounded_input_line<R: BufRead>(
    reader: &mut R,
) -> Result<Option<BoundedInputLine>, InteractiveError> {
    let mut bytes = Vec::new();
    let mut overlong = false;
    let mut saw_input = false;
    loop {
        let available = reader.fill_buf().map_err(InteractiveError::Io)?;
        if available.is_empty() {
            break;
        }
        saw_input = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if !overlong {
            let remaining = MAX_STDIO_INPUT_BYTES.saturating_sub(bytes.len());
            if take <= remaining {
                bytes.extend_from_slice(&available[..take]);
            } else {
                bytes.extend_from_slice(&available[..remaining]);
                overlong = true;
            }
        }
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    if !saw_input {
        return Ok(None);
    }
    if overlong {
        return Ok(Some(BoundedInputLine {
            text: String::new(),
            overlong: true,
        }));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        InteractiveError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "input line is not valid UTF-8",
        ))
    })?;
    Ok(Some(BoundedInputLine { text, overlong }))
}

fn write_settled_notices<S, W>(
    session: &mut S,
    writer: &Rc<RefCell<W>>,
) -> Result<(), InteractiveError>
where
    S: crate::session_worker::WorkerSession,
    W: Write,
{
    let notices = session.take_thread_notices();
    if notices.is_empty() {
        return Ok(());
    }
    let mut out = String::new();
    for notice in notices {
        out.push_str(&sanitize_for_display(&notice));
        out.push('\n');
    }
    writer.borrow_mut().write_all(out.as_bytes()).map_err(InteractiveError::Io)
}

///
/// T4 (decision 108): the session-composition block is the single shared
/// [`compose_session`] helper both the stdio loop and the TUI loop call —
/// one definition, two call sites. The residual below it is honest and
/// permanent: `compose_session` stops where the frontends diverge (the
/// stdio loop owns `reader`/`writer` generics; the TUI loop owns the
/// `TerminalGuard`/`Terminal`/`TuiState`/`TuiSink` terminal state), so the
/// return bundle carries everything both loops need and each loop wires
/// only its own frontend.
pub fn run_interactive_session_with_options<R, W>(
    reader: R,
    writer: W,
    options: InteractiveOptions<'_>,
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<(), InteractiveError>
where
    R: BufRead + 'static,
    W: Write + 'static,
{
    // Composition owns the provider and registry for exactly this scope: the
    // callback below IS the stdio frontend, so both owners (and the retaining
    // replay recorder clone the provider holds) drop when the loop finishes.
    compose_session_with_scope_and_threads(
        options,
        None,
        approval_audit_root,
        true,
        |mut session| {
            // The approval hook runs inside the turn drain while the loop is
            // blocked in it, so the loop's reader and writer are shared
            // (never doubly borrowed: every use is one brief borrow, and the
            // hook never runs while the loop holds one).
            let reader: Rc<RefCell<R>> = Rc::new(RefCell::new(reader));
            let writer: Rc<RefCell<W>> = Rc::new(RefCell::new(writer));
            session
                .application
                .set_approval_resolver(StdioApprovalPrompter::resolver(
                    Rc::clone(&reader),
                    Rc::clone(&writer),
                ))
                .map_err(|error| {
                    InteractiveError::Io(io::Error::other(error.to_string()))
                })?;
            // Host-owned startup notices cross the terminal sanitizer to the
            // owned writer before the first prompt (composition owns no
            // writer, so it returns them instead of printing them).
            writer
                .borrow_mut()
                .write_all(
                    render_startup_notices(&session.startup_notices)
                        .as_bytes(),
                )
                .map_err(InteractiveError::Io)?;
            if !session.restored_transcript.is_empty() {
                let mut restored = String::new();
                for line in &session.restored_transcript {
                    restored.push_str(&sanitize_for_display(line));
                    restored.push('\n');
                }
                writer
                    .borrow_mut()
                    .write_all(restored.as_bytes())
                    .map_err(InteractiveError::Io)?;
            }

            // --- Frontend residual (stdio): prompt loop over reader/writer. ---
            // All session state above comes from the shared helper; only the
            // terminal I/O below is per-frontend.
            // Keep the loop in a fallible closure so a reader/writer/dispatch error
            // cannot bypass the single replay-store flush below.
            let loop_result = (|| -> Result<(), InteractiveError> {
                loop {
                    writer
                        .borrow_mut()
                        .write_all(b"> ")
                        .map_err(InteractiveError::Io)?;
                    writer
                        .borrow_mut()
                        .flush()
                        .map_err(InteractiveError::Io)?;
                    let Some(bounded) =
                        read_bounded_input_line(&mut *reader.borrow_mut())?
                    else {
                        break;
                    };
                    if bounded.overlong {
                        writer.borrow_mut()
                .write_all(
                    b"input line exceeded the 64 KiB bound; line discarded\n",
                )
                .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    let input = bounded.text.trim_end_matches(['\r', '\n']);
                    if input.trim().is_empty() {
                        continue;
                    }
                    // T4: one shared parse, one thin stdio writer (the TUI loop calls
                    // the same parser with its sink writer). Q3 (decision 114): the
                    // stdio loop gains the same unknown-command honesty gate the TUI
                    // has, through the single shared helper — unknown slash commands
                    // render the explicit honesty line instead of falling through to
                    // the prompt path.
                    let trimmed = input.trim();
                    if is_unknown_slash_command(trimmed) {
                        let catalog_names = slash_command_catalog()
                            .iter()
                            .map(|(n, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let msg = format!(
                            "unknown command - available: {catalog_names}\n"
                        );
                        let sanitized = sanitize_for_display(&msg);
                        writer
                            .borrow_mut()
                            .write_all(sanitized.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    let command = parse_slash_command(trimmed);
                    if matches!(command, SlashCommand::New) {
                        let report = crate::session_worker::WorkerSession::begin_new_thread(
                        &mut session,
                    );
                        let text = match report {
                            Ok(message) | Err(message) => message,
                        };
                        let rendered =
                            sanitize_for_display(&format!("{text}\n"));
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if let SlashCommand::Skill { name, task } = &command {
                        if session.authority_revoked {
                            writer
                            .borrow_mut()
                            .write_all(
                                b"session authority was revoked; restart required\n",
                            )
                            .map_err(InteractiveError::Io)?;
                            continue;
                        }
                        match session.skills.invoke(
                            &mut session.application,
                            &session.workspace_root,
                            session.scoped,
                            session.applied_credential.as_ref(),
                            name,
                            task,
                        ) {
                            Ok(()) => {
                                // A `/skill` turn is a provider turn: its rounds
                                // are accounted for like any other prompt's.
                                let mut harvest = || {
                                    session.live_provider.harvest_round(
                                        &mut session.session_metrics,
                                    );
                                    false
                                };
                                drain_events(
                                    &mut session.application,
                                    &writer,
                                    &mut harvest,
                                    &mut |_| {},
                                )?;
                                crate::session_worker::WorkerSession::turn_settled(
                                &mut session,
                            );
                                write_settled_notices(&mut session, &writer)?;
                            }
                            Err(message) => {
                                let rendered = sanitize_for_display(&format!(
                                    "{message}\n"
                                ));
                                writer
                                    .borrow_mut()
                                    .write_all(rendered.as_bytes())
                                    .map_err(InteractiveError::Io)?;
                            }
                        }
                        continue;
                    }
                    if matches!(command, SlashCommand::Reload) {
                        // The reload decision is session-owned: the same
                        // `SessionComposition::reload` the TUI worker calls
                        // validates the trusted configuration, applies the live route
                        // cells, refreshes the selected-skill catalog, or revokes
                        // authority. Only input and output ownership stay here.
                        match crate::session_worker::WorkerSession::reload(
                            &mut session,
                        ) {
                            Ok(report) => {
                                writer
                                    .borrow_mut()
                                    .write_all(
                                        sanitize_for_display(&report)
                                            .as_bytes(),
                                    )
                                    .map_err(InteractiveError::Io)?;
                            }
                            Err(message) => {
                                let rendered = sanitize_for_display(&format!(
                                    "{message}\n"
                                ));
                                writer
                                    .borrow_mut()
                                    .write_all(rendered.as_bytes())
                                    .map_err(InteractiveError::Io)?;
                            }
                        }
                        continue;
                    }
                    if matches!(command, SlashCommand::ProviderRemove) {
                        // The removal is session-owned: the loop holds the
                        // session whose live authority a committed removal
                        // revokes (one shared clearing definition).
                        run_stdio_provider_remove(
                            &mut session,
                            &writer,
                            &reader,
                        )?;
                        continue;
                    }
                    if matches!(command, SlashCommand::Cost) {
                        // The accumulated accounting lives on the session — the
                        // same `SessionMetrics` the TUI footer renders — so this
                        // is answered here rather than through the dispatcher,
                        // exactly as `/reload` is. Both frontends call the one
                        // renderer, so the bytes cannot drift.
                        let rendered = sanitize_for_display(
                            &render_cost_segment(&session.session_metrics),
                        );
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    let was_prompt =
                        matches!(command, SlashCommand::Prompt(_));
                    if dispatch_stdio_command(
                        &command,
                        &session.workspace_root,
                        &session.config_path,
                        &session.tool_definitions,
                        &session.policy,
                        &mut session.application,
                        &writer,
                        &reader,
                        &mut session.hosts,
                        &mut session.hostless,
                        &mut session.manifests,
                        session.context_control.as_ref(),
                        session.applied_provider.as_deref(),
                        session.live_provider,
                        &mut session.session_metrics,
                        &mut session.applied_model,
                        &mut session.applied_model_display_name,
                        &mut session.applied_credential_raw,
                        &mut session.applied_credential,
                        &mut session.authority_revoked,
                    )? {
                        break;
                    }
                    if was_prompt {
                        crate::session_worker::WorkerSession::turn_settled(
                            &mut session,
                        );
                        write_settled_notices(&mut session, &writer)?;
                    }
                }
                Ok(())
            })();
            // Decision 78 B2: the shared record-replay flush both loops call. It is
            // attempted even when the frontend closure failed.
            let flush_result = session.flush_replay();
            match (loop_result, flush_result) {
                (Err(primary), Err(flush)) => {
                    Err(InteractiveError::ReplayFlush(format!(
                        "{primary}; {flush}"
                    )))
                }
                (Err(primary), Ok(_)) => Err(primary),
                (Ok(()), Err(flush)) => {
                    Err(InteractiveError::ReplayFlush(flush.to_string()))
                }
                (Ok(()), Ok(_)) => Ok(()),
            }
        },
    )?
}

/// Plan one undo restore, prompt for confirmation on the input
/// queue, and execute on approval: the stdio shape of the
/// confirmation gate (mirrors the provider-removal prompt).
fn run_stdio_undo_for_id<W, R>(
    writer: &Rc<RefCell<W>>,
    reader: &Rc<RefCell<R>>,
    workspace_root: &Path,
    id: &str,
) -> Result<(), InteractiveError>
where
    W: Write,
    R: BufRead,
{
    let store = match crate::interactive::undo::open_undo_store(workspace_root)
    {
        Ok(store) => store,
        Err(error) => {
            let rendered =
                sanitize_for_display(&format!("{}\n", error.message));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
            return Ok(());
        }
    };
    let plan = match crate::interactive::undo::plan_undo_restore(&store, id) {
        Ok(plan) => plan,
        Err(error) => {
            let rendered =
                sanitize_for_display(&format!("{}\n", error.message));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
            return Ok(());
        }
    };
    let prompt = sanitize_for_display(
        &crate::interactive::undo::render_undo_prompt(&plan),
    );
    writer
        .borrow_mut()
        .write_all(prompt.as_bytes())
        .map_err(InteractiveError::Io)?;
    writer.borrow_mut().flush().map_err(InteractiveError::Io)?;
    let decision = read_approval_via_input_queue(&mut *reader.borrow_mut())?;
    let confirmation = if decision == crate::tui::ApprovalDecision::Approve {
        crate::interactive::undo::UndoConfirmation::Confirmed
    } else {
        crate::interactive::undo::UndoConfirmation::Unconfirmed
    };
    let text = crate::interactive::undo::execute_undo_restore(
        &store,
        &plan.id,
        confirmation,
    );
    let rendered = sanitize_for_display(&text);
    writer
        .borrow_mut()
        .write_all(rendered.as_bytes())
        .map_err(InteractiveError::Io)?;
    Ok(())
}

/// Stdio `/provider remove`: observe the trusted configuration, ask the
/// shared one-time confirmation on the input queue, and on a committed
/// removal revoke the session's live authority through the one shared
/// clearing method. The report wording and the retained one-shot observation
/// are unchanged.
pub(super) fn run_stdio_provider_remove<R, W>(
    session: &mut SessionComposition<'_>,
    writer: &Rc<RefCell<W>>,
    reader: &Rc<RefCell<R>>,
) -> Result<(), InteractiveError>
where
    W: Write,
    R: BufRead,
{
    let config_path = session.config_path.clone();
    let loaded = siralos_adapters::config::load_user_config(&config_path);
    if loaded.is_err() {
        // An unloadable configuration is not an absent route: say so
        // instead of claiming there is nothing to remove.
        let rendered = sanitize_for_display(
            "provider removal failed: the trusted configuration could not be loaded\n",
        );
        writer
            .borrow_mut()
            .write_all(rendered.as_bytes())
            .map_err(InteractiveError::Io)?;
        return Ok(());
    }
    let configured = loaded.ok().filter(|config| !config.provider.is_absent());
    let observed = observe_config_for_write(&config_path);
    match configured {
        None => {
            let rendered = sanitize_for_display(
                "no provider configured - nothing to remove\n",
            );
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        Some(_) => {
            let Some(observed) = observed else {
                let rendered = sanitize_for_display(
                    "provider removal failed (details hidden)\n",
                );
                writer
                    .borrow_mut()
                    .write_all(rendered.as_bytes())
                    .map_err(InteractiveError::Io)?;
                return Ok(());
            };
            let prompt = sanitize_for_display(
                "remove the configured provider from ~/.siralos/config.json? (y/N)\n",
            );
            writer
                .borrow_mut()
                .write_all(prompt.as_bytes())
                .map_err(InteractiveError::Io)?;
            writer.borrow_mut().flush().map_err(InteractiveError::Io)?;
            let decision =
                read_approval_via_input_queue(&mut *reader.borrow_mut())?;
            let outcome = apply_provider_remove_confirmation_at(
                &config_path,
                &observed,
                decision,
            );
            if outcome.committed {
                session.invalidate_live_authority();
            }
            let rendered = sanitize_for_display(&outcome.report);
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
    }
    Ok(())
}

/// Dispatch one parsed [`SlashCommand`] to the stdio writer — one of the
/// two thin per-frontend writers over the shared parse + render helpers.
/// Returns `true` when the loop must exit (`/exit`).
///
/// T4 consolidation: the stdio loop calls this; the TUI loop calls
/// [`dispatch_tui_command`]. Both take the same parsed command and call
/// the same render helpers — no parallel match arms.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_stdio_command<P, W, R>(
    command: &SlashCommand<'_>,
    workspace_root: &Path,
    config_path: &Path,
    tool_definitions: &[siralos_core::tool::registry::RegisteredToolInfo],
    policy: &PermissionPolicy,
    application: &mut SiralosApplication<'_, P>,
    writer: &Rc<RefCell<W>>,
    reader: &Rc<RefCell<R>>,
    hosts: &mut BTreeMap<String, ModuleHost>,
    hostless: &mut BTreeMap<String, ModuleLifecycle>,
    manifests: &mut BTreeMap<String, ModuleManifest>,
    context_control: Option<&ContextPolicy>,
    provider: Option<&str>,
    live_provider: &SessionProvider,
    metrics: &mut crate::tui::SessionMetrics,
    applied_model: &mut Option<String>,
    applied_model_display_name: &mut Option<String>,
    applied_credential_raw: &mut Option<String>,
    applied_credential: &mut Option<HostCredential>,
    authority_revoked: &mut bool,
) -> Result<bool, InteractiveError>
where
    P: siralos_core::provider::ModelProvider,
    W: Write,
    R: BufRead,
{
    match command {
        SlashCommand::Context => {
            let sanitized =
                render_context_segment(application, context_control);
            writer
                .borrow_mut()
                .write_all(sanitized.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Tools => {
            let rendered =
                render_tools_segment(tool_definitions, policy, application);
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Modules => {
            let rendered =
                sanitize_for_display(&render_modules(workspace_root));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Rebuild => {
            let outcome = apply_declared_modules(
                workspace_root,
                hosts,
                hostless,
                manifests,
            );
            let lock_decision =
                verify_session_lock(workspace_root, &outcome.records);
            let mut report = outcome.render();
            if let Some(reason) = &lock_decision.reason {
                report.push_str(&format!("lock: {reason}\n"));
            }
            let rendered = sanitize_for_display(&report);
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Exit => return Ok(true),
        SlashCommand::SelfRebuild => {
            // The rebuild closes and replaces the terminal TUI; the line
            // frontend has no terminal state to restore and no alternate
            // screen to leave, so it refuses and stays open.
            writer
                .borrow_mut()
                .write_all(
                    b"self-rebuild is available only in the terminal TUI; this session stays open\n",
                )
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::UiList => {
            let rendered =
                sanitize_for_display(&render_ui_list_text(workspace_root));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::UiAdd => {
            let rendered = sanitize_for_display(
                "ui-add opens a form in the TUI; run the TUI and press F2 to manage panels\n",
            );
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::UiEdit(_) => {
            let rendered = sanitize_for_display(
                "ui-edit opens a form in the TUI; run the TUI and press F2 to manage panels\n",
            );
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::UiRemove(id) => {
            let rendered = sanitize_for_display(&execute_ui_remove(
                workspace_root,
                id.unwrap_or(""),
            ));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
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
                writer
                    .borrow_mut()
                    .write_all(rendered.as_bytes())
                    .map_err(InteractiveError::Io)?;
            }
            Some(id) => {
                run_stdio_undo_for_id(writer, reader, workspace_root, id)?;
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
                    writer
                        .borrow_mut()
                        .write_all(rendered.as_bytes())
                        .map_err(InteractiveError::Io)?;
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
                    writer
                        .borrow_mut()
                        .write_all(rendered.as_bytes())
                        .map_err(InteractiveError::Io)?;
                    return Ok(false);
                }
            };
            run_stdio_undo_for_id(writer, reader, workspace_root, &id)?;
        }
        SlashCommand::UiPreview(id) => {
            let state_dir = siralos_adapters::paths::state_dir().ok();
            let modules =
                crate::interactive::ui::load_feed_module_declarations(
                    workspace_root,
                );
            let inputs = crate::interactive::ui::UiFeedInputs {
                root: workspace_root,
                tools: tool_definitions,
                policy,
                modules: &modules,
                last_projection: application.last_projection(),
                checkpoint_state_dir: state_dir.as_deref(),
                now_utc_ms: siralos_adapters::ui_feeds::now_utc_millis(),
                scoped: false,
            };
            let rendered = sanitize_for_display(&render_ui_preview_text(
                &inputs,
                id.unwrap_or(""),
            ));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Provider => {
            let rendered = sanitize_for_display(&render_provider_line(
                provider,
                applied_credential_raw.as_deref(),
                applied_credential.as_ref(),
            ));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::ProviderRemove => {
            // Intercepted by the stdio loop, which owns the session and calls
            // the shared session clearing method after a committed removal.
            // This arm only keeps a raw dispatcher caller truthful.
            writer
                .borrow_mut()
                .write_all(b"provider removal requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Model(argument) => {
            match argument {
                None => {
                    // Bare `/model` in stdio: keep the display behaviour
                    // (U7) and say how to switch — a picker is not
                    // possible here, so never silently do nothing.
                    let mut out = render_model_line(
                        applied_model.as_deref(),
                        applied_credential.as_ref(),
                    );
                    out.push_str(
                        "pass /model <id> to switch, or use the TUI picker\n",
                    );
                    let rendered = sanitize_for_display(&out);
                    writer
                        .borrow_mut()
                        .write_all(rendered.as_bytes())
                        .map_err(InteractiveError::Io)?;
                }
                Some(id) => {
                    if *authority_revoked {
                        writer.borrow_mut()
                            .write_all(
                                b"session authority was revoked; restart required\n",
                            )
                            .map_err(InteractiveError::Io)?;
                        return Ok(false);
                    }
                    // Explicit switch: validate + persist, then update
                    // the live provider cell and the display holders.
                    match apply_model_switch(
                        config_path,
                        live_provider,
                        provider,
                        applied_model,
                        applied_model_display_name,
                        id,
                    ) {
                        Ok(message) => {
                            let rendered = sanitize_for_display(&message);
                            writer
                                .borrow_mut()
                                .write_all(rendered.as_bytes())
                                .map_err(InteractiveError::Io)?;
                        }
                        Err(reason) => {
                            let rendered = sanitize_for_display(&reason);
                            writer
                                .borrow_mut()
                                .write_all(rendered.as_bytes())
                                .map_err(InteractiveError::Io)?;
                        }
                    }
                }
            }
        }
        SlashCommand::Models => {
            // I6 blocking fetch — route through the effective provider so
            // named providers never use a workspace endpoint/credential. The
            // gate is shared with the TUI: absent credentials are valid for a
            // public Generic endpoint, while a declared-but-unresolved
            // credential must not silently fall back to an unauthenticated
            // request.
            let gate = model_listing_gate(
                provider,
                live_provider.effective_endpoint().as_deref(),
                applied_credential_raw.is_some(),
                applied_credential.is_some(),
            );
            if gate != ModelListingGate::Ready {
                let line = model_listing_diagnostic(gate);
                writer
                    .borrow_mut()
                    .write_all(sanitize_for_display(line).as_bytes())
                    .map_err(InteractiveError::Io)?;
            } else {
                match live_provider.fetch_models() {
                    Ok(models) => {
                        if models.is_empty() {
                            let line = "no models returned\n";
                            writer
                                .borrow_mut()
                                .write_all(
                                    sanitize_for_display(line).as_bytes(),
                                )
                                .map_err(InteractiveError::Io)?;
                        } else {
                            for id in models {
                                let line = format!(
                                    "{}\n",
                                    safe_alias_for_display(&id)
                                );
                                let sanitized = sanitize_for_display(&line);
                                writer
                                    .borrow_mut()
                                    .write_all(sanitized.as_bytes())
                                    .map_err(InteractiveError::Io)?;
                            }
                        }
                    }
                    Err(_err) => {
                        let line = "models fetch error (details hidden)\n";
                        let sanitized = sanitize_for_display(line);
                        writer
                            .borrow_mut()
                            .write_all(sanitized.as_bytes())
                            .map_err(InteractiveError::Io)?;
                    }
                }
            }
        }
        SlashCommand::Reload => {
            // Intercepted by the stdio loop, which calls the session-owned
            // `SessionComposition::reload`; a raw dispatcher has no session
            // to validate, apply, or revoke. Reached only by a caller that
            // bypasses the loop.
            writer
                .borrow_mut()
                .write_all(b"reload requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Cost => {
            // Intercepted by the stdio loop, which owns the session's
            // accumulated accounting; a raw dispatcher has no metrics to
            // report. Reached only by a caller that bypasses the loop.
            writer
                .borrow_mut()
                .write_all(b"cost requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Evolve => {
            let rendered = sanitize_for_display(&render_evolve_lines());
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Mouse => {
            // Stdio has no TTY mouse: report truthfully instead of
            // pretending to toggle. The TUI arm (in-loop, needs the
            // `TuiState` + `TerminalGuard`) is unreachable here.
            let rendered = sanitize_for_display(&format!(
                "{}\n",
                crate::tui::MOUSE_STDIO_MESSAGE
            ));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Permissions => {
            // The picker owns the alternate screen and the TUI terminal, so
            // the stdio frontend cannot reopen it safely.
            writer
                .borrow_mut()
                .write_all(
                    b"permissions: the Read picker is available only in the Windows interactive session\n",
                )
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::New => {
            writer
                .borrow_mut()
                .write_all(b"new conversation requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Skill { .. } => {
            writer
                .borrow_mut()
                .write_all(
                    b"skill invocation is unavailable in this dispatch path\n",
                )
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::SkillUsage => {
            writer
                .borrow_mut()
                .write_all(SKILL_USAGE.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Prompt(prompt) => {
            if *authority_revoked {
                writer
                    .borrow_mut()
                    .write_all(
                        b"session authority was revoked; restart required\n",
                    )
                    .map_err(InteractiveError::Io)?;
                return Ok(false);
            }
            application.send_prompt((*prompt).to_owned()).map_err(
                |error| {
                    InteractiveError::Io(io::Error::other(error.to_string()))
                },
            )?;
            // The turn's rounds ARE the accounting input: attribute each one
            // as the drain polls it, through the shared harvest definition.
            // Take-once cells make this exactly one attribution per round;
            // harvesting after the drain instead would keep only the last
            // round of a tool loop (decision 181 §4).
            let mut harvest = || {
                live_provider.harvest_round(metrics);
                false
            };
            drain_events(application, writer, &mut harvest, &mut |_| {})?;
        }
    }
    Ok(false)
}
