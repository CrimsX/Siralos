//! SDK for trusted out-of-process Siralos plugin modules.
//!
//! The host speaks newline-delimited JSON-RPC 2.0 over a module process's
//! standard input and output: one UTF-8 JSON object per line. Standard output
//! is protocol-only; diagnostics belong on standard error (the host discards
//! it). Supported methods are:
//!
//! - `initialize` with `{"protocol":1}` -> `{"protocol":1}`
//! - `tools/list` -> `{"tools":[{"name","description","inputSchema"}]}`
//! - `tools/call` with `{"name","input"}` -> `{"output","summary"}`
//! - `guidance/list` -> `{"segments":[{"id","title","content"}]}`
//! - `context/list` -> `{"segments":[{"id","title","content","stability"}]}`
//! - `hooks/list` -> `{"hooks":[{"id"}]}`
//! - `hooks/pre_tool_use` with `{"hook","tool","input"}` -> `{"decision"}`
//! - `services/list` -> `{"services":[{"id","description"}]}`
//! - `services/start` with `{"id"}` -> `{}`
//! - `providers/list` -> `{"providers":[{"id","description","models"}]}`
//! - `providers/complete` with a provider request -> `{"text","toolCalls"}`
//! - `ui/list` -> `{"notices":[{"id","text"}]}`
//! - `apps/list` -> `{"apps":[{"id","description"}]}`
//! - `thing_kinds/list` -> `{"thing_kinds":[{"id","description"}]}`
//!
//! A plugin implements [`Plugin`] and hands it to [`run_plugin`]. The host
//! launches the module executable, owns approval and permissions, and never
//! passes provider credentials in the child environment.

use std::fmt;
use std::io::{self, BufRead, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Maximum JSON bytes accepted on one protocol line, excluding the newline.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Maximum tools one plugin may publish.
pub const MAX_TOOLS: usize = 32;
/// Maximum bytes in one plugin tool name.
pub const MAX_TOOL_NAME_BYTES: usize = 64;
/// Maximum bytes in one plugin tool description.
pub const MAX_TOOL_DESCRIPTION_BYTES: usize = 4096;
/// Maximum bytes in a plugin tool summary.
pub const MAX_TOOL_SUMMARY_BYTES: usize = 4096;
/// Maximum bytes in a plugin error message forwarded by the host.
pub const MAX_TOOL_ERROR_BYTES: usize = 2048;
/// Maximum stable guidance segments one plugin may publish.
pub const MAX_GUIDANCE_SEGMENTS: usize = 16;
/// Maximum bytes in one guidance segment id.
pub const MAX_GUIDANCE_ID_BYTES: usize = 64;
/// Maximum bytes in one guidance segment title.
pub const MAX_GUIDANCE_TITLE_BYTES: usize = 128;
/// Maximum bytes in one guidance segment body.
pub const MAX_GUIDANCE_CONTENT_BYTES: usize = 16 * 1024;
/// Maximum aggregate guidance body bytes one plugin may publish.
pub const MAX_GUIDANCE_TOTAL_BYTES: usize = 64 * 1024;
/// Maximum context segments one plugin may publish.
pub const MAX_CONTEXT_SEGMENTS: usize = 16;
/// Maximum bytes in one context segment id.
pub const MAX_CONTEXT_ID_BYTES: usize = 64;
/// Maximum bytes in one context segment title.
pub const MAX_CONTEXT_TITLE_BYTES: usize = 128;
/// Maximum bytes in one context segment body.
pub const MAX_CONTEXT_CONTENT_BYTES: usize = 16 * 1024;
/// Maximum aggregate context body bytes one plugin may publish.
pub const MAX_CONTEXT_TOTAL_BYTES: usize = 64 * 1024;
/// Maximum PreToolUse hooks one plugin may publish.
pub const MAX_HOOKS: usize = 8;
/// Maximum bytes in one plugin hook id.
pub const MAX_HOOK_ID_BYTES: usize = 64;
/// Maximum bytes in one hook tool name.
pub const MAX_HOOK_TOOL_NAME_BYTES: usize = 256;
/// Maximum services one plugin may advertise.
pub const MAX_SERVICES: usize = 8;
/// Maximum bytes in one service id.
pub const MAX_SERVICE_ID_BYTES: usize = 64;
/// Maximum bytes in one service description.
pub const MAX_SERVICE_DESCRIPTION_BYTES: usize = 256;
/// Maximum model providers one plugin may publish.
pub const MAX_PROVIDERS: usize = 4;
/// Maximum bytes in one provider id.
pub const MAX_PROVIDER_ID_BYTES: usize = 64;
/// Maximum bytes in one provider description.
pub const MAX_PROVIDER_DESCRIPTION_BYTES: usize = 256;
/// Maximum models one provider may advertise.
pub const MAX_PROVIDER_MODELS: usize = 32;
/// Maximum bytes in one model id.
pub const MAX_MODEL_ID_BYTES: usize = 256;
/// Maximum bytes in a provider assistant text reply.
pub const MAX_PROVIDER_TEXT_BYTES: usize = 512 * 1024;
/// Maximum tool calls in one provider reply.
pub const MAX_PROVIDER_TOOL_CALLS: usize = 64;
/// Maximum read-only UI notices one plugin may publish.
pub const MAX_UI_NOTICES: usize = 4;
/// Maximum bytes in one UI notice id.
pub const MAX_UI_ID_BYTES: usize = 64;
/// Maximum bytes in one UI notice text.
pub const MAX_UI_TEXT_BYTES: usize = 256;
/// Maximum apps one plugin may publish.
pub const MAX_APPS: usize = 4;
/// Maximum bytes in one app id.
pub const MAX_APP_ID_BYTES: usize = 64;
/// Maximum bytes in one app description.
pub const MAX_APP_DESCRIPTION_BYTES: usize = 256;
/// Maximum thing kinds one plugin may publish.
pub const MAX_THING_KINDS: usize = 8;
/// Maximum bytes in one thing-kind id.
pub const MAX_THING_KIND_ID_BYTES: usize = 64;
/// Maximum bytes in one thing-kind description.
pub const MAX_THING_KIND_DESCRIPTION_BYTES: usize = 256;

/// One tool advertised by a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    /// Tool name, unique within the plugin and using the lowercase identifier grammar.
    pub name: String,
    /// Human-readable tool description.
    pub description: String,
    /// JSON Schema for the tool input object.
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// One stable prompt-guidance segment contributed by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidanceSegment {
    /// Segment id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Single-line human-readable segment title.
    pub title: String,
    /// Bounded UTF-8 guidance body. Guidance carries no authority.
    pub content: String,
}

/// Stability class for one plugin context segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextStability {
    /// Task-specific context that changes less often than volatile state.
    Contextual,
    /// Frequently changing context.
    Volatile,
}

/// One contextual or volatile prompt segment contributed by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSegment {
    /// Segment id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Human-readable segment title.
    pub title: String,
    /// Bounded UTF-8 context body.
    pub content: String,
    /// Contextual or volatile stability class.
    pub stability: ContextStability,
}

/// One PreToolUse hook advertised by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    /// Hook id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
}

/// Closed PreToolUse hook decision returned by a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookDecision {
    /// Keep the session's normal permission and approval behavior.
    Allow,
    /// Force manual review even in Auto mode.
    Ask,
    /// Deny the call before execution.
    Deny,
}

/// One background service advertised by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSpec {
    /// Service id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Short single-line description of the service.
    pub description: String,
}

/// One model provider route advertised by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpec {
    /// Provider id, unique in the host and using the lowercase provider grammar.
    pub id: String,
    /// Short single-line description of the route.
    pub description: String,
    /// Supported model ids, at most 32.
    pub models: Vec<String>,
}

/// One provider-visible conversation message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderMessage {
    /// A user prompt.
    User {
        /// User text.
        content: String,
    },
    /// A committed assistant message.
    Assistant {
        /// Assistant text.
        content: String,
    },
    /// A recorded assistant tool call.
    ToolCall {
        /// Correlation id.
        #[serde(rename = "callId")]
        call_id: String,
        /// Requested tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Exact input value, or absent when the host recorded omitted input.
        input: Option<Value>,
    },
    /// A tool result paired with a call.
    ToolResult {
        /// Correlation id.
        #[serde(rename = "callId")]
        call_id: String,
        /// Executed tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Stable tool-status string.
        status: String,
        /// Tool message, empty for success.
        message: String,
        /// Structured output for success results.
        output: Option<Value>,
    },
}

/// One provider completion request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRequest {
    /// Provider id selected by the user.
    pub provider: String,
    /// Model id selected by the user, or the provider's default when absent.
    pub model: Option<String>,
    /// Optional host-selected system context.
    pub system: Option<String>,
    /// Provider-visible messages in order.
    pub messages: Vec<ProviderMessage>,
    /// Tools available for this turn.
    pub tools: Vec<ToolSpec>,
}

/// One tool call proposed by a provider reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderToolCall {
    /// Correlation id for the proposed call.
    #[serde(rename = "callId")]
    pub call_id: String,
    /// Requested tool name.
    #[serde(rename = "toolName")]
    pub tool_name: String,
    /// Input JSON value.
    pub input: Value,
}

/// One complete provider turn returned by a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderReply {
    /// Assistant text (may be empty).
    pub text: String,
    /// Proposed tool calls in order.
    #[serde(rename = "toolCalls")]
    pub tool_calls: Vec<ProviderToolCall>,
}

/// One read-only notice contributed by a plugin for interactive startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNotice {
    /// Notice id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Single-line display text. Notices never enter model context.
    pub text: String,
}

/// One app descriptor published by a plugin for host discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppSpec {
    /// App id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Short single-line description of the app.
    pub description: String,
}

/// One thing-kind descriptor published by a plugin for host discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThingKindSpec {
    /// Thing-kind id, unique within the plugin and using the lowercase identifier grammar.
    pub id: String,
    /// Short single-line description of the thing kind.
    pub description: String,
}

/// One successful tool result.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    /// Structured JSON output returned to the model.
    pub output: Value,
    /// Short human-readable summary.
    pub summary: String,
}

/// A plugin-side tool error returned as a JSON-RPC error response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    /// Diagnostic text. The host bounds and sanitizes it before display.
    pub message: String,
}

impl PluginError {
    /// Build a plugin error with any display message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PluginError {}

/// The server-side plugin contract implemented by module executables.
pub trait Plugin {
    /// Return this plugin's tool catalog. The host validates the catalog too.
    fn tools(&self) -> Vec<ToolSpec>;
    /// Invoke one tool. Unknown names must return an error.
    fn call_tool(
        &mut self,
        name: &str,
        input: &Value,
    ) -> Result<ToolResult, PluginError>;
    /// Return optional stable prompt-guidance segments.
    ///
    /// The default is no guidance, so tool-only plugins need not implement it.
    fn guidance(&self) -> Vec<GuidanceSegment> {
        Vec::new()
    }
    /// Return optional contextual/volatile prompt context segments.
    fn context(&self) -> Vec<ContextSegment> {
        Vec::new()
    }
    /// Return optional PreToolUse hooks advertised by this plugin.
    fn hooks(&self) -> Vec<HookSpec> {
        Vec::new()
    }
    /// Evaluate one advertised hook for a proposed tool call.
    ///
    /// Hooks may only restrict: they can ask for review or deny, never grant
    /// authority or rewrite the call. The default rejects unknown hooks.
    fn pre_tool_use(
        &mut self,
        _hook_id: &str,
        _tool_name: &str,
        _input: &Value,
    ) -> Result<HookDecision, PluginError> {
        Err(PluginError::new("unknown hook"))
    }
    /// Return optional background services advertised by this plugin.
    fn services(&self) -> Vec<ServiceSpec> {
        Vec::new()
    }
    /// Start one advertised service during module startup.
    ///
    /// Startup must return promptly; long-running work belongs on a
    /// plugin-owned thread. The host terminates the module process to stop all
    /// services. The default rejects unknown service ids.
    fn start_service(&mut self, _service_id: &str) -> Result<(), PluginError> {
        Err(PluginError::new("unknown service"))
    }
    /// Return optional model provider routes advertised by this plugin.
    fn providers(&self) -> Vec<ProviderSpec> {
        Vec::new()
    }
    /// Complete one provider turn for a future plugin-host round.
    ///
    /// The default rejects unknown providers. This method is the server-side
    /// contract for the provider phase; host route selection is added
    /// separately.
    fn complete(
        &mut self,
        _request: &ProviderRequest,
    ) -> Result<ProviderReply, PluginError> {
        Err(PluginError::new("unknown provider"))
    }
    /// Return optional read-only notices for interactive startup display.
    ///
    /// The default is no notices. Notices never enter model context and carry
    /// no authority.
    fn ui(&self) -> Vec<UiNotice> {
        Vec::new()
    }
    /// Return optional app descriptors advertised by this plugin.
    ///
    /// The default is no apps. Descriptors are discovery metadata and grant
    /// no execution, command, or UI authority.
    fn apps(&self) -> Vec<AppSpec> {
        Vec::new()
    }
    /// Return optional thing-kind descriptors advertised by this plugin.
    ///
    /// The default is no thing kinds. Descriptors are discovery metadata and
    /// grant no authority.
    fn thing_kinds(&self) -> Vec<ThingKindSpec> {
        Vec::new()
    }
}

/// Why the serve loop stopped.
#[derive(Debug)]
pub enum ServeError {
    /// Reading standard input or writing standard output failed.
    Io(io::Error),
}

impl fmt::Display for ServeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => {
                write!(formatter, "plugin protocol I/O failed: {error}")
            }
        }
    }
}

impl std::error::Error for ServeError {}

/// Whether a value uses the bounded lowercase identifier grammar.
#[must_use]
pub fn valid_identifier(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_TOOL_NAME_BYTES {
        return false;
    }
    let mut separator = false;
    for (index, byte) in value.bytes().enumerate() {
        let is_separator = matches!(byte, b'.' | b'_' | b'-');
        let ok =
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || is_separator;
        if !ok || (is_separator && (index == 0 || separator)) {
            return false;
        }
        separator = is_separator;
    }
    !separator
}

/// Whether a tool name uses the bounded lowercase identifier grammar.
#[must_use]
pub fn valid_tool_name(value: &str) -> bool {
    valid_identifier(value)
}

fn valid_catalog(tools: &[ToolSpec]) -> bool {
    if tools.len() > MAX_TOOLS {
        return false;
    }
    let mut names = std::collections::BTreeSet::new();
    tools.iter().all(|tool| {
        valid_tool_name(&tool.name)
            && tool.description.len() <= MAX_TOOL_DESCRIPTION_BYTES
            && tool.input_schema.is_object()
            && names.insert(tool.name.as_str())
    })
}

fn valid_guidance(segments: &[GuidanceSegment]) -> bool {
    if segments.len() > MAX_GUIDANCE_SEGMENTS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut total = 0usize;
    segments.iter().all(|segment| {
        let title_ok = !segment.title.trim().is_empty()
            && segment.title.len() <= MAX_GUIDANCE_TITLE_BYTES
            && !segment.title.chars().any(char::is_control);
        let content_ok = !segment.content.trim().is_empty()
            && segment.content.len() <= MAX_GUIDANCE_CONTENT_BYTES
            && !segment.content.contains('\0');
        total = total.saturating_add(segment.content.len());
        valid_identifier(&segment.id)
            && segment.id.len() <= MAX_GUIDANCE_ID_BYTES
            && title_ok
            && content_ok
            && total <= MAX_GUIDANCE_TOTAL_BYTES
            && ids.insert(segment.id.as_str())
    })
}

fn valid_context(segments: &[ContextSegment]) -> bool {
    if segments.len() > MAX_CONTEXT_SEGMENTS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut total = 0usize;
    segments.iter().all(|segment| {
        let title_ok = !segment.title.trim().is_empty()
            && segment.title.len() <= MAX_CONTEXT_TITLE_BYTES
            && !segment.title.chars().any(char::is_control);
        let content_ok = !segment.content.trim().is_empty()
            && segment.content.len() <= MAX_CONTEXT_CONTENT_BYTES
            && !segment.content.contains('\0');
        total = total.saturating_add(segment.content.len());
        valid_identifier(&segment.id)
            && segment.id.len() <= MAX_CONTEXT_ID_BYTES
            && title_ok
            && content_ok
            && total <= MAX_CONTEXT_TOTAL_BYTES
            && ids.insert(segment.id.as_str())
    })
}

fn valid_hooks(hooks: &[HookSpec]) -> bool {
    if hooks.len() > MAX_HOOKS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    hooks.iter().all(|hook| {
        valid_identifier(&hook.id)
            && hook.id.len() <= MAX_HOOK_ID_BYTES
            && ids.insert(hook.id.as_str())
    })
}

fn valid_services(services: &[ServiceSpec]) -> bool {
    if services.len() > MAX_SERVICES {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    services.iter().all(|service| {
        valid_identifier(&service.id)
            && service.id.len() <= MAX_SERVICE_ID_BYTES
            && !service.description.trim().is_empty()
            && service.description.len() <= MAX_SERVICE_DESCRIPTION_BYTES
            && !service.description.chars().any(char::is_control)
            && ids.insert(service.id.as_str())
    })
}

/// Whether a provider id uses the lowercase provider grammar.
#[must_use]
pub fn valid_provider_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PROVIDER_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'-' | b'_')
        })
}

/// Whether a model id is bounded and free of control characters.
#[must_use]
pub fn valid_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_MODEL_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'/' | b':' | b'@' | b'-')
        })
}

fn valid_providers(providers: &[ProviderSpec]) -> bool {
    if providers.len() > MAX_PROVIDERS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    providers.iter().all(|provider| {
        valid_provider_id(&provider.id)
            && !provider.description.trim().is_empty()
            && provider.description.len() <= MAX_PROVIDER_DESCRIPTION_BYTES
            && !provider.description.chars().any(char::is_control)
            && provider.models.len() <= MAX_PROVIDER_MODELS
            && provider.models.iter().all(|model| valid_model_id(model))
            && ids.insert(provider.id.as_str())
    })
}

fn valid_ui_notices(notices: &[UiNotice]) -> bool {
    if notices.len() > MAX_UI_NOTICES {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    notices.iter().all(|notice| {
        valid_identifier(&notice.id)
            && notice.id.len() <= MAX_UI_ID_BYTES
            && !notice.text.trim().is_empty()
            && notice.text.len() <= MAX_UI_TEXT_BYTES
            && !notice.text.chars().any(char::is_control)
            && ids.insert(notice.id.as_str())
    })
}

fn valid_apps(apps: &[AppSpec]) -> bool {
    if apps.len() > MAX_APPS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    apps.iter().all(|app| {
        valid_identifier(&app.id)
            && app.id.len() <= MAX_APP_ID_BYTES
            && !app.description.trim().is_empty()
            && app.description.len() <= MAX_APP_DESCRIPTION_BYTES
            && !app.description.chars().any(char::is_control)
            && ids.insert(app.id.as_str())
    })
}

fn valid_thing_kinds(kinds: &[ThingKindSpec]) -> bool {
    if kinds.len() > MAX_THING_KINDS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    kinds.iter().all(|kind| {
        valid_identifier(&kind.id)
            && kind.id.len() <= MAX_THING_KIND_ID_BYTES
            && !kind.description.trim().is_empty()
            && kind.description.len() <= MAX_THING_KIND_DESCRIPTION_BYTES
            && !kind.description.chars().any(char::is_control)
            && ids.insert(kind.id.as_str())
    })
}

fn valid_reply(reply: &ProviderReply) -> bool {
    reply.text.len() <= MAX_PROVIDER_TEXT_BYTES
        && reply.tool_calls.len() <= MAX_PROVIDER_TOOL_CALLS
        && reply.tool_calls.iter().all(|call| {
            !call.call_id.is_empty()
                && call.call_id.len() <= MAX_TOOL_NAME_BYTES
                && !call.call_id.chars().any(char::is_control)
                && valid_identifier(&call.tool_name)
        })
}

fn truncate_utf8(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Read one bounded line from a buffered stream.
///
/// Returns `Ok(None)` at EOF with no bytes, `Ok(Some(line))` with the trailing
/// `\n`/`\r\n` removed, or an `InvalidData` I/O error when more than `max`
/// content bytes arrive without a newline. Allocation is bounded by `max`.
///
/// # Errors
///
/// Returns the underlying I/O error, or `InvalidData` when the line exceeds
/// `max` bytes.
pub fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if line.len() > max {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "JSON-RPC line exceeds the bound",
                ));
            }
            return Ok((!line.is_empty()).then_some(line));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if line.len() + take > max + 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON-RPC line exceeds the bound",
            ));
        }
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn write_response<W: Write>(
    writer: &mut W,
    response: &Value,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(response).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "response encoding failed")
    })?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

fn handle_request<P: Plugin>(plugin: &mut P, text: &[u8]) -> Value {
    let Ok(request) = serde_json::from_slice::<Value>(text) else {
        return rpc_error(Value::Null, -32700, "invalid JSON request");
    };
    let Some(object) = request.as_object() else {
        return rpc_error(Value::Null, -32600, "invalid request");
    };
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(id, -32600, "invalid request");
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return rpc_error(id, -32600, "invalid request");
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            let protocol = params.get("protocol").and_then(Value::as_u64);
            if protocol == Some(u64::from(PROTOCOL_VERSION)) {
                rpc_result(id, json!({"protocol": PROTOCOL_VERSION}))
            } else {
                rpc_error(id, -32602, "unsupported protocol version")
            }
        }
        "tools/list" => {
            let tools = plugin.tools();
            if !valid_catalog(&tools) {
                return rpc_error(
                    id,
                    -32603,
                    "plugin tool catalog is invalid",
                );
            }
            rpc_result(id, json!({"tools": tools}))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str);
            let input = params.get("input");
            let (Some(name), Some(input)) = (name, input) else {
                return rpc_error(id, -32602, "invalid tool call parameters");
            };
            if !valid_tool_name(name) {
                return rpc_error(id, -32602, "invalid tool call parameters");
            }
            match plugin.call_tool(name, input) {
                Ok(result) => {
                    let summary =
                        truncate_utf8(&result.summary, MAX_TOOL_SUMMARY_BYTES);
                    rpc_result(
                        id,
                        json!({"output": result.output, "summary": summary}),
                    )
                }
                Err(error) => {
                    let message =
                        truncate_utf8(&error.message, MAX_TOOL_ERROR_BYTES);
                    rpc_error(id, -32000, message)
                }
            }
        }
        "guidance/list" => {
            let segments = plugin.guidance();
            if !valid_guidance(&segments) {
                return rpc_error(id, -32603, "plugin guidance is invalid");
            }
            rpc_result(id, json!({"segments": segments}))
        }
        "context/list" => {
            let segments = plugin.context();
            if !valid_context(&segments) {
                return rpc_error(id, -32603, "plugin context is invalid");
            }
            rpc_result(id, json!({"segments": segments}))
        }
        "hooks/list" => {
            let hooks = plugin.hooks();
            if !valid_hooks(&hooks) {
                return rpc_error(
                    id,
                    -32603,
                    "plugin hook catalog is invalid",
                );
            }
            rpc_result(id, json!({"hooks": hooks}))
        }
        "hooks/pre_tool_use" => {
            let hook = params.get("hook").and_then(Value::as_str);
            let tool = params.get("tool").and_then(Value::as_str);
            let input = params.get("input");
            let (Some(hook), Some(tool), Some(input)) = (hook, tool, input)
            else {
                return rpc_error(id, -32602, "invalid hook parameters");
            };
            if !valid_identifier(hook)
                || tool.is_empty()
                || tool.len() > MAX_HOOK_TOOL_NAME_BYTES
                || tool.chars().any(char::is_control)
            {
                return rpc_error(id, -32602, "invalid hook parameters");
            }
            match plugin.pre_tool_use(hook, tool, input) {
                Ok(decision) => rpc_result(id, json!({"decision": decision})),
                Err(error) => {
                    let message =
                        truncate_utf8(&error.message, MAX_TOOL_ERROR_BYTES);
                    rpc_error(id, -32000, message)
                }
            }
        }
        "services/list" => {
            let services = plugin.services();
            if !valid_services(&services) {
                return rpc_error(
                    id,
                    -32603,
                    "plugin service catalog is invalid",
                );
            }
            rpc_result(id, json!({"services": services}))
        }
        "services/start" => {
            let service = params.get("id").and_then(Value::as_str);
            let Some(service) = service else {
                return rpc_error(id, -32602, "invalid service parameters");
            };
            if !valid_identifier(service)
                || service.len() > MAX_SERVICE_ID_BYTES
            {
                return rpc_error(id, -32602, "invalid service parameters");
            }
            match plugin.start_service(service) {
                Ok(()) => rpc_result(id, json!({})),
                Err(error) => {
                    let message =
                        truncate_utf8(&error.message, MAX_TOOL_ERROR_BYTES);
                    rpc_error(id, -32000, message)
                }
            }
        }
        "providers/list" => {
            let providers = plugin.providers();
            if !valid_providers(&providers) {
                return rpc_error(
                    id,
                    -32603,
                    "plugin provider catalog is invalid",
                );
            }
            rpc_result(id, json!({"providers": providers}))
        }
        "providers/complete" => {
            let Ok(request) =
                serde_json::from_value::<ProviderRequest>(params)
            else {
                return rpc_error(id, -32602, "invalid provider request");
            };
            if !valid_provider_id(&request.provider)
                || request
                    .model
                    .as_deref()
                    .is_some_and(|model| !valid_model_id(model))
            {
                return rpc_error(id, -32602, "invalid provider request");
            }
            match plugin.complete(&request) {
                Ok(reply) => {
                    if !valid_reply(&reply) {
                        return rpc_error(
                            id,
                            -32603,
                            "plugin provider reply is invalid",
                        );
                    }
                    rpc_result(id, json!(reply))
                }
                Err(error) => {
                    let message =
                        truncate_utf8(&error.message, MAX_TOOL_ERROR_BYTES);
                    rpc_error(id, -32000, message)
                }
            }
        }
        "ui/list" => {
            let notices = plugin.ui();
            if !valid_ui_notices(&notices) {
                return rpc_error(id, -32603, "plugin UI catalog is invalid");
            }
            rpc_result(id, json!({"notices": notices}))
        }
        "apps/list" => {
            let apps = plugin.apps();
            if !valid_apps(&apps) {
                return rpc_error(id, -32603, "plugin app catalog is invalid");
            }
            rpc_result(id, json!({"apps": apps}))
        }
        "thing_kinds/list" => {
            let kinds = plugin.thing_kinds();
            if !valid_thing_kinds(&kinds) {
                return rpc_error(
                    id,
                    -32603,
                    "plugin thing-kind catalog is invalid",
                );
            }
            rpc_result(id, json!({"thing_kinds": kinds}))
        }
        _ => rpc_error(id, -32601, "method not found"),
    }
}

/// Serve one plugin over the given streams until input reaches EOF.
///
/// Each input line produces exactly one response line. Invalid UTF-8 or JSON
/// is reported as a JSON-RPC error with a null id; the loop continues.
///
/// # Errors
///
/// Returns [`ServeError::Io`] when the input line bound is exceeded or an I/O
/// operation fails. A response larger than [`MAX_LINE_BYTES`] stops the loop
/// with an I/O error rather than emitting a truncated protocol line.
pub fn serve<P: Plugin, R: BufRead, W: Write>(
    plugin: &mut P,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), ServeError> {
    loop {
        let line = match read_bounded_line(reader, MAX_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(()),
            Err(error) => return Err(ServeError::Io(error)),
        };
        let response = handle_request(plugin, &line);
        let encoded = serde_json::to_vec(&response).map_err(|_| {
            ServeError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "response encoding failed",
            ))
        })?;
        if encoded.len() > MAX_LINE_BYTES {
            return Err(ServeError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "plugin response exceeds the line bound",
            )));
        }
        write_response(writer, &response).map_err(ServeError::Io)?;
    }
}

/// Run a plugin on the process's standard input and output.
///
/// # Errors
///
/// Returns [`ServeError::Io`] when the protocol stream fails or a line exceeds
/// the bound.
pub fn run_plugin<P: Plugin>(plugin: &mut P) -> Result<(), ServeError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    serve(plugin, &mut reader, &mut writer)
}

/// Read all bytes from a reader with a hard cap. Returns `None` when the
/// stream exceeds `max` bytes.
///
/// # Errors
///
/// Returns the underlying I/O error.
pub fn read_bounded<R: Read>(
    reader: &mut R,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let mut limited = reader.take((max as u64).saturating_add(1));
    limited.read_to_end(&mut bytes)?;
    Ok((bytes.len() <= max).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Echo;
    impl Plugin for Echo {
        fn tools(&self) -> Vec<ToolSpec> {
            vec![ToolSpec {
                name: "echo".to_owned(),
                description: "echo an input".to_owned(),
                input_schema: json!({"type": "object"}),
            }]
        }
        fn call_tool(
            &mut self,
            name: &str,
            input: &Value,
        ) -> Result<ToolResult, PluginError> {
            if name == "echo" {
                Ok(ToolResult {
                    output: input.clone(),
                    summary: "echoed".to_owned(),
                })
            } else {
                Err(PluginError::new("unknown tool"))
            }
        }
    }

    fn serve_lines(input: &str) -> String {
        let mut plugin = Echo;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).expect("serve");
        String::from_utf8(writer).expect("utf8")
    }

    #[test]
    fn serves_initialize_list_and_call() {
        let output = serve_lines(concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocol\":1}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"input\":{\"a\":1}}}\n"
        ));
        let lines: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["result"]["protocol"], 1);
        assert_eq!(lines[1]["result"]["tools"][0]["name"], "echo");
        assert_eq!(lines[2]["result"]["output"]["a"], 1);
        assert_eq!(lines[2]["result"]["summary"], "echoed");
    }

    #[test]
    fn returns_typed_errors_without_echoing_input() {
        let output = serve_lines(concat!(
            "not-json\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"unknown\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"input\":null}}\n"
        ));
        let lines: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert!(!output.contains("not-json"));
        assert_eq!(lines[1]["error"]["code"], -32601);
        assert_eq!(lines[2]["id"], 3);
    }

    #[test]
    fn rejects_invalid_catalogs_and_oversized_lines() {
        struct Bad;
        impl Plugin for Bad {
            fn tools(&self) -> Vec<ToolSpec> {
                vec![ToolSpec {
                    name: "Bad Name".to_owned(),
                    description: String::new(),
                    input_schema: json!({}),
                }]
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
        }
        let mut plugin = Bad;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);
        let mut reader = Cursor::new(vec![b'x'; 8]);
        assert!(read_bounded_line(&mut reader, 4).is_err());
    }

    #[test]
    fn validates_tool_names() {
        for name in ["echo", "a.b", "a_b-c", "x1"] {
            assert!(valid_tool_name(name), "{name}");
        }
        for name in ["", "Echo", ".x", "x.", "a..b", "a b", "a/b"] {
            assert!(!valid_tool_name(name), "{name}");
        }
    }

    #[test]
    fn serves_optional_guidance_and_rejects_invalid_segments() {
        struct Guided;
        impl Plugin for Guided {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn guidance(&self) -> Vec<GuidanceSegment> {
                vec![GuidanceSegment {
                    id: "workflow".to_owned(),
                    title: "Workflow".to_owned(),
                    content: "Use the echo tool carefully.".to_owned(),
                }]
            }
        }
        let mut plugin = Guided;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"guidance/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["segments"][0]["id"], "workflow");
        assert_eq!(
            response["result"]["segments"][0]["content"],
            "Use the echo tool carefully."
        );

        struct BadGuidance;
        impl Plugin for BadGuidance {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn guidance(&self) -> Vec<GuidanceSegment> {
                vec![GuidanceSegment {
                    id: "bad".to_owned(),
                    title: "two\nlines".to_owned(),
                    content: "body".to_owned(),
                }]
            }
        }
        let mut plugin = BadGuidance;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"guidance/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"guidance/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        let mut plugin = Echo;
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["segments"], json!([]));
    }

    #[test]
    fn serves_optional_hooks_with_closed_decisions() {
        struct Hooked;
        impl Plugin for Hooked {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn hooks(&self) -> Vec<HookSpec> {
                vec![HookSpec { id: "guard".to_owned() }]
            }
            fn pre_tool_use(
                &mut self,
                hook_id: &str,
                tool_name: &str,
                _input: &Value,
            ) -> Result<HookDecision, PluginError> {
                if hook_id != "guard" {
                    return Err(PluginError::new("unknown hook"));
                }
                Ok(match tool_name {
                    "review" => HookDecision::Ask,
                    "danger" => HookDecision::Deny,
                    _ => HookDecision::Allow,
                })
            }
        }
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hooks/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"hooks/pre_tool_use\",\"params\":{\"hook\":\"guard\",\"tool\":\"read\",\"input\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"hooks/pre_tool_use\",\"params\":{\"hook\":\"guard\",\"tool\":\"review\",\"input\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"hooks/pre_tool_use\",\"params\":{\"hook\":\"guard\",\"tool\":\"danger\",\"input\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"hooks/pre_tool_use\",\"params\":{\"hook\":\"missing\",\"tool\":\"read\",\"input\":{}}}\n"
        );
        let mut plugin = Hooked;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["hooks"][0]["id"], "guard");
        assert_eq!(lines[1]["result"]["decision"], "allow");
        assert_eq!(lines[2]["result"]["decision"], "ask");
        assert_eq!(lines[3]["result"]["decision"], "deny");
        assert_eq!(lines[4]["error"]["code"], -32000);

        struct BadHooks;
        impl Plugin for BadHooks {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn hooks(&self) -> Vec<HookSpec> {
                vec![HookSpec { id: "Bad Hook".to_owned() }]
            }
        }
        let mut plugin = BadHooks;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hooks/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);

        let mut plugin = Echo;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"hooks/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["hooks"], json!([]));
    }

    #[test]
    fn serves_context_segments_and_rejects_invalid_context() {
        struct Contextual;
        impl Plugin for Contextual {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn context(&self) -> Vec<ContextSegment> {
                vec![
                    ContextSegment {
                        id: "task".to_owned(),
                        title: "Task state".to_owned(),
                        content: "Current task context.".to_owned(),
                        stability: ContextStability::Contextual,
                    },
                    ContextSegment {
                        id: "clock".to_owned(),
                        title: "Clock".to_owned(),
                        content: "Current clock context.".to_owned(),
                        stability: ContextStability::Volatile,
                    },
                ]
            }
        }
        let mut plugin = Contextual;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"context/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(
            response["result"]["segments"][0]["stability"],
            "contextual"
        );
        assert_eq!(response["result"]["segments"][1]["stability"], "volatile");

        struct BadContext;
        impl Plugin for BadContext {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn context(&self) -> Vec<ContextSegment> {
                vec![ContextSegment {
                    id: "task".to_owned(),
                    title: "two\nlines".to_owned(),
                    content: "body".to_owned(),
                    stability: ContextStability::Contextual,
                }]
            }
        }
        let mut plugin = BadContext;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"context/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);

        let mut plugin = Echo;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"context/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["segments"], json!([]));
    }

    #[test]
    fn serves_services_and_rejects_unknown_or_invalid_services() {
        struct Serviced {
            started: usize,
        }
        impl Plugin for Serviced {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn services(&self) -> Vec<ServiceSpec> {
                vec![ServiceSpec {
                    id: "ticker".to_owned(),
                    description: "Count service starts.".to_owned(),
                }]
            }
            fn start_service(
                &mut self,
                service_id: &str,
            ) -> Result<(), PluginError> {
                if service_id == "ticker" {
                    self.started += 1;
                    Ok(())
                } else {
                    Err(PluginError::new("unknown service"))
                }
            }
        }
        let mut plugin = Serviced { started: 0 };
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"services/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"services/start\",\"params\":{\"id\":\"ticker\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"services/start\",\"params\":{\"id\":\"missing\"}}\n"
        );
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        assert_eq!(plugin.started, 1);
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["services"][0]["id"], "ticker");
        assert_eq!(lines[1]["result"], json!({}));
        assert_eq!(lines[2]["error"]["code"], -32000);

        struct BadServices;
        impl Plugin for BadServices {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn services(&self) -> Vec<ServiceSpec> {
                vec![ServiceSpec {
                    id: "Bad Service".to_owned(),
                    description: "bad".to_owned(),
                }]
            }
        }
        let mut plugin = BadServices;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"services/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);

        let mut plugin = Echo;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"services/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["services"], json!([]));
    }

    #[test]
    fn serves_provider_listing_and_completion() {
        struct ProviderPlugin;
        impl Plugin for ProviderPlugin {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn providers(&self) -> Vec<ProviderSpec> {
                vec![ProviderSpec {
                    id: "echo-provider".to_owned(),
                    description: "Echo provider.".to_owned(),
                    models: vec!["echo-1".to_owned()],
                }]
            }
            fn complete(
                &mut self,
                request: &ProviderRequest,
            ) -> Result<ProviderReply, PluginError> {
                if request.provider != "echo-provider" {
                    return Err(PluginError::new("unknown provider"));
                }
                Ok(ProviderReply {
                    text: "provider hello".to_owned(),
                    tool_calls: vec![ProviderToolCall {
                        call_id: "c1".to_owned(),
                        tool_name: "read".to_owned(),
                        input: json!({"path": "a.txt"}),
                    }],
                })
            }
        }
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"providers/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"providers/complete\",\"params\":{\"provider\":\"echo-provider\",\"model\":\"echo-1\",\"system\":\"sys\",\"messages\":[{\"type\":\"user\",\"content\":\"hi\"}],\"tools\":[]}}\n"
        );
        let mut plugin = ProviderPlugin;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["providers"][0]["id"], "echo-provider");
        assert_eq!(lines[1]["result"]["text"], "provider hello");
        assert_eq!(lines[1]["result"]["toolCalls"][0]["callId"], "c1");

        let mut plugin = Echo;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"providers/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["providers"], json!([]));
    }

    #[test]
    fn serves_bounded_ui_notices() {
        struct Noticed;
        impl Plugin for Noticed {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn ui(&self) -> Vec<UiNotice> {
                vec![UiNotice {
                    id: "ready".to_owned(),
                    text: "ready for work".to_owned(),
                }]
            }
        }
        let mut plugin = Noticed;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ui/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["notices"][0]["id"], "ready");
        assert_eq!(response["result"]["notices"][0]["text"], "ready for work");

        struct BadNotice;
        impl Plugin for BadNotice {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn ui(&self) -> Vec<UiNotice> {
                vec![UiNotice {
                    id: "bad".to_owned(),
                    text: "two\nlines".to_owned(),
                }]
            }
        }
        let mut plugin = BadNotice;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ui/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["error"]["code"], -32603);

        let mut plugin = Echo;
        let mut reader = Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ui/list\"}\n"
                .to_vec(),
        );
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let response: Value = serde_json::from_slice(&writer).unwrap();
        assert_eq!(response["result"]["notices"], json!([]));
    }

    #[test]
    fn serves_app_and_thing_kind_catalogs() {
        struct Cataloged;
        impl Plugin for Cataloged {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn apps(&self) -> Vec<AppSpec> {
                vec![AppSpec {
                    id: "tasks".to_owned(),
                    description: "Task board app.".to_owned(),
                }]
            }
            fn thing_kinds(&self) -> Vec<ThingKindSpec> {
                vec![ThingKindSpec {
                    id: "task".to_owned(),
                    description: "A task.".to_owned(),
                }]
            }
        }
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"apps/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"thing_kinds/list\"}\n"
        );
        let mut plugin = Cataloged;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["apps"][0]["id"], "tasks");
        assert_eq!(
            lines[0]["result"]["apps"][0]["description"],
            "Task board app."
        );
        assert_eq!(lines[1]["result"]["thing_kinds"][0]["id"], "task");
        assert_eq!(
            lines[1]["result"]["thing_kinds"][0]["description"],
            "A task."
        );

        struct BadCatalog;
        impl Plugin for BadCatalog {
            fn tools(&self) -> Vec<ToolSpec> {
                Vec::new()
            }
            fn call_tool(
                &mut self,
                _name: &str,
                _input: &Value,
            ) -> Result<ToolResult, PluginError> {
                Err(PluginError::new("unused"))
            }
            fn apps(&self) -> Vec<AppSpec> {
                vec![AppSpec {
                    id: "Bad App".to_owned(),
                    description: "bad".to_owned(),
                }]
            }
            fn thing_kinds(&self) -> Vec<ThingKindSpec> {
                vec![ThingKindSpec {
                    id: "task".to_owned(),
                    description: "two\nlines".to_owned(),
                }]
            }
        }
        let mut plugin = BadCatalog;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["error"]["code"], -32603);
        assert_eq!(lines[1]["error"]["code"], -32603);

        let mut plugin = Echo;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut writer = Vec::new();
        serve(&mut plugin, &mut reader, &mut writer).unwrap();
        let lines: Vec<Value> = String::from_utf8(writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["result"]["apps"], json!([]));
        assert_eq!(lines[1]["result"]["thing_kinds"], json!([]));
    }
}
