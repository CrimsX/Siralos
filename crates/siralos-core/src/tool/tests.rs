//! Focused core tool-loop tests.
//!
//! These tests exercise the production registry, round, session, and
//! permission machinery through the pull-based conversation boundary.
//! Exact message/order assertions are intentional: the frozen contract
//! is observable behavior, not `is_ok()` shape.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::{Value, json};

use crate::provider::{
    AssistantToolCallInput, CancellationSignal, ConversationItem, ModelEvent,
    ModelProvider, ModelRequest, ProviderEvent, ToolCallInput, ToolDefinition,
    ToolExecutionResult,
};
use crate::tool::approval::{
    ApprovalPreparation, ApprovalPreview, ApprovalRequest, ApprovalVerdict,
    MAX_APPROVAL_FEEDBACK_BYTES, PreparedAction, SharedApprovalResolver,
};
use crate::tool::capability::CapabilityId;
use crate::tool::events::ToolLoopEvent;
use crate::tool::hook::{
    PreToolUseDecision, PreToolUseHooks, SharedPreToolUseHooks,
};
use crate::tool::permission::ApprovalMode;
use crate::tool::registry::{ApprovedToolSurface, Tool, ToolRegistry};
use crate::tool::session::{
    ApplicationProjectionConfig, CompactionError, Conversation,
    MAX_COMPACTION_SUMMARY_BYTES, RewindError,
};

fn capability(value: &str) -> CapabilityId {
    CapabilityId::parse(value).unwrap()
}

fn static_workspace_read() -> &'static CapabilityId {
    static CAPABILITY: std::sync::OnceLock<CapabilityId> =
        std::sync::OnceLock::new();
    CAPABILITY.get_or_init(|| capability("workspace.read"))
}

#[derive(Clone)]
struct FixedTool {
    name: String,
    result: ToolExecutionResult,
    calls: Rc<Cell<usize>>,
}

impl FixedTool {
    fn new(name: &str, result: ToolExecutionResult) -> Self {
        Self { name: name.to_owned(), result, calls: Rc::new(Cell::new(0)) }
    }
}

impl Tool for FixedTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.clone(),
            description: format!("stub {}", self.name),
            input_schema: json!({}),
        }
    }

    fn capability(&self) -> &CapabilityId {
        static_workspace_read()
    }

    fn execute(
        &self,
        _input: &Value,
        _cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        self.calls.set(self.calls.get() + 1);
        self.result.clone()
    }
}

struct EntryValidatingTool {
    entered: Rc<Cell<bool>>,
    worked: Rc<Cell<bool>>,
}

impl Tool for EntryValidatingTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "strict.tool".to_owned(),
            description: "strict stub".to_owned(),
            input_schema: json!({}),
        }
    }

    fn capability(&self) -> &CapabilityId {
        static_workspace_read()
    }

    fn execute(
        &self,
        input: &Value,
        _cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        self.entered.set(true);
        if !input.is_object() {
            return ToolExecutionResult::InvalidInput {
                message: "Input must be an object.".to_owned(),
            };
        }
        self.worked.set(true);
        ToolExecutionResult::Success {
            output: json!({ "ok": true }),
            summary: "ok".to_owned(),
        }
    }
}

struct TurnScriptProvider {
    turns: Vec<Vec<ProviderEvent>>,
    next: Cell<usize>,
    request_count: Rc<Cell<usize>>,
    requests: Rc<RefCell<Vec<ModelRequest>>>,
}

impl TurnScriptProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
        Self {
            turns,
            next: Cell::new(0),
            request_count: Rc::new(Cell::new(0)),
            requests: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn request_count(&self) -> usize {
        self.request_count.get()
    }

    fn requests(&self) -> Rc<RefCell<Vec<ModelRequest>>> {
        Rc::clone(&self.requests)
    }
}

impl ModelProvider for TurnScriptProvider {
    type Stream<'a>
        = std::vec::IntoIter<ProviderEvent>
    where
        Self: 'a;

    fn id(&self) -> &str {
        "turn-script"
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancellation: crate::provider::CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        self.request_count.set(self.request_count.get() + 1);
        self.requests.borrow_mut().push(request.clone());
        let index = self.next.get().min(self.turns.len().saturating_sub(1));
        self.next.set(index + 1);
        self.turns[index].clone().into_iter()
    }
}

fn completed() -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::Completed)
}

fn text(value: &str) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::TextDelta { text: value.to_owned() })
}

fn tool_call(call_id: &str, tool_name: &str, input: Value) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::ToolCall {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        input: ToolCallInput::from_value(input),
    })
}

fn ordered_tool_call(
    call_id: &str,
    tool_name: &str,
    input: Value,
    ordered_json: &str,
) -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::ToolCall {
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        input: ToolCallInput::from_ordered_json(
            input,
            ordered_json.to_owned(),
        ),
    })
}

fn registry(tools: Vec<Box<dyn Tool>>) -> ToolRegistry {
    ToolRegistry::new(tools).unwrap()
}

fn boxed(tool: impl Tool + 'static) -> Box<dyn Tool> {
    Box::new(tool)
}

fn run_to_end<P: ModelProvider>(
    application: &mut Conversation<'_, P>,
) -> Vec<ToolLoopEvent> {
    let mut events = Vec::new();
    while let Some(event) = application.poll_event() {
        events.push(event);
    }
    events
}

fn result_in_history<'a>(
    history: &'a [ConversationItem],
    call_id: &str,
) -> Option<&'a ToolExecutionResult> {
    history.iter().find_map(|item| match item {
        ConversationItem::ToolResult {
            call_id: item_call_id, result, ..
        } if item_call_id == call_id => Some(result),
        _ => None,
    })
}

fn success_result() -> ToolExecutionResult {
    ToolExecutionResult::Success {
        output: json!({ "ok": true }),
        summary: "ok".to_owned(),
    }
}

#[test]
fn terminal_text_turn_commits_assistant_and_completes() {
    let provider = TurnScriptProvider::new(vec![vec![
        text("one"),
        text("two"),
        completed(),
    ]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(
        events,
        vec![
            ToolLoopEvent::ResponseStarted,
            ToolLoopEvent::TextDelta { text: "one".to_owned() },
            ToolLoopEvent::TextDelta { text: "two".to_owned() },
            ToolLoopEvent::ResponseCompleted,
        ]
    );
    assert_eq!(app.history().len(), 2);
    assert!(matches!(
        &app.history()[1],
        ConversationItem::AssistantMessage { content } if content == "onetwo"
    ));
}

#[test]
fn provider_failure_is_terminal_and_commits_nothing() {
    let provider = TurnScriptProvider::new(vec![vec![ProviderEvent::Failed(
        "provider exploded".to_owned(),
    )]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert!(matches!(
        events.last(),
        Some(ToolLoopEvent::ResponseFailed { message })
            if message == "provider exploded"
    ));
    assert_eq!(app.history().len(), 1);
}

#[test]
fn the_keep_alive_tick_applies_when_enabled_on_the_conversation() {
    // The tick appears when the conversation asked for it, and never when it
    // did not (which is what keeps the pinned event sequences byte-identical).
    let script =
        || TurnScriptProvider::new(vec![vec![text("hi"), completed()]]);

    let provider = script();
    let tool_registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &tool_registry, None, None);
    app.enable_provider_progress_ticks();
    app.send_prompt("hello".to_owned()).unwrap();
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseStarted));
    assert_eq!(
        app.poll_event(),
        Some(ToolLoopEvent::ProviderPending),
        "the keep-alive arrives BEFORE the first provider event"
    );

    // Without the opt-in the same turn carries no tick at all.
    let provider = script();
    let tool_registry = registry(vec![]);
    let mut plain = Conversation::new(&provider, &tool_registry, None, None);
    plain.send_prompt("hello".to_owned()).unwrap();
    assert_eq!(plain.poll_event(), Some(ToolLoopEvent::ResponseStarted));
    assert_eq!(
        plain.poll_event(),
        Some(ToolLoopEvent::TextDelta { text: "hi".to_owned() }),
        "the default path is unchanged: no tick, straight to the answer"
    );
}
#[test]
fn single_flight_rejects_while_responding_and_recovers_after_drop() {
    let provider = TurnScriptProvider::new(vec![vec![completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("first".to_owned()).unwrap();
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseStarted));
    assert!(app.is_responding());
    let error = app
        .send_prompt("second".to_owned())
        .expect_err("second prompt must be rejected");
    assert_eq!(error.message(), "Siralos is already responding to a prompt.");
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseCompleted));
    assert!(app.is_responding());
    assert_eq!(app.poll_event(), None);
    assert!(!app.is_responding());
    app.send_prompt("second".to_owned()).unwrap();
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseStarted));
}

#[test]
fn pre_cancelled_prompt_emits_cancelled_without_provider_use() {
    let provider = TurnScriptProvider::new(vec![vec![completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseStarted));
    app.cancel();
    assert_eq!(app.poll_event(), Some(ToolLoopEvent::ResponseCancelled));
    assert_eq!(provider.request_count(), 0);
    assert_eq!(app.history().len(), 1);
}

#[test]
fn unknown_tool_pairs_failed_result_and_provider_recovers() {
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "mystery.tool", json!({})), completed()],
        vec![text("recovered"), completed()],
    ]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    let failed = events.iter().find_map(|event| match event {
        ToolLoopEvent::ToolFailed { call_id, tool_name, message }
            if call_id == "c1" && tool_name == "mystery.tool" =>
        {
            Some(message.as_str())
        }
        _ => None,
    });
    assert_eq!(failed, Some("Unknown tool: mystery.tool."));
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Failed { message })
            if message == "Unknown tool: mystery.tool."
    ));
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCompleted));
    assert_eq!(app.completed_tool_rounds(), 1);
}

#[test]
fn projected_surface_denies_hidden_tool_before_execution() {
    let tool = FixedTool::new("plain.tool", success_result());
    let calls = tool.calls.clone();
    let surface = Some(ApprovedToolSurface::new(Vec::new()));
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "plain.tool", json!({})), completed()],
        vec![text("recovered"), completed()],
    ]);
    let registry = registry(vec![boxed(tool.clone())]);
    let mut app = Conversation::new(&provider, &registry, surface, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "hidden");
    let message = events.iter().find_map(|event| match event {
        ToolLoopEvent::ToolFailed { message, .. } => Some(message.as_str()),
        _ => None,
    });
    assert_eq!(
        message,
        Some(
            "Tool plain.tool is not in the projected tool schema for this session and was denied before execution."
        )
    );
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { .. })
    ));
}

#[test]
fn allow_gate_invokes_tool_exactly_once() {
    let tool = FixedTool::new("plain.tool", success_result());
    let calls = tool.calls.clone();
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "plain.tool", json!({})), completed()],
        vec![text("done"), completed()],
    ]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(calls.get(), 1);
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolCompleted { call_id, tool_name, summary }
            if call_id == "c1" && tool_name == "plain.tool" && summary == "ok"
    )));
}

#[test]
fn invalid_input_enters_tool_boundary_but_not_substantive_work() {
    let entered = Rc::new(Cell::new(false));
    let worked = Rc::new(Cell::new(false));
    let tool = EntryValidatingTool {
        entered: entered.clone(),
        worked: worked.clone(),
    };
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "strict.tool", json!(42)), completed()],
        vec![completed()],
    ]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert!(entered.get(), "Tool.execute must be invoked");
    assert!(!worked.get(), "substantive work must not run");
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolFailed { call_id, message, .. }
            if call_id == "c1" && message == "Input must be an object."
    )));
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::InvalidInput { message })
            if message == "Input must be an object."
    ));
}

#[test]
fn sequential_tool_calls_pair_results_in_emission_order() {
    let first = FixedTool::new("a.tool", success_result());
    let second = FixedTool::new("b.tool", success_result());
    let provider = TurnScriptProvider::new(vec![
        vec![
            tool_call("c1", "a.tool", json!({"n": 1})),
            tool_call("c2", "b.tool", json!({"n": 2})),
            completed(),
        ],
        vec![text("done"), completed()],
    ]);
    let registry = registry(vec![boxed(first), boxed(second)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    let history = app.history();
    assert_eq!(history.len(), 6);
    assert!(matches!(
        &history[1],
        ConversationItem::AssistantToolCall { call_id, tool_name, .. }
            if call_id == "c1" && tool_name == "a.tool"
    ));
    assert!(matches!(
        &history[2],
        ConversationItem::AssistantToolCall { call_id, tool_name, .. }
            if call_id == "c2" && tool_name == "b.tool"
    ));
    assert!(matches!(
        &history[3],
        ConversationItem::ToolResult { call_id, tool_name, .. }
            if call_id == "c1" && tool_name == "a.tool"
    ));
    assert!(matches!(
        &history[4],
        ConversationItem::ToolResult { call_id, tool_name, .. }
            if call_id == "c2" && tool_name == "b.tool"
    ));
    assert!(matches!(
        &history[5],
        ConversationItem::AssistantMessage { content } if content == "done"
    ));
    let started: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ToolLoopEvent::ToolStarted { call_id, .. } => {
                Some(call_id.as_str())
            }
            _ => None,
        })
        .collect();
    let completed_calls: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ToolLoopEvent::ToolCompleted { call_id, .. } => {
                Some(call_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(started, ["c1", "c2"]);
    assert_eq!(completed_calls, ["c1", "c2"]);
}

#[test]
fn cancellation_between_calls_pairs_skipped_tail() {
    let first = FixedTool::new("a.tool", success_result());
    let second = FixedTool::new("b.tool", success_result());
    let second_calls = second.calls.clone();
    let provider = TurnScriptProvider::new(vec![vec![
        tool_call("c1", "a.tool", json!({})),
        tool_call("c2", "b.tool", json!({})),
        completed(),
    ]]);
    let registry = registry(vec![boxed(first), boxed(second)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let mut events = Vec::new();
    while let Some(event) = app.poll_event() {
        events.push(event.clone());
        if matches!(
            event,
            ToolLoopEvent::ToolCompleted { call_id, .. }
                if call_id == "c1"
        ) {
            app.cancel();
        }
    }
    assert_eq!(second_calls.get(), 0);
    assert!(matches!(events.last(), Some(ToolLoopEvent::ResponseCancelled)));
    assert!(matches!(
        result_in_history(app.history(), "c2"),
        Some(ToolExecutionResult::Cancelled { message })
            if message == "The tool call was cancelled before it executed."
    ));
}

#[test]
fn tool_returned_cancelled_stops_round_and_response() {
    let cancelled = FixedTool::new(
        "cancel.tool",
        ToolExecutionResult::Cancelled {
            message: "tool cancelled".to_owned(),
        },
    );
    let later = FixedTool::new("later.tool", success_result());
    let later_calls = later.calls.clone();
    let provider = TurnScriptProvider::new(vec![vec![
        tool_call("c1", "cancel.tool", json!({})),
        tool_call("c2", "later.tool", json!({})),
        completed(),
    ]]);
    let registry = registry(vec![boxed(cancelled), boxed(later)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(later_calls.get(), 0);
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolCancelled { call_id, .. } if call_id == "c1"
    )));
    assert!(matches!(
        result_in_history(app.history(), "c2"),
        Some(ToolExecutionResult::Cancelled { message })
            if message == "The tool call was cancelled before it executed."
    ));
}

#[test]
fn round_budget_zero_blocks_the_requested_round() {
    let tool = FixedTool::new("a.tool", success_result());
    let calls = tool.calls.clone();
    let provider = TurnScriptProvider::new(vec![vec![
        tool_call("c1", "a.tool", json!({})),
        completed(),
    ]]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, Some(0.0));
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(calls.get(), 0);
    assert!(matches!(
        events.last(),
        Some(ToolLoopEvent::ResponseFailed { message })
            if message == "Siralos reached the maximum of 0 tool rounds; the requested tool round was not executed."
    ));
    assert_eq!(app.history().len(), 1);
}

#[test]
fn final_answer_after_last_permitted_round_succeeds() {
    let tool = FixedTool::new("a.tool", success_result());
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "a.tool", json!({})), completed()],
        vec![text("final answer"), completed()],
    ]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, Some(1.0));
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCompleted));
    assert_eq!(app.completed_tool_rounds(), 1);
    assert_eq!(app.history().len(), 4);
}

#[test]
fn mixed_success_turn_commits_assistant_before_round() {
    let tool = FixedTool::new("a.tool", success_result());
    let provider = TurnScriptProvider::new(vec![
        vec![
            text("thinking"),
            tool_call("c1", "a.tool", json!({})),
            completed(),
        ],
        vec![text("done"), completed()],
    ]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    let history = app.history();
    assert_eq!(history.len(), 5);
    assert!(matches!(
        &history[1],
        ConversationItem::AssistantMessage { content } if content == "thinking"
    ));
    assert!(matches!(
        &history[2],
        ConversationItem::AssistantToolCall { call_id, .. } if call_id == "c1"
    ));
    assert!(matches!(
        &history[3],
        ConversationItem::ToolResult { call_id, .. } if call_id == "c1"
    ));
    assert!(matches!(
        &history[4],
        ConversationItem::AssistantMessage { content } if content == "done"
    ));
}

#[test]
fn mixed_cancelled_turn_keeps_round_but_drops_assistant_text() {
    let tool = FixedTool::new(
        "cancel.tool",
        ToolExecutionResult::Cancelled { message: "cancelled".to_owned() },
    );
    let provider = TurnScriptProvider::new(vec![vec![
        text("thinking"),
        tool_call("c1", "cancel.tool", json!({})),
        completed(),
    ]]);
    let registry = registry(vec![boxed(tool)]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCancelled));
    let history = app.history();
    assert_eq!(history.len(), 3);
    assert!(!matches!(history[1], ConversationItem::AssistantMessage { .. }));
}

#[test]
fn tool_result_statuses_map_to_the_closed_event_surface() {
    let cases: Vec<(ToolExecutionResult, ToolLoopEvent)> = vec![
        (
            success_result(),
            ToolLoopEvent::ToolCompleted {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                summary: "ok".to_owned(),
            },
        ),
        (
            ToolExecutionResult::InvalidInput { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::Denied { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::Conflict { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::Failed { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::Cancelled { message: "m".to_owned() },
            ToolLoopEvent::ToolCancelled {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
            },
        ),
        (
            ToolExecutionResult::TimedOut { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::OutputLimit { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::SandboxDenied { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::SandboxUnavailable {
                message: "m".to_owned(),
            },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::WorkspaceViolation {
                message: "m".to_owned(),
            },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
        (
            ToolExecutionResult::Unavailable { message: "m".to_owned() },
            ToolLoopEvent::ToolFailed {
                call_id: "c1".to_owned(),
                tool_name: "stub.tool".to_owned(),
                message: "m".to_owned(),
            },
        ),
    ];
    for (result, expected_event) in cases {
        let tool = FixedTool::new("stub.tool", result);
        let registry = registry(vec![boxed(tool)]);
        let provider = TurnScriptProvider::new(vec![vec![
            tool_call("c1", "stub.tool", json!({})),
            completed(),
        ]]);
        let mut app = Conversation::new(&provider, &registry, None, None);
        app.send_prompt("hello".to_owned()).unwrap();
        let events = run_to_end(&mut app);
        assert!(events.contains(&expected_event), "{events:?}");
    }
}

#[test]
fn display_input_uses_host_supplied_object_key_order() {
    let tool = FixedTool::new("display.tool", success_result());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![vec![
        ordered_tool_call(
            "c1",
            "display.tool",
            json!({ "a": 1, "z": 2 }),
            r#"{"z":2,"a":1}"#,
        ),
        completed(),
    ]]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    let started = events.iter().find_map(|event| match event {
        ToolLoopEvent::ToolStarted { display_input, .. } => {
            Some(display_input)
        }
        _ => None,
    });
    let expected = r#"{"z":2,"a":1}"#.encode_utf16().collect::<Vec<_>>();
    assert_eq!(started.unwrap().units(), expected);
}

struct PanicTool;

impl Tool for PanicTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "panic.tool".to_owned(),
            description: "panic stub".to_owned(),
            input_schema: json!({}),
        }
    }

    fn capability(&self) -> &CapabilityId {
        static_workspace_read()
    }

    fn execute(
        &self,
        _input: &Value,
        _cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        panic!("tool implementation panic")
    }
}

#[test]
fn over_budget_round_executes_zero_tools() {
    let tool = FixedTool::new("a.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "a.tool", json!({})), completed()],
        vec![tool_call("c2", "a.tool", json!({})), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, Some(1.0));
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(calls.get(), 1);
    assert!(matches!(
        events.last(),
        Some(ToolLoopEvent::ResponseFailed { message })
            if message == "Siralos reached the maximum of 1 tool rounds; the requested tool round was not executed."
    ));
    assert_eq!(app.history().len(), 3);
}

#[test]
fn provider_failure_after_a_round_retains_the_paired_transcript() {
    let tool = FixedTool::new("a.tool", success_result());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "a.tool", json!({})), completed()],
        vec![ProviderEvent::Failed("provider exploded".to_owned())],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(
        events.last(),
        Some(&ToolLoopEvent::ResponseFailed {
            message: "provider exploded".to_owned()
        })
    );
    assert_eq!(app.history().len(), 3);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

struct SuccessfulCallGuidance {
    calls: Rc<RefCell<Vec<(String, Value)>>>,
}

impl SuccessfulCallGuidance {
    fn new() -> Self {
        Self { calls: Rc::new(RefCell::new(Vec::new())) }
    }
}

impl crate::tool::guidance::ToolCallGuidance for SuccessfulCallGuidance {
    fn reminders_after_success(
        &self,
        tool_name: &str,
        input: &Value,
    ) -> Vec<String> {
        self.calls.borrow_mut().push((tool_name.to_owned(), input.clone()));
        vec!["Host reminder: Use the scoped guide.".to_owned()]
    }
}

#[test]
fn successful_call_guidance_is_appended_after_results_for_the_next_request() {
    let probe = Rc::new(SuccessfulCallGuidance::new());
    let registry =
        registry(vec![boxed(FixedTool::new("read", success_result()))]);
    let provider = TurnScriptProvider::new(vec![
        vec![
            tool_call("c1", "read", json!({"path": "sub/file"})),
            completed(),
        ],
        vec![text("done"), completed()],
    ]);
    let requests = provider.requests();
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_tool_call_guidance(
            Rc::clone(&probe) as crate::tool::guidance::SharedToolCallGuidance
        );
    app.send_prompt("go".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));

    let recorded = probe.calls.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, "read");
    assert_eq!(recorded[0].1, json!({"path": "sub/file"}));
    drop(recorded);

    let raw = app.history();
    assert_eq!(raw.len(), 5);
    assert!(matches!(&raw[0], ConversationItem::UserMessage { .. }));
    assert!(matches!(&raw[1], ConversationItem::AssistantToolCall { .. }));
    assert!(matches!(&raw[2], ConversationItem::ToolResult { .. }));
    assert!(matches!(
        &raw[3],
        ConversationItem::HostReminder { content }
            if content == "Host reminder: Use the scoped guide."
    ));
    assert!(matches!(
        &raw[4],
        ConversationItem::AssistantMessage { content } if content == "done"
    ));
    let captured = requests.borrow();
    assert_eq!(captured.len(), 2);
    assert!(matches!(
        captured[1].messages.last(),
        Some(ConversationItem::HostReminder { content })
            if content == "Host reminder: Use the scoped guide."
    ));
    assert_eq!(
        crate::provider::validate_conversation_items(&captured[1].messages),
        Ok(())
    );
}

#[test]
fn failed_calls_do_not_invoke_or_commit_call_guidance() {
    let probe = Rc::new(SuccessfulCallGuidance::new());
    let tool = FixedTool::new(
        "read",
        ToolExecutionResult::Failed { message: "read failed".to_owned() },
    );
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "read", json!({})), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_tool_call_guidance(
            Rc::clone(&probe) as crate::tool::guidance::SharedToolCallGuidance
        );
    app.send_prompt("go".to_owned()).unwrap();
    let _ = run_to_end(&mut app);
    assert!(probe.calls.borrow().is_empty());
    assert!(
        app.history().iter().all(|item| !matches!(
            item,
            ConversationItem::HostReminder { .. }
        ))
    );
}

fn compactable_history() -> Vec<ConversationItem> {
    vec![
        ConversationItem::HostReminder {
            content: "Leading reminder.".to_owned(),
        },
        ConversationItem::UserMessage { content: "opening".to_owned() },
        ConversationItem::AssistantToolCall {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            input: AssistantToolCallInput::Present(json!({"path": "first"})),
        },
        ConversationItem::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            result: success_result(),
        },
        ConversationItem::AssistantMessage {
            content: "opening answer".to_owned(),
        },
        ConversationItem::UserMessage { content: "middle one".to_owned() },
        ConversationItem::AssistantMessage {
            content: "middle one answer".to_owned(),
        },
        ConversationItem::UserMessage { content: "middle two".to_owned() },
        ConversationItem::AssistantMessage {
            content: "middle two answer".to_owned(),
        },
        ConversationItem::UserMessage { content: "middle three".to_owned() },
        ConversationItem::AssistantMessage {
            content: "middle three answer".to_owned(),
        },
        ConversationItem::UserMessage { content: "middle four".to_owned() },
        ConversationItem::AssistantMessage {
            content: "middle four answer".to_owned(),
        },
        ConversationItem::UserMessage { content: "current".to_owned() },
        ConversationItem::AssistantMessage {
            content: "current answer".to_owned(),
        },
    ]
}

fn summary_error_for(events: Vec<ProviderEvent>) -> CompactionError {
    let provider = TurnScriptProvider::new(vec![events]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(compactable_history()).unwrap();
    app.compact_history().expect_err("summary must fail")
}

#[test]
fn manual_compaction_keeps_raw_history_and_projects_summary_then_tail() {
    let provider = TurnScriptProvider::new(vec![
        vec![text("Pending: finish the task."), completed()],
        vec![text("answer to next"), completed()],
    ]);
    let requests = provider.requests();
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let raw = compactable_history();
    app.seed_history(raw.clone()).unwrap();

    let report = app.compact_history().expect("compactable history");
    assert_eq!(report.summarized_items, 5);
    assert_eq!(report.retained_items, 10);
    assert!(!report.truncated);
    assert!(report.summary_bytes <= MAX_COMPACTION_SUMMARY_BYTES);
    assert!(report.message().contains("Raw history"));
    assert_eq!(app.history(), raw.as_slice());
    assert!(app.last_projection().is_none());

    {
        let captured = requests.borrow();
        assert_eq!(captured.len(), 1);
        assert!(captured[0].tools.is_empty());
        assert_eq!(captured[0].system, None);
        assert_eq!(captured[0].messages.len(), raw.len() + 1);
        assert!(matches!(
            captured[0].messages.last(),
            Some(ConversationItem::HostReminder { content })
                if content.contains("Produce a concise summary")
        ));
        assert_eq!(
            crate::provider::validate_conversation_items(
                &captured[0].messages
            ),
            Ok(())
        );
    }

    app.send_prompt("next prompt".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    let captured = requests.borrow();
    assert_eq!(captured.len(), 2);
    let request = &captured[1];
    assert_eq!(request.messages.len(), 12);
    assert_eq!(&request.messages[..2], &raw[..2]);
    assert!(matches!(
        &request.messages[2],
        ConversationItem::HostReminder { content }
            if content.starts_with("Host reminder: Earlier conversation summary")
                && content.contains("Pending: finish the task.")
    ));
    assert_eq!(&request.messages[3..11], &raw[7..15]);
    assert_eq!(
        request.messages.last(),
        Some(&ConversationItem::UserMessage {
            content: "next prompt".to_owned(),
        })
    );
    assert!(request.messages.iter().all(|item| !matches!(
        item,
        ConversationItem::AssistantToolCall { .. }
            | ConversationItem::ToolResult { .. }
    )));
    drop(captured);

    assert_eq!(&app.history()[..raw.len()], raw.as_slice());
    assert_eq!(app.history().len(), raw.len() + 2);
    assert!(matches!(
        app.history().last(),
        Some(ConversationItem::AssistantMessage { content })
            if content == "answer to next"
    ));
}

#[test]
fn compaction_rejects_summary_tool_calls_without_executing_them() {
    let tool = FixedTool::new("read", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "read", json!({})), completed()],
        vec![text("normal answer"), completed()],
    ]);
    let requests = provider.requests();
    let mut app = Conversation::new(&provider, &registry, None, None);
    let raw = compactable_history();
    app.seed_history(raw.clone()).unwrap();

    assert_eq!(app.compact_history(), Err(CompactionError::ToolCalls));
    assert_eq!(calls.get(), 0);
    assert_eq!(app.history(), raw.as_slice());

    app.send_prompt("continue".to_owned()).unwrap();
    let _ = run_to_end(&mut app);
    let captured = requests.borrow();
    assert_eq!(captured.len(), 2);
    assert_eq!(&captured[1].messages[..raw.len()], raw.as_slice());
    assert!(matches!(
        captured[1].messages.last(),
        Some(ConversationItem::UserMessage { content }) if content == "continue"
    ));
    assert!(captured[1].messages.iter().all(|item| !matches!(
        item,
        ConversationItem::HostReminder { content }
            if content.starts_with("Host reminder: Earlier conversation summary")
    )));
}

#[test]
fn compaction_rejects_empty_output_output_limit_provider_failure_and_cancel() {
    assert_eq!(
        summary_error_for(vec![completed()]),
        CompactionError::EmptySummary
    );
    assert_eq!(
        summary_error_for(vec![ProviderEvent::OutputLimit, completed()]),
        CompactionError::OutputLimit
    );
    assert_eq!(
        summary_error_for(vec![ProviderEvent::Failed(
            "summary exploded".to_owned()
        )]),
        CompactionError::Provider("summary exploded".to_owned())
    );
    assert_eq!(
        summary_error_for(vec![ProviderEvent::Cancelled {
            message: "aborted".to_owned(),
        }]),
        CompactionError::Cancelled
    );
}

#[test]
fn compaction_summary_is_bounded_and_reports_truncation() {
    let oversized = "x".repeat(MAX_COMPACTION_SUMMARY_BYTES + 512);
    let provider = TurnScriptProvider::new(vec![
        vec![text(&oversized), completed()],
        vec![text("done"), completed()],
    ]);
    let requests = provider.requests();
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(compactable_history()).unwrap();

    let report = app.compact_history().expect("bounded summary");
    assert!(report.truncated);
    assert_eq!(report.summary_bytes, MAX_COMPACTION_SUMMARY_BYTES);
    app.send_prompt("after truncation".to_owned()).unwrap();
    let _ = run_to_end(&mut app);
    let captured = requests.borrow();
    let summary = captured[1]
        .messages
        .iter()
        .find_map(|item| match item {
            ConversationItem::HostReminder { content }
                if content
                    .contains("Summary truncated at the Host bound.") =>
            {
                Some(content)
            }
            _ => None,
        })
        .expect("bounded summary reminder");
    assert_eq!(summary.len(), MAX_COMPACTION_SUMMARY_BYTES);
}

#[test]
fn compaction_refuses_empty_short_busy_and_already_compacted_spans() {
    let provider = TurnScriptProvider::new(vec![
        vec![text("summary"), completed()],
        vec![text("answer"), completed()],
    ]);
    let requests = provider.requests();
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    assert_eq!(app.compact_history(), Err(CompactionError::EmptyHistory));

    app.seed_history(vec![
        ConversationItem::UserMessage { content: "one".to_owned() },
        ConversationItem::AssistantMessage { content: "done".to_owned() },
    ])
    .unwrap();
    assert_eq!(app.compact_history(), Err(CompactionError::NothingToCompact));

    let raw = compactable_history();
    app.seed_history(raw.clone()).unwrap();
    app.compact_history().expect("first compaction");
    assert_eq!(app.compact_history(), Err(CompactionError::AlreadyCompacted));
    assert_eq!(requests.borrow().len(), 1);

    app.clear_conversation().unwrap();
    assert_eq!(app.compact_history(), Err(CompactionError::EmptyHistory));
    app.seed_history(raw.clone()).unwrap();
    app.send_prompt("after reseed".to_owned()).unwrap();
    let _ = run_to_end(&mut app);
    let captured = requests.borrow();
    assert_eq!(captured.len(), 2);
    assert_eq!(&captured[1].messages[..raw.len()], raw.as_slice());
    assert_eq!(
        captured[1]
            .messages
            .iter()
            .filter(|item| matches!(
                item,
                ConversationItem::HostReminder { .. }
            ))
            .count(),
        1,
        "reseeding must discard the session-local summary"
    );
}

#[test]
fn compaction_refuses_while_a_response_is_active() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("busy answer"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(compactable_history()).unwrap();
    app.send_prompt("busy".to_owned()).unwrap();
    assert_eq!(app.compact_history(), Err(CompactionError::AlreadyResponding));
    let _ = run_to_end(&mut app);
}

#[test]
fn pruning_raw_history_invalidates_the_compaction_view() {
    let content = "c".repeat(130_000);
    let mut raw = Vec::new();
    for turn in 0..4 {
        raw.push(ConversationItem::UserMessage {
            content: format!("turn {turn} {content}"),
        });
        raw.push(ConversationItem::AssistantMessage {
            content: content.clone(),
        });
    }
    let provider = TurnScriptProvider::new(vec![
        vec![text("compressed"), completed()],
        vec![text("done"), completed()],
    ]);
    let requests = provider.requests();
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(raw.clone()).unwrap();
    let report = app.compact_history().expect("compaction");
    assert_eq!(report.summarized_items, 1);

    // This prompt forces the raw-history budget to prune the oldest turn,
    // which must discard the indices of the session-local summary view.
    app.send_prompt("p".repeat(10_000)).unwrap();
    let _ = run_to_end(&mut app);
    let captured = requests.borrow();
    assert_eq!(captured.len(), 2);
    let request = &captured[1];
    assert_eq!(request.messages.len(), 7);
    assert!(
        request.messages.iter().all(|item| !matches!(
            item,
            ConversationItem::HostReminder { .. }
        ))
    );
    assert!(matches!(
        request.messages.first(),
        Some(ConversationItem::UserMessage { content })
            if content.starts_with("turn 1 ")
    ));
    assert!(matches!(
        app.history().first(),
        Some(ConversationItem::UserMessage { content })
            if content.starts_with("turn 1 ")
    ));
}
#[test]
fn panicking_tool_becomes_a_recoverable_failed_result() {
    let registry = registry(vec![boxed(PanicTool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "panic.tool", json!({})), completed()],
        vec![text("recovered"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolFailed { call_id, message, .. }
            if call_id == "c1"
                && message == "The provider failed with an unknown error."
    )));
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Failed { message })
            if message == "The provider failed with an unknown error."
    ));
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCompleted));
}

#[test]
fn approval_resolver_is_asked_for_each_dispatch() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input.clone()), completed()],
            vec![tool_call("c2", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let decisions = Rc::new(RefCell::new(VecDeque::from([
        ApprovalVerdict::Approve,
        ApprovalVerdict::Deny,
    ])));
    let decisions_moved = decisions.clone();
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        decisions_moved
            .borrow_mut()
            .pop_front()
            .expect("one verdict per dispatch")
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);
    assert_eq!(calls.get(), 1, "only the approved dispatch executes");
    assert_eq!(prompts.get(), 2, "each dispatch is resolved separately");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
    assert!(matches!(
        result_in_history(app.history(), "c2"),
        Some(ToolExecutionResult::Denied { message })
            if message == "Capability workspace.read requires a one-time host approval for this exact action; the host denied the request, so the call was denied without execution."
    ));
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolCompleted { call_id, .. } if call_id == "c1"
    )));
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCompleted));
}

#[test]
fn approval_request_reports_the_current_task_revision() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let input = json!({"path": "a.txt"});
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_projection(
            crate::projection::ProjectionService::new(),
            ApplicationProjectionConfig {
                task_revision: Some(9),
                ..ApplicationProjectionConfig::default()
            },
        );
    let seen: Rc<RefCell<Option<ApprovalRequest>>> =
        Rc::new(RefCell::new(None));
    let seen_moved = seen.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |request| {
        *seen_moved.borrow_mut() = Some(request.clone());
        ApprovalVerdict::Deny
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "a denied dispatch never executes");
    let seen = seen.borrow();
    let request = seen.as_ref().expect("resolver was asked");
    assert_eq!(request.tool_name, "gated.tool");
    assert_eq!(request.task_revision, Some(9));
    assert_eq!(request.preview, stub_preview());
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { .. })
    ));
}

#[derive(Clone)]
struct ApprovalStubTool {
    calls: Rc<Cell<usize>>,
    preview: Option<ApprovalPreview>,
}

impl ApprovalStubTool {
    fn new(preview: Option<ApprovalPreview>) -> Self {
        Self { calls: Rc::new(Cell::new(0)), preview }
    }
}

impl Tool for ApprovalStubTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "gated.tool".to_owned(),
            description: "approval-gated stub".to_owned(),
            input_schema: json!({}),
        }
    }

    fn capability(&self) -> &CapabilityId {
        static_workspace_read()
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn approval_preview(&self, _input: &Value) -> Option<ApprovalPreview> {
        self.preview.clone()
    }

    fn execute(
        &self,
        _input: &Value,
        _cancellation: crate::provider::CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        self.calls.set(self.calls.get() + 1);
        success_result()
    }
}

fn stub_preview() -> ApprovalPreview {
    ApprovalPreview {
        title: "gated.tool preview".to_owned(),
        lines: vec!["line one".to_owned()],
    }
}

fn gated_app(
    tool: ApprovalStubTool,
    turns: Vec<Vec<ProviderEvent>>,
) -> (Conversation<'static, TurnScriptProvider>, Rc<Cell<usize>>) {
    // The application borrows its provider and registry; leaking
    // both keeps this helper total without lifetime plumbing in
    // every caller.
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(turns);
    let registry_static: &'static ToolRegistry = Box::leak(Box::new(registry));
    let provider_static: &'static TurnScriptProvider =
        Box::leak(Box::new(provider));
    let app = Conversation::new(provider_static, registry_static, None, None);
    (app, calls)
}

#[test]
fn resolver_approve_proceeds_in_the_same_dispatch() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 1, "approved dispatch executes once");
    assert_eq!(prompts.get(), 1, "exactly one prompt per dispatch");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn resolver_deny_denies_without_execution() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    app.set_approval_resolver(SharedApprovalResolver::new(|_| {
        ApprovalVerdict::Deny
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "denied dispatch never executes");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message == "Capability workspace.read requires a one-time host approval for this exact action; the host denied the request, so the call was denied without execution."
    ));
}

#[test]
fn resolver_deny_with_feedback_denies_and_returns_the_note() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    app.set_approval_resolver(SharedApprovalResolver::new(|_| {
        ApprovalVerdict::DenyWithFeedback("Use a smaller change.".to_owned())
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "feedback denial never executes");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("the host denied the request")
                && message.contains("Operator feedback: Use a smaller change.")
    ));
}

#[test]
fn approval_feedback_is_bounded_and_has_no_control_characters() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let feedback =
        format!("\u{7}{}", "x".repeat(MAX_APPROVAL_FEEDBACK_BYTES + 64));
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        ApprovalVerdict::DenyWithFeedback(feedback.clone())
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0);
    let Some(ToolExecutionResult::Denied { message }) =
        result_in_history(app.history(), "c1")
    else {
        panic!("feedback denial was not recorded");
    };
    let note =
        message.rsplit_once("Operator feedback: ").expect("feedback marker").1;
    assert_eq!(note.len(), MAX_APPROVAL_FEEDBACK_BYTES - 1);
    assert!(!note.chars().any(char::is_control));
}

#[test]
fn output_limit_tool_call_is_recorded_but_never_executed() {
    let tool = FixedTool::new("plain.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![
            tool_call("c1", "plain.tool", json!({"path": "a.txt"})),
            ProviderEvent::OutputLimit,
            completed(),
        ],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "a truncated tool call never executes");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Failed { message })
            if message.contains("The provider stopped at its output-length limit")
    ));
}

#[test]
fn repeated_identical_tool_calls_add_advisory_host_reminders() {
    let tool = FixedTool::new("repeat.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt", "limit": 2});
    let mut turns = Vec::new();
    for index in 0..8 {
        let ordered = if index % 2 == 0 {
            r#"{"path":"a.txt","limit":2}"#
        } else {
            r#"{"limit":2,"path":"a.txt"}"#
        };
        turns.push(vec![
            ordered_tool_call(
                &format!("c{index}"),
                "repeat.tool",
                input.clone(),
                ordered,
            ),
            completed(),
        ]);
    }
    turns.push(vec![text("done"), completed()]);
    let provider = TurnScriptProvider::new(turns);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 8, "the reminder never blocks execution");
    let reminders: Vec<&str> = app
        .history()
        .iter()
        .filter_map(|item| match item {
            ConversationItem::HostReminder { content } => {
                Some(content.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(reminders.len(), 3, "reminders at 3, 5, and 8 repeats");
    assert!(reminders[0].contains("repeating the exact same tool call"));
    assert!(reminders[1].contains("tool: repeat.tool"));
    assert!(reminders[1].contains("consecutive_calls: 5"));
    assert!(reminders[2].contains("consecutive_calls: 8"));
}

#[test]
fn repeat_reminder_chain_resets_on_a_new_user_prompt() {
    let tool = FixedTool::new("repeat.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("a1", "repeat.tool", input.clone()), completed()],
        vec![tool_call("a2", "repeat.tool", input.clone()), completed()],
        vec![text("first done"), completed()],
        vec![tool_call("b1", "repeat.tool", input), completed()],
        vec![text("second done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("first".to_owned()).unwrap();
    run_to_end(&mut app);
    app.send_prompt("second".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 3);
    assert!(
        !app.history()
            .iter()
            .any(|item| matches!(item, ConversationItem::HostReminder { .. })),
        "a new user prompt starts a fresh repeat chain"
    );
}

#[test]
fn unreviewable_gated_tool_denies_without_consulting_resolver() {
    let tool = ApprovalStubTool::new(None);
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0);
    assert_eq!(prompts.get(), 0, "unreviewable tools never prompt");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message == "Capability workspace.read requires approval, but this tool does not support a reviewable preparation protocol; the call was denied without execution."
    ));
}

#[test]
fn hook_approval_is_one_time_per_dispatch() {
    // Approving once authorizes one dispatch: an identical second
    // dispatch prompts again instead of reusing the first approval.
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input.clone()), completed()],
            vec![tool_call("c2", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 2, "each dispatch executes on its own approval");
    assert_eq!(prompts.get(), 2, "each dispatch prompts exactly once");
}

/// What the fixture's post-approval recheck answers.
#[derive(Clone, Default)]
enum RecheckOutcome {
    #[default]
    Accept,
    Refuse(String),
    Panic,
}

#[derive(Clone, Default)]
struct PreparedStubState {
    prepares: Rc<Cell<usize>>,
    executions: Rc<Cell<usize>>,
    releases: Rc<Cell<usize>>,
    unprepared_executions: Rc<Cell<usize>>,
    rechecks: Rc<Cell<usize>>,
    recheck: Rc<RefCell<RecheckOutcome>>,
    bindings: Rc<RefCell<VecDeque<String>>>,
    active_binding: Rc<RefCell<String>>,
    fail_prepare: Rc<Cell<bool>>,
    panic_preview: Rc<Cell<bool>>,
}

impl PreparedStubState {
    fn with_bindings(
        bindings: impl IntoIterator<Item = &'static str>,
    ) -> Self {
        let state = Self::default();
        state
            .bindings
            .borrow_mut()
            .extend(bindings.into_iter().map(str::to_owned));
        state
    }

    fn advance_binding(&self) {
        let next = self.bindings.borrow_mut().pop_front();
        let mut active = self.active_binding.borrow_mut();
        if let Some(next) = next {
            *active = next;
        } else if active.is_empty() {
            *active = "binding-default".to_owned();
        }
    }
}

struct PreparedReleaseGuard {
    releases: Rc<Cell<usize>>,
}

impl Drop for PreparedReleaseGuard {
    fn drop(&mut self) {
        self.releases.set(self.releases.get() + 1);
    }
}

struct PreparedStubAction {
    state: PreparedStubState,
    binding: Rc<RefCell<String>>,
    _release: PreparedReleaseGuard,
}

impl PreparedAction for PreparedStubAction {
    fn preview(&self) -> ApprovalPreview {
        if self.state.panic_preview.get() {
            panic!("prepared fixture preview panic");
        }
        ApprovalPreview {
            title: "prepared.tool preview".to_owned(),
            lines: vec![format!("binding: {}", self.binding.borrow())],
        }
    }

    fn binding(&self) -> String {
        self.binding.borrow().clone()
    }

    fn recheck(&self) -> Result<(), String> {
        self.state.rechecks.set(self.state.rechecks.get() + 1);
        match &*self.state.recheck.borrow() {
            RecheckOutcome::Accept => Ok(()),
            RecheckOutcome::Refuse(reason) => Err(reason.clone()),
            RecheckOutcome::Panic => panic!("prepared fixture recheck panic"),
        }
    }

    fn execute(
        self: Box<Self>,
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        self.state.executions.set(self.state.executions.get() + 1);
        success_result()
    }
}

struct PreparedStubTool {
    state: PreparedStubState,
}

impl PreparedStubTool {
    fn new(state: PreparedStubState) -> Self {
        Self { state }
    }
}

impl Tool for PreparedStubTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "prepared.tool".to_owned(),
            description: "prepared approval stub".to_owned(),
            input_schema: json!({}),
        }
    }

    fn capability(&self) -> &CapabilityId {
        static_workspace_read()
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn approval_preview(&self, _input: &Value) -> Option<ApprovalPreview> {
        Some(ApprovalPreview {
            title: "plain preview must not be used".to_owned(),
            lines: vec!["plain preview line".to_owned()],
        })
    }

    fn prepare_approval(
        &self,
        _input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ApprovalPreparation {
        self.state.prepares.set(self.state.prepares.get() + 1);
        if self.state.fail_prepare.get() {
            let release =
                PreparedReleaseGuard { releases: self.state.releases.clone() };
            drop(release);
            return ApprovalPreparation::Refused(
                "prepared fixture could not hold its target".to_owned(),
            );
        }
        self.state.advance_binding();
        ApprovalPreparation::Prepared(Box::new(PreparedStubAction {
            state: self.state.clone(),
            binding: self.state.active_binding.clone(),
            _release: PreparedReleaseGuard {
                releases: self.state.releases.clone(),
            },
        }))
    }

    fn execute(
        &self,
        _input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        self.state
            .unprepared_executions
            .set(self.state.unprepared_executions.get() + 1);
        success_result()
    }
}

fn prepared_turns(input: Value, call_ids: &[&str]) -> Vec<Vec<ProviderEvent>> {
    let mut turns: Vec<Vec<ProviderEvent>> = call_ids
        .iter()
        .map(|call_id| {
            vec![
                tool_call(call_id, "prepared.tool", input.clone()),
                completed(),
            ]
        })
        .collect();
    turns.push(vec![text("done"), completed()]);
    turns
}

#[test]
fn prepared_same_input_asks_the_reviewer_for_each_binding() {
    // Two preparations of the same tool input have different exact
    // bindings. Each dispatch is reviewed on its own prepared preview;
    // no earlier verdict is reused for the next binding.
    let state = PreparedStubState::with_bindings(["binding-b", "binding-a"]);
    let input = json!({"path": "a.txt"});
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider =
        TurnScriptProvider::new(prepared_turns(input, &["c1", "c2"]));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    let seen: Rc<RefCell<Vec<ApprovalRequest>>> =
        Rc::new(RefCell::new(Vec::new()));
    let seen_moved = seen.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |request| {
        prompts_moved.set(prompts_moved.get() + 1);
        seen_moved.borrow_mut().push(request.clone());
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 2);
    assert_eq!(state.executions.get(), 2);
    assert_eq!(state.releases.get(), 2);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 2, "each binding is reviewed");
    let seen = seen.borrow();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].preview.lines, vec!["binding: binding-b".to_owned()]);
    assert_eq!(seen[1].preview.lines, vec!["binding: binding-a".to_owned()]);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
    assert!(matches!(
        result_in_history(app.history(), "c2"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn prepared_post_approval_recheck_refusal_denies_without_executing() {
    // The exact prepared action was approved, then its post-approval
    // resolution recheck found the environment had changed. The call
    // is denied without executing: approval never bypasses the recheck.
    let state = PreparedStubState::with_bindings(["binding-a"]);
    *state.recheck.borrow_mut() = RecheckOutcome::Refuse(
        "the resolved shell program changed after preparation".to_owned(),
    );
    let input = json!({"path": "a.txt"});
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(input, &["c1"]));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(prompts.get(), 1, "the reviewer approved the exact action");
    assert_eq!(
        state.rechecks.get(),
        1,
        "the recheck runs once, post-approval"
    );
    assert_eq!(state.executions.get(), 0, "a refused recheck never executes");
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("failed its post-approval recheck")
                && message.contains("changed after preparation")
    ));
}

#[test]
fn prepared_post_approval_recheck_panic_is_contained() {
    // The recheck runs inside the same panic guard as the other review
    // reads: a panicking implementation produces the existing generic
    // failed outcome and never executes.
    let state = PreparedStubState::with_bindings(["binding-a"]);
    *state.recheck.borrow_mut() = RecheckOutcome::Panic;
    let input = json!({"path": "a.txt"});
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(input, &["c1"]));
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_resolver(SharedApprovalResolver::new(|_| {
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);

    assert_eq!(state.rechecks.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Failed { message })
            if message == "The provider failed with an unknown error."
    ));
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolFailed { call_id, .. } if call_id == "c1"
    )));
    assert_eq!(events.last(), Some(&ToolLoopEvent::ResponseCompleted));
}

#[test]
fn prepared_reviewer_denial_releases_without_effect() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Deny
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 1);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("the host denied the request")
    ));
}

#[test]
fn prepared_failure_denies_without_prompt_or_effect() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    state.fail_prepare.set(true);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 0, "failed preparation never prompts");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("could not prepare an exact action")
    ));
}

#[test]
fn prepared_changed_during_review_denies_and_releases() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    let resolver_state = state.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        *resolver_state.active_binding.borrow_mut() = "binding-b".to_owned();
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 1);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("prepared action changed before execution")
    ));
}

#[test]
fn prepared_resolver_approval_executes_exactly_once() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    let seen: Rc<RefCell<Vec<ApprovalRequest>>> =
        Rc::new(RefCell::new(Vec::new()));
    let seen_moved = seen.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |request| {
        prompts_moved.set(prompts_moved.get() + 1);
        seen_moved.borrow_mut().push(request.clone());
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 1);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 1);
    let seen = seen.borrow();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].tool_name, "prepared.tool");
    assert_eq!(
        seen[0].preview,
        ApprovalPreview {
            title: "prepared.tool preview".to_owned(),
            lines: vec!["binding: binding-a".to_owned()],
        },
        "the reviewer sees the prepared preview, not the plain one"
    );
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn prepared_missing_binding_denies_without_prompt_or_effect() {
    let state = PreparedStubState::with_bindings([""]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 0, "an unbound preparation never prompts");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("did not provide an exact binding")
    ));
}

#[test]
fn prepared_cancellation_during_review_releases_without_effect() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let cancel_flag =
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    app.set_external_cancel_flag(cancel_flag.clone());
    let resolver_flag = cancel_flag;
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        resolver_flag.store(true, std::sync::atomic::Ordering::Release);
        // The real TUI resolver returns Deny when cancellation is set.
        ApprovalVerdict::Deny
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolCancelled { call_id, .. } if call_id == "c1"
    )));
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Cancelled { message })
            if message == "The prepared action was cancelled before execution."
    ));
}

#[test]
fn prepared_review_read_panic_pairs_generic_failed_result_without_execution() {
    let state = PreparedStubState::with_bindings(["binding-a"]);
    state.panic_preview.set(true);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(prepared_turns(
        json!({"path": "a.txt"}),
        &["c1"],
    ));
    let mut app = Conversation::new(&provider, &registry, None, None);
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);

    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert_eq!(state.releases.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(prompts.get(), 0);
    assert!(events.iter().any(|event| matches!(
        event,
        ToolLoopEvent::ToolFailed { call_id, message, .. }
            if call_id == "c1"
                && message == "The provider failed with an unknown error."
    )));
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Failed { message })
            if message == "The provider failed with an unknown error."
    ));
}

const DENIED_READ_MESSAGE: &str = "Path is denied by the Host read policy.";

#[test]
fn a_denied_read_records_the_typed_status_and_event_identity() {
    let tool = FixedTool::new(
        "read",
        ToolExecutionResult::Denied {
            message: DENIED_READ_MESSAGE.to_owned(),
        },
    );
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "read", json!({})), completed()],
        vec![text("recovered"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    let failures = app.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    let record = &failures[0];
    assert_eq!(record.sequence(), 1);
    assert_eq!(record.status(), "denied");
    assert_eq!(record.tool_name(), "read");
    assert_eq!(record.call_id(), "c1");
    assert_eq!(record.detail(), DENIED_READ_MESSAGE);
}

#[test]
fn an_invalid_retained_call_records_the_stable_invalid_input_status() {
    let registry = registry(vec![]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "", json!({})), completed()],
        vec![text("recovered"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);

    let failures = app.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    let record = &failures[0];
    assert_eq!(record.status(), "invalid_input");
    assert_eq!(record.call_id(), "invalid-call-1");
    assert_eq!(record.tool_name(), "<empty>");
    assert_eq!(
        record.detail(),
        "Provider emitted a tool call with an empty call id or tool name."
    );
    assert_eq!(app.history().len(), 4);
    assert!(matches!(
        &app.history()[1],
        ConversationItem::AssistantToolCall { call_id, tool_name, input }
            if call_id == "invalid-call-1"
                && tool_name == "<empty>"
                && matches!(input, AssistantToolCallInput::Omitted)
    ));
    assert!(matches!(
        &app.history()[2],
        ConversationItem::ToolResult { call_id, tool_name, result }
            if call_id == "invalid-call-1"
                && tool_name == "<empty>"
                && matches!(
                    result,
                    ToolExecutionResult::Failed { message }
                        if message == "Provider emitted a tool call with an empty call id or tool name."
                )
    ));
    assert!(matches!(
        &app.history()[3],
        ConversationItem::AssistantMessage { content } if content == "recovered"
    ));
}

#[test]
fn a_cancelled_call_is_not_a_failure_record() {
    let tool = FixedTool::new(
        "stub.tool",
        ToolExecutionResult::Cancelled {
            message: "tool cancelled".to_owned(),
        },
    );
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "stub.tool", json!({})), completed()],
        vec![completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    let events = run_to_end(&mut app);

    assert!(
        events
            .iter()
            .any(|event| matches!(event, ToolLoopEvent::ToolCancelled { .. }))
    );
    assert!(app.failures().is_empty(), "{:?}", app.failures());
}

#[test]
fn seed_history_validates_budget_pairing_and_keeps_previous_on_refusal() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("ok"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let valid = vec![
        ConversationItem::UserMessage { content: "question".to_owned() },
        ConversationItem::AssistantToolCall {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            input: crate::provider::AssistantToolCallInput::Omitted,
        },
        ConversationItem::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            result: success_result(),
        },
        ConversationItem::AssistantMessage { content: "answer".to_owned() },
    ];
    assert_eq!(crate::tool::validate_history_seed(&valid), Ok(()));
    assert_eq!(app.seed_history(valid.clone()), Ok(()));
    assert_eq!(app.history(), valid.as_slice());

    let unpaired = vec![ConversationItem::AssistantToolCall {
        call_id: "c1".to_owned(),
        tool_name: "read".to_owned(),
        input: crate::provider::AssistantToolCallInput::Omitted,
    }];
    assert!(matches!(
        crate::tool::validate_history_seed(&unpaired),
        Err(crate::tool::HistorySeedError::InvalidTranscript(_))
    ));
    assert!(matches!(
        app.seed_history(unpaired),
        Err(crate::tool::HistorySeedError::InvalidTranscript(_))
    ));
    assert_eq!(app.history(), valid.as_slice());

    let too_many: Vec<ConversationItem> = (0
        ..=crate::tool::session::MAX_HISTORY_ITEMS)
        .map(|index| ConversationItem::UserMessage {
            content: format!("u{index}"),
        })
        .collect();
    assert_eq!(
        crate::tool::validate_history_seed(&too_many),
        Err(crate::tool::HistorySeedError::TooLong)
    );
    assert_ne!(
        crate::tool::validate_history_seed(
            &too_many[..crate::tool::session::MAX_HISTORY_ITEMS]
        ),
        Err(crate::tool::HistorySeedError::TooLong)
    );
    let exact = vec![ConversationItem::UserMessage {
        content: "x".repeat(crate::tool::session::MAX_HISTORY_BYTES - 32),
    }];
    assert_eq!(crate::tool::validate_history_seed(&exact), Ok(()));
    let over = vec![ConversationItem::UserMessage {
        content: "x".repeat(crate::tool::session::MAX_HISTORY_BYTES - 31),
    }];
    assert_eq!(
        crate::tool::validate_history_seed(&over),
        Err(crate::tool::HistorySeedError::TooLong)
    );

    app.send_prompt("next".to_owned()).expect("prompt starts");
    assert!(matches!(
        app.seed_history(valid.clone()),
        Err(crate::tool::HistorySeedError::AlreadyResponding)
    ));
    assert!(matches!(
        app.clear_conversation(),
        Err(crate::tool::PromptStartError::AlreadyResponding)
    ));
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    assert!(app.clear_conversation().is_ok());
    assert!(app.history().is_empty());
}

#[test]
fn seeding_prunes_oldest_turns_when_the_next_response_exceeds_the_history_bound()
 {
    let provider =
        TurnScriptProvider::new(vec![vec![text("done"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let mut seeded = Vec::new();
    for index in 0..127 {
        seeded.push(ConversationItem::UserMessage {
            content: format!("u{index}"),
        });
        seeded.push(ConversationItem::AssistantMessage {
            content: format!("a{index}"),
        });
    }
    seeded.push(ConversationItem::UserMessage { content: "tail".to_owned() });
    assert_eq!(seeded.len(), 255);
    app.seed_history(seeded).expect("seed accepted");
    app.send_prompt("new".to_owned()).expect("prompt starts");
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    assert!(app.history().len() <= crate::tool::session::MAX_HISTORY_ITEMS);
    assert_eq!(
        app.history().first(),
        Some(&ConversationItem::UserMessage { content: "u1".to_owned() })
    );
}

#[test]
fn a_seed_at_the_exact_item_limit_still_accepts_the_next_prompt() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("done"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let mut seeded = Vec::new();
    for index in 0..128 {
        seeded.push(ConversationItem::UserMessage {
            content: format!("u{index}"),
        });
        seeded.push(ConversationItem::AssistantMessage {
            content: format!("a{index}"),
        });
    }
    assert_eq!(seeded.len(), crate::tool::session::MAX_HISTORY_ITEMS);
    app.seed_history(seeded).expect("exact-limit seed accepted");
    app.send_prompt("next".to_owned())
        .expect("the next prompt prunes an older turn instead of refusing");
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    assert!(app.history().len() <= crate::tool::session::MAX_HISTORY_ITEMS);
    assert_eq!(
        app.history().first(),
        Some(&ConversationItem::UserMessage { content: "u1".to_owned() })
    );
}

#[test]
fn a_seed_at_the_exact_byte_limit_still_accepts_the_next_prompt() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("done"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let budget = crate::tool::session::MAX_HISTORY_BYTES;
    let first = "a".repeat(262_000);
    let second = "b".repeat((budget - 128 - 524_000) / 2);
    let seeded = vec![
        ConversationItem::UserMessage { content: first.clone() },
        ConversationItem::AssistantMessage { content: first },
        ConversationItem::UserMessage { content: second.clone() },
        ConversationItem::AssistantMessage { content: second.clone() },
    ];
    assert_eq!(crate::tool::validate_history_seed(&seeded), Ok(()));
    app.seed_history(seeded).expect("exact-byte seed accepted");
    app.send_prompt("next".to_owned()).expect(
        "the next prompt prunes the oldest turn to fit the byte budget",
    );
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    assert_eq!(
        app.history().first(),
        Some(&ConversationItem::UserMessage { content: second })
    );
}

#[test]
fn a_single_turn_seed_at_the_exact_byte_limit_clears_to_admit_the_prompt() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("done"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let content =
        "z".repeat((crate::tool::session::MAX_HISTORY_BYTES - 64) / 2);
    let seeded = vec![
        ConversationItem::UserMessage { content: content.clone() },
        ConversationItem::AssistantMessage { content },
    ];
    assert_eq!(crate::tool::validate_history_seed(&seeded), Ok(()));
    app.seed_history(seeded).expect("exact-byte seed accepted");
    app.send_prompt("next".to_owned())
        .expect("sole exact-limit turn is replaced by the prompt");
    let events = run_to_end(&mut app);
    assert!(events.contains(&ToolLoopEvent::ResponseCompleted));
    assert_eq!(
        app.history().first(),
        Some(&ConversationItem::UserMessage { content: "next".to_owned() })
    );
}

#[test]
fn clear_conversation_clears_history_and_failures_while_idle() {
    let tool = FixedTool::new(
        "read",
        ToolExecutionResult::Denied {
            message: DENIED_READ_MESSAGE.to_owned(),
        },
    );
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "read", json!({})), completed()],
        vec![text("recovered"), completed()],
        vec![tool_call("c2", "read", json!({})), completed()],
        vec![text("again"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(vec![
        ConversationItem::UserMessage { content: "old".to_owned() },
        ConversationItem::AssistantMessage { content: "turn".to_owned() },
    ])
    .expect("seed");
    app.send_prompt("first".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(app.failures().len(), 1);
    app.clear_conversation().expect("clear while idle");
    assert!(app.history().is_empty());
    assert!(app.failures().is_empty());
    let first_sequence = 1;
    app.send_prompt("second".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(app.failures().len(), 1);
    assert!(
        app.failures()[0].sequence() > first_sequence,
        "clearing must not reuse a failure sequence"
    );
}

#[test]
fn auto_approval_runs_reviewable_tool() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    assert_eq!(app.approval_mode(), ApprovalMode::Manual);
    app.set_approval_mode(ApprovalMode::Auto).expect("idle mode switch");
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 1, "auto executes one reviewable call");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn manual_approval_still_gates_reviewable_tool() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0, "manual requires approval even when allowed");
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { .. })
    ));
}

#[test]
fn approval_mode_cannot_change_during_an_active_turn() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let registry = registry(vec![boxed(tool)]);
    let provider =
        TurnScriptProvider::new(vec![vec![text("done"), completed()]]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.send_prompt("hello".to_owned()).unwrap();
    assert!(app.set_approval_mode(ApprovalMode::Auto).is_err());
    assert_eq!(app.approval_mode(), ApprovalMode::Manual);
    run_to_end(&mut app);
    app.set_approval_mode(ApprovalMode::Auto).expect("idle switch");
    assert_eq!(app.approval_mode(), ApprovalMode::Auto);
}

#[test]
fn auto_approval_runs_a_prepared_action_after_recheck() {
    let state = PreparedStubState::with_bindings(["binding-auto"]);
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "prepared.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_mode(ApprovalMode::Auto).expect("idle switch");
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(state.prepares.get(), 1);
    assert_eq!(state.rechecks.get(), 1);
    assert_eq!(state.executions.get(), 1);
    assert_eq!(state.unprepared_executions.get(), 0);
    assert_eq!(
        state.releases.get(),
        1,
        "the prepared action is released exactly once"
    );
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn auto_approval_denies_prepared_action_when_recheck_refuses() {
    let state = PreparedStubState::with_bindings(["binding-auto"]);
    *state.recheck.borrow_mut() =
        RecheckOutcome::Refuse("trusted resolver changed".to_owned());
    let tool = PreparedStubTool::new(state.clone());
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "prepared.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.set_approval_mode(ApprovalMode::Auto).expect("idle switch");
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(state.rechecks.get(), 1);
    assert_eq!(state.executions.get(), 0);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("trusted resolver changed")
    ));
}

struct FixedHook {
    decision: PreToolUseDecision,
    calls: Rc<Cell<usize>>,
}

impl FixedHook {
    fn new(decision: PreToolUseDecision) -> Self {
        Self { decision, calls: Rc::new(Cell::new(0)) }
    }
}

impl PreToolUseHooks for FixedHook {
    fn decide(
        &self,
        _tool_name: &str,
        _input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> PreToolUseDecision {
        self.calls.set(self.calls.get() + 1);
        self.decision
    }
}

fn shared_hook(
    decision: PreToolUseDecision,
) -> (SharedPreToolUseHooks, Rc<Cell<usize>>) {
    let hook = FixedHook::new(decision);
    let calls = hook.calls.clone();
    (Rc::new(hook), calls)
}

#[test]
fn hook_chain_replacement_applies_to_the_next_prompt() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input.clone()), completed()],
        vec![text("denied"), completed()],
        vec![tool_call("c2", "gated.tool", input), completed()],
        vec![text("allowed"), completed()],
    ]);
    let (deny_hooks, deny_calls) = shared_hook(PreToolUseDecision::Deny);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_pre_tool_use_hooks(deny_hooks);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("first".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(deny_calls.get(), 1);
    assert_eq!(calls.get(), 0);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("PreToolUse hook denied")
    ));

    let (allow_hooks, allow_calls) = shared_hook(PreToolUseDecision::Allow);
    app.set_pre_tool_use_hooks(allow_hooks).unwrap();
    app.send_prompt("second".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(deny_calls.get(), 1);
    assert_eq!(allow_calls.get(), 1);
    assert_eq!(calls.get(), 1);
    assert!(matches!(
        result_in_history(app.history(), "c2"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn pre_tool_use_deny_blocks_auto_execution() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let (hooks, hook_calls) = shared_hook(PreToolUseDecision::Deny);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_pre_tool_use_hooks(hooks);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(calls.get(), 0);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("PreToolUse hook denied")
    ));
}

#[test]
fn pre_tool_use_ask_forces_manual_review_in_auto() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "gated.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let (hooks, hook_calls) = shared_hook(PreToolUseDecision::Ask);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_pre_tool_use_hooks(hooks);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    let prompts = Rc::new(Cell::new(0));
    let seen = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        seen.set(seen.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(prompts.get(), 1, "hook ask forces one manual review");
    assert_eq!(calls.get(), 1);
}

#[test]
fn pre_tool_use_ask_without_interactive_review_denies_plain_tool() {
    let tool = FixedTool::new("plain.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "plain.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let (hooks, _hook_calls) = shared_hook(PreToolUseDecision::Ask);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_pre_tool_use_hooks(hooks);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 0);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Denied { message })
            if message.contains("requires a one-time host approval")
    ));
}

#[test]
fn pre_tool_use_ask_reviews_plain_tool_with_generic_preview() {
    let tool = FixedTool::new("plain.tool", success_result());
    let calls = tool.calls.clone();
    let registry = registry(vec![boxed(tool)]);
    let input = json!({"path": "a.txt"});
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "plain.tool", input), completed()],
        vec![text("done"), completed()],
    ]);
    let (hooks, _hook_calls) = shared_hook(PreToolUseDecision::Ask);
    let mut app = Conversation::new(&provider, &registry, None, None)
        .with_pre_tool_use_hooks(hooks);
    app.set_approval_mode(ApprovalMode::Auto).unwrap();
    let titles = Rc::new(RefCell::new(Vec::new()));
    let seen = titles.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |request| {
        seen.borrow_mut().push(request.preview.title.clone());
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(calls.get(), 1);
    assert_eq!(titles.borrow().as_slice(), ["run plain.tool"]);
}

#[test]
fn pre_tool_use_allow_still_requires_manual_approval() {
    let tool = ApprovalStubTool::new(Some(stub_preview()));
    let input = json!({"path": "a.txt"});
    let (mut app, calls) = gated_app(
        tool,
        vec![
            vec![tool_call("c1", "gated.tool", input), completed()],
            vec![text("done"), completed()],
        ],
    );
    let (allow_hooks, allow_calls) = shared_hook(PreToolUseDecision::Allow);
    app.set_pre_tool_use_hooks(allow_hooks).unwrap();
    app.set_approval_mode(ApprovalMode::Manual).unwrap();
    let prompts = Rc::new(Cell::new(0));
    let prompts_moved = prompts.clone();
    app.set_approval_resolver(SharedApprovalResolver::new(move |_| {
        prompts_moved.set(prompts_moved.get() + 1);
        ApprovalVerdict::Approve
    }))
    .unwrap();
    app.send_prompt("hello".to_owned()).unwrap();
    run_to_end(&mut app);
    assert_eq!(allow_calls.get(), 1);
    assert_eq!(prompts.get(), 1, "an allowing hook is not an approval");
    assert_eq!(calls.get(), 1);
    assert!(matches!(
        result_in_history(app.history(), "c1"),
        Some(ToolExecutionResult::Success { .. })
    ));
}

#[test]
fn rewind_removes_complete_user_turns_and_keeps_pairs() {
    let provider = TurnScriptProvider::new(vec![]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    let raw = compactable_history();
    app.seed_history(raw.clone()).unwrap();

    assert_eq!(app.rewind_turns(0), Err(RewindError::ZeroTurns));
    assert_eq!(
        app.rewind_turns(7),
        Err(RewindError::NotEnoughTurns { requested: 7, available: 6 })
    );

    let report = app.rewind_turns(2).expect("two complete turns");
    assert_eq!(report.removed_turns, 2);
    assert_eq!(report.removed_items, 4);
    assert_eq!(report.remaining_items, 11);
    assert_eq!(report.remaining_turns, 4);
    assert_eq!(app.history(), &raw[..11]);
    assert_eq!(
        crate::provider::validate_conversation_items(app.history()),
        Ok(())
    );
}

#[test]
fn rewind_refuses_while_a_response_is_active() {
    let provider =
        TurnScriptProvider::new(vec![vec![text("answer"), completed()]]);
    let registry = registry(vec![]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(compactable_history()).unwrap();
    app.send_prompt("busy".to_owned()).unwrap();
    assert_eq!(app.rewind_turns(1), Err(RewindError::AlreadyResponding));
    let _ = run_to_end(&mut app);
}

#[test]
fn seeding_another_thread_resets_per_conversation_ledger_and_rounds() {
    let tool = FixedTool::new(
        "read",
        ToolExecutionResult::Denied { message: "read denied".to_owned() },
    );
    let registry = registry(vec![boxed(tool)]);
    let provider = TurnScriptProvider::new(vec![
        vec![tool_call("c1", "read", json!({})), completed()],
        vec![text("done"), completed()],
    ]);
    let mut app = Conversation::new(&provider, &registry, None, None);
    app.seed_history(compactable_history()).unwrap();
    app.send_prompt("go".to_owned()).unwrap();
    let _ = run_to_end(&mut app);
    assert_eq!(app.failures().len(), 1);
    assert_eq!(app.completed_tool_rounds(), 1);

    app.seed_history(vec![
        ConversationItem::UserMessage { content: "resumed".to_owned() },
        ConversationItem::AssistantMessage { content: "earlier".to_owned() },
    ])
    .unwrap();
    assert!(
        app.failures().is_empty(),
        "a resumed thread starts a fresh ledger"
    );
    assert_eq!(app.completed_tool_rounds(), 0);
    assert_eq!(app.history().len(), 2);
}
