//! Headless frontend (`--print`): one prompt, one turn, no interactive surface.
//!
//! Headless composes the same session the interactive frontends compose and
//! drains exactly one turn through the shared `turn_runner` runner (with an
//! event observer in stream mode), so the paths cannot drift and the same event
//! and wall-time bounds apply.
//!
//! # Output modes
//!
//! Plain output is the sanitized answer text. `--json` is one final structured
//! record. `--stream` adds one bounded NDJSON record per accepted tool-loop
//! event, ending with a `final` record; it is mutually exclusive with `--json`.
//! Structured stdout is protocol-only and startup notices go to stderr.
//!
//! # Trust posture
//!
//! The completion is untrusted data. Printing it is *display*, not recording:
//! it goes to stdout through the terminal sanitizer (the repository single
//! output boundary) and is never written into host evidence, threads, digests,
//! or approval records. Provider and failure diagnostics go to stderr so
//! stdout stays scriptable.
//!
//! # Authority
//!
//! Headless grants none. The `ToolLoopEvent` set is closed and has no approval
//! variant, so a turn cannot ask for consent; the registered tools are the
//! read-only workspace surface. If an approval event is ever added, headless
//! must fail closed rather than read stdin for consent.

use std::io::Write;
use std::path::Path;

use crate::SessionStartup;
use crate::interactive::{
    InteractiveOptions, compose_session, render_startup_notices,
    safe_alias_for_display,
};
use crate::sanitize::{TerminalSanitizer, sanitize_for_display};
use crate::session_worker::WorkerSession;
use crate::turn_runner::{
    DEFAULT_TURN_TIMEOUT, MAX_ANSWER_BYTES, TurnOutcome, TurnRunError,
    bounded_failure, drive_turn, drive_turn_observed, json_optional_string,
    json_string,
};
use siralos_core::text::truncate_utf8_bytes;
use siralos_core::tool::ToolLoopEvent;

/// Maximum UTF-8 bytes of one bounded streamed metadata/string field.
const MAX_STREAM_STRING_BYTES: usize = 4 * 1024;
/// Maximum UTF-8 bytes of one sanitized text or reasoning chunk.
const MAX_STREAM_CHUNK_BYTES: usize = 8 * 1024;
/// Maximum UTF-8 bytes of one non-final streamed JSON line.
const MAX_STREAM_LINE_BYTES: usize = 32 * 1024;
/// Maximum raw reasoning bytes streamed for one turn.
const MAX_STREAM_REASONING_BYTES: usize = 64 * 1024;

/// The additive headless output modes. `--json` remains one final record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Text,
    Json,
    Stream,
}

impl OutputMode {
    fn protocol_only(self) -> bool {
        matches!(self, Self::Json | Self::Stream)
    }
}

/// Why a headless run did not complete successfully.
#[derive(Debug)]
pub enum HeadlessError {
    /// The session could not be composed.
    Composition(String),
    /// The prompt could not be sent, or the result could not be written.
    Prompt(String),
    /// The turn reported a failure.
    Turn(String),
    /// The turn was cancelled by an event or wall-time bound.
    Cancelled,
    /// The response did not reach a terminal state before the bounded
    /// quiesce window expired.
    Quiesce(String),
    /// Two finalizer observations failed. Both causes are retained instead of
    /// letting one erase the other: the turn's own failure and an output-write
    /// failure are independent observations.
    Finalization {
        /// The turn's own failure or cancellation.
        turn: Option<Box<HeadlessError>>,
        /// The output-write failure, when the rendered answer did not land.
        output: Option<Box<HeadlessError>>,
    },
}

impl std::fmt::Display for HeadlessError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::Composition(detail) => {
                write!(formatter, "headless composition: {detail}")
            }
            Self::Prompt(detail) => {
                write!(formatter, "headless prompt: {detail}")
            }
            Self::Turn(detail) => {
                write!(formatter, "headless turn failed: {detail}")
            }
            Self::Cancelled => {
                write!(formatter, "headless turn was cancelled")
            }
            Self::Quiesce(detail) => {
                write!(
                    formatter,
                    "headless response did not quiesce: {detail}"
                )
            }
            Self::Finalization { turn, output } => {
                let causes: Vec<String> = [turn, output]
                    .iter()
                    .filter_map(|cause| {
                        cause.as_ref().map(|cause| cause.to_string())
                    })
                    .collect();
                write!(
                    formatter,
                    "headless finalization failed: {}",
                    causes.join("; ")
                )
            }
        }
    }
}

impl std::error::Error for HeadlessError {}

/// Run one prompt and write the result to `out`.
///
/// The answer or record is written *before* any failure is reported, so a
/// scripted caller can still parse the record when the turn failed and the
/// exit code is non-zero. `approval_audit_root` is the trusted root the
/// binary entry resolved once; composition installs exactly that value.
///
/// # Errors
///
/// Returns [`HeadlessError`] when the session cannot be composed, the prompt
/// cannot be sent, the turn reports a failure, the turn is cancelled, or
/// replay evidence cannot be persisted.
pub fn run_headless<W: Write>(
    prompt: &str,
    json: bool,
    workspace_root: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    out: &mut W,
) -> Result<(), HeadlessError> {
    run_headless_with_config(
        prompt,
        json,
        workspace_root,
        None,
        approval_audit_root,
        out,
    )
}

/// Headless run with startup approval and whitelist settings.
///
/// # Errors
///
/// Same failures as [`run_headless`].
pub fn run_headless_with_settings<W: Write>(
    prompt: &str,
    json: bool,
    workspace_root: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    startup: &SessionStartup,
    out: &mut W,
) -> Result<(), HeadlessError> {
    run_headless_with_config_and_startup(
        prompt,
        json,
        workspace_root,
        None,
        approval_audit_root,
        startup,
        out,
    )
}

/// Headless run with NDJSON event output and startup session settings.
///
/// Each accepted `ToolLoopEvent` becomes one bounded JSON line followed by a
/// final record. Startup notices go to stderr so stdout is protocol-only.
///
/// # Errors
///
/// Same failures as [`run_headless`], plus stream-write failures.
#[allow(clippy::too_many_arguments)]
pub fn run_headless_streaming_with_settings<W: Write>(
    prompt: &str,
    workspace_root: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    startup: &SessionStartup,
    out: &mut W,
) -> Result<(), HeadlessError> {
    run_headless_mode(
        prompt,
        OutputMode::Stream,
        workspace_root,
        None,
        approval_audit_root,
        startup,
        out,
    )
}

/// The same run under an explicit trusted configuration.
///
/// The binary entry resolves the default user configuration itself; this seam
/// lets a caller (and the suite) name the configuration the run must use
/// without reading the developer's real file.
///
/// # Errors
///
/// Same failures as [`run_headless`].
pub fn run_headless_with_config<W: Write>(
    prompt: &str,
    json: bool,
    workspace_root: Option<&Path>,
    config_path: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    out: &mut W,
) -> Result<(), HeadlessError> {
    run_headless_with_config_and_startup(
        prompt,
        json,
        workspace_root,
        config_path,
        approval_audit_root,
        &SessionStartup::default(),
        out,
    )
}

fn run_headless_with_config_and_startup<W: Write>(
    prompt: &str,
    json: bool,
    workspace_root: Option<&Path>,
    config_path: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    startup: &SessionStartup,
    out: &mut W,
) -> Result<(), HeadlessError> {
    let mode = if json { OutputMode::Json } else { OutputMode::Text };
    run_headless_mode(
        prompt,
        mode,
        workspace_root,
        config_path,
        approval_audit_root,
        startup,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_headless_mode<W: Write>(
    prompt: &str,
    mode: OutputMode,
    workspace_root: Option<&Path>,
    config_path: Option<&Path>,
    approval_audit_root: Option<std::path::PathBuf>,
    startup: &SessionStartup,
    out: &mut W,
) -> Result<(), HeadlessError> {
    compose_session(
        InteractiveOptions {
            config_path,
            workspace_root,
            approval_mode: startup.approval_mode,
            permission_mode: startup.permission_mode,
            read_whitelist: &startup.read_whitelist,
            write_whitelist: &startup.write_whitelist,
            enabled_local_plugins: &startup.enabled_local_plugins,
        },
        approval_audit_root,
        |mut session| {
            // Degraded-surface notices go to the owned writer through the
            // sanitizer before the turn runs (headless dispatches tools, so a
            // read-only degradation is material to the outcome). Protocol
            // modes keep stdout machine-only, so those notices go to stderr.
            let notices = render_startup_notices(&session.startup_notices);
            if let Err(error) = write_startup_notices(
                &notices,
                mode.protocol_only(),
                out,
                &mut std::io::stderr(),
            ) {
                return Err(HeadlessError::Prompt(error.to_string()));
            }
            let status = session.status();
            let provider = status
                .provider
                .clone()
                .unwrap_or_else(|| "(unconfigured)".to_owned());
            let model = status.model.clone();
            if mode == OutputMode::Stream {
                let mut stream =
                    StreamWriter::new(out, &provider, model.as_deref());
                let mut stream_error: Option<std::io::Error> = None;
                let turn_result = {
                    let mut observe =
                        |event: &ToolLoopEvent| match stream.observe(event) {
                            Ok(()) => true,
                            Err(error) => {
                                stream_error = Some(error);
                                false
                            }
                        };
                    drive_turn_observed(
                        &mut session,
                        prompt,
                        DEFAULT_TURN_TIMEOUT,
                        &mut observe,
                    )
                };
                if let Some(error) = stream_error {
                    // The output failure caused the observer stop. Keep an
                    // independent drain/quiesce failure when the runner also
                    // reports one; its induced cancellation is not a second
                    // user-visible failure.
                    let turn_error = match turn_result {
                        Err(error) => Some(map_turn_error(error)),
                        Ok(_) => None,
                    };
                    return final_causes(
                        turn_error,
                        Some(HeadlessError::Prompt(error.to_string())),
                    );
                }
                let turn = match turn_result {
                    Ok(turn) => turn,
                    Err(error) => {
                        let turn_error = map_turn_error(error);
                        let failure = bounded_failure(&turn_error.to_string());
                        if let Err(write_error) =
                            stream.finish_failure(&failure)
                        {
                            let output_error =
                                HeadlessError::Prompt(write_error.to_string());
                            return final_causes(
                                Some(turn_error),
                                Some(output_error),
                            );
                        }
                        return final_causes(Some(turn_error), None);
                    }
                };
                let turn_error = turn_error_for(&turn);
                if let Err(error) = stream.finish(&turn) {
                    let output_error =
                        HeadlessError::Prompt(error.to_string());
                    return final_causes(turn_error, Some(output_error));
                }
                return final_causes(turn_error, None);
            }
            // The turn and the finalizer are independent observations; preserve
            // both causes if either side failed.
            let turn_result =
                drive_turn(&mut session, prompt, DEFAULT_TURN_TIMEOUT);
            let turn = match turn_result {
                Ok(turn) => turn,
                Err(error) => {
                    let turn_error = map_turn_error(error);
                    return final_causes(Some(turn_error), None);
                }
            };
            // The turn's OWN outcome is read before anything else can fail. A broken
            // output stream must not erase "the turn failed" -- the two are
            // independent observations and both are reported.
            let turn_error = turn_error_for(&turn);

            let answer = sanitize_for_display(&turn.answer);
            let rendered = if mode == OutputMode::Json {
                record(&provider, model.as_deref(), &answer, &turn)
            } else {
                format!("{answer}\n")
            };
            if let Err(error) =
                out.write_all(rendered.as_bytes()).and_then(|()| out.flush())
            {
                let output_error = HeadlessError::Prompt(error.to_string());
                return final_causes(turn_error, Some(output_error));
            }

            final_causes(turn_error, None)
        },
    )
    .map_err(|error| HeadlessError::Composition(error.to_string()))
    .and_then(std::convert::identity)
}

/// Map a finished turn outcome to its headless error observation.
fn turn_error_for(turn: &TurnOutcome) -> Option<HeadlessError> {
    if let Some(failure) = &turn.failure {
        Some(HeadlessError::Turn(bounded_failure(failure)))
    } else if turn.cancelled {
        Some(HeadlessError::Cancelled)
    } else {
        None
    }
}

/// Append a bounded, terminal-sanitized metadata field.
fn bounded_stream_text(value: &str) -> String {
    let safe = sanitize_for_display(value);
    if safe.len() <= MAX_STREAM_STRING_BYTES {
        return safe;
    }
    let mut bounded =
        truncate_utf8_bytes(&safe, MAX_STREAM_STRING_BYTES.saturating_sub(3));
    bounded.push_str("...");
    bounded
}

/// Longest valid UTF-8 prefix no longer than `limit` bytes.
fn stream_chunk_end(text: &str, limit: usize) -> usize {
    let mut end = text.len().min(limit);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// NDJSON writer for one streamed headless turn.
struct StreamWriter<'a, W: Write> {
    out: &'a mut W,
    provider: String,
    model: Option<String>,
    text_sanitizer: TerminalSanitizer,
    reasoning_sanitizer: TerminalSanitizer,
    text_raw_seen: usize,
    reasoning_raw_seen: usize,
    text_done: bool,
    reasoning_done: bool,
    answer_truncated_notified: bool,
    reasoning_truncated_notified: bool,
}

impl<'a, W: Write> StreamWriter<'a, W> {
    fn new(out: &'a mut W, provider: &str, model: Option<&str>) -> Self {
        Self {
            out,
            provider: safe_alias_for_display(provider),
            model: model.map(safe_alias_for_display),
            text_sanitizer: TerminalSanitizer::new(),
            reasoning_sanitizer: TerminalSanitizer::new(),
            text_raw_seen: 0,
            reasoning_raw_seen: 0,
            text_done: false,
            reasoning_done: false,
            answer_truncated_notified: false,
            reasoning_truncated_notified: false,
        }
    }

    fn write_event(&mut self, line: &str) -> std::io::Result<()> {
        if line.len() > MAX_STREAM_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "headless stream event exceeds the line bound",
            ));
        }
        self.out.write_all(line.as_bytes())?;
        self.out.write_all(b"\n")?;
        self.out.flush()
    }

    fn write_kind(&mut self, kind: &str) -> std::io::Result<()> {
        let line = format!("{{\"type\":\"{kind}\"}}");
        self.write_event(&line)
    }

    fn write_strings_event(
        &mut self,
        kind: &str,
        fields: &[(&str, &str)],
    ) -> std::io::Result<()> {
        let mut line = format!("{{\"type\":\"{kind}\"");
        for (name, value) in fields {
            let bounded = bounded_stream_text(value);
            line.push_str(&format!(",\"{name}\":{}", json_string(&bounded)));
        }
        line.push('}');
        self.write_event(&line)
    }

    fn write_chunks(&mut self, kind: &str, text: &str) -> std::io::Result<()> {
        let mut rest = text;
        while !rest.is_empty() {
            let end = stream_chunk_end(rest, MAX_STREAM_CHUNK_BYTES);
            let chunk = &rest[..end];
            let line = format!(
                "{{\"type\":\"{kind}\",\"text\":{}}}",
                json_string(chunk)
            );
            self.write_event(&line)?;
            rest = &rest[end..];
        }
        Ok(())
    }

    fn observe_text(&mut self, text: &str) -> std::io::Result<()> {
        if self.text_done || text.is_empty() {
            return Ok(());
        }
        let remaining = MAX_ANSWER_BYTES.saturating_sub(self.text_raw_seen);
        let (chunk, overflow) = if text.len() > remaining {
            (truncate_utf8_bytes(text, remaining), true)
        } else {
            (text.to_owned(), false)
        };
        self.text_raw_seen = self.text_raw_seen.saturating_add(chunk.len());
        let safe = self.text_sanitizer.push(&chunk);
        self.write_chunks("text_delta", &safe)?;
        if overflow {
            self.text_done = true;
            if !self.answer_truncated_notified {
                self.answer_truncated_notified = true;
                self.write_kind("answer_truncated")?;
            }
        }
        Ok(())
    }

    fn observe_reasoning(&mut self, text: &str) -> std::io::Result<()> {
        if self.reasoning_done || text.is_empty() {
            return Ok(());
        }
        let remaining =
            MAX_STREAM_REASONING_BYTES.saturating_sub(self.reasoning_raw_seen);
        let (chunk, overflow) = if text.len() > remaining {
            (truncate_utf8_bytes(text, remaining), true)
        } else {
            (text.to_owned(), false)
        };
        self.reasoning_raw_seen =
            self.reasoning_raw_seen.saturating_add(chunk.len());
        let safe = self.reasoning_sanitizer.push(&chunk);
        self.write_chunks("reasoning_delta", &safe)?;
        if overflow {
            self.reasoning_done = true;
            if !self.reasoning_truncated_notified {
                self.reasoning_truncated_notified = true;
                self.write_kind("reasoning_truncated")?;
            }
        }
        Ok(())
    }

    fn observe(&mut self, event: &ToolLoopEvent) -> std::io::Result<()> {
        match event {
            ToolLoopEvent::ResponseStarted => {
                self.write_kind("response_started")
            }
            ToolLoopEvent::TextDelta { text } => self.observe_text(text),
            ToolLoopEvent::ProviderPending => {
                self.write_kind("provider_pending")
            }
            ToolLoopEvent::ReasoningDelta { text } => {
                self.observe_reasoning(text)
            }
            ToolLoopEvent::ResponseCompleted => {
                self.write_kind("response_completed")
            }
            ToolLoopEvent::ResponseCancelled => {
                self.write_kind("response_cancelled")
            }
            ToolLoopEvent::ResponseFailed { message } => self
                .write_strings_event(
                    "response_failed",
                    &[("message", message)],
                ),
            ToolLoopEvent::ToolStarted {
                call_id,
                tool_name,
                display_input,
            } => {
                let display = String::from_utf16_lossy(display_input.units());
                self.write_strings_event(
                    "tool_started",
                    &[
                        ("callId", call_id),
                        ("toolName", tool_name),
                        ("displayInput", &display),
                    ],
                )
            }
            ToolLoopEvent::ToolCompleted { call_id, tool_name, summary } => {
                self.write_strings_event(
                    "tool_completed",
                    &[
                        ("callId", call_id),
                        ("toolName", tool_name),
                        ("summary", summary),
                    ],
                )
            }
            ToolLoopEvent::ToolFailed { call_id, tool_name, message } => self
                .write_strings_event(
                    "tool_failed",
                    &[
                        ("callId", call_id),
                        ("toolName", tool_name),
                        ("message", message),
                    ],
                ),
            ToolLoopEvent::ToolCancelled { call_id, tool_name } => self
                .write_strings_event(
                    "tool_cancelled",
                    &[("callId", call_id), ("toolName", tool_name)],
                ),
            ToolLoopEvent::ContextPressure {
                state,
                estimated_tokens,
                working_maximum,
            } => {
                let state = bounded_stream_text(state);
                let line = format!(
                    "{{\"type\":\"context_pressure\",\"state\":{},\"estimatedTokens\":{estimated_tokens},\"workingMaximum\":{working_maximum}}}",
                    json_string(&state)
                );
                self.write_event(&line)
            }
        }
    }

    fn write_final(
        &mut self,
        answer: &str,
        failure: Option<&str>,
        tool_rounds: usize,
        cancelled: bool,
        answer_truncated: bool,
    ) -> std::io::Result<()> {
        let line = format!(
            "{{\"type\":\"final\",\"provider\":{},\"model\":{},\"answer\":{},\"toolRounds\":{tool_rounds},\"cancelled\":{cancelled},\"failure\":{},\"answerTruncated\":{answer_truncated}}}",
            json_string(&self.provider),
            json_optional_string(self.model.as_deref()),
            json_string(answer),
            json_optional_string(failure),
        );
        self.out.write_all(line.as_bytes())?;
        self.out.write_all(b"\n")?;
        self.out.flush()
    }

    fn finish(&mut self, turn: &TurnOutcome) -> std::io::Result<()> {
        let answer = sanitize_for_display(&turn.answer);
        let failure = turn.failure.as_deref().map(bounded_failure);
        self.write_final(
            &answer,
            failure.as_deref(),
            turn.tool_rounds,
            turn.cancelled,
            turn.answer_truncated,
        )
    }

    fn finish_failure(&mut self, failure: &str) -> std::io::Result<()> {
        self.write_final("", Some(failure), 0, false, false)
    }
}

/// Structured stdout is protocol-only, so JSON and stream modes send notices
/// to stderr; plain text keeps them on stdout ahead of the answer.
fn write_startup_notices<W: Write>(
    notices: &str,
    protocol_only: bool,
    out: &mut W,
    err: &mut dyn Write,
) -> std::io::Result<()> {
    if protocol_only {
        err.write_all(notices.as_bytes())
    } else {
        out.write_all(notices.as_bytes())
    }
}

/// Collect the finalizer's failed observations, flattening one cause to itself
/// and two or more to the variant that keeps all of them.
fn final_causes(
    turn: Option<HeadlessError>,
    output: Option<HeadlessError>,
) -> Result<(), HeadlessError> {
    match (turn, output) {
        (None, None) => Ok(()),
        (Some(error), None) => Err(error),
        (None, Some(error)) => Err(error),
        (turn, output) => Err(HeadlessError::Finalization {
            turn: turn.map(Box::new),
            output: output.map(Box::new),
        }),
    }
}

/// Map the turn runner's typed error into the headless contract.
fn map_turn_error(error: TurnRunError) -> HeadlessError {
    match error {
        TurnRunError::Prompt(detail) => HeadlessError::Prompt(detail),
        TurnRunError::Quiesce(detail) => HeadlessError::Quiesce(detail),
    }
}

/// Render the one headless record.
///
/// Hand-written because the CLI has no JSON dependency in every build, and the
/// helpers above are the repository reviewed escapers. Deliberately absent:
/// endpoint, credential,
/// environment references, and any workspace path, so the record stays safe to
/// paste into a report or a log.
fn record(
    provider: &str,
    model: Option<&str>,
    answer: &str,
    turn: &TurnOutcome,
) -> String {
    let failure = turn.failure.as_deref().map(bounded_failure);
    let mut out = String::new();
    let model_label = model.map(safe_alias_for_display);
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"provider\": {},\n",
        json_string(&safe_alias_for_display(provider))
    ));
    out.push_str(&format!(
        "  \"model\": {},\n",
        json_optional_string(model_label.as_deref())
    ));
    out.push_str(&format!("  \"answer\": {},\n", json_string(answer)));
    out.push_str(&format!("  \"toolRounds\": {},\n", turn.tool_rounds));
    out.push_str(&format!("  \"cancelled\": {},\n", turn.cancelled));
    out.push_str(&format!(
        "  \"failure\": {}\n",
        json_optional_string(failure.as_deref())
    ));
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::{HeadlessError, final_causes, run_headless_with_config};
    use siralos_core::tool::ToolLoopEvent;
    use std::path::{Path, PathBuf};

    /// A workspace whose trusted route selects the deterministic fake
    /// provider. The workspace document itself declares nothing: S3.3 refuses
    /// any `[profile]` table, so the fixture carries an empty document.
    fn workspace(label: &str) -> PathBuf {
        let root = std::env::temp_dir()
            .join(format!("siralos-headless-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".siralos"))
            .expect("temp workspace");
        std::fs::write(root.join("siralos.toml"), "").expect("document");
        // S3.1: the route is trusted user configuration, beside the workspace.
        std::fs::write(
            root.join(".test-user-config.json"),
            "{\"provider\":{\"provider\":\"deterministic-fake\",\"model\":\"echo\"}}",
        )
        .expect("route config");
        root
    }

    /// The same workspace with invalid project guidance, so composition
    /// reports a startup notice.
    fn notified_workspace(label: &str) -> PathBuf {
        let root = workspace(label);
        std::fs::write(root.join("AGENTS.md"), [0xff_u8, 0xfe])
            .expect("notice");
        root
    }

    fn run(
        root: &Path,
        prompt: &str,
        json: bool,
    ) -> (Result<(), HeadlessError>, String) {
        let mut out = Vec::new();
        let result = run_headless_with_config(
            prompt,
            json,
            Some(root),
            Some(&root.join(".test-user-config.json")),
            Some(root.join(".test-approval-audit")),
            &mut out,
        );
        (result, String::from_utf8(out).expect("utf-8 output"))
    }

    fn run_stream(
        root: &Path,
        prompt: &str,
    ) -> (Result<(), HeadlessError>, String) {
        let mut out = Vec::new();
        let result = super::run_headless_mode(
            prompt,
            super::OutputMode::Stream,
            Some(root),
            Some(&root.join(".test-user-config.json")),
            Some(root.join(".test-approval-audit")),
            &crate::SessionStartup::default(),
            &mut out,
        );
        (result, String::from_utf8(out).expect("utf-8 output"))
    }

    #[test]
    fn prints_the_deterministic_echo() {
        let root = workspace("echo");
        let (result, out) = run(&root, "hello", false);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(out, "Siralos received: hello\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn slash_skill_text_is_sent_as_an_ordinary_prompt() {
        let root = workspace("slash-skill-verbatim");
        let (result, out) = run(&root, "/skill alpha do it", false);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(out, "Siralos received: /skill alpha do it\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_prompts_keep_their_leading_text_exactly() {
        let root = workspace("leading-ordinary");
        let (result, out) = run(&root, "   hello", false);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(out, "Siralos received:    hello\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn json_mode_keeps_stdout_to_one_record_and_sends_notices_to_stderr() {
        let root = notified_workspace("json-notices");
        let (plain, plain_out) = run(&root, "hello", false);
        assert!(plain.is_ok(), "{plain:?}");
        assert!(
            plain_out.contains("AGENTS.md not applied"),
            "the fixture must produce a startup notice: {plain_out}"
        );

        let (result, out) = run(&root, "hello", true);
        assert!(result.is_ok(), "{result:?}");
        let value: serde_json::Value =
            serde_json::from_str(&out).expect("stdout is exactly one record");
        assert_eq!(
            value["answer"],
            serde_json::json!("Siralos received: hello")
        );
        assert!(!out.contains("AGENTS.md not applied"), "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn startup_notices_route_by_output_mode() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        super::write_startup_notices(
            "notice\n",
            true,
            &mut stdout,
            &mut stderr,
        )
        .expect("json route");
        assert!(stdout.is_empty(), "json stdout must stay record-only");
        assert_eq!(stderr, b"notice\n");

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        super::write_startup_notices(
            "notice\n",
            false,
            &mut stdout,
            &mut stderr,
        )
        .expect("plain route");
        assert_eq!(stdout, b"notice\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn the_fake_provider_reads_through_the_live_read_tool() {
        // b6cd944 regression: the fake proposed `workspace.read`, which the
        // live registry no longer projects, so the read scenario silently
        // degraded to the echo with zero tool rounds. The fake must select the
        // name the request actually projects.
        let root = workspace("live-read");
        std::fs::write(root.join("README.md"), "# Siralos\n").expect("readme");
        let (result, out) = run(&root, "read README.md", true);
        assert!(result.is_ok(), "{result:?}");
        let value: serde_json::Value =
            serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["toolRounds"], serde_json::json!(1), "{out}");
        assert_eq!(
            value["answer"],
            serde_json::json!("Siralos read README.md."),
            "{out}"
        );
        assert!(value["failure"].is_null(), "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_malformed_workspace_document_blocks_the_turn() {
        let root = workspace("malformed-document");
        std::fs::write(
            root.join("siralos.toml"),
            "[modules.example\npath = \"modules/example\"\n",
        )
        .expect("malformed document");
        let (result, out) = run(&root, "hello", false);
        let error = result
            .expect_err("malformed document must fail startup")
            .to_string();
        assert!(error.contains("workspace document refused"), "{error}");
        assert!(out.is_empty(), "no turn output after startup refusal: {out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_record_shape_is_pinned() {
        // A frozen public interface for 1.0: the exact field order, and no
        // `usage` field until usage capture exists end to end.
        let root = workspace("record");
        let (result, out) = run(&root, "hello", true);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            out,
            concat!(
                "{\n",
                "  \"provider\": \"deterministic-fake\",\n",
                "  \"model\": \"echo\",\n",
                "  \"answer\": \"Siralos received: hello\",\n",
                "  \"toolRounds\": 0,\n",
                "  \"cancelled\": false,\n",
                "  \"failure\": null\n",
                "}\n"
            )
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_record_parses_and_carries_no_sensitive_field() {
        let root = workspace("safe");
        let (result, out) = run(&root, "hello", true);
        assert!(result.is_ok(), "{result:?}");
        let value: serde_json::Value =
            serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["provider"], serde_json::json!("deterministic-fake"));
        assert_eq!(value["toolRounds"], serde_json::json!(0));
        assert_eq!(value["cancelled"], serde_json::json!(false));
        assert!(value["failure"].is_null());
        for needle in [
            root.to_string_lossy().to_string(),
            "credential".to_owned(),
            "endpoint".to_owned(),
            "env:".to_owned(),
            "usage".to_owned(),
        ] {
            assert!(!out.contains(&needle), "the record carries {needle}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_tool_scenario_reports_its_round() {
        let root = workspace("rounds");
        let (result, out) = run(&root, "list files", true);
        assert!(result.is_ok(), "{result:?}");
        let value: serde_json::Value =
            serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["toolRounds"], serde_json::json!(1));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_turn_that_asks_to_write_changes_nothing() {
        // Headless grants no authority: the registered surface is read-only,
        // and the fake provider only proposes list/read/search. A turn that
        // asks for a write must leave the workspace byte-identical.
        let root = workspace("no-authority");
        let before = directory_entries(&root);
        let (result, out) =
            run(&root, "write a file called escape.txt", false);
        assert!(result.is_ok(), "{result:?}");
        assert!(!out.is_empty(), "the turn produced no output");
        assert_eq!(
            directory_entries(&root),
            before,
            "a headless turn must not create workspace entries"
        );
        assert!(
            !root.join("escape.txt").exists(),
            "a headless turn wrote a file"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn finalization_preserves_turn_and_output_causes() {
        let result = final_causes(
            Some(HeadlessError::Quiesce("provider stayed active".to_owned())),
            Some(HeadlessError::Prompt("broken pipe".to_owned())),
        );
        match result {
            Err(HeadlessError::Finalization { turn, output }) => {
                assert!(matches!(*turn.unwrap(), HeadlessError::Quiesce(_)));
                assert!(matches!(*output.unwrap(), HeadlessError::Prompt(_)));
            }
            other => panic!("expected typed finalization, got {other:?}"),
        }
    }

    #[test]
    fn a_failed_output_write_does_not_erase_the_turn_failure() {
        // Two independent observations failed: the turn reported a failure and
        // the answer could not be written. The caller must see both.
        let result = final_causes(
            Some(HeadlessError::Turn("provider refused".to_owned())),
            Some(HeadlessError::Prompt("broken pipe".to_owned())),
        );
        match result {
            Err(HeadlessError::Finalization { turn, output }) => {
                assert!(matches!(*turn.unwrap(), HeadlessError::Turn(_)));
                assert!(matches!(*output.unwrap(), HeadlessError::Prompt(_)));
            }
            other => panic!("expected typed finalization, got {other:?}"),
        }
    }

    #[test]
    fn a_single_cause_stays_itself() {
        assert!(matches!(
            final_causes(None, Some(HeadlessError::Cancelled)),
            Err(HeadlessError::Cancelled)
        ));
        assert!(final_causes(None, None).is_ok());
    }

    #[test]
    fn a_write_failure_is_reported_alongside_the_turn_it_interrupted() {
        struct BrokenWriter;
        impl std::io::Write for BrokenWriter {
            fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("no space left"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let root = workspace("write-failure");
        let mut out = BrokenWriter;
        let result = run_headless_with_config(
            "hello",
            false,
            Some(&root),
            Some(&root.join(".test-user-config.json")),
            Some(root.join(".test-approval-audit")),
            &mut out,
        );
        assert!(result.is_err(), "a broken output stream must be reported");
        let rendered = result.unwrap_err().to_string();
        assert!(
            rendered.contains("headless prompt"),
            "the output cause must survive: {rendered}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stream_mode_emits_ndjson_events_and_a_final_record() {
        let root = workspace("stream");
        let (result, out) = run_stream(&root, "hello");
        assert!(result.is_ok(), "{result:?}");
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.len() >= 4, "expected event records: {out}");
        let values: Vec<serde_json::Value> = lines
            .iter()
            .map(|line| {
                serde_json::from_str(line).expect("one JSON object per line")
            })
            .collect();
        assert_eq!(values[0]["type"], "response_started");
        assert!(values.iter().any(|value| value["type"] == "text_delta"));
        assert!(
            values.iter().any(|value| value["type"] == "response_completed")
        );
        let streamed: String = values
            .iter()
            .filter(|value| value["type"] == "text_delta")
            .filter_map(|value| value["text"].as_str())
            .collect();
        assert_eq!(streamed, "Siralos received: hello");
        let final_record = values.last().expect("final record");
        assert_eq!(final_record["type"], "final");
        assert_eq!(final_record["provider"], "deterministic-fake");
        assert_eq!(final_record["model"], "echo");
        assert_eq!(final_record["answer"], streamed);
        assert_eq!(final_record["toolRounds"], 0);
        assert_eq!(final_record["cancelled"], false);
        assert!(final_record["failure"].is_null());
        assert_eq!(final_record["answerTruncated"], false);
        assert!(out.ends_with('\n'));
        for line in &lines[..lines.len() - 1] {
            assert!(line.len() <= super::MAX_STREAM_LINE_BYTES);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stream_mode_surfaces_tool_round_events() {
        let root = workspace("stream-tool");
        let (result, out) = run_stream(&root, "list files");
        assert!(result.is_ok(), "{result:?}");
        let values: Vec<serde_json::Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON line"))
            .collect();
        assert!(values.iter().any(|value| value["type"] == "tool_started"));
        assert!(values.iter().any(|value| value["type"] == "tool_completed"));
        let final_record = values.last().expect("final");
        assert_eq!(final_record["type"], "final");
        assert!(
            final_record["toolRounds"]
                .as_u64()
                .is_some_and(|rounds| rounds >= 1)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stream_mode_keeps_startup_notices_off_stdout() {
        let root = notified_workspace("stream-notices");
        let (result, out) = run_stream(&root, "hello");
        assert!(result.is_ok(), "{result:?}");
        for line in out.lines() {
            let value: serde_json::Value =
                serde_json::from_str(line).expect("protocol-only stdout");
            assert!(value["type"].is_string());
        }
        assert!(!out.contains("AGENTS.md not applied"), "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stream_writer_bounds_fields_chunks_reasoning_and_sanitizes_text() {
        let mut out = Vec::new();
        {
            let mut writer = super::StreamWriter::new(
                &mut out,
                "deterministic-fake",
                Some("echo"),
            );
            writer
                .observe(&ToolLoopEvent::ResponseStarted)
                .expect("response started");
            writer
                .observe(&ToolLoopEvent::TextDelta {
                    text: "\u{1b}[31mred\u{1b}[0m ".to_owned(),
                })
                .expect("first text");
            writer
                .observe(&ToolLoopEvent::TextDelta { text: "done".to_owned() })
                .expect("second text");
            writer
                .observe(&ToolLoopEvent::ReasoningDelta {
                    text: "r".repeat(super::MAX_STREAM_REASONING_BYTES + 10),
                })
                .expect("reasoning");
            writer
                .observe(&ToolLoopEvent::ToolStarted {
                    call_id: "c".repeat(20_000),
                    tool_name: "t".repeat(20_000),
                    display_input: siralos_core::tool::to_display_input(
                        "{\"path\":\"a\"}",
                    ),
                })
                .expect("tool started");
            writer
                .observe(&ToolLoopEvent::ContextPressure {
                    state: "\u{1b}[31mwarn".to_owned(),
                    estimated_tokens: 1,
                    working_maximum: 2,
                })
                .expect("pressure");
            writer
                .observe(&ToolLoopEvent::ResponseCompleted)
                .expect("completed");
            let turn = super::TurnOutcome {
                answer: "final answer".to_owned(),
                tool_rounds: 1,
                cancelled: false,
                answer_truncated: false,
                failure: None,
            };
            writer.finish(&turn).expect("final");
        }
        let text = String::from_utf8(out).expect("utf-8");
        assert!(!text.contains('\u{1b}'), "escapes must be sanitized");
        let lines: Vec<&str> = text.lines().collect();
        let values: Vec<serde_json::Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("JSON line"))
            .collect();
        let streamed: String = values
            .iter()
            .filter(|value| value["type"] == "text_delta")
            .filter_map(|value| value["text"].as_str())
            .collect();
        assert_eq!(streamed, "red done");
        assert!(
            values.iter().any(|value| value["type"] == "reasoning_truncated")
        );
        let reasoning_bytes: usize = values
            .iter()
            .filter(|value| value["type"] == "reasoning_delta")
            .filter_map(|value| value["text"].as_str())
            .map(str::len)
            .sum();
        assert!(reasoning_bytes <= super::MAX_STREAM_REASONING_BYTES);
        let tool = values
            .iter()
            .find(|value| value["type"] == "tool_started")
            .expect("tool event");
        let call_id = tool["callId"].as_str().expect("call id");
        assert!(call_id.len() <= super::MAX_STREAM_STRING_BYTES);
        assert!(call_id.ends_with("..."));
        assert!(
            tool["toolName"].as_str().expect("tool name").len()
                <= super::MAX_STREAM_STRING_BYTES
        );
        for line in &lines[..lines.len() - 1] {
            assert!(line.len() <= super::MAX_STREAM_LINE_BYTES);
        }
        assert_eq!(values.last().expect("final")["type"], "final");
    }

    #[test]
    fn stream_mode_reports_the_output_write_failure_without_cancellation_noise()
     {
        struct BrokenWriter;
        impl std::io::Write for BrokenWriter {
            fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("no space left"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let root = workspace("stream-write-failure");
        let mut out = BrokenWriter;
        let result = super::run_headless_mode(
            "hello",
            super::OutputMode::Stream,
            Some(&root),
            Some(&root.join(".test-user-config.json")),
            Some(root.join(".test-approval-audit")),
            &crate::SessionStartup::default(),
            &mut out,
        );
        let rendered = result.expect_err("broken output").to_string();
        assert!(rendered.contains("headless prompt"), "{rendered}");
        assert!(!rendered.contains("cancelled"), "{rendered}");
        let _ = std::fs::remove_dir_all(root);
    }

    fn directory_entries(root: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(root)
            .expect("workspace readable")
            .map(|entry| {
                entry.expect("entry").file_name().to_string_lossy().to_string()
            })
            .collect();
        entries.sort();
        entries
    }
}
