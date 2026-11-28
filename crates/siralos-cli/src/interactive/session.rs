//! Session composition: the shared [`SessionComposition`] both
//! frontends drive, its worker-session implementation, and the
//! context audit the `/context` command reports.

use super::apply_declared_modules;
use super::{
    ApplicationProjectionConfig, BTreeMap, BashTool, ComposedSkills,
    ConfigurationError, ContextCapacity, ContextClaimDecision, ContextPolicy,
    DEFAULT_REVIEW_PROVIDER_ID, EditTool, EffectiveRunPolicy, FlushError,
    FlushOutcome, HostCredential, HostProvider, InteractiveError,
    InteractiveOptions, ModuleHost, ModuleLifecycle, ModuleManifest,
    PermissionPolicy, PermissionRule, PolicyRule, ProjectionService, Rc,
    ReadTool, RecordedReplayProvider, ReplayStoreLoadError,
    RetainingReplayRecorder, SCOPED_SYSTEM_INSTRUCTIONS,
    SIRALOS_SYSTEM_INSTRUCTIONS, SKILL_CATALOG_SEGMENT_ID, SegmentInput,
    SessionProvider, SessionReadScope, SiralosApplication, Stability,
    ToolLoopEvent, ToolRegistry, UiFeedInputs, WorkspaceListTool,
    WorkspaceProfileLoad, WorkspaceSearchTool, WriteTool,
    apply_reloaded_config, approve_workspace_profile,
    compose_skill_turn_segment, compose_skills_segment,
    declare_and_compose_profile, effective_profile_identity,
    effective_profile_protocol, evaluate_context_claim, load_replay_store,
    load_sourced_user_specs, load_user_configuration,
    load_workspace_profile_snapshot, module_ui_state, non_live_state_digest,
    redact_skill_text, redacted_credential_display,
    reload_authority_is_revalidated, reload_report_from_load,
    render_context_segment, render_tools_segment, render_ui_preview_text,
    resolve_spec_content, resolve_workspace_root, safe_alias_for_display,
    safe_profile_diagnostic, safe_report_text, session_host_rules,
    skill_catalog_segment, verify_session_lock, write_replay_store,
};

#[cfg(test)]
use super::model::ScriptedProvider;

use crate::configuration::{UserPromptLoad, load_user_prompt};

/// Flush the retaining record-replay recorder at session exit — the SINGLE
/// function both loops call (T4 consolidation; decision 78 B2).
pub(super) fn flush_record_replay(
    record_recorder: Option<Rc<RetainingReplayRecorder>>,
    replay_store_path: &std::path::Path,
) -> Result<FlushOutcome, FlushError> {
    let Some(recorder) = record_recorder else {
        return Ok(FlushOutcome::NoRecorder);
    };
    let snapshot = recorder.replayable_records_snapshot();
    let persistable =
        siralos_adapters::provider::replay::replayable_recording_snapshot(
            &snapshot,
        );
    match write_replay_store(replay_store_path, &persistable) {
        Ok(count) => {
            eprintln!("siralos: replay store persisted: {count}");
            Ok(FlushOutcome::Persisted { recordings: count })
        }
        Err(_err) => {
            eprintln!("siralos: replay store not persisted (details hidden)");
            Err(FlushError::Persistence(
                "replay store write failed (details hidden)".to_owned(),
            ))
        }
    }
}

/// On-demand selected-skill state for one session.
///
/// The ordinary projection carries only eligible selected names. A
/// `/skill` invocation temporarily appends exactly one bounded body
/// segment and restores the base segments when the turn settles.
pub(super) struct SessionSkills {
    selected: Vec<String>,
    declared: std::collections::BTreeSet<String>,
    /// Raw eligible selected names, retained for a live credential refresh.
    eligible: Vec<String>,
    base_segments: Vec<SegmentInput>,
    active: bool,
}

impl SessionSkills {
    fn new(
        composed: ComposedSkills,
        base_segments: Vec<SegmentInput>,
    ) -> Self {
        Self {
            selected: composed.selected,
            declared: composed.declared,
            eligible: composed.eligible,
            base_segments,
            active: false,
        }
    }

    /// Re-render the cached names-only catalog with the active redactor.
    ///
    /// The raw eligible identifiers are the retained lookup keys; only the
    /// rendered segment changes. A live credential change must not leave a
    /// catalog rendered with the previous credential's redactor, because the
    /// ordinary turn, the next `/skill` turn, and the post-turn restoration
    /// all read these same base segments.
    pub(super) fn refresh_catalog<P>(
        &mut self,
        application: &mut SiralosApplication<'_, P>,
        credential: Option<&HostCredential>,
    ) -> Result<(), String>
    where
        P: siralos_core::provider::ModelProvider,
    {
        let Some(segment) = skill_catalog_segment(&self.eligible, credential)
        else {
            return Ok(());
        };
        let Some(existing) = self
            .base_segments
            .iter_mut()
            .find(|candidate| candidate.id == SKILL_CATALOG_SEGMENT_ID)
        else {
            return Err(
                "the cached skill catalog segment is missing".to_owned()
            );
        };
        *existing = segment;
        if !self.active {
            application
                .set_projection_segments(self.base_segments.clone())
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// The cached names-only catalog segment, for regression tests that must
    /// observe a live credential refresh without a provider request.
    #[cfg(test)]
    pub(super) fn catalog_segment(&self) -> Option<&SegmentInput> {
        self.base_segments
            .iter()
            .find(|segment| segment.id == SKILL_CATALOG_SEGMENT_ID)
    }

    /// Validate and start one on-demand skill turn. Only an approved,
    /// selected, declared name can be loaded; the body is projected for
    /// this turn and its tool rounds, then restored by [`Self::settle`].
    pub(super) fn invoke<P: siralos_core::provider::ModelProvider>(
        &mut self,
        application: &mut SiralosApplication<'_, P>,
        workspace_root: &std::path::Path,
        scoped: bool,
        credential: Option<&HostCredential>,
        name: &str,
        task: &str,
    ) -> Result<(), String> {
        if scoped {
            return Err(redact_skill_text(
                "skill unavailable: workspace skills are unavailable in this session"
                    .to_owned(),
                credential,
            ));
        }
        if self.selected.is_empty() {
            return Err(redact_skill_text(
                "skill unavailable: no skills are selected by the applied profile"
                    .to_owned(),
                credential,
            ));
        }
        let safe_name = crate::sanitize::sanitize_for_display(name);
        if !self.selected.iter().any(|selected| selected == name) {
            return Err(redact_skill_text(
                format!(
                    "skill unavailable: {safe_name} (not selected by the applied profile)"
                ),
                credential,
            ));
        }
        if !self.declared.contains(name) {
            return Err(redact_skill_text(
                format!(
                    "skill unavailable: {safe_name} (not in the workspace catalog)"
                ),
                credential,
            ));
        }
        let skill = match siralos_adapters::skills_loader::load_workspace_skill(
            workspace_root,
            name,
        ) {
            Ok(
                siralos_adapters::skills_loader::SkillDefinitionLoad::Found(
                    skill,
                ),
            ) => skill,
            Ok(
                siralos_adapters::skills_loader::SkillDefinitionLoad::Absent,
            ) => {
                return Err(redact_skill_text(
                    format!(
                        "skill unavailable: {safe_name} (not in the workspace catalog)"
                    ),
                    credential,
                ));
            }
            Err(failure) => {
                eprintln!("siralos: skill not trusted: {}", failure.message);
                return Err(redact_skill_text(
                    format!(
                        "skill unavailable: {safe_name} (skill catalog is not trusted)"
                    ),
                    credential,
                ));
            }
        };
        let mut segments = self.base_segments.clone();
        segments.push(compose_skill_turn_segment(&skill, credential));
        application
            .set_projection_segments(segments)
            .map_err(|error| error.to_string())?;
        self.active = true;
        if let Err(error) = application.send_prompt(task.to_owned()) {
            let _ = self.settle(application);
            return Err(error.to_string());
        }
        Ok(())
    }

    /// Restore the ordinary names-only projection after the skill turn.
    pub(super) fn settle<P: siralos_core::provider::ModelProvider>(
        &mut self,
        application: &mut SiralosApplication<'_, P>,
    ) -> Result<(), String> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        application
            .set_projection_segments(self.base_segments.clone())
            .map_err(|error| error.to_string())
    }
}

/// One composed session: every host-owned handle both frontends need.
///
/// T4 (decision 108) permanent residual: `compose_session` stops where the
/// frontends diverge — the stdio loop owns `reader`/`writer` generics and
/// the TUI loop owns the `TerminalGuard`/`Terminal`/`TuiState`/`TuiSink`
/// terminal state. Nothing else is per-frontend: the provider, registry,
/// policy, application, hosts, manifests, profile/context wiring, and the
/// replay-store flush inputs are all composed once here.
///
/// Ownership note: `ToolRegistry` holds `Box<dyn Tool>`, is not `Clone`, and
/// `SiralosApplication::new` borrows it — so the application cannot own it and
/// the bundle cannot clone it. The bundle therefore carries that borrow
/// (`application: SiralosApplication<'a, _>`), the composed registry's
/// immutable OBSERVABLE state — the registration-ordered definitions snapshot
/// (`definitions()` returns freshly cloned owned values) — and the `/tools`
/// render uses the shared [`render_tools_segment`] helper both loops call.
/// Both owners are locals of the [`compose_session`] frame, so the borrow is
/// bounded by the composition's own scope rather than leaked to `'static`.
pub(crate) struct SessionComposition<'a> {
    /// On-demand selected-skill state for this session.
    pub(super) skills: SessionSkills,
    /// Canonical workspace root.
    pub(super) workspace_root: std::path::PathBuf,
    /// Registration-ordered tool definitions snapshot (same content as
    /// `registry.definitions()` — immutable, so byte-equal forever).
    pub(super) tool_definitions:
        Vec<siralos_core::tool::registry::RegisteredToolInfo>,
    /// Effective permission policy.
    pub(super) policy: PermissionPolicy,
    /// Whether this is a one-run scoped read-only session.
    pub(super) scoped: bool,
    /// The accepted one-run Read scope, retained for display-path gating and
    /// tests. The model-facing tools hold their own clone of the policy; this
    /// copy never grants anything.
    pub(super) read_scope: Option<SessionReadScope>,
    /// The resolved module record for an approved scoped prebuilt plugin.
    pub(super) scoped_module: Option<siralos_adapters::module::ModuleRecord>,
    /// The advisory lock decision computed from that record at startup.
    pub(super) scoped_lock:
        Option<siralos_core::composition::LockVerificationDecision>,
    /// The advisory build state computed at startup from the same declared
    /// build set the lock binds. Presentation only; it grants nothing.
    pub(super) scoped_build: Option<super::BuildStatus>,
    /// The shared host for the opt-in one-time outside read.
    #[cfg(windows)]
    pub(super) outside_host: Option<siralos_adapters::tool::OutsideReadHost>,
    /// Host application over the session provider.
    pub(super) application: SiralosApplication<'a, SessionProvider>,
    /// The live session provider behind the application borrow. A `/model`
    /// switch updates its interior-mutable model cell in place, so the NEXT
    /// provider request uses the new id without re-composing
    /// provider/endpoint/credential.
    pub(super) live_provider: &'a SessionProvider,
    /// Installed module hosts by module id.
    pub(super) hosts: BTreeMap<String, ModuleHost>,
    /// Spec-only module lifecycles by module id (manifests that name
    /// no component; ADR 0039 §7).
    pub(super) hostless: BTreeMap<String, ModuleLifecycle>,
    /// Loaded module manifests by module id.
    pub(super) manifests: BTreeMap<String, ModuleManifest>,
    /// Effective Host policy captured at composition. `/rebuild` reuses it
    /// for advisory lock verification; it never re-applies `[profile]`.
    pub(super) effective_policy: EffectiveRunPolicy,
    /// Applied profile's context control, if any.
    pub(super) context_control: Option<ContextPolicy>,
    /// Whether the approved profile opted into the detailed context pane.
    ///
    /// This is a display opt-in only: the pane renders the shared
    /// `LastProjection` inspector view, so enabling it performs no workspace
    /// scan and registers no tools.
    pub(super) context_system_enabled: bool,
    /// Host-observed provider facts for the bottom row: token totals and
    /// accumulated provider round time, exactly as the session observed
    /// them. Display-only; never recorded, digested, or replayed.
    pub(super) session_metrics: crate::tui::SessionMetrics,
    /// Retaining replay recorder for the record-replay flush, if any.
    pub(super) record_recorder: Option<Rc<RetainingReplayRecorder>>,
    /// Replay-store path for load + flush.
    pub(super) replay_store_path: std::path::PathBuf,
    /// Applied provider name from the composed profile (U5/U7).
    pub(super) applied_provider: Option<String>,
    /// Applied model name from the composed profile (U5/U7).
    pub(super) applied_model: Option<String>,
    /// Applied model display name — shown in header/status instead of raw model (S5).
    pub(super) applied_model_display_name: Option<String>,
    /// Applied endpoint from the composed profile (H6 host for picker).
    pub(super) applied_endpoint: Option<String>,
    /// Whether the credential for the applied provider RESOLVED (U7). Crosses
    /// to the frontend as `SessionStatus::credential_resolved` -- the fact, not
    /// the value.
    pub(super) credential_present: bool,
    /// Retained credential for /models fetch (I6) — the live HostCredential
    /// (if any) resolved from the profile's `credential = "env:..."` or `key:...`.
    pub(super) applied_credential:
        Option<siralos_adapters::provider::HostCredential>,
    /// Raw credential string for redacted display (key:*** / env:NAME).
    pub(super) applied_credential_raw: Option<String>,
    /// The trusted user-config path to re-read before `/reload` accepts a
    /// changed profile. The approval is intentionally not cached across a
    /// profile edit: updating this file is the reapproval operation.
    pub(super) profile_approval_path: std::path::PathBuf,
    /// Protocol string the session's provider was built with (snapshot of
    /// `applied_protocol.as_str()` at composition; `/reload` diffs this).
    pub(super) applied_protocol_str: String,
    /// Digest of applied non-route profile state (overlay/context/skills/
    /// replay flags/context-system). Reload compares this before deciding
    /// whether live authority must be revoked. Module declarations are
    /// applied by `/rebuild`, not by `/reload`.
    pub(super) applied_non_live_digest: Option<String>,
    /// Set when a reload invalidates/absent the trusted profile. Further turns
    /// are refused until a fresh composition is created.
    pub(super) authority_revoked: bool,
    /// Host-owned startup notices for the owning frontend to render once
    /// through the terminal sanitizer (static strings; never model
    /// output, never paths). `pub(crate)` because the headless entry
    /// renders them too; the batch evaluation path has no terminal and
    /// ignores them.
    pub(crate) startup_notices: Vec<String>,
}

/// C2 (ticket 130): the composition IS the worker's session.
///
/// The adapter is thin on purpose -- `SessionComposition` already owns the
/// application, the live provider behind it, the context session and the
/// recorder, which are exactly the things the worker loop needs. Implementing
/// the trait here (rather than on `SiralosApplication`) is what lets `pane()`
/// read the context metrics and `flush()` reach the recordings.
// C2 step 3b: the drain's source seam, implemented by pure delegation. The
// stdio and TUI loops keep calling \`drain_events\` with the composed session,
// so this changes no behaviour -- it is what makes the source swappable.
impl<'a, P> crate::session_worker::EventSource for SiralosApplication<'a, P>
where
    P: siralos_core::provider::ModelProvider,
{
    fn poll_event(&mut self) -> Option<ToolLoopEvent> {
        SiralosApplication::poll_event(self)
    }

    fn cancel(&mut self) {
        SiralosApplication::cancel(self);
    }
}

impl<'a> SessionComposition<'a> {
    /// Share the worker's frontend cancel flag with the application token.
    ///
    /// Called once before the worker loop starts, so the provider's bounded
    /// read loop can observe Ctrl+C while the worker is blocked.
    pub(crate) fn set_external_cancel_flag(
        &mut self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.application.set_external_cancel_flag(flag);
    }

    /// Poll one application event and harvest any provider facts the step
    /// completed.
    ///
    /// Usage and round time are take-once at the provider seam, so
    /// harvesting on every poll attributes each round of a tool loop
    /// exactly once; waiting for the terminal event would drop every
    /// round but the last. Display-only, and `None` stays `None`: nothing
    /// is fabricated when a round reported nothing.
    fn poll_application_event(&mut self) -> Option<ToolLoopEvent> {
        let event = self.application.poll_event()?;
        // The one harvest definition (`SessionProvider::harvest_round`): the
        // stdio dispatcher's drain calls the same one, so neither frontend can
        // lose a round the other counts.
        self.live_provider.harvest_round(&mut self.session_metrics);
        Some(event)
    }
}

impl crate::session_worker::EventSource for SessionComposition<'_> {
    fn poll_event(&mut self) -> Option<ToolLoopEvent> {
        self.poll_application_event()
    }

    fn cancel(&mut self) {
        self.application.cancel();
    }
}

impl crate::session_worker::WorkerSession for SessionComposition<'_> {
    fn send_prompt(&mut self, prompt: &str) -> Result<(), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        self.application
            .send_prompt(prompt.to_owned())
            .map_err(|error| error.to_string())
    }

    fn invoke_skill(&mut self, name: &str, task: &str) -> Result<(), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        let Self {
            skills,
            application,
            workspace_root,
            scoped,
            applied_credential,
            ..
        } = self;
        skills.invoke(
            application,
            workspace_root,
            *scoped,
            applied_credential.as_ref(),
            name,
            task,
        )
    }

    fn turn_settled(&mut self) {
        // Restore the ordinary names-only skill projection before the
        // demand loop snapshots the settled turn.
        let _ = self.skills.settle(&mut self.application);
        #[cfg(windows)]
        if let Some(host) = &self.outside_host {
            // A prepared request that the model did not spend in this turn is
            // released with the turn; no handle outlives the decision.
            host.settle_unspent();
        }
    }
    fn poll_event(&mut self) -> Option<siralos_core::tool::ToolLoopEvent> {
        self.poll_application_event()
    }

    fn is_responding(&self) -> bool {
        self.application.is_responding()
    }

    fn scoped_replacement_refusal(&self) -> Option<String> {
        // A scoped composition refuses replay before it starts (the provider
        // would otherwise have no live route). Detect the same condition here
        // so `/permissions` leaves this session intact instead of stopping it.
        if matches!(self.live_provider, SessionProvider::Replay(_)) {
            return Some(
                "permissions: not applied: this approved replay profile cannot start a Read-only scoped session; the current session is unchanged and /context still answers"
                    .to_owned(),
            );
        }
        None
    }

    fn context_use(&self) -> Option<crate::tui::ContextUse> {
        self.current_context_use()
    }

    fn pane(&self) -> Option<crate::tui::ContextPaneData> {
        let control = match self.context_claim_decision() {
            ContextClaimDecision::Fresh => crate::tui::PaneControl::Live,
            ContextClaimDecision::Stale { .. } => {
                crate::tui::PaneControl::Stale
            }
            ContextClaimDecision::Refused { .. } => {
                crate::tui::PaneControl::Refused
            }
        };
        crate::tui::build_context_pane(
            self.context_system_enabled,
            self.application.last_projection(),
            control,
        )
    }

    fn context_report(&self) -> String {
        // The SAME renderer the stdio dispatcher writes: the projection claim,
        // the shared workspace-source and history-reduction inspector view,
        // and the applied profile's context control. All inputs live here
        // (decision 168 R4: a report belongs where the control is applied).
        // Ordinary TUI, `--stdio`, and scoped sessions render the same
        // inspector bytes.
        render_context_segment(
            &self.application,
            self.context_control.as_ref(),
        )
    }

    fn tools_report(&self) -> String {
        // Same as stdio: the registration-ordered definitions plus the current
        // projection, both of which live here (the registry is borrowed by the
        // application and is not `Clone`).
        render_tools_segment(
            &self.tool_definitions,
            &self.policy,
            &self.application,
        )
    }

    fn modules_report(&self) -> String {
        // A scoped session reports the record resolved at activation, never the
        // declaration currently on disk. The lock decision was computed from
        // that same record at startup and is advisory.
        super::modules_report(
            self.scoped,
            &self.workspace_root,
            self.scoped_module.as_ref(),
            self.scoped_build.as_ref(),
            self.scoped_lock.as_ref(),
        )
    }

    fn set_model(&mut self, model: &str) -> Result<(), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        if !siralos_core::composition::is_model_id(model) {
            return Err("model id is invalid".to_owned());
        }
        // D3: the FRONTEND persists the profile first; the worker only applies
        // it live, so persist-before-live stays true without shared state.
        if !self.live_provider.set_live_model(model) {
            return Err("model switch is unavailable for this provider mode; restart required".to_owned());
        }
        // A display name belongs to the model it was declared for: keeping the
        // old one would label the new model with the old model's name.
        if self.applied_model.as_deref() != Some(model) {
            self.applied_model_display_name = None;
        }
        self.applied_model = Some(model.to_owned());
        Ok(())
    }

    fn fetch_models(
        &mut self,
        cancellation: &crate::session_worker::CancelFlag,
    ) -> Result<Vec<String>, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        // Route the command through the effective provider instance. Named
        // providers must not inherit a workspace endpoint or credential;
        // Generic uses its own live cells. The cancel flag is polled by the
        // bounded model-list probe so TUI interruption does not wait for HTTP.
        self.live_provider.fetch_models_cancellable(cancellation.flag())
    }

    fn rebuild(&mut self) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        if self.scoped {
            return Err(
                "read-scope session: module rebuild is disabled for this run"
                    .to_owned(),
            );
        }
        // The registry and the hosts live here, so the mutation does too
        // (decision 168 R4). `[profile]` is deliberately not re-read:
        // `/rebuild` applies module declarations only.
        let outcome = apply_declared_modules(
            &self.workspace_root,
            &mut self.hosts,
            &mut self.hostless,
            &mut self.manifests,
        );
        let lock_decision = verify_session_lock(
            &self.workspace_root,
            &self.effective_policy,
            &outcome.records,
        );
        let mut report = outcome.render();
        if let Some(reason) = &lock_decision.reason {
            report.push_str(&format!("lock: {reason}\n"));
        }
        Ok(report)
    }

    fn ui_preview(&self, id: &str) -> String {
        // Same render path as the stdio dispatcher: the session
        // holds the registry snapshot, policy, and application, so
        // feed content resolves here (decision 168 R4). A scoped
        // session has no module feeds to resolve.
        let state_dir = siralos_adapters::paths::state_dir().ok();
        let modules = if self.read_scope.is_some() {
            Vec::new()
        } else {
            crate::interactive::ui::load_feed_module_declarations(
                &self.workspace_root,
            )
        };
        let inputs = crate::interactive::ui::UiFeedInputs {
            root: &self.workspace_root,
            tools: &self.tool_definitions,
            policy: &self.policy,
            modules: &modules,
            last_projection: self.application.last_projection(),
            checkpoint_state_dir: state_dir.as_deref(),
            now_utc_ms: siralos_adapters::ui_feeds::now_utc_millis(),
            scoped: self.read_scope.is_some(),
        };
        render_ui_preview_text(&inputs, id)
    }

    fn panels_report(&self) -> crate::tui::UiPanels {
        use siralos_core::ui::{UiRegistry, project_components};
        // User specs plus module-declared specs gated by
        // lifecycle and feed authority (ADR 0039 §5); user ids win
        // every conflict. Unreadable user documents render as the
        // empty host here; the typed refusal surfaces through
        // `/ui-list`.
        let user = load_sourced_user_specs(&self.workspace_root)
            .unwrap_or_default()
            .into_iter()
            .map(|sourced| sourced.spec)
            .collect::<Vec<_>>();
        let mut sources = Vec::new();
        for (id, manifest) in &self.manifests {
            let (state, grant) =
                module_ui_state(id, &self.hosts, &self.hostless);
            sources.push(crate::interactive::ui::ModuleUiSource {
                id: id.clone(),
                manifest,
                state,
                grant,
            });
        }
        let merged = siralos_core::ui::merge_specs(
            user,
            crate::interactive::ui::module_ui_specs(&sources),
        );
        let mut registry = UiRegistry::new();
        for item in &merged {
            if !item.spec.enabled() {
                continue;
            }
            if registry.insert(item.spec.clone()).is_err() {
                continue;
            }
        }
        let state_dir = siralos_adapters::paths::state_dir().ok();
        let modules = if self.read_scope.is_some() {
            // A scoped session has no module declarations to display and must
            // not read the workspace's module block on a display path.
            Vec::new()
        } else {
            crate::interactive::ui::load_feed_module_declarations(
                &self.workspace_root,
            )
        };
        // Resolve at the seam: no intermediate map, so a feed
        // refusal defaults to the empty slot right where the
        // projector asks for content.
        let inputs = UiFeedInputs {
            root: &self.workspace_root,
            tools: &self.tool_definitions,
            policy: &self.policy,
            modules: &modules,
            last_projection: self.application.last_projection(),
            checkpoint_state_dir: state_dir.as_deref(),
            now_utc_ms: siralos_adapters::ui_feeds::now_utc_millis(),
            scoped: self.read_scope.is_some(),
        };
        let projection = project_components(&registry, |spec| {
            resolve_spec_content(&inputs, spec).unwrap_or_default()
        });
        crate::tui::UiPanels { projection, selected: 0 }.clamped()
    }

    fn status(&self) -> crate::session_worker::SessionStatus {
        if self.authority_revoked {
            return crate::session_worker::SessionStatus {
                status: "authority revoked; restart required".to_owned(),
                provider: None,
                model: None,
                endpoint: None,
                protocol: "revoked".to_owned(),
                effective_profile_identity: effective_profile_identity(
                    &self.effective_policy,
                ),
                credential_display: None,
                credential_resolved: false,
                live_model_switchable: false,
                metrics: crate::tui::SessionMetrics::default(),
                startup_notices: Vec::new(),
            };
        }
        // The same recipe the TUI entry used before the session moved here: the
        // display name wins when the profile declares one, and the context
        // metrics feed the usage segment.
        let redact_value = |value: &str| {
            let bounded = safe_report_text(value, 256);
            self.applied_credential
                .as_ref()
                .map(|credential| credential.redact_text(&bounded))
                .unwrap_or(bounded)
        };
        let model = self
            .applied_model_display_name
            .clone()
            .filter(|name| !name.is_empty())
            .or_else(|| self.applied_model.clone())
            .map(|value| safe_alias_for_display(&redact_value(&value)));
        let provider = self
            .applied_provider
            .as_deref()
            .map(|value| safe_alias_for_display(&redact_value(value)));
        let endpoint = self.live_provider.effective_endpoint().as_deref().map(
            |endpoint| {
                let projected =
                    siralos_adapters::provider::safe_endpoint_for_credential(
                        endpoint,
                        self.applied_credential.as_ref(),
                    );
                let lower = projected.to_ascii_lowercase();
                if lower.contains("sk-")
                    || lower.contains("key:")
                    || lower.contains("token")
                    || lower.contains("secret")
                {
                    "[ENDPOINT REDACTED]".to_owned()
                } else {
                    projected
                }
            },
        );
        let protocol =
            self.live_provider.effective_protocol().as_str().to_owned();
        // Host-observed usage metrics for the bottom row: token counts and
        // provider round time accumulate as the session observes rounds,
        // and context use comes from the same `LastProjection` the
        // `/context` inspector and the optional pane render (single source).
        // A refused Frozen claim suppresses the footer percentage; a stale
        // Pinned claim keeps the percentage and labels it stale even when the
        // pane is closed.
        let mut metrics = self.session_metrics.clone();
        metrics.context_use = self.current_context_use();
        crate::session_worker::SessionStatus {
            status: "ready".to_owned(),
            provider,
            model,
            endpoint,
            protocol,
            effective_profile_identity: effective_profile_identity(
                &self.effective_policy,
            ),
            credential_display: self
                .applied_credential_raw
                .as_deref()
                .map(|raw| redacted_credential_display(Some(raw))),
            // The RESOLUTION, not the value: the frontend's `/models` arm
            // decides on exactly this today.
            credential_resolved: self.credential_present,
            // The frontend persists BEFORE the worker applies, so it needs to
            // know here whether a switch is possible at all.
            live_model_switchable: self.live_provider.supports_live_model(),
            metrics,
            // Host-owned composition notices; the owning frontend
            // renders them once through the terminal sanitizer.
            // Re-sent on every status (reload re-announces a still-true
            // notice); only the startup path renders them.
            startup_notices: self.startup_notices.clone(),
        }
    }

    fn reload(&mut self) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by profile reload; restart required"
                    .to_owned(),
            );
        }
        // C2: the reload path (re-read, recompose, apply) now runs HERE, with
        // the session it mutates -- the same `reload_report` +
        // `apply_reloaded_config` pair both frontends call, so there is still
        // exactly one definition of what a reload does. The report is RETURNED
        // rather than printed: the frontend shows what happened, and the loop
        // cannot announce a reload that did not.
        let live_provider = self.live_provider;
        let live_model = live_provider.live_model();
        let fresh_config = match load_user_configuration(Some(
            &self.profile_approval_path,
        )) {
            Ok(config) => config,
            Err(_error) => {
                self.invalidate_live_authority();
                return Err(
                    "reload not applied: trusted user configuration could not be reloaded (details hidden)"
                        .to_owned(),
                );
            }
        };
        let fresh_snapshot =
            load_workspace_profile_snapshot(&self.workspace_root);
        let fresh_approved = approve_workspace_profile(
            &fresh_snapshot,
            fresh_config.config.profile_approval.as_deref(),
        );
        let reload_authorized = reload_authority_is_revalidated(
            &self.workspace_root,
            &self.profile_approval_path,
            &fresh_snapshot,
            &fresh_approved,
            &fresh_config,
        );
        let fresh_non_live = non_live_state_digest(&fresh_approved);
        let (mut report, recomposed) = reload_report_from_load(
            &fresh_approved,
            self.applied_provider.as_deref(),
            live_model.as_deref().or(self.applied_model.as_deref()),
            self.applied_credential_raw.as_deref(),
            self.applied_endpoint.as_deref(),
            self.applied_protocol_str.as_str(),
        );
        // Recompose/report work above is pure, but authority can drift while
        // it runs. Revalidate the exact snapshot and trusted config again at
        // the last gate before any live-cell mutation.
        let reload_authorized = reload_authorized
            && reload_authority_is_revalidated(
                &self.workspace_root,
                &self.profile_approval_path,
                &fresh_snapshot,
                &fresh_approved,
                &fresh_config,
            );
        if !reload_authorized {
            report.push_str(
                "reload not applied: profile authority could not be revalidated\n",
            );
        }
        let non_live_changed = reload_authorized
            && ((fresh_non_live.is_none()
                && self.applied_non_live_digest.is_some())
                || fresh_non_live.as_ref().is_some_and(|digest| {
                    Some(digest) != self.applied_non_live_digest.as_ref()
                }));
        let provider_would_change = reload_authorized
            && recomposed.as_ref().and_then(|value| value.provider.as_deref())
                != self.applied_provider.as_deref();
        // A live credential change must re-render the cached skill catalog
        // with the new redactor. Compare the resolved secret and the raw
        // reference before the live cells move; a changed env reference can
        // resolve to the same secret and still be a display change.
        let credential_before = self.applied_credential.clone();
        let credential_raw_before = self.applied_credential_raw.clone();
        let route_applied = reload_authorized
            && apply_reloaded_config(
                live_provider,
                self.applied_provider.as_deref(),
                live_model.as_deref(),
                &mut self.applied_model,
                &mut self.applied_model_display_name,
                &mut self.applied_endpoint,
                &mut self.applied_protocol_str,
                &mut self.applied_credential,
                &mut self.applied_credential_raw,
                recomposed,
                &mut report,
            );
        let credential_changed = credential_raw_before
            != self.applied_credential_raw
            || match (&credential_before, &self.applied_credential) {
                (Some(before), Some(after)) => !before.same_credential(after),
                (None, None) => false,
                _ => true,
            };
        let revoke_authority = !reload_authorized
            || !route_applied
            || provider_would_change
            || non_live_changed;
        if non_live_changed {
            report.push_str(
                "restart required: non-live profile state changed\n",
            );
        }
        if reload_authorized {
            if let Some(digest) = fresh_non_live {
                self.applied_non_live_digest = Some(digest);
            }
        }
        if revoke_authority {
            self.invalidate_live_authority();
            report.push_str(
                "profile reload invalidated live authority; further turns are refused until restart\n",
            );
        } else if credential_changed {
            // The ordinary turn, the next `/skill` turn, and the post-turn
            // restoration all read these base segments; rendering them from
            // the retained raw identifiers keeps the catalog consistent with
            // the credential the next request will carry.
            let refreshed = {
                let Self { skills, application, applied_credential, .. } =
                    self;
                skills
                    .refresh_catalog(application, applied_credential.as_ref())
            };
            if refreshed.is_err() {
                self.invalidate_live_authority();
                report.push_str(
                    "restart required: the skill catalog could not be refreshed with the new credential\n",
                );
            }
        }
        self.credential_present = self.applied_credential.is_some();
        Ok(report)
    }

    fn cancel(&mut self) {
        self.application.cancel();
    }

    fn enable_progress_ticks(&mut self) {
        self.application.enable_provider_progress_ticks();
    }

    fn flush(&mut self) {
        // Legacy compatibility wrapper. The worker uses `flush_result` so a
        // persistence failure cannot be reported as a successful stop.
        let _ = self.flush_result();
    }

    fn flush_result(&mut self) -> Result<FlushOutcome, FlushError> {
        // Exactly once, by the single owner (decision 78). `take` is what
        // makes that mechanical: a second flush finds nothing to flush.
        let recorder = self.record_recorder.take();
        flush_record_replay(recorder, &self.replay_store_path)
    }
}

impl SessionComposition<'_> {
    /// The Live/Pinned/Frozen decision over the complete inspector claim.
    ///
    /// The same evaluation `/context` renders; the optional pane and the
    /// footer percentage follow it.
    fn context_claim_decision(&self) -> ContextClaimDecision {
        evaluate_context_claim(
            self.application.last_projection(),
            self.context_control.as_ref(),
        )
    }

    /// The footer's context use for the CURRENT projection.
    ///
    /// The worker compares this between session events and republishes the
    /// footer only when it changes, so the pane and footer always describe
    /// the same projection (including mid-turn and held responses).
    fn current_context_use(&self) -> Option<crate::tui::ContextUse> {
        let claim = self.context_claim_decision();
        if matches!(&claim, ContextClaimDecision::Refused { .. }) {
            return None;
        }
        self.application.last_projection().map(|last| crate::tui::ContextUse {
            estimated_tokens: last.request.estimated_tokens,
            working_maximum: last.request.pressure.working_maximum,
            blocked: last.request.blocked.is_some(),
            stale: matches!(&claim, ContextClaimDecision::Stale { .. }),
        })
    }

    /// Install the trusted-UI prompt used by the opt-in outside request.
    #[cfg(windows)]
    pub(crate) fn set_outside_path_resolver(
        &self,
        resolver: siralos_adapters::tool::OutsidePathResolver,
    ) {
        if let Some(host) = &self.outside_host {
            host.set_path_resolver(resolver);
        }
    }

    /// Clone the outside-read host for the approval resolver.
    #[cfg(windows)]
    #[must_use]
    pub(crate) fn outside_host_clone(
        &self,
    ) -> Option<siralos_adapters::tool::OutsideReadHost> {
        self.outside_host.clone()
    }

    fn invalidate_live_authority(&mut self) {
        self.authority_revoked = true;
        self.credential_present = false;
        self.applied_credential = None;
        self.applied_credential_raw = None;
        self.applied_endpoint = None;
        self.applied_model = None;
        self.applied_model_display_name = None;
        let _ = self.live_provider.set_live_credential(None);
        let _ = self.live_provider.set_live_endpoint(None);
    }

    /// Flush the optional retaining recorder exactly once. Frontends that own
    /// a worker call its flush; synchronous callers use this at every return
    /// path so early failures cannot drop record-replay evidence.
    pub(crate) fn flush_replay(&mut self) -> Result<FlushOutcome, FlushError> {
        let recorder = self.record_recorder.take();
        flush_record_replay(recorder, &self.replay_store_path)
    }

    /// Install the synchronous approval resolver (worker thread setup
    /// only: stdio installs its own prompter around its owned reader
    /// and writer). Fails when a response is already active, exactly
    /// like projection setup.
    pub(crate) fn set_approval_resolver(
        &mut self,
        resolver: siralos_core::tool::SharedApprovalResolver,
    ) -> Result<(), siralos_core::tool::PromptStartError> {
        self.application.set_approval_resolver(resolver)
    }

    /// Ticket 135: provider-reported usage totalled over this session's
    /// recordings.
    ///
    /// `None` means the session recorded nothing at all -- there is no
    /// recorder, so this was not a `record-replay` run. `Some` with `None`
    /// fields means the recorder exists and the provider reported no usage:
    /// absent stays absent, never a fabricated zero (decision 102's rule).
    /// Read this BEFORE `flush()`, which hands the recorder away.
    pub(crate) fn usage_totals(
        &self,
    ) -> Option<siralos_core::evaluation::UsageTotals> {
        let recorder = self.record_recorder.as_ref()?;
        let recordings = recorder.records_snapshot();
        let mut totals = siralos_core::evaluation::UsageTotals::default();
        for recording in &recordings {
            accumulate_usage(
                &mut totals.input_tokens,
                recording.identity.input_tokens,
            );
            accumulate_usage(
                &mut totals.output_tokens,
                recording.identity.output_tokens,
            );
            accumulate_usage(
                &mut totals.cached_tokens,
                recording.identity.cached_tokens,
            );
        }
        Some(totals)
    }
}

/// Add one reported value to a running total, leaving it absent when nothing
/// reported one.
fn accumulate_usage(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or(0).saturating_add(value));
    }
}

/// Compose one session — the SINGLE definition both loops call (T4).
///
/// This is the verbatim T1 composition block both loops duplicated:
/// configuration gate, workspace root, workspace tools, host rules,
/// profile declare/compose, replay wiring, provider choice, module/context
/// selection, context-system build, registry, lock verification, skills
/// segment, projection config, application, hosts/manifests. The ONLY
/// per-frontend residual is the terminal I/O each loop owns after this
/// returns (stdio: `reader`/`writer`; TUI: guard/terminal/state/sink).
///
/// The provider and the registry are ordinary locals of this frame and are
/// only borrowed by the returned bundle, so `run` receives them as
/// [`SessionComposition<'s>`] and executes while both owners are alive. The
/// `for<'s>` binder is the ownership contract: `R` cannot name `'s`, so a
/// caller cannot smuggle a session (or anything borrowing one) past the two
/// owners' scope. Session teardown is therefore the normal scope exit — the
/// provider, its replay recorder clone, and the registry with its boxed
/// tools drop together, with no `Box::leak` and no global lifecycle manager.
pub(crate) fn compose_session<R>(
    options: InteractiveOptions<'_>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope(options, None, run)
}

/// Compose one session with an optional one-run Workspace Read scope.
pub(crate) fn compose_session_with_scope<R>(
    options: InteractiveOptions<'_>,
    scope: Option<SessionReadScope>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope_and_audit(
        options,
        scope,
        None,
        trusted_approval_audit_root(),
        run,
    )
}

/// Resolve the trusted user state directory for the approval audit.
///
/// The store appends beneath this root; a resolution failure is reported
/// as a startup notice and leaves the session without an audit sink.
pub(super) fn trusted_approval_audit_root() -> Option<std::path::PathBuf> {
    siralos_adapters::paths::state_dir().ok()
}

/// Compose one session with an explicit approval-audit root source.
///
/// Production passes the trusted state directory; tests pass an explicit
/// root so the install block runs without touching the real home.
fn compose_session_with_scope_and_audit<R>(
    options: InteractiveOptions<'_>,
    scope: Option<SessionReadScope>,
    test_provider: Option<SessionProvider>,
    audit_root: Option<std::path::PathBuf>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope_inner(
        options,
        scope,
        test_provider,
        true,
        audit_root,
        run,
    )
}

/// Test-only composition entry that substitutes a scripted provider.
///
/// The provider replaces ONLY the provider seam: the scope, tool
/// registration, policy, projection, and composition path are the
/// production ones. This is how a composed scoped session is exercised
/// end-to-end without a live route.
#[cfg(all(test, windows))]
pub(crate) fn compose_session_with_scope_for_test<R>(
    options: InteractiveOptions<'_>,
    scope: Option<SessionReadScope>,
    provider: ScriptedProvider,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope_inner(
        options,
        scope,
        Some(SessionProvider::Test(provider)),
        false,
        None,
        run,
    )
}

/// Compose an ordinary session with a scripted provider for tests.
#[cfg(test)]
pub(crate) fn compose_session_with_provider_for_test<R>(
    options: InteractiveOptions<'_>,
    provider: ScriptedProvider,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope_inner(
        options,
        None,
        Some(SessionProvider::Test(provider)),
        false,
        None,
        run,
    )
}

/// Compose with an explicit approval-audit root.
///
/// Tests exercise the production install path without writing beneath the
/// real trusted user state directory.
#[cfg(test)]
pub(crate) fn compose_session_with_audit_root_for_test<R>(
    options: InteractiveOptions<'_>,
    scope: Option<SessionReadScope>,
    provider: ScriptedProvider,
    audit_root: std::path::PathBuf,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_with_scope_and_audit(
        options,
        scope,
        Some(SessionProvider::Test(provider)),
        Some(audit_root),
        run,
    )
}

/// One activated scoped tool plus the resolved record it reports.
#[cfg(windows)]
type ActivatedOutlineTool = (
    Box<dyn siralos_core::tool::Tool>,
    siralos_adapters::module::ModuleRecord,
);

/// Activate at most one Host-approved prebuilt outline plugin.
///
/// The workspace declaration requests the selection; the trusted user
/// configuration's exact `(id, ABI, digest)` approval authorizes it. A missing
/// or mismatched approval, an absent declaration, or an incompatible artifact
/// leaves the tool out of the scoped session.
#[cfg(windows)]
fn approved_outline_tool(
    workspace_root: &std::path::Path,
    scope: &SessionReadScope,
    approval: Option<&siralos_adapters::config::ModuleApproval>,
) -> Result<Option<ActivatedOutlineTool>, String> {
    use siralos_adapters::tool::rust_outline::activate_prebuilt_outline;

    match activate_prebuilt_outline(
        workspace_root,
        approval,
        scope.policy.clone(),
    ) {
        Ok(Some((tool, record))) => Ok(Some((Box::new(tool), record))),
        Ok(None) => Ok(None),
        Err(reason) => Err(format!("siralos: {reason}; tool omitted")),
    }
}

/// The Host rules for one session shape: the ordinary posture, plus the
/// scoped session's outside-read preparation/read pair.
pub(super) fn composed_host_rules(scoped: bool) -> Vec<PolicyRule> {
    let mut host_rules = session_host_rules();
    if scoped {
        // The scoped Windows session exposes prepare-on-user-path and a
        // one-time approval-gated read. The prepare call itself reads no
        // bytes; the read capability is Ask so the approval gate runs.
        host_rules.push(PolicyRule {
            capability: siralos_core::tool::CapabilityId::parse(
                "outside.request",
            )
            .expect("outside.request is a valid capability id"),
            rule: PermissionRule::Allow,
        });
        host_rules.push(PolicyRule {
            capability: siralos_core::tool::CapabilityId::parse(
                "outside.read",
            )
            .expect("outside.read is a valid capability id"),
            rule: PermissionRule::Ask,
        });
    }
    host_rules
}

/// Why a scoped session must refuse this loaded profile, if anything.
///
/// The explicit `siralos profile lock` command and scoped startup both call
/// this so the lock describes a configuration startup would actually accept.
pub(super) fn scoped_profile_refusal(
    loaded_profile: &WorkspaceProfileLoad,
    effective: &EffectiveRunPolicy,
) -> Option<String> {
    match loaded_profile {
        WorkspaceProfileLoad::Record(record)
            if effective.applied_profile.is_some() && record.replay =>
        {
            Some(
                "read-scope session: replay is not available for this run; remove replay = true from the approved profile or start without --permissions"
                    .to_owned(),
            )
        }
        _ => None,
    }
}

fn compose_session_with_scope_inner<R>(
    options: InteractiveOptions<'_>,
    scope: Option<SessionReadScope>,
    test_provider: Option<SessionProvider>,
    approval_audit: bool,
    approval_audit_root: Option<std::path::PathBuf>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    let scoped = scope.is_some();
    // --- The verbatim T1 composition both loops duplicated (one copy now).
    let composed = load_user_configuration(options.config_path)?;
    if composed.review_provider_id != DEFAULT_REVIEW_PROVIDER_ID {
        return Err(InteractiveError::Configuration(
            ConfigurationError::UnknownReviewProvider {
                provider_id: composed.review_provider_id,
            },
        ));
    }
    let workspace_root = match options.workspace_root {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()
            .map_err(InteractiveError::CurrentDirectory)?,
    };
    let workspace_root = resolve_workspace_root(&workspace_root)?;
    #[cfg(windows)]
    let mut outside_host = None;
    #[cfg(windows)]
    let mut scoped_module: Option<siralos_adapters::module::ModuleRecord> =
        None;
    #[cfg(not(windows))]
    let scoped_module: Option<siralos_adapters::module::ModuleRecord> = None;
    let mut startup_notices = Vec::new();
    let user_prompt = load_user_prompt(&composed.path);
    if let UserPromptLoad::Invalid(reason) = &user_prompt {
        startup_notices
            .push(format!("siralos: personal prompt not applied: {reason}"));
    }
    let mut tools: Vec<Box<dyn siralos_core::tool::Tool>> =
        if let Some(scope) = &scope {
            #[cfg(windows)]
            {
                let toolset = siralos_adapters::tool::ScopedToolset::new(
                    &workspace_root,
                    scope.policy.clone(),
                )?;
                outside_host = Some(toolset.outside_host());
                let mut tools = toolset.into_tools();
                // One prebuilt outline component may be requested through the
                // existing Module manifest flow. The trusted user config's
                // exact (id, ABI, digest) approval authorizes it; any other
                // module is not applied in a scoped session.
                match approved_outline_tool(
                    &workspace_root,
                    scope,
                    composed.config.module_approval.as_ref(),
                ) {
                    Ok(Some((tool, record))) => {
                        tools.push(tool);
                        scoped_module = Some(record);
                    }
                    Ok(None) => {}
                    Err(notice) => startup_notices.push(notice),
                }
                tools
            }
            #[cfg(not(windows))]
            {
                let _ = scope;
                return Err(InteractiveError::Permissions(
                    "scoped read sessions are available only on Windows"
                        .to_owned(),
                ));
            }
        } else {
            vec![
                Box::new(WorkspaceListTool::new(&workspace_root)?),
                Box::new(WorkspaceSearchTool::new(&workspace_root)?),
                // ONE model-facing read tool. `WorkspaceReadTool` keeps the
                // frozen `workspace.read` definition for pinned replay
                // subjects, but the live registry registers only `read`,
                // which tells the truth: exact text.
                Box::new(ReadTool::new(&workspace_root)?),
            ]
        };
    if !scoped {
        // ADR 0038: the default mutation tools join the registry with the
        // checkpoint store bound to this workspace. A store that cannot be
        // opened degrades truthfully to the read-only surface: the notice
        // joins the bundle for the owning frontend to render through the
        // terminal sanitizer (never a silent partial registration, never a
        // direct stderr write from composition).
        match WriteTool::default_store(&workspace_root) {
            Ok(store) => {
                tools.push(Box::new(WriteTool::new(
                    &workspace_root,
                    store.clone(),
                )?));
                tools.push(Box::new(EditTool::new(&workspace_root, store)?));
            }
            Err(_error) => {
                startup_notices.push(
                    "siralos: checkpoint store unavailable: mutation tools disabled (details hidden)"
                        .to_owned(),
                );
            }
        }
        // ADR 0038 Phase C / ADR 0043 slice b: the `bash` default tool
        // joins the registry unconditionally (it needs no store). On
        // Windows the permission-only backend runs the prepared,
        // approved command with the launching account's access and
        // claims no isolation. Elsewhere the pinned enforcing backend
        // runs where its live canary passes right now; otherwise the
        // honest host refusal applies, because no unproven
        // configuration is silently downgraded. The corpus keeps
        // pinning the host refusal through `BashTool::new`, so this
        // selection never perturbs byte-parity.
        #[cfg(windows)]
        let bash_backend: Box<
            dyn siralos_core::runtime::sandbox::SandboxBackend,
        > = Box::new(
            siralos_adapters::process::permission_backend::PermissionOnlyBackend::new(),
        );
        #[cfg(not(windows))]
        let bash_backend: Box<
            dyn siralos_core::runtime::sandbox::SandboxBackend,
        > = {
            use siralos_core::runtime::sandbox::{
                SandboxAvailability, SandboxBackend,
            };
            let enforcing = siralos_adapters::process::enforcing_backend::SrtEnforcingBackend::new();
            match enforcing.probe() {
                SandboxAvailability::Available(_) => Box::new(enforcing),
                SandboxAvailability::PermissionOnly(_)
                | SandboxAvailability::Unavailable(_) => Box::new(
                    siralos_adapters::process::sandbox_backend::HostSandboxBackend,
                ),
            }
        };
        tools.push(Box::new(BashTool::with_backend(
            &workspace_root,
            bash_backend,
        )?));
    }
    // R7.4 profiles select the built-in fail-closed posture; they never
    // grant a Tool. Read-only workspace inspection is allowed and its
    // decision is still checked per call; workspace mutation defaults
    // to ask (per-action approval through the host ledger, ADR 0038)
    // and profiles can only narrow it toward deny.
    // Stage 5.2 (decision 48): the workspace profile narrows these Host
    // rules - composition can never produce a rule broader than the
    // Host's own, and a refused or invalid profile is simply not applied
    // with a truthful diagnostic (C3). `/reload` recomposes through the
    // same [`declare_and_compose_profile`] below — one composition path.
    let host_rules = composed_host_rules(scoped);
    let profile_snapshot = load_workspace_profile_snapshot(&workspace_root);
    let loaded_profile = approve_workspace_profile(
        &profile_snapshot,
        composed.config.profile_approval.as_deref(),
    );
    let effective = declare_and_compose_profile(&loaded_profile, &host_rules);
    if let Some(diagnostic) = &effective.diagnostic {
        // Host-side startup diagnostic (never model output): the declared
        // profile was not applied; the session proceeds on pure Host
        // policy.
        eprintln!(
            "siralos: profile not applied: {}",
            safe_profile_diagnostic(diagnostic)
        );
    }
    // Stage 8 B2: additive [profile] record-replay / replay wiring
    let replay_store_path =
        workspace_root.join(".siralos").join("replay-store.json");
    let (want_record_replay, want_replay) = if scoped {
        // A scoped session must never fall through to a live provider because
        // the approved profile asked for replay. Refuse before any credential
        // is resolved, any provider is constructed, or readiness is
        // announced. `record-replay` alone remains disabled as before.
        if let Some(reason) =
            scoped_profile_refusal(&loaded_profile, &effective)
        {
            return Err(InteractiveError::Permissions(reason));
        }
        (false, false)
    } else {
        match &loaded_profile {
            WorkspaceProfileLoad::Record(record)
                if effective.applied_profile.is_some() =>
            {
                (record.record_replay, record.replay)
            }
            _ => (false, false),
        }
    };
    let (provider_name_owned, model_opt, credential_opt, endpoint_opt) =
        match &loaded_profile {
            WorkspaceProfileLoad::Record(record)
                if effective.applied_profile.is_some() =>
            {
                let cred = match record.credential.as_deref() {
                    Some(c) => Some(
                        HostCredential::from_credential_str(c).map_err(|e| {
                            InteractiveError::Provider(format!(
                                "declared credential could not be resolved: {e}"
                            ))
                        })?,
                    ),
                    None => None,
                };
                (
                    record
                        .provider
                        .as_deref()
                        .unwrap_or("deterministic-fake")
                        .to_owned(),
                    record.model.clone(),
                    cred,
                    record.endpoint.clone(),
                )
            }
            _ => ("deterministic-fake".to_owned(), None, None, None),
        };
    // One effective snapshot owns one resolution. The provider constructor
    // and status projection below reuse this value rather than resolving an
    // env reference a second time.
    let resolved_profile_credential = credential_opt.clone();
    let applied_protocol: siralos_core::composition::Protocol =
        effective_profile_protocol(
            (provider_name_owned == "anthropic").then_some("anthropic"),
            match &loaded_profile {
                WorkspaceProfileLoad::Record(record)
                    if effective.applied_profile.is_some() =>
                {
                    record.protocol
                }
                _ => siralos_core::composition::Protocol::default(),
            },
        );
    // I5/U7 + H6: applied provider/model/credential/endpoint for status + display + picker + /models (I6).
    // S5: model display name prefers over raw model id for header/status.
    let (
        applied_provider,
        applied_model,
        applied_model_display_name,
        applied_endpoint,
        credential_present,
        applied_credential,
        applied_credential_raw,
    ) = match &loaded_profile {
        WorkspaceProfileLoad::Record(record)
            if effective.applied_profile.is_some() =>
        {
            let resolved_credential = resolved_profile_credential.clone();
            let cred_present = resolved_credential.is_some();
            let cred = resolved_credential;
            (
                record.provider.clone(),
                record.model.clone(),
                record.model_display_name.clone(),
                record.endpoint.clone(),
                cred_present,
                cred,
                record.credential.clone(),
            )
        }
        _ => (None, None, None, None, false, None, None),
    };
    let mut live_host_provider: Option<HostProvider> = None;
    let mut replay_provider_holder: Option<RecordedReplayProvider> = None;
    let mut record_recorder: Option<Rc<RetainingReplayRecorder>> = None;
    if want_replay {
        let pid = provider_name_owned.clone();
        let model =
            model_opt.clone().unwrap_or_else(|| "generic-model".to_owned());
        match load_replay_store(&replay_store_path) {
            Ok(store) => {
                let digest = siralos_core::determinism::replay_store::compute_replay_store_digest(&store.recordings);
                eprintln!(
                    "siralos: replay store loaded: digest {digest} count {}",
                    store.recordings.len()
                );
                let store_recordings = store.recordings;
                let had_store_recordings = !store_recordings.is_empty();
                let (route_recordings, legacy_recordings): (Vec<_>, Vec<_>) =
                    store_recordings
                        .into_iter()
                        .filter(|recording| {
                            recording.identity.provider_id == pid
                        })
                        .partition(|recording| {
                            recording.request_sha256.is_some()
                        });
                if route_recordings.is_empty()
                    && legacy_recordings.is_empty()
                    && had_store_recordings
                {
                    return Err(InteractiveError::Provider(
                        "replay store has no recordings for the active provider"
                            .to_owned(),
                    ));
                }
                replay_provider_holder = Some(
                    if route_recordings.is_empty() {
                        // An all-legacy cache has no route binding to verify; use
                        // the explicit legacy constructor rather than weakening
                        // the strict route-bound contract.
                        RecordedReplayProvider::new(
                            pid,
                            model,
                            legacy_recordings,
                        )
                    } else {
                        // Mixed caches use the route-bound subset. Legacy entries
                        // remain available through the legacy constructor but are
                        // never replayed under an unrelated active route.
                        // The named OpenAI/Anthropic adapters ignore the
                        // profile endpoint and always bind their fixed wire
                        // route. Replay must use that same effective route;
                        // otherwise a valid live recording is rejected merely
                        // because the profile selected a cosmetic endpoint or
                        // protocol. Generic providers, in contrast, use the
                        // configured endpoint and canonical applied protocol.
                        let (replay_endpoint, replay_protocol) =
                            match provider_name_owned.as_str() {
                                "openai" => (
                                    "https://api.openai.com/v1".to_owned(),
                                    "openai-completions".to_owned(),
                                ),
                                "anthropic" => (
                                    "https://api.anthropic.com/v1".to_owned(),
                                    "anthropic-messages".to_owned(),
                                ),
                                "deterministic-fake" => (
                                    "https://deterministic-fake.invalid/v1"
                                        .to_owned(),
                                    applied_protocol.as_str().to_owned(),
                                ),
                                _ => {
                                    let endpoint = endpoint_opt.clone().ok_or_else(
                                        || {
                                            InteractiveError::Provider(
                                                "replay route requires an endpoint"
                                                    .to_owned(),
                                            )
                                        },
                                    )?;
                                    (
                                        endpoint,
                                        applied_protocol.as_str().to_owned(),
                                    )
                                }
                            };
                        RecordedReplayProvider::new_with_route(
                            pid,
                            model,
                            replay_endpoint,
                            replay_protocol,
                            route_recordings,
                        )
                    },
                );
            }
            Err(ReplayStoreLoadError::NotFound) => {
                return Err(InteractiveError::Provider(
                    "replay store requested but not found".to_owned(),
                ));
            }
            Err(err) => {
                let msg = match &err {
                    ReplayStoreLoadError::UntrustedDigest => {
                        "replay store untrusted: digest mismatch".to_owned()
                    }
                    ReplayStoreLoadError::Malformed(r) => {
                        format!("replay store malformed: {r}")
                    }
                    ReplayStoreLoadError::Bounds(e) => {
                        format!("replay store bounds: {e}")
                    }
                    ReplayStoreLoadError::Io(m) => {
                        format!("replay store I/O: {m}")
                    }
                    ReplayStoreLoadError::NotFound => unreachable!(),
                };
                return Err(InteractiveError::Provider(msg));
            }
        }
    } else if want_record_replay {
        let raw = match HostProvider::from_provider_str_with_protocol(
            &provider_name_owned,
            model_opt.clone(),
            credential_opt,
            endpoint_opt.clone(),
            applied_protocol,
        ) {
            Ok(p) => p,
            Err(err) => {
                return Err(InteractiveError::Provider(format!(
                    "provider composition refused: {err}"
                )));
            }
        };
        let recorder = Rc::new(RetainingReplayRecorder::new());
        let clock: Rc<dyn siralos_core::determinism::Clock> =
            Rc::new(siralos_core::determinism::SystemClock);
        let with = raw.with_replay_support(clock, recorder.clone());
        record_recorder = Some(recorder);
        live_host_provider = Some(with);
    } else {
        let raw = match HostProvider::from_provider_str_with_protocol(
            &provider_name_owned,
            model_opt,
            credential_opt,
            endpoint_opt,
            applied_protocol,
        ) {
            Ok(p) => p,
            Err(err) => {
                return Err(InteractiveError::Provider(format!(
                    "provider composition refused: {err}"
                )));
            }
        };
        live_host_provider = Some(raw);
    }
    // `[profile] modules` was the old narrowing filter over the
    // command-driven module lifecycle. Declarations now live under
    // `[modules.<id>]`; the field is accepted for compatibility but has no
    // effect. Say so once rather than silently changing its meaning.
    if effective.applied_profile.is_some()
        && matches!(
            &loaded_profile,
            WorkspaceProfileLoad::Record(record) if record.modules.is_some()
        )
    {
        startup_notices.push(
            "siralos: [profile] modules is ignored; declare modules under [modules.<id>]"
                .to_owned(),
        );
    }
    // Stage 5.8 (decision 54): the applied profile's context control
    // narrows what the session claims about content. Only an
    // actually-applied profile contributes a control; invalid or refused
    // profiles contribute none (5.2 semantics), and without one the
    // session is transparent (Live).
    let context_control: Option<ContextPolicy> = if scoped {
        None
    } else if effective.applied_profile.is_some() {
        match &loaded_profile {
            WorkspaceProfileLoad::Record(record) => record.context.clone(),
            _ => None,
        }
    } else {
        None
    };
    // Activation B3b (decision 99, retired in the live CLI): the approved
    // profile's `[profile.context_system]` opt-in now only reveals the
    // detailed context pane. The pane renders the same `LastProjection`
    // inspector view `/context` and the footer use, so composition performs
    // no workspace graph scan, registers no hidden context tools, and runs no
    // per-turn scheduler work. The graph family remains in the developer
    // harness and its pinned subjects.
    let context_system_enabled: bool = if scoped {
        false
    } else if effective.applied_profile.is_some() {
        match &loaded_profile {
            WorkspaceProfileLoad::Record(record) => {
                record.context_system_enabled
            }
            _ => false,
        }
    } else {
        false
    };
    let registry = ToolRegistry::new(tools)?;
    // Declarative module application: `[modules.<id>]` is the desired set.
    // Resolution and verification happen before any lifecycle mutation;
    // a broken declaration is reported and skipped rather than blocking
    // the session. A scoped session applies no modules at all.
    let mut hosts = BTreeMap::new();
    let mut hostless = BTreeMap::new();
    let mut manifests = BTreeMap::new();
    let module_outcome = if scoped {
        None
    } else {
        Some(apply_declared_modules(
            &workspace_root,
            &mut hosts,
            &mut hostless,
            &mut manifests,
        ))
    };
    if let Some(outcome) = &module_outcome {
        startup_notices.extend(outcome.failures.iter().cloned());
        // Stage 5.9 (decision 55): verify the on-disk `siralos.lock` against
        // the recomputed current lock. The lock never gates authority: the
        // session always proceeds on live Host state and reports drift or
        // untrusted content truthfully as a host-side startup diagnostic.
        let lock_decision =
            verify_session_lock(&workspace_root, &effective, &outcome.records);
        if let Some(reason) = &lock_decision.reason {
            eprintln!("siralos: lock not trusted: {reason}");
        }
    }
    // A scoped session applies no generic modules, but an approved prebuilt
    // plugin still contributes its resolved record to the same advisory lock
    // check. Verify with the actual active record set, including the empty
    // set when approval is absent, so `/modules` can report a stale or
    // invalid lock instead of hiding it. The decision is retained for
    // `/modules`, so the display cannot drift with an edited declaration or
    // lock file.
    // ONE derivation: the lock decision and the advisory build state describe
    // the same build set, and the workspace document is read once.
    let (scoped_lock, scoped_build) = if scoped {
        let records: Vec<_> = scoped_module.iter().cloned().collect();
        let (decision, build) = super::scoped_lock_and_build(
            &workspace_root,
            &effective,
            &records,
        );
        (Some(decision), build)
    } else {
        (None, None)
    };
    if let Some(decision) = &scoped_lock {
        if let Some(reason) = &decision.reason {
            eprintln!("siralos: lock not trusted: {reason}");
        }
    }
    // Stage 5.10 (decision 56) is deliberately narrowed for the CLI:
    // an approved ordinary profile advertises only its eligible selected
    // skill names. Bodies are loaded by an explicit `/skill` invocation
    // for one turn, never by ordinary composition. A scoped session
    // omits workspace skills entirely.
    let composed_skills = if scoped {
        ComposedSkills {
            segment: None,
            selected: Vec::new(),
            declared: std::collections::BTreeSet::new(),
            eligible: Vec::new(),
        }
    } else {
        compose_skills_segment(
            &workspace_root,
            &loaded_profile,
            &effective,
            resolved_profile_credential.as_ref(),
        )
    };
    let mut segments = vec![SegmentInput {
        id: "siralos-core-instructions".to_owned(),
        stability: Stability::Stable,
        title: "Siralos instructions".to_owned(),
        content: if scoped {
            SCOPED_SYSTEM_INSTRUCTIONS
        } else {
            SIRALOS_SYSTEM_INSTRUCTIONS
        }
        .to_owned(),
    }];
    if let UserPromptLoad::Loaded(content) = &user_prompt {
        segments.push(SegmentInput {
            id: "siralos-personal-prompt".to_owned(),
            stability: Stability::Stable,
            title: "Personal prompt".to_owned(),
            content: content.clone(),
        });
    }
    if let Some(segment) = composed_skills.segment.clone() {
        segments.push(segment);
    }
    let skills = SessionSkills::new(composed_skills, segments.clone());
    let policy = PermissionPolicy::from_rules(effective.rules.clone());
    let projection_config = ApplicationProjectionConfig {
        capacity: Some(ContextCapacity::default()),
        segments,
        ..ApplicationProjectionConfig::default()
    };
    // Choose the provider for this session based on B2 flags. Both owners are
    // ordinary locals of this frame: the application and the returned bundle
    // borrow them, and `run` runs inside their scope. Nothing is leaked, so a
    // finished session releases its provider (including the retaining replay
    // recorder clone) and its registry with every boxed tool.
    let session_provider = if let Some(provider) = test_provider {
        provider
    } else if let Some(rp) = replay_provider_holder {
        SessionProvider::Replay(rp)
    } else if let Some(hp) = live_host_provider {
        SessionProvider::Host(hp)
    } else {
        unreachable!("session provider must be present");
    };
    // Registries are immutable after construction, so this snapshot is
    // byte-equal to any later `registry.definitions()`.
    let tool_definitions: Vec<
        siralos_core::tool::registry::RegisteredToolInfo,
    > = registry.definitions();
    let mut application = SiralosApplication::new(
        &session_provider,
        &registry,
        policy.clone(),
        None,
        // Owner bug 2026-09-12: the frozen reference default is 8 rounds,
        // which a real multi-step task exhausts (read, search, read again).
        // The Session Budget takes the hard cap the same frozen rules
        // allow; the reference default stays untouched for parity.
        Some(f64::from(siralos_core::tool::budget::MAX_TOOL_ROUNDS)),
    )
    .with_projection(ProjectionService::new(), projection_config);
    if approval_audit {
        match approval_audit_root {
            Some(root) => {
                let audit: Rc<dyn siralos_core::tool::ApprovalAudit> =
                    Rc::new(
                        siralos_adapters::tool::approval_audit::ApprovalAuditLog::at(
                            &root,
                        ),
                    );
                application = application.with_approval_audit(audit);
            }
            None => startup_notices.push(
                "siralos: approval audit unavailable: the trusted user state directory could not be resolved"
                    .to_owned(),
            ),
        }
    }
    if let Some(scope) = &scope {
        startup_notices.push(format!(
            "siralos: read scope active: {} item(s) denied; Edit off for this run",
            scope.denied_items
        ));
    }
    Ok(run(SessionComposition {
        skills,
        workspace_root,
        tool_definitions,
        policy,
        scoped,
        read_scope: scope,
        scoped_module,
        scoped_lock,
        scoped_build,
        #[cfg(windows)]
        outside_host,
        application,
        live_provider: &session_provider,
        hosts,
        hostless,
        manifests,
        effective_policy: effective.clone(),
        context_control,
        context_system_enabled,
        session_metrics: crate::tui::SessionMetrics::default(),
        record_recorder,
        replay_store_path,
        applied_provider,
        applied_model,
        applied_model_display_name,
        applied_endpoint,
        credential_present,
        applied_credential,
        applied_credential_raw,
        profile_approval_path: composed.path.clone(),
        applied_protocol_str: applied_protocol.as_str().to_owned(),
        applied_non_live_digest: non_live_state_digest(&loaded_profile),
        authority_revoked: false,
        startup_notices,
    }))
}
