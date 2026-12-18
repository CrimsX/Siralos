//! Failure transport tests: the worker-thread application owns the
//! failure ledger, the worker publishes bounded snapshots of it, and the
//! desktop view renders exactly those records.
//!
//! The tests drive the real application (its ledger records the typed
//! statuses), the real worker loop (the snapshot transport), and the
//! real view (the rendering). Nothing here re-derives a status from a
//! message.

use std::cell::Cell;
use std::path::Path;

use super::DesktopView;
use crate::session_worker::{
    CancelFlag, FlushError, FlushOutcome, SessionStatus, WorkerCommand,
    WorkerEvent, WorkerSession, WorkerStopOutcome, run_worker_loop_typed,
};
use siralos_core::provider::{
    CancellationSignal, ModelEvent, ModelProvider, ModelRequest,
    ProviderEvent, ToolCallInput, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::permission::{
    PermissionRule, ReadPolicy, ReadRule, ReadRuleScope,
};
use siralos_core::tool::{
    CapabilityId, FailureRecord, MAX_FAILURE_RECORDS, PermissionPolicy,
    PolicyRule, SiralosApplication, Tool, ToolLoopEvent, ToolRegistry,
};
use siralos_core::workspace::path::WorkspaceRelativePath;

fn call(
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

fn completed() -> ProviderEvent {
    ProviderEvent::Event(ModelEvent::Completed)
}

/// A provider whose responses are supplied in request order.
struct RoundsProvider {
    rounds: Vec<Vec<ProviderEvent>>,
    next: Cell<usize>,
}

impl RoundsProvider {
    fn new(rounds: Vec<Vec<ProviderEvent>>) -> Self {
        Self { rounds, next: Cell::new(0) }
    }
}

impl ModelProvider for RoundsProvider {
    type Stream<'a>
        = std::vec::IntoIter<ProviderEvent>
    where
        Self: 'a;

    fn id(&self) -> &str {
        "failure-transport"
    }

    fn stream<'a>(
        &'a self,
        _request: &'a ModelRequest,
        _cancellation: CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        let index = self.next.get().min(self.rounds.len().saturating_sub(1));
        self.next.set(index + 1);
        self.rounds.get(index).cloned().unwrap_or_default().into_iter()
    }
}

/// A Tool whose real typed result is an output-limit failure.
struct OutputLimitTool {
    definition: ToolDefinition,
    capability: CapabilityId,
}

impl OutputLimitTool {
    fn new() -> Self {
        Self {
            definition: ToolDefinition {
                name: "flood".to_owned(),
                description: "Return more output than the Host retains."
                    .to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            capability: CapabilityId::parse("workspace.read")
                .expect("workspace.read is a valid capability id"),
        }
    }
}

impl Tool for OutputLimitTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        _input: &serde_json::Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        ToolExecutionResult::OutputLimit {
            message: "Output exceeded the 65536-byte bound.".to_owned(),
        }
    }
}

/// The application-as-worker adapter: the transport test owns the real
/// application and exposes only the seam the worker loop needs. Every
/// method the loop can reach delegates to the application; the report
/// commands the loop does not issue here return empty values.
struct ApplicationSession<'a, P: ModelProvider> {
    application: SiralosApplication<'a, P>,
}

impl<P: ModelProvider> WorkerSession for ApplicationSession<'_, P> {
    fn send_prompt(&mut self, prompt: &str) -> Result<(), String> {
        self.application
            .send_prompt(prompt.to_owned())
            .map_err(|error| error.to_string())
    }

    fn poll_event(&mut self) -> Option<ToolLoopEvent> {
        self.application.poll_event()
    }

    fn failures(&self) -> &[FailureRecord] {
        self.application.failures()
    }

    fn is_responding(&self) -> bool {
        self.application.is_responding()
    }

    fn pane(&self) -> Option<crate::tui::ContextPaneData> {
        None
    }

    fn context_report(&self) -> String {
        String::new()
    }

    fn tools_report(&self) -> String {
        String::new()
    }

    fn ui_preview(&self, _id: &str) -> String {
        String::new()
    }

    fn recovery_preview(
        &self,
        _stage: &str,
    ) -> siralos_adapters::recovery::probe::RecoveryPreview {
        siralos_adapters::recovery::probe::preview_keep(
            std::path::Path::new(""),
            std::path::Path::new(""),
            None,
        )
    }

    fn panels_report(&self) -> crate::tui::UiPanels {
        crate::tui::UiPanels {
            projection: siralos_core::ui::UiProjection {
                tabs: Vec::new(),
                grid: [[None, None], [None, None]],
                status_strip: Vec::new(),
            },
            selected: 0,
        }
    }

    fn set_model(&mut self, _model: &str) -> Result<(), String> {
        Err("the transport test session has no live model route".to_owned())
    }

    fn reload(&mut self) -> Result<String, String> {
        Err("the transport test session cannot reload".to_owned())
    }

    fn turn_settled(&mut self) {}

    fn fetch_models(
        &mut self,
        _cancellation: &CancelFlag,
    ) -> Result<Vec<String>, String> {
        Err("the transport test session has no remote listing".to_owned())
    }

    fn rebuild(&mut self) -> Result<String, String> {
        Err("the transport test session has no modules".to_owned())
    }

    fn status(&self) -> SessionStatus {
        SessionStatus {
            status: "ready".to_owned(),
            provider: None,
            model: None,
            endpoint: None,
            protocol: "openai-completions".to_owned(),
            credential_display: None,
            credential_resolved: false,
            live_model_switchable: false,
            metrics: crate::tui::SessionMetrics::default(),
            startup_notices: Vec::new(),
        }
    }

    fn cancel(&mut self) {
        self.application.cancel();
    }

    fn flush(&mut self) {}

    fn flush_result(&mut self) -> Result<FlushOutcome, FlushError> {
        Ok(FlushOutcome::NoRecorder)
    }

    fn enable_progress_ticks(&mut self) {}
}

fn read_policy() -> PermissionPolicy {
    PermissionPolicy::from_rules([PolicyRule {
        capability: CapabilityId::parse("workspace.read")
            .expect("workspace.read is a valid capability id"),
        rule: PermissionRule::Allow,
    }])
}

fn workspace(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "siralos-failure-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("temp workspace");
    std::fs::write(dir.join("private.txt"), "denied\n").expect("denied file");
    std::fs::write(dir.join("public.txt"), "allowed\n").expect("allowed file");
    dir
}

fn registry(root: &Path) -> ToolRegistry {
    let read = siralos_adapters::tool::ReadTool::with_read_policy(
        root,
        ReadPolicy::new(
            PermissionRule::Allow,
            [ReadRule {
                path: WorkspaceRelativePath::parse("private.txt")
                    .expect("workspace-relative path"),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        ),
    )
    .expect("read tool");
    ToolRegistry::new(vec![
        Box::new(read) as Box<dyn Tool>,
        Box::new(OutputLimitTool::new()) as Box<dyn Tool>,
    ])
    .expect("registry")
}

fn typed_failure_rounds() -> Vec<Vec<ProviderEvent>> {
    vec![
        vec![
            call("c1", "read", serde_json::json!({"path": "private.txt"})),
            call("c2", "flood", serde_json::json!({})),
            call("c3", "", serde_json::json!({})),
            completed(),
        ],
        vec![completed()],
    ]
}

fn invalid_calls(count: usize) -> Vec<ProviderEvent> {
    let mut events: Vec<ProviderEvent> =
        (0..count).map(|_| call("", "", serde_json::json!({}))).collect();
    events.push(completed());
    events
}

/// Run one real application through the real worker loop and return the
/// transported events, the application's retained records, and the stop
/// outcome.
fn drive(
    rounds: Vec<Vec<ProviderEvent>>,
    root: &Path,
    prompts: &[&str],
) -> (Vec<WorkerEvent>, Vec<FailureRecord>, WorkerStopOutcome) {
    let provider = RoundsProvider::new(rounds);
    let registry = registry(root);
    let policy = read_policy();
    let application =
        SiralosApplication::new(&provider, &registry, policy, None, None);
    let mut session = ApplicationSession { application };
    let (command_tx, command_rx) = std::sync::mpsc::sync_channel(16);
    let (event_tx, event_rx) = std::sync::mpsc::sync_channel(4096);
    let cancel = CancelFlag::new();
    for prompt in prompts {
        command_tx
            .send(WorkerCommand::Prompt((*prompt).to_owned()))
            .expect("the command channel accepts the prompt");
    }
    command_tx
        .send(WorkerCommand::Shutdown)
        .expect("the command channel accepts shutdown");
    let outcome =
        run_worker_loop_typed(&command_rx, &event_tx, &cancel, &mut session);
    drop(command_tx);
    drop(event_tx);
    let events: Vec<WorkerEvent> = event_rx.iter().collect();
    let records = session.application.failures().to_vec();
    (events, records, outcome)
}

fn apply_all(view: &mut DesktopView, events: Vec<WorkerEvent>) {
    for event in events {
        view.apply(event);
    }
}

#[test]
fn a_denied_read_output_limit_and_invalid_call_arrive_typed() {
    let root = workspace("typed");
    let (events, records, outcome) =
        drive(typed_failure_rounds(), &root, &["go"]);
    assert_eq!(outcome, WorkerStopOutcome::Flushed(FlushOutcome::NoRecorder));
    assert_eq!(
        records
            .iter()
            .map(|record| (
                record.sequence(),
                record.status(),
                record.tool_name(),
                record.call_id(),
            ))
            .collect::<Vec<_>>(),
        vec![
            (1, "denied", "read", "c1"),
            (2, "output_limit", "flood", "c2"),
            (3, "invalid_input", "<empty>", "invalid-call-1"),
        ],
        "the application ledger carries the typed statuses"
    );

    let mut view = DesktopView::new();
    view.note_prompt("go");
    apply_all(&mut view, events);

    assert_eq!(
        view.failures(),
        concat!(
            "1. [denied] read (c1): Path is denied by the Host read policy.\n",
            "2. [output_limit] flood (c2): Output exceeded the 65536-byte bound.\n",
            "3. [invalid_input] <empty> (invalid-call-1): ",
            "Provider emitted a tool call with an empty call id or tool name.\n",
        ),
        "the pane shows what the application recorded, typed"
    );
    assert!(
        !view.failures().contains("[failed]"),
        "a denied read must never render as the generic failure class: {}",
        view.failures()
    );
    // The failure bytes are exactly the transcript the same failures produced
    // before the transport existed (captured from the pre-change desktop);
    // `Worker stopped.` is the pre-existing shutdown notice, not a failure
    // line.
    const BASELINE_CHAT: &str = concat!(
        "You: go\n",
        "[tool] read started\n",
        "[tool] read failed: Path is denied by the Host read policy.\n",
        "[tool] flood started\n",
        "[tool] flood failed: Output exceeded the 65536-byte bound.\n",
        "[tool] <empty> failed: Provider emitted a tool call with an ",
        "empty call id or tool name.\n",
    );
    assert_eq!(
        view.chat(),
        format!("{BASELINE_CHAT}Worker stopped.\n"),
        "the chat transcript is unchanged"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_view_mirrors_the_application_ledger_at_the_64_record_bound() {
    let root = workspace("bound");
    // 32 + 32 + 1 failures: the per-turn cap allows exactly 32 calls, so
    // three turns push the application ledger one record past its bound.
    let mut rounds = Vec::new();
    for count in [32usize, 32, 1] {
        rounds.push(invalid_calls(count));
        rounds.push(vec![completed()]);
    }
    let (events, records, outcome) =
        drive(rounds, &root, &["one", "two", "three"]);
    assert_eq!(outcome, WorkerStopOutcome::Flushed(FlushOutcome::NoRecorder));

    assert_eq!(records.len(), MAX_FAILURE_RECORDS);
    assert_eq!(records[0].sequence(), 2, "the oldest record was evicted");
    assert_eq!(records[MAX_FAILURE_RECORDS - 1].sequence(), 65);
    for pair in records.windows(2) {
        assert!(
            pair[0].sequence() < pair[1].sequence(),
            "records stay in sequence order"
        );
    }

    let snapshots: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            WorkerEvent::Failures(snapshot) => Some(snapshot.len()),
            _ => None,
        })
        .collect();
    assert!(
        snapshots.iter().all(|&len| len <= MAX_FAILURE_RECORDS),
        "every transported snapshot is bounded: {snapshots:?}"
    );
    assert_eq!(
        snapshots.last().copied(),
        Some(MAX_FAILURE_RECORDS),
        "the final snapshot carries the capped ledger"
    );
    assert_eq!(
        snapshots.first().copied(),
        Some(1),
        "the first snapshot follows the first recorded failure"
    );
    assert_eq!(events.last(), Some(&WorkerEvent::Stopped));
    assert_eq!(
        events.get(events.len() - 2),
        Some(&WorkerEvent::TurnFinished),
        "an already-published ledger is not re-offered at stop"
    );

    let mut view = DesktopView::new();
    apply_all(&mut view, events);
    let pane = view.failures();
    let lines: Vec<&str> = pane.lines().collect();
    assert_eq!(lines.len(), MAX_FAILURE_RECORDS, "{pane}");
    assert!(
        lines[0].starts_with("2. [invalid_input]"),
        "the oldest record is gone: {}",
        lines[0]
    );
    assert!(
        lines[MAX_FAILURE_RECORDS - 1].starts_with("65. [invalid_input]"),
        "the newest record is retained: {}",
        lines[MAX_FAILURE_RECORDS - 1]
    );
    let _ = std::fs::remove_dir_all(&root);
}
