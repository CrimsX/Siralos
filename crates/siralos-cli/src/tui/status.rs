//! Bottom-row composition, session usage metrics, and timestamps.

use super::{
    Color, Duration, Line, Span, Style, display_width, safe_display_label,
    truncate_to_width,
};

/// Timestamp helpers (H4 — local timezone via `time` crate).
///
/// `local_timestamp_now` uses `time::OffsetDateTime::now_local()` with the
/// `local-offset` feature. When the platform cannot determine the local
/// offset, `now_local` returns `None` and we fall back to UTC. The formatted
/// shape is `"YYYY-MM-DD HH:MM:SS +HH:MM"` (local) or `"YYYY-MM-DD HH:MM:SS UTC"`
/// (fallback). `utc_timestamp_from_millis` is retained for tests and the
/// fallback path (civil-from-days math, Howard Hinnant).
#[must_use]
pub fn utc_timestamp_from_millis(millis: u64) -> String {
    let secs = millis / 1000;
    let days = (secs / 86_400) as i64;
    let secs_of_day = (secs % 86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC"
    )
}

/// Civil date from days since Unix epoch (1970-01-01) — Hinnant.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    // Shift to civil epoch (0000-03-01)
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0,399]
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0,365]
    let mp = (5 * doy + 2) / 153; // [0,11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1,31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1,12]
    y += i64::from(m <= 2);
    (y as i32, m as u32, d as u32)
}

/// The last projected request's estimated input against its working budget,
/// plus whether that request was blocked (never sent) or its control is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUse {
    /// Estimated provider-visible tokens of the last projected request.
    pub estimated_tokens: usize,
    /// The working maximum that estimate was classified against.
    pub working_maximum: i64,
    /// Whether the projection blocked the provider call.
    pub blocked: bool,
    /// Whether the applied Pinned control reports the claim as stale.
    pub stale: bool,
}

/// Session usage observation for the bottom row (display only).
///
/// Every field is host-observed: tokens and cached-token counts as the
/// provider reported them, `provider_millis` as the accumulated wall time of
/// provider rounds, `context_use` from the same `LastProjection` the
/// `/context` inspector renders. `None` means "not observed yet": token
/// counts stay `None` until a round reports one, and the row renders nothing
/// for an absent value rather than a fabricated zero (decision 102 P2's
/// rule).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionMetrics {
    /// Input tokens reported by the provider, session total. `None` until a
    /// round reports one.
    pub input_tokens: Option<u64>,
    /// Output tokens reported by the provider, session total. `None` until
    /// a round reports one.
    pub output_tokens: Option<u64>,
    /// Cached input tokens when the provider reports them.
    pub cached_tokens: Option<u64>,
    /// Accumulated provider round time, milliseconds.
    pub provider_millis: u64,
    /// The last projected request's context use, `None` until the session
    /// projects a request.
    pub context_use: Option<ContextUse>,
}

impl SessionMetrics {
    /// Session-average output tokens per second. `None` until both a
    /// reported output count and a measured round time exist.
    #[must_use]
    pub fn tokens_per_second(&self) -> Option<f64> {
        let output = self.output_tokens?;
        if output == 0 || self.provider_millis == 0 {
            return None;
        }
        Some(output as f64 / (self.provider_millis as f64 / 1000.0))
    }

    /// `input/output` token segment, compacted to `k`/`M` suffixes.
    ///
    /// The pair renders only when BOTH sides were reported: a partial
    /// observation renders nothing rather than a fabricated `0/N`.
    #[must_use]
    pub fn tokens_segment(&self) -> Option<String> {
        let input = self.input_tokens?;
        let output = self.output_tokens?;
        Some(format!(
            "{}/{}",
            format_token_count(input),
            format_token_count(output)
        ))
    }

    /// Integer cache-hit percentage of reported input tokens. `None` when
    /// the provider does not report cached tokens or never reported an
    /// input count to divide by.
    #[must_use]
    pub fn cache_percent(&self) -> Option<u64> {
        let cached = self.cached_tokens?;
        let input = self.input_tokens?;
        if input == 0 {
            return None;
        }
        Some((cached.saturating_mul(100) / input).min(100))
    }

    /// Integer context-usage percentage of the projection's working maximum.
    ///
    /// Matches the `/context` inspector exactly: the same estimate over the
    /// same working maximum, rounded the same way. `None` until the session
    /// has projected a request.
    #[must_use]
    pub fn context_percent(&self) -> Option<i64> {
        let usage = self.context_use?;
        Some(context_percent(usage.estimated_tokens, usage.working_maximum))
    }

    /// Whether the last projected request was blocked (never sent).
    #[must_use]
    pub fn context_blocked(&self) -> bool {
        self.context_use.is_some_and(|usage| usage.blocked)
    }

    /// Whether the applied Pinned control marks the last claim stale.
    #[must_use]
    pub fn context_stale(&self) -> bool {
        self.context_use.is_some_and(|usage| usage.stale)
    }

    /// Add one observed provider round to the session totals.
    ///
    /// Only fields the provider actually reported are added: an absent
    /// token count adds nothing (never a fabricated zero), an absent
    /// cached count leaves the session cached total absent, and an absent
    /// round time adds no milliseconds. Totals saturate.
    pub fn accumulate_round(
        &mut self,
        round_millis: Option<u64>,
        usage: &siralos_core::determinism::provider_replay::ProviderUsageObservation,
    ) {
        if let Some(millis) = round_millis {
            self.provider_millis = self.provider_millis.saturating_add(millis);
        }
        if let Some(tokens) = usage.input_tokens {
            self.input_tokens =
                Some(self.input_tokens.unwrap_or(0).saturating_add(tokens));
        }
        if let Some(tokens) = usage.output_tokens {
            self.output_tokens =
                Some(self.output_tokens.unwrap_or(0).saturating_add(tokens));
        }
        if let Some(cached) = usage.cached_tokens {
            self.cached_tokens =
                Some(self.cached_tokens.unwrap_or(0).saturating_add(cached));
        }
    }
}

/// Compact a token count for the metrics row (`1234` -> `1.2k`).
#[must_use]
fn format_token_count(value: u64) -> String {
    if value < 1_000 {
        value.to_string()
    } else if value < 1_000_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    }
}

/// Fit `text` to `budget` cells: whole when it fits, otherwise truncated
/// on a scalar boundary with a `…` marker.
#[must_use]
fn fit_to_budget(text: &str, budget: usize) -> String {
    if display_width(text) <= budget {
        return text.to_owned();
    }
    if budget == 0 {
        return String::new();
    }
    format!("{}…", truncate_to_width(text, budget.saturating_sub(1)))
}

/// Context-usage percentage of the working maximum: the single definition
/// the footer and the optional pane share with `/context`'s rounding.
#[must_use]
pub fn context_percent(estimated_tokens: usize, working_maximum: i64) -> i64 {
    if working_maximum <= 0 {
        return 100;
    }
    ((estimated_tokens as f64 / working_maximum as f64) * 100.0).round() as i64
}

/// Compose the single bottom row (owner 2026-10-18): provider/model at the
/// left edge, usage metrics flushed right, and no status text.
///
/// The row is `provider / model            | tps 42.1 · tok in/out · cache %`
/// (… ` · ctx %` last); the `|` separator is present only while any metric
/// segment survives. When the frame is too narrow the metrics segments drop
/// in order `tps` → `tok` → `cache` (`ctx` is lost last) so the whole
/// provider/model block stays intact; only when even the surviving metrics
/// leave no room does the metrics group truncate with `…`. The
/// provider/model block is never truncated except on absurdly narrow
/// frames, where it is truncated in place. When no provider is configured
/// the plain `no provider configured` text takes the left edge itself.
#[must_use]
pub fn compose_bottom_row(
    width: u16,
    provider: Option<&str>,
    model: Option<&str>,
    metrics: &SessionMetrics,
) -> Line<'static> {
    let width = width as usize;
    let left = match (provider, model) {
        (Some(p), Some(m)) if !p.is_empty() && !m.is_empty() => {
            let sp = safe_display_label(p);
            let sm = safe_display_label(m);
            format!("{sp} / {sm}")
        }
        (Some(p), _) if !p.is_empty() => safe_display_label(p),
        _ => "no provider configured".to_owned(),
    };
    let left_len = display_width(&left);
    if width < left_len {
        return Line::from(Span::styled(
            truncate_to_width(&left, width),
            Style::default().fg(Color::Green),
        ));
    }
    // Droppable metric segments, in drop order; `ctx` sits outside them.
    let mut droppable: Vec<String> = Vec::new();
    if let Some(tps) = metrics.tokens_per_second() {
        droppable.push(format!("tps {tps:.1}"));
    }
    if let Some(tokens) = metrics.tokens_segment() {
        droppable.push(format!("tok {tokens}"));
    }
    if let Some(cache) = metrics.cache_percent() {
        droppable.push(format!("cache {cache}%"));
    }
    let ctx = metrics.context_percent().map(|pct| {
        let mut notes = Vec::new();
        if metrics.context_blocked() {
            notes.push("not sent");
        }
        if metrics.context_stale() {
            // The pane may be closed: the footer alone must label a stale
            // Pinned claim.
            notes.push("stale");
        }
        if notes.is_empty() {
            format!("ctx {pct}%")
        } else {
            format!("ctx {pct}% ({})", notes.join(", "))
        }
    });
    let mut mid = loop {
        let mut segments = droppable.clone();
        if let Some(ctx) = &ctx {
            segments.push(ctx.clone());
        }
        let mid = segments.join(" · ");
        let mid_len = display_width(&mid);
        // Keep dropping until the row can hold the left block, one spare
        // gap cell, the `" | "` separator, and the live metrics.
        if left_len + mid_len + 4 <= width || droppable.is_empty() {
            break mid;
        }
        droppable.remove(0);
    };
    let mut mid_len = display_width(&mid);
    if !mid.is_empty() && left_len + mid_len + 4 > width {
        // Even the surviving metrics are too long: the metrics group (never
        // the provider/model block) truncates with the `…` marker.
        mid = fit_to_budget(&mid, width.saturating_sub(left_len + 4));
        mid_len = display_width(&mid);
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::styled(left, Style::default().fg(Color::Green)));
    if !mid.is_empty() {
        let gap = width - (left_len + 3 + mid_len);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(mid, Style::default().fg(Color::DarkGray)));
    }
    Line::from(spans)
}

/// How long each `working` dot phase lasts.
pub const WORKING_PULSE: Duration = Duration::from_secs(1);

/// The liveness line rendered directly ABOVE the input (owner QoL
/// 2026-09-12): the working state moved out of the status row and into the
/// conversation flow, with dots that pulse once a second.
///
/// Pure in `elapsed`, so the animation is testable without a clock: the
/// render path passes how long the current turn has been running.
#[must_use]
pub fn working_line(elapsed: Duration) -> String {
    let phase = (elapsed.as_millis() / WORKING_PULSE.as_millis().max(1)) % 3;
    let dots = ".".repeat(1 + phase as usize);
    format!("working{dots}")
}

/// Returns true when the base status indicates a working/loading state (H5).
/// Since owner 2026-10-18 the footer carries no status text, so this
/// predicate classifies status strings only; the liveness row above the
/// input keys off `busy_since`.
#[must_use]
pub fn is_working_status(base_status: &str) -> bool {
    let lower = base_status.to_ascii_lowercase();
    lower.contains("working")
}

/// Current local timestamp for live sessions (H4) — `time` crate `local-offset`.
/// Falls back to UTC when the platform cannot determine the local offset.
#[must_use]
pub fn local_timestamp_now() -> String {
    // Use `time` crate's `OffsetDateTime::now_local()` when available.
    // `now_local` attempts to read the system's local offset; on platforms
    // where the tz database is unavailable it returns an error.
    if let Ok(dt) = time::OffsetDateTime::now_local() {
        #[allow(deprecated)]
        let desc = time::format_description::parse(
            "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory]:[offset_minute]",
        )
        .expect("valid format");
        if let Ok(fmt) = dt.format(&desc) {
            return fmt;
        }
        // Fallback to manual formatting if `format` fails.
        let offset = dt.offset();
        let total_min = offset.whole_seconds() / 60;
        let sign = if total_min >= 0 { '+' } else { '-' };
        let abs = total_min.unsigned_abs();
        let oh = abs / 60;
        let om = abs % 60;
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}{:02}:{:02}",
            dt.year(),
            dt.month() as u8,
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            sign,
            oh,
            om
        );
    }
    // Fallback to UTC when local offset cannot be determined.
    utc_timestamp_now_fallback()
}

/// UTC fallback when `now_local` fails — std-only civil math, labeled `UTC`.
#[must_use]
fn utc_timestamp_now_fallback() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    utc_timestamp_from_millis(millis)
}

/// Backward-compat alias (deprecated): use `local_timestamp_now`.
#[must_use]
pub fn utc_timestamp_now() -> String {
    local_timestamp_now()
}

/// Local timestamp from millis with the given offset (for tests).
#[must_use]
pub fn local_timestamp_from_millis_with_offset(
    millis: u64,
    offset_minutes: i32,
) -> String {
    let secs = millis / 1000;
    let days = (secs / 86_400) as i64;
    let secs_of_day = (secs % 86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let sign = if offset_minutes >= 0 { '+' } else { '-' };
    let abs = offset_minutes.unsigned_abs();
    let oh = abs / 60;
    let om = abs % 60;
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} {sign}{oh:02}:{om:02}"
    )
}
