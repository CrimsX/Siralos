//! Bounded single-model-turn state machine and the application
//! collector (Stage 3R R7.1).
//!
//! Core owns one deterministic bounded-turn accounting state machine
//! ('BoundedTurnState') plus the application turn collector. The strict
//! adapter collector (siralos-adapters) shares the same accounting core
//! and represents its own call-site contract. Events are consumed
//! strictly in provider order; once a terminal outcome is chosen, later
//! provider data cannot replace it. A rejected or cancelled turn is
//! never committed as a successful turn.
//!
//! Tool calls are typed proposals only: R7.1 emits Execute/Invalid
//! 'TurnToolCall' records and never executes a tool or creates a
//! tool_result (that is R7.2).

use std::collections::BTreeSet;

use super::conversation::{ConversationItem, validate_conversation_items};
use super::event::{
    CancellationToken, LimitClass, ModelEvent, ModelProvider, ModelRequest,
    ProviderEvent, ProviderTurnLimits, ToolCallInput, ToolDefinition,
    TurnFailure, validate_external_event,
};

/// One collected tool-call proposal (R7.1 emits proposals only).
#[derive(Debug, Clone, PartialEq)]
pub enum TurnToolCall {
    /// A valid, executable proposal retained for the future Tool Round.
    Execute {
        /// Correlation id of the call.
        call_id: String,
        /// Name of the requested tool.
        tool_name: String,
        /// Detached JSON tool input plus optional source order.
        input: ToolCallInput,
    },
    /// A call the application layer marks invalid (empty id/name or a
    /// duplicate call id) with a deterministic synthetic id.
    Invalid {
        /// Synthetic id ('invalid-call-N').
        call_id: String,
        /// The tool name ('<empty>' when the provider emitted an empty
        /// tool name).
        tool_name: String,
        /// The deterministic invalid-call message.
        message: String,
    },
}

/// Outcome of one bounded application provider turn.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnOutcome {
    /// The turn completed successfully.
    Turn {
        /// Committed assistant text (all deltas concatenated).
        assistant_text: String,
        /// Presentation text-delta sequence in provider order.
        text_deltas: Vec<String>,
        /// Tool-call proposals in emission order.
        tool_calls: Vec<TurnToolCall>,
    },
    /// The turn was cancelled by the Host (outranks provider completion
    /// and terminal failures).
    Cancelled,
    /// The turn failed; the typed failure derives the exact external
    /// message.
    Failed {
        /// The typed failure class.
        failure: TurnFailure,
    },
}

/// One bounded-turn accounting state machine, shared by the application
/// and strict-adapter collectors.
///
/// It tracks only what the contract requires: assistant text and its
/// bytes, the text-event count, the aggregate turn bytes, and the
/// completion state. Per-dimension checks happen in the reference's
/// order and every bound is inclusive.
#[derive(Debug, Clone)]
pub struct BoundedTurnState {
    limits: ProviderTurnLimits,
    assistant_text: String,
    assistant_text_bytes: usize,
    /// Bytes accepted on the reasoning channel (S3).
    reasoning_bytes: usize,
    text_events: usize,
    turn_bytes: usize,
    completion_seen: bool,
}

impl BoundedTurnState {
    /// A fresh collector state with the given limits.
    pub fn new(limits: ProviderTurnLimits) -> Self {
        Self {
            limits,
            assistant_text: String::new(),
            assistant_text_bytes: 0,
            reasoning_bytes: 0,
            text_events: 0,
            turn_bytes: 0,
            completion_seen: false,
        }
    }

    /// The active limits.
    pub fn limits(&self) -> ProviderTurnLimits {
        self.limits
    }

    /// Whether the provider sent 'Completed'.
    pub fn completion_seen(&self) -> bool {
        self.completion_seen
    }

    /// The accumulated assistant text.
    pub fn assistant_text(&self) -> &str {
        &self.assistant_text
    }

    /// Record the provider's completion signal.
    pub fn complete(&mut self) {
        self.completion_seen = true;
    }

    /// Account one text delta (event count, then assistant-text bytes,
    /// then aggregate turn bytes — the reference's order) and append it.
    pub fn push_text(&mut self, text: &str) -> Result<(), TurnFailure> {
        self.text_events += 1;
        if self.text_events > self.limits.max_text_events {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::TextEventCount,
            ));
        }
        let bytes = text.len();
        self.assistant_text_bytes += bytes;
        if self.assistant_text_bytes > self.limits.max_assistant_text_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::AssistantTextBytes,
            ));
        }
        self.turn_bytes += bytes;
        if self.turn_bytes > self.limits.max_turn_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::AggregateTurnBytes,
            ));
        }
        self.assistant_text.push_str(text);
        Ok(())
    }

    /// Account one REASONING delta (S3) under the same budgets as text, but
    /// keep it OUT of `assistant_text`: thinking is model output, never the
    /// answer, and it must not reach the transcript history or a tool call.
    ///
    /// The bytes are accounted twice on purpose -- once against the reasoning
    /// allowance and once against the aggregate turn budget -- so a route
    /// cannot smuggle unbounded output through the thinking channel.
    pub fn push_reasoning(&mut self, text: &str) -> Result<(), TurnFailure> {
        self.text_events += 1;
        if self.text_events > self.limits.max_text_events {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::TextEventCount,
            ));
        }
        let bytes = text.len();
        self.reasoning_bytes += bytes;
        if self.reasoning_bytes > self.limits.max_assistant_text_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::AssistantTextBytes,
            ));
        }
        self.turn_bytes += bytes;
        if self.turn_bytes > self.limits.max_turn_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::AggregateTurnBytes,
            ));
        }
        Ok(())
    }

    /// Account one tool call (call-id bytes, then tool-name bytes, then
    /// serialized-argument bytes, then aggregate turn bytes — the
    /// reference's order).
    pub fn push_tool_call(
        &mut self,
        call_id_bytes: usize,
        tool_name_bytes: usize,
        argument_bytes: usize,
    ) -> Result<(), TurnFailure> {
        if call_id_bytes > self.limits.max_call_id_bytes {
            return Err(TurnFailure::LimitExceeded(LimitClass::CallIdBytes));
        }
        if tool_name_bytes > self.limits.max_tool_name_bytes {
            return Err(TurnFailure::LimitExceeded(LimitClass::ToolNameBytes));
        }
        if argument_bytes > self.limits.max_tool_argument_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::ToolArgumentBytes,
            ));
        }
        self.turn_bytes += call_id_bytes + tool_name_bytes + argument_bytes;
        if self.turn_bytes > self.limits.max_turn_bytes {
            return Err(TurnFailure::LimitExceeded(
                LimitClass::AggregateTurnBytes,
            ));
        }
        Ok(())
    }
}

fn apply_event(
    event: ModelEvent,
    state: &mut BoundedTurnState,
    tool_calls: &mut Vec<TurnToolCall>,
    seen_call_ids: &mut BTreeSet<String>,
    invalid_call_index: &mut usize,
    text_deltas: &mut Vec<String>,
    reasoning_deltas: &mut Vec<String>,
) -> Result<(), TurnFailure> {
    match event {
        ModelEvent::Completed => {
            state.complete();
            Ok(())
        }
        ModelEvent::TextDelta { text } => {
            state.push_text(&text)?;
            text_deltas.push(text);
            Ok(())
        }
        ModelEvent::ReasoningDelta { text } => {
            // Bounded by the SAME budgets -- reasoning is model output and
            // must not balloon -- but kept in its own channel so it can never
            // become the answer.
            state.push_reasoning(&text)?;
            reasoning_deltas.push(text);
            Ok(())
        }
        ModelEvent::ToolCall { call_id, tool_name, input } => {
            let argument_bytes = input.serialized_json().len();
            state.push_tool_call(
                call_id.len(),
                tool_name.len(),
                argument_bytes,
            )?;
            if tool_calls.len() >= state.limits().max_tool_calls_per_turn {
                return Err(TurnFailure::LimitExceeded(
                    LimitClass::ToolCallCount,
                ));
            }
            if call_id.is_empty() || tool_name.is_empty() {
                *invalid_call_index += 1;
                tool_calls.push(TurnToolCall::Invalid {
                    call_id: format!("invalid-call-{invalid_call_index}"),
                    tool_name: if tool_name.is_empty() {
                        "<empty>".to_owned()
                    } else {
                        tool_name
                    },
                    message: "Provider emitted a tool call with an empty call id or tool name."
                        .to_owned(),
                });
            } else if seen_call_ids.contains(&call_id) {
                *invalid_call_index += 1;
                tool_calls.push(TurnToolCall::Invalid {
                    call_id: format!("invalid-call-{invalid_call_index}"),
                    tool_name,
                    message: format!("Duplicate tool call id: {call_id}."),
                });
            } else {
                seen_call_ids.insert(call_id.clone());
                tool_calls.push(TurnToolCall::Execute {
                    call_id,
                    tool_name,
                    input,
                });
            }
            Ok(())
        }
    }
}

/// One step of an incremental turn collection (S2, owner QoL 2026-09-12).
#[derive(Debug, Clone, PartialEq)]
pub enum TurnStep {
    /// Keep pulling provider events.
    Continue,
    /// Stop pulling: the turn is over, ask
    /// [`ProviderTurnCollector::finish`] for the outcome.
    Stop,
    /// The provider itself declared the terminal outcome (cancellation or
    /// failure); do not pull further and do not re-derive it.
    Terminal(TurnOutcome),
}

/// Incremental collector for exactly one application provider turn.
///
/// The whole-turn [`collect_provider_turn`] is a thin loop over this type:
/// one implementation, two granularities. A frontend that owns the stream
/// can pull ONE event at a time, repaint, and check for an interrupt
/// between events instead of only after the turn has arrived -- which is
/// what "the UI looks frozen" needs.
#[derive(Debug)]
pub struct ProviderTurnCollector {
    state: BoundedTurnState,
    tool_calls: Vec<TurnToolCall>,
    seen_call_ids: BTreeSet<String>,
    invalid_call_index: usize,
    text_deltas: Vec<String>,
    /// The reasoning channel (S3): bounded with the text budget, never part
    /// of the answer, and exposed so a frontend can show it as it arrives.
    reasoning_deltas: Vec<String>,
    /// The provider reported an output-length stop for this turn.
    output_limited: bool,
    failure: Option<TurnFailure>,
    terminal: Option<TurnOutcome>,
}

impl Default for ProviderTurnCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderTurnCollector {
    /// A collector with the default turn limits.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: BoundedTurnState::new(ProviderTurnLimits::default()),
            tool_calls: Vec::new(),
            seen_call_ids: BTreeSet::new(),
            invalid_call_index: 0,
            text_deltas: Vec::new(),
            reasoning_deltas: Vec::new(),
            output_limited: false,
            failure: None,
            terminal: None,
        }
    }

    /// Feed exactly one provider event.
    pub fn push(&mut self, event: ProviderEvent) -> TurnStep {
        match event {
            ProviderEvent::Cancelled { .. } => {
                self.terminal = Some(TurnOutcome::Cancelled);
                TurnStep::Terminal(TurnOutcome::Cancelled)
            }
            ProviderEvent::Failed(message) => {
                let outcome = TurnOutcome::Failed {
                    failure: TurnFailure::ProviderFailed(message),
                };
                self.terminal = Some(outcome.clone());
                TurnStep::Terminal(outcome)
            }
            ProviderEvent::OutputLimit => {
                if self.state.completion_seen() {
                    self.failure = Some(TurnFailure::EventAfterCompletion);
                    return TurnStep::Stop;
                }
                self.output_limited = true;
                TurnStep::Continue
            }
            ProviderEvent::Event(event) => {
                if self.state.completion_seen() {
                    self.failure = Some(TurnFailure::EventAfterCompletion);
                    return TurnStep::Stop;
                }
                self.apply(event)
            }
            ProviderEvent::Raw(raw) => {
                if self.state.completion_seen() {
                    self.failure = Some(TurnFailure::EventAfterCompletion);
                    return TurnStep::Stop;
                }
                match validate_external_event(&raw) {
                    Ok(event) => self.apply(event),
                    Err(protocol) => {
                        self.failure = Some(TurnFailure::Protocol(protocol));
                        TurnStep::Stop
                    }
                }
            }
        }
    }

    fn apply(&mut self, event: ModelEvent) -> TurnStep {
        if let Err(limit) = apply_event(
            event,
            &mut self.state,
            &mut self.tool_calls,
            &mut self.seen_call_ids,
            &mut self.invalid_call_index,
            &mut self.text_deltas,
            &mut self.reasoning_deltas,
        ) {
            self.failure = Some(limit);
            return TurnStep::Stop;
        }
        TurnStep::Continue
    }

    /// How many text deltas have been ACCEPTED so far.
    ///
    /// A caller that streams to a frontend records this before a
    /// [`Self::push`] and reads [`Self::text_delta_at`] afterwards, so it
    /// emits exactly the text that push accepted -- without having to guess
    /// the event shape (`Raw` events are validated inside the collector).
    #[must_use]
    pub(crate) fn text_delta_count(&self) -> usize {
        self.text_deltas.len()
    }

    /// The text of the delta at `index`, when it exists.
    #[must_use]
    pub(crate) fn text_delta_at(&self, index: usize) -> Option<&str> {
        self.text_deltas.get(index).map(String::as_str)
    }

    /// How many REASONING deltas have been accepted so far (S3).
    #[must_use]
    pub(crate) fn reasoning_count(&self) -> usize {
        self.reasoning_deltas.len()
    }

    /// The reasoning text at `index`, when it exists.
    #[must_use]
    pub(crate) fn reasoning_at(&self, index: usize) -> Option<&str> {
        self.reasoning_deltas.get(index).map(String::as_str)
    }

    /// Whether the provider stopped this turn at its output-length limit.
    /// A caller that must not accept a truncated assistant turn can inspect
    /// this before calling [`Self::finish`].
    #[must_use]
    pub fn output_limited(&self) -> bool {
        self.output_limited
    }

    /// The outcome once the provider stream has ended, with the same
    /// precedence the whole-turn wrapper always had: a provider-declared
    /// terminal outcome first, then a recorded limit/protocol failure, then
    /// a stream that ended without a completion event.
    #[must_use]
    pub fn finish(self) -> TurnOutcome {
        if let Some(terminal) = self.terminal {
            return terminal;
        }
        if let Some(failure) = self.failure {
            return TurnOutcome::Failed { failure };
        }
        if !self.state.completion_seen() {
            return TurnOutcome::Failed {
                failure: TurnFailure::EofWithoutCompletion,
            };
        }
        let tool_calls = if self.output_limited {
            self.tool_calls
                .into_iter()
                .map(|call| match call {
                    TurnToolCall::Execute { call_id, tool_name, .. } => {
                        TurnToolCall::Invalid {
                            call_id,
                            tool_name,
                            message: OUTPUT_LIMIT_TOOL_CALL_MESSAGE.to_owned(),
                        }
                    }
                    invalid @ TurnToolCall::Invalid { .. } => invalid,
                })
                .collect()
        } else {
            self.tool_calls
        };
        TurnOutcome::Turn {
            assistant_text: self.state.assistant_text().to_owned(),
            text_deltas: self.text_deltas,
            tool_calls,
        }
    }
}

/// Model-facing failure used when a provider output-length stop makes any
/// tool-call arguments in that turn untrustworthy for execution.
const OUTPUT_LIMIT_TOOL_CALL_MESSAGE: &str = "The provider stopped at its output-length limit; this tool call was not executed because its arguments may be truncated. Reissue the tool call.";

/// Validate the transcript, build the request, and OPEN one provider turn.
///
/// The returned iterator OWNS its request, which is why it can outlive this
/// call: a session pulls one event per step and keeps the collector, so a
/// frontend gets control (and can repaint) between events. The whole-turn
/// [`collect_provider_turn`] is the same two pieces in a loop.
///
/// # Errors
///
/// Returns the terminal outcome when the turn cannot be opened at all: an
/// invalid transcript, or a cancellation that already landed.
pub fn open_provider_turn<'a, P: ModelProvider>(
    provider: &'a P,
    history: &[ConversationItem],
    tools: &[ToolDefinition],
    system: Option<String>,
    // Deliberately NOT tied to `'a`: the token is only read here, and the
    // stream must stay storable by a caller that keeps mutating itself.
    cancellation: &CancellationToken,
    // Owned so the stream can poll the frontend's shared flag while a
    // transport read is blocked.
    external_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<
    (Box<dyn Iterator<Item = ProviderEvent> + 'a>, ProviderTurnCollector),
    TurnOutcome,
> {
    if let Err(failure) = validate_conversation_items(history) {
        return Err(TurnOutcome::Failed {
            failure: TurnFailure::InvalidTranscript(failure.message()),
        });
    }
    let request = ModelRequest {
        messages: history.to_vec(),
        tools: tools.to_vec(),
        system,
    };
    if cancellation.is_cancelled() {
        return Err(TurnOutcome::Cancelled);
    }
    // The provider receives only the read-only observation view; the Host
    // keeps the controller and all cancellation authority. The owned flag
    // lets an incremental transport observe a frontend cancel while its
    // body read is blocked.
    let stream = provider.open_stream_with_cancel_flag(
        request,
        external_cancel.map(crate::provider::OwnedCancellationSignal::new),
    );
    Ok((stream, ProviderTurnCollector::new()))
}

/// Collect and validate exactly one application provider turn.
///
/// The transcript is validated before any provider use. Events are then
/// consumed strictly in provider order through the trust boundary
/// ('validate_external_event'), the seven turn dimensions are enforced,
/// and the outcome is committed only when the stream ends after a
/// 'Completed' event without cancellation. Cancellation outranks
/// completion and terminal failures.
///
/// This is the whole-turn convenience wrapper over
/// [`ProviderTurnCollector`]; a frontend that owns the stream can pull one
/// event at a time instead.
pub fn collect_provider_turn<P: ModelProvider>(
    provider: &P,
    history: &[ConversationItem],
    tools: &[ToolDefinition],
    system: Option<String>,
    cancellation: &CancellationToken,
) -> TurnOutcome {
    let (mut stream, mut collector) = match open_provider_turn(
        provider,
        history,
        tools,
        system,
        cancellation,
        None,
    ) {
        Ok(opened) => opened,
        Err(outcome) => return outcome,
    };
    loop {
        if cancellation.is_cancelled() {
            return TurnOutcome::Cancelled;
        }
        let Some(event) = stream.next() else {
            break;
        };
        match collector.push(event) {
            TurnStep::Continue => {}
            TurnStep::Stop => break,
            TurnStep::Terminal(outcome) => return outcome,
        }
    }
    if cancellation.is_cancelled() {
        return TurnOutcome::Cancelled;
    }
    collector.finish()
}
