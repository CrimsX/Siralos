//! Test-only module executable used by the plugin process integration test.

use serde_json::{Value, json};
use siralos_plugin_sdk::{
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
}

fn main() {
    if let Err(error) = run_plugin(&mut Fixture) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
