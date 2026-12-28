//! Test-only module executable used by the plugin process integration test.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use siralos_plugin_sdk::{
    AppSpec, ContextSegment, ContextStability, GuidanceSegment, HookDecision,
    HookSpec, Plugin, PluginError, ProviderMessage, ProviderReply,
    ProviderRequest, ProviderSpec, ProviderToolCall, ServiceSpec,
    ThingKindSpec, ToolResult, ToolSpec, UiNotice, run_plugin,
};

#[derive(Default)]
struct Fixture {
    service_starts: Arc<AtomicUsize>,
}

impl Fixture {
    fn module_name(&self) -> String {
        std::env::current_dir()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "fixture".to_owned())
    }

    fn provider_id(&self) -> String {
        format!("{}-provider", self.module_name())
    }
}

impl Plugin for Fixture {
    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "echo".to_owned(),
                description: "Echo the input value.".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolSpec {
                name: "fail".to_owned(),
                description: "Return a plugin error.".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolSpec {
                name: "die".to_owned(),
                description: "Exit the module process.".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolSpec {
                name: "service_count".to_owned(),
                description: "Report how many services have started."
                    .to_owned(),
                input_schema: json!({"type": "object"}),
            },
        ]
    }

    fn call_tool(
        &mut self,
        name: &str,
        input: &Value,
    ) -> Result<ToolResult, PluginError> {
        match name {
            "echo" => Ok(ToolResult {
                output: input.clone(),
                summary: "echoed".to_owned(),
            }),
            "fail" => Err(PluginError::new("fixture tool failed")),
            "die" => std::process::exit(1),
            "service_count" => Ok(ToolResult {
                output: json!({
                    "started": self.service_starts.load(Ordering::Relaxed)
                }),
                summary: "service status".to_owned(),
            }),
            _ => Err(PluginError::new("unknown fixture tool")),
        }
    }

    fn guidance(&self) -> Vec<GuidanceSegment> {
        vec![GuidanceSegment {
            id: "fixture".to_owned(),
            title: "Fixture guidance".to_owned(),
            content: "Fixture module guidance.".to_owned(),
        }]
    }

    fn context(&self) -> Vec<ContextSegment> {
        vec![ContextSegment {
            id: "state".to_owned(),
            title: "Fixture state".to_owned(),
            content: "Fixture contextual state.".to_owned(),
            stability: ContextStability::Contextual,
        }]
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
        Ok(if tool_name == "echo.echo" {
            HookDecision::Ask
        } else {
            HookDecision::Allow
        })
    }

    fn services(&self) -> Vec<ServiceSpec> {
        vec![ServiceSpec {
            id: "ticker".to_owned(),
            description: "Count service starts.".to_owned(),
        }]
    }

    fn start_service(&mut self, service_id: &str) -> Result<(), PluginError> {
        if service_id == "ticker" {
            self.service_starts.fetch_add(1, Ordering::Relaxed);
            Ok(())
        } else {
            Err(PluginError::new("unknown service"))
        }
    }

    fn providers(&self) -> Vec<ProviderSpec> {
        vec![ProviderSpec {
            id: self.provider_id(),
            description: "Fixture provider.".to_owned(),
            models: vec!["fixture-1".to_owned()],
        }]
    }

    fn complete(
        &mut self,
        request: &ProviderRequest,
    ) -> Result<ProviderReply, PluginError> {
        if request.provider != self.provider_id() {
            return Err(PluginError::new("unknown provider"));
        }
        if let Some(model) = request.model.as_deref()
            && model != "fixture-1"
        {
            return Err(PluginError::new("unknown model"));
        }
        let last_user = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ProviderMessage::User { content } => Some(content.as_str()),
                _ => None,
            })
            .unwrap_or("");
        let tool_calls = if last_user.contains("use-tool") {
            vec![ProviderToolCall {
                call_id: "c1".to_owned(),
                tool_name: "read".to_owned(),
                input: json!({"path": "a.txt"}),
            }]
        } else {
            Vec::new()
        };
        Ok(ProviderReply {
            text: format!("fixture provider replied to {last_user}"),
            tool_calls,
        })
    }

    fn ui(&self) -> Vec<UiNotice> {
        vec![UiNotice {
            id: "ready".to_owned(),
            text: format!("fixture {} ready", self.module_name()),
        }]
    }

    fn apps(&self) -> Vec<AppSpec> {
        vec![AppSpec {
            id: "fixture".to_owned(),
            description: "Fixture app.".to_owned(),
        }]
    }

    fn thing_kinds(&self) -> Vec<ThingKindSpec> {
        vec![ThingKindSpec {
            id: "fixture-item".to_owned(),
            description: "A fixture thing.".to_owned(),
        }]
    }
}

fn main() {
    if let Err(error) = run_plugin(&mut Fixture::default()) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
