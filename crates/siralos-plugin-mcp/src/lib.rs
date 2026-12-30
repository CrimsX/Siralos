//! Trusted stdio MCP bridge plugin for Siralos.
//!
//! The bridge is a Siralos plugin executable, not a core MCP client. It reads
//! a bounded `mcp.json` from its plugin folder, starts each configured stdio
//! MCP server, discovers tools, and exposes them through the existing plugin
//! tool phase. The host keeps approval, permissions, history, and provider
//! credentials; MCP servers and the bridge are trusted local configuration.
//! This lean bridge supports stdio JSON-RPC MCP servers and text/structured
//! tool results only. It does not implement HTTP/SSE transports, OAuth,
//! resources, prompts, sampling, roots, or server-initiated requests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use siralos_plugin_sdk::{
    MAX_LINE_BYTES, MAX_TOOL_DESCRIPTION_BYTES, MAX_TOOL_SUMMARY_BYTES,
    Plugin, PluginError, ToolResult, ToolSpec, valid_identifier,
};

/// Maximum `mcp.json` bytes.
const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum configured MCP servers.
const MAX_SERVERS: usize = 8;
/// Maximum server-name bytes (leaves room for a namespaced tool name).
const MAX_SERVER_NAME_BYTES: usize = 32;
/// Maximum command bytes.
const MAX_COMMAND_BYTES: usize = 4096;
/// Maximum server arguments.
const MAX_ARGS: usize = 64;
/// Maximum bytes in one server argument.
const MAX_ARG_BYTES: usize = 4096;
/// Maximum configured environment entries per server.
const MAX_ENV_VARS: usize = 32;
/// Maximum bytes in one environment name or value.
const MAX_ENV_NAME_BYTES: usize = 128;
const MAX_ENV_VALUE_BYTES: usize = 4096;
/// Maximum optional per-server tool allowlist entries and bytes.
const MAX_ALLOWED_TOOLS: usize = 64;
const MAX_TOOL_NAME_BYTES: usize = 128;
/// Maximum tools exposed through one bridge plugin.
const MAX_BRIDGE_TOOLS: usize = 32;
/// Maximum MCP tools-list pages followed.
const MAX_TOOL_PAGES: usize = 8;
/// Maximum raw MCP tools inspected across pages before filtering.
const MAX_LISTED_TOOLS: usize = 512;
/// Maximum bytes of one outgoing MCP JSON-RPC line.
const MAX_MCP_LINE_BYTES: usize = MAX_LINE_BYTES;
/// Maximum time to wait for one MCP response.
const MCP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum bytes of one bridge-returned tool output.
const MAX_MCP_OUTPUT_BYTES: usize = 256 * 1024;
/// Maximum bytes of one bridge error/detail message.
const MAX_ERROR_BYTES: usize = 1024;
/// Maximum bytes of an MCP pagination cursor.
const MAX_CURSOR_BYTES: usize = 4096;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    servers: Vec<ServerConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
}

#[derive(Debug)]
struct RawMcpTool {
    name: String,
    description: String,
    input_schema: Value,
}

#[derive(Debug)]
struct ExposedTool {
    server_index: usize,
    remote_name: String,
    spec: ToolSpec,
}

struct McpServer {
    name: String,
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<Result<String, String>>,
    next_id: u64,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A Siralos plugin backed by configured stdio MCP servers.
pub struct McpBridge {
    servers: Vec<McpServer>,
    exposed: Vec<ExposedTool>,
    by_name: BTreeMap<String, usize>,
}

impl McpBridge {
    /// Build the bridge from `mcp.json` in the plugin working directory.
    ///
    /// # Errors
    ///
    /// Returns a bounded path-free message when the config is missing or
    /// invalid, an MCP server cannot start or initialize, or the discovered
    /// tool catalog exceeds the bridge bounds.
    pub fn from_current_dir() -> Result<Self, PluginError> {
        let current = std::env::current_dir().map_err(|_| {
            PluginError::new("the plugin working directory is unavailable")
        })?;
        Self::from_config_path(&current.join("mcp.json"))
    }

    fn from_config_path(path: &Path) -> Result<Self, PluginError> {
        let config = load_config(path)?;
        if config.servers.len() > MAX_SERVERS {
            return Err(PluginError::new(format!(
                "mcp.json configures more than {MAX_SERVERS} MCP servers"
            )));
        }
        let mut names = BTreeSet::new();
        for server in &config.servers {
            validate_server(server)?;
            if !names.insert(server.name.as_str()) {
                return Err(PluginError::new(format!(
                    "mcp.json repeats MCP server '{}'",
                    server.name
                )));
            }
        }

        let mut servers = Vec::new();
        let mut exposed = Vec::new();
        let mut used_names = BTreeSet::new();
        for (server_index, server_config) in config.servers.iter().enumerate()
        {
            let mut server = McpServer::spawn(server_config)?;
            server.initialize()?;
            let remaining = MAX_BRIDGE_TOOLS.saturating_sub(exposed.len());
            if remaining == 0 {
                return Err(PluginError::new(format!(
                    "the MCP bridge exceeds the {MAX_BRIDGE_TOOLS}-tool limit"
                )));
            }
            let tools = server
                .list_tools(server_config.tools.as_deref(), remaining)?;
            for tool in tools {
                let local_name = unique_local_name(
                    &server_config.name,
                    &tool.name,
                    &mut used_names,
                );
                let description = tool_description(
                    &server_config.name,
                    &tool.name,
                    &tool.description,
                );
                exposed.push(ExposedTool {
                    server_index,
                    remote_name: tool.name,
                    spec: ToolSpec {
                        name: local_name,
                        description,
                        input_schema: tool.input_schema,
                    },
                });
            }
            servers.push(server);
        }
        if exposed.len() > MAX_BRIDGE_TOOLS {
            return Err(PluginError::new(format!(
                "the MCP bridge exceeds the {MAX_BRIDGE_TOOLS}-tool limit"
            )));
        }
        exposed.sort_by(|left, right| left.spec.name.cmp(&right.spec.name));
        let by_name = exposed
            .iter()
            .enumerate()
            .map(|(index, tool)| (tool.spec.name.clone(), index))
            .collect();
        Ok(Self { servers, exposed, by_name })
    }

    fn server_error(&self, server_index: usize, detail: &str) -> PluginError {
        let name = self
            .servers
            .get(server_index)
            .map_or("MCP server", |server| server.name.as_str());
        PluginError::new(format!(
            "MCP server '{name}': {}",
            bounded_detail(detail, MAX_ERROR_BYTES)
        ))
    }
}

impl Plugin for McpBridge {
    fn tools(&self) -> Vec<ToolSpec> {
        self.exposed.iter().map(|tool| tool.spec.clone()).collect()
    }

    fn call_tool(
        &mut self,
        name: &str,
        input: &Value,
    ) -> Result<ToolResult, PluginError> {
        let Some(index) = self.by_name.get(name).copied() else {
            return Err(PluginError::new(format!(
                "unknown MCP tool '{name}'"
            )));
        };
        let Some(input) = input.as_object() else {
            return Err(PluginError::new(
                "MCP tool arguments must be a JSON object",
            ));
        };
        let exposed = &self.exposed[index];
        let server_index = exposed.server_index;
        let remote_name = exposed.remote_name.clone();
        let local_name = exposed.spec.name.clone();
        let result = {
            let Some(server) = self.servers.get_mut(server_index) else {
                return Err(PluginError::new(format!(
                    "MCP server for '{local_name}' is unavailable"
                )));
            };
            server.request(
                "tools/call",
                json!({"name": remote_name, "arguments": Value::Object(input.clone())}),
            )
        }?;
        let Some(object) = result.as_object() else {
            return Err(
                self.server_error(server_index, "tools/call reply is invalid")
            );
        };
        let is_error =
            object.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let summary = mcp_summary(object);
        if is_error {
            return Err(PluginError::new(format!(
                "MCP tool '{local_name}' reported an error: {}",
                bounded_detail(&summary, MAX_ERROR_BYTES)
            )));
        }
        let output = if let Some(structured) = object.get("structuredContent")
        {
            structured.clone()
        } else {
            json!({"content": object.get("content").cloned().unwrap_or(Value::Null)})
        };
        let output_bytes = serde_json::to_vec(&output)
            .map_or(usize::MAX, |bytes| bytes.len());
        if output_bytes > MAX_MCP_OUTPUT_BYTES {
            return Err(self.server_error(
                server_index,
                "tool output exceeds the bridge bound",
            ));
        }
        Ok(ToolResult { output, summary })
    }
}

fn load_config(path: &Path) -> Result<RawConfig, PluginError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PluginError::new("mcp.json is missing")
        } else {
            PluginError::new("mcp.json is unreadable")
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PluginError::new("mcp.json must be a regular file"));
    }
    if metadata.len() > MAX_CONFIG_BYTES as u64 {
        return Err(PluginError::new(format!(
            "mcp.json exceeds the {MAX_CONFIG_BYTES}-byte bound"
        )));
    }
    let mut file = File::open(path)
        .map_err(|_| PluginError::new("mcp.json is unreadable"))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take((MAX_CONFIG_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| PluginError::new("mcp.json is unreadable"))?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(PluginError::new(format!(
            "mcp.json exceeds the {MAX_CONFIG_BYTES}-byte bound"
        )));
    }
    serde_json::from_slice::<RawConfig>(&bytes)
        .map_err(|_| PluginError::new("mcp.json is invalid"))
}

fn validate_server(server: &ServerConfig) -> Result<(), PluginError> {
    let name = &server.name;
    if !valid_identifier(name) || name.len() > MAX_SERVER_NAME_BYTES {
        return Err(PluginError::new(
            "mcp.json has an invalid MCP server name",
        ));
    }
    if server.command.is_empty()
        || server.command.len() > MAX_COMMAND_BYTES
        || server.command.contains('\0')
    {
        return Err(PluginError::new(format!(
            "MCP server '{name}' has an invalid command"
        )));
    }
    if server.args.len() > MAX_ARGS
        || server
            .args
            .iter()
            .any(|arg| arg.len() > MAX_ARG_BYTES || arg.contains('\0'))
    {
        return Err(PluginError::new(format!(
            "MCP server '{name}' has invalid arguments"
        )));
    }
    if server.env.len() > MAX_ENV_VARS {
        return Err(PluginError::new(format!(
            "MCP server '{name}' has too many environment entries"
        )));
    }
    for (key, value) in &server.env {
        if key.is_empty()
            || key.len() > MAX_ENV_NAME_BYTES
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || value.len() > MAX_ENV_VALUE_BYTES
            || value.contains('\0')
        {
            return Err(PluginError::new(format!(
                "MCP server '{name}' has an invalid environment entry"
            )));
        }
    }
    if let Some(tools) = &server.tools {
        if tools.is_empty() || tools.len() > MAX_ALLOWED_TOOLS {
            return Err(PluginError::new(format!(
                "MCP server '{name}' has an invalid tool allowlist"
            )));
        }
        let mut unique = BTreeSet::new();
        for tool in tools {
            if tool.is_empty()
                || tool.len() > MAX_TOOL_NAME_BYTES
                || tool.contains('\0')
                || !unique.insert(tool.as_str())
            {
                return Err(PluginError::new(format!(
                    "MCP server '{name}' has an invalid tool allowlist"
                )));
            }
        }
    }
    Ok(())
}

impl McpServer {
    fn spawn(config: &ServerConfig) -> Result<Self, PluginError> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (name, value) in &config.env {
            command.env(name, value);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|_| {
            PluginError::new(format!(
                "MCP server '{}' could not be started",
                config.name
            ))
        })?;
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PluginError::new(format!(
                "MCP server '{}' pipes are unavailable",
                config.name
            )));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PluginError::new(format!(
                "MCP server '{}' pipes are unavailable",
                config.name
            )));
        };
        let (sender, lines) = mpsc::sync_channel::<Result<String, String>>(64);
        let spawned = std::thread::Builder::new()
            .name("siralos-mcp-reader".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let event = match read_line_bounded(
                        &mut reader,
                        MAX_MCP_LINE_BYTES,
                    ) {
                        Ok(Some(line)) => Ok(line),
                        Ok(None) => Err("closed its output".to_owned()),
                        Err(()) => {
                            Err("sent an oversized or non-UTF-8 line"
                                .to_owned())
                        }
                    };
                    let ended = event.is_err();
                    if sender.send(event).is_err() || ended {
                        break;
                    }
                }
            });
        if spawned.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PluginError::new(format!(
                "MCP server '{}' reader could not start",
                config.name
            )));
        }
        Ok(Self { name: config.name.clone(), child, stdin, lines, next_id: 1 })
    }

    fn error(&self, detail: &str) -> PluginError {
        PluginError::new(format!(
            "MCP server '{}': {}",
            self.name,
            bounded_detail(detail, MAX_ERROR_BYTES)
        ))
    }

    fn send_value(&mut self, value: &Value) -> Result<(), PluginError> {
        let line = value.to_string();
        if line.len() > MAX_MCP_LINE_BYTES {
            return Err(self.error("request exceeds the protocol line bound"));
        }
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.write_all(b"\n"))
            .and_then(|()| self.stdin.flush())
            .map_err(|_| self.error("request could not be delivered"))
    }

    fn notify(&mut self, method: &str) -> Result<(), PluginError> {
        self.send_value(&json!({"jsonrpc": "2.0", "method": method}))
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, PluginError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.send_value(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        let deadline = Instant::now()
            .checked_add(MCP_RESPONSE_TIMEOUT)
            .ok_or_else(|| self.error("response deadline is unavailable"))?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(self.error("response timed out"));
            }
            let line = match self.lines.recv_timeout(remaining) {
                Ok(Ok(line)) => line,
                Ok(Err(detail)) => return Err(self.error(&detail)),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(self.error("response timed out"));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.error("process became unavailable"));
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                return Err(self.error("sent invalid JSON"));
            };
            let Some(object) = value.as_object() else {
                return Err(self.error("sent a non-object message"));
            };
            if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                return Err(self.error("sent a non-JSON-RPC message"));
            }
            let server_request =
                object.get("method").and_then(Value::as_str).is_some();
            if server_request {
                if let Some(server_id) =
                    object.get("id").filter(|id| !id.is_null()).cloned()
                {
                    self.send_value(&json!({
                        "jsonrpc": "2.0",
                        "id": server_id,
                        "error": {
                            "code": -32601,
                            "message": "method not supported by the Siralos MCP bridge",
                        },
                    }))?;
                }
                continue;
            }
            if object.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = object.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed");
                return Err(PluginError::new(format!(
                    "MCP server '{}' rejected '{method}': {}",
                    self.name,
                    bounded_detail(message, MAX_ERROR_BYTES)
                )));
            }
            return Ok(object.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn initialize(&mut self) -> Result<(), PluginError> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "siralos-mcp-bridge",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )?;
        let Some(protocol) =
            result.get("protocolVersion").and_then(Value::as_str)
        else {
            return Err(self.error("initialize reply has no protocolVersion"));
        };
        if protocol.is_empty() || protocol.len() > 64 {
            return Err(
                self.error("initialize reply has an invalid protocolVersion")
            );
        }
        self.notify("notifications/initialized")
    }

    fn list_tools(
        &mut self,
        allowed: Option<&[String]>,
        remaining: usize,
    ) -> Result<Vec<RawMcpTool>, PluginError> {
        let allowed: Option<BTreeSet<&str>> =
            allowed.map(|names| names.iter().map(String::as_str).collect());
        let mut listed: BTreeSet<String> = BTreeSet::new();
        let mut selected: Vec<RawMcpTool> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors: BTreeSet<String> = BTreeSet::new();
        for _page in 0..MAX_TOOL_PAGES {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let result = self.request("tools/list", params)?;
            let Some(object) = result.as_object() else {
                return Err(self.error("tools/list reply is invalid"));
            };
            let Some(entries) = object.get("tools").and_then(Value::as_array)
            else {
                return Err(self.error("tools/list reply has no tools array"));
            };
            for entry in entries {
                let tool = parse_mcp_tool(entry)
                    .map_err(|detail| self.error(&detail))?;
                if listed.len() >= MAX_LISTED_TOOLS
                    || !listed.insert(tool.name.clone())
                {
                    return Err(self.error("tools/list exceeds the listing bound or repeats a name"));
                }
                if allowed
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(tool.name.as_str()))
                {
                    selected.push(tool);
                    if selected.len() > remaining {
                        return Err(PluginError::new(format!(
                            "the MCP bridge exceeds the {MAX_BRIDGE_TOOLS}-tool limit"
                        )));
                    }
                }
            }
            let next = match object.get("nextCursor") {
                None | Some(Value::Null) => None,
                Some(Value::String(cursor)) if !cursor.is_empty() => {
                    if cursor.len() > MAX_CURSOR_BYTES {
                        return Err(self.error(
                            "tools/list cursor exceeds the bridge bound",
                        ));
                    }
                    if !seen_cursors.insert(cursor.clone()) {
                        return Err(self.error(
                            "tools/list repeated a pagination cursor",
                        ));
                    }
                    Some(cursor.clone())
                }
                Some(_) => {
                    return Err(self.error("tools/list has an invalid cursor"));
                }
            };
            match next {
                Some(next) => cursor = Some(next),
                None => {
                    if let Some(allowed) = allowed {
                        let selected_names: BTreeSet<&str> = selected
                            .iter()
                            .map(|tool| tool.name.as_str())
                            .collect();
                        if allowed
                            .iter()
                            .any(|name| !selected_names.contains(name))
                        {
                            return Err(PluginError::new(format!(
                                "MCP server '{}' does not expose a tool named in its allowlist",
                                self.name
                            )));
                        }
                    }
                    return Ok(selected);
                }
            }
        }
        Err(self.error("tools/list exceeds the pagination bound"))
    }
}

fn parse_mcp_tool(entry: &Value) -> Result<RawMcpTool, String> {
    let Some(object) = entry.as_object() else {
        return Err("tools/list contains a non-object tool".to_owned());
    };
    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return Err("tools/list contains a tool without a name".to_owned());
    };
    if name.is_empty()
        || name.len() > MAX_TOOL_NAME_BYTES
        || name.contains('\0')
    {
        return Err(
            "tools/list contains a tool with an invalid name".to_owned()
        );
    }
    let description = match object.get("description") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(description)) => description.clone(),
        Some(_) => {
            return Err(
                "tools/list contains an invalid tool description".to_owned()
            );
        }
    };
    let Some(input_schema) =
        object.get("inputSchema").cloned().filter(Value::is_object)
    else {
        return Err(
            "tools/list contains a tool without an object inputSchema"
                .to_owned(),
        );
    };
    Ok(RawMcpTool { name: name.to_owned(), description, input_schema })
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max: usize,
) -> Result<Option<String>, ()> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|_| ())?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(position) =
            available.iter().position(|byte| *byte == b'\n')
        {
            if bytes.len().saturating_add(position) > max {
                return Err(());
            }
            bytes.extend_from_slice(&available[..position]);
            reader.consume(position + 1);
            break;
        }
        if bytes.len().saturating_add(available.len()) > max {
            return Err(());
        }
        bytes.extend_from_slice(available);
        let length = available.len();
        reader.consume(length);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}

fn normalize_remote_tool_name(name: &str) -> String {
    let mut normalized = String::new();
    let mut separator = false;
    for character in name.chars() {
        let lower = character.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            normalized.push(lower);
            separator = false;
        } else if !separator && !normalized.is_empty() {
            normalized.push('-');
            separator = true;
        }
    }
    while normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() {
        normalized.push_str("tool");
    }
    normalized
}

fn trim_separators(mut value: String) -> String {
    while value.ends_with(['.', '_', '-']) {
        value.pop();
    }
    value
}

fn unique_local_name(
    server: &str,
    remote: &str,
    used: &mut BTreeSet<String>,
) -> String {
    let normalized = normalize_remote_tool_name(remote);
    let room = 64usize.saturating_sub(server.len()).saturating_sub(1);
    let mut tool = trim_separators(truncate_utf8(&normalized, room.max(1)));
    if tool.is_empty() {
        tool.push_str("tool");
    }
    let base = format!("{server}.{tool}");
    let mut candidate = base.clone();
    let mut suffix_number = 2u32;
    while used.contains(&candidate) {
        let suffix = format!("_{suffix_number}");
        let room = 64usize.saturating_sub(suffix.len());
        let mut root = base.clone();
        if root.len() > room {
            root = trim_separators(truncate_utf8(&root, room));
        }
        candidate = format!("{root}{suffix}");
        suffix_number = suffix_number.saturating_add(1);
    }
    used.insert(candidate.clone());
    candidate
}

fn tool_description(server: &str, remote: &str, description: &str) -> String {
    let body = if description.trim().is_empty() {
        format!("MCP tool {remote}")
    } else {
        description.to_owned()
    };
    truncate_utf8(
        &format!("MCP server {server}: {body}"),
        MAX_TOOL_DESCRIPTION_BYTES,
    )
}

fn mcp_summary(object: &serde_json::Map<String, Value>) -> String {
    let text = object
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("type").and_then(Value::as_str) == Some("text")
                })
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let text = if text.trim().is_empty() {
        object
            .get("structuredContent")
            .and_then(|value| serde_json::to_string(value).ok())
            .unwrap_or_default()
    } else {
        text
    };
    let text =
        if text.trim().is_empty() { "MCP tool completed" } else { &text };
    truncate_utf8(text, MAX_TOOL_SUMMARY_BYTES)
}

fn truncate_utf8(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_owned();
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn bounded_detail(value: &str, max: usize) -> String {
    let flat: String = value
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    truncate_utf8(&flat, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(label: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "siralos-mcp-bridge-{label}-{}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("scratch");
        root
    }

    fn fixture_script(
        root: &Path,
        error_result: bool,
    ) -> (String, Vec<String>) {
        let result = if error_result {
            r#"{"content":[{"type":"text","text":"mcp-error"}],"isError":true}"#
        } else {
            r#"{"content":[{"type":"text","text":"mcp-ok"}],"isError":false}"#
        };
        let initialize = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}}"#;
        let tools = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo a message","inputSchema":{"type":"object","properties":{"message":{"type":"string"}}}}]}}"#;
        let call = format!(r#"{{"jsonrpc":"2.0","id":3,"result":{result}}}"#);
        #[cfg(windows)]
        {
            let path = root.join("fixture.ps1");
            let script = format!(
                "$ErrorActionPreference = 'Stop'\r\n$reader = [Console]::In\r\n$writer = [Console]::Out\r\nfunction Reply($text) {{ $writer.WriteLine($text); $writer.Flush() }}\r\n[void]$reader.ReadLine()\r\nReply '{initialize}'\r\n[void]$reader.ReadLine()\r\n[void]$reader.ReadLine()\r\nReply '{tools}'\r\n[void]$reader.ReadLine()\r\nReply '{call}'\r\n"
            );
            fs::write(&path, script).expect("script");
            (
                "powershell.exe".to_owned(),
                vec![
                    "-NoProfile".to_owned(),
                    "-NonInteractive".to_owned(),
                    "-ExecutionPolicy".to_owned(),
                    "Bypass".to_owned(),
                    "-File".to_owned(),
                    path.to_string_lossy().into_owned(),
                ],
            )
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = root.join("fixture.sh");
            let script = format!(
                "#!/bin/sh\nread line\nprintf '%s\\n' '{initialize}'\nread line\nread line\nprintf '%s\\n' '{tools}'\nread line\nprintf '%s\\n' '{call}'\n"
            );
            fs::write(&path, script).expect("script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("mode");
            ("/bin/sh".to_owned(), vec![path.to_string_lossy().into_owned()])
        }
    }

    fn config(
        root: &Path,
        command: &str,
        args: Vec<String>,
    ) -> std::path::PathBuf {
        let path = root.join("mcp.json");
        fs::write(
            &path,
            serde_json::to_string(&json!({
                "servers": [{
                    "name": "fixture",
                    "command": command,
                    "args": args,
                }]
            }))
            .expect("config json"),
        )
        .expect("config write");
        path
    }

    #[test]
    fn bridge_discovers_and_calls_a_stdio_mcp_tool() {
        let root = scratch("call");
        let (command, args) = fixture_script(&root, false);
        let path = config(&root, &command, args);
        let mut bridge = McpBridge::from_config_path(&path).expect("bridge");
        let tools = bridge.tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "fixture.echo");
        assert!(tools[0].description.contains("MCP server fixture"));
        assert!(tools[0].input_schema.is_object());
        let result = bridge
            .call_tool("fixture.echo", &json!({"message": "hello"}))
            .expect("MCP call");
        assert_eq!(result.summary, "mcp-ok");
        assert_eq!(
            result.output,
            json!({"content": [{"type": "text", "text": "mcp-ok"}]})
        );
        drop(bridge);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bridge_surfaces_mcp_tool_errors_as_plugin_errors() {
        let root = scratch("error");
        let (command, args) = fixture_script(&root, true);
        let path = config(&root, &command, args);
        let mut bridge = McpBridge::from_config_path(&path).expect("bridge");
        let error = bridge
            .call_tool("fixture.echo", &json!({"message": "hello"}))
            .expect_err("MCP error result");
        assert!(
            error.message.contains("reported an error"),
            "{}",
            error.message
        );
        assert!(error.message.contains("mcp-error"), "{}", error.message);
        drop(bridge);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn config_validation_is_bounded_and_path_free() {
        let root = scratch("config");
        let missing = McpBridge::from_config_path(&root.join("mcp.json"))
            .err()
            .expect("missing config");
        assert!(missing.message.contains("missing"), "{}", missing.message);
        let path = root.join("mcp.json");
        fs::write(&path, "not json").expect("bad config");
        let invalid =
            McpBridge::from_config_path(&path).err().expect("invalid config");
        assert!(invalid.message.contains("invalid"), "{}", invalid.message);
        fs::write(
            &path,
            serde_json::to_string(&json!({
                "servers": [{
                    "name": "../escape",
                    "command": "x",
                }],
                "extra": true,
            }))
            .expect("json"),
        )
        .expect("write");
        let invalid =
            McpBridge::from_config_path(&path).err().expect("unknown field");
        assert!(invalid.message.contains("invalid"), "{}", invalid.message);
        fs::write(
            &path,
            serde_json::to_string(&json!({
                "servers": [{
                    "name": "bad-name",
                    "command": "x",
                    "tools": [],
                }]
            }))
            .expect("json"),
        )
        .expect("write");
        let invalid =
            McpBridge::from_config_path(&path).err().expect("empty allowlist");
        assert!(
            invalid.message.contains("invalid tool allowlist"),
            "{}",
            invalid.message
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn generated_tool_names_are_valid_bounded_and_unique() {
        let mut used = BTreeSet::new();
        let first = unique_local_name("files", "Read_File!!", &mut used);
        let second = unique_local_name("files", "read-file", &mut used);
        assert!(valid_identifier(&first), "{first}");
        assert!(valid_identifier(&second), "{second}");
        assert_ne!(first, second);
        assert!(first.len() <= 64);
        assert!(first.starts_with("files."));
        assert!(normalize_remote_tool_name("__") == "tool");
        assert!(truncate_utf8("\u{00e9}x", 1).is_empty());
        assert_eq!(bounded_detail("a\nb", 16), "a b");
    }
}
