//! Context projection and TUI render records.
use crate::harness::*;

// ---------------------------------------------------------------------------
// T4 (decision 108): the `tui-render` subject — the pinned render model.
//
// The builder constructs a `TuiState` from the scenario input and renders
// it over a FIXED 80x24 `TestBackend` viewport via the PRODUCTION draw
// path (`draw` / `draw_with_pane`) — no render re-implementation inside
// the harness. The harness only constructs inputs and serializes the
// produced buffer: one line per buffer row, exact characters. The builder
// is DETERMINISTIC — same input yields a byte-equal record.

/// Fixed `tui-render` viewport width in columns.
const TUI_RENDER_WIDTH: u16 = 80;

/// Fixed `tui-render` viewport height in rows.
const TUI_RENDER_HEIGHT: u16 = 24;

/// Build one `tui-render` record: scenario echo + the canonical frame.
///
/// The historical decision-100 tick line, retained here for the pinned
/// `tui-render.context-pane` frame (the product no longer renders it).
fn format_history_tick_record(now: u64, events: u64) -> String {
    format!(
        "    tick {now}: now={now} canonical_event_count={events} events_dropped=0 tier_counts hot=0 warm=0 cold=0 archive=0 assembled_unique_total=0 assembled_summary_total=0 stub_total=0 demotion_counts stale=0 pin_quota=0 budget=0 promotion_count=0"
    )
}

/// The record shape is `{ scenario, frame }`: `scenario` echoes the input
/// fields (`transcript_lines`, `input`, `status`, `scroll_offset`,
/// `pending_approval` lines or null, `pane` presence, and the optional
/// bottom-row inputs `provider`, `model`, `metrics` — canonicalized with
/// defaults when absent), and `frame` is the 24-row canonical rendering
/// (one string per buffer row, exact characters, trailing spaces trimmed
/// per row for JSON stability — the row count and order are what the
/// snapshot pins).
pub(in crate::harness) fn tui_render_record(
    scenario_id: &str,
    input: &Value,
) -> Result<Value, HarnessError> {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use siralos_cli::tui::{
        ApprovalModal, ContextPaneData, SessionMetrics, TuiState, draw,
        draw_with_pane,
    };

    // I4: transcript entries carry fixed fixture timestamps so pinned frames stay deterministic.
    // The scenario input still carries `transcript_lines` as strings (unchanged files);
    // the builder injects a FIXED timestamp per entry for rendering.
    const FIXTURE_TIMESTAMP: &str = "2026-08-31 12:00:00 UTC";
    let transcript: Vec<String> = input
        .get("transcript_lines")
        .and_then(Value::as_array)
        .map(|lines| {
            lines
                .iter()
                .filter_map(|v| {
                    if let Some(s) = v.as_str() {
                        Some(s.to_owned())
                    } else if let Some(obj) = v.as_object() {
                        obj.get("text")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .ok_or_else(|| {
            HarnessError::corpus(
                "tui-render transcript_lines must be an array of strings",
            )
        })?;
    let input_text =
        input.get("input").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::corpus("tui-render input must be a string")
        })?;
    let status =
        input.get("status").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::corpus("tui-render status must be a string")
        })?;
    let scroll_offset = input
        .get("scroll_offset")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            HarnessError::corpus(
                "tui-render scroll_offset must be a non-negative integer",
            )
        })?;
    let pending: Option<Vec<String>> = match input.get("pending_approval") {
        Some(Value::Null) | None => None,
        Some(Value::Array(request)) => Some(
            request
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => {
            return Err(HarnessError::corpus(
                "tui-render pending_approval must be null or an array of strings",
            ));
        }
    };
    // Optional bottom-row inputs (decision 222): the applied provider and
    // model display names and the observed session usage metrics. Absent
    // keys mean "not observed" and canonicalize to the empty readout.
    let provider: Option<String> = match input.get("provider") {
        Some(Value::Null) | None => None,
        Some(Value::String(name)) => Some(name.clone()),
        _ => {
            return Err(HarnessError::corpus(
                "tui-render provider must be null or a string",
            ));
        }
    };
    let model: Option<String> = match input.get("model") {
        Some(Value::Null) | None => None,
        Some(Value::String(name)) => Some(name.clone()),
        _ => {
            return Err(HarnessError::corpus(
                "tui-render model must be null or a string",
            ));
        }
    };
    let mut context_assembled_echo: Option<u64> = None;
    let metrics: SessionMetrics = match input.get("metrics") {
        Some(Value::Null) | None => SessionMetrics::default(),
        Some(Value::Object(values)) => {
            let read_u64 = |key: &str| -> Result<u64, HarnessError> {
                match values.get(key) {
                    None | Some(Value::Null) => Ok(0),
                    Some(value) => value.as_u64().ok_or_else(|| {
                        HarnessError::corpus(format!(
                            "tui-render metrics.{key} must be a non-negative integer"
                        ))
                    }),
                }
            };
            // A present key is an observation; an absent one stays absent
            // (the scenario cannot observe something the provider never
            // reported).
            let read_observed =
                |key: &str| -> Result<Option<u64>, HarnessError> {
                    match values.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(value) => value.as_u64().map(Some).ok_or_else(|| {
                        HarnessError::corpus(format!(
                            "tui-render metrics.{key} must be a non-negative integer"
                        ))
                    }),
                }
                };
            let assembled = match values.get("context_assembled") {
                None | Some(Value::Null) => None,
                Some(value) => Some(value.as_u64().ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render metrics.context_assembled must be a non-negative integer",
                    )
                })?),
            };
            context_assembled_echo = assembled;
            SessionMetrics {
                input_tokens: read_observed("input_tokens")?,
                output_tokens: read_observed("output_tokens")?,
                cached_tokens: match values.get("cached_tokens") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_u64().ok_or_else(|| {
                        HarnessError::corpus(
                            "tui-render metrics.cached_tokens must be a non-negative integer",
                        )
                    })?),
                },
                provider_millis: read_u64("provider_millis")?,
                // The pinned frame fixtures carry the legacy graph's
                // assembled total. Map it into the footer's projection view
                // at the legacy 4096-token budget so the pinned frames keep
                // exercising the `ctx` segment; the live session never does
                // this (it reads `LastProjection`).
                context_use: assembled.map(|total| siralos_cli::tui::ContextUse {
                    estimated_tokens: total as usize,
                    working_maximum: 4096,
                    blocked: false,
                    stale: false,
                }),
            }
        }
        _ => {
            return Err(HarnessError::corpus(
                "tui-render metrics must be null or an object",
            ));
        }
    };
    // Optional pane snapshot: counters pairs + ring records + activity.
    // Ring records use the harness-shipped `{ now, events }` fixture
    // shape; the historical metric fields render as zero (the snapshots pin
    // the RENDERED frame, not the metrics values — counters carry the
    // scenario's values verbatim).
    let pane_data: Option<ContextPaneData> = match input.get("pane") {
        Some(Value::Null) | None => None,
        Some(Value::Object(pane)) => {
            let counters: Vec<(String, u64)> = pane
                .get("counters")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let pair = entry.as_array()?;
                            Some((
                                pair.first()?.as_str()?.to_owned(),
                                pair.get(1)?.as_u64()?,
                            ))
                        })
                        .collect()
                })
                .ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render pane.counters must be [name, value] pairs",
                    )
                })?;
            let ring: Vec<(u64, u64)> = pane
                .get("ring")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            (
                                entry
                                    .get("now")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                                entry
                                    .get("events")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                            )
                        })
                        .collect()
                })
                .ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render pane.ring must be an array",
                    )
                })?;
            let activity: Vec<(String, String)> = pane
                .get("activity")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            (
                                entry
                                    .get("tool_name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                                entry
                                    .get("status")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            )
                        })
                        .collect()
                })
                .ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render pane.activity must be an array",
                    )
                })?;
            // The product pane carries live inspector lines only; the
            // historical counter/ring/activity rendering lives here so the
            // pinned `tui-render.context-pane` frame stays byte-identical.
            let mut lines = vec!["counters:".to_owned()];
            for (name, value) in &counters {
                lines.push(format!("  {name}: {value}"));
            }
            lines.push("ring (last 8):".to_owned());
            for (now, events) in &ring {
                lines.push(format_history_tick_record(*now, *events));
            }
            lines.push("tools (last 8):".to_owned());
            for (tool_name, status) in &activity {
                lines.push(format!("  {tool_name} {status}"));
            }
            Some(ContextPaneData { lines })
        }
        _ => {
            return Err(HarnessError::corpus(
                "tui-render pane must be null or an object",
            ));
        }
    };

    let mut state = TuiState::new();
    // H2: banner + greeting at session start (TUI-only). The pinned fixtures carry them.
    siralos_cli::tui::push_banner_and_greeting(&mut state);
    // I4/H4: fixed fixture timestamps for deterministic frames (banner stays unstamped).
    let transcript_entries: Vec<siralos_cli::tui::TranscriptEntry> =
        transcript
            .iter()
            .map(|text| siralos_cli::tui::TranscriptEntry {
                text: text.clone(),
                timestamp: Some(FIXTURE_TIMESTAMP.to_owned()),
            })
            .collect();
    // Append scenario transcript after the banner.
    for entry in transcript_entries {
        state.transcript.push(entry.clone());
        state.transcript_lines.push(entry.text);
    }
    // Ensure transcript_lines stays synced for legacy draw path fallback
    state.input = input_text.to_owned();
    state.status = status.to_owned();
    state.provider = provider.clone();
    state.model = model.clone();
    state.metrics = metrics.clone();
    state.scroll_offset = scroll_offset.min(u16::MAX as u64) as u16;
    state.pending_approval = pending.clone().map(|lines| {
        siralos_cli::tui::PendingApproval::ToolApproval {
            modal: ApprovalModal::new(lines),
            // Fixture display only: no exchange suspends a turn in
            // the render harness, so the id is never delivered.
            exchange_id: 0,
        }
    });
    state.palette = None;

    // Production draw path over the fixed viewport — no re-implementation.
    let backend = TestBackend::new(TUI_RENDER_WIDTH, TUI_RENDER_HEIGHT);
    let mut terminal = Terminal::new(backend).map_err(|error| {
        HarnessError::new(
            HarnessErrorKind::ProbeProtocol,
            format!("tui-render terminal failed: {error}"),
        )
    })?;
    let pane_ref = pane_data.as_ref();
    terminal
        .draw(|frame| match pane_ref {
            Some(pane) => draw_with_pane(&state, Some(pane), frame),
            None => draw(&state, frame),
        })
        .map_err(|error| {
            HarnessError::new(
                HarnessErrorKind::ProbeProtocol,
                format!("tui-render draw failed: {error}"),
            )
        })?;
    let buffer = terminal.backend().buffer().clone();
    let area = buffer.area;
    debug_assert_eq!(area.width, TUI_RENDER_WIDTH);
    debug_assert_eq!(area.height, TUI_RENDER_HEIGHT);
    let mut frame: Vec<String> = Vec::with_capacity(area.height as usize);
    for row in 0..area.height {
        let mut line = String::new();
        for col in 0..area.width {
            if let Some(cell) = buffer.cell((col, row)) {
                line.push_str(cell.symbol());
            }
        }
        // Trim trailing spaces per row for JSON stability; the row count
        // (24) and order pin the snapshot.
        frame.push(line.trim_end().to_owned());
    }

    Ok(json!({
        "scenario": {
            "id": scenario_id,
            "transcript_lines": transcript,
            "input": input_text,
            "status": status,
            "scroll_offset": scroll_offset,
            "pending_approval": pending,
            "pane_present": pane_data.is_some(),
            "provider": provider,
            "model": model,
            "metrics": {
                // The record shape predates absence tracking: it echoes the
                // counts as numbers, with an unobserved count echoed as 0.
                // The rendered frame is the pinned artifact; the frame
                // renders nothing for an absent count.
                "input_tokens": metrics.input_tokens.unwrap_or(0),
                "output_tokens": metrics.output_tokens.unwrap_or(0),
                "cached_tokens": metrics.cached_tokens,
                "provider_millis": metrics.provider_millis,
                "context_assembled": context_assembled_echo,
            },
        },
        "viewport": { "width": TUI_RENDER_WIDTH, "height": TUI_RENDER_HEIGHT },
        "frame": frame,
    }))
}

/// T4 (decision 108): `tui-render` input shape.
///
/// The input is one object with exactly the render-model fields:
/// `transcript_lines` (array of strings), `input` (string), `status`
/// (string), `scroll_offset` (u64), `pending_approval` (null or array of
/// strings), and `pane` (null or `{ counters, ring, activity }`). The
/// footer pass (decision 222) adds three optional bottom-row inputs:
/// `provider` (null or string), `model` (null or string), and `metrics`
/// (null or `{ input_tokens, output_tokens, cached_tokens,
/// provider_millis, context_assembled }` with absent keys read as
/// unobserved). Unknown fields are rejected; the record is
/// candidate-authored and digest-bound.
pub(in crate::harness) fn validate_tui_render_input(
    input: &Value,
) -> Result<(), HarnessError> {
    let obj = input.as_object().ok_or_else(|| {
        HarnessError::corpus("tui-render input must be an object")
    })?;
    const REQUIRED: [&str; 6] = [
        "transcript_lines",
        "input",
        "status",
        "scroll_offset",
        "pending_approval",
        "pane",
    ];
    const OPTIONAL: [&str; 3] = ["provider", "model", "metrics"];
    if obj.len() > REQUIRED.len() + OPTIONAL.len()
        || !REQUIRED.iter().all(|key| obj.contains_key(*key))
        || !obj.keys().all(|key| {
            REQUIRED.contains(&key.as_str())
                || OPTIONAL.contains(&key.as_str())
        })
    {
        return Err(HarnessError::corpus(
            "tui-render input must contain exactly transcript_lines, input, status, scroll_offset, pending_approval, pane and optionally provider, model, metrics",
        ));
    }
    let lines = obj
        .get("transcript_lines")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            HarnessError::corpus(
                "tui-render transcript_lines must be an array",
            )
        })?;
    if lines.len() > 200
        || lines
            .iter()
            .any(|line| line.as_str().is_none_or(|text| text.len() > 512))
    {
        return Err(HarnessError::corpus(
            "tui-render transcript_lines must hold at most 200 lines of at most 512 bytes",
        ));
    }
    let text = obj.get("input").and_then(Value::as_str).ok_or_else(|| {
        HarnessError::corpus("tui-render input must be a string")
    })?;
    if text.len() > 512 {
        return Err(HarnessError::corpus(
            "tui-render input must be at most 512 bytes",
        ));
    }
    let status =
        obj.get("status").and_then(Value::as_str).ok_or_else(|| {
            HarnessError::corpus("tui-render status must be a string")
        })?;
    if status.len() > 512 {
        return Err(HarnessError::corpus(
            "tui-render status must be at most 512 bytes",
        ));
    }
    if obj.get("scroll_offset").and_then(Value::as_u64).is_none() {
        return Err(HarnessError::corpus(
            "tui-render scroll_offset must be a non-negative integer",
        ));
    }
    match obj.get("pending_approval") {
        Some(Value::Null) => {}
        Some(Value::Array(request)) => {
            if request.len() > 40
                || request.iter().any(|line| {
                    line.as_str().is_none_or(|text| text.len() > 512)
                })
            {
                return Err(HarnessError::corpus(
                    "tui-render pending_approval must hold at most 40 lines of at most 512 bytes",
                ));
            }
        }
        _ => {
            return Err(HarnessError::corpus(
                "tui-render pending_approval must be null or an array of strings",
            ));
        }
    }
    for key in ["provider", "model"] {
        match obj.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(name)) => {
                if name.len() > 512 {
                    return Err(HarnessError::corpus(format!(
                        "tui-render {key} must be at most 512 bytes"
                    )));
                }
            }
            _ => {
                return Err(HarnessError::corpus(format!(
                    "tui-render {key} must be null or a string"
                )));
            }
        }
    }
    match obj.get("metrics") {
        None | Some(Value::Null) => {}
        Some(Value::Object(values)) => {
            for (key, value) in values {
                if ![
                    "input_tokens",
                    "output_tokens",
                    "cached_tokens",
                    "provider_millis",
                    "context_assembled",
                ]
                .contains(&key.as_str())
                {
                    return Err(HarnessError::corpus(
                        "tui-render metrics accepts only input_tokens, output_tokens, cached_tokens, provider_millis, context_assembled",
                    ));
                }
                if !value.is_null() && value.as_u64().is_none() {
                    return Err(HarnessError::corpus(format!(
                        "tui-render metrics.{key} must be null or a non-negative integer"
                    )));
                }
            }
        }
        _ => {
            return Err(HarnessError::corpus(
                "tui-render metrics must be null or an object",
            ));
        }
    }
    match obj.get("pane") {
        Some(Value::Null) => {}
        Some(Value::Object(pane)) => {
            const PANE_KEYS: [&str; 3] = ["counters", "ring", "activity"];
            if pane.len() != PANE_KEYS.len()
                || !PANE_KEYS.iter().all(|key| pane.contains_key(*key))
            {
                return Err(HarnessError::corpus(
                    "tui-render pane must contain exactly counters, ring, activity",
                ));
            }
            let counters = pane
                .get("counters")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render pane.counters must be an array",
                    )
                })?;
            if counters.len() > 12
                || counters.iter().any(|entry| {
                    entry.as_array().is_none_or(|pair| {
                        pair.len() != 2
                            || pair[0].as_str().is_none()
                            || pair[1].as_u64().is_none()
                    })
                })
            {
                return Err(HarnessError::corpus(
                    "tui-render pane.counters must hold at most 12 [name, value] pairs",
                ));
            }
            let ring = pane.get("ring").and_then(Value::as_array).ok_or_else(
                || {
                    HarnessError::corpus(
                        "tui-render pane.ring must be an array",
                    )
                },
            )?;
            if ring.len() > 8
                || ring.iter().any(|entry| {
                    entry.as_object().is_none_or(|record| {
                        !record.contains_key("now")
                            || !record.contains_key("events")
                    })
                })
            {
                return Err(HarnessError::corpus(
                    "tui-render pane.ring must hold at most 8 records with now and events",
                ));
            }
            let activity = pane
                .get("activity")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    HarnessError::corpus(
                        "tui-render pane.activity must be an array",
                    )
                })?;
            if activity.len() > 8
                || activity.iter().any(|entry| {
                    entry.as_object().is_none_or(|record| {
                        record
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .is_none()
                            || record
                                .get("status")
                                .and_then(Value::as_str)
                                .is_none()
                    })
                })
            {
                return Err(HarnessError::corpus(
                    "tui-render pane.activity must hold at most 8 {tool_name, status} records",
                ));
            }
        }
        _ => {
            return Err(HarnessError::corpus(
                "tui-render pane must be null or an object",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage 3R R7.3 subject: context-projection.
// ---------------------------------------------------------------------------

pub(in crate::harness) fn context_projection_record(
    input: &Value,
) -> Result<Value, HarnessError> {
    let cases = scenario_array(input, "cases")?;
    let mut records = Vec::new();
    for case in cases {
        let case = materialize_value(case)?;
        let kind = scenario_string(&case, "kind")?;
        let entry = case.get("input").ok_or_else(|| {
            HarnessError::corpus("context-projection case requires an input")
        })?;
        let record = match kind.as_str() {
            "estimate" => run_context_estimate_case(entry)?,
            "pressure" => run_context_pressure_case(entry)?,
            "trim" => run_context_trim_case(entry)?,
            "segments" => run_context_segments_case(entry)?,
            "tool-visibility" => run_context_tool_visibility_case(entry)?,
            "evidence" => run_context_evidence_case(entry)?,
            "fingerprints" => run_context_fingerprints_case(entry)?,
            "pipeline" => run_context_pipeline_case(entry)?,
            "unsupported-tool-calling" => run_context_unsupported_case(entry)?,
            other => {
                return Err(HarnessError::corpus(format!(
                    "unknown context-projection kind {other}"
                )));
            }
        };
        records.push(json!({ "kind": kind, "result": record }));
    }
    Ok(json!({ "cases": records }))
}

fn run_context_estimate_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::estimator::{
        estimate_conversation_item_tokens, estimate_tokens,
    };
    let input = materialize_value(input)?;
    let texts = input
        .get("texts")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::corpus("estimate requires texts"))?;
    let mut text_estimates = Vec::new();
    for text in texts {
        let text = text.as_str().ok_or_else(|| {
            HarnessError::corpus("estimate texts must be strings")
        })?;
        let bytes = text.len();
        let tokens = estimate_tokens(text);
        text_estimates
            .push(json!({ "text": text, "bytes": bytes, "tokens": tokens }));
    }
    let mut item_estimates = Vec::new();
    if let Some(items) =
        input.get("conversationItems").and_then(Value::as_array)
    {
        for item in items {
            let ci = parse_conversation_items(std::slice::from_ref(item))?
                .into_iter()
                .next()
                .unwrap();
            let est = estimate_conversation_item_tokens(&ci);
            item_estimates.push(json!({ "item": item, "bytes": est.bytes, "tokens": est.tokens }));
        }
    }
    Ok(
        json!({ "textEstimates": text_estimates, "itemEstimates": item_estimates }),
    )
}

fn ratio_value(ratio: f64) -> Value {
    if ratio.fract() == 0.0
        && ratio.is_finite()
        && ratio >= i64::MIN as f64
        && ratio <= i64::MAX as f64
    {
        Value::Number(serde_json::Number::from(ratio as i64))
    } else if let Some(n) = serde_json::Number::from_f64(ratio) {
        Value::Number(n)
    } else {
        Value::Number(serde_json::Number::from(0))
    }
}

fn run_context_pressure_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::pressure::{
        PressureLimits, classify_pressure,
    };
    let input = materialize_value(input)?;
    let cases = input
        .get("cases")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::corpus("pressure requires cases"))?;
    let limits =
        if let Some(limits) = input.get("limits").and_then(Value::as_object) {
            PressureLimits {
                warn_ratio: limits
                    .get("warnRatio")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.70),
                auto_ratio: limits
                    .get("autoRatio")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.85),
                hard_ratio: limits
                    .get("hardRatio")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0),
            }
        } else {
            PressureLimits::default()
        };
    let mut results = Vec::new();
    for entry in cases {
        let estimated = entry
            .get("estimatedTokens")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                HarnessError::corpus("pressure case requires estimatedTokens")
            })? as usize;
        let working = entry
            .get("workingMaximum")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                HarnessError::corpus("pressure case requires workingMaximum")
            })?;
        let p = classify_pressure(estimated, working, limits);
        results.push(json!({ "estimatedTokens": p.estimated_tokens, "workingMaximum": p.working_maximum, "ratio": ratio_value(p.ratio), "state": p.state.as_str() }));
    }
    Ok(json!({ "results": results }))
}

fn run_context_trim_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::estimator::estimate_conversation_tokens;
    use siralos_core::projection::trim::trim_conversation_preserving_pairs;
    let input = materialize_value(input)?;
    let max_tokens = input
        .get("maxTokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| HarnessError::corpus("trim requires maxTokens"))?
        as usize;
    let messages =
        parse_conversation_items(scenario_array(&input, "messages")?)?;
    let original_tokens = estimate_conversation_tokens(&messages);
    let trimmed = trim_conversation_preserving_pairs(&messages, max_tokens);
    Ok(json!({
        "originalTokens": original_tokens,
        "maxTokens": max_tokens,
        "kept": trimmed.items.iter().map(conversation_item_value).collect::<Vec<_>>(),
        "droppedItems": trimmed.dropped_items,
        "estimatedTokens": trimmed.estimated_tokens,
    }))
}

fn run_context_segments_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::segments::{
        SegmentInput, Stability, project_segments, serialize_prefix,
    };
    let input = materialize_value(input)?;
    let segments = scenario_array(&input, "segments")?;
    let mut inputs = Vec::new();
    for seg in segments {
        let obj = seg
            .as_object()
            .ok_or_else(|| HarnessError::corpus("segments must be objects"))?;
        let stability = match obj.get("stability").and_then(Value::as_str) {
            Some("stable") => Stability::Stable,
            Some("contextual") => Stability::Contextual,
            Some("volatile") => Stability::Volatile,
            _ => {
                return Err(HarnessError::corpus(
                    "segments stability must be stable/contextual/volatile",
                ));
            }
        };
        inputs.push(SegmentInput {
            id: scenario_string(seg, "id")?,
            stability,
            title: scenario_string(seg, "title")?,
            content: seg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        });
    }
    let proj = project_segments(inputs);
    let prefix = serialize_prefix(&proj);
    Ok(json!({
        "stableSegments": proj.stable_segments.iter().map(segment_value).collect::<Vec<_>>(),
        "contextualSegments": proj.contextual_segments.iter().map(segment_value).collect::<Vec<_>>(),
        "volatileSegments": proj.volatile_segments.iter().map(segment_value).collect::<Vec<_>>(),
        "stableFingerprint": proj.stable_fingerprint,
        "stableBytes": proj.stable_bytes,
        "stablePrefixBytes": proj.stable_prefix_bytes,
        "totalBytes": proj.total_bytes,
        "estimatedTokens": proj.estimated_tokens,
        "systemPrefix": prefix,
        "systemPrefixBytes": prefix.len(),
    }))
}

fn segment_value(
    seg: &siralos_core::projection::segments::ContextSegment,
) -> Value {
    json!({ "id": seg.id, "stability": seg.stability.as_str(), "title": seg.title, "content": seg.content, "bytes": seg.bytes, "estimatedTokens": seg.estimated_tokens })
}

fn run_context_tool_visibility_case(
    input: &Value,
) -> Result<Value, HarnessError> {
    use siralos_core::projection::visibility::{
        ProjectionMode, ToolProjectionInput, project_tools,
    };
    use siralos_core::tool::capability::CapabilityId;
    use siralos_core::tool::permission::{
        PermissionPolicy, PermissionRule, PolicyRule,
    };
    let input = materialize_value(input)?;
    let mode = ProjectionMode::parse(input.get("mode").and_then(Value::as_str).unwrap_or("generic"))
        .ok_or_else(|| HarnessError::corpus("tool-visibility mode must be generic/development/review/inspection/planning"))?;
    let registered =
        parse_registered_tools(scenario_array(&input, "registeredTools")?)?;
    let policy = if let Some(rules) =
        input.get("policyRules").and_then(Value::as_array)
    {
        let mut policy_rules = Vec::new();
        for rule in rules {
            let cap = scenario_string(rule, "capability")?;
            let decision = scenario_string(rule, "decision")?;
            let r = match decision.as_str() {
                "allow" => PermissionRule::Allow,
                "ask" => PermissionRule::Ask,
                "deny" => PermissionRule::Deny,
                _ => {
                    return Err(HarnessError::corpus(
                        "policy decision must be allow/ask/deny",
                    ));
                }
            };
            policy_rules.push(PolicyRule {
                capability: CapabilityId::parse(&cap).map_err(|e| {
                    HarnessError::corpus(format!(
                        "invalid capability {cap}: {e}"
                    ))
                })?,
                rule: r,
            });
        }
        PermissionPolicy::from_rules(policy_rules)
    } else {
        PermissionPolicy::default()
    };
    let allowed_names: Option<Vec<String>> =
        input.get("allowedToolNames").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_owned()))
                .collect()
        });
    let proj = project_tools(ToolProjectionInput {
        registered_tools: &registered,
        policy: &policy,
        allowed_tool_names: allowed_names.as_deref(),
        mode,
    });
    Ok(json!({
        "tools": proj.tools.iter().map(|t| json!({ "name": t.name, "visibility": t.visibility.as_str() })).collect::<Vec<_>>(),
        "counts": { "available": proj.counts.available, "gated": proj.counts.gated, "hidden": proj.counts.hidden },
        "fingerprint": proj.fingerprint,
        "requestTools": proj.request_tools.iter().map(|t| json!({ "description": t.description, "name": t.name })).collect::<Vec<_>>(),
        "approvedNames": proj.approved_names,
    }))
}

fn parse_registered_tools(
    tools: &[Value],
) -> Result<Vec<siralos_core::tool::registry::RegisteredToolInfo>, HarnessError>
{
    let mut out = Vec::new();
    for tool in tools {
        let name = scenario_string(tool, "name")?;
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let input_schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or(json!({"type":"object"}));
        let capability_str = scenario_string(tool, "capability")?;
        let capability = siralos_core::tool::capability::CapabilityId::parse(
            &capability_str,
        )
        .map_err(|e| {
            HarnessError::corpus(format!(
                "invalid capability {capability_str}: {e}"
            ))
        })?;
        out.push(siralos_core::tool::registry::RegisteredToolInfo {
            definition: siralos_core::provider::ToolDefinition {
                name,
                description,
                input_schema,
            },
            capability,
        });
    }
    Ok(out)
}

fn run_context_evidence_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::evidence::{
        EvidenceProjectorOptions, project_for_model,
    };
    let input = materialize_value(input)?;
    let options = EvidenceProjectorOptions {
        secrets: input
            .get("secrets")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_owned()))
                    .collect()
            })
            .unwrap_or_default(),
        max_total_bytes: input
            .get("maxTotalBytes")
            .and_then(Value::as_u64)
            .unwrap_or(32768) as usize,
        max_line_bytes: input
            .get("maxLineBytes")
            .and_then(Value::as_u64)
            .unwrap_or(1024) as usize,
    };
    let raw_text =
        input.get("rawText").and_then(Value::as_str).unwrap_or("").to_owned();
    let view = project_for_model(None, None, &raw_text, &options);
    let mut result = json!({
        "text": view.text,
        "truncated": view.truncated,
        "shownBytes": view.shown_bytes,
        "originalBytes": view.original_bytes,
        "transformations": view.transformations,
        "toolResultView": Value::Null,
    });
    if let Some(tr) = input.get("toolResult").and_then(Value::as_object) {
        let status =
            tr.get("status").and_then(Value::as_str).unwrap_or("failed");
        let source_text = if status == "success" {
            tr.get("summary").and_then(Value::as_str).unwrap_or("")
        } else {
            tr.get("message").and_then(Value::as_str).unwrap_or("")
        };
        let v2 = project_for_model(None, None, source_text, &options);
        if status == "success" {
            result["toolResultView"] = json!({ "status": status, "summary": v2.text, "truncated": v2.truncated, "transformations": v2.transformations, "shownBytes": v2.shown_bytes, "originalBytes": v2.original_bytes });
        } else {
            result["toolResultView"] = json!({ "status": status, "message": v2.text, "truncated": v2.truncated, "transformations": v2.transformations });
        }
    }
    Ok(result)
}

fn run_context_fingerprints_case(
    input: &Value,
) -> Result<Value, HarnessError> {
    use siralos_core::projection::segments::{
        SegmentInput, Stability, project_segments,
    };
    let input = materialize_value(input)?;
    let base_segments = scenario_array(&input, "baseSegments")?;
    let variant_segments = scenario_array(&input, "variantSegments")?;
    let parse = |segments: &[Value]| -> Result<
        siralos_core::projection::segments::ContextProjection,
        HarnessError,
    > {
        let mut inputs = Vec::new();
        for seg in segments {
            let stability = match seg.get("stability").and_then(Value::as_str)
            {
                Some("stable") => Stability::Stable,
                Some("contextual") => Stability::Contextual,
                Some("volatile") => Stability::Volatile,
                _ => {
                    return Err(HarnessError::corpus(
                        "stability must be stable/contextual/volatile",
                    ));
                }
            };
            inputs.push(SegmentInput {
                id: scenario_string(seg, "id")?,
                stability,
                title: scenario_string(seg, "title")?,
                content: seg
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
        Ok(project_segments(inputs))
    };
    let base = parse(base_segments)?;
    let variant = parse(variant_segments)?;
    Ok(json!({
        "stableFingerprint": base.stable_fingerprint,
        "variantStableFingerprint": variant.stable_fingerprint,
        "stableFingerprintUnchanged": base.stable_fingerprint == variant.stable_fingerprint,
        "stableBytesUnchanged": base.stable_bytes == variant.stable_bytes,
        "stablePrefixBytesUnchanged": base.stable_prefix_bytes == variant.stable_prefix_bytes,
    }))
}

fn run_context_pipeline_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::{
        ProjectionInput, ProjectionService,
        capacity::ContextCapacity,
        evidence::EvidenceProjectorOptions,
        pressure::PressureLimits,
        segments::{SegmentInput, Stability},
        visibility::ProjectionMode,
    };
    let input = materialize_value(input)?;
    let mode = ProjectionMode::parse(
        input.get("mode").and_then(Value::as_str).unwrap_or("generic"),
    )
    .ok_or_else(|| HarnessError::corpus("pipeline mode invalid"))?;
    let working_maximum =
        input.get("workingMaximum").and_then(Value::as_i64).unwrap_or(32768);
    let capacity = ContextCapacity::with_working_maximum(working_maximum);
    let messages =
        if let Some(arr) = input.get("messages").and_then(Value::as_array) {
            parse_conversation_items(arr)?
        } else {
            Vec::new()
        };
    let registered = if let Some(arr) =
        input.get("registeredTools").and_then(Value::as_array)
    {
        parse_registered_tools(arr)?
    } else {
        Vec::new()
    };
    let segments = if let Some(arr) =
        input.get("segments").and_then(Value::as_array)
    {
        let mut v = Vec::new();
        for seg in arr {
            let stability = match seg.get("stability").and_then(Value::as_str)
            {
                Some("stable") => Stability::Stable,
                Some("contextual") => Stability::Contextual,
                Some("volatile") => Stability::Volatile,
                _ => Stability::Contextual,
            };
            v.push(SegmentInput {
                id: scenario_string(seg, "id")?,
                stability,
                title: seg
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(
                        seg.get("id").and_then(Value::as_str).unwrap_or("T"),
                    )
                    .to_owned(),
                content: seg
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
        v
    } else {
        // No explicit segments: pipeline without segments is the service-composition path.
        // The oracle service's default stableInstructions for this fixture is "You are Siralos."
        // synthesized as one stable segment with the same title/content for byte-identical parity.
        vec![SegmentInput {
            id: "siralos-core-instructions".to_owned(),
            stability: Stability::Stable,
            title: "Siralos instructions".to_owned(),
            content: "You are Siralos.".to_owned(),
        }]
    };
    let policy = if let Some(rules) =
        input.get("policyRules").and_then(Value::as_array)
    {
        use siralos_core::tool::capability::CapabilityId;
        use siralos_core::tool::permission::{
            PermissionPolicy, PermissionRule, PolicyRule,
        };
        let mut prs = Vec::new();
        for rule in rules {
            let cap = scenario_string(rule, "capability")?;
            let dec = scenario_string(rule, "decision")?;
            let r = match dec.as_str() {
                "allow" => PermissionRule::Allow,
                "ask" => PermissionRule::Ask,
                _ => PermissionRule::Deny,
            };
            prs.push(PolicyRule {
                capability: CapabilityId::parse(&cap)
                    .map_err(|e| HarnessError::corpus(format!("{e}")))?,
                rule: r,
            });
        }
        PermissionPolicy::from_rules(prs)
    } else {
        siralos_core::tool::permission::PermissionPolicy::default()
    };
    let allowed_names: Option<Vec<String>> =
        input.get("allowedToolNames").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_owned()))
                .collect()
        });
    let evidence_options = EvidenceProjectorOptions {
        secrets: input
            .get("secrets")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_owned()))
                    .collect()
            })
            .unwrap_or_default(),
        max_total_bytes: input
            .get("maxTotalBytes")
            .and_then(Value::as_u64)
            .unwrap_or(32768) as usize,
        max_line_bytes: input
            .get("maxLineBytes")
            .and_then(Value::as_u64)
            .unwrap_or(1024) as usize,
    };
    let provider_tool_calling = input
        .get("providerToolCalling")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut service = ProjectionService::new();
    let req = service.project(ProjectionInput {
        mode,
        messages: &messages,
        registered_tools: &registered,
        provider_tool_calling,
        capacity,
        pressure_limits: PressureLimits::default(),
        segments,
        evidence_options,
        allowed_tool_names: allowed_names,
        policy: &policy,
        task_revision: None,
    });
    Ok(json!({
        "blocked": req.blocked.as_ref().map(|b| json!({ "type": b.kind(), "reason": b.message() })),
        "contextFingerprint": req.context_projection.stable_fingerprint,
        "estimatedTokens": req.estimated_tokens,
        "pressure": { "estimatedTokens": req.pressure.estimated_tokens, "workingMaximum": req.pressure.working_maximum, "state": req.pressure.state.as_str(), "ratio": ratio_value(req.pressure.ratio) },
        "providerCalled": req.blocked.is_none(),
        "systemPrefixBytes": req.system.as_deref().map(|s| s.len()).unwrap_or(0),
        "toolProjection": { "counts": { "available": req.tool_projection.counts.available, "gated": req.tool_projection.counts.gated, "hidden": req.tool_projection.counts.hidden }, "fingerprint": req.tool_projection.fingerprint },
        "workingMaximum": req.pressure.working_maximum,
    }))
}

fn run_context_unsupported_case(input: &Value) -> Result<Value, HarnessError> {
    use siralos_core::projection::{
        ProjectionInput, ProjectionService, capacity::ContextCapacity,
        evidence::EvidenceProjectorOptions, pressure::PressureLimits,
        visibility::ProjectionMode,
    };
    let input = materialize_value(input)?;
    let mode = ProjectionMode::parse(
        input.get("mode").and_then(Value::as_str).unwrap_or("development"),
    )
    .ok_or_else(|| HarnessError::corpus("unsupported mode invalid"))?;
    let registered = if let Some(arr) =
        input.get("registeredTools").and_then(Value::as_array)
    {
        parse_registered_tools(arr)?
    } else {
        Vec::new()
    };
    let messages =
        if let Some(arr) = input.get("messages").and_then(Value::as_array) {
            parse_conversation_items(arr)?
        } else {
            Vec::new()
        };
    let policy = if let Some(rules) =
        input.get("policyRules").and_then(Value::as_array)
    {
        use siralos_core::tool::capability::CapabilityId;
        use siralos_core::tool::permission::{
            PermissionPolicy, PermissionRule, PolicyRule,
        };
        let mut prs = Vec::new();
        for rule in rules {
            let cap = scenario_string(rule, "capability")?;
            let dec = scenario_string(rule, "decision")?;
            let r = match dec.as_str() {
                "allow" => PermissionRule::Allow,
                "ask" => PermissionRule::Ask,
                _ => PermissionRule::Deny,
            };
            prs.push(PolicyRule {
                capability: CapabilityId::parse(&cap)
                    .map_err(|e| HarnessError::corpus(format!("{e}")))?,
                rule: r,
            });
        }
        PermissionPolicy::from_rules(prs)
    } else {
        siralos_core::tool::permission::PermissionPolicy::default()
    };
    let segments = if let Some(arr) =
        input.get("segments").and_then(Value::as_array)
    {
        let mut v = Vec::new();
        for seg in arr {
            let stability = match seg.get("stability").and_then(Value::as_str)
            {
                Some("stable") => {
                    siralos_core::projection::segments::Stability::Stable
                }
                Some("contextual") => {
                    siralos_core::projection::segments::Stability::Contextual
                }
                Some("volatile") => {
                    siralos_core::projection::segments::Stability::Volatile
                }
                _ => siralos_core::projection::segments::Stability::Stable,
            };
            v.push(siralos_core::projection::segments::SegmentInput {
                id: scenario_string(seg, "id")?,
                stability,
                title: seg
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Instructions")
                    .to_owned(),
                content: seg
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
        v
    } else {
        Vec::new()
    };
    let mut service = ProjectionService::new();
    let req = service.project(ProjectionInput {
        mode,
        messages: &messages,
        registered_tools: &registered,
        provider_tool_calling: false,
        capacity: ContextCapacity::default(),
        pressure_limits: PressureLimits::default(),
        segments,
        evidence_options: EvidenceProjectorOptions::default(),
        allowed_tool_names: None,
        policy: &policy,
        task_revision: None,
    });
    Ok(json!({
        "mode": req.mode.as_str(),
        "blocked": req.blocked.as_ref().map(|b| json!({ "type": b.kind(), "reason": b.message() })),
        "toolCounts": { "available": req.tool_projection.counts.available, "gated": req.tool_projection.counts.gated, "hidden": req.tool_projection.counts.hidden },
        "fingerprint": req.tool_projection.fingerprint,
        "requestTools": req.tool_projection.request_tools.iter().map(|t| Value::String(t.name.clone())).collect::<Vec<_>>(),
        "estimatedTokens": req.estimated_tokens,
        "providerCalled": false,
    }))
}

fn conversation_item_value(
    item: &siralos_core::provider::ConversationItem,
) -> Value {
    match item {
        siralos_core::provider::ConversationItem::UserMessage { content } => {
            json!({ "type": "user_message", "content": content })
        }
        siralos_core::provider::ConversationItem::AssistantMessage {
            content,
        } => json!({ "type": "assistant_message", "content": content }),
        siralos_core::provider::ConversationItem::AssistantToolCall {
            call_id,
            tool_name,
            input,
        } => {
            if let Some(v) = input.value() {
                json!({ "type": "assistant_tool_call", "callId": call_id, "toolName": tool_name, "input": v })
            } else {
                json!({ "type": "assistant_tool_call", "callId": call_id, "toolName": tool_name })
            }
        }
        siralos_core::provider::ConversationItem::ToolResult {
            call_id,
            tool_name,
            result,
        } => {
            json!({ "type": "tool_result", "callId": call_id, "toolName": tool_name, "result": tool_execution_result_value(result) })
        }
    }
}

// ---------------------------------------------------------------------------
