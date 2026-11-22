//! The optional context pane.
//!
//! The live session renders the SAME inspector view `/context` renders, from
//! the last projected request. The decision-100 counter/ring/activity blocks
//! remain only for the pinned harness frame (`tui-render.context-pane`); a
//! live session never fills them.

use siralos_core::projection::LastProjection;

/// Fixed width of the T3 context pane in columns (right-hand pane).
pub const CONTEXT_PANE_WIDTH: u16 = 40;

/// Maximum tick records shown in the legacy harness ring block (decision 100
/// audit bound: the LAST 8, oldest-first).
pub const CONTEXT_PANE_RING_LIMIT: usize = 8;

/// Maximum tool rounds shown in the legacy harness activity block (the LAST
/// 8, oldest-first).
pub const CONTEXT_PANE_ACTIVITY_LIMIT: usize = 8;

/// Pinned counter order for the legacy harness pane — the SAME 12 counters in
/// the SAME declaration order as the decision 100 audit segment.
pub const CONTEXT_COUNTER_ORDER: [&str; 12] = [
    "ticks_total",
    "coalesced_noop_ticks_total",
    "events_total",
    "events_dropped_total",
    "demand_updates_total",
    "promotions_total",
    "demotions_total",
    "stale_demotions_total",
    "pin_quota_demotions_total",
    "budget_demotions_total",
    "assembled_summary_tokens_total",
    "neighbor_stub_tokens_total",
];

/// One host-observed tool round for the legacy harness activity block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityEntry {
    /// Tool name from host-observed history (sanitized at extraction).
    pub tool_name: String,
    /// Typed result status (`success`, `failed`, …).
    pub status: String,
}

/// Read-only snapshot behind the T3 context pane.
///
/// `lines` is the live inspector view: estimated input against the working
/// budget, retained relative sources, and dropped history items, exactly as
/// `/context` renders them. The legacy counter/ring/activity fields are only
/// populated by the pinned harness frame; the live composition leaves them
/// empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPaneData {
    /// Live inspector lines, top to bottom.
    pub lines: Vec<String>,
    /// Legacy decision-100 counters (pinned harness frames only).
    pub counters: Vec<(String, u64)>,
    /// Legacy decision-100 tick ring (pinned harness frames only).
    pub ring: Vec<siralos_core::context_metrics::TickRecord>,
    /// Legacy host-observed tool rounds (pinned harness frames only).
    pub activity: Vec<ToolActivityEntry>,
}

/// Read the 12 counters from `metrics` in pinned order (legacy harness).
#[must_use]
pub fn context_counters(
    metrics: &siralos_core::context_metrics::ContextMetrics,
) -> Vec<(String, u64)> {
    let values = [
        metrics.ticks_total,
        metrics.coalesced_noop_ticks_total,
        metrics.events_total,
        metrics.events_dropped_total,
        metrics.demand_updates_total,
        metrics.promotions_total,
        metrics.demotions_total,
        metrics.stale_demotions_total,
        metrics.pin_quota_demotions_total,
        metrics.budget_demotions_total,
        metrics.assembled_summary_tokens_total,
        metrics.neighbor_stub_tokens_total,
    ];
    CONTEXT_COUNTER_ORDER
        .iter()
        .zip(values)
        .map(|(name, value)| ((*name).to_owned(), value))
        .collect()
}

/// Slice the LAST 8 tick records oldest-first (legacy harness).
#[must_use]
pub fn context_ring_tail(
    metrics: &siralos_core::context_metrics::ContextMetrics,
) -> Vec<siralos_core::context_metrics::TickRecord> {
    let records = metrics.records();
    let start = records.len().saturating_sub(CONTEXT_PANE_RING_LIMIT);
    records[start..].to_vec()
}

/// Format one tick record for the legacy harness pane.
#[must_use]
pub fn format_tick_record_line(
    rec: &siralos_core::context_metrics::TickRecord,
) -> String {
    format!(
        "    tick {}: now={} canonical_event_count={} events_dropped={} tier_counts hot={} warm={} cold={} archive={} assembled_unique_total={} assembled_summary_total={} stub_total={} demotion_counts stale={} pin_quota={} budget={} promotion_count={}",
        rec.now,
        rec.now,
        rec.canonical_event_count,
        rec.events_dropped,
        rec.tier_counts.hot,
        rec.tier_counts.warm,
        rec.tier_counts.cold,
        rec.tier_counts.archive,
        rec.assembled_unique_total,
        rec.assembled_summary_total,
        rec.stub_total,
        rec.demotion_counts.stale,
        rec.demotion_counts.pin_quota,
        rec.demotion_counts.budget,
        rec.promotion_count,
    )
}

/// Extract the LAST 8 host-observed tool rounds for the legacy harness pane.
#[must_use]
pub fn tool_activity_from_history(
    history: &[siralos_core::provider::ConversationItem],
) -> Vec<ToolActivityEntry> {
    use siralos_core::provider::ConversationItem;
    let mut entries: Vec<ToolActivityEntry> = Vec::new();
    for item in history {
        if let ConversationItem::ToolResult { tool_name, result, .. } = item {
            entries.push(ToolActivityEntry {
                tool_name: crate::sanitize::sanitize_for_display(tool_name),
                status: result.status_str().to_owned(),
            });
        }
    }
    let start = entries.len().saturating_sub(CONTEXT_PANE_ACTIVITY_LIMIT);
    entries[start..].to_vec()
}

/// The control decision the optional pane follows.
///
/// The session computes this with the same Live/Pinned/Frozen evaluation
/// `/context` applies to the complete claim (status, sources, reduction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneControl {
    /// Live profile, fresh pinned claim, or no control: show the data.
    Live,
    /// Pinned claim changed: the data is usable but visibly labelled stale.
    Stale,
    /// Frozen claim changed: refuse, and show no derived content.
    Refused,
}

/// Maximum source paths the compact pane names before an overflow line.
const PANE_SOURCE_LIMIT: usize = 6;

/// Compact inspector lines for the 38-column pane.
fn pane_lines(last: Option<&LastProjection>) -> Vec<String> {
    let Some(last) = last else {
        return vec!["Context: not computed".to_owned()];
    };
    let estimated = last.request.estimated_tokens;
    let working = last.request.pressure.working_maximum;
    let percent = super::context_percent(estimated, working);
    let mut lines =
        vec![format!("Context {estimated}/{working} tok ({percent}%)")];
    if last.request.blocked.is_some() {
        lines.push(format!(
            "Pressure: {} (not sent)",
            last.request.pressure.state.as_str()
        ));
    } else {
        lines.push(format!(
            "Pressure: {}",
            last.request.pressure.state.as_str()
        ));
    }
    let sources = crate::output::context_source_paths(Some(last));
    if !sources.is_empty() {
        lines.push(format!("Sources: {}", sources.len()));
        for path in sources.iter().take(PANE_SOURCE_LIMIT) {
            lines.push(format!("  {path}"));
        }
        if sources.len() > PANE_SOURCE_LIMIT {
            lines.push(format!(
                "  ... ({} more)",
                sources.len() - PANE_SOURCE_LIMIT
            ));
        }
    }
    if last.reduced {
        lines.push(format!(
            "Dropped: {} earlier item{}",
            last.dropped_items,
            if last.dropped_items == 1 { "" } else { "s" }
        ));
    }
    lines
}

/// Build the live pane snapshot when the approved profile opted in.
///
/// The opt-in is the only gate: the pane is display-only, so it needs no
/// built subsystem. OFF (`!enabled`) returns `None`, which is what keeps the
/// default layout byte-identical. A refused control suppresses every derived
/// value (filenames, counts, percentage) and renders the refusal alone.
#[must_use]
pub fn build_context_pane(
    enabled: bool,
    last: Option<&LastProjection>,
    control: PaneControl,
) -> Option<ContextPaneData> {
    if !enabled {
        return None;
    }
    let lines = match control {
        PaneControl::Refused => vec![
            "Context projection refused".to_owned(),
            "Frozen profile: claim changed".to_owned(),
        ],
        PaneControl::Stale => {
            let mut lines = vec!["Stale (pinned profile)".to_owned()];
            lines.extend(pane_lines(last));
            lines
        }
        PaneControl::Live => pane_lines(last),
    };
    Some(ContextPaneData {
        lines,
        counters: Vec::new(),
        ring: Vec::new(),
        activity: Vec::new(),
    })
}

/// Render the pane lines bounded to `inner_width`.
///
/// The live inspector lines win; the legacy counter/ring/activity blocks are
/// the pinned harness frame's fallback and stay byte-identical for it.
#[must_use]
pub fn context_pane_lines(
    pane: &ContextPaneData,
    inner_width: usize,
) -> Vec<String> {
    if !pane.lines.is_empty() {
        return pane
            .lines
            .iter()
            .map(|line| super::truncate_to_width(line, inner_width))
            .collect();
    }
    let mut lines = Vec::new();
    lines.push(super::truncate_to_width("counters:", inner_width));
    for (name, value) in &pane.counters {
        lines.push(super::truncate_to_width(
            &format!("  {name}: {value}"),
            inner_width,
        ));
    }
    lines.push(super::truncate_to_width("ring (last 8):", inner_width));
    for rec in &pane.ring {
        lines.push(super::truncate_to_width(
            &format_tick_record_line(rec),
            inner_width,
        ));
    }
    lines.push(super::truncate_to_width("tools (last 8):", inner_width));
    for entry in &pane.activity {
        lines.push(super::truncate_to_width(
            &format!("  {} {}", entry.tool_name, entry.status),
            inner_width,
        ));
    }
    lines
}
