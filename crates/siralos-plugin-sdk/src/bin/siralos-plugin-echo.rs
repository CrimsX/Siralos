//! Reference echo plugin executable built by the plugin SDK.
//!
//! Copy this executable into a plugin folder with a `plugin.toml` that names
//! it, for example `command = "siralos-plugin-echo"`.

use serde_json::{Value, json};
use siralos_plugin_sdk::{
    Plugin, PluginError, ToolResult, ToolSpec, run_plugin,
};

struct EchoPlugin;

impl Plugin for EchoPlugin {
    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "echo".to_owned(),
            description: "Return the provided message.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"message": {"type": "string"}},
                "required": ["message"],
                "additionalProperties": false
            }),
        }]
    }

    fn call_tool(
        &mut self,
        name: &str,
        input: &Value,
    ) -> Result<ToolResult, PluginError> {
        if name != "echo" {
            return Err(PluginError::new("unknown tool"));
        }
        let message = input
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::new("message must be a string"))?;
        Ok(ToolResult {
            output: json!({"message": message}),
            summary: "echoed one message".to_owned(),
        })
    }
}

fn main() {
    if let Err(error) = run_plugin(&mut EchoPlugin) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
