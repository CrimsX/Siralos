//! Model-provider adapter backed by one plugin module.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use siralos_core::provider::{
    ConversationItem, ModelEvent, ModelProvider, ModelRequest, ProviderEvent,
    ToolCallInput,
};
use siralos_plugin_sdk::{
    MAX_PROVIDER_TEXT_BYTES, MAX_PROVIDER_TOOL_CALLS, MAX_TOOL_ERROR_BYTES,
    ProviderMessage, ProviderReply, ProviderRequest, ProviderSpec, ToolSpec,
    valid_identifier, valid_model_id,
};

use super::process::{ModuleTransport, TransportError, truncate_text};

const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);

/// One module-backed model provider route.
#[derive(Clone)]
pub struct PluginProvider {
    provider_id: String,
    state: Rc<RefCell<PluginProviderState>>,
    model: Rc<RefCell<Option<String>>>,
    last_round_millis: Rc<Cell<Option<u64>>>,
}

struct PluginProviderState {
    description: String,
    models: Vec<String>,
    default_model: Option<String>,
    transport: Arc<dyn ModuleTransport>,
}

impl PluginProvider {
    pub(crate) fn new(
        spec: ProviderSpec,
        transport: Arc<dyn ModuleTransport>,
    ) -> Self {
        let default_model = spec.models.first().cloned();
        Self {
            provider_id: spec.id,
            state: Rc::new(RefCell::new(PluginProviderState {
                description: spec.description,
                models: spec.models,
                default_model,
                transport,
            })),
            model: Rc::new(RefCell::new(None)),
            last_round_millis: Rc::new(Cell::new(None)),
        }
    }

    /// Stable provider id used in the user configuration route.
    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    /// Short description advertised by the module.
    #[must_use]
    pub fn description(&self) -> String {
        self.state.borrow().description.clone()
    }

    /// Advertised model ids in module order.
    #[must_use]
    pub fn models(&self) -> Vec<String> {
        self.state.borrow().models.clone()
    }

    /// The model the next completion will request.
    #[must_use]
    pub fn current_model(&self) -> Option<String> {
        self.model
            .borrow()
            .clone()
            .or_else(|| self.state.borrow().default_model.clone())
    }

    /// The explicitly selected model, if any.
    #[must_use]
    pub fn selected_model(&self) -> Option<String> {
        self.model.borrow().clone()
    }

    /// Select a model only when it is one of the module's advertised models.
    pub fn set_model(&self, model: &str) -> bool {
        if !valid_model_id(model)
            || !self.state.borrow().models.iter().any(|known| known == model)
        {
            return false;
        }
        *self.model.borrow_mut() = Some(model.to_owned());
        true
    }

    /// Refresh this live provider from replacement module state.
    ///
    /// Returns false when the provider id differs or an explicitly selected
    /// model is no longer advertised. The live state is unchanged on false.
    pub fn refresh_from(
        &self,
        replacement: &Self,
        selected_model: Option<&str>,
    ) -> bool {
        if self.provider_id != replacement.provider_id {
            return false;
        }
        let new_state = replacement.state.borrow();
        if let Some(model) = selected_model
            && !new_state.models.iter().any(|known| known == model)
        {
            return false;
        }
        let state = PluginProviderState {
            description: new_state.description.clone(),
            models: new_state.models.clone(),
            default_model: new_state.default_model.clone(),
            transport: Arc::clone(&new_state.transport),
        };
        drop(new_state);
        *self.state.borrow_mut() = state;
        *self.model.borrow_mut() = selected_model.map(str::to_owned);
        true
    }

    /// Take the wall time of the most recent completed provider round.
    #[must_use]
    pub fn take_round_millis(&self) -> Option<u64> {
        self.last_round_millis.take()
    }

    fn complete_stream(
        &self,
        request: &ModelRequest,
        cancellation: siralos_core::provider::CancellationSignal<'_>,
    ) -> Vec<ProviderEvent> {
        let wire = ProviderRequest {
            provider: self.provider_id.clone(),
            model: self.current_model(),
            system: request.system.clone(),
            messages: request.messages.iter().map(map_message).collect(),
            tools: request
                .tools
                .iter()
                .map(|tool| ToolSpec {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    input_schema: tool.input_schema.clone(),
                })
                .collect(),
        };
        let params = match serde_json::to_value(&wire) {
            Ok(value) => value,
            Err(_) => {
                return vec![ProviderEvent::Failed(
                    "module provider request could not be encoded".to_owned(),
                )];
            }
        };
        let transport = self.state.borrow().transport.clone();
        let value = match transport.request(
            "providers/complete",
            params,
            cancellation,
            PROVIDER_TIMEOUT,
        ) {
            Ok(value) => value,
            Err(TransportError::Cancelled) => {
                return vec![ProviderEvent::Cancelled {
                    message: "The module provider call was cancelled."
                        .to_owned(),
                }];
            }
            Err(TransportError::Rpc { message, .. }) => {
                return vec![ProviderEvent::Failed(format!(
                    "{}: {}",
                    self.provider_id,
                    truncate_text(&message, MAX_TOOL_ERROR_BYTES)
                ))];
            }
            Err(TransportError::Timeout) => {
                return vec![ProviderEvent::Failed(
                    "module provider did not respond in time".to_owned(),
                )];
            }
            Err(TransportError::TooLarge) => {
                return vec![ProviderEvent::Failed(
                    "provider request exceeds the protocol bound".to_owned(),
                )];
            }
            Err(TransportError::Protocol | TransportError::Unavailable) => {
                return vec![ProviderEvent::Failed(
                    "module provider process is unavailable".to_owned(),
                )];
            }
        };
        let Ok(reply) = serde_json::from_value::<ProviderReply>(value) else {
            return vec![ProviderEvent::Failed(
                "module provider returned an invalid reply".to_owned(),
            )];
        };
        if !valid_reply(&reply) {
            return vec![ProviderEvent::Failed(
                "module provider returned an invalid reply".to_owned(),
            )];
        }
        let mut events = Vec::new();
        if !reply.text.is_empty() {
            events.push(ProviderEvent::Event(ModelEvent::TextDelta {
                text: reply.text,
            }));
        }
        for call in reply.tool_calls {
            events.push(ProviderEvent::Event(ModelEvent::ToolCall {
                call_id: call.call_id,
                tool_name: call.tool_name,
                input: ToolCallInput::from_value(call.input),
            }));
        }
        events.push(ProviderEvent::Event(ModelEvent::Completed));
        events
    }
}

fn map_message(item: &ConversationItem) -> ProviderMessage {
    match item {
        ConversationItem::UserMessage { content } => {
            ProviderMessage::User { content: content.clone() }
        }
        ConversationItem::HostReminder { content } => {
            ProviderMessage::User { content: content.clone() }
        }
        ConversationItem::AssistantMessage { content } => {
            ProviderMessage::Assistant { content: content.clone() }
        }
        ConversationItem::AssistantToolCall { call_id, tool_name, input } => {
            ProviderMessage::ToolCall {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                input: input.value().cloned(),
            }
        }
        ConversationItem::ToolResult { call_id, tool_name, result } => {
            let (status, message, output) = match result {
                siralos_core::provider::ToolExecutionResult::Success {
                    output,
                    ..
                } => {
                    ("success".to_owned(), String::new(), Some(output.clone()))
                }
                other => (
                    other.status_str().to_owned(),
                    truncate_text(other.message(), MAX_TOOL_ERROR_BYTES),
                    None,
                ),
            };
            ProviderMessage::ToolResult {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                status,
                message,
                output,
            }
        }
    }
}

fn valid_reply(reply: &ProviderReply) -> bool {
    reply.text.len() <= MAX_PROVIDER_TEXT_BYTES
        && reply.tool_calls.len() <= MAX_PROVIDER_TOOL_CALLS
        && reply.tool_calls.iter().all(|call| {
            !call.call_id.is_empty()
                && call.call_id.len() <= 64
                && !call.call_id.chars().any(char::is_control)
                && valid_identifier(&call.tool_name)
        })
}

impl ModelProvider for PluginProvider {
    type Stream<'a>
        = std::vec::IntoIter<ProviderEvent>
    where
        Self: 'a;

    fn id(&self) -> &str {
        &self.provider_id
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancellation: siralos_core::provider::CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        let started = Instant::now();
        let events = self.complete_stream(request, cancellation);
        self.last_round_millis.set(Some(
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        ));
        events.into_iter()
    }
}

/// Validate one module-advertised provider catalog entry.
pub(crate) fn validate_provider_spec(spec: &ProviderSpec) -> bool {
    let description_ok = !spec.description.trim().is_empty()
        && spec.description.len()
            <= siralos_plugin_sdk::MAX_PROVIDER_DESCRIPTION_BYTES
        && !spec.description.chars().any(char::is_control);
    description_ok
        && siralos_plugin_sdk::valid_provider_id(&spec.id)
        && spec.models.len() <= siralos_plugin_sdk::MAX_PROVIDER_MODELS
        && spec.models.iter().all(|model| valid_model_id(model))
}
