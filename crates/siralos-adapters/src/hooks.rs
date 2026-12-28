//! Configured PreToolUse hook execution.
//!
//! Each trusted command is a bounded argv array receiving one JSON object on
//! stdin: {"tool": <name>, "input": <exact input value>}. It must exit zero
//! and print exactly allow, ask, or deny. Any spawn, supervision, timeout,
//! cancellation, non-zero exit, oversized output, or invalid answer fails
//! closed as deny. Hooks never rewrite the payload.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;
use siralos_core::provider::CancellationSignal;
use siralos_core::runtime::command::CommandLimits;
use siralos_core::tool::{PreToolUseDecision, PreToolUseHooks};

use crate::config::UserHooks;
use crate::plugin::PluginHookChain;
use crate::process::supervise_child;
use crate::workspace::access::WorkspaceAccess;

/// Wall-clock bound for one hook command.
pub const HOOK_TIMEOUT_MS: u64 = 5_000;
/// Maximum input JSON accepted for one hook invocation.
pub const MAX_HOOK_STDIN_BYTES: usize = 128 * 1024;
/// Maximum stdout retained from one hook command.
pub const HOOK_STDOUT_MAX_BYTES: usize = 64;
/// Maximum stderr retained from one hook command.
pub const HOOK_STDERR_MAX_BYTES: usize = 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Host-owned chain of configured PreToolUse hook commands.
#[derive(Clone)]
pub struct PreToolUseRunner {
    commands: Vec<Vec<String>>,
    workspace_root: PathBuf,
}

impl PreToolUseRunner {
    /// Build the runner from trusted hooks and the workspace working directory.
    #[must_use]
    pub fn from_config(hooks: &UserHooks, workspace_root: &Path) -> Self {
        Self {
            commands: hooks
                .pre_tool_use
                .iter()
                .map(|hook| hook.argv.clone())
                .collect(),
            workspace_root: workspace_root.to_path_buf(),
        }
    }

    /// Number of configured hook commands.
    #[must_use]
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    fn evaluate_one(
        &self,
        payload: &[u8],
        cancellation: CancellationSignal<'_>,
    ) -> Option<PreToolUseDecision> {
        if payload.len() > MAX_HOOK_STDIN_BYTES {
            return None;
        }
        let mut decision = PreToolUseDecision::Allow;
        for argv in &self.commands {
            let program = argv.first()?;
            let result = run_command(
                program,
                &argv[1..],
                &self.workspace_root,
                payload,
                cancellation,
            )?;
            match result {
                PreToolUseDecision::Deny => {
                    return Some(PreToolUseDecision::Deny);
                }
                PreToolUseDecision::Ask => decision = PreToolUseDecision::Ask,
                PreToolUseDecision::Allow => {}
            }
        }
        Some(decision)
    }
}

/// Session PreToolUse chain: workspace whitelist first, then configured hooks.
#[derive(Clone)]
pub struct WorkspacePreToolUse {
    access: WorkspaceAccess,
    configured: PreToolUseRunner,
    plugins: PluginHookChain,
}

impl WorkspacePreToolUse {
    /// Build the combined session hook chain.
    #[must_use]
    pub fn new(
        access: WorkspaceAccess,
        hooks: &UserHooks,
        workspace_root: &Path,
    ) -> Self {
        Self {
            access,
            configured: PreToolUseRunner::from_config(hooks, workspace_root),
            plugins: PluginHookChain::default(),
        }
    }

    /// Add the fail-closed plugin hook chain after configured hooks.
    #[must_use]
    pub fn with_plugins(mut self, plugins: PluginHookChain) -> Self {
        self.plugins = plugins;
        self
    }
}

impl PreToolUseHooks for WorkspacePreToolUse {
    fn decide(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        cancellation: CancellationSignal<'_>,
    ) -> PreToolUseDecision {
        let path = match tool_name {
            "list" => match input.get("path") {
                Some(serde_json::Value::String(path)) => Some(path.as_str()),
                None => Some("."),
                _ => None,
            },
            "read" | "search" | "write" | "edit" => {
                input.get("path").and_then(serde_json::Value::as_str)
            }
            _ => None,
        };
        if let Some(path) = path {
            let allowed = if matches!(tool_name, "write" | "edit") {
                self.access.allows_write(path)
            } else {
                self.access.allows_read(path)
            };
            if !allowed {
                return PreToolUseDecision::Deny;
            }
        }
        let configured =
            self.configured.decide(tool_name, input, cancellation);
        if configured == PreToolUseDecision::Deny {
            return PreToolUseDecision::Deny;
        }
        combine_decisions(
            configured,
            self.plugins.decide(tool_name, input, cancellation),
        )
    }
}

fn combine_decisions(
    left: PreToolUseDecision,
    right: PreToolUseDecision,
) -> PreToolUseDecision {
    match (left, right) {
        (PreToolUseDecision::Deny, _) | (_, PreToolUseDecision::Deny) => {
            PreToolUseDecision::Deny
        }
        (PreToolUseDecision::Ask, _) | (_, PreToolUseDecision::Ask) => {
            PreToolUseDecision::Ask
        }
        _ => PreToolUseDecision::Allow,
    }
}

impl PreToolUseHooks for PreToolUseRunner {
    fn decide(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        cancellation: CancellationSignal<'_>,
    ) -> PreToolUseDecision {
        if self.commands.is_empty() {
            return PreToolUseDecision::Allow;
        }
        let Ok(payload) =
            serde_json::to_vec(&json!({"tool": tool_name, "input": input}))
        else {
            return PreToolUseDecision::Deny;
        };
        self.evaluate_one(&payload, cancellation)
            .unwrap_or(PreToolUseDecision::Deny)
    }
}

fn run_command(
    program: &str,
    args: &[String],
    workspace_root: &Path,
    payload: &[u8],
    cancellation: CancellationSignal<'_>,
) -> Option<PreToolUseDecision> {
    let limits = CommandLimits::new(
        HOOK_TIMEOUT_MS,
        HOOK_STDOUT_MAX_BYTES,
        HOOK_STDERR_MAX_BYTES,
    )
    .ok()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let input = payload.to_vec();
    let writer = std::thread::Builder::new()
        .name("siralos-hook-stdin".to_owned())
        .spawn(move || {
            let _ = stdin.write_all(&input);
        });
    if writer.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let run = supervise_child(&mut child, &limits, cancellation).ok()?;
    if run.timed_out
        || run.cancelled
        || run.stdout_truncated
        || run.stderr_truncated
        || run.status_code != Some(0)
    {
        return None;
    }
    parse_decision(&run.stdout)
}

fn parse_decision(stdout: &[u8]) -> Option<PreToolUseDecision> {
    match std::str::from_utf8(stdout).ok()?.trim() {
        "allow" => Some(PreToolUseDecision::Allow),
        "ask" => Some(PreToolUseDecision::Ask),
        "deny" => Some(PreToolUseDecision::Deny),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{PreToolUseRunner, parse_decision};
    use crate::config::{PreToolUseHook, UserHooks};
    use siralos_core::provider::CancellationToken;
    use siralos_core::tool::{PreToolUseDecision, PreToolUseHooks};

    fn shell(script: &str) -> PreToolUseHook {
        #[cfg(windows)]
        let argv = vec!["cmd".to_owned(), "/C".to_owned(), script.to_owned()];
        #[cfg(not(windows))]
        let argv = vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()];
        PreToolUseHook { argv }
    }

    fn runner(scripts: &[&str]) -> PreToolUseRunner {
        PreToolUseRunner::from_config(
            &UserHooks {
                pre_tool_use: scripts.iter().map(|s| shell(s)).collect(),
            },
            &std::env::temp_dir(),
        )
    }

    fn decide(runner: &PreToolUseRunner) -> PreToolUseDecision {
        let token = CancellationToken::new();
        runner.decide(
            "read",
            &serde_json::json!({"path": "a.txt"}),
            token.signal(),
        )
    }

    #[test]
    fn hook_output_is_closed_and_failures_deny() {
        assert_eq!(
            parse_decision(b"allow\n"),
            Some(PreToolUseDecision::Allow)
        );
        assert_eq!(
            parse_decision(b" ask \r\n"),
            Some(PreToolUseDecision::Ask)
        );
        assert_eq!(parse_decision(b"deny"), Some(PreToolUseDecision::Deny));
        assert_eq!(parse_decision(b"maybe\n"), None);
        assert_eq!(parse_decision(b"allow deny"), None);
        assert_eq!(
            decide(&runner(&["echo allow"])),
            PreToolUseDecision::Allow
        );
        assert_eq!(decide(&runner(&["echo ask"])), PreToolUseDecision::Ask);
        assert_eq!(decide(&runner(&["echo deny"])), PreToolUseDecision::Deny);
        assert_eq!(decide(&runner(&["echo maybe"])), PreToolUseDecision::Deny);
        assert_eq!(decide(&runner(&["exit 1"])), PreToolUseDecision::Deny);
        let missing = PreToolUseRunner::from_config(
            &UserHooks {
                pre_tool_use: vec![PreToolUseHook {
                    argv: vec![
                        "siralos-hook-program-that-does-not-exist".to_owned(),
                    ],
                }],
            },
            &std::env::temp_dir(),
        );
        assert_eq!(decide(&missing), PreToolUseDecision::Deny);
    }

    #[test]
    fn hook_chain_is_most_restrictive_and_contains_no_commands() {
        assert_eq!(
            decide(&runner(&["echo allow", "echo allow"])),
            PreToolUseDecision::Allow
        );
        assert_eq!(
            decide(&runner(&["echo allow", "echo ask"])),
            PreToolUseDecision::Ask
        );
        assert_eq!(
            decide(&runner(&["echo ask", "echo deny", "echo allow"])),
            PreToolUseDecision::Deny
        );
        let runner = runner(&["echo allow"]);
        assert_eq!(runner.command_count(), 1);
    }

    #[test]
    fn whitelist_chain_denies_file_tools_before_configured_hooks() {
        use super::WorkspacePreToolUse;
        use crate::workspace::access::WorkspaceAccess;
        let access = WorkspaceAccess::new();
        access.allow_read("src", true).expect("read entry");
        let chain = WorkspacePreToolUse::new(
            access,
            &UserHooks::default(),
            &std::env::temp_dir(),
        );
        let token = CancellationToken::new();
        assert_eq!(
            chain.decide(
                "read",
                &serde_json::json!({"path": "src/a.txt"}),
                token.signal()
            ),
            PreToolUseDecision::Allow
        );
        assert_eq!(
            chain.decide(
                "read",
                &serde_json::json!({"path": "docs/a.txt"}),
                token.signal()
            ),
            PreToolUseDecision::Deny
        );
        assert_eq!(
            chain.decide(
                "write",
                &serde_json::json!({"path": "src/a.txt"}),
                token.signal()
            ),
            PreToolUseDecision::Deny
        );
        assert_eq!(
            chain.decide("list", &serde_json::json!({}), token.signal()),
            PreToolUseDecision::Deny
        );
        assert_eq!(
            chain.decide(
                "bash",
                &serde_json::json!({"command": "echo hi"}),
                token.signal()
            ),
            PreToolUseDecision::Allow
        );
    }

    #[test]
    fn hook_decisions_combine_to_the_most_restrictive() {
        use super::combine_decisions;
        use siralos_core::tool::PreToolUseDecision::{Allow, Ask, Deny};
        assert_eq!(combine_decisions(Allow, Allow), Allow);
        assert_eq!(combine_decisions(Allow, Ask), Ask);
        assert_eq!(combine_decisions(Ask, Allow), Ask);
        assert_eq!(combine_decisions(Ask, Deny), Deny);
        assert_eq!(combine_decisions(Deny, Allow), Deny);
    }
}
