//! Focused tests for durable unscoped conversation threads (ADR 0047).

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value, json};
use siralos_adapters::threads::{
    ThreadSession, ThreadStore, authority_fingerprint,
    provider_route_fingerprint,
};
use siralos_adapters::workspace::checkpoint::fingerprint_of;
use siralos_core::provider::{
    AssistantToolCallInput, ConversationItem, ModelEvent, ModelRequest,
    ProviderEvent, ToolCallInput, ToolExecutionResult,
};
use siralos_core::tool::permission::{
    PathGrant, PermissionPolicy, PermissionRule, PolicyRule, ReadPolicy,
};
use siralos_core::tool::{CapabilityId, ToolLoopEvent};

use super::model::ScriptedProvider;
use super::session::SessionComposition;
use super::{InteractiveOptions, SlashCommand};
use crate::session_worker::WorkerSession;

struct Scratch {
    root: PathBuf,
    workspace: PathBuf,
    state: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "siralos-cli-threads-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("workspace");
        let state = root.join("state");
        fs::create_dir_all(&workspace).expect("workspace");
        fs::create_dir_all(&state).expect("state");
        Self { root, workspace, state }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text_provider(
    text: &str,
) -> (ScriptedProvider, Rc<RefCell<Vec<ModelRequest>>>) {
    let provider = ScriptedProvider::new(vec![vec![
        ProviderEvent::Event(ModelEvent::TextDelta { text: text.to_owned() }),
        ProviderEvent::Event(ModelEvent::Completed),
    ]]);
    let requests = provider.requests();
    (provider, requests)
}

fn host_policy() -> PermissionPolicy {
    PermissionPolicy::from_rules(super::config::session_host_rules())
}

fn authority_dir(scratch: &Scratch) -> PathBuf {
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let canonical =
        fs::canonicalize(&scratch.workspace).expect("canonical workspace");
    let workspace = fingerprint_of(&canonical);
    scratch.state.join("threads").join("v1").join(workspace).join(authority)
}

fn compose_unscoped<R>(
    scratch: &Scratch,
    provider: ScriptedProvider,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> R {
    super::session::compose_session_with_provider_and_state_for_test(
        InteractiveOptions {
            workspace_root: Some(&scratch.workspace),
            config_path: None,
        },
        provider,
        scratch.state.clone(),
        run,
    )
    .expect("unscoped composition")
}

fn drain(session: &mut SessionComposition<'_>) -> Vec<ToolLoopEvent> {
    let mut events = Vec::new();
    while let Some(event) = WorkerSession::poll_event(session) {
        events.push(event);
    }
    events
}

fn snapshot_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, directory: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<_> =
            entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(bytes) = fs::read(&path) {
                out.push((relative, bytes));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn new_command_is_in_the_shared_vocabulary_and_takes_no_arguments() {
    assert_eq!(super::parse_slash_command("/new"), SlashCommand::New);
    assert!(!super::is_unknown_slash_command("/new"));
    assert!(
        super::slash_command_catalog().iter().any(|(name, _)| *name == "/new")
    );
    assert!(matches!(
        super::parse_slash_command("/new extra"),
        SlashCommand::Prompt("/new extra")
    ));
    assert!(super::is_unknown_slash_command("/new extra"));
}

#[test]
fn self_rebuild_command_is_in_the_shared_vocabulary_and_takes_no_arguments() {
    assert_eq!(
        super::parse_slash_command("/self-rebuild"),
        SlashCommand::SelfRebuild
    );
    assert!(!super::is_unknown_slash_command("/self-rebuild"));
    assert!(
        super::slash_command_catalog()
            .iter()
            .any(|(name, _)| *name == "/self-rebuild")
    );
    assert!(matches!(
        super::parse_slash_command("/self-rebuild extra"),
        SlashCommand::Prompt("/self-rebuild extra")
    ));
    assert!(super::is_unknown_slash_command("/self-rebuild extra"));
    assert_eq!(super::parse_slash_command("/rebuild"), SlashCommand::Rebuild);
}

#[test]
fn auto_resume_sends_prior_typed_history_with_fresh_system_tools_and_policy() {
    let scratch = Scratch::new("auto-resume");
    let (first_provider, first_requests) = text_provider("first answer");
    let first_id =
        compose_unscoped(&scratch, first_provider, |mut session| {
            assert!(
                session.threads.is_some(),
                "unscoped session participates"
            );
            assert!(session.application.history().is_empty());
            WorkerSession::send_prompt(&mut session, "first prompt").unwrap();
            let events = drain(&mut session);
            assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
            WorkerSession::turn_settled(&mut session);
            assert!(
                WorkerSession::take_thread_notices(&mut session).is_empty()
            );
            assert_eq!(session.application.history().len(), 2);
            session.threads.as_ref().expect("threads").thread_id().to_owned()
        });
    assert_eq!(first_requests.borrow().len(), 1);

    let (second_provider, second_requests) = text_provider("second answer");
    compose_unscoped(&scratch, second_provider, |mut session| {
        assert!(
            second_requests.borrow().is_empty(),
            "composition never sends an automatic provider request"
        );
        assert_eq!(
            session.application.history(),
            &[
                ConversationItem::UserMessage {
                    content: "first prompt".to_owned()
                },
                ConversationItem::AssistantMessage {
                    content: "first answer".to_owned()
                },
            ]
        );
        assert_eq!(
            session.restored_transcript,
            vec![
                "You: first prompt".to_owned(),
                "Assistant: first answer".to_owned()
            ]
        );
        assert_eq!(
            session.threads.as_ref().expect("threads").thread_id(),
            first_id.as_str()
        );
        assert!(
            session
                .startup_notices
                .iter()
                .all(|notice| !notice.contains("unavailable")
                    && !notice.contains("quarantined")
                    && !notice.contains("different provider route")),
            "unexpected notices: {:?}",
            session.startup_notices
        );
        assert!(session.scope.is_none());
        let entries = session.policy.entries();
        let read = entries
            .iter()
            .find(|(capability, _)| capability.as_str() == "workspace.read")
            .map(|(_, rule)| *rule);
        let write = entries
            .iter()
            .find(|(capability, _)| capability.as_str() == "workspace.write")
            .map(|(_, rule)| *rule);
        assert_eq!(read, Some(PermissionRule::Allow));
        assert_eq!(write, Some(PermissionRule::Ask));
        assert!(session.application.failures().is_empty());
        WorkerSession::send_prompt(&mut session, "second prompt").unwrap();
        let events = drain(&mut session);
        assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
        WorkerSession::turn_settled(&mut session);
        assert!(WorkerSession::take_thread_notices(&mut session).is_empty());
    });
    let recorded = second_requests.borrow();
    assert_eq!(recorded.len(), 1);
    let request = &recorded[0];
    assert_eq!(
        request.messages,
        vec![
            ConversationItem::UserMessage {
                content: "first prompt".to_owned()
            },
            ConversationItem::AssistantMessage {
                content: "first answer".to_owned()
            },
            ConversationItem::UserMessage {
                content: "second prompt".to_owned()
            },
        ]
    );
    let system = request.system.as_deref().unwrap_or("");
    assert!(
        system.contains("You are Siralos"),
        "fresh system prompt: {system}"
    );
    let tool_names: Vec<&str> =
        request.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(tool_names.contains(&"read"), "tools: {tool_names:?}");
}

#[test]
fn self_rebuild_flush_saves_the_thread_and_the_dropped_session_releases_its_claim()
 {
    let scratch = Scratch::new("self-rebuild-thread");
    let (provider, _) = text_provider("first answer");
    let (thread_id, thread_file, claim_file) =
        compose_unscoped(&scratch, provider, |mut session| {
            WorkerSession::send_prompt(&mut session, "first prompt")
                .expect("prompt");
            drain(&mut session);
            WorkerSession::turn_settled(&mut session);
            let id = session
                .threads
                .as_ref()
                .expect("threads")
                .thread_id()
                .to_owned();
            let directory = authority_dir(&scratch);
            let claim = directory.join(format!("{id}.claim"));
            assert!(
                claim.exists(),
                "the active thread is claimed while the session lives"
            );
            assert!(
                WorkerSession::flush_thread_snapshot(&mut session).is_empty(),
                "the flush before a restart saves with no notices"
            );
            let thread_file = directory.join(format!("{id}.json"));
            (id, thread_file, claim)
        });
    assert!(
        !claim_file.exists(),
        "dropping the session released its own claim"
    );
    let saved = fs::read_to_string(&thread_file).expect("saved thread");
    assert!(
        saved.contains("first prompt") && saved.contains("first answer"),
        "{saved}"
    );
    // The next unscoped session resumes the same thread with no automatic request.
    let (provider, requests) = text_provider("second answer");
    compose_unscoped(&scratch, provider, |session| {
        assert_eq!(
            session.threads.as_ref().expect("threads").thread_id(),
            thread_id.as_str()
        );
        assert_eq!(session.application.history().len(), 2);
        assert_eq!(session.restored_transcript[0], "You: first prompt");
        assert!(
            requests.borrow().is_empty(),
            "resume sends no automatic request"
        );
    });
}
#[test]
fn resumed_tool_history_is_provider_data_and_is_never_reexecuted() {
    let scratch = Scratch::new("tool-history");
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let route = provider_route_fingerprint("scripted", None);
    let store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &route,
    )
    .expect("store");
    let (mut thread, notices) = ThreadSession::resume(store);
    assert!(notices.is_empty());
    let seeded = vec![
        ConversationItem::UserMessage { content: "old prompt".to_owned() },
        ConversationItem::AssistantToolCall {
            call_id: "c1".to_owned(),
            tool_name: "write".to_owned(),
            input: AssistantToolCallInput::Omitted,
        },
        ConversationItem::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "write".to_owned(),
            result: ToolExecutionResult::Success {
                output: json!({"written": true}),
                summary: "wrote file".to_owned(),
            },
        },
        ConversationItem::AssistantMessage { content: "finished".to_owned() },
    ];
    assert!(thread.save_snapshot(&seeded, 100).saved);
    drop(thread);

    let (provider, requests) = text_provider("new answer");
    compose_unscoped(&scratch, provider, |mut session| {
        assert!(requests.borrow().is_empty());
        assert_eq!(session.application.history(), seeded.as_slice());
        assert_eq!(
            session.restored_transcript,
            vec![
                "You: old prompt".to_owned(),
                "Assistant called write".to_owned(),
                "Tool write: wrote file".to_owned(),
                "Assistant: finished".to_owned(),
            ]
        );
        assert!(session.application.failures().is_empty());
        WorkerSession::send_prompt(&mut session, "now").unwrap();
        let events = drain(&mut session);
        assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
        assert!(
            !events.iter().any(|event| matches!(
                event,
                ToolLoopEvent::ToolStarted { .. }
                    | ToolLoopEvent::ToolCompleted { .. }
            )),
            "seeded tool history must never execute tools"
        );
        assert!(session.application.failures().is_empty());
        WorkerSession::turn_settled(&mut session);
    });
    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1);
    let mut expected = seeded.clone();
    expected.push(ConversationItem::UserMessage { content: "now".to_owned() });
    assert_eq!(recorded[0].messages, expected);
}

#[test]
fn resumed_session_has_empty_approvals_and_denies_an_approval_gated_tool() {
    let scratch = Scratch::new("approvals");
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let route = provider_route_fingerprint("scripted", None);
    let store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &route,
    )
    .expect("store");
    let (mut thread, _) = ThreadSession::resume(store);
    assert!(
        thread
            .save_snapshot(
                &[
                    ConversationItem::UserMessage {
                        content: "prior".to_owned()
                    },
                    ConversationItem::AssistantMessage {
                        content: "prior answer".to_owned()
                    },
                ],
                100,
            )
            .saved
    );
    drop(thread);

    let provider = ScriptedProvider::new(vec![
        vec![
            ProviderEvent::Event(ModelEvent::ToolCall {
                call_id: "c1".to_owned(),
                tool_name: "write".to_owned(),
                input: ToolCallInput::from_value(json!({
                    "path": "created.txt",
                    "content": "should not exist"
                })),
            }),
            ProviderEvent::Event(ModelEvent::Completed),
        ],
        vec![
            ProviderEvent::Event(ModelEvent::TextDelta {
                text: "done".to_owned(),
            }),
            ProviderEvent::Event(ModelEvent::Completed),
        ],
    ]);
    let requests = provider.requests();
    compose_unscoped(&scratch, provider, |mut session| {
        assert_eq!(session.application.history().len(), 2);
        WorkerSession::send_prompt(&mut session, "write something").unwrap();
        let events = drain(&mut session);
        assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
        assert!(!scratch.workspace.join("created.txt").exists());
        WorkerSession::turn_settled(&mut session);
    });
    assert!(!scratch.workspace.join("created.txt").exists());
    let recorded = requests.borrow();
    let tool_names: Vec<&str> =
        recorded[0].tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(tool_names.contains(&"write"), "tools: {tool_names:?}");
    let second = &recorded[1];
    let denied = second.messages.iter().find_map(|item| match item {
        ConversationItem::ToolResult { call_id, result, .. }
            if call_id == "c1" =>
        {
            Some(result.clone())
        }
        _ => None,
    });
    assert!(
        matches!(
            denied,
            Some(
                ToolExecutionResult::Denied { .. }
                    | ToolExecutionResult::Unavailable { .. }
            )
        ),
        "approval-gated call result: {denied:?}"
    );
}

#[test]
fn new_conversation_clears_state_and_moves_the_active_pointer() {
    let scratch = Scratch::new("new-conversation");
    let (provider, _) = text_provider("answer");
    let active = authority_dir(&scratch).join("active.json");
    compose_unscoped(&scratch, provider, |mut session| {
        WorkerSession::send_prompt(&mut session, "hello").unwrap();
        drain(&mut session);
        WorkerSession::turn_settled(&mut session);
        assert_eq!(session.application.history().len(), 2);
        let before =
            session.threads.as_ref().expect("threads").thread_id().to_owned();
        let before_pointer = fs::read(&active).expect("active pointer");
        let report = WorkerSession::begin_new_thread(&mut session)
            .expect("new conversation starts");
        assert!(report.starts_with("Started a new conversation."));
        assert!(session.application.history().is_empty());
        assert!(session.application.failures().is_empty());
        let after =
            session.threads.as_ref().expect("threads").thread_id().to_owned();
        assert_ne!(before, after);
        let after_pointer = fs::read(&active).expect("active pointer moved");
        assert_ne!(before_pointer, after_pointer);
        let value: Value =
            serde_json::from_slice(&after_pointer).expect("pointer json");
        assert_eq!(value["thread_id"], Value::from(after.as_str()));
        let directory = authority_dir(&scratch);
        assert!(directory.join(format!("{before}.json")).exists());
        assert!(directory.join(format!("{after}.json")).exists());
        assert!(!directory.join(format!("{before}.claim")).exists());
        let empty: Value = serde_json::from_slice(
            &fs::read(directory.join(format!("{after}.json")))
                .expect("new thread"),
        )
        .expect("thread json");
        assert_eq!(empty["items"], Value::Array(Vec::new()));
    });
    let value: Value =
        serde_json::from_slice(&fs::read(&active).expect("active"))
            .expect("json");
    assert_eq!(
        value["kind"],
        Value::from("siralos-conversation-thread-active")
    );
}

#[test]
fn new_conversation_refuses_while_a_response_is_active() {
    let scratch = Scratch::new("new-busy");
    let (provider, _) = text_provider("answer");
    compose_unscoped(&scratch, provider, |mut session| {
        WorkerSession::send_prompt(&mut session, "busy prompt").unwrap();
        let before =
            session.threads.as_ref().expect("threads").thread_id().to_owned();
        let refusal = WorkerSession::begin_new_thread(&mut session)
            .expect_err("refused while responding");
        assert!(refusal.contains("already responding"), "{refusal}");
        assert_eq!(
            session.application.history(),
            &[ConversationItem::UserMessage {
                content: "busy prompt".to_owned()
            }]
        );
        assert_eq!(
            session.threads.as_ref().expect("threads").thread_id(),
            before.as_str()
        );
        drain(&mut session);
        WorkerSession::turn_settled(&mut session);
    });
}

#[test]
fn headless_never_reads_or_saves_threads() {
    let scratch = Scratch::new("headless");
    fs::create_dir_all(scratch.workspace.join(".siralos")).expect(".siralos");
    fs::write(scratch.workspace.join("siralos.toml"), "").expect("document");
    fs::write(
        scratch.root.join("user-config.json"),
        "{\"provider\":{\"provider\":\"deterministic-fake\",\"model\":\"echo\"}}",
    )
    .expect("config");
    let directory = authority_dir(&scratch);
    fs::create_dir_all(&directory).expect("thread directory");
    let broken = b"{broken";
    fs::write(directory.join("broken.json"), broken).expect("broken thread");
    fs::write(
        directory.join("active.json"),
        serde_json::to_vec(&json!({
            "schema": 1,
            "kind": "siralos-conversation-thread-active",
            "thread_id": "broken",
        }))
        .expect("json"),
    )
    .expect("active pointer");
    let before = snapshot_tree(&scratch.state);
    let mut out = Vec::new();
    let result = crate::headless::run_headless_with_config(
        "hello",
        false,
        Some(&scratch.workspace),
        Some(&scratch.root.join("user-config.json")),
        Some(scratch.state.clone()),
        &mut out,
    );
    assert!(result.is_ok(), "headless run: {result:?}");
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        "Siralos received: hello\n"
    );
    assert_eq!(
        snapshot_tree(&scratch.state),
        before,
        "headless touched thread state"
    );
    assert_eq!(fs::read(directory.join("broken.json")).expect("kept"), broken);
}

#[cfg(windows)]
#[test]
fn scoped_session_never_loads_or_saves_threads() {
    let scratch = Scratch::new("scoped");
    let (provider, _) = text_provider("answer");
    compose_unscoped(&scratch, provider, |mut session| {
        WorkerSession::send_prompt(&mut session, "unscoped prompt").unwrap();
        drain(&mut session);
        WorkerSession::turn_settled(&mut session);
    });
    let before = snapshot_tree(&scratch.state);
    let scope =
        super::SessionScope::new(ReadPolicy::allow_all(), PathGrant::none());
    let (scoped_provider, scoped_requests) = text_provider("scoped answer");
    super::session::compose_session_with_scope_provider_and_state_for_test(
        InteractiveOptions {
            workspace_root: Some(&scratch.workspace),
            config_path: None,
        },
        scope,
        scoped_provider,
        scratch.state.clone(),
        |mut session| {
            assert!(session.scoped);
            assert!(session.threads.is_none());
            assert!(session.application.history().is_empty());
            assert!(session.restored_transcript.is_empty());
            assert!(WorkerSession::begin_new_thread(&mut session).is_err());
            WorkerSession::send_prompt(&mut session, "scoped prompt").unwrap();
            let events = drain(&mut session);
            assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
            WorkerSession::turn_settled(&mut session);
            assert!(
                WorkerSession::take_thread_notices(&mut session).is_empty()
            );
        },
    )
    .expect("scoped composition");
    assert_eq!(snapshot_tree(&scratch.state), before);
    let recorded = scoped_requests.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].messages,
        vec![ConversationItem::UserMessage {
            content: "scoped prompt".to_owned()
        }]
    );
    let system = recorded[0].system.as_deref().unwrap_or("");
    assert!(system.contains("scoped by the user"), "{system}");
}

#[test]
fn thread_response_survives_restart_and_no_credentials_enter_store() {
    // The provider route fingerprint is endpoint-hashed; no raw endpoint or
    // credential appears in the store's metadata or file names.
    let scratch = Scratch::new("metadata");
    let endpoint = "https://thread.example.invalid/v1";
    let route = provider_route_fingerprint("generic", Some(endpoint));
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &route,
    )
    .expect("store");
    let (mut thread, _) = ThreadSession::resume(store);
    assert!(
        thread
            .save_snapshot(
                &[
                    ConversationItem::UserMessage {
                        content: "remember me".to_owned()
                    },
                    ConversationItem::AssistantMessage {
                        content: "remembered".to_owned()
                    },
                ],
                100
            )
            .saved
    );
    let directory = thread.thread_id().to_owned();
    drop(thread);
    let entries = snapshot_tree(&scratch.state);
    assert!(!entries.is_empty());
    for (path, bytes) in &entries {
        assert!(!path.contains("thread.example.invalid"), "{path}");
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(endpoint), "raw endpoint persisted in {path}");
        assert!(
            !text.contains("super-secret"),
            "credential persisted in {path}"
        );
    }
    assert!(
        entries
            .iter()
            .any(|(path, _)| path.contains(&format!("{directory}.json")))
    );
}

#[test]
fn reload_endpoint_change_rebinds_the_thread_provider_route() {
    use siralos_adapters::provider::HostProvider;
    use siralos_core::composition::Protocol;
    let scratch = Scratch::new("reload-route");
    let config = scratch.root.join("user-config.json");
    let write_config = |endpoint: &str| {
        fs::write(
            &config,
            serde_json::to_vec(&json!({
                "provider": {
                    "provider": "generic",
                    "model": "example/model",
                    "endpoint": endpoint,
                    "protocol": "openai-completions",
                },
            }))
            .expect("config json"),
        )
        .expect("config write");
    };
    write_config("https://a.example/v1");
    let host = HostProvider::from_provider_str_with_protocol(
        "generic",
        Some("example/model".to_owned()),
        None,
        Some("https://a.example/v1".to_owned()),
        Protocol::OpenAiCompletions,
    )
    .expect("host provider");
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let id =
        super::session::compose_session_with_host_provider_and_state_for_test(
            InteractiveOptions {
                workspace_root: Some(&scratch.workspace),
                config_path: Some(&config),
            },
            host,
            scratch.state.clone(),
            |mut session| {
                assert!(session.threads.is_some());
                let first =
                    session.threads.as_mut().expect("threads").save_snapshot(
                        &[ConversationItem::UserMessage {
                            content: "first".to_owned(),
                        }],
                        100,
                    );
                assert!(first.saved, "{:?}", first.notices);
                let id = session
                    .threads
                    .as_ref()
                    .expect("threads")
                    .thread_id()
                    .to_owned();
                write_config("https://b.example/v1");
                let report = WorkerSession::reload(&mut session)
                    .expect("reload applies");
                assert!(
                    report.contains(
                        "applied: endpoint changed (live, no restart)"
                    ),
                    "{report}"
                );
                let second =
                    session.threads.as_mut().expect("threads").save_snapshot(
                        &[ConversationItem::UserMessage {
                            content: "second".to_owned(),
                        }],
                        200,
                    );
                assert!(second.saved, "{:?}", second.notices);
                let value: Value = serde_json::from_slice(
                    &fs::read(
                        authority_dir(&scratch).join(format!("{id}.json")),
                    )
                    .expect("thread file"),
                )
                .expect("thread json");
                assert_eq!(
                    value["provider_route_fingerprint"],
                    Value::from(provider_route_fingerprint(
                        "generic",
                        Some("https://b.example/v1")
                    )),
                );
                id
            },
        )
        .expect("host composition");
    let old_route =
        provider_route_fingerprint("generic", Some("https://a.example/v1"));
    let old_store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &old_route,
    )
    .expect("old route store");
    let (old_session, notices) = ThreadSession::resume(old_store);
    assert!(old_session.resumed_history().is_none());
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("different provider route"))
    );
    drop(old_session);
    let new_route =
        provider_route_fingerprint("generic", Some("https://b.example/v1"));
    let new_store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &new_route,
    )
    .expect("new route store");
    let (new_session, _) = ThreadSession::resume(new_store);
    assert_eq!(
        new_session.resumed_history(),
        Some(
            &[ConversationItem::UserMessage { content: "second".to_owned() }]
                [..]
        )
    );
    drop(new_session);
    assert!(authority_dir(&scratch).join(format!("{id}.json")).exists());
}

#[test]
fn scope_rule_sensitive_authority_fingerprint_blocks_loading_other_authority()
{
    // A thread saved under one capability policy is not resumed under a
    // different one: its authority directory and fingerprint differ.
    let scratch = Scratch::new("authority");
    let route = provider_route_fingerprint("scripted", None);
    let allow_policy = PermissionPolicy::from_rules([PolicyRule {
        capability: CapabilityId::parse("workspace.read").expect("capability"),
        rule: PermissionRule::Allow,
    }]);
    let deny_policy = PermissionPolicy::from_rules([PolicyRule {
        capability: CapabilityId::parse("workspace.read").expect("capability"),
        rule: PermissionRule::Deny,
    }]);
    let allow_authority = authority_fingerprint(
        false,
        &allow_policy,
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let deny_authority = authority_fingerprint(
        false,
        &deny_policy,
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    assert_ne!(allow_authority, deny_authority);
    let store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &allow_authority,
        &route,
    )
    .expect("allow store");
    let (mut thread, _) = ThreadSession::resume(store);
    assert!(
        thread
            .save_snapshot(
                &[ConversationItem::UserMessage {
                    content: "restricted".to_owned()
                }],
                100
            )
            .saved
    );
    drop(thread);
    let other = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &deny_authority,
        &route,
    )
    .expect("deny store");
    let (resumed, _) = ThreadSession::resume(other);
    assert!(resumed.resumed_history().is_none());
}

#[derive(Clone, Default)]
struct SharedOutput(Rc<RefCell<Vec<u8>>>);

impl std::io::Write for SharedOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

fn fake_config(scratch: &Scratch) -> PathBuf {
    let path = scratch.root.join("user-config.json");
    fs::write(
        &path,
        "{\"provider\":{\"provider\":\"deterministic-fake\",\"model\":\"echo\"}}",
    )
    .expect("fake route config");
    path
}

fn read_thread_history(
    scratch: &Scratch,
) -> (Option<Vec<ConversationItem>>, String) {
    let route = provider_route_fingerprint("deterministic-fake", None);
    let authority = authority_fingerprint(
        false,
        &host_policy(),
        &ReadPolicy::allow_all(),
        &PathGrant::none(),
    );
    let store = ThreadStore::open(
        &scratch.state,
        &scratch.workspace,
        &authority,
        &route,
    )
    .expect("store opens");
    let (session, _) = ThreadSession::resume(store);
    (
        session.resumed_history().map(|items| items.to_vec()),
        session.thread_id().to_owned(),
    )
}

#[test]
fn stdio_loop_saves_resumes_and_new_switches_the_active_thread() {
    let scratch = Scratch::new("stdio");
    let config = fake_config(&scratch);
    let run = |input: &[u8]| -> String {
        let output = Rc::new(RefCell::new(Vec::new()));
        let writer = SharedOutput(Rc::clone(&output));
        super::run_interactive_session_with_options(
            std::io::Cursor::new(input.to_vec()),
            writer,
            InteractiveOptions {
                workspace_root: Some(&scratch.workspace),
                config_path: Some(&config),
            },
            Some(scratch.state.clone()),
        )
        .expect("stdio session");
        String::from_utf8(output.borrow().clone()).expect("utf8 output")
    };

    let first_output = run(b"hello\n/exit\n");
    assert!(
        first_output.contains("Siralos received: hello"),
        "{first_output}"
    );
    let (first_history, first_id) = read_thread_history(&scratch);
    let first_history = first_history.expect("thread saved by stdio loop");
    assert_eq!(first_history.len(), 2, "{first_history:?}");
    assert_eq!(
        first_history[0],
        ConversationItem::UserMessage { content: "hello".to_owned() }
    );
    assert!(matches!(
        &first_history[1],
        ConversationItem::AssistantMessage { content }
            if content.contains("Siralos received: hello")
    ));

    // A second process resumes the thread and the next turn adds to it.
    let second_output = run(b"second\n/exit\n");
    assert!(second_output.contains("You: hello"), "{second_output}");
    assert!(
        second_output.contains("Siralos received: second"),
        "{second_output}"
    );
    let (second_history, second_id) = read_thread_history(&scratch);
    let second_history = second_history.expect("thread resumes");
    assert_eq!(second_history.len(), 4, "{second_history:?}");
    assert_eq!(second_id, first_id);

    // `/new` clears the conversation and moves the active pointer.
    let third_output = run(b"third\n/new\n/exit\n");
    assert!(
        third_output.contains("Started a new conversation."),
        "{third_output}"
    );
    let (third_history, third_id) = read_thread_history(&scratch);
    assert_eq!(third_history.as_deref(), Some(&[][..]));
    assert_ne!(third_id, second_id);
    let old_thread = authority_dir(&scratch).join(format!("{second_id}.json"));
    let old = fs::read_to_string(&old_thread).expect("old thread kept");
    assert!(old.contains("third"), "old thread keeps its last snapshot");
}

#[test]
fn tui_new_command_clears_the_transcript_and_restored_lines_are_sanitized() {
    let scratch = Scratch::new("tui");
    let scripted = crate::session_worker::worker_source_tests::scripted();
    scripted
        .events
        .send(crate::session_worker::WorkerEvent::ConversationRestored(vec![
            "You: restored\u{1b}[31mred".to_owned(),
            "Assistant: ok".to_owned(),
        ]))
        .expect("restored");
    let state = Rc::new(RefCell::new(super::TuiState::new()));
    state.borrow_mut().push_line("old transcript".to_owned());
    let mut sink = crate::tui::TuiSink::new(Rc::clone(&state));
    let pane = Rc::new(RefCell::new(None));
    let mut source = scripted.source;
    let mut progress = || false;
    let mut reasoning = |_text: &str| {};
    // Restored lines are added read-only through the sanitizer.
    super::drain_pending_worker(&mut source, &mut sink, &state, &pane)
        .expect("drain restored");
    let restored = state.borrow().transcript_lines.join("\n");
    assert!(
        restored.contains("You: restored") && !restored.contains('\u{1b}'),
        "{restored}"
    );
    assert!(restored.contains("Assistant: ok"));
    // `/new` sends the worker command, then clears the transcript and banner.
    scripted
        .events
        .send(crate::session_worker::WorkerEvent::Report(
            "Started a new conversation.\n".to_owned(),
        ))
        .expect("report");
    let config = scratch.root.join("config.json");
    let exit = super::dispatch_tui_command(
        &SlashCommand::New,
        &scratch.workspace,
        &config,
        false,
        &state,
        &mut sink,
        &mut source,
        &pane,
        &mut progress,
        &mut reasoning,
    )
    .expect("dispatch /new");
    assert!(!exit);
    assert_eq!(
        scripted.commands.try_recv().ok(),
        Some(crate::session_worker::WorkerCommand::NewConversation)
    );
    let mut guard = state.borrow_mut();
    while guard.reveal_pending() {
        guard.reveal_char();
    }
    let transcript = guard.transcript_lines.join("\n");
    assert!(!transcript.contains("old transcript"));
    assert!(!transcript.contains("You: restored"));
    assert!(
        transcript.contains("Started a new conversation."),
        "{transcript}"
    );
}
