//! Composition boundaries the Host still owns after ADR 0045 S3.3.
//!
//! The workspace profile is gone: composition owns the provider route the
//! trusted user configuration declares, the context-control and
//! lock-verification decisions, skill consumption, and digest-bound evidence
//! for each. Declarative module records are applied by the CLI directly.
//!
//! Every value here is pure data: no network, no spawn, no live probing, no
//! wall clock.

use std::collections::BTreeMap;
use std::fmt;

pub mod lock;

pub use lock::{
    LockHostIdentity, LockModuleIdentity, LockRenderer, WorkspaceLock,
    create_workspace_lock, create_workspace_lock_v3,
};

use crate::context::{
    ContextControlOutcome, ContextPolicy, evaluate_context_policy,
};
use crate::identity::{CanonicalValue, compute_artifact_digest};
use crate::skills::{
    SkillCatalog, SkillResolution, SkillResolutionEvidence,
    create_skill_resolution_evidence, render_skill_resolution_evidence,
    resolve_skill_selection,
};

/// Maximum provider id length in UTF-8 bytes.
pub(crate) const MAX_PROFILE_PROVIDER_BYTES: usize = 64;
/// Maximum model id length in UTF-8 bytes.
pub const MAX_PROFILE_MODEL_BYTES: usize = 256;
/// Maximum credential length in UTF-8 bytes for the `env:` and bare
/// legacy forms (the whole stored value, e.g. "env:" + a 64-char name).
pub const MAX_PROFILE_CREDENTIAL_BYTES: usize = 70;
/// Maximum `key:` credential value length in UTF-8 bytes (the VALUE
/// after the "key:" prefix, which holds the literal pasted key).
pub const MAX_PROFILE_CREDENTIAL_KEY_BYTES: usize = 4096;
/// Maximum endpoint URL length in UTF-8 bytes.
pub const MAX_PROFILE_ENDPOINT_BYTES: usize = 4096;
/// Maximum model display name length in UTF-8 bytes.
pub const MAX_PROFILE_MODEL_DISPLAY_NAME_BYTES: usize = 256;

/// Returns true when `c` may appear in a provider-route model id: ASCII
/// alphanumeric or one of `.` `_` `-` `/` `:` `@`. This is the single
/// definition of the model-id charset — the write boundary
/// (`siralos-cli::interactive::write_provider_config`) and the TUI form
/// (`siralos-cli::tui`) enforce this predicate rather than a second copy.
#[must_use]
pub fn is_model_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '.'
        || c == '_'
        || c == '-'
        || c == '/'
        || c == ':'
        || c == '@'
}

/// Whether `value` is a well-formed provider-route provider id: non-empty, at most
/// [`MAX_PROFILE_PROVIDER_BYTES`] bytes, and only `[a-z0-9_-]`.
///
/// This is the single definition of the provider-id rule, so the write boundary
/// (`siralos-cli::interactive::write_provider_config`), the TUI provider form,
/// and the credential adapter enforce one predicate instead of a copy each. NUL
/// is refused by the character class, which is why the rule needs no separate
/// NUL arm.
#[must_use]
pub fn is_provider_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PROFILE_PROVIDER_BYTES
        && value.chars().all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || c == '-'
                || c == '_'
        })
}

/// Whether `value` is a well-formed provider-route model id: non-empty, at most
/// [`MAX_PROFILE_MODEL_BYTES`] bytes, no NUL, and every character accepted by
/// [`is_model_id_char`].
#[must_use]
pub fn is_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PROFILE_MODEL_BYTES
        && !value.contains('\0')
        && value.chars().all(is_model_id_char)
}

/// Maximum credential env-var name length in **bytes** (`[A-Z0-9_]{1,64}`).
///
/// [`is_credential_env_name`] measures with `str::len`, which counts bytes. The
/// accepted class is ASCII-only, so bytes and characters coincide here and this
/// bound accepts exactly the names the pattern's `{1,64}` does.
const MAX_CREDENTIAL_ENV_NAME_BYTES: usize = 64;

/// The `env:` name rule implies the whole-value bound: the prefix is 4 bytes and
/// a valid name is at most [`MAX_CREDENTIAL_ENV_NAME_BYTES`]. The assertion keeps
/// the implication true if either bound moves, and records why the whole-value
/// bound cannot fire for a valid `env:` value in `validate_credential_field`.
const _: () = assert!(
    "env:".len() + MAX_CREDENTIAL_ENV_NAME_BYTES
        <= MAX_PROFILE_CREDENTIAL_BYTES
);

/// Whether `value` is a well-formed credential environment-variable name: one
/// to `MAX_CREDENTIAL_ENV_NAME_BYTES` bytes, all `[A-Z0-9_]`.
///
/// This is the NAME rule alone. The `env:` prefix, the whole-value byte bound
/// ([`MAX_PROFILE_CREDENTIAL_BYTES`]), the `key:` form and the bare legacy form
/// are route-level concerns and are deliberately not part of it.
#[must_use]
pub fn is_credential_env_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CREDENTIAL_ENV_NAME_BYTES
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Whether `value` starts with an `https://` or `http://` scheme.
///
/// This is one *clause* of the endpoint rule, not the rule: the endpoint rule
/// has four clauses and four distinct messages, so the CLI write guard, the TUI
/// form and this crate's route validator each keep their own clause order and
/// wording and share only the tests.
#[must_use]
pub fn has_http_scheme(value: &str) -> bool {
    value.starts_with("https://") || value.starts_with("http://")
}

/// Validate the bounded HTTP(S) endpoint shape without normalizing or
/// resolving it. Endpoints may contain a path and a query string, but not
/// userinfo, a fragment, control characters, or an empty/malformed
/// authority.
#[must_use]
pub fn is_valid_http_endpoint(value: &str) -> bool {
    if !has_http_scheme(value)
        || value.chars().any(char::is_control)
        || value.chars().any(char::is_whitespace)
        || value.contains('#')
    {
        return false;
    }
    let authority = value
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?']).next().unwrap_or_default())
        .unwrap_or_default();
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains('[') != authority.contains(']')
    {
        return false;
    }
    if let Some(end) = authority.strip_prefix('[') {
        let Some(close) = end.find(']') else {
            return false;
        };
        if close == 0 || end[close + 1..].contains('[') {
            return false;
        }
        let suffix = &end[close + 1..];
        if !suffix.is_empty() {
            let Some(port) = suffix.strip_prefix(':') else {
                return false;
            };
            if port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<u16>().is_err()
            {
                return false;
            }
        }
    } else {
        let has_port_separator = authority.contains(':');
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port),
            None => (authority, ""),
        };
        if host.is_empty() || host.contains(['[', ']', ':']) {
            return false;
        }
        if has_port_separator
            && (port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<u16>().is_err())
        {
            return false;
        }
    }
    true
}

/// Whether every character of `value` is non-control.
///
/// One clause of the model-display-name rule. An empty value is printable, so
/// a rule that treats emptiness separately must keep doing so.
#[must_use]
pub fn is_printable(value: &str) -> bool {
    value.chars().all(|c| !c.is_control())
}

/// The provider API protocol — additive, absent-transparent (default openai-completions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protocol {
    /// OpenAI chat completions — POST {base}/chat/completions with Bearer auth (default).
    #[default]
    OpenAiCompletions,
    /// OpenAI responses — POST {base}/responses with Bearer auth.
    OpenAiResponses,
    /// Anthropic messages — POST {base}/v1/messages with x-api-key + anthropic-version.
    AnthropicMessages,
}

impl Protocol {
    /// Parse a protocol string — closed set: openai-completions, openai-responses, anthropic-messages.
    /// Legacy aliases accepted: "openai-compatible" -> OpenAiCompletions, "anthropic" -> AnthropicMessages.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openai-completions" => Some(Self::OpenAiCompletions),
            "openai-responses" => Some(Self::OpenAiResponses),
            "anthropic-messages" => Some(Self::AnthropicMessages),
            "openai-compatible" => Some(Self::OpenAiCompletions),
            "anthropic" => Some(Self::AnthropicMessages),
            _ => None,
        }
    }

    /// Stable string for the protocol.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
        }
    }
}

/// The provider route the trusted user configuration declares (S3.1).
///
/// The route — provider, model, credential, endpoint, protocol, model display
/// name, and the replay flags — moved out of the workspace `[profile]` table
/// into `~/.siralos/config.json` (ADR 0045, S3.1). This is the ONE validated
/// shape both boundaries reuse: the user-config parser builds it, and
/// [`ProviderRoute::validate`] applies the same bounds and the same
/// record/replay mutual exclusion the retired profile fields used.
///
/// `Debug` never renders the credential — it prints `[REDACTED]` — and no
/// diagnostic derived from this value may echo it.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderRoute {
    /// Optional bounded provider id.
    pub provider: Option<String>,
    /// Optional bounded model id.
    pub model: Option<String>,
    /// Optional credential reference (`env:NAME`, `key:VALUE`, or a bare
    /// legacy env name). Never rendered.
    pub credential: Option<String>,
    /// Optional bounded HTTP(S) endpoint.
    pub endpoint: Option<String>,
    /// Wire protocol that selects the provider's POST path.
    pub protocol: Protocol,
    /// Optional bounded, printable model display name.
    pub model_display_name: Option<String>,
    /// Whether the session records provider traffic to the workspace store.
    pub record_replay: bool,
    /// Whether the session composes a replay provider over that store.
    pub replay: bool,
}

impl fmt::Debug for ProviderRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderRoute")
            .field("provider", &self.provider.as_ref().map(|_| "[PROJECTED]"))
            .field("model", &self.model.as_ref().map(|_| "[PROJECTED]"))
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "[REDACTED]"),
            )
            .field("endpoint", &self.endpoint.as_ref().map(|_| "[CONFIGURED]"))
            .field("protocol", &self.protocol)
            .field(
                "model_display_name",
                &self.model_display_name.as_ref().map(|_| "[PROJECTED]"),
            )
            .field("record_replay", &self.record_replay)
            .field("replay", &self.replay)
            .finish()
    }
}

impl Default for ProviderRoute {
    fn default() -> Self {
        Self::absent()
    }
}

impl ProviderRoute {
    /// The absent route: nothing declared, the default protocol, and both
    /// replay flags off.
    #[must_use]
    pub fn absent() -> Self {
        Self {
            provider: None,
            model: None,
            credential: None,
            endpoint: None,
            protocol: Protocol::default(),
            model_display_name: None,
            record_replay: false,
            replay: false,
        }
    }

    /// Whether the route declares nothing at all.
    #[must_use]
    pub fn is_absent(&self) -> bool {
        self.provider.is_none()
            && self.model.is_none()
            && self.credential.is_none()
            && self.endpoint.is_none()
            && self.protocol == Protocol::default()
            && self.model_display_name.is_none()
            && !self.record_replay
            && !self.replay
    }

    /// Validate every route field with the same bounds, shapes, and mutual
    /// exclusion the retired `[profile]` fields used.
    ///
    /// # Errors
    ///
    /// Returns [`CompositionValidationError`] for an empty/oversized/malformed
    /// provider, model, credential, endpoint, or display name, and for a
    /// route that sets both `recordReplay` and `replay`.
    pub fn validate(&self) -> Result<(), CompositionValidationError> {
        validate_provider_field(&self.provider)?;
        validate_model_field(&self.model)?;
        validate_credential_field(&self.credential)?;
        validate_endpoint_field(&self.endpoint)?;
        validate_model_display_name_field(&self.model_display_name)?;
        if self.record_replay && self.replay {
            return Err(CompositionValidationError {
                message: "The provider route cannot set both recordReplay and replay; they are contradictory.".to_owned(),
            });
        }
        Ok(())
    }
}

/// A typed validation failure on a composition boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionValidationError {
    /// Deterministic, human-readable reason.
    pub message: String,
}

fn validate_endpoint_field(
    endpoint: &Option<String>,
) -> Result<(), CompositionValidationError> {
    let Some(value) = endpoint else {
        return Ok(());
    };
    if value.is_empty() || value.len() > MAX_PROFILE_ENDPOINT_BYTES {
        return Err(CompositionValidationError {
            message: format!(
                "The endpoint exceeds the {MAX_PROFILE_ENDPOINT_BYTES}-byte bound or is empty."
            ),
        });
    }
    if !is_valid_http_endpoint(value) {
        return Err(CompositionValidationError {
            message: "An endpoint must be a valid HTTP(S) URL with an authority and no userinfo, fragment, or controls.".to_owned(),
        });
    }
    Ok(())
}

fn validate_provider_field(
    provider: &Option<String>,
) -> Result<(), CompositionValidationError> {
    let Some(value) = provider else {
        return Ok(());
    };
    if value.is_empty() || value.len() > MAX_PROFILE_PROVIDER_BYTES {
        return Err(CompositionValidationError {
            message: format!(
                "The provider exceeds the {MAX_PROFILE_PROVIDER_BYTES}-byte bound or is empty."
            ),
        });
    }
    if value.contains('\0') {
        return Err(CompositionValidationError {
            message: "A provider must not contain NUL.".to_owned(),
        });
    }
    if !is_provider_id(value) {
        return Err(CompositionValidationError {
            message: "A provider must match [a-z0-9_-]{1,64}.".to_owned(),
        });
    }
    Ok(())
}

fn validate_model_field(
    model: &Option<String>,
) -> Result<(), CompositionValidationError> {
    let Some(value) = model else {
        return Ok(());
    };
    if value.is_empty() || value.len() > MAX_PROFILE_MODEL_BYTES {
        return Err(CompositionValidationError {
            message: format!(
                "The model exceeds the {MAX_PROFILE_MODEL_BYTES}-byte bound or is empty."
            ),
        });
    }
    if value.contains('\0') {
        return Err(CompositionValidationError {
            message: "A model must not contain NUL.".to_owned(),
        });
    }
    if !is_model_id(value) {
        return Err(CompositionValidationError {
            message: "A model must match [a-zA-Z0-9._/:@-]{1,256}.".to_owned(),
        });
    }
    Ok(())
}

fn validate_credential_field(
    credential: &Option<String>,
) -> Result<(), CompositionValidationError> {
    let Some(value) = credential else {
        return Ok(());
    };
    if value.contains('\0') {
        return Err(CompositionValidationError {
            message: "A credential must not contain NUL.".to_owned(),
        });
    }
    if let Some(name) = value.strip_prefix("env:") {
        // The name rule leads. The whole-value bound is derived from it
        // (asserted above: `4 + 64 <= 70`), so it can only fire once the name
        // rule has already failed, and it would then name a rule the user
        // cannot act on while the write boundary reports the name rule for the
        // same input. Keeping the check after the name test preserves the
        // documented `env:` bound, and the assertion above fails the build
        // rather than letting either bound become silently meaningless.
        if !is_credential_env_name(name) {
            return Err(CompositionValidationError {
                message: "A credential env name must match [A-Z0-9_]{1,64} after \"env:\".".to_owned(),
            });
        }
        if value.len() > MAX_PROFILE_CREDENTIAL_BYTES {
            return Err(CompositionValidationError {
                message: format!(
                    "The credential exceeds the {MAX_PROFILE_CREDENTIAL_BYTES}-byte bound."
                ),
            });
        }
        return Ok(());
    }
    if let Some(inner) = value.strip_prefix("key:") {
        if inner.is_empty() {
            return Err(CompositionValidationError {
                message: "A credential must be \"env:NAME\" or \"key:VALUE\" where VALUE is non-empty.".to_owned(),
            });
        }
        if inner.len() > MAX_PROFILE_CREDENTIAL_KEY_BYTES {
            return Err(CompositionValidationError {
                message: format!(
                    "The credential key value exceeds the {MAX_PROFILE_CREDENTIAL_KEY_BYTES}-byte bound."
                ),
            });
        }
        // `key:` holds the literal value; no further charset restriction beyond the value bound and NUL already checked.
        return Ok(());
    }
    // Bare legacy compat: treat bare env name as env var lookup.
    if is_credential_env_name(value) {
        return Ok(());
    }
    Err(CompositionValidationError {
        message: "A credential must be \"env:NAME\" or \"key:VALUE\" where NAME matches [A-Z0-9_]{1,64}.".to_owned(),
    })
}

fn validate_model_display_name_field(
    model_display_name: &Option<String>,
) -> Result<(), CompositionValidationError> {
    let Some(value) = model_display_name else {
        return Ok(());
    };
    if value.len() > MAX_PROFILE_MODEL_DISPLAY_NAME_BYTES {
        return Err(CompositionValidationError {
            message: format!(
                "The model display name exceeds the {MAX_PROFILE_MODEL_DISPLAY_NAME_BYTES}-byte bound."
            ),
        });
    }
    if value.contains('\0') {
        return Err(CompositionValidationError {
            message: "A model display name must not contain NUL.".to_owned(),
        });
    }
    if !is_printable(value) {
        return Err(CompositionValidationError {
            message: "A model display name must be printable.".to_owned(),
        });
    }
    Ok(())
}

/// The composition-level context-control decision (Stage 5.8, decision
/// 54): the frozen Stage 5.3 evaluation applied to the session's content
/// claim, where an absent control is transparent (`Live`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextControlDecision {
    /// The typed outcome from the frozen 5.3 evaluation.
    pub outcome: ContextControlOutcome,
    /// Truthful, report-safe reason; `None` when the claim is fresh.
    pub reason: Option<String>,
}

/// Decide the session's context claim under the workspace document's
/// control (S3.2). `None` (no control declared, or a document that did not
/// validate) is transparent: the claim behaves exactly as `Live`.
#[must_use]
pub fn decide_context_control(
    policy: Option<&ContextPolicy>,
    actual_digest: &str,
) -> ContextControlDecision {
    let outcome = match policy {
        None => evaluate_context_policy(&ContextPolicy::Live, actual_digest),
        Some(control) => evaluate_context_policy(control, actual_digest),
    };
    let reason = match &outcome {
        ContextControlOutcome::Fresh { .. } => None,
        ContextControlOutcome::Stale { expected, actual } => Some(format!(
            "the pinned content changed: expected {expected}, observed {actual}; the claim stays labelled"
        )),
        ContextControlOutcome::Blocked { expected, actual } => Some(format!(
            "the frozen content changed: expected {expected}, observed {actual}; the claim is refused"
        )),
    };
    ContextControlDecision { outcome, reason }
}

/// Digest-bound evidence for one context-control decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextControlDecisionEvidence {
    /// The disposition token: `fresh`, `stale`, or `blocked`.
    pub disposition: String,
    /// The bound decision digest.
    pub control_digest: String,
    /// Truthful reason; `None` when the claim is fresh.
    pub reason: Option<String>,
    /// `"absent"` or `"present"`: whether a control was declared.
    pub control: String,
}

/// Create digest-bound evidence for a context-control decision.
///
/// # Errors
///
/// Returns [`CompositionValidationError`] when the digest primitive fails.
pub fn create_context_control_decision_evidence(
    decision: &ContextControlDecision,
    control_present: bool,
) -> Result<ContextControlDecisionEvidence, CompositionValidationError> {
    let payload = CanonicalValue::Object(BTreeMap::from([
        (
            "control".to_owned(),
            CanonicalValue::Str(
                if control_present { "present" } else { "absent" }.to_owned(),
            ),
        ),
        (
            "disposition".to_owned(),
            CanonicalValue::Str(decision.outcome.disposition().to_owned()),
        ),
        (
            "reason".to_owned(),
            match &decision.reason {
                Some(reason) => CanonicalValue::Str(reason.clone()),
                None => CanonicalValue::Null,
            },
        ),
    ]));
    let control_digest =
        compute_artifact_digest("ContextControlDecisionEvidence", 1, &payload)
            .map_err(|error| CompositionValidationError {
                message: error.message,
            })?
            .value;
    Ok(ContextControlDecisionEvidence {
        disposition: decision.outcome.disposition().to_owned(),
        control_digest,
        reason: decision.reason.clone(),
        control: if control_present {
            "present".to_owned()
        } else {
            "absent".to_owned()
        },
    })
}

/// Deterministic report-safe rendering of context-control evidence.
#[must_use]
pub fn render_context_control_decision(
    evidence: &ContextControlDecisionEvidence,
) -> String {
    if evidence.control == "absent" {
        return "context claim unbound".to_owned();
    }
    let base = format!("context claim {}", evidence.disposition);
    match &evidence.reason {
        Some(reason) => format!("{base} ({reason})"),
        None => base,
    }
}

/// What the loading side learned about the on-disk lock (Stage 5.9,
/// decision 55): missing (no lock file), trusted (a well-formed lock
/// whose re-derived digest is carried), or untrusted (the adapter
/// refused the lock; the truthful reason is carried).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredLockDigest {
    /// No lock file exists.
    Missing,
    /// A well-formed stored lock; its re-derived digest.
    Trusted(String),
    /// The stored lock is not trusted; the truthful reason.
    Untrusted(String),
}

/// The typed lock-verification outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockVerificationOutcome {
    /// No on-disk lock: verification is transparent.
    Missing,
    /// The stored digest matches the recomputed one.
    Current,
    /// The stored digest drifted from the recomputed one.
    Stale,
    /// The stored lock is untrusted (corrupt or out of bounds).
    Invalid,
}

impl LockVerificationOutcome {
    /// Stable disposition token for evidence and wire output.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Invalid => "invalid",
        }
    }
}

/// The result of verifying the on-disk lock against the recomputed
/// current lock. The lock never gates authority: every outcome is
/// advisory, and the session proceeds on live Host state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockVerificationDecision {
    /// The typed outcome.
    pub outcome: LockVerificationOutcome,
    /// Truthful, report-safe reason; `None` when missing/current.
    pub reason: Option<String>,
}

/// Decide the session's lock verification. `Missing` is transparent;
/// a trusted digest equal to the recomputed one is current; any other
/// trusted digest is stale with expected/actual; an untrusted lock is
/// invalid with the adapter's truthful reason.
#[must_use]
pub fn decide_lock_verification(
    stored: StoredLockDigest,
    current_digest: &str,
) -> LockVerificationDecision {
    match stored {
        StoredLockDigest::Missing => LockVerificationDecision {
            outcome: LockVerificationOutcome::Missing,
            reason: None,
        },
        StoredLockDigest::Untrusted(reason) => LockVerificationDecision {
            outcome: LockVerificationOutcome::Invalid,
            reason: Some(format!(
                "the on-disk lock could not be trusted: {reason}"
            )),
        },
        StoredLockDigest::Trusted(digest) => {
            if digest == current_digest {
                LockVerificationDecision {
                    outcome: LockVerificationOutcome::Current,
                    reason: None,
                }
            } else {
                LockVerificationDecision {
                    outcome: LockVerificationOutcome::Stale,
                    reason: Some(format!(
                        "the on-disk lock does not match the recomputed workspace lock: expected {current_digest}, actual {digest}"
                    )),
                }
            }
        }
    }
}

/// Digest-bound evidence for one lock-verification decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockVerificationEvidence {
    /// The typed decision string.
    pub decision: String,
    /// The recomputed current lock digest.
    pub lock_digest: String,
    /// Truthful reason; `None` when missing/current.
    pub reason: Option<String>,
    /// The bound decision digest.
    pub verification_digest: String,
}

/// Create digest-bound evidence for a lock-verification decision.
///
/// # Errors
///
/// Returns [`CompositionValidationError`] when the digest primitive fails.
pub fn create_lock_verification_evidence(
    decision: &LockVerificationDecision,
    current_digest: &str,
) -> Result<LockVerificationEvidence, CompositionValidationError> {
    let payload = CanonicalValue::Object(BTreeMap::from([
        (
            "decision".to_owned(),
            CanonicalValue::Str(decision.outcome.as_str().to_owned()),
        ),
        (
            "reason".to_owned(),
            match &decision.reason {
                Some(reason) => CanonicalValue::Str(reason.clone()),
                None => CanonicalValue::Null,
            },
        ),
    ]));
    let verification_digest =
        compute_artifact_digest("LockVerificationEvidence", 1, &payload)
            .map_err(|error| CompositionValidationError {
                message: error.message,
            })?
            .value;
    Ok(LockVerificationEvidence {
        decision: decision.outcome.as_str().to_owned(),
        lock_digest: current_digest.to_owned(),
        reason: decision.reason.clone(),
        verification_digest,
    })
}

/// Deterministic report-safe rendering of lock-verification evidence.
#[must_use]
pub fn render_lock_verification_evidence(
    evidence: &LockVerificationEvidence,
) -> String {
    match evidence.decision.as_str() {
        "missing" => "lock verification missing (transparent)".to_owned(),
        "current" => "lock verified current".to_owned(),
        other => match &evidence.reason {
            Some(reason) => format!("lock {other} ({reason})"),
            None => format!("lock {other}"),
        },
    }
}

/// The session-side skill-catalog state fed to the consumption
/// decision (Stage 5.10, decision 56): the workspace declares no
/// skills directory, or it loads a validated catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillCatalogState<'a> {
    /// No `.siralos/skills` directory: nothing can bind.
    Absent,
    /// The validated workspace catalog.
    Loaded(&'a SkillCatalog),
}

/// The typed skill-consumption outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillConsumptionOutcome {
    /// Nothing binds (no selection, empty selection, or no catalog).
    None,
    /// Every selected skill bound to the catalog.
    Bound,
    /// Some selected skills are not declared by the workspace.
    Unknown,
}

impl SkillConsumptionOutcome {
    /// Stable disposition token for evidence and wire output.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Bound => "bound",
            Self::Unknown => "unknown",
        }
    }
}

/// The result of consuming the frozen 5.6 skill seam at a session
/// boundary. Guidance only: the decision can never add capability,
/// Tool, or permission, and absent inputs are transparent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillConsumptionDecision {
    /// The typed outcome.
    pub outcome: SkillConsumptionOutcome,
    /// The frozen 5.6 resolution underneath the decision.
    pub resolution: SkillResolution,
}

/// Decide the session's skill consumption. Absent selection or an
/// absent catalog binds nothing (transparent); otherwise the frozen
/// opt-in intersection applies and unknown selections surface
/// truthfully as the `unknown` outcome.
#[must_use]
pub fn compose_skill_consumption(
    selected: Option<&[String]>,
    catalog: SkillCatalogState<'_>,
) -> SkillConsumptionDecision {
    let resolution = match (catalog, selected) {
        (SkillCatalogState::Absent, _) | (_, None) => {
            SkillResolution { bound: Vec::new(), unknown: Vec::new() }
        }
        (SkillCatalogState::Loaded(catalog), Some(selected)) => {
            resolve_skill_selection(catalog, Some(selected))
        }
    };
    let outcome =
        if resolution.unknown.is_empty() && resolution.bound.is_empty() {
            SkillConsumptionOutcome::None
        } else if resolution.unknown.is_empty() {
            SkillConsumptionOutcome::Bound
        } else {
            SkillConsumptionOutcome::Unknown
        };
    SkillConsumptionDecision { outcome, resolution }
}

/// Digest-bound evidence for one skill-consumption decision. Like the
/// 5.6 evidence it binds, the payload literally carries
/// `authority = none`: the digest is only valid for a consumption that
/// grants no capability at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillConsumptionEvidence {
    /// The typed outcome string.
    pub outcome: String,
    /// The frozen 5.6 resolution evidence underneath the decision.
    pub resolution: SkillResolutionEvidence,
    /// The bound consumption digest.
    pub consumption_digest: String,
}

/// Create digest-bound evidence for a skill-consumption decision.
///
/// # Errors
///
/// Returns [`CompositionValidationError`] when the digest primitive fails.
pub fn create_skill_consumption_evidence(
    decision: &SkillConsumptionDecision,
) -> Result<SkillConsumptionEvidence, CompositionValidationError> {
    let resolution = create_skill_resolution_evidence(&decision.resolution)
        .map_err(|error| CompositionValidationError {
            message: error.message,
        })?;
    let payload = CanonicalValue::Object(BTreeMap::from([
        ("authority".to_owned(), CanonicalValue::Str("none".to_owned())),
        (
            "outcome".to_owned(),
            CanonicalValue::Str(decision.outcome.as_str().to_owned()),
        ),
        (
            "resolutionDigest".to_owned(),
            CanonicalValue::Str(resolution.resolution_digest.clone()),
        ),
    ]));
    let consumption_digest =
        compute_artifact_digest("SkillConsumptionEvidence", 1, &payload)
            .map_err(|error| CompositionValidationError {
                message: error.message,
            })?
            .value;
    Ok(SkillConsumptionEvidence {
        outcome: decision.outcome.as_str().to_owned(),
        resolution,
        consumption_digest,
    })
}

/// Deterministic report-safe rendering of skill-consumption evidence.
#[must_use]
pub fn render_skill_consumption_evidence(
    evidence: &SkillConsumptionEvidence,
) -> String {
    match evidence.outcome.as_str() {
        "none" => "skills none (guidance only)".to_owned(),
        other => format!(
            "skills {other} {}",
            render_skill_resolution_evidence(&evidence.resolution)
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::ProviderRoute;

    #[test]
    fn endpoint_shape_accepts_query_and_refuses_userinfo_and_fragment() {
        use super::is_valid_http_endpoint;
        assert!(is_valid_http_endpoint("https://api.example.com/v1"));
        assert!(is_valid_http_endpoint(
            "https://gateway.example.com/v1/chat/completions?api-version=2024-02-15-preview"
        ));
        assert!(is_valid_http_endpoint("https://host.example?x=1"));
        assert!(!is_valid_http_endpoint("https://user:pass@example.com/v1"));
        assert!(!is_valid_http_endpoint("https://example.com/v1#frag"));
        assert!(!is_valid_http_endpoint("https://example.com/v1?a=1#frag"));
    }

    #[test]
    fn provider_route_rejects_record_and_replay_together() {
        // The mutual exclusion moved with the fields: the route is the one
        // validated shape, so a route that sets both flags is refused here.
        let route = ProviderRoute {
            provider: Some("example".to_owned()),
            model: Some("example/model".to_owned()),
            record_replay: true,
            replay: true,
            ..ProviderRoute::absent()
        };
        let error = route.validate().expect_err("contradictory flags refused");
        assert!(
            error.message.contains("both recordReplay and replay"),
            "{}",
            error.message
        );
    }

    #[test]
    fn model_id_rule_accepts_provider_ids_and_bounds() {
        fn record_with_model(model: Option<String>) -> ProviderRoute {
            ProviderRoute { model, ..ProviderRoute::absent() }
        }
        let accepted: Vec<String> = vec![
            "model-a".to_owned(),
            "gpt-4o".to_owned(),
            "example/model-a".to_owned(),
            "example/model-b:free".to_owned(),
            "openai/gpt-4o@2024-08-06".to_owned(),
            "a".repeat(super::MAX_PROFILE_MODEL_BYTES),
        ];
        for id in &accepted {
            record_with_model(Some(id.clone()))
                .validate()
                .expect("provider-issued model id accepted");
        }
        let rejected: Vec<String> = vec![
            String::new(),
            "a".repeat(super::MAX_PROFILE_MODEL_BYTES + 1),
            "has space".to_owned(),
        ];
        for id in &rejected {
            let error = record_with_model(Some(id.clone()))
                .validate()
                .expect_err("invalid model id refused");
            assert!(
                error.message.contains("256"),
                "rejection must state the enforced bound, got: {}",
                error.message
            );
        }
        let nul_error = record_with_model(Some("ab\0cd".to_owned()))
            .validate()
            .expect_err("NUL refused");
        assert!(
            nul_error.message.contains("NUL"),
            "NUL rejection must say so, got: {}",
            nul_error.message
        );
    }

    #[test]
    fn lock_resolution_is_deterministic_and_sorted() {
        let mk = |id: &str, digest: &str| super::lock::LockModuleIdentity {
            id: id.to_owned(),
            path: format!("{id}.wasm"),
            digest: digest.to_owned(),
        };
        let low = "a".repeat(64);
        let high = "b".repeat(64);
        let profile = "c".repeat(64);
        let first = super::lock::create_workspace_lock(
            Some(&profile),
            &[mk("zeta", &low), mk("alpha", &high)],
        )
        .expect("lock");
        let second = super::lock::create_workspace_lock(
            Some(&profile),
            &[mk("alpha", &high), mk("zeta", &low)],
        )
        .expect("lock");
        assert_eq!(first.lock_digest, second.lock_digest);
        assert_eq!(first.modules[0].id, "alpha");
        assert_eq!(first.modules[1].id, "zeta");
        assert_eq!(first.profile_digest.as_deref(), Some(profile.as_str()));
        let absent =
            super::lock::create_workspace_lock(None, &[]).expect("lock");
        assert_eq!(absent.modules.len(), 0);
        assert!(absent.profile_digest.is_none());
        assert_ne!(absent.lock_digest, first.lock_digest);
    }

    #[test]
    fn lock_rejects_malformed_identities() {
        let good = "a".repeat(64);
        let error = super::lock::create_workspace_lock(Some("nothex"), &[])
            .expect_err("profile digest refused");
        assert!(error.message.contains("64 lowercase hex"));
        let error = super::lock::create_workspace_lock(
            None,
            &[
                super::lock::LockModuleIdentity {
                    id: "dup".to_owned(),
                    path: "a.wasm".to_owned(),
                    digest: good.clone(),
                },
                super::lock::LockModuleIdentity {
                    id: "dup".to_owned(),
                    path: "b.wasm".to_owned(),
                    digest: good.clone(),
                },
            ],
        )
        .expect_err("duplicate refused");
        assert!(error.message.contains("more than once"));
        let error = super::lock::create_workspace_lock(
            None,
            &[super::lock::LockModuleIdentity {
                id: String::new(),
                path: "a.wasm".to_owned(),
                digest: good,
            }],
        )
        .expect_err("empty id refused");
        assert!(error.message.contains("1..=64 bytes"));
    }

    #[test]
    fn skill_consumption_binds_guidance_only_and_transparently() {
        use super::{
            SkillCatalogState, SkillConsumptionOutcome,
            compose_skill_consumption, create_skill_consumption_evidence,
            render_skill_consumption_evidence,
        };
        use crate::skills::{SkillCatalog, SkillDefinition};
        let catalog = SkillCatalog::new(vec![
            SkillDefinition::new("alpha", "guidance for alpha")
                .expect("skill"),
            SkillDefinition::new("guest", "guidance for guest")
                .expect("skill"),
        ])
        .expect("catalog");
        let loaded = SkillCatalogState::Loaded(&catalog);

        // Absent selection binds nothing (transparent).
        let none = compose_skill_consumption(None, loaded);
        assert_eq!(none.outcome, SkillConsumptionOutcome::None);
        // An absent catalog binds nothing even with a selection.
        let absent = compose_skill_consumption(
            Some(&["alpha".to_owned()]),
            SkillCatalogState::Absent,
        );
        assert_eq!(absent.outcome, SkillConsumptionOutcome::None);

        // A full selection binds every skill (guidance only).
        let bound = compose_skill_consumption(
            Some(&["guest".to_owned(), "alpha".to_owned()]),
            SkillCatalogState::Loaded(&catalog),
        );
        assert_eq!(bound.outcome, SkillConsumptionOutcome::Bound);
        assert_eq!(bound.resolution.bound.len(), 2);
        assert_eq!(bound.resolution.bound[0].name, "alpha");

        // Unknown selections surface truthfully; the bound subset applies.
        let unknown = compose_skill_consumption(
            Some(&["alpha".to_owned(), "ghost".to_owned()]),
            SkillCatalogState::Loaded(&catalog),
        );
        assert_eq!(unknown.outcome, SkillConsumptionOutcome::Unknown);
        assert_eq!(unknown.resolution.unknown, vec!["ghost".to_owned()]);
        assert_eq!(unknown.resolution.bound.len(), 1);

        // Evidence is digest-bound, carries authority = none transitively,
        // and renders deterministically.
        let evidence =
            create_skill_consumption_evidence(&bound).expect("evidence");
        assert_eq!(evidence.outcome, "bound");
        assert_eq!(
            evidence.consumption_digest,
            create_skill_consumption_evidence(&bound)
                .expect("evidence")
                .consumption_digest
        );
        assert_ne!(
            evidence.consumption_digest,
            create_skill_consumption_evidence(&none)
                .expect("evidence")
                .consumption_digest
        );
        assert_eq!(
            render_skill_consumption_evidence(
                &create_skill_consumption_evidence(&none).expect("evidence"),
            ),
            "skills none (guidance only)"
        );
        assert_eq!(
            render_skill_consumption_evidence(&evidence),
            "skills bound bound skills=2 (guidance only)"
        );
    }
    #[test]
    fn lock_verification_never_gates_and_reports_truthfully() {
        use super::{
            LockVerificationOutcome, StoredLockDigest,
            create_lock_verification_evidence, decide_lock_verification,
            render_lock_verification_evidence,
        };
        let current = "a".repeat(64);
        let drifted = "b".repeat(64);

        // Missing is transparent; the session proceeds unchanged.
        let missing =
            decide_lock_verification(StoredLockDigest::Missing, &current);
        assert_eq!(missing.outcome, LockVerificationOutcome::Missing);
        assert_eq!(missing.reason, None);

        // A matching trusted digest is current.
        let current_outcome = decide_lock_verification(
            StoredLockDigest::Trusted(current.clone()),
            &current,
        );
        assert_eq!(current_outcome.outcome, LockVerificationOutcome::Current);
        assert_eq!(current_outcome.reason, None);

        // Any other trusted digest is stale with expected/actual.
        let stale = decide_lock_verification(
            StoredLockDigest::Trusted(drifted.clone()),
            &current,
        );
        assert_eq!(stale.outcome, LockVerificationOutcome::Stale);
        assert!(stale
            .reason
            .as_deref()
            .is_some_and(|reason| {
                reason.starts_with("the on-disk lock does not match the recomputed workspace lock: expected ")
                    && reason.ends_with(&format!("actual {drifted}"))
            }));

        // An untrusted lock is invalid with the truthful reason.
        let invalid = decide_lock_verification(
            StoredLockDigest::Untrusted("corrupt".to_owned()),
            &current,
        );
        assert_eq!(invalid.outcome, LockVerificationOutcome::Invalid);
        assert_eq!(
            invalid.reason.as_deref(),
            Some("the on-disk lock could not be trusted: corrupt")
        );

        // Evidence is digest-bound and renders deterministically.
        let evidence = create_lock_verification_evidence(&stale, &current)
            .expect("evidence");
        assert_eq!(evidence.decision, "stale");
        assert_eq!(evidence.lock_digest, current);
        assert_eq!(
            evidence.verification_digest,
            create_lock_verification_evidence(&stale, &current)
                .expect("evidence")
                .verification_digest
        );
        let moved = decide_lock_verification(
            StoredLockDigest::Trusted("c".repeat(64)),
            &current,
        );
        assert_ne!(
            evidence.verification_digest,
            create_lock_verification_evidence(&moved, &current)
                .expect("evidence")
                .verification_digest
        );
        assert_eq!(
            render_lock_verification_evidence(
                &create_lock_verification_evidence(&missing, &current)
                    .expect("evidence"),
            ),
            "lock verification missing (transparent)"
        );
        assert_eq!(
            render_lock_verification_evidence(
                &create_lock_verification_evidence(&current_outcome, &current)
                    .expect("evidence"),
            ),
            "lock verified current"
        );
        assert!(
            render_lock_verification_evidence(&evidence)
                .starts_with("lock stale (the on-disk lock does not match")
        );
    }
    #[test]
    fn context_control_narrowing_and_refusal() {
        use super::{
            create_context_control_decision_evidence, decide_context_control,
            render_context_control_decision,
        };
        use crate::context::ContextPolicy;
        let bound = "a".repeat(64);
        let other = "b".repeat(64);
        // Absent control is transparent: the claim behaves as Live.
        let absent = decide_context_control(None, &other);
        assert_eq!(absent.outcome.disposition(), "fresh");
        assert_eq!(absent.reason, None);
        // Pinned current: fresh and digest-bound.
        let policy =
            ContextPolicy::new("pinned", Some(&bound)).expect("policy");
        let current = decide_context_control(Some(&policy), &bound);
        assert_eq!(current.outcome.disposition(), "fresh");
        assert_eq!(current.reason, None);
        // Pinned stale: usable but labelled with expected/actual.
        let stale = decide_context_control(Some(&policy), &other);
        assert_eq!(stale.outcome.disposition(), "stale");
        assert!(
            stale
                .reason
                .as_deref()
                .unwrap_or("")
                .starts_with("the pinned content changed: expected ")
        );
        assert!(stale.reason.as_deref().unwrap_or("").contains(&other));
        // Frozen stale: refused with expected/actual.
        let frozen =
            ContextPolicy::new("frozen", Some(&bound)).expect("policy");
        let blocked = decide_context_control(Some(&frozen), &other);
        assert_eq!(blocked.outcome.disposition(), "blocked");
        assert!(
            blocked
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("the claim is refused")
        );
        // Evidence binds control presence, disposition, and reason.
        let evidence = create_context_control_decision_evidence(&stale, true)
            .expect("evidence");
        assert_eq!(evidence.disposition, "stale");
        assert_eq!(evidence.control, "present");
        assert_eq!(
            render_context_control_decision(&evidence),
            format!(
                "context claim stale ({})",
                stale.reason.as_deref().unwrap_or("")
            ),
        );
        let transparent =
            create_context_control_decision_evidence(&absent, false)
                .expect("evidence");
        assert_eq!(
            render_context_control_decision(&transparent),
            "context claim unbound"
        );
        // Evidence digest moves with the decision payload.
        let fresh_bound =
            create_context_control_decision_evidence(&current, true)
                .expect("evidence");
        assert_ne!(evidence.control_digest, fresh_bound.control_digest);
    }
    #[test]
    fn credential_env_name_rule_is_reported_before_the_whole_value_bound() {
        // A 67-character name is 71 bytes with the "env:" prefix, so the
        // whole-value bound and the name rule both fail. The name rule is the
        // actionable one — the write boundary already reports it first — so
        // both paths must name the same rule for the same input.
        let route = ProviderRoute {
            provider: Some("openai".to_owned()),
            model: Some("gpt-4o".to_owned()),
            credential: Some(format!("env:{}", "A".repeat(67))),
            ..ProviderRoute::absent()
        };
        let error = route.validate().expect_err("over-long env name refused");
        assert!(
            error.message.contains("[A-Z0-9_]{1,64}"),
            "the name rule must be reported first, got: {}",
            error.message
        );
        assert!(
            !error.message.contains("70-byte"),
            "the derived whole-value bound must not lead, got: {}",
            error.message
        );
    }
}
