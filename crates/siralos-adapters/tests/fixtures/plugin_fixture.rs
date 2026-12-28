//! Test-only module executable used by the plugin process integration test.

use serde_json::{Value, json};
use siralos_plugin_sdk::{
    ContextSegment, ContextStability, GuidanceSegment, HookDecision, HookSpec,
    Plugin, PluginError, ToolResult, ToolSpec, run_plugin,
};

struct Fixture;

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
}

fn main() {
    if let Err(error) = run_plugin(&mut Fixture) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
