//! Declarative module application: read `[modules.<id>]` declarations,
//! resolve their manifests, and reconcile the Host's in-memory lifecycle
//! state. There is no persistent install registry beyond `siralos.toml`;
//! removing a declaration and rebuilding is the removal operation.

use std::collections::BTreeSet;

use super::{
    ActivationRequest, BTreeMap, BuildStatus, CapabilityGrant, HostAuthority,
    LifecycleState, ModuleDeclaration, ModuleFailure, ModuleHost,
    ModuleHostBounds, ModuleLifecycle, ModuleManifest, ModuleRecord, Path,
    RuntimeCheckResult, build_status_of, format_modules_with_build_status,
    load_module_declarations, resolve_module_declaration,
    sanitize_for_display,
};
use crate::sanitize::sanitize_path_for_display;
use siralos_core::composition::{
    LockVerificationDecision, LockVerificationOutcome,
};

/// One declarative apply pass. Lines are user-facing success/change
/// observations; failures are startup notices or `/rebuild` diagnostics.
#[derive(Debug, Default)]
pub(super) struct DeclaredModuleOutcome {
    /// Resolved records, including modules whose apply step failed. Lock
    /// verification uses this list so a failed activation still leaves a
    /// truthful identity to compare.
    pub(super) records: Vec<ModuleRecord>,
    /// Declarations successfully resolved this pass.
    pub(super) declared: usize,
    /// Modules currently applied (unchanged or newly successful).
    pub(super) applied: usize,
    /// Human-readable changes, deterministic by module id.
    pub(super) lines: Vec<String>,
    /// Truthful failures, deterministic by module id.
    pub(super) failures: Vec<String>,
}

impl DeclaredModuleOutcome {
    /// Render the `/rebuild` report. Startup only consumes `failures`
    /// through the existing startup-notice path.
    #[must_use]
    pub(super) fn render(&self) -> String {
        if self.declared == 0
            && self.failures.is_empty()
            && self.lines.is_empty()
        {
            return "No modules declared.\n".to_owned();
        }
        let mut out = String::new();
        if self.lines.is_empty() && self.failures.is_empty() {
            out.push_str("No module changes.\n");
        }
        for line in &self.lines {
            out.push_str(&sanitize_for_display(line));
            out.push('\n');
        }
        for failure in &self.failures {
            out.push_str(&sanitize_for_display(failure));
            out.push('\n');
        }
        out.push_str(&format!(
            "{} declared, {} applied, {} failed\n",
            self.declared,
            self.applied,
            self.failures.len()
        ));
        out
    }
}

/// Render a rejected declaration's raw table key safely on one line.
///
/// The key is untrusted: it is the TOML table key `validate_declaration`
/// refused, retained only so the diagnostic can name it. Escaping it as a
/// path-like field stops a quoted newline forging a line, and the terminal
/// boundary then covers the C1 controls the path escaper passes through.
fn safe_declaration_id(id: &str) -> String {
    sanitize_for_display(&sanitize_path_for_display(Some(id)))
}

/// The advisory build state of every declaration that declares a build.
///
/// Keyed by module id and rendered once, so the view never re-derives what the
/// session already computed.
fn declared_build_statuses(
    workspace_root: &Path,
    declarations: &[ModuleDeclaration],
) -> BTreeMap<String, String> {
    let mut statuses = BTreeMap::new();
    for declaration in declarations {
        if let Some(status) = build_status_of(workspace_root, declaration) {
            statuses.insert(declaration.id.clone(), status.render());
        }
    }
    statuses
}

/// Render the `/modules` declaration view. Runtime state is deliberately
/// not claimed here: the next rebuild is the source of truth.
pub(super) fn render_modules(workspace_root: &Path) -> String {
    match load_module_declarations(workspace_root) {
        Ok(loaded) => {
            let statuses =
                declared_build_statuses(workspace_root, &loaded.declarations);
            let mut rendered = format_modules_with_build_status(
                &loaded.declarations,
                &statuses,
            );
            for failure in &loaded.failures {
                rendered.push_str(&format!(
                    "  {} (declaration rejected, code {})\n",
                    safe_declaration_id(&failure.id),
                    failure.failure.code()
                ));
            }
            rendered
        }
        Err(failure) => {
            format!(
                "Modules unavailable: {failure} (code {})\n",
                failure.code()
            )
        }
    }
}

/// Render the advisory lock line shared by active and empty scoped views.
fn render_lock_status(lock: &LockVerificationDecision) -> String {
    let mut rendered = format!("lock: {} (advisory)", lock.outcome.as_str());
    if let Some(reason) = &lock.reason {
        rendered.push_str(": ");
        rendered.push_str(&sanitize_for_display(reason));
    }
    rendered.push('\n');
    rendered
}

/// Render the scoped session's active module from session state.
///
/// The declaration on disk is never re-read here, so an edited
/// `siralos.toml` cannot change what this session reports as active. The lock
/// decision is advisory and comes from the session's startup verification.
pub(super) fn render_scoped_modules(
    record: &ModuleRecord,
    build: Option<&BuildStatus>,
    lock: &LockVerificationDecision,
) -> String {
    let digest =
        record.digest.strip_prefix("sha256:").unwrap_or(&record.digest);
    let short: String = digest.chars().take(8).collect();
    let mut rendered = format!(
        "Modules active (session):\n  {} (digest {}, path {})\n",
        crate::output::safe_module_label(&record.id),
        short,
        crate::output::safe_module_label(&record.path),
    );
    if let Some(build) = build {
        rendered.push_str(&format!("  build: {}\n", build.render()));
    }
    rendered.push_str(&render_lock_status(lock));
    rendered
}

/// Render a scoped session with no active module but an on-disk lock.
///
/// The lock decision is the one startup computed from the active record set
/// (empty here), so a removed approval or inactive module reports drift
/// instead of hiding the advisory outcome.
fn render_scoped_without_module(lock: &LockVerificationDecision) -> String {
    let mut rendered =
        "read-scope session: no modules are loaded\n".to_owned();
    rendered.push_str(&render_lock_status(lock));
    rendered
}

/// Render `/modules` from the session's own state.
///
/// A scoped session reports the active module and its startup lock decision.
/// With no active module it still reports a non-missing lock outcome; only a
/// session with neither a module nor an on-disk lock keeps the simple message.
/// Only an ordinary session re-reads the declarations on disk.
pub(super) fn modules_report(
    scoped: bool,
    workspace_root: &Path,
    scoped_module: Option<&ModuleRecord>,
    scoped_build: Option<&BuildStatus>,
    scoped_lock: Option<&LockVerificationDecision>,
) -> String {
    if scoped {
        match (scoped_module, scoped_lock) {
            (Some(record), Some(lock)) => {
                render_scoped_modules(record, scoped_build, lock)
            }
            (None, Some(lock))
                if lock.outcome != LockVerificationOutcome::Missing =>
            {
                render_scoped_without_module(lock)
            }
            _ => "read-scope session: no modules are loaded\n".to_owned(),
        }
    } else {
        render_modules(workspace_root)
    }
}

/// Apply the desired `[modules.<id>]` set to the session's live maps.
///
/// Resolution happens before any mutation, so a malformed replacement can
/// never tear down a working module. A failed apply keeps the previous
/// working state for that id. Modules whose declaration failed to resolve
/// are "blocked": their previous state is retained rather than removed.
pub(super) fn apply_declared_modules(
    workspace_root: &Path,
    hosts: &mut BTreeMap<String, ModuleHost>,
    hostless: &mut BTreeMap<String, ModuleLifecycle>,
    manifests: &mut BTreeMap<String, ModuleManifest>,
) -> DeclaredModuleOutcome {
    let mut outcome = DeclaredModuleOutcome::default();
    let loaded = match load_module_declarations(workspace_root) {
        Ok(loaded) => loaded,
        Err(failure) => {
            outcome.failures.push(format!(
                "module declarations rejected: {failure} (code {})",
                failure.code()
            ));
            return outcome;
        }
    };
    // "Declared" is every entry the document named, including entries whose
    // shape or resolution failed; "applied" is the subset live now.
    outcome.declared = loaded.declarations.len() + loaded.failures.len();

    // A shape failure is a failed declaration, not a deletion: retain any
    // previous working state for that id exactly as a resolution failure does.
    let mut blocked = BTreeSet::new();
    for failure in loaded.failures {
        blocked.insert(failure.id.clone());
        outcome.failures.push(format!(
            "module {} declaration rejected: {} (code {})",
            safe_declaration_id(&failure.id),
            failure.failure,
            failure.failure.code()
        ));
    }

    let mut desired = BTreeMap::new();
    for declaration in loaded.declarations {
        match resolve_module_declaration(workspace_root, &declaration) {
            Ok(resolved) => {
                // The outline ABI is reserved for the approved scoped loader:
                // the generic path must reject it after manifest resolution
                // and before any activation, for startup and /rebuild alike.
                if resolved.manifest.package().abi().as_str()
                    == siralos_adapters::module::RUST_OUTLINE_ABI
                {
                    blocked.insert(declaration.id.clone());
                    outcome.failures.push(format!(
                        "module {} is reserved for the approved scoped loader and was not applied",
                        sanitize_for_display(&declaration.id)
                    ));
                    continue;
                }
                outcome.records.push(resolved.record.clone());
                desired.insert(declaration.id, resolved);
            }
            Err(failure) => {
                blocked.insert(declaration.id.clone());
                outcome.failures.push(format!(
                    "module {} not resolved: {} (code {})",
                    sanitize_for_display(&declaration.id),
                    failure,
                    failure.code()
                ));
            }
        }
    }

    // Remove declarations that disappeared. A blocked declaration retains
    // its previous working state so an intermediate edit cannot remove it.
    let current_ids: BTreeSet<String> = hosts
        .keys()
        .chain(hostless.keys())
        .chain(manifests.keys())
        .cloned()
        .collect();
    for id in current_ids {
        if desired.contains_key(&id) || blocked.contains(&id) {
            continue;
        }
        match remove_current(&id, hosts, hostless, manifests) {
            Ok(()) => outcome.lines.push(format!("removed {id}")),
            Err(failure) => outcome.failures.push(format!(
                "module {} could not be removed (code {})",
                sanitize_for_display(&id),
                failure.code()
            )),
        }
    }

    // BTreeMap iteration is the deterministic id order.
    for (id, resolved) in desired {
        match apply_one(
            &id,
            &resolved,
            workspace_root,
            hosts,
            hostless,
            manifests,
        ) {
            Ok(changed) => {
                outcome.applied += 1;
                if let Some(line) = changed {
                    outcome.lines.push(line);
                }
            }
            Err(failure) => outcome.failures.push(format!(
                "module {} not applied (code {})",
                sanitize_for_display(&id),
                failure.code()
            )),
        }
    }

    outcome
}

/// Apply one resolved declaration, returning an optional change line.
fn apply_one(
    id: &str,
    resolved: &super::ResolvedModuleDeclaration,
    workspace_root: &Path,
    hosts: &mut BTreeMap<String, ModuleHost>,
    hostless: &mut BTreeMap<String, ModuleLifecycle>,
    manifests: &mut BTreeMap<String, ModuleManifest>,
) -> Result<Option<String>, ModuleFailure> {
    let manifest = &resolved.manifest;
    let package = manifest.package().clone();
    let is_component = manifest.component().is_some();

    let unchanged = if is_component {
        hosts.get(id).is_some_and(|host| {
            host.installed_package() == Some(&package)
                && manifests.get(id) == Some(manifest)
        })
    } else {
        hostless.get(id).is_some_and(|lifecycle| {
            lifecycle.installed_package() == Some(&package)
                && manifests.get(id) == Some(manifest)
        })
    };

    if unchanged {
        if is_component {
            let host = hosts.get_mut(id).expect("unchanged host");
            ensure_host_active(host, manifest)?;
        } else {
            let lifecycle = hostless.get_mut(id).expect("unchanged lifecycle");
            ensure_spec_enabled(lifecycle)?;
        }
        return Ok(None);
    }

    // Stage the replacement completely before touching the current slot.
    // A component's activation is staged too, so a guest bind failure
    // leaves the previous module untouched.
    let staged = if is_component {
        let mut host = build_host(manifest, workspace_root)?;
        ensure_host_active(&mut host, manifest)?;
        Staged::Host(Box::new(host))
    } else {
        let mut lifecycle = ModuleLifecycle::new();
        lifecycle.install(package.clone())?;
        ensure_spec_enabled(&mut lifecycle)?;
        Staged::Spec(Box::new(lifecycle))
    };

    // Tear down the old slot only after the replacement is ready. If that
    // fails, deactivate the staged host before dropping it so a failed swap
    // cannot leave an unreachable active guest session.
    if let Err(failure) = remove_current(id, hosts, hostless, manifests) {
        if let Staged::Host(mut host) = staged {
            if host.state() == LifecycleState::Active {
                let _ = host.deactivate();
            }
        }
        return Err(failure);
    }

    manifests.insert(id.to_owned(), manifest.clone());
    match staged {
        Staged::Host(host) => {
            hosts.insert(id.to_owned(), *host);
        }
        Staged::Spec(lifecycle) => {
            hostless.insert(id.to_owned(), *lifecycle);
        }
    }
    Ok(Some(format!(
        "applied {} ({})",
        id,
        if is_component { "component" } else { "spec-only" }
    )))
}

enum Staged {
    Host(Box<ModuleHost>),
    Spec(Box<ModuleLifecycle>),
}

fn build_host(
    manifest: &ModuleManifest,
    workspace_root: &Path,
) -> Result<ModuleHost, ModuleFailure> {
    let Some(component_path) = manifest.component() else {
        return Err(ModuleFailure::InvalidInput {
            reason: "manifest does not name a component".to_owned(),
        });
    };
    let authority = HostAuthority::parse(&[])?;
    let mut host = ModuleHost::new(
        manifest.package().abi().clone(),
        authority,
        component_path.to_path_buf(),
        workspace_root.to_path_buf(),
        ModuleHostBounds::default(),
    );
    host.install(manifest.package().clone())?;
    Ok(host)
}

fn ensure_host_active(
    host: &mut ModuleHost,
    manifest: &ModuleManifest,
) -> Result<(), ModuleFailure> {
    match host.state() {
        LifecycleState::Installed => host.enable()?,
        LifecycleState::Enabled => {}
        LifecycleState::Active => return Ok(()),
        LifecycleState::Absent => return Err(ModuleFailure::NotInstalled),
    }
    let package = manifest.package();
    let capabilities: Vec<String> = package
        .requested_capabilities()
        .iter()
        .map(|cap| cap.as_str().to_owned())
        .collect();
    let request = ActivationRequest::parse(
        package.id().as_str(),
        package.digest().as_str(),
        package.abi().as_str(),
        &capabilities,
    )?;
    host.activate(request, RuntimeCheckResult::Ready)?;
    Ok(())
}

fn ensure_spec_enabled(
    lifecycle: &mut ModuleLifecycle,
) -> Result<(), ModuleFailure> {
    match lifecycle.state() {
        LifecycleState::Installed => lifecycle.enable(),
        LifecycleState::Enabled | LifecycleState::Active => Ok(()),
        LifecycleState::Absent => Err(ModuleFailure::NotInstalled),
    }
}

/// Remove one current id from every map. Refuses to drop an active host
/// until deactivation succeeds; on any failure the old state is restored.
fn remove_current(
    id: &str,
    hosts: &mut BTreeMap<String, ModuleHost>,
    hostless: &mut BTreeMap<String, ModuleLifecycle>,
    manifests: &mut BTreeMap<String, ModuleManifest>,
) -> Result<(), ModuleFailure> {
    if let Some(mut host) = hosts.remove(id) {
        if host.state() == LifecycleState::Active {
            if let Err(failure) = host.deactivate() {
                hosts.insert(id.to_owned(), host);
                return Err(failure);
            }
        }
        if let Err(failure) = host.uninstall() {
            hosts.insert(id.to_owned(), host);
            return Err(failure);
        }
        manifests.remove(id);
        return Ok(());
    }
    if let Some(mut lifecycle) = hostless.remove(id) {
        if lifecycle.state() == LifecycleState::Active {
            if let Err(failure) = lifecycle.deactivate() {
                hostless.insert(id.to_owned(), lifecycle);
                return Err(failure);
            }
        }
        if let Err(failure) = lifecycle.uninstall() {
            hostless.insert(id.to_owned(), lifecycle);
            return Err(failure);
        }
    }
    manifests.remove(id);
    Ok(())
}

/// The lifecycle state and Active grant the panels view reports for one
/// module id: component hosts first, spec-only lifecycles second, and
/// `Absent` when neither holds the id (`module_ui_specs` drops both).
#[must_use]
pub(super) fn module_ui_state<'h>(
    id: &str,
    hosts: &'h BTreeMap<String, ModuleHost>,
    hostless: &BTreeMap<String, ModuleLifecycle>,
) -> (LifecycleState, Option<&'h CapabilityGrant>) {
    if let Some(host) = hosts.get(id) {
        return (host.state(), host.active().map(|active| active.grant()));
    }
    if let Some(lifecycle) = hostless.get(id) {
        return (lifecycle.state(), None);
    }
    (LifecycleState::Absent, None)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{apply_declared_modules, render_modules};

    fn scratch_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir()
            .join(super::super::profile::unique_scratch_name(label));
        std::fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    /// Two refused declarations in one document: a quoted newline (the line
    /// forgery) and a C1 control (the terminal-boundary residue).
    const FORGED_KEY_DOCUMENT: &str = "[modules.\"aa\\n  forged (digest deadbeef, path plugins/x)\"]\npath = \"plugins/x\"\n[modules.\"bb\\u0085cc\"]\npath = 7\n";

    /// A rejected declaration keeps its raw table key for diagnostics, and both
    /// views print that key. An escaped newline must not start a line of its own,
    /// and the diagnostic must still name the refused key.
    #[test]
    fn modules_view_cannot_forge_a_line_from_a_declaration_key() {
        let root = scratch_directory("modules-forged-key");
        std::fs::write(root.join("siralos.toml"), FORGED_KEY_DOCUMENT)
            .expect("declaration");
        let rendered = render_modules(&root);
        assert!(
            rendered.contains("declaration rejected"),
            "the escaped key must reach the failure path: {rendered}"
        );
        assert!(
            rendered.contains("aa\\n"),
            "the refused key is still named, escaped: {rendered}"
        );
        assert!(
            !rendered.contains('\u{85}'),
            "a C1 control is neutralized at the terminal boundary: {rendered}"
        );
        assert!(
            !rendered
                .lines()
                .any(|line| line.trim_start().starts_with("forged")),
            "a declaration key must not forge a line: {rendered}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// `/rebuild` reports the same refusal through `DeclaredModuleOutcome`; the
    /// id is escaped there too, so the escaped key cannot forge a line.
    #[test]
    fn rebuild_report_cannot_forge_a_line_from_a_declaration_key() {
        let root = scratch_directory("modules-forged-key-rebuild");
        std::fs::write(root.join("siralos.toml"), FORGED_KEY_DOCUMENT)
            .expect("declaration");
        let mut hosts = BTreeMap::new();
        let mut hostless = BTreeMap::new();
        let mut manifests = BTreeMap::new();
        let outcome = apply_declared_modules(
            &root,
            &mut hosts,
            &mut hostless,
            &mut manifests,
        );
        let rendered = outcome.render();
        assert!(
            rendered.contains("declaration rejected"),
            "the escaped key must reach the failure path: {rendered}"
        );
        assert!(
            rendered.contains("aa\\n"),
            "the refused key is still named, escaped: {rendered}"
        );
        assert!(
            !rendered.contains('\u{85}'),
            "a C1 control is neutralized at the terminal boundary: {rendered}"
        );
        assert!(
            !rendered
                .lines()
                .any(|line| line.trim_start().starts_with("forged")),
            "a declaration key must not forge a line: {rendered}"
        );
        // `render` sanitizes again, so assert on the refusal strings too: this
        // is the consumer that bypasses the render boundary.
        assert!(
            !outcome.failures.iter().any(|line| line.contains('\u{85}')),
            "the refusal string neutralizes the C1 control: {:?}",
            outcome.failures
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
