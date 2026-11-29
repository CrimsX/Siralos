//! Transcript and diagnostic formatting: provider/model lines,
//! redaction helpers, segment rendering, and transient status text.

use super::{
    ContextPolicy, HostCredential, InteractiveError, Path, PermissionPolicy,
    SegmentInput, SiralosApplication, Stability, TerminalSanitizer, TuiState,
    WorkerEvent, WorkspaceDocumentLoad, decide_context_control,
    format_context_status, format_tool_projection, format_tools,
    sanitize_for_display,
};
use crate::output::{format_context_reduction, format_context_sources};

/// Render host-owned startup notices for the owned writer.
///
/// Every notice crosses the terminal sanitizer even though production
/// notices are static host strings: the single output boundary is
/// structural, not content-dependent. Each notice renders on its own
/// line.
pub(crate) fn render_startup_notices(notices: &[String]) -> String {
    let mut out = String::new();
    for notice in notices {
        out.push_str(&sanitize_for_display(notice));
        out.push('\n');
    }
    out
}

/// Render one approval request as sanitized content lines, shared
/// by both frontends (each adds its own chrome: the stdio verdict
/// prompt, the TUI modal frame).
///
/// Preview text is model-proposed and therefore untrusted: every
/// line crosses the sanitizer here, so ANSI/OSC injection in file
/// content, paths, or diffs cannot survive to either frontend.
/// Detail lines are bounded by `MAX_APPROVAL_PREVIEW_LINES` (core)
/// with an exact omitted-line count (the TUI modal truncates again
/// at its own cap); the title always renders.
pub(super) fn render_approval_request(
    request: &siralos_core::tool::ApprovalRequest,
) -> Vec<String> {
    use siralos_core::tool::MAX_APPROVAL_PREVIEW_LINES;
    let mut lines = vec![sanitize_for_display(&request.preview.title)];
    let shown = request
        .preview
        .lines
        .iter()
        .take(MAX_APPROVAL_PREVIEW_LINES)
        .map(|line| sanitize_for_display(line));
    lines.extend(shown);
    if request.preview.lines.len() > MAX_APPROVAL_PREVIEW_LINES {
        lines.push(format!(
            "… ({} more lines)",
            request.preview.lines.len() - MAX_APPROVAL_PREVIEW_LINES
        ));
    }
    lines
}

/// Host-generated provider line from the composed profile (U7) — redacted (G1).
pub(super) fn render_provider_line(
    provider: Option<&str>,
    credential_raw: Option<&str>,
    resolved_credential: Option<&siralos_adapters::provider::HostCredential>,
) -> String {
    let provider = provider.map(|value| {
        siralos_adapters::provider::redact_host_display(
            value,
            resolved_credential,
        )
    });
    render_provider_line_display(
        provider.as_deref(),
        redacted_credential_display(credential_raw),
    )
}

/// The same line from the ALREADY-REDACTED display form (C2 step 3).
///
/// The TUI renders it from the worker's status snapshot, where the raw
/// credential never arrives (decision 168 R2), so the line has to be
/// composable from the redacted form alone — one definition of the wording,
/// two sources of the value.
pub(super) fn render_provider_line_display(
    provider: Option<&str>,
    credential: String,
) -> String {
    let name = provider
        .map(safe_alias_for_display)
        .unwrap_or_else(|| "no provider configured".to_owned());
    format!("provider: {name}\ncredential: {credential}\n")
}

/// Redacted credential display for status surfaces (key:*** / env:NAME / absent).
pub(super) fn redacted_credential_display(raw: Option<&str>) -> String {
    match raw {
        None => "absent".to_owned(),
        Some(s) if s.starts_with("key:") => "key:***".to_owned(),
        Some(s) if s.starts_with("env:") => safe_alias_for_display(s),
        Some(s) => safe_alias_for_display(&format!("env:{s}")),
    }
}

fn safe_report_identifier(value: &str) -> String {
    let projected: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric()
                || character == '_'
                || character == '-'
            {
                character
            } else {
                '_'
            }
        })
        .collect();
    let bounded = siralos_core::language::truncate_utf8_bytes(&projected, 96);
    if bounded.is_empty() { "[empty]".to_owned() } else { bounded }
}

pub(super) fn safe_report_text(value: &str, maximum: usize) -> String {
    let sanitized = sanitize_for_display(value);
    let single_line: String = sanitized
        .chars()
        .map(|character| match character {
            '\n' | '\r' | '\t' => ' ',
            other if other.is_control() => ' ',
            other => other,
        })
        .collect();
    siralos_core::language::truncate_utf8_bytes(&single_line, maximum)
}

/// Project a profile diagnostic without reflecting a route or a literal
/// credential. Parser diagnostics are normally already generic; this second
/// projection protects the report boundary from a future adapter diagnostic
/// that accidentally includes source text.
pub(super) fn safe_profile_diagnostic(value: &str) -> String {
    let projected = safe_report_text(value, 512);
    let lower = projected.to_ascii_lowercase();
    // S3.1's retired-route refusal is a fixed host string that names the
    // offending KEYS and never a value, so it survives the credential filter
    // (the user must be able to see which keys to remove).
    if projected == siralos_adapters::workspace_config::RETIRED_ROUTE_MESSAGE
        || projected
            == siralos_adapters::workspace_config::RETIRED_CONTEXT_SYSTEM_MESSAGE
    {
        return projected;
    }
    let env_name_diagnostic = lower.starts_with("credential (env var ")
        && lower.ends_with(" is not set)");
    // A credential that failed to RESOLVE is its own failure class, and the
    // single most common startup problem: calling it an invalid profile sends
    // the user to fix a document that is perfectly valid. The name of the
    // missing variable is source text and stays hidden.
    if lower.contains("credential could not be resolved") {
        return "declared credential could not be resolved (details hidden)"
            .to_owned();
    }
    if lower.contains("://")
        || lower.contains("key:")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("password")
        || lower.contains("bearer ")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("endpoint=")
        || lower.contains("endpoint:")
        || (lower.contains("credential") && !env_name_diagnostic)
    {
        "profile document is invalid (details hidden)".to_owned()
    } else {
        projected
    }
}

/// Host-generated model line from the composed profile (U7).
pub(super) fn render_model_line(
    model: Option<&str>,
    resolved_credential: Option<&siralos_adapters::provider::HostCredential>,
) -> String {
    let name = model
        .map(|value| {
            siralos_adapters::provider::redact_host_display(
                value,
                resolved_credential,
            )
        })
        .map(|value| safe_alias_for_display(&value))
        .unwrap_or_else(|| "no model configured".to_owned());
    format!("model: {name}\n")
}

/// Project an untrusted provider/model label into a bounded, report-safe
/// alias without exposing credential-shaped values or terminal controls.
pub(crate) fn safe_alias_for_display(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if lower.contains("key:")
        || lower.contains("sk-")
        || lower.contains("akia")
        || lower.contains("secret")
        || lower.contains("token")
        || value.chars().any(char::is_control)
    {
        return "[REDACTED]".to_owned();
    }
    siralos_core::language::truncate_utf8_bytes(value, 256).to_owned()
}

/// Why a model-listing request is not safe to send. The distinction between a
/// missing credential and a declared-but-unresolved credential is part of the
/// user-facing contract: the former may be a public endpoint, while the latter
/// is a failed environment lookup and must not silently fall back to an
/// unauthenticated request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelListingGate {
    Ready,
    NoProvider,
    NoEndpoint,
    MissingCredential,
    UnresolvedCredential,
    UnsupportedProvider,
}

pub(super) fn model_listing_gate(
    provider: Option<&str>,
    endpoint: Option<&str>,
    credential_declared: bool,
    credential_resolved: bool,
) -> ModelListingGate {
    let name = provider.unwrap_or_default();
    if name.is_empty() {
        return ModelListingGate::NoProvider;
    }
    if name == "deterministic-fake" {
        return ModelListingGate::UnsupportedProvider;
    }
    // Report a failed declared lookup before endpoint absence: the former is
    // actionable and prevents an accidental unauthenticated fallback even
    // when the route is not usable for a second reason.
    if credential_declared && !credential_resolved {
        return ModelListingGate::UnresolvedCredential;
    }
    if endpoint.is_none() {
        return ModelListingGate::NoEndpoint;
    }
    if matches!(name, "openai" | "anthropic") && !credential_declared {
        return ModelListingGate::MissingCredential;
    }
    ModelListingGate::Ready
}

pub(super) fn model_listing_diagnostic(
    gate: ModelListingGate,
) -> &'static str {
    match gate {
        ModelListingGate::Ready => "",
        ModelListingGate::NoProvider => {
            "no provider configured — set \"provider\" and \"endpoint\" in ~/.siralos/config.json\n"
        }
        ModelListingGate::NoEndpoint => {
            "model listing unavailable: the effective provider has no remote endpoint\n"
        }
        ModelListingGate::MissingCredential => {
            "provider credential is not configured — set \"credential\" in ~/.siralos/config.json\n"
        }
        ModelListingGate::UnresolvedCredential => {
            "provider credential is unresolved — set the referenced environment variable and reload\n"
        }
        ModelListingGate::UnsupportedProvider => {
            "model listing unavailable: deterministic-fake has no remote model catalog\n"
        }
    }
}

/// Redacted credential comparison token: `key:` literals collapse to
/// `key:***` so secret bytes never reach the report; `env:` names and
/// absence compare verbatim.
pub(super) fn redacted_credential_token(raw: Option<&str>) -> String {
    match raw {
        None => "absent".to_owned(),
        Some(s) if s.starts_with("key:") => "key:***".to_owned(),
        Some(s) if s.starts_with("env:") => s.to_owned(),
        Some(s) => format!("env:{s}"),
    }
}

pub(super) fn display_field_redacted(
    value: Option<&str>,
    credential_raw: Option<&str>,
) -> String {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return "absent".to_owned();
    };
    if let Some(raw) = credential_raw {
        if let Ok(credential) = HostCredential::from_credential_str(raw) {
            return siralos_adapters::provider::redact_host_display(
                value,
                Some(&credential),
            );
        }
    }
    safe_alias_for_display(value)
}

fn display_endpoint(value: Option<&str>) -> String {
    value
        .filter(|value| !value.is_empty())
        .map(siralos_adapters::provider::safe_endpoint_for_output)
        .unwrap_or_else(|| "absent".to_owned())
}

pub(super) fn display_endpoint_redacted(
    value: Option<&str>,
    credential_raw: Option<&str>,
) -> String {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return "absent".to_owned();
    };
    if let Some(raw) = credential_raw {
        if let Ok(credential) = HostCredential::from_credential_str(raw) {
            return siralos_adapters::provider::safe_endpoint_for_credential(
                value,
                Some(&credential),
            );
        }
    }
    display_endpoint(Some(value))
}

/// Render the `/context` claim — the SINGLE function both loops call
/// (T4 consolidation).
///
/// Returns the sanitized inspector text (status, sources, reduction, and the
/// control decision), ready to write to either sink. The graph audit segment
/// is no longer part of the live CLI claim; the pinned graph subjects and the
/// developer benchmark remain in the harness.
pub(super) fn render_context_segment<P>(
    application: &SiralosApplication<'_, P>,
    context_control: Option<&ContextPolicy>,
) -> String
where
    P: siralos_core::provider::ModelProvider,
{
    // The claim is the COMPLETE inspector snapshot: the projection status,
    // the retained workspace sources, and the reduction counters. A control
    // digest therefore binds what a reader actually sees, not just the
    // status block.
    let claim = context_claim_text(application.last_projection());
    let (base, _usable) = render_context_claim(&claim, context_control);
    // A stale frozen snapshot renders just its refusal: sources and
    // reduction are part of the claim it refused. Everything flows through
    // the terminal sanitizer (single output boundary).
    sanitize_for_display(&base)
}

/// Render the `/tools` segment — the SINGLE function both loops call
/// (T4 consolidation). Returns the raw (already-safe) bytes.
///
/// Takes the composed registration-ordered definitions snapshot (byte-equal
/// to `registry.definitions()` — see [`SessionComposition`]) instead of
/// the registry itself, because the registry is borrowed by the live
/// application for the whole session and cannot be moved or cloned.
pub(super) fn render_tools_segment<P>(
    tool_definitions: &[siralos_core::tool::registry::RegisteredToolInfo],
    policy: &PermissionPolicy,
    application: &SiralosApplication<'_, P>,
) -> String
where
    P: siralos_core::provider::ModelProvider,
{
    let mut out = format_tools(tool_definitions, policy);
    out.push_str(&format_tool_projection(application.last_projection()));
    // Tool/module descriptions are external content. Keep the single output
    // boundary even for the stdio `/tools` path.
    sanitize_for_display(&out)
}

/// Render the `/cost` report: this session's provider-reported token totals.
///
/// Units are tokens, never currency. No pricing table exists anywhere in the
/// product — HAR-019 records cost accounting as not committed — so a money
/// figure would be invented; the closing line states the unit instead of
/// leaving it ambiguous. `input` is the whole prompt: the provider seam has
/// already folded an Anthropic reply's cache reads and writes into it.
///
/// A dimension the provider never reported prints `not reported`, never a
/// fabricated zero, and `0` prints only for a real zero (decision 102's rule).
/// Exact integers, not the footer's `k`/`M` compaction: this is a ledger, the
/// footer is a glance. The currency note prints only when a number exists that
/// could be misread as money.
pub(super) fn render_cost_segment(
    metrics: &crate::tui::SessionMetrics,
) -> String {
    let rows = [
        ("input", metrics.input_tokens),
        ("output", metrics.output_tokens),
        ("cached", metrics.cached_tokens),
    ];
    if rows.iter().all(|(_, tokens)| tokens.is_none()) {
        return "Session accounting: no provider usage observed in this session.\n"
            .to_owned();
    }
    let mut out =
        String::from("Session accounting (provider-reported tokens):\n");
    for (label, tokens) in &rows[..2] {
        match tokens {
            Some(tokens) => out.push_str(&format!("  {label:<6} {tokens}\n")),
            None => out.push_str(&format!("  {label:<6} not reported\n")),
        }
    }
    // A cache read is counted inside the prompt the provider reported, so the
    // row states the subset relationship instead of implying a fourth total.
    // The footer renders the same figure as a percentage for the same reason.
    match (metrics.cached_tokens, metrics.input_tokens) {
        (Some(cached), Some(input)) => out.push_str(&format!(
            "  {:<6} {cached} (of {input} input)\n",
            "cached"
        )),
        (Some(cached), None) => out.push_str(&format!(
            "  {:<6} {cached} (subset of input)\n",
            "cached"
        )),
        (None, _) => {
            out.push_str(&format!("  {:<6} not reported\n", "cached"))
        }
    }
    out.push_str("tokens, not currency: no pricing table is configured\n");
    out
}

/// Render the answer one request command received (C2 step 3).
///
/// The wording is the shared bridge's, so a refusal cannot look like success
/// and the sanitizer stays the single output boundary. A worker that died
/// before answering has already been reported by the relay.
pub(super) fn render_answer(
    answer: Option<WorkerEvent>,
    sink: &mut crate::tui::TuiSink,
) -> Result<(), InteractiveError> {
    let Some(event) = answer else {
        return Ok(());
    };
    let mut sanitizer = TerminalSanitizer::new();
    let mut scratch_pane = None;
    crate::session_worker::apply_worker_event(
        event,
        &mut sanitizer,
        sink,
        &mut |_| {},
        &mut scratch_pane,
    )
    .map_err(InteractiveError::Io)
}

/// The complete `/context` inspector snapshot for one last projection.
///
/// This is the text a `Pinned`/`Frozen` control digest binds: status,
/// retained relative sources, and history reduction.
fn context_claim_text(
    last: Option<&siralos_core::projection::LastProjection>,
) -> String {
    let mut claim = format_context_status(last);
    claim.push_str(&format_context_sources(last));
    claim.push_str(&format_context_reduction(last));
    claim
}

/// The Live/Pinned/Frozen decision for the complete inspector claim.
///
/// Derived from the same digest and the same `decide_context_control` call
/// `/context` uses, so the optional pane and the footer cannot disagree with
/// the text report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ContextClaimDecision {
    /// Live, or a fresh pinned claim.
    Fresh,
    /// Pinned claim changed: usable, labelled stale.
    Stale {
        /// The decision's explanation.
        reason: String,
    },
    /// Frozen claim changed: refuse and suppress derived data.
    Refused {
        /// The decision's explanation.
        reason: String,
    },
}

/// Evaluate the workspace document's control over the complete claim.
pub(super) fn evaluate_context_claim(
    last: Option<&siralos_core::projection::LastProjection>,
    control: Option<&ContextPolicy>,
) -> ContextClaimDecision {
    let Some(control) = control else {
        return ContextClaimDecision::Fresh;
    };
    let claim = context_claim_text(last);
    let observed = siralos_core::identity::sha256_hex(claim.as_bytes());
    let decision = decide_context_control(Some(control), &observed);
    match decision.outcome {
        siralos_core::context::ContextControlOutcome::Fresh { .. } => {
            ContextClaimDecision::Fresh
        }
        outcome => {
            let reason = decision.reason.unwrap_or_default();
            if outcome.usable() {
                ContextClaimDecision::Stale { reason }
            } else {
                ContextClaimDecision::Refused { reason }
            }
        }
    }
}

/// Stage 5.8 (decision 54), S3.2: evaluate the workspace document's
/// context control against the rendered `/context` claim. Without a control the
/// render is byte-for-byte transparent (R7.5 rubric). `Pinned`-stale
/// keeps the claim usable but appends a truthful label; `Frozen`-stale
/// refuses the claim use with a typed refusal before anything renders.
///
/// Returns the rendered text and whether it is usable. A refusal discards
/// the claim it refused.
fn render_context_claim(
    raw: &str,
    control: Option<&ContextPolicy>,
) -> (String, bool) {
    let Some(control) = control else {
        return (raw.to_owned(), true);
    };
    let observed = siralos_core::identity::sha256_hex(raw.as_bytes());
    let decision = decide_context_control(Some(control), &observed);
    match &decision.reason {
        None => (
            format!(
                "{raw}Context control: context claim {} (bound {})\n",
                decision.outcome.disposition(),
                &observed[..8],
            ),
            true,
        ),
        Some(reason) if decision.outcome.usable() => (
            format!("{raw}Context control: context claim stale ({reason})\n"),
            true,
        ),
        Some(reason) => {
            (format!("Context projection refused: {reason}\n"), false)
        }
    }
}
/// The opening delimiter prefix for a projected untrusted skill guidance block.
/// The suffix carries caller-controlled name and digest fields, so the prefix
/// itself must be escaped in skill content before the host adds the real block.
const SKILL_GUIDANCE_START_DELIMITER: &str = "<<<UNTRUSTED_WORKSPACE_GUIDANCE";
const SKILL_GUIDANCE_END_DELIMITER: &str =
    "<<<END_UNTRUSTED_WORKSPACE_GUIDANCE>>>";

/// Escape delimiter syntax in untrusted skill content before it is wrapped in
/// the host-owned guidance block. Only the host-generated wrappers remain
/// parseable; skill text cannot create or close another guidance block.
fn escape_skill_guidance_delimiters(content: &str) -> String {
    content
        .replace(SKILL_GUIDANCE_START_DELIMITER, "[escaped start marker]")
        .replace(SKILL_GUIDANCE_END_DELIMITER, "[escaped end marker]")
}

/// Stable id of the names-only skill catalog segment.
pub(super) const SKILL_CATALOG_SEGMENT_ID: &str = "workspace-skill-catalog";

/// The ordinary-session skill advertisement plus the state needed for an
/// on-demand `/skill` invocation.
pub(super) struct ComposedSkills {
    /// Names-only guidance segment, when at least one selected skill is
    /// declared. No body is read for this segment.
    pub segment: Option<SegmentInput>,
    /// Selected names from the workspace document, sorted (S3.2: the
    /// selection is a top-level document key, not a profile field).
    pub selected: Vec<String>,
    /// Names declared by the workspace catalog, read without opening bodies.
    pub declared: std::collections::BTreeSet<String>,
    /// Raw selected names that the workspace catalog actually declares, in
    /// advertisement order. Retained so a live credential change can
    /// re-render the catalog from the same identifiers without rescanning
    /// the workspace.
    pub eligible: Vec<String>,
}

impl ComposedSkills {
    fn none() -> Self {
        Self {
            segment: None,
            selected: Vec::new(),
            declared: std::collections::BTreeSet::new(),
            eligible: Vec::new(),
        }
    }
}

/// Redact the active credential from a final display string. Lookup
/// identifiers stay raw; only the text the model or terminal sees is
/// redacted.
pub(super) fn redact_skill_text(
    text: String,
    active_credential: Option<&HostCredential>,
) -> String {
    match active_credential {
        Some(credential) => credential.redact_text(&text),
        None => text,
    }
}

/// Advertise the workspace document's eligible selected skill names.
///
/// S3.2: the skill selection is a top-level document key, so there is no
/// applied-profile gate — a document that validates selects, whether or not a
/// profile applied.
///
/// Guidance only: names are bound from the workspace catalog's directory
/// stems, never from a body. With no selection the catalog is not read at
/// all. The body is loaded only by an explicit `/skill` invocation.
///
/// The name-level decision is [`siralos_core::skills::resolve_skill_names`]:
/// the same rule `resolve_skill_selection` wraps with content digests for the
/// pinned `composition-skills` scenarios. Calling that digest-bound function
/// here would require reading every selected body at composition time, which
/// is exactly what the names-only advertisement avoids.
pub(super) fn compose_skills_segment(
    workspace_root: &Path,
    loaded_document: &WorkspaceDocumentLoad,
    active_credential: Option<&HostCredential>,
) -> ComposedSkills {
    let selected = match loaded_document {
        WorkspaceDocumentLoad::Loaded(document) => document.skills.clone(),
        WorkspaceDocumentLoad::Absent
        | WorkspaceDocumentLoad::Invalid { .. } => None,
    };
    let Some(selected) = selected else {
        return ComposedSkills::none();
    };
    if selected.is_empty() {
        return ComposedSkills::none();
    }
    let declared =
        match siralos_adapters::skills_loader::load_workspace_skill_names(
            workspace_root,
        ) {
            Ok(
                siralos_adapters::skills_loader::SkillNameCatalogLoad::Names(
                    names,
                ),
            ) => names.into_iter().collect(),
            Ok(
                siralos_adapters::skills_loader::SkillNameCatalogLoad::Absent,
            ) => std::collections::BTreeSet::new(),
            Err(failure) => {
                eprintln!(
                    "siralos: skill catalog not trusted: {}",
                    failure.message
                );
                std::collections::BTreeSet::new()
            }
        };
    let selection =
        siralos_core::skills::resolve_skill_names(&declared, Some(&selected));
    let selected = selection.selected;
    let eligible = selection.declared;
    let unknown: Vec<String> = selection
        .unknown
        .iter()
        .map(|name| safe_report_identifier(name))
        .collect();
    if !unknown.is_empty() {
        let diagnostic = redact_skill_text(
            format!(
                "siralos: skills not in the workspace catalog: {}",
                unknown.join(", ")
            ),
            active_credential,
        );
        eprintln!("{diagnostic}");
    }
    let segment = skill_catalog_segment(&eligible, active_credential);
    ComposedSkills { segment, selected, declared, eligible }
}

/// Render the names-only catalog from retained raw identifiers.
///
/// The identifiers stay raw for lookup; only this rendered text and its
/// title pass through the active credential redactor. A live credential
/// change re-runs this function over the retained names, so the cached
/// catalog can never keep the previous credential's redaction.
pub(super) fn skill_catalog_segment(
    eligible: &[String],
    active_credential: Option<&HostCredential>,
) -> Option<SegmentInput> {
    if eligible.is_empty() {
        return None;
    }
    let names = eligible
        .iter()
        .map(|name| safe_report_identifier(name))
        .collect::<Vec<_>>()
        .join(", ");
    Some(SegmentInput {
        id: SKILL_CATALOG_SEGMENT_ID.to_owned(),
        stability: Stability::Stable,
        title: redact_skill_text(
            "Selected skills".to_owned(),
            active_credential,
        ),
        content: redact_skill_text(
            format!("Selected skills: {names}\n"),
            active_credential,
        ),
    })
}

/// Project one explicitly invoked skill body as untrusted guidance for the
/// requested turn. This is the only path that reads a skill body.
pub(super) fn compose_skill_turn_segment(
    skill: &siralos_core::skills::SkillDefinition,
    active_credential: Option<&HostCredential>,
) -> SegmentInput {
    let name = safe_report_identifier(skill.name());
    let content = escape_skill_guidance_delimiters(skill.content());
    let guidance = format!(
        "{SKILL_GUIDANCE_START_DELIMITER} name={name} digest={}>>>\n{content}\n{SKILL_GUIDANCE_END_DELIMITER}\n",
        skill.digest()
    );
    let guidance = redact_skill_text(guidance, active_credential);
    SegmentInput {
        id: "workspace-skill-turn".to_owned(),
        stability: Stability::Contextual,
        title: redact_skill_text(
            format!("Selected skill: {name}"),
            active_credential,
        ),
        content: guidance,
    }
}
/// The base status text for a transient row (owner 2026-10-17).
///
/// The row's provider/model block and usage metrics are composed at render
/// time from worker state, so a transient status only needs its own base
/// text: nothing can be silently dropped by a frontend that no longer holds
/// the metrics.
pub(super) fn transient_status(_state: &TuiState, base: &str) -> String {
    base.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        context_claim_text, render_context_claim, safe_profile_diagnostic,
    };
    use serde_json::json;
    use siralos_core::context::ContextPolicy;
    use siralos_core::projection::{
        ProjectionInput, ProjectionService, capacity::ContextCapacity,
        evidence::EvidenceProjectorOptions, visibility::ProjectionMode,
    };
    use siralos_core::provider::{ConversationItem, ToolExecutionResult};
    use siralos_core::tool::PermissionPolicy;

    /// S3.1: the retired-route refusal is a fixed host string that names the
    /// keys and no value, so the credential filter must pass it through
    /// verbatim (the user needs it to know what to remove).
    #[test]
    fn the_retired_route_refusal_survives_the_diagnostic_projection() {
        let projected = safe_profile_diagnostic(
            siralos_adapters::workspace_config::RETIRED_ROUTE_MESSAGE,
        );
        assert_eq!(
            projected,
            siralos_adapters::workspace_config::RETIRED_ROUTE_MESSAGE
        );
        assert!(projected.contains("provider, model, credential"));
        assert!(projected.contains("~/.siralos/config.json"));
        let retired = safe_profile_diagnostic(
            siralos_adapters::workspace_config::RETIRED_CONTEXT_SYSTEM_MESSAGE,
        );
        assert!(retired.contains("[profile.context_system]"));
        // S3.2: both re-homing refusals name the retired key and the top-level
        // replacement, and neither carries source text.
        let moved = safe_profile_diagnostic(
            siralos_adapters::workspace_config::RETIRED_PROFILE_CONTEXT_MESSAGE,
        );
        assert!(moved.contains("[profile.context]"), "{moved}");
        assert!(moved.contains("top level of siralos.toml"), "{moved}");
        let moved = safe_profile_diagnostic(
            siralos_adapters::workspace_config::RETIRED_PROFILE_SKILLS_MESSAGE,
        );
        assert!(moved.contains("[profile.skills]"), "{moved}");
        assert!(moved.contains("top level of siralos.toml"), "{moved}");
        // A diagnostic that really does carry source text is still hidden.
        assert_eq!(
            safe_profile_diagnostic("credential = key:literal-secret"),
            "profile document is invalid (details hidden)"
        );
        assert!(
            !safe_profile_diagnostic("credential = key:literal")
                .contains("literal")
        );
    }

    fn last_with_read(path: &str) -> siralos_core::projection::LastProjection {
        let messages = vec![
            ConversationItem::UserMessage { content: "read it".to_owned() },
            ConversationItem::ToolResult {
                call_id: "c1".to_owned(),
                tool_name: "read".to_owned(),
                result: ToolExecutionResult::Success {
                    output: json!({ "path": path, "content": "hello" }),
                    summary: "1 line".to_owned(),
                },
            },
        ];
        let mut service = ProjectionService::new();
        service.project(ProjectionInput {
            mode: ProjectionMode::Generic,
            messages: &messages,
            registered_tools: &[],
            provider_tool_calling: true,
            capacity: ContextCapacity::default(),
            pressure_limits: Default::default(),
            segments: Vec::new(),
            evidence_options: EvidenceProjectorOptions::default(),
            allowed_tool_names: None,
            policy: &PermissionPolicy::default(),
            task_revision: None,
        });
        service.last_projection().expect("projection").clone()
    }

    #[test]
    fn the_control_digest_binds_sources_and_reduction() {
        let first = last_with_read("a.txt");
        let second = last_with_read("b.txt");
        let first_claim = context_claim_text(Some(&first));
        let second_claim = context_claim_text(Some(&second));
        assert!(
            first_claim.contains("Workspace content sources"),
            "{first_claim}"
        );
        assert!(first_claim.contains("History reduction:"), "{first_claim}");
        assert_ne!(
            first_claim, second_claim,
            "a source change must move the bound claim"
        );

        let digest =
            siralos_core::identity::sha256_hex(first_claim.as_bytes());
        let (pinned, usable) = render_context_claim(
            &second_claim,
            Some(&ContextPolicy::Pinned { digest: digest.clone() }),
        );
        assert!(usable);
        assert!(pinned.contains("context claim stale"), "{pinned:?}");
        assert!(pinned.contains("b.txt"), "{pinned:?}");

        let (frozen, usable) = render_context_claim(
            &second_claim,
            Some(&ContextPolicy::Frozen { digest }),
        );
        assert!(!usable);
        assert!(
            frozen.starts_with("Context projection refused:"),
            "{frozen:?}"
        );
        assert!(!frozen.contains("Workspace content sources"), "{frozen:?}");
        assert!(!frozen.contains("History reduction"), "{frozen:?}");
    }
}
