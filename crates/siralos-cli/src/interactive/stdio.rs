//! Test-only blocking session driver and its slash-command dispatch.

use super::{
    BufRead, ContextPolicy, Conversation, HostCredential, InteractiveError,
    InteractiveOptions, Path, Rc, RefCell, SessionProvider, SlashCommand,
    StdioApprovalPrompter, Write, compose_session_with_threads, drain_events,
    io, is_unknown_slash_command_for, parse_input_command,
    read_approval_via_input_queue, render_context_segment,
    render_cost_segment, render_model_line, render_provider_line,
    render_startup_notices, render_tools_segment, safe_alias_for_display,
    sanitize_for_display, slash_command_catalog_for, slash_command_help_for,
};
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
    compose_session_with_threads(
        options,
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
            (|| -> Result<(), InteractiveError> {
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
                    let skills = session.skill_names();
                    if is_unknown_slash_command_for(trimmed, &skills) {
                        let catalog_names = slash_command_catalog_for(&skills)
                            .into_iter()
                            .map(|(n, _)| n)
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
                    let command = parse_input_command(trimmed, &skills);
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
                    if matches!(command, SlashCommand::Clear) {
                        let prompt = sanitize_for_display(
                            "Clear the current saved conversation? (y/N)\n",
                        );
                        writer
                            .borrow_mut()
                            .write_all(prompt.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        writer
                            .borrow_mut()
                            .flush()
                            .map_err(InteractiveError::Io)?;
                        let decision = read_approval_via_input_queue(
                            &mut *reader.borrow_mut(),
                        )?;
                        if decision == crate::tui::ApprovalDecision::Approve {
                            let text = match crate::session_worker::WorkerSession::clear_current_thread(
                                &mut session,
                            ) {
                                Ok(message) | Err(message) => message,
                            };
                            let rendered =
                                sanitize_for_display(&format!("{text}\n"));
                            writer
                                .borrow_mut()
                                .write_all(rendered.as_bytes())
                                .map_err(InteractiveError::Io)?;
                        } else {
                            writer
                                .borrow_mut()
                                .write_all(b"Conversation not cleared.\n")
                                .map_err(InteractiveError::Io)?;
                        }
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
                    let permission_result = match &command {
                        SlashCommand::PermissionsShow => {
                            Some(Ok(session.permission_report()))
                        }
                        SlashCommand::PermissionsDefault => {
                            Some(session.set_permission_mode(
                                siralos_core::tool::PermissionMode::Default,
                            ))
                        }
                        SlashCommand::PermissionsFullAccess => {
                            Some(session.set_permission_mode(
                                siralos_core::tool::PermissionMode::FullAccess,
                            ))
                        }
                        SlashCommand::PermissionsRead(path) => {
                            Some(session.allow_whitelist(false, path))
                        }
                        SlashCommand::PermissionsWrite(path) => {
                            Some(session.allow_whitelist(true, path))
                        }
                        SlashCommand::PermissionsResetWhitelist => {
                            Some(session.reset_whitelist())
                        }
                        _ => None,
                    };
                    if let Some(result) = permission_result {
                        let text = match result {
                            Ok(message) | Err(message) => message,
                        };
                        let rendered = sanitize_for_display(&format!(
                            "{}\n",
                            text.trim_end_matches('\n')
                        ));
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::Compact) {
                        let text = match crate::session_worker::WorkerSession::compact_history(
                            &mut session,
                        ) {
                            Ok(message) => message,
                            Err(message) => format!("{message}\n"),
                        };
                        let rendered = sanitize_for_display(&text);
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::Init) {
                        run_init_command(&mut session, &reader, &writer)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::Sessions) {
                        let rendered =
                            sanitize_for_display(&crate::session_worker::WorkerSession::sessions_report(&session));
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if let SlashCommand::Resume(id) = &command {
                        let text = match crate::session_worker::WorkerSession::resume_conversation(
                            &mut session,
                            id,
                        ) {
                            Ok(message) => message,
                            Err(message) => format!("{message}\n"),
                        };
                        let rendered = sanitize_for_display(&text);
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::ResumeUsage) {
                        let rendered =
                            sanitize_for_display("usage: /resume <id>\n");
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if let SlashCommand::Rewind(turns) = &command {
                        let text = match crate::session_worker::WorkerSession::rewind_conversation(
                            &mut session,
                            *turns,
                        ) {
                            Ok(message) => message,
                            Err(message) => format!("{message}\n"),
                        };
                        let rendered = sanitize_for_display(&text);
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::RewindUsage) {
                        let rendered =
                            sanitize_for_display("usage: /rewind <turns>\n");
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                        continue;
                    }
                    if matches!(command, SlashCommand::Rebuild) {
                        let text =
                            match crate::session_worker::WorkerSession::rebuild(
                                &mut session,
                            ) {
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
                        match session.send_skill_prompt(name, task) {
                            Ok(()) => {
                                let mut harvest = || false;
                                drain_events(
                                    &mut session,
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
                    let was_prompt =
                        matches!(command, SlashCommand::Prompt(_));
                    if dispatch_stdio_command(
                        &command,
                        &session.workspace_root,
                        &session.config_path,
                        &session.tool_definitions,
                        &session.plugins_report,
                        &mut session.application,
                        &writer,
                        &reader,
                        session.context_control.as_ref(),
                        session.applied_provider.as_deref(),
                        session.live_provider,
                        &mut session.session_metrics,
                        &mut session.applied_model,
                        &mut session.applied_model_display_name,
                        &mut session.applied_credential_raw,
                        &mut session.applied_credential,
                        &mut session.authority_revoked,
                        &skills,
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
            })()
        },
    )?
}

/// Plan one undo restore, prompt for confirmation on the input
/// queue, and execute on approval: the stdio shape of the
/// confirmation gate (mirrors the provider-removal prompt).
/// Show one complete `/init` draft, then require an explicit stdio `y`.
///
/// The draft is produced by the same host-side `/init` path the TUI worker
/// uses. A decline or unreadable answer discards the preview and writes
/// nothing; an approval writes only through the host's verified atomic path.
pub(super) fn run_init_command<S, R, W>(
    session: &mut S,
    reader: &Rc<RefCell<R>>,
    writer: &Rc<RefCell<W>>,
) -> Result<(), InteractiveError>
where
    S: crate::session_worker::WorkerSession,
    R: BufRead,
    W: Write,
{
    let (preview_id, content, replaces_existing) =
        match crate::session_worker::WorkerSession::draft_agents_file(session)
        {
            Ok(draft) => draft,
            Err(message) => {
                let rendered = sanitize_for_display(&format!("{message}\n"));
                writer
                    .borrow_mut()
                    .write_all(rendered.as_bytes())
                    .map_err(InteractiveError::Io)?;
                return Ok(());
            }
        };
    let mut text =
        super::agents_init::preview_document(&content, replaces_existing);
    text.push('\n');
    text.push_str(super::agents_init::STDIO_INIT_CONFIRM_PROMPT);
    let rendered = sanitize_for_display(&text);
    writer
        .borrow_mut()
        .write_all(rendered.as_bytes())
        .map_err(InteractiveError::Io)?;
    writer.borrow_mut().flush().map_err(InteractiveError::Io)?;
    let decision =
        match read_approval_via_input_queue(&mut *reader.borrow_mut()) {
            Ok(decision) => decision,
            Err(error) => {
                crate::session_worker::WorkerSession::discard_agents_file(
                    session, preview_id,
                );
                return Err(error);
            }
        };
    if decision == crate::tui::ApprovalDecision::Approve {
        let text =
            match crate::session_worker::WorkerSession::confirm_agents_file(
                session, preview_id,
            ) {
                Ok(message) => message,
                Err(message) => format!("{message}\n"),
            };
        let rendered = sanitize_for_display(&text);
        writer
            .borrow_mut()
            .write_all(rendered.as_bytes())
            .map_err(InteractiveError::Io)?;
    } else {
        crate::session_worker::WorkerSession::discard_agents_file(
            session, preview_id,
        );
        writer
            .borrow_mut()
            .write_all(b"AGENTS.md not written.\n")
            .map_err(InteractiveError::Io)?;
    }
    Ok(())
}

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
    _config_path: &Path,
    tool_definitions: &[siralos_core::tool::registry::RegisteredToolInfo],
    plugins_report: &str,
    application: &mut Conversation<'_, P>,
    writer: &Rc<RefCell<W>>,
    reader: &Rc<RefCell<R>>,
    context_control: Option<&ContextPolicy>,
    provider: Option<&str>,
    live_provider: &SessionProvider,
    metrics: &mut crate::tui::SessionMetrics,
    applied_model: &mut Option<String>,
    applied_model_display_name: &mut Option<String>,
    applied_credential_raw: &mut Option<String>,
    applied_credential: &mut Option<HostCredential>,
    authority_revoked: &mut bool,
    skills: &[String],
) -> Result<bool, InteractiveError>
where
    P: siralos_core::provider::ModelProvider,
    W: Write,
    R: BufRead,
{
    match command {
        SlashCommand::Help => {
            let rendered =
                sanitize_for_display(&slash_command_help_for(skills));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Context => {
            let sanitized =
                render_context_segment(application, context_control);
            writer
                .borrow_mut()
                .write_all(sanitized.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Compact => {
            writer
                .borrow_mut()
                .write_all(b"compact requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Init => {
            writer
                .borrow_mut()
                .write_all(b"init requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Sessions => {
            writer
                .borrow_mut()
                .write_all(b"sessions requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::ResumeUsage => {
            writer
                .borrow_mut()
                .write_all(b"usage: /resume <id>\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Resume(_) => {
            writer
                .borrow_mut()
                .write_all(b"resume requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::RewindUsage => {
            writer
                .borrow_mut()
                .write_all(b"usage: /rewind <turns>\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Rewind(_) => {
            writer
                .borrow_mut()
                .write_all(b"rewind requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Tools => {
            let rendered = render_tools_segment(tool_definitions);
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Plugins => {
            let rendered = sanitize_for_display(plugins_report);
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Rebuild => {
            writer
                .borrow_mut()
                .write_all(b"rebuild requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Exit => return Ok(true),
        SlashCommand::Undo => {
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
                    out.push_str("pass /model <id> to switch\n");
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
                    if !siralos_core::composition::is_model_id(id) {
                        writer
                            .borrow_mut()
                            .write_all(b"model id is invalid\n")
                            .map_err(InteractiveError::Io)?;
                    } else if live_provider.set_live_model(id) {
                        *applied_model = Some((*id).to_owned());
                        *applied_model_display_name = None;
                        let rendered = sanitize_for_display(&format!(
                            "model switched to {id}\n"
                        ));
                        writer
                            .borrow_mut()
                            .write_all(rendered.as_bytes())
                            .map_err(InteractiveError::Io)?;
                    } else {
                        writer
                            .borrow_mut()
                            .write_all(
                                b"model switch unavailable for this provider mode; restart required\n",
                            )
                            .map_err(InteractiveError::Io)?;
                    }
                }
            }
        }
        SlashCommand::Models => match live_provider.fetch_models() {
            Ok(models) => {
                if models.is_empty() {
                    let line = "no models returned\n";
                    writer
                        .borrow_mut()
                        .write_all(sanitize_for_display(line).as_bytes())
                        .map_err(InteractiveError::Io)?;
                } else {
                    for id in models {
                        let line =
                            format!("{}\n", safe_alias_for_display(&id));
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
        },
        SlashCommand::Cost => {
            // Intercepted by the stdio loop, which owns the session's
            // accumulated accounting; a raw dispatcher has no metrics to
            // report. Reached only by a caller that bypasses the loop.
            writer
                .borrow_mut()
                .write_all(b"cost requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::ProviderSetup => {
            writer
                .borrow_mut()
                .write_all(
                    b"provider setup requires the interactive TUI input loop\n",
                )
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::ProviderClear => {
            writer
                .borrow_mut()
                .write_all(b"provider clear requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::New => {
            writer
                .borrow_mut()
                .write_all(b"new conversation requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Clear => {
            writer
                .borrow_mut()
                .write_all(b"clear conversation requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::SkillUsage(name) => {
            let rendered =
                sanitize_for_display(&format!("usage: /{name} <task>\n"));
            writer
                .borrow_mut()
                .write_all(rendered.as_bytes())
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::Skill { .. } => {
            writer
                .borrow_mut()
                .write_all(b"skill invocation requires the session loop\n")
                .map_err(InteractiveError::Io)?;
        }
        SlashCommand::PermissionsShow
        | SlashCommand::PermissionsDefault
        | SlashCommand::PermissionsFullAccess
        | SlashCommand::PermissionsRead(_)
        | SlashCommand::PermissionsWrite(_)
        | SlashCommand::PermissionsResetWhitelist => {
            writer
                .borrow_mut()
                .write_all(b"permissions require the session loop\n")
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
