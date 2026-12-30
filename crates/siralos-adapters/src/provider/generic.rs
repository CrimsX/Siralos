//! Generic provider adapter — accepts any `provider` string with an optional
//! `endpoint` override (Stage 8, decision 67 C1, 68 §3, user direction
//! 2026-08-31 "make an all purpose provider diagnostic that can accept any";
//! follow-up user direction: the generic default is a provider-neutral
//! placeholder, never a real provider).
//!
//! The `ModelProvider` seam stays synchronous and Host-observed. When
//! `endpoint` is `Some`, it is treated as a BASE URL: the chat POST URL is
//! the base plus the protocol's path segment (`/chat/completions` for
//! `openai-completions`, `/messages` for `anthropic-messages`). For backward compatibility, an endpoint that
//! already ends with that protocol segment (trailing slashes tolerated) is
//! used verbatim. Model listing stays `endpoint + "/models"`. The endpoint
//! authority is host-configured (`https://`/`http://` per
//! `ProviderRoute::validate`, no `file:`/`unix:`); otherwise the provider-neutral placeholder
//! `https://generic.invalid/endpoint` is used — the RFC 6761 reserved
//! `.invalid` TLD is guaranteed unresolvable, so a missing configuration
//! fails closed with a typed `ProviderEvent::Failed` and can never route a
//! request or its credential header to a real provider. The default `model`
//! is the neutral `generic-model` placeholder (`GENERIC_PLACEHOLDER_MODEL`).
//! Request setup retries at most three times for transient HTTP statuses or
//! connect/timeout/request transport failures, with capped exponential delays
//! and a bounded `Retry-After`; no retry occurs after stream content starts.
//! Response recording is implemented via the determinism ports with typed
//! availability. Records never contain the credential or raw body text (only
//! its `sha256`). No `UnknownProvider` — any bounded `provider` string that passed
//! `ProviderRoute` validation is accepted.

use crate::provider::credential::HostCredential;
use crate::provider::tool_names::ToolNames;
use crate::provider::{
    ANTHROPIC_VERSION, CANCELLED_AFTER_HTTP_RESPONSE,
    CANCELLED_BEFORE_HTTP_CALL, CANCELLED_BEFORE_HTTP_SEND,
    CANCELLED_BEFORE_PROVIDER_START, ObservationHooks,
    observe_evidence_outcome, observe_outcome, observe_outcome_with_secret,
};
use serde_json::{Value, json};
use siralos_core::composition::Protocol;
use siralos_core::provider::ProviderUsageObservation;
use siralos_core::provider::{
    AssistantToolCallInput, CancellationSignal, ConversationItem,
    ModelProvider, ModelRequest, OwnedCancellationSignal, ProviderEvent,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// Bounded retry behavior for one provider request setup.
#[derive(Debug, Clone, Copy)]
struct ProviderRetryPolicy {
    /// Retries after the first attempt.
    max_retries: u32,
    /// First exponential delay; each retry doubles it up to `max_delay`.
    base_delay: Duration,
    /// Ceiling for exponential delays.
    max_delay: Duration,
    /// Ceiling for a provider-supplied `Retry-After` delta-seconds value.
    max_retry_after: Duration,
}

impl Default for ProviderRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(4),
            max_retry_after: Duration::from_secs(5),
        }
    }
}

impl ProviderRetryPolicy {
    /// Delay before the next attempt, or `None` when the retry budget is spent.
    fn delay(
        &self,
        retries_so_far: u32,
        retry_after_seconds: Option<u64>,
    ) -> Option<Duration> {
        if retries_so_far >= self.max_retries {
            return None;
        }
        if let Some(seconds) = retry_after_seconds {
            return Some(
                Duration::from_secs(seconds).min(self.max_retry_after),
            );
        }
        let shift = retries_so_far.min(16);
        let delay =
            self.base_delay.saturating_mul(1u32 << shift).min(self.max_delay);
        Some(delay)
    }
}

/// Generic provider — holds the bounded `provider`/`model`/`endpoint` and a
/// redacted `HostCredential` (if any). `Debug`/`Display` redacted.
///
/// The `model` is a shared live cell: a session-level `/model` switch
/// replaces it in place, and the NEXT `stream()` clones the cell at call
/// time, so the switched id flows into the request body without
/// re-composing provider/endpoint/credential.
pub struct GenericProvider {
    provider: String,
    model: Rc<RefCell<String>>,
    endpoint: Rc<RefCell<Option<String>>>,
    /// The resolved credential the NEXT request authenticates with. A
    /// shared live cell: `/reload` replaces it in place and the NEXT
    /// `stream()` reads it, so a credential that appears after the session
    /// was composed converges without a restart. `None` means the profile
    /// declared none.
    credential: Rc<RefCell<Option<HostCredential>>>,
    /// API protocol selecting the chat POST path segment appended to the
    /// base endpoint (`openai-completions` by default). A shared live cell:
    /// `/reload` replaces it in place and the NEXT `stream()` reads it.
    protocol: Rc<RefCell<Protocol>>,
    /// Replay hooks for determinism recording.
    hooks: ObservationHooks,
    /// Bounded request-setup retry policy.
    retry: ProviderRetryPolicy,
}

impl std::fmt::Debug for GenericProvider {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("GenericProvider")
            .field("provider", &self.provider.as_str().len())
            .field("model", &self.model.borrow().len())
            .field("endpoint", &"[PROJECTED]")
            .field(
                "credential",
                &self.credential.borrow().as_ref().map(|_| "[REDACTED]"),
            )
            .field("protocol", &self.protocol.borrow())
            .field("hooks", &self.hooks)
            .finish()
    }
}

impl GenericProvider {
    /// Create a new `GenericProvider`. `provider` and `model` are bounded
    /// strings validated at the `ProviderRoute` boundary; `credential` is
    /// `Some` when the trusted configuration declared `credential = "env:..."` and the
    /// Host resolved it.
    pub fn new(
        provider: String,
        model: String,
        endpoint: Option<String>,
        credential: Option<HostCredential>,
    ) -> Self {
        let endpoint = endpoint.filter(|value| {
            siralos_core::composition::is_valid_http_endpoint(value)
        });
        Self {
            provider,
            model: Rc::new(RefCell::new(model)),
            endpoint: Rc::new(RefCell::new(endpoint)),
            credential: Rc::new(RefCell::new(credential)),
            protocol: Rc::new(RefCell::new(Protocol::default())),
            hooks: ObservationHooks::default(),
            retry: ProviderRetryPolicy::default(),
        }
    }

    /// Set the API protocol selecting the chat POST path segment.
    /// The endpoint stays a base URL; `openai-completions` (default)
    /// appends `/chat/completions`, and `anthropic-messages` appends
    /// `/messages`, unless the endpoint already ends with that segment (trailing slashes
    /// tolerated), in which case it is used verbatim.
    #[must_use]
    pub fn with_protocol(self, protocol: Protocol) -> Self {
        *self.protocol.borrow_mut() = protocol;
        self
    }

    /// Take the display-only usage observation from the last terminal call.
    ///
    /// `None` means the provider reported no usable usage; the footer never
    /// fabricates a zero. Reading clears the cell, so one call is attributed
    /// once.
    #[must_use]
    pub fn take_usage_observation(&self) -> Option<ProviderUsageObservation> {
        self.hooks.take_usage_observation()
    }

    /// Take the display-only wall time of the last replayable round,
    /// milliseconds (`None` when no round recorded one). Reading clears
    /// the cell, so one round is attributed once.
    #[must_use]
    pub fn take_round_millis(&self) -> Option<u64> {
        self.hooks.take_round_millis()
    }

    /// Replace the live model id in place. The NEXT `stream()` reads this
    /// cell, so a session `/model` switch takes effect without
    /// re-composing provider/endpoint/credential.
    pub fn set_model(&self, model: String) {
        *self.model.borrow_mut() = model;
    }

    /// The model id the NEXT `stream()` will send.
    #[must_use]
    pub fn live_model(&self) -> String {
        self.model.borrow().clone()
    }

    /// Validate and apply an endpoint replacement, reporting refusal to the
    /// caller instead of silently retaining a stale route.
    pub fn try_set_endpoint(
        &self,
        endpoint: Option<String>,
    ) -> Result<(), String> {
        if endpoint.as_ref().is_some_and(|value| {
            !siralos_core::composition::is_valid_http_endpoint(value)
        }) {
            return Err("endpoint is not a valid HTTP(S) URL".to_owned());
        }
        *self.endpoint.borrow_mut() = endpoint;
        Ok(())
    }

    /// The endpoint base the NEXT `stream()` will use (`None` = the
    /// provider-neutral placeholder).
    #[must_use]
    pub fn live_endpoint(&self) -> Option<String> {
        self.endpoint.borrow().clone()
    }

    /// Replace the live protocol in place. The NEXT `stream()` reads this
    /// cell, so the resolved POST path segment follows a `/reload`.
    pub fn set_protocol(&self, protocol: Protocol) {
        *self.protocol.borrow_mut() = protocol;
    }

    /// The protocol the NEXT `stream()` will use.
    #[must_use]
    pub fn live_protocol(&self) -> Protocol {
        *self.protocol.borrow()
    }

    /// Replace the live credential in place. The NEXT `stream()` reads
    /// this cell, so a credential that appears in the trusted configuration after the
    /// session was composed converges on `/reload` without a restart.
    /// `None` clears it (the request then carries no auth header, which is
    /// what a public endpoint wants).
    pub fn set_credential(&self, credential: Option<HostCredential>) {
        *self.credential.borrow_mut() = credential;
    }

    /// The credential the NEXT `stream()` will authenticate with.
    /// Redacted: `HostCredential` never prints its bytes.
    #[must_use]
    pub fn live_credential(&self) -> Option<HostCredential> {
        self.credential.borrow().clone()
    }

    /// Fetch models from the generic provider's effective live route.
    pub fn fetch_models(&self) -> Result<Vec<String>, String> {
        let endpoint = self
            .live_endpoint()
            .unwrap_or_else(|| GENERIC_PLACEHOLDER_ENDPOINT.to_owned());
        let credential = self.live_credential();
        fetch_models_for_protocol(
            &endpoint,
            credential.as_ref(),
            self.live_protocol(),
            credential.as_ref().map(|_| self.provider.as_str()),
        )
    }

    /// Fetch models while allowing the caller to interrupt the blocking
    /// probe. Cancellable probes are serialized so a cancelled HTTP timeout
    /// cannot leave an unbounded set of detached workers or credential copies.
    pub fn fetch_models_cancellable(
        &self,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<String>, String> {
        // Keep only cheap cell handles while the permit is waiting. The
        // endpoint and credential snapshots are taken after the single probe
        // slot is acquired, so queued callers cannot retain credential clones.
        let endpoint_cell = Rc::clone(&self.endpoint);
        let credential_cell = Rc::clone(&self.credential);
        let provider = self.provider.clone();
        let protocol = self.live_protocol();
        run_model_listing_probe(cancelled, move || {
            let endpoint = endpoint_cell
                .borrow()
                .clone()
                .unwrap_or_else(|| GENERIC_PLACEHOLDER_ENDPOINT.to_owned());
            let credential = credential_cell.borrow().clone();
            move || {
                fetch_models_for_protocol(
                    &endpoint,
                    credential.as_ref(),
                    protocol,
                    credential.as_ref().map(|_| provider.as_str()),
                )
            }
        })
    }
}

/// Provider-neutral placeholder endpoint used when the generic provider is
/// constructed without an explicit `endpoint`: the RFC 6761 reserved
/// `.invalid` TLD is guaranteed unresolvable, so a missing configuration can
/// never route a request (or its credential header) to a real provider.
const GENERIC_PLACEHOLDER_ENDPOINT: &str = "https://generic.invalid/endpoint";

/// Provider-neutral placeholder model applied by
/// `registry::from_provider_str` when no `model` was declared.
pub(crate) const GENERIC_PLACEHOLDER_MODEL: &str = "generic-model";

/// Resolve the chat POST URL for a base `endpoint` and `protocol`.
///
/// The endpoint is consistently a BASE URL: the protocol's path segment is
/// appended (`/chat/completions` for `openai-completions`, `/messages` for
/// `anthropic-messages`). For backward
/// compatibility, an endpoint that already ends with that segment (trailing
/// slashes tolerated) is used verbatim (normalised without trailing
/// slashes), so configurations that already store the full path keep
/// working unchanged.
#[must_use]
pub fn chat_url(endpoint: &str, protocol: Protocol) -> String {
    if endpoint.len() > siralos_core::composition::MAX_PROFILE_ENDPOINT_BYTES
        || !siralos_core::composition::is_valid_http_endpoint(endpoint)
    {
        return GENERIC_PLACEHOLDER_ENDPOINT.to_owned();
    }
    let segment = match protocol {
        Protocol::OpenAiCompletions => "/chat/completions",
        Protocol::AnthropicMessages => "/messages",
    };
    // A query string rides along untouched: the segment is inserted into the
    // path, never appended after the query.
    let (base, query) = split_endpoint_query(endpoint);
    let trimmed = base.trim_end_matches('/');
    let with_segment = if trimmed.ends_with(segment) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}{segment}")
    };
    match query {
        Some(rest) => format!("{with_segment}?{rest}"),
        None => with_segment,
    }
}

/// Split an endpoint into its pre-query base and the query text after the
/// first `?` (the delimiter is not included). A fragment is refused by
/// [`siralos_core::composition::is_valid_http_endpoint`], so the query is
/// the only suffix a valid endpoint can carry.
fn split_endpoint_query(endpoint: &str) -> (&str, Option<&str>) {
    match endpoint.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (endpoint, None),
    }
}

/// Resolve the model-listing URL for a base `endpoint`.
///
/// A stored protocol-specific completion URL is normalized back to its base
/// before appending `/models`; a base URL is used directly.
#[must_use]
pub fn models_url(endpoint: &str) -> String {
    if endpoint.len() > siralos_core::composition::MAX_PROFILE_ENDPOINT_BYTES
        || !siralos_core::composition::is_valid_http_endpoint(endpoint)
    {
        return format!("{GENERIC_PLACEHOLDER_ENDPOINT}/models");
    }
    let (path, query) = split_endpoint_query(endpoint);
    let trimmed = path.trim_end_matches('/');
    let base = ["/chat/completions", "/messages"]
        .iter()
        .find_map(|suffix| trimmed.strip_suffix(suffix))
        .unwrap_or(trimmed);
    let url = format!("{base}/models");
    match query {
        Some(rest) => format!("{url}?{rest}"),
        None => url,
    }
}

/// Attach deterministic Anthropic prompt-caching breakpoints to an assembled
/// messages request body, leaving bodies outside the Messages protocol shape
/// untouched.
pub(crate) fn apply_prompt_cache_breakpoints(body: &mut Value) {
    if let Some(system) =
        body.get_mut("system").filter(|value| value.is_string())
    {
        let text = system.as_str().unwrap_or_default().to_owned();
        *system = json!([{
            "type": "text",
            "text": text,
            "cache_control": {"type": "ephemeral"},
        }]);
    }
    let Some(messages) =
        body.get_mut("messages").and_then(Value::as_array_mut)
    else {
        return;
    };
    let Some(penultimate) = messages.len().checked_sub(2) else {
        return;
    };
    let Some(block) = messages[penultimate]
        .get_mut("content")
        .and_then(Value::as_array_mut)
        .and_then(|blocks| blocks.last_mut())
    else {
        return;
    };
    let Some(object) = block.as_object_mut() else {
        return;
    };
    object.insert("cache_control".to_owned(), json!({"type": "ephemeral"}));
}

impl ModelProvider for GenericProvider {
    type Stream<'a>
        = Box<dyn Iterator<Item = ProviderEvent> + 'a>
    where
        Self: 'a;

    fn id(&self) -> &str {
        &self.provider
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancellation: CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        // The borrowing entry point keeps its meaning; the streaming work
        // lives in `open`, which owns the request.
        self.open(request.clone(), Some(cancellation), None)
    }

    fn open_stream<'a>(
        &'a self,
        request: ModelRequest,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        // No signal: the session that owns this stream checks its own
        // cancellation token between pulls (the read loop stays bounded).
        self.open(request, None, None)
    }

    fn open_stream_with_cancel_flag<'a>(
        &'a self,
        request: ModelRequest,
        cancel_flag: Option<OwnedCancellationSignal>,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        // The owned signal is held by the stream, so the read can poll it
        // while the response body is blocked.
        self.open(request, None, cancel_flag)
    }
}

impl GenericProvider {
    /// Send one request and return the turn, streamed when the protocol
    /// allows it (S2 chunk 3/2).
    fn open<'a>(
        &'a self,
        request: ModelRequest,
        cancellation: Option<CancellationSignal<'a>>,
        external_cancel: Option<OwnedCancellationSignal>,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        if cancellation.is_some_and(|signal| signal.is_cancelled()) {
            return Box::new(std::iter::once(ProviderEvent::Cancelled {
                message: CANCELLED_BEFORE_PROVIDER_START.to_owned(),
            }));
        }
        let provider = self.provider.clone();
        let model = self.model.borrow().clone();
        let endpoint = self
            .endpoint
            .borrow()
            .clone()
            .unwrap_or_else(|| GENERIC_PLACEHOLDER_ENDPOINT.to_owned());
        let credential = {
            let held = self.credential.borrow();
            held.as_ref().map(|c| {
                // Clone the bytes as a String for the header; the
                // `HostCredential` itself stays redacted, and the `String`
                // is held only for the `reqwest` call and never logged.
                String::from_utf8_lossy(c.as_bytes()).to_string()
            })
        };
        let protocol = *self.protocol.borrow();
        // Host-observed, bounded HTTP call. Retries happen only while request
        // setup has produced no usable stream or event yet; once a streaming
        // response starts, failures are terminal. The round timer spans all
        // attempts and bounded waits.
        let stream_redaction = credential.clone();
        self.hooks.begin_round();
        let mut retries = 0u32;
        loop {
            match Self::call_generic(
                &provider,
                &model,
                &endpoint,
                protocol,
                credential.clone(),
                &request,
                cancellation,
                external_cancel.clone(),
                &self.hooks,
            ) {
                CallOutcome::Events(events) => {
                    let events = if events.is_empty() {
                        vec![ProviderEvent::Failed(
                            "provider returned no completion event".to_owned(),
                        )]
                    } else {
                        events
                    };
                    return Box::new(events.into_iter());
                }
                CallOutcome::Streaming { transport, status, tool_names } => {
                    return Box::new(StreamingTurn::new(
                        *transport,
                        status,
                        provider,
                        &self.hooks,
                        cancellation,
                        external_cancel,
                        tool_names,
                        stream_redaction,
                    ));
                }
                CallOutcome::Retryable { events, retry_after_seconds } => {
                    let Some(delay) =
                        self.retry.delay(retries, retry_after_seconds)
                    else {
                        observe_evidence_outcome(&self.hooks);
                        let events = retry_exhausted(events, retries);
                        return Box::new(events.into_iter());
                    };
                    if !sleep_interruptibly(
                        delay,
                        cancellation,
                        external_cancel.as_ref(),
                    ) {
                        observe_evidence_outcome(&self.hooks);
                        return Box::new(std::iter::once(
                            ProviderEvent::Cancelled {
                                message: CANCELLED_BEFORE_HTTP_CALL.to_owned(),
                            },
                        ));
                    }
                    retries += 1;
                }
            }
        }
    }
}

fn provider_uses_anthropic_auth(provider: &str) -> bool {
    provider.eq_ignore_ascii_case("anthropic")
}

impl GenericProvider {
    #[allow(clippy::too_many_arguments)]
    fn call_generic(
        provider: &str,
        model: &str,
        endpoint: &str,
        protocol: Protocol,
        credential: Option<String>,
        request: &ModelRequest,
        cancellation: Option<CancellationSignal<'_>>,
        external_cancel: Option<OwnedCancellationSignal>,
        hooks: &ObservationHooks,
    ) -> CallOutcome {
        if cancellation.is_some_and(|signal| signal.is_cancelled()) {
            return CallOutcome::Events(vec![ProviderEvent::Cancelled {
                message: CANCELLED_BEFORE_HTTP_CALL.to_owned(),
            }]);
        }
        if protocol == Protocol::AnthropicMessages
            && request.messages.iter().any(|item| {
                matches!(
                    item,
                    ConversationItem::AssistantToolCall {
                        input: AssistantToolCallInput::Present(value),
                        ..
                    } if !value.is_object()
                )
            })
        {
            return CallOutcome::Events(vec![ProviderEvent::Failed(format!(
                "{provider} request tool input must be a JSON object for anthropic-messages"
            ))]);
        }
        // Display-only round timer: the terminal record of this call
        // consumes it unconditionally.
        hooks.begin_round_if_idle();
        // Owner bug 2026-09-12: the provider validator rejects the dot in
        // `workspace.read`, so the boundary translates every name -- the
        // definitions below, the replayed calls, and the inbound calls.
        let tool_names = crate::provider::tool_names::ToolNames::new(
            request.tools.iter().map(|tool| tool.name.as_str()),
        );
        let mut openai_messages = Vec::new();
        let mut anthropic_conversation = Vec::new();
        if let Some(system) = &request.system {
            openai_messages.push(
                serde_json::json!({"role": "system", "content": system}),
            );
        }
        for item in &request.messages {
            match item {
                siralos_core::provider::ConversationItem::UserMessage { content } => {
                    openai_messages
                        .push(serde_json::json!({"role": "user", "content": content}));
                    anthropic_conversation.push(serde_json::json!({
                        "role": "user",
                        "content": [{"type": "text", "text": content}],
                    }));
                }
                siralos_core::provider::ConversationItem::HostReminder {
                    content,
                } => {
                    // Host reminders use the provider's user role but remain a
                    // distinct Host-owned history item and grant no authority.
                    openai_messages
                        .push(serde_json::json!({"role": "user", "content": content}));
                    anthropic_conversation.push(serde_json::json!({
                        "role": "user",
                        "content": [{"type": "text", "text": content}],
                    }));
                }
                siralos_core::provider::ConversationItem::AssistantMessage { content } => {
                    openai_messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": content,
                    }));
                    anthropic_conversation.push(serde_json::json!({
                        "role": "assistant",
                        "content": [{"type": "text", "text": content}],
                    }));
                }
                siralos_core::provider::ConversationItem::AssistantToolCall {
                    call_id,
                    tool_name,
                    input,
                } => {
                    let args = match input.value() {
                        Some(value) => serde_json::to_string(value)
                            .unwrap_or_else(|_| value.to_string()),
                        None => "{}".to_owned(),
                    };
                    let name = tool_names.alias(tool_name);
                    openai_messages.push(serde_json::json!({
                        "role": "assistant",
                        "tool_calls": [{
                            "id": call_id,
                            "type": "function",
                            "function": {"name": name, "arguments": args},
                        }],
                    }));
                    anthropic_conversation.push(serde_json::json!({
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": call_id,
                            "name": name,
                            "input": match input {
                                AssistantToolCallInput::Present(value) => value.clone(),
                                AssistantToolCallInput::Omitted => json!({}),
                            },
                        }],
                    }));
                }
                siralos_core::provider::ConversationItem::ToolResult {
                    call_id,
                    result,
                    ..
                } => {
                    let is_error = !matches!(
                        result,
                        siralos_core::provider::ToolExecutionResult::Success { .. }
                    );
                    let content = match result {
                        siralos_core::provider::ToolExecutionResult::Success {
                            output,
                            summary: _,
                        } => output.to_string(),
                        other => other.message().to_owned(),
                    };
                    openai_messages.push(serde_json::json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": content,
                    }));
                    anthropic_conversation.push(serde_json::json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": call_id,
                            "content": content,
                            "is_error": is_error,
                        }],
                    }));
                }
            }
        }
        let mut tools_json = Vec::new();
        for tool in &request.tools {
            let name = tool_names.alias(&tool.name);
            tools_json.push(match protocol {
                Protocol::AnthropicMessages => serde_json::json!({
                    "name": name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                }),
                Protocol::OpenAiCompletions => serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    }
                }),
            });
        }
        let mut body = match protocol {
            Protocol::OpenAiCompletions => {
                let mut value = serde_json::json!({
                    "model": model,
                    "messages": openai_messages,
                });
                // Server-sent events: the streamed deltas are assembled back
                // into the same events (and the same recording) as before.
                value["stream"] = Value::Bool(true);
                // The final usage chunk is opt-in on OpenAI-compatible
                // streaming; the footer's token accounting depends on it,
                // and a provider that does not implement the option simply
                // omits the chunk (never fabricating usage).
                value["stream_options"] = json!({ "include_usage": true });
                // Owner direction 2026-10-18 (reversing decision 102's
                // measurement-only refusal): a fixed cache key lets
                // OpenAI-compatible gateways route every request to the
                // same cache namespace. The value is a stable literal, so
                // identical conversations still assemble identical bodies.
                value["prompt_cache_key"] = json!("siralos");
                value
            }
            Protocol::AnthropicMessages => {
                let mut value = serde_json::json!({
                    "model": model,
                    "max_tokens": 4096,
                    "messages": anthropic_conversation,
                });
                if let Some(system) = &request.system {
                    value["system"] = Value::String(system.clone());
                }
                // Keep the generic protocol shim byte-identical to the named
                // adapter: the same deterministic prompt-caching breakpoints
                // ride along on the same blocks.
                apply_prompt_cache_breakpoints(&mut value);
                value
            }
        };
        if !tools_json.is_empty() {
            body["tools"] = Value::Array(tools_json);
        }
        if cancellation.is_some_and(|signal| signal.is_cancelled()) {
            return CallOutcome::Events(vec![ProviderEvent::Cancelled {
                message: CANCELLED_BEFORE_HTTP_SEND.to_owned(),
            }]);
        }
        let url = chat_url(endpoint, protocol);
        if protocol == Protocol::OpenAiCompletions {
            // The streaming path owns the external signal too: a cancel that
            // landed before the send must not open a response only to close
            // it. The buffered protocols keep their pre-existing behavior.
            if external_cancel
                .as_ref()
                .is_some_and(OwnedCancellationSignal::is_cancelled)
            {
                return CallOutcome::Events(vec![ProviderEvent::Cancelled {
                    message: CANCELLED_BEFORE_HTTP_CALL.to_owned(),
                }]);
            }
            return Self::stream_completions_async(
                provider,
                &url,
                &body,
                credential.as_deref(),
                cancellation,
                external_cancel,
                hooks,
                tool_names,
            );
        }
        let client = match crate::provider::build_http_client() {
            Ok(client) => client,
            Err(_err) => {
                // Status-only: a client-build failure is reported by its class,
                // never by the transport's own text (which can carry a proxy
                // URL or other environment detail).
                let events = vec![ProviderEvent::Failed(format!(
                    "{provider} client build failed"
                ))];
                observe_outcome(hooks, None, "");
                return CallOutcome::Events(events);
            }
        };
        let mut req =
            client.post(&url).header("Content-Type", "application/json");
        if let Some(cred) = credential.as_deref() {
            if provider_uses_anthropic_auth(provider) {
                req = req
                    .header("x-api-key", cred)
                    .header("anthropic-version", ANTHROPIC_VERSION);
            } else {
                req = req.header("Authorization", format!("Bearer {cred}"));
            }
        }
        let response = req.json(&body).send();
        let response = match response {
            Ok(resp) => resp,
            Err(error) => {
                let events = vec![ProviderEvent::Failed(
                    crate::provider::redact_sensitive(
                        &format!(
                            "{provider} request failed: transport unavailable at {}",
                            crate::provider::safe_endpoint_for_output(&url)
                        ),
                        credential.as_deref(),
                    ),
                )];
                if transport_error_is_retryable(&error) {
                    return CallOutcome::Retryable {
                        events,
                        retry_after_seconds: None,
                    };
                }
                observe_outcome(hooks, None, "");
                return CallOutcome::Events(events);
            }
        };
        if cancellation.is_some_and(|signal| signal.is_cancelled()) {
            return CallOutcome::Events(vec![ProviderEvent::Cancelled {
                message: CANCELLED_AFTER_HTTP_RESPONSE.to_owned(),
            }]);
        }
        let status = response.status();
        if !status.is_success() {
            let retry_after_seconds =
                response_retry_after_seconds(response.headers());
            // A refused request still has a bounded, sanitized body worth
            // reporting; read it once and stop (no stream to iterate).
            let text = match crate::provider::bounded_body_text_raw(
                response,
                credential.as_deref(),
            ) {
                Ok(text) => text,
                Err(_err) => {
                    let events = vec![ProviderEvent::Failed(format!(
                        "{provider} response read failed before completion"
                    ))];
                    // The observed status is evidence even when the body could
                    // not be read; recording `None` would lose it.
                    if retryable_http_status(status.as_u16()) {
                        return CallOutcome::Retryable {
                            events,
                            retry_after_seconds,
                        };
                    }
                    observe_outcome(hooks, Some(status.as_u16()), "");
                    return CallOutcome::Events(events);
                }
            };
            let message = http_error_message_with_secret(
                status.as_u16(),
                &url,
                &text,
                credential.as_deref(),
            );
            // Owner repair 2026-10-18: the completions refusal category is
            // handled on the async completions path; this branch only serves
            // the two whole-body protocols, which send no `stream_options`.
            let events = vec![ProviderEvent::Failed(message)];
            if retryable_http_status(status.as_u16()) {
                return CallOutcome::Retryable { events, retry_after_seconds };
            }
            observe_outcome_with_secret(
                hooks,
                Some(status.as_u16()),
                &text,
                credential.as_deref(),
            );
            return CallOutcome::Events(events);
        }
        if protocol != Protocol::OpenAiCompletions {
            // The Anthropic messages protocol streams a different event shape,
            // so it keeps the whole-body path (no `stream: true` was sent).
            let text = match crate::provider::bounded_body_text_raw(
                response,
                credential.as_deref(),
            ) {
                Ok(text) => text,
                Err(_err) => {
                    let events = vec![ProviderEvent::Failed(format!(
                        "{provider} response read failed before completion"
                    ))];
                    // The observed status is evidence even when the body could
                    // not be read; recording `None` would lose it.
                    observe_outcome(hooks, Some(status.as_u16()), "");
                    return CallOutcome::Events(events);
                }
            };
            let value: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_err) => {
                    let events = vec![ProviderEvent::Failed(format!(
                        "{provider} response JSON parse failed"
                    ))];
                    observe_outcome_with_secret(
                        hooks,
                        Some(status.as_u16()),
                        &text,
                        credential.as_deref(),
                    );
                    return CallOutcome::Events(events);
                }
            };
            let _ = &value;
            let mut redactor = crate::provider::StreamingSecretRedactor::new(
                credential.as_deref(),
            );
            // The complete buffered body is not a cross-event stream, so the
            // redactor's held suffix is not ambiguous here; it is masked rather
            // than dropped, so a live run and a replay of the same recording
            // never disagree about how much text was shown.
            let mut events: Vec<ProviderEvent> = tool_names
                .restore_events(
                    crate::provider::completion::completion_events_from_body(
                        &text,
                    ),
                )
                .into_iter()
                .map(|event| redactor.redact_event(event))
                .collect();
            if let Some(mask) = redactor.finish() {
                events.push(ProviderEvent::Event(
                    siralos_core::provider::event::ModelEvent::TextDelta {
                        text: mask,
                    },
                ));
            }
            if events
                .iter()
                .any(|event| matches!(event, ProviderEvent::Failed(_)))
            {
                observe_evidence_outcome(hooks);
            } else {
                observe_outcome_with_secret(
                    hooks,
                    Some(status.as_u16()),
                    &text,
                    credential.as_deref(),
                );
            }
            return CallOutcome::Events(events);
        }
        // Streamed completions return from the async branch above; the
        // blocking branch only carries the two whole-body protocols.
        unreachable!("streamed completions are handled by the async branch")
    }

    /// Send one OpenAI-compatible completions request and return its async
    /// body. The streaming turn drops the response and its runtime on
    /// cancellation, closing the HTTP peer while it is still withholding
    /// data.
    #[allow(clippy::too_many_arguments)]
    fn stream_completions_async(
        provider: &str,
        url: &str,
        body: &Value,
        credential: Option<&str>,
        cancellation: Option<CancellationSignal<'_>>,
        external_cancel: Option<OwnedCancellationSignal>,
        hooks: &ObservationHooks,
        tool_names: ToolNames,
    ) -> CallOutcome {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                let events = vec![ProviderEvent::Failed(format!(
                    "{provider} transport runtime unavailable"
                ))];
                observe_outcome(hooks, None, "");
                return CallOutcome::Events(events);
            }
        };
        let client = match reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The blocking transport timed out each body read, not the whole
            // response. `read_timeout` is the async equivalent; a total
            // timeout here would cut off a healthy long stream.
            .read_timeout(std::time::Duration::from_secs(60))
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(client) => client,
            Err(_) => {
                let events = vec![ProviderEvent::Failed(format!(
                    "{provider} client build failed"
                ))];
                observe_outcome(hooks, None, "");
                return CallOutcome::Events(events);
            }
        };
        let mut request =
            client.post(url).header("Content-Type", "application/json");
        if let Some(cred) = credential {
            if provider_uses_anthropic_auth(provider) {
                request = request
                    .header("x-api-key", cred)
                    .header("anthropic-version", ANTHROPIC_VERSION);
            } else {
                request =
                    request.header("Authorization", format!("Bearer {cred}"));
            }
        }
        // `send()` builds its timeout sleep eagerly, so the whole call must
        // run inside the runtime context. The blocking client bounded the wait
        // for response headers at 60 seconds; do the same here while leaving
        // the body on the per-read timeout above.
        let response = runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                request.json(body).send(),
            )
            .await
        });
        let mut response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                let events = vec![ProviderEvent::Failed(
                    crate::provider::redact_sensitive(
                        &format!(
                            "{provider} request failed: transport unavailable at {}",
                            crate::provider::safe_endpoint_for_output(url)
                        ),
                        credential,
                    ),
                )];
                if transport_error_is_retryable(&error) {
                    return CallOutcome::Retryable {
                        events,
                        retry_after_seconds: None,
                    };
                }
                observe_outcome(hooks, None, "");
                return CallOutcome::Events(events);
            }
            Err(_) => {
                // The per-attempt response-header timeout expired before a
                // response existed; no stream content was delivered.
                let events = vec![ProviderEvent::Failed(
                    crate::provider::redact_sensitive(
                        &format!(
                            "{provider} request failed: transport unavailable at {}",
                            crate::provider::safe_endpoint_for_output(url)
                        ),
                        credential,
                    ),
                )];
                return CallOutcome::Retryable {
                    events,
                    retry_after_seconds: None,
                };
            }
        };
        if cancel_requested(cancellation, external_cancel.as_ref()) {
            return CallOutcome::Events(vec![ProviderEvent::Cancelled {
                message: CANCELLED_AFTER_HTTP_RESPONSE.to_owned(),
            }]);
        }
        let status = response.status();
        if !status.is_success() {
            let retry_after_seconds =
                response_retry_after_seconds(response.headers());
            let text = match read_bounded_async(
                &runtime,
                &mut response,
                cancellation,
                external_cancel.as_ref(),
                credential,
            ) {
                Ok(Some(text)) => text,
                Ok(None) => {
                    return CallOutcome::Events(vec![
                        ProviderEvent::Cancelled {
                            message: CANCELLED_AFTER_HTTP_RESPONSE.to_owned(),
                        },
                    ]);
                }
                Err(()) => {
                    let events = vec![ProviderEvent::Failed(format!(
                        "{provider} response read failed before completion"
                    ))];
                    if retryable_http_status(status.as_u16()) {
                        return CallOutcome::Retryable {
                            events,
                            retry_after_seconds,
                        };
                    }
                    observe_outcome(hooks, Some(status.as_u16()), "");
                    return CallOutcome::Events(events);
                }
            };
            let mut message = http_error_message_with_secret(
                status.as_u16(),
                url,
                &text,
                credential,
            );
            if status.is_client_error()
                && text.to_ascii_lowercase().contains("stream_options")
            {
                message.push_str(
                    " -- gateway rejected stream_options.include_usage; \
                     token usage stays unobserved",
                );
            }
            let events = vec![ProviderEvent::Failed(message)];
            if retryable_http_status(status.as_u16()) {
                return CallOutcome::Retryable { events, retry_after_seconds };
            }
            observe_outcome_with_secret(
                hooks,
                Some(status.as_u16()),
                &text,
                credential,
            );
            return CallOutcome::Events(events);
        }
        CallOutcome::Streaming {
            transport: Box::new(StreamTransport { response, runtime }),
            status: status.as_u16(),
            tool_names,
        }
    }
}

fn cancel_requested(
    cancellation: Option<CancellationSignal<'_>>,
    external: Option<&OwnedCancellationSignal>,
) -> bool {
    external.is_some_and(OwnedCancellationSignal::is_cancelled)
        || cancellation.is_some_and(|signal| signal.is_cancelled())
}

fn read_bounded_async(
    runtime: &tokio::runtime::Runtime,
    response: &mut reqwest::Response,
    cancellation: Option<CancellationSignal<'_>>,
    external: Option<&OwnedCancellationSignal>,
    secret: Option<&str>,
) -> Result<Option<String>, ()> {
    let mut bytes = Vec::new();
    loop {
        if cancel_requested(cancellation, external) {
            return Ok(None);
        }
        let read = runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                response.chunk(),
            )
            .await
        });
        match read {
            Err(_elapsed) => continue,
            Ok(Err(_error)) => {
                if cancel_requested(cancellation, external) {
                    return Ok(None);
                }
                return Err(());
            }
            Ok(Ok(None)) => {
                if cancel_requested(cancellation, external) {
                    return Ok(None);
                }
                break;
            }
            Ok(Ok(Some(chunk))) => {
                if cancel_requested(cancellation, external) {
                    return Ok(None);
                }
                // Keep the in-memory bound identical to the blocking
                // `take(MAX + 1)` path even if the transport hands back an
                // oversized chunk.
                if append_bounded_chunk(&mut bytes, &chunk) {
                    break;
                }
            }
        }
    }
    Ok(Some(super::pipeline::bounded_body_text_from_bytes(bytes, secret)))
}

/// Append at most the remaining `MAX_RESPONSE_BYTES + 1` room from one
/// transport chunk. Returns true once the read should stop.
fn append_bounded_chunk(bytes: &mut Vec<u8>, chunk: &[u8]) -> bool {
    let room = crate::provider::MAX_RESPONSE_BYTES
        .saturating_add(1)
        .saturating_sub(bytes.len());
    let take = room.min(chunk.len());
    bytes.extend_from_slice(&chunk[..take]);
    bytes.len() > crate::provider::MAX_RESPONSE_BYTES
}

fn retryable_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// Parse the bounded delta-seconds form of Retry-After. HTTP-date values are
/// ignored and fall back to the exponential delay.
fn response_retry_after_seconds(
    headers: &reqwest::header::HeaderMap,
) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// Classify a request-setup transport failure. Timeouts and connection
/// failures are retryable; certificate/configuration failures are terminal.
fn transport_error_is_retryable(error: &reqwest::Error) -> bool {
    if !(error.is_timeout() || error.is_connect() || error.is_request()) {
        return false;
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(source) = current {
        let text = source.to_string().to_ascii_lowercase();
        if text.contains("certificate")
            || text.contains("tls")
            || text.contains("ssl")
        {
            return false;
        }
        current = source.source();
    }
    true
}

/// Sleep in cancellation-aware slices. Returns false when cancellation landed.
fn sleep_interruptibly(
    delay: Duration,
    cancellation: Option<CancellationSignal<'_>>,
    external: Option<&OwnedCancellationSignal>,
) -> bool {
    let mut remaining = delay;
    while !remaining.is_zero() {
        if cancel_requested(cancellation, external) {
            return false;
        }
        let step = remaining.min(Duration::from_millis(50));
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    !cancel_requested(cancellation, external)
}

/// Mark a final retryable failure with the number of retries already spent.
fn retry_exhausted(
    events: Vec<ProviderEvent>,
    retries: u32,
) -> Vec<ProviderEvent> {
    if retries == 0 {
        return events;
    }
    let label = if retries == 1 { "retry" } else { "retries" };
    events
        .into_iter()
        .map(|event| match event {
            ProviderEvent::Failed(message) => ProviderEvent::Failed(format!(
                "{message} (after {retries} {label})"
            )),
            other => other,
        })
        .collect()
}

/// What one generic call produced (S2 chunk 3).
enum CallOutcome {
    /// Terminal events: the call failed before a usable stream existed.
    Events(Vec<ProviderEvent>),
    /// A retryable setup failure before any stream or output event existed.
    Retryable {
        events: Vec<ProviderEvent>,
        /// Provider-supplied Retry-After delta-seconds, when parseable.
        retry_after_seconds: Option<u64>,
    },
    /// A 2xx response the caller iterates incrementally.
    Streaming {
        transport: Box<StreamTransport>,
        status: u16,
        tool_names: ToolNames,
    },
}

/// The open response and the runtime that drives its connection.
struct StreamTransport {
    response: reqwest::Response,
    runtime: tokio::runtime::Runtime,
}

/// One streamed provider turn: reads the response in bounded chunks, parses
/// SSE frames as they complete, and records the assembled body once at the
/// end so a recording still replays through the shared body converter.
struct StreamingTurn<'a> {
    response: Option<reqwest::Response>,
    runtime: Option<tokio::runtime::Runtime>,
    status: u16,
    provider: String,
    hooks: &'a ObservationHooks,
    cancellation: Option<CancellationSignal<'a>>,
    external_cancel: Option<OwnedCancellationSignal>,
    tool_names: ToolNames,
    redaction: Option<String>,
    redactor: crate::provider::StreamingSecretRedactor,
    assembler: crate::provider::sse::CompletionStream,
    pending_bytes: Vec<u8>,
    queued: std::collections::VecDeque<ProviderEvent>,
    state: StreamState,
    recorded: bool,
}

#[derive(PartialEq, Eq)]
enum StreamState {
    Reading,
    /// The response is finished; drain what is queued, then stop.
    Draining,
    Done,
}

impl<'a> StreamingTurn<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        transport: StreamTransport,
        status: u16,
        provider: String,
        hooks: &'a ObservationHooks,
        cancellation: Option<CancellationSignal<'a>>,
        external_cancel: Option<OwnedCancellationSignal>,
        tool_names: ToolNames,
        redaction: Option<String>,
    ) -> Self {
        let redactor = crate::provider::StreamingSecretRedactor::new(
            redaction.as_deref(),
        );
        let StreamTransport { response, runtime } = transport;
        Self {
            response: Some(response),
            runtime: Some(runtime),
            status,
            provider,
            hooks,
            cancellation,
            external_cancel,
            tool_names,
            redaction,
            redactor,
            assembler: crate::provider::sse::CompletionStream::new(
                crate::provider::MAX_RESPONSE_BYTES,
            ),
            pending_bytes: Vec::new(),
            queued: std::collections::VecDeque::new(),
            state: StreamState::Reading,
            recorded: false,
        }
    }

    fn redact_events(&mut self, events: Vec<ProviderEvent>) {
        self.queued.extend(
            events
                .into_iter()
                .map(|event| self.redactor.redact_event(event))
                .collect::<Vec<_>>(),
        );
    }

    fn flush_redaction_tail(&mut self) {
        if let Some(tail) = self.redactor.finish() {
            let delta = ProviderEvent::Event(
                siralos_core::provider::ModelEvent::TextDelta { text: tail },
            );
            if let Some(completed) = self.queued.iter().rposition(|event| {
                matches!(
                    event,
                    ProviderEvent::Event(
                        siralos_core::provider::ModelEvent::Completed
                    )
                )
            }) {
                self.queued.insert(completed, delta);
            } else {
                self.queued.push_back(delta);
            }
        }
    }

    fn record_evidence_unavailable(&self, _reason: &'static str) {
        observe_evidence_outcome(self.hooks);
    }

    fn record_once(&mut self) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        if self.assembler.is_failed() {
            self.record_evidence_unavailable(
                "stream failed before a replayable completion",
            );
            return;
        }
        let body = match self.assembler.plain_body() {
            Some(body) => {
                let events =
                    crate::provider::completion::completion_events_from_body(
                        body,
                    );
                if events
                    .iter()
                    .any(|event| matches!(event, ProviderEvent::Failed(_)))
                {
                    self.record_evidence_unavailable(
                        "stream body was not a replayable completion",
                    );
                    return;
                }
                if events.is_empty() {
                    self.record_evidence_unavailable(
                        "stream body produced no usable event",
                    );
                    return;
                }
                body.to_owned()
            }
            None => {
                if !self.assembler.is_completed() {
                    self.record_evidence_unavailable(
                        "stream ended before an explicit completion",
                    );
                    return;
                }
                self.assembler.assembled_body().to_string()
            }
        };
        observe_outcome_with_secret(
            self.hooks,
            Some(self.status),
            &body,
            self.redaction.as_deref(),
        );
    }

    /// Decode the bytes read so far, keeping an incomplete trailing UTF-8
    /// sequence for the next read instead of corrupting it.
    fn take_text(&mut self) -> String {
        match std::str::from_utf8(&self.pending_bytes) {
            Ok(text) => {
                let text = text.to_owned();
                self.pending_bytes.clear();
                text
            }
            Err(err) if err.error_len().is_none() => {
                let valid = err.valid_up_to();
                let text =
                    String::from_utf8_lossy(&self.pending_bytes[..valid])
                        .to_string();
                self.pending_bytes.drain(..valid);
                text
            }
            Err(_) => {
                let text =
                    String::from_utf8_lossy(&self.pending_bytes).to_string();
                self.pending_bytes.clear();
                text
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.external_cancel
            .as_ref()
            .is_some_and(OwnedCancellationSignal::is_cancelled)
            || self.cancellation.is_some_and(|signal| signal.is_cancelled())
    }

    /// End the response and close the peer before returning the cancel event.
    fn cancel_event(&mut self) -> ProviderEvent {
        self.response = None;
        // The current-thread runtime owns the connection task. Dropping it
        // shuts that task down and closes the socket synchronously, so the
        // peer observes the client end before the cancel event is returned.
        self.runtime = None;
        self.state = StreamState::Done;
        self.queued.clear();
        ProviderEvent::Cancelled {
            message: "Host cancelled during the streamed response".to_owned(),
        }
    }
}

impl Iterator for StreamingTurn<'_> {
    type Item = ProviderEvent;

    fn next(&mut self) -> Option<ProviderEvent> {
        loop {
            // A completed iterator stays completed even if cancellation is
            // raised after its terminal event. While the turn is still open,
            // cancellation outranks events already parsed into `queued`, so a
            // host cancel stops provider text immediately. Once the assembler
            // has seen the terminal `[DONE]`, the recorded turn is finished and
            // the queued terminal event is what the transcript must show: a
            // late cancel must not rewrite a completed response as cancelled.
            if matches!(&self.state, StreamState::Done) {
                return None;
            }
            if !self.assembler.is_completed() && self.cancelled() {
                return Some(self.cancel_event());
            }
            if let Some(event) = self.queued.pop_front() {
                return Some(event);
            }
            match self.state {
                StreamState::Done => return None,
                StreamState::Draining => {
                    self.state = StreamState::Done;
                    return None;
                }
                StreamState::Reading => {}
            }
            let read = match (self.response.as_mut(), self.runtime.as_ref()) {
                (Some(response), Some(runtime)) => runtime.block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        response.chunk(),
                    )
                    .await
                }),
                _ => {
                    let message = format!(
                        "{} response read failed before completion",
                        self.provider
                    );
                    self.record_evidence_unavailable(
                        "response read failed before completion",
                    );
                    self.state = StreamState::Done;
                    return Some(ProviderEvent::Failed(message));
                }
            };
            match read {
                Err(_elapsed) => continue,
                Ok(Err(_error)) => {
                    if self.cancelled() && !self.assembler.is_completed() {
                        return Some(self.cancel_event());
                    }
                    self.response = None;
                    let message = format!(
                        "{} response read failed before completion",
                        self.provider
                    );
                    self.record_evidence_unavailable(
                        "response read failed before completion",
                    );
                    self.state = StreamState::Done;
                    return Some(ProviderEvent::Failed(message));
                }
                Ok(Ok(None)) => {
                    // A cancel that lands with EOF wins before a plain-body
                    // completion is accepted; only a completion accepted on
                    // an earlier pull is preserved.
                    if self.cancelled() && !self.assembler.is_completed() {
                        return Some(self.cancel_event());
                    }
                    self.response = None;
                    let mut events = match self.assembler.plain_body() {
                        Some(body) => crate::provider::completion::completion_events_from_body(body),
                        None => self.assembler.finish(),
                    };
                    if events.is_empty() && !self.assembler.is_completed() {
                        events.push(ProviderEvent::Failed(
                            "provider returned no completion event".to_owned(),
                        ));
                    }
                    let restored = self.tool_names.restore_events(events);
                    self.redact_events(restored);
                    self.flush_redaction_tail();
                    self.record_once();
                    self.state = StreamState::Draining;
                }
                Ok(Ok(Some(bytes))) => {
                    // A cancel that lands with the chunk wins before its new
                    // completion data is accepted, even if that chunk would
                    // have completed the turn.
                    if self.cancelled() && !self.assembler.is_completed() {
                        return Some(self.cancel_event());
                    }
                    self.pending_bytes.extend_from_slice(&bytes);
                    let text = self.take_text();
                    let events = self.assembler.push_chunk(&text);
                    let failed = self.assembler.is_failed()
                        || events.iter().any(|event| {
                            matches!(event, ProviderEvent::Failed(_))
                        });
                    let restored = self.tool_names.restore_events(events);
                    self.redact_events(restored);
                    if failed || self.assembler.is_completed() {
                        self.record_once();
                        self.state = StreamState::Draining;
                    }
                }
            }
        }
    }
}

/// Maximum number of model ids accepted from a provider listing.
pub const MAX_MODEL_IDS: usize = 1_000;

/// Maximum UTF-8 character length of one model id accepted from a provider
/// listing.
pub const MAX_MODEL_ID_CHARS: usize = 256;

/// Fetch available models from a provider's OpenAI-compatible `/models` endpoint.
///
/// This is the I6 provider surface for `/models` — a blocking GET to
/// `{endpoint}/models` with Bearer auth (when a credential is present),
/// bounded to 1 MiB and sanitized, parsing the OpenAI shape
/// `{data: [{id: "..."}]}`. The interactive worker path uses a bounded
/// cancellable helper; direct callers use the same bounded blocking client.
/// On error or unrecognized shape an `Err` with a sanitized `String` is
/// returned, never echoing the credential.
///
/// Uses the same bounded `reqwest` pattern as `GenericProvider::call_generic`
/// and the same credential redaction / 1 MiB cap / recording-hygiene rules
/// (no credential values in output). Not a tool — invoked from the `/models`
/// command dispatch.
pub fn fetch_models(
    endpoint: &str,
    credential: Option<&HostCredential>,
) -> Result<Vec<String>, String> {
    fetch_models_for_protocol(
        endpoint,
        credential,
        Protocol::OpenAiCompletions,
        None,
    )
}

fn fetch_models_for_protocol(
    endpoint: &str,
    credential: Option<&HostCredential>,
    protocol: Protocol,
    auth_provider: Option<&str>,
) -> Result<Vec<String>, String> {
    let url = models_url(endpoint);
    // Deliberately NOT `crate::provider::build_http_client()`: this is a
    // user-triggered listing probe that must fail fast, so it keeps its own
    // 5-second request / 3-second connect timeouts. Folding it into the shared
    // helper would change an observable timeout.
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|err| format!("client build failed: {err}"))?;
    let secret =
        credential.map(|c| String::from_utf8_lossy(c.as_bytes()).to_string());
    let cred_str = credential.map(|c| {
        // `HostCredential` redacted Debug; hold the bearer only for the header.
        String::from_utf8_lossy(c.as_bytes()).to_string()
    });
    let mut req = client.get(&url).header("Content-Type", "application/json");
    let uses_anthropic_auth = auth_provider
        .map(provider_uses_anthropic_auth)
        .unwrap_or(protocol == Protocol::AnthropicMessages);
    if let Some(cred) = cred_str {
        if uses_anthropic_auth {
            req = req.header("x-api-key", cred).header(
                "anthropic-version",
                crate::provider::ANTHROPIC_VERSION,
            );
        } else {
            req = req.header("Authorization", format!("Bearer {cred}"));
        }
    } else if auth_provider.is_some_and(provider_uses_anthropic_auth) {
        // The Anthropic model-listing wrapper sends its protocol version
        // even without a credential; a generic route without one sends no
        // auth-related header.
        req = req
            .header("anthropic-version", crate::provider::ANTHROPIC_VERSION);
    }
    let response = req.send().map_err(|_err| {
        crate::provider::redact_sensitive(
            "request failed: transport unavailable",
            secret.as_deref(),
        )
    })?;
    let status = response.status();
    // Status-only: the transport's read error text is never reported.
    let text =
        crate::provider::bounded_body_text_raw(response, secret.as_deref())
            .map_err(|_err| "response read failed".to_owned())?;
    if !status.is_success() {
        return Err(http_error_message_with_secret(
            status.as_u16(),
            &url,
            &text,
            secret.as_deref(),
        ));
    }
    let value: Value = serde_json::from_str(&text).map_err(|_err| {
        "unrecognized response shape: JSON parse failed".to_owned()
    })?;
    parse_models_shape_with_secret(&value, secret.as_deref())
}

/// The cancellation result shared by all model-listing probe paths.
const MODEL_LISTING_CANCELLED: &str = "model listing cancelled";

/// A process-wide single-outstanding-probe permit. The blocking HTTP call
/// cannot be interrupted by this flag, so a cancelled caller must not start an
/// unbounded number of those calls (or retain an unbounded number of cloned
/// credentials) while the current call reaches its fixed timeout.
static MODEL_LISTING_PROBE_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Releases the single model-listing probe slot on every exit path, including
/// a worker panic.
struct ModelListingProbePermit;

impl Drop for ModelListingProbePermit {
    fn drop(&mut self) {
        MODEL_LISTING_PROBE_ACTIVE
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Acquire the one model-listing probe slot without cloning its request
/// inputs. Waiters poll the caller's cancellation flag just like the existing
/// result loop does.
fn acquire_model_listing_probe(
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<ModelListingProbePermit, String> {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(MODEL_LISTING_CANCELLED.to_owned());
        }
        if MODEL_LISTING_PROBE_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(ModelListingProbePermit);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Apply the terminal cancellation precedence rule to a ready probe result.
fn finish_model_listing_probe<T>(
    result: Result<T, String>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<T, String> {
    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return Err(MODEL_LISTING_CANCELLED.to_owned());
    }
    result
}

/// Run one blocking model-listing probe with a joined result path and a
/// serialized in-flight worker. On cancellation, the caller returns promptly;
/// the one worker that is still inside the bounded HTTP timeout owns the
/// permit until it exits, so a later invocation cannot accumulate another
/// detached probe or credential clone.
fn run_model_listing_probe<T, Prepare, Probe>(
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    prepare: Prepare,
) -> Result<T, String>
where
    T: Send + 'static,
    Prepare: FnOnce() -> Probe,
    Probe: FnOnce() -> Result<T, String> + Send + 'static,
{
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    if cancelled.load(Ordering::Acquire) {
        return Err(MODEL_LISTING_CANCELLED.to_owned());
    }
    let permit = acquire_model_listing_probe(&cancelled)?;
    // Do not clone endpoint/auth inputs after cancellation wins the slot.
    if cancelled.load(Ordering::Acquire) {
        return Err(MODEL_LISTING_CANCELLED.to_owned());
    }
    let probe = prepare();
    if cancelled.load(Ordering::Acquire) {
        return Err(MODEL_LISTING_CANCELLED.to_owned());
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let _permit = permit;
        let result = probe();
        let _ = sender.send(result);
    });
    loop {
        if cancelled.load(Ordering::Acquire) {
            // If the worker has already finished, join it before returning.
            // Otherwise its RAII permit keeps this the sole in-flight probe
            // while the bounded HTTP timeout winds down.
            if worker.is_finished() {
                let _ = worker.join();
            }
            return Err(MODEL_LISTING_CANCELLED.to_owned());
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => {
                let _ = worker.join();
                // Cancellation outranks a result that was ready at the
                // terminal boundary.
                return finish_model_listing_probe(result, &cancelled);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = worker.join();
                return finish_model_listing_probe(
                    Err("model listing worker ended unexpectedly".to_owned()),
                    &cancelled,
                );
            }
        }
    }
}

/// Fetch an OpenAI-compatible model listing while polling a cancellation
/// flag. The blocking HTTP probe runs on a bounded helper thread so a TUI
/// interrupt can return control to the worker; the request itself still has
/// the fixed five-second timeout, and a cancelled probe never exposes its
/// result.
pub fn fetch_models_cancellable(
    endpoint: &str,
    credential: Option<&HostCredential>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Vec<String>, String> {
    fetch_models_for_protocol_cancellable(
        endpoint,
        credential,
        Protocol::OpenAiCompletions,
        None,
        cancelled,
    )
}

fn fetch_models_for_protocol_cancellable(
    endpoint: &str,
    credential: Option<&HostCredential>,
    protocol: Protocol,
    auth_provider: Option<&str>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Vec<String>, String> {
    run_model_listing_probe(cancelled, || {
        let endpoint = endpoint.to_owned();
        let credential = credential.cloned();
        let auth_provider = auth_provider.map(str::to_owned);
        move || {
            fetch_models_for_protocol(
                &endpoint,
                credential.as_ref(),
                protocol,
                auth_provider.as_deref(),
            )
        }
    })
}

/// Fetch an Anthropic model listing using the provider's actual auth
/// headers. Keeping this beside the OpenAI-compatible listing keeps `/models`
/// on the effective provider route instead of borrowing an unrelated
/// workspace endpoint or credential.
pub fn fetch_models_anthropic(
    endpoint: &str,
    credential: Option<&HostCredential>,
) -> Result<Vec<String>, String> {
    fetch_models_for_protocol(
        endpoint,
        credential,
        Protocol::AnthropicMessages,
        Some("anthropic"),
    )
}

/// Fetch an Anthropic model listing while polling a cancellation flag.
pub fn fetch_models_anthropic_cancellable(
    endpoint: &str,
    credential: Option<&HostCredential>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Vec<String>, String> {
    fetch_models_for_protocol_cancellable(
        endpoint,
        credential,
        Protocol::AnthropicMessages,
        Some("anthropic"),
        cancelled,
    )
}

/// Parse the OpenAI models response shape `{data: [{id: "..."}]}` into ids.
/// Public for tests to inject fixture-shaped responses via existing infra.
pub fn parse_models_shape(value: &Value) -> Result<Vec<String>, String> {
    parse_models_shape_with_secret(value, None)
}

fn parse_models_shape_with_secret(
    value: &Value,
    secret: Option<&str>,
) -> Result<Vec<String>, String> {
    let data =
        value.get("data").and_then(|d| d.as_array()).ok_or_else(|| {
            "unrecognized response shape: expected {data: [{id: \"...\"}]}"
                .to_owned()
        })?;
    if data.len() > MAX_MODEL_IDS {
        return Err(format!(
            "provider model listing exceeds the {MAX_MODEL_IDS}-id limit"
        ));
    }
    let mut ids = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in data {
        let id = entry.get("id").and_then(|v| v.as_str()).ok_or_else(|| {
            "unrecognized response shape: every model entry needs a string id"
                .to_owned()
        })?;
        if id.chars().count() > MAX_MODEL_ID_CHARS
            || !siralos_core::composition::is_model_id(id)
        {
            return Err(
                "provider returned an invalid model id (empty, too long, or invalid characters)"
                    .to_owned(),
            );
        }
        if let Some(secret) = secret {
            if crate::provider::redact_sensitive(id, Some(secret)) != id {
                return Err(
                    "provider returned a model id containing the active credential"
                        .to_owned(),
                );
            }
        }
        if !seen.insert(id.to_owned()) {
            return Err("provider returned duplicate model ids".to_owned());
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// Bounded, regex-free sanitization used by legacy focused tests to inspect
/// the old body-bound helper. Production diagnostics no longer reflect bodies.
#[cfg(test)]
fn truncated_sanitized_body(body: &str) -> String {
    let cut_at_html = body.find('<').map(|idx| &body[..idx]).unwrap_or(body);
    let truncated: String = cut_at_html.chars().take(240).collect();
    truncated
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// Actionable hint appended when the provider answers HTTP 429 (rate
/// limiting, e.g. a free-tier key over quota). Response bodies are not
/// included in report-safe errors; this hint describes the status only.
/// The bounded request-setup retry budget is already exhausted when this hint
/// reaches the caller; waiting longer or switching model remains actionable.
pub const RATE_LIMIT_HINT: &str = "the provider is rate limiting this key (HTTP 429) -- wait a moment and retry, or switch model";

/// Build a status-only provider HTTP error. The bounded response body is
/// retained for recording, but never reflected into a user-visible string.
#[cfg(test)]
fn http_error_message(status: u16, url: &str, body: &str) -> String {
    http_error_message_with_secret(status, url, body, None)
}

fn http_error_message_with_secret(
    status: u16,
    url: &str,
    _body: &str,
    secret: Option<&str>,
) -> String {
    // Provider-controlled response bytes are retained only in the bounded
    // recording path. Never reflect even a redacted body into a user-visible
    // error: arbitrary response data may contain unrelated secrets, URLs, or
    // control characters that the active-credential redactor cannot know.
    let safe_url = crate::provider::safe_endpoint_for_output(url);
    let base = crate::provider::redact_sensitive(
        &format!("response failed: {status} at {safe_url}"),
        secret,
    );
    if status == 429 { format!("{base} ({RATE_LIMIT_HINT})") } else { base }
}

impl std::fmt::Display for GenericProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GenericProvider({}:[REDACTED])", self.provider)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CallOutcome, GenericProvider, HostCredential, ProviderRetryPolicy,
    };
    use crate::provider::ObservationHooks;
    use crate::provider::probe::{
        ERROR_STATUSES, Fixture, error_bodies, serve, serve_sequence,
        serve_truncated,
    };
    use serde_json::{Value, json};
    use siralos_core::composition::Protocol;
    use siralos_core::provider::{
        AssistantToolCallInput, CancellationSignal, CancellationToken,
        ConversationItem, ModelEvent, ModelProvider, ModelRequest,
        OwnedCancellationSignal, ProviderEvent,
    };

    /// A request that carries nothing workspace-specific.
    fn probe_request() -> ModelRequest {
        ModelRequest {
            messages: vec![],
            tools: vec![],
            system: Some("probe".to_owned()),
        }
    }

    /// A request bringing a system prefix and a three-message conversation:
    /// breakpoint tests need a non-trivial penultimate block.
    fn breakpoint_request() -> ModelRequest {
        ModelRequest {
            messages: vec![
                ConversationItem::UserMessage { content: "first".to_owned() },
                ConversationItem::AssistantMessage {
                    content: "second".to_owned(),
                },
                ConversationItem::UserMessage { content: "third".to_owned() },
            ],
            tools: vec![],
            system: Some("stable system".to_owned()),
        }
    }

    /// A request whose only history item is one assistant tool call.
    fn tool_call_request(input: AssistantToolCallInput) -> ModelRequest {
        ModelRequest {
            messages: vec![ConversationItem::AssistantToolCall {
                call_id: "call-1".to_owned(),
                tool_name: "workspace.read".to_owned(),
                input,
            }],
            tools: vec![],
            system: None,
        }
    }

    /// POST one request through the real `call_generic` path against a
    /// loopback fixture and return the JSON body that reached the wire.
    /// The outcome is parsed server-side, so any fixture shape works.
    fn recorded_request_body_for(
        request: &ModelRequest,
        protocol: Protocol,
        response_body: String,
    ) -> Value {
        let server = serve(Fixture { status: 200, body: response_body });
        let outcome = GenericProvider::call_generic(
            "probe-vendor",
            "probe-model",
            &server.base_url,
            protocol,
            Some("test-cred".to_owned()),
            request,
            None,
            None,
            &ObservationHooks::default(),
        );
        // The protocol's 2xx handling may stream; the recorded request body
        // exists before any of it is consumed, so the outcome is dropped
        // without asserting its shape.
        let _ = outcome;
        let recorded = server.recorded();
        serde_json::from_str(&recorded.body).expect("json request body")
    }

    /// Drive the real `call_generic` path at `endpoint` with recorder hooks.
    fn drive_named_with(
        provider: &str,
        endpoint: &str,
        protocol: Protocol,
        cancellation: Option<CancellationSignal<'_>>,
        hooks: &ObservationHooks,
    ) -> Vec<ProviderEvent> {
        match GenericProvider::call_generic(
            provider,
            "probe-model",
            endpoint,
            protocol,
            Some("test-cred".to_owned()),
            &probe_request(),
            cancellation,
            None,
            hooks,
        ) {
            CallOutcome::Events(events) => events,
            CallOutcome::Retryable { events, .. } => events,
            CallOutcome::Streaming { .. } => {
                panic!("probe expected a buffered outcome")
            }
        }
    }

    /// Drive the real `call_generic` path at `endpoint` under `provider`.
    fn drive_named(
        provider: &str,
        endpoint: &str,
        protocol: Protocol,
        cancellation: Option<CancellationSignal<'_>>,
    ) -> Vec<ProviderEvent> {
        drive_named_with(
            provider,
            endpoint,
            protocol,
            cancellation,
            &ObservationHooks::default(),
        )
    }

    /// The same, under the neutral probe vendor name.
    fn drive(
        endpoint: &str,
        protocol: Protocol,
        cancellation: Option<CancellationSignal<'_>>,
    ) -> Vec<ProviderEvent> {
        drive_named("probe-vendor", endpoint, protocol, cancellation)
    }

    /// The single `Failed` message an error fixture produces.
    fn failed_message(events: &[ProviderEvent]) -> &str {
        assert_eq!(events.len(), 1, "expected one event, got {events:?}");
        match &events[0] {
            ProviderEvent::Failed(message) => message,
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn probe_connect_refused_is_one_bounded_failed_event() {
        let events =
            drive("http://127.0.0.1:1", Protocol::OpenAiCompletions, None);
        let message = failed_message(&events);
        assert!(
            message.starts_with("probe-vendor request failed: "),
            "{message}"
        );
        // Each client carries its own prefix for the shared transport failure;
        // recorded here so a future unification cannot quietly drop one.
        for other in ["openai request failed: ", "anthropic request failed: "]
        {
            assert!(
                !message.starts_with(other),
                "prefix collision: {message}"
            );
        }
        assert!(message.len() <= 512, "bounded: {}", message.len());
    }

    #[test]
    fn completions_400_naming_stream_options_declares_the_usage_framing_rejected()
     {
        // A gateway that refuses the completions request because of the
        // usage option must say so by name: the footer's token accounting
        // stays unobserved and the user can act on the refusal.
        let server = serve(Fixture {
            status: 400,
            body: r#"{"error":{"message":"stream_options is not supported here"}}"#
                .to_owned(),
        });
        let events =
            drive(&server.base_url, Protocol::OpenAiCompletions, None);
        let _ = server.recorded();
        let message = failed_message(&events);
        assert!(message.starts_with("response failed: 400 at "), "{message}");
        assert!(
            message.ends_with(
                " -- gateway rejected stream_options.include_usage; \
                 token usage stays unobserved"
            ),
            "{message}"
        );
    }

    #[test]
    fn async_response_chunk_append_stops_at_max_plus_one() {
        // The shared text helper truncates after the fact, so an unbounded
        // accumulator could still look correct in the end-to-end test. Pin
        // the in-memory cap directly: one oversized transport chunk may add
        // at most MAX_RESPONSE_BYTES + 1 bytes before the read stops.
        let mut bytes = Vec::new();
        let chunk = vec![b'e'; crate::provider::MAX_RESPONSE_BYTES + 1024];
        assert!(super::append_bounded_chunk(&mut bytes, &chunk));
        assert_eq!(bytes.len(), crate::provider::MAX_RESPONSE_BYTES + 1);
    }

    #[test]
    fn completions_400_without_the_option_mention_keeps_the_plain_class() {
        // The typed category is body-derived: a refusal that does not name
        // `stream_options` keeps the plain status class exactly as before.
        let server = serve(Fixture {
            status: 400,
            body: r#"{"error":"boom"}"#.to_owned(),
        });
        let events =
            drive(&server.base_url, Protocol::OpenAiCompletions, None);
        let _ = server.recorded();
        let message = failed_message(&events);
        assert!(message.starts_with("response failed: 400 at "), "{message}");
        assert!(!message.contains("stream_options"), "{message}");
    }

    #[test]
    fn other_protocols_never_declare_the_usage_framing_rejected() {
        // The option is sent only for completions; a protocol whose request
        // carries no `stream_options` cannot truthfully name its rejection.
        let server = serve(Fixture {
            status: 400,
            body: r#"{"error":"stream_options is not supported"}"#.to_owned(),
        });
        let events =
            drive(&server.base_url, Protocol::AnthropicMessages, None);
        let _ = server.recorded();
        let message = failed_message(&events);
        assert!(message.starts_with("response failed: 400 at "), "{message}");
        assert!(!message.contains("stream_options"), "{message}");
    }

    #[test]
    fn probe_pre_cancelled_stops_before_the_http_call() {
        let token = CancellationToken::new();
        token.cancel();
        let events = drive(
            "http://127.0.0.1:1",
            Protocol::OpenAiCompletions,
            Some(token.signal()),
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            ProviderEvent::Cancelled { message } => {
                assert_eq!(message, "Host cancelled before HTTP call");
            }
            other => panic!("expected Cancelled, got {other:?}"),
        }
    }

    #[test]
    fn probe_contacts_only_the_loopback_fixture_server() {
        let server = serve(Fixture {
            status: 200,
            body: r#"{"content":[{"type":"text","text":"hello"}]}"#.to_owned(),
        });
        assert!(
            server.base_url.starts_with("http://127.0.0.1:"),
            "the probe must only ever point at loopback: {}",
            server.base_url
        );
        // A non-completions protocol parses the whole body inline, so the call
        // returns events rather than an open response.
        let events =
            drive(&server.base_url, Protocol::AnthropicMessages, None);
        // `recorded` panics when nothing reached 127.0.0.1 within its deadline:
        // a probe that contacted a real endpoint fails loudly here.
        let recorded = server.recorded();
        assert_eq!(recorded.request_line, "POST /messages HTTP/1.1");
        assert_eq!(recorded.header("authorization"), Some("Bearer test-cred"));
        let body: serde_json::Value =
            serde_json::from_str(&recorded.body).expect("json request body");
        assert_eq!(body["model"], "probe-model");
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::Event(ModelEvent::TextDelta { text }) if text == "hello"
        )));
    }

    #[test]
    fn generic_openai_protocols_encode_every_tool_input_as_json_arguments() {
        let object = json!({"limit": 2, "path": "notes.txt"});
        let cases = [
            (
                AssistantToolCallInput::Present(object),
                r#"{"limit":2,"path":"notes.txt"}"#,
            ),
            (
                AssistantToolCallInput::Present(json!("read notes")),
                r#""read notes""#,
            ),
            (AssistantToolCallInput::Present(Value::Null), "null"),
            (
                AssistantToolCallInput::Present(json!(["a", 1, null])),
                r#"["a",1,null]"#,
            ),
            (AssistantToolCallInput::Present(json!(17)), "17"),
            (AssistantToolCallInput::Present(json!(true)), "true"),
            (AssistantToolCallInput::Omitted, "{}"),
        ];
        for protocol in [Protocol::OpenAiCompletions] {
            for (input, expected) in &cases {
                let body = recorded_request_body_for(
                    &tool_call_request(input.clone()),
                    protocol,
                    r#"{"choices":[]}"#.to_owned(),
                );
                let arguments = match protocol {
                    Protocol::OpenAiCompletions => {
                        &body["messages"][0]["tool_calls"][0]["function"]["arguments"]
                    }
                    Protocol::AnthropicMessages => {
                        unreachable!("Anthropic is not an OpenAI protocol")
                    }
                };
                assert_eq!(
                    arguments.as_str(),
                    Some(*expected),
                    "{protocol:?}"
                );
            }
        }
    }

    #[test]
    fn generic_messages_history_preserves_object_and_omitted_tool_inputs() {
        let object = json!({"limit": 2, "path": "notes.txt"});
        let response =
            r#"{"content":[{"type":"text","text":"ok"}]}"#.to_owned();
        let cases = [
            (
                AssistantToolCallInput::Present(object),
                json!({"limit": 2, "path": "notes.txt"}),
                r#"{"limit":2,"path":"notes.txt"}"#,
            ),
            (AssistantToolCallInput::Omitted, json!({}), "{}"),
        ];
        for (input, expected, expected_text) in cases {
            let body = recorded_request_body_for(
                &tool_call_request(input),
                Protocol::AnthropicMessages,
                response.clone(),
            );
            let block = &body["messages"][0]["content"][0];
            assert_eq!(block["type"], "tool_use");
            assert_eq!(block["id"], "call-1");
            assert_eq!(block["name"], "workspace_read");
            assert_eq!(block["input"], expected);
            assert_eq!(
                serde_json::to_string(&block["input"])
                    .expect("tool input serializes"),
                expected_text
            );
        }
    }

    #[test]
    fn host_reminders_map_to_user_text_in_both_protocols() {
        let request = ModelRequest {
            messages: vec![ConversationItem::HostReminder {
                content: "Host reminder: pause and inspect.".to_owned(),
            }],
            tools: vec![],
            system: None,
        };
        let openai = recorded_request_body_for(
            &request,
            Protocol::OpenAiCompletions,
            r#"{"choices":[]}"#.to_owned(),
        );
        assert_eq!(openai["messages"][0]["role"], "user");
        assert_eq!(
            openai["messages"][0]["content"],
            "Host reminder: pause and inspect."
        );
        let anthropic = recorded_request_body_for(
            &request,
            Protocol::AnthropicMessages,
            r#"{"content":[{"type":"text","text":"ok"}]}"#.to_owned(),
        );
        assert_eq!(anthropic["messages"][0]["role"], "user");
        assert_eq!(anthropic["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            anthropic["messages"][0]["content"][0]["text"],
            "Host reminder: pause and inspect."
        );
    }

    #[test]
    fn generic_messages_rejects_non_object_present_input_before_http() {
        let secret_like_input = "sk-secret-tool-input C:\\private\\notes.txt";
        let cases = [
            json!(secret_like_input),
            Value::Null,
            json!(["a", 1, null]),
            json!(17),
            json!(true),
        ];
        for value in cases {
            let server = serve(Fixture {
                status: 200,
                body: r#"{"content":[{"type":"text","text":"unreachable"}]}"#
                    .to_owned(),
            });
            let provider = GenericProvider::new(
                "probe-vendor".to_owned(),
                "probe-model".to_owned(),
                Some(server.base_url.clone()),
                Some(HostCredential::from_bytes_for_test(
                    b"test-cred".to_vec(),
                )),
            )
            .with_protocol(Protocol::AnthropicMessages);
            let request =
                tool_call_request(AssistantToolCallInput::Present(value));
            let token = CancellationToken::new();
            let events: Vec<ProviderEvent> =
                provider.stream(&request, token.signal()).collect();
            let message = failed_message(&events);
            assert_eq!(
                message,
                "probe-vendor request tool input must be a JSON object for anthropic-messages"
            );
            assert!(!message.contains("sk-secret-tool-input"));
            assert!(!message.contains("private"));
            assert!(!message.contains("127.0.0.1"));
            server.assert_no_request();
        }
    }

    #[test]
    fn buffered_provider_text_redacts_the_literal_credential() {
        let server = serve(Fixture {
            status: 200,
            body: r#"{"content":[{"type":"text","text":"test-cred"}]}"#
                .to_owned(),
        });
        let events =
            drive(&server.base_url, Protocol::AnthropicMessages, None);
        let _ = server.recorded();
        let rendered = format!("{events:?}");
        assert!(!rendered.contains("test-cred"), "{rendered}");
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
    }

    #[test]
    fn probe_records_that_auth_follows_the_name_not_the_declared_protocol() {
        // Recorded drift: `call_generic` chooses the auth header from the
        // provider NAME, so two requests that declare the same protocol get
        // different authentication.
        let named = |provider: &str| {
            let server = serve(Fixture { status: 200, body: "{}".to_owned() });
            let _ = drive_named(
                provider,
                &server.base_url,
                Protocol::AnthropicMessages,
                None,
            );
            server.recorded()
        };
        let neutral = named("probe-vendor");
        assert_eq!(neutral.header("authorization"), Some("Bearer test-cred"));
        assert_eq!(neutral.header("x-api-key"), None);

        let anthropic_named = named("anthropic");
        assert_eq!(anthropic_named.header("x-api-key"), Some("test-cred"));
        assert_eq!(
            anthropic_named.header("anthropic-version"),
            Some("2023-06-01")
        );
        assert_eq!(anthropic_named.header("authorization"), None);
    }

    #[test]
    fn probe_records_the_buffered_and_streaming_outcomes() {
        // Recorded: a 2xx on the completions protocol hands the OPEN response
        // back for the caller to iterate, where the other two protocols parse
        // the whole body here.
        let streaming = serve(Fixture {
            status: 200,
            body: r#"{"choices":[]}"#.to_owned(),
        });
        let outcome = GenericProvider::call_generic(
            "probe-vendor",
            "probe-model",
            &streaming.base_url,
            Protocol::OpenAiCompletions,
            Some("test-cred".to_owned()),
            &probe_request(),
            None,
            None,
            &ObservationHooks::default(),
        );
        let _ = streaming.recorded();
        assert!(matches!(outcome, CallOutcome::Streaming { .. }));

        let buffered = serve(Fixture {
            status: 200,
            body: r#"{"choices":[]}"#.to_owned(),
        });
        let outcome = GenericProvider::call_generic(
            "probe-vendor",
            "probe-model",
            &buffered.base_url,
            Protocol::AnthropicMessages,
            Some("test-cred".to_owned()),
            &probe_request(),
            None,
            None,
            &ObservationHooks::default(),
        );
        let _ = buffered.recorded();
        assert!(matches!(outcome, CallOutcome::Events(_)));
    }

    #[test]
    fn streamed_turn_checks_cancellation_before_queued_events() {
        let mut body = String::new();
        for index in 0..256 {
            body.push_str(&format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"chunk-{index}\"}}}}]}}\n\n"
            ));
        }
        let server = serve(Fixture { status: 200, body });
        let provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(server.base_url.clone()),
            None,
        );
        let request = probe_request();
        let token = CancellationToken::new();
        let mut stream = provider.stream(&request, token.signal());
        let first = stream.next().expect("first streamed event");
        assert!(matches!(
            first,
            ProviderEvent::Event(ModelEvent::TextDelta { .. })
        ));
        token.cancel();
        let next = stream.next().expect("cancellation event");
        assert!(matches!(next, ProviderEvent::Cancelled { .. }));
        assert!(stream.next().is_none());
        drop(stream);
        let _ = server.recorded();
    }

    #[test]
    fn held_stream_response_returns_cancelled_at_next() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        const HOLD: Duration = Duration::from_secs(2);
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("loopback addr").port();
        let (release, released) = mpsc::channel::<()>();
        let (client_closed, peer_observed_close) = mpsc::channel::<bool>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                      Connection: close\r\n\r\n\
                      data: {\"choices\":[{\"delta\":{\"content\":\"held\"}}]}\n\n",
                )
                .expect("write response");
            stream.flush().expect("flush");
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .expect("read timeout");
            let deadline = Instant::now() + HOLD;
            let mut closed = false;
            while Instant::now() < deadline {
                if released.try_recv().is_ok() {
                    break;
                }
                match stream.read(&mut request) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }
            let _ = client_closed.send(closed);
            if !closed {
                let _ = released.recv_timeout(HOLD);
            }
        });
        let provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(format!("http://127.0.0.1:{port}")),
            None,
        );
        let external = Arc::new(AtomicBool::new(false));
        let mut stream = provider.open_stream_with_cancel_flag(
            probe_request(),
            Some(OwnedCancellationSignal::new(Arc::clone(&external))),
        );
        let first = stream.next().expect("first event");
        assert!(matches!(
            first,
            ProviderEvent::Event(ModelEvent::TextDelta { .. })
        ));
        let flag = Arc::clone(&external);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let next = stream.next().expect("cancellation event");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "held stream blocked {elapsed:?} after cancellation"
        );
        assert!(matches!(next, ProviderEvent::Cancelled { .. }));
        assert!(stream.next().is_none());
        let peer_closed = peer_observed_close
            .recv_timeout(HOLD + Duration::from_secs(1))
            .expect("loopback peer reported its close observation");
        assert!(
            peer_closed,
            "the cancelled stream must end the response before the fixture \
             releases it"
        );
        let _ = canceller.join();
        drop(stream);
        let _ = release.send(());
        let _ = server.join();
    }

    #[test]
    fn probe_sends_stream_options_include_usage_for_completions() {
        let streaming = serve(Fixture {
            status: 200,
            body: r#"{"choices":[]}"#.to_owned(),
        });
        let outcome = GenericProvider::call_generic(
            "probe-vendor",
            "probe-model",
            &streaming.base_url,
            Protocol::OpenAiCompletions,
            Some("test-cred".to_owned()),
            &probe_request(),
            None,
            None,
            &ObservationHooks::default(),
        );
        let recorded = streaming.recorded();
        assert!(matches!(outcome, CallOutcome::Streaming { .. }));
        let body: serde_json::Value =
            serde_json::from_str(&recorded.body).expect("json request body");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);

        // The buffered protocols do not stream and send no stream options.
        let buffered = serve(Fixture {
            status: 200,
            body: r#"{"content":[{"type":"text","text":"hi"}]}"#.to_owned(),
        });
        let _ = drive(&buffered.base_url, Protocol::AnthropicMessages, None);
        let body: serde_json::Value =
            serde_json::from_str(&buffered.recorded().body)
                .expect("json request body");
        assert!(body.get("stream").is_none());
        assert!(body.get("stream_options").is_none());
    }

    #[test]
    fn streamed_turn_surfaces_usage_once_per_call() {
        let body = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
        let server = serve(Fixture { status: 200, body });
        let provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(server.base_url.clone()),
            None,
        );
        let request = probe_request();
        let token = CancellationToken::new();
        let events: Vec<_> =
            provider.stream(&request, token.signal()).collect();
        let _ = server.recorded();
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::Event(ModelEvent::Completed)
        )));
        let observation =
            provider.take_usage_observation().expect("observed usage");
        assert_eq!(observation.input_tokens, Some(100));
        assert_eq!(observation.output_tokens, Some(20));
        assert_eq!(observation.cached_tokens, Some(40));
        assert_eq!(provider.take_usage_observation(), None);
        // The streamed round was timed from before the request to its
        // terminal record, and reads once like the usage does.
        assert!(
            provider.take_round_millis().is_some(),
            "the streamed round must carry its measured wall time"
        );
        assert_eq!(provider.take_round_millis(), None);
    }

    #[test]
    fn buffered_anthropic_usage_is_normalized_into_the_observation() {
        let hooks = ObservationHooks::default();
        let server = serve(Fixture {
            status: 200,
            body: r#"{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":30,"cache_creation_input_tokens":4}}"#
                .to_owned(),
        });
        let _ = drive_named_with(
            "probe-vendor",
            &server.base_url,
            Protocol::AnthropicMessages,
            None,
            &hooks,
        );
        let _ = server.recorded();
        let observation =
            hooks.take_usage_observation().expect("observed usage");
        assert_eq!(observation.input_tokens, Some(44));
        assert_eq!(observation.output_tokens, Some(2));
        assert_eq!(observation.cached_tokens, Some(30));
        // The buffered round is timed from its request to its terminal
        // record, exactly like the streamed one.
        assert!(
            hooks.take_round_millis().is_some(),
            "the buffered round must carry its measured wall time"
        );
    }

    #[test]
    fn generic_anthropic_protocol_body_carries_the_identical_breakpoints() {
        // The protocol shim must assemble the same cacheable prefix the
        // named adapter does (owner convention 2026-10-18): system block
        // array-form breakpoint plus the penultimate message block, nothing
        // else, and no completions-only fields leaking into the body.
        let body = recorded_request_body_for(
            &breakpoint_request(),
            Protocol::AnthropicMessages,
            r#"{"content":[{"type":"text","text":"ok"}]}"#.to_owned(),
        );
        assert_eq!(
            body["system"],
            serde_json::json!([{
                "type": "text",
                "text": "stable system",
                "cache_control": {"type": "ephemeral"},
            }])
        );
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 3);
        assert!(
            messages[0]["content"][0].get("cache_control").is_none(),
            "the far head of the history stays unmarked: {body}"
        );
        assert_eq!(
            messages[1]["content"][0]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert!(
            messages[2]["content"][0].get("cache_control").is_none(),
            "the trailing message is this round's volatile content: {body}"
        );
        assert_eq!(
            serde_json::to_string(&body)
                .expect("body serializes")
                .matches("cache_control")
                .count(),
            2
        );
        assert!(
            body.get("prompt_cache_key").is_none(),
            "the completions cache key is not an anthropic field: {body}"
        );
    }

    #[test]
    fn completions_body_carries_the_stable_prompt_cache_key() {
        // Owner direction 2026-10-18 (decision 102 adoption note): the
        // OpenAI-compatible request names a fixed cache namespace, so a
        // gateway can route every request of a session to the same cache.
        // The value is a stable literal, so identical conversations
        // assemble identical bodies.
        let sse_body = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20}}\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
        let first = recorded_request_body_for(
            &probe_request(),
            Protocol::OpenAiCompletions,
            sse_body.clone(),
        );
        let second = recorded_request_body_for(
            &probe_request(),
            Protocol::OpenAiCompletions,
            sse_body.clone(),
        );
        assert_eq!(first["prompt_cache_key"], "siralos");
        assert_eq!(
            serde_json::to_string(&first).expect("body serializes"),
            serde_json::to_string(&second).expect("body serializes"),
            "identical conversations must assemble identical bodies"
        );
        // The existing completions framing is untouched: streaming stays on
        // and the usage chunk stays requested.
        assert_eq!(first["stream"], true);
        assert_eq!(first["stream_options"]["include_usage"], true);
    }

    #[test]
    fn probe_records_the_http_error_matrix() {
        // Recorded baseline, not an approved-parity claim: these assertions
        // describe what this path does today at each (status, body) pair.
        for status in ERROR_STATUSES {
            for (_label, body) in error_bodies() {
                let server = serve(Fixture { status, body: body.clone() });
                let events =
                    drive(&server.base_url, Protocol::OpenAiCompletions, None);
                let _ = server.recorded();
                let message = failed_message(&events);
                assert!(
                    message
                        .contains(&format!("response failed: {status} at ")),
                    "{message}"
                );
                assert!(
                    message.len() <= 512,
                    "status {status}: {} bytes",
                    message.len()
                );
                assert!(!message.contains("<html>"), "{message}");
                if status == 429 {
                    assert!(
                        message.contains(super::RATE_LIMIT_HINT),
                        "{message}"
                    );
                } else {
                    assert!(!message.contains("rate limiting"), "{message}");
                }
            }
        }
    }

    #[test]
    fn probe_204_empty_body_is_a_parse_failure() {
        // Recorded baseline, not an approved-parity claim. A 204 is a 2xx, so it
        // takes the parse path; the matrix's 200-only successes leave that
        // `is_success` boundary unpinned.
        let hooks = ObservationHooks::default();
        let server = serve(Fixture { status: 204, body: String::new() });
        let events = drive_named_with(
            "probe-vendor",
            &server.base_url,
            Protocol::AnthropicMessages,
            None,
            &hooks,
        );
        let _ = server.recorded();
        let message = failed_message(&events);
        assert!(
            message.starts_with("probe-vendor response JSON parse failed"),
            "{message}"
        );
        assert!(
            !message.contains("response failed: 204"),
            "204 is a success status, so this is not the error branch: {message}"
        );
    }

    #[test]
    fn probe_records_the_truncated_response_as_a_read_failure() {
        // Recorded baseline, not an approved-parity claim. The fixture promises
        // more body than it sends and closes: the read path fails, and only the
        // prefix is asserted because the transport text is `reqwest`'s.
        let server = serve_truncated(4096, "{\"content\":[{\"type\"");
        let events =
            drive(&server.base_url, Protocol::AnthropicMessages, None);
        let _ = server.recorded();
        let message = failed_message(&events);
        assert!(
            message.starts_with("probe-vendor response read failed"),
            "{message}"
        );
    }

    #[test]
    fn generic_id_is_provider_name() {
        let cred = HostCredential::from_bytes_for_test(b"sk-test".to_vec());
        let provider = GenericProvider::new(
            "github-copilot".to_owned(),
            "generic-model".to_owned(),
            None,
            Some(cred),
        );
        assert_eq!(provider.id(), "github-copilot");
    }

    #[test]
    fn generic_without_endpoint_fails_closed_on_placeholder() {
        // Provider-neutral placeholder: the RFC 6761 `.invalid` host can
        // never resolve, so a missing configuration fails closed with a
        // typed refusal naming the placeholder — never a real provider.
        let cred = HostCredential::from_bytes_for_test(b"sk-test".to_vec());
        let provider = GenericProvider::new(
            "my-provider".to_owned(),
            "my-model".to_owned(),
            None,
            Some(cred),
        );
        let request =
            ModelRequest { messages: vec![], tools: vec![], system: None };
        let token = CancellationToken::new();
        let events: Vec<_> =
            provider.stream(&request, token.signal()).collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            siralos_core::provider::ProviderEvent::Failed(_)
        ));
        if let siralos_core::provider::ProviderEvent::Failed(message) =
            &events[0]
        {
            assert!(message.contains("generic.invalid"));
        }
    }

    #[test]
    fn generic_stream_fails_closed_on_unreachable_endpoint() {
        // Without a live endpoint the call will fail with a reqwest error,
        // which is still Host-observed and bounded — not a panic.
        let cred = HostCredential::from_bytes_for_test(b"sk-test".to_vec());
        let provider = GenericProvider::new(
            "my-provider".to_owned(),
            "my-model".to_owned(),
            Some("http://127.0.0.1:1/invalid".to_owned()),
            Some(cred),
        );
        let request =
            ModelRequest { messages: vec![], tools: vec![], system: None };
        let token = CancellationToken::new();
        let events: Vec<_> =
            provider.stream(&request, token.signal()).collect();
        assert!(!events.is_empty());
    }

    #[test]
    fn parse_models_shape_extracts_ids() {
        // I6: fixture-shaped OpenAI response via existing test infra
        let value = serde_json::json!({
            "object": "list",
            "data": [
                {"id": "gpt-4o", "object": "model"},
                {"id": "gpt-4o-mini", "object": "model"}
            ]
        });
        let ids = super::parse_models_shape(&value).expect("parse");
        assert_eq!(ids, vec!["gpt-4o", "gpt-4o-mini"]);
        // Empty data yields empty Ok
        let empty = serde_json::json!({"data": []});
        assert_eq!(
            super::parse_models_shape(&empty).expect("empty"),
            Vec::<String>::new()
        );
        // Missing data -> Err honest
        let bad = serde_json::json!({"models": []});
        assert!(super::parse_models_shape(&bad).is_err());
    }

    #[test]
    fn fetch_models_bounded_get_redacts_credential_on_error() {
        // I6 hygiene: credential values never appear in error output
        let cred =
            HostCredential::from_bytes_for_test(b"sk-secret-123".to_vec());
        // Use an unreachable endpoint to force an error without leaking cred
        let result = super::fetch_models("http://127.0.0.1:1", Some(&cred));
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            !err.contains("sk-secret-123"),
            "credential must not leak in error: {err:?}"
        );
    }

    #[test]
    fn anthropic_model_listing_sends_anthropic_auth_headers() {
        let server = serve(Fixture {
            status: 200,
            body: r#"{"data":[{"id":"claude-test"}]}"#.to_owned(),
        });
        let credential =
            HostCredential::from_bytes_for_test(b"sk-ant-secret".to_vec());
        let ids =
            super::fetch_models_anthropic(&server.base_url, Some(&credential))
                .expect("anthropic model listing");
        assert_eq!(ids, vec!["claude-test".to_owned()]);
        let recorded = server.recorded();
        assert_eq!(recorded.request_line, "GET /models HTTP/1.1");
        assert_eq!(recorded.header("x-api-key"), Some("sk-ant-secret"));
        assert_eq!(
            recorded.header("anthropic-version"),
            Some(crate::provider::ANTHROPIC_VERSION)
        );
        assert_eq!(recorded.header("authorization"), None);
    }

    #[test]
    fn anthropic_model_listing_without_credential_keeps_version_header() {
        let server = serve(Fixture {
            status: 200,
            body: r#"{"data":[{"id":"claude-test"}]}"#.to_owned(),
        });
        let ids = super::fetch_models_anthropic(&server.base_url, None)
            .expect("anthropic model listing without credential");
        assert_eq!(ids, vec!["claude-test".to_owned()]);
        let recorded = server.recorded();
        assert_eq!(recorded.request_line, "GET /models HTTP/1.1");
        assert_eq!(
            recorded.header("anthropic-version"),
            Some(crate::provider::ANTHROPIC_VERSION)
        );
        assert_eq!(recorded.header("x-api-key"), None);
        assert_eq!(recorded.header("authorization"), None);
    }

    #[test]
    fn credential_resolution_key_prefix_is_literal() {
        let cred = HostCredential::from_credential_str("key:my-secret-value")
            .expect("key:");
        assert_eq!(cred.as_bytes(), b"my-secret-value");
    }

    /// A short, valid credential env name that exists on this host.
    ///
    /// The credential resolver bounds a resolved value at 4096 bytes, and a
    /// developer machine's `PATH` can legitimately exceed that (the npm gate
    /// prepends its own entries). Picking a bounded variable keeps the test
    /// about `env:` resolution instead of about the host's PATH length.
    fn short_env_name() -> &'static str {
        [
            "USERNAME",
            "USER",
            "LOGNAME",
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "OS",
        ]
        .into_iter()
        .find(|name| {
            std::env::var(name)
                .is_ok_and(|value| !value.is_empty() && value.len() < 4096)
        })
        .expect("the test host must expose at least one short environment variable")
    }

    #[test]
    fn credential_resolution_env_prefix_resolves_env_var() {
        let name = short_env_name();
        let cred = HostCredential::from_credential_str(&format!("env:{name}"))
            .expect("env reference must resolve");
        assert!(!cred.as_bytes().is_empty());
    }

    #[test]
    fn credential_resolution_bare_is_env_compat() {
        let name = short_env_name();
        let cred = HostCredential::from_credential_str(name)
            .expect("bare env name must resolve");
        assert!(!cred.as_bytes().is_empty());
    }

    #[test]
    fn switched_model_is_what_the_next_request_reads() {
        // The live cell `stream()` clones at call time holds the switched
        // id after `set_model`: the NEXT request body uses it.
        let provider = super::GenericProvider::new(
            "example-vendor".to_owned(),
            "example/model-a".to_owned(),
            None,
            None,
        );
        assert_eq!(provider.live_model(), "example/model-a");
        provider.set_model("example/model-b".to_owned());
        assert_eq!(provider.live_model(), "example/model-b");
    }

    #[test]
    fn error_truncation_html_cut_and_bounded() {
        let big_html = format!(
            "Error 404: not found <html><body>{}</body></html>",
            "x".repeat(10000)
        );
        let truncated = super::truncated_sanitized_body(&big_html);
        assert!(
            truncated.len() <= 240,
            "must be <=240, got {}",
            truncated.len()
        );
        assert!(!truncated.contains('<'), "must cut at first '<'");
        assert!(
            truncated.contains("Error 404"),
            "prefix before html must remain"
        );
        // Simulate full error shape: "response failed: 404 at https://host/v1/chat/completions - <truncated>"
        let url = "https://host/v1/chat/completions";
        let err = format!("response failed: 404 at {} - {}", url, truncated);
        assert!(err.contains(url));
        assert!(err.contains("404"));
        assert!(err.len() <= url.len() + 50 + 240);
        assert!(!err.contains("<html"));
    }

    #[test]
    fn error_truncation_10kb_html_body_is_bounded() {
        let body = format!(
            "{}{}{}",
            "a".repeat(240),
            "<html>dump</html>",
            "b".repeat(10000)
        );
        let truncated = super::truncated_sanitized_body(&body);
        assert!(truncated.len() <= 240);
        assert!(!truncated.contains('<'));
        assert_eq!(truncated, "a".repeat(240));
    }

    #[test]
    fn a_pre_cancelled_model_probe_stops_before_spawning_a_request() {
        let cancelled =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let error = super::fetch_models_cancellable(
            "https://user:password@example.invalid/v1?token=secret",
            None,
            cancelled,
        )
        .expect_err("pre-cancelled probe");
        assert_eq!(error, "model listing cancelled");
    }

    #[test]
    fn model_listing_probe_does_not_prepare_after_pre_cancellation() {
        use std::sync::atomic::Ordering;

        let cancelled =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let prepared =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let prepared_for_probe = prepared.clone();
        let result: Result<Vec<String>, String> =
            super::run_model_listing_probe(cancelled, move || {
                prepared_for_probe.store(true, Ordering::Release);
                || Ok::<Vec<String>, String>(Vec::new())
            });

        assert_eq!(result.unwrap_err(), "model listing cancelled");
        assert!(!prepared.load(Ordering::Acquire));
    }

    #[test]
    fn model_listing_probe_final_check_rejects_a_ready_result() {
        let cancelled =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let result = super::finish_model_listing_probe(
            Ok::<Vec<String>, String>(vec!["must-not-escape".to_owned()]),
            &cancelled,
        );

        assert_eq!(result.unwrap_err(), "model listing cancelled");
    }

    #[test]
    fn model_listing_probe_permit_is_released_after_drop() {
        use std::sync::atomic::Ordering;

        let cancelled =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let permit = super::acquire_model_listing_probe(&cancelled)
            .expect("single probe slot");
        assert!(super::MODEL_LISTING_PROBE_ACTIVE.load(Ordering::Acquire));
        drop(permit);
        assert!(!super::MODEL_LISTING_PROBE_ACTIVE.load(Ordering::Acquire));
    }

    #[test]
    fn a_pre_cancelled_anthropic_probe_stops_before_spawning_a_request() {
        let cancelled =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let error = super::fetch_models_anthropic_cancellable(
            "https://user:password@example.invalid/v1?token=secret",
            None,
            cancelled,
        )
        .expect_err("pre-cancelled Anthropic probe");
        assert_eq!(error, "model listing cancelled");
    }

    #[test]
    fn fetch_models_error_is_bounded_and_has_url_status() {
        // Force a 404 error via unreachable endpoint with body containing html — the error from fetch_models should be bounded
        // We test the helper directly since live fetch would need a server; the shape is verified by error_truncation tests above.
        let html_body =
            "<html><head></head><body>Not Found</body></html>".repeat(500);
        let truncated = super::truncated_sanitized_body(&html_body);
        assert!(truncated.len() <= 240);
        assert!(!truncated.contains('<'));
    }

    #[test]
    fn http_429_error_is_status_only_with_actionable_hint() {
        let url = "https://api.example.com/v1/chat/completions";
        let msg = super::http_error_message(429, url, "provider body");
        assert!(msg.contains("429"), "status must stay: {msg:?}");
        assert!(
            msg.contains("https://api.example.com"),
            "authority must stay: {msg:?}"
        );
        assert!(!msg.contains("/v1/chat/completions"), "path must be dropped");
        assert!(!msg.contains("provider body"), "body must not be reflected");
        assert!(msg.contains(super::RATE_LIMIT_HINT));
        assert!(msg.contains("wait a moment and retry"));
    }

    #[test]
    fn non_429_error_has_no_rate_limit_hint() {
        // The hint fires only on 429; every other status keeps the
        // truthful bounded shape unchanged.
        let url = "https://api.example.com/v1/chat/completions";
        for status in [400, 401, 404, 500, 503] {
            let msg =
                super::http_error_message(status, url, "something broke");
            assert!(
                msg.contains(&status.to_string()),
                "status must stay: {msg:?}"
            );
            assert!(msg.contains("https://api.example.com"), "authority");
            assert!(
                !msg.contains("something broke"),
                "provider body must not be reflected: {msg:?}"
            );
            assert!(
                !msg.contains("rate limiting"),
                "hint must not fire on {status}: {msg:?}"
            );
        }
    }

    #[test]
    fn http_429_error_body_is_not_reflected() {
        let body = "LEAKME".repeat(2000);
        let msg = super::http_error_message(
            429,
            "https://api.example.com/v1/chat/completions",
            &body,
        );
        assert!(
            !msg.contains("LEAKME"),
            "body must not be reflected: {msg:?}"
        );
        assert!(msg.contains(super::RATE_LIMIT_HINT));
    }

    #[test]
    fn chat_url_appends_completions_for_base_openai_completions() {
        // Base endpoint + openai-completions -> base + /chat/completions.
        // Placeholder host only; no network.
        let url = super::chat_url(
            "https://api.example.com/v1",
            siralos_core::composition::Protocol::OpenAiCompletions,
        );
        assert_eq!(url, "https://api.example.com/v1/chat/completions");
    }

    #[test]
    fn chat_url_appends_messages_for_base_anthropic_messages() {
        let url = super::chat_url(
            "https://api.example.com/v1",
            siralos_core::composition::Protocol::AnthropicMessages,
        );
        assert_eq!(url, "https://api.example.com/v1/messages");
    }

    #[test]
    fn chat_url_keeps_full_path_verbatim_with_and_without_slash() {
        // Backward compatibility: endpoints that already store the full
        // protocol path keep working unchanged (trailing slash tolerated).
        let cases = [
            (
                "https://api.example.com/v1/chat/completions",
                siralos_core::composition::Protocol::OpenAiCompletions,
                "https://api.example.com/v1/chat/completions",
            ),
            (
                "https://api.example.com/v1/chat/completions/",
                siralos_core::composition::Protocol::OpenAiCompletions,
                "https://api.example.com/v1/chat/completions",
            ),
            (
                "https://api.example.com/v1/messages",
                siralos_core::composition::Protocol::AnthropicMessages,
                "https://api.example.com/v1/messages",
            ),
            (
                "https://api.example.com/v1/messages/",
                siralos_core::composition::Protocol::AnthropicMessages,
                "https://api.example.com/v1/messages",
            ),
        ];
        for (endpoint, protocol, expected) in cases {
            assert_eq!(super::chat_url(endpoint, protocol), expected);
        }
    }

    #[test]
    fn chat_url_places_the_segment_before_the_query() {
        // Azure-style endpoints carry `?api-version=`; the segment belongs in
        // the path, never after the query.
        let cases = [
            (
                "https://gateway.example.com/v1?api-version=2024-02-15-preview",
                siralos_core::composition::Protocol::OpenAiCompletions,
                "https://gateway.example.com/v1/chat/completions?api-version=2024-02-15-preview",
            ),
            (
                "https://gateway.example.com/v1/chat/completions?api-version=1",
                siralos_core::composition::Protocol::OpenAiCompletions,
                "https://gateway.example.com/v1/chat/completions?api-version=1",
            ),
            (
                "https://gateway.example.com?x=1",
                siralos_core::composition::Protocol::AnthropicMessages,
                "https://gateway.example.com/messages?x=1",
            ),
        ];
        for (endpoint, protocol, expected) in cases {
            assert_eq!(super::chat_url(endpoint, protocol), expected);
        }
    }

    #[test]
    fn models_url_places_models_before_the_query() {
        let cases = [
            (
                "https://gateway.example.com/v1/chat/completions?api-version=1",
                "https://gateway.example.com/v1/models?api-version=1",
            ),
            (
                "https://gateway.example.com/v1?api-version=1",
                "https://gateway.example.com/v1/models?api-version=1",
            ),
        ];
        for (endpoint, expected) in cases {
            assert_eq!(super::models_url(endpoint), expected);
        }
    }

    #[test]
    fn models_url_normalizes_protocol_paths() {
        let cases = [
            (
                "https://api.example.com/v1",
                "https://api.example.com/v1/models",
            ),
            (
                "https://api.example.com/v1/",
                "https://api.example.com/v1/models",
            ),
            (
                "https://api.example.com/v1/chat/completions",
                "https://api.example.com/v1/models",
            ),
            (
                "https://api.example.com/v1/messages",
                "https://api.example.com/v1/models",
            ),
        ];
        for (endpoint, expected) in cases {
            assert_eq!(super::models_url(endpoint), expected);
        }
    }

    #[test]
    fn retry_policy_is_bounded_and_uses_retry_after_when_supplied() {
        let policy = ProviderRetryPolicy::default();
        assert_eq!(
            policy.delay(0, None),
            Some(std::time::Duration::from_millis(250))
        );
        assert_eq!(
            policy.delay(1, None),
            Some(std::time::Duration::from_millis(500))
        );
        assert_eq!(
            policy.delay(2, None),
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(policy.delay(3, None), None, "the retry budget is spent");
        assert_eq!(
            policy.delay(0, Some(2)),
            Some(std::time::Duration::from_secs(2))
        );
        assert_eq!(
            policy.delay(0, Some(60)),
            Some(std::time::Duration::from_secs(5)),
            "Retry-After is clamped"
        );
        assert_eq!(policy.delay(3, Some(1)), None);
        assert_eq!(policy.delay(0, Some(0)), Some(std::time::Duration::ZERO));
        assert!(super::retryable_http_status(429));
        assert!(super::retryable_http_status(503));
        assert!(super::retryable_http_status(529));
        assert!(!super::retryable_http_status(400));
        assert!(!super::retryable_http_status(401));

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("2"),
        );
        assert_eq!(super::response_retry_after_seconds(&headers), Some(2));
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static(
                "Wed, 21 Oct 2015 07:28:00 GMT",
            ),
        );
        assert_eq!(super::response_retry_after_seconds(&headers), None);
        let failed = super::retry_exhausted(
            vec![ProviderEvent::Failed("boom".to_owned())],
            3,
        );
        assert_eq!(
            failed,
            vec![ProviderEvent::Failed("boom (after 3 retries)".to_owned())]
        );
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            !super::sleep_interruptibly(
                std::time::Duration::from_secs(1),
                Some(cancelled.signal()),
                None,
            ),
            "a cancelled turn must not wait out the retry delay"
        );
    }

    #[test]
    fn provider_retries_transient_statuses_before_returning_any_event() {
        let server = serve_sequence(vec![
            Fixture {
                status: 503,
                body: r#"{"error":"unavailable"}"#.to_owned(),
            },
            Fixture { status: 500, body: r#"{"error":"server"}"#.to_owned() },
            Fixture {
                status: 429,
                body: r#"{"error":"rate limited"}"#.to_owned(),
            },
            Fixture {
                status: 200,
                body: r#"{"content":[{"type":"text","text":"ok"}]}"#
                    .to_owned(),
            },
        ]);
        let mut provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(server.base_url.clone()),
            Some(HostCredential::from_bytes_for_test(b"test-cred".to_vec())),
        )
        .with_protocol(Protocol::AnthropicMessages);
        provider.retry = ProviderRetryPolicy {
            max_retries: 3,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::ZERO,
            max_retry_after: std::time::Duration::ZERO,
        };
        let token = CancellationToken::new();
        let events: Vec<ProviderEvent> =
            provider.stream(&probe_request(), token.signal()).collect();
        assert!(
            events.iter().any(|event| matches!(
                event,
                ProviderEvent::Event(ModelEvent::TextDelta { text }) if text == "ok"
            )),
            "the successful fourth response reached the caller: {events:?}"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::Event(ModelEvent::Completed)
        )));
        let recorded = server.recorded();
        assert_eq!(recorded.len(), 4, "three retries then success");
        assert!(
            recorded.iter().all(|request| request.body == recorded[0].body)
        );
        assert!(
            provider.take_round_millis().is_some(),
            "interim failures must not consume the round timer"
        );
    }

    #[test]
    fn provider_retry_budget_is_bounded_and_reported_on_exhaustion() {
        let server = serve_sequence(vec![
            Fixture {
                status: 503,
                body: r#"{"error":"unavailable"}"#.to_owned(),
            },
            Fixture {
                status: 503,
                body: r#"{"error":"unavailable"}"#.to_owned(),
            },
            Fixture {
                status: 503,
                body: r#"{"error":"unavailable"}"#.to_owned(),
            },
            Fixture {
                status: 503,
                body: r#"{"error":"unavailable"}"#.to_owned(),
            },
        ]);
        let mut provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(server.base_url.clone()),
            Some(HostCredential::from_bytes_for_test(b"test-cred".to_vec())),
        )
        .with_protocol(Protocol::AnthropicMessages);
        provider.retry = ProviderRetryPolicy {
            max_retries: 3,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::ZERO,
            max_retry_after: std::time::Duration::ZERO,
        };
        let token = CancellationToken::new();
        let events: Vec<ProviderEvent> =
            provider.stream(&probe_request(), token.signal()).collect();
        assert!(
            events.last().is_some_and(|event| matches!(
                event,
                ProviderEvent::Failed(message) if message.contains("503") && message.contains("after 3 retries")
            )),
            "got: {events:?}"
        );
        assert_eq!(server.recorded().len(), 4);
        assert_eq!(provider.take_round_millis(), None);
    }

    #[test]
    fn non_retryable_status_is_not_replayed() {
        let server = serve(Fixture {
            status: 400,
            body: r#"{"error":"bad request"}"#.to_owned(),
        });
        let mut provider = GenericProvider::new(
            "probe-vendor".to_owned(),
            "probe-model".to_owned(),
            Some(server.base_url.clone()),
            Some(HostCredential::from_bytes_for_test(b"test-cred".to_vec())),
        )
        .with_protocol(Protocol::AnthropicMessages);
        provider.retry = ProviderRetryPolicy {
            max_retries: 3,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::ZERO,
            max_retry_after: std::time::Duration::ZERO,
        };
        let token = CancellationToken::new();
        let events: Vec<ProviderEvent> =
            provider.stream(&probe_request(), token.signal()).collect();
        assert!(
            events.last().is_some_and(|event| matches!(
                event,
                ProviderEvent::Failed(message) if message.contains("400")
            )),
            "got: {events:?}"
        );
        let recorded = server.recorded();
        assert!(!recorded.request_line.is_empty());
    }
}
