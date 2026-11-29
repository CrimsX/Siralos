//! The optional context pane.
//!
//! The live session renders a compact view of the SAME `LastProjection`
//! `/context` and the footer read. The pane follows the applied profile's
//! Live/Pinned/Frozen control: a stale pinned claim is labelled, and a stale
//! frozen claim shows only its refusal (no filenames, counts, or percentage).

use siralos_core::projection::LastProjection;

/// Fixed width of the T3 context pane in columns (right-hand pane).
pub const CONTEXT_PANE_WIDTH: u16 = 40;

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

/// Read-only snapshot behind the T3 context pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPaneData {
    /// Complete pane lines, top to bottom.
    pub lines: Vec<String>,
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
        // "not sent" is the first fact after the pressure state so it stays
        // readable at 38 columns.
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

/// Build the live pane snapshot when the UI enables it.
///
/// The retired `[profile.context_system]` opt-in was the only enable in the
/// product, so composition passes `false` today and the pane is not drawn;
/// this builder stays as the contract for the render path and its tests.
/// The gate is display-only, so it needs no built subsystem. OFF (`!enabled`) returns `None`, which is what keeps the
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
    Some(ContextPaneData { lines })
}

/// Render the pane lines bounded to `inner_width` (deterministic truncation).
#[must_use]
pub fn context_pane_lines(
    pane: &ContextPaneData,
    inner_width: usize,
) -> Vec<String> {
    pane.lines
        .iter()
        .map(|line| super::truncate_to_width(line, inner_width))
        .collect()
}
