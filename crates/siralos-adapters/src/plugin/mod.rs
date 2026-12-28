//! Trusted out-of-process plugin modules (tools, guidance/context, hooks,
//! services, providers, read-only UI notices, and app/thing-kind catalogs).
//!
//! Global module folders live beside the trusted user configuration under
//! `modules/`; each valid folder is auto-loaded. Workspace-local folders under
//! `<cwd>/modules/` are listed but loaded only when explicitly enabled by name.
//! Each loaded module is a standalone folder with a strict `module.toml` and
//! a module-owned executable that speaks the newline-delimited JSON-RPC 2.0
//! protocol from `siralos-plugin-sdk`.

mod manifest;
mod process;
mod provider;
mod tool;
pub use provider::PluginProvider;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use siralos_core::projection::segments::Stability;
use siralos_core::provider::{CancellationSignal, CancellationToken};
use siralos_core::tool::{PreToolUseDecision, PreToolUseHooks, Tool};
use siralos_plugin_sdk::{
    AppSpec, ContextSegment, ContextStability, GuidanceSegment, HookSpec,
    MAX_APP_DESCRIPTION_BYTES, MAX_APP_ID_BYTES, MAX_APPS,
    MAX_CONTEXT_CONTENT_BYTES, MAX_CONTEXT_ID_BYTES, MAX_CONTEXT_SEGMENTS,
    MAX_CONTEXT_TITLE_BYTES, MAX_CONTEXT_TOTAL_BYTES,
    MAX_GUIDANCE_CONTENT_BYTES, MAX_GUIDANCE_ID_BYTES, MAX_GUIDANCE_SEGMENTS,
    MAX_GUIDANCE_TITLE_BYTES, MAX_GUIDANCE_TOTAL_BYTES, MAX_HOOK_ID_BYTES,
    MAX_HOOKS, MAX_PROVIDERS, MAX_SERVICE_DESCRIPTION_BYTES,
    MAX_SERVICE_ID_BYTES, MAX_SERVICES, MAX_THING_KIND_DESCRIPTION_BYTES,
    MAX_THING_KIND_ID_BYTES, MAX_THING_KINDS, MAX_TOOLS, MAX_UI_ID_BYTES,
    MAX_UI_NOTICES, MAX_UI_TEXT_BYTES, PROTOCOL_VERSION, ProviderSpec,
    ServiceSpec, ThingKindSpec, ToolSpec, UiNotice, valid_identifier,
    valid_tool_name,
};

use manifest::{ModuleManifest, module_directories, read_manifest};
use process::{ModuleProcess, ModuleTransport, TransportError};
use tool::PluginTool;

/// Maximum module folders discovered under one root.
pub(crate) const MAX_MODULES: usize = 32;
/// Maximum directory entries inspected under one modules root.
const MAX_MODULE_DIRECTORY_ENTRIES: usize = MAX_MODULES * 2 + 32;
/// How long the host waits for a module's startup handshake.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the host waits for one plugin tool call.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum aggregate guidance segments across all loaded modules.
const MAX_TOTAL_GUIDANCE_SEGMENTS: usize = 32;
/// Maximum aggregate guidance body bytes across all loaded modules.
const MAX_TOTAL_GUIDANCE_BYTES: usize = MAX_GUIDANCE_TOTAL_BYTES;
/// Maximum aggregate context segments across all loaded modules.
const MAX_TOTAL_CONTEXT_SEGMENTS: usize = 32;
/// Maximum aggregate context body bytes across all loaded modules.
const MAX_TOTAL_CONTEXT_BYTES: usize = MAX_CONTEXT_TOTAL_BYTES;
/// Maximum plugin PreToolUse hooks registered across all loaded modules.
const MAX_TOTAL_HOOKS: usize = 32;
/// Maximum module services started across all loaded modules.
const MAX_TOTAL_SERVICES: usize = 32;
/// Maximum module-backed provider routes across all loaded modules.
const MAX_TOTAL_PROVIDERS: usize = 8;
/// Maximum read-only UI notices across all loaded modules.
const MAX_TOTAL_UI_NOTICES: usize = 16;
/// Maximum app descriptors across all loaded modules.
const MAX_TOTAL_APPS: usize = 16;
/// Maximum thing-kind descriptors across all loaded modules.
const MAX_TOTAL_THING_KINDS: usize = 32;
/// How long the host waits for one plugin PreToolUse hook decision.
const HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// One refused module catalog, manifest, or process operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHostError {
    message: String,
}

impl PluginHostError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// Stable safe display text.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for PluginHostError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PluginHostError {}

/// One validated stable prompt-guidance segment from a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginGuidance {
    /// Host-namespaced stable segment id.
    pub id: String,
    /// Single-line display title.
    pub title: String,
    /// Bounded guidance body. Guidance carries no authority.
    pub content: String,
}

/// One validated contextual or volatile segment from a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginContext {
    /// Host-namespaced segment id.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Bounded context body.
    pub content: String,
    /// Contextual or volatile stability class.
    pub stability: Stability,
}

/// One validated background service advertised by a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginService {
    /// Module that owns the service.
    pub module: String,
    /// Validated service id.
    pub id: String,
    /// Bounded service description.
    pub description: String,
}

/// One validated read-only UI notice contributed by a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginUiNotice {
    /// Host-namespaced notice id.
    pub id: String,
    /// Module that owns the notice.
    pub module: String,
    /// Bounded single-line display text.
    pub text: String,
}

/// One validated app descriptor from a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginApp {
    /// Module that owns the app.
    pub module: String,
    /// Validated app id.
    pub id: String,
    /// Bounded app description.
    pub description: String,
}

/// One validated thing-kind descriptor from a plugin module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginThingKind {
    /// Module that owns the thing kind.
    pub module: String,
    /// Validated thing-kind id.
    pub id: String,
    /// Bounded thing-kind description.
    pub description: String,
}

#[derive(Clone)]
struct PluginHook {
    id: String,
    transport: Arc<dyn ModuleTransport>,
}

/// Fail-closed chain of plugin-contributed PreToolUse hooks.
///
/// Hooks may only restrict a call (`ask` or `deny`); a protocol error,
/// transport failure, cancellation, or invalid decision denies the call.
#[derive(Clone, Default)]
pub struct PluginHookChain {
    hooks: Vec<PluginHook>,
}

impl PluginHookChain {
    /// Whether the chain contains no plugin hooks.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }
}

impl PreToolUseHooks for PluginHookChain {
    fn decide(
        &self,
        tool_name: &str,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> PreToolUseDecision {
        let mut decision = PreToolUseDecision::Allow;
        for hook in &self.hooks {
            if cancellation.is_cancelled() {
                return PreToolUseDecision::Deny;
            }
            let hook_decision = match hook.transport.request(
                "hooks/pre_tool_use",
                json!({"hook": hook.id, "tool": tool_name, "input": input}),
                cancellation,
                HOOK_TIMEOUT,
            ) {
                Ok(value) => parse_hook_decision(&value)
                    .unwrap_or(PreToolUseDecision::Deny),
                Err(_) => PreToolUseDecision::Deny,
            };
            match hook_decision {
                PreToolUseDecision::Deny => return PreToolUseDecision::Deny,
                PreToolUseDecision::Ask => {
                    decision = PreToolUseDecision::Ask;
                }
                PreToolUseDecision::Allow => {}
            }
        }
        decision
    }
}

fn parse_hook_decision(value: &Value) -> Option<PreToolUseDecision> {
    match value.get("decision").and_then(Value::as_str)? {
        "allow" => Some(PreToolUseDecision::Allow),
        "ask" => Some(PreToolUseDecision::Ask),
        "deny" => Some(PreToolUseDecision::Deny),
        _ => None,
    }
}

/// Loaded module tools, prompt guidance/context, hooks, started services,
/// provider routes, UI notices, app/thing-kind catalogs, and the deterministic
/// `/modules` report.
pub struct LoadedPlugins {
    /// Tool adapters ready for the session Tool registry.
    pub tools: Vec<Box<dyn Tool>>,
    /// Display-ready module report; ends with a newline.
    pub report: String,
    /// Stable prompt-guidance segments contributed by loaded modules.
    pub guidance: Vec<PluginGuidance>,
    /// Contextual and volatile prompt context contributed by loaded modules.
    pub context: Vec<PluginContext>,
    /// Fail-closed PreToolUse hook chain contributed by loaded modules.
    pub hooks: PluginHookChain,
    /// Background services started during module startup.
    pub services: Vec<PluginService>,
    /// Module-backed model provider routes.
    pub providers: Vec<PluginProvider>,
    /// Read-only notices for interactive startup display.
    pub ui: Vec<PluginUiNotice>,
    /// App descriptors published by loaded modules.
    pub apps: Vec<PluginApp>,
    /// Thing-kind descriptors published by loaded modules.
    pub thing_kinds: Vec<PluginThingKind>,
}

/// Discover and load the global modules and the explicitly enabled local modules.
///
/// # Errors
///
/// Returns [`PluginHostError`] when a modules root is malformed, a global or
/// enabled-local manifest is invalid, an enabled local module is missing, a
/// module name is duplicated, or a module process fails its bounded startup
/// handshake. Error text never includes host paths.
pub fn load_plugins(
    global_root: &Path,
    local_root: &Path,
    enabled_local: &[String],
) -> Result<LoadedPlugins, PluginHostError> {
    load_plugins_with(
        global_root,
        local_root,
        enabled_local,
        &|name, folder, manifest| {
            ModuleProcess::spawn(name, folder, manifest)
                .map(|process| Arc::new(process) as Arc<dyn ModuleTransport>)
        },
    )
}

/// Revalidate the global and explicitly enabled local module catalogs.
///
/// This performs the same discovery, manifest, and startup handshake checks as
/// [`load_plugins`] and then drops every module process. It is the validation
/// seam used by rebuild; it does not replace the live session's modules.
///
/// # Errors
///
/// Returns [`PluginHostError`] under the same conditions as [`load_plugins`].
pub fn validate_plugins(
    global_root: &Path,
    local_root: &Path,
    enabled_local: &[String],
) -> Result<(), PluginHostError> {
    load_plugins(global_root, local_root, enabled_local).map(|_| ())
}

type TransportFactory<'a> = dyn Fn(
        &str,
        &Path,
        &ModuleManifest,
    ) -> Result<Arc<dyn ModuleTransport>, PluginHostError>
    + 'a;

fn load_plugins_with(
    global_root: &Path,
    local_root: &Path,
    enabled_local: &[String],
    factory: &TransportFactory<'_>,
) -> Result<LoadedPlugins, PluginHostError> {
    let global_dirs = module_directories(global_root)?;
    let local_dirs = module_directories(local_root)?;
    let local_map: BTreeMap<&str, &Path> = local_dirs
        .iter()
        .map(|(name, path)| (name.as_str(), path.as_path()))
        .collect();
    let global_names: BTreeSet<&str> =
        global_dirs.iter().map(|(name, _)| name.as_str()).collect();
    let mut enabled = BTreeSet::new();
    for name in enabled_local {
        if !manifest::valid_module_name(name) {
            return Err(PluginHostError::new(
                "enabled local module name is invalid",
            ));
        }
        if !enabled.insert(name.as_str()) {
            return Err(PluginHostError::new(format!(
                "enabled local module '{name}' was listed more than once"
            )));
        }
        if !local_map.contains_key(name.as_str()) {
            return Err(PluginHostError::new(format!(
                "enabled local module '{name}' was not found"
            )));
        }
        if global_names.contains(name.as_str()) {
            return Err(PluginHostError::new(format!(
                "module '{name}' exists in both global and local modules"
            )));
        }
    }
    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut full_names = BTreeSet::new();
    let mut guidance: Vec<PluginGuidance> = Vec::new();
    let mut guidance_bytes = 0usize;
    let mut context: Vec<PluginContext> = Vec::new();
    let mut context_bytes = 0usize;
    let mut plugin_hooks: Vec<PluginHook> = Vec::new();
    let mut services: Vec<PluginService> = Vec::new();
    let mut providers: Vec<PluginProvider> = Vec::new();
    let mut provider_ids = BTreeSet::new();
    let mut ui_notices: Vec<PluginUiNotice> = Vec::new();
    let mut apps: Vec<PluginApp> = Vec::new();
    let mut thing_kinds: Vec<PluginThingKind> = Vec::new();
    let mut report_lines: Vec<(String, String)> = Vec::new();
    for (name, folder) in &global_dirs {
        let manifest = read_manifest(name, folder)?;
        let started =
            start_module(name, folder, &manifest, factory, &mut full_names)?;
        if plugin_hooks.len() + started.hooks.len() > MAX_TOTAL_HOOKS {
            return Err(module_error(
                name,
                "hooks exceed the aggregate bound",
            ));
        }
        plugin_hooks.extend(started.hooks);
        if services.len() + started.services.len() > MAX_TOTAL_SERVICES {
            return Err(module_error(
                name,
                "services exceed the aggregate bound",
            ));
        }
        let service_count = started.services.len();
        services.extend(started.services);
        let provider_count = started.providers.len();
        if providers.len() + provider_count > MAX_TOTAL_PROVIDERS {
            return Err(module_error(
                name,
                "providers exceed the aggregate bound",
            ));
        }
        for provider in &started.providers {
            if !provider_ids.insert(provider.provider_id().to_owned()) {
                return Err(module_error(name, "duplicate provider id"));
            }
        }
        providers.extend(started.providers);
        let ui_count = started.ui.len();
        if ui_notices.len() + ui_count > MAX_TOTAL_UI_NOTICES {
            return Err(module_error(
                name,
                "UI notices exceed the aggregate bound",
            ));
        }
        ui_notices.extend(started.ui);
        let app_count = started.apps.len();
        if apps.len() + app_count > MAX_TOTAL_APPS {
            return Err(module_error(name, "apps exceed the aggregate bound"));
        }
        apps.extend(started.apps);
        let thing_kind_count = started.thing_kinds.len();
        if thing_kinds.len() + thing_kind_count > MAX_TOTAL_THING_KINDS {
            return Err(module_error(
                name,
                "thing kinds exceed the aggregate bound",
            ));
        }
        thing_kinds.extend(started.thing_kinds);
        let guidance_count = started.guidance.len();
        let module_guidance_bytes: usize =
            started.guidance.iter().map(|segment| segment.content.len()).sum();
        if guidance.len() + guidance_count > MAX_TOTAL_GUIDANCE_SEGMENTS
            || guidance_bytes.saturating_add(module_guidance_bytes)
                > MAX_TOTAL_GUIDANCE_BYTES
        {
            return Err(module_error(
                name,
                "guidance exceeds the aggregate bound",
            ));
        }
        guidance_bytes += module_guidance_bytes;
        guidance.extend(started.guidance);
        let context_count = started.context.len();
        let module_context_bytes: usize =
            started.context.iter().map(|segment| segment.content.len()).sum();
        if context.len() + context_count > MAX_TOTAL_CONTEXT_SEGMENTS
            || context_bytes.saturating_add(module_context_bytes)
                > MAX_TOTAL_CONTEXT_BYTES
        {
            return Err(module_error(
                name,
                "context exceeds the aggregate bound",
            ));
        }
        context_bytes += module_context_bytes;
        context.extend(started.context);
        tools.extend(started.tools);
        let guidance_suffix = guidance_suffix(guidance_count);
        let context_suffix = context_suffix(context_count);
        let hook_suffix = hook_suffix(started.hook_count);
        let services_suffix = services_suffix(service_count);
        let providers_suffix = providers_suffix(provider_count);
        let ui_suffix = ui_suffix(ui_count);
        let apps_suffix = apps_suffix(app_count);
        let thing_kinds_suffix = thing_kinds_suffix(thing_kind_count);
        report_lines.push((
            name.clone(),
            format!(
                "{name} {} [global] tools: {}{}{}{}{}{}{}{}{}",
                manifest.version,
                joined_tools(&started.names),
                guidance_suffix,
                context_suffix,
                hook_suffix,
                services_suffix,
                providers_suffix,
                ui_suffix,
                apps_suffix,
                thing_kinds_suffix
            ),
        ));
    }
    for name in &enabled {
        let folder = local_map[name];
        let manifest = read_manifest(name, folder)?;
        let started =
            start_module(name, folder, &manifest, factory, &mut full_names)?;
        if plugin_hooks.len() + started.hooks.len() > MAX_TOTAL_HOOKS {
            return Err(module_error(
                name,
                "hooks exceed the aggregate bound",
            ));
        }
        plugin_hooks.extend(started.hooks);
        if services.len() + started.services.len() > MAX_TOTAL_SERVICES {
            return Err(module_error(
                name,
                "services exceed the aggregate bound",
            ));
        }
        let service_count = started.services.len();
        services.extend(started.services);
        let provider_count = started.providers.len();
        if providers.len() + provider_count > MAX_TOTAL_PROVIDERS {
            return Err(module_error(
                name,
                "providers exceed the aggregate bound",
            ));
        }
        for provider in &started.providers {
            if !provider_ids.insert(provider.provider_id().to_owned()) {
                return Err(module_error(name, "duplicate provider id"));
            }
        }
        providers.extend(started.providers);
        let ui_count = started.ui.len();
        if ui_notices.len() + ui_count > MAX_TOTAL_UI_NOTICES {
            return Err(module_error(
                name,
                "UI notices exceed the aggregate bound",
            ));
        }
        ui_notices.extend(started.ui);
        let app_count = started.apps.len();
        if apps.len() + app_count > MAX_TOTAL_APPS {
            return Err(module_error(name, "apps exceed the aggregate bound"));
        }
        apps.extend(started.apps);
        let thing_kind_count = started.thing_kinds.len();
        if thing_kinds.len() + thing_kind_count > MAX_TOTAL_THING_KINDS {
            return Err(module_error(
                name,
                "thing kinds exceed the aggregate bound",
            ));
        }
        thing_kinds.extend(started.thing_kinds);
        let guidance_count = started.guidance.len();
        let module_guidance_bytes: usize =
            started.guidance.iter().map(|segment| segment.content.len()).sum();
        if guidance.len() + guidance_count > MAX_TOTAL_GUIDANCE_SEGMENTS
            || guidance_bytes.saturating_add(module_guidance_bytes)
                > MAX_TOTAL_GUIDANCE_BYTES
        {
            return Err(module_error(
                name,
                "guidance exceeds the aggregate bound",
            ));
        }
        guidance_bytes += module_guidance_bytes;
        guidance.extend(started.guidance);
        let context_count = started.context.len();
        let module_context_bytes: usize =
            started.context.iter().map(|segment| segment.content.len()).sum();
        if context.len() + context_count > MAX_TOTAL_CONTEXT_SEGMENTS
            || context_bytes.saturating_add(module_context_bytes)
                > MAX_TOTAL_CONTEXT_BYTES
        {
            return Err(module_error(
                name,
                "context exceeds the aggregate bound",
            ));
        }
        context_bytes += module_context_bytes;
        context.extend(started.context);
        tools.extend(started.tools);
        let guidance_suffix = guidance_suffix(guidance_count);
        let context_suffix = context_suffix(context_count);
        let hook_suffix = hook_suffix(started.hook_count);
        let services_suffix = services_suffix(service_count);
        let providers_suffix = providers_suffix(provider_count);
        let ui_suffix = ui_suffix(ui_count);
        let apps_suffix = apps_suffix(app_count);
        let thing_kinds_suffix = thing_kinds_suffix(thing_kind_count);
        report_lines.push((
            (*name).to_owned(),
            format!(
                "{name} {} [local, enabled] tools: {}{}{}{}{}{}{}{}{}",
                manifest.version,
                joined_tools(&started.names),
                guidance_suffix,
                context_suffix,
                hook_suffix,
                services_suffix,
                providers_suffix,
                ui_suffix,
                apps_suffix,
                thing_kinds_suffix
            ),
        ));
    }
    for (name, _) in &local_dirs {
        if !enabled.contains(name.as_str()) {
            report_lines.push((
                name.clone(),
                format!(
                    "{name} [local, disabled; enable with --enable-module {name}]"
                ),
            ));
        }
    }
    report_lines.sort_by(|left, right| left.0.cmp(&right.0));
    let report = if report_lines.is_empty() {
        "No modules installed.\n".to_owned()
    } else {
        let mut text = String::from("Modules:\n");
        for (_, line) in report_lines {
            text.push_str("  ");
            text.push_str(&line);
            text.push('\n');
        }
        text
    };
    Ok(LoadedPlugins {
        tools,
        report,
        guidance,
        context,
        hooks: PluginHookChain { hooks: plugin_hooks },
        services,
        providers,
        ui: ui_notices,
        apps,
        thing_kinds,
    })
}

fn joined_tools(names: &[String]) -> String {
    if names.is_empty() { "(none)".to_owned() } else { names.join(", ") }
}

fn guidance_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; guidance: {count}") }
}

fn context_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; context: {count}") }
}

fn hook_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; hooks: {count}") }
}

fn services_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; services: {count}") }
}

fn providers_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; providers: {count}") }
}

fn ui_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; ui: {count}") }
}

fn apps_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; apps: {count}") }
}

fn thing_kinds_suffix(count: usize) -> String {
    if count == 0 { String::new() } else { format!("; thing kinds: {count}") }
}

fn module_error(name: &str, message: &str) -> PluginHostError {
    PluginHostError::new(format!("module '{name}': {message}"))
}

struct StartedModule {
    tools: Vec<Box<dyn Tool>>,
    names: Vec<String>,
    guidance: Vec<PluginGuidance>,
    context: Vec<PluginContext>,
    hooks: Vec<PluginHook>,
    hook_count: usize,
    services: Vec<PluginService>,
    providers: Vec<PluginProvider>,
    ui: Vec<PluginUiNotice>,
    apps: Vec<PluginApp>,
    thing_kinds: Vec<PluginThingKind>,
}

fn start_module(
    name: &str,
    folder: &Path,
    manifest: &ModuleManifest,
    factory: &TransportFactory<'_>,
    full_names: &mut BTreeSet<String>,
) -> Result<StartedModule, PluginHostError> {
    let transport = factory(name, folder, manifest)
        .map_err(|_| module_error(name, "process could not be started"))?;
    let token = CancellationToken::new();
    let initialized = transport
        .request(
            "initialize",
            json!({"protocol": PROTOCOL_VERSION}),
            token.signal(),
            STARTUP_TIMEOUT,
        )
        .map_err(|_| module_error(name, "initialize handshake failed"))?;
    if initialized.get("protocol").and_then(Value::as_u64)
        != Some(u64::from(PROTOCOL_VERSION))
    {
        return Err(module_error(name, "initialize protocol mismatch"));
    }
    let listed = transport
        .request("tools/list", json!({}), token.signal(), STARTUP_TIMEOUT)
        .map_err(|_| module_error(name, "tool listing failed"))?;
    let items = listed
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "tool listing is invalid"))?;
    if items.len() > MAX_TOOLS {
        return Err(module_error(name, "tool listing exceeds the bound"));
    }
    let mut specs: Vec<ToolSpec> = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let spec: ToolSpec = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "tool listing is invalid"))?;
        if !valid_tool_name(&spec.name)
            || spec.description.len()
                > siralos_plugin_sdk::MAX_TOOL_DESCRIPTION_BYTES
            || !spec.input_schema.is_object()
            || !seen.insert(spec.name.clone())
        {
            return Err(module_error(name, "tool listing is invalid"));
        }
        specs.push(spec);
    }
    specs.sort_by(|left, right| left.name.cmp(&right.name));
    let mut module_tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut names = Vec::new();
    for spec in specs {
        let full_name = format!("{name}.{}", spec.name);
        if !full_names.insert(full_name.clone()) {
            return Err(module_error(name, "duplicate tool name"));
        }
        let tool = PluginTool::new(
            full_name.clone(),
            name.to_owned(),
            manifest.version.clone(),
            spec,
            Arc::clone(&transport),
        )
        .ok_or_else(|| module_error(name, "tool capability is invalid"))?;
        module_tools.push(Box::new(tool));
        names.push(full_name);
    }
    let guidance = match transport.request(
        "guidance/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_guidance(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "guidance listing failed")),
    };
    let hooks = match transport.request(
        "hooks/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_hooks(name, &value, &transport)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "hook listing failed")),
    };
    let hook_count = hooks.len();
    let context = match transport.request(
        "context/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_context(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "context listing failed")),
    };
    let service_specs = match transport.request(
        "services/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_service_specs(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "service listing failed")),
    };
    let mut services = Vec::with_capacity(service_specs.len());
    for spec in service_specs {
        transport
            .request(
                "services/start",
                json!({"id": spec.id}),
                token.signal(),
                STARTUP_TIMEOUT,
            )
            .map_err(|_| module_error(name, "service start failed"))?;
        services.push(PluginService {
            module: name.to_owned(),
            id: spec.id,
            description: spec.description,
        });
    }
    let provider_specs = match transport.request(
        "providers/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_provider_specs(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "provider listing failed")),
    };
    let mut providers = Vec::with_capacity(provider_specs.len());
    for spec in provider_specs {
        if matches!(
            spec.id.as_str(),
            "openai" | "anthropic" | "deterministic-fake"
        ) {
            return Err(module_error(name, "provider id is reserved"));
        }
        providers.push(PluginProvider::new(spec, Arc::clone(&transport)));
    }
    let ui = match transport.request(
        "ui/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_ui_notices(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "UI listing failed")),
    };
    let apps = match transport.request(
        "apps/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_apps(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "app listing failed")),
    };
    let thing_kinds = match transport.request(
        "thing_kinds/list",
        json!({}),
        token.signal(),
        STARTUP_TIMEOUT,
    ) {
        Ok(value) => parse_thing_kinds(name, &value)?,
        Err(TransportError::Rpc { code: -32601, .. }) => Vec::new(),
        Err(_) => return Err(module_error(name, "thing-kind listing failed")),
    };
    Ok(StartedModule {
        tools: module_tools,
        names,
        guidance,
        context,
        hooks,
        hook_count,
        services,
        providers,
        ui,
        apps,
        thing_kinds,
    })
}

fn parse_guidance(
    name: &str,
    value: &Value,
) -> Result<Vec<PluginGuidance>, PluginHostError> {
    let items = value
        .get("segments")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "guidance listing is invalid"))?;
    if items.len() > MAX_GUIDANCE_SEGMENTS {
        return Err(module_error(name, "guidance listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut total = 0usize;
    let mut segments = Vec::with_capacity(items.len());
    for item in items {
        let segment: GuidanceSegment = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "guidance listing is invalid"))?;
        let title_ok = !segment.title.trim().is_empty()
            && segment.title.len() <= MAX_GUIDANCE_TITLE_BYTES
            && !segment.title.chars().any(char::is_control);
        let content_ok = !segment.content.trim().is_empty()
            && segment.content.len() <= MAX_GUIDANCE_CONTENT_BYTES
            && !segment.content.contains('\0');
        total = total.saturating_add(segment.content.len());
        if !valid_identifier(&segment.id)
            || segment.id.len() > MAX_GUIDANCE_ID_BYTES
            || !title_ok
            || !content_ok
            || total > MAX_GUIDANCE_TOTAL_BYTES
            || !ids.insert(segment.id.clone())
        {
            return Err(module_error(name, "guidance listing is invalid"));
        }
        segments.push(PluginGuidance {
            id: format!("siralos-project-plugin/{name}/{}", segment.id),
            title: format!("Plugin {name}: {}", segment.title),
            content: segment.content,
        });
    }
    Ok(segments)
}

fn parse_context(
    name: &str,
    value: &Value,
) -> Result<Vec<PluginContext>, PluginHostError> {
    let items = value
        .get("segments")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "context listing is invalid"))?;
    if items.len() > MAX_CONTEXT_SEGMENTS {
        return Err(module_error(name, "context listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut total = 0usize;
    let mut segments = Vec::with_capacity(items.len());
    for item in items {
        let segment: ContextSegment = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "context listing is invalid"))?;
        let title_ok = !segment.title.trim().is_empty()
            && segment.title.len() <= MAX_CONTEXT_TITLE_BYTES
            && !segment.title.chars().any(char::is_control);
        let content_ok = !segment.content.trim().is_empty()
            && segment.content.len() <= MAX_CONTEXT_CONTENT_BYTES
            && !segment.content.contains('\0');
        total = total.saturating_add(segment.content.len());
        if !valid_identifier(&segment.id)
            || segment.id.len() > MAX_CONTEXT_ID_BYTES
            || !title_ok
            || !content_ok
            || total > MAX_CONTEXT_TOTAL_BYTES
            || !ids.insert(segment.id.clone())
        {
            return Err(module_error(name, "context listing is invalid"));
        }
        let stability = match segment.stability {
            ContextStability::Contextual => Stability::Contextual,
            ContextStability::Volatile => Stability::Volatile,
        };
        segments.push(PluginContext {
            id: format!("siralos-context-plugin/{name}/{}", segment.id),
            title: format!("Plugin {name}: {}", segment.title),
            content: segment.content,
            stability,
        });
    }
    Ok(segments)
}

fn parse_hooks(
    name: &str,
    value: &Value,
    transport: &Arc<dyn ModuleTransport>,
) -> Result<Vec<PluginHook>, PluginHostError> {
    let items = value
        .get("hooks")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "hook listing is invalid"))?;
    if items.len() > MAX_HOOKS {
        return Err(module_error(name, "hook listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut hooks = Vec::with_capacity(items.len());
    for item in items {
        let spec: HookSpec = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "hook listing is invalid"))?;
        if !valid_identifier(&spec.id)
            || spec.id.len() > MAX_HOOK_ID_BYTES
            || !ids.insert(spec.id.clone())
        {
            return Err(module_error(name, "hook listing is invalid"));
        }
        hooks.push(PluginHook {
            id: spec.id,
            transport: Arc::clone(transport),
        });
    }
    Ok(hooks)
}

fn parse_provider_specs(
    name: &str,
    value: &Value,
) -> Result<Vec<ProviderSpec>, PluginHostError> {
    let items = value
        .get("providers")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "provider listing is invalid"))?;
    if items.len() > MAX_PROVIDERS {
        return Err(module_error(name, "provider listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut specs = Vec::with_capacity(items.len());
    for item in items {
        let spec: ProviderSpec = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "provider listing is invalid"))?;
        if !provider::validate_provider_spec(&spec)
            || !ids.insert(spec.id.clone())
        {
            return Err(module_error(name, "provider listing is invalid"));
        }
        specs.push(spec);
    }
    Ok(specs)
}

fn parse_service_specs(
    name: &str,
    value: &Value,
) -> Result<Vec<ServiceSpec>, PluginHostError> {
    let items = value
        .get("services")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "service listing is invalid"))?;
    if items.len() > MAX_SERVICES {
        return Err(module_error(name, "service listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut specs = Vec::with_capacity(items.len());
    for item in items {
        let spec: ServiceSpec = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "service listing is invalid"))?;
        if !valid_identifier(&spec.id)
            || spec.id.len() > MAX_SERVICE_ID_BYTES
            || spec.description.trim().is_empty()
            || spec.description.len() > MAX_SERVICE_DESCRIPTION_BYTES
            || spec.description.chars().any(char::is_control)
            || !ids.insert(spec.id.clone())
        {
            return Err(module_error(name, "service listing is invalid"));
        }
        specs.push(spec);
    }
    Ok(specs)
}

fn parse_ui_notices(
    name: &str,
    value: &Value,
) -> Result<Vec<PluginUiNotice>, PluginHostError> {
    let items = value
        .get("notices")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "UI listing is invalid"))?;
    if items.len() > MAX_UI_NOTICES {
        return Err(module_error(name, "UI listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut notices = Vec::with_capacity(items.len());
    for item in items {
        let notice: UiNotice = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "UI listing is invalid"))?;
        if !valid_identifier(&notice.id)
            || notice.id.len() > MAX_UI_ID_BYTES
            || notice.text.trim().is_empty()
            || notice.text.len() > MAX_UI_TEXT_BYTES
            || notice.text.chars().any(char::is_control)
            || !ids.insert(notice.id.clone())
        {
            return Err(module_error(name, "UI listing is invalid"));
        }
        notices.push(PluginUiNotice {
            id: format!("siralos-ui-plugin/{name}/{}", notice.id),
            module: name.to_owned(),
            text: notice.text,
        });
    }
    Ok(notices)
}

fn parse_apps(
    name: &str,
    value: &Value,
) -> Result<Vec<PluginApp>, PluginHostError> {
    let items = value
        .get("apps")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "app listing is invalid"))?;
    if items.len() > MAX_APPS {
        return Err(module_error(name, "app listing exceeds the bound"));
    }
    let mut ids = BTreeSet::new();
    let mut apps = Vec::with_capacity(items.len());
    for item in items {
        let app: AppSpec = serde_json::from_value(item.clone())
            .map_err(|_| module_error(name, "app listing is invalid"))?;
        if !valid_identifier(&app.id)
            || app.id.len() > MAX_APP_ID_BYTES
            || app.description.trim().is_empty()
            || app.description.len() > MAX_APP_DESCRIPTION_BYTES
            || app.description.chars().any(char::is_control)
            || !ids.insert(app.id.clone())
        {
            return Err(module_error(name, "app listing is invalid"));
        }
        apps.push(PluginApp {
            module: name.to_owned(),
            id: app.id,
            description: app.description,
        });
    }
    Ok(apps)
}

fn parse_thing_kinds(
    name: &str,
    value: &Value,
) -> Result<Vec<PluginThingKind>, PluginHostError> {
    let items = value
        .get("thing_kinds")
        .and_then(Value::as_array)
        .ok_or_else(|| module_error(name, "thing-kind listing is invalid"))?;
    if items.len() > MAX_THING_KINDS {
        return Err(module_error(
            name,
            "thing-kind listing exceeds the bound",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut kinds = Vec::with_capacity(items.len());
    for item in items {
        let kind: ThingKindSpec = serde_json::from_value(item.clone())
            .map_err(|_| {
                module_error(name, "thing-kind listing is invalid")
            })?;
        if !valid_identifier(&kind.id)
            || kind.id.len() > MAX_THING_KIND_ID_BYTES
            || kind.description.trim().is_empty()
            || kind.description.len() > MAX_THING_KIND_DESCRIPTION_BYTES
            || kind.description.chars().any(char::is_control)
            || !ids.insert(kind.id.clone())
        {
            return Err(module_error(name, "thing-kind listing is invalid"));
        }
        kinds.push(PluginThingKind {
            module: name.to_owned(),
            id: kind.id,
            description: kind.description,
        });
    }
    Ok(kinds)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use siralos_core::projection::segments::Stability;
    use siralos_core::provider::{
        CancellationToken, ConversationItem, ModelEvent, ModelProvider,
        ModelRequest, ProviderEvent, ToolExecutionResult,
    };
    use siralos_core::tool::{PreToolUseDecision, PreToolUseHooks, Tool};
    use siralos_plugin_sdk::{
        AppSpec, ContextSegment, ContextStability, GuidanceSegment, MAX_APPS,
        MAX_THING_KINDS, MAX_UI_NOTICES, ThingKindSpec, ToolSpec, UiNotice,
    };

    use super::process::{ModuleTransport, TransportError};
    use super::{PluginHostError, load_plugins_with};
    use crate::plugin::tool::PluginTool;
    use crate::test_support::unique;

    #[derive(Clone)]
    enum Behavior {
        Echo,
        RpcError,
        Timeout,
        TooLarge,
        Unavailable,
    }

    struct MockTransport {
        module: String,
        behavior: Behavior,
        guidance: Vec<GuidanceSegment>,
        guidance_supported: bool,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl ModuleTransport for MockTransport {
        fn request(
            &self,
            method: &str,
            params: Value,
            _cancellation: siralos_core::provider::CancellationSignal<'_>,
            _timeout: std::time::Duration,
        ) -> Result<Value, TransportError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{}.{method}", self.module));
            match method {
                "initialize" => Ok(json!({"protocol": 1})),
                "tools/list" => Ok(json!({"tools": [{
                    "name": "echo",
                    "description": "echo the input",
                    "inputSchema": {"type": "object"}
                }]})),
                "guidance/list" => {
                    if self.guidance_supported {
                        Ok(json!({"segments": self.guidance}))
                    } else {
                        Err(TransportError::Rpc {
                            code: -32601,
                            message: "method not found".to_owned(),
                        })
                    }
                }
                "hooks/list" => Ok(json!({"hooks": []})),
                "context/list" => Ok(json!({"segments": []})),
                "providers/list" => Ok(json!({"providers": []})),
                "ui/list" => Ok(json!({"notices": []})),
                "apps/list" => Ok(json!({"apps": []})),
                "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                "services/list" => Ok(json!({"services": []})),
                "tools/call" => match self.behavior {
                    Behavior::Echo => Ok(json!({
                        "output": params.get("input").cloned().unwrap_or(Value::Null),
                        "summary": "echoed"
                    })),
                    Behavior::RpcError => Err(TransportError::Rpc {
                        code: -32000,
                        message: "mock failure".to_owned(),
                    }),
                    Behavior::Timeout => Err(TransportError::Timeout),
                    Behavior::TooLarge => Err(TransportError::TooLarge),
                    Behavior::Unavailable => Err(TransportError::Unavailable),
                },
                _ => Err(TransportError::Protocol),
            }
        }
    }

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "siralos-plugin-test-{}-{}-{label}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn add_module(root: &Path, name: &str) -> PathBuf {
        let folder = root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("module.toml"),
            "format = 1\nversion = \"0.1.0\"\ncommand = \"run\"\n",
        )
        .unwrap();
        std::fs::write(folder.join("run"), b"fixture").unwrap();
        folder
    }

    fn factory(
        behavior: Behavior,
        calls: Arc<Mutex<Vec<String>>>,
    ) -> impl Fn(
        &str,
        &Path,
        &super::ModuleManifest,
    ) -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
        factory_with_guidance(behavior, calls, Vec::new(), true)
    }

    fn factory_with_guidance(
        behavior: Behavior,
        calls: Arc<Mutex<Vec<String>>>,
        guidance: Vec<GuidanceSegment>,
        guidance_supported: bool,
    ) -> impl Fn(
        &str,
        &Path,
        &super::ModuleManifest,
    ) -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
        let guidance = Arc::new(guidance);
        move |name, _folder, _manifest| {
            Ok(Arc::new(MockTransport {
                module: name.to_owned(),
                behavior: behavior.clone(),
                guidance: (*guidance).clone(),
                guidance_supported,
                calls: Arc::clone(&calls),
            }) as Arc<dyn ModuleTransport>)
        }
    }

    #[test]
    fn global_modules_auto_load_and_local_requires_enablement() {
        let scratch = scratch("catalog");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        add_module(&local, "beta");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let f = factory(Behavior::Echo, Arc::clone(&calls));
        let disabled = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(disabled.tools.len(), 1);
        assert_eq!(disabled.tools[0].definition().name, "alpha.echo");
        assert!(
            disabled.report.contains("alpha 0.1.0 [global] tools: alpha.echo")
        );
        assert!(disabled.report.contains(
            "beta [local, disabled; enable with --enable-module beta]"
        ));
        assert!(disabled.report.starts_with("Modules:\n"));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "alpha.initialize",
                "alpha.tools/list",
                "alpha.guidance/list",
                "alpha.hooks/list",
                "alpha.context/list",
                "alpha.services/list",
                "alpha.providers/list",
                "alpha.ui/list",
                "alpha.apps/list",
                "alpha.thing_kinds/list"
            ]
        );
        let tool = &disabled.tools[0];
        assert!(tool.requires_approval());
        let preview =
            tool.approval_preview(&json!({"message": "hi"})).expect("preview");
        assert_eq!(preview.title, "alpha echo");
        assert!(preview.lines.iter().any(|line| line.contains("hi")));
        let token = CancellationToken::new();
        let result = tool.execute(&json!({"message": "hi"}), token.signal());
        let ToolExecutionResult::Success { output, summary } = result else {
            panic!("echo failed: {result:?}");
        };
        assert_eq!(output, json!({"message": "hi"}));
        assert_eq!(summary, "echoed");
        assert_eq!(calls.lock().unwrap().len(), 11);

        let enabled =
            load_plugins_with(&global, &local, &["beta".to_owned()], &f)
                .unwrap();
        let names: Vec<String> =
            enabled.tools.iter().map(|tool| tool.definition().name).collect();
        assert_eq!(names, vec!["alpha.echo", "beta.echo"]);
        assert!(
            enabled
                .report
                .contains("beta 0.1.0 [local, enabled] tools: beta.echo")
        );
        assert!(!enabled.report.contains("disabled"));
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn catalog_and_manifest_refusals_are_bounded_and_path_free() {
        let scratch = scratch("errors");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let f = factory(Behavior::Echo, Arc::clone(&calls));
        let missing =
            load_plugins_with(&global, &local, &["missing".to_owned()], &f)
                .err()
                .expect("missing enabled module");
        assert!(missing.message().contains("was not found"));
        add_module(&global, "same");
        add_module(&local, "same");
        let duplicate =
            load_plugins_with(&global, &local, &["same".to_owned()], &f)
                .err()
                .expect("duplicate module");
        assert!(duplicate.message().contains("both global and local"));
        let invalid = scratch.join("invalid");
        let folder = invalid.join("bad");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("module.toml"), "format = 1\nversion = \"0.1.0\"\ncommand = \"run\"\nextra = true\n").unwrap();
        std::fs::write(folder.join("run"), b"x").unwrap();
        let error = load_plugins_with(&invalid, &local, &[], &f)
            .err()
            .expect("invalid manifest");
        assert!(error.message().contains("manifest is invalid"), "{error}");
        assert!(!error.message().contains(scratch.to_string_lossy().as_ref()));
        let bad_command = scratch.join("bad-command");
        let folder = bad_command.join("escape");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("module.toml"),
            "format = 1\nversion = \"0.1.0\"\ncommand = \"../run\"\n",
        )
        .unwrap();
        let error = load_plugins_with(&bad_command, &local, &[], &f)
            .err()
            .expect("bad command");
        assert!(
            error.message().contains("manifest command is invalid"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
        let _ = std::fs::remove_dir_all(invalid);
        let _ = std::fs::remove_dir_all(bad_command);
    }

    #[test]
    fn guidance_is_namespaced_bounded_and_optional() {
        let scratch = scratch("guidance");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "guided");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let segment = GuidanceSegment {
            id: "workflow".to_owned(),
            title: "Workflow".to_owned(),
            content: "Use the echo tool carefully.".to_owned(),
        };
        let f = factory_with_guidance(
            Behavior::Echo,
            Arc::clone(&calls),
            vec![segment],
            true,
        );
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(loaded.guidance.len(), 1);
        assert_eq!(
            loaded.guidance[0].id,
            "siralos-project-plugin/guided/workflow"
        );
        assert_eq!(loaded.guidance[0].title, "Plugin guided: Workflow");
        assert_eq!(loaded.guidance[0].content, "Use the echo tool carefully.");
        assert!(loaded.report.contains(
            "guided 0.1.0 [global] tools: guided.echo; guidance: 1"
        ));

        let unsupported = factory_with_guidance(
            Behavior::Echo,
            Arc::clone(&calls),
            Vec::new(),
            false,
        );
        let loaded =
            load_plugins_with(&global, &local, &[], &unsupported).unwrap();
        assert!(loaded.guidance.is_empty());
        assert!(!loaded.report.contains("guidance:"));

        let invalid = factory_with_guidance(
            Behavior::Echo,
            calls,
            vec![GuidanceSegment {
                id: "Bad Id".to_owned(),
                title: "Workflow".to_owned(),
                content: "body".to_owned(),
            }],
            true,
        );
        let error = load_plugins_with(&global, &local, &[], &invalid)
            .err()
            .expect("invalid guidance");
        assert!(
            error.message().contains("guidance listing is invalid"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn context_contributions_map_stability_and_enforce_bounds() {
        struct ContextMock {
            segments: Vec<ContextSegment>,
            supported: bool,
        }
        impl ModuleTransport for ContextMock {
            fn request(
                &self,
                method: &str,
                _params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": []})),
                    "providers/list" => Ok(json!({"providers": []})),
                    "ui/list" => Ok(json!({"notices": []})),
                    "apps/list" => Ok(json!({"apps": []})),
                    "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                    "services/list" => Ok(json!({"services": []})),
                    "context/list" => {
                        if self.supported {
                            Ok(json!({"segments": self.segments}))
                        } else {
                            Err(TransportError::Rpc {
                                code: -32601,
                                message: "method not found".to_owned(),
                            })
                        }
                    }
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        let scratch = scratch("context");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        let contextual = ContextSegment {
            id: "task".to_owned(),
            title: "Task".to_owned(),
            content: "Current task state.".to_owned(),
            stability: ContextStability::Contextual,
        };
        let volatile = ContextSegment {
            id: "clock".to_owned(),
            title: "Clock".to_owned(),
            content: "Current clock state.".to_owned(),
            stability: ContextStability::Volatile,
        };
        let segments = vec![contextual.clone(), volatile.clone()];
        let make = move |_: &str,
                         _: &Path,
                         _: &super::ModuleManifest|
              -> Result<
            Arc<dyn ModuleTransport>,
            PluginHostError,
        > {
            Ok(Arc::new(ContextMock {
                segments: segments.clone(),
                supported: true,
            }) as Arc<dyn ModuleTransport>)
        };
        let loaded = load_plugins_with(&global, &local, &[], &make).unwrap();
        assert_eq!(loaded.context.len(), 2);
        assert_eq!(loaded.context[0].id, "siralos-context-plugin/alpha/task");
        assert_eq!(loaded.context[0].stability, Stability::Contextual);
        assert_eq!(loaded.context[0].title, "Plugin alpha: Task");
        assert_eq!(loaded.context[1].stability, Stability::Volatile);
        assert!(
            loaded
                .report
                .contains("alpha 0.1.0 [global] tools: (none); context: 2")
        );

        let unsupported = move |_: &str,
                                _: &Path,
                                _: &super::ModuleManifest|
              -> Result<
            Arc<dyn ModuleTransport>,
            PluginHostError,
        > {
            Ok(
                Arc::new(ContextMock {
                    segments: Vec::new(),
                    supported: false,
                }) as Arc<dyn ModuleTransport>,
            )
        };
        let loaded =
            load_plugins_with(&global, &local, &[], &unsupported).unwrap();
        assert!(loaded.context.is_empty());
        assert!(!loaded.report.contains("context:"));

        let bad = vec![ContextSegment {
            id: "Bad Id".to_owned(),
            title: "Task".to_owned(),
            content: "body".to_owned(),
            stability: ContextStability::Contextual,
        }];
        let invalid = move |_: &str,
                            _: &Path,
                            _: &super::ModuleManifest|
              -> Result<
            Arc<dyn ModuleTransport>,
            PluginHostError,
        > {
            Ok(
                Arc::new(ContextMock {
                    segments: bad.clone(),
                    supported: true,
                }) as Arc<dyn ModuleTransport>,
            )
        };
        let error = load_plugins_with(&global, &local, &[], &invalid)
            .err()
            .expect("invalid context");
        assert!(
            error.message().contains("context listing is invalid"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn ui_notices_are_bounded_and_reported() {
        struct UiMock {
            notices: Vec<UiNotice>,
            supported: bool,
            excessive: bool,
        }
        impl ModuleTransport for UiMock {
            fn request(
                &self,
                method: &str,
                _params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "context/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": []})),
                    "providers/list" => Ok(json!({"providers": []})),
                    "services/list" => Ok(json!({"services": []})),
                    "ui/list" => {
                        if !self.supported {
                            Err(TransportError::Rpc {
                                code: -32601,
                                message: "method not found".to_owned(),
                            })
                        } else if self.excessive {
                            let notices: Vec<UiNotice> = (0..=MAX_UI_NOTICES)
                                .map(|index| UiNotice {
                                    id: format!("notice{index}"),
                                    text: "notice".to_owned(),
                                })
                                .collect();
                            Ok(json!({"notices": notices}))
                        } else {
                            Ok(json!({"notices": self.notices}))
                        }
                    }
                    "apps/list" => Ok(json!({"apps": []})),
                    "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        let scratch = scratch("ui");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        let factory_for =
            |notices: Vec<UiNotice>, supported: bool, excessive: bool| {
                move |_: &str,
                      _: &Path,
                      _: &super::ModuleManifest|
                      -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
                    Ok(Arc::new(UiMock {
                        notices: notices.clone(),
                        supported,
                        excessive,
                    }) as Arc<dyn ModuleTransport>)
                }
            };
        let valid = factory_for(
            vec![UiNotice {
                id: "ready".to_owned(),
                text: "Ready for work.".to_owned(),
            }],
            true,
            false,
        );
        let loaded = load_plugins_with(&global, &local, &[], &valid).unwrap();
        assert_eq!(loaded.ui.len(), 1);
        assert_eq!(loaded.ui[0].id, "siralos-ui-plugin/alpha/ready");
        assert_eq!(loaded.ui[0].module, "alpha");
        assert_eq!(loaded.ui[0].text, "Ready for work.");
        assert!(
            loaded
                .report
                .contains("alpha 0.1.0 [global] tools: (none); ui: 1")
        );
        let unsupported = factory_for(Vec::new(), false, false);
        let loaded =
            load_plugins_with(&global, &local, &[], &unsupported).unwrap();
        assert!(loaded.ui.is_empty());
        assert!(!loaded.report.contains("ui:"));
        let invalid = factory_for(
            vec![UiNotice {
                id: "ready".to_owned(),
                text: "two\nlines".to_owned(),
            }],
            true,
            false,
        );
        let error = load_plugins_with(&global, &local, &[], &invalid)
            .err()
            .expect("invalid UI notice");
        assert!(error.message().contains("UI listing is invalid"), "{error}");
        let excessive = factory_for(Vec::new(), true, true);
        let error = load_plugins_with(&global, &local, &[], &excessive)
            .err()
            .expect("oversized UI listing");
        assert!(
            error.message().contains("UI listing exceeds the bound"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn app_and_thing_kind_catalogs_are_bounded_and_reported() {
        struct CatalogMock {
            apps: Vec<AppSpec>,
            kinds: Vec<ThingKindSpec>,
            supported: bool,
            excessive_apps: bool,
            excessive_kinds: bool,
        }
        impl ModuleTransport for CatalogMock {
            fn request(
                &self,
                method: &str,
                _params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "context/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": []})),
                    "providers/list" => Ok(json!({"providers": []})),
                    "services/list" => Ok(json!({"services": []})),
                    "ui/list" => Ok(json!({"notices": []})),
                    "apps/list" => {
                        if !self.supported {
                            Err(TransportError::Rpc {
                                code: -32601,
                                message: "method not found".to_owned(),
                            })
                        } else if self.excessive_apps {
                            let apps: Vec<AppSpec> = (0..=MAX_APPS)
                                .map(|index| AppSpec {
                                    id: format!("app{index}"),
                                    description: "app".to_owned(),
                                })
                                .collect();
                            Ok(json!({"apps": apps}))
                        } else {
                            Ok(json!({"apps": self.apps}))
                        }
                    }
                    "thing_kinds/list" => {
                        if !self.supported {
                            Err(TransportError::Rpc {
                                code: -32601,
                                message: "method not found".to_owned(),
                            })
                        } else if self.excessive_kinds {
                            let kinds: Vec<ThingKindSpec> = (0
                                ..=MAX_THING_KINDS)
                                .map(|index| ThingKindSpec {
                                    id: format!("kind{index}"),
                                    description: "kind".to_owned(),
                                })
                                .collect();
                            Ok(json!({"thing_kinds": kinds}))
                        } else {
                            Ok(json!({"thing_kinds": self.kinds}))
                        }
                    }
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        let scratch = scratch("apps");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        let factory_for = |apps: Vec<AppSpec>,
                           kinds: Vec<ThingKindSpec>,
                           supported: bool,
                           excessive_apps: bool,
                           excessive_kinds: bool| {
            move |_: &str,
                      _: &Path,
                      _: &super::ModuleManifest|
                      -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
                    Ok(Arc::new(CatalogMock {
                        apps: apps.clone(),
                        kinds: kinds.clone(),
                        supported,
                        excessive_apps,
                        excessive_kinds,
                    }) as Arc<dyn ModuleTransport>)
                }
        };
        let valid = factory_for(
            vec![AppSpec {
                id: "tasks".to_owned(),
                description: "Task board app.".to_owned(),
            }],
            vec![ThingKindSpec {
                id: "task".to_owned(),
                description: "A task.".to_owned(),
            }],
            true,
            false,
            false,
        );
        let loaded = load_plugins_with(&global, &local, &[], &valid).unwrap();
        assert_eq!(loaded.apps.len(), 1);
        assert_eq!(loaded.apps[0].module, "alpha");
        assert_eq!(loaded.apps[0].id, "tasks");
        assert_eq!(loaded.apps[0].description, "Task board app.");
        assert_eq!(loaded.thing_kinds.len(), 1);
        assert_eq!(loaded.thing_kinds[0].module, "alpha");
        assert_eq!(loaded.thing_kinds[0].id, "task");
        assert_eq!(loaded.thing_kinds[0].description, "A task.");
        assert!(loaded.report.contains(
            "alpha 0.1.0 [global] tools: (none); apps: 1; thing kinds: 1"
        ));
        let unsupported =
            factory_for(Vec::new(), Vec::new(), false, false, false);
        let loaded =
            load_plugins_with(&global, &local, &[], &unsupported).unwrap();
        assert!(loaded.apps.is_empty());
        assert!(loaded.thing_kinds.is_empty());
        assert!(!loaded.report.contains("apps:"));
        assert!(!loaded.report.contains("thing kinds:"));
        let invalid_app = factory_for(
            vec![AppSpec {
                id: "Bad App".to_owned(),
                description: "bad".to_owned(),
            }],
            Vec::new(),
            true,
            false,
            false,
        );
        let error = load_plugins_with(&global, &local, &[], &invalid_app)
            .err()
            .expect("invalid app");
        assert!(error.message().contains("app listing is invalid"), "{error}");
        let invalid_kind = factory_for(
            Vec::new(),
            vec![ThingKindSpec {
                id: "task".to_owned(),
                description: "two\nlines".to_owned(),
            }],
            true,
            false,
            false,
        );
        let error = load_plugins_with(&global, &local, &[], &invalid_kind)
            .err()
            .expect("invalid thing kind");
        assert!(
            error.message().contains("thing-kind listing is invalid"),
            "{error}"
        );
        let excessive_apps =
            factory_for(Vec::new(), Vec::new(), true, true, false);
        let error = load_plugins_with(&global, &local, &[], &excessive_apps)
            .err()
            .expect("oversized app listing");
        assert!(
            error.message().contains("app listing exceeds the bound"),
            "{error}"
        );
        let excessive_kinds =
            factory_for(Vec::new(), Vec::new(), true, false, true);
        let error = load_plugins_with(&global, &local, &[], &excessive_kinds)
            .err()
            .expect("oversized thing-kind listing");
        assert!(
            error.message().contains("thing-kind listing exceeds the bound"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn services_are_started_bounded_and_reported() {
        struct ServiceMock {
            supported: bool,
            invalid: bool,
            fail_start: bool,
        }
        impl ModuleTransport for ServiceMock {
            fn request(
                &self,
                method: &str,
                _params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "context/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": []})),
                    "providers/list" => Ok(json!({"providers": []})),
                    "ui/list" => Ok(json!({"notices": []})),
                    "apps/list" => Ok(json!({"apps": []})),
                    "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                    "services/list" => {
                        if !self.supported {
                            Err(TransportError::Rpc {
                                code: -32601,
                                message: "method not found".to_owned(),
                            })
                        } else if self.invalid {
                            Ok(json!({"services": [{
                                "id": "Bad Service",
                                "description": "bad"
                            }]}))
                        } else {
                            Ok(json!({"services": [{
                                "id": "ticker",
                                "description": "Count service starts."
                            }]}))
                        }
                    }
                    "services/start" => {
                        if self.fail_start {
                            Err(TransportError::Rpc {
                                code: -32000,
                                message: "service failed".to_owned(),
                            })
                        } else {
                            Ok(json!({}))
                        }
                    }
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        fn factory_for(
            supported: bool,
            invalid: bool,
            fail_start: bool,
        ) -> impl Fn(
            &str,
            &Path,
            &super::ModuleManifest,
        )
            -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
            move |_, _, _| {
                Ok(Arc::new(ServiceMock { supported, invalid, fail_start })
                    as Arc<dyn ModuleTransport>)
            }
        }
        let scratch = scratch("services");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        let f = factory_for(true, false, false);
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(loaded.services.len(), 1);
        assert_eq!(loaded.services[0].module, "alpha");
        assert_eq!(loaded.services[0].id, "ticker");
        assert_eq!(loaded.services[0].description, "Count service starts.");
        assert!(
            loaded
                .report
                .contains("alpha 0.1.0 [global] tools: (none); services: 1")
        );

        let failing = factory_for(true, false, true);
        let error = load_plugins_with(&global, &local, &[], &failing)
            .err()
            .expect("failed service start");
        assert!(error.message().contains("service start failed"), "{error}");
        let invalid = factory_for(true, true, false);
        let error = load_plugins_with(&global, &local, &[], &invalid)
            .err()
            .expect("invalid service listing");
        assert!(
            error.message().contains("service listing is invalid"),
            "{error}"
        );
        let unsupported = factory_for(false, false, false);
        let loaded =
            load_plugins_with(&global, &local, &[], &unsupported).unwrap();
        assert!(loaded.services.is_empty());
        assert!(!loaded.report.contains("services:"));
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn plugin_hooks_combine_fail_closed_and_are_reported() {
        struct HookMock {
            module: String,
            decision: Result<PreToolUseDecision, ()>,
            calls: Arc<Mutex<Vec<String>>>,
        }
        impl ModuleTransport for HookMock {
            fn request(
                &self,
                method: &str,
                _params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("{}.{method}", self.module));
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "context/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": [{"id": "guard"}]})),
                    "providers/list" => Ok(json!({"providers": []})),
                    "ui/list" => Ok(json!({"notices": []})),
                    "apps/list" => Ok(json!({"apps": []})),
                    "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                    "services/list" => Ok(json!({"services": []})),
                    "hooks/pre_tool_use" => match self.decision {
                        Ok(decision) => Ok(json!({
                            "decision": match decision {
                                PreToolUseDecision::Allow => "allow",
                                PreToolUseDecision::Ask => "ask",
                                PreToolUseDecision::Deny => "deny",
                            }
                        })),
                        Err(()) => Err(TransportError::Rpc {
                            code: -32000,
                            message: "hook failed".to_owned(),
                        }),
                    },
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        let scratch = scratch("hooks");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        add_module(&global, "beta");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let decisions: Arc<
            Mutex<HashMap<String, Result<PreToolUseDecision, ()>>>,
        > = Arc::new(Mutex::new(HashMap::from([
            ("alpha".to_owned(), Ok(PreToolUseDecision::Allow)),
            ("beta".to_owned(), Ok(PreToolUseDecision::Ask)),
        ])));
        let decision_map = Arc::clone(&decisions);
        let call_log = Arc::clone(&calls);
        let f = move |name: &str,
                      _folder: &Path,
                      _manifest: &super::ModuleManifest|
              -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
            let decision = *decision_map
                .lock()
                .unwrap()
                .get(name)
                .unwrap_or(&Ok(PreToolUseDecision::Allow));
            Ok(Arc::new(HookMock {
                module: name.to_owned(),
                decision,
                calls: Arc::clone(&call_log),
            }) as Arc<dyn ModuleTransport>)
        };
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert!(!loaded.hooks.is_empty());
        assert!(
            loaded
                .report
                .contains("alpha 0.1.0 [global] tools: (none); hooks: 1")
        );
        let token = CancellationToken::new();
        assert_eq!(
            loaded.hooks.decide("read", &json!({}), token.signal()),
            PreToolUseDecision::Ask
        );

        *decisions.lock().unwrap().get_mut("beta").unwrap() =
            Ok(PreToolUseDecision::Deny);
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(
            loaded.hooks.decide("read", &json!({}), token.signal()),
            PreToolUseDecision::Deny
        );

        *decisions.lock().unwrap().get_mut("beta").unwrap() = Err(());
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(
            loaded.hooks.decide("read", &json!({}), token.signal()),
            PreToolUseDecision::Deny
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|call| call == "beta.hooks/pre_tool_use")
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn provider_catalog_and_completion_map_to_model_events() {
        struct ProviderMock {
            invalid: bool,
            captured: Arc<Mutex<Option<Value>>>,
        }
        impl ModuleTransport for ProviderMock {
            fn request(
                &self,
                method: &str,
                params: Value,
                _cancellation: siralos_core::provider::CancellationSignal<'_>,
                _timeout: std::time::Duration,
            ) -> Result<Value, TransportError> {
                match method {
                    "initialize" => Ok(json!({"protocol": 1})),
                    "tools/list" => Ok(json!({"tools": []})),
                    "guidance/list" => Ok(json!({"segments": []})),
                    "context/list" => Ok(json!({"segments": []})),
                    "hooks/list" => Ok(json!({"hooks": []})),
                    "services/list" => Ok(json!({"services": []})),
                    "providers/list" => {
                        if self.invalid {
                            Ok(json!({"providers": [{
                                "id": "Bad Provider",
                                "description": "bad",
                                "models": ["echo-1"]
                            }]}))
                        } else {
                            Ok(json!({"providers": [{
                                "id": "echo-provider",
                                "description": "Echo provider.",
                                "models": ["echo-1", "echo-2"]
                            }]}))
                        }
                    }
                    "providers/complete" => {
                        *self.captured.lock().unwrap() = Some(params);
                        Ok(json!({
                            "text": "provider hello",
                            "toolCalls": [{
                                "callId": "c1",
                                "toolName": "read",
                                "input": {"path": "a.txt"}
                            }]
                        }))
                    }
                    "ui/list" => Ok(json!({"notices": []})),
                    "apps/list" => Ok(json!({"apps": []})),
                    "thing_kinds/list" => Ok(json!({"thing_kinds": []})),
                    _ => Err(TransportError::Protocol),
                }
            }
        }
        let scratch = scratch("providers");
        let global = scratch.join("global");
        let local = scratch.join("local");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        add_module(&global, "alpha");
        let captured = Arc::new(Mutex::new(None));
        let capture = Arc::clone(&captured);
        let f = move |_: &str,
                      _: &Path,
                      _: &super::ModuleManifest|
              -> Result<Arc<dyn ModuleTransport>, PluginHostError> {
            Ok(Arc::new(ProviderMock {
                invalid: false,
                captured: Arc::clone(&capture),
            }) as Arc<dyn ModuleTransport>)
        };
        let loaded = load_plugins_with(&global, &local, &[], &f).unwrap();
        assert_eq!(loaded.providers.len(), 1);
        let provider = loaded.providers[0].clone();
        assert_eq!(provider.provider_id(), "echo-provider");
        assert_eq!(provider.description(), "Echo provider.");
        assert_eq!(provider.models(), vec!["echo-1", "echo-2"]);
        assert_eq!(provider.current_model().as_deref(), Some("echo-1"));
        assert!(
            loaded
                .report
                .contains("alpha 0.1.0 [global] tools: (none); providers: 1")
        );
        assert!(provider.set_model("echo-2"));
        assert!(!provider.set_model("missing"));
        assert_eq!(provider.current_model().as_deref(), Some("echo-2"));
        let request = ModelRequest {
            messages: vec![ConversationItem::UserMessage {
                content: "hi".to_owned(),
            }],
            tools: Vec::new(),
            system: Some("sys".to_owned()),
        };
        let token = CancellationToken::new();
        let events: Vec<ProviderEvent> =
            ModelProvider::stream(&provider, &request, token.signal())
                .collect();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            &events[0],
            ProviderEvent::Event(ModelEvent::TextDelta { text })
                if text == "provider hello"
        ));
        match &events[1] {
            ProviderEvent::Event(ModelEvent::ToolCall {
                call_id,
                tool_name,
                input,
            }) => {
                assert_eq!(call_id, "c1");
                assert_eq!(tool_name, "read");
                assert_eq!(input.value(), &json!({"path": "a.txt"}));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(
            &events[2],
            ProviderEvent::Event(ModelEvent::Completed)
        ));
        let wire = captured.lock().unwrap().clone().expect("captured request");
        assert_eq!(wire["provider"], "echo-provider");
        assert_eq!(wire["model"], "echo-2");
        assert_eq!(wire["system"], "sys");
        assert_eq!(wire["messages"][0]["type"], "user");
        assert_eq!(wire["messages"][0]["content"], "hi");
        let host = crate::provider::HostProvider::plugin(provider.clone());
        assert_eq!(host.id(), "echo-provider");
        assert_eq!(host.protocol_label(), "module");
        assert_eq!(host.live_model().as_deref(), Some("echo-2"));
        assert_eq!(host.fetch_models().unwrap(), vec!["echo-1", "echo-2"]);
        assert!(host.set_live_model("echo-1"));
        assert_eq!(host.live_model().as_deref(), Some("echo-1"));

        let invalid_capture = Arc::new(Mutex::new(None));
        let invalid = move |_: &str,
                            _: &Path,
                            _: &super::ModuleManifest|
              -> Result<
            Arc<dyn ModuleTransport>,
            PluginHostError,
        > {
            Ok(Arc::new(ProviderMock {
                invalid: true,
                captured: Arc::clone(&invalid_capture),
            }) as Arc<dyn ModuleTransport>)
        };
        let error = load_plugins_with(&global, &local, &[], &invalid)
            .err()
            .expect("invalid provider");
        assert!(
            error.message().contains("provider listing is invalid"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn tool_call_failures_map_to_typed_results() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let spec = ToolSpec {
            name: "echo".to_owned(),
            description: "echo".to_owned(),
            input_schema: json!({"type": "object"}),
        };
        for (behavior, check) in [
            (Behavior::RpcError, "mock failure"),
            (Behavior::Timeout, "did not respond in time"),
            (Behavior::Unavailable, "process is unavailable"),
            (Behavior::TooLarge, "exceeds the protocol bound"),
        ] {
            let transport: Arc<dyn ModuleTransport> =
                Arc::new(MockTransport {
                    module: "alpha".to_owned(),
                    behavior,
                    guidance: Vec::new(),
                    guidance_supported: true,
                    calls: Arc::clone(&calls),
                });
            let tool = PluginTool::new(
                "alpha.echo".to_owned(),
                "alpha".to_owned(),
                "0.1.0".to_owned(),
                spec.clone(),
                transport,
            )
            .expect("tool");
            let token = CancellationToken::new();
            let result = tool.execute(&json!({}), token.signal());
            match result {
                ToolExecutionResult::Failed { message } => {
                    assert!(message.contains(check), "{message}");
                }
                ToolExecutionResult::InvalidInput { message } => {
                    assert!(check.contains("protocol bound"), "{message}");
                }
                other => panic!("unexpected result for {check}: {other:?}"),
            }
        }
    }
}
