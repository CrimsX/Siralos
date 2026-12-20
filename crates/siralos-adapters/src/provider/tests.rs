//! Adapter tests for the R7.1 deterministic fake provider and the
//! strict bounded-turn collector.

use serde_json::{Value, json};
use siralos_core::provider::{
    AssistantToolCallInput, CancellationSignal, CancellationToken,
    ConversationItem, ModelEvent, ModelProvider, ModelRequest, ProviderEvent,
    ToolCallInput, ToolDefinition, ToolExecutionResult,
    validate_external_event,
};

use super::deterministic_fake::{
    DETERMINISTIC_FAKE_PROVIDER_ID, DeterministicFakeProvider,
};
use super::strict_turn::{
    BoundedModelTurnLimits, BoundedModelTurnOutcome,
    collect_bounded_model_turn,
};

fn list_tool() -> ToolDefinition {
    ToolDefinition {
        name: "workspace.list".to_owned(),
        description: "List one directory within the approved workspace."
            .to_owned(),
        input_schema: json!({}),
    }
}

fn read_tool() -> ToolDefinition {
    ToolDefinition {
        name: "workspace.read".to_owned(),
        description:
            "Read a bounded range from one text file inside the workspace."
                .to_owned(),
        input_schema: json!({}),
    }
}

fn search_tool() -> ToolDefinition {
    ToolDefinition {
        name: "workspace.search".to_owned(),
        description: "Search text files recursively within a bounded workspace directory."
            .to_owned(),
        input_schema: json!({}),
    }
}

fn user(content: &str) -> ConversationItem {
    ConversationItem::UserMessage { content: content.to_owned() }
}

fn assistant_call(
    call_id: &str,
    tool_name: &str,
    input: Value,
) -> ConversationItem {
    ConversationItem::AssistantToolCall {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        input: AssistantToolCallInput::Present(input),
    }
}

fn tool_result(
    call_id: &str,
    tool_name: &str,
    result: ToolExecutionResult,
) -> ConversationItem {
    ConversationItem::ToolResult {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        result,
    }
}

/// Pull a full fake-provider stream into typed events, stopping at the
/// first cancellation/provider failure.
fn collect_fake(
    request: &ModelRequest,
    token: &CancellationToken,
) -> Vec<ModelEvent> {
    let provider = DeterministicFakeProvider::new();
    let mut stream = provider.stream(request, token.signal());
    let mut events = Vec::new();
    loop {
        match stream.next() {
            None => break,
            Some(ProviderEvent::Event(event)) => events.push(event),
            Some(ProviderEvent::Cancelled { .. })
            | Some(ProviderEvent::Failed(_)) => break,
            Some(ProviderEvent::Raw(_)) => {
                unreachable!("fake emits typed events")
            }
        }
    }
    events
}

fn text_of(events: &[ModelEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn first_tool_call(events: &[ModelEvent]) -> Option<&ModelEvent> {
    events.iter().find(|event| matches!(event, ModelEvent::ToolCall { .. }))
}

#[test]
fn provider_id_is_deterministic_fake() {
    let provider = DeterministicFakeProvider::new();
    assert_eq!(provider.id(), DETERMINISTIC_FAKE_PROVIDER_ID);
    assert_eq!(provider.id(), "deterministic-fake");
}

#[test]
fn default_echo_with_chunks_and_completion() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("hello")],
        tools: vec![],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(text_of(&events), "Siralos received: hello");
    assert_eq!(events.last(), Some(&ModelEvent::Completed));
    let chunks = events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(chunks, vec!["Siralos received", ": hello"]);
}

#[test]
fn no_latest_user_prompt_echoes_empty() {
    let token = CancellationToken::new();
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let events = collect_fake(&request, &token);
    assert_eq!(text_of(&events), "Siralos received: ");
}

#[test]
fn latest_user_prompt_is_selected() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("first"), user("second")],
        tools: vec![],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(text_of(&events), "Siralos received: second");
}

#[test]
fn sixteen_code_point_chunking() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user(
            "a b c d e f g h i j k l m n o p q r s t u v w x y z",
        )],
        tools: vec![],
        system: None,
    };
    let events = collect_fake(&request, &token);
    let chunks = events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for chunk in &chunks {
        assert!(chunk.chars().count() <= 16);
    }
    assert!(chunks.len() > 1);
    assert_eq!(
        chunks.concat(),
        "Siralos received: a b c d e f g h i j k l m n o p q r s t u v w x y z"
    );
}

#[test]
fn unicode_scalar_values_never_split() {
    let text = "step 1 \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} step 2 \u{1f680} done";
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user(text)],
        tools: vec![],
        system: None,
    };
    let events = collect_fake(&request, &token);
    let chunks = events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    // Every chunk must be valid UTF-8 by construction; recombining
    // reproduces the exact response.
    assert_eq!(chunks.concat(), format!("Siralos received: {text}"));
}

#[test]
fn identical_request_produces_identical_sequence() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("caf\u{e9} \u{e9}tude \u{1f600}")],
        tools: vec![],
        system: None,
    };
    let first = collect_fake(&request, &token);
    let second = collect_fake(&request, &token);
    assert_eq!(first, second);
}

#[test]
fn workspace_list_scenario() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("list files")],
        tools: vec![list_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(
        first_tool_call(&events),
        Some(&ModelEvent::ToolCall {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.list".to_owned(),
            input: ToolCallInput::from_value(json!({"path": "."})),
        })
    );
    assert_eq!(events.last(), Some(&ModelEvent::Completed));
}

#[test]
fn workspace_list_final_response_after_result() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![
            user("list files"),
            assistant_call("call-1", "workspace.list", json!({"path": "."})),
            tool_result(
                "call-1",
                "workspace.list",
                ToolExecutionResult::Success {
                    output: json!({
                        "path": ".",
                        "entries": [{"name": "a.txt", "path": "a.txt", "type": "file", "size": 1}],
                        "truncated": false
                    }),
                    summary: "1 entries".to_owned(),
                },
            ),
        ],
        tools: vec![list_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(text_of(&events), "Siralos inspected 1 workspace entries.");
}

#[test]
fn workspace_read_scenario() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("read README.md")],
        tools: vec![read_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(
        first_tool_call(&events),
        Some(&ModelEvent::ToolCall {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.read".to_owned(),
            input: ToolCallInput::from_value(json!({"path": "README.md"})),
        })
    );
}

#[test]
fn workspace_search_scenario() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("search modular monolith")],
        tools: vec![search_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(
        first_tool_call(&events),
        Some(&ModelEvent::ToolCall {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.search".to_owned(),
            input: ToolCallInput::from_value(
                json!({"query": "modular monolith", "path": "."})
            ),
        })
    );
}

#[test]
fn search_scenario_trims_query() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("search   spaced query  ")],
        tools: vec![search_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    match first_tool_call(&events) {
        Some(ModelEvent::ToolCall { input, .. }) => {
            assert_eq!(
                input.value(),
                &json!({"query": "spaced query", "path": "."})
            );
        }
        other => panic!("expected a search tool call, got {other:?}"),
    }
}

#[test]
fn tool_absent_falls_back_to_text() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("list files")],
        tools: vec![read_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert!(first_tool_call(&events).is_none());
    assert_eq!(text_of(&events), "Siralos received: list files");
}

#[test]
fn failed_tool_result_reported_truthfully() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![
            user("list files"),
            assistant_call("call-1", "workspace.list", json!({"path": "."})),
            tool_result(
                "call-1",
                "workspace.list",
                ToolExecutionResult::Denied {
                    message: "Path is outside the Siralos workspace."
                        .to_owned(),
                },
            ),
        ],
        tools: vec![list_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(
        text_of(&events),
        "Siralos could not complete the workspace operation: Path is outside the Siralos workspace."
    );
}

#[test]
fn previous_turn_result_is_not_reused() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![
            user("list files"),
            assistant_call("call-1", "workspace.list", json!({"path": "."})),
            tool_result(
                "call-1",
                "workspace.list",
                ToolExecutionResult::Success {
                    output: json!({"path": ".", "entries": [], "truncated": false}),
                    summary: "0 entries".to_owned(),
                },
            ),
            user("read README.md"),
        ],
        tools: vec![list_tool(), read_tool()],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert_eq!(
        first_tool_call(&events),
        Some(&ModelEvent::ToolCall {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.read".to_owned(),
            input: ToolCallInput::from_value(json!({"path": "README.md"})),
        })
    );
}

#[test]
fn cancellation_before_first_event() {
    let token = CancellationToken::new();
    token.cancel();
    let request = ModelRequest {
        messages: vec![user("hello")],
        tools: vec![],
        system: None,
    };
    let events = collect_fake(&request, &token);
    assert!(events.is_empty());
}

#[test]
fn cancellation_between_events_prevents_completion() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        messages: vec![user("hello")],
        tools: vec![],
        system: None,
    };
    let provider = DeterministicFakeProvider::new();
    let mut stream = provider.stream(&request, token.signal());
    let mut events = Vec::new();
    let mut cancelled = false;
    loop {
        match stream.next() {
            None => break,
            Some(ProviderEvent::Event(event)) => {
                events.push(event);
                token.cancel();
            }
            Some(ProviderEvent::Cancelled { .. }) => {
                cancelled = true;
                break;
            }
            Some(ProviderEvent::Failed(_)) | Some(ProviderEvent::Raw(_)) => {
                break;
            }
        }
    }
    assert!(cancelled);
    assert!(!events.contains(&ModelEvent::Completed));
    assert!(!events.is_empty());
}

// ---------------------------------------------------------------------------
// Strict bounded-turn collector.
// ---------------------------------------------------------------------------

const STRICT_LIMITS: BoundedModelTurnLimits = BoundedModelTurnLimits {
    max_text_bytes: 32,
    max_text_events: 2,
    max_tool_calls: 2,
    max_tool_name_bytes: 16,
    max_call_id_bytes: 16,
    max_tool_argument_bytes: 32,
    max_turn_bytes: 64,
};

fn strict_events(events: Vec<ProviderEvent>) -> BoundedModelTurnOutcome {
    strict_events_with_limits(events, &STRICT_LIMITS)
}

fn strict_events_with_limits(
    events: Vec<ProviderEvent>,
    limits: &BoundedModelTurnLimits,
) -> BoundedModelTurnOutcome {
    let provider = StrictProvider { events };
    let token = CancellationToken::new();
    collect_bounded_model_turn(
        "The test actor",
        &provider,
        &[],
        &[],
        &token,
        limits,
        None,
    )
}

/// A scripted provider emitting typed events for the strict collector.
struct StrictProvider {
    events: Vec<ProviderEvent>,
}

impl ModelProvider for StrictProvider {
    type Stream<'a>
        = std::vec::IntoIter<ProviderEvent>
    where
        Self: 'a;

    fn id(&self) -> &str {
        "bounded-turn-test"
    }

    fn stream<'a>(
        &'a self,
        _request: &'a ModelRequest,
        _cancellation: CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        self.events.clone().into_iter()
    }
}

fn strict_text(text: &str) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::TextDelta { text: text.to_owned() })
}

fn strict_call(call_id: &str, tool_name: &str, input: Value) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::ToolCall {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        input: ToolCallInput::from_value(input),
    })
}

fn strict_completed() -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::Completed)
}

fn expect_strict_failed(outcome: &BoundedModelTurnOutcome, contains: &str) {
    match outcome {
        BoundedModelTurnOutcome::Failed { message } => {
            assert!(
                message.contains(contains),
                "message {message:?} does not contain {contains:?}"
            );
        }
        other => panic!("expected a strict failure, got {other:?}"),
    }
}

#[test]
fn strict_accepts_completed_text_and_tool_turn() {
    let mut input = json!({"path": "a"});
    let outcome = strict_events(vec![
        strict_text("inspect"),
        strict_call("call-1", "read", input.clone()),
        strict_completed(),
    ]);
    match outcome {
        BoundedModelTurnOutcome::Turn { text, tool_calls } => {
            assert_eq!(text, "inspect");
            assert_eq!(tool_calls.len(), 1);
            input["path"] = json!("mutated-after-validation");
            assert_eq!(tool_calls[0].input, json!({"path": "a"}));
        }
        other => panic!("expected a strict turn, got {other:?}"),
    }
}

#[test]
fn strict_requires_exactly_one_completion() {
    expect_strict_failed(
        &strict_events(vec![strict_text("unterminated")]),
        "without a completion event",
    );
    expect_strict_failed(
        &strict_events(vec![strict_completed(), strict_text("late")]),
        "after completion",
    );
}

#[test]
fn strict_bounds_text_bytes_and_event_count_cumulatively() {
    let limits = BoundedModelTurnLimits { max_text_bytes: 5, ..STRICT_LIMITS };
    expect_strict_failed(
        &strict_events_with_limits(
            vec![
                strict_text("\u{754c}"),
                strict_text("\u{754c}"),
                strict_completed(),
            ],
            &limits,
        ),
        "byte limit",
    );
    let limits =
        BoundedModelTurnLimits { max_text_events: 1, ..STRICT_LIMITS };
    expect_strict_failed(
        &strict_events_with_limits(
            vec![strict_text("a"), strict_text("b"), strict_completed()],
            &limits,
        ),
        "text-event",
    );
}

#[test]
fn strict_bounds_ids_names_arguments_count_and_aggregate() {
    let cases: Vec<(Vec<ProviderEvent>, BoundedModelTurnLimits, &str)> = vec![
        (
            vec![
                strict_call("long-id", "read", json!({})),
                strict_completed(),
            ],
            BoundedModelTurnLimits { max_call_id_bytes: 3, ..STRICT_LIMITS },
            "id byte limit",
        ),
        (
            vec![strict_call("c", "long-name", json!({})), strict_completed()],
            BoundedModelTurnLimits { max_tool_name_bytes: 3, ..STRICT_LIMITS },
            "tool-name byte limit",
        ),
        (
            vec![
                strict_call("c", "read", json!({"value": "large"})),
                strict_completed(),
            ],
            BoundedModelTurnLimits {
                max_tool_argument_bytes: 5,
                ..STRICT_LIMITS
            },
            "tool-argument byte limit",
        ),
        (
            vec![
                strict_call("c1", "read", json!({})),
                strict_call("c2", "read", json!({})),
                strict_completed(),
            ],
            BoundedModelTurnLimits { max_tool_calls: 1, ..STRICT_LIMITS },
            "tool-call limit",
        ),
        (
            vec![
                strict_text("1234"),
                strict_call("c", "read", json!({})),
                strict_completed(),
            ],
            BoundedModelTurnLimits { max_turn_bytes: 5, ..STRICT_LIMITS },
            "aggregate turn byte limit",
        ),
    ];
    for (events, limits, fragment) in cases {
        expect_strict_failed(
            &strict_events_with_limits(events, &limits),
            fragment,
        );
    }
}

#[test]
fn strict_rejects_unknown_discriminator_even_tool_call_shaped() {
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!({
            "type": "unexpected",
            "callId": "call-1",
            "toolName": "read",
            "input": {"path": "a"}
        }))]),
        "unknown event type",
    );
}

#[test]
fn strict_still_accepts_valid_tool_call_after_hardening() {
    let outcome = strict_events(vec![
        strict_call("call-ok", "read", json!({})),
        strict_completed(),
    ]);
    assert!(matches!(outcome, BoundedModelTurnOutcome::Turn { .. }));
}

#[test]
fn strict_rejects_duplicate_call_id() {
    expect_strict_failed(
        &strict_events(vec![
            strict_call("call-dupe", "read", json!({})),
            strict_call("call-dupe", "read", json!({})),
            strict_completed(),
        ]),
        "duplicate",
    );
}

#[test]
fn strict_rejects_empty_ids_and_names() {
    expect_strict_failed(
        &strict_events(vec![
            strict_call("", "read", json!({})),
            strict_completed(),
        ]),
        "empty id or name",
    );
    expect_strict_failed(
        &strict_events(vec![
            strict_call("call-1", "", json!({})),
            strict_completed(),
        ]),
        "empty id or name",
    );
}

#[test]
fn strict_rejects_non_string_text_payload() {
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!({
            "type": "text_delta",
            "text": 42
        }))]),
        "text event without a string payload",
    );
}

#[test]
fn strict_rejects_non_string_id_or_name() {
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!({
            "type": "tool_call",
            "callId": 7,
            "toolName": "read",
            "input": {}
        }))]),
        "non-string id or name",
    );
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!({
            "type": "tool_call",
            "callId": "call-1",
            "toolName": 9,
            "input": {}
        }))]),
        "non-string id or name",
    );
}

#[test]
fn strict_rejects_malformed_non_object_events() {
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(Value::Null)]),
        "malformed event",
    );
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!(5))]),
        "malformed event",
    );
}

#[test]
fn strict_reports_after_completion_for_unknown_event() {
    expect_strict_failed(
        &strict_events(vec![
            strict_completed(),
            ProviderEvent::Raw(json!({
                "type": "unexpected",
                "callId": "c1",
                "toolName": "read",
                "input": {}
            })),
        ]),
        "after completion",
    );
}

#[test]
fn strict_missing_input_is_not_json_serializable() {
    expect_strict_failed(
        &strict_events(vec![ProviderEvent::Raw(json!({
            "type": "tool_call",
            "callId": "call-1",
            "toolName": "read"
        }))]),
        "not JSON-serializable",
    );
}

#[test]
fn strict_rejects_call_id_reuse_across_turns() {
    let mut seen = std::collections::BTreeSet::new();
    let provider = StrictProvider {
        events: vec![
            strict_call("call-reused", "read", json!({})),
            strict_completed(),
        ],
    };
    let token = CancellationToken::new();
    let first = collect_bounded_model_turn(
        "The test actor",
        &provider,
        &[],
        &[],
        &token,
        &STRICT_LIMITS,
        Some(&mut seen),
    );
    assert!(matches!(first, BoundedModelTurnOutcome::Turn { .. }));

    let provider = StrictProvider {
        events: vec![
            strict_call("call-reused", "read", json!({})),
            strict_completed(),
        ],
    };
    let second = collect_bounded_model_turn(
        "The test actor",
        &provider,
        &[],
        &[],
        &token,
        &STRICT_LIMITS,
        Some(&mut seen),
    );
    expect_strict_failed(&second, "duplicate");
}

#[test]
fn strict_aborts_when_token_is_cancelled() {
    let token = CancellationToken::new();
    token.cancel();
    let provider = StrictProvider { events: vec![strict_completed()] };
    let outcome = collect_bounded_model_turn(
        "The test actor",
        &provider,
        &[],
        &[],
        &token,
        &STRICT_LIMITS,
        None,
    );
    assert_eq!(outcome, BoundedModelTurnOutcome::Aborted);
}

#[test]
fn strict_provider_failure_is_actor_qualified() {
    let outcome =
        strict_events(vec![ProviderEvent::Failed("boom".to_owned())]);
    expect_strict_failed(&outcome, "The test actor provider failed: boom");
}

#[test]
fn strict_external_validation_uses_the_production_validator() {
    assert_eq!(
        validate_external_event(&json!({"type": "completed", "x": 1})),
        Ok(ModelEvent::Completed)
    );
}

// ---------------------------------------------------------------------------
// Provider response replay recording (decision 68 §3).
// ---------------------------------------------------------------------------

#[test]
fn generic_replay_records_transport_failure_with_typed_availability() {
    use siralos_core::determinism::{CollectingReplayRecorder, FixedClock};
    use std::rc::Rc;
    let clock = Rc::new(FixedClock::new(1234));
    let recorder = Rc::new(CollectingReplayRecorder::new());
    let cred = super::credential::HostCredential::from_bytes_for_test(
        b"sk-secret-123".to_vec(),
    );
    let provider = super::generic::GenericProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        Some("http://127.0.0.1:1/invalid".to_owned()),
        Some(cred),
    )
    .with_replay_support(clock, recorder.clone());
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let events: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], ProviderEvent::Failed(_)));
    let snapshot = recorder.records_snapshot();
    assert_eq!(snapshot.len(), 1);
    let (identity, digest) = &snapshot[0];
    assert_eq!(identity.status, None);
    assert_eq!(identity.body_bytes, 0);
    assert_eq!(identity.observed_at_ms, Some(1234));
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
    // Second identical stream produces the same digest (deterministic replay).
    let token2 = CancellationToken::new();
    let events2: Vec<_> = provider.stream(&request, token2.signal()).collect();
    assert!(matches!(events2[0], ProviderEvent::Failed(_)));
    let snapshot2 = recorder.records_snapshot();
    assert_eq!(snapshot2.len(), 2);
    assert_eq!(snapshot2[1].1, *digest);
    // Identity collection alone is not replay availability: no body was
    // retained, so the evidence must say Unavailable rather than Recorded.
    let availability = provider.take_last_replay_availability();
    match availability {
        siralos_core::determinism::ProviderReplayAvailability::Unavailable {
            reason,
        } => assert_eq!(reason, "replay body was not retained"),
        other => panic!("expected truthful Unavailable, got {other:?}"),
    }
    let second = provider.take_last_replay_availability();
    match second {
        siralos_core::determinism::ProviderReplayAvailability::Unavailable { reason } => {
            assert_eq!(reason, "no provider response observed yet");
        }
        other => panic!("expected Unavailable reset, got {other:?}"),
    }
}

#[test]
fn terminal_evidence_survives_replay_saturation() {
    use siralos_core::determinism::{
        ProviderReplayAvailability, RetainingReplayRecorder,
        provider_replay::MAX_RETAINED_REPLAY_RECORDINGS,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let recorder = Rc::new(RetainingReplayRecorder::new());
    let hooks = super::ReplayHooks {
        clock: None,
        recorder: Some(recorder.clone()),
        request_sha256: RefCell::new(None),
        usage_observation: RefCell::new(None),
        round_started: core::cell::Cell::new(None),
        round_millis: core::cell::Cell::new(None),
    };
    let last_replay = RefCell::new(ProviderReplayAvailability::Unavailable {
        reason: "not initialized".to_owned(),
    });
    let successful_body = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
    for _ in 0..MAX_RETAINED_REPLAY_RECORDINGS {
        super::record_outcome(
            &hooks,
            &last_replay,
            "provider",
            "model",
            Some(200),
            successful_body,
        );
    }
    let terminal_body = r#"{"error":"upstream unavailable"}"#;
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(503),
        terminal_body,
    );
    let snapshot = recorder.records_snapshot();
    assert_eq!(snapshot.len(), MAX_RETAINED_REPLAY_RECORDINGS + 1);
    assert_eq!(snapshot.last().expect("evidence").body, terminal_body);
    assert!(matches!(
        &*last_replay.borrow(),
        ProviderReplayAvailability::Unavailable { .. }
    ));
}

#[test]
fn usage_observation_is_set_on_success_and_cleared_on_other_terminals() {
    use siralos_core::determinism::ProviderReplayAvailability;
    use std::cell::RefCell;

    let hooks = super::ReplayHooks::default();
    let last_replay = RefCell::new(ProviderReplayAvailability::Unavailable {
        reason: "not initialized".to_owned(),
    });
    let success_body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":40}}}"#;
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    let observation = hooks.take_usage_observation().expect("observation");
    assert_eq!(observation.input_tokens, Some(100));
    assert_eq!(observation.output_tokens, Some(20));
    assert_eq!(observation.cached_tokens, Some(40));
    assert_eq!(hooks.take_usage_observation(), None);

    // A later terminal failure clears a stale success observation instead of
    // leaving it to be attributed to the failed round.
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(503),
        r#"{"error":"upstream unavailable"}"#,
    );
    assert_eq!(hooks.take_usage_observation(), None);

    // A 2xx whose body is not a replayable completion is also not observed.
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        "not json",
    );
    assert_eq!(hooks.take_usage_observation(), None);

    // The evidence path (protocol/validation failures) clears as well.
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    super::record_evidence_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    assert_eq!(hooks.take_usage_observation(), None);
}

#[test]
fn round_millis_records_with_usage_and_clears_on_other_terminals() {
    use siralos_core::determinism::ProviderReplayAvailability;
    use std::cell::RefCell;

    let hooks = super::ReplayHooks::default();
    let last_replay = RefCell::new(ProviderReplayAvailability::Unavailable {
        reason: "not initialized".to_owned(),
    });
    let success_body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":20}}"#;
    // A round that never began records no time: nothing is fabricated from
    // a missing start.
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    assert_eq!(hooks.take_round_millis(), None);
    assert!(hooks.take_usage_observation().is_some());

    // A replayable round consumes its start time and reports it once.
    hooks.begin_round();
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    assert!(hooks.take_round_millis().is_some());
    assert_eq!(
        hooks.take_round_millis(),
        None,
        "one round is attributed once"
    );

    // A failed round consumes the start and records nothing.
    hooks.begin_round();
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(503),
        r#"{"error":"upstream unavailable"}"#,
    );
    assert_eq!(hooks.take_round_millis(), None);

    // The evidence path clears a recorded time alongside the observation.
    hooks.begin_round();
    super::record_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    super::record_evidence_outcome(
        &hooks,
        &last_replay,
        "provider",
        "model",
        Some(200),
        success_body,
    );
    assert_eq!(hooks.take_round_millis(), None);
}

#[test]
fn generic_without_replay_support_is_unavailable_not_recorded() {
    let cred = super::credential::HostCredential::from_bytes_for_test(
        b"sk-secret-xyz".to_vec(),
    );
    let provider = super::generic::GenericProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        Some("http://127.0.0.1:1/invalid".to_owned()),
        Some(cred),
    );
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let events: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert!(matches!(events[0], ProviderEvent::Failed(_)));
    let availability = provider.take_last_replay_availability();
    match availability {
        siralos_core::determinism::ProviderReplayAvailability::Unavailable { reason } => {
            assert!(
                reason.contains("not recorded"),
                "reason {reason:?} should contain 'not recorded'"
            );
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[test]
fn replay_record_debug_does_not_contain_credential_bytes() {
    use siralos_core::determinism::{CollectingReplayRecorder, FixedClock};
    use std::rc::Rc;
    let credential_bytes = b"sk-super-secret-credential-999";
    let clock = Rc::new(FixedClock::new(1234));
    let recorder = Rc::new(CollectingReplayRecorder::new());
    let cred = super::credential::HostCredential::from_bytes_for_test(
        credential_bytes.to_vec(),
    );
    let provider = super::generic::GenericProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        Some("http://127.0.0.1:1/invalid".to_owned()),
        Some(cred),
    )
    .with_replay_support(clock, recorder.clone());
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let _ = provider.stream(&request, token.signal()).collect::<Vec<_>>();
    let snapshot = recorder.records_snapshot();
    assert_eq!(snapshot.len(), 1);
    let debug = format!("{:?}", snapshot[0]);
    let credential_str = String::from_utf8_lossy(credential_bytes);
    assert!(
        !debug.contains(credential_str.as_ref()),
        "record debug must not contain credential"
    );
    assert!(
        !debug.contains("super-secret"),
        "record debug must not leak credential fragments"
    );
}

#[test]
fn replay_serves_recorded_body_as_events() {
    use siralos_core::determinism::{
        ProviderResponseIdentity, ReplayRecording,
    };
    let body = r#"{"choices":[{"message":{"content":"hello"}}]}"#;
    let body_sha256 = crate::provider::response_body_sha256(body);
    let identity = ProviderResponseIdentity {
        provider_id: "my-provider".to_owned(),
        model: "my-model".to_owned(),
        status: Some(200),
        body_sha256,
        body_bytes: body.len() as u64,
        input_tokens: None,
        output_tokens: None,
        cached_tokens: None,
        observed_at_ms: Some(1),
    };
    let recording = ReplayRecording {
        identity,
        body: body.to_owned(),
        request_sha256: None,
    };
    let provider = crate::provider::replay::RecordedReplayProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        vec![recording],
    );
    assert_eq!(provider.recordings_remaining(), 1);
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let events: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0],
        ProviderEvent::Event(ModelEvent::TextDelta {
            text: "hello".to_owned()
        })
    );
    assert_eq!(events[1], ProviderEvent::Event(ModelEvent::Completed));
    assert_eq!(provider.recordings_remaining(), 0);
}

#[test]
fn replay_exhausted_is_typed_failure() {
    use siralos_core::determinism::{
        ProviderResponseIdentity, ReplayRecording,
    };
    let body = r#"{"choices":[{"message":{"content":"hello"}}]}"#;
    let body_sha256 = crate::provider::response_body_sha256(body);
    let identity = ProviderResponseIdentity {
        provider_id: "my-provider".to_owned(),
        model: "my-model".to_owned(),
        status: Some(200),
        body_sha256,
        body_bytes: body.len() as u64,
        input_tokens: None,
        output_tokens: None,
        cached_tokens: None,
        observed_at_ms: Some(1),
    };
    let recording = ReplayRecording {
        identity,
        body: body.to_owned(),
        request_sha256: None,
    };
    let provider = crate::provider::replay::RecordedReplayProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        vec![recording],
    );
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let _first: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(provider.recordings_remaining(), 0);
    let token2 = CancellationToken::new();
    let second: Vec<_> = provider.stream(&request, token2.signal()).collect();
    assert_eq!(second.len(), 1);
    match &second[0] {
        ProviderEvent::Failed(message) => {
            assert!(
                message.contains("recording exhausted"),
                "message {message:?} should contain 'recording exhausted'"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn replay_cancellation_before_start() {
    use siralos_core::determinism::{
        ProviderResponseIdentity, ReplayRecording,
    };
    let body = r#"{"choices":[{"message":{"content":"hello"}}]}"#;
    let body_sha256 = crate::provider::response_body_sha256(body);
    let identity = ProviderResponseIdentity {
        provider_id: "my-provider".to_owned(),
        model: "my-model".to_owned(),
        status: Some(200),
        body_sha256,
        body_bytes: body.len() as u64,
        input_tokens: None,
        output_tokens: None,
        cached_tokens: None,
        observed_at_ms: Some(1),
    };
    let recording = ReplayRecording {
        identity,
        body: body.to_owned(),
        request_sha256: None,
    };
    let provider = crate::provider::replay::RecordedReplayProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        vec![recording],
    );
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    token.cancel();
    let events: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], ProviderEvent::Cancelled { .. }));
    assert_eq!(provider.recordings_remaining(), 1);
}

#[test]
fn retaining_recorder_round_trip_through_generic() {
    use siralos_core::determinism::{FixedClock, RetainingReplayRecorder};
    use std::rc::Rc;
    let clock = Rc::new(FixedClock::new(7));
    let recorder = Rc::new(RetainingReplayRecorder::new());
    let cred = super::credential::HostCredential::from_bytes_for_test(
        b"sk-test".to_vec(),
    );
    let provider = super::generic::GenericProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        Some("http://127.0.0.1:1/invalid".to_owned()),
        Some(cred),
    )
    .with_replay_support(clock, recorder.clone());
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let _ = provider.stream(&request, token.signal()).collect::<Vec<_>>();
    let snapshot = recorder.records_snapshot();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].body, "");
    assert_eq!(snapshot[0].identity.status, None);
    // Feed into replay provider -> an empty transport recording is not a
    // fabricated successful completion; replay fails closed.
    let replay_provider = crate::provider::replay::RecordedReplayProvider::new(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        snapshot,
    );
    let token2 = CancellationToken::new();
    let events: Vec<_> =
        replay_provider.stream(&request, token2.signal()).collect();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0], ProviderEvent::Failed(_)));
}

#[test]
fn replay_composition_round_trip_from_recorder() {
    use siralos_core::determinism::{
        ProviderResponseIdentity, ReplayRecorder, RetainingReplayRecorder,
    };
    let recorder = RetainingReplayRecorder::new();
    let bodies = [
        r#"{"choices":[{"message":{"content":"alpha"}}]}"#,
        r#"{"choices":[{"message":{"content":"beta"}}]}"#,
    ];
    for body in bodies {
        let body_sha256 = crate::provider::response_body_sha256(body);
        let identity = ProviderResponseIdentity {
            provider_id: "my-provider".to_owned(),
            model: "my-model".to_owned(),
            status: Some(200),
            body_sha256,
            body_bytes: body.len() as u64,
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
            observed_at_ms: Some(1),
        };
        recorder.record_provider_response(&identity);
        recorder.record_provider_response_with_body(&identity, body);
    }
    let provider = crate::provider::replay::replay_provider_from_recorder(
        "my-provider".to_owned(),
        "my-model".to_owned(),
        &recorder,
    );
    assert_eq!(provider.recordings_remaining(), 2);
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let first: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(first.len(), 2);
    assert_eq!(
        first[0],
        ProviderEvent::Event(ModelEvent::TextDelta {
            text: "alpha".to_owned()
        })
    );
    assert_eq!(first[1], ProviderEvent::Event(ModelEvent::Completed));
    assert_eq!(provider.recordings_remaining(), 1);
    let token2 = CancellationToken::new();
    let second: Vec<_> = provider.stream(&request, token2.signal()).collect();
    assert_eq!(second.len(), 2);
    assert_eq!(
        second[0],
        ProviderEvent::Event(ModelEvent::TextDelta {
            text: "beta".to_owned()
        })
    );
    assert_eq!(second[1], ProviderEvent::Event(ModelEvent::Completed));
    assert_eq!(provider.recordings_remaining(), 0);
    let token3 = CancellationToken::new();
    let third: Vec<_> = provider.stream(&request, token3.signal()).collect();
    assert_eq!(third.len(), 1);
    match &third[0] {
        ProviderEvent::Failed(message) => {
            assert!(
                message.contains("recording exhausted"),
                "message {message:?} should contain 'recording exhausted'"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(recorder.records_snapshot().len(), 2);
}

#[test]
fn session_composer_round_trip() {
    use siralos_core::determinism::ReplayRecorder;
    use siralos_core::provider::ModelProvider;
    let composer = crate::provider::replay::SessionReplayComposer::new(
        "session-subject".to_owned(),
        "session-model".to_owned(),
    );
    let bodies = [
        r#"{"choices":[{"message":{"content":"alpha"}}]}"#,
        r#"{"choices":[{"message":{"content":"beta"}}]}"#,
    ];
    for body in bodies {
        let body_sha256 = crate::provider::response_body_sha256(body);
        let identity = siralos_core::determinism::ProviderResponseIdentity {
            provider_id: "session-subject".to_owned(),
            model: "session-model".to_owned(),
            status: Some(200),
            body_sha256,
            body_bytes: body.len() as u64,
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
            observed_at_ms: Some(1),
        };
        composer.recorder().record_provider_response(&identity);
        composer
            .recorder()
            .record_provider_response_with_body(&identity, body);
    }
    let provider = composer.compose();
    assert_eq!(provider.recordings_remaining(), 2);
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let first: Vec<_> = provider.stream(&request, token.signal()).collect();
    assert_eq!(first.len(), 2);
    assert_eq!(
        first[0],
        ProviderEvent::Event(ModelEvent::TextDelta {
            text: "alpha".to_owned()
        })
    );
    assert_eq!(first[1], ProviderEvent::Event(ModelEvent::Completed));
    assert_eq!(provider.recordings_remaining(), 1);
    let token2 = CancellationToken::new();
    let second: Vec<_> = provider.stream(&request, token2.signal()).collect();
    assert_eq!(second.len(), 2);
    assert_eq!(
        second[0],
        ProviderEvent::Event(ModelEvent::TextDelta {
            text: "beta".to_owned()
        })
    );
    assert_eq!(second[1], ProviderEvent::Event(ModelEvent::Completed));
    assert_eq!(provider.recordings_remaining(), 0);
    let token3 = CancellationToken::new();
    let third: Vec<_> = provider.stream(&request, token3.signal()).collect();
    assert_eq!(third.len(), 1);
    match &third[0] {
        ProviderEvent::Failed(message) => {
            assert!(
                message.contains("recording exhausted"),
                "message {message:?} should contain 'recording exhausted'"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let evidence = composer.evidence();
    assert_eq!(evidence.recorded_count, 2);
    assert_eq!(evidence.recorder_snapshot_count, 2);
    assert_eq!(composer.recorder().records_snapshot().len(), 2);
}

#[test]
fn session_composer_evidence_digest_matches_core() {
    use siralos_core::determinism::ReplayRecorder;
    use siralos_core::provider::ModelProvider;
    let composer = crate::provider::replay::SessionReplayComposer::new(
        "session-subject".to_owned(),
        "session-model".to_owned(),
    );
    let bodies = [
        r#"{"choices":[{"message":{"content":"alpha"}}]}"#,
        r#"{"choices":[{"message":{"content":"beta"}}]}"#,
    ];
    for body in bodies {
        let body_sha256 = crate::provider::response_body_sha256(body);
        let identity = siralos_core::determinism::ProviderResponseIdentity {
            provider_id: "session-subject".to_owned(),
            model: "session-model".to_owned(),
            status: Some(200),
            body_sha256,
            body_bytes: body.len() as u64,
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
            observed_at_ms: Some(1),
        };
        composer.recorder().record_provider_response(&identity);
        composer
            .recorder()
            .record_provider_response_with_body(&identity, body);
    }
    let evidence = composer.evidence();
    let digest =
        siralos_core::determinism::compute_session_replay_evidence_digest(
            &evidence,
        );
    let recomputed =
        siralos_core::determinism::compute_session_replay_evidence_digest(
            &evidence,
        );
    assert_eq!(digest, recomputed);
    assert_eq!(digest.len(), 64);
    // Digest unchanged after playback (evidence is snapshot value).
    let provider = composer.compose();
    let request =
        ModelRequest { messages: vec![], tools: vec![], system: None };
    let token = CancellationToken::new();
    let _first: Vec<_> = provider.stream(&request, token.signal()).collect();
    let evidence_after = composer.evidence();
    let digest_after =
        siralos_core::determinism::compute_session_replay_evidence_digest(
            &evidence_after,
        );
    assert_eq!(digest, digest_after);
}

#[test]
fn provider_request_digest_keeps_every_tool_input_shape_distinct() {
    let inputs = [
        AssistantToolCallInput::Present(json!({"limit": 2})),
        AssistantToolCallInput::Present(json!("read notes")),
        AssistantToolCallInput::Present(Value::Null),
        AssistantToolCallInput::Present(json!(["a", 1, null])),
        AssistantToolCallInput::Present(json!(17)),
        AssistantToolCallInput::Present(json!(true)),
        AssistantToolCallInput::Omitted,
    ];
    let request_for = |input: &AssistantToolCallInput| ModelRequest {
        messages: vec![ConversationItem::AssistantToolCall {
            call_id: "call-1".to_owned(),
            tool_name: "workspace.read".to_owned(),
            input: input.clone(),
        }],
        tools: vec![],
        system: None,
    };
    let mut plain = Vec::new();
    let mut routed = Vec::new();
    for input in &inputs {
        let request = request_for(input);
        let digest = super::request_sha256(&request);
        assert_eq!(
            digest,
            super::request_sha256(&request_for(input)),
            "the request digest must be deterministic"
        );
        plain.push(digest);
        routed.push(super::request_sha256_for_route(
            &request,
            "openai",
            "http://127.0.0.1:9",
            "openai-completions",
        ));
    }
    for (index, digest) in plain.iter().enumerate() {
        for (other_index, other) in plain.iter().enumerate() {
            if index != other_index {
                assert_ne!(
                    digest, other,
                    "tool input shapes {index} and {other_index} must not share a replay identity"
                );
            }
        }
    }
    for (index, digest) in routed.iter().enumerate() {
        for (other_index, other) in routed.iter().enumerate() {
            if index != other_index {
                assert_ne!(
                    digest, other,
                    "route-bound tool input shapes {index} and {other_index} must not share a replay identity"
                );
            }
        }
    }
}
