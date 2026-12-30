//! MCP bridge plugin executable.
//!
//! Install this executable inside a plugin folder with `plugin.toml` and a
//! local `mcp.json` describing stdio MCP servers.

use siralos_plugin_mcp::McpBridge;
use siralos_plugin_sdk::run_plugin;

fn main() {
    let mut bridge = match McpBridge::from_current_dir() {
        Ok(bridge) => bridge,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = run_plugin(&mut bridge) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
