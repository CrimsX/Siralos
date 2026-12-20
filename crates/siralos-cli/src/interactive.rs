//! CLI-owned composition and input loop for the R7.5 observability slice.
//!
//! The session reads commands synchronously, delegates prompt execution to
//! the existing Host application, and renders only detached projection
//! snapshots. It does not implement projection policy, Tool authorization,
//! persistence, mutation, or an asynchronous runtime.

use std::cell::RefCell;
use std::fmt;
use std::io::{self, BufRead, Write};
use std::path::Path;

use std::collections::{BTreeMap, VecDeque};

use siralos_adapters::atomic::ObservedWriteToken;
use siralos_adapters::build_identity::verify_build_identity;
use siralos_adapters::lockfile::{LockVerification, verify_workspace_lock};
use siralos_adapters::module::{
    ModuleDeclaration, ModuleHost, ModuleHostBounds, ModuleManifest,
    ModuleRecord, ResolvedModuleDeclaration, load_module_declarations,
    resolve_module_declaration,
};
use siralos_adapters::workspace_config::{
    WorkspaceDocumentLoad, load_workspace_document,
    load_workspace_document_snapshot,
};

use siralos_adapters::provider::{
    HostCredential, HostProvider, replay::RecordedReplayProvider,
};
use siralos_adapters::replay_store::{
    ReplayStoreLoadError, load_replay_store, write_replay_store,
};
use siralos_adapters::tool::{
    BashTool, EditTool, ReadTool, WorkspaceListTool, WorkspaceSearchTool,
    WriteTool,
};
use siralos_adapters::workspace::root::{
    WorkspaceRootError, resolve_workspace_root,
};
use siralos_core::composition::lock::{LockBuildIdentity, LockModuleIdentity};

use siralos_core::composition::{
    LockVerificationDecision, StoredLockDigest, decide_context_control,
    decide_lock_verification,
};
use siralos_core::context::ContextPolicy;
use siralos_core::determinism::RetainingReplayRecorder;
use siralos_core::module::CapabilityGrant;
use siralos_core::module::capability::HostAuthority;
use siralos_core::module::failure::ModuleFailure;
use siralos_core::module::lifecycle::{
    ActivationRequest, LifecycleState, ModuleLifecycle, RuntimeCheckResult,
};
use siralos_core::projection::{
    ProjectionService,
    capacity::ContextCapacity,
    segments::{SegmentInput, Stability},
};
use siralos_core::tool::session::ApplicationProjectionConfig;
use siralos_core::tool::{
    PermissionPolicy, PermissionRule, PolicyRule, SiralosApplication,
    ToolLoopEvent, ToolRegistry, ToolRegistryError,
};
use std::rc::Rc;

use crate::configuration::{
    ComposedUserConfig, ConfigurationError, DEFAULT_REVIEW_PROVIDER_ID,
    load_user_configuration,
};
use crate::output::{
    format_context_status, format_modules_with_build_status,
    format_tool_projection, format_tools,
};
use crate::tui::TuiState;
// `EventSource` is imported for its `cancel`: the relay cancels through the
// same seam the shared drain uses, so one request covers both channels.
use crate::sanitize::{TerminalSanitizer, sanitize_for_display};
use crate::session_worker::{
    EventSource, FlushError, FlushOutcome, WorkerCommand, WorkerEvent,
    WorkerGuard, WorkerSource, WorkerWait,
};

// Submodules hold the implementation; this module root keeps the
// public surface at `crate::interactive::*` through explicit
// re-exports below.
mod approval;
pub(crate) use profile::{
    BuildStatus, build_status_of, scoped_lock_and_build,
};
mod commands;
mod config;
mod display;
mod model;
mod modules;
#[cfg(windows)]
mod permissions;
mod profile;
mod self_rebuild;
mod session;
mod stdio;
mod tui_loop;
pub mod ui;
pub mod undo;
mod worker;

#[cfg(test)]
mod thread_tests;

/// The compiled-in execution posture (ADR 0045), as ordered Host rules.
///
/// This is the one posture the binary carries: three base rules, plus the
/// scoped session's `outside.request`/`outside.read` pair when `scoped` is
/// true. It is exposed read-only so the differential candidate can observe the
/// exact table the session composes; calling it composes no session, reads no
/// configuration, and grants nothing.
#[must_use]
pub fn execution_posture_rules(scoped: bool) -> Vec<(String, &'static str)> {
    session::composed_host_rules(scoped)
        .into_iter()
        .map(|rule| (rule.capability.as_str().to_owned(), rule.rule.as_str()))
        .collect()
}

pub use approval::ProviderRemovalOutcome;
use approval::StdioApprovalPrompter;
pub use approval::apply_provider_remove_confirmation;
pub use approval::apply_provider_remove_confirmation_at;
pub use approval::build_approval_modal;
pub use approval::handle_pending_approval_key;
use approval::handle_pending_approval_key_outcome;
pub use approval::handle_tui_mouse;
pub use approval::read_approval_via_input_queue;
pub use approval::shared_evaluate_approval;
pub(crate) use approval::{ApprovalExchange, exchange_resolver};
use commands::SlashCommand;
pub use commands::is_unknown_slash_command;
use commands::parse_slash_command;
use commands::render_evolve_lines;
pub use commands::slash_command_catalog;
pub(crate) use commands::{
    SKILL_USAGE, SkillInvocation, desktop_ui_preview_argument,
    parse_skill_invocation,
};
#[cfg(test)]
use config::ReloadedConfig;
use config::apply_reloaded_config;
use config::effective_profile_protocol;
use config::non_live_state_digest;
use config::reload_config_is_revalidated;
#[cfg(test)]
use config::reload_report;
use config::reload_report_from;
use config::session_host_rules;
use display::ModelListingGate;
use display::display_endpoint_redacted;
use display::display_field_redacted;
use display::model_listing_diagnostic;
use display::model_listing_gate;
use display::redacted_credential_display;
use display::redacted_credential_token;
use display::render_answer;
use display::render_approval_request;
use display::render_context_segment;
use display::render_cost_segment;
use display::render_model_line;
use display::render_provider_line;
use display::render_provider_line_display;
pub(crate) use display::render_startup_notices;
use display::render_tools_segment;
pub(crate) use display::safe_alias_for_display;
use display::safe_profile_diagnostic;
use display::safe_report_text;
use display::transient_status;
use display::{
    ComposedSkills, SKILL_CATALOG_SEGMENT_ID, compose_skill_turn_segment,
    compose_skills_segment, redact_skill_text, skill_catalog_segment,
};
use display::{ContextClaimDecision, evaluate_context_claim};
pub use model::InteractiveError;
pub use model::InteractiveOptions;
use model::SCOPED_SYSTEM_INSTRUCTIONS;
use model::SIRALOS_SYSTEM_INSTRUCTIONS;
use model::SessionProvider;
#[cfg(windows)]
pub(crate) use model::declare_desktop_composition;
pub use model::{PermissionSelection, SessionScope};
use modules::apply_declared_modules;
use modules::module_ui_state;
use modules::modules_report;
use modules::render_modules;
#[cfg(windows)]
pub use permissions::{
    PermissionEntry, PermissionsPicker, pick_new_scope_permissions,
    pick_session_permissions, run_permissions_picker,
};
use profile::apply_model_switch;
use profile::observe_config_for_write;
pub use profile::persist_switched_model;
pub use profile::persist_switched_model_at;
pub use profile::remove_provider_config;
pub use profile::remove_provider_config_at;
#[cfg(test)]
use profile::unique_scratch_name;
use profile::verify_session_lock;
pub use profile::write_provider_config;
pub use profile::write_provider_config_at;
pub use profile::{ConfigWriteError, ConfigWriteErrorKind};
pub(crate) use session::compose_session;
#[allow(unused_imports)]
pub(crate) use session::compose_session_with_scope;
pub(crate) use session::compose_session_with_scope_and_threads;
#[cfg(test)]
pub(crate) use session::compose_session_without_audit;
pub use session::trusted_approval_audit_root;
pub use stdio::run_interactive_session;
pub use stdio::run_interactive_session_with_options;
pub use stdio::run_interactive_stdio;

/// Write the advisory `siralos.lock` for the current working directory.
///
/// Windows only: the reference prebuilt outline plugin is Windows-only, and
/// this command reuses the scoped startup's validated module record. The
/// workspace root is the current directory.
#[cfg(windows)]
pub fn run_lock() -> Result<(), String> {
    let current =
        std::env::current_dir().map_err(|error| error.to_string())?;
    let root =
        resolve_workspace_root(&current).map_err(|error| error.to_string())?;
    profile::lock_workspace_at(&root, None)
}
pub use self_rebuild::{
    Activated, ActivationFailed, BuildFailed, Built, HostBackend, Phase,
    RebuildBackend, RebuildInput, RelaunchPlan, attempt, execute_relaunch,
};
pub use tui_loop::TuiRunOutcome;
#[cfg(test)]
use tui_loop::deliver_tool_approval_verdict;
#[cfg(test)]
use tui_loop::dispatch_tui_command;
#[cfg(test)]
use tui_loop::refresh_panels_if_requested;
#[cfg(test)]
use tui_loop::resume_suspended_turn;
pub use tui_loop::run_interactive_tui_scoped;
pub use tui_loop::run_interactive_tui_stdio;
pub use tui_loop::run_interactive_tui_with_options;

/// Run the one-run Windows Read permission picker, then the scoped TUI.
///
/// The picker runs before the worker exists. A cancel returns without
/// composing a session; an apply hands the single policy to the scoped TUI.
#[cfg(windows)]
pub fn run_permissions_tui(
    approval_audit_root: Option<std::path::PathBuf>,
) -> Result<(), InteractiveError> {
    let current =
        std::env::current_dir().map_err(InteractiveError::CurrentDirectory)?;
    let root = resolve_workspace_root(&current)?;
    let Some(selection) = run_permissions_picker(&root)? else {
        return Ok(());
    };
    let scope = selection.into_scope();
    run_interactive_tui_scoped(
        InteractiveOptions { workspace_root: Some(&root), config_path: None },
        scope,
        approval_audit_root,
    )
    .map(|_| ())
}
#[cfg(test)]
use tui_loop::stage_status_tick_if_due;
use ui::UiFeedInputs;
use ui::drain_ui_spec_form;
use ui::execute_ui_remove;
use ui::load_sourced_user_specs;
use ui::render_ui_list_text;
use ui::render_ui_preview_text;
use ui::resolve_spec_content;
use worker::Until;
use worker::ask_worker;
use worker::ask_worker_effects;
use worker::await_worker_ready;
use worker::drain_events;
use worker::drain_pending_worker;
use worker::open_model_picker_via_worker;
#[cfg(test)]
use worker::pump_worker;
use worker::relay_suspended_turn;
use worker::spawn_tui_worker;
use worker::switch_model_via_worker;

#[cfg(test)]
mod tests;
