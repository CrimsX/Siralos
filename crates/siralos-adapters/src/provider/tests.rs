//! Adapter tests for the R7.1 deterministic fake provider.

use serde_json::{Value, json};
use siralos_core::provider::{
    AssistantToolCallInput, CancellationToken, ConversationItem, ModelEvent,
    ModelProvider, ModelRequest, ProviderEvent, ToolCallInput, ToolDefinition,
    ToolExecutionResult, validate_external_event,
};

use super::deterministic_fake::{
    DETERMINISTIC_FAKE_PROVIDER_ID, DeterministicFakeProvider,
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

#[test]
fn external_validation_uses_the_production_validator() {
    assert_eq!(
        validate_external_event(&json!({"type": "completed", "x": 1})),
        Ok(ModelEvent::Completed)
    );
}

// ---------------------------------------------------------------------------
// Provider observation hooks.
// ---------------------------------------------------------------------------

#[test]
fn usage_observation_is_set_on_success_and_cleared_on_other_terminals() {
    let hooks = super::ObservationHooks::default();
    let success_body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":40}}}"#;
    super::observe_outcome(&hooks, Some(200), success_body);
    let observation = hooks.take_usage_observation().expect("observation");
    assert_eq!(observation.input_tokens, Some(100));
    assert_eq!(observation.output_tokens, Some(20));
    assert_eq!(observation.cached_tokens, Some(40));
    assert_eq!(hooks.take_usage_observation(), None);

    // A later terminal failure clears a stale success observation instead of
    // leaving it to be attributed to the failed round.
    super::observe_outcome(&hooks, Some(200), success_body);
    super::observe_outcome(
        &hooks,
        Some(503),
        r#"{"error":"upstream unavailable"}"#,
    );
    assert_eq!(hooks.take_usage_observation(), None);

    // A 2xx whose body is not a replayable completion is also not observed.
    super::observe_outcome(&hooks, Some(200), success_body);
    super::observe_outcome(&hooks, Some(200), "not json");
    assert_eq!(hooks.take_usage_observation(), None);

    // The evidence path (protocol/validation failures) clears as well.
    super::observe_outcome(&hooks, Some(200), success_body);
    super::observe_evidence_outcome(&hooks);
    assert_eq!(hooks.take_usage_observation(), None);
}

#[test]
fn round_millis_records_with_usage_and_clears_on_other_terminals() {
    let hooks = super::ObservationHooks::default();
    let success_body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":20}}"#;
    // A round that never began records no time: nothing is fabricated from
    // a missing start.
    super::observe_outcome(&hooks, Some(200), success_body);
    assert_eq!(hooks.take_round_millis(), None);
    assert!(hooks.take_usage_observation().is_some());

    // A replayable round consumes its start time and reports it once.
    hooks.begin_round();
    super::observe_outcome(&hooks, Some(200), success_body);
    assert!(hooks.take_round_millis().is_some());
    assert_eq!(
        hooks.take_round_millis(),
        None,
        "one round is attributed once"
    );

    // A failed round consumes the start and records nothing.
    hooks.begin_round();
    super::observe_outcome(
        &hooks,
        Some(503),
        r#"{"error":"upstream unavailable"}"#,
    );
    assert_eq!(hooks.take_round_millis(), None);

    // The evidence path clears a recorded time alongside the observation.
    hooks.begin_round();
    super::observe_outcome(&hooks, Some(200), success_body);
    super::observe_evidence_outcome(&hooks);
    assert_eq!(hooks.take_round_millis(), None);
}
