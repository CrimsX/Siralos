//! Session composition: the shared [`SessionComposition`] both
//! frontends drive, its worker-session implementation, and the
//! context audit the `/context` command reports.

use super::{
    ApplicationProjectionConfig, ApprovalMode, BashTool, ContextCapacity,
    ContextClaimDecision, ContextPolicy, Conversation, EditTool,
    HostCredential, HostProvider, InteractiveError, InteractiveOptions,
    ProjectionService, Rc, ReadTool, SIRALOS_SYSTEM_INSTRUCTIONS,
    SegmentInput, SessionProvider, Stability, ToolLoopEvent, ToolRegistry,
    WorkspaceDocumentLoad, WorkspaceListTool, WorkspaceSearchTool, WriteTool,
    apply_reloaded_config, effective_profile_protocol, evaluate_context_claim,
    load_user_configuration, load_workspace_document,
    load_workspace_document_snapshot, non_live_state_digest,
    redacted_credential_display, reload_config_is_revalidated,
    reload_report_from, render_context_segment, render_tools_segment,
    resolve_workspace_root, safe_alias_for_display, safe_profile_diagnostic,
    safe_report_text,
};

#[cfg(test)]
use super::model::ScriptedProvider;
#[cfg(test)]
use std::path::PathBuf;

use crate::configuration::{
    ProjectGuidanceLoad, Skill, SkillsLoad, UserPromptLoad,
    load_project_guidance, load_skills, load_user_prompt,
};
use siralos_adapters::hooks::WorkspacePreToolUse;
use siralos_adapters::workspace::access::WorkspaceAccess;
use siralos_adapters::workspace::read_baseline::ReadBaselines;
use siralos_core::tool::{PermissionMode, WhitelistEntry};
use siralos_core::workspace::path::WorkspaceRelativePath;

const MAX_REBUILD_TOOL_NAMES_PER_GROUP: usize = 8;

fn bounded_tool_name_list(names: &[String]) -> String {
    let mut shown = names
        .iter()
        .take(MAX_REBUILD_TOOL_NAMES_PER_GROUP)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX_REBUILD_TOOL_NAMES_PER_GROUP {
        shown.push_str(&format!(
            " (+{} more)",
            names.len() - MAX_REBUILD_TOOL_NAMES_PER_GROUP
        ));
    }
    shown
}

/// Compare the provider-visible tool definitions across a rebuild. Only
/// added, removed, and definition-changed names are announced; ordering-only
/// changes are not. Each group is capped independently so the reminder stays
/// bounded even with a large plugin catalog.
pub(super) fn rebuild_tool_change_notice(
    before: &[siralos_core::tool::registry::RegisteredToolInfo],
    after: &[siralos_core::tool::registry::RegisteredToolInfo],
) -> Option<String> {
    use siralos_core::provider::ToolDefinition;
    use std::collections::BTreeMap;

    let before_by_name: BTreeMap<String, ToolDefinition> = before
        .iter()
        .map(|info| (info.definition.name.clone(), info.definition.clone()))
        .collect();
    let after_by_name: BTreeMap<String, ToolDefinition> = after
        .iter()
        .map(|info| (info.definition.name.clone(), info.definition.clone()))
        .collect();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    for (name, definition) in &after_by_name {
        match before_by_name.get(name) {
            None => added.push(name.clone()),
            Some(previous) if previous != definition => {
                changed.push(name.clone());
            }
            Some(_) => {}
        }
    }
    let removed: Vec<String> = before_by_name
        .keys()
        .filter(|name| !after_by_name.contains_key(name.as_str()))
        .cloned()
        .collect();
    if added.is_empty() && removed.is_empty() && changed.is_empty() {
        return None;
    }
    let mut notice = String::from(
        "Host reminder: /rebuild changed the available tool definitions.",
    );
    if !added.is_empty() {
        notice
            .push_str(&format!(" Added: {}.", bounded_tool_name_list(&added)));
    }
    if !removed.is_empty() {
        notice.push_str(&format!(
            " Removed: {}.",
            bounded_tool_name_list(&removed)
        ));
    }
    if !changed.is_empty() {
        notice.push_str(&format!(
            " Changed: {}.",
            bounded_tool_name_list(&changed)
        ));
    }
    notice.push_str(
        " The tool definitions in the next request are authoritative; removed tools are unavailable.",
    );
    Some(notice)
}

/// One composed session: every host-owned handle both frontends need.
///
/// T4 (decision 108) permanent residual: `compose_session` stops where the
/// frontends diverge — the stdio loop owns `reader`/`writer` generics and
/// the TUI loop owns the `TerminalGuard`/`Terminal`/`TuiState`/`TuiSink`
/// terminal state. Nothing else is per-frontend: the provider, registry,
/// application, profile/context wiring, and the
/// replay-store flush inputs are all composed once here.
///
/// Ownership note: `ToolRegistry` is shared and mutable through its interior
/// plugin-tail replacement, and `Conversation::new` borrows it. The bundle
/// carries that borrow (`application: Conversation<'a, _>`), a registry
/// handle, and a registration-ordered definitions snapshot refreshed by
/// `/rebuild`; the `/tools` render uses the shared
/// [`render_tools_segment`] helper both loops call. Both owners are locals of
/// the [`compose_session`] frame, so the borrow is bounded by the
/// composition's own scope rather than leaked to `'static`.
pub(crate) struct SessionComposition<'a> {
    /// Canonical workspace root.
    pub(super) workspace_root: std::path::PathBuf,
    /// Loaded folder skills, sorted by command name.
    pub(super) skills: Vec<Skill>,
    /// Stable built-in, personal, and project guidance segments.
    base_segments: Vec<SegmentInput>,
    /// Whether the current turn carries one temporary skill segment.
    skill_turn_active: bool,
    /// Current session approval behavior (manual by default).
    pub(super) approval_mode: ApprovalMode,
    /// Current filesystem permission mode (default workspace mode).
    pub(super) permission_mode: PermissionMode,
    /// Shared positive workspace read/write whitelist.
    pub(super) workspace_access: WorkspaceAccess,
    /// In-memory read baselines shared by the built-in read/write/edit tools.
    read_baselines: ReadBaselines,
    /// Session-local bounded discovery for path-scoped nested AGENTS.md.
    nested_guidance: Rc<super::nested_guidance::NestedAgentsGuidance>,
    /// Shared worker cancel flag observed by the isolated `/init` draft pass.
    external_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Validated `/init` preview awaiting explicit confirmation.
    pending_agents_init: Option<super::agents_init::AgentsInitPending>,
    /// Monotonic preview id for `/init`.
    next_agents_init_id: u64,
    /// Shared tool registry used by the live conversation and hot reload.
    pub(super) registry: &'a ToolRegistry,
    /// Built-in tool names retained when plugin tools are replaced.
    retained_tool_names: Vec<String>,
    /// Trusted configured hooks combined with plugin hooks.
    configured_hooks: siralos_adapters::config::UserHooks,
    /// Keeps current plugin processes and their services alive.
    plugin_runtime: siralos_adapters::plugin::PluginRuntime,
    /// Live plugin provider handle refreshed by rebuild when selected.
    active_plugin_provider: Option<siralos_adapters::plugin::PluginProvider>,
    /// Registration-ordered tool definitions snapshot, refreshed on reload.
    pub(super) tool_definitions:
        Vec<siralos_core::tool::registry::RegisteredToolInfo>,
    /// Display-ready plugin catalog snapshot for `/plugins`.
    pub(super) plugins_report: String,
    /// Host application over the session provider.
    pub(super) application: Conversation<'a, SessionProvider>,
    /// The live session provider behind the application borrow. A `/model`
    /// switch updates its interior-mutable model cell in place, so the NEXT
    /// provider request uses the new id without re-composing
    /// provider/endpoint/credential.
    pub(super) live_provider: &'a SessionProvider,
    /// The workspace document's context control, if any (S3.2: it applies
    /// whenever the document validates, not only when a profile applied).
    pub(super) context_control: Option<ContextPolicy>,
    /// Host-observed provider facts for the bottom row: token totals and
    /// accumulated provider round time, exactly as the session observed
    /// them. Display-only; never recorded, digested, or replayed.
    pub(super) session_metrics: crate::tui::SessionMetrics,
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
    /// The trusted user-configuration path the route is read from and every
    /// `/reload` re-checks. S3.1: the provider route lives here, not in the
    /// workspace profile.
    pub(super) config_path: std::path::PathBuf,
    /// Protocol string the session's provider was built with (snapshot of
    /// `applied_protocol.as_str()` at composition; `/reload` diffs this).
    pub(super) applied_protocol_str: String,
    /// Digest of non-route workspace-document state (context).
    /// Reload compares this before deciding whether live authority must be
    /// revoked. Plugin folders are loaded at composition and reloaded
    /// by `/rebuild`, not applied by `/reload`; route/replay flags left the
    /// profile in S3.1.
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
    /// Local plugins explicitly enabled for this session; `/rebuild` loads the
    /// same selection and current global catalog into the live session.
    enabled_local_plugins: Vec<String>,
    /// Durable conversation-thread writer when this session participates in
    /// the unscoped TUI/stdio thread slice. `None` for scoped, desktop,
    /// headless, evaluation, harness, and health-probe compositions.
    pub(super) threads: Option<siralos_adapters::threads::ThreadSession>,
    /// Restored conversation lines from the resumed thread, raw at rest and
    /// sanitized by the frontend at display time. Never replayed as events
    /// and never sent to the provider automatically.
    pub(super) restored_transcript: Vec<String>,
    /// Path-free runtime notices awaiting frontend delivery.
    pub(super) pending_thread_notices: Vec<String>,
}

/// C2 (ticket 130): the composition IS the worker's session.
///
/// The adapter is thin on purpose -- `SessionComposition` already owns the
/// application, the live provider behind it, the context session and the
/// recorder, which are exactly the things the worker loop needs. Implementing
/// the trait here (rather than on `Conversation`) is what lets `pane()`
/// read the context metrics and `flush()` reach the recordings.
// C2 step 3b: the drain's source seam, implemented by pure delegation. The
// stdio and TUI loops keep calling \`drain_events\` with the composed session,
// so this changes no behaviour -- it is what makes the source swappable.
impl<'a, P> crate::session_worker::EventSource for Conversation<'a, P>
where
    P: siralos_core::provider::ModelProvider,
{
    fn poll_event(&mut self) -> Option<ToolLoopEvent> {
        Conversation::poll_event(self)
    }

    fn cancel(&mut self) {
        Conversation::cancel(self);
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
        self.external_cancel = Some(std::sync::Arc::clone(&flag));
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

    /// Loaded skill command names in deterministic order.
    pub(super) fn skill_names(&self) -> Vec<String> {
        self.skills.iter().map(|skill| skill.name.clone()).collect()
    }

    /// Restore base guidance after one skill turn has ended.
    fn settle_skill_turn(&mut self) {
        if self.skill_turn_active
            && self
                .application
                .set_projection_segments(self.base_segments.clone())
                .is_ok()
        {
            self.skill_turn_active = false;
        }
    }

    /// Start one turn with one loaded skill's guidance appended last.
    pub(super) fn send_skill_prompt(
        &mut self,
        name: &str,
        task: &str,
    ) -> Result<(), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        if task.trim().is_empty() {
            return Err(format!("usage: /{name} <task>"));
        }
        let Some(skill) = self.skills.iter().find(|skill| skill.name == name)
        else {
            return Err("skill unavailable: not loaded".to_owned());
        };
        let mut segments = self.base_segments.clone();
        segments.push(SegmentInput {
            id: "siralos-skill-guidance".to_owned(),
            stability: Stability::Stable,
            title: format!("Skill: {}", skill.name),
            content: skill.content.clone(),
        });
        self.application
            .set_projection_segments(segments)
            .map_err(|error| error.to_string())?;
        match self.application.send_prompt(task.to_owned()) {
            Ok(()) => {
                self.skill_turn_active = true;
                Ok(())
            }
            Err(error) => {
                let _ = self
                    .application
                    .set_projection_segments(self.base_segments.clone());
                Err(error.to_string())
            }
        }
    }

    /// Report the current permission mode and whitelist without host paths.
    pub(super) fn permission_report(&self) -> String {
        let snapshot = self.workspace_access.snapshot();
        let (read, write) =
            if self.permission_mode == PermissionMode::FullAccess {
                (
                    "ignored in full-access mode".to_owned(),
                    "ignored in full-access mode".to_owned(),
                )
            } else if snapshot.is_unrestricted() {
                ("whole workspace".to_owned(), "whole workspace".to_owned())
            } else {
                (
                    format_whitelist_entries(snapshot.read_entries()),
                    format_whitelist_entries(snapshot.write_entries()),
                )
            };
        format!(
            "Permissions: {}\nRead whitelist: {}\nWrite whitelist: {}\n",
            self.permission_mode.as_str(),
            read,
            write
        )
    }

    /// Change the session permission mode.
    pub(super) fn set_permission_mode(
        &mut self,
        mode: PermissionMode,
    ) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        self.permission_mode = mode;
        self.workspace_access.set_mode(mode);
        Ok(self.permission_report())
    }

    /// Add one positive read or write whitelist entry.
    pub(super) fn allow_whitelist(
        &mut self,
        write: bool,
        requested: &str,
    ) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        let (path, folder) =
            whitelist_target(&self.workspace_root, requested)?;
        if write {
            self.workspace_access.allow_write(path.as_str(), folder)?;
        } else {
            self.workspace_access.allow_read(path.as_str(), folder)?;
        }
        Ok(self.permission_report())
    }

    /// Restore the whole-workspace read/write defaults.
    pub(super) fn reset_whitelist(&mut self) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        self.workspace_access.reset();
        Ok(self.permission_report())
    }

    pub(super) fn rebuild_with<F>(
        &mut self,
        load_plugins: F,
    ) -> Result<String, String>
    where
        F: FnOnce(
            &std::path::Path,
            &std::path::Path,
            &[String],
        ) -> Result<
            siralos_adapters::plugin::LoadedPlugins,
            siralos_adapters::plugin::PluginHostError,
        >,
    {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        if self.application.is_responding() {
            return Err(
                "cannot rebuild while Siralos is responding".to_owned()
            );
        }
        // Load and validate the workspace, skills, and plugins before changing
        // any live state. One malformed input fails the whole rebuild; the
        // previous state stays.
        let document = load_workspace_document(&self.workspace_root);
        let context_control = match &document {
            WorkspaceDocumentLoad::Loaded(document) => {
                document.context.clone()
            }
            WorkspaceDocumentLoad::Absent => None,
            WorkspaceDocumentLoad::Invalid { diagnostic } => {
                return Err(format!(
                    "workspace document refused: {}",
                    safe_profile_diagnostic(diagnostic)
                ));
            }
        };
        let non_live_digest = non_live_state_digest(&document);
        let skills = validated_skills(&self.config_path, &self.workspace_root)
            .map_err(|reason| format!("skills refused: {reason}"))?;
        let global_plugins_root = self
            .config_path
            .parent()
            .map(|parent| parent.join("plugins"))
            .ok_or_else(|| {
                "plugins refused: trusted plugin directory could not be resolved"
                    .to_owned()
            })?;
        let loaded_plugins = load_plugins(
            &global_plugins_root,
            &self.workspace_root.join("plugins"),
            &self.enabled_local_plugins,
        )
        .map_err(|error| format!("plugins refused: {error}"))?;
        let siralos_adapters::plugin::LoadedPlugins {
            tools: plugin_tools,
            report: plugins_report,
            guidance: plugin_guidance,
            context: plugin_context,
            hooks: plugin_hooks,
            providers: plugin_providers,
            runtime: plugin_runtime,
            ..
        } = loaded_plugins;
        let mut base_segments: Vec<SegmentInput> = self
            .base_segments
            .iter()
            .filter(|segment| {
                !segment.id.starts_with("siralos-project-plugin/")
                    && !segment.id.starts_with("siralos-context-plugin/")
            })
            .cloned()
            .collect();
        base_segments.extend(plugin_guidance_segments(plugin_guidance));
        base_segments.extend(plugin_context_segments(plugin_context));
        let new_hooks: Rc<dyn siralos_core::tool::PreToolUseHooks> = Rc::new(
            WorkspacePreToolUse::new(
                self.workspace_access.clone(),
                &self.configured_hooks,
                &self.workspace_root,
            )
            .with_plugins(plugin_hooks),
        );
        let selected_model = self
            .active_plugin_provider
            .as_ref()
            .and_then(|provider| provider.selected_model());
        let provider_replacement = if let Some(provider) =
            &self.active_plugin_provider
        {
            let provider_id = provider.provider_id();
            let replacement = plugin_providers
                .iter()
                .find(|candidate| candidate.provider_id() == provider_id)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "plugins refused: plugin provider '{provider_id}' is no longer available"
                    )
                })?;
            if let Some(model) = selected_model.as_deref()
                && !replacement.models().iter().any(|known| known == model)
            {
                return Err(format!(
                    "plugins refused: plugin provider '{provider_id}' does not advertise the selected model"
                ));
            }
            Some(replacement)
        } else {
            None
        };
        self.registry
            .replace_retaining(&self.retained_tool_names, plugin_tools)
            .map_err(|error| format!("plugins refused: {error}"))?;
        self.application
            .set_pre_tool_use_hooks(new_hooks)
            .expect("conversation is idle during rebuild");
        self.application
            .set_projection_segments(base_segments.clone())
            .expect("conversation is idle during rebuild");
        if let (Some(provider), Some(replacement)) =
            (&self.active_plugin_provider, provider_replacement)
        {
            if !provider.refresh_from(&replacement, selected_model.as_deref())
            {
                return Err(
                    "plugins refused: plugin provider could not be refreshed"
                        .to_owned(),
                );
            }
        }
        self.plugin_runtime = plugin_runtime;
        self.base_segments = base_segments;
        self.skill_turn_active = false;
        self.context_control = context_control;
        self.applied_non_live_digest = non_live_digest;
        self.skills = skills;
        let new_tool_definitions = self.registry.definitions();
        if let Some(notice) = rebuild_tool_change_notice(
            &self.tool_definitions,
            &new_tool_definitions,
        ) {
            // The notice is advisory. A history already at its budget must
            // not make an otherwise successful rebuild fail.
            let _ = self.application.push_host_reminder(notice);
        }
        self.tool_definitions = new_tool_definitions;
        self.plugins_report = plugins_report;
        Ok("Rebuild complete.\n".to_owned())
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
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        // A previous skill turn restores its temporary guidance even if the
        // caller skipped settlement; ordinary prompts never inherit it.
        self.settle_skill_turn();
        self.application
            .send_prompt(prompt.to_owned())
            .map_err(|error| error.to_string())
    }

    fn send_skill_prompt(
        &mut self,
        name: &str,
        task: &str,
    ) -> Result<(), String> {
        SessionComposition::send_skill_prompt(self, name, task)
    }

    fn approval_mode(&self) -> ApprovalMode {
        self.approval_mode
    }

    fn toggle_approval_mode(&mut self) -> Result<ApprovalMode, String> {
        let mode = self.approval_mode.toggled();
        self.application
            .set_approval_mode(mode)
            .map_err(|error| format!("approval mode unchanged: {error}"))?;
        self.approval_mode = mode;
        Ok(mode)
    }

    fn permission_report(&self) -> String {
        SessionComposition::permission_report(self)
    }

    fn set_permission_mode(
        &mut self,
        mode: PermissionMode,
    ) -> Result<String, String> {
        SessionComposition::set_permission_mode(self, mode)
    }

    fn allow_whitelist(
        &mut self,
        write: bool,
        path: &str,
    ) -> Result<String, String> {
        SessionComposition::allow_whitelist(self, write, path)
    }

    fn reset_whitelist(&mut self) -> Result<String, String> {
        SessionComposition::reset_whitelist(self)
    }

    fn turn_settled(&mut self) {
        self.settle_skill_turn();
        let notices = self.flush_thread_snapshot();
        self.pending_thread_notices.extend(notices);
    }

    fn flush_thread_snapshot(&mut self) -> Vec<String> {
        // The same snapshot a settled turn saves, reusable before the
        // session is closed for a self-rebuild restart. It rebinds the
        // snapshot to the live provider route, so a `/reload` followed by
        // a restart still resumes the same conversation.
        let mut notices = Vec::new();
        if let Some(threads) = self.threads.as_mut() {
            let outcome = threads.save_snapshot(
                self.application.history(),
                thread_clock_millis(),
            );
            notices.extend(outcome.notices);
        }
        notices
    }

    fn take_thread_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_thread_notices)
    }

    fn restored_transcript(&self) -> Vec<String> {
        self.restored_transcript.clone()
    }

    fn begin_new_thread(&mut self) -> Result<String, String> {
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        self.settle_skill_turn();
        let mut notices = Vec::new();
        if let Some(threads) = self.threads.as_mut() {
            let outcome = threads.start_new_thread(thread_clock_millis());
            notices.extend(outcome.notices);
            if !outcome.started {
                return Err(if notices.is_empty() {
                    "new conversation was not started".to_owned()
                } else {
                    notices.join("\n")
                });
            }
        }
        self.application
            .clear_conversation()
            .map_err(|error| error.to_string())?;
        self.read_baselines.clear();
        self.nested_guidance.clear();
        let mut message = String::from("Started a new conversation.\n");
        for notice in notices {
            message.push_str(&notice);
            message.push('\n');
        }
        Ok(message)
    }
    fn clear_current_thread(&mut self) -> Result<String, String> {
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        self.settle_skill_turn();
        if let Some(threads) = self.threads.as_mut() {
            threads.clear_current_thread()?;
        }
        self.application
            .clear_conversation()
            .map_err(|error| error.to_string())?;
        self.read_baselines.clear();
        self.nested_guidance.clear();
        Ok("Cleared the current conversation.\n".to_owned())
    }
    fn poll_event(&mut self) -> Option<siralos_core::tool::ToolLoopEvent> {
        self.poll_application_event()
    }

    fn is_responding(&self) -> bool {
        self.application.is_responding()
    }

    fn context_use(&self) -> Option<crate::tui::ContextUse> {
        self.current_context_use()
    }

    fn failures(&self) -> &[siralos_core::tool::FailureRecord] {
        // The application owns the ledger; the worker transports a bounded
        // snapshot so the desktop pane renders the SAME typed records.
        self.application.failures()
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
        // S3.1 retired the `[profile.context_system]` opt-in, so no session
        // carries a pane enable any more; the inspector view stays reachable
        // through `/context` and the footer.
        crate::tui::build_context_pane(
            false,
            self.application.last_projection(),
            control,
        )
    }

    fn context_report(&self) -> String {
        // The SAME renderer the stdio dispatcher writes: the projection claim,
        // the shared workspace-source and history-reduction inspector view,
        // and the workspace document's context control. All inputs live here
        // (decision 168 R4: a report belongs where the control is applied).
        // Every interactive session renders the same inspector bytes.
        render_context_segment(
            &self.application,
            self.context_control.as_ref(),
        )
    }

    fn compact_history(&mut self) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        let outcome = self.application.compact_history();
        // The summary is a provider call: attribute its reported usage and
        // round time once even when the call failed after a completed round.
        self.live_provider.harvest_round(&mut self.session_metrics);
        if outcome.is_ok() {
            // The summary projection replaced earlier reminders; let later
            // successful reads inject their scoped guidance again.
            self.nested_guidance.clear();
        }
        outcome
            .map(|report| format!("{}\n", report.message()))
            .map_err(|error| error.message())
    }

    fn draft_agents_file(&mut self) -> Result<(u64, String, bool), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        // A newer preview always replaces an older one.
        self.pending_agents_init = None;
        // Refuse a symlink, special file, or over-large target before
        // spending a provider request on a draft that could not be written.
        super::agents_init::observe_target(&self.workspace_root)?;
        let cancelled = self.external_cancel.clone().unwrap_or_else(|| {
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))
        });
        let content = super::agents_init::draft_content(
            self.live_provider,
            &mut self.session_metrics,
            &self.workspace_root,
            cancelled,
        )?;
        // Observe again AFTER the draft: the preview the user reviews binds
        // this state, which confirmation must still find.
        let target_sha256 =
            super::agents_init::observe_target(&self.workspace_root)?;
        let preview_id = self.next_agents_init_id.wrapping_add(1).max(1);
        self.next_agents_init_id = preview_id;
        let replaces_existing = target_sha256.is_some();
        self.pending_agents_init =
            Some(super::agents_init::AgentsInitPending {
                preview_id,
                content: content.clone(),
                target_sha256,
            });
        Ok((preview_id, content, replaces_existing))
    }

    fn confirm_agents_file(
        &mut self,
        preview_id: u64,
    ) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
                    .to_owned(),
            );
        }
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        let Some(pending) = self.pending_agents_init.take() else {
            return Err("There is no AGENTS.md draft awaiting confirmation."
                .to_owned());
        };
        if pending.preview_id != preview_id {
            self.pending_agents_init = Some(pending);
            return Err(
                "That AGENTS.md draft is no longer awaiting confirmation; nothing was written."
                    .to_owned(),
            );
        }
        super::agents_init::write_confirmed(&self.workspace_root, &pending)
    }

    fn discard_agents_file(&mut self, preview_id: u64) {
        if self
            .pending_agents_init
            .as_ref()
            .is_some_and(|pending| pending.preview_id == preview_id)
        {
            self.pending_agents_init = None;
        }
    }

    fn sessions_report(&self) -> String {
        let Some(threads) = self.threads.as_ref() else {
            return "Saved conversations are unavailable in this session.\n"
                .to_owned();
        };
        let listing = match threads.list_threads() {
            Ok(listing) => listing,
            Err(error) => {
                return format!(
                    "Saved conversations could not be listed: {error}\n"
                );
            }
        };
        let current = threads.thread_id();
        let mut out = String::from("Saved conversations (newest first):\n");
        if listing.summaries.is_empty() {
            out.push_str("  (none saved)\n");
        }
        for item in &listing.summaries {
            let active = if item.id == current { "  [active]" } else { "" };
            out.push_str(&format!(
                "  {}  items {}  updated_at_ms {}{active}\n",
                item.id, item.item_count, item.updated_at_ms
            ));
        }
        if listing.skipped > 0 {
            out.push_str(&format!(
                "  {} entries skipped as unreadable or unrelated\n",
                listing.skipped
            ));
        }
        if listing.truncated {
            out.push_str("  (listing truncated at the inspection bound)\n");
        }
        out
    }

    fn resume_conversation(&mut self, id: &str) -> Result<String, String> {
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        self.settle_skill_turn();
        let history = {
            let Some(threads) = self.threads.as_mut() else {
                return Err(
                    "saved conversations are unavailable in this session"
                        .to_owned(),
                );
            };
            threads.resume_thread(id)?
        };
        self.application.seed_history(history.clone()).map_err(|error| {
            format!("the saved conversation was not resumed: {error}")
        })?;
        self.read_baselines.clear();
        self.nested_guidance.clear();
        let lines = render_thread_transcript(&history);
        self.restored_transcript = lines.clone();
        let mut report = format!("Resumed conversation {id}.\n");
        for line in lines {
            report.push_str(&line);
            report.push('\n');
        }
        Ok(report)
    }

    fn rewind_conversation(&mut self, turns: usize) -> Result<String, String> {
        if self.application.is_responding() {
            return Err(
                "Siralos is already responding to a prompt.".to_owned()
            );
        }
        self.settle_skill_turn();
        let report = self
            .application
            .rewind_turns(turns)
            .map_err(|error| error.message())?;
        self.read_baselines.clear();
        self.nested_guidance.clear();
        let mut notices = Vec::new();
        if let Some(threads) = self.threads.as_mut() {
            let outcome = threads.save_snapshot(
                self.application.history(),
                thread_clock_millis(),
            );
            notices.extend(outcome.notices);
        }
        let lines = render_thread_transcript(self.application.history());
        self.restored_transcript = lines.clone();
        let mut out = format!(
            "Rewound {} conversation turn(s); {} items removed. Files and undo entries are unchanged.\n",
            report.removed_turns, report.removed_items
        );
        for notice in notices {
            out.push_str(&notice);
            out.push('\n');
        }
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        Ok(out)
    }

    fn tools_report(&self) -> String {
        // Registration-ordered active definitions live here; the registry is
        // borrowed by the application and is not `Clone`.
        render_tools_segment(&self.tool_definitions)
    }

    fn plugins_report(&self) -> String {
        self.plugins_report.clone()
    }

    fn set_model(&mut self, model: &str) -> Result<(), String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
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
                "session authority was revoked by reload; restart required"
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
        self.rebuild_with(|global, local, enabled| {
            siralos_adapters::plugin::load_plugins(global, local, enabled)
        })
    }

    fn status(&self) -> crate::session_worker::SessionStatus {
        if self.authority_revoked {
            return crate::session_worker::SessionStatus {
                status: "authority revoked; restart required".to_owned(),
                provider: None,
                model: None,
                endpoint: None,
                protocol: "revoked".to_owned(),
                credential_display: None,
                credential_resolved: false,
                live_model_switchable: false,
                metrics: crate::tui::SessionMetrics::default(),
                startup_notices: Vec::new(),
                skills: Vec::new(),
                approval_mode: self.approval_mode,
            };
        }
        // The same recipe the TUI entry used before the session moved here: a
        // declared model display name wins over the raw id, and the context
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
        let protocol = self.live_provider.protocol_label().to_owned();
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
            skills: self.skill_names(),
            approval_mode: self.approval_mode,
        }
    }

    fn reload(&mut self) -> Result<String, String> {
        if self.authority_revoked {
            return Err(
                "session authority was revoked by reload; restart required"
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
            &self.config_path,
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
        // S3.1: the route is trusted user configuration, so the only authority
        // this reload revalidates is that file. The workspace profile no
        // longer carries a route or an approval digest.
        let reload_authorized =
            reload_config_is_revalidated(&self.config_path, &fresh_config);
        let fresh_snapshot =
            load_workspace_document_snapshot(&self.workspace_root);
        let fresh_document = fresh_snapshot.load();
        let fresh_non_live = non_live_state_digest(fresh_document);
        let (mut report, recomposed) = reload_report_from(
            &fresh_config.config,
            fresh_document,
            self.applied_provider.as_deref(),
            live_model.as_deref().or(self.applied_model.as_deref()),
            self.applied_credential_raw.as_deref(),
            self.applied_endpoint.as_deref(),
            self.applied_protocol_str.as_str(),
        );
        // Recompose/report work above is pure, but the trusted configuration
        // can drift while it runs. Revalidate it again at the last gate before
        // any live-cell mutation.
        let reload_authorized = reload_authorized
            && reload_config_is_revalidated(&self.config_path, &fresh_config);
        if !reload_authorized {
            report.push_str(
                "reload not applied: configuration authority could not be revalidated\n",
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
        let revoke_authority = !reload_authorized
            || !route_applied
            || provider_would_change
            || non_live_changed;
        if non_live_changed {
            report.push_str(
                "restart required: non-live workspace state changed\n",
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
                "reload invalidated live authority; further turns are refused until restart\n",
            );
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

    /// Revoke every live route holder after authority was invalidated (a
    /// committed provider removal or a reload that could not converge). One
    /// definition: neither frontend hand-maintains the clearing list.
    pub(super) fn invalidate_live_authority(&mut self) {
        self.authority_revoked = true;
        self.credential_present = false;
        self.applied_credential = None;
        self.applied_credential_raw = None;
        self.applied_endpoint = None;
        self.applied_model = None;
        self.applied_model_display_name = None;
        self.applied_provider = None;
        let _ = self.live_provider.set_live_credential(None);
        let _ = self.live_provider.set_live_endpoint(None);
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
}

/// Compose one session — the SINGLE definition both loops call (T4).
///
/// This is the verbatim T1 composition block both loops duplicated:
/// configuration gate, workspace root, workspace tools, host rules, provider
/// choice, workspace/context composition, registry, projection config,
/// and application. The ONLY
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
    audit_root: Option<std::path::PathBuf>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_inner(
        options,
        CompositionControls {
            test_provider: None,
            approval_audit: true,
            approval_audit_root: audit_root,
            threads_enabled: false,
        },
        run,
    )
}

/// Compose one session with explicit conversation-thread participation.
///
/// `threads_enabled` is set only by the ordinary TUI paths (and their test
/// seams).
pub(crate) fn compose_session_with_threads<R>(
    options: InteractiveOptions<'_>,
    audit_root: Option<std::path::PathBuf>,
    threads_enabled: bool,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    compose_session_inner(
        options,
        CompositionControls {
            test_provider: None,
            approval_audit: true,
            approval_audit_root: audit_root,
            threads_enabled,
        },
        run,
    )
}

/// Resolve the trusted user state directory for the approval audit.
///
/// The binary entry resolves this ONCE per process and hands the value to
/// the session entry it dispatches to; composition never resolves it. Every
/// boundary entry takes the resolved value as a parameter, so a test can
/// inject a temporary root and observe the record land there. Resolution
/// failure is `None` and leaves the session without an audit sink.
pub fn trusted_approval_audit_root() -> Option<std::path::PathBuf> {
    siralos_adapters::paths::state_dir().ok()
}

/// A process-wide empty trusted configuration for test compositions.
///
/// Production resolves the real user path; a test that omits an override must
/// not read the developer's `~/.siralos/config.json`, so the test-only entry
/// points substitute this one (an absent route, exactly like an absent file).
#[cfg(test)]
fn test_empty_config_path() -> PathBuf {
    use std::sync::OnceLock;
    static ONCE: OnceLock<PathBuf> = OnceLock::new();
    ONCE.get_or_init(|| {
        let directory = std::env::temp_dir()
            .join(format!("siralos-test-empty-config-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&directory);
        let path = directory.join("config.json");
        let _ = std::fs::write(&path, b"{}");
        path
    })
    .clone()
}

/// Compose one session with no approval-audit sink.
///
/// Test-only: the production entry points always pass the root they
/// resolved, so suppressing the sink is a seam only tests may take.
#[cfg(test)]
pub(crate) fn compose_session_without_audit<R>(
    options: InteractiveOptions<'_>,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    let empty = options.config_path.is_none().then(test_empty_config_path);
    let options = InteractiveOptions {
        config_path: options.config_path.or(empty.as_deref()),
        ..options
    };
    compose_session_inner(
        options,
        CompositionControls {
            test_provider: None,
            approval_audit: false,
            approval_audit_root: None,
            threads_enabled: false,
        },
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
    let empty = options.config_path.is_none().then(test_empty_config_path);
    let options = InteractiveOptions {
        config_path: options.config_path.or(empty.as_deref()),
        ..options
    };
    compose_session_inner(
        options,
        CompositionControls {
            test_provider: Some(SessionProvider::Test(provider)),
            approval_audit: false,
            approval_audit_root: None,
            threads_enabled: false,
        },
        run,
    )
}

/// Test-only composition with a scripted provider and an explicit trusted
/// state root, with ordinary unscoped conversation threads enabled.
#[cfg(test)]
pub(crate) fn compose_session_with_provider_and_state_for_test<R>(
    options: InteractiveOptions<'_>,
    provider: ScriptedProvider,
    state_root: std::path::PathBuf,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    let empty = options.config_path.is_none().then(test_empty_config_path);
    let options = InteractiveOptions {
        config_path: options.config_path.or(empty.as_deref()),
        ..options
    };
    compose_session_inner(
        options,
        CompositionControls {
            test_provider: Some(SessionProvider::Test(provider)),
            approval_audit: false,
            approval_audit_root: Some(state_root),
            threads_enabled: true,
        },
        run,
    )
}

struct CompositionControls {
    test_provider: Option<SessionProvider>,
    approval_audit: bool,
    approval_audit_root: Option<std::path::PathBuf>,
    threads_enabled: bool,
}

fn compose_session_inner<R>(
    options: InteractiveOptions<'_>,
    controls: CompositionControls,
    run: impl for<'s> FnOnce(SessionComposition<'s>) -> R,
) -> Result<R, InteractiveError> {
    let CompositionControls {
        test_provider,
        approval_audit,
        approval_audit_root,
        threads_enabled,
    } = controls;
    // --- The verbatim T1 composition both loops duplicated (one copy now).
    let composed = load_user_configuration(options.config_path)?;
    let workspace_root = match options.workspace_root {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()
            .map_err(InteractiveError::CurrentDirectory)?,
    };
    let workspace_root = resolve_workspace_root(&workspace_root)?;
    let workspace_access = WorkspaceAccess::new();
    workspace_access.set_mode(options.permission_mode);
    for requested in options.read_whitelist {
        let (path, folder) = whitelist_target(&workspace_root, requested)
            .map_err(InteractiveError::Permission)?;
        workspace_access
            .allow_read(path.as_str(), folder)
            .map_err(InteractiveError::Permission)?;
    }
    for requested in options.write_whitelist {
        let (path, folder) = whitelist_target(&workspace_root, requested)
            .map_err(InteractiveError::Permission)?;
        workspace_access
            .allow_write(path.as_str(), folder)
            .map_err(InteractiveError::Permission)?;
    }
    let skills = validated_skills(&composed.path, &workspace_root)
        .map_err(InteractiveError::Skills)?;
    let mut startup_notices = Vec::new();
    let user_prompt = load_user_prompt(&composed.path);
    if let UserPromptLoad::Invalid(reason) = &user_prompt {
        startup_notices
            .push(format!("siralos: personal prompt not applied: {reason}"));
    }
    let project_guidance = load_project_guidance(&workspace_root);
    if let ProjectGuidanceLoad::Invalid(reason) = &project_guidance {
        startup_notices
            .push(format!("siralos: AGENTS.md not applied: {reason}"));
    }
    let read_baselines = ReadBaselines::new();
    let mut tools: Vec<Box<dyn siralos_core::tool::Tool>> = vec![
        Box::new(
            WorkspaceListTool::new(&workspace_root)?
                .with_access(workspace_access.clone()),
        ),
        Box::new(
            WorkspaceSearchTool::new(&workspace_root)?
                .with_access(workspace_access.clone()),
        ),
        // ONE model-facing read tool; `workspace.read` is no longer registered.
        Box::new(
            ReadTool::new(&workspace_root)?
                .with_access(workspace_access.clone())
                .with_read_baselines(read_baselines.clone()),
        ),
    ];
    // The default mutation tools join the registry with the undo store
    // bound to this workspace. A store that cannot be
    // opened degrades truthfully to the read-only surface: the notice
    // joins the bundle for the owning frontend to render through the
    // terminal sanitizer.
    match WriteTool::default_store(&workspace_root) {
        Ok(store) => {
            tools.push(Box::new(
                WriteTool::new(&workspace_root, store.clone())?
                    .with_access(workspace_access.clone())
                    .with_read_baselines(read_baselines.clone()),
            ));
            tools.push(Box::new(
                EditTool::new(&workspace_root, store)?
                    .with_access(workspace_access.clone())
                    .with_read_baselines(read_baselines.clone()),
            ));
        }
        Err(_error) => {
            startup_notices.push(
                "siralos: undo store unavailable: mutation tools disabled (details hidden)"
                    .to_owned(),
            );
        }
    }
    // Bash runs through the one permission-only command runner and is
    // available beside the workspace tools on every platform.
    tools.push(Box::new(BashTool::new(&workspace_root)?));
    // S3.1: the route is the trusted user configuration's business, so a
    // workspace can no longer declare one.
    // S3.2: the context control is a document-level key, read from this same
    // observation.
    // S3.3: the workspace document carries no authority at all. A document
    // that is refused (a retired `[profile]` table, an unknown top-level
    // key) contributes nothing and is reported truthfully below.
    let loaded_document = load_workspace_document(&workspace_root);
    if let WorkspaceDocumentLoad::Invalid { diagnostic } = &loaded_document {
        // All-or-nothing startup: an invalid workspace declaration applies
        // nothing and fails before any session is composed.
        return Err(InteractiveError::WorkspaceDocument(
            safe_profile_diagnostic(diagnostic),
        ));
    }
    let global_plugins_root = composed
        .path
        .parent()
        .map(|parent| parent.join("plugins"))
        .ok_or_else(|| {
            InteractiveError::Plugins(
                "trusted plugin directory could not be resolved".to_owned(),
            )
        })?;
    let loaded_plugins = siralos_adapters::plugin::load_plugins(
        &global_plugins_root,
        &workspace_root.join("plugins"),
        options.enabled_local_plugins,
    )
    .map_err(|error| InteractiveError::Plugins(error.to_string()))?;
    let route = &composed.config.provider;
    let configured_hooks = composed.config.hooks.clone();
    let (provider_name_owned, model_opt, credential_opt, endpoint_opt) = {
        let cred = match route.credential.as_deref() {
            Some(c) => {
                Some(HostCredential::from_credential_str(c).map_err(|e| {
                    InteractiveError::Provider(format!(
                        "declared credential could not be resolved: {e}"
                    ))
                })?)
            }
            None => None,
        };
        (
            route
                .provider
                .as_deref()
                .unwrap_or("deterministic-fake")
                .to_owned(),
            route.model.clone(),
            cred,
            route.endpoint.clone(),
        )
    };
    // One effective snapshot owns one resolution. The provider constructor
    // and status projection below reuse this value rather than resolving an
    // env reference a second time.
    let resolved_profile_credential = credential_opt.clone();
    let applied_protocol: siralos_core::composition::Protocol =
        effective_profile_protocol(route.provider.as_deref(), route.protocol);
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
    ) = {
        let cred_present = resolved_profile_credential.is_some();
        (
            route.provider.clone(),
            route.model.clone(),
            route.model_display_name.clone(),
            route.endpoint.clone(),
            cred_present,
            resolved_profile_credential.clone(),
            route.credential.clone(),
        )
    };
    let plugin_route = route.provider.as_deref().and_then(|provider_id| {
        loaded_plugins
            .providers
            .iter()
            .find(|provider| provider.provider_id() == provider_id)
            .cloned()
    });
    let (live_host_provider, active_plugin_provider) = if let Some(provider) =
        plugin_route
    {
        if route.credential.is_some() || route.endpoint.is_some() {
            return Err(InteractiveError::Provider(
                    "plugin provider routes do not accept credential or endpoint settings"
                        .to_owned(),
                ));
        }
        if let Some(model) = route.model.as_deref()
            && !provider.set_model(model)
        {
            return Err(InteractiveError::Provider(
                "plugin provider does not advertise the selected model"
                    .to_owned(),
            ));
        }
        let active = provider.clone();
        (HostProvider::plugin(provider), Some(active))
    } else {
        match HostProvider::from_provider_str_with_protocol(
            &provider_name_owned,
            model_opt,
            credential_opt,
            endpoint_opt,
            applied_protocol,
        ) {
            Ok(p) => (p, None),
            Err(err) => {
                return Err(InteractiveError::Provider(format!(
                    "provider composition refused: {err}"
                )));
            }
        }
    };
    // Stage 5.8 (decision 54), S3.2/S3.3 (ADR 0045): the context control is
    // a top-level document key. It applies whenever the document validates;
    // an invalid document contributes none. Without a control the session is
    // transparent (Live).
    let context_control: Option<ContextPolicy> = match &loaded_document {
        WorkspaceDocumentLoad::Loaded(document) => document.context.clone(),
        WorkspaceDocumentLoad::Absent
        | WorkspaceDocumentLoad::Invalid { .. } => None,
    };
    let siralos_adapters::plugin::LoadedPlugins {
        tools: plugin_tools,
        report: plugins_report,
        guidance: plugin_guidance,
        context: plugin_context,
        hooks: plugin_hooks,
        runtime: plugin_runtime,
        ..
    } = loaded_plugins;
    let retained_tool_names: Vec<String> =
        tools.iter().map(|tool| tool.definition().name).collect();
    tools.extend(plugin_tools);
    let registry = ToolRegistry::new(tools)?;
    let mut segments = vec![SegmentInput {
        id: "siralos-core-instructions".to_owned(),
        stability: Stability::Stable,
        title: "Siralos instructions".to_owned(),
        content: SIRALOS_SYSTEM_INSTRUCTIONS.to_owned(),
    }];
    if let UserPromptLoad::Loaded(content) = &user_prompt {
        segments.push(SegmentInput {
            id: "siralos-personal-prompt".to_owned(),
            stability: Stability::Stable,
            title: "Personal prompt".to_owned(),
            content: content.clone(),
        });
    }
    if let ProjectGuidanceLoad::Loaded(content) = &project_guidance {
        segments.push(SegmentInput {
            id: "siralos-project-instructions".to_owned(),
            stability: Stability::Stable,
            title: "Project instructions".to_owned(),
            content: content.clone(),
        });
    }
    segments.extend(plugin_guidance_segments(plugin_guidance));
    segments.extend(plugin_context_segments(plugin_context));
    let base_segments = segments.clone();
    let projection_config = ApplicationProjectionConfig {
        capacity: Some(ContextCapacity::default()),
        segments,
        ..ApplicationProjectionConfig::default()
    };
    // Choose the provider for this session. Both owners are ordinary locals of
    // this frame: the application and the returned bundle borrow them, and
    // `run` runs inside their scope. Nothing is leaked, so a finished session
    // releases its provider and its registry with every boxed tool.
    let session_provider = if let Some(provider) = test_provider {
        provider
    } else {
        SessionProvider::Host(live_host_provider)
    };
    // Registries are immutable after construction, so this snapshot is
    // byte-equal to any later `registry.definitions()`.
    let tool_definitions: Vec<
        siralos_core::tool::registry::RegisteredToolInfo,
    > = registry.definitions();
    let nested_guidance = Rc::new(
        super::nested_guidance::NestedAgentsGuidance::new(&workspace_root),
    );
    let call_guidance: siralos_core::tool::guidance::SharedToolCallGuidance =
        nested_guidance.clone();
    let mut application = Conversation::new(
        &session_provider,
        &registry,
        None,
        // Owner bug 2026-09-12: the frozen reference default is 8 rounds,
        // which a real multi-step task exhausts (read, search, read again).
        // The Session Budget takes the hard cap the same frozen rules
        // allow; the reference default stays untouched for parity.
        Some(f64::from(siralos_core::tool::budget::MAX_TOOL_ROUNDS)),
    )
    .with_projection(ProjectionService::new(), projection_config)
    .with_approval_mode(options.approval_mode);
    application = application.with_tool_call_guidance(call_guidance);
    application = application.with_pre_tool_use_hooks(Rc::new(
        WorkspacePreToolUse::new(
            workspace_access.clone(),
            &configured_hooks,
            &workspace_root,
        )
        .with_plugins(plugin_hooks),
    ));
    if approval_audit {
        match approval_audit_root.as_deref() {
            Some(root) => {
                let audit: Rc<dyn siralos_core::tool::ApprovalAudit> =
                    Rc::new(
                        siralos_adapters::tool::approval_audit::ApprovalAuditLog::at(
                            root,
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
    // Durable conversation threads (ADR 0047): ordinary unscoped interactive
    // sessions only. Scoped sessions, desktop, headless, evaluation, harness,
    // and health probes never open the thread store. The active pointer is
    // the only resume source; seeding restores provider-visible history and
    // read-only UI lines, never events, approvals, grants, or undo entries.
    let (thread_session, restored_transcript) = if threads_enabled {
        match approval_audit_root.as_deref() {
            Some(state_root) => {
                let (session, notices) =
                    siralos_adapters::threads::open_and_resume(
                        state_root,
                        &workspace_root,
                    );
                startup_notices.extend(notices);
                let mut restored = Vec::new();
                if let Some(threads) = session.as_ref()
                    && let Some(history) = threads.resumed_history()
                {
                    if application.seed_history(history.to_vec()).is_ok() {
                        restored = render_thread_transcript(history);
                    } else {
                        startup_notices.push(
                            "siralos: the saved conversation thread could not be restored; starting a new conversation"
                                .to_owned(),
                        );
                    }
                }
                (session, restored)
            }
            None => {
                startup_notices.push(
                    "siralos: conversation threads are unavailable (details hidden)"
                        .to_owned(),
                );
                (None, Vec::new())
            }
        }
    } else {
        (None, Vec::new())
    };
    Ok(run(SessionComposition {
        workspace_root,
        skills,
        base_segments,
        skill_turn_active: false,
        approval_mode: options.approval_mode,
        permission_mode: options.permission_mode,
        workspace_access,
        read_baselines,
        nested_guidance,
        external_cancel: None,
        pending_agents_init: None,
        next_agents_init_id: 0,
        registry: &registry,
        retained_tool_names,
        configured_hooks,
        plugin_runtime,
        active_plugin_provider,
        tool_definitions,
        plugins_report,
        application,
        live_provider: &session_provider,
        context_control,
        session_metrics: crate::tui::SessionMetrics::default(),
        applied_provider,
        applied_model,
        applied_model_display_name,
        applied_endpoint,
        credential_present,
        applied_credential,
        applied_credential_raw,
        config_path: composed.path.clone(),
        applied_protocol_str: applied_protocol.as_str().to_owned(),
        applied_non_live_digest: non_live_state_digest(&loaded_document),
        authority_revoked: false,
        startup_notices,
        enabled_local_plugins: options.enabled_local_plugins.to_vec(),
        threads: thread_session,
        restored_transcript,
        pending_thread_notices: Vec::new(),
    }))
}

fn validated_skills(
    config_path: &std::path::Path,
    workspace_root: &std::path::Path,
) -> Result<Vec<Skill>, String> {
    match load_skills(config_path, workspace_root) {
        SkillsLoad::Loaded(skills) => {
            if let Some(skill) = skills
                .iter()
                .find(|skill| super::is_builtin_command_name(&skill.name))
            {
                return Err(format!(
                    "skill '{}': name collides with a built-in command",
                    skill.name
                ));
            }
            Ok(skills)
        }
        SkillsLoad::Invalid(reason) => Err(reason),
    }
}

/// Map loaded plugin guidance into stable prompt segments.
pub(super) fn plugin_guidance_segments(
    guidance: impl IntoIterator<Item = siralos_adapters::plugin::PluginGuidance>,
) -> Vec<SegmentInput> {
    guidance
        .into_iter()
        .map(|guidance| SegmentInput {
            id: guidance.id,
            stability: Stability::Stable,
            title: guidance.title,
            content: guidance.content,
        })
        .collect()
}

/// Map loaded plugin context into contextual/volatile prompt segments.
pub(super) fn plugin_context_segments(
    context: impl IntoIterator<Item = siralos_adapters::plugin::PluginContext>,
) -> Vec<SegmentInput> {
    context
        .into_iter()
        .map(|context| SegmentInput {
            id: context.id,
            stability: context.stability,
            title: context.title,
            content: context.content,
        })
        .collect()
}

fn format_whitelist_entries(entries: &[WhitelistEntry]) -> String {
    if entries.is_empty() {
        return "none".to_owned();
    }
    entries
        .iter()
        .map(|entry| {
            if entry.folder {
                format!("{}/", entry.path)
            } else {
                entry.path.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn whitelist_target(
    workspace_root: &std::path::Path,
    requested: &str,
) -> Result<(WorkspaceRelativePath, bool), String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Err("a workspace-relative path is required".to_owned());
    }
    let explicit_folder = trimmed.ends_with('/') || trimmed.ends_with('\\');
    let candidate = trimmed.trim_end_matches(['/', '\\']);
    let candidate = if candidate.is_empty() { "." } else { candidate };
    let path = WorkspaceRelativePath::parse(candidate)
        .map_err(|error| error.to_string())?;
    let folder = explicit_folder
        || candidate == "."
        || workspace_root.join(candidate).is_dir();
    Ok((path, folder))
}

/// Render the validated thread history as read-only transcript lines.
///
/// The lines are raw at rest and cross the terminal sanitizer at display.
/// They are never replayed as events and never trigger tool execution.
fn render_thread_transcript(
    items: &[siralos_core::provider::ConversationItem],
) -> Vec<String> {
    use siralos_core::provider::{ConversationItem, ToolExecutionResult};
    let mut lines = Vec::new();
    for item in items {
        match item {
            ConversationItem::UserMessage { content } => {
                push_prefixed_content(&mut lines, "You: ", content);
            }
            ConversationItem::AssistantMessage { content } => {
                push_prefixed_content(&mut lines, "Assistant: ", content);
            }
            ConversationItem::HostReminder { .. } => {
                // A host-only advisory nudge is provider-visible history but
                // not part of the user-facing transcript.
            }
            ConversationItem::AssistantToolCall { tool_name, .. } => {
                lines.push(format!("Assistant called {tool_name}"));
            }
            ConversationItem::ToolResult { tool_name, result, .. } => {
                match result {
                    ToolExecutionResult::Success { summary, .. } => {
                        lines.push(format!("Tool {tool_name}: {summary}"));
                    }
                    other => {
                        lines.push(format!(
                            "Tool {tool_name} failed ({}): {}",
                            other.status_str(),
                            other.message()
                        ));
                    }
                }
            }
        }
    }
    lines
}

fn push_prefixed_content(
    lines: &mut Vec<String>,
    prefix: &str,
    content: &str,
) {
    let mut parts = content.split('\n');
    let first = parts.next().unwrap_or("");
    lines.push(format!("{prefix}{first}"));
    for part in parts {
        lines.push(part.to_owned());
    }
}

/// Unix milliseconds for thread timestamps; a pre-epoch clock reports zero
/// and retention remains deterministic because created times only order files.
fn thread_clock_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
        .unwrap_or(0)
}
