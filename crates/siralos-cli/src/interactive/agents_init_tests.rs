//! Focused `/init` tests: isolated draft pass, verification, and frontends.

use super::agents_init::{
    InitReviewAction, MAX_AGENTS_DRAFT_LINES, MAX_AGENTS_INIT_BYTES,
    apply_init_review_key, classify_init_review_key, init_review_scroll_limit,
    normalize_draft, preview_document,
};
use super::model::ScriptedProvider;
use super::session::compose_session_with_provider_for_test;
use super::stdio::run_init_command;
use super::{InteractiveOptions, SlashCommand};
use crate::session_worker::{WorkerCommand, WorkerEvent, WorkerSession};
use siralos_core::provider::{
    ConversationItem, ModelEvent, ProviderEvent, ToolCallInput,
    ToolExecutionResult,
};
use siralos_core::tool::{ApprovalMode, PermissionMode};
use std::cell::RefCell;
use std::fs::{create_dir, read, remove_dir_all, remove_file, write};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

fn temporary_directory(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("siralos-init-{label}-{nonce}"));
    create_dir(&path).expect("temporary directory");
    path
}

fn test_config(root: &Path) -> PathBuf {
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("siralos-init-config-{name}.json"))
}

fn options<'a>(
    root: &'a Path,
    config: &'a Path,
    permission_mode: PermissionMode,
) -> InteractiveOptions<'a> {
    InteractiveOptions {
        config_path: Some(config),
        workspace_root: Some(root),
        approval_mode: ApprovalMode::Manual,
        permission_mode,
        read_whitelist: &[],
        write_whitelist: &[],
        enabled_local_plugins: &[],
    }
}

fn answer(text: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::Event(ModelEvent::TextDelta { text: text.to_owned() }),
        ProviderEvent::Event(ModelEvent::Completed),
    ]
}

fn tool_call(
    call_id: &str,
    tool_name: &str,
    input: serde_json::Value,
) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::ToolCall {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        input: ToolCallInput::from_value(input),
    })
}

fn mutation_temps(root: &Path) -> Vec<PathBuf> {
    let prefix = siralos_adapters::workspace::fs::MUTATION_TEMP_PREFIX;
    std::fs::read_dir(root)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(prefix))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn draft_uses_isolated_history_and_read_only_tools_then_confirms_replace() {
    let root = temporary_directory("draft");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    write(root.join("AGENTS.md"), "OLD GUIDE\n").expect("old");
    write(root.join("README.md"), "# Demo\n").expect("readme");
    let provider = ScriptedProvider::new(vec![
        answer("prior answer"),
        answer("# New guide\n\nRun tests.\n"),
    ]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            WorkerSession::send_prompt(&mut session, "PRIOR-SECRET")
                .expect("prompt");
            while WorkerSession::poll_event(&mut session).is_some() {}
            WorkerSession::turn_settled(&mut session);
            let raw_before = session.application.history().to_vec();
            let (preview_id, content, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session).expect("draft");
            assert!(replaces_existing);
            assert_eq!(content, "# New guide\n\nRun tests.\n");
            assert_eq!(session.application.history(), raw_before.as_slice());
            assert_eq!(
                read(root.join("AGENTS.md")).expect("old read"),
                b"OLD GUIDE\n"
            );
            {
                let captured = requests.borrow();
                assert_eq!(captured.len(), 2);
                let draft_request = &captured[1];
                let mut names: Vec<&str> = draft_request
                    .tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect();
                names.sort_unstable();
                assert_eq!(names, vec!["list", "read", "search"]);
                assert_eq!(draft_request.messages.len(), 1);
                assert!(matches!(
                    &draft_request.messages[0],
                    ConversationItem::UserMessage { content }
                        if content
                            == "Draft this repository's root AGENTS.md now."
                ));
                let system = draft_request.system.as_deref().unwrap_or("");
                assert!(system.contains("drafting the root AGENTS.md"));
                for forbidden in ["PRIOR-SECRET", "OLD GUIDE", "prior answer"]
                {
                    assert!(!system.contains(forbidden), "{system}");
                    assert!(
                        !format!("{:?}", draft_request.messages)
                            .contains(forbidden),
                        "the draft request leaked {forbidden}"
                    );
                }
            }
            let wrong = WorkerSession::confirm_agents_file(
                &mut session,
                preview_id + 1,
            )
            .expect_err("a wrong preview id must be refused");
            assert!(
                wrong.contains("no longer awaiting confirmation"),
                "{wrong}"
            );
            assert_eq!(
                read(root.join("AGENTS.md")).expect("old read"),
                b"OLD GUIDE\n"
            );
            let report =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect("confirm");
            assert!(report.contains("Replaced AGENTS.md"), "{report}");
            assert!(report.contains("Restart Siralos"), "{report}");
            assert_eq!(
                read(root.join("AGENTS.md")).expect("new read"),
                content.as_bytes()
            );
            let repeat =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect_err("a preview is one-shot");
            assert!(
                repeat.contains("no AGENTS.md draft awaiting confirmation"),
                "{repeat}"
            );
            assert!(mutation_temps(&root).is_empty());
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn draft_tools_ignore_full_access_and_protected_paths() {
    let root = temporary_directory("draft-restricted");
    let outside = temporary_directory("draft-outside");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    write(root.join("AGENTS.md"), "PROTECTED-EXISTING-MARKER\n")
        .expect("protected guide");
    let outside_file = outside.join("outside.txt");
    write(&outside_file, "OUTSIDE-SECRET-MARKER\n").expect("outside");
    let first_turn = vec![
        tool_call(
            "call_read",
            "read",
            serde_json::json!({"path": "AGENTS.md"}),
        ),
        tool_call(
            "call_out",
            "read",
            serde_json::json!({"path": outside_file.to_string_lossy()}),
        ),
        tool_call(
            "call_write",
            "write",
            serde_json::json!({
                "path": "AGENTS.md",
                "content": "HIJACK\n"
            }),
        ),
        ProviderEvent::Event(ModelEvent::Completed),
    ];
    let provider =
        ScriptedProvider::new(vec![first_turn, answer("# Guide\n")]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::FullAccess),
        provider,
        |mut session| {
            let (_, _, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session)
                    .expect("draft");
            assert!(replaces_existing);
            let captured = requests.borrow();
            assert_eq!(captured.len(), 2);
            for request in captured.iter() {
                let mut names: Vec<&str> = request
                    .tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect();
                names.sort_unstable();
                assert_eq!(names, vec!["list", "read", "search"]);
                let surface = format!(
                    "{:?}{:?}",
                    request.system, request.messages
                );
                assert!(!surface.contains("PROTECTED-EXISTING-MARKER"));
                assert!(!surface.contains("OUTSIDE-SECRET-MARKER"));
            }
            let results: Vec<_> = captured[1]
                .messages
                .iter()
                .filter_map(|item| match item {
                    ConversationItem::ToolResult { result, .. } => {
                        Some(result.clone())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 3);
            assert!(
                results.iter().all(|result| !matches!(
                    result,
                    ToolExecutionResult::Success { .. }
                )),
                "both out-of-policy reads and the unregistered write must be refused: {results:?}"
            );
            assert_eq!(
                read(root.join("AGENTS.md")).expect("protected guide"),
                b"PROTECTED-EXISTING-MARKER\n"
            );
            assert_eq!(
                read(&outside_file).expect("outside"),
                b"OUTSIDE-SECRET-MARKER\n"
            );
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
    let _ = remove_dir_all(&outside);
}

#[test]
fn stale_targets_are_refused_without_partial_writes() {
    let root = temporary_directory("stale");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let provider = ScriptedProvider::new(vec![answer("# Fresh\n")]);
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let (preview_id, _, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session).expect("draft");
            assert!(!replaces_existing);
            assert!(!root.join("AGENTS.md").exists());
            write(root.join("AGENTS.md"), "RACER\n").expect("race");
            let error =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect_err("changed target must refuse");
            assert!(error.contains("changed after the preview"), "{error}");
            assert_eq!(
                read(root.join("AGENTS.md")).expect("raced file"),
                b"RACER\n"
            );
            assert!(mutation_temps(&root).is_empty());
            assert!(
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .is_err(),
                "the refused confirmation consumes the preview"
            );
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn non_regular_targets_are_refused_before_any_provider_call() {
    let root = temporary_directory("directory-target");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    create_dir(root.join("AGENTS.md")).expect("directory target");
    let provider = ScriptedProvider::new(vec![answer("# Unused\n")]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let error = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a directory target must refuse");
            assert!(error.contains("must be a regular file"), "{error}");
        },
    )
    .expect("compose");
    assert!(requests.borrow().is_empty(), "no provider draft was requested");
    assert!(root.join("AGENTS.md").is_dir());
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn symlinked_agents_is_refused_when_the_platform_allows_symlinks() {
    let root = temporary_directory("symlink-target");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let referent = root.join("real-guide.md");
    write(&referent, "REFERENT\n").expect("referent");
    let target = root.join("AGENTS.md");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&referent, &target).is_ok();
    #[cfg(windows)]
    let linked =
        std::os::windows::fs::symlink_file(&referent, &target).is_ok();
    if !linked {
        let _ = remove_file(&config);
        let _ = remove_dir_all(&root);
        return;
    }
    let provider = ScriptedProvider::new(vec![answer("# Unused\n")]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let error = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a symlink target must refuse");
            assert!(error.contains("must be a regular file"), "{error}");
        },
    )
    .expect("compose");
    assert!(requests.borrow().is_empty());
    assert_eq!(read(&referent).expect("referent"), b"REFERENT\n");
    assert!(
        std::fs::symlink_metadata(&target)
            .expect("target metadata")
            .file_type()
            .is_symlink()
    );
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn init_is_idle_only_and_observes_cancel_before_calling_the_provider() {
    let root = temporary_directory("cancel");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let provider = ScriptedProvider::new(vec![
        answer("prior answer"),
        answer("# Unused\n"),
    ]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            WorkerSession::send_prompt(&mut session, "busy").expect("prompt");
            let busy = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a live turn must refuse /init");
            assert!(busy.contains("already responding"), "{busy}");
            assert!(requests.borrow().is_empty());
            while WorkerSession::poll_event(&mut session).is_some() {}
            WorkerSession::turn_settled(&mut session);
            session.set_external_cancel_flag(Arc::new(AtomicBool::new(true)));
            let cancelled = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a cancelled draft must refuse");
            assert!(cancelled.contains("cancelled"), "{cancelled}");
            assert_eq!(requests.borrow().len(), 1);
            assert!(!root.join("AGENTS.md").exists());
            assert!(
                WorkerSession::confirm_agents_file(&mut session, 1).is_err()
            );
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn init_normalization_enforces_bounds_and_sanitizes_controls() {
    assert!(normalize_draft("   \n").is_err());
    assert_eq!(
        normalize_draft("```markdown\n# Guide\n\nText\n```").expect("fence"),
        "# Guide\n\nText\n"
    );
    assert_eq!(
        normalize_draft("\u{1b}[31m# Guide\u{1b}[0m\r\n\r\nRun.\r\n")
            .expect("sanitized"),
        "# Guide\n\nRun.\n"
    );
    assert_eq!(
        normalize_draft("# Guide\n\u{0001}note\n").expect("caret"),
        "# Guide\n^Anote\n"
    );
    let exact = "a".repeat(MAX_AGENTS_INIT_BYTES);
    let accepted = normalize_draft(&exact).expect("exact byte bound");
    assert_eq!(accepted.len(), MAX_AGENTS_INIT_BYTES);
    assert!(!accepted.ends_with('\n'));
    // Display adds only its own header; it never alters the draft bytes, so
    // preview and written content agree even at the exact byte bound.
    let preview = preview_document(&accepted, false);
    assert!(preview.ends_with(&accepted));
    assert_eq!(
        preview,
        format!(
            "AGENTS.md draft (creates the root AGENTS.md after confirmation):\n\n{accepted}"
        )
    );
    let oversized = "a".repeat(MAX_AGENTS_INIT_BYTES + 1);
    assert!(normalize_draft(&oversized).is_err());
    let too_many_lines = "x\n".repeat(MAX_AGENTS_DRAFT_LINES + 1);
    let error = normalize_draft(&too_many_lines).expect_err("line bound");
    assert!(error.contains("line preview bound"), "{error}");
}

#[test]
fn init_review_keys_require_explicit_yes_or_no_and_allow_scrolling() {
    use super::agents_init::InitReviewKey;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(
        classify_init_review_key(key(KeyCode::Char('y'))),
        InitReviewKey::Approve
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Char('Y'))),
        InitReviewKey::Approve
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Char('n'))),
        InitReviewKey::Deny
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Char('N'))),
        InitReviewKey::Deny
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Esc)),
        InitReviewKey::Deny
    );
    for code in [
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
    ] {
        assert_eq!(classify_init_review_key(key(code)), InitReviewKey::Scroll);
    }
    assert_eq!(
        classify_init_review_key(KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL
        )),
        InitReviewKey::Ignore
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Enter)),
        InitReviewKey::Ignore
    );
    assert_eq!(
        classify_init_review_key(key(KeyCode::Char('x'))),
        InitReviewKey::Ignore
    );
}

#[derive(Clone, Default)]
struct SharedOutput(Rc<RefCell<Vec<u8>>>);

impl Write for SharedOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn stdio_init_shows_complete_sanitized_draft_and_writes_only_on_y() {
    let root = temporary_directory("stdio");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let provider = ScriptedProvider::new(vec![
        answer("\u{1b}[31m# First\u{1b}[0m\n"),
        answer("# Second\n"),
    ]);
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let reader =
                Rc::new(RefCell::new(Cursor::new(b"y\nn\n".to_vec())));
            let writer = Rc::new(RefCell::new(SharedOutput::default()));
            run_init_command(&mut session, &reader, &writer)
                .expect("approved draft");
            let first = String::from_utf8(writer.borrow().0.borrow().clone())
                .expect("utf8");
            assert!(first.contains("# First"), "{first}");
            assert!(first.contains("creates the root AGENTS.md"), "{first}");
            assert!(first.contains("Write this AGENTS.md? (y/N)"), "{first}");
            assert!(first.contains("Wrote AGENTS.md"), "{first}");
            assert!(!first.contains('\u{1b}'));
            assert_eq!(
                read(root.join("AGENTS.md")).expect("written"),
                b"# First\n"
            );
            writer.borrow().0.borrow_mut().clear();
            run_init_command(&mut session, &reader, &writer)
                .expect("declined draft");
            let second = String::from_utf8(writer.borrow().0.borrow().clone())
                .expect("utf8");
            assert!(second.contains("# Second"), "{second}");
            assert!(
                second.contains("will be replaced after confirmation"),
                "{second}"
            );
            assert!(second.contains("AGENTS.md not written."), "{second}");
            assert_eq!(
                read(root.join("AGENTS.md")).expect("kept"),
                b"# First\n"
            );
            assert!(
                WorkerSession::confirm_agents_file(&mut session, 2).is_err(),
                "a declined preview is discarded"
            );
            assert!(session.application.history().is_empty());
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn tui_init_prints_the_complete_draft_and_waits_for_review() {
    use super::dispatch_tui_command;
    use crate::tui::{TuiSink, TuiState};
    let root = temporary_directory("tui");
    let state = Rc::new(RefCell::new(TuiState::new()));
    let mut sink = TuiSink::new(Rc::clone(&state));
    let pane = Rc::new(RefCell::new(None));
    let scripted = crate::session_worker::worker_source_tests::scripted();
    let mut worker = scripted.source;
    let content = format!("# Guide\n\n{}", "body\n".repeat(120));
    scripted
        .events
        .send(WorkerEvent::InitDraft {
            preview_id: 9,
            content: content.clone(),
            replaces_existing: true,
        })
        .expect("queued draft");
    let mut progress = || false;
    let mut reasoning = |_text: &str| {};
    let exit = dispatch_tui_command(
        &SlashCommand::Init,
        &root,
        &test_config(&root),
        &state,
        &mut sink,
        &mut worker,
        &pane,
        &mut progress,
        &mut reasoning,
    )
    .expect("dispatch");
    assert!(!exit);
    assert_eq!(scripted.commands.try_recv(), Ok(WorkerCommand::InitDraft));
    assert_eq!(state.borrow().init_confirmation, Some(9));
    let transcript = state.borrow().transcript_lines.join("\n");
    assert!(transcript.contains("# Guide"), "{transcript}");
    assert_eq!(
        transcript.lines().filter(|line| *line == "body").count(),
        120,
        "the complete draft is present, not a truncated preview"
    );
    assert!(transcript.contains("will be replaced after confirmation"));
    assert!(transcript.contains("Type y to write AGENTS.md"));
    assert!(
        state.borrow().init_preview_text.contains(&content),
        "the exact preview is retained for wrap-aware scrolling"
    );
    assert!(state.borrow().input.is_empty());
    assert!(state.borrow().pending_approval.is_none());
    let _ = remove_dir_all(&root);
}

#[test]
fn review_scrolling_reaches_wrapped_draft_top_and_only_y_approves() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = super::TuiState::new();
    state.init_confirmation = Some(42);
    let long = "x".repeat(4096);
    state.init_preview_text = format!("header\n\n{long}\n\nhint\n");
    let width = 20u16;
    let height = 15u16;
    let entry_limit = state.max_scroll(height);
    let row_limit = init_review_scroll_limit(&state, width, height);
    assert!(
        row_limit > entry_limit,
        "wrapped rows ({row_limit}) need more scroll than entries ({entry_limit})"
    );
    for _ in 0..1000 {
        assert_eq!(
            apply_init_review_key(
                &mut state,
                key(KeyCode::PageUp),
                width,
                height,
            ),
            None
        );
    }
    assert_eq!(
        state.scroll_offset, row_limit,
        "the top of a long wrapped draft is reachable"
    );
    assert_eq!(
        state.init_confirmation,
        Some(42),
        "scrolling never answers the review"
    );
    state.input = "operator text".to_owned();
    assert_eq!(
        apply_init_review_key(
            &mut state,
            key(KeyCode::Char('x')),
            width,
            height,
        ),
        None
    );
    assert_eq!(state.init_confirmation, Some(42));
    assert_eq!(state.input, "operator text");
    assert_eq!(
        apply_init_review_key(
            &mut state,
            key(KeyCode::Char('y')),
            width,
            height,
        ),
        Some(InitReviewAction::Approve(42))
    );
    assert!(state.init_confirmation.is_none());
    assert!(state.init_preview_text.is_empty());
    assert!(state.input.is_empty());
    assert_eq!(state.scroll_offset, 0);

    let mut denied = super::TuiState::new();
    denied.init_confirmation = Some(43);
    denied.init_preview_text = "draft\n".to_owned();
    assert_eq!(
        apply_init_review_key(
            &mut denied,
            key(KeyCode::Char('n')),
            width,
            height,
        ),
        Some(InitReviewAction::Deny(43))
    );
    assert!(denied.init_confirmation.is_none());
    assert!(
        apply_init_review_key(
            &mut denied,
            key(KeyCode::Char('y')),
            width,
            height,
        )
        .is_none(),
        "a second key cannot answer a cleared review"
    );
}

#[test]
fn existing_target_changes_after_preview_are_refused() {
    // Existing file changed after the preview.
    let root = temporary_directory("stale-modified");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    write(root.join("AGENTS.md"), "ORIGINAL\n").expect("original");
    let provider = ScriptedProvider::new(vec![answer("# Replacement\n")]);
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let (preview_id, _, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session).expect("draft");
            assert!(replaces_existing);
            write(root.join("AGENTS.md"), "MODIFIED\n").expect("modify");
            let error =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect_err("modified target must refuse");
            assert!(error.contains("changed after the preview"), "{error}");
            assert_eq!(
                read(root.join("AGENTS.md")).expect("modified"),
                b"MODIFIED\n"
            );
            assert!(mutation_temps(&root).is_empty());
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);

    // Existing file removed after the preview.
    let root = temporary_directory("stale-removed");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    write(root.join("AGENTS.md"), "ORIGINAL\n").expect("original");
    let provider = ScriptedProvider::new(vec![answer("# Replacement\n")]);
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let (preview_id, _, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session).expect("draft");
            assert!(replaces_existing);
            remove_file(root.join("AGENTS.md")).expect("remove");
            let error =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect_err("removed target must refuse");
            assert!(error.contains("changed after the preview"), "{error}");
            assert!(!root.join("AGENTS.md").exists());
            assert!(mutation_temps(&root).is_empty());
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);

    // A directory planted at the target after an absent preview.
    let root = temporary_directory("stale-directory");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let provider = ScriptedProvider::new(vec![answer("# Replacement\n")]);
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let (preview_id, _, replaces_existing) =
                WorkerSession::draft_agents_file(&mut session).expect("draft");
            assert!(!replaces_existing);
            create_dir(root.join("AGENTS.md")).expect("directory");
            let error =
                WorkerSession::confirm_agents_file(&mut session, preview_id)
                    .expect_err("directory target must refuse");
            assert!(error.contains("must be a regular file"), "{error}");
            assert!(root.join("AGENTS.md").is_dir());
            assert!(mutation_temps(&root).is_empty());
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn provider_failure_leaves_no_pending_draft_or_file() {
    let root = temporary_directory("provider-failure");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let provider = ScriptedProvider::new(vec![vec![ProviderEvent::Failed(
        "draft provider down".to_owned(),
    )]]);
    let requests = provider.requests();
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            let error = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a provider failure must not yield a draft");
            assert!(error.contains("AGENTS.md drafting failed"), "{error}");
            assert!(error.contains("draft provider down"), "{error}");
            assert_eq!(requests.borrow().len(), 1);
            assert!(!root.join("AGENTS.md").exists());
            assert!(
                WorkerSession::confirm_agents_file(&mut session, 1).is_err(),
                "a failed draft leaves no preview to confirm"
            );
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}

#[test]
fn cancellation_during_the_draft_discards_its_result() {
    use std::sync::atomic::Ordering;
    let root = temporary_directory("draft-cancel");
    let config = test_config(&root);
    write(&config, "{}").expect("config");
    let cancel = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&cancel);
    let provider = ScriptedProvider::new(Vec::new()).with_responder(Box::new(
        move |_request| {
            trigger.store(true, Ordering::SeqCst);
            answer("# Late draft\n")
        },
    ));
    compose_session_with_provider_for_test(
        options(&root, &config, PermissionMode::Default),
        provider,
        |mut session| {
            session.set_external_cancel_flag(Arc::clone(&cancel));
            let error = WorkerSession::draft_agents_file(&mut session)
                .expect_err("a cancel set while drafting must refuse");
            assert!(error.contains("cancelled"), "{error}");
            assert!(!root.join("AGENTS.md").exists());
            assert!(
                WorkerSession::confirm_agents_file(&mut session, 1).is_err(),
                "a cancelled draft leaves no preview to confirm"
            );
        },
    )
    .expect("compose");
    let _ = remove_file(&config);
    let _ = remove_dir_all(&root);
}
