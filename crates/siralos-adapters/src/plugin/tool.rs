//! Model-facing Tool adapter backed by one module tool over JSON-RPC.

use std::sync::Arc;

use serde_json::{Value, json};
use siralos_core::provider::{CancellationSignal, ToolExecutionResult};
use siralos_core::tool::{
    ApprovalPreview, CapabilityId, MAX_APPROVAL_PREVIEW_LINE_CHARS, Tool,
    canonical_input_json,
};
use siralos_plugin_sdk::{
    MAX_TOOL_ERROR_BYTES, MAX_TOOL_SUMMARY_BYTES, ToolSpec,
};

use super::CALL_TIMEOUT;
use super::process::{ModuleTransport, TransportError, truncate_text};

pub(crate) struct PluginTool {
    full_name: String,
    module: String,
    tool_name: String,
    version: String,
    description: String,
    input_schema: Value,
    capability: CapabilityId,
    transport: Arc<dyn ModuleTransport>,
}

impl PluginTool {
    pub(crate) fn new(
        full_name: String,
        module: String,
        version: String,
        spec: ToolSpec,
        transport: Arc<dyn ModuleTransport>,
    ) -> Option<Self> {
        let capability = CapabilityId::parse(&full_name).ok()?;
        Some(Self {
            full_name,
            module,
            tool_name: spec.name,
            version,
            description: spec.description,
            input_schema: spec.input_schema,
            capability,
            transport,
        })
    }

    fn failed(&self, detail: &str) -> ToolExecutionResult {
        ToolExecutionResult::Failed {
            message: format!("{} failed: {detail}", self.full_name),
        }
    }
}

impl Tool for PluginTool {
    fn definition(&self) -> siralos_core::provider::ToolDefinition {
        siralos_core::provider::ToolDefinition {
            name: self.full_name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn approval_preview(&self, input: &Value) -> Option<ApprovalPreview> {
        let input_text = canonical_input_json(input);
        let bounded =
            truncate_text(&input_text, MAX_APPROVAL_PREVIEW_LINE_CHARS);
        let input_preview = if bounded.len() < input_text.len() {
            format!("{bounded}…")
        } else {
            bounded
        };
        Some(ApprovalPreview {
            title: format!("{} {}", self.module, self.tool_name),
            lines: vec![
                format!("module: {} {}", self.module, self.version),
                format!("tool: {}", self.tool_name),
                format!("input: {input_preview}"),
            ],
        })
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        if cancellation.is_cancelled() {
            return ToolExecutionResult::Cancelled {
                message: "The module tool call was cancelled.".to_owned(),
            };
        }
        match self.transport.request(
            "tools/call",
            json!({"name": self.tool_name, "input": input}),
            cancellation,
            CALL_TIMEOUT,
        ) {
            Ok(result) => {
                let Some(object) = result.as_object() else {
                    return self.failed("the reply is invalid");
                };
                let Some(output) = object.get("output") else {
                    return self.failed("the reply has no output");
                };
                let Some(summary) =
                    object.get("summary").and_then(Value::as_str)
                else {
                    return self.failed("the reply has no summary");
                };
                let bounded = truncate_text(summary, MAX_TOOL_SUMMARY_BYTES);
                let summary = if bounded.trim().is_empty() {
                    "module tool completed".to_owned()
                } else {
                    bounded
                };
                ToolExecutionResult::Success {
                    output: output.clone(),
                    summary,
                }
            }
            Err(TransportError::Cancelled) => ToolExecutionResult::Cancelled {
                message: "The module tool call was cancelled.".to_owned(),
            },
            Err(TransportError::TooLarge) => {
                ToolExecutionResult::InvalidInput {
                    message: "Module tool input exceeds the protocol bound."
                        .to_owned(),
                }
            }
            Err(TransportError::Rpc { message, .. }) => {
                ToolExecutionResult::Failed {
                    message: format!(
                        "{}: {}",
                        self.full_name,
                        truncate_text(&message, MAX_TOOL_ERROR_BYTES)
                    ),
                }
            }
            Err(TransportError::Timeout) => {
                self.failed("the module did not respond in time")
            }
            Err(TransportError::Protocol | TransportError::Unavailable) => {
                self.failed("the module process is unavailable")
            }
        }
    }
}
