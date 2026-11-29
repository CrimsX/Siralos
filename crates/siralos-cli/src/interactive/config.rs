//! Provider route reload: fresh recomposition from the trusted user
//! configuration, user-configuration authority revalidation, and the reload
//! report the frontends print.

#[cfg(test)]
use super::load_workspace_document_snapshot;
use super::{
    ComposedUserConfig, DeclaredProfile, EffectiveRunPolicy, HostCredential,
    Path, PermissionPolicy, PermissionRule, PolicyRule, SessionProvider,
    WorkspaceDocumentLoad, compose_effective_policy, declare_profile,
    display_endpoint_redacted, display_field_redacted,
    load_user_configuration, redacted_credential_token,
    safe_profile_diagnostic,
};
use siralos_adapters::config::UserConfig;

/// One recomposed provider snapshot — the routing configuration startup
/// threads through the event loop (provider/model/credential/endpoint/
/// protocol). Pure data: no live handles, no mutation.
#[derive(Clone, PartialEq, Eq)]
struct ProviderSnapshot {
    /// Applied provider id (`None` = session default on pure Host policy).
    provider: Option<String>,
    /// Whether a valid profile record supplied this snapshot. An explicitly
    /// empty record is distinct from an absent/invalid profile.
    applied: bool,
    /// Applied model id.
    model: Option<String>,
    /// Applied model display name (`None` = prefer the raw id).
    model_display_name: Option<String>,
    /// Applied credential raw string (compared redacted-ly, never resolved).
    credential_raw: Option<String>,
    /// Applied endpoint override.
    endpoint: Option<String>,
    /// Applied protocol string.
    protocol: String,
}

impl std::fmt::Debug for ProviderSnapshot {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderSnapshot")
            .field(
                "provider",
                &self.provider.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "model",
                &self.model.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "model_display_name",
                &self.model_display_name.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "credential_raw",
                &self.credential_raw.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "endpoint",
                &self.endpoint.as_ref().map(|value| {
                    if self.credential_raw.is_some() {
                        "[credential-bearing endpoint]".to_owned()
                    } else {
                        siralos_adapters::provider::safe_endpoint_for_output(
                            value,
                        )
                    }
                }),
            )
            .field("protocol", &self.protocol)
            .finish()
    }
}

/// The parts of a recomposed snapshot `/reload` can apply to a live session:
/// the model plus the display name that describes it, the endpoint base, and
/// the protocol that selects the POST path segment.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ReloadedConfig {
    /// Recomposed provider id, when the profile names one.
    pub(super) provider: Option<String>,
    /// Recomposed model id, when the profile names one.
    pub(super) model: Option<String>,
    /// Recomposed display name (`None` = prefer the raw id).
    pub(super) display_name: Option<String>,
    /// Recomposed endpoint base (`None` = the provider-neutral placeholder).
    pub(super) endpoint: Option<String>,
    /// Recomposed protocol.
    pub(super) protocol: siralos_core::composition::Protocol,
    /// The credential form the profile declares (`env:NAME`, `key:VALUE`,
    /// a bare legacy env name, or `None` when none is declared). Resolved
    /// at apply time so a credential added mid-session converges.
    pub(super) credential_raw: Option<String>,
}

impl std::fmt::Debug for ReloadedConfig {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("ReloadedConfig")
            .field(
                "provider",
                &self.provider.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "model",
                &self.model.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "display_name",
                &self.display_name.as_deref().map(|value| {
                    display_field_redacted(
                        Some(value),
                        self.credential_raw.as_deref(),
                    )
                }),
            )
            .field(
                "endpoint",
                &self.endpoint.as_ref().map(|value| {
                    if self.credential_raw.is_some() {
                        "[credential-bearing endpoint]".to_owned()
                    } else {
                        siralos_adapters::provider::safe_endpoint_for_output(
                            value,
                        )
                    }
                }),
            )
            .field("protocol", &self.protocol)
            .field(
                "credential_raw",
                &self.credential_raw.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Project a recomposed snapshot onto the parts `/reload` applies.
///
/// The EMPTY snapshot is what `recompose_provider_snapshot` returns when the
/// trusted configuration declares no route, so an empty projection means
/// "nothing to apply" -- never "clear every field".
fn reloaded_config(fresh: &ProviderSnapshot) -> Option<ReloadedConfig> {
    let empty = fresh.provider.is_none()
        && fresh.model.is_none()
        && fresh.model_display_name.is_none()
        && fresh.credential_raw.is_none()
        && fresh.endpoint.is_none()
        && fresh.protocol
            == siralos_core::composition::Protocol::default().as_str();
    if empty && !fresh.applied {
        return None;
    }
    Some(ReloadedConfig {
        provider: fresh.provider.clone(),
        model: fresh.model.clone(),
        display_name: fresh.model_display_name.clone(),
        endpoint: fresh.endpoint.clone(),
        protocol: siralos_core::composition::Protocol::parse(&fresh.protocol)
            .unwrap_or_default(),
        credential_raw: fresh.credential_raw.clone(),
    })
}

/// Apply a recomposed configuration to the live session: the provider cells the
/// NEXT request reads (model, endpoint base, protocol) plus the display holders
/// the status line shows. The profile file is the truth here, so this never
/// writes it and always adopts the file's display name (clearing it when the
/// file has none). Each transition is reported; an unchanged value is a no-op,
/// which is what keeps the pure report path byte-identical.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_reloaded_config(
    live_provider: &SessionProvider,
    current_provider: Option<&str>,
    current_live_model: Option<&str>,
    applied_model: &mut Option<String>,
    applied_model_display_name: &mut Option<String>,
    applied_endpoint: &mut Option<String>,
    applied_protocol_str: &mut String,
    applied_credential: &mut Option<HostCredential>,
    applied_credential_raw: &mut Option<String>,
    recomposed: Option<ReloadedConfig>,
    report: &mut String,
) -> bool {
    let Some(recomposed) = recomposed else {
        return true;
    };
    // Resolve the complete credential before changing ANY live route cell. A
    // profile can change the endpoint and credential together; if the new
    // environment reference is unresolved, retaining the old credential while
    // the new endpoint becomes live would send that secret to a new
    // destination. Refuse the whole live transition in that case.
    let resolved_credential = match recomposed.credential_raw.as_deref() {
        None => Some(None),
        Some(raw) => match HostCredential::from_credential_str(raw) {
            Ok(credential) => Some(Some(credential)),
            Err(_reason) => {
                report.push_str(
                    "reload not applied: credential could not be resolved (details hidden)\n",
                );
                return false;
            }
        },
    };
    let incoming_credential = recomposed.credential_raw.as_deref();
    let redact_both = |value: Option<&str>| {
        let first =
            display_field_redacted(value, applied_credential_raw.as_deref());
        display_field_redacted(Some(&first), incoming_credential)
    };
    if recomposed.provider.as_deref() != current_provider {
        report.push_str(
            "restart required: provider changed; the current adapter was not replaced\n",
        );
        return false;
    }
    let model_changed = recomposed.model.as_deref()
        != current_live_model.or(applied_model.as_deref());
    let endpoint_changed =
        applied_endpoint.as_deref() != recomposed.endpoint.as_deref();
    let protocol_changed =
        applied_protocol_str != recomposed.protocol.as_str();
    let credential_changed =
        match (&resolved_credential, applied_credential.as_ref()) {
            (Some(Some(resolved)), Some(current)) => {
                applied_credential_raw.as_deref()
                    != recomposed.credential_raw.as_deref()
                    || !current.same_credential(resolved)
            }
            (Some(Some(_)), None) => true,
            (Some(None), None) => {
                applied_credential_raw.as_deref()
                    != recomposed.credential_raw.as_deref()
            }
            (Some(None), Some(_)) => true,
            (None, _) => true,
        };
    if recomposed.model.is_none() && applied_model.is_some() {
        report.push_str(
            "restart required: model removal is not a live transition\n",
        );
        return false;
    }
    if (model_changed && !live_provider.supports_live_model())
        || (credential_changed && !live_provider.supports_live_credential())
    {
        report.push_str(
            "restart required: one or more live route changes are unsupported; no partial state was applied\n",
        );
        return false;
    }
    // Route PREFLIGHT. A provider with no live route is refused here, before
    // the model cell or any display holder is touched: applying the model
    // first and refusing the endpoint afterwards would leave a half-applied
    // composition, which the caller then revokes while the session's own
    // label already moved. The messages match the branches below exactly, so
    // the refusal is the same either way it is reached.
    if endpoint_changed
        && recomposed.endpoint.as_deref().is_some_and(|value| {
            !siralos_core::composition::is_valid_http_endpoint(value)
                || value.contains(' ')
                || value.contains('\0')
        })
    {
        // A hand-edited endpoint can be syntactically present and still be
        // refused by the adapter. Deciding that here keeps the promise the
        // report makes: NOTHING was applied when this branch runs.
        report.push_str(
            "restart required: the declared endpoint is not a valid HTTP(S) route; no partial state was applied\n",
        );
        return false;
    }
    if endpoint_changed
        && !live_provider.supports_live_endpoint()
        && !live_provider.fixed_typed_route()
    {
        report.push_str(
            "restart required: endpoint changed; this provider has no live route\n",
        );
        return false;
    }
    if protocol_changed
        && !live_provider.supports_live_protocol()
        && !live_provider.fixed_typed_route()
    {
        report.push_str(
            "restart required: protocol changed; this provider has no live route\n",
        );
        return false;
    }
    // Model: the provider cell behind `stream()`, plus the display name the
    // profile file declares for it.
    if let Some(model) = recomposed.model {
        let current =
            current_live_model.or(applied_model.as_deref()).map(str::to_owned);
        if current.as_deref() != Some(model.as_str()) {
            if !live_provider.set_live_model(&model) {
                report.push_str(
                    "restart required: model switch was not applied\n",
                );
                return false;
            }
            *applied_model = Some(model.clone());
            *applied_model_display_name = recomposed.display_name.clone();
            report.push_str(&format!(
                "applied: model {} -> {} (live, no restart)\n",
                redact_both(current.as_deref()),
                redact_both(Some(model.as_str()))
            ));
        } else if applied_model_display_name.as_deref()
            != recomposed.display_name.as_deref()
        {
            *applied_model_display_name = recomposed.display_name.clone();
            report.push_str(
                "applied: model display name changed (live, no restart)\n",
            );
        }
    }
    // Endpoint base: the value the NEXT request resolves its URL from. The
    // endpoint VALUE is never echoed -- the same rule the report follows.
    if endpoint_changed {
        if live_provider.supports_live_endpoint() {
            if live_provider.set_live_endpoint(recomposed.endpoint.clone()) {
                *applied_endpoint = recomposed.endpoint.clone();
                report.push_str(
                    "applied: endpoint changed (live, no restart)\n",
                );
            } else {
                report.push_str(
                    "restart required: endpoint change was not applied\n",
                );
                return false;
            }
        } else if live_provider.fixed_typed_route() {
            // Typed adapters deliberately keep their fixed wire route. A
            // profile-level cosmetic endpoint is not a live transition, and
            // must not make an otherwise healthy named session look revoked.
            *applied_endpoint = recomposed.endpoint.clone();
            report.push_str(
                "ignored: endpoint is fixed for this provider (not applied live)\n",
            );
        } else {
            report.push_str(
                "restart required: endpoint changed; this provider has no live route\n",
            );
            return false;
        }
    }
    // Protocol: selects the POST path segment appended to that base.
    if protocol_changed {
        let before = applied_protocol_str.clone();
        if live_provider.supports_live_protocol() {
            if live_provider.set_live_protocol(recomposed.protocol) {
                *applied_protocol_str =
                    recomposed.protocol.as_str().to_owned();
                report.push_str(&format!(
                    "applied: protocol {before} -> {} (live, no restart)\n",
                    applied_protocol_str
                ));
            } else {
                report.push_str(
                    "restart required: protocol change was not applied\n",
                );
                return false;
            }
        } else if live_provider.fixed_typed_route() {
            *applied_protocol_str = recomposed.protocol.as_str().to_owned();
            report.push_str(
                "ignored: protocol is fixed for this provider (not applied live)\n",
            );
        } else {
            report.push_str(
                "restart required: protocol changed; this provider has no live route\n",
            );
            return false;
        }
    }
    // Credential: resolved fresh from the declared form, because a
    // credential that appears AFTER composition is exactly what a
    // mid-session `/provider` add produces -- and silently sending the
    // request without it is what made that add look like a 401 from the
    // provider. The value is never echoed; a resolution failure is
    // reported instead of swallowed.
    let declared = recomposed.credential_raw.clone();
    let credential_needs_retry = credential_changed
        || matches!(
            &resolved_credential,
            Some(Some(_)) if applied_credential.is_none()
        );
    if credential_needs_retry {
        match resolved_credential {
            Some(None) => {
                // A profile that declares none clears the live one: a stale
                // secret must never keep flowing to a provider that stopped
                // declaring it.
                if live_provider.set_live_credential(None) {
                    *applied_credential = None;
                    *applied_credential_raw = None;
                    report.push_str(
                        "applied: credential cleared (live, no restart)\n",
                    );
                } else {
                    report.push_str(
                        "restart required: credential removal; this provider keeps its composed credential\n",
                    );
                    return false;
                }
            }
            Some(Some(resolved)) => {
                if live_provider.set_live_credential(Some(resolved.clone())) {
                    let changed = credential_changed;
                    *applied_credential = Some(resolved);
                    *applied_credential_raw = declared;
                    if changed {
                        report.push_str(
                            "applied: credential changed (live, no restart)\n",
                        );
                    }
                } else {
                    report.push_str(
                        "not applied: credential (this provider keeps the credential it was composed with; restart to converge)\n",
                    );
                    return false;
                }
            }
            None => {
                unreachable!("credential validation returns before this point")
            }
        }
    }
    true
}

/// The session's Host rules — read-only workspace inspection,
/// Allow; workspace mutation, Ask (ADR 0038: every mutation needs a
/// one-time host approval for the exact action, and the approval gate
/// holds even under an allow rule); command execution, Ask (approval
/// is the only authority — no enforcing backend remains to gate it,
/// ADR 0043 slice (c) — and profiles can only narrow toward deny).
///
/// The ONE rule set `compose_session` composes the workspace profile
/// against (R7.4 fail-closed posture; Stage 5.2 narrowing-only). `/reload`
/// recomposes against these same rules through
/// [`declare_and_compose_document`] — the same composition path, never a
/// second one.
pub(super) fn session_host_rules() -> Vec<PolicyRule> {
    vec![
        PolicyRule {
            capability: siralos_core::tool::CapabilityId::parse(
                "workspace.read",
            )
            .expect("workspace.read is a valid capability id"),
            rule: PermissionRule::Allow,
        },
        PolicyRule {
            capability: siralos_core::tool::CapabilityId::parse(
                "workspace.write",
            )
            .expect("workspace.write is a valid capability id"),
            rule: PermissionRule::Ask,
        },
        PolicyRule {
            capability: siralos_core::tool::CapabilityId::parse(
                "process.execute",
            )
            .expect("process.execute is a valid capability id"),
            rule: PermissionRule::Ask,
        },
    ]
}

/// Declare + compose a loaded workspace document — the SAME declare/compose
/// pair `compose_session` runs at startup (`load_workspace_document` →
/// `declare_profile` → `compose_effective_policy`). Both the startup path
/// and `/reload` call this one function; there is no second composition.
///
/// S3.2: the context control and skill selection are document-level and are
/// composed by their own consumers, not here; this function composes the
/// `[profile]` authority overlay only.
pub(super) fn declare_and_compose_document(
    loaded_document: &WorkspaceDocumentLoad,
    host_rules: &[PolicyRule],
) -> EffectiveRunPolicy {
    let declared = match loaded_document {
        WorkspaceDocumentLoad::Loaded(document) => declare_profile(
            document.profile.as_ref(),
            &PermissionPolicy::from_rules(host_rules.to_vec()),
        ),
        WorkspaceDocumentLoad::Absent => DeclaredProfile::Absent,
        WorkspaceDocumentLoad::Invalid { diagnostic } => {
            DeclaredProfile::Invalid { diagnostic: diagnostic.clone() }
        }
    };
    compose_effective_policy(host_rules, &declared)
}

/// Revalidate the trusted user configuration before a live reload applies.
///
/// S3.1: the route is trusted user configuration, so this is the ONLY
/// authority the reload re-checks. Any failure is a refusal, never a partial
/// route update.
pub(super) fn reload_config_is_revalidated(
    config_path: &Path,
    expected: &ComposedUserConfig,
) -> bool {
    match load_user_configuration(Some(config_path)) {
        Ok(current) => {
            current.config == expected.config
                && current.review_provider_id == expected.review_provider_id
        }
        Err(_) => false,
    }
}

pub(super) fn effective_profile_protocol(
    provider: Option<&str>,
    declared: siralos_core::composition::Protocol,
) -> siralos_core::composition::Protocol {
    if provider == Some("anthropic") {
        siralos_core::composition::Protocol::AnthropicMessages
    } else {
        declared
    }
}

/// The route snapshot the trusted user configuration declares.
///
/// The route is independent of the workspace profile: a workspace can no
/// longer declare one (S3.1), so the user configuration is the only source.
fn recompose_provider_snapshot(config: &UserConfig) -> ProviderSnapshot {
    let route = &config.provider;
    ProviderSnapshot {
        provider: route.provider.clone(),
        applied: !route.is_absent(),
        model: route.model.clone(),
        model_display_name: route.model_display_name.clone(),
        credential_raw: route.credential.clone(),
        endpoint: route.endpoint.clone(),
        protocol: effective_profile_protocol(
            route.provider.as_deref(),
            route.protocol,
        )
        .as_str()
        .to_owned(),
    }
}

/// Pure `/reload` report: recompose the session's provider route from the
/// trusted user configuration WITHOUT restarting, and describe what WOULD
/// change relative to the live session snapshot — no live-state mutation at
/// all. Cases:
///
/// - profile INVALID: `reload not applied: <diagnostic verbatim>`.
/// - route ABSENT: startup falls back to the deterministic fake on pure Host
///   policy, so the report says what that fallback WOULD do.
/// - route DECLARED: one `; `-joined line naming each changed field.
#[cfg(test)]
pub(super) fn reload_report(
    config_path: &Path,
    workspace_root: &Path,
    current_provider: Option<&str>,
    current_model: Option<&str>,
    current_credential_raw: Option<&str>,
    current_endpoint: Option<&str>,
    current_protocol: &str,
) -> (String, Option<ReloadedConfig>) {
    let config = match load_user_configuration(Some(config_path)) {
        Ok(composed) => composed.config,
        Err(_) => {
            return (
                "reload not applied: trusted user configuration could not be loaded\n"
                    .to_owned(),
                None,
            );
        }
    };
    let snapshot = load_workspace_document_snapshot(workspace_root);
    reload_report_from(
        &config,
        snapshot.load(),
        current_provider,
        current_model,
        current_credential_raw,
        current_endpoint,
        current_protocol,
    )
}

pub(super) fn non_live_state_digest(
    loaded_document: &WorkspaceDocumentLoad,
) -> Option<String> {
    match loaded_document {
        WorkspaceDocumentLoad::Invalid { .. } => None,
        WorkspaceDocumentLoad::Absent => Some("absent".to_owned()),
        WorkspaceDocumentLoad::Loaded(document) => {
            // `[profile] modules` is deprecated and ignored by the product;
            // it must not revoke live authority when edited. Module
            // declarations are applied by `/rebuild`, not by `/reload`. The
            // route and replay flags moved to the user configuration in S3.1,
            // and S3.2 moved the context control and skill selection to the
            // document level, so they are read from the document here.
            let overlay: &[siralos_core::composition::ProfileOverlayEntry] =
                document
                    .profile
                    .as_ref()
                    .map_or(&[], |profile| profile.overlay.as_slice());
            let payload = format!(
                "overlay={overlay:?};context={:?};skills={:?}",
                document.context, document.skills,
            );
            Some(siralos_core::identity::sha256_hex(payload.as_bytes()))
        }
    }
}

/// The pure reload report over one user-configuration read and one workspace
/// profile observation.
pub(super) fn reload_report_from(
    config: &UserConfig,
    loaded_document: &WorkspaceDocumentLoad,
    current_provider: Option<&str>,
    current_model: Option<&str>,
    current_credential_raw: Option<&str>,
    current_endpoint: Option<&str>,
    current_protocol: &str,
) -> (String, Option<ReloadedConfig>) {
    if let WorkspaceDocumentLoad::Invalid { diagnostic } = loaded_document {
        return (
            format!(
                "reload not applied: {}\n",
                safe_profile_diagnostic(diagnostic)
            ),
            None,
        );
    }
    let fresh = recompose_provider_snapshot(config);
    if !fresh.applied {
        let want_provider = fresh.provider.as_deref();
        let want_model = fresh.model.as_deref();
        let want_endpoint = fresh.endpoint.as_deref();
        let provider_unchanged =
            want_provider == current_provider.filter(|s| !s.is_empty());
        let model_unchanged =
            want_model == current_model.filter(|s| !s.is_empty());
        let endpoint_unchanged =
            want_endpoint == current_endpoint.filter(|s| !s.is_empty());
        if provider_unchanged && model_unchanged && endpoint_unchanged {
            ("reload: no provider route configured — startup would use the deterministic fake on pure Host policy; live session already there, nothing would change\n"
                .to_owned(), reloaded_config(&fresh))
        } else {
            ("reload: no provider route configured — startup would use the deterministic fake on pure Host policy; live session differs, restart to converge\n"
                .to_owned(), reloaded_config(&fresh))
        }
    } else {
        let mut parts: Vec<String> = Vec::new();
        let incoming_credential = fresh.credential_raw.as_deref();
        let redact_both = |value: Option<&str>| {
            let first = display_field_redacted(value, current_credential_raw);
            display_field_redacted(Some(&first), incoming_credential)
        };
        let redact_endpoint_both = |value: Option<&str>| {
            let first =
                display_endpoint_redacted(value, current_credential_raw);
            display_endpoint_redacted(Some(&first), incoming_credential)
        };
        let want_provider = fresh.provider.as_deref();
        let current_provider = current_provider.filter(|s| !s.is_empty());
        if want_provider == current_provider {
            parts.push("provider unchanged".to_owned());
        } else {
            parts.push(format!(
                "provider {} -> {} (restart to converge)",
                redact_both(current_provider),
                redact_both(want_provider)
            ));
        }
        let want_model = fresh.model.as_deref();
        let current_model = current_model.filter(|s| !s.is_empty());
        if want_model == current_model {
            parts.push("model unchanged".to_owned());
        } else {
            parts.push(format!(
                "model {} -> {}",
                redact_both(current_model),
                redact_both(want_model)
            ));
        }
        let credential_same =
            fresh.credential_raw.as_deref() == current_credential_raw;
        if credential_same {
            parts.push("credential unchanged".to_owned());
        } else {
            let want_cred =
                redacted_credential_token(fresh.credential_raw.as_deref());
            let current_cred =
                redacted_credential_token(current_credential_raw);
            parts.push(format!("credential {current_cred} -> {want_cred}"));
        }
        let want_endpoint = fresh.endpoint.as_deref();
        let current_endpoint = current_endpoint.filter(|s| !s.is_empty());
        if want_endpoint == current_endpoint {
            parts.push("endpoint unchanged".to_owned());
        } else if want_endpoint.is_none() || current_endpoint.is_none() {
            parts.push(format!(
                "endpoint {} -> {}",
                redact_endpoint_both(current_endpoint),
                redact_endpoint_both(want_endpoint)
            ));
        } else {
            parts.push("endpoint changed".to_owned());
        }
        if fresh.protocol == current_protocol {
            parts.push("protocol unchanged".to_owned());
        } else {
            parts.push(format!(
                "protocol {current_protocol} -> {}",
                fresh.protocol
            ));
        }
        if parts.iter().all(|p| p.ends_with("unchanged")) {
            (
                format!("reload: {}\n", parts.join("; ")),
                reloaded_config(&fresh),
            )
        } else {
            (
                format!("reload would change: {}\n", parts.join("; ")),
                reloaded_config(&fresh),
            )
        }
    }
}
