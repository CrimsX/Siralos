//! Bounded standard-I/O transport for one plugin process.

use std::io::{BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::Value;
use siralos_core::provider::CancellationSignal;
use siralos_plugin_sdk::{MAX_LINE_BYTES, read_bounded_line};

use super::PluginHostError;
use super::manifest::{PluginManifest, resolve_executable};
use crate::process::child_env::build_child_env;

/// Transport failure categories; callers decide the model-facing wording.
#[derive(Debug)]
pub(crate) enum TransportError {
    /// The caller cancelled while waiting.
    Cancelled,
    /// The bounded request timeout expired.
    Timeout,
    /// The plugin returned a JSON-RPC error response.
    Rpc { code: i64, message: String },
    /// The request or reply exceeded the protocol line bound.
    TooLarge,
    /// The peer broke the protocol.
    Protocol,
    /// The process is dead or its pipe closed.
    Unavailable,
}

/// One request/response connection to a plugin process.
pub(crate) trait PluginTransport: Send + Sync {
    /// Send one JSON-RPC request and wait for the matching response.
    fn request(
        &self,
        method: &str,
        params: Value,
        cancellation: CancellationSignal<'_>,
        timeout: Duration,
    ) -> Result<Value, TransportError>;
}

struct ProcessState {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<std::io::Result<Vec<u8>>>,
    dead: bool,
}

impl ProcessState {
    fn terminate(&mut self) {
        if !self.dead {
            self.dead = true;
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// One spawned plugin process with a reader thread and serialized requests.
pub(crate) struct PluginProcess {
    state: Mutex<ProcessState>,
    next_id: AtomicU64,
}

impl PluginProcess {
    /// Spawn the plugin executable in its own folder with the allowlisted child
    /// environment and protocol pipes.
    pub(crate) fn spawn(
        name: &str,
        folder: &Path,
        manifest: &PluginManifest,
    ) -> Result<Self, PluginHostError> {
        let executable = resolve_executable(folder, &manifest.command)
            .map_err(|_| {
                PluginHostError::new(format!(
                    "plugin '{name}': executable is invalid"
                ))
            })?;
        let parent: Vec<(String, String)> = std::env::vars().collect();
        let environment = build_child_env(&parent, &[]);
        let mut command = Command::new(&executable);
        command
            .current_dir(folder)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|_| {
            PluginHostError::new(format!(
                "plugin '{name}': process could not be started"
            ))
        })?;
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PluginHostError::new(format!(
                "plugin '{name}': process pipes are unavailable"
            )));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PluginHostError::new(format!(
                "plugin '{name}': process pipes are unavailable"
            )));
        };
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("siralos-plugin-reader".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let next =
                        match read_bounded_line(&mut reader, MAX_LINE_BYTES) {
                            Ok(Some(line)) => Ok(line),
                            Ok(None) => break,
                            Err(error) => Err(error),
                        };
                    let stop = next.is_err();
                    if sender.send(next).is_err() || stop {
                        break;
                    }
                }
            })
            .map_err(|_| {
                let _ = child.kill();
                let _ = child.wait();
                PluginHostError::new(format!(
                    "plugin '{name}': reader could not be started"
                ))
            })?;
        Ok(Self {
            state: Mutex::new(ProcessState {
                child,
                stdin,
                lines,
                dead: false,
            }),
            next_id: AtomicU64::new(1),
        })
    }
}

impl PluginTransport for PluginProcess {
    fn request(
        &self,
        method: &str,
        params: Value,
        cancellation: CancellationSignal<'_>,
        timeout: Duration,
    ) -> Result<Value, TransportError> {
        if cancellation.is_cancelled() {
            return Err(TransportError::Cancelled);
        }
        let mut state =
            self.state.lock().map_err(|_| TransportError::Unavailable)?;
        if state.dead {
            return Err(TransportError::Unavailable);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_vec(&request)
            .map_err(|_| TransportError::Protocol)?;
        if line.len() > MAX_LINE_BYTES {
            return Err(TransportError::TooLarge);
        }
        line.push(b'\n');
        if state.stdin.write_all(&line).is_err()
            || state.stdin.flush().is_err()
        {
            state.terminate();
            return Err(TransportError::Unavailable);
        }
        let started = Instant::now();
        loop {
            if cancellation.is_cancelled() {
                state.terminate();
                return Err(TransportError::Cancelled);
            }
            let Some(remaining) = timeout.checked_sub(started.elapsed())
            else {
                state.terminate();
                return Err(TransportError::Timeout);
            };
            let wait = remaining.min(Duration::from_millis(20));
            match state.lines.recv_timeout(wait) {
                Ok(Ok(line)) => {
                    let Ok(value) = serde_json::from_slice::<Value>(&line)
                    else {
                        state.terminate();
                        return Err(TransportError::Protocol);
                    };
                    let Some(object) = value.as_object() else {
                        state.terminate();
                        return Err(TransportError::Protocol);
                    };
                    if object.get("jsonrpc").and_then(Value::as_str)
                        != Some("2.0")
                        || object.get("id").and_then(Value::as_u64) != Some(id)
                    {
                        state.terminate();
                        return Err(TransportError::Protocol);
                    }
                    if let Some(error) = object.get("error") {
                        let code = error
                            .get("code")
                            .and_then(Value::as_i64)
                            .unwrap_or(-32000);
                        let message = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("plugin call failed");
                        return Err(TransportError::Rpc {
                            code,
                            message: truncate_text(
                                message,
                                siralos_plugin_sdk::MAX_TOOL_ERROR_BYTES,
                            ),
                        });
                    }
                    if let Some(result) = object.get("result") {
                        return Ok(result.clone());
                    }
                    state.terminate();
                    return Err(TransportError::Protocol);
                }
                Ok(Err(_)) => {
                    state.terminate();
                    return Err(TransportError::Unavailable);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    state.terminate();
                    return Err(TransportError::Unavailable);
                }
            }
        }
    }
}

impl Drop for PluginProcess {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.terminate();
        }
    }
}

/// Bound text to a UTF-8 prefix and strip control characters into spaces.
pub(crate) fn truncate_text(text: &str, max_bytes: usize) -> String {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end]
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect()
}
