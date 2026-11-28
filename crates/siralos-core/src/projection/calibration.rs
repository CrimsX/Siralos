//! Estimator-calibration comparison (decision 102, P3 — e1 informational tool).
//!
//! Sample and report types for recorded requests with captured usage. Each
//! sample carries the estimator prediction (via the existing
//! `projection/estimator` path) next to the provider-reported real
//! `input_tokens`, grouped per model (token counts are model-specific).
//! Reports express bias (mean `predicted/real`), spread, bytes-per-token fit
//! per segment class where separable, and `cached_tokens/input_tokens` ratio
//! where reported.
//!
//! Explicitly labeled **INFORMATIONAL** evidence per decision 94 — no
//! `estimate_tokens` change, no threshold change, no benchmark rerun. The
//! stable-prefix cache rule is measurement-only; these values never gate.

/// One calibration sample: estimator prediction vs provider-reported real usage.
///
/// `predicted_tokens` should be computed via the existing
/// `projection/estimator` path for the same request whose response carried
/// `real_input_tokens`. When `real_input_tokens` is `None` the sample is
/// excluded from calibration (no fabrication — absent stays absent).
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationSample {
    /// Model identifier for per-model grouping (token counts are model-specific).
    pub model: String,
    /// Estimator prediction for the request's input tokens.
    pub predicted_tokens: usize,
    /// Provider-reported real input tokens where present.
    pub real_input_tokens: Option<u64>,
    /// Total request bytes where separable (for bytes-per-token fit).
    pub request_bytes: Option<usize>,
    /// Segment-class bytes where separable: stable, volatile, contextual.
    pub segment_bytes: Option<SegmentBytes>,
    /// Provider-reported cached tokens where reported.
    pub cached_tokens: Option<u64>,
}

/// Separable segment-class bytes for bytes-per-token fitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentBytes {
    /// Stable prefix bytes (system instructions, skills, tool definitions).
    pub stable: usize,
    /// Volatile working-set bytes (assembled working set, tool results).
    pub volatile: usize,
}

/// Per-model calibration report (INFORMATIONAL per decision 94).
#[derive(Debug, Clone, PartialEq)]
pub struct PerModelCalibration {
    /// Model identifier.
    pub model: String,
    /// Number of samples with real `input_tokens` present for this model.
    pub sample_count: usize,
    /// Mean `predicted/real` ratio (bias). `None` when no usable samples.
    pub mean_bias: Option<f64>,
    /// Min `predicted/real` ratio.
    pub min_bias: Option<f64>,
    /// Max `predicted/real` ratio.
    pub max_bias: Option<f64>,
    /// Standard deviation of `predicted/real` (population).
    pub std_bias: Option<f64>,
    /// Mean bytes per real token where `request_bytes` separable.
    pub mean_bytes_per_token: Option<f64>,
    /// Per-segment-class bytes-per-token where separable.
    pub segment_fit: Option<PerSegmentFit>,
    /// Mean `cached_tokens/input_tokens` where `cached_tokens` reported.
    pub mean_cached_ratio: Option<f64>,
    /// Number of samples with `cached_tokens` present.
    pub cached_samples: usize,
}

/// Bytes-per-token fit per segment class.
#[derive(Debug, Clone, PartialEq)]
pub struct PerSegmentFit {
    /// Stable bytes per real token.
    pub stable_bpt: f64,
    /// Volatile bytes per real token.
    pub volatile_bpt: f64,
}

/// Full calibration report (INFORMATIONAL).
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationReport {
    /// Label marking the report as informational evidence per decision 94.
    pub informational: bool,
    /// Total samples passed in (including those without real usage).
    pub total_samples: usize,
    /// Total samples with real `input_tokens` present (used for calibration).
    pub usable_samples: usize,
    /// Total samples without real `input_tokens` (excluded, never fabricated).
    pub excluded_no_usage: usize,
    /// Per-model reports in lexicographic model order.
    pub per_model: Vec<PerModelCalibration>,
    /// Overall mean bias across all usable samples.
    pub overall_mean_bias: Option<f64>,
}
